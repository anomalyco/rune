//! Ready-made triangle mesh (`Op::Tris`) emission with pooled thread-local scratch, a uniform-color
//! fast path, and slot-indexed undirected-edge anti-aliasing.

#![forbid(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::collections::hash_map::Entry;

use rune_core::Color;
use rune_core::fx::FxHashMap;
use rune_core::rest_hooks::{hash_usable_cap, register_thread_rest_hook, register_thread_trim_hook};

use crate::render::Instance;
use crate::runtime::paint::blend::premul;

use super::{ShapeCtx, emit_solid_tri, pts_local_on_grid};

/// Minimum premultiplied alpha kept visible in `Op::Tris` (matches `shape.rs`'s `<= 0.0005` cull).
const MIN_VISIBLE_ALPHA: f32 = 0.0005;
/// Logical triangle-entry floor retained per pooled triangle buffer after an active thread trim.
const ACTIVE_TRIM_CAP: usize = 64;
/// Logical triangle-entry ceiling retained per pooled triangle buffer between calls in steady state.
const MAX_RETAINED_CAP: usize = 512;
/// Logical edge-entry floor retained after active trim (`hash_usable_cap(192) == 224` on `edges`).
const ACTIVE_TRIM_EDGE_CAP: usize = ACTIVE_TRIM_CAP * 3;
/// Logical edge-entry ceiling retained between calls (`hash_usable_cap(1536) == 1792` on `edges`).
const MAX_RETAINED_EDGE_CAP: usize = MAX_RETAINED_CAP * 3;
/// Maximum triangle count whose `<= 3 * count` undirected edges fit in `u32` slot indices.
const MAX_SLOT_TRIS: usize = (u32::MAX as usize) / 3;

type EdgeKey = ([i64; 2], [i64; 2]);

/// Dense 1-byte per-unique-edge AA flag indexed by the `u32` slot stored in `edges`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct EdgeSlot {
    unique: bool,
}

/// Compact kept-triangle record referencing its source triangle index and three [`EdgeSlot`]
/// indices (16 bytes instead of 72-byte coordinate tuples plus separate `fills` and `tris` vecs).
#[derive(Clone, Copy, Debug)]
struct KeptTri {
    tri: u32,
    edges: [u32; 3],
}

const _: () = assert!(size_of::<EdgeSlot>() == 1);
const _: () = assert!(size_of::<KeptTri>() == 16);
const _: () = assert!(hash_usable_cap(ACTIVE_TRIM_EDGE_CAP) == 224);
const _: () = assert!(hash_usable_cap(MAX_RETAINED_EDGE_CAP) == 1792);

/// Reusable scratch storage for `Op::Tris` palette premultiplication, undirected-edge counting,
/// and kept-triangle emission, avoiding transient per-call heap allocations in steady state.
#[derive(Default)]
struct TrisScratch {
    palette: Vec<[f32; 4]>,
    edges: FxHashMap<EdgeKey, u32>,
    edge_slots: Vec<EdgeSlot>,
    kept: Vec<KeptTri>,
}

impl TrisScratch {
    #[inline]
    fn clear(&mut self) {
        self.palette.clear();
        self.edges.clear();
        self.edge_slots.clear();
        self.kept.clear();
    }

    #[inline]
    fn has_capacity(&self) -> bool {
        self.palette.capacity() > 0
            || self.edges.capacity() > 0
            || self.edge_slots.capacity() > 0
            || self.kept.capacity() > 0
    }
}

rune_core::tls::thread_local! {
    static TRIS_SCRATCH: RefCell<Option<TrisScratch>> = const { RefCell::new(None) };
    static TRIS_REST_EPOCH: Cell<u64> = const { Cell::new(0) };
    static TRIS_HOOKS_REGISTERED: Cell<bool> = const { Cell::new(false) };
}

#[inline]
fn take_scratch() -> Option<TrisScratch> {
    TRIS_SCRATCH
        .try_with(|cell| cell.try_borrow_mut().ok().and_then(|mut slot| slot.take()))
        .ok()
        .flatten()
}

