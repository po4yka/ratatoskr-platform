//! An answer that is ready before the request has arrived.
//!
//! A handler can refuse a request without its body. When the connection then closes with bytes that
//! nobody read, the kernel resets it, and a client or a proxy that still sends loses the answer. A
//! client whose session has ended would see a broken connection in place of the `401` that makes it
//! renew the session. So the rest of the body is read and thrown away before the answer goes out.

use std::pin::Pin;
use std::task::{Context, Poll, ready};
use std::time::Duration;

use axum::body::{Body, Bytes, HttpBody};
use axum::extract::Request;
use axum::middleware::Next;
use axum::response::Response;
use hyper::body::{Frame, SizeHint};
use tokio::sync::oneshot;

/// The most that is thrown away. It is above the largest chunk of an upload (16 MiB) and the largest
/// file (50 MiB). Nobody holds these bytes, so the limit is for the time and the network.
const MAX_BYTES: u64 = 64 * 1024 * 1024;

/// The longest that an answer waits for the rest of its request.
const MAX_TIME: Duration = Duration::from_secs(60);

/// The longest wait for the next bytes, so that a client that stopped does not hold its answer.
const MAX_SILENCE: Duration = Duration::from_secs(10);

/// Run the request, and read what is left of its body before the answer goes out.
pub(crate) async fn read_the_rest(request: Request, next: Next) -> Response {
    let (parts, body) = request.into_parts();
    if body.is_end_stream() {
        return next.run(Request::from_parts(parts, body)).await;
    }
    let (back, rest) = oneshot::channel();
    let lent = Lent {
        body,
        back: Some(back),
    };
    let response = next.run(Request::from_parts(parts, Body::new(lent))).await;
    if tokio::time::timeout(MAX_TIME, discard(rest)).await.is_err() {
        tracing::debug!("an answer did not wait longer for the rest of its request");
    }
    response
}

/// Throw away what is left of a body, as far as the limits allow.
async fn discard(rest: oneshot::Receiver<Body>) {
    // No body comes back when it was read to its end.
    let Ok(mut body) = rest.await else {
        return;
    };
    // The answer to a body that cannot be read to its end is lost in any case.
    if body.size_hint().lower() > MAX_BYTES {
        return;
    }
    let mut read = 0;
    while read <= MAX_BYTES {
        let frame = std::future::poll_fn(|context| Pin::new(&mut body).poll_frame(context));
        let Ok(Some(Ok(frame))) = tokio::time::timeout(MAX_SILENCE, frame).await else {
            return;
        };
        let bytes = frame.data_ref().map_or(0, Bytes::len);
        read = read.saturating_add(u64::try_from(bytes).unwrap_or(u64::MAX));
    }
}

/// The body of a request, which goes back to [`read_the_rest`] when it is dropped before its end.
struct Lent {
    body: Body,
    /// `None` after the end of the body.
    back: Option<oneshot::Sender<Body>>,
}

impl HttpBody for Lent {
    type Data = Bytes;
    type Error = axum::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, axum::Error>>> {
        let frame = ready!(Pin::new(&mut self.body).poll_frame(context));
        // A reader that knows the length does not ask for the end, and may keep the body for longer.
        if !matches!(frame, Some(Ok(_))) || self.body.is_end_stream() {
            self.back = None;
        }
        Poll::Ready(frame)
    }

    fn is_end_stream(&self) -> bool {
        self.body.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.body.size_hint()
    }
}

impl Drop for Lent {
    fn drop(&mut self) {
        if let Some(back) = self.back.take() {
            // The receiver is gone when the answer did not wait any longer.
            let _ = back.send(std::mem::take(&mut self.body));
        }
    }
}
