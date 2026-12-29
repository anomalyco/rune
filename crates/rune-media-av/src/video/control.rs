//! A clip's shared state: the control a `step` machine drives, the facts read once when it
//! opens, and what one pull tells the runtime.

#[doc(hidden)]
pub use crate::native_surface::{Pulled, Snapshot, fold};

use super::phases::{Event, Run, Stage, step};
use super::player::{Clock, Kind};
use super::source::MediaSource;
use super::{Backend, DEFAULT_FRAME, VirtualFrameRequest, WakerSlot, backend, playback_enabled};
use crate::lock::lock;
use crate::native_surface::NativeSurface;
use rune_core::machine::Seq;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

/// [`fold`] for an element that isn't pulled this frame (out of sight, transparent): what it
/// last heard, without pulling a frame. Nothing for a surface with no video.
#[doc(hidden)]
pub fn fold_unpulled(signature: u64, surface: &NativeSurface) -> u64 {
    surface.fold_unpulled_video(signature)
}

/// How a [`Player`](super::Player)'s most recently presented video frame reached its surface.
///
/// Reflects last-frame semantics and may change if playback falls back (for example from native
/// D3D12 decode to the D3D11 shared-ring copy path on Windows).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum DecodePath {
    /// Decoded directly into a GPU texture sampled in place with no CPU or GPU copy.
    Direct,
    /// Decoded on the GPU and copied on the GPU into a shared texture before sampling.
    GpuCopy,
    /// Decoded in system memory and uploaded to a GPU texture by the decoder thread.
    CpuUpload,
    /// Decoded in system memory and pushed as CPU byte planes.
    Software,
}

impl DecodePath {
    /// Short diagnostic label used by `rune_core::marks` and `RUNE_VIDEO_LOG`.
    #[cfg_attr(not(all(target_os = "windows", feature = "windows-media")), allow(dead_code))]
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Direct => "direct",
            Self::GpuCopy => "gpu-copy",
            Self::CpuUpload => "cpu-upload",
            Self::Software => "software",
        }
    }
}

/// Clip facts read once when it opens.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Meta {
    pub duration: f64,
    /// None for audio.
    pub size: Option<(u32, u32)>,
    /// Nominal seconds per frame when the video stream reports a positive rate; `None` for audio
    /// or streams without a reported rate.
    pub frame: Option<f64>,
    /// The clip has a sound track the player can play.
    pub sound: bool,
}

#[doc(hidden)]
pub struct Shared {
    pub(super) source: MediaSource,
    /// HTTP request headers for a URL source. Never logged.
    pub(super) headers: Vec<(String, String)>,
    /// Optional separate audio leg for [`Player::tracks`](super::Player::tracks).
    pub(super) audio: Option<super::source::TrackSource>,
    pub(super) kind: Kind,
    pub(super) video_only: bool,
    pub(super) ctl: Mutex<Control>,
    pub(super) wakes: Mutex<Vec<Weak<rune_core::live::Wake>>>,
    pub(super) waker: WakerSlot,
    /// The generation windows last heard about.
    pub(super) notified: AtomicU64,
    pub(super) native: Mutex<backend::Native>,
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    pub(super) text_tracks: super::text_track::TextTrackSlot,
    pub(super) grade: super::grade::GradeSlot,
    pub(super) backend: &'static Backend,
}

impl Shared {
    #[doc(hidden)]
    pub fn snapshot(&self) -> Snapshot {
        let c = lock(&self.ctl);
        Snapshot {
            kind: self.kind,
            state: c.state(),
            time: c.time,
            duration: c.duration,
            size: c.size,
            rate: c.rate,
            looping: c.looping,
            muted: c.muted,
        }
    }

    /// Redraw every window that has drawn this player. Safe from any thread.
    pub(super) fn wake_windows(&self) {
        let wakes: Vec<_> = lock(&self.wakes).iter().filter_map(Weak::upgrade).collect();
        for wake in wakes {
            wake.notify();
        }
    }

    /// Tell the app's waker (and, outside a frame, the windows) that the state changed.
    /// Call with no locks held.
    pub(super) fn settle(&self, windows: bool) {
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        self.sync_text_tracks();
        let generation = lock(&self.ctl).generation;
        self.waker.tell(generation);
        if self.notified.swap(generation, Ordering::AcqRel) != generation && windows {
            self.wake_windows();
        }
    }

