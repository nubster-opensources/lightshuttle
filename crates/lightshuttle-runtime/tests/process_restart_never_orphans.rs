//! The check that keeps a restart from leaving a process group behind.
//!
//! A `restart` admitted while a process resource is still starting runs
//! `start` a second time for the same name, with no `stop` in between. The
//! supervisor keeps one entry per name, so the second start replaces the first
//! one in its table and overwrites its record in the registry. If the
//! replaced entry is merely dropped, nothing ever stops the first group: it is
//! no longer in the table, no longer in the registry, and survives both `stop`
//! and `reclaim_instance`, hence `down`.
//!
//! The invariant these tests hold the runtime to: starting a name that is
//! already supervised stops the previous group first, so no group outlives its
//! entry in the table.
//!
//! The first process is observed by the number the registry recorded for it,
//! and its death is awaited by polling up to a generous deadline rather than
//! after a fixed delay, because how long a group takes to go depends on the
//! host.

use lightshuttle_runtime::InstanceScope;
use std::net::{IpAddr, Ipv4Addr};
use std::time::Duration;

use lightshuttle_runtime::{ProcessRuntime, ResourceId};
use lightshuttle_spec::ProcessSpec;
use sysinfo::{Pid, ProcessRefreshKind, ProcessStatus, ProcessesToUpdate, System};

const PROJECT: &str = "restart-orphans";
const NAME: &str = "restart-orphans_worker";
const GRACE: Duration = Duration::from_secs(2);
const DEADLINE: Duration = Duration::from_secs(15);
const POLL_INTERVAL: Duration = Duration::from_millis(50);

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

/// Kills the process group of a recorded process when dropped, so a failing
/// assertion cannot leave the test's processes running. It only kills when the
/// number still names the process it was recorded for: a recycled number
/// belongs to someone else and is left alone.
struct KillOnDrop(Option<ProcessIdentity>);

impl KillOnDrop {
    fn new(pid: u32) -> Self {
        Self(ProcessIdentity::of(pid))
    }
}

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        if let Some(identity) = self.0 {
            kill_group_if_same_process(identity);
        }
    }
}

#[tokio::test]
async fn starting_a_supervised_name_again_stops_the_previous_group() {
    let root = tempfile::tempdir().expect("temp state root is created");
    let runtime = ProcessRuntime::new(root.path());
    let spec = ProcessSpec::new(
        NAME.to_owned(),
        InstanceScope::primary(PROJECT),
        "worker".to_owned(),
        long_running_command(),
    );
    let bind_address = IpAddr::V4(Ipv4Addr::LOCALHOST);

    runtime
        .start(&spec, bind_address)
        .await
        .expect("the first start succeeds");
    let first_pid = recorded_pid(&runtime);
    let _first_guard = KillOnDrop::new(first_pid);
    assert!(
        process_is_alive(first_pid),
        "the first process must be running before it is started again"
    );

    let id = runtime
        .start(&spec, bind_address)
        .await
        .expect("the second start of the same name succeeds");
    let second_pid = recorded_pid(&runtime);
    let _second_guard = KillOnDrop::new(second_pid);
    assert_ne!(
        first_pid, second_pid,
        "the second start must have launched a new process"
    );

    let first_is_gone = wait_until_gone(first_pid).await;

    runtime
        .stop(&ResourceId::new(NAME.to_owned()), GRACE)
        .await
        .expect("stopping the name succeeds");
    drop(id);

    assert!(
        first_is_gone,
        "the group started first (process {first_pid}) must be stopped when the \
         same name is started again; it is still alive after {DEADLINE:?}, so \
         nothing in the table or the registry can reach it any more"
    );
}

/// The number the registry holds for the single resource of this test.
fn recorded_pid(runtime: &ProcessRuntime) -> u32 {
    runtime
        .recorded_processes(&InstanceScope::primary(PROJECT))
        .expect("the registry reads back")
        .first()
        .map(|process| process.pid)
        .expect("starting a process must record it")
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

/// A command that stays up long enough to be observed, on either platform.
#[cfg(unix)]
fn long_running_command() -> Vec<String> {
    vec!["sh".to_owned(), "-c".to_owned(), "sleep 30".to_owned()]
}

#[cfg(windows)]
fn long_running_command() -> Vec<String> {
    vec![
        "cmd".to_owned(),
        "/C".to_owned(),
        "ping -n 31 127.0.0.1 >nul".to_owned(),
    ]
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

/// Forcibly ends the process group of `identity`, but only when its number
/// still names the process it was read from.
fn kill_group_if_same_process(identity: ProcessIdentity) {
    if !identity.is_still_running() {
        return;
    }
    kill_group(identity.pid);
}

/// Forcibly ends the process `pid` and everything it started.
fn kill_group(pid: u32) {
    #[cfg(unix)]
    {
        let _ = std::process::Command::new("kill")
            .args(["-KILL", "--", &format!("-{pid}")])
            .status();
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
