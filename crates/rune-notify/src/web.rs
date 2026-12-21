//! Browser Notification API backend for `wasm32-unknown-unknown`.
//!
//! Uses `js_sys::Reflect` over `globalThis.Notification` so apps work across browsers without
//! extra `web-sys` feature flags, degrade cleanly to `false` / `Permission::Unavailable` in Web
//! Workers, restricted iframes, and insecure contexts, and track every `Closure` in a bounded
//! registry with deferred drop so closures never leak and never drop while executing on the JS
//! callback stack.

#![forbid(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use js_sys::{Array, Function, Object, Promise, Reflect, Uint8Array};
use rune_core::time::web_timers::{self, WebTimerCancel};
use rune_core::web_promise::{JsFuture, spawn_boxed};
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};

pub(crate) mod push;

use super::web_format::{self, MAX_TRACKED_NOTIFICATIONS, WebNotificationOptions, WebTracker};
use super::{DeliveredNotification, Notification, Permission};

struct WebNotificationHandle {
    instance: JsValue,
    detached: bool,
    object_urls: Vec<String>,
    expiry_timer: Option<(WebTimerCancel, Rc<Cell<bool>>)>,
    // Held alive until `detach` clears `onclick`/`onclose`/`onerror` and cancels the expiry timer.
    _on_click: Closure<dyn FnMut(JsValue)>,
    _on_close: Closure<dyn FnMut(JsValue)>,
    _on_error: Closure<dyn FnMut(JsValue)>,
    on_expire: Option<Closure<dyn FnMut()>>,
}

impl WebNotificationHandle {
    fn detach(&mut self) {
        if self.detached {
            return;
        }
        self.detached = true;
        if let Some((timer, active)) = self.expiry_timer.take()
            && active.replace(false)
            && !timer.cancel()
            && let Some(cb) = self.on_expire.take()
        {
            web_timers::drop_or_disarm_closure(false, cb);
        }
        for url in self.object_urls.drain(..) {
            revoke_blob_url(&url);
        }
        Reflect::set(&self.instance, &JsValue::from_str("onclick"), &JsValue::NULL).ok();
        Reflect::set(&self.instance, &JsValue::from_str("onclose"), &JsValue::NULL).ok();
        Reflect::set(&self.instance, &JsValue::from_str("onerror"), &JsValue::NULL).ok();
    }

    fn close(&self) {
        if let Ok(close_fn) = Reflect::get(&self.instance, &JsValue::from_str("close"))
            .and_then(JsCast::dyn_into::<Function>)
        {
            close_fn.call0(&self.instance).ok();
        }
    }
}

impl Drop for WebNotificationHandle {
    fn drop(&mut self) {
        self.detach();
    }
}

thread_local! {
    static TRACKED: RefCell<WebTracker<WebNotificationHandle>> =
        const { RefCell::new(WebTracker::new(MAX_TRACKED_NOTIFICATIONS)) };
    static ACTIVE_CALLBACK_DEPTH: Cell<u32> = const { Cell::new(0) };
    static DEFERRED_DROPS: RefCell<Vec<WebNotificationHandle>> = const { RefCell::new(Vec::new()) };
}

struct CallbackGuard;

impl CallbackGuard {
    fn enter() -> Self {
        ACTIVE_CALLBACK_DEPTH.with(|depth| depth.set(depth.get().saturating_add(1)));
        Self
    }
}

impl Drop for CallbackGuard {
    fn drop(&mut self) {
        ACTIVE_CALLBACK_DEPTH.with(|depth| depth.set(depth.get().saturating_sub(1)));
    }
}

fn retire_handle(mut handle: WebNotificationHandle, close: bool) {
    handle.detach();
    if close {
        handle.close();
    }
    if ACTIVE_CALLBACK_DEPTH.with(Cell::get) > 0 {
        // Defer dropping JS closures until after the active JS->Wasm callback frame unwinds.
        let schedule = DEFERRED_DROPS.with(|queue| {
            let mut queue = queue.borrow_mut();
            let was_empty = queue.is_empty();
            queue.push(handle);
            was_empty
        });
        if schedule {
            spawn_boxed(Box::pin(async {
                let drained = DEFERRED_DROPS.with(|queue| std::mem::take(&mut *queue.borrow_mut()));
                drop(drained);
            }));
        }
    } else {
        drop(handle);
    }
}

fn retire_seq(seq: u64, close: bool) {
    let handle = TRACKED.with(|tracked| tracked.borrow_mut().remove_seq(seq));
    if let Some(handle) = handle {
        retire_handle(handle, close);
    }
}

pub(super) fn window_object() -> Option<JsValue> {
    let global = js_sys::global();
    let win = Reflect::get(&global, &JsValue::from_str("window")).ok()?;
    if win.is_null() || win.is_undefined() || !win.is_object() {
        return None;
    }
    Some(win)
}

