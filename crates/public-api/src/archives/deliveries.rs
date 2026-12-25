//! The running deliveries of finalized archives.
//!
//! One archive can take many minutes, and a request cannot wait that long: the proxy in front of
//! Edge gives up first. So a delivery is a task of its own. A request starts it or joins it, waits
//! for a while and answers that it runs. The task ends when the importer has answered, and no
//! client that goes away stops it.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::response::Response;
use platform_core::FailureKind;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use uuid::Uuid;

use super::family::{Family, Owner};

/// How many deliveries run at a time. Each one reads its archive twice from the one disk of the host.
pub const MAX_RUNNING: usize = 4;

/// How many final refusals Edge remembers for a device that was not there when they came.
const MAX_REFUSALS: usize = 64;

/// The largest answer that is remembered. It is above every error envelope that Edge accepts.
const MAX_ANSWER_BYTES: usize = 256 * 1024;

/// How long a stop waits for the tasks after it has cancelled them.
const STOP_LIMIT: Duration = Duration::from_secs(5);

/// The longest time that one request waits for a delivery. The export agent gives a request up after
/// 60 seconds without data, and the public proxy after about 100, so Edge answers well before both.
const LONGEST_WAIT: Duration = Duration::from_secs(30);

/// How long one finalize request waits, when Edge ends every request after `request_timeout`.
#[must_use]
pub fn request_wait(request_timeout: Duration) -> Duration {
    // A fifth of the time is left for the checks before the wait and for the answer after it.
    LONGEST_WAIT.min(request_timeout.saturating_mul(4) / 5)
}

/// Who may see a delivery: the binding of its transfer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Key {
    pub(super) token: String,
    pub(super) operation_id: Uuid,
    pub(super) family: Family,
    pub(super) owner: Owner,
    pub(super) provider: String,
}

/// How a delivery ended.
pub(super) struct Ended {
    pub(super) response: Response,
    /// Whether another finalize of this session can never succeed, so that the answer must outlive
    /// the session.
    pub(super) is_final_refusal: bool,
}

impl From<Response> for Ended {
    fn from(response: Response) -> Self {
        Self {
            response,
            is_final_refusal: false,
        }
    }
}

/// A response that more than one request can answer with.
#[derive(Clone)]
struct Answer {
    head: http::response::Parts,
    body: Bytes,
}

impl Answer {
    async fn read(response: Response) -> Self {
        let (head, body) = response.into_parts();
        if let Ok(body) = axum::body::to_bytes(body, MAX_ANSWER_BYTES).await {
            Self { head, body }
        } else {
            let (head, _) =
                platform_http::reject(FailureKind::UpstreamInvalidResponse).into_parts();
            Self {
                head,
                body: Bytes::new(),
            }
        }
    }

    fn response(self) -> Response {
        Response::from_parts(self.head, Body::from(self.body))
    }
}

type Waiting = watch::Receiver<Option<Answer>>;

struct Running {
    key: Key,
    answer: Waiting,
}

#[derive(Default)]
struct Known {
    /// By token.
    running: BTreeMap<String, Running>,
    /// Oldest first.
    refusals: std::collections::VecDeque<(Key, Answer)>,
}

/// Every delivery of this process.
pub struct Deliveries {
    known: Mutex<Known>,
    wait: Duration,
    tasks: TaskTracker,
    stop: CancellationToken,
}

impl core::fmt::Debug for Deliveries {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("Deliveries")
            .field("running", &self.tasks.len())
            .field("wait", &self.wait)
            .finish_non_exhaustive()
    }
}

/// Takes the delivery out of the running ones when its task ends, also when it panics.
struct Registration {
    deliveries: Arc<Deliveries>,
    token: String,
}

impl Drop for Registration {
    fn drop(&mut self) {
        self.deliveries.known().running.remove(&self.token);
    }
}

impl Deliveries {
    /// No delivery yet. One request waits `wait` for its delivery before it answers that it runs.
    #[must_use]
    pub fn new(wait: Duration) -> Self {
        Self {
            known: Mutex::default(),
            wait,
            tasks: TaskTracker::new(),
            stop: CancellationToken::new(),
        }
    }

