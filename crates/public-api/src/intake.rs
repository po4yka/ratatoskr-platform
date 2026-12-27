//! The transaction every command-emitting route shares.
//!
//! A route that accepts work durably does five things in ONE transaction: it reserves the
//! idempotency key, creates the operation, enqueues the command, completes the reservation and
//! writes the audit record. A crash at any point leaves all five or none, which is what makes a
//! retried request safe. The routes differ in the operation they create and the command they
//! enqueue, and nothing else, so those two are the parameters.
//!
//! A route whose work Edge forwards itself (the notes write-mode switch) takes the same transaction
//! without the command, through [`mint`].

use axum::response::Response;
use platform_core::FailureKind;
use platform_eventing::Subject;
use platform_idempotency::{Digest, Outcome};
use platform_identity::SessionKind;
use platform_identity::audit::{self, AuditEvent, AuditOutcome};
use platform_operations::library_deletions::{self, Family, Item};
use uuid::Uuid;

use crate::{ApiState, Principal};

/// What a command-emitting route knows about its own request.
pub(crate) struct Intake<'a> {
    /// The route string the idempotency ledger keys on.
    pub(crate) route: &'static str,
    /// The kind of operation this route creates.
    pub(crate) kind: &'static str,
    /// The audit action recorded when the request is accepted.
    pub(crate) audit_action: &'static str,
    /// The caller's `Idempotency-Key`.
    pub(crate) key: &'a str,
    /// The exact bytes the request is fingerprinted over: everything that makes two requests the
    /// same or different (the body, and any path member that selects what the body acts on).
    pub(crate) fingerprint: &'a [u8],
    /// The request correlation (ADR-0007).
    pub(crate) correlation: &'a str,
    /// The one service the command is dispatched to, recorded on the operation as the only
    /// producer allowed to report for it (XR-021 R3-02).
    pub(crate) reporter: Option<&'static str>,
}

/// The command one accepted request produces, built once its operation exists.
pub(crate) struct Prepared {
    pub(crate) subject: Subject,
    /// The envelope's `command_id`, which is also the outbox row id and the `Nats-Msg-Id`.
    pub(crate) command_id: Uuid,
    pub(crate) payload: serde_json::Value,
}

/// The edit of a site owner session (SITE-027): a row of `operations.site_edits` that commits in
/// the transaction of its operation and its command, so that no command exists whose success or
/// conflict cannot reach the site.
pub(crate) struct SiteEditRow<'a> {
    pub(crate) site_id: &'a str,
    pub(crate) source_ref: &'a str,
    /// The content hash of the edit: the note's revision when the operation succeeds.
    pub(crate) revision: &'a str,
}

/// A row that commits with the operation and its command.
pub(crate) enum Companion<'a> {
    /// The edit of a site.
    SiteEdit(&'a SiteEditRow<'a>),
    /// The file of a capture.
    File(&'a crate::capture_files::CapturedFile<'a>),
    /// The source that leaves the library.
    LibraryDeletion(Family, Uuid),
}

impl Companion<'_> {
    async fn record(
        &self,
        transaction: &mut sqlx::PgTransaction<'_>,
        operation_id: Uuid,
        owner: Uuid,
    ) -> Result<(), FailureKind> {
        match self {
            Self::SiteEdit(row) => record(transaction, operation_id, row).await,
            Self::File(file) => file.record(transaction, operation_id).await,
            Self::LibraryDeletion(family, source_id) => {
                delete_from_library(transaction, operation_id, owner, *family, *source_id).await
            }
        }
    }
}

/// What [`mint`] did with one request.
pub(crate) enum Minted {
    /// A new operation exists, and the caller does the work that follows it.
    Fresh(Uuid),
    /// The key and the request were seen before: this is that operation, and nothing was done.
    Replayed(Uuid),
}

/// Reserve, create, enqueue, complete — in one transaction, so a crash at any point leaves all four
/// or none.
///
/// Shared by every command route along the boundary that means something: everything before it
/// decides whether this request is one we accept, `prepare` decides which command it becomes, and
/// this does the work.
pub(crate) async fn accept<F>(
    state: &ApiState,
    principal: Principal,
    intake: &Intake<'_>,
    answer: fn(Uuid) -> Response,
    prepare: F,
) -> Response
where
    F: FnOnce(&platform_operations::Operation, jiff::Timestamp) -> Result<Prepared, FailureKind>,
{
    match admit(state, principal, intake, None, |operation, now| {
        prepare(operation, now).map(Some)
    })
    .await
    {
        Ok(Minted::Fresh(operation_id) | Minted::Replayed(operation_id)) => answer(operation_id),
        Err(kind) => platform_http::reject(kind),
    }
}

