//! `lightshuttle up --detach`: the command returns, the stack stays.
//!
//! The manifests hold native `process` resources only, so no container daemon
//! is needed. The tests start real processes, so they are `#[ignore]`d from
//! the default run. They run on every platform.
//!
//! Run locally with:
//! `cargo test -p lightshuttle --test up_lock detach -- --ignored --nocapture`

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use assert_cmd::cargo::cargo_bin;
use lightshuttle_runtime::{InstanceScope, SupervisorLock, SupervisorStatus};

const PROJECT: &str = "updetach";

/// Longer than any command here takes, shorter than the workers live.
const WAIT: Duration = Duration::from_secs(60);

/// A project directory whose stack is stopped when the test ends.
struct Project(tempfile::TempDir);

impl Project {
    fn new(worker: &str) -> Self {
        let directory = tempfile::tempdir().expect("temporary directory");
        let manifest = format!(
            "project:\n  name: {PROJECT}\nresources:\n  worker:\n    process:\n      command: {worker}\n"
        );
        std::fs::write(directory.path().join("lightshuttle.yml"), manifest)
            .expect("manifest is written");
        Self(directory)
    }

    fn long_running() -> Self {
        #[cfg(unix)]
        let worker = r#"["sh", "-c", "exec sleep 300"]"#;
        #[cfg(windows)]
        let worker = r#"["cmd", "/C", "ping -n 301 127.0.0.1 >nul"]"#;
        Self::new(worker)
    }

    fn state(&self) -> PathBuf {
        self.0.path().join(".lightshuttle").join(PROJECT)
    }

    fn supervisor(&self) -> Option<SupervisorStatus> {
        SupervisorLock::inspect(self.0.path(), &InstanceScope::primary(PROJECT))
            .expect("the lock is readable")
    }

    /// Runs a command to its end, output captured through pipes. A supervisor
    /// that kept them open would block the reader, which is what the time
    /// limit is for.
    fn run(&self, arguments: &[&str]) -> Output {
        let mut command = Command::new(cargo_bin("lightshuttle"));
        command
            .args(arguments)
            .current_dir(self.0.path())
            .stdin(Stdio::null());
        let (sender, receiver) = mpsc::channel();
        std::thread::spawn(move || sender.send(command.output()));
        receiver
            .recv_timeout(WAIT)
            .unwrap_or_else(|_| panic!("{arguments:?} did not return"))
            .expect("lightshuttle runs")
    }

    fn up_detached(&self) -> Output {
        self.run(&["up", "--detach", "--no-otel", "--grace", "5s"])
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = Command::new(cargo_bin("lightshuttle"))
            .args(["down", "--grace", "1s"])
            .current_dir(self.0.path())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

#[test]
#[ignore = "spawns real processes"]
fn the_stack_outlives_the_command_until_down() {
    let project = Project::long_running();

    let up = project.up_detached();

    let stdout = text(&up.stdout);
    assert!(up.status.success(), "{up:?}");
    let token = read(&project.state().join("token"));
    assert!(
        stdout.contains(&format!("?token={}", token.trim())),
        "the command prints the dashboard address: {stdout}"
    );
    let log = read(&project.state().join("supervisor.log"));
    assert!(log.contains("stack started"), "{log}");
    assert!(
        !log.contains(token.trim()),
        "the log must not hold the token"
    );
    let supervisor = project.supervisor().expect("the supervisor holds the lock");
    assert!(supervisor.is_live && supervisor.identity.is_started);

    let down = project.run(&["down"]);

    assert!(down.status.success(), "{down:?}");
    assert!(
        text(&down.stdout).contains("supervisor stopped"),
        "{down:?}"
    );
    assert!(project.supervisor().is_none(), "the lock must go");
}

#[test]
#[ignore = "spawns real processes"]
fn a_second_up_is_refused_and_leaves_the_log_alone() {
    let project = Project::long_running();
    assert!(project.up_detached().status.success());
    let pid = project
        .supervisor()
        .expect("the supervisor holds the lock")
        .identity
        .pid;

    for second in [project.up_detached(), project.run(&["up", "--no-otel"])] {
        assert_eq!(second.status.code(), Some(1), "{second:?}");
        assert!(
            text(&second.stderr).contains(&format!("pid {pid}")),
            "the refusal names the live supervisor: {second:?}"
        );
    }
    let log = read(&project.state().join("supervisor.log"));
    assert!(log.contains("stack started"), "{log}");
}

#[test]
#[ignore = "spawns real processes"]
fn a_stack_that_fails_to_start_is_reported_with_its_reason() {
    let project = Project::new(r#"["lightshuttle-no-such-program"]"#);

    let up = project.up_detached();

    assert_eq!(up.status.code(), Some(1), "{up:?}");
    assert!(
        text(&up.stdout).contains("lightshuttle-no-such-program"),
        "the reason is relayed: {up:?}"
    );
    assert!(
        text(&up.stderr).contains("supervisor.log"),
        "the log is named: {up:?}"
    );
    assert!(project.supervisor().is_none(), "the lock must go");
}

/// Leading its own session is what keeps the hang-up of a terminal away.
#[test]
#[ignore = "spawns real processes"]
#[cfg(unix)]
fn the_supervisor_has_no_terminal_and_stops_on_sigterm() {
    let project = Project::long_running();
    assert!(project.up_detached().status.success());
    let supervisor = project.supervisor().expect("the supervisor holds the lock");
    let pid = supervisor.identity.pid.to_string();

    let ps = Command::new("ps")
        .args(["-o", "pgid=,tty=", "-p", &pid])
        .output()
        .expect("ps runs");
    let line = text(&ps.stdout);
    let mut fields = line.split_whitespace();
    assert_eq!(fields.next(), Some(pid.as_str()), "group leader: {line}");
    assert!(
        fields.next().is_some_and(|tty| tty.starts_with('?')),
        "no terminal: {line}"
    );

    assert!(supervisor.identity.terminate());
    let deadline = std::time::Instant::now() + WAIT;
    while project.supervisor().is_some() {
        assert!(std::time::Instant::now() < deadline, "SIGTERM is ignored");
        std::thread::sleep(Duration::from_millis(50));
    }
    let records = read(&project.state().join("processes.json"));
    assert!(!records.contains("worker"), "no process is left: {records}");
}
