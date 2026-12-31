//! The `Effect` interpreter: one lifecycle-machine step run against the live host.

#![allow(unsafe_code)]

use std::ffi::c_void;
use std::ptr;
use std::sync::{Arc, Mutex};

use rune_core::android_ffi::{JNI_FALSE, JNIEnv, jboolean, jint, jlong, jmethodID, jobject, jvalue};

use crate::platform::android::bridge::{
    self, LocalRef, call_float_0, call_void_0, call_void_long, jni_clear_exception,
    jni_delete_global_ref,
};
use crate::platform::android::document;
use crate::platform::android::haptics;
use crate::platform::android::machine::{self, Effect, Event, Surface};
use crate::platform::android::picker::{PickAnswer, PickRequest, PickStep};
use crate::platform::android::presence::{PresenceRequest, PresenceStep};
use crate::platform::android::{pay_jni, presence_jni};
use crate::platform::android::selection::{self, Presentation};
use crate::platform::android::selection_jni;
use crate::platform::android::share::{self, ShareRequest};
use crate::platform::android::stack::{BackOutcome, DrawTopOutcome};
use crate::platform::android::surface::{AndroidSurface, ChoreographerTarget};
use crate::platform::android::a11y;

use super::ime::PendingImeCalls;
use super::jni::{deliver_file_pick_from_jni, deliver_share_result_from_jni, deliver_user_presence_from_jni};
use super::selection::step_selection;
use super::{HOST, Host, ViewBridge, apply_exclude_from_capture};

#[cfg(feature = "accessibility")]
pub(crate) unsafe fn schedule_a11y_wake(
    env: *mut JNIEnv,
    host: &Host,
    attempt: crate::machine::Attempt,
    delay: std::time::Duration,
) {
    let ms = delay.as_millis().clamp(1, i64::MAX as u128) as jlong;
    let args = [jvalue { j: jlong::from(attempt.0) }, jvalue { j: ms }];
    let guard = host.bridge.lock().unwrap_or_else(|e| e.into_inner());
    let Some(view) = guard.as_ref() else { return };
    // SAFETY: `env`, `view.obj`, and `schedule_a11y_wake_after` are valid `(JJ)V` JNI handles.
    unsafe {
        if let Some(call) = (**env).CallVoidMethodA {
            call(env, view.obj, view.schedule_a11y_wake_after, args.as_ptr());
            jni_clear_exception(env);
        }
    }
}

unsafe fn cancel_a11y_wake(env: *mut JNIEnv, host: &Host) {
    let guard = host.bridge.lock().unwrap_or_else(|e| e.into_inner());
    let Some(view) = guard.as_ref() else { return };
    // SAFETY: `env` is the UI thread's valid `JNIEnv*`.
    unsafe { call_void_0(env, view.obj, view.cancel_a11y_wake) };
}

pub(super) fn post_wake_from_any_thread(view_bridge: &Mutex<Option<ViewBridge>>) {
    let _ = bridge::with_jni_env(|env| {
        let guard = view_bridge.lock().unwrap_or_else(|e| e.into_inner());
        let Some(view) = guard.as_ref() else { return };
        // SAFETY: `env` is attached to this thread and `view` is held alive under `guard`.
        unsafe { call_void_0(env, view.obj, view.post_wake) };
    });
}

pub(super) fn apply_view_schedule(env: *mut JNIEnv, bridge: &Mutex<Option<ViewBridge>>, effect: Effect) {
    let guard = bridge.lock().unwrap_or_else(|e| e.into_inner());
    let Some(view) = guard.as_ref() else { return };
    match effect {
        // SAFETY: `env` is the UI thread's `JNIEnv*` and `view` is locked alive.
        Effect::ScheduleFrame => unsafe { call_void_0(env, view.obj, view.schedule_frame) },
        // SAFETY: `env` is the UI thread's `JNIEnv*` and `view` is locked alive.
        Effect::CancelFrame => unsafe { call_void_0(env, view.obj, view.cancel_frame) },
        Effect::CancelWakeTimer => {
            if !view.cancel_wake_timer.is_null() {
                // SAFETY: `env` is the UI thread's `JNIEnv*` and `view` is locked alive.
                unsafe { call_void_0(env, view.obj, view.cancel_wake_timer) };
            }
        }
        Effect::ScheduleWakeAfter(secs) => {
            let ms = (secs * 1000.0).ceil().clamp(1.0, i64::MAX as f64) as jlong;
            // SAFETY: `env` is the UI thread's `JNIEnv*` and `view` is locked alive.
            unsafe { call_void_long(env, view.obj, view.schedule_wake_after, ms) };
        }
        _ => {}
    }
}

