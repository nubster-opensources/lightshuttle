//! One supervisor per project: the lock `lightshuttle up` holds.
//!
//! The lock is the file `up.lock` in the project state directory, next to the
//! process registry. It names the supervisor by process number and by the
//! start instant the operating system reports for it, the same proof the
//! registry uses, so a recycled process number is never mistaken for the
//! holder.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tracing::warn;

use super::launcher;
use super::registry::{REPLACE_RETRY_DELAY, REPLACE_RETRY_LIMIT};
use lightshuttle_spec::InstanceScope;

/// File name of the supervisor lock inside the project state directory.
pub(crate) const LOCK_FILE_NAME: &str = "up.lock";

/// Identity of a supervisor as recorded in its lock file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SupervisorIdentity {
    /// Process number of the supervisor.
    pub pid: u32,
    /// Start instant of that process as the operating system reports it.
    pub started_at_epoch_seconds: u64,
    /// Address of the control plane, once the supervisor published it.
    pub control_url: Option<String>,
    /// Whether the stack has started, every resource being ready. Absent from
    /// a lock written by an earlier version, which reads as `false`.
    #[serde(default)]
    pub is_started: bool,
}

impl SupervisorIdentity {
    /// Whether two identities name the same process, ignoring the address.
    #[must_use]
    pub fn is_same_supervisor(&self, other: &Self) -> bool {
        self.pid == other.pid && self.started_at_epoch_seconds == other.started_at_epoch_seconds
    }

    /// Sends SIGTERM to the supervisor, after checking that the number still
    /// names it. Returns whether the signal was sent.
    ///
    /// Always `false` on Windows, which has no signal for a process without a
    /// console: ask its control plane instead.
    #[must_use]
    pub fn terminate(&self) -> bool {
        is_live(self) && send_terminate(self.pid)
    }
}

#[cfg(unix)]
fn send_terminate(pid: u32) -> bool {
    use nix::sys::signal::{Signal, kill};
    use nix::unistd::Pid;

    // Zero and negative numbers address groups, never one process.
    i32::try_from(pid)
        .ok()
        .filter(|pid| *pid > 0)
        .is_some_and(|pid| kill(Pid::from_raw(pid), Signal::SIGTERM).is_ok())
}

#[cfg(not(unix))]
fn send_terminate(_pid: u32) -> bool {
    false
}

/// Renders the dashboard address for an error message, or nothing.
fn control_hint(control_url: Option<&str>) -> String {
    control_url
        .map(|url| format!(" (dashboard at {url})"))
        .unwrap_or_default()
}

/// Why a supervisor lock could not be taken.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum SupervisorLockError {
    /// A live supervisor already holds the project.
    #[error("project `{project}` is already supervised by pid {pid}{}", control_hint(.control_url.as_deref()))]
    AlreadyRunning {
        /// Project that is already supervised.
        project: String,
        /// Process number of the live supervisor.
        pid: u32,
        /// Address of the live supervisor's control plane, when published.
        control_url: Option<String>,
    },
    /// The lock file could not be read, created or removed.
    #[error("supervisor lock `{path}`: {reason}")]
    Io {
        /// Lock file involved.
        path: PathBuf,
        /// What went wrong.
        reason: String,
    },
}

/// A recorded supervisor and whether it is still running.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SupervisorStatus {
    /// What the lock file records.
    pub identity: SupervisorIdentity,
    /// `false` when the process ended or its number was recycled.
    pub is_live: bool,
}

/// Exclusive claim on a project by one `lightshuttle up`.
#[must_use = "dropping the lock releases the project"]
pub struct SupervisorLock {
    path: PathBuf,
    identity: SupervisorIdentity,
}

/// How long a takeover guard may exist before it is considered abandoned.
const TAKEOVER_GUARD_MAX_AGE: Duration = Duration::from_secs(10);

/// Upper bound on the time `acquire` spends waiting on concurrent contenders.
const ACQUIRE_DEADLINE: Duration = Duration::from_secs(15);

/// Pause between two attempts when another contender is mid-takeover.
const CONTENTION_DELAY: Duration = Duration::from_millis(5);

