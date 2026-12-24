//! The startup validation rules V1–V25 and the operator-facing failure report.
//!
//! Order at startup is strictly: extract, validate, initialise telemetry, bind listeners. Telemetry
//! is initialised *after* validation so that an invalid `log_filter` fails as a configuration
//! problem on stderr rather than inside subscriber setup, where nothing could report it.
//!
//! figment's own extraction is fail-fast, so the "report every problem" guarantee comes from this
//! pass and not from serde.

use std::borrow::Cow;
use std::fmt::Write as _;

use figment::error::Kind;
use tracing_subscriber::EnvFilter;

use crate::config::model::PlatformConfig;
use secrecy::ExposeSecret;

use crate::role::RuntimeRole;

mod sites;
mod web_origin;

/// One startup-rule violation.
///
/// `rule` is `&'static str`, and `key` and `env_var` are built only from literals or from a route
/// name that [`gateway_service`] has matched against its closed list. It is therefore STRUCTURALLY
/// IMPOSSIBLE for a supplied value to appear in a configuration failure report, so the report can
/// never echo a secret: the one place a map key reaches a report is the route table, and an
/// unrecognised route name is reported without being named. This is a property of the
/// constructors, not a rule someone has to remember.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Violation {
    /// The dotted configuration path, e.g. `public.bind`.
    pub key: Cow<'static, str>,
    /// The environment variable that sets it, e.g. `RATATOSKR__PUBLIC__BIND`. A rule about one
    /// entry of a map names that entry (`RATATOSKR__GATEWAY__ROUTES__CHATGPT__LISTENER`), so a
    /// report with several failed routes says which one each entry is about.
    pub env_var: Cow<'static, str>,
    /// What the rule requires, and the document that requires it.
    pub rule: &'static str,
}

/// The ceiling V6 puts on `drain_seconds + grace_seconds`.
///
/// Public because a supervisor's own stop timeout must EXCEED it: systemd's default
/// `TimeoutStopSec` is 90 seconds, so a configuration this rule accepts would be `SIGKILL`ed
/// thirty seconds into a drain it was told to perform. `deploy/systemd/*.service` sets a larger
/// value and a test compares the two, so raising this constant fails that test rather than
/// silently making every unit wrong.
pub const SHUTDOWN_CEILING_SECONDS: u64 = 120;

/// The key and variable of the public listener address, named by V1 and V2.
const PUBLIC_BIND: (&str, &str) = ("public.bind", "RATATOSKR__PUBLIC__BIND");

