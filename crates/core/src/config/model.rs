//! The typed configuration tree.
//!
//! One shape for all three roles. Role-specific requirements are validation rules
//! (`crate::config::validate`), not separate types.

use std::collections::{BTreeMap, BTreeSet};
use std::net::SocketAddr;
use std::path::PathBuf;

use secrecy::SecretString;
use url::Url;

/// Everything a Platform binary must know before it can serve.
///
/// One shape for all three roles; role-specific requirements are validation rules, not separate
/// types, so there is one thing to document and one thing to test.
///
/// `Serialize` exists for exactly one reason — it seeds the built-in defaults provider.
/// The one secret member is `#[serde(skip_serializing)]`, so a default can never carry a secret and
/// a serialized configuration can never leak one.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlatformConfig {
    /// The operator listener. Every role binds one.
    pub admin: AdminConfig,

    /// The public listener. Present for `Edge` only at milestone 1 (rule V1).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public: Option<PublicConfig>,

    /// The loopback domain-service APIs that Edge composes into its public listener.
    #[serde(default)]
    pub gateway: GatewayConfig,

    /// Private durable storage for incomplete AI archive transfers.
    #[serde(default)]
    pub archive_staging: ArchiveStagingConfig,

    /// The loopback channel-digests API behind the digest read routes. Absent means those routes
    /// answer `UpstreamUnavailable` while the command routes keep working (rule V22).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel_digests: Option<ChannelDigestsConfig>,

    /// The `PostgreSQL` connection. Optional until the first route that reads persisted data, which
    /// is milestone 5; a binary configured without it starts, serves its probes, and reports no
    /// database check. That is deliberately not "degraded": at milestone 2 and 3 no request path
    /// touches the database, so claiming degradation would make readiness lie in the safe direction,
    /// which is still a lie.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub database: Option<DatabaseConfig>,

    /// The event bus. Optional: milestones 1 to 5 ran without one, and a developer polling
    /// `/v1/operations` needs no broker. A deployment without it accumulates commands nobody
    /// publishes, which the process warns about at startup rather than discovering later.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bus: Option<BusConfig>,

    /// What this deployment needs to authenticate people through another service.
    ///
    /// Always present, with every member optional: a deployment without Telegram, browser
    /// or passkey sign-in configures nothing here, and the routes that need one of them then refuse
    /// rather than half-work.
    #[serde(default)]
    pub identity: IdentityConfig,

    /// How long each mechanical table is kept. Always present; every member has a default.
    #[serde(default)]
    pub retention: RetentionConfig,

    /// How the operation projection reconciles work that stopped showing signs of life.
    /// Always present; every member has a default (ADR-0014).
    #[serde(default)]
    pub operations: OperationsConfig,

    /// Where captures go. Always present; every member has a default.
    #[serde(default)]
    pub captures: CapturesConfig,

    /// The feeds that users follow. Always present; every member has a default.
    #[serde(default)]
    pub feeds: FeedsConfig,

    /// Domain-service identities allowed to register recurring schedules.
    #[serde(default)]
    pub scheduling: SchedulingConfig,

    /// What Edge knows about the sites gateway. Always present; every member has a default.
    #[serde(default)]
    pub sites: SitesConfig,

    /// The two phases of a graceful stop.
    pub shutdown: ShutdownConfig,

    /// Logging, filtering and span export.
    pub telemetry: TelemetryConfig,
}

/// Where Edge reaches the `ratatoskr-channel-digests` API, and the bearer it presents.
///
/// Both members or neither (rule V22): a listener with no secret would send unauthenticated
/// requests the service refuses, and a secret with no listener has nowhere to go.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChannelDigestsConfig {
    /// `RATATOSKR__CHANNEL_DIGESTS__LISTENER`. A loopback address on port 8098.
    pub listener: SocketAddr,

    /// `RATATOSKR__CHANNEL_DIGESTS__SERVICE_SECRET`. Equals the service's
    /// `RATATOSKR__AUTH__SERVICE_SECRET`. Not Debug-printable and never serialized, so neither a
    /// log line nor `check-config` can carry it.
    #[serde(default, skip_serializing)]
    pub service_secret: SecretString,
}

