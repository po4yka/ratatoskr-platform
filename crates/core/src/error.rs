//! The platform error taxonomy and its closed public projection.
//!
//! The two-arm split of [`PlatformError`] is the security property: the client-visible arm has a
//! unit payload, so no caller-influenced or dependency-authored text has anywhere to sit, and the
//! diagnostics arm carries data that the envelope renderer cannot read.

use std::sync::LazyLock;

use http::StatusCode;
use ratatoskr_error_contracts::ErrorCode;
use ratatoskr_identifiers::SafeMessage;

/// Everything that can fail inside a Platform process and reach an HTTP boundary.
///
/// The two-arm split IS the security property. [`PlatformError::Rejected`] has a unit payload, so
/// there is nowhere for caller-influenced or dependency-authored text to sit in the client-visible
/// arm; a caller who wants to smuggle a provider message into a 4xx has to change this enum, which
/// is a reviewed diff. [`PlatformError::Internal`] carries diagnostics that the envelope renderer
/// cannot read.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum PlatformError {
    /// A failure the caller may see and act on. The public code, status, retryability and message
    /// all come from the kind's static table.
    #[error("{0}")]
    Rejected(FailureKind),

    /// A failure inside Platform. `source` is logged exactly once, at the boundary, and never
    /// serialized.
    #[error("internal failure in {subsystem}")]
    Internal {
        /// Which part of the process failed. A telemetry attribute, never a client-visible fact.
        subsystem: Subsystem,
        /// The diagnostics. Logged once at the boundary; never rendered into a response.
        #[source]
        source: Box<dyn std::error::Error + Send + Sync + 'static>,
    },
}

impl PlatformError {
    /// Constructs an internal failure from any error.
    pub fn internal(
        subsystem: Subsystem,
        source: impl std::error::Error + Send + Sync + 'static,
    ) -> Self {
        Self::Internal {
            subsystem,
            source: Box::new(source),
        }
    }

    /// The public projection. Exhaustive; a new variant does not compile until it has one.
    #[must_use]
    pub fn fault(&self) -> &'static PublicFault {
        match self {
            Self::Rejected(kind) => kind.fault(),
            Self::Internal { .. } => &INTERNAL,
        }
    }

    /// The HTTP status this failure renders as.
    #[must_use]
    pub fn status(&self) -> StatusCode {
        self.fault().status
    }

    /// The failure that a response NO HANDLER AUTHORED represents — axum's own 404 and 405, a
    /// `tower-http` 413 or 504, a caught panic's 500.
    ///
    /// Searches [`FailureKind::UNAUTHORED`], not every kind. A status alone cannot identify an
    /// authored failure: 404 is both "no route matched" and "not yours", and 400 is both an invalid
    /// body and a missing idempotency key. A handler therefore names its failure rather than
    /// implying it through a status, and this function answers only the question it can answer —
    /// what an UNAUTHORED response of this status means.
    ///
    /// `None` for a status Platform does not produce that way; the caller renders that as an
    /// internal failure, because an unmapped status escaping the process is itself a defect.
    #[must_use]
    pub fn from_status(status: StatusCode) -> Option<Self> {
        FailureKind::UNAUTHORED
            .into_iter()
            .find(|kind| kind.fault().status == status)
            .map(Self::Rejected)
    }

    /// Writes the diagnostics exactly once, at the boundary, and nowhere else.
    ///
    /// ERROR with the full `source()` chain for [`PlatformError::Internal`]; WARN for a 5xx
    /// [`PlatformError::Rejected`]; INFO otherwise.
    pub fn log(&self) {
        let fault = self.fault();
        let code = fault.code.as_str();
        let status = fault.status.as_u16();
        match self {
            Self::Internal { subsystem, source } => {
                tracing::error!(
                    subsystem = ?subsystem,
                    code,
                    status,
                    chain = %source_chain(source.as_ref()),
                    "internal failure"
                );
            }
            Self::Rejected(kind) if kind.fault().status.is_server_error() => {
                tracing::warn!(kind = ?kind, code, status, "request rejected");
            }
            Self::Rejected(kind) => {
                tracing::info!(kind = ?kind, code, status, "request rejected");
            }
        }
    }
}

