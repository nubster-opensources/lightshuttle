//! Removal of the managed volumes of a project, reporting partial progress.

use crate::error::{Result, RuntimeError};
use crate::managed_volume::ManagedVolume;

/// Outcome of discarding the managed volumes of a project: what was removed,
/// and the first failure if any.
#[derive(Debug)]
pub struct DiscardedVolumes {
    /// Volumes removed before any failure, in removal order.
    pub removed: Vec<ManagedVolume>,
    /// The first removal failure, when one happened.
    pub failure: Option<RuntimeError>,
}

/// The daemon operations discarding needs, so that it can be tested without
/// a daemon.
#[allow(dead_code)]
pub(crate) trait VolumeStore {
    /// Lists the managed volumes of `project`.
    async fn list_managed_volumes(&self, project: &str) -> Result<Vec<ManagedVolume>>;

    /// Removes one volume. An absent volume is `Ok`.
    async fn remove_volume(&self, name: &str) -> Result<()>;
}

/// Removes every managed volume of `project` it can, keeping going past a
/// failure and reporting both what was removed and the first failure.
#[cfg_attr(not(test), allow(dead_code))]
#[allow(clippy::unused_async)]
pub(crate) async fn discard_volumes(store: &impl VolumeStore, project: &str) -> DiscardedVolumes {
    let _ = (store, project);
    DiscardedVolumes {
        removed: Vec::new(),
        failure: None,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::{VolumeStore, discard_volumes};
    use crate::error::{Result, RuntimeError};
    use crate::managed_volume::ManagedVolume;

    #[allow(dead_code)]
    struct FakeStore {
        volumes: Vec<ManagedVolume>,
        failing: &'static str,
        attempted: Mutex<Vec<String>>,
    }

    impl VolumeStore for FakeStore {
        async fn list_managed_volumes(&self, _project: &str) -> Result<Vec<ManagedVolume>> {
            Ok(self.volumes.clone())
        }

        async fn remove_volume(&self, name: &str) -> Result<()> {
            self.attempted
                .lock()
                .expect("attempts lock")
                .push(name.to_owned());
            if name == self.failing {
                return Err(RuntimeError::RemoveVolume {
                    name: name.to_owned(),
                    source: bollard::errors::Error::DockerResponseServerError {
                        status_code: 500,
                        message: "refused".to_owned(),
                    },
                });
            }
            Ok(())
        }
    }

    fn volume(resource: &str) -> ManagedVolume {
        ManagedVolume {
            name: lightshuttle_spec::managed_volume_name("shop", resource),
            project: "shop".to_owned(),
            resource: resource.to_owned(),
        }
    }

    #[tokio::test]
    async fn discard_reports_and_erases_what_it_removed_before_a_failure() {
        let store = FakeStore {
            volumes: vec![volume("db"), volume("cache")],
            failing: "lightshuttle.shop.cache.data",
            attempted: Mutex::new(Vec::new()),
        };

        let outcome = discard_volumes(&store, "shop").await;

        assert_eq!(outcome.removed, vec![volume("db")]);
        assert!(
            matches!(
                outcome.failure,
                Some(RuntimeError::RemoveVolume { ref name, .. })
                    if name == "lightshuttle.shop.cache.data"
            ),
            "got {:?}",
            outcome.failure
        );
    }
}
