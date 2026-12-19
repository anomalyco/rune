//! Live browser `MediaStream` helpers for `video::web` (`Player::web_media_stream`).
//!
//! All `MediaStream`, `MediaStreamTrack`, and `HTMLMediaElement.srcObject` access goes through
//! `js_sys::Reflect` so no extra `web-sys` features are required. Listeners are registered with
//! `addEventListener` / `removeEventListener` (never overwriting caller `on*` handlers), and
//! teardown never calls `MediaStreamTrack.stop()`.

use super::super::Shared;
use super::state::{
    LIVE_LIVENESS_POLL, StreamProbe, StreamTrackSnapshot, evaluate_stream_ended,
    validate_initial_stream_tracks, validate_media_stream_probe,
};
use rune_core::time::web_timers::{self, WebTimerCancel};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::{Arc, TryLockError, Weak};
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};

/// Upper bound when scanning `MediaStream` track arrays from JS reflection.
const MAX_STREAM_TRACKS: u32 = 256;

const STREAM_EVENTS: &[&str] = &["inactive", "addtrack", "removetrack"];

/// Retains a live browser `MediaStream` handle across lazy `<video>` creation.
#[derive(Default)]
pub(super) enum LiveStreamSlot {
    /// Regular URL, file, or in-memory byte-stream player.
    #[default]
    None,
    /// Validated `MediaStream` waiting to bind or currently bound via `srcObject`.
    Live(JsValue),
    /// Live stream released after validation failure, terminal failure, or ending before attach;
    /// keeps the player identified as a live stream so it never falls back to `src`.
    Closed,
}

impl LiveStreamSlot {
    pub(super) fn is_live_stream(&self) -> bool {
        !matches!(self, Self::None)
    }

    pub(super) fn stream(&self) -> Option<JsValue> {
        match self {
            Self::Live(stream) => Some(stream.clone()),
            Self::None | Self::Closed => None,
        }
    }

    pub(super) fn is_ended(&self) -> bool {
        match self {
            Self::Live(stream) => is_stream_ended_value(stream),
            Self::None | Self::Closed => false,
        }
    }

    /// Drops the retained JS handle without stopping any `MediaStreamTrack`.
    pub(super) fn close(&mut self) {
        if matches!(self, Self::Live(_)) {
            *self = Self::Closed;
        }
    }
}

/// Validates that `stream` is a non-null browser `MediaStream` with at least one live video
/// track (`readyState == "live"`).
pub(super) fn validate_stream(stream: &JsValue) -> Result<(), &'static str> {
    validate_media_stream_probe(probe_stream(stream))?;
    validate_initial_stream_tracks(stream_track_snapshot(stream))
}

fn probe_stream(stream: &JsValue) -> StreamProbe {
    let is_object = !stream.is_null() && !stream.is_undefined() && stream.is_object();
    if !is_object {
        return StreamProbe {
            is_object: false,
            is_instance: None,
            has_get_video_tracks: false,
            has_active_bool: false,
        };
    }
    let is_instance = web_sys::window()
        .and_then(|w| js_sys::Reflect::get(w.as_ref(), &JsValue::from_str("MediaStream")).ok())
        .filter(|ctor| !ctor.is_null() && !ctor.is_undefined() && ctor.is_function())
        .and_then(|ctor| js_sys::Reflect::get(&ctor, &JsValue::from_str("prototype")).ok())
        .filter(|proto| !proto.is_null() && !proto.is_undefined() && proto.is_object())
        .and_then(|proto| {
            let check = js_sys::Reflect::get(&proto, &JsValue::from_str("isPrototypeOf"))
                .ok()?
                .dyn_into::<js_sys::Function>()
                .ok()?;
            check.call1(&proto, stream).ok()?.as_bool()
        });
    let has_get_video_tracks = js_sys::Reflect::get(stream, &JsValue::from_str("getVideoTracks"))
        .is_ok_and(|v| v.is_function());
    let has_active_bool = js_sys::Reflect::get(stream, &JsValue::from_str("active"))
        .is_ok_and(|v| v.as_bool().is_some());
    StreamProbe {
        is_object,
        is_instance,
        has_get_video_tracks,
        has_active_bool,
    }
}

/// Binds `stream` to `media.srcObject`.
pub(super) fn bind_src_object(
    media: &web_sys::HtmlMediaElement,
    stream: &JsValue,
) -> Result<(), String> {
    match js_sys::Reflect::set(media.as_ref(), &JsValue::from_str("srcObject"), stream) {
        Ok(true) => Ok(()),
        Ok(false) => Err("failed to assign <video>.srcObject for MediaStream".to_owned()),
        Err(err) => Err(format!(
            "failed to assign <video>.srcObject for MediaStream: {err:?}"
        )),
    }
}

