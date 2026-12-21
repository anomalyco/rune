//! Pill-chip and span-box orphan detection and per-line cap fixup for [`super`].

use crate::engine::{BrokenParagraph, InlineBoxKind, InlineBoxView, LineView, PositionedItem};
use crate::*;

use super::{ActiveCap, Anchor, BoxMetaMap, CapsMap, LineCap};

/// Minimum `PILL_BOX` count on a line before indexing trailing boxes in `PillBreakScratch::trails`.
const PILL_TRAIL_INDEX_THRESHOLD: usize = 8;

/// Reusable scratch buffers shared across lines of a single `collect_misplaced_pills` pass.
#[derive(Default)]
struct PillBreakScratch<'a> {
    before: Vec<(usize, usize, f32, bool)>,
    next_clusters: Vec<(usize, usize, f32, bool, bool)>,
    atoms: Vec<(usize, usize, f32, bool, bool)>,
    stale_lines: Vec<bool>,
    boxes: Vec<InlineBoxView<'a>>,
    trails: FxHashMap<u64, usize>,
}

impl PillBreakScratch<'_> {
    #[inline]
    fn clear_line(&mut self) {
        self.before.clear();
        self.next_clusters.clear();
        self.atoms.clear();
        self.boxes.clear();
        self.trails.clear();
    }
}

/// Logical advance before `first_box` on `line`, and the advance of any contiguous non-whitespace
/// prefix immediately preceding `first_start` on `line` (such as an opening `(` in `(https://…)`).
fn logical_prefix_before(
    layout: &BrokenParagraph,
    box_meta: &BoxMetaMap,
    line: LineView<'_>,
    first_box: &InlineBoxView<'_>,
    first_start: usize,
    at: impl Fn(f32) -> f32,
    before: &mut Vec<(usize, usize, f32, bool)>,
) -> (f32, f32) {
    before.clear();
    let mut has_rtl = false;
    for run in line.runs() {
        has_rtl |= run.is_rtl();
        for c in run.clusters() {
            let r = c.text_range();
            if r.end <= first_start {
                before.push((r.start, r.end, c.advance(), c.is_space_or_nbsp() || c.is_hard_line_break()));
            }
        }
    }
    rune_core::sort::small_sort_unstable_by(before, |a, b| (a.0, a.1) < (b.0, b.1));
    let logical_x = if has_rtl || layout.is_rtl() {
        let mut x: f32 = before.iter().map(|c| c.2).sum();
        let target_ord = box_meta.get(&first_box.id).map(|&(_, ord)| ord);
        for item in line.items() {
            if let PositionedItem::InlineBox(b) = item
                && b.kind == InlineBoxKind::InFlow
                && b.id != first_box.id
                && let Some(&(_, ord)) = box_meta.get(&b.id)
                && target_ord.is_some_and(|t| ord < t)
            {
                x += b.width;
            }
        }
        x
    } else {
        at(first_box.x)
    };
    let mut prefix_w = 0.0f32;
    let mut expected_end = first_start;
    for &(start, end, adv, is_ws) in before.iter().rev() {
        if end != expected_end || is_ws { break; }
        if expected_end != first_start && line.items().any(|it| match it {
            PositionedItem::InlineBox(b) if b.id != first_box.id => box_meta.get(&b.id).is_some_and(|&(idx, _)| idx == expected_end),
            _ => false,
        }) {
            break;
        }
        prefix_w += adv;
        expected_end = start;
    }
    (logical_x, prefix_w)
}

/// Whether `line` contains at least one visible (non-zero advance) cluster in `lead_start..trail_end`.
fn has_label_on_line(line: LineView<'_>, lead_start: usize, trail_end: usize) -> bool {
    line.runs().any(|run| {
        let r = run.text_range();
        r.start < trail_end && lead_start < r.end && run.clusters().any(|c| {
            let cr = c.text_range();
            cr.start < trail_end && lead_start < cr.end && c.advance() > 0.0
        })
    })
}

