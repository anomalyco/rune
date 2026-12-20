//! Same-length `Kind::Layer` / `Kind::LayerEnd` flattening when offscreen layer-effect hooks are
//! unavailable or the renderer runs on `Uber::FlatCore`.
//!
//! Keeps the raw caller slice intact in `Uploads::baseline` (preserving `last_instances`,
//! `held_instances`, partial `Damage`, and `UploadPrefixProof`) while pushing each scope's
//! composed clip, soft clip fade, rounded clip radii, opacity, and `spatial_id` directly onto its
//! interior primitives and replacing `Kind::Layer` / `Kind::LayerEnd` markers with inert,
//! clipped-out zero-area `Kind::Rect` records.

#![forbid(unsafe_code)]

use std::ops::Range;

use crate::instance::{
    Instance, KIND_RECT, Kind, NO_CLIP, STOP_FADE_BIAS, pack_clip_radii, pack_fade, shader_consts,
    unpack_clip_radii, unpack_fade,
};

use super::image_fast::SpanImageScan;

const FADE_MAX_PX: f32 = 65_504.0;
const FADE_STOPS_BIT: u32 = 0x80;

/// Zero-area, fully clipped-out `Kind::Rect` (`RunKind::RectFast`) replacing `Kind::Layer` and
/// `Kind::LayerEnd` markers so neither `shader.wgsl` (`kind == 8.0` image-atlas read) nor
/// `rect_fast.wgsl` emits fragments or changes instance indices.
const INERT_RECT: Instance = Instance {
    rect: [0.0; 4],
    radii: [0.0; 4],
    fill: [0.0; 4],
    border: [0.0; 4],
    params: [0.0, KIND_RECT, 0.0, 1.0],
    uv: [0.0; 4],
    clip: [0.0; 4],
    fade: [0; 4],
};

#[derive(Clone, Copy)]
struct FlatLayerScope {
    begin: u32,
    clip: [f32; 4],
    fade: [u32; 4],
    opacity: f32,
    spatial_id: u16,
}

/// Action `write_instances` must apply after reconciling raw-stream dirty spans with flattened
/// layer scopes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FlatDirtyEffect {
    /// No flattening transition occurred and no dirty span touched a flattened layer scope.
    None,
    /// Flattening toggled on/off or scope boundaries changed; `dirty_spans` covers `0..len`.
    Full,
    /// A dirty span modified an interior primitive inside an unchanged scope (no header dirty);
    /// rebatch and invalidate occlusion because composed `clip`/`fade` can change `RunKind`.
    InteriorTouched,
    /// One or more scope headers fell in `dirty_spans`; their `[begin..=end]` spans were merged
    /// starting at the returned earliest `begin`.
    Expanded(usize),
}

/// Returns `true` when `instances` contains any `Kind::Layer` or `Kind::LayerEnd` marker and
/// offscreen layer-effect hooks are unavailable (or the renderer runs on `Uber::FlatCore`).
///
/// Short-circuits in O(1) without scanning `instances` when concrete FX hooks are registered on a
/// non-`FlatCore` renderer.
#[inline]
pub(crate) fn should_flatten_layers(is_flat_core: bool, instances: &[Instance]) -> bool {
    (is_flat_core || !crate::layers_core::fx_hooks::has_fx_renderer_hooks())
        && instances
            .iter()
            .any(|i| matches!(i.kind(), Some(Kind::Layer | Kind::LayerEnd)))
}

#[inline]
fn sanitize_opacity(v: f32) -> f32 {
    if v.is_finite() && v > 0.0 {
        v.min(1.0)
    } else {
        0.0
    }
}

#[inline]
fn clip_is_empty(c: [f32; 4]) -> bool {
    !(c[2] > c[0] && c[3] > c[1])
}

#[inline]
fn fade_extent(w: f32) -> f32 {
    if w > STOP_FADE_BIAS {
        w - STOP_FADE_BIAS
    } else {
        w.abs()
    }
}

#[inline]
fn same_fade_kind(a: f32, b: f32) -> bool {
    (a > STOP_FADE_BIAS) == (b > STOP_FADE_BIAS) && (a < 0.0) == (b < 0.0)
}

#[inline]
fn with_fade_tag(template: f32, extent: f32) -> f32 {
    let e = extent.clamp(0.0, FADE_MAX_PX);
    if template > STOP_FADE_BIAS {
        let tagged = STOP_FADE_BIAS + e;
        if tagged > STOP_FADE_BIAS { tagged } else { e }
    } else if template < 0.0 {
        -e
    } else {
        e
    }
}

