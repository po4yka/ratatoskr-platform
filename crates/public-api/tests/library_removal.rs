//! A user deletes an item of the library, brings a source back or asks for a new analysis
//! (`docs/specs/library-deletion.md`).

#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    reason = "assertions in a test binary"
)]

mod common_session;

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::response::IntoResponse as _;
use axum::{Json, Router};
use common_session::{AUDIENCE, CREDENTIAL, now, seed_session, send, state};
use http::{Request, StatusCode};
use platform_core::config::{GatewayConfig, GatewayRouteClass, GatewayRouteConfig};
use platform_identity::SessionKind;
use platform_persistence::test_support::TestDatabase;
use platform_public_api::gateway::Gateway;
use platform_public_api::{ApiState, feed_reader::FeedReaderClient, library_removal};
use serde_json::{Value, json};
use uuid::Uuid;

const ANALYSIS: &str = "019d3d22-7631-74b0-beb2-98bf7619e5c1";
const SOURCE: &str = "019d3d22-7631-74b0-beb2-98bf7619e5d1";
const REMOVALS: &str = "/internal/library/removals";
const RETURNS: &str = "/internal/library/returns";
const REANALYSES: &str = "/internal/library/reanalyses";
const RESTATEMENTS: &str = "/internal/library/restatements";

/// The status of an answer that does not come in time.
const TOO_LATE: u16 = 599;

/// A service that gives the prepared answer of a path and remembers each call.
#[derive(Clone, Default)]
struct Stub {
    answers: Arc<Mutex<BTreeMap<String, (u16, Value)>>>,
    calls: Arc<Mutex<Vec<(String, Value)>>>,
}

impl Stub {
    fn answer(&self, path: &str, status: u16, body: Value) -> &Self {
        let mut answers = self.answers.lock().unwrap();
        answers.insert(path.to_owned(), (status, body));
        self
    }

    fn calls(&self, path: &str) -> Vec<Value> {
        let calls = self.calls.lock().unwrap();
        calls
            .iter()
            .filter(|(called, _)| called == path)
            .map(|(_, body)| body.clone())
            .collect()
    }

