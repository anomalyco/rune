//! Web (`wasm32-unknown-unknown`, without `atomics`, `web-video`) screen capture via
//! `navigator.mediaDevices.getDisplayMedia`, accessed through `js_sys::Reflect` so zero extra
//! `web-sys` features or `unsafe` blocks are required.

#![forbid(unsafe_code)]

use super::{MediaPermission, ScreenCaptureError};

fn format_dom_error(base: &str, message: &str) -> String {
    let detail = message.trim();
    if detail.is_empty() {
        base.to_owned()
    } else {
        format!("{base}: {detail}")
    }
}

/// Maps a rejected `getDisplayMedia` `DOMException.name` to a cached permission transition, when
/// the failure reflects an explicit permission or security decision.
pub(super) fn classify_display_media_permission(name: &str) -> Option<MediaPermission> {
    match name.trim() {
        "NotAllowedError" | "PermissionDeniedError" => Some(MediaPermission::Denied),
        "SecurityError" => Some(MediaPermission::Restricted),
        _ => None,
    }
}

/// Maps a rejected `getDisplayMedia` `DOMException` `name` and `message` to a structured
/// [`ScreenCaptureError`].
pub(super) fn classify_display_media_error(name: &str, message: &str) -> ScreenCaptureError {
    match name.trim() {
        "AbortError" => {
            ScreenCaptureError::Cancelled(format_dom_error("screen picker was cancelled", message))
        }
        "NotAllowedError" | "PermissionDeniedError" => ScreenCaptureError::PermissionDenied(
            format_dom_error("screen capture permission was denied", message),
        ),
        "SecurityError" => ScreenCaptureError::PermissionDenied(format_dom_error(
            "screen capture requires a secure context",
            message,
        )),
        "NotFoundError" => ScreenCaptureError::SourceNotFound(format_dom_error(
            "no shareable screen source is available",
            message,
        )),
        _ => {
            ScreenCaptureError::Backend(format_dom_error("couldn't start screen capture", message))
        }
    }
}

/// Maps `show_cursor` to the W3C `DisplayMediaStreamOptions.video.cursor` string hint.
pub(super) const fn cursor_constraint(show_cursor: bool) -> &'static str {
    if show_cursor { "always" } else { "never" }
}

/// Maps `exclude_self` to the W3C `DisplayMediaStreamOptions.selfBrowserSurface` string hint.
pub(super) const fn self_surface_constraint(exclude_self: bool) -> &'static str {
    if exclude_self { "exclude" } else { "include" }
}

/// Fallback polling interval in milliseconds when `HTMLVideoElement.requestVideoFrameCallback` is
/// unavailable.
pub(super) fn fallback_poll_interval_ms(fps: u32) -> i32 {
    (1000 / fps.clamp(1, 60)).max(16) as i32
}

#[cfg(all(
    target_arch = "wasm32",
    target_os = "unknown",
    not(target_feature = "atomics"),
    feature = "web-video"
))]
mod dom {
    use super::{
        classify_display_media_error, classify_display_media_permission, cursor_constraint,
        fallback_poll_interval_ms, format_dom_error, self_surface_constraint,
    };
    use crate::native_surface::NativeSurface;
    use crate::screen::{
        ActiveBackend, CaptureState, ListCallback, MediaPermission, PermissionCallback,
        ScreenCaptureConfig, ScreenCaptureError, ScreenListOptions, ScreenPickerKind, ScreenTarget,
        ThumbnailCallback,
    };
    use rune_core::HashMap;
    use rune_core::web_promise::{JsFuture, spawn_local};
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
    use wasm_bindgen::closure::Closure;
    use wasm_bindgen::{JsCast, JsValue};

    pub(in crate::screen) const IS_SUPPORTED: bool = true;
    pub(in crate::screen) const PICKER_KIND: ScreenPickerKind = ScreenPickerKind::SystemOwned;

    const PERM_UNDETERMINED: u8 = 0;
    const PERM_GRANTED: u8 = 1;
    const PERM_DENIED: u8 = 2;
    const PERM_RESTRICTED: u8 = 3;

