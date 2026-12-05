//! Secrets the runtime draws itself, pinned once per run.

use crate::spec::generate_random_password;
use lightshuttle_manifest::ResourceKind;

/// Pin every secret that lowering would otherwise draw at random.
///
/// A `postgres` resource without a `password` gets a random one each time it
/// is lowered. Lowering happens once for the database container and again for
/// every consumer rendering its outputs, so without this step a dependent
/// would read a password the database never saw. Calling this function once
/// per run, before the first lowering, makes the database and every consumer
/// of that run read the same value. A declared password is kept, and every
/// other kind is left untouched.
pub fn pin_generated_secrets(kind: &mut ResourceKind) {
    if let ResourceKind::Postgres(config) = kind
        && config.password.is_none()
    {
        config.password = Some(generate_random_password());
    }
}

#[cfg(test)]
mod tests {
    use super::pin_generated_secrets;
    use lightshuttle_manifest::{ContainerConfig, PostgresConfig, RedisConfig, ResourceKind};

    #[test]
    fn missing_postgres_password_is_pinned() {
        let mut kind = ResourceKind::Postgres(PostgresConfig::default());

        pin_generated_secrets(&mut kind);

        let ResourceKind::Postgres(config) = kind else {
            panic!("the kind must stay postgres");
        };
        let password = config.password.expect("a password must be pinned");
        assert_eq!(password.len(), 24);
    }

    #[test]
    fn declared_postgres_password_is_kept() {
        let config = PostgresConfig {
            password: Some("declared-by-the-author".to_owned()),
            ..PostgresConfig::default()
        };
        let mut kind = ResourceKind::Postgres(config);

        pin_generated_secrets(&mut kind);

        let ResourceKind::Postgres(config) = kind else {
            panic!("the kind must stay postgres");
        };
        assert_eq!(config.password.as_deref(), Some("declared-by-the-author"));
    }

    #[test]
    fn other_kinds_are_left_untouched() {
        let mut redis = ResourceKind::Redis(RedisConfig::default());
        pin_generated_secrets(&mut redis);
        let ResourceKind::Redis(config) = &redis else {
            panic!("the kind must stay redis");
        };
        assert!(config.password.is_none());

        let container = ResourceKind::Container(ContainerConfig::new("alpine".to_owned()));
        let mut pinned = container.clone();
        pin_generated_secrets(&mut pinned);
        assert!(pinned == container);
    }
}