pub(super) fn notification_ctor() -> Option<Function> {
    let global = js_sys::global();
    let has_window = window_object().is_some();
    let is_secure_context = Reflect::get(&global, &JsValue::from_str("isSecureContext"))
        .ok()
        .and_then(|v| v.as_bool());
    let ctor = Reflect::get(&global, &JsValue::from_str("Notification"))
        .ok()
        .and_then(|v| v.dyn_into::<Function>().ok());
    if !web_format::is_available(has_window, is_secure_context, ctor.is_some()) {
        return None;
    }
    ctor
}

pub(super) fn read_permission(ctor: &Function) -> Permission {
    let raw = Reflect::get(ctor.as_ref(), &JsValue::from_str("permission"))
        .ok()
        .and_then(|v| v.as_string());
    web_format::permission_from_str(raw.as_deref())
}

pub(super) fn permission_now() -> Permission {
    notification_ctor().map_or(Permission::Unavailable, |ctor| read_permission(&ctor))
}

fn create_blob_url(img: &crate::NotificationImage) -> Option<String> {
    let (fmt, bytes) = crate::image::resolve_in_memory_encoded(img)?;
    let global = js_sys::global();
    let blob_ctor = Reflect::get(&global, &JsValue::from_str("Blob"))
        .ok()?
        .dyn_into::<Function>()
        .ok()?;
    let url_obj = Reflect::get(&global, &JsValue::from_str("URL")).ok()?;
    let create_url = Reflect::get(&url_obj, &JsValue::from_str("createObjectURL"))
        .ok()?
        .dyn_into::<Function>()
        .ok()?;
    let arr = Uint8Array::new_from_slice(&bytes);
    let parts = Array::of1(arr.as_ref());
    let blob_opts = Object::new();
    Reflect::set(&blob_opts, &JsValue::from_str("type"), &JsValue::from_str(fmt.mime())).ok();
    let blob_args = Array::of2(parts.as_ref(), blob_opts.as_ref());
    let blob = Reflect::construct(&blob_ctor, &blob_args).ok()?;
    create_url.call1(&url_obj, &blob).ok()?.as_string()
}

fn revoke_blob_url(url: &str) {
    let global = js_sys::global();
    if let Ok(url_obj) = Reflect::get(&global, &JsValue::from_str("URL"))
        && let Ok(revoke) = Reflect::get(&url_obj, &JsValue::from_str("revokeObjectURL"))
            .and_then(JsCast::dyn_into::<Function>)
    {
        revoke.call1(&url_obj, &JsValue::from_str(url)).ok();
    }
}

fn build_options(
    opts: &WebNotificationOptions<'_>,
    icon_url: Option<&str>,
    image_url: Option<&str>,
) -> Object {
    let obj = Object::new();
    if let Some(body) = opts.body {
        Reflect::set(&obj, &JsValue::from_str("body"), &JsValue::from_str(body)).ok();
    }
    if let Some(tag) = opts.tag {
        Reflect::set(&obj, &JsValue::from_str("tag"), &JsValue::from_str(tag)).ok();
    }
    if let Some(icon) = icon_url {
        Reflect::set(&obj, &JsValue::from_str("icon"), &JsValue::from_str(icon)).ok();
    }
    if let Some(image) = image_url {
        Reflect::set(&obj, &JsValue::from_str("image"), &JsValue::from_str(image)).ok();
    }
    Reflect::set(
        &obj,
        &JsValue::from_str("silent"),
        &JsValue::from_bool(opts.silent),
    )
    .ok();
    Reflect::set(
        &obj,
        &JsValue::from_str("requireInteraction"),
        &JsValue::from_bool(opts.require_interaction),
    )
    .ok();
    obj
}

fn focus_window() {
    let Some(win) = window_object() else {
        return;
    };
    if let Ok(focus_fn) =
        Reflect::get(&win, &JsValue::from_str("focus")).and_then(JsCast::dyn_into::<Function>)
    {
        focus_fn.call0(&win).ok();
    }
}

pub(super) fn available() -> bool {
    notification_ctor().is_some()
}

pub(super) fn permission(cb: impl FnOnce(Permission) + Send + 'static) {
    let current = permission_now();
    crate::caught("a notification permission callback", (), || cb(current));
}

