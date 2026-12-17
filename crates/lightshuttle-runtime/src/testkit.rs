//! Test helpers for downstream crates and integration tests.
//!
//! Provides [`MockRuntime`](crate::testkit::MockRuntime), an in-memory [`crate::ResourceRuntime`] that
//! requires no Docker daemon. Use it to test lifecycle logic, control-plane
//! handlers, and any code that depends on [`crate::LifecycleManager`] without
//! involving real containers.
//!
//! ## Behaviour
//!
//! - Every container transitions from [`crate::ContainerStatus::Starting`] to
//!   [`crate::ContainerStatus::Healthy`] 30 ms after `start` returns.
//! - Calling [`MockRuntime::fail_on`](crate::testkit::MockRuntime::fail_on) configures one resource name as a failure
//!   target: `start` returns [`crate::RuntimeError::InvalidSpec`] for that
//!   name and leaves the mock state unmodified.
//! - [`MockRuntime::exit_with`](crate::testkit::MockRuntime::exit_with) ends a
//!   started resource on its own, and
//!   [`MockRuntime::exit_on_stop`](crate::testkit::MockRuntime::exit_on_stop)
//!   makes a requested stop end it too; both are observed through
//!   [`crate::ResourceRuntime::wait_exit`].
//! - `MockRuntime` is cheap to clone: every internal field is an
//!   `Arc<Mutex<_>>`, so a test can hold an observer clone for introspection
//!   after the manager has consumed the original instance.
//!
//! ## Example
//!
//! ```rust,no_run
//! use lightshuttle_runtime::{LifecyclePlan, LifecycleManager};
//! use lightshuttle_runtime::testkit::MockRuntime;
//! use lightshuttle_manifest::Manifest;
//!
//! # #[tokio::main]
//! # async fn main() -> Result<(), Box<dyn std::error::Error>> {
//! let manifest = Manifest::parse(
//!     "project:\n  name: t\nresources:\n  db:\n    postgres:\n      version: \"16\"\n"
//! )?;
//! let plan = LifecyclePlan::from_manifest(&manifest)?;
//! let mock = MockRuntime::new();
//! let (manager, _events) = LifecycleManager::new(plan, mock.clone());
//!
//! manager.start_all().await?;
//! assert_eq!(mock.started_resources(), vec!["t_db"]);
//! # Ok(())
//! # }
//! ```

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::time::Instant;

use futures::stream::{Stream, StreamExt};

use crate::docker::DockerRuntime;
use crate::error::RuntimeError;
use crate::host_runtime::HostRuntime;
use crate::runtime::{
    ContainerStatus, LogChunk, LogChunkStream, PublishedPort, ResourceId, ResourceRuntime,
};
use crate::sync::lock_ignoring_poison;
use lightshuttle_spec::{ContainerSpec, InstanceScope, ProcessSpec, ResourceSpec};

/// First of the host ports the mock hands out for a binding declared on `0`.
const MOCK_FREE_PORT_BASE: u16 = 49_152;

/// In-memory [`ResourceRuntime`] for tests.
///
/// Every container becomes [`ContainerStatus::Healthy`] 30 ms after
/// `start`, unless its name is configured as a failure target via
/// [`MockRuntime::fail_on`](crate::testkit::MockRuntime::fail_on).
#[derive(Clone)]
pub struct MockRuntime {
    state: Arc<Mutex<HashMap<String, MockContainer>>>,
    fail_on: Arc<Mutex<Option<String>>>,
    fail_stop_on: Arc<Mutex<Option<String>>>,
    start_order: Arc<Mutex<Vec<String>>>,
    stop_order: Arc<Mutex<Vec<String>>>,
    remove_order: Arc<Mutex<Vec<String>>>,
    call_journal: Arc<Mutex<Vec<String>>>,
    started_specs: Arc<Mutex<Vec<ContainerSpec>>>,
    started_processes: Arc<Mutex<Vec<ProcessSpec>>>,
    ensured_networks: Arc<Mutex<Vec<String>>>,
    daemon: Arc<Mutex<DaemonKind>>,
    exits: Arc<Mutex<HashMap<String, Option<i32>>>>,
    exit_on_stop: Arc<Mutex<bool>>,
    start_delays: Arc<Mutex<HashMap<String, Duration>>>,
    start_thread_blocks: Arc<Mutex<HashMap<String, Duration>>>,
    fail_wait_exit_on: Arc<Mutex<Option<String>>>,
    health_holds: Arc<Mutex<HashMap<String, Duration>>>,
    health_delays: Arc<Mutex<HashMap<String, Duration>>>,
    stop_holds: Arc<Mutex<HashMap<String, Duration>>>,
    create_suspensions: Arc<Mutex<HashMap<String, Duration>>>,
    stop_graces: Arc<Mutex<Vec<(String, Duration)>>>,
    torn_down_networks: Arc<Mutex<Vec<String>>>,
    published: Arc<Mutex<HashMap<String, Vec<PublishedPort>>>>,
    published_ports_calls: Arc<Mutex<usize>>,
    held_host_ports: Arc<Mutex<Vec<u16>>>,
    removed_scopes: Arc<Mutex<Vec<(String, String)>>>,
    health_failures: Arc<Mutex<HashMap<String, HealthFailure>>>,
}

