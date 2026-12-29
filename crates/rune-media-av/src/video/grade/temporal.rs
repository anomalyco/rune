//! Bounded per-player temporal frame-history ring and interpolation cadence state.
//!
//! Allocated strictly on demand when a [`Player`] attaches a [`GradeChain`](crate::GradeChain)
//! with at least one active [`CustomPass`](crate::CustomPass) requesting `history_frames > 0`.
//! Single-frame chains and ungraded players never allocate a [`HistoryRing`] and never schedule
//! extra window wakes.

use super::super::control::Shared;
use super::super::player::{Clock, Kind, Player};
use super::super::{DEFAULT_FRAME, backend};
use crate::grade::{GradeTemporalInput, GradingSpace, MAX_TEMPORAL_HISTORY, target_byte_size};
use crate::lock::lock;
use crate::native_surface::{Format, ImportedSurface, ImportedToken, NativeSurface};
use rune_core::time::Instant;
use std::time::Duration;

/// Maximum sub-frame multiplier accepted by [`GradeCadence::Subframes`].
pub const MAX_GRADE_SUBFRAMES: u8 = 8;

const MAX_RING_SLOTS: usize = MAX_TEMPORAL_HISTORY as usize + 1;
const PTS_BACKWARD_EPS: f64 = 1e-4;
const RING_FORMAT: rune_gpu::TextureFormat = rune_gpu::TextureFormat::Rgba16Float;

/// Frame-evaluation cadence for a [`Player`] with an active temporal
/// [`GradeChain`](crate::GradeChain) (`history_frames() > 0`).
///
/// Has no effect (and schedules zero extra wakes) while paused, inactive, or when no active
/// temporal chain is attached.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum GradeCadence {
    /// Evaluate once per decoded video frame with no extra window wakes (default; suited for
    /// temporal denoise). `grade_phase()` is `1.0`.
    #[default]
    PerFrame,
    /// Evaluate `n` evenly spaced sub-frames per decoded video frame while playing, waking the
    /// window between decoded frames and advancing `grade_phase()` through `1/n, 2/n, ..., 1.0`
    /// across `prev -> curr` (for example `Subframes(2)` for 2x frame interpolation). Values
    /// `<= 1` normalize to [`Self::PerFrame`]; values above [`MAX_GRADE_SUBFRAMES`] are clamped.
    Subframes(u8),
    /// Evaluate on every display refresh while playing, advancing `grade_phase()` continuously in
    /// `0.0..=1.0` across `prev -> curr`.
    DisplayRate,
}

impl GradeCadence {
    /// Normalizes `Subframes(0 | 1)` to [`Self::PerFrame`] and clamps larger counts to
    /// [`MAX_GRADE_SUBFRAMES`].
    #[must_use]
    pub const fn normalized(self) -> Self {
        match self {
            Self::Subframes(0 | 1) => Self::PerFrame,
            Self::Subframes(n) if n > MAX_GRADE_SUBFRAMES => Self::Subframes(MAX_GRADE_SUBFRAMES),
            other => other,
        }
    }
}

/// Per-player sub-frame phase and wake-deadline tracker driven from `Shared::pull`.
#[derive(Clone, Copy, Debug)]
pub(super) struct CadenceClock {
    last_frame_id: Option<u64>,
    last_discontinuity: u64,
    awaiting_new_frame: bool,
    has_prev_frame: bool,
    anchor: Option<Clock>,
    pub(super) phase: f32,
}

impl Default for CadenceClock {
    fn default() -> Self {
        Self {
            last_frame_id: None,
            last_discontinuity: 0,
            awaiting_new_frame: false,
            has_prev_frame: false,
            anchor: None,
            phase: 1.0,
        }
    }
}

impl CadenceClock {
    pub(super) fn reset(&mut self) {
        *self = Self::default();
    }

