//! `O(dirty + S)` damage-rect and exact `ScrollBlit` hint emission from [`SpatialTree`] and
//! [`DrawChunk`] metadata (EG1-PR7). Fails closed whenever a tight superset of changed pixels
//! cannot be proved. Zero heap allocations per frame and `0 B` heap when spatial nodes are off.
#![forbid(unsafe_code)]

use std::sync::atomic::{AtomicU64, Ordering};
use rune_paint::{MAX_SPATIAL_NODES, NO_CLIP, SpatialNode, unpack_fade};
use super::spatial::{DrawChunk, PrevDrawChunk, PrevSpatialScope, SpatialEntry, SpatialTree};

/// Inline dirty-rectangle capacity matching `rune_render_core::damaged::MAX_RECTS`.
#[doc(hidden)] pub const MAX_HINT_RECTS: usize = 8;
/// Sentinel `local_bounds` for non-finite or out-of-range coordinates (fail closed).
#[doc(hidden)] pub const UNBOUNDED_LOCAL_BOUNDS: [i32; 4] = [i32::MIN, i32::MIN, i32::MAX, i32::MAX];
/// Sentinel `local_bounds` for an empty chunk.
#[doc(hidden)] pub const EMPTY_LOCAL_BOUNDS: [i32; 4] = [0, 0, 0, 0];

const OPEN_EDGE: f32 = 1e6 - 1.0;
const NEAR_PX: u32 = 16;
const MAX_TRACKED_CHUNKS: usize = 256;
const LOCAL_COORD_LIMIT: f32 = 1.0e8;
const MAX_VP_DIM: f32 = 65_536.0;
static NEXT_GENERATION: AtomicU64 = AtomicU64::new(1);

/// Returns a globally unique, non-zero monotonic generation for one emitted spatial frame.
#[inline] #[doc(hidden)] pub fn next_generation() -> u64 {
    let g = NEXT_GENERATION.fetch_add(1, Ordering::Relaxed);
    if g == 0 { 1 } else { g }
}

/// Validity stamp binding [`FrameDamageHints`] to its instance stream, spatial hash, and drawn gen.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct DamageHintsStamp {
    #[doc(hidden)] pub instances: (u64, u64, u64, usize), #[doc(hidden)] pub spatial_hash: u64, #[doc(hidden)] pub drawn_gen: u64,
}

/// Rigid integer pixel shift inside `rect` (`[x0, y0, x1, y1]` exclusive device pixels).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct SpatialScrollBlitHint { #[doc(hidden)] pub rect: [u32; 4], #[doc(hidden)] pub delta: [i32; 2] }

impl SpatialScrollBlitHint {
    /// Converts `(rect, delta)` into non-empty `(src, dst)` (`[x0, y0, x1, y1]`) or `None`.
    #[inline] #[doc(hidden)] pub fn to_src_dst(self) -> Option<([u32; 4], [u32; 4])> {
        let ([x0, y0, x1, y1], [dx, dy]) = (self.rect, self.delta);
        if x1 <= x0 || y1 <= y0 || (dx == 0 && dy == 0) { return None; }
        let ((cw, ch), (adx, ady)) = ((x1 - x0, y1 - y0), (dx.unsigned_abs(), dy.unsigned_abs()));
        if adx >= cw || ady >= ch { return None; }
        let (w, h) = (cw - adx, ch - ady);
        let (sx, tx) = if dx >= 0 { (x0, x0 + adx) } else { (x0 + adx, x0) };
        let (sy, ty) = if dy >= 0 { (y0, y0 + ady) } else { (y0 + ady, y0) };
        Some(([sx, sy, sx + w, sy + h], [tx, ty, tx + w, ty + h]))
    }
}

/// Single-frame inline damage description transitioning from `prev_generation` to `generation`.
/// Rectangles use `[x0, y0, x1, y1]` exclusive device pixels clamped to `size`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct FrameDamageHints {
    dirty: [[u32; 4]; MAX_HINT_RECTS], dirty_len: u8,
    #[doc(hidden)] pub scroll_blit: Option<SpatialScrollBlitHint>, #[doc(hidden)] pub full_reason: Option<&'static str>,
    #[doc(hidden)] pub size: (u32, u32), #[doc(hidden)] pub prev_generation: u64, #[doc(hidden)] pub generation: u64,
    #[doc(hidden)] pub stamp: DamageHintsStamp,
}

impl FrameDamageHints {
    #[inline] #[allow(clippy::too_many_arguments)] const fn new(dirty: [[u32; 4]; MAX_HINT_RECTS], dirty_len: u8, scroll_blit: Option<SpatialScrollBlitHint>, full_reason: Option<&'static str>, size: (u32, u32), prev_generation: u64, generation: u64, stamp: DamageHintsStamp) -> Self { Self { dirty, dirty_len, scroll_blit, full_reason, size, prev_generation, generation, stamp } }
    #[inline] #[doc(hidden)] pub const fn full(prev: u64, frame: u64, size: (u32, u32), stamp: DamageHintsStamp, why: &'static str) -> Self { Self::new([[0; 4]; MAX_HINT_RECTS], 0, None, Some(why), size, prev, frame, stamp) }
    #[inline] #[doc(hidden)] pub const fn empty(prev: u64, frame: u64, size: (u32, u32), stamp: DamageHintsStamp) -> Self { Self::new([[0; 4]; MAX_HINT_RECTS], 0, None, None, size, prev, frame, stamp) }
    #[inline] #[doc(hidden)] pub const fn from_rects(rects: &HintRects, prev: u64, frame: u64, size: (u32, u32), stamp: DamageHintsStamp) -> Self { Self::new(rects.items, rects.len, None, None, size, prev, frame, stamp) }
    #[inline] #[doc(hidden)] pub fn dirty_rects(&self) -> &[[u32; 4]] { &self.dirty[..usize::from(self.dirty_len)] }
    #[inline] #[doc(hidden)] pub const fn is_empty(&self) -> bool { self.full_reason.is_none() && self.scroll_blit.is_none() && self.dirty_len == 0 }
}

