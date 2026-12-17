//! Marks nodes affected by focus, link interaction, or lifted painting.

use super::{NodeId, PaintKeep, RuntimeCore, SCAN_LIFTED_EXCL, SCAN_MOVED};
use crate::runtime::paint::PaintSlotExt;

/// Updates the stored focus stamp in place without reallocating `prev_focus` when possible.
#[doc(hidden)] pub fn sync_focus_stamp(
    k: &mut PaintKeep,
    cur_focus: Option<&str>,
    cur_flags: (bool, bool, bool),
    cur_default_ring: Option<NodeId>,
) {
    match (&mut k.prev_focus, cur_focus) {
        (Some(prev), Some(cur)) => {
            if prev.as_str() != cur {
                prev.clear();
                prev.push_str(cur);
            }
        }
        (slot, Some(cur)) => *slot = Some(cur.to_owned()),
        (slot, None) => *slot = None,
    }
    k.prev_focus_flags = cur_flags;
    k.prev_default_ring = cur_default_ring;
}

/// Marks only nodes whose painted output can change when focus moves or its visibility flags flip,
/// avoiding a window-wide `PaintKeep::key` invalidation.
#[doc(hidden)] pub fn mark_focus_dirty(
    tree: &crate::runtime::types::TreeState,
    k: &mut PaintKeep,
    cur_focus: Option<&str>,
    cur_flags: (bool, bool, bool),
    cur_default_ring: Option<NodeId>,
) {
    let path_changed = k.prev_focus.as_deref() != cur_focus;
    let flags_changed = k.prev_focus_flags != cur_flags;
    let ring_changed = k.prev_default_ring != cur_default_ring;
    if !path_changed && !flags_changed && !ring_changed {
        return;
    }
    let n = tree.nodes.len();
    let mark_path = |path: &str, scan_flags: &mut [u8]| {
        if let Some(f) = tree.index_of_path(path) {
            let mut cur = Some(f);
            while let Some(a) = cur {
                scan_flags[a] |= SCAN_MOVED;
                cur = tree.nodes[a].parent();
            }
            // `focus_ring_visible` walks up to the nearest `takes_focus` ancestor, so non-focusable
            // descendants with `focus_fill`, `focus_border`, or `focus_ring` also depend on `f`.
            // `caret_browsing` `selection_group` hosts also hide/show the descendant collapsed
            // caret when keyboard focus modality flips without moving the caret byte.
            let caret_host = tree.nodes[f].focus.get().is_some_and(|fc| fc.caret_browsing);
            for j in f + 1..n {
                if tree.nodes[j].parent().is_none_or(|p| p < f) {
                    break;
                }
                if (caret_host && tree.nodes[j].text().is_some_and(|t| t.selectable))
                    || tree.nodes[j].focus.get().is_some_and(|fc| {
                        fc.fill.is_some() || fc.border.is_some() || fc.ring.is_some()
                    })
                {
                    scan_flags[j] |= SCAN_MOVED;
                }
            }
            return;
        }
        // `path` is no longer live (unmounted or scrolled out): mark the deepest surviving prefix
        // ancestor and its chain so `focus_within` and `group_focused` repaint.
        let mut prefix = path;
        while let Some(slash) = prefix.rfind('/') {
            prefix = &prefix[..slash];
            if let Some(a) = tree.index_of_path(prefix) {
                let mut cur = Some(a);
                while let Some(p) = cur {
                    scan_flags[p] |= SCAN_MOVED;
                    cur = tree.nodes[p].parent();
                }
                break;
            }
        }
    };
    if path_changed || flags_changed {
        if let Some(prev) = k.prev_focus.as_deref() {
            mark_path(prev, &mut k.scan_flags);
        }
        if let Some(cur) = cur_focus
            && k.prev_focus.as_deref() != Some(cur)
        {
            mark_path(cur, &mut k.scan_flags);
        }
    }
    if ring_changed {
        for id in [k.prev_default_ring, cur_default_ring].into_iter().flatten() {
            if let Some(&i) = tree.node_index.get(&id)
                && i < n
            {
                k.scan_flags[i] |= SCAN_MOVED;
            }
        }
    }
    let (old_kb, new_kb) = (k.prev_focus_flags.0, cur_flags.0);
    if path_changed || old_kb != new_kb {
        let old_focus = k.prev_focus.as_deref();
        let old_seg = old_focus.and_then(|p| p.rsplit('/').next());
        let new_seg = cur_focus.and_then(|p| p.rsplit('/').next());
        let check_group = old_kb || new_kb;
        for (i, node) in tree.nodes.iter().enumerate() {
            if (k.scan_flags[i] & SCAN_MOVED) != 0 {
                continue;
            }
            if let Some(fc) = node.focus.get()
                && fc.ring.is_some()
                && let Some(key) = fc.ring_for.as_deref()
            {
                let was = (fc.ring_always || old_kb) && old_seg.is_some_and(|s| crate::runtime::element_path::segment_matches_key(s, key));
                let now = (fc.ring_always || new_kb) && new_seg.is_some_and(|s| crate::runtime::element_path::segment_matches_key(s, key));
                if was != now {
                    k.scan_flags[i] |= SCAN_MOVED;
                    continue;
                }
            }
            if check_group && let Some(vc) = node.vis.cold.get()
                && vc.group_focus.is_some()
                && vc.group_motion.is_none()
                && (node.group_fade() || vc.group_opacity.is_some() || vc.group_fill.is_some() || vc.group_border.is_some() || vc.group_radius.is_some())
                && crate::runtime::motion::props::group_focused(old_kb, old_focus, node)
                    != crate::runtime::motion::props::group_focused(new_kb, cur_focus, node)
            {
                k.scan_flags[i] |= SCAN_MOVED;
            }
        }
    }
    sync_focus_stamp(k, cur_focus, cur_flags, cur_default_ring);
}

