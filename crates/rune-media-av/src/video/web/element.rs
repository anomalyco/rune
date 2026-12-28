//! Detached browser `<video>` / `<audio>` element wrapper and lifecycle management.

use super::super::phases::LOAD_PATIENCE;
use super::super::{Kind, Shared};
#[cfg(feature = "web-video")]
use super::custom::CustomCleanup;
use super::drive;
#[cfg(feature = "web-video")]
use super::media_stream;
#[cfg(feature = "web-video")]
use super::state::FrameUploadTracker;
use super::state::{
    apply_play_error, check_kind_supported, classify_play_error, element_cross_origin_for_source,
    next_waiting_flag,
};
#[cfg(feature = "web-video")]
use super::tracks;
use crate::lock::lock;
use rune_core::time::web_timers::{self, WebTimerCancel};
use std::cell::Cell;
#[cfg(feature = "web-video")]
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};

#[cfg(feature = "web-video")]
#[derive(Default)]
pub(super) struct RvfcState {
    pub(super) token: u64,
    pub(super) media_time: Option<f64>,
}

const AUDIO_EVENTS: &[&str] = &[
    "loadedmetadata",
    "durationchange",
    "canplay",
    "canplaythrough",
    "seeking",
    "seeked",
    "waiting",
    "stalled",
    "ended",
    "error",
    "playing",
    "pause",
];
#[cfg(feature = "web-video")]
const VIDEO_EVENTS: &[&str] = &[
    "loadedmetadata",
    "durationchange",
    "loadeddata",
    "canplay",
    "canplaythrough",
    "seeking",
    "seeked",
    "waiting",
    "stalled",
    "resize",
    "ended",
    "error",
    "playing",
    "pause",
];
#[cfg(feature = "web-video")]
const PIP_EVENTS: &[&str] = &["enterpictureinpicture", "leavepictureinpicture"];

pub(super) enum WebSource<'a> {
    Url {
        url: &'a str,
        object_url: Option<String>,
    },
    #[cfg(feature = "web-video")]
    MediaStream(JsValue),
    #[cfg(feature = "web-video")]
    Custom,
}

pub(super) struct WebElement {
    pub(super) media: web_sys::HtmlMediaElement,
    #[cfg(feature = "web-video")]
    pub(super) video: Option<web_sys::HtmlVideoElement>,
    events: &'static [&'static str],
    on_event: Closure<dyn FnMut(web_sys::Event)>,
    #[cfg(feature = "web-video")]
    on_pip: Option<Closure<dyn FnMut(web_sys::Event)>>,
    #[cfg(feature = "web-video")]
    pub(super) dom_tracks: Vec<tracks::DomTrack>,
    load_timeout: Option<(WebTimerCancel, Rc<Cell<bool>>, Closure<dyn FnMut()>)>,
    #[cfg(feature = "web-video")]
    rvfc_cb: Option<Closure<dyn FnMut(f64, JsValue)>>,
    #[cfg(feature = "web-video")]
    rvfc_handle: Rc<Cell<Option<u32>>>,
    #[cfg(feature = "web-video")]
    pub(super) rvfc_state: Rc<RefCell<RvfcState>>,
    #[cfg(feature = "web-video")]
    pub(super) event_token: Rc<Cell<u64>>,
    pub(super) waiting: Rc<Cell<bool>>,
    pub(super) play_gen: Rc<Cell<u64>>,
    pub(super) primed_play: bool,
    #[cfg(feature = "web-video")]
    pub(super) tracker: FrameUploadTracker,
    /// The object URL this element was given for an in-memory stream, revoked on drop.
    object_url: Option<String>,
    /// Whether this element was bound via `srcObject` (kept true even after `live_stream`
    /// listeners detach on end so `Drop` still clears `srcObject = null`).
    #[cfg(feature = "web-video")]
    is_live_stream: bool,
    #[cfg(feature = "web-video")]
    live_stream: Option<media_stream::LiveStreamBinding>,
    #[cfg(feature = "web-video")]
    live_ended: bool,
    /// Whether this element is attached via `Player::web_custom` (so `Drop` clears both
    /// `srcObject` and `src` after running any teardown callback).
    #[cfg(feature = "web-video")]
    is_custom: bool,
    /// Optional teardown callback returned by `Player::web_custom`; extracted before dropping
    /// inside `DomMediaHost` so it executes without holding player locks.
    #[cfg(feature = "web-video")]
    pub(super) custom_cleanup: Option<CustomCleanup>,
}

