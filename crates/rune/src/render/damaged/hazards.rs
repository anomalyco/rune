//! Spatial disjointness checks and previous-frame hazard snapshots for GPU partial damage.
//!
//! A frame with a `BackdropBlur` or a turned/blurred `Layer` can still take retained partial
//! damage when:
//! 1. No active `El::shader` layer is present (custom fragment shaders remain globally whole-frame
//!    per #4369).
//! 2. Every active `BackdropBlur` and non-in-place `Layer` has finite geometry matching the
//!    previous kept frame identically (so additions, removals, moves, resizes, angle/blur/clip/
//!    opacity/ancestor changes, and content edits inside turned/blurred layers always trigger a
//!    full redraw).
//! 3. Every armed dirty rectangle is strictly disjoint from both old and new expanded footprints:
//!    each `BackdropBlur`'s `+3σ + 2` sample region plus a 1 px bilinear border (unioned with its
//!    composite quad bounds and transformed through any enclosing isolated layer turns/blurs), and
//!    each turned/blurred `Layer`'s unrotated local bounds and ancestor-transformed screen bounds
//!    plus a 1 px AA/bilinear border. Because any overlap aborts the entire frame to a whole-window
//!    redraw, cascading overlapping `BackdropBlur` chains (cf. #4370) are automatically redrawn
//!    together from below.

use super::cull::{effect_pixel_bounds, rect_empty, rect_union, u32_rect_to_i32};
use super::{DamageState, INSTANCE_WORDS, Instance, Kind, LAYER_SHADER_PARAM, MAX_RECTS, Renderer};
use crate::render::backdrop_blur;

/// Canonical IEEE-754 `f32` bit pattern with `-0.0` normalized to `+0.0`.
#[inline]
pub(in crate::render) fn f32_bits(v: f32) -> u32 {
    if v == 0.0 { 0 } else { v.to_bits() }
}

/// Canonical `f32` bit patterns for a 4-lane vector (`-0.0` normalized to `+0.0`).
#[inline]
pub(in crate::render) fn f32x4_bits(a: [f32; 4]) -> [u32; 4] {
    [f32_bits(a[0]), f32_bits(a[1]), f32_bits(a[2]), f32_bits(a[3])]
}

/// Mixes `words` into dual independent 64-bit hash lanes.
#[inline]
pub(in crate::render) fn mix_words(h1: &mut u64, h2: &mut u64, words: &[u32]) {
    for &word in words {
        let w = u64::from(word);
        *h1 = (*h1 ^ w).wrapping_mul(0x0100_0000_01b3);
        *h2 = h2.wrapping_add(w.wrapping_mul(0xbf58_476d_1ce4_e5b9)).rotate_left(27);
        *h2 = h2.wrapping_mul(0x94d0_49bb_1331_11eb);
    }
}

/// Dual independent 64-bit hashes over `slice`'s raw words so any change to a child instance inside
/// a turned or blurred layer (including off-viewport or clipped children) invalidates the retained
/// hazard snapshot.
pub(in crate::render) fn hash_instances(slice: &[Instance]) -> (u64, u64) {
    let mut h1: u64 = 0xcbf2_9ce4_8422_2325 ^ (slice.len() as u64);
    let mut h2: u64 = 0x9e37_79b9_7f4a_7c15 ^ (slice.len() as u64).rotate_left(32);
    mix_words(&mut h1, &mut h2, bytemuck::cast_slice::<Instance, u32>(slice));
    h1 ^= h1 >> 30;
    h1 = h1.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    h1 ^= h1 >> 27;
    h2 ^= h2 >> 31;
    h2 = h2.wrapping_mul(0x94d0_49bb_1331_11eb);
    h2 ^= h2 >> 29;
    (h1, h2)
}

