//! CPU implementations of shutter motion blur, progressive scroll-fade edge blur, layer mip-chain
//! sampling, `LayerFilter::Sharp`, and caller-supplied runtime/element shader & clip-mask passes.

#![forbid(unsafe_code)]

use rune_core::BlendMode;
use rune_paint::{
    ElementShaderDraw, LayerFilter, LayerMotionBlurDraw, LayerScrollFadeBlurDraw,
    MAX_MOTION_BLUR_TAPS, MIN_MOTION_BLUR_PX, PaintShader, ShaderImage, layer_mip_level_count,
};

use super::blend::{decode_bgra_linear, encode_bgra_linear, skia_blend_premul_f32};

/// Per-instance [`BlendMode`] override for single draws under [`crate::Scene::software_effects`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InstanceBlendDraw {
    /// Index of the non-scope instance in the root `Scene::instances` slice.
    pub instance: u32,
    /// Composite blend mode applied when drawing that single instance.
    pub mode: BlendMode,
}

/// Per-layer alpha coverage clip mask (e.g. from [`crate::rasterize_path_mask`]) attached to a
/// `Kind::Layer` instance index under [`crate::Scene::software_effects`].
#[derive(Clone, Copy, Debug)]
pub struct LayerClipMaskDraw<'a> {
    /// Index of the `Kind::Layer` marker in the root `Scene::instances` slice.
    pub layer_instance: u32,
    /// Top-left window device-pixel origin of `mask`.
    pub origin: [i32; 2],
    /// Mask width in device pixels.
    pub width: u32,
    /// Mask height in device pixels.
    pub height: u32,
    /// Tightly packed 8-bit alpha coverage (`width * height` bytes).
    pub mask: &'a [u8],
    /// When `true`, keeps `1 - coverage` (and `1.0` outside the mask rectangle) for inverse clips.
    pub inverse: bool,
    /// Caller-supplied content hash used by [`crate::CpuPainter`] for frame-to-frame invalidation.
    pub state_hash: u64,
}

/// Per-layer [`PaintShader`] pass attached to a `Kind::Layer` instance index under
/// [`crate::Scene::software_effects`].
#[derive(Clone, Copy)]
pub struct LayerPaintShaderDraw<'a> {
    /// Index of the `Kind::Layer` marker in the root `Scene::instances` slice.
    pub layer_instance: u32,
    /// Shader evaluated in window device-pixel coordinates.
    pub shader: &'a PaintShader,
    /// Image slots referenced by `PaintShader::Image`.
    pub images: &'a [ShaderImage<'a>],
    /// Blend mode combining the shader output (source) with the prerendered layer (destination).
    /// Use [`BlendMode::SrcIn`] to paint the shader inside the layer's alpha, or [`BlendMode::Src`]
    /// to replace the layer's pixels.
    pub blend: BlendMode,
    /// Caller-supplied content hash used by [`crate::CpuPainter`] for frame-to-frame invalidation.
    pub state_hash: u64,
}

/// Context handed to a [`CpuShaderEval`] callback for a custom `El::shader` / runtime-shader layer.
///
/// `rune-cpu-boot` stays zero-dependency and does not embed a WGSL/SkSL/AGSL compiler or VM;
/// callers that need custom runtime shaders on GPU-less hosts attach a [`CpuShaderEval`] via
/// [`crate::Scene::cpu_shader_eval`] (or run the GPU backend on a software Vulkan driver such as
/// Lavapipe).
pub struct CpuShaderSite<'a> {
    /// Index of the `Kind::Layer` marker in the root `Scene::instances` slice.
    pub layer_instance: u32,
    /// Matching [`ElementShaderDraw`] descriptor when supplied via [`crate::Scene::layer_shaders`].
    pub draw: Option<&'a ElementShaderDraw>,
    /// Window device-pixel origin `[x, y]` of the offscreen layer buffer.
    pub origin: [f32; 2],
    /// Buffer width in device pixels.
    pub width: u32,
    /// Buffer height in device pixels.
    pub height: u32,
    /// Whether `src_bgra` and the output buffer are sRGB-blended (`true`) or `Bgra8UnormSrgb`
    /// linear-blended (`false`).
    pub srgb_blend: bool,
    /// Tightly packed premultiplied `BGRA8` snapshot of the unshaded layer (`width * height * 4`).
    pub src_bgra: &'a [u8],
}

