//! Web (`wasm32`) media playback via hidden `<video>` and `<audio>` elements, driven through
//! Rune's [`phases::step`](super::phases::step) state machine.
//!
//! Video draws into a pooled `Rgba8Unorm` GPU texture via
//! `Queue::copy_external_image_to_texture` (WebGPU and WebGL2), uploading only when
//! `requestVideoFrameCallback` or a media frame event (`loadeddata`, `seeked`, `resize`)
//! reports a new frame. Paused and off-screen clips re-arm no callbacks and upload nothing.

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
mod ass_tracks;
#[cfg(any(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"), test))]
mod custom;
#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-audio"))]
mod element;
#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-audio"))]
mod host;
#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
mod media_stream;
#[cfg_attr(not(any(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"), test)), allow(dead_code))]
mod state;
#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
mod tracks;

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-audio"))]
use self::element::WebElement;
#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-audio"))]
pub(super) use self::element::supports_sink_id;
#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-audio"))]
use self::host::DomMediaHost;
#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-audio"))]
use self::state::{
    ElementAccess, classify_element_access, next_due, run_web_turn, sanitize_time, validate_source,
};
#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
use self::state::TextTrackRegistry;
#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
use self::tracks::OwnedTrackUrls;
#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
pub(super) use self::ass_tracks::{
    active_styled_cues, add_text_track_ass, replace_text_track_ass,
};
#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
pub(super) use self::tracks::{
    active_text_cue, active_text_cues, active_text_track, add_text_track, add_text_track_webvtt,
    can_enter_picture_in_picture, clear_text_tracks, exit_picture_in_picture,
    is_picture_in_picture, pip_native_captions, remove_text_track, replace_text_track,
    replace_text_track_webvtt, request_picture_in_picture, select_text_track,
    set_pip_native_captions,
};
#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
use super::{BACKEND, Control, Player, WakerSlot, register_enable_hook};
#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-audio"))]
use super::{Kind, MediaSource, Meta, Shared, VirtualFrameRequest, VirtualPicture, playback_enabled};
#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-audio"))]
use crate::lock::lock;
#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-audio"))]
use crate::native_surface::NativeSurface;
#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-audio"))]
use rune_core::time::Instant;
#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
use std::rc::Rc;
#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
use std::sync::atomic::AtomicU64;
#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-audio"))]
use std::sync::{Arc, Mutex, Weak};
#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-audio"))]
use wasm_bindgen::JsValue;

// ============================================================================
// wasm32 DOM backend (`feature = "web-audio"`, plus video via `web-video`)
// ============================================================================

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-audio"))]
#[derive(Default)]
pub(crate) struct Native {
    pub(super) element: Option<WebElement>,
    #[cfg(feature = "web-video")]
    pub(super) tracks: TextTrackRegistry,
    #[cfg(feature = "web-video")]
    pub(super) ass_tracks: ass_tracks::WebAssTracks,
    #[cfg(feature = "web-video")]
    pub(super) owned_track_urls: OwnedTrackUrls,
    #[cfg(feature = "web-video")]
    pub(super) pip_active: bool,
    #[cfg(feature = "web-video")]
    pub(super) pip_native_captions: bool,
    #[cfg(feature = "web-video")]
    pub(super) live_stream: media_stream::LiveStreamSlot,
    #[cfg(feature = "web-video")]
    pub(super) custom: custom::CustomSourceSlot<custom::CustomAttach>,
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-audio"))]
impl Native {
    fn is_live_stream(&self) -> bool {
        #[cfg(feature = "web-video")]
        {
            self.live_stream.is_live_stream()
        }
        #[cfg(not(feature = "web-video"))]
        {
            false
        }
    }

    pub(super) fn is_custom_source(&self) -> bool {
        #[cfg(feature = "web-video")]
        {
            self.custom.is_custom()
        }
        #[cfg(not(feature = "web-video"))]
        {
            false
        }
    }

