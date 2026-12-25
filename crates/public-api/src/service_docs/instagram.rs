//! The reads below `/v1/instagram`: `docs/specs/read-routes.md` of `ratatoskr-instagram`.

use platform_api_doc::{ResponseDoc, RouteDoc};
use ratatoskr_identifiers::WireTimestamp;
use uuid::Uuid;

use super::{CURSOR, LIMIT, Page, answers, every_member, id, read};

/// One post in the listing.
#[derive(Debug, schemars::JsonSchema)]
#[schemars(transform = every_member)]
pub struct InstagramListedPost {
    /// The identity of the post, also for the way to its analysis.
    pub source_id: Uuid,
    /// The link to the post.
    pub permalink: String,
    /// The author that a data export names. `null` for a saved link.
    pub author: Option<String>,
    /// When the user captured it, or the time that the export gives.
    pub collected_at: WireTimestamp,
    /// The known media items. Empty while nothing is known.
    pub media: Vec<InstagramMedia>,
    /// How the post came into the archive.
    pub acquisition: InstagramAcquisition,
    /// The newest observation of the post at Instagram.
    pub availability: InstagramAvailability,
    /// The start of the text. Always `null` today: neither a saved link nor an export has one.
    pub excerpt: Option<String>,
}

/// One post.
#[derive(Debug, schemars::JsonSchema)]
#[schemars(transform = every_member)]
pub struct InstagramPost {
    /// The identity of the post, also for the way to its analysis.
    pub source_id: Uuid,
    /// The link to the post.
    pub permalink: String,
    /// The author that a data export names. `null` for a saved link.
    pub author: Option<String>,
    /// When the user captured it, or the time that the export gives.
    pub collected_at: WireTimestamp,
    /// The known media items. Empty while nothing is known.
    pub media: Vec<InstagramMedia>,
    /// How the post came into the archive.
    pub acquisition: InstagramAcquisition,
    /// The newest observation of the post at Instagram.
    pub availability: InstagramAvailability,
    /// The whole text. Always `null` today, like the excerpt.
    pub text: Option<String>,
}

/// One media item of a post.
#[derive(Debug, schemars::JsonSchema)]
#[schemars(transform = every_member)]
pub struct InstagramMedia {
    /// `image`, `video`, `carousel`, `reel` or `unknown`.
    #[serde(rename = "type")]
    pub media_type: String,
    /// Whether the archive holds the bytes.
    pub archived: bool,
}

/// How a post came into the archive, and what that proves.
#[derive(Debug, schemars::JsonSchema)]
#[schemars(transform = every_member)]
pub struct InstagramAcquisition {
    /// For example `browser_extension`, `sent_link` or `data_export`.
    pub method: String,
    /// `explicit_user_capture` or `export_observation`. Neither says that the post is in the Saved list at
    /// Instagram now.
    pub saved_authority: String,
    /// The first data export that named the post.
    pub data_export_id: Option<Uuid>,
}

/// The newest observation of a post.
#[derive(Debug, schemars::JsonSchema)]
#[schemars(transform = every_member)]
pub struct InstagramAvailability {
    /// For example `available`, `deleted` or `private_or_inaccessible`; `unknown` without an observation.
    pub state: String,
    /// When it was observed.
    pub observed_at: Option<WireTimestamp>,
}

/// One data export that the user sent.
#[derive(Debug, schemars::JsonSchema)]
#[schemars(transform = every_member)]
pub struct InstagramDataExport {
    /// The identity of the import.
    pub data_export_id: Uuid,
    /// `received`, `inspected`, `parsed`, `reconciled` or `failed`.
    pub state: String,
    /// When the archive arrived. The listing follows this time.
    pub received_at: WireTimestamp,
    /// The size of the archive.
    pub size_bytes: i64,
    /// Why the import failed.
    pub failure: Option<String>,
    /// What the parser found, or `null` before it ran.
    pub records: Option<InstagramExportRecords>,
    /// How the export compares with the captures, or `null` before that was checked.
    pub completeness: Option<InstagramExportCompleteness>,
}

/// What a data export brought.
#[derive(Debug, schemars::JsonSchema)]
#[schemars(transform = every_member)]
pub struct InstagramExportRecords {
    /// Entries that are posts.
    pub posts: i64,
    /// Entries that were kept and not understood.
    pub unknown_records: i64,
    /// Files that no parser reads.
    pub unknown_sections: i64,
}

/// How a data export compares with the captures of the user.
#[derive(Debug, schemars::JsonSchema)]
#[schemars(transform = every_member)]
pub struct InstagramExportCompleteness {
    /// Posts in the export and in the captures.
    pub matched: i64,
    /// Posts only in the export.
    pub export_only: i64,
    /// Captured posts that the export does not name.
    pub capture_only: i64,
    /// Captures without an identity to compare.
    pub not_comparable: i64,
    /// The categories found in the archive.
    pub categories: Vec<String>,
    /// Codes of what the import did not understand.
    pub warnings: Vec<String>,
    /// What the comparison does not prove. A client shows it with the counts.
    pub disclaimer: String,
}

const TAG: &str = "instagram";

const NO_ROUTE: &str = "This deployment does not serve the route.";
const POSTS_ANSWERS: &[ResponseDoc] = &answers("InstagramListedPostPage", NO_ROUTE);
const POST_ANSWERS: &[ResponseDoc] = &answers("InstagramPost", "The user has no such post.");
const EXPORTS_ANSWERS: &[ResponseDoc] = &answers("InstagramDataExportPage", NO_ROUTE);
const EXPORT_ANSWERS: &[ResponseDoc] =
    &answers("InstagramDataExport", "The user has no such data export.");

pub(super) const DOCS: [RouteDoc; 4] = [
    read(
        "/v1/instagram/posts",
        "listInstagramPosts",
        "List the archived posts",
        "The captured and imported posts, newest first. A post that the user captured and also imported is two entries.",
        TAG,
        &[LIMIT, CURSOR],
        POSTS_ANSWERS,
    ),
    read(
        "/v1/instagram/posts/{source_id}",
        "readInstagramPost",
        "Read one post",
        "One archived post of the user.",
        TAG,
        &[id("source_id", "The `source_id` of a post.")],
        POST_ANSWERS,
    ),
    read(
        "/v1/instagram/data-exports",
        "listInstagramDataExports",
        "List the data exports",
        "The data exports that the user sent, the one that arrived last first.",
        TAG,
        &[LIMIT, CURSOR],
        EXPORTS_ANSWERS,
    ),
    read(
        "/v1/instagram/data-exports/{data_export_id}",
        "readInstagramDataExport",
        "Read one data export",
        "One data export, and what its import found.",
        TAG,
        &[id("data_export_id", "The identity of a data export.")],
        EXPORT_ANSWERS,
    ),
];

pub(super) fn register(generator: &mut schemars::SchemaGenerator) {
    generator.subschema_for::<Page<InstagramListedPost>>();
    generator.subschema_for::<InstagramPost>();
    generator.subschema_for::<Page<InstagramDataExport>>();
}