/// Marks only nodes whose link hover/press/focus paint is active on the current or previous
/// frame so idle link-bearing text nodes keep cleanly without poisoning their ancestors.
#[doc(hidden)] pub fn mark_links_dirty(tree: &crate::runtime::types::TreeState, k: &mut PaintKeep, cur_links: [Option<NodeId>; 2]) {
    let n = tree.nodes.len();
    for id in k.prev_link_nodes.into_iter().chain(cur_links).flatten() {
        if let Some(&i) = tree.node_index.get(&id) && i < n { k.scan_flags[i] |= SCAN_MOVED; }
    }
    k.prev_link_nodes = cur_links;
}

/// Marks every raised or lifted-anchor subtree and its ancestor chain in `SCAN_LIFTED_EXCL` so
/// Pass-0 siblings with no lifted descendants record and copy cleanly.
#[doc(hidden)] pub fn prepare_lifted(rt: &mut RuntimeCore, tree_order: bool) {
    let nodes = &rt.tree.nodes;
    let n = nodes.len();
    let lifted_anchors = &rt.paint.lifted_anchors;
    let is_lifted_root = |i: usize| {
        nodes[i].vis_flags.raise()
            || (tree_order && u32::try_from(i).is_ok_and(|idx| lifted_anchors.binary_search(&idx).is_ok()))
    };
    let k = rt.paint.keep.or_insert();
    for i in 0..n {
        if is_lifted_root(i) || nodes[i].parent().is_some_and(|p| (k.scan_flags[p] & SCAN_LIFTED_EXCL) != 0) {
            k.scan_flags[i] |= SCAN_LIFTED_EXCL;
        }
    }
    for i in (0..n).rev() {
        if (k.scan_flags[i] & SCAN_LIFTED_EXCL) != 0 && let Some(p) = nodes[i].parent() {
            k.scan_flags[p] |= SCAN_LIFTED_EXCL;
        }
    }
}
