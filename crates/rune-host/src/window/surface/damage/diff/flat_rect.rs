//! Symmetric-difference damage for resizing solid opaque `Kind::Rect` instances and hole-aware
//! rectangle merging.
//!
//! When a large opaque rounded or sharp background box (such as the main workspace panel or a
//! sidebar surface) changes only its `rect` bounds while keeping identical `fill`, `border`,
//! `params`, `uv`, `fade`, `radii`, and `clip`, every pixel strictly inside the intersection of
//! the old and new inscribed opaque cores receives the exact same opaque `fill` fragment.
//! Emitting only the thin exterior strips (`old \ inter` and `new \ inter`) and keeping
//! `near`-merging from re-inflating across `inter` keeps panel/sidebar resizes on partial damage
//! instead of tripping `MOST`.

#![forbid(unsafe_code)]

use crate::render::{Instance, Kind, corner_extent};

use super::super::{InlineArea, RECTS, RectList};
use super::{Counts, area_u64, bounds, finalize_each_inline, intersect_rect, join, layer_is_in_place, near};

/// Conservative antialiasing margin in device pixels, matching `occlude/geometry.rs`.
const AA_MARGIN: f32 = 1.0;

/// Maximum finite coordinate magnitude accepted before failing closed (matching `MAX_OCCLUDER_COORD`).
const MAX_COORD: f32 = 1.0e6;

/// Maximum preserved interior holes tracked per frame for hole-aware merging.
#[doc(hidden)] pub const MAX_SYM_HOLES: usize = 8;

/// Maximum qualifying opaque `Kind::Rect` candidates scanned per diff gap (strictly `O(1)`).
const MAX_GAP_CANDIDATES: usize = 16;

/// Maximum extra hole-overlap pixels tolerated when `near`-merging small adjacent rects inside a
/// hole (e.g., neighbouring glyphs of a changed label inside a resizing panel) while blocking
/// large L-shaped exterior strips from collapsing across the hole.
const HOLE_SPILL_TOLERANCE: u64 = 256;

/// Matched pair of resizing opaque `Kind::Rect`s recorded during diffing.
#[derive(Clone, Copy, Debug)]
#[doc(hidden)] pub struct SymPair {
    pub old_hash: u64,
    pub new_hash: u64,
    pub old_idx: usize,
    pub new_idx: usize,
    pub inter: [u32; 4],
}

/// Monotonic two-pointer cursor over a [`SymPair`] slice strictly ascending in both `old_idx` and
/// `new_idx`.
#[derive(Clone, Copy)]
pub(super) struct PairCursor<'a> {
    paired: &'a [SymPair],
    old_cur: usize,
    new_cur: usize,
}

impl<'a> PairCursor<'a> {
    #[inline]
    pub(super) fn new(paired: &'a [SymPair]) -> Self {
        debug_assert!(
            paired.windows(2).all(|w| w[0].old_idx < w[1].old_idx && w[0].new_idx < w[1].new_idx),
            "SymPair slice must be strictly ascending in both old_idx and new_idx",
        );
        Self { paired, old_cur: 0, new_cur: 0 }
    }

    #[inline]
    pub(super) fn contains_old(&mut self, idx: usize) -> bool {
        while self.old_cur < self.paired.len() && self.paired[self.old_cur].old_idx < idx {
            self.old_cur += 1;
        }
        self.old_cur < self.paired.len() && self.paired[self.old_cur].old_idx == idx
    }

    #[inline]
    pub(super) fn contains_new(&mut self, idx: usize) -> bool {
        while self.new_cur < self.paired.len() && self.paired[self.new_cur].new_idx < idx {
            self.new_cur += 1;
        }
        self.new_cur < self.paired.len() && self.paired[self.new_cur].new_idx == idx
    }
}

#[inline]
fn all_finite(v: [f32; 4]) -> bool {
    v[0].is_finite() && v[1].is_finite() && v[2].is_finite() && v[3].is_finite()
}