/// The whole `source()` chain of an error, innermost cause last.
fn source_chain(error: &(dyn std::error::Error + 'static)) -> String {
    let mut chain = error.to_string();
    let mut current = error.source();
    while let Some(cause) = current {
        chain.push_str(": ");
        chain.push_str(&cause.to_string());
        current = cause.source();
    }
    chain
}

/// Which part of the process failed. Bounded-cardinality telemetry only: never on a wire, never in
/// a response body. Milestone 4 adds `Bus`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Subsystem {
    /// Reading or validating the typed configuration.
    Config,
    /// The subscriber, the exporter or an instrument.
    Telemetry,
    /// The HTTP harness: a listener, a middleware, or a handler.
    Http,
    /// The database pool, the schema, or a query.
    Persistence,
}

impl core::fmt::Display for Subsystem {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(match self {
            Self::Config => "config",
            Self::Telemetry => "telemetry",
            Self::Http => "http",
            Self::Persistence => "persistence",
        })
    }
}

/// The closed public failure taxonomy.
///
/// Each variant fixes a code, a status, a retry class and a message. Nothing here is derived from
/// data, and there is deliberately NO `Internal` variant: an internal failure is unreachable through
/// [`PlatformError::Rejected`], so it is structurally impossible to attach a caller-influenced
/// message or a non-500 status to one.
///
/// Every variant listed has a real producer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum FailureKind {
    /// No route matched. Produced by the public router's fallback.
    RouteNotFound,
    /// The route exists, the method does not. Produced by axum's method router.
    MethodNotAllowed,
    /// Rejected by `RequestBodyLimitLayer` before any handler ran.
    PayloadTooLarge,
    /// Rejected by `TimeoutLayer`.
    RequestTimeout,
    /// No credential, or one that does not authenticate. Deliberately one variant and not four: a
    /// missing, malformed, revoked and expired credential must be indistinguishable to a caller, or
    /// the difference is an oracle (`ARCHITECTURE.md` S15).
    Unauthenticated,
    /// The caller is authenticated but lacks the live authority required by this operation.
    Forbidden,
    /// The credential is valid and grants a capability, but not this one: a `site_deployer`
    /// device on a deploy route of another site (workspace spec `site-route-classes`).
    CapabilityNotGranted,
    /// The session is valid, but it signed in too long ago for this step (ADR-0019). The person signs
    /// in again and repeats it, so it must not read as [`Self::Forbidden`].
    RecentSignInRequired,
    /// The resource does not exist, or exists and is not this principal's. Also deliberately one
    /// variant: S15 requires authorization before existence is disclosed, so "not yours" and "not
    /// there" must read the same from outside.
    NotFound,
    /// The request body is not what the route accepts.
    InvalidRequest,
    /// A required header is absent. `INTERFACES.md` requires `Idempotency-Key` on a replayable
    /// mutation, so its absence is a client error rather than a silently unprotected write.
    MissingIdempotencyKey,
    /// The same idempotency key was reused with a different payload, or its first attempt is still
    /// in flight. `ARCHITECTURE.md` S8.1 rejects the first outright; the second would start the
    /// duplicate work the key exists to prevent.
    IdempotencyConflict,
    /// A site approval names a manifest digest that is not the active manifest of the site
    /// (workspace spec `site-manifest`). The owner reads the active manifest and approves that.
    ManifestDigestStale,
    /// Another approved site has the hostname of the manifest (workspace spec `site-manifest`).
    SiteHostnameTaken,
    /// The user has the largest number of passkeys already (ADR-0019).
    PasskeyLimitReached,
    /// Another tag or collection of the caller has this name.
    LibraryNameTaken,
    /// The analysis has the largest number of tags already.
    LibraryTagLimitReached,
    /// The user deleted the source from the library, and it stays out.
    LibrarySourceRemoved,
    /// The capture still runs, so its item cannot be deleted yet.
    LibraryCaptureRunning,
    /// The user has the largest number of library questions that wait for an answer.
    OpenQuestionLimitReached,
    /// The user has the largest number of feed subscriptions already.
    FeedLimitReached,
    /// No service that obeys a cancel does the work of this operation.
    OperationNotCancellable,
    /// This actor has spent its allowance. `ARCHITECTURE.md` S14: "Edge applies request, body,
    /// concurrency, and per-actor limits."
    ///
    /// Distinct from [`Self::Overloaded`] on purpose, and the difference is what a client should do:
    /// this one says the SERVICE is fine and the CALLER is asking too often, so backing off helps;
    /// the other says the service is saturated by everybody, so backing off helps only if everybody
    /// does it.
    RateLimited,
    /// More requests are in flight than this process will hold. Shed immediately rather than queued,
    /// because a queue on a host with four shared cores converts a load spike into a timeout for
    /// every request instead of a refusal for some.
    Overloaded,
    /// The staging volume has no room for this archive now. It has room again when a delivered or an
    /// abandoned archive is removed.
    ArchiveStorageFull,
    /// Edge still delivers this archive to its importer. The next finalize joins that delivery.
    ArchiveFinalizeRunning,
    /// The owner cancelled the import before its archive went to the importer.
    ArchiveCancelled,
    /// The import has ended in another way, so no new upload can belong to it.
    ArchiveEnded,
    /// The Data Export is larger than Edge accepts.
    SocialExportTooLarge,
    /// The staging volume has no room for this Data Export now.
    SocialExportStorageFull,
    /// Edge still delivers this Data Export to its service. The next finalize joins that delivery.
    SocialExportFinalizeRunning,
    /// The owner cancelled the import before its Data Export went to the service.
    SocialExportCancelled,
    /// The import of a Data Export has ended in another way.
    SocialExportEnded,
    /// The staging volume has no room for this file now.
    CaptureStorageFull,
    /// The file is not of a type that a capture can read, by its declaration or by its first bytes.
    UnsupportedCaptureFile,
    /// A configured domain-service listener could not be reached.
    UpstreamUnavailable,
    /// A domain service answered an error that is not a Ratatoskr contract envelope.
    UpstreamInvalidResponse,
    /// A reachable domain service did not produce response headers within its route budget.
    UpstreamTimeout,
}