fn detach_media_listeners(
    media: &web_sys::HtmlMediaElement,
    events: &'static [&'static str],
    on_event: &Closure<dyn FnMut(web_sys::Event)>,
    #[cfg(feature = "web-video")] on_pip: Option<&Closure<dyn FnMut(web_sys::Event)>>,
) {
    for &name in events {
        media
            .remove_event_listener_with_callback(name, on_event.as_ref().unchecked_ref())
            .ok();
    }
    #[cfg(feature = "web-video")]
    if let Some(cb) = on_pip {
        for &name in PIP_EVENTS {
            media
                .remove_event_listener_with_callback(name, cb.as_ref().unchecked_ref())
                .ok();
        }
    }
}

impl WebElement {
    pub(super) fn new(
        shared: &Arc<Shared>,
        source: WebSource<'_>,
        kind: Kind,
        muted: bool,
        volume: f32,
    ) -> Result<Self, String> {
        check_kind_supported(kind, cfg!(feature = "web-video"))?;
        #[cfg(feature = "web-video")]
        let (is_live_stream, is_custom) = (
            matches!(source, WebSource::MediaStream(_)),
            matches!(source, WebSource::Custom),
        );
        #[cfg(not(feature = "web-video"))]
        let is_live_stream = false;
        let document = web_sys::window()
            .and_then(|w| w.document())
            .ok_or_else(|| "browser document unavailable".to_owned())?;
        let tag = match kind {
            Kind::Video => "video",
            Kind::Audio => "audio",
        };
        let el = document
            .create_element(tag)
            .map_err(|e| format!("failed to create <{tag}> element: {e:?}"))?;
        let media: web_sys::HtmlMediaElement = el
            .dyn_into()
            .map_err(|_| format!("created <{tag}> element is not an HTMLMediaElement"))?;

        // Set crossOrigin before src only on non-live <video> so WebGPU/WebGL2 uploads use CORS
        // without blocking cross-origin <audio> or applying crossOrigin to `srcObject` streams.
        if let Some(cors) = element_cross_origin_for_source(kind, is_live_stream) {
            media.set_cross_origin(Some(cors));
        }
        if !is_live_stream {
            media.set_preload("metadata");
        }
        media.set_muted(muted);
        media.set_default_muted(muted);
        media.set_volume(f64::from(volume.clamp(0.0, 1.0)));

        #[cfg(feature = "web-video")]
        let video = if kind == Kind::Video {
            let v: web_sys::HtmlVideoElement = media
                .clone()
                .dyn_into()
                .map_err(|_| "created <video> element is not an HTMLVideoElement".to_owned())?;
            v.set_attribute("playsinline", "").ok();
            js_sys::Reflect::set(
                v.as_ref(),
                &JsValue::from_str("playsInline"),
                &JsValue::TRUE,
            )
            .ok();
            Some(v)
        } else {
            None
        };
        #[cfg(feature = "web-video")]
        let rvfc_supported = video.as_ref().is_some_and(has_rvfc);
        #[cfg(feature = "web-video")]
        let event_token = Rc::new(Cell::new(0u64));
        #[cfg(feature = "web-video")]
        let rvfc_handle = Rc::new(Cell::new(None));
        #[cfg(feature = "web-video")]
        let rvfc_state = Rc::new(RefCell::new(RvfcState::default()));

        let events = match kind {
            Kind::Audio => AUDIO_EVENTS,
            #[cfg(feature = "web-video")]
            Kind::Video => VIDEO_EVENTS,
            #[cfg(not(feature = "web-video"))]
            Kind::Video => unreachable!("video rejected by check_kind_supported"),
        };
        let waiting = Rc::new(Cell::new(false));
        let waiting_flag = Rc::clone(&waiting);
        let weak = Arc::downgrade(shared);
        #[cfg(feature = "web-video")]
        let (kind_is_video, token) = (kind == Kind::Video, Rc::clone(&event_token));
        let on_event = Closure::<dyn FnMut(web_sys::Event)>::new(move |ev: web_sys::Event| {
            let ev_type = ev.type_();
            waiting_flag.set(next_waiting_flag(waiting_flag.get(), ev_type.as_str()));
            #[cfg(feature = "web-video")]
            if kind_is_video && matches!(ev_type.as_str(), "loadeddata" | "seeked" | "resize") {
                token.set(token.get().wrapping_add(1));
            }
            let Some(shared) = weak.upgrade() else {
                return;
            };
            drive(&shared);
            #[cfg(feature = "web-video")]
            if ev_type == "seeked" {
                tracks::refresh_active_cues(&shared);
            }
            #[cfg(feature = "web-video")]
            if shared.kind == Kind::Video {
                shared.wake_windows();
            }
        });
        for &name in events {
            media
                .add_event_listener_with_callback(name, on_event.as_ref().unchecked_ref())
                .ok();
        }
        #[cfg(feature = "web-video")]
        let on_pip = (kind == Kind::Video).then(|| {
            let weak = Arc::downgrade(shared);
            let cb = Closure::<dyn FnMut(web_sys::Event)>::new(move |ev: web_sys::Event| {
                if let Some(shared) = weak.upgrade() {
                    tracks::set_pip_state(&shared, ev.type_() == "enterpictureinpicture");
                }
            });
            for &name in PIP_EVENTS {
                media
                    .add_event_listener_with_callback(name, cb.as_ref().unchecked_ref())
                    .ok();
            }
            cb
        });
        #[cfg(feature = "web-video")]
        let rvfc_cb = rvfc_supported.then(|| {
            let (weak, handle, state) = (
                Arc::downgrade(shared),
                Rc::clone(&rvfc_handle),
                Rc::clone(&rvfc_state),
            );
            Closure::<dyn FnMut(f64, JsValue)>::new(move |_now: f64, meta: JsValue| {
                handle.set(None);
                let media_time = js_sys::Reflect::get(&meta, &JsValue::from_str("mediaTime"))
                    .ok()
                    .and_then(|v| v.as_f64());
                {
                    let mut st = state.borrow_mut();
                    st.token = st.token.wrapping_add(1);
                    st.media_time = media_time;
                }
                if let Some(shared) = weak.upgrade() {
                    shared.wake_windows();
                }
            })
        });

        // Arm a one-shot frame callback before binding `src` / `srcObject` (or handing the
        // element to `Player::web_custom`) so Chrome populates the first frame's GPU backing
        // resource even for a paused, detached `<video>` loaded from cache.
        #[cfg(feature = "web-video")]
        if let (Some(video), Some(cb)) = (&video, &rvfc_cb) {
            arm_video_rvfc(video, cb, &rvfc_handle);
        }

        #[cfg(feature = "web-video")]
        let mut live_stream = None;
        let object_url = match source {
            WebSource::Url { url, object_url } => {
                media.set_src(url);
                object_url
            }
            #[cfg(feature = "web-video")]
            WebSource::MediaStream(stream) => {
                if let Err(err) = media_stream::bind_src_object(&media, &stream) {
                    if let Some(video) = &video {
                        cancel_video_rvfc(video, &rvfc_handle);
                    }
                    detach_media_listeners(&media, events, &on_event, on_pip.as_ref());
                    return Err(err);
                }
                live_stream = Some(media_stream::LiveStreamBinding::attach(shared, stream));
                None
            }
            #[cfg(feature = "web-video")]
            WebSource::Custom => None,
        };

        // A stalled load may emit no more events, and audio has no surface to pull it.
        let load_timeout = web_sys::window().and_then(|window| {
            let weak = Arc::downgrade(shared);
            let active = Rc::new(Cell::new(true));
            let cb_active = Rc::clone(&active);
            let timeout = Closure::once(move || {
                if cb_active.replace(false)
                    && let Some(shared) = weak.upgrade()
                {
                    drive(&shared);
                }
            });
            let handle = web_timers::set_timeout(
                window.as_ref(),
                timeout.as_ref(),
                LOAD_PATIENCE.as_millis() as i32 + 1,
            )?;
            Some((handle, active, timeout))
        });

        Ok(Self {
            media,
            #[cfg(feature = "web-video")]
            video,
            events,
            on_event,
            #[cfg(feature = "web-video")]
            on_pip,
            #[cfg(feature = "web-video")]
            dom_tracks: Vec::new(),
            load_timeout,
            #[cfg(feature = "web-video")]
            rvfc_cb,
            #[cfg(feature = "web-video")]
            rvfc_handle,
            #[cfg(feature = "web-video")]
            rvfc_state,
            #[cfg(feature = "web-video")]
            event_token,
            waiting,
            play_gen: Rc::new(Cell::new(0)),
            primed_play: false,
            #[cfg(feature = "web-video")]
            tracker: FrameUploadTracker::new(rvfc_supported),
            object_url,
            #[cfg(feature = "web-video")]
            is_live_stream,
            #[cfg(feature = "web-video")]
            live_stream,
            #[cfg(feature = "web-video")]
            live_ended: false,
            #[cfg(feature = "web-video")]
            is_custom,
            #[cfg(feature = "web-video")]
            custom_cleanup: None,
        })
    }

