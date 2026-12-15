use super::*;

const SM_COW: u8 = 1;
const SM_PRIVATE: u8 = 2;
const SM_PRIVATE_ALIASED: u8 = 6;
const SM_LARGE_PAGE: u8 = 8;

fn region(
    user_tag: u32,
    share_mode: u8,
    external_pager: u8,
    pages_resident: u32,
    pages_dirtied: u32,
    pages_swapped_out: u32,
) -> VmRegionSubmapInfo64 {
    VmRegionSubmapInfo64 {
        user_tag,
        share_mode,
        external_pager,
        pages_resident,
        pages_dirtied,
        pages_swapped_out,
        ..VmRegionSubmapInfo64::default()
    }
}

#[test]
fn vm_region_submap_info_64_matches_xnu_pack4_abi() {
    use std::mem::{align_of, offset_of, size_of};
    assert_eq!(size_of::<VmRegionSubmapInfo64>(), 76);
    assert_eq!(align_of::<VmRegionSubmapInfo64>(), 4);
    assert_eq!(VM_REGION_SUBMAP_INFO_COUNT_64, 19);
    assert_eq!(offset_of!(VmRegionSubmapInfo64, protection), 0);
    assert_eq!(offset_of!(VmRegionSubmapInfo64, max_protection), 4);
    assert_eq!(offset_of!(VmRegionSubmapInfo64, inheritance), 8);
    assert_eq!(offset_of!(VmRegionSubmapInfo64, offset), 12);
    assert_eq!(offset_of!(VmRegionSubmapInfo64, user_tag), 20);
    assert_eq!(offset_of!(VmRegionSubmapInfo64, pages_resident), 24);
    assert_eq!(offset_of!(VmRegionSubmapInfo64, pages_shared_now_private), 28);
    assert_eq!(offset_of!(VmRegionSubmapInfo64, pages_swapped_out), 32);
    assert_eq!(offset_of!(VmRegionSubmapInfo64, pages_dirtied), 36);
    assert_eq!(offset_of!(VmRegionSubmapInfo64, external_pager), 46);
    assert_eq!(offset_of!(VmRegionSubmapInfo64, share_mode), 47);
    assert_eq!(offset_of!(VmRegionSubmapInfo64, is_submap), 48);
    assert_eq!(offset_of!(VmRegionSubmapInfo64, pages_reusable), 64);
    assert_eq!(offset_of!(VmRegionSubmapInfo64, object_id_full), 68);
}

#[test]
fn classify_region_maps_xnu_tags_to_expected_buckets() {
    assert_eq!(classify_region(VM_MEMORY_IOSURFACE, 1), VmBucket::Iosurface);
    assert_eq!(classify_region(VM_MEMORY_IOKIT, 1), VmBucket::IokitMetal);
    assert_eq!(classify_region(VM_MEMORY_IOACCELERATOR, 0), VmBucket::IokitMetal);
    for tag in [
        VM_MEMORY_MALLOC,
        VM_MEMORY_MALLOC_SMALL,
        VM_MEMORY_MALLOC_LARGE,
        VM_MEMORY_MALLOC_HUGE,
        VM_MEMORY_SBRK,
        VM_MEMORY_REALLOC,
        VM_MEMORY_MALLOC_TINY,
        VM_MEMORY_MALLOC_LARGE_REUSABLE,
        VM_MEMORY_MALLOC_LARGE_REUSED,
        VM_MEMORY_MALLOC_NANO,
        VM_MEMORY_MALLOC_MEDIUM,
        VM_MEMORY_MALLOC_PROB_GUARD,
        VM_MEMORY_TCMALLOC,
    ] {
        assert_eq!(classify_region(tag, 0), VmBucket::MallocZones, "tag {tag}");
    }
    assert_eq!(classify_region(VM_MEMORY_STACK, 0), VmBucket::Stacks);
    for tag in [
        VM_MEMORY_DYLIB,
        VM_MEMORY_OBJC_DISPATCHERS,
        VM_MEMORY_APPKIT,
        VM_MEMORY_FOUNDATION,
        VM_MEMORY_COREGRAPHICS,
        VM_MEMORY_CORESERVICES,
        VM_MEMORY_LAYERKIT,
        VM_MEMORY_CGIMAGE,
        VM_MEMORY_COREGRAPHICS_DATA,
        VM_MEMORY_COREGRAPHICS_SHARED,
        VM_MEMORY_COREGRAPHICS_FRAMEBUFFERS,
        VM_MEMORY_COREGRAPHICS_BACKINGSTORES,
        VM_MEMORY_COREGRAPHICS_XALLOC,
        VM_MEMORY_DYLD,
        VM_MEMORY_DYLD_MALLOC,
        VM_MEMORY_OS_ALLOC_ONCE,
        VM_MEMORY_LIBDISPATCH,
        VM_MEMORY_COREUI,
        VM_MEMORY_SWIFT_RUNTIME,
        VM_MEMORY_SWIFT_METADATA,
    ] {
        assert_eq!(classify_region(tag, 1), VmBucket::DyldDataDirty, "tag {tag}");
    }
    assert_eq!(classify_region(0, 1), VmBucket::MappedFiles);
    assert_eq!(classify_region(0, 0), VmBucket::OtherAnon);
    assert_eq!(classify_region(u32::MAX, 0), VmBucket::OtherAnon);
}

