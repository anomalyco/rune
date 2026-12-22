//! Incremental collection-ordinal propagation and resolution for [`super::AndroidTreeIndex`].

use rune_a11y::{A11yTree, NodeId, Role};

use super::AndroidTreeIndex;
use super::index::{IndexScratch, NodeInput};
use super::scan::fill_filtered_children;
use super::super::semantics::derive_collection_item;

impl AndroidTreeIndex {
    pub(super) fn shift_ordinal(
        &mut self,
        tree: &A11yTree,
        id: NodeId,
        new_ord: i32,
        scratch: &mut IndexScratch,
    ) -> Option<i32> {
        let mut c = self.cached.get(&id.0).copied()?;
        if c.ordinal_in == new_ord {
            return Some(c.ordinal_out);
        }
        if !c.touches_parent_ordinal() {
            c.ordinal_in = new_ord;
            c.ordinal_after_self = new_ord;
            c.ordinal_out = new_ord;
            self.cached.insert(id.0, c);
            return Some(new_ord);
        }
        let node = &tree.entry(id)?.node;
        scratch.stats.bump_visited();
        let mut ord = new_ord;
        c.ordinal_in = new_ord;
        let mut child_ctx_changed = false;
        if c.self_touches_ordinal {
            let role = node.role();
            let filtered_slice: &[NodeId] = if role == Role::Row {
                fill_filtered_children(tree, node, &mut scratch.filtered);
                &scratch.filtered
            } else {
                &[]
            };
            let (item, child_ctx, fresh) =
                derive_collection_item(role, node, filtered_slice, tree, c.collection_ctx, &mut ord);
            if let Some(sem) = self.semantics_by_id.get_mut(&id.0) {
                sem.collection_item = item;
            }
            if child_ctx != c.child_collection_ctx || fresh != c.fresh_child_ordinal {
                c.child_collection_ctx = child_ctx;
                c.fresh_child_ordinal = fresh;
                child_ctx_changed = true;
            }
        }
        c.ordinal_after_self = ord;
        if child_ctx_changed {
            if !c.fresh_child_ordinal {
                return None;
            }
            self.cached.insert(id.0, c);
            let mut child_ord = 0i32;
            let mut any_touch = false;
            for (i, &cid) in node.children().iter().enumerate() {
                let c_input = NodeInput {
                    parent: Some(id),
                    parent_transform: c.transform,
                    in_group: c.child_in_group,
                    is_root: false,
                    collection_ctx: c.child_collection_ctx,
                    ordinal_in: child_ord,
                };
                if !self.walk_subtree(tree, cid, i, c_input, &mut child_ord, false, scratch) {
                    return None;
                }
                if self.cached.get(&cid.0).is_some_and(|cc| cc.touches_parent_ordinal()) {
                    any_touch = true;
                }
            }
            c.children_touch_ordinal = any_touch;
            c.ordinal_out = c.ordinal_after_self;
        } else if !c.fresh_child_ordinal && c.children_touch_ordinal {
            let mut broke = false;
            for &cid in node.children() {
                let Some(cc) = self.cached.get(&cid.0) else {
                    continue;
                };
                if cc.parent != Some(id) {
                    continue;
                }
                if cc.ordinal_in == ord {
                    broke = true;
                    break;
                }
                ord = self.shift_ordinal(tree, cid, ord, scratch)?;
            }
            if !broke {
                c.ordinal_out = ord;
            }
        } else {
            c.ordinal_out = c.ordinal_after_self;
        }
        self.cached.insert(id.0, c);
        Some(c.ordinal_out)
    }

    pub(super) fn mark_parent_children_touch(
        &mut self,
        tree: &A11yTree,
        pid: NodeId,
        child_idx: usize,
        ord_before: i32,
        ord_after: i32,
    ) -> bool {
        let Some(pc) = self.cached.get(&pid.0).copied() else {
            return true;
        };
        if pc.children_touch_ordinal {
            return true;
        }
        if !pc.fresh_child_ordinal {
            return false;
        }
        if let Some(pe) = tree.entry(pid) {
            for (i, &cid) in pe.node.children().iter().enumerate() {
                if i == child_idx {
                    continue;
                }
                if let Some(cm) = self.cached.get_mut(&cid.0) {
                    let v = if i < child_idx { ord_before } else { ord_after };
                    cm.ordinal_in = v;
                    cm.ordinal_after_self = v;
                    cm.ordinal_out = v;
                }
            }
        }
        if let Some(pm) = self.cached.get_mut(&pid.0) {
            pm.children_touch_ordinal = true;
        }
        true
    }

    pub(super) fn bubble_ordinal(
        &mut self,
        tree: &A11yTree,
        mut pid: NodeId,
        mut idx: usize,
        mut ord: i32,
        scratch: &mut IndexScratch,
    ) -> bool {
        loop {
            let Some(pc) = self.cached.get(&pid.0).copied() else {
                return true;
            };
            let Some(pe) = tree.entry(pid) else {
                return true;
            };
            let mut broke = false;
            if pc.children_touch_ordinal {
                for &cid in pe.node.children().iter().skip(idx) {
                    let Some(cc) = self.cached.get(&cid.0) else {
                        continue;
                    };
                    if cc.parent != Some(pid) {
                        continue;
                    }
                    if cc.ordinal_in == ord {
                        broke = true;
                        break;
                    }
                    let Some(next_ord) = self.shift_ordinal(tree, cid, ord, scratch) else {
                        return false;
                    };
                    ord = next_ord;
                }
            }
            if pc.fresh_child_ordinal || broke || ord == pc.ordinal_out {
                return true;
            }
            if let Some(pm) = self.cached.get_mut(&pid.0) {
                pm.ordinal_out = ord;
            }
            let Some((gp, p_idx)) = pe.parent() else {
                return true;
            };
            pid = gp;
            idx = p_idx + 1;
        }
    }

    pub(super) fn resolve_ordinal_in(&self, mut cur: NodeId) -> i32 {
        loop {
            let Some(c) = self.cached.get(&cur.0) else {
                return 0;
            };
            if c.is_root || c.touches_parent_ordinal() {
                return c.ordinal_in;
            }
            let Some(pid) = c.parent else {
                return c.ordinal_in;
            };
            let Some(p) = self.cached.get(&pid.0) else {
                return c.ordinal_in;
            };
            if p.fresh_child_ordinal || p.children_touch_ordinal {
                return c.ordinal_in;
            }
            if p.self_touches_ordinal {
                return p.ordinal_after_self;
            }
            cur = pid;
        }
    }

    pub(super) fn resolve_ordinal_after_self(&self, id: NodeId) -> i32 {
        let Some(c) = self.cached.get(&id.0) else {
            return 0;
        };
        if c.self_touches_ordinal {
            c.ordinal_after_self
        } else {
            self.resolve_ordinal_in(id)
        }
    }

    pub(super) fn ordinal_before_child(
        &self,
        kids: &[NodeId],
        children_touch_ordinal: bool,
        base: i32,
        idx: usize,
    ) -> i32 {
        if idx == 0 || !children_touch_ordinal {
            return base;
        }
        for &cid in kids[..idx.min(kids.len())].iter().rev() {
            if let Some(cc) = self.cached.get(&cid.0) {
                return cc.ordinal_out;
            }
        }
        base
    }
}
