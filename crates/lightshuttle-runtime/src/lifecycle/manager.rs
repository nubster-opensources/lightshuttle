//! Coordinated startup, supervision, and shutdown of every resource in a
//! [`crate::LifecyclePlan`].
//!
//! The main type, [`LifecycleManager`], is generic over any
//! [`crate::ResourceRuntime`] implementation. It spawns one `tokio` task per
//! resource; each task waits for its dependencies to reach a ready state before
//! calling `start` on the runtime. Status transitions are published on a
//! `tokio::sync::watch` channel (consumed by peer tasks for ordering) and on a
//! `tokio::sync::broadcast` channel (consumed by the CLI, dashboard, and tests
//! via [`LifecycleManager::subscribe_events`]).
//!
//! ## Startup sequence (per resource)
//!
//! 1. Wait for every dependency to reach [`crate::NodeStatus::Running`] or
//!    [`crate::NodeStatus::Healthy`].
//! 2. Collect dependency outputs and resolve `${resources.*}` interpolations.
//! 3. Inject `LSH_<DEP>_<PROPERTY>` environment variables automatically.
//! 4. Remove any stale container with the same name.
//! 5. Call [`crate::ResourceRuntime::start`].
//! 6. Poll [`crate::ResourceRuntime::wait_healthy`] until healthy or timeout.
//!
//! ## Teardown
//!
//! Resources are stopped in reverse topological order. Each stop sends
//! `SIGTERM` and waits up to the configured grace window before issuing
//! `SIGKILL`. After all containers are removed, the per-project bridge network
//! is torn down.

use std::collections::HashMap;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use lightshuttle_manifest::{InterpolationContext, Interpolator, ResourceKind, StartMode};
use tokio::sync::{broadcast, watch};
use tracing::{Instrument, debug, info, info_span, instrument, warn};

/// Buffer size for the broadcast event channel. Slow subscribers that
/// fall behind by more than this number of events will see lagged
/// messages and have to resynchronise.
const EVENT_CHANNEL_CAPACITY: usize = 256;

mod admission;
mod execution;
mod exit_watch;
mod shutdown;

use crate::error::RuntimeError;
use crate::lifecycle::error::LifecycleError;
use crate::lifecycle::generated_secret_store::{
    GeneratedSecretStore, InMemoryGeneratedSecretStore,
};
use crate::lifecycle::health_budget::health_budget;
use crate::lifecycle::operation::Operation;
use crate::lifecycle::persistent_data::has_persistent_data;
use crate::lifecycle::plan::LifecyclePlan;
use crate::lifecycle::status::{LifecycleEvent, NodeStatus};
use crate::runtime::{ContainerStatus, ResourceId, ResourceRuntime};
use crate::sync::lock_ignoring_poison;
use lightshuttle_spec::{
    ConsumerKind, PublishedAddress, ResolvedResource, ResourceOutputs, from_resource,
    outputs_for_consumer, published_addresses,
};

/// What a dependency publishes once it is ready, for its dependents to render
/// their references from.
///
/// The resolved resource travels, never one rendering of it. A
/// `${resources.<name>.host}` reference stopped having a single value: a
/// container reaches a service across the project network, a native process
/// reaches it on the host loopback. Publishing a rendered value would mean the
/// producer choosing an address on behalf of consumers whose nature it does not
/// know, and a process depending on a database would receive a Docker DNS name
/// it cannot resolve, with no error to show for it.
///
/// The resource carried here is the one that survived its own interpolation,
/// with any generated password already pinned, so
/// rendering it again for each consumer cannot lose a value resolved from the
/// environment.
#[derive(Debug, Clone)]
struct ResolvedDependency {
    /// The dependency as it stands after its own interpolation ran.
    kind: ResourceKind,
    /// Project the dependency belongs to.
    project: String,
}

/// Per-resource shared state.
#[derive(Clone)]
struct NodeHandle {
    status_tx: Arc<watch::Sender<NodeStatus>>,
    status_rx: watch::Receiver<NodeStatus>,
    outputs_tx: Arc<watch::Sender<Option<ResolvedDependency>>>,
    outputs_rx: watch::Receiver<Option<ResolvedDependency>>,
    container_id: Arc<Mutex<Option<ResourceId>>>,
    started_at: Arc<Mutex<Option<SystemTime>>>,
    /// Addresses the resource is reachable at, computed from the lowered spec
    /// once it has started and emptied once it stops.
    addresses: Arc<Mutex<Vec<PublishedAddress>>>,
    /// Held for the full duration of an operation so concurrent operations
    /// on the same resource are serialized. Distinct resources own distinct
    /// locks and run independently.
    operation_lock: Arc<tokio::sync::Mutex<()>>,
    /// Exit code of the last run that ended on its own.
    exit_code: Arc<Mutex<Option<i32>>>,
    /// The task waiting for the current run to end on its own, if any.
    exit_watcher: Arc<Mutex<Option<tokio::task::AbortHandle>>>,
}