/// Applies V1–V25 and returns every violation found, in rule order.
pub(crate) fn validate(role: RuntimeRole, config: &PlatformConfig) -> Vec<Violation> {
    let mut found = Vec::new();

    // V1 — the role decides whether a public listener may exist at all (ARCHITECTURE.md S18).
    match (role.may_have_public_listener(), config.public.as_ref()) {
        (true, None) => found.push(Violation {
            key: PUBLIC_BIND.0.into(),
            env_var: PUBLIC_BIND.1.into(),
            rule: required_public_listener(role),
        }),
        (false, Some(_)) => found.push(Violation {
            key: PUBLIC_BIND.0.into(),
            env_var: PUBLIC_BIND.1.into(),
            rule: forbidden_public_listener(role),
        }),
        _ => {}
    }

    if let Some(public) = config.public.as_ref() {
        // V2 — one listener would silently win and /metrics would be published on the public port.
        if public.bind == config.admin.bind {
            found.push(Violation {
                key: PUBLIC_BIND.0.into(),
                env_var: PUBLIC_BIND.1.into(),
                rule: "must not equal admin.bind; the operator plane and the public surface are \
                       separate listeners (AGENTS.md)",
            });
        }

        // V3
        if !(1..=300).contains(&public.request_timeout_seconds) {
            found.push(Violation {
                key: "public.request_timeout_seconds".into(),
                env_var: "RATATOSKR__PUBLIC__REQUEST_TIMEOUT_SECONDS".into(),
                rule: "must be 1..=300 (ARCHITECTURE.md S5.2)",
            });
        }

        // V4
        if !(1024..=104_857_600).contains(&public.max_body_bytes) {
            found.push(Violation {
                key: "public.max_body_bytes".into(),
                env_var: "RATATOSKR__PUBLIC__MAX_BODY_BYTES".into(),
                rule: "must be 1024..=104857600 (ARCHITECTURE.md S14)",
            });
        }
    }

    // V5 — a bad filter otherwise silences every log line at the moment you need them.
    if EnvFilter::try_new(&config.telemetry.log_filter).is_err() {
        found.push(Violation {
            key: "telemetry.log_filter".into(),
            env_var: "RATATOSKR__TELEMETRY__LOG_FILTER".into(),
            rule: "must parse as a tracing-subscriber EnvFilter directive string, e.g. \
                   info,tower_http=info",
        });
    }

    // V6 — a total above the supervisor's stop timeout guarantees SIGKILL mid-request. systemd's
    // default is 90s, which is BELOW this ceiling, so `deploy/systemd/*.service` raises it and a
    // test compares the two (ADR-0013).
    let drain = config.shutdown.drain_seconds;
    let grace = config.shutdown.grace_seconds;
    if drain > 60 {
        found.push(Violation {
            key: "shutdown.drain_seconds".into(),
            env_var: "RATATOSKR__SHUTDOWN__DRAIN_SECONDS".into(),
            rule: "must be 0..=60, and drain_seconds + grace_seconds must not exceed 120",
        });
    }
    if !(1..=SHUTDOWN_CEILING_SECONDS).contains(&grace)
        || drain.saturating_add(grace) > SHUTDOWN_CEILING_SECONDS
    {
        found.push(Violation {
            key: "shutdown.grace_seconds".into(),
            env_var: "RATATOSKR__SHUTDOWN__GRACE_SECONDS".into(),
            rule: "must be 1..=120, and drain_seconds + grace_seconds must not exceed 120",
        });
    }

    found.extend(otlp_violations(config));

    found.extend(database_violations(config));
    found.extend(bus_violations(config));
    found.extend(identity_violations(config));
    found.extend(retention_violations(config));
    found.extend(limit_violations(config));
    found.extend(operations_violations(config));
    found.extend(gateway_violations(role, config));

    if !config.archive_staging.root.is_absolute() {
        found.push(Violation {
            key: "archive_staging.root".into(),
            env_var: "RATATOSKR__ARCHIVE_STAGING__ROOT".into(),
            rule: "must be an absolute private directory so staging never depends on process cwd",
        });
    }
    found.extend(archive_ceiling_violations(config));
    found.extend(staging_sweep_violations(config));
    found.extend(channel_digests_violations(role, config));
    found.extend(sites::gateway_peer_violations(config));

    found
}

/// The smallest archive ceiling worth configuring: one mebibyte.
const ARCHIVE_CEILING_MIN: u64 = 1_048_576;

/// The largest: ten gibibytes. Staging needs about twice the ceiling in free space per in-flight
/// archive, so a ceiling beyond this is a decision about the disk and not a typo.
const ARCHIVE_CEILING_MAX: u64 = 10_737_418_240;

/// V21 — the archive ceiling is its own setting, bounded on both sides.
fn archive_ceiling_violations(config: &PlatformConfig) -> Vec<Violation> {
    if (ARCHIVE_CEILING_MIN..=ARCHIVE_CEILING_MAX)
        .contains(&config.archive_staging.max_archive_bytes)
    {
        return Vec::new();
    }
    vec![Violation {
        key: "archive_staging.max_archive_bytes".into(),
        env_var: "RATATOSKR__ARCHIVE_STAGING__MAX_ARCHIVE_BYTES".into(),
        rule: "must be 1048576..=10737418240 bytes (V21); staging needs about twice this much \
               free space per in-flight archive",
    }]
}

/// The shortest staging sweep interval: thirty seconds. A sweep lists the root and runs one query, so
/// a faster loop spends the Pi's disk on a decision nothing needs.
const STAGING_SWEEP_MIN_SECONDS: u64 = 30;

/// The longest: one hour. Beyond it a root that filled stays unready for longer than a client's
/// retry budget, and an upload session (24 hours) would be reaped a day late.
const STAGING_SWEEP_MAX_SECONDS: u64 = 3600;

/// V23 — the staging reaper's interval is bounded on both sides.
fn staging_sweep_violations(config: &PlatformConfig) -> Vec<Violation> {
    if (STAGING_SWEEP_MIN_SECONDS..=STAGING_SWEEP_MAX_SECONDS)
        .contains(&config.archive_staging.sweep_interval_seconds)
    {
        return Vec::new();
    }
    vec![Violation {
        key: "archive_staging.sweep_interval_seconds".into(),
        env_var: "RATATOSKR__ARCHIVE_STAGING__SWEEP_INTERVAL_SECONDS".into(),
        rule: "must be 30..=3600 seconds (V23); the staging reaper runs this often",
    }]
}

