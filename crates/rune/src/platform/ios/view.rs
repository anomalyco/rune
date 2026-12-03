//! `RuneView` (`UIView` subclass backed by `CAMetalLayer` and paced by `CADisplayLink`).

#![allow(unsafe_code)]

use std::cell::RefCell;
use std::collections::VecDeque;
use std::ffi::c_void;
use std::ptr;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use objc2::encode::{Encode, Encoding};
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Bool, ClassBuilder, Sel};
use objc2::{MainThreadMarker, msg_send, sel};
use objc2_core_foundation::{CGFloat, CGPoint, CGRect, CGSize};

use crate::app::App;
use crate::file_dialog::DialogOutcome;
use crate::machine::Attempt;
use crate::platform::main_queue;
use crate::runtime::{KeyboardEdit, Waker};
use crate::tooling::AppSpec;

#[cfg(feature = "accessibility")]
use super::accessibility::{self, IosAccessibilityHost, PendingNotification};
use super::display_link::{DisplayLink, WakeSlot};
use super::driver::{BoxedApp, IosApp};
use super::edit_actions::{self, EditAction};
use super::edit_menu::EditMenuState;
use super::field_touch::FieldTouchState;
use super::files::{self, ActivePicker, SecurityScopedGuard};
use super::haptics::HapticEngine;
use super::insets;
use super::keyboard;
use super::lifecycle::EventPump;
use super::links;
use super::machine::{self, Effect, Event, State};
use super::pacing::{self, TargetPacer};
use super::picker::{IosPickRequest, SecurityScopeTracker};
use super::presses;
use super::text::doc::TextDoc;
use super::text::input::{self as text_input_host, TextInputHost};
use super::text::session::{ActiveSession, SessionEffect, SessionId, SessionManager};
use super::text::undo::{self, UndoGestureState};
use super::touch;

mod lifecycle;
mod selection;
mod tint;
mod top;

pub(super) use selection::{
    handle_edit_menu_dismissed, handle_edit_menu_pick, handle_floating_cursor_begin,
    handle_floating_cursor_end, handle_floating_cursor_update, handle_motion_ended,
    handle_shake_choice,
};

#[link(name = "UIKit", kind = "framework")]
unsafe extern "C" {}

/// ABI-compatible layout for UIKit's `UIEdgeInsets`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct UiEdgeInsets {
    top: CGFloat,
    left: CGFloat,
    bottom: CGFloat,
    right: CGFloat,
}

// SAFETY: matches UIKit's `UIEdgeInsets` struct encoding (`{UIEdgeInsets=dddd}` on 64-bit,
// `{UIEdgeInsets=ffff}` on 32-bit).
unsafe impl Encode for UiEdgeInsets {
    const ENCODING: Encoding = Encoding::Struct(
        "UIEdgeInsets",
        &[CGFloat::ENCODING, CGFloat::ENCODING, CGFloat::ENCODING, CGFloat::ENCODING],
    );
}

pub(super) struct ViewInner {
    pub(super) state: State,
    pub(super) app: Box<dyn IosApp>,
    #[cfg(feature = "accessibility")]
    pub(super) a11y: IosAccessibilityHost,
    waker: Waker,
    display_link: DisplayLink,
    pacer: TargetPacer,
    haptics: HapticEngine,
    observers: Vec<Retained<AnyObject>>,
    scroll_top: top::ScrollToTopSentinel,
    active_picker: Option<ActivePicker>,
    security_scopes: SecurityScopeTracker<SecurityScopedGuard>,
    pub(super) text_sessions: SessionManager,
    pub(super) field_touch: FieldTouchState,
    pub(super) edit_menu: EditMenuState,
    pub(super) undo_gestures: UndoGestureState,
}

struct ViewCell {
    slot: Arc<WakeSlot>,
    pump: EventPump,
    inner: RefCell<Option<ViewInner>>,
    text_host: RefCell<TextInputHost>,
    selection_host: RefCell<selection::SelectionUiHost>,
}

const STATE_IVAR: &std::ffi::CStr = c"_runeState";