/// Reserve, create, complete — in one transaction, with no command: for a route whose work Edge
/// forwards itself once the operation exists.
pub(crate) async fn mint(
    state: &ApiState,
    principal: Principal,
    intake: &Intake<'_>,
) -> Result<Minted, FailureKind> {
    admit(state, principal, intake, None, |_, _| Ok(None)).await
}

/// The one transaction of [`accept`] and [`mint`]. `prepare` returns the command to enqueue, or
/// `None` when the route enqueues none; `companion` is written with them.
/// `Err` is the refusal to answer.
pub(crate) async fn admit<F>(
    state: &ApiState,
    principal: Principal,
    intake: &Intake<'_>,
    companion: Option<Companion<'_>>,
    prepare: F,
) -> Result<Minted, FailureKind>
where
    F: FnOnce(
        &platform_operations::Operation,
        jiff::Timestamp,
    ) -> Result<Option<Prepared>, FailureKind>,
{
    let now = jiff::Timestamp::now();
    let Ok(mut transaction) = state.database.pool().begin().await else {
        tracing::error!("a transaction could not be started");
        return Err(FailureKind::RequestTimeout);
    };

    let reservation = match platform_idempotency::reserve(
        &mut transaction,
        principal.user_id,
        intake.route,
        intake.kind,
        Digest::of_key(intake.key),
        Digest::of_body(intake.fingerprint),
        now,
        key_lifetime(state, intake.kind),
    )
    .await
    {
        Ok(reservation) => reservation,
        Err(error) => {
            tracing::error!(%error, "the idempotency key could not be reserved");
            return Err(FailureKind::RequestTimeout);
        }
    };

    let record_id = match reservation.outcome() {
        Outcome::Proceed(record_id) => record_id,
        // S8.1: "Retrying the same payload returns the original operation."
        Outcome::Replay(operation_id) => return Ok(Minted::Replayed(operation_id)),
        Outcome::Refuse => return Err(FailureKind::IdempotencyConflict),
    };

    let operation = match platform_operations::accept(
        &mut *transaction,
        principal.user_id,
        intake.kind,
        intake.correlation,
        Some(intake.key),
        intake.reporter,
        now,
    )
    .await
    {
        Ok(operation) => operation,
        Err(error) => return Err(not_accepted(&error)),
    };

    mark_bot_capture(
        &mut transaction,
        &principal,
        intake.kind,
        operation.operation_id,
    )
    .await?;

    let prepared = prepare(&operation, now)?;

    if let Some(prepared) = prepared
        && let Err(error) = platform_eventing::enqueue(
            &mut *transaction,
            prepared.command_id,
            &prepared.subject,
            &prepared.payload,
            Some(operation.operation_id),
        )
        .await
    {
        tracing::error!(%error, "the command could not be enqueued");
        return Err(FailureKind::RequestTimeout);
    }

    if let Some(companion) = companion {
        companion
            .record(&mut transaction, operation.operation_id, principal.user_id)
            .await?;
    }

    if let Err(error) = platform_idempotency::complete(
        &mut *transaction,
        record_id,
        Some(operation.operation_id),
        202,
        now,
    )
    .await
    {
        tracing::error!(%error, "the idempotency record could not be completed");
        return Err(FailureKind::RequestTimeout);
    }

    // Inside the transaction, so the record and the thing it records commit together. An audited
    // action with no record, or a record for an action that rolled back, are both worse than
    // neither.
    let event = submission(
        intake.audit_action,
        &principal,
        operation.operation_id,
        intake.correlation,
    );
    if let Err(error) = audit::record(&mut *transaction, &event, now).await {
        tracing::error!(%error, "the capture could not be audited");
        return Err(FailureKind::RequestTimeout);
    }

    if let Err(error) = transaction.commit().await {
        // Nothing happened: no reservation, no operation, no command. The client may retry with the
        // same key and get a clean first attempt.
        tracing::error!(%error, "the capture transaction could not be committed");
        return Err(FailureKind::RequestTimeout);
    }

    Ok(Minted::Fresh(operation.operation_id))
}

