//! `GET /v1/capabilities` — tests P-1 … P-6.
//!
//! ADR-0008 says a capability is reported when its deployment requirement is configured, the
//! components that requirement names are healthy, and the caller is authorized for it. These tests
//! are that sentence, one clause at a time, plus the drift gate that keeps the vocabulary honest:
//! every name this build can print must be a name this build serves a route for.

#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::unwrap_used,
    reason = "assertions in a test binary"
)]

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Body;
use axum::routing::get;
use http::{Request, StatusCode};
use http_body_util::BodyExt as _;
use platform_core::config::{GatewayConfig, GatewayRouteClass, GatewayRouteConfig, PublicConfig};
use platform_core::{Capability, RuntimeRole};
use platform_http::{HttpState, RuntimeState};
use platform_identity::{NewSession, SessionKind};
use platform_persistence::test_support::TestDatabase;
use platform_public_api::{ApiState, auth};
use ratatoskr_operational_contracts::{
    AUDIT_INSPECT_CAPABILITY, OPERATIONS_INSPECT_CAPABILITY, PLATFORM_OWNER_GRANT,
    SCHEDULES_INSPECT_CAPABILITY,
};
use tower::ServiceExt as _;

#[derive(Clone, Default)]
struct RecordedGauges(Arc<Mutex<BTreeMap<String, f64>>>);

struct GaugeRecorder(RecordedGauges);

impl metrics::Recorder for GaugeRecorder {
    fn describe_counter(
        &self,
        _: metrics::KeyName,
        _: Option<metrics::Unit>,
        _: metrics::SharedString,
    ) {
    }

    fn describe_gauge(
        &self,
        _: metrics::KeyName,
        _: Option<metrics::Unit>,
        _: metrics::SharedString,
    ) {
    }

    fn describe_histogram(
        &self,
        _: metrics::KeyName,
        _: Option<metrics::Unit>,
        _: metrics::SharedString,
    ) {
    }

    fn register_counter(&self, _: &metrics::Key, _: &metrics::Metadata<'_>) -> metrics::Counter {
        metrics::Counter::noop()
    }

    fn register_gauge(&self, key: &metrics::Key, _: &metrics::Metadata<'_>) -> metrics::Gauge {
        let capability = key
            .labels()
            .find(|label| label.key() == "capability")
            .map_or_default(|label| label.value().to_owned());
        metrics::Gauge::from_arc(Arc::new(RecordingGauge {
            capability,
            recorded: self.0.clone(),
        }))
    }

    fn register_histogram(
        &self,
        _: &metrics::Key,
        _: &metrics::Metadata<'_>,
    ) -> metrics::Histogram {
        metrics::Histogram::noop()
    }
}

struct RecordingGauge {
    capability: String,
    recorded: RecordedGauges,
}

impl metrics::GaugeFn for RecordingGauge {
    fn increment(&self, value: f64) {
        let mut values = self.recorded.0.lock().expect("uncontended recorder");
        *values.entry(self.capability.clone()).or_default() += value;
    }

    fn decrement(&self, value: f64) {
        self.increment(-value);
    }

    fn set(&self, value: f64) {
        self.recorded
            .0
            .lock()
            .expect("uncontended recorder")
            .insert(self.capability.clone(), value);
    }
}

const CREDENTIAL: &str = "capabilities-credential-000000000000";
const AUDIENCE: &str = "edge";

/// The handlers read the wall clock themselves — the API state carries no clock — so a session
/// or grant seeded here has to be minted on that same clock to be live when the handler checks it.
fn now() -> jiff::Timestamp {
    jiff::Timestamp::now() // wall-clock: the handlers under test read the clock themselves
}

