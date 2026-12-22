//! Measure trailing children and decide whether each fits on its text's last visible line.
use crate::text::BrokenParagraph;
use super::{AvailableSpace, Flow, HashMap, LayoutEngine, MRect, Node, NodeId, Size, TextFlow, TextSpec, TextSystem, TrailingPlacement, types};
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

struct LastLineMetrics {
    text_h: f32,
    top: f32,
    bottom: f32,
    width: f32,
    rtl: bool,
    measured: bool,
}

fn line_end_px(m: crate::text::LineMetrics) -> f32 {
    let ink_w = (m.advance - m.hanging_advance).max(0.0);
    if ink_w > 0.0 {
        (m.inline_min_coord + m.indent + ink_w).max(0.0)
    } else {
        0.0
    }
}

fn engine_last_line_metrics(
    layout: &BrokenParagraph,
    spec: &TextSpec,
    node_flow: Flow,
    content: Option<&str>,
    scale: f32,
) -> LastLineMetrics {
    let text_h = clamped_height(layout, spec, scale) / scale;
    let shown_lines = if spec.max_lines > 0 {
        layout.len().min(spec.max_lines as usize)
    } else {
        layout.len()
    };
    let last_line = shown_lines.checked_sub(1).and_then(|idx| layout.get(idx));
    match last_line {
        Some(line) => {
            let m = line.metrics();
            let top = m.block_min_coord / scale;
            let bottom = m.block_max_coord / scale;
            let width = line_end_px(m) / scale;
            let rtl = last_line_is_rtl(layout, &line, content) || node_flow == Flow::Rtl;
            LastLineMetrics { text_h, top, bottom, width, rtl, measured: true }
        }
        None => LastLineMetrics {
            text_h,
            top: 0.0,
            bottom: text_h,
            width: 0.0,
            rtl: layout.is_rtl() || node_flow == Flow::Rtl,
            measured: true,
        },
    }
}

fn paragraphs_last_line_metrics(
    pl: &crate::text::ParagraphLayout,
    spec: &TextSpec,
    node_flow: Flow,
    content: Option<&str>,
    scale: f32,
) -> LastLineMetrics {
    let text_h = text_layout::text_height(spec, TextFlow::Paragraphs(pl), scale) / scale;
    let Some(last_idx) = pl.paragraphs.len().checked_sub(1) else {
        return LastLineMetrics {
            text_h,
            top: 0.0,
            bottom: text_h,
            width: 0.0,
            rtl: node_flow == Flow::Rtl,
            measured: true,
        };
    };
    let piece = pl.piece_of(last_idx);
    let p_top = piece.y / scale;
    let p_bot = (piece.y + piece.height) / scale;
    let base_rtl = piece.flow == Flow::Rtl || node_flow == Flow::Rtl;
    if piece.is_blank() {
        return LastLineMetrics { text_h, top: p_top, bottom: p_bot, width: 0.0, rtl: base_rtl, measured: true };
    }
    if !piece.shaped {
        return LastLineMetrics { text_h, top: p_top, bottom: p_bot, width: 0.0, rtl: base_rtl, measured: false };
    }
    let range = piece.line_range();
    let last_line = range
        .end
        .checked_sub(1)
        .filter(|&idx| idx >= range.start)
        .and_then(|idx| piece.layout.get(idx));
    match last_line {
        Some(line) => {
            let m = line.metrics();
            let top = (piece.y + m.block_min_coord) / scale;
            let bottom = (piece.y + m.block_max_coord) / scale;
            let end_px = line_end_px(m);
            let width = if end_px > 0.0 { (piece.x + end_px).max(0.0) / scale } else { 0.0 };
            let lr = line.text_range();
            let rtl = base_rtl
                || content
                    .and_then(|text| text.get(piece.content(lr.start)..piece.content(lr.end)))
                    .is_some_and(|slice| crate::Direction::of(slice) == Some(crate::Direction::Rtl))
                || last_line_is_rtl(piece.layout, &line, None);
            LastLineMetrics { text_h, top, bottom, width, rtl, measured: true }
        }
        None => LastLineMetrics { text_h, top: p_top, bottom: p_bot, width: 0.0, rtl: base_rtl, measured: true },
    }
}

