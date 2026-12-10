//! `lightshuttle down --volumes` deletes managed data volumes (#450); without
//! the flag the volumes are kept.

use std::io::Write as _;

use assert_cmd::Command;
use clap::Parser;
use lightshuttle::cli::Cli;
use predicates::prelude::*;

fn is_volumes_flag_set(arguments: &[&str]) -> bool {
    let cli = Cli::try_parse_from(arguments).expect("arguments parse");
    format!("{cli:?}").contains("volumes: true")
}

#[test]
fn down_accepts_volumes_flag() {
    assert!(is_volumes_flag_set(&["lightshuttle", "down", "--volumes"]));
    assert!(is_volumes_flag_set(&["lightshuttle", "down", "-v"]));
}

#[test]
fn down_without_flag_keeps_volumes() {
    assert!(!is_volumes_flag_set(&["lightshuttle", "down"]));
}

#[test]
fn down_volumes_without_daemon_is_not_an_error() {
    let mut manifest = tempfile::Builder::new()
        .suffix(".yml")
        .tempfile()
        .expect("temp manifest");
    manifest
        .write_all(
            b"project:\n  name: novolumes\nresources:\n  db:\n    postgres:\n      version: '16'\n",
        )
        .expect("manifest written");
    Command::cargo_bin("lightshuttle")
        .expect("binary built")
        .env("DOCKER_HOST", "tcp://127.0.0.1:1")
        .arg("--file")
        .arg(manifest.path())
        .args(["down", "--volumes"])
        .assert()
        .success()
        .stdout(predicate::str::contains("note:"));
}
