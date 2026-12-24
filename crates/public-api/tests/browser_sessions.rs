//! The browser sign-in: a code from the Telegram service, a session in a cookie
//! (`docs/specs/browser-sessions.md`, ADR-0018).

#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::unwrap_used,
    clippy::indexing_slicing,
    reason = "assertions in a test binary"
)]

use axum::body::Body;
use http::{Request, StatusCode};
use serde_json::json;

mod browser_support;

use browser_support::{COOKIE, Edge, MARK, ORIGIN, SUBJECT, browser_request, now};

/// The code opens a session whose credential is in the cookie and nowhere else, and the cookie
/// authenticates.
#[tokio::test]
async fn a_code_opens_a_session_that_is_only_in_the_cookie() {
    let edge = Edge::start().await;
    let issued = edge.ask(&edge.assertion(SUBJECT)).await;
    assert_eq!(issued.status, StatusCode::CREATED, "{issued:?}");
    assert_eq!(issued.headers["cache-control"], "no-store");
    let code = issued.body["code"].as_str().expect("a code");
    assert_eq!(code.len(), 14, "three groups of four: {code}");

    let opened = edge.redeem(code).await;
    assert_eq!(opened.status, StatusCode::CREATED, "{opened:?}");
    let cookie = opened.set_cookie();
    for attribute in ["Path=/", "Secure", "HttpOnly", "SameSite=Strict"] {
        assert!(cookie.contains(attribute), "{attribute}: {cookie}");
    }
    assert!(cookie.contains("Max-Age=604800"), "seven days: {cookie}");
    assert!(!cookie.contains("Domain"), "host-only: {cookie}");
    assert_eq!(opened.headers["cache-control"], "no-store");

    let credential = opened.credential();
    assert!(!opened.body.to_string().contains(&credential));
    let members: Vec<&String> = opened.body.as_object().expect("an object").keys().collect();
    assert_eq!(
        members,
        ["expires_at", "issued_at", "session_id", "user_id"]
    );
    assert_eq!(opened.body["user_id"], edge.user_id.to_string());

    let listed = edge
        .browser("GET", "/v1/sessions", Some(&credential), None)
        .await;
    assert_eq!(listed.status, StatusCode::OK, "{listed:?}");
    assert_eq!(listed.body["sessions"][0]["kind"], "browser");
    assert_eq!(
        listed.body["sessions"][0]["session_id"],
        opened.body["session_id"]
    );
    assert!(!listed.body.to_string().contains(&credential));

    assert_eq!(edge.audited("session.browser_code", "allowed").await, 1);
    assert_eq!(edge.audited("session.open_browser", "allowed").await, 1);
}

/// A person types the code, so case, spaces, dashes and the look-alikes do not matter.
#[tokio::test]
async fn a_code_is_accepted_as_a_person_types_it() {
    let edge = Edge::start().await;
    let code = edge.code().await;
    let typed = format!(
        " {} ",
        code.to_lowercase()
            .replace('-', " ")
            .replace('0', "o")
            .replace('1', "l")
    );
    assert_eq!(edge.redeem(&typed).await.status, StatusCode::CREATED);
}

/// Every code that is not the live one of a user gets one answer, opens nothing, and is audited.
#[tokio::test]
async fn a_used_replaced_expired_or_unknown_code_is_refused_alike() {
    let edge = Edge::start().await;
    let used = edge.code().await;
    assert_eq!(edge.redeem(&used).await.status, StatusCode::CREATED);
    let replaced = edge.code().await;
    let expired = edge.code().await;
    sqlx::query(
        "update identity.browser_sign_in_codes
            set created_at = created_at - interval '1 hour', expires_at = now() - interval '1 second'",
    )
    .execute(edge.harness.pool())
    .await
    .expect("ageing the code");

    let mut messages = Vec::new();
    for code in [&used, &replaced, &expired, "0000-0000-0000", "", "no code"] {
        let refused = edge.redeem(code).await;
        assert_eq!(refused.status, StatusCode::UNAUTHORIZED, "{code}");
        assert!(!refused.headers.contains_key("set-cookie"), "{code}");
        messages.push(refused.body["message"].clone());
    }
    messages.dedup();
    assert_eq!(messages.len(), 1, "one answer: {messages:?}");
    assert_eq!(edge.audited("session.open_browser", "denied").await, 6);
}

