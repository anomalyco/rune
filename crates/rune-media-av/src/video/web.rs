//! Web (`wasm32`) media playback via hidden `<video>` and `<audio>` elements, driven through
//! Rune's [`phases::step`](super::phases::step) state machine.
//!
//! Video draws into a pooled `Rgba8Unorm` GPU texture via
//! `Queue::copy_external_image_to_texture` (WebGPU and WebGL2), uploading only when
//! `requestVideoFrameCallback` or a media frame event (`loadeddata`, `seeked`, `resize`)
//! reports a new frame. Paused and off-screen clips re-arm no callbacks and upload nothing.

mod state;
#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
mod tracks;

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
use self::state::{
    ElementAccess, FrameSample, FrameUploadTracker, HAVE_METADATA, TextTrackRegistry, WebMediaHost,
    apply_play_error, classify_element_access, classify_play_error, item_from_dom, next_due,
    parse_metadata, run_web_turn, sanitize_time, validate_source,
};
#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
pub(super) use self::tracks::{
    active_text_cue, active_text_cues, active_text_track, add_text_track,
    can_enter_picture_in_picture, clear_text_tracks, exit_picture_in_picture,
    is_picture_in_picture, pip_native_captions, remove_text_track,
    replace_text_track, request_picture_in_picture, select_text_track, set_pip_native_captions,
};
#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
use super::phases::{Item, LOAD_PATIENCE};
#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
use super::{Kind, MediaSource, MediaStream, Meta, Shared, VirtualFrameRequest, VirtualPicture, playback_enabled};
#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
use crate::lock::lock;
#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
use crate::native_surface::NativeSurface;
#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
use rune_core::time::Instant;
#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
use std::cell::{Cell, RefCell};
#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
use std::rc::Rc;
#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
use std::sync::{Arc, Mutex, Weak};
#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
use wasm_bindgen::JsCast;
#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
use wasm_bindgen::JsValue;
#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
use wasm_bindgen::closure::Closure;

