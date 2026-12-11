//! Android `NotificationChannel` registration (API 26+), `Notification.Builder` posting,
//! `PendingIntent` tap payload construction, and launch/new-intent extra extraction.

#![allow(unsafe_code)]

use std::ptr;
use std::sync::atomic::Ordering;

use super::jni::{Env, JNI_FALSE, JNI_TRUE, LocalRef, jint, jvalue};
use super::permissions::{notification_manager, probe_permission_with};
use super::{
    CHANNELS_DIRTY, EXTRA_NOTIFICATION_ACTION, EXTRA_NOTIFICATION_ID, EXTRA_NOTIFICATION_NONCE,
    EXTRA_NOTIFICATION_PAYLOAD, SMALL_ICON_OVERRIDE, TAP_NONCE_SEQ, app_name_slot,
    promote_app_context, promote_live_activity,
};
use crate::android_format::{self, IntentTapInput, NOTIFICATION_TAG_ID};
use crate::{Click, Notification};

pub(super) fn ensure_channels<'a>(env: Env<'a>, nm: &LocalRef<'a>, api: i32) {
    if !android_format::needs_notification_channel(api) {
        return;
    }
    if !CHANNELS_DIRTY.swap(false, Ordering::AcqRel) {
        return;
    }
    let app_name = app_name_slot()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let specs = android_format::default_channels(app_name.as_deref());
    let ok = (|| -> Option<()> {
        let ch_cls = env.find_class(c"android/app/NotificationChannel")?;
        let ctor = env.get_method_id(
            &ch_cls,
            c"<init>",
            c"(Ljava/lang/String;Ljava/lang/CharSequence;I)V",
        )?;
        let set_desc = env.get_method_id(&ch_cls, c"setDescription", c"(Ljava/lang/String;)V");
        let set_sound = env.get_method_id(
            &ch_cls,
            c"setSound",
            c"(Landroid/net/Uri;Landroid/media/AudioAttributes;)V",
        );
        let set_vib = env.get_method_id(&ch_cls, c"enableVibration", c"(Z)V");
        let set_badge = env.get_method_id(&ch_cls, c"setShowBadge", c"(Z)V");

        let nm_cls = env.get_object_class(nm)?;
        let create_m = env.get_method_id(
            &nm_cls,
            c"createNotificationChannel",
            c"(Landroid/app/NotificationChannel;)V",
        )?;

        for spec in &specs {
            let id_j = env.to_jstring(spec.id)?;
            let name_j = env.to_jstring(&spec.name)?;
            // SAFETY: gated on `api >= 26`; `ctor` matches `(String, CharSequence, int)` with
            // freshly created `jstring` instances (`String` implements `CharSequence`).
            let ch = unsafe {
                env.new_object(
                    &ch_cls,
                    ctor,
                    &[
                        jvalue { l: id_j.obj() },
                        jvalue { l: name_j.obj() },
                        jvalue {
                            i: spec.priority.importance(),
                        },
                    ],
                )
            }?;
            if let Some(m) = set_desc
                && let Some(desc_j) = env.to_jstring(spec.description)
            {
                // SAFETY: `m` is `NotificationChannel.setDescription(String)V` and `desc_j` is a live `jstring`.
                unsafe { env.call_void_method(&ch, m, &[jvalue { l: desc_j.obj() }]) };
            }
            if !spec.sound
                && let Some(m) = set_sound
            {
                // SAFETY: `m` is `NotificationChannel.setSound(Uri, AudioAttributes)V`; nulls are valid.
                unsafe {
                    env.call_void_method(
                        &ch,
                        m,
                        &[jvalue { l: ptr::null_mut() }, jvalue { l: ptr::null_mut() }],
                    )
                };
            }
            if let Some(m) = set_vib {
                let vib = if spec.vibration { JNI_TRUE } else { JNI_FALSE };
                // SAFETY: `m` is `NotificationChannel.enableVibration(Z)V`.
                unsafe { env.call_void_method(&ch, m, &[jvalue { z: vib }]) };
            }
            if let Some(m) = set_badge {
                let badge = if spec.show_badge { JNI_TRUE } else { JNI_FALSE };
                // SAFETY: `m` is `NotificationChannel.setShowBadge(Z)V`.
                unsafe { env.call_void_method(&ch, m, &[jvalue { z: badge }]) };
            }
            // SAFETY: `create_m` was resolved on `nm`'s runtime class accepting `NotificationChannel`.
            if !unsafe { env.call_void_method(nm, create_m, &[jvalue { l: ch.obj() }]) } {
                return None;
            }
        }
        Some(())
    })()
    .is_some();
    if !ok {
        CHANNELS_DIRTY.store(true, Ordering::Release);
    }
}

