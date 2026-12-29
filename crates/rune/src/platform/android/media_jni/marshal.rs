//! JNI array, frame-packet, status, and exception marshalling helpers for `media_jni`.

#![allow(unsafe_code)]

use std::ptr;

use rune_core::android_ffi::{
    JNI_FALSE, JNIEnv, jbyte, jbyteArray, jclass, jlong, jlongArray, jobject, jobjectArray, jsize,
};
use rune_media_av::video::android_bridge::{
    AndroidActiveAudioTrack, AndroidAudioFocusState, AndroidAudioTrack, AndroidDecodedFrame,
    AndroidFramePixels, AndroidSessionStatus, STATUS_FLAG_BUFFERING, check_plane_bounds,
    color_info_from_media_format, validate_frame_dimensions,
};

use super::super::bridge::{LocalRef, from_jstring, jni_clear_exception, to_jstring_ref};

const FLAG_READY: i64 = 1 << 0;
const FLAG_ENDED: i64 = 1 << 1;
const FLAG_SEEKING: i64 = 1 << 2;
const FLAG_HAS_AUDIO: i64 = 1 << 3;
const FLAG_HAS_ERROR: i64 = 1 << 4;

const MAX_JNI_FRAME_BYTES: usize = 64 * 1024 * 1024;

pub(super) unsafe fn to_string_array(
    env: *mut JNIEnv,
    string_cls: jclass,
    headers: &[(String, String)],
    keys: bool,
) -> Result<LocalRef, String> {
    let len = jsize::try_from(headers.len())
        .map_err(|_| "too many HTTP headers for JNI array".to_owned())?;
    // SAFETY: `env` and `string_cls` are valid JNI handles; each element is a freshly created local
    // `jstring` owned by a `LocalRef` guard.
    unsafe {
        let new_arr = (**env)
            .NewObjectArray
            .ok_or_else(|| "JNI NewObjectArray unavailable".to_owned())?;
        let set_elem = (**env)
            .SetObjectArrayElement
            .ok_or_else(|| "JNI SetObjectArrayElement unavailable".to_owned())?;
        let arr = LocalRef::adopt(env, new_arr(env, len, string_cls, ptr::null_mut()));
        if jni_clear_exception(env) || arr.obj().is_null() {
            return Err("failed to allocate JNI String[] for headers".into());
        }
        for (i, (k, v)) in headers.iter().enumerate() {
            let text = if keys { k.as_str() } else { v.as_str() };
            let elem = to_jstring_ref(env, text)
                .ok_or_else(|| "failed to allocate JNI header string".to_owned())?;
            set_elem(env, arr.obj(), i as jsize, elem.obj());
            if jni_clear_exception(env) {
                return Err("failed to populate JNI header array".into());
            }
        }
        Ok(arr)
    }
}

unsafe fn read_long_array(env: *mut JNIEnv, arr: jlongArray, need: usize) -> Option<Vec<jlong>> {
    if arr.is_null() {
        return None;
    }
    let need_jsize = jsize::try_from(need).ok()?;
    // SAFETY: `env` and `arr` are valid JNI handles for a `long[]`.
    unsafe {
        let len = (**env).GetArrayLength?(env, arr);
        if jni_clear_exception(env) || len < need_jsize {
            return None;
        }
        let mut out = vec![0 as jlong; need];
        if need > 0 {
            let get_region = (**env).GetLongArrayRegion?;
            get_region(env, arr, 0, need_jsize, out.as_mut_ptr());
            if jni_clear_exception(env) {
                return None;
            }
        }
        Some(out)
    }
}

unsafe fn bounded_byte_array_len(env: *mut JNIEnv, arr: jbyteArray) -> Option<usize> {
    if arr.is_null() {
        return None;
    }
    // SAFETY: `env` and `arr` are valid JNI handles for a `byte[]`.
    unsafe {
        let len = (**env).GetArrayLength?(env, arr);
        if jni_clear_exception(env) || len < 0 {
            return None;
        }
        let count = usize::try_from(len).ok()?;
        (count <= MAX_JNI_FRAME_BYTES).then_some(count)
    }
}