// ============================================================================
// wasm32 DOM backend (`feature = "web-video"`)
// ============================================================================

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
#[derive(Default)]
struct RvfcState {
    token: u64,
    media_time: Option<f64>,
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
type EventListener = (&'static str, Closure<dyn FnMut(web_sys::Event)>);

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
struct WebElement {
    media: web_sys::HtmlMediaElement,
    video: Option<web_sys::HtmlVideoElement>,
    listeners: Vec<EventListener>,
    dom_tracks: Vec<tracks::DomTrack>,
    load_timeout: Option<(i32, Closure<dyn FnMut()>)>,
    rvfc_cb: Option<Closure<dyn FnMut(f64, JsValue)>>,
    rvfc_handle: Rc<Cell<Option<u32>>>,
    rvfc_state: Rc<RefCell<RvfcState>>,
    event_token: Rc<Cell<u64>>,
    play_gen: Rc<Cell<u64>>,
    primed_play: bool,
    tracker: FrameUploadTracker,
    /// The object URL this element was given for an in-memory stream, revoked on drop.
    object_url: Option<String>,
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
impl WebElement {
    fn new(shared: &Arc<Shared>, url: &str, kind: Kind, muted: bool, volume: f32, object_url: Option<String>) -> Result<Self, String> {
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

        // Set crossOrigin before src so cross-origin media uses CORS instead of tainting WebGPU/WebGL2.
        media.set_cross_origin(Some("anonymous"));
        media.set_preload("metadata");
        media.set_muted(muted);
        media.set_default_muted(muted);
        media.set_volume(f64::from(volume.clamp(0.0, 1.0)));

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

        let rvfc_supported = video.as_ref().is_some_and(has_rvfc);
        let event_token = Rc::new(Cell::new(0u64));
        let rvfc_handle = Rc::new(Cell::new(None));
        let rvfc_state = Rc::new(RefCell::new(RvfcState::default()));

        let events: &[(&'static str, bool)] = match kind {
            Kind::Video => &[
                ("loadedmetadata", false),
                ("durationchange", false),
                ("loadeddata", true),
                ("canplay", false),
                ("seeked", true),
                ("resize", true),
                ("ended", false),
                ("error", false),
                ("playing", false),
                ("pause", false),
            ],
            Kind::Audio => &[
                ("loadedmetadata", false),
                ("durationchange", false),
                ("canplay", false),
                ("seeked", false),
                ("ended", false),
                ("error", false),
                ("playing", false),
                ("pause", false),
            ],
        };

        let mut listeners = Vec::with_capacity(events.len());
        for &(name, marks_frame) in events {
            let weak = Arc::downgrade(shared);
            let token = Rc::clone(&event_token);
            let cb = Closure::<dyn FnMut(web_sys::Event)>::new(move |_ev: web_sys::Event| {
                if marks_frame {
                    token.set(token.get().wrapping_add(1));
                }
                let Some(shared) = weak.upgrade() else { return };
                drive(&shared);
                if name == "seeked" {
                    tracks::refresh_active_cues(&shared);
                }
                if shared.kind == Kind::Video {
                    shared.wake_windows();
                }
            });
            media.add_event_listener_with_callback(name, cb.as_ref().unchecked_ref()).ok();
            listeners.push((name, cb));
        }
        if kind == Kind::Video {
            for (name, active) in [("enterpictureinpicture", true), ("leavepictureinpicture", false)] {
                let weak = Arc::downgrade(shared);
                let cb = Closure::<dyn FnMut(web_sys::Event)>::new(move |_ev: web_sys::Event| {
                    if let Some(shared) = weak.upgrade() {
                        tracks::set_pip_state(&shared, active);
                    }
                });
                media.add_event_listener_with_callback(name, cb.as_ref().unchecked_ref()).ok();
                listeners.push((name, cb));
            }
        }

        let rvfc_cb = if rvfc_supported {
            let weak = Arc::downgrade(shared);
            let handle = Rc::clone(&rvfc_handle);
            let state = Rc::clone(&rvfc_state);
            Some(Closure::<dyn FnMut(f64, JsValue)>::new(move |_now: f64, meta: JsValue| {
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
            }))
        } else {
            None
        };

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
            video,
            listeners,
            dom_tracks: Vec::new(),
            load_timeout,
            rvfc_cb,
            rvfc_handle,
            rvfc_state,
            event_token,
            play_gen: Rc::new(Cell::new(0)),
            primed_play: false,
            tracker: FrameUploadTracker::new(rvfc_supported),
            object_url,
        })
    }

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

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
impl Drop for WebElement {
    fn drop(&mut self) {
        self.play_gen.set(self.play_gen.get().wrapping_add(1));
        self.cancel_rvfc();
        self.cancel_load_timeout();
        // Remove all DOM listeners before dropping closures or calling load() so no teardown
        // event can invoke a dropped wasm-bindgen closure.
        for (name, cb) in self.listeners.drain(..) {
            self.media.remove_event_listener_with_callback(name, cb.as_ref().unchecked_ref()).ok();
        }
        self.dom_tracks.clear();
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

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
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

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
#[derive(Default)]
pub(crate) struct Native {
    element: Option<WebElement>,
    tracks: TextTrackRegistry,
    pip_active: bool,
    pip_native_captions: bool,
}

// SAFETY: wasm32 without threads runs on the single browser main thread; all access to `Native`
// occurs on that thread.
#[cfg(all(target_arch = "wasm32", target_os = "unknown", not(target_feature = "atomics"), feature = "web-video"))]
#[allow(unsafe_code)]
unsafe impl Send for Native {}

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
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

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
struct DomMediaHost<'a> {
    shared: &'a Arc<Shared>,
    native: &'a mut Native,
    surface: Option<&'a NativeSurface>,
    surface_wake: Option<rune_core::Waker>,
    /// The object URL `stream_url` made for the element `create_element` is about to make.
    pending_url: Option<String>,
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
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
        let mut el = match WebElement::new(self.shared, url, kind, muted, volume, object_url.clone()) {
            Ok(el) => el,
            Err(err) => {
                if let Some(object_url) = object_url {
                    web_sys::Url::revoke_object_url(&object_url).ok();
                }
                return Err(err);
            }
        };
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
        self.native.pip_active = false;
        let _ = self.native.tracks.clear_active_cues();
    }

    fn item(&mut self, kind: Kind) -> Item {
        let Some(el) = &mut self.native.element else {
            return Item::Loading;
        };
        let err = el.media.error().map(|e| (e.code(), e.message()));
        let (w, h) = el.video.as_ref().map_or((0, 0), |v| (v.video_width(), v.video_height()));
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
        let (w, h) = el.video.as_ref().map_or((0, 0), |v| (v.video_width(), v.video_height()));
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
        if let Some(el) = &self.native.element {
            el.arm_rvfc();
        }
    }

    fn maybe_push_frame(&mut self, next_id: &mut dyn FnMut() -> u64) -> Result<Option<f64>, String> {
        let (Some(el), Some(surface)) = (&mut self.native.element, self.surface) else {
            return Ok(None);
        };
        let Some(video) = &el.video else { return Ok(None) };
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
        self.surface_wake = surface.push_web_video(video.clone(), [width, height], next_id())?;
        el.tracker.mark_uploaded(rvfc_token, ev_token, pts);
        Ok(Some(pts))
    }
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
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

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
pub(super) fn enable() {
    let audio_clips: Vec<Arc<Shared>> = {
        let mut audio = lock(&AUDIO);
        audio.retain(|w| w.strong_count() > 0);
        audio.iter().filter_map(Weak::upgrade).collect()
    };
    for clip in audio_clips {
        drive(&clip);
    }
    drain_pre_enable_video(|clip| lock(&clip.native).element.is_some(), drive);
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
pub(super) fn probe(_: &mut Native, source: &MediaSource, headers: &[(String, String)], kind: Kind) -> Result<Meta, String> {
    validate_source(source, headers, kind)?;
    Err("headless media probing isn't supported on web".into())
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
pub(super) fn decode(_: &mut Native, source: &MediaSource, headers: &[(String, String)], _: VirtualFrameRequest) -> Result<(VirtualPicture, f64), String> {
    validate_source(source, headers, Kind::Video)?;
    Err("headless video decoding isn't supported on web".into())
}

/// Reconciles handle edits synchronously on the browser main thread so `play()` runs inside the
/// user's click/key gesture stack (preventing autoplay rejection).
#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
pub(super) fn apply(shared: &Arc<Shared>) {
    if !playback_enabled() {
        queue_pre_enable_video(shared);
        return;
    }
    let should_drive = shared.kind == Kind::Audio
        || lock(&shared.native).element.is_some()
        || lock(&shared.ctl).playing();
    if should_drive {
        drive(shared);
    }
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
pub(super) fn drive(shared: &Arc<Shared>) {
    {
        let mut native = lock(&shared.native);
        let mut ctl = lock(&shared.ctl);
        let mut host = DomMediaHost { shared, native: &mut native, surface: None, surface_wake: None, pending_url: None };
        let _ = run_web_turn(&mut ctl, &shared.source, &shared.headers, &mut host, rune_core::time::now(), false);
    }
    shared.settle(true);
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
pub(super) fn preload(shared: &Arc<Shared>) {
    if shared.kind == Kind::Video {
        drive(shared);
        lock(&shared.ctl).preloaded = false;
    }
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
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

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
pub(super) fn is_seeking(shared: &Shared) -> bool {
    lock(&shared.ctl).is_seeking()
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
pub(super) fn presented_time(shared: &Shared) -> Option<f64> {
    lock(&shared.ctl).presented
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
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

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
pub(super) fn pull(shared: &Arc<Shared>, surface: &NativeSurface, _target: Instant) -> bool {
    let (active, wake) = {
        let mut native = lock(&shared.native);
        let mut ctl = lock(&shared.ctl);
        let mut host = DomMediaHost { shared, native: &mut native, surface: Some(surface), surface_wake: None, pending_url: None };
        let active = run_web_turn(&mut ctl, &shared.source, &shared.headers, &mut host, rune_core::time::now(), true);
        (active, host.surface_wake)
    };
    if let Some(wake) = wake {
        wake();
    }
    active
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
pub(super) fn due(shared: &Shared) -> Option<Instant> {
    let rvfc_supported = lock(&shared.native)
        .element
        .as_ref()
        .is_some_and(|el| el.tracker.rvfc_supported());
    next_due(&lock(&shared.ctl), rvfc_supported, rune_core::time::now())
}


#[cfg(test)]
#[path = "web/tests.rs"]
mod tests;

#[cfg(test)]
#[path = "web/pre_enable_tests.rs"]
mod pre_enable_tests;