impl CpuShaderSite<'_> {
    /// Bilinearly samples `src_bgra` at buffer-local pixel coordinate `p` (transparent outside),
    /// returning premultiplied `RGBA` in the scene's blend space.
    pub fn sample_px(&self, p: [f32; 2]) -> [f32; 4] {
        sample_bgra_bilinear(self.src_bgra, self.width, self.height, p, !self.srgb_blend, false)
    }

    /// Bilinearly samples `src_bgra` at normalized element UV `uv` (matching `rune_sample`).
    pub fn sample_uv(&self, uv: [f32; 2]) -> [f32; 4] {
        let (el_x, el_y, el_w, el_h) = match self.draw {
            Some(d) => (d.element_rect[0], d.element_rect[1], d.element_rect[2], d.element_rect[3]),
            None => (self.origin[0], self.origin[1], self.width as f32, self.height as f32),
        };
        let px = el_x + uv[0] * el_w - self.origin[0];
        let py = el_y + uv[1] * el_h - self.origin[1];
        if px < 0.0 || py < 0.0 || px > self.width as f32 || py > self.height as f32 {
            return [0.0; 4];
        }
        self.sample_px([px, py])
    }
}

/// Thread-safe CPU evaluator for `El::shader` / runtime-shader layers (`LAYER_SHADER_PARAM`).
///
/// Receives the unshaded layer snapshot in [`CpuShaderSite`] and writes tightly packed
/// premultiplied `BGRA8` pixels into `out_bgra` (pre-filled with a copy of `src_bgra`).
pub type CpuShaderEval<'a> = dyn Fn(&CpuShaderSite<'_>, &mut [u8]) + Sync + 'a;

#[inline]
pub(super) fn sample_rgba_decal(buf: &[[f32; 4]], w: u32, h: u32, p: [f32; 2]) -> [f32; 4] {
    let lx = p[0] - 0.5;
    let ly = p[1] - 0.5;
    if !lx.is_finite() || !ly.is_finite() {
        return [0.0; 4];
    }
    let bx = lx.floor();
    let by = ly.floor();
    let (fx, fy) = (lx - bx, ly - by);
    let (x0, y0) = (bx as i32, by as i32);
    let (x1, y1) = (x0.saturating_add(1), y0.saturating_add(1));
    let at = |ix: i32, iy: i32| -> [f32; 4] {
        if ix < 0 || iy < 0 || ix >= w as i32 || iy >= h as i32 {
            [0.0; 4]
        } else {
            buf[iy as usize * w as usize + ix as usize]
        }
    };
    let (c00, c10, c01, c11) = (at(x0, y0), at(x1, y0), at(x0, y1), at(x1, y1));
    std::array::from_fn(|k| {
        let top = c00[k] + (c10[k] - c00[k]) * fx;
        let bot = c01[k] + (c11[k] - c01[k]) * fx;
        top + (bot - top) * fy
    })
}

#[inline]
fn sample_rgba_clamped(buf: &[[f32; 4]], w: u32, h: u32, p: [f32; 2], vb: [f32; 4]) -> [f32; 4] {
    let cx = p[0].clamp(vb[0], vb[2]);
    let cy = p[1].clamp(vb[1], vb[3]);
    let lx = cx - 0.5;
    let ly = cy - 0.5;
    let bx = lx.floor();
    let by = ly.floor();
    let (fx, fy) = (lx - bx, ly - by);
    let (mx, my) = (w.saturating_sub(1) as i32, h.saturating_sub(1) as i32);
    let x0 = (bx as i32).clamp(0, mx) as usize;
    let y0 = (by as i32).clamp(0, my) as usize;
    let x1 = (bx as i32).saturating_add(1).clamp(0, mx) as usize;
    let y1 = (by as i32).saturating_add(1).clamp(0, my) as usize;
    let stride = w as usize;
    let (c00, c10, c01, c11) = (
        buf[y0 * stride + x0],
        buf[y0 * stride + x1],
        buf[y1 * stride + x0],
        buf[y1 * stride + x1],
    );
    std::array::from_fn(|k| {
        let top = c00[k] + (c10[k] - c00[k]) * fx;
        let bot = c01[k] + (c11[k] - c01[k]) * fx;
        top + (bot - top) * fy
    })
}

