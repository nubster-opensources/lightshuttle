//! The check that keeps a restart from leaving a process group behind.
//!
//! A `restart` admitted while a process resource is still starting runs
//! `start` a second time for the same name, with no `stop` in between. The
//! supervisor keeps one entry per name, so the second start replaces the first
//! one in its table and overwrites its record in the registry. If the
//! replaced entry is merely dropped, nothing ever stops the first group: it is
//! no longer in the table, no longer in the registry, and survives both `stop`
//! and `reclaim_project`, hence `down`.
//!
//! The invariant these tests hold the runtime to: starting a name that is
//! already supervised stops the previous group first, so no group outlives its
//! entry in the table.
//!
//! The first process is observed by the number the registry recorded for it,
//! and its death is awaited by polling up to a generous deadline rather than
//! after a fixed delay, because how long a group takes to go depends on the
//! host.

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

/// Kills the process group of a recorded number when dropped, so a failing
/// assertion cannot leave the test's processes running.
struct KillOnDrop(u32);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        kill_group(self.0);
    }
}

#[tokio::test]
async fn starting_a_supervised_name_again_stops_the_previous_group() {
    let root = tempfile::tempdir().expect("temp state root is created");
    let runtime = ProcessRuntime::new(root.path());
    let spec = ProcessSpec::new(
        NAME.to_owned(),
        PROJECT.to_owned(),
        "worker".to_owned(),
        long_running_command(),
    );
    let bind_address = IpAddr::V4(Ipv4Addr::LOCALHOST);

    runtime
        .start(&spec, bind_address)
        .await
        .expect("the first start succeeds");
    let first_pid = recorded_pid(&runtime);
    let _first_guard = KillOnDrop(first_pid);
    assert!(
        process_is_alive(first_pid),
        "the first process must be running before it is started again"
    );

    let id = runtime
        .start(&spec, bind_address)
        .await
        .expect("the second start of the same name succeeds");
    let second_pid = recorded_pid(&runtime);
    let _second_guard = KillOnDrop(second_pid);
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
        .recorded_processes(PROJECT)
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
    let pid = Pid::from_u32(pid);
    let mut system = System::new();
    system.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[pid]),
        true,
        ProcessRefreshKind::nothing(),
    );
    system
        .process(pid)
        .is_some_and(|process| !matches!(process.status(), ProcessStatus::Zombie))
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
