//! Pure-Rust Tier-1 Vulkan TLSF slab sizing derived from [`crate::MemoryHints`].
//!
//! Kept free of `rune-vk-ffi` types so sizing, clamping, overflow handling, and geometric growth
//! compile and unit-test on every host target without a Vulkan loader.

#![forbid(unsafe_code)]
#![cfg_attr(not(any(target_os = "linux", target_os = "android")), allow(dead_code))]

use core::ops::Range;

use crate::types::MemoryHints;

/// Minimum TLSF block size and alignment in bytes.
pub(crate) const TLSF_MIN_BLOCK: u64 = 256;
/// Alignment applied to normalized `MemoryHints::Manual` slab bounds (`4 KiB`).
pub(crate) const SLAB_ALIGN: u64 = 4 * 1024;
/// Initial Tier-1 slab size under `MemoryHints::MemoryUsage` (`256 KiB`), matching the upload ring.
pub(crate) const BASE_SLAB_SIZE: u64 = 256 * 1024;
/// Default maximum Tier-1 slab size (`4 MiB`), also used as the fixed `Performance` slab size and
/// the upper cap for persistently mapped host-visible Tier-1 slabs.
pub(crate) const DEFAULT_MAX_SLAB_SIZE: u64 = 4 * 1024 * 1024;
/// Lower clamp for `MemoryHints::Manual` slab bounds (`64 KiB`) so degenerate ranges such as `0..0`
/// cannot spawn tiny slabs that rapidly exhaust `maxMemoryAllocationCount`.
pub(crate) const MIN_MANUAL_SLAB_SIZE: u64 = 64 * 1024;
/// Upper clamp for `MemoryHints::Manual` device-local slab bounds (`256 MiB`), staying inside the
/// TLSF segregated bucket range and fitting in `usize` on 32-bit targets.
pub(crate) const MAX_MANUAL_SLAB_SIZE: u64 = 256 * 1024 * 1024;

/// Inclusive `[min, max]` capacity bounds for one Tier-1 TLSF slab class.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SlabRange {
    pub(crate) min: u64,
    pub(crate) max: u64,
}

impl SlabRange {
    pub(crate) const FIXED_DEFAULT: Self =
        Self { min: DEFAULT_MAX_SLAB_SIZE, max: DEFAULT_MAX_SLAB_SIZE };
    pub(crate) const MEMORY_USAGE: Self =
        Self { min: BASE_SLAB_SIZE, max: DEFAULT_MAX_SLAB_SIZE };

    /// Picks the next slab capacity in `self.min..=self.max` covering `needed` (the caller must
    /// ensure `needed <= self.max`), doubling `prev_max_cap` (the largest live slab in the same
    /// pool, or `0` when empty) without overflowing.
    ///
    /// When `conserve_slots` is `true`, jumps straight to `self.max` so scarce
    /// `VkDeviceMemory` slots are not spent on smaller ramp-up slabs.
    #[must_use]
    pub(crate) const fn next_capacity(
        self,
        needed: u64,
        prev_max_cap: u64,
        conserve_slots: bool,
    ) -> u64 {
        if conserve_slots || self.min == 0 || self.min >= self.max {
            return self.max;
        }
        let grown = prev_max_cap.saturating_mul(2);
        let mut target = self.min;
        if grown > target {
            target = grown;
        }
        if needed > target {
            target = needed;
        }
        if target >= self.max {
            return self.max;
        }
        // Double from `self.min` so both power-of-two ranges and custom non-power-of-two `Manual`
        // floors (for example `3 MiB..6 MiB`) stay exact on the first slab and double cleanly.
        let mut cap = self.min;
        while cap < target {
            match cap.checked_mul(2) {
                Some(next) if next < self.max => cap = next,
                _ => return self.max,
            }
        }
        cap
    }
}

/// Resolved Tier-1 slab-size ranges for device-local and host-visible Vulkan pools.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SlabSizing {
    pub(crate) gpu_only: SlabRange,
    pub(crate) host: SlabRange,
}

