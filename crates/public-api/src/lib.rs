//! The versioned public API.
//!
//! Milestone 5, and the first thing in this repository that a client can call. It is where the four
//! earlier milestones meet: a request authenticates against `identity`, reserves an idempotency key,
//! creates an `operations` record and enqueues a command into the outbox — the last three in ONE
//! transaction, which is the whole point of building them that way.
//!
//! Two rules govern every handler here.
//!
//! **A handler never authors an error body.** It returns [`platform_http::reject`] with a named
//! [`FailureKind`], and the one middleware renders the envelope. There is still exactly one
//! `ErrorEnvelope` construction site in the repository (test F-1).
//!
//! **Authorization comes before existence.** `ARCHITECTURE.md` S15. An operation that belongs to
//! someone else and an operation that does not exist produce the same 404, so the API is not an
//! oracle for which identifiers are real.

use std::path::PathBuf;
use std::sync::Arc;

use axum::Router;
use axum::extract::DefaultBodyLimit;
use axum::routing::{MethodRouter, any, delete, get, patch, post, put};
use platform_api_doc::{ApiSurface, RouteDoc};
use platform_http::RuntimeState;
use platform_persistence::Database;
use tower_http::limit::RequestBodyLimitLayer;

mod admin;
pub mod admin_audit;
pub mod admin_model_usage;
pub mod admin_operations;
pub mod admin_schedules;
pub mod archives;
pub mod auth;
mod browser_docs;
pub mod browser_sessions;
pub mod capabilities;
pub mod capture_files;
pub mod captures;
pub mod channel_digests;
pub mod credentials;
pub mod devices;
pub mod feeds;
mod feeds_docs;
pub mod gateway;
mod intake;
pub mod library;
pub mod library_organize;
mod library_organize_docs;
pub mod library_questions;
mod library_questions_docs;
pub mod library_reader;
pub mod notes;
pub mod notes_writes;
pub mod operations;
mod passkey_docs;
pub mod passkeys;
mod sent_links;
pub mod service_docs;
pub mod sessions;
pub mod site_approvals;
pub mod site_capabilities;
pub mod site_docs;
mod site_edits;
pub mod site_events;
pub mod site_reads;
pub mod site_releases;
pub mod site_sessions;
pub mod sites;
pub mod social_exports;
pub mod status;
pub mod stream;
mod uploads;

pub use crate::auth::Principal;

