//! Subtree reuse span partitioning and decoded image-aspect verification for `CommitKind::Relayout`.

use super::*;

/// Whether every picture sizing a side from its pixels still has the ratio its Taffy style or
/// measure key was built with, so a viewport resize can relayout without flattening again.
pub(in crate::runtime::commit) fn pixel_aspects_unchanged(tree: &types::TreeState) -> bool {
    if !tree.aspect_snap.is_empty() {
        return false;
    }
    if !tree.has_pixel_aspect {
        return true;
    }
    tree.nodes.iter().all(|n| {
        n.cold.get().and_then(|c| c.pixel_aspect).is_none_or(|r| {
            n.vis
                .pixels
                .as_ref()
                .is_some_and(|p| flatten::pixel_ratio(p) == r)
        })
    })
}

/// Partitions the moved nodes of a `relayout` pass into disjoint subtree [`ReusedSpan`]s so
/// `clear_old_nodes` skips dropping every `moved_stub` and `clean_apply_spans` skips unchanged
/// subtrees (such as fixed-width sidebars or blocks that did not rewrap).
pub(super) fn build_relayout_spans(
    old_nodes: &[Node],
    nodes: &[Node],
    virtuals: &HashMap<String, crate::el::virtual_list::VirtualList>,
    path_ids: &HashMap<types::NodePath, NodeId>,
    node_index: &NodeIndex,
    split: &mut Vec<bool>,
    out: &mut Vec<memo_reuse::ReusedSpan>,
) {
    let len = nodes.len();
    out.clear();
    split.clear();
    split.resize(len, false);
    let mark_up = |mut cur: Option<usize>, split: &mut [bool]| {
        while let Some(p) = cur {
            if split[p] {
                break;
            }
            split[p] = true;
            cur = nodes[p].parent();
        }
    };
    for path in virtuals.keys() {
        if let Some(&list) = path_ids
            .get(path.as_str())
            .and_then(|id| node_index.get(id))
            && list < len
        {
            mark_up(Some(list), split);
        }
    }
    for i in 0..len {
        if !old_nodes[i].is_moved_stub() {
            mark_up(Some(i), split);
            continue;
        }
        let has_children = nodes.get(i + 1).is_some_and(|c| c.parent() == Some(i));
        let shallow = i == 0
            || nodes[i]
                .parent()
                .is_some_and(|p| p == 0 || nodes[p].parent() == Some(0));
        if has_children && shallow {
            split[i] = true;
        }
    }
    let mut i = 0usize;
    while i < len {
        if !old_nodes[i].is_moved_stub() {
            i += 1;
            continue;
        }
        let span_len = if split[i] {
            1
        } else {
            let mut sub_end = i + 1;
            while sub_end < len && nodes[sub_end].parent().is_some_and(|p| p >= i) {
                sub_end += 1;
            }
            sub_end - i
        };
        out.push(memo_reuse::ReusedSpan {
            new_start: i,
            old_start: i,
            len: span_len,
            same_path: true,
            moved: true,
        });
        i += span_len;
    }
}
