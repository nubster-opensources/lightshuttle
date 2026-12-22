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

use std::collections::{BTreeSet, HashMap};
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
mod startup_tasks;

use startup_tasks::StartupTasks;

use crate::error::RuntimeError;
use crate::lifecycle::error::LifecycleError;
use crate::lifecycle::generated_secret_store::{
    GeneratedSecretStore, InMemoryGeneratedSecretStore,
};
use crate::lifecycle::health_budget::health_budget;
use crate::lifecycle::operation::Operation;
use crate::lifecycle::persistent_data::has_persistent_data;
use crate::lifecycle::plan::LifecyclePlan;
use crate::lifecycle::shutdown_listener::ShutdownListener;
use crate::lifecycle::status::{LifecycleEvent, NodeStatus};
use crate::runtime::{ContainerStatus, ResourceId, ResourceRuntime};
use crate::sync::lock_ignoring_poison;
use lightshuttle_spec::{
    ConsumerKind, InstanceScope, PortBinding, ProcessSpec, PublishedAddress, ResourceOutputs,
    ResourceSpec, declared_host_ports, lower_spec, outputs_for_consumer_with_published,
    published_addresses,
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
    /// Instance the dependency belongs to.
    scope: InstanceScope,
    /// The ports the dependency published, with the host port the daemon
    /// really bound. Empty for the primary instance, which publishes the ports
    /// it declared and reads nothing back; filled for a fork, whose declared
    /// host ports belong to the primary and must never reach a consumer.
    published: Vec<PortBinding>,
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
    /// The ports the last run of a fork was published on, as read back. The
    /// dependants of the resource hold these ports, so a restart asks for
    /// exactly them. Empty for the primary instance, which reads nothing back,
    /// once the run is forgotten, and once its dependants were failed.
    held_ports: Arc<Mutex<Vec<PortBinding>>>,
    /// Which starts of this resource must not go on: a dependency lost the
    /// port they rendered into their environment. Every start takes a ticket
    /// when it begins and reads the verdict before each status it publishes.
    tickets: Arc<Mutex<StartTickets>>,
}

/// The tickets handed to the starts of one resource, and which of them a
/// dependency has since made stale.
///
/// A ticket is stale for good: a newer start never revives an older one.
#[derive(Debug, Default)]
struct StartTickets {
    /// The last ticket handed out.
    last: u64,
    /// Every ticket up to this one is stale.
    stale_up_to: u64,
    /// Why they are stale.
    reason: String,
}

impl NodeHandle {
    /// Stop watching the current run for an end of its own.
    fn abort_exit_watcher(&self) {
        let watcher = lock_ignoring_poison(&self.exit_watcher).take();
        if let Some(watcher) = watcher {
            watcher.abort();
        }
    }

    /// Forgets the watcher of the node if it is the task `watcher`, without
    /// aborting it. A newer watcher is left in place.
    fn forget_exit_watcher(&self, watcher: tokio::task::Id) {
        let mut current = lock_ignoring_poison(&self.exit_watcher);
        if current
            .as_ref()
            .is_some_and(|handle| handle.id() == watcher)
        {
            *current = None;
        }
    }

    /// Takes the ticket of a start that is beginning.
    fn begin_start(&self) -> u64 {
        let mut tickets = lock_ignoring_poison(&self.tickets);
        tickets.last += 1;
        tickets.last
    }

    /// Marks every start begun so far as wired to a port nobody holds any
    /// more. Starts that begin later are not affected.
    fn mark_stale(&self, reason: String) {
        let mut tickets = lock_ignoring_poison(&self.tickets);
        tickets.stale_up_to = tickets.last;
        tickets.reason = reason;
    }

    /// Whether the start holding `ticket` must be abandoned, and why.
    fn stale_reason(&self, ticket: u64) -> Option<String> {
        let tickets = lock_ignoring_poison(&self.tickets);
        (ticket <= tickets.stale_up_to).then(|| tickets.reason.clone())
    }

    /// Whether no start has begun since the one holding `ticket`.
    fn is_latest_start(&self, ticket: u64) -> bool {
        lock_ignoring_poison(&self.tickets).last == ticket
    }

