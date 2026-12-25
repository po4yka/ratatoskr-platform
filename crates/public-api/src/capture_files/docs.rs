//! `OpenAPI` descriptions of the routes that take a file to capture.

use platform_api_doc::{In, Method, Parameter, Payload, ResponseDoc, RouteDoc, Security};

use super::{CHUNK_ROUTE, FINALIZE_ROUTE, OPEN_ROUTE, STATUS_ROUTE};

const TOKEN: Parameter = Parameter {
    name: "token",
    location: In::Path,
    required: true,
    format: None,
    description: "The resumption token that the opened session names.",
};

const fn refusal(status: u16, description: &'static str) -> ResponseDoc {
    ResponseDoc {
        status,
        description,
        payload: Some(Payload::Json("ErrorEnvelope")),
    }
}

const UNAUTHENTICATED: ResponseDoc = refusal(401, "The credential does not authenticate.");
const FORBIDDEN: ResponseDoc = refusal(
    403,
    "Only a browser session or a device session sends a file.",
);
const NO_SESSION: ResponseDoc = refusal(404, "The caller has no live session with this token.");
const NOT_CONFIGURED: ResponseDoc = refusal(503, "This deployment takes no files.");

/// `POST /v1/captures/files`.
pub const OPEN_DOC: RouteDoc = RouteDoc {
    method: Method::Post,
    path: OPEN_ROUTE,
    operation_id: "openFileCapture",
    summary: "Start to send a file for capture",
    description: "Opens a session that takes a PDF file of at most 50 MiB in chunks. The same key and declaration return the session that lives.",
    tag: "captures",
    security: Security::Session,
    parameters: &[Parameter {
        name: "Idempotency-Key",
        location: In::Header,
        required: true,
        format: None,
        description: "A client-chosen key of 1 to 255 characters. One key makes one capture, and is known for 31 days after it.",
    }],
    request: Some(Payload::Json("UploadSessionRequest")),
    responses: &[
        ResponseDoc {
            status: 201,
            description: "The session takes chunks.",
            payload: Some(Payload::Json("UploadSessionOpened")),
        },
        refusal(
            400,
            "The declaration or the `Idempotency-Key` header is invalid.",
        ),
        UNAUTHENTICATED,
        FORBIDDEN,
        refusal(409, "The key belongs to another file."),
        refusal(413, "The file is larger than 50 MiB."),
        refusal(
            415,
            "The file is no PDF, with the code `platform.capture.unsupported_file`.",
        ),
        refusal(
            503,
            "The host has no room for the file now, with the code `platform.capture.storage_full`, or this deployment takes no files.",
        ),
    ],
};

/// `PUT /v1/captures/files/{token}/chunks/{index}`.
pub const CHUNK_DOC: RouteDoc = RouteDoc {
    method: Method::Put,
    path: CHUNK_ROUTE,
    operation_id: "putFileCaptureChunk",
    summary: "Send one chunk of a file",
    description: "Stores the chunk with this index. The same chunk can be sent again.",
    tag: "captures",
    security: Security::Session,
    parameters: &[
        TOKEN,
        Parameter {
            name: "index",
            location: In::Path,
            required: true,
            format: None,
            description: "The index of the chunk, from zero.",
        },
    ],
    request: Some(Payload::Binary),
    responses: &[
        ResponseDoc {
            status: 200,
            description: "The chunk is stored.",
            payload: Some(Payload::Json("UploadChunkReceipt")),
        },
        refusal(
            400,
            "The chunk does not have the index or the size that the session expects.",
        ),
        UNAUTHENTICATED,
        FORBIDDEN,
        NO_SESSION,
        refusal(413, "The chunk is larger than the route takes."),
        NOT_CONFIGURED,
    ],
};

/// `GET /v1/captures/files/{token}/status`.
pub const STATUS_DOC: RouteDoc = RouteDoc {
    method: Method::Get,
    path: STATUS_ROUTE,
    operation_id: "readFileCaptureStatus",
    summary: "Read which chunks of a file arrived",
    description: "Names the stored chunks, so a client goes on after a lost connection.",
    tag: "captures",
    security: Security::Session,
    parameters: &[TOKEN],
    request: None,
    responses: &[
        ResponseDoc {
            status: 200,
            description: "The state of the session.",
            payload: Some(Payload::Json("UploadStatusResponse")),
        },
        UNAUTHENTICATED,
        FORBIDDEN,
        NO_SESSION,
        NOT_CONFIGURED,
    ],
};

/// `POST /v1/captures/files/{token}/finalize`.
pub const FINALIZE_DOC: RouteDoc = RouteDoc {
    method: Method::Post,
    path: FINALIZE_ROUTE,
    operation_id: "finalizeFileCapture",
    summary: "Capture the file that arrived",
    description: "Checks the size, the digest and the type of the whole file and starts its capture. A repeat returns the same operation.",
    tag: "captures",
    security: Security::Session,
    parameters: &[TOKEN],
    request: Some(Payload::Json("UploadFinalizeRequest")),
    responses: &[
        ResponseDoc {
            status: 200,
            description: "The bytes do not have the declared digest. Only the outcome `digest_mismatch` occurs here, and the session has ended.",
            payload: Some(Payload::Json("UploadCompletionOutcome")),
        },
        ResponseDoc {
            status: 202,
            description: "The capture is accepted. Follow the operation.",
            payload: Some(Payload::Json("CaptureAccepted")),
        },
        refusal(400, "A chunk is missing, or the request is invalid."),
        UNAUTHENTICATED,
        FORBIDDEN,
        NO_SESSION,
        refusal(409, "The key belongs to the capture of another file."),
        refusal(
            415,
            "The first bytes are not those of a PDF, with the code `platform.capture.unsupported_file`. The session has ended.",
        ),
        NOT_CONFIGURED,
    ],
};
