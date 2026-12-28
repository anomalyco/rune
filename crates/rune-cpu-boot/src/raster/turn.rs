//! Layers turned by a multiple of 90° (`bin::quarter`). A tile can't draw one from its own
//! pixels, since what it shows comes from elsewhere, even from outside the window, so before
//! any tile paints, each turned layer's contents paint upright into a buffer of their own (its
//! target, as the GPU draws them into the layer's texture), and the layer's end composites that
//! buffer turned, sampled as shader.wgsl's turned `KIND_LAYER` branch samples its texture.

use super::super::bin::{Bins, Layer, Show, TILE_H, TILE_W};
use super::super::effect::{CpuEffectHook, CpuEffectScratch};
use super::super::shade::Clip;
use super::super::{Scene, Target};
use super::{Exec, Painter, RunScratch, hole_alpha};
use rune_paint::Instance;

/// A turned layer's contents, painted upright: premultiplied B, G, R, A bytes, a row of
/// `target`'s width after another. They're 8-bit, not half floats like the GPU's `Rgba16Float`
/// layer target and this painter's other layer scratch tiles, so the composite can come out a
/// rounding step off the GPU's, most visibly below full opacity.
pub(crate) struct Turned {
    target: [i32; 4],
    px: Vec<u8>,
    mips: Vec<crate::software_fx::filters::MipLevel>,
}

/// Paints one turned layer's upright contents (used both ahead of phase 0 for non-effect turned
/// layers and at `Barrier::EffectLayer` for turned layers containing `Kind::Effect`).
pub(super) fn prerender_one(
    scene: &Scene<'_>,
    l: Layer,
    exec: &dyn Exec,
    wide: &dyn Exec,
    effect_scratch: &mut CpuEffectScratch,
    effect_hook: Option<&mut CpuEffectHook<'_>>,
) -> Option<Turned> {
    let turn = l.turn?;
    let t = turn.target;
    let w = u32::try_from(t[2].checked_sub(t[0])?).ok()?;
    let h = u32::try_from(t[3].checked_sub(t[1])?).ok()?;
    if w == 0 || h == 0 {
        return None;
    }
    let bytes = (w as usize)
        .checked_mul(h as usize)?
        .checked_mul(4)
        .filter(|&b| b <= isize::MAX as usize)?;
    let mut px = Vec::new();
    px.try_reserve_exact(bytes).ok()?;
    px.resize(bytes, 0u8);
    let begin = &scene.instances[l.begin as usize];
    let root_begin = scene.root_index_offset.saturating_add(l.begin);
    let exempt = if scene.sw_fx.enabled && begin.params[3] == rune_paint::LAYER_SCROLL_FADE_BLUR_PARAM {
        scene.sw_fx.scroll_fade_blur_at(root_begin).map_or(&[][..], |s| s.exempt_ranges.as_slice())
    } else {
        &[]
    };
    let is_exempt = |off: usize| -> bool {
        if exempt.is_empty() { return false; }
        let ri = root_begin.saturating_add(1).saturating_add(off as u32);
        exempt.iter().any(|r| ri >= r.start && ri < r.end)
    };
    let empty_inst = || {
        let mut z: Instance = bytemuck::Zeroable::zeroed();
        z.params[1] = rune_paint::KIND_RECT;
        z
    };
    let d = [-t[0] as f32, -t[1] as f32];
    let body = &scene.instances[l.begin as usize + 1..l.end as usize];
    let moved: Vec<Instance> = body
        .iter()
        .enumerate()
        .map(|(off, i)| if is_exempt(off) { empty_inst() } else { shifted(i, d) })
        .collect();
    let shifted_spatial = (scene.has_active_spatial_nodes() && (t[0] != 0 || t[1] != 0))
        .then(|| crate::shift_spatial_nodes_clips(scene.spatial_nodes, d));
    let layer_origin = [scene.origin[0] + t[0] as f32, scene.origin[1] + t[1] as f32];
    let mut part = scene.part_at(&moved, (w, h), l.begin + 1, layer_origin);
    if l.additive && scene.sw_fx.enabled {
        part.sw_fx.root_additive = true;
    }
    if let Some(nodes) = shifted_spatial.as_deref() {
        part = part.spatial_nodes(nodes);
    }
    let part_bins = Bins::of(&part);
    let all: Vec<u32> = (0..part_bins.tile_count() as u32).collect();
    let ctx = RunScratch {
        cached: None,
        blur: None,
        effect_scratch: Some(effect_scratch),
        effect_hook,
    };
    super::run_with_cache(&part, &part_bins, &mut Target::new(&mut px, w, h), &all, exec, wide, ctx);
    let mips = if scene.sw_fx.enabled {
        crate::software_fx::apply_layer_fx(scene, l.begin, t, &mut px);
        if !exempt.is_empty() && (0..body.len()).any(is_exempt) {
            let mut ex_px = vec![0u8; bytes];
            let ex_moved: Vec<Instance> = body
                .iter()
                .enumerate()
                .map(|(off, i)| if is_exempt(off) { shifted(i, d) } else { empty_inst() })
                .collect();
            let mut ex_part = scene.part_at(&ex_moved, (w, h), l.begin + 1, layer_origin);
            if let Some(nodes) = shifted_spatial.as_deref() {
                ex_part = ex_part.spatial_nodes(nodes);
            }
            let ex_bins = Bins::of(&ex_part);
            let ex_all: Vec<u32> = (0..ex_bins.tile_count() as u32).collect();
            super::run_with_cache(&ex_part, &ex_bins, &mut Target::new(&mut ex_px, w, h), &ex_all, exec, wide, RunScratch::default());
            let linear = scene.linear_target();
            for (dst, src) in px.as_chunks_mut::<4>().0.iter_mut().zip(ex_px.as_chunks::<4>().0.iter()) {
                if u32::from_ne_bytes(*src) == 0 { continue; }
                if linear {
                    let c = crate::software_fx::blend::decode_bgra_linear(*src);
                    crate::software_fx::blend::over_rgba_linear(dst, c);
                } else {
                    crate::blend::over_bgra8_px(dst, *src);
                }
            }
        }
        if begin.layer_mips() {
            crate::software_fx::filters::build_mip_chain(&px, w, h, scene.linear_target())
        } else {
            Vec::new()
        }
    } else if begin.params[3] == rune_paint::LAYER_RENDER_EFFECT_PARAM
        && let Some(draw) = scene.sw_fx.color_filter_render_effect_at(root_begin)
    {
        let origin = [scene.origin[0] + t[0] as f32, scene.origin[1] + t[1] as f32];
        let shifted = draw.effect_for_target(origin);
        crate::software_fx::apply_render_effect_bgra(&mut px, w, h, &shifted);
        Vec::new()
    } else {
        Vec::new()
    };
    Some(Turned { target: t, px, mips })
}

