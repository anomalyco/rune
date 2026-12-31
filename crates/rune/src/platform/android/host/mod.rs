//! JNI bridge between `dev.rune.RuneView` (Android UI thread), a shared [`AndroidSurface`],
//! and Rune's in-activity [`PageStack`].
//!
//! `rune::android_main!` exports `JNI_OnLoad`, which stores `JavaVM*`, binds all `RuneView`
//! native methods via `RegisterNatives`, installs logcat forwarding, and records the app entry
//! function. When `RuneView` initializes on the UI thread, `nativeInit` invokes the app entry
//! function; `App::try_run` and `run_windows` hand their window specs into the thread-local
//! Android host slot and return immediately so Android's `Looper` and `Choreographer` drive every
//! frame.
//!
//! The native methods and their `RegisterNatives` table live in [`jni`], text-selection routing in
//! [`selection`], and the `Effect` interpreter that runs a machine step in [`emit`].

#![allow(unsafe_code)]

use std::cell::RefCell;
use std::ffi::CStr;
use std::ptr;
use std::sync::{Arc, Mutex, OnceLock};

use rune_core::android_ffi::{JNIEnv, jmethodID, jobject};

use crate::app::App;
use crate::runtime::Waker;
use crate::windows::{AnyWindowSpec, Display, WindowSpec};

use super::bridge::{self, jni_clear_exception, jni_delete_global_ref};
use super::machine::{State, Surface};
use super::stack::PageStack;
use super::surface::AndroidSurface;

use self::emit::post_wake_from_any_thread;

mod back;
mod emit;
mod first_frame;
mod ime;
mod insets;
mod inspect;
mod jni;
mod render_error;
mod saved_state;
mod selection;
mod signals;
mod touch;

pub use self::jni::{jni_on_load, jni_on_load_with_options};
#[cfg(test)]
pub(super) use self::first_frame::FirstFrameLatch;
#[cfg(test)]
pub(super) use self::ime::{PendingImeState, PendingImeSync, encode_ime_dismiss_command};
#[cfg(feature = "accessibility")]
pub(super) use self::emit::schedule_a11y_wake;
pub(super) use self::jni::{
    deliver_file_pick_from_jni, deliver_ime_edit, deliver_key_up, deliver_text_input,
    deliver_payment_from_jni, deliver_share_result_from_jni, deliver_user_presence_from_jni,
    query_ime_window,
};
pub(super) use self::selection::{
    handle_selection_caret_tap, handle_selection_grab, handle_selection_move,
    handle_selection_release, handle_selection_toolbar_action,
};

static APP_ENTRY: OnceLock<fn()> = OnceLock::new();

/// JNI global reference to the live `dev.rune.RuneView` instance and its cached Java callbacks.
pub(super) struct ViewBridge {
    pub(super) obj: jobject,
    schedule_frame: jmethodID,
    cancel_frame: jmethodID,
    schedule_wake_after: jmethodID,
    cancel_wake_timer: jmethodID,
    post_wake: jmethodID,
    perform_haptic: jmethodID,
    set_ime_state: jmethodID,
    update_ime_selection: jmethodID,
    control_ime_dismiss: jmethodID,
    schedule_a11y_wake_after: jmethodID,
    cancel_a11y_wake: jmethodID,
    api_level: i32,
    pub(super) start_document_pick: jmethodID,
    pub(super) start_photo_pick: jmethodID,
    pub(super) start_user_presence: jmethodID,
    pub(super) start_share: jmethodID,
    pub(super) start_auth_session: jmethodID,
    pub(super) open_document: jmethodID,
    pub(super) update_selection_ui: jmethodID,
    pub(super) set_surface_translucent: jmethodID,
    pub(super) set_exclude_from_capture: jmethodID,
    pub(super) set_pointer_icon: jmethodID,
    pub(super) set_back_gesture_intercept: jmethodID,
    pub(super) set_device_signal_mask: jmethodID,
    pub(super) set_color_scheme: jmethodID,
    pub(super) target_refresh_hz: jmethodID,
    pub(super) on_first_frame_presented: jmethodID,
    pub(super) on_render_error_reported: jmethodID,
}

// SAFETY: JNI global references and `jmethodID`s are process-wide and safe to pass across threads
// when accessed through a thread-attached `JNIEnv*`.
unsafe impl Send for ViewBridge {}
// SAFETY: all mutations/destruction are synchronized by the owning `Mutex`.
unsafe impl Sync for ViewBridge {}