/// How a process of a fork fails the wait for its reserved port.
#[derive(Clone, Copy)]
enum HealthFailure {
    /// The process runs but listens on another port.
    NotListening { port: u16 },
    /// The process ended while waited for.
    ExitedOnReservedPort { port: u16, exit_code: Option<i32> },
}

/// Which kind of container daemon a [`MockRuntime`] stands in for.
///
/// The distinction exists because the two answer differently on one precise
/// question: where a native process must bind for containers to reach it. A
/// process bound to loopback is reachable from a container under Docker
/// Desktop and unreachable under a Linux engine, which was measured rather
/// than assumed. Tests need to exercise both without two machines.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DaemonKind {
    /// A Docker Desktop daemon, running containers inside a virtual machine.
    DockerDesktop,
    /// A native Linux engine, reachable through the project network gateway.
    Linux {
        /// Gateway address of the project network.
        gateway: IpAddr,
    },
}

struct MockContainer {
    name: String,
    status: ContainerStatus,
    started_at: Instant,
    healthy_after: Duration,
    /// Whether the spec declared a healthcheck (always false for a process).
    has_probe: bool,
}

impl MockRuntime {
    /// Build a fresh runtime with empty state.
    #[must_use]
    pub fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(HashMap::new())),
            fail_on: Arc::new(Mutex::new(None)),
            fail_stop_on: Arc::new(Mutex::new(None)),
            start_order: Arc::new(Mutex::new(Vec::new())),
            stop_order: Arc::new(Mutex::new(Vec::new())),
            remove_order: Arc::new(Mutex::new(Vec::new())),
            call_journal: Arc::new(Mutex::new(Vec::new())),
            started_specs: Arc::new(Mutex::new(Vec::new())),
            started_processes: Arc::new(Mutex::new(Vec::new())),
            ensured_networks: Arc::new(Mutex::new(Vec::new())),
            daemon: Arc::new(Mutex::new(DaemonKind::DockerDesktop)),
            exits: Arc::new(Mutex::new(HashMap::new())),
            exit_on_stop: Arc::new(Mutex::new(false)),
            start_delays: Arc::new(Mutex::new(HashMap::new())),
            start_thread_blocks: Arc::new(Mutex::new(HashMap::new())),
            fail_wait_exit_on: Arc::new(Mutex::new(None)),
            health_holds: Arc::new(Mutex::new(HashMap::new())),
            health_delays: Arc::new(Mutex::new(HashMap::new())),
            stop_holds: Arc::new(Mutex::new(HashMap::new())),
            create_suspensions: Arc::new(Mutex::new(HashMap::new())),
            stop_graces: Arc::new(Mutex::new(Vec::new())),
            torn_down_networks: Arc::new(Mutex::new(Vec::new())),
            published: Arc::new(Mutex::new(HashMap::new())),
            published_ports_calls: Arc::new(Mutex::new(0)),
            held_host_ports: Arc::new(Mutex::new(Vec::new())),
            removed_scopes: Arc::new(Mutex::new(Vec::new())),
            health_failures: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Make this runtime stand in for `kind` of daemon.
    ///
    /// Only affects answers that genuinely differ between the two, which for
    /// now means [`ResourceRuntime::process_bind_address`].
    pub fn simulate_daemon(&self, kind: DaemonKind) {
        *lock_ignoring_poison(&self.daemon) = kind;
    }

    /// The daemon this runtime currently stands in for.
    #[must_use]
    pub fn simulated_daemon(&self) -> DaemonKind {
        *lock_ignoring_poison(&self.daemon)
    }

    /// Configure the runtime to reject `start` for the resource whose
    /// [`lightshuttle_spec::ContainerSpec`]`::name` field equals `name`.
    ///
    /// Only one failure target can be active at a time; calling this method
    /// again overwrites the previous value.
    pub fn fail_on(&self, name: &str) {
        *lock_ignoring_poison(&self.fail_on) = Some(name.to_owned());
    }

    /// Configure the runtime to reject `stop` for the resource whose
    /// container name equals `name`, the value [`Self::fail_on`] takes.
    ///
    /// Only one target can be active at a time; calling this method again
    /// overwrites the previous value. The container keeps running.
    pub fn fail_stop_on(&self, name: &str) {
        *lock_ignoring_poison(&self.fail_stop_on) = Some(name.to_owned());
    }

    /// End the simulated resource named `name` on its own, as if it had
    /// returned `code`, or had been ended by a signal when `code` is `None`.
    ///
    /// `name` is the container name, the same value [`Self::fail_on`] takes
    /// and [`Self::started_resources`] lists. The resource must have been
    /// started; a name that never started is ignored. The end is observed by
    /// [`ResourceRuntime::wait_exit`], and a resource still waiting for its
    /// health then sees it exited instead of becoming healthy. Starting the
    /// same name again clears the recorded end.
    pub fn exit_with(&self, name: &str, code: Option<i32>) {
        let mut state = lock_ignoring_poison(&self.state);
        let Some(container) = state.values_mut().find(|container| container.name == name) else {
            return;
        };
        container.status = ContainerStatus::Stopped { exit_code: code };
        lock_ignoring_poison(&self.exits).insert(name.to_owned(), code);
    }

    /// Make every later [`ResourceRuntime::stop`] also end the resource, so
    /// that [`ResourceRuntime::wait_exit`] resolves with code `0`, as a real
    /// daemon does when a container is stopped. Off by default.
    pub fn exit_on_stop(&self, enabled: bool) {
        *lock_ignoring_poison(&self.exit_on_stop) = enabled;
    }

    /// Make [`ResourceRuntime::wait_exit`] fail for the container named
    /// `name`, as a daemon that cannot be reached for a moment does.
    ///
    /// `name` is the container name, the same value [`Self::fail_on`] takes.
    /// Only one target can be active at a time; calling this method again
    /// overwrites the previous value. The container itself is untouched.
    pub fn fail_wait_exit_on(&self, name: &str) {
        *lock_ignoring_poison(&self.fail_wait_exit_on) = Some(name.to_owned());
    }

    /// Make [`ResourceRuntime::start`] of the container named `name` take
    /// `delay` to return, so a test can hold a resource in
    /// [`crate::ResourceStatus::Starting`] for as long as it needs.
    ///
    /// `name` is the container name, the same value [`Self::fail_on`] takes.
    /// The delay applies to every later start of that name.
    pub fn delay_start_of(&self, name: &str, delay: Duration) {
        lock_ignoring_poison(&self.start_delays).insert(name.to_owned(), delay);
    }

    /// Makes [`ResourceRuntime::start`] of the container named `name` block
    /// its worker thread for `duration` before the container exists, as a
    /// synchronous process spawn does. Unlike [`Self::delay_start_of`] the
    /// block holds no await point, so cancelling the start cannot interrupt
    /// it: the container appears only once the block ends.
    ///
    /// `name` is the container name, the same value [`Self::fail_on`] takes.
    pub fn block_thread_during_start_of(&self, name: &str, duration: Duration) {
        lock_ignoring_poison(&self.start_thread_blocks).insert(name.to_owned(), duration);
    }

    /// Keeps `name` from becoming healthy: `wait_healthy` returns `Timeout`
    /// after `delay` while the resource keeps running, unless it ends first.
    ///
    /// `name` is the container name, the same value [`Self::fail_on`] takes.
    /// The hold applies to every later start of that name, so it survives a
    /// restart.
    pub fn hold_health_of(&self, name: &str, delay: Duration) {
        lock_ignoring_poison(&self.health_holds).insert(name.to_owned(), delay);
    }

    /// Makes the container named `name` become healthy `delay` after it
    /// starts, instead of the default 30 ms.
    ///
    /// `name` is the container name, the same value [`Self::fail_on`] takes.
    /// The delay applies to every later start of that name. Unlike
    /// [`Self::hold_health_of`], the resource does become healthy, provided
    /// the caller waits at least `delay`.
    pub fn healthy_after_of(&self, name: &str, delay: Duration) {
        lock_ignoring_poison(&self.health_delays).insert(name.to_owned(), delay);
    }

    /// Makes [`ResourceRuntime::stop`] of the container named `name` take
    /// `delay` to return, as a container that ignores `SIGTERM` does, but
    /// never longer than the grace the caller allows: the end is forced then.
    ///
    /// `name` is the container name, the same value [`Self::fail_on`] takes.
    /// The delay applies to every later stop of that name.
    pub fn hold_stop_of(&self, name: &str, delay: Duration) {
        lock_ignoring_poison(&self.stop_holds).insert(name.to_owned(), delay);
    }

    /// Makes [`ResourceRuntime::start`] of the container named `name` create
    /// it, then take `delay` to return its id, so a test can cancel a start
    /// between the creation and the moment the caller learns the id.
    ///
    /// `name` is the container name, the same value [`Self::fail_on`] takes.
    pub fn suspend_after_create_of(&self, name: &str, delay: Duration) {
        lock_ignoring_poison(&self.create_suspensions).insert(name.to_owned(), delay);
    }

    /// Makes the container named `name` report `host_port` as the host port
    /// bound for `container_port`, as a daemon does for a port published on `0`.
    ///
    /// `name` is the container name, the same value [`Self::fail_on`] takes.
    /// Once any port is scripted for a name, only the scripted ones are
    /// reported for it. A name with none scripted reports every port its spec
    /// declares, on the declared host port or, for `0`, on a free one the mock
    /// picks.
    pub fn publish_port_of(&self, name: &str, container_port: u16, host_port: u16) {
        lock_ignoring_poison(&self.published)
            .entry(name.to_owned())
            .or_default()
            .push(PublishedPort {
                container_port,
                host_port,
            });
    }

    /// Makes the container named `name` report no published port at all, as a
    /// daemon does when the binding it was asked for did not happen.
    ///
    /// `name` is the container name, the same value [`Self::fail_on`] takes.
    pub fn publish_nothing_for(&self, name: &str) {
        lock_ignoring_poison(&self.published).insert(name.to_owned(), Vec::new());
    }

    /// Makes `host_port` belong to another program: a later start that asks
    /// for exactly that host port fails, as a daemon refuses a port that is
    /// already allocated, and a process asked to reuse it fails the same way.
    ///
    /// A binding declared on `0` is never refused, since the daemon picks a
    /// free port for it.
    pub fn hold_host_port(&self, host_port: u16) {
        lock_ignoring_poison(&self.held_host_ports).push(host_port);
    }

    /// Makes the wait for the container named `name` fail as a process of a
    /// fork does that runs but listens on a port other than `port`, the one
    /// reserved for it. The process is left running.
    ///
    /// `name` is the container name, the same value [`Self::fail_on`] takes.
    pub fn fail_health_not_listening(&self, name: &str, port: u16) {
        lock_ignoring_poison(&self.health_failures)
            .insert(name.to_owned(), HealthFailure::NotListening { port });
    }

    /// Makes the container named `name` end, as a process of a fork does that
    /// fails to bind the port reserved for it: the wait for it reports that it
    /// ended on `port`, and it reads as stopped with `exit_code` afterwards.
    ///
    /// `name` is the container name, the same value [`Self::fail_on`] takes.
    pub fn fail_health_exited_on_reserved_port(
        &self,
        name: &str,
        port: u16,
        exit_code: Option<i32>,
    ) {
        lock_ignoring_poison(&self.health_failures).insert(
            name.to_owned(),
            HealthFailure::ExitedOnReservedPort { port, exit_code },
        );
    }

    /// The `(container name, effective project name)` of every removal this
    /// runtime was asked for, in order, including removals of a container that
    /// does not exist.
    ///
    /// The effective project name is the one of the scope the removal was
    /// issued for, so a test can tell the removal of a fork from the one of the
    /// primary instance.
    #[must_use]
    pub fn removal_scopes(&self) -> Vec<(String, String)> {
        lock_ignoring_poison(&self.removed_scopes).clone()
    }

    /// How many times [`ResourceRuntime::published_ports`] was called.
    #[must_use]
    pub fn published_ports_calls(&self) -> usize {
        *lock_ignoring_poison(&self.published_ports_calls)
    }

    /// Projects whose bridge network this runtime was asked to tear down.
    #[must_use]
    pub fn torn_down_networks(&self) -> Vec<String> {
        lock_ignoring_poison(&self.torn_down_networks).clone()
    }

    /// The grace each [`ResourceRuntime::stop`] call received, as
    /// `(container name, grace)` in call order.
    #[must_use]
    pub fn stop_graces(&self) -> Vec<(String, Duration)> {
        lock_ignoring_poison(&self.stop_graces).clone()
    }

    /// Snapshot of the resource names in start order.
    #[must_use]
    pub fn started_resources(&self) -> Vec<String> {
        lock_ignoring_poison(&self.start_order).clone()
    }

    /// Snapshot of the resource names in stop order.
    #[must_use]
    pub fn stopped_resources(&self) -> Vec<String> {
        lock_ignoring_poison(&self.stop_order).clone()
    }

    /// Names passed to [`ResourceRuntime::remove`] that matched a live
    /// container, in call order.
    ///
    /// Only effective removals are recorded: the pre-start cleanup that
    /// `start_one` performs against a not-yet-created container is a no-op and
    /// leaves no trace, so this observer reflects teardown removals alone.
    #[must_use]
    pub fn removed_resources(&self) -> Vec<String> {
        lock_ignoring_poison(&self.remove_order).clone()
    }

    /// Effective container starts and removals in the order they happened,
    /// each entry `start <name>` or `remove <name>`.
    ///
    /// The per-kind observers ([`Self::started_resources`] and
    /// [`Self::removed_resources`]) cannot say which came first; this one
    /// can. Only calls that took effect are recorded, as for those observers.
    #[must_use]
    pub fn call_journal(&self) -> Vec<String> {
        lock_ignoring_poison(&self.call_journal).clone()
    }

    fn record_call(&self, kind: &str, name: &str) {
        lock_ignoring_poison(&self.call_journal).push(format!("{kind} {name}"));
    }

    /// Snapshot of every container spec the runtime has accepted.
    #[must_use]
    pub fn started_specs(&self) -> Vec<ContainerSpec> {
        lock_ignoring_poison(&self.started_specs).clone()
    }

    /// Projects this runtime was asked to create a bridge network for.
    ///
    /// Observed rather than merely accepted, because the interesting assertion
    /// is the negative one: a project made only of `process` resources must
    /// never ask, and a mock that silently answered yes would let that stay
    /// true in the code and false in the product without a test noticing.
    #[must_use]
    pub fn ensured_networks(&self) -> Vec<String> {
        lock_ignoring_poison(&self.ensured_networks).clone()
    }

    /// Snapshot of every process spec the runtime has accepted.
    ///
    /// Kept apart from [`Self::started_specs`] rather than folded into it, so
    /// each accessor's name stays exactly true and no existing caller has to
    /// learn about a kind it does not handle.
    #[must_use]
    pub fn started_processes(&self) -> Vec<ProcessSpec> {
        lock_ignoring_poison(&self.started_processes).clone()
    }

    fn is_held(&self, host_port: u16) -> bool {
        lock_ignoring_poison(&self.held_host_ports).contains(&host_port)
    }

    /// Starts `spec` unless it asks to reuse a port another program holds.
    fn start_process_checked(&self, spec: &ProcessSpec) -> Result<ResourceId, RuntimeError> {
        if let Some(port) = spec.pinned_port.filter(|port| self.is_held(*port)) {
            return Err(RuntimeError::ProcessPinnedPortUnavailable {
                resource: spec.resource.clone(),
                port,
            });
        }
        Ok(self.start_process(spec))
    }

    /// Records `spec` as started and reports it running.
    ///
    /// A mock process needs no grace before being healthy: there is nothing to
    /// probe, which is also true of the real thing in this lot.
    fn start_process(&self, spec: &ProcessSpec) -> ResourceId {
        let id = ResourceId::new(spec.name.clone());
        lock_ignoring_poison(&self.exits).remove(&spec.name);
        lock_ignoring_poison(&self.start_order).push(spec.name.clone());
        lock_ignoring_poison(&self.started_processes).push(spec.clone());
        lock_ignoring_poison(&self.state).insert(
            id.as_str().to_owned(),
            MockContainer {
                name: spec.name.clone(),
                status: ContainerStatus::Running,
                started_at: Instant::now(),
                healthy_after: Duration::ZERO,
                has_probe: false,
            },
        );
        id
    }

    /// Status of `container` at the current instant: `Starting` while a
    /// declared probe has not passed (or is held), `Healthy` once it has,
    /// `Running` for a container without a probe.
    fn status_at_now(&self, container: &MockContainer) -> ContainerStatus {
        match container.status {
            ContainerStatus::Starting | ContainerStatus::Running => {}
            ref settled => return settled.clone(),
        }
        if !container.has_probe {
            return ContainerStatus::Running;
        }
        let is_held = lock_ignoring_poison(&self.health_holds).contains_key(&container.name);
        if is_held || container.started_at.elapsed() < container.healthy_after {
            ContainerStatus::Starting
        } else {
            ContainerStatus::Healthy
        }
    }

    /// Whether any container of `project` has been started on this runtime.
    ///
    /// This is what stands in for the existence of a project network, which is
    /// how the real runtime reads the same fact.
    fn project_holds_a_container(&self, project: &str) -> bool {
        lock_ignoring_poison(&self.started_specs)
            .iter()
            .any(|spec| spec.scope().effective_name() == project)
    }
}

