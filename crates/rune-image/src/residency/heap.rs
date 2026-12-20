//! Dense slot arena and contiguous indexed binary min-heap backing [`super::BudgetCoordinator`]'s
//! `Resident` and `Volatile` LRU sets.

use rune_core::FxHashMap;

use super::{HeadKey, HeadRecord};

/// Total ordering key `(last_touch, source_id, scope)` shared by both residency LRU heaps.
pub(super) type LruKey = (u64, u64, u64);

/// Sentinel [`HeadRecord::heap_pos`] indicating that a record is not currently in either LRU heap.
pub(super) const NO_HEAP: u32 = u32::MAX;

#[inline]
fn to_u32(len: usize, msg: &'static str) -> u32 {
    let idx = u32::try_from(len).expect(msg);
    assert!(idx != NO_HEAP, "{msg}");
    idx
}

/// Dense slot arena mapping each live [`HeadKey`] to a stable `u32` slot index until removed.
///
/// Freed slots are recycled via a LIFO free list so steady-state eviction and registration reuse
/// slot storage without growing `slots`.
#[derive(Default)]
pub(super) struct HeadArena {
    slots: Vec<Option<(HeadKey, HeadRecord)>>,
    free: Vec<u32>,
    index: FxHashMap<HeadKey, u32>,
}

impl HeadArena {
    #[inline]
    pub(super) fn len(&self) -> usize {
        self.index.len()
    }

    #[inline]
    pub(super) fn slot_of(&self, key: &HeadKey) -> Option<u32> {
        self.index.get(key).copied()
    }

    #[inline]
    pub(super) fn get(&self, key: &HeadKey) -> Option<&HeadRecord> {
        let slot = self.slot_of(key)?;
        self.get_slot_opt(slot)
    }

    #[inline]
    pub(super) fn get_mut(&mut self, key: &HeadKey) -> Option<&mut HeadRecord> {
        let slot = self.slot_of(key)?;
        self.slots.get_mut(slot as usize)?.as_mut().map(|(_, rec)| rec)
    }

    #[inline]
    pub(super) fn slot_entry(&self, slot: u32) -> &(HeadKey, HeadRecord) {
        self.slots[slot as usize].as_ref().expect("live residency head slot")
    }

    #[inline]
    pub(super) fn slot_entry_mut(&mut self, slot: u32) -> &mut (HeadKey, HeadRecord) {
        self.slots[slot as usize].as_mut().expect("live residency head slot")
    }

    #[inline]
    pub(super) fn get_slot(&self, slot: u32) -> &HeadRecord {
        &self.slot_entry(slot).1
    }

    #[inline]
    pub(super) fn get_slot_opt(&self, slot: u32) -> Option<&HeadRecord> {
        self.slots.get(slot as usize)?.as_ref().map(|(_, rec)| rec)
    }

    #[inline]
    pub(super) fn get_slot_mut(&mut self, slot: u32) -> &mut HeadRecord {
        &mut self.slot_entry_mut(slot).1
    }

    #[inline]
    pub(super) fn set_heap_pos(&mut self, slot: u32, pos: u32) {
        self.get_slot_mut(slot).heap_pos = pos;
    }

    pub(super) fn insert(&mut self, key: HeadKey, rec: HeadRecord) -> u32 {
        debug_assert!(!self.index.contains_key(&key), "duplicate residency head key");
        let slot = if let Some(free_slot) = self.free.pop() {
            self.slots[free_slot as usize] = Some((key, rec));
            free_slot
        } else {
            let slot = to_u32(self.slots.len(), "residency head arena overflow");
            self.slots.push(Some((key, rec)));
            slot
        };
        let prev = self.index.insert(key, slot);
        debug_assert!(prev.is_none(), "duplicate residency head key");
        slot
    }

    pub(super) fn remove_slot(&mut self, slot: u32) -> Option<(HeadKey, HeadRecord)> {
        let entry = self.slots.get_mut(slot as usize)?.take()?;
        let removed = self.index.remove(&entry.0);
        debug_assert_eq!(removed, Some(slot));
        self.free.push(slot);
        Some(entry)
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = (&HeadKey, &HeadRecord)> + '_ {
        self.slots.iter().flatten().map(|(key, rec)| (key, rec))
    }

