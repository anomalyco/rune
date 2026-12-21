//! Browser `ServiceWorker` `PushManager` backend for `wasm32-unknown-unknown`.
//!
//! Uses `js_sys::Reflect` so `rune-notify` requires no extra `web-sys` feature flags. Every JS
//! `Promise` created or read is awaited through [`JsFuture`] to avoid unhandled rejections, and
//! `Notification.requestPermission()` runs synchronously inside [`subscribe_push`] before
//! `spawn_boxed` so Safari/WebKit preserves transient user activation.

#![forbid(unsafe_code)]

use js_sys::{ArrayBuffer, Function, Object, Promise, Reflect, Uint8Array};
use rune_core::web_promise::{JsFuture, spawn_boxed};
use wasm_bindgen::{JsCast, JsValue};

use super as web;
use crate::push::{self, PushError, PushSubscription, VAPID_PUBLIC_KEY_LEN};
use crate::{Permission, web_format};

fn is_js_object(val: &JsValue) -> bool {
    !val.is_null() && !val.is_undefined() && val.is_object()
}

fn get_function(target: &JsValue, name: &str) -> Option<Function> {
    Reflect::get(target, &JsValue::from_str(name))
        .ok()?
        .dyn_into::<Function>()
        .ok()
}

fn js_error_info(err: &JsValue) -> (Option<String>, Option<String>) {
    if is_js_object(err) {
        let name = Reflect::get(err, &JsValue::from_str("name"))
            .ok()
            .and_then(|v| v.as_string());
        let message = Reflect::get(err, &JsValue::from_str("message"))
            .ok()
            .and_then(|v| v.as_string());
        (name, message)
    } else {
        (None, err.as_string())
    }
}

fn classify_js_err(err: &JsValue) -> PushError {
    let (name, message) = js_error_info(err);
    push::classify_js_subscribe_error(name.as_deref(), message.as_deref())
}

fn format_js_err(err: &JsValue) -> String {
    let (name, message) = js_error_info(err);
    push::format_js_error(name.as_deref(), message.as_deref())
}

fn read_bytes(val: &JsValue) -> Option<Vec<u8>> {
    if val.dyn_ref::<ArrayBuffer>().is_some() {
        Some(Uint8Array::new(val).to_vec())
    } else {
        val.dyn_ref::<Uint8Array>().map(Uint8Array::to_vec)
    }
}

fn read_application_server_key(sub: &JsValue) -> Option<Vec<u8>> {
    let options = Reflect::get(sub, &JsValue::from_str("options")).ok()?;
    if !is_js_object(&options) {
        return None;
    }
    let key = Reflect::get(&options, &JsValue::from_str("applicationServerKey")).ok()?;
    read_bytes(&key)
}

fn read_subscription_key_bytes(sub: &JsValue, name: &str) -> Option<Vec<u8>> {
    let get_key = get_function(sub, "getKey")?;
    let val = get_key.call1(sub, &JsValue::from_str(name)).ok()?;
    read_bytes(&val)
}

fn extract_subscription(sub: &JsValue) -> Result<PushSubscription, PushError> {
    if !is_js_object(sub) {
        return Err(PushError::Failed("invalid PushSubscription object".into()));
    }
    let mut endpoint = Reflect::get(sub, &JsValue::from_str("endpoint"))
        .ok()
        .and_then(|v| v.as_string());
    let mut p256dh_json = None;
    let mut auth_json = None;
    if let Some(to_json) = get_function(sub, "toJSON")
        && let Ok(json) = to_json.call0(sub)
        && is_js_object(&json)
    {
        if endpoint.is_none() {
            endpoint = Reflect::get(&json, &JsValue::from_str("endpoint"))
                .ok()
                .and_then(|v| v.as_string());
        }
        if let Ok(keys) = Reflect::get(&json, &JsValue::from_str("keys"))
            && is_js_object(&keys)
        {
            p256dh_json = Reflect::get(&keys, &JsValue::from_str("p256dh"))
                .ok()
                .and_then(|v| v.as_string());
            auth_json = Reflect::get(&keys, &JsValue::from_str("auth"))
                .ok()
                .and_then(|v| v.as_string());
        }
    }
    let p256dh_bytes = if p256dh_json
        .as_deref()
        .is_some_and(|s| push::normalize_subscription_key(s).is_ok())
    {
        None
    } else {
        read_subscription_key_bytes(sub, "p256dh")
    };
    let auth_bytes = if auth_json
        .as_deref()
        .is_some_and(|s| push::normalize_subscription_key(s).is_ok())
    {
        None
    } else {
        read_subscription_key_bytes(sub, "auth")
    };
    push::build_subscription(
        endpoint.as_deref(),
        p256dh_json.as_deref(),
        auth_json.as_deref(),
        p256dh_bytes.as_deref(),
        auth_bytes.as_deref(),
    )
}

fn unsupported_env() -> PushError {
    PushError::Unsupported(
        "Web Push requires a secure Window context with Notification, ServiceWorker, and PushManager"
            .into(),
    )
}