impl ViewBridge {
    unsafe fn bind(env: *mut JNIEnv, view: jobject) -> Option<Self> {
        // SAFETY: `env` and `view` are valid JNI handles passed to `nativeInit`/`nativeReattach`.
        unsafe {
            let get_class = (**env).GetObjectClass?;
            let new_global = (**env).NewGlobalRef?;
            let cls = get_class(env, view);
            if cls.is_null() { jni_clear_exception(env); return None; }
            // `method_id` clears each failed lookup's exception before the next lookup runs.
            let get_method = |name: &CStr, sig: &CStr| bridge::method_id(env, cls, name, sig);
            let schedule_frame = get_method(c"scheduleFrame", c"()V");
            let cancel_frame = get_method(c"cancelFrame", c"()V");
            let schedule_wake_after = get_method(c"scheduleWakeAfter", c"(J)V");
            let post_wake = get_method(c"postWake", c"()V");
            let perform_haptic = get_method(c"performHaptic", c"(I)V");
            let set_ime_state = get_method(c"setImeState", c"(ZZIILjava/lang/String;ZIIIIZ)V");
            let update_ime_selection = get_method(c"updateImeSelection", c"(IIII)V");
            let schedule_a11y_wake_after = get_method(c"scheduleA11yWakeAfter", c"(JJ)V");
            let cancel_a11y_wake = get_method(c"cancelA11yWake", c"()V");
            let start_document_pick = get_method(
                c"startDocumentPick",
                c"(JZZLjava/lang/String;Ljava/lang/String;[Ljava/lang/String;)V",
            );
            let open_document = get_method(
                c"openDocument",
                c"(Ljava/lang/String;Ljava/lang/String;)Landroid/os/ParcelFileDescriptor;",
            );
            if schedule_frame.is_null()
                || cancel_frame.is_null()
                || schedule_wake_after.is_null()
                || post_wake.is_null()
                || perform_haptic.is_null()
                || set_ime_state.is_null()
                || update_ime_selection.is_null()
                || schedule_a11y_wake_after.is_null()
                || cancel_a11y_wake.is_null()
                || start_document_pick.is_null()
                || open_document.is_null()
            {
                if let Some(del) = (**env).DeleteLocalRef { del(env, cls); }
                return None;
            }
            let open_url = get_method(c"openUrl", c"(Ljava/lang/String;)Ljava/lang/String;");
            let open_in_app = get_method(c"openInAppBrowser", c"(Ljava/lang/String;)Ljava/lang/String;");
            let get_clipboard = get_method(c"getClipboard", c"()Ldev/rune/RuneClipboard;");
            let get_credentials = get_method(c"getCredentials", c"()Ldev/rune/RuneCredentials;");
            let get_app_widget = get_method(c"getAppWidget", c"()Ldev/rune/RuneAppWidget;");
            let request_spell_check = get_method(c"requestSpellCheck", c"(JLjava/lang/String;I)Z");
            let update_selection_ui = get_method(c"updateSelectionUi", super::selection_jni::UPDATE_SELECTION_UI_SIG);
            let set_surface_translucent = get_method(c"setSurfaceTranslucent", c"(Z)V");
            let set_exclude_from_capture = get_method(c"setExcludeFromCapture", c"(Z)V");
            let set_pointer_icon = get_method(c"setPointerIconType", c"(I)V");
            let set_back_gesture_intercept = get_method(c"setBackGestureInterceptEnabled", c"(Z)V");
            let control_ime_dismiss = get_method(c"controlImeDismiss", c"(II)V");
            let set_device_signal_mask = signals::lookup_method(env, cls);
            let set_color_scheme = get_method(c"setColorScheme", c"(I)V");
            let start_user_presence =
                get_method(c"startUserPresence", c"(JLjava/lang/String;Ljava/lang/String;Z)V");
            let start_photo_pick = get_method(c"startPhotoPick", c"(JII)V");
            let start_share = super::share::jni::lookup_method(env, cls);
            let start_auth_session = super::auth::jni::lookup_method(env, cls);
            let target_refresh_hz = get_method(c"targetRefreshHz", c"()F");
            let cancel_wake_timer = get_method(c"cancelWakeTimer", c"()V");
            let on_first_frame_presented = first_frame::lookup_method(env, cls);
            let on_render_error_reported = render_error::lookup_method(env, cls);
            if let Some(del) = (**env).DeleteLocalRef { del(env, cls); }
            if !open_url.is_null() { bridge::set_link_target(env, view, open_url, open_in_app); }
            if !get_clipboard.is_null() { bridge::init_clipboard(env, view, get_clipboard); }
            if !get_credentials.is_null() { super::credentials_jni::init_credentials(env, view, get_credentials); }
            if !get_app_widget.is_null() { super::widget::init_app_widget(env, view, get_app_widget); }
            if !request_spell_check.is_null() {
                super::spell_jni::set_spell_target(env, view, request_spell_check);
            }
            bridge::capture_application_context(env, view);
            super::dirs::capture_from_view(env, view);
            let global = new_global(env, view);
            if global.is_null() { jni_clear_exception(env); return None; }
            let api_level = super::haptics::read_sdk_int(env);
            Some(Self {
                obj: global,
                schedule_frame,
                cancel_frame,
                schedule_wake_after,
                cancel_wake_timer,
                post_wake,
                perform_haptic,
                set_ime_state,
                update_ime_selection,
                control_ime_dismiss,
                schedule_a11y_wake_after,
                cancel_a11y_wake,
                api_level,
                start_document_pick,
                start_photo_pick,
                start_user_presence,
                start_share,
                start_auth_session,
                open_document,
                update_selection_ui,
                set_surface_translucent,
                set_exclude_from_capture,
                set_pointer_icon,
                set_back_gesture_intercept,
                set_device_signal_mask,
                set_color_scheme,
                target_refresh_hz,
                on_first_frame_presented,
                on_render_error_reported,
            })
        }
    }
}