/// The real public pipeline, so a refusal is rendered by the same middleware production uses.
fn app(state: ApiState) -> Router {
    let config = PublicConfig {
        bind: "127.0.0.1:0".parse().expect("a socket address"),
        request_timeout_seconds: 15,
        max_body_bytes: 1_048_576,
        max_concurrent_requests: 64,
        actor_requests_per_minute: 120,
    };
    platform_http::observe::public_router(
        Arc::new(HttpState::new(RuntimeRole::Edge)),
        &config,
        platform_public_api::routes(std::sync::Arc::new(state)),
    )
}

/// A deployment: `database_reachable` is what the readiness prober last found, `bus` whether one is
/// configured at all.
fn deployment(harness: &TestDatabase, database_reachable: bool, bus: bool) -> ApiState {
    let health = Arc::new(RuntimeState::new(RuntimeRole::Edge));
    health.set_database_reachable(database_reachable);
    ApiState::new(harness.database.clone(), AUDIENCE, health, bus)
}

async fn seed(pool: &sqlx::PgPool, credential: &str) -> uuid::Uuid {
    let user = platform_identity::user::create_user(pool, now())
        .await
        .expect("a user");
    platform_identity::session::create_session(
        pool,
        &NewSession {
            user_id: user.user_id,
            kind: SessionKind::Browser,
            device_id: None,
            audience: AUDIENCE,
            token: Some(auth::credential_digest(credential)),
            issued_at: now(),
            expires_at: now() + jiff::SignedDuration::from_hours(1),
        },
    )
    .await
    .expect("a session");
    user.user_id
}

fn ask(credential: Option<&str>) -> Request<Body> {
    let mut request = Request::builder().method("GET").uri("/v1/capabilities");
    if let Some(credential) = credential {
        request = request.header("authorization", format!("Bearer {credential}"));
    }
    request.body(Body::empty()).expect("a request")
}

async fn send(app: &Router, request: Request<Body>) -> (StatusCode, serde_json::Value) {
    let response = app.clone().oneshot(request).await.expect("a response");
    let status = response.status();
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("a body")
        .to_bytes();
    let json = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
    (status, json)
}

/// The names in a capability document.
fn names(body: &serde_json::Value) -> Vec<String> {
    body["capabilities"]
        .as_array()
        .expect("an array")
        .iter()
        .map(|value| value.as_str().expect("a string").to_owned())
        .collect()
}

/// Owner-only names from a capability document, without deployment-wide member capabilities.
fn operational_names(body: &serde_json::Value) -> Vec<String> {
    let operational = [
        AUDIT_INSPECT_CAPABILITY,
        OPERATIONS_INSPECT_CAPABILITY,
        SCHEDULES_INSPECT_CAPABILITY,
    ];
    names(body)
        .into_iter()
        .filter(|name| operational.contains(&name.as_str()))
        .collect()
}

/// P-9. Operational capabilities follow the live owner grant for the authenticated principal.
///
/// The final request removes the grants relation after authentication data has been seeded. The
/// session remains valid, so a successful document or an authorization refusal would both hide a
/// dependency failure in the grant lookup.
#[tokio::test]
async fn operational_capabilities_follow_live_owner_grant() {
    let harness = TestDatabase::create().await.expect("a test database");
    let user_id = seed(harness.pool(), CREDENTIAL).await;
    let app = app(deployment(&harness, true, true));

    let (status, member) = send(&app, ask(Some(CREDENTIAL))).await;
    assert_eq!(status, StatusCode::OK, "{member}");
    assert!(operational_names(&member).is_empty(), "{member}");

    platform_identity::grant::grant(harness.pool(), user_id, PLATFORM_OWNER_GRANT, now(), None)
        .await
        .expect("the owner grant");

    let (status, owner) = send(&app, ask(Some(CREDENTIAL))).await;
    assert_eq!(status, StatusCode::OK, "{owner}");
    assert_eq!(
        operational_names(&owner),
        [
            AUDIT_INSPECT_CAPABILITY,
            OPERATIONS_INSPECT_CAPABILITY,
            SCHEDULES_INSPECT_CAPABILITY,
        ],
        "owner capabilities must be canonical and sorted: {owner}"
    );

    assert!(
        platform_identity::grant::revoke(harness.pool(), user_id, PLATFORM_OWNER_GRANT, now(),)
            .await
            .expect("the owner revocation")
    );
    let (status, revoked) = send(&app, ask(Some(CREDENTIAL))).await;
    assert_eq!(status, StatusCode::OK, "{revoked}");
    assert!(operational_names(&revoked).is_empty(), "{revoked}");

    sqlx::query("drop table identity.grants")
        .execute(harness.pool())
        .await
        .expect("the disposable grant lookup is made unavailable");
    let (status, unavailable) = send(&app, ask(Some(CREDENTIAL))).await;
    assert_eq!(status, StatusCode::GATEWAY_TIMEOUT, "{unavailable}");
    assert_eq!(unavailable["code"], "platform.request.timeout");
}