unsafe fn copy_byte_array(env: *mut JNIEnv, arr: jbyteArray, count: usize) -> Option<Vec<u8>> {
    if arr.is_null() || count > MAX_JNI_FRAME_BYTES {
        return None;
    }
    let len = jsize::try_from(count).ok()?;
    let mut out = vec![0u8; count];
    if count > 0 {
        // SAFETY: `env` and `arr` are valid JNI handles and `count` was verified against `arr`'s
        // immutable Java array length by `bounded_byte_array_len`.
        unsafe {
            let get_region = (**env).GetByteArrayRegion?;
            get_region(env, arr, 0, len, out.as_mut_ptr().cast::<jbyte>());
            if jni_clear_exception(env) {
                return None;
            }
        }
    }
    Some(out)
}

pub(super) unsafe fn parse_status_longs(
    env: *mut JNIEnv,
    arr: jlongArray,
    error_override: Option<String>,
) -> Option<AndroidSessionStatus> {
    // SAFETY: `env` and `arr` are valid JNI handles.
    let vals = unsafe { read_long_array(env, arr, 7)? };
    let flags = vals[0];
    let error = if let Some(msg) = error_override {
        Some(msg)
    } else if (flags & FLAG_HAS_ERROR) != 0 {
        Some("Android media playback error".to_owned())
    } else {
        None
    };
    Some(AndroidSessionStatus {
        ready: (flags & FLAG_READY) != 0,
        ended: (flags & FLAG_ENDED) != 0,
        seeking: (flags & FLAG_SEEKING) != 0,
        error,
        duration_us: vals[1],
        position_us: vals[2],
        width: u32::try_from(vals[3]).unwrap_or(0),
        height: u32::try_from(vals[4]).unwrap_or(0),
        rotation_degrees: i32::try_from(vals[5]).unwrap_or(0),
        fps: f32::from_bits((vals[6] as u64) as u32),
        has_audio: (flags & FLAG_HAS_AUDIO) != 0,
        buffering: (flags & STATUS_FLAG_BUFFERING) != 0,
        audio_focus: AndroidAudioFocusState::from_status_flags(flags),
    })
}

pub(super) unsafe fn parse_frame_packet(
    env: *mut JNIEnv,
    arr: jobjectArray,
) -> Option<AndroidDecodedFrame> {
    if arr.is_null() {
        return None;
    }
    // SAFETY: `env` and `arr` are valid JNI handles for `Object[4]`.
    unsafe {
        let len = (**env).GetArrayLength?(env, arr);
        if jni_clear_exception(env) || len < 4 {
            return None;
        }
        let get_elem = (**env).GetObjectArrayElement?;
        let mut elems: [jobject; 4] = [ptr::null_mut(); 4];
        for (i, slot) in elems.iter_mut().enumerate() {
            *slot = get_elem(env, arr, i as jsize);
            if jni_clear_exception(env) {
                for prev in &elems[..=i] {
                    let guard = LocalRef::adopt(env, *prev);
                    drop(guard);
                }
                return None;
            }
        }
        let meta_obj = LocalRef::adopt(env, elems[0]);
        let y_obj = LocalRef::adopt(env, elems[1]);
        let u_obj = LocalRef::adopt(env, elems[2]);
        let v_obj = LocalRef::adopt(env, elems[3]);

        // Validate dimensions, strides, and plane lengths BEFORE allocating or copying plane
        // bytes across JNI so corrupt or oversized frames are rejected with zero allocation.
        let meta = read_long_array(env, meta_obj.obj(), 12)?;
        let width = u32::try_from(meta[0]).ok()?;
        let height = u32::try_from(meta[1]).ok()?;
        let (w, h) = validate_frame_dimensions(width, height).ok()?;

        let rotation_degrees = i32::try_from(meta[2]).unwrap_or(0);
        let pts_us = meta[3];
        let color_standard = i32::try_from(meta[4]).unwrap_or(1);
        let color_range = i32::try_from(meta[5]).unwrap_or(2);
        let color_transfer = i32::try_from(meta[6]).unwrap_or(3);
        let y_row_stride = usize::try_from(meta[7]).ok()?;
        let u_row_stride = usize::try_from(meta[8]).ok()?;
        let u_pixel_stride = usize::try_from(meta[9]).ok()?;
        let v_row_stride = usize::try_from(meta[10]).ok()?;
        let v_pixel_stride = usize::try_from(meta[11]).ok()?;

        let y_len = bounded_byte_array_len(env, y_obj.obj())?;
        let u_len = bounded_byte_array_len(env, u_obj.obj())?;
        let v_len = bounded_byte_array_len(env, v_obj.obj())?;

        let uv_w = w.div_ceil(2);
        let uv_h = h.div_ceil(2);
        check_plane_bounds("Y", y_len, w, h, y_row_stride, 1).ok()?;
        check_plane_bounds("U", u_len, uv_w, uv_h, u_row_stride, u_pixel_stride).ok()?;
        check_plane_bounds("V", v_len, uv_w, uv_h, v_row_stride, v_pixel_stride).ok()?;

        let y = copy_byte_array(env, y_obj.obj(), y_len)?;
        let u = copy_byte_array(env, u_obj.obj(), u_len)?;
        let v = copy_byte_array(env, v_obj.obj(), v_len)?;

        let (full_range, color) =
            color_info_from_media_format(color_standard, color_range, color_transfer);

        Some(AndroidDecodedFrame {
            width,
            height,
            rotation_degrees,
            pts_us,
            color,
            full_range,
            pixels: AndroidFramePixels::Yuv420 {
                y,
                y_row_stride,
                u,
                u_row_stride,
                u_pixel_stride,
                v,
                v_row_stride,
                v_pixel_stride,
            },
        })
    }
}

