use super::valid_buffer_resource_options;
use crate::metal::{
    MTLResourceCPUCacheModeShift, MTLResourceHazardTrackingModeShift, MTLResourceOptions,
    MTLResourceStorageModeShift,
};
use crate::runtime::NSUInteger;

#[test]
fn valid_buffer_resource_options_accepts_legal_combinations() {
    let valid_caches = [
        MTLResourceOptions::CPUCacheModeDefaultCache,
        MTLResourceOptions::CPUCacheModeWriteCombined,
    ];
    let valid_hazards = [
        MTLResourceOptions::HazardTrackingModeDefault,
        MTLResourceOptions::HazardTrackingModeUntracked,
        MTLResourceOptions::HazardTrackingModeTracked,
    ];

    for cache in valid_caches {
        for hazard in valid_hazards {
            let shared = MTLResourceOptions::StorageModeShared | cache | hazard;
            assert!(valid_buffer_resource_options(shared, true, true));
            assert!(valid_buffer_resource_options(shared, false, false));

            let private = MTLResourceOptions::StorageModePrivate | cache | hazard;
            assert!(valid_buffer_resource_options(private, true, true));
            assert!(valid_buffer_resource_options(private, true, false));
            assert!(!valid_buffer_resource_options(private, false, true));

            let managed = MTLResourceOptions::StorageModeManaged | cache | hazard;
            assert!(valid_buffer_resource_options(managed, true, true));
            assert!(valid_buffer_resource_options(managed, false, true));
            assert!(!valid_buffer_resource_options(managed, true, false));
        }
    }
}

#[test]
fn valid_buffer_resource_options_rejects_memoryless_and_unknown_bits() {
    assert!(!valid_buffer_resource_options(
        MTLResourceOptions::StorageModeMemoryless,
        true,
        true,
    ));
    assert!(!valid_buffer_resource_options(
        MTLResourceOptions::StorageModeMemoryless | MTLResourceOptions::CPUCacheModeWriteCombined,
        true,
        true,
    ));
    assert!(!valid_buffer_resource_options(
        MTLResourceOptions::StorageModeManaged | MTLResourceOptions::StorageModePrivate,
        true,
        true,
    ));

    // Unknown storage modes (4..=15)
    for storage in 4..=15 {
        let opts = MTLResourceOptions::from_bits_retain(storage << MTLResourceStorageModeShift);
        assert!(!valid_buffer_resource_options(opts, true, true));
    }

    // Invalid CPU cache modes (2..=15)
    for cache in 2..=15 {
        let opts = MTLResourceOptions::from_bits_retain(cache << MTLResourceCPUCacheModeShift);
        assert!(!valid_buffer_resource_options(opts, true, true));
    }

    // Invalid hazard tracking mode (3)
    let bad_hazard = MTLResourceOptions::from_bits_retain(3 << MTLResourceHazardTrackingModeShift);
    assert!(!valid_buffer_resource_options(bad_hazard, true, true));

    // Unknown high bits
    assert!(!valid_buffer_resource_options(
        MTLResourceOptions::from_bits_retain(1 << 10),
        true,
        true,
    ));
    assert!(!valid_buffer_resource_options(
        MTLResourceOptions::from_bits_retain(NSUInteger::MAX),
        true,
        true,
    ));
}
