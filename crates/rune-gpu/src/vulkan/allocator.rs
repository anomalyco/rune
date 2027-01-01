//! Custom two-tier Vulkan memory allocator (zero `gpu-allocator` dependency).
//!
//! - **Tier 1 (`< 256 KiB`):** O(1) TLSF slabs keyed by `(memory_type_index, linear, host_mapped)`,
//!   scanned lowest-address-first; empty slabs immediately call `vkUnmapMemory` + `vkFreeMemory`
//!   outside the allocator mutex.
//! - **Tier 2 (`>= 256 KiB`):** Dedicated `VkMemoryDedicatedAllocateInfo` allocations capped at
//!   `min(maxMemAlloc / 8, 512)` host buffers and `min(maxMemAlloc / 4, 1024)` device images.
//! - **Android sampled-image pool (`256 KiB..=2 MiB`):** `VK_IMAGE_TILING_OPTIMAL` sampled-only
//!   images (no render, transient, or storage usage) without a driver `VkMemoryDedicatedRequirements`
//!   preference/requirement share isolated `8 MiB` TLSF slabs (separate from linear buffers,
//!   satisfying `bufferImageGranularity`, and from general Tier-1 slabs). Up to
//!   `SAMPLED_IMAGE_SLABS_KEPT` empty slabs stay warm globally across memory types while active to
//!   avoid per-image `vkAllocateMemory`/`vkFreeMemory` churn while scrolling, trimming to 1 on soft
//!   trim and 0 on full rest or `OutOfMemory`.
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
use crate::types::{MemoryHints, TextureUsages};

mod sizing;
mod tlsf;
use sizing::SlabSizing;
#[cfg(test)]
use tlsf::{TLSF_FL_COUNT, TLSF_SL_COUNT};
pub use tlsf::{TlsfAlloc, TlsfPool};

pub const DEDICATED_THRESHOLD: u64 = 256 * 1024;
pub const MAX_DEDICATED_HOST_BUFFERS: u32 = 512;
pub const MAX_DEDICATED_DEVICE_IMAGES: u32 = 1024;

#[cfg(test)]
const GPU_ONLY_SLAB_SIZE: u64 = sizing::DEFAULT_MAX_SLAB_SIZE;
#[cfg(test)]
const HOST_SLAB_SIZE: u64 = sizing::DEFAULT_MAX_SLAB_SIZE;
/// Slab size for pooled Android sampled-only images (`256 KiB..=2 MiB`).
pub(crate) const SAMPLED_IMAGE_SLAB_SIZE: u64 = 8 * 1024 * 1024;
/// Largest sampled-only image (and alignment) routed into the shared `8 MiB` image pool.
pub(crate) const SAMPLED_IMAGE_POOL_MAX: u64 = 2 * 1024 * 1024;
/// Maximum empty sampled-image slabs kept warm globally across all memory types while active.
pub(crate) const SAMPLED_IMAGE_SLABS_KEPT: usize = 2;

const SAMPLED_ONLY_USAGES: TextureUsages = TextureUsages::TEXTURE_BINDING
    .union(TextureUsages::COPY_DST)
    .union(TextureUsages::COPY_SRC);

/// Returns `true` for images that are sampled and only populated or read via copies (no render,
/// transient, or storage usage).
#[inline]
#[must_use]
pub(crate) const fn is_sampled_only_usage(usage: TextureUsages) -> bool {
    usage.contains(TextureUsages::TEXTURE_BINDING) && SAMPLED_ONLY_USAGES.contains(usage)
}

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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum DedicatedRequirement {
    #[default]
    None,
    Preferred,
    Required,
}

