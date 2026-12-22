//! On-disk record of the native processes started for a project.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::error::{Result, RuntimeError};
use lightshuttle_spec::InstanceScope;

/// File holding the process records of one project.
pub(crate) const REGISTRY_FILE_NAME: &str = "processes.json";

/// Serialises every read-modify-write sequence made by this process.
///
/// One lock for all registries rather than one per path: sequences are short
/// and a supervisor handles a single project at a time, so a table of locks
/// would add bookkeeping for no measurable gain.
static WRITE_LOCK: Mutex<()> = Mutex::new(());

/// Makes the name of each temporary file unique within this process.
static TEMPORARY_FILE_COUNTER: AtomicU64 = AtomicU64::new(0);

/// How many times an open or a replacement refused by the platform is attempted again.
pub(super) const REPLACE_RETRY_LIMIT: u32 = 10;

/// Pause between two attempts to open or replace the registry file.
pub(super) const REPLACE_RETRY_DELAY: Duration = Duration::from_millis(5);

/// Takes the in-process write lock.
///
/// A poisoned lock is recovered with `into_inner`: the guard protects no
/// data, only the ordering of file sequences, and the file itself is always
/// replaced atomically, so a panic in a holder can never leave a half-written
/// state behind that the next holder would trust.
fn lock_writes() -> MutexGuard<'static, ()> {
    WRITE_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// One process this supervisor started, as recorded on disk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessRecord {
    /// Resource name as declared in the manifest.
    pub resource: String,
    /// Process number assigned by the operating system.
    pub pid: u32,
    /// Start instant **as the operating system reports it**, in seconds since
    /// the epoch, read back from the process itself right after the spawn.
    ///
    /// Never the supervisor's own clock. The check made before killing reads
    /// this same value from the live process, so both sides must come from
    /// the kernel's counter or they would never agree: two clocks disagree by
    /// milliseconds, which is enough to make an equality at one-second
    /// resolution wrong about half the time.
    ///
    /// This field is what stops the registry from being a weapon. Process
    /// numbers are reused; without it, a stale record would name a stranger's
    /// process and `down` would kill it.
    pub started_at_epoch_seconds: u64,
}

/// On-disk record of processes started for a project, so that a later `down`
/// from another terminal can reclaim them.
///
/// A container daemon remembers the containers of a project and hands them
/// back on request, which is how `sweep_instance` finds them by label. Nothing
/// plays that role for a native process: this supervisor is mortal, a process
/// carries no label, and under Unix a process group outlives the death of its
/// leader. Persisting nothing would therefore leave a server holding its port
/// after an aborted `up`, and the next `up` would fail against it.
///
/// Within one process, updates are serialised and the file is replaced
/// atomically, so readers never see a partial file; two processes updating
/// at the same instant can still overwrite each other's change, which is not
/// handled here.
pub struct ProcessRegistry {
    path: PathBuf,
}

impl ProcessRegistry {
    /// Registry of `project`, stored under `root`.
    ///
    /// `root` is the manifest directory, so the state sits beside the
    /// manifest it describes and travels with the project rather than with
    /// the machine. The directory is already listed in the repository's
    /// `.gitignore`: it names process numbers of one developer's machine, and
    /// a committed record would designate processes on someone else's.
    #[must_use]
    pub fn for_project(root: &Path, project: &str) -> Self {
        Self::for_instance(root, &InstanceScope::primary(project))
    }

    /// Registry of the instance `scope` describes, stored under `root`.
    ///
    /// The file sits in [`InstanceScope::state_directory`]: for the primary
    /// instance that is exactly where the project registry has always been,
    /// and a fork gets a directory of its own.
    #[must_use]
    pub fn for_instance(root: &Path, scope: &InstanceScope) -> Self {
        Self {
            path: scope.state_directory(root).join(REGISTRY_FILE_NAME),
        }
    }

