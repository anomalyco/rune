//! Explicit state machine and bounded frame store for a streamed animation.
//!
//! Each streamed animation retains frame 0 in `Decoded::mips`, the encoded source bytes, and
//! at most two decoded frames (`shown` and `next`). All lifecycle transitions (`Request`,
//! `Begin`, `Finish`, `Trim`) pass through `SlotState`, with a generation bumped on every
//! `Trim` so stale completions never revive dropped frames or clear a newer request's wake,
//! and stale releases never close a decoder that a newer request has since used.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use rune_core::machine::Effects;

use super::{Kind, at_ends, worker};
use crate::{ImageLimits, Mip, icc};

/// One decoded non-zero frame held in a stream's bounded two-frame store.
#[derive(Clone)]
pub(crate) struct DecodedFrame {
    pub index: usize,
    pub mips: Arc<[Mip]>,
}

/// Request waiting behind an in-flight decode turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PendingTarget {
    pub target: usize,
    pub wake: bool,
}

/// Worker lifecycle phase for a streamed animation slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Phase {
    /// No worker decode is queued or running.
    Idle,
    /// A decode request for `target` at the current generation is queued for the worker.
    Requested { target: usize, wake: bool },
    /// The worker is actively decoding toward `target`; a newer paint target is parked in `pending`.
    Decoding {
        target: usize,
        wake: bool,
        pending: Option<PendingTarget>,
    },
}

/// Outcome delivered by the worker at the end of a decode turn.
pub(crate) enum FinishOutcome {
    Frame {
        index: usize,
        mips: Arc<[Mip]>,
        reached_target: bool,
    },
    Failed {
        failed_index: usize,
    },
}

/// Events accepted by [`SlotState::step`].
pub(crate) enum SlotEvent {
    Request { target: usize, wake: bool },
    Finish { generation: u64, outcome: FinishOutcome },
    Trim,
}

/// Decision returned when the worker starts a queued turn for `generation`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BeginDecision {
    Skip,
    Decode { target: usize },
}

/// Side effects requested by a [`SlotState`] transition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SlotEffect {
    Enqueue { generation: u64 },
    Release { before_generation: u64 },
    Notify,
}

/// Frame chosen by [`SlotState::select`] for the current paint.
pub(crate) enum SelectedFrame {
    /// Show frame 0 from `Decoded::mips`.
    First,
    /// Show a decoded streamed frame (`index > 0`).
    Streamed { index: usize, mips: Arc<[Mip]> },
}

/// Result of looking up a previously uploaded frame during `Backing::Gpu` slot reconstruction.
pub(crate) enum Snapshot {
    /// The exact requested frame is still held.
    Exact(Arc<[Mip]>),
    /// The requested frame was trimmed or superseded; falls back to the currently held frame
    /// (`Some`) or frame 0 (`None`).
    Fallback { actual_frame: usize, mips: Option<Arc<[Mip]>> },
}

/// Returns whether `cand` lies strictly between `shown` and `target` in forward cyclic
/// playback order over `len` frames.
pub(crate) fn is_strictly_between(shown: usize, cand: usize, target: usize, len: usize) -> bool {
    if len < 2 || shown >= len || cand >= len || target >= len {
        return false;
    }
    let to_cand = (cand + len - shown) % len;
    let to_target = (target + len - shown) % len;
    to_cand > 0 && to_cand < to_target
}

/// Pure, deterministic state machine for one streamed animation slot.
pub(crate) struct SlotState {
    generation: u64,
    valid_frames: usize,
    shown: Option<DecodedFrame>,
    next: Option<DecodedFrame>,
    phase: Phase,
    gauge: procwatch::Lease,
}

impl SlotState {
    pub(crate) fn new(total_frames: usize) -> Self {
        Self {
            generation: 0,
            valid_frames: total_frames.max(1),
            shown: None,
            next: None,
            phase: Phase::Idle,
            gauge: procwatch::Lease::empty(&crate::IMAGE_CACHES_GAUGE),
        }
    }