pub(super) struct Host {
    state: State,
    selection: super::selection::State,
    started_at: std::time::Instant,
    pub(super) stack: PageStack,
    pub(super) has_initial: bool,
    pub(super) surface: Option<AndroidSurface>,
    #[cfg(feature = "cpu-boot")]
    pub(super) cpu_surface: Option<super::surface::cpu::CpuSurface>,
    perf_hint: super::perf_hint::AndroidPerfHint,
    surface_translucent: bool,
    exclude_from_capture: bool,
    pointer_icon: i32,
    back_gesture_intercept: bool,
    device_signal_mask: i32,
    color_scheme: Option<i32>,
    pub(super) first_frame: first_frame::FirstFrameLatch,
    pub(super) native_window: *mut rune_core::android_ffi::ANativeWindow,
    bridge: Arc<Mutex<Option<ViewBridge>>>,
    waker: Waker,
    #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test))]
    pub(super) inspect: Option<crate::runtime::tooling_hooks::mobile_inspect::MobileInspectBridgeHandle>,
    #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test))]
    pub(super) inspect_intent: Option<String>,
    #[cfg(feature = "accessibility")]
    pub(super) a11y: crate::a11y::android::Adapter,
}

impl Host {
    fn new(bridge: ViewBridge) -> Self {
        NOTIFY_OPENED.set(notify_opened_impl).ok();
        #[cfg(feature = "media")]
        {
            crate::video::enable_playback();
            super::media_jni::install();
        }
        let interactive_kb = bridge.api_level >= 30 && !bridge.control_ime_dismiss.is_null();
        let bridge = Arc::new(Mutex::new(Some(bridge)));
        let wake_bridge = Arc::clone(&bridge);
        let waker: Waker = Arc::new(move || post_wake_from_any_thread(&wake_bridge));
        let mut stack = PageStack::new(waker.clone());
        stack.set_interactive_keyboard_supported(interactive_kb);
        stack.render_fallback.set_mode(render_error::default_render_mode());
        #[cfg(feature = "accessibility")]
        let a11y = crate::a11y::android::Adapter::new(waker.clone());
        Self {
            state: State::default(),
            selection: super::selection::State::default(),
            started_at: std::time::Instant::now(),
            stack,
            has_initial: false,
            surface: None,
            #[cfg(feature = "cpu-boot")]
            cpu_surface: None,
            perf_hint: super::perf_hint::AndroidPerfHint::default(),
            surface_translucent: false,
            exclude_from_capture: false,
            pointer_icon: super::touch::POINTER_ICON_ARROW,
            back_gesture_intercept: false,
            device_signal_mask: 0,
            color_scheme: None,
            first_frame: first_frame::FirstFrameLatch::new(),
            native_window: ptr::null_mut(),
            bridge,
            waker,
            #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test))]
            inspect: None,
            #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test))]
            inspect_intent: None,
            #[cfg(feature = "accessibility")]
            a11y,
        }
    }

