use super::{
    MemoryClass, TLSF_FL_COUNT, TLSF_SL_COUNT, TlsfAlloc, TlsfPool, VulkanAllocator, align_up,
    compute_non_coherent_range, vk,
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
