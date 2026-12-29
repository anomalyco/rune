//! DOM WebVTT `<track>` synchronization and Picture-in-Picture helpers for `video::web`.
//!
//! All browser-specific properties beyond core `web-sys` media elements (`track`, `mode`,
//! `activeCues`, `requestPictureInPicture`, `exitPictureInPicture`, `pictureInPictureEnabled`,
//! `pictureInPictureElement`) are accessed via `js_sys::Reflect` so missing APIs degrade cleanly
//! to no-ops without extra `web-sys` feature requirements or panics.

use super::state::{TextTrackRegistry, TextTrackSpec, TrackMode};
use super::super::Shared;
use super::super::text_track::{TextTrackKind, count_webvtt_cues};
use std::sync::Arc;
use wasm_bindgen::JsCast;
use wasm_bindgen::JsValue;
use wasm_bindgen::closure::Closure;

/// Upper bound when scanning `TextTrackCueList.length` from JS reflection.
const MAX_ACTIVE_CUES: u32 = 4096;

type TrackListener = (&'static str, Closure<dyn FnMut(web_sys::Event)>);

/// Revokes `blob:` object URLs allocated for inline WebVTT tracks on replace, remove, clear, or drop.
#[derive(Default)]
pub(super) struct OwnedTrackUrls(Vec<(u64, String)>);

impl OwnedTrackUrls {
    fn insert(&mut self, id: u64, url: String) {
        self.remove(id);
        self.0.push((id, url));
    }

    pub(super) fn remove(&mut self, id: u64) {
        if let Some(pos) = self.0.iter().position(|(track_id, _)| *track_id == id) {
            let (_, url) = self.0.swap_remove(pos);
            web_sys::Url::revoke_object_url(&url).ok();
        }
    }

    fn clear(&mut self) {
        for (_, url) in self.0.drain(..) {
            web_sys::Url::revoke_object_url(&url).ok();
        }
    }
}

impl Drop for OwnedTrackUrls {
    fn drop(&mut self) {
        self.clear();
    }
}

fn create_vtt_blob_url(vtt: &str) -> Option<String> {
    count_webvtt_cues(vtt).ok()?;
    let parts = js_sys::Array::of1(&JsValue::from_str(vtt));
    let bag = web_sys::BlobPropertyBag::new();
    bag.set_type("text/vtt;charset=utf-8");
    let blob = web_sys::Blob::new_with_str_sequence_and_options(parts.as_ref(), &bag).ok()?;
    web_sys::Url::create_object_url_with_blob(&blob).ok()
}

/// An attached `<track kind="subtitles">` element and its owned event listeners.
pub(super) struct DomTrack {
    id: u64,
    revision: u64,
    element: web_sys::Element,
    text_track: Option<web_sys::EventTarget>,
    cuechange_cb: Option<Closure<dyn FnMut(web_sys::Event)>>,
    element_listeners: Vec<TrackListener>,
}

impl DomTrack {
    fn new(
        document: &web_sys::Document,
        media: &web_sys::HtmlMediaElement,
        spec: &TextTrackSpec,
        shared: &Arc<Shared>,
    ) -> Option<Self> {
        let element = document.create_element("track").ok()?;
        element.set_attribute("kind", "subtitles").ok();
        if !spec.language.is_empty() {
            element.set_attribute("srclang", &spec.language).ok();
        }
        if let Some(label) = &spec.label {
            element.set_attribute("label", label).ok();
        }
        element.set_attribute("src", &spec.url).ok();
        media.append_child(&element).ok()?;

        let text_track = js_sys::Reflect::get(element.as_ref(), &JsValue::from_str("track"))
            .ok()
            .and_then(|v| v.dyn_into::<web_sys::EventTarget>().ok());

        let track_id = spec.id;
        let revision = spec.revision;
        let cuechange_cb = text_track.as_ref().map(|tt| {
            let weak = Arc::downgrade(shared);
            let cb = Closure::<dyn FnMut(web_sys::Event)>::new(move |_ev: web_sys::Event| {
                if let Some(shared) = weak.upgrade() {
                    on_track_event(&shared, track_id, revision);
                }
            });
            tt.add_event_listener_with_callback("cuechange", cb.as_ref().unchecked_ref()).ok();
            cb
        });

        // Listen for `load` and `error` on the `<track>` element as well: when a track finishes
        // loading while playback is paused mid-cue, some browsers populate `activeCues` on `load`
        // without emitting a separate `cuechange` until the next cue boundary.
        let mut element_listeners = Vec::with_capacity(2);
        for name in ["load", "error"] {
            let weak = Arc::downgrade(shared);
            let cb = Closure::<dyn FnMut(web_sys::Event)>::new(move |_ev: web_sys::Event| {
                if let Some(shared) = weak.upgrade() {
                    on_track_event(&shared, track_id, revision);
                }
            });
            element.add_event_listener_with_callback(name, cb.as_ref().unchecked_ref()).ok();
            element_listeners.push((name, cb));
        }

        Some(Self { id: spec.id, revision: spec.revision, element, text_track, cuechange_cb, element_listeners })
    }

    fn set_mode(&self, mode: TrackMode) {
        if let Some(tt) = &self.text_track {
            js_sys::Reflect::set(tt.as_ref(), &JsValue::from_str("mode"), &JsValue::from_str(mode.as_str())).ok();
        }
    }

    fn read_active_cues(&self) -> Vec<String> {
        let Some(tt) = &self.text_track else { return Vec::new() };
        let Ok(cues) = js_sys::Reflect::get(tt.as_ref(), &JsValue::from_str("activeCues")) else {
            return Vec::new();
        };
        if cues.is_null() || cues.is_undefined() {
            return Vec::new();
        }
        let len = js_sys::Reflect::get(&cues, &JsValue::from_str("length"))
            .ok()
            .and_then(|v| v.as_f64())
            .filter(|n| n.is_finite() && *n >= 0.0)
            .map_or(0, |n| (n.min(f64::from(MAX_ACTIVE_CUES))) as u32);
        let mut out = Vec::with_capacity(len as usize);
        let text_key = JsValue::from_str("text");
        for i in 0..len {
            let Ok(cue) = js_sys::Reflect::get_u32(&cues, i) else { continue };
            if let Some(text) = js_sys::Reflect::get(&cue, &text_key).ok().and_then(|v| v.as_string()) {
                out.push(text);
            }
        }
        out
    }
}

impl Drop for DomTrack {
    fn drop(&mut self) {
        // Detach listeners before setting mode or removing the element so teardown never invokes
        // a dropped wasm-bindgen closure.
        if let (Some(tt), Some(cb)) = (&self.text_track, self.cuechange_cb.take()) {
            tt.remove_event_listener_with_callback("cuechange", cb.as_ref().unchecked_ref()).ok();
        }
        for (name, cb) in self.element_listeners.drain(..) {
            self.element.remove_event_listener_with_callback(name, cb.as_ref().unchecked_ref()).ok();
        }
        self.set_mode(TrackMode::Disabled);
        self.element.remove();
    }
}

/// Reconciles attached `<track>` DOM elements with `registry` and refreshes cached active cues.
/// Returns `true` when the cached active cue list changed.
pub(super) fn sync_dom_tracks(
    media: &web_sys::HtmlMediaElement,
    dom_tracks: &mut Vec<DomTrack>,
    registry: &mut TextTrackRegistry,
    in_pip: bool,
    pip_native_captions: bool,
    shared: &Arc<Shared>,
) -> bool {
    // Drop removed or replaced `<track>` elements first so the DOM never briefly holds two
    // elements for the same track ID.
    dom_tracks.retain(|dt| registry.has_revision(dt.id, dt.revision));

    if let Some(document) = web_sys::window().and_then(|w| w.document()) {
        for spec in registry.tracks() {
            if spec.kind != TextTrackKind::WebVtt {
                continue;
            }
            if !dom_tracks.iter().any(|dt| dt.id == spec.id)
                && let Some(dt) = DomTrack::new(&document, media, spec, shared)
            {
                dom_tracks.push(dt);
            }
        }
    }

    for dt in dom_tracks.iter() {
        dt.set_mode(registry.mode_for(dt.id, in_pip, pip_native_captions));
    }

    refresh_dom_cues(dom_tracks, registry)
}

/// Reads `activeCues` from the currently selected `<track>` into `registry`.
/// Returns `true` when the cached active cue list changed.
pub(super) fn refresh_dom_cues(dom_tracks: &[DomTrack], registry: &mut TextTrackRegistry) -> bool {
    if registry.active_kind() == Some(TextTrackKind::Ass) {
        return false;
    }
    let cues = registry
        .active()
        .and_then(|id| dom_tracks.iter().find(|dt| dt.id == id))
        .map(DomTrack::read_active_cues)
        .unwrap_or_default();
    registry.set_active_cues(cues)
}

/// Returns whether `video` is currently `document.pictureInPictureElement`, or `None` if the
/// browser does not expose the property.
pub(super) fn is_element_in_pip(video: &web_sys::HtmlVideoElement) -> Option<bool> {
    let document = web_sys::window()?.document()?;
    let pip_el = js_sys::Reflect::get(document.as_ref(), &JsValue::from_str("pictureInPictureElement")).ok()?;
    if pip_el.is_undefined() {
        return None;
    }
    if pip_el.is_null() {
        return Some(false);
    }
    Some(js_sys::Object::is(&pip_el, video.as_ref()))
}

/// Invokes `video.requestPictureInPicture()` synchronously (preserving transient user activation).
/// Missing APIs, disabled PiP, synchronous throws, and rejected promises are ignored cleanly.
pub(super) fn request_pip(video: &web_sys::HtmlVideoElement) {
    let Some(document) = web_sys::window().and_then(|w| w.document()) else { return };
    if js_sys::Reflect::get(document.as_ref(), &JsValue::from_str("pictureInPictureEnabled"))
        .ok()
        .and_then(|v| v.as_bool())
        == Some(false)
    {
        return;
    }
    if is_element_in_pip(video) == Some(true) {
        return;
    }
    let Ok(func) = js_sys::Reflect::get(video.as_ref(), &JsValue::from_str("requestPictureInPicture")) else {
        return;
    };
    let Ok(func) = func.dyn_into::<js_sys::Function>() else { return };
    if let Ok(val) = func.call0(video.as_ref()) {
        swallow_promise(val);
    }
}

/// Invokes `document.exitPictureInPicture()` only when `video` is currently in Picture-in-Picture.
pub(super) fn exit_pip_if_active(video: &web_sys::HtmlVideoElement) {
    if is_element_in_pip(video) != Some(true) {
        return;
    }
    let Some(document) = web_sys::window().and_then(|w| w.document()) else { return };
    let Ok(func) = js_sys::Reflect::get(document.as_ref(), &JsValue::from_str("exitPictureInPicture")) else {
        return;
    };
    let Ok(func) = func.dyn_into::<js_sys::Function>() else { return };
    if let Ok(val) = func.call0(document.as_ref()) {
        swallow_promise(val);
    }
}

/// Attaches a rejection sink to a returned JS `Promise` so rejected PiP calls neither panic nor
/// trigger unhandled promise rejection warnings.
fn swallow_promise(val: JsValue) {
    let Ok(promise) = val.dyn_into::<js_sys::Promise>() else { return };
    rune_core::web_promise::spawn_local(async move {
        match rune_core::web_promise::JsFuture::from(promise).await {
            Ok(_) | Err(_) => {}
        }
    });
}
fn try_lock<T>(m: &std::sync::Mutex<T>) -> Option<std::sync::MutexGuard<'_, T>> {
    match m.try_lock() {
        Ok(guard) => Some(guard),
        Err(std::sync::TryLockError::Poisoned(err)) => Some(err.into_inner()),
        Err(std::sync::TryLockError::WouldBlock) => None,
    }
}

