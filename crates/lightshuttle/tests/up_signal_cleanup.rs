//! A signal received by `lightshuttle up` before the stack is fully started
//! tears the project down instead of killing the supervisor and leaving its
//! processes and `.lightshuttle/control.url` behind.
//!
//! The manifest holds native `process` resources only, so no container daemon
//! is needed. The tests spawn and signal real processes, so they are
//! `#[ignore]`d from the default run, like `process_lifecycle`. Windows has no
//! reliable way to raise Ctrl-C from a test: the listener those tests exercise
//! is shared with the `MockRuntime` tests of `lightshuttle-runtime`.
//!
//! Run locally with:
//! `cargo test -p lightshuttle --test up_signal_cleanup -- --ignored --nocapture`

#![cfg(unix)]

use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use assert_cmd::cargo::cargo_bin;

const WAIT: Duration = Duration::from_secs(15);

fn write_manifest(directory: &Path, shell_script: &str) {
    let manifest = format!(
        "project:\n  name: signalcleanup\nresources:\n  worker:\n    process:\n      command: [\"sh\", \"-c\", {shell_script:?}]\n"
    );
    std::fs::write(directory.join("lightshuttle.yaml"), manifest).expect("manifest is written");
}

fn spawn_up(directory: &Path, grace: &str) -> Child {
    Command::new(cargo_bin("lightshuttle"))
        .args(["up", "--grace", grace, "--no-otel"])
        .current_dir(directory)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("lightshuttle up spawns")
}

fn wait_for(deadline: Duration, mut condition: impl FnMut() -> bool) -> bool {
    let give_up_at = Instant::now() + deadline;
    while Instant::now() < give_up_at {
        if condition() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    condition()
}

fn send(signal: &str, pid: u32) {
    let status = Command::new("kill")
        .args([signal, &pid.to_string()])
        .status()
        .expect("kill is on PATH");
    assert!(status.success(), "kill {signal} {pid} failed");
}

fn is_alive(pid: u32) -> bool {
    Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stderr(Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

fn read_pid(path: &Path) -> Option<u32> {
    std::fs::read_to_string(path).ok()?.trim().parse().ok()
}

#[test]
#[ignore = "spawns and signals real processes"]
fn sigterm_during_startup_removes_control_url_and_stops_processes() {
    let directory = tempfile::tempdir().expect("temporary directory");
    write_manifest(directory.path(), "echo $$ > worker.pid; exec sleep 300");
    let mut up = spawn_up(directory.path(), "5s");
    let control_url = directory.path().join(".lightshuttle").join("control.url");
    assert!(
        wait_for(WAIT, || control_url.exists()),
        "control.url never appeared"
    );

    send("-TERM", up.id());

    let began = Instant::now();
    assert!(
        wait_for(WAIT, || matches!(up.try_wait(), Ok(Some(_)))),
        "up did not exit after SIGTERM"
    );
    assert!(began.elapsed() < WAIT);
    assert!(
        !control_url.exists(),
        "control.url must be removed on the signal path"
    );
    if let Some(worker) = read_pid(&directory.path().join("worker.pid")) {
        assert!(
            wait_for(Duration::from_secs(5), || !is_alive(worker)),
            "the native process {worker} survived the supervisor"
        );
    }
    let _ = up.kill();
}

#[test]
#[ignore = "spawns and signals real processes"]
fn second_sigint_during_teardown_exits_quickly() {
    let directory = tempfile::tempdir().expect("temporary directory");
    write_manifest(
        directory.path(),
        "trap '' TERM; echo $$ > worker.pid; while true; do sleep 1; done",
    );
    let mut up = spawn_up(directory.path(), "30s");
    let pid_file = directory.path().join("worker.pid");
    assert!(
        wait_for(WAIT, || pid_file.exists()),
        "the worker never started"
    );

    send("-INT", up.id());
    std::thread::sleep(Duration::from_millis(500));
    send("-INT", up.id());

    let began = Instant::now();
    assert!(
        wait_for(Duration::from_secs(10), || matches!(
            up.try_wait(),
            Ok(Some(_))
        )),
        "a second SIGINT must end the teardown well before the 30 s grace"
    );
    assert!(began.elapsed() < Duration::from_secs(10));
    let _ = up.kill();
}
