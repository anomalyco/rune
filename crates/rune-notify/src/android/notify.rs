//! Android `NotificationChannel` registration (API 26+), `Notification.Builder` posting,
//! `PendingIntent` tap payload construction, and launch/new-intent extra extraction.

#![allow(unsafe_code)]

use std::ptr;
use std::sync::atomic::Ordering;

use super::jni::{
    JNI_FALSE, JNI_TRUE, JNIEnv, LocalRef, call_int_method, call_object_method,
    call_static_object_method, call_void_method, find_class, from_jstring, get_field_id,
    get_int_field, get_method_id, get_object_class, get_static_field_id, get_static_int_field,
    get_static_method_id, jint, jobject, jvalue, new_object, to_jstring,
};
use super::permissions::{notification_manager, probe_permission_with};
use super::{
    CHANNELS_DIRTY, EXTRA_NOTIFICATION_ACTION, EXTRA_NOTIFICATION_ID, EXTRA_NOTIFICATION_NONCE,
    EXTRA_NOTIFICATION_PAYLOAD, SMALL_ICON_OVERRIDE, TAP_NONCE_SEQ, app_name_slot,
    promote_app_context, promote_live_activity,
};
use crate::android_format::{self, IntentTapInput, NOTIFICATION_TAG_ID};
use crate::{Click, Notification};
pub(super) unsafe fn ensure_channels(env: *mut JNIEnv, nm: jobject, api: i32) {
    if !android_format::needs_notification_channel(api) {
        return;
    }
    if !CHANNELS_DIRTY.swap(false, Ordering::AcqRel) {
        return;
    }
    let app_name = app_name_slot().lock().unwrap_or_else(|e| e.into_inner()).clone();
    let specs = android_format::default_channels(app_name.as_deref());
    // SAFETY: gated on `api >= 26`, where `NotificationChannel` and `createNotificationChannel` exist.
    let ok = unsafe {
        (|| -> Option<()> {
            let ch_cls = find_class(env, c"android/app/NotificationChannel")?;
            let ctor = get_method_id(
                env,
                ch_cls.obj(),
                c"<init>",
                c"(Ljava/lang/String;Ljava/lang/CharSequence;I)V",
            )?;
            let set_desc =
                get_method_id(env, ch_cls.obj(), c"setDescription", c"(Ljava/lang/String;)V");
            let set_sound = get_method_id(
                env,
                ch_cls.obj(),
                c"setSound",
                c"(Landroid/net/Uri;Landroid/media/AudioAttributes;)V",
            );
            let set_vib = get_method_id(env, ch_cls.obj(), c"enableVibration", c"(Z)V");
            let set_badge = get_method_id(env, ch_cls.obj(), c"setShowBadge", c"(Z)V");

            let nm_cls = get_object_class(env, nm)?;
            let create_m = get_method_id(
                env,
                nm_cls.obj(),
                c"createNotificationChannel",
                c"(Landroid/app/NotificationChannel;)V",
            )?;

            for spec in &specs {
                let id_j = to_jstring(env, spec.id)?;
                let name_j = to_jstring(env, &spec.name)?;
                let ch = new_object(
                    env,
                    ch_cls.obj(),
                    ctor,
                    &[
                        jvalue { l: id_j.obj() },
                        jvalue { l: name_j.obj() },
                        jvalue { i: spec.priority.importance() },
                    ],
                )?;
                if let Some(m) = set_desc
                    && let Some(desc_j) = to_jstring(env, spec.description)
                {
                    call_void_method(env, ch.obj(), m, &[jvalue { l: desc_j.obj() }]);
                }
                if !spec.sound
                    && let Some(m) = set_sound
                {
                    call_void_method(
                        env,
                        ch.obj(),
                        m,
                        &[jvalue { l: ptr::null_mut() }, jvalue { l: ptr::null_mut() }],
                    );
                }
                if let Some(m) = set_vib {
                    let vib = if spec.vibration { JNI_TRUE } else { JNI_FALSE };
                    call_void_method(env, ch.obj(), m, &[jvalue { z: vib }]);
                }
                if let Some(m) = set_badge {
                    let badge = if spec.show_badge { JNI_TRUE } else { JNI_FALSE };
                    call_void_method(env, ch.obj(), m, &[jvalue { z: badge }]);
                }
                if !call_void_method(env, nm, create_m, &[jvalue { l: ch.obj() }]) {
                    return None;
                }
            }
            Some(())
        })()
        .is_some()
    };
    if !ok {
        CHANNELS_DIRTY.store(true, Ordering::Release);
    }
}

