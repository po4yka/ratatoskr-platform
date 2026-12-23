//! The site event stream `GET /v1/sites/{site}/events` (workspace change
//! `add-site-owner-editing-and-live`, design D5; spec `site-live-events`).
//!
//! One fan-out in Edge: Edge's durable `platform_site_events` feeds [`SiteEventProjection`], which
//! appends each event to a buffer of its site in [`SiteEventHub`]. Every connection reads from that
//! buffer, so the cost of the bus does not grow with the number of open pages. A buffer keeps the
//! last 256 events or the last 24 hours, whichever is smaller. An event id is `<epoch>.<sequence>`:
//! the sequence increases within a site, and the epoch changes with every start of Edge, so an id
//! from before a start is unknown and the stream answers it with `resync`.
//!
//! Anonymous connections have a bound per client and a bound per site; the client is the key of
//! the `public` class (`X-Ratatoskr-Client-IP` from the sites gateway only). The connections of the
//! site's owner sessions count against neither, and have their own bound per site. An owner
//! connection ends when its session ends: at the session's expiry or idle limit, and within one
//! check after a revocation (revoke-site, a withdrawal of the site).

use std::collections::{HashMap, VecDeque};
use std::convert::Infallible;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse as _, Response};
use futures_util::stream::Stream;
use platform_core::FailureKind;
use platform_eventing::inbox::Outcome;
use platform_eventing::{EventingError, Handler, Incoming};
use ratatoskr_identifiers::{DigestHex, NotesConflictId, OperationId};
use ratatoskr_sites_contracts::{
    DraftChanged, DraftNotice, EditCompletedNotice, EditConflictedNotice, ReleaseNotice,
    ReleasePublished, SiteEvent, SourceRef,
};
use tokio::sync::watch;

/// Edge's durable that feeds the hub, and its two filters (`platform_eventing::stream`).
pub use platform_eventing::{SITE_EVENTS_CONSUMER, SITE_EVENTS_SUBJECTS};

/// The most events a site keeps for a resume.
const WINDOW_EVENTS: usize = 256;

/// The oldest event a site keeps for a resume.
const WINDOW_AGE: jiff::SignedDuration = jiff::SignedDuration::from_hours(24);

/// The most sites whose buffers the hub keeps. Approved sites are few; the bound keeps a flood of
/// site ids from growing the map.
const SITES_MAX: usize = 1024;

/// How often an idle stream sends a comment.
const KEEP_ALIVE: Duration = Duration::from_secs(15);

/// The bounds of the anonymous connections of the stream (design D5; the defaults are starting
/// values to measure).
#[derive(Debug, Clone, Copy)]
pub struct SiteStreamLimits {
    /// Anonymous connections of one client on one site.
    pub per_client: usize,
    /// Anonymous connections on one site.
    pub per_site: usize,
    /// Connections of the owner sessions of one site.
    pub per_site_owner: usize,
    /// How often an owner connection checks that its session is still live.
    pub owner_check: Duration,
}

impl Default for SiteStreamLimits {
    fn default() -> Self {
        Self {
            per_client: 4,
            per_site: 64,
            per_site_owner: 16,
            owner_check: KEEP_ALIVE * 4,
        }
    }
}

/// One stored event.
#[derive(Debug, Clone)]
struct Stored {
    sequence: u64,
    at: jiff::Timestamp,
    event: SiteEvent,
}

/// The buffer and the anonymous connections of one site.
#[derive(Debug, Default)]
struct SiteLog {
    /// The sequence of the last event, 0 before the first.
    last: u64,
    events: VecDeque<Stored>,
    anonymous: usize,
    clients: HashMap<String, usize>,
    owners: usize,
    /// The sequence of the last event, for the connections of this site only: a connection
    /// wakes for the events of its own site (review L7).
    wake: watch::Sender<u64>,
}

/// An event of a delivery that has not settled: its site, the event, and the event's time.
type Staged = (String, SiteEvent, jiff::Timestamp);