/// Expands `[x0, y0, x1, y1]` by `pad` device pixels on each side, rounds outward to integer pixel
/// boundaries, and clamps to `size` (`[x0, y0, x1, y1)`). Returns `None` when any coordinate or
/// padding value is non-finite (or `pad < 0.0`) so callers conservatively fall back to full redraw.
pub(in crate::render) fn padded_edges_to_i32(edges: [f32; 4], pad: f32, size: (u32, u32)) -> Option<[i32; 4]> {
    if !edges.iter().all(|v| v.is_finite()) || !pad.is_finite() || pad < 0.0 {
        return None;
    }
    if edges[2] <= edges[0] || edges[3] <= edges[1] {
        return Some([0; 4]);
    }
    let w = size.0.min(i32::MAX as u32) as f32;
    let h = size.1.min(i32::MAX as u32) as f32;
    let x0 = (edges[0] - pad).floor().clamp(0.0, w);
    let y0 = (edges[1] - pad).floor().clamp(0.0, h);
    let x1 = (edges[2] + pad).ceil().clamp(0.0, w);
    let y1 = (edges[3] + pad).ceil().clamp(0.0, h);
    if !(x1 > x0 && y1 > y0) {
        return Some([0; 4]);
    }
    Some([x0 as i32, y0 as i32, x1 as i32, y1 as i32])
}

/// Whether two half-open `[x0, y0, x1, y1)` device-pixel rectangles share at least one pixel.
#[inline]
pub(super) fn rect_intersects(a: &[i32; 4], b: &[i32; 4]) -> bool {
    !rect_empty(a) && !rect_empty(b) && a[0] < b[2] && b[0] < a[2] && a[1] < b[3] && b[1] < a[3]
}

/// Folded signature of every enclosing inline clip and isolated ancestor layer (`parent` chain).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::render) struct EnclosingLayerSig {
    pub(in crate::render) depth: u32,
    pub(in crate::render) hash: (u64, u64),
}

/// Snapshot of one active `Kind::BackdropBlur` record's expanded footprint and drawing parameters.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct BlurHazard {
    /// Padded `[x0, y0, x1, y1)` pixel bounds covering `plan_region` (`+3σ + 2`) with a 1 px
    /// bilinear border, the composite quad bounds, and any enclosing layer turns/blurs.
    pub(super) bounds: [i32; 4],
    /// Exact raw instance words (index-independent so unrelated insertions earlier in the frame
    /// do not invalidate a stationary blur).
    pub(super) instance_words: [u32; INSTANCE_WORDS],
    /// Prepared `plan_region` edges in canonical `f32` bits.
    pub(super) region_bits: [u32; 4],
    /// Whether the record carries soft/rounded fade stops (`instance.fade != [0; 4]`).
    pub(super) has_fade: bool,
    /// Whether `backdrop_blur.records` holds a prepared pyramid slot for this record.
    pub(super) prepared: bool,
    /// True when the blur renders in the root frame pass (`effect_target` returned `None` layer),
    /// where a direct whole draw can only copy the backdrop if `dst` has `COPY_SRC`.
    pub(super) is_root: bool,
    /// Folded signature of enclosing inline clips and isolated ancestor layers, if any.
    pub(super) enclosing: Option<EnclosingLayerSig>,
}

/// Content identity for one active non-in-place isolated `Layer`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::render) enum LayerContentSig {
    /// Rendered this frame: instance count inside `begin..=end` and dual 64-bit word hash.
    Rendered { len: u32, hash: (u64, u64) },
    /// Reused cached offscreen texture: target allocation identity, cache key, and content size.
    Cached { target_identity: u64, cache: Option<(u64, u64)>, content_size: [u32; 2] },
}

/// Snapshot of one active non-in-place (`turn`, `free`, or `blur > 0`) isolated `Layer`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::render) struct LayerHazard {
    /// Unrotated (local-space) bounds `[x0, y0, x1, y1)` + 1 px pad, catching unrotated child
    /// bounds reported by `Damage::plan` or `arm_loop`.
    pub(in crate::render) local_bounds: [i32; 4],
    /// Window/screen-space bounds `[x0, y0, x1, y1)` transformed through this layer's and every
    /// active ancestor's `turn` and `+3σ` `blur` growth + 1 px AA/bilinear pad.
    pub(in crate::render) screen_bounds: [i32; 4],
    pub(in crate::render) rect_bits: [u32; 4],
    pub(in crate::render) clip_bits: [u32; 4],
    pub(in crate::render) enclosing: Option<EnclosingLayerSig>,
    pub(in crate::render) opacity_bits: u32,
    pub(in crate::render) blur_bits: u32,
    pub(in crate::render) blend: u8,
    pub(in crate::render) turn_bits: Option<[u32; 3]>,
    pub(in crate::render) free: bool,
    pub(in crate::render) fade: [u32; 4],
    pub(in crate::render) hole_bits: [u32; 4],
    pub(in crate::render) content: LayerContentSig,
}

