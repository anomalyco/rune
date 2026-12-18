//! Web (`wasm32`) media playback via hidden `<video>` and `<audio>` elements, driven through
//! Rune's [`phases::step`](super::phases::step) state machine.
//!
//! Video draws into a pooled `Rgba8Unorm` GPU texture via
//! `Queue::copy_external_image_to_texture` (WebGPU and WebGL2), uploading only when
//! `requestVideoFrameCallback` or a media frame event (`loadeddata`, `seeked`, `resize`)
//! reports a new frame. Paused and off-screen clips re-arm no callbacks and upload nothing.

#[cfg_attr(not(any(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"), test)), allow(dead_code))]
mod state;
#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
mod tracks;

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-audio"))]
use self::state::{
    ElementAccess, HAVE_METADATA, WebMediaHost, apply_play_error, check_kind_supported,
    classify_element_access, classify_play_error, element_cross_origin, item_from_dom, next_due,
    parse_metadata, run_web_turn, sanitize_time, validate_source,
};
#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
use self::state::{FrameSample, FrameUploadTracker, TextTrackRegistry};
#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
pub(super) use self::tracks::{
    active_text_cue, active_text_cues, active_text_track, add_text_track,
    can_enter_picture_in_picture, clear_text_tracks, exit_picture_in_picture,
    is_picture_in_picture, pip_native_captions, remove_text_track,
    replace_text_track, request_picture_in_picture, select_text_track, set_pip_native_captions,
};
#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-audio"))]
use super::phases::{Item, LOAD_PATIENCE};
#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-audio"))]
use super::{Kind, MediaSource, MediaStream, Meta, Shared, VirtualFrameRequest, VirtualPicture, playback_enabled};
#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-audio"))]
use crate::lock::lock;
#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-audio"))]
use crate::native_surface::NativeSurface;
#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-audio"))]
use rune_core::time::Instant;
#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-audio"))]
use std::cell::Cell;
#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
use std::cell::RefCell;
#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-audio"))]
use std::rc::Rc;
#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-audio"))]
use std::sync::{Arc, Mutex, Weak};
#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-audio"))]
use wasm_bindgen::{JsCast, JsValue, closure::Closure};

