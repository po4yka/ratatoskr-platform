//! The sign-in of a browser, and the cookie that authenticates it (ADR-0018,
//! `docs/specs/browser-sessions.md`).
//!
//! The Telegram service gets a one-time code for a linked user with the assertion that
//! `POST /v1/sessions/telegram` takes, and the browser exchanges the code for a `browser` session.
//! The credential of that session is only in the host-only cookie [`COOKIE`]. A browser attaches a
//! cookie by itself, so every unsafe request that uses it, and every route that sets it, needs the
//! header [`WEB_REQUEST_HEADER`] and the `Origin` of the web client.

use std::sync::Arc;

use axum::Json;
use axum::extract::{Request, State};
use axum::middleware::Next;
use axum::response::{IntoResponse as _, Response};
use http::header::{
    AUTHORIZATION, CACHE_CONTROL, CONTENT_SECURITY_POLICY, SET_COOKIE, X_CONTENT_TYPE_OPTIONS,
};
use http::{HeaderMap, HeaderValue, Method, StatusCode};
use platform_core::FailureKind;
use platform_http::RequestContext;
use platform_identity::{
    AuditEvent, AuditOutcome, IdentityProvider, RevocationReason, RevocationSubject, SecretDigest,
    Session, assertion, audit, browser, session, user,
};
use platform_persistence::PersistenceError;
use uuid::Uuid;

use crate::{ApiState, correlation_of};

pub use crate::browser_docs::{CODE_DOC, OPEN_DOC, REFRESH_DOC, SIGN_OUT_DOC};

/// The cookie of a browser session. `__Host-` makes the browser keep it host-only, `Secure` and at
/// `Path=/`.
pub(crate) const COOKIE: &str = "__Host-ratatoskr-session";

/// The header that an unsafe request with the cookie must carry, with the value `1`. Another origin
/// cannot send it without a CORS preflight, which Edge never answers.
const WEB_REQUEST_HEADER: &str = "x-ratatoskr-web-request";

/// The largest body of the public route.
const MAX_BODY: usize = 1024;

/// The answer of `POST /v1/sessions/browser/codes`.
#[derive(Debug, serde::Serialize, schemars::JsonSchema)]
pub struct BrowserCodeIssued {
    /// The one-time code, `XXXX-XXXX-XXXX`. It is shown once.
    pub code: String,
    /// When the code expires: five minutes after issue.
    pub expires_at: String,
}

/// What the browser sends to `POST /v1/sessions/browser`.
#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OpenBrowserSession {
    /// The code from the bot. Case, spaces and dashes do not matter.
    pub code: String,
}

/// A browser session. Its credential is only in the cookie.
#[derive(Debug, serde::Serialize, schemars::JsonSchema)]
pub struct BrowserSession {
    /// The session, as `GET /v1/sessions` lists it.
    pub session_id: Uuid,
    /// The internal user.
    pub user_id: Uuid,
    /// When the person signed in. A refresh does not change it.
    pub issued_at: String,
    /// When the session ends without a refresh.
    pub expires_at: String,
}

/// The value of the cookie `name` of a request, when it carries one.
pub(crate) fn cookie<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get_all(http::header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .find_map(|pair| {
            let (found, value) = pair.trim().split_once('=')?;
            (found == name).then_some(value)
        })
}

/// Refuse a request that did not come from a page of the web client.
///
/// `SameSite=Strict` alone is not enough: a published site may live on a sibling host of the web
/// client, which is the same site and another origin.
///
/// # Errors
///
/// The refusal response: no such route without a configured web origin, or forbidden.
pub(crate) fn same_origin(state: &ApiState, headers: &HeaderMap) -> Result<(), Response> {
    let Some(expected) = state.web_origin.as_deref() else {
        return Err(platform_http::reject(FailureKind::RouteNotFound));
    };
    let marked = headers
        .get(WEB_REQUEST_HEADER)
        .is_some_and(|value| value.as_bytes() == b"1");
    let origin = headers
        .get(http::header::ORIGIN)
        .is_some_and(|value| value.as_bytes() == expected.as_bytes());
    if marked && origin {
        Ok(())
    } else {
        Err(platform_http::reject(FailureKind::Forbidden))
    }
}