    /// Path of the file backing this registry.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Adds or replaces the record of `record.resource`.
    ///
    /// # Errors
    ///
    /// Returns an error when the state directory cannot be created or the
    /// file cannot be written.
    pub fn record(&self, record: ProcessRecord) -> Result<()> {
        let _guard = lock_writes();
        let mut records = self.records()?;
        // Keyed by resource, never by process number. Two records can share a
        // number the operating system recycled between two runs; folding them
        // together on that basis would lose one of the two resources.
        records.retain(|held| held.resource != record.resource);
        records.push(record);
        self.write(&records)
    }

    /// Drops the record of `resource`, if any.
    ///
    /// # Errors
    ///
    /// Returns an error when the file exists but cannot be rewritten.
    pub fn forget(&self, resource: &str) -> Result<()> {
        let _guard = lock_writes();
        let mut records = self.records()?;
        let before = records.len();
        records.retain(|held| held.resource != resource);
        if records.len() == before {
            return Ok(());
        }
        self.write(&records)
    }

    /// Every record currently held.
    ///
    /// A missing file is not an error: it means no process of this project
    /// was ever recorded, which is the ordinary state of a project made only
    /// of containers.
    ///
    /// # Errors
    ///
    /// Returns an error when the file exists but cannot be read or parsed.
    pub fn records(&self) -> Result<Vec<ProcessRecord>> {
        match Self::read_whole_file(&self.path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|source| self.failure(&source)),
            Err(source) if source.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(source) => Err(self.failure(&source)),
        }
    }

    /// Reads the registry file, riding out the instant during which a
    /// replacement in progress makes the platform refuse the open.
    ///
    /// Observed under Windows: a reader opening the file while it is being
    /// replaced gets "access denied" rather than the old or new content. The
    /// retry is bounded, and the error is reported once the bound is hit.
    fn read_whole_file(path: &Path) -> std::io::Result<Vec<u8>> {
        let mut attempt = 0;
        loop {
            match std::fs::read(path) {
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

    /// Drops every record.
    ///
    /// # Errors
    ///
    /// Returns an error when the file exists but cannot be removed.
    pub fn clear(&self) -> Result<()> {
        let _guard = lock_writes();
        match std::fs::remove_file(&self.path) {
            Ok(()) => Ok(()),
            // Nothing to drop is the same outcome as having dropped
            // everything, and a `down` on a project that never started a
            // process must not fail on it.
            Err(source) if source.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(source) => Err(self.failure(&source)),
        }
    }

    /// Writes `records` as the whole content of the registry, creating the
    /// state directory on the way.
    fn write(&self, records: &[ProcessRecord]) -> Result<()> {
        if let Some(parent) = self.path.parent() {
            crate::state_directory::ensure_project_state_directory(parent)
                .map_err(|source| self.failure(&source))?;
        }
        let serialised =
            serde_json::to_vec_pretty(records).map_err(|source| self.failure(&source))?;
        let counter = TEMPORARY_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
        let mut temporary_name = self.path.as_os_str().to_owned();
        temporary_name.push(format!(".{}.{counter}.tmp", std::process::id()));
        let temporary = PathBuf::from(temporary_name);
        std::fs::write(&temporary, serialised).map_err(|source| self.failure(&source))?;
        if let Err(source) = Self::replace(&temporary, &self.path) {
            // Best effort: the replacement error is the one worth reporting.
            let _ = std::fs::remove_file(&temporary);
            return Err(self.failure(&source));
        }
        Ok(())
    }

    /// Moves `temporary` over `target`, so a reader sees the old content or
    /// the new one and never a mixture.
    ///
    /// Some platforms refuse the replacement for a moment while another
    /// handle is open on the target; a bounded retry rides that out.
    fn replace(temporary: &Path, target: &Path) -> std::io::Result<()> {
        let mut attempt = 0;
        loop {
            match std::fs::rename(temporary, target) {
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

    /// Builds the error reported for any failure touching this registry.
    ///
    /// The path is named because a registry lives beside the manifest, so
    /// which project's state failed is not otherwise obvious.
    fn failure(&self, source: &dyn std::fmt::Display) -> RuntimeError {
        RuntimeError::ProcessRegistry {
            path: self.path.display().to_string(),
            reason: source.to_string(),
        }
    }
}