/// Two browsers that present one code at the same moment get one session.
#[tokio::test]
async fn a_code_opens_one_session_under_a_race() {
    let edge = Edge::start().await;
    let code = edge.code().await;
    let (first, second) = tokio::join!(edge.redeem(&code), edge.redeem(&code));
    let mut statuses = [first.status.as_u16(), second.status.as_u16()];
    statuses.sort_unstable();
    assert_eq!(statuses, [201, 401]);
}

/// The code route believes exactly what the assertion exchange believes, and creates no user.
#[tokio::test]
async fn the_code_route_needs_a_fresh_assertion_of_a_linked_active_user() {
    let edge = Edge::start().await;
    let assertion = edge.assertion(SUBJECT);
    assert_eq!(edge.ask(&assertion).await.status, StatusCode::CREATED);
    let replayed = edge.ask(&assertion).await;
    assert_eq!(replayed.status, StatusCode::UNAUTHORIZED, "{replayed:?}");
    let forged = edge.ask("not.an-assertion").await;
    assert_eq!(forged.status, StatusCode::UNAUTHORIZED, "{forged:?}");

    let unlinked = edge.ask(&edge.assertion("999")).await;
    assert_eq!(unlinked.status, StatusCode::NOT_FOUND, "{unlinked:?}");
    let users: i64 = sqlx::query_scalar("select count(*) from identity.users")
        .fetch_one(edge.harness.pool())
        .await
        .expect("a count");
    assert_eq!(users, 1, "asking for a code creates no user");

    let live = edge.code().await;
    sqlx::query("update identity.users set status = 'suspended'")
        .execute(edge.harness.pool())
        .await
        .expect("suspending");
    let suspended = edge.ask(&edge.assertion(SUBJECT)).await;
    assert_eq!(suspended.status, StatusCode::NOT_FOUND, "{suspended:?}");
    assert_eq!(edge.redeem(&live).await.status, StatusCode::UNAUTHORIZED);
}

/// Only the digest of a code reaches the database.
#[tokio::test]
async fn a_code_is_stored_as_a_digest() {
    let edge = Edge::start().await;
    let code = edge.code().await;
    let stored: String =
        sqlx::query_scalar("select c::text from identity.browser_sign_in_codes c limit 1")
            .fetch_one(edge.harness.pool())
            .await
            .expect("the row");
    let canonical = code.replace('-', "");
    assert!(!stored.contains(&canonical) && !stored.contains(&code));
}

/// A guess costs the presenter an allowance before it costs a lookup, and a user cannot ask the bot
/// for codes without end.
#[tokio::test]
async fn both_code_routes_are_rate_limited() {
    let edge = Edge::start().await;
    for _ in 0..20 {
        assert_eq!(
            edge.redeem("0000-0000-0000").await.status,
            StatusCode::UNAUTHORIZED
        );
    }
    let limited = edge.redeem("0000-0000-0000").await;
    assert_eq!(limited.status, StatusCode::TOO_MANY_REQUESTS, "{limited:?}");
    assert_eq!(limited.headers["retry-after"], "3", "20 a minute");

    for _ in 0..5 {
        edge.code().await;
    }
    let limited = edge.ask(&edge.assertion(SUBJECT)).await;
    assert_eq!(limited.status, StatusCode::TOO_MANY_REQUESTS, "{limited:?}");
    assert_eq!(limited.headers["retry-after"], "12", "5 a minute");
}

/// Every unsafe method that the cookie authenticates needs the request header and the exact origin,
/// and so do the routes that set the cookie. A refused request changes nothing.
#[tokio::test]
async fn an_unsafe_request_of_another_origin_is_forbidden() {
    let edge = Edge::start().await;
    let (credential, session) = edge.sign_in().await;
    let code = edge.code().await;
    let forgeries: [(&str, Option<&str>, Option<&str>); 5] = [
        ("no header", Some(ORIGIN), None),
        ("another value", Some(ORIGIN), Some("true")),
        ("no origin", None, Some("1")),
        (
            "a sibling origin",
            Some("https://garden.example.org"),
            Some("1"),
        ),
        (
            "a longer origin",
            Some("https://app.example.org.evil.example"),
            Some("1"),
        ),
    ];
    for (what, origin, mark) in forgeries {
        for (method, path, body) in [
            ("POST", "/v1/sessions/revoke-all".to_owned(), String::new()),
            ("DELETE", format!("/v1/sessions/{session}"), String::new()),
            ("DELETE", "/v1/sessions/browser".to_owned(), String::new()),
            (
                "POST",
                "/v1/sessions/browser/refresh".to_owned(),
                String::new(),
            ),
            (
                "POST",
                "/v1/sessions/browser".to_owned(),
                json!({ "code": code }).to_string(),
            ),
        ] {
            let mut request = Request::builder()
                .method(method)
                .uri(&path)
                .header("cookie", format!("{COOKIE}={credential}"));
            if let Some(origin) = origin {
                request = request.header("origin", origin);
            }
            if let Some(mark) = mark {
                request = request.header(MARK, mark);
            }
            let refused = edge
                .send(request.body(Body::from(body)).expect("a request"))
                .await;
            assert_eq!(
                refused.status,
                StatusCode::FORBIDDEN,
                "{what}: {method} {path}"
            );
            assert!(!refused.headers.contains_key("set-cookie"));
        }
    }
    let alive = edge
        .browser("GET", "/v1/sessions", Some(&credential), None)
        .await;
    assert_eq!(alive.status, StatusCode::OK, "nothing was revoked");
    assert_eq!(edge.redeem(&code).await.status, StatusCode::CREATED);
}

