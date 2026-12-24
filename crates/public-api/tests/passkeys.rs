//! Passkeys of the web client (`docs/specs/passkeys.md`, ADR-0019), with a software authenticator.

#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::unwrap_used,
    clippy::indexing_slicing,
    reason = "assertions in a test binary"
)]

use std::sync::Arc;

use http::{Request, StatusCode};
use platform_identity::passkey::RelyingParty;
use serde_json::{Value, json};
use uuid::Uuid;

mod browser_support;

use browser_support::authenticator::Authenticator;
use browser_support::{Answer, COOKIE, Edge, MARK, ORIGIN, link};

/// The relying party id is the parent domain of the origin, as a deployment may choose it.
const RP_ID: &str = "example.org";

async fn edge() -> Edge {
    Edge::with(|state| {
        state.web_origin = Some(ORIGIN.to_owned());
        state.passkeys = Some(Arc::new(
            RelyingParty::new(RP_ID, &ORIGIN.parse().expect("an origin")).expect("a party"),
        ));
    })
    .await
}

async fn start(edge: &Edge, cookie: &str) -> Answer {
    edge.browser("POST", "/v1/passkeys/registrations", Some(cookie), None)
        .await
}

async fn store(edge: &Edge, cookie: &str, name: &str, credential: &Value) -> Answer {
    let body = json!({ "name": name, "credential": credential });
    edge.browser("POST", "/v1/passkeys", Some(cookie), Some(body))
        .await
}

/// Add a passkey from the signed-in browser `cookie`. Answers it and its identifier.
async fn add(edge: &Edge, cookie: &str, name: &str) -> (Authenticator, String) {
    let started = start(edge, cookie).await;
    assert_eq!(started.status, StatusCode::CREATED, "{started:?}");
    let (authenticator, credential) = Authenticator::create(&started.body["public_key"], ORIGIN);
    let added = store(edge, cookie, name, &credential).await;
    assert_eq!(added.status, StatusCode::CREATED, "{added:?}");
    let id = added.body["passkey_id"].as_str().expect("an id").to_owned();
    (authenticator, id)
}

async fn challenge(edge: &Edge) -> Value {
    let answer = edge
        .browser("POST", "/v1/sessions/passkey/challenges", None, None)
        .await;
    assert_eq!(answer.status, StatusCode::CREATED, "{answer:?}");
    answer.body
}

async fn present(edge: &Edge, challenge: &Value, credential: Value) -> Answer {
    let body = json!({ "challenge_id": challenge["challenge_id"], "credential": credential });
    edge.browser("POST", "/v1/sessions/passkey", None, Some(body))
        .await
}

async fn sign_in(edge: &Edge, authenticator: &Authenticator) -> Answer {
    let challenge = challenge(edge).await;
    let credential = authenticator.sign(&challenge["public_key"]);
    present(edge, &challenge, credential).await
}

/// The options ask for a passkey that the authenticator finds by itself and that verifies the
/// person, and the passkey then opens an ordinary browser session.
#[tokio::test]
async fn a_passkey_signs_the_owner_in() {
    let edge = edge().await;
    let (cookie, _) = edge.sign_in().await;
    let options = start(&edge, &cookie).await.body["public_key"].clone();
    assert_eq!(options["rp"]["id"], RP_ID);
    let selection = &options["authenticatorSelection"];
    assert_eq!(selection["residentKey"], "required");
    assert_eq!(selection["userVerification"], "required");

    let (authenticator, id) = add(&edge, &cookie, " Laptop ").await;
    let opened = sign_in(&edge, &authenticator).await;
    assert_eq!(opened.status, StatusCode::CREATED, "{opened:?}");
    assert_eq!(opened.body["user_id"], edge.user_id.to_string());
    let fresh = opened.credential();
    assert!(!opened.body.to_string().contains(&fresh));

    let listed = edge
        .browser("GET", "/v1/passkeys", Some(&fresh), None)
        .await;
    assert_eq!(listed.status, StatusCode::OK, "{listed:?}");
    let passkeys = listed.body["passkeys"].as_array().expect("a list");
    assert_eq!(passkeys.len(), 1);
    assert_eq!(passkeys[0]["passkey_id"], id);
    assert_eq!(passkeys[0]["name"], "Laptop");
    assert!(passkeys[0]["last_used_at"].is_string(), "{listed:?}");
    let sessions = edge
        .browser("GET", "/v1/sessions", Some(&fresh), None)
        .await;
    assert_eq!(sessions.body["sessions"][0]["kind"], "browser");
    assert_eq!(edge.audited("passkey.add", "allowed").await, 1);
    assert_eq!(edge.audited("session.open_passkey", "allowed").await, 1);
}