    pub(super) fn install_specs(&mut self, specs: Vec<AnyWindowSpec>) {
        if let Some(mode) = PENDING_RENDER_MODE.with(|pending| pending.borrow_mut().take()) {
            self.stack.render_fallback.set_mode(mode);
        }
        let bundle = crate::app::saved_state::take_pending_bundle();
        self.stack.set_initial_with_saved_state(specs, bundle);
        self.has_initial = true;
    }

    fn now_secs(&self) -> f64 {
        self.started_at.elapsed().as_secs_f64()
    }

    fn current_scale(&self) -> f32 {
        match self.state.surface {
            Surface::Attached { scale, .. } if scale.is_finite() && scale > 0.0 => scale,
            _ => 1.0,
        }
    }

    /// Whether the host currently holds an attached `ANativeWindow` GPU or CPU fallback surface.
    pub(super) fn has_attached_surface(&self) -> bool {
        matches!(self.state.surface, Surface::Attached { .. })
            && (self.surface.is_some() || self.has_cpu_surface())
    }

    /// Returns `true` when `view_obj` is null (synthetic internal wake) or refers to the exact
    /// `RuneView` currently bound to `self.bridge`. Filters late callbacks from a detached view.
    pub(super) fn matches_view(&self, env: *mut JNIEnv, view_obj: jobject) -> bool {
        if view_obj.is_null() {
            return true;
        }
        let guard = self.bridge.lock().unwrap_or_else(|e| e.into_inner());
        let Some(view) = guard.as_ref() else {
            return false;
        };
        if env.is_null() || view.obj.is_null() {
            return false;
        }
        // SAFETY: `env` is the UI thread's valid `JNIEnv*`, `view.obj` is a live global ref under
        // `guard`, and `view_obj` is a valid JNI ref for the active native call.
        unsafe {
            (**env)
                .IsSameObject
                .is_some_and(|same| same(env, view.obj, view_obj) != rune_core::android_ffi::JNI_FALSE)
        }
    }

    /// Returns a pending `RuneView.setSurfaceTranslucent(boolean)` call when the top page's
    /// transparency differs from what was last pushed to `RuneView`. Call the returned JNI method
    /// only after releasing the `HOST` borrow, because `SurfaceHolder.setFormat` can invoke
    /// surface callbacks synchronously on the UI thread.
    pub(super) fn take_surface_translucent_sync(
        &mut self,
        env: *mut JNIEnv,
    ) -> Option<(bridge::LocalRef, jmethodID, bool)> {
        let want = self.stack.top_transparent();
        if want == self.surface_translucent {
            return None;
        }
        let guard = self.bridge.lock().unwrap_or_else(|e| e.into_inner());
        let view = guard.as_ref()?;
        if view.set_surface_translucent.is_null() {
            return None;
        }
        // SAFETY: `env` is the UI thread's `JNIEnv*` and `view.obj` is live under the lock.
        let obj = unsafe { bridge::LocalRef::promote(env, view.obj) }?;
        self.surface_translucent = want;
        Some((obj, view.set_surface_translucent, want))
    }

    /// Returns a pending `RuneView.setPointerIconType(int)` call when the top page's cursor maps
    /// to a different Android `PointerIcon` type than what was last pushed to `RuneView`.
    pub(super) fn take_pointer_icon_sync(
        &mut self,
        env: *mut JNIEnv,
    ) -> Option<(bridge::LocalRef, jmethodID, i32)> {
        let want = super::touch::cursor_to_android_pointer_icon(self.stack.top_cursor());
        if want == self.pointer_icon {
            return None;
        }
        let guard = self.bridge.lock().unwrap_or_else(|e| e.into_inner());
        let view = guard.as_ref()?;
        if view.set_pointer_icon.is_null() {
            return None;
        }
        // SAFETY: `env` is the UI thread's `JNIEnv*` and `view.obj` is live under the lock.
        let obj = unsafe { bridge::LocalRef::promote(env, view.obj) }?;
        self.pointer_icon = want;
        Some((obj, view.set_pointer_icon, want))
    }