    pub(super) fn clear(&mut self) {
        self.slots.clear();
        self.free.clear();
        self.index.clear();
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub(super) fn values_mut(&mut self) -> impl Iterator<Item = &mut HeadRecord> + '_ {
        self.slots.iter_mut().flatten().map(|(_, rec)| rec)
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub(super) fn drain_records(&mut self) -> impl Iterator<Item = HeadRecord> + '_ {
        self.free.clear();
        self.index.clear();
        self.slots.drain(..).flatten().map(|(_, rec)| rec)
    }
}

/// Contiguous binary min-heap storing `(LruKey, slot)` pairs with intrusive back-indices kept in
/// sync via `set_pos(slot, pos)` (using [`NO_HEAP`] on removal).
#[derive(Default)]
pub(super) struct IndexedMinHeap {
    entries: Vec<(LruKey, u32)>,
}

impl IndexedMinHeap {
    #[inline]
    pub(super) fn peek_slot(&self) -> Option<u32> {
        self.entries.first().map(|&(_, slot)| slot)
    }

    pub(super) fn push(&mut self, key: LruKey, slot: u32, set_pos: impl FnMut(u32, u32)) {
        let pos = to_u32(self.entries.len(), "residency LRU heap overflow");
        self.entries.push((key, slot));
        self.sift_up(pos, set_pos);
    }

    pub(super) fn pop(&mut self, set_pos: impl FnMut(u32, u32)) -> Option<(LruKey, u32)> {
        if self.entries.is_empty() {
            return None;
        }
        Some(self.remove_at(0, set_pos))
    }

    pub(super) fn remove(&mut self, pos: u32, set_pos: impl FnMut(u32, u32)) {
        if pos == NO_HEAP || (pos as usize) >= self.entries.len() {
            return;
        }
        let _removed = self.remove_at(pos, set_pos);
    }

    pub(super) fn update_key(&mut self, pos: u32, new_key: LruKey, set_pos: impl FnMut(u32, u32)) {
        if pos == NO_HEAP || (pos as usize) >= self.entries.len() {
            return;
        }
        let idx = pos as usize;
        let old_key = self.entries[idx].0;
        if new_key == old_key {
            return;
        }
        self.entries[idx].0 = new_key;
        if new_key < old_key {
            self.sift_up(pos, set_pos);
        } else {
            self.sift_down(pos, set_pos);
        }
    }

    pub(super) fn clear(&mut self) {
        self.entries.clear();
    }

    #[cfg(test)]
    pub(super) fn as_slice(&self) -> &[(LruKey, u32)] {
        &self.entries
    }

    fn remove_at(&mut self, pos: u32, mut set_pos: impl FnMut(u32, u32)) -> (LruKey, u32) {
        let idx = pos as usize;
        let removed = self.entries.swap_remove(idx);
        set_pos(removed.1, NO_HEAP);
        if idx < self.entries.len() {
            if self.entries[idx].0 < removed.0 {
                self.sift_up(pos, set_pos);
            } else {
                self.sift_down(pos, set_pos);
            }
        }
        removed
    }

    fn sift_up(&mut self, mut pos: u32, mut set_pos: impl FnMut(u32, u32)) {
        let entry = self.entries[pos as usize];
        while pos > 0 {
            let parent = (pos - 1) / 2;
            let moved = self.entries[parent as usize];
            if moved.0 <= entry.0 {
                break;
            }
            self.entries[pos as usize] = moved;
            set_pos(moved.1, pos);
            pos = parent;
        }
        self.entries[pos as usize] = entry;
        set_pos(entry.1, pos);
    }

    fn sift_down(&mut self, mut pos: u32, mut set_pos: impl FnMut(u32, u32)) {
        let len = self.entries.len();
        let entry = self.entries[pos as usize];
        loop {
            let Some(left) = pos.checked_mul(2).and_then(|v| v.checked_add(1)) else {
                break;
            };
            if (left as usize) >= len {
                break;
            }
            // `len <= u32::MAX` (enforced by `to_u32` in `push`), so `left < u32::MAX`.
            let right = left + 1;
            let smallest = if (right as usize) < len
                && self.entries[right as usize].0 < self.entries[left as usize].0
            {
                right
            } else {
                left
            };
            let moved = self.entries[smallest as usize];
            if entry.0 <= moved.0 {
                break;
            }
            self.entries[pos as usize] = moved;
            set_pos(moved.1, pos);
            pos = smallest;
        }
        self.entries[pos as usize] = entry;
        set_pos(entry.1, pos);
    }
}
