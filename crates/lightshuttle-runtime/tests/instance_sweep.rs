//! Tests of [`sweep_instance`] against a scripted in-memory double.
//!
//! `sweep_instance` exists because `lightshuttle down` never talks to a
//! running `up` supervisor: it discovers a project's containers purely by
//! label. If `up` is still booting the stack, it can create a container
//! right after `down` took its first listing, leaving a container attached
//! to the project network that a single-pass teardown would never see. Every
//! test below drives that race, and the two failure paths (a container that
//! never stops cooperating, a network that refuses to go away), through
//! [`ScriptedRuntime`], never against a real Docker daemon.

#![allow(clippy::must_use_candidate)]

use std::collections::{HashMap, HashSet};
use std::net::IpAddr;
use std::num::NonZeroU32;
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use lightshuttle_runtime::{
    ContainerStatus, InstanceInventory, InstanceScope, LogChunkStream, ManagedContainer,
    PublishedPort, ResourceId, ResourceRuntime, Result, RuntimeError, SweepFailure, SweepPolicy,
    sweep_instance, sweep_instance_observed,
};
use lightshuttle_spec::{InstanceKey, LABEL_PROJECT, LABEL_RESOURCE, ResourceSpec};
use tokio::time::Instant;

/// One container tracked by [`ScriptedRuntime`]: its identifier and the
/// resource it belongs to.
#[derive(Clone)]
struct Container {
    id: ResourceId,
    resource: String,
    status: ContainerStatus,
    labels: HashMap<String, String>,
}

/// Scope of the primary instance every untargeted test sweeps.
fn demo() -> InstanceScope {
    InstanceScope::primary("demo")
}

/// Scope of the fork `key` of `project`.
fn fork_of(project: &str, key: &str) -> InstanceScope {
    let key = InstanceKey::parse(key).expect("the key is valid");
    InstanceScope::keyed(project, key, std::path::PathBuf::from("/work/tree"))
}

/// A scripted supervisor reaction: removing a container for `trigger`
/// resource makes a fresh container for `spawns` resource appear. `repeats`
/// keeps the rule alive after it fires once, modelling a supervisor that
/// keeps recreating the same resource forever instead of reacting only to
/// its predecessor's removal.
#[derive(Clone)]
struct SpawnRule {
    spawns: String,
    repeats: bool,
}

/// Mutable state behind [`ScriptedRuntime`], behind a single mutex so the
/// double stays consistent across the sequential calls `sweep_instance`
/// makes.
struct State {
    containers: Vec<Container>,
    list_calls: u32,
    network_teardown_calls: u32,
    always_fail_network_teardown: bool,
    transient_network_teardown_failures: u32,
    transient_list_failures: u32,
    failing_stops: HashSet<String>,
    spawn_rules: HashMap<String, SpawnRule>,
    next_spawned_id: u64,
    stopped_ids: Vec<String>,
    removed_ids: Vec<String>,
    torn_down_networks: Vec<String>,
}

/// In-memory double standing in for a Docker daemon plus a still-booting
/// `lightshuttle up` supervisor. `sweep_instance` only ever reaches this type
/// through the narrow [`ResourceRuntime`] and [`ProjectInventory`] traits,
/// exactly like the real `DockerRuntime`.
///
/// Faithfulness: a single-pass implementation of `sweep_instance` (list once,
/// stop and remove what it saw, tear the network down immediately) fails
/// `sweep_removes_a_container_created_after_the_first_listing` against this
/// double, because the container spawned by removing `lightshuttle_otel` is
/// still attached to the network when that immediate teardown runs.
struct ScriptedRuntime {
    state: Mutex<State>,
}

/// Builds a [`RuntimeError`] the double can raise without a Docker client:
/// [`RuntimeError::Timeout`] needs no `bollard` error to construct, unlike
/// every other variant tied to a daemon response.
fn scripted_error(operation: &'static str) -> RuntimeError {
    RuntimeError::Timeout {
        operation,
        after: Duration::ZERO,
    }
}

