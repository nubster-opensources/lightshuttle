//! Integration tests for `lightshuttle secrets`.

use std::io::Write;

use assert_cmd::Command;
use predicates::prelude::*;
use tempfile::NamedTempFile;

fn write_temp_manifest(content: &str) -> NamedTempFile {
    let mut file = tempfile::Builder::new()
        .suffix(".yml")
        .tempfile()
        .expect("temp file");
    file.write_all(content.as_bytes()).expect("write manifest");
    file
}

fn write_temp_env(content: &str) -> NamedTempFile {
    let mut file = tempfile::Builder::new()
        .suffix(".env")
        .tempfile()
        .expect("temp env file");
    file.write_all(content.as_bytes()).expect("write env file");
    file
}

/// No `${env.*}` references anywhere in the manifest.
const MANIFEST_NO_REFS: &str = r#"
project:
  name: app
resources:
  db:
    postgres:
      version: "16"
"#;

/// Single required variable, in a real interpolation site (`env`).
const MANIFEST_REQUIRED_VAR: &str = r#"
project:
  name: app
resources:
  app:
    container:
      image: myapp:latest
      env:
        API_TOKEN: "${env.API_TOKEN}"
"#;

/// Single optional variable with a fallback.
const MANIFEST_OPTIONAL_VAR: &str = r#"
project:
  name: app
resources:
  app:
    container:
      image: myapp:latest
      env:
        LOG_LEVEL: "${env.LOG_LEVEL:-info}"
"#;

/// Mixed: one required (`API_TOKEN`) and one optional (`LOG_LEVEL:-info`).
const MANIFEST_MIXED_VARS: &str = r#"
project:
  name: app
resources:
  app:
    container:
      image: myapp:latest
      env:
        API_TOKEN: "${env.API_TOKEN}"
        LOG_LEVEL: "${env.LOG_LEVEL:-info}"
"#;

/// A reference in an image tag: an interpolated site, so `secrets check` must
/// report it (#452).
const MANIFEST_IMAGE_REF: &str = r#"
project:
  name: app
resources:
  app:
    container:
      image: "myapp:${env.APP_VERSION}"
"#;

/// One `${env.*}` reference in each of five interpolated fields, the
/// reproduction of #452.
const MANIFEST_EVERY_FIELD: &str = r#"
project:
  name: app
resources:
  app:
    container:
      image: "app:${env.ZZ_TAG}"
      working_dir: "${env.ZZ_WD}"
      entrypoint: ["${env.ZZ_ENTRY}"]
      healthcheck:
        test: ["CMD", "${env.ZZ_HC}"]
      env:
        X: "${env.ZZ_ENVVAR}"
"#;

// ── No references ────────────────────────────────────────────────────────────

#[test]
fn secrets_check_no_refs_succeeds() {
    let manifest = write_temp_manifest(MANIFEST_NO_REFS);
    let empty = write_temp_env("");
    Command::cargo_bin("lightshuttle")
        .unwrap()
        .arg("--file")
        .arg(manifest.path())
        .args(["secrets", "check", "--env-file"])
        .arg(empty.path())
        .assert()
        .success()
        .stdout(predicate::str::contains("no `${env.*}` references found"));
}

// ── Scope: every interpolated field is checked (#452) ────────────────────────

#[test]
fn secrets_check_reports_references_in_image_tag() {
    let manifest = write_temp_manifest(MANIFEST_IMAGE_REF);
    let empty = write_temp_env("");
    Command::cargo_bin("lightshuttle")
        .unwrap()
        .env_remove("APP_VERSION")
        .arg("--file")
        .arg(manifest.path())
        .args(["secrets", "check", "--env-file"])
        .arg(empty.path())
        .assert()
        .failure()
        .code(1)
        .stdout(predicate::str::contains("APP_VERSION"))
        .stdout(predicate::str::contains("missing"));
}

