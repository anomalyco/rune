use super::{
    AllocStrategy, AllocationKind, DEDICATED_THRESHOLD, DedicatedRequirement, GPU_ONLY_SLAB_SIZE,
    HOST_SLAB_SIZE, MemoryClass, SAMPLED_IMAGE_POOL_MAX, SAMPLED_IMAGE_SLAB_SIZE,
    MemoryHints, SAMPLED_IMAGE_SLABS_KEPT, Slab, SlabPoolKey, SlabSizing, TLSF_FL_COUNT,
    TLSF_SL_COUNT, TextureUsages, TlsfAlloc, TlsfPool, VulkanAllocator, align_up, choose_strategy,
    compute_non_coherent_range, count_empty_sampled_slabs, is_sampled_only_usage, lock_unpoison,
    sizing, tlsf, vk,
};

const GIB: u64 = 1 << 30;
const TOP_BUCKET_MIN: u64 = 0xF800_0000;

#[test]
fn tlsf_top_bucket_rejects_oversized_and_serves_multi_gib_blocks() {
    let mut two_gib = TlsfPool::new(2 * GIB);
    assert_eq!(two_gib.allocate(0xF800_0100, 256), None);
    assert_eq!(two_gib.allocate(4 * GIB, 256), None);
    assert!(two_gib.is_empty());
    assert_eq!(two_gib.used_bytes(), 0);

    let mut exact_top = TlsfPool::new(TOP_BUCKET_MIN);
    assert_eq!(exact_top.allocate(TOP_BUCKET_MIN + 256, 256), None);
    let exact = exact_top.allocate(TOP_BUCKET_MIN, 256).expect("exact top-bucket fit");
    assert_eq!((exact.offset, exact.size), (0, TOP_BUCKET_MIN));
    exact_top.free(exact);
    assert!(exact_top.is_empty());

    assert_eq!(TlsfPool::mapping_insert(4 * GIB), (TLSF_FL_COUNT - 1, TLSF_SL_COUNT - 1));
    assert_eq!(TlsfPool::mapping_insert(u64::MAX), (TLSF_FL_COUNT - 1, TLSF_SL_COUNT - 1));

    let mut five_gib = TlsfPool::new(5 * GIB);
    let three = five_gib.allocate(3 * GIB, 256).expect("3 GiB from 5 GiB pool");
    assert_eq!((three.offset, three.size), (0, 3 * GIB));
    assert_eq!(five_gib.allocate(2 * GIB + 256, 256), None);
    let two = five_gib.allocate(2 * GIB, 256).expect("remaining 2 GiB");
    assert_eq!((two.offset, two.size), (3 * GIB, 2 * GIB));
    five_gib.free(three);
    five_gib.free(two);
    assert!(five_gib.is_empty());

    // Place a smaller top-bucket block ahead of a 5 GiB top-bucket block in the same free list.
    let total = TOP_BUCKET_MIN + 256 + 5 * GIB + 256;
    let mut mixed = TlsfPool::new(total);
    let small_top = mixed.allocate(TOP_BUCKET_MIN, 256).expect("small top-bucket block");
    let guard_mid = mixed.allocate(256, 256).expect("middle guard");
    let large_top = mixed.allocate(5 * GIB, 256).expect("large top-bucket block");
    let guard_end = mixed.allocate(256, 256).expect("end guard");
    mixed.free(large_top);
    mixed.free(small_top);

    assert_eq!(mixed.allocate(5 * GIB + 256, 256), None);
    let four = mixed.allocate(4 * GIB, 256).expect("walks past smaller head to 5 GiB block");
    assert_eq!((four.offset, four.size), (large_top.offset, 4 * GIB));
    let reused_small = mixed.allocate(TOP_BUCKET_MIN, 256).expect("smaller head remains free");
    assert_eq!((reused_small.offset, reused_small.size), (small_top.offset, TOP_BUCKET_MIN));

    mixed.free(four);
    mixed.free(reused_small);
    mixed.free(guard_mid);
    mixed.free(guard_end);
    assert!(mixed.is_empty());
    assert_eq!(mixed.used_bytes(), 0);
    let whole = mixed.allocate(total, 256).expect("full coalesced multi-GiB reclaim");
    assert_eq!((whole.offset, whole.size), (0, total));
}

