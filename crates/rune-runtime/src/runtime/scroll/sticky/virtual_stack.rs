//! Multi-depth virtual sticky header section lookup and cumulative ancestor stacking inset.

use super::*;

/// Looks up virtual sticky section metadata `(list, row_idx, depth, sec_start, sec_end)` when
/// `node` is a top-sticky header child of virtual list `parent`.
#[inline]
#[doc(hidden)] pub fn virtual_sticky_section<'a>(
    nodes: &[Node],
    virtuals: &'a HashMap<String, crate::el::virtual_list::VirtualList>,
    node: usize,
    parent: usize,
    edge: StickyEdge,
) -> Option<(&'a crate::el::virtual_list::VirtualList, usize, u8, f64, f64)> {
    if edge != StickyEdge::Top || !nodes[parent].virtual_list() {
        return None;
    }
    let key = nodes[node].key.as_deref()?;
    let v = virtuals.get(nodes[parent].path.as_str())?;
    let row_idx = v.index_of(key)?;
    let (depth, sec_end) = v.sticky_section(row_idx)?;
    Some((v, row_idx, depth, v.item_offset(row_idx), sec_end))
}

/// `TreeState` counterpart of [`virtual_sticky_section`].
#[inline]
#[doc(hidden)] pub fn virtual_sticky_section_tree<'a>(
    tree: &types::TreeState,
    virtuals: &'a HashMap<String, crate::el::virtual_list::VirtualList>,
    node: usize,
    parent: usize,
    edge: StickyEdge,
) -> Option<(&'a crate::el::virtual_list::VirtualList, usize, u8, f64, f64)> {
    let pn = tree.node(parent);
    if edge != StickyEdge::Top || !pn.virtual_list() {
        return None;
    }
    let key = tree.node(node).key.as_deref()?;
    let v = virtuals.get(pn.path.as_str())?;
    let row_idx = v.index_of(key)?;
    let (depth, sec_end) = v.sticky_section(row_idx)?;
    Some((v, row_idx, depth, v.item_offset(row_idx), sec_end))
}

/// Cumulative vertical sticky stacking inset (in points) contributed by active sticky ancestors
/// (`depth < d`) strictly above `row_idx` inside virtual list `parent`, so a depth-`d` header
/// sticks directly below its stuck ancestor stack.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn virtual_sticky_stack_inset(
    nodes: &[Node],
    scroll_tables: Option<&requests::ScrollTables>,
    v: &crate::el::virtual_list::VirtualList,
    node: usize,
    parent: usize,
    row_idx: usize,
    depth: u8,
    mut height_of: impl FnMut(usize) -> f32,
) -> f32 {
    if depth == 0 {
        return 0.0;
    }
    let ancestors = v.sticky_ancestors(row_idx);
    if ancestors.is_empty() {
        return 0.0;
    }
    let anc_slice = ancestors.as_slice();
    let mut matched = 0usize;
    let mut sum = 0.0f32;
    let mut j = parent + 1;
    while j < node && matched < anc_slice.len() {
        if nodes[j].parent() == Some(parent)
            && nodes[j].sticky.is_some()
            && let Some(key) = nodes[j].key.as_deref()
            && let Some(rel) = anc_slice[matched..]
                .iter()
                .position(|&ah| v.keys[ah].as_str() == key)
        {
            let target = matched + rel;
            for &skipped in &anc_slice[matched..target] {
                sum += v.item_extent(skipped).max(0.0);
            }
            let h = height_of(j).max(0.0);
            let own_inset = match scroll_tables
                .and_then(|st| st.sticky_y_of(nodes, j))
                .or_else(|| nodes[j].sticky.as_deref().and_then(crate::el::Sticky::vertical))
            {
                Some((StickyEdge::Top, ins, tail)) => if tail { ins - h } else { ins },
                _ => 0.0,
            };
            sum += h + own_inset;
            matched = target + 1;
        }
        j += 1;
    }
    for &rest in &anc_slice[matched..] {
        sum += v.item_extent(rest).max(0.0);
    }
    sum
}

/// `TreeState` counterpart of [`virtual_sticky_stack_inset`].
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn virtual_sticky_stack_inset_tree(
    tree: &types::TreeState,
    scroll_tables: Option<&requests::ScrollTables>,
    v: &crate::el::virtual_list::VirtualList,
    node: usize,
    parent: usize,
    row_idx: usize,
    depth: u8,
    mut height_of: impl FnMut(usize) -> f32,
) -> f32 {
    if depth == 0 { return 0.0; }
    let ancestors = v.sticky_ancestors(row_idx);
    if ancestors.is_empty() { return 0.0; }
    let anc_slice = ancestors.as_slice();
    let (mut matched, mut sum) = (0usize, 0.0f32);
    let mut visit = |j: usize, matched: &mut usize, sum: &mut f32| {
        let n = tree.node(j);
        if n.sticky.is_some()
            && let Some(key) = n.key.as_deref()
            && let Some(rel) = anc_slice[*matched..].iter().position(|&ah| v.keys[ah].as_str() == key)
        {
            let target = *matched + rel;
            for &skipped in &anc_slice[*matched..target] { *sum += v.item_extent(skipped).max(0.0); }
            let h = height_of(j).max(0.0);
            let own_inset = match scroll_tables
                .and_then(|st| st.sticky_y_of_tree(tree, j))
                .or_else(|| n.sticky.as_deref().and_then(crate::el::Sticky::vertical))
            {
                Some((StickyEdge::Top, ins, tail)) => if tail { ins - h } else { ins },
                _ => 0.0,
            };
            *sum += h + own_inset;
            *matched = target + 1;
        }
    };
    if tree.topo_is_synced() {
        let node_present = tree.is_present(node);
        for j in tree.children(parent) {
            if j == node || matched >= anc_slice.len() { break; }
            if node_present && tree.is_exiting(j) { continue; }
            visit(j, &mut matched, &mut sum);
        }
    } else {
        let mut j = parent + 1;
        while j < node && matched < anc_slice.len() {
            if tree.parent_of(j) == Some(parent) { visit(j, &mut matched, &mut sum); }
            j += 1;
        }
    }
    for &rest in &anc_slice[matched..] { sum += v.item_extent(rest).max(0.0); }
    sum
}

