//! The in-app drag session every window of one event loop shares: which session is running, and
//! the cross-window ends waiting for the window that started them.
//!
//! All windows in a Rune event loop share the UI thread, so thread-local storage shares drags
//! across every window of the app without mutexes and isolates parallel test threads completely.
//! The session types themselves live in `crate::app_drag`; this module owns the one slot they
//! run in.

use std::cell::{Cell, RefCell};
use std::num::NonZeroU64;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::app_drag::{
    ActiveAppDrag, ActiveAppDragInfo, AppDragId, AppDragWindowId, PayloadDragOutcome,
    PendingAppDragEnd,
};

struct GlobalAppDrag {
    active: Option<ActiveAppDrag>,
    pending_ends: Vec<PendingAppDragEnd>,
    /// Every window that still owns an `AppDragState`. An end for any other window can never be
    /// read again, so it is refused rather than parked in TLS forever.
    live_windows: Vec<AppDragWindowId>,
}

impl GlobalAppDrag {
    const fn new() -> Self {
        Self { active: None, pending_ends: Vec::new(), live_windows: Vec::new() }
    }

    /// Removes every pending end `keep` refuses from the slot and returns them for the caller to
    /// drop strictly after its borrow: a parked end owns user `Rc` closures whose drop can reach
    /// back into this slot.
    fn take_ends(&mut self, keep: impl Fn(&PendingAppDragEnd) -> bool) -> Vec<PendingAppDragEnd> {
        let (kept, dropped) = std::mem::take(&mut self.pending_ends).into_iter().partition(|e| keep(e));
        self.pending_ends = kept;
        PENDING_END_COUNT.with(|count| count.set(self.pending_ends.len()));
        dropped
    }
}

static NEXT_WINDOW_ID: AtomicU64 = AtomicU64::new(1);
static NEXT_DRAG_ID: AtomicU64 = AtomicU64::new(1);

thread_local! {
    static APP_DRAG: RefCell<GlobalAppDrag> = const { RefCell::new(GlobalAppDrag::new()) };
}

// Mirrors `GlobalAppDrag::pending_ends.len()`, so the idle frame's pending-end check reads a
// plain `Cell` instead of borrowing the drag state at 120 Hz.
thread_local! {
    static PENDING_END_COUNT: Cell<usize> = const { Cell::new(0) };
}

pub(crate) fn alloc_window_id() -> AppDragWindowId {
    let raw = NEXT_WINDOW_ID.fetch_add(1, Ordering::Relaxed);
    let id = AppDragWindowId(NonZeroU64::new(raw).expect("app drag window id exhausted"));
    APP_DRAG.with(|slot| slot.borrow_mut().live_windows.push(id));
    id
}

pub(crate) fn alloc_drag_id() -> AppDragId {
    let raw = NEXT_DRAG_ID.fetch_add(1, Ordering::Relaxed);
    AppDragId(NonZeroU64::new(raw).expect("app drag id exhausted"))
}

/// Fast lock-free check used by pointer hot paths on the UI thread.
#[inline]
pub(crate) fn is_globally_active() -> bool {
    APP_DRAG.with(|slot| slot.borrow().active.is_some())
}

/// Fast lock-free check for cross-window end outcomes awaiting delivery to their source window.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[inline]
pub(crate) fn has_pending_ends() -> bool {
    PENDING_END_COUNT.with(|count| count.get() > 0)
}

pub(crate) fn publish_global(drag: ActiveAppDrag) {
    let prev = APP_DRAG.with(|slot| slot.borrow_mut().active.replace(drag));
    // A preempted session still owes its own window an outcome; without this its phase would sit
    // in `Dragging` forever.
    if let Some(prev) = prev {
        push_pending_end(PendingAppDragEnd {
            source_window: prev.source_window,
            id: prev.id,
            outcome: PayloadDragOutcome::Cancelled,
            source_path: prev.source_path,
            end_handler: prev.end_handler,
        });
    }
}

