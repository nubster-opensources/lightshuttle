//! Supervision of the native processes of a project.

use std::collections::HashMap;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::StreamExt;
use lightshuttle_spec::{InstanceScope, ProcessSpec};

use crate::error::{Result, RuntimeError};
use crate::process::launcher::{self, ProcessExit, RunningProcess};
use crate::process::port_reservation::{
    Attempt, fork_launch_spec, is_listening, is_loopback_port_free, needs_reservation,
    reserve_loopback_port, start_on_pinned_port, start_with_reservation,
};
use crate::process::registry::{ProcessRecord, ProcessRegistry};
use crate::runtime::{ContainerStatus, LogChunkStream, PublishedPort, ResourceId};
use crate::sync::lock_ignoring_poison;

/// The native processes this supervisor started, and the registry that
/// outlives it.
///
/// Deliberately not an implementation of [`crate::ResourceRuntime`]. Half of
/// that trait is about a project network, which a process runtime has no
/// business creating, and the other half would then need a stub. Composition
/// belongs one level up, in [`crate::HostRuntime`], which routes by the
/// nature of the spec.
pub struct ProcessRuntime {
    state_root: PathBuf,
    /// Processes started by this supervisor, by the identity they were started
    /// under.
    ///
    /// The registry on disk outlives this map and is what a later `down` from
    /// another terminal reads. This map is what lets `logs` and `inspect`
    /// answer for a process *this* supervisor owns, which the registry cannot:
    /// it holds numbers, not the buffer a process printed into.
    supervised: Mutex<HashMap<String, Supervised>>,
    /// How long a fork process is waited for to listen on its reserved port.
    listen_budget: Duration,
}

/// One process this supervisor started, with the manifest coordinates needed
/// to find its registry entry again.
///
/// The project and resource are kept rather than split back out of the
/// identity. `<project>_<resource>` is not a decodable form: a resource name
/// may itself contain an underscore, so `my_app_web` is both `my_app` plus
/// `web` and `my` plus `app_web`, and picking either would be wrong half the
/// time.
struct Supervised {
    scope: InstanceScope,
    resource: String,
    process: Arc<RunningProcess>,
    /// Port the process was told to listen on, when it declared one: the
    /// declared port, or the one reserved for it in a fork.
    port: Option<u16>,
    /// Port the manifest declared, which is what a consumer's binding is
    /// keyed by.
    declared_port: Option<u16>,
    /// Port reserved for the process, in an instance that remaps host ports.
    /// `None` for the primary instance, which is never probed.
    reserved_port: Option<u16>,
    /// Address the process was told to bind to.
    bind_address: IpAddr,
    /// When the process was started: the listening deadline counts from here.
    spawned_at: tokio::time::Instant,
}

/// A process the registry of a project holds, and whether its number still
/// names the process that was recorded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedProcess {
    /// Resource name as declared in the manifest.
    pub resource: String,
    /// Process number that was recorded.
    pub pid: u32,
    /// Whether the number still names the very process recorded under it.
    ///
    /// `false` means the process ended, or the number was recycled onto
    /// something else. Nothing distinguishes the two from outside, and nothing
    /// needs to: in both cases this record no longer designates anything of
    /// ours, so it is reported as gone and never acted on.
    pub is_live: bool,
}

/// Whether `record` still names the very process it was written for.
///
/// Both sides of the comparison come from the kernel's counter: the recorded
/// value was read back from the process just after it was spawned, and this
/// one is read now. Comparing a stored wall-clock instant against a kernel
/// counter would disagree at one-second resolution about half the time, and a
/// check that is wrong half the time guards nothing.
///
/// This is the single place the question is answered, so `down` and `ps`
/// cannot come to different conclusions about the same record.
fn still_the_recorded_process(record: &ProcessRecord) -> bool {
    launcher::is_same_process(record.pid, record.started_at_epoch_seconds)
}

/// Grace given to a group that a new start of the same name replaces.
///
/// The same allowance a restart gives the process it stops, since replacing a
/// group is a restart seen from the runtime.
const REPLACED_GROUP_GRACE: Duration = Duration::from_secs(10);

/// Grace given to a process whose start failed after it was spawned.
///
/// None: it was never reported as started, so nothing relies on it shutting
/// down cleanly, and the caller is waiting on the failure.
const ABANDONED_START_GRACE: Duration = Duration::ZERO;

/// How often [`ProcessRuntime::wait_exit`] looks at the process.
const EXIT_POLL_INTERVAL: Duration = Duration::from_millis(50);

/// How long a reserved port must keep answering before the process behind it
/// is taken to be the one listening.
///
/// Another program that took the port first answers too, until the process
/// that lost the race ends, which it does at once.
const PORT_RACE_WINDOW: Duration = Duration::from_millis(250);

/// Default time a fork process is given to listen on its reserved port.
///
/// The floor of the health budget of a container, so a fork is no stricter
/// with a slow starter than a container is.
const DEFAULT_LISTEN_BUDGET: Duration = Duration::from_secs(60);

/// How often the settle window and the listening probe look again.
const PROBE_INTERVAL: Duration = Duration::from_millis(25);