    static CACHED_PERMISSION: AtomicU8 = AtomicU8::new(PERM_UNDETERMINED);
    static NEXT_SESSION_ID: AtomicU64 = AtomicU64::new(1);

    type RvfcSlot = Rc<RefCell<Option<Closure<dyn FnMut(f64, JsValue)>>>>;

    enum WebSession {
        Pending,
        Active(ActiveWebSession),
    }

    struct ActiveWebSession {
        stream: JsValue,
        initial_tracks: Vec<JsValue>,
        media: web_sys::HtmlMediaElement,
        video: web_sys::HtmlVideoElement,
        detached: Rc<Cell<bool>>,
        rvfc_handle: Rc<Cell<Option<u32>>>,
        _rvfc_slot: RvfcSlot,
        poll_handle: Option<(i32, Closure<dyn FnMut()>)>,
        on_ended: Closure<dyn FnMut(web_sys::Event)>,
        ended_targets: Vec<(web_sys::EventTarget, &'static str)>,
    }

    fn clear_media_src(media: &web_sys::HtmlMediaElement) {
        media.pause().ok();
        js_sys::Reflect::set(
            media.as_ref(),
            &JsValue::from_str("srcObject"),
            &JsValue::NULL,
        )
        .ok();
        media.load();
    }

    impl Drop for ActiveWebSession {
        fn drop(&mut self) {
            self.detached.set(true);
            cancel_rvfc(&self.video, &self.rvfc_handle);
            if let Some((handle, _cb)) = self.poll_handle.take()
                && let Some(window) = web_sys::window()
            {
                window.clear_interval_with_handle(handle);
            }
            let cb_fn: &js_sys::Function = self.on_ended.as_ref().unchecked_ref();
            for (target, event) in self.ended_targets.drain(..) {
                target
                    .remove_event_listener_with_callback(event, cb_fn)
                    .ok();
            }
            clear_media_src(&self.media);
            let retained = std::mem::take(&mut self.initial_tracks);
            stop_tracks(&self.stream, &retained);
        }
    }

    thread_local! {
        // Keyed by session ID so `WebSessionHandle` stays `Send + Sync` without `unsafe`.
        static SESSIONS: RefCell<HashMap<u64, WebSession>> = RefCell::new(HashMap::default());
    }

    pub(in crate::screen) struct WebSessionHandle {
        id: u64,
    }

    impl Drop for WebSessionHandle {
        fn drop(&mut self) {
            remove_session(self.id);
        }
    }

    fn remove_session(id: u64) {
        let removed = SESSIONS
            .try_with(|map| map.borrow_mut().remove(&id))
            .ok()
            .flatten();
        // Drop outside `SESSIONS`'s `RefCell` borrow so synchronous DOM events cannot re-enter.
        drop(removed);
    }

    fn fail_web_session(
        session_id: u64,
        detached: &Cell<bool>,
        state: &CaptureState,
        err: ScreenCaptureError,
        defer_remove: bool,
    ) {
        if detached.replace(true) || state.is_stopped() {
            return;
        }
        state.fail(err);
        if defer_remove {
            spawn_local(async move {
                remove_session(session_id);
            });
        } else {
            remove_session(session_id);
        }
    }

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

    fn get_display_media_fn() -> Option<(JsValue, js_sys::Function)> {
        let window = web_sys::window()?;
        let navigator = js_sys::Reflect::get(window.as_ref(), &JsValue::from_str("navigator"))
            .ok()
            .filter(|v| !v.is_null() && !v.is_undefined())?;
        let media_devices = js_sys::Reflect::get(&navigator, &JsValue::from_str("mediaDevices"))
            .ok()
            .filter(|v| !v.is_null() && !v.is_undefined())?;
        let func = js_sys::Reflect::get(&media_devices, &JsValue::from_str("getDisplayMedia"))
            .ok()?
            .dyn_into::<js_sys::Function>()
            .ok()?;
        Some((media_devices, func))
    }

