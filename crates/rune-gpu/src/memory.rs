//! Startup GPU memory suballocation policy.
//!
//! Stores Rune's process-wide [`GpuMemoryPolicy`] and converts it into [`crate::MemoryHints`] for
//! [`crate::DeviceDescriptor::memory_hints`]. None of `rune-gpu`'s first-party backends currently
//! read `memory_hints`; see [`GpuMemoryPolicy`] for each backend's fixed allocation behavior.

use std::ops::Range;
use std::sync::Mutex;

/// Default suballocated device-memory block-size range encoded for
/// [`GpuMemoryPolicy::MemoryUsage`] (`4 MiB..8 MiB`).
///
/// Kept for [`crate::DeviceDescriptor::memory_hints`] compatibility; Rune's first-party DX12 and
/// Vulkan allocators currently ignore `memory_hints` and always use fixed `4 MiB` blocks/slabs
/// (see [`GpuMemoryPolicy`]).
pub const MEMORY_USAGE_BLOCK_SIZE: Range<u64> = (4 * 1024 * 1024)..(8 * 1024 * 1024);

/// Startup GPU memory suballocation policy.
///
/// Configured via `rune::App::gpu_memory_policy` or `rune::set_gpu_memory_policy`, and forwarded
/// into [`crate::DeviceDescriptor::memory_hints`]. Changing the effective policy still discards or
/// restarts a prewarmed or parked GPU device, **but none of Rune's current GPU backends read
/// `memory_hints`**, so this setting has no effect on allocator block sizes:
///
/// - **DX12 (Windows):** Always uses fixed `4 MiB` placed `DEFAULT` heaps for resources up to
///   `2 MiB` with at most `64 KiB` alignment (when placed suballocation is enabled for the
///   adapter). Larger resources, `4 MiB`-aligned MSAA targets, and host-visible buffers use
///   committed allocations (`CreateCommittedResource`).
/// - **Vulkan (Linux / Android):** Always uses fixed `4 MiB` TLSF slabs for both device-local and
///   host-visible suballocations under `256 KiB` (freeing empty slabs immediately), and dedicated
///   allocations for host buffers and device images of `256 KiB` or more (subject to the device's
///   allocation-count caps). On Android, sampled-only `OPTIMAL` images of `256 KiB..=2 MiB` without
///   a driver `VkMemoryDedicatedRequirements` preference or requirement instead share isolated
///   `8 MiB` TLSF slabs (retaining up to 2 empty slabs while active, trimmed to 1 on soft trim and
///   0 on full rest or `OutOfMemory`).
/// - **Metal (macOS / iOS):** Ignored; managed directly by Metal.
/// - **WebGPU / WebGL2 (web):** Ignored; managed by the browser.
/// - **Noop:** Ignored; performs no GPU memory allocation.
///
/// Apps that previously set `GpuMemoryPolicy::Manual { block_size: (4 << 20)..(4 << 20) }` to keep
/// integrated-GPU blocks at `4 MiB` already get `4 MiB` blocks by default on DX12 and Vulkan and
/// can remove the call.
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
    /// Default policy: encodes [`crate::MemoryHints::Manual`] with [`MEMORY_USAGE_BLOCK_SIZE`]
    /// (`4 MiB..8 MiB`). Currently has no effect on backend allocators (see type-level docs).
    #[default]
    MemoryUsage,
    /// Encodes [`crate::MemoryHints::Performance`]. Currently has no effect on backend allocators
    /// (see type-level docs).
    Performance,
    /// Encodes an explicit suballocation block-size range in bytes via
    /// [`crate::MemoryHints::Manual`]. Zero or inverted bounds (`end < start`) are clamped safely
    /// to `start.max(1)..end.max(start.max(1))` so they never panic. Currently has no effect on
    /// backend allocators (see type-level docs).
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
        GpuMemoryPolicy::MemoryUsage => GpuMemoryPolicy::Manual {
            block_size: MEMORY_USAGE_BLOCK_SIZE,
        },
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
        GpuMemoryPolicy::MemoryUsage => crate::MemoryHints::Manual {
            suballocated_device_memory_block_size: MEMORY_USAGE_BLOCK_SIZE,
        },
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
