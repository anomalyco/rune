//! Android notification backend built directly on platform `android.app.NotificationManager`,
//! `android.app.NotificationChannel` (API 26+), `Notification.Builder`, and `PendingIntent` over
//! `rune_core::android_ffi` JNI 1.6 bindings (no AndroidX required; works in both AndroidX-free `RuneActivity`
//! hosts and Gradle/AndroidX apps).
//!
//! ## Features
//! - **Notification channels (API 26+):** registers two stable channels — [`CHANNEL_ID_SILENT`]
//!   (`IMPORTANCE_LOW`, sound `null`, vibration disabled) for the silent default
//!   (`Notification::sound(false)`) and [`CHANNEL_ID_DEFAULT`] (`IMPORTANCE_DEFAULT`) for
//!   `Notification::sound(true)`. Calling [`crate::register`] updates the user-visible channel
//!   names in place without creating orphan channels.
//! - **Runtime permission (Android 13 / API 33+):** queries and requests
//!   [`POST_NOTIFICATIONS_PERMISSION`] (`android.permission.POST_NOTIFICATIONS`), mapping to
//!   `Permission::{Allowed, Denied, NotDetermined}` (distinguishing fresh installs from permanent
//!   denials via `shouldShowRequestPermissionRationale` + persisted `SharedPreferences` state). On
//!   API < 33 maps `NotificationManager.areNotificationsEnabled()` to `Allowed` / `Denied`.
//! - **Posting, replacing, and removing:** posts via `NotificationManager.notify(tag, 0, notif)`
//!   and removes via `NotificationManager.cancel(tag, 0)` where `tag` is `Notification::id`, so
//!   replacements and removals are exact without 32-bit hash collisions.
//! - **Tap activation (cold launch & foreground):** attaches a `PendingIntent.getActivity` carrying
//!   a versioned length-prefixed payload extra (`EXTRA_NOTIFICATION_PAYLOAD`), fallback ID extra
//!   (`EXTRA_NOTIFICATION_ID`), and unique nonce (`EXTRA_NOTIFICATION_NONCE`). Taps arriving before
//!   [`crate::on_click`] buffer in FIFO order and drain once a handler is registered.

#![allow(unsafe_code)]

mod delivered;
mod host;
mod jni;
mod media;
mod notify;
mod permissions;
mod requests;

use std::ffi::c_void;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicI8, AtomicI32, AtomicPtr, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

use self::host::{
    api_level, promote_app_context, promote_live_activity, refresh_channels, resolve_vm,
    should_skip_launch_intent,
};
use self::jni::{JavaVM, LocalRef, jobject, jvalue, with_env, with_env_void};
use self::notify::{post_with_env, read_activity_launch_intent, read_and_consume_intent};
use self::permissions::notification_manager;
use super::android_format::{self, IntentTapInput, NOTIFICATION_TAG_ID, TapInbox};
use super::{Click, Notification};

pub(super) use self::delivered::{delivered, remove_group};
pub(super) use self::host::app_focused;
pub(super) use self::permissions::interruptions_allowed;
pub use self::requests::on_request_permissions_result;
pub(super) use self::requests::{permission, request_permission};

pub use super::android_format::{
    ACTION_NOTIFICATION_CLICK, CHANNEL_ID_DEFAULT, CHANNEL_ID_SILENT, CHANNEL_ID_URGENT,
    CHANNEL_ID_URGENT_SILENT, EXTRA_NOTIFICATION_ACTION, EXTRA_NOTIFICATION_ID,
    EXTRA_NOTIFICATION_NONCE, EXTRA_NOTIFICATION_PAYLOAD, POST_NOTIFICATIONS_PERMISSION,
    REQUEST_CODE_POST_NOTIFICATIONS,
};

static JAVA_VM: AtomicPtr<JavaVM> = AtomicPtr::new(ptr::null_mut());
static CACHED_API_LEVEL: AtomicI32 = AtomicI32::new(0);
static SMALL_ICON_OVERRIDE: AtomicI32 = AtomicI32::new(0);
static REQUESTED_FLAG: AtomicBool = AtomicBool::new(false);
static CHANNELS_DIRTY: AtomicBool = AtomicBool::new(true);
static FOCUS_OVERRIDE: AtomicI8 = AtomicI8::new(-1); // -1 = query OS, 0 = false, 1 = true
static TAP_NONCE_SEQ: AtomicU64 = AtomicU64::new(1);
static HOOKS_REGISTERED: AtomicBool = AtomicBool::new(false);

