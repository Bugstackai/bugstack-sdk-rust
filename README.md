# bugstack

Reports your Rust application's errors and panics to
[Bugstack](https://bugstack.ai), which finds the cause in your repository and
opens a pull request with the fix.

```toml
[dependencies]
bugstack = { version = "1", features = ["axum"] }
```

Set `BUGSTACK_API_KEY` in the environment.

## axum

```rust
let _bugstack = bugstack::init(bugstack::Options::default());

let app = Router::new()
    .route("/api/orders/{id}", get(order))
    .layer(tower_http::catch_panic::CatchPanicLayer::new())
    .layer(bugstack::axum::BugstackLayer::new());
```

Report the errors your handlers return where you turn them into responses:

```rust
impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        bugstack::capture_error(&self.source);          // an error value
        // or: bugstack::capture_event(bugstack::Event::new(self.kind, self.message.clone()));
        (StatusCode::INTERNAL_SERVER_ERROR, self.message).into_response()
    }
}
```

Inside a request, an error carries the route template that matched
(`/api/orders/{id}`), which Bugstack uses to find the code that handled it, and
is sent only if the response is a 5xx: an error you answer with a 4xx is not a
bug report. A panic is always reported, with its route; keep
`CatchPanicLayer` inside the Bugstack layer so the request still gets a 500.

## Any Rust program

```rust
fn main() {
    let _bugstack = bugstack::init(bugstack::Options {
        release: std::env::var("GIT_SHA").ok(),
        ..Default::default()
    });

    if let Err(e) = run() {
        bugstack::capture_error(&e);
    }
}
```

Keep the guard alive for the life of the program: dropping it sends what is
queued (up to two seconds). Panics are reported once initialized, and the panic
hook you had before keeps running.

| `Options` field | Default | |
|---|---|---|
| `api_key` | `BUGSTACK_API_KEY` | Without a key nothing is sent and the program runs as before. |
| `environment` | `BUGSTACK_ENVIRONMENT`, else `production` | |
| `release` | `BUGSTACK_RELEASE` | The deployed version, e.g. a git SHA. |
| `endpoint` | `BUGSTACK_ENDPOINT`, else Bugstack's | |
| `capture_panics` | `true` | |
| `before_send` | none | Change an event, or return `None` to drop it. |
| `debug` | `false` | Log what is sent, and why anything is dropped, to stderr. |

## What it sends

For a panic: its message and the backtrace in the layout Rust prints (`thread
'…' panicked at src/x.rs:42:9`). For an error: its type name, message and
`source()` chain. Rust errors carry no stack, so a returned error is found by
its route. With the route, method and status, POSTed from one background thread
with your key in the `X-BugStack-API-Key` header. A 5xx, a 429 or a network
error is retried twice; a 4xx is not. The same error is sent once a minute.
Nothing it does panics into your program.

Dependencies: `ureq` (rustls); the `axum` feature adds axum, tokio and tower's
layer traits. Rust 1.88 or later.

## License

Apache-2.0. See [LICENSE](LICENSE) and [NOTICE](NOTICE).