/// Whether `inst` is a solid, unbordered, unfeathered, unfaded, non-slanted opaque `Kind::Rect`
/// with finite coordinates inside `MAX_COORD`.
///
/// Fails closed on translucent fills (`fill[3] != 1.0`), borders (`params[0] != 0.0`), soft edges
/// (`params[2] != 0.0`), slanted or banded/per-side rects (`uv != [0.0; 4]`), and clip fades or
/// rounded clips (`fade != [0; 4]`).
#[inline]
#[doc(hidden)] pub fn is_flat_opaque_rect(inst: &Instance) -> bool {
    if inst.kind() != Some(Kind::Rect) || inst.fade != [0; 4] {
        return false;
    }
    if !all_finite(inst.rect)
        || !all_finite(inst.radii)
        || !all_finite(inst.fill)
        || !all_finite(inst.border)
        || !all_finite(inst.params)
        || !all_finite(inst.uv)
        || !all_finite(inst.clip)
    {
        return false;
    }
    if inst.fill[3] != 1.0
        || inst.params[0] != 0.0
        || inst.params[2] != 0.0
        || inst.uv != [0.0; 4]
    {
        return false;
    }
    let [rx, ry, rw, rh] = inst.rect;
    if !(rw > 0.0 && rh > 0.0) || !(inst.clip[2] > inst.clip[0] && inst.clip[3] > inst.clip[1]) {
        return false;
    }
    let outer = [rx, ry, rx + rw, ry + rh];
    all_finite(outer) && outer.iter().all(|v| v.abs() <= MAX_COORD)
}

/// Whether `old` and `new` are solid opaque `Kind::Rect`s sharing identical non-`rect` appearance
/// (`fill`, `border`, `params`, `uv`, `fade`, `radii`, and `clip`), differing only in `rect`.
#[inline]
#[doc(hidden)] pub fn same_flat_rect_style(
    old: &Instance,
    new: &Instance,
) -> bool {
    is_flat_opaque_rect(old)
        && is_flat_opaque_rect(new)
        && bytemuck::bytes_of(&old.fill) == bytemuck::bytes_of(&new.fill)
        && bytemuck::bytes_of(&old.border) == bytemuck::bytes_of(&new.border)
        && bytemuck::bytes_of(&old.params) == bytemuck::bytes_of(&new.params)
        && bytemuck::bytes_of(&old.uv) == bytemuck::bytes_of(&new.uv)
        && bytemuck::bytes_of(&old.radii) == bytemuck::bytes_of(&new.radii)
        && bytemuck::bytes_of(&old.clip) == bytemuck::bytes_of(&new.clip)
        && old.fade == new.fade
}