/// The port the channel-digests API listens on (`docs/DEPLOYMENT_TARGET.md`).
const CHANNEL_DIGESTS_PORT: u16 = 8098;

/// The longest bearer secret accepted.
const CHANNEL_DIGESTS_SECRET_MAX_BYTES: usize = 4096;

/// V22 — the channel-digests API is a loopback listener on its allocated port plus a bearer secret,
/// and only Edge talks to it. Both members come together: figment already refuses a secret with no
/// listener, and an empty secret is how a listener with none arrives here.
fn channel_digests_violations(role: RuntimeRole, config: &PlatformConfig) -> Vec<Violation> {
    let Some(digests) = &config.channel_digests else {
        return Vec::new();
    };
    let mut found = Vec::new();
    if role != RuntimeRole::Edge {
        found.push(Violation {
            key: "channel_digests".into(),
            env_var: "RATATOSKR__CHANNEL_DIGESTS__LISTENER".into(),
            rule: "may be configured only for ratatoskr-edge; no other role reads digests (V22)",
        });
    }
    if !digests.listener.ip().is_loopback() || digests.listener.port() != CHANNEL_DIGESTS_PORT {
        found.push(Violation {
            key: "channel_digests.listener".into(),
            env_var: "RATATOSKR__CHANNEL_DIGESTS__LISTENER".into(),
            rule: "must be a loopback address on port 8098, the channel-digests API (V22)",
        });
    }
    let secret_length = digests.service_secret.expose_secret().len();
    if secret_length == 0 || secret_length > CHANNEL_DIGESTS_SECRET_MAX_BYTES {
        found.push(Violation {
            key: "channel_digests.service_secret".into(),
            env_var: "RATATOSKR__CHANNEL_DIGESTS__SERVICE_SECRET".into(),
            rule: "must be 1..=4096 bytes and set together with the listener (V22)",
        });
    }
    found
}

/// V20 — Edge is the only public composition point, and each joined service has one canonical
/// prefix and loopback port from the workspace deployment contract.
fn gateway_violations(role: RuntimeRole, config: &PlatformConfig) -> Vec<Violation> {
    let mut found = Vec::new();
    if role != RuntimeRole::Edge && !config.gateway.routes.is_empty() {
        found.push(Violation {
            key: "gateway.routes".into(),
            env_var: "RATATOSKR__GATEWAY__ROUTES".into(),
            rule: "may be configured only for ratatoskr-edge; clients reach domain APIs through Edge",
        });
    }

    let mut prefixes = std::collections::BTreeSet::new();
    found.extend(gateway_budget_violations(&config.gateway.budgets));
    let chatgpt = config.gateway.routes.contains_key("chatgpt");
    let claude = config.gateway.routes.contains_key("claude");
    if chatgpt != claude {
        found.push(Violation {
            key: "gateway.routes.archive_receivers".into(),
            env_var: "RATATOSKR__GATEWAY__ROUTES".into(),
            rule: "must configure both canonical ChatGPT and Claude archive receivers or neither",
        });
    }
    for (service, route) in &config.gateway.routes {
        gateway_route_violations(config, service, route, &mut found, &mut prefixes);
    }
    found
}

fn gateway_budget_violations(budgets: &crate::config::GatewayRouteBudgets) -> Vec<Violation> {
    let mut found = Vec::new();
    for (key, env_var, budget) in [
        (
            "gateway.budgets.control",
            "RATATOSKR__GATEWAY__BUDGETS__CONTROL",
            budgets.control,
        ),
        (
            "gateway.budgets.stream",
            "RATATOSKR__GATEWAY__BUDGETS__STREAM",
            budgets.stream,
        ),
        (
            "gateway.budgets.transfer",
            "RATATOSKR__GATEWAY__BUDGETS__TRANSFER",
            budgets.transfer,
        ),
    ] {
        if !(1024..=104_857_600).contains(&budget.max_body_bytes) {
            found.push(Violation {
                key: key.into(),
                env_var: env_var.into(),
                rule: "must be 1024..=104857600 for every gateway route class",
            });
        }
        if !(1..=300).contains(&budget.response_timeout_seconds) {
            found.push(Violation {
                key: key.into(),
                env_var: env_var.into(),
                rule: "must be 1..=300 for every gateway route class",
            });
        }
    }
    found
}

