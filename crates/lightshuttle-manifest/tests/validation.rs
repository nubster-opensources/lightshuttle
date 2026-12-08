//! Validation tests: confirm that invalid manifests are rejected with
//! the expected error variant.

use lightshuttle_manifest::{Manifest, ManifestError};

const CYCLE: &str = include_str!("fixtures/invalid/cycle.yml");

#[test]
fn rejects_cycle_in_dependency_graph() {
    let err = Manifest::parse(CYCLE).expect_err("cycle should be rejected");
    assert!(matches!(err, ManifestError::Cycle(_)), "got: {err:?}");
}

#[test]
fn rejects_a_resource_declared_twice() {
    let yaml = r"
project:
  name: app
resources:
  web:
    container:
      image: alpine
  web:
    container:
      image: busybox
";
    let err = Manifest::parse(yaml).expect_err("a resource declared twice must be refused");
    assert!(
        format!("{err:?}").contains("duplicate resource `web`"),
        "got: {err:?}"
    );
}

#[test]
fn rejects_resource_name_starting_with_digit() {
    let yaml = r"
project:
  name: app
resources:
  1bad:
    container:
      image: alpine
";
    let err = Manifest::parse(yaml).expect_err("bad name should be rejected");
    assert!(
        matches!(err, ManifestError::InvalidName { .. }),
        "got: {err:?}"
    );
}

#[test]
fn rejects_unknown_resource_kind() {
    let yaml = r"
project:
  name: app
resources:
  foo:
    unknown_kind:
      ignored: true
";
    let err = Manifest::parse(yaml).expect_err("unknown kind should be rejected");
    assert!(matches!(err, ManifestError::Yaml(_)), "got: {err:?}");
}

#[test]
fn rejects_unknown_dependency() {
    let yaml = r"
project:
  name: app
resources:
  foo:
    container:
      image: alpine
      depends_on: [bar]
";
    let err = Manifest::parse(yaml).expect_err("unknown dep should be rejected");
    assert!(
        matches!(err, ManifestError::UnknownResource(_)),
        "got: {err:?}"
    );
}

#[test]
fn rejects_unknown_resource_reference_in_interpolation() {
    let yaml = r"
project:
  name: app
resources:
  app:
    container:
      image: alpine
      env:
        URL: ${resources.missing.url}
";
    let err = Manifest::parse(yaml).expect_err("missing ref should be rejected");
    assert!(
        matches!(err, ManifestError::UnknownResource(_)),
        "got: {err:?}"
    );
}

#[test]
fn rejects_invalid_database_name() {
    let yaml = r"
project:
  name: app
resources:
  db:
    postgres:
      database: '123bad'
";
    let err = Manifest::parse(yaml).expect_err("bad database name should be rejected");
    assert!(
        matches!(err, ManifestError::InvalidName { .. }),
        "got: {err:?}"
    );
}

#[test]
fn rejects_invalid_duration_in_healthcheck() {
    let yaml = r#"
project:
  name: app
resources:
  app:
    container:
      image: alpine
      healthcheck:
        test: ["CMD", "true"]
        interval: "not-a-duration"
"#;
    let err = Manifest::parse(yaml).expect_err("bad duration should be rejected");
    assert!(
        matches!(err, ManifestError::InvalidDuration(_)),
        "got: {err:?}"
    );
}

#[test]
fn rejects_overly_long_database_name() {
    let long = "a".repeat(64);
    let yaml = format!(
        "
project:
  name: app
resources:
  db:
    postgres:
      database: '{long}'
"
    );
    let err = Manifest::parse(&yaml).expect_err("64 byte database name should be rejected");
    assert!(
        matches!(err, ManifestError::InvalidName { .. }),
        "got: {err:?}"
    );
}

#[test]
fn rejects_unknown_reference_in_command() {
    let yaml = r"
project:
  name: app
resources:
  app:
    container:
      image: alpine
      command: ${resources.missing.url}
";
    let err = Manifest::parse(yaml).expect_err("missing ref in command should be rejected");
    assert!(
        matches!(err, ManifestError::UnknownResource(_)),
        "got: {err:?}"
    );
}

