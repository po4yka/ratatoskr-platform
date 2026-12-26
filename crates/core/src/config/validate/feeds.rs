//! V29 to V31 — what the feeds of a user may capture on a day, who reads the feeds, and when the user
//! hears about them.

use secrecy::ExposeSecret as _;

use super::Violation;
use crate::config::model::PlatformConfig;
use crate::role::RuntimeRole;

/// Each capture costs an analysis, so a slip of the keyboard must not open the whole budget.
const MOST_DAILY_CAPTURES: u16 = 500;

/// V29 — the bound of a day has a bound itself.
pub(super) fn daily_captures_violations(config: &PlatformConfig) -> Vec<Violation> {
    if config.feeds.daily_captures <= MOST_DAILY_CAPTURES {
        return Vec::new();
    }
    vec![Violation {
        key: "feeds.daily_captures".into(),
        env_var: "RATATOSKR__FEEDS__DAILY_CAPTURES".into(),
        rule: "must be at most 500 (V29)",
    }]
}

/// V31 — the message of a day has an hour of the day.
pub(super) fn news_hour_violations(config: &PlatformConfig) -> Vec<Violation> {
    if (0..=23).contains(&config.feeds.news_hour) {
        return Vec::new();
    }
    vec![Violation {
        key: "feeds.news_hour".into(),
        env_var: "RATATOSKR__FEEDS__NEWS_HOUR".into(),
        rule: "must be an hour of the day, 0..=23 in UTC (V31)",
    }]
}

/// The port of the feed reader (`docs/DEPLOYMENT_TARGET.md`).
const READER_PORT: u16 = 8102;

/// V30 — the feed reader is the loopback listener of the extractor plus the secret that it takes, and
/// only Edge talks to it. A listener without a secret arrives here with an empty one.
pub(super) fn reader_violations(role: RuntimeRole, config: &PlatformConfig) -> Vec<Violation> {
    let Some(reader) = &config.feeds.reader else {
        return Vec::new();
    };
    let mut found = Vec::new();
    if role != RuntimeRole::Edge {
        found.push(Violation {
            key: "feeds.reader".into(),
            env_var: "RATATOSKR__FEEDS__READER__LISTENER".into(),
            rule: "may be configured only for ratatoskr-edge; no other role reads feeds (V30)",
        });
    }
    if !reader.listener.ip().is_loopback() || reader.listener.port() != READER_PORT {
        found.push(Violation {
            key: "feeds.reader.listener".into(),
            env_var: "RATATOSKR__FEEDS__READER__LISTENER".into(),
            rule: "must be a loopback address on port 8102, the feed reader of the extractor (V30)",
        });
    }
    let secret = reader.service_secret.expose_secret();
    if !(32..=4096).contains(&secret.len()) || !secret.bytes().all(|byte| byte.is_ascii_graphic()) {
        found.push(Violation {
            key: "feeds.reader.service_secret".into(),
            env_var: "RATATOSKR__FEEDS__READER__SERVICE_SECRET".into(),
            rule: "must be 32..=4096 visible ASCII characters and set together with the listener (V30)",
        });
    }
    found
}