/// The refusal of a request whose operation could not be accepted.
///
/// The ledger counts the route and the operation does not, so one key on two routes of one kind gets
/// here. No repeat can end that, while any other database error may pass.
pub(crate) fn not_accepted(error: &platform_operations::OperationError) -> FailureKind {
    if matches!(error, platform_operations::OperationError::KeyTaken) {
        return FailureKind::IdempotencyConflict;
    }
    tracing::error!(%error, "the operation could not be accepted");
    FailureKind::RequestTimeout
}

/// How long the key of an operation of `kind` is known.
fn key_lifetime(state: &ApiState, kind: &str) -> jiff::SignedDuration {
    if kind == crate::captures::OPERATION_KIND {
        platform_idempotency::CAPTURE_KEY_LIFETIME
    } else {
        state.idempotency_ttl
    }
}

/// Mark the work that the Telegram bot asked for, because the bot shows how it ends (`follow_by_bot`).
///
/// The bot is the only client with this kind of session, and it follows a capture and a new analysis of
/// an item to the end in the chat.
async fn mark_bot_capture(
    transaction: &mut sqlx::PgTransaction<'_>,
    principal: &Principal,
    kind: &str,
    operation_id: Uuid,
) -> Result<(), FailureKind> {
    let followed = [
        crate::captures::OPERATION_KIND,
        crate::library_reanalysis::REANALYSIS_KIND,
    ];
    if principal.kind != SessionKind::TelegramMiniApp || !followed.contains(&kind) {
        return Ok(());
    }
    platform_operations::follow_by_bot(&mut **transaction, operation_id)
        .await
        .map_err(|error| {
            tracing::error!(%error, "the operation could not be marked");
            FailureKind::RequestTimeout
        })
}

/// Store what leaves the library. The time of the request is taken under the lock of the captures, so
/// each capture of the user is from before the deletion or from after it.
async fn delete_from_library(
    transaction: &mut sqlx::PgTransaction<'_>,
    operation_id: Uuid,
    owner: Uuid,
    family: Family,
    source_id: Uuid,
) -> Result<(), FailureKind> {
    let failed = |error: platform_operations::OperationError| {
        tracing::error!(%error, "the deletion could not be recorded");
        FailureKind::RequestTimeout
    };
    library_deletions::lock_captures(transaction, owner)
        .await
        .map_err(|error| failed(error.into()))?;
    let item = Item {
        owner,
        family,
        source_id,
        requested_at: jiff::Timestamp::now(),
    };
    library_deletions::record(transaction, operation_id, &item)
        .await
        .map_err(failed)
}

/// Write the row of a site edit in the transaction of its operation.
async fn record(
    transaction: &mut sqlx::PgTransaction<'_>,
    operation_id: Uuid,
    row: &SiteEditRow<'_>,
) -> Result<(), FailureKind> {
    sqlx::query(
        "insert into operations.site_edits (operation_id, site_id, source_ref, revision, created_at)
         values ($1, $2, $3, $4, now())",
    )
    .bind(operation_id)
    .bind(row.site_id)
    .bind(row.source_ref)
    .bind(row.revision)
    .execute(&mut **transaction)
    .await
    .map(drop)
    .map_err(|error| {
        tracing::error!(%error, "the site edit could not be recorded");
        FailureKind::RequestTimeout
    })
}

/// The audit record of one accepted request.
///
/// Only the ALLOWED case exists, and that is a decision rather than an omission. These routes have
/// no authorization step beyond authentication, so there is no denial to record; a request that
/// fails authentication never reaches [`accept`], and an anonymous 401 has no actor to attribute: it
/// is counted by `http_server_request_duration_seconds{status}` and deliberately not written to a
/// table an unauthenticated caller could grow one row at a time.
fn submission(
    action: &'static str,
    principal: &Principal,
    operation_id: Uuid,
    correlation: &str,
) -> AuditEvent {
    AuditEvent {
        audit_event_id: Uuid::now_v7(),
        actor_user_id: Some(principal.user_id),
        actor_session_id: Some(principal.session_id),
        action,
        target_kind: "operation",
        target_id: Some(operation_id),
        outcome: AuditOutcome::Allowed,
        correlation_id: correlation.to_owned(),
    }
}