#[inline]
fn decode_fade(clip: [f32; 4], fade: [u32; 4]) -> ([f32; 4], [f32; 4]) {
    if (fade[0] | fade[1]) == 0 {
        return ([0.0; 4], clip);
    }
    let (raw_w, offsets) = unpack_fade(fade);
    let mut widths = [0.0f32; 4];
    let mut origins = clip;
    for edge in 0..4 {
        let raw = raw_w[edge];
        let mag = raw.abs();
        let off_byte = (fade[2] >> (edge * 8)) & 0x7f;
        if mag <= 0.0 || !raw.is_finite() || off_byte >= 127 {
            continue;
        }
        let is_stops = ((fade[2] >> (edge * 8)) & FADE_STOPS_BIT) != 0;
        widths[edge] = if is_stops {
            let tagged = STOP_FADE_BIAS + mag;
            if tagged > STOP_FADE_BIAS { tagged } else { mag }
        } else {
            raw
        };
        let dist = offsets[edge] * mag;
        origins[edge] = if edge < 2 { clip[edge] - dist } else { clip[edge] + dist };
    }
    (widths, origins)
}

#[inline]
fn ceil_f32(v: f64) -> f32 {
    let f = v as f32;
    if f64::from(f) < v { f.next_up() } else { f }
}

#[inline]
fn floor_f32(v: f64) -> f32 {
    let f = v as f32;
    if f64::from(f) > v { f.next_down() } else { f }
}

const CONT_G0: f64 = 1.14602295;
const MIXED_FINE_MAX: f32 =
    shader_consts::CLIP_RADII_LANE_MASK as f32 * shader_consts::CLIP_RADII_FINE_STEP;
const MIXED_PACK_MAX: f32 =
    shader_consts::CLIP_RADII_LANE_MASK as f32 * shader_consts::CLIP_RADII_COARSE_STEP;

/// Signed distance to `clip.wgsl`'s `sd_continuous` corner (`dx, dy` inward from the box corner).
#[inline]
fn sd_continuous_corner(dx: f64, dy: f64, mag: f64) -> f64 {
    let e = f64::from(shader_consts::CONTINUOUS_K) * mag;
    let (vx, vy) = (e - dx, e - dy);
    if vx <= 0.0 || vy <= 0.0 {
        return (-dx).max(-dy);
    }
    let u = vy.atan2(vx) * (4.0 / std::f64::consts::PI) - 1.0;
    let u2 = u * u;
    vx.hypot(vy) - e * (CONT_G0 + u2 * (-0.37573161 + u2 * (0.30796609 - 0.07724354 * u2)))
}

#[inline]
fn inv_continuous_axis(d: f64, mag: f64) -> f64 {
    let e = f64::from(shader_consts::CONTINUOUS_K) * mag;
    if d >= e { return 0.0; }
    let (mut lo, mut hi) = (0.0, e);
    for _ in 0..32 {
        let mid = 0.5 * (lo + hi);
        if sd_continuous_corner(mid, d, mag) > 0.0 { lo = mid; } else { hi = mid; }
    }
    hi
}

#[inline]
fn corner_mag_f64(src_clip: [f32; 4], raw_r: f32) -> f64 {
    if !raw_r.is_finite() || raw_r == 0.0 { return 0.0; }
    let half = (f64::from(src_clip[2]) - f64::from(src_clip[0]))
        .max(0.0)
        .min((f64::from(src_clip[3]) - f64::from(src_clip[1])).max(0.0))
        * 0.5;
    f64::from(raw_r.abs()).min(half)
}

#[inline]
fn half_min_side(c: [f32; 4]) -> f32 {
    (c[2] - c[0]).max(0.0).min((c[3] - c[1]).max(0.0)) * 0.5
}

