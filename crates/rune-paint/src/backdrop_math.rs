//! Pure backdrop-blur pyramid geometry, Jimenez 13-tap downsample kernel, colour-matrix filter
//! descriptor, and bounded `El::effect_backdrop` coalescing helpers shared between `rune-paint`,
//! `rune-render`, and the CPU software rasterizer with zero GPU dependencies.

#![forbid(unsafe_code)]

use std::hash::{Hash, Hasher};
use std::mem::offset_of;

use rune_core::{SmallBuf, SmallVec};

use crate::{Instance, Kind, shader_consts};

/// Initial uniform-slot capacity for backdrop blurs in a frame. Frames with more blurred
/// elements grow the buffer so every blurred element blurs, matching CSS `backdrop-filter`.
pub const MAX_BACKDROP_BLURS: usize = 4;

/// Pyramid levels below the backdrop, the first at half resolution.
pub const MIPS: u32 = 7;

/// Uniform slot stride: the largest `min_uniform_buffer_offset_alignment` WebGPU allows.
pub const SLOT: u64 = 256;

/// Uniform slots per record: one per level for passes that read the pyramid, then the first
/// down pass, which reads the backdrop.
pub const SLOTS: usize = MIPS as usize + 1;

/// Pyramid sizes are multiples of this many half-resolution texels, so every level halves
/// exactly and small changes in a region's size don't reallocate.
pub const STEP: u32 = 1 << (MIPS - 1);

/// Standard deviation in device pixels of the pyramid's blur when its up chain starts at level
/// `n` at full weight (`n = 0`: the half-resolution downsample alone). Measured from the
/// filters' line spread; each level doubles it, and a crossfade mixes variances linearly.
pub const SIGMAS: [f32; MIPS as usize] = [1.58, 4.53, 9.62, 19.51, 39.15, 78.36, 156.2];

/// Jimenez 13-tap downsample kernel (`backdrop_blur.wgsl::fs_down`), summing with the canonical
/// weights derived into `shader_consts` and preserving negative wide-gamut and `> 1.0`
/// extended-range float channels without clamping.
///
/// Tap order `[a, b, c, d, e, f, g, h, i, j, k, l, m]`:
/// - Row `-2`: `a (-2,-2)`, `b (0,-2)`, `c (+2,-2)`
/// - Row `-1`: `d (-1,-1)`, `e (+1,-1)`
/// - Row `0`:  `f (-2, 0)`, `g (0, 0)`, `h (+2, 0)`
/// - Row `+1`: `i (-1,+1)`, `j (+1,+1)`
/// - Row `+2`: `k (-2,+2)`, `l (0,+2)`, `m (+2,+2)`
#[inline]
pub fn jimenez_down13(taps: [[f32; 4]; 13]) -> [f32; 4] {
    let [a, b, c, d, e, f, g, h, i, j, k, l, m] = taps;
    let inner = shader_consts::BACKDROP_DOWN_INNER_WEIGHT;
    let outer = shader_consts::BACKDROP_DOWN_OUTER_WEIGHT;
    std::array::from_fn(|ch| {
        (d[ch] + e[ch] + i[ch] + j[ch]) * inner
            + (a[ch] + b[ch] + g[ch] + f[ch]) * outer
            + (b[ch] + c[ch] + h[ch] + g[ch]) * outer
            + (f[ch] + g[ch] + l[ch] + k[ch]) * outer
            + (g[ch] + h[ch] + m[ch] + l[ch]) * outer
    })
}

/// Sentinel placed in `Instance::params[2]` on a `Kind::BackdropBlur` record carrying a
/// non-identity 5×4 sRGB [`rune_core::ColorMatrix`] vibrancy filter.
pub const BACKDROP_FILTER_PARAM: f32 = 1.0;

/// Per-record 5×4 sRGB colour-matrix filter emitted beside `Runtime::instances` for a
/// `Kind::BackdropBlur` record whose filter is non-identity.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BackdropFilterDraw {
    /// Index of the `Kind::BackdropBlur` record in the frame's `Instance` stream.
    pub instance: u32,
    /// Composed 5×4 sRGB colour matrix (always finite and non-identity).
    pub matrix: rune_core::ColorMatrix,
    /// Canonical bitwise hash of `matrix`, packed into `Instance::uv` so instance diffing
    /// detects any filter change automatically.
    pub state_hash: u64,
}

