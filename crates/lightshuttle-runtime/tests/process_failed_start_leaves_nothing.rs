//! The check that keeps a failed start from leaving a process running.
//!
//! `start` launches the process, then writes its record in the project
//! registry, and only then enters its handle in the supervisor table. When the
//! registry cannot be written, `start` returns the error and the handle is
//! dropped. Dropping a handle does not stop its group, so the process keeps
//! running while being absent from the table and from the registry: nothing
//! can ever stop it, `stop` and `down` included.
//!
//! The invariant these tests hold the runtime to: a `start` that returns an
//! error leaves no process running behind it.
//!
//! The registry is made to fail by giving the runtime an ordinary file as its
//! state root, so the directory of the project cannot be created. Launching
//! the process does not read the state root, hence the spawn succeeds and only
//! the record fails. No number was ever recorded, so the process is found by a
//! unique token carried in its command line, and its death is awaited by
//! polling up to a generous deadline rather than after a fixed delay.

use lightshuttle_runtime::InstanceScope;
use std::net::{IpAddr, Ipv4Addr};
use std::process;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use lightshuttle_runtime::ProcessRuntime;
use lightshuttle_spec::ProcessSpec;
use sysinfo::{Pid, ProcessRefreshKind, ProcessStatus, ProcessesToUpdate, System};

const PROJECT: &str = "failed-start";
const NAME: &str = "failed-start_worker";
const DEADLINE: Duration = Duration::from_secs(15);
const POLL_INTERVAL: Duration = Duration::from_millis(50);

#[tokio::test]
async fn a_start_that_fails_to_record_leaves_no_process_running() {
    let token = unique_token();
    let scratch = tempfile::tempdir().expect("temp directory is created");
    let state_root_file = scratch.path().join("not-a-directory");
    std::fs::write(&state_root_file, b"a file, not a directory")
        .expect("the stand-in state root is written");

    let runtime = ProcessRuntime::new(&state_root_file);
    let spec = ProcessSpec::new(
        NAME.to_owned(),
        InstanceScope::primary(PROJECT),
        "worker".to_owned(),
        long_running_command(&token),
    );

    let outcome = runtime.start(&spec, IpAddr::V4(Ipv4Addr::LOCALHOST)).await;

    let setup_failed = outcome.is_err();
    let survivors_at_deadline = wait_until_none_alive(&token).await;
    for (pid, started_at) in live_processes_carrying(&token) {
        kill_group_if_same_process(pid, started_at);
    }

    assert!(
        setup_failed,
        "the setup did not make the registry fail: start succeeded, so the \
         invariant under test was never exercised"
    );
    assert!(
        survivors_at_deadline.is_empty(),
        "start returned an error yet left processes running ({survivors_at_deadline:?}) \
         carrying the token {token}; they are still alive after {DEADLINE:?}, \
         absent from the table and the registry, so nothing can stop them"
    );
}

/// A string unique to this execution of the test.
fn unique_token() -> String {
    let nanoseconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("the clock is after the epoch")
        .as_nanos();
    format!("lsfailedstart{}x{nanoseconds}", process::id())
}

/// Polls until no live process carries `token` or the deadline passes, and
/// returns the numbers of those still alive at the end.
async fn wait_until_none_alive(token: &str) -> Vec<u32> {
    let deadline = tokio::time::Instant::now() + DEADLINE;
    loop {
        let alive = live_pids_carrying(token);
        if alive.is_empty() || tokio::time::Instant::now() >= deadline {
            return alive;
        }
        tokio::time::sleep(POLL_INTERVAL).await;
    }
}

/// The numbers of the live processes whose command line contains `token`,
/// the test process excluded. A zombie has exited and only awaits its parent,
/// so it does not count.
fn live_pids_carrying(token: &str) -> Vec<u32> {
    live_processes_carrying(token)
        .into_iter()
        .map(|(pid, _)| pid)
        .collect()
}

/// Like [`live_pids_carrying`], with the start time of each process so a later
/// kill can tell the process it found from a newer one that reused its number.
fn live_processes_carrying(token: &str) -> Vec<(u32, u64)> {
    let own_pid = Pid::from_u32(process::id());
    let mut system = System::new();
    system.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::nothing().with_cmd(sysinfo::UpdateKind::Always),
    );
    system
        .processes()
        .iter()
        .filter(|(pid, _)| **pid != own_pid)
        .filter(|(_, process)| !matches!(process.status(), ProcessStatus::Zombie))
        .filter(|(_, process)| {
            process
                .cmd()
                .iter()
                .any(|argument| argument.to_string_lossy().contains(token))
        })
        .map(|(pid, process)| (pid.as_u32(), process.start_time()))
        .collect()
}

/// A command that stays up long enough to be observed and carries `token` in
/// its command line, on either platform.
#[cfg(unix)]
fn long_running_command(token: &str) -> Vec<String> {
    vec![
        "sh".to_owned(),
        "-c".to_owned(),
        format!("sleep 30; : {token}"),
    ]
}

#[cfg(windows)]
fn long_running_command(token: &str) -> Vec<String> {
    vec![
        "cmd".to_owned(),
        "/C".to_owned(),
        format!("ping -n 31 127.0.0.1 >nul & rem {token}"),
    ]
}

/// Forcibly ends the process `pid` and everything it started, but only when
/// that number still names the process that started at `started_at`. A number
/// reused by another process since it was read is left alone.
fn kill_group_if_same_process(pid: u32, started_at: u64) {
    let handle = Pid::from_u32(pid);
    let mut system = System::new();
    system.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[handle]),
        true,
        ProcessRefreshKind::nothing(),
    );
    let is_same_process = system
        .process(handle)
        .is_some_and(|process| process.start_time() == started_at);
    if is_same_process {
        kill_group(pid);
    }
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