/// Cap for a line starting with a leading inline box (and optional unbreakable prefix) that broke
/// right after, stranding it apart from its word on `next`.
#[allow(clippy::too_many_arguments)]
fn orphan_line_fix(
    layout: &BrokenParagraph,
    box_meta: &BoxMetaMap,
    line: LineView<'_>,
    next: LineView<'_>,
    room: f32,
    wrap_anywhere: bool,
    trail_id: Option<u64>,
    caps: &CapsMap,
    key: (usize, usize),
    next_clusters: &mut Vec<(usize, usize, f32, bool, bool)>,
) -> Option<LineCap> {
    let m = line.metrics();
    next_clusters.clear();
    for run in next.runs() {
        for c in run.clusters() {
            let r = c.text_range();
            next_clusters.push((r.start, r.end, c.advance(), c.is_space_or_nbsp(), c.is_hard_line_break()));
        }
    }
    rune_core::sort::small_sort_unstable_by(next_clusters, |a, b| (a.0, a.1) < (b.0, b.1));
    let first = next_clusters.iter().find(|c| !c.4)?;

    let (mut word_w, mut word_end) = (0.0f32, first.0);
    for &(_, end, adv, is_ws, is_nl) in next_clusters.iter() {
        if is_ws || is_nl { break; }
        word_w += adv;
        word_end = end;
    }
    let (trail_idx, trail_w) = trail_id
        .and_then(|tid| {
            let &(idx, _) = box_meta.get(&tid)?;
            let w = layout.inline_boxes().find(|b| b.id == tid).map_or(0.0, |b| b.width);
            Some((idx, w))
        })
        .unzip();
    let trail_w = trail_w.unwrap_or(0.0);
    let word_trail_w = if trail_idx.is_some_and(|idx| idx <= word_end) { trail_w } else { 0.0 };

    if wrap_anywhere {
        let mut chars_on_line: u32 = line.items()
            .filter(|it| matches!(it, PositionedItem::InlineBox(b) if b.kind == InlineBoxKind::InFlow))
            .count() as u32;
        for run in line.runs() { chars_on_line += run.clusters().count() as u32; }
        let (mut used, mut add_chars, mut took_visible, mut broke_mid_word) = (m.advance, 0u32, false, false);
        for &(_, end, adv, is_ws, is_nl) in next_clusters.iter() {
            if is_ws || is_nl { break; }
            let reserve = if trail_idx.is_some_and(|ti| end >= ti) { trail_w } else { 0.0 };
            if used + adv + reserve > room { broke_mid_word = true; break; }
            used += adv;
            add_chars += 1;
            if adv > 0.0 { took_visible = true; }
        }
        let overflows = word_w > 0.0 && m.advance + word_w + word_trail_w > room;
        if broke_mid_word || overflows {
            if !took_visible || add_chars == 0 { return None; }
            let n = chars_on_line + add_chars;
            if matches!(caps.get(key), Some(LineCap::Chars(prev_n)) if n <= prev_n) { return None; }
            return Some(LineCap::Chars(n));
        }
    }

    let target = m.advance + word_w + word_trail_w + 1.0;
    (word_w > 0.0).then_some(LineCap::Width(if wrap_anywhere { target.min(room) } else { target }))
}

fn line_anchor(line: LineView<'_>, box_meta: &BoxMetaMap) -> Anchor {
    let lr = line.text_range();
    let text_start = if lr.start < lr.end { lr.start } else { usize::MAX };
    let first_box = line.items().filter_map(|it| match it {
        PositionedItem::InlineBox(b) if b.kind == InlineBoxKind::InFlow => {
            let &(idx, ord) = box_meta.get(&b.id)?;
            Some((idx, ord, b.id))
        }
        _ => None,
    }).min_by_key(|&(idx, ord, _)| (idx, ord));
    match first_box {
        Some((box_start, _, id)) if box_start <= text_start => (box_start, Some(id)),
        _ => (text_start, None),
    }
}

