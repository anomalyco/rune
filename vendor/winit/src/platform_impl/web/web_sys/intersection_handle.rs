use js_sys::Array;
use wasm_bindgen::prelude::Closure;
use wasm_bindgen::JsCast;
use web_sys::{Element, IntersectionObserver, IntersectionObserverEntry};

use super::detach::DetachGuard;

pub(super) struct IntersectionObserverHandle {
    observer: IntersectionObserver,
    _detach: DetachGuard,
    _closure: Closure<dyn FnMut(Array)>,
}

impl IntersectionObserverHandle {
    pub fn new<F>(element: &Element, mut callback: F) -> Self
    where
        F: 'static + FnMut(bool),
    {
        let closure = Closure::new(move |entries: Array| {
            let Some(last) = entries.length().checked_sub(1) else {
                return;
            };
            let entry: IntersectionObserverEntry = entries.get(last).unchecked_into();
            callback(entry.is_intersecting());
        });
        let observer = IntersectionObserver::new(closure.as_ref().unchecked_ref())
            // we don't provide any `options`
            .expect("Invalid `options`");
        observer.observe(element);
        let detach_observer = observer.clone();
        let _detach = DetachGuard::new(move || detach_observer.disconnect());

        Self { observer, _detach, _closure: closure }
    }
}

impl Drop for IntersectionObserverHandle {
    fn drop(&mut self) {
        self.observer.disconnect()
    }
}
