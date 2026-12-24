//! V25 — the origin of the web client (ADR-0018).

use url::{Host, Url};

use super::Violation;
use crate::config::model::PlatformConfig;

/// V25 — a browser session is a cookie, and Edge compares the `Origin` of an unsafe request with
/// `identity.web_origin`. A value that is more than an origin never matches a browser, and a plain
/// http origin gives the cookie to the network, except on this machine.
pub(super) fn violations(config: &PlatformConfig) -> Vec<Violation> {
    match config.identity.web_origin.as_ref() {
        Some(origin) if !is_web_origin(origin) => vec![Violation {
            key: "identity.web_origin".into(),
            env_var: "RATATOSKR__IDENTITY__WEB_ORIGIN".into(),
            rule: "must be an https origin with no path, query or user information; http is \
                   accepted only for a loopback host (V25)",
        }],
        _ => Vec::new(),
    }
}

fn is_web_origin(url: &Url) -> bool {
    let secure = match (url.scheme(), url.host()) {
        ("https", Some(_)) => true,
        ("http", Some(Host::Domain(name))) => name == "localhost",
        ("http", Some(Host::Ipv4(address))) => address.is_loopback(),
        ("http", Some(Host::Ipv6(address))) => address.is_loopback(),
        _ => false,
    };
    secure
        && url.path() == "/"
        && url.query().is_none()
        && url.fragment().is_none()
        && url.username().is_empty()
        && url.password().is_none()
}
