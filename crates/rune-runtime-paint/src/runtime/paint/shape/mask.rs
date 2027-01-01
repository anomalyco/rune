//! Cached `rune-svg::aaa` analytic-AA coverage-mask fallback for large, complex, or
//! huge-coordinate solid [`Shape`](crate::Shape) fills (including all four [`FillRule`] variants
//! and `El::clip_path` / `El::clip_path_with` mask layers).
//!
//! When a solid fill exceeds the triangulation vertex/contour budget, contains a crossing above
//! the self-intersection threshold, or carries coordinates past `8191` device pixels, it is
//! rasterized once into a straight-alpha white-RGB [`Pixels`] mask (`[255, 255, 255, cov]`)
//! clipped to the active viewport and emitted as a single 1:1 `KIND_IMAGE` quad with
//! `IMAGE_FLAG_TINT | IMAGE_FLAG_NEAREST`. Color and opacity stay in `Instance::fill`, and
//! coordinates are hashed in mask-local space, so steady frames, color/opacity changes, and
//! integer-pixel translations reuse the cached mask and `ImageAtlas` slot with zero shader changes.

use std::cell::RefCell;

use rune_core::fx::FxHashMap;
use rune_svg::aaa::{self, Rule};
use rune_svg::path_stroke::{PathBuf, PathBuilder};

use crate::pixels::{ImageAtlas, Pixels};
use crate::render::{Instance, KIND_IMAGE, KIND_RECT, shader_consts};
use crate::runtime::paint::helpers::placed_image_flags;
use crate::runtime::paint::pixel_snap;
use crate::shape::{FillRule, Op, Shape};

mod sliver;
use sliver::MaskMode;
pub(super) use sliver::has_aa_sliver_triangle;
pub(in crate::runtime::paint) use sliver::with_sliver_scope;

use super::ShapeCtx;

/// Total flattened vertex count at or above which a solid fill switches to an AAA coverage mask.
#[doc(hidden)]
pub const MASK_FALLBACK_MIN_VERTS: usize = 512;
/// Contour count at or above which a solid fill switches to an AAA coverage mask.
#[doc(hidden)]
pub const MASK_FALLBACK_MIN_CONTOURS: usize = 16;
/// Vertex count at or above which self-intersecting fills switch to an AAA coverage mask to avoid
/// per-frame planar arrangement.
#[doc(hidden)]
pub const MASK_FALLBACK_SELF_INTERSECT_MIN_VERTS: usize = 128;
/// Coordinate magnitude past which solid fills prefer `rune-svg::aaa`'s `f64` edge clipper over
/// `f32` triangle edge equations.
#[doc(hidden)]
pub const MASK_FALLBACK_MAX_TRI_COORD: f64 = 8191.0;

/// Maximum width or height (in device pixels) of a single rasterized coverage mask.
#[doc(hidden)]
pub const MAX_MASK_SIDE: u32 = 4096;
/// Maximum pixel count of a single rasterized coverage mask (4M px = 16 MiB RGBA).
#[doc(hidden)]
pub const MAX_MASK_PIXELS: u64 = 4 * 1024 * 1024;

/// Maximum cached coverage-mask entries per thread.
#[doc(hidden)]
pub const MAX_MASK_CACHE_ENTRIES: usize = 64;
/// Maximum cached decoded RGBA pixel bytes per thread (32 MiB, so two max-size 16 MiB masks fit).
#[doc(hidden)]
pub const MAX_MASK_CACHE_BYTES: usize = 32 * 1024 * 1024;
/// Matches `MAX_MASK_PIXELS * 4` (16 MiB) so every rasterizable mask can be cached across frames.
const MAX_MASK_CACHE_ENTRY_BYTES: usize = (MAX_MASK_PIXELS as usize) * 4;
/// Unused paint frames before an entry is evicted at frame end.
const MASK_CACHE_STALE_FRAMES: u64 = 16;
/// Tighter stale-frame cutoff during periodic active soft trims (`trim_unused`).
const MASK_CACHE_TRIM_STALE_FRAMES: u64 = 4;
/// Maximum retained coverage scratch bytes across idle trims.
const MAX_RETAINED_COV_BYTES: usize = 256 * 1024;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct MaskKey {
    w: u32,
    h: u32,
    rule: u8,
    anti_alias: bool,
    contours: u32,
    verts: u32,
    h1: u64,
    h2: u64,
}