#[test]
fn tlsf_allocate_and_align_up_reject_overflowing_alignments() {
    assert_eq!(align_up(0, 0), None);
    assert_eq!(align_up(16, 0), None);
    assert_eq!(align_up(16, 3), None);
    assert_eq!(align_up(16, (1u64 << 63) + 1), None);
    assert_eq!(align_up(16, u64::MAX), None);
    assert_eq!(align_up(1, 1u64 << 63), Some(1u64 << 63));
    assert_eq!(align_up((1u64 << 63) + 1, 1u64 << 63), None);
    assert_eq!(align_up(u64::MAX - 254, 256), None);

    let mut pool = TlsfPool::new(4096);
    assert_eq!(pool.allocate(256, (1u64 << 63) + 1), None);
    assert_eq!(pool.allocate(256, u64::MAX), None);
    assert_eq!(pool.allocate(256, 1u64 << 63), None);
    assert_eq!(pool.allocate(u64::MAX, 256), None);
    assert_eq!(pool.allocate(1u64 << 63, 1u64 << 63), None);
    assert!(pool.is_empty());
    assert_eq!(pool.used_bytes(), 0);
    let full = pool.allocate(4096, 256).expect("pool remains intact after rejected calls");
    assert_eq!((full.offset, full.size), (0, 4096));
}

#[test]
fn tlsf_free_ignores_oob_and_duplicate_handles_without_cycle_or_empty_underflow() {
    let mut pool = TlsfPool::new(4096);
    pool.free(TlsfAlloc { block_index: 99, generation: 1, offset: 0, size: 256 });
    pool.free(TlsfAlloc { block_index: u32::MAX, generation: 1, offset: 0, size: 256 });
    pool.free(TlsfAlloc { block_index: 0, generation: 0, offset: 0, size: 4096 });
    assert!(pool.is_empty());
    assert_eq!(pool.used_bytes(), 0);

    let a = pool.allocate(256, 256).expect("alloc a");
    let b = pool.allocate(256, 256).expect("alloc b");
    let c = pool.allocate(256, 256).expect("alloc c");
    assert_eq!(pool.used_bytes(), 768);
    assert!(!pool.is_empty());

    pool.free(TlsfAlloc { block_index: 99, generation: 1, offset: 0, size: 256 });
    pool.free(TlsfAlloc { block_index: u32::MAX, generation: 1, offset: 0, size: 256 });
    assert_eq!(pool.used_bytes(), 768);

    pool.free(a);
    pool.free(a);
    assert_eq!(pool.used_bytes(), 512);
    assert!(!pool.is_empty());

    // Freeing `b` coalesces it into `a` and retires `b`'s slot; re-freeing `b` must be a no-op.
    pool.free(b);
    pool.free(b);
    pool.free(a);
    assert_eq!(pool.used_bytes(), 256);
    assert!(!pool.is_empty());

    assert_eq!(pool.allocate(4096, 256), None);
    let reused = pool.allocate(512, 256).expect("reallocate coalesced prefix without cycle");
    assert!(reused.offset + reused.size <= c.offset);
    pool.free(reused);

    pool.free(c);
    pool.free(c);
    assert!(pool.is_empty());
    assert_eq!(pool.used_bytes(), 0);

    let full = pool.allocate(4096, 256).expect("full pool reclaimed");
    assert_eq!((full.offset, full.size), (0, 4096));
}

