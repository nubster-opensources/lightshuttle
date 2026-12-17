//! `HostRuntime` connects to the container daemon lazily, on first real
//! need, never at construction. A project made only of `process` resources
//! must be able to start without a container daemon running at all, and
//! must never create the per-project bridge network that only containers
//! need.
//!
//! # Which half of that needs a daemon, and which does not
//!
//! That nothing in `HostRuntime::start` and `stop` for a process reaches for
//! the daemon is proved **without** one, by
//! `a_process_resource_starts_and_stops_with_an_unreachable_daemon`: the
//! runtime is built around a client whose requests are all refused, the same
//! way on every operating system, so a code path that did reach for the
//! daemon fails there instead of quietly succeeding against whatever daemon
//! the machine happens to be running. That settles the network question by
//! implication, since creating a network is something only the daemon can do.
//!
//! The two network-shape tests confirm the same thing from the other side, by
//! looking at what the daemon actually holds. They need one, so they are
//! marked `#[ignore]` and run in the Docker job of the continuous
//! integration, like every other test in this crate that needs a daemon. They
//! used to fail loudly instead, which turned macOS and Windows red in the
//! ordinary test job for want of a daemon those runners never had.

use lightshuttle_runtime::InstanceScope;
use std::process::Command;
use std::time::Duration;

use lightshuttle_runtime::{HostRuntime, ResourceRuntime};
use lightshuttle_spec::{Argument, ContainerSpec, ImageSource, ProcessSpec, ResourceSpec};
use sysinfo::{Pid, ProcessRefreshKind, ProcessStatus, ProcessesToUpdate, System};

fn unique_project(prefix: &str) -> String {
    static COUNTER: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let seq = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    format!("lsonly-{prefix}-{}-{seq}", std::process::id())
}

fn network_exists(project: &str) -> bool {
    Command::new("docker")
        .args(["network", "inspect", &format!("lightshuttle-{project}")])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

/// RAII guard removing every container and the project network on drop.
struct Cleanup {
    project: String,
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        let label = format!("label=lightshuttle.project={}", self.project);
        if let Ok(listed) = Command::new("docker")
            .args(["ps", "-aq", "--filter", &label])
            .output()
        {
            for id in String::from_utf8_lossy(&listed.stdout).split_whitespace() {
                let _ = Command::new("docker").args(["rm", "-f", id]).output();
            }
        }
        let _ = Command::new("docker")
            .args(["network", "rm", &format!("lightshuttle-{}", self.project)])
            .output();
    }
}

/// Kills the process group a test started when dropped, so a failing
/// assertion cannot leave a `process` resource running.
///
/// [`Cleanup`] only removes containers and the network: it never reaches a
/// native process, which a test that panics before its own `stop` would leave
/// behind. It only kills when the number still names the process it was read
/// from; a recycled number belongs to someone else and is left alone.
struct KillOnDrop(Option<(u32, u64)>);

impl KillOnDrop {
    /// Arms the guard on the process the runtime recorded for `project`.
    fn for_project(runtime: &HostRuntime, project: &str) -> Self {
        let pid = runtime
            .processes()
            .recorded_processes(&InstanceScope::primary(project))
            .expect("the registry reads back")
            .first()
            .map(|process| process.pid)
            .expect("starting a process must record it");
        Self(start_time_of(pid).map(|started_at| (pid, started_at)))
    }
}

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        let Some((pid, started_at)) = self.0 else {
            return;
        };
        if start_time_of(pid) != Some(started_at) {
            return;
        }
        #[cfg(unix)]
        {
            let _ = Command::new("kill")
                .args(["-KILL", "--", &format!("-{pid}")])
                .status();
            let _ = Command::new("kill")
                .args(["-KILL", &pid.to_string()])
                .status();
        }
        #[cfg(windows)]
        {
            let _ = Command::new("taskkill")
                .args(["/PID", &pid.to_string(), "/T", "/F"])
                .output();
        }
    }
}

