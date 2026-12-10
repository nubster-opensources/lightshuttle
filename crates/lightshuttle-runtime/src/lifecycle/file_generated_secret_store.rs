//! Generated passwords persisted next to the other run state of a project.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use lightshuttle_manifest::ResourceKind;
use serde::{Deserialize, Serialize};

use crate::error::{Result, RuntimeError};
use crate::lifecycle::generated_secret_store::{
    GeneratedPassword, GeneratedSecretStore, RememberedPasswords, apply_password, draw_password,
    lock_remembered, needs_generated_password,
};

/// Folder under the manifest root holding the state of every project.
const STATE_FOLDER: &str = ".lightshuttle";

/// File name of the persisted passwords inside the project state folder.
const SECRETS_FILE: &str = "generated-secrets.json";

/// Only layout of the file this runtime reads and writes.
const FILE_VERSION: u32 = 1;

/// How many times a rename refused by a transient lock is retried.
const REPLACE_RETRY_LIMIT: u32 = 20;

/// Pause between two rename attempts.
const REPLACE_RETRY_DELAY: Duration = Duration::from_millis(25);

/// Distinguishes the temporary files of concurrent writers in one process.
static TEMPORARY_FILE_COUNTER: AtomicU64 = AtomicU64::new(0);

/// On-disk shape of the persisted passwords.
#[derive(Serialize, Deserialize)]
struct StoredSecrets {
    version: u32,
    secrets: BTreeMap<String, String>,
}

/// Store that also persists values of persistent resources under
/// `<root>/.lightshuttle/<project>/generated-secrets.json`.
///
/// Values of resources whose data does not survive the run stay in memory
/// only, so an ephemeral database leaves no secret at rest.
#[derive(Debug)]
pub struct FileGeneratedSecretStore {
    path: PathBuf,
    remembered: Mutex<RememberedPasswords>,
}

impl FileGeneratedSecretStore {
    /// Store rooted at the folder holding the manifest.
    #[must_use]
    pub fn for_project(root: &Path, project: &str) -> Self {
        Self {
            path: root.join(STATE_FOLDER).join(project).join(SECRETS_FILE),
            remembered: Mutex::new(RememberedPasswords::new()),
        }
    }

    /// Path of the backing file.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Deletes the persisted passwords of the project, for the `down
    /// --volumes` that also deletes the data they belong to. An absent file
    /// is not an error.
    ///
    /// # Errors
    ///
    /// Returns an error when the file exists but cannot be removed.
    pub fn erase(&self) -> Result<()> {
        match std::fs::remove_file(&self.path) {
            Ok(()) => Ok(()),
            Err(source) if source.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(source) => Err(self.failure(&format!("cannot remove the file: {source}"))),
        }
    }

    /// Forgets the persisted passwords of `resources` only, for the `down
    /// --volumes` that deleted the data volume of those resources. The
    /// passwords of the others stay, since their data is still there. The
    /// file is removed when nothing is left in it. An absent file or an
    /// unknown name is not an error.
    ///
    /// # Errors
    ///
    /// Returns an error when the file cannot be read, rewritten or removed.
    pub fn erase_resources(&self, resources: &[&str]) -> Result<()> {
        let mut secrets = self.load()?;
        let initial_count = secrets.len();
        for resource in resources {
            secrets.remove(*resource);
        }
        if secrets.len() == initial_count {
            return Ok(());
        }
        if secrets.is_empty() {
            return self.erase();
        }
        self.store(secrets)
    }

    /// Builds the error reported for any failure touching the file. The
    /// reason is a fixed sentence: it never echoes parsed content.
    fn failure(&self, reason: &str) -> RuntimeError {
        RuntimeError::GeneratedSecrets {
            path: self.path.display().to_string(),
            reason: reason.to_owned(),
        }
    }

    /// Reads the persisted passwords, or an empty set when no file exists yet.
    fn load(&self) -> Result<BTreeMap<String, String>> {
        let bytes = match std::fs::read(&self.path) {
            Ok(bytes) => bytes,
            Err(source) if source.kind() == std::io::ErrorKind::NotFound => {
                return Ok(BTreeMap::new());
            }
            Err(source) => return Err(self.failure(&format!("cannot read the file: {source}"))),
        };
        self.refuse_shared_file()?;
        let stored: StoredSecrets = serde_json::from_slice(&bytes)
            .map_err(|_| self.failure("the file is not valid, remove it to draw new passwords"))?;
        if stored.version != FILE_VERSION {
            return Err(self.failure(&format!(
                "unsupported file version {}, expected {FILE_VERSION}",
                stored.version
            )));
        }
        Ok(stored.secrets)
    }