#[test]
fn tlsf_free_ignores_stale_reused_slot_and_mismatched_handles() {
    let mut pool = TlsfPool::new(4096);
    let a = pool.allocate(256, 256).expect("alloc a");
    assert_eq!((a.block_index, a.offset, a.size), (0, 0, 256));
    assert_ne!(a.generation, 0);
    pool.free(a);

    let b = pool.allocate(256, 256).expect("alloc b reusing a's slot");
    assert_eq!((b.block_index, b.offset, b.size), (a.block_index, a.offset, a.size));
    assert_ne!(b.generation, a.generation);

    // Freeing stale handle `a` must leave the reused slot's live allocation `b` intact.
    pool.free(a);
    assert!(!pool.is_empty());
    assert_eq!(pool.used_bytes(), b.size);

    // Mismatched generation, offset, or size on a live slot are also ignored.
    pool.free(TlsfAlloc { generation: 0, ..b });
    pool.free(TlsfAlloc { offset: b.offset + 256, ..b });
    pool.free(TlsfAlloc { size: b.size + 256, ..b });
    assert!(!pool.is_empty());
    assert_eq!(pool.used_bytes(), b.size);

    let next = pool.allocate(256, 256).expect("alloc next does not overlap b");
    assert!(next.offset >= b.offset + b.size);
    assert_eq!(pool.used_bytes(), b.size + next.size);

    // Freeing `next` then `b` coalesces `next` into `b` and retires `next.block_index` for reuse.
    let guard = pool.allocate(256, 256).expect("alloc guard");
    pool.free(next);
    pool.free(b);
    let d = pool.allocate(256, 256).expect("alloc d");
    let e = pool.allocate(256, 256).expect("alloc e reusing retired slot");
    assert_eq!(e.block_index, next.block_index);
    assert_ne!(e.generation, next.generation);
    pool.free(next);
    assert_eq!(pool.used_bytes(), guard.size + d.size + e.size);

    pool.free(d);
    pool.free(e);
    pool.free(guard);
    assert!(pool.is_empty());
    assert_eq!(pool.used_bytes(), 0);

    // Generation wraparound skips 0 so live allocations never match zero-generation handles.
    pool.next_generation = u64::MAX;
    let max_gen = pool.allocate(256, 256).expect("alloc at u64::MAX generation");
    let wrapped = pool.allocate(256, 256).expect("alloc after wrap skips zero");
    assert_eq!(max_gen.generation, u64::MAX);
    assert_eq!(wrapped.generation, 1);
    pool.free(TlsfAlloc { generation: 0, ..wrapped });
    assert_eq!(pool.used_bytes(), max_gen.size + wrapped.size);
    pool.free(max_gen);
    pool.free(wrapped);
    assert!(pool.is_empty());
}

#[test]
fn find_memory_type_clamps_excess_memory_type_count() {
    let mut props = vk::PhysicalDeviceMemoryProperties::default();
    props.memory_type_count = (vk::MAX_MEMORY_TYPES as u32) + 17;
    props.memory_types[0].property_flags = vk::MemoryPropertyFlags::DEVICE_LOCAL;
    props.memory_types[vk::MAX_MEMORY_TYPES - 1].property_flags =
        vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT;

    let allocator = VulkanAllocator::new(props, 64, 4096, false);
    assert_eq!(allocator.find_memory_type(u32::MAX, MemoryClass::GpuOnly), Some((0, false)));
    assert_eq!(
        allocator.find_memory_type(u32::MAX, MemoryClass::HostUpload),
        Some(((vk::MAX_MEMORY_TYPES - 1) as u32, true))
    );
    assert_eq!(allocator.find_memory_type(1u32 << 1, MemoryClass::HostUpload), None);

    let max_count_props = vk::PhysicalDeviceMemoryProperties {
        memory_type_count: u32::MAX,
        ..Default::default()
    };
    let empty = VulkanAllocator::new(max_count_props, 64, 4096, false);
    assert_eq!(empty.find_memory_type(u32::MAX, MemoryClass::HostUpload), None);
    assert_eq!(empty.find_memory_type(0, MemoryClass::GpuOnly), None);
}