/// P-1. The response carries Platform's fixed members plus the explicitly stale service sections.
///
/// The shape is a contract with every client, so a member added by accident — a health field, a
/// service name, a count — is a leak or a promise, and both are worth failing a build over.
#[tokio::test]
async fn the_document_is_the_shape_s12_fixes_and_nothing_more() {
    let harness = TestDatabase::create().await.expect("a test database");
    seed(harness.pool(), CREDENTIAL).await;
    let app = app(deployment(&harness, true, true));

    let (status, body) = send(&app, ask(Some(CREDENTIAL))).await;

    assert_eq!(status, StatusCode::OK);
    let object = body.as_object().expect("an object");
    let mut members: Vec<&str> = object.keys().map(String::as_str).collect();
    members.sort_unstable();
    assert_eq!(
        members,
        [
            "api_version",
            "capabilities",
            "minimum_client_versions",
            "services"
        ],
        "S12 fixes these members: {body}"
    );
    assert_eq!(body["api_version"], "1.0");
    assert_eq!(body["minimum_client_versions"]["web"], "1.0");
    assert_eq!(body["minimum_client_versions"]["mobile"], "1.0");
    assert_eq!(body["services"], serde_json::json!([]));
}

/// P-2. A whole deployment reports the capability it can honour.
#[tokio::test]
async fn a_whole_deployment_reports_content_submit() {
    let harness = TestDatabase::create().await.expect("a test database");
    seed(harness.pool(), CREDENTIAL).await;
    let app = app(deployment(&harness, true, true));

    let (status, body) = send(&app, ask(Some(CREDENTIAL))).await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(names(&body), vec![Capability::ContentSubmit.as_str()]);
}

/// A client offers to send a file only where Edge has a place for it.
#[tokio::test]
async fn a_configured_file_root_reports_content_submit_file() {
    let harness = TestDatabase::create().await.expect("a test database");
    seed(harness.pool(), CREDENTIAL).await;
    let mut state = deployment(&harness, true, true);
    let store = platform_public_api::capture_files::store::FileStore::new("/srv/blobs".into());
    state.capture_files = Some(Arc::new(store));

    let (status, body) = send(&app(state), ask(Some(CREDENTIAL))).await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(names(&body), ["content.submit", "content.submit_file"]);
}