/// Makes the name of each temporary file unique within this process.
static TEMPORARY_FILE_COUNTER: AtomicU64 = AtomicU64::new(0);

/// What the lock file holds at one instant.
enum Observed {
    /// No lock file.
    Absent,
    /// A lock file naming a supervisor that is still running.
    Live(SupervisorIdentity),
    /// A lock file nobody holds: dead holder, recycled number or garbage.
    Stale,
}

/// Exclusive right to remove a stale lock, held by one contender at a time.
///
/// Only the holder of the guard may delete the lock file of another process,
/// and only after reading it again. A live lock is therefore never removed by
/// a contender that judged an older, stale content.
struct TakeoverGuard {
    path: PathBuf,
}

impl TakeoverGuard {
    /// Tries to create the guard. `None` when another contender holds it.
    fn try_create(lock_path: &Path) -> Result<Option<Self>, SupervisorLockError> {
        let path = sibling(lock_path, "takeover");
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(_) => Ok(Some(Self { path })),
            Err(source) if source.kind() == std::io::ErrorKind::AlreadyExists => {
                discard_abandoned_guard(&path);
                Ok(None)
            }
            Err(source) => Err(io_error(&path, &source)),
        }
    }
}

impl Drop for TakeoverGuard {
    fn drop(&mut self) {
        remove_with_retry(&self.path).ok();
    }
}

/// Removes a guard left by a contender that died while holding it.
fn discard_abandoned_guard(path: &Path) {
    let is_abandoned = std::fs::metadata(path)
        .and_then(|metadata| metadata.modified())
        .ok()
        .and_then(|modified| modified.elapsed().ok())
        .is_some_and(|age| age > TAKEOVER_GUARD_MAX_AGE);
    if is_abandoned {
        remove_with_retry(path).ok();
    }
}

impl SupervisorLock {
    /// Takes the lock of the instance `scope` describes under `root` (the
    /// manifest directory).
    ///
    /// A lock whose holder is dead, or whose number was recycled, is taken
    /// over. Changes nothing on disk when a live supervisor holds it.
    ///
    /// # Errors
    ///
    /// [`SupervisorLockError::AlreadyRunning`] when a live supervisor holds
    /// the project, [`SupervisorLockError::Io`] when the file cannot be
    /// handled.
    pub fn acquire(root: &Path, scope: &InstanceScope) -> Result<Self, SupervisorLockError> {
        let path = lock_path(root, scope);
        let identity = own_identity(&path)?;
        let deadline = Instant::now() + ACQUIRE_DEADLINE;
        loop {
            match observe(&path)? {
                Observed::Live(holder) => {
                    return Err(SupervisorLockError::AlreadyRunning {
                        project: scope.effective_name(),
                        pid: holder.pid,
                        control_url: holder.control_url,
                    });
                }
                Observed::Absent => {
                    if create_exclusively(&path, &identity)? {
                        return Ok(Self { path, identity });
                    }
                }
                Observed::Stale => {
                    if let Some(guard) = TakeoverGuard::try_create(&path)? {
                        if matches!(observe(&path)?, Observed::Stale) {
                            remove_with_retry(&path).map_err(|source| io_error(&path, &source))?;
                        }
                        drop(guard);
                        continue;
                    }
                }
            }
            if Instant::now() >= deadline {
                return Err(SupervisorLockError::Io {
                    path,
                    reason: "gave up waiting on concurrent supervisors".to_owned(),
                });
            }
            std::thread::sleep(CONTENTION_DELAY);
        }
    }

    /// Records the control plane address in the lock, for the next `up` to
    /// name.
    ///
    /// # Errors
    ///
    /// [`SupervisorLockError::Io`] when the lock file cannot be rewritten.
    pub fn publish_control_url(&mut self, url: &str) -> Result<(), SupervisorLockError> {
        self.identity.control_url = Some(url.to_owned());
        self.rewrite()
    }

    /// Records that the stack has started, for the launcher of a detached
    /// supervisor to return.
    ///
    /// # Errors
    ///
    /// [`SupervisorLockError::Io`] when the lock file cannot be rewritten.
    pub fn publish_started(&mut self) -> Result<(), SupervisorLockError> {
        self.identity.is_started = true;
        self.rewrite()
    }