/// Spawns `launch` on the reserved `port` and waits for it to listen.
///
/// The attempt is a lost race when another program holds the port before the
/// process is started, or when the process ends before it listens and the
/// port is held by another program: it is reaped and the attempt reports it.
/// A process that ends with the port free failed for another reason, which
/// the health wait reports with the exit it observed. The wait stops once the
/// port has kept answering for [`PORT_RACE_WINDOW`], or after `budget`.
async fn start_on_reserved_port(
    launch: &ProcessSpec,
    bind_address: IpAddr,
    port: u16,
    budget: Duration,
) -> Result<Attempt<RunningProcess>> {
    if !is_loopback_port_free(port) {
        return Ok(Attempt::LostRace);
    }
    let running = launcher::spawn(launch, bind_address)?;
    // The wait below can last a minute, and nothing holds the process yet: a
    // start abandoned meanwhile would leave it running with no way to stop it.
    let guard = running.abandon_unless_disarmed();
    let started = tokio::time::Instant::now();
    let mut answering_since: Option<tokio::time::Instant> = None;
    loop {
        if running.exit().is_some() {
            guard.disarm();
            if is_loopback_port_free(port) {
                return Ok(Attempt::Started(running));
            }
            let _ = running.stop(ABANDONED_START_GRACE).await;
            return Ok(Attempt::LostRace);
        }
        if is_listening(bind_address, port).await {
            let since = *answering_since.get_or_insert_with(tokio::time::Instant::now);
            if since.elapsed() >= PORT_RACE_WINDOW {
                guard.disarm();
                return Ok(Attempt::Started(running));
            }
        } else {
            answering_since = None;
        }
        if started.elapsed() >= budget {
            guard.disarm();
            return Ok(Attempt::Started(running));
        }
        tokio::time::sleep(PROBE_INTERVAL).await;
    }
}

/// Stops the group behind `process`, allowing `grace`.
///
/// With sole ownership the child is stopped and reaped, which is the only
/// operation that takes it out of the process table. Another holder of the
/// handle is a call in flight, so the child is not ours to consume: the group
/// is reached without it.
async fn stop_process(process: Arc<RunningProcess>, grace: Duration) -> Result<()> {
    match Arc::try_unwrap(process) {
        Ok(owned) => owned.stop(grace).await,
        Err(shared) => stop_shared(&shared, grace).await,
    }
}

/// Stops the group behind a handle that stays in the table, so that the call
/// may be abandoned and made again.
#[cfg(unix)]
async fn stop_in_place(process: &RunningProcess, grace: Duration) -> Result<()> {
    process.stop_in_place(grace).await
}

/// Stops the job behind a handle that stays in the table.
#[cfg(windows)]
#[allow(
    clippy::unused_async,
    reason = "mirrors the async shape of the Unix path"
)]
async fn stop_in_place(process: &RunningProcess, grace: Duration) -> Result<()> {
    let _ = grace;
    process.kill_job()
}

/// Stops a group whose handle is shared, by number.
#[cfg(unix)]
async fn stop_shared(process: &RunningProcess, grace: Duration) -> Result<()> {
    launcher::stop_group(process.pid(), grace).await
}

/// Stops a job whose handle is shared, through the job itself.
///
/// Not by number: a tree kill walks down from the leader, and a leader that
/// already ended leaves it nothing to walk, while the job still holds its
/// members.
#[cfg(windows)]
#[allow(
    clippy::unused_async,
    reason = "mirrors the async shape of the Unix path"
)]
async fn stop_shared(process: &RunningProcess, grace: Duration) -> Result<()> {
    let _ = grace;
    process.kill_job()
}

impl ProcessRuntime {
    /// Builds a runtime keeping its registry under `state_root`.
    #[must_use]
    pub fn new(state_root: &Path) -> Self {
        Self {
            state_root: state_root.to_path_buf(),
            supervised: Mutex::new(HashMap::new()),
            listen_budget: DEFAULT_LISTEN_BUDGET,
        }
    }

    /// Sets how long a fork process is waited for to listen on its reserved
    /// port, both while it starts and in [`Self::wait_listening`].
    #[must_use]
    pub fn with_listen_budget(mut self, budget: Duration) -> Self {
        self.listen_budget = budget;
        self
    }

    /// Directory under which this runtime keeps its per-project registries.
    #[must_use]
    pub fn state_root(&self) -> &Path {
        &self.state_root
    }

    /// Starts `spec`, binding it to `bind_address`, and records it in the
    /// project registry.
    ///
    /// A group already supervised under the same name is stopped first, and
    /// so is one that a concurrent start of that name slipped into the table
    /// meanwhile. No group may outlive its entry in the table: a group dropped
    /// from it keeps running, since nothing stops a process group when its
    /// handle goes away, and its registry record is overwritten by the new
    /// one, so neither `stop` nor `down` could ever reach it again. A restart
    /// admitted while the initial start of the same resource is still waiting
    /// on its dependencies is how a second start of a supervised name happens.
    ///
    /// # Errors
    ///
    /// Returns an error when the previous group cannot be stopped, the process
    /// cannot be started or the registry cannot be written.
    pub async fn start(&self, spec: &ProcessSpec, bind_address: IpAddr) -> Result<ResourceId> {
        self.start_reserving(spec, bind_address, reserve_loopback_port)
            .await
    }