    fn js_prop_str(obj: &JsValue, key: &str) -> String {
        js_sys::Reflect::get(obj, &JsValue::from_str(key))
            .ok()
            .and_then(|v| v.as_string())
            .unwrap_or_default()
    }

    fn get_tracks(stream: &JsValue, method: &str) -> Vec<JsValue> {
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
        let len = arr.length();
        (0..len).map(|idx| arr.get(idx)).collect()
    }

    fn stop_track(track: &JsValue) {
        if let Ok(stop) = js_sys::Reflect::get(track, &JsValue::from_str("stop"))
            && let Ok(stop) = stop.dyn_into::<js_sys::Function>()
        {
            stop.call0(track).ok();
        }
    }

    fn stop_tracks(stream: &JsValue, retained: &[JsValue]) {
        for track in retained {
            stop_track(track);
        }
        for track in get_tracks(stream, "getTracks") {
            stop_track(&track);
        }
    }

    fn build_constraints(config: &ScreenCaptureConfig) -> js_sys::Object {
        let frame_rate = js_sys::Object::new();
        let fps = JsValue::from_f64(f64::from(config.fps));
        js_sys::Reflect::set(&frame_rate, &JsValue::from_str("ideal"), &fps).ok();
        js_sys::Reflect::set(&frame_rate, &JsValue::from_str("max"), &fps).ok();

        let video = js_sys::Object::new();
        js_sys::Reflect::set(&video, &JsValue::from_str("frameRate"), &frame_rate).ok();
        js_sys::Reflect::set(
            &video,
            &JsValue::from_str("cursor"),
            &JsValue::from_str(cursor_constraint(config.show_cursor)),
        )
        .ok();

        let constraints = js_sys::Object::new();
        js_sys::Reflect::set(&constraints, &JsValue::from_str("video"), &video).ok();
        js_sys::Reflect::set(&constraints, &JsValue::from_str("audio"), &JsValue::FALSE).ok();
        js_sys::Reflect::set(
            &constraints,
            &JsValue::from_str("selfBrowserSurface"),
            &JsValue::from_str(self_surface_constraint(config.exclude_self)),
        )
        .ok();
        constraints
    }

    fn has_rvfc(video: &web_sys::HtmlVideoElement) -> bool {
        js_sys::Reflect::get(
            video.as_ref(),
            &JsValue::from_str("requestVideoFrameCallback"),
        )
        .is_ok_and(|v| v.is_function())
    }

    fn arm_rvfc(
        video: &web_sys::HtmlVideoElement,
        cb: &Closure<dyn FnMut(f64, JsValue)>,
        handle: &Cell<Option<u32>>,
    ) -> bool {
        if handle.get().is_some() {
            return true;
        }
        let Some(func) = js_sys::Reflect::get(
            video.as_ref(),
            &JsValue::from_str("requestVideoFrameCallback"),
        )
        .ok()
        .and_then(|v| v.dyn_into::<js_sys::Function>().ok()) else {
            return false;
        };
        let Ok(id) = func.call1(video.as_ref(), cb.as_ref()) else {
            return false;
        };
        let Some(num) = id.as_f64().filter(|n| n.is_finite()) else {
            return false;
        };
        handle.set(Some(num as u32));
        true
    }

    fn cancel_rvfc(video: &web_sys::HtmlVideoElement, handle: &Cell<Option<u32>>) {
        let Some(id) = handle.take() else {
            return;
        };
        if let Some(func) = js_sys::Reflect::get(
            video.as_ref(),
            &JsValue::from_str("cancelVideoFrameCallback"),
        )
        .ok()
        .and_then(|v| v.dyn_into::<js_sys::Function>().ok())
        {
            func.call1(video.as_ref(), &JsValue::from_f64(f64::from(id)))
                .ok();
        }
    }