    /// Advances interpolation phase and clamps `due` for the next sub-frame wake when playing.
    /// Returns `(next_due, phase_changed_without_new_frame)`.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn step(
        &mut self,
        cadence: GradeCadence,
        clock: Clock,
        frame_id: Option<u64>,
        playing: bool,
        rate: f32,
        frame_step: f64,
        discontinuity: u64,
        due: Option<Instant>,
    ) -> (Option<Instant>, bool) {
        let cadence = cadence.normalized();
        let mut frame_changed = false;

        if discontinuity != self.last_discontinuity {
            self.last_discontinuity = discontinuity;
            self.has_prev_frame = false;
            self.phase = 1.0;
            if frame_id.is_some() && frame_id == self.last_frame_id {
                self.awaiting_new_frame = true;
                self.anchor = None;
            } else {
                self.awaiting_new_frame = false;
                self.last_frame_id = frame_id;
                self.anchor = frame_id.is_some().then_some(clock);
                frame_changed = frame_id.is_some();
            }
        } else if frame_id.is_some() && frame_id != self.last_frame_id {
            if self.awaiting_new_frame {
                self.awaiting_new_frame = false;
                self.has_prev_frame = false;
            } else {
                self.has_prev_frame = self.last_frame_id.is_some();
            }
            self.last_frame_id = frame_id;
            self.anchor = Some(clock);
            frame_changed = true;
        }

        if cadence == GradeCadence::PerFrame {
            self.phase = 1.0;
            return (due, false);
        }
        if !playing || !self.has_prev_frame {
            if !self.has_prev_frame {
                self.phase = 1.0;
            }
            return (due, false);
        }

        let elapsed = match (self.anchor, clock) {
            (Some(Clock::Display(a)), Clock::Display(now)) => {
                now.saturating_duration_since(a).as_secs_f64()
            }
            (Some(Clock::Virtual(a)), Clock::Virtual(now))
                if a.is_finite() && now.is_finite() && now >= a =>
            {
                now - a
            }
            _ => 0.0,
        };
        let rate = if rate.is_finite() && rate > 0.0 { f64::from(rate) } else { 1.0 };
        let step = if frame_step.is_finite() && frame_step > 0.0 {
            frame_step
        } else {
            DEFAULT_FRAME
        };
        let interval = (step / rate).max(1e-4);
        let frac = (elapsed / interval).clamp(0.0, 1.0);

        let (next_phase, next_due) = match cadence {
            GradeCadence::PerFrame => (1.0, due),
            GradeCadence::Subframes(n) => {
                let nf = f64::from(n);
                let k = ((frac * nf + 1e-6).floor() as u32).min(u32::from(n) - 1);
                let phase = ((k + 1) as f64 / nf) as f32;
                let sub_due = if k + 1 < u32::from(n)
                    && let Some(Clock::Display(anchor)) = self.anchor
                {
                    let offset = ((k + 1) as f64 / nf) * interval;
                    Duration::try_from_secs_f64(offset)
                        .ok()
                        .and_then(|d| anchor.checked_add(d))
                } else {
                    None
                };
                // `due == None` already wakes on every refresh; only tighten a finite deadline.
                let tightened = match (due, sub_due) {
                    (Some(d), Some(s)) => Some(d.min(s)),
                    (d, _) => d,
                };
                (phase, tightened)
            }
            GradeCadence::DisplayRate => (frac as f32, None),
        };

        let changed = !frame_changed && next_phase.to_bits() != self.phase.to_bits();
        self.phase = next_phase;
        (next_due, changed)
    }
}

/// Playback timing and discontinuity snapshot read only when a temporal chain is active.
#[derive(Clone, Copy, Debug)]
pub(super) struct PlaybackSample {
    pub(super) pts: f64,
    pub(super) nominal_frame_duration: Option<f64>,
    pub(super) discontinuity: u64,
    pub(super) phase: f32,
}

impl Shared {
    /// Updates temporal interpolation phase and tightens `due` for sub-frame wakes when an active
    /// temporal [`GradeChain`](crate::GradeChain) is attached. Zero-cost atomic check otherwise.
    pub(in crate::video) fn sync_grade_cadence(
        &self,
        surface: &NativeSurface,
        clock: Clock,
        due: Option<Instant>,
        active: bool,
    ) -> Option<Instant> {
        if !self.grade.is_temporal() {
            return due;
        }
        let (playing, rate, frame_step, ctl_disc) = {
            let c = lock(&self.ctl);
            let playing = active && c.playing() && !c.failed() && !c.ended();
            let step = c.meta.map_or(DEFAULT_FRAME, |m| m.frame_step());
            (playing, c.rate, step, c.discontinuity)
        };
        let frame_id = surface.latest().map(|f| f.id);
        let (next_due, bump) =
            self.grade.step_cadence(clock, frame_id, playing, rate, frame_step, ctl_disc, due);
        if bump {
            surface.bump_revision();
        }
        next_due
    }

