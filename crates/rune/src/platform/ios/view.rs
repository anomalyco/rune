//! `RuneView` (`UIView` subclass backed by `CAMetalLayer` and paced by `CADisplayLink`).

#![allow(unsafe_code)]

use std::cell::RefCell;
use std::ffi::c_void;
use std::path::PathBuf;
use std::ptr;
use std::sync::Arc;

use rune_transfer::drag_out::{DragOperation, DragOperations, DragOutStart, DragOutcome};

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObjectProtocol, ProtocolObject};
use objc2::{MainThreadMarker, msg_send};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};

use crate::app::App;
use crate::platform::main_queue;
use crate::runtime::{KeyboardEdit, Waker};
use crate::tooling::AppSpec;

#[cfg(feature = "accessibility")]
use super::accessibility::{self, IosAccessibilityHost};
use super::display_link::{DisplayLink, WakeSlot};
use super::drag_drop::DropSessionKind;
use super::driver::{BoxedApp, IosApp};
use super::edit_actions::EditAction;
use super::edit_menu::EditMenuState;
use super::field_touch::FieldTouchState;
use super::files::SecurityScopedGuard;
use super::haptics::HapticEngine;
use super::keyboard;
use super::lifecycle::{EventPump, can_destroy_view_on_current_thread};
use super::machine::{Event, State};
use super::pacing::TargetPacer;
use super::picker::SecurityScopeTracker;
use super::text::doc::TextDoc;
use super::text::input::{self as text_input_host, TextInputHost};
use super::text::session::{ActiveSession, SessionEffect, SessionId, SessionManager};
use super::text::undo::UndoGestureState;

mod context_menu;
mod drag_drop;
mod inspect;
mod large_content;
mod lifecycle;
mod pointer;
mod scale;
#[cfg(test)]
mod scale_tests;
mod selection;
mod share;
mod step;
mod tint;
mod top;
mod uiview;

pub(super) use selection::{
    handle_edit_menu_dismissed, handle_edit_menu_pick, handle_floating_cursor_begin,
    handle_floating_cursor_end, handle_floating_cursor_update, handle_motion_ended,
    handle_shake_choice,
};
use step::ActiveModalPicker;
pub(super) use step::{deliver_file_dialog_answer, step_view_retained};

#[link(name = "UIKit", kind = "framework")]
unsafe extern "C" {}

pub(super) struct ViewInner {
    pub(super) state: State,
    pub(super) app: Box<dyn IosApp>,
    #[cfg(feature = "accessibility")]
    pub(super) a11y: IosAccessibilityHost,
    waker: Waker,
    display_link: DisplayLink,
    pacer: TargetPacer,
    haptics: HapticEngine,
    pub(super) native_views: crate::native_view::ios::NativeViews,
    observers: Vec<Retained<ProtocolObject<dyn NSObjectProtocol>>>,
    network_monitor: Option<crate::platform::network::apple::AppleNetworkWatch>,
    scroll_top: top::ScrollToTopSentinel,
    active_picker: Option<ActiveModalPicker>,
    security_scopes: SecurityScopeTracker<SecurityScopedGuard>,
    pub(super) text_sessions: SessionManager,
    pub(super) field_touch: FieldTouchState,
    pub(super) edit_menu: EditMenuState,
    pub(super) undo_gestures: UndoGestureState,
    pub(in crate::platform::ios::view) inspect: inspect::IosInspectController,
}

struct ViewCell {
    slot: Arc<WakeSlot>,
    pump: EventPump,
    system_chrome: std::sync::atomic::AtomicU16,
    inner: RefCell<Option<ViewInner>>,
    text_host: RefCell<TextInputHost>,
    selection_host: RefCell<selection::SelectionUiHost>,
    pointer_host: RefCell<pointer::PointerHost>,
    context_menu_host: RefCell<context_menu::ContextMenuHost>,
    drag_drop_host: RefCell<drag_drop::DragDropHost>,
    large_content_host: RefCell<large_content::LargeContentHost>,
}

const STATE_IVAR: &std::ffi::CStr = c"_runeState";

unsafe fn cell_ptr(view: &AnyObject) -> *mut ViewCell {
    let Some(ivar) = view.class().instance_variable(STATE_IVAR) else {
        return ptr::null_mut();
    };
    // SAFETY: `_runeState` was registered as `*mut c_void` on `RuneView`; `load_ptr` reads the
    // `UnsafeCell`-backed ivar directly without creating an intermediate reference.
    let raw: *mut c_void = unsafe { ivar.load_ptr::<*mut c_void>(view).read() };
    raw.cast::<ViewCell>()
}

