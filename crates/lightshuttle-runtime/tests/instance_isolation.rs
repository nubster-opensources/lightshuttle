//! Instance isolation against a real container daemon.
//!
//! The doubles in the other suites prove that every name, label and filter is
//! derived from the instance scope. They cannot prove that the daemon agrees:
//! that two instances of one manifest really run side by side, that tearing
//! one down really leaves the others alone, and that a container belonging to
//! someone else is really left untouched. Only a daemon answers that.
//!
//! Every test cleans up after itself through a guard that runs even when an
//! assertion panics, and every project name is unique to the run.
//!
//! Run with:
//! `cargo test -p lightshuttle-runtime --test instance_isolation -- --ignored`.

mod common;

use std::collections::HashSet;
use std::io::Read;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use lightshuttle_manifest::Manifest;
use lightshuttle_runtime::{
    DockerRuntime, HostRuntime, InstanceKey, InstanceScope, LifecycleError, LifecycleHandle,
    LifecycleManager, LifecyclePlan, ManagerHandle, RuntimeError, SweepPolicy, sweep_instance,
};

/// Generous deadline covering a cold image pull plus the first healthchecks.
const HEALTH_DEADLINE: Duration = Duration::from_secs(180);

/// Upper bound on the cleanup of an instance when its owner is dropped.
const CLEANUP_DEADLINE: Duration = Duration::from_secs(60);

/// Upper bound on one Docker CLI call that only reads.
const CALL_DEADLINE: Duration = Duration::from_secs(30);

/// Grace window for teardown.
const STOP_GRACE: Duration = Duration::from_secs(3);

/// The interpreter that runs the stand-in consumer on this platform.
#[cfg(windows)]
const PYTHON: &str = "python";
#[cfg(not(windows))]
const PYTHON: &str = "python3";

/// Port a process of the primary instance declares. A fork must not use it.
const DECLARED_PROCESS_PORT: u16 = 3000;

/// A port the host holds nothing on right now.
fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .expect("an ephemeral port is bound")
        .local_addr()
        .expect("the bound address is read")
        .port()
}

/// A fork of `project` under the key `key`.
fn fork_of(project: &str, key: &str) -> InstanceScope {
    let key = InstanceKey::parse(key).expect("the key is valid");
    InstanceScope::keyed(project, key, PathBuf::from("/work/tree"))
}

/// Removes everything the listed instances left on the daemon, even after a
/// failed assertion: containers, networks and volumes, found by label so the
/// guard needs no knowledge of how names are derived.
struct InstancesCleanup {
    effective_names: Vec<String>,
}

impl InstancesCleanup {
    fn new(scopes: &[&InstanceScope]) -> Self {
        Self {
            effective_names: scopes.iter().map(|scope| scope.effective_name()).collect(),
        }
    }
}

impl Drop for InstancesCleanup {
    fn drop(&mut self) {
        // One budget for the whole cleanup: a daemon that stopped answering
        // must cost a bounded wait, never a hung test run.
        let deadline = Instant::now() + CLEANUP_DEADLINE;
        for name in &self.effective_names {
            let filter = format!("label=lightshuttle.project={name}");
            for id in docker_lines_within(&["ps", "-aq", "--filter", &filter], deadline) {
                let _ = docker_within(&["rm", "-f", "-v", &id], deadline);
            }
            for id in docker_lines_within(&["network", "ls", "-q", "--filter", &filter], deadline) {
                let _ = docker_within(&["network", "rm", &id], deadline);
            }
            for volume in
                docker_lines_within(&["volume", "ls", "-q", "--filter", &filter], deadline)
            {
                let _ = docker_within(&["volume", "rm", "-f", &volume], deadline);
            }
        }
    }
}