/// What every handler needs.
#[derive(Clone)]
pub struct ApiState {
    /// The pool. `identity` and `operations` only.
    pub database: Database,
    /// The audience this listener serves. A session issued for another audience does not
    /// authenticate here, which is what stops a token minted for one surface being replayed at
    /// another (`SECURITY.md`: validate issuer/audience/expiry/nonce).
    pub audience: String,
    /// How long an idempotency key is honoured. The key of a capture lives longer
    /// (`platform_idempotency::CAPTURE_KEY_LIFETIME`).
    pub idempotency_ttl: jiff::SignedDuration,
    /// The readiness facts, shared with `/health/ready`. `GET /v1/capabilities` reports whether a
    /// capability's dependency is healthy, and it must be the SAME fact readiness reports or one of
    /// the two answers is wrong (ADR-0008).
    pub health: Arc<RuntimeState>,
    /// Whether this deployment has an event bus. Not "is the broker up": a bus that is configured
    /// and briefly unreachable still publishes the outbox when it returns, whereas a deployment
    /// with none never will.
    pub bus_configured: bool,
    /// The Ed25519 PUBLIC key of the assertion issuer, decoded. `None` means this deployment does
    /// not accept identity assertions, and both the exchange route and the capability say so
    /// (ADR-0011).
    pub assertion_key: Option<Vec<u8>>,
    /// The origin of the web client as a browser sends it, `https://app.example.org`. `None` means
    /// that this deployment has no browser sign-in and reads no session cookie (ADR-0018).
    pub web_origin: Option<String>,
    /// The `WebAuthn` relying party and its waiting challenges. `None` means that this deployment has
    /// no passkeys (ADR-0019).
    pub passkeys: Option<Arc<platform_identity::passkey::RelyingParty>>,
    /// The budget of all callers together for passkey sign-in challenges.
    pub passkey_challenge_limit: Arc<platform_http::ActorLimiter>,
    /// The per-actor allowance `ARCHITECTURE.md` S14 requires, applied in the [`Principal`]
    /// extractor — so every authenticated route is covered by one check rather than by a line
    /// somebody has to remember to add to the next handler.
    ///
    /// In memory, and that is correct rather than a compromise: exactly one edge process runs
    /// (ADR-0010), so this map is the whole system's view of an actor and not one replica's guess.
    pub actor_limit: Arc<platform_http::ActorLimiter>,
    /// A fixed pre-authentication budget for pairing attempts. The tunnel's client-address headers
    /// are attacker-controlled, so one process-wide bucket is the only honest identity before a
    /// pairing code has authenticated anything.
    pub pairing_limit: Arc<platform_http::ActorLimiter>,
    /// The same kind of budget for the attempts to sign a browser in.
    pub sign_in_limit: Arc<platform_http::ActorLimiter>,
    /// How many browser sign-in codes one user can get in a minute.
    pub sign_in_code_limit: Arc<platform_http::ActorLimiter>,
    /// How many questions to the library one user can ask in a minute. Each one costs money.
    pub question_limit: Arc<platform_http::ActorLimiter>,
    /// The configured loopback domain-service route table.
    pub gateway: gateway::Gateway,
    /// Private durable root for operation-owned archive staging.
    pub archive_staging_root: Arc<PathBuf>,
    /// The largest archive a caller may prepare, in bytes (`archive_staging.max_archive_bytes`).
    pub archive_max_bytes: u64,
    /// How the free space of the staging volume is measured.
    pub archive_free_bytes: Arc<archives::staging::FreeBytes>,
    /// The social services that get the links to their posts.
    pub sent_link_services: Arc<std::collections::BTreeSet<platform_core::config::SocialService>>,
    /// The blob root for captured files, absent when the deployment takes none.
    pub capture_files: Option<Arc<capture_files::store::FileStore>>,
    /// The archives that are on their way to an importer.
    pub archive_deliveries: Arc<archives::deliveries::Deliveries>,
    /// The typed client for the channel-digests read API, absent when the deployment has none.
    pub channel_digests: Option<Arc<channel_digests::ChannelDigestsClient>>,
    /// Whether something reads the feeds that a user adds. Without it a new subscription would wait
    /// for ever, so `POST /v1/feeds` refuses it.
    pub feeds_read: bool,
    /// The most automatic captures of all feeds of a user on a UTC day (`feeds.daily_captures`).
    pub feeds_daily_captures: i32,
    /// The client and site buckets of the `public` route class (ADR-0017).
    pub site_limits: Arc<sites::PublicLimits>,
    /// The source address of the sites gateway. Only a connection from it sets the client key of
    /// the `public` class with `X-Ratatoskr-Client-IP` (`sites.gateway_peer`).
    pub sites_gateway_peer: std::net::IpAddr,
    /// The per-site buffers of the site event stream (workspace spec `site-live-events`).
    pub site_events: Arc<site_events::SiteEventHub>,
    /// The bounds of the anonymous connections of the site event stream.
    pub site_stream_limits: site_events::SiteStreamLimits,
}

impl core::fmt::Debug for ApiState {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("ApiState")
            .field("audience", &self.audience)
            .field("gateway", &self.gateway)
            .finish_non_exhaustive()
    }
}

impl ApiState {
    /// The default replay window: 24 hours.
    ///
    /// Long enough to cover a client retrying after an outage, short enough that the ledger is not a
    /// permanent record of every request ever made.
    #[must_use]
    pub fn new(
        database: Database,
        audience: impl Into<String>,
        health: Arc<RuntimeState>,
        bus_configured: bool,
    ) -> Self {
        Self {
            actor_limit: Arc::new(platform_http::ActorLimiter::new(
                platform_core::config::DEFAULT_ACTOR_REQUESTS_PER_MINUTE,
            )),
            pairing_limit: Arc::new(platform_http::ActorLimiter::new(20)),
            sign_in_limit: Arc::new(platform_http::ActorLimiter::new(20)),
            sign_in_code_limit: Arc::new(platform_http::ActorLimiter::new(5)),
            question_limit: Arc::new(platform_http::ActorLimiter::new(10)),
            database,
            audience: audience.into(),
            idempotency_ttl: jiff::SignedDuration::from_hours(24),
            health,
            bus_configured,
            assertion_key: None,
            web_origin: None,
            passkeys: None,
            passkey_challenge_limit: Arc::new(platform_http::ActorLimiter::new(60)),
            gateway: gateway::Gateway::disabled(),
            archive_staging_root: Arc::new(PathBuf::from(
                "/tmp/ratatoskr-platform-ai-archive-staging",
            )),
            archive_max_bytes: platform_core::config::DEFAULT_MAX_ARCHIVE_BYTES,
            archive_free_bytes: Arc::new(archives::staging::volume_free_bytes),
            sent_link_services: Arc::default(),
            capture_files: None,
            archive_deliveries: Arc::new(archives::deliveries::Deliveries::new(
                archives::deliveries::request_wait(std::time::Duration::from_secs(300)),
            )),
            channel_digests: None,
            feeds_read: false,
            feeds_daily_captures: platform_core::config::DEFAULT_FEEDS_DAILY_CAPTURES.into(),
            site_limits: Arc::new(sites::PublicLimits::default()),
            sites_gateway_peer: platform_core::config::DEFAULT_SITES_GATEWAY_PEER,
            site_events: Arc::default(),
            site_stream_limits: site_events::SiteStreamLimits::default(),
        }
    }

