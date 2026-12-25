//! The reads below `/v1/x`: `docs/specs/read-routes.md` of `ratatoskr-x`.

use platform_api_doc::{ResponseDoc, RouteDoc};
use ratatoskr_identifiers::WireTimestamp;
use uuid::Uuid;

use super::{CURSOR, LIMIT, Page, answers, every_member, id, read};

/// One post in the listing.
#[derive(Debug, schemars::JsonSchema)]
#[schemars(transform = every_member)]
pub struct XListedPost {
    /// The identity of the post, also for the way to its analysis. A post that the user bookmarked and
    /// also captured is two entries with two identities.
    pub source_id: Uuid,
    /// The link to the post.
    pub permalink: String,
    /// The handle that X or the captured link gave.
    pub author: Option<String>,
    /// When the author published the post, or `null` when X did not say it to this user.
    pub published_at: Option<WireTimestamp>,
    /// When the post came into the archive. For a bookmark it is the start of the scan that found it, not
    /// the time when the user saved it. The listing follows this time.
    pub collected_at: WireTimestamp,
    /// Always empty today, because the service records no media of a post yet.
    pub media: Vec<serde_json::Value>,
    /// How the post came into the archive.
    pub acquisition: XAcquisition,
    /// What the scans saw of the bookmark, or `null` for a captured post.
    pub bookmark: Option<XBookmark>,
    /// The newest observation of the post at X.
    pub availability: XAvailability,
    /// The first 280 characters of the text, or `null` for a link that nobody has read.
    pub excerpt: Option<String>,
}

/// One post.
#[derive(Debug, schemars::JsonSchema)]
#[schemars(transform = every_member)]
pub struct XPost {
    /// The identity of the post, also for the way to its analysis. A post that the user bookmarked and
    /// also captured is two entries with two identities.
    pub source_id: Uuid,
    /// The link to the post.
    pub permalink: String,
    /// The handle that X or the captured link gave.
    pub author: Option<String>,
    /// When the author published the post, or `null` when X did not say it to this user.
    pub published_at: Option<WireTimestamp>,
    /// When the post came into the archive. For a bookmark it is the start of the scan that found it, not
    /// the time when the user saved it. The listing follows this time.
    pub collected_at: WireTimestamp,
    /// Always empty today, because the service records no media of a post yet.
    pub media: Vec<serde_json::Value>,
    /// How the post came into the archive.
    pub acquisition: XAcquisition,
    /// What the scans saw of the bookmark, or `null` for a captured post.
    pub bookmark: Option<XBookmark>,
    /// The newest observation of the post at X.
    pub availability: XAvailability,
    /// The whole text, as plain text and not as markup, or `null` for a link that nobody has read.
    pub text: Option<String>,
}

/// How a post came into the archive, and what that proves.
#[derive(Debug, schemars::JsonSchema)]
#[schemars(transform = every_member)]
pub struct XAcquisition {
    /// `official_api` for a bookmark, `browser_extension` or `sent_link` for a captured post.
    pub method: String,
    /// `authoritative_platform_state` for a bookmark, `explicit_user_capture` for a captured post. The
    /// second does not say that the post is a bookmark at X.
    pub saved_authority: String,
}

/// What the scans of the bookmark list saw. X does not say when the user saved a bookmark.
#[derive(Debug, schemars::JsonSchema)]
#[schemars(transform = every_member)]
pub struct XBookmark {
    /// When a scan saw the bookmark for the first time.
    pub first_observed_saved_at: WireTimestamp,
    /// When a scan saw it for the last time.
    pub last_observed_saved_at: WireTimestamp,
    /// When a scan saw that the bookmark is gone, or `null` while it is there. The post stays in the
    /// listing.
    pub observed_removed_at: Option<WireTimestamp>,
}

/// The newest observation of a post. It does not say that the post is there now.
#[derive(Debug, schemars::JsonSchema)]
#[schemars(transform = every_member)]
pub struct XAvailability {
    /// `available`, or `unknown` for a link that nobody has read.
    pub state: String,
    /// When it was observed.
    pub observed_at: Option<WireTimestamp>,
}

const TAG: &str = "x";

const POSTS_ANSWERS: &[ResponseDoc] = &answers(
    "XListedPostPage",
    "This deployment does not serve the route.",
);
const POST_ANSWERS: &[ResponseDoc] = &answers("XPost", "The user has no such post.");

pub(super) const DOCS: [RouteDoc; 2] = [
    read(
        "/v1/x/posts",
        "listXPosts",
        "List the archived posts",
        "The bookmarked and captured posts, the one that came into the archive last first.",
        TAG,
        &[LIMIT, CURSOR],
        POSTS_ANSWERS,
    ),
    read(
        "/v1/x/posts/{source_id}",
        "readXPost",
        "Read one post",
        "One archived post of the user.",
        TAG,
        &[id("source_id", "The `source_id` of a post.")],
        POST_ANSWERS,
    ),
];

pub(super) fn register(generator: &mut schemars::SchemaGenerator) {
    generator.subschema_for::<Page<XListedPost>>();
    generator.subschema_for::<XPost>();
}
