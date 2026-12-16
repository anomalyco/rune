//! Compaction of [`LayerSlabs`]: lowering spare slots, shrinking oversized GPU slabs
//! with hysteresis, and re-uploading the surviving CPU mirror bytes afterwards.

use std::cmp::Reverse;
use std::sync::Arc;

use super::{
    INITIAL_CAPACITY, LayerSlabs, PROJ_BYTES, SlabSlot, SlabStorage, next_slab_capacity,
    projection_offset, quad_offset,
};

impl LayerSlabs {
    /// Whether the allocated GPU slab exceeds [`INITIAL_CAPACITY`] and can shrink once spares compact.
    #[inline]
    pub(crate) fn capacity_exceeds_initial(&self) -> bool {
        matches!(&self.storage, SlabStorage::Allocated(alloc) if alloc.capacity > INITIAL_CAPACITY)
    }

    /// Moves a spare target's [`SlabSlot`] to a strictly lower free index; caller invalidates `slab_gen`.
    pub(crate) fn try_lower_slot(&mut self, slot: &mut SlabSlot) -> bool {
        if !Arc::ptr_eq(&self.pool, &slot.pool) {
            debug_assert!(false, "try_lower_slot called with a SlabSlot from another LayerSlabs");
            return false;
        }
        let new_index = {
            let mut st = self.pool.state.lock().unwrap_or_else(|e| e.into_inner());
            let Some(&Reverse(lowest)) = st.free.peek() else { return false };
            if lowest >= slot.index { return false; }
            st.free.pop(); st.free.push(Reverse(slot.index));
            lowest
        };
        self.reset_slot(slot.index); self.reset_slot(new_index);
        slot.index = new_index;
        true
    }

    /// Releases temporary CPU upload scratch while live targets remain resident, and shrinks
    /// oversized GPU slab buffers with 4× hysteresis (`highest_live_slot + 1 <= capacity / 4` and
    /// `capacity > INITIAL_CAPACITY`) down to `next_slab_capacity(needed * 2)` (2× headroom) when
    /// a live `device` is supplied. Returns `true` when GPU slabs were reallocated (bumping
    /// `generation` so surviving targets rebind and upload their surviving CPU mirror bytes).
    pub fn shrink_scratch(&mut self, device: Option<&rune_gpu::Device>) -> bool {
        let SlabStorage::Allocated(alloc) = &mut self.storage else {
            return false;
        };
        alloc.proj_upload = Vec::new();
        let Some(device) = device else {
            return false;
        };
        if alloc.capacity <= INITIAL_CAPACITY {
            return false;
        }
        let (needed, new_cap, free_sorted) = {
            let mut st = self.pool.state.lock().unwrap_or_else(|e| e.into_inner());
            let mut free_sorted: Vec<u32> = st.free.iter().map(|r| r.0).collect();
            rune_core::sort::sort_u32(&mut free_sorted);
            let mut hi = st.next;
            while hi > 0 && free_sorted.last() == Some(&(hi - 1)) {
                free_sorted.pop();
                hi -= 1;
            }
            if hi > alloc.capacity / 4 {
                return false;
            }
            let new_cap = next_slab_capacity(hi.saturating_mul(2));
            if new_cap >= alloc.capacity {
                return false;
            }
            st.next = hi;
            st.free = free_sorted.iter().copied().map(Reverse).collect();
            (hi, new_cap, free_sorted)
        };
        alloc.shrink(device, new_cap, needed, &free_sorted);
        self.generation = self.generation.wrapping_add(1);
        true
    }

    /// Writes dirty surviving projection and quad mirror bytes into the current GPU slabs via
    /// `staging` without advancing descriptor confirmation (`SlotSync` stays detached and
    /// fail-closed), then releases the temporary projection upload scratch buffer.
    pub fn upload_surviving(&mut self, staging: &rune_staging::Staging) {
        let SlabStorage::Allocated(alloc) = &mut self.storage else {
            return;
        };
        if let Some((lo, hi)) = alloc.proj_dirty.take() {
            let stride = alloc.proj_stride as usize;
            let count = (hi - lo + 1) as usize;
            let byte_len = count * stride;
            alloc.proj_upload.clear();
            alloc.proj_upload.resize(byte_len, 0);
            for slot in lo..=hi {
                let dst_off = (slot - lo) as usize * stride;
                alloc.proj_upload[dst_off..dst_off + PROJ_BYTES as usize]
                    .copy_from_slice(bytemuck::bytes_of(&alloc.proj_values[slot as usize]));
            }
            staging.write_buffer(
                &alloc.projection,
                projection_offset(lo, alloc.proj_stride),
                &alloc.proj_upload,
            );
            alloc.proj_upload = Vec::new();
        }
        if let Some((lo, hi)) = alloc.quad_dirty.take() {
            let slice: &[u8] = bytemuck::cast_slice(&alloc.quad_values[lo as usize..=hi as usize]);
            staging.write_buffer(&alloc.quad, quad_offset(lo), slice);
        }
    }
}
