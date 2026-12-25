//! The cancellation and listing routes, end to end against the real pipeline.

#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::unwrap_used,
    reason = "assertions in a test binary"
)]

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use http::{Request, StatusCode};
use http_body_util::BodyExt as _;
use platform_core::RuntimeRole;
use platform_core::config::PublicConfig;
use platform_http::HttpState;
use platform_identity::{NewSession, SessionKind};
use platform_persistence::test_support::TestDatabase;
use platform_public_api::{ApiState, auth};
use ratatoskr_event_envelope::CommandEnvelope;
use ratatoskr_operation_contracts::PlatformOperationCancelRequested;
use tower::ServiceExt as _;
use uuid::Uuid;

const CREDENTIAL: &str = "operations-route-credential";
const SECOND_CREDENTIAL: &str = "operations-second-credential";
const AUDIENCE: &str = "edge";
const KIND: &str = "content.capture.submit";
const OTHER_KIND: &str = "social.source.sync";
const CORRELATION: &str = "correlation:01a0153f-63e5-7010-a4c9-1fe6c43bcc39";

/// The subject every accepted cancellation must enqueue exactly once.
const CANCEL_SUBJECT: &str = "cmd.platform.operation.cancel_requested.v1";

/// The handlers read the wall clock themselves — the API state carries no clock — so a session
/// or grant seeded here has to be minted on that same clock to be live when the handler checks it.
fn now() -> jiff::Timestamp {
    jiff::Timestamp::now() // wall-clock: the handlers under test read the clock themselves
}

fn state(harness: &TestDatabase) -> ApiState {
    let health = Arc::new(platform_http::RuntimeState::new(RuntimeRole::Edge));
    health.set_database_reachable(true);
    ApiState::new(harness.database.clone(), AUDIENCE, health, true)
}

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

async fn seed(pool: &sqlx::PgPool, credential: &str, audience: &str) -> Uuid {
    let user = platform_identity::user::create_user(pool, now())
        .await
        .expect("a user");
    platform_identity::session::create_session(
        pool,
        &NewSession {
            user_id: user.user_id,
            kind: SessionKind::Browser,
            device_id: None,
            audience,
            token: Some(auth::credential_digest(credential)),
            issued_at: now(),
            expires_at: now() + jiff::SignedDuration::from_hours(1),
        },
    )
    .await
    .expect("a session");
    user.user_id
}

/// One owned operation in the given state, with its own acceptance instant. A capture is dispatched
/// to a lane, and only that lane may report for it (XR-021 R3-02): here to the extractor.
async fn seed_operation(pool: &sqlx::PgPool, owner: Uuid, kind: &str, minutes_ago: i64) -> Uuid {
    let reporter = (kind == KIND).then_some("ratatoskr-extractor");
    seed_reported_by(pool, owner, kind, reporter, minutes_ago).await
}

async fn seed_reported_by(
    pool: &sqlx::PgPool,
    owner: Uuid,
    kind: &str,
    reporter: Option<&str>,
    minutes_ago: i64,
) -> Uuid {
    let accepted_at = now() - jiff::SignedDuration::from_secs(60 * minutes_ago);
    let operation =
        platform_operations::accept(pool, owner, kind, CORRELATION, None, reporter, accepted_at)
            .await
            .expect("an operation");
    operation.operation_id
}

async fn advance(
    pool: &sqlx::PgPool,
    operation_id: Uuid,
    status: ratatoskr_operation_contracts::OperationStatus,
) {
    let mut transaction = pool.begin().await.expect("a transaction");
    platform_operations::record_status(
        &mut transaction,
        operation_id,
        status,
        None,
        None,
        None,
        now(),
    )
    .await
    .expect("a legal transition");
    transaction.commit().await.expect("commit");
}

fn cancel(credential: Option<&str>, operation_id: &str) -> Request<Body> {
    let mut builder = Request::builder()
        .method("POST")
        .uri(format!("/v1/operations/{operation_id}/cancel"));
    if let Some(credential) = credential {
        builder = builder.header("authorization", format!("Bearer {credential}"));
    }
    builder.body(Body::empty()).expect("a request")
}

fn list(credential: Option<&str>, query: &str) -> Request<Body> {
    let mut builder = Request::builder().uri(format!("/v1/operations{query}"));
    if let Some(credential) = credential {
        builder = builder.header("authorization", format!("Bearer {credential}"));
    }
    builder.body(Body::empty()).expect("a request")
}