/// A violation of one field of one gateway route (XR-021 R3-13). `route` is the route name when it
/// is one of the closed list, and then the key and the variable name it
/// (`gateway.routes.chatgpt.listener`, `RATATOSKR__GATEWAY__ROUTES__CHATGPT__LISTENER`); for an
/// unrecognised name it is `None` and the report carries the table-level key without echoing the
/// name. `field` is the lowercase member name.
fn route_violation(route: Option<&str>, field: &'static str, rule: &'static str) -> Violation {
    match route {
        Some(route) => Violation {
            key: format!("gateway.routes.{route}.{field}").into(),
            env_var: format!(
                "RATATOSKR__GATEWAY__ROUTES__{}__{}",
                route.to_ascii_uppercase(),
                field.to_ascii_uppercase()
            )
            .into(),
            rule,
        },
        None => Violation {
            key: format!("gateway.routes.{field}").into(),
            env_var: "RATATOSKR__GATEWAY__ROUTES".into(),
            rule,
        },
    }
}

fn gateway_route_violations(
    config: &PlatformConfig,
    service: &str,
    route: &crate::config::GatewayRouteConfig,
    found: &mut Vec<Violation>,
    prefixes: &mut std::collections::BTreeSet<String>,
) {
    let known = gateway_service(service);
    let name = known.map(|_| service);
    if !prefixes.insert(route.prefix.clone()) {
        found.push(route_violation(
            name,
            "prefix",
            "must be unique across the gateway route table",
        ));
    }
    if route.class.is_none() {
        found.push(route_violation(
            name,
            "class",
            "must select control, stream, or transfer so Edge can enforce a finite budget",
        ));
    }
    let Some((prefix, port)) = known else {
        found.push(route_violation(
            None,
            "service",
            "must name one of knowledge, github, vault, social, ai, chatgpt, claude, notes, sites",
        ));
        return;
    };
    if route.prefix != prefix {
        found.push(route_violation(
            name,
            "prefix",
            "must be the service's unique canonical /v1 prefix",
        ));
    }
    if !route.listener.ip().is_loopback() || route.listener.port() != port {
        found.push(route_violation(
            name,
            "listener",
            "must be the service's allocated loopback listener from DEPLOYMENT_TARGET.md",
        ));
    }
    if route.capabilities_path != "/v1/capabilities" {
        found.push(route_violation(
            name,
            "capabilities_path",
            "must be /v1/capabilities so aggregation reads the service-owned document",
        ));
    }
    if route.archive_receipt_path != "/v1/ai-archives/receipt" {
        found.push(route_violation(
            name,
            "archive_receipt_path",
            "must be /v1/ai-archives/receipt so archive delivery has one bounded service-owned path",
        ));
    }
    // A sub-path limit is never above the transfer budget, so a smaller budget would lower it.
    let largest = crate::config::GATEWAY_TRANSFER_PATHS
        .iter()
        .filter(|(owner, _, _)| *owner == service)
        .filter_map(|(_, _, limit)| *limit)
        .max();
    if largest.is_some_and(|limit| config.gateway.budgets.transfer.max_body_bytes < limit) {
        found.push(Violation {
            key: "gateway.budgets.transfer.max_body_bytes".into(),
            env_var: "RATATOSKR__GATEWAY__BUDGETS__TRANSFER__MAX_BODY_BYTES".into(),
            rule: "must hold the largest body limit of a sub-path of a configured route",
        });
    }
    if let (Some(public), Some(class)) = (config.public.as_ref(), route.class) {
        let mut budget = config.gateway.budgets.for_class(class);
        // A sub-path that carries bytes takes the transfer budget inside a route of another class.
        if crate::config::GATEWAY_TRANSFER_PATHS
            .iter()
            .any(|(owner, _, _)| *owner == service)
        {
            let transfer = config.gateway.budgets.transfer;
            budget.max_body_bytes = budget.max_body_bytes.max(transfer.max_body_bytes);
            budget.response_timeout_seconds = budget
                .response_timeout_seconds
                .max(transfer.response_timeout_seconds);
        }
        if public.max_body_bytes < budget.max_body_bytes {
            found.push(Violation {
                key: "public.max_body_bytes".into(),
                env_var: "RATATOSKR__PUBLIC__MAX_BODY_BYTES".into(),
                rule: "must be at least the largest configured gateway route body budget",
            });
        }
        if public.request_timeout_seconds < budget.response_timeout_seconds {
            found.push(Violation {
                key: "public.request_timeout_seconds".into(),
                env_var: "RATATOSKR__PUBLIC__REQUEST_TIMEOUT_SECONDS".into(),
                rule: "must be at least the largest configured gateway response-header budget",
            });
        }
    }
}

