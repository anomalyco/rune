//! `RuneView` (`UIView` subclass backed by `CAMetalLayer` and paced by `CADisplayLink`).

#![allow(unsafe_code)]

use std::cell::RefCell;
use std::ffi::c_void;
use std::ptr;
use std::sync::Arc;

use rune_objc::foundation::NSThread;
use rune_objc::{AnyObject, CGRect, Retained, YES, ivar_ptr_mut, msg_send};

use crate::app::{App, AppSpec};
use crate::platform::main_queue;
use crate::runtime::{KeyboardEdit, Waker};

#[cfg(feature = "accessibility")]
use super::accessibility::{self, IosAccessibilityHost};
use super::display_link::{DisplayLink, WakeSlot};
use super::driver::{BoxedApp, IosApp};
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
use super::wake_timer::DispatchWakeTimer;

mod bg_task;
mod bridge;
mod context_menu;
mod drag_drop;
mod inspect;
mod keyboard_dismiss;
mod large_content;
mod lifecycle;
mod lookup;
mod modals;
mod pointer;
mod scale;
#[cfg(test)]
mod scale_tests;
mod selection;
mod share;
mod step;
mod tint;
mod top;
mod trackpad;
mod uiview;

#[cfg(feature = "accessibility")]
pub(super) use bridge::active_first_responder_text_input;
pub(super) use bridge::{
    deliver_ios_drop, dispatch_drop_enter, dispatch_drop_leave, dispatch_drop_move,
    dispatch_edit_action, dispatch_finish_drag_out, dispatch_large_content_activate,
    dispatch_responder_paste, dispatch_system_context_menu_action, query_begin_drag_out,
    query_can_perform, query_has_drop_targets, query_large_content_item, query_pointer_target,
    query_system_context_menu, query_wants_system_paste_shortcut,
};
pub(super) use selection::{
    handle_edit_menu_dismissed, handle_edit_menu_pick, handle_edit_menu_popup_pick,
    handle_floating_cursor_begin, handle_floating_cursor_end, handle_floating_cursor_update,
    handle_motion_ended, handle_shake_choice,
};
use modals::ActiveModalPicker;
pub(super) use modals::deliver_file_dialog_answer;
#[cfg(feature = "pay")]
pub(super) use modals::deliver_payment_answer;
pub(super) use step::step_view_retained;

#[link(name = "UIKit", kind = "framework")]
unsafe extern "C" {}

pub(super) struct ViewInner {
    pub(super) state: State,
    pub(super) app: Box<dyn IosApp>,
    #[cfg(feature = "accessibility")]
    pub(super) a11y: IosAccessibilityHost,
    waker: Waker,
    display_link: DisplayLink,
    wake_timer: Option<DispatchWakeTimer>,
    bg_task: bg_task::BackgroundTaskHolder,
    pacer: TargetPacer,
    haptics: HapticEngine,
    pub(super) native_views: crate::native_view::ios::NativeViews,
    observers: Vec<Retained<AnyObject>>,
    screenshot_observer: Option<Retained<AnyObject>>,
    network_monitor: Option<crate::platform::network::apple::AppleNetworkWatch>,
    scroll_top: top::ScrollToTopSentinel,
    active_picker: Option<ActiveModalPicker>,
    #[cfg(feature = "pay")]
    active_payment: Option<super::pay::ActivePayment>,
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
    memory_warning_coalesced: std::sync::atomic::AtomicBool,
    inner: RefCell<Option<ViewInner>>,
    text_host: RefCell<TextInputHost>,
    selection_host: RefCell<selection::SelectionUiHost>,
    pointer_host: RefCell<pointer::PointerHost>,
    trackpad_host: RefCell<trackpad::TrackpadHost>,
    keyboard_dismiss_host: RefCell<keyboard_dismiss::KeyboardDismissHost>,
    context_menu_host: RefCell<context_menu::ContextMenuHost>,
    drag_drop_host: RefCell<drag_drop::DragDropHost>,
    large_content_host: RefCell<large_content::LargeContentHost>,
    empty_input_view: RefCell<Option<Retained<AnyObject>>>,
}

const STATE_IVAR: &std::ffi::CStr = c"_runeState";