    #[inline]
    fn sync_gauge(&mut self) {
        if procwatch::gauges_enabled() {
            self.gauge.set(self.decoded_bytes());
        }
    }

    pub(crate) fn generation(&self) -> u64 { self.generation }
    pub(crate) fn valid_frames(&self) -> usize { self.valid_frames }
    #[cfg(test)]
    #[allow(dead_code)]
    pub(crate) fn phase(&self) -> Phase { self.phase }
    #[cfg(test)]
    #[allow(dead_code)]
    pub(crate) fn held_indices(&self) -> (Option<usize>, Option<usize>) {
        (self.shown.as_ref().map(|f| f.index), self.next.as_ref().map(|f| f.index))
    }

    fn has_frame(&self, index: usize) -> bool {
        index == 0
            || self.shown.as_ref().is_some_and(|f| f.index == index)
            || self.next.as_ref().is_some_and(|f| f.index == index)
    }

    /// Transitions the slot on `Request`, `Finish`, or `Trim`, returning effects for the caller.
    pub(crate) fn step(&mut self, event: SlotEvent) -> Effects<SlotEffect> {
        let fx = match event {
            SlotEvent::Request { target, wake } => {
                if target == 0 || target >= self.valid_frames || self.has_frame(target) {
                    return Effects::none();
                }
                match self.phase {
                    Phase::Idle => {
                        self.phase = Phase::Requested { target, wake };
                        Effects::one(SlotEffect::Enqueue { generation: self.generation })
                    }
                    Phase::Requested { target: cur_target, wake: cur_wake } => {
                        let new_wake = if cur_target == target { cur_wake || wake } else { wake };
                        self.phase = Phase::Requested { target, wake: new_wake };
                        Effects::none()
                    }
                    Phase::Decoding { target: cur_target, wake: cur_wake, pending } => {
                        if target == cur_target {
                            self.phase = Phase::Decoding {
                                target: cur_target,
                                wake: cur_wake || wake,
                                pending: None,
                            };
                        } else {
                            let p_wake = match pending {
                                Some(p) if p.target == target => p.wake || wake,
                                _ => wake,
                            };
                            self.phase = Phase::Decoding {
                                target: cur_target,
                                wake: cur_wake,
                                pending: Some(PendingTarget { target, wake: p_wake }),
                            };
                        }
                        Effects::none()
                    }
                }
            }
            SlotEvent::Finish { generation, outcome } => {
                if generation != self.generation {
                    return Effects::none();
                }
                let Phase::Decoding { target, wake, pending } = self.phase else {
                    return Effects::none();
                };
                match outcome {
                    FinishOutcome::Frame { index, mips, reached_target } => {
                        if index > 0 && index < self.valid_frames {
                            self.next = Some(DecodedFrame { index, mips });
                        }
                        let shown_idx = self.shown.as_ref().map_or(0, |f| f.index);
                        match pending {
                            Some(p) if p.target > 0 && p.target < self.valid_frames && !self.has_frame(p.target) => {
                                self.phase = Phase::Requested { target: p.target, wake: p.wake };
                                let mut fx = Effects::one(SlotEffect::Enqueue { generation: self.generation });
                                if (wake || p.wake) && is_strictly_between(shown_idx, index, p.target, self.valid_frames) {
                                    fx.push(SlotEffect::Notify);
                                }
                                fx
                            }
                            Some(p) => {
                                self.phase = Phase::Idle;
                                if wake || p.wake {
                                    Effects::one(SlotEffect::Notify)
                                } else {
                                    Effects::none()
                                }
                            }
                            None if reached_target => {
                                self.phase = Phase::Idle;
                                if wake { Effects::one(SlotEffect::Notify) } else { Effects::none() }
                            }
                            None => {
                                self.phase = Phase::Requested { target, wake };
                                let mut fx = Effects::one(SlotEffect::Enqueue { generation: self.generation });
                                if wake && is_strictly_between(shown_idx, index, target, self.valid_frames) {
                                    fx.push(SlotEffect::Notify);
                                }
                                fx
                            }
                        }
                    }
                    FinishOutcome::Failed { failed_index } => {
                        self.valid_frames = self.valid_frames.min(failed_index.max(1));
                        if self.shown.as_ref().is_some_and(|f| f.index >= self.valid_frames) {
                            self.shown = None;
                        }
                        if self.next.as_ref().is_some_and(|f| f.index >= self.valid_frames) {
                            self.next = None;
                        }
                        match pending {
                            Some(p) if p.target > 0 && p.target < self.valid_frames && !self.has_frame(p.target) => {
                                self.phase = Phase::Requested { target: p.target, wake: p.wake };
                                let mut fx = Effects::one(SlotEffect::Enqueue { generation: self.generation });
                                if wake {
                                    fx.push(SlotEffect::Notify);
                                }
                                fx
                            }
                            _ => {
                                self.phase = Phase::Idle;
                                if wake || pending.is_some_and(|p| p.wake) {
                                    Effects::one(SlotEffect::Notify)
                                } else {
                                    Effects::none()
                                }
                            }
                        }
                    }
                }
            }
            SlotEvent::Trim => {
                self.shown = None;
                self.next = None;
                self.generation = self.generation.wrapping_add(1);
                self.phase = Phase::Idle;
                Effects::one(SlotEffect::Release { before_generation: self.generation })
            }
        };
        self.sync_gauge();
        fx
    }

