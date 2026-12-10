//! Unified animated-icon frame evaluation across allocating (`Atlas`) and in-place (`InPlaceAtlas`)
//! glyph-atlas sinks.

use rune_motion::{AnimPlayback, AnimRate};

use super::super::Facing;
use super::super::dynamic::IconCacheKey;
use super::slot::{SlotEntry, SlotKey, make_quad, slot_key, touch_entry_slots};
use super::{AnimState, AnimatedIcons, AnimatedQuad, PlaybackInput};
use crate::atlas::{ATLAS_SIZE, Atlas, AtlasGlyph, InPlaceAtlas};

/// Abstraction over full glyph-atlas allocation (`Atlas`) and non-allocating in-place updates
/// (`InPlaceAtlas<'_>`).
trait AtlasSink {
    const CAN_ALLOCATE: bool;
    fn page_gen(&self, page: u16) -> u64;
    fn upload_gen(&self) -> u64;
    fn touch_slots(&mut self, slots: &[Option<(AtlasGlyph, u64)>; 2]);
    fn write_bordered(&mut self, slot: AtlasGlyph, page_gen: u64, px: u32, cov: &[u8]) -> bool;
    fn put_bordered(&mut self, px: u32, cov: &[u8]) -> Option<(AtlasGlyph, u64)>;
}

impl AtlasSink for Atlas {
    const CAN_ALLOCATE: bool = true;
    #[inline] fn page_gen(&self, page: u16) -> u64 { Atlas::page_gen(self, page) }
    #[inline] fn upload_gen(&self) -> u64 { self.upload_gen }
    #[inline] fn touch_slots(&mut self, slots: &[Option<(AtlasGlyph, u64)>; 2]) { touch_entry_slots(self, slots); }
    #[inline] fn write_bordered(&mut self, slot: AtlasGlyph, page_gen: u64, px: u32, cov: &[u8]) -> bool {
        Atlas::write_bordered(self, slot, page_gen, px, cov)
    }
    #[inline] fn put_bordered(&mut self, px: u32, cov: &[u8]) -> Option<(AtlasGlyph, u64)> {
        Atlas::put_bordered(self, px, cov)
    }
}

impl AtlasSink for InPlaceAtlas<'_> {
    const CAN_ALLOCATE: bool = false;
    #[inline] fn page_gen(&self, page: u16) -> u64 { InPlaceAtlas::page_gen(self, page) }
    #[inline] fn upload_gen(&self) -> u64 { InPlaceAtlas::upload_gen(self) }
    #[inline] fn touch_slots(&mut self, _slots: &[Option<(AtlasGlyph, u64)>; 2]) {}
    #[inline] fn write_bordered(&mut self, slot: AtlasGlyph, page_gen: u64, px: u32, cov: &[u8]) -> bool {
        InPlaceAtlas::write_bordered(self, slot, page_gen, px, cov)
    }
    #[inline] fn put_bordered(&mut self, _px: u32, _cov: &[u8]) -> Option<(AtlasGlyph, u64)> { None }
}

fn stamp_entry(
    entry: &mut SlotEntry, use_seq: u64, t: f64, sample_t: f64,
    hold_end: bool, playback: AnimPlayback, state: AnimState,
) {
    entry.used = true;
    entry.last_use = use_seq;
    entry.last_t = t;
    entry.last_sample_t = sample_t;
    entry.last_hold_end = hold_end;
    entry.last_playback = playback;
    entry.last_state = state;
}

impl AnimatedIcons {
    /// Legacy auto-playback wrapper around [`Self::frame_quad_controlled`].
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn frame_quad(
        &mut self, atlas: &mut Atlas, icon_ptr: IconCacheKey, sized: (u32, f32), origin: [f32; 2],
        facing: Facing, stroke_scale: f32, rate: AnimRate, t: f64, mount_t: f64, scope_id: u64,
    ) -> Option<AnimatedQuad> {
        self.frame_quad_controlled(atlas, icon_ptr, sized, origin, facing, stroke_scale, rate, t, mount_t, PlaybackInput::auto(), scope_id)
    }