impl Default for MockRuntime {
    fn default() -> Self {
        Self::new()
    }
}

impl ResourceRuntime for MockRuntime {
    async fn start(&self, spec: &ResourceSpec) -> Result<ResourceId, RuntimeError> {
        let spec = match spec {
            ResourceSpec::Container(spec) => spec,
            // A process is accepted and observed, not refused. The mock exists
            // so the lifecycle manager can be driven without a daemon, and a
            // manager that can no longer be driven over a mixed project would
            // leave exactly the routing this lot adds untested.
            ResourceSpec::Process(process) => return self.start_process_checked(process),
        };
        if let Some(held) = spec
            .ports
            .iter()
            .map(|port| port.host_port)
            .find(|port| *port != 0 && self.is_held(*port))
        {
            return Err(RuntimeError::InvalidSpec(format!(
                "port {held} is already allocated"
            )));
        }
        if lock_ignoring_poison(&self.fail_on).as_deref() == Some(spec.name.as_str()) {
            return Err(RuntimeError::InvalidSpec(format!(
                "mock failure for `{}`",
                spec.name
            )));
        }
        let delay = lock_ignoring_poison(&self.start_delays)
            .get(&spec.name)
            .copied();
        if let Some(delay) = delay {
            tokio::time::sleep(delay).await;
        }
        let thread_block = lock_ignoring_poison(&self.start_thread_blocks)
            .get(&spec.name)
            .copied();
        if let Some(thread_block) = thread_block {
            std::thread::sleep(thread_block);
        }
        let id = ResourceId::new(format!("mock-{}", spec.name));
        lock_ignoring_poison(&self.exits).remove(&spec.name);
        if lock_ignoring_poison(&self.state).contains_key(id.as_str()) {
            return Err(RuntimeError::InvalidSpec(format!(
                "container name `{}` already in use",
                spec.name
            )));
        }
        lock_ignoring_poison(&self.start_order).push(spec.name.clone());
        self.record_call("start", &spec.name);
        lock_ignoring_poison(&self.started_specs).push(spec.clone());
        lock_ignoring_poison(&self.state).insert(
            id.as_str().to_owned(),
            MockContainer {
                name: spec.name.clone(),
                status: ContainerStatus::Starting,
                started_at: Instant::now(),
                healthy_after: lock_ignoring_poison(&self.health_delays)
                    .get(&spec.name)
                    .copied()
                    .unwrap_or(Duration::from_millis(30)),
                has_probe: spec.healthcheck.is_some(),
            },
        );
        let suspension = lock_ignoring_poison(&self.create_suspensions)
            .get(&spec.name)
            .copied();
        if let Some(suspension) = suspension {
            tokio::time::sleep(suspension).await;
        }
        Ok(id)
    }