/// The per-site buffers of the site event stream.
#[derive(Debug)]
pub struct SiteEventHub {
    epoch: String,
    sites: Mutex<HashMap<String, SiteLog>>,
    /// The events of deliveries whose transaction has not settled yet, by message id.
    staged: Mutex<HashMap<uuid::Uuid, Vec<Staged>>>,
}

impl Default for SiteEventHub {
    fn default() -> Self {
        Self {
            epoch: uuid::Uuid::now_v7().simple().to_string(),
            sites: Mutex::new(HashMap::new()),
            staged: Mutex::new(HashMap::new()),
        }
    }
}

/// What a connection reads next.
enum Read {
    /// The events after the cursor that the caller may see, and the new cursor.
    Events(Vec<(u64, SiteEvent)>, u64),
    /// Some events after the cursor are no longer kept: `resync`, then after this sequence.
    Resync(u64),
}

impl SiteEventHub {
    /// Hold `event` of `site` until the delivery of `message` settles (review L6). The event is
    /// kept by its own time: the envelope's `occurred_at`, or `now` without one.
    fn stage(&self, message: &Incoming, site: String, event: SiteEvent, now: jiff::Timestamp) {
        let at = message
            .payload
            .get("occurred_at")
            .and_then(serde_json::Value::as_str)
            .and_then(|occurred| occurred.parse::<jiff::Timestamp>().ok())
            .map_or(now, |occurred| occurred.min(now));
        self.staged
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(message.message_id)
            .or_default()
            .push((site, event, at));
    }

    /// The delivery of `message_id` settled: append its events when it committed, else drop
    /// them.
    pub fn settle(&self, message_id: uuid::Uuid, committed: bool) {
        let staged = self
            .staged
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&message_id);
        if committed {
            let now = jiff::Timestamp::now();
            for (site, event, at) in staged.into_iter().flatten() {
                self.push(&site, event, at, now);
            }
        }
    }

    /// Append `event` of the time `at` to the buffer of `site` and wake its connections. An event
    /// older than the window at `now` is not kept.
    fn push(&self, site: &str, event: SiteEvent, at: jiff::Timestamp, now: jiff::Timestamp) {
        if at < now - WINDOW_AGE {
            tracing::debug!("a site event older than the window is not kept");
            return;
        }
        {
            let mut sites = self.sites.lock().unwrap_or_else(PoisonError::into_inner);
            if !sites.contains_key(site) && sites.len() >= SITES_MAX {
                tracing::warn!("the site event hub is full; an event of a new site is dropped");
                return;
            }
            let log = sites.entry(site.to_owned()).or_default();
            log.last += 1;
            let sequence = log.last;
            log.events.push_back(Stored {
                sequence,
                at,
                event,
            });
            while log.events.len() > WINDOW_EVENTS
                || log
                    .events
                    .front()
                    .is_some_and(|oldest| oldest.at < now - WINDOW_AGE)
            {
                log.events.pop_front();
            }
            log.wake.send_replace(sequence);
        }
    }

    /// The wake of the connections of `site`.
    fn subscribe(&self, site: &str) -> watch::Receiver<u64> {
        let mut sites = self.sites.lock().unwrap_or_else(PoisonError::into_inner);
        sites.entry(site.to_owned()).or_default().wake.subscribe()
    }

    fn id(&self, sequence: u64) -> String {
        format!("{}.{sequence}", self.epoch)
    }

    /// The cursor of a connection that sends `last_event_id`: the sequence of that event when this
    /// process issued it and it is not newer than the last event; else `None`, and the connection
    /// starts with `resync`.
    fn cursor_of(&self, site: &str, last_event_id: &str) -> Option<u64> {
        let last = self.read(site, u64::MAX, true);
        let last = match last {
            Read::Events(_, last) | Read::Resync(last) => last,
        };
        last_event_id
            .split_once('.')
            .filter(|(epoch, _)| *epoch == self.epoch)
            .and_then(|(_, sequence)| sequence.parse::<u64>().ok())
            .filter(|sequence| *sequence <= last)
    }

    /// The events of `site` after `cursor` that the caller may see. Under one lock, so that the new
    /// cursor and the events agree.
    fn read(&self, site: &str, cursor: u64, owner: bool) -> Read {
        let sites = self.sites.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(log) = sites.get(site) else {
            return Read::Events(Vec::new(), 0);
        };
        if cursor < log.last
            && log
                .events
                .front()
                .is_some_and(|oldest| cursor + 1 < oldest.sequence)
        {
            return Read::Resync(log.last);
        }
        let events = log
            .events
            .iter()
            .filter(|stored| stored.sequence > cursor)
            .filter(|stored| owner || matches!(stored.event, SiteEvent::ReleasePublished(_)))
            .map(|stored| (stored.sequence, stored.event.clone()))
            .collect();
        Read::Events(events, log.last)
    }

    /// Count one connection on `site`, or refuse it above a bound: an anonymous connection of
    /// `client`, or an owner connection when `client` is `None`.
    fn admit(
        self: &Arc<Self>,
        site: &str,
        client: Option<&str>,
        limits: SiteStreamLimits,
    ) -> Option<Admitted> {
        let mut sites = self.sites.lock().unwrap_or_else(PoisonError::into_inner);
        if !sites.contains_key(site) && sites.len() >= SITES_MAX {
            return None;
        }
        let log = sites.entry(site.to_owned()).or_default();
        if let Some(client) = client {
            let of_client = log.clients.get(client).copied().unwrap_or(0);
            if log.anonymous >= limits.per_site || of_client >= limits.per_client {
                return None;
            }
            log.anonymous += 1;
            log.clients.insert(client.to_owned(), of_client + 1);
        } else {
            if log.owners >= limits.per_site_owner {
                return None;
            }
            log.owners += 1;
        }
        Some(Admitted {
            hub: Arc::clone(self),
            site: site.to_owned(),
            client: client.map(str::to_owned),
        })
    }
}