/// When a line containing a non-bare `PILL_BOX` still overflows `room` under `wrap_anywhere = true`
/// (because `lead`/`trail` `keep_with_next`/`keep_with_prev` kept an edge box glued to an adjacent
/// glyph in a container too narrow for `lead + glyph + trail`), returns `LineCap::Chars(n)` that
/// breaks before the first overflowing item after a positive-width prefix while always keeping at
/// least 1 logical item for forward progress.
fn split_overflowing_pill_line(
    box_meta: &BoxMetaMap,
    line: LineView<'_>,
    room: f32,
    atoms: &mut Vec<(usize, usize, f32, bool, bool)>,
) -> Option<LineCap> {
    atoms.clear();
    let m = line.metrics();
    if m.advance - m.hanging_advance <= room + 0.01 {
        return None;
    }
    for it in line.items() {
        if let PositionedItem::InlineBox(b) = it
            && b.kind == InlineBoxKind::InFlow
            && let Some(&(idx, ord)) = box_meta.get(&b.id)
        {
            atoms.push((idx, ord, b.width, false, false));
        }
    }
    for run in line.runs() {
        for c in run.clusters() {
            let r = c.text_range();
            atoms.push((r.start, usize::MAX, c.advance(), c.is_space_or_nbsp(), c.is_hard_line_break()));
        }
    }
    rune_core::sort::small_sort_unstable_by(atoms, |a, b| (a.0, a.1) < (b.0, b.1));
    let mut non_hang = atoms.len();
    let mut rem_hang = m.hanging_advance;
    while non_hang > 0 && (atoms[non_hang - 1].4 || (rem_hang > 0.01 && atoms[non_hang - 1].3)) {
        rem_hang -= atoms[non_hang - 1].2;
        non_hang -= 1;
    }
    if non_hang <= 1 {
        return None;
    }
    let mut used = 0.0f32;
    let mut fit = 0usize;
    for &(_, _, adv, _, _) in &atoms[..non_hang] {
        if used > 0.0 && used + adv > room {
            break;
        }
        used += adv;
        fit += 1;
    }
    (fit >= 1 && fit < non_hang).then_some(LineCap::Chars(fit as u32))
}

fn shrink_before_box(logical_x: f32, prefix_w: f32, box_w: f32, zero_width_backstep: bool) -> LineCap {
    if prefix_w > 0.0 {
        LineCap::Width(logical_x - (prefix_w * 0.5).min(0.5))
    } else if !zero_width_backstep || box_w > 0.0 {
        LineCap::Width(logical_x + box_w * 0.5)
    } else {
        LineCap::Width((logical_x - 0.5).max(0.0))
    }
}