#[derive(Clone, Copy, Default)]
#[doc(hidden)] pub struct HintRects { items: [[u32; 4]; MAX_HINT_RECTS], len: u8 }

impl HintRects {
    #[inline] fn push(&mut self, mut r: [u32; 4]) -> bool {
        if r[2] <= r[0] || r[3] <= r[1] { return true; }
        loop {
            let n = usize::from(self.len);
            let Some(i) = (0..n).find(|&i| near_u32(self.items[i], r)) else { break };
            r = join_u32(self.items[i], r);
            self.items[i] = self.items[n - 1];
            self.len -= 1;
        }
        let n = usize::from(self.len);
        if n >= MAX_HINT_RECTS { return false; }
        self.items[n] = r;
        self.len += 1;
        true
    }
    #[inline] fn push_opt(&mut self, r: Option<[u32; 4]>) -> bool { r.is_none_or(|r| self.push(r)) }
    #[inline] fn total_area(&self) -> u64 { self.items[..usize::from(self.len)].iter().fold(0u64, |a, &r| a.saturating_add(area_u32(r))) }
}

#[inline] fn near_u32(a: [u32; 4], b: [u32; 4]) -> bool {
    a[0] <= b[2].saturating_add(NEAR_PX) && b[0] <= a[2].saturating_add(NEAR_PX)
        && a[1] <= b[3].saturating_add(NEAR_PX) && b[1] <= a[3].saturating_add(NEAR_PX)
}
#[inline] fn join_u32(a: [u32; 4], b: [u32; 4]) -> [u32; 4] { [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])] }
#[inline] fn area_u32(r: [u32; 4]) -> u64 {
    if r[2] <= r[0] || r[3] <= r[1] { 0 } else { u64::from(r[2] - r[0]).saturating_mul(u64::from(r[3] - r[1])) }
}
#[inline] fn intersect_u32(a: [u32; 4], b: [u32; 4]) -> Option<[u32; 4]> {
    let r = [a[0].max(b[0]), a[1].max(b[1]), a[2].min(b[2]), a[3].min(b[3])];
    (r[2] > r[0] && r[3] > r[1]).then_some(r)
}
#[inline] fn shift_rect_clamped(r: [u32; 4], dx: i32, dy: i32, b: [u32; 4]) -> Option<[u32; 4]> {
    let cl = |v: u32, d: i32, lo: u32, hi: u32| (i64::from(v) + i64::from(d)).clamp(i64::from(lo), i64::from(hi)) as u32;
    let out = [cl(r[0], dx, b[0], b[2]), cl(r[1], dy, b[1], b[3]), cl(r[2], dx, b[0], b[2]), cl(r[3], dy, b[1], b[3])];
    (out[2] > out[0] && out[3] > out[1]).then_some(out)
}
#[inline] #[doc(hidden)] pub const fn bg_safe_get(mask: [u64; 4], sid: usize) -> bool { sid < MAX_SPATIAL_NODES && ((mask[sid / 64] >> (sid % 64)) & 1) != 0 }
#[inline] #[doc(hidden)] pub const fn bg_safe_set(mask: &mut [u64; 4], sid: usize) { if sid < MAX_SPATIAL_NODES { mask[sid / 64] |= 1u64 << (sid % 64); } }

/// Converts a `[0.0, 0.0, w, h]` device-pixel viewport into exact `(u32, u32)` bounds.
#[inline] #[doc(hidden)] pub fn vp_to_size(vp: [f32; 4]) -> Option<(u32, u32)> {
    if vp[0] != 0.0 || vp[1] != 0.0 || !vp[2].is_finite() || !vp[3].is_finite() { return None; }
    let (rw, rh) = (vp[2].round(), vp[3].round());
    (rw > 0.0 && rh > 0.0 && rw <= MAX_VP_DIM && rh <= MAX_VP_DIM && (vp[2] - rw).abs() <= 1e-3 && (vp[3] - rh).abs() <= 1e-3).then_some((rw as u32, rh as u32))
}

#[inline] fn union_local_inner(acc: &mut [i32; 4], x0: f32, y0: f32, x1: f32, y1: f32, clip: [f32; 4], pad: f32) {
    if *acc == UNBOUNDED_LOCAL_BOUNDS { return; }
    if clip.iter().any(|v| v.is_nan()) || [x0, y0, x1, y1].iter().any(|v| v.is_nan()) { *acc = UNBOUNDED_LOCAL_BOUNDS; return; }
    if !(x1 > x0 && y1 > y0 && clip[2] > clip[0] && clip[3] > clip[1]) { return; }
    let (lx0, ly0, lx1, ly1) = (x0.max(clip[0]) - pad, y0.max(clip[1]) - pad, x1.min(clip[2]) + pad, y1.min(clip[3]) + pad);
    if !(lx1 > lx0 && ly1 > ly0) { return; }
    if [lx0, ly0, lx1, ly1].iter().any(|v| !v.is_finite() || v.abs() > LOCAL_COORD_LIMIT) { *acc = UNBOUNDED_LOCAL_BOUNDS; return; }
    let r = [lx0.floor() as i32, ly0.floor() as i32, lx1.ceil() as i32, ly1.ceil() as i32];
    if r[2] <= r[0] || r[3] <= r[1] { return; }
    *acc = if acc[2] <= acc[0] || acc[3] <= acc[1] { r } else { [acc[0].min(r[0]), acc[1].min(r[1]), acc[2].max(r[2]), acc[3].max(r[3])] };
}
#[inline] #[doc(hidden)] pub fn union_local_bounds(acc: &mut [i32; 4], x0: f32, y0: f32, x1: f32, y1: f32, clip: [f32; 4]) { union_local_inner(acc, x0, y0, x1, y1, clip, 1.0); }
#[inline] #[doc(hidden)] pub fn union_local_bounds_exact(acc: &mut [i32; 4], x0: f32, y0: f32, x1: f32, y1: f32, clip: [f32; 4]) { union_local_inner(acc, x0, y0, x1, y1, clip, 0.0); }
#[inline] fn node_eq_bits(a: SpatialNode, b: SpatialNode) -> bool {
    a.offset.map(f32::to_bits) == b.offset.map(f32::to_bits) && a.opacity.to_bits() == b.opacity.to_bits()
        && a.meta == b.meta && a.clip.map(f32::to_bits) == b.clip.map(f32::to_bits) && a.fade == b.fade
}