#[inline]
fn bump_rest_epoch() -> Option<u64> {
    TRIS_REST_EPOCH
        .try_with(|epoch| {
            let next = epoch.get().wrapping_add(1);
            epoch.set(next);
            next
        })
        .ok()
}

#[inline]
fn clear_and_cap_vec<T>(vec: &mut Vec<T>, max_cap: usize) -> bool {
    vec.clear();
    if vec.capacity() > max_cap {
        vec.shrink_to(max_cap);
        if vec.capacity() > max_cap { *vec = Vec::new(); }
    }
    vec.capacity() > 0
}

#[inline]
fn clear_and_cap_edges(map: &mut FxHashMap<EdgeKey, u32>, max_cap: usize) -> bool {
    map.clear();
    let bound = hash_usable_cap(max_cap);
    if map.capacity() > bound {
        map.shrink_to(max_cap);
        if map.capacity() > bound { *map = FxHashMap::default(); }
    }
    map.capacity() > 0
}

#[inline]
fn clear_and_cap_scratch(scratch: &mut TrisScratch, tri_cap: usize, edge_cap: usize) -> bool {
    let keep_palette = clear_and_cap_vec(&mut scratch.palette, tri_cap);
    let keep_edges = clear_and_cap_edges(&mut scratch.edges, edge_cap);
    let keep_slots = clear_and_cap_vec(&mut scratch.edge_slots, edge_cap);
    let keep_kept = clear_and_cap_vec(&mut scratch.kept, tri_cap);
    keep_palette || keep_edges || keep_slots || keep_kept
}

fn park_scratch(scratch: TrisScratch, expected_epoch: u64) {
    let stale_epoch = expected_epoch.wrapping_add(1);
    let mut incoming = Some(scratch);
    TRIS_SCRATCH
        .try_with(|cell| {
            if let Ok(mut slot) = cell.try_borrow_mut()
                && slot.is_none()
                && TRIS_REST_EPOCH.try_with(Cell::get).unwrap_or(stale_epoch) == expected_epoch
            {
                *slot = incoming.take();
            }
        })
        .ok();
    drop(incoming);
}

fn trim_tris_scratch() {
    let epoch = bump_rest_epoch();
    let Some(mut scratch) = take_scratch() else { return };
    let Some(epoch) = epoch else { drop(scratch); return; };
    if clear_and_cap_scratch(&mut scratch, ACTIVE_TRIM_CAP, ACTIVE_TRIM_EDGE_CAP) {
        park_scratch(scratch, epoch);
    }
}

fn release_tris_scratch() {
    bump_rest_epoch();
    let evicted = take_scratch();
    drop(evicted);
}

#[cold]
#[inline(never)]
fn register_tris_hooks() {
    register_thread_trim_hook(trim_tris_scratch);
    register_thread_rest_hook(release_tris_scratch);
}

struct TrisScratchGuard {
    scratch: TrisScratch,
    rest_epoch: u64,
}

impl Drop for TrisScratchGuard {
    fn drop(&mut self) {
        if std::thread::panicking() || !self.scratch.has_capacity() {
            self.scratch.clear();
            return;
        }
        let stale_epoch = self.rest_epoch.wrapping_add(1);
        if TRIS_REST_EPOCH.try_with(Cell::get).unwrap_or(stale_epoch) != self.rest_epoch {
            self.scratch.clear();
            return;
        }
        let mut scratch = std::mem::take(&mut self.scratch);
        if clear_and_cap_scratch(&mut scratch, MAX_RETAINED_CAP, MAX_RETAINED_EDGE_CAP) {
            park_scratch(scratch, self.rest_epoch);
        }
    }
}

/// Runs `f` with a cleared [`TrisScratch`] taken from this thread's slot, or a fresh fallback
/// when entered re-entrantly, under borrow contention, or during TLS teardown.
fn with_tris_scratch<R>(f: impl FnOnce(&mut TrisScratch) -> R) -> R {
    if !TRIS_HOOKS_REGISTERED.try_with(|flag| flag.replace(true)).unwrap_or(true) {
        register_tris_hooks();
    }
    let rest_epoch = TRIS_REST_EPOCH.try_with(Cell::get).unwrap_or(0);
    let mut scratch = take_scratch().unwrap_or_default();
    scratch.clear();
    let mut guard = TrisScratchGuard { scratch, rest_epoch };
    let out = f(&mut guard.scratch);
    drop(guard);
    out
}