fn read_one(credential: Option<&str>, operation_id: &str) -> Request<Body> {
    let mut builder = Request::builder().uri(format!("/v1/operations/{operation_id}"));
    if let Some(credential) = credential {
        builder = builder.header("authorization", format!("Bearer {credential}"));
    }
    builder.body(Body::empty()).expect("a request")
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

/// How many commands of each subject the outbox holds for one operation.
async fn outbox_subjects(pool: &sqlx::PgPool, operation_id: Uuid) -> Vec<(String, i64)> {
    sqlx::query_as(
        "select subject, count(*) from operations.outbox
          where operation_id = $1 group by subject order by subject",
    )
    .bind(operation_id)
    .fetch_all(pool)
    .await
    .expect("reading the outbox")
}

/// R-1. Cancelling a pending operation accepts the request, leaves the status truthful, and
/// enqueues exactly one cancellation command — a replay adds none.
#[tokio::test]
async fn a_session_cancels_its_own_pending_operation_once() {
    let harness = TestDatabase::create().await.expect("a test database");
    let pool = harness.pool();
    let user = seed(pool, CREDENTIAL, AUDIENCE).await;
    let app = app(state(&harness));
    let operation_id = seed_operation(pool, user, KIND, 5).await;
    let id = operation_id.to_string();

    let (status, body) = send(&app, cancel(Some(CREDENTIAL), &id)).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert_eq!(body["operation_id"], body["operation_id"]);
    assert_eq!(
        body["status"], "accepted",
        "the acceptance carries current truth, not the requested outcome"
    );
    assert_eq!(body["kind"], KIND);

    let subjects = outbox_subjects(pool, operation_id).await;
    assert_eq!(
        subjects,
        vec![(CANCEL_SUBJECT.to_owned(), 1)],
        "exactly one cancellation command"
    );

    // The command names its target and tenant.
    let (message_id, payload): (Uuid, serde_json::Value) = sqlx::query_as(
        "select message_id, payload from operations.outbox where operation_id = $1 and subject = $2",
    )
    .bind(operation_id)
    .bind(CANCEL_SUBJECT)
    .fetch_one(pool)
    .await
    .expect("the command payload");
    let envelope = CommandEnvelope::from_json(payload.to_string().as_bytes())
        .expect("the stored row is a contract CommandEnvelope");
    assert_eq!(
        envelope.command_id.0, message_id,
        "one command has one identifier, in the outbox and in the envelope"
    );
    assert_eq!(
        envelope.tenant_id.as_ref().map(ToString::to_string),
        Some(format!("user:{user}")),
        "the owner rides as tenant context"
    );
    let operation = format!("operation:{operation_id}");
    assert_eq!(envelope.aggregate_id.to_string(), operation);
    assert_eq!(envelope.correlation_id.to_string(), operation);
    let request: PlatformOperationCancelRequested =
        envelope.payload_as().expect("the typed payload");
    assert_eq!(request.operation_id.0, operation_id);

    // A replay is acceptance again, and queues nothing further.
    let (replay_status, replay_body) = send(&app, cancel(Some(CREDENTIAL), &id)).await;
    assert_eq!(replay_status, StatusCode::ACCEPTED);
    assert_eq!(replay_body["status"], "accepted");
    assert_eq!(
        outbox_subjects(pool, operation_id).await,
        vec![(CANCEL_SUBJECT.to_owned(), 1)],
        "the repeat must not enqueue a second command"
    );

    harness.cleanup().await.expect("cleanup");
}

/// R-2. A finished operation answers with what already happened; nothing is written.
#[tokio::test]
async fn terminal_operations_answer_with_current_truth() {
    let harness = TestDatabase::create().await.expect("a test database");
    let pool = harness.pool();
    let user = seed(pool, CREDENTIAL, AUDIENCE).await;
    let app = app(state(&harness));

    let succeeded = seed_operation(pool, user, KIND, 5).await;
    advance(
        pool,
        succeeded,
        ratatoskr_operation_contracts::OperationStatus::Succeeded,
    )
    .await;

    let cancelled = seed_operation(pool, user, KIND, 4).await;
    advance(
        pool,
        cancelled,
        ratatoskr_operation_contracts::OperationStatus::Cancelled,
    )
    .await;

    let (status, body) = send(&app, cancel(Some(CREDENTIAL), &succeeded.to_string())).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "succeeded");
    assert_eq!(
        outbox_subjects(pool, succeeded).await,
        vec![],
        "truth needs no command"
    );

    let (status, body) = send(&app, cancel(Some(CREDENTIAL), &cancelled.to_string())).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["status"], "cancelled",
        "cancelling an already-cancelled operation is plain truth, not a conflict"
    );
    assert_eq!(outbox_subjects(pool, cancelled).await, vec![]);

    harness.cleanup().await.expect("cleanup");
}