    fn push_video_frame(
        video: &web_sys::HtmlVideoElement,
        media: &web_sys::HtmlMediaElement,
        surface: &NativeSurface,
        frame_seq: &Cell<u64>,
    ) {
        // `HAVE_CURRENT_DATA` (2) guarantees at least one decoded frame is ready.
        if media.ready_state() < 2 {
            return;
        }
        let width = video.video_width();
        let height = video.video_height();
        if width == 0 || height == 0 {
            return;
        }
        let next = frame_seq.get().wrapping_add(1);
        frame_seq.set(next);
        if let Ok(Some(wake)) = surface.push_web_video(video.clone(), [width, height], next) {
            wake();
        }
    }

    fn attach_stream(
        session_id: u64,
        stream: JsValue,
        initial_tracks: Vec<JsValue>,
        fps: u32,
        surface: NativeSurface,
        capture_state: &Arc<CaptureState>,
    ) -> Result<ActiveWebSession, ScreenCaptureError> {
        let window = web_sys::window().ok_or_else(|| {
            ScreenCaptureError::Unsupported("browser window is unavailable".into())
        })?;
        let document = window.document().ok_or_else(|| {
            ScreenCaptureError::Unsupported("browser document is unavailable".into())
        })?;
        let el = document.create_element("video").map_err(|_| {
            ScreenCaptureError::Backend("couldn't create detached <video> element".into())
        })?;
        let media: web_sys::HtmlMediaElement = el.dyn_into().map_err(|_| {
            ScreenCaptureError::Backend("created <video> is not an HTMLMediaElement".into())
        })?;
        media.set_muted(true);
        media.set_default_muted(true);

        let video: web_sys::HtmlVideoElement = media.clone().dyn_into().map_err(|_| {
            ScreenCaptureError::Backend("created <video> is not an HTMLVideoElement".into())
        })?;
        video.set_attribute("playsinline", "").ok();
        js_sys::Reflect::set(
            video.as_ref(),
            &JsValue::from_str("playsInline"),
            &JsValue::TRUE,
        )
        .ok();
        js_sys::Reflect::set(media.as_ref(), &JsValue::from_str("srcObject"), &stream).map_err(
            |_| ScreenCaptureError::Backend("couldn't bind MediaStream to <video>".into()),
        )?;

        let detached = Rc::new(Cell::new(false));
        let rvfc_handle = Rc::new(Cell::new(None));
        let rvfc_slot: RvfcSlot = Rc::new(RefCell::new(None));
        let frame_seq = Rc::new(Cell::new(0u64));

        let poll_handle = if has_rvfc(&video) {
            let detached_c = Rc::clone(&detached);
            let state_c = Arc::clone(capture_state);
            let video_c = video.clone();
            let media_c = media.clone();
            let surface_c = surface.clone();
            let seq_c = Rc::clone(&frame_seq);
            let handle_c = Rc::clone(&rvfc_handle);
            let slot_weak = Rc::downgrade(&rvfc_slot);
            let cb = Closure::<dyn FnMut(f64, JsValue)>::new(move |_now: f64, _meta: JsValue| {
                if detached_c.get() {
                    return;
                }
                handle_c.set(None);
                push_video_frame(&video_c, &media_c, &surface_c, &seq_c);
                if detached_c.get() {
                    return;
                }
                let armed = slot_weak
                    .upgrade()
                    .and_then(|slot| {
                        let guard = slot.try_borrow().ok()?;
                        let cb_ref = guard.as_ref()?;
                        Some(arm_rvfc(&video_c, cb_ref, &handle_c))
                    })
                    .unwrap_or(false);
                if !armed {
                    fail_web_session(
                        session_id,
                        &detached_c,
                        &state_c,
                        ScreenCaptureError::Backend(
                            "couldn't re-register requestVideoFrameCallback for screen capture"
                                .into(),
                        ),
                        true,
                    );
                }
            });
            if !arm_rvfc(&video, &cb, &rvfc_handle) {
                clear_media_src(&media);
                return Err(ScreenCaptureError::Backend(
                    "couldn't register requestVideoFrameCallback for screen capture".into(),
                ));
            }
            *rvfc_slot.borrow_mut() = Some(cb);
            None
        } else {
            let detached_c = Rc::clone(&detached);
            let video_c = video.clone();
            let media_c = media.clone();
            let surface_c = surface.clone();
            let seq_c = Rc::clone(&frame_seq);
            let cb = Closure::<dyn FnMut()>::new(move || {
                if detached_c.get() {
                    return;
                }
                push_video_frame(&video_c, &media_c, &surface_c, &seq_c);
            });
            let id = window
                .set_interval_with_callback_and_timeout_and_arguments_0(
                    cb.as_ref().unchecked_ref(),
                    fallback_poll_interval_ms(fps),
                )
                .map_err(|_| {
                    clear_media_src(&media);
                    ScreenCaptureError::Backend(
                        "couldn't register polling timer for screen capture".into(),
                    )
                })?;
            Some((id, cb))
        };

        let detached_end = Rc::clone(&detached);
        let state_end = Arc::clone(capture_state);
        let on_ended = Closure::<dyn FnMut(web_sys::Event)>::new(move |_ev: web_sys::Event| {
            if detached_end.replace(true) {
                return;
            }
            state_end.mark_stopped();
            // Defer removal to the next microtask so this closure is never dropped while active.
            spawn_local(async move {
                remove_session(session_id);
            });
        });

        let mut ended_targets = Vec::new();
        let cb_fn: &js_sys::Function = on_ended.as_ref().unchecked_ref();
        if let Some(target) = stream.dyn_ref::<web_sys::EventTarget>() {
            target
                .add_event_listener_with_callback("inactive", cb_fn)
                .ok();
            ended_targets.push((target.clone(), "inactive"));
        }
        for track in get_tracks(&stream, "getVideoTracks") {
            if let Some(target) = track.dyn_ref::<web_sys::EventTarget>() {
                target.add_event_listener_with_callback("ended", cb_fn).ok();
                ended_targets.push((target.clone(), "ended"));
            }
        }

        let active = ActiveWebSession {
            stream,
            initial_tracks,
            media,
            video,
            detached,
            rvfc_handle,
            _rvfc_slot: rvfc_slot,
            poll_handle,
            on_ended,
            ended_targets,
        };

        // Dropping `active` on error cleans up callbacks, listeners, `srcObject`, and tracks.
        let play_promise = active.media.play().map_err(|err| {
            let msg = js_prop_str(&err, "message");
            ScreenCaptureError::Backend(format_dom_error(
                "couldn't start screen capture playback",
                &msg,
            ))
        })?;
        let detached_play = Rc::clone(&active.detached);
        let state_play = Arc::clone(capture_state);
        spawn_local(async move {
            if let Err(err) = JsFuture::from(play_promise).await {
                let msg = js_prop_str(&err, "message");
                fail_web_session(
                    session_id,
                    &detached_play,
                    &state_play,
                    ScreenCaptureError::Backend(format_dom_error(
                        "screen capture playback failed",
                        &msg,
                    )),
                    false,
                );
            }
        });

        push_video_frame(&active.video, &active.media, &surface, &frame_seq);
        Ok(active)
    }

