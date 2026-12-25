//! The preview of a repository and the confirmed action on it, below `/v1/gh`:
//! `docs/specs/repository-interaction-api.md` of `ratatoskr-github`.

use platform_api_doc::{Method, Payload, ResponseDoc, RouteDoc, Security};
use ratatoskr_github_contracts::{
    GitHubAccountRef, RepositoryActionCapability, RepositoryActionRequest, RepositoryActionResult,
    RepositoryDescription, RepositoryLanguage, RepositoryPreviewRequest, RepositoryPreviewTarget,
};

use super::{every_member, refusal};

// Not the type of the contract, which reads a missing member and `null` alike and so calls it
// optional. The service always writes the member.
/// A repository at GitHub, before the user acts on it.
#[derive(Debug, schemars::JsonSchema)]
#[schemars(transform = every_member)]
pub struct GithubRepositoryPreview {
    /// The repository. An action names it with the same three members.
    pub target: RepositoryPreviewTarget,
    /// The description at GitHub, as plain text that can contain markup.
    pub description: Option<RepositoryDescription>,
    /// Stars now.
    pub stargazer_count: u64,
    /// The main language.
    pub primary_language: Option<RepositoryLanguage>,
    /// The account that would give the star. It is there exactly when `available_actions` has `star`.
    pub account_ref: Option<GitHubAccountRef>,
    /// What the user can do with the repository.
    pub available_actions: Vec<RepositoryActionCapability>,
}

const fn answer(payload: &'static str, description: &'static str) -> ResponseDoc {
    ResponseDoc {
        status: 200,
        description,
        payload: Some(Payload::Json(payload)),
    }
}

const NO_CREDENTIAL: ResponseDoc = refusal(
    401,
    "No credential, or one that does not authenticate here.",
);
const TOO_LARGE: ResponseDoc = refusal(413, "The body is larger than Edge relays.");
const NOT_RELAYED: ResponseDoc = refusal(502, "The service gave an answer that Edge cannot relay.");

const PREVIEW_ANSWERS: &[ResponseDoc] = &[
    answer("GithubRepositoryPreview", "The repository."),
    refusal(
        400,
        "The body breaks its rules, or the URL is not one of a repository.",
    ),
    NO_CREDENTIAL,
    refusal(
        404,
        "GitHub shows no such repository to the user, or it has another name now.",
    ),
    TOO_LARGE,
    refusal(
        429,
        "The caller or the GitHub account has spent its allowance.",
    ),
    NOT_RELAYED,
    refusal(
        503,
        "The service, its database or GitHub is not there now. Try again later.",
    ),
    refusal(504, "The service did not answer in time."),
];

const ACTION_ANSWERS: &[ResponseDoc] = &[
    answer(
        "RepositoryActionResult",
        "What became of each step. This is the answer also when steps were refused or failed, so read `aggregate`.",
    ),
    refusal(
        400,
        "The body breaks its rules: `star` needs `account_ref`, and the other modes refuse it.",
    ),
    NO_CREDENTIAL,
    refusal(404, "This deployment does not serve the route."),
    refusal(
        409,
        "The `idempotency_key` belongs to another request, or to one that has no recorded result.",
    ),
    TOO_LARGE,
    refusal(429, "The caller has spent its allowance."),
    NOT_RELAYED,
    refusal(
        503,
        "The service is not there or cannot use its database now. Try again later.",
    ),
    refusal(
        504,
        "The service did not answer in time. Steps can have been done all the same: a repeat with a new key stars and tracks nothing twice.",
    ),
];

const fn write(
    path: &'static str,
    operation_id: &'static str,
    summary: &'static str,
    description: &'static str,
    request: &'static str,
    responses: &'static [ResponseDoc],
) -> RouteDoc {
    RouteDoc {
        method: Method::Post,
        path,
        operation_id,
        summary,
        description,
        tag: "github",
        security: Security::Session,
        parameters: &[],
        request: Some(Payload::Json(request)),
        responses,
    }
}

pub(super) const DOCS: [RouteDoc; 2] = [
    write(
        "/v1/gh/repositories/preview",
        "previewGithubRepository",
        "Look at a repository before an action",
        "Reads the repository at GitHub and changes nothing. The URL is exactly `https://github.com/<owner>/<repository>`. Show the answer to the user and ask for a confirmation before an action.",
        "RepositoryPreviewRequest",
        PREVIEW_ANSWERS,
    ),
    write(
        "/v1/gh/repositories/actions",
        "actOnGithubRepository",
        "Add, track or star a repository",
        "`metadata` brings the repository into the catalog. `track` also watches it for the user and asks for its backup. `star` stars it at GitHub with the account of the preview and asks for its backup. The service does not take `untrack` and `unstar` yet. `target` is the one of the preview. Send the request only after the user confirmed that repository: `confirmation_evidence_ref` names this confirmation, for example `web-confirmation:<uuid>`. The idempotency key is the member `idempotency_key` of the body, not a header: the same request with the same key gives the recorded result again, also a failed one, so a new attempt needs a new key. The answer tells what became of each step. A step has a `reason` only when its `status` is `refused`, `failed` or `skipped`. An `accepted` backup is a wish that was taken, not a backup that exists.",
        "RepositoryActionRequest",
        ACTION_ANSWERS,
    ),
];

pub(super) fn register(generator: &mut schemars::SchemaGenerator) {
    generator.subschema_for::<RepositoryPreviewRequest>();
    generator.subschema_for::<GithubRepositoryPreview>();
    generator.subschema_for::<RepositoryActionRequest>();
    generator.subschema_for::<RepositoryActionResult>();
}