    /// The body of [`Self::start`], over the way a port is reserved.
    ///
    /// Taken as a parameter so that a test can make a reserved port be lost
    /// on demand, which no real reservation does reliably.
    ///
    /// # Errors
    ///
    /// The errors of [`Self::start`].
    #[doc(hidden)]
    pub async fn start_reserving<Reserve>(
        &self,
        spec: &ProcessSpec,
        bind_address: IpAddr,
        reserve: Reserve,
    ) -> Result<ResourceId>
    where
        Reserve: FnMut() -> std::io::Result<u16>,
    {
        // Stopped before spawning, not after, so the new process does not
        // race the old one for the port it binds.
        self.stop(&ResourceId::new(spec.name.clone()), REPLACED_GROUP_GRACE)
            .await?;

        let spawned_at = tokio::time::Instant::now();
        let (running, effective_port) = if needs_reservation(spec) {
            let resource = spec.resource.clone();
            let attempt = |port| {
                let launch = fork_launch_spec(spec, port);
                let budget = self.listen_budget;
                async move { start_on_reserved_port(&launch, bind_address, port, budget).await }
            };
            // A restart asks for the port its dependants hold, and for no
            // other: they were never told of another one.
            let (port, running) = match spec.pinned_port {
                Some(pinned) => start_on_pinned_port(&resource, pinned, attempt).await?,
                None => {
                    start_with_reservation(&resource, &spec.avoided_ports, reserve, attempt).await?
                }
            };
            (running, Some(port))
        } else {
            (launcher::spawn(spec, bind_address)?, spec.port)
        };

        // Recorded only when the system reported a start instant. Without one
        // there is nothing a later `down` could safely match against, and a
        // record it cannot verify is a record it must not act on, so writing it
        // would only create something to be ignored.
        if let Some(started_at_epoch_seconds) = running.started_at_epoch_seconds() {
            let recorded = self.registry(spec.scope()).record(ProcessRecord {
                resource: spec.resource.clone(),
                pid: running.pid(),
                started_at_epoch_seconds,
            });
            if let Err(failure) = recorded {
                // The start is reported as failed, so the process must not
                // outlive it: dropped here, it would keep running outside both
                // the table and the registry. The recording failure is the one
                // returned, since it is why the start failed.
                let _ = running.stop(ABANDONED_START_GRACE).await;
                return Err(failure);
            }
        }

        let displaced = lock_ignoring_poison(&self.supervised).insert(
            spec.name.clone(),
            Supervised {
                scope: spec.scope().clone(),
                resource: spec.resource.clone(),
                process: Arc::new(running),
                port: effective_port,
                declared_port: spec.port,
                reserved_port: needs_reservation(spec).then_some(effective_port).flatten(),
                bind_address,
                spawned_at,
            },
        );

        // A concurrent start of the same name inserted its group between the
        // stop above and this insert. It is stopped, never dropped. Its record
        // is left alone: the registry entry for this resource now describes
        // the process just started.
        if let Some(displaced) = displaced {
            stop_process(displaced.process, REPLACED_GROUP_GRACE).await?;
        }

        // The identity is the resource name, never the process number: it
        // survives a restart, exactly as a container name does.
        Ok(ResourceId::new(spec.name.clone()))
    }

    /// Stops the process group of `id`, allowing `grace`, and drops its
    /// record.
    ///
    /// # Errors
    ///
    /// Returns an error when the group cannot be stopped.
    pub async fn stop(&self, id: &ResourceId, grace: Duration) -> Result<()> {
        // The entry stays until the stop is over. A stop abandoned mid-grace,
        // as a second shutdown request does, must leave the process findable
        // by the next one: removing it first made an abandoned stop the loss
        // of the only handle, with the group still running.
        let held = lock_ignoring_poison(&self.supervised)
            .get(id.as_str())
            .map(|supervised| {
                (
                    Arc::clone(&supervised.process),
                    supervised.scope.clone(),
                    supervised.resource.clone(),
                )
            });

        let Some((process, scope, resource)) = held else {
            // Not ours to stop through this path. A group left behind by a
            // supervisor that has since died is reclaimed through
            // `reclaim_instance`, from the registry, which is the only place
            // that knows it exists.
            return Ok(());
        };

        let outcome = stop_in_place(&process, grace).await;

        // Whoever finishes first removes the entry; a concurrent stop that
        // finds it gone has nothing left to settle. Only the process this stop
        // ended is removed: a restart under the same name while the stop ran
        // left a new entry that is not ours to drop.
        let removed = {
            let mut supervised = lock_ignoring_poison(&self.supervised);
            let is_same_process = supervised
                .get(id.as_str())
                .is_some_and(|entry| Arc::ptr_eq(&entry.process, &process));
            is_same_process && supervised.remove(id.as_str()).is_some()
        };
        drop(process);
        if removed {
            // The record is dropped whether or not the group went quietly:
            // leaving it would make the next `down` try again on a number that
            // either no longer exists or was never ours.
            self.registry(&scope).forget(&resource)?;
        }
        outcome
    }