/// The digest of the cookie credential of a request that has no `Authorization` header, for the
/// [`crate::Principal`] extractor. A request with that header is judged by it alone.
///
/// # Errors
///
/// The refusal of [`same_origin`] for an unsafe method. It comes before the credential is looked up,
/// so a forged request cannot spend the allowance of the user.
pub(crate) fn credential(
    state: &ApiState,
    parts: &http::request::Parts,
) -> Result<Option<SecretDigest>, Response> {
    if state.web_origin.is_none() || parts.headers.contains_key(AUTHORIZATION) {
        return Ok(None);
    }
    let Some(token) = cookie(&parts.headers, COOKIE) else {
        return Ok(None);
    };
    if !matches!(parts.method, Method::GET | Method::HEAD | Method::OPTIONS) {
        same_origin(state, &parts.headers)?;
    }
    Ok(Some(SecretDigest::of(token)))
}

/// Keep an answer to a request with the cookie from running as a page.
///
/// The API shares its origin with the web client. An answer can hold bytes that somebody else wrote,
/// such as a file of a vault, and a browser that opens it as a document would run it with the
/// authority of the cookie.
pub(crate) async fn confine(request: Request, next: Next) -> Response {
    let with_cookie = !request.headers().contains_key(AUTHORIZATION)
        && cookie(request.headers(), COOKIE).is_some();
    let mut response = next.run(request).await;
    if with_cookie {
        let headers = response.headers_mut();
        headers.insert(
            CONTENT_SECURITY_POLICY,
            HeaderValue::from_static("default-src 'none'; frame-ancestors 'none'; sandbox"),
        );
        headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
        // A shared cache treats an `Authorization` header as private and a cookie not.
        headers
            .entry(CACHE_CONTROL)
            .or_insert(HeaderValue::from_static("private, no-cache"));
    }
    response
}

fn set_cookie(response: &mut Response, value: &str, max_age: i64) {
    let cookie =
        format!("{COOKIE}={value}; Path=/; Secure; HttpOnly; SameSite=Strict; Max-Age={max_age}");
    if let Ok(cookie) = HeaderValue::from_str(&cookie) {
        response.headers_mut().insert(SET_COOKIE, cookie);
    }
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
}

/// The answer that carries `opened`, with its credential in the cookie.
pub(crate) fn answer(
    status: StatusCode,
    opened: &Session,
    credential: &str,
    now: jiff::Timestamp,
) -> Response {
    let mut response = (
        status,
        Json(BrowserSession {
            session_id: opened.session_id,
            user_id: opened.user_id,
            issued_at: opened.issued_at.to_string(),
            expires_at: opened.expires_at.to_string(),
        }),
    )
        .into_response();
    let max_age = opened.expires_at.duration_since(now).as_secs();
    set_cookie(&mut response, credential, max_age);
    response
}

/// Why a step ended without its result.
pub(crate) enum Stopped {
    /// The database or the random generator failed. Nothing is committed.
    Failed(PersistenceError),
    /// The refusal response of a decision.
    Refused(Response),
}

impl From<PersistenceError> for Stopped {
    fn from(error: PersistenceError) -> Self {
        Self::Failed(error)
    }
}

impl From<sqlx::Error> for Stopped {
    fn from(error: sqlx::Error) -> Self {
        Self::Failed(PersistenceError::Query(error))
    }
}

impl Stopped {
    /// The response of the request that stopped while it did `what`.
    pub(crate) fn response(self, what: &'static str) -> Response {
        match self {
            Self::Refused(response) => response,
            Self::Failed(error) => {
                tracing::error!(%error, what, "a browser sign-in step failed");
                platform_http::reject(FailureKind::RequestTimeout)
            }
        }
    }
}

/// One audit event about a session, or about no known target.
pub(crate) fn event(
    action: &'static str,
    outcome: AuditOutcome,
    user_id: Option<Uuid>,
    session_id: Option<Uuid>,
    correlation: &str,
) -> AuditEvent {
    AuditEvent {
        audit_event_id: Uuid::now_v7(),
        actor_user_id: user_id,
        actor_session_id: session_id,
        action,
        target_kind: "session",
        target_id: session_id,
        outcome,
        correlation_id: correlation.to_owned(),
    }
}

/// Open a browser session of `user_id` inside `transaction`, audit it as `action`, and end the
/// session that the cookie of the request still names.
///
/// # Errors
///
/// [`PersistenceError`] if a statement fails.
pub(crate) async fn open_in(
    transaction: &mut sqlx::PgTransaction<'_>,
    state: &ApiState,
    headers: &HeaderMap,
    user_id: Uuid,
    action: &'static str,
    correlation: &str,
    now: jiff::Timestamp,
) -> Result<(Session, String), PersistenceError> {
    let audience = browser::browser_audience(&state.audience);
    if let Some(old) = cookie(headers, COOKIE) {
        end(
            transaction,
            SecretDigest::of(old),
            &audience,
            RevocationReason::CredentialRotation,
            now,
        )
        .await?;
    }
    let (credential, digest) = session::mint_credential()?;
    let opened = browser::open_session(&mut **transaction, user_id, &audience, digest, now).await?;
    let event = event(
        action,
        AuditOutcome::Allowed,
        Some(user_id),
        Some(opened.session_id),
        correlation,
    );
    audit::record(&mut **transaction, &event, now).await?;
    Ok((opened, credential))
}