impl NodeHandle {
    /// Stop watching the current run for an end of its own.
    fn abort_exit_watcher(&self) {
        let watcher = lock_ignoring_poison(&self.exit_watcher).take();
        if let Some(watcher) = watcher {
            watcher.abort();
        }
    }

    /// Withdraws what the current run published (start instant, addresses,
    /// outputs), keeping its container so its logs stay readable.
    fn withdraw_published(&self) {
        *lock_ignoring_poison(&self.started_at) = None;
        lock_ignoring_poison(&self.addresses).clear();
        let _ = self.outputs_tx.send(None);
    }

    /// Whether the node still holds the run behind `id`.
    fn holds_run(&self, id: &ResourceId) -> bool {
        lock_ignoring_poison(&self.container_id).as_ref() == Some(id)
    }

    /// Forget everything the current run published: its container, start
    /// instant, addresses, outputs and exit code.
    fn forget_run(&self) {
        *lock_ignoring_poison(&self.container_id) = None;
        *lock_ignoring_poison(&self.started_at) = None;
        lock_ignoring_poison(&self.addresses).clear();
        *lock_ignoring_poison(&self.exit_code) = None;
        let _ = self.outputs_tx.send(None);
    }
}

/// Point-in-time snapshot of one managed resource, consumed by the
/// control plane via [`super::handle::ManagerHandle`].
pub(super) struct NodeSnapshot {
    /// Lifecycle status at the moment of the snapshot.
    pub(super) status: NodeStatus,
    /// Wall-clock time at which the runtime accepted the start request.
    pub(super) started_at: Option<SystemTime>,
    /// Addresses the resource is reachable at; empty unless it is running.
    pub(super) addresses: Vec<PublishedAddress>,
    /// Container identifier returned by the runtime, when known.
    pub(super) container_id: Option<ResourceId>,
    /// Exit code of the last run that ended on its own.
    pub(super) exit_code: Option<i32>,
}

/// Coordinates the startup, supervision, and shutdown of every resource
/// declared in a [`LifecyclePlan`].
///
/// Construct with [`LifecycleManager::new`], optionally inject extra
/// environment variables with [`LifecycleManager::with_env`], then call one of:
///
/// - [`LifecycleManager::start_all`]: start all resources and return.
/// - [`LifecycleManager::run_until_signal`]: start all resources, block until
///   `SIGINT` or `SIGTERM`, then stop cleanly (the typical `lightshuttle up`
///   entry point).
///
/// # Example
///
/// ```rust,no_run
/// use std::time::Duration;
///
/// use lightshuttle_manifest::Manifest;
/// use lightshuttle_runtime::{LifecyclePlan, LifecycleManager};
/// use lightshuttle_runtime::testkit::MockRuntime;
///
/// # #[tokio::main]
/// # async fn main() -> Result<(), Box<dyn std::error::Error>> {
/// let manifest = Manifest::parse(
///     "project:\n  name: app\nresources:\n  db:\n    postgres:\n      version: \"16\"\n"
/// )?;
/// let plan = LifecyclePlan::from_manifest(&manifest)?;
/// let (manager, mut events) = LifecycleManager::new(plan, MockRuntime::new());
///
/// manager.start_all().await?;
/// manager.stop_all(Duration::from_secs(5)).await?;
/// # Ok(())
/// # }
/// ```
pub struct LifecycleManager<R: ResourceRuntime + 'static> {
    plan: Arc<LifecyclePlan>,
    runtime: Arc<R>,
    nodes: HashMap<String, NodeHandle>,
    event_tx: broadcast::Sender<LifecycleEvent>,
    extra_env: Arc<HashMap<String, String>>,
    generated_secrets: Arc<dyn GeneratedSecretStore>,
    admission_closed: Arc<AtomicBool>,
}