    /// Worker transition when picking up a queued `Decode` command for `generation`.
    pub(crate) fn begin(&mut self, generation: u64) -> BeginDecision {
        if generation != self.generation {
            return BeginDecision::Skip;
        }
        match self.phase {
            Phase::Requested { target, wake } => {
                if target == 0 || target >= self.valid_frames || self.has_frame(target) {
                    self.phase = Phase::Idle;
                    BeginDecision::Skip
                } else {
                    self.phase = Phase::Decoding { target, wake, pending: None };
                    BeginDecision::Decode { target }
                }
            }
            Phase::Idle | Phase::Decoding { .. } => BeginDecision::Skip,
        }
    }

    /// Paint-side selection for `target` (with upcoming `next_frame` to prefetch).
    ///
    /// Promotes an exact prefetched frame or a late frame that lies strictly between `shown`
    /// and `target`, keeping at most two decoded frames in memory.
    pub(crate) fn select(&mut self, target: usize, next_frame: Option<usize>) -> (SelectedFrame, Effects<SlotEffect>) {
        if target == 0 {
            if let Some(prev) = self.shown.take()
                && next_frame == Some(prev.index)
                && self.next.is_none()
            {
                self.next = Some(prev);
            }
            let fx = match next_frame {
                Some(nf) if nf > 0 => self.step(SlotEvent::Request { target: nf, wake: false }),
                _ => Effects::none(),
            };
            self.sync_gauge();
            return (SelectedFrame::First, fx);
        }
        if let Some(shown) = &self.shown && shown.index == target {
            let mips = Arc::clone(&shown.mips);
            let fx = match next_frame {
                Some(nf) if nf > 0 => self.step(SlotEvent::Request { target: nf, wake: false }),
                _ => Effects::none(),
            };
            return (SelectedFrame::Streamed { index: target, mips }, fx);
        }
        if let Some(frame) = self.next.take_if(|f| f.index == target) {
            let mips = Arc::clone(&frame.mips);
            self.shown = Some(frame);
            let fx = match next_frame {
                Some(nf) if nf > 0 => self.step(SlotEvent::Request { target: nf, wake: false }),
                _ => Effects::none(),
            };
            self.sync_gauge();
            return (SelectedFrame::Streamed { index: target, mips }, fx);
        }
        let shown_idx = self.shown.as_ref().map_or(0, |f| f.index);
        if self.next.as_ref().is_some_and(|f| is_strictly_between(shown_idx, f.index, target, self.valid_frames)) {
            self.shown = self.next.take();
        }
        let fx = self.step(SlotEvent::Request { target, wake: true });
        let selected = match &self.shown {
            Some(f) => SelectedFrame::Streamed { index: f.index, mips: Arc::clone(&f.mips) },
            None => SelectedFrame::First,
        };
        self.sync_gauge();
        (selected, fx)
    }

