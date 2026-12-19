//! Thread-local cross-window coordinator for active in-app typed payload drags.
//!
//! All windows in a Rune event loop share the UI thread, so thread-local storage coordinates
//! drags across every window without mutexes while isolating parallel test threads completely.

use std::cell::RefCell;
use std::num::NonZeroU64;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

use rune_el::app_drag::{
    ActiveAppDragInfo, AppDragId, AppDragPreview, AppDragWindowId, DragPayload, PayloadDragOutcome,
};

#[derive(Clone, Debug)]
#[doc(hidden)] pub struct ActiveAppDrag {
    pub id: AppDragId,
    pub payload: DragPayload,
    pub preview: AppDragPreview,
    pub source_window: AppDragWindowId,
    pub source_path: String,
    pub grab_offset: [f32; 2],
    pub source_size: [f32; 2],
    pub can_drag_out: bool,
    pub prepared: Rc<RefCell<Option<crate::runtime::PreparedDragPreview>>>,
}

impl ActiveAppDrag {
    #[doc(hidden)] pub fn info_at(&self, pointer: Option<[f32; 2]>) -> ActiveAppDragInfo {
        ActiveAppDragInfo {
            id: self.id,
            payload: self.payload.clone(),
            preview: self.preview.clone(),
            source_path: self.source_path.clone(),
            pointer,
            grab_offset: self.grab_offset,
            source_size: self.source_size,
            can_drag_out: self.can_drag_out,
        }
    }
}

struct GlobalAppDrag {
    active: Option<ActiveAppDrag>,
    pending_ends: Vec<(AppDragWindowId, AppDragId, PayloadDragOutcome)>,
}

static NEXT_WINDOW_ID: AtomicU64 = AtomicU64::new(1);
static NEXT_DRAG_ID: AtomicU64 = AtomicU64::new(1);

// All windows in a Rune event loop share the UI thread, so thread-local storage shares drags
// across every window of the app without mutexes and isolates parallel test threads completely.
rune_core::tls::thread_local! {
    static APP_DRAG: RefCell<GlobalAppDrag> =
        const { RefCell::new(GlobalAppDrag { active: None, pending_ends: Vec::new() }) };
}

#[doc(hidden)] pub fn alloc_window_id() -> AppDragWindowId {
    let raw = NEXT_WINDOW_ID.fetch_add(1, Ordering::Relaxed);
    AppDragWindowId(NonZeroU64::new(raw).expect("app drag window id exhausted"))
}

#[doc(hidden)] pub fn alloc_drag_id() -> AppDragId {
    let raw = NEXT_DRAG_ID.fetch_add(1, Ordering::Relaxed);
    AppDragId(NonZeroU64::new(raw).expect("app drag id exhausted"))
}

/// Fast lock-free check used by pointer hot paths on the UI thread.
#[inline]
#[doc(hidden)] pub fn is_globally_active() -> bool {
    APP_DRAG.with(|slot| slot.borrow().active.is_some())
}

/// Fast lock-free check for cross-window end outcomes awaiting delivery to their source window.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[inline]
#[doc(hidden)] pub fn has_pending_ends() -> bool {
    APP_DRAG.with(|slot| !slot.borrow().pending_ends.is_empty())
}

#[doc(hidden)] pub fn publish_global(drag: ActiveAppDrag) {
    rune_el::hooks::register_app_drag(rune_el::hooks::AppDragHooks { is_globally_active, active_info_at });
    let prev = APP_DRAG.with(|slot| slot.borrow_mut().active.replace(drag));
    drop(prev);
}

#[doc(hidden)] pub fn peek_global() -> Option<ActiveAppDrag> {
    APP_DRAG.with(|slot| slot.borrow().active.clone())
}

#[doc(hidden)] pub fn active_info_at(pointer: Option<[f32; 2]>) -> Option<ActiveAppDragInfo> {
    peek_global().map(|d| d.info_at(pointer))
}

#[inline]
#[doc(hidden)] pub fn global_id() -> Option<AppDragId> {
    APP_DRAG.with(|slot| slot.borrow().active.as_ref().map(|d| d.id))
}

#[doc(hidden)] pub fn is_global_id(id: AppDragId) -> bool {
    APP_DRAG.with(|slot| slot.borrow().active.as_ref().is_some_and(|d| d.id == id))
}

#[doc(hidden)] pub fn take_global() -> Option<ActiveAppDrag> {
    APP_DRAG.with(|slot| slot.borrow_mut().active.take())
}

#[doc(hidden)] pub fn take_global_if_id(id: AppDragId) -> Option<ActiveAppDrag> {
    APP_DRAG.with(|slot| slot.borrow_mut().active.take_if(|d| d.id == id))
}

#[doc(hidden)] pub fn clear_global_if_owner(window: AppDragWindowId, id: AppDragId) -> bool {
    let cleared = APP_DRAG.with(|slot| {
        slot.borrow_mut()
            .active
            .take_if(|d| d.source_window == window && d.id == id)
    });
    cleared.is_some()
}

#[doc(hidden)] pub fn push_pending_end(
    source_window: AppDragWindowId,
    id: AppDragId,
    outcome: PayloadDragOutcome,
) {
    APP_DRAG.with(|slot| slot.borrow_mut().pending_ends.push((source_window, id, outcome)));
}

#[doc(hidden)] pub fn drain_pending_ends(
    source_window: AppDragWindowId,
) -> Vec<(AppDragId, PayloadDragOutcome)> {
    APP_DRAG.with(|slot| {
        slot.borrow_mut()
            .pending_ends
            .extract_if(.., |(w, _, _)| *w == source_window)
            .map(|(_, id, outcome)| (id, outcome))
            .collect()
    })
}

#[doc(hidden)] pub fn has_pending_ends_for(source_window: AppDragWindowId) -> bool {
    APP_DRAG.with(|slot| slot.borrow().pending_ends.iter().any(|(w, _, _)| *w == source_window))
}

#[doc(hidden)] pub fn clear_pending_ends_for(source_window: AppDragWindowId) {
    APP_DRAG.with(|slot| slot.borrow_mut().pending_ends.retain(|(w, _, _)| *w != source_window));
}

#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn reset_global_for_test() {
    let prev = APP_DRAG.with(|slot| {
        let mut g = slot.borrow_mut();
        g.pending_ends.clear();
        g.active.take()
    });
    drop(prev);
}
