//! `OpenAPI` descriptions for operation-bound archive transfer routes.

use platform_api_doc::{In, Method, Parameter, Payload, ResponseDoc, RouteDoc, Security};

use super::{CHUNK_ROUTE, FINALIZE_ROUTE, OPEN_ROUTE, PREPARE_ROUTE, STATUS_ROUTE};

const CANCELLED: ResponseDoc = ResponseDoc {
    status: 409,
    description: "The import was cancelled, with the code `platform.ai_archive.cancelled`. Permanent for this operation. A chunk also gets `409` when it contradicts what is stored.",
    payload: Some(Payload::Json("ErrorEnvelope")),
};

const ENDED: ResponseDoc = ResponseDoc {
    status: 409,
    description: "The import was cancelled, with the code `platform.ai_archive.cancelled`, or it has ended in another way and would need a new session, with the code `platform.ai_archive.ended`. Both are permanent for this operation, and the operation says how it ended. An open also gets `409` when it contradicts the session that lives.",
    payload: Some(Payload::Json("ErrorEnvelope")),
};

const RATE: ResponseDoc = ResponseDoc {
    status: 429,
    description: "This caller has spent its request allowance. Each chunk counts. Nothing was stored, and the same request passes after the whole seconds of `Retry-After`.",
    payload: Some(Payload::Json("ErrorEnvelope")),
};