    pub(super) fn is_live_stream(&self) -> bool {
        #[cfg(feature = "web-video")]
        {
            self.is_live_stream
        }
        #[cfg(not(feature = "web-video"))]
        {
            false
        }
    }

    #[cfg(feature = "web-video")]
    pub(super) fn is_live_ended(&self) -> bool {
        self.live_ended
            || self
                .live_stream
                .as_ref()
                .is_some_and(media_stream::LiveStreamBinding::is_ended)
    }

    #[cfg(feature = "web-video")]
    pub(super) fn set_live_liveness_poll(&mut self, enabled: bool) {
        if let Some(binding) = &mut self.live_stream {
            binding.set_liveness_poll(enabled && !self.live_ended);
        }
    }

    /// Stops frame callbacks, timers, stream listeners, and playback once a live stream ends,
    /// keeping the element and `srcObject` intact until `Drop` so the last frame remains visible.
    #[cfg(feature = "web-video")]
    pub(super) fn stop_live_ended(&mut self) {
        if self.live_ended {
            return;
        }
        self.live_ended = true;
        self.waiting.set(false);
        self.play_gen.set(self.play_gen.get().wrapping_add(1));
        self.primed_play = false;
        self.cancel_rvfc();
        self.cancel_load_timeout();
        self.live_stream = None;
        if !self.media.paused() {
            self.media.pause().ok();
        }
    }

