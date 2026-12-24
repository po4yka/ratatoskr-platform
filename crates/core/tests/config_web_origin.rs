//! Startup validation of `identity.web_origin` (rule V25, ADR-0018): Edge compares the `Origin` of a
//! browser with it, so it must be an origin and nothing more, and the session cookie must not cross
//! a network in the clear.

#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::unwrap_used,
    reason = "assertions in a test binary"
)]
#![allow(
    clippy::result_large_err,
    reason = "the loader closures return ConfigError; the size is the loader's, not ours"
)]

use figment::Figment;
use figment::providers::Serialized;
use platform_core::RuntimeRole;
use platform_core::config::{self, ConfigError, PlatformConfig};

fn load(origin: &str) -> Result<PlatformConfig, ConfigError> {
    let mut configured = PlatformConfig::defaults(RuntimeRole::Edge);
    configured.identity.web_origin = Some(origin.parse().expect("a URL"));
    config::load_from(
        RuntimeRole::Edge,
        Figment::from(Serialized::defaults(configured)),
    )
}

#[test]
fn the_web_origin_is_a_secure_origin_and_nothing_more() {
    for refused in [
        "http://app.example.org",
        "http://192.168.1.2:3000",
        "https://app.example.org/app",
        "https://app.example.org/?a=1",
        "https://app.example.org/#a",
        "https://owner@app.example.org",
        "ftp://app.example.org",
        "data:text/plain,a",
    ] {
        let Err(ConfigError::Invalid(found)) = load(refused) else {
            panic!("the web origin {refused} must be refused at start-up");
        };
        assert!(
            found.iter().any(|violation| {
                violation.key == "identity.web_origin"
                    && violation.env_var == "RATATOSKR__IDENTITY__WEB_ORIGIN"
            }),
            "the refusal of {refused} names the key: {found:?}"
        );
    }
    for accepted in [
        "https://app.example.org",
        "https://app.example.org:8443",
        "http://localhost:5173",
        "http://127.0.0.1:5173",
        "http://[::1]:5173",
    ] {
        load(accepted).unwrap_or_else(|error| panic!("{accepted} is valid: {error:?}"));
    }
}
