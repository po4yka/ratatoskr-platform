//! `OpenAPI` descriptions of the routes for Data Exports.

use platform_api_doc::{In, Method, Parameter, Payload, ResponseDoc, RouteDoc, Security};

const TAG: &str = "social-exports";

const PROVIDER: Parameter = Parameter {
    name: "provider",
    location: In::Path,
    required: true,
    format: None,
    description: "`instagram` or `threads`.",
};

const OPERATION: Parameter = Parameter {
    name: "operation_id",
    location: In::Path,
    required: true,
    format: Some("uuid"),
    description: "The operation of the preparation.",
};

const TOKEN: Parameter = Parameter {
    name: "token",
    location: In::Path,
    required: true,
    format: None,
    description: "The token of the session.",
};

const fn json(status: u16, description: &'static str, name: &'static str) -> ResponseDoc {
    ResponseDoc {
        status,
        description,
        payload: Some(Payload::Json(name)),
    }
}

const fn refusal(status: u16, description: &'static str) -> ResponseDoc {
    json(status, description, "ErrorEnvelope")
}

const UNAUTHENTICATED: ResponseDoc = refusal(
    401,
    "No credential, or one that does not authenticate here.",
);
const FORBIDDEN: ResponseDoc = refusal(
    403,
    "Only a browser session and the session of a phone or of the browser extension send an export.",
);
const MISSING: ResponseDoc = refusal(
    404,
    "The caller has no such session, or the provider is unknown.",
);
const RATE: ResponseDoc = refusal(
    429,
    "This caller has spent its request allowance. Each chunk counts. Retryable after \
     `Retry-After`.",
);
const CANCELLED: ResponseDoc = refusal(
    409,
    "The import was cancelled, with the code `platform.social_export.cancelled`. Permanent for this \
     operation. A chunk also gets `409` when it contradicts what is stored.",
);

/// Generated `OpenAPI` description of the preparation.
pub const PREPARE_DOC: RouteDoc = RouteDoc {
    method: Method::Post,
    path: "/v1/social-exports/{provider}",
    operation_id: "prepareSocialExport",
    summary: "Prepare the import of a Data Export",
    description: "\
Accepts the size and the digest of a Data Export that the user downloaded from the provider, and \
returns the path that takes its bytes.\n\n\
Offer this only while `GET /v1/capabilities` names `social_exports.instagram` or \
`social_exports.threads`.\n\n\
Make the idempotency key from the provider and the digest, for example `instagram:<sha256>`. A page \
that was closed then goes on when the user chooses the same file again: this route returns the same \
operation, the open returns the same session, and its status names the chunks that arrived. When the \
import has ended or was cancelled, use another key.",
    tag: TAG,
    security: Security::Session,
    parameters: &[
        PROVIDER,
        Parameter {
            name: "Idempotency-Key",
            location: In::Header,
            required: true,
            format: None,
            description: "1 to 255 characters. Known for 24 hours.",
        },
    ],
    request: Some(Payload::Json("PrepareArchive")),
    responses: &[
        json(
            202,
            "The metadata is stored. Send the bytes to the returned path.",
            "ArchivePrepared",
        ),
        refusal(400, "The metadata or the idempotency key is invalid."),
        UNAUTHENTICATED,
        FORBIDDEN,
        refusal(404, "The provider is unknown."),
        refusal(409, "The idempotency key is in use for other metadata."),
        refusal(
            413,
            "The export is larger than 536870912 bytes or than this deployment accepts, with the \
             code `platform.social_export.too_large`. Tell the user to export only the saved posts, \
             as JSON and without media.",
        ),
        RATE,
        refusal(
            503,
            "The service of this provider takes no exports now, or the host has no room, with the \
             code `platform.social_export.storage_full`. Nothing was created, so the same request can \
             succeed later.",
        ),
    ],
};

