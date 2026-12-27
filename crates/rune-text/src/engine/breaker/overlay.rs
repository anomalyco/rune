//! Placement of zero-width transparent overlay [`InlineBox`](crate::engine::InlineBox)es on a
//! committed visual line without quadratic sibling or cluster rescans.

#![forbid(unsafe_code)]

use super::{
    BC_HAS_CONTENT, BidiLevel, BreakerCursor, GlyphSliceRecord, InlineBoxKind, LineSink,
    ShapedParagraph, VisualItem,
};

#[inline]
fn is_inflow_non_overlay(shaped: &ShapedParagraph, idx: usize) -> bool {
    let oib = shaped.inline_boxes[idx].inline_box;
    oib.kind != InlineBoxKind::OutOfFlow && !oib.is_transparent_overlay()
}

/// Per-line monotonic cluster cursor inside the most recently matched text `VisualItem`.
#[derive(Default)]
struct OverlayResolveCache {
    /// `(at, prev_non_overlay, next_non_overlay, x, level)`.
    last: Option<(usize, Option<usize>, Option<usize>, f32, BidiLevel)>,
    /// `(item_idx, slice_idx, cluster_idx, local_x)` for resuming forward scans in one slice.
    slice: Option<(usize, u32, usize, f32)>,
}

impl LineSink<'_> {
    /// Appends all transparent overlay inline boxes due on the line whose visual items occupy
    /// `self.items[vis_start..]` (before any overlays are pushed).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn commit_overlays(
        &mut self,
        cur: &mut BreakerCursor,
        vis_start: u32,
        vis_x: f32,
        para_level: BidiLevel,
        has_text: bool,
        hi_byte: u32,
        is_last_commit: bool,
    ) {
        let boxes = &self.shaped.inline_boxes;
        let text_items_end = self.items.len();
        let mut line_has_any_box: Option<bool> = None;
        let mut run_at: Option<usize> = None;
        let mut prev_non_overlay: Option<usize> = None;
        let mut next_non_overlay: Option<usize> = None;
        let mut next_scanned_to = 0usize;
        let mut cache = OverlayResolveCache::default();

        while self.overlay_cursor < boxes.len() {
            let bi = self.overlay_cursor;
            let sb = boxes[bi];
            let at = sb.inline_box.index;
            if !sb.inline_box.is_transparent_overlay() {
                if run_at == Some(at) && sb.inline_box.kind != InlineBoxKind::OutOfFlow {
                    prev_non_overlay = Some(bi);
                    if next_non_overlay == Some(bi) {
                        next_non_overlay = None;
                        next_scanned_to = bi + 1;
                    }
                }
                self.overlay_cursor += 1;
                continue;
            }

            let line_items = &self.items[vis_start as usize..text_items_end];
            let before_hi = has_text && at < hi_byte as usize;
            if !is_last_commit && !before_hi {
                let any_box = *line_has_any_box
                    .get_or_insert_with(|| line_items.iter().any(|it| it.is_inline_box()));
                if !any_box {
                    break;
                }
            }

            if run_at != Some(at) {
                run_at = Some(at);
                prev_non_overlay = (0..bi)
                    .rev()
                    .take_while(|&j| boxes[j].inline_box.index == at)
                    .find(|&j| is_inflow_non_overlay(self.shaped, j));
                next_non_overlay = None;
                next_scanned_to = bi;
            }
            if next_scanned_to <= bi {
                next_non_overlay = None;
                let mut j = bi + 1;
                while j < boxes.len() && boxes[j].inline_box.index == at {
                    if is_inflow_non_overlay(self.shaped, j) {
                        next_non_overlay = Some(j);
                        break;
                    }
                    j += 1;
                }
                next_scanned_to = j;
            }

            let due = if is_last_commit {
                true
            } else if let Some(target_box) = prev_non_overlay.or(next_non_overlay) {
                let any_box = *line_has_any_box
                    .get_or_insert_with(|| line_items.iter().any(|it| it.is_inline_box()));
                any_box
                    && line_items
                        .iter()
                        .any(|&it| it.is_inline_box() && it.index as usize == target_box)
            } else {
                before_hi
            };
            if !due {
                break;
            }

            let (box_x, box_lvl) = if let Some((cat, cp, cn, cx, clvl)) = cache.last
                && cat == at
                && cp == prev_non_overlay
                && cn == next_non_overlay
            {
                (cx, clvl)
            } else {
                let check_same_byte_boxes =
                    prev_non_overlay.is_some() || next_non_overlay.is_some();
                let resolved = resolve_overlay_x(
                    self.shaped,
                    line_items,
                    self.glyph_slices,
                    bi,
                    at,
                    vis_x,
                    para_level,
                    check_same_byte_boxes,
                    &mut cache,
                );
                cache.last = Some((at, prev_non_overlay, next_non_overlay, resolved.0, resolved.1));
                resolved
            };

            self.items.push(VisualItem::inline_box(box_x, 0.0, bi as u32, sb.span_id, box_lvl));
            cur.flags |= BC_HAS_CONTENT;
            cur.max_over = cur.max_over.max(sb.ascent + sb.baseline_offset);
            cur.max_under = cur.max_under.max(sb.descent - sb.baseline_offset);
            cur.content_over = cur.content_over.max(sb.ascent + sb.baseline_offset);
            cur.content_under = cur.content_under.max(sb.descent - sb.baseline_offset);
            self.overlay_cursor += 1;
        }
    }
}