    /// Returns a pending `RuneView.setBackGestureInterceptEnabled(boolean)` call whenever whether
    /// Rune wants to intercept Android system Back / predictive back gestures differs from what
    /// was last pushed to `RuneView`.
    pub(super) fn take_back_gesture_intercept_sync(
        &mut self,
        env: *mut JNIEnv,
    ) -> Option<(bridge::LocalRef, jmethodID, bool)> {
        let want = self.stack.has_back_gesture_handler();
        if want == self.back_gesture_intercept {
            return None;
        }
        let guard = self.bridge.lock().unwrap_or_else(|e| e.into_inner());
        let view = guard.as_ref()?;
        if view.set_back_gesture_intercept.is_null() {
            return None;
        }
        // SAFETY: `env` is the UI thread's `JNIEnv*` and `view.obj` is live under the lock.
        let obj = unsafe { bridge::LocalRef::promote(env, view.obj) }?;
        self.back_gesture_intercept = want;
        Some((obj, view.set_back_gesture_intercept, want))
    }

    /// Returns a pending `RuneView.setColorScheme(int)` call (`0 = System`, `1 = Light`,
    /// `2 = Dark`) whenever the top page's color scheme differs from what was last pushed to
    /// `RuneView` (or has not yet been pushed after init/reattach).
    pub(super) fn take_color_scheme_sync(
        &mut self,
        env: *mut JNIEnv,
    ) -> Option<(bridge::LocalRef, jmethodID, i32)> {
        let _ = self.stack.sync_tx_color_scheme();
        let want = i32::from(self.stack.top_color_scheme().to_u8());
        if self.color_scheme == Some(want) {
            return None;
        }
        let guard = self.bridge.lock().unwrap_or_else(|e| e.into_inner());
        let view = guard.as_ref()?;
        if view.set_color_scheme.is_null() {
            return None;
        }
        // SAFETY: `env` is the UI thread's `JNIEnv*` and `view.obj` is live under the lock.
        let obj = unsafe { bridge::LocalRef::promote(env, view.obj) }?;
        self.color_scheme = Some(want);
        Some((obj, view.set_color_scheme, want))
    }

    /// Detaches the GPU swapchain, `ANativeWindow`, link target, and `ViewBridge` global ref
    /// while keeping `PageStack`, `Runtime`s, and the GPU device parked across an Activity
    /// configuration change.
    pub(super) fn take_bridge_for_detach(&mut self, env: *mut JNIEnv) -> Option<ViewBridge> {
        inspect::shutdown_host(self);
        self.perf_hint.on_suspend();
        if let Some(surface) = &mut self.surface {
            surface.detach_surface();
        }
        let drained = self.stack.take_haptics();
        drop(drained);
        self.release_native_window();
        self.reset_view_state_for_reattach();
        // SAFETY: `env` is the UI thread's valid `JNIEnv*`.
        unsafe { clear_bound_targets(env) };
        self.bridge.lock().unwrap_or_else(|e| e.into_inner()).take()
    }

    /// Resets per-bound-`RuneView` latched state when detaching or reattaching to a recreated
    /// `RuneView` so toggles and `onFirstFramePresented` re-sync cleanly.
    pub(super) fn reset_view_state_for_reattach(&mut self) {
        self.surface_translucent = false;
        self.exclude_from_capture = false;
        self.pointer_icon = super::touch::POINTER_ICON_ARROW;
        self.back_gesture_intercept = false;
        self.device_signal_mask = 0;
        self.color_scheme = None;
        self.first_frame.reset();
        self.stack.render_fallback.reset_view_notification();
    }

