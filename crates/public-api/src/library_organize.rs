//! The tags and the collections of the caller.
//!
//! Knowledge owns them. Edge derives the tenant from the principal, so a tag, a collection or an
//! analysis of another user is absent for the caller. No route here changes an analysis.

use std::sync::Arc;

use axum::Json;
use axum::extract::rejection::{JsonRejection, PathRejection, QueryRejection};
use axum::extract::{Path, Query, State};
use axum::response::{IntoResponse as _, Response};
use http::StatusCode;
use platform_core::FailureKind;
use serde::de::IgnoredAny;
use serde_json::json;
use uuid::Uuid;

use crate::library::{
    DEFAULT_LIMIT, KnowledgeClient, MAX_LIMIT, MAX_TITLE_CHARS, ReadState, no_store, truncate,
};
use crate::{ApiState, Principal};

/// The largest name of a tag, in Unicode scalar values.
const MAX_TAG_CHARS: usize = 128;
/// The largest name of a collection, in Unicode scalar values.
const MAX_COLLECTION_CHARS: usize = 256;

type Params = Result<Query<PageParams>, QueryRejection>;
type Id = Result<Path<Uuid>, PathRejection>;
type Pair = Result<Path<(Uuid, Uuid)>, PathRejection>;
type Named = Result<Json<LibraryName>, JsonRejection>;

/// The bounds of a page.
#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PageParams {
    limit: Option<u32>,
    offset: Option<u64>,
}

/// The name of a tag or a collection.
#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LibraryName {
    /// Not empty after trimming, without U+0000. A tag has at most 128 characters, a collection 256.
    pub name: String,
}

/// The place of an analysis in a collection.
#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PlaceCollectionItem {
    /// Zero-based position. Without it, a new item goes to the end and an item that is in the
    /// collection stays where it is.
    pub position: Option<u32>,
}

/// One tag of an analysis, and the answer to a new tag.
#[derive(Debug, serde::Deserialize, serde::Serialize, schemars::JsonSchema)]
pub struct LibraryTag {
    /// The identity of the tag.
    pub tag_id: Uuid,
    /// The name as the user wrote it, trimmed.
    pub name: String,
}

/// One tag in the list of the caller.
#[derive(Debug, serde::Deserialize, serde::Serialize, schemars::JsonSchema)]
pub struct LibraryTagSummary {
    /// The identity of the tag.
    pub tag_id: Uuid,
    /// The name as the user wrote it.
    pub name: String,
    /// The number of items that a search with this tag returns.
    pub item_count: u64,
}

/// The answer to a new collection.
#[derive(Debug, serde::Serialize, schemars::JsonSchema)]
pub struct LibraryCollection {
    /// The identity of the collection.
    pub collection_id: Uuid,
    /// The name, trimmed.
    pub name: String,
}

/// One collection in the list of the caller.
#[derive(Debug, serde::Deserialize, serde::Serialize, schemars::JsonSchema)]
pub struct LibraryCollectionSummary {
    /// The identity of the collection.
    pub collection_id: Uuid,
    /// The name as the user wrote it.
    pub name: String,
    /// The number of its items.
    pub item_count: u64,
    /// When its name or its items last changed.
    pub updated_at: ratatoskr_identifiers::WireTimestamp,
}

/// One item of a collection.
#[derive(Debug, serde::Deserialize, serde::Serialize, schemars::JsonSchema)]
pub struct LibraryCollectionItem {
    /// Zero-based position.
    pub position: u32,
    /// The analysis, or null for an item that names a source without one. No public route adds or
    /// removes such an item.
    pub analysis_id: Option<Uuid>,
    /// Opaque identity of the document.
    pub document_id: String,
    /// A bounded display title.
    pub title: Option<String>,
    /// The read state of the analysis, null when there is no analysis.
    pub read_state: Option<ReadState>,
}

/// A bounded page of tags, by name.
#[derive(Debug, serde::Serialize, schemars::JsonSchema)]
pub struct LibraryTagPage {
    /// The tags of this page.
    pub items: Vec<LibraryTagSummary>,
    /// Applied page size.
    pub limit: u32,
    /// Applied zero-based offset.
    pub offset: u64,
    /// Whether at least one later tag exists.
    pub has_more: bool,
}