    /// Evaluates `icon_ptr` at runtime time `t` under `input` during a full paint, allocating its
    /// double-buffered glyph-atlas tile pair when needed and flipping between them ONLY when the
    /// quantized coverage bytes changed.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn frame_quad_controlled(
        &mut self, atlas: &mut Atlas, icon_ptr: IconCacheKey, sized: (u32, f32), origin: [f32; 2],
        facing: Facing, stroke_scale: f32, rate: AnimRate, t: f64, mount_t: f64, input: PlaybackInput, scope_id: u64,
    ) -> Option<AnimatedQuad> {
        self.frame_quad_with(atlas, icon_ptr, sized, origin, facing, stroke_scale, rate, t, mount_t, input, scope_id)
    }

    /// Legacy auto-playback wrapper around [`Self::frame_quad_in_place_controlled`].
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn frame_quad_in_place(
        &mut self, atlas: InPlaceAtlas<'_>, icon_ptr: IconCacheKey, sized: (u32, f32), origin: [f32; 2],
        facing: Facing, stroke_scale: f32, rate: AnimRate, t: f64, mount_t: f64, scope_id: u64,
    ) -> Option<AnimatedQuad> {
        self.frame_quad_in_place_controlled(atlas, icon_ptr, sized, origin, facing, stroke_scale, rate, t, mount_t, PlaybackInput::auto(), scope_id)
    }

    /// Loop-step variant of [`Self::frame_quad_controlled`] taking [`InPlaceAtlas`], which by
    /// construction cannot allocate in or evict from the glyph atlas or inflate `Shelf::live_texels`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn frame_quad_in_place_controlled(
        &mut self, mut atlas: InPlaceAtlas<'_>, icon_ptr: IconCacheKey, sized: (u32, f32), origin: [f32; 2],
        facing: Facing, stroke_scale: f32, rate: AnimRate, t: f64, mount_t: f64, input: PlaybackInput, scope_id: u64,
    ) -> Option<AnimatedQuad> {
        self.frame_quad_with(&mut atlas, icon_ptr, sized, origin, facing, stroke_scale, rate, t, mount_t, input, scope_id)
    }

    #[allow(clippy::too_many_arguments)]
    fn frame_quad_with<A: AtlasSink>(
        &mut self, atlas: &mut A, icon_ptr: IconCacheKey, (px, size): (u32, f32), origin: [f32; 2],
        facing: Facing, stroke_scale: f32, rate: AnimRate, t: f64, mount_t: f64, input: PlaybackInput, scope_id: u64,
    ) -> Option<AnimatedQuad> {
        let (key, sample_t, hold_end, advancing, snapped_size, stroke_scale) =
            self.quad_inputs(icon_ptr, px, size, facing, stroke_scale, rate, t, mount_t, input, scope_id)?;

        let use_seq = self.next_use();
        if matches!(icon_ptr, IconCacheKey::Dynamic(_)) && let Some(pe) = self.plans.get_mut(&icon_ptr) {
            pe.last_use = use_seq;
        }
        if let Some(entry) = self.slots.get_mut(&key)
            && let Some((slot, epoch)) = entry.slots[entry.cur as usize]
            && atlas.page_gen(u16::from(slot.page)) == epoch
            && entry.can_reuse(t, sample_t, input.playback, hold_end)
        {
            entry.used = true;
            entry.last_use = use_seq;
            atlas.touch_slots(&entry.slots);
            let pending = entry.pending_upload(atlas.upload_gen());
            return Some(AnimatedQuad { quad: make_quad(slot, origin, px), state: entry.last_state, changed: pending });
        }

        if !self.slots.contains_key(&key) {
            if !A::CAN_ALLOCATE {
                return None;
            }
            let needed = (px as usize).checked_mul(px as usize)?;
            if !self.evict_for(Some(key), 1, needed) {
                return None;
            }
        }

        let eval = self.eval_into_scratch(
            key, icon_ptr, px, snapped_size, facing, stroke_scale, rate, t, sample_t, hold_end, advancing, input,
        )?;
        self.sync_gauge();
        let state = eval.state;
        let upload_gen = atlas.upload_gen();

        if self.slots.contains_key(&key) {
            let (valid_cur, same_cov, next_idx) = {
                let entry = self.slots.get(&key)?;
                let cur_slot = entry.slots[entry.cur as usize];
                let valid_cur = cur_slot.filter(|&(s, g)| atlas.page_gen(u16::from(s.page)) == g);
                let same_cov = valid_cur.is_some() && entry.last_cov.as_slice() == self.scratch_cov.as_slice();
                let next_idx = match valid_cur {
                    Some(_) if entry.pending_upload(upload_gen) => entry.cur as usize,
                    Some(_) => 1 - entry.cur as usize,
                    None => 0,
                };
                (valid_cur, same_cov, next_idx)
            };

            if valid_cur.is_none() && !A::CAN_ALLOCATE {
                return None;
            }

            if let Some((slot, _)) = valid_cur
                && same_cov
            {
                let pending = {
                    let entry = self.slots.get_mut(&key)?;
                    stamp_entry(entry, use_seq, t, sample_t, hold_end, input.playback, state);
                    atlas.touch_slots(&entry.slots);
                    entry.pending_upload(upload_gen)
                };
                self.store_probed(key, eval.probed, eval.changes_every_tick);
                return Some(AnimatedQuad { quad: make_quad(slot, origin, px), state, changed: pending });
            }

            let existing_target = self.slots.get(&key)?.slots[next_idx];
            let placed = match existing_target {
                Some((slot, epoch)) if atlas.write_bordered(slot, epoch, px, &self.scratch_cov) => (slot, epoch),
                _ => {
                    let fresh = atlas.put_bordered(px, &self.scratch_cov)?;
                    self.slots.get_mut(&key)?.slots[next_idx] = Some(fresh);
                    fresh
                }
            };
            if let Some(other) = self.slots.get(&key)?.slots[1 - next_idx] {
                atlas.touch_slots(&[Some(other), None]);
            }
            self.record_written(key, next_idx, use_seq, t, sample_t, hold_end, input.playback, state, upload_gen)?;
            self.store_probed(key, eval.probed, eval.changes_every_tick);
            return Some(AnimatedQuad { quad: make_quad(placed.0, origin, px), state, changed: true });
        }

        let first = atlas.put_bordered(px, &self.scratch_cov)?;
        let (slots, active) = match atlas.put_bordered(px, &self.scratch_cov) {
            Some(second) if atlas.page_gen(u16::from(first.0.page)) == first.1 => ([Some(first), Some(second)], first),
            Some(second) => ([Some(second), None], second),
            None => ([Some(first), None], first),
        };
        let last_cov = self.scratch_cov.clone();
        self.cov_bytes += last_cov.len();
        self.slots.insert(
            key,
            SlotEntry {
                slots, cur: 0, last_write_gen: atlas.upload_gen(), last_cov, last_t: t, last_sample_t: sample_t,
                last_hold_end: hold_end, last_playback: input.playback, last_state: state, next: None,
                changes_every_tick: eval.changes_every_tick, last_use: use_seq, used: true,
            },
        );
        self.store_probed(key, eval.probed, eval.changes_every_tick);
        Some(AnimatedQuad { quad: make_quad(active.0, origin, px), state, changed: true })
    }

    #[allow(clippy::too_many_arguments)]
    fn quad_inputs(
        &self, icon_ptr: IconCacheKey, px: u32, size: f32, facing: Facing,
        stroke_scale: f32, rate: AnimRate, t: f64, mount_t: f64, input: PlaybackInput, scope_id: u64,
    ) -> Option<(SlotKey, f64, bool, bool, f32, f32)> {
        if px == 0 || px + 4 > ATLAS_SIZE {
            return None;
        }
        let plan = &self.plans.get(&icon_ptr)?.plan;
        let is_indefinite = plan.has_indefinite;
        let (sample_t, hold_end, advancing) = if input.playback.is_auto() {
            let st = if is_indefinite { t } else { (t - mount_t).max(0.0) };
            (st, false, true)
        } else {
            let s = input.clock.peek(input.playback, plan.duration(), is_indefinite, t, input.reduced_motion);
            (s.sample_t, s.hold_end, s.advancing)
        };
        let short = ((px as f32 - size) * 64.0).round().clamp(0.0, 63.0) as u32;
        let snapped_size = px as f32 - short as f32 / 64.0;
        let (scale_q, stroke_scale) = super::super::stroke_scale::quantize(stroke_scale);
        let key = slot_key(icon_ptr, px, size, facing, scale_q, rate, is_indefinite, input.playback, scope_id);
        Some((key, sample_t, hold_end, advancing, snapped_size, stroke_scale))
    }

    #[allow(clippy::too_many_arguments)]
    fn record_written(
        &mut self, key: SlotKey, next_idx: usize, use_seq: u64, t: f64, sample_t: f64,
        hold_end: bool, playback: AnimPlayback, state: AnimState, upload_gen: u64,
    ) -> Option<()> {
        let entry = self.slots.get_mut(&key)?;
        stamp_entry(entry, use_seq, t, sample_t, hold_end, playback, state);
        entry.cur = next_idx as u8;
        entry.last_write_gen = upload_gen;
        if entry.last_cov.len() != self.scratch_cov.len() {
            self.cov_bytes = self.cov_bytes.saturating_sub(entry.last_cov.len()) + self.scratch_cov.len();
            entry.last_cov.resize(self.scratch_cov.len(), 0);
        }
        entry.last_cov.copy_from_slice(&self.scratch_cov);
        Some(())
    }
}
