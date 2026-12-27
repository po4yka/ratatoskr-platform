//! One accepted analysis of the caller, and the exact document that it was made from.
//!
//! Knowledge owns both and pages the document. Edge derives the tenant from the principal and leaves
//! out the members that only the fleet needs. A block is passed as Knowledge sent it, so a new kind
//! of block needs no change here.

use std::sync::Arc;

use axum::Json;
use axum::extract::rejection::{PathRejection, QueryRejection};
use axum::extract::{Path, Query, State};
use axum::response::{IntoResponse as _, Response};
use platform_api_doc::{
    In, Method as DocMethod, Parameter, Payload, ResponseDoc, RouteDoc, Security,
};
use platform_core::FailureKind;
use serde_json::{Map, Value};

use crate::library::{KnowledgeClient, ReadState, no_store};
use crate::library_organize::LibraryTag;
use crate::{ApiState, Principal};

/// An analysis route takes no parameter, and a tenant selector is refused like any other.
#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnalysisParams {}

/// The page of a document.
#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DocumentParams {
    offset: Option<u64>,
}

/// One accepted analysis.
#[derive(Debug, serde::Deserialize, serde::Serialize, schemars::JsonSchema)]
pub struct LibraryAnalysis {
    /// Accepted Knowledge analysis identity.
    pub analysis_id: uuid::Uuid,
    /// The family, which selects the shape of `result`: `article`, `repository`, `social`,
    /// `ai_archive_conversation`, `ai_archive_project` or `note`. A later family can appear.
    pub family: String,
    /// The contract of `result`, for example `article_v1`.
    pub contract_version: String,
    /// The provider of the accepted answer.
    pub provider: String,
    /// The model of the accepted answer.
    pub model: String,
    /// Opaque identity of the analyzed document.
    pub document_id: String,
    /// The title of the document at the time of the analysis.
    pub title: Option<String>,
    /// The `http` or `https` address of the source, absent when the source has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_url: Option<String>,
    /// When the analysis was accepted.
    pub analyzed_at: ratatoskr_identifiers::WireTimestamp,
    /// The result, in the shape of `contract_version`. `ratatoskr-knowledge` owns the shapes, and
    /// the table in its `docs/specs/analysis-read.md` lists the versions. A later one can appear.
    ///
    /// - `article_v1`: `summary`, `key_points` (`text`, `source_block_indexes`)
    /// - `repository_analysis_v1`: `summary`, `topics`, `evidence_excerpt`, `readme_evidence`
    ///   (`present` or `absent`)
    /// - `social_analysis_v1`: `summary`, `topics`, `evidence_excerpt`, `confidence` (`grounded` or
    ///   `limited`)
    /// - `archive_analysis_v1`: `summary`, `summary_message_ids`, `decisions` (`text`, `message_id`)
    /// - `archive_project_analysis_v1`: `summary`, `topics`, `evidence_excerpt`
    /// - `note_analysis_v1`: `summary`, `topics`, `evidence_excerpt`
    ///
    /// `topics`, `summary_message_ids` and `source_block_indexes` are lists; the other fields are
    /// text. Every text comes from a model or from the source, so a client must escape it.
    pub result: Map<String, Value>,
    /// Every citation of the result, in result order. One path can have several.
    pub citations: Vec<LibraryCitation>,
    /// The tags of the caller on this analysis, by name.
    pub tags: Vec<LibraryTag>,
    /// The read state of the caller.
    pub read_state: ReadState,
    /// Whether the caller marked the analysis as a favorite.
    pub favorite: bool,
    /// The analysis that the library shows for the source now, when it is another one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub newer_analysis_id: Option<uuid::Uuid>,
}

/// One statement of a result and one block that supports it.
#[derive(Debug, serde::Deserialize, serde::Serialize, schemars::JsonSchema)]
pub struct LibraryCitation {
    /// JSON Pointer (RFC 6901) into `result`.
    pub path: String,
    /// A `block_id` of the document of this analysis.
    pub block_id: String,
}

/// One bounded page of the document of an analysis.
#[derive(Debug, serde::Deserialize, serde::Serialize, schemars::JsonSchema)]
pub struct LibraryDocumentPage {
    /// The analysis that this document belongs to.
    pub analysis_id: uuid::Uuid,
    /// Opaque identity of the document.
    pub document_id: String,
    /// The title of the document at the time of the analysis.
    pub title: Option<String>,
    /// The language that the source declared.
    pub language: Option<String>,
    /// The entries of this page in document order.
    pub blocks: Vec<LibraryBlock>,
    /// The `offset` of the next page, or null on the last page.
    pub next_offset: Option<u64>,
}

