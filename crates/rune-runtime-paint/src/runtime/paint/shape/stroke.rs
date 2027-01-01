//! Bounded TLS scratch reuse and MRU expansion cache for styled and translucent strokes painted
//! via [`super::push_expanded_stroke`].
//!
//! Both the scratch buffers and the MRU cache are thread-local (shared across all windows/runtimes
//! painting on the same thread). The MRU cache enforces hard entry, vertex, triangle, and heap-byte
//! ceilings across all retained `Vec` capacities, ages unused entries out across continuous panning
//! frames via [`begin_stroke_frame`] / [`end_stroke_frame`], bypasses thrashing frames whose working
//! set exceeds cache capacity with zero reuse hits, shrinks during active soft trims via
//! [`trim_stroke_cache`], and clears completely on idle rest or hidden-window release via
//! [`clear_stroke_cache`].

use std::cell::{RefCell, RefMut};
use std::collections::VecDeque;
use std::hash::{Hash, Hasher};

use crate::render::Instance;
use crate::runtime::paint::pixel_snap;
use crate::shape::{LineCap, LineJoin, StrokeStyle};

const MAX_RETAINED_PTS: usize = 4_096;
const MAX_RETAINED_VERTS: usize = 16_384;
const MAX_RETAINED_TRIS: usize = 24_576;

const ACTIVE_TRIM_PTS: usize = 1_024;
const ACTIVE_TRIM_VERTS: usize = 4_096;
const ACTIVE_TRIM_TRIS: usize = 6_144;

#[doc(hidden)] pub const MAX_CACHE_ENTRIES: usize = 16;
#[doc(hidden)] pub const MAX_CACHE_VERTS_TOTAL: usize = 16_384;
#[doc(hidden)] pub const MAX_CACHE_TRIS_TOTAL: usize = 24_576;
/// Hard total heap-byte ceiling across all cached stroke `Vec` capacities (`points`, `verts`,
/// `tris`, and `dash_array`), preventing 32 B/triangle capacity bloat during continuous panning.
#[doc(hidden)] pub const MAX_CACHE_BYTES: usize = 1024 * 1024;
#[doc(hidden)] pub const MAX_CACHE_ENTRY_PTS: usize = 4_096;
const MAX_CACHE_ENTRY_VERTS: usize = 8_192;
const MAX_CACHE_ENTRY_TRIS: usize = 16_384;
#[doc(hidden)] pub const MAX_CACHE_ENTRY_BYTES: usize = MAX_CACHE_BYTES / 2;

/// Unused paint frames before an untouched cached stroke evicts at frame end during continuous
/// panning without waiting for idle rest.
#[doc(hidden)] pub const STROKE_CACHE_STALE_FRAMES: u64 = 16;
/// Tighter stale-frame cutoff applied during active periodic soft trims (`trim_unused`).
const STROKE_CACHE_TRIM_STALE_FRAMES: u64 = 4;
/// Per-frame miss threshold with zero cache hits above which `STROKE_CACHE` bypasses insertion for
/// the rest of the frame, avoiding wasted copies and evictions on 200+ panning strokes.
const THRASH_MISS_THRESHOLD: usize = MAX_CACHE_ENTRIES * 2;
/// Minimum retained capacities kept when recycling an evicted cache slot in place.
const MIN_RETAINED_SLOT_PTS: usize = 64;
const MIN_RETAINED_SLOT_MESH: usize = 128;

#[inline]
fn vec_cap_bytes<T>(v: &Vec<T>) -> usize {
    v.capacity().saturating_mul(std::mem::size_of::<T>())
}

#[inline]
fn entry_payload_bytes(dash_len: usize, pts_len: usize, verts_len: usize, tris_len: usize) -> usize {
    dash_len
        .saturating_mul(std::mem::size_of::<f32>())
        .saturating_add(pts_len.saturating_mul(std::mem::size_of::<[f32; 2]>()))
        .saturating_add(verts_len.saturating_mul(std::mem::size_of::<[f32; 2]>()))
        .saturating_add(tris_len.saturating_mul(std::mem::size_of::<([usize; 3], u32)>()))
}

#[inline]
fn copy_bounded_vec<T: Copy>(dst: &mut Vec<T>, src: &[T], min_keep: usize) {
    let cap_ceiling = src.len().max(min_keep).saturating_mul(2);
    if dst.capacity() > cap_ceiling {
        *dst = src.to_vec();
        return;
    }
    dst.clear();
    if dst.capacity() < src.len() {
        dst.reserve_exact(src.len());
    }
    dst.extend_from_slice(src);
}