unsafe fn small_icon_res_id(env: *mut JNIEnv, ctx: jobject) -> i32 {
    let override_id = SMALL_ICON_OVERRIDE.load(Ordering::Acquire);
    if override_id > 0 {
        return override_id;
    }
    // SAFETY: `Context.getApplicationInfo().icon` and `android.R.drawable.sym_def_app_icon` exist since API 1.
    unsafe {
        let app_icon = get_object_class(env, ctx)
            .and_then(|cls| {
                get_method_id(
                    env,
                    cls.obj(),
                    c"getApplicationInfo",
                    c"()Landroid/content/pm/ApplicationInfo;",
                )
            })
            .and_then(|m| call_object_method(env, ctx, m, &[]))
            .and_then(|info| {
                let cls = get_object_class(env, info.obj())?;
                let field = get_field_id(env, cls.obj(), c"icon", c"I")?;
                get_int_field(env, info.obj(), field)
            })
            .unwrap_or(0);
        let sys_fallback = if app_icon > 0 {
            0
        } else {
            find_class(env, c"android/R$drawable")
                .and_then(|cls| {
                    let field = get_static_field_id(env, cls.obj(), c"sym_def_app_icon", c"I")?;
                    get_static_int_field(env, cls.obj(), field)
                })
                .unwrap_or(0)
        };
        android_format::resolve_small_icon(override_id, app_icon, sys_fallback)
    }
}

unsafe fn build_tap_pending_intent(
    env: *mut JNIEnv,
    ctx: jobject,
    activity: Option<jobject>,
    n: &Notification,
    api: i32,
) -> Option<LocalRef> {
    // SAFETY: `env`, `ctx`, and optional `activity` are valid live JNI references.
    unsafe {
        let intent_cls = find_class(env, c"android/content/Intent")?;
        let launch_intent = if let Some(act) = activity {
            let act_cls = get_object_class(env, act)?;
            let ctor = get_method_id(
                env,
                intent_cls.obj(),
                c"<init>",
                c"(Landroid/content/Context;Ljava/lang/Class;)V",
            )?;
            new_object(
                env,
                intent_cls.obj(),
                ctor,
                &[jvalue { l: ctx }, jvalue { l: act_cls.obj() }],
            )
        } else {
            let ctx_cls = get_object_class(env, ctx)?;
            let get_pkg = get_method_id(env, ctx_cls.obj(), c"getPackageName", c"()Ljava/lang/String;")?;
            let pkg = call_object_method(env, ctx, get_pkg, &[])?;
            let get_pm = get_method_id(
                env,
                ctx_cls.obj(),
                c"getPackageManager",
                c"()Landroid/content/pm/PackageManager;",
            )?;
            let pm = call_object_method(env, ctx, get_pm, &[])?;
            let pm_cls = get_object_class(env, pm.obj())?;
            let get_launch = get_method_id(
                env,
                pm_cls.obj(),
                c"getLaunchIntentForPackage",
                c"(Ljava/lang/String;)Landroid/content/Intent;",
            )?;
            call_object_method(env, pm.obj(), get_launch, &[jvalue { l: pkg.obj() }])
        }?;

        let add_flags =
            get_method_id(env, intent_cls.obj(), c"addFlags", c"(I)Landroid/content/Intent;")?;
        let flags = android_format::tap_intent_flags(activity.is_some());
        drop(call_object_method(env, launch_intent.obj(), add_flags, &[jvalue { i: flags }]));

        if android_format::supports_intent_identifier(api)
            && let Some(set_ident) = get_method_id(
                env,
                intent_cls.obj(),
                c"setIdentifier",
                c"(Ljava/lang/String;)Landroid/content/Intent;",
            )
            && let Some(id_j) = to_jstring(env, &n.id)
        {
            drop(call_object_method(
                env,
                launch_intent.obj(),
                set_ident,
                &[jvalue { l: id_j.obj() }],
            ));
        }

        let put_extra = get_method_id(
            env,
            intent_cls.obj(),
            c"putExtra",
            c"(Ljava/lang/String;Ljava/lang/String;)Landroid/content/Intent;",
        )?;
        let put_str = |key: &str, value: &str| {
            if let (Some(k), Some(v)) = (to_jstring(env, key), to_jstring(env, value)) {
                drop(call_object_method(
                    env,
                    launch_intent.obj(),
                    put_extra,
                    &[jvalue { l: k.obj() }, jvalue { l: v.obj() }],
                ));
            }
        };
        put_str(EXTRA_NOTIFICATION_ID, &n.id);
        if let Some(payload) = android_format::encode_payload(&n.id, &n.info) {
            put_str(EXTRA_NOTIFICATION_PAYLOAD, &payload);
        }
        let nonce = TAP_NONCE_SEQ.fetch_add(1, Ordering::Relaxed);
        put_str(EXTRA_NOTIFICATION_NONCE, &nonce.to_string());

        let pi_cls = find_class(env, c"android/app/PendingIntent")?;
        let get_act = get_static_method_id(
            env,
            pi_cls.obj(),
            c"getActivity",
            c"(Landroid/content/Context;ILandroid/content/Intent;I)Landroid/app/PendingIntent;",
        )?;
        let req_code: jint = android_format::request_code_for_id(&n.id);
        let pi_flags: jint = android_format::pending_intent_flags(api);
        call_static_object_method(
            env,
            pi_cls.obj(),
            get_act,
            &[
                jvalue { l: ctx },
                jvalue { i: req_code },
                jvalue { l: launch_intent.obj() },
                jvalue { i: pi_flags },
            ],
        )
    }
}