impl ScriptedRuntime {
    /// An empty daemon: no container, no scripted reaction, network
    /// teardown succeeds whenever nothing is attached to it.
    fn new() -> Self {
        Self {
            state: Mutex::new(State {
                containers: Vec::new(),
                list_calls: 0,
                network_teardown_calls: 0,
                always_fail_network_teardown: false,
                transient_network_teardown_failures: 0,
                transient_list_failures: 0,
                failing_stops: HashSet::new(),
                spawn_rules: HashMap::new(),
                next_spawned_id: 0,
                stopped_ids: Vec::new(),
                removed_ids: Vec::new(),
                torn_down_networks: Vec::new(),
            }),
        }
    }

    /// Locks the scripted state, panicking loudly on poisoning rather than
    /// silently producing a wrong report.
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().expect("scripted runtime mutex poisoned")
    }

    /// Seeds the daemon with a container for `resource`, present before the
    /// sweep's first listing.
    fn with_initial_container(self, resource: &str) -> Self {
        self.with_container_of(&demo(), resource)
    }

    /// Seeds the daemon with a running container of `resource` carrying the
    /// labels `scope` gives its containers.
    fn with_container_of(self, scope: &InstanceScope, resource: &str) -> Self {
        let id = ResourceId::new(format!("seed-{}-{resource}", scope.effective_name()));
        self.lock().containers.push(Container {
            id,
            resource: resource.to_owned(),
            status: ContainerStatus::Running,
            labels: scope.resource_labels(resource),
        });
        self
    }

    /// Seeds the daemon with a container as a 0.6.1 release created it: the
    /// project and resource labels only.
    fn with_legacy_container(self, project: &str, resource: &str) -> Self {
        let id = ResourceId::new(format!("legacy-{resource}"));
        self.lock().containers.push(Container {
            id,
            resource: resource.to_owned(),
            status: ContainerStatus::Running,
            labels: HashMap::from([
                (LABEL_PROJECT.to_owned(), project.to_owned()),
                (LABEL_RESOURCE.to_owned(), resource.to_owned()),
            ]),
        });
        self
    }

    /// Seeds the daemon with an exited container for `resource`, as a manual
    /// resource leaves behind once it has finished.
    fn with_exited_container(self, resource: &str, exit_code: i32) -> Self {
        let id = ResourceId::new(format!("seed-{resource}"));
        self.lock().containers.push(Container {
            id,
            resource: resource.to_owned(),
            status: ContainerStatus::Stopped {
                exit_code: Some(exit_code),
            },
            labels: demo().resource_labels(resource),
        });
        self
    }

    /// Configures `stop` to fail every time it is called for `resource`; the
    /// container is still removed afterwards, matching the sweep's contract
    /// that a failed stop does not block removal.
    fn fail_stop_for(self, resource: &str) -> Self {
        self.lock().failing_stops.insert(resource.to_owned());
        self
    }

    /// Configures `teardown_instance_network` to fail unconditionally,
    /// modelling a network the daemon refuses to remove for a reason
    /// unrelated to dangling containers.
    fn always_fail_network_teardown(self) -> Self {
        self.lock().always_fail_network_teardown = true;
        self
    }

    /// Configures `teardown_instance_network` to fail its first `times` calls
    /// then behave normally, modelling a daemon that is briefly busy
    /// releasing the last endpoint.
    fn fail_network_teardown_times(self, times: u32) -> Self {
        self.lock().transient_network_teardown_failures = times;
        self
    }

    /// Configures `list_managed` to fail its first `times` calls then behave
    /// normally, modelling a daemon that briefly stops answering.
    fn fail_list_times(self, times: u32) -> Self {
        self.lock().transient_list_failures = times;
        self
    }

    /// Scripts a one-shot supervisor reaction: the first time a container
    /// for `trigger` resource is removed, a fresh container for `spawns`
    /// resource appears, modelling `up` starting a dependent once its
    /// predecessor is gone.
    fn spawn_once_after_removal(self, trigger: &str, spawns: &str) -> Self {
        self.lock().spawn_rules.insert(
            trigger.to_owned(),
            SpawnRule {
                spawns: spawns.to_owned(),
                repeats: false,
            },
        );
        self
    }

    /// Scripts an endlessly reappearing container: every time a container
    /// for `resource` is removed, a fresh one for the same resource appears
    /// immediately, modelling a supervisor stuck recreating it (a
    /// crash-loop, or a healthcheck that keeps restarting it).
    fn respawn_forever(self, resource: &str) -> Self {
        self.lock().spawn_rules.insert(
            resource.to_owned(),
            SpawnRule {
                spawns: resource.to_owned(),
                repeats: true,
            },
        );
        self
    }

    /// Identifiers of every container the sweep asked to stop.
    fn stopped_ids(&self) -> Vec<String> {
        self.lock().stopped_ids.clone()
    }

    /// Identifiers of every container the sweep removed.
    fn removed_ids(&self) -> Vec<String> {
        self.lock().removed_ids.clone()
    }

    /// Effective names of the instances whose network was torn down.
    fn torn_down_networks(&self) -> Vec<String> {
        self.lock().torn_down_networks.clone()
    }

    /// Number of containers the daemon still holds.
    fn container_count(&self) -> usize {
        self.lock().containers.len()
    }

    /// Number of times `list_managed` was called.
    fn list_calls(&self) -> u32 {
        self.lock().list_calls
    }

    /// Number of times `teardown_instance_network` was called.
    fn network_teardown_calls(&self) -> u32 {
        self.lock().network_teardown_calls
    }
}

