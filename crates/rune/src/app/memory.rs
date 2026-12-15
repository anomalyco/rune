//! Per-island web memory inspection types ([`IslandMemory`], [`SurfaceConfigSummary`],
//! [`RuntimeMemory`], [`IslandMemorySharing`], [`SharedIslandMemory`]).
//!
//! Exposed via [`crate::AppHandle::memory`] (primary web canvas, including one app-wide
//! [`SharedIslandMemory`] report) and [`crate::IslandHandle::memory`] (sibling web islands, with
//! `shared: None` so summing primary and sibling snapshots never double-counts shared resources).

use crate::render::GpuResourceUsage;

/// Physical configuration of a live canvas [`wgpu::Surface`], allowing a host to estimate the
/// browser's swap-buffer pool (typically 3–4 buffers of [`Self::single_buffer_bytes`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SurfaceConfigSummary {
    /// Configured physical canvas width in pixels.
    pub width: u32,
    /// Configured physical canvas height in pixels.
    pub height: u32,
    /// Configured surface pixel format.
    pub format: rune_gpu::TextureFormat,
    /// Logical bytes per pixel for [`Self::format`].
    pub bytes_per_pixel: u32,
    /// Configured surface texture usages.
    pub usage: rune_gpu::TextureUsages,
}

impl SurfaceConfigSummary {
    /// Builds a summary for a configured `(width, height, format, usage)` surface, deriving
    /// [`Self::bytes_per_pixel`] from `format`.
    #[inline]
    pub fn new(
        width: u32,
        height: u32,
        format: rune_gpu::TextureFormat,
        usage: rune_gpu::TextureUsages,
    ) -> Self {
        Self {
            width,
            height,
            format,
            bytes_per_pixel: format.block_copy_size(None).unwrap_or(4),
            usage,
        }
    }

    /// Builds a summary directly from an active [`wgpu::SurfaceConfiguration`].
    #[inline]
    pub fn from_config(config: &rune_gpu::SurfaceConfiguration) -> Self {
        Self::new(config.width, config.height, config.format, config.usage)
    }

    /// Logical byte size of one full surface buffer (`width * height * bytes_per_pixel`).
    #[inline]
    pub const fn single_buffer_bytes(&self) -> u64 {
        (self.width as u64)
            .saturating_mul(self.height as u64)
            .saturating_mul(self.bytes_per_pixel as u64)
    }

    /// Estimated logical swap-pool bytes for `buffers` surface buffers
    /// (`single_buffer_bytes() * buffers`).
    #[inline]
    pub const fn estimated_swap_pool_bytes(&self, buffers: u32) -> u64 {
        self.single_buffer_bytes().saturating_mul(buffers as u64)
    }
}

/// Per-island CPU heap memory estimate (in bytes), excluding shared font collections.
///
/// Values are order-of-magnitude estimates derived from the island's live retained tree, layout
/// and virtual-list arenas, paint/interaction tables, shaped text caches, and CPU glyph atlas.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct RuntimeMemory {
    /// Retained element tree arenas, node tables, paths, keys, boxes, and deduplicated handlers.
    pub retained_tree_bytes: u64,
    /// Taffy layout storage, commit apply scratch, layout-read tables, and mounted/parked virtuals.
    pub layout_bytes: u64,
    /// Paint instance/mark buffers, paint scratch/keep, hit-test/motion/scroll tables, animation
    /// scene, and CPU image backing pages.
    pub paint_interaction_bytes: u64,
    /// Per-instance shaped text caches, glyph/icon caches, and private font metadata (excluding
    /// shared font collections reported in [`SharedIslandMemory::font_collection_bytes`]).
    pub text_caches_bytes: u64,
    /// CPU glyph mask atlas shadow pages, sparse masks, and CPU Windfoil outline texels.
    pub cpu_glyph_atlas_bytes: u64,
}

impl RuntimeMemory {
    /// Total estimated per-island CPU heap bytes across all five buckets.
    #[inline]
    pub const fn total_bytes(&self) -> u64 {
        self.retained_tree_bytes
            .saturating_add(self.layout_bytes)
            .saturating_add(self.paint_interaction_bytes)
            .saturating_add(self.text_caches_bytes)
            .saturating_add(self.cpu_glyph_atlas_bytes)
    }
}

/// Which backing resources an island currently shares with sibling islands of the same app.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct IslandMemorySharing {
    /// `true` when this island shares its WebGPU device and queue with sibling islands.
    pub device: bool,
    /// `true` when this island shares its font collection, alias map, and loaded-file table.
    pub fonts: bool,
    /// `true` when this island shares a single compositor `wgpu::Surface` with sibling islands.
    pub surface: bool,
}

/// App-wide resources shared across islands, populated once on [`crate::AppHandle::memory`] and
/// omitted (`None`) on sibling [`crate::IslandHandle::memory`] snapshots so summing primary and
/// sibling snapshots never double-counts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct SharedIslandMemory {
    /// Monotonic GPU device epoch (`0` when CPU-only, uninitialized, or after GPU loss).
    pub device_epoch: u64,
    /// Whether the app currently shares a WebGPU device across islands.
    pub device_shared: bool,
    /// Estimated CPU heap bytes of the shared font collection, alias map, and loaded-file table
    /// (`0` when fonts are not shared).
    pub font_collection_bytes: u64,
    /// Shared `wgpu::Surface` configuration when [`IslandMemorySharing::surface`] is `true`
    /// (`None` while each island owns its own canvas surface).
    pub surface: Option<SurfaceConfigSummary>,
}