    pub(super) fn sample_temporal_playback(&self, flush_epoch: u64, phase: f32) -> PlaybackSample {
        let backend_pts = backend::presented_time(self);
        let (ctl_pts, nominal, ctl_disc) = {
            let c = lock(&self.ctl);
            let pts = c.presented.unwrap_or(c.time);
            let nominal = c.meta.and_then(|m| m.frame).filter(|f| f.is_finite() && *f > 0.0);
            (pts, nominal, c.discontinuity)
        };
        let raw_pts = backend_pts.unwrap_or(ctl_pts);
        let pts = if raw_pts.is_finite() { raw_pts.max(0.0) } else { 0.0 };
        PlaybackSample {
            pts,
            nominal_frame_duration: nominal,
            discontinuity: ctl_disc.wrapping_add(flush_epoch.rotate_left(32)),
            phase,
        }
    }
}

impl Player {
    /// Sets the evaluation cadence used when a temporal [`GradeChain`](crate::GradeChain) (at
    /// least one active [`CustomPass`](crate::CustomPass) with `history_frames > 0`) is attached.
    ///
    /// Defaults to [`GradeCadence::PerFrame`] (one pass per decoded frame, no extra wakes).
    /// [`GradeCadence::Subframes`] and [`GradeCadence::DisplayRate`] wake the window between
    /// decoded frames while playing and advance `grade_phase()` across `prev -> curr`. While
    /// paused, inactive, or using a single-frame chain, no extra wakes occur and paused
    /// re-renders keep the existing history and phase. No-op for audio players.
    pub fn set_grade_cadence(&self, cadence: GradeCadence) {
        if self.shared.kind != Kind::Video {
            return;
        }
        if self.shared.grade.set_cadence(cadence) {
            self.surface.bump_revision();
            self.shared.wake_windows();
        }
    }

    /// Returns the configured (normalized) temporal grading cadence (defaults to
    /// [`GradeCadence::PerFrame`]; always `PerFrame` for audio players).
    #[must_use]
    pub fn grade_cadence(&self) -> GradeCadence {
        if self.shared.kind != Kind::Video {
            return GradeCadence::PerFrame;
        }
        self.shared.grade.cadence()
    }
}

struct RingSlot {
    _texture: rune_staging::OwnedTexture,
    view: rune_gpu::TextureView,
    byte_size: u64,
}

impl RingSlot {
    fn new(device: &rune_gpu::Device, size: [u32; 2]) -> Self {
        let texture = rune_staging::OwnedTexture::from(device.create_texture(
            &rune_gpu::TextureDescriptor {
                label: Some("player grade history slot"),
                size: rune_gpu::Extent3d {
                    width: size[0],
                    height: size[1],
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: rune_gpu::TextureDimension::D2,
                format: RING_FORMAT,
                usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT
                    | rune_gpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            },
        ));
        let view = texture.create_view(&rune_gpu::TextureViewDescriptor::default());
        Self { _texture: texture, view, byte_size: target_byte_size(size[0], size[1], RING_FORMAT) }
    }
}

struct PendingAdvance {
    order: [u8; MAX_RING_SLOTS],
    pts: [f64; MAX_RING_SLOTS],
    len: usize,
    frame_index: u32,
    discontinuity: u64,
    awaiting_post_flush: bool,
    token: ImportedToken,
    frame_id: u64,
    source_rev: u64,
}

/// Resolved views and timing metadata for one pending temporal grading encode.
pub(super) struct PendingTemporal {
    pub(super) curr_view: rune_gpu::TextureView,
    pub(super) src_size: [u32; 2],
    pub(super) needs_ingest: bool,
    pub(super) prev_view: Option<rune_gpu::TextureView>,
    pub(super) prev2_view: Option<rune_gpu::TextureView>,
    pub(super) history_count: u32,
    pub(super) frame_index: u32,
    pub(super) pts: f32,
    pub(super) prev_pts: f32,
    pub(super) frame_duration: f32,
    pub(super) phase: f32,
}

impl PendingTemporal {
    pub(super) fn as_input(&self) -> GradeTemporalInput<'_> {
        GradeTemporalInput {
            prev: self.prev_view.as_ref(),
            prev2: self.prev2_view.as_ref(),
            history_count: self.history_count,
            frame_index: self.frame_index,
            pts: self.pts,
            prev_pts: self.prev_pts,
            frame_duration: self.frame_duration,
            phase: self.phase,
        }
    }
}