impl FailureKind {
    /// Every kind, in status order. The array length is the documented count, so adding a variant
    /// without updating it does not compile.
    pub const ALL: [Self; 38] = [
        Self::RouteNotFound,
        Self::MethodNotAllowed,
        Self::PayloadTooLarge,
        Self::RequestTimeout,
        Self::Unauthenticated,
        Self::Forbidden,
        Self::CapabilityNotGranted,
        Self::RecentSignInRequired,
        Self::NotFound,
        Self::InvalidRequest,
        Self::MissingIdempotencyKey,
        Self::IdempotencyConflict,
        Self::ManifestDigestStale,
        Self::SiteHostnameTaken,
        Self::PasskeyLimitReached,
        Self::LibraryNameTaken,
        Self::LibraryTagLimitReached,
        Self::LibrarySourceRemoved,
        Self::LibraryCaptureRunning,
        Self::OpenQuestionLimitReached,
        Self::FeedLimitReached,
        Self::OperationNotCancellable,
        Self::RateLimited,
        Self::Overloaded,
        Self::ArchiveStorageFull,
        Self::ArchiveFinalizeRunning,
        Self::ArchiveCancelled,
        Self::ArchiveEnded,
        Self::SocialExportTooLarge,
        Self::SocialExportStorageFull,
        Self::SocialExportFinalizeRunning,
        Self::SocialExportCancelled,
        Self::SocialExportEnded,
        Self::CaptureStorageFull,
        Self::UnsupportedCaptureFile,
        Self::UpstreamUnavailable,
        Self::UpstreamInvalidResponse,
        Self::UpstreamTimeout,
    ];

