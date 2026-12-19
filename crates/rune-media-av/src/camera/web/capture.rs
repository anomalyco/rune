//! Live web camera capture via `navigator.mediaDevices.getUserMedia` into
//! [`NativeSurface`](crate::NativeSurface) through a detached `<video>` element.
//!
//! Uses a thread-local session map so `WebSessionHandle` remains `Send + Sync` without `unsafe`.

#![forbid(unsafe_code)]

use super::dom::{
    get_media_devices, get_tracks, get_user_media_fn, js_prop_str, stop_tracks, store_permission,
};
use super::{
    classify_get_user_media_error, classify_get_user_media_error_permission,
    fallback_poll_interval_ms, format_dom_error,
};
use crate::camera::{CameraConfig, CameraError, CaptureState, MediaPermission};
use crate::native_surface::NativeSurface;
use rune_core::HashMap;
use rune_core::web_promise::{JsFuture, spawn_local};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};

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
    on_error: Closure<dyn FnMut(web_sys::Event)>,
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
        self.media
            .remove_event_listener_with_callback("error", self.on_error.as_ref().unchecked_ref())
            .ok();
        clear_media_src(&self.media);
        let retained = std::mem::take(&mut self.initial_tracks);
        stop_tracks(&self.stream, &retained);
    }
}

thread_local! {
    // Keyed by session ID so `WebSessionHandle` stays `Send + Sync` without `unsafe`.
    static SESSIONS: RefCell<HashMap<u64, WebSession>> = RefCell::new(HashMap::default());
}

pub(in crate::camera) struct WebSessionHandle {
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
    err: CameraError,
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

fn record_permission_error(name: &str) {
    let perm = classify_get_user_media_error_permission(name);
    if matches!(perm, MediaPermission::Denied | MediaPermission::Restricted) {
        store_permission(perm);
    }
}

fn build_constraints(config: &CameraConfig) -> js_sys::Object {
    let video = if config.device_id.is_none()
        && config.width.is_none()
        && config.height.is_none()
        && config.fps.is_none()
    {
        JsValue::TRUE
    } else {
        let obj = js_sys::Object::new();
        if let Some(ref id) = config.device_id {
            let dev = js_sys::Object::new();
            js_sys::Reflect::set(&dev, &JsValue::from_str("exact"), &JsValue::from_str(id)).ok();
            js_sys::Reflect::set(&obj, &JsValue::from_str("deviceId"), &dev).ok();
        }
        if let Some(width) = config.width {
            let dim = js_sys::Object::new();
            js_sys::Reflect::set(
                &dim,
                &JsValue::from_str("ideal"),
                &JsValue::from_f64(f64::from(width)),
            )
            .ok();
            js_sys::Reflect::set(&obj, &JsValue::from_str("width"), &dim).ok();
        }
        if let Some(height) = config.height {
            let dim = js_sys::Object::new();
            js_sys::Reflect::set(
                &dim,
                &JsValue::from_str("ideal"),
                &JsValue::from_f64(f64::from(height)),
            )
            .ok();
            js_sys::Reflect::set(&obj, &JsValue::from_str("height"), &dim).ok();
        }
        if let Some(fps) = config.fps {
            let fr = js_sys::Object::new();
            let val = JsValue::from_f64(f64::from(fps));
            js_sys::Reflect::set(&fr, &JsValue::from_str("ideal"), &val).ok();
            js_sys::Reflect::set(&fr, &JsValue::from_str("max"), &val).ok();
            js_sys::Reflect::set(&obj, &JsValue::from_str("frameRate"), &fr).ok();
        }
        obj.into()
    };
    let constraints = js_sys::Object::new();
    js_sys::Reflect::set(&constraints, &JsValue::from_str("video"), &video).ok();
    js_sys::Reflect::set(&constraints, &JsValue::from_str("audio"), &JsValue::FALSE).ok();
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
    fps: Option<u32>,
    surface: NativeSurface,
    capture_state: &Arc<CaptureState>,
) -> Result<ActiveWebSession, CameraError> {
    let window = web_sys::window()
        .ok_or_else(|| CameraError::Unsupported("browser window is unavailable".into()))?;
    let document = window
        .document()
        .ok_or_else(|| CameraError::Unsupported("browser document is unavailable".into()))?;
    let el = document
        .create_element("video")
        .map_err(|_| CameraError::Backend("couldn't create detached <video> element".into()))?;
    let media: web_sys::HtmlMediaElement = el
        .dyn_into()
        .map_err(|_| CameraError::Backend("created <video> is not an HTMLMediaElement".into()))?;
    media.set_muted(true);
    media.set_default_muted(true);

    let video: web_sys::HtmlVideoElement = media
        .clone()
        .dyn_into()
        .map_err(|_| CameraError::Backend("created <video> is not an HTMLVideoElement".into()))?;
    video.set_attribute("playsinline", "").ok();
    js_sys::Reflect::set(
        video.as_ref(),
        &JsValue::from_str("playsInline"),
        &JsValue::TRUE,
    )
    .ok();
    js_sys::Reflect::set(media.as_ref(), &JsValue::from_str("srcObject"), &stream)
        .map_err(|_| CameraError::Backend("couldn't bind MediaStream to <video>".into()))?;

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
                    CameraError::Backend(
                        "couldn't re-register requestVideoFrameCallback for camera".into(),
                    ),
                    true,
                );
            }
        });
        if !arm_rvfc(&video, &cb, &rvfc_handle) {
            clear_media_src(&media);
            return Err(CameraError::Backend(
                "couldn't register requestVideoFrameCallback for camera".into(),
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
                CameraError::Backend("couldn't register polling timer for camera".into())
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

    let detached_err = Rc::clone(&detached);
    let state_err = Arc::clone(capture_state);
    let media_err = media.clone();
    let on_error = Closure::<dyn FnMut(web_sys::Event)>::new(move |_ev: web_sys::Event| {
        if detached_err.get() {
            return;
        }
        let msg = media_err.error().map_or_else(String::new, |err| {
            let detail = err.message();
            if detail.trim().is_empty() {
                format!("media error code {}", err.code())
            } else {
                detail
            }
        });
        // Defer removal to the next microtask so this closure is never dropped while active and
        // teardown never runs inside a `SESSIONS` `RefCell` borrow.
        fail_web_session(
            session_id,
            &detached_err,
            &state_err,
            CameraError::Backend(format_dom_error("camera playback failed", &msg)),
            true,
        );
    });
    media
        .add_event_listener_with_callback("error", on_error.as_ref().unchecked_ref())
        .ok();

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
        on_error,
    };

    // Dropping `active` on error cleans up callbacks, listeners, `srcObject`, and tracks.
    let play_promise = active.media.play().map_err(|err| {
        let msg = js_prop_str(&err, "message");
        CameraError::Backend(format_dom_error("couldn't start camera playback", &msg))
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
                CameraError::Backend(format_dom_error("camera playback failed", &msg)),
                false,
            );
        }
    });

    push_video_frame(&active.video, &active.media, &surface, &frame_seq);
    Ok(active)
}