    /// What a capability is evaluated against.
    #[must_use]
    pub fn deployment(&self) -> platform_core::Deployment {
        platform_core::Deployment {
            database_reachable: self.health.database_reachable().unwrap_or(false),
            bus_configured: self.bus_configured,
            file_root_configured: self.capture_files.is_some(),
            assertion_key_configured: self.assertion_key.is_some(),
            channel_digests: observed(
                self.channel_digests
                    .as_ref()
                    .is_some_and(|client| client.available()),
            ),
            knowledge: observed(self.gateway.knowledge_available()),
            library_questions: observed(self.gateway.questions_available()),
            notes_route_configured: self.gateway.routes().contains_key("notes"),
            passkeys_configured: self.passkeys.is_some(),
            sites_route_configured: self.gateway.routes().contains_key(sites::SERVICE),
            chatgpt_archives_ready: self.takes_archives("chatgpt"),
            claude_archives_ready: self.takes_archives("claude"),
            instagram_exports_ready: self.takes_archives("instagram"),
            threads_exports_ready: self.takes_archives("threads"),
        }
    }

    /// Probe the digest service, where one is configured. The observer of Edge calls this on its
    /// timer, and no request does.
    pub async fn refresh_channel_digests(&self) {
        if let Some(client) = &self.channel_digests {
            client.refresh(&self.gateway).await;
        }
    }

    /// Whether an archive of `provider` can be staged, delivered and reported now.
    pub(crate) fn takes_archives(&self, provider: &str) -> bool {
        self.gateway.has_archive_receiver(provider) && self.health.archive_provider_ready(provider)
    }
}

/// What the last background observation of a dependency found.
const fn observed(available: bool) -> platform_core::DependencyAvailability {
    if available {
        platform_core::DependencyAvailability::Available
    } else {
        platform_core::DependencyAvailability::Unavailable
    }
}

/// The correlation the middleware already minted for this request (ADR-0007).
///
/// `Option` because a unit test may call a handler without the middleware; in production it is
/// always present. Shared by every handler that audits, so a record cannot be written with a
/// correlation the client never saw.
#[must_use]
pub fn correlation_of(context: Option<axum::Extension<platform_http::RequestContext>>) -> String {
    context.map_or_else(
        || platform_telemetry::correlation::mint_correlation().to_string(),
        |axum::Extension(context)| context.correlation_id.to_string(),
    )
}

/// One served route: how it is reached, and how it is described.
///
/// The pair is the whole anti-drift mechanism (ADR-0006). [`routes`] folds the first half into a
/// router and [`surface`] collects the second into the `OpenAPI` document, from ONE list — so a
/// documented route with no handler does not compile, and a served route with no description
/// cannot be added without writing one.
struct Endpoint {
    doc: RouteDoc,
    handler: MethodRouter<Arc<ApiState>>,
}