/// Tightens `next` against `clip`'s exact corner curves (`[tl, tr, br, bl]`), using
/// `sd_continuous` for negative continuous corners, collapsing to `[0.0; 4]` when disjoint.
#[inline]
fn trim_rect_against_rounded_clip(mut next: [f32; 4], clip: [f32; 4], radii: [f32; 4]) -> [f32; 4] {
    if clip_is_empty(next) { return [0.0; 4]; }
    for c in 0..4 {
        let (raw, mag) = (radii[c], corner_mag_f64(clip, radii[c]));
        if mag <= 0.0 { continue; }
        let cont = raw < 0.0;
        let ext = if cont { mag * f64::from(shader_consts::CONTINUOUS_K) } else { mag };
        let (is_r, is_b) = (c == 1 || c == 2, c == 2 || c == 3);
        let dx = if is_r { f64::from(clip[2]) - f64::from(next[0]) } else { f64::from(next[2]) - f64::from(clip[0]) };
        let dy = if is_b { f64::from(clip[3]) - f64::from(next[1]) } else { f64::from(next[3]) - f64::from(clip[1]) };
        if dx < ext && dy < ext {
            let out = if cont { sd_continuous_corner(dx, dy, mag) >= 0.0 } else { (ext - dx).powi(2) + (ext - dy).powi(2) >= ext * ext };
            if out { return [0.0; 4]; }
        }
        if dx < ext {
            let need = if cont { inv_continuous_axis(dx.max(0.0), mag) } else { ext - (ext * ext - (ext - dx).powi(2)).max(0.0).sqrt() };
            if is_b { next[3] = next[3].min(floor_f32(f64::from(clip[3]) - need)); } else { next[1] = next[1].max(ceil_f32(f64::from(clip[1]) + need)); }
        }
        if dy < ext {
            let need = if cont { inv_continuous_axis(dy.max(0.0), mag) } else { ext - (ext * ext - (ext - dy).powi(2)).max(0.0).sqrt() };
            if is_r { next[2] = next[2].min(floor_f32(f64::from(clip[2]) - need)); } else { next[0] = next[0].max(ceil_f32(f64::from(clip[0]) + need)); }
        }
        if clip_is_empty(next) { return [0.0; 4]; }
    }
    next
}

/// Nudges `next` inward when corner `c` requires a residual radius exceeding `cap_r`.
#[inline]
fn nudge_overflowing_corner(mut next: [f32; 4], src: [f32; 4], raw_r: f32, c: usize, cap_r: f32) -> [f32; 4] {
    let mag = corner_mag_f64(src, raw_r);
    if mag <= 0.0 { return next; }
    let (cont, k) = (raw_r < 0.0, f64::from(shader_consts::CONTINUOUS_K));
    let ext = if cont { mag * k } else { mag };
    let (is_r, is_b) = (c == 1 || c == 2, c == 2 || c == 3);
    let in_x = (if is_r { f64::from(src[2]) - f64::from(next[0]) } else { f64::from(next[2]) - f64::from(src[0]) }) < ext;
    let in_y = (if is_b { f64::from(src[3]) - f64::from(next[1]) } else { f64::from(next[3]) - f64::from(src[1]) }) < ext;
    if in_x && in_y {
        let diag = if cont { 1.0 - CONT_G0 * std::f64::consts::FRAC_1_SQRT_2 } else { 1.0 - std::f64::consts::FRAC_1_SQRT_2 };
        let t = ext * diag * (1.0 + 1e-12);
        if is_r { next[2] = next[2].min(floor_f32(f64::from(src[2]) - t)); } else { next[0] = next[0].max(ceil_f32(f64::from(src[0]) + t)); }
        if is_b { next[3] = next[3].min(floor_f32(f64::from(src[3]) - t)); } else { next[1] = next[1].max(ceil_f32(f64::from(src[1]) + t)); }
        return next;
    }
    let target = (ext - if cont { f64::from(cap_r) * k } else { f64::from(cap_r) }).max(0.0) * (1.0 + 1e-6);
    let (prev, shrink_y) = (next, next[2] - next[0] <= next[3] - next[1]);
    let apply = |n: &mut [f32; 4], d: f64| {
        if shrink_y {
            if is_b { n[3] = n[3].min(floor_f32(f64::from(src[3]) - d)); } else { n[1] = n[1].max(ceil_f32(f64::from(src[1]) + d)); }
        } else if is_r {
            n[2] = n[2].min(floor_f32(f64::from(src[2]) - d));
        } else {
            n[0] = n[0].max(ceil_f32(f64::from(src[0]) + d));
        }
    };
    apply(&mut next, target.min(ext));
    if next == prev { apply(&mut next, ext); }
    next
}