/// The private filesystem root used only for incomplete AI archive transfers.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArchiveStagingConfig {
    /// Absolute directory that survives Edge restart.
    pub root: PathBuf,
    /// The largest archive Edge accepts for preparation, in bytes (rule V21).
    ///
    /// Its own limit, not the transfer budget's: the budget bounds one request body, and an archive
    /// arrives as many chunk requests, so the two have nothing to do with each other. An archive needs
    /// about twice its own size in free space, for the chunks and for the copy that the receiver
    /// stores on the same volume; Edge checks that for each archive and not for this limit.
    #[serde(default = "default_max_archive_bytes")]
    pub max_archive_bytes: u64,
    /// Seconds between two sweeps of the staging reaper (rule V23).
    ///
    /// The reaper removes the staging of expired, failed, finalized and abandoned transfers and
    /// re-evaluates the staging readiness. Five minutes by default: a session lives 24 hours, so a
    /// sweep minutes late frees the same bytes, while a root that fills or goes read-only is noticed
    /// within one interval.
    #[serde(default = "default_sweep_interval_seconds")]
    pub sweep_interval_seconds: u64,
}

/// The default sweep interval: five minutes.
const DEFAULT_STAGING_SWEEP_INTERVAL_SECONDS: u64 = 300;

const fn default_sweep_interval_seconds() -> u64 {
    DEFAULT_STAGING_SWEEP_INTERVAL_SECONDS
}

/// The default archive ceiling: 10 GiB, the smaller of the limits of the two importers.
pub const DEFAULT_MAX_ARCHIVE_BYTES: u64 = 10_737_418_240;

const fn default_max_archive_bytes() -> u64 {
    DEFAULT_MAX_ARCHIVE_BYTES
}

impl Default for ArchiveStagingConfig {
    fn default() -> Self {
        Self {
            root: PathBuf::from("/tmp/ratatoskr-platform-ai-archive-staging"),
            max_archive_bytes: DEFAULT_MAX_ARCHIVE_BYTES,
            sweep_interval_seconds: DEFAULT_STAGING_SWEEP_INTERVAL_SECONDS,
        }
    }
}

/// The route table and its class budgets for Edge's domain-service gateway.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct GatewayConfig {
    /// One route per bounded-context service, keyed by its stable service name.
    #[serde(default)]
    pub routes: BTreeMap<String, GatewayRouteConfig>,
    /// Finite body and response-header budgets selected by each route's traffic class.
    #[serde(default)]
    pub budgets: GatewayRouteBudgets,
}

/// The three bounded traffic budgets Edge understands.
///
/// A service picks a class rather than independently inventing limits. That preserves a small,
/// reviewable deployment surface while still making the actual limits explicit configuration.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GatewayRouteBudgets {
    /// Small control-plane calls.
    #[serde(default = "default_gateway_control_budget")]
    pub control: GatewayRouteBudget,
    /// Server-sent event streams. The timeout covers response headers, not the open event body.
    #[serde(default = "default_gateway_stream_budget")]
    pub stream: GatewayRouteBudget,
    /// Resumable uploads and downloads.
    #[serde(default = "default_gateway_transfer_budget")]
    pub transfer: GatewayRouteBudget,
}

impl Default for GatewayRouteBudgets {
    fn default() -> Self {
        Self {
            control: default_gateway_control_budget(),
            stream: default_gateway_stream_budget(),
            transfer: default_gateway_transfer_budget(),
        }
    }
}

/// One route-class request body and response-header budget.
#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GatewayRouteBudget {
    /// The largest request body this class may forward without buffering it.
    pub max_body_bytes: u64,
    /// The maximum wait for downstream response headers. A streaming response body is not timed out.
    pub response_timeout_seconds: u64,
}