    /// Returns a pending `RuneView.setExcludeFromCapture(boolean)` call when the combined capture
    /// exclusion state of visible pages differs from what was last confirmed on `RuneView`. Call
    /// [`apply_exclude_from_capture`] only after releasing the `HOST` borrow, because toggling
    /// `SurfaceView.setSecure` on an attached surface can synchronously invoke surface callbacks
    /// on the UI thread, and `self.exclude_from_capture` is latched only after Kotlin returns
    /// without throwing.
    pub(super) fn take_exclude_from_capture_sync(
        &self,
        env: *mut JNIEnv,
    ) -> Option<(bridge::LocalRef, jmethodID, bool)> {
        let want = self.stack.exclude_from_capture();
        if want == self.exclude_from_capture {
            return None;
        }
        let guard = self.bridge.lock().unwrap_or_else(|e| e.into_inner());
        let view = guard.as_ref()?;
        if view.set_exclude_from_capture.is_null() {
            return None;
        }
        // SAFETY: `env` is the UI thread's `JNIEnv*` and `view.obj` is live under the lock.
        let obj = unsafe { bridge::LocalRef::promote(env, view.obj) }?;
        Some((obj, view.set_exclude_from_capture, want))
    }

    pub(super) fn present_worker_tid(&self) -> Option<i32> {
        self.surface.as_ref().and_then(|s| s.present_worker_tid())
    }

    pub(super) fn dispatch_touch_with_perf(
        &mut self,
        touch: super::touch::DecodedAndroidTouch,
    ) {
        let now = crate::time::now();
        let present_tid = self.present_worker_tid();
        let was_gesture = self.stack.top_touch_gesture_active();
        if touch.phase == crate::TouchPhase::Started {
            self.perf_hint.on_gesture_wake(now, present_tid);
        }
        self.stack.touch_decoded(touch);
        if !was_gesture && self.stack.top_touch_gesture_active() {
            self.perf_hint.on_gesture_start(now, present_tid);
        }
    }

    fn release_native_window(&mut self) {
        self.detach_cpu_surface();
        self.perf_hint.clear_native_window();
        if !self.native_window.is_null() {
            let win = self.native_window;
            self.native_window = ptr::null_mut();
            // SAFETY: `win` was acquired from `ANativeWindow_fromSurface` and any `wgpu::Surface`
            // referencing it has already been dropped via `surface.detach_surface()`.
            unsafe { rune_core::android_ffi::ANativeWindow_release(win) };
        }
    }

    fn take_bridge_for_shutdown(&mut self, env: *mut JNIEnv) -> Option<ViewBridge> {
        inspect::destroy_host(self);
        self.perf_hint.on_suspend();
        if let Some(surface) = &mut self.surface {
            surface.detach_surface();
        }
        let _ = self.stack.take_haptics();
        self.stack.shutdown();
        self.surface = None;
        self.release_native_window();
        // SAFETY: `env` is the UI thread's valid `JNIEnv*`.
        unsafe { clear_bound_targets(env) };
        self.bridge.lock().unwrap_or_else(|e| e.into_inner()).take()
    }

    fn shutdown(&mut self, env: *mut JNIEnv) {
        if let Some(bridge) = self.take_bridge_for_shutdown(env) {
            // SAFETY: `env` is the UI thread's valid `JNIEnv*` and `bridge.obj` is a live global ref.
            unsafe { jni_delete_global_ref(env, bridge.obj) };
        }
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        inspect::destroy_host(self);
        #[cfg(feature = "media")]
        crate::video::android_bridge::release_all_android_players();
        self.perf_hint.on_suspend();
        if let Some(surface) = &mut self.surface { surface.detach_surface(); }
        self.stack.shutdown();
        self.surface = None;
        self.release_native_window();
    }
}

pub(super) unsafe fn clear_bound_targets(env: *mut JNIEnv) {
    // SAFETY: `env` is the UI thread's valid `JNIEnv*`.
    unsafe {
        bridge::clear_link_target(env);
        super::spell_jni::clear_spell_target(env);
    }
}

rune_core::tls::thread_local! {
    static HOST: RefCell<Option<Host>> = const { RefCell::new(None) };
    static PENDING_SPECS: RefCell<Option<Vec<AnyWindowSpec>>> = const { RefCell::new(None) };
    static PENDING_RENDER_MODE: RefCell<Option<super::stack::render_error::AndroidRenderMode>> = const { RefCell::new(None) };
}

/// Invokes a `(Z)V` `RuneView` toggle outside the `HOST` borrow when present.
pub(super) unsafe fn apply_bool_sync(
    env: *mut JNIEnv,
    sync: Option<(bridge::LocalRef, jmethodID, bool)>,
) {
    if let Some((obj, method, value)) = sync {
        // SAFETY: `env` is the UI thread's `JNIEnv*`, `obj` is an owned local ref, `method`
        // matches `(Z)V`, and `HOST` is not borrowed.
        unsafe { bridge::call_void_bool(env, obj.obj(), method, value) };
    }
}

