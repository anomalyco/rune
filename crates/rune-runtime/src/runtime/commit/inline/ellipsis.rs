//! Measuring, trimming, and placing an [`El::ellipsis_el`](crate::El::ellipsis_el) child on the
//! last visible line of an end-elided text element.

use super::{
    AvailableSpace, Flow, HashMap, LayoutEngine, MRect, Node, NodeId, Size, TextFlow, TextLayout,
    TextSpec, TextSystem, types,
};
use crate::runtime::commit::text_layout::{self, elision};

/// Measures `child_idx` at its intrinsic width (clamped to `container_w` when wider) and, when
/// `parent_idx` holds an end-elided `TextLayout::Single`, trims the cut back so the last visible
/// line plus the child fit inside `container_w`. Returns `Some([cw, ch])` when the child should be
/// shown, or `None` when the parent text was not end-elided (so the child stays hidden).
#[allow(clippy::too_many_arguments)]
pub(super) fn measure_and_trim_ellipsis_el(
    taffy: &mut LayoutEngine,
    text: &mut TextSystem,
    nodes: &mut [Node],
    topo: &[types::SlotTopo],
    tables: &types::NodeTables,
    overrides: &HashMap<NodeId, MRect>,
    parent_idx: usize,
    child_idx: usize,
    container_w: f32,
    scale: f32,
    mut released: Option<&mut text_layout::ReleasedTextMap>,
    mut departing_glides: Option<&mut crate::runtime::motion::tracks::DepartingGlides>,
) -> Option<[f32; 2]> {
    let cur_elision = nodes[parent_idx].elided?;
    if nodes[parent_idx].text_spec()?.elide() != crate::el::Elide::End {
        return None;
    }
    let child_taffy = nodes[child_idx].taffy;
    let room = Size {
        width: AvailableSpace::MaxContent,
        height: AvailableSpace::MaxContent,
    };
    if let Some(released) = released.as_deref_mut() {
        text_layout::compute_layout_with_trailing_live(
            taffy, child_taffy, room, false, nodes, tables, overrides, topo, &[], Some(child_idx),
            text, scale, &[], released,
        );
    } else {
        text_layout::compute_layout_mut(
            taffy, child_taffy, room, nodes, tables, text, scale, departing_glides.as_deref_mut(),
        );
    }
    let mut l = taffy.box_layout(child_taffy);
    if l.w > container_w + 0.5 && container_w > 0.0 {
        let clamped_room = Size {
            width: AvailableSpace::Definite(container_w),
            height: AvailableSpace::MaxContent,
        };
        if let Some(released) = released.as_deref_mut() {
            text_layout::compute_layout_with_trailing_live(
                taffy, child_taffy, clamped_room, false, nodes, tables, overrides, topo, &[],
                Some(child_idx), text, scale, &[], released,
            );
        } else {
            text_layout::compute_layout_mut(
                taffy, child_taffy, clamped_room, nodes, tables, text, scale,
                departing_glides.as_deref_mut(),
            );
        }
        l = taffy.box_layout(child_taffy);
    }
    let cw = l.w.max(0.0);
    let ch = l.h.max(0.0);

    let trimmed = {
        let n = &nodes[parent_idx];
        let spec = n.text_spec()?;
        match n.text_layout()? {
            TextLayout::Single(cur_layout) => {
                let content = spec.display_str(n.input.as_deref());
                elision::fitting::trim_end_for_reserve(
                    text, spec, content, scale, container_w * scale, cw * scale,
                    cur_layout, cur_elision,
                )
            }
            _ => None,
        }
    };
    if let Some((new_layout, new_elision)) = trimmed {
        let n = &mut nodes[parent_idx];
        n.set_text_layout(Some(TextLayout::Single(new_layout)));
        n.set_elided(Some(new_elision));
        n.set_text_epoch(text.text_epoch());
        n.epoch = crate::runtime::paint::state::next_epoch();
    }
    Some([cw, ch])
}

/// Parent-local `[x, y, w, h]` (in logical points) placing the `ellipsis_el` child immediately
/// after the cut text on the last visible line.
#[allow(clippy::too_many_arguments)]
pub(super) fn ellipsis_el_rect(
    flow: TextFlow<'_>,
    spec: &TextSpec,
    node_flow: Flow,
    x0: f32,
    x1: f32,
    ox: f32,
    oy: f32,
    cw: f32,
    ch: f32,
    scale: f32,
) -> [f32; 4] {
    let container_w = (x1 - x0).max(0.0);
    let keep_trailing_ws = elision::spec_ellipsis_str(spec).ends_with(char::is_whitespace);
    let max_lines = if spec.truncate { 1 } else { spec.max_lines as usize };
    let (line_top, line_bot, line_w, line_count, rtl) = match flow {
        TextFlow::Single(layout) => {
            let shown = if max_lines > 0 { layout.len().min(max_lines) } else { layout.len() };
            let rtl = layout.is_rtl() || node_flow == Flow::Rtl;
            match shown.checked_sub(1).and_then(|idx| layout.get(idx)) {
                Some(line) => {
                    let m = line.metrics();
                    let adv = if keep_trailing_ws {
                        m.advance
                    } else {
                        (m.advance - m.hanging_advance).max(0.0)
                    };
                    let w = (m.inline_min_coord + m.indent + adv).max(0.0) / scale;
                    (m.block_min_coord / scale, m.block_max_coord / scale, w, shown, rtl)
                }
                None => (0.0, ch, 0.0, 0, rtl),
            }
        }
        TextFlow::Custom(custom) => {
            let shown = if max_lines > 0 {
                custom.measured.lines.len().min(max_lines)
            } else {
                custom.measured.lines.len()
            };
            let rtl = node_flow == Flow::Rtl;
            match shown.checked_sub(1).and_then(|idx| custom.measured.lines.get(idx)) {
                Some(line) => {
                    let top = if line.top.is_finite() { line.top } else { 0.0 };
                    let h = if line.height.is_finite() { line.height.max(0.0) } else { 0.0 };
                    let w = if line.advance.is_finite() { line.advance.max(0.0) } else { 0.0 };
                    (top, top + h, w, shown, rtl)
                }
                None => (0.0, ch, 0.0, 0, rtl),
            }
        }
        _ => (0.0, ch, 0.0, 0, node_flow == Flow::Rtl),
    };

    // When trimming cleared the entire final line (e.g. `child` nearly spans the full width) and
    // it cannot sit beside the preceding line, place it at the start of the now-empty final line.
    if max_lines > 1 && line_count > 0 && line_count < max_lines && line_w + cw > container_w + 0.5 {
        let cx = if rtl { (x1 - cw).max(x0) } else { x0 };
        return [cx, oy + line_bot, cw, ch];
    }
    let line_h = (line_bot - line_top).max(0.0);
    let cy = oy + line_top + ((line_h - ch) * 0.5).max(0.0);
    let cx = if rtl {
        (x1 - line_w - cw).max(x0)
    } else {
        (ox + line_w).min((x1 - cw).max(x0))
    };
    [cx, cy, cw, ch]
}
