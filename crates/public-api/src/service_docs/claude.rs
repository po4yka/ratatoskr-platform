//! The reads below `/v1/claude`: `docs/specs/read-routes.md` of `ratatoskr-claude`.

use std::collections::BTreeMap;

use platform_api_doc::{In, Parameter, ResponseDoc, RouteDoc};
use ratatoskr_identifiers::WireTimestamp;
use uuid::Uuid;

use super::{CURSOR, LIMIT, Page, TEXT_CURSOR, answers, every_member, id, parameter, read};

/// One conversation in the listing.
#[derive(Debug, schemars::JsonSchema)]
#[schemars(transform = every_member)]
pub struct ClaudeConversation {
    /// The identity of the conversation, also for the way to its analysis.
    pub source_id: Uuid,
    /// The title at Claude, as plain text.
    pub title: Option<String>,
    /// The `source_id` of the project, or `null` while the project is not imported.
    pub project_id: Option<Uuid>,
    /// When the conversation began, as the export says.
    pub created_at: Option<WireTimestamp>,
    /// When it last changed, as the export says.
    pub updated_at: Option<WireTimestamp>,
    /// `present`, `missing_from_latest_snapshot`, `explicitly_deleted`, `access_lost` or `unknown`.
    pub upstream_state: String,
}

/// One conversation.
#[derive(Debug, schemars::JsonSchema)]
#[schemars(transform = every_member)]
pub struct ClaudeConversationDetail {
    /// The identity of the conversation, also for the way to its analysis.
    pub source_id: Uuid,
    /// The title at Claude, as plain text.
    pub title: Option<String>,
    /// The `source_id` of the project, or `null` while the project is not imported.
    pub project_id: Option<Uuid>,
    /// When the conversation began, as the export says.
    pub created_at: Option<WireTimestamp>,
    /// When it last changed, as the export says.
    pub updated_at: Option<WireTimestamp>,
    /// `present`, `missing_from_latest_snapshot`, `explicitly_deleted`, `access_lost` or `unknown`.
    pub upstream_state: String,
    /// How many messages the archive holds, all branches together.
    pub message_count: i64,
}

/// One message.
#[derive(Debug, schemars::JsonSchema)]
#[schemars(transform = every_member)]
pub struct ClaudeMessage {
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
    pub parts: Vec<ClaudeMessagePart>,
}