fn gateway_service(service: &str) -> Option<(&'static str, u16)> {
    match service {
        "knowledge" => Some(("/v1/k", 8091)),
        "github" => Some(("/v1/gh", 8092)),
        "vault" => Some(("/v1/vault", 8093)),
        "social" => Some(("/v1/social", 8094)),
        "ai" => Some(("/v1/ai", 8095)),
        "chatgpt" => Some(("/v1/chatgpt", 8096)),
        "claude" => Some(("/v1/claude", 8097)),
        "notes" => Some(("/v1/notes", 8099)),
        "sites" => Some(("/v1/sites", 8100)),
        _ => None,
    }
}

/// V19 — the reconciliation rule (ADR-0014).
///
/// The floor is an hour, not a minute: below it, one slow worker report or one broker blip would
/// fail work that is merely slow, and the window is the one knob between an operator and every
/// long-running operation in the deployment. Zero is refused outright, not read as disabled — the
/// V18 argument applies verbatim, and "disabled" is spelled by setting the ceiling.
fn operations_violations(config: &PlatformConfig) -> Vec<Violation> {
    let mut found = Vec::new();
    if !(3600..=2_592_000).contains(&config.operations.stale_after_seconds) {
        found.push(Violation {
            key: "operations.stale_after_seconds".into(),
            env_var: "RATATOSKR__OPERATIONS__STALE_AFTER_SECONDS".into(),
            rule: "must be 3600..=2592000; zero harvests every unterminated operation rather than \
                   disabling the reaper",
        });
    }
    found
}

/// V18 — the limit rules.
///
/// Both bounds are refused at zero rather than treated as "unlimited". A limit of zero reads as
/// "off" to whoever typed it and behaves as "refuse everything" in the code, and there is no
/// spelling of that misunderstanding this repository wants to serve.
fn limit_violations(config: &PlatformConfig) -> Vec<Violation> {
    let mut found = Vec::new();
    let Some(public) = config.public.as_ref() else {
        return found;
    };
    if !(1..=4096).contains(&public.max_concurrent_requests) {
        found.push(Violation {
            key: "public.max_concurrent_requests".into(),
            env_var: "RATATOSKR__PUBLIC__MAX_CONCURRENT_REQUESTS".into(),
            rule: "must be 1..=4096; zero refuses every request rather than disabling the limit",
        });
    }
    if !(1..=100_000).contains(&public.actor_requests_per_minute) {
        found.push(Violation {
            key: "public.actor_requests_per_minute".into(),
            env_var: "RATATOSKR__PUBLIC__ACTOR_REQUESTS_PER_MINUTE".into(),
            rule: "must be 1..=100000; zero refuses every request rather than disabling the limit",
        });
    }
    found
}

/// V17 — the retention rules.
///
/// One rule, and it is a coupling between two subsystems that would otherwise never meet: the inbox
/// is what stops a redelivered event being applied twice after `JetStream`'s own duplicate window
/// has passed, so a window that expires BEFORE the stream does deletes the record while the message
/// it refuses is still redeliverable. The failure is silent and it is a double-applied event.
///
/// The other three windows have no such coupling and no rule: a shorter audit window is a policy
/// choice somebody is entitled to make, and the floor of zero is enforced by the type.
fn retention_violations(config: &PlatformConfig) -> Vec<Violation> {
    let mut found = Vec::new();
    if config.retention.inbox_days < crate::config::model::EVENT_RETENTION_DAYS {
        found.push(Violation {
            key: "retention.inbox_days".into(),
            env_var: "RATATOSKR__RETENTION__INBOX_DAYS".into(),
            rule: "must be at least as long as the event stream keeps a message, or the inbox \
                   forgets a message the bus can still redeliver",
        });
    }
    found
}

