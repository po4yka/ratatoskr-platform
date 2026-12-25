//! The reads below `/v1/chatgpt`: `docs/specs/read-routes.md` of `ratatoskr-chatgpt`.

use std::collections::BTreeMap;

use platform_api_doc::{In, Parameter, ResponseDoc, RouteDoc};
use ratatoskr_identifiers::WireTimestamp;
use uuid::Uuid;

use super::{CURSOR, LIMIT, Page, TEXT_CURSOR, answers, every_member, id, parameter, read};

/// One conversation in the listing.
#[derive(Debug, schemars::JsonSchema)]
#[schemars(transform = every_member)]
pub struct ChatGptConversation {
    /// The identity of the conversation, also for the way to its analysis.
    pub source_id: Uuid,
    /// The title that the provider gave, as plain text.
    pub title: Option<String>,
    /// The `source_id` of the project, or `null` while the project is not imported.
    pub project_id: Option<Uuid>,
    /// When the conversation began, as the export says.
    pub created_at: Option<WireTimestamp>,
    /// When it last changed, as the export says.
    pub updated_at: Option<WireTimestamp>,
}

/// One conversation.
#[derive(Debug, schemars::JsonSchema)]
#[schemars(transform = every_member)]
pub struct ChatGptConversationDetail {
    /// The identity of the conversation, also for the way to its analysis.
    pub source_id: Uuid,
    /// The title that the provider gave, as plain text.
    pub title: Option<String>,
    /// The `source_id` of the project, or `null` while the project is not imported.
    pub project_id: Option<Uuid>,
    /// When the conversation began, as the export says.
    pub created_at: Option<WireTimestamp>,
    /// When it last changed, as the export says.
    pub updated_at: Option<WireTimestamp>,
    /// How many messages the archive holds, all branches together.
    pub message_count: i64,
    /// The last message of the branch that the provider showed: its parents up to the start are the visible
    /// conversation. `null` when the export names no message there.
    pub current_message_id: Option<Uuid>,
}

/// One message.
#[derive(Debug, schemars::JsonSchema)]
#[schemars(transform = every_member)]
pub struct ChatGptMessage {
    /// The identity of the message.
    pub message_id: Uuid,
    /// The message that this one follows. Messages with the same parent are alternatives.
    pub parent_message_id: Option<Uuid>,
    /// `user`, `assistant`, `system`, `tool`, `internal` or `unknown`.
    pub role: String,
    /// When it was written, as the export says.
    pub created_at: Option<WireTimestamp>,
    /// How many parts the message has.
    pub part_count: i64,
    /// The first parts: all of them, unless the message fills the page alone. The route of a part
    /// gives the others by their `index`.
    pub parts: Vec<ChatGptMessagePart>,
}

/// One part of a message.
#[derive(Debug, schemars::JsonSchema)]
#[schemars(transform = every_member)]
pub struct ChatGptMessagePart {
    /// The place of the part in its message, from zero.
    pub index: i32,
    /// `text`, `thinking`, `tool_call`, `tool_result`, `context`, `image`, `file`, `attachment` or
    /// `unknown`. `context` is the standing instructions that repeat in every conversation. An
    /// `attachment` is a file that the user added; its text is what the export says about it.
    pub kind: String,
    /// The file of an `attachment`, or the tool that a `tool_call` goes to or that wrote a `tool_result`.
    pub name: Option<String>,
    /// `plain`, or `json` when `text` is the value as the provider wrote it. That parses only when it is
    /// read to its end.
    pub format: String,
    /// The text or its first page, as plain text that can contain markup.
    pub text: Option<String>,
    /// The `cursor` of the next page of the text at the route of this part, or `null` at its end.
    pub next_cursor: Option<String>,
}

/// One project in the listing.
#[derive(Debug, schemars::JsonSchema)]
#[schemars(transform = every_member)]
pub struct ChatGptProject {
    /// The identity of the project, also for the way to its analysis.
    pub source_id: Uuid,
    /// The name of the project, as plain text.
    pub title: Option<String>,
    /// The description, as plain text.
    pub description: Option<String>,
    /// When the archive first saw it. The listing follows this time.
    pub first_seen_at: Option<WireTimestamp>,
}

/// One project.
#[derive(Debug, schemars::JsonSchema)]
#[schemars(transform = every_member)]
pub struct ChatGptProjectDetail {
    /// The identity of the project, also for the way to its analysis.
    pub source_id: Uuid,
    /// The name of the project, as plain text.
    pub title: Option<String>,
    /// The description, as plain text.
    pub description: Option<String>,
    /// When the archive first saw it.
    pub first_seen_at: Option<WireTimestamp>,
    /// How many conversations the archive holds.
    pub conversation_count: i64,
    /// The instructions or a page of them, or `null` when the project has none.
    pub instructions: Option<String>,
    /// The `cursor` of the next page of the instructions, or `null` at their end.
    pub next_cursor: Option<String>,
}

/// One import of an archive.
#[derive(Debug, schemars::JsonSchema)]
#[schemars(transform = every_member)]
pub struct ChatGptImport {
    /// The identity of the import.
    pub import_id: Uuid,
    /// The identity of the archive.
    pub archive_id: Uuid,
    /// How the archive was obtained, for example `consumer_export`.
    pub acquisition: String,
    /// `pending` until the import ended, then `completed`, `partial`, `failed`, `quarantined` or
    /// `cancelled`.
    pub state: String,
    /// When the archive arrived. The listing follows this time.
    pub received_at: Option<WireTimestamp>,
    /// When the import ended.
    pub finished_at: Option<WireTimestamp>,
    /// The size of the archive.
    pub size_bytes: i64,
    /// What the import found, or `null` until there is a report.
    pub completeness: Option<ChatGptImportCompleteness>,
}