pub(super) fn notify_view_change(shared: &Shared) {
    {
        let mut ctl = crate::lock::lock(&shared.ctl);
        ctl.generation = ctl.generation.wrapping_add(1);
    }
    shared.settle(true);
}

fn apply_dom_track_modes(native: &super::Native) {
    let Some(el) = &native.element else { return };
    for dt in &el.dom_tracks {
        dt.set_mode(native.tracks.mode_for(dt.id, native.pip_active, native.pip_native_captions));
    }
}

pub(super) fn sync_if_attached(native: &mut super::Native, shared: &Arc<Shared>) -> bool {
    if let Some(el) = &mut native.element {
        sync_dom_tracks(
            &el.media,
            &mut el.dom_tracks,
            &mut native.tracks,
            native.pip_active,
            native.pip_native_captions,
            shared,
        )
    } else {
        false
    }
}

pub(super) fn on_track_event(shared: &Arc<Shared>, track_id: u64, revision: u64) {
    let changed = {
        let Some(mut native) = try_lock(&shared.native) else { return };
        if native.tracks.active() != Some(track_id) || !native.tracks.has_revision(track_id, revision) {
            return;
        }
        let super::Native { element: Some(el), tracks, .. } = &mut *native else { return };
        refresh_dom_cues(&el.dom_tracks, tracks)
    };
    if changed {
        notify_view_change(shared);
    }
}

