//! Laying out and placing child elements inside a text element's in-flow
//! [`InlineBox`](crate::InlineBox) slots and [`El::trailing_on_last_line`](crate::El::trailing_on_last_line)
//! slot right after `lay_out_text`, without turning the text node into a Taffy container.

use std::borrow::Cow;

use parley::PositionedLayoutItem;

use super::*;
use crate::el::{Flow, Pin};
use crate::text::{INLINE_BOX, InlineBoxRun, TextFlow};

/// Placement of a text element's [`El::trailing_on_last_line`](crate::El::trailing_on_last_line)
/// child, shared between Taffy leaf measurement and post-layout placement so frame 1 height and
/// coordinates always agree without a second text shaping pass.
#[derive(Clone, Copy, Debug)]
pub(in crate::runtime) struct TrailingPlacement {
    /// Whether the trailing child fits on the text's last visible line.
    pub(in crate::runtime) on_last_line: bool,
    /// Trailing child X relative to the text content box left edge (`x0`), in logical points.
    pub(in crate::runtime) x: f32,
    /// Trailing child Y relative to the text layout top (`oy` when on last line, `y0` otherwise),
    /// in logical points.
    pub(in crate::runtime) y: f32,
    /// Total content-box height (text + trailing child) in logical points.
    pub(in crate::runtime) total_height: f32,
    /// Minimum content-box width required by this placement in logical points.
    pub(in crate::runtime) min_width: f32,
}

fn last_line_is_rtl(layout: &Layout<Ink>, line: &parley::Line<'_, Ink>, content: Option<&str>) -> bool {
    if layout.is_rtl() {
        return true;
    }
    if let Some(text) = content
        && let Some(slice) = text.get(line.text_range())
        && crate::Direction::of(slice) == Some(crate::Direction::Rtl)
    {
        return true;
    }
    let mut saw_run = false;
    let mut all_rtl = true;
    for run in line.runs() {
        if run.advance() > 0.0 {
            saw_run = true;
            if !run.is_rtl() {
                all_rtl = false;
                break;
            }
        }
    }
    saw_run && all_rtl
}

/// Computes whether a trailing child of size `(child_w, child_h)` fits on the last visible line
/// of `layout` with at least `gap` points between them, and its exact coordinates and resulting
/// container dimensions in logical points.
#[allow(clippy::too_many_arguments)]
pub(in crate::runtime) fn trailing_layout(
    layout: &Layout<Ink>,
    spec: &TextSpec,
    node_flow: Flow,
    content: Option<&str>,
    gap: f32,
    child_w: f32,
    child_h: f32,
    container_w: Option<f32>,
    scale: f32,
) -> TrailingPlacement {
    let text_h = clamped_height(layout, spec, scale) / scale;
    let shown_lines = if spec.max_lines > 0 {
        layout.len().min(spec.max_lines as usize)
    } else {
        layout.len()
    };
    let last_line = shown_lines.checked_sub(1).and_then(|idx| layout.get(idx));
    let (last_line_top, last_line_bottom, last_line_w, last_line_rtl) = match last_line {
        Some(line) => {
            let m = line.metrics();
            let top = m.block_min_coord / scale;
            let bot = m.block_max_coord / scale;
            let ink_w = (m.advance - m.hanging_advance).max(0.0);
            let end_px = if ink_w > 0.0 {
                (m.inline_min_coord + m.indent + ink_w).max(0.0)
            } else {
                0.0
            };
            let rtl = last_line_is_rtl(layout, &line, content) || node_flow == Flow::Rtl;
            (top, bot, end_px / scale, rtl)
        }
        None => (0.0, text_h, 0.0, layout.is_rtl() || node_flow == Flow::Rtl),
    };

    let slack = super::text_layout::FIT_SLACK / scale + 1e-3;
    let need_for_start = if last_line_w > 0.0 { last_line_w + gap + child_w } else { child_w };
    let on_last_line = if last_line_rtl || spec.align == crate::el::Align::End {
        false
    } else {
        match container_w {
            None => true,
            Some(cw) => match spec.align {
                crate::el::Align::Start => need_for_start <= cw + slack,
                crate::el::Align::Center => {
                    let right_edge = (cw + last_line_w) * 0.5;
                    let need_right = if last_line_w > 0.0 { right_edge + gap + child_w } else { child_w };
                    need_right <= cw + slack
                }
                crate::el::Align::End => false,
            },
        }
    };

    if on_last_line {
        let min_w = match spec.align {
            crate::el::Align::Center if last_line_w > 0.0 => last_line_w + 2.0 * (gap + child_w),
            _ => need_for_start,
        };
        let min_width = container_w.map_or(min_w, |cw| min_w.min(cw));
        let cw = container_w.unwrap_or(min_width);
        let line_bot = last_line_bottom.min(text_h);
        let total_height = text_h.max(last_line_top + child_h);
        let y = (line_bot - child_h).max(last_line_top);
        let x = (cw - child_w).max(0.0);
        TrailingPlacement { on_last_line: true, x, y, total_height, min_width }
    } else {
        let min_width = child_w;
        let cw = container_w.unwrap_or(child_w);
        let total_height = text_h + child_h;
        let y = text_h;
        let x = if node_flow == Flow::Rtl { 0.0 } else { (cw - child_w).max(0.0) };
        TrailingPlacement { on_last_line: false, x, y, total_height, min_width }
    }
}