/// Every route `ratatoskr-edge` serves.
///
/// Every path carries its major version. `ARCHITECTURE.md` S5.3: versioned `/v1` resource-oriented
/// routes. The version is 1, and it stays 1 while the project is in development: one system serves
/// this surface, and there is no second major to serve beside it.
#[expect(
    clippy::too_many_lines,
    reason = "one route table keeps served handlers and documentation as the anti-drift source"
)]
fn table() -> Vec<Endpoint> {
    let mut table = feeds::endpoints();
    table.extend(vec![
        Endpoint {
            doc: captures::DOC,
            handler: post(captures::submit),
        },
        Endpoint {
            doc: captures::BLOB_DOC,
            handler: post(captures::submit_blob),
        },
        Endpoint {
            doc: capture_files::OPEN_DOC,
            handler: post(capture_files::open),
        },
        Endpoint {
            doc: capture_files::CHUNK_DOC,
            // The same limit as for a chunk of an archive.
            handler: put(capture_files::put_chunk).layer(DefaultBodyLimit::max(
                usize::try_from(ratatoskr_blob_transfer_contracts::CHUNK_SIZE_MAX_BYTES)
                    .unwrap_or(usize::MAX),
            )),
        },
        Endpoint {
            doc: capture_files::STATUS_DOC,
            handler: get(capture_files::status),
        },
        Endpoint {
            doc: capture_files::FINALIZE_DOC,
            handler: post(capture_files::finalize),
        },
        Endpoint {
            doc: archives::PREPARE_DOC,
            handler: post(archives::prepare),
        },
        Endpoint {
            doc: archives::OPEN_DOC,
            handler: post(archives::open_transfer),
        },
        Endpoint {
            doc: archives::CHUNK_DOC,
            // axum's `Bytes` extractor stops at 2 MiB unless told otherwise, and the contract
            // allows chunks up to `CHUNK_SIZE_MAX_BYTES`. This route alone is raised to that
            // figure; every other route keeps the default, and the exact-length check in
            // `put_chunk` still refuses a body that is not the chunk the session declared.
            handler: put(archives::put_chunk).layer(DefaultBodyLimit::max(
                usize::try_from(ratatoskr_blob_transfer_contracts::CHUNK_SIZE_MAX_BYTES)
                    .unwrap_or(usize::MAX),
            )),
        },
        Endpoint {
            doc: archives::STATUS_DOC,
            handler: get(archives::transfer_status),
        },
        Endpoint {
            doc: archives::FINALIZE_DOC,
            handler: post(archives::finalize_transfer),
        },
        Endpoint {
            doc: social_exports::PREPARE_DOC,
            handler: post(social_exports::prepare),
        },
        Endpoint {
            doc: social_exports::OPEN_DOC,
            handler: post(social_exports::open),
        },
        Endpoint {
            doc: social_exports::CHUNK_DOC,
            // The same limit as for a chunk of an archive.
            handler: put(social_exports::put_chunk).layer(DefaultBodyLimit::max(
                usize::try_from(ratatoskr_blob_transfer_contracts::CHUNK_SIZE_MAX_BYTES)
                    .unwrap_or(usize::MAX),
            )),
        },
        Endpoint {
            doc: social_exports::STATUS_DOC,
            handler: get(social_exports::status),
        },
        Endpoint {
            doc: social_exports::FINALIZE_DOC,
            handler: post(social_exports::finalize),
        },
        Endpoint {
            doc: operations::DOC,
            handler: get(operations::read),
        },
        Endpoint {
            doc: operations::LIST_DOC,
            handler: get(operations::list),
        },
        Endpoint {
            doc: channel_digests::SUBSCRIPTION_DOC,
            handler: put(channel_digests::set_subscription),
        },
        Endpoint {
            doc: channel_digests::RUN_DOC,
            handler: post(channel_digests::request_run),
        },
        Endpoint {
            doc: channel_digests::SUBSCRIPTIONS_DOC,
            handler: get(channel_digests::list_subscriptions),
        },
        Endpoint {
            doc: channel_digests::RESULTS_DOC,
            handler: get(channel_digests::list_results),
        },
        Endpoint {
            doc: channel_digests::RESULT_DOC,
            handler: get(channel_digests::get_result),
        },
        Endpoint {
            doc: library::SEARCH_DOC,
            handler: get(library::search),
        },
        Endpoint {
            doc: library::READ_STATE_DOC,
            handler: put(library::replace_read_state),
        },
        Endpoint {
            doc: library::FAVORITE_DOC,
            handler: put(library::replace_favorite),
        },
        Endpoint {
            doc: library_questions_docs::ASK_DOC,
            handler: post(library_questions::ask),
        },
        Endpoint {
            doc: library_questions_docs::LIST_DOC,
            handler: get(library_questions::list),
        },
        Endpoint {
            doc: library_questions_docs::READ_DOC,
            handler: get(library_questions::read),
        },
        Endpoint {
            doc: library_questions_docs::DELETE_DOC,
            handler: delete(library_questions::remove),
        },
        Endpoint {
            doc: library_reader::ANALYSIS_DOC,
            handler: get(library_reader::analysis),
        },
        Endpoint {
            doc: library_reader::DOCUMENT_DOC,
            handler: get(library_reader::document),
        },
        Endpoint {
            doc: library_reader::SOURCE_ANALYSIS_DOC,
            handler: get(library_reader::source_analysis),
        },
        Endpoint {
            doc: library_organize_docs::LIST_TAGS_DOC,
            handler: get(library_organize::list_tags),
        },
        Endpoint {
            doc: library_organize_docs::CREATE_TAG_DOC,
            handler: post(library_organize::create_tag),
        },
        Endpoint {
            doc: library_organize_docs::RENAME_TAG_DOC,
            handler: patch(library_organize::rename_tag),
        },
        Endpoint {
            doc: library_organize_docs::DELETE_TAG_DOC,
            handler: delete(library_organize::delete_tag),
        },
        Endpoint {
            doc: library_organize_docs::TAG_ITEM_DOC,
            handler: put(library_organize::tag_item),
        },
        Endpoint {
            doc: library_organize_docs::UNTAG_ITEM_DOC,
            handler: delete(library_organize::untag_item),
        },
        Endpoint {
            doc: library_organize_docs::LIST_COLLECTIONS_DOC,
            handler: get(library_organize::list_collections),
        },
        Endpoint {
            doc: library_organize_docs::CREATE_COLLECTION_DOC,
            handler: post(library_organize::create_collection),
        },
        Endpoint {
            doc: library_organize_docs::READ_COLLECTION_DOC,
            handler: get(library_organize::read_collection),
        },
        Endpoint {
            doc: library_organize_docs::RENAME_COLLECTION_DOC,
            handler: patch(library_organize::rename_collection),
        },
        Endpoint {
            doc: library_organize_docs::DELETE_COLLECTION_DOC,
            handler: delete(library_organize::delete_collection),
        },
        Endpoint {
            doc: library_organize_docs::PLACE_COLLECTION_ITEM_DOC,
            handler: put(library_organize::place_collection_item),
        },
        Endpoint {
            doc: library_organize_docs::REMOVE_COLLECTION_ITEM_DOC,
            handler: delete(library_organize::remove_collection_item),
        },
        Endpoint {
            doc: operations::CANCEL_DOC,
            handler: post(operations::cancel),
        },
        Endpoint {
            doc: admin_operations::LIST_DOC,
            handler: get(admin_operations::list),
        },
        Endpoint {
            doc: admin_operations::READ_DOC,
            handler: get(admin_operations::read),
        },
        Endpoint {
            doc: admin_schedules::DOC,
            handler: get(admin_schedules::list),
        },
        Endpoint {
            doc: admin_audit::DOC,
            handler: get(admin_audit::list),
        },
        Endpoint {
            doc: admin_model_usage::DOC,
            handler: get(admin_model_usage::read),
        },
        Endpoint {
            doc: stream::DOC,
            handler: get(stream::events),
        },
        Endpoint {
            doc: capabilities::DOC,
            handler: get(capabilities::read),
        },
        Endpoint {
            doc: status::DOC,
            handler: get(status::read),
        },
        Endpoint {
            doc: sessions::DOC,
            handler: post(sessions::exchange_telegram),
        },
        Endpoint {
            doc: browser_sessions::CODE_DOC,
            handler: post(browser_sessions::issue_code),
        },
        Endpoint {
            doc: browser_sessions::OPEN_DOC,
            handler: post(browser_sessions::open),
        },
        Endpoint {
            doc: browser_sessions::REFRESH_DOC,
            handler: post(browser_sessions::refresh),
        },
        Endpoint {
            doc: browser_sessions::SIGN_OUT_DOC,
            handler: delete(browser_sessions::sign_out),
        },
        Endpoint {
            doc: passkeys::CHALLENGE_DOC,
            handler: post(passkeys::challenge),
        },
        Endpoint {
            doc: passkeys::SIGN_IN_DOC,
            handler: post(passkeys::sign_in),
        },
        Endpoint {
            doc: passkeys::START_DOC,
            handler: post(passkeys::start),
        },
        Endpoint {
            doc: passkeys::ADD_DOC,
            handler: post(passkeys::add),
        },
        Endpoint {
            doc: passkeys::LIST_DOC,
            handler: get(passkeys::list),
        },
        Endpoint {
            doc: passkeys::REMOVE_DOC,
            handler: delete(passkeys::remove),
        },
        Endpoint {
            doc: sessions::LIST_DOC,
            handler: get(sessions::list_sessions),
        },
        Endpoint {
            doc: sessions::REVOKE_DOC,
            handler: delete(sessions::revoke_session),
        },
        Endpoint {
            doc: sessions::REVOKE_ALL_DOC,
            handler: post(sessions::revoke_all),
        },
        Endpoint {
            doc: site_sessions::REVOKE_SITE_DOC,
            handler: post(site_sessions::revoke_site),
        },
        Endpoint {
            doc: credentials::OPEN_DOC,
            handler: post(credentials::open_device_session),
        },
        Endpoint {
            doc: credentials::REFRESH_DOC,
            handler: post(credentials::refresh),
        },
        Endpoint {
            doc: devices::CREATE_CODE_DOC,
            handler: post(devices::create_pairing_code),
        },
        Endpoint {
            doc: devices::PAIR_DOC,
            handler: post(devices::pair),
        },
        Endpoint {
            doc: devices::LIST_DOC,
            handler: get(devices::list_devices),
        },
        Endpoint {
            doc: devices::DELETE_DOC,
            handler: delete(devices::delete_device),
        },
    ]);
    table
}

