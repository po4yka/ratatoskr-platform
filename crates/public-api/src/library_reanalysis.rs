//! A user asks for a new analysis of an item (`docs/specs/library-deletion.md`).
//!
//! Knowledge makes it from the text that it has, and reports the end on the bus. One source has one
//! open repeat, so a second request gets the operation of the first.

use std::sync::Arc;

use axum::body::Body;
use axum::extract::rejection::{PathRejection, QueryRejection};
use axum::extract::{Extension, Path, Query, State};
use axum::response::Response;
use http::header::CONTENT_TYPE;
use http::{HeaderMap, StatusCode};
use platform_core::FailureKind;
use ratatoskr_operation_contracts::OperationStatus;
use uuid::Uuid;

use crate::captures::{accepted, idempotency_key};
use crate::intake::{Intake, Minted, mint};
use crate::library::KnowledgeClient;
use crate::library_reader::{AnalysisParams, LibraryAnalysis};
use crate::{ApiState, Principal};

const LEDGER_ROUTE: &str = "/v1/library/items/reanalysis";
const KIND: &str = "library.item.reanalyze";
const REPORTER: &str = "ratatoskr-knowledge";

/// [`KIND`], for the mark of an operation that the bot follows.
pub(crate) const REANALYSIS_KIND: &str = KIND;

/// The operation that ends with the new analysis.
#[derive(serde::Deserialize)]
struct Taken {
    operation_id: Uuid,
}

/// `POST /v1/library/items/{analysis_id}/reanalysis`.
pub async fn reanalyze(
    State(state): State<Arc<ApiState>>,
    principal: Principal,
    path: Result<Path<Uuid>, PathRejection>,
    params: Result<Query<AnalysisParams>, QueryRejection>,
    headers: HeaderMap,
    context: Option<Extension<platform_http::RequestContext>>,
) -> Response {
    let (Ok(Path(analysis_id)), Ok(_)) = (path, params) else {
        return platform_http::reject(FailureKind::InvalidRequest);
    };
    let key = match idempotency_key(&headers) {
        Ok(key) => key,
        Err(kind) => return platform_http::reject(kind),
    };
    let fingerprint = analysis_id.to_string();
    let correlation = crate::correlation_of(context);
    let intake = Intake {
        route: LEDGER_ROUTE,
        kind: KIND,
        audit_action: KIND,
        key: &key,
        fingerprint: fingerprint.as_bytes(),
        correlation: &correlation,
        reporter: Some(REPORTER),
    };
    match repeat(&state, principal, &intake, analysis_id).await {
        Ok(operation_id) => accepted(operation_id),
        Err(kind) => platform_http::reject(kind),
    }
}

async fn repeat(
    state: &ApiState,
    principal: Principal,
    intake: &Intake<'_>,
    analysis_id: Uuid,
) -> Result<Uuid, FailureKind> {
    // Before anything is stored: most refusals are an analysis that is gone.
    let client = KnowledgeClient::new(state);
    let path = format!("/internal/analyses/{analysis_id}");
    let _: LibraryAnalysis = client.read(principal.user_id, &path, None).await?;
    let operation_id = match mint(state, principal, intake).await? {
        Minted::Fresh(operation_id) => operation_id,
        // Knowledge can have missed the first request. It starts nothing for an operation that it knows.
        Minted::Replayed(operation_id) => {
            if !is_waiting(state, operation_id).await? {
                return Ok(operation_id);
            }
            operation_id
        }
    };
    let taken = match hand_over(&client, principal.user_id, analysis_id, operation_id).await {
        Ok(taken) => taken,
        // Knowledge can have taken it, so the operation stays, and the same key asks again.
        Err(kind @ (FailureKind::UpstreamTimeout | FailureKind::UpstreamInvalidResponse)) => {
            return Err(kind);
        }
        Err(kind) => {
            withdraw(state, operation_id, None).await?;
            return Err(kind);
        }
    };
    if taken == operation_id || withdraw(state, operation_id, Some(taken)).await? {
        return Ok(taken);
    }
    tracing::warn!("knowledge repeats an analysis for an operation that does not exist here");
    Err(FailureKind::UpstreamInvalidResponse)
}

/// Whether no service has said anything about the operation.
async fn is_waiting(state: &ApiState, operation_id: Uuid) -> Result<bool, FailureKind> {
    platform_operations::find(state.database.pool(), operation_id)
        .await
        .map(|found| found.is_some_and(|found| found.status == OperationStatus::Accepted))
        .map_err(|error| failed(&error))
}

async fn withdraw(
    state: &ApiState,
    operation_id: Uuid,
    instead: Option<Uuid>,
) -> Result<bool, FailureKind> {
    platform_operations::withdraw(state.database.pool(), operation_id, instead)
        .await
        .map_err(|error| failed(&error))
}

fn failed(error: &platform_operations::OperationError) -> FailureKind {
    tracing::error!(%error, "the operation of a new analysis could not be read or withdrawn");
    FailureKind::RequestTimeout
}

/// Ask Knowledge for the repeat. The answer names the operation that ends with it.
async fn hand_over(
    client: &KnowledgeClient<'_>,
    user_id: Uuid,
    analysis_id: Uuid,
    operation_id: Uuid,
) -> Result<Uuid, FailureKind> {
    let url = client.url("/internal/library/reanalyses")?;
    let body = serde_json::json!({
        "tenant": format!("user:{user_id}"),
        "analysis_id": analysis_id,
        "operation_id": operation_id,
    });
    let request = hyper::Request::post(url.as_str())
        .header(CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .map_err(|_| FailureKind::UpstreamUnavailable)?;
    let known = [
        (StatusCode::NOT_FOUND, FailureKind::NotFound),
        (
            StatusCode::SERVICE_UNAVAILABLE,
            FailureKind::UpstreamUnavailable,
        ),
    ];
    let taken: Taken = client.execute(request, &known).await?;
    Ok(taken.operation_id)
}