unsafe fn cell_ptr(view: &AnyObject) -> *mut ViewCell {
    // SAFETY: `_runeState` was registered as `*mut c_void` on `RuneView`.
    let Some(slot) =
        (unsafe { ivar_ptr_mut::<*mut c_void>(ptr::from_ref(view).cast_mut(), STATE_IVAR) })
    else {
        return ptr::null_mut();
    };
    // SAFETY: `slot` points to the initialized `*mut c_void` ivar.
    unsafe { slot.read() }.cast::<ViewCell>()
}

unsafe fn set_cell_ptr(view: &AnyObject, value: *mut ViewCell) {
    // SAFETY: `_runeState` was registered as `*mut c_void` on `RuneView`.
    if let Some(slot) =
        unsafe { ivar_ptr_mut::<*mut c_void>(ptr::from_ref(view).cast_mut(), STATE_IVAR) }
    {
        // SAFETY: `slot` writes directly to the ivar slot without forming `&mut AnyObject`.
        unsafe { slot.write(value.cast::<c_void>()) };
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
    unsafe { Retained::retain_raw(view) }
}

pub(super) unsafe fn query_writing_tools_enabled(view: &Retained<AnyObject>) -> bool {
    // SAFETY: `view` is a strongly retained live `RuneView` on the main thread.
    let cell = unsafe { cell_ptr(&**view) };
    if cell.is_null() {
        return false;
    }
    // SAFETY: `cell` stays alive while `view` is retained on the main thread.
    let Ok(guard) = (unsafe { (*cell).inner.try_borrow() }) else {
        return false;
    };
    guard.as_ref().is_some_and(|inner| {
        inner.text_sessions.active().is_some_and(|s| {
            s.traits.writing_tools_enabled()
                && s.doc.kind() == crate::platform::ios::text::doc::DocKind::PlainField
        })
    })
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
    let session = inner.text_sessions.active_for(id)?;
    if session.needs_layout_rebind() {
        inner.app.rebind_text_session(&inner.text_sessions, id);
    }
    Some(f(session))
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
    let (needs_wake, notify_document_changed, reload_traits, stale_wt_rev) = {
        // SAFETY: `cell` stays alive while `view` is retained on the main thread.
        let Ok(mut guard) = (unsafe { (*cell).inner.try_borrow_mut() }) else {
            return;
        };
        let Some(inner) = guard.as_mut() else {
            return;
        };
        let prev_rev = inner
            .text_sessions
            .active_for(id)
            .map(|s| s.doc.text_revision());
        let Some(outcome) = inner.text_sessions.mutate(id, f) else {
            return;
        };
        let next_rev = inner
            .text_sessions
            .active_for(id)
            .map(|s| s.doc.text_revision());
        let has_edits = !outcome.edits.is_empty();
        if has_edits {
            selection::hide_edit_menu(inner, &mut pending_ui);
        }
        for edit in outcome.edits {
            inner.app.queue_keyboard_edit(outcome.target.clone(), edit);
        }
        (
            has_edits,
            outcome.notify_document_changed,
            outcome.reload_traits,
            (prev_rev != next_rev).then_some(next_rev),
        )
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
    if notify_document_changed || reload_traits.is_some() {
        let mut effects = Vec::with_capacity(2);
        if notify_document_changed {
            effects.push(SessionEffect::NotifyDocumentChanged { id });
        }
        if let Some((reload_id, traits)) = reload_traits {
            effects.push(SessionEffect::ReloadTraits {
                id: reload_id,
                traits,
            });
        }
        // SAFETY: `cell` is live on the main thread and `cell.inner` borrow has ended.
        unsafe {
            text_input_host::apply_effects(
                &(*cell).text_host,
                &**view,
                &(*cell).slot,
                effects,
                (*cell).slot.is_alive(),
            );
        }
    }
    if let Some(rev) = stale_wt_rev {
        // SAFETY: `cell` is live on the main thread and `cell.inner` borrow has ended.
        unsafe {
            text_input_host::invalidate_stale_writing_tools(&(*cell).text_host, id, rev);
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
        Retained::from_retained(raw)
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
    let mut screenshot_observer = None;
    if app.has_on_screenshot() {
        // SAFETY: main-thread UIKit setup; removed on hide and teardown.
        unsafe { lifecycle::sync_screenshot_observer(&mut screenshot_observer, &slot, true) };
    }
    let net_slot = Arc::clone(&slot);
    let net_last = std::sync::Mutex::new(Option::<crate::NetworkStatus>::None);
    let network_monitor = crate::platform::network::apple::AppleNetworkWatch::new(Arc::new(move |status| {
        if !net_slot.is_alive() {
            return;
        }
        let clean = status.sanitized();
        let same_status = {
            let mut guard = net_last.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let same = *guard == Some(clean);
            *guard = Some(clean);
            same
        };
        let event = if same_status {
            Event::NetworkPathChanged
        } else {
            Event::NetworkStatusChanged(clean)
        };
        let slot = Arc::clone(&net_slot);
        main_queue::on_main(move || {
            if let Some(view) = slot.upgrade() {
                // SAFETY: running on main queue with a strongly retained live `RuneView`.
                unsafe { step_view_retained(&view, event) };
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
    // SAFETY: main-thread UIKit setup attaching indirect-only trackpad scroll, pinch, and
    // rotation recognizers (iPhone Mirroring / iPadOS) when supported on the running OS.
    let trackpad_host = unsafe { trackpad::TrackpadHost::attach(&*view, Arc::clone(&slot)) };
    // SAFETY: main-thread UIKit setup attaching the public-API `UIScrollView` interactive
    // keyboard-dismiss pan recognizer to the live `RuneView`.
    let keyboard_dismiss_host =
        unsafe { keyboard_dismiss::KeyboardDismissHost::attach(&view, Arc::clone(&slot), frame) };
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
    let inspect = inspect::IosInspectController::from_launch(app.as_mut(), &waker);
    let state = State::for_ios_view(bg_task::has_audio_background_mode());
    let cell = Box::into_raw(Box::new(ViewCell {
        slot,
        pump: EventPump::new(),
        system_chrome: std::sync::atomic::AtomicU16::new(initial_chrome),
        memory_warning_coalesced: std::sync::atomic::AtomicBool::new(false),
        inner: RefCell::new(Some(ViewInner {
            state,
            app,
            #[cfg(feature = "accessibility")]
            a11y,
            waker,
            display_link: DisplayLink::default(),
            wake_timer: None,
            bg_task: bg_task::BackgroundTaskHolder::default(),
            pacer: TargetPacer::default(),
            haptics: HapticEngine::default(),
            native_views,
            observers,
            screenshot_observer,
            network_monitor,
            scroll_top,
            active_picker: None,
            #[cfg(feature = "pay")]
            active_payment: None,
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
        trackpad_host: RefCell::new(trackpad_host),
        keyboard_dismiss_host: RefCell::new(keyboard_dismiss_host),
        context_menu_host: RefCell::new(context_menu_host),
        drag_drop_host: RefCell::new(drag_drop_host),
        large_content_host: RefCell::new(large_content_host),
        empty_input_view: RefCell::new(None),
    }));
    // SAFETY: `view` is the freshly initialized `RuneView`; `set_cell_ptr` writes `_runeState`
    // through `Ivar::load_ptr` without forming `&mut AnyObject` while `WakeSlot` and observers
    // already alias `view`.
    unsafe {
        set_cell_ptr(&view, cell);
        let _: () = msg_send![&*view, setMultipleTouchEnabled: YES];
        let _: () = msg_send![&*view, setOpaque: YES];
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
        NSThread::is_main_thread(),
        "rune::ios::view must be called on the UIKit main thread"
    );
    let frame = CGRect::default();
    let mut incoming = None;
    let prepared = crate::platform::target_hooks::PreparedIosApp::from_app(app, &mut |sinks| {
        incoming = Some(crate::open_url::incoming::listen_mobile(sinks));
    });
    let view = create_rune_view(BoxedApp::new(prepared, incoming.unwrap_or_default()), frame);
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
    if view.is_null() || !NSThread::is_main_thread() {
        return;
    }
    // SAFETY: main-thread call on a live `RuneView`.
    unsafe { step::step_view(view.cast::<AnyObject>(), Event::HostPaused) };
}

/// Resumes frame rendering on a `RuneView` (must be called on the main thread).
pub(super) unsafe fn dispatch_resume(view: *mut c_void) {
    if view.is_null() || !NSThread::is_main_thread() {
        return;
    }
    // SAFETY: main-thread call on a live `RuneView`.
    unsafe { step::step_view(view.cast::<AnyObject>(), Event::HostResumed) };
}

/// Forwards foldable display features (in logical points, window coordinates) into
/// `Cx::display_features()` for `view`, waking a frame when changed. Must be called on the UIKit
/// main thread. Current iOS devices report an empty list by default; hosts can call this helper
/// to supply features in tests or once Apple ships foldable hardware APIs.
///
/// # Safety
/// `view` must be null or a live `RuneView *` returned by [`view`] / [`view_app`] on the main thread.
pub unsafe fn set_display_features(view: *mut c_void, features: &[crate::DisplayFeature]) {
    if view.is_null() || !NSThread::is_main_thread() {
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
    if view.is_null() || !NSThread::is_main_thread() {
        return;
    }
    // SAFETY: main-thread call on a live `RuneView`.
    unsafe { step::step_view(view.cast::<AnyObject>(), Event::KeyboardInsetChanged(points)) };
}

/// Dispatches [`Event::MemoryWarning`] at most once per main-queue turn for `view`, coalescing
/// `UIApplicationDidReceiveMemoryWarningNotification` and `UIViewController.didReceiveMemoryWarning`.
///
/// # Safety
/// Caller must run on UIKit's main thread and pass a live `RuneView`.
pub(super) unsafe fn dispatch_memory_warning_once(view: &AnyObject) {
    // SAFETY: caller guarantees `view` is a live `RuneView` on the main thread.
    let Some(keep_alive) = (unsafe { retain_live_view(ptr::from_ref(view).cast_mut()) }) else {
        return;
    };
    // SAFETY: `keep_alive` is a strongly retained, initialized `RuneView` on the main thread.
    let cell = unsafe { cell_ptr(&*keep_alive) };
    if cell.is_null() {
        return;
    }
    // SAFETY: `cell` stays live while `keep_alive` is retained, and `slot` is an immutable `Arc`.
    let slot = unsafe { Arc::clone(&*(&raw const (*cell).slot)) };
    if !slot.is_alive() {
        return;
    }
    // SAFETY: `memory_warning_coalesced` is an immutable-address atomic on the live `ViewCell`.
    if unsafe {
        (*(&raw const (*cell).memory_warning_coalesced))
            .swap(true, std::sync::atomic::Ordering::AcqRel)
    } {
        return;
    }
    // `main_queue::on_main` always calls `dispatch_async_f`, so the reset runs on a subsequent
    // main-queue turn even when scheduled from the main thread.
    main_queue::on_main(move || {
        if let Some(view) = slot.upgrade() {
            // SAFETY: main-queue execution with a strongly retained live `RuneView`.
            let cell = unsafe { cell_ptr(&*view) };
            if !cell.is_null() {
                // SAFETY: `memory_warning_coalesced` is an immutable-address atomic on `ViewCell`.
                unsafe {
                    (*(&raw const (*cell).memory_warning_coalesced))
                        .store(false, std::sync::atomic::Ordering::Release);
                }
            }
        }
    });
    // SAFETY: `keep_alive` is a strongly retained live `RuneView` on the main thread.
    unsafe { step_view_retained(&keep_alive, Event::MemoryWarning) };
}

/// Forwards a memory warning into a `RuneView` (must be called on the main thread).
pub(super) unsafe fn dispatch_memory_warning(view: *mut c_void) {
    if view.is_null() || !NSThread::is_main_thread() {
        return;
    }
    // SAFETY: main-thread call on a live `RuneView`.
    unsafe { dispatch_memory_warning_once(&*view.cast::<AnyObject>()) };
}

/// Triggers a status-bar-style scroll-to-top on a `RuneView` (must be called on the main thread).
pub(super) unsafe fn dispatch_scroll_to_top(view: *mut c_void) {
    if view.is_null() || !NSThread::is_main_thread() {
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
    if view.is_null() || !NSThread::is_main_thread() {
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
    let on_main = NSThread::is_main_thread();
    debug_assert!(on_main, "rune_ios_view_destroy must be called on the main thread");
    if !can_destroy_view_on_current_thread(true, on_main) {
        return;
    }
    // SAFETY: caller transfers ownership of the +1 retained `RuneView *` on the verified main
    // thread. Holding the `Retained` across `step_view_retained` guarantees `view` stays alive
    // until `Destroy` (or its deferral) returns, then releases the caller's +1 reference.
    let Some(view) = (unsafe { Retained::from_retained(view.cast::<AnyObject>()) }) else {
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
