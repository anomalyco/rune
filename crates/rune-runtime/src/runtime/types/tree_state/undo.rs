#![forbid(unsafe_code)]
//! `O(|undo|)` in-place rollback of tentative commit mutations on [`TreeState`].

use super::super::topo::SlotTopo;
use super::{CommitUndo, Node, NodeGeomFlags, NodeSlot, TreeState};

#[inline(always)]
fn set_alive_bit(alive: &mut [u64], slot: NodeSlot, on: bool) {
    let word = slot >> 6;
    let mask = 1u64 << (slot & 63);
    if on {
        alive[word] |= mask;
    } else {
        alive[word] &= !mask;
    }
}

#[inline(always)]
fn mask_tail_alive_bits(alive: &mut [u64], slot_len: usize) {
    let rem = slot_len & 63;
    if rem != 0
        && let Some(last) = alive.last_mut()
    {
        *last &= (1u64 << rem) - 1;
    }
}

impl TreeState {
    /// Rolls back every tentative in-place mutation recorded in `undo`, restoring `self` to its
    /// exact pre-commit state in `O(|undo|)` time without rebuilding [`SlotTopo`].
    ///
    /// Replays `removed` before `updated_nodes`, `topo`, and `origins` (each in reverse order) so
    /// the earliest pre-commit entry wins whenever a slot was mutated and later removed.
    #[doc(hidden)]
    pub fn rollback_undo(&mut self, undo: &mut CommitUndo) {
        if !undo.saved_valid {
            undo.clear();
            return;
        }
        let saved_len = undo.saved_slot_len;

        // 1. Restore removed slots before `updated_nodes` / `topo` / `origins` so earlier entries
        // recorded prior to removal win over the post-mutation snapshot stored on removal.
        for (s, mut prev_node, prev_topo, prev_origin, was_exiting) in undo.removed.drain(..).rev() {
            if s < self.slots.len() {
                prev_node.geom_flags.set(NodeGeomFlags::EXITING, was_exiting);
                self.slots[s] = prev_node;
                if s < self.topo.len() {
                    self.topo[s] = prev_topo;
                }
                if s < self.root_origins.len() {
                    self.root_origins[s] = prev_origin;
                }
                set_alive_bit(&mut self.alive, s, true);
            }
        }

        // 3. Replay updated node payloads in reverse so earliest pre-commit payload wins.
        for (s, mut prev_node) in undo.updated_nodes.drain(..).rev() {
            if s < self.slots.len() {
                if prev_node.text_layout().is_none()
                    && prev_node.id == self.slots[s].id
                    && (prev_node.input.is_some()
                        || prev_node.text().is_some_and(|t| t.by_paragraph(false)))
                    && !prev_node.is_secure()
                    && matches!(self.slots[s].text_layout(), Some(crate::text::TextLayout::Paragraphs(_)))
                {
                    let cur = self.slots[s].take_text_layout();
                    prev_node.set_text_layout(cur);
                }
                self.slots[s] = prev_node;
            }
        }

        // 3b. Replay commit-only flag bits (`REBUILT | REPAINTED | VIRTUAL_MOUNT`) in reverse.
        for (s, prev_bits) in undo.commit_flags.drain(..).rev() {
            if s < self.slots.len() {
                let mask = super::NodeFlags::EPOCH_IGNORE;
                self.slots[s].flags.0 = (self.slots[s].flags.0 & !mask) | (prev_bits & mask);
            }
        }

        // 4. Replay intrusive topology links in reverse.
        for (s, prev_topo) in undo.topo.drain(..).rev() {
            if s < self.topo.len() {
                self.topo[s] = prev_topo;
            }
        }

        // 4. Replay root-space origins in reverse.
        for (s, prev_origin) in undo.origins.drain(..).rev() {
            if s < self.root_origins.len() {
                self.root_origins[s] = prev_origin;
            }
        }

        // 5. Tombstone newly inserted slots AFTER replaying `updated_nodes` / `topo` / `origins`
        // so any follow-up mutation recorded on a slot born in this pass cannot resurrect it.
        for s in undo.inserted.drain(..).rev() {
            if s < self.slots.len() {
                self.slots[s] = Node::tombstone();
                if s < self.topo.len() {
                    self.topo[s] = SlotTopo::EMPTY;
                }
                if s < self.root_origins.len() {
                    self.root_origins[s] = [0.0, 0.0];
                }
                set_alive_bit(&mut self.alive, s, false);
            }
        }

        // 6. Replay sparse local overrides in reverse.
        for (id, prev_ov) in undo.overrides.drain(..).rev() {
            match prev_ov {
                Some(r) => {
                    self.local_overrides.insert(id, r);
                }
                None => {
                    self.local_overrides.remove(&id);
                }
            }
        }

        // 7. Replay exiting flags and restore the exact `exiting_slots` order when mutated.
        for (s, prev_exiting) in undo.exiting_changed.drain(..).rev() {
            if s < self.slots.len() && self.is_alive(s) {
                self.slots[s].geom_flags.set(NodeGeomFlags::EXITING, prev_exiting);
            }
        }
        if undo.saved_exiting_slots {
            std::mem::swap(&mut self.exiting_slots, &mut undo.exiting_slots_snapshot);
        }

        // 8. Replay `node_index` bindings in reverse.
        for (id, prev_slot) in undo.index_ops.drain(..).rev() {
            match prev_slot {
                Some(s) => self.node_index.insert(id, s),
                None => {
                    self.node_index.remove(&id);
                }
            }
        }

        // 8b. Replay `built_prev_ids` delta entries in reverse.
        for (s, prev_id) in undo.built_prev_ids.drain(..).rev() {
            self.built_prev_ids.restore(s, prev_id);
        }

        // 9. Truncate slot-indexed buffers back to pre-commit length and clear padding bits.
        self.slots.truncate(saved_len);
        self.topo.truncate(saved_len);
        if !self.root_origins.is_empty() {
            self.root_origins.truncate(saved_len);
        }
        self.alive.truncate(saved_len.div_ceil(64));
        mask_tail_alive_bits(&mut self.alive, saved_len);

        // 10. Restore header counters and mark `node_index` / `topo` synchronized without rebuild.
        self.root_slot = undo.saved_root_slot;
        self.app_root = undo.saved_app_root;
        self.present_count = undo.saved_present_count;
        self.live_count = undo.saved_live_count;
        if self.node_index.len() == self.live_count {
            self.node_index.mark_synced_unscanned(self.live_count);
        }
        self.mark_topo_synced();
        undo.clear();
    }
}