struct MaskEntry {
    pixels: Pixels,
    bytes: usize,
    last_frame: u64,
}

/// Bounded per-thread cache of rasterized AAA coverage masks.
///
/// Individual [`Pixels`] RGBA buffers lease their own heap bytes on `rune.image.caches`; `bytes`
/// tracks decoded RGBA size strictly for eviction against [`MAX_MASK_CACHE_BYTES`].
struct PathMaskCache {
    entries: FxHashMap<MaskKey, MaskEntry>,
    bytes: usize,
    frame: u64,
    cov_scratch: Vec<u8>,
    path_scratch: PathBuf,
    builder: PathBuilder,
    slivers: sliver::SliverTracker,
}

impl Default for PathMaskCache {
    fn default() -> Self {
        Self {
            entries: FxHashMap::default(),
            bytes: 0,
            frame: 0,
            cov_scratch: Vec::new(),
            path_scratch: PathBuf::new(),
            builder: PathBuilder::new(),
            slivers: sliver::SliverTracker::default(),
        }
    }
}

impl PathMaskCache {
    #[inline]
    fn begin_frame(&mut self) {
        self.frame = self.frame.wrapping_add(1);
    }

    fn end_frame(&mut self) {
        self.prune_older_than(MASK_CACHE_STALE_FRAMES);
    }

    fn trim_unused(&mut self) {
        self.prune_older_than(MASK_CACHE_TRIM_STALE_FRAMES);
        if self.cov_scratch.capacity() > MAX_RETAINED_COV_BYTES {
            self.cov_scratch = Vec::new();
        }
        if self.entries.is_empty() && self.entries.capacity() > 0 {
            self.entries = FxHashMap::default();
        }
        self.path_scratch = PathBuf::new();
        self.builder = PathBuilder::new();
        self.slivers.trim();
    }

    fn clear(&mut self) {
        self.entries = FxHashMap::default();
        self.bytes = 0;
        self.cov_scratch = Vec::new();
        self.path_scratch = PathBuf::new();
        self.builder = PathBuilder::new();
        self.slivers.clear();
    }

    fn prune_older_than(&mut self, max_age: u64) {
        self.slivers.prune(self.frame, max_age);
        if self.entries.is_empty() {
            return;
        }
        let cutoff = self.frame.saturating_sub(max_age);
        let mut bytes = self.bytes;
        self.entries.retain(|_, e| {
            let keep = e.last_frame >= cutoff;
            if !keep {
                bytes = bytes.saturating_sub(e.bytes);
            }
            keep
        });
        self.bytes = bytes;
    }

    fn get(&mut self, key: &MaskKey) -> Option<Pixels> {
        let entry = self.entries.get_mut(key)?;
        entry.last_frame = self.frame;
        Some(entry.pixels.clone())
    }

    fn insert(&mut self, key: MaskKey, pixels: Pixels, entry_bytes: usize) {
        if entry_bytes > MAX_MASK_CACHE_ENTRY_BYTES {
            return;
        }
        while (self.entries.len() >= MAX_MASK_CACHE_ENTRIES
            || self.bytes.saturating_add(entry_bytes) > MAX_MASK_CACHE_BYTES)
            && !self.entries.is_empty()
        {
            let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, e)| e.last_frame)
                .map(|(&k, _)| k)
            else {
                break;
            };
            if let Some(removed) = self.entries.remove(&oldest) {
                self.bytes = self.bytes.saturating_sub(removed.bytes);
            }
        }
        if let Some(prev) = self.entries.insert(
            key,
            MaskEntry { pixels, bytes: entry_bytes, last_frame: self.frame },
        ) {
            self.bytes = self.bytes.saturating_sub(prev.bytes);
        }
        self.bytes = self.bytes.saturating_add(entry_bytes);
    }
}

rune_core::tls::thread_local! {
    static PATH_MASK_CACHE: RefCell<PathMaskCache> = RefCell::new(PathMaskCache::default());
}