/// One counted connection; dropping it, when the client goes away or the stream ends, releases
/// the count. `client` is `None` for an owner connection.
struct Admitted {
    hub: Arc<SiteEventHub>,
    site: String,
    client: Option<String>,
}

impl Drop for Admitted {
    fn drop(&mut self) {
        let mut sites = self
            .hub
            .sites
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let Some(log) = sites.get_mut(&self.site) else {
            return;
        };
        let Some(client) = &self.client else {
            log.owners = log.owners.saturating_sub(1);
            return;
        };
        log.anonymous = log.anonymous.saturating_sub(1);
        if let Some(count) = log.clients.get_mut(client) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                log.clients.remove(client);
            }
        }
    }
}

/// The site owner session of an owner connection, which the connection checks (review M3).
#[derive(Debug, Clone)]
pub(crate) struct OwnerWatch {
    pub(crate) pool: sqlx::PgPool,
    /// The digest of the session's cookie.
    pub(crate) token: platform_identity::SecretDigest,
    /// The audience of the site.
    pub(crate) audience: String,
    /// When the session ends unless it is used again: its idle limit or its expiry.
    pub(crate) ends_at: jiff::Timestamp,
}

impl OwnerWatch {
    /// Whether the session is still live: before its end, and not revoked. A failed read ends the
    /// connection; the client opens a new one.
    ///
    /// A live session sets the end again from its last use (review L-2), so the stream of an owner
    /// who keeps using the site is not cut at the idle end of its opening.
    async fn live(&mut self) -> bool {
        let now = jiff::Timestamp::now();
        let session =
            platform_identity::session::authenticate(&self.pool, self.token, &self.audience, now)
                .await;
        let Ok(Some(session)) = session else {
            return false;
        };
        if session.kind != platform_identity::SessionKind::SiteOwner {
            return false;
        }
        let used = session.last_seen_at.unwrap_or(session.issued_at);
        self.ends_at = session
            .expires_at
            .min(used + platform_identity::session::SITE_OWNER_IDLE);
        true
    }