#[doc(hidden)] pub struct PaintStrokeScratch {
    #[doc(hidden)] pub local_px: Vec<[f32; 2]>,
    #[doc(hidden)] pub verts: Vec<[f32; 2]>,
    #[doc(hidden)] pub tris: Vec<([usize; 3], u32)>,
}

impl PaintStrokeScratch {
    #[doc(hidden)] pub const fn new() -> Self {
        Self { local_px: Vec::new(), verts: Vec::new(), tris: Vec::new() }
    }

    fn trim_to(&mut self, max_pts: usize, max_verts: usize, max_tris: usize) {
        trim_vec(&mut self.local_px, max_pts);
        trim_vec(&mut self.verts, max_verts);
        trim_vec(&mut self.tris, max_tris);
    }

    fn trim_retained(&mut self) {
        self.trim_to(MAX_RETAINED_PTS, MAX_RETAINED_VERTS, MAX_RETAINED_TRIS);
    }

    fn trim_active(&mut self) {
        self.trim_to(ACTIVE_TRIM_PTS, ACTIVE_TRIM_VERTS, ACTIVE_TRIM_TRIS);
    }

    fn clear_all(&mut self) {
        self.local_px = Vec::new();
        self.verts = Vec::new();
        self.tris = Vec::new();
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn heap_bytes(&self) -> usize {
        vec_cap_bytes(&self.local_px)
            .saturating_add(vec_cap_bytes(&self.verts))
            .saturating_add(vec_cap_bytes(&self.tris))
    }
}

#[inline]
fn trim_vec<T>(v: &mut Vec<T>, max_cap: usize) {
    v.clear();
    if v.capacity() > max_cap {
        *v = Vec::new();
    }
}

#[doc(hidden)] pub struct CachedStroke {
    #[doc(hidden)] pub hash: u64,
    #[doc(hidden)] pub closed: bool,
    #[doc(hidden)] pub width_bits: u32,
    #[doc(hidden)] pub cap: LineCap,
    #[doc(hidden)] pub join: LineJoin,
    #[doc(hidden)] pub miter_bits: u32,
    #[doc(hidden)] pub dash_offset_bits: u32,
    #[doc(hidden)] pub last_frame: u64,
    #[doc(hidden)] pub dash_array: Vec<f32>,
    #[doc(hidden)] pub points: Vec<[f32; 2]>,
    #[doc(hidden)] pub verts: Vec<[f32; 2]>,
    #[doc(hidden)] pub tris: Vec<([usize; 3], u32)>,
}

impl CachedStroke {
    #[inline]
    #[doc(hidden)] pub fn heap_bytes(&self) -> usize {
        vec_cap_bytes(&self.dash_array)
            .saturating_add(vec_cap_bytes(&self.points))
            .saturating_add(vec_cap_bytes(&self.verts))
            .saturating_add(vec_cap_bytes(&self.tris))
    }

    fn matches(
        &self,
        hash: u64,
        points: &[[f32; 2]],
        closed: bool,
        width_bits: u32,
        style: &StrokeStyle,
    ) -> bool {
        if self.hash != hash
            || self.closed != closed
            || self.width_bits != width_bits
            || self.cap != style.cap()
            || self.join != style.join()
            || self.miter_bits != style.miter_limit().to_bits()
            || self.dash_offset_bits != style.dash_offset().to_bits()
            || self.points.len() != points.len()
            || self.dash_array.len() != style.dash_array().len()
        {
            return false;
        }
        if self.dash_array.iter().zip(style.dash_array()).any(|(a, b)| a.to_bits() != b.to_bits()) {
            return false;
        }
        self.points
            .iter()
            .zip(points)
            .all(|(a, b)| a[0].to_bits() == b[0].to_bits() && a[1].to_bits() == b[1].to_bits())
    }

    #[allow(clippy::too_many_arguments)]
    fn overwrite(
        &mut self,
        hash: u64,
        points: &[[f32; 2]],
        closed: bool,
        width_bits: u32,
        style: &StrokeStyle,
        verts: &[[f32; 2]],
        tris: &[([usize; 3], u32)],
        frame_gen: u64,
    ) {
        self.hash = hash;
        self.closed = closed;
        self.width_bits = width_bits;
        self.cap = style.cap();
        self.join = style.join();
        self.miter_bits = style.miter_limit().to_bits();
        self.dash_offset_bits = style.dash_offset().to_bits();
        self.last_frame = frame_gen;
        copy_bounded_vec(&mut self.dash_array, style.dash_array(), 8);
        copy_bounded_vec(&mut self.points, points, MIN_RETAINED_SLOT_PTS);
        copy_bounded_vec(&mut self.verts, verts, MIN_RETAINED_SLOT_MESH);
        copy_bounded_vec(&mut self.tris, tris, MIN_RETAINED_SLOT_MESH);
    }

    fn shrink_to_exact(&mut self) {
        if self.dash_array.capacity() > self.dash_array.len() {
            self.dash_array.shrink_to_fit();
        }
        if self.points.capacity() > self.points.len() {
            self.points.shrink_to_fit();
        }
        if self.verts.capacity() > self.verts.len() {
            self.verts.shrink_to_fit();
        }
        if self.tris.capacity() > self.tris.len() {
            self.tris.shrink_to_fit();
        }
    }
}