/// Applies shutter motion blur matching `rune-render-fx/src/layers/motion_blur/wgsl.rs`.
pub(super) fn apply_motion_blur_f32(
    buf: &mut Vec<[f32; 4]>,
    w: u32,
    h: u32,
    origin: [f32; 2],
    mb: &LayerMotionBlurDraw,
) {
    let count_px = w as usize * h as usize;
    if count_px == 0 || buf.len() < count_px {
        return;
    }
    let mut out = vec![[0.0f32; 4]; count_px];
    for y in 0..h {
        let ly = y as f32 + 0.5;
        let sy = origin[1] + ly;
        let row = y as usize * w as usize;
        for x in 0..w {
            let lx = x as f32 + 0.5;
            let sx = origin[0] + lx;
            let v = mb.velocity_at([sx, sy]);
            let len = v[0].hypot(v[1]);
            if len < MIN_MOTION_BLUR_PX {
                out[row + x as usize] = buf[row + x as usize];
                continue;
            }
            let taps = (len.ceil() as u32).clamp(3, MAX_MOTION_BLUR_TAPS);
            let inv_n = 1.0 / taps as f32;
            let mut acc = [0.0f32; 4];
            let mut wsum = 0.0f32;
            for k in 0..taps {
                let t = (k as f32 + 0.5) * inv_n - 0.5;
                let s = sample_rgba_decal(buf, w, h, [lx - t * v[0], ly - t * v[1]]);
                let wt = if mb.smooth_shutter {
                    0.5 * (1.0 + (std::f32::consts::TAU * t).cos())
                } else {
                    1.0
                };
                for ch in 0..4 {
                    acc[ch] += s[ch] * wt;
                }
                wsum += wt;
            }
            let inv_w = 1.0 / wsum.max(1e-4);
            out[row + x as usize] = acc.map(|c| c * inv_w);
        }
    }
    *buf = out;
}

/// 1D paired-bilinear progressive Gaussian matching `scroll_fade_blur/wgsl.rs`.
fn progressive_gaussian_1d(
    buf: &[[f32; 4]],
    w: u32,
    h: u32,
    p: [f32; 2],
    axis: [f32; 2],
    sigma: f32,
    vb: [f32; 4],
) -> [f32; 4] {
    if sigma <= 0.05 {
        return sample_rgba_clamped(buf, w, h, p, vb);
    }
    let radius = (3.0 * sigma).ceil();
    let step = (radius / 96.0).max(1.0);
    let inv_2s2 = 0.5 / (sigma * sigma);
    let mut acc = sample_rgba_clamped(buf, w, h, p, vb);
    let mut wsum = 1.0f32;
    for k in 0..48u32 {
        let o0 = (k as f32 * 2.0 + 1.0) * step;
        if o0 > radius {
            break;
        }
        let w0 = (-(o0 * o0) * inv_2s2).exp();
        let o1 = o0 + step;
        let w1 = if o1 <= radius { (-(o1 * o1) * inv_2s2).exp() } else { 0.0 };
        let wt = w0 + w1;
        let off = o0 + step * (w1 / wt.max(1e-8));
        let dx = axis[0] * off;
        let dy = axis[1] * off;
        let a = sample_rgba_clamped(buf, w, h, [p[0] + dx, p[1] + dy], vb);
        let b = sample_rgba_clamped(buf, w, h, [p[0] - dx, p[1] - dy], vb);
        for ch in 0..4 {
            acc[ch] += (a[ch] + b[ch]) * wt;
        }
        wsum += 2.0 * wt;
    }
    let inv = 1.0 / wsum;
    acc.map(|c| c * inv)
}

