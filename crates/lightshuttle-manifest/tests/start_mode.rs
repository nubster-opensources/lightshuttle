//! The `start` field: when `lightshuttle up` starts a resource.

use lightshuttle_manifest::{Manifest, ResourceKind, StartMode};

const MANUAL_JOB: &str = r"
project:
  name: app
resources:
  job:
    container:
      image: alpine
      start: manual
";

#[test]
fn start_defaults_to_automatic_and_is_not_serialized() {
    let yaml = r"
project:
  name: app
resources:
  web:
    container:
      image: alpine
  built:
    dockerfile:
      context: .
  worker:
    process:
      command: [node, worker.js]
";
    let manifest = Manifest::parse(yaml).expect("manifest parses");
    for name in ["web", "built", "worker"] {
        let kind = manifest.resources.get(name).expect("resource exists");
        assert_eq!(kind.start_mode(), StartMode::Automatic, "{name}");
    }
    let rendered = manifest.to_yaml().expect("to_yaml succeeds");
    assert!(
        !rendered.contains("start:"),
        "the default mode must not be written back, got:\n{rendered}"
    );
}

#[test]
fn start_manual_round_trips() {
    let yaml = r"
project:
  name: app
resources:
  web:
    container:
      image: alpine
      start: manual
  built:
    dockerfile:
      context: .
      start: manual
  worker:
    process:
      command: [node, worker.js]
      start: manual
";
    let original = Manifest::parse(yaml).expect("manifest parses");
    for name in ["web", "built", "worker"] {
        let kind = original.resources.get(name).expect("resource exists");
        assert_eq!(kind.start_mode(), StartMode::Manual, "{name}");
    }
    let rendered = original.to_yaml().expect("to_yaml succeeds");
    assert_eq!(
        rendered.matches("start: manual").count(),
        3,
        "each manual resource keeps its mode, got:\n{rendered}"
    );
    let reparsed = Manifest::parse(&rendered).expect("re-parse succeeds");
    assert_eq!(original, reparsed);
}

#[test]
fn start_rejects_unknown_value() {
    let yaml = MANUAL_JOB.replace("manual", "lazy");
    let err = Manifest::parse(&yaml).expect_err("an unknown start value must be refused");
    assert!(
        format!("{err:?}").contains("lazy"),
        "the error must show the offending value, got: {err:?}"
    );
}

#[test]
fn start_is_refused_on_postgres_and_redis() {
    for (name, body) in [
        ("db", "postgres:\n      start: manual"),
        ("cache", "redis:\n      start: manual"),
    ] {
        let yaml = format!("project:\n  name: app\nresources:\n  {name}:\n    {body}\n");
        let err = Manifest::parse(&yaml)
            .expect_err("start must be refused on a managed postgres or redis");
        assert!(
            format!("{err:?}").contains("start"),
            "the error must name the field for {name}, got: {err:?}"
        );
    }
}

#[test]
fn managed_kinds_always_start_automatically() {
    let manifest = Manifest::parse(
        "project:\n  name: app\nresources:\n  db:\n    postgres: {}\n  cache:\n    redis: {}\n",
    )
    .expect("manifest parses");
    for kind in manifest.resources.values() {
        assert!(matches!(
            kind,
            ResourceKind::Postgres(_) | ResourceKind::Redis(_)
        ));
        assert_eq!(kind.start_mode(), StartMode::Automatic);
    }
}