/// The sub-paths of a route that carry bytes, as `(service, path below the route prefix, body
/// limit)`. They use the `transfer` budget whatever the class of their route: Edge serves each one
/// with the transfer body limit and waits for its answer under the transfer timeout, and the
/// validation checks the public limits against the transfer budget for each service named here.
///
/// A body limit is the largest body that the service takes at that path and below it. The proxy
/// refuses a larger body with `413`, so the service never answers it with a refusal that is not an
/// error envelope. The limit is never above the transfer budget, and the validation refuses a
/// transfer budget below the largest limit of a configured route. The notes limits are
/// `MAX_BATCH_BYTES` and `MAX_MANIFEST_BYTES` of its channel routes, and `CHUNK_SIZE_MAX_BYTES` of
/// the shared transfer contract. The sites deploy path carries a bounded JSON proof; the Sites
/// service fetches and bounds the archive separately. Its transfer deadline covers verification.
pub const GATEWAY_TRANSFER_PATHS: [(&str, &str, Option<u64>); 6] = [
    ("notes", "/connections/{connection}/blobs", None),
    (
        "notes",
        "/connections/{connection}/blobs/{token}/chunks/{index}",
        Some(16 * 1024 * 1024),
    ),
    (
        "notes",
        "/connections/{connection}/changes",
        Some(2 * 1024 * 1024),
    ),
    (
        "notes",
        "/connections/{connection}/manifest",
        Some(32 * 1024 * 1024),
    ),
    ("sites", "/{site}/deploys", Some(1_048_576)),
    ("sites", "/{site}/drafts/sources/{source_ref}/blobs", None),
];

impl GatewayRouteBudgets {
    /// The budget selected by one route class.
    #[must_use]
    pub const fn for_class(&self, class: GatewayRouteClass) -> GatewayRouteBudget {
        match class {
            GatewayRouteClass::Control => self.control,
            GatewayRouteClass::Stream => self.stream,
            GatewayRouteClass::Transfer => self.transfer,
        }
    }
}

const fn default_gateway_control_budget() -> GatewayRouteBudget {
    GatewayRouteBudget {
        max_body_bytes: 1_048_576,
        response_timeout_seconds: 15,
    }
}

const fn default_gateway_stream_budget() -> GatewayRouteBudget {
    GatewayRouteBudget {
        max_body_bytes: 1_048_576,
        response_timeout_seconds: 300,
    }
}

const fn default_gateway_transfer_budget() -> GatewayRouteBudget {
    GatewayRouteBudget {
        max_body_bytes: 104_857_600,
        response_timeout_seconds: 300,
    }
}

/// One loopback domain-service API Edge may proxy to.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GatewayRouteConfig {
    /// The public prefix Edge owns for this service.
    pub prefix: String,
    /// The service's loopback-only listener.
    pub listener: SocketAddr,
    /// The bounded request class for this path family.
    #[serde(default)]
    pub class: Option<GatewayRouteClass>,
    /// The service-owned capability document path on `listener`.
    #[serde(default = "default_capabilities_path")]
    pub capabilities_path: String,
    /// The loopback-only receipt path that receives an archive after Edge has bound it to an
    /// operation. This remains service-owned rather than client-controlled.
    #[serde(default = "default_archive_receipt_path")]
    pub archive_receipt_path: String,
}

/// The distinct traffic shapes the gateway enforces.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GatewayRouteClass {
    /// Small request/response control APIs.
    Control,
    /// Long-lived server-sent event streams.
    Stream,
    /// Streaming uploads and downloads.
    Transfer,
}

fn default_capabilities_path() -> String {
    "/v1/capabilities".to_owned()
}

fn default_archive_receipt_path() -> String {
    "/v1/ai-archives/receipt".to_owned()
}

/// The stale-operation reconciliation window (`ADR-0014`).
///
/// One member, and it is the only knob the reaper has: an operation unterminated with no observed
/// fact newer than this window is harvested as `failed`. The pass interval and its batch are
/// constants beside their siblings in `ratatoskr-edge`, because a knob nobody tunes is a knob that
/// lies about being tunable.
#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OperationsConfig {
    /// `RATATOSKR__OPERATIONS__STALE_AFTER_SECONDS`. Default 86 400 — one day, longer than any
    /// plausible broker outage plus drain-plus-restart on this host, shorter than forever.
    ///
    /// Validated to `3600..=2_592_000` by rule V19, which refuses zero outright: a limit of zero
    /// reads as "off" to whoever typed it and behaves as "harvest everything" in code, and there is
    /// no spelling of that misunderstanding this repository wants to serve. To disable
    /// reconciliation an operator sets the ceiling; the honest name for what that does is on the
    /// value, not behind a boolean.
    #[serde(default = "default_stale_after_seconds")]
    pub stale_after_seconds: u64,
}