/// Looks up the pre-measured intrinsic `[width, height]` of node `idx`'s trailing child in a
/// slice sorted by parent node index.
#[inline]
pub(in crate::runtime) fn trailing_size(sizes: &[(usize, [f32; 2])], idx: usize) -> Option<[f32; 2]> {
    if sizes.is_empty() {
        return None;
    }
    sizes.binary_search_by_key(&idx, |&(i, _)| i).ok().map(|k| sizes[k].1)
}

fn nth_direct_child(nodes: &[Node], parent_idx: usize, ord: usize) -> Option<(usize, usize)> {
    let mut cur = 0usize;
    let mut scan = parent_idx + 1;
    while scan < nodes.len() && nodes[scan].parent().is_some_and(|p| p >= parent_idx) {
        if nodes[scan].parent() == Some(parent_idx) {
            let start = scan;
            scan += 1;
            while scan < nodes.len() && nodes[scan].parent().is_some_and(|p| p >= start) {
                scan += 1;
            }
            if cur == ord {
                return Some((start, scan));
            }
            cur += 1;
        } else {
            scan += 1;
        }
    }
    None
}

/// Collects every node index using `trailing_on_last_line` directly into the result buffer
/// (zero-alloc when empty), avoiding a separate temporary parent-index `Vec`.
fn collect_trailing_parents(nodes: &[Node]) -> Vec<(usize, [f32; 2])> {
    let mut sizes = Vec::new();
    for (i, n) in nodes.iter().enumerate() {
        if n.text_spec().is_some_and(|t| t.cold.trailing_last_line.is_some()) {
            sizes.push((i, [0.0, 0.0]));
        }
    }
    sizes
}