/// Residual signed nominal radius at `corner` (`0..4` = TL, TR, BR, BL) of `next_clip` so no pixel
/// accepted by `next_clip` leaks outside `src_clip`'s rounded corner `raw_r`. Uses `sd_continuous`
/// for negative continuous corners and divides `rem` back by `CONTINUOUS_K` (no double scaling).
#[inline]
fn residual_corner_radius(src_clip: [f32; 4], next_clip: [f32; 4], raw_r: f32, corner: usize) -> f32 {
    let mag = corner_mag_f64(src_clip, raw_r);
    if mag <= 0.0 { return 0.0; }
    let (is_r, is_b) = (corner == 1 || corner == 2, corner == 2 || corner == 3);
    let dx = if is_r { f64::from(src_clip[2]) - f64::from(next_clip[2]) } else { f64::from(next_clip[0]) - f64::from(src_clip[0]) }.max(0.0);
    let dy = if is_b { f64::from(src_clip[3]) - f64::from(next_clip[3]) } else { f64::from(next_clip[1]) - f64::from(src_clip[1]) }.max(0.0);
    let (cont, k) = (raw_r < 0.0, f64::from(shader_consts::CONTINUOUS_K));
    if dx == 0.0 && dy == 0.0 { return if cont { -(mag as f32) } else { mag as f32 }; }
    let ext = if cont { mag * k } else { mag };
    if dx >= ext || dy >= ext { return 0.0; }
    let inside = if cont { sd_continuous_corner(dx, dy, mag) <= 0.0 } else { (ext - dx).powi(2) + (ext - dy).powi(2) <= ext * ext };
    if inside { return 0.0; }
    let rem = (ext - dx.max(dy)).max(0.0);
    if cont { -((rem / k) as f32) } else { rem as f32 }
}

#[inline]
fn combine_residuals(o_clip: [f32; 4], o_w: u32, o_r: [f32; 4], i_clip: [f32; 4], i_w: u32, i_r: [f32; 4], next: [f32; 4]) -> [f32; 4] {
    std::array::from_fn(|c| {
        let or = if o_w != 0 { residual_corner_radius(o_clip, next, o_r[c], c) } else { 0.0 };
        let ir = if i_w != 0 { residual_corner_radius(i_clip, next, i_r[c], c) } else { 0.0 };
        match (or < 0.0, ir < 0.0) {
            (true, true) => -or.abs().max(ir.abs()),
            (false, false) => or.abs().max(ir.abs()),
            // `pack_clip_radii` encodes one curve sign per clip; a continuous corner hugs the
            // diagonal ~0.4% closer than a circular arc of equal radius, so nudge circular 1.02x.
            (true, false) => -or.abs().max(ir * 1.02),
            (false, true) => -ir.abs().max(or * 1.02),
        }
    })
}

/// Tightens `next_clip` against `outer_word` and `inner_word` rounded clips and packs their
/// conservative residual radii into `fade[3]`. Caps overflowing corners to `0.5 * min(w, h)` (and
/// `MIXED_PACK_MAX` = 254 px when corners are mixed), and rounds mixed non-zero corners **up** to
/// `pack_clip_radii`'s `0.5` / `2.0` px quantization step to prevent leakage.
#[inline]
fn compose_clip_radii(
    outer_clip: [f32; 4],
    outer_word: u32,
    inner_clip: [f32; 4],
    inner_word: u32,
    mut next_clip: [f32; 4],
) -> ([f32; 4], u32) {
    if outer_word == 0 && inner_word == 0 { return (next_clip, 0); }
    if inner_word == 0 && next_clip == outer_clip { return (next_clip, outer_word); }
    if outer_word == 0 && next_clip == inner_clip { return (next_clip, inner_word); }
    let (outer_r, inner_r) = (unpack_clip_radii(outer_word), unpack_clip_radii(inner_word));
    let trim_both = |mut n: [f32; 4]| {
        if outer_word != 0 { n = trim_rect_against_rounded_clip(n, outer_clip, outer_r); }
        if inner_word != 0 { n = trim_rect_against_rounded_clip(n, inner_clip, inner_r); }
        n
    };
    next_clip = trim_both(next_clip);
    let mut overflow = false;
    for _ in 0..8 {
        if clip_is_empty(next_clip) { return ([0.0; 4], 0); }
        let half = half_min_side(next_clip);
        let probe = combine_residuals(outer_clip, outer_word, outer_r, inner_clip, inner_word, inner_r, next_clip)
            .map(|v| { let m = v.abs().min(half); if m == 0.0 { 0.0 } else if v < 0.0 { -m } else { m } });
        let (mixed, any_neg) = (probe.iter().any(|&v| v != probe[0]), probe.iter().any(|&v| v < 0.0));
        overflow = false;
        for c in 0..4 {
            for &(word, clip, r) in &[(outer_word, outer_clip, outer_r[c]), (inner_word, inner_clip, inner_r[c])] {
                if word == 0 { continue; }
                let base = if mixed { half_min_side(next_clip).min(MIXED_PACK_MAX) } else { half_min_side(next_clip) };
                let cap = if any_neg && r > 0.0 { base / 1.02 } else { base };
                if residual_corner_radius(clip, next_clip, r, c).abs() > cap {
                    next_clip = nudge_overflowing_corner(next_clip, clip, r, c, cap);
                    overflow = true;
                    if clip_is_empty(next_clip) { return ([0.0; 4], 0); }
                }
            }
        }
        if !overflow { break; }
        next_clip = trim_both(next_clip);
    }
    if overflow || clip_is_empty(next_clip) { return ([0.0; 4], 0); }
    let next_half = half_min_side(next_clip);
    let clamped = combine_residuals(outer_clip, outer_word, outer_r, inner_clip, inner_word, inner_r, next_clip)
        .map(|v| { let m = v.abs().min(next_half); if m == 0.0 { 0.0 } else if v < 0.0 { -m } else { m } });
    if clamped[0] == clamped[1] && clamped[1] == clamped[2] && clamped[2] == clamped[3] {
        return (next_clip, pack_clip_radii(next_clip, clamped));
    }
    let any_neg = clamped.iter().any(|&v| v < 0.0);
    let unified = clamped.map(|v| if v == 0.0 { 0.0 } else if any_neg && v > 0.0 { (v * 1.02).min(next_half) } else { v.abs() });
    let step = if unified.iter().fold(0.0f32, |m, &r| m.max(r)) > MIXED_FINE_MAX {
        shader_consts::CLIP_RADII_COARSE_STEP
    } else {
        shader_consts::CLIP_RADII_FINE_STEP
    };
    let quantized = unified.map(|m| {
        if m == 0.0 { return 0.0; }
        let up = ((m / step).ceil() * step).min(next_half);
        if any_neg { -up } else { up }
    });
    (next_clip, pack_clip_radii(next_clip, quantized))
}