unsafe fn set_cell_ptr(view: &AnyObject, ptr: *mut ViewCell) {
    if let Some(ivar) = view.class().instance_variable(STATE_IVAR) {
        // SAFETY: `_runeState` was registered as `*mut c_void` on `RuneView`; `load_ptr` writes
        // directly to the ivar slot without forming an exclusive `&mut AnyObject` reference.
        unsafe { ivar.load_ptr::<*mut c_void>(view).write(ptr.cast::<c_void>()) };
    }
}

/// Retains `view` strongly if it is an initialized, non-deallocating `RuneView`.
///
/// Checking `WakeSlot::can_retain` before calling `Retained::retain` ensures callbacks fired
/// during `initWithFrame:` or `dealloc` never resurrect a deallocating Objective-C object.
pub(super) unsafe fn retain_live_view(view: *mut AnyObject) -> Option<Retained<AnyObject>> {
    if view.is_null() {
        return None;
    }
    // SAFETY: caller passes a live `RuneView *` on the main thread (possibly during
    // `initWithFrame:` or `dealloc` before `[super dealloc]`). Reading `_runeState` does not
    // touch its retain count.
    let cell = unsafe { cell_ptr(&*view) };
    // SAFETY: `cell` is non-null and stays live while `this` is alive on the main thread.
    if cell.is_null() || !unsafe { (*cell).slot.can_retain() } {
        return None;
    }
    // SAFETY: `view` is a live, non-deallocating `RuneView *` on the main thread.
    unsafe { Retained::retain(view) }
}

pub(super) unsafe fn query_pointer_target(
    view: &Retained<AnyObject>,
    x: f32,
    y: f32,
) -> crate::runtime::PointerTarget {
    // SAFETY: `view` is a strongly retained live `RuneView` on the main thread.
    let cell = unsafe { cell_ptr(&**view) };
    if cell.is_null() {
        return crate::runtime::PointerTarget::default();
    }
    // SAFETY: `cell` stays alive while `view` is retained on the main thread.
    let cell_ref = unsafe { &*cell };
    if !cell_ref.slot.is_alive() {
        return crate::runtime::PointerTarget::default();
    }
    // Keep the immutable `ViewInner` borrow strictly scoped inside `EventPump::guard_read` so any
    // reentrant `Event::Destroy` fired from an app `pointer_map` callback is deferred until the
    // borrow drops and drained even if the callback unwinds, ensuring `Effect::Shutdown` is never
    // skipped.
    let Some(target) = cell_ref.pump.guard_read(
        || {
            let Ok(guard) = cell_ref.inner.try_borrow() else {
                return crate::runtime::PointerTarget::default();
            };
            guard
                .as_ref()
                .map_or_else(crate::runtime::PointerTarget::default, |inner| {
                    inner.app.pointer_target_at(x, y)
                })
        },
        |ev| {
            // SAFETY: `view` is strongly retained on the main thread and `cell_ref.inner` is
            // unborrowed once `read` exits (normally or via unwind).
            unsafe { step_view_retained(view, ev) };
        },
    ) else {
        return crate::runtime::PointerTarget::default();
    };
    if !cell_ref.slot.is_alive() {
        return crate::runtime::PointerTarget::default();
    }
    target
}

pub(super) unsafe fn query_system_context_menu(
    view: &Retained<AnyObject>,
    x: f32,
    y: f32,
) -> Option<crate::SystemContextMenuTarget> {
    // SAFETY: `view` is a strongly retained live `RuneView` on the main thread.
    let cell = unsafe { cell_ptr(&**view) };
    if cell.is_null() {
        return None;
    }
    // SAFETY: `cell` stays alive while `view` is retained on the main thread.
    let cell_ref = unsafe { &*cell };
    if !cell_ref.slot.is_alive() {
        return None;
    }
    let target = cell_ref.pump.guard_read(
        || {
            let Ok(guard) = cell_ref.inner.try_borrow() else {
                return None;
            };
            guard
                .as_ref()
                .and_then(|inner| inner.app.system_context_menu_at(x, y))
        },
        |ev| {
            // SAFETY: `view` is strongly retained on the main thread and `cell_ref.inner` is
            // unborrowed once `read` exits (normally or via unwind).
            unsafe { step_view_retained(view, ev) };
        },
    )?;
    if !cell_ref.slot.is_alive() {
        return None;
    }
    if target.is_some()
        && let Ok(mut guard) = cell_ref.inner.try_borrow_mut()
        && let Some(inner) = guard.as_mut()
    {
        inner.app.cancel_pointer();
    }
    target
}