    pub(crate) fn decoded_bytes(&self) -> usize {
        let frame_bytes = |f: &Option<DecodedFrame>| -> usize {
            f.as_ref().map_or(0, |d| d.mips.iter().map(|m| m.pixels.len()).sum())
        };
        frame_bytes(&self.shown).saturating_add(frame_bytes(&self.next))
    }

    pub(crate) fn cached_frame(&self, frame: usize) -> Option<Arc<[Mip]>> {
        if let Some(f) = &self.shown && f.index == frame {
            return Some(Arc::clone(&f.mips));
        }
        if let Some(f) = &self.next && f.index == frame {
            return Some(Arc::clone(&f.mips));
        }
        None
    }

    pub(crate) fn snapshot_or_fallback(&self, frame: usize) -> Snapshot {
        if let Some(mips) = self.cached_frame(frame) {
            return Snapshot::Exact(mips);
        }
        if let Some(f) = &self.shown {
            return Snapshot::Fallback { actual_frame: f.index, mips: Some(Arc::clone(&f.mips)) };
        }
        Snapshot::Fallback { actual_frame: 0, mips: None }
    }
}

struct LockedSlot {
    state: SlotState,
    wait_base: bool,
    waiters: Vec<Weak<rune_core::live::Source>>,
    extra_sources: Vec<Weak<rune_core::live::Source>>,
}

fn push_unique_source(
    list: &mut Vec<Weak<rune_core::live::Source>>,
    source: &Arc<rune_core::live::Source>,
) {
    let weak = Arc::downgrade(source);
    list.retain(|w| w.strong_count() > 0 && !w.ptr_eq(&weak));
    list.push(weak);
}

/// Shared handle for a memory-bounded streamed animation.
pub(crate) struct StreamMotion {
    pub(super) id: u64,
    #[cfg_attr(not(any(feature = "gif", feature = "webp", feature = "png", all(feature = "avif", not(target_arch = "arm")), all(feature = "heif", any(unix, windows)), all(feature = "webm", any(unix, windows)))), allow(dead_code))]
    pub(super) kind: Kind,
    pub(super) bytes: Arc<[u8]>,
    #[cfg_attr(not(any(feature = "gif", feature = "webp", feature = "png", all(feature = "avif", not(target_arch = "arm")), all(feature = "heif", any(unix, windows)), all(feature = "webm", any(unix, windows)))), allow(dead_code))]
    pub(super) max_px: Option<u32>,
    #[cfg_attr(not(any(feature = "gif", feature = "webp", feature = "png", all(feature = "avif", not(target_arch = "arm")), all(feature = "heif", any(unix, windows)), all(feature = "webm", any(unix, windows)))), allow(dead_code))]
    pub(super) limits: ImageLimits,
    #[cfg_attr(not(any(feature = "gif", feature = "webp", feature = "png", all(feature = "avif", not(target_arch = "arm")), all(feature = "heif", any(unix, windows)), all(feature = "webm", any(unix, windows)))), allow(dead_code))]
    pub(super) transform: Option<icc::Transform>,
    ends: Vec<f64>,
    valid_frames: AtomicUsize,
    plays: Option<u32>,
    source: OnceLock<Weak<rune_core::live::Source>>,
    slot: Mutex<LockedSlot>,
    _bytes_lease: procwatch::Lease,
}