    fn register(&self, wake: &Arc<rune_core::live::Wake>) {
        let mut wakes = lock(&self.wakes);
        wakes.retain(|w| w.strong_count() > 0);
        if !wakes.iter().any(|w| std::ptr::eq(w.as_ptr(), Arc::as_ptr(wake))) {
            wakes.push(Arc::downgrade(wake));
        }
    }

    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    pub(super) fn text_track_time(&self) -> f64 {
        let (time, live) = {
            let c = lock(&self.ctl);
            (c.time, c.live())
        };
        backend::live_time(self, live).unwrap_or(time)
    }

    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    pub(super) fn sync_text_tracks(&self) -> bool {
        if !self.text_tracks.has_active() {
            return false;
        }
        let pos = self.text_track_time();
        if self.text_tracks.sync_at(pos) {
            let mut ctl = lock(&self.ctl);
            ctl.generation = ctl.generation.wrapping_add(1);
            true
        } else {
            false
        }
    }

    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    pub(super) fn clamp_due_for_text_tracks(
        &self,
        due: Option<rune_core::time::Instant>,
        active: bool,
    ) -> Option<rune_core::time::Instant> {
        let current_due = due?;
        if !active || !self.text_tracks.has_active() {
            return Some(current_due);
        }
        let (time, live, playing, rate) = {
            let c = lock(&self.ctl);
            (c.time, c.live(), c.playing(), c.rate)
        };
        if !playing || !rate.is_finite() || rate <= 0.0 {
            return Some(current_due);
        }
        let pos = super::text_track::sanitize_time(backend::live_time(self, live).unwrap_or(time));
        let Some(next) = self.text_tracks.next_boundary_after(pos) else {
            return Some(current_due);
        };
        let delta_secs = ((next - pos) / f64::from(rate)).clamp(super::WAKE_MIN, 3600.0);
        match Duration::try_from_secs_f64(delta_secs).ok().and_then(|d| rune_core::time::now().checked_add(d)) {
            Some(cue_due) => Some(current_due.min(cue_due)),
            None => Some(current_due),
        }
    }

    /// Headless: open the clip synchronously, once.
    pub(super) fn open_now(&self) {
        let mut native = lock(&self.native);
        if !lock(&self.ctl).opened() {
            let meta = if self.source.is_live()
                || self.audio.as_ref().is_some_and(|a| a.source.is_live())
            {
                Err("live media streams cannot be opened in headless virtual-clock mode".into())
            } else {
                let mut res = (self.backend.probe)(&mut native, &self.source, &self.headers, self.kind);
                if let (Ok(v_meta), Some(audio)) = (&mut res, &self.audio) {
                    // Probe the audio leg into a temporary `Native` so the video leg's cached
                    // still/virtual reader stays intact.
                    let mut audio_native = backend::Native::default();
                    match (self.backend.probe)(&mut audio_native, &audio.source, &audio.headers, Kind::Audio) {
                        Ok(a_meta) if a_meta.sound => {
                            if let Some(d) = a_meta.known_duration() {
                                v_meta.duration = d;
                            }
                            v_meta.sound = true;
                        }
                        Ok(_) => res = Err("audio source has no playable audio track".into()),
                        Err(e) => res = Err(e),
                    }
                }
                res
            };
            // On `wasm32-unknown-unknown`, `backend::probe` always returns `Err`, so skip linking
            // the MP4/MKV/Ogg chapter and stream-info container parsers behind the fn-ptr call.
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            let (chapters, video_streams) = if meta.is_ok() {
                let ch = super::chapters::read_source_chapters(&self.source);
                let vs = if self.kind == Kind::Video {
                    super::stream_info::read_source_streams(&self.source).video
                } else {
                    Vec::new()
                };
                (ch, vs)
            } else {
                (Vec::new(), Vec::new())
            };
            {
                let mut c = lock(&self.ctl);
                c.open(meta);
                c.chapters_loaded = true;
                c.video_streams_loaded = true;
                #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
                {
                    if !chapters.is_empty() {
                        c.set_chapters(chapters);
                    }
                    if !video_streams.is_empty() {
                        c.merge_video_streams(video_streams);
                    }
                }
            }
            drop(native);
            self.settle(false);
        }
    }