#[test]
fn compute_non_coherent_range_keeps_offset_strictly_below_backing_size() {
    assert_eq!(compute_non_coherent_range(0, 0, 0, 0, 64), (0, 0));
    assert_eq!(compute_non_coherent_range(128, 0, 64, 32, 64), (0, 0));

    assert_eq!(compute_non_coherent_range(0, 4096, 4096, 0, 64), (4032, vk::WHOLE_SIZE));
    assert_eq!(compute_non_coherent_range(4096, 4096, 128, 64, 64), (4032, vk::WHOLE_SIZE));
    assert_eq!(
        compute_non_coherent_range(u64::MAX, 4096, u64::MAX, u64::MAX, 64),
        (4032, vk::WHOLE_SIZE)
    );
    assert_eq!(compute_non_coherent_range(0, 4097, 4097, 0, 64), (4096, vk::WHOLE_SIZE));
    assert_eq!(compute_non_coherent_range(0, 1, 10, 5, 64), (0, vk::WHOLE_SIZE));
    assert_eq!(compute_non_coherent_range(0, 64, 64, 0, 0), (63, vk::WHOLE_SIZE));
    assert_eq!(compute_non_coherent_range(128, 4096, 0, 0, 64), (128, vk::WHOLE_SIZE));
    assert_eq!(compute_non_coherent_range(128, 4096, 17, 10, 64), (128, 64));
    assert_eq!(compute_non_coherent_range(128, 4096, 60, 10, 64), (128, 128));

    let (max_off, max_sz) = compute_non_coherent_range(u64::MAX - 10, u64::MAX, 0, 100, 64);
    assert_eq!(max_off % 64, 0);
    assert!(max_off < u64::MAX);
    assert_eq!(max_sz, vk::WHOLE_SIZE);

    for backing_size in [1u64, 63, 64, 65, 4000, 4096] {
        for atom in [0u64, 1, 64, 256] {
            let eff_atom = atom.max(1);
            for start in [0, 63, 64, backing_size - 1, backing_size, backing_size + 128] {
                for len in [0u64, 1, 64, 10_000] {
                    let (off, sz) = compute_non_coherent_range(start, backing_size, 0, len, atom);
                    assert_eq!(off % eff_atom, 0);
                    assert!(off < backing_size);
                    assert!(
                        sz == vk::WHOLE_SIZE
                            || (sz > 0 && sz % eff_atom == 0 && off + sz < backing_size)
                    );
                }
            }
        }
    }
}

#[test]
fn find_memory_type_prefers_lazily_allocated_for_transient_and_falls_back() {
    let dev = vk::MemoryPropertyFlags::DEVICE_LOCAL;
    let lazy = vk::MemoryPropertyFlags::LAZILY_ALLOCATED;
    let host = vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT;

    // Tile-based GPU: type 0 is lazy+device, type 1 is regular device, type 2 is host.
    let mut mobile = vk::PhysicalDeviceMemoryProperties { memory_type_count: 3, ..Default::default() };
    mobile.memory_types[0].property_flags = dev | lazy;
    mobile.memory_types[1].property_flags = dev;
    mobile.memory_types[2].property_flags = host;
    let mobile_alloc = VulkanAllocator::new(mobile, 64, 4096, true);
    assert_eq!(mobile_alloc.find_memory_type(0b111, MemoryClass::Transient), Some((0, false)));
    assert_eq!(mobile_alloc.find_memory_type(0b111, MemoryClass::GpuOnly), Some((1, false)));
    assert_eq!(mobile_alloc.find_memory_type(0b001, MemoryClass::GpuOnly), None);
    // When image memory_type_bits excludes the lazy type, transient falls back to regular DEVICE_LOCAL.
    assert_eq!(mobile_alloc.find_memory_type(0b110, MemoryClass::Transient), Some((1, false)));

    // Standalone LAZILY_ALLOCATED (without DEVICE_LOCAL) is still preferred over regular DEVICE_LOCAL.
    let mut split = vk::PhysicalDeviceMemoryProperties { memory_type_count: 2, ..Default::default() };
    split.memory_types[0].property_flags = dev;
    split.memory_types[1].property_flags = lazy;
    let split_alloc = VulkanAllocator::new(split, 64, 4096, false);
    assert_eq!(split_alloc.find_memory_type(0b11, MemoryClass::Transient), Some((1, false)));
    assert_eq!(split_alloc.find_memory_type(0b11, MemoryClass::GpuOnly), Some((0, false)));

    // Desktop GPU without LAZILY_ALLOCATED falls back cleanly to DEVICE_LOCAL.
    let mut desktop = vk::PhysicalDeviceMemoryProperties { memory_type_count: 2, ..Default::default() };
    desktop.memory_types[0].property_flags = dev;
    desktop.memory_types[1].property_flags = host;
    let desktop_alloc = VulkanAllocator::new(desktop, 64, 4096, true);
    assert_eq!(desktop_alloc.find_memory_type(0b11, MemoryClass::Transient), Some((0, false)));

    // Minimal software GPU with only host-visible memory still succeeds (and zero mask fails).
    let mut minimal = vk::PhysicalDeviceMemoryProperties { memory_type_count: 1, ..Default::default() };
    minimal.memory_types[0].property_flags = host;
    let minimal_alloc = VulkanAllocator::new(minimal, 64, 4096, false);
    assert_eq!(minimal_alloc.find_memory_type(0b1, MemoryClass::Transient), Some((0, true)));
    assert_eq!(minimal_alloc.find_memory_type(0, MemoryClass::Transient), None);
}

