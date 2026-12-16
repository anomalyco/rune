//! A clip's shared state: the control a `step` machine drives, the facts read once when it
//! opens, and what one pull tells the runtime.

use super::phases::{Event, Run, Stage, step};
use super::player::{Clock, Kind, PlayerState};
use super::source::MediaSource;
use super::{Backend, DEFAULT_FRAME, VirtualFrameRequest, WakerSlot, backend, playback_enabled};
use crate::lock::lock;
use crate::native_surface::NativeSurface;
use rune_core::machine::Seq;
use rune_core::time::Instant;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

/// What one pull tells the runtime.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pulled {
    /// Keep drawing frames: playing, or waiting on a seek.
    pub active: bool,
    /// Changes when state, duration or size change, so views reading them re-run.
    pub generation: u64,
    /// While active: no frame is needed before this, when the next picture is due. None asks
    /// for every refresh.
    pub due: Option<Instant>,
    /// Wall time spent opening or decoding a virtual-clock frame during this pull.
    /// Always `Duration::ZERO` on live display-clock pulls and cached frames.
    pub decode: Duration,
}

/// Folds one drawn video's `generation` into a frame's signature, which changes, re-running
/// views, only when some video's state does. Order-free, so paint order doesn't count.
#[doc(hidden)]
pub fn fold(signature: u64, generation: u64, key: usize) -> u64 {
    signature.wrapping_add((generation ^ (key as u64).rotate_left(32)).wrapping_mul(0x9e37_79b9_7f4a_7c15).rotate_left(31))
}

/// [`fold`] for an element that isn't pulled this frame (out of sight, transparent): what it
/// last heard, without pulling a frame. Nothing for a surface with no video.
#[doc(hidden)]
pub fn fold_unpulled(signature: u64, surface: &NativeSurface) -> u64 {
    match super::surface_shared(surface) {
        Some(video) => fold(signature, lock(&video.ctl).generation, surface.key()),
        None => signature,
    }
}

/// What `--tree` reports for a media element.
#[doc(hidden)]
#[derive(Clone, Debug, PartialEq)]
pub struct Snapshot {
    pub kind: Kind,
    pub state: PlayerState,
    pub time: f64,
    pub duration: Option<f64>,
    pub size: Option<(u32, u32)>,
    pub rate: f32,
    pub looping: bool,
    pub muted: bool,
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
    pub(super) kind: Kind,
    pub(super) video_only: bool,
    pub(super) ctl: Mutex<Control>,
    pub(super) wakes: Mutex<Vec<Weak<rune_core::live::Wake>>>,
    pub(super) waker: WakerSlot,
    /// The generation windows last heard about.
    pub(super) notified: AtomicU64,
    pub(super) native: Mutex<backend::Native>,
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

    /// Headless: open the clip synchronously, once.
    pub(super) fn open_now(&self) {
        let mut native = lock(&self.native);
        if !lock(&self.ctl).opened() {
            let meta = (self.backend.probe)(&mut native, &self.source, &self.headers, self.kind);
            lock(&self.ctl).open(meta);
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
            return Pulled { active: false, generation: lock(&self.ctl).generation, due: None, decode };
        }
        let (active, due, decode) = match clock {
            Clock::Virtual(now) => {
                let (active, decode) = self.pull_virtual(surface, now, drawn_px);
                (active, None, decode)
            }
            Clock::Display(target) => ((self.backend.pull)(self, surface, target), (self.backend.due)(self), Duration::ZERO),
        };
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
    // Intent, from the handle.
    pub rate: f32,
    pub looping: bool,
    pub muted: bool,
    pub volume: f32,
    pub output_device: Option<String>,
    pub(super) output_generation: u64,
    /// Preload was requested on a video clip before live playback was enabled.
    #[cfg_attr(not(any(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"), test)), allow(dead_code))]
    pub(crate) preloaded: bool,
    /// A seek or frame step not yet carried out, by a player, a poster, a decoder or the headless
    /// clock.
    pub(super) pending: Option<Pending>,
    // Reported by pulls and ticks.
    pub time: f64,
    /// Media presentation timestamp of the video picture currently on the surface (posters,
    /// player frames, parked frames, headless frames). `None` before any picture lands, for audio,
    /// or after failure.
    pub(super) presented: Option<f64>,
    pub duration: Option<f64>,
    pub size: Option<(u32, u32)>,
    pub meta: Option<Meta>,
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
    pub(super) frame_id: u64,
    /// Headless: `(frame_index, max_side_px)` of the picture currently on the surface.
    pub(super) shown: Option<(i64, u32)>,
}

impl Default for Control {
    fn default() -> Self {
        Self {
            kind: Kind::Video,
            video_only: false,
            rate: 1.0,
            looping: false,
            muted: true,
            volume: 1.0,
            output_device: None,
            output_generation: 0,
            preloaded: false,
            pending: None,
            time: 0.0,
            presented: None,
            duration: None,
            size: None,
            meta: None,
            run: Run::default(),
            stage: Stage::default(),
            posters: Seq::default(),
            snaps: Seq::default(),
            poster_at: None,
            poster_seeking: None,
            generation: 0,
            frame_id: 0,
            shown: None,
        }
    }
}