    async fn stop(&self, id: &ResourceId, grace: Duration) -> Result<(), RuntimeError> {
        let (name, hold) = {
            let state = lock_ignoring_poison(&self.state);
            match state.get(id.as_str()) {
                Some(container) => (
                    Some(container.name.clone()),
                    lock_ignoring_poison(&self.stop_holds)
                        .get(&container.name)
                        .copied(),
                ),
                None => (None, None),
            }
        };
        if let Some(name) = name {
            lock_ignoring_poison(&self.stop_graces).push((name, grace));
        }
        if let Some(hold) = hold {
            tokio::time::sleep(hold.min(grace)).await;
        }
        let mut state = lock_ignoring_poison(&self.state);
        if let Some(c) = state.get_mut(id.as_str()) {
            if lock_ignoring_poison(&self.fail_stop_on).as_deref() == Some(c.name.as_str()) {
                return Err(RuntimeError::InvalidSpec(format!(
                    "mock stop failure for `{}`",
                    c.name
                )));
            }
            c.status = ContainerStatus::Stopped { exit_code: Some(0) };
            lock_ignoring_poison(&self.stop_order).push(c.name.clone());
            if *lock_ignoring_poison(&self.exit_on_stop) {
                lock_ignoring_poison(&self.exits).insert(c.name.clone(), Some(0));
            }
        }
        Ok(())
    }

