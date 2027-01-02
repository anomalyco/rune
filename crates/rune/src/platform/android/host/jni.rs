//! `JNI_OnLoad` and every `RuneView` native method, including their `RegisterNatives` table.
//!
//! Each entry point runs app and runtime code, so a panic would unwind into
//! `panic_cannot_unwind` and abort ART; every handler therefore runs inside
//! [`bridge::jni_guard`] and answers with its own fallback if one does.

#![allow(unsafe_code)]

use std::ffi::c_void;
use std::ptr;
use std::sync::{Arc, Mutex};

use rune_core::android_ffi::{
    JNI_ERR, JNI_FALSE, JNI_OK, JNI_TRUE, JNI_VERSION_1_6, JNIEnv, JavaVM, jboolean, jclass,
    jfloat, jint, jintArray, jlong, jobject, jstring,
};

use crate::platform::android::bridge::{self, jni_clear_exception, jni_guard, jni_method};
use crate::platform::android::ime_window::{ImeEdit, ImeWindow};
use crate::platform::android::input::{self, MappedKey, TextInputAction};
use crate::platform::android::machine::Event;
use crate::platform::android::picker::PickAnswer;
use crate::platform::android::selection::{self, Presentation};
use crate::platform::android::{
    a11y, auth, calendar_jni, document, incoming_share, links, logcat, notify, pay_jni, presence_jni, selection_jni, share,
    spell_jni,
};
use crate::Key;

use super::emit::{dispatch, dispatch_with_target};
use super::selection::step_selection;
use super::{APP_ENTRY, HOST, Host, PENDING_SPECS, ViewBridge, apply_exclude_from_capture};

/// Entry point invoked by `rune::android_main!` inside `JNI_OnLoad`.
///
/// # Safety
/// `vm` must be the valid `JavaVM*` supplied by ART to `JNI_OnLoad`.
pub unsafe fn jni_on_load(vm: *mut c_void, entry: fn()) -> i32 {
    // SAFETY: forwarded directly from caller contract.
    unsafe { jni_on_load_with_options(vm, entry, true) }
}