pub(crate) fn push_supported() -> bool {
    let global = js_sys::global();
    let has_window = web::window_object().is_some();
    let is_secure_context = Reflect::get(&global, &JsValue::from_str("isSecureContext"))
        .ok()
        .and_then(|v| v.as_bool());
    let has_notification = Reflect::get(&global, &JsValue::from_str("Notification"))
        .ok()
        .and_then(|v| v.dyn_into::<Function>().ok())
        .is_some();
    let has_service_worker = web::service_worker_container().is_some();
    let has_push_manager = Reflect::get(&global, &JsValue::from_str("PushManager"))
        .ok()
        .is_some_and(|v| v.dyn_ref::<Function>().is_some() || is_js_object(&v));
    push::is_push_supported(
        has_window,
        is_secure_context,
        has_notification,
        has_service_worker,
        has_push_manager,
    )
}

async fn active_push_manager(sw: &JsValue) -> Result<Option<JsValue>, PushError> {
    let get_reg = get_function(sw, "getRegistration").ok_or_else(|| {
        PushError::Unsupported("navigator.serviceWorker.getRegistration is unavailable".into())
    })?;
    let reg_val = get_reg.call0(sw).map_err(|e| classify_js_err(&e))?;
    let reg_promise = reg_val.dyn_into::<Promise>().map_err(|_| {
        PushError::Failed("serviceWorker.getRegistration did not return a Promise".into())
    })?;
    let reg = JsFuture::from(reg_promise)
        .await
        .map_err(|e| classify_js_err(&e))?;
    if !is_js_object(&reg) {
        return Ok(None);
    }
    let ready_val = Reflect::get(sw, &JsValue::from_str("ready")).map_err(|_| {
        PushError::Unsupported("navigator.serviceWorker.ready is unavailable".into())
    })?;
    let ready_promise = ready_val.dyn_into::<Promise>().map_err(|_| {
        PushError::Unsupported("navigator.serviceWorker.ready is unavailable".into())
    })?;
    let ready_reg = JsFuture::from(ready_promise)
        .await
        .map_err(|e| classify_js_err(&e))?;
    if !is_js_object(&ready_reg) {
        return Ok(None);
    }
    match Reflect::get(&ready_reg, &JsValue::from_str("pushManager")).ok() {
        Some(v) if is_js_object(&v) => Ok(Some(v)),
        _ => Err(PushError::Unsupported(
            "ServiceWorkerRegistration.pushManager is unavailable".into(),
        )),
    }
}

async fn get_subscription(pm: &JsValue) -> Result<Option<JsValue>, PushError> {
    let get_sub = get_function(pm, "getSubscription").ok_or_else(|| {
        PushError::Unsupported("PushManager.getSubscription is unavailable".into())
    })?;
    let val = get_sub.call0(pm).map_err(|e| classify_js_err(&e))?;
    let promise = val.dyn_into::<Promise>().map_err(|_| {
        PushError::Failed("PushManager.getSubscription did not return a Promise".into())
    })?;
    let sub = JsFuture::from(promise)
        .await
        .map_err(|e| classify_js_err(&e))?;
    Ok(is_js_object(&sub).then_some(sub))
}

async fn call_unsubscribe(sub: &JsValue) -> Result<bool, PushError> {
    let unsub = get_function(sub, "unsubscribe")
        .ok_or_else(|| PushError::Failed("PushSubscription.unsubscribe is unavailable".into()))?;
    let val = unsub
        .call0(sub)
        .map_err(|e| PushError::Failed(format_js_err(&e)))?;
    let promise = val.dyn_into::<Promise>().map_err(|_| {
        PushError::Failed("PushSubscription.unsubscribe did not return a Promise".into())
    })?;
    let resolved = JsFuture::from(promise)
        .await
        .map_err(|e| PushError::Failed(format_js_err(&e)))?;
    Ok(resolved.as_bool().unwrap_or(false))
}

async fn subscribe_inner(
    sw: JsValue,
    key_bytes: [u8; VAPID_PUBLIC_KEY_LEN],
    initial_perm: Permission,
    perm_promise: Option<Promise>,
) -> Result<PushSubscription, PushError> {
    if let Some(promise) = perm_promise {
        let val = JsFuture::from(promise)
            .await
            .map_err(|err| classify_js_err(&err))?;
        let resolved = web_format::permission_from_str(val.as_string().as_deref());
        if resolved != initial_perm {
            crate::deliver_permission(resolved);
        }
        push::classify_permission_for_push(resolved)?;
    }
    let Some(pm) = active_push_manager(&sw).await? else {
        return Err(PushError::Unsupported(
            "no registered Service Worker found".into(),
        ));
    };
    if let Some(existing) = get_subscription(&pm).await? {
        let existing_key = read_application_server_key(&existing);
        if push::keys_match(existing_key.as_deref(), &key_bytes) {
            return extract_subscription(&existing);
        }
        if !call_unsubscribe(&existing).await? {
            return Err(PushError::Failed(
                "failed to unsubscribe existing push subscription before rotating VAPID key".into(),
            ));
        }
    }
    let subscribe_fn = get_function(&pm, "subscribe")
        .ok_or_else(|| PushError::Unsupported("PushManager.subscribe is unavailable".into()))?;
    let opts = Object::new();
    Reflect::set(
        &opts,
        &JsValue::from_str("userVisibleOnly"),
        &JsValue::from_bool(true),
    )
    .ok();
    let key_arr = Uint8Array::new_from_slice(&key_bytes);
    Reflect::set(
        &opts,
        &JsValue::from_str("applicationServerKey"),
        key_arr.as_ref(),
    )
    .ok();
    let val = subscribe_fn
        .call1(&pm, &opts)
        .map_err(|e| classify_js_err(&e))?;
    let promise = val
        .dyn_into::<Promise>()
        .map_err(|_| PushError::Failed("PushManager.subscribe did not return a Promise".into()))?;
    let sub = JsFuture::from(promise)
        .await
        .map_err(|e| classify_js_err(&e))?;
    extract_subscription(&sub)
}

