//! `Metrics::install` registers a process-global recorder, so this binary
//! holds a single test: a second install must fail without panicking.

use std::panic::catch_unwind;

use lightshuttle_control::Metrics;

#[test]
fn second_install_returns_an_error_instead_of_panicking() {
    assert!(Metrics::install().is_ok(), "the first install must succeed");

    let outcome = catch_unwind(Metrics::install);

    assert!(outcome.is_ok(), "a second install must not panic");
    assert!(
        outcome.is_ok_and(|result| result.is_err()),
        "a second install must return an error"
    );
}