/// V14, V15 and V25 — the identity rules.
///
/// Both refuse at startup what would otherwise be discovered at the first request, by a person
/// trying to sign in, as an authentication failure that names nothing.
fn identity_violations(config: &PlatformConfig) -> Vec<Violation> {
    let mut found = Vec::new();

    // V14 — an Ed25519 public key is 32 bytes. A key that is truncated, hex-encoded or accidentally
    // a PRIVATE key does not decode to 32, and every assertion would then fail verification, which
    // looks exactly like an attack rather than like a typo.
    if let Some(key) = config.identity.assertion_key.as_deref() {
        let decoded = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, key);
        if !decoded.is_ok_and(|bytes| bytes.len() == 32) {
            found.push(Violation {
                key: "identity.assertion_key".into(),
                env_var: "RATATOSKR__IDENTITY__ASSERTION_KEY".into(),
                rule: "must be a base64 Ed25519 PUBLIC key decoding to exactly 32 bytes (ADR-0011)",
            });
        }
    }

    // V15 — the browser is sent here after a provider callback, so it is a navigation target and
    // must be one a browser will follow.
    if let Some(url) = config.identity.oauth_completion_url.as_ref()
        && (!matches!(url.scheme(), "http" | "https") || url.host().is_none())
    {
        found.push(Violation {
            key: "identity.oauth_completion_url".into(),
            env_var: "RATATOSKR__IDENTITY__OAUTH_COMPLETION_URL".into(),
            rule: "must be an http or https URL with a host; a browser is redirected to it",
        });
    }

    found.extend(web_origin::violations(config));
    found
}

/// V7 to V10 — the OTLP exporter rules.
///
/// Extracted for the same reason as the database and bus rules: one subsystem, one function, and
/// [`validate`] stays inside the workspace's function-length lint.
fn otlp_violations(config: &PlatformConfig) -> Vec<Violation> {
    let mut found = Vec::new();
    if let Some(otlp) = config.telemetry.otlp.as_ref() {
        // V7
        let scheme_ok = matches!(otlp.endpoint.scheme(), "http" | "https");
        if !scheme_ok || otlp.endpoint.host().is_none() {
            found.push(Violation {
                key: "telemetry.otlp.endpoint".into(),
                env_var: "RATATOSKR__TELEMETRY__OTLP__ENDPOINT".into(),
                rule: "must be an http or https URL with a host",
            });
        }

        // V8
        if !(1..=60).contains(&otlp.timeout_seconds) {
            found.push(Violation {
                key: "telemetry.otlp.timeout_seconds".into(),
                env_var: "RATATOSKR__TELEMETRY__OTLP__TIMEOUT_SECONDS".into(),
                rule: "must be 1..=60",
            });
        }

        // V9 — a header name containing a control character is a request-splitting primitive.
        if !otlp.headers.keys().all(|name| is_header_name(name)) {
            found.push(Violation {
                key: "telemetry.otlp.headers".into(),
                env_var: "RATATOSKR__TELEMETRY__OTLP__HEADERS__<NAME>".into(),
                rule: "every header name must match ^[a-z0-9-]{1,64}$",
            });
        }

        // V10 — `Url` is the second credential carrier in this struct, and the only one that is not
        // a `SecretString`: its `Debug` prints `username`, `password` and `query` as plain fields,
        // and the whole configuration is rendered with `Debug` into the effective-configuration
        // INFO line and into `check-config`'s output. `https://<token>@collector` and
        // `?access_token=…` are the standard forms for several OTLP vendors, so this is a hole an
        // operator falls into by following a vendor's own instructions. The header map is the one
        // place a collector credential may live (AGENTS.md; SECURITY.md "redact secrets").
        if !otlp.endpoint.username().is_empty()
            || otlp.endpoint.password().is_some()
            || otlp.endpoint.query().is_some()
        {
            found.push(Violation {
                key: "telemetry.otlp.endpoint".into(),
                env_var: "RATATOSKR__TELEMETRY__OTLP__ENDPOINT".into(),
                rule: "must not embed a user name, a password or a query string; a collector \
                       credential belongs in telemetry.otlp.headers, which cannot be printed \
                       (SECURITY.md)",
            });
        }
    }

    found
}