/// Fixed-capacity (`<= 3` slots) ring of ingested `Rgba16Float` decoded frames at native decoded
/// resolution in `chain.space`, before grading or upscaling.
///
/// `order` is always a permutation of `[0, 1, 2]` with `order[0]` = `curr`, `order[1]` = `prev`,
/// and `order[2]` = `prev2`. Advances are staged in `pending` and committed only after queue
/// submission so dropped or failed frames never expose uninitialized history.
pub(super) struct HistoryRing {
    slots: [Option<RingSlot>; MAX_RING_SLOTS],
    order: [u8; MAX_RING_SLOTS],
    pts: [f64; MAX_RING_SLOTS],
    len: usize,
    frame_index: u32,
    src_size: [u32; 2],
    src_format: Format,
    mirrored: bool,
    space: GradingSpace,
    discontinuity: u64,
    awaiting_post_flush: bool,
    last_token: Option<ImportedToken>,
    last_frame_id: Option<u64>,
    last_source_rev: Option<u64>,
    pending: Option<PendingAdvance>,
    byte_size: u64,
    alloc_count: u32,
}

impl HistoryRing {
    pub(super) fn new(
        src_size: [u32; 2],
        src_format: Format,
        mirrored: bool,
        space: GradingSpace,
        discontinuity: u64,
    ) -> Self {
        Self {
            slots: [None, None, None],
            order: [0, 1, 2],
            pts: [0.0; MAX_RING_SLOTS],
            len: 0,
            frame_index: 0,
            src_size,
            src_format,
            mirrored,
            space,
            discontinuity,
            awaiting_post_flush: false,
            last_token: None,
            last_frame_id: None,
            last_source_rev: None,
            pending: None,
            byte_size: 0,
            alloc_count: 0,
        }
    }

    #[inline]
    pub(super) const fn byte_size(&self) -> u64 {
        self.byte_size
    }

    #[inline]
    pub(super) const fn alloc_count(&self) -> u32 {
        self.alloc_count
    }

    #[inline]
    pub(super) fn matches_stream(
        &self,
        src_size: [u32; 2],
        src_format: Format,
        mirrored: bool,
        space: GradingSpace,
    ) -> bool {
        self.src_size == src_size
            && self.src_format == src_format
            && self.mirrored == mirrored
            && self.space == space
    }

    pub(super) fn discard_pending(&mut self) {
        self.pending = None;
    }

    pub(super) fn commit_pending(&mut self) {
        let Some(p) = self.pending.take() else { return };
        self.order = p.order;
        self.pts = p.pts;
        self.len = p.len;
        self.frame_index = p.frame_index;
        self.discontinuity = p.discontinuity;
        self.awaiting_post_flush = p.awaiting_post_flush;
        self.last_token = Some(p.token);
        self.last_frame_id = Some(p.frame_id);
        self.last_source_rev = Some(p.source_rev);
    }

    /// Drops any allocated slot beyond `depth + 1`, returning freed logical bytes.
    pub(super) fn shrink_to_depth(&mut self, depth: u8) -> u64 {
        let cap = (depth.clamp(1, MAX_TEMPORAL_HISTORY) as usize) + 1;
        if self.len > cap {
            self.len = cap;
        }
        let mut freed = 0u64;
        for &idx in &self.order[cap..] {
            if let Some(slot) = self.slots[usize::from(idx)].take() {
                freed = freed.saturating_add(slot.byte_size);
                self.alloc_count = self.alloc_count.saturating_sub(1);
            }
        }
        self.byte_size = self.byte_size.saturating_sub(freed);
        freed
    }

