//! The documentation of the routes with which a user deletes an item, brings a source back and asks for
//! a new analysis.

use platform_api_doc::{In, Method, Parameter, Payload, ResponseDoc, RouteDoc, Security};

const fn refusal(status: u16, description: &'static str) -> ResponseDoc {
    ResponseDoc {
        status,
        description,
        payload: Some(Payload::Json("ErrorEnvelope")),
    }
}

const fn operation(description: &'static str) -> ResponseDoc {
    ResponseDoc {
        status: 202,
        description,
        payload: Some(Payload::Json("CaptureAccepted")),
    }
}

const KEY: Parameter = Parameter {
    name: "Idempotency-Key",
    location: In::Header,
    required: true,
    format: None,
    description: "A key that the client makes for each click, 1 to 255 characters. The same request again gets the same operation.",
};
const ANALYSIS_ID: Parameter = Parameter {
    name: "analysis_id",
    location: In::Path,
    required: true,
    format: Some("uuid"),
    description: "The `analysis_id` of a library item.",
};

const NO_SESSION: ResponseDoc = refusal(401, "The session does not authenticate here.");
const KEY_TAKEN: ResponseDoc = refusal(
    409,
    "`platform.request.idempotency_conflict`: this key belongs to another request.",
);
const TOO_MANY: ResponseDoc = refusal(
    429,
    "Too many requests. `Retry-After` says when to come back.",
);
const INVALID_UPSTREAM: ResponseDoc = refusal(502, "Knowledge returned an invalid response.");
const NO_ANALYSIS: ResponseDoc = refusal(
    404,
    "The analysis is absent, was deleted or belongs to another principal.",
);

/// `DELETE /v1/library/items/{analysis_id}`.
pub(crate) const DELETE_ITEM_DOC: RouteDoc = RouteDoc {
    method: Method::Delete,
    path: "/v1/library/items/{analysis_id}",
    operation_id: "deleteLibraryItem",
    summary: "Delete an item from the library",
    description: "Deletes the source of the analysis from the library, with every analysis of it, the tags, the highlights and the places in collections. For an article, the page or the file goes too. Nothing is kept for an undo, and the operation cannot be cancelled. The item leaves the library at once in most cases. The operation has the stage `erasing_files` while the files of an article wait for other work of the extractor. What the source service has stays there.",
    tag: "library",
    security: Security::Session,
    parameters: &[ANALYSIS_ID, KEY],
    request: None,
    responses: &[
        operation("The operation of the deletion."),
        refusal(
            400,
            "No `Idempotency-Key`, the identifier is not a UUID, or a parameter is unknown.",
        ),
        NO_SESSION,
        NO_ANALYSIS,
        KEY_TAKEN,
        TOO_MANY,
        INVALID_UPSTREAM,
        refusal(
            503,
            "Knowledge is unavailable, or the item is an article and no extractor is configured. Nothing was stored.",
        ),
        refusal(
            504,
            "Knowledge exceeded its response budget. Nothing was stored.",
        ),
    ],
};

/// `DELETE /v1/library/captures/{operation_id}`.
pub(crate) const DELETE_CAPTURE_DOC: RouteDoc = RouteDoc {
    method: Method::Delete,
    path: "/v1/library/captures/{operation_id}",
    operation_id: "deleteLibraryCapture",
    summary: "Delete the item of a capture",
    description: "Deletes what a capture stored, also when it has no analysis. It is the same deletion as the one of an item, for a capture that ended with a document or a post.",
    tag: "library",
    security: Security::Session,
    parameters: &[
        Parameter {
            name: "operation_id",
            location: In::Path,
            required: true,
            format: Some("uuid"),
            description: "The operation of the capture.",
        },
        KEY,
    ],
    request: None,
    responses: &[
        operation("The operation of the deletion."),
        refusal(
            400,
            "No `Idempotency-Key`, the identifier is not a UUID, or a parameter is unknown.",
        ),
        NO_SESSION,
        refusal(
            404,
            "The capture is absent, stored nothing, was deleted or belongs to another principal.",
        ),
        refusal(
            409,
            "`platform.library.capture_running`: the capture did not end yet. `platform.request.idempotency_conflict`: this key belongs to another request.",
        ),
        TOO_MANY,
        refusal(
            503,
            "The capture stored a document, and no extractor is configured.",
        ),
    ],
};