    async fn serve(&self) -> SocketAddr {
        let stub = self.clone();
        let router = Router::new().fallback(async move |request: Request<Body>| {
            let path = request.uri().path().to_owned();
            let bytes = axum::body::to_bytes(request.into_body(), 65_536)
                .await
                .expect("a body");
            let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
            stub.calls.lock().unwrap().push((path.clone(), body));
            let answer = stub.answers.lock().unwrap().get(&path).cloned();
            let (status, body) = answer.unwrap_or((404, Value::Null));
            if status == TOO_LATE {
                tokio::time::sleep(Duration::from_mins(1)).await;
            }
            (StatusCode::from_u16(status).unwrap(), Json(body)).into_response()
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("a loopback listener");
        let address = listener.local_addr().expect("an address");
        tokio::spawn(async move { axum::serve(listener, router).await });
        address
    }
}

/// Edge with Knowledge, the Extractor and the owner services of `routed`.
struct Edge {
    harness: TestDatabase,
    user: Uuid,
    knowledge: Stub,
    extractor: Stub,
    state: ApiState,
    app: Router,
}

impl Edge {
    async fn start(routed: &[(&str, &Stub)]) -> Self {
        Self::start_with(SessionKind::Browser, routed).await
    }

    async fn start_with(session: SessionKind, others: &[(&str, &Stub)]) -> Self {
        let harness = TestDatabase::create().await.expect("a test database");
        let user = seed_session(harness.pool(), CREDENTIAL, AUDIENCE, session).await;
        let (knowledge, extractor) = (Stub::default(), Stub::default());
        let mut routes = BTreeMap::from([("knowledge".to_owned(), knowledge.serve().await)]);
        for (name, stub) in others {
            routes.insert((*name).to_owned(), stub.serve().await);
        }
        let routes = routes.into_iter().map(|(name, listener)| {
            let route = GatewayRouteConfig {
                prefix: format!("/v1/r-{name}"),
                listener,
                class: Some(GatewayRouteClass::Control),
                capabilities_path: "/v1/capabilities".to_owned(),
                archive_receipt_path: "/v1/ai-archives/receipt".to_owned(),
            };
            (name, route)
        });
        let mut state = state(&harness);
        let mut gateway = GatewayConfig {
            routes: routes.collect(),
            ..GatewayConfig::default()
        };
        gateway.budgets.control.response_timeout_seconds = 3;
        state.gateway = Gateway::from_config(&gateway);
        state.feed_reader = Some(Arc::new(FeedReaderClient::new(
            state.gateway.clone(),
            extractor.serve().await,
            "a-service-secret".into(),
        )));
        knowledge.answer(REMOVALS, 200, json!({"state": "removed"}));
        extractor.answer(REMOVALS, 200, json!({"state": "removed"}));
        Self {
            app: common_session::app(state.clone()),
            harness,
            user,
            knowledge,
            extractor,
            state,
        }
    }

    /// Knowledge has the analysis of `family`, made from [`SOURCE`].
    fn has_analysis(&self, family: &str) {
        self.knowledge.answer(
            &format!("/internal/analyses/{ANALYSIS}"),
            200,
            json!({
                "analysis_id": ANALYSIS, "family": family, "contract_version": "article_v1",
                "provider": "a", "model": "b", "document_id": SOURCE, "title": null,
                "analyzed_at": "2026-12-24T10:00:00Z", "result": {}, "citations": [], "tags": [],
                "read_state": "read", "favorite": false,
                "newer_analysis_id": "019d3d22-7631-74b0-beb2-98bf7619e5c9",
            }),
        );
    }

    async fn call(&self, method: &str, uri: &str, key: Option<&str>) -> (StatusCode, Value) {
        let mut request = Request::builder()
            .method(method)
            .uri(uri)
            .header("authorization", format!("Bearer {CREDENTIAL}"));
        if let Some(key) = key {
            request = request.header("idempotency-key", key);
        }
        send(&self.app, request.body(Body::empty()).unwrap()).await
    }

    /// Work off what is due.
    async fn work(&self) {
        while library_removal::run_next(&self.state).await.unwrap() {}
    }

    async fn operations(&self) -> Vec<(Uuid, String, String)> {
        sqlx::query_as(
            "select operation_id, kind, status from operations.operations order by operation_id",
        )
        .fetch_all(self.harness.pool())
        .await
        .unwrap()
    }

    /// A capture of `owner` with one result.
    async fn capture(&self, owner: Uuid, ended: bool, kind: &str, target: &str) -> Uuid {
        let pool = self.harness.pool();
        let operation = platform_operations::accept(
            pool,
            owner,
            "content.capture.submit",
            "correlation:01a0153f-63e5-7010-a4c9-1fe6c43bcc39",
            None,
            Some("ratatoskr-extractor"),
            now(),
        )
        .await
        .unwrap()
        .operation_id;
        let result = json!({"result_kind": kind, "target": target});
        let result = serde_json::from_value(result).unwrap();
        platform_operations::record_result(pool, operation, &result, now())
            .await
            .unwrap();
        if ended {
            let mut transaction = pool.begin().await.unwrap();
            platform_operations::record_status(
                &mut transaction,
                operation,
                ratatoskr_operation_contracts::OperationStatus::Succeeded,
                None,
                None,
                None,
                now(),
            )
            .await
            .unwrap();
            transaction.commit().await.unwrap();
        }
        operation
    }
}

fn operation_of(body: &Value) -> Uuid {
    body["operation_id"].as_str().unwrap().parse().unwrap()
}

#[tokio::test]
async fn an_item_is_deleted_at_both_services() {
    let edge = Edge::start(&[]).await;
    edge.has_analysis("article");
    let uri = format!("/v1/library/items/{ANALYSIS}");
    let (status, body) = edge.call("DELETE", &uri, None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    let (status, body) = edge.call("DELETE", &uri, Some("one")).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert_eq!(body["status"], "accepted");
    let operation = operation_of(&body);
    edge.work().await;

    let asked = &edge.knowledge.calls(REMOVALS)[0];
    assert_eq!(asked["tenant"], format!("user:{}", edge.user));
    assert_eq!(asked["family"], "article");
    assert_eq!(asked["source_id"], SOURCE);
    let erased = &edge.extractor.calls(REMOVALS)[0];
    assert_eq!(erased["tenant"], asked["tenant"]);
    assert_eq!(erased["document_id"], SOURCE);
    assert_eq!(erased["requested_at"], asked["requested_at"]);
    let (_, view) = edge
        .call("GET", &format!("/v1/operations/{operation}"), None)
        .await;
    assert_eq!(view["status"], "succeeded", "{view}");
    assert_eq!(view["cancellable"], false);

    // The same request again is the same deletion, also when the analysis is gone.
    edge.knowledge
        .answer(&format!("/internal/analyses/{ANALYSIS}"), 404, Value::Null);
    let (status, body) = edge.call("DELETE", &uri, Some("one")).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert_eq!(operation_of(&body), operation);
    let (status, _) = edge.call("DELETE", &uri, Some("two")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(edge.operations().await.len(), 1);
    edge.harness.cleanup().await.unwrap();
}

#[tokio::test]
async fn a_service_that_is_away_only_delays_the_deletion() {
    let edge = Edge::start(&[]).await;
    edge.has_analysis("article");
    let uri = format!("/v1/library/items/{ANALYSIS}");
    edge.knowledge
        .answer(REMOVALS, 503, json!({"error": "library_unavailable"}));
    let (_, body) = edge.call("DELETE", &uri, Some("one")).await;
    let read = format!("/v1/operations/{}", operation_of(&body));
    edge.work().await;
    assert_eq!(edge.extractor.calls(REMOVALS), [] as [Value; 0]);
    let (_, view) = edge.call("GET", &read, None).await;
    assert_eq!(view["status"], "accepted", "{view}");

    let due = "update operations.library_deletions set next_attempt_at = requested_at";
    edge.knowledge
        .answer(REMOVALS, 200, json!({"state": "kept"}));
    edge.extractor
        .answer(REMOVALS, 200, json!({"state": "pending"}));
    sqlx::query(due).execute(edge.harness.pool()).await.unwrap();
    edge.work().await;
    let (_, view) = edge.call("GET", &read, None).await;
    assert_eq!(view["status"], "running", "{view}");
    assert_eq!(view["stage"], "erasing_files");

    edge.extractor
        .answer(REMOVALS, 200, json!({"state": "removed"}));
    sqlx::query(due).execute(edge.harness.pool()).await.unwrap();
    edge.work().await;
    let (_, view) = edge.call("GET", &read, None).await;
    assert_eq!(view["status"], "succeeded", "{view}");
    edge.harness.cleanup().await.unwrap();
}

#[tokio::test]
async fn an_article_needs_the_extractor() {
    let mut edge = Edge::start(&[]).await;
    edge.state.feed_reader = None;
    edge.app = common_session::app(edge.state.clone());
    let uri = format!("/v1/library/items/{ANALYSIS}");
    edge.has_analysis("article");
    let (status, body) = edge.call("DELETE", &uri, Some("one")).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(edge.operations().await.len(), 0);

    edge.has_analysis("note");
    let (status, body) = edge.call("DELETE", &uri, Some("one")).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    edge.harness.cleanup().await.unwrap();
}

#[tokio::test]
async fn an_item_without_an_analysis_is_deleted_by_its_capture() {
    let edge = Edge::start(&[]).await;
    let document = format!("document:{SOURCE}");
    let capture = edge
        .capture(edge.user, true, "content.document", &document)
        .await;
    let running = edge
        .capture(edge.user, false, "content.document", &document)
        .await;
    let foreign = edge
        .capture(Uuid::now_v7(), true, "content.document", &document)
        .await;
    let post = edge
        .capture(
            edge.user,
            true,
            "social.post",
            &format!("social_source:{SOURCE}"),
        )
        .await;
    let other = edge.capture(edge.user, true, "notes.file", "file:1").await;
    let uri = |id: Uuid| format!("/v1/library/captures/{id}");

    let (status, body) = edge.call("DELETE", &uri(running), Some("a")).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], "platform.library.capture_running");
    for id in [foreign, other, Uuid::now_v7()] {
        let (status, body) = edge.call("DELETE", &uri(id), Some("a")).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    }
    let (status, first) = edge.call("DELETE", &uri(capture), Some("a")).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{first}");
    let (status, _) = edge.call("DELETE", &uri(post), Some("b")).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    edge.work().await;
    let families: Vec<Value> = edge
        .knowledge
        .calls(REMOVALS)
        .iter()
        .map(|call| call["family"].clone())
        .collect();
    assert!(families.contains(&json!("article")) && families.contains(&json!("social")));

    // The clients see it, and the bot reads it in pages.
    let (_, view) = edge
        .call("GET", &format!("/v1/operations/{capture}"), None)
        .await;
    assert_eq!(view["item_removed"], true, "{view}");
    let (_, list) = edge.call("GET", "/v1/operations?limit=100", None).await;
    for row in list["operations"].as_array().unwrap() {
        let gone = [capture, running, post]
            .map(|id| json!(id))
            .contains(&row["operation_id"]);
        assert_eq!(row["item_removed"], gone, "{row}");
    }
    let mut seen = Vec::new();
    let mut cursor = String::new();
    loop {
        let uri = format!("/v1/library/removals?limit=2{cursor}");
        let (status, page) = edge.call("GET", &uri, None).await;
        assert_eq!(status, StatusCode::OK, "{page}");
        let items = page["items"].as_array().unwrap().clone();
        cursor = format!("&cursor={}", page["next_cursor"].as_str().unwrap());
        if items.is_empty() {
            break;
        }
        seen.extend(items.iter().map(operation_of));
    }
    seen.sort();
    let mut expected = vec![capture, running, post];
    expected.sort();
    assert_eq!(seen, expected);
    let (status, _) = edge
        .call("GET", "/v1/library/removals?cursor=nonsense", None)
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // It is deleted once, and the same request again is the same deletion.
    let (status, _) = edge.call("DELETE", &uri(capture), Some("c")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (_, again) = edge.call("DELETE", &uri(capture), Some("a")).await;
    assert_eq!(again, first);
    edge.harness.cleanup().await.unwrap();
}

#[tokio::test]
async fn a_new_analysis_is_one_operation_of_knowledge() {
    let edge = Edge::start(&[]).await;
    edge.has_analysis("social");
    let uri = format!("/v1/library/items/{ANALYSIS}/reanalysis");
    let (status, _) = edge.call("POST", &uri, None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Knowledge takes nothing now, so nothing is left behind, and the same key is a clean new try.
    edge.knowledge
        .answer(REANALYSES, 503, json!({"error": "library_unavailable"}));
    let (status, body) = edge.call("POST", &uri, Some("one")).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(edge.operations().await.len(), 0);

    edge.knowledge
        .answer(REANALYSES, 202, json!({"operation_id": Uuid::nil()}));
    let (status, body) = edge.call("POST", &uri, Some("one")).await;
    // An operation that Platform does not have cannot be shown.
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{body}");
    assert_eq!(edge.operations().await.len(), 0);

    // Nobody knows whether Knowledge took a request that it answers too late. The same key asks for the
    // same operation again.
    edge.knowledge.answer(REANALYSES, TOO_LATE, Value::Null);
    let (status, body) = edge.call("POST", &uri, Some("one")).await;
    assert_eq!(status, StatusCode::GATEWAY_TIMEOUT, "{body}");
    let asked = edge.knowledge.calls(REANALYSES).pop().unwrap();
    let open = operation_of(&asked);
    edge.knowledge
        .answer(REANALYSES, 202, json!({"operation_id": open}));
    let (status, body) = edge.call("POST", &uri, Some("one")).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert_eq!(operation_of(&body), open);
    assert_eq!(edge.knowledge.calls(REANALYSES).pop().unwrap(), asked);
    assert_eq!(asked["tenant"], format!("user:{}", edge.user));
    assert_eq!(asked["analysis_id"], ANALYSIS);
    let (_, view) = edge
        .call("GET", &format!("/v1/operations/{open}"), None)
        .await;
    assert_eq!(view["cancellable"], true, "{view}");

    // A second click joins it, and its own key leads there from then on.
    edge.knowledge
        .answer(REANALYSES, 202, json!({"operation_id": open}));
    for _ in 0..2 {
        let (status, body) = edge.call("POST", &uri, Some("two")).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        assert_eq!(operation_of(&body), open);
    }
    let kinds = edge.operations().await;
    assert_eq!(kinds.len(), 1, "{kinds:?}");
    assert_eq!(kinds[0].1, "library.item.reanalyze");
    assert!(platform_operations::authority::allows(
        &kinds[0].1,
        "ratatoskr-knowledge"
    ));

    edge.knowledge
        .answer(REANALYSES, 404, json!({"error": "analysis_not_found"}));
    let (status, _) = edge.call("POST", &uri, Some("three")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(edge.operations().await.len(), 1);
    edge.harness.cleanup().await.unwrap();
}

#[tokio::test]
async fn a_source_comes_back_with_the_help_of_its_owner() {
    let (github, x, threads) = (Stub::default(), Stub::default(), Stub::default());
    let edge = Edge::start(&[("github", &github), ("x", &x), ("threads", &threads)]).await;
    edge.knowledge
        .answer(RETURNS, 200, json!({"state": "returned"}));
    let uri = |family: &str| format!("/v1/library/sources/{family}/{SOURCE}/return");
    let gone = |service: &str| {
        json!({
            "code": format!("{service}.library.source_not_found"),
            "message": "The source does not exist.",
            "retryable": false,
        })
    };

    let cases = [
        (200, json!({"state": "stated"}), "requested"),
        (200, json!({"state": "unavailable"}), "not_available"),
        (404, gone("github"), "source_gone"),
        // A version without the route.
        (404, Value::Null, "when_changed"),
        (405, Value::Null, "when_changed"),
    ];
    for (status, answer, state) in cases {
        github.answer(RESTATEMENTS, status, answer);
        let (status, body) = edge.call("POST", &uri("repository"), None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body, json!({"state": state}));
    }
    assert_eq!(
        github.calls(RESTATEMENTS)[0],
        json!({"owner": edge.user, "family": "repository", "source_id": SOURCE})
    );
    let returned = &edge.knowledge.calls(RETURNS)[0];
    assert_eq!(returned["tenant"], format!("user:{}", edge.user));
    assert_eq!(returned["family"], "repository");
    assert_eq!(returned["source_id"], SOURCE);

    // One of the social services has the post. Instagram is not connected here.
    x.answer(RESTATEMENTS, 404, gone("x"));
    threads.answer(RESTATEMENTS, 200, json!({"state": "stated"}));
    let (_, body) = edge.call("POST", &uri("social"), None).await;
    assert_eq!(body["state"], "requested");
    threads.answer(RESTATEMENTS, 404, gone("threads"));
    // The post can be one of Instagram, so nobody may say that it is gone.
    let (_, body) = edge.call("POST", &uri("social"), None).await;
    assert_eq!(body["state"], "when_changed");
    // No service that could have the note is connected.
    let (_, body) = edge.call("POST", &uri("note"), None).await;
    assert_eq!(body["state"], "when_changed");

    let (status, _) = edge.call("POST", &uri("article"), None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    edge.knowledge
        .answer(RETURNS, 404, json!({"error": "source_not_removed"}));
    let asked = github.calls(RESTATEMENTS).len();
    let (status, _) = edge.call("POST", &uri("repository"), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(github.calls(RESTATEMENTS).len(), asked);
    edge.harness.cleanup().await.unwrap();
}

/// The block has ended by then, so the page of the source no longer offers the return.
#[tokio::test]
async fn a_return_goes_on_when_the_service_does_not_answer() {
    let github = Stub::default();
    let edge = Edge::start(&[("github", &github)]).await;
    edge.knowledge
        .answer(RETURNS, 200, json!({"state": "returned"}));
    let uri = format!("/v1/library/sources/repository/{SOURCE}/return");
    let waiting = async || {
        sqlx::query_scalar::<_, i64>("select count(*) from operations.library_returns")
            .fetch_one(edge.harness.pool())
            .await
            .unwrap()
    };
    // The time of the next try has come.
    let due = async |age: &str| {
        sqlx::query(
            "update operations.library_returns
                set next_attempt_at = next_attempt_at - interval '1 hour',
                    requested_at = requested_at - $1::interval",
        )
        .bind(age)
        .execute(edge.harness.pool())
        .await
        .unwrap();
        library_removal::run_next(&edge.state).await.unwrap()
    };

    github.answer(RESTATEMENTS, 503, Value::Null);
    let (status, body) = edge.call("POST", &uri, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, json!({"state": "waiting"}));
    assert!(!library_removal::run_next(&edge.state).await.unwrap());
    assert_eq!(github.calls(RESTATEMENTS).len(), 1);

    assert!(due("0 hours").await);
    assert_eq!(waiting().await, 1);
    github.answer(RESTATEMENTS, 200, json!({"state": "stated"}));
    assert!(due("0 hours").await);
    let calls = github.calls(RESTATEMENTS);
    assert_eq!((calls.len(), waiting().await), (3, 0));
    assert_eq!(calls[2], calls[0]);

    // An answer at once leaves nothing to do, a day without one ends the tries, and a new deletion too.
    edge.call("POST", &uri, None).await;
    assert_eq!(waiting().await, 0);
    github.answer(RESTATEMENTS, 503, Value::Null);
    edge.call("POST", &uri, None).await;
    assert!(!due("25 hours").await);
    assert_eq!(waiting().await, 0);
    edge.call("POST", &uri, None).await;
    edge.has_analysis("repository");
    let item = format!("/v1/library/items/{ANALYSIS}");
    let (status, _) = edge.call("DELETE", &item, Some("away")).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    assert_eq!(waiting().await, 0);
    edge.harness.cleanup().await.unwrap();
}

#[tokio::test]
async fn a_removed_source_and_an_older_analysis_say_so() {
    let edge = Edge::start(&[]).await;
    let uri = format!("/v1/library/sources/repository/{SOURCE}/analysis");
    let path = "/internal/analyses/by-source";
    edge.knowledge
        .answer(path, 404, json!({"error": "source_removed"}));
    let (status, body) = edge.call("GET", &uri, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["code"], "platform.library.source_removed", "{body}");
    edge.knowledge
        .answer(path, 404, json!({"error": "analysis_waits"}));
    let (_, body) = edge.call("GET", &uri, None).await;
    assert_eq!(body["code"], "platform.resource.not_found", "{body}");

    edge.has_analysis("repository");
    let (_, body) = edge
        .call("GET", &format!("/v1/library/items/{ANALYSIS}"), None)
        .await;
    assert_eq!(
        body["newer_analysis_id"], "019d3d22-7631-74b0-beb2-98bf7619e5c9",
        "{body}"
    );
    edge.harness.cleanup().await.unwrap();
}

/// The bot shows the end of the repeat in its own message, so there is no second one.
#[tokio::test]
async fn the_bot_follows_a_new_analysis_that_it_asked_for() {
    for (kind, follows) in [
        (SessionKind::TelegramMiniApp, true),
        (SessionKind::Browser, false),
    ] {
        let edge = Edge::start_with(kind, &[]).await;
        edge.has_analysis("article");
        let uri = format!("/v1/library/items/{ANALYSIS}/reanalysis");
        edge.knowledge.answer(REANALYSES, TOO_LATE, json!({}));
        let (status, _) = edge.call("POST", &uri, Some("again")).await;
        assert_eq!(status, StatusCode::GATEWAY_TIMEOUT);
        let followed: bool =
            sqlx::query_scalar("select followed_by_bot from operations.operations")
                .fetch_one(edge.harness.pool())
                .await
                .unwrap();
        assert_eq!(followed, follows);
        edge.harness.cleanup().await.unwrap();
    }
}