/// Entry point invoked by `rune::android_main!` inside `JNI_OnLoad` with explicit stdio
/// redirection control.
///
/// # Safety
/// `vm` must be the valid `JavaVM*` supplied by ART to `JNI_OnLoad`.
pub unsafe fn jni_on_load_with_options(
    vm: *mut c_void,
    entry: fn(),
    redirect_stdio: bool,
) -> i32 {
    jni_guard(JNI_ERR, || {
        if vm.is_null() { return JNI_ERR; }
        let vm = vm.cast::<JavaVM>();
        bridge::set_java_vm(vm);
        let _ = APP_ENTRY.set(entry);
        logcat::install(redirect_stdio);

        let mut env_ptr: *mut c_void = ptr::null_mut();
        // SAFETY: `vm` is non-null and valid per caller contract; `GetEnv` writes into `env_ptr`.
        let rc = unsafe {
            let Some(get_env) = (**vm).GetEnv else { return JNI_ERR };
            get_env(vm, &mut env_ptr, JNI_VERSION_1_6)
        };
        if rc != JNI_OK || env_ptr.is_null() { return JNI_ERR; }
        let env = env_ptr.cast::<JNIEnv>();

        let mut methods = vec![
            jni_method(c"nativeInit", c"(Ljava/lang/String;)V", native_init as *const () as *mut c_void),
            jni_method(c"nativeSurfaceCreated", c"(Landroid/view/Surface;IIFZ)Z", native_surface_created as *const () as *mut c_void),
            jni_method(c"nativeSurfaceChanged", c"(IIF)V", native_surface_changed as *const () as *mut c_void),
            jni_method(c"nativeSurfaceDestroyed", c"()V", native_surface_destroyed as *const () as *mut c_void),
            jni_method(c"nativeFrame", c"(JJ)V", native_frame as *const () as *mut c_void),
            jni_method(c"nativeInsets", c"(IIIIIF)V", native_insets as *const () as *mut c_void),
            jni_method(c"nativeDisplayFeatures", c"([IF)V", native_display_features as *const () as *mut c_void),
            jni_method(c"nativeDarkMode", c"(Z)V", native_dark_mode as *const () as *mut c_void),
            jni_method(c"nativeSystemAppearance", c"(ZIZIZZ)V", native_system_appearance as *const () as *mut c_void),
            jni_method(c"nativeSystemAccessibility", c"(ZFZZZZFZ)V", native_system_accessibility as *const () as *mut c_void),
            jni_method(c"nativeTextScale", c"(F)V", native_text_scale as *const () as *mut c_void),
            jni_method(c"nativeSetLocales", c"(Ljava/lang/String;)V", native_set_locales as *const () as *mut c_void),
            jni_method(c"nativeNetworkStatus", c"(ZZZI)V", super::emit::native_network_status as *const () as *mut c_void),
            jni_method(c"nativeNetworkPathChanged", c"()V", super::emit::native_network_path_changed as *const () as *mut c_void),
            jni_method(c"nativeSetHourCycle", c"(Z)V", native_set_hour_cycle as *const () as *mut c_void),
            jni_method(c"nativeStart", c"()V", native_start as *const () as *mut c_void),
            jni_method(c"nativeResume", c"()V", native_resume as *const () as *mut c_void),
            jni_method(c"nativePause", c"()V", native_pause as *const () as *mut c_void),
            jni_method(c"nativeStop", c"()V", native_stop as *const () as *mut c_void),
            jni_method(c"nativeBack", c"()Z", native_back as *const () as *mut c_void),
            jni_method(c"nativeWake", c"()V", native_wake as *const () as *mut c_void),
            jni_method(c"nativeDetachForConfigChange", c"()J", native_detach_for_config_change as *const () as *mut c_void),
            jni_method(c"nativeReattach", c"(J)Z", native_reattach as *const () as *mut c_void),
            jni_method(c"nativeDestroyParked", c"(J)Z", native_destroy_parked as *const () as *mut c_void),
            jni_method(c"nativeTrimMemory", c"(I)V", native_trim_memory as *const () as *mut c_void),
            jni_method(c"nativeClockChanged", c"(I)V", super::native_clock_changed as *const () as *mut c_void),
            jni_method(c"nativeDestroy", c"()V", native_destroy as *const () as *mut c_void),
            jni_method(c"nativeFilePickResult", c"(J[Ljava/lang/String;[Ljava/lang/String;[Ljava/lang/String;[J)V", document::native_file_pick_result as *const () as *mut c_void),
            jni_method(c"nativeFilePickCancelled", c"(J)V", document::native_file_pick_cancelled as *const () as *mut c_void),
            jni_method(c"nativeFilePickError", c"(JLjava/lang/String;)V", document::native_file_pick_error as *const () as *mut c_void),
            jni_method(c"nativeUserPresenceResult", c"(JILjava/lang/String;)V", presence_jni::native_user_presence_result as *const () as *mut c_void),
            jni_method(c"nativeOpenUrl", c"(Ljava/lang/String;)Z", native_open_url as *const () as *mut c_void),
            jni_method(c"nativeReceiveShare", c"(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;[Ljava/lang/String;[Ljava/lang/String;[Ljava/lang/String;[J)Z", incoming_share::native_receive_share as *const () as *mut c_void),
        ];
        methods.extend(super::touch::native_methods());
        methods.extend(input::jni::native_methods());
        methods.extend(a11y::native_methods());
        methods.extend(selection_jni::native_methods());
        methods.extend(super::insets::native_methods());
        methods.extend(super::back::native_methods());
        methods.extend(super::signals::native_methods());
        methods.extend(super::saved_state::native_methods());
        methods.extend(spell_jni::native_methods());
        methods.extend(super::inspect::native_methods());
        methods.extend(notify::native_methods());
        methods.extend(share::jni::native_methods());
        methods.extend(auth::jni::native_methods());
        methods.extend(pay_jni::native_methods());
        methods.extend(calendar_jni::native_methods());

        // SAFETY: `env` is a valid JNIEnv for the thread running `JNI_OnLoad`.
        if !unsafe { bridge::register_natives(env, c"dev/rune/RuneView", &methods) } {
            return JNI_ERR;
        }
        // SAFETY: `env` is a valid JNIEnv; missing `RuneClipboard` class is handled non-fatally.
        unsafe { bridge::register_clipboard_natives(env) };
        // SAFETY: `env` is a valid JNIEnv on the app classloader thread; missing SDK is cleared.
        unsafe { pay_jni::probe_available(env) };
        #[cfg(feature = "media")]
        // SAFETY: `env` is a valid JNIEnv; missing `RuneMediaPlayer` class is handled non-fatally.
        unsafe { crate::platform::android::media_jni::register_media_natives(env) };
        JNI_VERSION_1_6
    })
}