pub(super) unsafe fn dispatch_system_context_menu_action(
    view: &Retained<AnyObject>,
    generation: u64,
    command_id: u32,
) {
    // SAFETY: `view` is a strongly retained live `RuneView` on the main thread.
    let cell = unsafe { cell_ptr(&**view) };
    if cell.is_null() {
        return;
    }
    // SAFETY: `cell` stays alive while `view` is retained on the main thread.
    let cell_ref = unsafe { &*cell };
    if !cell_ref.slot.is_alive() {
        return;
    }
    // SAFETY: main-thread resolution on `context_menu_host` before borrowing `cell_ref.inner`.
    let Some((path, action_id)) =
        (unsafe { context_menu::resolve_action(&cell_ref.context_menu_host, generation, command_id) })
    else {
        return;
    };
    let handled = {
        let Ok(mut guard) = cell_ref.inner.try_borrow_mut() else {
            return;
        };
        guard
            .as_mut()
            .is_some_and(|inner| inner.app.invoke_system_context_menu_action(&path, &action_id))
    };
    if handled && cell_ref.slot.is_alive() {
        // SAFETY: `view` is strongly retained on the main thread and `cell.inner` borrow has ended.
        unsafe { step_view_retained(view, Event::Wake) };
    }
}

/// Resolves the live `ViewCell` reference for a strongly retained `RuneView` on the main thread.
///
/// # Safety
/// `view` must be a strongly retained live `RuneView` on UIKit's main thread.
unsafe fn live_view_cell(view: &Retained<AnyObject>) -> Option<&ViewCell> {
    // SAFETY: `view` is a strongly retained live `RuneView` on UIKit's main thread; its `_runeState`
    // ivar points to a `ViewCell` that remains valid while `view` is retained.
    let cell_ref = unsafe {
        let cell = cell_ptr(&**view);
        if cell.is_null() {
            return None;
        }
        &*cell
    };
    cell_ref.slot.is_alive().then_some(cell_ref)
}

pub(super) unsafe fn query_has_drop_targets(view: &Retained<AnyObject>) -> bool {
    // SAFETY: caller guarantees `view` is a strongly retained live `RuneView` on the main thread.
    let Some(cell_ref) = (unsafe { live_view_cell(view) }) else {
        return false;
    };
    let Ok(guard) = cell_ref.inner.try_borrow() else {
        return false;
    };
    guard.as_ref().is_some_and(|inner| inner.app.has_drop_targets())
}

pub(super) unsafe fn dispatch_drop_enter(
    view: &Retained<AnyObject>,
    kind: &DropSessionKind,
    at: (f32, f32),
    allowed: DragOperations,
) -> Option<DragOperation> {
    let op = {
        // SAFETY: caller guarantees `view` is a strongly retained live `RuneView` on the main thread.
        let cell_ref = unsafe { live_view_cell(view) }?;
        let Ok(mut guard) = cell_ref.inner.try_borrow_mut() else {
            return None;
        };
        guard
            .as_mut()
            .and_then(|inner| inner.app.drop_hover_enter(kind, at, allowed))
    };
    // SAFETY: `view` is strongly retained and `cell.inner` borrow has ended.
    unsafe { step_view_retained(view, Event::Wake) };
    op
}

pub(super) unsafe fn dispatch_drop_move(
    view: &Retained<AnyObject>,
    at: (f32, f32),
    allowed: DragOperations,
) -> Option<DragOperation> {
    let (queued, op) = {
        // SAFETY: caller guarantees `view` is a strongly retained live `RuneView` on the main thread.
        let Some(cell_ref) = (unsafe { live_view_cell(view) }) else {
            return None;
        };
        let Ok(mut guard) = cell_ref.inner.try_borrow_mut() else {
            return None;
        };
        guard
            .as_mut()
            .map_or((false, None), |inner| inner.app.drop_hover_move(at, allowed))
    };
    if queued {
        // SAFETY: `view` is strongly retained and `cell.inner` borrow has ended.
        unsafe { step_view_retained(view, Event::Wake) };
    }
    op
}

pub(super) unsafe fn dispatch_drop_leave(view: &Retained<AnyObject>) {
    let ran = {
        // SAFETY: caller guarantees `view` is a strongly retained live `RuneView` on the main thread.
        let Some(cell_ref) = (unsafe { live_view_cell(view) }) else {
            return;
        };
        let Ok(mut guard) = cell_ref.inner.try_borrow_mut() else {
            return;
        };
        if let Some(inner) = guard.as_mut() {
            inner.app.drop_hover_leave();
            true
        } else {
            false
        }
    };
    if ran {
        // SAFETY: `view` is strongly retained and `cell.inner` borrow has ended.
        unsafe { step_view_retained(view, Event::Wake) };
    }
}

pub(super) unsafe fn deliver_ios_drop(
    view: &Retained<AnyObject>,
    paths: Vec<PathBuf>,
    text: Option<String>,
    at: (f32, f32),
    allowed: DragOperations,
    operation: Option<DragOperation>,
) {
    let delivered = {
        // SAFETY: caller guarantees `view` is a strongly retained live `RuneView` on the main thread.
        let Some(cell_ref) = (unsafe { live_view_cell(view) }) else {
            return;
        };
        let Ok(mut guard) = cell_ref.inner.try_borrow_mut() else {
            return;
        };
        if let Some(inner) = guard.as_mut() {
            inner.app.deliver_drop(paths, text, at, allowed, operation);
            true
        } else {
            false
        }
    };
    if delivered {
        // SAFETY: `view` is strongly retained and `cell.inner` borrow has ended.
        unsafe { step_view_retained(view, Event::Wake) };
    }
}

