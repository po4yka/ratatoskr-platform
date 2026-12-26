//! The `OpenAPI` description of the routes in `feeds`.

use platform_api_doc::{In, Method, Parameter, Payload, ResponseDoc, RouteDoc, Security};

const FEED_ID: Parameter = Parameter {
    name: "feed_id",
    location: In::Path,
    required: true,
    format: Some("uuid"),
    description: "The identity of a subscription of the caller.",
};
const ENTRY_ID: Parameter = Parameter {
    name: "entry_id",
    location: In::Path,
    required: true,
    format: Some("uuid"),
    description: "The identity of an entry of that feed.",
};
const LIMIT: Parameter = Parameter {
    name: "limit",
    location: In::Query,
    required: false,
    format: Some("uint32"),
    description: "Page size from 1 through 100; defaults to 25.",
};
const OFFSET: Parameter = Parameter {
    name: "offset",
    location: In::Query,
    required: false,
    format: Some("uint64"),
    description: "Non-negative zero-based page offset; defaults to 0.",
};
const STATE: Parameter = Parameter {
    name: "state",
    location: In::Query,
    required: false,
    format: None,
    description: "Only entries in this state: `known`, `waiting`, `skipped` or `captured`.",
};
const CURSOR: Parameter = Parameter {
    name: "cursor",
    location: In::Query,
    required: false,
    format: None,
    description: "Opaque continuation cursor from the previous page.",
};