/// Returns `(horizontal_trim, vertical_trim)` integer inscribed opaque interiors `[x0, y0, x1, y1)`
/// where every pixel centre is guaranteed to shade with exact `alpha == 1.0` (`sd_rounded <= -1`
/// and `clip_alpha == 1.0`).
#[doc(hidden)] pub fn inscribed_opaque_hv(
    inst: &Instance,
    size: (u32, u32),
) -> (Option<[u32; 4]>, Option<[u32; 4]>) {
    if size.0 == 0 || size.1 == 0 || !is_flat_opaque_rect(inst) {
        return (None, None);
    }
    let [rx, ry, rw, rh] = inst.rect;
    let edges = [rx, ry, rx + rw, ry + rh];
    let max_r = (rw * 0.5).min(rh * 0.5);
    let reach = |r: f32| {
        if r < 0.0 {
            corner_extent(-(-r).min(max_r))
        } else {
            r.min(max_r)
        }
    };
    let [r_tl, r_tr, r_br, r_bl] = inst.radii.map(reach);
    let clamp_box = |inner: [f32; 4]| -> Option<[u32; 4]> {
        let ox0 = inner[0].max(inst.clip[0] + AA_MARGIN);
        let oy0 = inner[1].max(inst.clip[1] + AA_MARGIN);
        let ox1 = inner[2].min(inst.clip[2] - AA_MARGIN);
        let oy1 = inner[3].min(inst.clip[3] - AA_MARGIN);
        if !all_finite([ox0, oy0, ox1, oy1]) {
            return None;
        }
        // Guard against huge `clip` coordinates losing precision when adding/subtracting `AA_MARGIN`.
        if !(ox0 - inst.clip[0] >= 0.5
            && inst.clip[2] - ox1 >= 0.5
            && oy0 - inst.clip[1] >= 0.5
            && inst.clip[3] - oy1 >= 0.5)
        {
            return None;
        }
        let x0 = ox0.ceil().max(0.0).min(size.0 as f32) as u32;
        let y0 = oy0.ceil().max(0.0).min(size.1 as f32) as u32;
        let x1 = ox1.floor().max(0.0).min(size.0 as f32) as u32;
        let y1 = oy1.floor().max(0.0).min(size.1 as f32) as u32;
        (x1 > x0 && y1 > y0).then_some([x0, y0, x1, y1])
    };
    let horiz = clamp_box([
        edges[0] + r_tl.max(r_bl) + AA_MARGIN,
        edges[1] + AA_MARGIN,
        edges[2] - r_tr.max(r_br) - AA_MARGIN,
        edges[3] - AA_MARGIN,
    ]);
    let vert = clamp_box([
        edges[0] + AA_MARGIN,
        edges[1] + r_tl.max(r_tr) + AA_MARGIN,
        edges[2] - AA_MARGIN,
        edges[3] - r_bl.max(r_br) - AA_MARGIN,
    ]);
    (horiz, vert)
}

#[inline]
fn pick_larger(a: Option<[u32; 4]>, b: Option<[u32; 4]>) -> Option<[u32; 4]> {
    match (a, b) {
        (Some(ra), Some(rb)) => Some(if area_u64(ra) >= area_u64(rb) { ra } else { rb }),
        (Some(r), None) | (None, Some(r)) => Some(r),
        (None, None) => None,
    }
}

/// Shared conservative opaque interior `[x0, y0, x1, y1)` of two matched resizing opaque
/// `Kind::Rect`s, choosing the larger area between horizontal-trimmed and vertical-trimmed cores.
#[inline]
#[doc(hidden)] pub fn shared_opaque_interior(
    old: &Instance,
    new: &Instance,
    size: (u32, u32),
) -> Option<[u32; 4]> {
    if !same_flat_rect_style(old, new) {
        return None;
    }
    let (oh, ov) = inscribed_opaque_hv(old, size);
    let (nh, nv) = inscribed_opaque_hv(new, size);
    let ih = oh.and_then(|a| nh.and_then(|b| intersect_rect(a, b)));
    let iv = ov.and_then(|a| nv.and_then(|b| intersect_rect(a, b)));
    pick_larger(ih, iv)
}

/// Appends the up to four pairwise-disjoint strips of `rect \ hole` into `out`.
#[doc(hidden)] pub fn push_rect_diff(
    rect: [u32; 4],
    hole: [u32; 4],
    out: &mut Vec<[u32; 4]>,
) {
    if rect[2] <= rect[0] || rect[3] <= rect[1] {
        return;
    }
    if rect[2] <= hole[0] || hole[2] <= rect[0] || rect[3] <= hole[1] || hole[3] <= rect[1] {
        out.push(rect);
        return;
    }
    let ix0 = rect[0].max(hole[0]);
    let iy0 = rect[1].max(hole[1]);
    let ix1 = rect[2].min(hole[2]);
    let iy1 = rect[3].min(hole[3]);
    if rect[1] < iy0 {
        out.push([rect[0], rect[1], rect[2], iy0]);
    }
    if iy1 < rect[3] {
        out.push([rect[0], iy1, rect[2], rect[3]]);
    }
    if rect[0] < ix0 && iy0 < iy1 {
        out.push([rect[0], iy0, ix0, iy1]);
    }
    if ix1 < rect[2] && iy0 < iy1 {
        out.push([ix1, iy0, rect[2], iy1]);
    }
}

