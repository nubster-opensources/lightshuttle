//! One supervisor per project: a second `lightshuttle up` of the same project
//! is refused, a dead supervisor's lock and survivors are taken over, and
//! `control.url` is only removed by the supervisor that wrote it.
//!
//! The manifest holds native `process` resources only, so no container daemon
//! is needed. The tests spawn and kill real processes, so they are `#[ignore]`d
//! from the default run. Signals cannot be raised reliably on Windows, so the
//! tests that need one are Unix only; the refusal and the takeover run on both.
//!
//! Run locally with:
//! `cargo test -p lightshuttle --test up_lock -- --ignored --nocapture`

#[path = "up_lock/detach.rs"]
mod detach;

use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use assert_cmd::cargo::cargo_bin;
use lightshuttle_runtime::ProcessRegistry;

const PROJECT: &str = "uplock";
const WAIT: Duration = Duration::from_secs(20);

/// A spawned `up` that is killed when the test ends, pass or fail.
struct Supervisor(Child);

impl Supervisor {
    fn id(&self) -> u32 {
        self.0.id()
    }
}

impl Drop for Supervisor {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn write_manifest(directory: &Path) {
    #[cfg(unix)]
    let command = r#"["sh", "-c", "exec sleep 300"]"#;
    #[cfg(windows)]
    let command = r#"["cmd", "/C", "ping -n 301 127.0.0.1 >nul"]"#;
    let manifest = format!(
        "project:\n  name: {PROJECT}\nresources:\n  worker:\n    process:\n      command: {command}\n"
    );
    std::fs::write(directory.join("lightshuttle.yml"), manifest).expect("manifest is written");
}

fn up_command(directory: &Path) -> Command {
    let mut command = Command::new(cargo_bin("lightshuttle"));
    command
        .args(["up", "--grace", "5s", "--no-otel"])
        .current_dir(directory)
        .stdin(Stdio::null());
    command
}

fn spawn_up(directory: &Path) -> Supervisor {
    Supervisor(
        up_command(directory)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("lightshuttle up spawns"),
    )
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

fn state_dir(directory: &Path) -> PathBuf {
    directory.join(".lightshuttle")
}

fn control_url_path(directory: &Path) -> PathBuf {
    state_dir(directory).join(PROJECT).join("control.url")
}

fn token_path(directory: &Path) -> PathBuf {
    state_dir(directory).join(PROJECT).join("token")
}

fn lock_path(directory: &Path) -> PathBuf {
    state_dir(directory).join(PROJECT).join("up.lock")
}

fn registry_path(directory: &Path) -> PathBuf {
    state_dir(directory).join(PROJECT).join("processes.json")
}

fn recorded_worker_pid(directory: &Path) -> Option<u32> {
    ProcessRegistry::for_project(directory, PROJECT)
        .records()
        .ok()?
        .into_iter()
        .find(|record| record.resource == "worker")
        .map(|record| record.pid)
}

fn is_alive(pid: u32) -> bool {
    #[cfg(unix)]
    {
        Command::new("kill")
            .args(["-0", &pid.to_string()])
            .stderr(Stdio::null())
            .status()
            .map(|status| status.success())
            .unwrap_or(false)
    }
    #[cfg(windows)]
    {
        Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/NH"])
            .output()
            .map(|output| String::from_utf8_lossy(&output.stdout).contains(&pid.to_string()))
            .unwrap_or(false)
    }
}

fn start_first_supervisor(directory: &Path) -> Supervisor {
    write_manifest(directory);
    let first = spawn_up(directory);
    assert!(
        wait_for(WAIT, || control_url_path(directory).exists()
            && recorded_worker_pid(directory).is_some()),
        "the first supervisor never became ready"
    );
    first
}

#[test]
#[ignore = "spawns and kills real processes"]
fn second_up_exits_naming_the_live_supervisor() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let first = start_first_supervisor(directory.path());
    let url_before = std::fs::read(control_url_path(directory.path())).expect("control.url");
    let registry_before = std::fs::read(registry_path(directory.path())).expect("processes.json");
    let worker = recorded_worker_pid(directory.path()).expect("worker is recorded");

    let second = up_command(directory.path())
        .output()
        .expect("the second up runs to completion");

    assert_eq!(
        second.status.code(),
        Some(1),
        "the second up must be refused"
    );
    let stderr = String::from_utf8_lossy(&second.stderr);
    assert!(
        stderr.contains(&first.id().to_string()),
        "stderr must name the live supervisor {}: {stderr}",
        first.id()
    );
    assert_eq!(
        std::fs::read(control_url_path(directory.path())).expect("control.url"),
        url_before
    );
    assert_eq!(
        std::fs::read(registry_path(directory.path())).expect("processes.json"),
        registry_before
    );
    assert!(is_alive(worker), "the first supervisor's worker must live");
}

#[test]
#[ignore = "spawns and kills real processes"]
fn up_takes_over_the_lock_of_a_killed_supervisor() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let mut first = start_first_supervisor(directory.path());
    assert!(
        lock_path(directory.path()).exists(),
        "the first supervisor must hold a lock"
    );
    first.0.kill().expect("the supervisor alone is killed");
    first.0.wait().expect("the supervisor is reaped");

