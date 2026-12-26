//! The bound of the automatic captures from feeds (rule V29).

#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "assertions in a test binary"
)]
#![allow(
    clippy::result_large_err,
    reason = "a figment::Jail closure returns figment::Error; the size is figment's, not ours"
)]

use figment::Jail;
use platform_core::RuntimeRole;
use platform_core::config::{self, ConfigError};

const DAILY: &str = "RATATOSKR__FEEDS__DAILY_CAPTURES";

#[test]
fn the_captures_of_a_day_have_a_bound() {
    Jail::expect_with(|jail| {
        let loaded = config::load(RuntimeRole::Edge).expect("the defaults are valid");
        assert_eq!(loaded.feeds.daily_captures, 20);

        for allowed in [0, 500] {
            jail.set_env(DAILY, allowed);
            let loaded = config::load(RuntimeRole::Edge).expect("a number within the bounds");
            assert_eq!(loaded.feeds.daily_captures, allowed);
        }

        jail.set_env(DAILY, 501);
        let Err(ConfigError::Invalid(found)) = config::load(RuntimeRole::Edge) else {
            panic!("501 is above the bound");
        };
        let [violation] = found.as_slice() else {
            panic!("one violation, got {found:?}");
        };
        assert_eq!(violation.env_var, DAILY);
        Ok(())
    });
}
