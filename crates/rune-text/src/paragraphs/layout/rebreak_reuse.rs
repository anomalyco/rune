//! Pass-local reuse of shared `Rc<Layout<Ink>>` paragraphs across width and alignment rebreaks,
//! plus plain-row eligibility and per-paragraph line-widget placement helpers for `layout.rs`.

use std::rc::Rc;

use parley::Layout;

use super::super::types::{no_wrap_ranges_in, shaped, span_boxes_in, span_styles_in, spans_in};
use crate::{Block, Flow, Ink, LineLayout, LineWidgetRun, PlacedLineWidget, Span, TextInput};

struct RebreakReuseSlot {
    key: u64,
    flow: Flow,
    src: Rc<Layout<Ink>>,
    dst: Rc<Layout<Ink>>,
    height: f32,
    widths: [f32; 2],
    base_clean: bool,
}

/// Four-slot direct-mapped pass-local cache mapping a shared source `Rc<Layout<Ink>>` to its
/// newly re-broken `Rc<Layout<Ink>>` at the current pass's width and alignment.
///
/// Both `lookup` and `insert` require `Rc::strong_count(src) > 1` so unique rows never pay probe
/// work or evict shared templates.
#[derive(Default)]
pub(super) struct RebreakReuseCache([Option<RebreakReuseSlot>; 4]);

impl RebreakReuseCache {
    pub(super) fn lookup(
        &self,
        key: u64,
        flow: Flow,
        src: &Rc<Layout<Ink>>,
    ) -> Option<(Rc<Layout<Ink>>, f32, [f32; 2], bool)> {
        if Rc::strong_count(src) <= 1 {
            return None;
        }
        let slot = self.0[(key as usize) & 3].as_ref()?;
        (slot.key == key && slot.flow == flow && Rc::ptr_eq(&slot.src, src))
            .then(|| (Rc::clone(&slot.dst), slot.height, slot.widths, slot.base_clean))
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn insert(
        &mut self,
        key: u64,
        flow: Flow,
        src: &Rc<Layout<Ink>>,
        dst: &Rc<Layout<Ink>>,
        height: f32,
        widths: [f32; 2],
        base_clean: bool,
    ) {
        if Rc::strong_count(src) <= 1 {
            return;
        }
        self.0[(key as usize) & 3] = Some(RebreakReuseSlot {
            key,
            flow,
            src: Rc::clone(src),
            dst: Rc::clone(dst),
            height,
            widths,
            base_clean,
        });
    }
}

/// Whether paragraph byte range `a..b` has no per-row block, indent, `LineLayout`, pill/isolate,
/// line-widget, span, box, or no-wrap overrides and may share a pass-local `Rc<Layout<Ink>>`.
#[allow(clippy::too_many_arguments)]
pub(super) fn is_plain_shareable_row(
    can_share_blank: bool,
    spec: &TextInput<'_>,
    layout_spans: &[Span],
    layout_disjoint: bool,
    block: Block,
    para_indent: f32,
    para_ll: &[LineLayout],
    isolates: &[(u32, u32)],
    para_widgets: &[LineWidgetRun],
    a: usize,
    b: usize,
) -> bool {
    can_share_blank
        && block == Block::Paragraph
        && para_indent == 0.0
        && para_ll.is_empty()
        && isolates.is_empty()
        && para_widgets.is_empty()
        && (layout_spans.is_empty() || spans_in(layout_spans, a, b, &[], layout_disjoint).next().is_none())
        && (spec.span_boxes.is_empty() || span_boxes_in(spec.span_boxes, a, b, &[]).next().is_none())
        && (spec.no_wrap_ranges.is_empty() || no_wrap_ranges_in(spec.no_wrap_ranges, a, b, &[]).next().is_none())
        && (spec.span_styles.is_empty() || span_styles_in(spec.span_styles, a, b, &[]).next().is_none())
}

pub(super) struct ResolvedParaWidgets {
    last_li: usize,
    widget_lines: Vec<(usize, LineWidgetRun)>,
    pub(super) interior_gaps: Vec<(usize, f64)>,
    pub(super) total_interior_gap: f64,
}

impl ResolvedParaWidgets {
    pub(super) fn place_interior(
        &self,
        layout: &Layout<Ink>,
        py: f32,
        scale: f32,
        placed_widgets: &mut Vec<PlacedLineWidget>,
    ) {
        if self.widget_lines.is_empty() {
            return;
        }
        let mut prev_li = usize::MAX;
        let mut wy = 0.0f32;
        for &(li, w) in &self.widget_lines {
            if li < self.last_li {
                if li != prev_li {
                    prev_li = li;
                    wy = py + layout.get(li).map_or(0.0, |l| l.metrics().block_max_coord);
                }
                let gh = w.height * scale;
                placed_widgets.push(PlacedLineWidget { child: w.child, y: wy, height: gh });
                wy += gh;
            }
        }
    }

    pub(super) fn place_trailing(
        &self,
        scale: f32,
        y: &mut f64,
        placed_widgets: &mut Vec<PlacedLineWidget>,
    ) {
        if self.widget_lines.is_empty() {
            return;
        }
        for &(li, w) in &self.widget_lines {
            if li == self.last_li {
                let gh = w.height * scale;
                placed_widgets.push(PlacedLineWidget { child: w.child, y: y.round() as f32, height: gh });
                *y += f64::from(gh);
            }
        }
    }
}

/// Maps a paragraph's [`LineWidgetRun`]s onto visual line indices and aggregates interior line
/// gaps so wrapped paragraphs can reserve widget height before final placement.
pub(super) fn resolve_para_widgets(
    layout: &Layout<Ink>,
    para_widgets: &[LineWidgetRun],
    isolates: &[(u32, u32)],
    a: usize,
    b: usize,
    scale: f32,
) -> ResolvedParaWidgets {
    let last_li = layout.len().saturating_sub(1);
    let mut widget_lines: Vec<(usize, LineWidgetRun)> = Vec::new();
    let mut interior_gaps: Vec<(usize, f64)> = Vec::new();
    let mut total_interior_gap = 0.0f64;
    if !para_widgets.is_empty() {
        widget_lines.reserve(para_widgets.len());
        for &w in para_widgets {
            let li = if a == b || layout.len() <= 1 {
                last_li
            } else {
                let local_shaped = shaped(isolates, (w.at as usize).clamp(a, b) - a);
                let mut found_li = last_li;
                for (idx, l) in layout.lines().enumerate() {
                    let r = l.text_range();
                    if r.start <= r.end && local_shaped < r.end {
                        found_li = idx;
                        break;
                    }
                }
                found_li
            };
            let wh = if w.height.is_finite() && w.height > 0.0 { w.height } else { 0.0 };
            widget_lines.push((li, LineWidgetRun { height: wh, ..w }));
            if li < last_li && wh > 0.0 {
                let gap_px = f64::from(wh) * f64::from(scale);
                total_interior_gap += gap_px;
                if let Some(last) = interior_gaps.last_mut().filter(|(prev_li, _)| *prev_li == li) {
                    last.1 += gap_px;
                } else {
                    interior_gaps.push((li, gap_px));
                }
            }
        }
    }
    ResolvedParaWidgets { last_li, widget_lines, interior_gaps, total_interior_gap }
}