/// P-3. No bus, no `content.submit`.
///
/// The subtle case, and the reason the requirement is not simply "a database": a capture IS
/// accepted durably without a bus — the outbox is the durable half — but nothing ever publishes the
/// command, so the operation never progresses. Reporting the capability would tell a client a
/// feature works when from its side it does not.
#[tokio::test]
async fn without_a_bus_the_capability_is_absent_even_though_the_route_answers() {
    let harness = TestDatabase::create().await.expect("a test database");
    seed(harness.pool(), CREDENTIAL).await;
    let app = app(deployment(&harness, true, false));

    let (status, body) = send(&app, ask(Some(CREDENTIAL))).await;

    assert_eq!(status, StatusCode::OK);
    assert!(names(&body).is_empty(), "{body}");

    // And the route it names is still there, which is exactly the discrepancy the document exists
    // to describe: the request is accepted, the work will not happen.
    let capture = Request::builder()
        .method("POST")
        .uri("/v1/captures")
        .header("authorization", format!("Bearer {CREDENTIAL}"))
        .header("idempotency-key", "p3")
        .header("content-type", "application/json")
        .body(Body::from(r#"{"url":"https://example.test/a"}"#))
        .expect("a request");
    let (status, _) = send(&app, capture).await;
    assert_eq!(status, StatusCode::ACCEPTED);
}

/// P-4. A database the prober cannot reach removes the capability, and the fact is the one
/// `/health/ready` publishes rather than a second opinion.
#[tokio::test]
async fn an_unreachable_database_removes_the_capability() {
    let harness = TestDatabase::create().await.expect("a test database");
    seed(harness.pool(), CREDENTIAL).await;
    let health = Arc::new(RuntimeState::new(RuntimeRole::Edge));
    health.set_database_reachable(true);
    let app = app(ApiState::new(
        harness.database.clone(),
        AUDIENCE,
        Arc::clone(&health),
        true,
    ));

    let (_, before) = send(&app, ask(Some(CREDENTIAL))).await;
    assert_eq!(names(&before), vec![Capability::ContentSubmit.as_str()]);

    // The prober's next pass finds nothing. Same process, same state object.
    health.set_database_reachable(false);

    let (status, after) = send(&app, ask(Some(CREDENTIAL))).await;
    assert_eq!(status, StatusCode::OK);
    assert!(names(&after).is_empty(), "{after}");
}

/// P-5. The route authenticates like every other `/v1` route, and refuses identically.
#[tokio::test]
async fn the_route_is_authenticated() {
    let harness = TestDatabase::create().await.expect("a test database");
    seed(harness.pool(), CREDENTIAL).await;
    let app = app(deployment(&harness, true, true));

    for credential in [None, Some("not-a-credential")] {
        let (status, body) = send(&app, ask(credential)).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{credential:?}");
        assert_eq!(
            body["code"], "platform.auth.unauthenticated",
            "a missing credential and a wrong one must be indistinguishable: {body}"
        );
    }
}

/// P-6. The drift gate, in the direction that matters: every name this build can print is a name
/// this build serves a route for.
///
/// A capability whose route does not exist is a button that 404s. Adding a variant to the
/// vocabulary therefore fails here until the route family that implements it is served, which is
/// what ADR-0008 means by "a name on this list is a promise the route tree has to keep".
#[test]
fn every_capability_names_a_route_this_build_serves() {
    let served: Vec<&str> = platform_public_api::surface()
        .routes
        .iter()
        .map(|route| route.path)
        .collect();

    for capability in Capability::ALL {
        let required = match capability {
            Capability::ContentSubmit => "/v1/captures",
            Capability::ContentSubmitFile => "/v1/captures/files",
            Capability::LibraryReadState => "/v1/library/items/{analysis_id}/read-state",
            Capability::LibrarySearch => "/v1/library/search",
            Capability::NotesVaults => "/v1/notes/connections",
            Capability::SessionsPasskeys => "/v1/passkeys/registrations",
            Capability::SitesManage => "/v1/sites",
            Capability::TelegramMiniApp => "/v1/sessions/telegram",
            // A new variant arrives here and fails until somebody names the route it promises,
            // which is the point: the vocabulary may not grow ahead of the route tree.
            _ => panic!("{capability} names no route in this test; add the one it promises"),
        };
        assert!(
            served.contains(&required),
            "{capability} promises {required}, which nothing serves: {served:?}"
        );
    }
}

/// P-7. The array is sorted, so two consecutive responses from an unchanged deployment are
/// byte-identical and a client may compare them.
#[test]
fn the_vocabulary_is_sorted() {
    let names: Vec<&str> = Capability::ALL.iter().map(|c| c.as_str()).collect();
    let mut sorted = names.clone();
    sorted.sort_unstable();
    assert_eq!(names, sorted, "Capability::ALL must be in wire order");
}

/// P-8. Every path the generated document promises is a path this router actually serves.
///
/// The other direction of the drift gate, and the one a structural argument cannot make on its
/// own: the route table produces both the router and the document, so they agree by construction —
/// but only if the table's paths are the strings `axum` matches on. This sends a real request to
/// each and refuses to accept the router's own "no route matched".
#[tokio::test]
async fn every_documented_path_is_served() {
    let harness = TestDatabase::create().await.expect("a test database");
    // The notes connect and the site routes of Edge are served only where the deployment routes
    // the notes and the sites service.
    let mut state = deployment(&harness, true, true);
    let route = |prefix: &str, listener: &str| GatewayRouteConfig {
        prefix: prefix.to_owned(),
        listener: listener.parse().expect("a socket address"),
        class: Some(GatewayRouteClass::Control),
        capabilities_path: "/v1/capabilities".to_owned(),
        archive_receipt_path: "/v1/ai-archives/receipt".to_owned(),
    };
    state.gateway = platform_public_api::gateway::Gateway::from_config(&GatewayConfig {
        routes: BTreeMap::from([
            ("notes".to_owned(), route("/v1/notes", "127.0.0.1:8099")),
            ("sites".to_owned(), route("/v1/sites", "127.0.0.1:8100")),
            ("github".to_owned(), route("/v1/gh", "127.0.0.1:8092")),
            ("claude".to_owned(), route("/v1/claude", "127.0.0.1:8097")),
            ("threads".to_owned(), route("/v1/threads", "127.0.0.1:8101")),
            ("vault".to_owned(), route("/v1/vault", "127.0.0.1:8093")),
            (
                "instagram".to_owned(),
                route("/v1/instagram", "127.0.0.1:8095"),
            ),
        ]),
        ..GatewayConfig::default()
    });
    // The routes of the web client answer only where its origin is configured, and only to it.
    let origin = "https://app.example.org";
    state.web_origin = Some(origin.to_owned());
    state.passkeys = Some(Arc::new(
        platform_identity::passkey::RelyingParty::new(
            "example.org",
            &origin.parse().expect("an origin"),
        )
        .expect("a relying party"),
    ));
    let app = app(state);

    for route in platform_public_api::surface().routes {
        let path = route
            .path
            .replace("{operation_id}", "01a018ae-b4e5-7f90-a17f-1e60c8ce61be")
            .replace("{passkey_id}", "01a018ae-b4e5-7f90-a17f-1e60c8ce61be")
            .replace("{relay_id}", "01a018ae-b4e5-7f90-a17f-1e60c8ce61be")
            .replace("{provider}", "github")
            .replace("{token}", "rst_0v8k4a2j9pm1d7n5tp3es6uab")
            .replace("{index}", "0")
            .replace("{site}", "demo-site");
        let method = match route.method {
            platform_api_doc::Method::Get => "GET",
            platform_api_doc::Method::Post => "POST",
            platform_api_doc::Method::Put => "PUT",
            platform_api_doc::Method::Patch => "PATCH",
            platform_api_doc::Method::Delete => "DELETE",
        };
        let request = Request::builder()
            .method(method)
            .uri(&path)
            .header("origin", origin)
            .header("x-ratatoskr-web-request", "1")
            .body(Body::empty())
            .expect("a request");
        let (status, body) = send(&app, request).await;

        // What this rules out is the ROUTER's own two failures. A route that authenticates answers
        // 401 without a credential; a public one gets far enough to complain about the request
        // itself, which is equally proof that something is serving the path.
        assert_ne!(
            body["code"], "platform.route.not_found",
            "{method} {path} is documented and nothing serves it"
        );
        assert_ne!(
            body["code"], "platform.route.method_not_allowed",
            "{method} {path} is documented under the wrong method"
        );
        if route.path == "/v1/status" {
            assert_eq!(
                status,
                StatusCode::OK,
                "{method} {path} is the anonymous read-only status route: {body}"
            );
        } else if route.path == "/v1/sessions/passkey/challenges" {
            assert_eq!(
                status,
                StatusCode::CREATED,
                "a challenge needs no body: {body}"
            );
        } else if route.security == platform_api_doc::Security::None {
            assert_eq!(
                status,
                StatusCode::BAD_REQUEST,
                "{method} {path} is public, so an empty request is a CLIENT error: {body}"
            );
        } else if route.operation_id == "closeBrowserSession" {
            assert_eq!(status, StatusCode::NO_CONTENT, "a sign-out is idempotent");
        } else {
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{method} {path}: {body}");
            assert_eq!(
                body["code"], "platform.auth.unauthenticated",
                "{method} {path}"
            );
        }
    }
}

fn knowledge_gateway(listener: std::net::SocketAddr) -> GatewayConfig {
    GatewayConfig {
        routes: BTreeMap::from([(
            "knowledge".to_owned(),
            GatewayRouteConfig {
                prefix: "/v1/k".to_owned(),
                listener,
                class: Some(GatewayRouteClass::Control),
                capabilities_path: "/v1/capabilities".to_owned(),
                archive_receipt_path: "/v1/ai-archives/receipt".to_owned(),
            },
        )]),
        ..GatewayConfig::default()
    }
}

async fn stub(router: Router) -> (std::net::SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a loopback listener");
    let address = listener.local_addr().expect("a listener address");
    let task = tokio::spawn(async move {
        axum::serve(listener, router)
            .await
            .expect("the fixture server serves");
    });
    (address, task)
}

fn sampled(state: &ApiState) -> BTreeMap<String, f64> {
    let values = RecordedGauges::default();
    metrics::with_local_recorder(&GaugeRecorder(values.clone()), || {
        platform_public_api::capabilities::sample(state);
    });
    values.0.lock().expect("uncontended recorder").clone()
}

/// Library capabilities use the last background Knowledge observation, never a request-path probe.
#[tokio::test]
async fn library_capabilities_follow_last_knowledge_observation() {
    let harness = TestDatabase::create().await.expect("a test database");
    seed(harness.pool(), CREDENTIAL).await;
    let (address, task) = stub(Router::new().route(
        "/v1/capabilities",
        get(|| async {
            axum::Json(serde_json::json!({
                "service": "knowledge",
                "capabilities": ["library.search", "library.read_state"]
            }))
        }),
    ))
    .await;
    let mut state = deployment(&harness, true, true);
    state.gateway = platform_public_api::gateway::Gateway::from_config(&knowledge_gateway(address));
    state.gateway.refresh_capabilities().await;

    let (status, healthy) = send(&app(state.clone()), ask(Some(CREDENTIAL))).await;
    assert_eq!(status, StatusCode::OK, "{healthy}");
    let healthy_names = names(&healthy);
    assert!(
        healthy_names.contains(&"library.search".to_owned()),
        "{healthy}"
    );
    assert!(
        healthy_names.contains(&"library.read_state".to_owned()),
        "{healthy}"
    );
    let healthy_gauges = sampled(&state);
    assert_eq!(healthy_gauges.get("library.search"), Some(&1.0));
    assert_eq!(healthy_gauges.get("library.read_state"), Some(&1.0));

    task.abort();
    state.gateway.refresh_capabilities().await;
    let (status, unhealthy_body) = send(&app(state.clone()), ask(Some(CREDENTIAL))).await;
    assert_eq!(status, StatusCode::OK, "{unhealthy_body}");
    let stale_names = names(&unhealthy_body);
    assert!(
        !stale_names.contains(&"library.search".to_owned()),
        "{unhealthy_body}"
    );
    assert!(
        !stale_names.contains(&"library.read_state".to_owned()),
        "{unhealthy_body}"
    );
    let stale_gauges = sampled(&state);
    assert_eq!(stale_gauges.get("library.search"), Some(&0.0));
    assert_eq!(stale_gauges.get("library.read_state"), Some(&0.0));
}

/// A reachable service with a partial or unrelated document is not the required Knowledge surface.
#[tokio::test]
async fn library_capabilities_require_both_declared_knowledge_surfaces() {
    let harness = TestDatabase::create().await.expect("a test database");
    seed(harness.pool(), CREDENTIAL).await;
    let (address, task) = stub(Router::new().route(
        "/v1/capabilities",
        get(|| async {
            axum::Json(serde_json::json!({
                "service": "knowledge",
                "capabilities": ["library.search"]
            }))
        }),
    ))
    .await;
    let mut state = deployment(&harness, true, true);
    state.gateway = platform_public_api::gateway::Gateway::from_config(&knowledge_gateway(address));
    state.gateway.refresh_capabilities().await;

    let (status, body) = send(&app(state.clone()), ask(Some(CREDENTIAL))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let capability_names = names(&body);
    assert!(
        !capability_names.contains(&"library.search".to_owned()),
        "{body}"
    );
    assert!(
        !capability_names.contains(&"library.read_state".to_owned()),
        "{body}"
    );
    let gauges = sampled(&state);
    assert_eq!(gauges.get("library.search"), Some(&0.0));
    assert_eq!(gauges.get("library.read_state"), Some(&0.0));

    task.abort();
    harness.cleanup().await.expect("cleanup");
}

fn archive_gateway(listener: std::net::SocketAddr) -> GatewayConfig {
    GatewayConfig {
        routes: BTreeMap::from([(
            "chatgpt".to_owned(),
            GatewayRouteConfig {
                prefix: "/v1/chatgpt".to_owned(),
                listener,
                class: Some(GatewayRouteClass::Transfer),
                capabilities_path: "/v1/capabilities".to_owned(),
                archive_receipt_path: "/v1/ai-archives/receipt".to_owned(),
            },
        )]),
        ..GatewayConfig::default()
    }
}

/// D2. A fresh probe is not enough: the receiver is ready only when its capability document says it
/// serves the archive receipt for THIS route. A different service on the port, an empty document,
/// the other provider's document and a missing document are all "not available", and each is a
/// distinct way the old check (the probe merely succeeded) answered true or could.
#[tokio::test]
async fn archive_receiver_is_available_only_for_its_own_receipt_document() {
    use ratatoskr_ai_archive_contracts::platform_receipt::receipt_capability_document;

    async fn available_after_probe(router: Router) -> bool {
        let (address, task) = stub(router).await;
        let gateway = platform_public_api::gateway::Gateway::from_config(&archive_gateway(address));
        gateway.refresh_capabilities().await;
        let answer = gateway.archive_receiver_available("chatgpt").await;
        task.abort();
        answer
    }
    let serving = |document: serde_json::Value| {
        Router::new().route(
            "/v1/capabilities",
            get(move || {
                let document = document.clone();
                async move { axum::Json(document) }
            }),
        )
    };

    assert!(
        available_after_probe(serving(receipt_capability_document("chatgpt"))).await,
        "the receiver's own receipt document makes it available"
    );
    assert!(
        !available_after_probe(serving(serde_json::json!({}))).await,
        "an empty document is not a receiver"
    );
    assert!(
        !available_after_probe(serving(receipt_capability_document("claude"))).await,
        "the claude document under the chatgpt route is the wrong receiver"
    );
    assert!(
        !available_after_probe(Router::new()).await,
        "a 404 on the capability path is not a receiver"
    );
}

/// A gateway that routes the notes service, as the shipped Edge example does.
fn notes_gateway() -> GatewayConfig {
    GatewayConfig {
        routes: BTreeMap::from([(
            "notes".to_owned(),
            GatewayRouteConfig {
                prefix: "/v1/notes".to_owned(),
                listener: "127.0.0.1:8099".parse().expect("a socket address"),
                class: Some(GatewayRouteClass::Control),
                capabilities_path: "/v1/capabilities".to_owned(),
                archive_receipt_path: "/v1/ai-archives/receipt".to_owned(),
            },
        )]),
        ..GatewayConfig::default()
    }
}

/// `notes.vaults` (workspace change `add-notes-vault-connections`, task 9.24) is reported where the
/// deployment routes the notes service and the database is reachable, and nowhere else. The web
/// client shows its notes section only on this name.
#[tokio::test]
async fn notes_vaults_follows_the_notes_route() {
    let harness = TestDatabase::create().await.expect("a test database");
    seed(harness.pool(), CREDENTIAL).await;
    let routed = |database_reachable: bool| {
        let mut state = deployment(&harness, database_reachable, true);
        state.gateway = platform_public_api::gateway::Gateway::from_config(&notes_gateway());
        app(state)
    };

    let (status, body) = send(&routed(true), ask(Some(CREDENTIAL))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        names(&body).contains(&"notes.vaults".to_owned()),
        "a deployment that routes notes must report notes.vaults: {body}"
    );

    let (_, body) = send(
        &app(deployment(&harness, true, true)),
        ask(Some(CREDENTIAL)),
    )
    .await;
    assert!(
        !names(&body).contains(&"notes.vaults".to_owned()),
        "a deployment without the notes route must not report notes.vaults: {body}"
    );

    let (_, body) = send(&routed(false), ask(Some(CREDENTIAL))).await;
    assert!(
        !names(&body).contains(&"notes.vaults".to_owned()),
        "an unreachable database must remove notes.vaults: {body}"
    );
    harness.cleanup().await.expect("cleanup");
}

/// A gateway that routes the sites service, as the shipped Edge example does.
fn sites_gateway() -> GatewayConfig {
    GatewayConfig {
        routes: BTreeMap::from([(
            "sites".to_owned(),
            GatewayRouteConfig {
                prefix: "/v1/sites".to_owned(),
                listener: "127.0.0.1:8100".parse().expect("a socket address"),
                class: Some(GatewayRouteClass::Control),
                capabilities_path: "/v1/capabilities".to_owned(),
                archive_receipt_path: "/v1/ai-archives/receipt".to_owned(),
            },
        )]),
        ..GatewayConfig::default()
    }
}

/// `sites.manage` (workspace change `add-site-publications`, task 6.16) is reported to the owner
/// where the deployment routes the sites service and the database is reachable, and nowhere else.
/// The web client shows its sites section only on this name.
#[tokio::test]
async fn sites_manage_follows_the_sites_route() {
    let harness = TestDatabase::create().await.expect("a test database");
    let owner = seed(harness.pool(), CREDENTIAL).await;
    platform_identity::grant::grant(harness.pool(), owner, PLATFORM_OWNER_GRANT, now(), None)
        .await
        .expect("the owner grant");
    let routed = |database_reachable: bool| {
        let mut state = deployment(&harness, database_reachable, true);
        state.gateway = platform_public_api::gateway::Gateway::from_config(&sites_gateway());
        app(state)
    };

    let (status, body) = send(&routed(true), ask(Some(CREDENTIAL))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        names(&body).contains(&"sites.manage".to_owned()),
        "a deployment that routes sites must report sites.manage: {body}"
    );

    let (_, body) = send(
        &app(deployment(&harness, true, true)),
        ask(Some(CREDENTIAL)),
    )
    .await;
    assert!(
        !names(&body).contains(&"sites.manage".to_owned()),
        "a deployment without the sites route must not report sites.manage: {body}"
    );

    let (_, body) = send(&routed(false), ask(Some(CREDENTIAL))).await;
    assert!(
        !names(&body).contains(&"sites.manage".to_owned()),
        "an unreachable database must remove sites.manage: {body}"
    );
    harness.cleanup().await.expect("cleanup");
}