#[inline]
fn point_finite(p: [f32; 2]) -> bool { p[0].is_finite() && p[1].is_finite() }

#[inline]
fn quantize_point(p: [f32; 2]) -> [i64; 2] { [(p[0] * 64.0).round() as i64, (p[1] * 64.0).round() as i64] }

#[inline]
fn edge_key(u: [i64; 2], v: [i64; 2]) -> EdgeKey { if u <= v { (u, v) } else { (v, u) } }

#[inline]
fn color_bits_eq(a: Color, b: Color) -> bool {
    a.r.to_bits() == b.r.to_bits()
        && a.g.to_bits() == b.g.to_bits()
        && a.b.to_bits() == b.b.to_bits()
        && a.a.to_bits() == b.a.to_bits()
}

#[inline]
fn single_tri_aa(qa: [i64; 2], qb: [i64; 2], qc: [i64; 2]) -> u32 {
    let (e0, e1, e2) = (edge_key(qa, qb), edge_key(qb, qc), edge_key(qc, qa));
    u32::from(e0 != e1 && e0 != e2) | (u32::from(e1 != e0 && e1 != e2) << 1) | (u32::from(e2 != e0 && e2 != e1) << 2)
}

#[inline]
fn record_edge(edges: &mut FxHashMap<EdgeKey, u32>, edge_slots: &mut Vec<EdgeSlot>, u: [i64; 2], v: [i64; 2]) -> u32 {
    match edges.entry(edge_key(u, v)) {
        Entry::Occupied(entry) => {
            let slot = *entry.get();
            edge_slots[slot as usize].unique = false;
            slot
        }
        Entry::Vacant(entry) => {
            debug_assert!(edge_slots.len() < u32::MAX as usize);
            let slot = edge_slots.len() as u32;
            entry.insert(slot);
            edge_slots.push(EdgeSlot { unique: true });
            slot
        }
    }
}

#[inline]
fn record_tri_edges(scratch: &mut TrisScratch, ti: usize, a: [f32; 2], b: [f32; 2], c: [f32; 2]) {
    let (qa, qb, qc) = (quantize_point(a), quantize_point(b), quantize_point(c));
    let e0 = record_edge(&mut scratch.edges, &mut scratch.edge_slots, qa, qb);
    let e1 = record_edge(&mut scratch.edges, &mut scratch.edge_slots, qb, qc);
    let e2 = record_edge(&mut scratch.edges, &mut scratch.edge_slots, qc, qa);
    scratch.kept.push(KeptTri { tri: ti as u32, edges: [e0, e1, e2] });
}

#[inline]
fn reserve_edge_scratch(scratch: &mut TrisScratch, count: usize) {
    let edge_hint = count * 3;
    scratch.edges.reserve(edge_hint);
    scratch.edge_slots.reserve(edge_hint);
    scratch.kept.reserve(count);
}

#[inline]
fn aa_mask_for(edge_slots: &[EdgeSlot], edges: [u32; 3]) -> u32 {
    u32::from(edge_slots[edges[0] as usize].unique)
        | (u32::from(edge_slots[edges[1] as usize].unique) << 1)
        | (u32::from(edge_slots[edges[2] as usize].unique) << 2)
}

/// Emits ready-made triangles (`3 * k` vertices) into `out`.
///
/// Undirected edges are counted by endpoints quantized to 1/64 pt across all visible finite
/// triangles; edges seen once get AA fringe, while shared interior edges stay hard. Sets
/// `*unshiftable` when any vertex is off the local 1/64 px grid once at least one palette entry
/// passes the visibility check.
#[inline]
pub(super) fn push_ready_tris(
    out: &mut Vec<Instance>, points: &[[f32; 2]], colors: &[Color], ctx: &ShapeCtx, unshiftable: &mut bool,
) {
    push_ready_tris_at(
        out, points, colors, ctx.k, ctx.quantize, ctx.opacity, ctx.srgb, ctx.clip, ctx.fade,
        unshiftable, |p| ctx.at(p),
    );
}