fn custom_last_line_metrics(
    custom: &crate::text::CustomTextLayout,
    spec: &TextSpec,
    node_flow: Flow,
    content: Option<&str>,
    scale: f32,
) -> LastLineMetrics {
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
    match last_line {
        Some(line) => {
            let top = if line.top.is_finite() { line.top } else { 0.0 };
            let h = if line.height.is_finite() { line.height.max(0.0) } else { 0.0 };
            let bottom = top + h;
            let width = if line.advance.is_finite() { line.advance.max(0.0) } else { 0.0 };
            let rtl = node_flow == Flow::Rtl
                || content
                    .and_then(|text| text.get(line.bytes.clone()))
                    .is_some_and(|slice| crate::Direction::of(slice) == Some(crate::Direction::Rtl));
            LastLineMetrics { text_h, top, bottom, width, rtl, measured: true }
        }
        None => LastLineMetrics { text_h, top: 0.0, bottom: text_h, width: 0.0, rtl: node_flow == Flow::Rtl, measured: true },
    }
}

/// Computes whether a trailing child of size `(child_w, child_h)` fits on the last visible line
/// of `flow` with at least `gap` points between them, and its exact coordinates and resulting
/// container dimensions in logical points.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn trailing_layout(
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
    let LastLineMetrics {
        text_h,
        top: last_line_top,
        bottom: last_line_bottom,
        width: last_line_w,
        rtl: last_line_rtl,
        measured,
    } = match flow {
        TextFlow::Single(layout) => engine_last_line_metrics(layout, spec, node_flow, content, scale),
        TextFlow::Columns(cols) => engine_last_line_metrics(&cols.layout, spec, node_flow, content, scale),
        TextFlow::Custom(custom) => custom_last_line_metrics(custom, spec, node_flow, content, scale),
        TextFlow::Paragraphs(pl) => paragraphs_last_line_metrics(pl, spec, node_flow, content, scale),
    };

    let slack = text_layout::FIT_SLACK / scale + 1e-3;
    let need_for_start = if last_line_w > 0.0 { last_line_w + gap + child_w } else { child_w };
    let on_last_line = if !measured || last_line_rtl || spec.align == crate::el::Align::End {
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
#[doc(hidden)] pub fn trailing_size(sizes: &[(usize, [f32; 2])], idx: usize) -> Option<[f32; 2]> {
    if sizes.is_empty() {
        return None;
    }
    sizes.binary_search_by_key(&idx, |&(i, _)| i).ok().map(|k| sizes[k].1)
}

fn nth_direct_child(
    nodes: &[Node],
    topo: &[types::SlotTopo],
    parent_idx: usize,
    ord: usize,
) -> Option<usize> {
    let mut cur = 0usize;
    let mut c = topo.get(parent_idx)?.first_child;
    while c != types::TOPO_NONE {
        let ci = c as usize;
        if !nodes[ci].geom_flags.is_exiting() {
            if cur == ord {
                return Some(ci);
            }
            cur += 1;
        }
        c = topo[ci].next_sibling;
    }
    None
}

/// Collects every present node slot using `trailing_on_last_line` in tree pre-order
/// (zero-alloc when empty).
fn collect_trailing_parents(
    nodes: &[Node],
    topo: &[types::SlotTopo],
    root_slot: Option<usize>,
) -> Vec<usize> {
    let mut parents = Vec::new();
    let Some(root) = root_slot.filter(|&r| {
        r < nodes.len() && r < topo.len() && !nodes[r].geom_flags.is_exiting()
    }) else {
        return parents;
    };
    let mut cur = Some(root);
    while let Some(i) = cur {
        if nodes[i].text_spec().is_some_and(|t| {
            t.cold
                .get()
                .and_then(|c| c.rare.get())
                .is_some_and(|r| r.trailing_last_line.is_some())
        }) {
            parents.push(i);
        }
        cur = super::next_present_in_subtree(nodes, topo, root, i, true);
    }
    parents
}