impl BackdropFilterDraw {
    /// Builds a normalized `BackdropFilterDraw` for `instance` and `matrix`.
    #[inline]
    pub fn new(instance: u32, matrix: rune_core::ColorMatrix) -> Self {
        let matrix = matrix.canonicalize();
        let mut h = rune_motion::Fx::default();
        matrix.hash(&mut h);
        Self {
            instance,
            matrix,
            state_hash: h.finish(),
        }
    }
}

/// Uniform block bound at `@group(1) @binding(2)` by the filtered backdrop composite shader:
/// pyramid placement plus the 5×4 sRGB [`rune_core::ColorMatrix`] packed as six 16-byte
/// std140/WGSL `vec4<f32>` fields (96 bytes total, fits inside one 256-byte [`SLOT`]).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BackdropCompositeUniform {
    /// Where the pyramid sits, in window device pixels: origin `xy`, extent `zw`.
    pub place: [f32; 4],
    /// Row 0 linear weights `[m00, m01, m02, m03]` (R output).
    pub r_row: [f32; 4],
    /// Row 1 linear weights `[m10, m11, m12, m13]` (G output).
    pub g_row: [f32; 4],
    /// Row 2 linear weights `[m20, m21, m22, m23]` (B output).
    pub b_row: [f32; 4],
    /// Row 3 linear weights `[m30, m31, m32, m33]` (A output).
    pub a_row: [f32; 4],
    /// Constant offsets `[m04, m14, m24, m34]`.
    pub bias: [f32; 4],
}

const _: () = {
    assert!(std::mem::size_of::<BackdropCompositeUniform>() == 96);
    assert!(std::mem::size_of::<BackdropCompositeUniform>() <= SLOT as usize);
    assert!(std::mem::align_of::<BackdropCompositeUniform>() <= 16);
    assert!(offset_of!(BackdropCompositeUniform, place) == 0);
    assert!(offset_of!(BackdropCompositeUniform, r_row) == 16);
    assert!(offset_of!(BackdropCompositeUniform, g_row) == 32);
    assert!(offset_of!(BackdropCompositeUniform, b_row) == 48);
    assert!(offset_of!(BackdropCompositeUniform, a_row) == 64);
    assert!(offset_of!(BackdropCompositeUniform, bias) == 80);
};

impl BackdropCompositeUniform {
    /// Packs `place` and a 5×4 row-major [`rune_core::ColorMatrix`] into the std140/WGSL uniform
    /// layout.
    #[inline]
    pub fn from_matrix(place: [f32; 4], matrix: rune_core::ColorMatrix) -> Self {
        let m = matrix.to_array();
        Self {
            place,
            r_row: [m[0], m[1], m[2], m[3]],
            g_row: [m[5], m[6], m[7], m[8]],
            b_row: [m[10], m[11], m[12], m[13]],
            a_row: [m[15], m[16], m[17], m[18]],
            bias: [m[4], m[9], m[14], m[19]],
        }
    }

    /// Returns `true` when row 3 leaves alpha unchanged (`a' == a`), so an opaque target can
    /// composite in a single `SourceOver` draw instead of `erase + add`.
    #[inline]
    pub fn preserves_alpha(&self) -> bool {
        self.a_row == [0.0, 0.0, 0.0, 1.0] && self.bias[3] == 0.0
    }
}

/// The up chain's start level `n` (`1..=top`) and the share of level `n` that gives `sigma`.
pub fn levels(sigma: f32, top: usize) -> (usize, f32) {
    let top = top.clamp(1, SIGMAS.len() - 1);
    let sigma = sigma.clamp(SIGMAS[0], SIGMAS[top]);
    let n = (1..=top).find(|&n| sigma <= SIGMAS[n]).unwrap_or(top);
    let (a, b) = (SIGMAS[n - 1], SIGMAS[n]);
    (
        n,
        ((sigma * sigma - a * a) / (b * b - a * a)).clamp(0.0, 1.0),
    )
}

/// Planned pyramid geometry for one `KIND_BACKDROP_BLUR` record, shared with `cpu_boot::backdrop`.
#[derive(Clone, Copy, Debug)]
pub struct Plan {
    /// The up chain starts at this level (at least 1), mixing `share` of it with the finer level.
    pub levels: usize,
    pub share: f32,
    /// Window device pixels blurred: the rect plus the blur's reach, inside the viewport.
    pub region: [f32; 4],
    /// The pyramid's window origin, aligned to a texel of level `levels`.
    pub origin: [f32; 2],
    /// Minimum level-0 pyramid size in half-resolution texels (a positive multiple of [`STEP`]).
    pub size: [u32; 2],
}

