//! Uploading the Data Export of a social account (`docs/specs/social-export-acceptance.md`).
//!
//! The user downloads the export from the provider and sends it here. It takes the path of an AI
//! archive ([`crate::archives`]) to the service that keeps the posts of that provider.

mod docs;

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::response::Response;
use http::HeaderMap;
use uuid::Uuid;

use crate::archives::family::Family;
use crate::archives::{self, Session};
use crate::{ApiState, Principal};

pub use docs::{CHUNK_DOC, FINALIZE_DOC, OPEN_DOC, PREPARE_DOC, STATUS_DOC};

const FAMILY: Family = Family::SocialExport;

/// `POST /v1/social-exports/{provider}`.
pub async fn prepare(
    State(state): State<Arc<ApiState>>,
    Path(provider): Path<String>,
    principal: Principal,
    headers: HeaderMap,
    context: Option<axum::Extension<platform_http::RequestContext>>,
    body: Bytes,
) -> Response {
    let correlation = crate::correlation_of(context);
    archives::prepare_archive(
        FAMILY,
        &state,
        provider,
        principal,
        &headers,
        correlation,
        body,
    )
    .await
}

/// `POST /v1/social-exports/{provider}/{operation_id}/uploads`.
pub async fn open(
    State(state): State<Arc<ApiState>>,
    Path((provider, operation_id)): Path<(String, Uuid)>,
    principal: Principal,
    body: Bytes,
) -> Response {
    archives::open_archive(FAMILY, &state, &provider, operation_id, principal, &body).await
}

const fn session<'a>(provider: &'a str, operation_id: Uuid, token: &'a str) -> Session<'a> {
    Session {
        family: FAMILY,
        provider,
        operation_id,
        token,
    }
}

/// `PUT /v1/social-exports/{provider}/{operation_id}/uploads/{token}/chunks/{index}`.
pub async fn put_chunk(
    State(state): State<Arc<ApiState>>,
    Path((provider, operation_id, token, index)): Path<(String, Uuid, String, u32)>,
    principal: Principal,
    body: Bytes,
) -> Response {
    let at = session(&provider, operation_id, &token);
    archives::store_archive_chunk(&state, at, principal, index, &body).await
}

/// `GET /v1/social-exports/{provider}/{operation_id}/uploads/{token}/status`.
pub async fn status(
    State(state): State<Arc<ApiState>>,
    Path((provider, operation_id, token)): Path<(String, Uuid, String)>,
    principal: Principal,
) -> Response {
    let at = session(&provider, operation_id, &token);
    archives::archive_status(&state, at, principal).await
}

/// `POST /v1/social-exports/{provider}/{operation_id}/uploads/{token}/finalize`.
pub async fn finalize(
    State(state): State<Arc<ApiState>>,
    Path((provider, operation_id, token)): Path<(String, Uuid, String)>,
    principal: Principal,
    context: Option<axum::Extension<platform_http::RequestContext>>,
    body: Bytes,
) -> Response {
    let at = session(&provider, operation_id, &token);
    archives::finalize(state, at, principal, crate::correlation_of(context), &body).await
}