struct HostRefs {
    app_context: jobject,
    activity: jobject,
}

// SAFETY: JNI global references are valid across all threads attached to the same `JavaVM`.
unsafe impl Send for HostRefs {}

/// Locks `mutex`, recovering the data from a poisoned lock.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn host_refs() -> &'static Mutex<HostRefs> {
    static REFS: OnceLock<Mutex<HostRefs>> = OnceLock::new();
    REFS.get_or_init(|| {
        Mutex::new(HostRefs {
            app_context: ptr::null_mut(),
            activity: ptr::null_mut(),
        })
    })
}

fn app_name_slot() -> &'static Mutex<Option<String>> {
    static NAME: OnceLock<Mutex<Option<String>>> = OnceLock::new();
    NAME.get_or_init(|| Mutex::new(None))
}

fn pending_clicks() -> &'static Mutex<TapInbox> {
    static PENDING: OnceLock<Mutex<TapInbox>> = OnceLock::new();
    PENDING.get_or_init(|| Mutex::new(TapInbox::default()))
}

/// Initializes the Android notification backend with the host process's `JavaVM*` and an Android
/// `Context` (passing an `Activity` also registers it for `requestPermissions`, launch `Intent`
/// inspection, and `hasWindowFocus`).
///
/// Calling `init` is recommended from `JNI_OnLoad` or `Activity.onCreate`; when omitted, the
/// backend still attempts `JNI_GetCreatedJavaVMs` + `ActivityThread.currentApplication()` fallback
/// discovery (which supplies an `Application` context only).
///
/// # Safety
/// - `vm` must be a valid `JavaVM*` valid for the lifetime of the ART process (or null).
/// - `context` must be a valid JNI local or global reference to an `android.content.Context` for
///   `vm` on the calling thread (or null to only store `vm`).
pub unsafe fn init(vm: *mut c_void, context: *mut c_void) -> bool {
    if vm.is_null() {
        return false;
    }
    let vm = vm.cast::<JavaVM>();
    JAVA_VM.store(vm, Ordering::Release);
    if context.is_null() {
        return true;
    }
    // SAFETY: caller guarantees `vm` is live for the process lifetime and `context` is a valid
    // `android.content.Context` reference on this thread; `getApplicationContext` takes no args,
    // and `old_app`/`old_act` were owned global references from the same process `JavaVM`.
    unsafe {
        with_env(vm, |env| {
            let Some(ctx) = LocalRef::promote(env, context.cast()) else {
                return false;
            };
            let ctx_cls = env.find_class(c"android/content/Context");
            let app_local = ctx_cls.as_ref().and_then(|cls| {
                let get_app = env.get_method_id(
                    cls,
                    c"getApplicationContext",
                    c"()Landroid/content/Context;",
                )?;
                env.call_object_method(&ctx, get_app, &[])
            });
            let app_src = app_local.as_ref().unwrap_or(&ctx);
            let new_app = env.new_global_ref(app_src);
            if new_app.is_null() {
                return false;
            }
            let is_activity = env
                .find_class(c"android/app/Activity")
                .is_some_and(|act_cls| env.is_instance_of(&ctx, &act_cls));
            let new_act = if is_activity {
                env.new_global_ref(&ctx)
            } else {
                ptr::null_mut()
            };

            let (old_app, old_act) = {
                let mut guard = lock(host_refs());
                let old_app = std::mem::replace(&mut guard.app_context, new_app);
                let old_act = if is_activity {
                    std::mem::replace(&mut guard.activity, new_act)
                } else {
                    ptr::null_mut()
                };
                (old_app, old_act)
            };
            env.delete_global_ref(old_app);
            env.delete_global_ref(old_act);
            CHANNELS_DIRTY.store(true, Ordering::Release);
            true
        })
        .unwrap_or(false)
    }
}

