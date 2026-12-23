//! Finishing a request body that nobody read.
//!
//! An upload is often refused before its body is read: no session, no access, over a limit.
//! Answering at once would close the connection under a client that is still sending, and a
//! browser then reports a network error instead of the refusal. So what is left of the body
//! is received and thrown away first. It is never held in memory.

use std::{
    future::poll_fn,
    pin::Pin,
    sync::{Arc, Mutex, PoisonError},
    task::{Context, Poll},
    time::Duration,
};

use axum::{
    body::{Body, Bytes, HttpBody},
    extract::Request,
    middleware::Next,
    response::Response,
};
use http_body::{Frame, SizeHint};

/// The most that is thrown away. Past it the connection closes, as it would have anyway.
const LIMIT: usize = crate::routes::LARGEST_BODY;
/// After this the answer is sent whether or not the client has finished.
const TIME_LIMIT: Duration = Duration::from_secs(60);

/// A body the middleware can still reach after giving it to the handler.
#[derive(Clone)]
struct Shared(Arc<Mutex<Body>>);

impl Shared {
    fn with<T>(&self, action: impl FnOnce(Pin<&mut Body>) -> T) -> T {
        action(Pin::new(&mut self.0.lock().unwrap_or_else(PoisonError::into_inner)))
    }
}

impl HttpBody for Shared {
    type Data = Bytes;
    type Error = axum::Error;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, axum::Error>>> {
        self.with(|body| body.poll_frame(cx))
    }

    fn is_end_stream(&self) -> bool {
        self.with(|body| body.is_end_stream())
    }

    fn size_hint(&self) -> SizeHint {
        self.with(|body| body.size_hint())
    }
}

pub async fn drain(request: Request, next: Next) -> Response {
    let (parts, body) = request.into_parts();
    if body.is_end_stream() {
        return next.run(Request::from_parts(parts, body)).await;
    }
    let shared = Shared(Arc::new(Mutex::new(body)));
    let response = next.run(Request::from_parts(parts, Body::new(shared.clone()))).await;

    let rest = async {
        let mut thrown_away = 0;
        while thrown_away < LIMIT && !shared.is_end_stream() {
            let frame = poll_fn(|cx| shared.with(|body| body.poll_frame(cx))).await;
            let Some(Ok(frame)) = frame else { break };
            thrown_away += frame.data_ref().map_or(0, Bytes::len);
        }
    };
    tokio::time::timeout(TIME_LIMIT, rest).await.ok();
    response
}