/// Non-in-place layer hazards recorded at the end of `prepare_layers`.
#[derive(Clone, Debug, Default)]
pub(in crate::render) struct LayerHazards {
    /// True when any active `Render`/`Cached` layer has a custom `El::shader` (#4369).
    pub(in crate::render) has_shader: bool,
    /// True when any active non-in-place layer had non-finite geometry, transform, or clip inputs.
    pub(in crate::render) non_finite: bool,
    /// Index-independent snapshot of active turned/free/blurred isolated layers.
    pub(in crate::render) entries: Vec<LayerHazard>,
    /// Inclusive `(begin, end)` instance index spans for fast `arm_loop` / `arm_cycle` slot checks.
    pub(in crate::render) scopes: Vec<(u32, u32)>,
}

impl LayerHazards {
    pub(in crate::render) fn clear(&mut self) {
        self.has_shader = false;
        self.non_finite = false;
        self.entries.clear();
        self.scopes.clear();
    }
}

/// Global blend/fade/viewport parameters checked alongside active spatial hazards.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct FrameRenderMode {
    pub(super) viewport_matches: bool,
    pub(super) dst_copy_src: bool,
    pub(super) srgb_blend: bool,
    pub(super) fade_stops: [u32; 2],
}

/// Non-in-place hazard snapshot captured when the retained damage texture was drawn whole.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct RetainedHazards {
    pub(super) blurs: Vec<BlurHazard>,
    pub(super) layers: Vec<LayerHazard>,
    pub(super) srgb_blend: bool,
    pub(super) fade_stops: [u32; 2],
}

impl RetainedHazards {
    pub(super) fn clear(&mut self) {
        self.blurs.clear();
        self.layers.clear();
        self.srgb_blend = false;
        self.fade_stops = [0; 2];
    }

    pub(super) fn replace_from(
        &mut self,
        curr_blurs: &mut Vec<BlurHazard>,
        curr_layers: &[LayerHazard],
        mode: FrameRenderMode,
    ) {
        std::mem::swap(&mut self.blurs, curr_blurs);
        curr_blurs.clear();
        self.layers.clear();
        self.layers.extend_from_slice(curr_layers);
        self.srgb_blend = mode.srgb_blend;
        self.fade_stops = mode.fade_stops;
    }
}

/// Validates that every rect in `rects` (`[x0, y0, x1, y1)` half-open device pixels) is strictly
/// disjoint from all active `BackdropBlur` footprints and non-in-place `Layer` local/screen bounds
/// (both `prev` old bounds and `curr` new bounds), and when `prev` is `Some` (retained texture is
/// current), that no `BackdropBlur` or non-in-place `Layer` was added, removed, moved, or changed.
pub(super) fn check_hazards_for_rects(
    prev: Option<&RetainedHazards>,
    curr_blurs: &[BlurHazard],
    curr_layers: &LayerHazards,
    rects: &[[i32; 4]],
    mode: FrameRenderMode,
) -> Result<(), &'static str> {
    if let Some(prev) = prev
        && (prev.blurs != curr_blurs
            || prev.blurs.iter().any(|b| rects.iter().any(|r| rect_intersects(r, &b.bounds))))
    {
        return Err("backdrop blur");
    }
    if !curr_blurs.is_empty()
        && (!mode.viewport_matches
            || (!mode.dst_copy_src && curr_blurs.iter().any(|b| b.is_root))
            || curr_blurs.iter().any(|b| rects.iter().any(|r| rect_intersects(r, &b.bounds))))
    {
        return Err("backdrop blur");
    }
    if curr_layers.has_shader || curr_layers.non_finite {
        return Err("layer");
    }
    let layer_hit = |l: &LayerHazard| {
        rects.iter().any(|r| rect_intersects(r, &l.local_bounds) || rect_intersects(r, &l.screen_bounds))
    };
    if let Some(prev) = prev
        && (prev.layers != curr_layers.entries || prev.layers.iter().any(layer_hit))
    {
        return Err("layer");
    }
    if !curr_layers.entries.is_empty() && (!mode.viewport_matches || curr_layers.entries.iter().any(layer_hit)) {
        return Err("layer");
    }
    if let Some(prev) = prev
        && (!curr_blurs.is_empty() || !curr_layers.entries.is_empty())
    {
        let why = if !curr_blurs.is_empty() { "backdrop blur" } else { "layer" };
        if prev.srgb_blend != mode.srgb_blend {
            return Err(why);
        }
        let uses_fade = curr_blurs.iter().any(|b| b.has_fade)
            || curr_layers.entries.iter().any(|l| l.fade != [0; 4]);
        if uses_fade && prev.fade_stops != mode.fade_stops {
            return Err(why);
        }
    }
    Ok(())
}

