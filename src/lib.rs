// SPDX-License-Identifier: Apache-2.0
//! Reports your Rust application's errors and panics to [Bugstack](https://bugstack.ai),
//! which finds the cause in your repository and opens a pull request with the fix.
//!
//! ```no_run
//! let _guard = bugstack::init(bugstack::Options::default()); // key from BUGSTACK_API_KEY
//!
//! if let Err(e) = "x".parse::<u32>() {
//!     bugstack::capture_error(&e);
//! }
//! ```
//!
//! Panics are reported on their own once initialized. With the `axum` feature,
//! [`axum::BugstackLayer`] gives every request its route template and method, and an
//! error reported while handling a request is sent only if the response is a 5xx.
//!
//! Every function is safe to call before [`init`] or without an API key: it does nothing.

use std::any::type_name;
use std::error::Error;
use std::sync::{Arc, OnceLock, RwLock};
use std::time::Duration;

mod client;
mod json;
mod panic;
mod scope;

#[cfg(feature = "axum")]
pub mod axum;

pub use client::{HttpTransport, Transport};

use client::Client;

/// The crate's own version, sent with every event.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// Where events go when neither [`Options::endpoint`] nor `BUGSTACK_ENDPOINT` says otherwise.
pub const DEFAULT_ENDPOINT: &str = "https://dashboard.bugstack.ai/api/ingest/sdk";

/// How the SDK reports. Every field has a default, and the key, endpoint,
/// environment and release are read from `BUGSTACK_API_KEY`, `BUGSTACK_ENDPOINT`,
/// `BUGSTACK_ENVIRONMENT` and `BUGSTACK_RELEASE` when left `None`.
pub struct Options {
    /// The project's API key from the Bugstack dashboard. Without one nothing is sent.
    pub api_key: Option<String>,
    pub endpoint: Option<String>,
    pub environment: Option<String>,
    /// The deployed version, e.g. a git SHA.
    pub release: Option<String>,
    pub enabled: bool,
    /// Log what is sent, and why anything is dropped, to stderr.
    pub debug: bool,
    /// Report panics (on by default). The panic hook you had before keeps running.
    pub capture_panics: bool,
    pub timeout: Duration,
    /// Events waiting to send; past this, new events are dropped rather than held.
    pub max_queue: usize,
    /// The same error (type and where) is sent once per window.
    pub dedup_window: Duration,
    /// Change an event before it is sent, or return `None` to drop it.
    pub before_send: Option<Box<dyn Fn(Event) -> Option<Event> + Send + Sync>>,
    /// Replace the HTTP transport, for tests.
    pub transport: Option<Box<dyn Transport>>,
    /// Set by an integration; applications rarely need it.
    pub framework: String,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            api_key: None,
            endpoint: None,
            environment: None,
            release: None,
            enabled: true,
            debug: false,
            capture_panics: true,
            timeout: Duration::from_secs(5),
            max_queue: 100,
            dedup_window: Duration::from_secs(60),
            before_send: None,
            transport: None,
            framework: String::new(),
        }
    }
}

/// The request an error happened in. `route` is the route TEMPLATE the framework
/// matched (`/api/orders/{id}`), never the URL: Bugstack uses it to find the code that
/// handled the request, and a URL with ids in it would split one bug into many.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestInfo {
    pub route: Option<String>,
    pub method: Option<String>,
    pub status: Option<u16>,
}

/// One error as it will be sent. A `before_send` hook receives it and may change
/// the message or metadata, or return `None` to drop it.
#[derive(Debug, Clone)]
pub struct Event {
    /// The error's type, e.g. `core::num::error::ParseIntError`, or `panic`.
    pub exception_type: String,
    pub message: String,
    /// What Bugstack reads to find the code: a panic's message and backtrace, or an
    /// error's message and `source()` chain.
    pub stack_trace: String,
    pub request: Option<RequestInfo>,
    /// Extra key/value pairs sent with the event.
    pub metadata: Vec<(String, String)>,
    pub(crate) dedup_key: String,
}