/// The public routes.
pub fn routes(state: Arc<ApiState>) -> Router {
    let router = table().into_iter().fold(Router::new(), |router, endpoint| {
        router.route(endpoint.doc.path, endpoint.handler)
    });
    let upload_limit =
        usize::try_from(state.gateway.transfer_budget().max_body_bytes).unwrap_or(usize::MAX);
    let router = router.layer(RequestBodyLimitLayer::new(upload_limit));
    let router = state
        .gateway
        .routes()
        .iter()
        .fold(router, |router, (service, route)| {
            let Some(budget) = state.gateway.budget(route) else {
                return router;
            };
            let limit = usize::try_from(budget.max_body_bytes).unwrap_or(usize::MAX);
            // The sites prefix holds routes of several classes (ADR-0017), so its own dispatcher
            // decides each request before any credential is read. Its deploy upload takes the
            // transfer limit here, and the proxy applies the smaller limit of every other path.
            let (handler, limit) = if service == sites::SERVICE {
                (any(sites::dispatch), limit.max(upload_limit))
            } else {
                (any(gateway::proxy), limit)
            };
            let handler = handler.layer(RequestBodyLimitLayer::new(limit));
            router
                .route(&route.prefix, handler.clone())
                .route(&format!("{}/{{*tail}}", route.prefix), handler)
        });
    // A sub-path that carries bytes takes the transfer body limit inside its route. A sub-path below
    // another one is served by the route of that one, and the proxy applies its smaller limit.
    let transfer_paths = platform_core::config::GATEWAY_TRANSFER_PATHS;
    let router = transfer_paths
        .iter()
        // The sites dispatcher serves its own transfer path, after it decides the caller.
        .filter(|(service, _, _)| *service != sites::SERVICE)
        .filter(|(service, sub_path, _)| {
            !transfer_paths.iter().any(|(owner, outer, _)| {
                owner == service
                    && sub_path
                        .strip_prefix(outer)
                        .is_some_and(|rest| rest.starts_with('/'))
            })
        })
        .filter_map(|(service, sub_path, _)| {
            state
                .gateway
                .routes()
                .get(*service)
                .map(|route| format!("{}{sub_path}", route.prefix))
        })
        .fold(router, |router, path| {
            let handler = any(gateway::proxy).layer(RequestBodyLimitLayer::new(upload_limit));
            router
                .route(&path, handler.clone())
                .route(&format!("{path}/{{*tail}}"), handler)
        });
    // The connect call of the notes service is Edge's own handler; its other methods are proxied.
    let router = match state.gateway.routes().get("notes") {
        Some(route) => {
            let limit = state.gateway.budget(route).map_or(0, |budget| {
                usize::try_from(budget.max_body_bytes).unwrap_or(usize::MAX)
            });
            // A connect at the path with a trailing slash would reach notes through the generic
            // proxy, which mints no operation and does not keep the body out of the logs.
            let refused =
                || async { platform_http::reject(platform_core::FailureKind::RouteNotFound) };
            router
                .route(
                    notes::CONNECT_ROUTE,
                    post(notes::connect)
                        .fallback(gateway::proxy)
                        .layer(RequestBodyLimitLayer::new(limit)),
                )
                .route(
                    &format!("{}/", notes::CONNECT_ROUTE),
                    post(refused)
                        .fallback(gateway::proxy)
                        .layer(RequestBodyLimitLayer::new(limit)),
                )
                // The write routes are Edge's own handlers in the `control` budget; their other
                // methods are proxied.
                .route(
                    notes_writes::WRITES_PATH,
                    post(notes_writes::write)
                        .fallback(gateway::proxy)
                        .layer(RequestBodyLimitLayer::new(limit)),
                )
                .route(
                    notes_writes::RESOLUTION_PATH,
                    post(notes_writes::resolve)
                        .fallback(gateway::proxy)
                        .layer(RequestBodyLimitLayer::new(limit)),
                )
                .route(
                    notes_writes::WRITE_MODE_PATH,
                    put(notes_writes::set_write_mode)
                        .fallback(gateway::proxy)
                        .layer(RequestBodyLimitLayer::new(limit)),
                )
        }
        None => router,
    };
    router
        .layer(axum::middleware::from_fn(browser_sessions::confine))
        .with_state(state)
}