/// Runs the Docker CLI with `args` and returns what it printed on its standard
/// output, or `None` when it could not be run, failed to start or did not end
/// before `deadline`. A process still running at the deadline is killed.
fn docker_within(args: &[&str], deadline: Instant) -> Option<String> {
    let mut child = Command::new("docker")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut text = String::new();
        let _ = stdout.read_to_string(&mut text);
        text
    });
    let ended = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Ok(None) | Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    let text = reader.join().ok()?;
    ended.map(|_| text)
}

/// The non-empty lines the Docker CLI prints for `args`, within `deadline`.
fn docker_lines_within(args: &[&str], deadline: Instant) -> Vec<String> {
    docker_within(args, deadline)
        .map(|text| {
            text.lines()
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// The non-empty lines the Docker CLI prints for `args`.
fn docker_lines(args: &[&str]) -> Vec<String> {
    docker_lines_within(args, Instant::now() + CALL_DEADLINE)
}

/// Names of the containers labelled as belonging to `effective_name`, running
/// or not.
fn container_names(effective_name: &str) -> Vec<String> {
    docker_lines(&[
        "ps",
        "-a",
        "--filter",
        &format!("label=lightshuttle.project={effective_name}"),
        "--format",
        "{{.Names}}",
    ])
}

/// Names of the containers of `effective_name` that are running right now.
fn running_container_names(effective_name: &str) -> Vec<String> {
    docker_lines(&[
        "ps",
        "--filter",
        &format!("label=lightshuttle.project={effective_name}"),
        "--format",
        "{{.Names}}",
    ])
}

/// Whether a network labelled as belonging to `effective_name` exists.
fn network_exists_for(effective_name: &str) -> bool {
    !docker_lines(&[
        "network",
        "ls",
        "-q",
        "--filter",
        &format!("label=lightshuttle.project={effective_name}"),
    ])
    .is_empty()
}

/// Names of the networks labelled as belonging to `effective_name`.
fn network_names_for(effective_name: &str) -> Vec<String> {
    docker_lines(&[
        "network",
        "ls",
        "--filter",
        &format!("label=lightshuttle.project={effective_name}"),
        "--format",
        "{{.Name}}",
    ])
}

/// Whether a working Python interpreter is on the path. The Windows Store stub
/// answers with a failure status and no version, and counts as absent.
fn python_available() -> bool {
    Command::new(PYTHON)
        .arg("--version")
        .output()
        .map(|output| {
            output.status.success()
                && (String::from_utf8_lossy(&output.stdout).starts_with("Python")
                    || String::from_utf8_lossy(&output.stderr).starts_with("Python"))
        })
        .unwrap_or(false)
}

/// A running instance: its manager, a handle on it, and the state directory
/// its processes use.
///
/// Dropping it stops the instance, so a native process is never left running
/// when an assertion panics: the runtime does not kill its processes on drop.
struct Instance {
    manager: Arc<LifecycleManager<HostRuntime>>,
    handle: ManagerHandle<HostRuntime>,
    expected_resources: usize,
    _state_root: tempfile::TempDir,
}

impl Drop for Instance {
    fn drop(&mut self) {
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            eprintln!("cleanup: no runtime to stop the instance on; relying on the label guard");
            return;
        };
        if handle.runtime_flavor() != tokio::runtime::RuntimeFlavor::MultiThread {
            eprintln!("cleanup: runtime cannot block; relying on the label guard");
            return;
        }
        let manager = Arc::clone(&self.manager);
        tokio::task::block_in_place(|| {
            let stopped = handle.block_on(tokio::time::timeout(
                CLEANUP_DEADLINE,
                manager.stop_all(STOP_GRACE),
            ));
            if stopped.is_err() {
                eprintln!(
                    "cleanup: stopping the instance took over {CLEANUP_DEADLINE:?}; relying on the label guard"
                );
            }
        });
    }
}

/// Builds the plan of `yaml` inside `scope`, without starting anything.
fn build_instance(yaml: &str, scope: &InstanceScope) -> Instance {
    let manifest = Manifest::parse(yaml).expect("manifest parses");
    let plan = LifecyclePlan::from_manifest_in(&manifest, scope.clone()).expect("plan builds");
    let state_root = tempfile::tempdir().expect("temp state root is created");
    let runtime = HostRuntime::connect(state_root.path()).expect("host runtime connects");
    let (manager, _events) = LifecycleManager::new(plan, runtime);
    let manager = Arc::new(manager);
    let handle = ManagerHandle::new(Arc::clone(&manager));
    Instance {
        manager,
        handle,
        expected_resources: manifest.resources.len(),
        _state_root: state_root,
    }
}

impl Instance {
    /// The host address `resource` is published on, once it has started.
    async fn address_of(&self, resource: &str) -> (String, u16) {
        let view = self.handle.get(resource).await.expect("resource is known");
        let address = view
            .addresses
            .first()
            .unwrap_or_else(|| panic!("`{resource}` publishes no address"));
        (address.host.clone(), address.port)
    }

    /// Waits until every resource of the instance reports healthy.
    async fn wait_until_healthy(&self) -> Result<(), String> {
        let deadline = tokio::time::Instant::now() + HEALTH_DEADLINE;
        loop {
            let views = self
                .handle
                .list()
                .await
                .map_err(|error| error.to_string())?;
            if views.len() == self.expected_resources && views.iter().all(|view| view.healthy) {
                return Ok(());
            }
            if tokio::time::Instant::now() >= deadline {
                let states: Vec<String> = views
                    .iter()
                    .map(|view| format!("{}={:?}", view.name, view.status))
                    .collect();
                return Err(format!("not healthy in time: {}", states.join(", ")));
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }
}

/// A postgres database and a container that reaches it by its alias.
fn container_stack(project: &str, database_port: u16) -> String {
    format!(
        r#"
project:
  name: {project}
resources:
  db:
    postgres:
      version: '16'
      password: pw
      port: {database_port}
  app:
    container:
      image: alpine:3.20
      command: ["sh", "-c", "sleep 300"]
      depends_on: [db]
      env:
        DB_HOST: "${{resources.db.host}}"
      healthcheck:
        test: ["CMD-SHELL", "ping -c1 -W2 $DB_HOST || exit 1"]
        interval: "1s"
        timeout: "5s"
        retries: 20
        start_period: "1s"
"#
    )
}

/// A postgres database and a native process that opens a real connection to
/// it before it starts listening on the port the runtime gives it.
fn process_stack(project: &str, database_port: u16) -> String {
    let consumer = "import os,socket,time;\
        socket.create_connection((os.environ['DB_HOST'],int(os.environ['DB_PORT'])),5).close();\
        s=socket.socket();\
        s.bind((os.environ['LIGHTSHUTTLE_BIND_ADDRESS'],int(os.environ['PORT'])));\
        s.listen();time.sleep(120)";
    format!(
        r#"
project:
  name: {project}
resources:
  db:
    postgres:
      version: '16'
      password: pw
      port: {database_port}
  consumer:
    process:
      command: ["{PYTHON}", "-c", "{consumer}"]
      port: {DECLARED_PROCESS_PORT}
      depends_on: [db]
      env:
        DB_HOST: "${{resources.db.host}}"
        DB_PORT: "${{resources.db.port}}"
"#
    )
}

/// A single alpine container, for the ownership scenario.
fn lone_container_stack(project: &str) -> String {
    format!(
        r#"
project:
  name: {project}
resources:
  db:
    container:
      image: alpine:3.20
      command: ["sh", "-c", "sleep 300"]
"#
    )
}

/// The primary and two forks of one manifest start together, all healthy,
/// and share no container name and no host port.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires a running Docker daemon"]
async fn two_forks_and_the_primary_run_side_by_side_healthy() {
    if !common::docker_available() {
        eprintln!("skipping: docker not available");
        return;
    }

    let project = common::unique_project("side");
    let scopes = [
        InstanceScope::primary(&project),
        fork_of(&project, "a"),
        fork_of(&project, "b"),
    ];
    let _cleanup = InstancesCleanup::new(&[&scopes[0], &scopes[1], &scopes[2]]);

    let yaml = container_stack(&project, free_port());
    let instances: Vec<Instance> = scopes
        .iter()
        .map(|scope| build_instance(&yaml, scope))
        .collect();

    let (first, second, third) = tokio::join!(
        instances[0].manager.start_all(),
        instances[1].manager.start_all(),
        instances[2].manager.start_all(),
    );
    let started = [first, second, third];
    for (scope, outcome) in scopes.iter().zip(&started) {
        if let Err(error) = outcome {
            panic!("`{}` did not start: {error:?}", scope.effective_name());
        }
    }
    for (scope, instance) in scopes.iter().zip(&instances) {
        instance
            .wait_until_healthy()
            .await
            .unwrap_or_else(|reason| panic!("`{}`: {reason}", scope.effective_name()));
    }

    let mut every_name: Vec<String> = Vec::new();
    for scope in &scopes {
        let names = container_names(&scope.effective_name());
        assert_eq!(
            names.len(),
            2,
            "`{}` must own exactly its two containers, got {names:?}",
            scope.effective_name()
        );
        for resource in ["db", "app"] {
            assert!(
                names.contains(&scope.container_name(resource)),
                "`{}` must own `{}`, got {names:?}",
                scope.effective_name(),
                scope.container_name(resource)
            );
        }
        every_name.extend(names);
    }
    let distinct: HashSet<&String> = every_name.iter().collect();
    assert_eq!(
        distinct.len(),
        every_name.len(),
        "no container name may be shared: {every_name:?}"
    );

    let mut networks: Vec<String> = Vec::new();
    for scope in &scopes {
        let found = network_names_for(&scope.effective_name());
        assert_eq!(
            found.len(),
            1,
            "`{}` must own exactly one network, got {found:?}",
            scope.effective_name()
        );
        networks.extend(found);
    }
    let distinct_networks: HashSet<&String> = networks.iter().collect();
    assert_eq!(
        distinct_networks.len(),
        3,
        "the three instances need three distinct networks: {networks:?}"
    );

    let mut ports: Vec<u16> = Vec::new();
    for instance in &instances {
        ports.push(instance.address_of("db").await.1);
    }
    let distinct_ports: HashSet<&u16> = ports.iter().collect();
    assert_eq!(
        distinct_ports.len(),
        ports.len(),
        "no host port may be shared: {ports:?}"
    );

    for instance in &instances {
        instance
            .manager
            .stop_all(STOP_GRACE)
            .await
            .expect("instance stops");
    }
}

/// Tearing the primary down sweeps its own containers and nothing else: both
/// forks keep running, healthy, on their own network.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires a running Docker daemon"]
async fn tearing_down_the_primary_leaves_every_fork_running() {
    if !common::docker_available() {
        eprintln!("skipping: docker not available");
        return;
    }

    let project = common::unique_project("sweep");
    let scopes = [
        InstanceScope::primary(&project),
        fork_of(&project, "a"),
        fork_of(&project, "b"),
    ];
    let _cleanup = InstancesCleanup::new(&[&scopes[0], &scopes[1], &scopes[2]]);

    let yaml = container_stack(&project, free_port());
    let instances: Vec<Instance> = scopes
        .iter()
        .map(|scope| build_instance(&yaml, scope))
        .collect();
    let (first, second, third) = tokio::join!(
        instances[0].manager.start_all(),
        instances[1].manager.start_all(),
        instances[2].manager.start_all(),
    );
    for (scope, outcome) in scopes.iter().zip([first, second, third]) {
        if let Err(error) = outcome {
            panic!("`{}` did not start: {error:?}", scope.effective_name());
        }
    }
    for instance in &instances {
        instance
            .wait_until_healthy()
            .await
            .expect("every instance is healthy before the teardown");
    }

    let report = sweep_instance(
        instances[0].manager.runtime(),
        &scopes[0],
        SweepPolicy::with_grace(STOP_GRACE),
    )
    .await;

    assert!(
        report.failures.is_empty(),
        "the sweep of the primary must not fail: {:?}",
        report.failures
    );
    assert!(
        container_names(&scopes[0].effective_name()).is_empty(),
        "the primary must be gone"
    );
    assert!(
        !network_exists_for(&scopes[0].effective_name()),
        "the network of the primary must be gone"
    );
    for fork in &scopes[1..] {
        let name = fork.effective_name();
        let running = running_container_names(&name);
        assert_eq!(
            running.len(),
            2,
            "`{name}` must keep both containers running, got {running:?}"
        );
        assert!(
            network_exists_for(&name),
            "the network of `{name}` must still exist"
        );
    }
    for instance in &instances[1..] {
        instance
            .wait_until_healthy()
            .await
            .expect("a fork is still healthy after the primary went down");
    }

    for instance in &instances[1..] {
        instance
            .manager
            .stop_all(STOP_GRACE)
            .await
            .expect("fork stops");
    }
}

/// A native process of a fork consuming a container of the fork is given the
/// real published port of that container, and really connects to it.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires a running Docker daemon"]
async fn a_process_consuming_a_forked_container_gets_the_real_port() {
    if !common::docker_available() {
        eprintln!("skipping: docker not available");
        return;
    }

    if !python_available() {
        eprintln!("skipping: `{PYTHON}` is not available on this machine");
        return;
    }

    let project = common::unique_project("proc");
    let fork = fork_of(&project, "k");
    let _cleanup = InstancesCleanup::new(&[&fork]);

    let declared_database_port = free_port();
    let yaml = process_stack(&project, declared_database_port);
    let instance = build_instance(&yaml, &fork);

    instance
        .manager
        .start_all()
        .await
        .unwrap_or_else(|error| panic!("the fork did not start: {error:?}"));
    instance
        .wait_until_healthy()
        .await
        .unwrap_or_else(|reason| panic!("{reason}"));

    let (database_host, database_port) = instance.address_of("db").await;
    assert_ne!(database_port, 0, "the port is read back after the start");
    assert_ne!(
        database_port, declared_database_port,
        "a fork never keeps the declared host port"
    );
    let (process_host, process_port) = instance.address_of("consumer").await;
    assert_ne!(
        process_port, DECLARED_PROCESS_PORT,
        "a fork process listens on the port it was given, not the declared one"
    );

    for (host, port) in [(database_host, database_port), (process_host, process_port)] {
        tokio::time::timeout(
            Duration::from_secs(5),
            tokio::net::TcpStream::connect((host.as_str(), port)),
        )
        .await
        .unwrap_or_else(|_| panic!("connecting to {host}:{port} timed out"))
        .unwrap_or_else(|error| panic!("connecting to {host}:{port} failed: {error}"));
    }

    instance
        .manager
        .stop_all(STOP_GRACE)
        .await
        .expect("fork stops");
}

/// A container that already carries the name a fork wants, but belongs to
/// another instance, is refused and left exactly as it was.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires a running Docker daemon"]
async fn a_container_of_another_instance_is_never_removed() {
    if !common::docker_available() {
        eprintln!("skipping: docker not available");
        return;
    }

    let project = common::unique_project("alien");
    let fork = fork_of(&project, "k");
    let other_owner = format!("{project}.other");
    let _cleanup = InstancesCleanup::new(&[&fork]);
    let _alien_cleanup = AlienCleanup {
        name: fork.container_name("db"),
    };

    let alien = fork.container_name("db");
    let created = Command::new("docker")
        .args([
            "run",
            "-d",
            "--name",
            &alien,
            "--label",
            &format!("lightshuttle.project={other_owner}"),
            "alpine:3.20",
            "sh",
            "-c",
            "sleep 300",
        ])
        .output()
        .expect("docker runs");
    assert!(
        created.status.success(),
        "the foreign container must be created: {}",
        String::from_utf8_lossy(&created.stderr)
    );
    let identifier_before = String::from_utf8_lossy(&created.stdout).trim().to_owned();

    let instance = build_instance(&lone_container_stack(&project), &fork);
    let error = instance
        .manager
        .start_all()
        .await
        .expect_err("the fork must not take over a container it does not own");

    assert!(
        matches!(
            &error,
            LifecycleError::Start {
                source: RuntimeError::NotOwned { owner, .. },
                ..
            } if *owner == other_owner
        ),
        "the refusal must be `NotOwned` and name the owner `{other_owner}`: {error:?}"
    );
    let identifiers = docker_lines(&["ps", "-q", "--filter", &format!("name=^{alien}$")]);
    assert_eq!(
        identifiers.len(),
        1,
        "the foreign container must still be running, got {identifiers:?}"
    );
    assert!(
        identifier_before.starts_with(&identifiers[0]),
        "it must be the very same container: {identifier_before} vs {identifiers:?}"
    );
}

/// The instances of a stack are found by label from anywhere, and a key already
/// used from another directory is refused without touching the fork that has it.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires a running Docker daemon"]
async fn a_key_used_from_another_directory_is_refused_and_its_fork_left_alone() {
    if !common::docker_available() {
        eprintln!("skipping: docker not available");
        return;
    }

    let project = common::unique_project("samekey");
    let primary = InstanceScope::primary(&project);
    let fork = fork_of(&project, "k");
    let _cleanup = InstancesCleanup::new(&[&primary, &fork]);
    let yaml = lone_container_stack(&project);
    let running = [&primary, &fork].map(|scope| build_instance(&yaml, scope));
    for instance in &running {
        instance.manager.start_all().await.expect("instance starts");
    }

    let listed = DockerRuntime::connect()
        .expect("docker connects")
        .list_instances(&project)
        .await
        .expect("instances are listed");
    let scopes: Vec<_> = listed.iter().map(|instance| &instance.scope).collect();
    assert_eq!(scopes, [&primary, &fork]);
    for instance in &listed {
        assert_eq!(instance.containers.len(), 1, "{instance:?}");
        assert_eq!(instance.containers[0].resource, "db");
    }

    let before = docker_lines(&["ps", "-q", "--filter", &format!("name=^{project}.k_db$")]);
    assert_eq!(before.len(), 1);
    let elsewhere = InstanceScope::keyed(
        &project,
        InstanceKey::parse("k").expect("the key is valid"),
        PathBuf::from("/work/other"),
    );
    let intruder = build_instance(&yaml, &elsewhere);
    let error = intruder
        .manager
        .start_all()
        .await
        .expect_err("the key is taken");
    assert!(
        matches!(
            &error,
            LifecycleError::Start {
                source: RuntimeError::InstanceKeyTaken { directory, .. },
                ..
            } if directory == Path::new("/work/tree")
        ),
        "the refusal must name the directory of the first fork: {error:?}"
    );
    drop(intruder);
    let after = docker_lines(&["ps", "-q", "--filter", &format!("name=^{project}.k_db$")]);
    assert_eq!(after, before, "the first fork must be left alone");
    assert!(network_exists_for(&fork.effective_name()));
}

/// Removes the foreign container created by a test, whatever its labels.
struct AlienCleanup {
    name: String,
}

impl Drop for AlienCleanup {
    fn drop(&mut self) {
        let _ = docker_within(
            &["rm", "-f", "-v", &self.name],
            Instant::now() + CLEANUP_DEADLINE,
        );
    }
}
