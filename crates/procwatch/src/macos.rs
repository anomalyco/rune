//! Export-time macOS physical footprint breakdown via `proc_pid_rusage`, XNU
//! `mach_vm_region_recurse`, and `malloc_zone_statistics(NULL, &stats)`.
//!
//! Designed strictly for on-demand capture export (zero steady-state frame overhead). All buckets
//! are static privacy-safe byte totals with no addresses, file paths, symbols, or object IDs.
//!
//! Because XNU disables `task_region_footprint` by default, `mach_vm_region_recurse` returns
//! VM-object page estimates rather than exact kernel ledger charges. [`MacosFootprint`] therefore
//! exports the authoritative `phys_footprint_bytes` (`ri_phys_footprint`) alongside the VM-region
//! estimate buckets and explicit `complete` / `truncated` scan flags.

/// Export-time snapshot of macOS process physical footprint (`phys_footprint`) combining
/// authoritative `proc_pid_rusage` (`ri_phys_footprint`), a bounded XNU `mach_vm_region_recurse`
/// VM-region estimate walk, and `malloc_zone_statistics(NULL, &stats)`.
///
/// The seven VM-region buckets (`iosurface_bytes`, `iokit_metal_bytes`, `malloc_zones_bytes`,
/// `stacks_bytes`, `dyld_data_dirty_bytes`, `mapped_files_bytes`, `other_anon_bytes`) are
/// VM-object estimates rather than exact additive ledger shares of `phys_footprint_bytes`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MacosFootprint {
    /// Authoritative kernel physical footprint (`proc_pid_rusage` / `RUSAGE_INFO_V4`
    /// `ri_phys_footprint`, matching Activity Monitor and jetsam).
    pub phys_footprint_bytes: Option<u64>,
    /// `true` when the `mach_vm_region_recurse` walk reached the end of the address space cleanly
    /// without hitting the region cap, submap depth cap, or an unexpected Mach error.
    pub complete: bool,
    /// `true` when the VM walk stopped early (region cap, submap depth cap, non-advancing range,
    /// or mid-walk Mach error), so VM-region estimate buckets are partial.
    pub truncated: bool,
    /// `VM_MEMORY_IOSURFACE` (88) non-reusable resident/dirty + compressed VM-region estimate.
    pub iosurface_bytes: u64,
    /// `VM_MEMORY_IOKIT` (21) and `VM_MEMORY_IOACCELERATOR` (100) non-reusable resident/dirty +
    /// compressed VM-region estimate (Metal and GPU driver allocations).
    pub iokit_metal_bytes: u64,
    /// `VM_MEMORY_MALLOC*` VM-region dirty + compressed estimate.
    pub malloc_zones_bytes: u64,
    /// `malloc_zone_statistics(NULL, &stats).size_in_use`: live bytes handed out by libmalloc.
    pub malloc_in_use_bytes: u64,
    /// `malloc_zone_statistics(NULL, &stats).size_allocated`: total bytes allocated across all
    /// libmalloc zones in the process.
    pub malloc_allocated_bytes: u64,
    /// `size_allocated.saturating_sub(size_in_use)`: reserved allocator slack retained inside
    /// libmalloc zones (not necessarily dirty physical pages).
    pub malloc_reserved_slack_bytes: u64,
    /// `VM_MEMORY_STACK` (30) dirty + compressed thread stack VM-region estimate.
    pub stacks_bytes: u64,
    /// Dirty + compressed VM-region estimate in dyld, Objective-C/Swift runtime, AppKit,
    /// Foundation, LayerKit, CoreGraphics, CoreUI, and libdispatch regions.
    pub dyld_data_dirty_bytes: u64,
    /// Remaining file-backed (`external_pager != 0`) dirty + compressed VM-region estimate.
    pub mapped_files_bytes: u64,
    /// Remaining private anonymous dirty + compressed VM-region estimate (including any XNU
    /// synthetic non-volatile purgeable ledger region).
    pub other_anon_bytes: u64,
    /// Optional O(1) Metal driver allocation counter (`-[MTLDevice currentAllocatedSize]`),
    /// populated by callers with a live `MTLDevice`.
    pub metal_driver_allocated_bytes: Option<u64>,
}

