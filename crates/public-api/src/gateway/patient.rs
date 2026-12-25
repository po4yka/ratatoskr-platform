//! Sending a body to a service only after the service asks for it.
//!
//! A service can refuse a request by its headers. When it closes the connection while Edge still
//! sends, Edge loses the answer, and a final refusal looks like a service that is not available. So
//! Edge sends `Expect: 100-continue` and holds the body. The server of every service answers `100` by
//! itself when its handler starts to read.

use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll, ready};
use std::time::Duration;

use axum::body::{Body, Bytes, HttpBody};
use http::header::EXPECT;
use http::{HeaderValue, StatusCode};
use hyper::body::{Frame, SizeHint};
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use tokio::sync::oneshot;
use tokio::time::Sleep;

/// A body up to this size is sent at once: it fits into the buffers of the connection.
const SMALL_BYTES: u64 = 64 * 1024;

/// How long a body waits for a service that says nothing. It goes out then, because a server may
/// ignore `Expect`.
const MAX_WAIT: Duration = Duration::from_secs(10);

type Answer = Arc<Mutex<Option<oneshot::Sender<Turn>>>>;

/// What becomes of a held body.
#[derive(Debug, Clone, Copy)]
enum Turn {
    /// The service reads it.
    Send,
    /// The service has answered without it.
    Drop,
}

fn decide(answer: &Answer, turn: Turn) {
    let sender = answer.lock().unwrap_or_else(PoisonError::into_inner).take();
    if let Some(sender) = sender {
        // The body is gone when the connection failed.
        let _ = sender.send(turn);
    }
}

/// Send `request`, and its body only when the service wants it.
pub(super) async fn request(
    client: &Client<HttpConnector, Body>,
    request: hyper::Request<Body>,
) -> Result<hyper::Response<hyper::body::Incoming>, hyper_util::client::legacy::Error> {
    let small = |bytes| bytes <= SMALL_BYTES;
    if request.body().size_hint().upper().is_some_and(small) {
        return client.request(request).await;
    }
    let (sender, turn) = oneshot::channel();
    let answer: Answer = Arc::new(Mutex::new(Some(sender)));
    let mut request = request.map(|body| {
        Body::new(Held {
            body,
            state: State::Waiting(turn),
            wait: Box::pin(tokio::time::sleep(MAX_WAIT)),
        })
    });
    request
        .headers_mut()
        .insert(EXPECT, HeaderValue::from_static("100-continue"));
    let asked = Arc::clone(&answer);
    hyper::ext::on_informational(&mut request, move |response| {
        if response.status() == StatusCode::CONTINUE {
            decide(&asked, Turn::Send);
        }
    });
    let response = client.request(request).await;
    decide(&answer, Turn::Drop);
    response
}

/// A body that waits until the service asks for it.
struct Held {
    body: Body,
    state: State,
    wait: Pin<Box<Sleep>>,
}

enum State {
    Waiting(oneshot::Receiver<Turn>),
    Sending,
    /// The service has answered, and the body is gone.
    Dropped,
}

impl HttpBody for Held {
    type Data = Bytes;
    type Error = axum::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, axum::Error>>> {
        if let State::Waiting(turn) = &mut self.state {
            self.state = match Pin::new(turn).poll(context) {
                Poll::Ready(Ok(Turn::Send)) => State::Sending,
                Poll::Ready(Ok(Turn::Drop) | Err(_)) => State::Dropped,
                Poll::Pending => {
                    ready!(self.wait.as_mut().poll(context));
                    State::Sending
                }
            };
        }
        if matches!(self.state, State::Dropped) {
            // An error would end the connection before the answer is read. The service closes the
            // connection itself, because it did not get the whole request.
            self.body = Body::empty();
            return Poll::Pending;
        }
        Pin::new(&mut self.body).poll_frame(context)
    }

    fn is_end_stream(&self) -> bool {
        matches!(self.state, State::Sending) && self.body.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.body.size_hint()
    }
}