fn small_icon_res_id<'a>(env: Env<'a>, ctx: &LocalRef<'a>) -> i32 {
    let override_id = SMALL_ICON_OVERRIDE.load(Ordering::Acquire);
    if override_id > 0 {
        return override_id;
    }
    let app_icon = env
        .get_object_class(ctx)
        .and_then(|cls| {
            env.get_method_id(
                &cls,
                c"getApplicationInfo",
                c"()Landroid/content/pm/ApplicationInfo;",
            )
        })
        // SAFETY: `m` is a zero-arg object-returning method resolved on `ctx`'s runtime class.
        .and_then(|m| unsafe { env.call_object_method(ctx, m, &[]) })
        .and_then(|info| {
            let cls = env.get_object_class(&info)?;
            let field = env.get_field_id(&cls, c"icon", c"I")?;
            // SAFETY: `field` is an instance `I` field resolved on `info`'s runtime class.
            unsafe { env.get_int_field(&info, field) }
        })
        .unwrap_or(0);
    let sys_fallback = if app_icon > 0 {
        0
    } else {
        env.find_class(c"android/R$drawable")
            .and_then(|cls| {
                let field = env.get_static_field_id(&cls, c"sym_def_app_icon", c"I")?;
                // SAFETY: `field` is a static `I` field resolved on `android/R$drawable`.
                unsafe { env.get_static_int_field(&cls, field) }
            })
            .unwrap_or(0)
    };
    android_format::resolve_small_icon(override_id, app_icon, sys_fallback)
}

