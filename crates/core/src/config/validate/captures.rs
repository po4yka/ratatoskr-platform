//! V27 and V28 — where captures go, and where the files that clients send lie.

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

/// V28 — the extractor opens the same path, so it cannot be relative. The staging of the uploads is
/// private, and the group of the file root reads everything that is published there, so neither
/// directory holds the other.
pub(super) fn file_root_violations(config: &PlatformConfig) -> Vec<Violation> {
    let staging = &config.archive_staging.root;
    let is_usable = config.captures.file_root.as_ref().is_none_or(|root| {
        root.is_absolute() && !root.starts_with(staging) && !staging.starts_with(root)
    });
    if is_usable {
        return Vec::new();
    }
    vec![Violation {
        key: "captures.file_root".into(),
        env_var: "RATATOSKR__CAPTURES__FILE_ROOT".into(),
        rule: "must be an absolute directory outside the archive staging root (V28)",
    }]
}