/// Clears `media.srcObject = null` without stopping any `MediaStreamTrack`.
pub(super) fn clear_src_object(media: &web_sys::HtmlMediaElement) {
    js_sys::Reflect::set(
        media.as_ref(),
        &JsValue::from_str("srcObject"),
        &JsValue::NULL,
    )
    .ok();
}

/// Returns `true` when an unattached `MediaStream` has already ended.
pub(super) fn is_stream_ended_value(stream: &JsValue) -> bool {
    evaluate_stream_ended(stream_track_snapshot(stream), false, false)
}

/// Owns DOM event listeners and the optional fallback liveness timer attached to a bound
/// `MediaStream` and its video tracks.
///
/// Dropping detaches every listener and clears any active interval without calling `track.stop()`.
pub(super) struct LiveStreamBinding {
    shared: Weak<Shared>,
    stream: JsValue,
    on_stream_event: Closure<dyn FnMut(web_sys::Event)>,
    on_track_ended: Rc<Closure<dyn FnMut(web_sys::Event)>>,
    watched_tracks: Rc<RefCell<Vec<JsValue>>>,
    inactive: Rc<Cell<bool>>,
    detached: Rc<Cell<bool>>,
    liveness_poll: Option<(WebTimerCancel, Rc<Cell<bool>>, Closure<dyn FnMut()>)>,
}

impl LiveStreamBinding {
    pub(super) fn attach(shared: &Arc<Shared>, stream: JsValue) -> Self {
        let watched_tracks = Rc::new(RefCell::new(Vec::new()));
        let inactive = Rc::new(Cell::new(false));
        let detached = Rc::new(Cell::new(false));

        let weak_track = Arc::downgrade(shared);
        let detached_track = Rc::clone(&detached);
        let on_track_ended = Rc::new(Closure::<dyn FnMut(web_sys::Event)>::new(
            move |_ev: web_sys::Event| {
                if detached_track.get() {
                    return;
                }
                if let Some(shared) = weak_track.upgrade() {
                    drive_if_unlocked(&shared, true);
                }
            },
        ));

        sync_video_tracks(&stream, &watched_tracks, &on_track_ended);

        let weak_stream = Arc::downgrade(shared);
        let stream_ref = stream.clone();
        let watched_ref = Rc::clone(&watched_tracks);
        let inactive_ref = Rc::clone(&inactive);
        let detached_ref = Rc::clone(&detached);
        let track_cb_weak = Rc::downgrade(&on_track_ended);
        let on_stream_event =
            Closure::<dyn FnMut(web_sys::Event)>::new(move |ev: web_sys::Event| {
                if detached_ref.get() {
                    return;
                }
                match ev.type_().as_str() {
                    "inactive" => inactive_ref.set(true),
                    "addtrack" | "removetrack" => {
                        if let Some(track_cb) = track_cb_weak.upgrade() {
                            sync_video_tracks(&stream_ref, &watched_ref, &track_cb);
                        }
                    }
                    _ => {}
                }
                if let Some(shared) = weak_stream.upgrade() {
                    drive_if_unlocked(&shared, true);
                }
            });

        if let Some(target) = stream.dyn_ref::<web_sys::EventTarget>() {
            let cb_fn = closure_fn(&on_stream_event);
            for &name in STREAM_EVENTS {
                target.add_event_listener_with_callback(name, cb_fn).ok();
            }
        }

        Self {
            shared: Arc::downgrade(shared),
            stream,
            on_stream_event,
            on_track_ended,
            watched_tracks,
            inactive,
            detached,
            liveness_poll: None,
        }
    }

    pub(super) fn is_ended(&self) -> bool {
        evaluate_stream_ended(
            stream_track_snapshot(&self.stream),
            false,
            self.inactive.get(),
        )
    }