/// A bearer client sends no origin and no request header, and nothing changes for it. The two kinds
/// of credential are not interchangeable, and a request with an `Authorization` header is judged by
/// that header alone.
#[tokio::test]
async fn bearer_clients_are_unchanged_and_the_two_credentials_do_not_mix() {
    let edge = Edge::start().await;
    let (cookie, _) = edge.sign_in().await;
    let minted = edge
        .send(
            Request::post("/v1/sessions/telegram")
                .body(Body::from(
                    json!({ "assertion": edge.assertion(SUBJECT) }).to_string(),
                ))
                .expect("a request"),
        )
        .await;
    let bearer = minted.body["credential"].as_str().expect("a credential");
    let status = |authorization: Option<String>, cookie: Option<String>| {
        let mut request = Request::get("/v1/sessions");
        if let Some(value) = authorization {
            request = request.header("authorization", value);
        }
        if let Some(value) = cookie {
            request = request.header("cookie", format!("{COOKIE}={value}"));
        }
        let request = request.body(Body::empty()).expect("a request");
        async { edge.send(request).await.status }
    };

    assert_eq!(status(None, Some(cookie.clone())).await, StatusCode::OK);
    assert_eq!(
        status(Some(format!("Bearer {cookie}")), None).await,
        StatusCode::UNAUTHORIZED,
        "a cookie credential is no bearer credential"
    );
    assert_eq!(
        status(None, Some(bearer.to_owned())).await,
        StatusCode::UNAUTHORIZED,
        "a bearer credential is no cookie credential"
    );
    assert_eq!(
        status(Some("Bearer wrong".to_owned()), Some(cookie)).await,
        StatusCode::UNAUTHORIZED,
        "a wrong bearer credential does not fall back to the cookie"
    );

    let revoked = edge
        .send(
            Request::post("/v1/sessions/revoke-all")
                .header("authorization", format!("Bearer {bearer}"))
                .body(Body::empty())
                .expect("a request"),
        )
        .await;
    assert_eq!(revoked.status, StatusCode::OK, "{revoked:?}");
    assert_eq!(revoked.body["revoked"], 2, "the browser session as well");
}

/// A refresh replaces the credential of the same session, and the old value is dead at once.
#[tokio::test]
async fn a_refresh_rotates_the_cookie_of_the_same_session() {
    let edge = Edge::start().await;
    let (old, session) = edge.sign_in().await;
    let refreshed = edge
        .browser("POST", "/v1/sessions/browser/refresh", Some(&old), None)
        .await;
    assert_eq!(refreshed.status, StatusCode::OK, "{refreshed:?}");
    assert_eq!(refreshed.body["session_id"], session.to_string());
    let new = refreshed.credential();
    assert_ne!(old, new);

    let read = |credential: String| {
        let request = browser_request("GET", "/v1/sessions", Some(&credential), None);
        async { edge.send(request).await.status }
    };
    assert_eq!(read(old.clone()).await, StatusCode::UNAUTHORIZED);
    assert_eq!(read(new.clone()).await, StatusCode::OK);

    // A second tab that lost the race must not take the new cookie away.
    let late = edge
        .browser("POST", "/v1/sessions/browser/refresh", Some(&old), None)
        .await;
    assert_eq!(late.status, StatusCode::UNAUTHORIZED);
    assert!(!late.headers.contains_key("set-cookie"));
    assert_eq!(read(new).await, StatusCode::OK);
    assert_eq!(edge.audited("session.refresh", "allowed").await, 1);
}

