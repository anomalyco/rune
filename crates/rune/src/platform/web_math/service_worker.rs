//! Cross-target facade for `rune::web::service_worker`.
//!
//! On `wasm32`, forwards to `service_worker.js` to post `{ type: "SKIP_WAITING" }` (or a custom
//! message) to the waiting Service Worker and reload once on `controllerchange` (with a
//! re-entrancy guard). On non-web targets, returns `false` unless the opt-in thread-local headless
//! capture is enabled via [`enable_memory_apply`].

/// Default JSON message posted to a waiting Service Worker by [`apply_update`].
pub const DEFAULT_SKIP_WAITING_MESSAGE: &str = r#"{"type":"SKIP_WAITING"}"#;

#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
struct MemoryApply {
    enabled: bool,
    messages: Vec<String>,
}

#[cfg(not(target_arch = "wasm32"))]
thread_local! {
    static MEMORY_APPLY: std::cell::RefCell<MemoryApply> = std::cell::RefCell::new(MemoryApply::default());
}

/// Asks the page's currently waiting Service Worker to activate by posting
/// `{ type: "SKIP_WAITING" }` and reloads the page once when `controllerchange` fires.
///
/// Returns `true` when the request was initiated (or captured by the opt-in native test hook), and
/// `false` when Service Workers are unavailable or an update is already being applied.
pub fn apply_update() -> bool {
    #[cfg(target_arch = "wasm32")]
    {
        crate::platform::web::service_worker::apply_update()
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        record_memory(DEFAULT_SKIP_WAITING_MESSAGE)
    }
}

/// Like [`apply_update`], posting a custom `message` to the waiting Service Worker.
///
/// On `wasm32`, valid JSON strings (such as `r#"{"action":"skipWaiting"}"#`) are parsed with
/// `JSON.parse` before calling `postMessage`, while non-JSON strings are posted verbatim.
/// Passing an empty string posts the default `{ type: "SKIP_WAITING" }`.
pub fn apply_update_with_message(message: &str) -> bool {
    let payload = if message.is_empty() {
        DEFAULT_SKIP_WAITING_MESSAGE
    } else {
        message
    };
    #[cfg(target_arch = "wasm32")]
    {
        crate::platform::web::service_worker::apply_update_with_message(payload)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        record_memory(payload)
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn record_memory(payload: &str) -> bool {
    MEMORY_APPLY.with(|cell| {
        let mut state = cell.borrow_mut();
        if !state.enabled {
            return false;
        }
        state.messages.push(payload.to_owned());
        true
    })
}

/// Enables or disables thread-local capture for [`apply_update`] and [`apply_update_with_message`]
/// in native headless tests. Defaults to disabled (`false`).
#[cfg(not(target_arch = "wasm32"))]
pub fn enable_memory_apply(enabled: bool) {
    MEMORY_APPLY.with(|cell| {
        let mut state = cell.borrow_mut();
        state.enabled = enabled;
        if !enabled {
            state.messages.clear();
        }
    });
}

/// Drains and returns all messages recorded while [`enable_memory_apply`] is active.
#[cfg(not(target_arch = "wasm32"))]
pub fn take_applied_updates() -> Vec<String> {
    MEMORY_APPLY.with(|cell| std::mem::take(&mut cell.borrow_mut().messages))
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::{App, AppSpec, Env, Runtime, el};

    #[test]
    fn native_apply_defaults_false_and_captures_when_enabled() {
        enable_memory_apply(false);
        assert!(!apply_update());
        assert!(!apply_update_with_message("ACTIVATE"));
        assert!(take_applied_updates().is_empty());

        enable_memory_apply(true);
        assert!(apply_update());
        assert!(apply_update_with_message(r#"{"action":"skip"}"#));
        assert!(apply_update_with_message(""));
        assert_eq!(
            take_applied_updates(),
            vec![
                DEFAULT_SKIP_WAITING_MESSAGE.to_owned(),
                r#"{"action":"skip"}"#.to_owned(),
                DEFAULT_SKIP_WAITING_MESSAGE.to_owned(),
            ]
        );
        assert!(take_applied_updates().is_empty());
        enable_memory_apply(false);
    }

    #[test]
    fn app_on_service_worker_update_delivers_and_recovers_from_panic_in_headless_runtime() {
        let _labels = crate::labels::test_lock();
        #[derive(Default)]
        struct State {
            updates: usize,
            should_panic: bool,
        }
        let app = App::new(AppSpec::new(
            "sw",
            (200.0, 200.0),
            State::default,
            |_, _| el(),
        ))
        .recover_panics(true)
        .on_service_worker_update(|s, tx| {
            if s.should_panic {
                tx.copy("discard-me");
                panic!("sw boom");
            }
            s.updates += 1;
        });
        let (mut rt, _, _, _, _) = crate::platform::web_math::start_web_runtime(
            app,
            (200.0, 200.0),
            Env::default(),
            Arc::new(|| {}),
            Arc::new(|| {}),
        );
        assert!(rt.notify_service_worker_update());
        assert_eq!(rt.state.updates, 1);
        rt.state.should_panic = true;
        assert!(rt.notify_service_worker_update());
        assert!(rt.take_copy_request().is_none());

        let mut plain = Runtime::new(
            State::default(),
            |_, _| el(),
            (200.0, 200.0),
            Env::new(true, 1.0),
        );
        assert!(!plain.notify_service_worker_update());
    }
}
