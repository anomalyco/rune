//! Pill-chip and span-box orphan detection and per-line cap fixup for [`super`].

use crate::*;

use super::{ActiveCap, Anchor, BoxMetaMap, CapsMap, LineCap};

/// Logical advance before `first_box` on `line`, and the advance of any contiguous non-whitespace
/// prefix immediately preceding `first_start` on `line` (such as an opening `(` in `(https://…)`).
fn logical_prefix_before(
    layout: &Layout<Ink>,
    box_meta: &BoxMetaMap,
    line: &parley::Line<'_, Ink>,
    first_box: &parley::PositionedInlineBox,
    first_start: usize,
    at: impl Fn(f32) -> f32,
) -> (f32, f32) {
    let mut before: Vec<(usize, usize, f32, bool)> = Vec::new();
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
    before.sort_unstable_by_key(|c| (c.0, c.1));
    let logical_x = if has_rtl || layout.is_rtl() {
        let mut x: f32 = before.iter().map(|c| c.2).sum();
        let target_ord = box_meta.get(&first_box.id).map(|&(_, ord)| ord);
        for item in line.items() {
            if let PositionedLayoutItem::InlineBox(b) = item
                && b.kind == parley::InlineBoxKind::InFlow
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
            PositionedLayoutItem::InlineBox(b) if b.id != first_box.id => box_meta.get(&b.id).is_some_and(|&(idx, _)| idx == expected_end),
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
fn has_label_on_line(line: &parley::Line<'_, Ink>, lead_start: usize, trail_end: usize) -> bool {
    line.runs().any(|run| {
        let r = run.text_range();
        r.start < trail_end && lead_start < r.end && run.clusters().any(|c| {
            let cr = c.text_range();
            cr.start < trail_end && lead_start < cr.end && c.advance() > 0.0
        })
    })
}

/// Cap for a line starting with a leading inline box (and optional unbreakable prefix) that Parley
/// broke right after, stranding it apart from its word on `next`.
#[allow(clippy::too_many_arguments)]
fn orphan_line_fix(
    box_meta: &BoxMetaMap,
    line: &parley::Line<'_, Ink>,
    next: &parley::Line<'_, Ink>,
    room: f32,
    wrap_anywhere: bool,
    trail_id: Option<u64>,
    caps: &CapsMap,
    key: (usize, usize),
) -> Option<LineCap> {
    let m = line.metrics();
    let mut next_clusters: Vec<(usize, usize, f32, bool, bool)> = Vec::new();
    for run in next.runs() {
        for c in run.clusters() {
            let r = c.text_range();
            next_clusters.push((r.start, r.end, c.advance(), c.is_space_or_nbsp(), c.is_hard_line_break()));
        }
    }
    next_clusters.sort_unstable_by_key(|c| (c.0, c.1));
    let first = next_clusters.iter().find(|c| !c.4)?;

    let (mut word_w, mut word_end) = (0.0f32, first.0);
    for &(_, end, adv, is_ws, is_nl) in &next_clusters {
        if is_ws || is_nl { break; }
        word_w += adv;
        word_end = end;
    }
    let trail_w = trail_id.and_then(|tid| {
        let &(idx, _) = box_meta.get(&tid)?;
        (idx <= word_end).then(|| {
            next.items()
                .find_map(|it| match it { PositionedLayoutItem::InlineBox(b) if b.id == tid => Some(b.width), _ => None })
                .unwrap_or(0.0)
        })
    }).unwrap_or(0.0);

    if wrap_anywhere {
        let mut chars_on_line: u32 = line.items()
            .filter(|it| matches!(it, PositionedLayoutItem::InlineBox(b) if b.kind == parley::InlineBoxKind::InFlow))
            .count() as u32;
        for run in line.runs() { chars_on_line += run.clusters().count() as u32; }
        let (mut used, mut add_chars, mut took_visible, mut broke_mid_word) = (m.advance, 0u32, false, false);
        for &(_, _, adv, is_ws, is_nl) in &next_clusters {
            if is_ws || is_nl { break; }
            if took_visible && used + adv > room + 0.5 { broke_mid_word = true; break; }
            used += adv;
            add_chars += 1;
            if adv > 0.0 { took_visible = true; }
        }
        if broke_mid_word && add_chars > 0 {
            let mut n = chars_on_line + add_chars;
            if let Some(LineCap::Chars(prev_n)) = caps.get(key) && n <= prev_n { n = prev_n + 1; }
            return Some(LineCap::Chars(n));
        }
    }

    (word_w > 0.0).then_some(LineCap::Width(m.advance + word_w + trail_w + 1.0))
}

fn line_anchor(line: &parley::Line<'_, Ink>, box_meta: &BoxMetaMap) -> Anchor {
    let lr = line.text_range();
    let text_start = if lr.start <= lr.end { lr.start } else { usize::MAX };
    let first_box = line.items().filter_map(|it| match it {
        PositionedLayoutItem::InlineBox(b) if b.kind == parley::InlineBoxKind::InFlow => {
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

fn shrink_before_box(logical_x: f32, prefix_w: f32, box_w: f32, zero_width_backstep: bool) -> LineCap {
    if prefix_w > 0.0 {
        // Keep non-whitespace prefix (such as `(` before a link) attached to the box.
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
    layout: &Layout<Ink>,
    box_meta: &BoxMetaMap,
    lines_meta: &[((usize, usize), f32)],
    wrap_anywhere: bool,
    caps: &mut CapsMap,
) -> bool {
    let mut changed = false;
    let mut stale_lines: Vec<bool> = Vec::new();
    if !caps.by_anchor.is_empty() || !caps.active.is_empty() {
        stale_lines.resize(lines_meta.len(), false);
        let mut live_keys = FxHashSet::default();
        for (li, line) in layout.lines().enumerate() {
            let Some(&(key, _)) = lines_meta.get(li) else { break };
            live_keys.insert(key);
            let anchor = line_anchor(&line, box_meta);
            let prev = caps.active.get(&key).copied();
            if matches!(prev, Some(ActiveCap { anchor: Some(a), .. }) if a != anchor) { stale_lines[li] = true; }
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
    let mut boxes: Vec<parley::PositionedInlineBox> = Vec::new();
    for (li, line) in layout.lines().enumerate() {
        let Some(&(key, room)) = lines_meta.get(li) else { break };
        if stale_lines.get(li).copied().unwrap_or(false) || skip_line == Some(key) { continue; }
        let anchor = line_anchor(&line, box_meta);
        boxes.clear();
        boxes.extend(line.items().filter_map(|it| match it {
            PositionedLayoutItem::InlineBox(b) if b.id & PILL_BOX != 0 => Some(b),
            _ => None,
        }));
        let m = line.metrics();
        // Device px from the start of the line's content, as the breaker counts.
        let at = |x: f32| x - m.inline_min_coord - m.offset;
        let mut adjusted = false;
        for (k, lead) in boxes.iter().enumerate().filter(|(_, b)| b.id & 1 == 0) {
            let trail = boxes.iter().find(|b| b.id == lead.id | 1);
            if trail.is_some_and(|t| at(t.x) + t.width <= room + 0.5) { continue; }
            let Some(&(lead_index, _)) = box_meta.get(&lead.id) else { continue };
            let trail_end = box_meta.get(&(lead.id | 1)).map_or(usize::MAX, |&(idx, _)| idx);
            let bare_icon = lead.id & PILL_BARE != 0;
            let has_label = has_label_on_line(&line, lead_index, trail_end);
            if bare_icon && has_label && m.advance - m.hanging_advance <= room + 0.5 { continue; }
            let mut first = k;
            while first >= 2
                && boxes[first - 1].id & 1 == 1
                && (boxes[first - 1].x + boxes[first - 1].width - boxes[first].x).abs() < 0.5
                && boxes[first - 2].id == boxes[first - 1].id & !1
            {
                first -= 2;
            }
            let first_start = box_meta.get(&boxes[first].id).map_or(lead_index, |&(idx, _)| idx);
            let (logical_x, prefix_w) = logical_prefix_before(layout, box_meta, &line, &boxes[first], first_start, at);
            let prefix_start = (logical_x - prefix_w).max(0.0);

            let fix = if prefix_start < 0.5 {
                if trail.is_some() {
                    None
                } else if !has_label {
                    layout.get(li + 1).and_then(|next| orphan_line_fix(box_meta, &line, &next, room, wrap_anywhere, Some(lead.id | 1), caps, key))
                } else {
                    // A chip starting a line whose trail alone went on to the next: widen this line
                    // to hold the whole pill. A label that itself went on is wider than a line: it wraps.
                    layout.get(li + 1).and_then(|next| {
                        let nm = next.metrics();
                        let t = next.items().find_map(|it| match it { PositionedLayoutItem::InlineBox(b) if b.id == lead.id | 1 => Some(b), _ => None })?;
                        let x = t.x - nm.inline_min_coord - nm.offset;
                        (x < 0.5).then_some(LineCap::Width(m.advance + x + t.width + 1.0))
                    })
                }
            } else {
                Some(shrink_before_box(logical_x, prefix_w, boxes[first].width, true))
            };
            if let Some(cap_val) = fix && caps.insert_anchored(key, anchor, cap_val) {
                changed = true;
                skip_line = Some((key.0, key.1 + 1));
                adjusted = true;
                break;
            }
        }
        if adjusted { continue; }
        // Keep a padded `SpanBox`'s leading spacer with its first word and its trailing spacer
        // with its last word while still allowing multi-word span boxes to wrap inside.
        let lr = line.text_range();
        let orphaned_lead = line.items().find_map(|it| match it {
            PositionedLayoutItem::InlineBox(b) if b.id & SPAN_BOX != 0 && b.id & 1 == 0 => {
                let &(ib_index, _) = box_meta.get(&b.id)?;
                if !(lr.start >= lr.end || ib_index >= lr.end) { return None; }
                let (logical_x, prefix_w) = logical_prefix_before(layout, box_meta, &line, &b, ib_index, at);
                if (logical_x - prefix_w).max(0.0) < 0.5 {
                    layout.get(li + 1).and_then(|next| orphan_line_fix(box_meta, &line, &next, room, wrap_anywhere, Some(b.id | 1), caps, key))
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
                PositionedLayoutItem::InlineBox(b) if b.id & SPAN_BOX != 0 && b.id & 1 == 1 => {
                    let &(ib_index, _) = box_meta.get(&b.id)?;
                    let x = b.x - nm.inline_min_coord - nm.offset;
                    (x < 0.5 && ib_index <= nr.start).then_some((x, b.width))
                }
                _ => None,
            });
            if let Some((x, tw)) = orphaned_trail {
                let shrink = (m.advance - 1.0).max(1.0);
                let cap_val = if m.advance > 1.5 && !caps.contains_anchored(key.0, anchor, LineCap::Width(shrink)) {
                    LineCap::Width(shrink)
                } else {
                    LineCap::Width(m.advance + x + tw + 1.0)
                };
                if caps.insert_anchored(key, anchor, cap_val) {
                    changed = true;
                    skip_line = Some((key.0, key.1 + 1));
                }
            }
        }
    }
    changed
}