/// Builds the tap activation `PendingIntent` carrying length-prefixed notification extras.
///
/// # Safety
/// `ctx` must refer to a live `android.content.Context` instance.
unsafe fn build_tap_pending_intent<'a>(
    env: Env<'a>,
    ctx: &LocalRef<'a>,
    activity: Option<&LocalRef<'a>>,
    n: &Notification,
    api: i32,
) -> Option<LocalRef<'a>> {
    let intent_cls = env.find_class(c"android/content/Intent")?;
    let launch_intent = if let Some(act) = activity {
        let act_cls = env.get_object_class(act)?;
        let ctor = env.get_method_id(
            &intent_cls,
            c"<init>",
            c"(Landroid/content/Context;Ljava/lang/Class;)V",
        )?;
        // SAFETY: caller guarantees `ctx` is an `android.content.Context` and `act_cls` is a `Class`.
        unsafe {
            env.new_object(
                &intent_cls,
                ctor,
                &[
                    jvalue { l: ctx.obj() },
                    jvalue {
                        l: act_cls.as_raw(),
                    },
                ],
            )
        }
    } else {
        let ctx_cls = env.get_object_class(ctx)?;
        let get_pkg = env.get_method_id(&ctx_cls, c"getPackageName", c"()Ljava/lang/String;")?;
        // SAFETY: `get_pkg` is a zero-arg `String`-returning method resolved on `ctx`'s class.
        let pkg = unsafe { env.call_object_method(ctx, get_pkg, &[]) }?;
        let get_pm = env.get_method_id(
            &ctx_cls,
            c"getPackageManager",
            c"()Landroid/content/pm/PackageManager;",
        )?;
        // SAFETY: `get_pm` is a zero-arg `PackageManager`-returning method on `ctx`'s class.
        let pm = unsafe { env.call_object_method(ctx, get_pm, &[]) }?;
        let pm_cls = env.get_object_class(&pm)?;
        let get_launch = env.get_method_id(
            &pm_cls,
            c"getLaunchIntentForPackage",
            c"(Ljava/lang/String;)Landroid/content/Intent;",
        )?;
        // SAFETY: `get_launch` expects `String`; `pkg` came from `getPackageName()String`.
        unsafe { env.call_object_method(&pm, get_launch, &[jvalue { l: pkg.obj() }]) }
    }?;

    let add_flags = env.get_method_id(&intent_cls, c"addFlags", c"(I)Landroid/content/Intent;")?;
    let flags = android_format::tap_intent_flags(activity.is_some());
    // SAFETY: `launch_intent` is an `android.content.Intent` and `add_flags` takes `(I)`.
    drop(unsafe { env.call_object_method(&launch_intent, add_flags, &[jvalue { i: flags }]) });

    if android_format::supports_intent_identifier(api)
        && let Some(set_ident) = env.get_method_id(
            &intent_cls,
            c"setIdentifier",
            c"(Ljava/lang/String;)Landroid/content/Intent;",
        )
        && let Some(id_j) = env.to_jstring(&n.id)
    {
        // SAFETY: `set_ident` takes `(String)` on `Intent` and `id_j` is a live `jstring`.
        drop(unsafe {
            env.call_object_method(&launch_intent, set_ident, &[jvalue { l: id_j.obj() }])
        });
    }

    let put_extra = env.get_method_id(
        &intent_cls,
        c"putExtra",
        c"(Ljava/lang/String;Ljava/lang/String;)Landroid/content/Intent;",
    )?;
    let put_str = |key: &str, value: &str| {
        if let (Some(k), Some(v)) = (env.to_jstring(key), env.to_jstring(value)) {
            // SAFETY: `put_extra` takes `(String, String)` on `Intent`; `k` and `v` are live `jstring`s.
            drop(unsafe {
                env.call_object_method(
                    &launch_intent,
                    put_extra,
                    &[jvalue { l: k.obj() }, jvalue { l: v.obj() }],
                )
            });
        }
    };
    put_str(EXTRA_NOTIFICATION_ID, &n.id);
    if let Some(payload) = android_format::encode_payload(&n.id, &n.info) {
        put_str(EXTRA_NOTIFICATION_PAYLOAD, &payload);
    }
    let nonce = TAP_NONCE_SEQ.fetch_add(1, Ordering::Relaxed);
    put_str(EXTRA_NOTIFICATION_NONCE, &nonce.to_string());

    let pi_cls = env.find_class(c"android/app/PendingIntent")?;
    let get_act = env.get_static_method_id(
        &pi_cls,
        c"getActivity",
        c"(Landroid/content/Context;ILandroid/content/Intent;I)Landroid/app/PendingIntent;",
    )?;
    let req_code: jint = android_format::request_code_for_id(&n.id);
    let pi_flags: jint = android_format::pending_intent_flags(api);
    // SAFETY: caller guarantees `ctx` is a `Context`; `launch_intent` is an `Intent`; `req_code`
    // and `pi_flags` are `jint`.
    unsafe {
        env.call_static_object_method(
            &pi_cls,
            get_act,
            &[
                jvalue { l: ctx.obj() },
                jvalue { i: req_code },
                jvalue {
                    l: launch_intent.obj(),
                },
                jvalue { i: pi_flags },
            ],
        )
    }
}