/// This listener's half of the generated `OpenAPI` document.
///
/// The notes connect and the three notes write routes are described beside the table: [`routes`]
/// serves them only when the deployment routes the notes service, with the body budget of that
/// route, which the static table cannot carry. Test P-8 sends a request to the connect with a notes
/// route configured, and `tests/notes_writes.rs` to the write routes. The reads of the domain
/// services are described there too: Edge relays them only when it routes the service.
#[must_use]
pub fn surface() -> ApiSurface {
    ApiSurface {
        routes: table()
            .into_iter()
            .map(|endpoint| endpoint.doc)
            .chain([
                notes::CONNECT_DOC,
                notes_writes::WRITES_DOC,
                notes_writes::RESOLUTION_DOC,
                notes_writes::WRITE_MODE_DOC,
                site_approvals::APPROVE_DOC,
                site_approvals::WITHDRAW_DOC,
                site_releases::BUILD_DOC,
                site_reads::LIST_DOC,
                site_reads::MANIFEST_DOC,
            ])
            .chain(site_docs::DOCS)
            .chain(service_docs::docs())
            .collect(),
        register: register_schemas,
    }
}

/// The payload types these routes carry.
///
/// Registering a type is what puts it in `components.schemas`; a route referring to one that is not
/// registered fails the document build rather than emitting a dangling reference.
fn register_schemas(generator: &mut schemars::SchemaGenerator) {
    feeds::register(generator);
    site_docs::register(generator);
    service_docs::register(generator);
    generator.subschema_for::<captures::SubmitCapture>();
    generator.subschema_for::<captures::CaptureAccepted>();
    generator.subschema_for::<captures::SubmitBlobCapture>();
    generator.subschema_for::<archives::PrepareArchive>();
    generator.subschema_for::<archives::ArchivePrepared>();
    generator.subschema_for::<ratatoskr_blob_transfer_contracts::UploadSessionRequest>();
    generator.subschema_for::<ratatoskr_blob_transfer_contracts::UploadSessionOpened>();
    generator.subschema_for::<ratatoskr_blob_transfer_contracts::UploadChunkReceipt>();
    generator.subschema_for::<ratatoskr_blob_transfer_contracts::UploadStatusResponse>();
    generator.subschema_for::<ratatoskr_blob_transfer_contracts::UploadFinalizeRequest>();
    generator.subschema_for::<ratatoskr_blob_transfer_contracts::UploadCompletionOutcome>();
    generator.subschema_for::<capabilities::CapabilityDocument>();
    generator.subschema_for::<sessions::ExchangeAssertion>();
    generator.subschema_for::<sessions::SessionMinted>();
    generator.subschema_for::<sessions::SessionList>();
    generator.subschema_for::<browser_sessions::BrowserCodeIssued>();
    generator.subschema_for::<browser_sessions::OpenBrowserSession>();
    generator.subschema_for::<browser_sessions::BrowserSession>();
    generator.subschema_for::<passkeys::PasskeyRegistrationStarted>();
    generator.subschema_for::<passkeys::AddPasskey>();
    generator.subschema_for::<passkeys::PasskeySummary>();
    generator.subschema_for::<passkeys::PasskeyList>();
    generator.subschema_for::<passkeys::PasskeyChallenge>();
    generator.subschema_for::<passkeys::OpenPasskeySession>();
    generator.subschema_for::<sessions::RevokedAll>();
    generator.subschema_for::<site_sessions::RevokeSiteSessions>();
    generator.subschema_for::<site_sessions::RevokedSiteSessions>();
    generator.subschema_for::<credentials::OpenDeviceSession>();
    generator.subschema_for::<credentials::DeviceSessionOpened>();
    generator.subschema_for::<credentials::RefreshSession>();
    generator.subschema_for::<credentials::RotatedCredentials>();
    generator.subschema_for::<devices::CreatePairingCode>();
    generator.subschema_for::<devices::PairingCodeIssued>();
    generator.subschema_for::<devices::PairDevice>();
    generator.subschema_for::<devices::Paired>();
    generator.subschema_for::<devices::DeviceList>();
    generator.subschema_for::<site_approvals::ApproveManifest>();
    generator.subschema_for::<site_approvals::SiteApproval>();
    generator.subschema_for::<site_releases::BuildAccepted>();
    generator.subschema_for::<site_reads::SiteList>();
    generator.subschema_for::<site_reads::ActiveSiteManifest>();
    generator.subschema_for::<ratatoskr_operation_contracts::OperationSnapshot>();
    generator.subschema_for::<ratatoskr_error_contracts::ErrorEnvelope>();
    generator.subschema_for::<operations::OperationList>();
    generator.subschema_for::<operations::OperationView>();
    generator.subschema_for::<notes::ConnectRequest>();
    generator.subschema_for::<notes::ConnectAccepted>();
    generator.subschema_for::<notes_writes::WriteRequest>();
    generator.subschema_for::<notes_writes::ResolutionRequest>();
    generator.subschema_for::<notes_writes::WriteModeRequest>();
    generator.subschema_for::<notes_writes::WriteAccepted>();
    generator.subschema_for::<channel_digests::SetSubscription>();
    generator.subschema_for::<channel_digests::RequestRun>();
    generator.subschema_for::<channel_digests::ChannelDigestAccepted>();
    generator.subschema_for::<ratatoskr_channel_digest_contracts::ChannelDigestSubscriptionPage>();
    generator.subschema_for::<ratatoskr_channel_digest_contracts::ChannelDigestResultPage>();
    generator.subschema_for::<ratatoskr_channel_digest_contracts::ChannelDigestResultView>();
    generator.subschema_for::<library::LibraryPage>();
    generator.subschema_for::<library::LibraryItem>();
    generator.subschema_for::<library::ReplaceReadState>();
    generator.subschema_for::<library::ReadStateResource>();
    generator.subschema_for::<library::LibraryFavorite>();
    generator.subschema_for::<library_reader::LibraryAnalysis>();
    generator.subschema_for::<library_reader::LibraryDocumentPage>();
    generator.subschema_for::<library_reader::LibrarySourceAnalysis>();
    generator.subschema_for::<library_questions::AskLibrary>();
    generator.subschema_for::<library_questions::LibraryQuestion>();
    generator.subschema_for::<library_questions::LibraryQuestionPage>();
    generator.subschema_for::<library_organize::LibraryName>();
    generator.subschema_for::<library_organize::LibraryTag>();
    generator.subschema_for::<library_organize::LibraryTagPage>();
    generator.subschema_for::<library_organize::LibraryCollection>();
    generator.subschema_for::<library_organize::LibraryCollectionPage>();
    generator.subschema_for::<library_organize::LibraryCollectionItemPage>();
    generator.subschema_for::<library_organize::PlaceCollectionItem>();
    generator.subschema_for::<ratatoskr_operational_contracts::OperationInspectionPage>();
    generator.subschema_for::<ratatoskr_operational_contracts::ScheduleInspectionPage>();
    generator.subschema_for::<ratatoskr_operational_contracts::AuditEventPage>();
    generator.subschema_for::<ratatoskr_operational_contracts::PublicStatusDocument>();
    generator.subschema_for::<admin_model_usage::ModelUsage>();
}
