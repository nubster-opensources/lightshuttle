//! A mount path, a host path and a probe argument the manifest accepts must
//! reach the chart as the exact value the manifest wrote.
//!
//! The Helm emitter splices these three values into its templates by hand.
//! Unlike `command`, `args` and `workingDir`, they used to skip YAML quoting
//! and the `{{` escape, so a `#` truncated the value, a leading `*` or `{`
//! changed its YAML type, a `"` or a line break broke the document and a
//! `{{` became a Go template action evaluated at install time.
//!
//! The manifest parser refuses a `:` inside a volume target, so the hostile
//! mount target here uses ` #` (a YAML comment marker) and `{{` instead.

use std::io::Write as _;

use lightshuttle_export::{Emitter, ExportArtifacts, ExportFile, HelmEmitter, lower};
use lightshuttle_manifest::Manifest;

mod common;

const MOUNT_TARGET: &str = "/app #y {{ .Values.target }}";
const HOST_PATH: &str = "/srv/my dir {{ .Values.path }}";
const PROBE_ARGS: [&str; 7] = [
    "say \"hi\"",
    "a #b",
    "{{ .Release.Name }}",
    "*star",
    "{brace",
    "line one\nline two",
    "plain",
];

fn hostile_manifest() -> String {
    format!(
        r"
project:
  name: shop
resources:
  svc:
    container:
      image: alpine:3.20
      volumes:
        - {mount:?}
        - {host:?}
      healthcheck:
        test: [{args}]
",
        mount = "cache:/data #y",
        host = format!("{HOST_PATH}:{MOUNT_TARGET}"),
        args = std::iter::once("\"CMD\"".to_owned())
            .chain(PROBE_ARGS.iter().map(|arg| format!("{arg:?}")))
            .collect::<Vec<_>>()
            .join(", "),
    )
}

fn artifacts() -> ExportArtifacts {
    let manifest = Manifest::parse(&hostile_manifest()).expect("manifest parses");
    let model = lower(&manifest).expect("lowering succeeds");
    HelmEmitter.emit(&model).expect("emit succeeds")
}

fn template(artifacts: &ExportArtifacts) -> &str {
    artifacts
        .files
        .iter()
        .find(|candidate| candidate.path.to_str() == Some("templates/svc.yaml"))
        .expect("missing templates/svc.yaml")
        .contents
        .as_str()
}