pub(super) fn post_with_env(env: Env<'_>, n: &Notification) -> bool {
    let Some(ctx) = promote_app_context(env) else {
        return false;
    };
    let act = promote_live_activity(env);
    let Some(probe) = probe_permission_with(env, &ctx, act.as_ref()) else {
        return false;
    };
    if !android_format::resolve_permission(probe).is_allowed() {
        return false;
    }
    let api = probe.api_level;
    let Some(nm) = notification_manager(env, &ctx) else {
        return false;
    };
    ensure_channels(env, &nm, api);

    let Some(b_cls) = env.find_class(c"android/app/Notification$Builder") else {
        return false;
    };
    let builder = if android_format::needs_notification_channel(api) {
        let Some(ctor) = env.get_method_id(
            &b_cls,
            c"<init>",
            c"(Landroid/content/Context;Ljava/lang/String;)V",
        ) else {
            return false;
        };
        let Some(ch_j) = env.to_jstring(android_format::channel_id_for(n.sound, n.urgency)) else {
            return false;
        };
        // SAFETY: `ctx` is an `android.content.Context` from `promote_app_context`; `ch_j` is a `jstring`.
        unsafe {
            env.new_object(
                &b_cls,
                ctor,
                &[jvalue { l: ctx.obj() }, jvalue { l: ch_j.obj() }],
            )
        }
    } else {
        let Some(ctor) = env.get_method_id(&b_cls, c"<init>", c"(Landroid/content/Context;)V")
        else {
            return false;
        };
        // SAFETY: `ctx` is an `android.content.Context` from `promote_app_context`.
        unsafe { env.new_object(&b_cls, ctor, &[jvalue { l: ctx.obj() }]) }
    };
    let Some(builder) = builder else {
        return false;
    };

    if let Some(m) = env.get_method_id(
        &b_cls,
        c"setContentTitle",
        c"(Ljava/lang/CharSequence;)Landroid/app/Notification$Builder;",
    ) && let Some(title_j) = env.to_jstring(&n.title)
    {
        // SAFETY: `builder` is `Notification.Builder`; `String` implements `CharSequence`.
        drop(unsafe { env.call_object_method(&builder, m, &[jvalue { l: title_j.obj() }]) });
    }
    if !n.body.is_empty()
        && let Some(m) = env.get_method_id(
            &b_cls,
            c"setContentText",
            c"(Ljava/lang/CharSequence;)Landroid/app/Notification$Builder;",
        )
        && let Some(body_j) = env.to_jstring(&n.body)
    {
        // SAFETY: `builder` is `Notification.Builder`; `String` implements `CharSequence`.
        drop(unsafe { env.call_object_method(&builder, m, &[jvalue { l: body_j.obj() }]) });
    }
    let icon_id = small_icon_res_id(env, &ctx);
    let Some(set_icon) = env.get_method_id(
        &b_cls,
        c"setSmallIcon",
        c"(I)Landroid/app/Notification$Builder;",
    ) else {
        return false;
    };
    // SAFETY: `set_icon` takes `(I)` on `Notification.Builder`.
    drop(unsafe { env.call_object_method(&builder, set_icon, &[jvalue { i: icon_id }]) });

    if let Some(set_auto) = env.get_method_id(
        &b_cls,
        c"setAutoCancel",
        c"(Z)Landroid/app/Notification$Builder;",
    ) {
        // SAFETY: `set_auto` takes `(Z)` on `Notification.Builder`.
        drop(unsafe { env.call_object_method(&builder, set_auto, &[jvalue { z: JNI_TRUE }]) });
    }
    if let Some(group) = &n.group
        && android_format::supports_notification_groups(api)
        && let Some(set_group) = env.get_method_id(
            &b_cls,
            c"setGroup",
            c"(Ljava/lang/String;)Landroid/app/Notification$Builder;",
        )
        && let Some(group_j) = env.to_jstring(group)
    {
        // SAFETY: `set_group` takes `(String)` on `Notification.Builder`; `group_j` is a live `jstring`.
        drop(unsafe { env.call_object_method(&builder, set_group, &[jvalue { l: group_j.obj() }]) });
    }
    if !android_format::needs_notification_channel(api) {
        let prio = android_format::ChannelPriority::from_sound_and_urgency(n.sound, n.urgency)
            .legacy_priority();
        if let Some(set_prio) = env.get_method_id(
            &b_cls,
            c"setPriority",
            c"(I)Landroid/app/Notification$Builder;",
        ) {
            // SAFETY: `set_prio` takes `(I)` on `Notification.Builder`.
            drop(unsafe { env.call_object_method(&builder, set_prio, &[jvalue { i: prio }]) });
        }
        let defs = android_format::legacy_defaults_for(n.sound, n.urgency);
        if let Some(set_def) = env.get_method_id(
            &b_cls,
            c"setDefaults",
            c"(I)Landroid/app/Notification$Builder;",
        ) {
            // SAFETY: `set_def` takes `(I)` on `Notification.Builder`.
            drop(unsafe { env.call_object_method(&builder, set_def, &[jvalue { i: defs }]) });
        }
        if defs == android_format::DEFAULT_NONE
            && let Some(set_snd) = env.get_method_id(
                &b_cls,
                c"setSound",
                c"(Landroid/net/Uri;)Landroid/app/Notification$Builder;",
            )
        {
            // SAFETY: `set_snd` takes `(Uri)` on `Notification.Builder`; null clears sound.
            drop(unsafe {
                env.call_object_method(&builder, set_snd, &[jvalue { l: ptr::null_mut() }])
            });
        }
    }
    // SAFETY: `ctx` is an `android.content.Context` from `promote_app_context`.
    if let Some(pi) = unsafe { build_tap_pending_intent(env, &ctx, act.as_ref(), n, api) }
        && let Some(set_ci) = env.get_method_id(
            &b_cls,
            c"setContentIntent",
            c"(Landroid/app/PendingIntent;)Landroid/app/Notification$Builder;",
        )
    {
        // SAFETY: `set_ci` takes `(PendingIntent)` and `pi` came from `PendingIntent.getActivity`.
        drop(unsafe { env.call_object_method(&builder, set_ci, &[jvalue { l: pi.obj() }]) });
    }

    super::media::apply_images_and_timeout(env, &b_cls, &builder, n, api);

    let Some(build_m) = env.get_method_id(&b_cls, c"build", c"()Landroid/app/Notification;") else {
        return false;
    };
    // SAFETY: `build_m` is zero-arg `Notification.Builder.build()Notification`.
    let Some(notif) = (unsafe { env.call_object_method(&builder, build_m, &[]) }) else {
        return false;
    };
    let Some(nm_cls) = env.get_object_class(&nm) else {
        return false;
    };
    let Some(notify_m) = env.get_method_id(
        &nm_cls,
        c"notify",
        c"(Ljava/lang/String;ILandroid/app/Notification;)V",
    ) else {
        return false;
    };
    let Some(jtag) = env.to_jstring(&n.id) else {
        return false;
    };
    // SAFETY: `notify_m` was resolved on `nm`'s runtime class taking `(String, int, Notification)`,
    // matching `jtag`, `NOTIFICATION_TAG_ID`, and `notif`.
    unsafe {
        env.call_void_method(
            &nm,
            notify_m,
            &[
                jvalue { l: jtag.obj() },
                jvalue {
                    i: NOTIFICATION_TAG_ID,
                },
                jvalue { l: notif.obj() },
            ],
        )
    }
}