/// Scans `sl` starting at `(start_ci, start_x)` for the cluster covering byte `at`.
/// Returns `Some((x, lvl, resume_ci, resume_x))` when found.
fn scan_slice_for_byte(
    shaped: &ShapedParagraph,
    it: VisualItem,
    sl_end: usize,
    start_ci: usize,
    start_x: f32,
    at: usize,
) -> Option<(f32, BidiLevel, usize, f32)> {
    let total_clusters = shaped.clusters.len();
    let lvl = it.bidi_level();
    let rtl = lvl.is_rtl();
    let mut local_x = start_x;
    let mut ci = start_ci;
    while ci < sl_end {
        let cr = shaped.cluster_byte_range(ci);
        if at >= cr.start && at < cr.end {
            let x = if rtl { it.x + it.advance - local_x } else { it.x + local_x };
            return Some((x, lvl, ci, local_x));
        }
        if shaped.clusters[ci].is_ligature_cont() {
            local_x += shaped.clusters[ci].advance;
            ci += 1;
            continue;
        }
        let mut atom_end = ci + 1;
        while atom_end < total_clusters && shaped.clusters[atom_end].is_ligature_cont() {
            atom_end += 1;
        }
        if atom_end <= sl_end {
            let atom_adv = shaped.atom_raw_advance(ci, atom_end);
            if atom_end > ci + 1 {
                let mut sub_x = local_x + shaped.clusters[ci].advance;
                for cj in (ci + 1)..atom_end {
                    let cjr = shaped.cluster_byte_range(cj);
                    if at >= cjr.start && at < cjr.end {
                        let x = if rtl { it.x + it.advance - sub_x } else { it.x + sub_x };
                        return Some((x, lvl, ci, local_x));
                    }
                    sub_x += shaped.clusters[cj].advance;
                }
            }
            local_x += atom_adv;
            ci = atom_end;
        } else {
            local_x += shaped.clusters[ci].advance;
            ci += 1;
        }
    }
    None
}

