//! Web (`wasm32-unknown-unknown`, without `atomics`) camera permission queries, device
//! enumeration (`web-audio`), and live `navigator.mediaDevices.getUserMedia` capture
//! (`web-video`), accessed through `js_sys::Reflect` so zero extra `web-sys` features or `unsafe`
//! blocks are required.

#![forbid(unsafe_code)]

#[cfg(all(
    target_arch = "wasm32",
    target_os = "unknown",
    not(target_feature = "atomics"),
    feature = "web-video"
))]
mod capture;

#[cfg(any(feature = "web-video", test))]
use super::CameraError;
use super::{CameraDevice, CameraPosition, MediaPermission, normalize_camera_devices};

#[cfg(any(feature = "web-video", test))]
fn format_dom_error(base: &str, message: &str) -> String {
    let detail = message.trim();
    if detail.is_empty() {
        base.to_owned()
    } else {
        format!("{base}: {detail}")
    }
}

/// Maps a browser `Permissions` API camera state string to [`MediaPermission`].
pub(super) fn map_permission_state(state: &str) -> MediaPermission {
    match state.trim() {
        "granted" => MediaPermission::Granted,
        "denied" => MediaPermission::Denied,
        // `"prompt"` and any unrecognized state mean access has not been decided yet.
        _ => MediaPermission::Undetermined,
    }
}

/// Maps a rejected `getUserMedia` `DOMException.name` to [`MediaPermission`].
///
/// Only explicit permission or security rejections map to [`MediaPermission::Denied`] or
/// [`MediaPermission::Restricted`]; missing, busy, or transient hardware errors (such as
/// `NotFoundError`, `NotReadableError`, `AbortError`, and `OverconstrainedError`) map to
/// [`MediaPermission::Undetermined`] so they are not reported as user denial.
pub(super) fn classify_get_user_media_error_permission(name: &str) -> MediaPermission {
    match name.trim() {
        "NotAllowedError" | "PermissionDeniedError" => MediaPermission::Denied,
        "SecurityError" => MediaPermission::Restricted,
        _ => MediaPermission::Undetermined,
    }
}

/// Maps a rejected `getUserMedia` `DOMException` `name` and `message` to [`CameraError`].
#[cfg(any(feature = "web-video", test))]
pub(super) fn classify_get_user_media_error(name: &str, message: &str) -> CameraError {
    match name.trim() {
        "NotAllowedError" | "PermissionDeniedError" => {
            CameraError::PermissionDenied(format_dom_error("camera permission was denied", message))
        }
        "SecurityError" => CameraError::PermissionDenied(format_dom_error(
            "camera capture requires a secure context",
            message,
        )),
        "NotFoundError" => CameraError::DeviceNotFound(format_dom_error(
            "no matching camera device was found",
            message,
        )),
        "NotReadableError" | "TrackStartError" => CameraError::Busy(format_dom_error(
            "camera device is busy or unavailable",
            message,
        )),
        "OverconstrainedError" => CameraError::InvalidConfig(format_dom_error(
            "requested camera constraints could not be satisfied",
            message,
        )),
        "TypeError" => CameraError::InvalidConfig(format_dom_error(
            "invalid camera capture constraints",
            message,
        )),
        _ => CameraError::Backend(format_dom_error("couldn't start camera capture", message)),
    }
}

/// Fallback polling interval in milliseconds when `HTMLVideoElement.requestVideoFrameCallback` is
/// unavailable.
#[cfg(any(feature = "web-video", test))]
pub(super) fn fallback_poll_interval_ms(fps: Option<u32>) -> i32 {
    (1000 / fps.unwrap_or(30).clamp(1, 60)).max(16) as i32
}

/// Filters raw `(kind, deviceId, label)` tuples from `navigator.mediaDevices.enumerateDevices()`
/// down to normalized `videoinput` [`CameraDevice`] descriptors.
pub(super) fn parse_web_camera_devices(
    raw: impl IntoIterator<Item = (String, String, String)>,
) -> Vec<CameraDevice> {
    let devices = raw
        .into_iter()
        .filter(|(kind, _, _)| kind.trim() == "videoinput")
        .map(|(_, id, label)| {
            let is_default = id.trim() == "default";
            CameraDevice::new(id, label, is_default, CameraPosition::Unknown)
        })
        .collect();
    normalize_camera_devices(devices)
}

