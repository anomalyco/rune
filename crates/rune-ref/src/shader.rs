//! Deliberately scalar transcription of shader.wgsl. No shared shader generator:
//! keeping the implementations independent catches changes to either lane.
use crate::{Atlas, Primitive};
use rune_libm::{cosf, floorf, powf, roundf, sinf, sqrtf};

mod sdf;
#[cfg(test)]
mod tests;

use sdf::{clamp, dash_cov, deco_line_cov, inset_radius, ramp, ring_arc, sd, sd_slanted, segment, shadow, triangle};

fn mix(a: f32, b: f32, t: f32) -> f32 {
    a * (1.0 - t) + b * t
}

/// A border over its own background, as CSS paints one (shader.wgsl `border_over`).
#[allow(clippy::too_many_arguments)]
fn border_over(fill: [f32; 4], edge: [f32; 4], d: f32, inner_d: f32, soft: f32, bw: f32, opacity: f32, shrink: bool) -> [f32; 4] {
    let cov = clamp(0.5 - d / (soft * 2.0));
    let ring = (cov - clamp(0.5 - inner_d / (soft * 2.0))).max(0.0);
    let hide = clamp(edge[3] / opacity.clamp(1e-6, 1.0));
    let pull = if shrink && hide > 0.999 { bw * 0.5 } else { 0.0 };
    let under = clamp(0.5 - (d + pull) / (soft * 2.0));
    std::array::from_fn(|c| edge[c] * ring + fill[c] * (under * (1.0 - hide * ring)))
}

/// How much of the pixel at `p` the box covers: the exact area at a square corner, the distance
/// estimate at a rounded one (shader.wgsl `box_cov`).
fn box_cov(p: [f32; 2], h: [f32; 2], radii: [f32; 4]) -> f32 {
    let r = if p[0] > 0.0 {
        if p[1] > 0.0 { radii[2] } else { radii[1] }
    } else if p[1] > 0.0 {
        radii[3]
    } else {
        radii[0]
    };
    if r == 0.0 {
        let e = |a: usize| clamp(h[a].min(p[a] + 0.5) - (-h[a]).max(p[a] - 0.5));
        return e(0) * e(1);
    }
    clamp(0.5 - sd(p, h, radii))
}