impl InstanceInventory for ScriptedRuntime {
    async fn list_managed(&self, scope: &InstanceScope) -> Result<Vec<ManagedContainer>> {
        let mut state = self.lock();
        state.list_calls += 1;
        if state.transient_list_failures > 0 {
            state.transient_list_failures -= 1;
            return Err(scripted_error("scripted transient listing failure"));
        }
        let mut containers: Vec<ManagedContainer> = state
            .containers
            .iter()
            .filter(|container| scope.owns(&container.labels))
            .map(|container| ManagedContainer {
                id: container.id.clone(),
                resource: container.resource.clone(),
                status: container.status.clone(),
                instance: container
                    .labels
                    .get(lightshuttle_spec::LABEL_INSTANCE)
                    .cloned(),
            })
            .collect();
        containers.sort_by(|a, b| a.resource.cmp(&b.resource));
        Ok(containers)
    }
}

impl ResourceRuntime for ScriptedRuntime {
    async fn start(&self, _spec: &ResourceSpec) -> Result<ResourceId> {
        Err(scripted_error("start is not used by sweep_instance"))
    }

    async fn stop(&self, id: &ResourceId, _grace: Duration) -> Result<()> {
        let mut state = self.lock();
        state.stopped_ids.push(id.as_str().to_owned());
        let Some(resource) = state
            .containers
            .iter()
            .find(|container| &container.id == id)
            .map(|container| container.resource.clone())
        else {
            return Ok(());
        };
        if state.failing_stops.contains(&resource) {
            return Err(scripted_error("scripted stop failure"));
        }
        Ok(())
    }

    async fn wait_exit(&self, _id: &ResourceId) -> Result<Option<i32>> {
        std::future::pending().await
    }

    async fn remove(&self, name: &str, scope: &InstanceScope) -> Result<()> {
        let mut state = self.lock();
        let Some(position) = state
            .containers
            .iter()
            .position(|container| container.id.as_str() == name)
        else {
            return Ok(());
        };
        // The same guard the real runtime applies: another instance's
        // container is refused, never removed.
        if !scope.owns(&state.containers[position].labels) {
            return Err(RuntimeError::NotOwned {
                name: name.to_owned(),
                owner: state.containers[position]
                    .labels
                    .get(LABEL_PROJECT)
                    .cloned()
                    .unwrap_or_default(),
            });
        }
        let removed = state.containers.remove(position);
        state.removed_ids.push(name.to_owned());

        if let Some(rule) = state.spawn_rules.get(&removed.resource).cloned() {
            state.next_spawned_id += 1;
            let spawned_id =
                ResourceId::new(format!("spawned-{}-{}", rule.spawns, state.next_spawned_id));
            state.containers.push(Container {
                id: spawned_id,
                resource: rule.spawns.clone(),
                status: ContainerStatus::Running,
                labels: removed.labels.clone(),
            });
            if !rule.repeats {
                state.spawn_rules.remove(&removed.resource);
            }
        }
        Ok(())
    }