pub(crate) fn deliver_file_pick_from_jni(
    env: *mut JNIEnv,
    view_obj: jobject,
    id: u64,
    answer: PickAnswer,
) {
    let delivered = HOST.with(|slot| {
        let mut borrow = slot.borrow_mut();
        let Some(host) = borrow.as_mut() else { return false };
        if host.state.is_inactive() || !host.matches_view(env, view_obj) {
            return false;
        }
        host.stack.deliver_file_pick(id, answer, &host.bridge);
        true
    });
    if delivered {
        let _ = dispatch(env, ptr::null_mut(), Event::Wake, ptr::null_mut());
    }
}

pub(crate) fn deliver_user_presence_from_jni(
    env: *mut JNIEnv,
    id: u64,
    result: crate::UserPresenceResult,
) {
    HOST.with(|slot| {
        let mut borrow = slot.borrow_mut();
        let Some(host) = borrow.as_mut() else { return };
        host.stack.deliver_user_presence(id, result);
    });
    dispatch(env, ptr::null_mut(), Event::Wake, ptr::null_mut());
}

pub(crate) fn deliver_payment_from_jni(env: *mut JNIEnv, id: u64, result: crate::PaymentResult) {
    HOST.with(|slot| {
        if let Some(host) = slot.borrow_mut().as_mut() { host.stack.deliver_payment(id, result); }
    });
    dispatch(env, ptr::null_mut(), Event::Wake, ptr::null_mut());
}

pub(crate) fn deliver_share_result_from_jni(
    env: *mut JNIEnv,
    view_obj: jobject,
    id: u64,
    result: crate::ShareResult,
) {
    let reply = HOST.with(|slot| {
        let mut borrow = slot.borrow_mut();
        let host = borrow.as_mut()?;
        if host.state.is_inactive() || !host.matches_view(env, view_obj) {
            return None;
        }
        host.stack.take_active_share(id)
    });
    if let Some(reply) = reply {
        reply.send(result);
        dispatch(env, ptr::null_mut(), Event::Wake, ptr::null_mut());
    }
}

pub(crate) fn deliver_text_input(env: *mut JNIEnv, action: TextInputAction) -> bool {
    let accepted = HOST.with(|slot| {
        let mut borrow = slot.borrow_mut();
        let Some(host) = borrow.as_mut() else { return false };
        if host.state.is_inactive() { return false; }
        host.stack.text_input(action)
    });
    if accepted { dispatch(env, ptr::null_mut(), Event::Wake, ptr::null_mut()); }
    accepted
}

pub(crate) fn deliver_ime_edit(env: *mut JNIEnv, edit: ImeEdit) -> bool {
    let accepted = HOST.with(|slot| {
        let mut borrow = slot.borrow_mut();
        let Some(host) = borrow.as_mut() else { return false };
        if host.state.is_inactive() { return false; }
        host.stack.ime_edit(edit)
    });
    if accepted { dispatch(env, ptr::null_mut(), Event::Wake, ptr::null_mut()); }
    accepted
}

pub(crate) fn query_ime_window<R>(f: impl FnOnce(&ImeWindow) -> R) -> Option<R> {
    HOST.with(|slot| {
        let borrow = slot.borrow();
        let host = borrow.as_ref()?;
        if host.state.is_inactive() { return None; }
        Some(f(host.stack.ime_window()?))
    })
}

pub(crate) fn deliver_key_up(env: *mut JNIEnv, mapped: MappedKey) -> bool {
    let (consumed, needs_frame) = HOST.with(|slot| {
        let mut borrow = slot.borrow_mut();
        let Some(host) = borrow.as_mut() else { return (false, false) };
        if host.state.is_inactive() { return (false, false) };
        if matches!(mapped.event.key, Key::Media(_)) && !host.stack.media_keys() { return (false, false); }
        (true, host.stack.key_up(mapped))
    });
    if needs_frame { dispatch(env, ptr::null_mut(), Event::Wake, ptr::null_mut()); }
    consumed
}