pub(crate) fn fragment(i: &Primitive, atlas: &Atlas, screen: [f32; 2]) -> [f32; 4] {
    let kind = i.params[1] as u32;
    // An effect slot (kind 12) holds a compositor's place in the stream and covers no pixels.
    if kind == 12 || i.rect[2] < 0.0 || i.rect[3] < 0.0 || i.params[2] < 0.0 {
        return [0.0; 4];
    }
    // A glyph's params[0] turns its quad clockwise about the rect centre. Undo the turn so
    // bounds and sampling run in the glyph's own frame; the clip stays on screen.
    let rotated = kind == 2 && i.params[0] != 0.0;
    let p = if rotated {
        let (s, c) = (sinf(i.params[0]), cosf(i.params[0]));
        let center = [i.rect[0] + i.rect[2] * 0.5, i.rect[1] + i.rect[3] * 0.5];
        let d = [screen[0] - center[0], screen[1] - center[1]];
        [center[0] + (c * d[0] + s * d[1]), center[1] + (c * d[1] - s * d[0])]
    } else {
        screen
    };
    let grow = match kind {
        1 => i.params[2] * 3.0 + 1.0,
        2 => 0.0,
        3 | 5 | 6 => 1.0,
        _ => 1.0 + i.params[2] * 2.0,
    };
    let mut lo = [i.rect[0] - grow, i.rect[1] - grow];
    let mut hi = [lo[0] + (i.rect[2] + 2.0 * grow), lo[1] + (i.rect[3] + 2.0 * grow)];
    // One band of a big shadow or border ring rasterizes only its window (`shader.wgsl` `base_vs`).
    if kind <= 1 && i.uv[2] < 0.0 {
        lo = [lo[0].max(i.rect[0] + i.uv[0]), lo[1].max(i.rect[1] + i.uv[1])];
        hi = [hi[0].min(i.rect[0] - i.uv[2]).max(lo[0]), hi[1].min(i.rect[1] + i.uv[3]).max(lo[1])];
    }
    // Rasterization bounds matter for glyphs, bands and very soft shadows. Pixel centers,
    // half-open right/bottom edges, matching the two axis-aligned GPU triangles.
    if p[0] < lo[0] || p[1] < lo[1] || p[0] >= hi[0] || p[1] >= hi[1] {
        return [0.0; 4];
    }
    let h = [i.rect[2] * 0.5, i.rect[3] * 0.5];
    let q = [p[0] - (i.rect[0] + h[0]), p[1] - (i.rect[1] + h[1])];
    let mut col = [0.0; 4];
    match kind {
        0 => {
            let slanted = i.uv[2] == 0.0 && i.uv[3] < 0.0;
            let d = if slanted { sd_slanted(q, h, i.radii, i.uv[0]) } else { sd(q, h, i.radii) };
            let soft = i.params[2].max(0.5);
            let bw = i.params[0];
            if bw > 0.0 {
                // Per-side widths (top, right, bottom, left) in `uv`; a band window has uv[2] < 0;
                // a slanted rect carries `[tan, 0, 0, -1]`.
                let w = i.uv;
                let sides = !slanted && w[2] >= 0.0 && w != [0.0; 4];
                let inner_d = if sides {
                    let ih = [(h[0] - (w[1] + w[3]) * 0.5).max(0.0), (h[1] - (w[0] + w[2]) * 0.5).max(0.0)];
                    let at = [q[0] - (w[3] - w[1]) * 0.5, q[1] - (w[0] - w[2]) * 0.5];
                    let cut = [w[0].max(w[3]), w[0].max(w[1]), w[2].max(w[1]), w[2].max(w[3])];
                    sd(at, ih, std::array::from_fn(|n| inset_radius(i.radii[n], cut[n])))
                } else {
                    d + bw
                };
                col = border_over(i.fill, i.border, d, inner_d, soft, bw, i.params[3], !sides && (slanted || i.radii != [0.0; 4]));
            } else {
                col = i.fill.map(|c| c * clamp(0.5 - d / (soft * 2.0)));
            }
        }
        1 => {
            let m = h[0].min(h[1]);
            let has_hole = i.uv[2] > 0.0 && i.uv[3] > 0.0;
            let raw = if has_hole { [i.radii[0]; 4] } else { i.radii };
            let mut cov = shadow(q, h, i.params[2].max(0.01), raw.map(|r| r.abs().min(m)));
            if has_hole {
                let hole = [i.uv[2] * 0.5, i.uv[3] * 0.5];
                let at = [p[0] - (i.rect[0] + i.uv[0] + hole[0]), p[1] - (i.rect[1] + i.uv[1] + hole[1])];
                cov *= clamp(0.5 + sd(at, hole, [i.radii[3]; 4]));
            }
            col = i.fill.map(|c| c * cov);
        }
        2 => {
            let max_w = atlas.width.min(i32::MAX as u32) as f32;
            let max_h = atlas.height.min(i32::MAX as u32) as f32;
            let cov = if i.uv[2] > 0.0 || rotated {
                let span = if i.uv[2] > 0.0 { [i.uv[2], i.uv[3]] } else { [i.rect[2], i.rect[3]] };
                let px = (p[0] - i.rect[0]) * span[0] / i.rect[2] - 0.5;
                let py = (p[1] - i.rect[1]) * span[1] / i.rect[3] - 0.5;
                let (bx, by) = (floorf(px), floorf(py));
                let (gx, gy) = (i.uv[0] + bx, i.uv[1] + by);
                if gx >= -1.0 && gy >= -1.0 && gx < max_w && gy < max_h {
                    let (x, y) = (gx as i32, gy as i32);
                    let (fx, fy) = (px - bx, py - by);
                    mix(
                        mix(atlas.load(x, y), atlas.load(x + 1, y), fx),
                        mix(atlas.load(x, y + 1), atlas.load(x + 1, y + 1), fx),
                        fy,
                    )
                } else {
                    0.0
                }
            } else {
                let gx = i.uv[0] + floorf(p[0] - i.rect[0]);
                let gy = i.uv[1] + floorf(p[1] - i.rect[1]);
                if gx >= 0.0 && gy >= 0.0 && gx < max_w && gy < max_h {
                    atlas.load(gx as i32, gy as i32)
                } else {
                    0.0
                }
            };
            col = i.fill.map(|c| c * powf(cov, i.params[3]));
        }
        3 => {
            let cov = box_cov(q, h, i.radii);
            let spread = i.params[0];
            let ih = h.map(|v| (v - spread).max(0.0));
            let q = [q[0] - i.uv[0], q[1] - i.uv[1]];
            let lit = if i.params[2] < 0.3 {
                box_cov(q, ih, i.radii.map(|r| inset_radius(r, spread)))
            } else {
                let m = ih[0].min(ih[1]);
                shadow(
                    q,
                    ih,
                    i.params[2],
                    i.radii.map(|r| (r.abs() - spread).min(m).max(0.0)),
                )
            };
            col = i.fill.map(|c| c * cov * (1.0 - clamp(lit)));
        }
        4 => {
            let d = sd(q, h, i.radii);
            let soft = i.params[2].max(0.5);
            let bw = i.params[0];
            let t = clamp((p[1] - i.rect[1]) / i.rect[3].max(1.0));
            col = if bw > 0.0 {
                let edge = std::array::from_fn(|c| mix(i.border[c], i.uv[c], t));
                border_over(i.fill, edge, d, d + bw, soft, bw, i.params[3], i.radii != [0.0; 4])
            } else {
                let cov = clamp(0.5 - d / (soft * 2.0));
                std::array::from_fn(|c| mix(i.fill[c], i.uv[c], t) * cov)
            };
        }
        5 => {
            let cov = segment(
                screen,
                [i.radii[0], i.radii[1]],
                [i.radii[2], i.radii[3]],
                i.params[0],
                i.params[2] > 0.5,
            );
            col = i.fill.map(|c| c * cov);
        }
        6 => {
            let cov = triangle(
                screen,
                [i.radii[0], i.radii[1]],
                [i.radii[2], i.radii[3]],
                [i.uv[0], i.uv[1]],
                (i.params[0] + 0.5) as u32,
            );
            col = i.fill.map(|c| c * cov);
        }
        10 => {
            let local = [p[0] - i.rect[0], p[1] - i.rect[1]];
            if i.uv[3] > 0.5 {
                let cov = deco_line_cov(local, [i.rect[2], i.rect[3]], i.params[0], i.uv);
                col = i.fill.map(|c| c * cov);
            } else {
                let d = sd(q, h, i.radii);
                let soft = i.params[2].max(0.5);
                let ring = clamp(0.5 - d / (soft * 2.0)) - clamp(0.5 - (d + i.params[0]) / (soft * 2.0));
                let t = clamp((p[1] - i.rect[1]) / i.rect[3].max(1.0));
                let (s, total) = ring_arc(local, [i.rect[2], i.rect[3]], i.radii, i.params[0]);
                let cov = ring * dash_cov(s, total, [i.uv[0], i.uv[1], i.uv[2]]);
                col = std::array::from_fn(|c| mix(i.fill[c], i.border[c], t) * cov);
            }
        }
        11 => {
            let d = if i.uv[2] == 0.0 && i.uv[3] != 0.0 {
                sd_slanted(q, h, i.radii, i.uv[3])
            } else {
                sd(q, h, i.radii)
            };
            let soft = i.params[2].max(0.5);
            let cov = clamp(0.5 - d / (soft * 2.0));
            let t0_raw = i.params[0];
            let t1_raw = i.params[3];
            let lower_open = t0_raw >= 1.5;
            let upper_open = t1_raw >= 1.5;
            let t0 = if lower_open { t0_raw - 2.0 } else { t0_raw };
            let t1 = if upper_open { t1_raw - 2.0 } else { t1_raw };
            let t = if i.uv[2] > 0.0 {
                if i.uv[3] <= 0.0 {
                    return [0.0; 4];
                }
                let dx = (p[0] - i.rect[0] - i.uv[0]) / i.uv[2];
                let dy = (p[1] - i.rect[1] - i.uv[1]) / i.uv[3];
                sqrtf(dx * dx + dy * dy)
            } else {
                0.5 + (q[0] * i.uv[0] + q[1] * i.uv[1])
            };
            if !((lower_open && t < t0) || (upper_open && t >= t1)) {
                let u = if t1 <= t0 + 1e-6 {
                    if t >= t0 { 1.0 } else { 0.0 }
                } else {
                    clamp((t - t0) / (t1 - t0))
                };
                col = std::array::from_fn(|c| mix(i.fill[c], i.border[c], u) * cov);
            }
        }
        _ => panic!("unsupported primitive kind"),
    }
    let clip = clip_coverage(i, screen);
    col.map(|c| c * clip)
}