#[inline]
pub(super) fn begin_mask_frame() {
    PATH_MASK_CACHE.with(|c| {
        if let Ok(mut cache) = c.try_borrow_mut() {
            cache.begin_frame();
        }
    });
}

#[inline]
pub(super) fn end_mask_frame() {
    PATH_MASK_CACHE.with(|c| {
        if let Ok(mut cache) = c.try_borrow_mut() {
            cache.end_frame();
        }
    });
}

pub(super) fn trim_mask_cache() {
    PATH_MASK_CACHE.with(|c| {
        if let Ok(mut cache) = c.try_borrow_mut() {
            cache.trim_unused();
        }
    });
}

pub(super) fn clear_mask_cache() {
    PATH_MASK_CACHE.with(|c| {
        if let Ok(mut cache) = c.try_borrow_mut() {
            cache.clear();
        }
    });
}

/// Returns `true` when `shape` contains a solid fill that may route through the `ImageAtlas` AAA
/// coverage-mask fallback, so image-less in-place shape splicing yields to a full paint pass.
#[doc(hidden)]
pub fn shape_may_use_mask(shape: &Shape) -> bool {
    shape.ops.iter().any(|op| match op {
        Op::Fill { points, .. } => contours_qualify_local(std::slice::from_ref(points)),
        Op::FillCompound { contours, .. } => contours_qualify_local(contours),
        Op::FillArea { area, .. } => contours_qualify_local(area.contours()),
        Op::Image(..) => true,
        _ => false,
    })
}

fn contours_qualify_local(contours: &[Vec<[f32; 2]>]) -> bool {
    if contours.len() >= MASK_FALLBACK_MIN_CONTOURS {
        return true;
    }
    let mut total = 0usize;
    for c in contours {
        total = total.saturating_add(c.len());
        if total >= MASK_FALLBACK_MIN_VERTS {
            return true;
        }
        for &p in c {
            if f64::from(p[0]).abs() > MASK_FALLBACK_MAX_TRI_COORD
                || f64::from(p[1]).abs() > MASK_FALLBACK_MAX_TRI_COORD
            {
                return true;
            }
        }
    }
    total >= MASK_FALLBACK_SELF_INTERSECT_MIN_VERTS && has_any_crossing(contours, total)
}

#[derive(Clone, Copy)]
struct Seg {
    min_x: f64,
    max_x: f64,
    min_y: f64,
    max_y: f64,
    a: [f64; 2],
    b: [f64; 2],
    contour: u32,
    idx: u32,
    len: u32,
}

#[inline]
fn orient(a: [f64; 2], b: [f64; 2], c: [f64; 2]) -> f64 {
    (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])
}

#[inline]
fn segments_properly_cross(s: &Seg, t: &Seg) -> bool {
    let o1 = orient(s.a, s.b, t.a);
    let o2 = orient(s.a, s.b, t.b);
    if (o1 > 0.0 && o2 > 0.0) || (o1 < 0.0 && o2 < 0.0) || o1 == 0.0 || o2 == 0.0 {
        return false;
    }
    let o3 = orient(t.a, t.b, s.a);
    let o4 = orient(t.a, t.b, s.b);
    (o3 > 0.0 && o4 < 0.0) || (o3 < 0.0 && o4 > 0.0)
}

/// Fast x-sorted AABB sweep detecting any proper crossing among non-adjacent contour edges.
fn has_any_crossing(contours: &[Vec<[f32; 2]>], total_hint: usize) -> bool {
    let mut segs = Vec::with_capacity(total_hint);
    for (ci, c) in contours.iter().enumerate() {
        let n = c.len();
        if n < 3 {
            continue;
        }
        let (ci_u, n_u) = (ci as u32, n as u32);
        for i in 0..n {
            let p0 = c[i];
            let p1 = c[(i + 1) % n];
            if !(p0[0].is_finite() && p0[1].is_finite() && p1[0].is_finite() && p1[1].is_finite()) {
                continue;
            }
            let a = [f64::from(p0[0]), f64::from(p0[1])];
            let b = [f64::from(p1[0]), f64::from(p1[1])];
            segs.push(Seg {
                min_x: a[0].min(b[0]),
                max_x: a[0].max(b[0]),
                min_y: a[1].min(b[1]),
                max_y: a[1].max(b[1]),
                a,
                b,
                contour: ci_u,
                idx: i as u32,
                len: n_u,
            });
        }
    }
    segs.sort_unstable_by(|u, v| u.min_x.total_cmp(&v.min_x));
    for i in 0..segs.len() {
        let s = &segs[i];
        for t in &segs[i + 1..] {
            if t.min_x > s.max_x {
                break;
            }
            if t.max_y < s.min_y || t.min_y > s.max_y {
                continue;
            }
            if s.contour == t.contour {
                let d = s.idx.abs_diff(t.idx);
                if d <= 1 || d + 1 == s.len {
                    continue;
                }
            }
            if segments_properly_cross(s, t) {
                return true;
            }
        }
    }
    false
}