const MAX_AUDIO_TRACKS: usize = 128;
const ACTIVE_AUDIO_TRACK_PENDING: jlong = -2;

pub(super) fn decode_active_audio_track(raw: jlong) -> AndroidActiveAudioTrack {
    if raw == ACTIVE_AUDIO_TRACK_PENDING {
        AndroidActiveAudioTrack::Pending
    } else if let Ok(id) = u64::try_from(raw) {
        AndroidActiveAudioTrack::Track(id)
    } else {
        AndroidActiveAudioTrack::None
    }
}

pub(super) unsafe fn parse_audio_tracks(
    env: *mut JNIEnv,
    arr: jobjectArray,
) -> (Vec<AndroidAudioTrack>, AndroidActiveAudioTrack) {
    if arr.is_null() {
        return (Vec::new(), AndroidActiveAudioTrack::None);
    }
    // SAFETY: `env` and `arr` are valid JNI handles for `Object[2]` (`long[]`, `String[]`).
    unsafe {
        let Some(get_len) = (**env).GetArrayLength else {
            return (Vec::new(), AndroidActiveAudioTrack::None);
        };
        let Some(get_elem) = (**env).GetObjectArrayElement else {
            return (Vec::new(), AndroidActiveAudioTrack::None);
        };
        let len = get_len(env, arr);
        if jni_clear_exception(env) || len < 2 {
            return (Vec::new(), AndroidActiveAudioTrack::None);
        }
        let meta_obj = LocalRef::adopt(env, get_elem(env, arr, 0));
        if jni_clear_exception(env) || meta_obj.obj().is_null() {
            return (Vec::new(), AndroidActiveAudioTrack::None);
        }
        let strs_obj = LocalRef::adopt(env, get_elem(env, arr, 1));
        if jni_clear_exception(env) || strs_obj.obj().is_null() {
            return (Vec::new(), AndroidActiveAudioTrack::None);
        }
        let meta_len_raw = get_len(env, meta_obj.obj());
        if jni_clear_exception(env) || meta_len_raw < 1 {
            return (Vec::new(), AndroidActiveAudioTrack::None);
        }
        let strs_len_raw = get_len(env, strs_obj.obj());
        if jni_clear_exception(env) || strs_len_raw < 0 {
            return (Vec::new(), AndroidActiveAudioTrack::None);
        }
        let Ok(meta_len) = usize::try_from(meta_len_raw) else {
            return (Vec::new(), AndroidActiveAudioTrack::None);
        };
        let Ok(strs_len) = usize::try_from(strs_len_raw) else {
            return (Vec::new(), AndroidActiveAudioTrack::None);
        };
        let count = ((meta_len - 1) / 3).min(strs_len / 3).min(MAX_AUDIO_TRACKS);
        let Some(meta) = read_long_array(env, meta_obj.obj(), 1 + count * 3) else {
            return (Vec::new(), AndroidActiveAudioTrack::None);
        };
        let active = decode_active_audio_track(meta[0]);
        let mut tracks = Vec::with_capacity(count);
        for i in 0..count {
            let base = 1 + i * 3;
            let Ok(id) = u64::try_from(meta[base]) else { continue };
            let channels = u32::try_from(meta[base + 1]).ok().filter(|&ch| ch > 0);
            let is_default = meta[base + 2] != 0;
            let sbase = (i * 3) as jsize;
            let mime_ref = LocalRef::adopt(env, get_elem(env, strs_obj.obj(), sbase));
            if jni_clear_exception(env) {
                break;
            }
            let lang_ref = LocalRef::adopt(env, get_elem(env, strs_obj.obj(), sbase + 1));
            if jni_clear_exception(env) {
                break;
            }
            let label_ref = LocalRef::adopt(env, get_elem(env, strs_obj.obj(), sbase + 2));
            if jni_clear_exception(env) {
                break;
            }
            let mime = if mime_ref.obj().is_null() {
                String::new()
            } else {
                from_jstring(env, mime_ref.obj()).unwrap_or_default()
            };
            let language = (!lang_ref.obj().is_null()).then(|| from_jstring(env, lang_ref.obj())).flatten();
            let label = (!label_ref.obj().is_null()).then(|| from_jstring(env, label_ref.obj())).flatten();
            tracks.push(AndroidAudioTrack { id, mime, language, label, channels, is_default });
        }
        (tracks, active)
    }
}

