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
use crate::runtime::{ContainerStatus, LogChunk, LogChunkStream, ResourceId, ResourceRuntime};
use lightshuttle_spec::{ContainerSpec, ProcessSpec, ResourceSpec};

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
    fail_wait_exit_on: Arc<Mutex<Option<String>>>,
    health_holds: Arc<Mutex<HashMap<String, Duration>>>,
    health_delays: Arc<Mutex<HashMap<String, Duration>>>,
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
            fail_wait_exit_on: Arc::new(Mutex::new(None)),
            health_holds: Arc::new(Mutex::new(HashMap::new())),
            health_delays: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Make this runtime stand in for `kind` of daemon.
    ///
    /// Only affects answers that genuinely differ between the two, which for
    /// now means [`ResourceRuntime::process_bind_address`].
    pub fn simulate_daemon(&self, kind: DaemonKind) {
        *self.daemon.lock().expect("daemon mutex poisoned") = kind;
    }

    /// The daemon this runtime currently stands in for.
    #[must_use]
    pub fn simulated_daemon(&self) -> DaemonKind {
        *self.daemon.lock().expect("daemon mutex poisoned")
    }

    /// Configure the runtime to reject `start` for the resource whose
    /// [`lightshuttle_spec::ContainerSpec`]`::name` field equals `name`.
    ///
    /// Only one failure target can be active at a time; calling this method
    /// again overwrites the previous value.
    pub fn fail_on(&self, name: &str) {
        *self.fail_on.lock().expect("fail_on mutex poisoned") = Some(name.to_owned());
    }

    /// Configure the runtime to reject `stop` for the resource whose
    /// container name equals `name`, the value [`Self::fail_on`] takes.
    ///
    /// Only one target can be active at a time; calling this method again
    /// overwrites the previous value. The container keeps running.
    pub fn fail_stop_on(&self, name: &str) {
        *self
            .fail_stop_on
            .lock()
            .expect("fail_stop_on mutex poisoned") = Some(name.to_owned());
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
        let mut state = self.state.lock().expect("state mutex poisoned");
        let Some(container) = state.values_mut().find(|container| container.name == name) else {
            return;
        };
        container.status = ContainerStatus::Stopped { exit_code: code };
        self.exits
            .lock()
            .expect("exits mutex poisoned")
            .insert(name.to_owned(), code);
    }

    /// Make every later [`ResourceRuntime::stop`] also end the resource, so
    /// that [`ResourceRuntime::wait_exit`] resolves with code `0`, as a real
    /// daemon does when a container is stopped. Off by default.
    pub fn exit_on_stop(&self, enabled: bool) {
        *self
            .exit_on_stop
            .lock()
            .expect("exit_on_stop mutex poisoned") = enabled;
    }

    /// Make [`ResourceRuntime::wait_exit`] fail for the container named
    /// `name`, as a daemon that cannot be reached for a moment does.
    ///
    /// `name` is the container name, the same value [`Self::fail_on`] takes.
    /// Only one target can be active at a time; calling this method again
    /// overwrites the previous value. The container itself is untouched.
    pub fn fail_wait_exit_on(&self, name: &str) {
        *self
            .fail_wait_exit_on
            .lock()
            .expect("fail_wait_exit_on mutex poisoned") = Some(name.to_owned());
    }

    /// Make [`ResourceRuntime::start`] of the container named `name` take
    /// `delay` to return, so a test can hold a resource in
    /// [`crate::ResourceStatus::Starting`] for as long as it needs.
    ///
    /// `name` is the container name, the same value [`Self::fail_on`] takes.
    /// The delay applies to every later start of that name.
    pub fn delay_start_of(&self, name: &str, delay: Duration) {
        self.start_delays
            .lock()
            .expect("start_delays mutex poisoned")
            .insert(name.to_owned(), delay);
    }

    /// Keeps `name` from becoming healthy: `wait_healthy` returns `Timeout`
    /// after `delay` while the resource keeps running, unless it ends first.
    ///
    /// `name` is the container name, the same value [`Self::fail_on`] takes.
    /// The hold applies to every later start of that name, so it survives a
    /// restart.
    pub fn hold_health_of(&self, name: &str, delay: Duration) {
        self.health_holds
            .lock()
            .expect("health_holds mutex poisoned")
            .insert(name.to_owned(), delay);
    }

    /// Makes the container named `name` become healthy `delay` after it
    /// starts, instead of the default 30 ms.
    ///
    /// `name` is the container name, the same value [`Self::fail_on`] takes.
    /// The delay applies to every later start of that name. Unlike
    /// [`Self::hold_health_of`], the resource does become healthy, provided
    /// the caller waits at least `delay`.
    pub fn healthy_after_of(&self, name: &str, delay: Duration) {
        self.health_delays
            .lock()
            .expect("health_delays mutex poisoned")
            .insert(name.to_owned(), delay);
    }

    /// Snapshot of the resource names in start order.
    #[must_use]
    pub fn started_resources(&self) -> Vec<String> {
        self.start_order
            .lock()
            .expect("start_order mutex poisoned")
            .clone()
    }

    /// Snapshot of the resource names in stop order.
    #[must_use]
    pub fn stopped_resources(&self) -> Vec<String> {
        self.stop_order
            .lock()
            .expect("stop_order mutex poisoned")
            .clone()
    }

    /// Names passed to [`ResourceRuntime::remove`] that matched a live
    /// container, in call order.
    ///
    /// Only effective removals are recorded: the pre-start cleanup that
    /// `start_one` performs against a not-yet-created container is a no-op and
    /// leaves no trace, so this observer reflects teardown removals alone.
    #[must_use]
    pub fn removed_resources(&self) -> Vec<String> {
        self.remove_order
            .lock()
            .expect("remove_order mutex poisoned")
            .clone()
    }

    /// Effective container starts and removals in the order they happened,
    /// each entry `start <name>` or `remove <name>`.
    ///
    /// The per-kind observers ([`Self::started_resources`] and
    /// [`Self::removed_resources`]) cannot say which came first; this one
    /// can. Only calls that took effect are recorded, as for those observers.
    #[must_use]
    pub fn call_journal(&self) -> Vec<String> {
        self.call_journal
            .lock()
            .expect("call_journal mutex poisoned")
            .clone()
    }

    fn record_call(&self, kind: &str, name: &str) {
        self.call_journal
            .lock()
            .expect("call_journal mutex poisoned")
            .push(format!("{kind} {name}"));
    }

    /// Snapshot of every container spec the runtime has accepted.
    #[must_use]
    pub fn started_specs(&self) -> Vec<ContainerSpec> {
        self.started_specs
            .lock()
            .expect("started_specs mutex poisoned")
            .clone()
    }

    /// Projects this runtime was asked to create a bridge network for.
    ///
    /// Observed rather than merely accepted, because the interesting assertion
    /// is the negative one: a project made only of `process` resources must
    /// never ask, and a mock that silently answered yes would let that stay
    /// true in the code and false in the product without a test noticing.
    #[must_use]
    pub fn ensured_networks(&self) -> Vec<String> {
        self.ensured_networks
            .lock()
            .expect("ensured_networks mutex poisoned")
            .clone()
    }

    /// Snapshot of every process spec the runtime has accepted.
    ///
    /// Kept apart from [`Self::started_specs`] rather than folded into it, so
    /// each accessor's name stays exactly true and no existing caller has to
    /// learn about a kind it does not handle.
    #[must_use]
    pub fn started_processes(&self) -> Vec<ProcessSpec> {
        self.started_processes
            .lock()
            .expect("started_processes mutex poisoned")
            .clone()
    }

    /// Records `spec` as started and reports it running.
    ///
    /// A mock process needs no grace before being healthy: there is nothing to
    /// probe, which is also true of the real thing in this lot.
    fn start_process(&self, spec: &ProcessSpec) -> ResourceId {
        let id = ResourceId::new(spec.name.clone());
        self.exits
            .lock()
            .expect("exits mutex poisoned")
            .remove(&spec.name);
        self.start_order
            .lock()
            .expect("start_order mutex poisoned")
            .push(spec.name.clone());
        self.started_processes
            .lock()
            .expect("started_processes mutex poisoned")
            .push(spec.clone());
        self.state.lock().expect("state mutex poisoned").insert(
            id.as_str().to_owned(),
            MockContainer {
                name: spec.name.clone(),
                status: ContainerStatus::Running,
                started_at: Instant::now(),
                healthy_after: Duration::ZERO,
            },
        );
        id
    }

    /// Whether any container of `project` has been started on this runtime.
    ///
    /// This is what stands in for the existence of a project network, which is
    /// how the real runtime reads the same fact.
    fn project_holds_a_container(&self, project: &str) -> bool {
        self.started_specs
            .lock()
            .expect("started_specs mutex poisoned")
            .iter()
            .any(|spec| spec.project == project)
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
            ResourceSpec::Process(process) => return Ok(self.start_process(process)),
        };
        if self
            .fail_on
            .lock()
            .expect("fail_on mutex poisoned")
            .as_deref()
            == Some(spec.name.as_str())
        {
            return Err(RuntimeError::InvalidSpec(format!(
                "mock failure for `{}`",
                spec.name
            )));
        }
        let delay = self
            .start_delays
            .lock()
            .expect("start_delays mutex poisoned")
            .get(&spec.name)
            .copied();
        if let Some(delay) = delay {
            tokio::time::sleep(delay).await;
        }
        let id = ResourceId::new(format!("mock-{}", spec.name));
        self.exits
            .lock()
            .expect("exits mutex poisoned")
            .remove(&spec.name);
        if self
            .state
            .lock()
            .expect("state mutex poisoned")
            .contains_key(id.as_str())
        {
            return Err(RuntimeError::InvalidSpec(format!(
                "container name `{}` already in use",
                spec.name
            )));
        }
        self.start_order
            .lock()
            .expect("start_order mutex poisoned")
            .push(spec.name.clone());
        self.record_call("start", &spec.name);
        self.started_specs
            .lock()
            .expect("started_specs mutex poisoned")
            .push(spec.clone());
        self.state.lock().expect("state mutex poisoned").insert(
            id.as_str().to_owned(),
            MockContainer {
                name: spec.name.clone(),
                status: ContainerStatus::Starting,
                started_at: Instant::now(),
                healthy_after: self
                    .health_delays
                    .lock()
                    .expect("health_delays mutex poisoned")
                    .get(&spec.name)
                    .copied()
                    .unwrap_or(Duration::from_millis(30)),
            },
        );
        Ok(id)
    }

    async fn stop(&self, id: &ResourceId, _grace: Duration) -> Result<(), RuntimeError> {
        let mut state = self.state.lock().expect("state mutex poisoned");
        if let Some(c) = state.get_mut(id.as_str()) {
            if self
                .fail_stop_on
                .lock()
                .expect("fail_stop_on mutex poisoned")
                .as_deref()
                == Some(c.name.as_str())
            {
                return Err(RuntimeError::InvalidSpec(format!(
                    "mock stop failure for `{}`",
                    c.name
                )));
            }
            c.status = ContainerStatus::Stopped { exit_code: Some(0) };
            self.stop_order
                .lock()
                .expect("stop_order mutex poisoned")
                .push(c.name.clone());
            if *self
                .exit_on_stop
                .lock()
                .expect("exit_on_stop mutex poisoned")
            {
                self.exits
                    .lock()
                    .expect("exits mutex poisoned")
                    .insert(c.name.clone(), Some(0));
            }
        }
        Ok(())
    }

    async fn remove(&self, name: &str) -> Result<(), RuntimeError> {
        let removed = self
            .state
            .lock()
            .expect("state mutex poisoned")
            .remove(&format!("mock-{name}"))
            .is_some();
        if removed {
            self.remove_order
                .lock()
                .expect("remove_order mutex poisoned")
                .push(name.to_owned());
            self.record_call("remove", name);
        }
        Ok(())
    }

    async fn inspect(&self, id: &ResourceId) -> Result<ContainerStatus, RuntimeError> {
        let state = self.state.lock().expect("state mutex poisoned");
        let c = state
            .get(id.as_str())
            .ok_or_else(|| RuntimeError::NotFound(id.as_str().to_owned()))?;
        Ok(c.status.clone())
    }

    async fn wait_healthy(&self, id: &ResourceId, timeout: Duration) -> Result<(), RuntimeError> {
        let start = Instant::now();
        let mut hold: Option<Duration> = None;
        while start.elapsed() < timeout {
            if hold.is_some_and(|delay| start.elapsed() >= delay) {
                break;
            }
            {
                let mut state = self.state.lock().expect("state mutex poisoned");
                if let Some(c) = state.get_mut(id.as_str()) {
                    if let ContainerStatus::Stopped { exit_code } = c.status {
                        return Err(RuntimeError::InvalidSpec(format!(
                            "container `{id}` exited with code {exit_code:?} before becoming healthy"
                        )));
                    }
                    hold = self
                        .health_holds
                        .lock()
                        .expect("health_holds mutex poisoned")
                        .get(&c.name)
                        .copied();
                    if hold.is_none() && c.started_at.elapsed() >= c.healthy_after {
                        c.status = ContainerStatus::Healthy;
                        return Ok(());
                    }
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
            let state = self.state.lock().expect("state mutex poisoned");
            state
                .get(id.as_str())
                .map(|container| container.name.clone())
                .ok_or_else(|| RuntimeError::NotFound(id.as_str().to_owned()))?
        };
        if self
            .fail_wait_exit_on
            .lock()
            .expect("fail_wait_exit_on mutex poisoned")
            .as_deref()
            == Some(name.as_str())
        {
            return Err(RuntimeError::InvalidSpec(format!(
                "mock wait_exit failure for `{name}`"
            )));
        }
        loop {
            if let Some(code) = self
                .exits
                .lock()
                .expect("exits mutex poisoned")
                .get(&name)
                .copied()
            {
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

    async fn ensure_project_network(&self, project: &str) -> Result<(), RuntimeError> {
        self.ensured_networks
            .lock()
            .expect("ensured_networks mutex poisoned")
            .push(project.to_owned());
        Ok(())
    }

    async fn teardown_project_network(&self, _project: &str) -> Result<(), RuntimeError> {
        Ok(())
    }

    async fn process_bind_address(&self, project: &str) -> Result<IpAddr, RuntimeError> {
        // The table of the process networking design, made answerable without a
        // daemon. Docker Desktop proxies the host loopback into every container
        // itself, so it answers loopback whatever the project holds. A Linux
        // engine does not, so a container can only reach a process through the
        // project gateway, and that gateway is only worth binding when a
        // container exists to use it.
        if let DaemonKind::Linux { gateway } = self.simulated_daemon()
            && self.project_holds_a_container(project)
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