/// Plans one backdrop blur record's region, aligned origin, start level and minimum pyramid size,
/// or returns `None` when its region is empty or non-finite.
pub fn plan_region(i: &Instance, viewport: (u32, u32)) -> Option<Plan> {
    let sigma = i.params[0];
    if !sigma.is_finite() || !i.rect.iter().all(|v| v.is_finite()) {
        return None;
    }
    let (n, share) = levels(sigma, MIPS as usize - 1);
    let reach = sigma.clamp(0.0, SIGMAS[n]) * 3.0 + 2.0;
    let v = [viewport.0 as f32, viewport.1 as f32];
    let region = [
        (i.rect[0] - reach).max(0.0),
        (i.rect[1] - reach).max(0.0),
        (i.rect[0] + i.rect[2] + reach).min(v[0]),
        (i.rect[1] + i.rect[3] + reach).min(v[1]),
    ];
    if !(region[2] > region[0] && region[3] > region[1]) {
        return None;
    }
    // On level n's texel grid, so the blur stays put while content scrolls under it.
    let align = (2u32 << n) as f32;
    let origin = [
        (region[0] / align).floor() * align,
        (region[1] / align).floor() * align,
    ];
    let size = [0, 1].map(|k| {
        ((((region[k + 2] - origin[k]) / 2.0).ceil() as u32).next_multiple_of(STEP)).max(STEP)
    });
    Some(Plan {
        levels: n,
        share,
        region,
        origin,
        size,
    })
}

/// Conservative source-pixel reach `[x0, y0, x1, y1]` sampled by a `Kind::BackdropBlur` (`+3σ + 2`
/// expanded to integer pixel edges plus a `1 px` bilinear-clamp guard), without clamping to the
/// window viewport so isolated offscreen layers and pose-only disjointness checks stay sound.
#[inline]
pub fn blur_source_reach(inst: &Instance) -> Option<[f32; 4]> {
    let sigma = inst.params[0];
    let r = inst.rect;
    if !sigma.is_finite() || !r.iter().all(|v| v.is_finite()) {
        return None;
    }
    let reach = sigma.max(0.0) * 3.0 + 2.0;
    let rx0 = r[0].min(r[0] + r[2]);
    let rx1 = r[0].max(r[0] + r[2]);
    let ry0 = r[1].min(r[1] + r[3]);
    let ry1 = r[1].max(r[1] + r[3]);
    let out = [
        (rx0 - reach).floor() - 1.0,
        (ry0 - reach).floor() - 1.0,
        (rx1 + reach).ceil() + 1.0,
        (ry1 + reach).ceil() + 1.0,
    ];
    out.iter().all(|v| v.is_finite()).then_some(out)
}

/// Inclusive-start, exclusive-end texel bounds `(x0, y0, x1, y1)` of pyramid level `m` covering
/// `region` plus two texels on each side (the reach of its taps into the next level), clamped to
/// the level's dimensions.
pub fn level_scissor(
    region: [f32; 4],
    origin: [f32; 2],
    pyramid: [u32; 2],
    m: usize,
) -> (u32, u32, u32, u32) {
    if m >= 31 {
        return (0, 0, 1, 1);
    }
    let k = (2u32 << m) as f32;
    let (w, h) = ((pyramid[0] >> m).max(1), (pyramid[1] >> m).max(1));
    let x = (((region[0] - origin[0]) / k).floor() as u32)
        .saturating_sub(2)
        .min(w - 1);
    let y = (((region[1] - origin[1]) / k).floor() as u32)
        .saturating_sub(2)
        .min(h - 1);
    let r = (((region[2] - origin[0]) / k).ceil() as u32)
        .saturating_add(2)
        .min(w);
    let b = (((region[3] - origin[1]) / k).ceil() as u32)
        .saturating_add(2)
        .min(h);
    (x, y, r.max(x + 1), b.max(y + 1))
}

/// How a `Kind::Layer` record encountered between two blurs or effect slots executes inside their
/// pass.
#[derive(Clone, Copy, Debug)]
pub enum LayerStep {
    /// Hidden, empty, or missing target: draws nothing through `end` inclusive.
    Skip { end: u32 },
    /// Draws its children directly into the enclosing pass.
    Inline,
    /// Rendered earlier into its own offscreen target; composites only `bounds` into this pass.
    Composite { end: u32, bounds: [f32; 4] },
    /// Non-finite or unresolvable layer scope: conservatively breaks the batch.
    Barrier,
}