/// Rejects loop-only patching (`arm_loop` / `arm_cycle`) when any patched slot is a `BackdropBlur`,
/// a non-in-place `Kind::Layer` (blurred, turned, non-finite, or `El::shader`), or lies inside an
/// active non-in-place layer's `begin..=end` scope.
pub(super) fn check_patched_slots(
    slots: &[u32],
    instances: &[Instance],
    held: Option<&[Instance]>,
    layers: &LayerHazards,
) -> Result<(), &'static str> {
    if layers.has_shader || layers.non_finite {
        return Err("layer");
    }
    let is_unsafe_layer = |inst: &Instance| {
        inst.kind() == Some(Kind::Layer)
            && (!inst.params[2].is_finite()
                || inst.params[2] > 0.0
                || !inst.border[1].is_finite()
                || inst.border[1] != 0.0
                || inst.params[3] == LAYER_SHADER_PARAM)
    };
    for &slot in slots {
        let idx = slot as usize;
        for inst in [instances.get(idx), held.and_then(|h| h.get(idx))].into_iter().flatten() {
            if inst.kind() == Some(Kind::BackdropBlur) {
                return Err("backdrop blur");
            }
            if is_unsafe_layer(inst) {
                return Err("layer");
            }
        }
        if layers.scopes.iter().any(|&(begin, end)| (begin..=end).contains(&slot)) {
            return Err("layer");
        }
    }
    Ok(())
}

impl Renderer {
    fn hazard_render_mode(&self, size: (u32, u32), dst_copy_src: bool) -> FrameRenderMode {
        FrameRenderMode {
            viewport_matches: self.layers.viewport == size,
            dst_copy_src,
            srgb_blend: self.srgb_blend,
            fade_stops: [f32_bits(self.fade_stops[0]), f32_bits(self.fade_stops[1])],
        }
    }