    /// The kinds a response can arrive as with no handler involved: axum's own routing and
    /// EXTRACTOR failures, and the transport limits `tower-http` enforces. Each has a distinct
    /// status, which is what lets [`PlatformError::from_status`] be a function rather than a guess.
    ///
    /// `InvalidRequest` is here because an extractor that cannot read what it was given rejects the
    /// request itself, before any handler runs. Without an entry, that 400 matched nothing, fell
    /// through to the unmapped-status branch, and reached the client as a **500** — a client error
    /// reported as ours, on every route that takes a typed body or query string. It was found by a
    /// test asserting a public route's answer to an empty request, which is the only kind of route
    /// where nothing else fails first.
    pub const UNAUTHORED: [Self; 5] = [
        Self::RouteNotFound,
        Self::MethodNotAllowed,
        Self::PayloadTooLarge,
        Self::RequestTimeout,
        Self::InvalidRequest,
    ];

    /// The only thing a client ever learns about this failure.
    #[must_use]
    pub fn fault(self) -> &'static PublicFault {
        match self {
            Self::RouteNotFound => &ROUTE_NOT_FOUND,
            Self::MethodNotAllowed => &METHOD_NOT_ALLOWED,
            Self::PayloadTooLarge => &PAYLOAD_TOO_LARGE,
            Self::RequestTimeout => &REQUEST_TIMEOUT,
            Self::Unauthenticated => &UNAUTHENTICATED,
            Self::Forbidden => &FORBIDDEN,
            Self::CapabilityNotGranted => &CAPABILITY_NOT_GRANTED,
            Self::RecentSignInRequired => &RECENT_SIGN_IN_REQUIRED,
            Self::NotFound => &NOT_FOUND,
            Self::InvalidRequest => &INVALID_REQUEST,
            Self::MissingIdempotencyKey => &MISSING_IDEMPOTENCY_KEY,
            Self::IdempotencyConflict => &IDEMPOTENCY_CONFLICT,
            Self::ManifestDigestStale => &MANIFEST_DIGEST_STALE,
            Self::SiteHostnameTaken => &SITE_HOSTNAME_TAKEN,
            Self::PasskeyLimitReached => &PASSKEY_LIMIT_REACHED,
            Self::LibraryNameTaken => &LIBRARY_NAME_TAKEN,
            Self::LibraryTagLimitReached => &LIBRARY_TAG_LIMIT_REACHED,
            Self::LibrarySourceRemoved => &LIBRARY_SOURCE_REMOVED,
            Self::LibraryCaptureRunning => &LIBRARY_CAPTURE_RUNNING,
            Self::OpenQuestionLimitReached => &OPEN_QUESTION_LIMIT_REACHED,
            Self::FeedLimitReached => &FEED_LIMIT_REACHED,
            Self::OperationNotCancellable => &OPERATION_NOT_CANCELLABLE,
            Self::RateLimited => &RATE_LIMITED,
            Self::Overloaded => &OVERLOADED,
            Self::ArchiveStorageFull => &ARCHIVE_STORAGE_FULL,
            Self::ArchiveFinalizeRunning => &ARCHIVE_FINALIZE_RUNNING,
            Self::ArchiveCancelled => &ARCHIVE_CANCELLED,
            Self::ArchiveEnded => &ARCHIVE_ENDED,
            Self::SocialExportTooLarge => &SOCIAL_EXPORT_TOO_LARGE,
            Self::SocialExportStorageFull => &SOCIAL_EXPORT_STORAGE_FULL,
            Self::SocialExportFinalizeRunning => &SOCIAL_EXPORT_FINALIZE_RUNNING,
            Self::SocialExportCancelled => &SOCIAL_EXPORT_CANCELLED,
            Self::SocialExportEnded => &SOCIAL_EXPORT_ENDED,
            Self::CaptureStorageFull => &CAPTURE_STORAGE_FULL,
            Self::UnsupportedCaptureFile => &UNSUPPORTED_CAPTURE_FILE,
            Self::UpstreamUnavailable => &UPSTREAM_UNAVAILABLE,
            Self::UpstreamInvalidResponse => &UPSTREAM_INVALID_RESPONSE,
            Self::UpstreamTimeout => &UPSTREAM_TIMEOUT,
        }
    }
}