/// Conservative write-bounds summary of an instance span `[start, end)` between two barriers.
#[derive(Clone, Copy, Debug)]
pub struct GapSummary {
    pub start: u32,
    pub end: u32,
    pub barrier: bool,
    pub bounds: Option<[f32; 4]>,
}

/// NaN-safe half-open axis-aligned rectangle overlap test: returns `true` when any coordinate is
/// non-finite so degenerate records conservatively stay unbatched.
#[inline]
pub fn rects_overlap(a: [f32; 4], b: [f32; 4]) -> bool {
    !(a[2] <= b[0] || a[0] >= b[2] || a[3] <= b[1] || a[1] >= b[3])
}

#[inline]
fn union_rect(cur: Option<[f32; 4]>, r: [f32; 4]) -> [f32; 4] {
    match cur {
        Some(c) => [c[0].min(r[0]), c[1].min(r[1]), c[2].max(r[2]), c[3].max(r[3])],
        None => r,
    }
}

enum WriteBounds {
    Empty,
    Rect([f32; 4]),
    Barrier,
}

fn instance_write_bounds(inst: &Instance) -> WriteBounds {
    match inst.kind() {
        Some(Kind::LayerEnd) => return WriteBounds::Empty,
        Some(Kind::Effect) => return WriteBounds::Barrier,
        _ => {}
    }
    let Some((x0, y0, x1, y1)) = inst.damage_quad_bounds() else {
        return WriteBounds::Empty;
    };
    let c = inst.clip;
    if !(x0.is_finite()
        && y0.is_finite()
        && x1.is_finite()
        && y1.is_finite()
        && c[0].is_finite()
        && c[1].is_finite()
        && c[2].is_finite()
        && c[3].is_finite())
    {
        return WriteBounds::Barrier;
    }
    let pad = 1.0;
    let ix0 = (x0 - pad).max(c[0] - pad);
    let iy0 = (y0 - pad).max(c[1] - pad);
    let ix1 = (x1 + pad).min(c[2] + pad);
    let iy1 = (y1 + pad).min(c[3] + pad);
    if !(ix1 > ix0 && iy1 > iy0) {
        return WriteBounds::Empty;
    }
    WriteBounds::Rect([ix0, iy0, ix1, iy1])
}

/// Summarizes conservative write bounds and barrier presence across `instances[start..end]`.
#[inline]
pub fn summarize_gap(start: u32, end: u32, instances: &[Instance], surfaces: &[u32], layer_at: &impl Fn(u32) -> Option<LayerStep>) -> GapSummary {
    summarize_gap_dyn(start, end, instances, surfaces, layer_at)
}

/// Walks top-level draws across `instances[idx..end]`, returning `true` on any barrier (including
/// `Kind::BackdropBlur` when `reject_blur` is set) or when `on_write` requests an early stop.
#[inline]
fn walk_gap_writes(mut idx: u32, end: u32, reject_blur: bool, instances: &[Instance], layer_at: &dyn Fn(u32) -> Option<LayerStep>, mut on_write: impl FnMut(u32, [f32; 4]) -> bool) -> bool {
    while idx < end {
        let Some(inst) = instances.get(idx as usize) else { return true };
        match inst.kind() {
            Some(Kind::Layer) => match layer_at(idx) {
                Some(LayerStep::Skip { end: le }) if le >= idx => idx = le.saturating_add(1),
                Some(LayerStep::Inline) => idx += 1,
                Some(LayerStep::Composite { end: le, bounds: lb }) if le >= idx => {
                    if !lb.iter().all(|v| v.is_finite()) {
                        return true;
                    }
                    if lb[2] > lb[0] && lb[3] > lb[1] && on_write(idx, lb) {
                        return true;
                    }
                    idx = le.saturating_add(1);
                }
                _ => return true,
            },
            Some(Kind::BackdropBlur) if reject_blur => return true,
            _ => {
                match instance_write_bounds(inst) {
                    WriteBounds::Empty => {}
                    WriteBounds::Rect(r) if on_write(idx, r) => return true,
                    WriteBounds::Rect(_) => {}
                    WriteBounds::Barrier => return true,
                }
                idx += 1;
            }
        }
    }
    false
}

fn summarize_gap_dyn(start: u32, end: u32, instances: &[Instance], surfaces: &[u32], layer_at: &dyn Fn(u32) -> Option<LayerStep>) -> GapSummary {
    if surfaces.iter().any(|&before| before > start && before <= end) {
        return GapSummary { start, end, barrier: true, bounds: None };
    }
    let mut bounds = None;
    let barrier = walk_gap_writes(start, end, false, instances, layer_at, |_, r| {
        bounds = Some(union_rect(bounds, r));
        false
    });
    GapSummary { start, end, barrier, bounds: if barrier { None } else { bounds } }
}

