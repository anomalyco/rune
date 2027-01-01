//! Startup GPU memory suballocation policy.
//!
//! Stores Rune's process-wide [`GpuMemoryPolicy`] and converts it into [`crate::MemoryHints`] for
//! [`crate::DeviceDescriptor::memory_hints`]. See [`GpuMemoryPolicy`] for per-backend behavior.

use std::ops::Range;
use std::sync::Mutex;

/// Legacy default suballocated device-memory block-size range (`4 MiB..8 MiB`).
///
/// Kept for compatibility with callers referencing the constant directly;
/// [`GpuMemoryPolicy::MemoryUsage`] now encodes [`crate::MemoryHints::MemoryUsage`] so Vulkan can
/// grow Tier-1 slabs geometrically from `256 KiB` up to `4 MiB` (see [`GpuMemoryPolicy`]).
pub const MEMORY_USAGE_BLOCK_SIZE: Range<u64> = (4 * 1024 * 1024)..(8 * 1024 * 1024);

/// Startup GPU memory suballocation policy.
///
/// Configured via `rune::App::gpu_memory_policy` or `rune::set_gpu_memory_policy`, and forwarded
/// into [`crate::DeviceDescriptor::memory_hints`]. Changing the effective policy discards or
/// restarts a prewarmed or parked GPU device. Per-backend behavior:
///
/// - **Vulkan (Linux / Android):** Reads `memory_hints` for Tier-1 TLSF slabs (suballocations
///   under `256 KiB`, plus device-local buffers that fit; empty slabs are freed immediately):
///   - [`Self::MemoryUsage`] (`MemoryHints::MemoryUsage`): starts each pool at `256 KiB` and
///     doubles up to `4 MiB` as the pool fills (jumping to `4 MiB` once half of
///     `maxMemoryAllocationCount` is in use).
///   - [`Self::Performance`] (`MemoryHints::Performance`): fixed `4 MiB` slabs.
///   - [`Self::Manual`] (`MemoryHints::Manual`): clamps bounds to `64 KiB..=256 MiB`, aligns up to
///     `4 KiB`, and doubles from `min` to `max`; persistently mapped host-visible Tier-1 slabs are
///     capped at `4 MiB`.
///
///   Host buffers and device images of `256 KiB` or more use dedicated allocations (subject to the
///   device's allocation-count caps). On Android, sampled-only `OPTIMAL` images of
///   `256 KiB..=2 MiB` without a driver `VkMemoryDedicatedRequirements` preference or requirement
///   instead share isolated `8 MiB` TLSF slabs (retaining up to 2 empty slabs while active, trimmed
///   to 1 on soft trim and 0 on full rest or `OutOfMemory`).
/// - **DX12 (Windows):** Currently ignores `memory_hints`; always uses fixed `4 MiB` placed
///   `DEFAULT` heaps for resources up to `2 MiB` with at most `64 KiB` alignment (when placed
///   suballocation is enabled for the adapter). Larger resources, `4 MiB`-aligned MSAA targets,
///   and host-visible buffers use committed allocations (`CreateCommittedResource`).
/// - **Metal (macOS / iOS):** Ignored; managed directly by Metal.
/// - **WebGPU / WebGL2 (web):** Ignored; managed by the browser.
/// - **Noop:** Ignored; performs no GPU memory allocation.
///
/// # Example
///
/// ```
/// use rune_gpu::GpuMemoryPolicy;
///
/// let policy = GpuMemoryPolicy::Manual {
///     block_size: (4 * 1024 * 1024)..(16 * 1024 * 1024),
/// };
/// assert_eq!(GpuMemoryPolicy::default(), GpuMemoryPolicy::MemoryUsage);
/// assert_ne!(policy, GpuMemoryPolicy::default());
/// ```
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum GpuMemoryPolicy {
    /// Default policy: encodes [`crate::MemoryHints::MemoryUsage`]. On Vulkan, Tier-1 TLSF slabs
    /// start at `256 KiB` and double up to `4 MiB` per pool (see type-level docs).
    #[default]
    MemoryUsage,
    /// Encodes [`crate::MemoryHints::Performance`]. On Vulkan, Tier-1 TLSF slabs stay fixed at
    /// `4 MiB` (see type-level docs).
    Performance,
    /// Encodes an explicit suballocation block-size range in bytes via
    /// [`crate::MemoryHints::Manual`]. Zero or inverted bounds (`end < start`) are clamped safely
    /// to `start.max(1)..end.max(start.max(1))` so they never panic. Honored by the Vulkan
    /// allocator (see type-level docs).
    Manual {
        /// Requested suballocated device-memory block-size range in bytes (`min..max`).
        block_size: Range<u64>,
    },
}

/// Active process-wide startup policy; defaults to `MemoryUsage`.
static POLICY: Mutex<GpuMemoryPolicy> = Mutex::new(GpuMemoryPolicy::MemoryUsage);

/// Clamps `range` so its lower bound is at least 1 byte and `end >= start`, preventing empty
/// zero-byte or inverted bounds in [`crate::MemoryHints::Manual`].
fn normalize_block_size(range: &Range<u64>) -> Range<u64> {
    let start = range.start.max(1);
    let end = range.end.max(start);
    start..end
}

fn normalize(policy: &GpuMemoryPolicy) -> GpuMemoryPolicy {
    match policy {
        GpuMemoryPolicy::MemoryUsage => GpuMemoryPolicy::MemoryUsage,
        GpuMemoryPolicy::Performance => GpuMemoryPolicy::Performance,
        GpuMemoryPolicy::Manual { block_size } => GpuMemoryPolicy::Manual {
            block_size: normalize_block_size(block_size),
        },
    }
}

/// Sets the process-wide startup GPU memory policy for devices created from now on.
///
/// Returns `true` when the effective policy changed, so a caller with a prewarmed or parked GPU
/// built under the previous policy can discard or restart it.
pub fn choose(policy: GpuMemoryPolicy) -> bool {
    let mut current = POLICY.lock().unwrap_or_else(|e| e.into_inner());
    let changed = normalize(&current) != normalize(&policy);
    *current = policy;
    changed
}

/// Returns the currently configured process-wide startup GPU memory policy.
pub fn current() -> GpuMemoryPolicy {
    POLICY.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Converts `policy` to [`crate::MemoryHints`], clamping degenerate `Manual` ranges safely.
pub fn to_wgpu_hints(policy: &GpuMemoryPolicy) -> crate::MemoryHints {
    match policy {
        GpuMemoryPolicy::MemoryUsage => crate::MemoryHints::MemoryUsage,
        GpuMemoryPolicy::Performance => crate::MemoryHints::Performance,
        GpuMemoryPolicy::Manual { block_size } => crate::MemoryHints::Manual {
            suballocated_device_memory_block_size: normalize_block_size(block_size),
        },
    }
}

/// Returns [`crate::MemoryHints`] for the currently configured process-wide startup policy.
pub fn wgpu_hints() -> crate::MemoryHints {
    // Map the policy under the lock instead of cloning it out first (`to_wgpu_hints` never locks).
    let policy = POLICY.lock().unwrap_or_else(|e| e.into_inner());
    to_wgpu_hints(&policy)
}

#[cfg(test)]
#[path = "memory_tests.rs"]
mod tests;