#[test]
fn rejects_unknown_reference_in_healthcheck() {
    let yaml = r#"
project:
  name: app
resources:
  app:
    container:
      image: alpine
      healthcheck:
        test: ["CMD-SHELL", "check ${resources.missing.host}"]
        interval: "5s"
"#;
    let err = Manifest::parse(yaml).expect_err("missing ref in healthcheck should be rejected");
    assert!(
        matches!(err, ManifestError::UnknownResource(_)),
        "got: {err:?}"
    );
}

#[test]
fn rejects_interpolation_cycle_between_resources() {
    let yaml = r#"
project:
  name: app
resources:
  a:
    container:
      image: alpine
      env:
        X: "${resources.b.host}"
  b:
    container:
      image: alpine
      env:
        Y: "${resources.a.host}"
"#;
    let err = Manifest::parse(yaml).expect_err("interpolation cycle should be rejected");
    assert!(matches!(err, ManifestError::Cycle(_)), "got: {err:?}");
}

#[test]
fn empty_entrypoint_is_rejected() {
    let yaml = r"
project:
  name: app
resources:
  svc:
    dockerfile:
      context: .
      entrypoint: []
";
    let err = Manifest::parse(yaml).expect_err("empty entrypoint must be rejected");
    let message = err.to_string();
    assert!(
        message.contains("svc") && message.contains("entrypoint"),
        "the message must name the resource and the field, got: {message}"
    );
}

#[test]
fn blank_string_entrypoint_is_rejected() {
    let yaml = r#"
project:
  name: app
resources:
  svc:
    dockerfile:
      context: .
      entrypoint: "   "
"#;
    let err = Manifest::parse(yaml).expect_err("blank string entrypoint must be rejected");
    assert!(
        matches!(err, ManifestError::EmptyEntrypoint { .. }),
        "got: {err:?}"
    );
}

fn entrypoint_command_manifest(kind: &str, entrypoint: &str, command: &str) -> String {
    let mut lines = vec![
        "project:".to_owned(),
        "  name: app".to_owned(),
        "resources:".to_owned(),
        "  svc:".to_owned(),
        format!("    {kind}:"),
    ];
    lines.push(if kind == "dockerfile" {
        "      context: .".to_owned()
    } else {
        "      image: alpine".to_owned()
    });
    if !entrypoint.is_empty() {
        lines.push(format!("      entrypoint: {entrypoint}"));
    }
    if !command.is_empty() {
        lines.push(format!("      command: {command}"));
    }
    lines.join(
        "
",
    )
}

#[test]
fn string_entrypoint_with_list_command_is_rejected_on_a_container() {
    let yaml = entrypoint_command_manifest("container", "\"python app.py\"", "[\"x\"]");
    let err = Manifest::parse(&yaml).expect_err("string entrypoint plus command must be rejected");
    assert!(
        matches!(&err, ManifestError::EntrypointStringWithCommand { resource } if resource == "svc"),
        "got: {err:?}"
    );
    let message = err.to_string();
    assert!(
        message.contains("svc") && message.contains("list"),
        "the message must name the resource and suggest the list form, got: {message}"
    );
}

#[test]
fn string_entrypoint_with_list_command_is_rejected_on_a_dockerfile() {
    let yaml = entrypoint_command_manifest("dockerfile", "\"python app.py\"", "[\"x\"]");
    let err = Manifest::parse(&yaml).expect_err("string entrypoint plus command must be rejected");
    assert!(
        matches!(err, ManifestError::EntrypointStringWithCommand { .. }),
        "got: {err:?}"
    );
}

#[test]
fn string_entrypoint_with_string_command_is_rejected() {
    let yaml = entrypoint_command_manifest("container", "\"python app.py\"", "\"--verbose\"");
    let err = Manifest::parse(&yaml).expect_err("two shell-form strings must be rejected");
    assert!(
        matches!(err, ManifestError::EntrypointStringWithCommand { .. }),
        "got: {err:?}"
    );
}

