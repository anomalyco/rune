//! Measures auto-height [`El::line_widget_auto`](crate::El::line_widget_auto) children at their
//! enclosing text field's resolved content width so paragraph gaps, caret/selection geometry,
//! hit-testing, and scroll bounds all settle on the same frame.

use std::cell::RefCell;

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

fn subtree_has_auto_line_widgets(nodes: &[Node], topo: &[types::SlotTopo], root: usize) -> bool {
    let mut cur = Some(root);
    while let Some(i) = cur {
        if nodes[i].text_spec().is_some_and(has_auto_line_widgets) {
            return true;
        }
        cur = super::next_present_in_subtree(nodes, topo, root, i, true);
    }
    false
}

#[allow(clippy::too_many_arguments)]
fn compute_child_layout(
    taffy: &mut LayoutEngine,
    child_taffy: SlotId,
    room: Size<AvailableSpace>,
    nodes: &mut [Node],
    topo: &[types::SlotTopo],
    child_idx: usize,
    tables: &types::NodeTables,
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
            topo,
            &[],
            Some(child_idx),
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
    topo: &[types::SlotTopo],
    root_slot: Option<usize>,
    tables: &types::NodeTables,
    text: &mut TextSystem,
    scale: f32,
    trailing_sizes: &[(usize, [f32; 2])],
    departing_glides: Option<&mut crate::runtime::motion::tracks::DepartingGlides>,
) -> bool {
    measure_auto_line_widgets_in_subtree(
        taffy,
        nodes,
        topo,
        root_slot,
        tables,
        text,
        scale,
        trailing_sizes,
        None,
        departing_glides,
    )
}

/// Like [`measure_auto_line_widgets_mut`], recording released text layouts on re-measured leaves
/// for in-place `live_size` and `live_text_reflow` passes.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn measure_auto_line_widgets_recording(
    taffy: &mut LayoutEngine,
    nodes: &mut [Node],
    topo: &[types::SlotTopo],
    root_slot: Option<usize>,
    tables: &types::NodeTables,
    overrides: &HashMap<NodeId, MRect>,
    text: &mut TextSystem,
    scale: f32,
    trailing_sizes: &[(usize, [f32; 2])],
    released: &mut text_layout::ReleasedTextMap,
) -> bool {
    measure_auto_line_widgets_in_subtree(
        taffy,
        nodes,
        topo,
        root_slot,
        tables,
        text,
        scale,
        trailing_sizes,
        Some((released, overrides)),
        None,
    )
}

/// Reconciles any nested auto-height line widgets inside a detached child subtree rooted at
/// `child_idx` immediately after `child_idx` has been laid out in `room`, re-solving
/// `child_idx` in `room` up to 3 iterations until all nested gaps converge.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn reconcile_detached_auto_widgets(
    taffy: &mut LayoutEngine,
    nodes: &mut [Node],
    topo: &[types::SlotTopo],
    tables: &types::NodeTables,
    text: &mut TextSystem,
    scale: f32,
    trailing_sizes: &[(usize, [f32; 2])],
    mut released: Option<(&mut text_layout::ReleasedTextMap, &HashMap<NodeId, MRect>)>,
    mut departing_glides: Option<&mut crate::runtime::motion::tracks::DepartingGlides>,
    child_idx: usize,
    room: Size<AvailableSpace>,
) {
    if child_idx >= nodes.len()
        || child_idx >= topo.len()
        || nodes[child_idx].geom_flags.is_exiting()
        || !subtree_has_auto_line_widgets(nodes, topo, child_idx)
    {
        return;
    }
    let child_taffy = nodes[child_idx].taffy;
    for _ in 0..3 {
        if !measure_auto_line_widgets_in_subtree(
            taffy,
            nodes,
            topo,
            Some(child_idx),
            tables,
            text,
            scale,
            trailing_sizes,
            released.as_mut().map(|(r, o)| (&mut **r, *o)),
            departing_glides.as_deref_mut(),
        ) {
            break;
        }
        compute_child_layout(
            taffy,
            child_taffy,
            room,
            nodes,
            topo,
            child_idx,
            tables,
            text,
            scale,
            trailing_sizes,
            released.as_mut().map(|(r, o)| (&mut **r, *o)),
            departing_glides.as_deref_mut(),
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn measure_auto_line_widgets_in_subtree(
    taffy: &mut LayoutEngine,
    nodes: &mut [Node],
    topo: &[types::SlotTopo],
    root_slot: Option<usize>,
    tables: &types::NodeTables,
    text: &mut TextSystem,
    scale: f32,
    trailing_sizes: &[(usize, [f32; 2])],
    mut released: Option<(&mut text_layout::ReleasedTextMap, &HashMap<NodeId, MRect>)>,
    mut departing_glides: Option<&mut crate::runtime::motion::tracks::DepartingGlides>,
) -> bool {
    let Some(root) = root_slot.filter(|&r| {
        r < nodes.len() && r < topo.len() && !nodes[r].geom_flags.is_exiting()
    }) else {
        return false;
    };
    let mut scratch = take_line_widget_scratch();
    let LineWidgetScratch { parents, direct, auto_runs, updates } = &mut *scratch;
    let mut cur = Some(root);
    while let Some(i) = cur {
        let spec = nodes[i].text_spec();
        let is_auto_parent = spec.is_some_and(has_auto_line_widgets);
        if is_auto_parent {
            parents.push(i);
        }
        let is_detached_parent =
            is_auto_parent || spec.is_some_and(text_layout::needs_inline_placement);
        cur = super::next_present_in_subtree(nodes, topo, root, i, !is_detached_parent);
    }
    if parents.is_empty() {
        return false;
    }

    let mut any_dirty = false;

    for &parent_idx in parents.iter().rev() {
        let bl = taffy.box_layout(nodes[parent_idx].taffy);
        let content_w = (bl.w - bl.inset[0] - bl.inset[2]).max(0.0);
        super::collect_present_children(nodes, topo, parent_idx, direct);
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
            let measured_h = if let Some(&child_idx) = direct.get(child_ord) {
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
                    topo,
                    child_idx,
                    tables,
                    text,
                    scale,
                    trailing_sizes,
                    released.as_mut().map(|(r, o)| (&mut **r, *o)),
                    departing_glides.as_deref_mut(),
                );
                reconcile_detached_auto_widgets(
                    taffy,
                    nodes,
                    topo,
                    tables,
                    text,
                    scale,
                    trailing_sizes,
                    released.as_mut().map(|(r, o)| (&mut **r, *o)),
                    departing_glides.as_deref_mut(),
                    child_idx,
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
            std::iter::successors(
                (parent_idx != root).then(|| nodes[parent_idx].parent()).flatten(),
                |&p| (p != root).then(|| nodes[p].parent()).flatten(),
            )
            .map(|p| nodes[p].taffy),
        );
        any_dirty = true;
    }

    any_dirty
}

#[derive(Default)]
struct LineWidgetScratch {
    parents: Vec<usize>,
    direct: Vec<usize>,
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