/// `GET /v1/library/removals`.
pub(crate) const REMOVALS_DOC: RouteDoc = RouteDoc {
    method: Method::Get,
    path: "/v1/library/removals",
    operation_id: "listLibraryRemovals",
    summary: "List the captures whose item was deleted",
    description: "Returns the captures of the caller whose item left the library, in the order in which the items left. A client that shows captures keeps `next_cursor` and asks with it for what is new. No entry comes before a cursor that was given out.",
    tag: "library",
    security: Security::Session,
    parameters: &[
        Parameter {
            name: "cursor",
            location: In::Query,
            required: false,
            format: None,
            description: "The `next_cursor` of the last answer, unchanged. Absent for the first page.",
        },
        Parameter {
            name: "limit",
            location: In::Query,
            required: false,
            format: Some("int64"),
            description: "Page size from 1 through 100; defaults to 50.",
        },
    ],
    request: None,
    responses: &[
        ResponseDoc {
            status: 200,
            description: "One page. An empty one says that nothing is new.",
            payload: Some(Payload::Json("LibraryRemovalPage")),
        },
        refusal(400, "A parameter is wrong or unknown."),
        NO_SESSION,
        TOO_MANY,
    ],
};

/// `POST /v1/library/items/{analysis_id}/reanalysis`.
pub(crate) const REANALYSIS_DOC: RouteDoc = RouteDoc {
    method: Method::Post,
    path: "/v1/library/items/{analysis_id}/reanalysis",
    operation_id: "reanalyzeLibraryItem",
    summary: "Analyse an item again",
    description: "Makes a new analysis from the text that the library has. Each one is a paid call of a model. The old analysis stays until the new one is accepted, and the new one takes its tags, highlights, places in collections, read state and favorite. The operation ends with the result `knowledge.analysis`, or fails with one `knowledge.reanalysis.*` code, for example `limit_reached`. While a new analysis of the source is on its way, the answer is its operation.",
    tag: "library",
    security: Security::Session,
    parameters: &[ANALYSIS_ID, KEY],
    request: None,
    responses: &[
        operation("The operation that ends with the new analysis."),
        refusal(
            400,
            "No `Idempotency-Key`, the identifier is not a UUID, or a parameter is unknown.",
        ),
        NO_SESSION,
        NO_ANALYSIS,
        KEY_TAKEN,
        TOO_MANY,
        refusal(
            502,
            "Knowledge returned an invalid response. Send the same request again with the same key.",
        ),
        refusal(
            503,
            "Knowledge is unavailable or makes no analyses now. Nothing was started.",
        ),
        refusal(
            504,
            "Knowledge exceeded its response budget. Send the same request again with the same key.",
        ),
    ],
};

/// `POST /v1/library/sources/{family}/{source_id}/return`.
pub(crate) const RETURN_DOC: RouteDoc = RouteDoc {
    method: Method::Post,
    path: "/v1/library/sources/{family}/{source_id}/return",
    operation_id: "returnLibrarySource",
    summary: "Bring a deleted source back",
    description: "Lets a source into the library again that the caller deleted, and asks its service to state it again. The analysis is a new paid call, and the tags and highlights of the old one do not come back. The same request again is safe. An article comes back when its page or file is sent again.",
    tag: "library",
    security: Security::Session,
    parameters: &[
        Parameter {
            name: "family",
            location: In::Path,
            required: true,
            format: None,
            description: "What `source_id` names: `repository`, `social`, `ai_archive_conversation`, `ai_archive_project` or `note`.",
        },
        Parameter {
            name: "source_id",
            location: In::Path,
            required: true,
            format: Some("uuid"),
            description: "The identity of the source at its service.",
        },
    ],
    request: None,
    responses: &[
        ResponseDoc {
            status: 200,
            description: "The source may come back, and `state` says when it does.",
            payload: Some(Payload::Json("LibrarySourceReturn")),
        },
        refusal(
            400,
            "The family is unknown or `article`, the identifier is not a UUID, or a parameter is unknown.",
        ),
        NO_SESSION,
        refusal(404, "The caller never deleted this source."),
        TOO_MANY,
        INVALID_UPSTREAM,
        refusal(
            503,
            "Knowledge or the service of the source is unavailable. Send the same request again.",
        ),
        refusal(
            504,
            "Knowledge exceeded its response budget. Send the same request again.",
        ),
    ],
};
