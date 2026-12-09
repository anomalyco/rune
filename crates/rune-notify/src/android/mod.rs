//! Android notification backend built directly on platform `android.app.NotificationManager`,
//! `android.app.NotificationChannel` (API 26+), `Notification.Builder`, and `PendingIntent` over
//! `jni-sys` JNI 1.6 bindings (no AndroidX required; works in both AndroidX-free `RuneActivity`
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

mod jni;
mod notify;
mod permissions;

use std::ffi::c_void;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicI8, AtomicI32, AtomicPtr, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use self::jni::{
    Env, JavaVM, LocalRef, discover_java_vm, jobject, jvalue, with_env, with_env_void,
};
use self::notify::{
    ensure_channels, post_with_env, read_activity_launch_intent, read_and_consume_intent,
};
use self::permissions::{
    launch_runtime_permission_request, mark_permission_requested, notification_manager,
    probe_permission, probe_permission_with, query_notifications_enabled,
};
use super::android_format::{
    self, IntentTapInput, NOTIFICATION_TAG_ID, PENDING_PERMISSION_CBS_MAX, PermissionRequestAction,
    TapInbox,
};
use super::{Click, Notification, Permission};

pub use super::android_format::{
    ACTION_NOTIFICATION_CLICK, CHANNEL_ID_DEFAULT, CHANNEL_ID_SILENT, EXTRA_NOTIFICATION_ACTION,
    EXTRA_NOTIFICATION_ID, EXTRA_NOTIFICATION_NONCE, EXTRA_NOTIFICATION_PAYLOAD,
    POST_NOTIFICATIONS_PERMISSION, REQUEST_CODE_POST_NOTIFICATIONS,
};

type PermissionCallback = Box<dyn FnOnce(Permission) + Send + 'static>;

static JAVA_VM: AtomicPtr<JavaVM> = AtomicPtr::new(ptr::null_mut());
static CACHED_API_LEVEL: AtomicI32 = AtomicI32::new(0);
static SMALL_ICON_OVERRIDE: AtomicI32 = AtomicI32::new(0);
static REQUESTED_FLAG: AtomicBool = AtomicBool::new(false);
static CHANNELS_DIRTY: AtomicBool = AtomicBool::new(true);
static FOCUS_OVERRIDE: AtomicI8 = AtomicI8::new(-1); // -1 = query OS, 0 = false, 1 = true
static TAP_NONCE_SEQ: AtomicU64 = AtomicU64::new(1);

struct HostRefs {
    app_context: jobject,
    activity: jobject,
}

// SAFETY: JNI global references are valid across all threads attached to the same `JavaVM`.
unsafe impl Send for HostRefs {}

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

fn pending_permission_cbs() -> &'static Mutex<Vec<PermissionCallback>> {
    static CBS: OnceLock<Mutex<Vec<PermissionCallback>>> = OnceLock::new();
    CBS.get_or_init(|| Mutex::new(Vec::new()))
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
                let mut guard = host_refs().lock().unwrap_or_else(|e| e.into_inner());
                let prev_app = guard.app_context;
                guard.app_context = new_app;
                let prev_act = if is_activity {
                    let prev = guard.activity;
                    guard.activity = new_act;
                    prev
                } else {
                    ptr::null_mut()
                };
                (prev_app, prev_act)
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
            let old_act = {
                let mut guard = host_refs().lock().unwrap_or_else(|e| e.into_inner());
                let prev = guard.activity;
                guard.activity = new_act;
                prev
            };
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
    let encoded = match focused {
        None => -1,
        Some(false) => 0,
        Some(true) => 1,
    };
    FOCUS_OVERRIDE.store(encoded, Ordering::Release);
}

/// Forwards `Activity.onRequestPermissionsResult` so pending [`crate::request_permission`]
/// callbacks complete with the user's answer. Returns `true` when `request_code` matched
/// [`REQUEST_CODE_POST_NOTIFICATIONS`].
pub fn on_request_permissions_result(
    request_code: i32,
    permissions: &[&str],
    grant_results: &[i32],
) -> bool {
    if request_code != REQUEST_CODE_POST_NOTIFICATIONS {
        return false;
    }
    let enabled = query_notifications_enabled().unwrap_or(true);
    let interrupted = android_format::is_interrupted_permission_result(permissions, grant_results);
    let status = if interrupted {
        probe_permission().map_or(Permission::Denied, android_format::resolve_permission)
    } else {
        mark_permission_requested();
        android_format::permission_from_request_result(
            request_code,
            permissions,
            grant_results,
            enabled,
        )
        .unwrap_or(Permission::Denied)
    };
    let callbacks: Vec<PermissionCallback> = {
        let mut guard = pending_permission_cbs()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        guard.drain(..).collect()
    };
    for cb in callbacks {
        super::caught("a notification permission callback", (), || cb(status));
    }
    true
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
    let Some((click, dedup_key)) = parsed else {
        return false;
    };
    deliver_or_buffer(click, dedup_key)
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
    let Some((click, dedup_key)) = android_format::extract_tap(input) else {
        return false;
    };
    deliver_or_buffer(click, dedup_key)
}

