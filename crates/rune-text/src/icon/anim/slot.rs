//! Double-buffered glyph-atlas slot bookkeeping for monochrome animated SVG icons.

use rune_motion::{AnimPlayback, AnimRate};

use super::super::Facing;
use super::AnimState;
use crate::atlas::{ATLAS_SIZE, Atlas, AtlasGlyph, GlyphQuad};

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct SlotKey {
    pub(super) icon_ptr: usize,
    pub(super) px_packed: u32,
    pub(super) stroke_scale: u16,
    /// Canonical [`AnimRate::fps`] bit pattern so instances with distinct rates never alias.
    pub(super) rate_bits: u32,
    /// `0` for default lockstep indefinite icons (shared across instances); per-instance id
    /// for finite or application-controlled playback icons.
    pub(super) scope: u64,
}

/// Speculatively rasterized next frame discovered while probing ahead for a pixel change.
pub(super) struct ProbedFrame {
    pub(super) t: f64,
    pub(super) sample_t: f64,
    pub(super) hold_end: bool,
    pub(super) raw_state: AnimState,
    pub(super) cov: Vec<u8>,
}

#[derive(Clone, Copy)]
pub(super) struct ProbedMeta {
    pub(super) t: f64,
    pub(super) sample_t: f64,
    pub(super) hold_end: bool,
    pub(super) raw_state: AnimState,
}

pub(super) struct EvalResult {
    pub(super) state: AnimState,
    /// When forward probing found a differing frame, its pixels sit in `scratch_probe_cov`.
    pub(super) probed: Option<ProbedMeta>,
    /// True when the icon changed on the very next capped step tick (`k == 1`).
    pub(super) changes_every_tick: bool,
}

pub(super) struct SlotEntry {
    pub(super) slots: [Option<(AtlasGlyph, u64)>; 2],
    pub(super) cur: u8,
    /// `Atlas::upload_gen` at the time `slots[cur]` was last written, so missed drawables are
    /// detected per-slot without horizontal shelf aliasing.
    pub(super) last_write_gen: u64,
    pub(super) last_cov: Vec<u8>,
    pub(super) last_t: f64,
    pub(super) last_sample_t: f64,
    pub(super) last_hold_end: bool,
    pub(super) last_playback: AnimPlayback,
    pub(super) last_state: AnimState,
    /// Cached next frame found during forward probing so waking at `next.t` reuses `next.cov`
    /// with zero re-rasterization.
    pub(super) next: Option<ProbedFrame>,
    /// True when the icon changed on the immediate next capped tick so steady-state active ticks
    /// skip speculative probing until pixels stop changing every tick.
    pub(super) changes_every_tick: bool,
    pub(super) last_use: u64,
    pub(super) used: bool,
}

impl SlotEntry {
    #[inline]
    pub(super) fn decoded_bytes(&self) -> usize {
        self.last_cov.len() + self.next.as_ref().map_or(0, |n| n.cov.len())
    }

    #[inline]
    pub(super) fn pending_upload(&self, upload_gen: u64) -> bool {
        upload_gen > 0 && self.last_write_gen == upload_gen
    }

    #[inline]
    pub(super) fn matches_next(
        &self,
        t: f64,
        sample_t: f64,
        hold_end: bool,
        playback: AnimPlayback,
        needed: usize,
    ) -> bool {
        self.last_playback == playback
            && self.next.as_ref().is_some_and(|n| {
                (n.t - t).abs() <= 1e-9
                    && (n.sample_t - sample_t).abs() <= 1e-9
                    && n.hold_end == hold_end
                    && n.cov.len() == needed
            })
    }

    #[inline]
    pub(super) fn can_reuse(&self, t: f64, sample_t: f64, playback: AnimPlayback, hold_end: bool) -> bool {
        if self.last_playback != playback || self.last_hold_end != hold_end {
            return false;
        }
        let same_ts = (self.last_sample_t - sample_t).abs() <= 1e-9 && (self.last_t - t).abs() <= 1e-9;
        let still_waiting = t >= self.last_t
            && match self.last_state {
                AnimState::Finished => playback.is_auto() || (self.last_sample_t - sample_t).abs() <= 1e-9,
                AnimState::WaitingUntil(wake) => t + 1e-6 < wake,
                AnimState::Moving => false,
            };
        same_ts || still_waiting
    }
}

/// Drops animated icon slots unused in the last frame, drops speculative probed `next` frames
/// at full rest (`!keep_held`), shrinks the slot table, and returns the updated `cov_bytes` total.
pub(super) fn trim_slots<S: std::hash::BuildHasher>(
    slots: &mut std::collections::HashMap<SlotKey, SlotEntry, S>,
    keep_held: bool,
) -> usize {
    slots.retain(|_, e| e.used);
    if !keep_held {
        for e in slots.values_mut() {
            e.next = None;
        }
    }
    let cap = slots.len().saturating_mul(2).max(16);
    if slots.capacity() > cap {
        slots.shrink_to(cap);
    }
    slots.values().map(SlotEntry::decoded_bytes).sum()
}

pub(super) fn touch_entry_slots(atlas: &mut Atlas, slots: &[Option<(AtlasGlyph, u64)>; 2]) {
    for &(slot, epoch) in slots.iter().flatten() {
        if atlas.page_gen(slot.page) == epoch {
            atlas.touch(slot.page, slot.w * slot.h);
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn slot_key(
    icon_ptr: usize,
    px: u32,
    size: f32,
    facing: Facing,
    stroke_scale: u16,
    rate: AnimRate,
    is_indefinite: bool,
    playback: AnimPlayback,
    scope_id: u64,
) -> SlotKey {
    let short = ((px as f32 - size) * 64.0).round().clamp(0.0, 63.0) as u32;
    let px_packed = px | (short << 24) | (u32::from(facing == Facing::Mirrored) << 31);
    let scope = if playback.is_auto() && is_indefinite { 0 } else { scope_id };
    SlotKey { icon_ptr, px_packed, stroke_scale, rate_bits: rate.fps().to_bits(), scope }
}

pub(super) fn make_quad(a: AtlasGlyph, origin: [f32; 2], px: u32) -> GlyphQuad {
    GlyphQuad {
        rect: [origin[0], origin[1], px as f32, px as f32],
        uv: [(a.x + 1) as f32, (a.page as u32 * ATLAS_SIZE + a.y + 1) as f32],
        ink: 0,
        byte: 0,
        color: 0,
        outline: None,
        lcd: false,
    }
}
