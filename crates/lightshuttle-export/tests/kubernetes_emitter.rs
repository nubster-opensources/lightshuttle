//! Tests for the Kubernetes emitter.

use lightshuttle_export::{Emitter, ExportArtifacts, KubernetesEmitter, lower};
use lightshuttle_manifest::Manifest;

mod common;

const STACK: &str = r"
project:
  name: shop
export:
  kubernetes:
    namespace: prod
    replicas: 2
    resources:
      api:
        replicas: 3
resources:
  db:
    postgres:
      version: '16'
      password: devsecret
      volume: dbdata
  cache:
    redis:
      version: '7'
  api:
    container:
      image: alpine:3.20
      ports:
        - 8080:80
      env:
        LOG_LEVEL: info
        API_TOKEN: t0ken
      depends_on: [db]
";

fn artifacts(yaml: &str) -> ExportArtifacts {
    let manifest = Manifest::parse(yaml).expect("manifest parses");
    let model = lower(&manifest).expect("lowering succeeds");
    KubernetesEmitter.emit(&model).expect("emit succeeds")
}

fn file<'a>(artifacts: &'a ExportArtifacts, name: &str) -> &'a str {
    let found = artifacts
        .files
        .iter()
        .find(|f| f.path.to_str() == Some(name))
        .unwrap_or_else(|| panic!("missing file {name}"));
    found.contents.as_str()
}

#[test]
fn matches_golden_files() {
    let a = artifacts(STACK);
    assert_eq!(
        file(&a, "namespace.yaml"),
        include_str!("golden/k8s/namespace.yaml"),
        "namespace.yaml drifted from the golden file"
    );
    assert_eq!(
        file(&a, "db.yaml"),
        include_str!("golden/k8s/db.yaml"),
        "db.yaml drifted from the golden file"
    );
    assert_eq!(
        file(&a, "cache.yaml"),
        include_str!("golden/k8s/cache.yaml"),
        "cache.yaml drifted from the golden file"
    );
}