pub(super) fn register(_id: &str, name: &str) {
    let trimmed = name.trim();
    let mut slot = app_name_slot().lock().unwrap_or_else(|e| e.into_inner());
    *slot = (!trimmed.is_empty()).then(|| trimmed.to_owned());
    drop(slot);
    CHANNELS_DIRTY.store(true, Ordering::Release);
    // Best-effort channel update if Android runtime is already initialized.
    if let Some(vm) = resolve_vm() {
        // SAFETY: `vm` is live for the process lifetime.
        unsafe {
            with_env_void(vm, |env| {
                if let Some(ctx) = promote_app_context(env) {
                    let api = api_level(env);
                    if let Some(nm) = notification_manager(env, &ctx) {
                        ensure_channels(env, &nm, api);
                    }
                }
            });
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

pub(super) fn permission(cb: impl FnOnce(Permission) + Send + 'static) {
    let status =
        probe_permission().map_or(Permission::Unavailable, android_format::resolve_permission);
    super::caught("a notification permission callback", (), || cb(status));
}

pub(super) fn request_permission(cb: impl FnOnce(Permission) + Send + 'static) {
    let Some(vm) = resolve_vm() else {
        cb(Permission::Unavailable);
        return;
    };
    // SAFETY: `vm` is live for the process lifetime.
    let decision = unsafe {
        with_env(vm, |env| {
            let ctx = promote_app_context(env)?;
            let act = promote_live_activity(env);
            let probe = probe_permission_with(env, &ctx, act.as_ref())?;
            Some(android_format::plan_permission_request(
                probe,
                act.is_some(),
            ))
        })
        .flatten()
    };
    let Some(action) = decision else {
        cb(Permission::Unavailable);
        return;
    };
    match action {
        PermissionRequestAction::ReturnImmediate(status) => {
            super::caught("a notification permission callback", (), || cb(status));
        }
        PermissionRequestAction::PromptRuntimePermission => {
            let should_launch = {
                let mut guard = pending_permission_cbs()
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                let first = guard.is_empty();
                if guard.len() < PENDING_PERMISSION_CBS_MAX {
                    guard.push(Box::new(cb));
                } else {
                    drop(guard);
                    super::caught("a notification permission callback", (), || {
                        cb(Permission::Denied);
                    });
                    return;
                }
                first
            };
            if should_launch && !launch_runtime_permission_request() {
                let callbacks: Vec<PermissionCallback> = {
                    let mut guard = pending_permission_cbs()
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    guard.drain(..).collect()
                };
                let fallback = probe_permission()
                    .map_or(Permission::Unavailable, android_format::resolve_permission);
                for pending in callbacks {
                    super::caught("a notification permission callback", (), || {
                        pending(fallback)
                    });
                }
            }
        }
    }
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

pub(super) fn prepare() {
    let Some(vm) = resolve_vm() else {
        return;
    };
    // SAFETY: `vm` is live for the process lifetime.
    let parsed = unsafe {
        with_env(vm, |env| {
            if let Some(ctx) = promote_app_context(env) {
                let api = api_level(env);
                if let Some(nm) = notification_manager(env, &ctx) {
                    ensure_channels(env, &nm, api);
                }
            }
            let act = promote_live_activity(env)?;
            read_activity_launch_intent(env, &act)
        })
        .flatten()
    };
    if let Some((click, dedup_key)) = parsed {
        deliver_or_buffer(click, dedup_key);
    }
}

/// Inspects the attached `Activity`'s launch `Intent` when `on_click` is installed directly without
/// a prior `prepare()` call. Already-consumed intents have no extras left and return immediately.
pub(super) fn inspect_launch_intent() {
    let Some(vm) = resolve_vm() else {
        return;
    };
    // SAFETY: `vm` is live for the process lifetime.
    let parsed = unsafe {
        with_env(vm, |env| {
            let act = promote_live_activity(env)?;
            read_activity_launch_intent(env, &act)
        })
        .flatten()
    };
    if let Some((click, dedup_key)) = parsed {
        deliver_or_buffer(click, dedup_key);
    }
}

/// Drains buffered taps while the caller holds `super::handler()` (preserving lock ordering).
pub(super) fn drain_pending_clicks() -> Vec<Click> {
    pending_clicks()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .drain()
}

pub(super) fn app_focused() -> bool {
    match FOCUS_OVERRIDE.load(Ordering::Acquire) {
        0 => return false,
        1 => return true,
        _ => {}
    }
    let Some(vm) = resolve_vm() else {
        return false;
    };
    // SAFETY: `vm` is live for the process lifetime; every JNI method/field ID below is resolved
    // against its receiver's exact runtime class and invoked with matching argument types.
    unsafe {
        with_env(vm, |env| {
            if let Some(act) = promote_live_activity(env)
                && let Some(act_cls) = env.get_object_class(&act)
                && let Some(has_focus) = env.get_method_id(&act_cls, c"hasWindowFocus", c"()Z")
                && let Some(focused) = env.call_boolean_method(&act, has_focus, &[])
            {
                return focused;
            }
            let Some(am_cls) = env.find_class(c"android/app/ActivityManager") else {
                return false;
            };
            let Some(info_cls) =
                env.find_class(c"android/app/ActivityManager$RunningAppProcessInfo")
            else {
                return false;
            };
            let Some(ctor) = env.get_method_id(&info_cls, c"<init>", c"()V") else {
                return false;
            };
            let Some(info_obj) = env.new_object(&info_cls, ctor, &[]) else {
                return false;
            };
            let Some(get_state) = env.get_static_method_id(
                &am_cls,
                c"getMyMemoryState",
                c"(Landroid/app/ActivityManager$RunningAppProcessInfo;)V",
            ) else {
                return false;
            };
            let arg = [jvalue { l: info_obj.obj() }];
            if !env.call_static_void_method(&am_cls, get_state, &arg) {
                return false;
            }
            let Some(imp_field) = env.get_field_id(&info_cls, c"importance", c"I") else {
                return false;
            };
            env.get_int_field(&info_obj, imp_field)
                .is_some_and(android_format::is_process_foreground)
        })
        .unwrap_or(false)
    }
}

fn deliver_or_buffer(click: Click, dedup_key: Option<String>) -> bool {
    // Always lock `super::handler()` before `pending_clicks()` to match `crate::on_click`.
    let target = {
        let h = super::handler().lock().unwrap_or_else(|e| e.into_inner());
        let mut q = pending_clicks().lock().unwrap_or_else(|e| e.into_inner());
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

fn resolve_vm() -> Option<*mut JavaVM> {
    let existing = JAVA_VM.load(Ordering::Acquire);
    if !existing.is_null() {
        return Some(existing);
    }
    let discovered = discover_java_vm();
    if discovered.is_null() {
        return None;
    }
    match JAVA_VM.compare_exchange(
        ptr::null_mut(),
        discovered,
        Ordering::AcqRel,
        Ordering::Acquire,
    ) {
        Ok(_) => Some(discovered),
        Err(active) => (!active.is_null()).then_some(active),
    }
}

fn promote_app_context<'a>(env: Env<'a>) -> Option<LocalRef<'a>> {
    {
        let guard = host_refs().lock().unwrap_or_else(|e| e.into_inner());
        if !guard.app_context.is_null() {
            // SAFETY: `guard.app_context` is a live `android.content.Context` global reference
            // kept alive for the duration of the mutex guard.
            return unsafe { LocalRef::promote(env, guard.app_context) };
        }
    }
    // Fallback: `android.app.ActivityThread.currentApplication()` when `init` was not called.
    let at_cls = env.find_class(c"android/app/ActivityThread")?;
    let current = env.get_static_method_id(
        &at_cls,
        c"currentApplication",
        c"()Landroid/app/Application;",
    )?;
    // SAFETY: `current` is a static zero-arg method returning `android.app.Application` on `at_cls`.
    let app = unsafe { env.call_static_object_method(&at_cls, current, &[]) }?;
    let global = env.new_global_ref(&app);
    if !global.is_null() {
        let mut guard = host_refs().lock().unwrap_or_else(|e| e.into_inner());
        if guard.app_context.is_null() {
            guard.app_context = global;
        } else {
            drop(guard);
            // SAFETY: `global` was just created on `env`'s VM and never published to `host_refs`.
            unsafe { env.delete_global_ref(global) };
        }
    }
    Some(app)
}

fn promote_live_activity<'a>(env: Env<'a>) -> Option<LocalRef<'a>> {
    let act = {
        let guard = host_refs().lock().unwrap_or_else(|e| e.into_inner());
        if guard.activity.is_null() {
            return None;
        }
        // SAFETY: `guard.activity` is a live `android.app.Activity` global reference while locked.
        unsafe { LocalRef::promote(env, guard.activity)? }
    };
    let cls = env.get_object_class(&act)?;
    if let Some(is_fin) = env.get_method_id(&cls, c"isFinishing", c"()Z")
        // SAFETY: `is_fin` is a zero-arg `Z`-returning instance method on `act`'s runtime class.
        && unsafe { env.call_boolean_method(&act, is_fin, &[]) } == Some(true)
    {
        return None;
    }
    if let Some(is_dest) = env.get_method_id(&cls, c"isDestroyed", c"()Z")
        // SAFETY: `is_dest` is a zero-arg `Z`-returning instance method on `act`'s runtime class.
        && unsafe { env.call_boolean_method(&act, is_dest, &[]) } == Some(true)
    {
        return None;
    }
    Some(act)
}

fn api_level(env: Env<'_>) -> i32 {
    let cached = CACHED_API_LEVEL.load(Ordering::Acquire);
    if cached > 0 {
        return cached;
    }
    let sdk = env
        .find_class(c"android/os/Build$VERSION")
        .and_then(|cls| {
            let field = env.get_static_field_id(&cls, c"SDK_INT", c"I")?;
            // SAFETY: `field` is the static `I` field `SDK_INT` resolved on `cls`.
            unsafe { env.get_static_int_field(&cls, field) }
        })
        .unwrap_or(0);
    if sdk > 0 {
        CACHED_API_LEVEL.store(sdk, Ordering::Release);
    }
    sdk
}
