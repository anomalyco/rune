//! Laying out and placing child elements inside a text element's in-flow
//! [`InlineBox`](crate::InlineBox) slots and [`El::trailing_on_last_line`](crate::El::trailing_on_last_line)
//! slot right after `lay_out_text`, without turning the text node into a Taffy container.

use std::borrow::Cow;
use std::cell::RefCell;

use crate::runtime::commit::measure::scratch::{
    ScratchBuf, ScratchGuard, ScratchSlot, rest_slot, take_slot, trim_slot, vec_cap_bytes,
};
use crate::runtime::rest::shrink_clear;

use crate::text::PositionedItem;

use super::*;
use crate::el::{Flow, Pin};
use crate::text::{INLINE_BOX, InlineBoxRun, TextFlow};

mod ellipsis;
#[doc(hidden)] pub mod line_widgets;
#[doc(hidden)] pub mod trailing;
#[doc(hidden)] pub use line_widgets::{
    has_auto_line_widgets, measure_auto_line_widgets_mut, measure_auto_line_widgets_recording,
};
#[doc(hidden)] pub use trailing::{
    measure_trailing_children, measure_trailing_children_mut, measure_trailing_children_recording,
    trailing_layout, trailing_size,
};

/// Placement of a text element's [`El::trailing_on_last_line`](crate::El::trailing_on_last_line)
/// child, shared between Taffy leaf measurement and post-layout placement so frame 1 height and
/// coordinates always agree without a second text shaping pass.
#[derive(Clone, Copy, Debug)]
#[doc(hidden)] pub struct TrailingPlacement {
    /// Whether the trailing child fits on the text's last visible line.
    #[doc(hidden)] pub on_last_line: bool,
    /// Trailing child X relative to the text content box left edge (`x0`), in logical points.
    #[doc(hidden)] pub x: f32,
    /// Trailing child Y relative to the text layout top (`oy` when on last line, `y0` otherwise),
    /// in logical points.
    #[doc(hidden)] pub y: f32,
    /// Total content-box height (text + trailing child) in logical points.
    #[doc(hidden)] pub total_height: f32,
    /// Minimum content-box width required by this placement in logical points.
    #[doc(hidden)] pub min_width: f32,
}

/// Whether node `i` is an elided inline child of a text node (zeroed out by
/// [`place_inline_children`] when `truncate` or `max_lines` cut its box). Paint, hit testing,
/// AccessKit, and the web mirror skip the child and its entire subtree while hidden; widening
/// the text restores it on relayout.
#[inline]
#[doc(hidden)] pub fn is_elided_inline_child(nodes: &[Node], geom: types::NodeGeom<'_>, i: usize) -> bool {
    let n = &nodes[i];
    geom.target(nodes, i) == [0.0; 4]
        && n.parent().is_some_and(|p| {
            nodes[p]
                .text()
                .as_ref()
                .is_some_and(|t| !t.cold.inline_boxes.is_empty() || !t.cold.line_widgets.is_empty() || t.cold.ellipsis_el.is_some())
        })
}

/// `TreeState` counterpart of [`is_elided_inline_child`].
#[inline]
#[doc(hidden)] pub fn is_elided_inline_child_tree(tree: &types::TreeState, geom: types::NodeGeom<'_>, i: usize) -> bool {
    let n = tree.node(i);
    geom.target_of(n, geom.origin(i)) == [0.0; 4]
        && n.parent().is_some_and(|p| {
            tree.node(p)
                .text()
                .as_ref()
                .is_some_and(|t| !t.cold.inline_boxes.is_empty() || !t.cold.line_widgets.is_empty() || t.cold.ellipsis_el.is_some())
        })
}

/// Collects direct present (non-exiting) children of `parent_idx` in `SlotTopo` sibling order.
#[inline]
pub(super) fn collect_present_children(
    nodes: &[Node],
    topo: &[types::SlotTopo],
    parent_idx: usize,
    out: &mut Vec<usize>,
) {
    out.clear();
    let Some(t) = topo.get(parent_idx) else { return };
    let mut c = t.first_child;
    while c != types::TOPO_NONE {
        let ci = c as usize;
        if !nodes[ci].geom_flags.is_exiting() {
            out.push(ci);
        }
        c = topo[ci].next_sibling;
    }
}