/// V13 and V16 — the bus rules.
///
/// Extracted for the same reason as the database rules: [`validate`] stays inside the workspace's
/// function-length lint, and the split follows a subsystem boundary rather than a line count.
fn bus_violations(config: &PlatformConfig) -> Vec<Violation> {
    let mut found = Vec::new();
    let Some(bus) = &config.bus else {
        return found;
    };

    if !matches!(bus.url.scheme(), "nats" | "tls" | "ws" | "wss") {
        found.push(Violation {
            key: "bus.url".into(),
            env_var: "RATATOSKR__BUS__URL".into(),
            rule: "must be a nats://, tls://, ws:// or wss:// URL",
        });
    }

    // The same credential-in-a-URL hole rule V10 closes for the collector. A NATS URL prints in the
    // effective-configuration line, so a credential in it is a credential in the log.
    if !bus.url.username().is_empty() || bus.url.password().is_some() {
        found.push(Violation {
            key: "bus.url".into(),
            env_var: "RATATOSKR__BUS__URL".into(),
            rule: "must not embed a user name or a password; a bus credential belongs in a \
                   credentials file read by path (SECURITY.md)",
        });
    }

    // V16 — the credential file, checked here rather than at connect time because
    // `<binary> check-config` is what a systemd unit runs before ExecStart, and "the seed file is
    // not there" is the most likely thing to be wrong about a fresh host. A relative path would
    // resolve against the unit's WorkingDirectory, which is host state no repository owns and
    // which a reflash resets.
    if let Some(path) = bus.nkey_seed_path.as_deref() {
        if !path.is_absolute() {
            found.push(Violation {
                key: "bus.nkey_seed_path".into(),
                env_var: "RATATOSKR__BUS__NKEY_SEED_PATH".into(),
                rule: "must be an absolute path; a relative one resolves against the unit's \
                       working directory",
            });
        } else if std::fs::File::open(path).is_err() {
            // OPENED, not merely present. `is_file()` was the first version and it passes on a file
            // this process cannot read — which is exactly what happened on the deployment target at
            // milestone 10: the seed was `0640 root:ratatoskr-edge`, the unit put the process in a
            // different group, `check-config` reported the configuration valid, and the process then
            // died at startup with "the bus credential could not be read". A rule that answers "is
            // it there?" when the question is "can this process start?" is a rule that passes at the
            // one moment it exists to fail.
            found.push(Violation {
                key: "bus.nkey_seed_path".into(),
                env_var: "RATATOSKR__BUS__NKEY_SEED_PATH".into(),
                rule: "must name a file this process can READ, holding its NATS nkey seed; a \
                       permission failure here is usually the unit's Group= (deploy/nats/README.md)",
            });
        }
    }

    found
}

/// V11 and V12 — the database rules.
///
/// Extracted so [`validate`] stays inside the workspace's function-length lint. The split is along
/// the subsystem boundary rather than an arbitrary line count, so the next rule has an obvious home.
fn database_violations(config: &PlatformConfig) -> Vec<Violation> {
    let mut found = Vec::new();

    // V11 — the pool bounds. A pool larger than the server's own `max_connections` divided by the
    // number of roles is an outage the first time all three scale out together, and an acquire
    // timeout at or above the public request timeout hides pool saturation behind a request
    // timeout, which points the investigation at the wrong subsystem.
    let Some(database) = &config.database else {
        return found;
    };

    {
        if !(1..=100).contains(&database.max_connections) {
            found.push(Violation {
                key: "database.max_connections".into(),
                env_var: "RATATOSKR__DATABASE__MAX_CONNECTIONS".into(),
                rule: "must be 1..=100",
            });
        }

        if !(1..=30).contains(&database.acquire_timeout_seconds) {
            found.push(Violation {
                key: "database.acquire_timeout_seconds".into(),
                env_var: "RATATOSKR__DATABASE__ACQUIRE_TIMEOUT_SECONDS".into(),
                rule: "must be 1..=30",
            });
        }

        // V12 — the scheme. `postgres://` and `postgresql://` are the two sqlx accepts; anything
        // else fails at connect time, which is after the process has already reported itself
        // started. A configuration error must be a startup error.
        let url = database.url.expose_secret();
        if !(url.starts_with("postgres://") || url.starts_with("postgresql://")) {
            found.push(Violation {
                key: "database.url".into(),
                env_var: "RATATOSKR__DATABASE__URL".into(),
                rule: "must be a postgres:// or postgresql:// URL",
            });
        }
    }

    found
}