/// Validates the emitted manifests with `kubeconform`, an offline
/// schema validator. Ignored by default: it needs kubeconform on the
/// host. `kubectl --dry-run=client` is avoided because it contacts the
/// cluster API server to fetch the `OpenAPI` schema, which makes it
/// non-deterministic in CI.
#[test]
#[ignore = "requires kubeconform on the host"]
fn output_passes_kubeconform() {
    if !common::tool_available("kubeconform") {
        eprintln!("skipping: kubeconform not found on PATH");
        return;
    }

    let a = artifacts(STACK);
    for f in &a.files {
        let output = std::process::Command::new("kubeconform")
            .args(["-strict", "-summary", "-"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .and_then(|mut child| {
                use std::io::Write;
                child
                    .stdin
                    .take()
                    .expect("stdin")
                    .write_all(f.contents.as_bytes())?;
                child.wait_with_output()
            })
            .expect("kubeconform runs");
        assert!(
            output.status.success(),
            "kubeconform rejected {}:\n{}\n{}",
            f.path.display(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[test]
fn emits_namespace_and_per_resource_files() {
    let a = artifacts(STACK);
    let names: Vec<&str> = a.files.iter().filter_map(|f| f.path.to_str()).collect();
    assert!(names.contains(&"namespace.yaml"), "got {names:?}");
    assert!(names.contains(&"db.yaml"), "got {names:?}");
    assert!(names.contains(&"api.yaml"), "got {names:?}");
}

#[test]
fn namespace_override_is_applied() {
    let a = artifacts(STACK);
    assert!(file(&a, "namespace.yaml").contains("name: prod"));
    assert!(file(&a, "db.yaml").contains("namespace: prod"));
}

#[test]
fn per_resource_replica_override_wins() {
    let a = artifacts(STACK);
    assert!(file(&a, "api.yaml").contains("replicas: 3"), "api override");
    assert!(
        file(&a, "db.yaml").contains("replicas: 2"),
        "target default"
    );
}

#[test]
fn secret_keys_route_to_secret_others_to_configmap() {
    let a = artifacts(STACK);
    let api = file(&a, "api.yaml");
    // API_TOKEN matches a secret marker, LOG_LEVEL does not.
    assert!(api.contains("kind: Secret"), "got:\n{api}");
    assert!(api.contains("API_TOKEN"), "got:\n{api}");
    assert!(api.contains("kind: ConfigMap"), "got:\n{api}");
    assert!(api.contains("LOG_LEVEL"), "got:\n{api}");
}

#[test]
fn postgres_gets_probe_and_pvc() {
    let a = artifacts(STACK);
    let db = file(&a, "db.yaml");
    assert!(db.contains("readinessProbe"), "got:\n{db}");
    assert!(db.contains("pg_isready"), "got:\n{db}");
    assert!(db.contains("kind: PersistentVolumeClaim"), "got:\n{db}");
}

// --- portless + split_env characterisation tests ---

const PORTLESS_STACK: &str = r"
project:
  name: shop
resources:
  worker:
    container:
      image: alpine:3.20
      env:
        DB_URL: postgres://db:5432/app
        DB_PASSWORD: s3cret
";

#[test]
fn portless_service_emits_no_k8s_service() {
    let a = artifacts(PORTLESS_STACK);
    let worker = file(&a, "worker.yaml");
    assert!(
        !worker.contains("kind: Service"),
        "worker has no ports so no Service should be emitted, got:\n{worker}"
    );
}

#[test]
fn mixed_env_routes_to_secret_and_configmap() {
    let a = artifacts(PORTLESS_STACK);
    let worker = file(&a, "worker.yaml");
    // DB_PASSWORD matches SECRET_MARKERS -> Secret, value replaced.
    assert!(
        worker.contains("kind: Secret"),
        "missing Secret, got:\n{worker}"
    );
    assert!(
        worker.contains("DB_PASSWORD"),
        "missing DB_PASSWORD key, got:\n{worker}"
    );
    // DB_URL is plain config -> ConfigMap.
    assert!(
        worker.contains("kind: ConfigMap"),
        "missing ConfigMap, got:\n{worker}"
    );
    assert!(
        worker.contains("DB_URL"),
        "missing DB_URL key, got:\n{worker}"
    );
    // Real credential must never appear in the exported manifest.
    assert!(
        !worker.contains("s3cret"),
        "real secret value leaked into manifest, got:\n{worker}"
    );
}

#[test]
fn explicit_secret_classification_redacts_non_secret_key_names() {
    let a = artifacts(
        r"
project:
  name: secure
resources:
  api:
    container:
      image: alpine
      secrets:
        DATABASE_URL: postgres://user:real-password@db/app
",
    );
    let api = file(&a, "api.yaml");
    assert!(!api.contains("real-password"), "got:\n{api}");
    assert!(api.contains("kind: Secret"), "got:\n{api}");
    assert!(api.contains("DATABASE_URL: '***'"), "got:\n{api}");
}

#[test]
fn portless_worker_matches_golden() {
    let a = artifacts(PORTLESS_STACK);
    assert_eq!(
        file(&a, "worker.yaml"),
        include_str!("golden/k8s/worker.yaml"),
        "worker.yaml drifted from the golden file"
    );
}

/// The resolved `command` is Docker's `Cmd`. Kubernetes calls that `args`;
/// its `command` field is Docker's `ENTRYPOINT`. Emitting the resolved
/// command as `command` replaces the image entrypoint, which makes
/// `lightshuttle up` and `lightshuttle export kubernetes` disagree.
#[test]
fn emits_resolved_command_as_args_not_command() {
    let a = artifacts(STACK);
    let cache = file(&a, "cache.yaml");
    assert!(
        cache.contains("        args:\n        - redis-server\n"),
        "cache args missing, got:\n{cache}"
    );
    assert!(
        !cache.contains("        command:\n        - redis-server\n"),
        "redis-server must be args, not command, got:\n{cache}"
    );
}

/// The translation table applied end to end: the manifest `entrypoint`
/// becomes the Kubernetes `command`, and the manifest `command` becomes
/// `args`. Kubernetes is the only target that crosses the two names.
#[test]
fn entrypoint_becomes_kubernetes_command_and_command_becomes_args() {
    let yaml = r"
project:
  name: shop
resources:
  svc:
    container:
      image: alpine:3.20
      entrypoint: ['sh', '-c']
      command: ['echo hi']
";
    let a = artifacts(yaml);
    let svc = file(&a, "svc.yaml");
    assert!(
        svc.contains("        command:\n        - sh\n        - -c\n"),
        "the manifest entrypoint must become the Kubernetes command, got:\n{svc}"
    );
    assert!(
        svc.contains("        args:\n        - echo hi\n"),
        "the manifest command must become args, got:\n{svc}"
    );
}

/// Fix wave 2, folded-in oracle for the Helm Critical A fix. A
/// Kubernetes manifest has no template engine: an argument containing
/// `{{` is only ever read by a YAML parser, so quoting alone is enough
/// and Go-escaping it would corrupt the value written to the cluster.
/// This pins the divergence from the Helm emitter
/// (`helm_escapes_template_braces_to_close_the_injection` in
/// `helm_emitter.rs`) as intentional: the two emitters agree again only
/// after Helm renders.
#[test]
fn kubernetes_does_not_escape_template_braces() {
    let original = "redis {{ .Values.x }} arg";
    let yaml = format!(
        r"
project:
  name: shop
resources:
  svc:
    container:
      image: alpine:3.20
      command: [{original:?}]
"
    );
    let a = artifacts(&yaml);
    let svc = file(&a, "svc.yaml");

    assert!(
        svc.contains(original),
        "the Kubernetes manifest has no template engine and must keep \
         the raw `{{{{` opener, got:\n{svc}"
    );
    assert!(
        !svc.contains(r#"{{ "{{" }}"#),
        "the Kubernetes emitter must never apply the Helm escape, got:\n{svc}"
    );
}

const MANUAL_STACK: &str = r"
project:
  name: shop
resources:
  db:
    postgres:
      version: '16'
  api:
    container:
      image: alpine:3.20
      depends_on: [db]
  job:
    container:
      image: alpine:3.20
      start: manual
      depends_on: [db]
";

#[test]
fn manual_deployment_has_zero_replicas() {
    let a = artifacts(MANUAL_STACK);

    assert!(
        file(&a, "job.yaml").contains("replicas: 0"),
        "got:\n{}",
        file(&a, "job.yaml")
    );
    assert!(file(&a, "api.yaml").contains("replicas: 1"));
}

/// Validates the manual stack with `kubeconform`. Ignored by default: it
/// needs the tool on the host.
#[test]
#[ignore = "requires kubeconform on the host"]
fn manual_output_passes_kubeconform() {
    if !common::tool_available("kubeconform") {
        eprintln!("skipping: kubeconform not found on PATH");
        return;
    }

    let a = artifacts(MANUAL_STACK);
    for f in &a.files {
        let output = std::process::Command::new("kubeconform")
            .args(["-strict", "-summary", "-"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .and_then(|mut child| {
                use std::io::Write;
                child
                    .stdin
                    .take()
                    .expect("stdin")
                    .write_all(f.contents.as_bytes())?;
                child.wait_with_output()
            })
            .expect("kubeconform runs");
        assert!(
            output.status.success(),
            "kubeconform rejected {}:\n{}\n{}",
            f.path.display(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}