    /// When the next check is due: at `next_check`, or sooner when the session ends sooner.
    fn due(
        &self,
        next_check: tokio::time::Instant,
        now: tokio::time::Instant,
    ) -> tokio::time::Instant {
        let left = self.ends_at.duration_since(jiff::Timestamp::now());
        next_check.min(now + Duration::try_from(left).unwrap_or(Duration::ZERO))
    }
}

/// One connection of the stream, after the capability check: `owner` for a connection of a site
/// owner session of the site, else `client` is the client key of the anonymous connection.
pub(crate) struct Connection<'a> {
    pub(crate) site: &'a str,
    pub(crate) owner: Option<OwnerWatch>,
    pub(crate) client: &'a str,
    pub(crate) last_event_id: Option<&'a str>,
}

/// `GET /v1/sites/{site}/events`: the stream of one connection, or the retryable overloaded error
/// above a bound of anonymous connections.
pub(crate) fn stream(
    hub: &Arc<SiteEventHub>,
    limits: SiteStreamLimits,
    connection: &Connection<'_>,
) -> Response {
    let client = connection.owner.is_none().then_some(connection.client);
    let Some(admitted) = hub.admit(connection.site, client, limits) else {
        return platform_http::reject(FailureKind::Overloaded);
    };
    let mut reader = Reader {
        hub: Arc::clone(hub),
        site: connection.site.to_owned(),
        owner: connection.owner.is_some(),
        watch: connection.owner.clone(),
        check_every: limits.owner_check,
        wake: hub.subscribe(connection.site),
        next_check: tokio::time::Instant::now() + limits.owner_check,
        pending: VecDeque::new(),
        cursor: 0,
        _admitted: admitted,
    };
    let resumed = connection
        .last_event_id
        .map(|raw| hub.cursor_of(connection.site, raw));
    match resumed {
        None => reader.cursor = reader.last(),
        Some(Some(cursor)) => reader.cursor = cursor,
        Some(None) => {
            let last = reader.last();
            reader.resync(last);
        }
    }
    Sse::new(reader.events())
        .keep_alive(KeepAlive::new().interval(KEEP_ALIVE))
        .into_response()
}

/// The state of one connection.
struct Reader {
    hub: Arc<SiteEventHub>,
    site: String,
    owner: bool,
    watch: Option<OwnerWatch>,
    check_every: Duration,
    wake: watch::Receiver<u64>,
    /// When an owner connection checks its session next. An event does not move it (review M-A).
    next_check: tokio::time::Instant,
    pending: VecDeque<Event>,
    cursor: u64,
    _admitted: Admitted,
}

impl Reader {
    fn events(self) -> impl Stream<Item = Result<Event, Infallible>> + Send {
        futures_util::stream::unfold(self, |mut reader| async move {
            loop {
                if !reader.still_live().await {
                    return None;
                }
                if let Some(event) = reader.pending.pop_front() {
                    return Some((Ok(event), reader));
                }
                reader.fill();
                if !reader.pending.is_empty() {
                    continue;
                }
                let woken = match &reader.watch {
                    None => reader.wake.changed().await,
                    Some(watch) => {
                        let due = watch.due(reader.next_check, tokio::time::Instant::now());
                        tokio::select! {
                            woken = reader.wake.changed() => woken,
                            () = tokio::time::sleep_until(due) => continue,
                        }
                    }
                };
                if woken.is_err() {
                    return None;
                }
            }
        })
    }

    /// Whether an owner connection's session is still live, checked when the check is due and
    /// whatever events arrived since the last one; an anonymous connection always is.
    async fn still_live(&mut self) -> bool {
        let Some(watch) = &mut self.watch else {
            return true;
        };
        let now = tokio::time::Instant::now();
        if now < watch.due(self.next_check, now) {
            return true;
        }
        let live = watch.live().await;
        self.next_check = tokio::time::Instant::now() + self.check_every;
        live
    }