    /// Current status of the process behind `id`.
    ///
    /// # Errors
    ///
    /// Returns an error when the process is unknown to this runtime.
    #[allow(
        clippy::unused_async,
        reason = "mirrors the async shape of `ResourceRuntime`; see `start`"
    )]
    pub async fn inspect(&self, id: &ResourceId) -> Result<ContainerStatus> {
        let process = self.process_of(id)?;
        Ok(match process.exit() {
            // Every exit is a failure for a long-running service, including
            // status zero, so the status carries the code rather than judging
            // it here. A signal has no exit code to report.
            Some(ProcessExit::Code(code)) => ContainerStatus::Stopped {
                exit_code: Some(code),
            },
            Some(ProcessExit::Signal(_)) => ContainerStatus::Stopped { exit_code: None },
            // Running, never Healthy: a process has no health probe in this
            // lot, and reporting health nobody measured would be a claim, not
            // an observation.
            None => ContainerStatus::Running,
        })
    }

    /// Wait until the process behind `id` ends on its own, then report how.
    ///
    /// Resolves with the exit code, or `None` when a signal ended it. The
    /// process handle is held only for the length of one poll, never across
    /// the sleep: a [`ProcessRuntime::stop`] arriving meanwhile then owns the
    /// handle alone and reaps the child, and this wait fails with
    /// [`RuntimeError::ProcessNotSupervised`] on its next poll, since a
    /// stopped process is no longer supervised.
    ///
    /// # Errors
    ///
    /// Returns an error when the process is unknown to this runtime, or stops
    /// being supervised while this wait is in flight.
    pub async fn wait_exit(&self, id: &ResourceId) -> Result<Option<i32>> {
        loop {
            let exit = self.process_of(id)?.exit();
            match exit {
                Some(ProcessExit::Code(code)) => return Ok(Some(code)),
                Some(ProcessExit::Signal(_)) => return Ok(None),
                None => tokio::time::sleep(EXIT_POLL_INTERVAL).await,
            }
        }
    }

    /// Logs of the process behind `id`, replayed and then followed.
    ///
    /// # Errors
    ///
    /// Returns an error when the process is unknown to this runtime.
    #[allow(
        clippy::unused_async,
        reason = "mirrors the async shape of `ResourceRuntime`; see `start`"
    )]
    pub async fn logs(&self, id: &ResourceId, follow: bool) -> Result<LogChunkStream> {
        let process = self.process_of(id)?;

        // Both halves taken under one lock. Replaying and then subscribing as
        // two calls leaves a window in which a chunk is retained after the
        // snapshot and broadcast before the subscription exists, so it reaches
        // neither and disappears.
        let (history, follower) = process.logs().replay_and_subscribe();

        let replay = futures::stream::iter(history.into_iter().map(Ok));
        if !follow {
            return Ok(Box::pin(replay));
        }

        let live = futures::stream::unfold(follower, |mut follower| async move {
            loop {
                match follower.recv().await {
                    Ok(chunk) => return Some((Ok(chunk), follower)),
                    // The follower fell behind the channel and lost chunks. A
                    // supervisor never applies back pressure to the program it
                    // supervises, so the gap is accepted and the stream
                    // continues rather than ending on it.
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => return None,
                }
            }
        });

        Ok(Box::pin(replay.chain(live)))
    }

    /// Reclaims every process recorded for the instance `scope` describes,
    /// including those started
    /// by a supervisor that has since died.
    ///
    /// This is what makes `down` work from a terminal other than the one that
    /// ran `up`. A record whose process number no longer matches the start
    /// instant it was recorded with is stale: it is skipped, and the skip is
    /// reported rather than passed over in silence.
    ///
    /// Every record is tried, and so is every process this supervisor holds
    /// without a record, even after a failure. A record is dropped from the
    /// registry once its process is stopped or skipped; one whose stop failed
    /// is kept, so a later `down` tries it again.
    ///
    /// # Errors
    ///
    /// Returns the first failure, after everything else has been tried: the
    /// registry cannot be read, or a live group cannot be stopped.
    pub async fn reclaim_instance(
        &self,
        scope: &InstanceScope,
        grace: Duration,
    ) -> Result<Vec<String>> {
        self.reclaim_with(scope, grace, launcher::stop_group).await
    }

    /// The body of [`Self::reclaim_instance`], over the way a group this
    /// supervisor holds no handle for is stopped by its number.
    ///
    /// Taken as a parameter so a test can make that one step fail on demand:
    /// no real group fails to stop in a way a test can provoke without
    /// endangering a bystander.
    async fn reclaim_with<Stop, Stopping>(
        &self,
        scope: &InstanceScope,
        grace: Duration,
        stop_foreign: Stop,
    ) -> Result<Vec<String>>
    where
        Stop: Fn(u32, Duration) -> Stopping,
        Stopping: std::future::Future<Output = Result<()>>,
    {
        let registry = self.registry(scope);
        let mut skipped = Vec::new();
        // Every record is tried and every group is stopped, whatever happened
        // to the ones before: returning on the first failure would leave the
        // later groups running with their records still pointing at them.
        let mut first_failure = None;

        for record in registry.records()? {
            // Owned first. A record this supervisor still holds a handle for
            // is not a stranger's group, and treating it as one loses the only
            // operation that takes a dead child out of the process table: the
            // wait. Signalled by number, the child becomes a zombie, which
            // every later check reads as alive, so the grace window is spent
            // in full and the forced kill then reports whatever the platform
            // makes of a group holding nothing but zombies.
            let outcome = if let Some(supervised) = self.take_supervised(scope, &record.resource) {
                stop_process(supervised.process, grace).await
            } else if still_the_recorded_process(&record) {
                // Nothing of ours holds this one: the inter-terminal case the
                // registry exists for, where the number is all there is.
                stop_foreign(record.pid, grace).await
            } else {
                // Gone, recycled, or an instant the system would not report:
                // all three mean this record no longer designates the process
                // it was written for. Skipped, and said, never passed over in
                // silence.
                skipped.push(record.resource.clone());
                Ok(())
            };

            // A record is dropped once its process is stopped or known to be
            // gone. One whose stop failed stays, so the next `down` tries it
            // again instead of finding a registry that claims nothing is left.
            match outcome {
                Ok(()) => {
                    if let Err(failure) = registry.forget(&record.resource) {
                        first_failure.get_or_insert(failure);
                    }
                }
                Err(failure) => {
                    first_failure.get_or_insert(failure);
                }
            }
        }

        // A process this supervisor started without a record, because the
        // system would not report its start instant, is in the table and
        // nowhere else. Dropping its entry would leave the group running with
        // nothing left to reach it, so it is stopped like the others.
        let unrecorded: Vec<Supervised> = {
            let mut supervised = lock_ignoring_poison(&self.supervised);
            let keys: Vec<String> = supervised
                .iter()
                .filter(|(_, entry)| entry.scope.effective_name() == scope.effective_name())
                .map(|(key, _)| key.clone())
                .collect();
            keys.iter()
                .filter_map(|key| supervised.remove(key))
                .collect()
        };
        // Every entry is out of the table already, so each one is stopped
        // even after a failure: returning early would drop the rest unstopped.
        for supervised in unrecorded {
            if let Err(failure) = stop_process(supervised.process, grace).await {
                first_failure.get_or_insert(failure);
            }
        }
        if let Some(failure) = first_failure {
            return Err(failure);
        }

        Ok(skipped)
    }

    /// Every process recorded for `project`, with whether its number still
    /// names the process it was recorded for.
    ///
    /// Answers for processes this supervisor did not start, which is what a
    /// `ps` run from a second terminal needs: the registry outlives the `up`
    /// that wrote it, while the in-memory map does not.
    ///
    /// # Errors
    ///
    /// Returns an error when the registry cannot be read.
    pub fn recorded_processes(&self, scope: &InstanceScope) -> Result<Vec<RecordedProcess>> {
        Ok(self
            .registry(scope)
            .records()?
            .into_iter()
            .map(|record| RecordedProcess {
                is_live: still_the_recorded_process(&record),
                resource: record.resource,
                pid: record.pid,
            })
            .collect())
    }

    /// Whether `id` names a process this supervisor started.
    ///
    /// This is how the composite runtime tells the two worlds apart. It asks
    /// the process supervisor first and treats everything else as a container,
    /// rather than trying to recognise an identifier by its shape: a process
    /// identity is `<project>_<resource>`, and nothing stops a daemon from
    /// handing back a container name that looks the same.
    #[must_use]
    pub fn supervises(&self, id: &ResourceId) -> bool {
        lock_ignoring_poison(&self.supervised).contains_key(id.as_str())
    }

    /// Removes and returns the process this supervisor started for `resource`
    /// of `project`, when it still holds it.
    ///
    /// Found by the pair rather than by the map key. The key is the identity a
    /// process was started under, and `<project>_<resource>` is not a decodable
    /// form, so rebuilding a key from a registry record would be a guess that
    /// is wrong whenever a resource name contains an underscore.
    fn take_supervised(&self, scope: &InstanceScope, resource: &str) -> Option<Supervised> {
        let mut supervised = lock_ignoring_poison(&self.supervised);
        let key = supervised
            .iter()
            .find(|(_, entry)| {
                entry.scope.effective_name() == scope.effective_name() && entry.resource == resource
            })
            .map(|(key, _)| key.clone())?;
        supervised.remove(&key)
    }

    /// The resource name, as the manifest declares it, behind `id`, when this
    /// supervisor started it.
    ///
    /// The identity is `<project>_<resource>` and cannot be split back, so the
    /// name is read from what was kept at start.
    pub(crate) fn resource_name_of(&self, id: &ResourceId) -> Option<String> {
        lock_ignoring_poison(&self.supervised)
            .get(id.as_str())
            .map(|supervised| supervised.resource.clone())
    }

    /// Registry of the instance `scope` describes, rooted under this runtime's
    /// state root.
    ///
    /// Takes the scope rather than a name: the directory of a fork is not the
    /// directory a primary instance of the same effective name would get.
    fn registry(&self, scope: &InstanceScope) -> ProcessRegistry {
        ProcessRegistry::for_instance(&self.state_root, scope)
    }

    /// The port the process behind `id` was told to listen on, as a published
    /// port, or nothing when it declared none.
    ///
    /// # Errors
    ///
    /// Returns an error when the process is unknown to this runtime.
    pub fn published_ports(&self, id: &ResourceId) -> Result<Vec<PublishedPort>> {
        let supervised = lock_ignoring_poison(&self.supervised);
        let entry =
            supervised
                .get(id.as_str())
                .ok_or_else(|| RuntimeError::ProcessNotSupervised {
                    name: id.as_str().to_owned(),
                })?;
        // Keyed by the declared port, the one a manifest and a consumer know;
        // the host port is the one the process really listens on. They are the
        // same in the primary instance.
        Ok(entry
            .port
            .map(|port| PublishedPort {
                container_port: entry.declared_port.unwrap_or(port),
                host_port: port,
            })
            .into_iter()
            .collect())
    }

    /// Waits until the process behind `id` accepts connections on the port
    /// reserved for it, when it has one.
    ///
    /// Only a process of an instance that remaps host ports is probed: it was
    /// told its port through `PORT`, and a program that ignores it listens
    /// somewhere nobody looks. Failing here, with the port named, replaces a
    /// dependant that would wait on a port nothing listens on. The primary
    /// instance has no reserved port and returns at once, exactly as before.
    ///
    /// # Errors
    ///
    /// Returns [`RuntimeError::ProcessNotSupervised`] for an unknown process,
    /// [`RuntimeError::ProcessExited`] when it ends while waited for, and
    /// [`RuntimeError::ProcessNotListening`] when nothing listens on the
    /// reserved port within `timeout`.
    pub async fn wait_listening(&self, id: &ResourceId, timeout: Duration) -> Result<()> {
        let (process, resource, port, address, spawned_at) = {
            let supervised = lock_ignoring_poison(&self.supervised);
            let entry =
                supervised
                    .get(id.as_str())
                    .ok_or_else(|| RuntimeError::ProcessNotSupervised {
                        name: id.as_str().to_owned(),
                    })?;
            let Some(port) = entry.reserved_port else {
                return Ok(());
            };
            (
                Arc::clone(&entry.process),
                entry.resource.clone(),
                port,
                entry.bind_address,
                entry.spawned_at,
            )
        };

        // Counted from the start: the start already waited for the port, and
        // a process that never listened must not be waited for twice as long.
        let deadline = spawned_at + timeout;
        loop {
            if let Some(exit) = process.exit() {
                return Err(RuntimeError::ProcessExitedOnReservedPort {
                    resource,
                    exit_code: match exit {
                        ProcessExit::Code(code) => Some(code),
                        ProcessExit::Signal(_) => None,
                    },
                    port,
                });
            }
            if is_listening(address, port).await {
                return Ok(());
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(RuntimeError::ProcessNotListening { resource, port });
            }
            tokio::time::sleep(PROBE_INTERVAL).await;
        }
    }

    /// The port reserved for the process behind `id`, when it belongs to an
    /// instance that remaps host ports.
    pub(crate) fn reserved_port_of(&self, id: &ResourceId) -> Option<u16> {
        lock_ignoring_poison(&self.supervised)
            .get(id.as_str())
            .and_then(|entry| entry.reserved_port)
    }

    /// The live process behind `id`, when this supervisor started it.
    fn process_of(&self, id: &ResourceId) -> Result<Arc<RunningProcess>> {
        lock_ignoring_poison(&self.supervised)
            .get(id.as_str())
            .map(|supervised| Arc::clone(&supervised.process))
            .ok_or_else(|| RuntimeError::ProcessNotSupervised {
                name: id.as_str().to_owned(),
            })
    }
}

