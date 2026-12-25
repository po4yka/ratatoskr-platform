//! The described answers of the domain services against the answers that they really give.
//!
//! Edge relays these routes and has no handler for them, so a description could say anything. The
//! files below `examples/` are copies of the examples that each service produces from its own
//! handlers (`docs/examples/` of its repository).

#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::unwrap_used,
    reason = "assertions in a test binary"
)]

use serde_json::Value;

/// The service, the path below its prefix, and the example of its answer.
const EXAMPLES: &[(&str, &str, &str)] = &[
    ("github", "/v1/gh/repositories", "repositories"),
    ("github", "/v1/gh/repositories/{id}", "repository"),
    ("github", "/v1/gh/lists", "lists"),
    ("github", "/v1/gh/account", "account"),
    ("claude", "/v1/claude/conversations", "conversations"),
    (
        "claude",
        "/v1/claude/conversations/{source_id}",
        "conversation",
    ),
    (
        "claude",
        "/v1/claude/conversations/{source_id}/messages",
        "messages",
    ),
    (
        "claude",
        "/v1/claude/conversations/{source_id}/messages/{message_id}/parts/{index}",
        "message-part",
    ),
    ("claude", "/v1/claude/projects", "projects"),
    ("claude", "/v1/claude/projects/{source_id}", "project"),
    ("claude", "/v1/claude/artifacts", "artifacts"),
    ("claude", "/v1/claude/artifacts/{artifact_id}", "artifact"),
    (
        "claude",
        "/v1/claude/artifacts/{artifact_id}/versions",
        "artifact-versions",
    ),
    (
        "claude",
        "/v1/claude/artifacts/{artifact_id}/versions/{version_id}",
        "artifact-version",
    ),
    ("claude", "/v1/claude/imports", "imports"),
    ("claude", "/v1/claude/imports/{import_id}", "import"),
    ("threads", "/v1/threads/posts", "posts"),
    ("threads", "/v1/threads/posts/{source_id}", "post"),
    ("threads", "/v1/threads/data-exports", "data-exports"),
    (
        "threads",
        "/v1/threads/data-exports/{data_export_id}",
        "data-export",
    ),
    ("instagram", "/v1/instagram/posts", "posts"),
    ("instagram", "/v1/instagram/posts/{source_id}", "post"),
    ("instagram", "/v1/instagram/data-exports", "data-exports"),
    (
        "instagram",
        "/v1/instagram/data-exports/{data_export_id}",
        "data-export",
    ),
];

fn example(service: &str, name: &str) -> Value {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/examples")
        .join(service)
        .join(format!("{name}.json"));
    let text = std::fs::read_to_string(&path).expect("an example");
    serde_json::from_str(&text).expect("JSON")
}

/// Compare `value` with `schema`, in both directions: a member that is not described, a described
/// one that is missing or not required, and a value of another type all count.
fn compare(document: &Value, schema: &Value, value: &Value, at: &str, wrong: &mut Vec<String>) {
    if let Some(reference) = schema["$ref"].as_str() {
        let target = document
            .pointer(reference.trim_start_matches('#'))
            .expect("a component");
        return compare(document, target, value, at, wrong);
    }
    if let Some(choices) = schema["anyOf"].as_array() {
        let fits = |choice: &&Value| {
            let mut found = Vec::new();
            compare(document, choice, value, at, &mut found);
            found.is_empty()
        };
        if !choices.iter().any(|choice| fits(&choice)) {
            wrong.push(format!("{at}: {value} fits no choice"));
        }
        return;
    }
    let kind = match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "integer",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    };
    let allows = schema["type"] == kind
        || schema["type"]
            .as_array()
            .is_some_and(|kinds| kinds.iter().any(|allowed| allowed == kind));
    if !allows {
        wrong.push(format!("{at}: {kind} is not {}", schema["type"]));
        return;
    }
    match value {
        Value::Array(items) => {
            for item in items {
                compare(document, &schema["items"], item, &format!("{at}[]"), wrong);
            }
        }
        Value::Object(members) => {
            let described = schema["properties"].as_object();
            for (name, member) in members {
                let at = format!("{at}.{name}");
                match described.and_then(|properties| properties.get(name)) {
                    Some(property) => compare(document, property, member, &at, wrong),
                    None if schema["additionalProperties"].is_object() => {
                        compare(
                            document,
                            &schema["additionalProperties"],
                            member,
                            &at,
                            wrong,
                        );
                    }
                    None => wrong.push(format!("{at} is not described")),
                }
            }
            let required = schema["required"].as_array();
            for name in described.into_iter().flat_map(serde_json::Map::keys) {
                if !members.contains_key(name) {
                    wrong.push(format!("{at}.{name} is described and missing"));
                }
                if !required.is_some_and(|names| names.iter().any(|other| other == name)) {
                    wrong.push(format!("{at}.{name} is always there and not required"));
                }
            }
        }
        _ => {}
    }
}

#[test]
fn the_described_answers_of_the_services_are_their_real_answers() {
    let surfaces = vec![platform_public_api::surface()];
    let document =
        platform_api_doc::document(env!("CARGO_PKG_VERSION"), &surfaces).expect("a document");
    let mut wrong = Vec::new();
    for (service, path, name) in EXAMPLES {
        let schema = &document["paths"][path]["get"]["responses"]["200"]["content"]["application/json"]
            ["schema"];
        if schema.is_null() {
            wrong.push(format!("{path} is not described"));
            continue;
        }
        compare(&document, schema, &example(service, name), path, &mut wrong);
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}
