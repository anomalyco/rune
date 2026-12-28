//! Side-table record, scaling, reach calculation, and canonical hashing for
//! [`RenderEffect`] / [`RenderEffectChain`] layers (`LAYER_RENDER_EFFECT_PARAM`).

use std::hash::Hasher;

use crate::paint_shader::{ColorFilterStep, TileMode};
use crate::{Instance, pack_u64_f32};

use super::{BlurStyle, RenderEffect, RenderEffectChain, blur_support_radius};

/// Sentinel in `Instance::params[3]` on a `Kind::Layer` marker carrying a composable
/// [`RenderEffectChain`] (`LayerRenderEffectDraw`).
pub const LAYER_RENDER_EFFECT_PARAM: f32 = 10.0;

#[inline]
fn clean_f32(v: f32) -> f32 {
    if !v.is_finite() || v == 0.0 { 0.0 } else { v }
}

#[inline]
fn canon_bits(v: f32) -> u32 {
    if v == 0.0 {
        0
    } else if v.is_nan() {
        0x7fc0_0000
    } else {
        v.to_bits()
    }
}

#[inline]
fn union_rect(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])]
}

impl RenderEffect {
    /// Returns a copy of this effect with spatial parameters (`sigma`, `dx`, `dy`, and nested
    /// `clip_rect`s) multiplied by `scale` (for converting logical points to device pixels).
    pub fn scaled(&self, scale: f32) -> Self {
        let s = if scale.is_finite() && scale > 0.0 { scale } else { 0.0 };
        match self {
            Self::Blur { sigma_x, sigma_y, tile } => {
                Self::Blur { sigma_x: sigma_x * s, sigma_y: sigma_y * s, tile: *tile }
            }
            Self::BlurMask { style, sigma_x, sigma_y } => {
                Self::BlurMask { style: *style, sigma_x: sigma_x * s, sigma_y: sigma_y * s }
            }
            Self::DropShadow { dx, dy, sigma_x, sigma_y, color, shadow_only } => {
                Self::DropShadow {
                    dx: dx * s,
                    dy: dy * s,
                    sigma_x: sigma_x * s,
                    sigma_y: sigma_y * s,
                    color: *color,
                    shadow_only: *shadow_only,
                }
            }
            Self::ColorFilter(f) => Self::ColorFilter(f.clone()),
            Self::Offset { dx, dy } => Self::Offset { dx: dx * s, dy: dy * s },
            Self::Compose { outer, inner } => Self::Compose {
                outer: Box::new(outer.scaled(s)),
                inner: Box::new(inner.scaled(s)),
            },
            Self::Blend { dst, src, mode } => Self::Blend {
                dst: Box::new(dst.scaled(s)),
                src: Box::new(src.scaled(s)),
                mode: *mode,
            },
        }
    }

    /// Computes `(output_bounds, intermediate_envelope)` for offscreen layer padding.
    ///
    /// Non-`Decal` blurs (`Clamp`, `Repeat`, `Mirror`) intentionally keep `r` unexpanded so the
    /// layer's own edge texels are tiled instead of transparent padding.
    fn reach_bounds(&self, r: [f32; 4]) -> ([f32; 4], [f32; 4]) {
        if self.is_noop() {
            return (r, r);
        }
        match self {
            Self::Blur { sigma_x, sigma_y, tile } => {
                if *tile != TileMode::Decal {
                    return (r, r);
                }
                let px = blur_support_radius(*sigma_x) as f32;
                let py = blur_support_radius(*sigma_y) as f32;
                let out = [r[0] - px, r[1] - py, r[2] + px, r[3] + py];
                (out, out)
            }
            Self::BlurMask { style, sigma_x, sigma_y } => {
                if *style == BlurStyle::Inner {
                    return (r, r);
                }
                let px = blur_support_radius(*sigma_x) as f32;
                let py = blur_support_radius(*sigma_y) as f32;
                let out = [r[0] - px, r[1] - py, r[2] + px, r[3] + py];
                (out, out)
            }
            Self::DropShadow { dx, dy, sigma_x, sigma_y, shadow_only, .. } => {
                let ox = clean_f32(*dx);
                let oy = clean_f32(*dy);
                let px = blur_support_radius(*sigma_x) as f32;
                let py = blur_support_radius(*sigma_y) as f32;
                let blurred = [r[0] - px, r[1] - py, r[2] + px, r[3] + py];
                let sh = [r[0] + ox - px, r[1] + oy - py, r[2] + ox + px, r[3] + oy + py];
                let out = if *shadow_only { sh } else { union_rect(r, sh) };
                (out, union_rect(blurred, sh))
            }
            Self::ColorFilter(_) => (r, r),
            Self::Offset { dx, dy } => {
                let ox = clean_f32(*dx);
                let oy = clean_f32(*dy);
                let out = [r[0] + ox, r[1] + oy, r[2] + ox, r[3] + oy];
                (out, union_rect(r, out))
            }
            Self::Compose { outer, inner } => {
                let (mid, env_in) = inner.reach_bounds(r);
                let (out, env_out) = outer.reach_bounds(mid);
                (out, union_rect(env_in, env_out))
            }
            Self::Blend { dst, src, .. } => {
                let (d_out, d_env) = dst.reach_bounds(r);
                let (s_out, s_env) = src.reach_bounds(r);
                (union_rect(d_out, s_out), union_rect(d_env, s_env))
            }
        }
    }