pub(super) fn refresh_active_cues(shared: &Arc<Shared>) {
    let changed = {
        let Some(mut native) = try_lock(&shared.native) else { return };
        if native.tracks.active_kind() == Some(TextTrackKind::Ass) {
            let Some(ctl) = try_lock(&shared.ctl) else { return };
            let time = super::ass_tracks::current_time(&native, &ctl);
            drop(ctl);
            super::ass_tracks::sync_active(&mut native, time)
        } else {
            let super::Native { element: Some(el), tracks, .. } = &mut *native else { return };
            refresh_dom_cues(&el.dom_tracks, tracks)
        }
    };
    if changed {
        notify_view_change(shared);
    }
}

pub(super) fn set_pip_state(shared: &Arc<Shared>, active: bool) {
    let changed = {
        let Some(mut native) = try_lock(&shared.native) else { return };
        let changed = super::state::apply_pip_state(&mut native.pip_active, active);
        if changed {
            apply_dom_track_modes(&native);
        }
        changed
    };
    if changed {
        notify_view_change(shared);
    }
}

pub(in super::super) fn set_pip_native_captions(shared: &Shared, show: bool) {
    if shared.kind != super::super::Kind::Video {
        return;
    }
    let changed = {
        let mut native = crate::lock::lock(&shared.native);
        if native.pip_native_captions == show {
            false
        } else {
            native.pip_native_captions = show;
            if native.pip_active {
                apply_dom_track_modes(&native);
            }
            true
        }
    };
    if changed {
        notify_view_change(shared);
    }
}

