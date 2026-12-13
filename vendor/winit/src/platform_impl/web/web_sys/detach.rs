//! Thread-local detach registry for winit's web backend observers, DOM listeners, media-query
//! listeners, animation-frame requests, and scheduled timers.
//!
//! Allows fatal `wasm32` panic teardown (`winit::platform::web::detach_all_web_listeners`) to
//! disconnect every browser callback immediately using cloned JS handles without borrowing
//! `Canvas` or `Runner` `RefCell`s that may be held on the panicking call stack.

use std::cell::RefCell;

struct Entry {
    id: u64,
    detach: Box<dyn FnOnce()>,
}

#[derive(Default)]
struct Registry {
    next_id: u64,
    entries: Vec<Entry>,
}

thread_local! {
    static REGISTRY: RefCell<Registry> = RefCell::default();
}

#[derive(Debug)]
pub(crate) struct DetachGuard(u64);

impl DetachGuard {
    pub(crate) fn new(detach: impl FnOnce() + 'static) -> Self {
        let id = REGISTRY.with(|reg| {
            let mut reg = reg.borrow_mut();
            let id = reg.next_id.wrapping_add(1).max(1);
            reg.next_id = id;
            reg.entries.push(Entry { id, detach: Box::new(detach) });
            id
        });
        Self(id)
    }
}

impl Drop for DetachGuard {
    fn drop(&mut self) {
        let id = self.0;
        REGISTRY
            .try_with(|reg| {
                if let Ok(mut reg) = reg.try_borrow_mut() {
                    reg.entries.retain(|entry| entry.id != id);
                }
            })
            .ok();
    }
}

/// Disconnects every registered browser observer, DOM event listener, media-query listener,
/// animation-frame request, and scheduled timer owned by winit's web backend.
pub(crate) fn detach_all() {
    let entries = REGISTRY.with(|reg| {
        let Ok(mut reg) = reg.try_borrow_mut() else {
            return Vec::new();
        };
        std::mem::take(&mut reg.entries)
    });
    for entry in entries.into_iter().rev() {
        (entry.detach)();
    }
}