pub(in crate::camera) fn start(
    config: &CameraConfig,
    surface: &NativeSurface,
    state: Arc<CaptureState>,
) -> Result<WebSessionHandle, CameraError> {
    let Some(media_devices) = get_media_devices() else {
        store_permission(MediaPermission::Restricted);
        return Err(CameraError::Unsupported(
            "navigator.mediaDevices.getUserMedia is unavailable".into(),
        ));
    };
    let Some(get_user_media) = get_user_media_fn(&media_devices) else {
        store_permission(MediaPermission::Restricted);
        return Err(CameraError::Unsupported(
            "navigator.mediaDevices.getUserMedia is unavailable".into(),
        ));
    };

    let constraints = build_constraints(config);
    // Invoke synchronously inside `start` to preserve browser transient user activation.
    let promise = get_user_media
        .call1(&media_devices, &constraints)
        .map_err(|err| {
            let name = js_prop_str(&err, "name");
            let msg = js_prop_str(&err, "message");
            record_permission_error(&name);
            classify_get_user_media_error(&name, &msg)
        })?
        .dyn_into::<js_sys::Promise>()
        .map_err(|_| CameraError::Backend("getUserMedia did not return a Promise".into()))?;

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
                                    if matches!(map.get(&session_id), Some(WebSession::Pending)) {
                                        map.remove(&session_id);
                                    }
                                    Some(active)
                                }
                            })
                            .ok()
                            .flatten();
                        // Drop outside `SESSIONS`'s `RefCell` borrow.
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
                    record_permission_error(&name);
                    state.fail(classify_get_user_media_error(&name, &msg));
                }
            }
        }
    });

    Ok(WebSessionHandle { id: session_id })
}

pub(in crate::camera) fn media_stream(handle: &WebSessionHandle) -> Option<JsValue> {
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
