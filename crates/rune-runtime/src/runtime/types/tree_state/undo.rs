#![forbid(unsafe_code)]
//! `O(|undo|)` in-place rollback of tentative commit mutations on [`TreeState`].

use super::super::commit_delta::{UNPARKED_LAYOUT_RELEASED_BIT, UNPARKED_ROOT_BIT};
use super::super::topo::SlotTopo;
use super::slots::set_parked_bit;
use super::{CommitUndo, HashMap, Node, NodeFlags, NodeGeomFlags, NodeSlot, TreeState};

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

#[inline]
fn restore_unparked_node_fields(n: &mut Node, prev_epoch: u32, prev_flags: u32) {
    if n.has_text() {
        n.set_text_layout(None);
    }
    n.set_elided(None);
    n.clear_run_layout();
    n.clear_tabular_layout();
    n.geom_flags = NodeGeomFlags::ZERO;
    n.epoch = prev_epoch;
    let mask = NodeFlags::EPOCH_IGNORE;
    n.flags.0 = (n.flags.0 & !mask) | (prev_flags & mask);
    n.set_layout_released((prev_flags & UNPARKED_LAYOUT_RELEASED_BIT) != 0);
    if (prev_flags & UNPARKED_ROOT_BIT) != 0 {
        n.set_parent(None);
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
        // For `PARKED_EXITING` slots unparked during this pass, capture the restored parked node
        // back into `parked_exiting_backup` right before the earliest exiting snapshot overwrites it.
        let mut pending_unparked_exiting: HashMap<NodeSlot, (SlotTopo, u32, u32)> =
            if undo.unparked_exiting.is_empty() {
                HashMap::default()
            } else {
                let mut m = HashMap::with_capacity_and_hasher(
                    undo.unparked_exiting.len(),
                    Default::default(),
                );
                for (s, pt, pe, pf) in undo.unparked_exiting.drain(..) {
                    m.insert(s, (pt, pe, pf));
                }
                m
            };
        for (s, mut prev_node) in undo.updated_nodes.drain(..).rev() {
            if s < self.slots.len() {
                if !pending_unparked_exiting.is_empty()
                    && prev_node.geom_flags.is_exiting()
                    && let Some((parked_topo, prev_epoch, prev_flags)) =
                        pending_unparked_exiting.remove(&s)
                {
                    let mut parked = std::mem::replace(&mut self.slots[s], prev_node);
                    restore_unparked_node_fields(&mut parked, prev_epoch, prev_flags);
                    self.parked_exiting_backup.insert(s, (parked, parked_topo));
                    set_parked_bit(&mut self.parked_bits, s, true);
                    continue;
                }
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
        for (s, (parked_topo, prev_epoch, prev_flags)) in pending_unparked_exiting {
            if s < self.slots.len() {
                let mut parked = std::mem::replace(&mut self.slots[s], Node::tombstone());
                restore_unparked_node_fields(&mut parked, prev_epoch, prev_flags);
                self.parked_exiting_backup.insert(s, (parked, parked_topo));
                set_parked_bit(&mut self.parked_bits, s, true);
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

        // 5b. Restore parked slots displaced by `insert_slot` or `revive_exiting_slot` (never
        // leaving them tombstoned after step 5).
        for (s, old_node, old_topo) in undo.overwritten_parked.drain(..).rev() {
            if s < self.slots.len() {
                if self.is_alive(s) {
                    self.parked_exiting_backup.insert(s, (old_node, old_topo));
                } else {
                    self.slots[s] = old_node;
                    if s < self.topo.len() {
                        self.topo[s] = old_topo;
                    }
                }
                set_parked_bit(&mut self.parked_bits, s, true);
            }
        }

        // 5c. Re-park non-exiting slots unparked in this pass AFTER `updated_nodes` / `commit_flags`
        // / `topo`, dropping any `text_layout` or transient artifacts populated by discarded `solve()`.
        for (s, prev_epoch, prev_flags) in undo.unparked.drain(..).rev() {
            if s < self.slots.len() {
                restore_unparked_node_fields(&mut self.slots[s], prev_epoch, prev_flags);
                set_parked_bit(&mut self.parked_bits, s, true);
                set_alive_bit(&mut self.alive, s, false);
            }
        }

        // 5d. Restore slots staged for parking in this pass back to live.
        for s in undo.parked_staged.drain(..).rev() {
            if s < self.slots.len() {
                set_parked_bit(&mut self.parked_bits, s, false);
                set_alive_bit(&mut self.alive, s, true);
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
        if !self.parked_bits.is_empty() {
            self.parked_bits.truncate(saved_len.div_ceil(64));
            mask_tail_alive_bits(&mut self.parked_bits, saved_len);
        }
        // Recompute `parked_count` from `parked_bits` (rather than restoring a saved scalar)
        // because out-of-band evictions such as `evict_memo_prefix` inside `on_focus_change`
        // can call `free_parked_slot` while a tentative commit's `CommitUndo` is still live.
        self.parked_count = self.parked_bits.iter().map(|w| w.count_ones() as usize).sum();
        if self.parked_count == 0 && !self.parked_exiting_backup.is_empty() {
            self.parked_exiting_backup.clear();
        }

        // 10. Restore header counters and mark `node_index` / `topo` synchronized without rebuild.
        self.root_slot = undo.saved_root_slot;
        self.app_root = undo.saved_app_root;
        self.present_count = undo.saved_present_count;
        self.live_count = undo.saved_live_count;
        self.implicit_static_count = undo.saved_implicit_static_count;
        if self.node_index.len() == self.live_count {
            self.node_index.mark_synced_unscanned(self.live_count);
        }
        self.mark_topo_synced();
        undo.clear();
    }
}