    /// Headless audio: playback time follows the runtime clock of this thread, if one steps.
    pub(super) fn follow_clock(&self) {
        if self.kind != Kind::Audio || playback_enabled() {
            return;
        }
        let Some(now) = super::headless_clock() else { return };
        if lock(&self.ctl).playing() {
            self.open_now();
        }
        lock(&self.ctl).advance_virtual(now);
        self.settle(false);
    }

    /// Runs on the UI thread for each element that draws this player, once per frame.
    #[doc(hidden)]
    pub fn pull(
        self: &Arc<Self>,
        surface: &NativeSurface,
        clock: Clock,
        wake: &Arc<rune_core::live::Wake>,
        drawn_px: Option<(u32, u32)>,
    ) -> Pulled {
        self.register(wake);
        if self.kind == Kind::Audio {
            // Nothing to draw: the element only re-runs its view when the state changes.
            let decode = match clock {
                Clock::Virtual(_) => {
                    if !lock(&self.ctl).opened() {
                        let start = rune_core::time::now();
                        self.open_now();
                        start.elapsed()
                    } else {
                        Duration::ZERO
                    }
                }
                Clock::Display(_) => {
                    (self.backend.drive)(self);
                    Duration::ZERO
                }
            };
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            if self.sync_text_tracks() {
                self.settle(false);
            }
            return Pulled { active: false, generation: lock(&self.ctl).generation, due: None, decode };
        }
        let (active, due, decode) = match clock {
            Clock::Virtual(now) => {
                let (active, decode) = self.pull_virtual(surface, now, drawn_px);
                (active, None, decode)
            }
            Clock::Display(target) => ((self.backend.pull)(self, surface, target), (self.backend.due)(self), Duration::ZERO),
        };
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        let due = {
            self.sync_text_tracks();
            self.clamp_due_for_text_tracks(due, active)
        };
        let due = self.sync_grade_cadence(surface, clock, due, active);
        let (pulled, clear_surface) = {
            let mut c = lock(&self.ctl);
            let clear_surface = matches!(c.run, Run::Failed { drawn: false, .. });
            let _ = step(&mut c, Event::Drawn);
            (Pulled { active: active && !c.failed(), generation: c.generation, due, decode }, clear_surface)
        };
        if clear_surface && surface.latest().is_some() {
            surface.clear();
        }
        self.settle(false);
        pulled
    }

    /// Headless: decode the frame at the virtual playback time, synchronously, measuring the
    /// open + decode wall time so headless traces report it separately from UI `cpu_ms`.
    fn pull_virtual(&self, surface: &NativeSurface, now: f64, drawn_px: Option<(u32, u32)>) -> (bool, Duration) {
        let mut decode = Duration::ZERO;
        if !lock(&self.ctl).opened() {
            let start = rune_core::time::now();
            self.open_now();
            decode += start.elapsed();
        }
        let mut native = lock(&self.native);
        let (meta, frame, shown) = {
            let mut c = lock(&self.ctl);
            let Some(meta) = c.meta.filter(|_| !c.failed()) else { return (false, decode) };
            c.advance_virtual(now);
            (meta, meta.frame_index(c.time), c.shown)
        };
        let requested_cap = match meta.size {
            Some(natural) => super::virtual_plan::DrawnCap::requested_max_side(natural, drawn_px),
            None => drawn_px
                .and_then(|(w, h)| (w > 0 && h > 0).then(|| w.max(h)))
                .unwrap_or(u32::MAX),
        };
        let cache_hit = matches!(
            shown,
            Some((shown_frame, shown_cap)) if shown_frame == frame && requested_cap <= shown_cap
        );
        if !cache_hit {
            let start = rune_core::time::now();
            let req = VirtualFrameRequest {
                at: meta.frame_time(frame),
                frame_step: meta.frame_step(),
                drawn_px,
            };
            let decoded = (self.backend.decode)(&mut native, &self.source, &self.headers, req);
            let mut c = lock(&self.ctl);
            let id = c.next_frame_id();
            match decoded.and_then(|(pic, pts)| {
                let pic_max = pic.max_side();
                pic.push_to(surface, id).map(|()| (pts, pic_max))
            }) {
                Ok((pts, pic_max)) => {
                    c.shown = Some((frame, requested_cap.max(pic_max)));
                    c.presented = Some(c.clamp_time(pts));
                }
                Err(e) => {
                    c.shown = Some((frame, requested_cap));
                    c.fail(e);
                }
            }
            decode += start.elapsed();
        }
        (lock(&self.ctl).playing(), decode)
    }
}