    fn last(&self) -> u64 {
        match self.hub.read(&self.site, u64::MAX, true) {
            Read::Events(_, last) | Read::Resync(last) => last,
        }
    }

    /// Queue `resync` and continue after `last`.
    fn resync(&mut self, last: u64) {
        self.cursor = last;
        self.pending
            .push_back(frame(&self.hub.id(last), &SiteEvent::Resync));
    }

    /// Queue the events after the cursor, or `resync` when some are no longer kept.
    fn fill(&mut self) {
        match self.hub.read(&self.site, self.cursor, self.owner) {
            Read::Events(events, last) => {
                for (sequence, event) in events {
                    self.pending
                        .push_back(frame(&self.hub.id(sequence), &event));
                }
                self.cursor = self.cursor.max(last);
            }
            Read::Resync(last) => self.resync(last),
        }
    }
}

/// One SSE block: the id, the event type and the `sites/site-event.v1` document as data.
fn frame(id: &str, event: &SiteEvent) -> Event {
    let document = serde_json::to_value(event).unwrap_or_default();
    let kind = document
        .get("type")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("resync")
        .to_owned();
    Event::default()
        .id(id)
        .event(kind)
        .data(document.to_string())
}

/// Applies `evt.sites.release.published.v1` and `evt.sites.draft.changed.v1` to the hub.
#[derive(Debug, Clone)]
pub struct SiteEventProjection {
    /// The hub that the streams read.
    pub hub: Arc<SiteEventHub>,
}

impl SiteEventProjection {
    /// Stage the event that `message` carries, or reject a message that is not one.
    fn stage(&self, message: &Incoming, now: jiff::Timestamp) -> Outcome {
        let Some(payload) = message.payload.get("payload").cloned() else {
            return Outcome::Rejected;
        };
        let (site, event) = match message.subject.as_str() {
            "evt.sites.release.published.v1" => {
                let Ok(release) = serde_json::from_value::<ReleasePublished>(payload) else {
                    return Outcome::Rejected;
                };
                (
                    release.site_id,
                    SiteEvent::ReleasePublished(ReleaseNotice {
                        release_id: release.release_id,
                        published_at: release.published_at,
                    }),
                )
            }
            "evt.sites.draft.changed.v1" => {
                let Ok(draft) = serde_json::from_value::<DraftChanged>(payload) else {
                    return Outcome::Rejected;
                };
                (
                    draft.site_id,
                    SiteEvent::DraftChanged(DraftNotice {
                        source_ref: draft.source_ref,
                        revision: draft.revision,
                        slug: draft.slug,
                    }),
                )
            }
            _ => return Outcome::Rejected,
        };
        self.hub
            .stage(message, site.as_str().to_owned(), event, now);
        Outcome::Applied
    }
}

impl Handler for SiteEventProjection {
    fn handle(
        &self,
        _transaction: &mut sqlx::PgTransaction<'_>,
        message: &Incoming,
        now: jiff::Timestamp,
    ) -> impl Future<Output = Result<Outcome, EventingError>> {
        std::future::ready(Ok(self.stage(message, now)))
    }

    fn settled(&self, message: &Incoming, committed: bool) {
        self.hub.settle(message.message_id, committed);
    }
}

/// Applies the reports of every producer to the operation projection, as Edge always did, and
/// sends `edit.completed` to the owner sessions of the site of an edit when its operation succeeds:
/// the vault has the write, and the edit's content is the note's revision.
#[derive(Debug, Clone)]
pub struct SiteEditReports {
    /// The hub that the streams read.
    pub hub: Arc<SiteEventHub>,
}

