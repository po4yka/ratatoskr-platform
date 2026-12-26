//! Questions to the library of the caller, in natural language (`docs/specs/library-questions.md`).
//!
//! Knowledge takes, answers and keeps them. Edge derives the tenant and the identity, and keeps
//! nothing. A question and its answer are personal content, so no log line here has a part of them.

use std::sync::Arc;

use axum::Json;
use axum::body::Body;
use axum::extract::rejection::{JsonRejection, PathRejection, QueryRejection};
use axum::extract::{Path, Query, State};
use axum::response::{IntoResponse as _, Response};
use axum::routing::{get, post};
use http::header::CONTENT_TYPE;
use http::{HeaderMap, Method, StatusCode};
use platform_core::FailureKind;
use ratatoskr_identifiers::WireTimestamp;
use uuid::Uuid;

use crate::library::{KnowledgeClient, no_store};
use crate::library_reader::AnalysisParams;
use crate::{ApiState, Endpoint, Principal, library_questions_docs as docs};

const MAX_QUESTION_CHARS: usize = 1000;
const MAX_CURSOR_BYTES: usize = 256;
/// A page of 50 questions with 1000 characters and 6 statements of 400, all of 4 bytes, is about
/// 680 KiB.
const MAX_PAGE_BYTES: usize = 1024 * 1024;
const DEFAULT_LIMIT: u32 = 20;
const MAX_LIMIT: u32 = 50;

/// The namespace of the identities of questions. Another value would make a repeat a second question.
const QUESTIONS: Uuid = Uuid::from_u128(0x8f05_3d11_3522_419f_ad10_7c2b_46b2_953e);

/// The families that a question can be limited to.
#[derive(Debug, Clone, Copy, serde::Deserialize, serde::Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum QuestionFamily {
    /// Web pages and files.
    Article,
    /// Repositories of the Catalog.
    Repository,
    /// Posts of X, Instagram and Threads.
    Social,
    /// Conversations of an imported archive.
    AiArchiveConversation,
    /// Projects of an imported archive.
    AiArchiveProject,
    /// Notes of a vault.
    Note,
}

/// A question to the library.
#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AskLibrary {
    /// The question in any language, 1 to 1000 characters after its outer white space is cut.
    pub question: String,
    /// Look only into these families. Absent or empty means all of them.
    #[serde(default)]
    pub families: Vec<QuestionFamily>,
}

/// A question and what became of it.
///
/// Every text is untrusted plain text: the user, a model or a source wrote it. A client escapes it and
/// makes no link of any part of it, also not of the bare name of a site.
#[derive(Debug, serde::Deserialize, serde::Serialize, schemars::JsonSchema)]
pub struct LibraryQuestion {
    /// The identity to read and delete it with.
    pub question_id: Uuid,
    /// The question.
    pub question: String,
    /// The families that it was limited to, empty for all of them.
    pub families: Vec<String>,
    /// `queued` or `running`: no answer yet. `answered`: `answer` is there. `nothing_found`: the
    /// library says nothing about it, which is no failure. `failed`: `failure` says why.
    /// `withdrawn`: a source that the model got was deleted, and the answer with it. A later state can
    /// appear, and `finished_at` tells whether a state is final.
    pub state: String,
    /// When it was asked.
    pub asked_at: WireTimestamp,
    /// When it got its final state, absent before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<WireTimestamp>,
    /// How the library was searched: `hybrid`, by words and by meaning, or `text`, by words alone.
    /// By words, a question finds a source in another language only by the words that both have.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub search: Option<String>,
    /// The answer, only in the state `answered`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<LibraryAnswer>,
    /// Why there is no answer, only in the state `failed`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<LibraryQuestionFailure>,
}

/// An answer: statements, and the passages of the library that they cite.
#[derive(Debug, serde::Deserialize, serde::Serialize, schemars::JsonSchema)]
pub struct LibraryAnswer {
    /// The statements, the most important first.
    pub statements: Vec<LibraryStatement>,
    /// Each cited passage once. The list of questions leaves them out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub passages: Option<Vec<LibraryPassage>>,
}

/// One statement of a model. Nothing proves that its passages say it, so a client shows them with it.
#[derive(Debug, serde::Deserialize, serde::Serialize, schemars::JsonSchema)]
pub struct LibraryStatement {
    /// The statement, untrusted plain text.
    pub text: String,
    /// The `number` of each passage that it cites, at least one.
    pub passages: Vec<u32>,
}

