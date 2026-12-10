//! Memory of the passwords the runtime generates for resources that declare none.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Mutex, MutexGuard, PoisonError};

use lightshuttle_manifest::ResourceKind;
use lightshuttle_spec::pin_generated_secrets;

use crate::error::Result;

/// A password the runtime drew for a resource, never printed.
#[derive(Clone, PartialEq, Eq)]
pub struct GeneratedPassword(String);

impl GeneratedPassword {
    /// Wrap a drawn or loaded value.
    #[must_use]
    pub fn new(value: String) -> Self {
        Self(value)
    }

    /// Borrow the secret for the one place that needs it: the resource kind.
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for GeneratedPassword {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("GeneratedPassword(<redacted>)")
    }
}

/// Remembers the passwords generated for resources that declare none.
///
/// One value per `(project, resource)`: asking twice returns the same one.
pub trait GeneratedSecretStore: Send + Sync {
    /// Pin the generated secrets of `kind`.
    ///
    /// A declared password is kept. Otherwise the remembered value is reused,
    /// or a new one is drawn and remembered. `is_data_persistent` tells the
    /// store whether the value must outlive this run.
    ///
    /// # Errors
    ///
    /// Returns [`crate::RuntimeError`] when a persisted file cannot be read or
    /// written safely. The message never contains the secret.
    fn pin(
        &self,
        project: &str,
        resource: &str,
        kind: &mut ResourceKind,
        is_data_persistent: bool,
    ) -> Result<()>;
}

/// Whether `kind` is a resource whose password the runtime has to generate.
pub(super) fn needs_generated_password(kind: &ResourceKind) -> bool {
    matches!(kind, ResourceKind::Postgres(config) if config.password.is_none())
}

/// Write `password` into the resource kind that needs it.
pub(super) fn apply_password(kind: &mut ResourceKind, password: &GeneratedPassword) {
    if let ResourceKind::Postgres(config) = kind {
        config.password = Some(password.expose().to_owned());
    }
}

/// Draw a new password for `kind`, apply it, and return it.
pub(super) fn draw_password(kind: &mut ResourceKind) -> Option<GeneratedPassword> {
    pin_generated_secrets(kind);
    match kind {
        ResourceKind::Postgres(config) => config.password.clone().map(GeneratedPassword::new),
        _ => None,
    }
}

/// Lock `mutex`, recovering the guard when a panicking holder poisoned it:
/// the maps guarded here are always left in a consistent state.
pub(super) fn lock_remembered<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Passwords remembered for the lifetime of a store, keyed by project then resource.
pub(super) type RememberedPasswords = HashMap<(String, String), GeneratedPassword>;

/// Run-scoped store: forgets everything when the manager is dropped.
#[derive(Debug, Default)]
pub struct InMemoryGeneratedSecretStore {
    remembered: Mutex<RememberedPasswords>,
}

impl InMemoryGeneratedSecretStore {
    /// An empty store.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

impl GeneratedSecretStore for InMemoryGeneratedSecretStore {
    fn pin(
        &self,
        project: &str,
        resource: &str,
        kind: &mut ResourceKind,
        _is_data_persistent: bool,
    ) -> Result<()> {
        if !needs_generated_password(kind) {
            return Ok(());
        }
        let key = (project.to_owned(), resource.to_owned());
        let mut remembered = lock_remembered(&self.remembered);
        if let Some(password) = remembered.get(&key) {
            apply_password(kind, password);
        } else if let Some(password) = draw_password(kind) {
            remembered.insert(key, password);
        }
        Ok(())
    }
}