/// One block, or one part of a block that is too long for one entry.
///
/// Every text is plain text or, for the kind `markdown`, Markdown of the source. A client must
/// escape all of it.
#[derive(Debug, serde::Deserialize, serde::Serialize, schemars::JsonSchema)]
pub struct LibraryBlock {
    /// The identity that a citation names. The parts of one block share it.
    pub block_id: String,
    /// `heading` (`level`, `text`), `paragraph`, `quote`, `markdown` (`text`), `message` (`role`,
    /// `text`), `list` (`ordered`, `items` of `depth` and `text`), `code` (optional `language`, any
    /// string that the page declared, `text`) or `table` (`header`, `rows`). A later kind can appear.
    pub kind: String,
    /// Whether the model received the block.
    pub in_context: bool,
    /// Whether the next entry holds more of the same block. Join the `text`, the `items` or the
    /// `rows` of entries with one `block_id` until this is false; the other fields repeat.
    pub continues: bool,
    /// The fields of the kind.
    #[serde(flatten)]
    pub content: Map<String, Value>,
}

/// `GET /v1/library/items/{analysis_id}`.
pub async fn analysis(
    State(state): State<Arc<ApiState>>,
    principal: Principal,
    path: Result<Path<uuid::Uuid>, PathRejection>,
    params: Result<Query<AnalysisParams>, QueryRejection>,
) -> Response {
    let (Ok(Path(analysis_id)), Ok(_)) = (path, params) else {
        return platform_http::reject(FailureKind::InvalidRequest);
    };
    let path = format!("/internal/analyses/{analysis_id}");
    answer(
        KnowledgeClient::new(&state)
            .read(principal.user_id, &path, None)
            .await
            .map(|mut analysis: LibraryAnalysis| {
                analysis.source_url = analysis.source_url.filter(|url| is_web_address(url));
                analysis
            }),
    )
}

/// Whether a client may open `address`. The source chose it, so any other scheme, such as
/// `javascript`, is dropped.
fn is_web_address(address: &str) -> bool {
    url::Url::parse(address).is_ok_and(|url| matches!(url.scheme(), "http" | "https"))
}

/// The families whose sources have one identity. An article has none: another text of a page is
/// another document.
#[derive(Debug, Clone, Copy, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceFamily {
    /// A repository of the Catalog.
    Repository,
    /// A post of X, Instagram or Threads.
    Social,
    /// A conversation of an imported archive.
    AiArchiveConversation,
    /// A project of an imported archive.
    AiArchiveProject,
    /// A note of a vault.
    Note,
}

impl SourceFamily {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Repository => "repository",
            Self::Social => "social",
            Self::AiArchiveConversation => "ai_archive_conversation",
            Self::AiArchiveProject => "ai_archive_project",
            Self::Note => "note",
        }
    }
}

/// The analysis that the library shows for a source.
#[derive(Debug, serde::Deserialize, serde::Serialize, schemars::JsonSchema)]
pub struct LibrarySourceAnalysis {
    /// The identity to read the analysis with.
    pub analysis_id: uuid::Uuid,
    /// The title that search shows.
    pub title: Option<String>,
    /// When the analysis was accepted.
    pub analyzed_at: ratatoskr_identifiers::WireTimestamp,
}

/// `GET /v1/library/sources/{family}/{source_id}/analysis`.
pub async fn source_analysis(
    State(state): State<Arc<ApiState>>,
    principal: Principal,
    path: Result<Path<(SourceFamily, uuid::Uuid)>, PathRejection>,
    params: Result<Query<AnalysisParams>, QueryRejection>,
) -> Response {
    let (Ok(Path((family, source_id))), Ok(_)) = (path, params) else {
        return platform_http::reject(FailureKind::InvalidRequest);
    };
    answer::<LibrarySourceAnalysis>(
        KnowledgeClient::new(&state)
            .read_by_source(principal.user_id, family.as_str(), source_id)
            .await,
    )
}

/// `GET /v1/library/items/{analysis_id}/document`.
pub async fn document(
    State(state): State<Arc<ApiState>>,
    principal: Principal,
    path: Result<Path<uuid::Uuid>, PathRejection>,
    params: Result<Query<DocumentParams>, QueryRejection>,
) -> Response {
    let (Ok(Path(analysis_id)), Ok(Query(params))) = (path, params) else {
        return platform_http::reject(FailureKind::InvalidRequest);
    };
    let path = format!("/internal/analyses/{analysis_id}/document");
    let offset = Some(params.offset.unwrap_or(0));
    answer::<LibraryDocumentPage>(
        KnowledgeClient::new(&state)
            .read(principal.user_id, &path, offset)
            .await,
    )
}

