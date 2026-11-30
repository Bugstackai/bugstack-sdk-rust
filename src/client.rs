// SPDX-License-Identifier: Apache-2.0
//! Builds payloads and sends them from one background thread. Never panics into
//! the application: every failure is dropped (and logged when `debug` is on).

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{sync_channel, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::json::Json;
use crate::{Event, Options, DEFAULT_ENDPOINT, VERSION};

pub(crate) const MAX_STACK: usize = 128_000;
pub(crate) const MAX_MESSAGE: usize = 16_000;
const MAX_ATTEMPTS: u32 = 3;

/// Sends one JSON payload and answers the HTTP status. The crate's own is
/// [`HttpTransport`]; a test can pass its own as [`Options::transport`].
pub trait Transport: Send + Sync {
    fn send(&self, json: &str) -> Result<u16, String>;
}

/// POSTs a payload to the ingest endpoint with the project's API key.
pub struct HttpTransport {
    agent: ureq::Agent,
    endpoint: String,
    api_key: String,
}

impl HttpTransport {
    pub fn new(endpoint: &str, api_key: &str, timeout: Duration) -> HttpTransport {
        HttpTransport {
            agent: ureq::AgentBuilder::new().timeout(timeout).build(),
            endpoint: endpoint.to_string(),
            api_key: api_key.to_string(),
        }
    }
}

impl Transport for HttpTransport {
    fn send(&self, json: &str) -> Result<u16, String> {
        let result = self
            .agent
            .post(&self.endpoint)
            .set("Content-Type", "application/json")
            .set("X-BugStack-API-Key", &self.api_key)
            .set("X-BugStack-SDK-Version", VERSION)
            .set("User-Agent", &format!("bugstack-rust/{VERSION}"))
            .send_string(json);
        match result {
            Ok(response) => Ok(response.status()),
            Err(ureq::Error::Status(code, _)) => Ok(code),
            Err(e) => Err(e.to_string()),
        }
    }
}

pub(crate) struct Client {
    api_key: Option<String>,
    environment: String,
    release: Option<String>,
    enabled: bool,
    debug: bool,
    dedup_window: Duration,
    max_queue: usize,
    framework: String,
    before_send: Option<Box<dyn Fn(Event) -> Option<Event> + Send + Sync>>,
    tx: Option<SyncSender<String>>,
    pending: Arc<AtomicUsize>,
    last_sent: Mutex<HashMap<String, Instant>>,
}

impl Client {
    pub(crate) fn new(options: Options, env: &dyn Fn(&str) -> Option<String>) -> Client {
        let non_empty = |v: Option<String>| v.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        let api_key = non_empty(options.api_key).or_else(|| non_empty(env("BUGSTACK_API_KEY")));
        let endpoint = non_empty(options.endpoint)
            .or_else(|| non_empty(env("BUGSTACK_ENDPOINT")))
            .unwrap_or_else(|| DEFAULT_ENDPOINT.to_string());
        let environment = non_empty(options.environment)
            .or_else(|| non_empty(env("BUGSTACK_ENVIRONMENT")))
            .unwrap_or_else(|| "production".to_string());
        let release = non_empty(options.release).or_else(|| non_empty(env("BUGSTACK_RELEASE")));
        let enabled = options.enabled && api_key.is_some();
        let debug = options.debug;
        let pending = Arc::new(AtomicUsize::new(0));

        let tx = if enabled {
            let transport: Box<dyn Transport> = options
                .transport
                .unwrap_or_else(|| Box::new(HttpTransport::new(&endpoint, api_key.as_deref().unwrap_or(""), options.timeout)));
            let (tx, rx) = sync_channel::<String>(options.max_queue.max(1));
            let pending = Arc::clone(&pending);
            let spawned = thread::Builder::new().name("bugstack-transport".into()).spawn(move || {
                for json in rx {
                    send(transport.as_ref(), &json, debug);
                    pending.fetch_sub(1, Ordering::SeqCst);
                }
            });
            spawned.ok().map(|_| tx)
        } else {
            None
        };

        Client {
            api_key,
            environment,
            release,
            enabled: enabled && tx.is_some(),
            debug,
            dedup_window: options.dedup_window,
            max_queue: options.max_queue.max(1),
            framework: options.framework,
            before_send: options.before_send,
            tx,
            pending,
            last_sent: Mutex::new(HashMap::new()),
        }
    }

    pub(crate) fn enabled(&self) -> bool {
        self.enabled
    }

    /// Queue one event. True when queued; false when disabled, dropped or deduplicated.
    pub(crate) fn capture(&self, mut event: Event) -> bool {
        let Some(tx) = &self.tx else { return false };
        let now = Instant::now();
        if let Ok(mut seen) = self.last_sent.lock() {
            if let Some(at) = seen.get(&event.dedup_key) {
                if now.duration_since(*at) < self.dedup_window {
                    self.log(&format!("dropped a repeat of {} inside the dedup window", event.exception_type));
                    return false;
                }
            }
            if seen.len() > 1000 {
                seen.clear();
            }
            seen.insert(event.dedup_key.clone(), now);
        }
        if let Some(release) = &self.release {
            event.metadata.push(("release".into(), release.clone()));
        }
        if let Some(hook) = &self.before_send {
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| hook(event))) {
                Ok(Some(e)) => event = e,
                Ok(None) => {
                    self.log("before_send dropped an event");
                    return false;
                }
                Err(_) => {
                    self.log("before_send panicked; the event was dropped");
                    return false;
                }
            }
        }
        let json = self.payload(&event).write();
        self.pending.fetch_add(1, Ordering::SeqCst);
        match tx.try_send(json) {
            Ok(()) => true,
            Err(TrySendError::Full(_)) | Err(TrySendError::Disconnected(_)) => {
                self.pending.fetch_sub(1, Ordering::SeqCst);
                self.log(&format!("queue full ({}); dropped {}", self.max_queue, event.exception_type));
                false
            }
        }
    }

    pub(crate) fn flush(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while self.pending.load(Ordering::SeqCst) > 0 {
            if Instant::now() >= deadline {
                return false;
            }
            thread::sleep(Duration::from_millis(10));
        }
        true
    }

    pub(crate) fn payload(&self, event: &Event) -> Json {
        let mut request = Vec::new();
        if let Some(r) = &event.request {
            if let Some(route) = &r.route {
                request.push(("route", Json::str(route.clone())));
            }
            if let Some(method) = &r.method {
                request.push(("method", Json::str(method.clone())));
            }
            if let Some(status) = r.status {
                request.push(("statusCode", Json::Int(i64::from(status))));
            }
        }
        let mut body = vec![
            ("apiKey", self.api_key.clone().map_or(Json::Null, Json::Str)),
            (
                "error",
                Json::obj(vec![
                    ("message", Json::str(cap(&event.message, MAX_MESSAGE))),
                    ("name", Json::str(event.exception_type.clone())),
                    ("errorType", Json::str(event.exception_type.clone())),
                    // No `file` / `function`: ingest turns them into one line-less frame
                    // that then stands in for the whole stack.
                    ("stackTrace", Json::str(cap(&event.stack_trace, MAX_STACK))),
                ]),
            ),
            (
                "environment",
                Json::obj(vec![
                    ("language", Json::str("rust")),
                    ("languageVersion", Json::str("")),
                    ("framework", Json::str(self.framework.clone())),
                    ("frameworkVersion", Json::str("")),
                    ("os", Json::str(std::env::consts::OS)),
                    ("sdkVersion", Json::str(VERSION)),
                    ("environment", Json::str(self.environment.clone())),
                ]),
            ),
            ("timestamp", Json::str(timestamp())),
        ];
        if !request.is_empty() {
            body.push(("request", Json::obj(request)));
        }
        if !event.metadata.is_empty() {
            body.push(("metadata", Json::Obj(event.metadata.iter().map(|(k, v)| (k.clone(), Json::str(v.clone()))).collect())));
        }
        Json::obj(body)
    }

    fn log(&self, message: &str) {
        if self.debug {
            eprintln!("[bugstack] {message}");
        }
    }
}

