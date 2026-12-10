//! The Kubernetes and Helm targets must represent volumes the same way.
//!
//! The export specification states that the Helm templates reach parity with
//! the Kubernetes target. They did not: Helm kept only named volumes and
//! discarded host paths and anonymous volumes, producing a chart that passes
//! `helm lint` and starts a container with nothing mounted.
//!
//! No corpus caught it because no test and no golden file covered a volume
//! that is not named, so nothing ever compared the two targets on the case
//! they disagreed about.

use lightshuttle_export::{Emitter, ExportArtifacts, HelmEmitter, KubernetesEmitter, lower};
use lightshuttle_manifest::Manifest;
use lightshuttle_spec::VolumeSource;

/// One stack carrying all three volume sources at once: a named volume, a
/// host path, and an anonymous volume. A manifest can no longer produce an
/// anonymous volume (the default data volume of `postgres` is a managed named
/// volume), so [`rendered_with_anonymous_data`] turns the `db` data volume into
/// one after lowering, the way a third-party model could carry it.
const EVERY_VOLUME_SOURCE: &str = r"
project:
  name: shop
resources:
  api:
    container:
      image: alpine:3.20
      volumes:
        - 'cache:/var/cache'
        - './src:/app'
  db:
    postgres:
      version: '16'
      volume: true
";

fn rendered(emitter: &impl Emitter, yaml: &str) -> String {
    let manifest = Manifest::parse(yaml).expect("manifest parses");
    let model = lower(&manifest).expect("lowering succeeds");
    let artifacts: ExportArtifacts = emitter.emit(&model).expect("emit succeeds");
    artifacts
        .files
        .iter()
        .map(|file| file.contents.clone())
        .collect::<Vec<_>>()
        .join("\n")
}

/// Like [`rendered`], but the `db` data volume is made anonymous first.
fn rendered_with_anonymous_data(emitter: &impl Emitter, yaml: &str) -> String {
    let manifest = Manifest::parse(yaml).expect("manifest parses");
    let mut model = lower(&manifest).expect("lowering succeeds");
    for service in model
        .services
        .iter_mut()
        .filter(|service| service.spec.resource == "db")
    {
        for binding in &mut service.spec.volumes {
            binding.source = VolumeSource::Anonymous;
        }
    }
    let artifacts: ExportArtifacts = emitter.emit(&model).expect("emit succeeds");
    artifacts
        .files
        .iter()
        .map(|file| file.contents.clone())
        .collect::<Vec<_>>()
        .join("\n")
}

fn kubernetes() -> String {
    rendered_with_anonymous_data(&KubernetesEmitter, EVERY_VOLUME_SOURCE)
}

fn helm() -> String {
    rendered_with_anonymous_data(&HelmEmitter, EVERY_VOLUME_SOURCE)
}

/// Counts how many times a marker occurs, so a target that emits a volume
/// once cannot be confused with one that emits it not at all.
fn occurrences(haystack: &str, needle: &str) -> usize {
    haystack.matches(needle).count()
}

#[test]
fn kubernetes_represents_all_three_sources() {
    let rendered = kubernetes();
    assert!(
        rendered.contains("persistentVolumeClaim"),
        "the named volume is missing:\n{rendered}"
    );
    assert!(
        rendered.contains("hostPath"),
        "the host path is missing:\n{rendered}"
    );
    assert!(
        rendered.contains("emptyDir"),
        "the anonymous volume is missing:\n{rendered}"
    );
}

// The defect of issue #301.
#[test]
fn helm_represents_the_host_path() {
    let rendered = helm();
    assert!(
        rendered.contains("hostPath"),
        "the host path was dropped:\n{rendered}"
    );
    assert!(
        rendered.contains("./src"),
        "the host path lost its source:\n{rendered}"
    );
}

#[test]
fn helm_represents_the_anonymous_volume() {
    let rendered = helm();
    assert!(
        rendered.contains("emptyDir"),
        "the anonymous volume was dropped:\n{rendered}"
    );
}

#[test]
fn helm_still_represents_the_named_volume() {
    let rendered = helm();
    assert!(
        rendered.contains("persistentVolumeClaim"),
        "the named volume regressed:\n{rendered}"
    );
}

#[test]
fn both_targets_mount_the_same_number_of_volumes() {
    let kubernetes = occurrences(&kubernetes(), "mountPath:");
    let helm = occurrences(&helm(), "mountPath:");
    assert_eq!(
        kubernetes, helm,
        "the two targets mount a different number of volumes"
    );
    // Two on `api`, one injected on `db`.
    assert_eq!(kubernetes, 3, "expected three mounts across the stack");
}

#[test]
fn both_targets_agree_on_every_volume_name() {
    let names = |rendered: &str| -> Vec<String> {
        rendered
            .lines()
            .filter_map(|line| line.trim().strip_prefix("- name: "))
            .map(str::to_owned)
            .filter(|name| name.starts_with("api-") || name.starts_with("db-"))
            .collect()
    };
    let mut kubernetes = names(&kubernetes());
    let mut helm = names(&helm());
    kubernetes.sort();
    kubernetes.dedup();
    helm.sort();
    helm.dedup();

    assert_eq!(
        kubernetes, helm,
        "the two targets name their volumes differently"
    );
    assert!(
        !kubernetes.is_empty(),
        "the name extraction found nothing, so this test proves nothing"
    );
}

#[test]
fn a_host_path_mount_target_survives_in_helm() {
    let rendered = helm();
    assert!(
        rendered.contains("mountPath: /app"),
        "the host path was not mounted where the manifest asked:\n{rendered}"
    );
}

const DEFAULT_POSTGRES: &str = r"
project:
  name: shop
resources:
  db:
    postgres:
      version: '16'
";

#[test]
fn default_postgres_exports_a_persistent_claim() {
    let kubernetes = rendered(&KubernetesEmitter, DEFAULT_POSTGRES);
    let helm = rendered(&HelmEmitter, DEFAULT_POSTGRES);
    for (target, text) in [("kubernetes", &kubernetes), ("helm", &helm)] {
        assert!(
            text.contains("persistentVolumeClaim"),
            "{target}: the default data volume is not a claim:\n{text}"
        );
        assert!(
            !text.contains("emptyDir"),
            "{target}: the default data volume is still an emptyDir:\n{text}"
        );
    }
}

#[test]
fn default_postgres_exports_a_compose_named_volume() {
    let compose = rendered(&lightshuttle_export::ComposeEmitter, DEFAULT_POSTGRES);
    assert!(
        compose.contains("lightshuttle_shop_db_data"),
        "compose lost the managed volume:\n{compose}"
    );
    assert!(
        compose.contains("\nvolumes:"),
        "compose declares no top-level volume:\n{compose}"
    );
}

#[test]
fn underscored_project_still_exports() {
    let yaml = DEFAULT_POSTGRES.replace("name: shop", "name: my_app");
    let manifest = Manifest::parse(&yaml).expect("manifest parses");
    let model = lower(&manifest).expect("lowering succeeds");
    for emitter in [
        &KubernetesEmitter as &dyn Emitter,
        &HelmEmitter as &dyn Emitter,
    ] {
        assert!(
            emitter.emit(&model).is_ok(),
            "a project name with an underscore must still export"
        );
    }
}
