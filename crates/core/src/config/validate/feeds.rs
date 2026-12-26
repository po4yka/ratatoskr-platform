//! V29 — what the feeds of a user may capture on a day.

use super::Violation;
use crate::config::model::PlatformConfig;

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