/// Returns the next present (non-exiting) slot after `cur` in stackless pre-order DFS strictly
/// within `root`'s subtree, or `None` once the subtree finishes. Passing `descend = false` skips
/// `cur`'s descendants. Because `SlotTopo` only links live slots, callers do not need `alive`.
#[inline]
pub(super) fn next_present_in_subtree(
    nodes: &[Node],
    topo: &[types::SlotTopo],
    root: usize,
    cur: usize,
    descend: bool,
) -> Option<usize> {
    if descend {
        let mut c = topo[cur].first_child;
        while c != types::TOPO_NONE {
            let ci = c as usize;
            if !nodes[ci].geom_flags.is_exiting() {
                return Some(ci);
            }
            c = topo[ci].next_sibling;
        }
    }
    let mut up = cur;
    while up != root {
        let mut s = topo[up].next_sibling;
        while s != types::TOPO_NONE {
            let si = s as usize;
            if !nodes[si].geom_flags.is_exiting() {
                return Some(si);
            }
            s = topo[si].next_sibling;
        }
        up = nodes[up].parent()?;
    }
    None
}

/// Lays out and places every inline child and trailing-on-last-line child of text node
/// `parent_idx` using its laid-out Parley coordinates, and zeroes any inline child whose box was
/// elided by `truncate` or `max_lines`.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn place_inline_children(
    taffy: &mut LayoutEngine,
    text: &mut TextSystem,
    nodes: &mut [Node],
    topo: &[types::SlotTopo],
    tables: &types::NodeTables,
    overrides: &mut HashMap<NodeId, MRect>,
    origins: &mut [[f32; 2]],
    parent_idx: usize,
    scale: f32,
) {
    place_inline_children_inner(taffy, text, nodes, topo, tables, overrides, origins, parent_idx, scale, None, None);
}

/// Like [`place_inline_children`], lazily recording departing `WrapGlide` layouts on re-measured
/// detached inline/trailing/line-widget descendants during commit layout.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn place_inline_children_with_glides(
    taffy: &mut LayoutEngine,
    text: &mut TextSystem,
    nodes: &mut [Node],
    topo: &[types::SlotTopo],
    tables: &types::NodeTables,
    overrides: &mut HashMap<NodeId, MRect>,
    origins: &mut [[f32; 2]],
    parent_idx: usize,
    scale: f32,
    departing_glides: &mut crate::runtime::motion::tracks::DepartingGlides,
) {
    place_inline_children_inner(taffy, text, nodes, topo, tables, overrides, origins, parent_idx, scale, None, Some(departing_glides));
}

/// Like [`place_inline_children`], preserving prior layout identity on released child leaves
/// during in-place `live_size` and `live_text_reflow` passes.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn place_inline_children_recording(
    taffy: &mut LayoutEngine,
    text: &mut TextSystem,
    nodes: &mut [Node],
    topo: &[types::SlotTopo],
    tables: &types::NodeTables,
    overrides: &mut HashMap<NodeId, MRect>,
    origins: &mut [[f32; 2]],
    parent_idx: usize,
    scale: f32,
    released: &mut super::text_layout::ReleasedTextMap,
) {
    place_inline_children_inner(taffy, text, nodes, topo, tables, overrides, origins, parent_idx, scale, Some(released), None);
}