#[test]
fn secrets_check_reports_references_in_every_interpolated_field() {
    let manifest = write_temp_manifest(MANIFEST_EVERY_FIELD);
    let empty = write_temp_env("");
    let mut command = Command::cargo_bin("lightshuttle").unwrap();
    for name in ["ZZ_TAG", "ZZ_WD", "ZZ_ENTRY", "ZZ_HC", "ZZ_ENVVAR"] {
        command.env_remove(name);
    }
    let mut assertion = command
        .arg("--file")
        .arg(manifest.path())
        .args(["secrets", "check", "--env-file"])
        .arg(empty.path())
        .assert()
        .failure()
        .code(1);
    for name in ["ZZ_TAG", "ZZ_WD", "ZZ_ENTRY", "ZZ_HC", "ZZ_ENVVAR"] {
        assertion = assertion.stdout(predicate::str::contains(name));
    }
}

// ── Required variable ────────────────────────────────────────────────────────

#[test]
fn secrets_check_required_var_missing_fails() {
    let manifest = write_temp_manifest(MANIFEST_REQUIRED_VAR);
    let empty = write_temp_env("");
    Command::cargo_bin("lightshuttle")
        .unwrap()
        .env_remove("API_TOKEN")
        .arg("--file")
        .arg(manifest.path())
        .args(["secrets", "check", "--env-file"])
        .arg(empty.path())
        .assert()
        .failure()
        .code(1)
        .stdout(predicate::str::contains("missing"));
}

#[test]
fn secrets_check_required_var_set_via_env_file_succeeds() {
    let manifest = write_temp_manifest(MANIFEST_REQUIRED_VAR);
    let env_file = write_temp_env("API_TOKEN=s3cr3t\n");
    Command::cargo_bin("lightshuttle")
        .unwrap()
        .arg("--file")
        .arg(manifest.path())
        .args(["secrets", "check", "--env-file"])
        .arg(env_file.path())
        .assert()
        .success()
        .stdout(predicate::str::contains("set (.env)"))
        .stdout(predicate::str::contains("all required secrets are set"));
}

// ── Source distinction: resolution from the process environment (F1) ─────────

#[test]
fn secrets_check_resolves_required_var_from_process_env() {
    let manifest = write_temp_manifest(MANIFEST_REQUIRED_VAR);
    // Not in the .env file, but present in the ambient environment: `up`
    // would resolve it, so `secrets check` must report it set, not missing.
    let empty = write_temp_env("");
    Command::cargo_bin("lightshuttle")
        .unwrap()
        .env("API_TOKEN", "from-shell")
        .arg("--file")
        .arg(manifest.path())
        .args(["secrets", "check", "--env-file"])
        .arg(empty.path())
        .assert()
        .success()
        .stdout(predicate::str::contains("set (env)"));
}

// ── Empty value counts as unset (regression for F2) ──────────────────────────

#[test]
fn secrets_check_empty_value_is_missing() {
    let manifest = write_temp_manifest(MANIFEST_REQUIRED_VAR);
    // An empty value overrides the ambient environment and is treated as
    // unset by the interpolator, so the required var must be reported missing.
    let env_file = write_temp_env("API_TOKEN=\n");
    Command::cargo_bin("lightshuttle")
        .unwrap()
        .arg("--file")
        .arg(manifest.path())
        .args(["secrets", "check", "--env-file"])
        .arg(env_file.path())
        .assert()
        .failure()
        .code(1)
        .stdout(predicate::str::contains("missing"));
}

// ── Optional variable ────────────────────────────────────────────────────────

#[test]
fn secrets_check_optional_var_shows_default_without_env() {
    let manifest = write_temp_manifest(MANIFEST_OPTIONAL_VAR);
    let empty = write_temp_env("");
    Command::cargo_bin("lightshuttle")
        .unwrap()
        .env_remove("LOG_LEVEL")
        .arg("--file")
        .arg(manifest.path())
        .args(["secrets", "check", "--env-file"])
        .arg(empty.path())
        .assert()
        .success()
        .stdout(predicate::str::contains("default"));
}

