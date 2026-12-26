//! The feed subscriptions of a user (`docs/specs/feeds.md`) through the public routes.

#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::unwrap_used,
    clippy::indexing_slicing,
    reason = "assertions in a test binary"
)]

use axum::Router;
use axum::body::Body;
use http::{Request, StatusCode};
use platform_identity::SessionKind;
use platform_persistence::test_support::TestDatabase;
use serde_json::{Value, json};
use uuid::Uuid;

mod common_session;

use common_session::{AUDIENCE, CREDENTIAL, app, seed_session, send, state};

const OTHER_CREDENTIAL: &str = "another-test-session-credential";
const FEED: &str = "https://example.test/feed.xml";

async fn call(
    app: &Router,
    credential: &str,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let request = Request::builder()
        .method(method)
        .uri(uri)
        .header("authorization", format!("Bearer {credential}"))
        .header("content-type", "application/json")
        .body(body.map_or_else(Body::empty, |body| Body::from(body.to_string())))
        .expect("a request");
    send(app, request).await
}

/// An Edge that reads feeds, and its user.
async fn edge(harness: &TestDatabase) -> (Router, Uuid) {
    let user = seed_session(harness.pool(), CREDENTIAL, AUDIENCE, SessionKind::Browser).await;
    let mut state = state(harness);
    // Only the loop of Edge asks it.
    state.feed_reader = Some(std::sync::Arc::new(
        platform_public_api::feed_reader::FeedReaderClient::new(
            platform_public_api::gateway::Gateway::disabled(),
            "127.0.0.1:8102".parse().expect("a listener"),
            "unused".into(),
        ),
    ));
    (app(state), user)
}

