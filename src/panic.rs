// SPDX-License-Identifier: Apache-2.0
//! Panics: reported from a panic hook that runs before the one you had.

use std::sync::Once;
use std::time::Duration;

use crate::{scope, Event};

static INSTALL: Once = Once::new();

pub(crate) fn install() {
    INSTALL.call_once(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            report(info);
            previous(info);
        }));
    });
}

fn report(info: &std::panic::PanicHookInfo<'_>) {
    let Some(client) = crate::client() else { return };
    if !client.enabled() {
        return;
    }
    let message = info
        .payload()
        .downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| info.payload().downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "Box<dyn Any>".to_string());
    let location = info.location().map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column())).unwrap_or_else(|| "<unknown>".into());
    let thread = std::thread::current().name().unwrap_or("<unnamed>").to_string();
    let backtrace = std::backtrace::Backtrace::force_capture();

    let mut event = Event::new("panic", message.clone());
    // The layout Rust itself prints, which Bugstack reads for the file and line.
    event.stack_trace = format!("thread '{thread}' panicked at {location}:\n{message}\nstack backtrace:\n{backtrace}");
    event.dedup_key = format!("panic|{location}");

    // A panic is always a bug: sent at once, with its request when there is one. A
    // panic outside a request may end the process, so it waits for the send.
    match scope::current() {
        Some(s) => {
            client.capture(event.with_request(s.request(Some(500))));
        }
        None => {
            if client.capture(event) {
                client.flush(Duration::from_secs(2));
            }
        }
    }
}