/// Two passkeys work side by side, and a removed one is refused while the other still works.
#[tokio::test]
async fn a_removed_passkey_no_longer_signs_in() {
    let edge = edge().await;
    let (cookie, _) = edge.sign_in().await;
    let (phone, phone_id) = add(&edge, &cookie, "Phone").await;
    let (laptop, _) = add(&edge, &cookie, "Laptop").await;
    assert_eq!(sign_in(&edge, &phone).await.status, StatusCode::CREATED);

    let path = format!("/v1/passkeys/{phone_id}");
    let removed = edge.browser("DELETE", &path, Some(&cookie), None).await;
    assert_eq!(removed.status, StatusCode::NO_CONTENT, "{removed:?}");
    let repeated = edge.browser("DELETE", &path, Some(&cookie), None).await;
    assert_eq!(repeated.status, StatusCode::NOT_FOUND);

    let refused = sign_in(&edge, &phone).await;
    assert_eq!(refused.status, StatusCode::UNAUTHORIZED, "{refused:?}");
    assert!(!refused.headers.contains_key("set-cookie"));
    assert_eq!(sign_in(&edge, &laptop).await.status, StatusCode::CREATED);
    assert_eq!(edge.audited("passkey.remove", "allowed").await, 1);
    assert_eq!(edge.audited("session.open_passkey", "denied").await, 1);
}

/// A session that is older than ten minutes signs in again before it adds a passkey.
#[tokio::test]
async fn adding_a_passkey_needs_a_recent_sign_in() {
    let edge = edge().await;
    let (cookie, session) = edge.sign_in().await;
    sqlx::query(
        "update identity.sessions set issued_at = issued_at - interval '11 minutes'
          where session_id = $1",
    )
    .bind(session)
    .execute(edge.harness.pool())
    .await
    .expect("ageing the session");
    let refused = start(&edge, &cookie).await;
    assert_eq!(refused.status, StatusCode::FORBIDDEN, "{refused:?}");
    assert_eq!(refused.code(), "platform.auth.recent_sign_in_required");

    // A refresh is no sign-in.
    let refreshed = edge
        .browser("POST", "/v1/sessions/browser/refresh", Some(&cookie), None)
        .await;
    let refused = start(&edge, &refreshed.credential()).await;
    assert_eq!(refused.code(), "platform.auth.recent_sign_in_required");
}

/// Each challenge works once, only for the ceremony and the session that asked for it.
#[tokio::test]
async fn a_challenge_works_once() {
    let edge = edge().await;
    let (cookie, _) = edge.sign_in().await;
    let started = start(&edge, &cookie).await;
    let (authenticator, credential) = Authenticator::create(&started.body["public_key"], ORIGIN);

    let (other, _) = edge.sign_in().await;
    let foreign = store(&edge, &other, "Laptop", &credential).await;
    assert_eq!(foreign.status, StatusCode::BAD_REQUEST, "{foreign:?}");

    let first = store(&edge, &cookie, "Laptop", &credential).await;
    assert_eq!(first.status, StatusCode::CREATED, "{first:?}");
    let again = store(&edge, &cookie, "Laptop", &credential).await;
    assert_eq!(again.status, StatusCode::BAD_REQUEST, "{again:?}");

    let sent = challenge(&edge).await;
    let answer = authenticator.sign(&sent["public_key"]);
    let used = present(&edge, &sent, answer.clone()).await;
    assert_eq!(used.status, StatusCode::CREATED, "{used:?}");
    let replayed = present(&edge, &sent, answer).await;
    assert_eq!(replayed.status, StatusCode::UNAUTHORIZED, "{replayed:?}");
}

