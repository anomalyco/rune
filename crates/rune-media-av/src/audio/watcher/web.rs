//! Web (`navigator.mediaDevices` `devicechange`) backend for [`AudioDeviceWatcher`].

#![allow(unsafe_code)]

use super::{AudioDeviceEvent, WatcherShared};
use crate::audio::AudioOutputError;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};

pub(super) struct WebWatcher {
    target: Option<web_sys::EventTarget>,
    on_change: Option<Closure<dyn FnMut(web_sys::Event)>>,
    closed: Arc<AtomicBool>,
}

// SAFETY: Browser `wasm32-unknown-unknown` without `atomics` runs single-threaded on the main
// thread; `WebWatcher` is always created, invoked, and dropped on that thread.
unsafe impl Send for WebWatcher {}

impl WebWatcher {
    pub(super) fn open(shared: Arc<WatcherShared>) -> Result<Self, AudioOutputError> {
        let window = web_sys::window().ok_or_else(|| {
            AudioOutputError::OpenFailed("browser window is unavailable".to_owned())
        })?;
        let navigator = js_sys::Reflect::get(window.as_ref(), &JsValue::from_str("navigator"))
            .map_err(|_| {
                AudioOutputError::OpenFailed("browser navigator is unavailable".to_owned())
            })?;
        let media_devices = js_sys::Reflect::get(&navigator, &JsValue::from_str("mediaDevices"))
            .ok()
            .filter(|v| !v.is_null() && !v.is_undefined())
            .ok_or_else(|| {
                AudioOutputError::OpenFailed(
                    "navigator.mediaDevices is unavailable (HTTPS required)".to_owned(),
                )
            })?;
        let target: web_sys::EventTarget = media_devices.dyn_into().map_err(|_| {
            AudioOutputError::OpenFailed("navigator.mediaDevices is not an EventTarget".to_owned())
        })?;

        let closed = Arc::new(AtomicBool::new(false));
        let cb_closed = Arc::clone(&closed);
        let on_change = Closure::<dyn FnMut(web_sys::Event)>::new(move |_event: web_sys::Event| {
            if cb_closed.load(Ordering::Acquire) {
                return;
            }
            // The browser `devicechange` event does not distinguish input from output changes.
            shared.push_many([
                AudioDeviceEvent::InputDevicesChanged,
                AudioDeviceEvent::OutputDevicesChanged,
            ]);
        });
        target
            .add_event_listener_with_callback("devicechange", on_change.as_ref().unchecked_ref())
            .map_err(|_| {
                AudioOutputError::OpenFailed(
                    "failed to register mediaDevices devicechange listener".to_owned(),
                )
            })?;

        Ok(Self {
            target: Some(target),
            on_change: Some(on_change),
            closed,
        })
    }
}

impl Drop for WebWatcher {
    fn drop(&mut self) {
        self.closed.store(true, Ordering::Release);
        if let (Some(target), Some(cb)) = (self.target.take(), self.on_change.take()) {
            target
                .remove_event_listener_with_callback("devicechange", cb.as_ref().unchecked_ref())
                .ok();
            // Defer dropping `Closure` until the next microtask so dropping the watcher
            // re-entrantly inside its own `devicechange` waker never drops the active JS closure.
            rune_core::web_promise::spawn_local(async move {
                drop(cb);
            });
        }
    }
}