#[allow(clippy::too_many_arguments)]
fn push_ready_tris_at(
    out: &mut Vec<Instance>, points: &[[f32; 2]], colors: &[Color], k: [f32; 2], quantize: bool,
    opacity: f32, srgb: bool, clip: [f32; 4], fade: [f32; 4], unshiftable: &mut bool,
    at: impl Fn([f32; 2]) -> [f32; 2],
) {
    let Some((&first_color, rest_colors)) = colors.split_first() else { return };
    if points.len() < 3 { return; }
    let count = points.len() / 3;
    if rest_colors.iter().all(|&c| color_bits_eq(c, first_color)) {
        let fill = premul(first_color, opacity, srgb);
        if fill[3] <= MIN_VISIBLE_ALPHA { return; }
        *unshiftable |= !pts_local_on_grid(points, k, quantize);
        emit_uniform_tris(out, points, count, fill, clip, fade, &at);
        return;
    }

    // Check every entry in `colors` (including entries beyond `count`) before updating
    // `*unshiftable` or touching TLS. Both `Color::premul` and `Color::premul_srgb` compute
    // `a = c.a * opacity`; keeping `<=` ensures `NaN` alpha stays unculled.
    if colors.iter().all(|&c| c.a * opacity <= MIN_VISIBLE_ALPHA) { return; }
    *unshiftable |= !pts_local_on_grid(points, k, quantize);
    let used = &colors[..colors.len().min(count)];
    if colors.len() > count && used[1..].iter().all(|&c| color_bits_eq(c, used[0])) {
        let fill = premul(used[0], opacity, srgb);
        if fill[3] <= MIN_VISIBLE_ALPHA { return; }
        emit_uniform_tris(out, points, count, fill, clip, fade, &at);
        return;
    }
    if count > MAX_SLOT_TRIS {
        let palette: Vec<[f32; 4]> = used.iter().map(|&c| premul(c, opacity, srgb)).collect();
        let last_color = palette.len() - 1;
        push_tris_wide(out, points, count, clip, fade, &at, &|ti| palette[ti.min(last_color)]);
        return;
    }
    with_tris_scratch(|scratch| {
        push_multi_tris_pooled(scratch, out, points, count, used, opacity, srgb, clip, fade, &at);
    });
}

#[allow(clippy::too_many_arguments)]
fn emit_uniform_tris(
    out: &mut Vec<Instance>, points: &[[f32; 2]], count: usize, fill: [f32; 4],
    clip: [f32; 4], fade: [f32; 4], at: &impl Fn([f32; 2]) -> [f32; 2],
) {
    if count == 1 {
        let (a, b, c) = (points[0], points[1], points[2]);
        if !point_finite(a) || !point_finite(b) || !point_finite(c) { return; }
        let aa = single_tri_aa(quantize_point(a), quantize_point(b), quantize_point(c));
        let packed_fade = crate::render::pack_fade(fade, clip, clip);
        emit_solid_tri(out, at(a), at(b), at(c), aa, 0, &|_| fill, clip, packed_fade);
        return;
    }
    if count > MAX_SLOT_TRIS {
        push_tris_wide(out, points, count, clip, fade, at, &|_| fill);
        return;
    }
    with_tris_scratch(|scratch| push_uniform_tris_pooled(scratch, out, points, count, fill, clip, fade, at));
}

#[allow(clippy::too_many_arguments)]
fn push_uniform_tris_pooled(
    scratch: &mut TrisScratch, out: &mut Vec<Instance>, points: &[[f32; 2]], count: usize,
    fill: [f32; 4], clip: [f32; 4], fade: [f32; 4], at: &impl Fn([f32; 2]) -> [f32; 2],
) {
    reserve_edge_scratch(scratch, count);
    for ti in 0..count {
        let base = ti * 3;
        let (a, b, c) = (points[base], points[base + 1], points[base + 2]);
        if !point_finite(a) || !point_finite(b) || !point_finite(c) { continue; }
        record_tri_edges(scratch, ti, a, b, c);
    }
    if scratch.kept.is_empty() { return; }
    let packed_fade = crate::render::pack_fade(fade, clip, clip);
    for &kept in &scratch.kept {
        let base = (kept.tri as usize) * 3;
        let aa = aa_mask_for(&scratch.edge_slots, kept.edges);
        emit_solid_tri(out, at(points[base]), at(points[base + 1]), at(points[base + 2]), aa, 0, &|_| fill, clip, packed_fade);
    }
}