pub(crate) fn layer_clip_coverage(i: &Primitive, screen: [f32; 2]) -> f32 {
    clip_coverage(i, screen) * if i.params[3] != 1.0 { hole_alpha(screen, i.radii) } else { 1.0 }
}

/// A layer's round hole (`El::cutout_circle`): centre `h[0..2]`, clear within `h[2]`, whole from
/// `h[3]`, linear between and at least a pixel wide; none when `h[3]` is zero.
fn hole_alpha(p: [f32; 2], h: [f32; 4]) -> f32 {
    if h[3] <= 0.0 { return 1.0; }
    let (dx, dy) = (p[0] - h[0], p[1] - h[1]);
    clamp((sqrtf(dx * dx + dy * dy) - (h[2] + h[3]) * 0.5) / (h[3] - h[2]).max(1.0) + 0.5)
}

/// Matches `instance.rs::pack_clip_radii` so CPU clipping sees the same packed quantization
/// (`0.5` px / `2.0` px mixed steps, clamped to half the shorter clip side) as `clip.wgsl`.
/// `NaN` corner radii and clips with non-positive or `NaN` extents clamp to `0.0`.
pub(crate) fn pack_clip_radii(clip: [f32; 4], radii: [f32; 4]) -> u32 {
    const UNIFORM_MAX: f32 = f32::from_bits(0x5fff_ffff);
    let w = (clip[2] - clip[0]).max(0.0);
    let h = (clip[3] - clip[1]).max(0.0);
    let half = (w.min(h) * 0.5).min(UNIFORM_MAX);
    let clamped = radii.map(|radius| {
        // Guard NaN before `.min(half)`: IEEE 754 `f32::min` returns the non-NaN operand (`half`).
        let r = if radius.is_nan() { 0.0 } else { radius.abs().min(half) };
        if r == 0.0 { 0.0 } else if radius < 0.0 { -r } else { r }
    });
    if clamped[0] == clamped[1] && clamped[1] == clamped[2] && clamped[2] == clamped[3] {
        return if clamped[0] == 0.0 { 0 } else { clamped[0].to_bits() };
    }
    let continuous = clamped.iter().any(|&r| r < 0.0);
    let max_r = clamped.iter().fold(0.0f32, |m, r| m.max(r.abs()));
    let coarse = max_r > 63.5;
    let inv_step = if coarse { 0.5 } else { 2.0 };
    let mut bits = 0x6000_0000u32
        | if continuous { 0x8000_0000 } else { 0 }
        | if coarse { 0x1000_0000 } else { 0 };
    for (idx, r) in clamped.into_iter().enumerate() {
        let q = roundf(r.abs() * inv_step).clamp(0.0, 127.0) as u32;
        bits |= q << (idx * 7);
    }
    bits
}