/// Applies progressive separable scroll-fade edge blur matching `scroll_fade_blur::{compute_strip_layout, wgsl}`.
pub(super) fn apply_scroll_fade_blur_f32(
    buf: &mut Vec<[f32; 4]>,
    w: u32,
    h: u32,
    origin: [f32; 2],
    sfb: &LayerScrollFadeBlurDraw,
) {
    if w == 0 || h == 0 || buf.len() < w as usize * h as usize {
        return;
    }
    let [cx0, cy0, cx1, cy1] = sfb.clip_rect;
    if !sfb.clip_rect.iter().all(|v| v.is_finite()) || !(cx1 > cx0 && cy1 > cy0) {
        return;
    }
    let (vx0, vy0, vx1, vy1) = (cx0.floor(), cy0.floor(), cx1.ceil(), cy1.ceil());
    let active = sfb.edges.map(|e| e.is_active());
    if !active.iter().any(|&a| a) {
        return;
    }
    let mid_y = (cy0 + (cy1 - cy0) * 0.5).round().clamp(vy0, vy1);
    let mid_x = (cx0 + (cx1 - cx0) * 0.5).round().clamp(vx0, vx1);
    let split_top = if active[1] {
        let inner = (cy0 + sfb.edges[1].strip_width_px).ceil();
        (if active[3] { inner.min(mid_y) } else { inner.min(vy1) }).max(vy0)
    } else {
        vy0
    };
    let split_bot = if active[3] {
        (cy1 - sfb.edges[3].strip_width_px).floor().max(split_top).min(vy1)
    } else {
        vy1
    };
    let has_mid_y = split_bot > split_top;
    let split_left = if active[0] && has_mid_y {
        let inner = (cx0 + sfb.edges[0].strip_width_px).ceil();
        (if active[2] { inner.min(mid_x) } else { inner.min(vx1) }).max(vx0)
    } else {
        vx0
    };
    let split_right = if active[2] && has_mid_y {
        (cx1 - sfb.edges[2].strip_width_px).floor().max(split_left).min(vx1)
    } else {
        vx1
    };

    let lo_x = (cx0 - origin[0] + 0.5).clamp(0.5, (w as f32 - 0.5).max(0.5));
    let lo_y = (cy0 - origin[1] + 0.5).clamp(0.5, (h as f32 - 0.5).max(0.5));
    let hi_x = (cx1 - origin[0] - 0.5).min(w as f32 - 0.5).max(lo_x);
    let hi_y = (cy1 - origin[1] - 0.5).min(h as f32 - 0.5).max(lo_y);
    let vb = [lo_x, lo_y, hi_x, hi_y];

    let specs: [(usize, bool, [f32; 4], [f32; 2], [f32; 2]); 4] = [
        (1, active[1] && split_top > vy0, [vx0, vy0, vx1, split_top], [0.0, 1.0], [1.0, 0.0]),
        (3, active[3] && vy1 > split_bot, [vx0, split_bot, vx1, vy1], [0.0, 1.0], [1.0, 0.0]),
        (0, active[0] && split_left > vx0 && has_mid_y, [vx0, split_top, split_left, split_bot], [1.0, 0.0], [0.0, 1.0]),
        (2, active[2] && vx1 > split_right && has_mid_y, [split_right, split_top, vx1, split_bot], [1.0, 0.0], [0.0, 1.0]),
    ];

    let src = buf.clone();
    let mut tmp = src.clone();
    for (edge, on, vis, fade_axis, cross_axis) in specs {
        if !on {
            continue;
        }
        let x0 = (vis[0] - origin[0]).floor().clamp(0.0, w as f32) as u32;
        let y0 = (vis[1] - origin[1]).floor().clamp(0.0, h as f32) as u32;
        let x1 = (vis[2] - origin[0]).ceil().clamp(0.0, w as f32) as u32;
        let y1 = (vis[3] - origin[1]).ceil().clamp(0.0, h as f32) as u32;
        if x1 <= x0 || y1 <= y0 {
            continue;
        }
        // Pass 1: fade-axis blur from `src` into `tmp` (with cross-axis pad for left/right strips).
        let (ty0, ty1) = if edge == 0 || edge == 2 {
            let pad = (3.0 * sfb.edges[edge].sigma_edge_px).ceil() as u32;
            (y0.saturating_sub(pad), (y1 + pad).min(h))
        } else {
            (y0, y1)
        };
        for y in ty0..ty1 {
            let ly = y as f32 + 0.5;
            let row = y as usize * w as usize;
            for x in x0..x1 {
                let lx = x as f32 + 0.5;
                let sigma = sfb.eval_sigma(edge, [origin[0] + lx, origin[1] + ly]);
                tmp[row + x as usize] = progressive_gaussian_1d(&src, w, h, [lx, ly], fade_axis, sigma, vb);
            }
        }
        // Pass 2: cross-axis blur from `tmp` into `buf`.
        for y in y0..y1 {
            let ly = y as f32 + 0.5;
            let row = y as usize * w as usize;
            for x in x0..x1 {
                let lx = x as f32 + 0.5;
                let sigma = sfb.eval_sigma(edge, [origin[0] + lx, origin[1] + ly]);
                buf[row + x as usize] = progressive_gaussian_1d(&tmp, w, h, [lx, ly], cross_axis, sigma, vb);
            }
        }
    }
}