impl Meta {
    /// Nominal seconds per frame, falling back to 30 fps for internal snapping when unknown.
    pub(crate) fn frame_step(&self) -> f64 {
        self.frame.filter(|f| f.is_finite() && *f > 0.0).unwrap_or(DEFAULT_FRAME)
    }
    /// Finite, strictly positive clip duration in seconds, or `None` when unknown.
    pub(crate) fn known_duration(&self) -> Option<f64> {
        (self.duration.is_finite() && self.duration > 0.0).then_some(self.duration)
    }
    pub(crate) fn frames(&self) -> i64 {
        let Some(duration) = self.known_duration() else {
            return i64::MAX;
        };
        ((duration / self.frame_step()).round() as i64).max(1)
    }
    pub(crate) fn frame_index(&self, t: f64) -> i64 {
        let t = if t.is_finite() { t.max(0.0) } else { 0.0 };
        ((t / self.frame_step() + 1e-6).floor() as i64).clamp(0, self.frames() - 1)
    }
    /// The middle of frame `i`, so decoders never land on a neighbour's boundary.
    pub(crate) fn frame_time(&self, i: i64) -> f64 {
        let t = (i.max(0) as f64 + 0.5) * self.frame_step();
        self.known_duration().map_or(t, |d| t.min(d))
    }
    /// The start timestamp of frame `i`, centred in Windows `Landing::keeps`'s window.
    #[cfg(all(target_os = "windows", feature = "windows-media"))]
    pub(crate) fn frame_start(&self, i: i64) -> f64 {
        let t = i.max(0) as f64 * self.frame_step();
        self.known_duration().map_or(t, |d| t.min(d))
    }
    /// Target frame index and clamped step delta from `base`, or `None` when `frames == 0` or
    /// already at the clamped clip end.
    pub(crate) fn step_from(&self, base: f64, frames: i32) -> Option<(i64, i32)> {
        if frames == 0 {
            return None;
        }
        let cur = self.frame_index(base);
        let last = self.frames() - 1;
        let next = cur.saturating_add(i64::from(frames)).clamp(0, last);
        if next == cur {
            return None;
        }
        let delta = (next - cur).clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
        Some((next, delta))
    }
}

/// A seek recorded on the handle, waiting to be carried out.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Seek {
    pub at: f64,
    pub exact: bool,
}

impl Seek {
    pub(crate) const fn exact(at: f64) -> Self {
        Self { at, exact: true }
    }
}

/// A position change recorded on the handle, waiting to be carried out.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Pending {
    Seek(Seek),
    /// Step by `frames` video pictures (non-zero), pausing playback.
    Step(i32),
}