    fn is_same_frame(&self, imported: &ImportedSurface) -> bool {
        self.len > 0
            && (self.last_token.as_ref().is_some_and(|t| t.matches(imported))
                || (self.last_frame_id == Some(imported.frame_id())
                    && self.last_source_rev == Some(imported.revision())))
    }

    fn target_slot_for_new(&self, cap: usize, flush: bool) -> (u8, [u8; MAX_RING_SLOTS], usize) {
        if flush || self.len == 0 {
            return (self.order[0], self.order, 1);
        }
        let mut next = self.order;
        let new_len = if self.len < cap { self.len + 1 } else { cap };
        let pick_pos = new_len - 1;
        let target = self.order[pick_pos];
        next[..new_len].rotate_right(1);
        (target, next, new_len)
    }

    /// Bytes that [`Self::plan`] would allocate for `imported` (0 in steady state or on reuse).
    pub(super) fn needed_alloc_bytes(
        &self,
        depth: u8,
        imported: &ImportedSurface,
        sample: PlaybackSample,
    ) -> u64 {
        let cap = (depth.clamp(1, MAX_TEMPORAL_HISTORY) as usize) + 1;
        let slot_idx = if self.is_same_frame(imported) {
            self.order[0]
        } else {
            let flush = sample.discontinuity != self.discontinuity
                || self.awaiting_post_flush
                || (self.len > 0 && sample.pts + PTS_BACKWARD_EPS < self.pts[0]);
            self.target_slot_for_new(cap, flush).0
        };
        if self.slots[usize::from(slot_idx)].is_some() {
            0
        } else {
            target_byte_size(self.src_size[0], self.src_size[1], RING_FORMAT)
        }
    }

    fn ensure_slot(&mut self, device: &rune_gpu::Device, idx: u8) -> (rune_gpu::TextureView, u64) {
        let slot = &mut self.slots[usize::from(idx)];
        let mut added = 0u64;
        let entry = slot.get_or_insert_with(|| {
            let created = RingSlot::new(device, self.src_size);
            added = created.byte_size;
            created
        });
        if added > 0 {
            self.byte_size = self.byte_size.saturating_add(added);
            self.alloc_count = self.alloc_count.saturating_add(1);
        }
        (entry.view.clone(), added)
    }

    fn slot_view(&self, idx: u8) -> Option<rune_gpu::TextureView> {
        self.slots[usize::from(idx)].as_ref().map(|s| s.view.clone())
    }