    /// Writes the identity again, unless the lock names someone else.
    fn rewrite(&self) -> Result<(), SupervisorLockError> {
        if !self.is_still_ours() {
            return Ok(());
        }
        let temporary = write_temporary(&self.path, &self.identity)?;
        replace_with_retry(&temporary, &self.path).map_err(|source| {
            remove_with_retry(&temporary).ok();
            io_error(&self.path, &source)
        })
    }

    /// Identity written in the lock.
    #[must_use]
    pub fn identity(&self) -> &SupervisorIdentity {
        &self.identity
    }

    /// Releases the lock if it still names this supervisor. Idempotent.
    ///
    /// # Errors
    ///
    /// [`SupervisorLockError::Io`] when the lock file cannot be removed.
    pub fn release(self) -> Result<(), SupervisorLockError> {
        self.remove_if_ours()
    }

    /// Reads the holder of the lock of the instance `scope` describes without
    /// taking or changing anything. `None` when no lock exists.
    ///
    /// # Errors
    ///
    /// [`SupervisorLockError::Io`] when the lock file exists but cannot be
    /// read.
    pub fn inspect(
        root: &Path,
        scope: &InstanceScope,
    ) -> Result<Option<SupervisorStatus>, SupervisorLockError> {
        let path = lock_path(root, scope);
        Ok(read_identity(&path)?.map(|identity| SupervisorStatus {
            is_live: is_live(&identity),
            identity,
        }))
    }

    /// Whether the lock file still names this supervisor.
    fn is_still_ours(&self) -> bool {
        matches!(
            read_identity(&self.path),
            Ok(Some(recorded)) if recorded.is_same_supervisor(&self.identity)
        )
    }

    /// Removes the lock file when, and only when, it names this supervisor.
    fn remove_if_ours(&self) -> Result<(), SupervisorLockError> {
        if self.is_still_ours() {
            match remove_with_retry(&self.path) {
                Err(source) if source.kind() != std::io::ErrorKind::NotFound => {
                    return Err(io_error(&self.path, &source));
                }
                _ => {}
            }
        }
        Ok(())
    }
}

impl Drop for SupervisorLock {
    fn drop(&mut self) {
        if let Err(error) = self.remove_if_ours() {
            warn!(%error, "supervisor lock could not be released on drop");
        }
    }
}

/// Path of the lock of the instance `scope` describes under `root`.
fn lock_path(root: &Path, scope: &InstanceScope) -> PathBuf {
    scope.state_directory(root).join(LOCK_FILE_NAME)
}

/// A file next to `lock_path`, named after it with `suffix`.
fn sibling(lock_path: &Path, suffix: &str) -> PathBuf {
    lock_path.with_file_name(format!("{LOCK_FILE_NAME}.{suffix}"))
}

fn io_error(path: &Path, source: &std::io::Error) -> SupervisorLockError {
    SupervisorLockError::Io {
        path: path.to_path_buf(),
        reason: source.to_string(),
    }
}

/// Identity of the current process, as the kernel reports it.
fn own_identity(path: &Path) -> Result<SupervisorIdentity, SupervisorLockError> {
    let pid = std::process::id();
    let started_at_epoch_seconds =
        launcher::started_at_epoch_seconds(pid).ok_or_else(|| SupervisorLockError::Io {
            path: path.to_path_buf(),
            reason: "the operating system does not report this process".to_owned(),
        })?;
    Ok(SupervisorIdentity {
        pid,
        started_at_epoch_seconds,
        control_url: None,
        is_started: false,
    })
}

/// Whether the process named by `identity` is still the one that wrote it.
fn is_live(identity: &SupervisorIdentity) -> bool {
    launcher::is_same_process(identity.pid, identity.started_at_epoch_seconds)
}

/// Reads the supervisor named by the lock file. `None` when the file is
/// absent or does not parse, since no supervisor is named by it then.
fn read_identity(path: &Path) -> Result<Option<SupervisorIdentity>, SupervisorLockError> {
    match read_with_retry(path) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes).ok()),
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(io_error(path, &source)),
    }
}

