//! Browser Notification API backend for `wasm32-unknown-unknown`.
//!
//! Uses `js_sys::Reflect` over `globalThis.Notification` so apps work across browsers without
//! extra `web-sys` feature flags, degrade cleanly to `false` / `Permission::Unavailable` in Web
//! Workers, restricted iframes, and insecure contexts, and track every `Closure` in a bounded
//! registry with deferred drop so closures never leak and never drop while executing on the JS
//! callback stack.

#![forbid(unsafe_code)]

use std::cell::{Cell, RefCell};

use js_sys::{Array, Function, Object, Promise, Reflect};
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::{JsFuture, spawn_local};

use super::web_format::{self, MAX_TRACKED_NOTIFICATIONS, WebNotificationOptions, WebTracker};
use super::{Notification, Permission};

struct WebNotificationHandle {
    instance: JsValue,
    detached: bool,
    // Held alive until `detach` clears `onclick`/`onclose`/`onerror` on `instance`.
    _on_click: Closure<dyn FnMut(JsValue)>,
    _on_close: Closure<dyn FnMut(JsValue)>,
    _on_error: Closure<dyn FnMut(JsValue)>,
}

impl WebNotificationHandle {
    fn detach(&mut self) {
        if self.detached {
            return;
        }
        self.detached = true;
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
            spawn_local(async {
                let drained = DEFERRED_DROPS.with(|queue| std::mem::take(&mut *queue.borrow_mut()));
                drop(drained);
            });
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

fn window_object() -> Option<JsValue> {
    let global = js_sys::global();
    let win = Reflect::get(&global, &JsValue::from_str("window")).ok()?;
    if win.is_null() || win.is_undefined() || !win.is_object() {
        return None;
    }
    Some(win)
}

fn notification_ctor() -> Option<Function> {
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

fn read_permission(ctor: &Function) -> Permission {
    let raw = Reflect::get(ctor.as_ref(), &JsValue::from_str("permission"))
        .ok()
        .and_then(|v| v.as_string());
    web_format::permission_from_str(raw.as_deref())
}

fn permission_now() -> Permission {
    notification_ctor().map_or(Permission::Unavailable, |ctor| read_permission(&ctor))
}

fn build_options(opts: &WebNotificationOptions<'_>) -> Object {
    let obj = Object::new();
    if let Some(body) = opts.body {
        Reflect::set(&obj, &JsValue::from_str("body"), &JsValue::from_str(body)).ok();
    }
    if let Some(tag) = opts.tag {
        Reflect::set(&obj, &JsValue::from_str("tag"), &JsValue::from_str(tag)).ok();
    }
    Reflect::set(
        &obj,
        &JsValue::from_str("silent"),
        &JsValue::from_bool(opts.silent),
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
    spawn_local(async move {
        let resolved = match JsFuture::from(promise).await {
            Ok(val) => web_format::permission_from_str(val.as_string().as_deref()),
            Err(_) => permission_now(),
        };
        if resolved != current {
            crate::deliver_permission(resolved);
        }
        crate::caught("a notification permission callback", (), || cb(resolved));
    });
}

pub(super) fn post(n: &Notification) -> bool {
    let Some(ctor) = notification_ctor() else {
        return false;
    };
    if !web_format::should_post_for_permission(read_permission(&ctor)) {
        return false;
    }
    let opts = WebNotificationOptions::from_notification(n);
    let options_obj = build_options(&opts);
    let args = Array::of2(&JsValue::from_str(opts.title), &options_obj);
    let Ok(instance) = Reflect::construct(&ctor, &args) else {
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

    let handle = WebNotificationHandle {
        instance,
        detached: false,
        _on_click: on_click,
        _on_close: on_close,
        _on_error: on_error,
    };

    let outcome = TRACKED.with(|tracked| tracked.borrow_mut().insert(seq, n.id.clone(), handle));
    for replaced in outcome.replaced {
        // The browser replaces notifications sharing `tag` in place; detach the superseded
        // closures without calling `close()` so the newly shown notification stays visible.
        retire_handle(replaced, false);
    }
    for evicted in outcome.evicted {
        retire_handle(evicted, false);
    }
    true
}

pub(super) fn remove(ids: &[&str]) {
    let removed = TRACKED.with(|tracked| tracked.borrow_mut().remove_ids(ids));
    for handle in removed {
        retire_handle(handle, true);
    }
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