/// Revoke the live browser session that `presented` authenticates, and record why.
async fn end(
    transaction: &mut sqlx::PgTransaction<'_>,
    presented: SecretDigest,
    audience: &str,
    reason: RevocationReason,
    now: jiff::Timestamp,
) -> Result<Option<Session>, PersistenceError> {
    let found = session::authenticate(&mut **transaction, presented, audience, now).await?;
    let Some(found) = found else {
        return Ok(None);
    };
    if !session::revoke_session(&mut **transaction, found.session_id, now).await? {
        return Ok(None);
    }
    platform_identity::record_revocation(
        &mut **transaction,
        RevocationSubject::Session,
        found.session_id,
        reason,
        Some(found.user_id),
        now,
    )
    .await?;
    Ok(Some(found))
}

/// `POST /v1/sessions/browser/codes`: the Telegram service gets a code for a linked user.
pub async fn issue_code(
    State(state): State<Arc<ApiState>>,
    context: Option<axum::Extension<RequestContext>>,
    body: axum::body::Bytes,
) -> Response {
    const ACTION: &str = "session.browser_code";
    if state.web_origin.is_none() {
        return platform_http::reject(FailureKind::RouteNotFound);
    }
    let correlation = correlation_of(context);
    let now = jiff::Timestamp::now();
    let claims = match crate::sessions::believed(&state, &body, &correlation, ACTION, now).await {
        Ok(claims) => claims,
        Err(refusal) => return refusal,
    };
    let issued = async {
        let mut transaction = state.database.pool().begin().await?;
        let linked = user::find_user_by_external_identity(
            &mut *transaction,
            IdentityProvider::Telegram,
            &claims.subject,
        )
        .await?;
        // The caller proved that it is the Telegram service, so it may learn that the account is
        // not linked. It links the account with `POST /v1/sessions/telegram` first.
        let Some(user_id) = linked else {
            return Err(Stopped::Refused(platform_http::reject(
                FailureKind::NotFound,
            )));
        };
        if !state.sign_in_code_limit.admit(user_id, now) {
            return Err(Stopped::Refused(platform_http::reject(
                FailureKind::RateLimited,
            )));
        }
        if assertion::redeem(&mut *transaction, &claims, user_id, now)
            .await?
            .is_none()
        {
            drop(transaction);
            return Err(Stopped::Refused(
                crate::sessions::refuse(&state, &correlation, ACTION, "replayed").await,
            ));
        }
        let (code, digest) = browser::mint_code()?;
        let Some(expires_at) = browser::issue_code(&mut *transaction, user_id, digest, now).await?
        else {
            return Err(Stopped::Refused(platform_http::reject(
                FailureKind::NotFound,
            )));
        };
        let event = event(
            ACTION,
            AuditOutcome::Allowed,
            Some(user_id),
            None,
            &correlation,
        );
        audit::record(&mut *transaction, &event, now).await?;
        transaction.commit().await?;
        Ok(BrowserCodeIssued {
            code,
            expires_at: expires_at.to_string(),
        })
    }
    .await;
    match issued {
        Ok(issued) => {
            let mut response = (StatusCode::CREATED, Json(issued)).into_response();
            response
                .headers_mut()
                .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
            response
        }
        Err(stopped) => stopped.response("issue a sign-in code"),
    }
}

