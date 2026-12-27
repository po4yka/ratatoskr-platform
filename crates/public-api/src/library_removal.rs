//! A user deletes an item of the library (`docs/specs/library-deletion.md`).
//!
//! The routes store the deletion and answer at once. [`run_next`] carries it out: Knowledge has the
//! analyses, and the Extractor has the page or the file of an article. Edge does not say here what an
//! item was: no log line names a source.

use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::body::Body;
use axum::extract::rejection::{PathRejection, QueryRejection};
use axum::extract::{Extension, Path, Query, State};
use axum::response::{IntoResponse as _, Response};
use axum::routing::{delete, get, post};
use http::header::CONTENT_TYPE;
use http::{HeaderMap, StatusCode};
use platform_core::FailureKind;
use platform_idempotency::Digest;
use platform_operations::library_deletions::{self, CapturedItem, Eraser, Family, Item};
use uuid::Uuid;

use crate::captures::{accepted, idempotency_key};
use crate::intake::{Companion, Intake, Minted, admit};
use crate::library::{KnowledgeClient, no_store};
use crate::library_reader::{AnalysisParams, LibraryAnalysis};
use crate::operations::{decode_cursor, encode_cursor};
use crate::{ApiState, Endpoint, Principal, library_reanalysis, library_removal_docs as docs};
use crate::{library_return, operations};

/// The route of both deletions in the ledger. They mint one kind, so a key works on one of them.
const LEDGER_ROUTE: &str = "/v1/library/items";
/// The Extractor waits up to 2 seconds for the runs in progress.
const CALL_TIMEOUT: Duration = Duration::from_secs(10);
/// More than any answer about a deletion has.
const MAX_ANSWER_BYTES: usize = 16 * 1024;

const DEFAULT_PAGE: i64 = 50;
const MAX_PAGE: i64 = 100;

/// A capture of the caller whose item left the library.
#[derive(Debug, serde::Serialize, schemars::JsonSchema)]
pub struct LibraryRemoval {
    /// The operation of the capture.
    pub operation_id: Uuid,
    /// When the item left the library.
    pub removed_at: ratatoskr_identifiers::WireTimestamp,
}

/// One page of the captures whose item left the library, in the order in which the items left.
#[derive(Debug, serde::Serialize, schemars::JsonSchema)]
pub struct LibraryRemovalPage {
    /// The captures, empty when none came after the cursor.
    pub items: Vec<LibraryRemoval>,
    /// The place after the last entry, or the cursor of the request when the page is empty. It asks for
    /// what comes later, also on another day. Null before the first removal.
    pub next_cursor: Option<String>,
}

/// Where a page of the removals begins.
#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RemovalParams {
    cursor: Option<String>,
    limit: Option<i64>,
}

/// The routes with which a user deletes an item, brings a source back and asks for a new analysis.
pub(crate) fn endpoints() -> Vec<Endpoint> {
    vec![
        Endpoint {
            doc: docs::DELETE_ITEM_DOC,
            handler: delete(delete_item),
        },
        Endpoint {
            doc: docs::DELETE_CAPTURE_DOC,
            handler: delete(delete_capture),
        },
        Endpoint {
            doc: docs::REMOVALS_DOC,
            handler: get(removals),
        },
        Endpoint {
            doc: docs::REANALYSIS_DOC,
            handler: post(library_reanalysis::reanalyze),
        },
        Endpoint {
            doc: docs::RETURN_DOC,
            handler: post(library_return::bring_back),
        },
    ]
}

/// The payload types of these routes.
pub(crate) fn register(generator: &mut schemars::SchemaGenerator) {
    generator.subschema_for::<LibraryRemovalPage>();
    generator.subschema_for::<library_return::LibrarySourceReturn>();
    generator.subschema_for::<operations::OperationView>();
}

