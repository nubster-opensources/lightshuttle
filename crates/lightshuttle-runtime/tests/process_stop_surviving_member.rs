//! The check that `stop` ends a group member that outlived its leader.
//!
//! A supervised command can start a helper in its own group and then exit by
//! itself, leaving the helper running. Once the leader is gone, nothing about
//! the leader's own exit says the group is empty: `stop` must still end every
//! member that is left, even one that ignores a polite termination request.
//!
//! Two ways of losing such a member are held here:
//!
//! - on Unix, observers polling `inspect` reap the leader and lose its status
//!   while the member keeps the group alive; `stop` then signals the group,
//!   waits on a child that was already reaped, takes the immediate failure for
//!   a finished wait and never escalates to a forced kill;
//! - on Windows, the owned handle ends the job itself, which is the witness
//!   here; the shared-handle path, where a tree kill by number finds nothing
//!   once the leader is gone, is held by a unit test in `process/runtime.rs`
//!   because the shared handle cannot be provoked reliably from outside.
//!
//! The member is observed by the number it wrote to a file, and its death is
//! awaited by polling up to a generous deadline rather than after a fixed
//! delay, because how long a group takes to go depends on the host.

use lightshuttle_runtime::InstanceScope;
use std::net::{IpAddr, Ipv4Addr};
use std::path::Path;
use std::time::Duration;

use lightshuttle_runtime::{ProcessRuntime, ResourceId};
use lightshuttle_spec::ProcessSpec;
use sysinfo::{Pid, ProcessRefreshKind, ProcessStatus, ProcessesToUpdate, System};

const GRACE: Duration = Duration::from_millis(500);
const DEADLINE: Duration = Duration::from_secs(15);
const POLL_INTERVAL: Duration = Duration::from_millis(50);
const REAPING_POLLS: usize = 40;

/// A process number paired with the instant that process started.
///
/// Numbers are reused by the host, quickly on Windows, so a number alone can
/// name a different process by the time a cleanup runs. The pair only matches
/// the process it was read from.
#[derive(Clone, Copy)]
struct ProcessIdentity {
    pid: u32,
    started_at: u64,
}

impl ProcessIdentity {
    /// Reads the identity of the live process `pid`, or `None` when it is not
    /// running (a process that is already gone has nothing to clean up).
    fn of(pid: u32) -> Option<Self> {
        current_start_time(pid).map(|started_at| Self { pid, started_at })
    }

    /// Whether `pid` still names the very process this identity was read from.
    fn is_still_running(self) -> bool {
        current_start_time(self.pid) == Some(self.started_at)
    }
}

/// Kills a recorded process when dropped, so a failing assertion cannot leave
/// it running. It only kills when the number still names the process it was
/// recorded for: a recycled number belongs to someone else and is left alone.
struct KillOnDrop(Option<ProcessIdentity>);

impl KillOnDrop {
    fn new(pid: u32) -> Self {
        Self(ProcessIdentity::of(pid))
    }
}

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        if let Some(identity) = self.0.filter(|identity| identity.is_still_running()) {
            kill_process(identity.pid);
        }
    }
}

/// Starts a command whose leader exits by itself while a member of its group
/// keeps running, then stops it and reports whether the member is gone.
async fn member_is_gone_after_stop(command: impl FnOnce(&Path) -> Vec<String>) -> (u32, bool) {
    let root = tempfile::tempdir().expect("temp state root is created");
    let member_file = root.path().join("member.pid");
    let runtime = ProcessRuntime::new(root.path());
    let spec = ProcessSpec::new(
        "surviving-member_probe".to_owned(),
        InstanceScope::primary("surviving-member"),
        "probe".to_owned(),
        command(&member_file),
    );
    let id: ResourceId = runtime
        .start(&spec, IpAddr::V4(Ipv4Addr::LOCALHOST))
        .await
        .expect("process starts");

    let member_pid = wait_for_member_pid(&member_file).await;
    let _member_guard = KillOnDrop::new(member_pid);
    assert!(
        process_is_alive(member_pid),
        "the member (process {member_pid}) must be running before the leader ends"
    );

    // Observers keep polling while the leader ends and afterwards: this is
    // what reaps the leader and consumes its status while the member lives.
    for _ in 0..REAPING_POLLS {
        runtime
            .inspect(&id)
            .await
            .expect("a started process can be inspected");
        tokio::time::sleep(POLL_INTERVAL).await;
    }

    tokio::time::timeout(DEADLINE, runtime.stop(&id, GRACE))
        .await
        .expect("stop must return before the deadline")
        .expect("stopping the process succeeds");

    (member_pid, wait_until_gone(member_pid).await)
}

