//! Measures auto-height [`El::line_widget_auto`](crate::El::line_widget_auto) children at their
//! enclosing text field's resolved content width so paragraph gaps, caret/selection geometry,
//! hit-testing, and scroll bounds all settle on the same frame.

use std::cell::RefCell;
use std::ops::Range;

use crate::runtime::commit::measure::scratch::{
    ScratchBuf, ScratchGuard, ScratchSlot, rest_slot, take_slot, trim_slot, vec_cap_bytes,
};
use crate::runtime::rest::shrink_clear;

use super::{AvailableSpace, HashMap, LayoutEngine, MRect, Node, NodeId, Size, SlotId, TextSpec, TextSystem, types};
use crate::runtime::commit::text_layout;

/// Whether `spec` has at least one auto-height line widget.
#[inline]
#[doc(hidden)] pub fn has_auto_line_widgets(spec: &TextSpec) -> bool {
    spec.cold
        .get()
        .and_then(|c| c.rare.get())
        .is_some_and(|r| r.line_widgets.iter().any(|w| w.auto))
}

/// Whether `idx` sits inside a detached inline/trailing/line-widget child subtree rooted at or
/// after `range_start`.
fn has_detached_ancestor(nodes: &[Node], idx: usize, range_start: usize) -> bool {
    let mut cur = nodes[idx].parent();
    while let Some(p) = cur {
        if p < range_start {
            break;
        }
        if nodes[p]
            .text_spec()
            .is_some_and(text_layout::needs_inline_placement)
        {
            return true;
        }
        cur = nodes[p].parent();
    }
    false
}

