//! The bound of the automatic captures from feeds (rule V29), the feed reader (rule V30) and the hour
//! of the message of a day (rule V31).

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

const LISTENER: &str = "RATATOSKR__FEEDS__READER__LISTENER";
const SECRET: &str = "RATATOSKR__FEEDS__READER__SERVICE_SECRET";
const GOOD_SECRET: &str = "feed-reader-secret-0123456789-0123456789";

fn refused(role: RuntimeRole) -> Vec<String> {
    match config::load(role) {
        Err(ConfigError::Invalid(found)) => {
            found.into_iter().map(|one| one.env_var.into()).collect()
        }
        other => panic!("a refusal, got {:?}", other.map(|_| "a configuration")),
    }
}

#[test]
fn the_feed_reader_is_a_loopback_listener_with_a_secret() {
    Jail::expect_with(|jail| {
        let loaded = config::load(RuntimeRole::Edge).expect("the reader is optional");
        assert!(loaded.feeds.reader.is_none());

        jail.set_env(LISTENER, "127.0.0.1:8102");
        assert_eq!(refused(RuntimeRole::Edge), [SECRET]);

        jail.set_env(SECRET, GOOD_SECRET);
        let loaded = config::load(RuntimeRole::Edge).expect("both are there");
        assert!(loaded.feeds.reader.is_some());
        assert!(!format!("{loaded:?}").contains(GOOD_SECRET));
        assert!(refused(RuntimeRole::Scheduler).contains(&LISTENER.to_owned()));

        for (listener, secret, variable) in [
            ("0.0.0.0:8102", GOOD_SECRET, LISTENER),
            ("10.0.0.5:8102", GOOD_SECRET, LISTENER),
            ("127.0.0.1:8101", GOOD_SECRET, LISTENER),
            ("127.0.0.1:8102", "CHANGE-ME", SECRET),
            (
                "127.0.0.1:8102",
                "a secret with spaces 0123456789 0123",
                SECRET,
            ),
        ] {
            jail.set_env(LISTENER, listener);
            jail.set_env(SECRET, secret);
            assert_eq!(
                refused(RuntimeRole::Edge),
                [variable],
                "{listener} {secret}"
            );
        }
        Ok(())
    });
}

#[test]
fn the_message_of_a_day_has_an_hour() {
    const HOUR: &str = "RATATOSKR__FEEDS__NEWS_HOUR";
    Jail::expect_with(|jail| {
        let loaded = config::load(RuntimeRole::Edge).expect("the defaults are valid");
        assert_eq!(loaded.feeds.news_hour, 6);
        for allowed in [0, 23] {
            jail.set_env(HOUR, allowed);
            let loaded = config::load(RuntimeRole::Edge).expect("an hour");
            assert_eq!(loaded.feeds.news_hour, allowed);
        }
        for wrong in [-1, 24] {
            jail.set_env(HOUR, wrong);
            assert_eq!(refused(RuntimeRole::Edge), [HOUR]);
        }
        Ok(())
    });
}