#[doc(hidden)] pub struct StrokeCache {
    #[doc(hidden)] pub entries: VecDeque<CachedStroke>,
    #[doc(hidden)] pub total_verts: usize,
    #[doc(hidden)] pub total_tris: usize,
    #[doc(hidden)] pub total_bytes: usize,
    frame_gen: u64,
    frame_hits: usize,
    frame_misses: usize,
    in_frame: bool,
}

impl StrokeCache {
    #[doc(hidden)] pub const fn new() -> Self {
        Self {
            entries: VecDeque::new(),
            total_verts: 0,
            total_tris: 0,
            total_bytes: 0,
            frame_gen: 0,
            frame_hits: 0,
            frame_misses: 0,
            in_frame: false,
        }
    }

    #[doc(hidden)] pub fn clear(&mut self) {
        self.entries.clear();
        self.entries.shrink_to_fit();
        self.total_verts = 0;
        self.total_tris = 0;
        self.total_bytes = 0;
        self.frame_hits = 0;
        self.frame_misses = 0;
        self.in_frame = false;
    }

    fn begin_frame(&mut self) {
        self.frame_gen = self.frame_gen.wrapping_add(1);
        self.frame_hits = 0;
        self.frame_misses = 0;
        self.in_frame = true;
    }

    fn evict_stale(&mut self, max_age: u64) {
        if self.entries.is_empty() {
            return;
        }
        let cur_frame = self.frame_gen;
        let mut verts = 0usize;
        let mut tris = 0usize;
        let mut bytes = 0usize;
        self.entries.retain(|e| {
            let keep = cur_frame.wrapping_sub(e.last_frame) < max_age;
            if keep {
                verts = verts.saturating_add(e.verts.len());
                tris = tris.saturating_add(e.tris.len());
                bytes = bytes.saturating_add(e.heap_bytes());
            }
            keep
        });
        self.total_verts = verts;
        self.total_tris = tris;
        self.total_bytes = bytes;
        if self.entries.is_empty() {
            self.entries.shrink_to_fit();
        }
    }

    fn end_frame(&mut self) {
        if !self.in_frame {
            return;
        }
        self.in_frame = false;
        if self.frame_hits == 0 && self.frame_misses > MAX_CACHE_ENTRIES {
            self.clear();
            return;
        }
        self.evict_stale(STROKE_CACHE_STALE_FRAMES);
    }

    #[doc(hidden)] pub fn trim_unused(&mut self) {
        self.evict_stale(STROKE_CACHE_TRIM_STALE_FRAMES);
    }

    #[inline]
    fn is_thrashing(&self) -> bool {
        self.in_frame && self.frame_hits == 0 && self.frame_misses >= THRASH_MISS_THRESHOLD
    }

    fn evict_oldest(&mut self) -> CachedStroke {
        let evicted = self
            .entries
            .pop_front()
            .expect("StrokeCache::evict_oldest requires non-empty entries");
        self.total_verts = self.total_verts.saturating_sub(evicted.verts.len());
        self.total_tris = self.total_tris.saturating_sub(evicted.tris.len());
        self.total_bytes = self.total_bytes.saturating_sub(evicted.heap_bytes());
        evicted
    }

    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn insert(
        &mut self,
        hash: u64,
        points: &[[f32; 2]],
        closed: bool,
        width_bits: u32,
        style: &StrokeStyle,
        verts: &[[f32; 2]],
        tris: &[([usize; 3], u32)],
    ) {
        if self.is_thrashing() {
            return;
        }
        let min_bytes = entry_payload_bytes(style.dash_array().len(), points.len(), verts.len(), tris.len());
        if points.len() > MAX_CACHE_ENTRY_PTS
            || verts.len() > MAX_CACHE_ENTRY_VERTS
            || tris.len() > MAX_CACHE_ENTRY_TRIS
            || tris.is_empty()
            || min_bytes > MAX_CACHE_ENTRY_BYTES
        {
            return;
        }
        let mut recycled: Option<CachedStroke> = None;
        while !self.entries.is_empty()
            && (self.entries.len() >= MAX_CACHE_ENTRIES
                || self.total_verts.saturating_add(verts.len()) > MAX_CACHE_VERTS_TOTAL
                || self.total_tris.saturating_add(tris.len()) > MAX_CACHE_TRIS_TOTAL
                || self.total_bytes.saturating_add(min_bytes) > MAX_CACHE_BYTES)
        {
            let evicted = self.evict_oldest();
            if recycled.is_none() {
                recycled = Some(evicted);
            }
        }
        let mut entry = match recycled {
            Some(mut slot) => {
                slot.overwrite(hash, points, closed, width_bits, style, verts, tris, self.frame_gen);
                slot
            }
            None => CachedStroke {
                hash,
                closed,
                width_bits,
                cap: style.cap(),
                join: style.join(),
                miter_bits: style.miter_limit().to_bits(),
                dash_offset_bits: style.dash_offset().to_bits(),
                last_frame: self.frame_gen,
                dash_array: style.dash_array().to_vec(),
                points: points.to_vec(),
                verts: verts.to_vec(),
                tris: tris.to_vec(),
            },
        };
        let mut entry_bytes = entry.heap_bytes();
        if entry_bytes > MAX_CACHE_ENTRY_BYTES {
            entry.shrink_to_exact();
            entry_bytes = entry.heap_bytes();
        }
        if entry_bytes > MAX_CACHE_ENTRY_BYTES {
            return;
        }
        while !self.entries.is_empty() && self.total_bytes.saturating_add(entry_bytes) > MAX_CACHE_BYTES {
            let _ = self.evict_oldest();
        }
        if self.total_verts.saturating_add(entry.verts.len()) > MAX_CACHE_VERTS_TOTAL
            || self.total_tris.saturating_add(entry.tris.len()) > MAX_CACHE_TRIS_TOTAL
            || self.total_bytes.saturating_add(entry_bytes) > MAX_CACHE_BYTES
        {
            return;
        }
        self.total_verts = self.total_verts.saturating_add(entry.verts.len());
        self.total_tris = self.total_tris.saturating_add(entry.tris.len());
        self.total_bytes = self.total_bytes.saturating_add(entry_bytes);
        self.entries.push_back(entry);
    }
}