/// What Edge knows about the sites gateway of `ratatoskr-sites` (workspace change
/// `add-site-gateway-hosting`).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SitesConfig {
    /// `RATATOSKR__SITES__GATEWAY_PEER`. Default `127.0.0.83`.
    ///
    /// The loopback source address of the sites gateway's connections to Edge. Edge keys the
    /// client bucket of the `public` class on `X-Ratatoskr-Client-IP` only on a connection from this
    /// address, and only when the header holds exactly one IP address; on the peer address of
    /// every other request. The gateway sets the header from `CF-Connecting-IP`. The header selects
    /// a bucket and nothing else.
    ///
    /// Rule V24: a loopback address, and not `127.0.0.1`, which is the source of `cloudflared` and
    /// of every other local client.
    #[serde(default = "default_sites_gateway_peer")]
    pub gateway_peer: std::net::IpAddr,
}

impl Default for SitesConfig {
    fn default() -> Self {
        Self {
            gateway_peer: default_sites_gateway_peer(),
        }
    }
}

/// The default of [`SitesConfig::gateway_peer`], the default source address of the sites gateway.
pub const DEFAULT_SITES_GATEWAY_PEER: std::net::IpAddr =
    std::net::IpAddr::V4(std::net::Ipv4Addr::new(127, 0, 0, 83));

pub(super) const fn default_sites_gateway_peer() -> std::net::IpAddr {
    DEFAULT_SITES_GATEWAY_PEER
}

/// A service that captures the posts of one social provider.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "lowercase")]
pub enum SocialService {
    /// `ratatoskr-x`.
    X,
    /// `ratatoskr-instagram`.
    Instagram,
    /// `ratatoskr-threads`.
    Threads,
}

/// Which service captures a link that a user sent.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct CapturesConfig {
    /// The social services that get the links to their posts.
    /// `RATATOSKR__CAPTURES__SENT_LINK_SERVICES`. Default empty: the extractor gets every link.
    ///
    /// A service is named here only when it runs and accepts the acquisition `sent_link`. One that
    /// does not would leave each such capture without an end. It needs its gateway route (rule V27).
    #[serde(default)]
    pub sent_link_services: BTreeSet<SocialService>,
    /// The blob root for the files that clients send, `RATATOSKR__CAPTURES__FILE_ROOT`. Absent means
    /// that this deployment takes no files.
    ///
    /// The extractor reads the same directory as its `blobs.platform_root`, through the group of the
    /// directory, so the operator creates it (rule V28).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_root: Option<PathBuf>,
}

/// The default of [`FeedsConfig::daily_captures`].
pub const DEFAULT_FEEDS_DAILY_CAPTURES: u16 = 20;

/// The feeds that users follow (`docs/specs/feeds.md`).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FeedsConfig {
    /// The most captures that all feeds of one user begin without a click on a day in UTC, 0 to 500
    /// (rule V29). `RATATOSKR__FEEDS__DAILY_CAPTURES`. With 0 only a click captures an entry.
    ///
    /// Each capture costs an analysis, so the number follows the model budget of the host.
    #[serde(default = "default_feeds_daily_captures")]
    pub daily_captures: u16,
    /// The hour in UTC, 0 to 23 (rule V31), of the one message of a day about new entries and about feeds
    /// that stopped. `RATATOSKR__FEEDS__NEWS_HOUR`.
    #[serde(default = "default_feeds_news_hour")]
    pub news_hour: i8,
    /// The service that reads the feeds. Absent means that this deployment takes no subscription.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reader: Option<FeedReaderConfig>,
}

