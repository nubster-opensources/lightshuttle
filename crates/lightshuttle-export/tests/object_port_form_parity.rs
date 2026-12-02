//! A manifest using the object form of `ports` must export exactly what the
//! equivalent string form exports (#386).
//!
//! The scheme only decides how the dashboard presents an address. Compose and
//! Helm have nothing to do with it, so it must leave no trace in either.

use lightshuttle_export::{ComposeEmitter, Emitter, HelmEmitter, KubernetesEmitter, lower};
use lightshuttle_manifest::Manifest;

fn stack(ports: &str) -> String {
    format!(
        "project:\n  name: shop\nresources:\n  web:\n    container:\n      image: alpine:3.20\n      ports: {ports}\n"
    )
}

const OBJECT_FORM: &str = "[{ mapping: '8080:80', scheme: tcp }, { mapping: 9000, scheme: https }]";
const STRING_FORM: &str = "['8080:80', 9000]";

fn rendered(emitter: &impl Emitter, yaml: &str) -> String {
    let manifest = Manifest::parse(yaml).expect("manifest parses");
    let lowered = lower(&manifest);
    assert!(
        lowered.is_ok(),
        "the manifest must lower for export, got: {:?}",
        lowered.as_ref().err()
    );
    let artifacts = emitter
        .emit(&lowered.expect("checked above"))
        .expect("emit succeeds");
    artifacts
        .files
        .iter()
        .map(|file| format!("# {}\n{}", file.path.display(), file.contents))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn compose_output_is_identical_for_object_and_string_forms() {
    assert_eq!(
        rendered(&ComposeEmitter, &stack(OBJECT_FORM)),
        rendered(&ComposeEmitter, &stack(STRING_FORM))
    );
}

#[test]
fn helm_output_is_identical_for_object_and_string_forms() {
    assert_eq!(
        rendered(&HelmEmitter, &stack(OBJECT_FORM)),
        rendered(&HelmEmitter, &stack(STRING_FORM))
    );
}

#[test]
fn kubernetes_output_is_identical_for_object_and_string_forms() {
    assert_eq!(
        rendered(&KubernetesEmitter, &stack(OBJECT_FORM)),
        rendered(&KubernetesEmitter, &stack(STRING_FORM))
    );
}