#[cfg(test)]
mod tests {
    use crate::InstanceScope;
    use std::net::Ipv4Addr;

    use super::*;

    const PROJECT: &str = "unrecorded";
    const DEADLINE: Duration = Duration::from_secs(15);
    const POLL_INTERVAL: Duration = Duration::from_millis(50);

    #[cfg(unix)]
    fn long_running_command() -> Vec<String> {
        vec!["sh".to_owned(), "-c".to_owned(), "sleep 30".to_owned()]
    }

    #[cfg(windows)]
    fn long_running_command() -> Vec<String> {
        vec![
            "cmd".to_owned(),
            "/C".to_owned(),
            "ping -n 31 127.0.0.1 >nul".to_owned(),
        ]
    }

    /// Two records for this very test process, under its real start instant,
    /// so both pass the staleness check. Nothing is ever signalled: the step
    /// that would stop them is replaced by a counter.
    fn record_twice_for_this_process(registry: &ProcessRegistry) {
        let started_at_epoch_seconds = launcher::started_at_epoch_seconds(std::process::id())
            .expect("this process reports its start instant");
        for resource in ["first", "second"] {
            registry
                .record(ProcessRecord {
                    resource: resource.to_owned(),
                    pid: std::process::id(),
                    started_at_epoch_seconds,
                })
                .expect("the record is written");
        }
    }