/// Returns `Some([x0, y0, x1, y1])` when `clip` has exact integer finite (or open) edges.
#[inline] #[doc(hidden)] pub fn exact_int_clip(clip: [f32; 4], size: (u32, u32)) -> Option<[u32; 4]> {
    if clip.iter().any(|v| v.is_nan()) || !(clip[2] > clip[0] && clip[3] > clip[1]) { return None; }
    let edge = |e: f32, dim: u32| -> Option<u32> {
        if e.abs() >= OPEN_EDGE { Some(if e <= -OPEN_EDGE { 0 } else { dim }) }
        else { (e.is_finite() && e.fract() == 0.0).then(|| f64::from(e).clamp(0.0, f64::from(dim)) as u32) }
    };
    let r = [edge(clip[0], size.0)?, edge(clip[1], size.1)?, edge(clip[2], size.0)?, edge(clip[3], size.1)?];
    (r[2] > r[0] && r[3] > r[1]).then_some(r)
}

#[inline] fn try_outer_clip(clip: [f32; 4], size: (u32, u32)) -> Option<Option<[u32; 4]>> {
    if clip.iter().any(|v| v.is_nan()) { return None; }
    if !(clip[2] > clip[0] && clip[3] > clip[1]) { return Some(None); }
    let edge = |e: f32, hi: bool, dim: u32| -> u32 {
        if e <= -OPEN_EDGE { return 0; }
        if e >= OPEN_EDGE { return dim; }
        let v = if e.fract() == 0.0 { f64::from(e) } else if hi { (f64::from(e) + 1.0).ceil() } else { (f64::from(e) - 1.0).floor() };
        v.clamp(0.0, f64::from(dim)) as u32
    };
    let r = [edge(clip[0], false, size.0), edge(clip[1], false, size.1), edge(clip[2], true, size.0), edge(clip[3], true, size.1)];
    Some((r[2] > r[0] && r[3] > r[1]).then_some(r))
}

/// Projects chunk `local` bounds through `node` into clamped viewport coordinates.
/// Returns `None` when unbounded/non-finite (fail closed) and `Some(None)` when clipped away.
#[inline] #[doc(hidden)] pub fn try_chunk_world_rect(local: [i32; 4], node: &SpatialNode, size: (u32, u32)) -> Option<Option<[u32; 4]>> {
    if local == UNBOUNDED_LOCAL_BOUNDS || !node.offset[0].is_finite() || !node.offset[1].is_finite() { return None; }
    if local[2] <= local[0] || local[3] <= local[1] { return Some(None); }
    let Some(clip_u) = try_outer_clip(node.clip, size)? else { return Some(None); };
    let pad = if node.offset[0].fract() == 0.0 && node.offset[1].fract() == 0.0 { 0.0 } else { 1.0 };
    let (ox, oy) = (f64::from(node.offset[0]), f64::from(node.offset[1]));
    let (fw, fh) = (f64::from(size.0), f64::from(size.1));
    let r = [(f64::from(local[0]) + ox - pad).floor().clamp(0.0, fw) as u32, (f64::from(local[1]) + oy - pad).floor().clamp(0.0, fh) as u32, (f64::from(local[2]) + ox + pad).ceil().clamp(0.0, fw) as u32, (f64::from(local[3]) + oy + pad).ceil().clamp(0.0, fh) as u32];
    Some((r[2] > r[0] && r[3] > r[1]).then(|| intersect_u32(r, clip_u)).flatten())
}