    async fn inspect(&self, _id: &ResourceId) -> Result<ContainerStatus> {
        Err(scripted_error("inspect is not used by sweep_instance"))
    }

    async fn wait_healthy(&self, _id: &ResourceId, _timeout: Duration) -> Result<()> {
        Err(scripted_error("wait_healthy is not used by sweep_instance"))
    }

    async fn logs(&self, _id: &ResourceId, _follow: bool) -> Result<LogChunkStream> {
        Err(scripted_error("logs is not used by sweep_instance"))
    }

    async fn ensure_instance_network(&self, _scope: &InstanceScope) -> Result<()> {
        Err(scripted_error(
            "ensure_instance_network is not used by sweep_instance",
        ))
    }

    async fn teardown_instance_network(&self, scope: &InstanceScope) -> Result<()> {
        let mut state = self.lock();
        state.network_teardown_calls += 1;
        state.torn_down_networks.push(scope.effective_name());
        if state.always_fail_network_teardown {
            return Err(scripted_error("scripted network teardown failure"));
        }
        if state.transient_network_teardown_failures > 0 {
            state.transient_network_teardown_failures -= 1;
            return Err(scripted_error(
                "scripted transient network teardown failure",
            ));
        }
        if state
            .containers
            .iter()
            .any(|container| scope.owns(&container.labels))
        {
            Err(scripted_error(
                "network teardown fails while a container is still attached",
            ))
        } else {
            Ok(())
        }
    }

    async fn published_ports(&self, _id: &ResourceId) -> Result<Vec<PublishedPort>> {
        unimplemented!("not used by this test")
    }

    async fn process_bind_address(&self, _scope: &InstanceScope) -> Result<IpAddr> {
        unimplemented!("not used by this test")
    }
}

/// A container created after the sweep's first listing (the still-booting
/// `up` supervisor replaces the collector with `app` once the collector is
/// gone) must not be left behind: the sweep has to relist after a removal
/// and catch it before tearing the network down. A naive single-pass
/// implementation fails this test, see [`ScriptedRuntime`]'s doc comment.
#[tokio::test(start_paused = true)]
async fn sweep_removes_a_container_created_after_the_first_listing() {
    let runtime = ScriptedRuntime::new()
        .with_initial_container("lightshuttle_otel")
        .spawn_once_after_removal("lightshuttle_otel", "app");
    let policy = SweepPolicy::with_grace(Duration::from_secs(1));
    let settle_delay = policy.settle_delay;

    let started_at = Instant::now();
    let report = sweep_instance(&runtime, &demo(), policy).await;
    let elapsed = started_at.elapsed();
    let sweep_list_calls = runtime.list_calls();

    assert_eq!(
        report.removed_resources,
        vec!["lightshuttle_otel".to_owned(), "app".to_owned()],
        "otel must be removed before the spawned app is caught: {report:?}"
    );
    assert!(
        report.failures.is_empty(),
        "unexpected failures: {report:?}"
    );
    assert!(report.is_clean(), "report should be clean: {report:?}");
    assert_eq!(
        runtime.network_teardown_calls(),
        1,
        "the network teardown must only be attempted once, after app is gone too"
    );
    assert!(
        runtime
            .list_managed(&demo())
            .await
            .expect("listing succeeds")
            .is_empty(),
        "no container should remain on the daemon"
    );
    assert!(
        report.passes >= 2,
        "a second pass is needed to catch app: {report:?}"
    );
    assert_eq!(
        sweep_list_calls, report.passes,
        "the sweep must list exactly once per pass"
    );
    assert!(
        elapsed >= settle_delay,
        "the settle delay must be honoured before relisting, elapsed {elapsed:?}"
    );
}

