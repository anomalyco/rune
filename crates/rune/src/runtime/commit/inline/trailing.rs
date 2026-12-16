//! Measure trailing children and decide whether each fits on its text's last visible line.
use crate::text::BrokenParagraph;
use super::{AvailableSpace, Flow, LayoutEngine, Node, Size, TextFlow, TextSpec, TextSystem, TrailingPlacement, types};
use crate::runtime::commit::text_layout::{self, clamped_height};

fn last_line_is_rtl(layout: &BrokenParagraph, line: &crate::text::LineView<'_>, content: Option<&str>) -> bool {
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

fn engine_last_line_metrics(
    layout: &BrokenParagraph,
    spec: &TextSpec,
    node_flow: Flow,
    content: Option<&str>,
    scale: f32,
) -> (f32, f32, f32, f32, bool) {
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
    (text_h, last_line_top, last_line_bottom, last_line_w, last_line_rtl)
}

fn custom_last_line_metrics(
    custom: &crate::text::CustomTextLayout,
    spec: &TextSpec,
    node_flow: Flow,
    content: Option<&str>,
    scale: f32,
) -> (f32, f32, f32, f32, bool) {
    let text_h = custom.clamped_height(
        spec.max_lines as usize,
        spec.style,
        scale,
        spec.exact_lines,
        spec.cold.line_height_mode,
    ) / scale;
    let shown_lines = if spec.max_lines > 0 {
        custom.measured.lines.len().min(spec.max_lines as usize)
    } else {
        custom.measured.lines.len()
    };
    let last_line = shown_lines.checked_sub(1).and_then(|idx| custom.measured.lines.get(idx));
    let (last_line_top, last_line_bottom, last_line_w, last_line_rtl) = match last_line {
        Some(line) => {
            let top = if line.top.is_finite() { line.top } else { 0.0 };
            let h = if line.height.is_finite() { line.height.max(0.0) } else { 0.0 };
            let bot = top + h;
            let ink_w = if line.advance.is_finite() { line.advance.max(0.0) } else { 0.0 };
            let rtl = node_flow == Flow::Rtl
                || content
                    .and_then(|text| text.get(line.bytes.clone()))
                    .is_some_and(|slice| crate::Direction::of(slice) == Some(crate::Direction::Rtl));
            (top, bot, ink_w, rtl)
        }
        None => (0.0, text_h, 0.0, node_flow == Flow::Rtl),
    };
    (text_h, last_line_top, last_line_bottom, last_line_w, last_line_rtl)
}

/// Computes whether a trailing child of size `(child_w, child_h)` fits on the last visible line
/// of `flow` with at least `gap` points between them, and its exact coordinates and resulting
/// container dimensions in logical points.
#[allow(clippy::too_many_arguments)]
pub(in crate::runtime) fn trailing_layout(
    flow: TextFlow<'_>,
    spec: &TextSpec,
    node_flow: Flow,
    content: Option<&str>,
    gap: f32,
    child_w: f32,
    child_h: f32,
    container_w: Option<f32>,
    scale: f32,
) -> TrailingPlacement {
    let (text_h, last_line_top, last_line_bottom, last_line_w, last_line_rtl) = match flow {
        TextFlow::Single(layout) => engine_last_line_metrics(layout, spec, node_flow, content, scale),
        TextFlow::Columns(cols) => engine_last_line_metrics(&cols.layout, spec, node_flow, content, scale),
        TextFlow::Custom(custom) => custom_last_line_metrics(custom, spec, node_flow, content, scale),
        TextFlow::Paragraphs(_) => {
            let text_h = text_layout::text_height(spec, flow, scale) / scale;
            (text_h, 0.0, text_h, 0.0, flow.flow() == Flow::Rtl || node_flow == Flow::Rtl)
        }
    };

    let slack = text_layout::FIT_SLACK / scale + 1e-3;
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
    if nodes.is_empty() {
        return sizes;
    }
    for (i, n) in nodes.iter().enumerate() {
        if n.text_spec().is_some_and(|t| {
            t.cold
                .get()
                .and_then(|c| c.rare.get())
                .is_some_and(|r| r.trailing_last_line.is_some())
        }) {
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
            text_layout::compute_layout_with_trailing(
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
    departing_glides: Option<&mut crate::runtime::motion::tracks::DepartingGlides>,
) -> Vec<(usize, [f32; 2])> {
    measure_trailing_children_mut_inner(taffy, nodes, tables, text, scale, None, departing_glides)
}

/// Like [`measure_trailing_children_mut`], recording released leaves for in-place `live_size`.
pub(in crate::runtime) fn measure_trailing_children_recording(
    taffy: &mut LayoutEngine,
    nodes: &mut [Node],
    tables: &types::NodeTables,
    text: &mut TextSystem,
    scale: f32,
    released: &mut text_layout::ReleasedTextMap,
) -> Vec<(usize, [f32; 2])> {
    measure_trailing_children_mut_inner(taffy, nodes, tables, text, scale, Some(released), None)
}

fn measure_trailing_children_mut_inner(
    taffy: &mut LayoutEngine,
    nodes: &mut [Node],
    tables: &types::NodeTables,
    text: &mut TextSystem,
    scale: f32,
    mut released: Option<&mut text_layout::ReleasedTextMap>,
    mut departing_glides: Option<&mut crate::runtime::motion::tracks::DepartingGlides>,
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
                text_layout::compute_layout_with_trailing_live(taffy, child_taffy, room, false, nodes, tables, text, scale, &sizes[k + 1..], released);
            } else {
                text_layout::compute_layout_with_trailing_mut(taffy, child_taffy, room, nodes, tables, text, scale, &sizes[k + 1..], departing_glides.as_deref_mut());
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