/// Both archive importers obey a cancel, so a request to stop a running import reaches them.
#[tokio::test]
async fn a_cancel_of_an_archive_import_publishes_the_command() {
    let harness = TestDatabase::create().await.expect("a test database");
    let pool = harness.pool();
    let user = seed(pool, CREDENTIAL, AUDIENCE).await;
    let app = app(state(&harness));

    for importer in ["ratatoskr-claude", "ratatoskr-chatgpt"] {
        let import = seed_reported_by(pool, user, "ai_archive.import", Some(importer), 1).await;
        let id = import.to_string();
        let (_, body) = send(&app, read_one(Some(CREDENTIAL), &id)).await;
        assert_eq!(body["cancellable"], true, "{importer}: {body}");

        let (status, body) = send(&app, cancel(Some(CREDENTIAL), &id)).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{importer}: {body}");
        assert_eq!(body["cancellable"], true, "{importer}: {body}");
        let requested: bool = sqlx::query_scalar(
            "select cancellation_requested_at is not null
               from operations.operations where operation_id = $1",
        )
        .bind(import)
        .fetch_one(pool)
        .await
        .expect("the operation");
        assert!(requested, "{importer}");
        assert_eq!(
            outbox_subjects(pool, import).await,
            vec![(CANCEL_SUBJECT.to_owned(), 1)],
            "{importer}"
        );
    }

    harness.cleanup().await.expect("cleanup");
}

/// An operation whose service does not obey a cancel says so in every read, and a request to stop it
/// is refused instead of recorded: nobody would ever answer it.
#[tokio::test]
async fn an_operation_that_nothing_can_stop_refuses_the_request() {
    let harness = TestDatabase::create().await.expect("a test database");
    let pool = harness.pool();
    let user = seed(pool, CREDENTIAL, AUDIENCE).await;
    let app = app(state(&harness));
    let capture = seed_operation(pool, user, KIND, 5).await;
    let social = seed_reported_by(pool, user, KIND, Some("ratatoskr-x"), 4).await;
    let write = seed_reported_by(pool, user, "notes.file.write", Some("ratatoskr-notes"), 3).await;
    let import = seed_reported_by(
        pool,
        user,
        "social_export.import",
        Some("ratatoskr-threads"),
        2,
    )
    .await;

    for (operation_id, cancellable) in [
        (capture, true),
        (social, false),
        (write, false),
        (import, false),
    ] {
        let id = operation_id.to_string();
        let (_, body) = send(&app, read_one(Some(CREDENTIAL), &id)).await;
        assert_eq!(body["cancellable"], cancellable, "{body}");
        let (status, body) = send(&app, cancel(Some(CREDENTIAL), &id)).await;
        if cancellable {
            assert_eq!(status, StatusCode::ACCEPTED, "{body}");
            assert_eq!(body["cancellable"], true, "{body}");
        } else {
            assert_eq!(status, StatusCode::CONFLICT, "{body}");
            assert_eq!(body["code"], "platform.operation.not_cancellable");
            assert_eq!(body["retryable"], false);
            assert_eq!(outbox_subjects(pool, operation_id).await, vec![]);
        }
    }
    let marked: Vec<Uuid> = sqlx::query_scalar(
        "select operation_id from operations.operations
          where cancellation_requested_at is not null",
    )
    .fetch_all(pool)
    .await
    .expect("the markers");
    assert_eq!(marked, [capture]);

    let (_, page) = send(&app, list(Some(CREDENTIAL), "")).await;
    let flags: Vec<bool> = page["operations"]
        .as_array()
        .expect("a page")
        .iter()
        .map(|row| row["cancellable"].as_bool().expect("a flag"))
        .collect();
    assert_eq!(flags, [false, false, false, true], "newest first: {page}");

    // A finished operation has nothing to stop, and a request for it keeps its plain answer.
    for operation_id in [capture, write] {
        advance(
            pool,
            operation_id,
            ratatoskr_operation_contracts::OperationStatus::Succeeded,
        )
        .await;
        let id = operation_id.to_string();
        let (status, body) = send(&app, cancel(Some(CREDENTIAL), &id)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["cancellable"], false, "{body}");
    }

    harness.cleanup().await.expect("cleanup");
}