/// No container exists at all, e.g. a previous `down` already cleaned them
/// up but crashed before tearing the network down: the sweep must reclaim
/// the orphaned network on the very first pass, without paying a settle
/// delay that has nothing to wait for.
#[tokio::test(start_paused = true)]
async fn sweep_reclaims_an_orphaned_network_without_settling() {
    let runtime = ScriptedRuntime::new();
    let policy = SweepPolicy::with_grace(Duration::from_secs(1));

    let started_at = Instant::now();
    let report = sweep_instance(&runtime, &demo(), policy).await;
    let elapsed = started_at.elapsed();

    assert_eq!(
        runtime.network_teardown_calls(),
        1,
        "the network teardown must be attempted exactly once"
    );
    assert_eq!(report.passes, 1, "a single pass suffices: {report:?}");
    assert_eq!(
        elapsed,
        Duration::ZERO,
        "nothing was removed, so no settle delay should be paid"
    );
    assert!(report.is_clean(), "report should be clean: {report:?}");
}

/// A supervisor endlessly recreating `app` (a crash-loop, or a healthcheck
/// that keeps restarting it) must not turn the sweep into an infinite loop:
/// the pass budget bounds the run, and whatever is still there when the
/// budget runs out is reported instead of chased forever.
#[tokio::test(start_paused = true)]
async fn sweep_stops_after_max_passes_when_containers_keep_reappearing() {
    let runtime = ScriptedRuntime::new()
        .with_initial_container("app")
        .respawn_forever("app");
    let mut policy = SweepPolicy::with_grace(Duration::from_secs(1));
    policy.max_passes = NonZeroU32::new(3).expect("3 is nonzero");

    let report = sweep_instance(&runtime, &demo(), policy).await;

    assert_eq!(
        report.passes, 3,
        "the sweep must stop exactly at the pass budget: {report:?}"
    );
    assert!(
        report.failures.iter().any(|failure| matches!(
            failure,
            SweepFailure::ContainersRemaining { resources }
                if resources.iter().any(|resource| resource == "app")
        )),
        "the report must name app as still remaining: {report:?}"
    );
    assert!(
        !report.is_clean(),
        "a sweep that gives up on a remaining container is not clean: {report:?}"
    );
}

/// A container whose stop fails (it ignores `SIGTERM` and the daemon reports
/// the grace-period kill as an error) must still be removed: one failing
/// step does not block the rest of the teardown.
#[tokio::test(start_paused = true)]
async fn sweep_removes_a_container_whose_stop_failed() {
    let runtime = ScriptedRuntime::new()
        .with_initial_container("app")
        .fail_stop_for("app");
    let policy = SweepPolicy::with_grace(Duration::from_secs(1));

    let report = sweep_instance(&runtime, &demo(), policy).await;

    assert!(
        report.failures.iter().any(|failure| matches!(
            failure,
            SweepFailure::Stop { resource, .. } if resource == "app"
        )),
        "a Stop failure for app must be recorded: {report:?}"
    );
    assert!(
        report.removed_resources.contains(&"app".to_owned()),
        "app must still be removed despite the failed stop: {report:?}"
    );
    assert!(
        runtime
            .list_managed(&demo())
            .await
            .expect("listing succeeds")
            .is_empty(),
        "no container should remain on the daemon"
    );
    assert!(
        !report.is_clean(),
        "a sweep with a recorded failure is not clean: {report:?}"
    );
}