pub(super) fn request_permission(cb: impl FnOnce(Permission) + Send + 'static) {
    let Some(ctor) = notification_ctor() else {
        crate::caught("a notification permission callback", (), || {
            cb(Permission::Unavailable);
        });
        return;
    };
    let current = read_permission(&ctor);
    let Ok(req_fn) = Reflect::get(ctor.as_ref(), &JsValue::from_str("requestPermission"))
        .and_then(JsCast::dyn_into::<Function>)
    else {
        crate::caught("a notification permission callback", (), || cb(current));
        return;
    };
    let Ok(result) = req_fn.call0(ctor.as_ref()) else {
        let now = read_permission(&ctor);
        crate::caught("a notification permission callback", (), || cb(now));
        return;
    };
    let Ok(promise) = result.dyn_into::<Promise>() else {
        let now = read_permission(&ctor);
        crate::caught("a notification permission callback", (), || cb(now));
        return;
    };
    spawn_boxed(Box::pin(async move {
        let resolved = match JsFuture::from(promise).await {
            Ok(val) => web_format::permission_from_str(val.as_string().as_deref()),
            Err(_) => permission_now(),
        };
        if resolved != current {
            crate::deliver_permission(resolved);
        }
        crate::caught("a notification permission callback", (), || cb(resolved));
    }));
}

pub(super) fn post(n: &Notification) -> bool {
    let Some(ctor) = notification_ctor() else {
        return false;
    };
    if !web_format::should_post_for_permission(read_permission(&ctor)) {
        return false;
    }
    let opts = WebNotificationOptions::from_notification(n);
    let icon_url = n.avatar.as_ref().and_then(create_blob_url);
    let image_url = n.image.as_ref().and_then(create_blob_url);
    let mut object_urls = Vec::new();
    if let Some(ref url) = icon_url {
        object_urls.push(url.clone());
    }
    if let Some(ref url) = image_url {
        object_urls.push(url.clone());
    }
    let options_obj = build_options(&opts, icon_url.as_deref(), image_url.as_deref());
    let args = Array::of2(&JsValue::from_str(opts.title), &options_obj);
    let Ok(instance) = Reflect::construct(&ctor, &args) else {
        for url in &object_urls {
            revoke_blob_url(url);
        }
        return false;
    };

    let seq = TRACKED.with(|tracked| tracked.borrow_mut().alloc_seq());
    let mut pending_click = Some(web_format::click_from_notification(n));
    let on_click = Closure::<dyn FnMut(JsValue)>::new(move |_event: JsValue| {
        let _guard = CallbackGuard::enter();
        if let Some(click) = pending_click.take() {
            retire_seq(seq, true);
            focus_window();
            crate::deliver(click);
        }
    });
    let on_close = Closure::<dyn FnMut(JsValue)>::new(move |_event: JsValue| {
        let _guard = CallbackGuard::enter();
        retire_seq(seq, false);
    });
    let on_error = Closure::<dyn FnMut(JsValue)>::new(move |_event: JsValue| {
        let _guard = CallbackGuard::enter();
        retire_seq(seq, false);
    });

    Reflect::set(&instance, &JsValue::from_str("onclick"), on_click.as_ref()).ok();
    Reflect::set(&instance, &JsValue::from_str("onclose"), on_close.as_ref()).ok();
    Reflect::set(&instance, &JsValue::from_str("onerror"), on_error.as_ref()).ok();

    let (expiry_timer, on_expire) =
        if let Some(ms) = web_format::expiry_timeout_ms(n.expires_after) {
            let active = Rc::new(Cell::new(true));
            let cb_active = Rc::clone(&active);
            let cb = Closure::<dyn FnMut()>::new(move || {
                if !cb_active.replace(false) {
                    return;
                }
                let _guard = CallbackGuard::enter();
                retire_seq(seq, true);
            });
            let global = js_sys::global();
            let delay_ms = ms.min(i32::MAX as u32) as i32;
            match web_timers::set_timeout(global.as_ref(), cb.as_ref(), delay_ms) {
                Some(timer) => (Some((timer, active)), Some(cb)),
                None => (None, None),
            }
        } else {
            (None, None)
        };

    let handle = WebNotificationHandle {
        instance,
        detached: false,
        object_urls,
        expiry_timer,
        _on_click: on_click,
        _on_close: on_close,
        _on_error: on_error,
        on_expire,
    };

    let tag = opts.tag.map(str::to_owned);
    let outcome = TRACKED.with(|tracked| {
        tracked.borrow_mut().insert_with_meta(
            seq,
            n.id.clone(),
            n.group.clone(),
            n.title.clone(),
            tag,
            handle,
        )
    });
    // Replaced same-tag handles detach only (`close = false`) so the browser's replacement stays
    // visible; capacity-evicted handles detach and call `handle.close()` (`close = true`) so they
    // do not stay orphaned and unclosable on screen.
    outcome.retire_with(retire_handle);
    true
}

pub(super) fn remove(ids: &[&str]) {
    let removed = TRACKED.with(|tracked| tracked.borrow_mut().remove_ids(ids));
    for handle in removed {
        retire_handle(handle, true);
    }
}