#[inline]
fn transform_pt_f64(p: [f32; 2], offset: [f32; 2], ctx: &ShapeCtx) -> Option<[f64; 2]> {
    let lx = f64::from(p[0]) + f64::from(offset[0]);
    let ly = f64::from(p[1]) + f64::from(offset[1]);
    if !lx.is_finite() || !ly.is_finite() {
        return None;
    }
    let sx = lx * f64::from(ctx.k[0]);
    let sy = ly * f64::from(ctx.k[1]);
    let (qx, qy) = if ctx.quantize && sx.abs() < 131_072.0 && sy.abs() < 131_072.0 {
        (
            f64::from(ctx.origin[0]) + f64::from(pixel_snap::quantize_px(sx as f32)),
            f64::from(ctx.origin[1]) + f64::from(pixel_snap::quantize_px(sy as f32)),
        )
    } else {
        (f64::from(ctx.origin[0]) + sx, f64::from(ctx.origin[1]) + sy)
    };
    let (rx, ry) = match ctx.turn_sc {
        Some((sin, cos, pivot)) => {
            let (s, c) = (f64::from(sin), f64::from(cos));
            let (px, py) = (f64::from(pivot[0]), f64::from(pivot[1]));
            let (dx, dy) = (qx - px, qy - py);
            (px + c * dx - s * dy, py + s * dx + c * dy)
        }
        None => (qx, qy),
    };
    (rx.is_finite() && ry.is_finite()).then_some([rx, ry])
}

#[inline]
pub(super) fn mix64(mut h: u64, v: u64) -> u64 {
    h ^= v;
    h = h.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    h ^ (h >> 30)
}

#[inline]
fn to_aaa_rule(rule: FillRule) -> (Rule, u8) {
    match rule {
        FillRule::NonZero => (Rule::NonZero, 0),
        FillRule::EvenOdd => (Rule::EvenOdd, 1),
        FillRule::InverseNonZero => (Rule::InverseNonZero, 2),
        FillRule::InverseEvenOdd => (Rule::InverseEvenOdd, 3),
    }
}

/// Routes an antialiased solid fill with a sub-pixel AA sliver triangle (or a small
/// multi-triangle fill with sub-pixel boundary triangles) through the cached AAA coverage mask;
/// sets `*needs_images = true` when `images` is absent so splicing yields.
#[allow(clippy::too_many_arguments)]
#[inline]
pub(super) fn try_push_sliver_mask(
    out: &mut Vec<Instance>, contours: &[Vec<[f32; 2]>], verts: &[[f32; 2]], tris: &[([usize; 3], u32)],
    rule: FillRule, anti_alias: bool, fill: [f32; 4], ctx: &ShapeCtx,
    images: Option<&mut ImageAtlas>, needs_images: &mut bool,
) -> bool {
    if !anti_alias || !(has_aa_sliver_triangle(verts, tris, ctx.k) || sliver::has_small_fill_subpixel_tri(verts, tris, ctx.k)) { return false; }
    if images.is_none() { *needs_images = true; return false; }
    try_push_fill_mask_inner(out, contours, [0.0; 2], rule, true, fill, ctx, images, MaskMode::Sliver, &mut None)
}

pub(super) struct CapturedMask { pub(super) pixels: Pixels, pub(super) ox: f64, pub(super) oy: f64, pub(super) mw: u32, pub(super) mh: u32 }

