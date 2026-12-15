//! Internal GPU resource counters and allocator reports matching `wgpu-types` 30.0.1.

use core::fmt;
use core::ops::Range;
#[cfg(feature = "test-gpu-counters")]
use core::sync::atomic::{AtomicIsize, Ordering};

pub struct InternalCounter {
    #[cfg(feature = "test-gpu-counters")]
    value: AtomicIsize,
}

impl InternalCounter {
    #[inline]
    #[must_use]
    pub const fn new() -> Self {
        Self {
            #[cfg(feature = "test-gpu-counters")]
            value: AtomicIsize::new(0),
        }
    }

    #[cfg(feature = "test-gpu-counters")]
    #[inline]
    pub fn read(&self) -> isize {
        self.value.load(Ordering::Relaxed)
    }

    #[cfg(not(feature = "test-gpu-counters"))]
    #[inline]
    #[must_use]
    pub fn read(&self) -> isize {
        0
    }

    #[cfg(feature = "test-gpu-counters")]
    #[inline]
    pub fn take(&self) -> isize {
        self.value.swap(0, Ordering::Relaxed)
    }

    #[cfg(not(feature = "test-gpu-counters"))]
    #[inline]
    #[must_use]
    pub fn take(&self) -> isize {
        0
    }

    #[inline]
    pub fn add(&self, _val: isize) {
        #[cfg(feature = "test-gpu-counters")]
        self.value.fetch_add(_val, Ordering::Relaxed);
    }

    #[inline]
    pub fn sub(&self, _val: isize) {
        #[cfg(feature = "test-gpu-counters")]
        self.value.fetch_add(-_val, Ordering::Relaxed);
    }

    #[inline]
    pub fn set(&self, _val: isize) {
        #[cfg(feature = "test-gpu-counters")]
        self.value.store(_val, Ordering::Relaxed);
    }
}

impl Clone for InternalCounter {
    fn clone(&self) -> Self {
        Self {
            #[cfg(feature = "test-gpu-counters")]
            value: AtomicIsize::new(self.read()),
        }
    }
}

impl Default for InternalCounter {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for InternalCounter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.read().fmt(f)
    }
}

#[derive(Clone, Debug, Default)]
pub struct HalCounters {
    pub buffers: InternalCounter,
    pub textures: InternalCounter,
    pub texture_views: InternalCounter,
    pub bind_groups: InternalCounter,
    pub bind_group_layouts: InternalCounter,
    pub render_pipelines: InternalCounter,
    pub compute_pipelines: InternalCounter,
    pub ray_tracing_pipelines: InternalCounter,
    pub pipeline_layouts: InternalCounter,
    pub samplers: InternalCounter,
    pub command_encoders: InternalCounter,
    pub shader_modules: InternalCounter,
    pub query_sets: InternalCounter,
    pub fences: InternalCounter,
    pub buffer_memory: InternalCounter,
    pub texture_memory: InternalCounter,
    pub acceleration_structure_memory: InternalCounter,
    pub memory_allocations: InternalCounter,
}

#[derive(Clone, Debug, Default)]
pub struct CoreCounters {}

#[derive(Clone, Debug, Default)]
pub struct InternalCounters {
    pub core: CoreCounters,
    pub hal: HalCounters,
}

#[derive(Clone)]
pub struct AllocationReport {
    pub name: String,
    pub offset: u64,
    pub size: u64,
}

#[derive(Clone, Debug)]
pub struct MemoryBlockReport {
    pub size: u64,
    pub allocations: Range<usize>,
}

#[derive(Clone)]
pub struct AllocatorReport {
    pub allocations: Vec<AllocationReport>,
    pub blocks: Vec<MemoryBlockReport>,
    pub total_allocated_bytes: u64,
    pub total_reserved_bytes: u64,
}

impl fmt::Debug for AllocationReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = if self.name.is_empty() {
            "--"
        } else {
            self.name.as_str()
        };
        write!(f, "{name:?}: {} B", self.size)
    }
}

impl fmt::Debug for AllocatorReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AllocatorReport")
            .field("total_allocated_bytes", &self.total_allocated_bytes)
            .field("total_reserved_bytes", &self.total_reserved_bytes)
            .field("blocks", &self.blocks.len())
            .field("allocations", &self.allocations.len())
            .finish()
    }
}
