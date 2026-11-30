#![cfg(feature = "axum")]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use bugstack::axum::BugstackLayer;
use bugstack::{Event, Options, Transport};
use tower::ServiceExt;
use tower_http::catch_panic::CatchPanicLayer;

struct Recording(Arc<Mutex<Vec<String>>>);

impl Transport for Recording {
    fn send(&self, json: &str) -> Result<u16, String> {
        self.0.lock().unwrap().push(json.to_string());
        Ok(202)
    }
}

/// The app's own error type, as most axum apps have one.
struct AppError {
    kind: &'static str,
    message: String,
    status: StatusCode,
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        bugstack::capture_event(Event::new(self.kind, self.message.clone()));
        (self.status, self.message).into_response()
    }
}

async fn import() -> Result<String, AppError> {
    let quantity: Result<u32, _> = " 3".parse();
    quantity.map(|q| q.to_string()).map_err(|e| AppError { kind: "ParseIntError", message: e.to_string(), status: StatusCode::INTERNAL_SERVER_ERROR })
}

async fn missing() -> Result<String, AppError> {
    Err(AppError { kind: "NotFound", message: "no order A-17".into(), status: StatusCode::NOT_FOUND })
}

async fn boom() -> String {
    let orders: Vec<u32> = Vec::new();
    orders[3].to_string()
}

fn app() -> Router {
    Router::new()
        .route("/api/v1/imports/{id}", get(import))
        .route("/api/v1/orders/{id}", get(missing))
        .route("/api/v1/totals/{id}", get(boom))
        .layer(CatchPanicLayer::new())
        .layer(BugstackLayer::new())
}

async fn call(path: &str) -> StatusCode {
    app().oneshot(Request::get(path).body(Body::empty()).unwrap()).await.unwrap().status()
}

#[tokio::test(flavor = "multi_thread")]
async fn the_layer_reports_failed_requests_with_their_route_and_nothing_else() {
    let sent = Arc::new(Mutex::new(Vec::new()));
    let _guard = bugstack::init(Options {
        api_key: Some("bsk_test".into()),
        transport: Some(Box::new(Recording(Arc::clone(&sent)))),
        framework: "axum".into(),
        ..Options::default()
    });
    let take = || {
        assert!(bugstack::flush(Duration::from_secs(5)));
        std::mem::take(&mut *sent.lock().unwrap())
    };

    // A returned error answered with a 500: sent with the route template, never the URL.
    assert_eq!(call("/api/v1/imports/A-17").await, StatusCode::INTERNAL_SERVER_ERROR);
    let got = take();
    assert_eq!(got.len(), 1, "{got:?}");
    assert!(got[0].contains("\"name\":\"ParseIntError\""), "{}", got[0]);
    assert!(got[0].contains("\"request\":{\"route\":\"/api/v1/imports/{id}\",\"method\":\"GET\",\"statusCode\":500}"), "{}", got[0]);
    assert!(got[0].contains("\"framework\":\"axum\""), "{}", got[0]);
    assert!(!got[0].contains("A-17"), "{}", got[0]);

    // An error the app answers with a 404 is not a bug report.
    assert_eq!(call("/api/v1/orders/A-17").await, StatusCode::NOT_FOUND);
    assert!(take().is_empty());

    // A panic: sent, with its route, and the backtrace Rust prints.
    assert_eq!(call("/api/v1/totals/7").await, StatusCode::INTERNAL_SERVER_ERROR);
    let got = take();
    assert_eq!(got.len(), 1, "{got:?}");
    assert!(got[0].contains("\"name\":\"panic\""), "{}", got[0]);
    assert!(got[0].contains("panicked at tests/axum_layer.rs:"), "{}", got[0]);
    assert!(got[0].contains("stack backtrace:"), "{}", got[0]);
    assert!(got[0].contains("\"route\":\"/api/v1/totals/{id}\""), "{}", got[0]);

    // Outside any request, an error is sent at once.
    assert!(bugstack::capture_error(&"x".parse::<u32>().unwrap_err()));
    assert_eq!(take().len(), 1);
}
