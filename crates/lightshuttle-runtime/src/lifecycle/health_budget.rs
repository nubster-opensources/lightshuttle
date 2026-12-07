//! How long a resource gets to become healthy.

use std::time::Duration;

use lightshuttle_spec::HealthcheckSpec;

/// The shortest time a resource is ever given to become healthy.
const HEALTH_BUDGET_FLOOR: Duration = Duration::from_secs(60);

/// Time budget granted to a resource to become healthy.
///
/// Derived from the declared healthcheck as
/// `start_period + retries * (interval + timeout)`, never below 60 seconds.
/// A resource without a healthcheck gets the 60 second floor.
pub(crate) fn health_budget(healthcheck: Option<&HealthcheckSpec>) -> Duration {
    let Some(healthcheck) = healthcheck else {
        return HEALTH_BUDGET_FLOOR;
    };
    let one_round = healthcheck.interval.saturating_add(healthcheck.timeout);
    let budget = healthcheck
        .start_period
        .saturating_add(one_round.saturating_mul(healthcheck.retries));
    budget.max(HEALTH_BUDGET_FLOOR)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use lightshuttle_spec::HealthcheckSpec;

    use super::health_budget;

    fn healthcheck(
        interval_seconds: u64,
        timeout_seconds: u64,
        retries: u32,
        start_period_seconds: u64,
    ) -> HealthcheckSpec {
        HealthcheckSpec {
            test: vec!["CMD".to_owned(), "true".to_owned()],
            interval: Duration::from_secs(interval_seconds),
            timeout: Duration::from_secs(timeout_seconds),
            retries,
            start_period: Duration::from_secs(start_period_seconds),
        }
    }

    #[test]
    fn no_healthcheck_gets_the_sixty_second_floor() {
        assert_eq!(health_budget(None), Duration::from_secs(60));
    }

    #[test]
    fn the_manifest_defaults_stay_on_the_floor() {
        // 5 + 5 * (5 + 3) = 45 seconds, below the floor.
        let defaults = healthcheck(5, 3, 5, 5);
        assert_eq!(health_budget(Some(&defaults)), Duration::from_secs(60));
    }

    #[test]
    fn a_slow_healthcheck_gets_its_full_budget() {
        // 0 + 20 * (10 + 3) = 260 seconds.
        let slow = healthcheck(10, 3, 20, 0);
        assert_eq!(health_budget(Some(&slow)), Duration::from_secs(260));
    }

    #[test]
    fn the_start_period_is_part_of_the_budget() {
        // 40 + 10 * (10 + 5) = 190 seconds.
        let with_grace = healthcheck(10, 5, 10, 40);
        assert_eq!(health_budget(Some(&with_grace)), Duration::from_secs(190));
    }
}