/// Generated `OpenAPI` description of the opening.
pub const OPEN_DOC: RouteDoc = RouteDoc {
    method: Method::Post,
    path: "/v1/social-exports/{provider}/{operation_id}/uploads",
    operation_id: "openSocialExportTransfer",
    summary: "Open the transfer of a Data Export",
    description: "\
Opens a session for the prepared bytes, or returns the one that lives. The media type is \
`application/zip`, and the size and the digest are those of the preparation.",
    tag: TAG,
    security: Security::Session,
    parameters: &[PROVIDER, OPERATION],
    request: Some(Payload::Json("UploadSessionRequest")),
    responses: &[
        json(201, "The session.", "UploadSessionOpened"),
        refusal(400, "The declaration is invalid."),
        UNAUTHENTICATED,
        FORBIDDEN,
        refusal(
            404,
            "The caller has no such operation, or the declaration is not the prepared one.",
        ),
        refusal(
            409,
            "The import was cancelled, with the code `platform.social_export.cancelled`, or it has \
             ended in another way, with the code `platform.social_export.ended`. Both are permanent \
             for this operation and for its idempotency key. An open also gets `409` when it \
             contradicts the session that lives.",
        ),
        RATE,
        refusal(
            503,
            "The host has no room, with the code `platform.social_export.storage_full`. The \
             operation stays, so the same request can succeed later.",
        ),
    ],
};

/// Generated `OpenAPI` description of one chunk.
pub const CHUNK_DOC: RouteDoc = RouteDoc {
    method: Method::Put,
    path: "/v1/social-exports/{provider}/{operation_id}/uploads/{token}/chunks/{index}",
    operation_id: "putSocialExportTransferChunk",
    summary: "Store one chunk of a Data Export",
    description: "Stores the bytes of one chunk. The same chunk may be sent again.",
    tag: TAG,
    security: Security::Session,
    parameters: &[
        PROVIDER,
        OPERATION,
        TOKEN,
        Parameter {
            name: "index",
            location: In::Path,
            required: true,
            format: None,
            description: "The position of the chunk, from zero.",
        },
    ],
    request: Some(Payload::Binary),
    responses: &[
        json(200, "The chunk is stored.", "UploadChunkReceipt"),
        refusal(400, "The chunk does not match the declared plan."),
        UNAUTHENTICATED,
        FORBIDDEN,
        MISSING,
        CANCELLED,
        refusal(413, "The chunk is larger than 16777216 bytes."),
        RATE,
    ],
};

/// Generated `OpenAPI` description of the status.
pub const STATUS_DOC: RouteDoc = RouteDoc {
    method: Method::Get,
    path: "/v1/social-exports/{provider}/{operation_id}/uploads/{token}/status",
    operation_id: "readSocialExportTransferStatus",
    summary: "Read which chunks of a Data Export arrived",
    description: "Names the stored chunks, so that a client sends only the missing ones.",
    tag: TAG,
    security: Security::Session,
    parameters: &[PROVIDER, OPERATION, TOKEN],
    request: None,
    responses: &[
        json(200, "The stored chunks.", "UploadStatusResponse"),
        UNAUTHENTICATED,
        FORBIDDEN,
        MISSING,
        CANCELLED,
        RATE,
    ],
};

/// Generated `OpenAPI` description of the finalize.
pub const FINALIZE_DOC: RouteDoc = RouteDoc {
    method: Method::Post,
    path: "/v1/social-exports/{provider}/{operation_id}/uploads/{token}/finalize",
    operation_id: "finalizeSocialExportTransfer",
    summary: "Finalize the transfer of a Data Export",
    description: "\
Checks the bytes and hands them to the service of the provider. The delivery does not end with the \
request: a repeat joins it or returns its result. The import itself ends in the operation, whose \
result names the record at `GET /v1/{provider}/data-exports/{data_export_id}`.",
    tag: TAG,
    security: Security::Session,
    parameters: &[PROVIDER, OPERATION, TOKEN],
    request: Some(Payload::Json("UploadFinalizeRequest")),
    responses: &[
        json(
            200,
            "The service has the export, or the bytes do not have the declared digest. The second \
             one ends the session.",
            "UploadCompletionOutcome",
        ),
        refusal(
            400,
            "Chunks are missing or the request is invalid. The service can also refuse the export \
             with this or another client error. It is relayed unchanged, and the operation has \
             failed then.",
        ),
        UNAUTHENTICATED,
        FORBIDDEN,
        MISSING,
        CANCELLED,
        RATE,
        refusal(
            502,
            "The service answered something that Edge cannot relay. Nothing has ended: finalize may \
             be repeated.",
        ),
        refusal(
            503,
            "The delivery goes on after this request, with the code \
             `platform.social_export.finalize_running`, or the service is not available. Finalize \
             may be repeated.",
        ),
    ],
};