    /// Runs a reclaim whose first stop by number fails, and reports how many
    /// stops were attempted and what the reclaim returned.
    async fn reclaim_failing_on_the_first_stop(
        runtime: &ProcessRuntime,
    ) -> (usize, Result<Vec<String>>) {
        let attempts = std::sync::atomic::AtomicUsize::new(0);
        let outcome = runtime
            .reclaim_with(
                &InstanceScope::primary("reclaim-failure"),
                Duration::ZERO,
                |pid, _| {
                    let attempt = attempts.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    async move {
                        if attempt == 0 {
                            Err(RuntimeError::ProcessStop {
                                pid,
                                reason: "refused on purpose".to_owned(),
                            })
                        } else {
                            Ok(())
                        }
                    }
                },
            )
            .await;
        (attempts.load(std::sync::atomic::Ordering::SeqCst), outcome)
    }

    #[tokio::test]
    async fn reclaim_stops_every_recorded_process_after_a_failure() {
        let root = tempfile::tempdir().expect("temp state root is created");
        let runtime = ProcessRuntime::new(root.path());
        record_twice_for_this_process(
            &runtime.registry(&InstanceScope::primary("reclaim-failure")),
        );

        let (attempts, outcome) = reclaim_failing_on_the_first_stop(&runtime).await;

        assert_eq!(
            attempts, 2,
            "a failure to stop the first record must not leave the second unstopped"
        );
        let error = outcome.expect_err("the first failure is reported");
        assert!(
            error.to_string().contains("led by"),
            "the error returned is the first one, got: {error}"
        );
    }

    #[tokio::test]
    async fn reclaim_keeps_only_the_records_it_failed_to_stop() {
        let root = tempfile::tempdir().expect("temp state root is created");
        let runtime = ProcessRuntime::new(root.path());
        let registry = runtime.registry(&InstanceScope::primary("reclaim-failure"));
        record_twice_for_this_process(&registry);

        let _ = reclaim_failing_on_the_first_stop(&runtime).await;

        let kept: Vec<String> = registry
            .records()
            .expect("the registry reads back")
            .into_iter()
            .map(|record| record.resource)
            .collect();
        assert_eq!(
            kept,
            vec!["first".to_owned()],
            "only the record whose stop failed is kept for the next `down`"
        );
    }

    /// A leader that already exited and was not reaped leaves a group that
    /// holds nothing but a zombie. BSD-derived systems refuse to signal such
    /// a group with `EPERM` rather than report it empty with `ESRCH`, so the
    /// signal failing is not proof that anything is left: the group is
    /// already stopped, and stopping it, even without grace, must say so.
    #[cfg(unix)]
    #[tokio::test]
    async fn stopping_a_group_whose_leader_exited_unreaped_succeeds_without_grace() {
        let spec = ProcessSpec::new(
            format!("{PROJECT}_brief"),
            InstanceScope::primary(PROJECT),
            "brief".to_owned(),
            vec!["sh".to_owned(), "-c".to_owned(), "exit 0".to_owned()],
        );
        let running =
            launcher::spawn(&spec, IpAddr::V4(Ipv4Addr::LOCALHOST)).expect("the process starts");
        // Nothing reaps the leader until the stop does, so once it has exited
        // it stays a zombie, alone in its group.
        tokio::time::sleep(Duration::from_millis(500)).await;

        running
            .stop_in_place(Duration::ZERO)
            .await
            .expect("a group holding only its unreaped leader is already stopped");
    }