pub(super) unsafe fn query_begin_drag_out(
    view: &Retained<AnyObject>,
    x: f32,
    y: f32,
) -> Option<DragOutStart> {
    // SAFETY: caller guarantees `view` is a strongly retained live `RuneView` on the main thread.
    let cell_ref = unsafe { live_view_cell(view) }?;
    let Ok(mut guard) = cell_ref.inner.try_borrow_mut() else {
        return None;
    };
    guard.as_mut()?.app.begin_drag_out_at(x, y)
}

pub(super) unsafe fn dispatch_finish_drag_out(
    view: &Retained<AnyObject>,
    path: String,
    outcome: DragOutcome,
) {
    let delivered = {
        // SAFETY: caller guarantees `view` is a strongly retained live `RuneView` on the main thread.
        let Some(cell_ref) = (unsafe { live_view_cell(view) }) else {
            return;
        };
        let Ok(mut guard) = cell_ref.inner.try_borrow_mut() else {
            return;
        };
        if let Some(inner) = guard.as_mut() {
            inner.app.finish_drag_out(path, outcome);
            true
        } else {
            false
        }
    };
    if delivered {
        // SAFETY: `view` is strongly retained and `cell.inner` borrow has ended.
        unsafe { step_view_retained(view, Event::Wake) };
    }
}

pub(super) unsafe fn query_large_content_item(
    view: &Retained<AnyObject>,
    x: f32,
    y: f32,
) -> (Option<crate::runtime::LargeContentItem>, f32) {
    // SAFETY: `view` is a strongly retained live `RuneView` on the main thread.
    let cell = unsafe { cell_ptr(&**view) };
    if cell.is_null() {
        return (None, 1.0);
    }
    // SAFETY: `cell` stays alive while `view` is retained on the main thread.
    let cell_ref = unsafe { &*cell };
    if !cell_ref.slot.is_alive() {
        return (None, 1.0);
    }
    let Some(result) = cell_ref.pump.guard_read(
        || {
            let Ok(guard) = cell_ref.inner.try_borrow() else {
                return (None, 1.0);
            };
            guard.as_ref().map_or((None, 1.0), |inner| {
                let scale = match inner.state.surface {
                    super::machine::Surface::Attached { scale, .. } => scale,
                    super::machine::Surface::Detached => 1.0,
                };
                (inner.app.large_content_item_at(x, y), scale)
            })
        },
        |ev| {
            // SAFETY: `view` is strongly retained on the main thread and `cell_ref.inner` is
            // unborrowed once `read` exits (normally or via unwind).
            unsafe { step_view_retained(view, ev) };
        },
    ) else {
        return (None, 1.0);
    };
    if !cell_ref.slot.is_alive() {
        return (None, 1.0);
    }
    result
}

pub(super) unsafe fn dispatch_large_content_activate(
    view: &Retained<AnyObject>,
    node_id: rune_motion::NodeId,
    x: f32,
    y: f32,
) {
    // SAFETY: `view` is a strongly retained live `RuneView` on the main thread.
    let cell = unsafe { cell_ptr(&**view) };
    if cell.is_null() {
        return;
    }
    // SAFETY: `cell` stays alive while `view` is retained on the main thread.
    let cell_ref = unsafe { &*cell };
    if !cell_ref.slot.is_alive() {
        return;
    }
    let activated = {
        let Ok(mut guard) = cell_ref.inner.try_borrow_mut() else {
            return;
        };
        guard
            .as_mut()
            .is_some_and(|inner| inner.app.activate_large_content_item(node_id, (x, y)))
    };
    if activated && cell_ref.slot.is_alive() {
        // SAFETY: `view` is strongly retained on the main thread and `cell.inner` borrow has ended.
        unsafe { step_view_retained(view, Event::Wake) };
    }
}

pub(super) unsafe fn query_can_perform(this: *mut AnyObject, action: EditAction) -> bool {
    // SAFETY: caller guarantees `this` is null or a live `RuneView *` on the main thread.
    let Some(view) = (unsafe { retain_live_view(this) }) else {
        return false;
    };
    // SAFETY: `view` is a strongly retained live `RuneView` on the main thread.
    let cell = unsafe { cell_ptr(&*view) };
    if cell.is_null() {
        return false;
    }
    // SAFETY: `cell` stays alive while `view` is retained on the main thread.
    let Ok(mut guard) = (unsafe { (*cell).inner.try_borrow_mut() }) else {
        return false;
    };
    guard
        .as_mut()
        .is_some_and(|inner| inner.app.can_perform_edit_action(action))
}