rune_core::tls::thread_local! {
    static PAINT_STROKE_SCRATCH: RefCell<PaintStrokeScratch> =
        const { RefCell::new(PaintStrokeScratch::new()) };
    static STROKE_CACHE: RefCell<StrokeCache> = const { RefCell::new(StrokeCache::new()) };
}

#[doc(hidden)] pub fn with_paint_stroke_scratch<R>(f: impl FnOnce(&mut PaintStrokeScratch) -> R) -> R {
    struct ScratchGuard<'a>(RefMut<'a, PaintStrokeScratch>);
    impl Drop for ScratchGuard<'_> {
        fn drop(&mut self) {
            self.0.trim_retained();
        }
    }
    PAINT_STROKE_SCRATCH.with(|cell| match cell.try_borrow_mut() {
        Ok(guard) => {
            let mut scoped = ScratchGuard(guard);
            f(&mut scoped.0)
        }
        Err(_) => f(&mut PaintStrokeScratch::new()),
    })
}

fn hash_stroke_key(
    points: &[[f32; 2]],
    closed: bool,
    width_bits: u32,
    style: &StrokeStyle,
) -> u64 {
    let mut h = rune_core::fx::FxHasher::default();
    closed.hash(&mut h);
    width_bits.hash(&mut h);
    style.cap().hash(&mut h);
    style.join().hash(&mut h);
    style.miter_limit().to_bits().hash(&mut h);
    style.dash_offset().to_bits().hash(&mut h);
    style.dash_array().len().hash(&mut h);
    for &d in style.dash_array() {
        h.write_u32(d.to_bits());
    }
    points.len().hash(&mut h);
    for &[x, y] in points {
        h.write_u64(u64::from(x.to_bits()) | (u64::from(y.to_bits()) << 32));
    }
    h.finish()
}