/// Applies a [`LayerPaintShaderDraw`] onto `buf` (premultiplied RGBA in the scene's blend space).
pub(super) fn apply_paint_shader_f32(
    buf: &mut [[f32; 4]],
    w: u32,
    h: u32,
    origin: [f32; 2],
    srgb: bool,
    ps: &LayerPaintShaderDraw<'_>,
) {
    let Some(bytes) = (w as usize).checked_mul(h as usize).and_then(|n| n.checked_mul(4)) else {
        return;
    };
    let mut shaded = vec![0u8; bytes];
    ps.shader.rasterize_rgba_premul(w, h, origin, ps.images, srgb, &mut shaded);
    let inv = 1.0 / 255.0;
    for (d, s) in buf.iter_mut().zip(shaded.as_chunks::<4>().0.iter()) {
        let src = [s[0] as f32 * inv, s[1] as f32 * inv, s[2] as f32 * inv, s[3] as f32 * inv];
        *d = skia_blend_premul_f32(ps.blend, src, *d).map(|v| if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.0 });
    }
}

/// Applies a [`LayerClipMaskDraw`] to `buf` (premultiplied RGBA in the scene's blend space).
pub(super) fn apply_clip_mask_f32(
    buf: &mut [[f32; 4]],
    w: u32,
    h: u32,
    origin: [f32; 2],
    cm: &LayerClipMaskDraw<'_>,
) {
    let Some(need) = (cm.width as usize).checked_mul(cm.height as usize) else { return };
    if cm.mask.len() < need {
        return;
    }
    let ox = origin[0].round() as i32;
    let oy = origin[1].round() as i32;
    let inv = 1.0 / 255.0;
    for y in 0..h {
        let my = oy.saturating_add(y as i32).saturating_sub(cm.origin[1]);
        let in_y = my >= 0 && (my as u32) < cm.height;
        let row = y as usize * w as usize;
        for x in 0..w {
            let mx = ox.saturating_add(x as i32).saturating_sub(cm.origin[0]);
            let raw = if in_y && mx >= 0 && (mx as u32) < cm.width {
                cm.mask[my as usize * cm.width as usize + mx as usize] as f32 * inv
            } else {
                0.0
            };
            let cov = if cm.inverse { 1.0 - raw } else { raw };
            if cov < 1.0 {
                let slot = &mut buf[row + x as usize];
                *slot = if cov <= 0.0 { [0.0; 4] } else { slot.map(|v| v * cov) };
            }
        }
    }
}

/// One downsampled mip level (`level >= 1`) of a prerendered offscreen `BGRA8` layer.
pub(crate) struct MipLevel {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) px: Vec<u8>,
}