impl Event {
    /// An error you describe yourself: its kind (a type name, or your own label) and message.
    pub fn new(exception_type: impl Into<String>, message: impl Into<String>) -> Event {
        let exception_type = exception_type.into();
        let message = message.into();
        let message = if message.is_empty() { exception_type.clone() } else { message };
        Event {
            stack_trace: format!("{exception_type}: {message}"),
            dedup_key: format!("{exception_type}|{message}"),
            exception_type,
            message,
            request: None,
            metadata: Vec::new(),
        }
    }

    /// An error value: its type name, its message and its `source()` chain.
    pub fn from_error<E: Error + 'static>(error: &E) -> Event {
        Event::from_dyn_error(type_name::<E>(), error)
    }

    /// An error behind a trait object (`Box<dyn Error>`, `anyhow::Error`'s `as_ref()`),
    /// whose type name you give: its message and its `source()` chain.
    pub fn from_dyn_error(name: &str, error: &(dyn Error + 'static)) -> Event {
        let mut event = Event::new(name, error.to_string());
        let mut causes = Vec::new();
        let mut source = error.source();
        while let Some(s) = source {
            causes.push(s.to_string());
            source = s.source();
            if causes.len() >= 16 {
                break;
            }
        }
        if !causes.is_empty() {
            event.stack_trace.push_str("\n\nCaused by:");
            for (i, c) in causes.iter().enumerate() {
                event.stack_trace.push_str(&format!("\n    {i}: {c}"));
            }
        }
        event
    }

    /// The request it happened in.
    pub fn with_request(mut self, request: RequestInfo) -> Event {
        self.request = Some(request);
        self
    }
}

static CLIENT: OnceLock<RwLock<Option<Arc<Client>>>> = OnceLock::new();

fn slot() -> &'static RwLock<Option<Arc<Client>>> {
    CLIENT.get_or_init(|| RwLock::new(None))
}

pub(crate) fn client() -> Option<Arc<Client>> {
    slot().read().ok().and_then(|c| c.clone())
}

/// Start reporting. Keep the guard alive for the life of the program: dropping it
/// sends what is queued (up to two seconds). Calling it again replaces the settings.
pub fn init(options: Options) -> Guard {
    init_with_env(options, &|name| std::env::var(name).ok())
}

pub(crate) fn init_with_env(options: Options, env: &dyn Fn(&str) -> Option<String>) -> Guard {
    let capture_panics = options.capture_panics;
    let client = Arc::new(Client::new(options, env));
    let enabled = client.enabled();
    let previous = slot().write().ok().and_then(|mut s| s.replace(client));
    if let Some(p) = previous {
        p.flush(Duration::from_secs(1));
    }
    if enabled && capture_panics {
        panic::install();
    }
    Guard { _private: () }
}

/// Sends what is queued when dropped. Returned by [`init`].
#[must_use = "dropping the guard right away stops reporting"]
pub struct Guard {
    _private: (),
}

impl Drop for Guard {
    fn drop(&mut self) {
        flush(Duration::from_secs(2));
    }
}

/// Report an error value. True when it was queued (or held for its request).
pub fn capture_error<E: Error + 'static>(error: &E) -> bool {
    capture_event(Event::from_error(error))
}

/// Report an event you built (see [`Event::new`]). Inside a request handled through
/// the axum layer it carries the request's route and method, and is sent only if the
/// response is a 5xx.
pub fn capture_event(event: Event) -> bool {
    let Some(client) = client() else { return false };
    if !client.enabled() {
        return false;
    }
    if event.request.is_none() {
        if let Some(scope) = scope::current() {
            return scope.hold(event);
        }
    }
    client.capture(event)
}

/// Wait up to `timeout` for queued events to send. True when nothing is left.
pub fn flush(timeout: Duration) -> bool {
    client().is_none_or(|c| c.flush(timeout))
}

/// True once [`init`] ran with an API key and reporting enabled.
pub fn is_enabled() -> bool {
    client().is_some_and(|c| c.enabled())
}