fn send(transport: &dyn Transport, json: &str, debug: bool) {
    let log = |m: String| {
        if debug {
            eprintln!("[bugstack] {m}");
        }
    };
    let mut backoff = Duration::from_millis(500);
    for attempt in 1..=MAX_ATTEMPTS {
        match transport.send(json) {
            Ok(status) if (200..300).contains(&status) => {
                log(format!("sent ({status})"));
                return;
            }
            Ok(status) if status != 429 && status < 500 => {
                // A 4xx is the server refusing this event (a bad key, a bad payload): retrying cannot help.
                log(format!("refused ({status}); not retried"));
                return;
            }
            Ok(status) => log(format!("attempt {attempt} answered {status}")),
            Err(e) => log(format!("attempt {attempt} failed: {e}")),
        }
        if attempt < MAX_ATTEMPTS {
            thread::sleep(backoff);
            backoff *= 2;
        }
    }
}

fn cap(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_string()
}

/// UTC now as `YYYY-MM-DDTHH:MM:SSZ`, without a date crate.
fn timestamp() -> String {
    let secs = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // Civil-from-days (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z", rem / 3600, (rem % 3600) / 60, rem % 60)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::RequestInfo;

    pub(crate) struct Recording {
        pub(crate) sent: Arc<Mutex<Vec<String>>>,
        statuses: Vec<u16>,
        calls: AtomicUsize,
    }

    impl Recording {
        pub(crate) fn new(statuses: Vec<u16>) -> (Recording, Arc<Mutex<Vec<String>>>) {
            let sent = Arc::new(Mutex::new(Vec::new()));
            (Recording { sent: Arc::clone(&sent), statuses, calls: AtomicUsize::new(0) }, sent)
        }
    }

    impl Transport for Recording {
        fn send(&self, json: &str) -> Result<u16, String> {
            let n = self.calls.fetch_add(1, Ordering::SeqCst);
            self.sent.lock().unwrap().push(json.to_string());
            Ok(self.statuses[n.min(self.statuses.len() - 1)])
        }
    }

    fn client(statuses: Vec<u16>, tweak: impl FnOnce(&mut Options)) -> (Client, Arc<Mutex<Vec<String>>>) {
        let (t, sent) = Recording::new(statuses);
        let mut o = Options { api_key: Some("bsk_test".into()), transport: Some(Box::new(t)), ..Options::default() };
        tweak(&mut o);
        (Client::new(o, &|_| None), sent)
    }

    #[test]
    fn sends_the_error_in_the_ingest_shape() {
        let (c, sent) = client(vec![202], |o| {
            o.environment = Some("staging".into());
            o.release = Some("abc123".into());
        });
        let err = "x".parse::<u32>().unwrap_err();
        let event = Event::from_error(&err).with_request(RequestInfo { route: Some("/api/orders/{id}".into()), method: Some("GET".into()), status: Some(500) });
        assert!(c.capture(event));
        assert!(c.flush(Duration::from_secs(2)));
        let json = sent.lock().unwrap()[0].clone();
        assert!(json.contains("\"name\":\"core::num::error::ParseIntError\""), "{json}");
        assert!(json.contains("\"stackTrace\":\"core::num::error::ParseIntError: invalid digit found in string\""), "{json}");
        assert!(json.contains("\"language\":\"rust\""), "{json}");
        assert!(json.contains("\"environment\":\"staging\""), "{json}");
        assert!(json.contains("\"request\":{\"route\":\"/api/orders/{id}\",\"method\":\"GET\",\"statusCode\":500}"), "{json}");
        assert!(json.contains("\"metadata\":{\"release\":\"abc123\"}"), "{json}");
        assert!(!json.contains("\"file\":") && !json.contains("\"function\":"), "{json}");
    }

    #[test]
    fn does_nothing_without_an_api_key() {
        let (t, sent) = Recording::new(vec![202]);
        let c = Client::new(Options { transport: Some(Box::new(t)), ..Options::default() }, &|_| None);
        assert!(!c.enabled());
        assert!(!c.capture(Event::new("E", "m")));
        assert!(sent.lock().unwrap().is_empty());
    }

    #[test]
    fn reads_the_key_and_settings_from_the_environment() {
        let env = |name: &str| match name {
            "BUGSTACK_API_KEY" => Some("bsk_env".to_string()),
            "BUGSTACK_ENVIRONMENT" => Some("dev".to_string()),
            "BUGSTACK_RELEASE" => Some("r1".to_string()),
            _ => None,
        };
        let c = Client::new(Options::default(), &env);
        assert!(c.enabled());
        assert_eq!(c.api_key.as_deref(), Some("bsk_env"));
        assert_eq!(c.environment, "dev");
        assert_eq!(c.release.as_deref(), Some("r1"));
    }

    #[test]
    fn sends_a_repeat_once_inside_the_dedup_window() {
        let (c, sent) = client(vec![202], |_| {});
        assert!(c.capture(Event::new("E", "same")));
        assert!(!c.capture(Event::new("E", "same")));
        c.flush(Duration::from_secs(2));
        assert_eq!(sent.lock().unwrap().len(), 1);
    }

    #[test]
    fn before_send_can_edit_or_drop() {
        let (c, sent) = client(vec![202], |o| {
            o.before_send = Some(Box::new(|mut e: Event| {
                if e.message.contains("drop") {
                    return None;
                }
                e.message = "scrubbed".into();
                e.metadata.push(("tenant".into(), "t-1".into()));
                Some(e)
            }));
        });
        assert!(!c.capture(Event::new("E", "please drop me")));
        assert!(c.capture(Event::new("E", "card 4111")));
        c.flush(Duration::from_secs(2));
        let json = sent.lock().unwrap()[0].clone();
        assert!(json.contains("\"message\":\"scrubbed\"") && json.contains("\"tenant\":\"t-1\""), "{json}");
    }

    #[test]
    fn retries_a_server_error_and_gives_up_on_a_refusal() {
        let (c, sent) = client(vec![503, 202], |_| {});
        c.capture(Event::new("E", "m"));
        assert!(c.flush(Duration::from_secs(5)));
        assert_eq!(sent.lock().unwrap().len(), 2);
        let (r, refused) = client(vec![401], |_| {});
        r.capture(Event::new("E", "m"));
        assert!(r.flush(Duration::from_secs(5)));
        assert_eq!(refused.lock().unwrap().len(), 1);
    }

    #[test]
    fn a_source_chain_and_a_missing_message_are_kept_readable() {
        #[derive(Debug)]
        struct Outer(std::num::ParseIntError);
        impl std::fmt::Display for Outer {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                write!(f, "could not read the import")
            }
        }
        impl std::error::Error for Outer {
            fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
                Some(&self.0)
            }
        }
        let e = Outer("x".parse::<u32>().unwrap_err());
        let event = Event::from_error(&e);
        assert!(event.stack_trace.ends_with("could not read the import\n\nCaused by:\n    0: invalid digit found in string"), "{}", event.stack_trace);
        assert_eq!(Event::new("Timeout", "").message, "Timeout");
    }

    #[test]
    fn caps_on_a_char_boundary_and_stamps_utc() {
        assert_eq!(cap("ééé", 3), "é");
        let ts = timestamp();
        assert_eq!(ts.len(), 20, "{ts}");
        assert!(ts.ends_with('Z') && ts.as_bytes()[10] == b'T', "{ts}");
    }
}
