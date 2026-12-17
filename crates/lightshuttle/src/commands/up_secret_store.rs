//! The generated-password store `up` installs in its lifecycle manager.

use std::path::Path;
use std::sync::Arc;

use lightshuttle_runtime::{FileGeneratedSecretStore, InstanceScope};

/// Store remembering generated passwords under the project state folder of
/// `root`, so they survive across `up` when the data does.
pub(super) fn generated_secret_store(root: &Path, project: &str) -> Arc<FileGeneratedSecretStore> {
    Arc::new(FileGeneratedSecretStore::for_instance(
        root,
        &InstanceScope::primary(project),
    ))
}

#[cfg(test)]
mod tests {
    use super::generated_secret_store;
    use std::path::Path;

    #[test]
    fn up_installs_the_file_store() {
        let root = Path::new("workspace");

        let store = generated_secret_store(root, "acme");

        assert!(
            store.path()
                == root
                    .join(".lightshuttle")
                    .join("acme")
                    .join("generated-secrets.json")
        );
    }
}
