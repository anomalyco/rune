use core::ops::Range;

use super::{
    BASE_SLAB_SIZE, DEFAULT_MAX_SLAB_SIZE, MAX_MANUAL_SLAB_SIZE, MIN_MANUAL_SLAB_SIZE, SLAB_ALIGN,
    SlabRange, SlabSizing, min_fresh_slab_capacity, should_conserve_slots,
};
use crate::types::MemoryHints;

const KIB: u64 = 1024;
const MIB: u64 = 1024 * 1024;

#[test]
fn memory_hints_resolve_to_expected_slab_ranges() {
    assert_eq!(SlabSizing::from_memory_hints(&MemoryHints::Performance), SlabSizing::PERFORMANCE);
    assert_eq!(SlabSizing::PERFORMANCE.gpu_only, SlabRange { min: 4 * MIB, max: 4 * MIB });
    assert_eq!(SlabSizing::PERFORMANCE.host, SlabRange { min: 4 * MIB, max: 4 * MIB });

    assert_eq!(SlabSizing::from_memory_hints(&MemoryHints::MemoryUsage), SlabSizing::MEMORY_USAGE);
    assert_eq!(
        SlabSizing::MEMORY_USAGE.gpu_only,
        SlabRange { min: BASE_SLAB_SIZE, max: DEFAULT_MAX_SLAB_SIZE },
    );
    assert_eq!(
        SlabSizing::MEMORY_USAGE.host,
        SlabRange { min: BASE_SLAB_SIZE, max: DEFAULT_MAX_SLAB_SIZE },
    );

    let small = SlabSizing::from_memory_hints(&MemoryHints::Manual {
        suballocated_device_memory_block_size: (256 * KIB)..MIB,
    });
    assert_eq!(small.range(false), SlabRange { min: 256 * KIB, max: MIB });
    assert_eq!(small.range(true), SlabRange { min: 256 * KIB, max: MIB });

    // Large manual ranges grow device-local slabs while capping mapped host slabs at 4 MiB.
    let large = SlabSizing::from_memory_hints(&MemoryHints::Manual {
        suballocated_device_memory_block_size: (4 * MIB)..(16 * MIB),
    });
    assert_eq!(large.gpu_only, SlabRange { min: 4 * MIB, max: 16 * MIB });
    assert_eq!(large.host, SlabRange { min: 4 * MIB, max: 4 * MIB });

    let huge_floor = SlabSizing::from_memory_hints(&MemoryHints::Manual {
        suballocated_device_memory_block_size: (32 * MIB)..(64 * MIB),
    });
    assert_eq!(huge_floor.gpu_only, SlabRange { min: 32 * MIB, max: 64 * MIB });
    assert_eq!(huge_floor.host, SlabRange { min: 4 * MIB, max: 4 * MIB });
}

#[test]
fn manual_ranges_clamp_align_and_handle_inverted_or_extreme_bounds() {
    let zero = SlabSizing::from_memory_hints(&MemoryHints::Manual {
        suballocated_device_memory_block_size: 0..0,
    });
    assert_eq!(zero.gpu_only, SlabRange { min: MIN_MANUAL_SLAB_SIZE, max: MIN_MANUAL_SLAB_SIZE });
    assert_eq!(zero.host, SlabRange { min: MIN_MANUAL_SLAB_SIZE, max: MIN_MANUAL_SLAB_SIZE });

    let inverted = SlabSizing::from_memory_hints(&MemoryHints::Manual {
        suballocated_device_memory_block_size: Range { start: 2 * MIB, end: 128 * KIB },
    });
    assert_eq!(inverted.gpu_only, SlabRange { min: 2 * MIB, max: 2 * MIB });

    let extreme = SlabSizing::from_memory_hints(&MemoryHints::Manual {
        suballocated_device_memory_block_size: Range { start: u64::MAX, end: 0 },
    });
    assert_eq!(
        extreme.gpu_only,
        SlabRange { min: MAX_MANUAL_SLAB_SIZE, max: MAX_MANUAL_SLAB_SIZE },
    );
    assert_eq!(extreme.host, SlabRange { min: DEFAULT_MAX_SLAB_SIZE, max: DEFAULT_MAX_SLAB_SIZE });

    let unaligned = SlabSizing::from_memory_hints(&MemoryHints::Manual {
        suballocated_device_memory_block_size: (256 * KIB + 1)..(512 * KIB + 3),
    });
    assert_eq!(
        unaligned.gpu_only,
        SlabRange { min: 256 * KIB + SLAB_ALIGN, max: 512 * KIB + SLAB_ALIGN },
    );
}