pub(crate) fn peek_global() -> Option<ActiveAppDrag> {
    APP_DRAG.with(|slot| slot.borrow().active.clone())
}

pub(crate) fn active_info_at(pointer: Option<[f32; 2]>) -> Option<ActiveAppDragInfo> {
    peek_global().map(|d| d.info_at(pointer))
}

#[inline]
pub(crate) fn global_id() -> Option<AppDragId> {
    APP_DRAG.with(|slot| slot.borrow().active.as_ref().map(|d| d.id))
}

pub(crate) fn is_global_id(id: AppDragId) -> bool {
    APP_DRAG.with(|slot| slot.borrow().active.as_ref().is_some_and(|d| d.id == id))
}

pub(crate) fn take_global() -> Option<ActiveAppDrag> {
    APP_DRAG.with(|slot| slot.borrow_mut().active.take())
}

pub(crate) fn take_global_if_id(id: AppDragId) -> Option<ActiveAppDrag> {
    APP_DRAG.with(|slot| {
        let mut g = slot.borrow_mut();
        if g.active.as_ref().is_some_and(|d| d.id == id) {
            g.active.take()
        } else {
            None
        }
    })
}

pub(crate) fn clear_global_if_owner(window: AppDragWindowId, id: AppDragId) -> bool {
    let cleared = APP_DRAG.with(|slot| {
        let mut g = slot.borrow_mut();
        if g.active.as_ref().is_some_and(|d| d.source_window == window && d.id == id) {
            g.active.take()
        } else {
            None
        }
    });
    cleared.is_some()
}

pub(crate) fn push_pending_end(end: PendingAppDragEnd) {
    // A source window that already dropped can never read its end, so it is handed back rather
    // than parked; the handler `Rc` drops here, outside the borrow, and the idle fast path stays
    // honest.
    let refused = APP_DRAG.with(|slot| {
        let mut g = slot.borrow_mut();
        if !g.live_windows.contains(&end.source_window) { return Some(end); }
        g.pending_ends.push(end);
        PENDING_END_COUNT.with(|count| count.set(count.get() + 1));
        None
    });
    drop(refused);
}

pub(crate) fn drain_pending_ends(source_window: AppDragWindowId) -> Vec<PendingAppDragEnd> {
    APP_DRAG.with(|slot| {
        let mut g = slot.borrow_mut();
        let mut out = Vec::new();
        let mut i = 0;
        while i < g.pending_ends.len() {
            if g.pending_ends[i].source_window == source_window {
                out.push(g.pending_ends.remove(i));
            } else {
                i += 1;
            }
        }
        PENDING_END_COUNT.with(|count| count.set(g.pending_ends.len()));
        out
    })
}

pub(crate) fn has_pending_ends_for(source_window: AppDragWindowId) -> bool {
    APP_DRAG.with(|slot| slot.borrow().pending_ends.iter().any(|e| e.source_window == source_window))
}

/// A window is gone for good: it stops counting as live, and every end already parked for it
/// drops now.
pub(crate) fn unregister_window(source_window: AppDragWindowId) {
    let dropped = APP_DRAG.with(|slot| {
        let mut g = slot.borrow_mut();
        g.live_windows.retain(|live| *live != source_window);
        g.take_ends(|e| e.source_window != source_window)
    });
    drop(dropped);
}

pub(crate) fn clear_pending_ends_for(source_window: AppDragWindowId) {
    let dropped = APP_DRAG.with(|slot| slot.borrow_mut().take_ends(|e| e.source_window != source_window));
    drop(dropped);
}

#[cfg(test)]
pub(crate) fn reset_global_for_test() {
    // `live_windows` stays: the windows themselves outlive a test's drag state.
    let (active, dropped) = APP_DRAG.with(|slot| {
        let mut g = slot.borrow_mut();
        let dropped = g.take_ends(|_| false);
        (g.active.take(), dropped)
    });
    drop((active, dropped));
}