impl core::fmt::Display for FailureKind {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(self.fault().code.as_str())
    }
}

/// The only thing a client ever learns about a failure.
///
/// Every member is owned static data produced once by a [`LazyLock`]. There is no `String`, no
/// `format!`, and no borrow of the error anywhere in this type, so no runtime value has a path into
/// a public code, message or status.
#[derive(Debug)]
pub struct PublicFault {
    /// The HTTP status the failure renders as.
    pub status: StatusCode,
    /// The stable, machine-actionable code — the only member a consumer may branch on.
    pub code: ErrorCode,
    /// The human-readable explanation. Never machine-parsed, never stable across releases.
    pub message: SafeMessage,
    /// Whether repeating the identical request may succeed later without operator action.
    /// Explicit, never inferred from the code by a consumer (`ARCHITECTURE.md` S5.5).
    pub retryable: bool,
}

/// Builds one table entry from compile-time contract constants.
#[allow(
    clippy::expect_used,
    reason = "FailureKind's code and message strings are compile-time contract constants, proved \
              parseable by test E-1; a build whose table is malformed is broken before it serves a \
              request"
)]
fn entry(status: StatusCode, code: &str, message: &str, retryable: bool) -> PublicFault {
    PublicFault {
        status,
        code: ErrorCode::parse(code).expect("a fault code must satisfy the contract grammar"),
        message: SafeMessage::parse(message).expect("a fault message must be a safe message"),
        retryable,
    }
}

/// `platform.limit.rate_exceeded` — 429. Retryable: the allowance refills on its own.
static RATE_LIMITED: LazyLock<PublicFault> = LazyLock::new(|| {
    entry(
        StatusCode::TOO_MANY_REQUESTS,
        "platform.limit.rate_exceeded",
        "Too many requests. Slow down and try again.",
        true,
    )
});

/// `platform.limit.overloaded` — 503. Retryable, and the retry is likely to work: shedding is how
/// the process stays inside its concurrency bound, so the condition clears as soon as work drains.
static OVERLOADED: LazyLock<PublicFault> = LazyLock::new(|| {
    entry(
        StatusCode::SERVICE_UNAVAILABLE,
        "platform.limit.overloaded",
        "The service is busy. Try again shortly.",
        true,
    )
});

/// `platform.ai_archive.storage_full` — 503. Retryable: the reaper and every delivery free space.
static ARCHIVE_STORAGE_FULL: LazyLock<PublicFault> = LazyLock::new(|| {
    entry(
        StatusCode::SERVICE_UNAVAILABLE,
        "platform.ai_archive.storage_full",
        "There is no room for this archive now. Try again later.",
        true,
    )
});

/// `platform.capture.storage_full` — 503. Retryable: the reaper and every capture free space.
static CAPTURE_STORAGE_FULL: LazyLock<PublicFault> = LazyLock::new(|| {
    entry(
        StatusCode::SERVICE_UNAVAILABLE,
        "platform.capture.storage_full",
        "There is no room for this file now. Try again later.",
        true,
    )
});

/// `platform.capture.unsupported_file` — 415. Not retryable: the same file is refused again.
static UNSUPPORTED_CAPTURE_FILE: LazyLock<PublicFault> = LazyLock::new(|| {
    entry(
        StatusCode::UNSUPPORTED_MEDIA_TYPE,
        "platform.capture.unsupported_file",
        "Only a PDF file can be saved.",
        false,
    )
});

/// `platform.ai_archive.finalize_running` — 503. Retryable: the delivery goes on without the request.
static ARCHIVE_FINALIZE_RUNNING: LazyLock<PublicFault> = LazyLock::new(|| {
    entry(
        StatusCode::SERVICE_UNAVAILABLE,
        "platform.ai_archive.finalize_running",
        "The archive is still being delivered. Ask again later.",
        true,
    )
});