impl<R: ResourceRuntime + 'static> LifecycleManager<R> {
    /// Build a manager bound to `plan` and `runtime`. Returns a fresh
    /// event subscriber alongside; further subscribers can be obtained
    /// from [`Self::subscribe_events`].
    #[must_use]
    pub fn new(plan: LifecyclePlan, runtime: R) -> (Self, broadcast::Receiver<LifecycleEvent>) {
        let (event_tx, event_rx) = broadcast::channel(EVENT_CHANNEL_CAPACITY);
        let mut nodes: HashMap<String, NodeHandle> = HashMap::new();
        for node in plan.nodes() {
            let initial = if node.start_mode == StartMode::Manual {
                NodeStatus::Stopped
            } else {
                NodeStatus::Pending
            };
            let (status_tx, status_rx) = watch::channel(initial);
            let (outputs_tx, outputs_rx) = watch::channel(None);
            nodes.insert(
                node.name.clone(),
                NodeHandle {
                    status_tx: Arc::new(status_tx),
                    status_rx,
                    outputs_tx: Arc::new(outputs_tx),
                    outputs_rx,
                    container_id: Arc::new(Mutex::new(None)),
                    started_at: Arc::new(Mutex::new(None)),
                    addresses: Arc::new(Mutex::new(Vec::new())),
                    operation_lock: Arc::new(tokio::sync::Mutex::new(())),
                    exit_code: Arc::new(Mutex::new(None)),
                    exit_watcher: Arc::new(Mutex::new(None)),
                },
            );
        }
        let manager = Self {
            plan: Arc::new(plan),
            runtime: Arc::new(runtime),
            nodes,
            event_tx,
            extra_env: Arc::new(HashMap::new()),
            generated_secrets: Arc::new(InMemoryGeneratedSecretStore::new()),
            admission_closed: Arc::new(AtomicBool::new(false)),
        };
        (manager, event_rx)
    }

    /// Merge additional environment variables into the interpolation context
    /// used for every resource.
    ///
    /// Variables provided here take precedence over same-named variables from
    /// the ambient process environment. The typical use-case is forwarding the
    /// contents of a `.env` file so that `${env.NAME}` references in the
    /// manifest resolve to the file values. Call before [`Self::start_all`].
    ///
    /// Returns `self` for method chaining.
    #[must_use]
    pub fn with_env(mut self, env: HashMap<String, String>) -> Self {
        self.extra_env = Arc::new(env);
        self
    }

    /// Replace the default run-scoped store, typically with a file store so
    /// generated passwords survive across `up` when the data does.
    ///
    /// Returns `self` for method chaining.
    #[must_use]
    pub fn with_generated_secret_store(mut self, store: Arc<dyn GeneratedSecretStore>) -> Self {
        self.generated_secrets = store;
        self
    }

    /// Scan every resource spec for `${env.VAR}` references that cannot be
    /// resolved and return a single error listing all missing names.
    ///
    /// Delegates to [`LifecyclePlan::env_report`] so the fail-fast preflight
    /// and the `lightshuttle secrets check` diagnostic command share one source
    /// of truth. Call before [`Self::start_all`] to surface missing variables
    /// before any container is started, which avoids a partial stack start
    /// followed by an immediate rollback.
    ///
    /// # Errors
    ///
    /// Returns [`crate::LifecycleError::MissingEnvVars`] with a sorted,
    /// deduplicated list of every missing variable name.
    pub fn check_required_env(&self) -> Result<(), LifecycleError> {
        let report = self.plan.env_report(&self.extra_env);
        if report.has_missing() {
            Err(LifecycleError::MissingEnvVars {
                names: report.missing(),
            })
        } else {
            Ok(())
        }
    }

    /// Creates the per-project bridge network once, before anything starts, and
    /// only when the plan holds a resource that needs one.
    ///
    /// A project made only of `process` resources never gets a network, and
    /// therefore never needs a container daemon at all.
    ///
    /// Doing this up front rather than letting the first container start create
    /// it is what makes the address a process binds to independent of start
    /// order. That address is the project gateway under a bare Linux engine,
    /// and the runtime reads "this project holds a container" off the
    /// network's existence: deciding it from whether a container had *already*
    /// started would give a process that the plan happens to start first the
    /// loopback, and no container could then reach it.
    async fn ensure_network_if_the_project_holds_a_container(&self) -> Result<(), LifecycleError> {
        let Some(project) = self.plan.nodes().first().map(|node| node.project.as_str()) else {
            return Ok(());
        };
        if self.plan.nodes().iter().all(|node| node.kind == "process") {
            return Ok(());
        }

        self.runtime
            .ensure_project_network(project)
            .await
            .map_err(|source| LifecycleError::Start {
                resource: project.to_owned(),
                source,
            })
    }

    /// Start every resource in topological order, with independent branches
    /// starting in parallel.
    ///
    /// Each resource waits for its dependencies to become ready (i.e. reach
    /// [`crate::NodeStatus::Running`] or [`crate::NodeStatus::Healthy`]) before
    /// calling [`crate::ResourceRuntime::start`]. Readiness is gate-kept by the
    /// healthcheck: a container with a declared healthcheck must report
    /// [`crate::ContainerStatus::Healthy`] before its dependents may proceed.
    ///
    /// On the first failure, every resource that has already started is stopped
    /// automatically (best-effort, 10-second grace) before the error is
    /// returned.
    ///
    /// # Errors
    ///
    /// Returns the first [`crate::LifecycleError`] encountered. Secondary
    /// failures from the automatic rollback are logged but not returned.
    pub async fn start_all(&self) -> Result<(), LifecycleError> {
        self.ensure_network_if_the_project_holds_a_container()
            .await?;

        let mut handles: Vec<tokio::task::JoinHandle<Result<(), LifecycleError>>> =
            Vec::with_capacity(self.plan.nodes().len());

        for node in self
            .plan
            .nodes()
            .iter()
            .filter(|node| node.start_mode == StartMode::Automatic)
        {
            let mut dep_status_rxs: HashMap<String, watch::Receiver<NodeStatus>> = HashMap::new();
            let mut dep_outputs_rxs: HashMap<String, watch::Receiver<Option<ResolvedDependency>>> =
                HashMap::new();
            for dep in &node.depends_on {
                let handle = self
                    .nodes
                    .get(dep)
                    .ok_or_else(|| LifecycleError::ResourceNotFound(dep.clone()))?;
                dep_status_rxs.insert(dep.clone(), handle.status_rx.clone());
                dep_outputs_rxs.insert(dep.clone(), handle.outputs_rx.clone());
            }

            let node_handle = self.nodes[&node.name].clone();
            let resource = node.resource.clone();
            let project = node.project.clone();
            let name = node.name.clone();
            let start_mode = node.start_mode;
            let runtime = Arc::clone(&self.runtime);
            let event_tx = self.event_tx.clone();
            let extra_env = Arc::clone(&self.extra_env);
            let generated_secrets = Arc::clone(&self.generated_secrets);

            let task = tokio::spawn(async move {
                start_one(
                    name,
                    resource,
                    project,
                    runtime,
                    node_handle,
                    dep_status_rxs,
                    dep_outputs_rxs,
                    event_tx,
                    extra_env,
                    generated_secrets,
                    start_mode,
                )
                .await
            });
            handles.push(task);
        }

        let mut first_error: Option<LifecycleError> = None;
        for handle in handles {
            match handle.await {
                Ok(Ok(())) => {}
                Ok(Err(err)) => {
                    if first_error.is_none() {
                        first_error = Some(err);
                    }
                }
                Err(join_err) => {
                    if first_error.is_none() {
                        first_error = Some(LifecycleError::Start {
                            resource: "<panicked task>".to_owned(),
                            source: RuntimeError::InvalidSpec(join_err.to_string()),
                        });
                    }
                }
            }
        }

        if let Some(err) = first_error {
            warn!(error = %err, "start_all failed; rolling back");
            let _ = self.stop_all(Duration::from_secs(10)).await;
            return Err(err);
        }

        let _ = self.event_tx.send(LifecycleEvent::StackStarted);
        info!(
            "stack started: {} resource(s) healthy",
            self.plan.nodes().len()
        );
        Ok(())
    }

    /// Stop every resource in reverse topological order.
    ///
    /// Each resource receives `SIGTERM`. After `grace` elapses, the runtime
    /// sends `SIGKILL` to any container that has not exited yet. Each container
    /// is then removed (forced, named volumes preserved) so it releases its
    /// endpoint on the project network. Resources are stopped and removed in
    /// the reverse of startup order (dependents before their dependencies).
    /// Once every container is gone, the per-project bridge network is torn
    /// down (failure is logged but does not abort the call).
    ///
    /// Removal is attempted even for a container whose stop failed, so a single
    /// unresponsive container cannot strand the whole network.
    ///
    /// # Errors
    ///
    /// Returns the first stop or remove failure encountered as a
    /// [`crate::LifecycleError::Stop`]. Remaining failures are collected during
    /// the sweep but only the first is propagated; the network teardown failure
    /// is logged, never returned.
    #[instrument(skip_all, fields(resources = self.plan.nodes().len()))]
    pub async fn stop_all(&self, grace: Duration) -> Result<(), LifecycleError> {
        let _ = self.event_tx.send(LifecycleEvent::StackStopping);
        for handle in self.nodes.values() {
            handle.abort_exit_watcher();
        }

        let mut errors: Vec<(String, RuntimeError)> = Vec::new();
        for node in self.plan.nodes().iter().rev() {
            let Some(handle) = self.nodes.get(&node.name) else {
                continue;
            };
            let id = {
                let guard = lock_ignoring_poison(&handle.container_id);
                guard.clone()
            };
            let Some(id) = id else { continue };
            let stop_span = info_span!("stop", resource = %node.name);
            match self.runtime.stop(&id, grace).instrument(stop_span).await {
                Ok(()) => {
                    lock_ignoring_poison(&handle.addresses).clear();
                    *lock_ignoring_poison(&handle.started_at) = None;
                    let _ = handle.outputs_tx.send(None);
                    let _ = handle.status_tx.send(NodeStatus::Stopped);
                    let _ = self.event_tx.send(LifecycleEvent::ResourceStopped {
                        name: node.name.clone(),
                    });
                }
                Err(e) => errors.push((node.name.clone(), e)),
            }

            // Remove the container (force) so it releases its endpoint on the
            // project network. Without this the network teardown below is
            // rejected while stopped containers stay attached, leaving both the
            // containers and the network behind. Removal is attempted even when
            // the stop above failed, so a container that refused `SIGTERM`
            // cannot strand the network. Named volumes are preserved.
            let remove_span = info_span!("remove", resource = %node.name);
            if let Err(e) = self
                .runtime
                .remove(&node.container_name())
                .instrument(remove_span)
                .await
            {
                errors.push((node.name.clone(), e));
            } else {
                *lock_ignoring_poison(&handle.container_id) = None;
            }
        }

        let _ = self.event_tx.send(LifecycleEvent::StackStopped);

        // Remove the per-project bridge network. Containers that failed
        // to stop may still hold endpoints, causing Docker to reject the
        // request: log the failure and continue so callers always see
        // the primary stop errors, not a secondary network error.
        if let Some(project) = self.plan.nodes().first().map(|n| n.project.as_str())
            && let Err(e) = self.runtime.teardown_project_network(project).await
        {
            warn!(error = %e, "could not remove project network");
        }

        if let Some((resource, source)) = errors.into_iter().next() {
            return Err(LifecycleError::Stop { resource, source });
        }
        Ok(())
    }

    /// Start the stack, wait for `SIGINT` or `SIGTERM`, then stop cleanly.
    ///
    /// This is the opinionated entry point for the `lightshuttle up` command.
    /// It calls [`Self::start_all`], blocks until a shutdown signal is received,
    /// then calls [`Self::stop_all`] with the provided `grace` window.
    ///
    /// On Unix, both `SIGINT` (Ctrl+C) and `SIGTERM` trigger the teardown.
    /// On Windows, only `Ctrl+C` is intercepted.
    ///
    /// # Example
    ///
    /// ```rust,no_run
    /// use std::time::Duration;
    ///
    /// use lightshuttle_manifest::Manifest;
    /// use lightshuttle_runtime::{DockerRuntime, LifecyclePlan, LifecycleManager};
    ///
    /// # #[tokio::main]
    /// # async fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// let manifest = Manifest::parse(
    ///     "project:\n  name: app\nresources:\n  db:\n    postgres:\n      version: \"16\"\n"
    /// )?;
    /// let plan = LifecyclePlan::from_manifest(&manifest)?;
    /// let runtime = DockerRuntime::connect()?;
    /// let (manager, _events) = LifecycleManager::new(plan, runtime);
    ///
    /// // Blocks until Ctrl+C or SIGTERM.
    /// manager.run_until_signal(Duration::from_secs(30)).await?;
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// # Errors
    ///
    /// Propagates errors from [`Self::start_all`] or [`Self::stop_all`].
    pub async fn run_until_signal(&self, grace: Duration) -> Result<(), LifecycleError> {
        self.start_all().await?;
        wait_for_shutdown_signal().await;
        self.stop_all(grace).await
    }

    /// Restart a single resource without touching its dependents.
    ///
    /// The target is stopped via `SIGTERM` (10-second grace window), its
    /// container id and started-at timestamp are cleared, then the full
    /// `start_one` cycle is re-run from the same cached spec. Three events are
    /// emitted on the lifecycle channel in order: [`crate::LifecycleEvent::ResourceStopped`],
    /// [`crate::LifecycleEvent::ResourceStarted`], [`crate::LifecycleEvent::ResourceHealthy`].
    ///
    /// Dependents keep running. Their internal `watch` channels observe the
    /// target's status transition through `Pending` -> `Starting` ->
    /// `Running` -> `Healthy`, never `Stopped`, so a dependent being started
    /// meanwhile waits for the target instead of giving up on it, and upstream
    /// processes that hold a watch receiver can pause themselves locally until
    /// the dependency is healthy again.
    ///
    /// # Errors
    ///
    /// Returns [`crate::LifecycleError::ResourceNotFound`] when `resource` is
    /// not part of the plan, [`crate::LifecycleError::OperationInProgress`]
    /// when another operation holds it,
    /// [`crate::LifecycleError::InvalidTransition`] when it is not running or
    /// failed, [`crate::LifecycleError::DependencyStopped`] when one of its
    /// dependencies is stopped or failed (nothing is stopped then), or a
    /// [`crate::LifecycleError::Start`] / [`crate::LifecycleError::Stop`]
    /// variant on runtime failure.
    #[instrument(skip(self), fields(resource = %resource))]
    pub async fn restart_one(&self, resource: &str) -> Result<(), LifecycleError> {
        let permit = self.try_begin(resource, Operation::Restart)?;
        let outcome = self.run_locked(&permit).await;
        drop(permit);
        outcome
    }

    /// Open a new subscription on the lifecycle event broadcast.
    ///
    /// Multiple subscribers can read concurrently. Subscribers that
    /// fall more than 256 events behind (the broadcast channel capacity)
    /// observe a `RecvError::Lagged` and have to resynchronise.
    #[must_use]
    pub fn subscribe_events(&self) -> broadcast::Receiver<LifecycleEvent> {
        self.event_tx.subscribe()
    }

    /// Shared reference to the underlying execution plan.
    pub(super) fn plan_arc(&self) -> &Arc<LifecyclePlan> {
        &self.plan
    }

    /// Shared reference to the underlying container runtime.
    pub(super) fn runtime_arc(&self) -> &Arc<R> {
        &self.runtime
    }

    /// Point-in-time snapshot of one resource, or `None` when the name
    /// is not part of the plan.
    pub(super) fn snapshot(&self, name: &str) -> Option<NodeSnapshot> {
        let handle = self.nodes.get(name)?;
        let status = handle.status_rx.borrow().clone();
        let started_at = *lock_ignoring_poison(&handle.started_at);
        let container_id = lock_ignoring_poison(&handle.container_id).clone();
        let addresses = lock_ignoring_poison(&handle.addresses).clone();
        let exit_code = *lock_ignoring_poison(&handle.exit_code);
        Some(NodeSnapshot {
            status,
            started_at,
            addresses,
            container_id,
            exit_code,
        })
    }
}