/// `GET /v1/feeds`.
pub(crate) const LIST_DOC: RouteDoc = RouteDoc {
    method: Method::Get,
    path: "/v1/feeds",
    operation_id: "listFeeds",
    summary: "List the feed subscriptions",
    description: "Returns a bounded page of the caller's subscriptions, the newest first, with the automatic captures of the current day in UTC.",
    tag: "feeds",
    security: Security::Session,
    parameters: &[LIMIT, OFFSET],
    request: None,
    responses: &[
        ResponseDoc {
            status: 200,
            description: "A bounded page of subscriptions.",
            payload: Some(Payload::Json("FeedPage")),
        },
        ResponseDoc {
            status: 400,
            description: "The page bounds are not valid, or a parameter is unknown.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 401,
            description: "The session does not authenticate here.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 429,
            description: "The caller has spent its request allowance.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 504,
            description: "The database did not answer in time.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
    ],
};

/// `POST /v1/feeds`.
pub(crate) const ADD_DOC: RouteDoc = RouteDoc {
    method: Method::Post,
    path: "/v1/feeds",
    operation_id: "addFeed",
    summary: "Subscribe to a feed",
    description: "Subscribes the caller to a feed, or to the feed that a site names. The answer does not wait for the first read: the subscription is `pending` until that ends. It is `choosing` when the address names several feeds, and `paused` with the reason `no_feed` when it leads to none. Platform captures new entries without a further step, within the bounds of the day. The entries that are there already become `known` and are not captured, except the newest few that the request asks for. The same address again changes nothing and returns the subscription that exists, so the request can be repeated.",
    tag: "feeds",
    security: Security::Session,
    parameters: &[],
    request: Some(Payload::Json("AddFeed")),
    responses: &[
        ResponseDoc {
            status: 200,
            description: "The caller has this address already. Nothing changed.",
            payload: Some(Payload::Json("Feed")),
        },
        ResponseDoc {
            status: 201,
            description: "The new subscription.",
            payload: Some(Payload::Json("Feed")),
        },
        ResponseDoc {
            status: 400,
            description: "The address is no web address, or has a user name, a password or a port other than 80 and 443, a member is out of its bounds, or a member is unknown.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 401,
            description: "The session does not authenticate here.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 409,
            description: "`platform.feed.limit_reached`: the caller has 200 subscriptions.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 429,
            description: "The caller has spent its request allowance.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 503,
            description: "This deployment reads no feeds.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 504,
            description: "The database did not answer in time.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
    ],
};

/// `POST /v1/feeds/import`.
pub(crate) const IMPORT_DOC: RouteDoc = RouteDoc {
    method: Method::Post,
    path: "/v1/feeds/import",
    operation_id: "importFeeds",
    summary: "Import the subscriptions of another reader",
    description: "Takes an OPML document as other feed readers export it, in UTF-8, as the raw body with any `Content-Type`, and subscribes the caller to each `xmlUrl` in the order of the document while there is room. Titles and folders are not kept. Nothing of the entries that are there already is captured. The new subscriptions are `pending`, and Platform reads them one after another. The same document again adds nothing.",
    tag: "feeds",
    security: Security::Session,
    parameters: &[],
    request: Some(Payload::Binary),
    responses: &[
        ResponseDoc {
            status: 200,
            description: "What became of the feeds of the document.",
            payload: Some(Payload::Json("FeedImport")),
        },
        ResponseDoc {
            status: 400,
            description: "The document is no complete OPML in UTF-8. No feed was added.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 401,
            description: "The session does not authenticate here.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 413,
            description: "The document is above the limit of a request body, 1 MiB by default.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 429,
            description: "The caller has spent its request allowance.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 503,
            description: "This deployment reads no feeds.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 504,
            description: "The database did not answer in time.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
    ],
};

/// `GET /v1/feeds/{feed_id}`.
pub(crate) const READ_DOC: RouteDoc = RouteDoc {
    method: Method::Get,
    path: "/v1/feeds/{feed_id}",
    operation_id: "readFeed",
    summary: "Read a feed subscription",
    description: "Returns one subscription of the caller.",
    tag: "feeds",
    security: Security::Session,
    parameters: &[FEED_ID],
    request: None,
    responses: &[
        ResponseDoc {
            status: 200,
            description: "The subscription.",
            payload: Some(Payload::Json("Feed")),
        },
        ResponseDoc {
            status: 400,
            description: "The identity is not valid.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 401,
            description: "The session does not authenticate here.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 404,
            description: "The caller has no such feed.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 429,
            description: "The caller has spent its request allowance.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 504,
            description: "The database did not answer in time.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
    ],
};

/// `PATCH /v1/feeds/{feed_id}`.
pub(crate) const CHANGE_DOC: RouteDoc = RouteDoc {
    method: Method::Patch,
    path: "/v1/feeds/{feed_id}",
    operation_id: "changeFeed",
    summary: "Change a feed subscription",
    description: "Changes the title, the bound of the day or the pause, or chooses one of the `candidates` of the feed. A choice that the caller has as another subscription pauses this one with the reason `duplicate`. The end of a pause that Platform set reads the feed at once and forgets its failures.",
    tag: "feeds",
    security: Security::Session,
    parameters: &[FEED_ID],
    request: Some(Payload::Json("ChangeFeed")),
    responses: &[
        ResponseDoc {
            status: 200,
            description: "The subscription after the change.",
            payload: Some(Payload::Json("Feed")),
        },
        ResponseDoc {
            status: 400,
            description: "A member is out of its bounds or unknown, or `feed_url` is not one of the `candidates`.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 401,
            description: "The session does not authenticate here.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 404,
            description: "The caller has no such feed.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 429,
            description: "The caller has spent its request allowance.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 504,
            description: "The database did not answer in time.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
    ],
};

/// `DELETE /v1/feeds/{feed_id}`.
pub(crate) const REMOVE_DOC: RouteDoc = RouteDoc {
    method: Method::Delete,
    path: "/v1/feeds/{feed_id}",
    operation_id: "removeFeed",
    summary: "End a feed subscription",
    description: "Ends the subscription and forgets its entries. What was captured from them stays in the library, and captures that run go on.",
    tag: "feeds",
    security: Security::Session,
    parameters: &[FEED_ID],
    request: None,
    responses: &[
        ResponseDoc {
            status: 204,
            description: "The subscription has ended.",
            payload: None,
        },
        ResponseDoc {
            status: 400,
            description: "The identity is not valid.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 401,
            description: "The session does not authenticate here.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 404,
            description: "The caller has no such feed.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 429,
            description: "The caller has spent its request allowance.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 504,
            description: "The database did not answer in time.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
    ],
};

/// `GET /v1/feeds/{feed_id}/entries`.
pub(crate) const ENTRIES_DOC: RouteDoc = RouteDoc {
    method: Method::Get,
    path: "/v1/feeds/{feed_id}/entries",
    operation_id: "listFeedEntries",
    summary: "List the entries of a feed",
    description: "Returns a bounded page of what Platform saw in the feed, the newest first, with the state of each entry.",
    tag: "feeds",
    security: Security::Session,
    parameters: &[FEED_ID, STATE, LIMIT, CURSOR],
    request: None,
    responses: &[
        ResponseDoc {
            status: 200,
            description: "A bounded page of entries.",
            payload: Some(Payload::Json("FeedEntryPage")),
        },
        ResponseDoc {
            status: 400,
            description: "The state, the page size or the cursor is not valid.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 401,
            description: "The session does not authenticate here.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 404,
            description: "The caller has no such feed.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 429,
            description: "The caller has spent its request allowance.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 504,
            description: "The database did not answer in time.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
    ],
};

/// `POST /v1/feeds/{feed_id}/entries/{entry_id}/capture`.
pub(crate) const CAPTURE_DOC: RouteDoc = RouteDoc {
    method: Method::Post,
    path: "/v1/feeds/{feed_id}/entries/{entry_id}/capture",
    operation_id: "captureFeedEntry",
    summary: "Capture an entry of a feed",
    description: "Captures the page of the entry like a sent link, whatever the state of the entry is. It does not count for the bounds of the day. A repeat returns the same operation, unless that one failed or was cancelled. A failure raises no notification: the entry shows it.",
    tag: "feeds",
    security: Security::Session,
    parameters: &[FEED_ID, ENTRY_ID],
    request: None,
    responses: &[
        ResponseDoc {
            status: 202,
            description: "The operation of the capture.",
            payload: Some(Payload::Json("FeedEntryCapture")),
        },
        ResponseDoc {
            status: 400,
            description: "An identity is not valid.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 401,
            description: "The session does not authenticate here.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 404,
            description: "The caller has no such feed, or the feed has no such entry.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 429,
            description: "The caller has spent its request allowance.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 504,
            description: "The database did not answer in time.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
    ],
};