pub(super) unsafe fn dispatch_edit_action(this: *mut AnyObject, action: EditAction) {
    // SAFETY: caller guarantees `this` is null or a live `RuneView *` on the main thread.
    let Some(view) = (unsafe { retain_live_view(this) }) else {
        return;
    };
    // SAFETY: `view` is a strongly retained live `RuneView` on the main thread.
    let cell = unsafe { cell_ptr(&*view) };
    if cell.is_null() {
        return;
    }
    let handled = {
        // SAFETY: `cell` stays alive while `view` is retained on the main thread.
        let Ok(mut guard) = (unsafe { (*cell).inner.try_borrow_mut() }) else {
            return;
        };
        guard
            .as_mut()
            .is_some_and(|inner| inner.app.perform_edit_action(action))
    };
    if handled {
        // SAFETY: `view` is strongly retained and `cell.inner` borrow has ended.
        unsafe { step_view_retained(&view, Event::Wake) };
    }
}

pub(super) unsafe fn query_text_session<R>(
    view: &Retained<AnyObject>,
    id: SessionId,
    f: impl FnOnce(&ActiveSession) -> R,
) -> Option<R> {
    // SAFETY: `view` is a strongly retained live `RuneView` on the main thread.
    let cell = unsafe { cell_ptr(&**view) };
    if cell.is_null() {
        return None;
    }
    // SAFETY: `cell` stays alive while `view` is retained on the main thread.
    let guard = unsafe { (*cell).inner.try_borrow().ok()? };
    let inner = guard.as_ref()?;
    inner.text_sessions.active_for(id).map(f)
}

pub(super) unsafe fn mutate_text_session(
    view: &Retained<AnyObject>,
    id: SessionId,
    f: impl FnOnce(&mut TextDoc) -> Vec<KeyboardEdit>,
) {
    // SAFETY: `view` is a strongly retained live `RuneView` on the main thread.
    let cell = unsafe { cell_ptr(&**view) };
    if cell.is_null() {
        return;
    }
    let mut pending_ui = selection::PendingSelectionUi::default();
    let (needs_wake, reload_traits) = {
        // SAFETY: `cell` stays alive while `view` is retained on the main thread.
        let Ok(mut guard) = (unsafe { (*cell).inner.try_borrow_mut() }) else {
            return;
        };
        let Some(inner) = guard.as_mut() else {
            return;
        };
        let Some(outcome) = inner.text_sessions.mutate(id, f) else {
            return;
        };
        let has_edits = !outcome.edits.is_empty();
        if has_edits {
            selection::hide_edit_menu(inner, &mut pending_ui);
        }
        for edit in outcome.edits {
            inner.app.queue_keyboard_edit(outcome.target.clone(), edit);
        }
        (has_edits, outcome.reload_traits)
    };
    if !pending_ui.is_empty() {
        // SAFETY: `cell` is live on the main thread and `cell.inner` borrow has ended.
        unsafe {
            selection::flush_ui(
                &(*cell).selection_host,
                &**view,
                &(*cell).slot,
                pending_ui,
                (*cell).slot.is_alive(),
            );
        }
    }
    if let Some((reload_id, traits)) = reload_traits {
        // SAFETY: `cell` is live on the main thread and `cell.inner` borrow has ended.
        unsafe {
            text_input_host::apply_effects(
                &(*cell).text_host,
                &**view,
                &(*cell).slot,
                vec![SessionEffect::ReloadTraits {
                    id: reload_id,
                    traits,
                }],
                (*cell).slot.is_alive(),
            );
        }
    }
    if needs_wake {
        // SAFETY: `view` is strongly retained on the main thread and `cell.inner` borrow has ended.
        unsafe { step_view_retained(view, Event::Wake) };
    }
}

pub(super) unsafe fn handle_text_resigned(view: &Retained<AnyObject>, id: SessionId) {
    // SAFETY: `view` is a strongly retained live `RuneView` on the main thread.
    let cell = unsafe { cell_ptr(&**view) };
    if cell.is_null() {
        return;
    }
    let closed = {
        // SAFETY: `cell` stays alive while `view` is retained on the main thread.
        let Ok(mut guard) = (unsafe { (*cell).inner.try_borrow_mut() }) else {
            return;
        };
        let Some(inner) = guard.as_mut() else {
            return;
        };
        let Some(target) = inner.text_sessions.on_resigned(id) else {
            return;
        };
        inner.app.queue_keyboard_closed(target);
        true
    };
    if closed {
        // SAFETY: `view` is strongly retained on the main thread and `cell.inner` borrow has ended.
        unsafe { step_view_retained(view, Event::Wake) };
    }
}

