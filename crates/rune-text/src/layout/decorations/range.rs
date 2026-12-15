//! Cluster-based UTF-8 byte-range snapping and BiDi visual-fragment byte-range resolution for
//! text decorations, highlights, selections, and snapshot fills.

use parley::{Layout, PositionedLayoutItem};

use crate::{CustomTextLayout, Ink, LineEnd, is_hidden_size};

/// Expands `a..b` to enclosing shaped cluster boundaries in `layout` so mid-character UTF-8
/// endpoints (such as `0..1` of `"é"`) never produce unsliceable byte offsets.
#[doc(hidden)]
pub fn snap_range_to_clusters(layout: &Layout<Ink>, a: usize, b: usize) -> (usize, usize) {
    if a >= b {
        return (a, b);
    }
    let na = parley::Cluster::from_byte_index(layout, a)
        .map_or(a, |c| c.text_range().start.min(a));
    let nb = parley::Cluster::from_byte_index(layout, b.saturating_sub(1))
        .map_or(b, |c| c.text_range().end.max(b));
    (na, nb)
}

/// Expands `a..b` to enclosing [`VisualCluster`](crate::VisualCluster) boundaries in `custom`
/// so mid-character UTF-8 endpoints never produce unsliceable byte offsets.
#[doc(hidden)]
pub fn snap_custom_range(custom: &CustomTextLayout, a: usize, b: usize) -> (usize, usize) {
    if a >= b {
        return (a, b);
    }
    let (mut na, mut nb) = (a, b);
    let last_b = b.saturating_sub(1);
    for line in &custom.measured.lines {
        if line.bytes.end < a {
            continue;
        }
        if line.bytes.start > last_b {
            break;
        }
        for cl in &line.clusters {
            if cl.bytes.start <= a && a < cl.bytes.end {
                na = na.min(cl.bytes.start);
            }
            if cl.bytes.start <= last_b && last_b < cl.bytes.end {
                nb = nb.max(cl.bytes.end);
            }
        }
    }
    (na, nb)
}

/// Resolves the UTF-8 byte range within `line` covered by visual box `(bx0, bx1)` (layout-local
/// device px) for logical byte range `a..b`.
///
/// Inspects every shaped cluster (and replaced inline box) on `line` overlapping `a..b` whose
/// horizontal extent falls inside `(bx0, bx1)`, so disjoint BiDi fragments on the same visual
/// line each receive their own exact byte span and mid-character endpoints expand to whole UTF-8
/// clusters. Also includes an explicit Parley hard-line-break cluster (`\n` or `\r\n`) iff
/// `(bx0, bx1)` extends into that line's newline highlight region.
///
/// Returns `None` when no shaped cluster, inline box, or explicit break on `line` falls inside
/// `(bx0, bx1)` (for example, a standalone paragraph-boundary newline box in `ParagraphLayout`).
#[doc(hidden)]
pub fn line_fragment_byte_range(
    layout: &Layout<Ink>,
    line: &parley::Line<'_, Ink>,
    a: usize,
    b: usize,
    bx0: f32,
    bx1: f32,
) -> Option<std::ops::Range<usize>> {
    if a >= b {
        return None;
    }
    let (mut min_s, mut max_e) = (usize::MAX, 0usize);
    let (mut nl_s, mut nl_e, mut nl_rtl) = (usize::MAX, 0usize, false);
    let mut last_run: Option<usize> = None;
    for item in line.items() {
        match item {
            PositionedLayoutItem::GlyphRun(gr) => {
                let run = gr.run();
                let ridx = run.index();
                if last_run == Some(ridx) {
                    continue;
                }
                last_run = Some(ridx);
                if is_hidden_size(run.font_size()) {
                    continue;
                }
                let rr = run.text_range();
                if rr.end <= a || b <= rr.start {
                    continue;
                }
                let mut cx = gr.offset();
                for cl in run.visual_clusters() {
                    let adv = cl.advance();
                    let cr = cl.text_range();
                    if cl.is_hard_line_break() {
                        if cr.start < cr.end {
                            nl_s = nl_s.min(cr.start);
                            nl_e = nl_e.max(cr.end);
                            nl_rtl = cl.is_rtl();
                        }
                    } else if cr.start < b && a < cr.end {
                        let hit = if adv > 0.0 {
                            cx + adv > bx0 + 1e-3 && cx < bx1 - 1e-3
                        } else {
                            cx >= bx0 - 0.25 && cx <= bx1 + 0.25
                        };
                        if hit {
                            min_s = min_s.min(cr.start);
                            max_e = max_e.max(cr.end);
                        }
                    }
                    cx += adv;
                }
            }
            PositionedLayoutItem::InlineBox(ib) => {
                if ib.width > 0.0
                    && ib.x + ib.width > bx0 + 1e-3
                    && ib.x < bx1 - 1e-3
                    && let Some(index) = layout.inline_boxes().find(|b| b.id == ib.id).map(|b| b.index)
                    && let Some(cl) = parley::Cluster::from_byte_index(layout, index)
                {
                    let cr = cl.text_range();
                    if cr.start < b && a < cr.end {
                        min_s = min_s.min(cr.start);
                        max_e = max_e.max(cr.end);
                    }
                }
            }
        }
    }
    let lr = line.text_range();
    if line.break_reason() == parley::BreakReason::Explicit && lr.end > lr.start {
        if nl_s >= nl_e
            && let Some(nl_cl) = parley::Cluster::from_byte_index(layout, lr.end - 1)
        {
            let r = nl_cl.text_range();
            nl_s = r.start;
            nl_e = r.end;
            nl_rtl = nl_cl.is_rtl();
        }
        if nl_s < nl_e && nl_s < b && a < nl_e {
            let m = line.metrics();
            let line_start = m.inline_min_coord + m.offset;
            let plain = layout.inline_boxes().next().is_none();
            let line_end = if layout.alignment() == Some(parley::Alignment::Justify) && plain {
                line_start + line.runs().map(|r| r.advance()).sum::<f32>()
            } else {
                line_start + m.advance
            };
            let covers_nl = if nl_rtl { bx0 < line_start - 0.25 } else { bx1 > line_end + 0.25 };
            if covers_nl {
                min_s = min_s.min(nl_s);
                max_e = max_e.max(nl_e);
            }
        }
    }
    (min_s <= max_e).then_some(min_s..max_e)
}