pub(super) unsafe fn take_exception_message(env: *mut JNIEnv) -> Option<String> {
    // SAFETY: `env` is a valid attached `JNIEnv*`.
    unsafe {
        let check = (**env).ExceptionCheck?;
        if check(env) == JNI_FALSE {
            return None;
        }
        let exc = if let Some(occurred) = (**env).ExceptionOccurred {
            Some(LocalRef::adopt(env, occurred(env)))
        } else {
            None
        };
        if let Some(clear) = (**env).ExceptionClear {
            clear(env);
        }
        let Some(exc) = exc else {
            return Some("Android MediaCodec operation failed".into());
        };
        if exc.obj().is_null() {
            return Some("Android MediaCodec operation failed".into());
        }
        let (Some(get_cls), Some(get_method), Some(call_obj)) = (
            (**env).GetObjectClass,
            (**env).GetMethodID,
            (**env).CallObjectMethodA,
        ) else {
            return Some("Android MediaCodec operation failed".into());
        };
        let cls = LocalRef::adopt(env, get_cls(env, exc.obj()));
        if jni_clear_exception(env) || cls.obj().is_null() {
            return Some("Android MediaCodec operation failed".into());
        }
        let get_msg = get_method(
            env,
            cls.obj(),
            c"getMessage".as_ptr(),
            c"()Ljava/lang/String;".as_ptr(),
        );
        if jni_clear_exception(env) || get_msg.is_null() {
            return Some("Android MediaCodec operation failed".into());
        }
        let msg = LocalRef::adopt(env, call_obj(env, exc.obj(), get_msg, ptr::null()));
        if jni_clear_exception(env) || msg.obj().is_null() {
            return Some("Android MediaCodec operation failed".into());
        }
        from_jstring(env, msg.obj())
            .filter(|s| !s.trim().is_empty())
            .or_else(|| Some("Android MediaCodec operation failed".into()))
    }
}