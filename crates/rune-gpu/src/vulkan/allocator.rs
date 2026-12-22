//! Custom two-tier Vulkan memory allocator (zero `gpu-allocator` dependency).
//!
//! - **Tier 1 (`< 256 KiB`):** O(1) TLSF slabs keyed by `(memory_type_index, linear, host_mapped)`,
//!   scanned lowest-address-first; empty slabs immediately call `vkUnmapMemory` + `vkFreeMemory`
//!   outside the allocator mutex.
//! - **Tier 2 (`>= 256 KiB`):** Dedicated `VkMemoryDedicatedAllocateInfo` allocations capped at
//!   `min(maxMemAlloc / 8, 512)` host buffers and `min(maxMemAlloc / 4, 1024)` device images.
//! - **Global `maxMemoryAllocationCount` budget & RAII rollback (P1-7):** Every raw
//!   `vkAllocateMemory` call (all sizes) reserves a global slot and uses an RAII guard so any
//!   post-allocation error frees the `VkDeviceMemory` cleanly.
//! - **Non-coherent atom alignment & error propagation (P1-6):** Flush/invalidate ranges align to
//!   `nonCoherentAtomSize`, clamp strictly to the backing `VkDeviceMemory` size, and propagate
//!   Vulkan errors.

use core::ptr::NonNull;
use core::sync::atomic::{AtomicU32, Ordering};
use std::sync::Mutex;

use rune_core::FxHashMap;
use super::vk_ffi as vk;

use super::{VulkanError, lock_unpoison};

pub const DEDICATED_THRESHOLD: u64 = 256 * 1024;
pub const MAX_DEDICATED_HOST_BUFFERS: u32 = 512;
pub const MAX_DEDICATED_DEVICE_IMAGES: u32 = 1024;

const GPU_ONLY_SLAB_SIZE: u64 = 4 * 1024 * 1024;
const HOST_SLAB_SIZE: u64 = 4 * 1024 * 1024;
const TLSF_MIN_BLOCK: u64 = 256;
const TLSF_SL_BITS: u32 = 4;
const TLSF_SL_COUNT: usize = 1 << TLSF_SL_BITS;
const TLSF_FL_SHIFT: u32 = 8;
const TLSF_FL_COUNT: usize = 24;

#[must_use]
pub const fn dedicated_host_buffer_cap(max_memory_allocation_count: u32) -> u32 {
    let quota = max_memory_allocation_count / 8;
    if quota < MAX_DEDICATED_HOST_BUFFERS { quota } else { MAX_DEDICATED_HOST_BUFFERS }
}

#[must_use]
pub const fn dedicated_device_image_cap(max_memory_allocation_count: u32) -> u32 {
    let quota = max_memory_allocation_count / 4;
    if quota < MAX_DEDICATED_DEVICE_IMAGES { quota } else { MAX_DEDICATED_DEVICE_IMAGES }
}