#[test]
fn secrets_check_optional_var_set_shows_set() {
    let manifest = write_temp_manifest(MANIFEST_OPTIONAL_VAR);
    let env_file = write_temp_env("LOG_LEVEL=debug\n");
    Command::cargo_bin("lightshuttle")
        .unwrap()
        .arg("--file")
        .arg(manifest.path())
        .args(["secrets", "check", "--env-file"])
        .arg(env_file.path())
        .assert()
        .success()
        .stdout(predicate::str::contains("set (.env)"));
}

// ── Mixed variables ──────────────────────────────────────────────────────────

#[test]
fn secrets_check_mixed_fails_when_required_var_absent() {
    let manifest = write_temp_manifest(MANIFEST_MIXED_VARS);
    // Provide only the optional var; the required one stays missing.
    let env_file = write_temp_env("LOG_LEVEL=debug\n");
    Command::cargo_bin("lightshuttle")
        .unwrap()
        .env_remove("API_TOKEN")
        .arg("--file")
        .arg(manifest.path())
        .args(["secrets", "check", "--env-file"])
        .arg(env_file.path())
        .assert()
        .failure()
        .code(1)
        .stdout(predicate::str::contains("missing"))
        .stdout(predicate::str::contains("set (.env)"));
}

#[test]
fn secrets_check_mixed_succeeds_when_all_vars_provided() {
    let manifest = write_temp_manifest(MANIFEST_MIXED_VARS);
    let env_file = write_temp_env("API_TOKEN=s3cr3t\nLOG_LEVEL=debug\n");
    Command::cargo_bin("lightshuttle")
        .unwrap()
        .arg("--file")
        .arg(manifest.path())
        .args(["secrets", "check", "--env-file"])
        .arg(env_file.path())
        .assert()
        .success()
        .stdout(predicate::str::contains("all required secrets are set"));
}

// ── --env-file errors ────────────────────────────────────────────────────────

#[test]
fn secrets_check_explicit_env_file_not_found_fails() {
    let manifest = write_temp_manifest(MANIFEST_REQUIRED_VAR);
    Command::cargo_bin("lightshuttle")
        .unwrap()
        .arg("--file")
        .arg(manifest.path())
        .args(["secrets", "check", "--env-file", "/nonexistent/path.env"])
        .assert()
        .failure()
        .code(1)
        .stderr(predicate::str::contains("failed to load --env-file"));
}

// ── .env file grammar ────────────────────────────────────────────────────────

#[test]
fn secrets_check_malformed_env_file_does_not_echo_content() {
    let manifest = write_temp_manifest(MANIFEST_REQUIRED_VAR);
    let env_file = write_temp_env("KEY=\"-----BEGIN\nMIIEsecretsecret\n");
    Command::cargo_bin("lightshuttle")
        .unwrap()
        .arg("--file")
        .arg(manifest.path())
        .args(["secrets", "check", "--env-file"])
        .arg(env_file.path())
        .assert()
        .failure()
        .code(1)
        .stderr(predicate::str::contains("line 1"))
        .stderr(predicate::str::contains("unterminated"))
        .stderr(predicate::str::contains("MIIEsecretsecret").not());
}

#[test]
fn secrets_check_reads_multiline_pem_value() {
    let manifest = write_temp_manifest(MANIFEST_REQUIRED_VAR);
    let env_file = write_temp_env(
        "API_TOKEN=\"-----BEGIN PRIVATE KEY-----\nMIIEvQIBADANBgkq=\nabcd==\n-----END PRIVATE KEY-----\"\n",
    );
    Command::cargo_bin("lightshuttle")
        .unwrap()
        .arg("--file")
        .arg(manifest.path())
        .args(["secrets", "check", "--env-file"])
        .arg(env_file.path())
        .assert()
        .success()
        .stdout(predicate::str::contains("set (.env)"));
}