fn scan_gap_range(idx: u32, end: u32, region_px: [f32; 4], instances: &[Instance], layer_at: &dyn Fn(u32) -> Option<LayerStep>) -> bool {
    walk_gap_writes(idx, end, false, instances, layer_at, |_, r| rects_overlap(r, region_px))
}

/// Returns `true` when `gap` is a barrier or contains a draw touching `region_px`.
#[inline]
pub fn gap_touches_region(gap: GapSummary, region_px: [f32; 4], instances: &[Instance], layer_at: &impl Fn(u32) -> Option<LayerStep>) -> bool {
    gap_touches_region_dyn(gap, region_px, instances, layer_at)
}

fn gap_touches_region_dyn(gap: GapSummary, region_px: [f32; 4], instances: &[Instance], layer_at: &dyn Fn(u32) -> Option<LayerStep>) -> bool {
    if gap.barrier { return true; }
    let Some(union) = gap.bounds else { return false };
    rects_overlap(union, region_px) && scan_gap_range(gap.start, gap.end, region_px, instances, layer_at)
}

/// Maximum bounded `El::effect_backdrop_coalesce(true)` slots grouped into one shared pass split
/// (matching `MAX_BATCH_MEMBERS`).
pub const MAX_EFFECT_BACKDROP_BATCH: usize = 32;

#[inline]
fn canonicalize_f32(v: f32) -> f32 {
    if v == 0.0 { 0.0 } else { v }
}

/// Sparse per-slot configuration emitted beside `Runtime::instances` for opted-in bounded
/// `El::effect_backdrop(true)` slots.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EffectBackdropDraw {
    /// Index of the `Kind::Effect` record in the frame's `Instance` stream.
    pub at: u32,
    /// Optional explicit screen-space (window device-pixel) bounding rectangle `[x0, y0, x1, y1]`
    /// resolved from `El::effect_backdrop_rect` plus `effect_bleed`. When `None`, the slot's own
    /// `instance.rect` expanded by `instance.params[2]` (`effect_bleed`) is used.
    pub rect_px: Option<[f32; 4]>,
    /// Opts this bounded slot into disjoint-batch pass-split coalescing with adjacent opted-in
    /// bounded slots in the same render pass (`El::effect_backdrop_coalesce(true)`).
    pub coalesce: bool,
}

impl EffectBackdropDraw {
    /// Builds a bounded backdrop configuration for the slot at instance index `at`.
    #[inline]
    pub fn new(at: u32, rect_px: Option<[f32; 4]>, coalesce: bool) -> Self {
        let rect_px = rect_px.map(|r| {
            if r.iter().all(|v| v.is_finite()) && r[2] > r[0] && r[3] > r[1] {
                r.map(canonicalize_f32)
            } else {
                [0.0; 4]
            }
        });
        Self {
            at,
            rect_px,
            coalesce,
        }
    }

    /// Bounded to the slot's own `rect + effect_bleed`, unbatched.
    #[inline]
    pub const fn bounded(at: u32) -> Self {
        Self {
            at,
            rect_px: None,
            coalesce: false,
        }
    }

    /// Bounded to the slot's own `rect + effect_bleed`, opted into disjoint-batch coalescing.
    #[inline]
    pub const fn coalesced(at: u32) -> Self {
        Self {
            at,
            rect_px: None,
            coalesce: true,
        }
    }

    /// Bounded to an explicit screen-space device-pixel rectangle `[x0, y0, x1, y1]`.
    #[inline]
    pub fn with_rect(at: u32, rect_px: [f32; 4], coalesce: bool) -> Self {
        Self::new(at, Some(rect_px), coalesce)
    }

    /// Translates any explicit `rect_px` by `(dx, dy)` window device pixels (used by isolated
    /// `ScaledPaint` / `SubtreeCapture` origin translation).
    #[inline]
    pub fn translate(&mut self, dx: f32, dy: f32) {
        if let Some(r) = &mut self.rect_px {
            r[0] = canonicalize_f32(r[0] + dx);
            r[1] = canonicalize_f32(r[1] + dy);
            r[2] = canonicalize_f32(r[2] + dx);
            r[3] = canonicalize_f32(r[3] + dy);
        }
    }
}

