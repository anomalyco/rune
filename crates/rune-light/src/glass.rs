//! Thick refracting glass over a lit frame (see `shaders/glass.wgsl` for the optics).
//!
//! ```
//! # use rune_light::{Glass, GlassLight, GlassRenderer, GlassSettings, LightRenderer};
//! # fn _draw(
//! #     glass: &mut GlassRenderer,
//! #     gi: &LightRenderer,
//! #     device: &rune_gpu::Device,
//! #     queue: &rune_gpu::Queue,
//! #     encoder: &mut rune_gpu::CommandEncoder,
//! #     lights: &[GlassLight],
//! #     lit: &rune_gpu::TextureView,
//! #     target: &rune_gpu::TextureView,
//! #     (x, y, w, h, s): (f32, f32, f32, f32, f32),
//! # ) {
//! let card = Glass::rounded(x, y, w, h, 40.0 * s).thickness(36.0 * s).bevel(28.0 * s).gap(10.0 * s);
//! glass.render(device, queue, encoder, &[card], lights, GlassSettings::default(), lit, gi.inspect().fluence, target);
//! # }
//! ```

#![forbid(unsafe_code)]

use crate::{FLAG_EMISSIVE, Prim};

/// One glass slab, in device px.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Glass {
    pub a: [f32; 4],
    pub b: [f32; 4],
    /// radius a, radius b, smooth-union k, morph a → b
    pub r: [f32; 4],
    /// thickness, bevel, gap above the UI, dome
    pub p0: [f32; 4],
    /// ior at 550 nm, dispersion n(400) − n(700), frost 0…1, presence 0…1
    pub p1: [f32; 4],
    /// absorption per px rgb (Beer–Lambert), rim glow from GI
    pub tint: [f32; 4],
}

const _: () = {
    assert!(std::mem::size_of::<Glass>() == 96);
    assert!(std::mem::offset_of!(Glass, a) == 0);
    assert!(std::mem::offset_of!(Glass, b) == 16);
    assert!(std::mem::offset_of!(Glass, r) == 32);
    assert!(std::mem::offset_of!(Glass, p0) == 48);
    assert!(std::mem::offset_of!(Glass, p1) == 64);
    assert!(std::mem::offset_of!(Glass, tint) == 80);
};

impl Glass {
    /// Crown glass (n = 1.5 at 550 nm, a little stronger dispersion than real for visibility), faintly green in depth.
    pub fn rounded(x: f32, y: f32, w: f32, h: f32, radius: f32) -> Glass {
        Glass {
            a: [x, y, w, h],
            b: [0.0; 4],
            r: [radius, 0.0, 0.0, 0.0],
            p0: [40.0, 30.0, 12.0, 0.0],
            p1: [1.5, 0.03, 0.0, 1.0],
            tint: [0.0016, 0.00045, 0.0011, 0.35],
        }
    }

    pub fn thickness(mut self, t: f32) -> Glass {
        self.p0[0] = t;
        self
    }

    /// Width of the rounded shoulder from the rim to the flat top.
    pub fn bevel(mut self, b: f32) -> Glass {
        self.p0[1] = b;
        self
    }

    /// Height of the bottom face above the UI.
    pub fn gap(mut self, g: f32) -> Glass {
        self.p0[2] = g;
        self
    }

    /// Extra height in the middle: a convex top that magnifies.
    pub fn dome(mut self, d: f32) -> Glass {
        self.p0[3] = d;
        self
    }

    pub fn ior(mut self, n: f32) -> Glass {
        self.p1[0] = n;
        self
    }

    pub fn dispersion(mut self, d: f32) -> Glass {
        self.p1[1] = d;
        self
    }

    pub fn frost(mut self, f: f32) -> Glass {
        self.p1[2] = f;
        self
    }

    /// Scales thickness, dome and shadow together: glass appears by lensing, not by fading.
    pub fn presence(mut self, p: f32) -> Glass {
        self.p1[3] = p;
        self
    }

    pub fn tint(mut self, absorb: [f32; 3]) -> Glass {
        self.tint[..3].copy_from_slice(&absorb);
        self
    }

    pub fn rim_glow(mut self, g: f32) -> Glass {
        self.tint[3] = g;
        self
    }

    /// Smooth-union a second rounded rect with blend radius `k`; `morph` moves the whole shape toward it.
    pub fn union(mut self, rect: [f32; 4], radius: f32, k: f32, morph: f32) -> Glass {
        self.b = rect;
        self.r[1] = radius;
        self.r[2] = k;
        self.r[3] = morph;
        self
    }
}

/// A glowing UI element as a sphere light for the glass's highlights.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GlassLight {
    /// x, y, z, radius
    pub pos: [f32; 4],
    pub color: [f32; 4],
}

const _: () = {
    assert!(std::mem::size_of::<GlassLight>() == 32);
    assert!(std::mem::offset_of!(GlassLight, pos) == 0);
    assert!(std::mem::offset_of!(GlassLight, color) == 16);
};

impl GlassLight {
    /// From an emissive primitive: a sphere of the element's size, `z` px above the UI, radiance × `gain`.
    pub fn from_emitter(p: &Prim, z: f32, gain: f32) -> Option<GlassLight> {
        if p.flags() & FLAG_EMISSIVE == 0 {
            return None;
        }
        if !z.is_finite()
            || !gain.is_finite()
            || !p.rect.iter().all(|v| v.is_finite())
            || !p.emit[..3].iter().all(|v| v.is_finite())
        {
            return None;
        }
        let w = f64::from(p.rect[2]);
        let h = f64::from(p.rect[3]);
        let pos = [
            (f64::from(p.rect[0]) + w * 0.5) as f32,
            (f64::from(p.rect[1]) + h * 0.5) as f32,
            z,
            (0.5 * (w * h).max(0.0).sqrt()) as f32,
        ];
        let color = [p.emit[0] * gain, p.emit[1] * gain, p.emit[2] * gain, 0.0];
        if !pos.iter().all(|v| v.is_finite()) || !color[..3].iter().all(|v| v.is_finite()) {
            return None;
        }
        Some(GlassLight { pos, color })
    }
}

