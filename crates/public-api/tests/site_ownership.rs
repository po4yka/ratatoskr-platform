//! A site belongs to one user, also when another user holds the owner grant. The sites service knows
//! the owner and judges every request that Edge forwards.

#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::unwrap_used,
    clippy::indexing_slicing,
    reason = "assertions in a test binary"
)]

use axum::Router;
use axum::body::Body;
use http::Request;
use platform_persistence::test_support::TestDatabase;
use serde_json::json;

mod site_owner_support;

use site_owner_support::{
    HOSTNAME, OWNER, SITE, Stub, VERIFIER, app, approval, primary, state, status_and_code,
};

const SECOND: &str = "site-ownership-tests-second-owner-credential";

/// `method` on `below` of [`SITE`] with the session `bearer`: the status and the error code.
async fn call(app: &Router, method: &str, below: &str, body: &str, bearer: &str) -> (u16, String) {
    let request = Request::builder()
        .method(method)
        .uri(format!("/v1/sites/{SITE}/{below}"))
        .header("authorization", format!("Bearer {bearer}"))
        .header("content-type", "application/json")
        .body(Body::from(body.to_owned()))
        .expect("a request");
    status_and_code(app, request).await
}

async fn stored(pool: &sqlx::PgPool) -> (uuid::Uuid, String) {
    sqlx::query_as("select changed_by, state from identity.site_approvals")
        .fetch_one(pool)
        .await
        .expect("the approval")
}

/// Edge answers these two routes from its own tables, so it checks the user of the approval itself.
#[tokio::test]
async fn another_holder_of_the_owner_grant_neither_withdraws_nor_signs_in() {
    let harness = TestDatabase::create().await.expect("a test database");
    let pool = harness.pool();
    let first = primary(pool, OWNER, true).await;
    primary(pool, SECOND, true).await;
    approval(pool, first, SITE, HOSTNAME, &["pages.read"], "approved").await;
    let sites = Stub::start().await;
    let app = app(state(&harness, sites.address, &[]));
    let sign_in = json!({
        "challenge": platform_identity::site_sign_in::challenge_of(VERIFIER),
        "return_path": "/",
    })
    .to_string();

    // The answers are those of a site that has no approval.
    let (status, code) = call(&app, "DELETE", "manifest/approval", "", SECOND).await;
    assert_eq!(
        (status, code.as_str()),
        (404, "platform.resource.not_found")
    );
    let (status, code) = call(&app, "POST", "sign-in-codes", &sign_in, SECOND).await;
    assert_eq!((status, code.as_str()), (404, "sites.site_not_found"));
    assert_eq!(stored(pool).await, (first, "approved".to_owned()));
    let codes: i64 = sqlx::query_scalar("select count(*) from identity.site_sign_in_codes")
        .fetch_one(pool)
        .await
        .expect("a count");
    assert_eq!(codes, 0);

    assert_eq!(
        call(&app, "POST", "sign-in-codes", &sign_in, OWNER).await.0,
        201
    );
    assert_eq!(
        call(&app, "DELETE", "manifest/approval", "", OWNER).await.0,
        200
    );
    assert_eq!(stored(pool).await, (first, "withdrawn".to_owned()));

    harness.cleanup().await.expect("cleanup");
}

/// The sites service decides who approves. A user that it accepts takes over a wrong row, so the
/// true owner is never locked out.
#[tokio::test]
async fn the_owner_that_the_sites_service_names_takes_over_the_approval() {
    let harness = TestDatabase::create().await.expect("a test database");
    let pool = harness.pool();
    let wrong = primary(pool, OWNER, true).await;
    let owner = primary(pool, SECOND, true).await;
    approval(pool, wrong, SITE, HOSTNAME, &["pages.read"], "withdrawn").await;
    let sites = Stub::start().await;
    sites.manifest(SITE, HOSTNAME, &["pages.read"]);
    sites.bind_repository(SITE);
    let app = app(state(&harness, sites.address, &[]));

    let approve = json!({"manifest_sha256": "a".repeat(64)}).to_string();
    let (status, code) = call(&app, "POST", "manifest/approval", &approve, SECOND).await;
    assert_eq!((status, code.as_str()), (200, ""));
    assert_eq!(stored(pool).await, (owner, "approved".to_owned()));
    assert_eq!(
        call(&app, "DELETE", "manifest/approval", "", SECOND)
            .await
            .0,
        200
    );

    harness.cleanup().await.expect("cleanup");
}