pub(in super::super) fn pip_native_captions(shared: &Shared) -> bool {
    if shared.kind != super::super::Kind::Video {
        return false;
    }
    crate::lock::lock(&shared.native).pip_native_captions
}

pub(in super::super) fn add_text_track(
    shared: &Arc<Shared>,
    url: &str,
    language: &str,
    label: Option<&str>,
) -> Option<u64> {
    let (id, view_dirty) = {
        let mut native = crate::lock::lock(&shared.native);
        if crate::lock::lock(&shared.ctl).failed() {
            return None;
        }
        let (id, mut dirty) = native.tracks.add(url, language, label)?;
        if sync_if_attached(&mut native, shared) {
            dirty = true;
        }
        (id, dirty)
    };
    if view_dirty {
        notify_view_change(shared);
    }
    Some(id)
}

pub(in super::super) fn add_text_track_webvtt(
    shared: &Arc<Shared>,
    vtt: &str,
    language: &str,
    label: Option<&str>,
) -> Option<u64> {
    let (id, view_dirty) = {
        let mut native = crate::lock::lock(&shared.native);
        if crate::lock::lock(&shared.ctl).failed() {
            return None;
        }
        let url = create_vtt_blob_url(vtt)?;
        let Some((id, mut dirty)) = native.tracks.add(&url, language, label) else {
            web_sys::Url::revoke_object_url(&url).ok();
            return None;
        };
        native.owned_track_urls.insert(id, url);
        if sync_if_attached(&mut native, shared) {
            dirty = true;
        }
        (id, dirty)
    };
    if view_dirty {
        notify_view_change(shared);
    }
    Some(id)
}