/// R-3. Another user's operation is indistinguishable from a missing one.
#[tokio::test]
async fn another_users_operation_is_not_found() {
    let harness = TestDatabase::create().await.expect("a test database");
    let pool = harness.pool();
    let owner = seed(pool, CREDENTIAL, AUDIENCE).await;
    seed(pool, SECOND_CREDENTIAL, AUDIENCE).await;
    let app = app(state(&harness));
    let foreign = seed_operation(pool, owner, KIND, 5).await;

    let (status, body) = send(&app, cancel(Some(SECOND_CREDENTIAL), &foreign.to_string())).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["code"], "platform.resource.not_found");

    let (missing, missing_body) = send(
        &app,
        cancel(Some(SECOND_CREDENTIAL), &Uuid::now_v7().to_string()),
    )
    .await;
    assert_eq!(missing, StatusCode::NOT_FOUND);
    assert_eq!(
        missing_body["code"], "platform.resource.not_found",
        "a nonexistent identifier must look exactly like somebody else's"
    );

    let marked: i64 = sqlx::query_scalar(
        "select count(*) from operations.operations where cancellation_requested_at is not null",
    )
    .fetch_one(pool)
    .await
    .expect("counting markers");
    assert_eq!(marked, 0, "a refused caller records nothing");

    harness.cleanup().await.expect("cleanup");
}

/// R-4. No credential, no cancellation.
#[tokio::test]
async fn unauthenticated_cancellation_is_refused() {
    let harness = TestDatabase::create().await.expect("a test database");
    let pool = harness.pool();
    seed(pool, CREDENTIAL, AUDIENCE).await;
    let app = app(state(&harness));
    let operation_id = seed_operation(pool, Uuid::now_v7(), KIND, 5).await;

    let (status, body) = send(&app, cancel(None, &operation_id.to_string())).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["code"], "platform.auth.unauthenticated");

    harness.cleanup().await.expect("cleanup");
}

/// R-5. A path segment that is not a UUID stays a client error with an envelope.
#[tokio::test]
async fn a_malformed_operation_identifier_is_a_client_error() {
    let harness = TestDatabase::create().await.expect("a test database");
    seed(harness.pool(), CREDENTIAL, AUDIENCE).await;
    let app = app(state(&harness));

    let (status, body) = send(&app, cancel(Some(CREDENTIAL), "not-a-uuid")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["code"], "platform.request.invalid");

    harness.cleanup().await.expect("cleanup");
}

/// A result reference recorded against a fixture operation, so the singular endpoint has a heavy
/// payload to carry and the listing must not.
async fn attach_result(pool: &sqlx::PgPool, operation_id: Uuid) {
    use ratatoskr_identifiers::{EntityRef, Extensions};
    use ratatoskr_operation_contracts::{OperationResultKind, OperationResultRef};

    platform_operations::record_result(
        pool,
        operation_id,
        &OperationResultRef {
            result_kind: OperationResultKind::parse("content.document").expect("a result kind"),
            target: EntityRef::parse("document:01a0153f-63e5-7010-a4c9-1fe6c43bcc40")
                .expect("a target"),
            blob: None,
            ai_archive_import_summary: None,
            extensions: Extensions::default(),
        },
        now(),
    )
    .await
    .expect("recording a result");
}

