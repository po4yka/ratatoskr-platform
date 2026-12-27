//! A user brings back a source that was deleted from the library (`docs/specs/library-deletion.md`).
//!
//! Knowledge ends the block first. Then the service that owns the source states it again, so that the
//! item appears without a change of the source. The contract of that route is the same in each service.

use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::extract::rejection::{PathRejection, QueryRejection};
use axum::extract::{Path, Query, State};
use axum::response::{IntoResponse as _, Response};
use futures_util::future::join_all;
use http::StatusCode;
use http::header::CONTENT_TYPE;
use platform_core::FailureKind;
use platform_operations::library_deletions::{Family, Item};
use platform_operations::{OperationError, library_returns};
use uuid::Uuid;

use crate::library::{KnowledgeClient, no_store};
use crate::library_reader::{AnalysisParams, SourceFamily};
use crate::library_removal::ask;
use crate::{ApiState, Principal};

/// The services of one family are asked at the same time, so this is the time of all of them.
const CALL_TIMEOUT: Duration = Duration::from_secs(5);

/// What the service of the source said about it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReturnState {
    /// The service stated the source again. It is analysed and appears in the library.
    Requested,
    /// The service has the source and does not hand it over now: a repository that is not tracked, a note
    /// that is excluded, a post or a conversation without text. The user can change that there.
    NotAvailable,
    /// The service does not have the source any more.
    SourceGone,
    /// The service does not answer now. It is asked again for a day, and the item appears after its answer.
    Waiting,
    /// The service cannot be asked in this version. The source appears when its content changes.
    WhenChanged,
}

/// The answer after a source may come back.
#[derive(Debug, serde::Serialize, schemars::JsonSchema)]
pub struct LibrarySourceReturn {
    /// When the item appears.
    pub state: ReturnState,
}

#[derive(serde::Deserialize)]
struct Returned {}

/// `POST /v1/library/sources/{family}/{source_id}/return`.
pub async fn bring_back(
    State(state): State<Arc<ApiState>>,
    principal: Principal,
    path: Result<Path<(SourceFamily, Uuid)>, PathRejection>,
    params: Result<Query<AnalysisParams>, QueryRejection>,
) -> Response {
    let (Ok(Path((family, source_id))), Ok(_)) = (path, params) else {
        return platform_http::reject(FailureKind::InvalidRequest);
    };
    let returned = async {
        end_block(&state, principal.user_id, family, source_id).await?;
        let item = Item {
            owner: principal.user_id,
            family: Family::parse(family.as_str()).ok_or(FailureKind::InvalidRequest)?,
            source_id,
            requested_at: jiff::Timestamp::now(),
        };
        // The row comes first, so a stop of Edge loses no return.
        let pool = state.database.pool();
        stored(library_returns::record(pool, &item).await)?;
        let Some(answer) = restate(&state, &item).await else {
            return Ok(ReturnState::Waiting);
        };
        stored(library_returns::forget(pool, &item).await)?;
        Ok(answer)
    };
    match returned.await {
        Ok(state) => no_store(Json(LibrarySourceReturn { state }).into_response()),
        Err(kind) => platform_http::reject(kind),
    }
}

fn stored(outcome: Result<(), OperationError>) -> Result<(), FailureKind> {
    outcome.map_err(|error| {
        tracing::error!(%error, "a return to the library could not be stored");
        FailureKind::RequestTimeout
    })
}

/// Ask again for the return that is due. `false` when none is.
pub(crate) async fn run_next(state: &ApiState) -> Result<bool, OperationError> {
    let pool = state.database.pool();
    let Some(item) = library_returns::claim(pool, jiff::Timestamp::now()).await? else {
        return Ok(false);
    };
    if restate(state, &item).await.is_some() {
        library_returns::forget(pool, &item).await?;
    }
    Ok(true)
}

/// Let Knowledge take the source again. The same request again changes nothing.
async fn end_block(
    state: &ApiState,
    user_id: Uuid,
    family: SourceFamily,
    source_id: Uuid,
) -> Result<(), FailureKind> {
    let client = KnowledgeClient::new(state);
    let url = client.url("/internal/library/returns")?;
    let body = serde_json::json!({
        "tenant": format!("user:{user_id}"),
        "family": family.as_str(),
        "source_id": source_id,
    });
    let request = hyper::Request::post(url.as_str())
        .header(CONTENT_TYPE, "application/json")
        .body(body.to_string().into())
        .map_err(|_| FailureKind::UpstreamUnavailable)?;
    let known = [
        (StatusCode::NOT_FOUND, FailureKind::NotFound),
        (
            StatusCode::SERVICE_UNAVAILABLE,
            FailureKind::UpstreamUnavailable,
        ),
    ];
    let _: Returned = client.execute(request, &known).await?;
    Ok(())
}

/// The services that can own a source of `family`. The id does not say which one of several it is.
const fn owners(family: Family) -> &'static [&'static str] {
    match family {
        Family::Article => &[],
        Family::Repository => &["github"],
        Family::Social => &["x", "instagram", "threads"],
        Family::AiArchiveConversation | Family::AiArchiveProject => &["chatgpt", "claude"],
        Family::Note => &["notes"],
    }
}

/// Ask the owner of the source to state it again. `None` when the request must be made again.
async fn restate(state: &ApiState, item: &Item) -> Option<ReturnState> {
    let body = serde_json::json!({
        "owner": item.owner,
        "family": item.family.as_str(),
        "source_id": item.source_id,
    });
    let answers = join_all(owners(item.family).iter().map(|service| {
        let body = &body;
        async move {
            if state.gateway.service_listener(service).is_none() {
                return Some(ReturnState::WhenChanged);
            }
            let path = "/internal/library/restatements";
            match ask(state, service, path, body, CALL_TIMEOUT).await {
                Some((status, body)) => read_answer(service, status, body.as_deref()),
                None => None,
            }
        }
    }))
    .await;
    // The owner has the last word. Without one, a service that did not answer can be the owner, and so
    // can one that cannot be asked.
    let said = |state| answers.contains(&Some(state));
    [ReturnState::Requested, ReturnState::NotAvailable]
        .into_iter()
        .find(|state| said(*state))
        .or_else(|| {
            if answers.contains(&None) {
                None
            } else if said(ReturnState::WhenChanged) {
                Some(ReturnState::WhenChanged)
            } else {
                Some(ReturnState::SourceGone)
            }
        })
}

#[derive(Default, serde::Deserialize)]
struct Said {
    state: Option<String>,
    code: Option<String>,
}

/// What one service said, `None` when it must be asked again.
fn read_answer(service: &str, status: StatusCode, body: Option<&[u8]>) -> Option<ReturnState> {
    let said: Said = body
        .and_then(|body| serde_json::from_slice(body).ok())
        .unwrap_or_default();
    // The code of the shared envelope starts with the name of the service.
    let is_unknown = said
        .code
        .is_some_and(|code| code.ends_with(".library.source_not_found"));
    match (status, said.state.as_deref()) {
        (StatusCode::OK, Some("stated")) => Some(ReturnState::Requested),
        (StatusCode::OK, Some("unavailable")) => Some(ReturnState::NotAvailable),
        (StatusCode::NOT_FOUND, _) if is_unknown => Some(ReturnState::SourceGone),
        // An older version of the service has no such route.
        (StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED, _) => {
            Some(ReturnState::WhenChanged)
        }
        _ => {
            tracing::warn!(
                service,
                status = status.as_u16(),
                "a service did not state a source again"
            );
            (!status.is_server_error()).then_some(ReturnState::WhenChanged)
        }
    }
}