/// Emits symmetric-difference exterior strips for `(old_inst, new_inst)` around `inter` and
/// records `inter` in `holes`.
#[inline]
#[doc(hidden)] pub fn push_sym_diff_strips(
    old_inst: &Instance,
    new_inst: &Instance,
    inter: [u32; 4],
    size: (u32, u32),
    each: &mut Vec<[u32; 4]>,
    holes: &mut Vec<[u32; 4]>,
) {
    if let Some(ob) = bounds(old_inst, size) {
        push_rect_diff(ob, inter, each);
    }
    if let Some(nb) = bounds(new_inst, size) {
        push_rect_diff(nb, inter, each);
    }
    push_hole(holes, inter);
}

#[inline]
fn rect_contains(outer: [u32; 4], inner: [u32; 4]) -> bool {
    outer[0] <= inner[0] && outer[1] <= inner[1] && inner[2] <= outer[2] && inner[3] <= outer[3]
}

/// Records `hole` in `holes` (keeping up to [`MAX_SYM_HOLES`] largest non-redundant rectangles).
#[doc(hidden)] pub fn push_hole(holes: &mut Vec<[u32; 4]>, hole: [u32; 4]) {
    if hole[2] <= hole[0] || hole[3] <= hole[1] {
        return;
    }
    if holes.iter().any(|&h| rect_contains(h, hole)) {
        return;
    }
    holes.retain(|&h| !rect_contains(hole, h));
    if holes.len() < MAX_SYM_HOLES {
        holes.push(hole);
        return;
    }
    let area = area_u64(hole);
    if let Some((idx, &smallest)) = holes.iter().enumerate().min_by_key(|&(_, &r)| area_u64(r))
        && area > area_u64(smallest)
    {
        holes[idx] = hole;
    }
}

/// Whether a `Kind::Layer` scope preserves pointwise opaque interior invariance for resizing
/// solid opaque `Kind::Rect` symmetric-difference pairing: in-place (`!blur`, `!turned`, no
/// custom element shader), full opacity (`fill[3] == 1.0`), no rounded clip or clip fade
/// (`fade == [0; 4]`), standard `SourceOver` / `Normal` blend (`params[0] == 0.0`), and a
/// non-`NaN` clip rect.
#[inline]
fn flat_rect_layer_safe(inst: &Instance) -> bool {
    layer_is_in_place(inst)
        && (inst.params[3] == 0.0 || inst.params[3] == 1.0)
        && inst.fill[3] == 1.0
        && inst.fade == [0; 4]
        && inst.params[0] == 0.0
        && !inst.clip.iter().any(|v| v.is_nan())
}

#[inline]
fn scan_middle_layers(mid: &[Instance], start_depth: usize) -> Option<usize> {
    let mut depth = start_depth;
    for inst in mid {
        match inst.kind() {
            Some(Kind::Layer) => {
                if !flat_rect_layer_safe(inst) {
                    return None;
                }
                depth += 1;
            }
            Some(Kind::LayerEnd) => {
                depth = depth.checked_sub(1)?;
            }
            _ => {}
        }
    }
    Some(depth)
}