/// Waits until `dependency` is ready and has published its outputs, and fails
/// as soon as it turns failed or stopped at any point of the wait.
///
/// A dependency publishes its outputs only once it is healthy, so a dependency
/// that fails while running never does. Watching the status alongside the
/// outputs is what keeps the consumer from waiting for them forever.
async fn await_dependency(
    consumer: &str,
    dependency: &str,
    status: &mut watch::Receiver<NodeStatus>,
    outputs: &mut watch::Receiver<Option<ResolvedDependency>>,
) -> Result<ResolvedDependency, LifecycleError> {
    let failed = |reason: String| LifecycleError::DependencyFailed {
        resource: consumer.to_owned(),
        dependency: dependency.to_owned(),
        reason,
    };
    loop {
        let current = status.borrow_and_update().clone();
        match current {
            NodeStatus::Failed { reason } => return Err(failed(reason)),
            NodeStatus::Stopped => {
                return Err(LifecycleError::DependencyStopped {
                    resource: consumer.to_owned(),
                    dependency: dependency.to_owned(),
                });
            }
            ready if ready.is_ready() => {
                if let Some(resolved) = outputs.borrow_and_update().clone() {
                    return Ok(resolved);
                }
            }
            _ => {}
        }
        tokio::select! {
            changed = status.changed() => {
                if changed.is_err() {
                    return Err(failed("watch channel closed".to_owned()));
                }
            }
            changed = outputs.changed() => {
                if changed.is_err() {
                    return Err(failed("outputs channel closed".to_owned()));
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
#[instrument(name = "start", skip_all, fields(resource = %name))]
async fn start_one<R: ResourceRuntime + 'static>(
    name: String,
    resource: ResourceKind,
    project: String,
    runtime: Arc<R>,
    handle: NodeHandle,
    dep_status_rxs: HashMap<String, watch::Receiver<NodeStatus>>,
    mut dep_outputs_rxs: HashMap<String, watch::Receiver<Option<ResolvedDependency>>>,
    event_tx: broadcast::Sender<LifecycleEvent>,
    extra_env: Arc<HashMap<String, String>>,
    generated_secrets: Arc<dyn GeneratedSecretStore>,
    start_mode: StartMode,
) -> Result<(), LifecycleError> {
    // 1. Wait for every dependency to be ready and to have published its
    //    outputs, failing as soon as one fails or stops. Rendering happens
    //    later, once, from the point of view of the resource being started.
    let mut dep_resources: HashMap<String, ResolvedDependency> = HashMap::new();
    for (dep_name, mut status_rx) in dep_status_rxs {
        let Some(mut outputs_rx) = dep_outputs_rxs.remove(&dep_name) else {
            // Both maps are built from the same dependency list, so this
            // cannot happen; if it ever did, starting without the outputs
            // would render the dependency's references wrong in silence.
            let reason = format!("dependency `{dep_name}` has no outputs channel");
            let _ = handle.status_tx.send(NodeStatus::Failed {
                reason: reason.clone(),
            });
            return Err(LifecycleError::DependencyFailed {
                resource: name,
                dependency: dep_name,
                reason,
            });
        };
        match await_dependency(&name, &dep_name, &mut status_rx, &mut outputs_rx).await {
            Ok(resolved) => {
                debug!(node = %name, dep = %dep_name, "dependency ready");
                dep_resources.insert(dep_name, resolved);
            }
            Err(error) => {
                let reason = match &error {
                    LifecycleError::DependencyFailed {
                        dependency, reason, ..
                    } => format!("dependency `{dependency}` failed: {reason}"),
                    LifecycleError::DependencyStopped { dependency, .. } => {
                        format!("dependency `{dependency}` is stopped")
                    }
                    other => other.to_string(),
                };
                let _ = handle.status_tx.send(NodeStatus::Failed { reason });
                return Err(error);
            }
        }
    }

    // 3. Resolve interpolations on the raw resource, lower it, then inject
    //    the LSH_<DEP>_<PROP> env vars.
    let consumer = match &resource {
        ResourceKind::Process(_) => match runtime.process_bind_address(&project).await {
            Ok(process_address) => ConsumerKind::Process { process_address },
            Err(source) => {
                let _ = handle.status_tx.send(NodeStatus::Failed {
                    reason: source.to_string(),
                });
                let _ = event_tx.send(LifecycleEvent::ResourceFailed {
                    name: name.clone(),
                    error: source.to_string(),
                });
                return Err(LifecycleError::Start {
                    resource: name,
                    source,
                });
            }
        },
        _ => ConsumerKind::Container,
    };
    let bind_address = match &consumer {
        ConsumerKind::Process { process_address } => Some(*process_address),
        ConsumerKind::Container => None,
    };
    let (
        ResolvedResource {
            spec: resolved_spec,
            outputs: _,
        },
        resolved_kind,
    ) = match interpolate_lower_and_inject(
        &resource,
        &project,
        &name,
        &dep_resources,
        &extra_env,
        consumer,
        generated_secrets.as_ref(),
    ) {
        Ok(r) => r,
        Err(reason) => {
            let _ = handle.status_tx.send(NodeStatus::Failed {
                reason: reason.clone(),
            });
            return Err(LifecycleError::Start {
                resource: name,
                source: RuntimeError::InvalidSpec(reason),
            });
        }
    };

    // 4. Remove any container left over from a previous run so the
    //    create call below never collides with a stale name.
    let _ = handle.status_tx.send(NodeStatus::Starting);
    if let Err(source) = runtime.remove(resolved_spec.name()).await {
        let _ = handle.status_tx.send(NodeStatus::Failed {
            reason: source.to_string(),
        });
        let _ = event_tx.send(LifecycleEvent::ResourceFailed {
            name: name.clone(),
            error: source.to_string(),
        });
        return Err(LifecycleError::Start {
            resource: name,
            source,
        });
    }

    // 5. Start the container.
    let id = match runtime.start(&resolved_spec).await {
        Ok(id) => id,
        Err(source) => {
            let _ = handle.status_tx.send(NodeStatus::Failed {
                reason: source.to_string(),
            });
            let _ = event_tx.send(LifecycleEvent::ResourceFailed {
                name: name.clone(),
                error: source.to_string(),
            });
            return Err(LifecycleError::Start {
                resource: name,
                source,
            });
        }
    };

    {
        let mut guard = lock_ignoring_poison(&handle.container_id);
        *guard = Some(id.clone());
    }
    {
        let mut guard = lock_ignoring_poison(&handle.started_at);
        *guard = Some(SystemTime::now());
    }
    *lock_ignoring_poison(&handle.addresses) = published_addresses(&resolved_spec, bind_address);
    let _ = handle.status_tx.send(NodeStatus::Running);
    let _ = event_tx.send(LifecycleEvent::ResourceStarted {
        name: name.clone(),
        container_id: id.to_string(),
    });

    // 6. Wait for the healthcheck, for as long as the declared probe needs.
    let budget = health_budget(
        resolved_spec
            .as_container()
            .and_then(|container| container.healthcheck.as_ref()),
    );
    let wait_span = info_span!("wait_healthy", resource = %name);
    match runtime
        .wait_healthy(&id, budget)
        .instrument(wait_span)
        .await
    {
        Ok(()) => {
            let _ = handle.outputs_tx.send(Some(ResolvedDependency {
                kind: resolved_kind,
                project: project.clone(),
            }));
            let _ = handle.status_tx.send(NodeStatus::Healthy);
            let _ = event_tx.send(LifecycleEvent::ResourceHealthy { name: name.clone() });
            exit_watch::watch_exit(
                Arc::clone(&runtime),
                &handle,
                event_tx.clone(),
                name,
                start_mode,
                id,
            );
            Ok(())
        }
        Err(RuntimeError::Timeout { .. }) => {
            let reason = format!("healthcheck timed out after {budget:?}");
            let _ = handle.status_tx.send(NodeStatus::Failed {
                reason: reason.clone(),
            });
            let _ = event_tx.send(LifecycleEvent::ResourceFailed {
                name: name.clone(),
                error: reason,
            });
            Err(LifecycleError::HealthcheckTimeout {
                resource: name,
                timeout: budget,
            })
        }
        Err(source) => {
            // Any error other than a timeout leaves two cases apart. A run
            // that has ended publishes nothing any more, so its addresses are
            // withdrawn (a manual one that returned status zero is finished,
            // not broken). When the inspection cannot say the run ended, it
            // is kept as it is, as it is after a timeout: a service that
            // still runs stays reachable for debugging.
            if let Ok(ContainerStatus::Stopped { exit_code }) = runtime.inspect(&id).await {
                if start_mode == StartMode::Manual && exit_code == Some(0) {
                    exit_watch::settle_after_exit(&handle, &event_tx, &name, start_mode, exit_code);
                    return Ok(());
                }
                *lock_ignoring_poison(&handle.exit_code) = exit_code;
                handle.withdraw_published();
            }
            let _ = handle.status_tx.send(NodeStatus::Failed {
                reason: source.to_string(),
            });
            let _ = event_tx.send(LifecycleEvent::ResourceFailed {
                name: name.clone(),
                error: source.to_string(),
            });
            Err(LifecycleError::Start {
                resource: name,
                source,
            })
        }
    }
}

/// Resolve every interpolatable field of `resource` against `dep_outputs`
/// and the ambient environment, lower the resolved resource to its
/// [`ContainerSpec`] and outputs, then inject the `LSH_<DEP>_<PROPERTY>`
/// automatic environment variables.
///
/// Interpolation happens before lowering, so the canonical parsers for the
/// image reference and healthcheck only ever see fully resolved values
/// (#276). Volume mappings are never interpolated: validation refuses any
/// `${` in them, so they reach their parser exactly as written. The same
/// field walk drives scanning and this substitution, so the two cannot drift.
///
/// A password the manifest does not declare is drawn here, right after
/// interpolation and before lowering, and the returned resource carries it.
/// The database container and every consumer rendering that resource later
/// therefore read the same value (#395).
///
/// Returns the resolved resource or a human-readable diagnostic when an
/// interpolation references an unknown resource, property or environment
/// variable, or when lowering the resolved resource fails.
fn interpolate_lower_and_inject(
    resource: &ResourceKind,
    project: &str,
    name: &str,
    dep_resources: &HashMap<String, ResolvedDependency>,
    extra_env: &HashMap<String, String>,
    consumer: ConsumerKind,
    secrets: &dyn GeneratedSecretStore,
) -> std::result::Result<(ResolvedResource, ResourceKind), String> {
    // `consumer` says which side is asking. This is the whole reason the
    // rendering happens here, in the consumer, rather than once in each
    // producer: the same reference on the same dependency renders to two
    // different addresses depending on the nature of the resource that reads
    // it.

    let mut dep_outputs: HashMap<String, ResourceOutputs> = HashMap::new();
    for (dep_name, dependency) in dep_resources {
        let outputs =
            outputs_for_consumer(&dependency.project, dep_name, &dependency.kind, consumer)
                .map_err(|error| format!("`{name}` cannot reach `{dep_name}`: {error}"))?;
        dep_outputs.insert(dep_name.clone(), outputs);
    }

    let mut ctx = InterpolationContext::from_env()
        .with_env(extra_env.iter().map(|(k, v)| (k.clone(), v.clone())));
    for (dep_name, outputs) in &dep_outputs {
        ctx = ctx.with_resource(dep_name.clone(), outputs.clone());
    }
    let interpolator = Interpolator::new(&ctx);

    // Resolve every interpolatable field before lowering.
    let mut resolved_resource = resource.clone();
    resolved_resource
        .interpolate_in_place(&interpolator)
        .map_err(|e| e.to_string())?;

    // Pin the generated password now through the store, so a restart reuses it: the lowering below
    // and every consumer rendering the stored resource then read the same one.
    secrets
        .pin(
            project,
            name,
            &mut resolved_resource,
            has_persistent_data(resource),
        )
        .map_err(|e| e.to_string())?;

    // Lower the fully resolved resource to its spec and outputs.
    let mut resolved =
        from_resource(project, name, &resolved_resource).map_err(|e| e.to_string())?;

    // Inject LSH_<DEP>_<PROPERTY> variables from the same rendering the
    // interpolations used, so a reference and its automatic variable can never
    // hand the same service two different addresses.
    for (dep_name, outputs) in &dep_outputs {
        let dep_upper = dep_name.to_uppercase().replace('-', "_");
        for (prop, value) in outputs {
            let prop_upper = prop.to_uppercase().replace('-', "_");
            let key = format!("LSH_{dep_upper}_{prop_upper}");
            resolved
                .spec
                .env_mut()
                .entry(key)
                .or_insert_with(|| value.clone());
        }
    }

    Ok((resolved, resolved_resource))
}

#[cfg(unix)]
async fn wait_for_shutdown_signal() {
    use tokio::signal::unix::{SignalKind, signal};
    let mut sigterm = match signal(SignalKind::terminate()) {
        Ok(s) => s,
        Err(e) => {
            warn!("failed to install SIGTERM handler: {e}");
            let _ = tokio::signal::ctrl_c().await;
            return;
        }
    };
    tokio::select! {
        _ = tokio::signal::ctrl_c() => info!("received SIGINT"),
        _ = sigterm.recv() => info!("received SIGTERM"),
    }
}

#[cfg(windows)]
async fn wait_for_shutdown_signal() {
    let _ = tokio::signal::ctrl_c().await;
    info!("received Ctrl+C");
}
