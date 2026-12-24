//! How the routes of [`crate::browser_sessions`] are described in the generated `OpenAPI` document.

use platform_api_doc::{In, Method, Parameter, Payload, ResponseDoc, RouteDoc, Security};

pub(crate) const WEB_REQUEST: Parameter = Parameter {
    name: "X-Ratatoskr-Web-Request",
    location: In::Header,
    required: true,
    format: None,
    description: "Always `1`. Another origin cannot send it without a CORS preflight, which Edge \
                  never answers.",
};

pub(crate) const ORIGIN: Parameter = Parameter {
    name: "Origin",
    location: In::Header,
    required: true,
    format: None,
    description: "The configured web origin, exactly. The browser sets it.",
};

pub(crate) const fn failure(status: u16, description: &'static str) -> ResponseDoc {
    ResponseDoc {
        status,
        description,
        payload: Some(Payload::Json("ErrorEnvelope")),
    }
}

pub(crate) const UNREADABLE: ResponseDoc = failure(400, "The body is not readable.");
pub(crate) const FORGED: ResponseDoc = failure(
    403,
    "The request header is missing, or the origin is not the web origin. Nothing was changed.",
);
const ABSENT: ResponseDoc = failure(404, "This deployment has no web origin.");
pub(crate) const TIMEOUT: ResponseDoc = failure(
    504,
    "A dependency did not answer in time. Nothing was changed.",
);

/// How the code route is described.
pub const CODE_DOC: RouteDoc = RouteDoc {
    method: Method::Post,
    path: "/v1/sessions/browser/codes",
    operation_id: "issueBrowserSignInCode",
    summary: "Get a one-time browser sign-in code for a linked Telegram user",
    description: "\
For `ratatoskr-telegram` alone: it takes the signed assertion of `POST /v1/sessions/telegram`, and \
answers with a code that the bot shows to the person. The code opens one browser session, expires \
after five minutes, and replaces the code before it.\n\n\
This route links no account and creates no user. A Telegram account that is not linked to an active \
user gets 404; it is linked by its first `POST /v1/sessions/telegram`.",
    tag: "sessions",
    security: Security::None,
    parameters: &[],
    request: Some(Payload::Json("ExchangeAssertion")),
    responses: &[
        ResponseDoc {
            status: 201,
            description: "The code. It appears in this response and nowhere else.",
            payload: Some(Payload::Json("BrowserCodeIssued")),
        },
        UNREADABLE,
        failure(
            401,
            "The assertion was not believed, for a reason this API does not disclose.",
        ),
        failure(
            404,
            "`platform.resource.not_found`: the account is not linked to an active user. \
             `platform.route.not_found`: this deployment has no web origin.",
        ),
        failure(429, "More than five codes in a minute for this user."),
        TIMEOUT,
    ],
};

/// How the sign-in route is described.
pub const OPEN_DOC: RouteDoc = RouteDoc {
    method: Method::Post,
    path: "/v1/sessions/browser",
    operation_id: "openBrowserSession",
    summary: "Exchange a sign-in code for a browser session",
    description: "\
Sets the session cookie `__Host-ratatoskr-session` (`HttpOnly`, `Secure`, `SameSite=Strict`, \
host-only). The credential is in the cookie and never in a body. The session ends after seven days \
without a refresh, and 30 days after the sign-in at the latest.\n\n\
A session that the cookie of the request still names is revoked. A wrong, used, replaced or expired \
code gets one refusal.",
    tag: "sessions",
    security: Security::None,
    parameters: &[WEB_REQUEST, ORIGIN],
    request: Some(Payload::Json("OpenBrowserSession")),
    responses: &[
        ResponseDoc {
            status: 201,
            description: "Signed in. `Set-Cookie` carries the credential.",
            payload: Some(Payload::Json("BrowserSession")),
        },
        UNREADABLE,
        failure(401, "The code opens no session."),
        FORGED,
        ABSENT,
        failure(
            429,
            "Too many sign-in attempts at this server. Retry later.",
        ),
        TIMEOUT,
    ],
};

/// How the refresh route is described.
pub const REFRESH_DOC: RouteDoc = RouteDoc {
    method: Method::Post,
    path: "/v1/sessions/browser/refresh",
    operation_id: "refreshBrowserSession",
    summary: "Extend the browser session and replace its cookie",
    description: "\
Replaces the credential of the session in the cookie; the old one stops working at once. \
`issued_at` stays the time of the sign-in, and `expires_at` never passes 30 days after it.\n\n\
A 401 does not clear the cookie: when two tabs refresh at the same moment, the second one gets the \
401 while the browser already holds the new cookie. Repeat the original request once before you show \
the sign-in page.",
    tag: "sessions",
    security: Security::BrowserSession,
    parameters: &[WEB_REQUEST, ORIGIN],
    request: None,
    responses: &[
        ResponseDoc {
            status: 200,
            description: "The same session. `Set-Cookie` carries its new credential.",
            payload: Some(Payload::Json("BrowserSession")),
        },
        failure(401, "The cookie is absent or authenticates nothing."),
        FORGED,
        ABSENT,
        failure(429, "The allowance of this user is spent."),
        TIMEOUT,
    ],
};

/// How the sign-out route is described.
pub const SIGN_OUT_DOC: RouteDoc = RouteDoc {
    method: Method::Delete,
    path: "/v1/sessions/browser",
    operation_id: "closeBrowserSession",
    summary: "Sign this browser out",
    description: "\
Revokes the session in the cookie and clears the cookie. A repeat, and a cookie that names no live \
session, get the same answer.",
    tag: "sessions",
    security: Security::BrowserSession,
    parameters: &[WEB_REQUEST, ORIGIN],
    request: None,
    responses: &[
        ResponseDoc {
            status: 204,
            description: "Signed out. `Set-Cookie` clears the cookie.",
            payload: None,
        },
        FORGED,
        ABSENT,
        TIMEOUT,
    ],
};