/// A clip's state, stepped by [`phases::step`](super::phases::step).
#[derive(Clone, Debug)]
pub(crate) struct Control {
    pub(super) kind: Kind,
    pub(super) video_only: bool,
    /// Live browser `MediaStream` source (`Player::web_media_stream`): no finite duration,
    /// non-seekable, non-looping, and non-restartable once ended.
    pub(super) live_stream: bool,
    // Intent, from the handle.
    pub rate: f32,
    pub looping: bool,
    /// Allows an audio player to keep playing when the hosting Android `Activity` enters `onStop`.
    pub(crate) background_playback: bool,
    pub muted: bool,
    pub volume: f32,
    pub output_device: Option<String>,
    pub(super) output_generation: u64,
    /// Preload was requested on a video clip before live playback was enabled.
    #[cfg_attr(not(any(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"), test)), allow(dead_code))]
    pub(crate) preloaded: bool,
    /// Set on web when `HTMLMediaElement.play()` rejects with `NotAllowedError` (staying `true`
    /// and paused across `Loading -> Ready` if rejected before metadata arrives); cleared on
    /// `play`, `pause`, `seek`/`seek_fast`, or terminal failure. Always `false` off web.
    pub(crate) autoplay_blocked: bool,
    /// Set on Android while playback is paused due to `AUDIOFOCUS_LOSS_TRANSIENT` so an explicit
    /// `pause()` cancels auto-resume on `AUDIOFOCUS_GAIN`. Cleared on `play`, `pause`, `step`,
    /// failure, release, or parking. Always `false` off Android.
    #[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
    pub(crate) focus_interrupted: bool,
    /// Set by an explicit `Event::Play` until the next Android audio-focus sync consumes it, so an
    /// earlier unconsumed native focus loss cannot overwrite a newer `play()` call before the next
    /// frame pull. Cleared on `pause`, `step`, failure, release, parking, or end.
    #[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
    pub(crate) play_pending_focus_sync: bool,
    /// Set while active playback is stalled waiting for source bytes (or for the player item to
    /// finish loading). Cleared on pause, step, end, failure, release, or parking.
    #[cfg_attr(
        not(any(
            target_os = "android",
            target_os = "linux",
            all(target_os = "macos", feature = "macos-media"),
            all(target_os = "ios", feature = "ios-media"),
            all(target_os = "windows", feature = "windows-media"),
            all(target_arch = "wasm32", target_os = "unknown", feature = "web-audio"),
            test,
        )),
        allow(dead_code)
    )]
    pub(crate) buffering: bool,
    /// A seek or frame step not yet carried out, by a player, a poster, a decoder or the headless
    /// clock.
    pub(super) pending: Option<Pending>,
    // Reported by pulls and ticks.
    pub time: f64,
    /// Media presentation timestamp of the video picture currently on the surface (posters,
    /// player frames, parked frames, headless frames). `None` before any picture lands, for audio,
    /// or after failure.
    pub(super) presented: Option<f64>,
    /// Delivery path of the most recently presented video frame, when reported by the backend.
    pub(super) decode_path: Option<DecodePath>,
    pub duration: Option<f64>,
    pub size: Option<(u32, u32)>,
    pub meta: Option<Meta>,
    /// Chapter markers parsed from the container once opened, sorted by `start`.
    pub(super) chapters: Vec<super::Chapter>,
    /// Whether a chapter scan has already run or been scheduled for this clip.
    pub(super) chapters_loaded: bool,
    /// Discovered audio tracks and pending selection intent.
    pub(super) audio_tracks: super::audio_track::AudioTrackState,
    /// Discovered video stream metadata once opened.
    pub(super) video_streams: Vec<super::VideoStreamInfo>,
    /// Whether a container-header video-stream scan has already run or been scheduled.
    pub(super) video_streams_loaded: bool,
    pub(super) run: Run,
    pub(super) stage: Stage,
    /// Fences poster requests: a request for a new time or a native player taking over moves
    /// it on.
    pub(super) posters: Seq,
    /// Fences snap-before-step seeks: a newer snap, seek, play or step moves past earlier ones.
    pub(super) snaps: Seq,
    /// The time the current poster attempt asked for; None once a player took over.
    pub(super) poster_at: Option<f64>,
    /// The poster attempt started for a paused seek, until its frame lands or is overtaken.
    pub(super) poster_seeking: Option<rune_core::machine::Attempt>,
    pub(super) generation: u64,
    /// Monotonic counter bumped on playback discontinuities (seek, step, loop, rate change, or
    /// restart from end) so temporal post-processing flushes stale frame history.
    pub(super) discontinuity: u64,
    pub(super) frame_id: u64,
    /// Headless: `(frame_index, max_side_px)` of the picture currently on the surface.
    pub(super) shown: Option<(i64, u32)>,
}

impl Control {
    #[inline]
    pub(super) fn bump_discontinuity(&mut self) {
        self.discontinuity = self.discontinuity.wrapping_add(1);
    }

    #[inline]
    pub(super) fn set_rate_value(&mut self, rate: f32) {
        if self.rate.to_bits() != rate.to_bits() {
            self.bump_discontinuity();
        }
        self.rate = rate;
    }

    #[inline]
    pub(super) fn wrap_loop(&mut self, wrapped_time: f64) {
        if wrapped_time < self.time {
            self.bump_discontinuity();
        }
        self.time = wrapped_time;
    }