    #[cfg(feature = "web-video")]
    pub(super) fn arm_rvfc(&self) {
        if let (Some(video), Some(cb)) = (&self.video, &self.rvfc_cb) {
            arm_video_rvfc(video, cb, &self.rvfc_handle);
        }
    }

    #[cfg(feature = "web-video")]
    pub(super) fn cancel_rvfc(&self) {
        if let Some(video) = &self.video {
            cancel_video_rvfc(video, &self.rvfc_handle);
        }
    }

    pub(super) fn cancel_load_timeout(&mut self) {
        if let Some((handle, active, callback)) = self.load_timeout.take() {
            let cancelled = !active.replace(false) || handle.cancel();
            web_timers::drop_or_disarm_closure(cancelled, callback);
        }
    }

    pub(super) fn start_play(&mut self, shared: &Arc<Shared>) {
        let play_id = self.play_gen.get().wrapping_add(1);
        self.play_gen.set(play_id);
        let Ok(promise) = self.media.play() else {
            return;
        };
        let weak = Arc::downgrade(shared);
        let current_gen = Rc::clone(&self.play_gen);
        rune_core::web_promise::spawn_local(async move {
            let Err(err) = rune_core::web_promise::JsFuture::from(promise).await else {
                return;
            };
            if current_gen.get() != play_id {
                return;
            }
            let name = js_sys::Reflect::get(&err, &JsValue::from_str("name"))
                .ok()
                .and_then(|v| v.as_string())
                .unwrap_or_default();
            let message = js_sys::Reflect::get(&err, &JsValue::from_str("message"))
                .ok()
                .and_then(|v| v.as_string())
                .unwrap_or_default();
            let action = classify_play_error(&name, &message);
            if let Some(shared) = weak.upgrade() {
                let changed = apply_play_error(&mut lock(&shared.ctl), action);
                if changed {
                    drive(&shared);
                }
            }
        });
    }
}