/// Replaces or clears (when `activity` is null) the active `android.app.Activity` global reference
/// without discarding the retained `applicationContext`. Call with null in `Activity.onDestroy` to
/// avoid leaking destroyed activities across configuration changes.
///
/// # Safety
/// `activity` must be null or a valid JNI local/global reference to an `android.app.Activity` on
/// the calling thread.
pub unsafe fn set_activity(activity: *mut c_void) {
    let Some(vm) = resolve_vm() else {
        return;
    };
    // SAFETY: `vm` is live for the process, `activity` is null or a valid JNI reference per
    // caller contract, and `old_act` is an owned global reference from the same `JavaVM`.
    unsafe {
        with_env_void(vm, |env| {
            let new_act = if activity.is_null() {
                ptr::null_mut()
            } else {
                LocalRef::promote(env, activity.cast())
                    .map_or(ptr::null_mut(), |act| env.new_global_ref(&act))
            };
            let old_act = std::mem::replace(&mut lock(host_refs()).activity, new_act);
            env.delete_global_ref(old_act);
        });
    }
}

/// Overrides the drawable resource ID passed to `Notification.Builder.setSmallIcon(int)`.
/// Pass `0` to resume auto-resolving `ApplicationInfo.icon` (falling back to
/// `android.R.drawable.sym_def_app_icon`).
pub fn set_small_icon(res_id: i32) {
    SMALL_ICON_OVERRIDE.store(res_id.max(0), Ordering::Release);
}

/// Sets an explicit foreground focus override (for example from `Activity.onWindowFocusChanged`),
/// or `None` to query `Activity.hasWindowFocus()` / `ActivityManager.getMyMemoryState()`.
pub fn set_app_focused(focused: Option<bool>) {
    FOCUS_OVERRIDE.store(focused.map_or(-1, i8::from), Ordering::Release);
}

/// Inspects an Android `Intent` (from `Activity.onCreate` or `Activity.onNewIntent`) for a Rune
/// notification tap, removes the consumed extras so the same `Intent` is not replayed, and
/// delivers the [`Click`] to [`crate::on_click`] (or buffers it in FIFO order until installed).
///
/// Pass `recreated = true` when `savedInstanceState != null` in `Activity.onCreate`.
///
/// # Safety
/// `intent` must be null or a valid JNI reference to an `android.content.Intent` on this thread.
pub unsafe fn handle_intent(intent: *mut c_void, recreated: bool) -> bool {
    if intent.is_null() || recreated {
        return false;
    }
    let Some(vm) = resolve_vm() else {
        return false;
    };
    // SAFETY: `vm` is live and `intent` is a valid JNI reference per caller contract.
    let parsed = unsafe {
        with_env(vm, |env| {
            let intent_ref = LocalRef::promote(env, intent.cast())?;
            read_and_consume_intent(env, &intent_ref, recreated)
        })
    }
    .flatten();
    parsed.is_some_and(deliver_or_buffer)
}

/// Safe entry point for Kotlin/Java hosts that already extracted [`EXTRA_NOTIFICATION_PAYLOAD`]
/// from a tap `Intent` and filtered out `savedInstanceState != null` / Recents relaunches.
pub fn on_tap_payload(payload: &str, action: Option<&str>, nonce: Option<&str>) -> bool {
    let input = IntentTapInput {
        recreated: false,
        flags: 0,
        payload: Some(payload),
        fallback_id: None,
        action,
        nonce,
    };
    android_format::extract_tap(input).is_some_and(deliver_or_buffer)
}

pub(super) fn register(_id: &str, name: &str) {
    let trimmed = name.trim();
    *lock(app_name_slot()) = (!trimmed.is_empty()).then(|| trimmed.to_owned());
    CHANNELS_DIRTY.store(true, Ordering::Release);
    // Best-effort channel update if Android runtime is already initialized.
    if let Some(vm) = resolve_vm() {
        // SAFETY: `vm` is live for the process lifetime.
        unsafe {
            with_env_void(vm, refresh_channels);
        }
    }
}

pub(super) fn available() -> bool {
    let Some(vm) = resolve_vm() else {
        return false;
    };
    // SAFETY: `vm` is live for the process lifetime.
    unsafe { with_env(vm, |env| promote_app_context(env).is_some()).unwrap_or(false) }
}

pub(super) fn post(n: &Notification) -> bool {
    let Some(vm) = resolve_vm() else {
        return false;
    };
    // SAFETY: `vm` is live for the process lifetime.
    unsafe { with_env(vm, |env| post_with_env(env, n)).unwrap_or(false) }
}