    /// Feeds a canonical representation of this effect into `h`.
    pub fn hash_into<H: Hasher>(&self, h: &mut H) {
        match self {
            Self::Blur { sigma_x, sigma_y, tile } => {
                h.write_u8(1);
                h.write_u32(canon_bits(*sigma_x));
                h.write_u32(canon_bits(*sigma_y));
                h.write_u32(tile.as_u32());
            }
            Self::BlurMask { style, sigma_x, sigma_y } => {
                h.write_u8(2);
                h.write_u32(style.as_u32());
                h.write_u32(canon_bits(*sigma_x));
                h.write_u32(canon_bits(*sigma_y));
            }
            Self::DropShadow { dx, dy, sigma_x, sigma_y, color, shadow_only } => {
                h.write_u8(3);
                h.write_u8(u8::from(*shadow_only));
                for v in [*dx, *dy, *sigma_x, *sigma_y, color[0], color[1], color[2], color[3]] {
                    h.write_u32(canon_bits(v));
                }
            }
            Self::ColorFilter(filter) => {
                h.write_u8(4);
                let mut flat = Vec::new();
                filter.flatten_into(&mut flat);
                h.write_usize(flat.len());
                for step in flat {
                    match step {
                        ColorFilterStep::Matrix(m) => {
                            h.write_u8(1);
                            for &v in m.as_slice() {
                                h.write_u32(canon_bits(v));
                            }
                        }
                        ColorFilterStep::Blend { color, mode } => {
                            h.write_u8(2);
                            h.write_u8(mode.as_u8());
                            for v in color {
                                h.write_u32(canon_bits(v));
                            }
                        }
                    }
                }
            }
            Self::Offset { dx, dy } => {
                h.write_u8(5);
                h.write_u32(canon_bits(*dx));
                h.write_u32(canon_bits(*dy));
            }
            Self::Compose { outer, inner } => {
                h.write_u8(6);
                inner.hash_into(h);
                outer.hash_into(h);
            }
            Self::Blend { dst, src, mode } => {
                h.write_u8(7);
                h.write_u8(mode.as_u8());
                dst.hash_into(h);
                src.hash_into(h);
            }
        }
    }

    /// Heap bytes owned by nested boxes/vectors inside this effect (excluding `size_of::<Self>()`).
    pub fn retained_bytes(&self) -> usize {
        match self {
            Self::Compose { outer, inner } => (2 * std::mem::size_of::<Self>())
                .saturating_add(outer.retained_bytes())
                .saturating_add(inner.retained_bytes()),
            Self::Blend { dst, src, .. } => (2 * std::mem::size_of::<RenderEffectChain>())
                .saturating_add(dst.retained_bytes())
                .saturating_add(src.retained_bytes()),
            _ => 0,
        }
    }
}

impl RenderEffectChain {
    /// Returns `true` when this chain has no clip, unit (or greater) finite alpha, and only no-op
    /// stages.
    pub fn is_noop(&self) -> bool {
        self.clip_rect.is_none()
            && self.alpha.is_finite()
            && self.alpha >= 1.0
            && self.steps.iter().all(RenderEffect::is_noop)
    }

    /// Returns a copy of this chain with all spatial parameters and `clip_rect` scaled by `scale`.
    pub fn scaled(&self, scale: f32) -> Self {
        let s = if scale.is_finite() && scale > 0.0 { scale } else { 0.0 };
        Self {
            steps: self.steps.iter().map(|step| step.scaled(s)).collect(),
            clip_rect: self.clip_rect.map(|c| [c[0] * s, c[1] * s, c[2] * s, c[3] * s]),
            alpha: self.alpha,
        }
    }