#[derive(Clone, Copy, Debug)]
pub struct GlassSettings {
    /// Environment (studio) reflection strength.
    pub env: f32,
    /// Drop shadow strength, offset and blur (px).
    pub shadow: f32,
    pub shadow_offset: [f32; 2],
    pub shadow_blur: f32,
    /// Caustic ring strength.
    pub caustic: f32,
}

impl Default for GlassSettings {
    fn default() -> Self {
        GlassSettings { env: 1.0, shadow: 0.35, shadow_offset: [8.0, 22.0], shadow_blur: 30.0, caustic: 0.6 }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct GlassU {
    pub(crate) size: [f32; 4],
    pub(crate) misc: [f32; 4],
    pub(crate) shadow: [f32; 4],
}

const _: () = {
    assert!(std::mem::size_of::<GlassU>() == 48);
    assert!(std::mem::offset_of!(GlassU, size) == 0);
    assert!(std::mem::offset_of!(GlassU, misc) == 16);
    assert!(std::mem::offset_of!(GlassU, shadow) == 32);
};

impl GlassU {
    #[inline]
    const fn to_rows(&self) -> [[f32; 4]; 3] {
        [self.size, self.misc, self.shadow]
    }
}

/// Initial storage capacity for glass slabs before growing on demand.
const INITIAL_GLASS: usize = 8;
/// Initial storage capacity for glass lights before growing on demand.
const INITIAL_GLIGHTS: usize = 32;
/// Largest consecutive integer represented exactly by `f32` (`u.size.zw` in `glass.wgsl`).
const MAX_SHADER_COUNT: usize = 1 << 24;
const LEVELS: u32 = 7;

/// Returned by [`GlassRenderer::try_render`] when `glass` or `lights` exceeds the renderer's
/// per-frame capacity (bounded by the device's storage-buffer binding limit and the shader's
/// exact `f32` count range `1 << 24`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GlassCapacityError {
    pub glass: usize,
    pub max_glass: usize,
    pub lights: usize,
    pub max_lights: usize,
}

impl std::fmt::Display for GlassCapacityError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "glass render input exceeds capacity: {} slabs (max {}), {} lights (max {})",
            self.glass, self.max_glass, self.lights, self.max_lights
        )
    }
}

impl std::error::Error for GlassCapacityError {}

/// Maximum number of `stride`-byte items that fit inside a single read-only storage binding and
/// round-trip losslessly through `glass.wgsl`'s `f32` uniform counts (`u.size.zw`).
fn max_storage_items(limits: &rune_gpu::Limits, stride: usize) -> usize {
    if stride == 0 {
        return 0;
    }
    let max_bytes = limits.max_buffer_size.min(limits.max_storage_buffer_binding_size);
    let by_bytes = max_bytes / (stride as u64);
    usize::try_from(by_bytes).unwrap_or(usize::MAX).min(MAX_SHADER_COUNT)
}

/// Computes the next storage-buffer capacity for `needed` items within `max_cap`, floored at
/// `initial.min(max_cap)`. Returns `None` when `needed > max_cap`, grows to a power of two when
/// `needed > current`, and shrinks to `base` when `current >= base * 4` (4x hysteresis).
fn next_storage_capacity(current: usize, needed: usize, initial: usize, max_cap: usize) -> Option<usize> {
    if needed > max_cap {
        return None;
    }
    let base = needed.max(initial).checked_next_power_of_two().unwrap_or(max_cap).min(max_cap).max(needed);
    if needed > current || base.checked_mul(4).is_some_and(|t| current >= t) {
        return Some(base);
    }
    Some(current)
}

/// Validates both slice lengths atomically and returns target `(glass_cap, lights_cap)`.
fn plan_capacities(
    glass_cap: usize,
    glass_len: usize,
    max_glass: usize,
    lights_cap: usize,
    lights_len: usize,
    max_lights: usize,
) -> Result<(usize, usize), GlassCapacityError> {
    let err = || GlassCapacityError { glass: glass_len, max_glass, lights: lights_len, max_lights };
    let target_glass = next_storage_capacity(glass_cap, glass_len, INITIAL_GLASS, max_glass).ok_or_else(err)?;
    let target_lights = next_storage_capacity(lights_cap, lights_len, INITIAL_GLIGHTS, max_lights).ok_or_else(err)?;
    Ok((target_glass, target_lights))
}

