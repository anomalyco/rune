//! Measures auto-height [`El::line_widget`](crate::El::line_widget) children at their enclosing
//! text field's resolved content width so paragraph gaps, caret/selection geometry, hit-testing,
//! and scroll bounds all settle on the same frame.

use super::{AvailableSpace, LayoutEngine, Node, Size, TextSpec, TextSystem, types};
use crate::runtime::commit::text_layout;

/// Whether `spec` has at least one auto-height [`El::line_widget`](crate::El::line_widget).
#[inline]
pub(in crate::runtime) fn has_auto_line_widgets(spec: &TextSpec) -> bool {
    spec.cold.line_widgets.iter().any(|w| w.auto)
}

/// Collects direct child indices of `parent_idx` in ascending tree order.
fn collect_direct_children(nodes: &[Node], parent_idx: usize, out: &mut Vec<usize>) {
    out.clear();
    let mut scan = parent_idx + 1;
    while scan < nodes.len() && nodes[scan].parent().is_some_and(|p| p >= parent_idx) {
        if nodes[scan].parent() == Some(parent_idx) {
            let start = scan;
            out.push(start);
            scan += 1;
            while scan < nodes.len() && nodes[scan].parent().is_some_and(|p| p >= start) {
                scan += 1;
            }
        } else {
            scan += 1;
        }
    }
}

/// Measures every auto-height [`El::line_widget`](crate::El::line_widget) child at its enclosing
/// text field's resolved content width (`AvailableSpace::MaxContent` vertically), updates any
/// changed resolved heights on `TextSpec`, and marks modified text fields dirty in `taffy`.
///
/// Returns `true` when at least one auto-height widget's resolved height changed, signaling the
/// caller to re-run Taffy layout on the same frame.
#[allow(clippy::too_many_arguments)]
pub(in crate::runtime) fn measure_auto_line_widgets_mut(
    taffy: &mut LayoutEngine,
    nodes: &mut [Node],
    tables: &types::NodeTables,
    text: &mut TextSystem,
    scale: f32,
    trailing_sizes: &[(usize, [f32; 2])],
) -> bool {
    measure_auto_line_widgets_inner(taffy, nodes, tables, text, scale, trailing_sizes, None)
}

/// Like [`measure_auto_line_widgets_mut`], recording released text layouts on re-measured leaves
/// for in-place `live_size` and `live_text_reflow` passes.
#[allow(clippy::too_many_arguments)]
pub(in crate::runtime) fn measure_auto_line_widgets_recording(
    taffy: &mut LayoutEngine,
    nodes: &mut [Node],
    tables: &types::NodeTables,
    text: &mut TextSystem,
    scale: f32,
    trailing_sizes: &[(usize, [f32; 2])],
    released: &mut text_layout::ReleasedTextMap,
) -> bool {
    measure_auto_line_widgets_inner(taffy, nodes, tables, text, scale, trailing_sizes, Some(released))
}

#[allow(clippy::too_many_arguments)]
fn measure_auto_line_widgets_inner(
    taffy: &mut LayoutEngine,
    nodes: &mut [Node],
    tables: &types::NodeTables,
    text: &mut TextSystem,
    scale: f32,
    trailing_sizes: &[(usize, [f32; 2])],
    mut released: Option<&mut text_layout::ReleasedTextMap>,
) -> bool {
    let mut parents: Vec<usize> = Vec::new();
    for (i, n) in nodes.iter().enumerate() {
        if n.text_spec().is_some_and(has_auto_line_widgets) {
            parents.push(i);
        }
    }
    if parents.is_empty() {
        return false;
    }

    let mut any_dirty = false;
    let mut direct: Vec<usize> = Vec::new();
    let mut auto_runs: Vec<(usize, usize, f32)> = Vec::new();
    let mut updates: Vec<(usize, f32)> = Vec::new();

    // Walk post-order so nested auto-height line widgets resolve before their enclosing field.
    for &parent_idx in parents.iter().rev() {
        let bl = taffy.box_layout(nodes[parent_idx].taffy);
        let content_w = (bl.w - bl.inset[0] - bl.inset[2]).max(0.0);
        collect_direct_children(nodes, parent_idx, &mut direct);
        auto_runs.clear();
        if let Some(spec) = nodes[parent_idx].text_spec() {
            for (k, w) in spec.cold.line_widgets.iter().enumerate() {
                if w.auto {
                    auto_runs.push((k, w.child as usize, w.height));
                }
            }
        }
        updates.clear();
        for &(run_idx, child_ord, old_h) in &auto_runs {
            let measured_h = if let Some(&child_idx) = direct.get(child_ord) {
                let child_taffy = nodes[child_idx].taffy;
                let room = Size {
                    width: AvailableSpace::Definite(content_w),
                    height: AvailableSpace::MaxContent,
                };
                if let Some(released) = released.as_deref_mut() {
                    text_layout::compute_layout_with_trailing_live(
                        taffy,
                        child_taffy,
                        room,
                        false,
                        nodes,
                        tables,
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
                    );
                }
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
            for &(run_idx, new_h) in &updates {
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
                .map(|p| nodes[p].taffy),
        );
        any_dirty = true;
    }

    any_dirty
}
