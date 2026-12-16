//! Opt-in loopback / Android abstract-Unix `--inspect-socket` JNI hook and UI-thread coordinator
//! for `dev.rune.RuneView`.
//!
//! Strictly gated on `dev_tooling_enabled()` (debug builds or `rune/tooling` / `rune/hot`) AND
//! explicit opt-in (`App::inspect_socket(...)`, debuggable Activity `Intent` extra
//! `dev.rune.INSPECT_SOCKET`, or `RUNE_INSPECT_SOCKET`). Release builds without tooling compile
//! out the listener completely while keeping `nativeConfigureInspectSocket` registered as a no-op
//! so `RegisterNatives` never fails.

#![allow(unsafe_code)]

use std::ffi::c_void;

use rune_core::android_ffi::{JNIEnv, JNINativeMethod, jobject, jstring};

use crate::platform::android::bridge::{jni_guard, jni_method};

use super::Host;

/// Returns the `dev.rune.RuneView` JNI method configuring an opt-in debug inspect endpoint.
pub(super) fn native_methods() -> [JNINativeMethod; 1] {
    [jni_method(
        c"nativeConfigureInspectSocket",
        c"(Ljava/lang/String;)V",
        native_configure_inspect_socket as *const () as *mut c_void,
    )]
}

#[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test))]
mod active {
    use std::cell::RefCell;

    use rune_core::android_ffi::{JNIEnv, jobject, jstring};

    use crate::platform::android::bridge;
    use crate::platform::android::machine::Effect;
    use crate::platform::android::stack::inspect::{AndroidIntentEndpointSlot, PageStackInspect};
    use crate::tooling::inspect_socket::mobile::MobileInspectBridge;
    use crate::tooling::inspect_socket::transport::loopback::resolve_mobile_inspect_endpoint;

    use super::super::emit::apply_view_schedule;
    use super::super::{HOST, Host};

    thread_local! {
        static EXPLICIT_ENDPOINT: RefCell<Option<String>> = const { RefCell::new(None) };
        static INTENT_ENDPOINT: RefCell<AndroidIntentEndpointSlot> =
            const { RefCell::new(AndroidIntentEndpointSlot::new()) };
    }

    pub(super) fn set_explicit_endpoint(endpoint: Option<String>) {
        EXPLICIT_ENDPOINT.with(|slot| *slot.borrow_mut() = endpoint);
        HOST.with(|slot| {
            let mut borrow = slot.borrow_mut();
            if let Some(host) = borrow.as_mut() {
                maybe_bind_host(host);
            }
        });
    }

    pub(super) fn configure_from_jni(env: *mut JNIEnv, this: jobject, endpoint: jstring) {
        // SAFETY: `env` and `endpoint` (possibly null) are valid JNI handles from `RuneView`.
        let raw = unsafe { bridge::from_jstring(env, endpoint) }.filter(|s| !s.is_empty());
        HOST.with(|slot| {
            let mut borrow = slot.borrow_mut();
            match borrow.as_mut() {
                Some(host) if !host.state.is_inactive() && host.matches_view(env, this) => {
                    INTENT_ENDPOINT
                        .with(|ep| ep.borrow_mut().assign_active(&mut host.inspect_intent, raw));
                    maybe_bind_host(host);
                }
                None => {
                    INTENT_ENDPOINT.with(|ep| ep.borrow_mut().stage(raw));
                }
                Some(_) => {}
            }
        });
    }