/// One part of a message.
#[derive(Debug, schemars::JsonSchema)]
#[schemars(transform = every_member)]
pub struct ClaudeMessagePart {
    /// The place of the part in its message, from zero.
    pub index: i32,
    /// `text`, `markdown`, `thinking`, `tool_call`, `tool_result`, `image`, `document`, `attachment`,
    /// `file`, `citation`, `injected_prompt`, `code`, `artifact` or `unknown`.
    pub kind: String,
    /// The tool, the file or the title that the part names.
    pub name: Option<String>,
    /// `plain`, or `json` when `text` is the block as Claude wrote it. That parses only when it is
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
pub struct ClaudeProject {
    /// The identity of the project, also for the way to its analysis.
    pub source_id: Uuid,
    /// The name of the project, as plain text.
    pub title: Option<String>,
    /// The description, as plain text.
    pub description: Option<String>,
    /// When the archive first saw it. The listing follows this time.
    pub first_seen_at: Option<WireTimestamp>,
    /// `present`, `missing_from_latest_snapshot`, `explicitly_deleted`, `access_lost` or `unknown`.
    pub upstream_state: String,
}

/// One project.
#[derive(Debug, schemars::JsonSchema)]
#[schemars(transform = every_member)]
pub struct ClaudeProjectDetail {
    /// The identity of the project, also for the way to its analysis.
    pub source_id: Uuid,
    /// The name of the project, as plain text.
    pub title: Option<String>,
    /// The description, as plain text.
    pub description: Option<String>,
    /// When the archive first saw it.
    pub first_seen_at: Option<WireTimestamp>,
    /// `present`, `missing_from_latest_snapshot`, `explicitly_deleted`, `access_lost` or `unknown`.
    pub upstream_state: String,
    /// How many conversations the archive holds.
    pub conversation_count: i64,
    /// How many knowledge documents the project has. No route reads their text.
    pub document_count: i64,
    /// The instructions or a page of them, or `null` when the project has none.
    pub instructions: Option<String>,
    /// The `cursor` of the next page of the instructions, or `null` at their end.
    pub next_cursor: Option<String>,
}

/// One Artifact.
#[derive(Debug, schemars::JsonSchema)]
#[schemars(transform = every_member)]
pub struct ClaudeArtifact {
    /// The identity of the Artifact.
    pub artifact_id: Uuid,
    /// The title at Claude, as plain text.
    pub title: Option<String>,
    /// The type at Claude, for example a media type.
    #[serde(rename = "type")]
    pub artifact_type: Option<String>,
    /// The programming language.
    pub language: Option<String>,
    /// The conversation that made it.
    pub conversation_id: Option<Uuid>,
    /// The project that it belongs to when no conversation made it.
    pub project_id: Option<Uuid>,
    /// When the archive first saw it. The listing follows this time.
    pub first_seen_at: Option<WireTimestamp>,
    /// `present`, `missing_from_latest_snapshot`, `explicitly_deleted`, `access_lost` or `unknown`.
    pub upstream_state: String,
    /// How many versions the archive holds.
    pub version_count: i64,
    /// The newest version.
    pub latest_version_id: Option<Uuid>,
}

/// One version of an Artifact in the listing.
#[derive(Debug, schemars::JsonSchema)]
#[schemars(transform = every_member)]
pub struct ClaudeArtifactVersion {
    /// The identity of the version.
    pub version_id: Uuid,
    /// The place of the version, from zero for the oldest.
    pub index: i64,
    /// The media type of the text.
    pub media_type: Option<String>,
    /// The size of the text, or `null` when the archive has none.
    pub size_bytes: Option<i64>,
    /// When the archive first saw it.
    pub first_seen_at: Option<WireTimestamp>,
}

/// One version of an Artifact.
#[derive(Debug, schemars::JsonSchema)]
#[schemars(transform = every_member)]
pub struct ClaudeArtifactVersionDetail {
    /// The identity of the version.
    pub version_id: Uuid,
    /// The place of the version, from zero for the oldest.
    pub index: i64,
    /// The media type of the text.
    pub media_type: Option<String>,
    /// The size of the text, or `null` when the archive has none.
    pub size_bytes: Option<i64>,
    /// When the archive first saw it.
    pub first_seen_at: Option<WireTimestamp>,
    /// The text or a page of it. `null` when the archive has none, or bytes that are no text.
    pub text: Option<String>,
    /// The `cursor` of the next page of the text, or `null` at its end.
    pub next_cursor: Option<String>,
}

/// One import of an archive.
#[derive(Debug, schemars::JsonSchema)]
#[schemars(transform = every_member)]
pub struct ClaudeImport {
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
    pub completeness: Option<ClaudeImportCompleteness>,
}

/// What an import found.
#[derive(Debug, schemars::JsonSchema)]
#[schemars(transform = every_member)]
pub struct ClaudeImportCompleteness {
    /// How much of the archive was read, for example `structurally_partial`.
    pub status: String,
    /// The counts of the report by name, for example `conversations`, `messages` or `missing_uploads`.
    /// A later release of the service can add a name.
    pub counts: BTreeMap<String, u64>,
    /// Codes of what is missing or was not understood.
    pub warnings: Vec<String>,
    /// The first 20 names of files of the same export that are not proven to have arrived.
    pub unconfirmed_part_names: Vec<String>,
}

const TAG: &str = "claude";

const NO_CONVERSATION: &str = "The user has no such conversation.";
const NO_PROJECT: &str = "The user has no such project.";
const NO_ARTIFACT: &str = "The user has no such Artifact.";
const NO_ROUTE: &str = "This deployment does not serve the route.";

const CONVERSATION: Parameter = id("source_id", "The `source_id` of a conversation.");
const PROJECT: Parameter = id("source_id", "The `source_id` of a project.");
const ARTIFACT: Parameter = id("artifact_id", "The identity of an Artifact.");

const CONVERSATIONS_ANSWERS: &[ResponseDoc] = &answers("ClaudeConversationPage", NO_PROJECT);
const CONVERSATION_ANSWERS: &[ResponseDoc] = &answers("ClaudeConversationDetail", NO_CONVERSATION);
const MESSAGES_ANSWERS: &[ResponseDoc] = &answers("ClaudeMessagePage", NO_CONVERSATION);
const PART_ANSWERS: &[ResponseDoc] = &answers(
    "ClaudeMessagePart",
    "The user has no such part of a message.",
);
const PROJECTS_ANSWERS: &[ResponseDoc] = &answers("ClaudeProjectPage", NO_ROUTE);
const PROJECT_ANSWERS: &[ResponseDoc] = &answers("ClaudeProjectDetail", NO_PROJECT);
const ARTIFACTS_ANSWERS: &[ResponseDoc] = &answers("ClaudeArtifactPage", NO_CONVERSATION);
const ARTIFACT_ANSWERS: &[ResponseDoc] = &answers("ClaudeArtifact", NO_ARTIFACT);
const VERSIONS_ANSWERS: &[ResponseDoc] = &answers("ClaudeArtifactVersionPage", NO_ARTIFACT);
const VERSION_ANSWERS: &[ResponseDoc] = &answers(
    "ClaudeArtifactVersionDetail",
    "The user has no such version of an Artifact.",
);
const IMPORTS_ANSWERS: &[ResponseDoc] = &answers("ClaudeImportPage", NO_ROUTE);
const IMPORT_ANSWERS: &[ResponseDoc] = &answers("ClaudeImport", "The user has no such import.");

const CONVERSATION_DOCS: [RouteDoc; 4] = [
    read(
        "/v1/claude/conversations",
        "listClaudeConversations",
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
        "/v1/claude/conversations/{source_id}",
        "readClaudeConversation",
        "Read one conversation",
        "One conversation, without its messages.",
        TAG,
        &[CONVERSATION],
        CONVERSATION_ANSWERS,
    ),
    read(
        "/v1/claude/conversations/{source_id}/messages",
        "listClaudeMessages",
        "List the messages of a conversation",
        "The messages in the order of the export, all branches together. A page ends early when it is full, so only a `next_cursor` of `null` is the end. Each part brings the start of its text.",
        TAG,
        &[CONVERSATION, LIMIT, CURSOR],
        MESSAGES_ANSWERS,
    ),
    read(
        "/v1/claude/conversations/{source_id}/messages/{message_id}/parts/{index}",
        "readClaudeMessagePart",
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

const LIBRARY_DOCS: [RouteDoc; 8] = [
    read(
        "/v1/claude/projects",
        "listClaudeProjects",
        "List the archived projects",
        "The projects of the user, the newest in the archive first.",
        TAG,
        &[LIMIT, CURSOR],
        PROJECTS_ANSWERS,
    ),
    read(
        "/v1/claude/projects/{source_id}",
        "readClaudeProject",
        "Read one project",
        "One project with its instructions in pages.",
        TAG,
        &[PROJECT, TEXT_CURSOR],
        PROJECT_ANSWERS,
    ),
    read(
        "/v1/claude/artifacts",
        "listClaudeArtifacts",
        "List the archived Artifacts",
        "The Artifacts of the user, the newest in the archive first.",
        TAG,
        &[
            parameter(
                "conversation_id",
                In::Query,
                Some("uuid"),
                "Only the Artifacts of the conversation with this `source_id`.",
            ),
            LIMIT,
            CURSOR,
        ],
        ARTIFACTS_ANSWERS,
    ),
    read(
        "/v1/claude/artifacts/{artifact_id}",
        "readClaudeArtifact",
        "Read one Artifact",
        "One Artifact, without its versions.",
        TAG,
        &[ARTIFACT],
        ARTIFACT_ANSWERS,
    ),
    read(
        "/v1/claude/artifacts/{artifact_id}/versions",
        "listClaudeArtifactVersions",
        "List the versions of an Artifact",
        "The versions, newest first, without their text.",
        TAG,
        &[ARTIFACT, LIMIT, CURSOR],
        VERSIONS_ANSWERS,
    ),
    read(
        "/v1/claude/artifacts/{artifact_id}/versions/{version_id}",
        "readClaudeArtifactVersion",
        "Read one version of an Artifact",
        "One version with its text in pages.",
        TAG,
        &[
            ARTIFACT,
            id("version_id", "The identity of a version."),
            TEXT_CURSOR,
        ],
        VERSION_ANSWERS,
    ),
    read(
        "/v1/claude/imports",
        "listClaudeImports",
        "List the imports of archives",
        "The imports of the user, the archive that arrived last first.",
        TAG,
        &[LIMIT, CURSOR],
        IMPORTS_ANSWERS,
    ),
    read(
        "/v1/claude/imports/{import_id}",
        "readClaudeImport",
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
    generator.subschema_for::<Page<ClaudeConversation>>();
    generator.subschema_for::<ClaudeConversationDetail>();
    generator.subschema_for::<Page<ClaudeMessage>>();
    generator.subschema_for::<Page<ClaudeProject>>();
    generator.subschema_for::<ClaudeProjectDetail>();
    generator.subschema_for::<Page<ClaudeArtifact>>();
    generator.subschema_for::<Page<ClaudeArtifactVersion>>();
    generator.subschema_for::<ClaudeArtifactVersionDetail>();
    generator.subschema_for::<Page<ClaudeImport>>();
}
