//! Bounded TLS scratch reuse and MRU expansion cache for styled and translucent strokes painted
//! via [`super::push_expanded_stroke`].
//!
//! Both the scratch buffers and the MRU cache are thread-local (shared across all windows/runtimes
//! painting on the same thread) and are cleared on idle rest and hidden-window release via
//! [`clear_stroke_cache`].

use std::cell::{RefCell, RefMut};
use std::hash::{Hash, Hasher};

use crate::render::Instance;
use crate::runtime::paint::pixel_snap;
use crate::shape::{LineCap, LineJoin, StrokeStyle};

const MAX_RETAINED_PTS: usize = 4_096;
const MAX_RETAINED_VERTS: usize = 16_384;
const MAX_RETAINED_TRIS: usize = 24_576;

const MAX_CACHE_ENTRIES: usize = 16;
const MAX_CACHE_VERTS_TOTAL: usize = 16_384;
const MAX_CACHE_ENTRY_PTS: usize = 4_096;
const MAX_CACHE_ENTRY_VERTS: usize = 8_192;
const MAX_CACHE_ENTRY_TRIS: usize = 16_384;

struct PaintStrokeScratch {
    local_px: Vec<[f32; 2]>,
    verts: Vec<[f32; 2]>,
    tris: Vec<([usize; 3], u32)>,
}

impl PaintStrokeScratch {
    const fn new() -> Self {
        Self { local_px: Vec::new(), verts: Vec::new(), tris: Vec::new() }
    }

    fn trim_retained(&mut self) {
        trim_vec(&mut self.local_px, MAX_RETAINED_PTS);
        trim_vec(&mut self.verts, MAX_RETAINED_VERTS);
        trim_vec(&mut self.tris, MAX_RETAINED_TRIS);
    }

    fn clear_all(&mut self) {
        self.local_px = Vec::new();
        self.verts = Vec::new();
        self.tris = Vec::new();
    }
}

#[inline]
fn trim_vec<T>(v: &mut Vec<T>, max_cap: usize) {
    v.clear();
    if v.capacity() > max_cap {
        *v = Vec::new();
    }
}

struct CachedStroke {
    hash: u64,
    closed: bool,
    width_bits: u32,
    cap: LineCap,
    join: LineJoin,
    miter_bits: u32,
    dash_offset_bits: u32,
    dash_array: Vec<f32>,
    points: Vec<[f32; 2]>,
    verts: Vec<[f32; 2]>,
    tris: Vec<([usize; 3], u32)>,
}

impl CachedStroke {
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

    fn overwrite(
        &mut self,
        hash: u64,
        points: &[[f32; 2]],
        closed: bool,
        width_bits: u32,
        style: &StrokeStyle,
        verts: &[[f32; 2]],
        tris: &[([usize; 3], u32)],
    ) {
        self.hash = hash;
        self.closed = closed;
        self.width_bits = width_bits;
        self.cap = style.cap();
        self.join = style.join();
        self.miter_bits = style.miter_limit().to_bits();
        self.dash_offset_bits = style.dash_offset().to_bits();
        self.dash_array.clear();
        self.dash_array.extend_from_slice(style.dash_array());
        if self.points.capacity() > MAX_CACHE_ENTRY_PTS * 2 {
            self.points = Vec::new();
        }
        self.points.clear();
        self.points.extend_from_slice(points);
        if self.verts.capacity() > MAX_CACHE_ENTRY_VERTS * 2 {
            self.verts = Vec::new();
        }
        self.verts.clear();
        self.verts.extend_from_slice(verts);
        if self.tris.capacity() > MAX_CACHE_ENTRY_TRIS * 2 {
            self.tris = Vec::new();
        }
        self.tris.clear();
        self.tris.extend_from_slice(tris);
    }
}

struct StrokeCache {
    entries: Vec<CachedStroke>,
    total_verts: usize,
}

impl StrokeCache {
    const fn new() -> Self {
        Self { entries: Vec::new(), total_verts: 0 }
    }

    fn clear(&mut self) {
        self.entries = Vec::new();
        self.total_verts = 0;
    }