    /// Plans the temporal bindings for `imported`, returning `(pending_temporal, added_bytes)`.
    pub(super) fn plan(
        &mut self,
        device: &rune_gpu::Device,
        depth: u8,
        imported: &ImportedSurface,
        sample: PlaybackSample,
    ) -> (PendingTemporal, u64) {
        let cap = (depth.clamp(1, MAX_TEMPORAL_HISTORY) as usize) + 1;
        let disc_changed = sample.discontinuity != self.discontinuity;

        if self.is_same_frame(imported) {
            let curr_idx = self.order[0];
            let had_slot = self.slots[usize::from(curr_idx)].is_some();
            let (curr_view, added) = self.ensure_slot(device, curr_idx);
            let cur_pts = self.pts[0];
            if disc_changed {
                // Keep showing the already-ingested frame with cleared history, and flush again
                // when the first post-seek/post-rate-change decoded frame arrives.
                self.pending = Some(PendingAdvance {
                    order: self.order,
                    pts: [cur_pts; MAX_RING_SLOTS],
                    len: 1,
                    frame_index: 0,
                    discontinuity: sample.discontinuity,
                    awaiting_post_flush: true,
                    token: imported.weak_token(),
                    frame_id: imported.frame_id(),
                    source_rev: imported.revision(),
                });
                let dur = sample.nominal_frame_duration.unwrap_or(DEFAULT_FRAME);
                return (
                    PendingTemporal {
                        curr_view,
                        src_size: self.src_size,
                        needs_ingest: !had_slot,
                        prev_view: None,
                        prev2_view: None,
                        history_count: 0,
                        frame_index: 0,
                        pts: cur_pts as f32,
                        prev_pts: cur_pts as f32,
                        frame_duration: dur as f32,
                        phase: 1.0,
                    },
                    added,
                );
            }
            self.pending = None;
            let eff_len = self.len.min(cap);
            let history_count = eff_len.saturating_sub(1) as u32;
            let prev_view = (eff_len >= 2).then(|| self.slot_view(self.order[1])).flatten();
            let prev2_view = (eff_len >= 3).then(|| self.slot_view(self.order[2])).flatten();
            let prev_pts = if eff_len >= 2 { self.pts[1] } else { cur_pts };
            let dur = resolve_frame_duration(sample.nominal_frame_duration, cur_pts, prev_pts);
            let phase = if history_count == 0 { 1.0 } else { sample.phase.clamp(0.0, 1.0) };
            return (
                PendingTemporal {
                    curr_view,
                    src_size: self.src_size,
                    needs_ingest: !had_slot,
                    prev_view,
                    prev2_view,
                    history_count,
                    frame_index: self.frame_index,
                    pts: cur_pts as f32,
                    prev_pts: prev_pts as f32,
                    frame_duration: dur as f32,
                    phase,
                },
                added,
            );
        }

        let pts_rewound = self.len > 0 && sample.pts + PTS_BACKWARD_EPS < self.pts[0];
        let flush = disc_changed || self.awaiting_post_flush || pts_rewound;
        let (target_idx, next_order, next_len) = self.target_slot_for_new(cap, flush);
        let (curr_view, added) = self.ensure_slot(device, target_idx);
        let cur_pts = sample.pts;
        let (next_pts, next_frame_index) = if flush || self.len == 0 {
            ([cur_pts; MAX_RING_SLOTS], 0)
        } else {
            ([cur_pts, self.pts[0], self.pts[1]], self.frame_index.wrapping_add(1))
        };
        let history_count = next_len.saturating_sub(1) as u32;
        let prev_view = (next_len >= 2).then(|| self.slot_view(next_order[1])).flatten();
        let prev2_view = (next_len >= 3).then(|| self.slot_view(next_order[2])).flatten();
        let prev_pts = if next_len >= 2 { next_pts[1] } else { cur_pts };
        let dur = resolve_frame_duration(sample.nominal_frame_duration, cur_pts, prev_pts);
        let phase = if history_count == 0 { 1.0 } else { sample.phase.clamp(0.0, 1.0) };

        self.pending = Some(PendingAdvance {
            order: next_order,
            pts: next_pts,
            len: next_len,
            frame_index: next_frame_index,
            discontinuity: sample.discontinuity,
            awaiting_post_flush: false,
            token: imported.weak_token(),
            frame_id: imported.frame_id(),
            source_rev: imported.revision(),
        });

        (
            PendingTemporal {
                curr_view,
                src_size: self.src_size,
                needs_ingest: true,
                prev_view,
                prev2_view,
                history_count,
                frame_index: next_frame_index,
                pts: cur_pts as f32,
                prev_pts: prev_pts as f32,
                frame_duration: dur as f32,
                phase,
            },
            added,
        )
    }
}

#[inline]
fn resolve_frame_duration(nominal: Option<f64>, pts: f64, prev_pts: f64) -> f64 {
    if let Some(d) = nominal {
        return d;
    }
    let delta = pts - prev_pts;
    if delta.is_finite() && delta > 0.0 { delta } else { DEFAULT_FRAME }
}

/// Logical bytes required by a full history ring (`depth + 1` native-resolution `Rgba16Float`
/// slots), or `0` when `depth == 0`.
#[inline]
pub(super) fn max_ring_bytes(src_size: [u32; 2], depth: u8) -> u64 {
    if depth == 0 {
        return 0;
    }
    let slots = u64::from(depth.min(MAX_TEMPORAL_HISTORY)) + 1;
    target_byte_size(src_size[0], src_size[1], RING_FORMAT).saturating_mul(slots)
}