    pub(super) fn is_custom_attaching(&self) -> bool {
        #[cfg(feature = "web-video")]
        {
            self.custom.is_attaching()
        }
        #[cfg(not(feature = "web-video"))]
        {
            false
        }
    }
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
pub(super) fn create_media_stream(stream: JsValue) -> Player {
    let mut ctl = Control { muted: true, kind: Kind::Video, live_stream: true, ..Control::default() };
    let slot = match media_stream::validate_stream(&stream) {
        Ok(()) if media_stream::is_stream_ended_value(&stream) => {
            ctl.end_live();
            media_stream::LiveStreamSlot::Closed
        }
        Ok(()) => media_stream::LiveStreamSlot::Live(stream),
        Err(err) => {
            ctl.fail(err.to_owned());
            media_stream::LiveStreamSlot::Closed
        }
    };
    let shared = Arc::new(Shared {
        source: MediaSource::Url("mediastream:".to_owned()),
        headers: Vec::new(),
        audio: None,
        kind: Kind::Video,
        video_only: false,
        ctl: Mutex::new(ctl),
        wakes: Mutex::new(Vec::new()),
        waker: WakerSlot::default(),
        notified: AtomicU64::new(0),
        native: Mutex::new(Native { live_stream: slot, ..Native::default() }),
        grade: Default::default(),
        backend: &BACKEND,
    });
    register_enable_hook();
    Player { surface: NativeSurface::with_video_source(shared.clone()), shared }
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
pub(super) fn create_custom(
    attach: impl FnOnce(JsValue) -> Option<custom::CustomCleanup> + 'static,
) -> Player {
    let attach: custom::CustomAttach = Box::new(attach);
    let ctl = Control { muted: true, kind: Kind::Video, ..Control::default() };
    let shared = Arc::new(Shared {
        source: MediaSource::Url("custom:".to_owned()),
        headers: Vec::new(),
        audio: None,
        kind: Kind::Video,
        video_only: false,
        ctl: Mutex::new(ctl),
        wakes: Mutex::new(Vec::new()),
        waker: WakerSlot::default(),
        notified: AtomicU64::new(0),
        native: Mutex::new(Native {
            custom: custom::CustomSourceSlot::Pending(attach),
            ..Native::default()
        }),
        grade: Default::default(),
        backend: &BACKEND,
    });
    register_enable_hook();
    Player { surface: NativeSurface::with_video_source(shared.clone()), shared }
}

/// Runs a web turn under `Shared::native` and `Shared::ctl` while keeping deferred custom-source
/// callbacks outside the lock scope so every attach, cleanup, and uninvoked-callback drop runs
/// strictly after both mutexes release (including on unwind).
#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
fn with_custom_turn<R>(
    shared: &Arc<Shared>,
    f: impl FnOnce(&mut Native, &mut Control, &mut custom::DeferredCustomHooks) -> R,
) -> R {
    struct TurnDeferred<'a>(&'a Shared, custom::DeferredCustomHooks);
    impl Drop for TurnDeferred<'_> {
        fn drop(&mut self) {
            let deferred = std::mem::take(&mut self.1);
            if deferred.pending_attach.is_some() {
                lock(&self.0.native).custom.finish_attach();
            }
            drop(deferred);
        }
    }
    let mut deferred = TurnDeferred(shared.as_ref(), custom::DeferredCustomHooks::default());
    let out = {
        let mut native = lock(&shared.native);
        let mut ctl = lock(&shared.ctl);
        f(&mut native, &mut ctl, &mut deferred.1)
    };
    let hooks = std::mem::take(&mut deferred.1);
    drop(deferred);
    finish_custom_hooks(shared, hooks);
    out
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
fn finish_custom_hooks(shared: &Arc<Shared>, deferred: custom::DeferredCustomHooks) {
    let mut attach_guard = custom::AttachGuard::new(deferred.pending_attach.is_some(), || {
        lock(&shared.native).custom.finish_attach();
    });
    drop(deferred.dropped_attaches);
    for cleanup in deferred.pending_cleanups {
        cleanup();
    }
    let Some(pending) = deferred.pending_attach else {
        return;
    };
    let cleanup = (pending.attach)(pending.element);
    let mut stale_cleanup = None;
    let mut replaced_cleanup = None;
    {
        let mut native = lock(&shared.native);
        native.custom.finish_attach();
        attach_guard.disarm();
        let ctl = lock(&shared.ctl);
        let same_element = native
            .element
            .as_mut()
            .filter(|el| Rc::ptr_eq(&el.play_gen, &pending.play_gen));
        match same_element {
            Some(el) => {
                replaced_cleanup = std::mem::replace(&mut el.custom_cleanup, cleanup);
                if !ctl.failed() && ctl.playing() && !ctl.stage.ready() && !el.primed_play {
                    el.primed_play = true;
                    element::set_playback_rate(&el.media, ctl.rate);
                    if el.media.paused() {
                        el.start_play(shared);
                    }
                }
            }
            None => {
                stale_cleanup = cleanup;
            }
        }
    }
    drop(replaced_cleanup);
    if let Some(cleanup) = stale_cleanup {
        cleanup();
    }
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
pub(super) fn created(shared: &Arc<Shared>) {
    {
        let native = lock(&shared.native);
        if native.is_live_stream() || native.is_custom_source() {
            return;
        }
    }
    if shared.audio.is_some() {
        lock(&shared.ctl).fail("paired video and audio sources (Player::tracks) aren't supported on web yet; use Player::web_custom with MediaSource (MSE)".into());
        return;
    }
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
pub(super) fn probe(native: &mut Native, source: &MediaSource, headers: &[(String, String)], kind: Kind) -> Result<Meta, String> {
    if native.is_live_stream() {
        return Err("headless media probing isn't supported for live MediaStreams on web".into());
    }
    if native.is_custom_source() {
        return Err("headless media probing isn't supported for custom web sources".into());
    }
    validate_source(source, headers, kind)?;
    Err("headless media probing isn't supported on web".into())
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-audio"))]
pub(super) fn decode(native: &mut Native, source: &MediaSource, headers: &[(String, String)], _: VirtualFrameRequest) -> Result<(VirtualPicture, f64), String> {
    if native.is_live_stream() {
        return Err("headless video decoding isn't supported for live MediaStreams on web".into());
    }
    if native.is_custom_source() {
        return Err("headless video decoding isn't supported for custom web sources".into());
    }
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
    #[cfg(feature = "web-video")]
    with_custom_turn(shared, |native, ctl, deferred| {
        let mut host = DomMediaHost::new(shared, native, deferred);
        let _ = run_web_turn(ctl, &shared.source, &shared.headers, &mut host, rune_core::time::now(), false);
    });
    #[cfg(not(feature = "web-video"))]
    {
        let mut native = lock(&shared.native);
        let mut ctl = lock(&shared.ctl);
        let mut host = DomMediaHost::new(shared, &mut native);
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
pub(super) fn is_buffering(shared: &Shared) -> bool {
    if !playback_enabled() {
        return false;
    }
    let c = lock(&shared.ctl);
    c.playing() && !c.failed() && !c.ended() && c.buffering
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
        let (active, wake) = with_custom_turn(shared, |native, ctl, deferred| {
            let mut host = DomMediaHost::new(shared, native, deferred);
            host.surface = Some(surface);
            let active = run_web_turn(
                ctl,
                &shared.source,
                &shared.headers,
                &mut host,
                rune_core::time::now(),
                true,
            );
            let surface_wake = host.surface_wake.take();
            drop(host);
            ass_tracks::sync_in_turn(native, ctl);
            (active, surface_wake)
        });
        if let Some(wake) = wake {
            wake();
        }
        active
    }
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-audio"))]
pub(super) fn due(shared: &Shared) -> Option<Instant> {
    let now = rune_core::time::now();
    #[cfg(feature = "web-video")]
    {
        let native = lock(&shared.native);
        let rvfc_supported =
            native.element.as_ref().is_some_and(|el| el.tracker.rvfc_supported());
        let ctl = lock(&shared.ctl);
        let base = next_due(&ctl, rvfc_supported, now);
        ass_tracks::clamp_due(&native, &ctl, base, now)
    }
    #[cfg(not(feature = "web-video"))]
    {
        next_due(&lock(&shared.ctl), false, now)
    }
}


#[cfg(test)]
#[path = "web/tests.rs"]
mod tests;

#[cfg(test)]
#[path = "web/pre_enable_tests.rs"]
mod pre_enable_tests;

#[cfg(test)]
#[path = "web/media_stream_tests.rs"]
mod media_stream_tests;

#[cfg(test)]
#[path = "web/custom_tests.rs"]
mod custom_tests;

#[cfg(test)]
#[path = "web/buffering_tests.rs"]
mod buffering_tests;

#[cfg(test)]
#[path = "web/rvfc_tests.rs"]
mod rvfc_tests;