/// The project network refuses to go away for a reason unrelated to
/// dangling containers (a permission issue, a stale endpoint left by another
/// tool, ...): the sweep retries a bounded number of times, then gives up
/// with exactly one failure in the report instead of one per attempt.
#[tokio::test(start_paused = true)]
async fn sweep_reports_a_persistent_network_teardown_failure() {
    let runtime = ScriptedRuntime::new().always_fail_network_teardown();
    let mut policy = SweepPolicy::with_grace(Duration::from_secs(1));
    policy.max_passes = NonZeroU32::new(3).expect("3 is nonzero");

    let report = sweep_instance(&runtime, &demo(), policy).await;

    let network_teardown_failures = report
        .failures
        .iter()
        .filter(|failure| matches!(failure, SweepFailure::NetworkTeardown { .. }))
        .count();
    assert_eq!(
        network_teardown_failures, 1,
        "exactly one failure must be recorded, not one per retry: {report:?}"
    );
    assert!(
        runtime.network_teardown_calls() <= 3,
        "the teardown must not be retried past max_passes, got {} calls",
        runtime.network_teardown_calls()
    );
    assert!(
        !report.is_clean(),
        "a persistent teardown failure is not clean: {report:?}"
    );
}

/// The daemon rejects the network teardown twice, then accepts it: the sweep
/// must retry on later passes and end clean, not report the transient
/// failures it recovered from.
#[tokio::test(start_paused = true)]
async fn sweep_recovers_from_a_transient_network_teardown_failure() {
    let runtime = ScriptedRuntime::new().fail_network_teardown_times(2);
    let policy = SweepPolicy::with_grace(Duration::from_secs(1));

    let report = sweep_instance(&runtime, &demo(), policy).await;

    assert_eq!(
        runtime.network_teardown_calls(),
        3,
        "two rejected attempts, then the one that succeeds"
    );
    assert_eq!(report.passes, 3, "one pass per attempt: {report:?}");
    assert!(
        report.is_clean(),
        "recovered failures must not be reported: {report:?}"
    );
}

/// The daemon fails to list containers once, then answers: the sweep must
/// retry the listing, still remove the container and reclaim the network,
/// and end clean.
#[tokio::test(start_paused = true)]
async fn sweep_recovers_from_a_transient_listing_failure() {
    let runtime = ScriptedRuntime::new()
        .with_initial_container("app")
        .fail_list_times(1);
    let policy = SweepPolicy::with_grace(Duration::from_secs(1));

    let report = sweep_instance(&runtime, &demo(), policy).await;

    assert_eq!(
        report.removed_resources,
        vec!["app".to_owned()],
        "the container must be removed once the listing answers: {report:?}"
    );
    assert_eq!(
        runtime.network_teardown_calls(),
        1,
        "the network is reclaimed once app is gone"
    );
    assert!(
        report.is_clean(),
        "a recovered listing failure must not be reported: {report:?}"
    );
}

/// A manual resource that finished, or failed, leaves an exited container
/// behind. `down` discovers containers by label and must remove it like any
/// other, whatever its status, or the project network would never go away.
#[tokio::test(start_paused = true)]
async fn down_sweeps_manual_resources_whatever_their_status() {
    let runtime = ScriptedRuntime::new()
        .with_initial_container("api")
        .with_exited_container("job_done", 0)
        .with_exited_container("job_failed", 3);
    let policy = SweepPolicy::with_grace(Duration::from_secs(1));

    let report = sweep_instance(&runtime, &demo(), policy).await;

    let mut removed = report.removed_resources.clone();
    removed.sort();
    assert_eq!(removed, vec!["api", "job_done", "job_failed"], "{report:?}");
    assert!(report.is_clean(), "report should be clean: {report:?}");
    assert!(
        runtime
            .list_managed(&demo())
            .await
            .expect("listing succeeds")
            .is_empty(),
        "no container should remain on the daemon"
    );
}

/// What the observer saw of one pass: owned copies, since the outcome only
/// borrows from the report being built.
#[derive(Debug, PartialEq, Eq)]
struct ObservedPass {
    pass: u32,
    stopped_resources: Vec<String>,
    removed_resources: Vec<String>,
    failure_count: usize,
    at: Duration,
}