/// Paints the contents of each non-effect turned layer whose end draws in `tiles`, by plan; empty
/// when there are none. Turned layers containing `Kind::Effect` (`l.cpu_effect`) defer to their
/// `Barrier::EffectLayer` so effect hooks execute in strict painter order.
pub(super) fn prerender(
    scene: &Scene<'_>,
    bins: &Bins,
    tiles: &[u32],
    exec: &dyn Exec,
    wide: &dyn Exec,
    effect_scratch: &mut CpuEffectScratch,
) -> Vec<Option<Turned>> {
    let mut out: Vec<Option<Turned>> = Vec::new();
    // `bins.layers` is sorted by strictly ascending `begin` with properly nested scopes, so
    // tracking the furthest `end` of prior turned or CPU-effect `Show::Render` layers is O(1).
    let mut max_isolated_end = 0u32;
    for (p, &l) in bins.layers.iter().enumerate() {
        if l.show != Show::Render || (l.turn.is_none() && !l.cpu_effect) { continue; }
        if l.end < max_isolated_end { continue; }
        max_isolated_end = l.end;
        if l.turn.is_none() || l.cpu_effect { continue; }
        let b = bins.bounds[l.end as usize];
        let shown = tiles.iter().any(|&t| {
            let (tx, ty) = (t % bins.cols, t / bins.cols);
            ((tx * TILE_W) as i32) < b[2] && (((tx + 1) * TILE_W) as i32) > b[0] && ((ty * TILE_H) as i32) < b[3] && (((ty + 1) * TILE_H) as i32) > b[1]
        });
        if !shown { continue; }
        if let Some(turned) = prerender_one(scene, l, exec, wide, effect_scratch, None) {
            if out.is_empty() { out.resize_with(bins.layers.len(), || None); }
            out[p] = Some(turned);
        }
    }
    out
}

/// `i` moved by `d` (whole pixels): every position it holds (`Instance::translate`).
fn shifted(i: &Instance, d: [f32; 2]) -> Instance {
    let mut m = *i;
    m.translate(d[0], d[1]);
    m
}