pub(super) unsafe fn post_with_env(env: *mut JNIEnv, n: &Notification) -> bool {
    // SAFETY: `env` is attached on this thread; every JNI lookup and call clears exceptions.
    unsafe {
        let Some(ctx) = promote_app_context(env) else {
            return false;
        };
        let act = promote_live_activity(env);
        let Some(probe) = probe_permission_with(env, ctx.obj(), act.as_ref().map(LocalRef::obj))
        else {
            return false;
        };
        if !android_format::resolve_permission(probe).is_allowed() {
            return false;
        }
        let api = probe.api_level;
        let Some(nm) = notification_manager(env, ctx.obj()) else {
            return false;
        };
        ensure_channels(env, nm.obj(), api);

        let Some(b_cls) = find_class(env, c"android/app/Notification$Builder") else {
            return false;
        };
        let builder = if android_format::needs_notification_channel(api) {
            let Some(ctor) = get_method_id(
                env,
                b_cls.obj(),
                c"<init>",
                c"(Landroid/content/Context;Ljava/lang/String;)V",
            ) else {
                return false;
            };
            let Some(ch_j) = to_jstring(env, android_format::default_channel_id(n.sound)) else {
                return false;
            };
            new_object(env, b_cls.obj(), ctor, &[jvalue { l: ctx.obj() }, jvalue { l: ch_j.obj() }])
        } else {
            let Some(ctor) =
                get_method_id(env, b_cls.obj(), c"<init>", c"(Landroid/content/Context;)V")
            else {
                return false;
            };
            new_object(env, b_cls.obj(), ctor, &[jvalue { l: ctx.obj() }])
        };
        let Some(builder) = builder else {
            return false;
        };

        if let Some(m) = get_method_id(
            env,
            b_cls.obj(),
            c"setContentTitle",
            c"(Ljava/lang/CharSequence;)Landroid/app/Notification$Builder;",
        ) && let Some(title_j) = to_jstring(env, &n.title)
        {
            drop(call_object_method(env, builder.obj(), m, &[jvalue { l: title_j.obj() }]));
        }
        if !n.body.is_empty()
            && let Some(m) = get_method_id(
                env,
                b_cls.obj(),
                c"setContentText",
                c"(Ljava/lang/CharSequence;)Landroid/app/Notification$Builder;",
            )
            && let Some(body_j) = to_jstring(env, &n.body)
        {
            drop(call_object_method(env, builder.obj(), m, &[jvalue { l: body_j.obj() }]));
        }
        let icon_id = small_icon_res_id(env, ctx.obj());
        let Some(set_icon) = get_method_id(
            env,
            b_cls.obj(),
            c"setSmallIcon",
            c"(I)Landroid/app/Notification$Builder;",
        ) else {
            return false;
        };
        drop(call_object_method(env, builder.obj(), set_icon, &[jvalue { i: icon_id }]));

        if let Some(set_auto) = get_method_id(
            env,
            b_cls.obj(),
            c"setAutoCancel",
            c"(Z)Landroid/app/Notification$Builder;",
        ) {
            drop(call_object_method(env, builder.obj(), set_auto, &[jvalue { z: JNI_TRUE }]));
        }
        if !android_format::needs_notification_channel(api) {
            let prio = android_format::ChannelPriority::from_sound(n.sound).legacy_priority();
            if let Some(set_prio) = get_method_id(
                env,
                b_cls.obj(),
                c"setPriority",
                c"(I)Landroid/app/Notification$Builder;",
            ) {
                drop(call_object_method(env, builder.obj(), set_prio, &[jvalue { i: prio }]));
            }
            if let Some(set_def) = get_method_id(
                env,
                b_cls.obj(),
                c"setDefaults",
                c"(I)Landroid/app/Notification$Builder;",
            ) {
                let defs = android_format::legacy_defaults(n.sound);
                drop(call_object_method(env, builder.obj(), set_def, &[jvalue { i: defs }]));
            }
            if !n.sound
                && let Some(set_snd) = get_method_id(
                    env,
                    b_cls.obj(),
                    c"setSound",
                    c"(Landroid/net/Uri;)Landroid/app/Notification$Builder;",
                )
            {
                drop(call_object_method(
                    env,
                    builder.obj(),
                    set_snd,
                    &[jvalue { l: ptr::null_mut() }],
                ));
            }
        }
        if let Some(pi) =
            build_tap_pending_intent(env, ctx.obj(), act.as_ref().map(LocalRef::obj), n, api)
            && let Some(set_ci) = get_method_id(
                env,
                b_cls.obj(),
                c"setContentIntent",
                c"(Landroid/app/PendingIntent;)Landroid/app/Notification$Builder;",
            )
        {
            drop(call_object_method(env, builder.obj(), set_ci, &[jvalue { l: pi.obj() }]));
        }

        let Some(build_m) =
            get_method_id(env, b_cls.obj(), c"build", c"()Landroid/app/Notification;")
        else {
            return false;
        };
        let Some(notif) = call_object_method(env, builder.obj(), build_m, &[]) else {
            return false;
        };
        let Some(nm_cls) = get_object_class(env, nm.obj()) else {
            return false;
        };
        let Some(notify_m) = get_method_id(
            env,
            nm_cls.obj(),
            c"notify",
            c"(Ljava/lang/String;ILandroid/app/Notification;)V",
        ) else {
            return false;
        };
        let Some(jtag) = to_jstring(env, &n.id) else {
            return false;
        };
        call_void_method(
            env,
            nm.obj(),
            notify_m,
            &[jvalue { l: jtag.obj() }, jvalue { i: NOTIFICATION_TAG_ID }, jvalue { l: notif.obj() }],
        )
    }
}