/// An answer for another origin, without the verification of the person, for another challenge or
/// from another key opens nothing, and every refusal reads the same.
#[tokio::test]
async fn a_forged_answer_opens_nothing() {
    let edge = edge().await;
    let (cookie, _) = edge.sign_in().await;
    let (mut authenticator, _) = add(&edge, &cookie, "Laptop").await;

    authenticator.origin = "https://garden.example.org".to_owned();
    let sibling = sign_in(&edge, &authenticator).await;
    authenticator.origin = ORIGIN.to_owned();

    authenticator.verified = false;
    let unverified = sign_in(&edge, &authenticator).await;
    authenticator.verified = true;

    let (old, new) = (challenge(&edge).await, challenge(&edge).await);
    let swapped = present(&edge, &new, authenticator.sign(&old["public_key"])).await;

    let sent = challenge(&edge).await;
    let mut tampered = authenticator.sign(&sent["public_key"]);
    let stranger = start(&edge, &cookie).await;
    let (stranger, _) = Authenticator::create(&stranger.body["public_key"], ORIGIN);
    tampered["response"]["signature"] =
        stranger.sign(&sent["public_key"])["response"]["signature"].clone();
    let tampered = present(&edge, &sent, tampered).await;

    for (what, refused) in [
        ("a sibling origin", sibling),
        ("no verification", unverified),
        ("another challenge", swapped),
        ("another key", tampered),
    ] {
        assert_eq!(refused.status, StatusCode::UNAUTHORIZED, "{what}");
        assert_eq!(refused.code(), "platform.auth.unauthenticated", "{what}");
    }
    assert_eq!(edge.audited("session.open_passkey", "denied").await, 4);
    assert_eq!(
        sign_in(&edge, &authenticator).await.status,
        StatusCode::CREATED
    );
}

/// An authenticator that counts must count up: an equal counter is a copy of the key.
#[tokio::test]
async fn a_counter_that_does_not_advance_is_refused() {
    let edge = edge().await;
    let (cookie, _) = edge.sign_in().await;
    let (mut authenticator, _) = add(&edge, &cookie, "Key").await;
    authenticator.counter = 5;
    assert_eq!(
        sign_in(&edge, &authenticator).await.status,
        StatusCode::CREATED
    );
    assert_eq!(
        sign_in(&edge, &authenticator).await.status,
        StatusCode::UNAUTHORIZED
    );
    authenticator.counter = 6;
    assert_eq!(
        sign_in(&edge, &authenticator).await.status,
        StatusCode::CREATED
    );
}

/// A passkey belongs to its owner: another user neither sees it nor removes it, and a user that is
/// not active does not sign in.
#[tokio::test]
async fn a_passkey_belongs_to_its_owner() {
    let edge = edge().await;
    let (cookie, _) = edge.sign_in().await;
    let (authenticator, id) = add(&edge, &cookie, "Laptop").await;

    link(&edge.harness, "555").await;
    let code = edge.ask(&edge.assertion("555")).await;
    let stranger = edge.redeem(code.code()).await.credential();
    let listed = edge
        .browser("GET", "/v1/passkeys", Some(&stranger), None)
        .await;
    assert_eq!(listed.body, json!({ "passkeys": [] }));
    let foreign = edge
        .browser(
            "DELETE",
            &format!("/v1/passkeys/{id}"),
            Some(&stranger),
            None,
        )
        .await;
    let unknown = edge
        .browser(
            "DELETE",
            &format!("/v1/passkeys/{}", Uuid::now_v7()),
            Some(&stranger),
            None,
        )
        .await;
    assert_eq!(foreign.status, StatusCode::NOT_FOUND);
    assert_eq!(foreign.body["message"], unknown.body["message"]);
    assert_eq!(edge.audited("passkey.remove", "denied").await, 1);

    sqlx::query("update identity.users set status = 'suspended' where user_id = $1")
        .bind(edge.user_id)
        .execute(edge.harness.pool())
        .await
        .expect("suspending");
    assert_eq!(
        sign_in(&edge, &authenticator).await.status,
        StatusCode::UNAUTHORIZED
    );
}

/// The eleventh passkey is refused, before the authenticator creates one and after.
#[tokio::test]
async fn a_user_has_at_most_ten_passkeys() {
    let edge = edge().await;
    let (cookie, _) = edge.sign_in().await;
    for number in 0..9 {
        add(&edge, &cookie, &format!("Key {number}")).await;
    }
    let started = start(&edge, &cookie).await;
    let (_, late) = Authenticator::create(&started.body["public_key"], ORIGIN);
    let (other, _) = edge.sign_in().await;
    add(&edge, &other, "The tenth").await;

    let refused = store(&edge, &cookie, "The eleventh", &late).await;
    assert_eq!(refused.status, StatusCode::CONFLICT, "{refused:?}");
    assert_eq!(refused.code(), "platform.passkey.limit_reached");
    let refused = start(&edge, &cookie).await;
    assert_eq!(refused.code(), "platform.passkey.limit_reached");
}