/// Classifies the lock file as it is now.
fn observe(path: &Path) -> Result<Observed, SupervisorLockError> {
    match read_with_retry(path) {
        Ok(bytes) => Ok(match serde_json::from_slice::<SupervisorIdentity>(&bytes) {
            Ok(identity) if is_live(&identity) => Observed::Live(identity),
            _ => Observed::Stale,
        }),
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => Ok(Observed::Absent),
        Err(source) => Err(io_error(path, &source)),
    }
}

/// Writes `identity` to a unique temporary file beside `lock_path`.
fn write_temporary(
    lock_path: &Path,
    identity: &SupervisorIdentity,
) -> Result<PathBuf, SupervisorLockError> {
    let parent = lock_path.parent().unwrap_or_else(|| Path::new("."));
    crate::state_directory::ensure_project_state_directory(parent)
        .map_err(|source| io_error(parent, &source))?;
    let counter = TEMPORARY_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let temporary = sibling(lock_path, &format!("{}.{counter}.tmp", std::process::id()));
    let bytes = serde_json::to_vec(identity).map_err(|source| SupervisorLockError::Io {
        path: temporary.clone(),
        reason: source.to_string(),
    })?;
    std::fs::write(&temporary, bytes).map_err(|source| io_error(&temporary, &source))?;
    Ok(temporary)
}

/// Creates the lock with its full content, or reports that it already
/// exists. The content is complete the instant the name appears, because the
/// name is a hard link to a file written beforehand.
fn create_exclusively(
    path: &Path,
    identity: &SupervisorIdentity,
) -> Result<bool, SupervisorLockError> {
    let temporary = write_temporary(path, identity)?;
    let linked = std::fs::hard_link(&temporary, path);
    remove_with_retry(&temporary).ok();
    match linked {
        Ok(()) => Ok(true),
        Err(source) if source.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
        Err(source) => Err(io_error(path, &source)),
    }
}

/// Reads a file, riding out the instant the platform refuses an open that
/// races a replacement.
fn read_with_retry(path: &Path) -> std::io::Result<Vec<u8>> {
    retry_denied(|| std::fs::read(path))
}

/// Removes a file, riding out a transient refusal.
fn remove_with_retry(path: &Path) -> std::io::Result<()> {
    retry_denied(|| std::fs::remove_file(path))
}

/// Renames `from` over `to`, riding out a transient refusal.
fn replace_with_retry(from: &Path, to: &Path) -> std::io::Result<()> {
    retry_denied(|| std::fs::rename(from, to))
}