#[inline]
pub(super) fn try_push_fill_mask_forced_capture(out: &mut Vec<Instance>, contours: &[Vec<[f32; 2]>], rule: FillRule, fill: [f32; 4], ctx: &ShapeCtx, images: Option<&mut ImageAtlas>) -> (bool, Option<CapturedMask>) {
    let mut cap = None;
    let ok = try_push_fill_mask_inner(out, contours, [0.0; 2], rule, true, fill, ctx, images, MaskMode::Forced, &mut cap);
    (ok, cap)
}

/// Attempts to emit a solid fill for `contours` via a cached `rune-svg::aaa` coverage mask.
///
/// Returns `true` when the fill was completely handled (including when clipped away or reduced to
/// a solid `KIND_RECT` for a disjoint inverse fill), and `false` when the caller should fall back
/// to triangulation.
#[allow(clippy::too_many_arguments)]
pub(super) fn try_push_fill_mask(
    out: &mut Vec<Instance>,
    contours: &[Vec<[f32; 2]>],
    offset: [f32; 2],
    rule: FillRule,
    anti_alias: bool,
    fill: [f32; 4],
    ctx: &ShapeCtx,
    images: Option<&mut ImageAtlas>,
) -> bool {
    try_push_fill_mask_inner(out, contours, offset, rule, anti_alias, fill, ctx, images, MaskMode::Auto, &mut None)
}