/// Marks the start of a paint frame so `STROKE_CACHE` tracks per-frame reuse vs. thrashing and
/// ages unused entries out during sustained continuous panning.
#[doc(hidden)] pub fn begin_stroke_frame() {
    aa::begin_frame();
    STROKE_CACHE.with(|cell| {
        if let Ok(mut cache) = cell.try_borrow_mut() {
            cache.begin_frame();
        }
    });
}

/// Ends the current paint frame, evicting stale or thrashed `STROKE_CACHE` entries promptly
/// without waiting for idle rest.
#[doc(hidden)] pub fn end_stroke_frame() {
    aa::end_frame();
    STROKE_CACHE.with(|cell| {
        if let Ok(mut cache) = cell.try_borrow_mut() {
            cache.end_frame();
        }
    });
}

/// Trims stale `STROKE_CACHE` entries and shrinks oversized paint scratch buffers during periodic
/// active soft trims (`RuntimeCore::trim_unused`).
#[doc(hidden)] pub fn trim_stroke_cache() {
    aa::trim_unused();
    STROKE_CACHE.with(|cell| {
        if let Ok(mut cache) = cell.try_borrow_mut() {
            cache.trim_unused();
        }
    });
    PAINT_STROKE_SCRATCH.with(|cell| {
        if let Ok(mut scratch) = cell.try_borrow_mut() {
            scratch.trim_active();
        }
    });
}

/// Drops cached expanded stroke meshes and retained paint scratch buffers on idle rest or hidden
/// window release.
#[doc(hidden)] pub fn clear_stroke_cache() {
    aa::clear();
    STROKE_CACHE.with(|cell| {
        if let Ok(mut cache) = cell.try_borrow_mut() {
            cache.clear();
        }
    });
    PAINT_STROKE_SCRATCH.with(|cell| {
        if let Ok(mut scratch) = cell.try_borrow_mut() {
            scratch.clear_all();
        }
    });
}

#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn stroke_cache_stats() -> (usize, usize) {
    STROKE_CACHE.with(|cell| {
        let cache = cell.borrow();
        (cache.entries.len(), cache.total_verts)
    })
}

#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn stroke_cache_detail_stats() -> (usize, usize, usize, usize) {
    STROKE_CACHE.with(|cell| {
        let cache = cell.borrow();
        (cache.entries.len(), cache.total_verts, cache.total_tris, cache.total_bytes)
    })
}

#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn stroke_cache_max_entry_bytes() -> usize {
    STROKE_CACHE.with(|cell| cell.borrow().entries.iter().map(CachedStroke::heap_bytes).max().unwrap_or(0))
}

#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn paint_stroke_scratch_bytes() -> usize {
    PAINT_STROKE_SCRATCH.with(|cell| cell.borrow().heap_bytes())
}

/// Expands a styled or translucent stroke in origin-relative device pixels onto non-overlapping
/// `KIND_TRIANGLE` instances, preserving uniform stroke width under `view_box` scaling and
/// matching `KIND_SEGMENT` hairline coverage below 1 device px.
///
/// Output vertices preserve the exact `f32` overlap-free triangulation produced by
/// `expand_stroke_into` rather than post-snapping to the 1/64 px grid, so `push_shape` marks
/// emitted expanded strokes non-shiftable for `PaintKeep` scroll-shift reuse; scroll frames
/// re-place cached `STROKE_CACHE` vertices directly at the new `origin` with bit-exact geometry.
fn stroke_exceeds_clip(pts: &[[f32; 2]], width_px: f32, style: &StrokeStyle, lc: [f32; 4]) -> bool {
    if pts.is_empty() {
        return false;
    }
    if lc[0] >= lc[2] || lc[1] >= lc[3] {
        return true;
    }
    let hw = f64::from(width_px) * 0.5;
    let pad_scale = match style.join() {
        LineJoin::Miter => f64::from(style.miter_limit()).max(std::f64::consts::SQRT_2),
        LineJoin::Round | LineJoin::Bevel => {
            if style.cap() == LineCap::Square { std::f64::consts::SQRT_2 } else { 1.0 }
        }
    };
    let pad = hw * pad_scale + 4.0;
    let (cx0, cy0, cx1, cy1) = (f64::from(lc[0]), f64::from(lc[1]), f64::from(lc[2]), f64::from(lc[3]));
    pts.iter().any(|&[x, y]| {
        let (fx, fy) = (f64::from(x), f64::from(y));
        !fx.is_finite() || !fy.is_finite() || fx - pad < cx0 || fx + pad > cx1 || fy - pad < cy0 || fy + pad > cy1
    })
}

