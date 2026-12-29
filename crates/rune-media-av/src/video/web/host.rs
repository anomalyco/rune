//! [`WebMediaHost`] implementation backed by the browser's detached `<video>` / `<audio>` element.

use super::super::phases::Item;
use super::super::{Kind, MediaStream, Meta, Shared};
use super::Native;
#[cfg(feature = "web-video")]
use super::custom::{DeferredCustomHooks, PendingAttach, create_for_custom};
use super::element::{WebElement, WebSource, set_playback_rate, set_sink_id};
#[cfg(feature = "web-video")]
use super::state::{FrameSample, should_cancel_rvfc_on_pause};
use super::state::{
    HAVE_METADATA, WebMediaHost, classify_buffering, effective_duration, item_from_dom,
    parse_metadata, sanitize_time,
};
#[cfg(feature = "web-video")]
use super::tracks;
#[cfg(feature = "web-video")]
use crate::native_surface::NativeSurface;
#[cfg(feature = "web-video")]
use std::rc::Rc;
use std::sync::Arc;
use wasm_bindgen::{JsCast, JsValue};

pub(super) struct DomMediaHost<'a> {
    pub(super) shared: &'a Arc<Shared>,
    pub(super) native: &'a mut Native,
    #[cfg(feature = "web-video")]
    pub(super) surface: Option<&'a NativeSurface>,
    #[cfg(feature = "web-video")]
    pub(super) surface_wake: Option<rune_core::Waker>,
    /// The object URL `stream_url` made for the element `create_element` is about to make.
    pub(super) pending_url: Option<String>,
    /// Deferred `Player::web_custom` callbacks held outside the `Shared::native` and
    /// `Shared::ctl` lock scope so they run or drop strictly after both mutexes release.
    #[cfg(feature = "web-video")]
    pub(super) deferred: &'a mut DeferredCustomHooks,
}

impl<'a> DomMediaHost<'a> {
    pub(super) fn new(
        shared: &'a Arc<Shared>,
        native: &'a mut Native,
        #[cfg(feature = "web-video")] deferred: &'a mut DeferredCustomHooks,
    ) -> Self {
        Self {
            shared,
            native,
            #[cfg(feature = "web-video")]
            surface: None,
            #[cfg(feature = "web-video")]
            surface_wake: None,
            pending_url: None,
            #[cfg(feature = "web-video")]
            deferred,
        }
    }
}

impl DomMediaHost<'_> {
    /// Extracts any `Player::web_custom` teardown callback so it runs after locks drop, then
    /// drops the active `WebElement`.
    fn drop_current_element(&mut self) {
        #[cfg(feature = "web-video")]
        if let Some(cleanup) = self
            .native
            .element
            .as_mut()
            .and_then(|el| el.custom_cleanup.take())
        {
            self.deferred.pending_cleanups.push(cleanup);
        }
        self.native.element = None;
    }

    fn attach_element(
        &mut self,
        #[cfg_attr(not(feature = "web-video"), allow(unused_mut))] mut el: WebElement,
    ) {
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
    }
}