#[allow(clippy::too_many_arguments)]
fn place_inline_children_inner(
    taffy: &mut LayoutEngine,
    text: &mut TextSystem,
    nodes: &mut [Node],
    topo: &[types::SlotTopo],
    tables: &types::NodeTables,
    overrides: &mut HashMap<NodeId, MRect>,
    origins: &mut [[f32; 2]],
    parent_idx: usize,
    scale: f32,
    mut released: Option<&mut super::text_layout::ReleasedTextMap>,
    mut departing_glides: Option<&mut crate::runtime::motion::tracks::DepartingGlides>,
) {
    let (has_inline, trailing, ellipsis_ord, has_widgets) = {
        let Some(spec) = nodes[parent_idx].text_spec() else { return };
        (
            !spec.cold.inline_boxes.is_empty(),
            spec.cold.trailing_last_line,
            spec.cold.ellipsis_el.map(|c| c as usize),
            !spec.cold.line_widgets.is_empty(),
        )
    };
    if !has_inline && trailing.is_none() && ellipsis_ord.is_none() && !has_widgets {
        return;
    }
    if has_widgets {
        place_line_widgets(taffy, text, nodes, topo, tables, overrides, origins, parent_idx, scale, released, departing_glides);
        return;
    }
    if nodes[parent_idx].text_layout().is_none() {
        return;
    }
    let (x0, x1, y0, y1) = {
        let pgeom = types::NodeGeom::with_overrides(taffy, overrides);
        let pins = pgeom.inset(&nodes[parent_idx]);
        let (pw_p, ph_p) = pgeom.size(&nodes[parent_idx]);
        (pins[0], (pw_p - pins[2]).max(pins[0]), pins[1], (ph_p - pins[3]).max(pins[1]))
    };

    // Collect direct present children of `parent_idx` in `SlotTopo` sibling order.
    let mut scratch = take_inline_scratch();
    let InlineScratch { direct, placed, .. } = &mut *scratch;
    collect_present_children(nodes, topo, parent_idx, direct);
    if direct.is_empty() {
        return;
    }

    // Measure `El::ellipsis_el` and trim the parent's end-elided layout before reading `laid` so
    // any inline boxes and the ellipsis element itself are placed against the final cut.
    let ellipsis_size = ellipsis_ord
        .and_then(|ord| direct.get(ord).copied())
        .and_then(|child_idx| {
            ellipsis::measure_and_trim_ellipsis_el(
                taffy, text, nodes, topo, tables, overrides, parent_idx, child_idx,
                (x1 - x0).max(0.0), scale, released.as_deref_mut(), departing_glides.as_deref_mut(),
            )
        });

    let Some(spec) = nodes[parent_idx].text_spec() else { return };
    let Some(laid) = nodes[parent_idx].text_layout().cloned() else {
        return;
    };
    let flow = laid.view();
    if matches!(flow, TextFlow::Paragraphs(_)) && trailing.is_none() && ellipsis_ord.is_none() {
        return;
    }
    let ox = text_x_flow(spec, x0, x1, text_width(flow.full_width()) / scale, flow, 1.0 / scale);
    let oy = text_y(spec, y0, y1, text_height(spec, flow, scale) / scale);
    let parent_target = origins[parent_idx];

    let runs: Cow<'_, [InlineBoxRun]> = if has_inline {
        match nodes[parent_idx].elided {
            None => Cow::Borrowed(&spec.cold.inline_boxes),
            Some(elision) => Cow::Owned(elision.inline_boxes(&spec.cold.inline_boxes, spec.display_str(nodes[parent_idx].input.as_deref()).len())),
        }
    } else {
        Cow::Borrowed(&[])
    };

    // Map direct child ordinal -> placed `[x, y, w, h]` in parent-local points.
    placed.clear();
    placed.resize(direct.len(), None);
    if has_inline {
        for piece in flow.pieces() {
            for li in piece.line_range() {
                let Some(line) = piece.layout.get(li) else { continue };
                for item in line.items() {
                    let PositionedItem::InlineBox(b) = item else { continue };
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

    if let (Some(ord), Some([cw, ch])) = (ellipsis_ord, ellipsis_size)
        && let Some(slot) = placed.get_mut(ord)
        && let Some(spec) = nodes[parent_idx].text_spec()
    {
        *slot = Some(ellipsis::ellipsis_el_rect(flow, spec, nodes[parent_idx].flow(), x0, x1, ox, oy, cw, ch, scale));
    }

    let trailing_ord = trailing.map(|tr| tr.child as usize);
    if let Some(tr) = trailing
        && let Some(&child_idx) = direct.get(tr.child as usize)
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
                super::text_layout::compute_layout_with_trailing_live(taffy, child_taffy, room, false, nodes, tables, overrides, topo, &[], Some(child_idx), text, scale, &[], released);
            } else {
                super::text_layout::compute_layout_mut(taffy, child_taffy, room, nodes, tables, text, scale, departing_glides.as_deref_mut());
            }
            l = taffy.box_layout(child_taffy);
        }
        let cw = l.w.max(0.0);
        let ch = l.h.max(0.0);
        let spec = nodes[parent_idx].text_spec().unwrap();
        let raw = spec.display_str(nodes[parent_idx].input.as_deref());
        let drawn = nodes[parent_idx]
            .elided
            .map(|e| rune_core::zeroize::Zeroizing::new(e.drawn_text(spec, raw)));
        let content = drawn.as_deref().map_or(raw, String::as_str);
        let tp = trailing_layout(flow, spec, nodes[parent_idx].flow(), Some(content), tr.gap, cw, ch, Some(container_w), scale);
        let cy = if tp.on_last_line { oy + tp.y } else { y0 + tp.y };
        placed[tr.child as usize] = Some([x0 + tp.x, cy, cw, ch]);
    }

    // Solve Taffy layout for each placed inline-box child at its fixed `(w, h)` before mutating `nodes`.
    // The trailing child was already solved at its intrinsic (or clamped) width above.
    for (ord, (&child_idx, rect)) in direct.iter().zip(placed.iter()).enumerate() {
        if trailing_ord == Some(ord) || ellipsis_ord == Some(ord) {
            continue;
        }
        let Some([_, _, w, h]) = *rect else { continue };
        let room = Size {
            width: AvailableSpace::Definite(w.max(0.0)),
            height: AvailableSpace::Definite(h.max(0.0)),
        };
        let child_taffy = nodes[child_idx].taffy;
        if let Some(released) = released.as_deref_mut() {
            super::text_layout::compute_layout_with_trailing_live(taffy, child_taffy, room, false, nodes, tables, overrides, topo, &[], Some(child_idx), text, scale, &[], released);
        } else {
            super::text_layout::compute_layout_mut(taffy, child_taffy, room, nodes, tables, text, scale, departing_glides.as_deref_mut());
        }
        line_widgets::reconcile_detached_auto_widgets(taffy, nodes, topo, tables, text, scale, &[], released.as_deref_mut().map(|r| (r, &*overrides)), departing_glides.as_deref_mut(), child_idx, room);
    }

    // Write `local`, `target`, and `inset` for each child subtree (or zero if elided).
    for (&child_idx, rect) in direct.iter().zip(placed.iter()) {
        write_child_subtree_geom(taffy, nodes, topo, overrides, origins, parent_target, child_idx, *rect);
    }
}