/// Where Edge reaches the feed reader of `ratatoskr-extractor`, and the bearer it presents. Both
/// members or neither (rule V30).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FeedReaderConfig {
    /// `RATATOSKR__FEEDS__READER__LISTENER`. A loopback address on port 8102.
    pub listener: SocketAddr,

    /// `RATATOSKR__FEEDS__READER__SERVICE_SECRET`. Equals the extractor's
    /// `RATATOSKR__API__FEED_READER_SERVICE_SECRET`. Neither a log line nor `check-config` can carry it.
    #[serde(default, skip_serializing)]
    pub service_secret: SecretString,
}

/// The default of [`FeedsConfig::news_hour`], the hour of the scheduled channel digest.
const DEFAULT_FEEDS_NEWS_HOUR: i8 = 6;

const fn default_feeds_news_hour() -> i8 {
    DEFAULT_FEEDS_NEWS_HOUR
}

const fn default_feeds_daily_captures() -> u16 {
    DEFAULT_FEEDS_DAILY_CAPTURES
}

impl Default for FeedsConfig {
    fn default() -> Self {
        Self {
            daily_captures: DEFAULT_FEEDS_DAILY_CAPTURES,
            news_hour: DEFAULT_FEEDS_NEWS_HOUR,
            reader: None,
        }
    }
}

/// The interim admission policy for schedule-registration commands.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct SchedulingConfig {
    /// Envelope producer names accepted while fleet bus identities are not yet provisioned.
    #[serde(default)]
    pub allowed_registrars: Vec<String>,
}

pub(super) const fn default_stale_after_seconds() -> u64 {
    DEFAULT_STALE_AFTER_SECONDS
}

impl Default for OperationsConfig {
    fn default() -> Self {
        Self {
            stale_after_seconds: default_stale_after_seconds(),
        }
    }
}

/// The default of [`OperationsConfig::stale_after_seconds`], as a constant the documentation and
/// `.env.example` can name without a second literal drifting from them.
pub const DEFAULT_STALE_AFTER_SECONDS: u64 = 86_400;

/// The operator plane: `/health/live`, `/health/ready`, `/metrics`, `/version`. Never the public API
/// (`AGENTS.md`: "Keep admin and diagnostic endpoints separate from the public user surface").
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AdminConfig {
    /// `RATATOSKR__ADMIN__BIND`. Default `127.0.0.1:<role default port>`.
    ///
    /// Loopback by default because `SECURITY.md` says "deny by default". The deployment sets
    /// `0.0.0.0:<port>`, because the metrics stack on the target is a container on the Docker bridge
    /// and a host loopback port is not reachable from there; what bounds the exposure is
    /// `IPAddressAllow=` in the unit, not the bind address (ADR-0013). The default stays loopback
    /// because an any-address default silently exposes `/metrics` on a developer's LAN, and one
    /// variable in an environment file is a loud, deliberate override.
    pub bind: SocketAddr,
}

/// The public client surface. `Edge` only at milestone 1.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PublicConfig {
    /// `RATATOSKR__PUBLIC__BIND`. Default `127.0.0.1:8080`.
    pub bind: SocketAddr,

    /// `RATATOSKR__PUBLIC__REQUEST_TIMEOUT_SECONDS`. 1..=300, default 15.
    /// `ARCHITECTURE.md` S5.2 layer 2, "transport limits and timeouts".
    ///
    /// The serde default is REQUIRED, not cosmetic: without it, setting only
    /// `RATATOSKR__PUBLIC__BIND` on a role whose defaults omit the `public` table fails extraction
    /// with `MissingField`, and validation rule V1 can never produce its message.
    #[serde(default = "default_request_timeout_seconds")]
    pub request_timeout_seconds: u64,

    /// `RATATOSKR__PUBLIC__MAX_BODY_BYTES`. `1024..=104_857_600`, default `1_048_576`.
    /// `ARCHITECTURE.md` S14, "Edge applies request, body, concurrency, and per-actor limits";
    /// `THREAT_MODEL.md`, "Ingress/upload abuse". Same serde-default requirement as above.
    #[serde(default = "default_max_body_bytes")]
    pub max_body_bytes: u64,

    /// `RATATOSKR__PUBLIC__MAX_CONCURRENT_REQUESTS`. `1..=4096`, default 64.
    ///
    /// The S14 concurrency limit. Sixty-four against a database pool of ten and four shared cores:
    /// well above what the pool can serve at once, so it bounds the pile-up rather than the
    /// throughput, and well below the point where the queue inside the process becomes the outage.
    ///
    /// Excess requests are REFUSED, not queued. A queue on this host converts a load spike into a
    /// timeout for every caller instead of a refusal for some.
    #[serde(default = "default_max_concurrent_requests")]
    pub max_concurrent_requests: u32,

    /// `RATATOSKR__PUBLIC__ACTOR_REQUESTS_PER_MINUTE`. `1..=100_000`, default 120.
    ///
    /// The S14 per-actor limit, applied after the caller is identified — by user for the session
    /// routes, by source for the webhook adapter. It cannot be applied earlier: behind a tunnel that
    /// adds its own headers there is no client identity a process may trust before authentication
    /// (`ARCHITECTURE.md` S15), so a per-address limit here would be a limit on the tunnel.
    #[serde(default = "default_actor_requests_per_minute")]
    pub actor_requests_per_minute: u32,
}