fn make_test_slab(id: u64, capacity: u64) -> Slab {
    Slab { id, memory: vk::DeviceMemory::null(), mapped_ptr: None, is_coherent: false, pool: TlsfPool::new(capacity) }
}

#[test]
fn sampled_only_usage_excludes_attachments_and_storage() {
    assert!(is_sampled_only_usage(TextureUsages::TEXTURE_BINDING));
    assert!(is_sampled_only_usage(TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_DST));
    assert!(is_sampled_only_usage(
        TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_DST | TextureUsages::COPY_SRC
    ));
    assert!(!is_sampled_only_usage(TextureUsages::empty()));
    assert!(!is_sampled_only_usage(TextureUsages::COPY_DST | TextureUsages::COPY_SRC));
    for disallowed in [
        TextureUsages::RENDER_ATTACHMENT,
        TextureUsages::TRANSIENT_ATTACHMENT,
        TextureUsages::STORAGE_BINDING,
        TextureUsages::STORAGE_ATOMIC,
    ] {
        assert!(!is_sampled_only_usage(TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_DST | disallowed));
    }
}

#[test]
fn choose_strategy_pools_sampled_images_and_honors_bounds_and_dedicated_reqs() {
    let img = AllocationKind::Image(vk::Image::null());
    let buf = AllocationKind::Buffer(vk::Buffer::null());

    assert_eq!(
        DedicatedRequirement::from_vk(vk::MemoryDedicatedRequirements::default()),
        DedicatedRequirement::None,
    );
    assert_eq!(
        DedicatedRequirement::from_vk(vk::MemoryDedicatedRequirements {
            prefers_dedicated_allocation: vk::TRUE,
            ..Default::default()
        }),
        DedicatedRequirement::Preferred,
    );
    assert_eq!(
        DedicatedRequirement::from_vk(vk::MemoryDedicatedRequirements {
            prefers_dedicated_allocation: vk::TRUE,
            requires_dedicated_allocation: vk::TRUE,
            ..Default::default()
        }),
        DedicatedRequirement::Required,
    );

    let perf = SlabSizing::PERFORMANCE;
    // Sampled-only images in `256 KiB..=2 MiB` with normal alignment enter the 8 MiB pool.
    for size in [DEDICATED_THRESHOLD, 900 * 1024, SAMPLED_IMAGE_POOL_MAX] {
        assert_eq!(
            choose_strategy(size, 64 * 1024, false, img, true, DedicatedRequirement::None, true, perf),
            AllocStrategy::Slab { slab_cap: SAMPLED_IMAGE_SLAB_SIZE, sampled_pool: true },
        );
    }
    // Smaller images stay on the Tier-1 slab so tiny icons do not allocate an 8 MiB slab.
    assert_eq!(
        choose_strategy(DEDICATED_THRESHOLD - 1, 4096, false, img, true, DedicatedRequirement::None, true, perf),
        AllocStrategy::Slab { slab_cap: GPU_ONLY_SLAB_SIZE, sampled_pool: false },
    );
    // Larger images and oversized alignments stay dedicated.
    assert_eq!(
        choose_strategy(SAMPLED_IMAGE_POOL_MAX + 1, 4096, false, img, true, DedicatedRequirement::None, true, perf),
        AllocStrategy::PreferDedicated { host_buf: false, dev_img: true, slab_cap: GPU_ONLY_SLAB_SIZE },
    );
    assert_eq!(
        choose_strategy(512 * 1024, 4 * 1024 * 1024, false, img, true, DedicatedRequirement::None, true, perf),
        AllocStrategy::PreferDedicated { host_buf: false, dev_img: true, slab_cap: GPU_ONLY_SLAB_SIZE },
    );
    // Driver-reported `VkMemoryDedicatedRequirements` overrides pooling.
    assert_eq!(
        choose_strategy(512 * 1024, 4096, false, img, true, DedicatedRequirement::Preferred, true, perf),
        AllocStrategy::PreferDedicated { host_buf: false, dev_img: true, slab_cap: GPU_ONLY_SLAB_SIZE },
    );
    assert_eq!(
        choose_strategy(512 * 1024, 4096, false, img, true, DedicatedRequirement::Required, true, perf),
        AllocStrategy::RequiredDedicated,
    );
    assert_eq!(
        choose_strategy(4096, 4096, false, img, true, DedicatedRequirement::Required, true, perf),
        AllocStrategy::RequiredDedicated,
    );
    // Non-pooled targets (Linux, render targets, storage images) and host buffers stay unchanged.
    assert_eq!(
        choose_strategy(512 * 1024, 4096, false, img, false, DedicatedRequirement::None, true, perf),
        AllocStrategy::PreferDedicated { host_buf: false, dev_img: true, slab_cap: GPU_ONLY_SLAB_SIZE },
    );
    assert_eq!(
        choose_strategy(DEDICATED_THRESHOLD, 256, true, buf, true, DedicatedRequirement::None, true, perf),
        AllocStrategy::PreferDedicated { host_buf: true, dev_img: false, slab_cap: HOST_SLAB_SIZE },
    );
    // Vulkan 1.0 without `VK_KHR_dedicated_allocation` still pools eligible sampled images.
    assert_eq!(
        choose_strategy(512 * 1024, 64 * 1024, false, img, true, DedicatedRequirement::None, false, perf),
        AllocStrategy::Slab { slab_cap: SAMPLED_IMAGE_SLAB_SIZE, sampled_pool: true },
    );
}