    pub(super) fn set_liveness_poll(&mut self, enabled: bool) {
        if !enabled || self.detached.get() {
            self.cancel_liveness_poll();
            return;
        }
        if self.liveness_poll.is_some() {
            return;
        }
        let Some(window) = web_sys::window() else {
            return;
        };
        let weak = Weak::clone(&self.shared);
        let stream_ref = self.stream.clone();
        let inactive_ref = Rc::clone(&self.inactive);
        let detached_ref = Rc::clone(&self.detached);
        let active = Rc::new(Cell::new(true));
        let cb_active = Rc::clone(&active);
        let cb = Closure::<dyn FnMut()>::new(move || {
            if !cb_active.get() || detached_ref.get() {
                return;
            }
            if !evaluate_stream_ended(
                stream_track_snapshot(&stream_ref),
                false,
                inactive_ref.get(),
            ) {
                return;
            }
            if let Some(shared) = weak.upgrade() {
                drive_if_unlocked(&shared, false);
            }
        });
        let interval_ms = LIVE_LIVENESS_POLL.as_millis() as i32;
        if let Some(handle) = web_timers::set_interval(window.as_ref(), cb.as_ref(), interval_ms) {
            self.liveness_poll = Some((handle, active, cb));
        }
    }

    fn cancel_liveness_poll(&mut self) {
        if let Some((handle, active, cb)) = self.liveness_poll.take() {
            active.set(false);
            web_timers::drop_or_disarm_closure(handle.cancel(), cb);
        }
    }
}

impl Drop for LiveStreamBinding {
    fn drop(&mut self) {
        self.detached.set(true);
        self.cancel_liveness_poll();
        if let Some(target) = self.stream.dyn_ref::<web_sys::EventTarget>() {
            let cb_fn = closure_fn(&self.on_stream_event);
            for &name in STREAM_EVENTS {
                target.remove_event_listener_with_callback(name, cb_fn).ok();
            }
        }
        let cb_fn = closure_fn(&self.on_track_ended);
        if let Ok(mut watched) = self.watched_tracks.try_borrow_mut() {
            for track in watched.drain(..) {
                if let Some(target) = track.dyn_ref::<web_sys::EventTarget>() {
                    target
                        .remove_event_listener_with_callback("ended", cb_fn)
                        .ok();
                }
            }
        }
    }
}

fn closure_fn(cb: &Closure<dyn FnMut(web_sys::Event)>) -> &js_sys::Function {
    cb.as_ref().unchecked_ref()
}

fn drive_if_unlocked(shared: &Arc<Shared>, wake_always: bool) {
    let busy = matches!(shared.native.try_lock(), Err(TryLockError::WouldBlock))
        || matches!(shared.ctl.try_lock(), Err(TryLockError::WouldBlock));
    if busy {
        return;
    }
    super::drive(shared);
    if wake_always {
        shared.wake_windows();
    }
}

fn call_track_array(stream: &JsValue, method: &str) -> Vec<JsValue> {
    let Some(func) = js_sys::Reflect::get(stream, &JsValue::from_str(method))
        .ok()
        .and_then(|v| v.dyn_into::<js_sys::Function>().ok())
    else {
        return Vec::new();
    };
    let Ok(tracks) = func.call0(stream) else {
        return Vec::new();
    };
    if tracks.is_null() || tracks.is_undefined() || !tracks.is_object() {
        return Vec::new();
    }
    let arr = js_sys::Array::from(&tracks);
    let len = arr.length().min(MAX_STREAM_TRACKS);
    (0..len).map(|i| arr.get(i)).collect()
}

fn stream_track_snapshot(stream: &JsValue) -> StreamTrackSnapshot {
    let active = js_sys::Reflect::get(stream, &JsValue::from_str("active"))
        .ok()
        .and_then(|v| v.as_bool());
    let video = call_track_array(stream, "getVideoTracks");
    let video_live = video
        .iter()
        .filter(|track| {
            js_sys::Reflect::get(track, &JsValue::from_str("readyState"))
                .ok()
                .and_then(|v| v.as_string())
                .is_some_and(|s| s == "live")
        })
        .count() as u32;
    StreamTrackSnapshot {
        active,
        video_total: video.len() as u32,
        video_live,
    }
}

fn sync_video_tracks(
    stream: &JsValue,
    watched_cell: &RefCell<Vec<JsValue>>,
    track_cb: &Closure<dyn FnMut(web_sys::Event)>,
) {
    let Ok(mut watched) = watched_cell.try_borrow_mut() else {
        return;
    };
    let current = call_track_array(stream, "getVideoTracks");
    let cb_fn = closure_fn(track_cb);
    for old in watched.iter() {
        if !current.iter().any(|t| t == old)
            && let Some(target) = old.dyn_ref::<web_sys::EventTarget>()
        {
            target
                .remove_event_listener_with_callback("ended", cb_fn)
                .ok();
        }
    }
    for track in &current {
        if !watched.iter().any(|old| old == track)
            && let Some(target) = track.dyn_ref::<web_sys::EventTarget>()
        {
            target.add_event_listener_with_callback("ended", cb_fn).ok();
        }
    }
    *watched = current;
}