unsafe extern "system" fn native_init(
    env: *mut JNIEnv,
    this: jobject,
    language_tags: jstring,
) {
    jni_guard((), || {
        // Shut down any previous (or abandoned parked) host outside the `HOST` borrow and before
        // `ViewBridge::bind` installs the new view's `LINK_VIEW` target.
        let old = HOST.with(|slot| slot.borrow_mut().take());
        if let Some(mut old) = old {
            old.shutdown(env);
        }
        // SAFETY: `env` and `this` are valid JNI handles for `RuneView`.
        let Some(bridge) = (unsafe { ViewBridge::bind(env, this) }) else {
            rune_core::eprintln_lossy!("rune: failed to bind dev.rune.RuneView JNI callbacks");
            return;
        };
        // Apply this view's fresh merged locales before `PENDING_SPECS` / `APP_ENTRY` run so
        // replacement `RuneView` startups see their own locales instead of the previous host's.
        // SAFETY: `env` and `language_tags` (possibly null) are valid JNI handles from `RuneView`.
        let raw_locales = unsafe { bridge::from_jstring(env, language_tags) }.unwrap_or_default();
        let langs = crate::platform::languages::set_android_languages_from_tags(&raw_locales);
        let reduced_motion = crate::platform::preferences::reduced_motion();
        let increased_contrast = crate::platform::preferences::increased_contrast_with(false);
        let screen_reader = crate::a11y_host::system_screen_reader_active();
        let hour_cycle = crate::platform::hour_cycle::android_hour_cycle();
        crate::open_url::incoming::prepare();
        HOST.with(|slot| {
            let mut host = Host::new(bridge);
            host.state.languages = Some(langs.clone());
            host.stack.set_languages(langs);
            host.state.reduced_motion = reduced_motion;
            host.state.increased_contrast = increased_contrast;
            host.state.screen_reader = screen_reader;
            host.stack.set_reduced_motion(reduced_motion);
            host.stack.set_increased_contrast(increased_contrast);
            host.stack.set_screen_reader(screen_reader);
            host.state.hour_cycle = hour_cycle;
            if let Some(cycle) = hour_cycle {
                host.stack.set_hour_cycle(cycle);
            }
            PENDING_SPECS.with(|pending| {
                let specs = pending.borrow_mut().take();
                if let Some(specs) = specs {
                    host.install_specs(specs);
                }
            });
            let prev = slot.borrow_mut().replace(host);
            drop(prev);
        });
        if let Some(entry) = APP_ENTRY.get() { entry(); }
        crate::app::saved_state::clear_pending();
        let (pending_exclude_from_capture, pending_translucent, pending_back_intercept, pending_device_signals, pending_color_scheme, should_settle) = HOST.with(|slot| {
            let mut borrow = slot.borrow_mut();
            let Some(host) = borrow.as_mut() else {
                return (None, None, None, None, None, false);
            };
            host.stack.pump();
            super::inspect::maybe_bind_host(host);
            (host.take_exclude_from_capture_sync(env), host.take_surface_translucent_sync(env), host.take_back_gesture_intercept_sync(env), host.take_device_signals_sync(env), host.take_color_scheme_sync(env), host.has_initial)
        });
        if should_settle {
            crate::open_url::incoming::settle();
        }
        if let Some(sync) = pending_exclude_from_capture {
            // SAFETY: `env` is the UI thread's `JNIEnv*`, `sync.0` is an owned local ref, and `HOST` is not borrowed.
            unsafe { apply_exclude_from_capture(env, sync) };
        }
        // SAFETY: `env` is the UI thread's `JNIEnv*` and `HOST` is not borrowed.
        unsafe {
            super::apply_bool_sync(env, pending_translucent);
            super::apply_bool_sync(env, pending_back_intercept);
            super::apply_int_sync(env, pending_device_signals);
            super::apply_int_sync(env, pending_color_scheme);
        }
    })
}

unsafe extern "system" fn native_surface_created(
    env: *mut JNIEnv, this: jobject, surface: jobject, width: jint, height: jint, density: jfloat, dark: jboolean,
) -> jboolean {
    jni_guard(JNI_FALSE, || {
        if surface.is_null() { return JNI_FALSE; }
        // SAFETY: `env` and `surface` are valid JNI handles for `android.view.Surface`.
        let win = unsafe { rune_core::android_ffi::ANativeWindow_fromSurface(env, surface) };
        if win.is_null() {
            let msg = "ANativeWindow_fromSurface returned null";
            rune_core::eprintln_lossy!("rune: {msg}");
            rune_core::diagnostic::emit(
                rune_core::diagnostic::DiagnosticSubsystem::Surface,
                rune_core::diagnostic::DiagnosticSeverity::Error,
                rune_core::diagnostic::DiagnosticCode::SurfaceUnavailable,
                None,
                msg,
            );
            return JNI_FALSE;
        }
        let _ = dispatch(
            env,
            this,
            Event::SurfaceCreated {
                width_px: width.max(0) as u32,
                height_px: height.max(0) as u32,
                scale: density,
                dark: dark != JNI_FALSE,
            },
            win,
        );
        let attached = HOST.with(|slot| {
            slot.borrow().as_ref().is_some_and(|host| {
                !host.state.is_inactive()
                    && host.matches_view(env, this)
                    && host.has_attached_surface()
            })
        });
        if attached { JNI_TRUE } else { JNI_FALSE }
    })
}