/// Invokes an `(I)V` `RuneView` setter outside the `HOST` borrow when present.
pub(super) unsafe fn apply_int_sync(
    env: *mut JNIEnv,
    sync: Option<(bridge::LocalRef, jmethodID, i32)>,
) {
    if let Some((obj, method, value)) = sync {
        // SAFETY: `env` is the UI thread's `JNIEnv*`, `obj` is an owned local ref, `method`
        // matches `(I)V`, and `HOST` is not borrowed.
        unsafe { bridge::call_void_int(env, obj.obj(), method, value) };
    }
}

/// Invokes `RuneView.setExcludeFromCapture(boolean)` outside the `HOST` borrow and latches
/// `host.exclude_from_capture = exclude` only when Kotlin returns without throwing and the same
/// attached `RuneView` is still bound.
unsafe fn apply_exclude_from_capture(
    env: *mut JNIEnv,
    sync: (bridge::LocalRef, jmethodID, bool),
) {
    let (obj, method, exclude) = sync;
    // SAFETY: `env` is the UI thread's `JNIEnv*`, `obj` is an owned local ref, `method` is
    // `RuneView.setExcludeFromCapture(Z)V`, and `HOST` is not borrowed.
    let applied = unsafe { bridge::set_exclude_from_capture(env, obj.obj(), method, exclude) };
    if applied {
        HOST.with(|slot| {
            let mut borrow = slot.borrow_mut();
            let Some(host) = borrow.as_mut() else {
                return;
            };
            if !host.state.detached && host.matches_view(env, obj.obj()) {
                host.exclude_from_capture = exclude;
            }
        });
    }
}

pub(super) fn current_bridge() -> Option<Arc<Mutex<Option<ViewBridge>>>> {
    HOST.with(|slot| {
        slot.borrow()
            .as_ref()
            .filter(|host| !host.state.destroyed)
            .map(|host| Arc::clone(&host.bridge))
    })
}

pub(super) fn wake_from_jni(env: *mut JNIEnv, this: jobject) {
    emit::dispatch(env, this, super::machine::Event::Wake, ptr::null_mut());
}

pub(super) fn deliver_commit_content(
    env: *mut JNIEnv,
    mime: &str,
    bytes: Vec<u8>,
    link_uri: Option<&str>,
) -> bool {
    let accepted = HOST.with(|slot| {
        let mut borrow = slot.borrow_mut();
        let Some(host) = borrow.as_mut() else {
            return false;
        };
        if host.state.is_inactive() {
            return false;
        }
        host.stack.commit_content(mime, bytes, link_uri)
    });
    if accepted {
        emit::dispatch(env, ptr::null_mut(), super::machine::Event::Wake, ptr::null_mut());
    }
    accepted
}

#[cfg(feature = "accessibility")]
pub(super) fn with_host_mut<R>(f: impl FnOnce(&mut Host) -> R) -> Option<R> {
    HOST.with(|slot| {
        let mut borrow = slot.borrow_mut();
        let host = borrow.as_mut()?;
        if host.state.is_inactive() {
            return None;
        }
        Some(f(host))
    })
}

fn install_initial_specs(specs: Vec<AnyWindowSpec>, mode: super::stack::render_error::AndroidRenderMode) {
    NOTIFY_OPENED.set(notify_opened_impl).ok();
    let installed = HOST.with(|slot| {
        if let Some(host) = slot.borrow_mut().as_mut() {
            host.install_specs(specs);
            host.stack.render_fallback.set_mode(mode);
            let _ = host.stack.pump();
            inspect::maybe_bind_host(host);
            true
        } else {
            PENDING_RENDER_MODE.with(|pending| *pending.borrow_mut() = Some(mode));
            PENDING_SPECS.with(|pending| *pending.borrow_mut() = Some(specs));
            false
        }
    });
    if installed {
        crate::open_url::incoming::settle();
    }
}

pub(super) fn cached_cpu_first_env() -> Option<&'static str> {
    static VALUE: OnceLock<Option<Box<str>>> = OnceLock::new();
    VALUE
        .get_or_init(|| crate::env::var("RUNE_CPU_FIRST").map(String::into_boxed_str))
        .as_deref()
}