pub(super) const fn default_max_concurrent_requests() -> u32 {
    64
}

pub(super) const fn default_actor_requests_per_minute() -> u32 {
    DEFAULT_ACTOR_REQUESTS_PER_MINUTE
}

/// The default of [`PublicConfig::actor_requests_per_minute`], as a value the crates that BUILD a
/// limiter can name.
///
/// Public because `ApiState::new` and `IngestState::new` construct a limiter before any
/// configuration has reached them — they are also built by tests — and a second literal `120` in
/// those constructors is how the default and the documented default come to differ.
pub const DEFAULT_ACTOR_REQUESTS_PER_MINUTE: u32 = 120;

/// The `PostgreSQL` connection Platform owns. `identity` and `operations` only; ARCHITECTURE S4.2 and
/// S19 invariant 6 forbid this pool ever reaching a domain service's schema.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DatabaseConfig {
    /// `RATATOSKR__DATABASE__URL`. The whole URL is a secret because a `PostgreSQL` URL carries the
    /// password in its user information, so it can never be `Debug`-printed the way the endpoint
    /// URL of the collector is (rule V10).
    #[serde(default, skip_serializing)]
    pub url: SecretString,

    /// `RATATOSKR__DATABASE__MAX_CONNECTIONS`. 1..=100, default 10.
    ///
    /// A ceiling, not a target. `PostgreSQL`'s own `max_connections` is the real limit and three
    /// roles share it; a pool that can exhaust the server is a self-inflicted outage.
    #[serde(default = "default_max_connections")]
    pub max_connections: u32,

    /// `RATATOSKR__DATABASE__ACQUIRE_TIMEOUT_SECONDS`. 1..=30, default 5.
    ///
    /// Bounded well below the public request timeout so a saturated pool surfaces as a fast,
    /// truthful failure rather than as a request that times out with no explanation.
    #[serde(default = "default_acquire_timeout_seconds")]
    pub acquire_timeout_seconds: u64,
}

const fn default_max_connections() -> u32 {
    10
}

const fn default_acquire_timeout_seconds() -> u64 {
    5
}

/// The `NATS` server the outbox publishes to and the projection consumes from.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BusConfig {
    /// `RATATOSKR__BUS__URL`. A `nats://` or `tls://` URL.
    ///
    /// Not a `SecretString`, and validated (rule V13) to carry no user information: a `NATS`
    /// credential belongs in a credentials file the process reads by path, not in a URL that the
    /// effective-configuration log line prints. Same reasoning as rule V10 for the collector.
    pub url: Url,

    /// `RATATOSKR__BUS__NKEY_SEED_PATH`. The file holding this role's `NATS` nkey **seed**.
    ///
    /// A path rather than the value, which is what rule V13 means by "a credentials file read by
    /// path": the seed never appears in the environment, in `Debug`, or in the
    /// effective-configuration log line, and its permissions are the file system's job rather than
    /// a promise about who can read `/proc/<pid>/environ`.
    ///
    /// An nkey rather than a `.creds` file (ADR-0013). A `.creds` file carries its permissions
    /// inside an account JWT, so the answer to "what may `ratatoskr-ingest` publish?" would live in
    /// a signed blob on the host; with nkeys it lives in `deploy/nats/ratatoskr.conf`, in the
    /// repository, where a change to it is a diff somebody reviews.
    ///
    /// Absent means an anonymous connection, which is what `compose.yaml` serves and what no
    /// deployment should.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nkey_seed_path: Option<std::path::PathBuf>,
}