unsafe extern "system" fn native_surface_changed(
    env: *mut JNIEnv, this: jobject, width: jint, height: jint, density: jfloat,
) {
    jni_guard((), || {
        let _ = dispatch(
            env,
            this,
            Event::SurfaceChanged { width_px: width.max(0) as u32, height_px: height.max(0) as u32, scale: density },
            ptr::null_mut(),
        );
    })
}

unsafe extern "system" fn native_surface_destroyed(env: *mut JNIEnv, this: jobject) {
    jni_guard((), || { let _ = dispatch(env, this, Event::SurfaceDestroyed, ptr::null_mut()); })
}

unsafe extern "system" fn native_frame(
    env: *mut JNIEnv,
    this: jobject,
    frame_time_ns: jlong,
    expected_present_ns: jlong,
) {
    jni_guard((), || {
        let target = crate::platform::android::surface::choreographer_target_from_mono_ns(
            crate::time::now(),
            crate::frame::host_clock::now_ns(),
            frame_time_ns,
            expected_present_ns,
        );
        dispatch_with_target(env, this, Event::Frame, ptr::null_mut(), target);
    })
}

unsafe extern "system" fn native_insets(
    env: *mut JNIEnv, this: jobject, top: jint, right: jint, bottom: jint, left: jint, ime_bottom: jint, density: jfloat,
) {
    jni_guard((), || {
        let _ = dispatch(
            env,
            this,
            Event::InsetsChanged { safe_area_px: [top, right, bottom, left], keyboard_px: ime_bottom, scale: density },
            ptr::null_mut(),
        );
    })
}

unsafe extern "system" fn native_display_features(
    env: *mut JNIEnv, this: jobject, packed: jintArray, density: jfloat,
) {
    jni_guard((), || {
        const MAX_PACKED_INTS: usize = 256 * crate::platform::android::machine::DISPLAY_FEATURE_STRIDE;
        let raw = if packed.is_null() {
            Vec::new()
        } else {
            // SAFETY: `env` and `packed` are valid JNI handles; `GetIntArrayRegion` writes `len` ints.
            unsafe {
                let len = (**env).GetArrayLength.map_or(0, |f| f(env, packed));
                if len <= 0 {
                    Vec::new()
                } else {
                    let count = (len as usize).min(MAX_PACKED_INTS);
                    let mut buf = vec![0i32; count];
                    if let Some(get_region) = (**env).GetIntArrayRegion {
                        get_region(env, packed, 0, count as rune_core::android_ffi::jsize, buf.as_mut_ptr());
                        if jni_clear_exception(env) {
                            return;
                        }
                    } else {
                        return;
                    }
                    buf
                }
            }
        };
        let features = crate::platform::android::machine::decode_display_features(&raw, density);
        let _ = dispatch(env, this, Event::DisplayFeaturesChanged(features), ptr::null_mut());
    })
}

unsafe extern "system" fn native_dark_mode(env: *mut JNIEnv, this: jobject, dark: jboolean) {
    jni_guard((), || { let _ = dispatch(env, this, Event::DarkModeChanged(dark != JNI_FALSE), ptr::null_mut()); })
}

#[allow(clippy::too_many_arguments)]
unsafe extern "system" fn native_system_appearance(
    env: *mut JNIEnv,
    this: jobject,
    has_accent: jboolean,
    accent_argb: jint,
    has_selection: jboolean,
    selection_argb: jint,
    has_blur_state: jboolean,
    blur_enabled: jboolean,
) {
    jni_guard((), || {
        let accent = crate::platform::accent::android_accent_from_argb(
            (has_accent != JNI_FALSE).then_some(accent_argb as u32),
            (has_selection != JNI_FALSE).then_some(selection_argb as u32),
        );
        let blur = (has_blur_state != JNI_FALSE).then_some(blur_enabled != JNI_FALSE);
        let reduced = crate::platform::preferences::android_cross_window_blur_is_reduced(blur);
        crate::platform::accent::set_android_accent(accent);
        crate::platform::preferences::set_android_reduced_transparency(reduced);
        let effective_reduced = crate::platform::preferences::reduced_transparency();
        let _ = dispatch(env, this, Event::AccentChanged(accent), ptr::null_mut());
        let _ = dispatch(env, this, Event::ReducedTransparencyChanged(effective_reduced), ptr::null_mut());
    })
}