/// Builds mip levels `1..layer_mip_level_count(w, h)` via 2×2 box filtering in the active blend
/// space (`linear == true` decodes/encodes `Bgra8UnormSrgb`).
pub(crate) fn build_mip_chain(base: &[u8], w: u32, h: u32, linear: bool) -> Vec<MipLevel> {
    let levels = layer_mip_level_count(w, h);
    if levels <= 1 || base.len() < (w as usize) * (h as usize) * 4 {
        return Vec::new();
    }
    let mut out = Vec::with_capacity((levels - 1) as usize);
    let (mut pw, mut ph) = (w, h);
    for _ in 1..levels {
        let nw = (pw / 2).max(1);
        let nh = (ph / 2).max(1);
        let prev: &[u8] = out.last().map_or(base, |m: &MipLevel| m.px.as_slice());
        let mut next = vec![0u8; nw as usize * nh as usize * 4];
        for y in 0..nh {
            let sy0 = (y * 2).min(ph - 1);
            let sy1 = (y * 2 + 1).min(ph - 1);
            for x in 0..nw {
                let sx0 = (x * 2).min(pw - 1);
                let sx1 = (x * 2 + 1).min(pw - 1);
                let mut acc = [0.0f32; 4];
                for (sx, sy) in [(sx0, sy0), (sx1, sy0), (sx0, sy1), (sx1, sy1)] {
                    let c = load_bgra_texel(prev, pw, ph, sx as i32, sy as i32, linear);
                    for k in 0..4 {
                        acc[k] += c[k] * 0.25;
                    }
                }
                let at = (y as usize * nw as usize + x as usize) * 4;
                let bytes = if linear {
                    encode_bgra_linear(acc)
                } else {
                    let q = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
                    [q(acc[2]), q(acc[1]), q(acc[0]), q(acc[3])]
                };
                next[at..at + 4].copy_from_slice(&bytes);
            }
        }
        out.push(MipLevel { width: nw, height: nh, px: next });
        (pw, ph) = (nw, nh);
    }
    out
}

#[inline]
pub(crate) fn load_bgra_texel(px: &[u8], w: u32, h: u32, x: i32, y: i32, linear: bool) -> [f32; 4] {
    if x < 0 || y < 0 || x >= w as i32 || y >= h as i32 {
        return [0.0; 4];
    }
    let at = (y as usize * w as usize + x as usize) * 4;
    let p = [px[at], px[at + 1], px[at + 2], px[at + 3]];
    if linear {
        decode_bgra_linear(p)
    } else {
        let inv = 1.0 / 255.0;
        [p[2] as f32 * inv, p[1] as f32 * inv, p[0] as f32 * inv, p[3] as f32 * inv]
    }
}

#[inline]
fn sample_bgra_bilinear(px: &[u8], w: u32, h: u32, p: [f32; 2], linear: bool, clamp_edge: bool) -> [f32; 4] {
    let (lx, ly) = (p[0] - 0.5, p[1] - 0.5);
    if !lx.is_finite() || !ly.is_finite() || w == 0 || h == 0 {
        return [0.0; 4];
    }
    let (bx, by) = (lx.floor(), ly.floor());
    let (fx, fy) = (lx - bx, ly - by);
    let (mut x0, mut y0) = (bx as i32, by as i32);
    let (mut x1, mut y1) = (x0.saturating_add(1), y0.saturating_add(1));
    if clamp_edge {
        let (mx, my) = (w as i32 - 1, h as i32 - 1);
        x0 = x0.clamp(0, mx);
        x1 = x1.clamp(0, mx);
        y0 = y0.clamp(0, my);
        y1 = y1.clamp(0, my);
    }
    let c00 = load_bgra_texel(px, w, h, x0, y0, linear);
    let c10 = load_bgra_texel(px, w, h, x1, y0, linear);
    let c01 = load_bgra_texel(px, w, h, x0, y1, linear);
    let c11 = load_bgra_texel(px, w, h, x1, y1, linear);
    std::array::from_fn(|k| {
        let top = c00[k] + (c10[k] - c00[k]) * fx;
        let bot = c01[k] + (c11[k] - c01[k]) * fx;
        top + (bot - top) * fy
    })
}