#[test]
fn with_memory_hints_wires_slab_sizing_and_fresh_tlsf_pools_fit() {
    let props = vk::PhysicalDeviceMemoryProperties::default();
    let default_alloc = VulkanAllocator::new(props, 64, 4096, true);
    assert_eq!(default_alloc.slab_sizing, SlabSizing::PERFORMANCE);

    let low_mem = VulkanAllocator::with_memory_hints(props, 64, 4096, true, &MemoryHints::MemoryUsage);
    assert_eq!(low_mem.slab_sizing, SlabSizing::MEMORY_USAGE);

    let manual_hints = MemoryHints::Manual {
        suballocated_device_memory_block_size: (512 * 1024)..(1024 * 1024),
    };
    let manual = VulkanAllocator::with_memory_hints(props, 64, 4096, true, &manual_hints);
    let buf = AllocationKind::Buffer(vk::Buffer::null());
    let img = AllocationKind::Image(vk::Image::null());
    assert_eq!(
        choose_strategy(4096, 256, false, buf, false, DedicatedRequirement::None, true, manual.slab_sizing),
        AllocStrategy::Slab { slab_cap: 1024 * 1024, sampled_pool: false },
    );
    assert_eq!(
        choose_strategy(4096, 256, true, buf, false, DedicatedRequirement::None, true, manual.slab_sizing),
        AllocStrategy::Slab { slab_cap: 1024 * 1024, sampled_pool: false },
    );
    // Android sampled-image pool keeps its dedicated 8 MiB slab size.
    assert_eq!(
        choose_strategy(512 * 1024, 64 * 1024, false, img, true, DedicatedRequirement::None, true, manual.slab_sizing),
        AllocStrategy::Slab { slab_cap: SAMPLED_IMAGE_SLAB_SIZE, sampled_pool: true },
    );

    // Every capacity chosen by `next_capacity` (including non-power-of-two `Manual` floors and
    // aligned Tier-1 allocations) satisfies `TlsfPool::allocate` on a fresh slab.
    for (range, size, align) in [
        (low_mem.slab_sizing.gpu_only, 4096, 256),
        (low_mem.slab_sizing.gpu_only, 4096, 64 * 1024),
        (low_mem.slab_sizing.gpu_only, 4096, 256 * 1024),
        (low_mem.slab_sizing.gpu_only, 200 * 1024, 256),
        (low_mem.slab_sizing.gpu_only, DEDICATED_THRESHOLD - 1, 64 * 1024),
        (sizing::SlabRange { min: 3 * 1024 * 1024, max: 3 * 1024 * 1024 }, 1024 * 1024, 64 * 1024),
    ] {
        let needed = sizing::min_fresh_slab_capacity(size, align).expect("needed");
        assert!(needed <= range.max);
        let cap = range.next_capacity(needed, 0, false);
        let mut pool = TlsfPool::new(cap);
        let alloc = pool.allocate(size, align).expect("fresh slab must fit");
        assert_eq!(alloc.offset % align, 0);
        assert!(alloc.offset + alloc.size <= cap);
    }
}