/// The leader ignores termination, starts a member that does too, and exits.
#[cfg(unix)]
fn member_outliving_leader_command(member_file: &Path) -> Vec<String> {
    let script = format!(
        "trap '' TERM; sh -c 'echo $$ > \"{file}\"; exec sleep 60' & sleep 0.3; exit 0",
        file = member_file.display()
    );
    vec!["sh".to_owned(), "-c".to_owned(), script]
}

/// The leader starts a long-lived hidden member inside its job, and exits.
#[cfg(windows)]
fn member_outliving_leader_command(member_file: &Path) -> Vec<String> {
    let script = format!(
        "$member = Start-Process -FilePath ping -ArgumentList '-n','60','127.0.0.1' \
         -PassThru -WindowStyle Hidden; \
         Set-Content -Path '{file}' -Value $member.Id",
        file = member_file.display()
    );
    vec![
        "powershell".to_owned(),
        "-NoProfile".to_owned(),
        "-Command".to_owned(),
        script,
    ]
}

#[cfg(unix)]
#[tokio::test]
async fn stop_ends_a_member_that_ignores_termination_after_its_leader_exited() {
    let (member_pid, is_gone) = member_is_gone_after_stop(member_outliving_leader_command).await;

    assert!(
        is_gone,
        "the member (process {member_pid}) of a group whose leader exited on its \
         own must be ended by stop; it is still alive after {DEADLINE:?}, so stop \
         returned without ever forcing it"
    );
}

#[cfg(windows)]
#[tokio::test]
async fn stop_ends_a_member_of_the_job_that_outlived_its_leader_when_the_handle_is_owned() {
    let (member_pid, is_gone) = member_is_gone_after_stop(member_outliving_leader_command).await;

    assert!(
        is_gone,
        "the member (process {member_pid}) of a job whose leader exited on its \
         own must be ended by stop; it is still alive after {DEADLINE:?}"
    );
}

/// Polls until the member has written its number to `file`, and returns it.
async fn wait_for_member_pid(file: &Path) -> u32 {
    let deadline = tokio::time::Instant::now() + DEADLINE;
    loop {
        if let Some(pid) = std::fs::read_to_string(file)
            .ok()
            .and_then(|text| text.trim().parse::<u32>().ok())
        {
            return pid;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the member must write its number to {} within {DEADLINE:?}",
            file.display()
        );
        tokio::time::sleep(POLL_INTERVAL).await;
    }
}

/// Polls until `pid` is no longer a live process or the deadline passes, and
/// reports whether it is gone.
async fn wait_until_gone(pid: u32) -> bool {
    let deadline = tokio::time::Instant::now() + DEADLINE;
    loop {
        if !process_is_alive(pid) {
            return true;
        }
        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(POLL_INTERVAL).await;
    }
}

/// Whether `pid` names a process that has not exited. A zombie is a process
/// that has exited and only awaits its parent, so it does not count.
fn process_is_alive(pid: u32) -> bool {
    current_start_time(pid).is_some()
}

/// The start time, in seconds since the epoch, of the live process `pid`, or
/// `None` when no such process is running. A zombie does not count.
fn current_start_time(pid: u32) -> Option<u64> {
    let pid = Pid::from_u32(pid);
    let mut system = System::new();
    system.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[pid]),
        true,
        ProcessRefreshKind::nothing(),
    );
    system
        .process(pid)
        .filter(|process| !matches!(process.status(), ProcessStatus::Zombie))
        .map(sysinfo::Process::start_time)
}

/// Forcibly ends the process `pid`.
fn kill_process(pid: u32) {
    #[cfg(unix)]
    {
        let _ = std::process::Command::new("kill")
            .args(["-KILL", &pid.to_string()])
            .status();
    }
    #[cfg(windows)]
    {
        let _ = std::process::Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .output();
    }
}