pub(super) fn remove(ids: &[&str]) {
    if ids.is_empty() {
        return;
    }
    let Some(vm) = resolve_vm() else {
        return;
    };
    // SAFETY: `vm` is live for the process lifetime; `cancel_m` is resolved on `nm`'s runtime
    // class with descriptor `(Ljava/lang/String;I)V` and called with a live `jstring` and `jint`.
    unsafe {
        with_env_void(vm, |env| {
            let Some(ctx) = promote_app_context(env) else {
                return;
            };
            let Some(nm) = notification_manager(env, &ctx) else {
                return;
            };
            let Some(nm_cls) = env.get_object_class(&nm) else {
                return;
            };
            let Some(cancel_m) = env.get_method_id(&nm_cls, c"cancel", c"(Ljava/lang/String;I)V")
            else {
                return;
            };
            for id in ids {
                if let Some(jtag) = env.to_jstring(id) {
                    let args = [
                        jvalue { l: jtag.obj() },
                        jvalue {
                            i: NOTIFICATION_TAG_ID,
                        },
                    ];
                    env.call_void_method(&nm, cancel_m, &args);
                }
            }
        });
    }
}

/// Installs `rune-notify`'s Android forwarding hooks in `rune-core` once so `RuneActivity` and
/// `RuneView` route permission results and tap intents here automatically, then drains any taps
/// buffered before registration outside any lock.
pub(super) fn ensure_host_hooks() {
    if HOOKS_REGISTERED.load(Ordering::Acquire) {
        return;
    }
    let pending = rune_core::android_jni::register_notify_hooks(
        rune_core::android_jni::AndroidNotifyHooks {
            on_request_permissions_result: self::requests::on_request_permissions_result,
            on_tap: handle_pending_tap,
        },
    );
    HOOKS_REGISTERED.store(true, Ordering::Release);
    for tap in pending {
        let _ = handle_pending_tap(tap);
    }
}

fn handle_pending_tap(tap: rune_core::android_jni::PendingAndroidNotifyTap) -> bool {
    let input = IntentTapInput {
        recreated: false,
        flags: tap.flags,
        payload: tap.payload.as_deref(),
        fallback_id: tap.fallback_id.as_deref(),
        action: tap.action.as_deref(),
        nonce: tap.nonce.as_deref(),
    };
    android_format::extract_tap(input).is_some_and(deliver_or_buffer)
}

pub(super) fn prepare() {
    let Some(vm) = resolve_vm() else {
        return;
    };
    let skip_launch = should_skip_launch_intent();
    // SAFETY: `vm` is live for the process lifetime.
    let parsed = unsafe {
        with_env(vm, |env| {
            refresh_channels(env);
            if skip_launch {
                return None;
            }
            let act = promote_live_activity(env)?;
            read_activity_launch_intent(env, &act)
        })
        .flatten()
    };
    if let Some(parsed) = parsed {
        deliver_or_buffer(parsed);
    }
}

/// Inspects the attached `Activity`'s launch `Intent` when `on_click` is installed directly without
/// a prior `prepare()` call. Already-consumed intents have no extras left and return immediately.
pub(super) fn inspect_launch_intent() {
    let Some(vm) = resolve_vm() else {
        return;
    };
    if should_skip_launch_intent() {
        return;
    }
    // SAFETY: `vm` is live for the process lifetime.
    let parsed = unsafe {
        with_env(vm, |env| {
            let act = promote_live_activity(env)?;
            read_activity_launch_intent(env, &act)
        })
        .flatten()
    };
    if let Some(parsed) = parsed {
        deliver_or_buffer(parsed);
    }
}

/// Drains buffered taps while the caller holds `super::handler()` (preserving lock ordering).
pub(super) fn drain_pending_clicks() -> Vec<Click> {
    lock(pending_clicks()).drain()
}

fn deliver_or_buffer((click, dedup_key): (Click, Option<String>)) -> bool {
    // Always lock `super::handler()` before `pending_clicks()` to match `crate::on_click`.
    let target = {
        let h = lock(super::handler());
        let mut q = lock(pending_clicks());
        if let Some(key) = dedup_key
            && !q.record_seen(key)
        {
            return false;
        }
        match h.as_ref() {
            Some(f) => Some((Arc::clone(f), click)),
            None => {
                q.push_unchecked(click);
                None
            }
        }
    };
    if let Some((f, click)) = target {
        super::caught("a click handler", (), || f(click));
    }
    true
}