    /// Stopping a live group with no grace sends the termination request and
    /// the kill back to back, so the kill can land while the leader is
    /// exiting from the first. BSD-derived systems refuse to signal a process
    /// in that state, as they do a zombie, although it is about to be gone.
    /// The window is narrow, hence the repetitions: one stop alone passes
    /// most of the time.
    #[cfg(unix)]
    #[tokio::test]
    async fn stopping_a_live_group_without_grace_never_fails_on_a_leader_that_is_exiting() {
        for attempt in 0..20 {
            let spec = ProcessSpec::new(
                format!("{PROJECT}_exiting_{attempt}"),
                InstanceScope::primary(PROJECT),
                format!("exiting_{attempt}"),
                vec![
                    "sh".to_owned(),
                    "-c".to_owned(),
                    "exec sleep 300".to_owned(),
                ],
            );
            let running = launcher::spawn(&spec, IpAddr::V4(Ipv4Addr::LOCALHOST))
                .expect("the process starts");
            let pid = running.pid();

            let outcome = running.stop(Duration::ZERO).await;

            if outcome.is_err() {
                // Cleanup before the assertion, so a failure leaves nothing behind.
                let _ = launcher::stop_group(pid, Duration::ZERO).await;
            }
            assert!(
                outcome.is_ok(),
                "attempt {attempt}: a group that is ending must stop without error, got {outcome:?}"
            );
        }
    }

    /// A process started while the system would not report its start
    /// instant has an entry in the table and no record in the registry.
    /// Reclaiming its project must stop it all the same: dropping the entry
    /// alone would leave the group running with nothing left to reach it.
    ///
    /// The missing instant cannot be provoked from outside, so the entry is
    /// placed in the table directly, exactly as `start` leaves it in that case.
    #[tokio::test]
    async fn reclaiming_a_project_stops_a_supervised_process_that_has_no_record() {
        let root = tempfile::tempdir().expect("temp state root is created");
        let runtime = ProcessRuntime::new(root.path());
        let spec = ProcessSpec::new(
            format!("{PROJECT}_worker"),
            InstanceScope::primary(PROJECT),
            "worker".to_owned(),
            long_running_command(),
        );
        let running =
            launcher::spawn(&spec, IpAddr::V4(Ipv4Addr::LOCALHOST)).expect("the process starts");
        let pid = running.pid();
        lock_ignoring_poison(&runtime.supervised).insert(
            spec.name.clone(),
            Supervised {
                scope: spec.scope().clone(),
                resource: spec.resource.clone(),
                process: Arc::new(running),
                port: spec.port,
                declared_port: spec.port,
                reserved_port: None,
                bind_address: IpAddr::V4(Ipv4Addr::LOCALHOST),
                spawned_at: tokio::time::Instant::now(),
            },
        );

        runtime
            .reclaim_instance(&InstanceScope::primary(PROJECT), Duration::from_secs(2))
            .await
            .expect("the project is reclaimed");

        let deadline = tokio::time::Instant::now() + DEADLINE;
        while launcher::started_at_epoch_seconds(pid).is_some()
            && tokio::time::Instant::now() < deadline
        {
            tokio::time::sleep(POLL_INTERVAL).await;
        }
        let is_alive = launcher::started_at_epoch_seconds(pid).is_some();
        if is_alive {
            // Cleanup before the assertion, so a failure leaves nothing behind.
            let _ = launcher::stop_group(pid, Duration::ZERO).await;
        }
        assert!(
            !is_alive,
            "process {pid} has no record, yet it is ours; reclaiming its project \
             must stop it rather than drop its entry and leave it running"
        );
    }

    /// Number of the `ping` that the process `leader_pid` started, found by its
    /// parent, which Windows keeps reporting once the leader has ended.
    ///
    /// Asking the system avoids a leader able to report the number itself,
    /// which on Windows means `PowerShell`, whose start alone can take longer
    /// than [`DEADLINE`] on a busy machine.
    #[cfg(windows)]
    fn ping_started_by(leader_pid: u32) -> Option<u32> {
        use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};

