//! The reads below `/v1/threads`: `docs/specs/read-routes.md` of `ratatoskr-threads`.

use platform_api_doc::{ResponseDoc, RouteDoc};
use ratatoskr_identifiers::WireTimestamp;
use uuid::Uuid;

use super::{CURSOR, LIMIT, Page, answers, every_member, id, read};

/// One post in the listing.
#[derive(Debug, schemars::JsonSchema)]
#[schemars(transform = every_member)]
pub struct ThreadsListedPost {
    /// The identity of the post, also for the way to its analysis.
    pub source_id: Uuid,
    /// The link to the post.
    pub permalink: String,
    /// The handle in the permalink. Threads did not confirm it.
    pub author: Option<String>,
    /// When it first came into the archive. The listing follows this time.
    pub collected_at: WireTimestamp,
    /// Always empty today, because the service records no media of a post yet.
    pub media: Vec<serde_json::Value>,
    /// How the post came into the archive.
    pub acquisition: ThreadsAcquisition,
    /// The newest observation of the post at Threads.
    pub availability: ThreadsAvailability,
    /// The first 280 characters of the text, or `null` when the archive has none.
    pub excerpt: Option<String>,
}

/// One post.
#[derive(Debug, schemars::JsonSchema)]
#[schemars(transform = every_member)]
pub struct ThreadsPost {
    /// The identity of the post, also for the way to its analysis.
    pub source_id: Uuid,
    /// The link to the post.
    pub permalink: String,
    /// The handle in the permalink. Threads did not confirm it.
    pub author: Option<String>,
    /// When it first came into the archive. The listing follows this time.
    pub collected_at: WireTimestamp,
    /// Always empty today, because the service records no media of a post yet.
    pub media: Vec<serde_json::Value>,
    /// How the post came into the archive.
    pub acquisition: ThreadsAcquisition,
    /// The newest observation of the post at Threads.
    pub availability: ThreadsAvailability,
    /// The whole text, as plain text that can contain markup, or `null` when the archive has none.
    pub text: Option<String>,
    /// The posts that this one refers to.
    pub relations: Vec<ThreadsRelation>,
}

/// How a post refers to another one.
#[derive(Debug, schemars::JsonSchema)]
#[schemars(transform = every_member)]
pub struct ThreadsRelation {
    /// The kind at Threads, for example `reply` or `quote`.
    pub relation_kind: String,
    /// The identity of the other post at Threads.
    pub target_post_id: String,
}

/// How a post came into the archive, and what that proves.
#[derive(Debug, schemars::JsonSchema)]
#[schemars(transform = every_member)]
pub struct ThreadsAcquisition {
    /// For example `browser_extension`, `sent_link` or `data_export`.
    pub method: String,
    /// `explicit_user_capture` or `export_observation`. Neither says that the post is in the Saved list at
    /// Threads now.
    pub saved_authority: String,
    /// The first data export that named the post.
    pub data_export_id: Option<Uuid>,
}

/// The newest observation of a post.
#[derive(Debug, schemars::JsonSchema)]
#[schemars(transform = every_member)]
pub struct ThreadsAvailability {
    /// For example `available`, `deleted` or `private_or_inaccessible`; `unknown` without an observation.
    pub state: String,
    /// When it was observed.
    pub observed_at: Option<WireTimestamp>,
}

/// One data export that the user sent.
#[derive(Debug, schemars::JsonSchema)]
#[schemars(transform = every_member)]
pub struct ThreadsDataExport {
    /// The identity of the import.
    pub data_export_id: Uuid,
    /// `running`, `completed`, `completed_with_warnings` or `failed`.
    pub state: String,
    /// When the archive arrived. The listing follows this time.
    pub received_at: WireTimestamp,
    /// The size of the archive.
    pub size_bytes: i64,
    /// Why the import failed.
    pub failure: Option<String>,
    /// What the import stored, or `null` until it completed.
    pub records: Option<ThreadsExportRecords>,
    /// How the export compares with the captures, or `null` before that was checked.
    pub completeness: Option<ThreadsExportCompleteness>,
}

/// What a data export brought.
#[derive(Debug, schemars::JsonSchema)]
#[schemars(transform = every_member)]
pub struct ThreadsExportRecords {
    /// Distinct posts.
    pub posts: u64,
    /// All records: posts, relations and the files that no parser reads.
    pub processed: i64,
}

/// How a data export compares with the captures of the user.
#[derive(Debug, schemars::JsonSchema)]
#[schemars(transform = every_member)]
pub struct ThreadsExportCompleteness {
    /// Posts in the export and in the captures.
    pub matched: u64,
    /// Posts only in the export.
    pub export_only: u64,
    /// Captured posts that the export does not name.
    pub capture_only: u64,
    /// Captures without an identity to compare.
    pub not_comparable: u64,
    /// Codes of what the import did not understand.
    pub warnings: Vec<String>,
    /// What the comparison does not prove. A client shows it with the counts.
    pub disclaimer: String,
}

const TAG: &str = "threads";

const NO_ROUTE: &str = "This deployment does not serve the route.";
const POSTS_ANSWERS: &[ResponseDoc] = &answers("ThreadsListedPostPage", NO_ROUTE);
const POST_ANSWERS: &[ResponseDoc] = &answers("ThreadsPost", "The user has no such post.");
const EXPORTS_ANSWERS: &[ResponseDoc] = &answers("ThreadsDataExportPage", NO_ROUTE);
const EXPORT_ANSWERS: &[ResponseDoc] =
    &answers("ThreadsDataExport", "The user has no such data export.");

pub(super) const DOCS: [RouteDoc; 4] = [
    read(
        "/v1/threads/posts",
        "listThreadsPosts",
        "List the archived posts",
        "The captured and imported posts, newest first. One post is one entry, however often it was captured or imported.",
        TAG,
        &[LIMIT, CURSOR],
        POSTS_ANSWERS,
    ),
    read(
        "/v1/threads/posts/{source_id}",
        "readThreadsPost",
        "Read one post",
        "One archived post of the user.",
        TAG,
        &[id("source_id", "The `source_id` of a post.")],
        POST_ANSWERS,
    ),
    read(
        "/v1/threads/data-exports",
        "listThreadsDataExports",
        "List the data exports",
        "The data exports that the user sent, the one that arrived last first.",
        TAG,
        &[LIMIT, CURSOR],
        EXPORTS_ANSWERS,
    ),
    read(
        "/v1/threads/data-exports/{data_export_id}",
        "readThreadsDataExport",
        "Read one data export",
        "One data export, and what its import found.",
        TAG,
        &[id("data_export_id", "The identity of a data export.")],
        EXPORT_ANSWERS,
    ),
];

pub(super) fn register(generator: &mut schemars::SchemaGenerator) {
    generator.subschema_for::<Page<ThreadsListedPost>>();
    generator.subschema_for::<ThreadsPost>();
    generator.subschema_for::<Page<ThreadsDataExport>>();
}
