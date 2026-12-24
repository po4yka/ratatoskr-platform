//! Passkeys of the web client (ADR-0019, `docs/specs/passkeys.md`): an owner who is signed in adds,
//! lists and removes them, and a browser signs in with one.
//!
//! A sign-in opens the same `browser` session as the code from the bot (ADR-0018), in the same
//! cookie. Without a relying party id every route here answers that there is no such route.

use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, State};
use axum::response::{IntoResponse as _, Response};
use http::header::CACHE_CONTROL;
use http::{HeaderMap, HeaderValue, StatusCode};
use platform_core::FailureKind;
use platform_http::RequestContext;
use platform_identity::passkey::{self, CeremonyError, RelyingParty, StoredPasskey};
use platform_identity::{AuditEvent, AuditOutcome, SessionKind, audit, session};
use uuid::Uuid;

use crate::browser_sessions::{self, Stopped, same_origin};
use crate::{ApiState, Principal, correlation_of};

pub use crate::passkey_docs::{
    ADD_DOC, CHALLENGE_DOC, LIST_DOC, REMOVE_DOC, SIGN_IN_DOC, START_DOC,
};

/// The largest body with an answer of an authenticator.
const MAX_BODY: usize = 32 * 1024;

/// The longest name of a passkey, in characters.
const MAX_NAME: usize = 120;

/// The answer of `POST /v1/passkeys/registrations`.
#[derive(Debug, serde::Serialize, schemars::JsonSchema)]
pub struct PasskeyRegistrationStarted {
    /// The argument of `PublicKeyCredential.parseCreationOptionsFromJSON`.
    pub public_key: serde_json::Value,
    /// When the challenge in the options expires: five minutes after issue.
    pub expires_at: String,
}

/// What the web client sends to `POST /v1/passkeys`.
#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AddPasskey {
    /// The owner's name for the passkey: 1 to 120 characters, no control character.
    pub name: String,
    /// The result of `navigator.credentials.create()`, as its `toJSON()` gives it.
    pub credential: serde_json::Value,
}

/// One passkey of the caller.
#[derive(Debug, serde::Serialize, schemars::JsonSchema)]
pub struct PasskeySummary {
    /// The passkey, for its removal.
    pub passkey_id: Uuid,
    /// The owner's name for it.
    pub name: String,
    /// When it was added.
    pub created_at: String,
    /// When it last signed the owner in; `null` when it never did.
    pub last_used_at: Option<String>,
}

impl From<StoredPasskey> for PasskeySummary {
    fn from(stored: StoredPasskey) -> Self {
        Self {
            passkey_id: stored.passkey_id,
            name: stored.name,
            created_at: stored.created_at.to_string(),
            last_used_at: stored.last_used_at.map(|used| used.to_string()),
        }
    }
}

/// Every passkey of the caller, oldest first. A user has at most ten, so there are no pages.
#[derive(Debug, serde::Serialize, schemars::JsonSchema)]
pub struct PasskeyList {
    /// The passkeys.
    pub passkeys: Vec<PasskeySummary>,
}

/// The answer of `POST /v1/sessions/passkey/challenges`.
#[derive(Debug, serde::Serialize, schemars::JsonSchema)]
pub struct PasskeyChallenge {
    /// Send it back with the answer of the authenticator.
    pub challenge_id: Uuid,
    /// The argument of `PublicKeyCredential.parseRequestOptionsFromJSON`.
    pub public_key: serde_json::Value,
    /// When the challenge expires: five minutes after issue.
    pub expires_at: String,
}

/// What the browser sends to `POST /v1/sessions/passkey`.
#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OpenPasskeySession {
    /// The challenge that the authenticator answered.
    pub challenge_id: Uuid,
    /// The result of `navigator.credentials.get()`, as its `toJSON()` gives it.
    pub credential: serde_json::Value,
}

fn relying_party(state: &ApiState) -> Result<&RelyingParty, Response> {
    state
        .passkeys
        .as_deref()
        .ok_or_else(|| platform_http::reject(FailureKind::RouteNotFound))
}

/// Only a session of the web client adds a passkey: the authenticator binds it to that origin.
fn browser_only(principal: Principal) -> Result<(), Response> {
    if principal.kind == SessionKind::Browser {
        Ok(())
    } else {
        Err(platform_http::reject(FailureKind::Forbidden))
    }
}

/// The JSON body of a request, or the refusal of an unreadable one.
fn read<T: serde::de::DeserializeOwned>(body: &[u8]) -> Result<T, Response> {
    if body.len() > MAX_BODY {
        return Err(platform_http::reject(FailureKind::InvalidRequest));
    }
    serde_json::from_slice(body).map_err(|_| platform_http::reject(FailureKind::InvalidRequest))
}

