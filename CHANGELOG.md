# Changelog

## 1.0.0

First release.

- `init` (returns a guard that sends what is queued when dropped),
  `capture_error`, `capture_event`, `flush`; `Event::new`, `Event::from_error`,
  `Event::from_dyn_error`; panics through a panic hook that keeps yours;
  `before_send`; dedup of the same error for a minute; a bounded queue; retries
  on 5xx, 429 and network errors. Sends with `ureq` (rustls) from one
  background thread. Rust 1.88 or later (what the newest `ureq` dependency tree requires).
- `axum` feature: `axum::BugstackLayer` gives each request its route template
  and method; errors reported inside a request are sent only if the response
  is a 5xx; panics are always sent, with the route.

Replaces the unreleased 0.1.0 work, which is kept in this repository's history.