pub(super) fn service_worker_container() -> Option<JsValue> {
    let global = js_sys::global();
    let nav = Reflect::get(&global, &JsValue::from_str("navigator")).ok()?;
    if nav.is_null() || nav.is_undefined() || !nav.is_object() {
        return None;
    }
    let sw = Reflect::get(&nav, &JsValue::from_str("serviceWorker")).ok()?;
    if sw.is_null() || sw.is_undefined() || !sw.is_object() {
        return None;
    }
    Some(sw)
}

fn service_worker_registration_promise() -> Option<Promise> {
    let sw = service_worker_container()?;
    let get_reg = Reflect::get(&sw, &JsValue::from_str("getRegistration"))
        .ok()?
        .dyn_into::<Function>()
        .ok()?;
    get_reg.call0(&sw).ok()?.dyn_into::<Promise>().ok()
}

pub(super) fn remove_group(group: &str) {
    if group.is_empty() {
        return;
    }
    let removed = TRACKED.with(|tracked| tracked.borrow_mut().remove_group(group));
    for handle in removed {
        retire_handle(handle, true);
    }
    if let Some(reg_promise) = service_worker_registration_promise() {
        let tag_filter = group.to_owned();
        spawn_boxed(Box::pin(async move {
            let Ok(reg) = JsFuture::from(reg_promise).await else {
                return;
            };
            if reg.is_null() || reg.is_undefined() || !reg.is_object() {
                return;
            }
            let Ok(get_notifs) = Reflect::get(&reg, &JsValue::from_str("getNotifications"))
                .and_then(JsCast::dyn_into::<Function>)
            else {
                return;
            };
            let filter = Object::new();
            Reflect::set(&filter, &JsValue::from_str("tag"), &JsValue::from_str(&tag_filter)).ok();
            let Ok(promise) = get_notifs.call1(&reg, &filter).and_then(JsCast::dyn_into::<Promise>) else {
                return;
            };
            let Ok(list_val) = JsFuture::from(promise).await else {
                return;
            };
            let Ok(list) = list_val.dyn_into::<Array>() else {
                return;
            };
            for i in 0..list.length() {
                let item = list.get(i);
                if let Ok(close_fn) = Reflect::get(&item, &JsValue::from_str("close"))
                    .and_then(JsCast::dyn_into::<Function>)
                {
                    close_fn.call0(&item).ok();
                }
            }
        }));
    }
}

pub(super) fn delivered(cb: impl FnOnce(Vec<DeliveredNotification>) + Send + 'static) {
    let mut list = TRACKED.with(|tracked| tracked.borrow().delivered());
    let Some(reg_promise) = service_worker_registration_promise() else {
        crate::caught("a delivered-notifications callback", (), || cb(list));
        return;
    };
    spawn_boxed(Box::pin(async move {
        if let Ok(reg) = JsFuture::from(reg_promise).await
            && !reg.is_null()
            && !reg.is_undefined()
            && reg.is_object()
            && let Ok(get_notifs) = Reflect::get(&reg, &JsValue::from_str("getNotifications"))
                .and_then(JsCast::dyn_into::<Function>)
            && let Ok(promise) = get_notifs.call0(&reg).and_then(JsCast::dyn_into::<Promise>)
            && let Ok(arr_val) = JsFuture::from(promise).await
            && let Ok(arr) = arr_val.dyn_into::<Array>()
        {
            for i in 0..arr.length() {
                let item = arr.get(i);
                let tag = Reflect::get(&item, &JsValue::from_str("tag"))
                    .ok()
                    .and_then(|v| v.as_string())
                    .filter(|s| !s.is_empty());
                let title = Reflect::get(&item, &JsValue::from_str("title"))
                    .ok()
                    .and_then(|v| v.as_string())
                    .unwrap_or_default();
                let id = tag.clone().unwrap_or_default();
                let already_tracked = !id.is_empty()
                    && list.iter().any(|existing| {
                        existing.id == id || existing.group.as_deref() == Some(id.as_str())
                    });
                if !already_tracked {
                    list.push(DeliveredNotification { id, group: tag, title });
                }
            }
        }
        crate::caught("a delivered-notifications callback", (), || cb(list));
    }));
}

pub(super) fn app_focused() -> bool {
    let Some(win) = window_object() else {
        return false;
    };
    let Ok(doc) = Reflect::get(&win, &JsValue::from_str("document")) else {
        return false;
    };
    if doc.is_null() || doc.is_undefined() || !doc.is_object() {
        return false;
    }
    let visibility_state = Reflect::get(&doc, &JsValue::from_str("visibilityState"))
        .ok()
        .and_then(|v| v.as_string());
    let has_focus = Reflect::get(&doc, &JsValue::from_str("hasFocus"))
        .and_then(JsCast::dyn_into::<Function>)
        .ok()
        .and_then(|f| f.call0(&doc).ok())
        .and_then(|v| v.as_bool());
    web_format::is_app_focused(visibility_state.as_deref(), has_focus)
}

pub(super) fn bring_to_front() {
    focus_window();
}
