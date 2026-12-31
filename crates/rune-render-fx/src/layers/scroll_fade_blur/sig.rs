//! `cap_rect`-scoped content fingerprints for `ScrollFade::blur` offscreen strips.

#![forbid(unsafe_code)]

use std::hash::Hasher;

use super::super::LayersFxSlotExt as _;
use super::super::plan::{Disposition, Layer};
use super::encode::is_range_exempt;
use super::{ScrollFadeExemptRange, StripGeometry, rect_overlaps};
use crate::hash_bits::{f32_bits, f32x4_bits, mix_words};
use crate::{Blend, Instance, Kind, Renderer};

/// Content fingerprint of one active blurred strip's captured source + Pass 1 blur output.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::layers) struct StripRenderSig {
    pub cap_rect: [u32; 4],
    pub tmp_rect: [u32; 4],
    pub edge_dir: [u32; 4],
    pub valid_bounds: [u32; 4],
    pub curve: [u32; 2],
    pub format: rune_gpu::TextureFormat,
    pub srgb_blend: bool,
    pub blend: Blend,
    pub fade_stops: [u32; 2],
    pub bindings: u64,
    pub atlas_gen: u64,
    pub image_gen: u64,
    pub exempt_hash: u64,
    pub len: u32,
    pub hash: (u64, u64),
}

/// Returns `true` when `child` is an isolated or non-normal-blend descendant layer whose entire
/// subtree must be hashed conservatively because an interior edit inside it can affect `cap_rect`.
#[inline]
fn child_layer_affects_strip(child: &Layer, disp: Disposition, cap_rect: [f32; 4]) -> bool {
    if !child.blend_mode.is_normal() {
        return true;
    }
    match disp {
        Disposition::Skip | Disposition::Inline => false,
        Disposition::Render { rect, cache: None } => {
            if !rect.iter().all(|v| v.is_finite()) || !(rect[2] >= 0.0 && rect[3] >= 0.0) {
                return true;
            }
            let raw = [rect[0], rect[1], rect[0] + rect[2], rect[1] + rect[3]];
            let bounds = match child.turn {
                Some(lt) if lt.is_finite() => lt.forward_bounds(raw),
                Some(_) => return true,
                None => raw,
            };
            if !bounds.iter().all(|v| v.is_finite()) {
                return true;
            }
            rect_overlaps(
                [bounds[0] - 1.0, bounds[1] - 1.0, bounds[2] + 1.0, bounds[3] + 1.0],
                cap_rect,
            )
        }
        _ => true,
    }
}

/// Returns `true` when `inst` may contribute to `cap_rect` (with a `1.0 px` conservative pad),
/// failing closed on scope/effect/unknown kinds, negative or non-finite softness/sigma, and
/// non-finite or inverted bounds. Callers must reject `spatial_id() != 0` records first because
/// external spatial-node transforms and opacity are not tracked here.
#[inline]
fn instance_affects_strip(inst: &Instance, cap_rect: [f32; 4]) -> bool {
    let Some(kind) = inst.kind() else {
        return true;
    };
    match kind {
        Kind::Layer | Kind::LayerEnd | Kind::Effect | Kind::BackdropBlur => return true,
        Kind::Rect | Kind::Shadow | Kind::Gradient | Kind::Dashed | Kind::Radial
            if !inst.params[2].is_finite() || inst.params[2] < 0.0 =>
        {
            return true;
        }
        _ => {}
    }
    match inst.damage_quad_bounds() {
        Some((x0, y0, x1, y1))
            if x0.is_finite()
                && y0.is_finite()
                && x1.is_finite()
                && y1.is_finite()
                && x1 >= x0
                && y1 >= y0 =>
        {
            rect_overlaps([x0 - 1.0, y0 - 1.0, x1 + 1.0, y1 + 1.0], cap_rect)
        }
        _ => true,
    }
}