#[allow(clippy::too_many_arguments)]
unsafe extern "system" fn native_system_accessibility(
    env: *mut JNIEnv,
    this: jobject,
    has_animator_scale: jboolean,
    animator_scale: jfloat,
    has_animators_enabled: jboolean,
    animators_enabled: jboolean,
    high_text_contrast: jboolean,
    has_ui_contrast: jboolean,
    ui_contrast: jfloat,
    touch_exploration_enabled: jboolean,
) {
    jni_guard((), || {
        let scale = (has_animator_scale != JNI_FALSE).then_some(animator_scale);
        let animators = (has_animators_enabled != JNI_FALSE).then_some(animators_enabled != JNI_FALSE);
        let contrast = (has_ui_contrast != JNI_FALSE).then_some(ui_contrast);
        let reduced_motion = crate::platform::preferences::android_animator_scale_is_reduced(scale, animators);
        let increased_contrast = crate::platform::preferences::android_contrast_is_increased(
            high_text_contrast != JNI_FALSE,
            contrast,
        );
        crate::platform::preferences::set_android_reduced_motion(reduced_motion);
        crate::platform::preferences::set_android_increased_contrast(increased_contrast);
        crate::platform::preferences::set_android_screen_reader(touch_exploration_enabled != JNI_FALSE);
        let effective_motion = crate::platform::preferences::reduced_motion();
        let effective_contrast = crate::platform::preferences::increased_contrast_with(false);
        let effective_screen_reader = crate::a11y_host::system_screen_reader_active();
        dispatch(env, this, Event::ReducedMotionChanged(effective_motion), ptr::null_mut());
        dispatch(env, this, Event::IncreasedContrastChanged(effective_contrast), ptr::null_mut());
        dispatch(env, this, Event::ScreenReaderChanged(effective_screen_reader), ptr::null_mut());
    })
}

fn is_stale_view(env: *mut JNIEnv, this: jobject) -> bool {
    HOST.with(|slot| slot.borrow().as_ref().is_some_and(|h| !h.state.is_inactive() && !h.matches_view(env, this)))
}

unsafe extern "system" fn native_text_scale(env: *mut JNIEnv, this: jobject, font_scale: jfloat) {
    jni_guard((), || { let _ = dispatch(env, this, Event::TextScaleChanged(font_scale), ptr::null_mut()); })
}

unsafe extern "system" fn native_set_locales(env: *mut JNIEnv, this: jobject, language_tags: jstring) {
    jni_guard((), || {
        if is_stale_view(env, this) { return; }
        // SAFETY: `env` and `language_tags` (possibly null) are valid JNI handles from `RuneView`.
        let raw = unsafe { bridge::from_jstring(env, language_tags) }.unwrap_or_default();
        let langs = crate::platform::languages::set_android_languages_from_tags(&raw);
        crate::spell::android::invalidate();
        dispatch(env, this, Event::LanguagesChanged(langs), ptr::null_mut());
    })
}

unsafe extern "system" fn native_set_hour_cycle(env: *mut JNIEnv, this: jobject, is_24_hour: jboolean) {
    jni_guard((), || {
        if is_stale_view(env, this) { return; }
        let cycle = crate::platform::hour_cycle::set_android_is_24_hour(is_24_hour != JNI_FALSE);
        dispatch(env, this, Event::HourCycleChanged(cycle), ptr::null_mut());
    })
}

fn drop_haptics_for_view(env: *mut JNIEnv, this: jobject) {
    let haptics = HOST.with(|slot| {
        slot.borrow_mut()
            .as_mut()
            .filter(|host| !host.state.is_inactive() && host.matches_view(env, this))
            .map(|host| host.stack.take_haptics())
    });
    drop(haptics);
}

unsafe extern "system" fn native_start(env: *mut JNIEnv, this: jobject) {
    jni_guard((), || { let _ = dispatch(env, this, Event::Started, ptr::null_mut()); })
}

unsafe extern "system" fn native_resume(env: *mut JNIEnv, this: jobject) {
    jni_guard((), || { let _ = dispatch(env, this, Event::Resumed, ptr::null_mut()); })
}

unsafe extern "system" fn native_pause(env: *mut JNIEnv, this: jobject) {
    jni_guard((), || { drop_haptics_for_view(env, this); dispatch(env, this, Event::Paused, ptr::null_mut()); })
}

