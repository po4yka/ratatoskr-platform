//! V27 — the social services that get sent links.

use super::Violation;
use crate::config::model::{PlatformConfig, SocialService};

/// V27 — a service that this deployment does not run would never read its commands, and each capture
/// would stay without an end. A deployment that runs a service has its gateway route.
pub(super) fn sent_link_violations(config: &PlatformConfig) -> Vec<Violation> {
    let has_route = |service: &SocialService| {
        let route = match service {
            SocialService::X => "x",
            SocialService::Instagram => "instagram",
            SocialService::Threads => "threads",
        };
        config.gateway.routes.contains_key(route)
    };
    if config.captures.sent_link_services.iter().all(has_route) {
        return Vec::new();
    }
    vec![Violation {
        key: "captures.sent_link_services".into(),
        env_var: "RATATOSKR__CAPTURES__SENT_LINK_SERVICES".into(),
        rule: "must name only services that have a gateway route (V27)",
    }]
}