/// A bounded page of collections, the last changed first.
#[derive(Debug, serde::Serialize, schemars::JsonSchema)]
pub struct LibraryCollectionPage {
    /// The collections of this page.
    pub items: Vec<LibraryCollectionSummary>,
    /// Applied page size.
    pub limit: u32,
    /// Applied zero-based offset.
    pub offset: u64,
    /// Whether at least one later collection exists.
    pub has_more: bool,
}

/// A bounded page of one collection, by position.
#[derive(Debug, serde::Serialize, schemars::JsonSchema)]
pub struct LibraryCollectionItemPage {
    /// The name of the collection as the user wrote it.
    pub name: String,
    /// The number of all items of the collection.
    pub item_count: u64,
    /// The items of this page.
    pub items: Vec<LibraryCollectionItem>,
    /// Applied page size.
    pub limit: u32,
    /// Applied zero-based offset.
    pub offset: u64,
    /// Whether at least one later item exists.
    pub has_more: bool,
}

#[derive(serde::Deserialize)]
struct Stored<T> {
    items: Vec<T>,
    has_more: bool,
}

#[derive(serde::Deserialize)]
struct StoredCollection {
    name: String,
    item_count: u64,
    items: Vec<LibraryCollectionItem>,
    has_more: bool,
}

#[derive(serde::Deserialize)]
struct NewTag {
    tag_id: Uuid,
}

#[derive(serde::Deserialize)]
struct NewCollection {
    collection_id: Uuid,
}

/// `GET /v1/library/tags`.
pub async fn list_tags(
    State(state): State<Arc<ApiState>>,
    principal: Principal,
    params: Params,
) -> Response {
    let page = async {
        let (limit, offset) = bounds(params)?;
        let Stored { items, has_more } = KnowledgeClient::new(&state)
            .read_page(principal.user_id, "tags", None, limit, offset)
            .await?;
        Ok(LibraryTagPage {
            items,
            limit,
            offset,
            has_more,
        })
    };
    answer(StatusCode::OK, page.await)
}

/// `POST /v1/library/tags`.
pub async fn create_tag(
    State(state): State<Arc<ApiState>>,
    principal: Principal,
    body: Named,
) -> Response {
    let tag = async {
        let name = name(body, MAX_TAG_CHARS)?;
        let NewTag { tag_id } = KnowledgeClient::new(&state)
            .command(
                principal.user_id,
                "create_tag",
                json!({"name": name}),
                FailureKind::LibraryNameTaken,
            )
            .await?;
        Ok(LibraryTag { tag_id, name })
    };
    answer(StatusCode::CREATED, tag.await)
}

/// `PATCH /v1/library/tags/{tag_id}`.
pub async fn rename_tag(
    State(state): State<Arc<ApiState>>,
    principal: Principal,
    path: Id,
    body: Named,
) -> Response {
    let (Ok(Path(tag_id)), Ok(name)) = (path, name(body, MAX_TAG_CHARS)) else {
        return platform_http::reject(FailureKind::InvalidRequest);
    };
    let fields = json!({"tag_id": tag_id, "name": name});
    change(
        &state,
        &principal,
        "rename_tag",
        fields,
        FailureKind::LibraryNameTaken,
    )
    .await
}

/// `DELETE /v1/library/tags/{tag_id}`.
pub async fn delete_tag(
    State(state): State<Arc<ApiState>>,
    principal: Principal,
    path: Id,
) -> Response {
    let Ok(Path(tag_id)) = path else {
        return platform_http::reject(FailureKind::InvalidRequest);
    };
    remove(&state, &principal, "delete_tag", json!({"tag_id": tag_id})).await
}

/// `PUT /v1/library/items/{analysis_id}/tags/{tag_id}`.
pub async fn tag_item(
    State(state): State<Arc<ApiState>>,
    principal: Principal,
    path: Pair,
) -> Response {
    let Ok(Path((analysis_id, tag_id))) = path else {
        return platform_http::reject(FailureKind::InvalidRequest);
    };
    let fields = json!({"tag_id": tag_id, "output_id": analysis_id});
    change(
        &state,
        &principal,
        "tag_analysis",
        fields,
        FailureKind::LibraryTagLimitReached,
    )
    .await
}