/// The V1 message for a role that must never open a public listener.
const fn forbidden_public_listener(role: RuntimeRole) -> &'static str {
    match role {
        // The first two are unreachable while both roles may listen publicly; kept exhaustive so a
        // new role must state its own rule text rather than inherit somebody else's.
        RuntimeRole::Edge => "the edge role must not open a public listener (ARCHITECTURE.md S18)",
        RuntimeRole::Ingest => {
            "the ingest role must not open a public listener (ARCHITECTURE.md S9)"
        }
        RuntimeRole::Scheduler => {
            "the scheduler role must not open a public listener (ARCHITECTURE.md S18)"
        }
    }
}

/// V1's other half: the roles that MUST listen publicly, and why each of them must.
const fn required_public_listener(role: RuntimeRole) -> &'static str {
    match role {
        RuntimeRole::Edge => "the edge role requires a public listener (ARCHITECTURE.md S18)",
        RuntimeRole::Ingest => {
            "the ingest role requires a public listener; a webhook source reaches it from outside \
             (ARCHITECTURE.md S9)"
        }
        // Unreachable: the scheduler may not have one, so it can never be missing one.
        RuntimeRole::Scheduler => {
            "the scheduler role must not open a public listener (ARCHITECTURE.md S18)"
        }
    }
}

/// `^[a-z0-9-]{1,64}$`, spelled without a regular-expression dependency.
fn is_header_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// The operator-facing report for a set of violations. One block per problem, stable order, no
/// supplied values.
pub(crate) fn report_invalid(role: RuntimeRole, violations: &[Violation]) -> String {
    let plural = if violations.len() == 1 { "" } else { "s" };
    let mut out = format!(
        "{}: refusing to start; {} configuration problem{plural}.\n\n",
        role.binary_name(),
        violations.len(),
    );
    for violation in violations {
        let _ = writeln!(
            out,
            "  {}\n      {}\n      {}\n",
            violation.key, violation.env_var, violation.rule
        );
    }
    push_footer(&mut out, role);
    out
}

/// The operator-facing report for an extraction failure.
///
/// figment's message is deliberately NOT interpolated: it can quote the supplied value, and a
/// configuration report that echoes a value can echo a secret. Only keys are named.
pub(crate) fn report_unreadable(role: RuntimeRole, error: &figment::Error) -> String {
    let mut out = format!(
        "{}: refusing to start; the configuration could not be read.\n\n",
        role.binary_name(),
    );
    for problem in error.clone() {
        let key = key_of(&problem);
        let _ = writeln!(
            out,
            "  {key}\n      {}\n      {}\n",
            env_var_of(&key),
            reason_of(&problem),
        );
    }
    push_footer(&mut out, role);
    out
}

/// The two closing lines every report ends with.
fn push_footer(out: &mut String, role: RuntimeRole) {
    let _ = write!(
        out,
        "Supplied values are never echoed.\nValidate without starting: {} check-config\n",
        role.binary_name(),
    );
}

/// The dotted key an extraction failure is about; keys are safe to print, values are not.
fn key_of(error: &figment::Error) -> String {
    let path = error.path.join(".");
    match &error.kind {
        // figment reports a missing member under its PARENT's path, so the path alone names a key
        // the operator supplied correctly and an environment variable that cannot set the missing
        // field. Appending the member's own name is what makes the block actionable:
        // `telemetry.otlp.endpoint` / `RATATOSKR__TELEMETRY__OTLP__ENDPOINT`, not `telemetry.otlp`.
        Kind::MissingField(name) if path.is_empty() => name.to_string(),
        Kind::MissingField(name) => format!("{path}.{name}"),
        _ if !path.is_empty() => path,
        Kind::UnknownField(name, _) => name.clone(),
        _ => "(the provider did not report a key)".to_owned(),
    }
}

/// The environment variable a dotted key is set by.
fn env_var_of(key: &str) -> String {
    format!("RATATOSKR__{}", key.replace('.', "__").to_uppercase())
}

/// What went wrong, in terms that never quote the supplied value.
fn reason_of(error: &figment::Error) -> &'static str {
    match &error.kind {
        Kind::UnknownField(_, _) => "is not a configuration key of this process",
        Kind::MissingField(_) => "is required and was not supplied",
        _ => "could not be read as the type of this field",
    }
}
