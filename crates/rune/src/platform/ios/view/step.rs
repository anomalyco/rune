//! Reentrant event pump, declarative [`Effect`] execution, timer scheduling, and file-dialog
//! presentation / answer delivery for `RuneView`.

#![allow(unsafe_code)]

use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::Arc;
use std::time::Duration;

use rune_objc::{AnyObject, Retained, msg_send};

use crate::file_dialog::DialogOutcome;
use crate::machine::Attempt;
use crate::platform::idle_inhibit::ios::LifecycleSignal;
use crate::platform::main_queue;

#[cfg(feature = "accessibility")]
use crate::platform::ios::accessibility::{self, PendingNotification};
use crate::platform::ios::display_link::WakeSlot;
use crate::platform::ios::files::{self, ActivePicker, SecurityScopedGuard};
use crate::platform::ios::machine::{self, Effect, Event};
use crate::platform::ios::pacing;
use crate::platform::ios::photos::{self, ActivePhotoPicker};
use crate::platform::ios::picker::IosModalPick;
use crate::platform::ios::text::input as text_input_host;
use crate::platform::ios::text::session::SessionEffect;
use crate::platform::ios::wake_timer::{
    DispatchWakeTimer, remaining_wake_secs, wake_deadline_from,
};

use super::{
    ViewCell, ViewInner, cell_ptr, context_menu, drag_drop, inspect, large_content, lifecycle,
    lookup, pointer, retain_live_view, selection, share, trackpad, uiview,
};

pub(super) enum ActiveModalPicker {
    Document(ActivePicker),
    Photos(ActivePhotoPicker),
}

impl ActiveModalPicker {
    fn id(&self) -> u64 {
        match self {
            Self::Document(p) => p.id,
            Self::Photos(p) => p.id,
        }
    }

    fn is_pending(&self) -> bool {
        match self {
            Self::Document(p) => p.is_pending(),
            Self::Photos(p) => p.is_pending(),
        }
    }

    fn dismiss_and_cleanup(self) {
        match self {
            Self::Document(p) => p.dismiss_and_cleanup(),
            Self::Photos(p) => p.dismiss_and_cleanup(),
        }
    }
}

#[derive(Default)]
struct PendingModal {
    pick: Option<(Arc<WakeSlot>, IosModalPick)>,
    share: Option<crate::share::Shown>,
    auth: Option<crate::auth_session::Shown>,
    look_up: Option<crate::LookUpRequest>,
}