    async fn remove(&self, name: &str, scope: &InstanceScope) -> Result<(), RuntimeError> {
        lock_ignoring_poison(&self.removed_scopes).push((name.to_owned(), scope.effective_name()));
        let removed = lock_ignoring_poison(&self.state)
            .remove(&format!("mock-{name}"))
            .is_some();
        if removed {
            lock_ignoring_poison(&self.remove_order).push(name.to_owned());
            self.record_call("remove", name);
        }
        Ok(())
    }

    async fn inspect(&self, id: &ResourceId) -> Result<ContainerStatus, RuntimeError> {
        let state = lock_ignoring_poison(&self.state);
        let c = state
            .get(id.as_str())
            .ok_or_else(|| RuntimeError::NotFound(id.as_str().to_owned()))?;
        Ok(self.status_at_now(c))
    }

    async fn wait_healthy(&self, id: &ResourceId, timeout: Duration) -> Result<(), RuntimeError> {
        let start = Instant::now();
        let mut hold: Option<Duration> = None;
        while start.elapsed() < timeout {
            if hold.is_some_and(|delay| start.elapsed() >= delay) {
                break;
            }
            {
                let mut state = lock_ignoring_poison(&self.state);
                if let Some(c) = state.get_mut(id.as_str()) {
                    let scripted = lock_ignoring_poison(&self.health_failures)
                        .get(&c.name)
                        .copied();
                    match scripted {
                        Some(HealthFailure::NotListening { port }) => {
                            return Err(RuntimeError::ProcessNotListening {
                                resource: c.name.clone(),
                                port,
                            });
                        }
                        Some(HealthFailure::ExitedOnReservedPort { port, exit_code }) => {
                            c.status = ContainerStatus::Stopped { exit_code };
                            lock_ignoring_poison(&self.exits).insert(c.name.clone(), exit_code);
                            return Err(RuntimeError::ProcessExitedOnReservedPort {
                                resource: c.name.clone(),
                                exit_code,
                                port,
                            });
                        }
                        None => {}
                    }
                    if let ContainerStatus::Stopped { exit_code } = c.status {
                        return Err(RuntimeError::InvalidSpec(format!(
                            "container `{id}` exited with code {exit_code:?} before becoming healthy"
                        )));
                    }
                    hold = lock_ignoring_poison(&self.health_holds)
                        .get(&c.name)
                        .copied();
                    if hold.is_none() && c.started_at.elapsed() >= c.healthy_after {
                        c.status = ContainerStatus::Healthy;
                        return Ok(());
                    }
                } else {
                    return Err(RuntimeError::NotFound(id.as_str().to_owned()));
                }
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        Err(RuntimeError::Timeout {
            operation: "wait_healthy",
            after: timeout,
        })
    }

    async fn wait_exit(&self, id: &ResourceId) -> Result<Option<i32>, RuntimeError> {
        let name = {
            let state = lock_ignoring_poison(&self.state);
            state
                .get(id.as_str())
                .map(|container| container.name.clone())
                .ok_or_else(|| RuntimeError::NotFound(id.as_str().to_owned()))?
        };
        if lock_ignoring_poison(&self.fail_wait_exit_on).as_deref() == Some(name.as_str()) {
            return Err(RuntimeError::InvalidSpec(format!(
                "mock wait_exit failure for `{name}`"
            )));
        }
        loop {
            if let Some(code) = lock_ignoring_poison(&self.exits).get(&name).copied() {
                return Ok(code);
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    async fn logs(&self, _id: &ResourceId, _follow: bool) -> Result<LogChunkStream, RuntimeError> {
        let empty: Pin<Box<dyn Stream<Item = Result<LogChunk, RuntimeError>> + Send>> =
            Box::pin(futures::stream::empty::<Result<LogChunk, RuntimeError>>().map(|x| x));
        Ok(empty)
    }

    async fn ensure_instance_network(&self, scope: &InstanceScope) -> Result<(), RuntimeError> {
        lock_ignoring_poison(&self.ensured_networks).push(scope.effective_name());
        Ok(())
    }

    async fn teardown_instance_network(&self, scope: &InstanceScope) -> Result<(), RuntimeError> {
        lock_ignoring_poison(&self.torn_down_networks).push(scope.effective_name());
        Ok(())
    }

    async fn published_ports(&self, id: &ResourceId) -> Result<Vec<PublishedPort>, RuntimeError> {
        *lock_ignoring_poison(&self.published_ports_calls) += 1;
        let name = lock_ignoring_poison(&self.state)
            .get(id.as_str())
            .map(|container| container.name.clone())
            .ok_or_else(|| RuntimeError::NotFound(id.to_string()))?;
        if let Some(scripted) = lock_ignoring_poison(&self.published).get(&name) {
            return Ok(scripted.clone());
        }
        // A process of a fork reserves a port the way a daemon picks one for a
        // published `0`: a free one, never the declared one.
        let reserved: Option<Vec<PublishedPort>> = lock_ignoring_poison(&self.started_processes)
            .iter()
            .rfind(|spec| spec.name == name)
            .map(|spec| {
                spec.port
                    .map(|port| PublishedPort {
                        container_port: port,
                        host_port: match spec.pinned_port {
                            Some(pinned) => pinned,
                            None if spec.scope().remaps_host_ports() => {
                                MOCK_FREE_PORT_BASE + port % 1000
                            }
                            None => port,
                        },
                    })
                    .into_iter()
                    .collect()
            });
        if let Some(reserved) = reserved {
            return Ok(reserved);
        }
        let declared = lock_ignoring_poison(&self.started_specs)
            .iter()
            .rfind(|spec| spec.name == name)
            .map(|spec| {
                spec.ports
                    .iter()
                    .map(|port| PublishedPort {
                        container_port: port.container_port,
                        host_port: if port.host_port == 0 {
                            MOCK_FREE_PORT_BASE + port.container_port % 1000
                        } else {
                            port.host_port
                        },
                    })
                    .collect()
            })
            .unwrap_or_default();
        Ok(declared)
    }

    async fn process_bind_address(&self, scope: &InstanceScope) -> Result<IpAddr, RuntimeError> {
        // The table of the process networking design, made answerable without a
        // daemon. Docker Desktop proxies the host loopback into every container
        // itself, so it answers loopback whatever the project holds. A Linux
        // engine does not, so a container can only reach a process through the
        // project gateway, and that gateway is only worth binding when a
        // container exists to use it.
        if let DaemonKind::Linux { gateway } = self.simulated_daemon()
            && self.project_holds_a_container(&scope.effective_name())
        {
            return Ok(gateway);
        }
        Ok(IpAddr::V4(Ipv4Addr::LOCALHOST))
    }
}

/// Builds a [`HostRuntime`] whose container daemon is guaranteed unreachable,
/// on every operating system, with process state kept under `state_root`.
///
/// The daemon client targets the discard port of the loopback address over
/// HTTP, which refuses the connection immediately and behaves the same on
/// Windows, Linux and macOS. `DOCKER_HOST` cannot do that job: it names a
/// socket path that has no meaning for a Windows named pipe, and the client
/// connects lazily there, so the failure would surface at a different place on
/// each platform.
///
/// # Errors
///
/// Returns [`RuntimeError::Connect`] when the client cannot be built.
pub fn host_runtime_with_unreachable_daemon(
    state_root: &std::path::Path,
) -> std::result::Result<HostRuntime, RuntimeError> {
    let client =
        bollard::Docker::connect_with_http("http://127.0.0.1:9", 1, bollard::API_DEFAULT_VERSION)
            .map_err(RuntimeError::Connect)?;
    Ok(HostRuntime::with_docker(
        state_root,
        DockerRuntime::from_client(client),
    ))
}