impl DedicatedRequirement {
    #[inline]
    #[must_use]
    pub(crate) const fn from_vk(req: vk::MemoryDedicatedRequirements) -> Self {
        if req.requires_dedicated_allocation != vk::FALSE {
            Self::Required
        } else if req.prefers_dedicated_allocation != vk::FALSE {
            Self::Preferred
        } else {
            Self::None
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AllocStrategy {
    /// Driver requires a dedicated `VkDeviceMemory`; never fall back to a slab.
    RequiredDedicated,
    /// Prefer a dedicated `VkDeviceMemory` within the per-kind cap; fall back to `slab_cap` when
    /// the cap is full (or dedicated if `(size, align)` cannot fit in a fresh slab).
    PreferDedicated { host_buf: bool, dev_img: bool, slab_cap: u64 },
    /// Suballocate from a TLSF slab of `slab_cap` (or dedicated if it cannot fit in a fresh slab).
    Slab { slab_cap: u64, sampled_pool: bool },
}

#[allow(clippy::too_many_arguments)]
fn choose_strategy(
    size: u64,
    align: u64,
    wants_map: bool,
    kind: AllocationKind,
    allow_sampled_pool: bool,
    dedicated_req: DedicatedRequirement,
    supports_dedicated: bool,
    slab_sizing: SlabSizing,
) -> AllocStrategy {
    if supports_dedicated && dedicated_req == DedicatedRequirement::Required {
        return AllocStrategy::RequiredDedicated;
    }
    let is_image = matches!(kind, AllocationKind::Image(_));
    let sampled_pool = allow_sampled_pool
        && !wants_map
        && is_image
        && dedicated_req == DedicatedRequirement::None
        && size >= DEDICATED_THRESHOLD
        && size <= SAMPLED_IMAGE_POOL_MAX
        && align <= SAMPLED_IMAGE_POOL_MAX
        && tlsf::fits_in_fresh_slab(size, align, SAMPLED_IMAGE_SLAB_SIZE);
    let slab_cap = if sampled_pool {
        SAMPLED_IMAGE_SLAB_SIZE
    } else {
        slab_sizing.range(wants_map).max
    };
    if supports_dedicated && !sampled_pool {
        let host_buf = wants_map && !is_image && size >= DEDICATED_THRESHOLD;
        let dev_img = !wants_map
            && is_image
            && (size >= DEDICATED_THRESHOLD || dedicated_req == DedicatedRequirement::Preferred);
        if host_buf || dev_img {
            return AllocStrategy::PreferDedicated { host_buf, dev_img, slab_cap };
        }
    }
    AllocStrategy::Slab { slab_cap, sampled_pool }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct SlabPoolKey {
    memory_type_index: u32,
    /// Keeps linear buffers and `VK_IMAGE_TILING_OPTIMAL` images in distinct `VkDeviceMemory`
    /// objects so `bufferImageGranularity` is satisfied for every device.
    linear: bool,
    host_mapped: bool,
    /// Isolates pooled `256 KiB..=2 MiB` sampled-only images from general Tier-1 slabs.
    sampled_pool: bool,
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
    slab_sizing: SlabSizing,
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
        Self::with_memory_hints(
            mem_props, non_coherent_atom_size, max_memory_allocation_count,
            supports_dedicated, &MemoryHints::default(),
        )
    }

    /// Creates an allocator whose Tier-1 TLSF slab-size bounds follow `memory_hints`.
    #[must_use]
    pub fn with_memory_hints(
        mem_props: vk::PhysicalDeviceMemoryProperties,
        non_coherent_atom_size: u64,
        max_memory_allocation_count: u32,
        supports_dedicated: bool,
        memory_hints: &MemoryHints,
    ) -> Self {
        let max_alloc = max_memory_allocation_count.max(1);
        Self {
            mem_props,
            non_coherent_atom_size: non_coherent_atom_size.max(1),
            supports_dedicated,
            slab_sizing: SlabSizing::from_memory_hints(memory_hints),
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

    /// Queries memory (and, when available, `VkMemoryDedicatedRequirements`) for an owned
    /// `VK_IMAGE_TILING_OPTIMAL` image and allocates backing memory for it.
    ///
    /// # Safety
    /// `raw` must wrap the live `VkDevice` that owns this allocator and `image`, and must outlive
    /// the returned allocation. `image` must be a freshly created, unbound `OPTIMAL`-tiling image.
    pub(crate) unsafe fn allocate_image(
        &self, raw: &vk::Device, image: vk::Image, usage: TextureUsages,
    ) -> Result<VulkanAllocation, VulkanError> {
        let (reqs, dedicated_req) = if self.supports_dedicated && raw.has_get_image_memory_requirements2() {
            let info = vk::ImageMemoryRequirementsInfo2 { image, ..Default::default() };
            let mut dedicated = vk::MemoryDedicatedRequirements::default();
            let mut req2 = vk::MemoryRequirements2::default();
            // SAFETY: `req2` and `dedicated` carry valid Vulkan headers and stay live across the call.
            unsafe {
                vk::push_next(&mut req2, &mut dedicated);
                raw.get_image_memory_requirements2(&info, &mut req2);
            }
            (req2.memory_requirements, DedicatedRequirement::from_vk(dedicated))
        } else {
            // SAFETY: `image` is a live, unbound `VkImage` on `raw`.
            let reqs = unsafe { raw.get_image_memory_requirements(image) };
            (reqs, DedicatedRequirement::None)
        };
        let class = if usage.contains(TextureUsages::TRANSIENT_ATTACHMENT) {
            MemoryClass::Transient
        } else {
            MemoryClass::GpuOnly
        };
        let allow_sampled_pool = cfg!(target_os = "android") && is_sampled_only_usage(usage);
        // SAFETY: caller guarantees `raw` owns `self` and `image` and outlives the allocation.
        unsafe {
            self.allocate_with_policy(
                raw, reqs, class, AllocationKind::Image(image), allow_sampled_pool, dedicated_req,
            )
        }
    }

    /// # Safety
    /// `raw` must wrap the live `VkDevice` that owns this allocator and outlives the allocation.
    pub(crate) unsafe fn allocate(
        &self, raw: &vk::Device, reqs: vk::MemoryRequirements, class: MemoryClass, kind: AllocationKind,
    ) -> Result<VulkanAllocation, VulkanError> {
        // SAFETY: caller guarantees `raw` owns `self` and outlives the allocation.
        unsafe { self.allocate_with_policy(raw, reqs, class, kind, false, DedicatedRequirement::None) }
    }

    /// # Safety
    /// `raw` must wrap the live `VkDevice` that owns this allocator and outlives the allocation.
    unsafe fn allocate_with_policy(
        &self,
        raw: &vk::Device,
        reqs: vk::MemoryRequirements,
        class: MemoryClass,
        kind: AllocationKind,
        allow_sampled_pool: bool,
        dedicated_req: DedicatedRequirement,
    ) -> Result<VulkanAllocation, VulkanError> {
        let (memory_type_index, is_coherent) = self
            .find_memory_type(reqs.memory_type_bits, class)
            .ok_or(VulkanError::Unsupported("no compatible Vulkan memory type"))?;
        let wants_map = matches!(class, MemoryClass::HostUpload | MemoryClass::HostReadback);
        let size = reqs.size.max(1);
        let align = reqs.alignment.max(1);

        let (slab_cap, sampled_pool) = match choose_strategy(
            size, align, wants_map, kind, allow_sampled_pool, dedicated_req,
            self.supports_dedicated, self.slab_sizing,
        ) {
            AllocStrategy::RequiredDedicated => {
                let is_dev_img = !wants_map && matches!(kind, AllocationKind::Image(_));
                let reserved = is_dev_img
                    && try_reserve_slot(&self.dedicated_device_images, self.dedicated_device_image_cap);
                let res = self.alloc_dedicated(
                    raw, size, memory_type_index, is_coherent, wants_map, Some(kind), false, reserved,
                );
                if res.is_err() && reserved {
                    release_slot(&self.dedicated_device_images);
                }
                return res;
            }
            AllocStrategy::PreferDedicated { host_buf, dev_img, slab_cap } => {
                let (counter, cap) = if host_buf {
                    (&self.dedicated_host_buffers, self.dedicated_host_buffer_cap)
                } else {
                    (&self.dedicated_device_images, self.dedicated_device_image_cap)
                };
                if try_reserve_slot(counter, cap) {
                    match self.alloc_dedicated(
                        raw, size, memory_type_index, is_coherent, wants_map, Some(kind), host_buf, dev_img,
                    ) {
                        Ok(alloc) => return Ok(alloc),
                        Err(_) => release_slot(counter),
                    }
                }
                (slab_cap, false)
            }
            AllocStrategy::Slab { slab_cap, sampled_pool } => (slab_cap, sampled_pool),
        };

        let Some(needed) = sizing::min_fresh_slab_capacity(size, align).filter(|&n| n <= slab_cap) else {
            return self.alloc_dedicated(
                raw, size, memory_type_index, is_coherent, wants_map,
                self.supports_dedicated.then_some(kind), false, false,
            );
        };

        // Tier 1 / sampled-image pool: scan existing slabs lowest-address-first (ascending creation order).
        let key = SlabPoolKey { memory_type_index, linear: kind.is_linear(), host_mapped: wants_map, sampled_pool };
        let mut prev_max_cap = 0u64;
        {
            let mut state = lock_unpoison(&self.state);
            if let Some(slabs) = state.pools.get_mut(&key) {
                for slab in slabs.iter_mut() {
                    prev_max_cap = prev_max_cap.max(slab.pool.capacity());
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

        let new_slab_cap = if sampled_pool {
            SAMPLED_IMAGE_SLAB_SIZE
        } else {
            let conserve = sizing::should_conserve_slots(
                self.live_vk_allocations.load(Ordering::Relaxed), self.max_memory_allocations,
            );
            self.slab_sizing.range(wants_map).next_capacity(needed, prev_max_cap, conserve)
        };

        // Allocate fresh slab under global allocation budget with RAII rollback guard.
        let (guard, mapped_ptr) = self.alloc_raw_guarded(raw, new_slab_cap, memory_type_index, wants_map, None)?;
        let mut pool = TlsfPool::new(new_slab_cap);
        let tlsf = pool.allocate(size, align).ok_or(VulkanError::OutOfMemory)?;
        let sub_ptr = mapped_ptr.map(|base| {
            // SAFETY: `tlsf.offset + tlsf.size <= new_slab_cap` within `mapped_ptr`.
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
            backing_size: new_slab_cap,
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
        match self.alloc_raw_guarded_once(raw, size, memory_type_index, wants_map, dedicated_kind) {
            Err(VulkanError::OutOfMemory) if self.trim_empty_slabs(raw, 0) > 0 => {
                self.alloc_raw_guarded_once(raw, size, memory_type_index, wants_map, dedicated_kind)
            }
            res => res,
        }
    }

    fn alloc_raw_guarded_once<'a>(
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
            BackingKind::Slab { key, slab_id, tlsf } => self.free_slab_slot(key, slab_id, tlsf),
        };
        if let Some(mem) = freed {
            mem.destroy(raw, &self.live_vk_allocations);
        }
    }

    fn free_slab_slot(&self, key: SlabPoolKey, slab_id: u64, tlsf: TlsfAlloc) -> Option<FreedMemory> {
        let mut state = lock_unpoison(&self.state);
        let emptied_pos = {
            let slabs = state.pools.get_mut(&key)?;
            let pos = slabs.iter().position(|s| s.id == slab_id)?;
            slabs[pos].pool.free(tlsf);
            slabs[pos].pool.is_empty().then_some(pos)
        }?;
        if key.sampled_pool && count_empty_sampled_slabs(&state.pools) <= SAMPLED_IMAGE_SLABS_KEPT {
            return None;
        }
        let removed = state.pools.get_mut(&key)?.remove(emptied_pos);
        Some(FreedMemory { memory: removed.memory, was_mapped: removed.mapped_ptr.is_some() })
    }

    /// Releases empty slabs beyond `retain_sampled` (for pooled sampled-image slabs; all other
    /// pools always drop empty slabs) back to the driver outside the allocator mutex.
    pub(crate) fn trim_empty_slabs(&self, raw: &vk::Device, retain_sampled: usize) -> usize {
        let to_free = self.take_empty_slabs(retain_sampled);
        let count = to_free.len();
        for mem in to_free {
            mem.destroy(raw, &self.live_vk_allocations);
        }
        count
    }

    fn take_empty_slabs(&self, retain_sampled: usize) -> Vec<FreedMemory> {
        let mut state = lock_unpoison(&self.state);
        let mut kept = 0usize;
        let mut out = Vec::new();
        for (key, slabs) in &mut state.pools {
            slabs.retain(|s| {
                if !s.pool.is_empty() {
                    return true;
                }
                if key.sampled_pool && kept < retain_sampled {
                    kept += 1;
                    return true;
                }
                out.push(FreedMemory { memory: s.memory, was_mapped: s.mapped_ptr.is_some() });
                false
            });
        }
        out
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

fn count_empty_sampled_slabs(pools: &FxHashMap<SlabPoolKey, Vec<Slab>>) -> usize {
    pools
        .iter()
        .filter(|(k, _)| k.sampled_pool)
        .flat_map(|(_, slabs)| slabs.iter())
        .filter(|s| s.pool.is_empty())
        .count()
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