#[cfg(all(
    target_arch = "wasm32",
    target_os = "unknown",
    not(target_feature = "atomics"),
    feature = "web-audio"
))]
mod dom {
    use super::{
        classify_get_user_media_error_permission, map_permission_state, parse_web_camera_devices,
    };
    use crate::camera::{CameraDevice, MediaPermission};
    use crate::lock::lock;
    use rune_core::web_promise::{JsFuture, spawn_local};
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU8, Ordering};
    use wasm_bindgen::{JsCast, JsValue};

    pub(in crate::camera) const IS_SUPPORTED: bool = true;

    const PERM_UNDETERMINED: u8 = 0;
    const PERM_GRANTED: u8 = 1;
    const PERM_DENIED: u8 = 2;
    const PERM_RESTRICTED: u8 = 3;

    static CACHED_PERMISSION: AtomicU8 = AtomicU8::new(PERM_UNDETERMINED);
    static CACHED_DEVICES: Mutex<Vec<CameraDevice>> = Mutex::new(Vec::new());

    fn load_permission() -> MediaPermission {
        match CACHED_PERMISSION.load(Ordering::Relaxed) {
            PERM_GRANTED => MediaPermission::Granted,
            PERM_DENIED => MediaPermission::Denied,
            PERM_RESTRICTED => MediaPermission::Restricted,
            _ => MediaPermission::Undetermined,
        }
    }

    pub(super) fn store_permission(perm: MediaPermission) {
        let encoded = match perm {
            MediaPermission::Granted => PERM_GRANTED,
            MediaPermission::Denied => PERM_DENIED,
            MediaPermission::Restricted => PERM_RESTRICTED,
            MediaPermission::Undetermined => PERM_UNDETERMINED,
        };
        CACHED_PERMISSION.store(encoded, Ordering::Relaxed);
    }

    fn get_navigator() -> Option<JsValue> {
        let window = web_sys::window()?;
        js_sys::Reflect::get(window.as_ref(), &JsValue::from_str("navigator"))
            .ok()
            .filter(|v| !v.is_null() && !v.is_undefined())
    }

    pub(super) fn get_media_devices() -> Option<JsValue> {
        let navigator = get_navigator()?;
        js_sys::Reflect::get(&navigator, &JsValue::from_str("mediaDevices"))
            .ok()
            .filter(|v| !v.is_null() && !v.is_undefined())
    }

    pub(super) fn get_user_media_fn(media_devices: &JsValue) -> Option<js_sys::Function> {
        js_sys::Reflect::get(media_devices, &JsValue::from_str("getUserMedia"))
            .ok()?
            .dyn_into::<js_sys::Function>()
            .ok()
    }

    fn query_permissions_camera() -> Option<js_sys::Promise> {
        let navigator = get_navigator()?;
        let permissions = js_sys::Reflect::get(&navigator, &JsValue::from_str("permissions"))
            .ok()
            .filter(|v| !v.is_null() && !v.is_undefined())?;
        let query_fn = js_sys::Reflect::get(&permissions, &JsValue::from_str("query"))
            .ok()?
            .dyn_into::<js_sys::Function>()
            .ok()?;
        let desc = js_sys::Object::new();
        js_sys::Reflect::set(
            &desc,
            &JsValue::from_str("name"),
            &JsValue::from_str("camera"),
        )
        .ok();
        query_fn
            .call1(&permissions, &desc)
            .ok()?
            .dyn_into::<js_sys::Promise>()
            .ok()
    }

    pub(super) fn js_prop_str(obj: &JsValue, key: &str) -> String {
        js_sys::Reflect::get(obj, &JsValue::from_str(key))
            .ok()
            .and_then(|v| v.as_string())
            .unwrap_or_default()
    }

    pub(super) fn get_tracks(stream: &JsValue, method: &str) -> Vec<JsValue> {
        let Some(func) = js_sys::Reflect::get(stream, &JsValue::from_str(method))
            .ok()
            .and_then(|v| v.dyn_into::<js_sys::Function>().ok())
        else {
            return Vec::new();
        };
        let Ok(list) = func.call0(stream) else {
            return Vec::new();
        };
        if list.is_null() || list.is_undefined() {
            return Vec::new();
        }
        let arr = js_sys::Array::from(&list);
        (0..arr.length()).map(|idx| arr.get(idx)).collect()
    }

    fn stop_track(track: &JsValue) {
        if let Ok(stop) = js_sys::Reflect::get(track, &JsValue::from_str("stop"))
            && let Ok(stop) = stop.dyn_into::<js_sys::Function>()
        {
            stop.call0(track).ok();
        }
    }

    pub(super) fn stop_tracks(stream: &JsValue, retained: &[JsValue]) {
        for track in retained {
            stop_track(track);
        }
        for track in get_tracks(stream, "getTracks") {
            stop_track(&track);
        }
    }

    pub(in crate::camera) fn permission() -> MediaPermission {
        if get_media_devices().is_none() {
            store_permission(MediaPermission::Restricted);
            return MediaPermission::Restricted;
        }
        if let Some(promise) = query_permissions_camera() {
            spawn_local(async move {
                if let Ok(status) = JsFuture::from(promise).await
                    && let Ok(state) = js_sys::Reflect::get(&status, &JsValue::from_str("state"))
                    && let Some(state_str) = state.as_string()
                {
                    store_permission(map_permission_state(&state_str));
                }
            });
        }
        load_permission()
    }

    pub(in crate::camera) fn request_permission(callback: Box<dyn FnOnce(MediaPermission) + Send>) {
        let Some(media_devices) = get_media_devices() else {
            store_permission(MediaPermission::Restricted);
            callback(MediaPermission::Restricted);
            return;
        };
        let Some(get_user_media) = get_user_media_fn(&media_devices) else {
            if let Some(promise) = query_permissions_camera() {
                spawn_local(async move {
                    let perm = match JsFuture::from(promise).await {
                        Ok(status) => js_sys::Reflect::get(&status, &JsValue::from_str("state"))
                            .ok()
                            .and_then(|v| v.as_string())
                            .map_or(MediaPermission::Undetermined, |s| map_permission_state(&s)),
                        Err(err) => {
                            classify_get_user_media_error_permission(&js_prop_str(&err, "name"))
                        }
                    };
                    store_permission(perm);
                    callback(perm);
                });
            } else {
                store_permission(MediaPermission::Restricted);
                callback(MediaPermission::Restricted);
            }
            return;
        };

        let constraints = js_sys::Object::new();
        js_sys::Reflect::set(&constraints, &JsValue::from_str("video"), &JsValue::TRUE).ok();
        let promise = match get_user_media.call1(&media_devices, &constraints) {
            Ok(value) => match value.dyn_into::<js_sys::Promise>() {
                Ok(promise) => promise,
                Err(_) => {
                    store_permission(MediaPermission::Denied);
                    callback(MediaPermission::Denied);
                    return;
                }
            },
            Err(err) => {
                let perm = classify_get_user_media_error_permission(&js_prop_str(&err, "name"));
                store_permission(perm);
                callback(perm);
                return;
            }
        };

        spawn_local(async move {
            match JsFuture::from(promise).await {
                Ok(stream) => {
                    stop_tracks(&stream, &[]);
                    store_permission(MediaPermission::Granted);
                    callback(MediaPermission::Granted);
                }
                Err(err) => {
                    let perm = classify_get_user_media_error_permission(&js_prop_str(&err, "name"));
                    store_permission(perm);
                    callback(perm);
                }
            }
        });
    }

    pub(in crate::camera) fn list_devices() -> Vec<CameraDevice> {
        lock(&CACHED_DEVICES).clone()
    }

    pub(in crate::camera) fn list_devices_async(
        callback: Box<dyn FnOnce(Vec<CameraDevice>) + Send>,
    ) {
        let Some(media_devices) = get_media_devices() else {
            callback(Vec::new());
            return;
        };
        let Some(enum_fn) =
            js_sys::Reflect::get(&media_devices, &JsValue::from_str("enumerateDevices"))
                .ok()
                .and_then(|v| v.dyn_into::<js_sys::Function>().ok())
        else {
            callback(Vec::new());
            return;
        };
        let Ok(promise) = enum_fn
            .call0(&media_devices)
            .and_then(|v| v.dyn_into::<js_sys::Promise>())
        else {
            callback(Vec::new());
            return;
        };

        spawn_local(async move {
            let devices = match JsFuture::from(promise).await {
                Ok(list) if !list.is_null() && !list.is_undefined() => {
                    let arr = js_sys::Array::from(&list);
                    let mut raw = Vec::with_capacity(arr.length() as usize);
                    for idx in 0..arr.length() {
                        let item = arr.get(idx);
                        raw.push((
                            js_prop_str(&item, "kind"),
                            js_prop_str(&item, "deviceId"),
                            js_prop_str(&item, "label"),
                        ));
                    }
                    let parsed = parse_web_camera_devices(raw);
                    *lock(&CACHED_DEVICES) = parsed.clone();
                    parsed
                }
                Ok(_) | Err(_) => Vec::new(),
            };
            callback(devices);
        });
    }
}

#[cfg(all(
    target_arch = "wasm32",
    target_os = "unknown",
    not(target_feature = "atomics"),
    feature = "web-video"
))]
pub(super) use capture::{WebSessionHandle, media_stream, start};
#[cfg(all(
    target_arch = "wasm32",
    target_os = "unknown",
    not(target_feature = "atomics"),
    feature = "web-audio"
))]
pub(super) use dom::{
    IS_SUPPORTED, list_devices, list_devices_async, permission, request_permission,
};