/// Allocates and initializes a retained `RuneView` (`UIView` subclass) hosting `app`.
pub(super) fn create_rune_view(mut app: Box<dyn IosApp>, frame: CGRect) -> Retained<AnyObject> {
    let cls = uiview::rune_view_class();
    // SAFETY: `RuneView` inherits `UIView`'s `initWithFrame:` initializer, which returns a +1
    // owned instance.
    let view: Retained<AnyObject> = unsafe {
        let allocated: *mut AnyObject = msg_send![cls, alloc];
        let raw: *mut AnyObject = msg_send![allocated, initWithFrame: frame];
        Retained::from_raw(raw)
            .unwrap_or_else(|| panic!("rune: [RuneView initWithFrame:] returned nil"))
    };
    let slot = WakeSlot::new(&view);
    let wake_slot = Arc::clone(&slot);
    let waker: Waker = Arc::new(move || {
        if !wake_slot.is_alive() {
            return;
        }
        let slot = Arc::clone(&wake_slot);
        main_queue::on_main(move || {
            if let Some(view) = slot.upgrade() {
                // SAFETY: running on main queue with a strongly retained live `RuneView`.
                unsafe { step_view_retained(&view, Event::Wake) };
            }
        });
    });
    app.connect_waker(waker.clone());
    // SAFETY: main-thread UIKit setup on the freshly created `RuneView`.
    let mut observers = unsafe { lifecycle::register_observers(Arc::clone(&slot)) };
    let net_slot = Arc::clone(&slot);
    let network_monitor = crate::platform::network::apple::AppleNetworkWatch::new(Arc::new(move |status| {
        if !net_slot.is_alive() {
            return;
        }
        let slot = Arc::clone(&net_slot);
        main_queue::on_main(move || {
            if let Some(view) = slot.upgrade() {
                // SAFETY: running on main queue with a strongly retained live `RuneView`.
                unsafe { step_view_retained(&view, Event::NetworkStatusChanged(status)) };
            }
        });
    }));
    // SAFETY: main-thread UIKit setup; returned observer tokens are removed on teardown.
    observers.extend(unsafe { keyboard::register_observers(Arc::clone(&slot)) });
    #[cfg(feature = "accessibility")]
    let a11y = {
        // SAFETY: main-thread notification observer setup for VoiceOver / Switch Control.
        observers.extend(unsafe { accessibility::register_a11y_observers(Arc::clone(&slot)) });
        let mut host = IosAccessibilityHost::new(waker.clone());
        if accessibility::is_assistive_running() {
            host.activate();
        }
        host
    };
    // SAFETY: main-thread UIKit setup attaching the status-bar sentinel to the live `RuneView`.
    let scroll_top = unsafe {
        top::ScrollToTopSentinel::attach(&*view, Arc::clone(&slot), frame.size.width as f32)
    };
    // SAFETY: main-thread UIKit setup attaching `UIHoverGestureRecognizer` and
    // `UIPointerInteraction` (iPadOS 13.4+) when available on the running OS.
    let pointer_host = unsafe { pointer::PointerHost::attach(&*view, Arc::clone(&slot)) };
    // SAFETY: main-thread UIKit setup attaching `UIContextMenuInteraction` (iOS 13+).
    let context_menu_host =
        unsafe { context_menu::ContextMenuHost::attach(&*view, Arc::clone(&slot)) };
    // SAFETY: main-thread UIKit setup attaching `UIDragInteraction` and `UIDropInteraction`
    // when available on the running OS.
    let drag_drop_host = unsafe { drag_drop::DragDropHost::attach(&*view, Arc::clone(&slot)) };
    // SAFETY: main-thread UIKit setup attaching `UILargeContentViewerInteraction` (iOS 13+)
    // when available on the running OS.
    let large_content_host =
        unsafe { large_content::LargeContentHost::attach(&*view, Arc::clone(&slot)) };
    let native_views = {
        let nv = crate::native_view::ios::NativeViews::default();
        let wake_nv = waker.clone();
        nv.set_wake(std::rc::Rc::new(move || wake_nv()));
        nv
    };
    let initial_chrome = app.current_system_chrome().to_packed_u16();
    let inspect = inspect::IosInspectController::from_launch(app.take_inspect_socket(), &waker);
    let cell = Box::into_raw(Box::new(ViewCell {
        slot,
        pump: EventPump::new(),
        system_chrome: std::sync::atomic::AtomicU16::new(initial_chrome),
        inner: RefCell::new(Some(ViewInner {
            state: State::default(),
            app,
            #[cfg(feature = "accessibility")]
            a11y,
            waker,
            display_link: DisplayLink::default(),
            pacer: TargetPacer::default(),
            haptics: HapticEngine::default(),
            native_views,
            observers,
            network_monitor,
            scroll_top,
            active_picker: None,
            security_scopes: SecurityScopeTracker::default(),
            text_sessions: SessionManager::default(),
            field_touch: FieldTouchState::default(),
            edit_menu: EditMenuState::default(),
            undo_gestures: UndoGestureState::default(),
            inspect,
        })),
        text_host: RefCell::new(TextInputHost::default()),
        selection_host: RefCell::new(selection::SelectionUiHost::default()),
        pointer_host: RefCell::new(pointer_host),
        context_menu_host: RefCell::new(context_menu_host),
        drag_drop_host: RefCell::new(drag_drop_host),
        large_content_host: RefCell::new(large_content_host),
    }));
    // SAFETY: `view` is the freshly initialized `RuneView`; `set_cell_ptr` writes `_runeState`
    // through `Ivar::load_ptr` without forming `&mut AnyObject` while `WakeSlot` and observers
    // already alias `view`.
    unsafe {
        set_cell_ptr(&view, cell);
        let _: () = msg_send![&*view, setMultipleTouchEnabled: true];
        let _: () = msg_send![&*view, setOpaque: true];
    }
    view
}