unsafe extern "system" fn native_stop(env: *mut JNIEnv, this: jobject) {
    jni_guard((), || { drop_haptics_for_view(env, this); dispatch(env, this, Event::Stopped, ptr::null_mut()); })
}

unsafe extern "system" fn native_back(env: *mut JNIEnv, this: jobject) -> jboolean {
    jni_guard(JNI_FALSE, || {
        if dispatch(env, this, Event::BackPressed, ptr::null_mut()) { JNI_TRUE } else { JNI_FALSE }
    })
}

unsafe extern "system" fn native_wake(env: *mut JNIEnv, this: jobject) {
    jni_guard((), || {
        let mut pending_ui: Option<(Arc<Mutex<Option<ViewBridge>>>, f32, Presentation)> = None;
        let active = HOST.with(|slot| {
            let mut borrow = slot.borrow_mut();
            let Some(host) = borrow.as_mut() else { return false };
            if host.state.is_inactive() || !host.matches_view(env, this) {
                return false;
            }
            let mut changed = host.stack.pump();
            changed |= super::inspect::pump_host(env, host);
            #[cfg(feature = "accessibility")]
            {
                changed |= host.stack.a11y_receive(&mut host.a11y);
            }
            if !host.state.can_draw() && changed {
                host.state.pending_wake = true;
            }
            if !host.state.resumed {
                let drained = host.stack.take_haptics();
                drop(drained);
            }
            let now = host.now_secs();
            let (apply, _) = step_selection(host, selection::Event::Tick { now });
            if let Some(p) = apply {
                pending_ui = Some((Arc::clone(&host.bridge), host.current_scale(), p));
            }
            true
        });
        if !active {
            return;
        }
        if let Some((bridge, scale, p)) = pending_ui {
            // SAFETY: `env` is the UI thread's `JNIEnv*` and `HOST` is not borrowed.
            unsafe { selection_jni::apply_presentation_bridge(env, &bridge, scale, p) };
        }
        dispatch(env, this, Event::Wake, ptr::null_mut());
    })
}

unsafe extern "system" fn native_detach_for_config_change(
    env: *mut JNIEnv,
    this: jobject,
) -> jlong {
    jni_guard(0, || {
        let should_detach = HOST.with(|slot| {
            let borrow = slot.borrow();
            borrow
                .as_ref()
                .is_some_and(|host| !host.state.is_inactive() && host.matches_view(env, this))
        });
        if !should_detach {
            return 0;
        }
        dispatch(env, this, Event::DetachForConfigChange, ptr::null_mut());
        HOST.with(|slot| {
            slot.borrow()
                .as_ref()
                .filter(|host| host.state.detached && !host.state.destroyed)
                .map_or(0, |host| host.state.retain_token as jlong)
        })
    })
}