/// Runs `operation` again, a bounded number of times, while the platform
/// answers "permission denied".
fn retry_denied<T>(mut operation: impl FnMut() -> std::io::Result<T>) -> std::io::Result<T> {
    let mut attempt = 0;
    loop {
        match operation() {
            Err(source)
                if source.kind() == std::io::ErrorKind::PermissionDenied
                    && attempt < REPLACE_RETRY_LIMIT =>
            {
                attempt += 1;
                std::thread::sleep(REPLACE_RETRY_DELAY);
            }
            outcome => return outcome,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::process::{Child, Command, Stdio};
    use std::sync::{Arc, Barrier};

    use super::*;

    const PROJECT: &str = "demo";

    fn lock_path(root: &Path, project: &str) -> PathBuf {
        root.join(".lightshuttle")
            .join(project)
            .join(LOCK_FILE_NAME)
    }

    fn own_started_at() -> u64 {
        launcher::started_at_epoch_seconds(std::process::id())
            .expect("the kernel reports this process")
    }

    fn spawn_long_lived() -> Child {
        #[cfg(unix)]
        let mut command = {
            let mut command = Command::new("sleep");
            command.arg("300");
            command
        };
        #[cfg(windows)]
        let mut command = {
            let mut command = Command::new("ping");
            command.args(["-n", "300", "127.0.0.1"]);
            command
        };
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("a long lived child spawns")
    }

    /// Identity of a child that has already exited, so its number is dead.
    fn dead_identity() -> SupervisorIdentity {
        let mut child = spawn_long_lived();
        let pid = child.id();
        let started = wait_for_start_time(pid);
        end_and_wait_until_unlisted(&mut child, started);
        SupervisorIdentity {
            pid,
            started_at_epoch_seconds: started,
            control_url: None,
            is_started: false,
        }
    }

    fn wait_for_start_time(pid: u32) -> u64 {
        for _ in 0..100 {
            if let Some(started) = launcher::started_at_epoch_seconds(pid) {
                return started;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        panic!("the kernel never reported process {pid}");
    }

    /// Ends `child` and waits until the operating system stops listing it.
    ///
    /// Reaping is not enough on Windows: the wait returns as soon as the
    /// process is signalled, while a process snapshot, which is what liveness
    /// is read from, can still list it for an instant.
    fn end_and_wait_until_unlisted(child: &mut Child, started_at_epoch_seconds: u64) {
        let pid = child.id();
        child.kill().expect("child is killed");
        child.wait().expect("child is reaped");
        let deadline = Instant::now() + Duration::from_secs(15);
        while launcher::is_same_process(pid, started_at_epoch_seconds) {
            assert!(
                Instant::now() < deadline,
                "process {pid} is still listed after it was reaped"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn write_lock(root: &Path, project: &str, identity: &SupervisorIdentity) {
        let path = lock_path(root, project);
        std::fs::create_dir_all(path.parent().expect("lock has a parent")).expect("state dir");
        std::fs::write(
            &path,
            serde_json::to_vec(identity).expect("identity serializes"),
        )
        .expect("lock is written");
    }

    fn read_lock(root: &Path, project: &str) -> SupervisorIdentity {
        let bytes = std::fs::read(lock_path(root, project)).expect("lock exists");
        serde_json::from_slice(&bytes).expect("lock parses")
    }

    fn snapshot(directory: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
        let mut files = BTreeMap::new();
        let mut pending = vec![directory.to_path_buf()];
        while let Some(current) = pending.pop() {
            for entry in std::fs::read_dir(&current).expect("directory reads") {
                let path = entry.expect("entry reads").path();
                if path.is_dir() {
                    pending.push(path);
                } else {
                    let bytes = std::fs::read(&path).expect("file reads");
                    files.insert(path, bytes);
                }
            }
        }
        files
    }

    #[test]
    fn acquire_creates_the_lock_with_own_identity() {
        let root = tempfile::tempdir().expect("tempdir");

        let lock = SupervisorLock::acquire(root.path(), &InstanceScope::primary(PROJECT))
            .expect("lock is free");

        assert!(lock_path(root.path(), PROJECT).exists());
        let recorded = read_lock(root.path(), PROJECT);
        assert_eq!(recorded.pid, std::process::id());
        assert_eq!(recorded.started_at_epoch_seconds, own_started_at());
        assert_eq!(lock.identity(), &recorded);
    }

    #[test]
    fn second_acquire_while_live_fails_naming_the_holder() {
        let root = tempfile::tempdir().expect("tempdir");
        let mut first = SupervisorLock::acquire(root.path(), &InstanceScope::primary(PROJECT))
            .expect("lock is free");
        first
            .publish_control_url("http://127.0.0.1:4242/")
            .expect("url is published");

        let error = SupervisorLock::acquire(root.path(), &InstanceScope::primary(PROJECT))
            .err()
            .expect("a live holder refuses the second acquire");

        match &error {
            SupervisorLockError::AlreadyRunning { pid, .. } => {
                assert_eq!(*pid, std::process::id());
            }
            other => panic!("expected AlreadyRunning, got {other:?}"),
        }
        assert!(
            error.to_string().contains("http://127.0.0.1:4242/"),
            "message must name the dashboard: {error}"
        );
    }

    #[test]
    fn publishing_the_start_keeps_the_address() {
        let root = tempfile::tempdir().expect("tempdir");
        let mut lock = SupervisorLock::acquire(root.path(), &InstanceScope::primary(PROJECT))
            .expect("lock is free");
        lock.publish_control_url("http://127.0.0.1:4242/")
            .expect("url is published");
        assert!(!read_lock(root.path(), PROJECT).is_started);

        lock.publish_started().expect("start is published");

        let recorded = read_lock(root.path(), PROJECT);
        assert!(recorded.is_started);
        assert_eq!(
            recorded.control_url.as_deref(),
            Some("http://127.0.0.1:4242/")
        );
    }

    #[test]
    fn failed_acquire_changes_nothing_on_disk() {
        let root = tempfile::tempdir().expect("tempdir");
        let _first = SupervisorLock::acquire(root.path(), &InstanceScope::primary(PROJECT))
            .expect("lock is free");
        let before = snapshot(root.path());

        let outcome = SupervisorLock::acquire(root.path(), &InstanceScope::primary(PROJECT));

        assert!(outcome.is_err(), "a live holder must refuse");
        assert_eq!(snapshot(root.path()), before);
    }

    #[test]
    fn lock_of_a_dead_process_is_taken_over() {
        let root = tempfile::tempdir().expect("tempdir");
        write_lock(root.path(), PROJECT, &dead_identity());

        let lock = SupervisorLock::acquire(root.path(), &InstanceScope::primary(PROJECT))
            .expect("a dead holder's lock is taken over");

        assert_eq!(lock.identity().pid, std::process::id());
        assert_eq!(read_lock(root.path(), PROJECT).pid, std::process::id());
    }

    #[test]
    fn lock_with_recycled_pid_is_taken_over() {
        let root = tempfile::tempdir().expect("tempdir");
        let recycled = SupervisorIdentity {
            pid: std::process::id(),
            started_at_epoch_seconds: own_started_at().saturating_sub(10_000),
            control_url: None,
            is_started: false,
        };
        write_lock(root.path(), PROJECT, &recycled);

        let lock = SupervisorLock::acquire(root.path(), &InstanceScope::primary(PROJECT))
            .expect("a recycled number is not the holder");

        assert_eq!(lock.identity().started_at_epoch_seconds, own_started_at());
        assert_eq!(
            read_lock(root.path(), PROJECT).started_at_epoch_seconds,
            own_started_at()
        );
    }

    #[test]
    fn corrupted_lock_is_taken_over() {
        let root = tempfile::tempdir().expect("tempdir");
        let path = lock_path(root.path(), PROJECT);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("state dir");
        std::fs::write(&path, b"{ not json").expect("garbage is written");

        let lock = SupervisorLock::acquire(root.path(), &InstanceScope::primary(PROJECT))
            .expect("an unreadable lock is stale");

        assert_eq!(read_lock(root.path(), PROJECT), *lock.identity());
    }

    #[test]
    fn release_removes_only_our_own_lock() {
        let root = tempfile::tempdir().expect("tempdir");
        let lock = SupervisorLock::acquire(root.path(), &InstanceScope::primary(PROJECT))
            .expect("lock is free");
        assert!(lock_path(root.path(), PROJECT).exists());
        lock.release().expect("release succeeds");
        assert!(!lock_path(root.path(), PROJECT).exists());

        let other = tempfile::tempdir().expect("tempdir");
        let lock = SupervisorLock::acquire(other.path(), &InstanceScope::primary(PROJECT))
            .expect("lock is free");
        let stranger = SupervisorIdentity {
            pid: std::process::id().wrapping_add(1),
            started_at_epoch_seconds: 1,
            control_url: None,
            is_started: false,
        };
        write_lock(other.path(), PROJECT, &stranger);
        lock.release()
            .expect("release is a no-op on a foreign lock");
        assert_eq!(read_lock(other.path(), PROJECT), stranger);
    }

    #[test]
    fn drop_releases_the_lock() {
        let root = tempfile::tempdir().expect("tempdir");
        let lock = SupervisorLock::acquire(root.path(), &InstanceScope::primary(PROJECT))
            .expect("lock is free");
        assert!(lock_path(root.path(), PROJECT).exists());

        drop(lock);

        assert!(!lock_path(root.path(), PROJECT).exists());
        let _again = SupervisorLock::acquire(root.path(), &InstanceScope::primary(PROJECT))
            .expect("lock is free again");
    }

    #[test]
    fn concurrent_acquires_have_exactly_one_winner() {
        let root = tempfile::tempdir().expect("tempdir");

        let outcomes = race(root.path());

        let winners = outcomes.iter().filter(|outcome| outcome.is_ok()).count();
        assert_eq!(winners, 1, "exactly one acquire may win");
        assert!(outcomes.iter().all(|outcome| match outcome {
            Ok(_) => true,
            Err(error) => matches!(error, SupervisorLockError::AlreadyRunning { .. }),
        }));
    }

    #[test]
    fn concurrent_takeover_of_a_stale_lock_has_one_winner() {
        let root = tempfile::tempdir().expect("tempdir");
        write_lock(root.path(), PROJECT, &dead_identity());

        let outcomes = race(root.path());

        let winners = outcomes.iter().filter(|outcome| outcome.is_ok()).count();
        assert_eq!(winners, 1, "exactly one takeover may win");
        assert_eq!(read_lock(root.path(), PROJECT).pid, std::process::id());
    }

    fn race(root: &Path) -> Vec<Result<SupervisorLock, SupervisorLockError>> {
        const CONTENDERS: usize = 8;
        let barrier = Arc::new(Barrier::new(CONTENDERS));
        let handles: Vec<_> = (0..CONTENDERS)
            .map(|_| {
                let barrier = Arc::clone(&barrier);
                let root = root.to_path_buf();
                std::thread::spawn(move || {
                    barrier.wait();
                    SupervisorLock::acquire(&root, &InstanceScope::primary(PROJECT))
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|handle| handle.join().expect("contender thread ends"))
            .collect()
    }

    #[test]
    fn inspect_reports_liveness_without_modifying() {
        let root = tempfile::tempdir().expect("tempdir");
        assert!(
            SupervisorLock::inspect(root.path(), &InstanceScope::primary(PROJECT))
                .expect("inspect succeeds")
                .is_none()
        );

        let mut child = spawn_long_lived();
        let identity = SupervisorIdentity {
            pid: child.id(),
            started_at_epoch_seconds: wait_for_start_time(child.id()),
            control_url: Some("http://127.0.0.1:1/".to_owned()),
            is_started: false,
        };
        write_lock(root.path(), PROJECT, &identity);
        let before = snapshot(root.path());

        let alive = SupervisorLock::inspect(root.path(), &InstanceScope::primary(PROJECT))
            .expect("inspect succeeds")
            .expect("a lock exists");
        assert_eq!(alive.identity, identity);
        assert!(alive.is_live);

        end_and_wait_until_unlisted(&mut child, identity.started_at_epoch_seconds);
        let dead = SupervisorLock::inspect(root.path(), &InstanceScope::primary(PROJECT))
            .expect("inspect succeeds")
            .expect("a lock exists");
        assert!(!dead.is_live);
        assert_eq!(snapshot(root.path()), before);
    }

    #[cfg(unix)]
    #[test]
    fn terminate_spares_a_recycled_number_and_ends_the_supervisor() {
        use std::os::unix::process::ExitStatusExt;

        let mut child = spawn_long_lived();
        let supervisor = SupervisorIdentity {
            pid: child.id(),
            started_at_epoch_seconds: wait_for_start_time(child.id()),
            control_url: None,
            is_started: false,
        };
        let recycled = SupervisorIdentity {
            started_at_epoch_seconds: 1,
            ..supervisor.clone()
        };

        assert!(!recycled.terminate(), "a stranger must not be signalled");
        assert!(child.try_wait().expect("child is polled").is_none());

        assert!(supervisor.terminate());
        let status = child.wait().expect("child is reaped");
        assert_eq!(status.signal(), Some(15));
    }

    #[test]
    fn locks_of_two_projects_do_not_collide() {
        let root = tempfile::tempdir().expect("tempdir");

        let first =
            SupervisorLock::acquire(root.path(), &InstanceScope::primary("a")).expect("a is free");
        let second =
            SupervisorLock::acquire(root.path(), &InstanceScope::primary("b")).expect("b is free");

        assert!(lock_path(root.path(), "a").exists());
        assert!(lock_path(root.path(), "b").exists());
        drop((first, second));
    }
}