/// Whether `prefix` + `old_mid` and `prefix` + `new_mid` keep `flat_rect` symmetric-difference
/// pairing sound:
/// - `layer_markers_unchanged` confirms every `Kind::Layer | Kind::LayerEnd` in `old_mid`/`new_mid`
///   is unchanged between the two frames,
/// - `prefix` has no underflowing `Kind::LayerEnd` and leaves no unsafe `Kind::Layer` open,
/// - every `Kind::Layer` in `old_mid` and `new_mid` satisfies [`flat_rect_layer_safe`],
/// - neither `old_mid` nor `new_mid` underflows the layer depth carried from `prefix`, and
/// - both sides exit the middle slice at the same layer depth.
#[doc(hidden)] pub fn middle_layers_safe(
    prefix: &[Instance],
    old_mid: &[Instance],
    new_mid: &[Instance],
    layer_markers_unchanged: bool,
) -> bool {
    if !layer_markers_unchanged {
        return false;
    }
    let mut depth = 0usize;
    let mut unsafe_depth: Option<usize> = None;
    for inst in prefix {
        match inst.kind() {
            Some(Kind::Layer) => {
                if unsafe_depth.is_none() && !flat_rect_layer_safe(inst) {
                    unsafe_depth = Some(depth);
                }
                depth += 1;
            }
            Some(Kind::LayerEnd) => {
                let Some(next) = depth.checked_sub(1) else {
                    return false;
                };
                depth = next;
                if unsafe_depth == Some(depth) {
                    unsafe_depth = None;
                }
            }
            _ => {}
        }
    }
    if unsafe_depth.is_some() {
        return false;
    }
    let Some(old_end) = scan_middle_layers(old_mid, depth) else {
        return false;
    };
    let Some(new_end) = scan_middle_layers(new_mid, depth) else {
        return false;
    };
    old_end == new_end
}

/// Pairs unique (`+1` / `-1`) same-style opaque `Kind::Rect` instances falling in the same
/// unmatched gap `[old_gap)` / `[new_gap)` between consecutive matched anchors.
///
/// On equal-length aligned gaps (`old.len() == new.len() && old_gap == new_gap`), also splits on
/// any positionally byte-identical element (`old[k] == new[k]`) whose hash had non-zero net count
/// elsewhere in the slice, matching `diff/fast.rs`'s contiguous-diff run boundaries.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn collect_gap_pairs(
    old: &[Instance],
    new: &[Instance],
    old_hashes: &[u64],
    new_hashes: &[u64],
    counts: &Counts,
    old_gap: std::ops::Range<usize>,
    new_gap: std::ops::Range<usize>,
    size: (u32, u32),
    out: &mut Vec<SymPair>,
) {
    if out.len() >= MAX_SYM_HOLES {
        return;
    }
    if old.len() == new.len() && old_gap == new_gap {
        let mut sub_start = old_gap.start;
        for k in old_gap.clone() {
            if old_hashes[k] == new_hashes[k]
                && bytemuck::bytes_of(&old[k]) == bytemuck::bytes_of(&new[k])
            {
                if sub_start < k {
                    collect_gap_pairs_inner(
                        old, new, old_hashes, new_hashes, counts,
                        sub_start..k, sub_start..k, size, out,
                    );
                }
                sub_start = k + 1;
            }
        }
        if sub_start < old_gap.end {
            collect_gap_pairs_inner(
                old, new, old_hashes, new_hashes, counts,
                sub_start..old_gap.end, sub_start..old_gap.end, size, out,
            );
        }
        return;
    }
    collect_gap_pairs_inner(
        old, new, old_hashes, new_hashes, counts, old_gap, new_gap, size, out,
    );
}