impl StreamMotion {
    #[cfg_attr(not(any(feature = "gif", feature = "webp", feature = "png", all(feature = "avif", not(target_arch = "arm")), all(feature = "heif", any(unix, windows)), all(feature = "webm", any(unix, windows)))), allow(dead_code))]
    pub(super) fn new(
        kind: Kind,
        bytes: Arc<[u8]>,
        max_px: Option<u32>,
        limits: ImageLimits,
        transform: Option<icc::Transform>,
        ends: Vec<f64>,
        plays: Option<u32>,
    ) -> Arc<Self> {
        static NEXT_ID: AtomicU64 = AtomicU64::new(1);
        let total_frames = ends.len();
        let bytes_lease = crate::IMAGE_CACHES_GAUGE.track(bytes.len());
        Arc::new(Self {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            kind,
            bytes,
            max_px,
            limits,
            transform,
            ends,
            valid_frames: AtomicUsize::new(total_frames.max(1)),
            plays,
            source: OnceLock::new(),
            slot: Mutex::new(LockedSlot {
                state: SlotState::new(total_frames),
                wait_base: false,
                waiters: Vec::new(),
                extra_sources: Vec::new(),
            }),
            _bytes_lease: bytes_lease,
        })
    }

    pub(crate) fn id(&self) -> u64 { self.id }

    pub(crate) fn effective_ends(&self) -> &[f64] {
        let valid = self.valid_frames.load(Ordering::Acquire).min(self.ends.len());
        &self.ends[..valid]
    }

    pub(crate) fn attach_source(&self, source: &Arc<rune_core::live::Source>) {
        self.source.set(Arc::downgrade(source)).ok();
    }

    pub(crate) fn attach_extra_source(&self, source: &Arc<rune_core::live::Source>) {
        let mut locked = self.slot.lock().unwrap_or_else(|e| e.into_inner());
        push_unique_source(&mut locked.extra_sources, source);
    }

    /// Wakes only the sources waiting on an async worker decode (keeping paused controlled views
    /// idle while another view streams forward).
    pub(crate) fn notify(&self) {
        let (wake_base, waiters) = {
            let mut locked = self.slot.lock().unwrap_or_else(|e| e.into_inner());
            let wait_base = std::mem::take(&mut locked.wait_base);
            let live: Vec<_> = locked.waiters.drain(..).filter_map(|w| w.upgrade()).collect();
            (wait_base || live.is_empty(), live)
        };
        if wake_base && let Some(source) = self.source.get().and_then(Weak::upgrade) {
            source.notify();
        }
        for source in waiters {
            source.notify();
        }
    }

    /// Wakes the base source and every derived controlled source (used after `Backing::Gpu`
    /// reconstruction falls back on texture resize, wake, or device loss).
    pub(crate) fn notify_all(&self) {
        let extras = {
            let mut locked = self.slot.lock().unwrap_or_else(|e| e.into_inner());
            let mut live = Vec::with_capacity(locked.extra_sources.len());
            locked.extra_sources.retain(|w| match w.upgrade() {
                Some(s) => { live.push(s); true }
                None => false,
            });
            live
        };
        if let Some(source) = self.source.get().and_then(Weak::upgrade) {
            source.notify();
        }
        for source in extras {
            source.notify();
        }
    }

    pub(super) fn is_generation(&self, generation: u64) -> bool {
        self.slot.lock().unwrap_or_else(|e| e.into_inner()).state.generation() == generation
    }

    pub(super) fn begin(&self, generation: u64) -> BeginDecision {
        self.slot.lock().unwrap_or_else(|e| e.into_inner()).state.begin(generation)
    }

    pub(super) fn finish(&self, generation: u64, outcome: FinishOutcome) -> Effects<SlotEffect> {
        let mut locked = self.slot.lock().unwrap_or_else(|e| e.into_inner());
        let fx = locked.state.step(SlotEvent::Finish { generation, outcome });
        self.valid_frames.store(locked.state.valid_frames(), Ordering::Release);
        fx
    }