/// Progress is the point of the observer: each pass must be reported when it
/// completes, in order, and before the settle pause that follows it, not
/// all at once when the sweep returns. With the clock paused, a report made
/// at the end would carry the settle delay in its timestamp.
#[tokio::test(start_paused = true)]
async fn sweep_reports_each_pass_when_it_completes() {
    let runtime = ScriptedRuntime::new()
        .with_initial_container("lightshuttle_otel")
        .spawn_once_after_removal("lightshuttle_otel", "app");
    let policy = SweepPolicy::with_grace(Duration::from_secs(1));
    let settle_delay = policy.settle_delay;
    let started_at = Instant::now();
    let mut observed = Vec::new();

    let report = sweep_instance_observed(&runtime, &demo(), policy, |outcome| {
        observed.push(ObservedPass {
            pass: outcome.pass,
            stopped_resources: outcome.stopped_resources.to_vec(),
            removed_resources: outcome.removed_resources.to_vec(),
            failure_count: outcome.failures.len(),
            at: started_at.elapsed(),
        });
    })
    .await;

    assert_eq!(
        observed.len(),
        report.passes as usize,
        "one call per pass: {observed:?}"
    );
    let numbers: Vec<u32> = observed.iter().map(|pass| pass.pass).collect();
    assert_eq!(
        numbers,
        vec![1, 2, 3],
        "passes arrive in order: {observed:?}"
    );
    assert_eq!(
        observed[0].stopped_resources,
        vec!["lightshuttle_otel".to_owned()]
    );
    assert_eq!(
        observed[0].removed_resources,
        vec!["lightshuttle_otel".to_owned()]
    );
    assert_eq!(observed[1].stopped_resources, vec!["app".to_owned()]);
    assert!(
        observed[2].stopped_resources.is_empty() && observed[2].removed_resources.is_empty(),
        "the last pass only finds the project empty: {observed:?}"
    );
    assert_eq!(
        observed[0].at,
        Duration::ZERO,
        "pass 1 is reported before the settle pause, not at the end"
    );
    assert_eq!(
        observed[1].at, settle_delay,
        "pass 2 is reported as it ends, one settle pause after pass 1"
    );
}

/// A pass that fails must say so when it ends, so an interrupted `down`
/// still shows the failure it already met.
#[tokio::test(start_paused = true)]
async fn sweep_reports_a_pass_failure_with_the_pass_that_met_it() {
    let runtime = ScriptedRuntime::new()
        .with_initial_container("app")
        .fail_stop_for("app");
    let policy = SweepPolicy::with_grace(Duration::from_secs(1));
    let mut failure_counts = Vec::new();

    let report = sweep_instance_observed(&runtime, &demo(), policy, |outcome| {
        failure_counts.push((outcome.pass, outcome.failures.len()));
    })
    .await;

    assert_eq!(report.failures.len(), 1, "one stop failure: {report:?}");
    assert_eq!(
        failure_counts.first(),
        Some(&(1, 1)),
        "the stop failure belongs to pass 1: {failure_counts:?}"
    );
    assert!(
        failure_counts.iter().skip(1).all(|(_, count)| *count == 0),
        "later passes must not repeat it: {failure_counts:?}"
    );
}