    let second = spawn_up(directory.path());

    let second_pid = second.id();
    assert!(
        wait_for(WAIT, || std::fs::read_to_string(lock_path(
            directory.path()
        ))
        .is_ok_and(
            |content| content.contains(&format!("\"pid\":{second_pid}"))
        )),
        "the second supervisor never took the lock over"
    );
}

#[test]
#[ignore = "spawns and kills real processes"]
#[cfg(unix)]
fn up_reclaims_the_survivor_of_a_dead_supervisor() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let mut first = start_first_supervisor(directory.path());
    let survivor = recorded_worker_pid(directory.path()).expect("worker is recorded");
    first.0.kill().expect("the supervisor alone is killed");
    first.0.wait().expect("the supervisor is reaped");
    assert!(is_alive(survivor), "the worker outlives its supervisor");

    let _second = spawn_up(directory.path());

    assert!(
        wait_for(WAIT, || !is_alive(survivor)),
        "the survivor {survivor} must be reclaimed before the new start"
    );
    assert!(
        wait_for(WAIT, || recorded_worker_pid(directory.path())
            .is_some_and(|pid| pid != survivor)),
        "the registry must name the new worker"
    );
}

#[test]
#[ignore = "spawns and kills real processes"]
#[cfg(unix)]
fn first_supervisor_exit_keeps_a_rewritten_control_url() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let mut first = start_first_supervisor(directory.path());
    let foreign = "http://127.0.0.1:1/\n";
    std::fs::write(control_url_path(directory.path()), foreign).expect("control.url rewritten");

    send_interrupt(&first);

    assert!(
        wait_for(WAIT, || matches!(first.0.try_wait(), Ok(Some(_)))),
        "up did not exit after the interrupt"
    );
    assert_eq!(
        std::fs::read_to_string(control_url_path(directory.path())).expect("control.url survives"),
        foreign
    );
}

#[test]
#[ignore = "spawns and kills real processes"]
#[cfg(unix)]
fn clean_exit_removes_lock_and_control_url() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let mut first = start_first_supervisor(directory.path());
    assert!(
        lock_path(directory.path()).exists(),
        "the running supervisor must hold a lock"
    );

    send_interrupt(&first);

    assert!(
        wait_for(WAIT, || matches!(first.0.try_wait(), Ok(Some(_)))),
        "up did not exit after the interrupt"
    );
    assert!(!lock_path(directory.path()).exists(), "up.lock must go");
    assert!(
        !control_url_path(directory.path()).exists(),
        "control.url must go"
    );
    assert!(!token_path(directory.path()).exists(), "token must go");
}

fn run_down(directory: &Path) -> std::process::Output {
    Command::new(cargo_bin("lightshuttle"))
        .args(["down", "--grace", "2s"])
        .current_dir(directory)
        .output()
        .expect("lightshuttle down runs")
}

/// `down` ends the supervisor and not only its resources, so the next `up` is
/// not refused. Windows included: this path uses no signal.
#[test]
#[ignore = "spawns and kills real processes"]
fn down_stops_the_live_supervisor_through_its_control_plane() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let mut first = start_first_supervisor(directory.path());
    let worker = recorded_worker_pid(directory.path()).expect("worker is recorded");

    let down = run_down(directory.path());

    let stdout = String::from_utf8_lossy(&down.stdout);
    assert!(down.status.success(), "down failed: {down:?}");
    assert!(stdout.contains("supervisor stopped"), "{stdout}");
    let status = first.0.wait().expect("the supervisor is reaped");
    assert!(
        status.success(),
        "a requested stop is a clean exit: {status}"
    );
    assert!(!is_alive(worker), "the worker must be gone");
    for path in [lock_path, control_url_path, token_path] {
        let path = path(directory.path());
        assert!(!path.exists(), "{} must go", path.display());
    }
}