#[inline] fn is_sticky_child_of(entries: &[SpatialEntry], sid: u16, parent: u16) -> bool {
    sid != 0 && entries.get(usize::from(sid)).is_some_and(|e| e.is_sticky() && e.parent == parent)
}
#[inline] fn is_live_or_rigid(entries: &[SpatialEntry], sid: u16) -> bool {
    sid != 0 && entries.get(usize::from(sid)).is_some_and(|e| e.is_live_rect() || e.is_rigid_translate())
}
#[allow(clippy::too_many_arguments)]
#[inline] fn is_comoving_rigid_child(entries: &[SpatialEntry], prev: &[SpatialNode], cur: &[SpatialNode], sid: u16, parent: u16, p_clip: [f32; 4], c_clip: [f32; 4], dx: i32, dy: i32) -> bool {
    let ci = usize::from(sid);
    if sid == 0 || !entries.get(ci).is_some_and(|e| e.is_rigid_translate() && e.parent == parent) { return false; }
    let (Some(pn), Some(cn)) = (prev.get(ci), cur.get(ci)) else { return false; };
    pn.offset.iter().chain(&cn.offset).all(|v| v.is_finite() && v.fract() == 0.0)
        && f64::from(cn.offset[0]) - f64::from(pn.offset[0]) == f64::from(dx)
        && f64::from(cn.offset[1]) - f64::from(pn.offset[1]) == f64::from(dy)
        && pn.clip.map(f32::to_bits) == p_clip.map(f32::to_bits) && cn.clip.map(f32::to_bits) == c_clip.map(f32::to_bits)
        && pn.meta == cn.meta && pn.fade == cn.fade && pn.opacity.to_bits() == cn.opacity.to_bits()
}
#[inline] fn is_scroll_descendant_of(entries: &[SpatialEntry], mut sid: u16, root: u16) -> bool {
    while sid != 0 && sid != root {
        let Some(e) = entries.get(usize::from(sid)).filter(|e| e.is_scroll()) else { return false; };
        if e.parent >= sid { return false; }
        sid = e.parent;
    }
    sid == root
}
#[inline] fn clip_edge_comoves(pe: f32, ce: f32, d: i32, lo: f64, hi: f64, is_hi: bool, exact: bool) -> bool {
    if !pe.is_finite() || !ce.is_finite() { return false; }
    if pe.abs() >= OPEN_EDGE { return ce.to_bits() == pe.to_bits(); }
    if ce.abs() >= OPEN_EDGE { return false; }
    if d == 0 { return ce.to_bits() == pe.to_bits(); }
    let (p, c, shift) = (f64::from(pe), f64::from(ce), f64::from(pe) + f64::from(d));
    if exact { return c == shift; }
    if !is_hi {
        if d < 0 { c == shift.max(lo) } else if p == lo { c >= lo && c <= lo + f64::from(d) } else { c == shift }
    } else if d > 0 {
        c == shift.min(hi)
    } else if p == hi {
        c >= hi + f64::from(d) && c <= hi
    } else {
        c == shift
    }
}
#[allow(clippy::too_many_arguments)]
#[inline] fn is_comoving_scroll_descendant(entries: &[SpatialEntry], prev: &[SpatialNode], cur: &[SpatialNode], mut sid: u16, root: u16, outer_clip: [f32; 4], dx: i32, dy: i32) -> bool {
    if sid == 0 || sid == root { return false; }
    while sid != root {
        let ci = usize::from(sid);
        let Some(e) = entries.get(ci).filter(|e| e.is_scroll()) else { return false; };
        let (Some(pn), Some(cn)) = (prev.get(ci), cur.get(ci)) else { return false; };
        let rounded = e.round_clip.is_some() || pn.fade[3] != 0;
        if !pn.offset.iter().chain(&cn.offset).all(|v| v.is_finite() && v.fract() == 0.0)
            || f64::from(cn.offset[0]) - f64::from(pn.offset[0]) != f64::from(dx)
            || f64::from(cn.offset[1]) - f64::from(pn.offset[1]) != f64::from(dy)
            || pn.meta != cn.meta || pn.fade != cn.fade || pn.opacity.to_bits() != cn.opacity.to_bits()
            || (rounded && outer_clip != NO_CLIP && ((pn.meta >> 8) & 0xFF) == 0)
        { return false; }
        let fw = if (pn.fade[0] | pn.fade[1] | pn.fade[2]) != 0 { unpack_fade(pn.fade).0 } else { [0.0; 4] };
        if !fw.iter().all(|v| v.is_finite()) { return false; }
        for k in 0..4 {
            let (axis, is_hi) = (k & 1, k >= 2);
            let d = if axis == 0 { dx } else { dy };
            let lo = if outer_clip[axis].abs() >= OPEN_EDGE { f64::NEG_INFINITY } else { f64::from(outer_clip[axis]) };
            let hi = if outer_clip[axis + 2].abs() >= OPEN_EDGE { f64::INFINITY } else { f64::from(outer_clip[axis + 2]) };
            if !clip_edge_comoves(pn.clip[k], cn.clip[k], d, lo, hi, is_hi, rounded || fw[k] != 0.0) { return false; }
        }
        if e.parent == 0 || e.parent >= sid { return false; }
        sid = e.parent;
    }
    true
}
#[inline] fn scroll_comoves_with_parent(sid: usize, parent: u16, prev: &[SpatialNode], cur: &[SpatialNode], entries: &[SpatialEntry]) -> bool {
    let pi = usize::from(parent);
    if pi == 0 || !entries.get(pi).is_some_and(|e| e.is_scroll()) { return false; }
    let (pn, cn, pp, cp) = (prev[sid], cur[sid], prev[pi], cur[pi]);
    if !pn.offset.iter().chain(&cn.offset).chain(&pp.offset).chain(&cp.offset).all(|v| v.is_finite()) { return false; }
    let (dx, dy) = (f64::from(cp.offset[0]) - f64::from(pp.offset[0]), f64::from(cp.offset[1]) - f64::from(pp.offset[1]));
    (dx != 0.0 || dy != 0.0)
        && f64::from(cn.offset[0]) - f64::from(pn.offset[0]) == dx
        && f64::from(cn.offset[1]) - f64::from(pn.offset[1]) == dy
        && pn.meta == cn.meta && pn.fade == cn.fade && pn.opacity.to_bits() == cn.opacity.to_bits()
}
#[inline] fn push_shifted_in_clip(rects: &mut HintRects, r: [u32; 4], src: [u32; 4], dx: i32, dy: i32, clip: [u32; 4]) -> bool {
    rects.push(r) && intersect_u32(r, src).is_none_or(|s| rects.push_opt(shift_rect_clamped(s, dx, dy, clip)))
}