#[allow(clippy::too_many_arguments)]
fn collect_gap_pairs_inner(
    old: &[Instance],
    new: &[Instance],
    old_hashes: &[u64],
    new_hashes: &[u64],
    counts: &Counts,
    old_gap: std::ops::Range<usize>,
    new_gap: std::ops::Range<usize>,
    size: (u32, u32),
    out: &mut Vec<SymPair>,
) {
    if out.len() >= MAX_SYM_HOLES {
        return;
    }
    let mut old_cands = [(0usize, 0u64); MAX_GAP_CANDIDATES];
    let mut old_n = 0usize;
    for i in old_gap {
        let h = old_hashes[i];
        let entry = counts[&h];
        if entry.net == 1
            && !entry.seen_new
            && is_flat_opaque_rect(&old[i])
            && !out.iter().any(|p| p.old_hash == h)
            && !old_cands[..old_n].iter().any(|&(_, ch)| ch == h)
        {
            old_cands[old_n] = (i, h);
            old_n += 1;
            if old_n == MAX_GAP_CANDIDATES {
                break;
            }
        }
    }
    if old_n == 0 {
        return;
    }
    let mut new_cands = [(0usize, 0u64); MAX_GAP_CANDIDATES];
    let mut new_n = 0usize;
    for j in new_gap {
        let h = new_hashes[j];
        let entry = counts[&h];
        if entry.net == -1
            && !entry.seen_old
            && is_flat_opaque_rect(&new[j])
            && !out.iter().any(|p| p.new_hash == h)
            && !new_cands[..new_n].iter().any(|&(_, ch)| ch == h)
        {
            new_cands[new_n] = (j, h);
            new_n += 1;
            if new_n == MAX_GAP_CANDIDATES {
                break;
            }
        }
    }
    if new_n == 0 {
        return;
    }
    // Enforce strictly increasing `(old_idx, new_idx)` across all paired rectangles so painter
    // order swaps (e.g. `[red, blue] -> [resized blue, resized red]`) never drop overlap damage.
    let mut min_new_slot = 0usize;
    for &(oi, oh) in &old_cands[..old_n] {
        if out.len() >= MAX_SYM_HOLES || min_new_slot >= new_n {
            break;
        }
        let mut best: Option<(usize, u64, [u32; 4])> = None;
        for (rel, &(nj, _nh)) in new_cands[min_new_slot..new_n].iter().enumerate() {
            let slot = min_new_slot + rel;
            if out.last().is_some_and(|prev| oi <= prev.old_idx || nj <= prev.new_idx) {
                continue;
            }
            if let Some(inter) = shared_opaque_interior(&old[oi], &new[nj], size) {
                let a = area_u64(inter);
                if best.is_none_or(|b| a > b.1) {
                    best = Some((slot, a, inter));
                }
            }
        }
        if let Some((slot, _, inter)) = best {
            min_new_slot = slot + 1;
            let (nj, nh) = new_cands[slot];
            out.push(SymPair {
                old_hash: oh,
                new_hash: nh,
                old_idx: oi,
                new_idx: nj,
                inter,
            });
        }
    }
}

/// Emits bounds for unpaired differing instances in the trimmed `old` and `new` middle slices,
/// suppressing only exact paired occurrence indices (never all occurrences sharing a hash) so hash
/// collisions or unmatched excess occurrences still emit full bounds.
///
/// `paired` must be strictly ascending in both `old_idx` and `new_idx`.
#[allow(clippy::too_many_arguments)]
pub(super) fn emit_unpaired_middle_bounds(
    old: &[Instance], new: &[Instance], old_hashes: &[u64], new_hashes: &[u64],
    counts: &Counts, paired: &[SymPair], size: (u32, u32), each: &mut Vec<[u32; 4]>,
) {
    debug_assert_eq!(old.len(), old_hashes.len());
    debug_assert_eq!(new.len(), new_hashes.len());
    if paired.is_empty() {
        each.extend(counts.values().filter(|e| e.net != 0).filter_map(|e| {
            let inst = if e.at < old.len() { &old[e.at] } else { &new[e.at - old.len()] };
            if inst.kind() == Some(Kind::Layer) { return None; }
            bounds(inst, size)
        }));
        return;
    }
    let mut cursor = PairCursor::new(paired);
    for (i, &h) in old_hashes.iter().enumerate() {
        if counts[&h].net <= 0 || cursor.contains_old(i) { continue; }
        if old[i].kind() != Some(Kind::Layer) && let Some(r) = bounds(&old[i], size) {
            each.push(r);
        }
    }
    for (j, &h) in new_hashes.iter().enumerate() {
        if counts[&h].net >= 0 || cursor.contains_new(j) { continue; }
        if new[j].kind() != Some(Kind::Layer) && let Some(r) = bounds(&new[j], size) {
            each.push(r);
        }
    }
}

