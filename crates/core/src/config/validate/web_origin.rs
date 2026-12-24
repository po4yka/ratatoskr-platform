//! V25 — the origin of the web client (ADR-0018), and V26 — the relying party id of its passkeys
//! (ADR-0019).

use url::{Host, Url};

use super::Violation;
use crate::config::model::PlatformConfig;

/// V25 — a browser session is a cookie, and Edge compares the `Origin` of an unsafe request with
/// `identity.web_origin`. A value that is more than an origin never matches a browser, and a plain
/// http origin gives the cookie to the network, except on this machine.
pub(super) fn violations(config: &PlatformConfig) -> Vec<Violation> {
    let origin = config.identity.web_origin.as_ref();
    let mut found = Vec::new();
    if origin.is_some_and(|origin| !is_web_origin(origin)) {
        found.push(Violation {
            key: "identity.web_origin".into(),
            env_var: "RATATOSKR__IDENTITY__WEB_ORIGIN".into(),
            rule: "must be an https origin with no path, query or user information; http is \
                   accepted only for a loopback host (V25)",
        });
    }
    // V26: a browser refuses an id that is not the domain of the page or a parent of it, so another
    // value fails for each person at the sign-in instead of here.
    if let Some(rp_id) = config.identity.passkey_rp_id.as_deref()
        && !origin.is_some_and(|origin| is_rp_id(rp_id, origin))
    {
        found.push(Violation {
            key: "identity.passkey_rp_id".into(),
            env_var: "RATATOSKR__IDENTITY__PASSKEY_RP_ID".into(),
            rule: "must be the lower-case host name of identity.web_origin or a parent domain of \
                   it, and it needs that origin (V26)",
        });
    }
    found
}

fn is_rp_id(rp_id: &str, origin: &Url) -> bool {
    let Some(Host::Domain(host)) = origin.host() else {
        return false;
    };
    let parent = host
        .strip_suffix(rp_id)
        .is_some_and(|rest| rest.ends_with('.'));
    let whole_labels = rp_id.contains('.') && !rp_id.starts_with('.');
    (host == rp_id && (whole_labels || rp_id == "localhost")) || (parent && whole_labels)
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
