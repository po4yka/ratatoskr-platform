//! How the routes of [`crate::passkeys`] are described in the generated `OpenAPI` document.

use platform_api_doc::{In, Method, Parameter, Payload, ResponseDoc, RouteDoc, Security};

use crate::browser_docs::{FORGED, ORIGIN, TIMEOUT, UNREADABLE, WEB_REQUEST, failure};

const ABSENT: ResponseDoc = failure(
    404,
    "`platform.route.not_found`: this deployment has no relying party id.",
);
const NO_SESSION: ResponseDoc = failure(401, "No credential, or one that does not authenticate.");
const LIMIT: ResponseDoc = failure(
    409,
    "`platform.passkey.limit_reached`: ten passkeys exist already.",
);

/// How the start of a registration is described.
pub const START_DOC: RouteDoc = RouteDoc {
    method: Method::Post,
    path: "/v1/passkeys/registrations",
    operation_id: "startPasskeyRegistration",
    summary: "Get the options to create a passkey with",
    description: "\
Pass `public_key` to `PublicKeyCredential.parseCreationOptionsFromJSON` and the result to \
`navigator.credentials.create()`, then send the new credential to `POST /v1/passkeys` from the same \
session within five minutes. A second call replaces the challenge of the first one.\n\n\
Only a browser session that signed in at most ten minutes ago may call it. A refresh is no sign-in. \
On `platform.auth.recent_sign_in_required` ask the person to sign in again.",
    tag: "passkeys",
    security: Security::BrowserSession,
    parameters: &[WEB_REQUEST, ORIGIN],
    request: None,
    responses: &[
        ResponseDoc {
            status: 201,
            description: "The options, with a challenge that works once.",
            payload: Some(Payload::Json("PasskeyRegistrationStarted")),
        },
        NO_SESSION,
        failure(
            403,
            "`platform.auth.recent_sign_in_required`: the sign-in is older than ten minutes. \
             `platform.auth.forbidden`: not a browser session, or a forged request.",
        ),
        ABSENT,
        LIMIT,
        failure(429, "The allowance of this user is spent."),
        TIMEOUT,
    ],
};

/// How the end of a registration is described.
pub const ADD_DOC: RouteDoc = RouteDoc {
    method: Method::Post,
    path: "/v1/passkeys",
    operation_id: "addPasskey",
    summary: "Store the passkey that the authenticator created",
    description: "\
Send `credential.toJSON()` and a name that the owner recognises. The challenge is used up by this \
call, accepted or not, except when the body itself or the name is not valid.",
    tag: "passkeys",
    security: Security::BrowserSession,
    parameters: &[WEB_REQUEST, ORIGIN],
    request: Some(Payload::Json("AddPasskey")),
    responses: &[
        ResponseDoc {
            status: 201,
            description: "The passkey signs its owner in from now on.",
            payload: Some(Payload::Json("PasskeySummary")),
        },
        failure(
            400,
            "The body or the name is not valid, no challenge of this session waits, or the \
             credential does not answer it. Start again.",
        ),
        NO_SESSION,
        FORGED,
        ABSENT,
        LIMIT,
        failure(429, "The allowance of this user is spent."),
        TIMEOUT,
    ],
};

/// How the listing is described.
pub const LIST_DOC: RouteDoc = RouteDoc {
    method: Method::Get,
    path: "/v1/passkeys",
    operation_id: "listPasskeys",
    summary: "List your passkeys",
    description: "Every passkey of the caller, oldest first. There are at most ten, so there are no pages.",
    tag: "passkeys",
    security: Security::Session,
    parameters: &[],
    request: None,
    responses: &[
        ResponseDoc {
            status: 200,
            description: "The passkeys.",
            payload: Some(Payload::Json("PasskeyList")),
        },
        NO_SESSION,
        ABSENT,
        failure(429, "The allowance of this user is spent."),
        TIMEOUT,
    ],
};

/// How the removal is described.
pub const REMOVE_DOC: RouteDoc = RouteDoc {
    method: Method::Delete,
    path: "/v1/passkeys/{passkey_id}",
    operation_id: "removePasskey",
    summary: "Remove one of your passkeys",
    description: "\
The passkey signs nobody in from now on. Sessions that it opened stay: end them with \
`DELETE /v1/sessions/{session_id}`. The last passkey can go as well, because the code from the bot \
always works.",
    tag: "passkeys",
    security: Security::Session,
    parameters: &[Parameter {
        name: "passkey_id",
        location: In::Path,
        required: true,
        format: Some("uuid"),
        description: "The passkey to remove.",
    }],
    request: None,
    responses: &[
        ResponseDoc {
            status: 204,
            description: "Removed.",
            payload: None,
        },
        NO_SESSION,
        failure(
            404,
            "`platform.resource.not_found`: no such passkey of yours. `platform.route.not_found`: \
             this deployment has no relying party id.",
        ),
        failure(429, "The allowance of this user is spent."),
        TIMEOUT,
    ],
};

/// How the sign-in challenge is described.
pub const CHALLENGE_DOC: RouteDoc = RouteDoc {
    method: Method::Post,
    path: "/v1/sessions/passkey/challenges",
    operation_id: "startPasskeySignIn",
    summary: "Get a challenge to sign in with a passkey",
    description: "\
Pass `public_key` to `PublicKeyCredential.parseRequestOptionsFromJSON` and the result to \
`navigator.credentials.get()`. It names no credential, so the browser offers the passkeys that it \
has for this site, also in the autofill of the sign-in page.",
    tag: "sessions",
    security: Security::None,
    parameters: &[WEB_REQUEST, ORIGIN],
    request: None,
    responses: &[
        ResponseDoc {
            status: 201,
            description: "The challenge. It works once and for five minutes.",
            payload: Some(Payload::Json("PasskeyChallenge")),
        },
        FORGED,
        ABSENT,
        failure(429, "Too many challenges at this server. Retry later."),
        TIMEOUT,
    ],
};

/// How the sign-in is described.
pub const SIGN_IN_DOC: RouteDoc = RouteDoc {
    method: Method::Post,
    path: "/v1/sessions/passkey",
    operation_id: "openPasskeySession",
    summary: "Sign in with a passkey",
    description: "\
Opens the same browser session, in the same cookie, as `POST /v1/sessions/browser`; refresh, sign-out \
and listing are the same as well. Send `credential.toJSON()` with the `challenge_id`. A session that \
the cookie of the request still names is revoked.",
    tag: "sessions",
    security: Security::None,
    parameters: &[WEB_REQUEST, ORIGIN],
    request: Some(Payload::Json("OpenPasskeySession")),
    responses: &[
        ResponseDoc {
            status: 201,
            description: "Signed in. `Set-Cookie` carries the credential.",
            payload: Some(Payload::Json("BrowserSession")),
        },
        UNREADABLE,
        failure(
            401,
            "The passkey signs nobody in, for a reason this API does not disclose. The challenge is \
             used up.",
        ),
        FORGED,
        ABSENT,
        failure(
            429,
            "Too many sign-in attempts at this server. Retry later.",
        ),
        TIMEOUT,
    ],
};