#[test]
fn list_entrypoint_with_command_is_accepted() {
    for kind in ["container", "dockerfile"] {
        let yaml = entrypoint_command_manifest(kind, "[\"sh\", \"-c\"]", "[\"echo hi\"]");
        Manifest::parse(&yaml).expect("list entrypoint plus command must pass");
        let yaml = entrypoint_command_manifest(kind, "[\"app\"]", "\"--verbose\"");
        Manifest::parse(&yaml).expect("list entrypoint plus string command must pass");
    }
}

#[test]
fn string_entrypoint_without_command_is_accepted() {
    for kind in ["container", "dockerfile"] {
        let yaml = entrypoint_command_manifest(kind, "\"python app.py\"", "");
        Manifest::parse(&yaml).expect("string entrypoint alone must pass");
    }
}

#[test]
fn string_entrypoint_with_empty_list_command_is_accepted() {
    let yaml = entrypoint_command_manifest("container", "\"python app.py\"", "[]");
    Manifest::parse(&yaml).expect("an empty command list is dropped, so nothing is swallowed");
}

#[test]
fn command_without_entrypoint_is_accepted() {
    for kind in ["container", "dockerfile"] {
        let yaml = entrypoint_command_manifest(kind, "", "\"python app.py\"");
        Manifest::parse(&yaml).expect("command alone must pass");
    }
}

#[test]
fn accepts_omitted_lightshuttle_discriminator() {
    let yaml = r"
project:
  name: app
resources:
  app:
    container:
      image: alpine
";
    let manifest = Manifest::parse(yaml).expect("missing discriminator should default to v0");
    assert!(manifest.lightshuttle.is_none());
}

#[test]
fn rejects_a_key_declared_as_plain_and_secret_env() {
    let yaml = r"
project:
  name: app
resources:
  api:
    container:
      image: alpine
      env:
        DATABASE_URL: public
      secrets:
        DATABASE_URL: private
";
    let err = Manifest::parse(yaml).expect_err("duplicate env classification must fail");
    assert!(
        matches!(err, ManifestError::DuplicateEnvironmentKey { .. }),
        "got: {err:?}"
    );
}

fn api_and_job(api_start: &str, job_start: &str, api_extra: &str) -> String {
    format!(
        r"
project:
  name: app
resources:
  job:
    container:
      image: alpine
      start: {job_start}
  api:
    container:
      image: alpine
      start: {api_start}
{api_extra}"
    )
}

#[test]
fn automatic_depending_on_manual_is_refused() {
    let yaml = api_and_job("automatic", "manual", "      depends_on: [job]\n");
    let err = Manifest::parse(&yaml).expect_err("automatic -> manual must be refused");
    assert!(
        matches!(
            &err,
            ManifestError::AutomaticDependsOnManual { resource, dependency }
                if resource == "api" && dependency == "job"
        ),
        "got: {err:?}"
    );
    let message = err.to_string();
    assert!(
        message.contains("`api`") && message.contains("`job`") && message.contains("start: manual"),
        "the message must name both resources and the fix, got: {message}"
    );
}

#[test]
fn automatic_depending_on_manual_through_placeholder_is_refused() {
    let yaml = r#"
project:
  name: app
resources:
  job:
    process:
      command: [node, job.js]
      start: manual
      port: 7000
  api:
    container:
      image: alpine
      env:
        JOB_HOST: "${resources.job.host}"
"#;
    let err = Manifest::parse(yaml)
        .expect_err("an implicit automatic -> manual dependency must be refused");
    assert!(
        matches!(
            &err,
            ManifestError::AutomaticDependsOnManual { resource, dependency }
                if resource == "api" && dependency == "job"
        ),
        "got: {err:?}"
    );
}

#[test]
fn manual_depending_on_automatic_is_accepted() {
    let yaml = api_and_job("manual", "automatic", "      depends_on: [job]\n");
    Manifest::parse(&yaml).expect("manual -> automatic is the normal on-demand shape");
}

#[test]
fn manual_chain_is_accepted() {
    let yaml = r"
project:
  name: app
resources:
  base:
    postgres: {}
  first:
    container:
      image: alpine
      start: manual
      depends_on: [base]
  second:
    container:
      image: alpine
      start: manual
      depends_on: [first]
";
    Manifest::parse(yaml).expect("a chain of manual resources over an automatic one is valid");
}