pub(super) fn read_activity_launch_intent<'a>(
    env: Env<'a>,
    activity: &LocalRef<'a>,
) -> Option<(Click, Option<String>)> {
    let act_cls = env.get_object_class(activity)?;
    let get_intent = env.get_method_id(&act_cls, c"getIntent", c"()Landroid/content/Intent;")?;
    // SAFETY: `get_intent` is a zero-arg `Intent`-returning method on `activity`'s runtime class.
    let intent = unsafe { env.call_object_method(activity, get_intent, &[]) }?;
    read_and_consume_intent(env, &intent, false)
}

pub(super) fn read_and_consume_intent<'a>(
    env: Env<'a>,
    intent: &LocalRef<'a>,
    recreated: bool,
) -> Option<(Click, Option<String>)> {
    let cls = env.get_object_class(intent)?;
    let flags = env
        .get_method_id(&cls, c"getFlags", c"()I")
        // SAFETY: `m` is a zero-arg `I`-returning method resolved on `intent`'s runtime class.
        .and_then(|m| unsafe { env.call_int_method(intent, m, &[]) })
        .unwrap_or(0) as u32;
    let get_extra = env.get_method_id(
        &cls,
        c"getStringExtra",
        c"(Ljava/lang/String;)Ljava/lang/String;",
    )?;
    let read_extra = |key: &str| -> Option<String> {
        let k = env.to_jstring(key)?;
        // SAFETY: `get_extra` was resolved on `intent`'s runtime class taking `(String)String`.
        let v = unsafe { env.call_object_method(intent, get_extra, &[jvalue { l: k.obj() }]) }?;
        // SAFETY: `get_extra`'s descriptor guarantees any non-null return is a `java.lang.String`.
        unsafe { env.read_jstring(&v) }
    };
    let payload = read_extra(EXTRA_NOTIFICATION_PAYLOAD);
    let fallback_id = read_extra(EXTRA_NOTIFICATION_ID);
    if payload.is_none() && fallback_id.is_none() {
        return None;
    }
    let action = read_extra(EXTRA_NOTIFICATION_ACTION);
    let nonce = read_extra(EXTRA_NOTIFICATION_NONCE);

    // Strip our extras even if filtered out (e.g. Recents) so stale intents aren't re-parsed.
    if let Some(rm) = env.get_method_id(&cls, c"removeExtra", c"(Ljava/lang/String;)V") {
        for key in [
            EXTRA_NOTIFICATION_PAYLOAD,
            EXTRA_NOTIFICATION_ID,
            EXTRA_NOTIFICATION_ACTION,
            EXTRA_NOTIFICATION_NONCE,
        ] {
            if let Some(k) = env.to_jstring(key) {
                // SAFETY: `rm` was resolved on `intent`'s runtime class taking `(String)V`.
                unsafe { env.call_void_method(intent, rm, &[jvalue { l: k.obj() }]) };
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