#[allow(clippy::too_many_arguments)]
fn push_multi_tris_pooled(
    scratch: &mut TrisScratch, out: &mut Vec<Instance>, points: &[[f32; 2]], count: usize,
    used_colors: &[Color], opacity: f32, srgb: bool, clip: [f32; 4], fade: [f32; 4],
    at: &impl Fn([f32; 2]) -> [f32; 2],
) {
    scratch.palette.reserve(used_colors.len());
    scratch.palette.extend(used_colors.iter().map(|&c| premul(c, opacity, srgb)));
    let last_color = scratch.palette.len() - 1;
    reserve_edge_scratch(scratch, count);
    for ti in 0..count {
        if scratch.palette[ti.min(last_color)][3] <= MIN_VISIBLE_ALPHA { continue; }
        let base = ti * 3;
        let (a, b, c) = (points[base], points[base + 1], points[base + 2]);
        if !point_finite(a) || !point_finite(b) || !point_finite(c) { continue; }
        record_tri_edges(scratch, ti, a, b, c);
    }
    if scratch.kept.is_empty() { return; }
    let packed_fade = crate::render::pack_fade(fade, clip, clip);
    let palette = &scratch.palette;
    for &kept in &scratch.kept {
        let tri = kept.tri as usize;
        let base = tri * 3;
        let aa = aa_mask_for(&scratch.edge_slots, kept.edges);
        emit_solid_tri(out, at(points[base]), at(points[base + 1]), at(points[base + 2]), aa, tri.min(last_color), &|i| palette[i], clip, packed_fade);
    }
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn push_tris_wide(
    out: &mut Vec<Instance>, points: &[[f32; 2]], count: usize, clip: [f32; 4], fade: [f32; 4],
    at: &impl Fn([f32; 2]) -> [f32; 2], fill_at: &impl Fn(usize) -> [f32; 4],
) {
    let mut edges: FxHashMap<EdgeKey, bool> = FxHashMap::default();
    for ti in 0..count {
        if fill_at(ti)[3] <= MIN_VISIBLE_ALPHA { continue; }
        let base = ti * 3;
        let (a, b, c) = (points[base], points[base + 1], points[base + 2]);
        if !point_finite(a) || !point_finite(b) || !point_finite(c) { continue; }
        let (qa, qb, qc) = (quantize_point(a), quantize_point(b), quantize_point(c));
        for key in [edge_key(qa, qb), edge_key(qb, qc), edge_key(qc, qa)] {
            edges.entry(key).and_modify(|unique| *unique = false).or_insert(true);
        }
    }
    if edges.is_empty() { return; }
    let packed_fade = crate::render::pack_fade(fade, clip, clip);
    for ti in 0..count {
        let fill = fill_at(ti);
        if fill[3] <= MIN_VISIBLE_ALPHA { continue; }
        let base = ti * 3;
        let (a, b, c) = (points[base], points[base + 1], points[base + 2]);
        if !point_finite(a) || !point_finite(b) || !point_finite(c) { continue; }
        let (qa, qb, qc) = (quantize_point(a), quantize_point(b), quantize_point(c));
        let aa = u32::from(edges.get(&edge_key(qa, qb)).copied().unwrap_or(false))
            | (u32::from(edges.get(&edge_key(qb, qc)).copied().unwrap_or(false)) << 1)
            | (u32::from(edges.get(&edge_key(qc, qa)).copied().unwrap_or(false)) << 2);
        emit_solid_tri(out, at(a), at(b), at(c), aa, 0, &|_| fill, clip, packed_fade);
    }
}

#[cfg(test)]
#[path = "tris_fast_tests.rs"]
mod fast_tests;