fn rune_view_class() -> &'static AnyClass {
    static CLASS: OnceLock<&'static AnyClass> = OnceLock::new();
    CLASS.get_or_init(|| {
        let Some(superclass) = AnyClass::get(c"UIView") else {
            panic!("rune: UIKit UIView class unavailable on iOS");
        };
        let Some(mut builder) = ClassBuilder::new(c"RuneView", superclass) else {
            return AnyClass::get(c"RuneView").unwrap_or(superclass);
        };
        builder.add_ivar::<*mut c_void>(STATE_IVAR);
        // SAFETY: all method encodings and signatures match UIKit's `UIView` / `UIResponder`
        // Objective-C ABI contracts.
        unsafe {
            builder.add_class_method(
                sel!(layerClass),
                layer_class as extern "C" fn(*const AnyClass, Sel) -> *const AnyClass,
            );
            builder.add_method(
                sel!(layoutSubviews),
                layout_subviews as extern "C" fn(*mut AnyObject, Sel),
            );
            builder.add_method(
                sel!(didMoveToWindow),
                did_move_to_window as extern "C" fn(*mut AnyObject, Sel),
            );
            builder.add_method(
                sel!(safeAreaInsetsDidChange),
                safe_area_insets_did_change as extern "C" fn(*mut AnyObject, Sel),
            );
            builder.add_method(
                sel!(traitCollectionDidChange:),
                trait_collection_did_change as extern "C" fn(*mut AnyObject, Sel, *mut AnyObject),
            );
            builder.add_method(
                sel!(tintColorDidChange),
                tint::tint_color_did_change as extern "C" fn(*mut AnyObject, Sel),
            );
            builder.add_method(
                sel!(touchesBegan:withEvent:),
                touches_began as extern "C" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject),
            );
            builder.add_method(
                sel!(touchesMoved:withEvent:),
                touches_moved as extern "C" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject),
            );
            builder.add_method(
                sel!(touchesEnded:withEvent:),
                touches_ended as extern "C" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject),
            );
            builder.add_method(
                sel!(touchesCancelled:withEvent:),
                touches_cancelled
                    as extern "C" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject),
            );
            presses::register_methods(&mut builder);
            edit_actions::register_methods(&mut builder);
            undo::register_motion_methods(&mut builder);
            #[cfg(feature = "accessibility")]
            accessibility::register_view_methods(&mut builder);
            builder.add_method(
                sel!(handleOpenURL:),
                handle_open_url as extern "C" fn(*mut AnyObject, Sel, *mut AnyObject) -> Bool,
            );
            builder.add_method(sel!(dealloc), dealloc_view as extern "C" fn(*mut AnyObject, Sel));
        }
        builder.register()
    })
}

extern "C" fn layer_class(_cls: *const AnyClass, _cmd: Sel) -> *const AnyClass {
    AnyClass::get(c"CAMetalLayer").map_or(ptr::null(), |c| c as *const AnyClass)
}

unsafe fn cell_ptr(view: &AnyObject) -> *mut ViewCell {
    let Some(ivar) = view.class().instance_variable(STATE_IVAR) else {
        return ptr::null_mut();
    };
    // SAFETY: `_runeState` was registered as `*mut c_void` on `RuneView`.
    let raw: *mut c_void = unsafe { *ivar.load::<*mut c_void>(view) };
    raw.cast::<ViewCell>()
}

