//! Integration test: the default `redis` healthcheck against a real server.
//!
//! `redis-cli ping` prints `NOAUTH` and still exits 0, so a bare probe cannot
//! tell a serving Redis from one refusing every command (#348). The probe the
//! manifest resolves to is executed inside a real container started with
//! `--requirepass`: it must pass when it authenticates through
//! `REDISCLI_AUTH`, and fail when the server refuses it.
//!
//! Run locally with:
//! `cargo test -p lightshuttle-runtime --test redis_healthcheck -- --ignored --nocapture`

mod common;

use lightshuttle_runtime::InstanceScope;
use std::process::Command;
use std::time::Duration;

use lightshuttle_manifest::Manifest;
use lightshuttle_runtime::from_resource;

const MANIFEST: &str = r#"
project:
  name: probe
resources:
  cache:
    redis:
      version: "7"
      password: "probe-pw-1"
"#;

const READY_ATTEMPTS: u32 = 40;

struct ContainerCleanup(String);

impl Drop for ContainerCleanup {
    fn drop(&mut self) {
        let _ = Command::new("docker").args(["rm", "-f", &self.0]).output();
    }
}

fn docker(args: &[&str]) -> (bool, String) {
    let output = Command::new("docker")
        .args(args)
        .output()
        .expect("docker CLI is available");
    (
        output.status.success(),
        String::from_utf8_lossy(&output.stdout).trim().to_owned(),
    )
}

/// Runs the resolved probe inside `container`, with `auth` as `REDISCLI_AUTH`.
fn probe_passes(container: &str, probe: &[String], auth: &str) -> bool {
    let (shell, script) = match probe {
        [kind, script] if kind == "CMD-SHELL" => ("sh", script.as_str()),
        other => panic!("expected a CMD-SHELL probe, got {other:?}"),
    };
    let auth_env = format!("REDISCLI_AUTH={auth}");
    docker(&["exec", "-e", &auth_env, container, shell, "-c", script]).0
}

#[test]
#[ignore = "requires a running Docker daemon"]
fn default_probe_passes_when_authenticated_and_fails_when_refused() {
    if !common::docker_available() {
        eprintln!("skipping: docker not available");
        return;
    }

    let manifest = Manifest::parse(MANIFEST).expect("manifest parses");
    let kind = manifest.resources.get("cache").expect("cache exists");
    let resolved =
        from_resource(&InstanceScope::primary("probe"), "cache", kind).expect("spec built");
    let spec = resolved.spec.as_container().expect("a container");
    let probe = spec
        .healthcheck
        .as_ref()
        .expect("default probe")
        .test
        .clone();
    let password = spec.env.get("REDIS_PASSWORD").expect("password in env");
    let injected_auth = spec.env.get("REDISCLI_AUTH").expect("auth in env");
    assert_eq!(password, injected_auth);

    let name = format!("ls-it-redis-probe-{}", std::process::id());
    let (started, id) = docker(&[
        "run",
        "-d",
        "--name",
        &name,
        "redis:7-alpine",
        "redis-server",
        "--requirepass",
        password,
    ]);
    assert!(started, "redis container must start");
    let _cleanup = ContainerCleanup(id);

    let mut healthy = false;
    for _ in 0..READY_ATTEMPTS {
        if probe_passes(&name, &probe, injected_auth) {
            healthy = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    assert!(healthy, "authenticated probe must pass on a serving redis");

    assert!(
        !probe_passes(&name, &probe, "wrong-password"),
        "probe must fail when the server refuses the credential"
    );
    assert!(
        !probe_passes(&name, &probe, ""),
        "probe must fail when no credential is supplied (NOAUTH)"
    );
}
