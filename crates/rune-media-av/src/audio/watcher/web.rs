//! Web (`navigator.mediaDevices` `devicechange`) backend for [`AudioDeviceWatcher`].
//!
//! Stores the browser-owned `EventTarget` and `Closure` in a thread-local registry keyed by a
//! monotonic `u64` ID so `WebWatcher` is `Send + Sync` with zero `unsafe`.

use super::{AudioDeviceEvent, WatcherShared};
use crate::audio::AudioOutputError;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::sync::Arc;
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};

struct WebWatcherEntry {
    target: web_sys::EventTarget,
    on_change: Closure<dyn FnMut(web_sys::Event)>,
    shared: Arc<WatcherShared>,
}

thread_local! {
    static NEXT_ID: Cell<u64> = const { Cell::new(1) };
    static REGISTRY: RefCell<HashMap<u64, WebWatcherEntry>> = RefCell::new(HashMap::new());
}

pub(super) struct WebWatcher {
    id: u64,
}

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

        let cb_shared = Arc::clone(&shared);
        let on_change = Closure::<dyn FnMut(web_sys::Event)>::new(move |_event: web_sys::Event| {
            // The browser `devicechange` event does not distinguish input from output changes.
            cb_shared.push_many([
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

        let id = NEXT_ID.with(|next| {
            let current = next.get();
            next.set(current.wrapping_add(1).max(1));
            current
        });
        REGISTRY.with(|reg| {
            reg.borrow_mut().insert(
                id,
                WebWatcherEntry {
                    target,
                    on_change,
                    shared,
                },
            );
        });
        Ok(Self { id })
    }
}

impl Drop for WebWatcher {
    fn drop(&mut self) {
        let entry = REGISTRY.try_with(|reg| reg.borrow_mut().remove(&self.id)).ok().flatten();
        if let Some(entry) = entry {
            entry.shared.close();
            entry
                .target
                .remove_event_listener_with_callback(
                    "devicechange",
                    entry.on_change.as_ref().unchecked_ref(),
                )
                .ok();
            // Defer dropping `Closure` until the next microtask so dropping the watcher
            // re-entrantly inside its own `devicechange` waker never drops the active JS closure.
            let on_change = entry.on_change;
            rune_core::web_promise::spawn_local(async move {
                drop(on_change);
            });
        }
    }
}