async fn add(app: &Router, address: &str) -> Uuid {
    let (status, body) = call(
        app,
        CREDENTIAL,
        "POST",
        "/v1/feeds",
        Some(json!({"address": address})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    uuid_of(&body["feed_id"])
}

fn uuid_of(value: &Value) -> Uuid {
    value
        .as_str()
        .and_then(|raw| raw.parse().ok())
        .expect("a uuid")
}

/// An entry as a read of the feed stores it.
async fn seed_entry(pool: &sqlx::PgPool, feed: Uuid, url: &str, state: &str) -> Uuid {
    let entry = Uuid::now_v7();
    sqlx::query(
        "insert into platform_ingest.feed_entries
             (entry_id, feed_id, entry_key, url, title, state, first_seen_at, last_seen_at)
         values ($1, $2, sha256($3::bytea), $4, 'An entry', $5, now(), now())",
    )
    .bind(entry)
    .bind(feed)
    .bind(entry.as_bytes().as_slice())
    .bind(url)
    .bind(state)
    .execute(pool)
    .await
    .expect("an entry");
    entry
}

async fn end(pool: &sqlx::PgPool, operation: Uuid, status: &str) {
    sqlx::query(
        "update operations.operations
            set status = $2, terminated_at = now(), status_changed_at = now()
          where operation_id = $1",
    )
    .bind(operation)
    .bind(status)
    .execute(pool)
    .await
    .expect("the end of an operation");
}

#[tokio::test]
async fn a_new_feed_waits_for_its_first_read() {
    let harness = TestDatabase::create().await.expect("a test database");
    let (app, _) = edge(&harness).await;

    let (status, body) = call(
        &app,
        CREDENTIAL,
        "POST",
        "/v1/feeds",
        Some(json!({"address": " example.test/blog#top "})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(body["address"], "https://example.test/blog");
    assert_eq!(body["state"], "pending");
    assert_eq!(body["candidates"], json!([]));
    assert_eq!(body["daily_captures"], 10);
    assert_eq!(body["waiting_entries"], 0);
    assert!(body["next_read_at"].is_string());
    assert!(body["last_read_at"].is_null());

    let (status, page) = call(&app, CREDENTIAL, "GET", "/v1/feeds", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(page["items"], json!([body]));
    assert_eq!(page["has_more"], false);
    assert_eq!(page["captures_today"], 0);
    assert_eq!(page["daily_captures"], 20);

    harness.cleanup().await.expect("cleanup");
}

#[tokio::test]
async fn the_same_address_is_one_subscription() {
    let harness = TestDatabase::create().await.expect("a test database");
    let (app, _) = edge(&harness).await;
    let feed = add(&app, FEED).await;

    // The repeat changes nothing, also when it asks for something else.
    let again = json!({"address": FEED, "capture_newest": 5});
    let (status, body) = call(&app, CREDENTIAL, "POST", "/v1/feeds", Some(again)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(uuid_of(&body["feed_id"]), feed);
    let newest: i16 = sqlx::query_scalar("select capture_newest from platform_ingest.feeds")
        .fetch_one(harness.pool())
        .await
        .expect("the feed");
    assert_eq!(newest, 0);

    // The feed of a site is the same subscription as the site.
    sqlx::query("update platform_ingest.feeds set feed_url = 'https://example.test/atom'")
        .execute(harness.pool())
        .await
        .expect("a discovered feed");
    let found = json!({"address": "https://example.test/atom"});
    let (status, body) = call(&app, CREDENTIAL, "POST", "/v1/feeds", Some(found)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(uuid_of(&body["feed_id"]), feed);

    harness.cleanup().await.expect("cleanup");
}

#[tokio::test]
async fn an_address_that_is_no_web_address_is_refused() {
    let harness = TestDatabase::create().await.expect("a test database");
    let (app, _) = edge(&harness).await;
    for body in [
        json!({"address": ""}),
        json!({"address": "ftp://example.test/feed"}),
        json!({"address": "javascript:alert(1)"}),
        json!({"address": "https://user:secret@example.test/feed"}),
        json!({"address": format!("https://example.test/{}", "a".repeat(2048))}),
        // The reader opens no other port.
        json!({"address": "https://example.test:8080/feed"}),
        json!({"address": FEED, "capture_newest": 6}),
        json!({"address": FEED, "unknown": 1}),
    ] {
        let (status, _) = call(&app, CREDENTIAL, "POST", "/v1/feeds", Some(body.clone())).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    }
    harness.cleanup().await.expect("cleanup");
}

#[tokio::test]
async fn a_deployment_that_reads_no_feeds_takes_none() {
    let harness = TestDatabase::create().await.expect("a test database");
    seed_session(harness.pool(), CREDENTIAL, AUDIENCE, SessionKind::Browser).await;
    let app = app(state(&harness));
    let body = json!({"address": FEED});
    let (status, body) = call(&app, CREDENTIAL, "POST", "/v1/feeds", Some(body)).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["code"], "edge.upstream_unavailable");
    harness.cleanup().await.expect("cleanup");
}

#[tokio::test]
async fn a_user_has_at_most_200_feeds() {
    let harness = TestDatabase::create().await.expect("a test database");
    let (app, user) = edge(&harness).await;
    sqlx::query(
        "insert into platform_ingest.feeds (feed_id, owner_user_id, address,
             daily_captures, capture_newest, next_read_at, created_at)
         select gen_random_uuid(), $1, 'https://example.test/' || n, 10, 0, now(), now()
           from generate_series(1, 200) n",
    )
    .bind(user)
    .execute(harness.pool())
    .await
    .expect("200 feeds");

    let body = json!({"address": FEED});
    let (status, body) = call(&app, CREDENTIAL, "POST", "/v1/feeds", Some(body)).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["code"], "platform.feed.limit_reached");
    // One that is there already is still found.
    let known = json!({"address": "https://example.test/7"});
    let (status, _) = call(&app, CREDENTIAL, "POST", "/v1/feeds", Some(known)).await;
    assert_eq!(status, StatusCode::OK);

    let (_, page) = call(
        &app,
        CREDENTIAL,
        "GET",
        "/v1/feeds?limit=100&offset=100",
        None,
    )
    .await;
    assert_eq!(page["items"].as_array().map(Vec::len), Some(100));
    assert_eq!(page["has_more"], false);
    let (status, _) = call(&app, CREDENTIAL, "GET", "/v1/feeds?limit=101", None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    harness.cleanup().await.expect("cleanup");
}

#[tokio::test]
async fn a_feed_can_be_changed_paused_and_resumed() {
    let harness = TestDatabase::create().await.expect("a test database");
    let (app, _) = edge(&harness).await;
    let feed = add(&app, FEED).await;
    let uri = format!("/v1/feeds/{feed}");
    sqlx::query("update platform_ingest.feeds set title = 'From the feed'")
        .execute(harness.pool())
        .await
        .expect("a title");
    let entry = seed_entry(harness.pool(), feed, "https://example.test/1", "waiting").await;

    let change = json!({"title": " Mine ", "daily_captures": 3, "paused": true});
    let (status, body) = call(&app, CREDENTIAL, "PATCH", &uri, Some(change)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["title"], "Mine");
    assert_eq!(body["daily_captures"], 3);
    assert_eq!(body["state"], "paused");
    assert_eq!(body["paused_reason"], "user");
    assert!(body["next_read_at"].is_null());

    // The entry waits until the feed goes on.
    let (_, page) = call(&app, CREDENTIAL, "GET", &format!("{uri}/entries"), None).await;
    assert_eq!(uuid_of(&page["items"][0]["entry_id"]), entry);
    assert_eq!(page["items"][0]["state"], "waiting");

    let change = json!({"title": "", "paused": false});
    let (_, body) = call(&app, CREDENTIAL, "PATCH", &uri, Some(change)).await;
    assert_eq!(body["title"], "From the feed");
    assert_eq!(body["state"], "pending");

    // A feed that Platform paused starts again without its failures.
    sqlx::query(
        "update platform_ingest.feeds
            set paused_reason = 'failing', failure_count = 12, failing_since = now(),
                last_error = 'not_found', next_read_at = now() + interval '1 day'",
    )
    .execute(harness.pool())
    .await
    .expect("a failing feed");
    let (_, body) = call(&app, CREDENTIAL, "GET", &uri, None).await;
    assert_eq!(body["state"], "paused");
    assert_eq!(body["paused_reason"], "failing");
    assert_eq!(body["last_error"], "not_found");
    let (_, body) = call(
        &app,
        CREDENTIAL,
        "PATCH",
        &uri,
        Some(json!({"paused": false})),
    )
    .await;
    assert_eq!(body["state"], "pending");
    let due: bool = sqlx::query_scalar(
        "select next_read_at <= now() and failure_count = 0 from platform_ingest.feeds",
    )
    .fetch_one(harness.pool())
    .await
    .expect("the feed");
    assert!(due);

    for change in [
        json!({"title": "a\nb"}),
        json!({"title": "a".repeat(301)}),
        json!({"daily_captures": 0}),
        json!({"daily_captures": 51}),
        json!({"address": FEED}),
        // The feed has no candidates.
        json!({"feed_url": "https://example.test/atom"}),
    ] {
        let (status, _) = call(&app, CREDENTIAL, "PATCH", &uri, Some(change.clone())).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{change}");
    }
    harness.cleanup().await.expect("cleanup");
}

#[tokio::test]
async fn the_entries_are_listed_newest_first_in_pages() {
    let harness = TestDatabase::create().await.expect("a test database");
    let (app, _) = edge(&harness).await;
    let feed = add(&app, FEED).await;
    let mut entries = Vec::new();
    for (index, state) in ["known", "waiting", "skipped"].into_iter().enumerate() {
        let url = format!("https://example.test/{index}");
        entries.insert(0, seed_entry(harness.pool(), feed, &url, state).await);
    }
    let uri = format!("/v1/feeds/{feed}/entries");

    let (status, first) = call(&app, CREDENTIAL, "GET", &format!("{uri}?limit=2"), None).await;
    assert_eq!(status, StatusCode::OK);
    let cursor = first["next_cursor"].as_str().expect("a second page");
    let next = format!("{uri}?limit=2&cursor={cursor}");
    let (_, second) = call(&app, CREDENTIAL, "GET", &next, None).await;
    assert!(second["next_cursor"].is_null());
    let listed: Vec<Uuid> = [&first, &second]
        .iter()
        .flat_map(|page| page["items"].as_array().expect("items"))
        .map(|item| uuid_of(&item["entry_id"]))
        .collect();
    assert_eq!(listed, entries);

    let (_, waiting) = call(
        &app,
        CREDENTIAL,
        "GET",
        &format!("{uri}?state=waiting"),
        None,
    )
    .await;
    assert_eq!(waiting["items"].as_array().map(Vec::len), Some(1));
    let (_, body) = call(&app, CREDENTIAL, "GET", &format!("/v1/feeds/{feed}"), None).await;
    assert_eq!(body["waiting_entries"], 1);
    for query in ["state=new", "cursor=x", "limit=0"] {
        let (status, _) = call(&app, CREDENTIAL, "GET", &format!("{uri}?{query}"), None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{query}");
    }
    harness.cleanup().await.expect("cleanup");
}

#[tokio::test]
async fn an_entry_becomes_one_quiet_capture() {
    let harness = TestDatabase::create().await.expect("a test database");
    let pool = harness.pool();
    let (app, user) = edge(&harness).await;
    let feed = add(&app, FEED).await;
    // A link to a post goes to the extractor too, as with a webhook.
    let url = "https://x.com/ratatoskr/status/1234567890123456789";
    let entry = seed_entry(pool, feed, url, "known").await;
    let uri = format!("/v1/feeds/{feed}/entries/{entry}/capture");

    let (status, body) = call(&app, CREDENTIAL, "POST", &uri, None).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert_eq!(body["status"], "accepted");
    let operation = uuid_of(&body["operation_id"]);
    let stored = platform_operations::find(pool, operation)
        .await
        .expect("reading")
        .expect("the operation");
    assert_eq!(stored.owner_user_id, user);
    assert_eq!(stored.kind, "content.capture.submit");
    assert_eq!(stored.reporter.as_deref(), Some("ratatoskr-extractor"));

    // A client sees where the operation came from.
    let (_, view) = call(
        &app,
        CREDENTIAL,
        "GET",
        &format!("/v1/operations/{operation}"),
        None,
    )
    .await;
    assert_eq!(view["origin"], "feed");
    let (_, page) = call(&app, CREDENTIAL, "GET", "/v1/operations", None).await;
    assert_eq!(page["operations"][0]["origin"], "feed");

    let (_, body) = call(&app, CREDENTIAL, "POST", &uri, None).await;
    assert_eq!(uuid_of(&body["operation_id"]), operation);
    let commands: Vec<(String, Value)> =
        sqlx::query_as("select subject, payload from operations.outbox")
            .fetch_all(pool)
            .await
            .expect("the commands");
    assert_eq!(commands.len(), 1);
    assert_eq!(commands[0].0, "cmd.content.capture.requested.v1");
    assert_eq!(commands[0].1["payload"]["url"], url);
    assert_eq!(commands[0].1["tenant_id"], format!("user:{user}"));

    // A click is no automatic capture, so it uses nothing of the bounds.
    let (_, page) = call(&app, CREDENTIAL, "GET", "/v1/feeds", None).await;
    assert_eq!(page["captures_today"], 0);

    // The analysis leads to the item of the library.
    let analysis = Uuid::now_v7();
    sqlx::query(
        "insert into operations.operation_results
             (result_id, operation_id, result_kind, target, payload, recorded_at)
         values ($1, $2, 'knowledge.analysis', 'analysis:' || $3, '{}', now())",
    )
    .bind(Uuid::now_v7())
    .bind(operation)
    .bind(analysis.to_string())
    .execute(pool)
    .await
    .expect("a result");
    end(pool, operation, "succeeded").await;
    let (_, page) = call(
        &app,
        CREDENTIAL,
        "GET",
        &format!("/v1/feeds/{feed}/entries"),
        None,
    )
    .await;
    let item = &page["items"][0];
    assert_eq!(item["state"], "captured");
    assert_eq!(item["operation_status"], "succeeded");
    assert_eq!(uuid_of(&item["analysis_id"]), analysis);

    harness.cleanup().await.expect("cleanup");
}

#[tokio::test]
async fn a_failed_capture_can_be_repeated_and_the_same_page_is_captured_once() {
    let harness = TestDatabase::create().await.expect("a test database");
    let pool = harness.pool();
    let (app, _) = edge(&harness).await;
    let feed = add(&app, FEED).await;
    let other = add(&app, "https://other.test/feed").await;
    let page = "https://example.test/article";
    let first = seed_entry(pool, feed, page, "waiting").await;
    let second = seed_entry(pool, other, page, "waiting").await;
    let first_uri = format!("/v1/feeds/{feed}/entries/{first}/capture");
    let second_uri = format!("/v1/feeds/{other}/entries/{second}/capture");

    let (_, body) = call(&app, CREDENTIAL, "POST", &first_uri, None).await;
    let failed = uuid_of(&body["operation_id"]);
    end(pool, failed, "failed").await;

    let (status, body) = call(&app, CREDENTIAL, "POST", &first_uri, None).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let repeated = uuid_of(&body["operation_id"]);
    assert_ne!(repeated, failed);

    let (_, body) = call(&app, CREDENTIAL, "POST", &second_uri, None).await;
    assert_eq!(uuid_of(&body["operation_id"]), repeated);
    let commands: i64 = sqlx::query_scalar("select count(*) from operations.outbox")
        .fetch_one(pool)
        .await
        .expect("a count");
    assert_eq!(commands, 2);

    harness.cleanup().await.expect("cleanup");
}

#[tokio::test]
async fn the_end_of_a_subscription_keeps_what_was_captured() {
    let harness = TestDatabase::create().await.expect("a test database");
    let pool = harness.pool();
    let (app, _) = edge(&harness).await;
    let feed = add(&app, FEED).await;
    let entry = seed_entry(pool, feed, "https://example.test/1", "waiting").await;
    let uri = format!("/v1/feeds/{feed}/entries/{entry}/capture");
    let (_, body) = call(&app, CREDENTIAL, "POST", &uri, None).await;
    let operation = uuid_of(&body["operation_id"]);

    let feed_uri = format!("/v1/feeds/{feed}");
    let (status, _) = call(&app, CREDENTIAL, "DELETE", &feed_uri, None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = call(&app, CREDENTIAL, "DELETE", &feed_uri, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let left: i64 = sqlx::query_scalar("select count(*) from platform_ingest.feed_entries")
        .fetch_one(pool)
        .await
        .expect("a count");
    assert_eq!(left, 0);
    let kept = platform_operations::find(pool, operation)
        .await
        .expect("reading");
    assert!(kept.is_some());

    harness.cleanup().await.expect("cleanup");
}

#[tokio::test]
async fn the_feed_of_another_user_does_not_exist() {
    let harness = TestDatabase::create().await.expect("a test database");
    let pool = harness.pool();
    let (app, _) = edge(&harness).await;
    seed_session(pool, OTHER_CREDENTIAL, AUDIENCE, SessionKind::Browser).await;
    let feed = add(&app, FEED).await;
    let entry = seed_entry(pool, feed, "https://example.test/1", "waiting").await;
    let uri = format!("/v1/feeds/{feed}");

    for (method, uri, body) in [
        ("GET", uri.clone(), None),
        ("PATCH", uri.clone(), Some(json!({"paused": true}))),
        ("DELETE", uri.clone(), None),
        ("GET", format!("{uri}/entries"), None),
        ("POST", format!("{uri}/entries/{entry}/capture"), None),
    ] {
        let (status, body) = call(&app, OTHER_CREDENTIAL, method, &uri, body).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{method} {uri}");
        assert_eq!(body["code"], "platform.resource.not_found");
    }
    let (_, page) = call(&app, OTHER_CREDENTIAL, "GET", "/v1/feeds", None).await;
    assert_eq!(page["items"], json!([]));
    // An entry of another feed is absent too.
    let other = add(&app, "https://other.test/feed").await;
    let wrong = format!("/v1/feeds/{other}/entries/{entry}/capture");
    let (status, _) = call(&app, CREDENTIAL, "POST", &wrong, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    harness.cleanup().await.expect("cleanup");
}

/// What a read of a site with several feeds stores.
async fn offer(pool: &sqlx::PgPool, feed: Uuid) {
    sqlx::query(
        "update platform_ingest.feeds
            set paused_reason = 'choosing',
                candidates = '[{\"url\": \"https://example.test/atom\", \"title\": \"Posts\", \"format\": \"atom\"},
                               {\"url\": \"https://example.test/comments\"}]'
          where feed_id = $1",
    )
    .bind(feed)
    .execute(pool)
    .await
    .expect("two candidates");
}

#[tokio::test]
async fn the_user_chooses_one_of_the_feeds_of_a_site() {
    let harness = TestDatabase::create().await.expect("a test database");
    let pool = harness.pool();
    let (app, _) = edge(&harness).await;
    let feed = add(&app, "https://example.test/").await;
    let uri = format!("/v1/feeds/{feed}");
    offer(pool, feed).await;

    let (_, body) = call(&app, CREDENTIAL, "GET", &uri, None).await;
    assert_eq!(body["state"], "choosing");
    assert!(body["paused_reason"].is_null());
    assert!(body["next_read_at"].is_null());
    assert_eq!(
        body["candidates"],
        json!([
            {"url": "https://example.test/atom", "title": "Posts", "format": "atom"},
            {"url": "https://example.test/comments", "title": null, "format": null},
        ])
    );

    let other = json!({"feed_url": "https://example.test/other"});
    let (status, _) = call(&app, CREDENTIAL, "PATCH", &uri, Some(other)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let choice = json!({"feed_url": "https://example.test/atom", "daily_captures": 4});
    let (status, body) = call(&app, CREDENTIAL, "PATCH", &uri, Some(choice.clone())).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["state"], "pending");
    assert_eq!(body["feed_url"], "https://example.test/atom");
    assert_eq!(body["candidates"], json!([]));
    assert_eq!(body["daily_captures"], 4);
    assert!(body["next_read_at"].is_string());
    // A repeat of the choice is no error.
    let (status, _) = call(&app, CREDENTIAL, "PATCH", &uri, Some(choice.clone())).await;
    assert_eq!(status, StatusCode::OK);

    // The same choice for another address of the site is the same feed.
    let second = add(&app, "https://example.test/about").await;
    offer(pool, second).await;
    let uri = format!("/v1/feeds/{second}");
    let (status, body) = call(&app, CREDENTIAL, "PATCH", &uri, Some(choice)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["state"], "paused");
    assert_eq!(body["paused_reason"], "duplicate");
    assert!(body["feed_url"].is_null());

    harness.cleanup().await.expect("cleanup");
}

#[tokio::test]
async fn an_address_without_a_feed_ends_in_a_state_of_its_own() {
    let harness = TestDatabase::create().await.expect("a test database");
    let (app, _) = edge(&harness).await;
    let feed = add(&app, "https://example.test/").await;
    sqlx::query(
        "update platform_ingest.feeds
            set paused_reason = 'no_feed', last_error = 'address_denied', failure_count = 1,
                failing_since = now()",
    )
    .execute(harness.pool())
    .await
    .expect("a read that found no feed");
    let (_, body) = call(&app, CREDENTIAL, "GET", &format!("/v1/feeds/{feed}"), None).await;
    assert_eq!(body["state"], "paused");
    assert_eq!(body["paused_reason"], "no_feed");
    assert_eq!(body["last_error"], "address_denied");
    harness.cleanup().await.expect("cleanup");
}

/// A client shows how much of the bound of one feed is used. The day is a day in UTC.
#[tokio::test]
async fn a_feed_shows_its_captures_of_today_and_not_of_yesterday() {
    let harness = TestDatabase::create().await.expect("a test database");
    let (app, _) = edge(&harness).await;
    let feed = add(&app, FEED).await;
    let uri = format!("/v1/feeds/{feed}");
    let now = jiff::Timestamp::now().as_second(); // wall-clock: the route under test reads the real day
    for (count, seconds_ago, shown) in [(0, 0, 0), (4, 0, 4), (4, 24 * 60 * 60, 0)] {
        sqlx::query(
            "update platform_ingest.feeds set captures_count = $1,
                    captures_day = (to_timestamp($2) at time zone 'UTC')::date",
        )
        .bind(count)
        .bind(f64::from(
            i32::try_from(now - seconds_ago).expect("a time before 2038"),
        ))
        .execute(harness.pool())
        .await
        .expect("the captures of a day");
        let (_, one) = call(&app, CREDENTIAL, "GET", &uri, None).await;
        assert_eq!(one["captures_today"], shown);
        let (_, page) = call(&app, CREDENTIAL, "GET", "/v1/feeds", None).await;
        assert_eq!(page["items"][0]["captures_today"], shown);
    }
    harness.cleanup().await.expect("cleanup");
}

/// The body is the document itself. `call` sends JSON, so this test writes its own request.
#[tokio::test]
async fn an_opml_document_is_imported() {
    let harness = TestDatabase::create().await.expect("a test database");
    let (app, _) = edge(&harness).await;
    let import = |document: &'static str| {
        let request = Request::builder()
            .method("POST")
            .uri("/v1/feeds/import")
            .header("authorization", format!("Bearer {CREDENTIAL}"))
            .header("content-type", "text/x-opml")
            .body(Body::from(document))
            .expect("a request");
        let app = app.clone();
        async move { send(&app, request).await }
    };
    let (status, body) = import(
        r#"<opml><body><outline xmlUrl="https://a.test/feed"/><outline xmlUrl="ftp://a.test/"/></body></opml>"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body,
        json!({"added": 1, "existing": 0, "refused": 1, "over_limit": 0})
    );
    let (_, page) = call(&app, CREDENTIAL, "GET", "/v1/feeds", None).await;
    assert_eq!(page["items"][0]["address"], "https://a.test/feed");
    let (status, body) = import(r#"<opml><outline xmlUrl="https://b.test/feed"/>"#).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["code"], "platform.request.invalid");
    let (_, page) = call(&app, CREDENTIAL, "GET", "/v1/feeds", None).await;
    assert_eq!(page["items"].as_array().map(Vec::len), Some(1));
    harness.cleanup().await.expect("cleanup");
}