/// `platform.ai_archive.cancelled` — 409. Not retryable: a cancelled import never goes on.
static ARCHIVE_CANCELLED: LazyLock<PublicFault> = LazyLock::new(|| {
    entry(
        StatusCode::CONFLICT,
        "platform.ai_archive.cancelled",
        "The import of this archive was cancelled.",
        false,
    )
});

/// `platform.ai_archive.ended` — 409. Not retryable: an operation never leaves its end. How it ended
/// is in the operation.
static ARCHIVE_ENDED: LazyLock<PublicFault> = LazyLock::new(|| {
    entry(
        StatusCode::CONFLICT,
        "platform.ai_archive.ended",
        "The import of this archive has ended. Its operation says how.",
        false,
    )
});

/// `platform.social_export.too_large` — 413. Not retryable: a smaller export is needed.
static SOCIAL_EXPORT_TOO_LARGE: LazyLock<PublicFault> = LazyLock::new(|| {
    entry(
        StatusCode::PAYLOAD_TOO_LARGE,
        "platform.social_export.too_large",
        "This export is too large. Export only the saved posts, as JSON.",
        false,
    )
});

/// `platform.social_export.storage_full` — 503. Retryable, like [`ARCHIVE_STORAGE_FULL`].
static SOCIAL_EXPORT_STORAGE_FULL: LazyLock<PublicFault> = LazyLock::new(|| {
    entry(
        StatusCode::SERVICE_UNAVAILABLE,
        "platform.social_export.storage_full",
        "There is no room for this export now. Try again later.",
        true,
    )
});

/// `platform.social_export.finalize_running` — 503. Retryable: the delivery goes on without the request.
static SOCIAL_EXPORT_FINALIZE_RUNNING: LazyLock<PublicFault> = LazyLock::new(|| {
    entry(
        StatusCode::SERVICE_UNAVAILABLE,
        "platform.social_export.finalize_running",
        "The export is still being delivered. Ask again later.",
        true,
    )
});

/// `platform.social_export.cancelled` — 409. Not retryable: a cancelled import never goes on.
static SOCIAL_EXPORT_CANCELLED: LazyLock<PublicFault> = LazyLock::new(|| {
    entry(
        StatusCode::CONFLICT,
        "platform.social_export.cancelled",
        "The import of this export was cancelled.",
        false,
    )
});

/// `platform.social_export.ended` — 409. Not retryable: an operation never leaves its end.
static SOCIAL_EXPORT_ENDED: LazyLock<PublicFault> = LazyLock::new(|| {
    entry(
        StatusCode::CONFLICT,
        "platform.social_export.ended",
        "The import of this export has ended. Its operation says how.",
        false,
    )
});

/// `edge.upstream_unavailable` — 503. The route exists but its configured owner is absent.
static UPSTREAM_UNAVAILABLE: LazyLock<PublicFault> = LazyLock::new(|| {
    entry(
        StatusCode::SERVICE_UNAVAILABLE,
        "edge.upstream_unavailable",
        "The requested service is temporarily unavailable.",
        true,
    )
});

/// `edge.upstream_invalid_response` — 502. Edge could reach the configured service, but it did
/// not answer the shared error contract and is therefore not safe to pass through.
static UPSTREAM_INVALID_RESPONSE: LazyLock<PublicFault> = LazyLock::new(|| {
    entry(
        StatusCode::BAD_GATEWAY,
        "edge.upstream_invalid_response",
        "The requested service returned an invalid response.",
        true,
    )
});

/// `edge.upstream_timeout` — 504. The route's own header budget elapsed; this is distinct from a
/// client-side request timeout because retrying the same request may succeed after the service recovers.
static UPSTREAM_TIMEOUT: LazyLock<PublicFault> = LazyLock::new(|| {
    entry(
        StatusCode::GATEWAY_TIMEOUT,
        "edge.upstream_timeout",
        "The requested service took too long to respond.",
        true,
    )
});

/// `platform.auth.unauthenticated` — 401.
static UNAUTHENTICATED: LazyLock<PublicFault> = LazyLock::new(|| {
    entry(
        StatusCode::UNAUTHORIZED,
        "platform.auth.unauthenticated",
        "Authentication is required.",
        false,
    )
});