    /// Returns a copy of this chain with `clip_rect` (including nested `Blend` sub-chains)
    /// translated by `(dx, dy)` device pixels.
    pub fn with_clip_offset(&self, dx: f32, dy: f32) -> Self {
        let (dx, dy) = (clean_f32(dx), clean_f32(dy));
        if dx == 0.0 && dy == 0.0 {
            return self.clone();
        }
        Self {
            steps: self.steps.iter().map(|step| shift_step_clip(step, dx, dy)).collect(),
            clip_rect: self.clip_rect.map(|c| [c[0] + dx, c[1] + dy, c[2] + dx, c[3] + dy]),
            alpha: self.alpha,
        }
    }

    fn reach_bounds(&self, mut cur: [f32; 4]) -> ([f32; 4], [f32; 4]) {
        let mut env = cur;
        for step in &self.steps {
            let (next, step_env) = step.reach_bounds(cur);
            cur = next;
            env = union_rect(env, step_env);
        }
        (cur, env)
    }

    /// Conservative outward `[left, top, right, bottom]` device-pixel padding required around a
    /// layer's content bounds so intermediate and final stages fit inside its offscreen target.
    pub fn reach_px(&self) -> [f32; 4] {
        let (_, env) = self.reach_bounds([0.0; 4]);
        [
            clean_f32((-env[0]).max(0.0).ceil()),
            clean_f32((-env[1]).max(0.0).ceil()),
            clean_f32(env[2].max(0.0).ceil()),
            clean_f32(env[3].max(0.0).ceil()),
        ]
    }

    /// Feeds a canonical representation of this chain into `h`.
    pub fn hash_into<H: Hasher>(&self, h: &mut H) {
        h.write_usize(self.steps.len());
        for step in &self.steps {
            step.hash_into(h);
        }
        match self.clip_rect {
            Some(c) => {
                h.write_u8(1);
                for v in c {
                    h.write_u32(canon_bits(v));
                }
            }
            None => h.write_u8(0),
        }
        let a = if self.alpha.is_finite() { self.alpha.clamp(0.0, 1.0) } else { 0.0 };
        h.write_u32(canon_bits(a));
    }

    /// Deterministic 64-bit hash of this chain's stages, `clip_rect`, and `alpha`.
    pub fn state_hash(&self) -> u64 {
        let mut h = rune_motion::Fx::default();
        self.hash_into(&mut h);
        h.finish()
    }

    /// Returns `true` when any active blur stage uses a non-`Decal` [`TileMode`] (`Clamp`,
    /// `Repeat`, or `Mirror`).
    pub fn has_tiled_blur(&self) -> bool {
        self.steps.iter().any(step_has_tiled_blur)
    }

    /// Heap bytes owned by this chain's `steps` buffer and nested effects (excluding
    /// `size_of::<Self>()`).
    pub fn retained_bytes(&self) -> usize {
        let mut bytes = self.steps.capacity().saturating_mul(std::mem::size_of::<RenderEffect>());
        for step in &self.steps {
            bytes = bytes.saturating_add(step.retained_bytes());
        }
        bytes
    }
}

fn step_has_tiled_blur(step: &RenderEffect) -> bool {
    if step.is_noop() {
        return false;
    }
    match step {
        RenderEffect::Blur { tile, .. } => *tile != TileMode::Decal,
        RenderEffect::Compose { outer, inner } => {
            step_has_tiled_blur(inner) || step_has_tiled_blur(outer)
        }
        RenderEffect::Blend { dst, src, .. } => dst.has_tiled_blur() || src.has_tiled_blur(),
        _ => false,
    }
}

fn shift_step_clip(step: &RenderEffect, dx: f32, dy: f32) -> RenderEffect {
    match step {
        RenderEffect::Compose { outer, inner } => RenderEffect::Compose {
            outer: Box::new(shift_step_clip(outer, dx, dy)),
            inner: Box::new(shift_step_clip(inner, dx, dy)),
        },
        RenderEffect::Blend { dst, src, mode } => RenderEffect::Blend {
            dst: Box::new(dst.with_clip_offset(dx, dy)),
            src: Box::new(src.with_clip_offset(dx, dy)),
            mode: *mode,
        },
        other => other.clone(),
    }
}

fn hash_draw_state(box_size: [f32; 2], effect: &RenderEffectChain, reach_px: [f32; 4]) -> u64 {
    let mut h = rune_motion::Fx::default();
    for v in box_size {
        h.write_u32(canon_bits(v));
    }
    effect.hash_into(&mut h);
    for v in reach_px {
        h.write_u32(canon_bits(v));
    }
    h.finish()
}