    fn dispatch(self: &Arc<Self>, effects: Effects<SlotEffect>) {
        for effect in effects {
            match effect {
                SlotEffect::Enqueue { generation } => worker::enqueue(Arc::clone(self), generation),
                SlotEffect::Release { before_generation } => worker::release_if_running(self.id, before_generation),
                SlotEffect::Notify => self.notify(),
            }
        }
    }

    /// Selects the frame to show at animation time `t` and dispatches any prefetch/decode request.
    pub(crate) fn select(self: &Arc<Self>, t: f64) -> (usize, Option<f64>, Option<Arc<[Mip]>>) {
        let (selected, change, effects) = {
            let mut locked = self.slot.lock().unwrap_or_else(|e| e.into_inner());
            let valid = locked.state.valid_frames().min(self.ends.len());
            if valid <= 1 {
                let (sel, fx) = locked.state.select(0, None);
                (sel, None, fx)
            } else {
                let (target, change) = at_ends(&self.ends[..valid], self.plays, t);
                let next_frame = change.map(|_| (target + 1) % valid);
                let (sel, fx) = locked.state.select(target, next_frame);
                let got = match &sel {
                    SelectedFrame::First => 0,
                    SelectedFrame::Streamed { index, .. } => *index,
                };
                if got != target {
                    locked.wait_base = true;
                }
                (sel, change, fx)
            }
        };
        self.dispatch(effects);
        match selected {
            SelectedFrame::First => (0, change, None),
            SelectedFrame::Streamed { index, mips } => (index, change, Some(mips)),
        }
    }

    /// Selects explicit frame `target` for a controlled view, registering `wake_source` if the
    /// worker must decode `target` asynchronously. Returns `(index, mips, exact)`.
    pub(crate) fn select_target(
        self: &Arc<Self>,
        target: usize,
        next_frame: Option<usize>,
        wake_source: &Arc<rune_core::live::Source>,
    ) -> (usize, Option<Arc<[Mip]>>, bool) {
        let (selected, exact, effects) = {
            let mut locked = self.slot.lock().unwrap_or_else(|e| e.into_inner());
            let valid = locked.state.valid_frames().min(self.ends.len());
            if valid <= 1 {
                let (sel, fx) = locked.state.select(0, None);
                (sel, true, fx)
            } else {
                let clamped = target.min(valid - 1);
                let clamped_next = next_frame.map(|nf| nf % valid);
                let (sel, fx) = locked.state.select(clamped, clamped_next);
                let got = match &sel {
                    SelectedFrame::First => 0,
                    SelectedFrame::Streamed { index, .. } => *index,
                };
                let exact = got == clamped;
                if !exact {
                    push_unique_source(&mut locked.waiters, wake_source);
                }
                (sel, exact, fx)
            }
        };
        self.dispatch(effects);
        match selected {
            SelectedFrame::First => (0, None, exact),
            SelectedFrame::Streamed { index, mips } => (index, Some(mips), exact),
        }
    }

    /// Returns the frame index scheduled for animation time `t` without mutating slot state
    /// or enqueuing background decode work.
    pub(crate) fn target_frame(&self, t: f64) -> usize {
        let locked = self.slot.lock().unwrap_or_else(|e| e.into_inner());
        let valid = locked.state.valid_frames().min(self.ends.len());
        if valid <= 1 {
            0
        } else {
            at_ends(&self.ends[..valid], self.plays, t).0
        }
    }

    /// Requests silent background prefetch of `next_frame` without altering `shown`.
    pub(crate) fn prefetch(self: &Arc<Self>, next_frame: usize) {
        let effects = {
            let mut locked = self.slot.lock().unwrap_or_else(|e| e.into_inner());
            let valid = locked.state.valid_frames().min(self.ends.len());
            if valid <= 1 {
                Effects::none()
            } else {
                locked.state.step(SlotEvent::Request { target: next_frame % valid, wake: false })
            }
        };
        self.dispatch(effects);
    }