impl Drop for WebElement {
    fn drop(&mut self) {
        self.play_gen.set(self.play_gen.get().wrapping_add(1));
        #[cfg(feature = "web-video")]
        self.cancel_rvfc();
        self.cancel_load_timeout();
        // Remove all DOM listeners before dropping closures or calling load() so no teardown
        // event can invoke a dropped wasm-bindgen closure.
        detach_media_listeners(
            &self.media,
            self.events,
            &self.on_event,
            #[cfg(feature = "web-video")]
            self.on_pip.as_ref(),
        );
        #[cfg(feature = "web-video")]
        self.dom_tracks.clear();
        #[cfg(feature = "web-video")]
        if let Some(video) = &self.video {
            tracks::exit_pip_if_active(video);
        }
        let was_live = self.is_live_stream();
        #[cfg(feature = "web-video")]
        let was_custom = self.is_custom;
        #[cfg(feature = "web-video")]
        {
            self.live_stream = None;
        }
        self.media.pause().ok();
        #[cfg(feature = "web-video")]
        if let Some(cleanup) = self.custom_cleanup.take() {
            cleanup();
        }
        if was_live {
            #[cfg(feature = "web-video")]
            media_stream::clear_src_object(&self.media);
        } else {
            #[cfg(feature = "web-video")]
            if was_custom {
                media_stream::clear_src_object(&self.media);
            }
            self.media.remove_attribute("src").ok();
        }
        self.media.load();
        if let Some(url) = self.object_url.take() {
            web_sys::Url::revoke_object_url(&url).ok();
        }
    }
}

pub(super) fn set_playback_rate(media: &web_sys::HtmlMediaElement, rate: f32) {
    // Browsers can throw for a rate outside their supported range. Try the requested rate
    // first, then fall back to the range common to browser media elements.
    let key = JsValue::from_str("playbackRate");
    if js_sys::Reflect::set(media.as_ref(), &key, &f64::from(rate).into()).is_err() {
        js_sys::Reflect::set(
            media.as_ref(),
            &key,
            &f64::from(rate.clamp(0.25, 4.0)).into(),
        )
        .ok();
    }
}

pub(super) fn set_sink_id(media: &web_sys::HtmlMediaElement, sink_id: &str) {
    let Some(func) = js_sys::Reflect::get(media.as_ref(), &JsValue::from_str("setSinkId"))
        .ok()
        .and_then(|v| v.dyn_into::<js_sys::Function>().ok())
    else {
        return;
    };
    if let Ok(result) = func.call1(media.as_ref(), &JsValue::from_str(sink_id))
        && let Ok(promise) = result.dyn_into::<js_sys::Promise>()
    {
        rune_core::web_promise::spawn_local(async move {
            match rune_core::web_promise::JsFuture::from(promise).await {
                Ok(_) | Err(_) => {}
            }
        });
    }
}

pub(in crate::video) fn supports_sink_id() -> bool {
    let Some(window) = web_sys::window() else {
        return false;
    };
    let Ok(ctor) = js_sys::Reflect::get(window.as_ref(), &JsValue::from_str("HTMLMediaElement"))
    else {
        return false;
    };
    let Ok(proto) = js_sys::Reflect::get(&ctor, &JsValue::from_str("prototype")) else {
        return false;
    };
    js_sys::Reflect::get(&proto, &JsValue::from_str("setSinkId")).is_ok_and(|v| v.is_function())
}

#[cfg(feature = "web-video")]
fn arm_video_rvfc(
    video: &web_sys::HtmlVideoElement,
    cb: &Closure<dyn FnMut(f64, JsValue)>,
    handle: &Cell<Option<u32>>,
) {
    if handle.get().is_some() {
        return;
    }
    let Ok(func) = js_sys::Reflect::get(
        video.as_ref(),
        &JsValue::from_str("requestVideoFrameCallback"),
    ) else {
        return;
    };
    let Ok(func) = func.dyn_into::<js_sys::Function>() else {
        return;
    };
    if let Ok(id) = func.call1(video.as_ref(), cb.as_ref())
        && let Some(id) = id.as_f64()
    {
        handle.set(Some(id as u32));
    }
}

#[cfg(feature = "web-video")]
fn cancel_video_rvfc(video: &web_sys::HtmlVideoElement, handle: &Cell<Option<u32>>) {
    let Some(id) = handle.take() else {
        return;
    };
    if let Ok(func) = js_sys::Reflect::get(
        video.as_ref(),
        &JsValue::from_str("cancelVideoFrameCallback"),
    ) && let Ok(func) = func.dyn_into::<js_sys::Function>()
    {
        func.call1(video.as_ref(), &JsValue::from_f64(f64::from(id)))
            .ok();
    }
}

#[cfg(feature = "web-video")]
fn has_rvfc(video: &web_sys::HtmlVideoElement) -> bool {
    js_sys::Reflect::get(
        video.as_ref(),
        &JsValue::from_str("requestVideoFrameCallback"),
    )
    .is_ok_and(|v| v.is_function())
}