/// Computes a strip content signature scoped to `geom.cap_rect` (and its non-exempt records).
///
/// Returns `None` when the opening marker or any non-exempt record (including inside forced
/// subtrees) carries `spatial_id() != 0`, since external spatial-node transforms and opacity can
/// change without altering instance bytes. Each included record is tagged with its relative
/// inclusion order so reordering overlapping instances invalidates the strip, while edits that
/// remain strictly outside `cap_rect` on both the prior and current frames keep it unchanged.
pub(in crate::layers) fn compute_strip_render_sig(
    renderer: &Renderer,
    layer_index: usize,
    geom: &StripGeometry,
    valid_bounds: [f32; 4],
    exempt: &[ScrollFadeExemptRange],
    instances: &[Instance],
) -> Option<StripRenderSig> {
    if geom.edge >= 4 || !geom.cap_rect.iter().all(|v| v.is_finite()) {
        return None;
    }
    let fx = renderer.layers.fx.layers_ref()?;
    let l = fx.plan[layer_index];
    let start = (l.begin as usize).checked_add(1)?;
    let end = l.end as usize;
    if start > end || end > instances.len() || instances[l.begin as usize].spatial_id() != 0 {
        return None;
    }
    let ef = renderer.effects.partition_point(|(at, _)| *at <= l.begin);
    if renderer.effects.get(ef).is_some_and(|(at, _)| *at < l.end) {
        return None;
    }
    #[cfg(feature = "media")]
    if let Some(s) = &renderer.surfaces
        && (0..s.len()).any(|k| {
            let before = s.before_instance(k);
            before > l.begin && before <= l.end
        })
    {
        return None;
    }
    let (mut child_h1, mut child_h2) = (0xcbf2_9ce4_8422_2325u64, 0x9e37_79b9_7f4a_7c15u64);
    for (child_idx, child) in fx.plan.iter().enumerate().skip(layer_index + 1) {
        if child.begin >= l.end {
            break;
        }
        if child.end >= l.end
            || !child.blur.is_finite()
            || child.cache.is_some()
            || child.shader.is_some()
            || child.mask.is_some()
            || child.motion_blur.is_some()
            || child.drop_shadow.is_some()
            || child.render_effect.is_some()
            || child.scroll_fade_blur.is_some()
            || child.fade_stops.is_some()
        {
            return None;
        }
        let disp = fx.planner.dispositions.get(child_idx).copied()?;
        let (tag, dr) = match disp {
            Disposition::Skip => (0u32, [0.0; 4]),
            Disposition::Inline => (1u32, [0.0; 4]),
            Disposition::InlineCutout(_) => (5u32, [0.0; 4]),
            Disposition::InlineErase => (6u32, [0.0; 4]),
            Disposition::Render { rect, cache: None } => (2u32, rect),
            _ => return None,
        };
        let r = f32x4_bits(dr);
        let blend =
            u32::from(child.blend == Blend::PlusLighter) | (u32::from(child.blend_mode.as_u8()) << 1);
        mix_words(&mut child_h1, &mut child_h2, &[tag, r[0], r[1], r[2], r[3], f32_bits(child.blur), blend]);
    }
    let edge_bit = 1u8 << geom.edge;
    let can_skip_exempt = exempt.windows(2).all(|w| w[0].end <= w[1].start);
    let mut plan_cur = layer_index + 1;
    let mut ex_cur = 0usize;
    let mut force_end = 0u32;
    let (mut h1, mut h2) = (0xcbf2_9ce4_8422_2325u64, 0x9e37_79b9_7f4a_7c15u64);
    let mut included = 0u32;
    let mut has_images = false;
    for (idx, inst) in instances[start..end].iter().enumerate() {
        let idx_u32 = (start + idx) as u32;
        while let Some(child) = fx.plan.get(plan_cur) {
            if child.begin >= l.end || child.begin > idx_u32 {
                break;
            }
            if child.end >= idx_u32 {
                let disp = fx.planner.dispositions.get(plan_cur).copied()?;
                let skip = can_skip_exempt
                    && is_range_exempt(child.begin..child.end.saturating_add(1), exempt, Some(edge_bit));
                if !skip && child_layer_affects_strip(child, disp, geom.cap_rect) {
                    force_end = force_end.max(child.end.saturating_add(1));
                }
            }
            plan_cur += 1;
        }
        if idx_u32 >= force_end && can_skip_exempt {
            while ex_cur < exempt.len()
                && ((exempt[ex_cur].edge_mask & edge_bit) == 0 || exempt[ex_cur].end <= idx_u32)
            {
                ex_cur += 1;
            }
            if ex_cur < exempt.len() && exempt[ex_cur].start <= idx_u32 {
                continue;
            }
        }
        if inst.spatial_id() != 0 {
            return None;
        }
        if idx_u32 < force_end || instance_affects_strip(inst, geom.cap_rect) {
            if inst.kind() == Some(Kind::Image) {
                has_images = true;
            }
            mix_words(&mut h1, &mut h2, &[included]);
            mix_words(
                &mut h1,
                &mut h2,
                bytemuck::cast_slice::<Instance, u32>(std::slice::from_ref(inst)),
            );
            included = included.saturating_add(1);
        }
    }
    mix_words(
        &mut h1,
        &mut h2,
        &[
            included,
            child_h1 as u32,
            (child_h1 >> 32) as u32,
            child_h2 as u32,
            (child_h2 >> 32) as u32,
        ],
    );
    h1 ^= h1 >> 30;
    h1 = h1.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    h1 ^= h1 >> 27;
    h2 ^= h2 >> 31;
    h2 = h2.wrapping_mul(0x94d0_49bb_1331_11eb);
    h2 ^= h2 >> 29;
    Some(StripRenderSig {
        cap_rect: f32x4_bits(geom.cap_rect),
        tmp_rect: f32x4_bits(geom.tmp_rect),
        edge_dir: f32x4_bits(geom.edge_dir),
        valid_bounds: f32x4_bits(valid_bounds),
        curve: [f32_bits(geom.strip_width_px), f32_bits(geom.sigma_edge_px)],
        format: renderer.layer_format(),
        srgb_blend: renderer.srgb_blend,
        blend: l.blend,
        fade_stops: [f32_bits(renderer.fade_stops[0]), f32_bits(renderer.fade_stops[1])],
        bindings: renderer.layers.bindings,
        atlas_gen: renderer.layers.atlas_content_gen,
        image_gen: if has_images { renderer.layers.image_content_gen } else { 0 },
        exempt_hash: hash_exempt(exempt),
        len: included,
        hash: (h1, h2),
    })
}

fn hash_exempt(exempt: &[ScrollFadeExemptRange]) -> u64 {
    let mut h = rune_motion::Fx::default();
    h.write_usize(exempt.len());
    for ex in exempt {
        h.write_u32(ex.start);
        h.write_u32(ex.end);
        h.write_u8(ex.edge_mask);
    }
    h.finish()
}