/// Resolves the UTF-8 byte range on `custom` line `line_idx` covered by visual box `(bx0, bx1)`
/// (device px) for logical byte range `a..b`, preserving CRLF hard-break separator bytes.
#[doc(hidden)]
pub fn custom_fragment_byte_range(
    custom: &CustomTextLayout,
    line_idx: usize,
    a: usize,
    b: usize,
    bx0: f32,
    bx1: f32,
) -> std::ops::Range<usize> {
    let b = b.max(a);
    let Some(line) = custom.measured.lines.get(line_idx) else {
        return a..b;
    };
    let s = custom.scale;
    let (mut min_s, mut max_e) = (usize::MAX, 0usize);
    let mut max_cluster_x = f32::NEG_INFINITY;
    for cl in &line.clusters {
        let lo = cl.x.start.min(cl.x.end) * s;
        let hi = cl.x.start.max(cl.x.end) * s;
        if hi.is_finite() {
            max_cluster_x = max_cluster_x.max(hi);
        }
        if cl.bytes.start < b && a < cl.bytes.end && hi > lo && hi > bx0 + 1e-3 && lo < bx1 - 1e-3 {
            min_s = min_s.min(cl.bytes.start);
            max_e = max_e.max(cl.bytes.end);
        }
    }
    let crosses_nl = line.end == LineEnd::HardBreak && a <= line.bytes.end && line.bytes.end < b;
    let next_start = custom.measured.lines.get(line_idx + 1).map(|l| l.bytes.start);
    let nl_end = next_start.map_or(b, |ns| ns.min(b)).max(line.bytes.end);
    if min_s <= max_e {
        if crosses_nl && (!max_cluster_x.is_finite() || bx1 > max_cluster_x + 0.25) {
            max_e = max_e.max(nl_end);
        }
        return min_s..max_e;
    }
    if crosses_nl {
        return line.bytes.end..nl_end;
    }
    let start = line.bytes.start.max(a).min(b);
    let end = line.bytes.end.min(b).max(start);
    start..end
}