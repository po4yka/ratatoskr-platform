//! What the paid models cost, for the owner of the installation.
//!
//! The numbers are those of Knowledge, which keeps the ledger and names no user in it. So this route, and
//! not Knowledge, decides who may read them.

use std::sync::Arc;

use axum::Json;
use axum::extract::rejection::QueryRejection;
use axum::extract::{Query, State};
use axum::response::{IntoResponse as _, Response};
use platform_api_doc::{In, Method, Parameter, Payload, ResponseDoc, RouteDoc, Security};
use platform_core::FailureKind;
use ratatoskr_identifiers::WireTimestamp;

use crate::library::{KnowledgeClient, no_store};
use crate::{ApiState, Principal};

/// The owner's capability for this route.
pub(crate) const CAPABILITY: &str = "platform.model_usage.inspect";

const DEFAULT_DAYS: u16 = 31;
const MAX_DAYS: u16 = 92;

/// What the models of the installation cost, how much of each limit is used, and what waits.
#[derive(Debug, serde::Deserialize, serde::Serialize, schemars::JsonSchema)]
pub struct ModelUsage {
    /// The instant of all these numbers.
    pub read_at: WireTimestamp,
    /// The first day of `days`, in UTC as `YYYY-MM-DD`.
    pub from: String,
    /// The last day of `days`, which is the current one.
    pub to: String,
    /// The day of the oldest recorded call, null when no call was ever recorded.
    pub recorded_since: Option<String>,
    /// The limits that a paid model can use now. Empty when no paid model is configured: a client says
    /// that then, and does not show zeros.
    pub limits: Vec<ModelLimit>,
    /// The calls by day, purpose, provider and model. A day without a call has no entry.
    pub days: Vec<ModelDay>,
}

/// One limit, and how much of it is used.
#[derive(Debug, serde::Deserialize, serde::Serialize, schemars::JsonSchema)]
pub struct ModelLimit {
    /// Its name, for example `new_work`, `archive_work` or `embeddings`. A later release can add one.
    pub limit: String,
    /// The purposes in `days` that it counts.
    pub purposes: Vec<String>,
    /// The provider of the model.
    pub provider: String,
    /// The model.
    pub model: String,
    /// The work that waits. For `embeddings` it is the number of analyses without vectors, whatever the
    /// reason, and for the others the number of pieces of work that wait for a limit.
    pub waiting: u64,
    /// The current day in UTC.
    pub day: ModelLimitWindow,
    /// The current month in UTC.
    pub month: ModelLimitWindow,
}

/// The use of a limit in one window. The first bound that is reached refuses the next call.
#[derive(Debug, serde::Deserialize, serde::Serialize, schemars::JsonSchema)]
pub struct ModelLimitWindow {
    /// When the next window begins.
    pub ends_at: WireTimestamp,
    /// The used tokens.
    pub used_tokens: u64,
    /// The allowed tokens.
    pub allowed_tokens: u64,
    /// The estimated cost in micro US dollars: 1000000 is one dollar.
    pub used_cost_micro_usd: u64,
    /// The allowed cost in micro US dollars.
    pub allowed_cost_micro_usd: u64,
}

/// The calls of one day to one model for one purpose.
#[derive(Debug, serde::Deserialize, serde::Serialize, schemars::JsonSchema)]
pub struct ModelDay {
    /// The day in UTC, as `YYYY-MM-DD`.
    pub date: String,
    /// What the calls were for, for example `inference`, `archive` or `embeddings`. A later release can
    /// add one.
    pub purpose: String,
    /// The provider of the model.
    pub provider: String,
    /// The model.
    pub model: String,
    /// The number of calls.
    pub calls: u64,
    /// The tokens that went in.
    pub input_tokens: u64,
    /// The tokens that came out. Work with vectors has none.
    pub output_tokens: u64,
    /// The estimated cost in micro US dollars.
    pub cost_micro_usd: u64,
}

/// The range of the report.
#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Params {
    days: Option<u16>,
}

/// `GET /v1/admin/model-usage`.
pub async fn read(
    State(state): State<Arc<ApiState>>,
    principal: Principal,
    params: Result<Query<Params>, QueryRejection>,
) -> Response {
    if let Err(response) = crate::admin::require_owner(&state, principal).await {
        return response;
    }
    let days = params.map(|Query(params)| params.days.unwrap_or(DEFAULT_DAYS));
    let Some(days) = days.ok().filter(|days| (1..=MAX_DAYS).contains(days)) else {
        return platform_http::reject(FailureKind::InvalidRequest);
    };
    match KnowledgeClient::new(&state).model_usage(days).await {
        Ok(usage) => no_store(Json::<ModelUsage>(usage).into_response()),
        Err(kind) => platform_http::reject(kind),
    }
}

/// `OpenAPI` description of [`read`].
pub const DOC: RouteDoc = RouteDoc {
    method: Method::Get,
    path: "/v1/admin/model-usage",
    operation_id: "inspectModelUsage",
    summary: "Inspect the cost of the models",
    description: "Returns what the paid models of the whole installation cost, how much of each limit is used in the current day and month in UTC, and how much work waits. Every cost is an estimate from the configured prices, not the bill of the provider. The live owner grant is checked on every request.",
    tag: "administration",
    security: Security::Session,
    parameters: &[Parameter {
        name: "days",
        location: In::Query,
        required: false,
        format: Some("uint16"),
        description: "The number of days in UTC in `days`, the current one included: 1 through 92; defaults to 31.",
    }],
    request: None,
    responses: &[
        ResponseDoc {
            status: 200,
            description: "The report.",
            payload: Some(Payload::Json("ModelUsage")),
        },
        ResponseDoc {
            status: 400,
            description: "The number of days is out of range, or a parameter is unknown.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 401,
            description: "No valid session credential.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 403,
            description: "The authenticated user does not hold the live owner grant.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 429,
            description: "The caller has spent its request allowance.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 502,
            description: "Knowledge returned an invalid response.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 503,
            description: "Knowledge is unavailable or could not read its ledger.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 504,
            description: "The owner grant could not be read, or Knowledge exceeded its response budget.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
    ],
};