/// Samples a prerendered `BGRA8` layer (with optional mip chain) using `LayerFilter::{Linear,
/// Nearest, Sharp}` and trilinear mip minification, matching `rune-render-fx/src/layers/filter.rs`.
#[allow(clippy::too_many_arguments)]
#[inline]
pub(crate) fn sample_layer_filtered(
    base: &[u8],
    mips: &[MipLevel],
    w: u32,
    h: u32,
    p: [f32; 2],
    dpx: [f32; 2],
    dpy: [f32; 2],
    filter: LayerFilter,
    linear: bool,
) -> [f32; 4] {
    if !p[0].is_finite() || !p[1].is_finite() {
        return [0.0; 4];
    }
    let fw = [dpx[0].hypot(dpy[0]).max(1e-5), dpx[1].hypot(dpy[1]).max(1e-5)];
    let rho = dpx[0].hypot(dpx[1]).max(dpy[0].hypot(dpy[1]));
    if !mips.is_empty() && rho > 1.0 {
        let span = [w as f32, h as f32];
        let uv_lo = [0.5f32.min(span[0] * 0.5), 0.5f32.min(span[1] * 0.5)];
        let uv_hi = [(span[0] - 0.5).max(span[0] * 0.5), (span[1] - 0.5).max(span[1] * 0.5)];
        let uv = [p[0].clamp(uv_lo[0], uv_hi[0]) / span[0], p[1].clamp(uv_lo[1], uv_hi[1]) / span[1]];
        let max_lod = mips.len() as f32;
        let lod = rho.log2().clamp(0.0, max_lod);
        let l0 = lod.floor() as usize;
        let l1 = (l0 + 1).min(mips.len());
        let frac = lod - l0 as f32;
        let sample_lod = |lvl: usize| -> [f32; 4] {
            let (buf, lw, lh) = if lvl == 0 {
                (base, w, h)
            } else {
                let m = &mips[lvl - 1];
                (m.px.as_slice(), m.width, m.height)
            };
            sample_bgra_bilinear(buf, lw, lh, [uv[0] * lw as f32, uv[1] * lh as f32], linear, true)
        };
        let c0 = sample_lod(l0);
        let sampled = if l1 == l0 || frac <= 0.0 {
            c0
        } else {
            let c1 = sample_lod(l1);
            std::array::from_fn(|k| c0[k] + (c1[k] - c0[k]) * frac)
        };
        let el0 = (p[0] / fw[0] + 0.5).clamp(0.0, 1.0);
        let el1 = (p[1] / fw[1] + 0.5).clamp(0.0, 1.0);
        let eh0 = ((span[0] - p[0]) / fw[0] + 0.5).clamp(0.0, 1.0);
        let eh1 = ((span[1] - p[1]) / fw[1] + 0.5).clamp(0.0, 1.0);
        let cov = el0 * el1 * eh0 * eh1;
        return sampled.map(|v| v * cov);
    }
    match filter {
        LayerFilter::Nearest => load_bgra_texel(base, w, h, p[0].floor() as i32, p[1].floor() as i32, linear),
        LayerFilter::Linear => sample_bgra_bilinear(base, w, h, p, linear, false),
        LayerFilter::Sharp => {
            let (lx, ly) = (p[0] - 0.5, p[1] - 0.5);
            let (bx, by) = (lx.floor(), ly.floor());
            let fx = ((lx - bx - 0.5) / fw[0].clamp(1e-5, 1.0) + 0.5).clamp(0.0, 1.0);
            let fy = ((ly - by - 0.5) / fw[1].clamp(1e-5, 1.0) + 0.5).clamp(0.0, 1.0);
            let (x0, y0) = (bx as i32, by as i32);
            let (x1, y1) = (x0.saturating_add(1), y0.saturating_add(1));
            let c00 = load_bgra_texel(base, w, h, x0, y0, linear);
            let c10 = load_bgra_texel(base, w, h, x1, y0, linear);
            let c01 = load_bgra_texel(base, w, h, x0, y1, linear);
            let c11 = load_bgra_texel(base, w, h, x1, y1, linear);
            std::array::from_fn(|k| {
                let top = c00[k] + (c10[k] - c00[k]) * fx;
                let bot = c01[k] + (c11[k] - c01[k]) * fx;
                top + (bot - top) * fy
            })
        }
    }
}
