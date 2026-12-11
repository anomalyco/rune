//! Listing active Android notifications and dismissing notification groups via
//! `NotificationManager.getActiveNotifications()` (API 23+).

#![allow(unsafe_code)]

use std::ptr;

use super::host::{api_level, promote_app_context, resolve_vm};
use super::jni::{Env, LocalRef, jvalue, with_env, with_env_void};
use super::permissions::notification_manager;
use crate::DeliveredNotification;
use crate::android_format;

fn read_notification_title<'a>(env: Env<'a>, notif: &LocalRef<'a>) -> String {
    let Some(n_cls) = env.get_object_class(notif) else {
        return String::new();
    };
    let Some(extras_f) = env.get_field_id(&n_cls, c"extras", c"Landroid/os/Bundle;") else {
        return String::new();
    };
    // SAFETY: `extras_f` is the `Landroid/os/Bundle;` field on `android.app.Notification`.
    let Some(extras) = (unsafe { env.get_object_field(notif, extras_f) }) else {
        return String::new();
    };
    let Some(b_cls) = env.get_object_class(&extras) else {
        return String::new();
    };
    let Some(get_cs) = env.get_method_id(
        &b_cls,
        c"getCharSequence",
        c"(Ljava/lang/String;)Ljava/lang/CharSequence;",
    ) else {
        return String::new();
    };
    let Some(key_j) = env.to_jstring("android.title") else {
        return String::new();
    };
    // SAFETY: `get_cs` takes `(String)CharSequence` on `android.os.Bundle`; `key_j` is a live `jstring`.
    let Some(cs) = (unsafe { env.call_object_method(&extras, get_cs, &[jvalue { l: key_j.obj() }]) })
    else {
        return String::new();
    };
    let Some(cs_cls) = env.get_object_class(&cs) else {
        return String::new();
    };
    let Some(to_str) = env.get_method_id(&cs_cls, c"toString", c"()Ljava/lang/String;") else {
        return String::new();
    };
    // SAFETY: `to_str` is zero-arg `Object.toString()String`.
    let Some(str_obj) = (unsafe { env.call_object_method(&cs, to_str, &[]) }) else {
        return String::new();
    };
    // SAFETY: `toString()` guarantees a `java.lang.String`.
    unsafe { env.read_jstring(&str_obj) }.unwrap_or_default()
}

fn read_notification_group<'a>(env: Env<'a>, notif: &LocalRef<'a>) -> Option<String> {
    let n_cls = env.get_object_class(notif)?;
    let get_group = env.get_method_id(&n_cls, c"getGroup", c"()Ljava/lang/String;")?;
    // SAFETY: `get_group` is zero-arg `Notification.getGroup()String`.
    let g_obj = unsafe { env.call_object_method(notif, get_group, &[]) }?;
    // SAFETY: `getGroup()` guarantees a `java.lang.String` when non-null.
    unsafe { env.read_jstring(&g_obj) }.filter(|s| !s.is_empty())
}

fn active_notifications<'a>(env: Env<'a>) -> Option<(LocalRef<'a>, LocalRef<'a>)> {
    let api = api_level(env)?;
    if !android_format::supports_active_notifications(api) {
        return None;
    }
    let ctx = promote_app_context(env)?;
    let nm = notification_manager(env, &ctx)?;
    let nm_cls = env.get_object_class(&nm)?;
    let get_active = env.get_method_id(
        &nm_cls,
        c"getActiveNotifications",
        c"()[Landroid/service/notification/StatusBarNotification;",
    )?;
    // SAFETY: gated on `api >= 23`; `get_active` returns `StatusBarNotification[]`.
    let arr = unsafe { env.call_object_method(&nm, get_active, &[]) }?;
    Some((nm, arr))
}