fn schedule_wake_after(
    slot: Arc<WakeSlot>,
    attempt: Attempt,
    secs: f64,
) -> Option<DispatchWakeTimer> {
    if !slot.is_alive() {
        return None;
    }
    DispatchWakeTimer::arm_main(secs, move || {
        if let Some(view) = slot.upgrade() {
            // SAFETY: running on main queue with a strongly retained live `RuneView`.
            unsafe { step_view_retained(&view, Event::WakeTimer(attempt)) };
        }
    })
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
/// cannot call `dealloc_view` while `ViewCell` is borrowed.
pub(super) unsafe fn step_view(view: *mut AnyObject, event: Event) {
    let Some(keep_alive) = (unsafe { retain_live_view(view) }) else {
        return;
    };
    // SAFETY: `keep_alive` is a strongly retained live `RuneView` on the main thread.
    unsafe { step_view_retained(&keep_alive, event) };
    // `keep_alive` drops here after all `ViewCell` borrows inside `step_view_retained` end.
}

/// Steps a `RuneView` that the caller already holds strongly retained on the main thread.
pub(in crate::platform::ios) unsafe fn step_view_retained(
    view: &Retained<AnyObject>,
    event: Event,
) {
    // SAFETY: `view` is a strongly retained live `RuneView` on the main thread.
    let cell = unsafe { cell_ptr(&**view) };
    if cell.is_null() {
        return;
    }
    // SAFETY: `cell` stays alive for at least as long as `view` is retained, and `view`
    // outlives this entire call so `dealloc_view` cannot free `cell` while borrowed.
    let pending = unsafe { step_view_inner(&**view, &*cell, event) };
    // Present any pending document picker or share sheet after releasing both `cell.pump` and
    // `cell.inner` so UIKit re-entrancy during modal presentation can never double-borrow or block.
    if let Some((slot, req)) = pending.pick {
        let id = req.id();
        let presented = match req {
            IosModalPick::Document(doc) => {
                // SAFETY: `view` is strongly retained on the main thread and `cell.inner` is unborrowed.
                unsafe { files::present_picker(&**view, slot, doc) }.map(ActiveModalPicker::Document)
            }
            IosModalPick::Photos(photo) => {
                // SAFETY: `view` is strongly retained on the main thread and `cell.inner` is unborrowed.
                unsafe { photos::present_photo_picker(&**view, slot, photo) }.map(ActiveModalPicker::Photos)
            }
        };
        match presented {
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
    if let Some(shown) = pending.share {
        // SAFETY: `view` is strongly retained on the main thread and `cell.inner` is unborrowed.
        unsafe { share::present(&**view, shown) };
    }
    if let Some(shown) = pending.auth {
        // SAFETY: `view` is strongly retained on the main thread and `cell.inner` is unborrowed.
        unsafe { crate::platform::ios::browser::present_auth_session(&**view, shown) };
    }
    if let Some(req) = pending.look_up {
        // SAFETY: `view` is strongly retained on the main thread and `cell.inner` is unborrowed.
        unsafe { lookup::present(&**view, req) };
    }
}

/// Delivers a completed or cancelled iOS document picker outcome back to `RuneView`, storing
/// path-based security-scoped URL guards and waking the runtime so the callback runs next frame.
pub(in crate::platform::ios) unsafe fn deliver_file_dialog_answer(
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
        if inner.active_picker.as_ref().is_some_and(|p| p.id() == id) {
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
pub(super) unsafe fn step_view_dealloc(view: &AnyObject, cell: &ViewCell) {
    // SAFETY: `dealloc_view` owns exclusive teardown of `view` before `[super dealloc]`.
    let _ = unsafe { step_view_inner(view, cell, Event::Destroy) };
}

unsafe fn step_view_inner(view: &AnyObject, cell: &ViewCell, event: Event) -> PendingModal {
    if matches!(event, Event::Destroy) {
        // Close the wake gate immediately (even when `Destroy` is deferred behind an active outer
        // event) so async wakes and notification observers stop firing into teardown.
        cell.slot.mark_destroying();
    }
    #[cfg(feature = "accessibility")]
    let mut pending_notifications: Vec<PendingNotification> = Vec::new();
    let mut pending_text_effects: Vec<SessionEffect> = Vec::new();
    let mut pending_selection_ui = selection::PendingSelectionUi::default();
    let mut pending_pointer = pointer::PendingPointerUi::default();
    let mut pending_trackpad_teardown = false;
    let mut pending_drag_drop_teardown = false;
    let mut pending_system_chrome: Option<crate::SystemChrome> = None;
    let mut pending_large_content_teardown = false;
    let mut pending = PendingModal::default();
    let mut suppress_option_ime: Option<bool> = None;
    cell.pump.dispatch_handled(event, |next_event| {
        let Ok(mut guard) = cell.inner.try_borrow_mut() else {
            return false;
        };
        let Some(inner) = guard.as_mut() else {
            suppress_option_ime = Some(false);
            return true;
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
                &mut pending_pointer,
                &mut pending_trackpad_teardown,
                &mut pending_drag_drop_teardown,
                &mut pending_system_chrome,
                &mut pending_large_content_teardown,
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
                &mut pending_pointer,
                &mut pending_trackpad_teardown,
                &mut pending_drag_drop_teardown,
                &mut pending_system_chrome,
                &mut pending_large_content_teardown,
            )
        };
        pending.pick = pending.pick.take().or(pick.pick);
        pending.share = pending.share.take().or(pick.share);
        pending.auth = pending.auth.take().or(pick.auth);
        pending.look_up = pending.look_up.take().or(pick.look_up);
        suppress_option_ime = Some(inner.state.is_option_as_alt_held());
        true
    });
    let teardown_context_menu = pending_pointer.teardown;
    if let Some(chrome) = pending_system_chrome {
        cell.system_chrome
            .store(chrome.to_packed_u16(), std::sync::atomic::Ordering::Release);
        if cell.slot.is_alive() {
            // SAFETY: main thread, and `cell.inner` borrow & event pump have ended so UIKit
            // orientation/status-bar callbacks cannot double-borrow `ViewCell`.
            unsafe { crate::platform::ios::chrome::sync_view_controller_chrome(view, chrome) };
        }
    }
    if !pending_pointer.is_empty() {
        // SAFETY: main thread, and `cell.inner` borrow & event pump have ended so UIKit
        // `UIPointerInteractionDelegate` callbacks cannot double-borrow `ViewCell`.
        unsafe {
            pointer::flush_ui(&cell.pointer_host, view, pending_pointer, cell.slot.is_alive());
        }
    }
    if pending_trackpad_teardown {
        // SAFETY: main thread, and `cell.inner` borrow & event pump have ended so UIKit
        // gesture recognizer teardown cannot double-borrow `ViewCell`.
        unsafe {
            trackpad::teardown(&cell.trackpad_host, view);
        }
    }
    if teardown_context_menu {
        // SAFETY: main thread, and `cell.inner` borrow & event pump have ended so UIKit
        // `UIContextMenuInteractionDelegate` callbacks cannot double-borrow `ViewCell`.
        unsafe {
            context_menu::teardown(&cell.context_menu_host, view);
        }
    }
    if pending_drag_drop_teardown {
        // SAFETY: main thread, and `cell.inner` borrow & event pump have ended so UIKit
        // `UIDragInteraction` / `UIDropInteraction` teardown cannot double-borrow `ViewCell`.
        unsafe {
            drag_drop::teardown(&cell.drag_drop_host, view);
        }
    }
    if pending_large_content_teardown {
        // SAFETY: main thread, and `cell.inner` borrow & event pump have ended so UIKit
        // `UILargeContentViewerInteractionDelegate` callbacks cannot double-borrow `ViewCell`.
        unsafe {
            large_content::teardown(&cell.large_content_host, view);
        }
    }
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
    if let Some(suppress) = suppress_option_ime
        && let Ok(host) = cell.text_host.try_borrow()
    {
        host.set_suppress_option_ime(suppress);
    }
    #[cfg(feature = "accessibility")]
    if !pending_notifications.is_empty() && cell.slot.is_alive() {
        // SAFETY: main thread, and `ViewCell` borrow & event pump have ended so UIKit callbacks cannot re-enter.
        unsafe { accessibility::post_notifications(pending_notifications) };
    }
    if !cell.slot.is_alive() {
        uiview::clear_empty_input_view(cell);
        return PendingModal::default();
    }
    pending
}

#[allow(clippy::too_many_arguments)]
unsafe fn run_event(
    view: &AnyObject,
    slot: &Arc<WakeSlot>,
    inner: &mut ViewInner,
    initial: Event,
    text_effects: &mut Vec<SessionEffect>,
    selection_ui: &mut selection::PendingSelectionUi,
    pending_pointer: &mut pointer::PendingPointerUi,
    pending_trackpad_teardown: &mut bool,
    pending_drag_drop_teardown: &mut bool,
    pending_system_chrome: &mut Option<crate::SystemChrome>,
    pending_large_content_teardown: &mut bool,
    #[cfg(feature = "accessibility")] notifications: &mut Vec<PendingNotification>,
) -> PendingModal {
    let mut pending = PendingModal::default();
    let mut wake_deadline: Option<crate::time::Instant> = None;
    let mut queue = VecDeque::from([initial]);
    while let Some(ev) = queue.pop_front() {
        if matches!(ev, Event::Backgrounded | Event::HostPaused) {
            #[cfg(feature = "accessibility")]
            inner.a11y.reset_throttle();
            inner.app.drop_hover_leave();
            selection::cancel_all(inner, selection_ui, false);
        }
        if matches!(ev, Event::Foregrounded if !inner.state.host_paused)
            || matches!(ev, Event::HostResumed if inner.state.host_paused && inner.state.foreground)
        {
            // SAFETY: main-thread display-link watchdog re-arm on scene foreground or host resume.
            unsafe { inner.display_link.on_foreground(slot) };
        }
        if matches!(ev, Event::Destroy) {
            // Clear the wake gate and detach observers and sentinel BEFORE running touch-cancel,
            // surface-detach, or shutdown callbacks so none can re-enter a tearing-down view.
            slot.mark_destroying();
            // SAFETY: main-thread teardown of `NSNotificationCenter` observers and sentinel.
            unsafe {
                lifecycle::remove_observers(&mut inner.observers);
                lifecycle::remove_screenshot_observer(&mut inner.screenshot_observer);
                inner.scroll_top.teardown();
            }
            inner.native_views.detach_all();
        }
        let is_wake = matches!(ev, Event::Wake);
        let lifecycle_signal = match ev {
            Event::ResignActive if !inner.state.destroyed => Some(LifecycleSignal::AppActive(false)),
            Event::BecomeActive if !inner.state.destroyed => Some(LifecycleSignal::AppActive(true)),
            Event::Backgrounded if !inner.state.destroyed => Some(LifecycleSignal::AppBackgrounded(true)),
            Event::Foregrounded if !inner.state.destroyed => Some(LifecycleSignal::AppBackgrounded(false)),
            Event::HostPaused if !inner.state.destroyed => Some(LifecycleSignal::HostPaused(true)),
            Event::HostResumed if !inner.state.destroyed => Some(LifecycleSignal::HostPaused(false)),
            _ => None,
        };
        if is_wake && !inner.state.destroyed {
            inspect::pump(inner, slot, &mut queue, false);
        }
        let effects = machine::step(&mut inner.state, ev);
        if inner.state.wake_timer.is_none() {
            inner.wake_timer = None;
            wake_deadline = None;
        }
        for effect in effects {
            match effect {
                Effect::AttachSurface { viewport, scale } => {
                    // SAFETY: `view` is a live `RuneView` on the main thread.
                    unsafe { uiview::sync_metal_layer_metrics(view, viewport, scale) };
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
                            inner.state.visible,
                            inner.state.active,
                            wake,
                        )
                    } {
                        let msg = format!("iOS CAMetalLayer attach failed: {err}");
                        rune_core::eprintln_lossy!("rune: {msg}");
                        rune_core::diagnostic::emit(
                            rune_core::diagnostic::DiagnosticSubsystem::Surface,
                            rune_core::diagnostic::DiagnosticSeverity::Error,
                            rune_core::diagnostic::DiagnosticCode::SurfaceUnavailable,
                            None,
                            &msg,
                        );
                        queue.push_back(Event::WindowDetached);
                    } else {
                        // SAFETY: main-thread display-link watchdog re-arm on layer attach/reattach.
                        unsafe { inner.display_link.on_foreground(slot) };
                        inner.inspect.ensure_bound(&inner.waker);
                        #[cfg(feature = "accessibility")]
                        if accessibility::is_assistive_running() {
                            inner.a11y.activate();
                        }
                        if let Some(chrome) = inner.app.take_system_chrome_change() {
                            *pending_system_chrome = Some(chrome);
                        }
                    }
                }
                Effect::ResizeSurface { viewport, scale } => {
                    // SAFETY: `view` is a live `RuneView` on the main thread.
                    unsafe { uiview::sync_metal_layer_metrics(view, viewport, scale) };
                    inner.app.resize(viewport, scale);
                }
                Effect::DetachSurface => {
                    inner.app.drop_hover_leave();
                    inner.inspect.detach(&mut *inner.app);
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
                    inner.native_views.detach_all();
                    inner.app.detach_layer();
                }
                Effect::SetDark(dark) => inner.app.set_dark(dark),
                Effect::SetAccent(accent) => inner.app.set_accent(accent),
                Effect::SetReduceMotion(reduced) => inner.app.set_reduced_motion(reduced),
                Effect::SetIncreasedContrast(on) => inner.app.set_increased_contrast(on),
                Effect::SetReducedTransparency(reduced) => inner.app.set_reduced_transparency(reduced),
                Effect::SetBoldText(on) => inner.app.set_bold_text(on),
                Effect::SetButtonShapes(on) => inner.app.set_button_shapes(on),
                Effect::SetDifferentiateWithoutColor(on) => inner.app.set_differentiate_without_color(on),
                Effect::SetInvertColors(on) => inner.app.set_invert_colors(on),
                Effect::SetTextScale(scale) => inner.app.set_text_scale(scale),
                Effect::SetHourCycle(cycle) => inner.app.set_hour_cycle(cycle),
                Effect::SetLargeContentViewerEnabled(on) => {
                    inner.app.set_large_content_viewer_enabled(on);
                }
                Effect::SetSafeArea(insets) => inner.app.set_safe_area(insets),
                Effect::SetKeyboardInset(points) => inner.app.set_keyboard_inset(points),
                Effect::AnimateKeyboardInset { target, duration_secs, curve } => {
                    inner.app.animate_keyboard_inset(target, duration_secs, curve);
                }
                Effect::SetDisplayFeatures(features) => inner.app.set_display_features(features),
                Effect::SetNetworkStatus(status) => {
                    if inner.app.set_network_status(status) && inner.state.can_draw() {
                        queue.push_back(Event::Wake);
                    }
                }
                Effect::NetworkPathChanged => {
                    inner.app.notify_network_path_change();
                    if inner.state.can_draw() {
                        queue.push_back(Event::Wake);
                    }
                }
                Effect::SetVisible(visible) => {
                    inner.app.set_visible(visible);
                    // SAFETY: main-thread `NSNotificationCenter` sync for opt-in screenshot hook.
                    unsafe { lifecycle::sync_screenshot_observer(&mut inner.screenshot_observer, slot, visible && inner.app.has_on_screenshot()) };
                }
                Effect::SetActive(active) => inner.app.set_active(active),
                Effect::TrimMemory { all, memory_warning } => {
                    inner.text_sessions.detach_layout_refs();
                    let wake = inner.app.trim_memory(all, memory_warning) && inner.state.can_draw();
                    if let Some(id) = inner.text_sessions.active().map(|s| s.id) { inner.app.rebind_text_session(&inner.text_sessions, id); }
                    if wake { queue.push_back(Event::Wake); }
                }
                Effect::ClockChanged(kind) => {
                    inner.app.notify_clock_change(kind);
                    if inner.state.can_draw() {
                        queue.push_back(Event::Wake);
                    }
                }
                Effect::ScrollToTop => {
                    if inner.app.scroll_to_top() {
                        queue.push_back(Event::Wake);
                    }
                }
                Effect::Screenshot => if inner.app.screenshot() { queue.push_back(Event::Wake); },
                Effect::WillTerminate => inner.app.will_terminate(),
                Effect::Touch {
                    id,
                    phase,
                    x,
                    y,
                    time_secs,
                    telemetry,
                } => {
                    let now = crate::time::now();
                    let media_now = pacing::current_media_time();
                    let arrived = pacing::touch_instant(now, media_now, time_secs);
                    crate::input::time::record_last(now);
                    let _input = crate::input::time::scope(Some(arrived));
                    inner.app.touch(id, phase, x, y, time_secs, telemetry);
                }
                Effect::PointerHover { x, y, telemetry } => {
                    let now = crate::time::now();
                    crate::input::time::record_last(now);
                    let _input = crate::input::time::scope(Some(now));
                    if inner.app.pointer_hover(x, y, telemetry) {
                        queue.push_back(Event::Wake);
                    }
                    pending_pointer.sync_target = Some(inner.app.pointer_target_at(x, y));
                }
                Effect::PointerLeave => {
                    if inner.app.pointer_leave() {
                        queue.push_back(Event::Wake);
                    }
                    pending_pointer.sync_target = Some(crate::runtime::PointerTarget::default());
                }
                Effect::Trackpad(output) => {
                    let now = crate::time::now();
                    crate::input::time::record_last(now);
                    let _input = crate::input::time::scope(Some(now));
                    inner.app.trackpad(output, inner.state.last_mods);
                    if inner.state.hovering {
                        pending_pointer.sync_target = Some(inner.app.current_pointer_target());
                    }
                }
                Effect::StartDisplayLink => {
                    inner.wake_timer = None;
                    // SAFETY: main-thread display-link control.
                    unsafe { inner.display_link.set_paused(slot, false) };
                }
                Effect::StopDisplayLink => {
                    inner.pacer.pause();
                    // SAFETY: main-thread display-link control.
                    unsafe { inner.display_link.set_paused(slot, true) };
                }
                Effect::ScheduleWakeAfter { attempt, secs } => {
                    let remaining_secs = wake_deadline
                        .take()
                        .map_or(secs, |deadline| remaining_wake_secs(deadline, crate::time::now()));
                    inner.wake_timer =
                        schedule_wake_after(Arc::clone(slot), attempt, remaining_secs);
                }
                Effect::CancelWakeTimer => {
                    inner.wake_timer = None;
                    wake_deadline = None;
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
                    // iOS has no headroom-change notification (WWDC22 10113); poll per frame.
                    // SAFETY: `view` is a live `RuneView` on UIKit's main thread.
                    inner.app.sync_edr_headroom(unsafe { uiview::read_edr_headroom(view) });
                    #[cfg(feature = "accessibility")]
                    if let Some((rt, name)) = inner.app.runtime_core_mut() {
                        let _ = inner.a11y.receive(rt, name);
                    }
                    let paced = inner.pacer.next_target(
                        crate::time::now(),
                        pacing::current_media_time(),
                        target_timestamp,
                    );
                    if target_timestamp.is_none() && inner.state.link == machine::LinkState::Stopped
                    {
                        inner.pacer.pause();
                    }
                    let nv_events = inner.native_views.take_focus_events();
                    if !nv_events.is_empty() {
                        let _ = inner.app.apply_native_view_focus_events(nv_events);
                    }
                    inner.text_sessions.detach_layout_refs(); if let Some(frame) = inner.app.frame_at(paced.target) {
                        inner.state.option_as_alt = frame.ime_option_as_alt;
                        let frame_done_at = crate::time::now();
                        wake_deadline = frame
                            .wake_after_secs
                            .and_then(|s| wake_deadline_from(frame_done_at, s));
                        let haptics = inner.app.take_haptics();
                        // SAFETY: `view` is a live `RuneView` on UIKit's main thread.
                        unsafe { inner.haptics.flush(view, haptics, frame.drew) };
                        let (nv_draws, nv_scale) = inner.app.native_view_draws();
                        inner.native_views.sync(view, nv_draws, nv_scale);
                        if let Some(cmd) = inner.app.take_native_view_focus_command() {
                            inner.native_views.schedule_focus(view, cmd);
                        }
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
                        let dismiss_kb = inner.app.take_keyboard_dismiss_request();
                        if let Some(snapshot) = inner.app.sample_text_session(inner.text_sessions.active()) {
                            let sync = inner.text_sessions.sync(snapshot);
                            if let Some(closed) = sync.closed_target {
                                inner.app.queue_keyboard_closed(closed);
                            }
                            text_effects.extend(sync.effects);
                        }
                        if dismiss_kb
                            && let Some(effect) = inner.text_sessions.dismiss_active()
                        {
                            text_effects.push(effect);
                        }
                        selection::sync_after_frame(inner, selection_ui);
                        if inner.state.hovering {
                            pending_pointer.sync_target = Some(inner.app.current_pointer_target());
                        }
                        if let Some(chrome) = inner.app.take_system_chrome_change() {
                            *pending_system_chrome = Some(chrome);
                        }
                        if inner.active_picker.is_none()
                            && pending.pick.is_none()
                            && let Some(req) = inner.app.take_file_dialog()
                        {
                            pending.pick = Some((Arc::clone(slot), req));
                        }
                        if pending.share.is_none() {
                            pending.share = inner.app.take_share(inner.waker.clone());
                        }
                        if pending.auth.is_none() {
                            pending.auth = inner.app.take_auth_session(inner.waker.clone());
                        }
                        if pending.look_up.is_none()
                            && let Some(req) = inner.app.take_look_up()
                        {
                            pending.look_up = Some(req);
                        }
                        inspect::pump(inner, slot, &mut queue, true);
                        queue.push_back(Event::FrameDone {
                            animating: frame.animating,
                            wake_after_secs: frame.wake_after_secs,
                            wake_from_clock_secs: frame.wake_from_clock_secs,
                        });
                    } else {
                        wake_deadline = None;
                        let _ = inner.app.take_haptics();
                        queue.push_back(Event::FrameDone {
                            animating: false,
                            wake_after_secs: None,
                            wake_from_clock_secs: None,
                        });
                    }
                }
                Effect::BackgroundTick => {
                    wake_deadline = None;
                    let (dirty, wake_after_secs) = inner.app.background_tick();
                    queue.push_back(Event::BackgroundTickDone {
                        dirty,
                        wake_after_secs,
                    });
                }
                Effect::SetBackgroundTask(active) => {
                    inner.bg_task.sync(active, slot);
                }
                Effect::Shutdown => {
                    slot.mark_destroying();
                    inner.inspect.shutdown(&mut *inner.app);
                    pending_pointer.teardown = true;
                    *pending_trackpad_teardown = true;
                    *pending_drag_drop_teardown = true;
                    *pending_large_content_teardown = true;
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
                    pending.pick = None;
                    pending.share = None;
                    pending.auth = None;
                    pending.look_up = None;
                    if let Some(active) = inner.active_picker.take() {
                        active.dismiss_and_cleanup();
                    }
                    inner.bg_task.end();
                    inner.network_monitor = None;
                    inner.security_scopes.clear();
                    // SAFETY: main-thread teardown of QuartzCore link, sentinel, and observers.
                    unsafe {
                        inner.display_link.invalidate();
                        inner.scroll_top.teardown();
                        lifecycle::remove_observers(&mut inner.observers);
                        lifecycle::remove_screenshot_observer(&mut inner.screenshot_observer);
                    }
                    inner.app.shutdown();
                }
            }
        }
        if let Some(signal) = lifecycle_signal && !inner.state.destroyed {
            inner.app.set_keep_awake_lifecycle(signal);
        }
        if is_wake && !inner.state.can_draw() && !inner.state.destroyed {
            inner.app.drain_background_remote_notifications();
        }
    }
    pending
}