impl MacosFootprint {
    /// Attaches an O(1) `-[MTLDevice currentAllocatedSize]` reading to this footprint breakdown.
    #[inline]
    pub const fn with_metal_driver_allocated_bytes(mut self, bytes: u64) -> Self {
        self.metal_driver_allocated_bytes = Some(bytes);
        self
    }

    /// Saturating sum of all seven VM-region estimate buckets (distinct from authoritative
    /// [`Self::phys_footprint_bytes`]).
    #[inline]
    pub const fn vm_total_bytes(&self) -> u64 {
        self.iosurface_bytes
            .saturating_add(self.iokit_metal_bytes)
            .saturating_add(self.malloc_zones_bytes)
            .saturating_add(self.stacks_bytes)
            .saturating_add(self.dyld_data_dirty_bytes)
            .saturating_add(self.mapped_files_bytes)
            .saturating_add(self.other_anon_bytes)
    }
}

/// Samples a privacy-safe breakdown of macOS `phys_footprint` via `proc_pid_rusage`, a single
/// bounded `mach_vm_region_recurse` walk, and `malloc_zone_statistics(NULL, &stats)`.
///
/// Returns `None` on non-macOS targets (Windows, Linux, iOS, Android, `wasm32`) or if the initial
/// Mach VM walk fails with an unexpected kernel error before scanning any regions.
pub fn macos_footprint() -> Option<MacosFootprint> {
    #[cfg(target_os = "macos")]
    {
        sample_macos_footprint()
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

// XNU `<mach/vm_region.h>` share-mode constants used to filter non-private shared mappings.
#[cfg(any(target_os = "macos", test))]
pub(crate) const SM_EMPTY: u8 = 3;
#[cfg(any(target_os = "macos", test))]
pub(crate) const SM_SHARED: u8 = 4;
#[cfg(any(target_os = "macos", test))]
pub(crate) const SM_TRUESHARED: u8 = 5;
#[cfg(any(target_os = "macos", test))]
pub(crate) const SM_SHARED_ALIASED: u8 = 7;

// XNU `<mach/vm_statistics.h>` user_tag constants.
#[cfg(any(target_os = "macos", test))]
pub(crate) const VM_MEMORY_MALLOC: u32 = 1;
#[cfg(any(target_os = "macos", test))]
pub(crate) const VM_MEMORY_MALLOC_SMALL: u32 = 2;
#[cfg(any(target_os = "macos", test))]
pub(crate) const VM_MEMORY_MALLOC_LARGE: u32 = 3;
#[cfg(any(target_os = "macos", test))]
pub(crate) const VM_MEMORY_MALLOC_HUGE: u32 = 4;
#[cfg(any(target_os = "macos", test))]
pub(crate) const VM_MEMORY_SBRK: u32 = 5;
#[cfg(any(target_os = "macos", test))]
pub(crate) const VM_MEMORY_REALLOC: u32 = 6;
#[cfg(any(target_os = "macos", test))]
pub(crate) const VM_MEMORY_MALLOC_TINY: u32 = 7;
#[cfg(any(target_os = "macos", test))]
pub(crate) const VM_MEMORY_MALLOC_LARGE_REUSABLE: u32 = 8;
#[cfg(any(target_os = "macos", test))]
pub(crate) const VM_MEMORY_MALLOC_LARGE_REUSED: u32 = 9;
#[cfg(any(target_os = "macos", test))]
pub(crate) const VM_MEMORY_MALLOC_NANO: u32 = 11;
#[cfg(any(target_os = "macos", test))]
pub(crate) const VM_MEMORY_MALLOC_MEDIUM: u32 = 12;
#[cfg(any(target_os = "macos", test))]
pub(crate) const VM_MEMORY_MALLOC_PROB_GUARD: u32 = 13;
#[cfg(any(target_os = "macos", test))]
pub(crate) const VM_MEMORY_IOKIT: u32 = 21;
#[cfg(any(target_os = "macos", test))]
pub(crate) const VM_MEMORY_STACK: u32 = 30;
#[cfg(any(target_os = "macos", test))]
pub(crate) const VM_MEMORY_DYLIB: u32 = 33;
#[cfg(any(target_os = "macos", test))]
pub(crate) const VM_MEMORY_OBJC_DISPATCHERS: u32 = 34;
#[cfg(any(target_os = "macos", test))]
pub(crate) const VM_MEMORY_APPKIT: u32 = 40;
#[cfg(any(target_os = "macos", test))]
pub(crate) const VM_MEMORY_FOUNDATION: u32 = 41;
#[cfg(any(target_os = "macos", test))]
pub(crate) const VM_MEMORY_COREGRAPHICS: u32 = 42;
#[cfg(any(target_os = "macos", test))]
pub(crate) const VM_MEMORY_CORESERVICES: u32 = 43;
#[cfg(any(target_os = "macos", test))]
pub(crate) const VM_MEMORY_LAYERKIT: u32 = 51;
#[cfg(any(target_os = "macos", test))]
pub(crate) const VM_MEMORY_CGIMAGE: u32 = 52;
#[cfg(any(target_os = "macos", test))]
pub(crate) const VM_MEMORY_TCMALLOC: u32 = 53;
#[cfg(any(target_os = "macos", test))]
pub(crate) const VM_MEMORY_COREGRAPHICS_DATA: u32 = 54;
#[cfg(any(target_os = "macos", test))]
pub(crate) const VM_MEMORY_COREGRAPHICS_SHARED: u32 = 55;
#[cfg(any(target_os = "macos", test))]
pub(crate) const VM_MEMORY_COREGRAPHICS_FRAMEBUFFERS: u32 = 56;
#[cfg(any(target_os = "macos", test))]
pub(crate) const VM_MEMORY_COREGRAPHICS_BACKINGSTORES: u32 = 57;
#[cfg(any(target_os = "macos", test))]
pub(crate) const VM_MEMORY_COREGRAPHICS_XALLOC: u32 = 58;
#[cfg(any(target_os = "macos", test))]
pub(crate) const VM_MEMORY_DYLD: u32 = 60;
#[cfg(any(target_os = "macos", test))]
pub(crate) const VM_MEMORY_DYLD_MALLOC: u32 = 61;
#[cfg(any(target_os = "macos", test))]
pub(crate) const VM_MEMORY_OS_ALLOC_ONCE: u32 = 73;
#[cfg(any(target_os = "macos", test))]
pub(crate) const VM_MEMORY_LIBDISPATCH: u32 = 74;
#[cfg(any(target_os = "macos", test))]
pub(crate) const VM_MEMORY_COREUI: u32 = 76;
#[cfg(any(target_os = "macos", test))]
pub(crate) const VM_MEMORY_SWIFT_RUNTIME: u32 = 82;
#[cfg(any(target_os = "macos", test))]
pub(crate) const VM_MEMORY_SWIFT_METADATA: u32 = 83;
#[cfg(any(target_os = "macos", test))]
pub(crate) const VM_MEMORY_IOSURFACE: u32 = 88;
#[cfg(any(target_os = "macos", test))]
pub(crate) const VM_MEMORY_IOACCELERATOR: u32 = 100;

#[cfg(target_os = "macos")]
pub(crate) type MachBoolean = libc::boolean_t;
#[cfg(all(not(target_os = "macos"), test))]
pub(crate) type MachBoolean = i32;

/// Mirrors XNU `struct vm_region_submap_info_64` under `#pragma pack(push, 4)`
/// (`osfmk/mach/vm_region.h`, v2 layout, 76 bytes = 19 `natural_t` words).
#[cfg(any(target_os = "macos", test))]
#[allow(dead_code)] // Full ABI layout; not every kernel field is read by bucketing.
#[repr(C, packed(4))]
#[derive(Clone, Copy)]
pub(crate) struct VmRegionSubmapInfo64 {
    pub(crate) protection: i32,
    pub(crate) max_protection: i32,
    pub(crate) inheritance: u32,
    pub(crate) offset: u64,
    pub(crate) user_tag: u32,
    pub(crate) pages_resident: u32,
    pub(crate) pages_shared_now_private: u32,
    pub(crate) pages_swapped_out: u32,
    pub(crate) pages_dirtied: u32,
    pub(crate) ref_count: u32,
    pub(crate) shadow_depth: u16,
    pub(crate) external_pager: u8,
    pub(crate) share_mode: u8,
    pub(crate) is_submap: MachBoolean,
    pub(crate) behavior: i32,
    pub(crate) object_id: u32,
    pub(crate) user_wired_count: u16,
    pub(crate) flags: u16,
    pub(crate) pages_reusable: u32,
    pub(crate) object_id_full: u64,
}

#[cfg(any(target_os = "macos", test))]
impl Default for VmRegionSubmapInfo64 {
    fn default() -> Self {
        Self {
            protection: 0,
            max_protection: 0,
            inheritance: 0,
            offset: 0,
            user_tag: 0,
            pages_resident: 0,
            pages_shared_now_private: 0,
            pages_swapped_out: 0,
            pages_dirtied: 0,
            ref_count: 0,
            shadow_depth: 0,
            external_pager: 0,
            share_mode: 0,
            is_submap: 0,
            behavior: 0,
            object_id: 0,
            user_wired_count: 0,
            flags: 0,
            pages_reusable: 0,
            object_id_full: 0,
        }
    }
}

/// `VM_REGION_SUBMAP_INFO_V2_COUNT_64` (`76 / 4 = 19` `natural_t` words).
#[cfg(any(target_os = "macos", test))]
pub(crate) const VM_REGION_SUBMAP_INFO_COUNT_64: u32 =
    (std::mem::size_of::<VmRegionSubmapInfo64>() / std::mem::size_of::<u32>()) as u32;

#[cfg(any(target_os = "macos", test))]
const _: () = {
    use std::mem::{align_of, offset_of, size_of};
    assert!(size_of::<VmRegionSubmapInfo64>() == 76);
    assert!(align_of::<VmRegionSubmapInfo64>() == 4);
    assert!(VM_REGION_SUBMAP_INFO_COUNT_64 == 19);
    assert!(offset_of!(VmRegionSubmapInfo64, offset) == 12);
    assert!(offset_of!(VmRegionSubmapInfo64, user_tag) == 20);
    assert!(offset_of!(VmRegionSubmapInfo64, pages_resident) == 24);
    assert!(offset_of!(VmRegionSubmapInfo64, pages_swapped_out) == 32);
    assert!(offset_of!(VmRegionSubmapInfo64, pages_dirtied) == 36);
    assert!(offset_of!(VmRegionSubmapInfo64, external_pager) == 46);
    assert!(offset_of!(VmRegionSubmapInfo64, share_mode) == 47);
    assert!(offset_of!(VmRegionSubmapInfo64, is_submap) == 48);
    assert!(offset_of!(VmRegionSubmapInfo64, pages_reusable) == 64);
    assert!(offset_of!(VmRegionSubmapInfo64, object_id_full) == 68);
};

#[cfg(any(target_os = "macos", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum VmBucket {
    Iosurface,
    IokitMetal,
    MallocZones,
    Stacks,
    DyldDataDirty,
    MappedFiles,
    OtherAnon,
}

#[cfg(any(target_os = "macos", test))]
pub(crate) const fn classify_region(user_tag: u32, external_pager: u8) -> VmBucket {
    match user_tag {
        VM_MEMORY_IOSURFACE => VmBucket::Iosurface,
        VM_MEMORY_IOKIT | VM_MEMORY_IOACCELERATOR => VmBucket::IokitMetal,
        VM_MEMORY_MALLOC
        | VM_MEMORY_MALLOC_SMALL
        | VM_MEMORY_MALLOC_LARGE
        | VM_MEMORY_MALLOC_HUGE
        | VM_MEMORY_SBRK
        | VM_MEMORY_REALLOC
        | VM_MEMORY_MALLOC_TINY
        | VM_MEMORY_MALLOC_LARGE_REUSABLE
        | VM_MEMORY_MALLOC_LARGE_REUSED
        | VM_MEMORY_MALLOC_NANO
        | VM_MEMORY_MALLOC_MEDIUM
        | VM_MEMORY_MALLOC_PROB_GUARD
        | VM_MEMORY_TCMALLOC => VmBucket::MallocZones,
        VM_MEMORY_STACK => VmBucket::Stacks,
        VM_MEMORY_DYLIB
        | VM_MEMORY_OBJC_DISPATCHERS
        | VM_MEMORY_APPKIT
        | VM_MEMORY_FOUNDATION
        | VM_MEMORY_COREGRAPHICS
        | VM_MEMORY_CORESERVICES
        | VM_MEMORY_LAYERKIT
        | VM_MEMORY_CGIMAGE
        | VM_MEMORY_COREGRAPHICS_DATA
        | VM_MEMORY_COREGRAPHICS_SHARED
        | VM_MEMORY_COREGRAPHICS_FRAMEBUFFERS
        | VM_MEMORY_COREGRAPHICS_BACKINGSTORES
        | VM_MEMORY_COREGRAPHICS_XALLOC
        | VM_MEMORY_DYLD
        | VM_MEMORY_DYLD_MALLOC
        | VM_MEMORY_OS_ALLOC_ONCE
        | VM_MEMORY_LIBDISPATCH
        | VM_MEMORY_COREUI
        | VM_MEMORY_SWIFT_RUNTIME
        | VM_MEMORY_SWIFT_METADATA => VmBucket::DyldDataDirty,
        _ if external_pager != 0 => VmBucket::MappedFiles,
        _ => VmBucket::OtherAnon,
    }
}

#[cfg(any(target_os = "macos", test))]
pub(crate) fn accumulate_region(
    out: &mut MacosFootprint,
    info: &VmRegionSubmapInfo64,
    page_size: u64,
) {
    let is_submap = info.is_submap;
    if is_submap != 0 {
        return;
    }
    let share_mode = info.share_mode;
    if share_mode == SM_EMPTY {
        return;
    }
    let user_tag = info.user_tag;
    let external_pager = info.external_pager;
    let pages_resident = info.pages_resident;
    let pages_shared_now_private = info.pages_shared_now_private;
    let pages_swapped_out = info.pages_swapped_out;
    let pages_dirtied = info.pages_dirtied;
    let pages_reusable = info.pages_reusable;

    let bucket = classify_region(user_tag, external_pager);
    let pages = match bucket {
        VmBucket::Iosurface | VmBucket::IokitMetal => {
            // IOSurface and IOAccelerator/Metal pages can be resident or shared with WindowServer
            // without CPU pmap dirty bits set; exclude reusable/volatile pages so only active
            // resident/dirty + compressed pages are accounted.
            let active = pages_resident
                .saturating_sub(pages_reusable)
                .max(pages_dirtied);
            u64::from(active).saturating_add(u64::from(pages_swapped_out))
        }
        _ => {
            if matches!(share_mode, SM_SHARED | SM_TRUESHARED | SM_SHARED_ALIASED) {
                return;
            }
            let dirty = pages_dirtied.max(pages_shared_now_private);
            u64::from(dirty).saturating_add(u64::from(pages_swapped_out))
        }
    };
    let bytes = pages.saturating_mul(page_size);
    if bytes == 0 {
        return;
    }
    let slot = match bucket {
        VmBucket::Iosurface => &mut out.iosurface_bytes,
        VmBucket::IokitMetal => &mut out.iokit_metal_bytes,
        VmBucket::MallocZones => &mut out.malloc_zones_bytes,
        VmBucket::Stacks => &mut out.stacks_bytes,
        VmBucket::DyldDataDirty => &mut out.dyld_data_dirty_bytes,
        VmBucket::MappedFiles => &mut out.mapped_files_bytes,
        VmBucket::OtherAnon => &mut out.other_anon_bytes,
    };
    *slot = slot.saturating_add(bytes);
}

#[cfg(any(target_os = "macos", test))]
pub(crate) fn apply_malloc_stats(out: &mut MacosFootprint, size_in_use: u64, size_allocated: u64) {
    out.malloc_in_use_bytes = size_in_use;
    out.malloc_allocated_bytes = size_allocated;
    out.malloc_reserved_slack_bytes = size_allocated.saturating_sub(size_in_use);
}

#[cfg(any(target_os = "macos", test))]
pub(crate) const fn finalize_walk_flags(ended_cleanly: bool, hit_submap_cap: bool) -> (bool, bool) {
    let complete = ended_cleanly && !hit_submap_cap;
    (complete, !complete)
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn sample_macos_footprint() -> Option<MacosFootprint> {
    const MAX_REGIONS: usize = 16_384;
    const MAX_SUBMAP_DEPTH: u32 = 16;
    #[cfg(target_arch = "aarch64")]
    const FALLBACK_PAGE_SIZE: u64 = 16_384;
    #[cfg(not(target_arch = "aarch64"))]
    const FALLBACK_PAGE_SIZE: u64 = 4_096;

    unsafe extern "C" {
        static mach_task_self_: libc::mach_port_t;
        fn mach_vm_region_recurse(
            target_task: libc::mach_port_t,
            address: *mut libc::mach_vm_address_t,
            size: *mut libc::mach_vm_size_t,
            nesting_depth: *mut libc::natural_t,
            info: *mut libc::c_int,
            info_cnt: *mut libc::mach_msg_type_number_t,
        ) -> libc::kern_return_t;
    }

    // SAFETY: `vm_page_size` is initialized by libSystem at process startup; `sysconf` is a
    // standard POSIX fallback if it ever reports 0.
    let page_size = unsafe {
        let ps = libc::vm_page_size as u64;
        if ps != 0 {
            ps
        } else {
            let sc = libc::sysconf(libc::_SC_PAGESIZE);
            if sc > 0 { sc as u64 } else { FALLBACK_PAGE_SIZE }
        }
    };

    // SAFETY: `mach_task_self_` is initialized by libSystem before `main` and holds the current
    // task's Mach port (matching `<mach/mach_init.h>`'s `mach_task_self()` macro without calling
    // `libc`'s deprecated wrapper).
    let task = unsafe { mach_task_self_ };
    let mut out = MacosFootprint {
        phys_footprint_bytes: crate::rusage(std::process::id() as i32)
            .map(|u| u.ri_phys_footprint),
        ..MacosFootprint::default()
    };
    let mut address: libc::mach_vm_address_t = 0;
    let mut saw_region = false;
    let mut ended_cleanly = false;
    let mut hit_submap_cap = false;

    for _ in 0..MAX_REGIONS {
        let mut size: libc::mach_vm_size_t = 0;
        let mut depth: libc::natural_t = MAX_SUBMAP_DEPTH;
        let mut info = VmRegionSubmapInfo64::default();
        let mut count: libc::mach_msg_type_number_t = VM_REGION_SUBMAP_INFO_COUNT_64;
        let prev_address = address;
        // SAFETY: `info` matches XNU's `vm_region_submap_info_64` v2 layout (`packed(4)`,
        // 76 bytes = 19 `natural_t` words) and every pointer refers to a writable stack slot.
        let kr = unsafe {
            mach_vm_region_recurse(
                task,
                &mut address,
                &mut size,
                &mut depth,
                std::ptr::from_mut(&mut info).cast::<libc::c_int>(),
                &mut count,
            )
        };
        if kr == libc::KERN_INVALID_ADDRESS {
            ended_cleanly = true;
            break;
        }
        if kr != libc::KERN_SUCCESS {
            if !saw_region {
                return None;
            }
            break;
        }
        saw_region = true;

        if info.is_submap != 0 {
            hit_submap_cap = true;
        } else {
            accumulate_region(&mut out, &info, page_size);
        }

        if size == 0 {
            break;
        }
        let Some(next) = address.checked_add(size) else {
            ended_cleanly = true;
            break;
        };
        if next <= prev_address {
            break;
        }
        address = next;
    }

    let (complete, truncated) = finalize_walk_flags(ended_cleanly, hit_submap_cap);
    out.complete = complete;
    out.truncated = truncated;

    let mut stats = std::mem::MaybeUninit::<libc::malloc_statistics_t>::zeroed();
    // SAFETY: `stats` is a zeroed `malloc_statistics_t`; passing NULL sums across all process
    // malloc zones.
    unsafe {
        libc::malloc_zone_statistics(std::ptr::null_mut(), stats.as_mut_ptr());
        let stats = stats.assume_init();
        apply_malloc_stats(&mut out, stats.size_in_use as u64, stats.size_allocated as u64);
    }

    if !saw_region && out.malloc_allocated_bytes == 0 && out.phys_footprint_bytes.is_none() {
        return None;
    }
    Some(out)
}

#[cfg(test)]
#[path = "macos_tests.rs"]
mod tests;