/// Without a usable control plane, the signal still ends the supervisor.
#[test]
#[ignore = "spawns and kills real processes"]
#[cfg(unix)]
fn down_falls_back_to_a_signal() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let mut first = start_first_supervisor(directory.path());
    std::fs::remove_file(token_path(directory.path())).expect("token is removed");

    let down = run_down(directory.path());

    assert!(down.status.success(), "down failed: {down:?}");
    let status = first.0.wait().expect("the supervisor is reaped");
    assert!(status.success(), "SIGTERM is a clean exit: {status}");
}

#[cfg(unix)]
fn send_interrupt(supervisor: &Supervisor) {
    let status = Command::new("kill")
        .args(["-INT", &supervisor.id().to_string()])
        .status()
        .expect("kill is on PATH");
    assert!(status.success(), "kill -INT failed");
}

/// The control plane address follows the manifest, not the current directory:
/// `up` and `restart` are run from two directories, neither of them the one of
/// the manifest.
#[test]
#[ignore = "spawns and kills real processes"]
fn restart_from_another_directory_reaches_the_instance_of_its_manifest() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let up_from = tempfile::tempdir().expect("temporary directory");
    let restart_from = tempfile::tempdir().expect("temporary directory");
    write_manifest(directory.path());
    let manifest = directory.path().join("lightshuttle.yml");
    let _up = Supervisor(
        Command::new(cargo_bin("lightshuttle"))
            .arg("--file")
            .arg(&manifest)
            .args(["up", "--grace", "5s", "--no-otel"])
            .current_dir(up_from.path())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("lightshuttle up spawns"),
    );
    assert!(
        wait_for(WAIT, || control_url_path(directory.path()).exists()
            && recorded_worker_pid(directory.path()).is_some()),
        "the supervisor never came up"
    );
    let pid_before = recorded_worker_pid(directory.path()).expect("worker is recorded");

    // The worker may still be on its way to healthy, when a restart is refused.
    let restarted = wait_for(WAIT, || {
        Command::new(cargo_bin("lightshuttle"))
            .arg("--file")
            .arg(&manifest)
            .args(["restart", "worker"])
            .current_dir(restart_from.path())
            .output()
            .expect("lightshuttle restart runs")
            .status
            .success()
    });

    assert!(restarted, "restart never reached the instance");
    assert_ne!(
        recorded_worker_pid(directory.path()),
        Some(pid_before),
        "the worker was restarted"
    );
    assert!(
        !up_from.path().join(".lightshuttle").exists(),
        "`up` leaves no state in the directory it is run from"
    );
}

/// The address `up` prints opens the dashboard; the bare one does not.
#[test]
#[ignore = "spawns and kills real processes"]
fn the_control_plane_opens_with_the_printed_token_only() {
    let directory = tempfile::tempdir().expect("temporary directory");
    write_manifest(directory.path());
    let mut up = Supervisor(
        up_command(directory.path())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("lightshuttle up spawns"),
    );
    let stdout = up.0.stdout.take().expect("stdout is piped");
    let printed = BufReader::new(stdout)
        .lines()
        .map(|line| line.expect("stdout is readable"))
        .find(|line| line.contains("?token="))
        .expect("up prints the address with its token");
    let token = std::fs::read_to_string(token_path(directory.path())).expect("token file");
    let token = token.trim();
    assert!(
        printed.contains(token),
        "the printed token is the recorded one"
    );
    let url = std::fs::read_to_string(control_url_path(directory.path())).expect("control.url");
    assert!(!url.contains(token), "control.url must not hold the token");
    let address = url
        .trim()
        .trim_start_matches("http://")
        .trim_end_matches('/');

    assert_eq!(http_status(address, "/api/resources", None), 401);
    assert_eq!(http_status(address, "/api/resources", Some(token)), 200);
    assert_eq!(http_status(address, &format!("/?token={token}"), None), 303);
}

fn http_status(address: &str, path: &str, token: Option<&str>) -> u16 {
    let authorization = token
        .map(|token| format!("Authorization: Bearer {token}\r\n"))
        .unwrap_or_default();
    let mut stream = TcpStream::connect(address).expect("control plane accepts");
    write!(
        stream,
        "GET {path} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n{authorization}\r\n"
    )
    .expect("request is sent");
    let mut status_line = String::new();
    BufReader::new(stream)
        .read_line(&mut status_line)
        .expect("response is readable");
    status_line
        .split(' ')
        .nth(1)
        .and_then(|code| code.parse().ok())
        .expect("an HTTP status")
}