/// Planned coalescing batch assignment for one `Kind::Effect` slot (only emitted for slots
/// belonging to a multi-slot batch of 2 or more members).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlannedEffectBackdrop {
    pub at: u32,
    pub batch: u32,
}

/// Sparse per-frame side-table and batch plan for bounded effect backdrops.
/// Zero allocations when no slot opts into bounded backdrop copies.
#[derive(Default)]
pub struct EffectBackdropState {
    pub pending: Vec<EffectBackdropDraw>,
    pub planned: Vec<PlannedEffectBackdrop>,
}

impl EffectBackdropState {
    /// Returns the currently allocated Rust-heap capacity of `pending` and `planned` in bytes.
    #[inline]
    pub fn heap_bytes(&self) -> usize {
        self.pending
            .capacity()
            .saturating_mul(std::mem::size_of::<EffectBackdropDraw>())
            .saturating_add(
                self.planned
                    .capacity()
                    .saturating_mul(std::mem::size_of::<PlannedEffectBackdrop>()),
            )
    }
}

/// Computes the unclipped non-empty window device-pixel bounds `[x0, y0, x1, y1]` for a bounded
/// `Kind::Effect` slot, or `None` when coordinates are non-finite or the rectangle is empty
/// (`x1 <= x0 || y1 <= y0`).
#[inline]
pub fn slot_unclipped_rect_px(instance: &Instance, draw: &EffectBackdropDraw) -> Option<[f32; 4]> {
    let raw = match draw.rect_px {
        Some(r) => r,
        None => {
            let bleed = if instance.params[2].is_finite() {
                instance.params[2].max(0.0)
            } else {
                0.0
            };
            let r = instance.rect;
            [
                r[0] - bleed,
                r[1] - bleed,
                r[0] + r[2].max(0.0) + bleed,
                r[1] + r[3].max(0.0) + bleed,
            ]
        }
    };
    (raw.iter().all(|v| v.is_finite()) && raw[2] > raw[0] && raw[3] > raw[1]).then_some(raw)
}

/// Resolves an effect slot's target-local draw scissor `[x, y, w, h]` and optional window
/// device-pixel backdrop copy rectangle `[x0, y0, x1, y1]`.
pub fn slot_scissor(
    instance: &Instance,
    draw: Option<&EffectBackdropDraw>,
    origin: [f32; 2],
    size: [u32; 2],
    outer: Option<[u32; 4]>,
    bound: Option<[u32; 4]>,
) -> Option<([u32; 4], Option<[f32; 4]>)> {
    let c = instance.clip;
    if !c.iter().all(|v| v.is_finite()) || !origin.iter().all(|v| v.is_finite()) {
        return None;
    }
    let edge = |v: f32, o: f32, max: u32| ((v - o).clamp(0.0, max as f32) as u32).min(max);
    let (mut x0, mut y0) = (
        edge(c[0].floor(), origin[0], size[0]),
        edge(c[1].floor(), origin[1], size[1]),
    );
    let (mut x1, mut y1) = (
        edge(c[2].ceil(), origin[0], size[0]),
        edge(c[3].ceil(), origin[1], size[1]),
    );
    for [ox, oy, ow, oh] in [outer, bound].into_iter().flatten() {
        (x0, y0, x1, y1) = (
            x0.max(ox),
            y0.max(oy),
            x1.min(ox.saturating_add(ow)),
            y1.min(oy.saturating_add(oh)),
        );
    }
    if x1 <= x0 || y1 <= y0 {
        return None;
    }
    if instance.params[0] != 0.0
        && let Some(d) = draw
    {
        let unclipped = slot_unclipped_rect_px(instance, d)?;
        let bx0 = edge(unclipped[0].floor(), origin[0], size[0]);
        let by0 = edge(unclipped[1].floor(), origin[1], size[1]);
        let bx1 = edge(unclipped[2].ceil(), origin[0], size[0]);
        let by1 = edge(unclipped[3].ceil(), origin[1], size[1]);
        x0 = x0.max(bx0);
        y0 = y0.max(by0);
        x1 = x1.min(bx1);
        y1 = y1.min(by1);
        if x1 <= x0 || y1 <= y0 {
            return None;
        }
        let copy_px = [
            origin[0].floor() + x0 as f32,
            origin[1].floor() + y0 as f32,
            origin[0].ceil() + x1 as f32,
            origin[1].ceil() + y1 as f32,
        ];
        return Some(([x0, y0, x1 - x0, y1 - y0], Some(copy_px)));
    }
    Some(([x0, y0, x1 - x0, y1 - y0], None))
}