        let mut system = System::new();
        system.refresh_processes_specifics(
            ProcessesToUpdate::All,
            true,
            ProcessRefreshKind::nothing(),
        );
        system
            .processes()
            .values()
            .find(|process| {
                process.parent() == Some(Pid::from_u32(leader_pid))
                    && process.name().eq_ignore_ascii_case("ping.exe")
            })
            .map(|process| process.pid().as_u32())
    }

    /// A member of the job that outlives its leader, while another holder of
    /// the process handle exists at `stop`.
    ///
    /// A second holder makes the handle shared, so `stop` ends the group by
    /// number. The leader is gone by then, which leaves nothing for a tree
    /// kill to find, and the job does not end its members on its own: the
    /// member must still be ended.
    ///
    /// The second holder is taken directly. Through the public surface it only
    /// exists for the instant a concurrent call holds it, which a test cannot
    /// hit reliably.
    #[cfg(windows)]
    #[tokio::test]
    async fn stopping_through_a_shared_handle_ends_a_member_that_outlived_its_leader() {
        let root = tempfile::tempdir().expect("temp state root is created");
        let runtime = ProcessRuntime::new(root.path());
        let spec = ProcessSpec::new(
            "shared-handle_probe".to_owned(),
            InstanceScope::primary("shared-handle"),
            "probe".to_owned(),
            vec![
                "cmd".to_owned(),
                "/C".to_owned(),
                "start /b ping -n 60 127.0.0.1 >nul 2>&1".to_owned(),
            ],
        );
        let id = runtime
            .start(&spec, IpAddr::V4(Ipv4Addr::LOCALHOST))
            .await
            .expect("the process starts");

        let leader_pid = runtime.process_of(&id).expect("supervised").pid();

        let deadline = tokio::time::Instant::now() + DEADLINE;
        let member_pid = loop {
            if let Some(pid) = ping_started_by(leader_pid) {
                break pid;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "the member must be listed within {DEADLINE:?}"
            );
            tokio::time::sleep(POLL_INTERVAL).await;
        };
        let member_started_at = launcher::started_at_epoch_seconds(member_pid)
            .expect("the member runs before the leader ends");

        for _ in 0..40 {
            runtime
                .inspect(&id)
                .await
                .expect("the process is inspected");
            tokio::time::sleep(POLL_INTERVAL).await;
        }

        let second_holder = runtime.process_of(&id).expect("the process is supervised");
        tokio::time::timeout(DEADLINE, runtime.stop(&id, Duration::from_millis(500)))
            .await
            .expect("stop returns before the deadline")
            .expect("stopping the process succeeds");
        drop(second_holder);

        let deadline = tokio::time::Instant::now() + DEADLINE;
        while launcher::started_at_epoch_seconds(member_pid) == Some(member_started_at)
            && tokio::time::Instant::now() < deadline
        {
            tokio::time::sleep(POLL_INTERVAL).await;
        }
        let is_alive = launcher::started_at_epoch_seconds(member_pid) == Some(member_started_at);
        if is_alive {
            // Cleanup before the assertion, only for the very process recorded.
            let _ = std::process::Command::new("taskkill")
                .args(["/PID", &member_pid.to_string(), "/T", "/F"])
                .output();
        }
        assert!(
            !is_alive,
            "member {member_pid} of a job whose leader exited on its own must be ended by stop through a shared handle; it is still alive after {DEADLINE:?}, so the tree kill found nothing and the job kept it"
        );
    }

    /// A stop abandoned mid-grace leaves the process supervised and recorded,
    /// so that a following stop with no grace finds it and ends it.
    #[tokio::test]
    async fn an_abandoned_stop_leaves_the_process_for_the_next_stop() {
        let root = tempfile::tempdir().expect("temp state root is created");
        let runtime = ProcessRuntime::new(root.path());
        let spec = ProcessSpec::new(
            format!("{PROJECT}_abandoned"),
            InstanceScope::primary(PROJECT),
            "abandoned".to_owned(),
            long_running_command(),
        );
        let id = runtime
            .start(&spec, IpAddr::V4(Ipv4Addr::LOCALHOST))
            .await
            .expect("the process starts");

        let outcome =
            tokio::time::timeout(Duration::from_millis(200), runtime.stop(&id, DEADLINE)).await;

        if outcome.is_err() {
            assert!(
                runtime.supervises(&id),
                "an abandoned stop must leave the process supervised"
            );
            assert_eq!(
                runtime
                    .recorded_processes(&InstanceScope::primary(PROJECT))
                    .expect("the registry is readable")
                    .len(),
                1,
                "an abandoned stop must leave the record"
            );
        }
        runtime
            .stop(&id, Duration::ZERO)
            .await
            .expect("the second stop ends the process");

        assert!(
            !runtime.supervises(&id),
            "the entry is removed once stopped"
        );
        assert!(
            runtime
                .recorded_processes(&InstanceScope::primary(PROJECT))
                .expect("the registry is readable")
                .is_empty(),
            "the record is forgotten once stopped"
        );
    }

    /// A worker that ignores the polite stop, whose stop with a long grace is
    /// abandoned after 200 ms, is gone within 2 s of a stop with no grace.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_stop_with_no_grace_ends_a_worker_whose_polite_stop_was_abandoned() {
        let root = tempfile::tempdir().expect("temp state root is created");
        let runtime = ProcessRuntime::new(root.path());
        let spec = ProcessSpec::new(
            format!("{PROJECT}_stubborn"),
            InstanceScope::primary(PROJECT),
            "stubborn".to_owned(),
            ["sh", "-c", "trap '' TERM; while true; do sleep 1; done"]
                .map(str::to_owned)
                .to_vec(),
        );
        let id = runtime
            .start(&spec, IpAddr::V4(Ipv4Addr::LOCALHOST))
            .await
            .expect("the process starts");
        let pid = runtime.process_of(&id).expect("supervised").pid();
        tokio::time::sleep(Duration::from_millis(300)).await;

        let abandoned = tokio::time::timeout(
            Duration::from_millis(200),
            runtime.stop(&id, Duration::from_secs(30)),
        )
        .await;
        assert!(abandoned.is_err(), "the polite stop must still be waiting");
        tokio::time::timeout(Duration::from_secs(2), runtime.stop(&id, Duration::ZERO))
            .await
            .expect("the stop with no grace returns at once")
            .expect("the worker is stopped");

        let group = nix::unistd::Pid::from_raw(i32::try_from(pid).expect("pid fits"));
        assert!(
            matches!(
                nix::sys::signal::killpg(group, None),
                Err(nix::errno::Errno::ESRCH)
            ),
            "no process of the group may remain"
        );
    }
}