/// R-6. The listing is scoped to the caller, filtered explicitly, paginated over a stable cursor,
/// and carries summaries without heavy payloads.
#[tokio::test]
async fn listing_is_scoped_filtered_and_paginated() {
    let harness = TestDatabase::create().await.expect("a test database");
    let pool = harness.pool();
    let owner = seed(pool, CREDENTIAL, AUDIENCE).await;
    let stranger = seed(pool, SECOND_CREDENTIAL, AUDIENCE).await;
    let app = app(state(&harness));

    // Owner's fixture, oldest first; l2 runs, l3 succeeds in another kind and carries a result.
    let l1 = seed_operation(pool, owner, KIND, 30).await;
    let l2 = seed_operation(pool, owner, KIND, 20).await;
    advance(
        pool,
        l2,
        ratatoskr_operation_contracts::OperationStatus::Running,
    )
    .await;
    let l3 = seed_operation(pool, owner, OTHER_KIND, 10).await;
    advance(
        pool,
        l3,
        ratatoskr_operation_contracts::OperationStatus::Succeeded,
    )
    .await;
    attach_result(pool, l3).await;

    // The stranger's row must never appear in the owner's pages.
    let strangers = seed_operation(pool, stranger, KIND, 25).await;

    // Unfiltered: newest first, tenant-scoped.
    let (status, body) = send(&app, list(Some(CREDENTIAL), "")).await;
    assert_eq!(status, StatusCode::OK);
    let ids: Vec<&str> = body["operations"]
        .as_array()
        .expect("an operations array")
        .iter()
        .map(|row| row["operation_id"].as_str().expect("an id"))
        .collect();
    assert_eq!(ids.len(), 3, "{body}");
    assert!(!ids.contains(&strangers.to_string().as_str()));
    assert_eq!(ids[0], l3.to_string(), "newest accepted first");
    assert_eq!(body["next_cursor"], serde_json::Value::Null);

    // Single filters and their conjunction.
    let (_, body) = send(&app, list(Some(CREDENTIAL), "?state=running")).await;
    assert_eq!(body["operations"].as_array().expect("rows").len(), 1);
    assert_eq!(body["operations"][0]["operation_id"], l2.to_string());
    assert_eq!(body["operations"][0]["status"], "running");

    let (_, body) = send(&app, list(Some(CREDENTIAL), &format!("?kind={OTHER_KIND}"))).await;
    assert_eq!(body["operations"][0]["operation_id"], l3.to_string());

    let (_, body) = send(
        &app,
        list(
            Some(CREDENTIAL),
            &format!("?state=running&kind={OTHER_KIND}"),
        ),
    )
    .await;
    assert_eq!(
        body["operations"].as_array().expect("rows").len(),
        0,
        "conjunction filters"
    );

    // Invalid filter values are client errors, never silent empty pages.
    for bad in [
        "?state=bogus",
        "?kind=BROKEN",
        "?limit=0",
        "?limit=101",
        "?cursor=garbage",
    ] {
        let (status, body) = send(&app, list(Some(CREDENTIAL), bad)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}: {body}");
        assert_eq!(body["code"], "platform.request.invalid", "{bad}");
    }

    // Pagination: two per page, then the remainder; no next page after the last row.
    let (_, first) = send(&app, list(Some(CREDENTIAL), "?limit=2")).await;
    let rows = first["operations"].as_array().expect("rows");
    assert_eq!(rows.len(), 2);
    let cursor = first["next_cursor"]
        .as_str()
        .expect("a continuation cursor");
    assert_ne!(cursor, "");

    let (_, second) = send(&app, list(Some(CREDENTIAL), &format!("?cursor={cursor}"))).await;
    let rest = second["operations"].as_array().expect("rows");
    assert_eq!(rest.len(), 1);
    assert_eq!(rest[0]["operation_id"], l1.to_string());
    assert_eq!(second["next_cursor"], serde_json::Value::Null);

    // Summaries carry lifecycle fields but not payloads; the singular endpoint still does.
    for row in first["operations"].as_array().expect("rows") {
        assert!(row.get("results").is_none(), "{}", row);
        assert!(row.get("errors").is_none(), "{}", row);
        assert!(row.get("warnings").is_none(), "{}", row);
        assert!(row["operation_id"].is_string());
        assert!(row["status"].is_string());
        assert!(row["kind"].is_string());
        assert!(row["accepted_at"].is_string());
        assert!(row["correlation_id"].is_string());
    }
    let (_, snapshot) = send(&app, read_one(Some(CREDENTIAL), &l3.to_string())).await;
    assert!(
        snapshot["results"].as_array().is_some_and(|r| r.len() == 1),
        "the singular endpoint keeps its payload: {snapshot}"
    );

    harness.cleanup().await.expect("cleanup");
}

/// R-7. No credential, no listing.
#[tokio::test]
async fn unauthenticated_listing_is_refused() {
    let harness = TestDatabase::create().await.expect("a test database");
    seed(harness.pool(), CREDENTIAL, AUDIENCE).await;
    let app = app(state(&harness));

    let (status, body) = send(&app, list(None, "")).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["code"], "platform.auth.unauthenticated");

    harness.cleanup().await.expect("cleanup");
}