/// One bounded backdrop effect slot candidate fed into [`plan_effect_backdrop_batches`].
#[derive(Clone, Copy, Debug)]
pub struct EffectBackdropInput {
    pub at: u32,
    pub target: Option<usize>,
    /// Integer-snapped window device-pixel copy/draw rectangle `[x0, y0, x1, y1]`.
    pub region_px: [f32; 4],
    pub coalesce: bool,
}

const EFFECT_GAP_INLINE_CAP: usize = 8;
const EFFECT_GAP_BUCKETS: usize = 8;

/// Private single-pass summary for an effect-backdrop gap, storing exact inline write rects up to
/// [`EFFECT_GAP_INLINE_CAP`] or index-partitioned bucket union boxes with each bucket's first
/// top-level write index (`u32::MAX` when empty) so [`GapSummary`] keeps its four-field layout.
#[derive(Clone, Copy)]
enum IndexedEffectGap {
    Barrier,
    Empty,
    Inline { bounds: [f32; 4], rects: [[f32; 4]; EFFECT_GAP_INLINE_CAP], len: u8 },
    Buckets { start: u32, end: u32, bounds: [f32; 4], boxes: [[f32; 4]; EFFECT_GAP_BUCKETS], first: [u32; EFFECT_GAP_BUCKETS] },
}

fn summarize_effect_gap(prev_at: u32, next_at: u32, instances: &[Instance], surfaces: &[u32], layer_at: &dyn Fn(u32) -> Option<LayerStep>) -> IndexedEffectGap {
    let start = prev_at.saturating_add(1);
    if start > next_at || surfaces.iter().any(|&before| before > prev_at && before <= next_at) {
        return IndexedEffectGap::Barrier;
    }
    if start == next_at { return IndexedEffectGap::Empty; }
    let gap_len = u64::from(next_at - start);
    let mut bounds = None;
    let mut inline_rects = [[0.0f32; 4]; EFFECT_GAP_INLINE_CAP];
    let mut inline_idx = [0u32; EFFECT_GAP_INLINE_CAP];
    let mut inline_len = 0usize;
    let mut boxes = [[0.0f32; 4]; EFFECT_GAP_BUCKETS];
    let mut first = [u32::MAX; EFFECT_GAP_BUCKETS];
    let mut insert_bucket = |write_idx: u32, r: [f32; 4]| {
        let b = ((u64::from(write_idx - start) * EFFECT_GAP_BUCKETS as u64) / gap_len) as usize;
        if first[b] == u32::MAX {
            boxes[b] = r;
            first[b] = write_idx;
        } else {
            boxes[b] = union_rect(Some(boxes[b]), r);
        }
    };
    let barrier = walk_gap_writes(start, next_at, true, instances, layer_at, |write_idx, r| {
        bounds = Some(union_rect(bounds, r));
        if inline_len < EFFECT_GAP_INLINE_CAP {
            inline_rects[inline_len] = r;
            inline_idx[inline_len] = write_idx;
            inline_len += 1;
        } else {
            if inline_len == EFFECT_GAP_INLINE_CAP {
                for (&wi, &wr) in inline_idx.iter().zip(&inline_rects) {
                    insert_bucket(wi, wr);
                }
                inline_len = EFFECT_GAP_INLINE_CAP + 1;
            }
            insert_bucket(write_idx, r);
        }
        false
    });
    if barrier { return IndexedEffectGap::Barrier; }
    let Some(bounds) = bounds else { return IndexedEffectGap::Empty };
    if inline_len <= EFFECT_GAP_INLINE_CAP {
        IndexedEffectGap::Inline { bounds, rects: inline_rects, len: inline_len as u8 }
    } else {
        IndexedEffectGap::Buckets { start, end: next_at, bounds, boxes, first }
    }
}

fn indexed_effect_gap_touches_region(gap: &IndexedEffectGap, region_px: [f32; 4], instances: &[Instance], layer_at: &dyn Fn(u32) -> Option<LayerStep>) -> bool {
    match gap {
        IndexedEffectGap::Barrier => true,
        IndexedEffectGap::Empty => false,
        IndexedEffectGap::Inline { bounds, rects, len } => {
            rects_overlap(*bounds, region_px)
                && (*len == 1 || rects[..usize::from(*len)].iter().any(|&r| rects_overlap(r, region_px)))
        }
        IndexedEffectGap::Buckets { start, end, bounds, boxes, first } => {
            if !rects_overlap(*bounds, region_px) { return false; }
            let gap_len = u64::from(*end - *start);
            (0..EFFECT_GAP_BUCKETS).any(|b| {
                first[b] != u32::MAX
                    && rects_overlap(boxes[b], region_px)
                    && scan_gap_range(
                        first[b],
                        *start + ((b as u64 + 1) * gap_len).div_ceil(EFFECT_GAP_BUCKETS as u64) as u32,
                        region_px,
                        instances,
                        layer_at,
                    )
            })
        }
    }
}