/// Refreshing does not keep a session alive for ever: it ends 30 days after the sign-in.
#[tokio::test]
async fn a_refresh_stops_at_thirty_days_after_the_sign_in() {
    let edge = Edge::start().await;
    let (credential, session) = edge.sign_in().await;
    sqlx::query(
        "update identity.sessions set issued_at = issued_at - interval '28 days'
          where session_id = $1",
    )
    .bind(session)
    .execute(edge.harness.pool())
    .await
    .expect("ageing the session");
    let refreshed = edge
        .browser(
            "POST",
            "/v1/sessions/browser/refresh",
            Some(&credential),
            None,
        )
        .await;
    assert_eq!(refreshed.status, StatusCode::OK, "{refreshed:?}");
    let ends: jiff::Timestamp = refreshed.body["expires_at"]
        .as_str()
        .expect("an instant")
        .parse()
        .expect("an instant");
    let left = ends.duration_since(now()).as_hours();
    assert!((47..=48).contains(&left), "two days are left: {left} hours");
}

/// Sign-out ends the session at the server and clears the cookie, and a second sign-out is not an
/// error.
#[tokio::test]
async fn sign_out_revokes_the_session_and_clears_the_cookie() {
    let edge = Edge::start().await;
    let (credential, session) = edge.sign_in().await;
    for attempt in ["first", "second"] {
        let out = edge
            .browser("DELETE", "/v1/sessions/browser", Some(&credential), None)
            .await;
        assert_eq!(out.status, StatusCode::NO_CONTENT, "{attempt}: {out:?}");
        assert!(out.set_cookie().starts_with(&format!("{COOKIE}=;")));
        assert!(out.set_cookie().contains("Max-Age=0"));
    }
    let after = edge
        .browser("GET", "/v1/sessions", Some(&credential), None)
        .await;
    assert_eq!(after.status, StatusCode::UNAUTHORIZED);
    let reasons: Vec<String> =
        sqlx::query_scalar("select reason from identity.revocations where subject_id = $1")
            .bind(session)
            .fetch_all(edge.harness.pool())
            .await
            .expect("the revocations");
    assert_eq!(reasons, ["user_request"], "revoked once");
    assert_eq!(edge.audited("session.revoke", "allowed").await, 1);
}

/// A second sign-in in the same browser replaces the session of the first, so no session stays live
/// that no browser holds.
#[tokio::test]
async fn a_new_sign_in_ends_the_session_that_the_browser_held() {
    let edge = Edge::start().await;
    let (old, _) = edge.sign_in().await;
    let code = edge.code().await;
    let opened = edge
        .browser(
            "POST",
            "/v1/sessions/browser",
            Some(&old),
            Some(json!({ "code": code })),
        )
        .await;
    assert_eq!(opened.status, StatusCode::CREATED, "{opened:?}");
    let listed = edge
        .browser("GET", "/v1/sessions", Some(&opened.credential()), None)
        .await;
    assert_eq!(
        listed.body["sessions"].as_array().map(Vec::len),
        Some(1),
        "{listed:?}"
    );
}

/// Without a web origin Edge cannot tell its own page from another one, so it serves none of this
/// and reads no cookie.
#[tokio::test]
async fn without_a_web_origin_the_browser_sign_in_is_absent() {
    let edge = Edge::with(|_| {}).await;
    let asked = edge.ask(&edge.assertion(SUBJECT)).await;
    assert_eq!(asked.status, StatusCode::NOT_FOUND, "{asked:?}");
    assert_eq!(asked.code(), "platform.route.not_found");
    for (method, path) in [
        ("POST", "/v1/sessions/browser"),
        ("POST", "/v1/sessions/browser/refresh"),
        ("DELETE", "/v1/sessions/browser"),
    ] {
        let answer = edge
            .browser(method, path, Some("anything"), Some(json!({ "code": "x" })))
            .await;
        assert_eq!(answer.status, StatusCode::NOT_FOUND, "{method} {path}");
    }
}

/// The API shares its origin with the web client, so an answer that a browser opens as a document
/// must not run as a page of that origin.
#[tokio::test]
async fn an_answer_to_a_cookie_request_cannot_run_as_a_page() {
    let edge = Edge::start().await;
    let (credential, _) = edge.sign_in().await;
    let answer = edge
        .browser("GET", "/v1/sessions", Some(&credential), None)
        .await;
    assert_eq!(
        answer.headers["content-security-policy"],
        "default-src 'none'; frame-ancestors 'none'; sandbox"
    );
    assert_eq!(answer.headers["x-content-type-options"], "nosniff");
    assert_eq!(answer.headers["cache-control"], "private, no-cache");
}
