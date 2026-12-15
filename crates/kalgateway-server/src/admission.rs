//! Reserve a slot before Axum buffers the request. Keep it through response
//! streaming and release on completion, cancellation or client disconnect.

use std::num::NonZeroU16;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use axum::body::{Body, Bytes};
use axum::extract::{Request, State};
use axum::http::{header, StatusCode};
use axum::middleware::{from_fn_with_state, Next};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router};
use http_body::{Body as HttpBody, Frame, SizeHint};
use kalgateway_obs::Metrics;
use serde_json::json;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

#[derive(Clone)]
pub(crate) struct Admission {
    slots: Arc<Semaphore>,
    capacity: usize,
    metrics: Arc<Metrics>,
}

impl Admission {
    pub fn new(limit: NonZeroU16, metrics: Arc<Metrics>) -> Self {
        let capacity = usize::from(limit.get());
        Self {
            slots: Arc::new(Semaphore::new(capacity)),
            capacity,
            metrics,
        }
    }

    pub fn active(&self) -> usize {
        self.capacity - self.slots.available_permits()
    }

    pub fn apply(&self, router: Router) -> Router {
        router.route_layer(from_fn_with_state(self.clone(), admit))
    }
}

async fn admit(State(state): State<Admission>, mut request: Request, next: Next) -> Response {
    let Ok(permit) = state.slots.try_acquire_owned() else {
        state.metrics.overloaded.inc();
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            [(header::RETRY_AFTER, "1")],
            Json(json!({"error": {
                "code": "gateway_busy", "type": "overloaded_error",
                "message": "All proxy slots are in use. Retry with backoff."
            }})),
        )
            .into_response();
    };
    // An HTTP upgrade outlives the handshake response body.
    if request.uri().path() == "/v1/realtime" {
        request.extensions_mut().insert(Arc::new(permit));
        return next.run(request).await;
    }
    next.run(request).await.map(|inner| {
        Body::new(AdmittedBody {
            inner,
            _permit: permit,
        })
    })
}

// Preserve size hints and trailers so enabling admission doesn't force
// chunked transfer encoding on buffered answers.
struct AdmittedBody {
    inner: Body,
    _permit: OwnedSemaphorePermit,
}

impl HttpBody for AdmittedBody {
    type Data = Bytes;
    type Error = axum::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Self::Error>>> {
        Pin::new(&mut self.inner).poll_frame(cx)
    }

    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.inner.size_hint()
    }
}