/// `DELETE /v1/library/items/{analysis_id}/tags/{tag_id}`.
pub async fn untag_item(
    State(state): State<Arc<ApiState>>,
    principal: Principal,
    path: Pair,
) -> Response {
    let Ok(Path((analysis_id, tag_id))) = path else {
        return platform_http::reject(FailureKind::InvalidRequest);
    };
    let fields = json!({"tag_id": tag_id, "output_id": analysis_id});
    remove(&state, &principal, "untag_analysis", fields).await
}

/// `GET /v1/library/collections`.
pub async fn list_collections(
    State(state): State<Arc<ApiState>>,
    principal: Principal,
    params: Params,
) -> Response {
    let page = async {
        let (limit, offset) = bounds(params)?;
        let Stored { items, has_more } = KnowledgeClient::new(&state)
            .read_page(principal.user_id, "collections", None, limit, offset)
            .await?;
        Ok(LibraryCollectionPage {
            items,
            limit,
            offset,
            has_more,
        })
    };
    answer(StatusCode::OK, page.await)
}

/// `POST /v1/library/collections`.
pub async fn create_collection(
    State(state): State<Arc<ApiState>>,
    principal: Principal,
    body: Named,
) -> Response {
    let collection = async {
        let name = name(body, MAX_COLLECTION_CHARS)?;
        let NewCollection { collection_id } = KnowledgeClient::new(&state)
            .command(
                principal.user_id,
                "create_collection",
                json!({"name": name}),
                FailureKind::LibraryNameTaken,
            )
            .await?;
        Ok(LibraryCollection {
            collection_id,
            name,
        })
    };
    answer(StatusCode::CREATED, collection.await)
}

/// `GET /v1/library/collections/{collection_id}`.
pub async fn read_collection(
    State(state): State<Arc<ApiState>>,
    principal: Principal,
    path: Id,
    params: Params,
) -> Response {
    let page = async {
        let Path(collection_id) = path.map_err(|_| FailureKind::InvalidRequest)?;
        let (limit, offset) = bounds(params)?;
        let stored = KnowledgeClient::new(&state)
            .read_page::<StoredCollection>(
                principal.user_id,
                "collection",
                Some(collection_id),
                limit,
                offset,
            )
            .await?;
        Ok(LibraryCollectionItemPage {
            name: stored.name,
            item_count: stored.item_count,
            items: stored
                .items
                .into_iter()
                .map(|item| LibraryCollectionItem {
                    title: item.title.map(|title| truncate(title, MAX_TITLE_CHARS)),
                    ..item
                })
                .collect(),
            limit,
            offset,
            has_more: stored.has_more,
        })
    };
    answer(StatusCode::OK, page.await)
}

/// `PATCH /v1/library/collections/{collection_id}`.
pub async fn rename_collection(
    State(state): State<Arc<ApiState>>,
    principal: Principal,
    path: Id,
    body: Named,
) -> Response {
    let (Ok(Path(collection_id)), Ok(name)) = (path, name(body, MAX_COLLECTION_CHARS)) else {
        return platform_http::reject(FailureKind::InvalidRequest);
    };
    let fields = json!({"collection_id": collection_id, "name": name});
    change(
        &state,
        &principal,
        "rename_collection",
        fields,
        FailureKind::LibraryNameTaken,
    )
    .await
}

/// `DELETE /v1/library/collections/{collection_id}`.
pub async fn delete_collection(
    State(state): State<Arc<ApiState>>,
    principal: Principal,
    path: Id,
) -> Response {
    let Ok(Path(collection_id)) = path else {
        return platform_http::reject(FailureKind::InvalidRequest);
    };
    let fields = json!({"collection_id": collection_id});
    remove(&state, &principal, "delete_collection", fields).await
}