/// Converts stop-tagged (`FADE_STOPS_BIT`) edges on a `Kind::Layer` marker to linear ramps
/// (clearing `FADE_STOPS_BIT` and setting the `f16` width sign bit while keeping width magnitude,
/// normalized origin offset, and `fade[3]` clip radii intact).
///
/// Direct child shaders (`shader.wgsl`, `glyph_compact*.wgsl`) evaluate `clip_alpha_stops` only
/// against the single frame-wide `Globals::flags.zw` (`Renderer::fade_stops`), so a flattened
/// layer carrying a conflicting per-layer `Instance::layer_fade_stops()` curve must not retain
/// `FADE_STOPS_BIT` and silently sample an unrelated scroll area's curve.
#[inline]
fn downgrade_stop_edges_to_linear(mut fade: [u32; 4]) -> [u32; 4] {
    if (fade[2] & 0x8080_8080) == 0 {
        return fade;
    }
    for edge in 0..4 {
        let shift = edge * 8;
        if ((fade[2] >> shift) & FADE_STOPS_BIT) == 0 {
            continue;
        }
        fade[2] &= !(FADE_STOPS_BIT << shift);
        let w_shift = (edge % 2) * 16;
        let abs_h = ((fade[edge / 2] >> w_shift) & 0x7fff) as u16;
        if abs_h != 0 && abs_h <= 0x7bff {
            fade[edge / 2] |= 0x8000u32 << w_shift;
        }
    }
    fade
}