    /// Total scanned frame count (including frame 0).
    #[inline]
    pub(super) fn frame_len(&self) -> usize {
        self.ends.len()
    }

    /// Converts one decoded raw frame into straight-alpha RGBA8 in the native gamut, applying any
    /// retained ICC transform, optional downsampling, and zeroing RGB on `alpha == 0`.
    #[cfg(any(feature = "gif", feature = "webp", feature = "png", all(feature = "avif", not(target_arch = "arm")), all(feature = "heif", any(unix, windows)), all(feature = "webm", any(unix, windows))))]
    pub(super) fn finish_raw_rgba(&self, mut frame: super::RawAnimFrame) -> Option<(u32, u32, Vec<u8>)> {
        if let Some(transform) = &self.transform {
            transform.apply_rgba(&mut frame.rgba);
        }
        let max_source_side = if self.max_px.is_some() { self.limits.max_source_side() } else { self.limits.max_side() };
        let (w, h, mut raw) = crate::mips::maybe_downsample_rgba_with_max_source(
            frame.width, frame.height, frame.rgba, self.max_px, max_source_side,
        ).ok()?;
        for p in raw.as_chunks_mut::<4>().0 {
            if p[3] == 0 { *p = [0; 4]; }
        }
        Some((w, h, raw))
    }

    /// Opens a caller-owned sequential cursor positioned at frame 1 without touching `SlotState`.
    pub(crate) fn open_rgba_cursor(self: &Arc<Self>) -> Option<StreamRgbaCursor> {
        #[cfg(any(feature = "gif", feature = "webp", feature = "png", all(feature = "avif", not(target_arch = "arm")), all(feature = "heif", any(unix, windows)), all(feature = "webm", any(unix, windows))))]
        {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let (mut frames, _) = super::open_frames(
                    self.kind, Arc::clone(&self.bytes), self.limits, self.max_px.is_some(),
                ).ok()?;
                frames.next()?.ok()?;
                Some(StreamRgbaCursor { stream: Arc::clone(self), frames })
            })).ok().flatten()
        }
        #[cfg(not(any(feature = "gif", feature = "webp", feature = "png", all(feature = "avif", not(target_arch = "arm")), all(feature = "heif", any(unix, windows)), all(feature = "webm", any(unix, windows)))))]
        { None }
    }

    /// Extracts straight-alpha RGBA8 in the native gamut for frame `index > 0`.
    ///
    /// Fast-paths from `shown`/`next` when held; otherwise routes through a bounded, isolated
    /// sequential readback cursor on `rune-anim` (falling back to a local one-shot decoder if the
    /// worker cannot run) without mutating or perturbing live `SlotState`.
    pub(crate) fn decode_frame_rgba(self: &Arc<Self>, index: usize) -> Option<(u32, u32, Vec<u8>)> {
        if index == 0 || index >= self.ends.len() {
            return None;
        }
        let (cached, generation) = {
            let locked = self.slot.lock().unwrap_or_else(|e| e.into_inner());
            (locked.state.cached_frame(index), locked.state.generation())
        };
        if let Some(mips) = cached {
            let mip = mips.first()?;
            return Some((mip.width, mip.height, crate::mips::straight_rgba_native(&mip.pixels)));
        }
        #[cfg(any(feature = "gif", feature = "webp", feature = "png", all(feature = "avif", not(target_arch = "arm")), all(feature = "heif", any(unix, windows)), all(feature = "webm", any(unix, windows))))]
        {
            if let Ok(res) = worker::readback(Arc::clone(self), generation, index) {
                return res;
            }
            let mut cursor = self.open_rgba_cursor()?;
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                for _ in 1..index { cursor.frames.next()?.ok()?; }
                let frame = cursor.frames.next()?.ok()?;
                self.finish_raw_rgba(frame)
            })).ok().flatten()
        }
        #[cfg(not(any(feature = "gif", feature = "webp", feature = "png", all(feature = "avif", not(target_arch = "arm")), all(feature = "heif", any(unix, windows)), all(feature = "webm", any(unix, windows)))))]
        {
            let _ = generation;
            None
        }
    }

    /// Drops held decoded frames, bumps the generation, and asks the worker to close any older
    /// decoder for this animation.
    pub(crate) fn trim(&self) {
        let effects = {
            let mut locked = self.slot.lock().unwrap_or_else(|e| e.into_inner());
            locked.wait_base = false;
            locked.waiters.clear();
            locked.state.step(SlotEvent::Trim)
        };
        for effect in effects {
            if let SlotEffect::Release { before_generation } = effect {
                worker::release_if_running(self.id, before_generation);
            }
        }
    }

    /// CPU bytes retained for this streamed animation beyond frame 0: its encoded bytes
    /// plus up to two currently decoded frames (`shown` and `next`).
    pub(crate) fn decoded_bytes(&self) -> usize {
        let held = self.slot.lock().unwrap_or_else(|e| e.into_inner()).state.decoded_bytes();
        self.bytes.len().saturating_add(held)
    }

    pub(crate) fn snapshot_or_fallback(&self, frame: usize) -> Snapshot {
        self.slot.lock().unwrap_or_else(|e| e.into_inner()).state.snapshot_or_fallback(frame)
    }

    #[cfg(test)]
    #[allow(dead_code)]
    pub(crate) fn test_slot(&self) -> (u64, usize, Phase, Option<usize>, Option<usize>) {
        let s = &self.slot.lock().unwrap_or_else(|e| e.into_inner()).state;
        let (shown, next) = s.held_indices();
        (s.generation(), s.valid_frames(), s.phase(), shown, next)
    }

    #[cfg(test)]
    #[allow(dead_code)]
    pub(crate) fn test_step(&self, event: SlotEvent) -> Effects<SlotEffect> {
        let mut locked = self.slot.lock().unwrap_or_else(|e| e.into_inner());
        let fx = locked.state.step(event);
        self.valid_frames.store(locked.state.valid_frames(), Ordering::Release);
        fx
    }
}

