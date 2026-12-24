//! The social services that get sent links (rule V27).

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

const SERVICES: &str = "RATATOSKR__CAPTURES__SENT_LINK_SERVICES";

#[test]
fn a_service_for_sent_links_needs_its_route() {
    Jail::expect_with(|jail| {
        let loaded = config::load(RuntimeRole::Edge).expect("the defaults are valid");
        assert!(loaded.captures.sent_link_services.is_empty());

        jail.set_env("RATATOSKR__GATEWAY__ROUTES__THREADS__PREFIX", "/v1/threads");
        jail.set_env(
            "RATATOSKR__GATEWAY__ROUTES__THREADS__LISTENER",
            "127.0.0.1:8101",
        );
        jail.set_env("RATATOSKR__GATEWAY__ROUTES__THREADS__CLASS", "control");
        jail.set_env(SERVICES, r#"["threads"]"#);
        config::load(RuntimeRole::Edge).expect("a named service with its route");

        for refused in [r#"["x"]"#, r#"["threads","instagram"]"#] {
            jail.set_env(SERVICES, refused);
            let Err(ConfigError::Invalid(found)) = config::load(RuntimeRole::Edge) else {
                panic!("{refused} names a service without a route");
            };
            let [violation] = found.as_slice() else {
                panic!("one violation, got {found:?}");
            };
            assert_eq!(violation.env_var, SERVICES);
        }

        jail.set_env(SERVICES, r#"["tiktok"]"#);
        config::load(RuntimeRole::Edge).expect_err("an unknown service");
        Ok(())
    });
}

#[test]
fn the_file_root_is_absolute_and_apart_from_the_staging() {
    const ROOT: &str = "RATATOSKR__CAPTURES__FILE_ROOT";
    Jail::expect_with(|jail| {
        jail.set_env("RATATOSKR__ARCHIVE_STAGING__ROOT", "/srv/edge/staging");
        let loaded = config::load(RuntimeRole::Edge).expect("no file root is a valid choice");
        assert_eq!(loaded.captures.file_root, None);

        jail.set_env(ROOT, "/srv/blobs/ratatoskr-platform");
        config::load(RuntimeRole::Edge).expect("a directory of its own");

        for refused in ["blobs", "/srv/edge/staging/files", "/srv/edge"] {
            jail.set_env(ROOT, refused);
            let Err(ConfigError::Invalid(found)) = config::load(RuntimeRole::Edge) else {
                panic!("{refused} is no usable file root");
            };
            let [violation] = found.as_slice() else {
                panic!("one violation, got {found:?}");
            };
            assert_eq!(violation.env_var, ROOT);
        }
        Ok(())
    });
}