    /// Replaces the discovered audio-track list and active track ID, bumping `generation` on change.
    #[cfg_attr(
        not(any(
            all(target_os = "macos", feature = "macos-media"),
            all(target_os = "ios", feature = "ios-media"),
            all(target_os = "windows", feature = "windows-media"),
            target_os = "linux",
            test,
        )),
        allow(dead_code)
    )]
    pub(super) fn set_audio_tracks(
        &mut self,
        tracks: Vec<super::AudioTrackInfo>,
        active: Option<u64>,
    ) -> bool {
        if self.video_only {
            return false;
        }
        if self.audio_tracks.set_tracks(tracks, active) {
            self.generation = self.generation.wrapping_add(1);
            true
        } else {
            false
        }
    }

    /// Updates the active audio track ID, bumping `generation` on change.
    #[cfg_attr(
        not(any(
            all(target_os = "macos", feature = "macos-media"),
            all(target_os = "ios", feature = "ios-media"),
            all(target_os = "windows", feature = "windows-media"),
            target_os = "linux",
            test,
        )),
        allow(dead_code)
    )]
    pub(super) fn set_active_audio_track(&mut self, active: Option<u64>) -> bool {
        if self.video_only {
            return false;
        }
        if self.audio_tracks.set_active(active) {
            self.generation = self.generation.wrapping_add(1);
            true
        } else {
            false
        }
    }

    /// Replaces cached video stream metadata, bumping `generation` on change.
    #[cfg_attr(
        not(any(
            all(target_os = "macos", feature = "macos-media"),
            all(target_os = "ios", feature = "ios-media"),
            all(target_os = "windows", feature = "windows-media"),
            target_os = "linux",
            test,
        )),
        allow(dead_code)
    )]
    pub(super) fn set_video_streams(&mut self, streams: Vec<super::VideoStreamInfo>) -> bool {
        if self.kind == Kind::Audio || self.video_streams == streams {
            return false;
        }
        self.video_streams = streams;
        self.generation = self.generation.wrapping_add(1);
        true
    }

    /// Merges missing video stream fields from `streams` into cached metadata, bumping
    /// `generation` on change.
    #[cfg_attr(all(target_arch = "wasm32", target_os = "unknown"), allow(dead_code))]
    pub(super) fn merge_video_streams(&mut self, streams: Vec<super::VideoStreamInfo>) -> bool {
        if self.kind == Kind::Audio || streams.is_empty() {
            return false;
        }
        let mut next = self.video_streams.clone();
        super::stream_info::merge_video_streams(&mut next, &streams);
        if next == self.video_streams {
            return false;
        }
        self.video_streams = next;
        self.generation = self.generation.wrapping_add(1);
        true
    }

    /// Replaces cached chapter markers with the normalized list, bumping `generation` on change.
    #[cfg_attr(all(target_arch = "wasm32", target_os = "unknown"), allow(dead_code))]
    pub(super) fn set_chapters(&mut self, chapters: Vec<super::Chapter>) -> bool {
        let chapters = super::chapters::normalize(chapters);
        if self.chapters != chapters {
            self.chapters = chapters;
            self.generation = self.generation.wrapping_add(1);
            true
        } else {
            false
        }
    }
    /// Mirrors a backend's buffering signal into [`Self::buffering`] for active playback, bumping
    /// `generation` on a change so `set_waker` and views drawing the clip wake while `state()`
    /// stays `Playing`.
    #[cfg_attr(
        not(any(
            target_os = "linux",
            all(target_os = "windows", feature = "windows-media"),
            all(target_arch = "wasm32", target_os = "unknown", feature = "web-audio"),
            test,
        )),
        allow(dead_code)
    )]
    pub(super) fn sync_buffering(&mut self, waiting: bool) -> bool {
        let next = self.playing() && !self.failed() && !self.ended() && waiting;
        if self.buffering != next {
            self.buffering = next;
            self.generation = self.generation.wrapping_add(1);
            true
        } else {
            false
        }
    }
}

impl Default for Control {
    fn default() -> Self {
        Self {
            kind: Kind::Video,
            video_only: false,
            live_stream: false,
            rate: 1.0,
            looping: false,
            background_playback: false,
            muted: true,
            volume: 1.0,
            output_device: None,
            output_generation: 0,
            preloaded: false,
            autoplay_blocked: false,
            focus_interrupted: false,
            play_pending_focus_sync: false,
            buffering: false,
            pending: None,
            time: 0.0,
            presented: None,
            decode_path: None,
            duration: None,
            size: None,
            meta: None,
            chapters: Vec::new(),
            chapters_loaded: false,
            audio_tracks: super::audio_track::AudioTrackState::default(),
            video_streams: Vec::new(),
            video_streams_loaded: false,
            run: Run::default(),
            stage: Stage::default(),
            posters: Seq::default(),
            snaps: Seq::default(),
            poster_at: None,
            poster_seeking: None,
            generation: 0,
            discontinuity: 0,
            frame_id: 0,
            shown: None,
        }
    }
}
