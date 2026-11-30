// SPDX-License-Identifier: Apache-2.0
//! axum (feature `axum`): a tower layer that gives every request its route template
//! and method.
//!
//! ```ignore
//! let app = Router::new()
//!     .route("/api/orders/{id}", get(order))
//!     .layer(tower_http::catch_panic::CatchPanicLayer::new())
//!     .layer(bugstack::axum::BugstackLayer::new());
//! ```
//!
//! Errors reported while the request is handled ([`crate::capture_error`],
//! [`crate::capture_event`], for instance from your error type's `IntoResponse`)
//! carry the route and method, and are sent only if the response is a 5xx: an error
//! you answer with a 4xx is not a bug report. A panic is always sent, with the route.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use axum::extract::MatchedPath;
use axum::http::{Request, Response};
use tower_layer::Layer;
use tower_service::Service;

use crate::scope::{RequestScope, SCOPE};

/// See the module documentation. Add it with `Router::layer`, so the route is matched first.
#[derive(Clone, Copy, Debug, Default)]
pub struct BugstackLayer;

impl BugstackLayer {
    pub fn new() -> BugstackLayer {
        BugstackLayer
    }
}

impl<S> Layer<S> for BugstackLayer {
    type Service = BugstackService<S>;

    fn layer(&self, inner: S) -> Self::Service {
        BugstackService { inner }
    }
}

#[derive(Clone, Debug)]
pub struct BugstackService<S> {
    inner: S,
}

impl<S, B, ResBody> Service<Request<B>> for BugstackService<S>
where
    S: Service<Request<B>, Response = Response<ResBody>> + Clone + Send + 'static,
    S::Future: Send + 'static,
    B: Send + 'static,
{
    type Response = S::Response;
    type Error = S::Error;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, request: Request<B>) -> Self::Future {
        let route = request.extensions().get::<MatchedPath>().map(|m| m.as_str().to_string());
        let scope = RequestScope::new(route, request.method().as_str().to_string());
        // The clone that was polled ready is the one that takes the call.
        let clone = self.inner.clone();
        let mut inner = std::mem::replace(&mut self.inner, clone);
        Box::pin(async move {
            let result = SCOPE.scope(Arc::clone(&scope), inner.call(request)).await;
            match &result {
                Ok(response) => scope.finish(response.status().as_u16()),
                Err(_) => scope.finish(500),
            }
            result
        })
    }
}