/// The start time of the live process `pid`, or `None` when it is not
/// running. A zombie does not count.
fn start_time_of(pid: u32) -> Option<u64> {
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

/// A command that stays up long enough for the assertions below, on either
/// platform.
///
/// `sh` is not on a Windows machine's search path, so a single hard-coded
/// command would have made this whole file fail there for a reason that has
/// nothing to do with what it tests.
#[cfg(unix)]
fn long_running_command() -> Vec<String> {
    vec!["sh".to_owned(), "-c".to_owned(), "sleep 30".to_owned()]
}

#[cfg(windows)]
fn long_running_command() -> Vec<String> {
    // `ping` with a count is the portable Windows wait: `timeout` refuses to
    // run when standard input is redirected, which is exactly how a test
    // harness runs it.
    vec![
        "cmd".to_owned(),
        "/C".to_owned(),
        "ping -n 31 127.0.0.1 >nul".to_owned(),
    ]
}

fn a_process(project: &str) -> ProcessSpec {
    ProcessSpec::new(
        format!("{project}_worker"),
        InstanceScope::primary(project),
        "worker".to_owned(),
        long_running_command(),
    )
}

fn a_container(project: &str) -> ContainerSpec {
    let mut spec = ContainerSpec::new(
        format!("{project}_app"),
        InstanceScope::primary(project),
        "app".to_owned(),
        ImageSource::Pull("alpine:3.20".to_owned()),
    );
    spec.command = Some(vec![
        Argument::literal("sh"),
        Argument::literal("-c"),
        Argument::literal("sleep 30"),
    ]);
    spec
}

/// Confirms from the daemon's side what
/// `a_process_resource_starts_and_stops_with_an_unreachable_daemon` establishes by implication: no bridge network exists for a project made
/// only of `process` resources.
#[tokio::test]
#[ignore = "requires a running Docker daemon"]
async fn a_process_only_project_creates_no_project_network() {
    let project = unique_project("bare");
    let _cleanup = Cleanup {
        project: project.clone(),
    };

    let tmp = tempfile::tempdir().expect("temp state root is created");
    let runtime = HostRuntime::connect(tmp.path()).expect("host runtime connects");

    runtime
        .start(&ResourceSpec::Process(a_process(&project)))
        .await
        .expect("a process-only resource starts without a network");
    let _process = KillOnDrop::for_project(&runtime, &project);

    assert!(
        !network_exists(&project),
        "a project made only of process resources must never create \
         `lightshuttle-{project}`"
    );
}

/// A process-only resource starts and stops on a runtime whose container
/// daemon is unreachable.
///
/// What this proves: with a daemon client that refuses every request, on any
/// operating system, `HostRuntime::start` and `stop` on a `process` resource
/// succeed, so nothing in that path needs the daemon. It does not prove that
/// `HostRuntime::connect` stays lazy; that is read off its body, and the path
/// `up` takes is covered by `daemon_unreachable.rs`.
#[tokio::test]
async fn a_process_resource_starts_and_stops_with_an_unreachable_daemon() {
    let project = unique_project("lazy");
    let tmp = tempfile::tempdir().expect("temp state root is created");

    let runtime = lightshuttle_runtime::testkit::host_runtime_with_unreachable_daemon(tmp.path())
        .expect("a runtime with an unreachable daemon is built");
    let id = runtime
        .start(&ResourceSpec::Process(a_process(&project)))
        .await
        .expect("starting a process-only resource must not need the daemon");
    let _process = KillOnDrop::for_project(&runtime, &project);

    runtime
        .stop(&id, Duration::from_millis(200))
        .await
        .expect("the process this test started stops");
}

/// The contrast to `a_process_only_project_creates_no_project_network`: a
/// project that does hold a container must still get its bridge network.
#[tokio::test]
#[ignore = "requires a running Docker daemon"]
async fn a_project_with_a_container_creates_the_project_network() {
    let project = unique_project("with-container");
    let _cleanup = Cleanup {
        project: project.clone(),
    };

    let tmp = tempfile::tempdir().expect("temp state root is created");
    let runtime = HostRuntime::connect(tmp.path()).expect("host runtime connects");

    runtime
        .start(&ResourceSpec::Container(a_container(&project)))
        .await
        .expect("a container resource starts");

    assert!(
        network_exists(&project),
        "a project holding a container must create `lightshuttle-{project}`"
    );
}

/// The same guarantee as the two `#[ignore]` tests above, proved at the level
/// the decision is actually taken, and without a daemon.
///
/// The network is created once, before anything starts, and only when the plan
/// holds a resource that needs one. Reading "this project holds a container"
/// off whether a container had *already* started would make the answer depend
/// on the order the plan happens to start things in: a process scheduled first
/// would be told to bind the loopback, and under a bare Linux engine no
/// container could then reach it.
#[tokio::test]
async fn a_process_only_plan_never_asks_for_a_project_network() {
    let manifest = lightshuttle_manifest::Manifest::parse(
        r#"
project:
  name: bare
resources:
  worker:
    process:
      command: ["node", "worker.js"]
"#,
    )
    .expect("a process-only manifest parses");

    let plan = lightshuttle_runtime::LifecyclePlan::from_manifest(&manifest).expect("plan builds");
    let runtime = lightshuttle_runtime::testkit::MockRuntime::new();
    let observer = runtime.clone();

    let (manager, _events) = lightshuttle_runtime::LifecycleManager::new(plan, runtime);
    manager.start_all().await.expect("the stack starts");

    assert!(
        observer.ensured_networks().is_empty(),
        "a project made only of process resources must never ask for a bridge \
         network; asked for: {:?}",
        observer.ensured_networks()
    );
}

/// The contrast, at the same level: a plan that does hold a container asks for
/// its network exactly once, before anything starts.
#[tokio::test]
async fn a_plan_holding_a_container_asks_for_its_network_once() {
    let manifest = lightshuttle_manifest::Manifest::parse(
        r#"
project:
  name: mixed
resources:
  api:
    container:
      image: alpine
  worker:
    process:
      command: ["node", "worker.js"]
"#,
    )
    .expect("a mixed manifest parses");

    let plan = lightshuttle_runtime::LifecyclePlan::from_manifest(&manifest).expect("plan builds");
    let runtime = lightshuttle_runtime::testkit::MockRuntime::new();
    let observer = runtime.clone();

    let (manager, _events) = lightshuttle_runtime::LifecycleManager::new(plan, runtime);
    manager.start_all().await.expect("the stack starts");

    assert_eq!(
        observer.ensured_networks(),
        vec!["mixed".to_owned()],
        "a project holding a container must ask for its network, once"
    );
}
