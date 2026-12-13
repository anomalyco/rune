use js_sys::Function;
use wasm_bindgen::prelude::Closure;
use wasm_bindgen::JsCast;
use web_sys::EventTarget;

use super::detach::DetachGuard;

pub struct EventListenerHandle<T: ?Sized> {
    target: EventTarget,
    event_type: &'static str,
    _detach: DetachGuard,
    listener: Closure<T>,
}

impl<T: ?Sized> EventListenerHandle<T> {
    pub fn new<U>(target: U, event_type: &'static str, listener: Closure<T>) -> Self
    where
        U: Into<EventTarget>,
    {
        let target = target.into();
        let listener_fn: &Function = listener.as_ref().unchecked_ref();
        target
            .add_event_listener_with_callback(event_type, listener_fn)
            .expect("Failed to add event listener");
        let detach_target = target.clone();
        let detach_fn = listener_fn.clone();
        let _detach = DetachGuard::new(move || {
            let _ = detach_target.remove_event_listener_with_callback(event_type, &detach_fn);
        });
        EventListenerHandle { target, event_type, _detach, listener }
    }
}

impl<T: ?Sized> Drop for EventListenerHandle<T> {
    fn drop(&mut self) {
        self.target
            .remove_event_listener_with_callback(
                self.event_type,
                self.listener.as_ref().unchecked_ref(),
            )
            .unwrap_or_else(|e| {
                web_sys::console::error_2(
                    &format!("Error removing event listener {}", self.event_type).into(),
                    &e,
                )
            });
    }
}