    /// Refuses a file readable by the group or by others instead of fixing it
    /// silently: someone may already have read it.
    #[cfg(unix)]
    fn refuse_shared_file(&self) -> Result<()> {
        use std::os::unix::fs::PermissionsExt;

        let metadata = std::fs::metadata(&self.path)
            .map_err(|source| self.failure(&format!("cannot inspect the file: {source}")))?;
        if metadata.permissions().mode() & 0o077 != 0 {
            return Err(self.failure(
                "the file is accessible to other users, restrict it to its owner with chmod 600",
            ));
        }
        Ok(())
    }

    /// Windows keeps the access rules inherited from the project folder.
    #[cfg(not(unix))]
    #[allow(clippy::unused_self, clippy::unnecessary_wraps)]
    fn refuse_shared_file(&self) -> Result<()> {
        Ok(())
    }

    /// Creates the project state folder, owner-only on Unix.
    fn create_state_folder(folder: &Path) -> std::io::Result<()> {
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(folder)
    }

    /// Writes `secrets` as the whole content of the file, atomically.
    fn store(&self, secrets: BTreeMap<String, String>) -> Result<()> {
        let folder = self
            .path
            .parent()
            .ok_or_else(|| self.failure("the file has no parent folder"))?;
        Self::create_state_folder(folder)
            .map_err(|source| self.failure(&format!("cannot create the folder: {source}")))?;
        let serialised = serde_json::to_vec_pretty(&StoredSecrets {
            version: FILE_VERSION,
            secrets,
        })
        .map_err(|_| self.failure("cannot encode the file"))?;
        let counter = TEMPORARY_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
        let mut temporary_name = self.path.as_os_str().to_owned();
        temporary_name.push(format!(".{}.{counter}.tmp", std::process::id()));
        let temporary = PathBuf::from(temporary_name);
        Self::write_private(&temporary, &serialised)
            .map_err(|source| self.failure(&format!("cannot write the file: {source}")))?;
        if let Err(source) = Self::replace(&temporary, &self.path) {
            // Best effort: the replacement error is the one worth reporting.
            let _ = std::fs::remove_file(&temporary);
            return Err(self.failure(&format!("cannot replace the file: {source}")));
        }
        Ok(())
    }

    /// Creates `path` owner-only on Unix and writes `content` into it.
    fn write_private(path: &Path, content: &[u8]) -> std::io::Result<()> {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(path)?;
        file.write_all(content)?;
        file.sync_all()
    }

    /// Moves `temporary` over `target`, so a reader sees the old content or
    /// the new one and never a mixture. A bounded retry rides out platforms
    /// that refuse the move while another handle is open on the target.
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

    /// Resolves the password of a persistent resource from the file, drawing
    /// and persisting a new one when the file does not know it yet.
    fn pin_persistent(&self, resource: &str, kind: &mut ResourceKind) -> Result<GeneratedPassword> {
        let mut secrets = self.load()?;
        if let Some(value) = secrets.get(resource) {
            let password = GeneratedPassword::new(value.clone());
            apply_password(kind, &password);
            return Ok(password);
        }
        let mut drawn = kind.clone();
        let password = draw_password(&mut drawn)
            .ok_or_else(|| self.failure("this resource has no generated password"))?;
        secrets.insert(resource.to_owned(), password.expose().to_owned());
        self.store(secrets)?;
        apply_password(kind, &password);
        Ok(password)
    }
}

impl GeneratedSecretStore for FileGeneratedSecretStore {
    fn pin(
        &self,
        project: &str,
        resource: &str,
        kind: &mut ResourceKind,
        is_data_persistent: bool,
    ) -> Result<()> {
        if !needs_generated_password(kind) {
            return Ok(());
        }
        let key = (project.to_owned(), resource.to_owned());
        let mut remembered = lock_remembered(&self.remembered);
        if let Some(password) = remembered.get(&key) {
            apply_password(kind, password);
            return Ok(());
        }
        let password = if is_data_persistent {
            self.pin_persistent(resource, kind)?
        } else {
            match draw_password(kind) {
                Some(password) => password,
                None => return Ok(()),
            }
        };
        remembered.insert(key, password);
        Ok(())
    }
}