pub(in super::super) fn replace_text_track(
    shared: &Arc<Shared>,
    id: u64,
    url: &str,
    language: &str,
    label: Option<&str>,
) -> bool {
    let view_dirty = {
        let mut native = crate::lock::lock(&shared.native);
        if crate::lock::lock(&shared.ctl).failed() {
            return false;
        }
        let Some(outcome) = native.tracks.replace(id, url, language, label) else {
            return false;
        };
        if outcome.dom_dirty {
            native.owned_track_urls.remove(id);
            native.ass_tracks.remove(id);
        }
        let mut dirty = outcome.view_dirty;
        if outcome.dom_dirty && sync_if_attached(&mut native, shared) {
            dirty = true;
        }
        dirty
    };
    if view_dirty {
        notify_view_change(shared);
    }
    true
}

pub(in super::super) fn replace_text_track_webvtt(
    shared: &Arc<Shared>,
    id: u64,
    vtt: &str,
    language: &str,
    label: Option<&str>,
) -> bool {
    let view_dirty = {
        let mut native = crate::lock::lock(&shared.native);
        if crate::lock::lock(&shared.ctl).failed() || !native.tracks.contains(id) {
            return false;
        }
        let Some(url) = create_vtt_blob_url(vtt) else {
            return false;
        };
        let Some(outcome) = native.tracks.replace(id, &url, language, label) else {
            web_sys::Url::revoke_object_url(&url).ok();
            return false;
        };
        if outcome.dom_dirty {
            native.owned_track_urls.insert(id, url);
            native.ass_tracks.remove(id);
        } else {
            web_sys::Url::revoke_object_url(&url).ok();
        }
        let mut dirty = outcome.view_dirty;
        if outcome.dom_dirty && sync_if_attached(&mut native, shared) {
            dirty = true;
        }
        dirty
    };
    if view_dirty {
        notify_view_change(shared);
    }
    true
}

pub(in super::super) fn remove_text_track(shared: &Arc<Shared>, id: u64) -> bool {
    let view_dirty = {
        let mut native = crate::lock::lock(&shared.native);
        let Some(mut dirty) = native.tracks.remove(id) else {
            return false;
        };
        native.owned_track_urls.remove(id);
        native.ass_tracks.remove(id);
        if sync_if_attached(&mut native, shared) {
            dirty = true;
        }
        dirty
    };
    if view_dirty {
        notify_view_change(shared);
    }
    true
}

pub(in super::super) fn clear_text_tracks(shared: &Arc<Shared>) {
    let view_dirty = {
        let mut native = crate::lock::lock(&shared.native);
        let (dom_dirty, mut dirty) = native.tracks.clear();
        native.owned_track_urls.clear();
        native.ass_tracks.clear();
        if dom_dirty && sync_if_attached(&mut native, shared) {
            dirty = true;
        }
        dirty
    };
    if view_dirty {
        notify_view_change(shared);
    }
}

pub(in super::super) fn select_text_track(shared: &Arc<Shared>, id: Option<u64>) -> bool {
    let view_dirty = {
        let mut native = crate::lock::lock(&shared.native);
        let Some(mut dirty) = native.tracks.select(id) else {
            return false;
        };
        if dirty {
            native.ass_tracks.reset_active();
            if sync_if_attached(&mut native, shared) {
                dirty = true;
            }
            if native.tracks.active_kind() == Some(TextTrackKind::Ass) {
                let time = super::ass_tracks::current_time(&native, &crate::lock::lock(&shared.ctl));
                let _ = super::ass_tracks::sync_active(&mut native, time);
            }
        }
        dirty
    };
    if view_dirty {
        notify_view_change(shared);
    }
    true
}

pub(in super::super) fn active_text_track(shared: &Shared) -> Option<u64> {
    crate::lock::lock(&shared.native).tracks.active()
}

pub(in super::super) fn active_text_cues(shared: &Shared) -> Vec<String> {
    let native = crate::lock::lock(&shared.native);
    if let (Some(id), Some(TextTrackKind::Ass)) =
        (native.tracks.active(), native.tracks.active_kind())
    {
        let time = super::ass_tracks::current_time(&native, &crate::lock::lock(&shared.ctl));
        return native.ass_tracks.active_texts_at(id, time);
    }
    native.tracks.active_cues().to_vec()
}