/// Creates a retained `RuneView` (`UIView *`) hosting `spec` for embedding inside a UIKit view
/// hierarchy or SwiftUI `UIViewRepresentable`.
///
/// Must be called on the main thread. Returns an owned `UIView *` (+1 retain count); bridge to
/// Swift with `Unmanaged<UIView>.fromOpaque(ptr).takeRetainedValue()` or release with
/// `rune_ios_view_destroy`.
pub fn view<S: 'static>(spec: AppSpec<S>) -> *mut c_void {
    view_app(App::new(spec))
}

/// Like [`view`], taking a configured [`App`] (with compositor, color scheme, or `AppHandle`).
pub fn view_app<S: 'static>(app: App<S>) -> *mut c_void {
    assert!(
        MainThreadMarker::new().is_some(),
        "rune::ios::view must be called on the UIKit main thread"
    );
    let frame = CGRect {
        origin: CGPoint { x: 0.0, y: 0.0 },
        size: CGSize {
            width: 0.0,
            height: 0.0,
        },
    };
    let view = create_rune_view(BoxedApp::new(app), frame);
    Retained::into_raw(view).cast::<c_void>()
}

/// Dispatches an asynchronous wake to a `RuneView` pointer from any thread.
pub(super) unsafe fn dispatch_wake(view: *mut c_void) {
    if view.is_null() {
        return;
    }
    // SAFETY: caller guarantees `view` is a live `RuneView *` for the duration of this FFI call.
    // Reading `_runeState` and cloning `Arc<WakeSlot>` is read-only and thread-safe while `view`
    // is live; `WakeSlot` pairs an atomic lifecycle gate with a zeroing Objective-C weak pointer
    // so queued wakes arriving during or after destruction/deallocation are safely dropped.
    let cell = unsafe { cell_ptr(&*view.cast::<AnyObject>()) };
    if cell.is_null() {
        return;
    }
    // SAFETY: `cell` stays live for the duration of this call, and `slot` is an immutable `Arc`.
    // Raw place projection avoids materializing `&ViewCell` across threads while the UIKit main
    // thread may hold mutable `RefCell` borrows on sibling fields.
    let slot = unsafe { Arc::clone(&*(&raw const (*cell).slot)) };
    if !slot.is_alive() {
        return;
    }
    main_queue::on_main(move || {
        if let Some(view) = slot.upgrade() {
            // SAFETY: running on main queue with a strongly retained live `RuneView`.
            unsafe { step_view_retained(&view, Event::Wake) };
        }
    });
}

/// Pauses frame rendering on a `RuneView` (must be called on the main thread).
pub(super) unsafe fn dispatch_pause(view: *mut c_void) {
    if view.is_null() || MainThreadMarker::new().is_none() {
        return;
    }
    // SAFETY: main-thread call on a live `RuneView`.
    unsafe { step::step_view(view.cast::<AnyObject>(), Event::Backgrounded) };
}

/// Resumes frame rendering on a `RuneView` (must be called on the main thread).
pub(super) unsafe fn dispatch_resume(view: *mut c_void) {
    if view.is_null() || MainThreadMarker::new().is_none() {
        return;
    }
    // SAFETY: main-thread call on a live `RuneView`.
    unsafe { step::step_view(view.cast::<AnyObject>(), Event::Foregrounded) };
}