fn try_build_scroll_blit(
    sid: usize, prev_nodes: &[SpatialNode], cur_nodes: &[SpatialNode], entries: &[SpatialEntry],
    chunks: &[DrawChunk], bg_safe_mask: [u64; 4], size: (u32, u32),
) -> Option<(SpatialScrollBlitHint, HintRects)> {
    let (e, p, c) = (entries[sid], prev_nodes[sid], cur_nodes[sid]);
    if !e.is_scroll() || e.parent != 0 || e.round_clip.is_some() || !bg_safe_get(bg_safe_mask, sid)
        || p.fade[3] != 0 || c.fade[3] != 0 || p.opacity != 1.0 || c.opacity != 1.0
        || (p.meta & 0xFF00) != 0 || (c.meta & 0xFF00) != 0 || p.clip != c.clip
        || !p.offset.iter().chain(&c.offset).all(|v| v.is_finite() && v.fract() == 0.0)
    { return None; }
    let clip_u = exact_int_clip(c.clip, size)?;
    let (dx_f, dy_f) = (f64::from(c.offset[0]) - f64::from(p.offset[0]), f64::from(c.offset[1]) - f64::from(p.offset[1]));
    if dx_f.abs() > f64::from(i32::MAX) || dy_f.abs() > f64::from(i32::MAX) { return None; }
    let (dx, dy) = (dx_f as i32, dy_f as i32);
    let hint = SpatialScrollBlitHint { rect: clip_u, delta: [dx, dy] };
    let (src_rect, dst_rect) = hint.to_src_dst()?;
    let (pw_fade, cw_fade) = (unpack_fade(p.fade).0, unpack_fade(c.fade).0);
    if !pw_fade.iter().chain(&cw_fade).all(|v| v.is_finite()) { return None; }
    let sid_u16 = sid as u16;
    let first_pos = chunks.iter().position(|ch| is_scroll_descendant_of(entries, ch.spatial_id, sid_u16) || is_sticky_child_of(entries, ch.spatial_id, sid_u16) || is_comoving_rigid_child(entries, prev_nodes, cur_nodes, ch.spatial_id, sid_u16, p.clip, c.clip, dx, dy))?;
    let (mut rects, [cx0, cy0, cx1, cy1]) = (HintRects::default(), clip_u);
    for r in [(dx > 0).then_some([cx0, cy0, dst_rect[0], cy1]), (dx < 0).then_some([dst_rect[2], cy0, cx1, cy1]), (dy > 0).then_some([cx0, cy0, cx1, dst_rect[1]]), (dy < 0).then_some([cx0, dst_rect[3], cx1, cy1])] {
        if !rects.push_opt(r) { return None; }
    }
    for k in 0..4 {
        let fw = pw_fade[k].abs().max(cw_fade[k].abs());
        if fw <= 0.0 { continue; }
        let bw = (fw + fw * 0.002).ceil().min(MAX_VP_DIM) as u32 + 2;
        let band = match k {
            0 => [cx0, cy0, cx0.saturating_add(bw).min(cx1), cy1], 1 => [cx0, cy0, cx1, cy0.saturating_add(bw).min(cy1)],
            2 => [cx1.saturating_sub(bw).max(cx0), cy0, cx1, cy1], _ => [cx0, cy1.saturating_sub(bw).max(cy0), cx1, cy1],
        };
        if !push_shifted_in_clip(&mut rects, band, src_rect, dx, dy, clip_u) { return None; }
    }
    for ch in &chunks[..first_pos] {
        let ci = usize::from(ch.spatial_id);
        if !is_live_or_rigid(entries, ch.spatial_id) || node_eq_bits(*prev_nodes.get(ci)?, *cur_nodes.get(ci)?) { continue; }
        let pw = try_chunk_world_rect(ch.local_bounds, prev_nodes.get(ci)?, size)?;
        let cw = try_chunk_world_rect(ch.local_bounds, cur_nodes.get(ci)?, size)?;
        if pw.is_some_and(|r| intersect_u32(r, clip_u).is_some()) || cw.is_some_and(|r| intersect_u32(r, clip_u).is_some())
            || !rects.push_opt(pw) || !rects.push_opt(cw)
        { return None; }
    }
    for ch in &chunks[first_pos..] {
        if ch.spatial_id == sid_u16 || is_comoving_rigid_child(entries, prev_nodes, cur_nodes, ch.spatial_id, sid_u16, p.clip, c.clip, dx, dy) || is_comoving_scroll_descendant(entries, prev_nodes, cur_nodes, ch.spatial_id, sid_u16, p.clip, dx, dy) { continue; }
        let ci = usize::from(ch.spatial_id);
        let pw = try_chunk_world_rect(ch.local_bounds, prev_nodes.get(ci)?, size)?;
        let cw = try_chunk_world_rect(ch.local_bounds, cur_nodes.get(ci)?, size)?;
        let is_sticky = is_sticky_child_of(entries, ch.spatial_id, sid_u16);
        let is_live = is_live_or_rigid(entries, ch.spatial_id);
        if is_sticky || is_live {
            let moved_live = is_live && !node_eq_bits(*prev_nodes.get(ci)?, *cur_nodes.get(ci)?);
            let overlaps = pw.is_some_and(|r| intersect_u32(r, clip_u).is_some()) || cw.is_some_and(|r| intersect_u32(r, clip_u).is_some());
            if (is_sticky || moved_live || overlaps)
                && (pw.is_some_and(|r| !push_shifted_in_clip(&mut rects, r, src_rect, dx, dy, clip_u)) || !rects.push_opt(cw))
            { return None; }
            continue;
        }
        // Allow <= 2 px edge-touching AA bleed from flush siblings; fail closed on overlays.
        for (r, is_prev) in [(pw, true), (cw, false)] {
            let Some(ov) = r.and_then(|b| intersect_u32(b, clip_u)) else { continue };
            let touches = ov[0] == cx0 || ov[1] == cy0 || ov[2] == cx1 || ov[3] == cy1;
            if !touches || (ov[2] - ov[0] > 2 && ov[3] - ov[1] > 2) { return None; }
            let ok = if is_prev { push_shifted_in_clip(&mut rects, ov, src_rect, dx, dy, clip_u) } else { rects.push(ov) };
            if !ok { return None; }
        }
    }
    (rects.total_area() < area_u32(dst_rect)).then_some((hint, rects))
}

