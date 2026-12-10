//! One supervisor per project: the lock `lightshuttle up` holds.
//!
//! The lock is the file `up.lock` in the project state directory, next to the
//! process registry. It names the supervisor by process number and by the
//! start instant the operating system reports for it, the same proof the
//! registry uses, so a recycled process number is never mistaken for the
//! holder.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::launcher;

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

impl SupervisorLock {
    /// Takes the lock of `project` under `root` (the manifest directory).
    ///
    /// A lock whose holder is dead, or whose number was recycled, is taken
    /// over. Changes nothing on disk when a live supervisor holds it.
    ///
    /// # Errors
    ///
    /// [`SupervisorLockError::AlreadyRunning`] when a live supervisor holds
    /// the project, [`SupervisorLockError::Io`] when the file cannot be
    /// handled.
    pub fn acquire(root: &Path, project: &str) -> Result<Self, SupervisorLockError> {
        let pid = std::process::id();
        Ok(Self {
            path: root
                .join(".lightshuttle")
                .join(project)
                .join(LOCK_FILE_NAME),
            identity: SupervisorIdentity {
                pid,
                started_at_epoch_seconds: launcher::started_at_epoch_seconds(pid).unwrap_or(0),
                control_url: None,
            },
        })
    }

    /// Records the control plane address in the lock, for the next `up` to
    /// name.
    ///
    /// # Errors
    ///
    /// [`SupervisorLockError::Io`] when the lock file cannot be rewritten.
    pub fn publish_control_url(&mut self, url: &str) -> Result<(), SupervisorLockError> {
        self.identity.control_url = Some(url.to_owned());
        Ok(())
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
        Ok(())
    }

    /// Reads the holder of `project`'s lock without taking or changing
    /// anything. `None` when no lock exists.
    ///
    /// # Errors
    ///
    /// [`SupervisorLockError::Io`] when the lock file exists but cannot be
    /// read.
    pub fn inspect(
        root: &Path,
        project: &str,
    ) -> Result<Option<SupervisorStatus>, SupervisorLockError> {
        let _ = (root, project);
        Ok(None)
    }
}

impl Drop for SupervisorLock {
    fn drop(&mut self) {
        let _ = &self.path;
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
        child.kill().expect("child is killed");
        child.wait().expect("child is reaped");
        SupervisorIdentity {
            pid,
            started_at_epoch_seconds: started,
            control_url: None,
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

        let lock = SupervisorLock::acquire(root.path(), PROJECT).expect("lock is free");

        assert!(lock_path(root.path(), PROJECT).exists());
        let recorded = read_lock(root.path(), PROJECT);
        assert_eq!(recorded.pid, std::process::id());
        assert_eq!(recorded.started_at_epoch_seconds, own_started_at());
        assert_eq!(lock.identity(), &recorded);
    }

    #[test]
    fn second_acquire_while_live_fails_naming_the_holder() {
        let root = tempfile::tempdir().expect("tempdir");
        let mut first = SupervisorLock::acquire(root.path(), PROJECT).expect("lock is free");
        first
            .publish_control_url("http://127.0.0.1:4242/")
            .expect("url is published");

        let error = SupervisorLock::acquire(root.path(), PROJECT)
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
    fn failed_acquire_changes_nothing_on_disk() {
        let root = tempfile::tempdir().expect("tempdir");
        let _first = SupervisorLock::acquire(root.path(), PROJECT).expect("lock is free");
        let before = snapshot(root.path());

        let outcome = SupervisorLock::acquire(root.path(), PROJECT);

        assert!(outcome.is_err(), "a live holder must refuse");
        assert_eq!(snapshot(root.path()), before);
    }

    #[test]
    fn lock_of_a_dead_process_is_taken_over() {
        let root = tempfile::tempdir().expect("tempdir");
        write_lock(root.path(), PROJECT, &dead_identity());

        let lock = SupervisorLock::acquire(root.path(), PROJECT)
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
        };
        write_lock(root.path(), PROJECT, &recycled);

        let lock = SupervisorLock::acquire(root.path(), PROJECT)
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

        let lock =
            SupervisorLock::acquire(root.path(), PROJECT).expect("an unreadable lock is stale");

        assert_eq!(read_lock(root.path(), PROJECT), *lock.identity());
    }

    #[test]
    fn release_removes_only_our_own_lock() {
        let root = tempfile::tempdir().expect("tempdir");
        let lock = SupervisorLock::acquire(root.path(), PROJECT).expect("lock is free");
        assert!(lock_path(root.path(), PROJECT).exists());
        lock.release().expect("release succeeds");
        assert!(!lock_path(root.path(), PROJECT).exists());

        let other = tempfile::tempdir().expect("tempdir");
        let lock = SupervisorLock::acquire(other.path(), PROJECT).expect("lock is free");
        let stranger = SupervisorIdentity {
            pid: std::process::id().wrapping_add(1),
            started_at_epoch_seconds: 1,
            control_url: None,
        };
        write_lock(other.path(), PROJECT, &stranger);
        lock.release()
            .expect("release is a no-op on a foreign lock");
        assert_eq!(read_lock(other.path(), PROJECT), stranger);
    }

    #[test]
    fn drop_releases_the_lock() {
        let root = tempfile::tempdir().expect("tempdir");
        let lock = SupervisorLock::acquire(root.path(), PROJECT).expect("lock is free");
        assert!(lock_path(root.path(), PROJECT).exists());

        drop(lock);

        assert!(!lock_path(root.path(), PROJECT).exists());
        let _again = SupervisorLock::acquire(root.path(), PROJECT).expect("lock is free again");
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
                    SupervisorLock::acquire(&root, PROJECT)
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
            SupervisorLock::inspect(root.path(), PROJECT)
                .expect("inspect succeeds")
                .is_none()
        );

        let mut child = spawn_long_lived();
        let identity = SupervisorIdentity {
            pid: child.id(),
            started_at_epoch_seconds: wait_for_start_time(child.id()),
            control_url: Some("http://127.0.0.1:1/".to_owned()),
        };
        write_lock(root.path(), PROJECT, &identity);
        let before = snapshot(root.path());

        let alive = SupervisorLock::inspect(root.path(), PROJECT)
            .expect("inspect succeeds")
            .expect("a lock exists");
        assert_eq!(alive.identity, identity);
        assert!(alive.is_live);

        child.kill().expect("child is killed");
        child.wait().expect("child is reaped");
        let dead = SupervisorLock::inspect(root.path(), PROJECT)
            .expect("inspect succeeds")
            .expect("a lock exists");
        assert!(!dead.is_live);
        assert_eq!(snapshot(root.path()), before);
    }

    #[test]
    fn locks_of_two_projects_do_not_collide() {
        let root = tempfile::tempdir().expect("tempdir");

        let first = SupervisorLock::acquire(root.path(), "a").expect("a is free");
        let second = SupervisorLock::acquire(root.path(), "b").expect("b is free");

        assert!(lock_path(root.path(), "a").exists());
        assert!(lock_path(root.path(), "b").exists());
        drop((first, second));
    }
}
