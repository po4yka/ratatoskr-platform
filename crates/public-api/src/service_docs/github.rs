//! The reads below `/v1/gh`: `docs/specs/catalog-read-api.md` of `ratatoskr-github`.

use platform_api_doc::{In, Parameter, ResponseDoc, RouteDoc};
use ratatoskr_github_contracts::GitHubAccountRef;
use ratatoskr_identifiers::WireTimestamp;
use uuid::Uuid;

use super::{CURSOR, LIMIT, Page, answers, every_member, id, parameter, read};

/// One repository of the user.
#[derive(Debug, schemars::JsonSchema)]
#[schemars(transform = every_member)]
pub struct GithubRepository {
    /// The identity in the catalog.
    pub id: Uuid,
    /// The identity with which the library names the repository, for the way to its analysis.
    pub source_id: Uuid,
    /// The number that GitHub gave.
    pub github_repository_numeric_id: i64,
    /// Owner and name, as plain text. The last known name while GitHub gives none.
    pub full_name: Option<String>,
    /// The description at GitHub, as plain text that can contain markup.
    pub description: Option<String>,
    /// The main language.
    pub language: Option<String>,
    /// Stars at `fetched_at`.
    pub stars: Option<i64>,
    /// Forks at `fetched_at`.
    pub forks: Option<i64>,
    /// Whether the user stars it now.
    pub starred: bool,
    /// When the user starred it.
    pub starred_at: Option<WireTimestamp>,
    /// Whether the user has a watch on it.
    pub tracked: bool,
    /// The star lists of the user that hold it.
    pub lists: Vec<GithubListReference>,
    /// When it entered the catalog of the user. The listing follows this time.
    pub added_at: WireTimestamp,
    /// The last push.
    pub pushed_at: Option<WireTimestamp>,
    /// When GitHub gave these facts, or `null` while only a star list named the repository.
    pub fetched_at: Option<WireTimestamp>,
    /// The newest analysis request of the user, or `null` when there was none.
    pub analysis: Option<GithubAnalysisRequest>,
}

/// A star list that holds a repository.
#[derive(Debug, schemars::JsonSchema)]
#[schemars(transform = every_member)]
pub struct GithubListReference {
    /// The identity of the list.
    pub id: Uuid,
    /// Its name, as plain text.
    pub name: String,
}

/// How far the analysis of a repository is.
#[derive(Debug, schemars::JsonSchema)]
#[schemars(transform = every_member)]
pub struct GithubAnalysisRequest {
    /// `queued`, `pending`, `completed` or `failed`.
    pub status: String,
    /// Why it failed.
    pub failure_code: Option<String>,
    /// When it was requested.
    pub requested_at: WireTimestamp,
    /// When it ended.
    pub finished_at: Option<WireTimestamp>,
}

/// One star list of the user.
#[derive(Debug, schemars::JsonSchema)]
#[schemars(transform = every_member)]
pub struct GithubList {
    /// The identity of the list.
    pub id: Uuid,
    /// Its name, as plain text.
    pub name: String,
    /// How many repositories it holds.
    pub repository_count: i64,
    /// When the catalog first saw it. The listing follows this time.
    pub first_observed_at: WireTimestamp,
}

/// The GitHub account of the user and the state of its synchronization.
#[derive(Debug, schemars::JsonSchema)]
#[schemars(transform = every_member)]
pub struct GithubAccount {
    /// The value for `account_ref` of a `star` or an `unstar`. It is `null` unless `status` is
    /// `connected`.
    pub account_ref: Option<GitHubAccountRef>,
    /// The login at GitHub.
    pub login: Option<String>,
    /// `connected` or `reauthorization_required`.
    pub status: String,
    /// The permissions that the token does not have.
    pub missing_permissions: Vec<String>,
    /// The permissions that could not be checked.
    pub unverified_permissions: Vec<String>,
    /// The last run of each synchronization.
    pub syncs: GithubSyncs,
}

/// The last run of each synchronization. One is `null` until a run ended.
#[derive(Debug, schemars::JsonSchema)]
#[schemars(transform = every_member)]
pub struct GithubSyncs {
    /// All stars.
    pub full: Option<GithubSync>,
    /// The new stars.
    pub incremental: Option<GithubSync>,
    /// The star lists.
    pub star_lists: Option<GithubSync>,
}

/// One synchronization that ended.
#[derive(Debug, schemars::JsonSchema)]
#[schemars(transform = every_member)]
pub struct GithubSync {
    /// `completed`, `failed` or `cancelled`.
    pub status: String,
    /// When it ended.
    pub ended_at: WireTimestamp,
    /// The end of the last run that completed.
    pub last_completed_at: Option<WireTimestamp>,
    /// Why it failed: `token_refused`, `access_refused`, `provider_unavailable`, `ordering_gap` or
    /// `list_too_large`.
    pub failure_code: Option<String>,
    /// The star list that was too large.
    pub failed_list_name: Option<String>,
    /// What the run did not bring up to date: `stars`, `removed_stars`, `star_lists` or
    /// `empty_star_lists`.
    pub left_out: Vec<String>,
}

const TAG: &str = "github";

const REPOSITORIES: &[Parameter] = &[
    parameter(
        "relation",
        In::Query,
        None,
        "`starred` or `tracked`: only the repositories with this relation.",
    ),
    parameter(
        "list_id",
        In::Query,
        Some("uuid"),
        "Only the repositories of this star list.",
    ),
    LIMIT,
    CURSOR,
];
const REPOSITORIES_ANSWERS: &[ResponseDoc] = &answers(
    "GithubRepositoryPage",
    "The user has no star list with this `list_id`.",
);
const REPOSITORY_ANSWERS: &[ResponseDoc] =
    &answers("GithubRepository", "The user has no such repository.");
const LISTS_ANSWERS: &[ResponseDoc] = &answers(
    "GithubListPage",
    "This deployment does not serve the route.",
);
const ACCOUNT_ANSWERS: &[ResponseDoc] =
    &answers("GithubAccount", "The user has connected no GitHub account.");

pub(super) const DOCS: [RouteDoc; 4] = [
    read(
        "/v1/gh/repositories",
        "listGithubRepositories",
        "List the user's repositories",
        "The repositories that the user stars, tracks or has in a star list, the newest in the catalog first. Both filters hold when both are given.",
        TAG,
        REPOSITORIES,
        REPOSITORIES_ANSWERS,
    ),
    read(
        "/v1/gh/repositories/{id}",
        "readGithubRepository",
        "Read one repository",
        "One repository of the user, with its state at GitHub and the state of its analysis.",
        TAG,
        &[id("id", "The `id` of a repository of the listing.")],
        REPOSITORY_ANSWERS,
    ),
    read(
        "/v1/gh/lists",
        "listGithubLists",
        "List the user's star lists",
        "The star lists at GitHub, the one that the catalog saw last first. A list without repositories at the synchronization is not known.",
        TAG,
        &[LIMIT, CURSOR],
        LISTS_ANSWERS,
    ),
    read(
        "/v1/gh/account",
        "readGithubAccount",
        "Read the GitHub account",
        "The connected account, the permissions that its token lacks, and how its last synchronizations ended.",
        TAG,
        &[],
        ACCOUNT_ANSWERS,
    ),
];

pub(super) fn register(generator: &mut schemars::SchemaGenerator) {
    generator.subschema_for::<Page<GithubRepository>>();
    generator.subschema_for::<Page<GithubList>>();
    generator.subschema_for::<GithubAccount>();
}