    fn known(&self) -> MutexGuard<'_, Known> {
        // Every change is one call on a collection, so a panic leaves nothing half done.
        self.known.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether the archive of this session is on its way, so that its chunks must stay.
    #[must_use]
    pub fn is_running(&self, token: &str) -> bool {
        self.known().running.contains_key(token)
    }

    /// The answer of the delivery that runs for `key`, or of the one that was refused for good.
    /// `None` when Edge knows neither, and also for a caller that does not own it.
    pub(super) async fn join(&self, key: &Key) -> Option<Response> {
        let waiting = {
            let known = self.known();
            if let Some((_, answer)) = known.refusals.iter().find(|(owner, _)| owner == key) {
                return Some(answer.clone().response());
            }
            known
                .running
                .get(&key.token)
                .filter(|running| running.key == *key)
                .map(|running| running.answer.clone())
        }?;
        Some(self.answer(key.family, waiting).await)
    }

    /// Start `work` for `key` in a task, or join the one that runs, and wait for its answer.
    pub(super) async fn run<W>(self: &Arc<Self>, key: Key, work: W) -> Response
    where
        W: Future<Output = Ended> + Send + 'static,
    {
        let family = key.family;
        let waiting = {
            let mut known = self.known();
            if let Some(running) = known.running.get(&key.token) {
                running.answer.clone()
            } else {
                if self.stop.is_cancelled() {
                    return platform_http::reject(key.family.finalize_running());
                }
                if known.running.len() >= MAX_RUNNING {
                    return platform_http::reject(FailureKind::Overloaded);
                }
                let (sender, answer) = watch::channel(None);
                known.running.insert(
                    key.token.clone(),
                    Running {
                        key: key.clone(),
                        answer: answer.clone(),
                    },
                );
                let registration = Registration {
                    deliveries: Arc::clone(self),
                    token: key.token.clone(),
                };
                self.tasks
                    .spawn(Self::deliver(registration, key, sender, work));
                answer
            }
        };
        self.answer(family, waiting).await
    }

    async fn deliver<W>(
        registration: Registration,
        key: Key,
        sender: watch::Sender<Option<Answer>>,
        work: W,
    ) where
        W: Future<Output = Ended>,
    {
        let deliveries = Arc::clone(&registration.deliveries);
        let Some(ended) = deliveries.stop.run_until_cancelled(work).await else {
            tracing::info!(
                operation_id = %key.operation_id,
                "a stop ended an archive delivery; the next finalize starts it again",
            );
            return;
        };
        let answer = Answer::read(ended.response).await;
        if ended.is_final_refusal {
            let mut known = deliveries.known();
            if known.refusals.len() >= MAX_REFUSALS {
                known.refusals.pop_front();
            }
            known.refusals.push_back((key, answer.clone()));
        }
        // The result is stored before the registration goes, so a finalize never finds neither.
        drop(registration);
        let _ = sender.send(Some(answer));
    }

    async fn answer(&self, family: Family, mut waiting: Waiting) -> Response {
        match tokio::time::timeout(self.wait, waiting.wait_for(Option::is_some)).await {
            Ok(Ok(answer)) => answer.clone().map_or_else(
                || platform_http::reject(family.finalize_running()),
                Answer::response,
            ),
            // The time of the request is over, or the task ended without an answer: a stop of Edge.
            Ok(Err(_)) | Err(_) => platform_http::reject(family.finalize_running()),
        }
    }

    /// End every delivery. The importer sees a body that broke off, the sessions stay open, and the
    /// next process starts again at the next finalize.
    pub async fn stop(&self) {
        self.stop.cancel();
        self.tasks.close();
        if tokio::time::timeout(STOP_LIMIT, self.tasks.wait())
            .await
            .is_err()
        {
            tracing::warn!("an archive delivery did not end in time");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Duration, request_wait};

    #[test]
    fn a_request_waits_less_than_edge_and_its_proxy_allow() {
        assert_eq!(
            request_wait(Duration::from_secs(300)),
            Duration::from_secs(30)
        );
        assert_eq!(
            request_wait(Duration::from_secs(15)),
            Duration::from_secs(12)
        );
    }
}