/// `DELETE /v1/library/items/{analysis_id}`.
pub async fn delete_item(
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
    let read = async {
        let path = format!("/internal/analyses/{analysis_id}");
        let analysis: LibraryAnalysis = KnowledgeClient::new(&state)
            .read(principal.user_id, &path, None)
            .await?;
        // A family that this version does not know can have files that nobody would erase.
        Family::parse(&analysis.family)
            .zip(analysis.document_id.parse().ok())
            .ok_or(FailureKind::UpstreamInvalidResponse)
    };
    let request = format!("item:{analysis_id}");
    remove(&state, principal, &headers, context, &request, read).await
}

/// `DELETE /v1/library/captures/{operation_id}`.
pub async fn delete_capture(
    State(state): State<Arc<ApiState>>,
    principal: Principal,
    path: Result<Path<Uuid>, PathRejection>,
    params: Result<Query<AnalysisParams>, QueryRejection>,
    headers: HeaderMap,
    context: Option<Extension<platform_http::RequestContext>>,
) -> Response {
    let (Ok(Path(operation_id)), Ok(_)) = (path, params) else {
        return platform_http::reject(FailureKind::InvalidRequest);
    };
    let read = async {
        let pool = state.database.pool();
        match library_deletions::captured_item(pool, principal.user_id, operation_id).await {
            Ok(CapturedItem::Source(family, source_id)) => Ok((family, source_id)),
            Ok(CapturedItem::Running) => Err(FailureKind::LibraryCaptureRunning),
            Ok(CapturedItem::Nothing) => Err(FailureKind::NotFound),
            Err(error) => {
                tracing::error!(%error, "the item of a capture could not be read");
                Err(FailureKind::RequestTimeout)
            }
        }
    };
    let request = format!("capture:{operation_id}");
    remove(&state, principal, &headers, context, &request, read).await
}

/// Accept the deletion of the source that `source` finds. `request` tells the requests of one key apart.
async fn remove(
    state: &ApiState,
    principal: Principal,
    headers: &HeaderMap,
    context: Option<Extension<platform_http::RequestContext>>,
    request: &str,
    source: impl Future<Output = Result<(Family, Uuid), FailureKind>>,
) -> Response {
    let deleted = async {
        let key = idempotency_key(headers)?;
        // After the first request the source is gone, so its answer must not depend on it.
        let replayed = platform_idempotency::replayed(
            state.database.pool(),
            principal.user_id,
            LEDGER_ROUTE,
            library_deletions::KIND,
            Digest::of_key(&key),
            Digest::of_body(request.as_bytes()),
            jiff::Timestamp::now(),
        )
        .await
        .map_err(|error| {
            tracing::error!(%error, "the idempotency key could not be read");
            FailureKind::RequestTimeout
        })?;
        if let Some(operation_id) = replayed {
            return Ok(operation_id);
        }
        let (family, source_id) = source.await?;
        if family == Family::Article && state.feed_reader.is_none() {
            tracing::warn!("no address of the extractor is configured, so no article is deleted");
            return Err(FailureKind::UpstreamUnavailable);
        }
        let correlation = crate::correlation_of(context);
        let intake = Intake {
            route: LEDGER_ROUTE,
            kind: library_deletions::KIND,
            audit_action: library_deletions::KIND,
            key: &key,
            fingerprint: request.as_bytes(),
            correlation: &correlation,
            reporter: None,
        };
        let deletion = Companion::LibraryDeletion(family, source_id);
        let minted = admit(state, principal, &intake, Some(deletion), |_, _| Ok(None)).await?;
        state.library_work.notify_one();
        let (Minted::Fresh(operation_id) | Minted::Replayed(operation_id)) = minted;
        Ok(operation_id)
    };
    match deleted.await {
        Ok(operation_id) => accepted(operation_id),
        Err(kind) => platform_http::reject(kind),
    }
}