#[doc(hidden)] pub fn push_world(rects: &mut HintRects, local: [i32; 4], node: &SpatialNode, size: (u32, u32)) -> Result<(), &'static str> {
    let r = try_chunk_world_rect(local, node, size).ok_or("unbounded")?;
    rects.push_opt(r).then_some(()).ok_or("overflow")
}

#[allow(clippy::too_many_arguments)]
fn push_changed_node(
    sid: usize, prev_nodes: &[SpatialNode], cur_nodes: &[SpatialNode], entries: &[SpatialEntry],
    prev_chunks: Option<&[PrevDrawChunk]>, cur_chunks: &[DrawChunk], size: (u32, u32), rects: &mut HintRects,
) -> Result<(), &'static str> {
    if !entries[sid].is_scroll() {
        let sid_u16 = sid as u16;
        match prev_chunks {
            Some(pcs) => for ch in pcs.iter().filter(|c| c.spatial_id == sid_u16) { push_world(rects, ch.local_bounds, &prev_nodes[sid], size)?; },
            None => for ch in cur_chunks.iter().filter(|c| c.spatial_id == sid_u16) { push_world(rects, ch.local_bounds, &prev_nodes[sid], size)?; },
        }
        for ch in cur_chunks.iter().filter(|c| c.spatial_id == sid_u16) { push_world(rects, ch.local_bounds, &cur_nodes[sid], size)?; }
        return Ok(());
    }
    let pc = try_outer_clip(prev_nodes[sid].clip, size).ok_or("non-finite")?;
    let cc = try_outer_clip(cur_nodes[sid].clip, size).ok_or("non-finite")?;
    (rects.push_opt(pc) && rects.push_opt(cc)).then_some(()).ok_or("overflow")
}

/// Tier 1 (`O(S + chunks)`, zero heap allocs): emits hints for a `try_spatial_pure_scroll` tick.
#[doc(hidden)] pub fn emit_pure_scroll_damage(
    prev_nodes: &[SpatialNode], sp: &SpatialTree, inst_stamp: (u64, u64, u64, usize), drawn_gen: u64, vp: [f32; 4],
) -> (FrameDamageHints, Option<(u32, u32)>) {
    let (frame_gen, prev_gen) = (next_generation(), sp.last_damage_gen);
    let stamp = DamageHintsStamp { instances: inst_stamp, spatial_hash: sp.content_hash(), drawn_gen };
    let Some(size) = vp_to_size(vp) else { return (FrameDamageHints::full(prev_gen, frame_gen, (0, 0), stamp, "spatial viewport"), None); };
    let len = sp.entries.len();
    if prev_gen == 0 || sp.prev_vp_size != Some(size) || sp.has_layer_effects_in_chunks || !sp.is_chunks_valid_for(inst_stamp)
        || len <= 1 || len > MAX_SPATIAL_NODES || sp.nodes.len() != len || prev_nodes.len() != len
    { return (FrameDamageHints::full(prev_gen, frame_gen, size, stamp, "spatial ineligible"), Some(size)); }
    let (mut moved, mut cand, mut any) = (0usize, 0usize, false);
    for sid in 1..len {
        if !node_eq_bits(prev_nodes[sid], sp.nodes[sid]) {
            any = true;
            let e = sp.entries[sid];
            if e.is_scroll() && !scroll_comoves_with_parent(sid, e.parent, prev_nodes, &sp.nodes, &sp.entries) { moved += 1; cand = sid; }
        }
    }
    if !any { return (FrameDamageHints::empty(prev_gen, frame_gen, size, stamp), Some(size)); }
    if moved == 1
        && !(1..len).any(|s| sp.entries[s].is_sticky() && sp.entries[s].parent != cand as u16 && !node_eq_bits(prev_nodes[s], sp.nodes[s]))
        && let Some((blit, rects)) = try_build_scroll_blit(cand, prev_nodes, &sp.nodes, &sp.entries, &sp.draw_chunks, sp.scroll_bg_safe_mask, size)
    {
        return (FrameDamageHints::new(rects.items, rects.len, Some(blit), None, size, prev_gen, frame_gen, stamp), Some(size));
    }
    let mut rects = HintRects::default();
    for sid in 1..len {
        if !node_eq_bits(prev_nodes[sid], sp.nodes[sid])
            && let Err(why) = push_changed_node(sid, prev_nodes, &sp.nodes, &sp.entries, None, &sp.draw_chunks, size, &mut rects)
        { return (FrameDamageHints::full(prev_gen, frame_gen, size, stamp, why), Some(size)); }
    }
    (FrameDamageHints::new(rects.items, rects.len, None, None, size, prev_gen, frame_gen, stamp), Some(size))
}

#[inline] fn same_topology(entries: &[SpatialEntry], prev: &[PrevSpatialScope]) -> bool {
    entries.len() == prev.len() && (1..entries.len()).all(|s| entries[s].node_id == prev[s].node_id && entries[s].parent == prev[s].parent && entries[s].kind == prev[s].kind && entries[s].base_y_pt.to_bits() == prev[s].base_y_pt.to_bits())
}

