//! Web (`wasm32-unknown-unknown`) camera permission and device enumeration via
//! `navigator.mediaDevices` and `navigator.permissions.query({ name: "camera" })`, accessed
//! through `js_sys::Reflect` so zero extra `web-sys` features are required.

#![forbid(unsafe_code)]

use super::{CameraDevice, CameraPosition, MediaPermission, normalize_camera_devices};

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

#[cfg(all(target_arch = "wasm32", target_os = "unknown", not(target_feature = "atomics"), feature = "web-audio"))]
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

    fn store_permission(perm: MediaPermission) {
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

    fn get_media_devices() -> Option<JsValue> {
        let navigator = get_navigator()?;
        js_sys::Reflect::get(&navigator, &JsValue::from_str("mediaDevices"))
            .ok()
            .filter(|v| !v.is_null() && !v.is_undefined())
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
        js_sys::Reflect::set(&desc, &JsValue::from_str("name"), &JsValue::from_str("camera")).ok();
        query_fn
            .call1(&permissions, &desc)
            .ok()?
            .dyn_into::<js_sys::Promise>()
            .ok()
    }

    fn stop_tracks(stream: &JsValue) {
        let Ok(get_tracks) = js_sys::Reflect::get(stream, &JsValue::from_str("getTracks")) else {
            return;
        };
        let Ok(get_tracks) = get_tracks.dyn_into::<js_sys::Function>() else {
            return;
        };
        let Ok(list) = get_tracks.call0(stream) else {
            return;
        };
        if list.is_null() || list.is_undefined() {
            return;
        }
        let arr = js_sys::Array::from(&list);
        for idx in 0..arr.length() {
            let track = arr.get(idx);
            if let Ok(stop) = js_sys::Reflect::get(&track, &JsValue::from_str("stop"))
                && let Ok(stop) = stop.dyn_into::<js_sys::Function>()
            {
                stop.call0(&track).ok();
            }
        }
    }

    fn js_error_name(err: &JsValue) -> String {
        js_sys::Reflect::get(err, &JsValue::from_str("name"))
            .ok()
            .and_then(|v| v.as_string())
            .unwrap_or_default()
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

    pub(in crate::camera) fn request_permission(
        callback: Box<dyn FnOnce(MediaPermission) + Send>,
    ) {
        let Some(media_devices) = get_media_devices() else {
            store_permission(MediaPermission::Restricted);
            callback(MediaPermission::Restricted);
            return;
        };
        let Some(get_user_media) =
            js_sys::Reflect::get(&media_devices, &JsValue::from_str("getUserMedia"))
                .ok()
                .and_then(|v| v.dyn_into::<js_sys::Function>().ok())
        else {
            if let Some(promise) = query_permissions_camera() {
                spawn_local(async move {
                    let perm = match JsFuture::from(promise).await {
                        Ok(status) => js_sys::Reflect::get(&status, &JsValue::from_str("state"))
                            .ok()
                            .and_then(|v| v.as_string())
                            .map_or(MediaPermission::Undetermined, |s| map_permission_state(&s)),
                        Err(err) => classify_get_user_media_error_permission(&js_error_name(&err)),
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
                let perm = classify_get_user_media_error_permission(&js_error_name(&err));
                store_permission(perm);
                callback(perm);
                return;
            }
        };

        spawn_local(async move {
            match JsFuture::from(promise).await {
                Ok(stream) => {
                    stop_tracks(&stream);
                    store_permission(MediaPermission::Granted);
                    callback(MediaPermission::Granted);
                }
                Err(err) => {
                    let perm = classify_get_user_media_error_permission(&js_error_name(&err));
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
                        let kind = js_sys::Reflect::get(&item, &JsValue::from_str("kind"))
                            .ok()
                            .and_then(|v| v.as_string())
                            .unwrap_or_default();
                        let id = js_sys::Reflect::get(&item, &JsValue::from_str("deviceId"))
                            .ok()
                            .and_then(|v| v.as_string())
                            .unwrap_or_default();
                        let label = js_sys::Reflect::get(&item, &JsValue::from_str("label"))
                            .ok()
                            .and_then(|v| v.as_string())
                            .unwrap_or_default();
                        raw.push((kind, id, label));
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

#[cfg(all(target_arch = "wasm32", target_os = "unknown", not(target_feature = "atomics"), feature = "web-audio"))]
pub(super) use dom::{IS_SUPPORTED, list_devices, list_devices_async, permission, request_permission};