/// Computes an atom-aligned `(offset, size)` pair clamped strictly within `backing_size`
/// (returning `vk::WHOLE_SIZE` when the aligned end reaches or exceeds `backing_size`).
#[must_use]
pub fn compute_non_coherent_range(
    alloc_offset: u64,
    backing_size: u64,
    rel_offset: u64,
    len: u64,
    atom: u64,
) -> (u64, u64) {
    if backing_size == 0 {
        return (0, 0);
    }
    let atom = atom.max(1);
    let raw_start = alloc_offset.saturating_add(rel_offset);
    let abs_start = raw_start.min(backing_size - 1);
    let aligned_start = (abs_start / atom) * atom;
    let abs_end = raw_start.saturating_add(len).min(backing_size);
    let aligned_end = abs_end.div_ceil(atom).saturating_mul(atom);
    if aligned_end >= backing_size || aligned_end <= aligned_start {
        (aligned_start, vk::WHOLE_SIZE)
    } else {
        (aligned_start, aligned_end - aligned_start)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MemoryClass { GpuOnly, Transient, HostUpload, HostReadback }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AllocationKind { Buffer(vk::Buffer), Image(vk::Image) }

impl AllocationKind {
    #[inline]
    const fn is_linear(self) -> bool { matches!(self, Self::Buffer(_)) }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AllocatorStats {
    pub live_slabs: usize,
    pub slab_bytes_allocated: u64,
    pub slab_bytes_used: u64,
    pub dedicated_host_buffers: u32,
    pub dedicated_device_images: u32,
    pub dedicated_bytes: u64,
    pub live_vk_allocations: u32,
}

/// Pure-Rust O(1) Two-Level Segregated Fit (TLSF) suballocator over a contiguous byte range.
#[derive(Debug)]
pub struct TlsfPool {
    capacity: u64,
    used_bytes: u64,
    live_count: u32,
    next_generation: u64,
    fl_bitmap: u32,
    sl_bitmaps: [u16; TLSF_FL_COUNT],
    heads: [[Option<u32>; TLSF_SL_COUNT]; TLSF_FL_COUNT],
    blocks: Vec<TlsfBlock>,
    free_slots: Vec<u32>,
}

#[derive(Clone, Copy, Debug)]
struct TlsfBlock {
    offset: u64,
    size: u64,
    generation: u64,
    free: bool,
    prev_phys: Option<u32>,
    next_phys: Option<u32>,
    prev_free: Option<u32>,
    next_free: Option<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TlsfAlloc {
    pub block_index: u32,
    pub(crate) generation: u64,
    pub offset: u64,
    pub size: u64,
}

impl TlsfPool {
    #[must_use]
    pub fn new(capacity: u64) -> Self {
        let mut pool = Self {
            capacity,
            used_bytes: 0,
            live_count: 0,
            next_generation: 1,
            fl_bitmap: 0,
            sl_bitmaps: [0; TLSF_FL_COUNT],
            heads: [[None; TLSF_SL_COUNT]; TLSF_FL_COUNT],
            blocks: Vec::with_capacity(16),
            free_slots: Vec::new(),
        };
        if capacity >= TLSF_MIN_BLOCK {
            let idx = pool.alloc_slot(TlsfBlock {
                offset: 0,
                size: capacity,
                generation: 0,
                free: true,
                prev_phys: None,
                next_phys: None,
                prev_free: None,
                next_free: None,
            });
            pool.insert_free(idx);
        }
        pool
    }

    #[must_use] pub const fn capacity(&self) -> u64 { self.capacity }
    #[must_use] pub const fn used_bytes(&self) -> u64 { self.used_bytes }
    #[must_use] pub const fn is_empty(&self) -> bool { self.live_count == 0 }

    pub fn allocate(&mut self, size: u64, align: u64) -> Option<TlsfAlloc> {
        let align = align.max(TLSF_MIN_BLOCK).checked_next_power_of_two()?;
        let req_size = align_up(size.max(TLSF_MIN_BLOCK), TLSF_MIN_BLOCK)?;
        let search_size = if align > TLSF_MIN_BLOCK {
            req_size.checked_add(align - TLSF_MIN_BLOCK)?
        } else {
            req_size
        };

        let block_idx = self.find_suitable_block(search_size)?;
        let orig_offset = self.blocks[block_idx as usize].offset;
        let orig_size = self.blocks[block_idx as usize].size;
        let aligned_offset = align_up(orig_offset, align)?;
        let prefix = aligned_offset.checked_sub(orig_offset)?;
        orig_size.checked_sub(prefix)?.checked_sub(req_size)?;
        self.remove_free(block_idx);

        let target_idx = if prefix >= TLSF_MIN_BLOCK {
            let next_phys = self.blocks[block_idx as usize].next_phys;
            let body_idx = self.alloc_slot(TlsfBlock {
                offset: aligned_offset,
                size: orig_size - prefix,
                generation: 0,
                free: false,
                prev_phys: Some(block_idx),
                next_phys,
                prev_free: None,
                next_free: None,
            });
            if let Some(np) = next_phys {
                self.blocks[np as usize].prev_phys = Some(body_idx);
            }
            self.blocks[block_idx as usize].size = prefix;
            self.blocks[block_idx as usize].next_phys = Some(body_idx);
            self.blocks[block_idx as usize].free = true;
            self.insert_free(block_idx);
            body_idx
        } else {
            self.blocks[block_idx as usize].free = false;
            block_idx
        };

        let body_size = self.blocks[target_idx as usize].size;
        let body_offset = self.blocks[target_idx as usize].offset;
        let remainder = body_size.checked_sub(req_size)?;
        if remainder >= TLSF_MIN_BLOCK {
            let next_phys = self.blocks[target_idx as usize].next_phys;
            let rem_idx = self.alloc_slot(TlsfBlock {
                offset: body_offset + req_size,
                size: remainder,
                generation: 0,
                free: true,
                prev_phys: Some(target_idx),
                next_phys,
                prev_free: None,
                next_free: None,
            });
            if let Some(np) = next_phys {
                self.blocks[np as usize].prev_phys = Some(rem_idx);
            }
            self.blocks[target_idx as usize].size = req_size;
            self.blocks[target_idx as usize].next_phys = Some(rem_idx);
            self.insert_free(rem_idx);
        }

        let final_size = self.blocks[target_idx as usize].size;
        let generation = self.next_generation;
        self.next_generation = generation.wrapping_add(1).max(1);
        self.blocks[target_idx as usize].generation = generation;
        self.used_bytes += final_size;
        self.live_count += 1;
        Some(TlsfAlloc { block_index: target_idx, generation, offset: body_offset, size: final_size })
    }

    /// Frees a previously allocated block, ignoring out-of-bounds, stale, or mismatched handles.
    pub fn free(&mut self, alloc: TlsfAlloc) {
        let mut idx = alloc.block_index;
        let Some(b) = self.blocks.get_mut(idx as usize) else { return; };
        if b.free || b.generation != alloc.generation || b.offset != alloc.offset || b.size != alloc.size {
            return;
        }
        let size = b.size;
        b.free = true;
        b.generation = 0;
        self.used_bytes = self.used_bytes.saturating_sub(size);
        self.live_count = self.live_count.saturating_sub(1);

        if let Some(ni) = self.blocks[idx as usize].next_phys.filter(|&n| self.blocks[n as usize].free) {
            self.remove_free(ni);
            let nn = self.blocks[ni as usize].next_phys;
            self.blocks[idx as usize].size += self.blocks[ni as usize].size;
            self.blocks[idx as usize].next_phys = nn;
            if let Some(n) = nn { self.blocks[n as usize].prev_phys = Some(idx); }
            self.free_slots.push(ni);
        }
        if let Some(pi) = self.blocks[idx as usize].prev_phys.filter(|&p| self.blocks[p as usize].free) {
            self.remove_free(pi);
            let cn = self.blocks[idx as usize].next_phys;
            self.blocks[pi as usize].size += self.blocks[idx as usize].size;
            self.blocks[pi as usize].next_phys = cn;
            if let Some(n) = cn { self.blocks[n as usize].prev_phys = Some(pi); }
            self.free_slots.push(idx);
            idx = pi;
        }
        self.blocks[idx as usize].free = true;
        self.insert_free(idx);
    }

    fn alloc_slot(&mut self, block: TlsfBlock) -> u32 {
        if let Some(slot) = self.free_slots.pop() {
            self.blocks[slot as usize] = block;
            slot
        } else {
            let slot = self.blocks.len() as u32;
            self.blocks.push(block);
            slot
        }
    }

    #[inline]
    fn mapping_insert(size: u64) -> (usize, usize) {
        let clamped = size.max(TLSF_MIN_BLOCK);
        let fl_raw = (63 - clamped.leading_zeros()).saturating_sub(TLSF_FL_SHIFT) as usize;
        if fl_raw >= TLSF_FL_COUNT {
            return (TLSF_FL_COUNT - 1, TLSF_SL_COUNT - 1);
        }
        let shift = (fl_raw as u32 + TLSF_FL_SHIFT).saturating_sub(TLSF_SL_BITS);
        let sl = ((clamped >> shift) as usize) & (TLSF_SL_COUNT - 1);
        (fl_raw, sl)
    }

    #[inline]
    fn mapping_search(size: u64) -> (usize, usize) {
        let clamped = size.max(TLSF_MIN_BLOCK);
        let fl_raw = (63 - clamped.leading_zeros()).saturating_sub(TLSF_FL_SHIFT);
        let round = (1u64 << (fl_raw + TLSF_FL_SHIFT).saturating_sub(TLSF_SL_BITS)).saturating_sub(1);
        Self::mapping_insert(clamped.saturating_add(round))
    }

    fn find_suitable_block(&self, size: u64) -> Option<u32> {
        const TOP_FL: usize = TLSF_FL_COUNT - 1;
        const TOP_SL: usize = TLSF_SL_COUNT - 1;
        let (mut fl, sl) = Self::mapping_search(size);
        let sl_map = self.sl_bitmaps[fl] & (!0u16 << sl);
        if sl_map != 0 {
            let chosen_sl = sl_map.trailing_zeros() as usize;
            return if fl == TOP_FL && chosen_sl == TOP_SL {
                self.find_in_bucket(TOP_FL, TOP_SL, size)
            } else {
                self.heads[fl][chosen_sl]
            };
        }
        let fl_map = self.fl_bitmap & (!0u32).checked_shl((fl + 1) as u32).unwrap_or(0);
        if fl_map == 0 {
            let (efl, esl) = Self::mapping_insert(size);
            return self.find_in_bucket(efl, esl, size);
        }
        fl = fl_map.trailing_zeros() as usize;
        self.heads[fl][self.sl_bitmaps[fl].trailing_zeros() as usize]
    }

    fn find_in_bucket(&self, fl: usize, sl: usize, min_size: u64) -> Option<u32> {
        let mut cur = self.heads[fl][sl];
        while let Some(idx) = cur {
            let block = &self.blocks[idx as usize];
            if block.size >= min_size {
                return Some(idx);
            }
            cur = block.next_free;
        }
        None
    }

    fn insert_free(&mut self, idx: u32) {
        let (fl, sl) = Self::mapping_insert(self.blocks[idx as usize].size);
        let head = self.heads[fl][sl];
        self.blocks[idx as usize].prev_free = None;
        self.blocks[idx as usize].next_free = head;
        if let Some(h) = head { self.blocks[h as usize].prev_free = Some(idx); }
        self.heads[fl][sl] = Some(idx);
        self.fl_bitmap |= 1u32 << fl;
        self.sl_bitmaps[fl] |= 1u16 << sl;
    }

    fn remove_free(&mut self, idx: u32) {
        let (fl, sl) = Self::mapping_insert(self.blocks[idx as usize].size);
        let (prev, next) = (self.blocks[idx as usize].prev_free, self.blocks[idx as usize].next_free);
        if let Some(p) = prev { self.blocks[p as usize].next_free = next; } else { self.heads[fl][sl] = next; }
        if let Some(n) = next { self.blocks[n as usize].prev_free = prev; }
        self.blocks[idx as usize].prev_free = None;
        self.blocks[idx as usize].next_free = None;
        if self.heads[fl][sl].is_none() {
            self.sl_bitmaps[fl] &= !(1u16 << sl);
            if self.sl_bitmaps[fl] == 0 { self.fl_bitmap &= !(1u32 << fl); }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct SlabPoolKey {
    memory_type_index: u32,
    linear: bool,
    host_mapped: bool,
}

struct Slab {
    id: u64,
    memory: vk::DeviceMemory,
    mapped_ptr: Option<NonNull<u8>>,
    is_coherent: bool,
    pool: TlsfPool,
}

// SAFETY: `mapped_ptr` points to persistently mapped Vulkan memory whose disjoint subranges are
// synchronized via `VulkanAllocator`'s mutex and resource ownership.
unsafe impl Send for Slab {}

/// RAII rollback guard for a freshly allocated raw `VkDeviceMemory` + global slot.
struct RawMemoryGuard<'a> {
    raw: &'a vk::Device,
    live_counter: &'a AtomicU32,
    memory: vk::DeviceMemory,
    was_mapped: bool,
    armed: bool,
}

impl RawMemoryGuard<'_> {
    fn disarm(mut self) -> vk::DeviceMemory {
        self.armed = false;
        self.memory
    }
}

impl Drop for RawMemoryGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            if self.was_mapped {
                // SAFETY: `memory` failed post-alloc registration and has no live users.
                unsafe { self.raw.unmap_memory(self.memory) };
            }
            // SAFETY: `memory` is unbound and freed on rollback.
            unsafe { self.raw.free_memory(self.memory) };
            release_slot(self.live_counter);
        }
    }
}

struct FreedMemory {
    memory: vk::DeviceMemory,
    was_mapped: bool,
}

impl FreedMemory {
    fn destroy(self, raw: &vk::Device, live_counter: &AtomicU32) {
        if self.was_mapped {
            // SAFETY: `memory` has zero live suballocations referencing its mapped pointer.
            unsafe { raw.unmap_memory(self.memory) };
        }
        // SAFETY: `memory` is unbound and freed strictly outside allocator locks.
        unsafe { raw.free_memory(self.memory) };
        release_slot(live_counter);
    }
}

#[derive(Clone, Copy, Debug)]
enum BackingKind {
    Slab { key: SlabPoolKey, slab_id: u64, tlsf: TlsfAlloc },
    Dedicated { reserved_host_slot: bool, reserved_image_slot: bool },
}

#[derive(Debug)]
pub struct VulkanAllocation {
    memory: vk::DeviceMemory,
    offset: u64,
    size: u64,
    backing_size: u64,
    mapped_ptr: Option<NonNull<u8>>,
    is_coherent: bool,
    backing: BackingKind,
}

// SAFETY: `mapped_ptr` points to a disjoint subrange or dedicated mapping owned by this handle.
unsafe impl Send for VulkanAllocation {}
// SAFETY: Read-only metadata access is thread-safe; CPU data access is guarded by `BufferMapState`.
unsafe impl Sync for VulkanAllocation {}

impl VulkanAllocation {
    #[must_use] pub const fn memory(&self) -> vk::DeviceMemory { self.memory }
    #[must_use] pub const fn offset(&self) -> u64 { self.offset }
    #[must_use] pub const fn size(&self) -> u64 { self.size }
    #[must_use] pub const fn backing_size(&self) -> u64 { self.backing_size }
    #[must_use] pub const fn mapped_ptr(&self) -> Option<NonNull<u8>> { self.mapped_ptr }
    #[must_use] pub const fn is_coherent(&self) -> bool { self.is_coherent }
    #[must_use] pub const fn is_dedicated(&self) -> bool { matches!(self.backing, BackingKind::Dedicated { .. }) }
}

struct AllocatorState {
    next_slab_id: u64,
    pools: FxHashMap<SlabPoolKey, Vec<Slab>>,
    dedicated_bytes: u64,
}

pub struct VulkanAllocator {
    mem_props: vk::PhysicalDeviceMemoryProperties,
    non_coherent_atom_size: u64,
    supports_dedicated: bool,
    max_memory_allocations: u32,
    live_vk_allocations: AtomicU32,
    dedicated_host_buffers: AtomicU32,
    dedicated_host_buffer_cap: u32,
    dedicated_device_images: AtomicU32,
    dedicated_device_image_cap: u32,
    state: Mutex<AllocatorState>,
}

impl VulkanAllocator {
    #[must_use]
    pub fn new(
        mem_props: vk::PhysicalDeviceMemoryProperties,
        non_coherent_atom_size: u64,
        max_memory_allocation_count: u32,
        supports_dedicated: bool,
    ) -> Self {
        let max_alloc = max_memory_allocation_count.max(1);
        Self {
            mem_props,
            non_coherent_atom_size: non_coherent_atom_size.max(1),
            supports_dedicated,
            max_memory_allocations: max_alloc,
            live_vk_allocations: AtomicU32::new(0),
            dedicated_host_buffers: AtomicU32::new(0),
            dedicated_host_buffer_cap: dedicated_host_buffer_cap(max_alloc),
            dedicated_device_images: AtomicU32::new(0),
            dedicated_device_image_cap: dedicated_device_image_cap(max_alloc),
            state: Mutex::new(AllocatorState { next_slab_id: 1, pools: FxHashMap::default(), dedicated_bytes: 0 }),
        }
    }

    #[inline] #[must_use]
    pub(crate) const fn non_coherent_atom_size(&self) -> u64 { self.non_coherent_atom_size }

    pub fn find_memory_type(&self, type_bits: u32, class: MemoryClass) -> Option<(u32, bool)> {
        let types = self.mem_props.memory_types_as_slice();
        let (none, dev, lazy) = (vk::MemoryPropertyFlags::empty(), vk::MemoryPropertyFlags::DEVICE_LOCAL, vk::MemoryPropertyFlags::LAZILY_ALLOCATED);
        let (vis, coh, cached) = (vk::MemoryPropertyFlags::HOST_VISIBLE, vk::MemoryPropertyFlags::HOST_COHERENT, vk::MemoryPropertyFlags::HOST_CACHED);
        let pick = |req: vk::MemoryPropertyFlags, pref: vk::MemoryPropertyFlags, forbid: vk::MemoryPropertyFlags| {
            let mut fallback = None;
            for (idx, ty) in types.iter().enumerate() {
                if (type_bits & (1u32 << idx)) == 0 || !ty.property_flags.contains(req) || ty.property_flags.intersects(forbid) { continue; }
                let coherent = ty.property_flags.contains(coh);
                if ty.property_flags.contains(pref) { return Some((idx as u32, coherent)); }
                fallback.get_or_insert((idx as u32, coherent));
            }
            fallback
        };
        match class {
            MemoryClass::GpuOnly => pick(dev, dev, lazy).or_else(|| pick(none, none, lazy)),
            MemoryClass::Transient => pick(dev | lazy, dev | lazy, none)
                .or_else(|| pick(lazy, lazy, none))
                .or_else(|| pick(dev, dev, none))
                .or_else(|| pick(none, none, none)),
            MemoryClass::HostUpload => pick(vis, coh, lazy),
            MemoryClass::HostReadback => pick(vis, cached | coh, lazy).or_else(|| pick(vis, cached, lazy)),
        }
    }

    /// # Safety
    /// `raw` must wrap the live `VkDevice` that owns this allocator and outlives the allocation.
    pub(crate) unsafe fn allocate(
        &self, raw: &vk::Device, reqs: vk::MemoryRequirements, class: MemoryClass, kind: AllocationKind,
    ) -> Result<VulkanAllocation, VulkanError> {
        let (memory_type_index, is_coherent) = self
            .find_memory_type(reqs.memory_type_bits, class)
            .ok_or(VulkanError::Unsupported("no compatible Vulkan memory type"))?;
        let wants_map = matches!(class, MemoryClass::HostUpload | MemoryClass::HostReadback);
        let size = reqs.size.max(1);
        let align = reqs.alignment.max(1);
        let slab_cap = if wants_map { HOST_SLAB_SIZE } else { GPU_ONLY_SLAB_SIZE };

        let large_host_buf = wants_map && matches!(kind, AllocationKind::Buffer(_)) && size >= DEDICATED_THRESHOLD;
        let large_dev_img = !wants_map && matches!(kind, AllocationKind::Image(_)) && size >= DEDICATED_THRESHOLD;

        if self.supports_dedicated && (large_host_buf || large_dev_img) {
            let (counter, cap) = if large_host_buf {
                (&self.dedicated_host_buffers, self.dedicated_host_buffer_cap)
            } else {
                (&self.dedicated_device_images, self.dedicated_device_image_cap)
            };
            if try_reserve_slot(counter, cap) {
                match self.alloc_dedicated(
                    raw, size, memory_type_index, is_coherent, wants_map, Some(kind),
                    large_host_buf, large_dev_img,
                ) {
                    Ok(alloc) => return Ok(alloc),
                    Err(_) => release_slot(counter),
                }
            }
        }

        if size > slab_cap / 2 {
            return self.alloc_dedicated(
                raw, size, memory_type_index, is_coherent, wants_map,
                self.supports_dedicated.then_some(kind), false, false,
            );
        }

        // Tier 1: scan existing slabs lowest-address-first (ascending creation order).
        let key = SlabPoolKey { memory_type_index, linear: kind.is_linear(), host_mapped: wants_map };
        {
            let mut state = lock_unpoison(&self.state);
            if let Some(slabs) = state.pools.get_mut(&key) {
                for slab in slabs.iter_mut() {
                    if let Some(tlsf) = slab.pool.allocate(size, align) {
                        let mapped_ptr = slab.mapped_ptr.map(|base| {
                            // SAFETY: `tlsf.offset + tlsf.size <= slab.pool.capacity()`.
                            unsafe { NonNull::new_unchecked(base.as_ptr().add(tlsf.offset as usize)) }
                        });
                        return Ok(VulkanAllocation {
                            memory: slab.memory,
                            offset: tlsf.offset,
                            size: tlsf.size,
                            backing_size: slab.pool.capacity(),
                            mapped_ptr,
                            is_coherent: slab.is_coherent,
                            backing: BackingKind::Slab { key, slab_id: slab.id, tlsf },
                        });
                    }
                }
            }
        }

        // Allocate fresh slab under global allocation budget with RAII rollback guard.
        let (guard, mapped_ptr) = self.alloc_raw_guarded(raw, slab_cap, memory_type_index, wants_map, None)?;
        let mut pool = TlsfPool::new(slab_cap);
        let tlsf = pool.allocate(size, align).ok_or(VulkanError::OutOfMemory)?;
        let sub_ptr = mapped_ptr.map(|base| {
            // SAFETY: `tlsf.offset + tlsf.size <= slab_cap` within `mapped_ptr`.
            unsafe { NonNull::new_unchecked(base.as_ptr().add(tlsf.offset as usize)) }
        });
        let memory = guard.disarm();

        let mut state = lock_unpoison(&self.state);
        let slab_id = state.next_slab_id;
        state.next_slab_id += 1;
        state.pools.entry(key).or_default().push(Slab { id: slab_id, memory, mapped_ptr, is_coherent, pool });

        Ok(VulkanAllocation {
            memory,
            offset: tlsf.offset,
            size: tlsf.size,
            backing_size: slab_cap,
            mapped_ptr: sub_ptr,
            is_coherent,
            backing: BackingKind::Slab { key, slab_id, tlsf },
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn alloc_dedicated(
        &self, raw: &vk::Device, size: u64, memory_type_index: u32, is_coherent: bool,
        wants_map: bool, dedicated_kind: Option<AllocationKind>, reserved_host_slot: bool, reserved_image_slot: bool,
    ) -> Result<VulkanAllocation, VulkanError> {
        let (guard, mapped_ptr) = self.alloc_raw_guarded(raw, size, memory_type_index, wants_map, dedicated_kind)?;
        let memory = guard.disarm();
        lock_unpoison(&self.state).dedicated_bytes += size;
        Ok(VulkanAllocation {
            memory,
            offset: 0,
            size,
            backing_size: size,
            mapped_ptr,
            is_coherent,
            backing: BackingKind::Dedicated { reserved_host_slot, reserved_image_slot },
        })
    }

    fn alloc_raw_guarded<'a>(
        &'a self, raw: &'a vk::Device, size: u64, memory_type_index: u32, wants_map: bool, dedicated_kind: Option<AllocationKind>,
    ) -> Result<(RawMemoryGuard<'a>, Option<NonNull<u8>>), VulkanError> {
        if !try_reserve_slot(&self.live_vk_allocations, self.max_memory_allocations) {
            return Err(VulkanError::OutOfMemory);
        }
        let mut dedicated_info = dedicated_kind.map(|k| match k {
            AllocationKind::Buffer(buf) => vk::MemoryDedicatedAllocateInfo { buffer: buf, ..Default::default() },
            AllocationKind::Image(img) => vk::MemoryDedicatedAllocateInfo { image: img, ..Default::default() },
        });
        let mut alloc_info = vk::MemoryAllocateInfo {
            allocation_size: size,
            memory_type_index,
            ..Default::default()
        };
        if let Some(ref mut d) = dedicated_info {
            // SAFETY: both structs have Vulkan headers and stay live across `vkAllocateMemory`.
            unsafe { vk::push_next(&mut alloc_info, d) };
        }
        // SAFETY: `alloc_info` uses a validated memory type index and positive size.
        let memory = match unsafe { raw.allocate_memory(&alloc_info) } {
            Ok(m) => m,
            Err(err) => {
                release_slot(&self.live_vk_allocations);
                return Err(VulkanError::from_vk("vkAllocateMemory", err));
            }
        };
        let mut guard = RawMemoryGuard { raw, live_counter: &self.live_vk_allocations, memory, was_mapped: false, armed: true };
        let mapped_ptr = if wants_map {
            // SAFETY: `memory` belongs to a `HOST_VISIBLE` memory type and is mapped once.
            let ptr = unsafe { raw.map_memory(memory, 0, size, vk::MemoryMapFlags::empty()) }
                .map_err(|e| VulkanError::from_vk("vkMapMemory", e))?;
            guard.was_mapped = true;
            NonNull::new(ptr.cast::<u8>())
        } else {
            None
        };
        Ok((guard, mapped_ptr))
    }

    /// # Safety
    /// `raw` must wrap the live `VkDevice` that created `allocation`, and `allocation` must be idle.
    pub(crate) unsafe fn free(&self, raw: &vk::Device, allocation: VulkanAllocation) {
        let freed: Option<FreedMemory> = match allocation.backing {
            BackingKind::Dedicated { reserved_host_slot, reserved_image_slot } => {
                if reserved_host_slot { release_slot(&self.dedicated_host_buffers); }
                if reserved_image_slot { release_slot(&self.dedicated_device_images); }
                let mut state = lock_unpoison(&self.state);
                state.dedicated_bytes = state.dedicated_bytes.saturating_sub(allocation.size);
                Some(FreedMemory { memory: allocation.memory, was_mapped: allocation.mapped_ptr.is_some() })
            }
            BackingKind::Slab { key, slab_id, tlsf } => {
                let mut state = lock_unpoison(&self.state);
                state.pools.get_mut(&key).and_then(|slabs| {
                    let pos = slabs.iter().position(|s| s.id == slab_id)?;
                    slabs[pos].pool.free(tlsf);
                    slabs[pos].pool.is_empty().then(|| {
                        let removed = slabs.remove(pos);
                        FreedMemory { memory: removed.memory, was_mapped: removed.mapped_ptr.is_some() }
                    })
                })
            }
        };
        if let Some(mem) = freed {
            mem.destroy(raw, &self.live_vk_allocations);
        }
    }

    /// # Safety
    /// `raw` must wrap the live `VkDevice` owning `alloc`, and `alloc` must remain mapped.
    pub(crate) unsafe fn flush_range(&self, raw: &vk::Device, alloc: &VulkanAllocation, rel_offset: u64, len: u64) -> Result<(), VulkanError> {
        if alloc.is_coherent || len == 0 { return Ok(()); }
        let (offset, size) = compute_non_coherent_range(alloc.offset, alloc.backing_size, rel_offset, len, self.non_coherent_atom_size);
        let range = vk::MappedMemoryRange { memory: alloc.memory, offset, size, ..Default::default() };
        // SAFETY: `alloc.memory` is persistently mapped and `(offset, size)` is atom-aligned and clamped.
        unsafe { raw.flush_mapped_memory_ranges(&[range]) }
            .map_err(|e| VulkanError::from_vk("vkFlushMappedMemoryRanges", e))
    }

    /// # Safety
    /// `raw` must wrap the live `VkDevice` owning `alloc`, and `alloc` must remain mapped.
    pub(crate) unsafe fn invalidate_range(&self, raw: &vk::Device, alloc: &VulkanAllocation, rel_offset: u64, len: u64) -> Result<(), VulkanError> {
        if alloc.is_coherent || len == 0 { return Ok(()); }
        let (offset, size) = compute_non_coherent_range(alloc.offset, alloc.backing_size, rel_offset, len, self.non_coherent_atom_size);
        let range = vk::MappedMemoryRange { memory: alloc.memory, offset, size, ..Default::default() };
        // SAFETY: `alloc.memory` is persistently mapped and `(offset, size)` is atom-aligned and clamped.
        unsafe { raw.invalidate_mapped_memory_ranges(&[range]) }
            .map_err(|e| VulkanError::from_vk("vkInvalidateMappedMemoryRanges", e))
    }

    #[must_use]
    pub fn stats(&self) -> AllocatorStats {
        let state = lock_unpoison(&self.state);
        let (mut live_slabs, mut slab_bytes_allocated, mut slab_bytes_used) = (0, 0, 0);
        for slabs in state.pools.values() {
            for slab in slabs {
                live_slabs += 1;
                slab_bytes_allocated += slab.pool.capacity();
                slab_bytes_used += slab.pool.used_bytes();
            }
        }
        AllocatorStats {
            live_slabs,
            slab_bytes_allocated,
            slab_bytes_used,
            dedicated_host_buffers: self.dedicated_host_buffers.load(Ordering::Relaxed),
            dedicated_device_images: self.dedicated_device_images.load(Ordering::Relaxed),
            dedicated_bytes: state.dedicated_bytes,
            live_vk_allocations: self.live_vk_allocations.load(Ordering::Relaxed),
        }
    }

    pub(crate) fn destroy_all(&self, raw: &vk::Device) {
        let to_free: Vec<FreedMemory> = {
            let mut state = lock_unpoison(&self.state);
            state.pools.drain().flat_map(|(_, slabs)| slabs).map(|s| FreedMemory {
                memory: s.memory,
                was_mapped: s.mapped_ptr.is_some(),
            }).collect()
        };
        for mem in to_free {
            mem.destroy(raw, &self.live_vk_allocations);
        }
    }
}

#[inline]
pub(crate) fn align_up(value: u64, align: u64) -> Option<u64> {
    if !align.is_power_of_two() {
        return None;
    }
    value.checked_add(align - 1).map(|v| v & !(align - 1))
}

pub(crate) fn try_reserve_slot(counter: &AtomicU32, cap: u32) -> bool {
    let mut cur = counter.load(Ordering::Relaxed);
    while cur < cap {
        match counter.compare_exchange_weak(cur, cur + 1, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => return true,
            Err(obs) => cur = obs,
        }
    }
    false
}

pub(crate) fn release_slot(counter: &AtomicU32) {
    let mut cur = counter.load(Ordering::Relaxed);
    while let Some(next) = cur.checked_sub(1) {
        match counter.compare_exchange_weak(cur, next, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => return,
            Err(obs) => cur = obs,
        }
    }
    debug_assert!(false, "allocation slot counter underflow");
}

#[cfg(test)]
#[path = "allocator_tests.rs"]
mod tests;