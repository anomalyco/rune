//! Parked subtree splicing and batch rekey-reuse helpers for [`LayoutStore`].

use crate::style::LayoutStyle;

use super::commit::ReconcileMode;
use super::slot::SlotId;
use super::{CommitPhase, LayoutStore, ParkedSlotLayout, UNMOUNTED};

impl LayoutStore {
    pub fn rekey_and_reuse_batch(
        &mut self,
        items: impl ExactSizeIterator<Item = (u64, u64, SlotId, u32)> + Clone,
    ) {
        debug_assert_ne!(
            self.phase,
            CommitPhase::PartialFlattening,
            "rekey_and_reuse_batch requires a full commit",
        );
        for (old_key, _, slot, _) in items.clone() {
            let removed = self.key_remove(old_key);
            debug_assert_eq!(removed, Some(slot.0));
            self.slot_keys[slot.0 as usize] = 0;
            if old_key == 0 {
                self.zero_key_slot = None;
            }
        }
        for (_, new_key, slot, node_idx) in items {
            if let Some(stale) = self.key_remove(new_key) {
                let si = stale as usize;
                let was_prev_live = self.born_commit[si] != self.commit_gen;
                self.clear_slot(stale);
                if was_prev_live {
                    if self.node_idx[si] != UNMOUNTED {
                        self.visited_existing = self.visited_existing.saturating_sub(1);
                    }
                    self.prev_live = self.prev_live.saturating_sub(1);
                }
                self.node_idx[si] = UNMOUNTED;
                self.slot_keys[si] = 0;
                if new_key == 0 {
                    self.zero_key_slot = None;
                }
                self.free.push(stale);
            }
            self.key_insert(new_key, slot.0);
            self.slot_keys[slot.0 as usize] = new_key;
            if new_key == 0 {
                self.zero_key_slot = Some(slot.0);
            }
            self.reuse_slot(slot, node_idx);
        }
    }

    pub fn splice_parked_subtree<T>(
        &mut self,
        nodes: &mut [T],
        node_idx_base: u32,
        styles: &[LayoutStyle],
        measures: &[(u32, u64)],
        child_ends: &[u32],
        children: &[u32],
        warm_layouts: Option<&[ParkedSlotLayout]>,
        key_of: impl Fn(&T) -> u64,
        slot_of: impl Fn(&T) -> SlotId,
        set_slot: impl Fn(&mut T, SlotId),
    ) -> (SlotId, bool) {
        let len = nodes.len();
        debug_assert!(len > 0 && styles.len() == len && child_ends.len() == len);
        const STACK_DIRTY_WORDS: usize = 32;
        const STACK_DIRTY_NODES: usize = STACK_DIRTY_WORDS * 64;
        let mut dirty_stack = [0u64; STACK_DIRTY_WORDS];
        let mut dirty_heap: Vec<u64> =
            if len > STACK_DIRTY_NODES { vec![0u64; len.div_ceil(64)] } else { Vec::new() };
        let dirty_words: &mut [u64] =
            if len > STACK_DIRTY_NODES { &mut dirty_heap } else { &mut dirty_stack };
        let mut m_cursor = measures.len();
        for k in (0..len).rev() {
            let child_mark = self.begin_children();
            let c_start = if k == 0 { 0 } else { child_ends[k - 1] as usize };
            let mut children_dirty = false;
            for &c in &children[c_start..child_ends[k] as usize] {
                let ci = c as usize;
                self.push_child(slot_of(&nodes[ci]));
                if (dirty_words[ci >> 6] & (1u64 << (ci & 63))) != 0 {
                    children_dirty = true;
                }
            }
            let measure = if m_cursor > 0 && measures[m_cursor - 1].0 as usize == k {
                m_cursor -= 1;
                Some(measures[m_cursor].1)
            } else {
                None
            };
            let warm = warm_layouts.map(|w| &w[k]);
            let (slot, dirty) = self.reconcile_node(
                key_of(&nodes[k]),
                None,
                node_idx_base + k as u32,
                styles[k].clone(),
                measure,
                child_mark,
                children_dirty,
                ReconcileMode::Parked(warm),
            );
            set_slot(&mut nodes[k], slot);
            if dirty {
                dirty_words[k >> 6] |= 1u64 << (k & 63);
            }
        }
        (slot_of(&nodes[0]), (dirty_words[0] & 1) != 0)
    }

}