impl Painter<'_, '_> {
    /// A turned layer's end: its contents' buffer over pixels `r`, each pixel turned back into
    /// it and sampled bilinearly (nothing outside it), by the layer's opacity, clip and hole.
    #[inline(never)]
    pub(super) fn turned(&mut self, plan: usize, r: [u32; 4]) {
        let Some(Some(t)) = self.turned.get(plan) else { return };
        let l = self.bins.layers[plan];
        let Some(turn) = l.turn else { return };
        let begin = &self.scene.instances[l.begin as usize];
        let opacity = if begin.fill[3].is_nan() { 0.0 } else { begin.fill[3].clamp(0.0, 1.0) };
        let mode = l.blend_mode;
        let skip_zero = self.scene.preserves_zero_src(mode);
        if opacity <= 0.0 && skip_zero { return; }
        let (Some(w), Some(h)) = (t.target[2].checked_sub(t.target[0]), t.target[3].checked_sub(t.target[1])) else { return };
        if w <= 0 || h <= 0 { return; }
        let clip = Clip::of_spatial_layer(self.scene.spatial_nodes, begin, begin.layer_fade_stops().unwrap_or(self.scene.fade_stops));
        let ([c, s], pivot, sp_off) = (turn.cs, turn.pivot, turn.offset);
        let inv_xf = match turn.xform {
            Some(xf) => {
                let Some(inv) = crate::software_fx::InverseTransform::from_layer(xf) else { return };
                Some(inv)
            }
            None => None,
        };
        let filter = begin.layer_filter();
        let linear = self.scene.linear_target();
        let use_sw_sample = self.scene.sw_fx.enabled
            && (linear || !t.mips.is_empty() || filter == rune_paint::LayerFilter::Sharp);
        let nearest = filter == rune_paint::LayerFilter::Nearest;
        let (wu, hu) = (w as u32, h as u32);
        let texel = |x: i32, y: i32| -> [f32; 4] {
            if linear {
                return crate::software_fx::filters::load_bgra_texel(&t.px, wu, hu, x, y, true);
            }
            if x < 0 || y < 0 || x >= w || y >= h { return [0.0; 4]; }
            let at = (y as usize * w as usize + x as usize) * 4;
            let p = &t.px[at..at + 4];
            [p[2] as f32 / 255.0, p[1] as f32 / 255.0, p[0] as f32 / 255.0, p[3] as f32 / 255.0]
        };
        let mix = |a: [f32; 4], b: [f32; 4], f: f32| -> [f32; 4] { std::array::from_fn(|k| a[k] * (1.0 - f) + b[k] * f) };
        let sample_at = |u: [f32; 2], dpx: [f32; 2], dpy: [f32; 2]| -> [f32; 4] {
            if use_sw_sample {
                let lp = [u[0] - t.target[0] as f32, u[1] - t.target[1] as f32];
                return crate::software_fx::filters::sample_layer_filtered(&t.px, &t.mips, wu, hu, lp, dpx, dpy, filter, linear);
            }
            if nearest {
                let lx = u[0] - t.target[0] as f32;
                let ly = u[1] - t.target[1] as f32;
                if lx.is_finite() && ly.is_finite() { texel(lx.floor() as i32, ly.floor() as i32) } else { [0.0; 4] }
            } else {
                let local = [u[0] - t.target[0] as f32 - 0.5, u[1] - t.target[1] as f32 - 0.5];
                if local[0].is_finite() && local[1].is_finite() {
                    let base = [local[0].floor(), local[1].floor()];
                    let f = [local[0] - base[0], local[1] - base[1]];
                    let (bx, by) = (base[0] as i32, base[1] as i32);
                    let (bx1, by1) = (bx.saturating_add(1), by.saturating_add(1));
                    mix(mix(texel(bx, by), texel(bx1, by), f[0]), mix(texel(bx, by1), texel(bx1, by1), f[0]), f[1])
                } else {
                    [0.0; 4]
                }
            }
        };
        for y in r[1]..r[3] {
            for x in r[0]..r[2] {
                let p = [x as f32 + 0.5, y as f32 + 0.5];
                let sc = [p[0] - sp_off[0], p[1] - sp_off[1]];
                let color = if turn.unrotated {
                    let local = [sc[0] - t.target[0] as f32, sc[1] - t.target[1] as f32];
                    if local[0] >= 0.0 && local[1] >= 0.0 && local[0] < w as f32 && local[1] < h as f32 {
                        texel(local[0].floor() as i32, local[1].floor() as i32)
                    } else {
                        [0.0; 4]
                    }
                } else if let Some(inv) = inv_xf {
                    inv.map(sc).map_or([0.0; 4], |u| {
                        let (dpx, dpy) = if use_sw_sample { inv.jacobian(sc, u) } else { ([1.0, 0.0], [0.0, 1.0]) };
                        sample_at(u, dpx, dpy)
                    })
                } else {
                    let q = [sc[0] - pivot[0], sc[1] - pivot[1]];
                    sample_at([pivot[0] + c * q[0] + s * q[1], pivot[1] + c * q[1] - s * q[0]], [c, -s], [s, c])
                };
                if skip_zero && color == [0.0; 4] { continue; }
                let a = opacity * clip.alpha(p) * hole_alpha(p, l.hole);
                let out = color.map(|v| v * a);
                if !skip_zero || out != [0.0; 4] {
                    if mode.is_normal() { self.put(x, y, out); } else { self.put_mode(x, y, out, mode); }
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "turn_tests.rs"]
mod tests;