    fn insert(
        &mut self,
        hash: u64,
        points: &[[f32; 2]],
        closed: bool,
        width_bits: u32,
        style: &StrokeStyle,
        verts: &[[f32; 2]],
        tris: &[([usize; 3], u32)],
    ) {
        if points.len() > MAX_CACHE_ENTRY_PTS
            || verts.len() > MAX_CACHE_ENTRY_VERTS
            || tris.len() > MAX_CACHE_ENTRY_TRIS
            || tris.is_empty()
        {
            return;
        }
        let mut recycled: Option<CachedStroke> = None;
        while !self.entries.is_empty()
            && (self.entries.len() >= MAX_CACHE_ENTRIES
                || self.total_verts + verts.len() > MAX_CACHE_VERTS_TOTAL)
        {
            let evicted = self.entries.remove(0);
            self.total_verts = self.total_verts.saturating_sub(evicted.verts.len());
            if recycled.is_none() {
                recycled = Some(evicted);
            }
        }
        if self.total_verts + verts.len() > MAX_CACHE_VERTS_TOTAL {
            return;
        }
        self.total_verts += verts.len();
        let entry = match recycled {
            Some(mut slot) => {
                slot.overwrite(hash, points, closed, width_bits, style, verts, tris);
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
                dash_array: style.dash_array().to_vec(),
                points: points.to_vec(),
                verts: verts.to_vec(),
                tris: tris.to_vec(),
            },
        };
        self.entries.push(entry);
    }
}

thread_local! {
    static PAINT_STROKE_SCRATCH: RefCell<PaintStrokeScratch> =
        const { RefCell::new(PaintStrokeScratch::new()) };
    static STROKE_CACHE: RefCell<StrokeCache> = const { RefCell::new(StrokeCache::new()) };
}

fn with_paint_stroke_scratch<R>(f: impl FnOnce(&mut PaintStrokeScratch) -> R) -> R {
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
    let mut h = rustc_hash::FxHasher::default();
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

/// Drops cached expanded stroke meshes and retained paint scratch buffers on idle rest or hidden
/// window release.
pub(super) fn clear_stroke_cache() {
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

#[cfg(test)]
pub(super) fn stroke_cache_stats() -> (usize, usize) {
    STROKE_CACHE.with(|cell| {
        let cache = cell.borrow();
        (cache.entries.len(), cache.total_verts)
    })
}

/// Expands a styled or translucent stroke in origin-relative device pixels onto non-overlapping
/// `KIND_TRIANGLE` instances, preserving uniform stroke width under `view_box` scaling and
/// matching `KIND_SEGMENT` hairline coverage below 1 device px.
///
/// Output vertices preserve the exact `f32` overlap-free triangulation produced by
/// `expand_stroke_into` rather than post-snapping to the 1/64 px grid, so `push_shape` marks
/// emitted expanded strokes non-shiftable for `PaintKeep` scroll-shift reuse; scroll frames
/// re-place cached `STROKE_CACHE` vertices directly at the new `origin` with bit-exact geometry.
#[allow(clippy::too_many_arguments)]
pub(super) fn push_expanded_stroke(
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
    let raw_width_px = width * stroke_k_px;
    if !raw_width_px.is_finite()
        || raw_width_px <= 0.0
        || !origin[0].is_finite()
        || !origin[1].is_finite()
        || !k[0].is_finite()
        || !k[1].is_finite()
    {
        return;
    }
    let width_px = raw_width_px.max(1.0);
    let weight = raw_width_px.min(1.0);
    let eff_fill = [fill[0] * weight, fill[1] * weight, fill[2] * weight, fill[3] * weight];
    if eff_fill[3] <= 0.0005 {
        return;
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

        let width_bits = width_px.to_bits();
        let cacheable = scratch.local_px.len() <= MAX_CACHE_ENTRY_PTS;
        let hash = if cacheable {
            hash_stroke_key(&scratch.local_px, closed, width_bits, dev_style)
        } else {
            0
        };

        if cacheable {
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
                    if pos != last {
                        let entry = cache.entries.remove(pos);
                        cache.entries.push(entry);
                    }
                    let entry = &cache.entries[last];
                    super::push_triangles(out, &entry.verts, &entry.tris, true, to_window, |_| eff_fill, clip, fade);
                    return true;
                }
                false
            });
            if hit {
                return;
            }
        }

        crate::shape::expand_stroke_into(
            &scratch.local_px,
            closed,
            width_px,
            dev_style,
            &mut scratch.verts,
            &mut scratch.tris,
        );
        if scratch.tris.is_empty() {
            return;
        }
        super::push_triangles(out, &scratch.verts, &scratch.tris, true, to_window, |_| eff_fill, clip, fade);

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
    });
}

#[cfg(test)]
#[path = "stroke_fast_tests.rs"]
mod fast_tests;