    pub(super) fn maybe_bind_host(host: &mut Host) {
        if host.state.is_inactive() {
            return;
        }
        INTENT_ENDPOINT.with(|ep| ep.borrow_mut().consume_into(&mut host.inspect_intent));
        if host.inspect.is_some() {
            return;
        }
        let explicit = EXPLICIT_ENDPOINT.with(|slot| slot.borrow().clone());
        let env_var = crate::env::var("RUNE_INSPECT_SOCKET");
        let resolved = resolve_mobile_inspect_endpoint(
            crate::tooling::dev_tooling_enabled(),
            explicit.as_deref(),
            host.inspect_intent.as_deref(),
            env_var.as_deref(),
        );
        match resolved {
            Ok(Some(endpoint)) => {
                match MobileInspectBridge::bind(
                    &endpoint,
                    crate::tooling::dev_tooling_enabled(),
                    host.waker.clone(),
                    None,
                ) {
                    Ok(bridge) => {
                        let label = bridge
                            .bound_tcp_addr()
                            .map_or_else(|| endpoint.display_label(), |a| format!("tcp://{a}"));
                        eprintln!("rune: android inspect socket listening on {label}");
                        host.inspect = Some(bridge);
                    }
                    Err(err) => {
                        eprintln!("rune: android inspect socket failed to bind: {err}");
                    }
                }
            }
            Ok(None) => {}
            Err(err) => {
                eprintln!("rune: android inspect socket refused: {err}");
            }
        }
    }

    pub(super) fn pump_host(env: *mut JNIEnv, host: &mut Host) -> bool {
        _ = host.stack.receive_frame_captures();
        let Some(mut bridge) = host.inspect.take() else {
            return false;
        };
        let now = crate::time::now();
        let redraw = {
            let mut adapter = PageStackInspect::new(&mut host.stack);
            _ = bridge.drain_requests(&mut adapter, now);
            bridge.poll_waits(&mut adapter, now);
            adapter.redraw_requested
        };
        let deadline = bridge.next_deadline();
        host.inspect = Some(bridge);
        if let Some(due) = deadline {
            let secs = due.saturating_duration_since(now).as_secs_f64().max(0.001);
            apply_view_schedule(env, &host.bridge, Effect::ScheduleWakeAfter(secs));
        }
        redraw
    }

    pub(super) fn shutdown_host(host: &mut Host) {
        if let Some(mut bridge) = host.inspect.take() {
            let mut adapter = PageStackInspect::new(&mut host.stack);
            bridge.shutdown_with_host(&mut adapter);
        }
    }

    pub(super) fn destroy_host(host: &mut Host) {
        shutdown_host(host);
        host.inspect_intent = None;
        let _ = INTENT_ENDPOINT.try_with(|ep| {
            if let Ok(mut slot) = ep.try_borrow_mut() {
                slot.clear_on_destroy(&mut host.inspect_intent);
            }
        });
    }
}

pub(super) fn set_explicit_endpoint(endpoint: Option<String>) {
    #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test))]
    active::set_explicit_endpoint(endpoint);
    #[cfg(not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test)))]
    {
        _ = endpoint;
    }
}

pub(super) fn maybe_bind_host(host: &mut Host) {
    #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test))]
    active::maybe_bind_host(host);
    #[cfg(not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test)))]
    {
        _ = host;
    }
}

pub(super) fn pump_host(env: *mut JNIEnv, host: &mut Host) -> bool {
    #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test))]
    {
        active::pump_host(env, host)
    }
    #[cfg(not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test)))]
    {
        _ = env;
        _ = host.stack.receive_frame_captures();
        false
    }
}

pub(super) fn shutdown_host(host: &mut Host) {
    #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test))]
    active::shutdown_host(host);
    #[cfg(not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test)))]
    {
        _ = host;
    }
}

pub(super) fn destroy_host(host: &mut Host) {
    #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test))]
    active::destroy_host(host);
    #[cfg(not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test)))]
    {
        _ = host;
    }
}

unsafe extern "system" fn native_configure_inspect_socket(
    env: *mut JNIEnv,
    this: jobject,
    endpoint: jstring,
) {
    jni_guard((), || {
        #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test))]
        active::configure_from_jni(env, this, endpoint);
        #[cfg(not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test)))]
        {
            _ = (env, this, endpoint);
        }
    });
}