/// Caller-owned sequential decoder cursor for [`crate::FrameRgbaIter`], releasing codec canvas
/// buffers deterministically on drop without touching `SlotState` or `rune-anim`.
#[cfg(any(feature = "gif", feature = "webp", feature = "png", all(feature = "avif", not(target_arch = "arm")), all(feature = "heif", any(unix, windows)), all(feature = "webm", any(unix, windows))))]
pub(crate) struct StreamRgbaCursor {
    stream: Arc<StreamMotion>,
    frames: super::CodecFrames,
}

#[cfg(any(feature = "gif", feature = "webp", feature = "png", all(feature = "avif", not(target_arch = "arm")), all(feature = "heif", any(unix, windows)), all(feature = "webm", any(unix, windows))))]
impl StreamRgbaCursor {
    pub(crate) fn next_frame(&mut self) -> Option<(u32, u32, Vec<u8>)> {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let frame = self.frames.next()?.ok()?;
            self.stream.finish_raw_rgba(frame)
        })).ok().flatten()
    }
}

#[cfg(not(any(feature = "gif", feature = "webp", feature = "png", all(feature = "avif", not(target_arch = "arm")), all(feature = "heif", any(unix, windows)), all(feature = "webm", any(unix, windows)))))]
pub(crate) enum StreamRgbaCursor {}

#[cfg(not(any(feature = "gif", feature = "webp", feature = "png", all(feature = "avif", not(target_arch = "arm")), all(feature = "heif", any(unix, windows)), all(feature = "webm", any(unix, windows)))))]
impl StreamRgbaCursor {
    pub(crate) fn next_frame(&mut self) -> Option<(u32, u32, Vec<u8>)> {
        match *self {}
    }
}

impl Drop for StreamMotion {
    fn drop(&mut self) {
        if rune_core::render_used::image_used() {
            worker::release_if_running(self.id, u64::MAX);
        }
    }
}