pub(super) unsafe fn read_activity_launch_intent(
    env: *mut JNIEnv,
    activity: jobject,
) -> Option<(Click, Option<String>)> {
    // SAFETY: `activity` is a live `android.app.Activity` reference.
    unsafe {
        let act_cls = get_object_class(env, activity)?;
        let get_intent =
            get_method_id(env, act_cls.obj(), c"getIntent", c"()Landroid/content/Intent;")?;
        let intent = call_object_method(env, activity, get_intent, &[])?;
        read_and_consume_intent(env, intent.obj(), false)
    }
}

pub(super) unsafe fn read_and_consume_intent(
    env: *mut JNIEnv,
    intent: jobject,
    recreated: bool,
) -> Option<(Click, Option<String>)> {
    if intent.is_null() {
        return None;
    }
    // SAFETY: `intent` is a live `android.content.Intent` reference.
    unsafe {
        let cls = get_object_class(env, intent)?;
        let flags = get_method_id(env, cls.obj(), c"getFlags", c"()I")
            .and_then(|m| call_int_method(env, intent, m, &[]))
            .unwrap_or(0) as u32;
        let get_extra = get_method_id(
            env,
            cls.obj(),
            c"getStringExtra",
            c"(Ljava/lang/String;)Ljava/lang/String;",
        )?;
        let read_extra = |key: &str| -> Option<String> {
            let k = to_jstring(env, key)?;
            let v = call_object_method(env, intent, get_extra, &[jvalue { l: k.obj() }])?;
            from_jstring(env, v.obj())
        };
        let payload = read_extra(EXTRA_NOTIFICATION_PAYLOAD);
        let fallback_id = read_extra(EXTRA_NOTIFICATION_ID);
        if payload.is_none() && fallback_id.is_none() {
            return None;
        }
        let action = read_extra(EXTRA_NOTIFICATION_ACTION);
        let nonce = read_extra(EXTRA_NOTIFICATION_NONCE);

        // Strip our extras even if filtered out (e.g. Recents) so stale intents aren't re-parsed.
        if let Some(rm) = get_method_id(env, cls.obj(), c"removeExtra", c"(Ljava/lang/String;)V") {
            for key in [
                EXTRA_NOTIFICATION_PAYLOAD,
                EXTRA_NOTIFICATION_ID,
                EXTRA_NOTIFICATION_ACTION,
                EXTRA_NOTIFICATION_NONCE,
            ] {
                if let Some(k) = to_jstring(env, key) {
                    call_void_method(env, intent, rm, &[jvalue { l: k.obj() }]);
                }
            }
        }

        android_format::extract_tap(IntentTapInput {
            recreated,
            flags,
            payload: payload.as_deref(),
            fallback_id: fallback_id.as_deref(),
            action: action.as_deref(),
            nonce: nonce.as_deref(),
        })
    }
}