unsafe fn set_cell_ptr(view: &mut AnyObject, ptr: *mut ViewCell) {
    if let Some(ivar) = view.class().instance_variable(STATE_IVAR) {
        // SAFETY: `_runeState` was registered as `*mut c_void` on `RuneView`.
        unsafe { *ivar.load_mut::<*mut c_void>(view) = ptr.cast::<c_void>() };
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
    if cell.is_null() || !unsafe { (*cell).slot.can_retain() } {
        return None;
    }
    // SAFETY: `view` is a live, non-deallocating `RuneView *` on the main thread.
    unsafe { Retained::retain(view) }
}

unsafe fn read_view_geometry(view: &AnyObject) -> ((f32, f32), f32) {
    // SAFETY: `bounds` and `contentScaleFactor` are standard `UIView` properties on main thread.
    let bounds: CGRect = unsafe { msg_send![view, bounds] };
    let raw_scale: CGFloat = unsafe { msg_send![view, contentScaleFactor] };
    let mut scale = raw_scale as f32;
    if (!scale.is_finite() || scale <= 0.0)
        && let Some(screen_cls) = AnyClass::get(c"UIScreen")
    {
        // SAFETY: `UIScreen.mainScreen.scale` is a standard UIKit fallback.
        let screen: *mut AnyObject = unsafe { msg_send![screen_cls, mainScreen] };
        if !screen.is_null() {
            let screen_scale: CGFloat = unsafe { msg_send![screen, scale] };
            scale = screen_scale as f32;
        }
    }
    ((bounds.size.width as f32, bounds.size.height as f32), insets::sanitize_scale(scale))
}

unsafe fn read_view_safe_area(view: &AnyObject) -> [f32; 4] {
    // SAFETY: `safeAreaInsets` is a standard `UIView` property on iOS 11+.
    let raw: UiEdgeInsets = unsafe { msg_send![view, safeAreaInsets] };
    insets::ui_edge_insets_to_safe_area(
        raw.top as f32,
        raw.left as f32,
        raw.bottom as f32,
        raw.right as f32,
    )
}

unsafe fn read_view_dark(view: &AnyObject) -> Option<bool> {
    // SAFETY: `traitCollection.userInterfaceStyle` is standard on iOS 13+.
    let traits: *mut AnyObject = unsafe { msg_send![view, traitCollection] };
    if traits.is_null() {
        return None;
    }
    let style: isize = unsafe { msg_send![traits, userInterfaceStyle] };
    insets::user_interface_style_to_dark(style)
}

unsafe fn sync_metal_layer_metrics(view: &AnyObject, viewport: (f32, f32), scale: f32) {
    // SAFETY: `RuneView.layer` is guaranteed to be a `CAMetalLayer` via `+layerClass`.
    let layer: *mut AnyObject = unsafe { msg_send![view, layer] };
    if layer.is_null() {
        return;
    }
    let scale = insets::sanitize_scale(scale);
    let (px_w, px_h) = insets::drawable_size_px(viewport, scale);
    let drawable_size = CGSize {
        width: CGFloat::from(px_w),
        height: CGFloat::from(px_h),
    };
    // SAFETY: `contentsScale` and `drawableSize` are standard `CAMetalLayer` properties.
    unsafe {
        let _: () = msg_send![layer, setContentsScale: scale as CGFloat];
        let _: () = msg_send![layer, setDrawableSize: drawable_size];
    }
}

fn schedule_wake_after(slot: Arc<WakeSlot>, attempt: Attempt, secs: f64) {
    if !slot.is_alive() {
        return;
    }
    let delay = Duration::from_secs_f64(secs.clamp(0.0, 3600.0));
    main_queue::on_main_after(delay, move || {
        if let Some(view) = slot.upgrade() {
            // SAFETY: running on main queue with a strongly retained live `RuneView`.
            unsafe { step_view_retained(&view, Event::WakeTimer(attempt)) };
        }
    });
}

fn schedule_key_repeat(slot: Arc<WakeSlot>, attempt: Attempt, secs: f64) {
    if !slot.is_alive() {
        return;
    }
    let delay = Duration::from_secs_f64(secs.clamp(0.0, 60.0));
    main_queue::on_main_after(delay, move || {
        if let Some(view) = slot.upgrade() {
            // SAFETY: running on main queue with a strongly retained live `RuneView`.
            unsafe { step_view_retained(&view, Event::KeyRepeatTimer(attempt)) };
        }
    });
}

/// Retains `view` across the entire event so dropping the last external owner inside a callback
/// cannot invoke `dealloc_view` while `ViewCell` is borrowed.
unsafe fn step_view(view: *mut AnyObject, event: Event) {
    let Some(keep_alive) = (unsafe { retain_live_view(view) }) else {
        return;
    };
    // SAFETY: `keep_alive` is a strongly retained live `RuneView` on the main thread.
    unsafe { step_view_retained(&keep_alive, event) };
    // `keep_alive` drops here after all `ViewCell` borrows inside `step_view_retained` end.
}

/// Steps a `RuneView` that the caller already holds strongly retained on the main thread.
pub(super) unsafe fn step_view_retained(view: &Retained<AnyObject>, event: Event) {
    // SAFETY: `view` is a strongly retained live `RuneView` on the main thread.
    let cell = unsafe { cell_ptr(&**view) };
    if cell.is_null() {
        return;
    }
    // SAFETY: `cell` stays alive for at least as long as `view` is retained, and `view`
    // outlives this entire call so `dealloc_view` cannot free `cell` while borrowed.
    let pending_pick = unsafe { step_view_inner(&**view, &*cell, event) };
    // Present any pending document picker after releasing both `cell.pump` and `cell.inner`
    // so UIKit re-entrancy during modal presentation can never double-borrow or block.
    if let Some((slot, req)) = pending_pick {
        let id = req.id;
        // SAFETY: `view` is strongly retained on the main thread and `cell.inner` is unborrowed.
        match unsafe { files::present_picker(&**view, slot, req) } {
            Ok(active) => {
                if active.is_pending() {
                    // SAFETY: `cell` remains owned by `view` on the main thread.
                    if let Ok(mut guard) = (unsafe { (*cell).inner.try_borrow_mut() })
                        && let Some(inner) = guard.as_mut()
                    {
                        if inner.state.destroyed {
                            drop(guard);
                            active.dismiss_and_cleanup();
                        } else {
                            inner.active_picker = Some(active);
                        }
                    } else {
                        active.dismiss_and_cleanup();
                    }
                }
            }
            Err(outcome) => {
                // SAFETY: `view` is strongly retained on the main thread and unborrowed.
                unsafe { deliver_file_dialog_answer(view, id, outcome, Vec::new()) };
            }
        }
    }
}

/// Delivers a completed or cancelled iOS document picker outcome back to `RuneView`, storing
/// path-based security-scoped URL guards and waking the runtime so the callback runs next frame.
pub(super) unsafe fn deliver_file_dialog_answer(
    view: &Retained<AnyObject>,
    id: u64,
    outcome: DialogOutcome,
    path_guards: Vec<SecurityScopedGuard>,
) {
    // SAFETY: `view` is a strongly retained live `RuneView` on the main thread.
    let cell = unsafe { cell_ptr(&**view) };
    if cell.is_null() {
        return;
    }
    {
        // SAFETY: `cell` stays alive while `view` is retained on the main thread.
        let Ok(mut guard) = (unsafe { (*cell).inner.try_borrow_mut() }) else {
            return;
        };
        let Some(inner) = guard.as_mut() else {
            return;
        };
        if inner.active_picker.as_ref().is_some_and(|p| p.id == id) {
            inner.active_picker = None;
        }
        for scope in path_guards {
            let path = scope.path().clone();
            inner.security_scopes.track(path, scope);
        }
        inner.app.answer_file_dialog(id, outcome);
    }
    // SAFETY: `view` is strongly retained on the main thread; wake so the callback runs next frame.
    unsafe { step_view_retained(view, Event::Wake) };
}

/// Runs final teardown from `dealloc_view` without calling `Retained::retain` on the
/// deallocating Objective-C object.
unsafe fn step_view_dealloc(view: &AnyObject, cell: &ViewCell) {
    // SAFETY: `dealloc_view` owns exclusive teardown of `view` before `[super dealloc]`.
    let _ = unsafe { step_view_inner(view, cell, Event::Destroy) };
}

unsafe fn step_view_inner(
    view: &AnyObject,
    cell: &ViewCell,
    event: Event,
) -> Option<(Arc<WakeSlot>, IosPickRequest)> {
    if matches!(event, Event::Destroy) {
        // Close the wake gate immediately (even when `Destroy` is deferred behind an active outer
        // event) so async wakes and notification observers stop firing into teardown.
        cell.slot.mark_destroying();
    }
    #[cfg(feature = "accessibility")]
    let mut pending_notifications: Vec<PendingNotification> = Vec::new();
    let mut pending_text_effects: Vec<SessionEffect> = Vec::new();
    let mut pending_selection_ui = selection::PendingSelectionUi::default();
    let mut pending_pick: Option<(Arc<WakeSlot>, IosPickRequest)> = None;
    cell.pump.dispatch(event, |next_event| {
        let Ok(mut guard) = cell.inner.try_borrow_mut() else {
            return;
        };
        let Some(inner) = guard.as_mut() else {
            return;
        };
        // SAFETY: `view` is live on the main thread (either strongly retained or inside `dealloc`).
        #[cfg(feature = "accessibility")]
        let pick = unsafe {
            run_event(
                view,
                &cell.slot,
                inner,
                next_event,
                &mut pending_text_effects,
                &mut pending_selection_ui,
                &mut pending_notifications,
            )
        };
        #[cfg(not(feature = "accessibility"))]
        let pick = unsafe {
            run_event(
                view,
                &cell.slot,
                inner,
                next_event,
                &mut pending_text_effects,
                &mut pending_selection_ui,
            )
        };
        if let Some(pick) = pick && pending_pick.is_none() {
            pending_pick = Some(pick);
        }
    });
    if !pending_selection_ui.is_empty() {
        // SAFETY: main thread, and `cell.inner` borrow & event pump have ended so UIKit
        // `UIEditMenuInteraction` / alert callbacks cannot double-borrow `ViewCell`.
        unsafe {
            selection::flush_ui(
                &cell.selection_host,
                view,
                &cell.slot,
                pending_selection_ui,
                cell.slot.is_alive(),
            );
        }
    }
    if !pending_text_effects.is_empty() {
        // SAFETY: main thread, and `cell.inner` borrow & event pump have ended so synchronous
        // UIKit `UITextInput` / `becomeFirstResponder` callbacks cannot double-borrow `ViewCell`.
        unsafe {
            text_input_host::apply_effects(
                &cell.text_host,
                view,
                &cell.slot,
                pending_text_effects,
                cell.slot.is_alive(),
            );
        }
    }
    #[cfg(feature = "accessibility")]
    if !pending_notifications.is_empty() && cell.slot.is_alive() {
        // SAFETY: main thread, and `ViewCell` borrow & event pump have ended so UIKit callbacks cannot re-enter.
        unsafe { accessibility::post_notifications(pending_notifications) };
    }
    if !cell.slot.is_alive() {
        return None;
    }
    pending_pick
}

unsafe fn run_event(
    view: &AnyObject,
    slot: &Arc<WakeSlot>,
    inner: &mut ViewInner,
    initial: Event,
    text_effects: &mut Vec<SessionEffect>,
    selection_ui: &mut selection::PendingSelectionUi,
    #[cfg(feature = "accessibility")] notifications: &mut Vec<PendingNotification>,
) -> Option<(Arc<WakeSlot>, IosPickRequest)> {
    let mut pending_pick: Option<(Arc<WakeSlot>, IosPickRequest)> = None;
    let mut queue = VecDeque::from([initial]);
    while let Some(ev) = queue.pop_front() {
        if matches!(ev, Event::Backgrounded) {
            #[cfg(feature = "accessibility")]
            inner.a11y.reset_throttle();
            selection::cancel_all(inner, selection_ui, false);
        }
        if matches!(ev, Event::Destroy) {
            // Clear the wake gate and detach observers and sentinel BEFORE running touch-cancel,
            // surface-detach, or shutdown callbacks so none can re-enter a tearing-down view.
            slot.mark_destroying();
            // SAFETY: main-thread teardown of `NSNotificationCenter` observers and sentinel.
            unsafe {
                lifecycle::remove_observers(&mut inner.observers);
                inner.scroll_top.teardown();
            }
        }
        let effects = machine::step(&mut inner.state, ev);
        for effect in effects {
            match effect {
                Effect::AttachSurface { viewport, scale } => {
                    // SAFETY: `view` is a live `RuneView` on the main thread.
                    unsafe { sync_metal_layer_metrics(view, viewport, scale) };
                    let layer: *mut AnyObject = unsafe { msg_send![view, layer] };
                    let wake = inner.waker.clone();
                    // SAFETY: `layer` is `RuneView`'s live `CAMetalLayer`.
                    if let Err(err) = unsafe {
                        inner.app.attach_layer(
                            layer.cast::<c_void>(),
                            viewport,
                            scale,
                            inner.state.dark,
                            inner.state.safe_area,
                            inner.state.keyboard_inset,
                            wake,
                        )
                    } {
                        eprintln!("rune: iOS CAMetalLayer attach failed: {err}");
                        queue.push_back(Event::WindowDetached);
                    } else {
                        #[cfg(feature = "accessibility")]
                        if accessibility::is_assistive_running() {
                            inner.a11y.activate();
                        }
                    }
                }
                Effect::ResizeSurface { viewport, scale } => {
                    // SAFETY: `view` is a live `RuneView` on the main thread.
                    unsafe { sync_metal_layer_metrics(view, viewport, scale) };
                    inner.app.resize(viewport, scale);
                }
                Effect::DetachSurface => {
                    selection::cancel_all(inner, selection_ui, false);
                    let sync = inner.text_sessions.close_all();
                    if let Some(closed) = sync.closed_target {
                        inner.app.queue_keyboard_closed(closed);
                    }
                    text_effects.extend(sync.effects);
                    inner.pacer.pause();
                    let _ = inner.app.take_haptics();
                    #[cfg(feature = "accessibility")]
                    inner.a11y.reset_throttle();
                    inner.app.detach_layer();
                }
                Effect::SetDark(dark) => inner.app.set_dark(dark),
                Effect::SetAccent(accent) => inner.app.set_accent(accent),
                Effect::SetReduceMotion(reduced) => inner.app.set_reduced_motion(reduced),
                Effect::SetTextScale(scale) => inner.app.set_text_scale(scale),
                Effect::SetSafeArea(insets) => inner.app.set_safe_area(insets),
                Effect::SetKeyboardInset(points) => inner.app.set_keyboard_inset(points),
                Effect::SetVisible(visible) => inner.app.set_visible(visible),
                Effect::SetActive(active) => inner.app.set_active(active),
                Effect::TrimMemory {
                    all,
                    memory_warning,
                } => {
                    if inner.app.trim_memory(all, memory_warning) && inner.state.can_draw() {
                        queue.push_back(Event::Wake);
                    }
                }
                Effect::ScrollToTop => {
                    if inner.app.scroll_to_top() {
                        queue.push_back(Event::Wake);
                    }
                }
                Effect::WillTerminate => inner.app.will_terminate(),
                Effect::Touch {
                    id,
                    phase,
                    x,
                    y,
                    time_secs,
                } => {
                    let now = crate::time::now();
                    let media_now = pacing::current_media_time();
                    let arrived = pacing::touch_instant(now, media_now, time_secs);
                    crate::input::time::record_last(now);
                    let _input = crate::input::time::scope(Some(arrived));
                    inner.app.touch(id, phase, x, y, time_secs);
                }
                Effect::StartDisplayLink => {
                    // SAFETY: main-thread display-link control.
                    unsafe { inner.display_link.set_paused(slot, false) };
                }
                Effect::StopDisplayLink => {
                    inner.pacer.pause();
                    // SAFETY: main-thread display-link control.
                    unsafe { inner.display_link.set_paused(slot, true) };
                }
                Effect::ScheduleWakeAfter { attempt, secs } => {
                    schedule_wake_after(Arc::clone(slot), attempt, secs);
                }
                Effect::Key {
                    key,
                    pressed,
                    repeat,
                } => {
                    if pressed {
                        selection::hide_edit_menu(inner, selection_ui);
                    }
                    inner.app.key(key, pressed, repeat);
                }
                Effect::ModifiersChanged {
                    mods,
                    modifier_state,
                } => inner.app.modifiers_changed(mods, modifier_state),
                Effect::ScheduleKeyRepeat { attempt, secs } => {
                    schedule_key_repeat(Arc::clone(slot), attempt, secs);
                }
                Effect::KeysLost => inner.app.keys_lost(),
                Effect::DrawFrame { target_timestamp } => {
                    #[cfg(feature = "accessibility")]
                    if let Some((rt, name)) = inner.app.runtime_core_mut() {
                        let _ = inner.a11y.receive(rt, name);
                    }
                    let paced = inner.pacer.next_target(
                        crate::time::now(),
                        pacing::current_media_time(),
                        target_timestamp,
                    );
                    if let Some(frame) = inner.app.frame_at(paced.target) {
                        let haptics = inner.app.take_haptics();
                        // SAFETY: `view` is a live `RuneView` on UIKit's main thread.
                        unsafe { inner.haptics.flush(view, haptics, frame.drew) };
                        #[cfg(feature = "accessibility")]
                        if let Some((rt, _)) = inner.app.runtime_core_mut() {
                            // SAFETY: `view` is a live `RuneView` on the main thread.
                            let (notes, wake_after) = unsafe {
                                inner.a11y.sync_on_frame(view, slot, rt, crate::time::now())
                            };
                            notifications.extend(notes);
                            if let Some((attempt, delay)) = wake_after {
                                accessibility::schedule_a11y_wake_after(
                                    Arc::clone(slot),
                                    attempt,
                                    delay,
                                );
                            }
                        }
                        if let Some(snapshot) = inner.app.sample_text_session() {
                            let sync = inner.text_sessions.sync(snapshot);
                            if let Some(closed) = sync.closed_target {
                                inner.app.queue_keyboard_closed(closed);
                            }
                            text_effects.extend(sync.effects);
                        }
                        selection::sync_after_frame(inner, selection_ui);
                        if inner.active_picker.is_none()
                            && pending_pick.is_none()
                            && let Some(req) = inner.app.take_file_dialog()
                        {
                            pending_pick = Some((Arc::clone(slot), req));
                        }
                        queue.push_back(Event::FrameDone {
                            animating: frame.animating,
                            wake_after_secs: frame.wake_after_secs,
                        });
                    } else {
                        let _ = inner.app.take_haptics();
                        queue.push_back(Event::FrameDone {
                            animating: false,
                            wake_after_secs: None,
                        });
                    }
                }
                Effect::Shutdown => {
                    slot.mark_destroying();
                    selection::cancel_all(inner, selection_ui, true);
                    let sync = inner.text_sessions.close_all();
                    if let Some(closed) = sync.closed_target {
                        inner.app.queue_keyboard_closed(closed);
                    }
                    text_effects.extend(sync.effects);
                    inner.pacer.pause();
                    let _ = inner.app.take_haptics();
                    inner.haptics.clear();
                    #[cfg(feature = "accessibility")]
                    inner.a11y.deactivate();
                    pending_pick = None;
                    if let Some(active) = inner.active_picker.take() {
                        active.dismiss_and_cleanup();
                    }
                    inner.security_scopes.clear();
                    // SAFETY: main-thread teardown of QuartzCore link, sentinel, and observers.
                    unsafe {
                        inner.display_link.invalidate();
                        inner.scroll_top.teardown();
                        lifecycle::remove_observers(&mut inner.observers);
                    }
                    inner.app.shutdown();
                }
            }
        }
    }
    pending_pick
}

extern "C" fn layout_subviews(this: *mut AnyObject, _cmd: Sel) {
    if this.is_null() {
        return;
    }
    // Retain `this` across `super`, geometry/safe-area reads, and both dispatches so dropping
    // the last external owner during `LayoutChanged` cannot free `this` before `SafeAreaChanged`.
    let keep_alive = unsafe { retain_live_view(this) };
    // SAFETY: UIKit passes a live `RuneView *` on the main thread.
    unsafe {
        if let Some(superclass) = AnyClass::get(c"UIView") {
            let _: () = msg_send![super(&*this, superclass), layoutSubviews];
        }
        let Some(view) = keep_alive else {
            return;
        };
        let (viewport, scale) = read_view_geometry(&*view);
        let cell = cell_ptr(&*view);
        if !cell.is_null()
            && let Ok(guard) = (*cell).inner.try_borrow()
            && let Some(inner) = guard.as_ref()
        {
            inner.scroll_top.sync_width(viewport.0);
        }
        step_view_retained(&view, Event::LayoutChanged { viewport, scale });
        let safe_area = read_view_safe_area(&*view);
        step_view_retained(&view, Event::SafeAreaChanged(safe_area));
    }
}

extern "C" fn did_move_to_window(this: *mut AnyObject, _cmd: Sel) {
    if this.is_null() {
        return;
    }
    let keep_alive = unsafe { retain_live_view(this) };
    // SAFETY: UIKit passes a live `RuneView *` on the main thread.
    unsafe {
        if let Some(superclass) = AnyClass::get(c"UIView") {
            let _: () = msg_send![super(&*this, superclass), didMoveToWindow];
        }
        let Some(view) = keep_alive else {
            return;
        };
        let window: *mut AnyObject = msg_send![&*view, window];
        if window.is_null() {
            step_view_retained(&view, Event::WindowDetached);
        } else {
            lifecycle::sync_system_preferences(&view);
            let (viewport, scale) = read_view_geometry(&*view);
            let safe_area = read_view_safe_area(&*view);
            let dark = read_view_dark(&*view).unwrap_or(true);
            step_view_retained(
                &view,
                Event::WindowAttached {
                    viewport,
                    scale,
                    dark,
                    safe_area,
                },
            );
            if !text_responder_is_first(&*view) {
                presses::ensure_first_responder(Retained::as_ptr(&view) as *mut AnyObject);
            }
        }
    }
}

extern "C" fn safe_area_insets_did_change(this: *mut AnyObject, _cmd: Sel) {
    if this.is_null() {
        return;
    }
    let keep_alive = unsafe { retain_live_view(this) };
    // SAFETY: UIKit passes a live `RuneView *` on the main thread.
    unsafe {
        if let Some(superclass) = AnyClass::get(c"UIView") {
            let _: () = msg_send![super(&*this, superclass), safeAreaInsetsDidChange];
        }
        let Some(view) = keep_alive else {
            return;
        };
        let safe_area = read_view_safe_area(&*view);
        step_view_retained(&view, Event::SafeAreaChanged(safe_area));
    }
}

extern "C" fn trait_collection_did_change(
    this: *mut AnyObject,
    _cmd: Sel,
    previous: *mut AnyObject,
) {
    if this.is_null() {
        return;
    }
    let keep_alive = unsafe { retain_live_view(this) };
    // SAFETY: UIKit passes a live `RuneView *` on the main thread.
    unsafe {
        if let Some(superclass) = AnyClass::get(c"UIView") {
            let _: () = msg_send![super(&*this, superclass), traitCollectionDidChange: previous];
        }
        let Some(view) = keep_alive else {
            return;
        };
        if let Some(dark) = read_view_dark(&*view) {
            step_view_retained(&view, Event::TraitDarkChanged(dark));
        }
        let text_scale = lifecycle::read_view_text_scale(&*view);
        step_view_retained(&view, Event::TextScaleChanged(text_scale));
        let accent = tint::read_view_accent(&*view);
        step_view_retained(&view, Event::TintChanged(accent));
    }
}

unsafe fn forward_touches(this: *mut AnyObject, touches: *mut AnyObject) {
    if this.is_null() || touches.is_null() {
        return;
    }
    // Retain `this` across the entire multi-touch batch so a handler on touch 0 dropping the last
    // external owner cannot free `this` before touch 1 queries `locationInView:`.
    let Some(view) = (unsafe { retain_live_view(this) }) else {
        return;
    };
    // SAFETY: `NSSet.allObjects` returns an `NSArray<UITouch *>` on the main thread.
    let all: Option<Retained<AnyObject>> = unsafe { msg_send![touches, allObjects] };
    let Some(all) = all else {
        return;
    };
    let count: usize = unsafe { msg_send![&*all, count] };
    let view_ptr = Retained::as_ptr(&view) as *mut AnyObject;
    for idx in 0..count {
        let touch_obj: *mut AnyObject = unsafe { msg_send![&*all, objectAtIndex: idx] };
        if touch_obj.is_null() {
            continue;
        }
        let point: CGPoint = unsafe { msg_send![touch_obj, locationInView: view_ptr] };
        let raw_phase: isize = unsafe { msg_send![touch_obj, phase] };
        let timestamp: f64 = unsafe { msg_send![touch_obj, timestamp] };
        let id = touch::touch_id_from_ptr(touch_obj as usize);
        let x = point.x as f32;
        let y = point.y as f32;
        let consumed = unsafe { selection::route_touch(&view, id, raw_phase, x, y, timestamp) };
        if !consumed {
            unsafe {
                step_view_retained(
                    &view,
                    Event::Touch {
                        id,
                        raw_phase,
                        x,
                        y,
                        time_secs: timestamp,
                    },
                );
            }
        }
    }
}

unsafe fn text_responder_is_first(view: &AnyObject) -> bool {
    let cell = unsafe { cell_ptr(view) };
    if cell.is_null() {
        return false;
    }
    unsafe { (*cell).text_host.try_borrow().is_ok_and(|h| h.is_first_responder()) }
}

extern "C" fn touches_began(
    this: *mut AnyObject,
    _cmd: Sel,
    touches: *mut AnyObject,
    _event: *mut AnyObject,
) {
    // SAFETY: UIKit delivers `touchesBegan:withEvent:` on the main thread with a live `NSSet`.
    unsafe {
        if !this.is_null() && !text_responder_is_first(&*this) {
            presses::ensure_first_responder(this);
        }
        forward_touches(this, touches);
    }
}

extern "C" fn touches_moved(
    this: *mut AnyObject,
    _cmd: Sel,
    touches: *mut AnyObject,
    _event: *mut AnyObject,
) {
    // SAFETY: UIKit delivers `touchesMoved:withEvent:` on the main thread with a live `NSSet`.
    unsafe { forward_touches(this, touches) };
}

extern "C" fn touches_ended(
    this: *mut AnyObject,
    _cmd: Sel,
    touches: *mut AnyObject,
    _event: *mut AnyObject,
) {
    // SAFETY: UIKit delivers `touchesEnded:withEvent:` on the main thread with a live `NSSet`.
    unsafe { forward_touches(this, touches) };
}

extern "C" fn touches_cancelled(
    this: *mut AnyObject,
    _cmd: Sel,
    touches: *mut AnyObject,
    _event: *mut AnyObject,
) {
    // SAFETY: UIKit delivers `touchesCancelled:withEvent:` on the main thread with a live `NSSet`.
    unsafe { forward_touches(this, touches) };
}

pub(super) unsafe fn query_can_perform(this: *mut AnyObject, action: EditAction) -> bool {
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
    let cell = unsafe { cell_ptr(&**view) };
    if cell.is_null() {
        return None;
    }
    let guard = unsafe { (*cell).inner.try_borrow().ok()? };
    let inner = guard.as_ref()?;
    inner.text_sessions.active_for(id).map(f)
}

pub(super) unsafe fn mutate_text_session(
    view: &Retained<AnyObject>,
    id: SessionId,
    f: impl FnOnce(&mut TextDoc) -> Vec<KeyboardEdit>,
) {
    let cell = unsafe { cell_ptr(&**view) };
    if cell.is_null() {
        return;
    }
    let mut pending_ui = selection::PendingSelectionUi::default();
    let (needs_wake, reload_traits) = {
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
        unsafe { step_view_retained(view, Event::Wake) };
    }
}

pub(super) unsafe fn handle_text_resigned(view: &Retained<AnyObject>, id: SessionId) {
    let cell = unsafe { cell_ptr(&**view) };
    if cell.is_null() {
        return;
    }
    let closed = {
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
        unsafe { step_view_retained(view, Event::Wake) };
    }
}

extern "C" fn handle_open_url(
    _this: *mut AnyObject,
    _cmd: Sel,
    url: *mut AnyObject,
) -> Bool {
    // SAFETY: caller passes an `NSURL *` or `NSString *` on the main thread.
    Bool::new(unsafe { links::handle_nsurl_or_nsstring(url) })
}

extern "C" fn dealloc_view(this: *mut AnyObject, _cmd: Sel) {
    if this.is_null() {
        return;
    }
    // SAFETY: `dealloc` runs once on the main thread before superclass teardown.
    unsafe {
        let cell = cell_ptr(&*this);
        if !cell.is_null() {
            // Mark deallocating and close the wake gate FIRST so callbacks during teardown
            // never resurrect `this` via `Retained::retain` or re-enter through `WakeSlot`.
            (*cell).slot.mark_deallocating();
            step_view_dealloc(&*this, &*cell);
            set_cell_ptr(&mut *this, ptr::null_mut());
            let _ = Box::from_raw(cell);
        }
        if let Some(superclass) = AnyClass::get(c"UIView") {
            let _: () = msg_send![super(&*this, superclass), dealloc];
        }
    }
}

/// Allocates and initializes a retained `RuneView` (`UIView` subclass) hosting `app`.
pub(super) fn create_rune_view(mut app: Box<dyn IosApp>, frame: CGRect) -> Retained<AnyObject> {
    let cls = rune_view_class();
    // SAFETY: `RuneView` inherits `UIView`'s `initWithFrame:` initializer, which returns a +1
    // owned instance.
    let view: Retained<AnyObject> = unsafe {
        let allocated: *mut AnyObject = msg_send![cls, alloc];
        let raw: *mut AnyObject = msg_send![allocated, initWithFrame: frame];
        Retained::from_raw(raw)
            .unwrap_or_else(|| panic!("rune: [RuneView initWithFrame:] returned nil"))
    };
    let view_ptr = Retained::as_ptr(&view) as *mut AnyObject;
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
    let scroll_top = unsafe {
        top::ScrollToTopSentinel::attach(&*view, Arc::clone(&slot), frame.size.width as f32)
    };
    let cell = Box::into_raw(Box::new(ViewCell {
        slot,
        pump: EventPump::new(),
        inner: RefCell::new(Some(ViewInner {
            state: State::default(),
            app,
            #[cfg(feature = "accessibility")]
            a11y,
            waker,
            display_link: DisplayLink::default(),
            pacer: TargetPacer::default(),
            haptics: HapticEngine::default(),
            observers,
            scroll_top,
            active_picker: None,
            security_scopes: SecurityScopeTracker::default(),
            text_sessions: SessionManager::default(),
            field_touch: FieldTouchState::default(),
            edit_menu: EditMenuState::default(),
            undo_gestures: UndoGestureState::default(),
        })),
        text_host: RefCell::new(TextInputHost::default()),
        selection_host: RefCell::new(selection::SelectionUiHost::default()),
    }));
    // SAFETY: `view_ptr` is the exclusively-owned, freshly initialized `RuneView`.
    unsafe {
        set_cell_ptr(&mut *view_ptr, cell);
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
        size: CGSize { width: 0.0, height: 0.0 },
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
    let slot = Arc::clone(unsafe { &(*cell).slot });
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
    unsafe { step_view(view.cast::<AnyObject>(), Event::Backgrounded) };
}

/// Resumes frame rendering on a `RuneView` (must be called on the main thread).
pub(super) unsafe fn dispatch_resume(view: *mut c_void) {
    if view.is_null() || MainThreadMarker::new().is_none() {
        return;
    }
    // SAFETY: main-thread call on a live `RuneView`.
    unsafe { step_view(view.cast::<AnyObject>(), Event::Foregrounded) };
}

/// Forwards a bottom software-keyboard overlap inset in points into `Cx::keyboard_inset()`.
pub(super) unsafe fn dispatch_keyboard_inset(view: *mut c_void, points: f32) {
    if view.is_null() || MainThreadMarker::new().is_none() {
        return;
    }
    // SAFETY: main-thread call on a live `RuneView`.
    unsafe { step_view(view.cast::<AnyObject>(), Event::KeyboardInsetChanged(points)) };
}

/// Forwards a memory warning into a `RuneView` (must be called on the main thread).
pub(super) unsafe fn dispatch_memory_warning(view: *mut c_void) {
    if view.is_null() || MainThreadMarker::new().is_none() {
        return;
    }
    // SAFETY: main-thread call on a live `RuneView`.
    unsafe { step_view(view.cast::<AnyObject>(), Event::MemoryWarning) };
}

/// Triggers a status-bar-style scroll-to-top on a `RuneView` (must be called on the main thread).
pub(super) unsafe fn dispatch_scroll_to_top(view: *mut c_void) {
    if view.is_null() || MainThreadMarker::new().is_none() {
        return;
    }
    // SAFETY: main-thread call on a live `RuneView`.
    unsafe { step_view(view.cast::<AnyObject>(), Event::ScrollToTop) };
}

/// Tears down and releases a retained `RuneView *` returned by [`view`] / [`view_app`].
pub(super) unsafe fn destroy_view(view: *mut c_void) {
    if view.is_null() {
        return;
    }
    // SAFETY: caller transfers ownership of the +1 retained `RuneView *` on the main thread.
    // Holding the `Retained` across `step_view_retained` guarantees `view` stays alive until
    // `Destroy` (or its deferral) returns, then releases the caller's +1 reference.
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