/// `PUT /v1/library/collections/{collection_id}/items/{analysis_id}`.
///
/// Knowledge has one command that adds an item and one that moves it. Adding an item that is there
/// is a conflict, so the caller can repeat the request.
pub async fn place_collection_item(
    State(state): State<Arc<ApiState>>,
    principal: Principal,
    path: Pair,
    body: Result<Json<PlaceCollectionItem>, JsonRejection>,
) -> Response {
    let (Ok(Path((collection_id, analysis_id))), Ok(Json(PlaceCollectionItem { position }))) =
        (path, body)
    else {
        return platform_http::reject(FailureKind::InvalidRequest);
    };
    let client = KnowledgeClient::new(&state);
    let target = json!({"Analysis": analysis_id});
    let added = client
        .command::<IgnoredAny>(
            principal.user_id,
            "add_collection_item",
            json!({"collection_id": collection_id, "target": target, "position": position}),
            FailureKind::LibraryNameTaken,
        )
        .await;
    let placed = match (added, position) {
        // The only conflict of this command: the item is in the collection.
        (Err(FailureKind::LibraryNameTaken), None) => Ok(()),
        (Err(FailureKind::LibraryNameTaken), Some(position)) => client
            .command::<IgnoredAny>(
                principal.user_id,
                "move_collection_item",
                json!({"collection_id": collection_id, "target": target, "destination": position}),
                FailureKind::UpstreamInvalidResponse,
            )
            .await
            .map(drop),
        (added, _) => added.map(drop),
    };
    empty(placed)
}

/// `DELETE /v1/library/collections/{collection_id}/items/{analysis_id}`.
pub async fn remove_collection_item(
    State(state): State<Arc<ApiState>>,
    principal: Principal,
    path: Pair,
) -> Response {
    let Ok(Path((collection_id, analysis_id))) = path else {
        return platform_http::reject(FailureKind::InvalidRequest);
    };
    let fields = json!({"collection_id": collection_id, "target": {"Analysis": analysis_id}});
    remove(&state, &principal, "remove_collection_item", fields).await
}

/// Run a command that answers nothing. `conflict` is what a `409` of Knowledge means for it.
async fn change(
    state: &ApiState,
    principal: &Principal,
    operation: &str,
    fields: serde_json::Value,
    conflict: FailureKind,
) -> Response {
    empty(
        KnowledgeClient::new(state)
            .command::<IgnoredAny>(principal.user_id, operation, fields, conflict)
            .await
            .map(drop),
    )
}

/// Run a command that removes something. It has no conflict, so a `409` breaks its contract.
async fn remove(
    state: &ApiState,
    principal: &Principal,
    operation: &str,
    fields: serde_json::Value,
) -> Response {
    let conflict = FailureKind::UpstreamInvalidResponse;
    change(state, principal, operation, fields, conflict).await
}

fn bounds(params: Params) -> Result<(u32, u64), FailureKind> {
    let Query(params) = params.map_err(|_| FailureKind::InvalidRequest)?;
    let limit = params.limit.unwrap_or(DEFAULT_LIMIT);
    let offset = params.offset.unwrap_or(0);
    if limit == 0 || limit > MAX_LIMIT || offset > i64::MAX as u64 {
        return Err(FailureKind::InvalidRequest);
    }
    Ok((limit, offset))
}

/// The trimmed name of the body, by the rules of Knowledge.
fn name(body: Named, max_chars: usize) -> Result<String, FailureKind> {
    let Json(LibraryName { name }) = body.map_err(|_| FailureKind::InvalidRequest)?;
    let name = name.trim();
    if name.is_empty() || name.contains('\0') || name.chars().count() > max_chars {
        return Err(FailureKind::InvalidRequest);
    }
    Ok(name.to_owned())
}

fn answer<T: serde::Serialize>(status: StatusCode, result: Result<T, FailureKind>) -> Response {
    match result {
        Ok(resource) => no_store((status, Json(resource)).into_response()),
        Err(kind) => platform_http::reject(kind),
    }
}

fn empty(result: Result<(), FailureKind>) -> Response {
    match result {
        Ok(()) => no_store(StatusCode::NO_CONTENT.into_response()),
        Err(kind) => platform_http::reject(kind),
    }
}