fn unpack_clip_radii(w: u32) -> [f32; 4] {
    if w == 0 {
        return [0.0; 4];
    }
    if (w & 0x6000_0000) != 0x6000_0000 {
        return [f32::from_bits(w); 4];
    }
    let step = if (w & 0x1000_0000) != 0 { 2.0 } else { 0.5 };
    let sign = if (w & 0x8000_0000) != 0 { -1.0 } else { 1.0 };
    std::array::from_fn(|idx| {
        let q = (w >> (idx * 7)) & 0x7f;
        if q == 0 { 0.0 } else { q as f32 * step * sign }
    })
}

fn clip_coverage(i: &Primitive, screen: [f32; 2]) -> f32 {
    let origin = i.fade_origin.unwrap_or(i.clip);
    let p = screen;
    let hard = [p[0] - i.clip[0], p[1] - i.clip[1], i.clip[2] - p[0], i.clip[3] - p[1]];
    let mut alpha: f32 = (0..4).map(|edge| {
        let width = rune_paint::f16_bits_to_f32(rune_paint::f32_to_f16_bits(
            i.fade[edge].clamp(-65504.0, 65504.0),
        ));
        let distance = if edge < 2 { i.clip[edge] - origin[edge] } else { origin[edge] - i.clip[edge] };
        let w = i.fade[edge].abs();
        let offset = if w > 0.0 { (distance / w).clamp(0.0, 1.0) } else { 0.0 };
        let offset = floorf(offset * 255.0 + 0.5) / 255.0;
        if offset >= 1.0 { ramp(hard[edge], 0.0) }
        else if offset > 0.0 { ramp(hard[edge], 0.0).min(ramp(hard[edge] + offset * width.abs(), width)) }
        else { ramp(hard[edge], width) }
    }).product();
    let radii = if i.params[1] == 8.0 && !matches!(i.params[3], 3.0 | 5.0) { i.clip_radii.unwrap_or(i.border) } else { i.clip_radii.unwrap_or([0.0; 4]) };
    let packed = pack_clip_radii(i.clip, radii);
    if packed != 0 {
        let half = [(i.clip[2] - i.clip[0]) * 0.5, (i.clip[3] - i.clip[1]) * 0.5];
        let q = [p[0] - i.clip[0] - half[0], p[1] - i.clip[1] - half[1]];
        alpha *= clamp(0.5 - sd(q, half, unpack_clip_radii(packed)));
    }
    alpha
}
