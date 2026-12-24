//! What the tests of the browser sign-in need: Edge over a test database with an assertion key and
//! a web origin, a linked Telegram user, and the requests of a browser on that origin.

#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::unwrap_used,
    clippy::indexing_slicing,
    dead_code,
    reason = "assertions in a test binary; each test binary uses a part of this module"
)]

pub(crate) mod authenticator;

use std::sync::Arc;

use aws_lc_rs::signature::{Ed25519KeyPair, KeyPair as _};
use axum::Router;
use axum::body::Body;
use http::{HeaderMap, Request, StatusCode};
use http_body_util::BodyExt as _;
use platform_core::RuntimeRole;
use platform_core::config::PublicConfig;
use platform_http::{HttpState, RuntimeState};
use platform_identity::assertion::{self, AssertionClaims, TELEGRAM_ISSUER};
use platform_identity::{IdentityProvider, user};
use platform_persistence::test_support::TestDatabase;
use platform_public_api::ApiState;
use serde_json::{Value, json};
use tower::ServiceExt as _;
use uuid::Uuid;

pub(crate) const AUDIENCE: &str = "edge";
pub(crate) const ORIGIN: &str = "https://app.example.org";
pub(crate) const COOKIE: &str = "__Host-ratatoskr-session";
pub(crate) const MARK: &str = "x-ratatoskr-web-request";
pub(crate) const SUBJECT: &str = "100200300";

pub(crate) fn now() -> jiff::Timestamp {
    jiff::Timestamp::now() // wall-clock: the handlers under test read the clock themselves
}

/// Edge as one deployment runs it, with its issuer and one linked user.
pub(crate) struct Edge {
    pub(crate) harness: TestDatabase,
    pub(crate) app: Router,
    pub(crate) key: Ed25519KeyPair,
    pub(crate) user_id: Uuid,
}

/// The answer of one request.
#[derive(Debug)]
pub(crate) struct Answer {
    pub(crate) status: StatusCode,
    pub(crate) headers: HeaderMap,
    pub(crate) body: Value,
}

impl Answer {
    pub(crate) fn code(&self) -> &str {
        self.body["code"].as_str().unwrap_or_default()
    }

    /// The `Set-Cookie` header of the answer.
    pub(crate) fn set_cookie(&self) -> &str {
        self.headers
            .get("set-cookie")
            .unwrap_or_else(|| panic!("no cookie in {self:?}"))
            .to_str()
            .expect("an ascii cookie")
    }

    /// The value that the browser sends back.
    pub(crate) fn credential(&self) -> String {
        let (pair, _) = self.set_cookie().split_once(';').expect("attributes");
        let (name, value) = pair.split_once('=').expect("a pair");
        assert_eq!(name, COOKIE);
        value.to_owned()
    }
}

impl Edge {
    pub(crate) async fn start() -> Self {
        Self::with(|state| state.web_origin = Some(ORIGIN.to_owned())).await
    }