impl RuntimeCore {
    /// Maximum device-pixel bottom edge across mounted active sticky ancestors (`depth_an < depth`)
    /// of virtual top-sticky header `i` inside virtual list `parent`, so deeper headers pushed
    /// upward behind their parent header(s) clip cleanly below the ancestor stack (for both paint
    /// and hit testing) and never poke above an ancestor with a non-zero top inset.
    #[doc(hidden)] pub fn virtual_sticky_ancestor_clip_top_px(
        &self,
        i: usize,
        parent: usize,
        edge: StickyEdge,
        s: f32,
        scale_ratio: Option<f32>,
    ) -> Option<f32> {
        let (v, row_idx, depth, _, _) =
            virtual_sticky_section_tree(&self.tree, &self.commit.virtuals, i, parent, edge)?;
        if depth == 0 {
            return None;
        }
        let ancestors = v.sticky_ancestors(row_idx);
        if ancestors.is_empty() {
            return None;
        }
        let inh = self.paint.inh_scratch.get(parent).copied()?;
        let im = *self.paint.inh_mod_of(&inh);
        let cold = *self.paint.inh_cold_of(&inh);
        let anc_slice = ancestors.as_slice();
        let mut matched = 0usize;
        let mut max_bottom: Option<f32> = None;
        let i_present = self.tree.is_present(i);
        for j in self.tree.children(parent) {
            if j == i || matched >= anc_slice.len() {
                break;
            }
            if i_present && self.tree.is_exiting(j) {
                continue;
            }
            let n = self.tree.node(j);
            if n.sticky.is_some()
                && !n.hidden()
                && let Some(key) = n.key.as_deref()
                && let Some(rel) = anc_slice[matched..]
                    .iter()
                    .position(|&ah| v.keys[ah].as_str() == key)
            {
                let target = matched + rel;
                let anc_row = anc_slice[target];
                matched = target + 1;
                if v.sticky_section(anc_row).is_none_or(|(d_an, _)| d_an >= depth) {
                    continue;
                }
                let Some((StickyEdge::Top, inset, tail)) = self.sticky_y_of(j) else {
                    continue;
                };
                let Some(p) = self.scene.presented(n.id) else {
                    continue;
                };
                let own_off = self
                    .scene
                    .get(n.id, prop::OFFSET)
                    .unwrap_or(rune_motion::Vec2::ZERO);
                let row_dy = (f64::from(self.paint.row_dy_at(j))
                    + self.virtual_growth_origin(j)) as f32;
                let top = p.rect.y - own_off.y + inh.dy + row_dy;
                let left = p.rect.x - own_off.x + inh.dx;
                let row_h = self.paint.row_h_at(j);
                let h = if row_h >= 0.0 { row_h } else { p.rect.h };
                let eff_inset = if tail { inset - h } else { inset };
                let (frame, viewport) = self.sticky_frame_of(j, StickyEdge::Top);
                let dy = shift(
                    StickyEdge::Top,
                    eff_inset,
                    [top, top + h, left, left + p.rect.w],
                    frame,
                );
                let pinned_to_edge = frame[0].is_finite()
                    && ((top + dy) - (frame[0] + eff_inset)).abs() <= 1e-3
                    && (dy > 0.0 || frame[3] >= top + h - 1e-3);
                if dy <= 0.0 && !pinned_to_edge {
                    continue;
                }
                let raw_top = cold.anchor_to[1] + (top + dy - cold.anchor[1]) * im.scale;
                let raw_bottom = cold.anchor_to[1] + (top + dy + h - cold.anchor[1]) * im.scale;
                let can_base_snap = !inh.snap_off()
                    && !n.vis_flags.no_pixel_snap()
                    && im.turn == 0
                    && p.transform.rotate == 0.0
                    && !has_presented_3d(&self.scene, n)
                    && !n.vis.has_layer_affine();
                let unscaled = (im.scale - 1.0).abs() <= 1e-5;
                let own_sc = p.transform.scale.x * n.static_scale * n.vis.uniform_scale_xy();
                let ratio_aligned = scale_ratio.is_some_and(|rt| {
                    (own_sc - 1.0).abs() <= 1e-5
                        && (im.scale - rt).abs() <= 1e-5
                        && cold.anchor == cold.anchor_to
                });
                let bottom_px = if can_base_snap && unscaled {
                    let mut rigid = inh.rigid;
                    if pinned_to_edge && let Some(vp) = viewport {
                        rigid[1] = self.sticky_pinned_base_y(vp).0;
                    } else {
                        rigid[1] += row_dy + dy;
                    }
                    let exact = [0.0, grid(raw_top, s) * s, 0.0, grid(raw_bottom, s) * s];
                    paint::state::pixel_snap::snap(exact, [0.0; 4], rigid.map(|v| v * s), None, |_, c| c)
                        .0[3]
                } else if can_base_snap && ratio_aligned {
                    (grid(raw_bottom, s) * s).round()
                } else {
                    raw_bottom * s
                };
                if bottom_px.is_finite() {
                    max_bottom = Some(max_bottom.map_or(bottom_px, |b| b.max(bottom_px)));
                }
            }
        }
        max_bottom
    }
}