/// Resolves `(x, bidi_level)` for a zero-width transparent overlay box at UTF-8 byte `at`
/// against a line's already-positioned visual items (before justification).
#[allow(clippy::too_many_arguments)]
fn resolve_overlay_x(
    shaped: &ShapedParagraph,
    line_items: &[VisualItem],
    glyph_slices: &[GlyphSliceRecord],
    target_bi: usize,
    at: usize,
    fallback_x: f32,
    para_level: BidiLevel,
    check_same_byte_boxes: bool,
    cache: &mut OverlayResolveCache,
) -> (f32, BidiLevel) {
    if check_same_byte_boxes {
        let mut best_prev_box: Option<(usize, f32, BidiLevel)> = None;
        let mut best_next_box: Option<(usize, f32, BidiLevel)> = None;
        for &it in line_items {
            if !it.is_inline_box() {
                continue;
            }
            let obi = it.index as usize;
            let oib = shaped.inline_boxes[obi].inline_box;
            if oib.is_transparent_overlay() || oib.index != at {
                continue;
            }
            let lvl = it.bidi_level();
            let rtl = lvl.is_rtl();
            if obi < target_bi && best_prev_box.is_none_or(|(p, _, _)| obi > p) {
                let trail_x = if rtl { it.x } else { it.x + it.advance };
                best_prev_box = Some((obi, trail_x, lvl));
            } else if obi > target_bi && best_next_box.is_none_or(|(n, _, _)| obi < n) {
                let lead_x = if rtl { it.x + it.advance } else { it.x };
                best_next_box = Some((obi, lead_x, lvl));
            }
        }
        if let Some((_, x, lvl)) = best_prev_box {
            return (x, lvl);
        }
        if let Some((_, x, lvl)) = best_next_box {
            return (x, lvl);
        }
    }

    // Fast path: resume inside the most recently matched text slice when `at` stays within it.
    if let Some((item_idx, slice_idx, saved_ci, saved_x)) = cache.slice
        && let Some(&it) = line_items.get(item_idx)
        && !it.is_inline_box()
        && it.index == slice_idx
    {
        let sl = glyph_slices[slice_idx as usize];
        let sl_end = sl.cluster_end as usize;
        if saved_ci < sl_end
            && (shaped.clusters[saved_ci].byte_start as usize) <= at
            && at < shaped.cluster_byte_range(sl_end - 1).end
            && let Some((x, lvl, rci, rx)) =
                scan_slice_for_byte(shaped, it, sl_end, saved_ci, saved_x, at)
        {
            cache.slice = Some((item_idx, slice_idx, rci, rx));
            return (x, lvl);
        }
    }

    let mut best_after: Option<(usize, f32, BidiLevel)> = None;
    for (item_idx, &it) in line_items.iter().enumerate() {
        if it.is_inline_box() {
            let obi = it.index as usize;
            let oib = shaped.inline_boxes[obi].inline_box;
            if !oib.is_transparent_overlay()
                && oib.index <= at
                && best_after.is_none_or(|(prev_end, _, _)| oib.index >= prev_end)
            {
                let lvl = it.bidi_level();
                let end_x = if lvl.is_rtl() { it.x } else { it.x + it.advance };
                best_after = Some((oib.index, end_x, lvl));
            }
            continue;
        }
        let sl = glyph_slices[it.index as usize];
        let sl_start = sl.cluster_start as usize;
        let sl_end = sl.cluster_end as usize;
        if sl_start >= sl_end {
            continue;
        }
        let first_start = shaped.clusters[sl_start].byte_start as usize;
        let last_end = shaped.cluster_byte_range(sl_end - 1).end;
        if at >= first_start
            && at < last_end
            && let Some((x, lvl, rci, rx)) =
                scan_slice_for_byte(shaped, it, sl_end, sl_start, 0.0, at)
        {
            cache.slice = Some((item_idx, it.index, rci, rx));
            return (x, lvl);
        }
        if last_end <= at && best_after.is_none_or(|(prev_end, _, _)| last_end >= prev_end) {
            let lvl = it.bidi_level();
            let end_x = if lvl.is_rtl() { it.x } else { it.x + it.advance };
            best_after = Some((last_end, end_x, lvl));
        }
    }
    best_after.map_or((fallback_x, para_level), |(_, x, lvl)| (x, lvl))
}