#[inline]
fn compose_clip_fade(
    outer_clip: [f32; 4],
    outer_fade: [u32; 4],
    inner_clip: [f32; 4],
    inner_fade: [u32; 4],
) -> ([f32; 4], [u32; 4]) {
    if clip_is_empty(outer_clip) || clip_is_empty(inner_clip) {
        return ([0.0; 4], [0; 4]);
    }
    if inner_clip == NO_CLIP && inner_fade == [0; 4] {
        return (outer_clip, outer_fade);
    }
    if outer_clip == NO_CLIP && outer_fade == [0; 4] {
        return (inner_clip, inner_fade);
    }
    let next_clip = [
        outer_clip[0].max(inner_clip[0]),
        outer_clip[1].max(inner_clip[1]),
        outer_clip[2].min(inner_clip[2]),
        outer_clip[3].min(inner_clip[3]),
    ];
    if clip_is_empty(next_clip) {
        return ([0.0; 4], [0; 4]);
    }
    if next_clip == outer_clip && inner_fade == [0; 4] {
        return (outer_clip, outer_fade);
    }
    if next_clip == inner_clip && outer_fade == [0; 4] {
        return (inner_clip, inner_fade);
    }
    let (next_clip, radii_word) =
        compose_clip_radii(outer_clip, outer_fade[3], inner_clip, inner_fade[3], next_clip);
    if clip_is_empty(next_clip) {
        return ([0.0; 4], [0; 4]);
    }

    let (mut widths, mut origins) = decode_fade(outer_clip, outer_fade);
    let (in_w, in_o) = decode_fade(inner_clip, inner_fade);
    for edge in 0..4 {
        let mut w = fade_extent(widths[edge]);
        if w > 0.0 && w.is_finite() {
            let d_out = if edge < 2 {
                next_clip[edge] - origins[edge]
            } else {
                origins[edge] - next_clip[edge]
            };
            if !d_out.is_finite() || d_out >= w {
                widths[edge] = 0.0;
                origins[edge] = next_clip[edge];
                w = 0.0;
            }
        }
        let o = fade_extent(in_w[edge]);
        if o <= 0.0 || !o.is_finite() {
            continue;
        }
        let d_in = if edge < 2 {
            next_clip[edge] - in_o[edge]
        } else {
            in_o[edge] - next_clip[edge]
        };
        if !d_in.is_finite() || d_in >= o {
            continue;
        }
        if w <= 0.0 || !w.is_finite() {
            widths[edge] = in_w[edge];
            origins[edge] = in_o[edge];
            continue;
        }
        let d_out = if edge < 2 {
            next_clip[edge] - origins[edge]
        } else {
            origins[edge] - next_clip[edge]
        };
        let (d_o, d_i) = (d_out.max(0.0), d_in.max(0.0));
        let (r_out, r_in) = (w - d_o, o - d_i);
        if r_out <= 0.0 {
            widths[edge] = in_w[edge];
            origins[edge] = in_o[edge];
        } else if r_in <= 0.0 || (d_i * w >= d_o * o && r_in <= r_out) {
            // Outer ramp is already at least as dark at the edge and reaches at least as far in.
        } else if d_i * w <= d_o * o && r_in >= r_out {
            widths[edge] = if same_fade_kind(widths[edge], in_w[edge]) {
                in_w[edge]
            } else {
                with_fade_tag(widths[edge], o)
            };
            origins[edge] = in_o[edge];
        } else {
            // Preserve the darker boundary progress and deeper opaque distance under the outer tag.
            let (eff_w, eff_r) = if r_in > r_out {
                ((r_in * (w / r_out)).min(FADE_MAX_PX), r_in)
            } else {
                ((r_out * (o / r_in)).min(FADE_MAX_PX), r_out)
            };
            let eff_d = (eff_w - eff_r).max(0.0);
            widths[edge] = with_fade_tag(widths[edge], eff_w);
            origins[edge] = if edge < 2 {
                next_clip[edge] - eff_d
            } else {
                next_clip[edge] + eff_d
            };
        }
    }

    let mut out_fade = if widths == [0.0; 4] {
        [0; 4]
    } else {
        pack_fade(widths, origins, next_clip)
    };
    out_fade[3] = radii_word;
    (next_clip, out_fade)
}