/// A piece of a source that the model read.
#[derive(Debug, serde::Deserialize, serde::Serialize, schemars::JsonSchema)]
pub struct LibraryPassage {
    /// The number that the statements use.
    pub number: u32,
    /// The analysis of the source. `GET /v1/library/items/{analysis_id}/document` has its whole text.
    pub analysis_id: Uuid,
    /// The block of that document where the passage starts, absent when no block has the text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub block_id: Option<String>,
    /// The family of the source: `article`, `repository`, `social`, `ai_archive_conversation`,
    /// `ai_archive_project` or `note`. A later family can appear.
    pub family: String,
    /// The title of the source, untrusted plain text.
    pub title: String,
    /// The day in UTC when this text came into the library, `YYYY-MM-DD`. It is not the day when it was
    /// written, and an imported archive has the day of its import.
    #[serde(alias = "date")]
    pub added_on: String,
    /// The passage, untrusted plain text of the source.
    pub text: String,
}

/// Why a question has no answer.
#[derive(Debug, serde::Deserialize, serde::Serialize, schemars::JsonSchema)]
pub struct LibraryQuestionFailure {
    /// `limit_reached`: the spend limit of the models is used up. `provider_unavailable`: the model
    /// could not be asked. `invalid_answer`: no answer passed the checks. `search_timeout`: the search
    /// took too long. `expired`: the question waited too long for its turn. Another one can appear: a
    /// client shows it as a failure without a reason.
    pub reason: String,
    /// When a used up limit has room again. Absent with `limit_reached`, only a higher limit helps.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_at: Option<WireTimestamp>,
}

/// One page of the questions of the caller.
#[derive(Debug, serde::Deserialize, serde::Serialize, schemars::JsonSchema)]
pub struct LibraryQuestionPage {
    /// The questions, the newest first, without the passages of their answers.
    #[serde(alias = "questions")]
    pub items: Vec<LibraryQuestion>,
    /// The `cursor` of the next page, absent on the last one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

/// The page of the list.
#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuestionListParams {
    limit: Option<u32>,
    cursor: Option<String>,
}

/// The routes of this module, for the table of the crate.
pub(crate) fn endpoints() -> Vec<Endpoint> {
    vec![
        Endpoint {
            doc: docs::ASK_DOC,
            handler: post(ask),
        },
        Endpoint {
            doc: docs::LIST_DOC,
            handler: get(list),
        },
        Endpoint {
            doc: docs::READ_DOC,
            handler: get(read),
        },
        Endpoint {
            doc: docs::DELETE_DOC,
            handler: axum::routing::delete(remove),
        },
    ]
}

/// The payload types of these routes.
pub(crate) fn register(generator: &mut schemars::SchemaGenerator) {
    generator.subschema_for::<AskLibrary>();
    generator.subschema_for::<LibraryQuestion>();
    generator.subschema_for::<LibraryQuestionPage>();
}

/// The identity of the question that `user` asked with `key`.
///
/// The id of the user comes first and has a fixed length, so no two pairs give the same bytes. The same
/// request again is the same question at Knowledge, and Platform needs no record of it.
fn question_id(user: Uuid, key: &str) -> Uuid {
    Uuid::new_v5(
        &QUESTIONS,
        &[user.as_bytes().as_slice(), key.as_bytes()].concat(),
    )
}

/// `POST /v1/library/questions`.
pub async fn ask(
    State(state): State<Arc<ApiState>>,
    principal: Principal,
    headers: HeaderMap,
    body: Result<Json<AskLibrary>, JsonRejection>,
) -> Response {
    let key = match crate::captures::idempotency_key(&headers) {
        Ok(key) => key,
        Err(kind) => return platform_http::reject(kind),
    };
    let Ok(Json(body)) = body else {
        return platform_http::reject(FailureKind::InvalidRequest);
    };
    let question = body.question.trim();
    if question.is_empty()
        || question.chars().count() > MAX_QUESTION_CHARS
        || question.contains('\0')
    {
        return platform_http::reject(FailureKind::InvalidRequest);
    }
    if let Err(refusal) = state
        .question_limit
        .check(principal.user_id, jiff::Timestamp::now())
    {
        return refusal;
    }
    let asked = serde_json::json!({
        "tenant": format!("user:{}", principal.user_id),
        "question_id": question_id(principal.user_id, &key),
        "question": question,
        "families": body.families,
    });
    let known = [
        (StatusCode::BAD_REQUEST, FailureKind::InvalidRequest),
        (StatusCode::CONFLICT, FailureKind::IdempotencyConflict),
        (
            StatusCode::TOO_MANY_REQUESTS,
            FailureKind::OpenQuestionLimitReached,
        ),
        UNAVAILABLE,
    ];
    let client = KnowledgeClient::new(&state);
    let answer = async {
        let url = client.url("/internal/questions")?;
        let request = hyper::Request::post(url.as_str())
            .header(CONTENT_TYPE, "application/json")
            .body(Body::from(asked.to_string()))
            .map_err(|_| FailureKind::UpstreamUnavailable)?;
        client.execute::<LibraryQuestion>(request, &known).await
    };
    respond(StatusCode::ACCEPTED, answer.await)
}