/// Measures every [`El::trailing_on_last_line`](crate::El::trailing_on_last_line) child once at
/// its intrinsic size before the main Taffy pass so text leaves can decide fit and exact height on
/// frame 1 without a second text shaping pass. Returns `(parent_idx, [w, h])` sorted ascending
/// by `parent_idx` (empty with zero allocation when no text uses `trailing_on_last_line`).
pub(in crate::runtime) fn measure_trailing_children(
    taffy: &mut LayoutEngine,
    nodes: &[Node],
    tables: &types::NodeTables,
    text: &mut TextSystem,
    scale: f32,
) -> Vec<(usize, [f32; 2])> {
    let mut sizes = collect_trailing_parents(nodes);
    if sizes.is_empty() {
        return sizes;
    }
    // Measure post-order so nested trailing children are solved first; filling from the back keeps
    // `&sizes[k + 1..]` strictly ascending by node index.
    for k in (0..sizes.len()).rev() {
        let parent_idx = sizes[k].0;
        let trailing = nodes[parent_idx].text_spec().unwrap().cold.trailing_last_line.unwrap();
        let sz = if let Some((child_idx, _)) = nth_direct_child(nodes, parent_idx, trailing.child as usize) {
            let room = Size {
                width: AvailableSpace::MaxContent,
                height: AvailableSpace::MaxContent,
            };
            super::text_layout::compute_layout_with_trailing(
                taffy,
                nodes[child_idx].taffy,
                room,
                nodes,
                tables,
                text,
                scale,
                &sizes[k + 1..],
            );
            let l = taffy.box_layout(nodes[child_idx].taffy);
            [l.w.max(0.0), l.h.max(0.0)]
        } else {
            [0.0, 0.0]
        };
        sizes[k].1 = sz;
    }
    sizes
}

/// Like [`measure_trailing_children`], releasing preserved text layouts on re-measured leaves.
pub(in crate::runtime) fn measure_trailing_children_mut(
    taffy: &mut LayoutEngine,
    nodes: &mut [Node],
    tables: &types::NodeTables,
    text: &mut TextSystem,
    scale: f32,
) -> Vec<(usize, [f32; 2])> {
    measure_trailing_children_mut_inner(taffy, nodes, tables, text, scale, None)
}

/// Like [`measure_trailing_children_mut`], recording released leaves for in-place `live_size`.
pub(in crate::runtime) fn measure_trailing_children_recording(
    taffy: &mut LayoutEngine,
    nodes: &mut [Node],
    tables: &types::NodeTables,
    text: &mut TextSystem,
    scale: f32,
    released: &mut super::text_layout::ReleasedTextMap,
) -> Vec<(usize, [f32; 2])> {
    measure_trailing_children_mut_inner(taffy, nodes, tables, text, scale, Some(released))
}

fn measure_trailing_children_mut_inner(
    taffy: &mut LayoutEngine,
    nodes: &mut [Node],
    tables: &types::NodeTables,
    text: &mut TextSystem,
    scale: f32,
    mut released: Option<&mut super::text_layout::ReleasedTextMap>,
) -> Vec<(usize, [f32; 2])> {
    let mut sizes = collect_trailing_parents(nodes);
    if sizes.is_empty() {
        return sizes;
    }
    for k in (0..sizes.len()).rev() {
        let parent_idx = sizes[k].0;
        let trailing = nodes[parent_idx].text_spec().unwrap().cold.trailing_last_line.unwrap();
        let sz = if let Some((child_idx, _)) = nth_direct_child(nodes, parent_idx, trailing.child as usize) {
            let room = Size { width: AvailableSpace::MaxContent, height: AvailableSpace::MaxContent };
            let child_taffy = nodes[child_idx].taffy;
            if let Some(released) = released.as_deref_mut() {
                super::text_layout::compute_layout_with_trailing_live(taffy, child_taffy, room, false, nodes, tables, text, scale, &sizes[k + 1..], released);
            } else {
                super::text_layout::compute_layout_with_trailing_mut(taffy, child_taffy, room, nodes, tables, text, scale, &sizes[k + 1..]);
            }
            let l = taffy.box_layout(child_taffy);
            [l.w.max(0.0), l.h.max(0.0)]
        } else {
            [0.0, 0.0]
        };
        sizes[k].1 = sz;
    }
    sizes
}

/// Whether node `i` is an elided inline child of a text node (zeroed out by
/// [`place_inline_children`] when `truncate` or `max_lines` cut its box). Paint, hit testing,
/// AccessKit, and the web mirror skip the child and its entire subtree while hidden; widening
/// the text restores it on relayout.
#[inline]
pub(crate) fn is_elided_inline_child(nodes: &[Node], i: usize) -> bool {
    let n = &nodes[i];
    n.local.w <= 0.0
        && n.local.h <= 0.0
        && n.target == [0.0; 4]
        && n.parent().is_some_and(|p| {
            nodes[p]
                .text()
                .as_ref()
                .is_some_and(|t| !t.cold.inline_boxes.is_empty() || !t.cold.line_widgets.is_empty())
        })
}

