//! Teardown of every container an instance owns, independent of a running
//! supervisor.
//!
//! `lightshuttle down` does not talk to the `up` process: it discovers the
//! project's containers by label. A supervisor that is still booting the
//! stack can create a container after a single listing, which then keeps an
//! endpoint on the project network and makes the network teardown fail.
//! [`sweep_instance`] therefore repeats list, stop and remove until a listing
//! comes back empty, within a bounded number of passes, and only then tears
//! the network down.

use std::future::Future;
use std::num::NonZeroU32;
use std::time::Duration;

use tracing::{debug, info, warn};

use crate::docker::ManagedContainer;
use crate::error::{Result, RuntimeError};
use crate::runtime::ResourceRuntime;
use lightshuttle_spec::InstanceScope;

/// Default upper bound on the number of sweep passes.
const DEFAULT_MAX_PASSES: NonZeroU32 = NonZeroU32::MIN.saturating_add(4);

/// Default pause after a pass that removed at least one container, leaving a
/// still-booting supervisor time to reveal its next container.
const DEFAULT_SETTLE_DELAY: Duration = Duration::from_millis(500);

/// Lists every container an instance owns, running or stopped.
///
/// Kept apart from [`ResourceRuntime`], which only exposes what the
/// lifecycle manager needs: listing by instance is a teardown concern.
pub trait InstanceInventory: Send + Sync {
    /// Every container whose `lightshuttle.project` label is the effective
    /// name of `scope`. The primary instance never lists a fork, and a fork
    /// never lists the primary.
    fn list_managed(
        &self,
        scope: &InstanceScope,
    ) -> impl Future<Output = Result<Vec<ManagedContainer>>> + Send;
}

/// Bounds and pacing of a [`sweep_instance`] run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SweepPolicy {
    /// `SIGTERM`-to-`SIGKILL` grace window given to each container.
    pub grace: Duration,
    /// Maximum number of list, stop and remove passes before giving up.
    pub max_passes: NonZeroU32,
    /// Pause after a pass that removed at least one container.
    pub settle_delay: Duration,
}

impl SweepPolicy {
    /// Policy with the given grace window and the default bounds.
    #[must_use]
    pub fn with_grace(grace: Duration) -> Self {
        Self {
            grace,
            max_passes: DEFAULT_MAX_PASSES,
            settle_delay: DEFAULT_SETTLE_DELAY,
        }
    }
}

/// Outcome of a [`sweep_instance`] run.
#[derive(Debug, Default)]
#[non_exhaustive]
pub struct SweepReport {
    /// Resources whose container was stopped, in the order they were stopped.
    pub stopped_resources: Vec<String>,
    /// Resources whose container was removed, in the order they were removed.
    pub removed_resources: Vec<String>,
    /// Every failure met during the sweep, in the order it happened.
    pub failures: Vec<SweepFailure>,
    /// Number of passes performed.
    pub passes: u32,
}

impl SweepReport {
    /// `true` when the sweep met no failure: no container and no project
    /// network are left behind.
    #[must_use]
    pub fn is_clean(&self) -> bool {
        self.failures.is_empty()
    }
}

/// What one pass of a [`sweep_instance_observed`] run did, handed to the
/// observer the moment the pass completes.
///
/// Every slice borrows from the report being built: it holds only what this
/// pass added, not what earlier passes did. A pass that found nothing to do
/// (an empty listing, or a retried listing failure) carries three empty
/// slices.
#[derive(Debug, Clone, Copy)]
#[non_exhaustive]
pub struct SweepPassOutcome<'a> {
    /// One-based number of the pass.
    pub pass: u32,
    /// Resources whose container this pass stopped.
    pub stopped_resources: &'a [String],
    /// Resources whose container this pass removed.
    pub removed_resources: &'a [String],
    /// Failures this pass met and kept in the final report.
    pub failures: &'a [SweepFailure],
}

impl<'a> SweepPassOutcome<'a> {
    /// Outcome of pass number `pass`.
    #[must_use]
    pub fn new(
        pass: u32,
        stopped_resources: &'a [String],
        removed_resources: &'a [String],
        failures: &'a [SweepFailure],
    ) -> Self {
        Self {
            pass,
            stopped_resources,
            removed_resources,
            failures,
        }
    }
}

