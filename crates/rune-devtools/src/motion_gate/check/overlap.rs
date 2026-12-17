//! `ink-overlap`: two non-ancestor visible ink leaves (text or leaf buttons) occupying the same
//! screen area at once, such as an unequal-width crossfade smear or a row sliding through another.

use rune_core::fx::{FxHashMap, FxHashSet};

use super::paint::Paint;
use super::painted::meet;
use super::{BUTTON, Finding, Recording, Snap, TEXT, Track, VIRTUAL, area, on_window, rule, seen, short};
use crate::el::motion::MotionIntent;

/// Minimum opacity for an ink leaf to count toward overlap.
const MIN_OP: f32 = 0.15;
/// Minimum intersection area (pt²) to avoid 1 px rounding touches.
const MIN_INTER_AREA: f32 = 4.0;

fn is_ancestor(tracks: &[Track], anc: usize, mut node: usize) -> bool {
    while let Some(p) = tracks[node].parent {
        if p == anc {
            return true;
        }
        node = p;
    }
    false
}

#[doc(hidden)] pub fn is_tooltip_track(tracks: &[Track], mut i: usize) -> bool {
    loop {
        if tracks[i].role == "tooltip" {
            return true;
        }
        let Some(p) = tracks[i].parent else { return false };
        i = p;
    }
}

#[doc(hidden)] pub fn in_help_tip(rec: &Recording, k: usize, r: &[f32; 4]) -> bool {
    let Some(tip) = rec.tips.get(k).copied().flatten() else { return false };
    let ia = area(&meet(r, &tip));
    let ra = area(r);
    ra > 0.0 && ia >= 0.8 * ra
}

fn leaf_ink_rect(rec: &Recording, i: usize, s: &Snap, has_child: bool, k: usize) -> Option<[f32; 4]> {
    if s.op < MIN_OP || s.flags & VIRTUAL != 0 || !seen(s, rec.size) {
        return None;
    }
    if is_tooltip_track(&rec.tracks, i) {
        return None;
    }
    let rect = if let Some(tr) = s.text_rect {
        on_window(&tr, rec.size)
    } else if !has_child
        && (s.flags & BUTTON != 0
            || (s.flags & TEXT != 0 && rec.tracks[i].paint_at(k).is_some_and(Paint::paints_box)))
    {
        on_window(&s.vis, rec.size)
    } else {
        return None;
    };
    if area(&rect) < MIN_INTER_AREA || in_help_tip(rec, k, &rect) {
        return None;
    }
    Some(rect)
}

/// True when `a` and `b` share an ancestor marked with [`MotionIntent::COMPOSITE`] on frame `k`,
/// so their overlap is an intentional layered composition of one visual (such as sharp glyphs over
/// blurred glow or trail copies) rather than colliding ink from unrelated elements.
fn same_composite(rec: &Recording, k: usize, a: usize, b: usize) -> bool {
    let mut anc = rec.tracks[a].parent;
    while let Some(m) = anc {
        if rec.tracks[m]
            .paint_at(k)
            .is_some_and(|p| p.intends(MotionIntent::COMPOSITE))
            && is_ancestor(&rec.tracks, m, b)
        {
            return true;
        }
        anc = rec.tracks[m].parent;
    }
    false
}

/// True when an opaque ancestor of the higher-ranked leaf covers the intersection between `a`
/// and `b`, so the lower leaf's ink is occluded rather than smeared through.
fn occluded(rec: &Recording, k: usize, a: usize, b: usize, inter: &[f32; 4]) -> bool {
    let (Some(pa), Some(pb)) = (rec.tracks[a].paint_at(k), rec.tracks[b].paint_at(k)) else {
        return false;
    };
    let (low, high, low_rank, high_rank) = if pa.rank <= pb.rank {
        (a, b, pa.rank, pb.rank)
    } else {
        (b, a, pb.rank, pa.rank)
    };
    let ia = area(inter);
    let mut anc = rec.tracks[high].parent;
    while let Some(m) = anc {
        if m == low || is_ancestor(&rec.tracks, m, low) {
            break;
        }
        if let (Some(ms), Some(mp)) = (rec.tracks[m].at(k), rec.tracks[m].paint_at(k))
            && mp.rank > low_rank
            && mp.rank <= high_rank
            && ms.op >= 0.85
            && mp.opaque()
            && area(&meet(&ms.vis, inter)) >= 0.9 * ia
        {
            return true;
        }
        anc = rec.tracks[m].parent;
    }
    false
}