/// Groups consecutive bounded `El::effect_backdrop_coalesce(true)` slots within each render pass
/// (`target`) into shared pass-split batches whenever every member opts into `coalesce`, their
/// integer copy rects are pairwise disjoint, and intervening draws contain no barriers or writes
/// touching any member's copy rect.
///
/// Returns groups of indices into `inputs`, sorted by each group's first member `at`.
#[inline]
pub fn plan_effect_backdrop_batches(inputs: &[EffectBackdropInput], instances: &[Instance], surfaces: &[u32], layer_at: impl Fn(u32) -> Option<LayerStep>) -> Vec<Vec<usize>> {
    let mut out = Vec::with_capacity(inputs.len());
    plan_effect_backdrop_batches_into(inputs, instances, surfaces, &layer_at, &mut |g| out.push(g.to_vec()));
    out
}

/// Streaming variant of [`plan_effect_backdrop_batches`] that invokes `on_batch` with each
/// sorted group slice in place without allocating an outer or per-group `Vec`.
pub fn plan_effect_backdrop_batches_into(inputs: &[EffectBackdropInput], instances: &[Instance], surfaces: &[u32], layer_at: &dyn Fn(u32) -> Option<LayerStep>, on_batch: &mut dyn FnMut(&[usize])) {
    if inputs.is_empty() {
        return;
    }
    if inputs.len() == 1 {
        on_batch(&[0]);
        return;
    }
    let mut by_target: SmallBuf<(Option<usize>, SmallVec<usize, MAX_EFFECT_BACKDROP_BATCH>), 4> =
        SmallBuf::new();
    for (idx, inp) in inputs.iter().enumerate() {
        if let Some((_, list)) = by_target.iter_mut().find(|(t, _)| *t == inp.target) {
            list.push(idx);
        } else {
            by_target.push((inp.target, SmallVec::from(std::slice::from_ref(&idx))));
        }
    }
    let mut ranges: SmallVec<(usize, usize, usize), MAX_EFFECT_BACKDROP_BATCH> = SmallVec::new();
    let mut gaps: SmallBuf<IndexedEffectGap, EFFECT_GAP_INLINE_CAP> = SmallBuf::new();
    for (ti, (_, list)) in by_target.iter().enumerate() {
        if list.len() == 1 {
            ranges.push((ti, 0, 1));
            continue;
        }
        gaps.clear();
        let mut batch_start = 0usize;
        for pos in 1..list.len() {
            let cand = &inputs[list[pos]];
            let members = &list[batch_start..pos];
            if inputs[list[batch_start]].coalesce
                && cand.coalesce
                && members.len() < MAX_EFFECT_BACKDROP_BATCH
                && members.iter().all(|&m| !rects_overlap(inputs[m].region_px, cand.region_px))
                && gaps.iter().all(|g| !indexed_effect_gap_touches_region(g, cand.region_px, instances, layer_at))
            {
                match summarize_effect_gap(inputs[list[pos - 1]].at, cand.at, instances, surfaces, layer_at) {
                    IndexedEffectGap::Empty => continue,
                    IndexedEffectGap::Barrier => {}
                    gap if !indexed_effect_gap_touches_region(&gap, cand.region_px, instances, layer_at)
                        && members.iter().all(|&m| !indexed_effect_gap_touches_region(&gap, inputs[m].region_px, instances, layer_at)) =>
                    {
                        gaps.push(gap);
                        continue;
                    }
                    _ => {}
                }
            }
            ranges.push((ti, batch_start, pos));
            batch_start = pos;
            gaps.clear();
        }
        ranges.push((ti, batch_start, list.len()));
    }
    let first_at = |r: &(usize, usize, usize)| inputs[by_target[r.0].1[r.1]].at;
    if !ranges.is_sorted_by_key(first_at) {
        rune_core::sort::small_sort_unstable_by(&mut ranges, |a, b| first_at(a) < first_at(b));
    }
    for &(ti, start, end) in &ranges {
        on_batch(&by_target[ti].1[start..end]);
    }
}