unsafe extern "system" fn native_reattach(
    env: *mut JNIEnv,
    this: jobject,
    token: jlong,
) -> jboolean {
    jni_guard(JNI_FALSE, || {
        let Ok(expected_token) = u64::try_from(token) else {
            return JNI_FALSE;
        };
        if expected_token == 0 {
            return JNI_FALSE;
        }
        let can_reattach = HOST.with(|slot| {
            let borrow = slot.borrow();
            borrow.as_ref().is_some_and(|host| {
                host.state.detached
                    && !host.state.destroyed
                    && host.state.retain_token == expected_token
            })
        });
        if !can_reattach {
            return JNI_FALSE;
        }
        // SAFETY: `env` and `this` are valid JNI handles for the recreated `RuneView`.
        let Some(new_bridge) = (unsafe { ViewBridge::bind(env, this) }) else {
            rune_core::eprintln_lossy!("rune: failed to bind dev.rune.RuneView JNI callbacks on reattach");
            return JNI_FALSE;
        };
        let mut incoming = Some(new_bridge);
        let mut stale_bridge: Option<ViewBridge> = None;
        let mut pending_exclude_from_capture = None;
        let mut pending_translucent = None;
        let mut pending_back_intercept = None;
        let mut pending_device_signals = None;
        let mut pending_color_scheme = None;
        let reattached = HOST.with(|slot| {
            let mut borrow = slot.borrow_mut();
            let Some(host) = borrow.as_mut() else {
                return false;
            };
            if !host.state.detached
                || host.state.destroyed
                || host.state.retain_token != expected_token
            {
                return false;
            }
            let Some(bound) = incoming.take() else {
                return false;
            };
            host.reset_view_state_for_reattach();
            host.stack.set_interactive_keyboard_supported(bound.api_level >= 30 && !bound.control_ime_dismiss.is_null());
            {
                let mut guard = host.bridge.lock().unwrap_or_else(|e| e.into_inner());
                stale_bridge = guard.replace(bound);
            }
            let effects = crate::platform::android::machine::step(
                &mut host.state,
                Event::ReattachActivity,
            );
            debug_assert!(effects.is_empty());
            drop(effects);
            host.stack.pump();
            super::inspect::maybe_bind_host(host);
            pending_exclude_from_capture = host.take_exclude_from_capture_sync(env);
            pending_translucent = host.take_surface_translucent_sync(env);
            pending_back_intercept = host.take_back_gesture_intercept_sync(env);
            pending_device_signals = host.take_device_signals_sync(env);
            pending_color_scheme = host.take_color_scheme_sync(env);
            true
        });
        if let Some(unused) = incoming {
            // SAFETY: `env` is the UI thread's valid `JNIEnv*` and `unused.obj` is a global ref.
            unsafe {
                bridge::jni_delete_global_ref(env, unused.obj);
                super::clear_bound_targets(env);
            }
            return JNI_FALSE;
        }
        if let Some(prev) = stale_bridge {
            // SAFETY: `env` is the UI thread's valid `JNIEnv*` and `prev.obj` is a global ref.
            unsafe { bridge::jni_delete_global_ref(env, prev.obj) };
        }
        if let Some(sync) = pending_exclude_from_capture {
            // SAFETY: `env` is the UI thread's `JNIEnv*`, `sync.0` is an owned local ref, and `HOST` is not borrowed.
            unsafe { apply_exclude_from_capture(env, sync) };
        }
        // SAFETY: `env` is the UI thread's `JNIEnv*` and `HOST` is not borrowed.
        unsafe {
            super::apply_bool_sync(env, pending_translucent);
            super::apply_bool_sync(env, pending_back_intercept);
            super::apply_int_sync(env, pending_device_signals);
            super::apply_int_sync(env, pending_color_scheme);
        }
        if reattached { JNI_TRUE } else { JNI_FALSE }
    })
}

unsafe extern "system" fn native_open_url(
    env: *mut JNIEnv,
    this: jobject,
    url: jstring,
) -> jboolean {
    jni_guard(JNI_FALSE, || {
        // SAFETY: `env` and `url` (possibly null) are valid JNI handles passed from `RuneView`.
        let Some(clean) = (unsafe { links::from_jstring_url(env, url) }) else {
            return JNI_FALSE;
        };
        if auth::jni::try_consume_callback_url(&clean) || crate::open_url::incoming::try_receive(clean) {
            dispatch(env, this, Event::Wake, ptr::null_mut());
            JNI_TRUE
        } else {
            JNI_FALSE
        }
    })
}

unsafe extern "system" fn native_destroy_parked(
    env: *mut JNIEnv,
    _cls: jclass,
    token: jlong,
) -> jboolean {
    jni_guard(JNI_FALSE, || {
        let Ok(expected_token) = u64::try_from(token) else {
            return JNI_FALSE;
        };
        if expected_token == 0 {
            return JNI_FALSE;
        }
        let abandoned = HOST.with(|slot| {
            let mut borrow = slot.borrow_mut();
            let Some(host) = borrow.as_mut() else {
                return None;
            };
            let effects = crate::platform::android::machine::step(
                &mut host.state,
                Event::DestroyParked(expected_token),
            );
            if effects
                .into_iter()
                .any(|e| e == crate::platform::android::machine::Effect::Shutdown)
            {
                borrow.take()
            } else {
                None
            }
        });
        if let Some(mut old) = abandoned {
            old.shutdown(env);
            JNI_TRUE
        } else {
            JNI_FALSE
        }
    })
}

unsafe extern "system" fn native_trim_memory(env: *mut JNIEnv, this: jobject, level: jint) {
    jni_guard((), || {
        if this.is_null() {
            return;
        }
        let is_current = HOST.with(|slot| {
            slot.borrow()
                .as_ref()
                .is_some_and(|host| !host.state.is_inactive() && host.matches_view(env, this))
        });
        if !is_current {
            return;
        }
        let _ = dispatch(env, this, Event::TrimMemory(level), ptr::null_mut());
    })
}

unsafe extern "system" fn native_destroy(env: *mut JNIEnv, this: jobject) {
    jni_guard((), || { dispatch(env, this, Event::Destroy, ptr::null_mut()); })
}