    pub(in crate::screen) fn permission() -> MediaPermission {
        if get_display_media_fn().is_none() {
            store_permission(MediaPermission::Restricted);
            return MediaPermission::Restricted;
        }
        load_permission()
    }

    pub(in crate::screen) fn request_permission(callback: PermissionCallback) {
        // Browsers tie screen-capture permission to `getDisplayMedia`'s interactive picker;
        // report current state without popping an extra picker dialog whose stream is discarded.
        callback(permission());
    }

    pub(in crate::screen) fn list(_options: ScreenListOptions, callback: ListCallback) {
        callback(Vec::new());
    }

    pub(in crate::screen) fn thumbnail(
        _source_id: &str,
        _max_size: u32,
        callback: ThumbnailCallback,
    ) {
        callback(None);
    }

    pub(in crate::screen) fn start(
        target: &ScreenTarget,
        config: &ScreenCaptureConfig,
        surface: &NativeSurface,
        state: Arc<CaptureState>,
    ) -> Result<ActiveBackend, ScreenCaptureError> {
        if !matches!(target, ScreenTarget::SystemPicker) {
            return Err(ScreenCaptureError::Unsupported(
                "browser screen capture requires ScreenTarget::SystemPicker".into(),
            ));
        }
        let Some((media_devices, get_display_media)) = get_display_media_fn() else {
            store_permission(MediaPermission::Restricted);
            return Err(ScreenCaptureError::Unsupported(
                "navigator.mediaDevices.getDisplayMedia is unavailable".into(),
            ));
        };

        let constraints = build_constraints(config);
        // Invoke synchronously inside `start` to preserve browser transient user activation.
        let promise = get_display_media
            .call1(&media_devices, &constraints)
            .map_err(|err| {
                let name = js_prop_str(&err, "name");
                let msg = js_prop_str(&err, "message");
                if let Some(perm) = classify_display_media_permission(&name) {
                    store_permission(perm);
                }
                classify_display_media_error(&name, &msg)
            })?
            .dyn_into::<js_sys::Promise>()
            .map_err(|_| {
                ScreenCaptureError::Backend("getDisplayMedia did not return a Promise".into())
            })?;

        let session_id = NEXT_SESSION_ID.fetch_add(1, Ordering::Relaxed);
        SESSIONS
            .try_with(|map| {
                map.borrow_mut().insert(session_id, WebSession::Pending);
            })
            .ok();

        let surface = surface.clone();
        let fps = config.fps;
        spawn_local(async move {
            match JsFuture::from(promise).await {
                Ok(stream) => {
                    let initial_tracks = get_tracks(&stream, "getTracks");
                    let still_pending = !state.is_stopped()
                        && SESSIONS
                            .try_with(|map| {
                                matches!(map.borrow().get(&session_id), Some(WebSession::Pending))
                            })
                            .unwrap_or(false);
                    if !still_pending {
                        remove_session(session_id);
                        stop_tracks(&stream, &initial_tracks);
                        return;
                    }
                    store_permission(MediaPermission::Granted);
                    match attach_stream(
                        session_id,
                        stream.clone(),
                        initial_tracks.clone(),
                        fps,
                        surface,
                        &state,
                    ) {
                        Ok(active) => {
                            let replaced = SESSIONS
                                .try_with(|map| {
                                    let mut map = map.borrow_mut();
                                    if !state.is_stopped()
                                        && matches!(map.get(&session_id), Some(WebSession::Pending))
                                    {
                                        map.insert(session_id, WebSession::Active(active));
                                        None
                                    } else {
                                        if matches!(map.get(&session_id), Some(WebSession::Pending))
                                        {
                                            map.remove(&session_id);
                                        }
                                        Some(active)
                                    }
                                })
                                .ok()
                                .flatten();
                            drop(replaced);
                        }
                        Err(err) => {
                            remove_session(session_id);
                            stop_tracks(&stream, &initial_tracks);
                            if !state.is_stopped() {
                                state.fail(err);
                            }
                        }
                    }
                }
                Err(err) => {
                    remove_session(session_id);
                    if !state.is_stopped() {
                        let name = js_prop_str(&err, "name");
                        let msg = js_prop_str(&err, "message");
                        if let Some(perm) = classify_display_media_permission(&name) {
                            store_permission(perm);
                        }
                        state.fail(classify_display_media_error(&name, &msg));
                    }
                }
            }
        });

        Ok(ActiveBackend::Web(WebSessionHandle { id: session_id }))
    }

    pub(in crate::screen) fn media_stream(handle: &WebSessionHandle) -> Option<JsValue> {
        SESSIONS
            .try_with(|map| match map.borrow().get(&handle.id) {
                Some(WebSession::Active(active)) if !active.detached.get() => {
                    Some(active.stream.clone())
                }
                _ => None,
            })
            .ok()
            .flatten()
    }
}

#[cfg(all(
    target_arch = "wasm32",
    target_os = "unknown",
    not(target_feature = "atomics"),
    feature = "web-video"
))]
pub(super) use dom::{
    IS_SUPPORTED, PICKER_KIND, WebSessionHandle, list, media_stream, permission,
    request_permission, start, thumbnail,
};