/// Forwards foldable display features (in logical points, window coordinates) into
/// `Cx::display_features()` for `view`, waking a frame when changed. Must be called on the UIKit
/// main thread. Current iOS devices report an empty list by default; hosts can call this helper
/// to supply features in tests or once Apple ships foldable hardware APIs.
///
/// # Safety
/// `view` must be null or a live `RuneView *` returned by [`view`] / [`view_app`] on the main thread.
pub unsafe fn set_display_features(view: *mut c_void, features: &[crate::DisplayFeature]) {
    if view.is_null() || MainThreadMarker::new().is_none() {
        return;
    }
    // SAFETY: main-thread call on a live `RuneView`.
    unsafe {
        step::step_view(
            view.cast::<AnyObject>(),
            Event::DisplayFeaturesChanged(features.to_vec()),
        );
    }
}

/// Forwards a bottom software-keyboard overlap inset in points into `Cx::keyboard_inset()`.
pub(super) unsafe fn dispatch_keyboard_inset(view: *mut c_void, points: f32) {
    if view.is_null() || MainThreadMarker::new().is_none() {
        return;
    }
    // SAFETY: main-thread call on a live `RuneView`.
    unsafe { step::step_view(view.cast::<AnyObject>(), Event::KeyboardInsetChanged(points)) };
}

/// Forwards a memory warning into a `RuneView` (must be called on the main thread).
pub(super) unsafe fn dispatch_memory_warning(view: *mut c_void) {
    if view.is_null() || MainThreadMarker::new().is_none() {
        return;
    }
    // SAFETY: main-thread call on a live `RuneView`.
    unsafe { step::step_view(view.cast::<AnyObject>(), Event::MemoryWarning) };
}

/// Triggers a status-bar-style scroll-to-top on a `RuneView` (must be called on the main thread).
pub(super) unsafe fn dispatch_scroll_to_top(view: *mut c_void) {
    if view.is_null() || MainThreadMarker::new().is_none() {
        return;
    }
    // SAFETY: main-thread call on a live `RuneView`.
    unsafe { step::step_view(view.cast::<AnyObject>(), Event::ScrollToTop) };
}

/// Reads the current [`crate::SystemChrome`] stored on a live `RuneView`.
pub(super) unsafe fn read_view_system_chrome(view: &AnyObject) -> crate::SystemChrome {
    // SAFETY: caller guarantees `view` is a live `RuneView` on the main thread.
    let cell = unsafe { cell_ptr(view) };
    if cell.is_null() {
        return crate::SystemChrome::default();
    }
    // SAFETY: `system_chrome` is an immutable-address atomic on the live `ViewCell`.
    let packed = unsafe { (*(&raw const (*cell).system_chrome)).load(std::sync::atomic::Ordering::Acquire) };
    crate::SystemChrome::from_packed_u16(packed)
}

/// Reads the current [`crate::SystemChrome`] for C FFI callers on the main thread.
pub(super) unsafe fn read_system_chrome(view: *mut c_void) -> crate::SystemChrome {
    if view.is_null() || MainThreadMarker::new().is_none() {
        return crate::SystemChrome::default();
    }
    // SAFETY: caller guarantees `view` is a live `RuneView *` on the main thread.
    unsafe { read_view_system_chrome(&*view.cast::<AnyObject>()) }
}

/// Tears down and releases a retained `RuneView *` returned by [`view`] / [`view_app`].
pub(super) unsafe fn destroy_view(view: *mut c_void) {
    if view.is_null() {
        return;
    }
    let on_main = MainThreadMarker::new().is_some();
    debug_assert!(on_main, "rune_ios_view_destroy must be called on the main thread");
    if !can_destroy_view_on_current_thread(true, on_main) {
        return;
    }
    // SAFETY: caller transfers ownership of the +1 retained `RuneView *` on the verified main
    // thread. Holding the `Retained` across `step_view_retained` guarantees `view` stays alive
    // until `Destroy` (or its deferral) returns, then releases the caller's +1 reference.
    let Some(view) = (unsafe { Retained::from_raw(view.cast::<AnyObject>()) }) else {
        return;
    };
    // SAFETY: `view` is a strongly retained live `RuneView` on the main thread.
    unsafe { step_view_retained(&view, Event::Destroy) };
}

#[cfg(feature = "accessibility")]
pub(super) unsafe fn with_inner_mut<R>(
    view: *mut AnyObject,
    f: impl FnOnce(&AnyObject, &Arc<WakeSlot>, &mut ViewInner) -> R,
) -> Option<R> {
    if view.is_null() {
        return None;
    }
    // SAFETY: caller guarantees `view` is a live `RuneView` on the main thread.
    let cell = unsafe { cell_ptr(&*view) };
    if cell.is_null() {
        return None;
    }
    // SAFETY: `cell` lives until `dealloc_view` on the main thread.
    let cell_ref = unsafe { &*cell };
    if !cell_ref.slot.is_alive() {
        return None;
    }
    let mut guard = cell_ref.inner.try_borrow_mut().ok()?;
    let inner = guard.as_mut()?;
    // SAFETY: `view` is a live `RuneView` on the main thread.
    Some(f(unsafe { &*view }, &cell_ref.slot, inner))
}
