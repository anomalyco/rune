//! The process-wide click handler and the delivery of clicks to it.

use std::sync::{Arc, Mutex, OnceLock};

use crate::Click;
#[cfg(any(target_os = "ios", test))]
use crate::ios_format;

/// Shared rather than owned, so a click takes its handler out from under the lock instead of
/// running it there: the handler is free to call `on_click` itself.
pub(super) type Handler = Arc<dyn Fn(Click) + Send + Sync>;

pub(super) fn handler() -> &'static Mutex<Option<Handler>> {
    static HANDLER: OnceLock<Mutex<Option<Handler>>> = OnceLock::new();
    HANDLER.get_or_init(|| Mutex::new(None))
}

#[cfg(any(target_os = "ios", test))]
pub(super) fn pending() -> &'static Mutex<ios_format::ClickInbox> {
    static PENDING: OnceLock<Mutex<ios_format::ClickInbox>> = OnceLock::new();
    PENDING.get_or_init(|| Mutex::new(ios_format::ClickInbox::default()))
}

/// Runs `f`, which a platform callback calls, catching a panic so it never unwinds through the
/// foreign frame that delivered the click; `on_panic` stands in for its answer. `what` names the
/// callback in the one line written to stderr.
#[cfg_attr(not(any(target_os = "android", target_os = "ios", target_os = "linux", target_os = "macos", target_os = "windows")), allow(dead_code))]
pub(super) fn caught<T>(what: &str, on_panic: T, f: impl FnOnce() -> T) -> T {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
        Ok(value) => value,
        Err(_) => {
            eprintln!("rune-notify: {what} panicked");
            on_panic
        }
    }
}

#[cfg_attr(not(any(target_os = "android", target_os = "ios", target_os = "linux", target_os = "macos", target_os = "windows")), allow(dead_code))]
pub(super) fn deliver(click: Click) {
    // Cloned out and the guard dropped before the handler runs: a handler that calls `on_click`
    // (or anything else that takes this lock) would otherwise wait on the lock this thread holds.
    let handler = handler().lock().unwrap_or_else(|e| e.into_inner()).clone();
    let Some(f) = handler else { return };
    // A click arrives inside a platform callback (`extern "C"` on Apple platforms,
    // `extern "system"` on Windows): a panic must not unwind across it, so it is logged and the
    // click is dropped.
    caught("a click handler", (), || f(click));
}

/// Delivers `click` immediately when a handler is registered, or buffers it in FIFO order until
/// `on_click` runs. Always acquires `handler()` before `pending()` (matching `on_click`) so a
/// tap racing with `on_click` is never lost and never deadlocks.
#[cfg(any(target_os = "ios", test))]
pub(super) fn deliver_or_buffer(click: Click, dedup_key: Option<String>) {
    let target = {
        let h = handler().lock().unwrap_or_else(|e| e.into_inner());
        let mut q = pending().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(key) = dedup_key
            && !q.record_seen(key)
        {
            return;
        }
        match h.as_ref() {
            Some(f) => Some((Arc::clone(f), click)),
            None => {
                q.push_unchecked(click);
                None
            }
        }
    };
    if let Some((f, click)) = target {
        caught("a click handler", (), || f(click));
    }
}