/// One failure met during a [`sweep_instance`] run.
#[derive(Debug)]
#[non_exhaustive]
pub enum SweepFailure {
    /// A container did not stop; its removal is still attempted.
    Stop {
        /// Resource the container belongs to.
        resource: String,
        /// Underlying runtime error.
        source: RuntimeError,
    },
    /// A container could not be removed.
    Remove {
        /// Resource the container belongs to.
        resource: String,
        /// Underlying runtime error.
        source: RuntimeError,
    },
    /// The project's containers could not be listed.
    List {
        /// Underlying runtime error.
        source: RuntimeError,
    },
    /// The project network could not be removed after the last pass.
    NetworkTeardown {
        /// Underlying runtime error.
        source: RuntimeError,
    },
    /// Containers were still present when the pass budget ran out.
    ContainersRemaining {
        /// Resources whose container was still listed.
        resources: Vec<String>,
    },
}

/// Stop and remove every container of the instance `scope` describes until a
/// listing comes back empty, then tear down its network.
///
/// A pass lists the project's containers, stops each one and removes it,
/// attempting the removal even when the stop failed. After a pass that
/// removed at least one container the sweep pauses for
/// [`SweepPolicy::settle_delay`] and lists again, so a container created by a
/// supervisor that is still starting resources is caught. An empty listing
/// triggers the network teardown without any pause. The sweep never runs more
/// than [`SweepPolicy::max_passes`] passes; whatever remains is reported rather
/// than retried forever. Named volumes are preserved.
///
/// Failures never abort the sweep: they are collected in the returned
/// [`SweepReport`].
pub async fn sweep_instance<R>(
    runtime: &R,
    scope: &InstanceScope,
    policy: SweepPolicy,
) -> SweepReport
where
    R: ResourceRuntime + InstanceInventory,
{
    sweep_instance_observed(runtime, scope, policy, |_| {}).await
}

/// [`sweep_instance`] for the primary instance of `project`.
///
/// Kept for callers of the 0.6 API. It sweeps the primary instance only.
#[deprecated(since = "0.7.0", note = "use sweep_instance")]
pub async fn sweep_project<R>(runtime: &R, project: &str, policy: SweepPolicy) -> SweepReport
where
    R: ResourceRuntime + InstanceInventory,
{
    sweep_instance(runtime, &InstanceScope::primary(project), policy).await
}