impl SlabSizing {
    pub(crate) const PERFORMANCE: Self =
        Self { gpu_only: SlabRange::FIXED_DEFAULT, host: SlabRange::FIXED_DEFAULT };
    pub(crate) const MEMORY_USAGE: Self =
        Self { gpu_only: SlabRange::MEMORY_USAGE, host: SlabRange::MEMORY_USAGE };

    /// Resolves Tier-1 slab-size ranges from [`MemoryHints`].
    #[must_use]
    pub(crate) fn from_memory_hints(hints: &MemoryHints) -> Self {
        match hints {
            MemoryHints::Performance => Self::PERFORMANCE,
            MemoryHints::MemoryUsage => Self::MEMORY_USAGE,
            MemoryHints::Manual { suballocated_device_memory_block_size } => {
                Self::from_manual_range(suballocated_device_memory_block_size)
            }
        }
    }

    #[must_use]
    fn from_manual_range(range: &Range<u64>) -> Self {
        let min = normalize_manual_bound(range.start);
        let max = normalize_manual_bound(range.end.max(range.start)).max(min);
        let gpu_only = SlabRange { min, max };
        // Host-visible buffers >= 256 KiB are already dedicated; cap mapped Tier-1 host slabs at
        // 4 MiB so large device-local `Manual` ranges do not over-commit GTT or small BAR heaps.
        let host_min = min.min(DEFAULT_MAX_SLAB_SIZE);
        let host_max = max.min(DEFAULT_MAX_SLAB_SIZE).max(host_min);
        Self { gpu_only, host: SlabRange { min: host_min, max: host_max } }
    }

    #[inline]
    #[must_use]
    pub(crate) const fn range(self, wants_map: bool) -> SlabRange {
        if wants_map { self.host } else { self.gpu_only }
    }
}

/// Returns `true` once live `VkDeviceMemory` allocations reach half of `max_allocations`,
/// signaling slab growth to skip smaller ramp-up steps and allocate at the pool's maximum size.
#[inline]
#[must_use]
pub(crate) const fn should_conserve_slots(live_allocations: u32, max_allocations: u32) -> bool {
    live_allocations >= max_allocations / 2
}

/// Returns the minimum fresh TLSF slab capacity guaranteed to satisfy an allocation of
/// `(size, align)` while keeping `size <= slab_cap / 2`, or `None` on arithmetic overflow.
#[inline]
#[must_use]
pub(crate) const fn min_fresh_slab_capacity(size: u64, align: u64) -> Option<u64> {
    let Some(twice) = size.checked_mul(2) else {
        return None;
    };
    let eff_align = if align > TLSF_MIN_BLOCK { align } else { TLSF_MIN_BLOCK };
    let Some(pow2_align) = eff_align.checked_next_power_of_two() else {
        return None;
    };
    let eff_size = if size > TLSF_MIN_BLOCK { size } else { TLSF_MIN_BLOCK };
    let Some(padded) = eff_size.checked_add(TLSF_MIN_BLOCK - 1) else {
        return None;
    };
    let req_size = padded & !(TLSF_MIN_BLOCK - 1);
    let Some(search_size) = req_size.checked_add(pow2_align - TLSF_MIN_BLOCK) else {
        return None;
    };
    Some(if twice > search_size { twice } else { search_size })
}

#[inline]
const fn normalize_manual_bound(raw: u64) -> u64 {
    let clamped = if raw < MIN_MANUAL_SLAB_SIZE {
        MIN_MANUAL_SLAB_SIZE
    } else if raw > MAX_MANUAL_SLAB_SIZE {
        MAX_MANUAL_SLAB_SIZE
    } else {
        raw
    };
    // `MAX_MANUAL_SLAB_SIZE` is a multiple of `SLAB_ALIGN`, so rounding up cannot overflow or
    // exceed `MAX_MANUAL_SLAB_SIZE`.
    (clamped + (SLAB_ALIGN - 1)) & !(SLAB_ALIGN - 1)
}

#[cfg(test)]
#[path = "sizing_tests.rs"]
mod tests;
