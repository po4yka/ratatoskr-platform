//! The documentation of the routes in [`crate::library_questions`].

use platform_api_doc::{In, Method, Parameter, Payload, ResponseDoc, RouteDoc, Security};

/// `POST /v1/library/questions`.
pub(crate) const ASK_DOC: RouteDoc = RouteDoc {
    method: Method::Post,
    path: "/v1/library/questions",
    operation_id: "askLibrary",
    summary: "Ask the library a question",
    description: "Takes a question in natural language about what the caller saved. The answer comes later: read the question every 2 seconds until it has `finished_at`, and after 2 minutes only when the user looks again. The same key with the same question is the same question, and the answer is its present state. Offered as the capability `library.ask`.",
    tag: "library",
    security: Security::Session,
    parameters: &[Parameter {
        name: "Idempotency-Key",
        location: In::Header,
        required: true,
        format: None,
        description: "A key that the client makes for each question, 1 to 255 characters. After the question was deleted, the same key asks anew.",
    }],
    request: Some(Payload::Json("AskLibrary")),
    responses: &[
        ResponseDoc {
            status: 202,
            description: "The question in its present state.",
            payload: Some(Payload::Json("LibraryQuestion")),
        },
        ResponseDoc {
            status: 400,
            description: "No `Idempotency-Key`, no question, more than 1000 characters, U+0000, or an unknown family or member.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 401,
            description: "The session does not authenticate here.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 409,
            description: "`platform.request.idempotency_conflict`: this key belongs to another question or other families.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 429,
            description: "`platform.library.open_question_limit_reached`: 5 questions wait for an answer. `platform.limit.rate_exceeded`: more than 10 questions in a minute, or too many requests. Then `Retry-After` says when to come back.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 502,
            description: "Knowledge returned an invalid response.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 503,
            description: "Knowledge is unavailable, or it takes no questions now.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 504,
            description: "Knowledge exceeded its response budget.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
    ],
};

/// `GET /v1/library/questions`.
pub(crate) const LIST_DOC: RouteDoc = RouteDoc {
    method: Method::Get,
    path: "/v1/library/questions",
    operation_id: "listLibraryQuestions",
    summary: "List the questions to the library",
    description: "Returns the questions of the caller, the newest first. An entry has the statements of its answer without the passages. The list, the read and the deletion also work while no question is taken.",
    tag: "library",
    security: Security::Session,
    parameters: &[
        Parameter {
            name: "limit",
            location: In::Query,
            required: false,
            format: Some("uint32"),
            description: "Page size from 1 through 50; defaults to 20.",
        },
        Parameter {
            name: "cursor",
            location: In::Query,
            required: false,
            format: None,
            description: "The `next_cursor` of the page before, unchanged. Absent for the first page.",
        },
    ],
    request: None,
    responses: &[
        ResponseDoc {
            status: 200,
            description: "One page of the questions.",
            payload: Some(Payload::Json("LibraryQuestionPage")),
        },
        ResponseDoc {
            status: 400,
            description: "A parameter is wrong or unknown.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 401,
            description: "The session does not authenticate here.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 429,
            description: "Too many requests. `Retry-After` says when to come back.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 502,
            description: "Knowledge returned an invalid response.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 503,
            description: "Knowledge is unavailable.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 504,
            description: "Knowledge exceeded its response budget.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
    ],
};

/// `GET /v1/library/questions/{question_id}`.
pub(crate) const READ_DOC: RouteDoc = RouteDoc {
    method: Method::Get,
    path: "/v1/library/questions/{question_id}",
    operation_id: "readLibraryQuestion",
    summary: "Read a question to the library and its answer",
    description: "Returns one question of the caller with its state, and with the answer and the cited passages when it has one.",
    tag: "library",
    security: Security::Session,
    parameters: &[Parameter {
        name: "question_id",
        location: In::Path,
        required: true,
        format: Some("uuid"),
        description: "The `question_id` of the question.",
    }],
    request: None,
    responses: &[
        ResponseDoc {
            status: 200,
            description: "The question.",
            payload: Some(Payload::Json("LibraryQuestion")),
        },
        ResponseDoc {
            status: 400,
            description: "The identifier is not a UUID, or a parameter is unknown.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 401,
            description: "The session does not authenticate here.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 404,
            description: "The question is absent or belongs to another principal.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 429,
            description: "Too many requests. `Retry-After` says when to come back.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 502,
            description: "Knowledge returned an invalid response.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 503,
            description: "Knowledge is unavailable.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 504,
            description: "Knowledge exceeded its response budget.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
    ],
};

/// `DELETE /v1/library/questions/{question_id}`.
pub(crate) const DELETE_DOC: RouteDoc = RouteDoc {
    method: Method::Delete,
    path: "/v1/library/questions/{question_id}",
    operation_id: "deleteLibraryQuestion",
    summary: "Delete a question to the library",
    description: "Deletes a question of the caller with its answer. A question that is not there gets the same answer.",
    tag: "library",
    security: Security::Session,
    parameters: &[Parameter {
        name: "question_id",
        location: In::Path,
        required: true,
        format: Some("uuid"),
        description: "The `question_id` of the question.",
    }],
    request: None,
    responses: &[
        ResponseDoc {
            status: 204,
            description: "The question is not there any more.",
            payload: None,
        },
        ResponseDoc {
            status: 400,
            description: "The identifier is not a UUID, or a parameter is unknown.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 401,
            description: "The session does not authenticate here.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 429,
            description: "Too many requests. `Retry-After` says when to come back.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 502,
            description: "Knowledge returned an invalid response.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 503,
            description: "Knowledge is unavailable.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 504,
            description: "Knowledge exceeded its response budget.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
    ],
};
