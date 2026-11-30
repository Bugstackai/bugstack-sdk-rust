// SPDX-License-Identifier: Apache-2.0
//! A request's scope: its route template and method, and the errors reported while
//! handling it, held until the response's status is known.

use std::sync::{Arc, Mutex};

use crate::{Event, RequestInfo};

pub(crate) struct RequestScope {
    pub(crate) route: Option<String>,
    pub(crate) method: String,
    held: Mutex<Vec<Event>>,
}

impl RequestScope {
    #[allow(dead_code)] // built by the axum layer
    pub(crate) fn new(route: Option<String>, method: String) -> Arc<RequestScope> {
        Arc::new(RequestScope { route, method, held: Mutex::new(Vec::new()) })
    }

    pub(crate) fn request(&self, status: Option<u16>) -> RequestInfo {
        RequestInfo { route: self.route.clone(), method: Some(self.method.clone()), status }
    }

    /// Hold an error until the response is known. True when held.
    pub(crate) fn hold(&self, event: Event) -> bool {
        match self.held.lock() {
            Ok(mut held) if held.len() < 20 => {
                held.push(event);
                true
            }
            _ => false,
        }
    }

    /// The response is known: send what was held if it is a 5xx, else drop it.
    #[allow(dead_code)] // called by the axum layer
    pub(crate) fn finish(&self, status: u16) {
        let held = self.held.lock().map(|mut h| std::mem::take(&mut *h)).unwrap_or_default();
        if status < 500 {
            return;
        }
        if let Some(client) = crate::client() {
            for event in held {
                client.capture(event.with_request(self.request(Some(status))));
            }
        }
    }
}

#[cfg(feature = "axum")]
tokio::task_local! {
    pub(crate) static SCOPE: Arc<RequestScope>;
}

/// The scope of the request being handled on this task, if any.
pub(crate) fn current() -> Option<Arc<RequestScope>> {
    #[cfg(feature = "axum")]
    {
        SCOPE.try_with(Arc::clone).ok()
    }
    #[cfg(not(feature = "axum"))]
    {
        None
    }
}