/// `POST /v1/sessions/browser`: the browser exchanges the code for a session in the cookie.
pub async fn open(
    State(state): State<Arc<ApiState>>,
    context: Option<axum::Extension<RequestContext>>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    const ACTION: &str = "session.open_browser";
    if let Err(refusal) = same_origin(&state, &headers) {
        return refusal;
    }
    let now = jiff::Timestamp::now();
    if !state.sign_in_limit.admit(Uuid::nil(), now) {
        return platform_http::reject(FailureKind::RateLimited);
    }
    let correlation = correlation_of(context);
    if body.len() > MAX_BODY {
        return platform_http::reject(FailureKind::InvalidRequest);
    }
    let Ok(request) = serde_json::from_slice::<OpenBrowserSession>(&body) else {
        return platform_http::reject(FailureKind::InvalidRequest);
    };
    let opened = async {
        let mut transaction = state.database.pool().begin().await?;
        let user_id = match browser::code_digest(&request.code) {
            Some(code) => browser::redeem_code(&mut *transaction, code, now).await?,
            None => None,
        };
        let Some(user_id) = user_id else {
            let event = event(ACTION, AuditOutcome::Denied, None, None, &correlation);
            audit::record(&mut *transaction, &event, now).await?;
            transaction.commit().await?;
            return Err(Stopped::Refused(platform_http::reject(
                FailureKind::Unauthenticated,
            )));
        };
        let opened = open_in(
            &mut transaction,
            &state,
            &headers,
            user_id,
            ACTION,
            &correlation,
            now,
        )
        .await?;
        transaction.commit().await?;
        Ok(opened)
    }
    .await;
    match opened {
        Ok((session, credential)) => answer(StatusCode::CREATED, &session, &credential, now),
        Err(stopped) => stopped.response("open a browser session"),
    }
}

/// `POST /v1/sessions/browser/refresh`: a new credential for the session of the cookie.
///
/// A refusal leaves the cookie alone: another tab may have refreshed a moment ago, and then the
/// browser already holds a newer one. It writes no audit event, as a refused bearer credential
/// writes none.
pub async fn refresh(
    State(state): State<Arc<ApiState>>,
    context: Option<axum::Extension<RequestContext>>,
    headers: HeaderMap,
) -> Response {
    if let Err(refusal) = same_origin(&state, &headers) {
        return refusal;
    }
    let Some(presented) = cookie(&headers, COOKIE) else {
        return platform_http::reject(FailureKind::Unauthenticated);
    };
    let correlation = correlation_of(context);
    let now = jiff::Timestamp::now();
    let rotated = async {
        let (credential, digest) = session::mint_credential()?;
        let mut transaction = state.database.pool().begin().await?;
        let rotated = browser::rotate_session(
            &mut transaction,
            SecretDigest::of(presented),
            digest,
            &browser::browser_audience(&state.audience),
            now,
        )
        .await?;
        let Some(rotated) = rotated else {
            return Err(Stopped::Refused(platform_http::reject(
                FailureKind::Unauthenticated,
            )));
        };
        if !state.actor_limit.admit(rotated.user_id, now) {
            return Err(Stopped::Refused(platform_http::reject(
                FailureKind::RateLimited,
            )));
        }
        let event = event(
            "session.refresh",
            AuditOutcome::Allowed,
            Some(rotated.user_id),
            Some(rotated.session_id),
            &correlation,
        );
        audit::record(&mut *transaction, &event, now).await?;
        transaction.commit().await?;
        Ok((rotated, credential))
    }
    .await;
    match rotated {
        Ok((session, credential)) => answer(StatusCode::OK, &session, &credential, now),
        Err(stopped) => stopped.response("refresh a browser session"),
    }
}

/// `DELETE /v1/sessions/browser`: revoke the session of the cookie and clear the cookie.
///
/// A cookie that names no live session is cleared as well, so a sign-out that is repeated, or that
/// comes after the session ended, still leaves the browser signed out.
pub async fn sign_out(
    State(state): State<Arc<ApiState>>,
    context: Option<axum::Extension<RequestContext>>,
    headers: HeaderMap,
) -> Response {
    if let Err(refusal) = same_origin(&state, &headers) {
        return refusal;
    }
    let correlation = correlation_of(context);
    let now = jiff::Timestamp::now();
    if let Some(presented) = cookie(&headers, COOKIE) {
        let ended: Result<(), Stopped> = async {
            let mut transaction = state.database.pool().begin().await?;
            let ended = end(
                &mut transaction,
                SecretDigest::of(presented),
                &browser::browser_audience(&state.audience),
                RevocationReason::UserRequest,
                now,
            )
            .await?;
            if let Some(ended) = ended {
                let event = event(
                    "session.revoke",
                    AuditOutcome::Allowed,
                    Some(ended.user_id),
                    Some(ended.session_id),
                    &correlation,
                );
                audit::record(&mut *transaction, &event, now).await?;
                transaction.commit().await?;
            }
            Ok(())
        }
        .await;
        if let Err(stopped) = ended {
            return stopped.response("sign a browser out");
        }
    }
    let mut response = StatusCode::NO_CONTENT.into_response();
    set_cookie(&mut response, "", 0);
    response
}