impl WebMediaHost for DomMediaHost<'_> {
    fn has_element(&self) -> bool {
        self.native.element.is_some()
    }

    fn is_custom_source(&self) -> bool {
        self.native.is_custom_source()
    }

    fn is_custom_attaching(&self) -> bool {
        self.native.is_custom_attaching()
    }

    fn stream_url(&mut self, stream: &MediaStream) -> Result<String, String> {
        let bytes = stream
            .read_to_end()
            .map_err(|e| format!("can't read the media stream: {e}"))?;
        let array = js_sys::Uint8Array::from(bytes.as_slice());
        // A *sequence of* buffer sources: a bare `Uint8Array` would be read as an array of its
        // numbers, turning every byte into text and corrupting binary media.
        let parts = js_sys::Array::of1(array.as_ref());
        let bag = web_sys::BlobPropertyBag::new();
        bag.set_type(stream.mime());
        let blob = web_sys::Blob::new_with_buffer_source_sequence_and_options(parts.as_ref(), &bag)
            .map_err(|e| format!("can't make a media blob: {e:?}"))?;
        let url = web_sys::Url::create_object_url_with_blob(&blob)
            .map_err(|e| format!("can't make a media object URL: {e:?}"))?;
        self.pending_url = Some(url.clone());
        Ok(url)
    }

    fn create_element(
        &mut self,
        url: &str,
        kind: Kind,
        muted: bool,
        volume: f32,
    ) -> Result<(), String> {
        // Drop any prior element first so a replaced live/custom source clears `srcObject` / runs
        // its deferred teardown callback.
        self.drop_current_element();
        #[cfg(feature = "web-video")]
        if self.native.live_stream.is_live_stream() {
            let Some(stream) = self.native.live_stream.stream() else {
                return Err("live MediaStream is no longer attached".into());
            };
            let el = match WebElement::new(
                self.shared,
                WebSource::MediaStream(stream),
                Kind::Video,
                muted,
                volume,
            ) {
                Ok(el) => el,
                Err(err) => {
                    self.native.live_stream.close();
                    return Err(err);
                }
            };
            self.attach_element(el);
            return Ok(());
        }
        #[cfg(feature = "web-video")]
        if self.native.custom.is_custom() {
            let shared = self.shared;
            let (attach, (el, element, play_gen)) = create_for_custom(
                &mut self.native.custom,
                &mut self.deferred.dropped_attaches,
                || {
                    let el = WebElement::new(
                        shared,
                        WebSource::Custom,
                        Kind::Video,
                        muted,
                        volume,
                    )?;
                    let element = JsValue::from(el.media.clone());
                    let play_gen = Rc::clone(&el.play_gen);
                    Ok((el, element, play_gen))
                },
            )?;
            if let Some(prev) = self.deferred.pending_attach.replace(PendingAttach {
                attach,
                element,
                play_gen,
            }) {
                self.deferred.dropped_attaches.push(prev.attach);
            }
            self.attach_element(el);
            return Ok(());
        }
        let object_url = self.pending_url.take().filter(|pending| pending == url);
        let el = match WebElement::new(
            self.shared,
            WebSource::Url {
                url,
                object_url: object_url.clone(),
            },
            kind,
            muted,
            volume,
        ) {
            Ok(el) => el,
            Err(err) => {
                if let Some(object_url) = object_url {
                    web_sys::Url::revoke_object_url(&object_url).ok();
                }
                return Err(err);
            }
        };
        self.attach_element(el);
        Ok(())
    }

    fn drop_element(&mut self) {
        self.drop_current_element();
        #[cfg(feature = "web-video")]
        {
            if let Some(pending) = self.deferred.pending_attach.take() {
                self.deferred.dropped_attaches.push(pending.attach);
            }
            self.native.live_stream.close();
            if let Some(uninvoked) = self.native.custom.close() {
                self.deferred.dropped_attaches.push(uninvoked);
            }
            self.native.pip_active = false;
            self.native.ass_tracks.reset_active();
            let _ = self.native.tracks.clear_active_cues();
        }
    }

    fn stop_live_ended(&mut self) {
        #[cfg(feature = "web-video")]
        {
            if let Some(el) = &mut self.native.element {
                el.stop_live_ended();
            }
            self.native.live_stream.close();
        }
    }

    fn set_live_liveness_poll(&mut self, enabled: bool) {
        #[cfg(feature = "web-video")]
        if let Some(el) = &mut self.native.element {
            el.set_live_liveness_poll(enabled);
        }
        #[cfg(not(feature = "web-video"))]
        let _ = enabled;
    }

    fn item(&mut self, kind: Kind) -> Item {
        let Some(el) = &mut self.native.element else {
            return Item::Loading;
        };
        let err = el.media.error().map(|e| (e.code(), e.message()));
        #[cfg(feature = "web-video")]
        let (w, h) = el
            .video
            .as_ref()
            .map_or((0, 0), |v| (v.video_width(), v.video_height()));
        #[cfg(not(feature = "web-video"))]
        let (w, h) = (0, 0);
        let duration = effective_duration(el.media.duration(), el.is_live_stream());
        let item = item_from_dom(
            err.as_ref().map(|(c, m)| (*c, m.as_str())),
            el.media.ready_state(),
            duration,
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
        let (w, h) = el
            .video
            .as_ref()
            .map_or((0, 0), |v| (v.video_width(), v.video_height()));
        #[cfg(not(feature = "web-video"))]
        let (w, h) = (0, 0);
        parse_metadata(
            effective_duration(el.media.duration(), el.is_live_stream()),
            w,
            h,
            kind,
        )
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

    fn set_output_device(&mut self, uid: Option<&str>) {
        if let Some(el) = &self.native.element {
            set_sink_id(&el.media, uid.unwrap_or(""));
        }
    }

    fn seek_to(&mut self, at: f64, exact: bool) {
        let Some(el) = &self.native.element else {
            return;
        };
        if el.is_live_stream() {
            return;
        }
        #[cfg(feature = "web-video")]
        el.arm_rvfc();
        let at = sanitize_time(at);
        if !exact
            && el.media.ready_state() >= HAVE_METADATA
            && let Ok(func) =
                js_sys::Reflect::get(el.media.as_ref(), &JsValue::from_str("fastSeek"))
            && let Ok(func) = func.dyn_into::<js_sys::Function>()
            && func
                .call1(el.media.as_ref(), &JsValue::from_f64(at))
                .is_ok()
        {
            return;
        }
        el.media.set_current_time(at);
    }

    fn set_rate(&mut self, rate: f32) {
        let Some(el) = &mut self.native.element else {
            return;
        };
        if rate > 0.0 {
            set_playback_rate(&el.media, rate);
            if el.media.paused() {
                el.start_play(self.shared);
            }
            el.primed_play = false;
        } else {
            el.waiting.set(false);
            el.play_gen.set(el.play_gen.get().wrapping_add(1));
            el.primed_play = false;
            #[cfg(feature = "web-video")]
            if should_cancel_rvfc_on_pause(el.tracker.has_uploaded(), el.media.seeking()) {
                el.cancel_rvfc();
            }
            if !el.media.paused() {
                el.media.pause().ok();
            }
        }
    }

    fn restart(&mut self, rate: f32) {
        let Some(el) = &mut self.native.element else {
            return;
        };
        if el.is_live_stream() {
            return;
        }
        el.media.set_current_time(0.0);
        set_playback_rate(&el.media, rate);
        el.start_play(self.shared);
    }

    fn prime_play(&mut self, rate: f32) {
        #[cfg(feature = "web-video")]
        if self.native.custom.is_attaching() {
            return;
        }
        let Some(el) = &mut self.native.element else {
            return;
        };
        if !el.primed_play {
            el.primed_play = true;
            set_playback_rate(&el.media, rate);
            if el.media.paused() {
                el.start_play(self.shared);
            }
        }
    }

    fn cancel_prime_play(&mut self) {
        let Some(el) = &mut self.native.element else {
            return;
        };
        if el.primed_play {
            el.waiting.set(false);
            el.primed_play = false;
            el.play_gen.set(el.play_gen.get().wrapping_add(1));
            if !el.media.paused() {
                el.media.pause().ok();
            }
        }
    }

    fn current_time(&self) -> f64 {
        self.native
            .element
            .as_ref()
            .map_or(0.0, |el| sanitize_time(el.media.current_time()))
    }

    fn seeking(&self) -> bool {
        self.native
            .element
            .as_ref()
            .is_some_and(|el| !el.is_live_stream() && el.media.seeking())
    }

    fn ended(&self) -> bool {
        if let Some(el) = &self.native.element {
            #[cfg(feature = "web-video")]
            if el.is_live_ended() {
                return true;
            }
            return el.media.ended();
        }
        #[cfg(feature = "web-video")]
        if self.native.live_stream.is_ended() {
            return true;
        }
        false
    }

    fn buffering(&self) -> bool {
        let Some(el) = &self.native.element else {
            return false;
        };
        classify_buffering(
            el.media.error().is_some(),
            self.ended(),
            el.media.ready_state(),
            el.waiting.get(),
        )
    }

    fn arm_video_frame(&mut self) {
        #[cfg(feature = "web-video")]
        if let Some(el) = &self.native.element {
            el.arm_rvfc();
        }
    }

    fn maybe_push_frame(
        &mut self,
        next_id: &mut dyn FnMut() -> u64,
    ) -> Result<Option<f64>, String> {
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
