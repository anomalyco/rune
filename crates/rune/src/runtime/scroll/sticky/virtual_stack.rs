//! Multi-depth virtual sticky header section lookup and cumulative ancestor stacking inset.

use super::*;

/// Looks up virtual sticky section metadata `(list, row_idx, depth, sec_start, sec_end)` when
/// `node` is a top-sticky header child of virtual list `parent`.
#[inline]
pub(super) fn virtual_sticky_section<'a>(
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

/// Cumulative vertical sticky stacking inset (in points) contributed by active sticky ancestors
/// (`depth < d`) strictly above `row_idx` inside virtual list `parent`, so a depth-`d` header
/// sticks directly below its stuck ancestor stack.
#[allow(clippy::too_many_arguments)]
pub(super) fn virtual_sticky_stack_inset(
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
                sum += v.row_height(v.row_of_item(skipped)).max(0.0);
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
        sum += v.row_height(v.row_of_item(rest)).max(0.0);
    }
    sum
}