/// `GET /v1/library/removals`.
pub async fn removals(
    State(state): State<Arc<ApiState>>,
    principal: Principal,
    params: Result<Query<RemovalParams>, QueryRejection>,
) -> Response {
    let Ok(Query(RemovalParams { cursor, limit })) = params else {
        return platform_http::reject(FailureKind::InvalidRequest);
    };
    let limit = limit.unwrap_or(DEFAULT_PAGE);
    let after = cursor.as_deref().map(decode_cursor);
    if !(1..=MAX_PAGE).contains(&limit) || after == Some(None) {
        return platform_http::reject(FailureKind::InvalidRequest);
    }
    let pool = state.database.pool();
    let page = library_deletions::removals(pool, principal.user_id, after.flatten(), limit).await;
    match page {
        Ok(page) => no_store(
            Json(LibraryRemovalPage {
                next_cursor: page
                    .last()
                    .map(|last| encode_cursor(last.removed_at, last.operation_id))
                    .or(cursor),
                items: page
                    .iter()
                    .map(|removed| LibraryRemoval {
                        operation_id: removed.operation_id,
                        removed_at: ratatoskr_identifiers::WireTimestamp::from_jiff(
                            removed.removed_at,
                        ),
                    })
                    .collect(),
            })
            .into_response(),
        ),
        Err(error) => {
            tracing::error!(%error, "the removals could not be read");
            platform_http::reject(FailureKind::RequestTimeout)
        }
    }
}

/// Carry out one step of the deletion that is due, or else ask again for a return. `false` when neither is.
///
/// # Errors
///
/// [`platform_operations::OperationError`] if a row cannot be read or written.
pub async fn run_next(state: &ApiState) -> Result<bool, platform_operations::OperationError> {
    let now = jiff::Timestamp::now();
    if library_deletions::run_next(state.database.pool(), &Services(state), now).await? {
        return Ok(true);
    }
    library_return::run_next(state).await
}

/// Knowledge and the Extractor.
struct Services<'a>(&'a ApiState);

#[derive(serde::Deserialize)]
struct Answer {
    state: String,
}

/// Whether an answer says that nothing is left.
fn is_gone(
    dependency: &'static str,
    answer: Option<(StatusCode, Option<axum::body::Bytes>)>,
    gone: &[&str],
) -> bool {
    let status = answer.as_ref().map(|(status, _)| status.as_u16());
    let state = answer
        .filter(|(status, _)| *status == StatusCode::OK)
        .and_then(|(_, body)| serde_json::from_slice::<Answer>(&body?).ok())
        .map(|answer| answer.state);
    let is_gone = state.as_deref().is_some_and(|state| gone.contains(&state));
    // The Extractor answers `pending` in ordinary work.
    if !is_gone && state.as_deref() != Some("pending") {
        tracing::warn!(dependency, status, "an item could not be deleted yet");
    }
    is_gone
}

impl Eraser for Services<'_> {
    async fn remove_analyses(&self, item: &Item) -> bool {
        let answer = ask(
            self.0,
            "knowledge",
            "/internal/library/removals",
            &serde_json::json!({
                "tenant": format!("user:{}", item.owner),
                "family": item.family.as_str(),
                "source_id": item.source_id,
                "requested_at": item.requested_at.to_string(),
            }),
            CALL_TIMEOUT,
        )
        .await;
        is_gone("knowledge", answer, &["removed", "kept"])
    }

    async fn erase_files(&self, item: &Item) -> bool {
        let Some(extractor) = &self.0.feed_reader else {
            tracing::warn!("no address of the extractor is configured, so a deletion waits");
            return false;
        };
        let answer = extractor.remove_document(item, CALL_TIMEOUT).await;
        is_gone("extractor", answer, &["removed"])
    }
}

/// Send `body` to a fixed path of a service of the route table. `None` when the service is not
/// configured or no answer came within `limit`.
pub(crate) async fn ask(
    state: &ApiState,
    service: &str,
    path: &str,
    body: &serde_json::Value,
    limit: Duration,
) -> Option<(StatusCode, Option<axum::body::Bytes>)> {
    let listener = state.gateway.service_listener(service)?;
    let request = hyper::Request::post(format!("http://{listener}{path}"))
        .header(CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .ok()?;
    state
        .gateway
        .exchange(request, limit, MAX_ANSWER_BYTES)
        .await
}