/// The answer of an authenticator, or the refusal of something that is none.
fn answer_of<T: serde::de::DeserializeOwned>(credential: serde_json::Value) -> Result<T, Response> {
    serde_json::from_value(credential)
        .map_err(|_| platform_http::reject(FailureKind::InvalidRequest))
}

/// The response of a ceremony that did not start.
fn not_started(error: &CeremonyError) -> Response {
    if matches!(error, CeremonyError::TooMany) {
        return platform_http::reject(FailureKind::RateLimited);
    }
    tracing::error!(%error, "a passkey challenge could not be built");
    platform_http::reject(FailureKind::RequestTimeout)
}

fn no_store(mut response: Response) -> Response {
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// One audit event of `principal` about a passkey.
fn event(
    action: &'static str,
    outcome: AuditOutcome,
    principal: Principal,
    passkey_id: Uuid,
    correlation: &str,
) -> AuditEvent {
    AuditEvent {
        audit_event_id: Uuid::now_v7(),
        actor_user_id: Some(principal.user_id),
        actor_session_id: Some(principal.session_id),
        action,
        target_kind: "passkey",
        target_id: Some(passkey_id),
        outcome,
        correlation_id: correlation.to_owned(),
    }
}

/// `POST /v1/passkeys/registrations`: the options to create a passkey with.
///
/// It needs a recent sign-in. A passkey outlives the session that adds it, so whoever finds an open
/// browser must not be able to leave one behind.
pub async fn start(State(state): State<Arc<ApiState>>, principal: Principal) -> Response {
    let started = async {
        let party = relying_party(&state).map_err(Stopped::Refused)?;
        browser_only(principal).map_err(Stopped::Refused)?;
        let now = jiff::Timestamp::now();
        let pool = state.database.pool();
        let recent = session::find_session(pool, principal.session_id)
            .await?
            .is_some_and(|found| found.issued_at + passkey::RECENT_SIGN_IN > now);
        if !recent {
            return Err(Stopped::Refused(platform_http::reject(
                FailureKind::RecentSignInRequired,
            )));
        }
        let existing = passkey::credential_ids(pool, principal.user_id).await?;
        if existing.len() >= passkey::MAX_PASSKEYS {
            return Err(Stopped::Refused(platform_http::reject(
                FailureKind::PasskeyLimitReached,
            )));
        }
        let public_key = party
            .start_registration(principal.session_id, principal.user_id, existing, now)
            .map_err(|error| Stopped::Refused(not_started(&error)))?;
        Ok(PasskeyRegistrationStarted {
            public_key,
            expires_at: (now + passkey::CHALLENGE_TTL).to_string(),
        })
    }
    .await;
    match started {
        Ok(started) => no_store((StatusCode::CREATED, Json(started)).into_response()),
        Err(stopped) => stopped.response("start to add a passkey"),
    }
}

/// `POST /v1/passkeys`: store the passkey that the authenticator created.
pub async fn add(
    State(state): State<Arc<ApiState>>,
    principal: Principal,
    context: Option<axum::Extension<RequestContext>>,
    body: axum::body::Bytes,
) -> Response {
    let correlation = correlation_of(context);
    let added = async {
        let party = relying_party(&state).map_err(Stopped::Refused)?;
        browser_only(principal).map_err(Stopped::Refused)?;
        let request: AddPasskey = read(&body).map_err(Stopped::Refused)?;
        let name = request.name.trim();
        if name.is_empty() || name.chars().count() > MAX_NAME || name.chars().any(char::is_control)
        {
            return Err(Stopped::Refused(platform_http::reject(
                FailureKind::InvalidRequest,
            )));
        }
        let answer = answer_of(request.credential).map_err(Stopped::Refused)?;
        let now = jiff::Timestamp::now();
        let created = party
            .finish_registration(principal.session_id, &answer, now)
            .map_err(|refused| {
                tracing::info!(%refused, "a passkey was not added");
                Stopped::Refused(platform_http::reject(FailureKind::InvalidRequest))
            })?;
        let mut transaction = state.database.pool().begin().await?;
        let stored = passkey::add(&mut transaction, principal.user_id, name, &created, now).await?;
        // The authenticator got the list of the stored credentials, so the usual reason is another
        // session that added the tenth passkey in the meantime.
        let Some(stored) = stored else {
            return Err(Stopped::Refused(platform_http::reject(
                FailureKind::PasskeyLimitReached,
            )));
        };
        let event = event(
            "passkey.add",
            AuditOutcome::Allowed,
            principal,
            stored.passkey_id,
            &correlation,
        );
        audit::record(&mut *transaction, &event, now).await?;
        transaction.commit().await?;
        Ok(PasskeySummary::from(stored))
    }
    .await;
    match added {
        Ok(added) => (StatusCode::CREATED, Json(added)).into_response(),
        Err(stopped) => stopped.response("add a passkey"),
    }
}

/// `GET /v1/passkeys`.
pub async fn list(State(state): State<Arc<ApiState>>, principal: Principal) -> Response {
    if let Err(refusal) = relying_party(&state) {
        return refusal;
    }
    match passkey::list(state.database.pool(), principal.user_id).await {
        Ok(stored) => Json(PasskeyList {
            passkeys: stored.into_iter().map(PasskeySummary::from).collect(),
        })
        .into_response(),
        Err(error) => Stopped::from(error).response("list passkeys"),
    }
}

/// `DELETE /v1/passkeys/{passkey_id}`.
///
/// It needs no recent sign-in: a person who lost a device must be able to act at once, and the code
/// from the bot stays as the way in. A passkey of somebody else and an unknown one are the same 404,
/// and the first one leaves a denied event.
pub async fn remove(
    State(state): State<Arc<ApiState>>,
    principal: Principal,
    context: Option<axum::Extension<RequestContext>>,
    Path(passkey_id): Path<Uuid>,
) -> Response {
    let correlation = correlation_of(context);
    let removed = async {
        relying_party(&state).map_err(Stopped::Refused)?;
        let now = jiff::Timestamp::now();
        let mut transaction = state.database.pool().begin().await?;
        let removed = passkey::remove(&mut *transaction, principal.user_id, passkey_id).await?;
        if !removed
            && passkey::owner(&mut *transaction, passkey_id)
                .await?
                .is_none()
        {
            return Err(Stopped::Refused(platform_http::reject(
                FailureKind::NotFound,
            )));
        }
        let outcome = if removed {
            AuditOutcome::Allowed
        } else {
            AuditOutcome::Denied
        };
        let event = event(
            "passkey.remove",
            outcome,
            principal,
            passkey_id,
            &correlation,
        );
        audit::record(&mut *transaction, &event, now).await?;
        transaction.commit().await?;
        Ok(removed)
    }
    .await;
    match removed {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => platform_http::reject(FailureKind::NotFound),
        Err(stopped) => stopped.response("remove a passkey"),
    }
}

/// `POST /v1/sessions/passkey/challenges`: a challenge for a browser that is not signed in.
pub async fn challenge(State(state): State<Arc<ApiState>>, headers: HeaderMap) -> Response {
    let party = match relying_party(&state).and_then(|party| {
        same_origin(&state, &headers)?;
        Ok(party)
    }) {
        Ok(party) => party,
        Err(refusal) => return refusal,
    };
    let now = jiff::Timestamp::now();
    if !state.passkey_challenge_limit.admit(Uuid::nil(), now) {
        return platform_http::reject(FailureKind::RateLimited);
    }
    match party.start_sign_in(now) {
        Ok((challenge_id, public_key)) => no_store(
            (
                StatusCode::CREATED,
                Json(PasskeyChallenge {
                    challenge_id,
                    public_key,
                    expires_at: (now + passkey::CHALLENGE_TTL).to_string(),
                }),
            )
                .into_response(),
        ),
        Err(error) => not_started(&error),
    }
}

/// `POST /v1/sessions/passkey`: open a browser session with a passkey. Every answer of an
/// authenticator that signs nobody in gets one refusal and leaves a denied event.
pub async fn sign_in(
    State(state): State<Arc<ApiState>>,
    context: Option<axum::Extension<RequestContext>>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    const ACTION: &str = "session.open_passkey";
    let now = jiff::Timestamp::now();
    let correlation = correlation_of(context);
    let opened = async {
        let party = relying_party(&state).map_err(Stopped::Refused)?;
        same_origin(&state, &headers).map_err(Stopped::Refused)?;
        if !state.sign_in_limit.admit(Uuid::nil(), now) {
            return Err(Stopped::Refused(platform_http::reject(
                FailureKind::RateLimited,
            )));
        }
        let request: OpenPasskeySession = read(&body).map_err(Stopped::Refused)?;
        let answer = answer_of(request.credential).map_err(Stopped::Refused)?;
        let mut transaction = state.database.pool().begin().await?;
        let finished = party
            .finish_sign_in(&mut transaction, request.challenge_id, &answer, now)
            .await?;
        let user_id = match finished {
            Ok(Some(user_id)) => user_id,
            refused => {
                if let Err(refused) = refused {
                    tracing::info!(%refused, "a passkey sign-in was refused");
                }
                let event =
                    browser_sessions::event(ACTION, AuditOutcome::Denied, None, None, &correlation);
                audit::record(&mut *transaction, &event, now).await?;
                transaction.commit().await?;
                return Err(Stopped::Refused(platform_http::reject(
                    FailureKind::Unauthenticated,
                )));
            }
        };
        let opened = browser_sessions::open_in(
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
        Ok((session, credential)) => {
            browser_sessions::answer(StatusCode::CREATED, &session, &credential, now)
        }
        Err(stopped) => stopped.response("sign in with a passkey"),
    }
}