/// Measures every [`El::trailing_on_last_line`](crate::El::trailing_on_last_line) child once at
/// its intrinsic size before the main Taffy pass so text leaves can decide fit and exact height on
/// frame 1 without a second text shaping pass. Returns `(parent_idx, [w, h])` sorted ascending
/// by `parent_idx` (empty with zero allocation when no text uses `trailing_on_last_line`).
#[doc(hidden)] pub fn measure_trailing_children(
    taffy: &mut LayoutEngine,
    nodes: &[Node],
    topo: &[types::SlotTopo],
    root_slot: Option<usize>,
    tables: &types::NodeTables,
    text: &mut TextSystem,
    scale: f32,
) -> Vec<(usize, [f32; 2])> {
    let parents = collect_trailing_parents(nodes, topo, root_slot);
    if parents.is_empty() {
        return Vec::new();
    }
    // Measure in reverse pre-order so nested trailing children are solved first, and insert each
    // result in ascending slot order so `trailing_size` can binary-search sparse slot indices.
    let mut sizes: Vec<(usize, [f32; 2])> = Vec::with_capacity(parents.len());
    for &parent_idx in parents.iter().rev() {
        let trailing = nodes[parent_idx].text_spec().unwrap().cold.trailing_last_line.unwrap();
        let sz = if let Some(child_idx) = nth_direct_child(nodes, topo, parent_idx, trailing.child as usize) {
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
                &sizes,
            );
            let l = taffy.box_layout(nodes[child_idx].taffy);
            [l.w.max(0.0), l.h.max(0.0)]
        } else {
            [0.0, 0.0]
        };
        let pos = sizes.partition_point(|&(i, _)| i < parent_idx);
        sizes.insert(pos, (parent_idx, sz));
    }
    sizes
}

/// Like [`measure_trailing_children`], releasing preserved text layouts on re-measured leaves.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn measure_trailing_children_mut(
    taffy: &mut LayoutEngine,
    nodes: &mut [Node],
    topo: &[types::SlotTopo],
    root_slot: Option<usize>,
    tables: &types::NodeTables,
    text: &mut TextSystem,
    scale: f32,
    departing_glides: Option<&mut crate::runtime::motion::tracks::DepartingGlides>,
) -> Vec<(usize, [f32; 2])> {
    measure_trailing_children_mut_inner(taffy, nodes, topo, root_slot, tables, text, scale, None, departing_glides)
}

/// Like [`measure_trailing_children_mut`], recording released leaves for in-place `live_size`.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn measure_trailing_children_recording(
    taffy: &mut LayoutEngine,
    nodes: &mut [Node],
    topo: &[types::SlotTopo],
    root_slot: Option<usize>,
    tables: &types::NodeTables,
    overrides: &HashMap<NodeId, MRect>,
    text: &mut TextSystem,
    scale: f32,
    released: &mut text_layout::ReleasedTextMap,
) -> Vec<(usize, [f32; 2])> {
    measure_trailing_children_mut_inner(taffy, nodes, topo, root_slot, tables, text, scale, Some((released, overrides)), None)
}

#[allow(clippy::too_many_arguments)]
fn measure_trailing_children_mut_inner(
    taffy: &mut LayoutEngine,
    nodes: &mut [Node],
    topo: &[types::SlotTopo],
    root_slot: Option<usize>,
    tables: &types::NodeTables,
    text: &mut TextSystem,
    scale: f32,
    mut released: Option<(&mut text_layout::ReleasedTextMap, &HashMap<NodeId, MRect>)>,
    mut departing_glides: Option<&mut crate::runtime::motion::tracks::DepartingGlides>,
) -> Vec<(usize, [f32; 2])> {
    let parents = collect_trailing_parents(nodes, topo, root_slot);
    if parents.is_empty() {
        return Vec::new();
    }
    let mut sizes: Vec<(usize, [f32; 2])> = Vec::with_capacity(parents.len());
    for &parent_idx in parents.iter().rev() {
        let trailing = nodes[parent_idx].text_spec().unwrap().cold.trailing_last_line.unwrap();
        let sz = if let Some(child_idx) = nth_direct_child(nodes, topo, parent_idx, trailing.child as usize) {
            let room = Size { width: AvailableSpace::MaxContent, height: AvailableSpace::MaxContent };
            let child_taffy = nodes[child_idx].taffy;
            if let Some((released, overrides)) = released.as_mut() {
                text_layout::compute_layout_with_trailing_live(taffy, child_taffy, room, false, nodes, tables, overrides, topo, &[], Some(child_idx), text, scale, &sizes, released);
            } else {
                text_layout::compute_layout_with_trailing_mut(taffy, child_taffy, room, nodes, tables, text, scale, &sizes, departing_glides.as_deref_mut());
            }
            let l = taffy.box_layout(child_taffy);
            [l.w.max(0.0), l.h.max(0.0)]
        } else {
            [0.0, 0.0]
        };
        let pos = sizes.partition_point(|&(i, _)| i < parent_idx);
        sizes.insert(pos, (parent_idx, sz));
    }
    sizes
}