/// What an import found.
#[derive(Debug, schemars::JsonSchema)]
#[schemars(transform = every_member)]
pub struct ChatGptImportCompleteness {
    /// How much of the archive was read, for example `structurally_partial`.
    pub status: String,
    /// The counts of the report by name, for example `conversations`, `messages` or `missing_parts`.
    /// A later release of the service can add a name.
    pub counts: BTreeMap<String, u64>,
    /// Codes of what is missing or was not understood.
    pub warnings: Vec<String>,
}

const TAG: &str = "chatgpt";

const NO_CONVERSATION: &str = "The user has no such conversation.";
const NO_PROJECT: &str = "The user has no such project.";
const NO_ROUTE: &str = "This deployment does not serve the route.";

const CONVERSATION: Parameter = id("source_id", "The `source_id` of a conversation.");
const PROJECT: Parameter = id("source_id", "The `source_id` of a project.");

const CONVERSATIONS_ANSWERS: &[ResponseDoc] = &answers("ChatGptConversationPage", NO_PROJECT);
const CONVERSATION_ANSWERS: &[ResponseDoc] = &answers("ChatGptConversationDetail", NO_CONVERSATION);
const MESSAGES_ANSWERS: &[ResponseDoc] = &answers("ChatGptMessagePage", NO_CONVERSATION);
const PART_ANSWERS: &[ResponseDoc] = &answers(
    "ChatGptMessagePart",
    "The user has no such part of a message.",
);
const PROJECTS_ANSWERS: &[ResponseDoc] = &answers("ChatGptProjectPage", NO_ROUTE);
const PROJECT_ANSWERS: &[ResponseDoc] = &answers("ChatGptProjectDetail", NO_PROJECT);
const IMPORTS_ANSWERS: &[ResponseDoc] = &answers("ChatGptImportPage", NO_ROUTE);
const IMPORT_ANSWERS: &[ResponseDoc] = &answers("ChatGptImport", "The user has no such import.");

const CONVERSATION_DOCS: [RouteDoc; 4] = [
    read(
        "/v1/chatgpt/conversations",
        "listChatGptConversations",
        "List the archived conversations",
        "The conversations of the user, newest first.",
        TAG,
        &[
            parameter(
                "project_id",
                In::Query,
                Some("uuid"),
                "Only the conversations of the project with this `source_id`.",
            ),
            LIMIT,
            CURSOR,
        ],
        CONVERSATIONS_ANSWERS,
    ),
    read(
        "/v1/chatgpt/conversations/{source_id}",
        "readChatGptConversation",
        "Read one conversation",
        "One conversation, without its messages.",
        TAG,
        &[CONVERSATION],
        CONVERSATION_ANSWERS,
    ),
    read(
        "/v1/chatgpt/conversations/{source_id}/messages",
        "listChatGptMessages",
        "List the messages of a conversation",
        "The messages, each after its parent, all branches together. A page ends early when it is full, so only a `next_cursor` of `null` is the end. Each part brings the start of its text. When the message of a cursor has another place now or is gone, the cursor is `400`; read from the start then.",
        TAG,
        &[CONVERSATION, LIMIT, CURSOR],
        MESSAGES_ANSWERS,
    ),
    read(
        "/v1/chatgpt/conversations/{source_id}/messages/{message_id}/parts/{index}",
        "readChatGptMessagePart",
        "Read one part of a message",
        "One part with its text in pages. A cursor of a text that changed since is `400`; read from the start then.",
        TAG,
        &[
            CONVERSATION,
            id("message_id", "The identity of a message."),
            parameter("index", In::Path, Some("int32"), "The place of the part."),
            TEXT_CURSOR,
        ],
        PART_ANSWERS,
    ),
];

const LIBRARY_DOCS: [RouteDoc; 4] = [
    read(
        "/v1/chatgpt/projects",
        "listChatGptProjects",
        "List the archived projects",
        "The projects of the user, the newest in the archive first.",
        TAG,
        &[LIMIT, CURSOR],
        PROJECTS_ANSWERS,
    ),
    read(
        "/v1/chatgpt/projects/{source_id}",
        "readChatGptProject",
        "Read one project",
        "One project with its instructions in pages.",
        TAG,
        &[PROJECT, TEXT_CURSOR],
        PROJECT_ANSWERS,
    ),
    read(
        "/v1/chatgpt/imports",
        "listChatGptImports",
        "List the imports of archives",
        "The imports of the user, the archive that arrived last first.",
        TAG,
        &[LIMIT, CURSOR],
        IMPORTS_ANSWERS,
    ),
    read(
        "/v1/chatgpt/imports/{import_id}",
        "readChatGptImport",
        "Read one import",
        "One import and what it found.",
        TAG,
        &[id("import_id", "The identity of an import.")],
        IMPORT_ANSWERS,
    ),
];

pub(super) fn docs() -> impl Iterator<Item = RouteDoc> {
    CONVERSATION_DOCS.into_iter().chain(LIBRARY_DOCS)
}

pub(super) fn register(generator: &mut schemars::SchemaGenerator) {
    generator.subschema_for::<Page<ChatGptConversation>>();
    generator.subschema_for::<ChatGptConversationDetail>();
    generator.subschema_for::<Page<ChatGptMessage>>();
    generator.subschema_for::<Page<ChatGptProject>>();
    generator.subschema_for::<ChatGptProjectDetail>();
    generator.subschema_for::<Page<ChatGptImport>>();
}