    pub(crate) async fn with(configure: impl FnOnce(&mut ApiState)) -> Self {
        let harness = TestDatabase::create().await.expect("a test database");
        let rng = aws_lc_rs::rand::SystemRandom::new();
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).expect("a key pair");
        let key = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).expect("a usable key pair");

        let health = Arc::new(RuntimeState::new(RuntimeRole::Edge));
        health.set_database_reachable(true);
        let mut state = ApiState::new(harness.database.clone(), AUDIENCE, health, true);
        state.assertion_key = Some(key.public_key().as_ref().to_vec());
        configure(&mut state);
        let config = PublicConfig {
            bind: "127.0.0.1:0".parse().expect("a socket address"),
            request_timeout_seconds: 15,
            max_body_bytes: 1_048_576,
            max_concurrent_requests: 64,
            actor_requests_per_minute: 120,
        };
        let app = platform_http::observe::public_router(
            Arc::new(HttpState::new(RuntimeRole::Edge)),
            &config,
            platform_public_api::routes(Arc::new(state)),
        );
        let user_id = link(&harness, SUBJECT).await;
        Self {
            harness,
            app,
            key,
            user_id,
        }
    }

    pub(crate) async fn send(&self, request: Request<Body>) -> Answer {
        let response = self.app.clone().oneshot(request).await.expect("a response");
        let (parts, body) = response.into_parts();
        let bytes = body.collect().await.expect("a body").to_bytes();
        Answer {
            status: parts.status,
            headers: parts.headers,
            body: serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        }
    }

    /// A fresh assertion of the Telegram service for `subject`.
    pub(crate) fn assertion(&self, subject: &str) -> String {
        let claims = AssertionClaims {
            issuer: TELEGRAM_ISSUER.to_owned(),
            subject: subject.to_owned(),
            audience: AUDIENCE.to_owned(),
            nonce: Uuid::now_v7().simple().to_string(),
            issued_at: now(),
            expires_at: now() + jiff::SignedDuration::from_mins(2),
        };
        assertion::sign(&claims, &self.key).expect("signing")
    }

    /// `POST /v1/sessions/browser/codes`, as the Telegram service sends it.
    pub(crate) async fn ask(&self, assertion: &str) -> Answer {
        self.send(
            Request::post("/v1/sessions/browser/codes")
                .header("content-type", "application/json")
                .body(Body::from(json!({ "assertion": assertion }).to_string()))
                .expect("a request"),
        )
        .await
    }

    /// A fresh code for the linked user.
    pub(crate) async fn code(&self) -> String {
        let answer = self.ask(&self.assertion(SUBJECT)).await;
        assert_eq!(answer.status, StatusCode::CREATED, "{answer:?}");
        answer.body["code"].as_str().expect("a code").to_owned()
    }

    /// One request of a page on the web origin, with the cookie `credential` when there is one.
    pub(crate) async fn browser(
        &self,
        method: &str,
        path: &str,
        credential: Option<&str>,
        body: Option<Value>,
    ) -> Answer {
        self.send(browser_request(method, path, credential, body))
            .await
    }

    /// Redeem `code` as a page on the web origin.
    pub(crate) async fn redeem(&self, code: &str) -> Answer {
        self.browser(
            "POST",
            "/v1/sessions/browser",
            None,
            Some(json!({ "code": code })),
        )
        .await
    }

    /// A signed-in browser: its cookie value and its session.
    pub(crate) async fn sign_in(&self) -> (String, Uuid) {
        let answer = self.redeem(&self.code().await).await;
        assert_eq!(answer.status, StatusCode::CREATED, "{answer:?}");
        let session = answer.body["session_id"].as_str().expect("a session");
        (answer.credential(), session.parse().expect("a uuid"))
    }

    /// How many audit events there are of `action` with `outcome`.
    pub(crate) async fn audited(&self, action: &str, outcome: &str) -> i64 {
        sqlx::query_scalar(
            "select count(*) from identity.audit_events where action = $1 and outcome = $2",
        )
        .bind(action)
        .bind(outcome)
        .fetch_one(self.harness.pool())
        .await
        .expect("a count")
    }
}

/// A request of a page on the web origin.
pub(crate) fn browser_request(
    method: &str,
    path: &str,
    credential: Option<&str>,
    body: Option<Value>,
) -> Request<Body> {
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header("origin", ORIGIN)
        .header(MARK, "1");
    if let Some(credential) = credential {
        request = request.header("cookie", format!("theme=dark; {COOKIE}={credential}"));
    }
    request
        .body(body.map_or_else(Body::empty, |body| Body::from(body.to_string())))
        .expect("a request")
}

/// Create a user that is linked to the Telegram account `subject`.
pub(crate) async fn link(harness: &TestDatabase, subject: &str) -> Uuid {
    let created = user::create_user(harness.pool(), now())
        .await
        .expect("a user");
    user::link_external_identity(
        harness.pool(),
        created.user_id,
        IdentityProvider::Telegram,
        subject,
        now(),
    )
    .await
    .expect("a link")
    .user_id
}