    /// Lets go of the ports the last run held for its dependants, once none
    /// of them is wired to those ports any more.
    fn release_held_ports(&self) {
        lock_ignoring_poison(&self.held_ports).clear();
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
        lock_ignoring_poison(&self.held_ports).clear();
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
    /// Every host port the manifest declares, for any resource. A fork never
    /// publishes one of them: the primary instance may be using it.
    declared_host_ports: Arc<BTreeSet<u16>>,
}

/// A manager shares everything it holds, so a copy drives the same stack. A
/// task that must act on the other resources of the stack, such as the one
/// following a run that ends on its own, owns one.
impl<R: ResourceRuntime + 'static> Clone for LifecycleManager<R> {
    fn clone(&self) -> Self {
        Self {
            plan: Arc::clone(&self.plan),
            runtime: Arc::clone(&self.runtime),
            nodes: self.nodes.clone(),
            event_tx: self.event_tx.clone(),
            extra_env: Arc::clone(&self.extra_env),
            generated_secrets: Arc::clone(&self.generated_secrets),
            admission_closed: Arc::clone(&self.admission_closed),
            declared_host_ports: Arc::clone(&self.declared_host_ports),
        }
    }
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
                    held_ports: Arc::new(Mutex::new(Vec::new())),
                    tickets: Arc::new(Mutex::new(StartTickets::default())),
                },
            );
        }
        let declared_host_ports: BTreeSet<u16> = plan
            .nodes()
            .iter()
            .flat_map(|node| declared_host_ports(&node.resource))
            .collect();
        let manager = Self {
            plan: Arc::new(plan),
            runtime: Arc::new(runtime),
            nodes,
            event_tx,
            extra_env: Arc::new(HashMap::new()),
            generated_secrets: Arc::new(InMemoryGeneratedSecretStore::new()),
            admission_closed: Arc::new(AtomicBool::new(false)),
            declared_host_ports: Arc::new(declared_host_ports),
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
        let Some(scope) = self.plan.nodes().first().map(|node| node.scope.clone()) else {
            return Ok(());
        };
        if self.plan.nodes().iter().all(|node| node.kind == "process") {
            return Ok(());
        }

        self.runtime
            .ensure_instance_network(&scope)
            .await
            .map_err(|source| LifecycleError::Start {
                resource: scope.effective_name(),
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
        // A `JoinSet` aborts its tasks when it is dropped, so dropping the
        // future of `start_all` requests the cancellation of the startup
        // instead of leaving the boot tasks running detached. It does not
        // wait for them: a caller that must, owns the set and uses
        // `start_all_into`.
        let mut tasks = StartupTasks::new();
        self.start_all_into(&mut tasks).await
    }

    /// The body of [`Self::start_all`], over tasks owned by the caller, so the
    /// caller can wait for them after cancelling the startup.
    pub(super) async fn start_all_into(
        &self,
        tasks: &mut StartupTasks,
    ) -> Result<(), LifecycleError> {
        self.ensure_network_if_the_project_holds_a_container()
            .await?;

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
            let scope = node.scope.clone();
            let name = node.name.clone();
            let start_mode = node.start_mode;
            let runtime = Arc::clone(&self.runtime);
            let event_tx = self.event_tx.clone();
            let extra_env = Arc::clone(&self.extra_env);
            let generated_secrets = Arc::clone(&self.generated_secrets);
            let owner = self.clone();

            tasks.spawn(async move {
                start_one(
                    name,
                    resource,
                    scope,
                    runtime,
                    node_handle,
                    dep_status_rxs,
                    dep_outputs_rxs,
                    event_tx,
                    extra_env,
                    generated_secrets,
                    start_mode,
                    Vec::new(),
                    Vec::new(),
                    owner,
                )
                .await
            });
        }

        let mut first_error: Option<LifecycleError> = None;
        while let Some(joined) = tasks.join_next().await {
            match joined {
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
    /// Admission is closed first: once shutdown has begun, a start, a stop or a
    /// restart is refused. The operations already in flight are awaited, for at
    /// most `grace`, and what they started is removed. Every resource ends with
    /// a terminal status: a stop that failed is published as failed, and a
    /// resource that never started is published as stopped.
    ///
    /// # Errors
    ///
    /// Returns the first stop or remove failure encountered as a
    /// [`crate::LifecycleError::Stop`]. Remaining failures are collected during
    /// the sweep but only the first is propagated; the network teardown failure
    /// is logged, never returned.
    #[instrument(skip_all, fields(resources = self.plan.nodes().len()))]
    pub async fn stop_all(&self, grace: Duration) -> Result<(), LifecycleError> {
        self.stop_all_hurried(grace, std::future::pending()).await
    }

    /// Start the stack, wait for `SIGINT` or `SIGTERM`, then stop cleanly.
    ///
    /// This is the opinionated entry point for the `lightshuttle up` command.
    /// It installs the signal handlers before anything starts, so a signal
    /// received during the startup cancels it and tears down what was created.
    /// A second signal during the teardown stops what is left with no grace.
    /// See [`Self::run_until_signal_with`] to supply the source of signals.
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
    /// Returns [`LifecycleError::Start`] when the signal handlers cannot be
    /// registered, and otherwise propagates the errors of
    /// [`Self::run_until_signal_with`].
    pub async fn run_until_signal(&self, grace: Duration) -> Result<(), LifecycleError> {
        let listener = ShutdownListener::install().map_err(|source| LifecycleError::Start {
            resource: "signal handlers".to_owned(),
            source: RuntimeError::InvalidSpec(source.to_string()),
        })?;
        self.run_until_signal_with(listener, grace).await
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

    /// The runtime the manager drives, for a caller that must act on what the
    /// stack leaves behind once it is down.
    #[must_use]
    pub fn runtime(&self) -> &R {
        &self.runtime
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
    scope: InstanceScope,
    runtime: Arc<R>,
    handle: NodeHandle,
    dep_status_rxs: HashMap<String, watch::Receiver<NodeStatus>>,
    mut dep_outputs_rxs: HashMap<String, watch::Receiver<Option<ResolvedDependency>>>,
    event_tx: broadcast::Sender<LifecycleEvent>,
    extra_env: Arc<HashMap<String, String>>,
    generated_secrets: Arc<dyn GeneratedSecretStore>,
    start_mode: StartMode,
    pinned_ports: Vec<PortBinding>,
    locked: Vec<String>,
    owner: LifecycleManager<R>,
) -> Result<(), LifecycleError> {
    let ticket = handle.begin_start();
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
        ResourceKind::Process(_) => match runtime.process_bind_address(&scope).await {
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
    let (mut resolved_spec, resolved_kind) = match interpolate_lower_and_inject(
        &resource,
        &scope,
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

    // A restart of a fork asks for the ports the previous run was published
    // on: its dependants hold them, and a different one would reach none of
    // them. The primary pins nothing.
    pin_ports(&mut resolved_spec, &pinned_ports);
    // A fork never reserves a port the manifest declares. The primary reserves
    // nothing and is left as it is.
    if scope.remaps_host_ports() {
        avoid_declared_ports(&mut resolved_spec, &owner.declared_host_ports);
    }

    if handle.stale_reason(ticket).is_some() {
        abandon_stale_start(&handle, ticket);
        return Ok(());
    }

    // 4. Remove any container left over from a previous run so the
    //    create call below never collides with a stale name.
    let _ = handle.status_tx.send(NodeStatus::Starting);
    if let Err(source) = runtime.remove(resolved_spec.name(), &scope).await {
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

    // A fork asked the daemon for free host ports, so the real ones exist only
    // now. They are read back before anything is published or handed to a
    // dependant, and replace the zeros of the spec: an address built from a
    // zero, or from the declared port of the primary, would point nowhere or at
    // the wrong instance. The primary publishes what it declared and reads
    // nothing. Read right after the start rather than after the health wait:
    // the addresses below are published before it, and a binding is there as
    // soon as the container runs.
    let published = if scope.remaps_host_ports() {
        let read = read_back_host_ports(
            runtime.as_ref(),
            &id,
            &name,
            &mut resolved_spec,
            &owner.declared_host_ports,
        )
        .await
        .and_then(|published| {
            ensure_ports_kept(&name, &pinned_ports, &published)?;
            Ok(published)
        });
        match read {
            Ok(published) => published,
            Err(source) => {
                // A fork run whose ports are unknown, or are ports of the
                // primary instance, must not be left running on them.
                stop_failed_run(runtime.as_ref(), &id, &name).await;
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
        }
    } else {
        Vec::new()
    };
    lock_ignoring_poison(&handle.held_ports).clone_from(&published);
    let holds_ports = !published.is_empty();
    if handle.stale_reason(ticket).is_some() {
        stop_abandoned_run(runtime.as_ref(), &id, &name).await;
        abandon_stale_start(&handle, ticket);
        return Ok(());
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
    let waited = runtime
        .wait_healthy(&id, budget)
        .instrument(wait_span)
        .await;
    // Whatever the wait says, a run whose dependency lost its port is over:
    // it was stopped and failed by that dependency, and what it reports now
    // (healthy, or an error of the stop that ended it) is not its own news.
    if handle.stale_reason(ticket).is_some() {
        stop_abandoned_run(runtime.as_ref(), &id, &name).await;
        abandon_stale_start(&handle, ticket);
        return Ok(());
    }
    match waited {
        Ok(()) => {
            let _ = handle.outputs_tx.send(Some(ResolvedDependency {
                kind: resolved_kind,
                scope: scope.clone(),
                published,
            }));
            let _ = handle.status_tx.send(NodeStatus::Healthy);
            let _ = event_tx.send(LifecycleEvent::ResourceHealthy { name: name.clone() });
            // A fork resource that ends on its own frees the host ports its
            // dependants hold, so the one following it fails them. The primary
            // holds no port and is followed as it always was.
            exit_watch::watch_exit(
                Arc::clone(&runtime),
                &handle,
                event_tx.clone(),
                name,
                start_mode,
                id,
                holds_ports.then_some(owner),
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
            //
            // A fork process that missed the port reserved for it is the
            // exception: it may sit on a port of the primary instance, so it
            // is stopped and withdrawn whatever it still does.
            let missed_reserved_port = scope.remaps_host_ports()
                && matches!(
                    source,
                    RuntimeError::ProcessNotListening { .. }
                        | RuntimeError::ProcessExitedOnReservedPort { .. }
                );
            let mut ended = missed_reserved_port;
            if missed_reserved_port {
                stop_failed_run(runtime.as_ref(), &id, &name).await;
                handle.withdraw_published();
            } else if let Ok(ContainerStatus::Stopped { exit_code }) = runtime.inspect(&id).await {
                if start_mode == StartMode::Manual && exit_code == Some(0) {
                    exit_watch::settle_after_exit(&handle, &event_tx, &name, start_mode, exit_code);
                    return Ok(());
                }
                *lock_ignoring_poison(&handle.exit_code) = exit_code;
                handle.withdraw_published();
                ended = true;
            }
            let _ = handle.status_tx.send(NodeStatus::Failed {
                reason: source.to_string(),
            });
            let _ = event_tx.send(LifecycleEvent::ResourceFailed {
                name: name.clone(),
                error: source.to_string(),
            });
            if ended && holds_ports {
                // The ports this run held are free now, and a dependant may
                // still be wired to them.
                owner.fail_running_dependants(&name, &source, &locked).await;
            }
            Err(LifecycleError::Start {
                resource: name,
                source,
            })
        }
    }
}

/// Ends a start whose dependency lost the port it rendered. The failure was
/// already published by whoever marked it stale, and it belongs to the
/// dependency: no status or event is published here, and an error is not
/// returned, so a boot rollback does not take down the rest of the stack.
///
/// What the run published is withdrawn, unless a newer start of the resource
/// has begun: what is published then is that start's.
fn abandon_stale_start(handle: &NodeHandle, ticket: u64) {
    if handle.is_latest_start(ticket) {
        handle.withdraw_published();
    }
}

/// Stops the container of a run that is being abandoned, and says so when it
/// cannot.
async fn stop_abandoned_run<R: ResourceRuntime>(runtime: &R, id: &ResourceId, name: &str) {
    if let Err(error) = runtime.stop(id, Duration::from_secs(10)).await {
        warn!(resource = %name, %error, "could not stop a run abandoned after its dependency lost its port");
    }
}

/// Stops the run of a fork resource that failed in a way that leaves it on
/// ports nobody vetted, and says so when it cannot.
///
/// The container is kept on the node, so its logs stay readable and the next
/// stop or teardown removes it.
async fn stop_failed_run<R: ResourceRuntime>(runtime: &R, id: &ResourceId, name: &str) {
    if let Err(error) = runtime.stop(id, Duration::from_secs(10)).await {
        warn!(resource = %name, %error, "could not stop a fork run that failed on its ports");
    }
}

/// Tells a fork process which host ports it must never reserve.
fn avoid_declared_ports(spec: &mut ResourceSpec, declared: &BTreeSet<u16>) {
    if let ResourceSpec::Process(process) = spec {
        process.avoided_ports.clone_from(declared);
    }
}

/// Asks `spec` for the host ports a previous run of it was published on.
///
/// A container binding takes the host port of the pinned binding with the same
/// container port, in place of the `0` a fork starts with. A process takes the
/// pinned binding of its declared port as the port the runtime must reserve.
/// A binding with nothing pinned for it is left as it is: on a first start
/// there is nothing pinned at all.
fn pin_ports(spec: &mut ResourceSpec, pinned: &[PortBinding]) {
    if pinned.is_empty() {
        return;
    }
    match spec {
        ResourceSpec::Container(container) => {
            for binding in &mut container.ports {
                if let Some(held) = pinned
                    .iter()
                    .find(|held| held.container_port == binding.container_port)
                {
                    binding.host_port = held.host_port;
                }
            }
        }
        ResourceSpec::Process(process) => {
            process.pinned_port = process.port.and_then(|declared| {
                pinned
                    .iter()
                    .find(|held| held.container_port == declared)
                    .map(|held| held.host_port)
            });
        }
    }
}

/// Fails when a restarted resource came back on other ports than the ones its
/// dependants hold.
///
/// The runtime is asked for exactly those ports and fails the start when it
/// cannot have them, so a mismatch here means the answer of the runtime cannot
/// be trusted: the restart fails rather than publish a port nobody reads.
fn ensure_ports_kept(
    resource: &str,
    pinned: &[PortBinding],
    published: &[PortBinding],
) -> Result<(), RuntimeError> {
    for held in pinned {
        let kept = published.iter().any(|binding| {
            binding.container_port == held.container_port && binding.host_port == held.host_port
        });
        if !kept {
            return Err(RuntimeError::InvalidSpec(format!(
                "`{resource}` came back without port {} published on {}, the port its \
                 dependants hold",
                held.container_port, held.host_port
            )));
        }
    }
    Ok(())
}

/// Reads the host ports a fork really got, and writes them into `spec`, in
/// place of the zeros a container was started with and of the port a process
/// declared.
///
/// Returns the resulting bindings, which a consumer renders its references
/// from. A container binding carries the container port and the host port the
/// daemon chose. A process binding carries its declared port and the port
/// reserved for it, which is also written into the spec: the declared port
/// belongs to the primary instance. A spec declaring no port has nothing to
/// read and returns no binding.
///
/// # Errors
///
/// Returns the runtime's error when the ports cannot be read, and
/// [`RuntimeError::MissingPublishedPort`] naming `resource` and the container
/// port when the daemon reports no usable host port for a declared one: a zero
/// would be propagated into every address built from it.
async fn read_back_host_ports<R: ResourceRuntime>(
    runtime: &R,
    id: &ResourceId,
    resource: &str,
    spec: &mut ResourceSpec,
    declared: &BTreeSet<u16>,
) -> Result<Vec<PortBinding>, RuntimeError> {
    let container = match spec {
        ResourceSpec::Container(container) => container,
        ResourceSpec::Process(process) => {
            return read_back_process_port(runtime, id, resource, process, declared).await;
        }
    };
    if container.ports.is_empty() {
        return Ok(Vec::new());
    }
    let published = runtime.published_ports(id).await?;
    for binding in &mut container.ports {
        let real = published
            .iter()
            .find(|port| port.container_port == binding.container_port && port.host_port != 0)
            .ok_or_else(|| RuntimeError::MissingPublishedPort {
                resource: resource.to_owned(),
                container_port: binding.container_port,
            })?;
        ensure_not_declared(resource, real.host_port, declared)?;
        binding.host_port = real.host_port;
    }
    Ok(container.ports.clone())
}

/// Fails when a fork was given a host port that the manifest declares.
///
/// The declared ports belong to the primary instance: it may be using one
/// while the fork starts, or start on it later.
fn ensure_not_declared(
    resource: &str,
    host_port: u16,
    declared: &BTreeSet<u16>,
) -> Result<(), RuntimeError> {
    if declared.contains(&host_port) {
        return Err(RuntimeError::DeclaredPortTaken {
            resource: resource.to_owned(),
            port: host_port,
        });
    }
    Ok(())
}

/// Reads the port reserved for a fork's process and writes it into `process`.
///
/// # Errors
///
/// Returns the runtime's error when the ports cannot be read, and
/// [`RuntimeError::MissingPublishedPort`] naming `resource` and the declared
/// port when the runtime reports no usable port for it.
async fn read_back_process_port<R: ResourceRuntime>(
    runtime: &R,
    id: &ResourceId,
    resource: &str,
    process: &mut ProcessSpec,
    declared_elsewhere: &BTreeSet<u16>,
) -> Result<Vec<PortBinding>, RuntimeError> {
    let Some(declared) = process.port else {
        return Ok(Vec::new());
    };
    let reserved = runtime
        .published_ports(id)
        .await?
        .into_iter()
        .find(|port| port.container_port == declared && port.host_port != 0)
        .ok_or_else(|| RuntimeError::MissingPublishedPort {
            resource: resource.to_owned(),
            container_port: declared,
        })?;
    ensure_not_declared(resource, reserved.host_port, declared_elsewhere)?;
    process.port = Some(reserved.host_port);
    Ok(vec![PortBinding::new(
        declared,
        None,
        reserved.host_port,
        process.port_scheme,
    )])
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
    scope: &InstanceScope,
    name: &str,
    dep_resources: &HashMap<String, ResolvedDependency>,
    extra_env: &HashMap<String, String>,
    consumer: ConsumerKind,
    secrets: &dyn GeneratedSecretStore,
) -> std::result::Result<(ResourceSpec, ResourceKind), String> {
    // `consumer` says which side is asking. This is the whole reason the
    // rendering happens here, in the consumer, rather than once in each
    // producer: the same reference on the same dependency renders to two
    // different addresses depending on the nature of the resource that reads
    // it.

    let mut dep_outputs: HashMap<String, ResourceOutputs> = HashMap::new();
    for (dep_name, dependency) in dep_resources {
        let outputs = outputs_for_consumer_with_published(
            &dependency.scope,
            dep_name,
            &dependency.kind,
            consumer,
            &dependency.published,
        )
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
            &scope.effective_name(),
            name,
            &mut resolved_resource,
            has_persistent_data(resource),
        )
        .map_err(|e| e.to_string())?;

    // Lower the fully resolved resource to the spec it starts from. Its own
    // outputs are not read: a dependant renders them for itself, from what the
    // resource published.
    let mut lowered = lower_spec(scope, name, &resolved_resource).map_err(|e| e.to_string())?;

    // Inject LSH_<DEP>_<PROPERTY> variables from the same rendering the
    // interpolations used, so a reference and its automatic variable can never
    // hand the same service two different addresses.
    for (dep_name, outputs) in &dep_outputs {
        let dep_upper = dep_name.to_uppercase().replace('-', "_");
        for (prop, value) in outputs {
            let prop_upper = prop.to_uppercase().replace('-', "_");
            let key = format!("LSH_{dep_upper}_{prop_upper}");
            lowered
                .env_mut()
                .entry(key)
                .or_insert_with(|| value.clone());
        }
    }

    Ok((lowered, resolved_resource))
}