/// `platform.auth.forbidden` — 403. Authentication succeeded; retrying unchanged authority cannot.
static FORBIDDEN: LazyLock<PublicFault> = LazyLock::new(|| {
    entry(
        StatusCode::FORBIDDEN,
        "platform.auth.forbidden",
        "You are not allowed to perform this action.",
        false,
    )
});

/// `edge.capability_not_granted` — 403. The credential grants other capabilities, and repeating
/// the request with it cannot succeed.
static CAPABILITY_NOT_GRANTED: LazyLock<PublicFault> = LazyLock::new(|| {
    entry(
        StatusCode::FORBIDDEN,
        "edge.capability_not_granted",
        "This credential does not grant this capability.",
        false,
    )
});

/// `platform.auth.recent_sign_in_required` — 403. Not retryable as it is: a new sign-in is the fix.
static RECENT_SIGN_IN_REQUIRED: LazyLock<PublicFault> = LazyLock::new(|| {
    entry(
        StatusCode::FORBIDDEN,
        "platform.auth.recent_sign_in_required",
        "Sign in again to do this.",
        false,
    )
});

/// `platform.resource.not_found` — 404. Distinct from `platform.route.not_found`, which means no
/// route matched at all; this one means the route matched and the resource is not available to you.
static NOT_FOUND: LazyLock<PublicFault> = LazyLock::new(|| {
    entry(
        StatusCode::NOT_FOUND,
        "platform.resource.not_found",
        "No such resource.",
        false,
    )
});

/// `platform.request.invalid` — 400.
static INVALID_REQUEST: LazyLock<PublicFault> = LazyLock::new(|| {
    entry(
        StatusCode::BAD_REQUEST,
        "platform.request.invalid",
        "The request body is not valid for this endpoint.",
        false,
    )
});

/// `platform.request.idempotency_key_required` — 400.
static MISSING_IDEMPOTENCY_KEY: LazyLock<PublicFault> = LazyLock::new(|| {
    entry(
        StatusCode::BAD_REQUEST,
        "platform.request.idempotency_key_required",
        "This endpoint requires an Idempotency-Key header.",
        false,
    )
});

/// `platform.request.idempotency_conflict` — 409.
///
/// Retryable is false on purpose: repeating the identical request will conflict again. The client
/// must either wait for the first attempt or send a new key.
static IDEMPOTENCY_CONFLICT: LazyLock<PublicFault> = LazyLock::new(|| {
    entry(
        StatusCode::CONFLICT,
        "platform.request.idempotency_conflict",
        "That idempotency key is in use for a different request.",
        false,
    )
});

/// `platform.site.manifest_digest_stale` — 409. Not retryable: the same digest stays stale until the
/// owner approves the active manifest.
static MANIFEST_DIGEST_STALE: LazyLock<PublicFault> = LazyLock::new(|| {
    entry(
        StatusCode::CONFLICT,
        "platform.site.manifest_digest_stale",
        "The manifest is not the active manifest of the site.",
        false,
    )
});

/// `platform.site.hostname_taken` — 409. Not retryable: the hostname stays taken until the other
/// site's approval is withdrawn.
static SITE_HOSTNAME_TAKEN: LazyLock<PublicFault> = LazyLock::new(|| {
    entry(
        StatusCode::CONFLICT,
        "platform.site.hostname_taken",
        "Another approved site has this hostname.",
        false,
    )
});

/// `platform.passkey.limit_reached` — 409. Not retryable: the owner removes a passkey first.
static PASSKEY_LIMIT_REACHED: LazyLock<PublicFault> = LazyLock::new(|| {
    entry(
        StatusCode::CONFLICT,
        "platform.passkey.limit_reached",
        "You have the largest number of passkeys. Remove one first.",
        false,
    )
});

/// `platform.library.name_taken` — 409. Not retryable: the caller chooses another name.
static LIBRARY_NAME_TAKEN: LazyLock<PublicFault> = LazyLock::new(|| {
    entry(
        StatusCode::CONFLICT,
        "platform.library.name_taken",
        "This name is used already.",
        false,
    )
});