    /// Non-spatial blockers that always disallow retained partial redraw regardless of dirty rects.
    pub(super) fn non_spatial_in_place(&self, slots: bool) -> Result<(), &'static str> {
        let blocked_effect = self.effects.iter().any(|(_, i)| {
            i.kind() != Some(Kind::BackdropBlur) && (!slots || i.params[0] != 0.0)
        });
        if blocked_effect {
            return Err("effect");
        }
        if self.springs.is_some() {
            return Err("springs");
        }
        if self.surfaces.as_ref().is_some_and(|s| !s.draws_nothing()) {
            return Err("surface");
        }
        Ok(())
    }

    /// Checks non-spatial blockers and `slots` against `instances` and active non-in-place layers.
    pub(super) fn check_cycle_slots(
        &self,
        slots_ok: bool,
        slots: &[u32],
        instances: &[Instance],
    ) -> Result<(), &'static str> {
        self.non_spatial_in_place(slots_ok)?;
        check_patched_slots(slots, instances, None, &self.layers.hazards)
    }

    fn collect_blur_hazards(&self, size: (u32, u32), out: &mut Vec<BlurHazard>) -> Result<(), &'static str> {
        out.clear();
        let mut any_blur = false;
        let w = size.0.min(i32::MAX as u32) as i32;
        let h = size.1.min(i32::MAX as u32) as i32;
        for &(at, ref inst) in &self.effects {
            if inst.kind() != Some(Kind::BackdropBlur) {
                continue;
            }
            let Some((target, _inline_clip)) = self.effect_target(at) else {
                continue;
            };
            any_blur = true;
            if !inst.rect.iter().all(|v| v.is_finite())
                || !inst.clip.iter().all(|v| v.is_finite())
                || !inst.params[0].is_finite()
                || inst.params[0] < 0.0
            {
                return Err("backdrop blur");
            }
            let enclosing = self.layers.enclosing_layer_sig_for_instance(at).ok_or("backdrop blur")?;
            let Some(plan) = backdrop_blur::plan_region(inst, self.layers.viewport) else {
                continue;
            };
            let mut bounds = padded_edges_to_i32(plan.region, 1.0, size).ok_or("backdrop blur")?;
            bounds = rect_union(bounds, effect_pixel_bounds(inst, w, h));
            if let Some(layer_idx) = target {
                let screen_edges = self
                    .layers
                    .transform_edges_to_screen(layer_idx, plan.region, true)
                    .ok_or("backdrop blur")?;
                let screen_bounds = padded_edges_to_i32(screen_edges, 1.0, size).ok_or("backdrop blur")?;
                bounds = rect_union(bounds, screen_bounds);
            }
            let mut instance_words = [0u32; INSTANCE_WORDS];
            instance_words.copy_from_slice(bytemuck::cast_slice(std::slice::from_ref(inst)));
            out.push(BlurHazard {
                bounds,
                instance_words,
                region_bits: f32x4_bits(plan.region),
                has_fade: inst.fade != [0; 4],
                prepared: self.has_backdrop_blur_at(at),
                is_root: target.is_none(),
                enclosing,
            });
        }
        if (any_blur && self.layers.viewport != size) || (!any_blur && self.has_backdrop_blur()) {
            return Err("backdrop blur");
        }
        Ok(())
    }

    pub(super) fn check_i32_rects_in_place(
        &self,
        slots: bool,
        rects: &[[i32; 4]],
        size: (u32, u32),
    ) -> Result<(), &'static str> {
        self.non_spatial_in_place(slots)?;
        let mut d = super::lock(&self.damage);
        let mut curr_blurs = std::mem::take(&mut d.blur_scratch);
        let mode = self.hazard_render_mode(size, true);
        let res = self.collect_blur_hazards(size, &mut curr_blurs).and_then(|()| {
            let prev = d.retained.as_ref().filter(|k| k.current).map(|k| &k.hazards);
            check_hazards_for_rects(prev, &curr_blurs, &self.layers.hazards, rects, mode)
        });
        curr_blurs.clear();
        d.blur_scratch = curr_blurs;
        res
    }

    pub(super) fn check_u32_rects_in_place(
        &self,
        slots: bool,
        rects: &[[u32; 4]],
        size: (u32, u32),
    ) -> Result<(), &'static str> {
        let count = rects.len().min(MAX_RECTS);
        let mut buf = [[0i32; 4]; MAX_RECTS];
        for (dst, &src) in buf[..count].iter_mut().zip(&rects[..count]) {
            *dst = u32_rect_to_i32(src);
        }
        self.check_i32_rects_in_place(slots, &buf[..count], size)
    }

    /// Validates `d.armed` against non-spatial blockers, current frame hazards, and (when the
    /// retained texture is current) previous frame hazards. When a catch-up whole frame is about
    /// to render into `retained`, snapshots the new hazards into `retained.hazards`.
    pub(super) fn check_armed_in_place(
        &self,
        d: &mut DamageState,
        slots: bool,
        dst: &wgpu::Texture,
    ) -> Result<(), &'static str> {
        self.non_spatial_in_place(slots)?;
        let dst_size = (dst.width(), dst.height());
        let dst_copy_src = dst.usage().contains(wgpu::TextureUsages::COPY_SRC);
        let count = d.armed.len().min(MAX_RECTS);
        let mut buf = [[0i32; 4]; MAX_RECTS];
        for (dst, &src) in buf[..count].iter_mut().zip(&d.armed[..count]) {
            *dst = u32_rect_to_i32(src);
        }
        let mut curr_blurs = std::mem::take(&mut d.blur_scratch);
        let mode = self.hazard_render_mode(dst_size, dst_copy_src);
        let res = self.collect_blur_hazards(dst_size, &mut curr_blurs).and_then(|()| {
            let prev = d.retained.as_ref().filter(|k| k.current).map(|k| &k.hazards);
            check_hazards_for_rects(prev, &curr_blurs, &self.layers.hazards, &buf[..count], mode)
        });
        if res.is_ok()
            && let Some(k) = d.retained.as_mut()
            && !k.current
        {
            k.hazards.replace_from(&mut curr_blurs, &self.layers.hazards.entries, mode);
        }
        curr_blurs.clear();
        d.blur_scratch = curr_blurs;
        res
    }
}

#[cfg(test)]
#[path = "hazards_tests.rs"]
mod tests;
