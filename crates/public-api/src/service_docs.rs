//! The description of the routes that a domain service answers and Edge only relays.
//!
//! Edge has no handler and reads no answer here ([`crate::gateway`]), so these types are nothing but
//! the description from which the clients generate theirs. The rules of each route are in the spec of
//! its service, and `tools/openapic/tests/service_examples.rs` compares each type with an answer of
//! that service.

pub mod chatgpt;
pub mod claude;
pub mod github;
pub mod github_actions;
pub mod instagram;
pub mod threads;
pub mod vault;
pub mod x;

use platform_api_doc::{In, Method, Parameter, Payload, ResponseDoc, RouteDoc, Security};

/// One page of a listing, the first entry first.
#[derive(Debug, schemars::JsonSchema)]
#[schemars(rename = "{T}Page", transform = every_member)]
pub struct Page<T> {
    /// The entries of this page.
    pub items: Vec<T>,
    /// The `cursor` of the next page, or `null` on the last one. It has no meaning for a client.
    pub next_cursor: Option<String>,
}

/// A service writes every member, and `null` where it has no value. Without this the document calls a
/// member that can be `null` optional.
fn every_member(schema: &mut schemars::Schema) {
    let names: Option<Vec<serde_json::Value>> = schema
        .get("properties")
        .and_then(serde_json::Value::as_object)
        .map(|members| members.keys().cloned().map(Into::into).collect());
    if let Some(names) = names {
        schema.insert("required".to_owned(), names.into());
    }
}

const fn parameter(
    name: &'static str,
    location: In,
    format: Option<&'static str>,
    description: &'static str,
) -> Parameter {
    Parameter {
        name,
        location,
        required: matches!(location, In::Path),
        format,
        description,
    }
}

const fn id(name: &'static str, description: &'static str) -> Parameter {
    parameter(name, In::Path, Some("uuid"), description)
}

const LIMIT: Parameter = parameter(
    "limit",
    In::Query,
    Some("uint32"),
    "Page size from 1 through 100; defaults to 25.",
);
const CURSOR: Parameter = parameter(
    "cursor",
    In::Query,
    None,
    "The `next_cursor` of the page before, with the same filters.",
);
const TEXT_CURSOR: Parameter = parameter(
    "cursor",
    In::Query,
    None,
    "The `next_cursor` of the answer before, for the next page of a long text.",
);

const fn refusal(status: u16, description: &'static str) -> ResponseDoc {
    ResponseDoc {
        status,
        description,
        payload: Some(Payload::Json("ErrorEnvelope")),
    }
}

/// The answers of a read: the document, and every refusal. `missing` says what a `404` means.
const fn answers(payload: &'static str, missing: &'static str) -> [ResponseDoc; 8] {
    [
        ResponseDoc {
            status: 200,
            description: "The answer of the service.",
            payload: Some(Payload::Json(payload)),
        },
        refusal(
            400,
            "A parameter is unknown, is there twice or breaks its rule, or a cursor is not valid.",
        ),
        refusal(
            401,
            "No credential, or one that does not authenticate here.",
        ),
        refusal(404, missing),
        refusal(429, "The caller has spent its allowance."),
        refusal(502, "The service gave an answer that Edge cannot relay."),
        refusal(
            503,
            "The service is not there or cannot read its database now. Try again later.",
        ),
        refusal(504, "The service did not answer in time."),
    ]
}

/// A `GET` that a service answers.
const fn read(
    path: &'static str,
    operation_id: &'static str,
    summary: &'static str,
    description: &'static str,
    tag: &'static str,
    parameters: &'static [Parameter],
    responses: &'static [ResponseDoc],
) -> RouteDoc {
    RouteDoc {
        method: Method::Get,
        path,
        operation_id,
        summary,
        description,
        tag,
        security: Security::Session,
        parameters,
        request: None,
        responses,
    }
}

/// Every route that is described here.
pub fn docs() -> impl Iterator<Item = RouteDoc> {
    github::DOCS
        .into_iter()
        .chain(github_actions::DOCS)
        .chain(chatgpt::docs())
        .chain(claude::docs())
        .chain(threads::DOCS)
        .chain(instagram::DOCS)
        .chain(vault::DOCS)
        .chain(x::DOCS)
}

pub(crate) fn register(generator: &mut schemars::SchemaGenerator) {
    github::register(generator);
    github_actions::register(generator);
    chatgpt::register(generator);
    claude::register(generator);
    threads::register(generator);
    instagram::register(generator);
    vault::register(generator);
    x::register(generator);
}
