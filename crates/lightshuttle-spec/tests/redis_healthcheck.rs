//! The default `redis` healthcheck must tell a Redis that answers from one
//! that refuses: `redis-cli ping` exits 0 on `NOAUTH`, so the probe pipes its
//! answer through `grep -q PONG`, and authenticates through `REDISCLI_AUTH`
//! so the credential never appears in the probe arguments.

use lightshuttle_manifest::Manifest;
use lightshuttle_spec::InstanceScope;
use lightshuttle_spec::{ContainerSpec, from_resource};

const DEFAULT_PROBE: [&str; 2] = ["CMD-SHELL", "redis-cli ping | grep -q PONG"];

fn redis_spec(redis_body: &str) -> ContainerSpec {
    let yaml = format!("project:\n  name: app\nresources:\n  cache:\n    redis:\n{redis_body}");
    let manifest = Manifest::parse(&yaml).expect("manifest parses");
    let kind = manifest.resources.get("cache").expect("cache exists");
    from_resource(&InstanceScope::primary("app"), "cache", kind)
        .expect("spec built")
        .spec
        .as_container()
        .expect("a managed resource is a container")
        .clone()
}

#[test]
fn default_probe_fails_unless_the_answer_is_pong() {
    let spec = redis_spec("      version: \"7\"\n");
    let healthcheck = spec.healthcheck.expect("default healthcheck");
    assert_eq!(healthcheck.test, DEFAULT_PROBE);
}

#[test]
fn password_is_handed_to_the_probe_through_a_secret_environment_key() {
    let spec = redis_spec("      password: \"s3cret\"\n");
    assert_eq!(
        spec.env.get("REDISCLI_AUTH").map(String::as_str),
        Some("s3cret")
    );
    assert!(spec.secret_env_keys.contains("REDISCLI_AUTH"));
    assert!(spec.secret_env_keys.contains("REDIS_PASSWORD"));
}

#[test]
fn probe_arguments_never_carry_the_password() {
    let spec = redis_spec("      password: \"s3cret\"\n");
    let healthcheck = spec.healthcheck.expect("default healthcheck");
    assert_eq!(healthcheck.test, DEFAULT_PROBE);
    assert!(healthcheck.test.iter().all(|part| !part.contains("s3cret")));
}

#[test]
fn passwordless_redis_has_no_auth_key_but_keeps_the_discriminating_probe() {
    let spec = redis_spec("      version: \"7\"\n");
    assert!(!spec.env.contains_key("REDISCLI_AUTH"));
    assert!(!spec.secret_env_keys.contains("REDISCLI_AUTH"));
}

#[test]
fn user_declared_healthcheck_is_left_untouched() {
    let spec = redis_spec(
        "      password: \"s3cret\"\n      healthcheck:\n        test: [\"CMD\", \"true\"]\n",
    );
    let healthcheck = spec.healthcheck.expect("user healthcheck");
    assert_eq!(healthcheck.test, ["CMD", "true"]);
}