/// `platform.library.tag_limit_reached` — 409. Not retryable: the caller removes a tag first.
static LIBRARY_TAG_LIMIT_REACHED: LazyLock<PublicFault> = LazyLock::new(|| {
    entry(
        StatusCode::CONFLICT,
        "platform.library.tag_limit_reached",
        "This item has the largest number of tags. Remove one first.",
        false,
    )
});

/// `platform.library.source_removed` — 404. Not retryable: the user brings the source back first.
static LIBRARY_SOURCE_REMOVED: LazyLock<PublicFault> = LazyLock::new(|| {
    entry(
        StatusCode::NOT_FOUND,
        "platform.library.source_removed",
        "You deleted this from the library.",
        false,
    )
});

/// `platform.library.capture_running` — 409. Retryable: the capture ends on its own.
static LIBRARY_CAPTURE_RUNNING: LazyLock<PublicFault> = LazyLock::new(|| {
    entry(
        StatusCode::CONFLICT,
        "platform.library.capture_running",
        "This still runs. Delete it when it has ended.",
        true,
    )
});

/// `platform.library.open_question_limit_reached` — 429. Retryable: the open questions end on their own.
static OPEN_QUESTION_LIMIT_REACHED: LazyLock<PublicFault> = LazyLock::new(|| {
    entry(
        StatusCode::TOO_MANY_REQUESTS,
        "platform.library.open_question_limit_reached",
        "Your last questions have no answer yet. Wait for one, then ask again.",
        true,
    )
});

/// `platform.feed.limit_reached` — 409. Not retryable: the caller removes a subscription first.
static FEED_LIMIT_REACHED: LazyLock<PublicFault> = LazyLock::new(|| {
    entry(
        StatusCode::CONFLICT,
        "platform.feed.limit_reached",
        "You have the largest number of feeds. Remove one first.",
        false,
    )
});

/// `platform.operation.not_cancellable` — 409. Not retryable: no service would obey the request.
static OPERATION_NOT_CANCELLABLE: LazyLock<PublicFault> = LazyLock::new(|| {
    entry(
        StatusCode::CONFLICT,
        "platform.operation.not_cancellable",
        "This operation cannot be stopped.",
        false,
    )
});

/// `platform.route.not_found` — 404.
static ROUTE_NOT_FOUND: LazyLock<PublicFault> = LazyLock::new(|| {
    entry(
        StatusCode::NOT_FOUND,
        "platform.route.not_found",
        "No such resource.",
        false,
    )
});

/// `platform.route.method_not_allowed` — 405.
static METHOD_NOT_ALLOWED: LazyLock<PublicFault> = LazyLock::new(|| {
    entry(
        StatusCode::METHOD_NOT_ALLOWED,
        "platform.route.method_not_allowed",
        "That method is not allowed for this resource.",
        false,
    )
});

/// `platform.request.payload_too_large` — 413.
static PAYLOAD_TOO_LARGE: LazyLock<PublicFault> = LazyLock::new(|| {
    entry(
        StatusCode::PAYLOAD_TOO_LARGE,
        "platform.request.payload_too_large",
        "The request body exceeds the permitted size.",
        false,
    )
});

/// `platform.request.timeout` — 504. A gateway timeout, not a 408: RFC 9110 15.5.9 makes 408 a
/// statement that the CLIENT was slow, and Edge is a gateway in front of domain services.
static REQUEST_TIMEOUT: LazyLock<PublicFault> = LazyLock::new(|| {
    entry(
        StatusCode::GATEWAY_TIMEOUT,
        "platform.request.timeout",
        "The request took too long and was abandoned.",
        true,
    )
});

/// `platform.internal.error` — 500, and never retryable: an unclassified internal failure carries
/// no promise of transience, and marking it retryable invites a retry storm against a service that
/// is already broken.
static INTERNAL: LazyLock<PublicFault> = LazyLock::new(|| {
    entry(
        StatusCode::INTERNAL_SERVER_ERROR,
        "platform.internal.error",
        "The request could not be completed.",
        false,
    )
});