#[test]
fn sampled_image_slab_packs_aligned_posters_and_checks_fresh_fit() {
    assert!(tlsf::fits_in_fresh_slab(SAMPLED_IMAGE_POOL_MAX, 64 * 1024, SAMPLED_IMAGE_SLAB_SIZE));
    assert!(!tlsf::fits_in_fresh_slab(SAMPLED_IMAGE_POOL_MAX, 8 * 1024 * 1024, SAMPLED_IMAGE_SLAB_SIZE));
    assert!(!tlsf::fits_in_fresh_slab(4096, 4 * 1024 * 1024, GPU_ONLY_SLAB_SIZE));
    assert!(!tlsf::fits_in_fresh_slab(4096, u64::MAX, GPU_ONLY_SLAB_SIZE));

    // 342x513 RGBA8 poster with full mip chain (~914 KiB) at 64 KiB optimal-image alignment.
    let mut pool = TlsfPool::new(SAMPLED_IMAGE_SLAB_SIZE);
    let poster = 342 * 513 * 4 * 4 / 3;
    let align = 64 * 1024;
    let mut live = Vec::new();
    while let Some(a) = pool.allocate(poster, align) {
        assert_eq!(a.offset % align, 0);
        for prev in &live {
            let prev: &TlsfAlloc = prev;
            assert!(a.offset + a.size <= prev.offset || prev.offset + prev.size <= a.offset);
        }
        live.push(a);
    }
    assert!(live.len() >= 7, "expected at least 7 posters per 8 MiB slab, got {}", live.len());
    // Evicting one poster frees room for a new poster of the same size and alignment.
    pool.free(live.swap_remove(2));
    let reused = pool.allocate(poster, align).expect("reuses freed poster slot");
    assert_eq!(reused.offset % align, 0);
}