/// Review focus 3: a `down` of the primary while forks run leaves the forks
/// alone. The double decides ownership with [`InstanceScope::owns`], like the
/// real runtime, so a sweep that reached a fork would show in the table.
#[tokio::test(start_paused = true)]
async fn sweeping_the_primary_leaves_every_fork_alone() {
    let fork = fork_of("demo", "k");
    let runtime = ScriptedRuntime::new()
        .with_container_of(&demo(), "api")
        .with_container_of(&demo(), "db")
        .with_container_of(&fork, "api")
        .with_container_of(&fork, "db");
    let policy = SweepPolicy::with_grace(Duration::from_secs(1));

    let report = sweep_instance(&runtime, &demo(), policy).await;

    assert!(report.is_clean(), "report should be clean: {report:?}");
    assert_eq!(
        report.removed_resources,
        vec!["api".to_owned(), "db".to_owned()]
    );
    let untouched = ["seed-demo.k-api".to_owned(), "seed-demo.k-db".to_owned()];
    for id in &untouched {
        assert!(
            !runtime.stopped_ids().contains(id),
            "the fork container {id} must not be stopped"
        );
        assert!(
            !runtime.removed_ids().contains(id),
            "the fork container {id} must not be removed"
        );
    }
    assert_eq!(runtime.container_count(), 2, "both fork containers remain");
    assert_eq!(
        runtime.torn_down_networks(),
        vec!["demo".to_owned()],
        "only the network of the primary is torn down"
    );
    assert_eq!(
        runtime
            .list_managed(&fork)
            .await
            .expect("listing succeeds")
            .len(),
        2,
        "the fork still lists its containers"
    );
}

/// The converse: sweeping a fork leaves the primary alone.
#[tokio::test(start_paused = true)]
async fn sweeping_a_fork_leaves_the_primary_alone() {
    let fork = fork_of("demo", "k");
    let runtime = ScriptedRuntime::new()
        .with_container_of(&demo(), "api")
        .with_container_of(&fork, "api");
    let policy = SweepPolicy::with_grace(Duration::from_secs(1));

    let report = sweep_instance(&runtime, &fork, policy).await;

    assert!(report.is_clean(), "report should be clean: {report:?}");
    assert_eq!(runtime.removed_ids(), vec!["seed-demo.k-api".to_owned()]);
    assert_eq!(runtime.torn_down_networks(), vec!["demo.k".to_owned()]);
    assert_eq!(
        runtime.container_count(),
        1,
        "the primary container remains"
    );
}

/// Review focus 4: a container created by a 0.6.1 release carries only
/// `lightshuttle.project=<project>`. The primary still lists, stops and
/// removes it, and it reports no fork key.
#[tokio::test(start_paused = true)]
async fn containers_from_0_6_1_are_still_swept_by_the_primary() {
    let runtime = ScriptedRuntime::new().with_legacy_container("demo", "db");
    let policy = SweepPolicy::with_grace(Duration::from_secs(1));

    let listed = runtime
        .list_managed(&demo())
        .await
        .expect("listing succeeds");
    assert_eq!(listed.len(), 1, "the legacy container is the primary's");
    assert_eq!(listed[0].instance, None, "it names no fork");

    let report = sweep_instance(&runtime, &demo(), policy).await;

    assert!(report.is_clean(), "report should be clean: {report:?}");
    assert_eq!(report.removed_resources, vec!["db".to_owned()]);
    assert_eq!(runtime.container_count(), 0);
}

/// A fork container reports the key of its fork.
#[tokio::test]
async fn a_fork_container_reports_its_instance_key() {
    let fork = fork_of("demo", "k");
    let runtime = ScriptedRuntime::new().with_container_of(&fork, "api");

    let listed = runtime.list_managed(&fork).await.expect("listing succeeds");

    assert_eq!(listed[0].instance.as_deref(), Some("k"));
}

/// `sweep_project` is published since 0.6.0: it keeps working, for the
/// primary instance only.
#[tokio::test(start_paused = true)]
#[allow(deprecated)]
async fn deprecated_sweep_project_still_sweeps_the_primary() {
    let fork = fork_of("demo", "k");
    let runtime = ScriptedRuntime::new()
        .with_container_of(&demo(), "api")
        .with_container_of(&fork, "api");
    let policy = SweepPolicy::with_grace(Duration::from_secs(1));

    let report = lightshuttle_runtime::sweep_project(&runtime, "demo", policy).await;

    assert!(report.is_clean(), "report should be clean: {report:?}");
    assert_eq!(report.removed_resources, vec!["api".to_owned()]);
    assert_eq!(runtime.container_count(), 1, "the fork container remains");
    assert_eq!(runtime.torn_down_networks(), vec!["demo".to_owned()]);
}