pub(crate) fn subscribe_push(
    vapid_key: &str,
    cb: impl FnOnce(Result<PushSubscription, PushError>) + Send + 'static,
) {
    let (Some(ctor), Some(sw)) = (web::notification_ctor(), web::service_worker_container()) else {
        crate::caught("a Web Push subscribe callback", (), || {
            cb(Err(unsupported_env()))
        });
        return;
    };
    if !push_supported() {
        crate::caught("a Web Push subscribe callback", (), || {
            cb(Err(unsupported_env()))
        });
        return;
    }
    let key_bytes = match push::decode_vapid_public_key(vapid_key) {
        Ok(bytes) => bytes,
        Err(err) => {
            crate::caught("a Web Push subscribe callback", (), || cb(Err(err)));
            return;
        }
    };
    let initial_perm = web::read_permission(&ctor);
    let perm_promise = match initial_perm {
        Permission::Allowed | Permission::Provisional => None,
        Permission::Denied | Permission::Unavailable => {
            let res = push::classify_permission_for_push(initial_perm)
                .map(|()| unreachable!("denied and unavailable permissions never map to Ok"));
            crate::caught("a Web Push subscribe callback", (), || cb(res));
            return;
        }
        Permission::NotDetermined => {
            let Some(req_fn) = get_function(ctor.as_ref(), "requestPermission") else {
                let now = web::read_permission(&ctor);
                let err = push::classify_permission_for_push(now)
                    .err()
                    .unwrap_or(PushError::Dismissed);
                crate::caught("a Web Push subscribe callback", (), || cb(Err(err)));
                return;
            };
            // Invoke synchronously before `spawn_boxed` to stay inside the triggering user gesture.
            match req_fn.call0(ctor.as_ref()) {
                Ok(result) => match result.dyn_into::<Promise>() {
                    Ok(promise) => Some(promise),
                    Err(_) => {
                        let now = web::read_permission(&ctor);
                        if now != initial_perm {
                            crate::deliver_permission(now);
                        }
                        if let Err(err) = push::classify_permission_for_push(now) {
                            crate::caught("a Web Push subscribe callback", (), || cb(Err(err)));
                            return;
                        }
                        None
                    }
                },
                Err(err) => {
                    let mapped = classify_js_err(&err);
                    crate::caught("a Web Push subscribe callback", (), || cb(Err(mapped)));
                    return;
                }
            }
        }
    };
    spawn_boxed(Box::pin(async move {
        let res = subscribe_inner(sw, key_bytes, initial_perm, perm_promise).await;
        crate::caught("a Web Push subscribe callback", (), || cb(res));
    }));
}

pub(crate) fn current_push_subscription(
    cb: impl FnOnce(Result<Option<PushSubscription>, PushError>) + Send + 'static,
) {
    let Some(sw) = push_supported()
        .then(web::service_worker_container)
        .flatten()
    else {
        crate::caught("a Web Push subscription callback", (), || {
            cb(Err(unsupported_env()))
        });
        return;
    };
    spawn_boxed(Box::pin(async move {
        let res = match active_push_manager(&sw).await {
            Ok(Some(pm)) => match get_subscription(&pm).await {
                Ok(Some(sub)) => extract_subscription(&sub).map(Some),
                Ok(None) => Ok(None),
                Err(err) => Err(err),
            },
            Ok(None) => Ok(None),
            Err(err) => Err(err),
        };
        crate::caught("a Web Push subscription callback", (), || cb(res));
    }));
}

pub(crate) fn unsubscribe_push(cb: impl FnOnce(Result<bool, PushError>) + Send + 'static) {
    let Some(sw) = push_supported()
        .then(web::service_worker_container)
        .flatten()
    else {
        crate::caught("a Web Push unsubscribe callback", (), || {
            cb(Err(unsupported_env()))
        });
        return;
    };
    spawn_boxed(Box::pin(async move {
        let res = match active_push_manager(&sw).await {
            Ok(Some(pm)) => match get_subscription(&pm).await {
                Ok(Some(sub)) => call_unsubscribe(&sub).await,
                Ok(None) => Ok(false),
                Err(err) => Err(err),
            },
            Ok(None) => Ok(false),
            Err(err) => Err(err),
        };
        crate::caught("a Web Push unsubscribe callback", (), || cb(res));
    }));
}