/// Lays out and places every inline child and trailing-on-last-line child of text node
/// `parent_idx` using its laid-out Parley coordinates, and zeroes any inline child whose box was
/// elided by `truncate` or `max_lines`.
pub(in crate::runtime) fn place_inline_children(
    taffy: &mut LayoutEngine,
    text: &mut TextSystem,
    nodes: &mut [Node],
    tables: &mut types::NodeTables,
    parent_idx: usize,
    scale: f32,
) {
    place_inline_children_inner(taffy, text, nodes, tables, parent_idx, scale, None);
}

/// Like [`place_inline_children`], preserving prior layout identity on released child leaves
/// during in-place `live_size` and `live_text_reflow` passes.
#[allow(clippy::too_many_arguments)]
pub(in crate::runtime) fn place_inline_children_recording(
    taffy: &mut LayoutEngine,
    text: &mut TextSystem,
    nodes: &mut [Node],
    tables: &mut types::NodeTables,
    parent_idx: usize,
    scale: f32,
    released: &mut super::text_layout::ReleasedTextMap,
) {
    place_inline_children_inner(taffy, text, nodes, tables, parent_idx, scale, Some(released));
}

#[allow(clippy::too_many_arguments)]
fn place_inline_children_inner(
    taffy: &mut LayoutEngine,
    text: &mut TextSystem,
    nodes: &mut [Node],
    tables: &mut types::NodeTables,
    parent_idx: usize,
    scale: f32,
    mut released: Option<&mut super::text_layout::ReleasedTextMap>,
) {
    let Some(spec) = nodes[parent_idx].text_spec() else { return };
    let has_inline = !spec.cold.inline_boxes.is_empty();
    let trailing = spec.cold.trailing_last_line;
    let has_widgets = !spec.cold.line_widgets.is_empty();
    if !has_inline && trailing.is_none() && !has_widgets {
        return;
    }
    if has_widgets {
        place_line_widgets(taffy, text, nodes, tables, parent_idx, scale, released);
        return;
    }
    let Some(laid) = nodes[parent_idx].text_layout().cloned() else {
        return;
    };
    let Some(layout) = laid.single().or_else(|| laid.columns().map(|c| &c.layout)).cloned() else {
        return;
    };
    let flow = laid.view();
    let pins = tables.node_inset(&nodes[parent_idx]);
    let x0 = pins[0];
    let x1 = (nodes[parent_idx].local.w - pins[2]).max(x0);
    let y0 = pins[1];
    let y1 = (nodes[parent_idx].local.h - pins[3]).max(y0);
    let ox = text_x(spec, x0, x1, text_width(flow.full_width()) / scale, flow.flow());
    let oy = text_y(spec, y0, y1, text_height(spec, flow, scale) / scale);
    let parent_target = [nodes[parent_idx].target[0], nodes[parent_idx].target[1]];

    let runs: Cow<'_, [InlineBoxRun]> = if has_inline {
        match nodes[parent_idx].elided {
            None => Cow::Borrowed(&spec.cold.inline_boxes),
            Some(elision) => Cow::Owned(elision.inline_boxes(&spec.cold.inline_boxes, spec.display_str(nodes[parent_idx].input.as_deref()).len())),
        }
    } else {
        Cow::Borrowed(&[])
    };

    // Collect direct children of `parent_idx` in tree order and each child's subtree end.
    let mut direct: Vec<(usize, usize)> = Vec::new();
    let mut scan = parent_idx + 1;
    while scan < nodes.len() && nodes[scan].parent().is_some_and(|p| p >= parent_idx) {
        if nodes[scan].parent() == Some(parent_idx) {
            let start = scan;
            scan += 1;
            while scan < nodes.len() && nodes[scan].parent().is_some_and(|p| p >= start) {
                scan += 1;
            }
            direct.push((start, scan));
        } else {
            scan += 1;
        }
    }
    if direct.is_empty() {
        return;
    }

    // Map direct child ordinal -> placed `[x, y, w, h]` in parent-local points.
    let mut placed: Vec<Option<[f32; 4]>> = vec![None; direct.len()];
    if has_inline {
        for piece in flow.pieces() {
            for li in piece.line_range() {
                let Some(line) = piece.layout.get(li) else { continue };
                for item in line.items() {
                    let PositionedLayoutItem::InlineBox(b) = item else { continue };
                    if b.id & INLINE_BOX == 0 {
                        continue;
                    }
                    let run_idx = (b.id & !INLINE_BOX) as usize;
                    let Some(run) = runs.get(run_idx) else { continue };
                    let ord = run.child as usize;
                    if let Some(slot) = placed.get_mut(ord) {
                        *slot = Some([
                            ox + (piece.x + b.x) / scale,
                            oy + (piece.y + b.y) / scale,
                            b.width / scale,
                            b.height / scale,
                        ]);
                    }
                }
            }
        }
    }

    let trailing_ord = trailing.map(|tr| tr.child as usize);
    if let Some(tr) = trailing
        && let Some(&(child_idx, _)) = direct.get(tr.child as usize)
    {
        let container_w = (x1 - x0).max(0.0);
        let child_taffy = nodes[child_idx].taffy;
        let mut l = taffy.box_layout(child_taffy);
        if l.w > container_w + 0.5 && container_w > 0.0 {
            let room = Size {
                width: AvailableSpace::Definite(container_w),
                height: AvailableSpace::MaxContent,
            };
            if let Some(released) = released.as_deref_mut() {
                super::text_layout::compute_layout_with_trailing_live(taffy, child_taffy, room, false, nodes, tables, text, scale, &[], released);
            } else {
                super::text_layout::compute_layout_mut(taffy, child_taffy, room, nodes, tables, text, scale);
            }
            l = taffy.box_layout(child_taffy);
        }
        let cw = l.w.max(0.0);
        let ch = l.h.max(0.0);
        let spec = nodes[parent_idx].text_spec().unwrap();
        let content = nodes[parent_idx].elided.is_none().then_some(spec.display_str(nodes[parent_idx].input.as_deref()));
        let tp = trailing_layout(&layout, spec, nodes[parent_idx].flow(), content, tr.gap, cw, ch, Some(container_w), scale);
        let cy = if tp.on_last_line { oy + tp.y } else { y0 + tp.y };
        placed[tr.child as usize] = Some([x0 + tp.x, cy, cw, ch]);
    }

    // Solve Taffy layout for each placed inline-box child at its fixed `(w, h)` before mutating `nodes`.
    // The trailing child was already solved at its intrinsic (or clamped) width above.
    for (ord, (&(child_idx, _), rect)) in direct.iter().zip(&placed).enumerate() {
        if trailing_ord == Some(ord) {
            continue;
        }
        let Some([_, _, w, h]) = *rect else { continue };
        let room = Size {
            width: AvailableSpace::Definite(w.max(0.0)),
            height: AvailableSpace::Definite(h.max(0.0)),
        };
        let child_taffy = nodes[child_idx].taffy;
        if let Some(released) = released.as_deref_mut() {
            super::text_layout::compute_layout_with_trailing_live(taffy, child_taffy, room, false, nodes, tables, text, scale, &[], released);
        } else {
            super::text_layout::compute_layout_mut(taffy, child_taffy, room, nodes, tables, text, scale);
        }
    }

    // Write `local`, `target`, and `inset` for each child subtree (or zero if elided).
    for (&(child_idx, sub_end), rect) in direct.iter().zip(&placed) {
        if let Some([cx, cy, cw, ch]) = *rect {
            let mut l = taffy.box_layout(nodes[child_idx].taffy);
            if nodes[child_idx].flow() == Flow::Rtl {
                l.inset.swap(0, 2);
            }
            let w = if l.w > 0.0 || cw == 0.0 { l.w } else { cw };
            let h = if l.h > 0.0 || ch == 0.0 { l.h } else { ch };
            let tx = parent_target[0] + cx;
            let ty = parent_target[1] + cy;
            nodes[child_idx].local = MRect::new(cx, cy, w, h);
            nodes[child_idx].target = [tx, ty, tx + w, ty + h];
            tables.set_node_inset(&mut nodes[child_idx], l.inset);

            for d in child_idx + 1..sub_end {
                let mut dl = taffy.box_layout(nodes[d].taffy);
                if let Some(p) = nodes[d].parent().filter(|&p| nodes[p].flow() == Flow::Rtl && nodes[d].pin() == Pin::Flowing) {
                    dl.x = nodes[p].local.w - dl.x - dl.w;
                }
                if nodes[d].flow() == Flow::Rtl {
                    dl.inset.swap(0, 2);
                }
                nodes[d].local = MRect::new(dl.x, dl.y, dl.w, dl.h);
                let (px, py) = nodes[d].parent().map_or((0.0, 0.0), |p| (nodes[p].target[0], nodes[p].target[1]));
                let dx = px + dl.x;
                let dy = py + dl.y;
                nodes[d].target = [dx, dy, dx + dl.w, dy + dl.h];
                tables.set_node_inset(&mut nodes[d], dl.inset);
            }
        } else {
            for n in &mut nodes[child_idx..sub_end] {
                n.local = MRect::ZERO;
                n.target = [0.0; 4];
                n.clear_inset();
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn place_line_widgets(
    taffy: &mut LayoutEngine,
    text: &mut TextSystem,
    nodes: &mut [Node],
    tables: &mut types::NodeTables,
    parent_idx: usize,
    scale: f32,
    mut released: Option<&mut super::text_layout::ReleasedTextMap>,
) {
    let Some(spec) = nodes[parent_idx].text_spec() else { return };
    let Some(crate::text::TextLayout::Paragraphs(pl)) = nodes[parent_idx].text_layout() else {
        return;
    };
    let pl = pl.clone();
    let pins = tables.node_inset(&nodes[parent_idx]);
    let x0 = pins[0];
    let x1 = (nodes[parent_idx].local.w - pins[2]).max(x0);
    let y0 = pins[1];
    let y1 = (nodes[parent_idx].local.h - pins[3]).max(y0);
    let content_w = (x1 - x0).max(0.0);
    let oy = text_y(spec, y0, y1, text_height(spec, TextFlow::Paragraphs(&pl), scale) / scale);
    let parent_target = [nodes[parent_idx].target[0], nodes[parent_idx].target[1]];

    let mut direct: Vec<(usize, usize)> = Vec::new();
    let mut scan = parent_idx + 1;
    while scan < nodes.len() && nodes[scan].parent().is_some_and(|p| p >= parent_idx) {
        if nodes[scan].parent() == Some(parent_idx) {
            let start = scan;
            scan += 1;
            while scan < nodes.len() && nodes[scan].parent().is_some_and(|p| p >= start) {
                scan += 1;
            }
            direct.push((start, scan));
        } else {
            scan += 1;
        }
    }
    if direct.is_empty() {
        return;
    }

    let mut placed: Vec<Option<[f32; 4]>> = vec![None; direct.len()];
    for pw in &pl.line_widgets {
        if let Some(slot) = placed.get_mut(pw.child as usize) {
            *slot = Some([x0, oy + pw.y / scale, content_w, pw.height / scale]);
        }
    }

    for (&(child_idx, _), rect) in direct.iter().zip(&placed) {
        let Some([_, _, w, h]) = *rect else { continue };
        let room = Size {
            width: AvailableSpace::Definite(w.max(0.0)),
            height: AvailableSpace::Definite(h.max(0.0)),
        };
        let child_taffy = nodes[child_idx].taffy;
        if let Some(released) = released.as_deref_mut() {
            super::text_layout::compute_layout_with_trailing_live(taffy, child_taffy, room, false, nodes, tables, text, scale, &[], released);
        } else {
            super::text_layout::compute_layout_mut(taffy, child_taffy, room, nodes, tables, text, scale);
        }
    }

    for (&(child_idx, sub_end), rect) in direct.iter().zip(&placed) {
        if let Some([cx, cy, cw, ch]) = *rect {
            let mut l = taffy.box_layout(nodes[child_idx].taffy);
            if nodes[child_idx].flow() == Flow::Rtl {
                l.inset.swap(0, 2);
            }
            let w = if l.w > 0.0 || cw == 0.0 { l.w } else { cw };
            let h = if l.h > 0.0 || ch == 0.0 { l.h } else { ch };
            let tx = parent_target[0] + cx;
            let ty = parent_target[1] + cy;
            nodes[child_idx].local = MRect::new(cx, cy, w, h);
            nodes[child_idx].target = [tx, ty, tx + w, ty + h];
            tables.set_node_inset(&mut nodes[child_idx], l.inset);

            for d in child_idx + 1..sub_end {
                let mut dl = taffy.box_layout(nodes[d].taffy);
                if let Some(p) = nodes[d].parent().filter(|&p| nodes[p].flow() == Flow::Rtl && nodes[d].pin() == Pin::Flowing) {
                    dl.x = nodes[p].local.w - dl.x - dl.w;
                }
                if nodes[d].flow() == Flow::Rtl {
                    dl.inset.swap(0, 2);
                }
                nodes[d].local = MRect::new(dl.x, dl.y, dl.w, dl.h);
                let (px, py) = nodes[d].parent().map_or((0.0, 0.0), |p| (nodes[p].target[0], nodes[p].target[1]));
                let dx = px + dl.x;
                let dy = py + dl.y;
                nodes[d].target = [dx, dy, dx + dl.w, dy + dl.h];
                tables.set_node_inset(&mut nodes[d], dl.inset);
            }
        } else {
            for n in &mut nodes[child_idx..sub_end] {
                n.local = MRect::ZERO;
                n.target = [0.0; 4];
                n.clear_inset();
            }
        }
    }
}

/// Re-places every inline child of live-updated text node `parent_idx`, refreshes nested text
/// inside placed children, lands each child subtree's updated frame in `scene`, and bumps their
/// paint epochs so `PaintKeep` repaints moved or newly shown/hidden inline children on this frame.
pub(in crate::runtime) fn place_inline_children_live(
    taffy: &mut LayoutEngine,
    text: &mut TextSystem,
    nodes: &mut [Node],
    tables: &mut types::NodeTables,
    scene: &mut Scene,
    parent_idx: usize,
    scale: f32,
) {
    place_inline_children(taffy, text, nodes, tables, parent_idx, scale);
    let mut sub_end = parent_idx + 1;
    while sub_end < nodes.len() && nodes[sub_end].parent().is_some_and(|p| p >= parent_idx) {
        sub_end += 1;
    }
    for d in parent_idx + 1..sub_end {
        if nodes[d].text().is_some() && (nodes[d].local.w > 0.0 || nodes[d].local.h > 0.0) {
            let ins = tables.node_inset(&nodes[d]);
            let w = (taffy.box_layout(nodes[d].taffy).w - ins[0] - ins[2]).max(0.0);
            super::relayout::lay_out_text(text, &mut nodes[d], tables, w, scale);
            if nodes[d].text().is_some_and(|t| !t.cold.inline_boxes.is_empty()) {
                place_inline_children(taffy, text, nodes, tables, d, scale);
            }
        }
        if scene.contains(nodes[d].id) {
            scene.land_frame(nodes[d].id, nodes[d].local);
        }
        nodes[d].epoch = crate::runtime::paint_keep::next_epoch();
    }
}