/// The name is text that a person can read in a list.
#[tokio::test]
async fn an_unusable_name_is_refused_and_keeps_the_challenge() {
    let edge = edge().await;
    let (cookie, _) = edge.sign_in().await;
    let started = start(&edge, &cookie).await;
    let (_, credential) = Authenticator::create(&started.body["public_key"], ORIGIN);
    for name in ["", "   ", "a\nb", &"x".repeat(121)] {
        let refused = store(&edge, &cookie, name, &credential).await;
        assert_eq!(refused.status, StatusCode::BAD_REQUEST, "{name:?}");
    }
    let added = store(&edge, &cookie, &"x".repeat(120), &credential).await;
    assert_eq!(added.status, StatusCode::CREATED, "{added:?}");
}

/// The routes that sign a browser in are guarded as the code route is, and only a browser session
/// adds a passkey.
#[tokio::test]
async fn forged_and_foreign_requests_are_forbidden() {
    let edge = edge().await;
    let (cookie, _) = edge.sign_in().await;
    for (method, path) in [
        ("POST", "/v1/sessions/passkey/challenges"),
        ("POST", "/v1/sessions/passkey"),
        ("POST", "/v1/passkeys/registrations"),
        ("POST", "/v1/passkeys"),
    ] {
        let forged = Request::builder()
            .method(method)
            .uri(path)
            .header("origin", "https://garden.example.org")
            .header(MARK, "1")
            .header("cookie", format!("{COOKIE}={cookie}"))
            .body(axum::body::Body::empty())
            .expect("a request");
        assert_eq!(edge.send(forged).await.status, StatusCode::FORBIDDEN);
    }

    let minted = edge
        .send(
            Request::post("/v1/sessions/telegram")
                .body(axum::body::Body::from(
                    json!({ "assertion": edge.assertion(browser_support::SUBJECT) }).to_string(),
                ))
                .expect("a request"),
        )
        .await;
    let bearer = minted.body["credential"].as_str().expect("a credential");
    let mini_app = edge
        .send(
            Request::post("/v1/passkeys/registrations")
                .header("authorization", format!("Bearer {bearer}"))
                .body(axum::body::Body::empty())
                .expect("a request"),
        )
        .await;
    assert_eq!(mini_app.status, StatusCode::FORBIDDEN, "{mini_app:?}");
    assert_eq!(mini_app.code(), "platform.auth.forbidden");
}

/// Challenges are free for the caller, so the server bounds them.
#[tokio::test]
async fn challenges_are_rate_limited() {
    let edge = edge().await;
    for _ in 0..60 {
        challenge(&edge).await;
    }
    let limited = edge
        .browser("POST", "/v1/sessions/passkey/challenges", None, None)
        .await;
    assert_eq!(limited.status, StatusCode::TOO_MANY_REQUESTS, "{limited:?}");
}

/// Without a relying party id the capability is absent and every route refuses, and the sign-in with
/// a code still works.
#[tokio::test]
async fn without_a_relying_party_passkeys_are_absent() {
    async fn names(edge: &Edge, cookie: &str) -> Value {
        edge.browser("GET", "/v1/capabilities", Some(cookie), None)
            .await
            .body["capabilities"]
            .clone()
    }
    let with = edge().await;
    let (cookie, _) = with.sign_in().await;
    assert!(
        names(&with, &cookie)
            .await
            .to_string()
            .contains("\"sessions.passkeys\"")
    );

    let without = Edge::start().await;
    let (cookie, _) = without.sign_in().await;
    assert!(
        !names(&without, &cookie)
            .await
            .to_string()
            .contains("sessions.passkeys")
    );
    for (method, path) in [
        ("POST", "/v1/passkeys/registrations".to_owned()),
        ("POST", "/v1/passkeys".to_owned()),
        ("GET", "/v1/passkeys".to_owned()),
        ("DELETE", format!("/v1/passkeys/{}", Uuid::now_v7())),
        ("POST", "/v1/sessions/passkey/challenges".to_owned()),
        ("POST", "/v1/sessions/passkey".to_owned()),
    ] {
        let absent = without.browser(method, &path, Some(&cookie), None).await;
        assert_eq!(absent.status, StatusCode::NOT_FOUND, "{method} {path}");
        assert_eq!(absent.code(), "platform.route.not_found", "{method} {path}");
    }
}