/// Reparses the Deployment as YAML after simulating the one Go templater
/// step this emitter relies on: `{{ "{{" }}` renders back to a literal
/// `{{`. The chart's own expressions are left as they are.
fn deployment_after_escape_rendering(svc: &str) -> serde_norway::Value {
    let rendered = svc.replace(r#"{{ "{{" }}"#, "{{");
    let first_document = rendered.split("\n---").next().expect("a document");
    let without_directive = first_document
        .split_once('\n')
        .expect("leading directive line")
        .1;
    serde_norway::from_str(without_directive).expect("the emitted chart must reparse as YAML")
}

fn container(deployment: &serde_norway::Value) -> &serde_norway::Value {
    &deployment["spec"]["template"]["spec"]["containers"][0]
}

#[test]
fn the_mount_target_is_quoted() {
    let a = artifacts();
    let svc = template(&a);
    assert!(
        svc.contains("          mountPath: '/data #y'\n"),
        "the mount target must be a quoted scalar, got:\n{svc}"
    );
    assert!(
        svc.contains(r#"          mountPath: '/app #y {{ "{{" }} .Values.target }}'"#),
        "the mount target must be quoted and its `{{{{` escaped, got:\n{svc}"
    );
}

#[test]
fn the_host_path_is_quoted_and_escaped() {
    let a = artifacts();
    let svc = template(&a);
    assert!(
        svc.contains(r#"          path: '/srv/my dir {{ "{{" }} .Values.path }}'"#),
        "the host path must be quoted and its `{{{{` escaped, got:\n{svc}"
    );
}

#[test]
fn probe_arguments_are_quoted_and_escaped() {
    let a = artifacts();
    let svc = template(&a);
    for expected in [
        "            - 'a #b'\n",
        r#"            - '{{ "{{" }} .Release.Name }}'"#,
        "            - '*star'\n",
        "            - '{brace'\n",
    ] {
        assert!(
            svc.contains(expected),
            "missing the quoted probe argument {expected:?}, got:\n{svc}"
        );
    }
}

#[test]
fn no_bare_template_opener_survives_in_the_hostile_values() {
    let a = artifacts();
    let svc = template(&a);
    for line in svc.lines().filter(|line| {
        line.contains("Release.Name")
            || line.contains("Values.path")
            || line.contains("Values.target")
    }) {
        let without_escapes = line.replace(r#"{{ "{{" }}"#, "");
        assert!(
            !without_escapes.contains("{{"),
            "a raw `{{{{` opener survived on the line {line:?}"
        );
    }
}

#[test]
fn the_deployment_round_trips_the_hostile_values() {
    let a = artifacts();
    let deployment = deployment_after_escape_rendering(template(&a));
    let container = container(&deployment);

    let mounts = container["volumeMounts"]
        .as_sequence()
        .expect("volumeMounts is a sequence");
    assert_eq!(mounts[0]["mountPath"].as_str(), Some("/data #y"));
    assert_eq!(mounts[1]["mountPath"].as_str(), Some(MOUNT_TARGET));

    let volumes = deployment["spec"]["template"]["spec"]["volumes"]
        .as_sequence()
        .expect("volumes is a sequence");
    assert_eq!(volumes[1]["hostPath"]["path"].as_str(), Some(HOST_PATH));

    for probe in ["readinessProbe", "livenessProbe"] {
        let command: Vec<&str> = container[probe]["exec"]["command"]
            .as_sequence()
            .unwrap_or_else(|| panic!("{probe} command is a sequence"))
            .iter()
            .map(|arg| arg.as_str().expect("every probe argument is a string"))
            .collect();
        assert_eq!(command, PROBE_ARGS, "{probe} command must round-trip");
    }
}

fn write_chart(files: &[ExportFile]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("temp dir");
    let chart = dir.path().join("chart");
    for exported in files {
        let path = chart.join(&exported.path);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::File::create(&path)
            .and_then(|mut file| file.write_all(exported.contents.as_bytes()))
            .expect("write chart file");
    }
    dir
}

fn run_helm(subcommand: &str, chart: &std::path::Path) -> String {
    let output = std::process::Command::new("helm")
        .arg(subcommand)
        .arg(chart)
        .output()
        .expect("helm runs");
    assert!(
        output.status.success(),
        "helm {subcommand} rejected the chart:\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// Lints and renders the chart with the real `helm`, then checks that the
/// rendered Deployment carries the manifest's values byte for byte.
#[test]
#[ignore = "requires helm on the host"]
fn helm_renders_the_hostile_values_unchanged() {
    use serde::Deserialize as _;

    if !common::tool_available("helm") {
        eprintln!("skipping: helm not found on PATH");
        return;
    }

    let dir = write_chart(&artifacts().files);
    let chart = dir.path().join("chart");
    run_helm("lint", &chart);
    let rendered = run_helm("template", &chart);

    let deployment = serde_norway::Deserializer::from_str(&rendered)
        .map(|document| serde_norway::Value::deserialize(document).expect("rendered YAML"))
        .find(|document| document["kind"].as_str() == Some("Deployment"))
        .expect("a rendered Deployment");
    let container = container(&deployment);

    let mounts = container["volumeMounts"].as_sequence().expect("mounts");
    assert_eq!(mounts[0]["mountPath"].as_str(), Some("/data #y"));
    assert_eq!(mounts[1]["mountPath"].as_str(), Some(MOUNT_TARGET));
    let volumes = deployment["spec"]["template"]["spec"]["volumes"]
        .as_sequence()
        .expect("volumes");
    assert_eq!(volumes[1]["hostPath"]["path"].as_str(), Some(HOST_PATH));
    for probe in ["readinessProbe", "livenessProbe"] {
        let command: Vec<&str> = container[probe]["exec"]["command"]
            .as_sequence()
            .expect("probe command")
            .iter()
            .map(|arg| arg.as_str().expect("string argument"))
            .collect();
        assert_eq!(command, PROBE_ARGS, "{probe} command");
    }
}