// ============================================================================
// wasm32 DOM backend (`feature = "web-audio"`, plus video via `web-video`)
// ============================================================================

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
#[derive(Default)]
struct RvfcState {
    token: u64,
    media_time: Option<f64>,
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-audio"))]
const AUDIO_EVENTS: &[&str] = &[
    "loadedmetadata",
    "durationchange",
    "canplay",
    "seeked",
    "ended",
    "error",
    "playing",
    "pause",
];
#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
const VIDEO_EVENTS: &[&str] = &[
    "loadedmetadata",
    "durationchange",
    "loadeddata",
    "canplay",
    "seeked",
    "resize",
    "ended",
    "error",
    "playing",
    "pause",
];
#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
const PIP_EVENTS: &[&str] = &["enterpictureinpicture", "leavepictureinpicture"];

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-audio"))]
struct WebElement {
    media: web_sys::HtmlMediaElement,
    #[cfg(feature = "web-video")]
    video: Option<web_sys::HtmlVideoElement>,
    events: &'static [&'static str],
    on_event: Closure<dyn FnMut(web_sys::Event)>,
    #[cfg(feature = "web-video")]
    on_pip: Option<Closure<dyn FnMut(web_sys::Event)>>,
    #[cfg(feature = "web-video")]
    dom_tracks: Vec<tracks::DomTrack>,
    load_timeout: Option<(i32, Closure<dyn FnMut()>)>,
    #[cfg(feature = "web-video")]
    rvfc_cb: Option<Closure<dyn FnMut(f64, JsValue)>>,
    #[cfg(feature = "web-video")]
    rvfc_handle: Rc<Cell<Option<u32>>>,
    #[cfg(feature = "web-video")]
    rvfc_state: Rc<RefCell<RvfcState>>,
    #[cfg(feature = "web-video")]
    event_token: Rc<Cell<u64>>,
    play_gen: Rc<Cell<u64>>,
    primed_play: bool,
    #[cfg(feature = "web-video")]
    tracker: FrameUploadTracker,
    /// The object URL this element was given for an in-memory stream, revoked on drop.
    object_url: Option<String>,
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-audio"))]
impl WebElement {
    fn new(shared: &Arc<Shared>, url: &str, kind: Kind, muted: bool, volume: f32, object_url: Option<String>) -> Result<Self, String> {
        check_kind_supported(kind, cfg!(feature = "web-video"))?;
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

        // Set crossOrigin before src only on <video> so WebGPU/WebGL2 uploads use CORS without
        // blocking cross-origin <audio> served without Access-Control-Allow-Origin.
        if let Some(cors) = element_cross_origin(kind) {
            media.set_cross_origin(Some(cors));
        }
        media.set_preload("metadata");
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
        let weak = Arc::downgrade(shared);
        #[cfg(feature = "web-video")]
        let (kind_is_video, token) = (kind == Kind::Video, Rc::clone(&event_token));
        let on_event = Closure::<dyn FnMut(web_sys::Event)>::new(move |_ev: web_sys::Event| {
            #[cfg(feature = "web-video")]
            let ev_type = _ev.type_();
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

        media.set_src(url);

        // A stalled load may emit no more events, and audio has no surface to pull it.
        let load_timeout = web_sys::window().and_then(|window| {
            let weak = Arc::downgrade(shared);
            let timeout = Closure::once(move || {
                if let Some(shared) = weak.upgrade() {
                    drive(&shared);
                }
            });
            let id = window.set_timeout_with_callback_and_timeout_and_arguments_0(
                timeout.as_ref().unchecked_ref(), LOAD_PATIENCE.as_millis() as i32 + 1,
            ).ok()?;
            Some((id, timeout))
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
            play_gen: Rc::new(Cell::new(0)),
            primed_play: false,
            #[cfg(feature = "web-video")]
            tracker: FrameUploadTracker::new(rvfc_supported),
            object_url,
        })
    }

    #[cfg(feature = "web-video")]
    fn arm_rvfc(&self) {
        if self.rvfc_handle.get().is_some() {
            return;
        }
        let (Some(video), Some(cb)) = (&self.video, &self.rvfc_cb) else { return };
        let Ok(func) = js_sys::Reflect::get(video.as_ref(), &JsValue::from_str("requestVideoFrameCallback")) else {
            return;
        };
        let Ok(func) = func.dyn_into::<js_sys::Function>() else { return };
        if let Ok(id) = func.call1(video.as_ref(), cb.as_ref())
            && let Some(id) = id.as_f64()
        {
            self.rvfc_handle.set(Some(id as u32));
        }
    }

    #[cfg(feature = "web-video")]
    fn cancel_rvfc(&self) {
        let Some(id) = self.rvfc_handle.take() else { return };
        let Some(video) = &self.video else { return };
        if let Ok(func) = js_sys::Reflect::get(video.as_ref(), &JsValue::from_str("cancelVideoFrameCallback"))
            && let Ok(func) = func.dyn_into::<js_sys::Function>()
        {
            func.call1(video.as_ref(), &JsValue::from_f64(f64::from(id))).ok();
        }
    }

    fn cancel_load_timeout(&mut self) {
        if let Some((id, _callback)) = self.load_timeout.take()
            && let Some(window) = web_sys::window()
        {
            window.clear_timeout_with_handle(id);
        }
    }

    fn start_play(&mut self, shared: &Arc<Shared>) {
        let play_id = self.play_gen.get().wrapping_add(1);
        self.play_gen.set(play_id);
        let Ok(promise) = self.media.play() else { return };
        let weak = Arc::downgrade(shared);
        let current_gen = Rc::clone(&self.play_gen);
        rune_core::web_promise::spawn_local(async move {
            let Err(err) = rune_core::web_promise::JsFuture::from(promise).await else { return };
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

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-audio"))]
impl Drop for WebElement {
    fn drop(&mut self) {
        self.play_gen.set(self.play_gen.get().wrapping_add(1));
        #[cfg(feature = "web-video")]
        self.cancel_rvfc();
        self.cancel_load_timeout();
        // Remove all DOM listeners before dropping closures or calling load() so no teardown
        // event can invoke a dropped wasm-bindgen closure.
        for &name in self.events {
            self.media
                .remove_event_listener_with_callback(name, self.on_event.as_ref().unchecked_ref())
                .ok();
        }
        #[cfg(feature = "web-video")]
        if let Some(cb) = &self.on_pip {
            for &name in PIP_EVENTS {
                self.media
                    .remove_event_listener_with_callback(name, cb.as_ref().unchecked_ref())
                    .ok();
            }
        }
        #[cfg(feature = "web-video")]
        self.dom_tracks.clear();
        #[cfg(feature = "web-video")]
        if let Some(video) = &self.video {
            tracks::exit_pip_if_active(video);
        }
        self.media.pause().ok();
        self.media.remove_attribute("src").ok();
        self.media.load();
        if let Some(url) = self.object_url.take() {
            web_sys::Url::revoke_object_url(&url).ok();
        }
    }
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-audio"))]
fn set_playback_rate(media: &web_sys::HtmlMediaElement, rate: f32) {
    // Browsers can throw for a rate outside their supported range. Try the requested rate
    // first, then fall back to the range common to browser media elements.
    let key = JsValue::from_str("playbackRate");
    if js_sys::Reflect::set(media.as_ref(), &key, &f64::from(rate).into()).is_err() {
        js_sys::Reflect::set(media.as_ref(), &key, &f64::from(rate.clamp(0.25, 4.0)).into()).ok();
    }
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
fn has_rvfc(video: &web_sys::HtmlVideoElement) -> bool {
    js_sys::Reflect::get(video.as_ref(), &JsValue::from_str("requestVideoFrameCallback"))
        .is_ok_and(|v| v.is_function())
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-audio"))]
#[derive(Default)]
pub(crate) struct Native {
    element: Option<WebElement>,
    #[cfg(feature = "web-video")]
    tracks: TextTrackRegistry,
    #[cfg(feature = "web-video")]
    pip_active: bool,
    #[cfg(feature = "web-video")]
    pip_native_captions: bool,
}

// SAFETY: wasm32 without threads runs on the single browser main thread; all access to `Native`
// occurs on that thread.
#[cfg(all(target_arch = "wasm32", target_os = "unknown", not(target_feature = "atomics"), feature = "web-audio"))]
#[allow(unsafe_code)]
unsafe impl Send for Native {}

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-audio"))]
static AUDIO: Mutex<Vec<Weak<Shared>>> = Mutex::new(Vec::new());

/// Video clips whose `play()` or `preload()` ran before `enable_playback()` (for example before
/// `App::run()`). Drained once in `enable()` so steady-state retention is zero.
#[cfg(any(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"), test))]
static PRE_ENABLE_VIDEO: std::sync::Mutex<Vec<std::sync::Weak<super::Shared>>> =
    std::sync::Mutex::new(Vec::new());

/// Records a playing or preloaded video clip while `playback_enabled()` is still `false`
/// (deduplicated by allocation pointer and pruning dead weak entries).
#[cfg(any(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"), test))]
pub(super) fn queue_pre_enable_video(shared: &std::sync::Arc<super::Shared>) {
    let should_queue = shared.kind == super::Kind::Video && {
        let ctl = crate::lock::lock(&shared.ctl);
        ctl.playing() || ctl.preloaded
    };
    if should_queue {
        let weak = std::sync::Arc::downgrade(shared);
        let mut pending = crate::lock::lock(&PRE_ENABLE_VIDEO);
        pending.retain(|w| w.strong_count() > 0);
        if !pending.iter().any(|w| w.ptr_eq(&weak)) {
            pending.push(weak);
        }
    }
}

/// Drains `PRE_ENABLE_VIDEO` via `std::mem::take` (zero steady-state retention) and invokes
/// `drive_clip` for each live clip that already has a DOM element, still wants playback, or
/// requested `preload()` before playback was enabled.
#[cfg(any(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"), test))]
fn drain_pre_enable_video(
    mut has_element: impl FnMut(&super::Shared) -> bool,
    mut drive_clip: impl FnMut(&std::sync::Arc<super::Shared>),
) {
    let pending: Vec<std::sync::Weak<super::Shared>> =
        std::mem::take(&mut *crate::lock::lock(&PRE_ENABLE_VIDEO));
    for weak in pending {
        let Some(clip) = weak.upgrade() else { continue };
        let elem = has_element(&clip);
        let (wants_play, preloaded) = {
            let mut ctl = crate::lock::lock(&clip.ctl);
            let preloaded = std::mem::take(&mut ctl.preloaded);
            (ctl.playing(), preloaded)
        };
        if elem || wants_play || preloaded {
            drive_clip(&clip);
        }
    }
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-audio"))]
struct DomMediaHost<'a> {
    shared: &'a Arc<Shared>,
    native: &'a mut Native,
    #[cfg(feature = "web-video")]
    surface: Option<&'a NativeSurface>,
    #[cfg(feature = "web-video")]
    surface_wake: Option<rune_core::Waker>,
    /// The object URL `stream_url` made for the element `create_element` is about to make.
    pending_url: Option<String>,
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-audio"))]
impl WebMediaHost for DomMediaHost<'_> {
    fn has_element(&self) -> bool {
        self.native.element.is_some()
    }

    fn stream_url(&mut self, stream: &MediaStream) -> Result<String, String> {
        let bytes = stream.read_to_end().map_err(|e| format!("can't read the media stream: {e}"))?;
        let array = js_sys::Uint8Array::from(bytes.as_slice());
        // A *sequence of* buffer sources: a bare `Uint8Array` would be read as an array of its
        // numbers, turning every byte into text and corrupting binary media.
        let parts = js_sys::Array::of1(array.as_ref());
        let bag = web_sys::BlobPropertyBag::new();
        bag.set_type(stream.mime());
        let blob = web_sys::Blob::new_with_buffer_source_sequence_and_options(parts.as_ref(), &bag)
            .map_err(|e| format!("can't make a media blob: {e:?}"))?;
        let url = web_sys::Url::create_object_url_with_blob(&blob).map_err(|e| format!("can't make a media object URL: {e:?}"))?;
        self.pending_url = Some(url.clone());
        Ok(url)
    }

    fn create_element(&mut self, url: &str, kind: Kind, muted: bool, volume: f32) -> Result<(), String> {
        let object_url = self.pending_url.take().filter(|pending| pending == url);
        #[cfg_attr(not(feature = "web-video"), allow(unused_mut))]
        let mut el = match WebElement::new(self.shared, url, kind, muted, volume, object_url.clone()) {
            Ok(el) => el,
            Err(err) => {
                if let Some(object_url) = object_url {
                    web_sys::Url::revoke_object_url(&object_url).ok();
                }
                return Err(err);
            }
        };
        #[cfg(feature = "web-video")]
        if !self.native.tracks.is_empty() {
            let _ = tracks::sync_dom_tracks(
                &el.media,
                &mut el.dom_tracks,
                &mut self.native.tracks,
                self.native.pip_active,
                self.native.pip_native_captions,
                self.shared,
            );
        }
        self.native.element = Some(el);
        Ok(())
    }

    fn drop_element(&mut self) {
        self.native.element = None;
        #[cfg(feature = "web-video")]
        {
            self.native.pip_active = false;
            let _ = self.native.tracks.clear_active_cues();
        }
    }

    fn item(&mut self, kind: Kind) -> Item {
        let Some(el) = &mut self.native.element else {
            return Item::Loading;
        };
        let err = el.media.error().map(|e| (e.code(), e.message()));
        #[cfg(feature = "web-video")]
        let (w, h) = el.video.as_ref().map_or((0, 0), |v| (v.video_width(), v.video_height()));
        #[cfg(not(feature = "web-video"))]
        let (w, h) = (0, 0);
        let item = item_from_dom(
            err.as_ref().map(|(c, m)| (*c, m.as_str())),
            el.media.ready_state(),
            el.media.duration(),
            w,
            h,
            kind,
        );
        if item != Item::Loading {
            el.cancel_load_timeout();
        }
        item
    }

    fn meta(&self, kind: Kind) -> Option<Meta> {
        let el = self.native.element.as_ref()?;
        #[cfg(feature = "web-video")]
        let (w, h) = el.video.as_ref().map_or((0, 0), |v| (v.video_width(), v.video_height()));
        #[cfg(not(feature = "web-video"))]
        let (w, h) = (0, 0);
        parse_metadata(el.media.duration(), w, h, kind)
    }

    fn set_muted(&mut self, muted: bool) {
        if let Some(el) = &self.native.element {
            el.media.set_muted(muted);
        }
    }

    fn set_volume(&mut self, volume: f32) {
        if let Some(el) = &self.native.element {
            el.media.set_volume(f64::from(volume.clamp(0.0, 1.0)));
        }
    }

    fn seek_to(&mut self, at: f64, exact: bool) {
        let Some(el) = &self.native.element else { return };
        let at = sanitize_time(at);
        if !exact
            && el.media.ready_state() >= HAVE_METADATA
            && let Ok(func) = js_sys::Reflect::get(el.media.as_ref(), &JsValue::from_str("fastSeek"))
            && let Ok(func) = func.dyn_into::<js_sys::Function>()
            && func.call1(el.media.as_ref(), &JsValue::from_f64(at)).is_ok()
        {
            return;
        }
        el.media.set_current_time(at);
    }

    fn set_rate(&mut self, rate: f32) {
        let Some(el) = &mut self.native.element else { return };
        if rate > 0.0 {
            set_playback_rate(&el.media, rate);
            if el.media.paused() {
                el.start_play(self.shared);
            }
            el.primed_play = false;
        } else {
            el.play_gen.set(el.play_gen.get().wrapping_add(1));
            el.primed_play = false;
            #[cfg(feature = "web-video")]
            el.cancel_rvfc();
            if !el.media.paused() {
                el.media.pause().ok();
            }
        }
    }

    fn restart(&mut self, rate: f32) {
        let Some(el) = &mut self.native.element else { return };
        el.media.set_current_time(0.0);
        set_playback_rate(&el.media, rate);
        el.start_play(self.shared);
    }

    fn prime_play(&mut self, rate: f32) {
        let Some(el) = &mut self.native.element else { return };
        if !el.primed_play {
            el.primed_play = true;
            set_playback_rate(&el.media, rate);
            if el.media.paused() {
                el.start_play(self.shared);
            }
        }
    }

    fn cancel_prime_play(&mut self) {
        let Some(el) = &mut self.native.element else { return };
        if el.primed_play {
            el.primed_play = false;
            el.play_gen.set(el.play_gen.get().wrapping_add(1));
            if !el.media.paused() {
                el.media.pause().ok();
            }
        }
    }

    fn current_time(&self) -> f64 {
        self.native.element.as_ref().map_or(0.0, |el| sanitize_time(el.media.current_time()))
    }

    fn seeking(&self) -> bool {
        self.native.element.as_ref().is_some_and(|el| el.media.seeking())
    }

    fn ended(&self) -> bool {
        self.native.element.as_ref().is_some_and(|el| el.media.ended())
    }

    fn arm_video_frame(&mut self) {
        #[cfg(feature = "web-video")]
        if let Some(el) = &self.native.element {
            el.arm_rvfc();
        }
    }

    fn maybe_push_frame(&mut self, next_id: &mut dyn FnMut() -> u64) -> Result<Option<f64>, String> {
        #[cfg(not(feature = "web-video"))]
        {
            let _ = next_id;
            Ok(None)
        }
        #[cfg(feature = "web-video")]
        {
            let (Some(el), Some(surface)) = (&mut self.native.element, self.surface) else {
                return Ok(None);
            };
            let Some(video) = &el.video else {
                return Ok(None);
            };
            let width = video.video_width();
            let height = video.video_height();
            let (rvfc_token, rvfc_time) = {
                let st = el.rvfc_state.borrow();
                (st.token, st.media_time)
            };
            let ev_token = el.event_token.get();
            let Some(pts) = el.tracker.should_upload(FrameSample {
                ready_state: el.media.ready_state(),
                width,
                height,
                rvfc_token,
                rvfc_media_time: rvfc_time,
                event_token: ev_token,
                current_time: el.media.current_time(),
            }) else {
                return Ok(None);
            };
            self.surface_wake =
                surface.push_web_video(video.clone(), [width, height], next_id())?;
            el.tracker.mark_uploaded(rvfc_token, ev_token, pts);
            Ok(Some(pts))
        }
    }
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-audio"))]
pub(super) fn created(shared: &Arc<Shared>) {
    if let Err(err) = validate_source(&shared.source, &shared.headers, shared.kind) {
        lock(&shared.ctl).fail(err);
        return;
    }
    if shared.kind == Kind::Audio {
        {
            let mut audio = lock(&AUDIO);
            audio.retain(|w| w.strong_count() > 0);
            audio.push(Arc::downgrade(shared));
        }
        if playback_enabled() {
            drive(shared);
        }
    }
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-audio"))]
pub(super) fn enable() {
    let audio_clips: Vec<Arc<Shared>> = {
        let mut audio = lock(&AUDIO);
        audio.retain(|w| w.strong_count() > 0);
        audio.iter().filter_map(Weak::upgrade).collect()
    };
    for clip in audio_clips {
        drive(&clip);
    }
    #[cfg(feature = "web-video")]
    drain_pre_enable_video(|clip| lock(&clip.native).element.is_some(), drive);
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-audio"))]
pub(super) fn probe(_: &mut Native, source: &MediaSource, headers: &[(String, String)], kind: Kind) -> Result<Meta, String> {
    validate_source(source, headers, kind)?;
    Err("headless media probing isn't supported on web".into())
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-audio"))]
pub(super) fn decode(_: &mut Native, source: &MediaSource, headers: &[(String, String)], _: VirtualFrameRequest) -> Result<(VirtualPicture, f64), String> {
    validate_source(source, headers, Kind::Video)?;
    Err("headless video decoding isn't supported on web".into())
}

/// Reconciles handle edits synchronously on the browser main thread so `play()` runs inside the
/// user's click/key gesture stack (preventing autoplay rejection).
#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-audio"))]
pub(super) fn apply(shared: &Arc<Shared>) {
    if !playback_enabled() {
        #[cfg(feature = "web-video")]
        queue_pre_enable_video(shared);
        return;
    }
    #[cfg(feature = "web-video")]
    let should_drive = shared.kind == Kind::Audio
        || lock(&shared.native).element.is_some()
        || lock(&shared.ctl).playing();
    #[cfg(not(feature = "web-video"))]
    let should_drive = shared.kind == Kind::Audio;
    if should_drive {
        drive(shared);
    }
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-audio"))]
pub(super) fn drive(shared: &Arc<Shared>) {
    {
        let mut native = lock(&shared.native);
        let mut ctl = lock(&shared.ctl);
        let mut host = DomMediaHost {
            shared,
            native: &mut native,
            #[cfg(feature = "web-video")]
            surface: None,
            #[cfg(feature = "web-video")]
            surface_wake: None,
            pending_url: None,
        };
        let _ = run_web_turn(&mut ctl, &shared.source, &shared.headers, &mut host, rune_core::time::now(), false);
    }
    shared.settle(true);
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-audio"))]
pub(super) fn preload(shared: &Arc<Shared>) {
    #[cfg(feature = "web-video")]
    if shared.kind == Kind::Video {
        drive(shared);
        lock(&shared.ctl).preloaded = false;
    }
    #[cfg(not(feature = "web-video"))]
    let _ = shared;
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-audio"))]
pub(super) fn js_element(shared: &Arc<Shared>) -> Option<JsValue> {
    {
        let native = lock(&shared.native);
        let ctl = lock(&shared.ctl);
        match classify_element_access(playback_enabled(), ctl.failed(), native.element.is_some()) {
            ElementAccess::Unavailable => return None,
            ElementAccess::Ready => {
                return native.element.as_ref().map(|el| JsValue::from(el.media.clone()));
            }
            ElementAccess::Create => {}
        }
    }
    drive(shared);
    let native = lock(&shared.native);
    let ctl = lock(&shared.ctl);
    if ctl.failed() {
        return None;
    }
    native.element.as_ref().map(|el| JsValue::from(el.media.clone()))
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-audio"))]
pub(super) fn is_seeking(shared: &Shared) -> bool {
    lock(&shared.ctl).is_seeking()
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-audio"))]
pub(super) fn presented_time(shared: &Shared) -> Option<f64> {
    lock(&shared.ctl).presented
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-audio"))]
pub(super) fn live_time(shared: &Shared, live: bool) -> Option<f64> {
    if !live {
        return None;
    }
    let current = {
        let native = lock(&shared.native);
        sanitize_time(native.element.as_ref()?.media.current_time())
    };
    Some(lock(&shared.ctl).clamp_time(current))
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-audio"))]
pub(super) fn pull(shared: &Arc<Shared>, surface: &NativeSurface, _target: Instant) -> bool {
    #[cfg(not(feature = "web-video"))]
    {
        let _ = (shared, surface);
        false
    }
    #[cfg(feature = "web-video")]
    {
        let (active, wake) = {
            let mut native = lock(&shared.native);
            let mut ctl = lock(&shared.ctl);
            let mut host = DomMediaHost {
                shared,
                native: &mut native,
                surface: Some(surface),
                surface_wake: None,
                pending_url: None,
            };
            let active = run_web_turn(
                &mut ctl,
                &shared.source,
                &shared.headers,
                &mut host,
                rune_core::time::now(),
                true,
            );
            (active, host.surface_wake)
        };
        if let Some(wake) = wake {
            wake();
        }
        active
    }
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-audio"))]
pub(super) fn due(shared: &Shared) -> Option<Instant> {
    #[cfg(feature = "web-video")]
    let rvfc_supported = lock(&shared.native)
        .element
        .as_ref()
        .is_some_and(|el| el.tracker.rvfc_supported());
    #[cfg(not(feature = "web-video"))]
    let rvfc_supported = false;
    next_due(&lock(&shared.ctl), rvfc_supported, rune_core::time::now())
}


#[cfg(test)]
#[path = "web/tests.rs"]
mod tests;

#[cfg(test)]
#[path = "web/pre_enable_tests.rs"]
mod pre_enable_tests;