#[allow(clippy::too_many_arguments)]
fn try_push_fill_mask_inner(
    out: &mut Vec<Instance>,
    contours: &[Vec<[f32; 2]>],
    offset: [f32; 2],
    rule: FillRule,
    anti_alias: bool,
    fill: [f32; 4],
    ctx: &ShapeCtx,
    images: Option<&mut ImageAtlas>,
    mode: MaskMode,
    capture: &mut Option<CapturedMask>,
) -> bool {
    let Some(images) = images else {
        return false;
    };
    if !ctx.origin[0].is_finite()
        || !ctx.origin[1].is_finite()
        || !ctx.k[0].is_finite()
        || !ctx.k[1].is_finite()
        || !offset[0].is_finite()
        || !offset[1].is_finite()
    {
        return false;
    }
    // Avoid window-space 1/64 px snapping on anchored AA masks so sub-pixel translations stay invariant.
    let unq = ShapeCtx { quantize: false, ..*ctx };
    let ctx = if anti_alias && !rule.is_inverse() { &unq } else { ctx };
    let mut total_verts = 0usize;
    let mut active_contours = 0usize;
    let mut has_huge = false;
    let (mut px0, mut py0, mut px1, mut py1) =
        (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);
    for c in contours {
        if c.len() < 3 {
            continue;
        }
        active_contours += 1;
        total_verts = total_verts.saturating_add(c.len());
        for &p in c {
            let Some([dx, dy]) = transform_pt_f64(p, offset, ctx) else {
                return false;
            };
            if dx.abs() > MASK_FALLBACK_MAX_TRI_COORD || dy.abs() > MASK_FALLBACK_MAX_TRI_COORD {
                has_huge = true;
            }
            px0 = px0.min(dx);
            py0 = py0.min(dy);
            px1 = px1.max(dx);
            py1 = py1.max(dy);
        }
    }
    let qualifies = mode != MaskMode::Auto
        || has_huge
        || total_verts >= MASK_FALLBACK_MIN_VERTS
        || active_contours >= MASK_FALLBACK_MIN_CONTOURS
        || (total_verts >= MASK_FALLBACK_SELF_INTERSECT_MIN_VERTS
            && has_any_crossing(contours, total_verts));
    if !qualifies {
        return false;
    }
    push_fill_mask_cold(
        out,
        contours,
        offset,
        rule,
        anti_alias,
        fill,
        ctx,
        images,
        [px0, py0, px1, py1],
        active_contours,
        total_verts,
        mode,
        capture,
    )
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn push_fill_mask_cold(
    out: &mut Vec<Instance>,
    contours: &[Vec<[f32; 2]>],
    offset: [f32; 2],
    rule: FillRule,
    anti_alias: bool,
    fill: [f32; 4],
    ctx: &ShapeCtx,
    images: &mut ImageAtlas,
    path_bounds: [f64; 4],
    active_contours: usize,
    total_verts: usize,
    mode: MaskMode,
    capture: &mut Option<CapturedMask>,
) -> bool {
    const MAX_CLIP_COORD: f64 = 1.0e7;
    let cx0 = f64::from(ctx.clip[0].max(ctx.cull_clip[0]));
    let cy0 = f64::from(ctx.clip[1].max(ctx.cull_clip[1]));
    let cx1 = f64::from(ctx.clip[2].min(ctx.cull_clip[2]));
    let cy1 = f64::from(ctx.clip[3].min(ctx.cull_clip[3]));
    if !(cx0.is_finite() && cy0.is_finite() && cx1.is_finite() && cy1.is_finite()) {
        return false;
    }
    if cx1 <= cx0 || cy1 <= cy0 {
        return true;
    }
    let ix0 = cx0.floor().clamp(-MAX_CLIP_COORD, MAX_CLIP_COORD) as i32;
    let iy0 = cy0.floor().clamp(-MAX_CLIP_COORD, MAX_CLIP_COORD) as i32;
    let ix1 = cx1.ceil().clamp(-MAX_CLIP_COORD, MAX_CLIP_COORD) as i32;
    let iy1 = cy1.ceil().clamp(-MAX_CLIP_COORD, MAX_CLIP_COORD) as i32;
    if ix1 <= ix0 || iy1 <= iy0 {
        return true;
    }
    let [px0, py0, px1, py1] = path_bounds;
    let (mx0, my0, mx1, my1) = if rule.is_inverse() {
        let disjoint = active_contours == 0
            || px1 <= f64::from(ix0)
            || px0 >= f64::from(ix1)
            || py1 <= f64::from(iy0)
            || py0 >= f64::from(iy1);
        if disjoint {
            out.push(Instance {
                rect: [ix0 as f32, iy0 as f32, (ix1 - ix0) as f32, (iy1 - iy0) as f32],
                radii: [0.0; 4],
                fill,
                border: [0.0; 4],
                params: [0.0, KIND_RECT, 0.0, 1.0],
                uv: [0.0; 4],
                clip: ctx.clip,
                fade: crate::render::pack_fade(ctx.fade, ctx.clip, ctx.clip),
            });
            return true;
        }
        (ix0, iy0, ix1, iy1)
    } else {
        if active_contours == 0 {
            return true;
        }
        let bx0 = px0.floor().clamp(f64::from(ix0), f64::from(ix1)) as i32;
        let by0 = py0.floor().clamp(f64::from(iy0), f64::from(iy1)) as i32;
        let bx1 = px1.ceil().clamp(f64::from(ix0), f64::from(ix1)) as i32;
        let by1 = py1.ceil().clamp(f64::from(iy0), f64::from(iy1)) as i32;
        if bx1 <= bx0 || by1 <= by0 {
            return true;
        }
        (bx0, by0, bx1, by1)
    };
    let (ox, oy, mw, mh, anchored) = if anti_alias
        && !rule.is_inverse()
        && let Some((ax, ay, aw, ah)) = sliver::anchored_mask_box(path_bounds, [ix0, iy0, ix1, iy1])
    {
        (ax, ay, aw, ah, true)
    } else {
        (f64::from(mx0), f64::from(my0), (mx1 - mx0) as u32, (my1 - my0) as u32, false)
    };
    let pixel_count = u64::from(mw) * u64::from(mh);
    if mw == 0 || mh == 0 {
        return true;
    }
    if mw > MAX_MASK_SIDE || mh > MAX_MASK_SIDE || pixel_count > MAX_MASK_PIXELS {
        return false;
    }
    let (aaa_rule, rule_tag) = to_aaa_rule(rule);
    let mut h1 = 0xCBF2_9CE4_8422_2325u64;
    let mut h2 = 0x6A09_E667_F3BC_C908u64;
    for c in contours {
        if c.len() < 3 {
            continue;
        }
        h1 = mix64(h1, c.len() as u64);
        h2 = mix64(h2, (c.len() as u64).wrapping_mul(0xBF58_476D_1CE4_E5B9));
        for &p in c {
            let Some([dx, dy]) = transform_pt_f64(p, offset, ctx) else {
                return false;
            };
            let (lx, ly) = ((dx - ox) as f32, (dy - oy) as f32);
            if !lx.is_finite() || !ly.is_finite() {
                return false;
            }
            // In anchored mode, quantize to 1/16 px so sub-pixel translation f32 rounding hits
            // the same cached mask; otherwise canonicalize -0.0 to +0.0.
            let (xb, yb) = if anchored {
                ((lx * 16.0).round() as i32 as u32, (ly * 16.0).round() as i32 as u32)
            } else {
                (if lx == 0.0 { 0u32 } else { lx.to_bits() }, if ly == 0.0 { 0u32 } else { ly.to_bits() })
            };
            let packed = u64::from(xb) | (u64::from(yb) << 32);
            h1 = mix64(h1, packed);
            h2 = mix64(h2, packed.rotate_left(17) ^ 0x94D0_49BB_1331_11EB);
        }
    }
    let key = MaskKey {
        w: mw,
        h: mh,
        rule: rule_tag | if anchored { 0x80 } else { 0 },
        anti_alias,
        contours: active_contours.min(u32::MAX as usize) as u32,
        verts: total_verts.min(u32::MAX as usize) as u32,
        h1,
        h2,
    };
    let sliver_slot = (mode == MaskMode::Sliver).then(|| sliver::next_slot(images.atlas_id())).flatten();
    let pixels = PATH_MASK_CACHE.with(|cell| {
        if let Ok(mut guard) = cell.try_borrow_mut() {
            let cache = &mut *guard;
            if let Some(hit) = cache.get(&key) {
                if let Some((id, _)) = sliver_slot { cache.slivers.record(id, key.h1, key.h2, cache.frame, false); }
                return Some(hit);
            }
            if let Some((id, scaling)) = sliver_slot && !cache.slivers.allow_rasterize(id, key.h1, key.h2, cache.frame, scaling) {
                sliver::mark_deferred();
                return None;
            }
            let built = rasterize_mask(
                contours,
                offset,
                ctx,
                ox,
                oy,
                mw,
                mh,
                aaa_rule,
                anti_alias,
                &mut cache.builder,
                &mut cache.path_scratch,
                &mut cache.cov_scratch,
            )?;
            let rgba_bytes = (pixel_count as usize).saturating_mul(4);
            cache.insert(key, built.clone(), rgba_bytes);
            Some(built)
        } else {
            let mut builder = PathBuilder::new();
            let mut path = PathBuf::new();
            let mut cov = Vec::new();
            rasterize_mask(
                contours, offset, ctx, ox, oy, mw, mh, aaa_rule, anti_alias,
                &mut builder, &mut path, &mut cov,
            )
        }
    });
    let Some(pixels) = pixels else {
        return false;
    };
    if !emit_mask_quad(out, &pixels, ox, oy, mw, mh, anchored, fill, ctx, images) {
        return false;
    }
    if anchored { *capture = Some(CapturedMask { pixels, ox, oy, mw, mh }); }
    true
}

#[allow(clippy::too_many_arguments)]
pub(super) fn emit_mask_quad(out: &mut Vec<Instance>, pixels: &Pixels, ox: f64, oy: f64, mw: u32, mh: u32, anchored: bool, fill: [f32; 4], ctx: &ShapeCtx, images: &mut ImageAtlas) -> bool {
    rune_core::render_used::mark_image_upload();
    let Some(image) = images.place(pixels, [mw as f32, mh as f32]) else { return false; };
    let int_aligned = !anchored || ((ox - ox.round()).abs() < 1e-4 && (oy - oy.round()).abs() < 1e-4);
    let flags = placed_image_flags(&image) | shader_consts::IMAGE_FLAG_TINT | if int_aligned { shader_consts::IMAGE_FLAG_NEAREST } else { 0 };
    out.push(Instance { rect: [ox as f32, oy as f32, mw as f32, mh as f32], radii: [0.0; 4], fill, border: [0.0; 4], params: [image.page as f32, KIND_IMAGE, flags as f32, 1.0], uv: image.rect.map(|v| v as f32), clip: ctx.clip, fade: crate::render::pack_fade(ctx.fade, ctx.clip, ctx.clip) });
    true
}

#[allow(clippy::too_many_arguments)]
fn rasterize_mask(
    contours: &[Vec<[f32; 2]>],
    offset: [f32; 2],
    ctx: &ShapeCtx,
    ox: f64,
    oy: f64,
    mw: u32,
    mh: u32,
    rule: Rule,
    anti_alias: bool,
    builder: &mut PathBuilder,
    path: &mut PathBuf,
    cov: &mut Vec<u8>,
) -> Option<Pixels> {
    builder.clear();
    for c in contours {
        if c.len() < 3 {
            continue;
        }
        let [fx, fy] = transform_pt_f64(c[0], offset, ctx)?;
        builder.move_to((fx - ox) as f32, (fy - oy) as f32);
        for &p in &c[1..] {
            let [dx, dy] = transform_pt_f64(p, offset, ctx)?;
            builder.line_to((dx - ox) as f32, (dy - oy) as f32);
        }
        builder.close();
    }
    let has_path = builder.finish_into(path);
    let n = (mw as usize).checked_mul(mh as usize)?;
    let rgba_len = n.checked_mul(4)?;
    cov.clear();
    cov.resize(n, 0);
    if has_path {
        aaa::fill(path, rule, mw as usize, mh as usize, cov);
    } else if rule.is_inverse() {
        cov.fill(255);
    }
    let mut rgba = vec![255u8; rgba_len];
    if anti_alias {
        for (dst, &a) in rgba.chunks_exact_mut(4).zip(cov.iter()) {
            dst[3] = a;
        }
    } else {
        for (dst, &a) in rgba.chunks_exact_mut(4).zip(cov.iter()) {
            dst[3] = if a >= 128 { 255 } else { 0 };
        }
    }
    Some(Pixels::from_rgba(mw, mh, rgba))
}

/// Maps the active device-pixel clip (intersected with `cull_clip` and clamped to keep `f32`
/// triangle edge math accurate) back into local shape coordinates for inverse fill rules.
#[cold]
pub(super) fn inverse_fill_local_bounds(ctx: &ShapeCtx) -> Option<[f32; 4]> {
    const MAX_DEV_EXTENT: f32 = 65_536.0;
    if !ctx.k[0].is_finite()
        || !ctx.k[1].is_finite()
        || ctx.k[0].abs() <= 1e-6
        || ctx.k[1].abs() <= 1e-6
        || !ctx.origin[0].is_finite()
        || !ctx.origin[1].is_finite()
    {
        return None;
    }
    let cx0 = ctx.clip[0].max(ctx.cull_clip[0]).clamp(-MAX_DEV_EXTENT, MAX_DEV_EXTENT);
    let cy0 = ctx.clip[1].max(ctx.cull_clip[1]).clamp(-MAX_DEV_EXTENT, MAX_DEV_EXTENT);
    let cx1 = ctx.clip[2].min(ctx.cull_clip[2]).clamp(-MAX_DEV_EXTENT, MAX_DEV_EXTENT);
    let cy1 = ctx.clip[3].min(ctx.cull_clip[3]).clamp(-MAX_DEV_EXTENT, MAX_DEV_EXTENT);
    if !(cx1 > cx0 && cy1 > cy0) {
        return None;
    }
    let (mut lx0, mut ly0, mut lx1, mut ly1) =
        (f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY);
    for [px, py] in [[cx0, cy0], [cx1, cy0], [cx1, cy1], [cx0, cy1]] {
        let [ux, uy] = match ctx.turn_sc {
            Some((sin, cos, pivot)) => {
                let (dx, dy) = (px - pivot[0], py - pivot[1]);
                [pivot[0] + cos * dx + sin * dy, pivot[1] - sin * dx + cos * dy]
            }
            None => [px, py],
        };
        let (lx, ly) = ((ux - ctx.origin[0]) / ctx.k[0], (uy - ctx.origin[1]) / ctx.k[1]);
        if !lx.is_finite() || !ly.is_finite() {
            return None;
        }
        lx0 = lx0.min(lx);
        ly0 = ly0.min(ly);
        lx1 = lx1.max(lx);
        ly1 = ly1.max(ly);
    }
    (lx1 > lx0 && ly1 > ly0).then_some([lx0, ly0, lx1, ly1])
}