impl SharedIslandMemory {
    /// Total shared CPU heap bytes counted once for the app.
    #[inline]
    pub const fn total_cpu_bytes(&self) -> u64 {
        self.font_collection_bytes
    }
}

/// On-demand memory snapshot for one web canvas island ([`crate::AppHandle::memory`] or
/// [`crate::IslandHandle::memory`]).
///
/// Shared app-wide resources live in [`Self::shared`] on the primary [`crate::AppHandle::memory`]
/// snapshot only (`None` on sibling [`crate::IslandHandle::memory`] snapshots), so a host can sum
/// [`Self::gpu_bytes`], [`Self::total_cpu_bytes`], and [`Self::surface_single_buffer_bytes`] across
/// the primary app and all sibling islands without double-counting.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct IslandMemory {
    /// Logical GPU textures and buffers owned by this island's renderer (`None` on CPU-only,
    /// before GPU initialization, or after GPU loss).
    pub gpu: Option<GpuResourceUsage>,
    /// Physical configuration of this island's own canvas surface (`None` on CPU-only, when
    /// unconfigured while hidden/occluded, after GPU loss, or when [`IslandMemorySharing::surface`]
    /// is `true` and the shared surface is reported in [`Self::shared`]).
    pub surface: Option<SurfaceConfigSummary>,
    /// Per-island CPU heap estimate (excluding shared font collections).
    pub runtime: RuntimeMemory,
    /// Which resources this island currently shares with sibling islands of the same app.
    pub sharing: IslandMemorySharing,
    /// App-wide shared resources, populated once on [`crate::AppHandle::memory`] and `None` on
    /// sibling [`crate::IslandHandle::memory`] snapshots.
    pub shared: Option<SharedIslandMemory>,
}

impl IslandMemory {
    /// Total logical GPU bytes owned by this island's renderer (`0` when [`Self::gpu`] is `None`).
    #[inline]
    pub fn gpu_bytes(&self) -> u64 {
        self.gpu.map_or(0, |g| g.total().bytes)
    }

    /// Per-island exclusive CPU heap estimate (`self.runtime.total_bytes()`), excluding
    /// [`Self::shared`].
    #[inline]
    pub const fn exclusive_cpu_bytes(&self) -> u64 {
        self.runtime.total_bytes()
    }

    /// CPU heap estimate including [`Self::shared`] when present (primary snapshot only), so
    /// summing across primary + sibling snapshots counts shared font collections exactly once.
    #[inline]
    pub const fn total_cpu_bytes(&self) -> u64 {
        let shared = match self.shared {
            Some(s) => s.total_cpu_bytes(),
            None => 0,
        };
        self.runtime.total_bytes().saturating_add(shared)
    }

    /// Single-buffer surface bytes attributed to this snapshot (`self.surface` when per-island, or
    /// `self.shared.surface` on the primary snapshot when shared), so summing across primary +
    /// sibling snapshots counts each surface once.
    #[inline]
    pub const fn surface_single_buffer_bytes(&self) -> u64 {
        let own = match self.surface {
            Some(s) => s.single_buffer_bytes(),
            None => 0,
        };
        let shared = match self.shared {
            Some(SharedIslandMemory { surface: Some(s), .. }) => s.single_buffer_bytes(),
            _ => 0,
        };
        own.saturating_add(shared)
    }

    /// Composes a snapshot enforcing the zero-double-counting invariants for shared fonts and
    /// shared surfaces.
    #[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
    pub(crate) fn compose(
        gpu: Option<GpuResourceUsage>,
        configured_surface: Option<SurfaceConfigSummary>,
        runtime: RuntimeMemory,
        sharing: IslandMemorySharing,
        shared_font_collection_bytes: u64,
        include_shared: bool,
    ) -> Self {
        let surface = if sharing.surface {
            None
        } else {
            configured_surface
        };
        let shared = include_shared.then(|| SharedIslandMemory {
            device_epoch: gpu.map_or(0, |g| g.device_epoch),
            device_shared: sharing.device,
            font_collection_bytes: if sharing.fonts {
                shared_font_collection_bytes
            } else {
                0
            },
            surface: if sharing.surface {
                configured_surface
            } else {
                None
            },
        });
        Self {
            gpu,
            surface,
            runtime,
            sharing,
            shared,
        }
    }

    /// Strips GPU and surface attribution from a cached snapshot after GPU loss or detach while
    /// preserving the last observed CPU runtime and shared font collection estimates.
    #[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
    pub(crate) fn clear_gpu(&mut self) {
        self.gpu = None;
        self.surface = None;
        self.sharing.device = false;
        self.sharing.surface = false;
        if let Some(shared) = &mut self.shared {
            shared.device_epoch = 0;
            shared.device_shared = false;
            shared.surface = None;
        }
    }
}