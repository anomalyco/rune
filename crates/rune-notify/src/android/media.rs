//! Android notification image decoding (`BitmapFactory.decodeByteArray` -> `setLargeIcon` /
//! `Notification.BigPictureStyle`) and API 26+ `setTimeoutAfter` expiry wiring.

#![allow(unsafe_code)]

use super::jni::{Env, LocalClass, LocalRef, jint, jvalue};
use crate::android_format;
use crate::{Notification, NotificationImage};

fn decode_bitmap<'a>(env: Env<'a>, img: &NotificationImage) -> Option<LocalRef<'a>> {
    let (fmt, bytes) = crate::image::read_validated_bytes(img)?;
    // Reject compressed decompression bombs in Rust before allocating JNI memory or touching
    // `BitmapFactory`.
    crate::image::validate_encoded_dimensions(fmt, &bytes)?;
    let len = jint::try_from(bytes.len()).ok()?;
    let arr = env.new_byte_array(&bytes)?;
    let bf_cls = env.find_class(c"android/graphics/BitmapFactory")?;
    let opts_cls = env.find_class(c"android/graphics/BitmapFactory$Options")?;
    let opts_ctor = env.get_method_id(&opts_cls, c"<init>", c"()V")?;
    // SAFETY: `opts_ctor` is the zero-arg constructor of `BitmapFactory.Options`.
    let opts = unsafe { env.new_object(&opts_cls, opts_ctor, &[]) }?;
    let in_just_bounds = env.get_field_id(&opts_cls, c"inJustDecodeBounds", c"Z")?;
    let out_width_field = env.get_field_id(&opts_cls, c"outWidth", c"I")?;
    let out_height_field = env.get_field_id(&opts_cls, c"outHeight", c"I")?;
    let decode_opts = env.get_static_method_id(
        &bf_cls,
        c"decodeByteArray",
        c"([BIILandroid/graphics/BitmapFactory$Options;)Landroid/graphics/Bitmap;",
    )?;
    // Defense in depth: probe decoded bounds via `inJustDecodeBounds = true` before pixel decode.
    // SAFETY: `in_just_bounds` is a `Z` field on `BitmapFactory.Options`.
    if !unsafe { env.set_boolean_field(&opts, in_just_bounds, true) } {
        return None;
    }
    // SAFETY: `decode_opts` is `BitmapFactory.decodeByteArray(byte[], int, int, Options)Bitmap`;
    // `arr` is a live `jbyteArray` of length `len` and `opts` is a live `BitmapFactory.Options`.
    drop(unsafe {
        env.call_static_object_method(
            &bf_cls,
            decode_opts,
            &[
                jvalue { l: arr.obj() },
                jvalue { i: 0 },
                jvalue { i: len },
                jvalue { l: opts.obj() },
            ],
        )
    });
    // SAFETY: `out_width_field` is an `I` field on `BitmapFactory.Options`.
    let out_width = unsafe { env.get_int_field(&opts, out_width_field) }?;
    // SAFETY: `out_height_field` is an `I` field on `BitmapFactory.Options`.
    let out_height = unsafe { env.get_int_field(&opts, out_height_field) }?;
    if !android_format::bitmap_bounds_within_limit(out_width, out_height) {
        return None;
    }
    // SAFETY: `in_just_bounds` is a `Z` field on `BitmapFactory.Options`.
    if !unsafe { env.set_boolean_field(&opts, in_just_bounds, false) } {
        return None;
    }
    // SAFETY: `decode_opts` is `BitmapFactory.decodeByteArray(byte[], int, int, Options)Bitmap`;
    // `arr` is a live `jbyteArray` of length `len` and `opts` has verified pixel bounds.
    unsafe {
        env.call_static_object_method(
            &bf_cls,
            decode_opts,
            &[
                jvalue { l: arr.obj() },
                jvalue { i: 0 },
                jvalue { i: len },
                jvalue { l: opts.obj() },
            ],
        )
    }
}

/// Applies optional avatar (`setLargeIcon`), inline image (`BigPictureStyle`), and API 26+
/// auto-cancel timeout (`setTimeoutAfter`) to `builder`.
pub(super) fn apply_images_and_timeout<'a>(
    env: Env<'a>,
    b_cls: &LocalClass<'a>,
    builder: &LocalRef<'a>,
    n: &Notification,
    api: i32,
) {
    if let Some(avatar) = &n.avatar
        && let Some(bmp) = decode_bitmap(env, avatar)
        && let Some(set_large) = env.get_method_id(
            b_cls,
            c"setLargeIcon",
            c"(Landroid/graphics/Bitmap;)Landroid/app/Notification$Builder;",
        )
    {
        // SAFETY: `set_large` takes `(Bitmap)` on `Notification.Builder` and `bmp` came from
        // `BitmapFactory.decodeByteArray`.
        drop(unsafe { env.call_object_method(builder, set_large, &[jvalue { l: bmp.obj() }]) });
    }

    if let Some(image) = &n.image
        && let Some(bmp) = decode_bitmap(env, image)
        && let Some(style_cls) = env.find_class(c"android/app/Notification$BigPictureStyle")
        && let Some(ctor) = env.get_method_id(&style_cls, c"<init>", c"()V")
        // SAFETY: `ctor` is the zero-arg constructor of `Notification.BigPictureStyle`.
        && let Some(style) = (unsafe { env.new_object(&style_cls, ctor, &[]) })
        && let Some(big_pic) = env.get_method_id(
            &style_cls,
            c"bigPicture",
            c"(Landroid/graphics/Bitmap;)Landroid/app/Notification$BigPictureStyle;",
        )
    {
        // SAFETY: `big_pic` takes `(Bitmap)` on `Notification.BigPictureStyle`.
        drop(unsafe { env.call_object_method(&style, big_pic, &[jvalue { l: bmp.obj() }]) });
        if !n.body.is_empty()
            && let Some(set_summary) = env.get_method_id(
                &style_cls,
                c"setSummaryText",
                c"(Ljava/lang/CharSequence;)Landroid/app/Notification$BigPictureStyle;",
            )
            && let Some(body_j) = env.to_jstring(&n.body)
        {
            // SAFETY: `set_summary` takes `(CharSequence)` on `BigPictureStyle`; `String` implements it.
            drop(unsafe {
                env.call_object_method(&style, set_summary, &[jvalue { l: body_j.obj() }])
            });
        }
        if let Some(set_style) = env.get_method_id(
            b_cls,
            c"setStyle",
            c"(Landroid/app/Notification$Style;)Landroid/app/Notification$Builder;",
        ) {
            // SAFETY: `BigPictureStyle` subclasses `Notification.Style`, matching `setStyle`.
            drop(unsafe {
                env.call_object_method(builder, set_style, &[jvalue { l: style.obj() }])
            });
        }
    }

    if android_format::supports_timeout_after(api)
        && let Some(ms) = android_format::timeout_after_ms(n.expires_after)
        && let Some(set_timeout) = env.get_method_id(
            b_cls,
            c"setTimeoutAfter",
            c"(J)Landroid/app/Notification$Builder;",
        )
    {
        // SAFETY: gated on `api >= 26`; `set_timeout` takes `(J)` (`jlong`) on `Notification.Builder`.
        drop(unsafe { env.call_object_method(builder, set_timeout, &[jvalue { j: ms }]) });
    }
}