#[test]
fn slab_pool_keys_isolate_linear_buffers_memory_types_and_sampled_pool() {
    let sampled_t0 = SlabPoolKey { memory_type_index: 0, linear: false, host_mapped: false, sampled_pool: true };
    let sampled_t1 = SlabPoolKey { memory_type_index: 1, linear: false, host_mapped: false, sampled_pool: true };
    let tier1_img = SlabPoolKey { memory_type_index: 0, linear: false, host_mapped: false, sampled_pool: false };
    let linear_buf = SlabPoolKey { memory_type_index: 0, linear: true, host_mapped: false, sampled_pool: false };
    assert_ne!(sampled_t0, sampled_t1);
    assert_ne!(sampled_t0, tier1_img);
    assert_ne!(sampled_t0, linear_buf);
    assert_ne!(tier1_img, linear_buf);
}

#[test]
fn empty_sampled_slabs_cap_globally_and_trim_on_soft_and_rest() {
    let allocator = VulkanAllocator::new(vk::PhysicalDeviceMemoryProperties::default(), 64, 4096, true);
    let key0 = SlabPoolKey { memory_type_index: 0, linear: false, host_mapped: false, sampled_pool: true };
    let key1 = SlabPoolKey { memory_type_index: 1, linear: false, host_mapped: false, sampled_pool: true };
    let tier1 = SlabPoolKey { memory_type_index: 0, linear: false, host_mapped: false, sampled_pool: false };

    let mut s1 = make_test_slab(1, SAMPLED_IMAGE_SLAB_SIZE);
    let a1 = s1.pool.allocate(512 * 1024, 4096).expect("a1");
    let mut s2 = make_test_slab(2, SAMPLED_IMAGE_SLAB_SIZE);
    let a2 = s2.pool.allocate(512 * 1024, 4096).expect("a2");
    let mut s3 = make_test_slab(3, SAMPLED_IMAGE_SLAB_SIZE);
    let a3 = s3.pool.allocate(512 * 1024, 4096).expect("a3");
    let mut s_live = make_test_slab(4, SAMPLED_IMAGE_SLAB_SIZE);
    let _a_live = s_live.pool.allocate(512 * 1024, 4096).expect("a_live");
    let mut s_tier1 = make_test_slab(5, GPU_ONLY_SLAB_SIZE);
    let a_tier1 = s_tier1.pool.allocate(4096, 256).expect("a_tier1");

    {
        let mut state = lock_unpoison(&allocator.state);
        state.pools.insert(key0, vec![s1, s2, s_live]);
        state.pools.insert(key1, vec![s3]);
        state.pools.insert(tier1, vec![s_tier1]);
    }

    // Non-sampled Tier-1 slabs still free immediately when emptied.
    assert!(allocator.free_slab_slot(tier1, 5, a_tier1).is_some());
    // First two emptied sampled-image slabs stay warm (even across distinct memory types).
    assert!(allocator.free_slab_slot(key0, 1, a1).is_none());
    assert!(allocator.free_slab_slot(key1, 3, a3).is_none());
    assert_eq!(count_empty_sampled_slabs(&lock_unpoison(&allocator.state).pools), SAMPLED_IMAGE_SLABS_KEPT);
    // A third emptied sampled-image slab exceeds the global cap and is returned immediately.
    assert!(allocator.free_slab_slot(key0, 2, a2).is_some());
    assert_eq!(count_empty_sampled_slabs(&lock_unpoison(&allocator.state).pools), SAMPLED_IMAGE_SLABS_KEPT);

    // Soft trim keeps 1 warm empty slab plus the in-use slab; full rest drops the last empty slab.
    assert_eq!(allocator.take_empty_slabs(1).len(), 1);
    assert_eq!(allocator.stats().live_slabs, 2);
    assert_eq!(allocator.take_empty_slabs(0).len(), 1);
    assert_eq!(allocator.stats().live_slabs, 1);
    assert_eq!(allocator.stats().slab_bytes_used, 512 * 1024);
}