/// Tier 2 (`O(chunks + S)`, zero heap allocs): emits hints after a full spatial `build()` reading
/// prior chunks staged in `sp.prev_draw_chunks_scratch`.
#[doc(hidden)] pub fn emit_full_build_damage(
    sp: &SpatialTree, inst_stamp: (u64, u64, u64, usize), drawn_gen: u64, vp: [f32; 4], is_snapshot: bool,
) -> (FrameDamageHints, Option<(u32, u32)>) {
    let (frame_gen, prev_gen) = (next_generation(), sp.last_damage_gen);
    let stamp = DamageHintsStamp { instances: inst_stamp, spatial_hash: sp.content_hash(), drawn_gen };
    let Some(size) = vp_to_size(vp) else { return (FrameDamageHints::full(prev_gen, frame_gen, (0, 0), stamp, "spatial viewport"), None); };
    let fail = |why| (FrameDamageHints::full(prev_gen, frame_gen, size, stamp, why), Some(size));
    let (prev_chunks, cur_chunks, len) = (&sp.prev_draw_chunks_scratch, &sp.draw_chunks, sp.entries.len());
    if let Some(why) = if is_snapshot { Some("spatial snapshot") } else if !sp.prev_had_spatial || prev_gen == 0 { Some("first spatial") } else if sp.retry_count != 0 { Some("spatial retry") } else if sp.has_layer_effects_in_chunks { Some("spatial layer") } else if !sp.is_chunks_valid_for(inst_stamp) || prev_chunks.is_empty() { Some("spatial chunks") } else if sp.prev_vp_size != Some(size) { Some("spatial size") } else if len <= 1 || len > MAX_SPATIAL_NODES || sp.nodes.len() != len || sp.prev_nodes.len() != len || !same_topology(&sp.entries, &sp.prev_scopes) { Some("spatial topology") } else if prev_chunks.len() > MAX_TRACKED_CHUNKS || cur_chunks.len() > MAX_TRACKED_CHUNKS { Some("many chunks") } else { None } { return fail(why); }
    let (mut matched, mut cur_to_prev, mut next_min_pi) = ([0u64; 4], [u16::MAX; MAX_TRACKED_CHUNKS], 0usize);
    for (ci, cur) in cur_chunks.iter().enumerate() {
        if usize::from(cur.spatial_id) >= sp.nodes.len() { return fail("spatial topology"); }
        if let Some((pi, _)) = prev_chunks.iter().enumerate().find(|&(pi, p)| ((matched[pi / 64] >> (pi % 64)) & 1) == 0 && p.chunk_id == cur.chunk_id && p.spatial_id == cur.spatial_id) {
            matched[pi / 64] |= 1u64 << (pi % 64);
            if pi < next_min_pi { return fail("spatial reorder"); }
            next_min_pi = pi + 1;
            cur_to_prev[ci] = pi as u16;
        }
    }
    let (mut moved, mut cand) = (0usize, 0usize);
    for sid in 1..len {
        if !node_eq_bits(sp.prev_nodes[sid], sp.nodes[sid]) {
            let e = sp.entries[sid];
            if e.is_scroll() && !scroll_comoves_with_parent(sid, e.parent, &sp.prev_nodes, &sp.nodes, &sp.entries) {
                moved += 1;
                cand = sid;
            }
        }
    }
    if moved == 1
        && !(1..len).any(|s| sp.entries[s].is_sticky() && sp.entries[s].parent != cand as u16 && !node_eq_bits(sp.prev_nodes[s], sp.nodes[s]))
        && let Some((blit, rects)) = try_build_full_scroll_blit(cand, sp, prev_chunks, cur_chunks, &cur_to_prev, matched, size)
    {
        return (FrameDamageHints::new(rects.items, rects.len, Some(blit), None, size, prev_gen, frame_gen, stamp), Some(size));
    }
    let mut rects = HintRects::default();
    for (ci, cur) in cur_chunks.iter().enumerate() {
        let cn = &sp.nodes[usize::from(cur.spatial_id)];
        let pi_raw = cur_to_prev[ci];
        if pi_raw != u16::MAX {
            let prev = &prev_chunks[usize::from(pi_raw)];
            if prev.revision == cur.revision { continue; }
            let Some(pn) = sp.prev_nodes.get(usize::from(prev.spatial_id)) else { return fail("spatial topology"); };
            if let Err(why) = push_world(&mut rects, prev.local_bounds, pn, size).and_then(|()| push_world(&mut rects, cur.local_bounds, cn, size)) { return fail(why); }
        } else if let Err(why) = push_world(&mut rects, cur.local_bounds, cn, size) { return fail(why); }
    }
    for (pi, prev) in prev_chunks.iter().enumerate() {
        if ((matched[pi / 64] >> (pi % 64)) & 1) != 0 { continue; }
        let Some(pn) = sp.prev_nodes.get(usize::from(prev.spatial_id)) else { return fail("spatial topology"); };
        if let Err(why) = push_world(&mut rects, prev.local_bounds, pn, size) { return fail(why); }
    }
    for sid in 1..len {
        if !node_eq_bits(sp.prev_nodes[sid], sp.nodes[sid])
            && let Err(why) = push_changed_node(sid, &sp.prev_nodes, &sp.nodes, &sp.entries, Some(prev_chunks), cur_chunks, size, &mut rects)
        { return fail(why); }
    }
    (FrameDamageHints::new(rects.items, rects.len, None, None, size, prev_gen, frame_gen, stamp), Some(size))
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn push_prev_after_scroll(
    rects: &mut HintRects, entries: &[SpatialEntry], sid: u16, root: u16,
    r: [u32; 4], src_rect: [u32; 4], dx: i32, dy: i32, clip_u: [u32; 4],
) -> bool {
    if is_sticky_child_of(entries, sid, root) || is_live_or_rigid(entries, sid) {
        return push_shifted_in_clip(rects, r, src_rect, dx, dy, clip_u);
    }
    if let Some(ov) = intersect_u32(r, clip_u) {
        let touches = ov[0] == clip_u[0] || ov[1] == clip_u[1] || ov[2] == clip_u[2] || ov[3] == clip_u[3];
        if !touches || (ov[2] - ov[0] > 2 && ov[3] - ov[1] > 2) { return false; }
        return push_shifted_in_clip(rects, r, src_rect, dx, dy, clip_u);
    }
    rects.push(r)
}

#[inline]
fn push_prev_comoving(rects: &mut HintRects, r: [u32; 4], src_rect: [u32; 4], dx: i32, dy: i32, clip_u: [u32; 4]) -> bool {
    if r[0] < clip_u[0] || r[1] < clip_u[1] || r[2] > clip_u[2] || r[3] > clip_u[3] { return false; }
    intersect_u32(r, src_rect).is_none_or(|s| rects.push_opt(shift_rect_clamped(s, dx, dy, clip_u)))
}

/// Extends [`try_build_scroll_blit`] to full spatial builds where one scrollport moved alongside
/// small chunk edits (such as a flipping status indicator, sibling widget, or off-screen chunk
/// churn). Fails closed if any chunk behind the scrollport changes and overlaps its clip, or if a
/// removed/changed overlay overlaps the scrollport beyond 2 px edge-touching AA bleed.
#[allow(clippy::too_many_arguments)]
fn try_build_full_scroll_blit(
    cand: usize, sp: &SpatialTree, prev_chunks: &[PrevDrawChunk], cur_chunks: &[DrawChunk],
    cur_to_prev: &[u16; MAX_TRACKED_CHUNKS], matched: [u64; 4], size: (u32, u32),
) -> Option<(SpatialScrollBlitHint, HintRects)> {
    let (prev_nodes, cur_nodes, entries) = (&sp.prev_nodes, &sp.nodes, &sp.entries);
    let (hint, mut rects) = try_build_scroll_blit(cand, prev_nodes, cur_nodes, entries, cur_chunks, sp.scroll_bg_safe_mask, size)?;
    let (src_rect, dst_rect) = hint.to_src_dst()?;
    let (clip_u, [dx, dy], sid_u16) = (hint.rect, hint.delta, cand as u16);
    let (p_clip, c_clip) = (prev_nodes[cand].clip, cur_nodes[cand].clip);
    let belongs = |sid: u16| {
        is_scroll_descendant_of(entries, sid, sid_u16)
            || is_sticky_child_of(entries, sid, sid_u16)
            || is_comoving_rigid_child(entries, prev_nodes, cur_nodes, sid, sid_u16, p_clip, c_clip, dx, dy)
    };
    let comoves = |sid: u16| {
        sid == sid_u16
            || is_comoving_rigid_child(entries, prev_nodes, cur_nodes, sid, sid_u16, p_clip, c_clip, dx, dy)
            || is_comoving_scroll_descendant(entries, prev_nodes, cur_nodes, sid, sid_u16, p_clip, dx, dy)
    };
    let cur_first = cur_chunks.iter().position(|ch| belongs(ch.spatial_id))?;
    let prev_first = prev_chunks.iter().position(|ch| belongs(ch.spatial_id))?;
    for (ci, cur) in cur_chunks.iter().enumerate() {
        let si = usize::from(cur.spatial_id);
        let pi_raw = cur_to_prev[ci];
        if pi_raw != u16::MAX {
            let pi = usize::from(pi_raw);
            let prev = &prev_chunks[pi];
            if (pi < prev_first) != (ci < cur_first) { return None; }
            if prev.revision == cur.revision { continue; }
            let pw = try_chunk_world_rect(prev.local_bounds, prev_nodes.get(si)?, size)?;
            let cw = try_chunk_world_rect(cur.local_bounds, cur_nodes.get(si)?, size)?;
            if comoves(cur.spatial_id) {
                if pw.is_some_and(|r| !push_prev_comoving(&mut rects, r, src_rect, dx, dy, clip_u)) || !rects.push_opt(cw) { return None; }
            } else if ci < cur_first {
                if pw.is_some_and(|r| intersect_u32(r, clip_u).is_some()) || cw.is_some_and(|r| intersect_u32(r, clip_u).is_some())
                    || !rects.push_opt(pw) || !rects.push_opt(cw)
                { return None; }
            } else if pw.is_some_and(|r| !push_prev_after_scroll(&mut rects, entries, cur.spatial_id, sid_u16, r, src_rect, dx, dy, clip_u))
                || !rects.push_opt(cw)
            { return None; }
        } else {
            let cw = try_chunk_world_rect(cur.local_bounds, cur_nodes.get(si)?, size)?;
            if !comoves(cur.spatial_id) && ci < cur_first && cw.is_some_and(|r| intersect_u32(r, clip_u).is_some()) { return None; }
            if !rects.push_opt(cw) { return None; }
        }
    }
    for (pi, prev) in prev_chunks.iter().enumerate() {
        if ((matched[pi / 64] >> (pi % 64)) & 1) != 0 { continue; }
        let si = usize::from(prev.spatial_id);
        let Some(r) = try_chunk_world_rect(prev.local_bounds, prev_nodes.get(si)?, size)? else { continue; };
        if comoves(prev.spatial_id) {
            if !push_prev_comoving(&mut rects, r, src_rect, dx, dy, clip_u) { return None; }
        } else if pi < prev_first {
            if intersect_u32(r, clip_u).is_some() || !rects.push(r) { return None; }
        } else if !push_prev_after_scroll(&mut rects, entries, prev.spatial_id, sid_u16, r, src_rect, dx, dy, clip_u) {
            return None;
        }
    }
    (rects.total_area() < area_u32(dst_rect)).then_some((hint, rects))
}