/// Flattens `Kind::Layer` / `Kind::LayerEnd` scopes from `instances` into `out` with identical
/// length (`out.len() == instances.len()`), and populates `scopes` with sorted `(begin, end)`
/// inclusive index pairs for every opened `Kind::Layer` (unclosed scopes terminate at
/// `instances.len() - 1`). Stray `Kind::LayerEnd` markers become inert rects without panicking.
///
/// Soft-fade words are kept intact because `CompactGlyphPlan` accepts faded glyphs and
/// `Uber::FlatCore`'s `rect_fast` / `glyph_compact_unfaded` pipelines enforce `clip` while
/// ignoring `fade`.
/// When a `Kind::Layer` carries a custom per-layer [`Instance::layer_fade_stops`] curve that
/// differs from `frame_fade_stops` (`Renderer::fade_stops`), its stop-tagged edges are downgraded
/// to linear ramps so direct child shaders do not silently read a mismatched frame-wide curve.
pub(crate) fn flatten_layers_into(
    instances: &[Instance],
    frame_fade_stops: [f32; 2],
    out: &mut Vec<Instance>,
    scopes: &mut Vec<(u32, u32)>,
) {
    out.clear();
    scopes.clear();
    if instances.is_empty() {
        return;
    }
    out.reserve(instances.len());
    let mut stack: Vec<FlatLayerScope> = Vec::with_capacity(8);
    for (idx, inst) in instances.iter().enumerate() {
        let idx_u32 = idx as u32;
        match inst.kind() {
            Some(Kind::Layer) => {
                let raw_opacity = sanitize_opacity(inst.fill[3]);
                let raw_sid = inst.spatial_id();
                let raw_fade = if inst
                    .layer_fade_stops()
                    .is_some_and(|stops| stops != frame_fade_stops)
                {
                    downgrade_stop_edges_to_linear(inst.fade)
                } else {
                    inst.fade
                };
                let scope = if let Some(&outer) = stack.last() {
                    let opacity = outer.opacity * raw_opacity;
                    let (clip, fade) = if opacity == 0.0 {
                        ([0.0; 4], [0; 4])
                    } else {
                        compose_clip_fade(outer.clip, outer.fade, inst.clip, raw_fade)
                    };
                    let spatial_id = if raw_sid != 0 { raw_sid } else { outer.spatial_id };
                    FlatLayerScope { begin: idx_u32, clip, fade, opacity, spatial_id }
                } else {
                    let (clip, fade) = if raw_opacity == 0.0 || clip_is_empty(inst.clip) {
                        ([0.0; 4], [0; 4])
                    } else {
                        (inst.clip, raw_fade)
                    };
                    FlatLayerScope {
                        begin: idx_u32,
                        clip,
                        fade,
                        opacity: raw_opacity,
                        spatial_id: raw_sid,
                    }
                };
                stack.push(scope);
                out.push(INERT_RECT);
            }
            Some(Kind::LayerEnd) => {
                if let Some(scope) = stack.pop() {
                    scopes.push((scope.begin, idx_u32));
                }
                out.push(INERT_RECT);
            }
            _ => {
                if let Some(&scope) = stack.last() {
                    let mut child = *inst;
                    if child.spatial_id() == 0 && scope.spatial_id != 0 {
                        child = child.with_spatial_id(scope.spatial_id);
                    }
                    if scope.opacity == 0.0 {
                        child.scale_opacity(0.0);
                        child.clip = [0.0; 4];
                        child.fade = [0; 4];
                    } else {
                        if scope.opacity < 1.0 {
                            child.scale_opacity(scope.opacity);
                        }
                        let (clip, fade) =
                            compose_clip_fade(scope.clip, scope.fade, child.clip, child.fade);
                        child.clip = clip;
                        child.fade = fade;
                    }
                    out.push(child);
                } else {
                    out.push(*inst);
                }
            }
        }
    }
    let last_idx = (instances.len() - 1) as u32;
    while let Some(scope) = stack.pop() {
        scopes.push((scope.begin, last_idx));
    }
    scopes.sort_unstable_by_key(|&(begin, _)| begin);
}

/// Reconciles raw-instance `dirty_spans` against flattening transitions and active `scopes`,
/// keeping `dirty_spans` sorted and disjoint before compact-aware flushing.
pub(crate) fn reconcile_dirty_spans(
    dirty_spans: &mut Vec<(Range<usize>, SpanImageScan)>,
    scopes: &[(u32, u32)],
    prev_scopes: &[(u32, u32)],
    was_flat: bool,
    flatten_active: bool,
    len: usize,
) -> FlatDirtyEffect {
    if flatten_active != was_flat || scopes != prev_scopes {
        dirty_spans.clear();
        if len > 0 {
            dirty_spans.push((0..len, SpanImageScan::Unknown));
        }
        return FlatDirtyEffect::Full;
    }
    if !flatten_active || dirty_spans.is_empty() || scopes.is_empty() || len == 0 {
        return FlatDirtyEffect::None;
    }
    // Invalidate raw `SpanImageScan` metadata on spans touching any flattened scope because
    // inherited `spatial_id` updates `params[1]` and can invalidate `KIND_IMAGE` tag scans.
    // Built locally (instead of `damaged::hazards::ScopeMaxEnd`) for `!partial-damage` builds.
    let mut touched_scope = false;
    let max_end: Option<rune_core::SmallVec<u32, 64>> =
        (dirty_spans.len() > 1 && scopes.len() > 8 && scopes.is_sorted_by_key(|&(b, _)| b))
            .then(|| {
                let (mut out, mut run) = (rune_core::SmallVec::with_capacity(scopes.len()), 0u32);
                for &(_, e) in scopes { run = run.max(e); out.push(run); }
                out
            });
    for (span, scan) in dirty_spans.iter_mut() {
        let overlaps = span.start < len && span.end > 0 && match max_end.as_deref() {
            Some(me) => { let p = scopes.partition_point(|&(b, _)| (b as usize) < span.end); p > 0 && (me[p - 1] as usize) >= span.start }
            None => scopes.iter().any(|&(b, e)| (b as usize) < span.end && (e as usize) >= span.start),
        };
        if overlaps {
            touched_scope = true;
            *scan = SpanImageScan::Unknown;
        }
    }
    let orig_len = dirty_spans.len();
    let spans_sorted = orig_len > 8 && scopes.len() > 1
        && dirty_spans.windows(2).all(|w| w[0].0.start <= w[1].0.start && w[0].0.end <= w[1].0.end);
    let mut earliest_header: Option<usize> = None;
    for &(b, e) in scopes {
        let begin = b as usize;
        if begin >= len {
            continue;
        }
        let orig = &dirty_spans[..orig_len];
        let hit = if spans_sorted {
            let p = orig.partition_point(|(r, _)| r.end <= begin); p < orig.len() && orig[p].0.start <= begin
        } else {
            orig.iter().any(|(r, _)| r.start <= begin && begin < r.end)
        };
        if hit {
            let end = (e as usize).saturating_add(1).min(len);
            if end > begin {
                dirty_spans.push((begin..end, SpanImageScan::Unknown));
                earliest_header = Some(earliest_header.map_or(begin, |prev| prev.min(begin)));
            }
        }
    }
    let Some(earliest) = earliest_header else {
        return if touched_scope { FlatDirtyEffect::InteriorTouched } else { FlatDirtyEffect::None };
    };
    dirty_spans.sort_unstable_by_key(|(r, _)| (r.start, r.end));
    let mut write = 0usize;
    for read in 0..dirty_spans.len() {
        let (span, scan) = dirty_spans[read].clone();
        if span.is_empty() {
            continue;
        }
        if write > 0 && span.start <= dirty_spans[write - 1].0.end {
            if span.end > dirty_spans[write - 1].0.end {
                dirty_spans[write - 1].0.end = span.end;
            }
            dirty_spans[write - 1].1 = SpanImageScan::Unknown;
        } else {
            dirty_spans[write] = (span, scan);
            write += 1;
        }
    }
    dirty_spans.truncate(write);
    FlatDirtyEffect::Expanded(earliest)
}