fn storage_buffer(device: &rune_gpu::Device, label: &str, cap: usize, stride: usize) -> rune_gpu::Buffer {
    device.create_buffer(&rune_gpu::BufferDescriptor {
        label: Some(label),
        size: (cap.max(1) as u64) * (stride as u64),
        usage: rune_gpu::BufferUsages::STORAGE | rune_gpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}

struct FrostPyramid {
    view: rune_gpu::TextureView,
    levels: Vec<rune_gpu::TextureView>,
    down_bgs: Vec<rune_gpu::BindGroup>,
}

impl FrostPyramid {
    fn new(device: &rune_gpu::Device, half: (u32, u32), mips: u32, down_bgl: &rune_gpu::BindGroupLayout, sampler: &rune_gpu::Sampler) -> Self {
        let tex = device.create_texture(&rune_gpu::TextureDescriptor {
            label: Some("glass pyramid"),
            size: rune_gpu::Extent3d { width: half.0, height: half.1, depth_or_array_layers: 1 },
            mip_level_count: mips,
            sample_count: 1,
            dimension: rune_gpu::TextureDimension::D2,
            format: rune_gpu::TextureFormat::Rgba16Float,
            usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let view = tex.create_view(&Default::default());
        let levels: Vec<_> = (0..mips)
            .map(|k| tex.create_view(&rune_gpu::TextureViewDescriptor { base_mip_level: k, mip_level_count: Some(1), ..Default::default() }))
            .collect();
        let down_bgs = (1..mips as usize)
            .map(|k| crate::bind(device, down_bgl, [crate::tv(&levels[k - 1]), rune_gpu::BindingResource::Sampler(sampler)]))
            .collect();
        FrostPyramid { view, levels, down_bgs }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct MipScissors {
    /// Active mip passes to record (`1..=mips`), capped at the highest mip reachable by `ui_at`.
    count: usize,
    /// Per-mip `[x, y, width, height]` scissor rects for `0..count`, strictly within mip bounds.
    rects: [[u32; 4]; LEVELS as usize],
}

/// Upper bound on `(lateral_reach, internal_path_len)` for a floor-hitting ray in `glass.wgsl`'s
/// `trace` (Snell entry, critical-angle cutoff, and `0.05` exit-cosine clamp).
fn refract_bounds(n: f64, slab_h: f64, gap: f64) -> (f64, f64) {
    if !n.is_finite() || n < 1.0 { return (f64::INFINITY, f64::INFINITY); }
    let sin1 = (1.0 - 1.0 / (n * n)).max(0.0).sqrt().min(1.0 / n);
    let cos1 = (1.0 - sin1 * sin1).max(0.0).sqrt().max(1e-3);
    let sin2 = (n * sin1).min(1.0);
    let cos2 = (1.0 - sin2 * sin2).max(0.0).sqrt().max(0.05);
    (slab_h * (sin1 / cos1) + gap * (sin2 / cos2), slab_h / cos1)
}

/// Max axis-projected outward bulge of `glass.wgsl`'s `sd_continuous` at `u = ±1`
/// (`CONTINUOUS_K * (P(±1) - 1) ≈ 0.001549898`, not raw radial `K * (P(0) - 1) ≈ 0.2232`),
/// rounded up for `f32` rounding headroom.
const CONTINUOUS_OVERSHOOT: f64 = 0.0016;

/// Expanded `[x0, y0, x1, y1]` where `sd_rrect(p - center, half, r0) <= pad` can hold (`None` if
/// empty or `NaN`), valid for positive, zero, and negative `w`/`h` since `P(u) >= 1` on `[-1, 1]`.
fn rrect_bounds(rect: [f32; 4], r0: f32, pad: f64) -> Option<[f64; 4]> {
    let (x, y, w, h) = (f64::from(rect[0]), f64::from(rect[1]), f64::from(rect[2]), f64::from(rect[3]));
    let cont = if r0 < 0.0 { f64::from(-r0).min(w * 0.5).min(h * 0.5).max(0.0) * CONTINUOUS_OVERSHOOT } else { 0.0 };
    let p = pad + cont;
    let b = [x - p, y - p, x + w + p, y + h + p];
    if b.iter().any(|v| v.is_nan()) || b[0] >= b[2] || b[1] >= b[3] { None } else { Some(b) }
}

/// Conservative `([qx0, qy0, qx1, qy1], max_radius)` of every `ui_at` query `glass.wgsl` can emit
/// for `g` on `vw × vh`, or `None` when inactive, `NaN`, or guaranteed `d > 1.0` inside the view.
fn slab_sample_bounds(g: &Glass, vw: f64, vh: f64) -> Option<([f64; 4], f64)> {
    let presence = f64::from(g.p1[3]);
    if presence.is_nan() || presence <= 0.0 || g.b[2].is_nan() || g.a.iter().any(|v| v.is_nan()) {
        return None;
    }
    let has_union = g.b[2] > 0.0;
    if has_union && !g.b.iter().all(|v| v.is_finite()) { return Some(([0.0, 0.0, vw, vh], f64::INFINITY)); }
    if has_union && (g.r[2].is_nan() || g.r[3].is_nan()) { return None; }
    let morph = f64::from(g.r[3]);
    let morph_ok = morph.is_finite() && (0.0..=1.0).contains(&morph);
    let (px0, py0, px1, py1) = if has_union && !morph_ok {
        (0.0, 0.0, vw, vh)
    } else {
        // `fs` enters `shade` only for `d <= 1.0`; `smin(da, db, k) >= min(da, db) - k * 0.25`.
        let pad = 1.0 + if has_union { f64::from(g.r[2]).max(0.0) * 0.25 } else { 0.0 };
        let mut acc = [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY];
        let mut add = |b: Option<[f64; 4]>| {
            let Some([x0, y0, x1, y1]) = b else { return };
            let (c0, c1, c2, c3) = (x0.max(0.0), y0.max(0.0), x1.min(vw), y1.min(vh));
            if c0 < c2 && c1 < c3 { acc = [acc[0].min(c0), acc[1].min(c1), acc[2].max(c2), acc[3].max(c3)]; }
        };
        add(rrect_bounds(g.a, g.r[0], pad));
        if has_union { add(rrect_bounds(g.b, g.r[1], pad)); }
        (acc[0], acc[1], acc[2], acc[3])
    };
    if px0 >= px1 || py0 >= py1 { return None; }
    let ([thick, _, gap, dome], [ior, disp, frost, _]) = (g.p0, g.p1);
    let degenerate = g.a[2] <= 0.0 || g.a[3] <= 0.0 || (has_union && g.b[3] < 0.0);
    if !g.p0.iter().all(|v| v.is_finite()) || !g.p1.iter().all(|v| v.is_finite()) || !morph_ok || degenerate || thick < 0.0 || gap < 0.0 || dome < 0.0 {
        return Some(([0.0, 0.0, vw, vh], f64::INFINITY));
    }
    let (gap, ior, disp) = (f64::from(gap), f64::from(ior), f64::from(disp));
    let slab_h = (f64::from(thick) + f64::from(dome) * (1.0 - morph)) * presence;
    let (rr, max_len) = if disp.abs() < 1e-5 {
        refract_bounds(ior, slab_h, gap)
    } else {
        let b = disp / (1.0 / (0.4 * 0.4) - 1.0 / (0.7 * 0.7));
        let a = ior - b / (0.55 * 0.55);
        let (r0, l0) = refract_bounds(a + b / (0.7 * 0.7), slab_h, gap);
        let (r1, l1) = refract_bounds(a + b / (0.4 * 0.4), slab_h, gap);
        (r0.max(r1), l0.max(l1))
    };
    // `shade` clamps downward reflection reach to `4.0 * zt`; `+ 1.0` covers supersampling/f32 slack.
    let refl = 4.0 * (gap + slab_h);
    let reach = rr.max(refl) + 1.0;
    if !reach.is_finite() { return Some(([0.0, 0.0, vw, vh], f64::INFINITY)); }
    // `fp` is clamped to `24.0` in `glass.wgsl`; reflection queries `radius = 4.0 + reach * 0.08`.
    let max_radius = (f64::from(frost).max(0.0) * (6.0 + max_len * 0.35)).max(24.0).max(4.0 + refl * 0.08);
    Some(([(px0 - reach).max(0.0), (py0 - reach).max(0.0), (px1 + reach).min(vw), (py1 + reach).min(vh)], max_radius))
}

fn bspline_axis(q0: f64, q1: f64, view: f64, mip: u32) -> (u32, u32) {
    let m = f64::from(mip);
    let lo = ((q0.clamp(0.0, view) * m / view - 0.5 - 1e-3).floor() as i64 - 1).clamp(0, i64::from(mip - 1)) as u32;
    (lo, ((q1.clamp(0.0, view) * m / view - 0.5 + 1e-3).floor() as i64 + 3).clamp(i64::from(lo + 1), i64::from(mip)) as u32)
}

fn propagate_axis(dx0: u32, dx1: u32, dst: u32, src: u32) -> (u32, u32) {
    let (d, s) = (i64::from(dst), i64::from(src));
    // Even 2:1 downsamples land on half-texel offsets; odd ratios add 1 texel for `f32` UV drift.
    let guard = i64::from(s != d * 2);
    let lo = ((2 * i64::from(dx0) + 1) * s - 5 * d).div_euclid(2 * d) - guard;
    let hi = ((2 * i64::from(dx1) - 1) * s + 3 * d).div_euclid(2 * d) + 2 + guard;
    let sx0 = lo.clamp(0, s - 1) as u32;
    (sx0, hi.clamp(i64::from(sx0) + 1, s) as u32)
}

fn compute_mip_scissors(glass: &[Glass], width: u32, height: u32, dims: &[(u32, u32)]) -> Option<MipScissors> {
    if width == 0 || height == 0 || dims.is_empty() { return None; }
    let (vw, vh) = (f64::from(width), f64::from(height));
    let (mut qx0, mut qy0, mut qx1, mut qy1) = (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);
    let mut max_radius = 0.0f64;
    for g in glass {
        let Some(([x0, y0, x1, y1], radius)) = slab_sample_bounds(g, vw, vh) else { continue };
        (qx0, qy0, qx1, qy1) = (qx0.min(x0), qy0.min(y0), qx1.max(x1), qy1.max(y1));
        max_radius = max_radius.max(radius);
    }
    if qx0 >= qx1 || qy0 >= qy1 { return None; }
    let mips = dims.len().min(LEVELS as usize);
    let max_mip = if !max_radius.is_finite() { mips - 1 }
        else if max_radius <= 1.0 { 0 }
        else { ((max_radius.log2() - 1.0 + 1e-5).floor().max(0.0) as usize + 1).min(mips - 1) };
    let (count, mut rects) = (max_mip + 1, [[0u32; 4]; LEVELS as usize]);
    for k in (0..count).rev() {
        let (mw, mh) = dims[k];
        let ((mut x0, mut x1), (mut y0, mut y1)) = (bspline_axis(qx0, qx1, vw, mw), bspline_axis(qy0, qy1, vh, mh));
        if k + 1 < count {
            let ([dx, dy, dw_s, dh_s], (dw, dh)) = (rects[k + 1], dims[k + 1]);
            let ((ax0, ax1), (ay0, ay1)) = (propagate_axis(dx, dx + dw_s, dw, mw), propagate_axis(dy, dy + dh_s, dh, mh));
            (x0, x1, y0, y1) = (x0.min(ax0), x1.max(ax1), y0.min(ay0), y1.max(ay1));
        }
        rects[k] = [x0, y0, x1 - x0, y1 - y0];
    }
    Some(MipScissors { count, rects })
}

pub struct GlassRenderer {
    /// The size it was made for; make a new one when the target changes size.
    pub width: u32,
    pub height: u32,
    /// Mips in the frost pyramid (fewer than `LEVELS` for small targets).
    mips: u32,
    mip_dims: [(u32, u32); LEVELS as usize],
    uniform: rune_gpu::Buffer,
    glass: rune_gpu::Buffer,
    glass_cap: usize,
    max_glass: usize,
    lights: rune_gpu::Buffer,
    lights_cap: usize,
    max_lights: usize,
    sampler: rune_gpu::Sampler,
    pipe: rune_gpu::RenderPipeline,
    bgl: rune_gpu::BindGroupLayout,
    down: rune_gpu::RenderPipeline,
    down_bgl: rune_gpu::BindGroupLayout,
    /// `1×1` stand-in view bound while no active slab intersects the viewport.
    dummy: rune_gpu::TextureView,
    /// Half-res frost mip chain, allocated lazily on active slabs and released when idle.
    pyramid: Option<FrostPyramid>,
    /// The pyramid's first level, keyed on the backdrop.
    first_bg: crate::BindCache<rune_gpu::TextureView>,
    /// Keyed on the backdrop and fluence; cleared when `glass`/`lights` grow or `pyramid` toggles.
    bg: crate::BindCache<[rune_gpu::TextureView; 2]>,
    staging: Option<rune_staging::Staging>,
    uploads: crate::targets::UploadCache<48>,
}

pub(crate) fn section(name: &str) -> &'static str {
    #[cfg(any(target_arch = "wasm32", all(any(all(target_vendor = "apple", feature = "metal-backend", not(feature = "metal-wgsl-compiler"), not(feature = "wgsl-compiler")), all(target_os = "windows", not(feature = "wgsl-compiler")), all(any(target_os = "linux", target_os = "android"), not(feature = "wgsl-compiler"))), not(test))))]
    {
        if name == "pyramid" { crate::wgsl::GLASS_PYRAMID } else { crate::wgsl::GLASS }
    }
    #[cfg(all(not(target_arch = "wasm32"), not(all(any(all(target_vendor = "apple", feature = "metal-backend", not(feature = "metal-wgsl-compiler"), not(feature = "wgsl-compiler")), all(target_os = "windows", not(feature = "wgsl-compiler")), all(any(target_os = "linux", target_os = "android"), not(feature = "wgsl-compiler"))), not(test)))))]
    {
        let src = crate::wgsl::GLASS;
        let (main, pyr) = src.split_once("// ---- pyramid ----").unwrap_or((src, ""));
        if name == "pyramid" { pyr } else { main }
    }
}

/// Dimensions of each level in the glass frost pyramid for a target of `(width, height)`.
pub(crate) fn pyramid_mip_dims(width: u32, height: u32) -> Vec<(u32, u32)> {
    let half = (width.div_ceil(2).max(1), height.div_ceil(2).max(1));
    let mips = LEVELS.min(32 - half.0.max(half.1).leading_zeros());
    (0..mips).map(|k| ((half.0 >> k).max(1), (half.1 >> k).max(1))).collect()
}

impl GlassRenderer {
    pub fn new(device: &rune_gpu::Device, width: u32, height: u32, format: rune_gpu::TextureFormat) -> GlassRenderer {
        crate::metal::register_builtin_library();
        crate::dxbc::register_builtin_library();
        crate::spv::register_builtin_library();
        let f = rune_gpu::ShaderStages::FRAGMENT;
        let limits = device.limits();
        let max_glass = max_storage_items(&limits, std::mem::size_of::<Glass>());
        let max_lights = max_storage_items(&limits, std::mem::size_of::<GlassLight>());
        let glass_cap = INITIAL_GLASS.min(max_glass);
        let lights_cap = INITIAL_GLIGHTS.min(max_lights);
        let uniform = device.create_buffer(&rune_gpu::BufferDescriptor {
            label: Some("glass u"),
            size: std::mem::size_of::<GlassU>() as u64,
            usage: rune_gpu::BufferUsages::UNIFORM | rune_gpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let glass = storage_buffer(device, "glass", glass_cap, std::mem::size_of::<Glass>());
        let lights = storage_buffer(device, "glass lights", lights_cap, std::mem::size_of::<GlassLight>());
        let sampler = device.create_sampler(&rune_gpu::SamplerDescriptor {
            label: Some("glass linear"),
            mag_filter: rune_gpu::FilterMode::Linear,
            min_filter: rune_gpu::FilterMode::Linear,
            mipmap_filter: rune_gpu::MipmapFilterMode::Linear,
            address_mode_u: rune_gpu::AddressMode::ClampToEdge,
            address_mode_v: rune_gpu::AddressMode::ClampToEdge,
            ..Default::default()
        });
        let bgl = crate::layout(
            device,
            "glass",
            &[
                crate::bgl::uniform(0, f),
                crate::bgl::storage(1, f),
                crate::bgl::storage(2, f),
                crate::bgl::f2(3, f),
                crate::bgl::f2(4, f),
                crate::bgl::f2(5, f),
                crate::bgl::sampler(6, f),
            ],
        );
        let pipeline = |label: &str,
                        src: &'static str,
                        vs: &str,
                        fs: &str,
                        fs_module: Option<&rune_gpu::ShaderModule>,
                        layout: &rune_gpu::BindGroupLayout,
                        fmt: rune_gpu::TextureFormat| {
            let m = device.create_shader_module(rune_gpu::ShaderModuleDescriptor { label: Some(label), source: rune_gpu::ShaderSource::Wgsl(src.into()) });
            let pl = device.create_pipeline_layout(&rune_gpu::PipelineLayoutDescriptor { label: None, bind_group_layouts: &[Some(layout)], immediate_size: 0 });
            device.create_render_pipeline(&rune_gpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(&pl),
                vertex: rune_gpu::VertexState { module: &m, entry_point: Some(vs), compilation_options: Default::default(), buffers: &[] },
                primitive: rune_gpu::PrimitiveState::default(),
                depth_stencil: None,
                multisample: Default::default(),
                fragment: Some(rune_gpu::FragmentState {
                    module: fs_module.unwrap_or(&m),
                    entry_point: Some(fs),
                    compilation_options: Default::default(),
                    targets: &[Some(rune_gpu::ColorTargetState { format: fmt, blend: None, write_mask: rune_gpu::ColorWrites::ALL })],
                }),
                multiview_mask: None,
                cache: None,
            })
        };
        #[cfg(all(target_os = "windows", feature = "dx12-backend"))]
        let warp_fs = crate::dxbc::warp_glass_fs_module(device);
        #[cfg(not(all(target_os = "windows", feature = "dx12-backend")))]
        let warp_fs: Option<rune_gpu::ShaderModule> = None;
        let pipe = pipeline("glass", section("glass"), "vs", "fs", warp_fs.as_ref(), &bgl, format);
        let down_bgl = crate::layout(device, "glass down", &[crate::bgl::f2(0, f), crate::bgl::sampler(1, f)]);
        let down = pipeline("glass down", section("pyramid"), "vs_down", "fs_down", None, &down_bgl, rune_gpu::TextureFormat::Rgba16Float);
        let dims = pyramid_mip_dims(width, height);
        let mips = dims.len() as u32;
        let mut mip_dims = [(1, 1); LEVELS as usize];
        mip_dims[..dims.len()].copy_from_slice(&dims);
        let dummy = crate::texture(device, "glass pyramid dummy", 1, 1, 1, rune_gpu::TextureFormat::Rgba16Float, rune_gpu::TextureUsages::TEXTURE_BINDING)
            .create_view(&Default::default());
        GlassRenderer {
            width,
            height,
            mips,
            mip_dims,
            uniform,
            glass,
            glass_cap,
            max_glass,
            lights,
            lights_cap,
            max_lights,
            sampler,
            pipe,
            bgl,
            down,
            down_bgl,
            dummy,
            pyramid: None,
            first_bg: crate::BindCache::new(),
            bg: crate::BindCache::new(),
            staging: None,
            uploads: crate::targets::UploadCache::new(),
        }
    }

    /// Maximum number of glass slabs accepted in one frame on this device.
    pub fn max_glass(&self) -> usize {
        self.max_glass
    }

    /// Maximum number of glass lights accepted in one frame on this device.
    pub fn max_lights(&self) -> usize {
        self.max_lights
    }

    /// Currently allocated storage capacity in glass slabs (grows on demand up to
    /// [`Self::max_glass`] and shrinks with 4x hysteresis back toward its initial floor).
    pub fn glass_capacity(&self) -> usize {
        self.glass_cap
    }

    /// Currently allocated storage capacity in glass lights (grows on demand up to
    /// [`Self::max_lights`] and shrinks with 4x hysteresis back toward its initial floor).
    pub fn light_capacity(&self) -> usize {
        self.lights_cap
    }

    fn pass<'a>(encoder: &'a mut rune_gpu::CommandEncoder, target: &'a rune_gpu::TextureView, label: &'a str) -> rune_gpu::RenderPass<'a> {
        encoder.begin_render_pass(&rune_gpu::RenderPassDescriptor {
            label: Some(label),
            color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                view: target,
                depth_slice: None,
                resolve_target: None,
                ops: rune_gpu::Operations { load: rune_gpu::LoadOp::Clear(rune_gpu::Color::BLACK), store: rune_gpu::StoreOp::Store },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        })
    }

    /// Draw `backdrop` (the lit frame, linear, filterable) with all `glass` slabs and `lights`
    /// over it into `target` (a different texture), preserving slice order.
    /// `fluence` is the GI's fluence ([`crate::Inspect::fluence`]), or any black texture.
    ///
    /// Storage buffers grow on demand (power-of-two, clamped to [`Self::max_glass`] and
    /// [`Self::max_lights`]) and shrink with 4x hysteresis back toward their initial floors, so
    /// steady frames allocate nothing. Returns [`Err`] without resizing buffers or recording
    /// passes if either slice exceeds its capacity ceiling.
    #[allow(clippy::too_many_arguments)]
    pub fn try_render(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        encoder: &mut rune_gpu::CommandEncoder,
        glass: &[Glass],
        lights: &[GlassLight],
        settings: GlassSettings,
        backdrop: &rune_gpu::TextureView,
        fluence: &rune_gpu::TextureView,
        target: &rune_gpu::TextureView,
    ) -> Result<(), GlassCapacityError> {
        let (target_glass, target_lights) =
            plan_capacities(self.glass_cap, glass.len(), self.max_glass, self.lights_cap, lights.len(), self.max_lights)?;
        let mut grew = false;
        if target_glass != self.glass_cap {
            self.glass = storage_buffer(device, "glass", target_glass, std::mem::size_of::<Glass>());
            self.glass_cap = target_glass;
            self.uploads.a = None;
            grew = true;
        }
        if target_lights != self.lights_cap {
            self.lights = storage_buffer(device, "glass lights", target_lights, std::mem::size_of::<GlassLight>());
            self.lights_cap = target_lights;
            self.uploads.b = None;
            grew = true;
        }
        let plan = compute_mip_scissors(glass, self.width, self.height, &self.mip_dims[..self.mips as usize]);
        if plan.is_some() && self.pyramid.is_none() {
            self.pyramid = Some(FrostPyramid::new(device, self.mip_dims[0], self.mips, &self.down_bgl, &self.sampler));
            grew = true;
        } else if plan.is_none() && self.pyramid.is_some() {
            self.pyramid = None;
            self.first_bg.clear();
            grew = true;
        }
        if grew { self.bg.clear(); }
        let staging = self.staging.get_or_insert_with(|| rune_staging::Staging::new(device, queue));
        self.uploads.sync_lost(staging.lost());
        crate::targets::upload_slice_if_changed(staging, &self.glass, bytemuck::cast_slice(glass), &mut self.uploads.a);
        crate::targets::upload_slice_if_changed(staging, &self.lights, bytemuck::cast_slice(lights), &mut self.uploads.b);
        let pyr_mips = if self.pyramid.is_some() { self.mips } else { 1 };
        let u = GlassU {
            size: [self.width as f32, self.height as f32, glass.len() as f32, lights.len() as f32],
            misc: [pyr_mips as f32, settings.env, settings.shadow, settings.caustic],
            shadow: [settings.shadow_offset[0], settings.shadow_offset[1], settings.shadow_blur, 0.0],
        };
        let rows = u.to_rows();
        self.uploads.write_uniform(staging, &self.uniform, bytemuck::bytes_of(&rows));
        staging.flush(encoder);
        if let (Some(plan), Some(pyr)) = (plan, self.pyramid.as_ref()) {
            let first = self.first_bg.get(backdrop.clone(), || {
                crate::bind(device, &self.down_bgl, [crate::tv(backdrop), rune_gpu::BindingResource::Sampler(&self.sampler)])
            });
            for k in 0..plan.count {
                let [sx, sy, sw, sh] = plan.rects[k];
                // `LoadOp::Clear` skips loading prior mip contents on tile GPUs; `set_scissor_rect`
                // restricts 13-tap shading to `plan.rects[k]` and top-down padding keeps taps inside.
                let mut pass = Self::pass(encoder, &pyr.levels[k], "glass pyramid");
                pass.set_pipeline(&self.down);
                pass.set_scissor_rect(sx, sy, sw, sh);
                pass.set_bind_group(0, if k == 0 { first } else { &pyr.down_bgs[k - 1] }, &[]);
                pass.draw(0..3, 0..1);
            }
        }
        let pyramid_view = self.pyramid.as_ref().map_or(&self.dummy, |p| &p.view);
        let bg = self.bg.get([backdrop.clone(), fluence.clone()], || {
            crate::bind(
                device,
                &self.bgl,
                [
                    self.uniform.as_entire_binding(),
                    self.glass.as_entire_binding(),
                    self.lights.as_entire_binding(),
                    crate::tv(backdrop),
                    crate::tv(pyramid_view),
                    crate::tv(fluence),
                    rune_gpu::BindingResource::Sampler(&self.sampler),
                ],
            )
        });
        let mut pass = Self::pass(encoder, target, "glass");
        pass.set_pipeline(&self.pipe);
        pass.set_bind_group(0, bg, &[]);
        pass.draw(0..3, 0..1);
        Ok(())
    }

    /// Draw `backdrop` (the lit frame, linear, filterable) with all `glass` slabs and `lights`
    /// over it into `target` (a different texture), preserving slice order.
    /// `fluence` is the GI's fluence ([`crate::Inspect::fluence`]), or any black texture.
    ///
    /// Storage buffers grow on demand up to [`Self::max_glass`] and [`Self::max_lights`] instead
    /// of silently discarding slabs or lights.
    ///
    /// # Panics
    ///
    /// Panics if `glass.len() > self.max_glass()` or `lights.len() > self.max_lights()`. Use
    /// [`Self::try_render`] to handle capacity overflow without panicking.
    #[allow(clippy::too_many_arguments)]
    pub fn render(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        encoder: &mut rune_gpu::CommandEncoder,
        glass: &[Glass],
        lights: &[GlassLight],
        settings: GlassSettings,
        backdrop: &rune_gpu::TextureView,
        fluence: &rune_gpu::TextureView,
        target: &rune_gpu::TextureView,
    ) {
        if let Err(err) = self.try_render(device, queue, encoder, glass, lights, settings, backdrop, fluence, target) {
            capacity_panic(&err);
        }
    }
}

/// Out-of-line panic for [`GlassRenderer::render`], so the formatting stays off its hot path;
/// `#[track_caller]` still reports the `render` call site.
#[cold]
#[inline(never)]
#[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
fn capacity_panic(err: &GlassCapacityError) -> ! {
    panic!("{err}");
}

#[cfg(test)]
#[path = "glass_tests.rs"]
mod tests;

#[cfg(test)]
mod scissor_tests {
    use super::{Glass, LEVELS, MipScissors, compute_mip_scissors, pyramid_mip_dims};

    fn assert_monotonic(plan: MipScissors, dims: &[(u32, u32)]) {
        assert!((1..=dims.len()).contains(&plan.count));
        for k in 0..plan.count {
            let [x, y, w, h] = plan.rects[k];
            let (mw, mh) = dims[k];
            assert!(w >= 1 && h >= 1 && x + w <= mw && y + h <= mh, "mip {k} out of bounds");
        }
        for k in 1..plan.count {
            let [dx, dy, dw_s, dh_s] = plan.rects[k];
            let [sx, sy, sw_s, sh_s] = plan.rects[k - 1];
            let (dw, dh) = dims[k];
            let (sw, sh) = dims[k - 1];
            for (d0, d1, d_len, s0, s1, s_len) in [
                (dx, dx + dw_s - 1, dw, sx, sx + sw_s - 1, sw),
                (dy, dy + dh_s - 1, dh, sy, sy + sh_s - 1, sh),
            ] {
                for ix in [d0, d1] {
                    let uv = (ix as f32 + 0.5) / d_len as f32;
                    let step = 1.0f32 / s_len as f32;
                    for off in [-2.0f32, -1.0, 0.0, 1.0, 2.0] {
                        let tc = (uv + step * off) * s_len as f32 - 0.5;
                        let lo = (tc.floor() as i64).clamp(0, i64::from(s_len - 1)) as u32;
                        let hi = (tc.ceil() as i64).clamp(0, i64::from(s_len - 1)) as u32;
                        assert!(lo >= s0 && hi <= s1, "mip {k} tap leaked outside mip {}", k - 1);
                    }
                }
            }
        }
    }

    #[test]
    fn empty_inactive_offscreen_and_degenerate_slabs_return_none() {
        let dims = pyramid_mip_dims(1920, 1080);
        assert!(compute_mip_scissors(&[], 1920, 1080, &dims).is_none());
        let ok = Glass::rounded(40.0, 40.0, 120.0, 60.0, 12.0);
        assert!(compute_mip_scissors(&[ok], 0, 1080, &dims).is_none());
        assert!(compute_mip_scissors(&[ok], 1920, 0, &dims).is_none());
        assert!(compute_mip_scissors(&[ok], 1920, 1080, &[]).is_none());
        let inactive = [
            ok.presence(0.0),
            ok.presence(-0.0),
            ok.presence(-1.0),
            ok.presence(f32::NAN),
            Glass::rounded(-200.0, 40.0, 100.0, 60.0, 8.0),
            Glass::rounded(2000.0, 40.0, 100.0, 60.0, 8.0),
            Glass::rounded(40.0, 1200.0, 100.0, 60.0, 8.0),
            Glass::rounded(f32::NAN, 40.0, 100.0, 60.0, 8.0),
            Glass::rounded(40.0, f32::NAN, 100.0, 60.0, 8.0),
            Glass::rounded(40.0, 40.0, f32::NAN, 60.0, 8.0),
            Glass::rounded(40.0, 40.0, 100.0, f32::NAN, 8.0),
            Glass::rounded(40.0, 40.0, -10.0, 60.0, 8.0),
            Glass::rounded(40.0, 40.0, 100.0, -10.0, 8.0),
            ok.union([0.0, 0.0, f32::NAN, 20.0], 4.0, 8.0, 0.5),
        ];
        for s in inactive {
            assert!(compute_mip_scissors(&[s], 1920, 1080, &dims).is_none());
        }
        assert!(compute_mip_scissors(&inactive, 1920, 1080, &dims).is_none());
        let mixed = [inactive[0], inactive[7], ok, inactive[11]];
        assert_eq!(
            compute_mip_scissors(&mixed, 1920, 1080, &dims),
            compute_mip_scissors(&[ok], 1920, 1080, &dims),
        );
    }

    #[test]
    fn mip_scissors_are_top_down_monotonic_and_cull_4k_pill() {
        for &(w, h) in &[(1, 1), (2, 2), (101, 77), (127, 95), (160, 90), (1280, 720), (3840, 2160)] {
            let dims = pyramid_mip_dims(w, h);
            let cases = [
                Glass::rounded(w as f32 * 0.4, h as f32 * 0.4, 240.0, 80.0, 20.0),
                Glass::rounded(20.0_f32.min(w as f32 * 0.2), 20.0_f32.min(h as f32 * 0.2), 240.0, 80.0, 20.0)
                    .thickness(16.0)
                    .gap(0.0)
                    .frost(0.5),
                Glass::rounded(500.0_f32.min(w as f32 * 0.5), 300.0_f32.min(h as f32 * 0.5), 80.0, 40.0, 10.0)
                    .thickness(300.0)
                    .frost(1.0),
                Glass::rounded(10.0_f32.min(w as f32 * 0.2), 10.0_f32.min(h as f32 * 0.2), 40.0, 40.0, 8.0)
                    .union([60.0, 20.0, 40.0, 40.0], 8.0, 16.0, 0.5),
            ];
            for slab in cases {
                let plan = compute_mip_scissors(&[slab], w, h, &dims).expect("active slab");
                assert_monotonic(plan, &dims);
            }
        }
        let dims = pyramid_mip_dims(3840, 2160);
        let full: u64 = dims.iter().map(|&(w, h)| u64::from(w) * u64::from(h)).sum();
        assert_eq!(full, 2_764_500);
        let pill = Glass::rounded(1800.0, 1000.0, 240.0, 80.0, 20.0).frost(0.5);
        let plan = compute_mip_scissors(&[pill], 3840, 2160, &dims).expect("pill");
        let used: u64 = plan.rects[..plan.count].iter().map(|&[_, _, w, h]| u64::from(w) * u64::from(h)).sum();
        assert_eq!(plan.count, 5);
        assert!(used * 8 < full, "expected >8x fill cut at 4K, got {used}/{full}");
        let wide = compute_mip_scissors(&[pill.union([2200.0, 1000.0, 100.0, 80.0], 10.0, 16.0, 0.5)], 3840, 2160, &dims)
            .expect("union");
        assert_monotonic(wide, &dims);
        assert!(wide.rects[0][2] > plan.rects[0][2], "union should widen mip-0 scissor");
        let deep = pill.thickness(300.0).frost(1.0);
        assert_eq!(compute_mip_scissors(&[deep], 3840, 2160, &dims).expect("deep").count, LEVELS as usize);
        let fallback = compute_mip_scissors(&[pill.ior(0.5)], 3840, 2160, &dims).expect("fallback");
        assert_eq!(fallback.count, LEVELS as usize);
        assert_eq!(fallback.rects[0], [0, 0, dims[0].0, dims[0].1]);
    }

    #[test]
    fn continuous_corner_overshoot_and_degenerate_shapes_stay_covered() {
        let dims = pyramid_mip_dims(3840, 2160);
        // `sd_continuous` bulges ~1.24 px past the right edge at r = -800 (d ≈ 0.269 at (0.5, 1222.5)).
        let bulge = Glass::rounded(-2501.0, 0.0, 2500.0, 2500.0, -800.0).thickness(0.0).gap(0.0).frost(1.0);
        let plan = compute_mip_scissors(&[bulge], 3840, 2160, &dims).expect("continuous bulge must not cull");
        assert_monotonic(plan, &dims);
        let [x, y, w, h] = plan.rects[0];
        assert!(x == 0 && w >= 1 && y <= 611 && y + h > 611, "mip-0 scissor missed (0, 1222): {:?}", plan.rects[0]);

        // Continuous-corner overshoot on union B with offscreen A.
        let off = Glass::rounded(-500.0, -500.0, 100.0, 100.0, 8.0).thickness(0.0).gap(0.0).frost(1.0);
        let b_bulge = off.union([-2501.0, 0.0, 2500.0, 2500.0], -800.0, 0.0, 1.0);
        let b_plan = compute_mip_scissors(&[b_bulge], 3840, 2160, &dims).expect("union B continuous bulge");
        assert_monotonic(b_plan, &dims);

        // Zero-height union B (`b.w > 0`) with offscreen A produces antialiased coverage along B.
        let thin_b = off.union([40.0, 100.5, 120.0, 0.0], 12.0, 8.0, 1.0);
        let tb = compute_mip_scissors(&[thin_b], 3840, 2160, &dims).expect("zero-height union B must not cull");
        assert_monotonic(tb, &dims);
        let [tx, ty, tw, th] = tb.rects[0];
        assert!(tx <= 20 && tx + tw >= 80 && ty <= 50 && ty + th >= 51, "mip-0 missed union B: {:?}", tb.rects[0]);

        // Degenerate zero-width and shallow-negative A (`d < 0.5`) stay conservatively covered.
        for deg in [
            Glass::rounded(40.0, 40.0, 0.0, 60.0, 8.0),
            Glass::rounded(40.0, 40.0, 100.0, -0.5, 8.0),
            off.union([40.0, 100.5, 120.0, -0.5], 12.0, 8.0, 1.0),
            Glass::rounded(40.0, 40.0, 120.0, 60.0, 12.0).union([40.0, 40.0, 20.0, f32::NAN], 4.0, 8.0, 0.5),
            Glass::rounded(40.0, 40.0, 120.0, 60.0, 12.0).union([f32::NAN, 0.0, 20.0, 20.0], 4.0, 8.0, 0.5),
        ] {
            let dp = compute_mip_scissors(&[deg], 3840, 2160, &dims).expect("degenerate visible slab");
            assert_eq!(dp.count, LEVELS as usize);
            assert_eq!(dp.rects[0], [0, 0, dims[0].0, dims[0].1]);
        }
    }
}