/// Contracts fixtures `platform.operation.reported.v1/valid/social-capture-{queued,deleted,
/// preserved}.json` at the pinned revision, with the fixture operation id replaced by the one
/// Platform minted. The three are what X, Instagram and Threads report for an explicit capture.
fn social_report(operation_id: Uuid, name: &str) -> serde_json::Value {
    let mut report = match name {
        "queued" => serde_json::json!({
            "status": "queued",
            "stage": "capture_queued"
        }),
        "deleted" => serde_json::json!({
            "status": "failed",
            "stage": "capture_unavailable",
            "error": {
                "code": "social.source.deleted",
                "message": "The post was deleted by the provider.",
                "retryable": false
            }
        }),
        "preserved" => serde_json::json!({
            "status": "succeeded",
            "stage": "capture_preserved",
            "results": [{
                "result_kind": "social.post",
                "target": "social_source:018f0000-0000-7000-8000-000000000a31"
            }]
        }),
        other => panic!("no social report fixture named {other}"),
    };
    report
        .as_object_mut()
        .expect("a report object")
        .insert("operation_id".to_owned(), serde_json::json!(operation_id));
    report
}

async fn deliver_social_report(pool: &sqlx::PgPool, owner: Uuid, operation_id: Uuid, name: &str) {
    use platform_eventing::consumer::test_support::deliver;
    use platform_eventing::{Incoming, MessageClass, Subject};
    let message = Incoming {
        message_id: Uuid::now_v7(),
        subject: Subject::new(MessageClass::Event, "platform.operation.reported.v1")
            .expect("a subject"),
        producer: "ratatoskr-x".to_owned(),
        payload: serde_json::json!({
            "event_id": Uuid::now_v7(),
            "producer": "ratatoskr-x",
            "tenant_id": format!("user:{owner}"),
            "payload": social_report(operation_id, name),
        }),
    };
    deliver(
        pool,
        &platform_operations::ProgressProjection,
        &message,
        now(),
    )
    .await
    .expect("the report is delivered");
}

/// The extension reads `errors[0].code` and `results[0]` to tell the user what happened to a
/// capture. This pins that the projection and the serializer keep those members for the reports the
/// social services send: a deleted post is `failed` with the stable code and `retryable: false`, a
/// preserved post is `succeeded` with a `social.post` result naming its source.
#[tokio::test]
async fn social_capture_reports_are_visible_with_the_codes_the_extension_reads() {
    let harness = TestDatabase::create().await.expect("a test database");
    let pool = harness.pool();
    let owner = seed(pool, CREDENTIAL, AUDIENCE).await;
    let app = app(state(&harness));
    let deleted = seed_reported_by(pool, owner, KIND, Some("ratatoskr-x"), 1).await;
    let preserved = seed_reported_by(pool, owner, KIND, Some("ratatoskr-x"), 1).await;

    deliver_social_report(pool, owner, deleted, "queued").await;
    let (status, queued) = send(&app, read_one(Some(CREDENTIAL), &deleted.to_string())).await;
    assert_eq!(status, StatusCode::OK, "{queued}");
    assert_eq!(queued["status"], "queued");
    assert_eq!(queued["stage"], "capture_queued");

    deliver_social_report(pool, owner, deleted, "deleted").await;
    let (status, failed) = send(&app, read_one(Some(CREDENTIAL), &deleted.to_string())).await;
    assert_eq!(status, StatusCode::OK, "{failed}");
    assert_eq!(failed["status"], "failed");
    assert_eq!(failed["errors"][0]["code"], "social.source.deleted");
    assert_eq!(failed["errors"][0]["retryable"], false);

    deliver_social_report(pool, owner, preserved, "queued").await;
    deliver_social_report(pool, owner, preserved, "preserved").await;
    let (status, succeeded) = send(&app, read_one(Some(CREDENTIAL), &preserved.to_string())).await;
    assert_eq!(status, StatusCode::OK, "{succeeded}");
    assert_eq!(succeeded["status"], "succeeded");
    assert_eq!(succeeded["results"][0]["result_kind"], "social.post");
    assert_eq!(
        succeeded["results"][0]["target"],
        "social_source:018f0000-0000-7000-8000-000000000a31"
    );
    harness.cleanup().await.expect("cleanup");
}