/// How long each mechanical table is kept.
///
/// "Mechanical" is the boundary and it is deliberate: everything here is a record the SYSTEM writes
/// for its own correctness — a published message, a security decision, an
/// occurrence — and deleting one changes nothing a user can see. `operations.operations` is
/// deliberately absent. Operation history is a user-visible record, so how long it is kept is a
/// product decision with a person on the other end of it, and no milestone owns that decision yet.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RetentionConfig {
    /// `RATATOSKR__RETENTION__OUTBOX_DAYS`. Default 30. Published rows only: an undeliverable row is
    /// evidence of work that was accepted and never delivered, and it is kept until somebody
    /// resolves it.
    #[serde(default = "default_outbox_days")]
    pub outbox_days: u64,

    /// `RATATOSKR__RETENTION__AUDIT_DAYS`. Default 365. Longest by an order of magnitude, because
    /// this is the one class here that exists to be read after an incident rather than during one.
    #[serde(default = "default_audit_days")]
    pub audit_days: u64,

    /// `RATATOSKR__RETENTION__SCHEDULE_OCCURRENCE_DAYS`. Default 90.
    ///
    /// An occurrence record is what refuses a second publication of the same due time, so this is
    /// also how far back an operator may move `next_due_at` before a rewind republishes rather than
    /// being suppressed. Ninety days of a one-minute schedule is 130 000 rows.
    #[serde(default = "default_schedule_occurrence_days")]
    pub schedule_occurrence_days: u64,
}

impl Default for RetentionConfig {
    fn default() -> Self {
        Self {
            outbox_days: default_outbox_days(),
            audit_days: default_audit_days(),
            schedule_occurrence_days: default_schedule_occurrence_days(),
        }
    }
}

const fn default_outbox_days() -> u64 {
    30
}

const fn default_audit_days() -> u64 {
    365
}

const fn default_schedule_occurrence_days() -> u64 {
    90
}

/// What Platform needs in order to believe another service about who somebody is.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IdentityConfig {
    /// `RATATOSKR__IDENTITY__ASSERTION_KEY`. The Ed25519 PUBLIC key of `ratatoskr-telegram`,
    /// base64 with padding, decoding to exactly 32 bytes (rule V14).
    ///
    /// Not a `SecretString`, and that is the point of ADR-0011: Platform holds only the public half,
    /// so it can verify an assertion and cannot issue one. A compromise of the process on the public
    /// internet yields the ability to check signatures, which is worth nothing.
    ///
    /// Absent means the Telegram exchange is not served: the route refuses, and
    /// `GET /v1/capabilities` reports `telegram.mini_app` as unavailable so a client can tell before
    /// it tries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assertion_key: Option<String>,

    /// `RATATOSKR__IDENTITY__WEB_ORIGIN`. The origin of the web client, which it shares with this
    /// API, such as `https://app.example.org` (rule V25, ADR-0018).
    ///
    /// Absent means that Edge serves no browser sign-in and reads no session cookie: without the
    /// origin it cannot tell a request of its own page from a forged one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub web_origin: Option<Url>,

    /// `RATATOSKR__IDENTITY__PASSKEY_RP_ID`. The WebAuthn relying party id: the host of
    /// `web_origin`, or a parent domain of it (rule V26, ADR-0019).
    ///
    /// Absent means that Edge has no passkeys. An authenticator binds each passkey to this id, so a
    /// change makes the stored ones useless.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub passkey_rp_id: Option<String>,
}