/// Collects caps for misplaced pills and span-box spacers across all lines of every paragraph in
/// one pass, returning whether `caps` changed.
pub(super) fn collect_misplaced_pills(
    layout: &BrokenParagraph,
    box_meta: &BoxMetaMap,
    lines_meta: &[((usize, usize), f32)],
    wrap_anywhere: bool,
    caps: &mut CapsMap,
) -> bool {
    let mut changed = false;
    let mut scratch = PillBreakScratch::default();
    if !caps.by_anchor.is_empty() || !caps.active.is_empty() {
        scratch.stale_lines.resize(lines_meta.len(), false);
        let mut live_keys = FxHashSet::default();
        for (li, line) in layout.lines().enumerate() {
            let Some(&(key, _)) = lines_meta.get(li) else { break };
            live_keys.insert(key);
            let anchor = line_anchor(line, box_meta);
            let prev = caps.active.get(&key).copied();
            if matches!(prev, Some(ActiveCap { anchor: Some(a), .. }) if a != anchor) { scratch.stale_lines[li] = true; }
            let target = caps.by_anchor.get(&(key.0, anchor))
                .map(|&cap| ActiveCap { cap, anchor: Some(anchor) })
                .or_else(|| caps.base.get(&key).map(|&cap| ActiveCap { cap, anchor: None }));
            if prev != target {
                match target { Some(t) => { caps.active.insert(key, t); } None => { caps.active.remove(&key); } }
                changed = true;
            }
        }
        let before_len = caps.active.len();
        caps.active.retain(|k, _| live_keys.contains(k));
        if caps.active.len() != before_len { changed = true; }
    }

    let mut skip_line: Option<(usize, usize)> = None;
    for (li, line) in layout.lines().enumerate() {
        let Some(&(key, room)) = lines_meta.get(li) else { break };
        if scratch.stale_lines.get(li).copied().unwrap_or(false) || skip_line == Some(key) { continue; }
        let anchor = line_anchor(line, box_meta);
        scratch.clear_line();
        scratch.boxes.extend(line.items().filter_map(|it| match it {
            PositionedItem::InlineBox(b) if b.id & PILL_BOX != 0 => Some(b),
            _ => None,
        }));
        let use_trail_index = scratch.boxes.len() > PILL_TRAIL_INDEX_THRESHOLD;
        if use_trail_index {
            for (i, b) in scratch.boxes.iter().enumerate() {
                if b.id & 1 == 1 {
                    scratch.trails.entry(b.id).or_insert(i);
                }
            }
        }
        let m = line.metrics();
        let at = |x: f32| x - m.inline_min_coord - m.offset;
        let mut adjusted = false;
        for (k, lead) in scratch.boxes.iter().enumerate().filter(|(_, b)| b.id & 1 == 0) {
            let trail = if use_trail_index {
                scratch.trails.get(&(lead.id | 1)).map(|&i| &scratch.boxes[i])
            } else {
                scratch.boxes.iter().find(|b| b.id == lead.id | 1)
            };
            if trail.is_some_and(|t| at(t.x) + t.width <= room + 0.5) { continue; }
            let Some(&(lead_index, _)) = box_meta.get(&lead.id) else { continue };
            let trail_end = box_meta.get(&(lead.id | 1)).map_or(usize::MAX, |&(idx, _)| idx);
            let bare_icon = lead.id & PILL_BARE != 0;
            let has_label = has_label_on_line(line, lead_index, trail_end);
            if bare_icon && has_label && m.advance - m.hanging_advance <= room + 0.5 { continue; }
            let mut first = k;
            while first >= 2
                && scratch.boxes[first - 1].id & 1 == 1
                && (scratch.boxes[first - 1].x + scratch.boxes[first - 1].width - scratch.boxes[first].x).abs() < 0.5
                && scratch.boxes[first - 2].id == scratch.boxes[first - 1].id & !1
            {
                first -= 2;
            }
            let first_start = box_meta.get(&scratch.boxes[first].id).map_or(lead_index, |&(idx, _)| idx);
            let (logical_x, prefix_w) =
                logical_prefix_before(layout, box_meta, line, &scratch.boxes[first], first_start, at, &mut scratch.before);
            let prefix_start = (logical_x - prefix_w).max(0.0);

            let fix = if prefix_start < 0.5 {
                if trail.is_some() {
                    None
                } else if !has_label {
                    layout.get(li + 1).and_then(|next| {
                        orphan_line_fix(layout, box_meta, line, next, room, wrap_anywhere, Some(lead.id | 1), caps, key, &mut scratch.next_clusters)
                    })
                } else if !wrap_anywhere {
                    layout.get(li + 1).and_then(|next| {
                        let nm = next.metrics();
                        let t = next.items().find_map(|it| match it { PositionedItem::InlineBox(b) if b.id == lead.id | 1 => Some(b), _ => None })?;
                        let x = t.x - nm.inline_min_coord - nm.offset;
                        (x < 0.5).then_some(LineCap::Width(m.advance + x + t.width + 1.0))
                    })
                } else {
                    None
                }
            } else {
                Some(shrink_before_box(logical_x, prefix_w, scratch.boxes[first].width, true))
            };
            if let Some(cap_val) = fix && caps.insert_anchored(key, anchor, cap_val) {
                changed = true;
                skip_line = Some((key.0, key.1 + 1));
                adjusted = true;
                break;
            }
        }
        if adjusted { continue; }
        if wrap_anywhere
            && scratch.boxes.iter().any(|b| b.id & PILL_BARE == 0)
            && let Some(cap_val) = split_overflowing_pill_line(box_meta, line, room, &mut scratch.atoms)
            && caps.insert_anchored(key, anchor, cap_val)
        {
            changed = true;
            skip_line = Some((key.0, key.1 + 1));
            continue;
        }
        let lr = line.text_range();
        let orphaned_lead = line.items().find_map(|it| match it {
            PositionedItem::InlineBox(b) if b.id & SPAN_BOX != 0 && b.id & 1 == 0 => {
                let &(ib_index, _) = box_meta.get(&b.id)?;
                if !(lr.start >= lr.end || ib_index >= lr.end) { return None; }
                let (logical_x, prefix_w) =
                    logical_prefix_before(layout, box_meta, line, &b, ib_index, at, &mut scratch.before);
                if (logical_x - prefix_w).max(0.0) < 0.5 {
                    layout.get(li + 1).and_then(|next| {
                        orphan_line_fix(layout, box_meta, line, next, room, wrap_anywhere, Some(b.id | 1), caps, key, &mut scratch.next_clusters)
                    })
                } else {
                    Some(shrink_before_box(logical_x, prefix_w, b.width, false))
                }
            }
            _ => None,
        });
        if let Some(cap_val) = orphaned_lead && caps.insert_anchored(key, anchor, cap_val) {
            changed = true;
            skip_line = Some((key.0, key.1 + 1));
            continue;
        }
        if let Some(next) = layout.get(li + 1) {
            let (nm, nr) = (next.metrics(), next.text_range());
            let orphaned_trail = next.items().find_map(|it| match it {
                PositionedItem::InlineBox(b)
                    if b.id & 1 == 1
                        && (b.id & SPAN_BOX != 0
                            || (wrap_anywhere && b.id & PILL_BOX != 0 && b.id & PILL_BARE == 0 && b.width > 0.0)) =>
                {
                    let &(ib_index, _) = box_meta.get(&b.id)?;
                    let x = b.x - nm.inline_min_coord - nm.offset;
                    (x < 0.5 && ib_index <= nr.start).then_some((b.id, x, b.width))
                }
                _ => None,
            });
            if let Some((tid, x, tw)) = orphaned_trail {
                let cap_val = if wrap_anywhere {
                    if let Some(LineCap::Chars(prev_n)) = caps.get(key) {
                        let vis_clusters = line.runs().flat_map(|r| r.clusters()).filter(|c| c.advance() > 0.0).count();
                        let in_flow_boxes = line.items()
                            .filter(|it| matches!(it, PositionedItem::InlineBox(b) if b.kind == InlineBoxKind::InFlow))
                            .count() as u32;
                        if m.advance + x + tw <= room {
                            Some(LineCap::Chars(prev_n + 1))
                        } else if vis_clusters >= 2 && prev_n > in_flow_boxes + 1 {
                            let dec = LineCap::Chars(prev_n - 1);
                            (!caps.contains_anchored(key.0, anchor, dec)).then_some(dec)
                        } else {
                            None
                        }
                    } else if m.advance + x + tw <= room
                        && !caps.contains_anchored(key.0, anchor, LineCap::Width(room))
                    {
                        Some(LineCap::Width(room))
                    } else {
                        let shrink = (m.advance - 1.0).min((room - tw).max(1.0)).max(1.0);
                        (m.advance > 1.5 && !caps.contains_anchored(key.0, anchor, LineCap::Width(shrink)))
                            .then_some(LineCap::Width(shrink))
                    }
                } else if tid & PILL_BOX == 0 {
                    let shrink = (m.advance - 1.0).max(1.0);
                    Some(if m.advance > 1.5 && !caps.contains_anchored(key.0, anchor, LineCap::Width(shrink)) {
                        LineCap::Width(shrink)
                    } else {
                        LineCap::Width(m.advance + x + tw + 1.0)
                    })
                } else {
                    None
                };
                if let Some(cap_val) = cap_val && caps.insert_anchored(key, anchor, cap_val) {
                    changed = true;
                    skip_line = Some((key.0, key.1 + 1));
                }
            }
        }
    }
    changed
}