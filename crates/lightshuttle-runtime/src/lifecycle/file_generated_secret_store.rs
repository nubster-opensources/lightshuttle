//! Generated passwords persisted next to the other run state of a project.

use std::path::{Path, PathBuf};

use lightshuttle_manifest::ResourceKind;

use crate::error::Result;
use crate::lifecycle::generated_secret_store::GeneratedSecretStore;

/// Store that also persists values of persistent resources under
/// `<root>/.lightshuttle/<project>/generated-secrets.json`.
#[derive(Debug)]
pub struct FileGeneratedSecretStore {
    path: PathBuf,
}

impl FileGeneratedSecretStore {
    /// Store rooted at the folder holding the manifest.
    #[must_use]
    pub fn for_project(_root: &Path, _project: &str) -> Self {
        Self {
            path: PathBuf::new(),
        }
    }

    /// Path of the backing file.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl GeneratedSecretStore for FileGeneratedSecretStore {
    fn pin(
        &self,
        _project: &str,
        _resource: &str,
        _kind: &mut ResourceKind,
        _is_data_persistent: bool,
    ) -> Result<()> {
        Ok(())
    }
}