fn list_active_with_env(env: Env<'_>) -> Vec<DeliveredNotification> {
    let Some((_, arr)) = active_notifications(env) else {
        return Vec::new();
    };
    // SAFETY: `arr` came from `NotificationManager.getActiveNotifications()` (`StatusBarNotification[]`).
    let len = unsafe { env.get_array_length(&arr) }.unwrap_or(0);
    let mut out = Vec::with_capacity(len.max(0) as usize);
    for i in 0..len {
        // SAFETY: `arr` is `StatusBarNotification[]` and `0 <= i < len`.
        let Some(sbn) = (unsafe { env.get_object_array_element(&arr, i) }) else {
            continue;
        };
        let Some(sbn_cls) = env.get_object_class(&sbn) else {
            continue;
        };
        let tag = env
            .get_method_id(&sbn_cls, c"getTag", c"()Ljava/lang/String;")
            // SAFETY: `getTag` is zero-arg `String`-returning on `StatusBarNotification`.
            .and_then(|m| unsafe { env.call_object_method(&sbn, m, &[]) })
            // SAFETY: `getTag()` guarantees a `java.lang.String` when non-null.
            .and_then(|s| unsafe { env.read_jstring(&s) });
        let id = match tag {
            Some(t) if !t.is_empty() => t,
            _ => env
                .get_method_id(&sbn_cls, c"getId", c"()I")
                // SAFETY: `getId` is zero-arg `int`-returning on `StatusBarNotification`.
                .and_then(|m| unsafe { env.call_int_method(&sbn, m, &[]) })
                .map_or_else(String::new, |v| v.to_string()),
        };
        let notif = env
            .get_method_id(&sbn_cls, c"getNotification", c"()Landroid/app/Notification;")
            // SAFETY: `getNotification` is zero-arg `Notification`-returning on `StatusBarNotification`.
            .and_then(|m| unsafe { env.call_object_method(&sbn, m, &[]) });
        let (group, title) = match notif.as_ref() {
            Some(n) => (read_notification_group(env, n), read_notification_title(env, n)),
            None => (None, String::new()),
        };
        out.push(DeliveredNotification { id, group, title });
    }
    out
}

pub(super) fn delivered(cb: impl FnOnce(Vec<DeliveredNotification>) + Send + 'static) {
    let list = match resolve_vm() {
        Some(vm) => {
            // SAFETY: `vm` is live for the process lifetime.
            unsafe { with_env(vm, list_active_with_env) }.unwrap_or_default()
        }
        None => Vec::new(),
    };
    crate::caught("a delivered-notifications callback", (), || cb(list));
}

pub(super) fn remove_group(group: &str) {
    if group.is_empty() {
        return;
    }
    let Some(vm) = resolve_vm() else {
        return;
    };
    // SAFETY: `vm` is live for the process lifetime.
    unsafe {
        with_env_void(vm, |env| {
            let Some((nm, arr)) = active_notifications(env) else {
                return;
            };
            let Some(nm_cls) = env.get_object_class(&nm) else {
                return;
            };
            let Some(cancel_m) = env.get_method_id(&nm_cls, c"cancel", c"(Ljava/lang/String;I)V")
            else {
                return;
            };
            // SAFETY: `arr` is `StatusBarNotification[]`.
            let len = unsafe { env.get_array_length(&arr) }.unwrap_or(0);
            for i in 0..len {
                // SAFETY: `arr` is `StatusBarNotification[]` and `0 <= i < len`.
                let Some(sbn) = (unsafe { env.get_object_array_element(&arr, i) }) else {
                    continue;
                };
                let Some(sbn_cls) = env.get_object_class(&sbn) else {
                    continue;
                };
                let notif = env
                    .get_method_id(&sbn_cls, c"getNotification", c"()Landroid/app/Notification;")
                    // SAFETY: `getNotification` is zero-arg on `StatusBarNotification`.
                    .and_then(|m| unsafe { env.call_object_method(&sbn, m, &[]) });
                let matches_group = notif
                    .as_ref()
                    .and_then(|n| read_notification_group(env, n))
                    .as_deref()
                    == Some(group);
                if !matches_group {
                    continue;
                }
                let tag_obj = env
                    .get_method_id(&sbn_cls, c"getTag", c"()Ljava/lang/String;")
                    // SAFETY: `getTag` is zero-arg on `StatusBarNotification`.
                    .and_then(|m| unsafe { env.call_object_method(&sbn, m, &[]) });
                let Some(id_int) = env
                    .get_method_id(&sbn_cls, c"getId", c"()I")
                    // SAFETY: `getId` is zero-arg on `StatusBarNotification`.
                    .and_then(|m| unsafe { env.call_int_method(&sbn, m, &[]) })
                else {
                    continue;
                };
                let tag_raw = tag_obj.as_ref().map_or(ptr::null_mut(), LocalRef::obj);
                // SAFETY: `cancel_m` takes `(String, int)` on `NotificationManager`; null `String` tag is valid.
                unsafe {
                    env.call_void_method(
                        &nm,
                        cancel_m,
                        &[jvalue { l: tag_raw }, jvalue { i: id_int }],
                    );
                }
            }
        });
    }
}