/// Generated `OpenAPI` description for preparation. The body upload is intentionally a binary
/// transport endpoint and uses the operation-bound URL returned here.
pub const PREPARE_DOC: RouteDoc = RouteDoc {
    method: Method::Post,
    path: PREPARE_ROUTE,
    operation_id: "prepareAiArchive",
    summary: "Prepare an AI archive import",
    description: "\
Accepts the size and the digest of an archive that the user exported from the provider, and returns \
the path that takes its bytes. It does not mean that bytes have been received or imported.\n\n\
Two callers may send one: a paired export agent, and a browser session of the user. The archive of \
an agent belongs to its device, and the one of a browser to the user and to no device. Neither sees \
the transfer of the other. Offer the upload only while `GET /v1/capabilities` names \
`ai_archives.chatgpt` or `ai_archives.claude`.\n\n\
Make the idempotency key of a browser from the provider and the digest, for example \
`chatgpt:<sha256>`. A page that was closed then goes on when the user chooses the same file again: \
this route returns the same operation, the open returns the same session, and its status names the \
chunks that arrived. When the import has ended or was cancelled, use another key.",
    tag: "ai-archives",
    security: Security::Session,
    parameters: &[
        Parameter {
            name: "provider",
            location: In::Path,
            required: true,
            format: None,
            description: "`chatgpt` or `claude`.",
        },
        Parameter {
            name: "Idempotency-Key",
            location: In::Header,
            required: true,
            format: None,
            description: "A client-chosen 1 to 255 character replay key.",
        },
    ],
    request: Some(Payload::Json("PrepareArchive")),
    responses: &[
        ResponseDoc {
            status: 202,
            description: "Metadata accepted durably; upload bytes to the returned path.",
            payload: Some(Payload::Json("ArchivePrepared")),
        },
        ResponseDoc {
            status: 400,
            description: "The metadata or idempotency header is invalid.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 401,
            description: "No credential, or one that does not authenticate here.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 404,
            description: "The provider is unknown or takes no archives now, or this session is neither an export agent nor a browser session.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 409,
            description: "The idempotency key is in use for different metadata, or by the other kind of caller: a browser and an export agent of one user need keys of their own.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 413,
            description: "The declared archive is larger than this deployment accepts. Permanent for this archive: retrying cannot help.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        RATE,
        ResponseDoc {
            status: 503,
            description: "The host has no room for this archive now, with the code `platform.ai_archive.storage_full`. Nothing was created, so the same request can succeed later.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
    ],
};

/// Generated `OpenAPI` description for opening an operation-owned transfer.
pub const OPEN_DOC: RouteDoc = RouteDoc {
    method: Method::Post,
    path: OPEN_ROUTE,
    operation_id: "openAiArchiveTransfer",
    summary: "Open an AI archive transfer",
    description: "Opens bounded resumable staging under the prepared provider and operation. The declared media type must be `application/zip`; any other type is refused before a byte moves.",
    tag: "ai-archives",
    security: Security::Session,
    parameters: &[
        Parameter {
            name: "provider",
            location: In::Path,
            required: true,
            format: None,
            description: "The prepared provider.",
        },
        Parameter {
            name: "operation_id",
            location: In::Path,
            required: true,
            format: Some("uuid"),
            description: "The prepared operation.",
        },
    ],
    request: Some(Payload::Json("UploadSessionRequest")),
    responses: &[
        ResponseDoc {
            status: 201,
            description: "The resumable session is durable.",
            payload: Some(Payload::Json("UploadSessionOpened")),
        },
        ResponseDoc {
            status: 400,
            description: "The declaration is invalid.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 401,
            description: "The credential does not authenticate.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 404,
            description: "The caller has no such operation.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ENDED,
        RATE,
        ResponseDoc {
            status: 503,
            description: "The host has no room for this archive now, with the code `platform.ai_archive.storage_full`. The operation stays, so the same request can succeed later.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
    ],
};

/// Generated `OpenAPI` description for one transfer chunk.
pub const CHUNK_DOC: RouteDoc = RouteDoc {
    method: Method::Put,
    path: CHUNK_ROUTE,
    operation_id: "putAiArchiveTransferChunk",
    summary: "Store one AI archive chunk",
    description: "Stores one exact indexed chunk beneath the operation-owned session.",
    tag: "ai-archives",
    security: Security::Session,
    parameters: &[
        Parameter {
            name: "provider",
            location: In::Path,
            required: true,
            format: None,
            description: "The prepared provider.",
        },
        Parameter {
            name: "operation_id",
            location: In::Path,
            required: true,
            format: Some("uuid"),
            description: "The prepared operation.",
        },
        Parameter {
            name: "token",
            location: In::Path,
            required: true,
            format: None,
            description: "The opaque resumption token.",
        },
        Parameter {
            name: "index",
            location: In::Path,
            required: true,
            format: None,
            description: "The zero-based chunk index.",
        },
    ],
    request: Some(Payload::Binary),
    responses: &[
        ResponseDoc {
            status: 200,
            description: "The chunk is acknowledged.",
            payload: Some(Payload::Json("UploadChunkReceipt")),
        },
        ResponseDoc {
            status: 400,
            description: "The chunk does not match the declared plan.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 404,
            description: "The caller has no such session.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        CANCELLED,
        ResponseDoc {
            status: 413,
            description: "The chunk is larger than the route accepts. Permanent for this chunk: retrying the same bytes cannot help.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        RATE,
    ],
};

/// Generated `OpenAPI` description for resumable transfer status.
pub const STATUS_DOC: RouteDoc = RouteDoc {
    method: Method::Get,
    path: STATUS_ROUTE,
    operation_id: "readAiArchiveTransferStatus",
    summary: "Read AI archive transfer status",
    description: "Returns the exact acknowledged indices for restart-safe resume.",
    tag: "ai-archives",
    security: Security::Session,
    parameters: &[
        Parameter {
            name: "provider",
            location: In::Path,
            required: true,
            format: None,
            description: "The prepared provider.",
        },
        Parameter {
            name: "operation_id",
            location: In::Path,
            required: true,
            format: Some("uuid"),
            description: "The prepared operation.",
        },
        Parameter {
            name: "token",
            location: In::Path,
            required: true,
            format: None,
            description: "The opaque resumption token.",
        },
    ],
    request: None,
    responses: &[
        ResponseDoc {
            status: 200,
            description: "The current resumable view.",
            payload: Some(Payload::Json("UploadStatusResponse")),
        },
        ResponseDoc {
            status: 404,
            description: "The caller has no such session.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        CANCELLED,
        RATE,
    ],
};

/// Generated `OpenAPI` description for transfer verification and provider delivery.
pub const FINALIZE_DOC: RouteDoc = RouteDoc {
    method: Method::Post,
    path: FINALIZE_ROUTE,
    operation_id: "finalizeAiArchiveTransfer",
    summary: "Finalize an AI archive transfer",
    description: "Verifies ordered staged bytes and delivers them only to the operation-bound provider receipt. \
                  The delivery does not end with the request: a repeat joins it or returns its result.",
    tag: "ai-archives",
    security: Security::Session,
    parameters: &[
        Parameter {
            name: "provider",
            location: In::Path,
            required: true,
            format: None,
            description: "The prepared provider.",
        },
        Parameter {
            name: "operation_id",
            location: In::Path,
            required: true,
            format: Some("uuid"),
            description: "The prepared operation.",
        },
        Parameter {
            name: "token",
            location: In::Path,
            required: true,
            format: None,
            description: "The opaque resumption token.",
        },
    ],
    request: Some(Payload::Json("UploadFinalizeRequest")),
    responses: &[
        ResponseDoc {
            status: 200,
            description: "Verification produced a truthful stored or digest-mismatch outcome.",
            payload: Some(Payload::Json("UploadCompletionOutcome")),
        },
        ResponseDoc {
            status: 400,
            description: "Chunks are incomplete or the finalize request is invalid.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 403,
            description: "The receiver refused the archive for good (any client error other than \
                          408 and 429 is relayed unchanged; 403 is the receiver's answer for a \
                          user it is not set up for). The transfer session and the operation have \
                          failed and the staged bytes are gone; the token is no longer valid.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 404,
            description: "The caller has no such session.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        CANCELLED,
        RATE,
        ResponseDoc {
            status: 502,
            description: "The receiver answered something Edge cannot relay, including an \
                          authentication challenge. Nothing has ended: finalize may be retried.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
        ResponseDoc {
            status: 503,
            description: "The delivery goes on after this request, with the code \
                          `platform.ai_archive.finalize_running`, or the receiver is not available. \
                          Finalize may be repeated.",
            payload: Some(Payload::Json("ErrorEnvelope")),
        },
    ],
};