/// [`sweep_project`] that reports each pass, for the primary instance.
///
/// Kept for callers of the 0.6 API.
#[deprecated(since = "0.7.0", note = "use sweep_instance_observed")]
pub async fn sweep_project_observed<R, F>(
    runtime: &R,
    project: &str,
    policy: SweepPolicy,
    on_pass: F,
) -> SweepReport
where
    R: ResourceRuntime + InstanceInventory,
    F: FnMut(&SweepPassOutcome<'_>),
{
    sweep_instance_observed(runtime, &InstanceScope::primary(project), policy, on_pass).await
}

/// [`sweep_instance`] that reports each pass as it completes.
///
/// `on_pass` is called exactly once per pass, in order, right after the pass
/// ends and before the settle pause that follows it, so a caller can show
/// progress while the sweep is still running. The runtime never prints: what
/// to do with the outcome is the caller's concern. The returned report is the
/// same as [`sweep_instance`] would return.
///
/// The observer is a plain `FnMut` callback rather than a trait: there is a
/// single event, no state to share beyond what a closure captures, and it
/// matches how the rest of the crate takes one-off hooks.
pub async fn sweep_instance_observed<R, F>(
    runtime: &R,
    scope: &InstanceScope,
    policy: SweepPolicy,
    mut on_pass: F,
) -> SweepReport
where
    R: ResourceRuntime + InstanceInventory,
    F: FnMut(&SweepPassOutcome<'_>),
{
    // The listing, the removals and the network teardown all use this one
    // scope: a sweep of the primary never reaches a fork, because ownership is
    // decided by the effective name and nothing else.
    let project = scope.effective_name();
    let project = project.as_str();
    let max_passes = policy.max_passes.get();
    let mut report = SweepReport::default();
    let mut passes = 0_u32;

    loop {
        passes += 1;
        let mark = PassMark::of(&report);
        debug!(project, pass = passes, "listing project containers");
        let listing = match runtime.list_managed(scope).await {
            Ok(listing) => listing,
            Err(source) => {
                if passes < max_passes {
                    notify_pass(&mut on_pass, passes, &report, mark);
                    tokio::time::sleep(policy.settle_delay).await;
                    continue;
                }
                warn!(project, "giving up listing containers after last pass");
                report.failures.push(SweepFailure::List { source });
                notify_pass(&mut on_pass, passes, &report, mark);
                break;
            }
        };

        if listing.is_empty() {
            match runtime.teardown_instance_network(scope).await {
                Ok(()) => {
                    info!(project, passes, "project network reclaimed");
                    notify_pass(&mut on_pass, passes, &report, mark);
                    break;
                }
                Err(source) => {
                    if passes < max_passes {
                        notify_pass(&mut on_pass, passes, &report, mark);
                        tokio::time::sleep(policy.settle_delay).await;
                        continue;
                    }
                    warn!(project, "network teardown still failing at last pass");
                    report
                        .failures
                        .push(SweepFailure::NetworkTeardown { source });
                    notify_pass(&mut on_pass, passes, &report, mark);
                    break;
                }
            }
        }

        stop_and_remove_pass(runtime, scope, &listing, policy.grace, &mut report).await;

        if passes == max_passes {
            report_remaining_state(runtime, scope, &mut report).await;
            notify_pass(&mut on_pass, passes, &report, mark);
            break;
        }

        notify_pass(&mut on_pass, passes, &report, mark);
        tokio::time::sleep(policy.settle_delay).await;
    }

    report.passes = passes;
    report
}

/// Lengths of the report's growing lists when a pass starts, so what the pass
/// added can be borrowed back as slices when it ends.
#[derive(Clone, Copy)]
struct PassMark {
    stopped: usize,
    removed: usize,
    failures: usize,
}

impl PassMark {
    fn of(report: &SweepReport) -> Self {
        Self {
            stopped: report.stopped_resources.len(),
            removed: report.removed_resources.len(),
            failures: report.failures.len(),
        }
    }
}

/// Hands the observer what pass number `pass` added to `report` since `mark`.
fn notify_pass<F>(on_pass: &mut F, pass: u32, report: &SweepReport, mark: PassMark)
where
    F: FnMut(&SweepPassOutcome<'_>),
{
    on_pass(&SweepPassOutcome::new(
        pass,
        &report.stopped_resources[mark.stopped..],
        &report.removed_resources[mark.removed..],
        &report.failures[mark.failures..],
    ));
}

/// Stops and force-removes every container of one listing, recording a
/// [`SweepFailure`] per failing step without aborting the rest of the pass.
async fn stop_and_remove_pass<R>(
    runtime: &R,
    scope: &InstanceScope,
    listing: &[ManagedContainer],
    grace: Duration,
    report: &mut SweepReport,
) where
    R: ResourceRuntime,
{
    for container in listing {
        match runtime.stop(&container.id, grace).await {
            Ok(()) => report.stopped_resources.push(container.resource.clone()),
            Err(source) => report.failures.push(SweepFailure::Stop {
                resource: container.resource.clone(),
                source,
            }),
        }

        match runtime.remove(container.id.as_str(), scope).await {
            Ok(()) => report.removed_resources.push(container.resource.clone()),
            Err(source) => report.failures.push(SweepFailure::Remove {
                resource: container.resource.clone(),
                source,
            }),
        }
    }
}

/// Reports what is still left once the pass budget is exhausted: one extra
/// listing (not counted as a pass) tells whether containers remain or the
/// network can still be reclaimed.
async fn report_remaining_state<R>(runtime: &R, scope: &InstanceScope, report: &mut SweepReport)
where
    R: ResourceRuntime + InstanceInventory,
{
    match runtime.list_managed(scope).await {
        Ok(remaining) if remaining.is_empty() => {
            if let Err(source) = runtime.teardown_instance_network(scope).await {
                report
                    .failures
                    .push(SweepFailure::NetworkTeardown { source });
            }
        }
        Ok(remaining) => {
            let resources = remaining.into_iter().map(|c| c.resource).collect();
            report
                .failures
                .push(SweepFailure::ContainersRemaining { resources });
        }
        Err(source) => report.failures.push(SweepFailure::List { source }),
    }
}