#[test]
fn accumulate_region_accounts_dirty_swapped_and_gpu_resident_pages() {
    const PAGE: u64 = 16_384;
    let mut fp = MacosFootprint::default();

    // IOSurface shared with WindowServer: GPU-written pages may have pages_dirtied == 0 while
    // pages_resident > 0; reusable pages are subtracted.
    let mut iosurf = region(VM_MEMORY_IOSURFACE, SM_TRUESHARED, 1, 20, 0, 2);
    iosurf.pages_reusable = 4;
    accumulate_region(&mut fp, &iosurf, PAGE);

    // IOAccelerator Metal buffer: resident + compressed.
    accumulate_region(&mut fp, &region(VM_MEMORY_IOACCELERATOR, SM_SHARED, 0, 10, 8, 3), PAGE);

    // Malloc zone: dirty + swapped (clean resident ignored).
    accumulate_region(&mut fp, &region(VM_MEMORY_MALLOC_SMALL, SM_PRIVATE, 0, 50, 12, 4), PAGE);

    // Thread stack.
    accumulate_region(&mut fp, &region(VM_MEMORY_STACK, SM_PRIVATE_ALIASED, 0, 8, 3, 1), PAGE);

    // Dyld COW __DATA segment: shared_now_private exceeds pages_dirtied.
    let mut dylib_data = region(VM_MEMORY_DYLIB, SM_COW, 1, 10, 2, 1);
    dylib_data.pages_shared_now_private = 5;
    accumulate_region(&mut fp, &dylib_data, PAGE);

    // Shared clean dyld segment must be ignored.
    accumulate_region(&mut fp, &region(VM_MEMORY_DYLIB, SM_TRUESHARED, 1, 100, 10, 5), PAGE);

    // Private COW mapped file.
    accumulate_region(&mut fp, &region(0, SM_COW, 1, 10, 4, 2), PAGE);

    // Shared mapped file must be ignored.
    accumulate_region(&mut fp, &region(0, SM_SHARED_ALIASED, 1, 40, 10, 0), PAGE);

    // Other anonymous large page.
    accumulate_region(&mut fp, &region(0, SM_LARGE_PAGE, 0, 8, 7, 1), PAGE);

    // Submap and SM_EMPTY must be ignored.
    let mut submap = region(VM_MEMORY_MALLOC, SM_PRIVATE, 0, 99, 99, 99);
    submap.is_submap = 1;
    accumulate_region(&mut fp, &submap, PAGE);
    accumulate_region(&mut fp, &region(VM_MEMORY_MALLOC, SM_EMPTY, 0, 99, 99, 99), PAGE);

    assert_eq!(fp.iosurface_bytes, (20 - 4 + 2) * PAGE);
    assert_eq!(fp.iokit_metal_bytes, (10 + 3) * PAGE);
    assert_eq!(fp.malloc_zones_bytes, (12 + 4) * PAGE);
    assert_eq!(fp.stacks_bytes, (3 + 1) * PAGE);
    assert_eq!(fp.dyld_data_dirty_bytes, (5 + 1) * PAGE);
    assert_eq!(fp.mapped_files_bytes, (4 + 2) * PAGE);
    assert_eq!(fp.other_anon_bytes, (7 + 1) * PAGE);
    assert_eq!(fp.vm_total_bytes(), (18 + 13 + 16 + 4 + 6 + 6 + 8) * PAGE);
}

#[test]
fn apply_malloc_stats_computes_reserved_slack_and_saturates() {
    let mut fp = MacosFootprint::default();
    apply_malloc_stats(&mut fp, 12_000, 20_000);
    assert_eq!(fp.malloc_in_use_bytes, 12_000);
    assert_eq!(fp.malloc_allocated_bytes, 20_000);
    assert_eq!(fp.malloc_reserved_slack_bytes, 8_000);

    apply_malloc_stats(&mut fp, 30_000, 20_000);
    assert_eq!(fp.malloc_reserved_slack_bytes, 0);

    let with_metal = fp.with_metal_driver_allocated_bytes(65_536);
    assert_eq!(with_metal.metal_driver_allocated_bytes, Some(65_536));
}

#[test]
fn finalize_walk_flags_reports_clean_and_truncated_walks() {
    assert_eq!(finalize_walk_flags(true, false), (true, false));
    assert_eq!(finalize_walk_flags(true, true), (false, true));
    assert_eq!(finalize_walk_flags(false, false), (false, true));
    assert_eq!(finalize_walk_flags(false, true), (false, true));
}

#[test]
fn macos_footprint_matches_platform_contract() {
    let sample = macos_footprint();
    #[cfg(target_os = "macos")]
    {
        let fp = sample.expect("macOS footprint sampler returns Some on macOS");
        assert!(fp.phys_footprint_bytes.is_some_and(|b| b > 0));
        assert!(fp.complete != fp.truncated);
        assert!(fp.malloc_in_use_bytes > 0);
        assert!(fp.malloc_allocated_bytes >= fp.malloc_in_use_bytes);
        assert!(fp.vm_total_bytes() > 0);
    }
    #[cfg(not(target_os = "macos"))]
    {
        assert!(sample.is_none());
    }
}
