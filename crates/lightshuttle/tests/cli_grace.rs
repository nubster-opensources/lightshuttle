//! The `--grace` flag of `up` and `down` reads durations with the manifest
//! grammar, so a value accepted in a manifest is accepted on the command line
//! and the reverse.

use clap::Parser;
use lightshuttle::cli::Cli;

fn parses(arguments: &[&str]) -> bool {
    Cli::try_parse_from(arguments).is_ok()
}

#[test]
fn down_grace_accepts_a_decimal_duration() {
    assert!(parses(&["lightshuttle", "down", "--grace", "1.5s"]));
}

#[test]
fn up_grace_accepts_a_decimal_duration() {
    assert!(parses(&["lightshuttle", "up", "--grace", "1.5s"]));
}

#[test]
fn down_grace_accepts_milliseconds() {
    assert!(parses(&["lightshuttle", "down", "--grace", "200ms"]));
}

#[test]
fn down_grace_rejects_a_compound_duration_the_manifest_rejects() {
    assert!(!parses(&["lightshuttle", "down", "--grace", "1m 30s"]));
}

#[test]
fn down_grace_rejects_a_value_without_unit() {
    assert!(!parses(&["lightshuttle", "down", "--grace", "10"]));
}

#[test]
fn down_grace_default_parses() {
    assert!(parses(&["lightshuttle", "down"]));
}