/// The two phases of a graceful stop. They are separate knobs because they answer different
/// questions: how long until the load balancer notices, and how long a request may take.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShutdownConfig {
    /// `RATATOSKR__SHUTDOWN__DRAIN_SECONDS`. 0..=60, default 5.
    ///
    /// Seconds to keep serving after SIGTERM while readiness already reports 503, so whatever is
    /// routing to this process stops before the listener closes. On the deployment target that is
    /// `cloudflared`, which retries a closed connection; there is no load balancer to drain from and
    /// no second instance to drain towards (ADR-0010). Zero is legal and means in-flight requests
    /// are the only thing the grace window protects.
    #[serde(default = "default_drain_seconds")]
    pub drain_seconds: u64,

    /// `RATATOSKR__SHUTDOWN__GRACE_SECONDS`. 1..=120, default 25.
    /// Seconds allowed for in-flight requests after the listener stops accepting.
    #[serde(default = "default_grace_seconds")]
    pub grace_seconds: u64,
}

/// Logging and span export.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TelemetryConfig {
    /// `RATATOSKR__TELEMETRY__LOG_FORMAT`. Default `json`.
    #[serde(default)]
    pub log_format: LogFormat,

    /// `RATATOSKR__TELEMETRY__LOG_FILTER`. A `tracing_subscriber::EnvFilter` directive string.
    /// Default `info,tower_http=info,hyper=warn,h2=warn`.
    /// Validated at startup (V5), not at subscriber construction, so a bad filter is a
    /// configuration error on stderr rather than a failure inside telemetry initialisation.
    #[serde(default = "default_log_filter")]
    pub log_filter: String,

    /// `RATATOSKR__TELEMETRY__OTLP__*`. Absent means no span exporter.
    ///
    /// Absence does NOT mean absent trace ids: an `SdkTracerProvider` with zero span processors
    /// still mints a valid, sampled, non-zero W3C trace id, so `trace_id` is real in every log line
    /// and every `ErrorEnvelope` with no collector deployed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub otlp: Option<OtlpConfig>,
}

/// How a log line is rendered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LogFormat {
    /// One JSON object per line. The default, because production log collectors parse it.
    #[default]
    Json,
    /// Human-readable, for `cargo run`.
    Pretty,
}

/// The OTLP span exporter.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OtlpConfig {
    /// `RATATOSKR__TELEMETRY__OTLP__ENDPOINT`, e.g. `https://collector.example:4317`.
    pub endpoint: Url,

    /// `RATATOSKR__TELEMETRY__OTLP__TIMEOUT_SECONDS`. 1..=60, default 5.
    #[serde(default = "default_otlp_timeout_seconds")]
    pub timeout_seconds: u64,

    /// `RATATOSKR__TELEMETRY__OTLP__HEADERS__<NAME>` — collector authentication.
    ///
    /// The ONLY secret in milestone 1. `Debug` renders `[REDACTED]` even nested four levels deep;
    /// there is no `Display`; `skip_serializing` means it cannot be written out; the value is
    /// zeroized on drop; and `rg expose_secret` enumerates every site that has ever touched the
    /// plaintext.
    #[serde(default, skip_serializing)]
    pub headers: BTreeMap<String, SecretString>,
}

/// The default of [`PublicConfig::request_timeout_seconds`]. Written once, here.
pub(super) fn default_request_timeout_seconds() -> u64 {
    15
}

/// The default of [`PublicConfig::max_body_bytes`].
pub(super) fn default_max_body_bytes() -> u64 {
    1_048_576
}

/// The default of [`ShutdownConfig::drain_seconds`].
pub(super) fn default_drain_seconds() -> u64 {
    5
}

/// The default of [`ShutdownConfig::grace_seconds`].
pub(super) fn default_grace_seconds() -> u64 {
    25
}

/// The default of [`TelemetryConfig::log_filter`].
pub(super) fn default_log_filter() -> String {
    "info,tower_http=info,hyper=warn,h2=warn".to_owned()
}

/// The default of [`OtlpConfig::timeout_seconds`].
pub(super) fn default_otlp_timeout_seconds() -> u64 {
    5
}