/// Visible ink leaves on frame `k`: `(track_index, ink_rect, area)`, sorted by top Y.
#[doc(hidden)] pub fn frame_leaves(rec: &Recording, k: usize) -> Vec<(usize, [f32; 4], f32)> {
    let mut has_child = vec![false; rec.tracks.len()];
    for t in &rec.tracks {
        if t.at(k).is_some()
            && let Some(p) = t.parent.filter(|&p| p < has_child.len())
        {
            has_child[p] = true;
        }
    }
    let mut leaves: Vec<(usize, [f32; 4], f32)> = rec
        .tracks
        .iter()
        .enumerate()
        .filter_map(|(i, t)| {
            let s = t.at(k)?;
            let r = leaf_ink_rect(rec, i, s, has_child[i], k)?;
            Some((i, r, area(&r)))
        })
        .collect();
    rune_core::sort::small_sort_unstable_by(&mut leaves, |a, b| {
        (rune_core::sort::f32_sort_key(a.1[1]), a.0) < (rune_core::sort::f32_sort_key(b.1[1]), b.0)
    });
    leaves
}

/// Pairs `(a, b, inter, ratio)` overlapping on frame `k`.
fn frame_overlaps(rec: &Recording, k: usize, thresh: f32) -> Vec<(usize, usize, [f32; 4], f32)> {
    let leaves = frame_leaves(rec, k);
    let mut hits = Vec::new();
    for u in 0..leaves.len() {
        let (a, ra, aa) = leaves[u];
        let a_bottom = ra[1] + ra[3];
        for &(b, rb, ab) in &leaves[u + 1..] {
            if rb[1] >= a_bottom {
                break;
            }
            if is_ancestor(&rec.tracks, a, b) || is_ancestor(&rec.tracks, b, a) {
                continue;
            }
            let inter = meet(&ra, &rb);
            let ia = area(&inter);
            if ia < MIN_INTER_AREA {
                continue;
            }
            let ratio = ia / aa.min(ab);
            if ratio > thresh && !same_composite(rec, k, a, b) && !occluded(rec, k, a, b, &inter) {
                hits.push((a.min(b), a.max(b), inter, ratio));
            }
        }
    }
    hits
}

/// Number of frames in `rec` that have at least one ink-overlap pair.
#[doc(hidden)] pub fn overlap_frames(rec: &Recording) -> usize {
    let thresh = rule("ink-overlap");
    (rec.start..rec.frames).filter(|&k| !frame_overlaps(rec, k, thresh).is_empty()).count()
}

/// Intersections of overlapping non-ancestor leaves on frame `k`, used to lift the word-change
/// cell veto in `regions::guard`.
#[doc(hidden)] pub fn overlap_rects(rec: &Recording, k: usize) -> Vec<[f32; 4]> {
    frame_overlaps(rec, k, rule("ink-overlap")).into_iter().map(|(_, _, r, _)| r).collect()
}

#[doc(hidden)] pub fn check(rec: &Recording, out: &mut Vec<Finding>) {
    let thresh = rule("ink-overlap");
    // Active contiguous episode per pair: (start_frame, last_frame, peak_ratio, peak_rect).
    #[allow(clippy::type_complexity)]
    let mut active: FxHashMap<(usize, usize), (usize, usize, f32, [f32; 4])> = FxHashMap::default();
    let emit = |out: &mut Vec<Finding>, (a, b): (usize, usize), (k0, k1, ratio, inter): (usize, usize, f32, [f32; 4])| {
        let frames = k1 - k0 + 1;
        out.push(Finding {
            kind: "ink-overlap",
            element: short(&rec.tracks[a].path),
            frame: k0,
            detail: format!(
                "overlaps {} by {:.0}% ({:.0} pt²) at ({:.0},{:.0}) for {frames} frame{}",
                short(&rec.tracks[b].path),
                100.0 * ratio,
                area(&inter),
                inter[0],
                inter[1],
                if frames == 1 { "" } else { "s" }
            ),
        });
    };
    // Per-frame scratch reused across frames: `clear` keeps capacity instead of reallocating.
    let mut seen_pairs: FxHashSet<(usize, usize)> = FxHashSet::default();
    let mut ended: Vec<(usize, usize)> = Vec::new();
    for k in rec.start..rec.frames {
        seen_pairs.clear();
        for (a, b, inter, ratio) in frame_overlaps(rec, k, thresh) {
            let pair = (a, b);
            seen_pairs.insert(pair);
            active
                .entry(pair)
                .and_modify(|e| {
                    e.1 = k;
                    if ratio > e.2 {
                        e.2 = ratio;
                        e.3 = inter;
                    }
                })
                .or_insert((k, k, ratio, inter));
        }
        ended.clear();
        ended.extend(active.keys().copied().filter(|p| !seen_pairs.contains(p)));
        for pair in ended.drain(..) {
            if let Some(ep) = active.remove(&pair) {
                emit(out, pair, ep);
            }
        }
    }
    let mut rest: Vec<_> = active.into_iter().collect();
    rune_core::sort::small_sort_unstable_by(&mut rest, |a, b| (a.1.0, a.0) < (b.1.0, b.0));
    for (pair, ep) in rest {
        emit(out, pair, ep);
    }
}
