//! Classification of the health of a container the daemon reports as running.
//!
//! One concept: telling "running, probe still pending" from "running, no
//! probe". The rule is a pure function so it is testable without a daemon.

use bollard::models::{ContainerInspectResponse, HealthStatusEnum};

use crate::runtime::ContainerStatus;

/// Whether the inspected container declares a healthcheck, from its own
/// configuration (which includes a `HEALTHCHECK` baked into the image).
///
/// A test of `["NONE"]` or an empty test disables the probe.
pub(crate) fn declares_probe(info: &ContainerInspectResponse) -> bool {
    info.config
        .as_ref()
        .and_then(|config| config.healthcheck.as_ref())
        .and_then(|healthcheck| healthcheck.test.as_ref())
        .and_then(|test| test.first())
        .is_some_and(|first| !first.is_empty() && first != "NONE")
}

/// Status of a container the daemon reports as running.
///
/// A declared probe with no passing result yet is never `Running`: it is the
/// not-ready-yet status. `Running` means running with no probe.
pub(crate) fn running_status(
    health: Option<HealthStatusEnum>,
    has_declared_probe: bool,
) -> ContainerStatus {
    match health {
        Some(HealthStatusEnum::HEALTHY) => ContainerStatus::Healthy,
        Some(HealthStatusEnum::UNHEALTHY) => ContainerStatus::Unhealthy,
        Some(HealthStatusEnum::STARTING) => ContainerStatus::Starting,
        Some(HealthStatusEnum::NONE | HealthStatusEnum::EMPTY) | None => {
            if has_declared_probe {
                ContainerStatus::Starting
            } else {
                ContainerStatus::Running
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use bollard::models::{ContainerConfig, HealthConfig};

    use super::*;

    fn inspect_with_test(test: Option<Vec<&str>>) -> ContainerInspectResponse {
        ContainerInspectResponse {
            config: Some(ContainerConfig {
                healthcheck: Some(HealthConfig {
                    test: test.map(|items| items.into_iter().map(str::to_owned).collect()),
                    ..HealthConfig::default()
                }),
                ..ContainerConfig::default()
            }),
            ..ContainerInspectResponse::default()
        }
    }

    #[test]
    fn a_starting_probe_is_not_ready() {
        assert_eq!(
            running_status(Some(HealthStatusEnum::STARTING), true),
            ContainerStatus::Starting
        );
    }

    #[test]
    fn a_declared_probe_with_no_result_yet_is_not_ready() {
        for health in [
            None,
            Some(HealthStatusEnum::NONE),
            Some(HealthStatusEnum::EMPTY),
        ] {
            assert_eq!(
                running_status(health, true),
                ContainerStatus::Starting,
                "a declared probe reporting {health:?} has not passed yet"
            );
        }
    }

    #[test]
    fn a_container_without_a_probe_is_running() {
        for health in [
            None,
            Some(HealthStatusEnum::NONE),
            Some(HealthStatusEnum::EMPTY),
        ] {
            assert_eq!(
                running_status(health, false),
                ContainerStatus::Running,
                "no probe and {health:?} means running"
            );
        }
    }

    #[test]
    fn a_passing_probe_is_healthy() {
        for has_probe in [true, false] {
            assert_eq!(
                running_status(Some(HealthStatusEnum::HEALTHY), has_probe),
                ContainerStatus::Healthy
            );
        }
    }

    #[test]
    fn a_failing_probe_is_unhealthy() {
        for has_probe in [true, false] {
            assert_eq!(
                running_status(Some(HealthStatusEnum::UNHEALTHY), has_probe),
                ContainerStatus::Unhealthy
            );
        }
    }

    #[test]
    fn declares_probe_ignores_the_disabled_test() {
        assert!(!declares_probe(&inspect_with_test(Some(vec!["NONE"]))));
        assert!(!declares_probe(&inspect_with_test(Some(vec![]))));
        assert!(!declares_probe(&inspect_with_test(None)));
        assert!(declares_probe(&inspect_with_test(Some(vec![
            "CMD", "true"
        ]))));
        assert!(!declares_probe(&ContainerInspectResponse::default()));
    }
}
