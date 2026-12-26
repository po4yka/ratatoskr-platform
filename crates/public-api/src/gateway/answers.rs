//! Whether the connected services answer, for `GET /v1/status`.
//!
//! That a service answers and that it gives a capability document are two facts: most services serve
//! no such document.

use std::collections::BTreeMap;
use std::time::Duration;

use axum::body::Body;

use super::{Gateway, MAX_ERROR_ENVELOPE_BYTES};

/// The time that one service has for its whole answer, the body included.
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// What the probes saw of one service.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct ServiceAnswer {
    /// Whether the last probe got an answer.
    pub(crate) answers: bool,
    /// The time of the last answer.
    pub(crate) answered_at: Option<jiff::Timestamp>,
}

/// The last observation of each service that a probe asked.
pub(super) type Answers = tokio::sync::RwLock<BTreeMap<String, ServiceAnswer>>;

impl Gateway {
    /// What the last probes saw, one entry for each configured service.
    pub(crate) async fn service_answers(&self) -> Vec<ServiceAnswer> {
        let answers = self.answers.read().await;
        self.routes
            .keys()
            .map(|service| answers.get(service).copied().unwrap_or_default())
            .collect()
    }

    /// Whether a service outside the route table answers its readiness request with `200` in time.
    pub(crate) async fn is_ready(&self, request: hyper::Request<Body>) -> bool {
        tokio::time::timeout(PROBE_TIMEOUT, self.client.request(request))
            .await
            .is_ok_and(|answer| {
                answer.is_ok_and(|response| response.status() == http::StatusCode::OK)
            })
    }

    /// The status and the body of one call to a service outside the route table, or `None` when no answer
    /// came within `limit`. The body is `None` when it is larger than `max_bytes` or was cut off.
    pub(crate) async fn exchange(
        &self,
        request: hyper::Request<Body>,
        limit: Duration,
        max_bytes: usize,
    ) -> Option<(http::StatusCode, Option<axum::body::Bytes>)> {
        let exchange = async {
            let response = self.client.request(request).await.ok()?;
            let status = response.status();
            let body = axum::body::to_bytes(Body::new(response.into_body()), max_bytes)
                .await
                .ok();
            Some((status, body))
        };
        tokio::time::timeout(limit, exchange).await.ok()?
    }

    /// Ask `service` for its capability document, and record whether it answered.
    ///
    /// A complete response below 500 is an answer, whatever it says. Only a success holds a document.
    pub(super) async fn probe(
        &self,
        service: &str,
        request: hyper::Request<Body>,
    ) -> Option<serde_json::Value> {
        let exchange = async {
            let response = self.client.request(request).await.ok()?;
            let status = response.status();
            let body =
                axum::body::to_bytes(Body::new(response.into_body()), MAX_ERROR_ENVELOPE_BYTES)
                    .await
                    .ok()?;
            Some((status, body))
        };
        let answer = tokio::time::timeout(PROBE_TIMEOUT, exchange)
            .await
            .ok()
            .flatten()
            .filter(|(status, _)| !status.is_server_error());

        let mut answers = self.answers.write().await;
        let entry = answers.entry(service.to_owned()).or_default();
        entry.answers = answer.is_some();
        if entry.answers {
            entry.answered_at = Some(jiff::Timestamp::now());
        }
        drop(answers);

        answer
            .filter(|(status, _)| status.is_success())
            .and_then(|(_, body)| serde_json::from_slice(&body).ok())
    }
}