#[inline]
fn overlap_area(a: [u32; 4], b: [u32; 4]) -> u64 {
    intersect_rect(a, b).map_or(0, area_u64)
}

#[inline]
fn can_merge_around_holes(a: [u32; 4], b: [u32; 4], holes: &[[u32; 4]]) -> bool {
    let u = join(a, b);
    if area_u64(u) <= area_u64(a).saturating_add(area_u64(b)) {
        return true;
    }
    holes.iter().all(|&h| {
        let base = overlap_area(a, h).saturating_add(overlap_area(b, h));
        overlap_area(u, h) <= base.saturating_add(HOLE_SPILL_TOLERANCE)
    })
}

fn merge_min_waste_once<const CAP: usize>(buf: &mut [[u32; 4]; CAP], len: &mut usize) {
    let n = *len;
    debug_assert!(n >= 2);
    let mut areas = [0u64; CAP];
    for (slot, &r) in areas[..n].iter_mut().zip(&buf[..n]) {
        *slot = area_u64(r);
    }
    let mut best = (u64::MAX, u64::MAX, 0usize, 1usize);
    for a in 0..n {
        let area_a = areas[a];
        for b in a + 1..n {
            let union_area = area_u64(join(buf[a], buf[b]));
            let waste = union_area.saturating_sub(area_a).saturating_sub(areas[b]);
            if (waste, union_area) < (best.0, best.1) {
                best = (waste, union_area, a, b);
            }
        }
    }
    // `best.2 < best.3`: swap-remove `best.3` before `best.2`.
    *len -= 1;
    let rb = buf[best.3];
    buf[best.3] = buf[*len];
    *len -= 1;
    let ra = buf[best.2];
    buf[best.2] = buf[*len];
    let merged = join(ra, rb);
    let mut write = 0usize;
    for read in 0..*len {
        if !rect_contains(merged, buf[read]) {
            buf[write] = buf[read];
            write += 1;
        }
    }
    buf[write] = merged;
    *len = write + 1;
}

/// Clusters dirty rectangles `each` into at most [`RECTS`] rectangles while keeping `near`-merging
/// from collapsing exterior strips across any preserved interior in `holes`.
#[doc(hidden)] pub fn finalize_with_holes_inline(
    each: &mut Vec<[u32; 4]>,
    holes: &[[u32; 4]],
    size: (u32, u32),
) -> InlineArea {
    if holes.is_empty() {
        return finalize_each_inline(each, size);
    }
    if each.is_empty() {
        return InlineArea::Rects(RectList::new());
    }
    rune_core::sort::small_sort_unstable_by(each, super::rect_yx_lt);
    const STACK_CAP: usize = 64;
    let mut buf = [[0u32; 4]; STACK_CAP];
    let mut len = 0usize;
    for &raw in &*each {
        if raw[2] <= raw[0] || raw[3] <= raw[1] {
            continue;
        }
        let mut r = raw;
        while let Some(k) = buf[..len]
            .iter()
            .position(|&q| near(q, r) && can_merge_around_holes(q, r, holes))
        {
            len -= 1;
            let q = buf[k];
            buf[k] = buf[len];
            r = join(q, r);
        }
        if len == STACK_CAP {
            merge_min_waste_once(&mut buf, &mut len);
        }
        buf[len] = r;
        len += 1;
    }
    while len > RECTS {
        merge_min_waste_once(&mut buf, &mut len);
    }
    rune_core::sort::small_sort_unstable_by(&mut buf[..len], super::rect_yx_lt);
    RectList::try_from_slice(&buf[..len]).map_or(InlineArea::All, InlineArea::Rects)
}

#[cfg(test)]
#[path = "sym_pair_fast_tests.rs"]
mod fast_tests;