/// Per-layer composable [`RenderEffectChain`] side-table record attached to a `Kind::Layer`
/// instance marker tagged with [`LAYER_RENDER_EFFECT_PARAM`].
#[derive(Clone, Debug, PartialEq)]
pub struct LayerRenderEffectDraw {
    /// Index of the opening `Kind::Layer` marker in the instance stream.
    pub layer_instance: u32,
    /// Layer reference box `[x, y, width, height]` in device pixels; `effect.clip_rect` is
    /// interpreted relative to `(box_rect[0], box_rect[1])`.
    pub box_rect: [f32; 4],
    /// Composable effect chain in device pixels applied to the completed layer before compositing.
    pub effect: RenderEffectChain,
    /// Outward `[left, top, right, bottom]` device-pixel padding for the offscreen layer target.
    pub reach_px: [f32; 4],
    /// Canonical hash of `(box_size, effect, reach_px)` packed into the marker's `uv`.
    pub state_hash: u64,
}

impl LayerRenderEffectDraw {
    /// Builds a [`LayerRenderEffectDraw`], returning `None` when `effect` is a no-op.
    pub fn new(
        layer_instance: u32,
        box_rect: [f32; 4],
        effect: RenderEffectChain,
    ) -> Option<Self> {
        if effect.is_noop() {
            return None;
        }
        let box_rect = box_rect.map(clean_f32);
        let reach_px = effect.reach_px();
        let state_hash = hash_draw_state([box_rect[2], box_rect[3]], &effect, reach_px);
        Some(Self { layer_instance, box_rect, effect, reach_px, state_hash })
    }

    /// Tags an opening `Kind::Layer` instance marker with [`LAYER_RENDER_EFFECT_PARAM`] and this
    /// record's `state_hash`.
    #[inline]
    pub fn tag_marker(&self, marker: &mut Instance) {
        marker.params[3] = LAYER_RENDER_EFFECT_PARAM;
        marker.uv = pack_u64_f32(self.state_hash);
    }

    /// Returns `self.effect` with any `box_rect`-local `clip_rect` shifted into the coordinate
    /// space of an offscreen target whose top-left corner sits at `target_origin`.
    pub fn effect_for_target(&self, target_origin: [f32; 2]) -> RenderEffectChain {
        self.effect.with_clip_offset(
            self.box_rect[0] - target_origin[0],
            self.box_rect[1] - target_origin[1],
        )
    }

    /// Returns `[x0, y0, x1, y1]` matching `self.box_rect` when this effect uses a non-`Decal`
    /// blur with zero outward reach, so the offscreen layer target is not padded by child AA
    /// margins (`GROW_FLAT`) whose transparent texels would otherwise be clamped or tiled.
    #[inline]
    pub fn tight_tile_edges(&self) -> Option<[f32; 4]> {
        if self.reach_px == [0.0; 4]
            && self.box_rect[2] > 0.0
            && self.box_rect[3] > 0.0
            && self.effect.has_tiled_blur()
        {
            Some([
                self.box_rect[0],
                self.box_rect[1],
                self.box_rect[0] + self.box_rect[2],
                self.box_rect[1] + self.box_rect[3],
            ])
        } else {
            None
        }
    }

    /// Translates `box_rect` in device pixels.
    pub fn translate(&mut self, dx: f32, dy: f32) {
        self.box_rect[0] = clean_f32(self.box_rect[0] + dx);
        self.box_rect[1] = clean_f32(self.box_rect[1] + dy);
    }

    /// Hashes this draw's box and effect parameters relative to `origin` (1/64 px quantization
    /// matching `Instance::hash_relative`).
    pub fn hash_relative<H: Hasher>(&self, origin: [f32; 2], h: &mut H) {
        let q = |v: f32| (v * 64.0).round() as i64;
        h.write_i64(q(self.box_rect[0] - origin[0]));
        h.write_i64(q(self.box_rect[1] - origin[1]));
        h.write_i64(q(self.box_rect[2]));
        h.write_i64(q(self.box_rect[3]));
        h.write_u64(self.state_hash);
    }

    /// Shifts `layer_instance` when earlier instances are inserted at `at`.
    #[inline]
    pub fn shift_instances_from(&mut self, at: u32, delta: u32) {
        if self.layer_instance >= at {
            self.layer_instance = self.layer_instance.saturating_add(delta);
        }
    }
}