#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn push_expanded_stroke(
    out: &mut Vec<Instance>,
    points: &[[f32; 2]],
    closed: bool,
    width: f32,
    style: &StrokeStyle,
    origin: [f32; 2],
    k: [f32; 2],
    stroke_k_px: f32,
    quantize: bool,
    turn_sc: Option<(f32, f32, [f32; 2])>,
    fill: [f32; 4],
    clip: [f32; 4],
    fade: [f32; 4],
) {
    let _ = push_expanded_stroke_culled(
        out, points, closed, width, style, origin, k, stroke_k_px, quantize, turn_sc, fill, clip, clip, fade,
    );
}

/// Like [`push_expanded_stroke`], culling off-screen dashes against `cull_clip` (bypassing
/// `STROKE_CACHE` whenever the padded dashed polyline exceeds `cull_clip`). Returns `true` when
/// any dashed edge was trimmed or culled.
mod aa;
pub(super) use aa::{has_curved_round_joints, push_expanded_shape_stroke};

#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn push_expanded_stroke_culled(
    out: &mut Vec<Instance>,
    points: &[[f32; 2]],
    closed: bool,
    width: f32,
    style: &StrokeStyle,
    origin: [f32; 2],
    k: [f32; 2],
    stroke_k_px: f32,
    quantize: bool,
    turn_sc: Option<(f32, f32, [f32; 2])>,
    fill: [f32; 4],
    clip: [f32; 4],
    cull_clip: [f32; 4],
    fade: [f32; 4],
) -> bool {
    let mut dummy = false;
    push_expanded_stroke_inner(out, points, closed, width, style, origin, k, stroke_k_px, quantize, turn_sc, fill, clip, cull_clip, fade, None, None, &mut dummy)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn push_expanded_stroke_inner(
    out: &mut Vec<Instance>,
    points: &[[f32; 2]],
    closed: bool,
    width: f32,
    style: &StrokeStyle,
    origin: [f32; 2],
    k: [f32; 2],
    stroke_k_px: f32,
    quantize: bool,
    turn_sc: Option<(f32, f32, [f32; 2])>,
    fill: [f32; 4],
    clip: [f32; 4],
    cull_clip: [f32; 4],
    fade: [f32; 4],
    mask_ctx: Option<&super::ShapeCtx>,
    mut images: Option<&mut crate::pixels::ImageAtlas>,
    needs_images: &mut bool,
) -> bool {
    let raw_width_px = width * stroke_k_px;
    if !raw_width_px.is_finite()
        || raw_width_px <= 0.0
        || !origin[0].is_finite()
        || !origin[1].is_finite()
        || !k[0].is_finite()
        || !k[1].is_finite()
    {
        return false;
    }
    let width_px = raw_width_px.max(1.0);
    let weight = raw_width_px.min(1.0);
    let eff_fill = [fill[0] * weight, fill[1] * weight, fill[2] * weight, fill[3] * weight];
    if eff_fill[3] <= 0.0005 {
        return false;
    }
    let scaled_style;
    let dev_style = if !style.is_dashed() || (stroke_k_px - 1.0).abs() <= f32::EPSILON {
        style
    } else {
        scaled_style = style.scaled(stroke_k_px);
        &scaled_style
    };
    let to_window = |p: [f32; 2]| {
        let q = [origin[0] + p[0], origin[1] + p[1]];
        match turn_sc {
            Some((sin, cos, pivot)) => {
                let (dx, dy) = (q[0] - pivot[0], q[1] - pivot[1]);
                [pivot[0] + cos * dx - sin * dy, pivot[1] + sin * dx + cos * dy]
            }
            None => q,
        }
    };

    if let (Some(mctx), Some(imgs)) = (mask_ctx, images.as_deref_mut())
        && aa::try_push_cached_stroke_mask(out, points, closed, width_px, dev_style, eff_fill, mctx, imgs)
    {
        return true;
    }
    with_paint_stroke_scratch(|scratch| {
        scratch.local_px.clear();
        scratch.local_px.reserve(points.len());
        if quantize {
            for &[px, py] in points {
                scratch
                    .local_px
                    .push([pixel_snap::quantize_px(px * k[0]), pixel_snap::quantize_px(py * k[1])]);
            }
        } else {
            for &[px, py] in points {
                scratch.local_px.push([px * k[0], py * k[1]]);
            }
        }

        let local_clip = if dev_style.is_dashed() {
            super::dashed::local_cull_clip(cull_clip, origin, turn_sc)
                .filter(|&lc| stroke_exceeds_clip(&scratch.local_px, width_px, dev_style, lc))
        } else {
            None
        };
        let width_bits = width_px.to_bits();
        let cacheable = local_clip.is_none() && scratch.local_px.len() <= MAX_CACHE_ENTRY_PTS;
        let hash = if cacheable {
            hash_stroke_key(&scratch.local_px, closed, width_bits, dev_style)
        } else {
            0
        };

        if cacheable {
            let mut hit_masked = false;
            let hit = STROKE_CACHE.with(|cell| {
                let Ok(mut cache) = cell.try_borrow_mut() else {
                    return false;
                };
                if let Some(pos) = cache
                    .entries
                    .iter()
                    .position(|e| e.matches(hash, &scratch.local_px, closed, width_bits, dev_style))
                {
                    let last = cache.entries.len() - 1;
                    if pos != last
                        && let Some(entry) = cache.entries.remove(pos)
                    {
                        cache.entries.push_back(entry);
                    }
                    let frame_gen = cache.frame_gen;
                    cache.frame_hits = cache.frame_hits.saturating_add(1);
                    let entry = &mut cache.entries[last];
                    entry.last_frame = frame_gen;
                    if let Some(mctx) = mask_ctx && aa::try_push_stroke_sliver_mask(out, points, &scratch.local_px, closed, width_px, dev_style, &entry.verts, &entry.tris, eff_fill, mctx, images.as_deref_mut(), needs_images) {
                        hit_masked = true;
                        return true;
                    }
                    super::push_triangles(out, &entry.verts, &entry.tris, true, to_window, |_| eff_fill, clip, fade);
                    return true;
                }
                cache.frame_misses = cache.frame_misses.saturating_add(1);
                false
            });
            if hit {
                return hit_masked;
            }
        }

        let clip_culled = if let Some(mctx) = mask_ctx
            && images.is_some()
            && local_clip.is_none()
            && !dev_style.is_dashed()
            && scratch.local_px.len() >= 16
        {
            if crate::shape::try_expand_stroke_no_planar_into(&scratch.local_px, closed, width_px, dev_style, &mut scratch.verts, &mut scratch.tris) {
                false
            } else if aa::try_push_stroke_mask_direct(out, points, &scratch.local_px, closed, width_px, dev_style, eff_fill, mctx, images.as_deref_mut()) {
                return true;
            } else {
                crate::shape::expand_stroke_clipped_into(&scratch.local_px, closed, width_px, dev_style, &mut scratch.verts, &mut scratch.tris, None)
            }
        } else {
            crate::shape::expand_stroke_clipped_into(&scratch.local_px, closed, width_px, dev_style, &mut scratch.verts, &mut scratch.tris, local_clip)
        };
        if scratch.tris.is_empty() {
            return clip_culled;
        }
        let masked = mask_ctx.is_some_and(|mctx| aa::try_push_stroke_sliver_mask(out, points, &scratch.local_px, closed, width_px, dev_style, &scratch.verts, &scratch.tris, eff_fill, mctx, images, needs_images));
        if !masked {
            super::push_triangles(out, &scratch.verts, &scratch.tris, true, to_window, |_| eff_fill, clip, fade);
        }

        if cacheable {
            STROKE_CACHE.with(|cell| {
                if let Ok(mut cache) = cell.try_borrow_mut() {
                    cache.insert(
                        hash,
                        &scratch.local_px,
                        closed,
                        width_bits,
                        dev_style,
                        &scratch.verts,
                        &scratch.tris,
                    );
                }
            });
        }
        clip_culled || masked
    })
}