/// Installs an `App<S>` (and any secondary windows added via `App::window`) into the Android
/// UI-thread host slot and returns immediately. Called by `App::try_run` on `target_os = "android"`.
///
/// Starts `embed::prewarm()` before running `init` and waiting on `surfaceCreated` unless opted
/// out via `CpuFirst::Only` / `RUNE_CPU_FIRST=only` or a caller-supplied `App::with_gpu`.
#[allow(dead_code)]
pub(crate) fn run<S: 'static>(mut app: App<S>) -> Result<(), String> {
    let inspect_endpoint = app.inspect_socket.take();
    let want_prewarm = super::prewarm::should_auto_prewarm(
        app.cpu_first,
        cached_cpu_first_env(),
        app.gpu.is_some(),
    );
    inspect::set_explicit_endpoint(inspect_endpoint);
    let key = app.primary_window_key().to_owned();
    let (specs, render_mode) = render_error::resolve_render_mode_for_initial_specs(
        vec![WindowSpec::from_app(key, app).into()],
        None,
    );
    if want_prewarm {
        super::prewarm::start_with_features(super::prewarm::specs_compositor_features(&specs));
    }
    install_initial_specs(specs, render_mode);
    Ok(())
}

/// Installs windows built by a `run_windows` factory into the Android UI-thread host slot and
/// returns immediately.
///
/// Starts `embed::prewarm()` once `factory` returns at least one window (so builder options such
/// as `App::gpu_backend` have already been applied) and before running `init` / waiting on
/// `surfaceCreated`, unless every initial window opts out via `CpuFirst::Only` /
/// `RUNE_CPU_FIRST=only` or `App::with_gpu`.
pub(crate) fn run_windows(
    factory: Box<dyn FnOnce(&[Display]) -> Vec<AnyWindowSpec>>,
    inspect_endpoint: Option<String>,
    render_policy: Option<crate::platform::target_hooks::AndroidRenderPolicy>,
) -> Result<(), String> {
    let display = Display {
        id: None,
        name: Some("Android".into()),
        position: (0, 0),
        size: (1080, 2400),
        scale: 3.0,
        primary: true,
    };
    let specs = factory(&[display]);
    if specs.is_empty() {
        return Err("the app created no windows".into());
    }
    let (specs, render_mode) =
        render_error::resolve_render_mode_for_initial_specs(specs, render_policy);
    if super::prewarm::should_auto_prewarm_specs(&specs, cached_cpu_first_env()) {
        super::prewarm::start_with_features(super::prewarm::specs_compositor_features(&specs));
    }
    inspect::set_explicit_endpoint(inspect_endpoint);
    install_initial_specs(specs, render_mode);
    Ok(())
}

static NOTIFY_OPENED: OnceLock<fn()> = OnceLock::new();

fn notify_opened_impl() {
    let waker = HOST.with(|slot| {
        slot.try_borrow()
            .ok()
            .and_then(|borrow| borrow.as_ref().map(|host| host.waker.clone()))
    });
    if let Some(waker) = waker {
        waker();
    }
}

/// Wakes the Android host when `rune::open_window` is called outside an active host turn.
/// Inside an active turn (`HOST` already borrowed), the turn's own `stack.pump()` drains `OPENED`.
pub(crate) fn notify_opened() {
    if let Some(&hook) = NOTIFY_OPENED.get() {
        hook();
    }
}

/// JNI entry point invoked by `RuneView.nativeClockChanged(kind)` on Android broadcast receipt.
///
/// # Safety
/// `env` must be the UI thread's valid `JNIEnv*` and `this` the live `RuneView` reference.
pub(super) unsafe extern "system" fn native_clock_changed(
    env: *mut rune_core::android_ffi::JNIEnv,
    this: rune_core::android_ffi::jobject,
    kind: rune_core::android_ffi::jint,
) {
    super::bridge::jni_guard((), || {
        if this.is_null() {
            return;
        }
        let Some(change) = crate::clock::decode_android_clock_change(kind) else {
            return;
        };
        let is_current = HOST.with(|slot| {
            slot.borrow()
                .as_ref()
                .is_some_and(|host| !host.state.is_inactive() && host.matches_view(env, this))
        });
        if !is_current {
            return;
        }
        _ = emit::dispatch(env, this, super::machine::Event::ClockChanged(change), std::ptr::null_mut());
    })
}