/// `GET /v1/library/questions`.
pub async fn list(
    State(state): State<Arc<ApiState>>,
    principal: Principal,
    params: Result<Query<QuestionListParams>, QueryRejection>,
) -> Response {
    let Ok(Query(params)) = params else {
        return platform_http::reject(FailureKind::InvalidRequest);
    };
    let limit = params.limit.unwrap_or(DEFAULT_LIMIT);
    let cursor = params.cursor;
    if !(1..=MAX_LIMIT).contains(&limit)
        || cursor
            .as_ref()
            .is_some_and(|it| it.len() > MAX_CURSOR_BYTES)
    {
        return platform_http::reject(FailureKind::InvalidRequest);
    }
    let client = KnowledgeClient::new(&state);
    let answer = async {
        let mut url = client.url("/internal/questions")?;
        {
            let mut query = url.query_pairs_mut();
            query.append_pair("tenant", &format!("user:{}", principal.user_id));
            query.append_pair("limit", &limit.to_string());
            if let Some(cursor) = &cursor {
                query.append_pair("cursor", cursor);
            }
        }
        let known = [
            (StatusCode::BAD_REQUEST, FailureKind::InvalidRequest),
            UNAVAILABLE,
        ];
        client
            .execute_within::<LibraryQuestionPage>(
                empty(Method::GET, &url)?,
                &known,
                MAX_PAGE_BYTES,
            )
            .await
    };
    respond(StatusCode::OK, answer.await)
}

type Id = Result<Path<Uuid>, PathRejection>;
type NoParams = Result<Query<AnalysisParams>, QueryRejection>;

/// `GET /v1/library/questions/{question_id}`.
pub async fn read(
    State(state): State<Arc<ApiState>>,
    principal: Principal,
    path: Id,
    params: NoParams,
) -> Response {
    let (Ok(Path(id)), Ok(_)) = (path, params) else {
        return platform_http::reject(FailureKind::InvalidRequest);
    };
    let client = KnowledgeClient::new(&state);
    let answer = async {
        let request = empty(Method::GET, &one(&client, &principal, id)?)?;
        let known = [(StatusCode::NOT_FOUND, FailureKind::NotFound), UNAVAILABLE];
        client.execute::<LibraryQuestion>(request, &known).await
    };
    respond(StatusCode::OK, answer.await)
}

/// `DELETE /v1/library/questions/{question_id}`.
pub async fn remove(
    State(state): State<Arc<ApiState>>,
    principal: Principal,
    path: Id,
    params: NoParams,
) -> Response {
    let (Ok(Path(id)), Ok(_)) = (path, params) else {
        return platform_http::reject(FailureKind::InvalidRequest);
    };
    let client = KnowledgeClient::new(&state);
    let removed = async {
        let request = empty(Method::DELETE, &one(&client, &principal, id)?)?;
        match state.gateway.send_control("knowledge", request).await? {
            StatusCode::NO_CONTENT => Ok(()),
            StatusCode::SERVICE_UNAVAILABLE => Err(FailureKind::UpstreamUnavailable),
            _ => Err(FailureKind::UpstreamInvalidResponse),
        }
    };
    match removed.await {
        Ok(()) => no_store(StatusCode::NO_CONTENT.into_response()),
        Err(kind) => platform_http::reject(kind),
    }
}

/// Knowledge answers it when its database fails, and to a new question while questions are off.
const UNAVAILABLE: (StatusCode, FailureKind) = (
    StatusCode::SERVICE_UNAVAILABLE,
    FailureKind::UpstreamUnavailable,
);

fn one(
    client: &KnowledgeClient<'_>,
    principal: &Principal,
    id: Uuid,
) -> Result<url::Url, FailureKind> {
    let mut url = client.url(&format!("/internal/questions/{id}"))?;
    url.query_pairs_mut()
        .append_pair("tenant", &format!("user:{}", principal.user_id));
    Ok(url)
}

fn empty(method: Method, url: &url::Url) -> Result<hyper::Request<Body>, FailureKind> {
    hyper::Request::builder()
        .method(method)
        .uri(url.as_str())
        .body(Body::empty())
        .map_err(|_| FailureKind::UpstreamUnavailable)
}

fn respond<T: serde::Serialize>(status: StatusCode, answer: Result<T, FailureKind>) -> Response {
    match answer {
        Ok(resource) => no_store((status, Json(resource)).into_response()),
        Err(kind) => platform_http::reject(kind),
    }
}