#[allow(clippy::too_many_arguments)]
fn write_child_subtree_geom(
    taffy: &LayoutEngine,
    nodes: &mut [Node],
    topo: &[types::SlotTopo],
    overrides: &mut HashMap<NodeId, MRect>,
    origins: &mut [[f32; 2]],
    parent_target: [f32; 2],
    child_idx: usize,
    rect: Option<[f32; 4]>,
) {
    if let Some([cx, cy, cw, ch]) = rect {
        let l = taffy.box_layout(nodes[child_idx].taffy);
        let w = if l.w > 0.0 || cw == 0.0 { l.w } else { cw };
        let h = if l.h > 0.0 || ch == 0.0 { l.h } else { ch };
        let tx = parent_target[0] + cx;
        let ty = parent_target[1] + cy;
        types::set_local_override(overrides, &mut nodes[child_idx], MRect::new(cx, cy, w, h));
        origins[child_idx] = [tx, ty];

        let mut cur = next_present_in_subtree(nodes, topo, child_idx, child_idx, true);
        while let Some(d) = cur {
            let mut dl = taffy.box_layout(nodes[d].taffy);
            let rtl_parent = nodes[d].parent().is_some_and(|p| nodes[p].flow() == Flow::Rtl && nodes[d].pin() == Pin::Flowing);
            if rtl_parent && let Some(p) = nodes[d].parent() {
                let pw = types::NodeGeom::with_overrides(taffy, overrides).w(&nodes[p]);
                dl.x = pw - dl.x - dl.w;
            }
            types::set_placed_geom(overrides, &mut nodes[d], rtl_parent);
            let [px, py] = nodes[d].parent().map_or([0.0, 0.0], |p| origins[p]);
            origins[d] = [px + dl.x, py + dl.y];
            cur = next_present_in_subtree(nodes, topo, child_idx, d, true);
        }
    } else {
        let mut cur = Some(child_idx);
        while let Some(d) = cur {
            types::set_zero_geom(overrides, &mut nodes[d]);
            origins[d] = [0.0; 2];
            cur = next_present_in_subtree(nodes, topo, child_idx, d, true);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn place_line_widgets(
    taffy: &mut LayoutEngine,
    text: &mut TextSystem,
    nodes: &mut [Node],
    topo: &[types::SlotTopo],
    tables: &types::NodeTables,
    overrides: &mut HashMap<NodeId, MRect>,
    origins: &mut [[f32; 2]],
    parent_idx: usize,
    scale: f32,
    mut released: Option<&mut super::text_layout::ReleasedTextMap>,
    mut departing_glides: Option<&mut crate::runtime::motion::tracks::DepartingGlides>,
) {
    let Some(spec) = nodes[parent_idx].text_spec() else { return };
    let Some(crate::text::TextLayout::Paragraphs(pl)) = nodes[parent_idx].text_layout() else {
        return;
    };
    let pl = pl.clone();
    let pgeom = types::NodeGeom::with_overrides(taffy, overrides);
    let pins = pgeom.inset(&nodes[parent_idx]);
    let (pw_p, ph_p) = pgeom.size(&nodes[parent_idx]);
    let x0 = pins[0];
    let x1 = (pw_p - pins[2]).max(x0);
    let y0 = pins[1];
    let y1 = (ph_p - pins[3]).max(y0);
    let content_w = (x1 - x0).max(0.0);
    let oy = text_y(spec, y0, y1, text_height(spec, TextFlow::Paragraphs(&pl), scale) / scale);
    let parent_target = origins[parent_idx];

    let mut scratch = take_inline_scratch();
    let InlineScratch { direct, placed, is_auto } = &mut *scratch;
    collect_present_children(nodes, topo, parent_idx, direct);
    if direct.is_empty() {
        return;
    }

    placed.clear();
    placed.resize(direct.len(), None);
    is_auto.clear();
    is_auto.resize(direct.len(), false);
    for w in &spec.cold.line_widgets {
        if let Some(flag) = is_auto.get_mut(w.child as usize) {
            *flag = w.auto;
        }
    }
    for pw in &pl.line_widgets {
        if let Some(slot) = placed.get_mut(pw.child as usize) {
            *slot = Some([x0, oy + pw.y / scale, content_w, pw.height / scale]);
        }
    }

    for ((&child_idx, rect), &auto) in direct.iter().zip(placed.iter()).zip(is_auto.iter()) {
        let Some([_, _, w, h]) = *rect else { continue };
        let room = Size {
            width: AvailableSpace::Definite(w.max(0.0)),
            height: if auto {
                AvailableSpace::MaxContent
            } else {
                AvailableSpace::Definite(h.max(0.0))
            },
        };
        let child_taffy = nodes[child_idx].taffy;
        if let Some(released) = released.as_deref_mut() {
            super::text_layout::compute_layout_with_trailing_live(taffy, child_taffy, room, false, nodes, tables, overrides, topo, &[], Some(child_idx), text, scale, &[], released);
        } else {
            super::text_layout::compute_layout_mut(taffy, child_taffy, room, nodes, tables, text, scale, departing_glides.as_deref_mut());
        }
        line_widgets::reconcile_detached_auto_widgets(taffy, nodes, topo, tables, text, scale, &[], released.as_deref_mut().map(|r| (r, &*overrides)), departing_glides.as_deref_mut(), child_idx, room);
    }

    for (&child_idx, rect) in direct.iter().zip(placed.iter()) {
        write_child_subtree_geom(taffy, nodes, topo, overrides, origins, parent_target, child_idx, *rect);
    }
}

/// Re-places every inline child of live-updated text node `parent_idx`, refreshes nested text
/// inside placed children, lands each child subtree's updated frame in `scene`, and bumps their
/// paint epochs so `PaintKeep` repaints moved or newly shown/hidden inline children on this frame.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn place_inline_children_live(
    taffy: &mut LayoutEngine,
    text: &mut TextSystem,
    nodes: &mut [Node],
    topo: &[types::SlotTopo],
    tables: &types::NodeTables,
    overrides: &mut HashMap<NodeId, MRect>,
    origins: &mut [[f32; 2]],
    scene: &mut Scene,
    parent_idx: usize,
    scale: f32,
) {
    place_inline_children(taffy, text, nodes, topo, tables, overrides, origins, parent_idx, scale);
    if parent_idx >= nodes.len() || parent_idx >= topo.len() {
        return;
    }
    let mut cur = next_present_in_subtree(nodes, topo, parent_idx, parent_idx, true);
    while let Some(d) = cur {
        let (dw, dh, ins) = {
            let g = types::NodeGeom::with_overrides(taffy, overrides);
            let (dw, dh) = g.size(&nodes[d]);
            (dw, dh, g.inset(&nodes[d]))
        };
        if nodes[d].text().is_some() && (dw > 0.0 || dh > 0.0) {
            let w = (taffy.box_layout(nodes[d].taffy).w - ins[0] - ins[2]).max(0.0);
            super::relayout::lay_out_text(text, &mut nodes[d], tables, types::NodeGeom::with_overrides(taffy, overrides), w, scale);
            if nodes[d].text_spec().is_some_and(super::text_layout::needs_inline_placement) {
                place_inline_children(taffy, text, nodes, topo, tables, overrides, origins, d, scale);
            }
        }
        if !nodes[d].is_implicit_static() && scene.contains(nodes[d].id) {
            let dl = types::NodeGeom::with_overrides(taffy, overrides).local(nodes, d);
            scene.land_frame(nodes[d].id, dl);
        }
        nodes[d].epoch = crate::runtime::paint::state::next_epoch();
        cur = next_present_in_subtree(nodes, topo, parent_idx, d, true);
    }
}

#[derive(Default)]
struct InlineScratch {
    direct: Vec<usize>,
    placed: Vec<Option<[f32; 4]>>,
    is_auto: Vec<bool>,
}

impl ScratchBuf for InlineScratch {
    #[inline]
    fn clear(&mut self) {
        self.direct.clear();
        self.placed.clear();
        self.is_auto.clear();
    }
    fn cap(&mut self) {
        shrink_clear(&mut self.direct, 128);
        shrink_clear(&mut self.placed, 128);
        shrink_clear(&mut self.is_auto, 128);
    }
    fn trim(&mut self) {
        shrink_clear(&mut self.direct, 16);
        shrink_clear(&mut self.placed, 16);
        shrink_clear(&mut self.is_auto, 16);
    }
    #[inline]
    fn retained_bytes(&self) -> usize {
        vec_cap_bytes(&self.direct)
            .saturating_add(vec_cap_bytes(&self.placed))
            .saturating_add(vec_cap_bytes(&self.is_auto))
    }
}

rune_core::tls::thread_local! {
    static INLINE_SCRATCH: RefCell<ScratchSlot<InlineScratch>> =
        const { RefCell::new(ScratchSlot::new()) };
}

fn rest_inline_scratch() { rest_slot(&INLINE_SCRATCH); }
fn trim_inline_scratch() { trim_slot(&INLINE_SCRATCH); }

#[inline]
fn take_inline_scratch() -> ScratchGuard<InlineScratch> {
    take_slot(&INLINE_SCRATCH, rest_inline_scratch, trim_inline_scratch)
}

/// Bumps `epoch` on every present descendant in `parent_idx`'s subtree after a reused mid-reflow
/// parent re-placed its inline children during commit measurement.
#[doc(hidden)] pub fn bump_inline_descendant_epochs(
    nodes: &mut [Node],
    topo: &[types::SlotTopo],
    parent_idx: usize,
) {
    if parent_idx >= nodes.len() || parent_idx >= topo.len() {
        return;
    }
    let mut cur = next_present_in_subtree(nodes, topo, parent_idx, parent_idx, true);
    while let Some(d) = cur {
        nodes[d].epoch = crate::runtime::paint::state::next_epoch();
        cur = next_present_in_subtree(nodes, topo, parent_idx, d, true);
    }
}
