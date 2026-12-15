//! Thread-local detach registry for Web observers, DOM listeners, media-query listeners,
//! `requestAnimationFrame` handles, and timers.
//!
//! Enables fatal `wasm32` panic teardown (`detach_all_web_listeners`) to disconnect every
//! browser callback immediately using cloned JS handles without borrowing any `CanvasState`
//! or `Runner` `RefCell` that may already be held on the panicking call stack.

use std::cell::{Cell, RefCell};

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
    static DETACH_EPOCH: Cell<u64> = const { Cell::new(0) };
}

/// Returns the current detach generation; incremented on every [`detach_all_web_listeners`] call
/// so pending microtasks and timers can abort without touching torn-down runner state.
#[inline]
pub(crate) fn current_detach_epoch() -> u64 {
    DETACH_EPOCH.with(Cell::get)
}

/// RAII registration guard whose detach closure runs either on explicit drop (no-op removal)
/// or immediately during [`detach_all_web_listeners`].
#[derive(Debug)]
pub(crate) struct DetachGuard(u64);

impl DetachGuard {
    /// Registers a `detach` closure holding only cloned JS handles (never borrowing `RefCell`s).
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

/// Disconnects every browser `ResizeObserver`, `IntersectionObserver`, `MediaQueryList` listener,
/// DOM event listener, pending `requestAnimationFrame`, and scheduled `setTimeout` owned by
/// `rune-window`'s Web backend without borrowing any `CanvasState` or `Runner` `RefCell`.
pub fn detach_all_web_listeners() {
    DETACH_EPOCH.with(|epoch| epoch.set(epoch.get().wrapping_add(1)));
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