pub(in super::super) fn active_text_cue(shared: &Shared) -> Option<String> {
    let native = crate::lock::lock(&shared.native);
    if let (Some(id), Some(TextTrackKind::Ass)) =
        (native.tracks.active(), native.tracks.active_kind())
    {
        let time = super::ass_tracks::current_time(&native, &crate::lock::lock(&shared.ctl));
        let cues = native.ass_tracks.active_texts_at(id, time);
        return super::state::join_active_cues(&cues);
    }
    super::state::join_active_cues(native.tracks.active_cues())
}

fn has_request_pip_method(video: Option<&web_sys::HtmlVideoElement>, window: &web_sys::Window) -> bool {
    if let Some(video) = video {
        return js_sys::Reflect::get(video.as_ref(), &JsValue::from_str("requestPictureInPicture"))
            .ok()
            .is_some_and(|v| v.is_instance_of::<js_sys::Function>());
    }
    let Ok(ctor) = js_sys::Reflect::get(window.as_ref(), &JsValue::from_str("HTMLVideoElement")) else {
        return false;
    };
    let Ok(proto) = js_sys::Reflect::get(&ctor, &JsValue::from_str("prototype")) else {
        return false;
    };
    js_sys::Reflect::get(&proto, &JsValue::from_str("requestPictureInPicture"))
        .ok()
        .is_some_and(|v| v.is_instance_of::<js_sys::Function>())
}

pub(in super::super) fn can_enter_picture_in_picture(shared: &Shared) -> bool {
    let Some(window) = web_sys::window() else { return false };
    let Some(document) = window.document() else { return false };
    let doc_pip_enabled = js_sys::Reflect::get(
        document.as_ref(),
        &JsValue::from_str("pictureInPictureEnabled"),
    )
    .ok()
    .and_then(|v| v.as_bool())
        == Some(true);
    let native = crate::lock::lock(&shared.native);
    let failed = crate::lock::lock(&shared.ctl).failed();
    let video = native.element.as_ref().and_then(|el| el.video.as_ref());
    let video_pip_disabled = video.is_some_and(|v| {
        js_sys::Reflect::get(v.as_ref(), &JsValue::from_str("disablePictureInPicture"))
            .ok()
            .and_then(|val| val.as_bool())
            == Some(true)
    });
    let has_request = has_request_pip_method(video, &window);
    super::state::can_enter_pip(
        shared.kind,
        super::super::playback_enabled(),
        failed,
        doc_pip_enabled,
        video_pip_disabled,
        has_request,
    )
}

pub(in super::super) fn request_picture_in_picture(shared: &Arc<Shared>) {
    let video = {
        let native = crate::lock::lock(&shared.native);
        let ctl = crate::lock::lock(&shared.ctl);
        match super::state::classify_pip_access(
            shared.kind,
            super::super::playback_enabled(),
            ctl.failed(),
            native.element.is_some(),
        ) {
            super::state::ElementAccess::Unavailable => return,
            super::state::ElementAccess::Ready => {
                native.element.as_ref().and_then(|el| el.video.clone())
            }
            super::state::ElementAccess::Create => None,
        }
    };
    let video = match video {
        Some(v) => v,
        None => {
            super::drive(shared);
            let native = crate::lock::lock(&shared.native);
            if crate::lock::lock(&shared.ctl).failed() {
                return;
            }
            let Some(v) = native.element.as_ref().and_then(|el| el.video.clone()) else { return };
            v
        }
    };
    request_pip(&video);
}

pub(in super::super) fn exit_picture_in_picture(shared: &Arc<Shared>) {
    if shared.kind != super::super::Kind::Video || !super::super::playback_enabled() {
        return;
    }
    let video = {
        let native = crate::lock::lock(&shared.native);
        native.element.as_ref().and_then(|el| el.video.clone())
    };
    if let Some(video) = video {
        exit_pip_if_active(&video);
    }
}

pub(in super::super) fn is_picture_in_picture(shared: &Shared) -> bool {
    if shared.kind != super::super::Kind::Video {
        return false;
    }
    let native = crate::lock::lock(&shared.native);
    let Some(video) = native.element.as_ref().and_then(|el| el.video.as_ref()) else {
        return false;
    };
    is_element_in_pip(video).unwrap_or(native.pip_active)
}