fn answer<T: serde::Serialize>(read: Result<T, FailureKind>) -> Response {
    match read {
        Ok(resource) => no_store(Json(resource).into_response()),
        Err(kind) => platform_http::reject(kind),
    }
}

const ANALYSIS_ID: Parameter = Parameter {
    name: "analysis_id",
    location: In::Path,
    required: true,
    format: Some("uuid"),
    description: "The `analysis_id` of a library item.",
};

/// Public analysis route documentation.
pub const ANALYSIS_DOC: RouteDoc = RouteDoc {
    method: DocMethod::Get,
    path: "/v1/library/items/{analysis_id}",
    operation_id: "readLibraryAnalysis",
    summary: "Read one analysis",
    description: "Returns one accepted analysis of the authenticated principal with its citations. The cited blocks are in the document of the same analysis.",
    tag: "library",
    security: Security::Session,
    parameters: &[ANALYSIS_ID],
    request: None,
    responses: &[
        ResponseDoc {
            status: 200,
            description: "The analysis.",
            payload: Some(Payload::Json("LibraryAnalysis")),
        },
        ResponseDoc {
            status: 400,
            description: "The identifier is not a UUID, or a parameter is unknown.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 401,
            description: "The session does not authenticate here.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 404,
            description: "The analysis is absent or belongs to another principal.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 502,
            description: "Knowledge returned an invalid response.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 503,
            description: "Knowledge is unavailable.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 504,
            description: "Knowledge exceeded its response budget.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
    ],
};

/// Public route from a source to its analysis.
pub const SOURCE_ANALYSIS_DOC: RouteDoc = RouteDoc {
    method: DocMethod::Get,
    path: "/v1/library/sources/{family}/{source_id}/analysis",
    operation_id: "findLibrarySourceAnalysis",
    summary: "Find the analysis of a source",
    description: "Leads from a record of a source service, for example a repository or a saved post, to the analysis that the library shows for it now. While a newer version of the source is analysed, this is still the older analysis.",
    tag: "library",
    security: Security::Session,
    parameters: &[
        Parameter {
            name: "family",
            location: In::Path,
            required: true,
            format: None,
            description: "What `source_id` names: `repository` (`repository_id` of the Catalog), `social` (`social_source_id`), `ai_archive_conversation` (`ai_conversation_id`), `ai_archive_project` (`ai_project_id`) or `note` (`file_id`). An article has no such identity.",
        },
        Parameter {
            name: "source_id",
            location: In::Path,
            required: true,
            format: Some("uuid"),
            description: "The identity of the source at its service.",
        },
    ],
    request: None,
    responses: &[
        ResponseDoc {
            status: 200,
            description: "The analysis of the source.",
            payload: Some(Payload::Json("LibrarySourceAnalysis")),
        },
        ResponseDoc {
            status: 400,
            description: "The family is unknown, the identifier is not a UUID, or a parameter is unknown.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 401,
            description: "The session does not authenticate here.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 404,
            description: "`platform.library.source_removed`: the caller deleted the source from the library, and it stays out. `platform.resource.not_found`: the source has no analysis yet or never gets one, is absent, or belongs to another principal.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 502,
            description: "Knowledge returned an invalid response.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 503,
            description: "Knowledge is unavailable.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 504,
            description: "Knowledge exceeded its response budget.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
    ],
};

/// Public document route documentation.
pub const DOCUMENT_DOC: RouteDoc = RouteDoc {
    method: DocMethod::Get,
    path: "/v1/library/items/{analysis_id}/document",
    operation_id: "readLibraryDocument",
    summary: "Read the document of one analysis",
    description: "Returns one page of the exact text that the analysis was made from. A later capture of the same source makes another analysis and does not change this text. Follow `next_offset` until it is null.",
    tag: "library",
    security: Security::Session,
    parameters: &[
        ANALYSIS_ID,
        Parameter {
            name: "offset",
            location: In::Query,
            required: false,
            format: Some("uint64"),
            description: "The `next_offset` of the previous page; defaults to 0. An offset after the end gives no blocks.",
        },
    ],
    request: None,
    responses: &[
        ResponseDoc {
            status: 200,
            description: "One page of at most 262144 bytes.",
            payload: Some(Payload::Json("LibraryDocumentPage")),
        },
        ResponseDoc {
            status: 400,
            description: "The identifier is not a UUID, the offset is not valid, or a parameter is unknown.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 401,
            description: "The session does not authenticate here.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 404,
            description: "The analysis is absent or belongs to another principal.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 502,
            description: "Knowledge returned an invalid response.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 503,
            description: "Knowledge is unavailable.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 504,
            description: "Knowledge exceeded its response budget.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
    ],
};