#[test]
fn memory_usage_doubles_geometrically_and_caps_without_overflow() {
    let r = SlabRange::MEMORY_USAGE;
    let small_need = min_fresh_slab_capacity(4 * KIB, 256).expect("small fits");
    let mut prev = 0;
    let mut seen = Vec::new();
    for _ in 0..6 {
        let next = r.next_capacity(small_need, prev, false);
        seen.push(next);
        prev = next;
    }
    assert_eq!(seen, [256 * KIB, 512 * KIB, MIB, 2 * MIB, 4 * MIB, 4 * MIB]);

    // Pool drained back to empty resets to 256 KiB.
    assert_eq!(r.next_capacity(small_need, 0, false), 256 * KIB);
    // Overflowing prev_max_cap or needed saturates cleanly at max.
    assert_eq!(r.next_capacity(small_need, u64::MAX, false), 4 * MIB);
    assert_eq!(r.next_capacity(u64::MAX, 0, false), 4 * MIB);
}

#[test]
fn next_capacity_covers_size_alignment_and_non_pow2_manual_floors() {
    let r = SlabRange::MEMORY_USAGE;
    // 200 KiB (< 256 KiB dedicated threshold) needs at least 400 KiB so size <= cap / 2.
    let need_200k = min_fresh_slab_capacity(200 * KIB, 256).expect("200 KiB fits");
    assert_eq!(r.next_capacity(need_200k, 0, false), 512 * KIB);

    // 4 KiB with 64 KiB optimal-image alignment fits in the initial 256 KiB slab.
    let need_64k_align = min_fresh_slab_capacity(4 * KIB, 64 * KIB).expect("64 KiB align fits");
    assert_eq!(r.next_capacity(need_64k_align, 0, false), 256 * KIB);

    // 4 KiB with 256 KiB alignment steps up to 512 KiB so TLSF's worst-case search fits.
    let need_256k_align = min_fresh_slab_capacity(4 * KIB, 256 * KIB).expect("256 KiB align fits");
    assert_eq!(r.next_capacity(need_256k_align, 0, false), 512 * KIB);

    // Non-power-of-two Manual floor stays exact on the first slab and doubles cleanly to max.
    let custom = SlabRange { min: 3 * MIB, max: 5 * MIB };
    assert_eq!(custom.next_capacity(4 * KIB, 0, false), 3 * MIB);
    assert_eq!(custom.next_capacity(4 * KIB, 3 * MIB, false), 5 * MIB);

    // Fixed range always returns max.
    let fixed = SlabRange { min: 512 * KIB, max: 512 * KIB };
    assert_eq!(fixed.next_capacity(4 * KIB, 0, false), 512 * KIB);
}

#[test]
fn conserve_slots_jumps_to_max_at_half_allocation_budget() {
    assert!(!should_conserve_slots(0, 4096));
    assert!(!should_conserve_slots(2047, 4096));
    assert!(should_conserve_slots(2048, 4096));
    assert!(should_conserve_slots(4096, 4096));
    assert!(should_conserve_slots(0, 1));
    assert_eq!(SlabRange::MEMORY_USAGE.next_capacity(4 * KIB, 0, true), 4 * MIB);
}

#[test]
fn min_fresh_slab_capacity_guards_overflow() {
    assert_eq!(min_fresh_slab_capacity(0, 0), Some(256));
    assert_eq!(min_fresh_slab_capacity(128 * KIB, 256), Some(256 * KIB));
    assert_eq!(min_fresh_slab_capacity(128 * KIB + 1, 256), Some(256 * KIB + 2));
    assert_eq!(min_fresh_slab_capacity(u64::MAX, 256), None);
    assert_eq!(min_fresh_slab_capacity(u64::MAX / 2 + 1, 256), None);
    assert_eq!(min_fresh_slab_capacity(4 * KIB, u64::MAX), None);
    assert_eq!(min_fresh_slab_capacity(4 * KIB, (1u64 << 63) + 1), None);
    assert_eq!(min_fresh_slab_capacity(u64::MAX / 2, 1u64 << 63), Some(u64::MAX - 1));
}