impl Handler for SiteEditReports {
    async fn handle(
        &self,
        transaction: &mut sqlx::PgTransaction<'_>,
        message: &Incoming,
        now: jiff::Timestamp,
    ) -> Result<Outcome, EventingError> {
        let outcome = platform_operations::ProgressProjection
            .handle(transaction, message, now)
            .await?;
        if outcome != Outcome::Applied {
            return Ok(outcome);
        }
        let Some(operation_id) = operation_of(message) else {
            return Ok(outcome);
        };
        let completed: Option<(String, String, String)> = sqlx::query_as(
            "select e.site_id, e.source_ref, e.revision
               from operations.site_edits e
               join operations.operations o on o.operation_id = e.operation_id
              where e.operation_id = $1 and o.status = 'succeeded'",
        )
        .bind(operation_id)
        .fetch_optional(&mut **transaction)
        .await
        .map_err(query_failed)?;
        if let Some((site, source_ref, revision)) = completed
            && let Some(event) = edit_completed(operation_id, &source_ref, &revision)
        {
            self.hub.stage(message, site, event, now);
        }
        Ok(outcome)
    }

    fn settled(&self, message: &Incoming, committed: bool) {
        self.hub.settle(message.message_id, committed);
    }
}

/// Applies the conflict events of `ratatoskr-notes` to the operation projection, as Edge always
/// did, and sends `edit.conflicted` to the owner sessions of the site of an edit that met a
/// conflict.
#[derive(Debug, Clone)]
pub struct SiteEditConflicts {
    /// The hub that the streams read.
    pub hub: Arc<SiteEventHub>,
}

impl Handler for SiteEditConflicts {
    async fn handle(
        &self,
        transaction: &mut sqlx::PgTransaction<'_>,
        message: &Incoming,
        now: jiff::Timestamp,
    ) -> Result<Outcome, EventingError> {
        let outcome = platform_operations::NotesConflictProjection
            .handle(transaction, message, now)
            .await?;
        if outcome != Outcome::Applied || message.subject.as_str() != "evt.notes.conflict.raised.v1"
        {
            return Ok(outcome);
        }
        let payload = message.payload.get("payload");
        let conflict = payload
            .and_then(|payload| payload.get("conflict_id"))
            .cloned()
            .and_then(|id| serde_json::from_value::<NotesConflictId>(id).ok());
        let (Some(operation_id), Some(conflict_id)) = (operation_of(message), conflict) else {
            return Ok(outcome);
        };
        let edit: Option<(String, String)> = sqlx::query_as(
            "select site_id, source_ref from operations.site_edits where operation_id = $1",
        )
        .bind(operation_id)
        .fetch_optional(&mut **transaction)
        .await
        .map_err(query_failed)?;
        if let Some((site, source_ref)) = edit
            && let Ok(source_ref) = SourceRef::parse(&source_ref)
        {
            let event = SiteEvent::EditConflicted(EditConflictedNotice {
                operation_id: OperationId(operation_id),
                conflict_id,
                source_ref,
            });
            self.hub.stage(message, site, event, now);
        }
        Ok(outcome)
    }

    fn settled(&self, message: &Incoming, committed: bool) {
        self.hub.settle(message.message_id, committed);
    }
}

/// The operation that a report or a conflict event names.
fn operation_of(message: &Incoming) -> Option<uuid::Uuid> {
    message
        .payload
        .get("payload")?
        .get("operation_id")?
        .as_str()?
        .parse()
        .ok()
}

fn edit_completed(operation_id: uuid::Uuid, source_ref: &str, revision: &str) -> Option<SiteEvent> {
    Some(SiteEvent::EditCompleted(EditCompletedNotice {
        operation_id: OperationId(operation_id),
        source_ref: SourceRef::parse(source_ref).ok()?,
        revision: DigestHex::parse(revision).ok()?,
    }))
}

fn query_failed(error: sqlx::Error) -> EventingError {
    EventingError::Persistence(platform_persistence::PersistenceError::Query(error))
}