/// Updates `uploads`'s flattened instance cache and reconciles `dirty_spans`, compact-sync flags,
/// `diff`, and `shadow_prev_len` for `write_instances`.
#[allow(clippy::too_many_arguments)]
pub(super) fn sync_flattened_uploads(
    uploads: &mut super::Uploads,
    instances: &[Instance],
    frame_fade_stops: [f32; 2],
    was_flat: bool,
    flatten_active: bool,
    has_prev_compact: bool,
    compact_synced: bool,
    dirty_spans: &mut Vec<(Range<usize>, SpanImageScan)>,
    needs_compact_sync: &mut bool,
    compact_first_dirty: &mut usize,
    diff: &mut super::DiffOutcome,
    shadow_prev_len: &mut Option<usize>,
) {
    let fade_stops_changed = was_flat
        && flatten_active
        && uploads
            .srgb
            .is_none_or(|(_, _, prev)| prev != frame_fade_stops.map(f32::to_bits));
    let prev_scopes = std::mem::take(&mut uploads.flat_layer_scopes);
    if flatten_active {
        flatten_layers_into(
            instances,
            frame_fade_stops,
            &mut uploads.flat_layers,
            &mut uploads.flat_layer_scopes,
        );
    } else {
        uploads.flat_layers.clear();
    }
    uploads.flat_layers_active = flatten_active;
    match reconcile_dirty_spans(
        dirty_spans,
        &uploads.flat_layer_scopes,
        &prev_scopes,
        was_flat && !fade_stops_changed,
        flatten_active,
        instances.len(),
    ) {
        FlatDirtyEffect::None => {}
        FlatDirtyEffect::Full => {
            *needs_compact_sync = !instances.is_empty() || has_prev_compact || !compact_synced;
            *compact_first_dirty = 0;
            diff.rebatch = true;
            diff.invalidate_occlusion = true;
            diff.first_changed = None;
            diff.uploaded_spans = u64::from(!instances.is_empty());
            diff.uploaded_instances = instances.len() as u64;
            *shadow_prev_len = None;
        }
        FlatDirtyEffect::InteriorTouched => {
            diff.rebatch = true;
            diff.invalidate_occlusion = true;
            *shadow_prev_len = None;
        }
        FlatDirtyEffect::Expanded(earliest) => {
            *needs_compact_sync = true;
            *compact_first_dirty = (*compact_first_dirty).min(earliest);
            diff.rebatch = true;
            diff.invalidate_occlusion = true;
            diff.first_changed = diff.first_changed.map(|fc| fc.min(earliest));
            diff.uploaded_spans = dirty_spans.len() as u64;
            diff.uploaded_instances = dirty_spans.iter().map(|(r, _)| r.len() as u64).sum();
            *shadow_prev_len = None;
        }
    }
}

#[cfg(test)]
#[path = "flat_layers_tests.rs"]
mod tests;