fn apply_schedule(env: *mut JNIEnv, host: &Host, effect: Effect) {
    if host.stack.render_fallback.is_failed()
        && !matches!(effect, Effect::CancelFrame | Effect::CancelWakeTimer)
    {
        return;
    }
    apply_view_schedule(env, &host.bridge, effect);
}

struct PendingWindowGuard(*mut rune_core::android_ffi::ANativeWindow);

impl PendingWindowGuard {
    fn take(&mut self) -> *mut rune_core::android_ffi::ANativeWindow {
        std::mem::replace(&mut self.0, ptr::null_mut())
    }
}

impl Drop for PendingWindowGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` was acquired via `ANativeWindow_fromSurface` and was not adopted by `Host`.
            unsafe { rune_core::android_ffi::ANativeWindow_release(self.0) };
        }
    }
}

struct ShutdownBridgeGuard {
    env: *mut JNIEnv,
    bridge: Option<ViewBridge>,
}

impl Drop for ShutdownBridgeGuard {
    fn drop(&mut self) {
        if let Some(bridge) = self.bridge.take() {
            // SAFETY: `self.env` is the UI thread's `JNIEnv*` and `bridge.obj` is a live global ref.
            unsafe { jni_delete_global_ref(self.env, bridge.obj) };
        }
    }
}

struct AttachGuard<'a> {
    env: *mut JNIEnv,
    host: &'a mut Host,
    committed: bool,
}

impl Drop for AttachGuard<'_> {
    fn drop(&mut self) {
        if !self.committed {
            let follow = machine::step(&mut self.host.state, Event::SurfaceDestroyed);
            for next in follow {
                match next {
                    Effect::PointerCancel => self.host.stack.cancel_pointer(),
                    Effect::CancelFrame => {
                        #[cfg(feature = "accessibility")]
                        self.host.a11y.reset_throttle();
                        // SAFETY: `self.env` is the UI thread's valid `JNIEnv*`.
                        unsafe { cancel_a11y_wake(self.env, self.host) };
                        apply_view_schedule(self.env, &self.host.bridge, next);
                    }
                    Effect::DetachSurface => {
                        #[cfg(feature = "accessibility")]
                        self.host.a11y.reset_throttle();
                        // SAFETY: `self.env` is the UI thread's valid `JNIEnv*`.
                        unsafe { cancel_a11y_wake(self.env, self.host) };
                        let _ = self.host.stack.take_haptics();
                        if let Some(surface) = &mut self.host.surface {
                            surface.detach_surface();
                        }
                        self.host.release_native_window();
                    }
                    _ => {}
                }
            }
        }
    }
}

pub(super) fn dispatch(
    env: *mut JNIEnv,
    view_obj: jobject,
    event: Event,
    pending_window: *mut rune_core::android_ffi::ANativeWindow,
) -> bool {
    dispatch_with_target(env, view_obj, event, pending_window, ChoreographerTarget::default())
}

pub(super) fn dispatch_with_target(
    env: *mut JNIEnv,
    view_obj: jobject,
    event: Event,
    pending_window: *mut rune_core::android_ffi::ANativeWindow,
    frame_target: ChoreographerTarget,
) -> bool {
    let mut consumed_back = false;
    let mut pending_window = PendingWindowGuard(pending_window);
    // Local refs promoted under the bridge lock: Java code run before these calls (selection UI)
    // can re-enter and tear the view down, deleting its global ref.
    let mut pending_ime = PendingImeCalls::new();
    let mut pending_exclude_from_capture: Option<(LocalRef, jmethodID, bool)> = None;
    let mut pending_translucent: Option<(LocalRef, jmethodID, bool)> = None;
    let mut pending_pointer_icon: Option<(LocalRef, jmethodID, i32)> = None;
    let mut pending_pointer_capture: Option<(LocalRef, jmethodID, bool)> = None;
    let mut pending_back_intercept: Option<(LocalRef, jmethodID, bool)> = None;
    let mut pending_device_signals: Option<(LocalRef, jmethodID, i32)> = None;
    let mut pending_color_scheme: Option<(LocalRef, jmethodID, i32)> = None;
    let mut pending_first_frame: Option<(LocalRef, jmethodID)> = None;
    let mut pending_render_error: Option<(LocalRef, jmethodID, String)> = None;
    let mut pending_picks: Vec<(Arc<Mutex<Option<ViewBridge>>>, PickRequest)> = Vec::new();
    let mut pending_presences: Vec<(Arc<Mutex<Option<ViewBridge>>>, PresenceRequest)> = Vec::new();
    let mut pending_shares: Vec<(Arc<Mutex<Option<ViewBridge>>>, ShareRequest)> = Vec::new();
    let mut pending_auth = None;
    let mut pending_payments = Vec::new();
    let mut shutdown_bridge = ShutdownBridgeGuard { env, bridge: None };
    let mut pending_ui: Option<(Arc<Mutex<Option<ViewBridge>>>, f32, Presentation)> = None;
    #[cfg(feature = "accessibility")]
    let mut queued_a11y_events: Option<rune_a11y::android::QueuedEvents> = None;
    #[cfg(feature = "accessibility")]
    let mut queued_a11y_pane_events: Vec<crate::a11y::android::semantics::PaneEvent> = Vec::new();
    #[cfg(feature = "media")]
    if matches!(event, Event::Stopped) {
        crate::video::android_bridge::pause_all_android_players();
    }
    let is_suspend = matches!(
        event,
        Event::Paused
            | Event::Stopped
            | Event::SurfaceDestroyed
            | Event::DetachForConfigChange
            | Event::Destroy
    );
    let is_resume = matches!(event, Event::Resumed | Event::SurfaceCreated { .. });
    let refresh_hz = if matches!(event, Event::Resumed | Event::SurfaceCreated { .. } | Event::SurfaceChanged { .. })
        && !view_obj.is_null()
    {
        let method = HOST.with(|slot| {
            slot.borrow()
                .as_ref()
                .filter(|host| !host.state.is_inactive() && host.matches_view(env, view_obj))
                .and_then(|host| {
                    host.bridge
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .as_ref()
                        .map(|v| v.target_refresh_hz)
                })
        });
        match method {
            // SAFETY: `env` is the UI thread's valid `JNIEnv*`, `view_obj` is live, and `HOST` is not borrowed.
            Some(m) if !m.is_null() => unsafe { call_float_0(env, view_obj, m) },
            _ => None,
        }
    } else {
        None
    };

    HOST.with(|slot| {
        let mut borrow = slot.borrow_mut();
        let Some(host) = borrow.as_mut() else { return };
        if (matches!(event, Event::TrimMemory(_)) && view_obj.is_null())
            || (matches!(event, Event::ClockChanged(_)) && view_obj.is_null())
            || !host.matches_view(env, view_obj)
        {
            return;
        }
        if let Some(hz) = refresh_hz {
            host.perf_hint.set_target_hz(hz);
            host.stack.set_refresh_hz(hz);
        }
        if is_suspend {
            host.perf_hint.on_suspend();
            let (apply, _) = step_selection(host, selection::Event::Suspend);
            if let Some(p) = apply {
                pending_ui = Some((Arc::clone(&host.bridge), host.current_scale(), p));
            }
        }
        if matches!(event, Event::SurfaceDestroyed) {
            host.stack.render_fallback.on_surface_destroyed();
        }
        let effects = machine::step(&mut host.state, event);
        let mut shutdown = false;

        for effect in effects {
            match effect {
                Effect::AttachSurface { viewport, scale } => {
                    let mut guard = AttachGuard { env, host, committed: false };
                    let incoming = pending_window.take();
                    if !incoming.is_null() {
                        if let Some(surface) = &mut guard.host.surface {
                            surface.detach_surface();
                        }
                        guard.host.release_native_window();
                        guard.host.native_window = incoming;
                        guard.host.stack.render_fallback.on_surface_created();
                    }
                    if !guard.host.native_window.is_null()
                        && let Some((size, applied_scale)) = guard.host.attach_active_surface(viewport, scale)
                    {
                        guard.host.stack.set_viewport(size, applied_scale);
                        let _ = guard.host.stack.pump();
                        // SAFETY: `host.native_window` stays live until `release_native_window`,
                        // which always calls `perf_hint.clear_native_window()` first.
                        unsafe {
                            guard.host.perf_hint.set_native_window(
                                guard.host.native_window.cast::<c_void>(),
                            );
                        }
                        guard.committed = true;
                    }
                }
                Effect::ResizeSurface { viewport, scale } => {
                    host.perf_hint.on_workload_spike(crate::time::now(), host.present_worker_tid());
                    if let Some(surface) = &mut host.surface {
                        if let Some((size, applied_scale)) = surface.resize(viewport, scale) {
                            host.stack.set_viewport(size, applied_scale);
                        }
                    } else if host.has_cpu_surface() {
                        if let Some((size, applied_scale)) = host.resize_cpu_surface(viewport, scale) {
                            host.stack.set_viewport(size, applied_scale);
                        }
                    } else {
                        host.stack.set_viewport(viewport, scale);
                    }
                }
                Effect::DetachSurface => {
                    #[cfg(feature = "accessibility")]
                    host.a11y.reset_throttle();
                    // SAFETY: `env` is the UI thread's valid `JNIEnv*`.
                    unsafe { cancel_a11y_wake(env, host) };
                    let _ = host.stack.take_haptics();
                    let _ = host.stack.pointer_capture_changed(false);
                    if let Some(surface) = &mut host.surface { surface.detach_surface(); }
                    host.release_native_window();
                    host.stack.render_fallback.on_surface_destroyed();
                }
                Effect::SetSafeArea(insets) => host.stack.set_safe_area(insets),
                Effect::SetKeyboardInset(points) => host.stack.set_keyboard_inset(points),
                Effect::SetDisplayFeatures(features) => host.stack.set_display_features(features),
                Effect::SetDark(dark) => host.stack.set_dark(dark),
                Effect::SetAccent(accent) => host.stack.set_accent(accent),
                Effect::SetReducedTransparency(reduced) => host.stack.set_reduced_transparency(reduced),
                Effect::SetReducedMotion(reduced) => host.stack.set_reduced_motion(reduced),
                Effect::SetIncreasedContrast(increased) => host.stack.set_increased_contrast(increased),
                Effect::SetScreenReader(active) => host.stack.set_screen_reader(active),
                Effect::SetTextScale(scale) => host.stack.set_text_scale(scale),
                Effect::SetLanguages(langs) => host.stack.set_languages(langs),
                Effect::SetNetworkStatus(status) => host.stack.set_network_status(status),
                Effect::NetworkPathChanged => {
                    host.stack.notify_network_path_change();
                    if host.state.can_draw() {
                        let follow = machine::step(&mut host.state, Event::Wake);
                        for next in follow {
                            apply_schedule(env, host, next);
                        }
                    }
                }
                Effect::SetHourCycle(cycle) => host.stack.set_hour_cycle(cycle),
                Effect::SetVisible(visible) => host.stack.set_host_visible(visible),
                Effect::SetActive(active) => host.stack.set_host_focused(active),
                Effect::SetTouchControls(touch) => host.stack.set_touch_controls(touch),
                Effect::SetTouchLongPress(secs) => host.stack.set_touch_long_press(secs),
                Effect::Touch(touch) => host.dispatch_touch_with_perf(touch),
                Effect::PointerHover { x, y, telemetry } => host.stack.pointer_hover(x, y, telemetry),
                Effect::PointerMove { x, y, telemetry } => host.stack.pointer_move(x, y, telemetry),
                Effect::PointerButton { x, y, button, pressed, telemetry } => {
                    if pressed {
                        host.perf_hint.on_gesture_wake(crate::time::now(), host.present_worker_tid());
                    }
                    host.stack.mouse_button(x, y, button, pressed, telemetry);
                }
                Effect::PointerCancel => host.stack.cancel_pointer(),
                Effect::PointerLeave => host.stack.pointer_leave(),
                Effect::Wheel(wheel) => {
                    host.perf_hint.on_gesture_wake(crate::time::now(), host.present_worker_tid());
                    host.stack.wheel(wheel);
                }
                Effect::PointerMotion { dx, dy } => host.stack.pointer_motion(dx, dy),
                Effect::PointerCaptureChanged(captured) => {
                    let _ = host.stack.pointer_capture_changed(captured);
                }
                Effect::DispatchBack => {
                    let consumed = host.stack.handle_back() == BackOutcome::Consumed;
                    consumed_back = consumed;
                    let follow = machine::step(&mut host.state, Event::BackDone { consumed });
                    for next in follow {
                        apply_schedule(env, host, next);
                    }
                }
                Effect::DispatchBackGesture(gesture) => {
                    let consumed = host.stack.handle_back_gesture(gesture) == BackOutcome::Consumed;
                    if consumed && matches!(gesture, crate::BackGestureEvent::Started { .. }) {
                        host.perf_hint.on_gesture_start(crate::time::now(), host.present_worker_tid());
                    }
                    if gesture.is_commit() {
                        consumed_back = consumed;
                    }
                    let follow = machine::step(&mut host.state, Event::BackDone { consumed });
                    for next in follow {
                        apply_schedule(env, host, next);
                    }
                }
                Effect::FinishComposition => {
                    host.stack.finish_composition();
                    host.stack.clear_ime_window();
                }
                Effect::SetIme { editor, restart } => {
                    if editor.is_none() { host.stack.clear_ime_window(); }
                    // SAFETY: `env` is the UI thread's valid `JNIEnv*`.
                    unsafe { pending_ime.record_set_ime(env, &host.bridge, editor, None, restart) };
                }
                Effect::CancelFrame => {
                    #[cfg(feature = "accessibility")]
                    host.a11y.reset_throttle();
                    // SAFETY: `env` is the UI thread's valid `JNIEnv*`.
                    unsafe { cancel_a11y_wake(env, host) };
                    apply_view_schedule(env, &host.bridge, effect);
                }
                Effect::ScheduleFrame => {
                    if matches!(host.state.surface, Surface::Attached { .. }) {
                        apply_schedule(env, host, effect);
                    }
                }
                Effect::ScheduleWakeAfter(_) => {
                    apply_schedule(env, host, effect);
                }
                Effect::CancelWakeTimer => {
                    apply_view_schedule(env, &host.bridge, effect);
                }
                Effect::BackgroundTick => {
                    let (dirty, wake_after_secs) = host.stack.background_tick();
                    let _ = host.stack.take_haptics();
                    let follow = machine::step(
                        &mut host.state,
                        Event::BackgroundTickDone {
                            dirty,
                            wake_after_secs,
                        },
                    );
                    for next in follow {
                        apply_schedule(env, host, next);
                    }
                }
                Effect::DrawFrame => {
                    if host.stack.render_fallback.is_failed() {
                        apply_view_schedule(env, &host.bridge, Effect::CancelFrame);
                        continue;
                    }
                    let mut pre_draw_changed = false;
                    #[cfg(feature = "accessibility")]
                    if host.stack.a11y_receive(&mut host.a11y) {
                        pre_draw_changed = true;
                    }
                    // Pump pending opens/shows and WindowHandle requests before drawing so a newly
                    // visible secure page never presents a frame before FLAG_SECURE and
                    // SurfaceView.setSecure(true) are applied on the UI thread.
                    if host.stack.pump() {
                        pre_draw_changed = true;
                        host.perf_hint.on_gesture_start(crate::time::now(), host.present_worker_tid());
                    }
                    // Fail closed: never draw a secure page while capture exclusion is not yet
                    // confirmed applied to RuneView (including when the bridge is missing,
                    // LocalRef::promote fails, or Kotlin setExcludeFromCapture throws).
                    if host.stack.exclude_from_capture() && !host.exclude_from_capture {
                        if let Some(sync) = host.take_exclude_from_capture_sync(env) {
                            pending_exclude_from_capture = Some(sync);
                            for next in machine::step(&mut host.state, Event::Wake) {
                                apply_schedule(env, host, next);
                            }
                        } else {
                            host.state.pending_wake = true;
                        }
                        continue;
                    }
                    let frame_started = crate::time::now();
                    let present_tid = host.present_worker_tid();
                    host.perf_hint.on_frame_start(frame_started, present_tid);
                    let wants_gpu_timing = super::super::surface::telemetry::should_arm_gpu_timing(
                        host.perf_hint.supports_work_duration_v2(),
                        host.stack.top_wants_gpu_timing(),
                    );
                    let frame_result = if let Some(surface) = host.surface.as_mut() {
                        surface.set_wants_gpu_timing(wants_gpu_timing);
                        match host.stack.draw_top(surface, frame_target) {
                            DrawTopOutcome::Ready(drawn) => {
                                if drawn.0.drew {
                                    let draw_wall_ns = frame_started.elapsed().as_nanos().min(u64::MAX as u128) as u64;
                                    let timing = surface.take_frame_timing_nanos();
                                    host.perf_hint.on_frame_complete(
                                        crate::time::now(),
                                        true,
                                        surface.present_worker_tid(),
                                        draw_wall_ns,
                                        timing.wait_present_ns,
                                        timing.submit_ns,
                                        timing.armed_gpu_seq,
                                        timing.completed_gpu(),
                                    );
                                }
                                Some(drawn)
                            }
                            DrawTopOutcome::None => None,
                            DrawTopOutcome::Error { window_key, message } => {
                                let drawn = host.handle_gpu_draw_error(window_key.as_deref(), message, frame_target);
                                if drawn.is_none()
                                    && host.has_cpu_surface()
                                    && host.stack.exclude_from_capture()
                                    && !host.exclude_from_capture
                                {
                                    if let Some(sync) = host.take_exclude_from_capture_sync(env) {
                                        pending_exclude_from_capture = Some(sync);
                                        for next in machine::step(&mut host.state, Event::Wake) {
                                            apply_schedule(env, host, next);
                                        }
                                    } else {
                                        host.state.pending_wake = true;
                                    }
                                    continue;
                                }
                                drawn
                            }
                        }
                    } else if host.has_cpu_surface() {
                        host.draw_top_cpu(frame_target)
                    } else {
                        None
                    };
                    if let Some((outcome, pending_haptics, pick_step, presence_step, share_req, (editor, window_sync))) = frame_result {
                        if pending_first_frame.is_none() {
                            pending_first_frame = host.take_first_frame_notify(env, outcome.drew);
                        }
                        if !pending_haptics.is_empty() {
                            let play_haptics = outcome.drew
                                || host.surface.as_ref().is_some_and(AndroidSurface::last_frame_skipped_unchanged);
                            let guard = host.bridge.lock().unwrap_or_else(|e| e.into_inner());
                            if let Some(v) = guard.as_ref() {
                                // SAFETY: `env` is the UI thread's `JNIEnv*` and `v` is locked.
                                unsafe { haptics::flush_jni(env, v.obj, v.perform_haptic, v.api_level, play_haptics, pending_haptics) };
                            }
                        }
                        let mut needs_redraw = outcome.animating;
                        match pick_step {
                            PickStep::None => {}
                            PickStep::Refused => needs_redraw = true,
                            PickStep::Start(req) => pending_picks.push((Arc::clone(&host.bridge), req)),
                        }
                        if let PresenceStep::Start(req) = presence_step {
                            pending_presences.push((Arc::clone(&host.bridge), req));
                        }
                        if let Some(req) = share_req { pending_shares.push((Arc::clone(&host.bridge), req)); }
                        if pending_auth.is_none() {
                            pending_auth = host.stack.take_auth_session().map(|s| (Arc::clone(&host.bridge), s));
                        }
                        if let Some(plan) = host.stack.take_pending_payment(&mut needs_redraw) { pending_payments.push((Arc::clone(&host.bridge), plan)); }
                        let now = host.now_secs();
                        let snap = host.stack.selection_snapshot();
                        let menu = host.stack.take_text_menu(snap.is_some_and(|s| s.can_select_all));
                        let (apply, sel_frame) = step_selection(host, selection::Event::Sync { now, snapshot: snap, menu });
                        if let Some(p) = apply {
                            pending_ui = Some((Arc::clone(&host.bridge), host.current_scale(), p));
                        }
                        needs_redraw |= sel_frame;
                        let wake = selection_jni::merge_wake(outcome.wake_after_secs, host.selection.wake_after_secs(now));
                        let field_bounds_px = editor.bounds_px;
                        let follow = machine::step(
                            &mut host.state,
                            Event::FrameDone {
                                drew: outcome.drew,
                                animating: needs_redraw,
                                wake_after_secs: wake,
                                editor: editor.config,
                                ime_restart: editor.reset || window_sync.restart_input,
                                field_tap: editor.field_tap,
                            },
                        );
                        for next in follow {
                            if let Effect::SetIme { editor, restart } = next {
                                // SAFETY: `env` is the UI thread's valid `JNIEnv*`.
                                unsafe {
                                    pending_ime.record_set_ime(
                                        env,
                                        &host.bridge,
                                        editor,
                                        field_bounds_px,
                                        restart,
                                    );
                                }
                            } else {
                                apply_schedule(env, host, next);
                            }
                        }
                        // SAFETY: `env` is the UI thread's valid `JNIEnv*`.
                        unsafe {
                            pending_ime.record_selection(
                                env,
                                &host.bridge,
                                host.state.ime_editor.is_some(),
                                window_sync.update_selection,
                            );
                        }
                        #[cfg(feature = "accessibility")]
                        if let Some(sync) = host.stack.a11y_sync(&mut host.a11y, crate::time::now()) {
                            if let Some((attempt, delay)) = sync.wake_after {
                                // SAFETY: `env` is the UI thread's valid `JNIEnv*`.
                                unsafe { schedule_a11y_wake(env, host, attempt, delay) };
                            }
                            queued_a11y_events = sync.events;
                            queued_a11y_pane_events = sync.pane_events;
                        }
                        if super::inspect::pump_host(env, host) {
                            for next in machine::step(&mut host.state, Event::Wake) {
                                apply_schedule(env, host, next);
                            }
                        }
                    } else if host.stack.render_fallback.is_failed() {
                        apply_view_schedule(env, &host.bridge, Effect::CancelFrame);
                    } else {
                        let inspect_woke = super::inspect::pump_host(env, host);
                        let ime_editor = host.state.ime_editor;
                        let follow = machine::step(
                            &mut host.state,
                            Event::FrameDone {
                                drew: false,
                                animating: pre_draw_changed || inspect_woke,
                                wake_after_secs: None,
                                editor: ime_editor,
                                ime_restart: false,
                                field_tap: false,
                            },
                        );
                        for next in follow {
                            apply_schedule(env, host, next);
                        }
                    }
                }
                Effect::DetachHost => {
                    #[cfg(feature = "accessibility")]
                    host.a11y.reset_throttle();
                    // SAFETY: `env` is the UI thread's valid `JNIEnv*`.
                    unsafe { cancel_a11y_wake(env, host) };
                    apply_view_schedule(env, &host.bridge, Effect::CancelFrame);
                    apply_view_schedule(env, &host.bridge, Effect::CancelWakeTimer);
                    if let Some(detached) = host.take_bridge_for_detach(env) {
                        shutdown_bridge.bridge = Some(detached);
                    }
                }
                Effect::TrimMemory(action) => {
                    host.trim_cpu_surface(action.release_all());
                    let stale = host.stack.trim_memory_on_surface(host.surface.as_ref(), action);
                    if stale && host.state.can_draw() {
                        let follow = machine::step(&mut host.state, Event::Wake);
                        for next in follow {
                            apply_schedule(env, host, next);
                        }
                    }
                }
                Effect::ClockChanged(kind) => {
                    host.stack.notify_clock_change(kind);
                    if host.state.can_draw() {
                        let follow = machine::step(&mut host.state, Event::Wake);
                        for next in follow {
                            apply_schedule(env, host, next);
                        }
                    }
                }
                Effect::Shake | Effect::Screenshot => {
                    let handled = if matches!(effect, Effect::Shake) { host.stack.dispatch_shake() } else { host.stack.dispatch_screenshot() };
                    if handled && host.state.can_draw() {
                        for next in machine::step(&mut host.state, Event::Wake) { apply_schedule(env, host, next); }
                    }
                }
                Effect::Shutdown => {
                    #[cfg(feature = "accessibility")]
                    host.a11y.reset_throttle();
                    // SAFETY: `env` is the UI thread's valid `JNIEnv*`.
                    unsafe { cancel_a11y_wake(env, host) };
                    shutdown = true;
                }
            }
        }
        if !shutdown
            && !host.state.detached
            && is_resume
            && host.state.resumed
            && matches!(host.state.surface, Surface::Attached { .. })
        {
            let (apply, _) = step_selection(host, selection::Event::Resume);
            if let Some(p) = apply {
                pending_ui = Some((Arc::clone(&host.bridge), host.current_scale(), p));
            }
        }
        if !shutdown && !host.state.detached {
            if pending_exclude_from_capture.is_none() { pending_exclude_from_capture = host.take_exclude_from_capture_sync(env); }
            pending_translucent = host.take_surface_translucent_sync(env);
            pending_pointer_icon = host.take_pointer_icon_sync(env);
            pending_pointer_capture = host.take_pointer_capture_sync(env);
            pending_back_intercept = host.take_back_gesture_intercept_sync(env);
            pending_device_signals = host.take_device_signals_sync(env);
            pending_color_scheme = host.take_color_scheme_sync(env);
            if pending_render_error.is_none() { pending_render_error = host.take_render_error_notify(env); }
            let scale = host.current_scale();
            // SAFETY: `env` is the UI thread's valid `JNIEnv*`.
            unsafe { pending_ime.record_dismiss_from_stack(env, &host.bridge, &mut host.stack, scale) };
        }
        if shutdown {
            shutdown_bridge.bridge = host.take_bridge_for_shutdown(env);
            *borrow = None;
        }
    });

    if let Some(sync) = pending_exclude_from_capture {
        // SAFETY: `env` is the UI thread's `JNIEnv*`, `sync.0` is an owned local ref, and `HOST`
        // is not borrowed (needed because updating `SurfaceView.setSecure` can synchronously
        // re-enter).
        unsafe { apply_exclude_from_capture(env, sync) };
    }

    // SAFETY: `env` is the UI thread's `JNIEnv*`, each local ref is owned, and `HOST` is not borrowed.
    unsafe {
        super::first_frame::invoke_first_frame_presented(env, pending_first_frame);
        super::render_error::invoke_render_error(env, pending_render_error);
        super::apply_bool_sync(env, pending_translucent);
        super::apply_int_sync(env, pending_pointer_icon);
        super::apply_bool_sync(env, pending_pointer_capture);
        super::apply_bool_sync(env, pending_back_intercept);
        super::apply_int_sync(env, pending_device_signals);
        super::apply_int_sync(env, pending_color_scheme);
    }

    #[cfg(feature = "accessibility")]
    if let Some(events) = queued_a11y_events {
        // SAFETY: `HOST` borrow has ended; raise queued events on the UI thread.
        unsafe { a11y::raise_events(env, view_obj, events) };
    }
    #[cfg(feature = "accessibility")]
    if !queued_a11y_pane_events.is_empty() {
        // SAFETY: `HOST` borrow has ended; raise queued pane transition events on the UI thread.
        unsafe { a11y::raise_pane_events(env, view_obj, &queued_a11y_pane_events) };
    }
    #[cfg(not(feature = "accessibility"))]
    let _ = view_obj;

    if let Some((bridge, scale, p)) = pending_ui {
        // SAFETY: `env` is the UI thread's `JNIEnv*` and `HOST` is not borrowed.
        unsafe { selection_jni::apply_presentation_bridge(env, &bridge, scale, p) };
    }

    // Run `setImeState`, `updateImeSelection`, and SAF pickers after releasing the `HOST`
    // RefCell borrow so synchronous Java callbacks cannot re-enter a borrowed `HOST`.
    // SAFETY: `env` is the UI thread's valid `JNIEnv*` and `HOST` is not borrowed.
    unsafe { pending_ime.flush(env) };
    drop(shutdown_bridge);
    drop(pending_window);
    for (bridge, req) in pending_picks {
        let id = req.id;
        if let Err(err) = document::start_pick(env, &bridge, &req) {
            deliver_file_pick_from_jni(env, ptr::null_mut(), id, PickAnswer::Error(err));
        }
    }
    for (bridge, req) in pending_presences {
        let id = req.id;
        if let Err(err) = presence_jni::start_presence(env, &bridge, &req) {
            deliver_user_presence_from_jni(env, id, Err(err));
        }
    }
    for (bridge, req) in pending_shares {
        let id = req.id;
        if let Err(err) = share::jni::start_share(env, &bridge, &req) {
            deliver_share_result_from_jni(env, ptr::null_mut(), id, Err(err));
        }
    }
    if let Some((bridge, shown)) = pending_auth {
        crate::platform::android::auth::jni::start_auth_session(env, &bridge, shown);
    }
    pay_jni::flush_pending(env, pending_payments);
    consumed_back
}

/// JNI entry point forwarding `ConnectivityManager` updates from `RuneView.kt`.
pub(super) unsafe extern "system" fn native_network_status(
    env: *mut JNIEnv,
    this: jobject,
    online: jboolean,
    expensive: jboolean,
    constrained: jboolean,
    kind_code: jint,
) {
    bridge::jni_guard((), || {
        let status = crate::platform::network::decode_android_status(
            online != JNI_FALSE,
            expensive != JNI_FALSE,
            constrained != JNI_FALSE,
            kind_code,
        );
        _ = dispatch(env, this, Event::NetworkStatusChanged(status), ptr::null_mut());
    })
}

pub(super) unsafe extern "system" fn native_network_path_changed(
    env: *mut JNIEnv,
    this: jobject,
) {
    bridge::jni_guard((), || {
        _ = dispatch(env, this, Event::NetworkPathChanged, ptr::null_mut());
    })
}