/// Collects direct child `(start, end)` subtree ranges of `parent_idx` in ascending tree order.
fn collect_direct_children(nodes: &[Node], parent_idx: usize, out: &mut Vec<(usize, usize)>) {
    out.clear();
    let mut scan = parent_idx + 1;
    while scan < nodes.len() && nodes[scan].parent().is_some_and(|p| p >= parent_idx) {
        if nodes[scan].parent() == Some(parent_idx) {
            let start = scan;
            scan += 1;
            while scan < nodes.len() && nodes[scan].parent().is_some_and(|p| p >= start) {
                scan += 1;
            }
            out.push((start, scan));
        } else {
            scan += 1;
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn compute_child_layout(
    taffy: &mut LayoutEngine,
    child_taffy: SlotId,
    room: Size<AvailableSpace>,
    nodes: &mut [Node],
    tables: &types::NodeTables,
    range: Range<usize>,
    text: &mut TextSystem,
    scale: f32,
    trailing_sizes: &[(usize, [f32; 2])],
    released: Option<(&mut text_layout::ReleasedTextMap, &HashMap<NodeId, MRect>)>,
    departing_glides: Option<&mut crate::runtime::motion::tracks::DepartingGlides>,
) {
    if let Some((released, overrides)) = released {
        text_layout::compute_layout_with_trailing_live(
            taffy,
            child_taffy,
            room,
            false,
            nodes,
            tables,
            overrides,
            range,
            text,
            scale,
            trailing_sizes,
            released,
        );
    } else {
        text_layout::compute_layout_with_trailing_mut(
            taffy,
            child_taffy,
            room,
            nodes,
            tables,
            text,
            scale,
            trailing_sizes,
            departing_glides,
        );
    }
}

/// Measures every top-level auto-height line widget child at its enclosing text field's resolved
/// content width (`AvailableSpace::MaxContent` vertically), updates any changed resolved heights
/// on `TextSpec`, and marks modified text fields dirty in `taffy`.
///
/// Returns `true` when at least one auto-height widget's resolved height changed, signaling the
/// caller to re-run Taffy layout on the same frame.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn measure_auto_line_widgets_mut(
    taffy: &mut LayoutEngine,
    nodes: &mut [Node],
    tables: &types::NodeTables,
    text: &mut TextSystem,
    scale: f32,
    trailing_sizes: &[(usize, [f32; 2])],
    departing_glides: Option<&mut crate::runtime::motion::tracks::DepartingGlides>,
) -> bool {
    let len = nodes.len();
    measure_auto_line_widgets_in_range(taffy, nodes, tables, text, scale, trailing_sizes, None, departing_glides, 0..len)
}

/// Like [`measure_auto_line_widgets_mut`], recording released text layouts on re-measured leaves
/// for in-place `live_size` and `live_text_reflow` passes.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn measure_auto_line_widgets_recording(
    taffy: &mut LayoutEngine,
    nodes: &mut [Node],
    tables: &types::NodeTables,
    overrides: &HashMap<NodeId, MRect>,
    text: &mut TextSystem,
    scale: f32,
    trailing_sizes: &[(usize, [f32; 2])],
    released: &mut text_layout::ReleasedTextMap,
) -> bool {
    let len = nodes.len();
    measure_auto_line_widgets_in_range(
        taffy,
        nodes,
        tables,
        text,
        scale,
        trailing_sizes,
        Some((released, overrides)),
        None,
        0..len,
    )
}

/// Reconciles any nested auto-height line widgets inside a detached child subtree
/// `child_idx..sub_end` immediately after `child_idx` has been laid out in `room`, re-solving
/// `child_idx` in `room` up to 3 iterations until all nested gaps converge.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn reconcile_detached_auto_widgets(
    taffy: &mut LayoutEngine,
    nodes: &mut [Node],
    tables: &types::NodeTables,
    text: &mut TextSystem,
    scale: f32,
    trailing_sizes: &[(usize, [f32; 2])],
    mut released: Option<(&mut text_layout::ReleasedTextMap, &HashMap<NodeId, MRect>)>,
    mut departing_glides: Option<&mut crate::runtime::motion::tracks::DepartingGlides>,
    child_idx: usize,
    sub_end: usize,
    room: Size<AvailableSpace>,
) {
    let range = child_idx..sub_end;
    if !nodes[range.clone()]
        .iter()
        .any(|n| n.text_spec().is_some_and(has_auto_line_widgets))
    {
        return;
    }
    let child_taffy = nodes[child_idx].taffy;
    for _ in 0..3 {
        if !measure_auto_line_widgets_in_range(
            taffy,
            nodes,
            tables,
            text,
            scale,
            trailing_sizes,
            released.as_mut().map(|(r, o)| (&mut **r, *o)),
            departing_glides.as_deref_mut(),
            range.clone(),
        ) {
            break;
        }
        compute_child_layout(
            taffy,
            child_taffy,
            room,
            nodes,
            tables,
            range.clone(),
            text,
            scale,
            trailing_sizes,
            released.as_mut().map(|(r, o)| (&mut **r, *o)),
            departing_glides.as_deref_mut(),
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn measure_auto_line_widgets_in_range(
    taffy: &mut LayoutEngine,
    nodes: &mut [Node],
    tables: &types::NodeTables,
    text: &mut TextSystem,
    scale: f32,
    trailing_sizes: &[(usize, [f32; 2])],
    mut released: Option<(&mut text_layout::ReleasedTextMap, &HashMap<NodeId, MRect>)>,
    mut departing_glides: Option<&mut crate::runtime::motion::tracks::DepartingGlides>,
    range: Range<usize>,
) -> bool {
    if range.is_empty() {
        return false;
    }
    let mut scratch = take_line_widget_scratch();
    let LineWidgetScratch { parents, direct, auto_runs, updates } = &mut *scratch;
    for i in range.clone() {
        if nodes[i].text_spec().is_some_and(has_auto_line_widgets)
            && !has_detached_ancestor(nodes, i, range.start)
        {
            parents.push(i);
        }
    }
    if parents.is_empty() {
        return false;
    }

    let mut any_dirty = false;

    for &parent_idx in parents.iter().rev() {
        let bl = taffy.box_layout(nodes[parent_idx].taffy);
        let content_w = (bl.w - bl.inset[0] - bl.inset[2]).max(0.0);
        collect_direct_children(nodes, parent_idx, direct);
        auto_runs.clear();
        if let Some(spec) = nodes[parent_idx].text_spec() {
            for (k, w) in spec.cold.line_widgets.iter().enumerate() {
                if w.auto {
                    auto_runs.push((k, w.child as usize, w.height));
                }
            }
        }
        updates.clear();
        for &(run_idx, child_ord, old_h) in auto_runs.iter() {
            let measured_h = if let Some(&(child_idx, sub_end)) = direct.get(child_ord) {
                let child_taffy = nodes[child_idx].taffy;
                let room = Size {
                    width: AvailableSpace::Definite(content_w),
                    height: AvailableSpace::MaxContent,
                };
                compute_child_layout(
                    taffy,
                    child_taffy,
                    room,
                    nodes,
                    tables,
                    child_idx..sub_end,
                    text,
                    scale,
                    trailing_sizes,
                    released.as_mut().map(|(r, o)| (&mut **r, *o)),
                    departing_glides.as_deref_mut(),
                );
                reconcile_detached_auto_widgets(
                    taffy,
                    nodes,
                    tables,
                    text,
                    scale,
                    trailing_sizes,
                    released.as_mut().map(|(r, o)| (&mut **r, *o)),
                    departing_glides.as_deref_mut(),
                    child_idx,
                    sub_end,
                    room,
                );
                let raw_h = taffy.box_layout(child_taffy).h;
                if raw_h.is_finite() && raw_h > 0.0 { raw_h } else { 0.0 }
            } else {
                0.0
            };
            if (measured_h - old_h).abs() > 1e-4 {
                updates.push((run_idx, measured_h));
            }
        }
        if updates.is_empty() {
            continue;
        }
        if let Some(ex) = nodes[parent_idx].cold.extra_mut()
            && let Some(nt) = ex.text.as_mut()
        {
            let input = ex.cold.get().and_then(|c| c.rare.get()).and_then(|r| r.input.as_deref());
            for &(run_idx, new_h) in updates.iter() {
                if let Some(run) = nt.spec.cold.line_widgets.get_mut(run_idx) {
                    run.height = new_h;
                }
            }
            nt.spec.key_shape_with(input, scale);
            nt.layout = None;
        }
        let parent_taffy = nodes[parent_idx].taffy;
        taffy.mark_dirty_and_ancestors(
            parent_taffy,
            std::iter::successors(nodes[parent_idx].parent(), |&p| nodes[p].parent())
                .take_while(|&p| p >= range.start)
                .map(|p| nodes[p].taffy),
        );
        any_dirty = true;
    }

    any_dirty
}

#[derive(Default)]
struct LineWidgetScratch {
    parents: Vec<usize>,
    direct: Vec<(usize, usize)>,
    auto_runs: Vec<(usize, usize, f32)>,
    updates: Vec<(usize, f32)>,
}

impl ScratchBuf for LineWidgetScratch {
    #[inline]
    fn clear(&mut self) {
        self.parents.clear();
        self.direct.clear();
        self.auto_runs.clear();
        self.updates.clear();
    }
    fn cap(&mut self) {
        shrink_clear(&mut self.parents, 128);
        shrink_clear(&mut self.direct, 128);
        shrink_clear(&mut self.auto_runs, 128);
        shrink_clear(&mut self.updates, 128);
    }
    fn trim(&mut self) {
        shrink_clear(&mut self.parents, 16);
        shrink_clear(&mut self.direct, 16);
        shrink_clear(&mut self.auto_runs, 16);
        shrink_clear(&mut self.updates, 16);
    }
    #[inline]
    fn retained_bytes(&self) -> usize {
        vec_cap_bytes(&self.parents)
            .saturating_add(vec_cap_bytes(&self.direct))
            .saturating_add(vec_cap_bytes(&self.auto_runs))
            .saturating_add(vec_cap_bytes(&self.updates))
    }
}

rune_core::tls::thread_local! {
    static LINE_WIDGET_SCRATCH: RefCell<ScratchSlot<LineWidgetScratch>> =
        const { RefCell::new(ScratchSlot::new()) };
}

fn rest_line_widget_scratch() { rest_slot(&LINE_WIDGET_SCRATCH); }
fn trim_line_widget_scratch() { trim_slot(&LINE_WIDGET_SCRATCH); }

#[inline]
fn take_line_widget_scratch() -> ScratchGuard<LineWidgetScratch> {
    take_slot(&LINE_WIDGET_SCRATCH, rest_line_widget_scratch, trim_line_widget_scratch)
}
