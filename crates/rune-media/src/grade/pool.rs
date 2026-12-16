//! Pooled intermediate `Rgba16Float` / `Rgba8Unorm` render targets with bounded byte budget and
//! churn-free ping-pong reuse across frames.

use super::config::GradeError;
use super::lut::Lut3d;
use std::sync::Arc;

/// Default byte budget for pooled intermediate grading targets (192 MiB — comfortably holds a 4K
/// `Rgba16Float` ping-pong pair plus an ingested secondary comparison target).
pub const DEFAULT_TARGET_POOL_BUDGET: u64 = 192 * 1024 * 1024;

/// Default number of consecutive frames an idle target may stay warm before being released.
pub const DEFAULT_MAX_IDLE_FRAMES: u64 = 60;

/// Snapshot of [`TargetPool`] memory residency and reuse counters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TargetPoolStats {
    /// Total logical texel bytes currently allocated in the pool.
    pub allocated_bytes: u64,
    /// Bytes leased by active passes in the current frame.
    pub in_use_bytes: u64,
    /// Bytes held in warm idle slots available for zero-allocation reuse.
    pub idle_bytes: u64,
    /// Configured maximum byte budget for the pool.
    pub budget_bytes: u64,
    /// Number of currently allocated textures in the pool.
    pub total_textures: usize,
    /// Cumulative target acquisitions.
    pub acquisitions: u64,
    /// Cumulative acquisitions served from warm pooled slots without GPU allocation.
    pub cache_hits: u64,
    /// Cumulative GPU texture allocations.
    pub allocations: u64,
    /// Cumulative GPU texture evictions due to budget pressure, resize, or idle expiry.
    pub evictions: u64,
}

/// Logical texel bytes for a single 2D render target texture.
#[must_use]
pub fn target_byte_size(width: u32, height: u32, format: rune_gpu::TextureFormat) -> u64 {
    let bpp = u64::from(format.block_copy_size(None).unwrap_or(8));
    u64::from(width)
        .saturating_mul(u64::from(height))
        .saturating_mul(bpp)
}

struct PoolEntry<T> {
    width: u32,
    height: u32,
    format: rune_gpu::TextureFormat,
    byte_size: u64,
    last_used_gen: u64,
    in_use: bool,
    resource: T,
}

/// Slab-backed generic target pool so live slot indices never shift when idle entries are evicted.
pub(crate) struct SlotPool<T> {
    slots: Vec<Option<PoolEntry<T>>>,
    budget_bytes: u64,
    max_idle_frames: u64,
    generation: u64,
    allocated_bytes: u64,
    in_use_bytes: u64,
    acquisitions: u64,
    cache_hits: u64,
    allocations: u64,
    evictions: u64,
}

impl<T> SlotPool<T> {
    pub(crate) fn new(budget_bytes: u64) -> Self {
        Self {
            slots: Vec::new(),
            budget_bytes,
            max_idle_frames: DEFAULT_MAX_IDLE_FRAMES,
            generation: 0,
            allocated_bytes: 0,
            in_use_bytes: 0,
            acquisitions: 0,
            cache_hits: 0,
            allocations: 0,
            evictions: 0,
        }
    }

    pub(crate) const fn budget_bytes(&self) -> u64 {
        self.budget_bytes
    }

    pub(crate) fn set_budget_bytes(&mut self, budget_bytes: u64) {
        self.budget_bytes = budget_bytes;
        self.evict_idle_until(budget_bytes, None);
    }

    pub(crate) fn set_max_idle_frames(&mut self, frames: u64) {
        self.max_idle_frames = frames;
    }

    pub(crate) fn acquire(
        &mut self,
        width: u32,
        height: u32,
        format: rune_gpu::TextureFormat,
        create: impl FnOnce() -> T,
    ) -> Result<usize, GradeError> {
        if width == 0 || height == 0 {
            return Err(GradeError::ZeroDimensions);
        }
        let byte_size = target_byte_size(width, height, format);
        self.acquisitions = self.acquisitions.saturating_add(1);

        // Prefer the most recently used matching idle slot for cache locality.
        let hit = self
            .slots
            .iter()
            .enumerate()
            .filter_map(|(i, s)| s.as_ref().map(|e| (i, e)))
            .filter(|(_, e)| {
                !e.in_use && e.width == width && e.height == height && e.format == format
            })
            .max_by_key(|(_, e)| e.last_used_gen)
            .map(|(i, _)| i);

        if let Some(idx) = hit
            && let Some(entry) = self.slots[idx].as_mut()
        {
            entry.in_use = true;
            entry.last_used_gen = self.generation;
            self.in_use_bytes = self.in_use_bytes.saturating_add(entry.byte_size);
            self.cache_hits = self.cache_hits.saturating_add(1);
            return Ok(idx);
        }

        let required = self.in_use_bytes.saturating_add(byte_size);
        if required > self.budget_bytes {
            return Err(GradeError::PoolBudgetExceeded { required, budget: self.budget_bytes });
        }

        let target_limit = self.budget_bytes.saturating_sub(byte_size);
        self.evict_idle_until(target_limit, Some((width, height, format)));

        let entry = PoolEntry {
            width,
            height,
            format,
            byte_size,
            last_used_gen: self.generation,
            in_use: true,
            resource: create(),
        };
        self.allocated_bytes = self.allocated_bytes.saturating_add(byte_size);
        self.in_use_bytes = self.in_use_bytes.saturating_add(byte_size);
        self.allocations = self.allocations.saturating_add(1);

        if let Some(free_idx) = self.slots.iter().position(Option::is_none) {
            self.slots[free_idx] = Some(entry);
            Ok(free_idx)
        } else {
            let idx = self.slots.len();
            self.slots.push(Some(entry));
            Ok(idx)
        }
    }

    pub(crate) fn get(&self, slot: usize) -> Option<&T> {
        self.slots.get(slot).and_then(|s| s.as_ref()).map(|e| &e.resource)
    }

    pub(crate) fn release_all(&mut self) {
        self.generation = self.generation.saturating_add(1);
        for entry in self.slots.iter_mut().flatten() {
            entry.in_use = false;
        }
        self.in_use_bytes = 0;

        // Prune slots that have sat idle beyond `max_idle_frames`.
        let cur_gen = self.generation;
        let max_idle = self.max_idle_frames;
        for slot in &mut self.slots {
            let expired = slot
                .as_ref()
                .is_some_and(|e| !e.in_use && cur_gen.saturating_sub(e.last_used_gen) > max_idle);
            if expired
                && let Some(evicted) = slot.take()
            {
                self.allocated_bytes = self.allocated_bytes.saturating_sub(evicted.byte_size);
                self.evictions = self.evictions.saturating_add(1);
            }
        }
        self.evict_idle_until(self.budget_bytes, None);
    }

    pub(crate) fn clear(&mut self) {
        let mut count = 0u64;
        for slot in &mut self.slots {
            if slot.take().is_some() {
                count += 1;
            }
        }
        self.slots.clear();
        self.allocated_bytes = 0;
        self.in_use_bytes = 0;
        self.evictions = self.evictions.saturating_add(count);
    }

    pub(crate) fn stats(&self) -> TargetPoolStats {
        let total_textures = self.slots.iter().filter(|s| s.is_some()).count();
        TargetPoolStats {
            allocated_bytes: self.allocated_bytes,
            in_use_bytes: self.in_use_bytes,
            idle_bytes: self.allocated_bytes.saturating_sub(self.in_use_bytes),
            budget_bytes: self.budget_bytes,
            total_textures,
            acquisitions: self.acquisitions,
            cache_hits: self.cache_hits,
            allocations: self.allocations,
            evictions: self.evictions,
        }
    }

    fn evict_idle_until(
        &mut self,
        target_bytes: u64,
        prefer_keep: Option<(u32, u32, rune_gpu::TextureFormat)>,
    ) {
        while self.allocated_bytes > target_bytes {
            // Evict mismatched dimensions/formats first, then oldest LRU idle slots.
            let victim = self
                .slots
                .iter()
                .enumerate()
                .filter_map(|(i, s)| s.as_ref().map(|e| (i, e)))
                .filter(|(_, e)| !e.in_use)
                .min_by_key(|(_, e)| {
                    let matches_pref = prefer_keep.is_some_and(|(w, h, fmt)| {
                        e.width == w && e.height == h && e.format == fmt
                    });
                    (matches_pref, e.last_used_gen)
                })
                .map(|(i, _)| i);

            let Some(idx) = victim else {
                break;
            };
            if let Some(evicted) = self.slots[idx].take() {
                self.allocated_bytes = self.allocated_bytes.saturating_sub(evicted.byte_size);
                self.evictions = self.evictions.saturating_add(1);
            }
        }
    }
}

struct GpuTarget {
    texture: rune_staging::OwnedTexture,
    view: rune_gpu::TextureView,
}

/// Bounded pool of reusable GPU intermediate textures (`Rgba16Float` by default) for ping-pong
/// multi-pass grading without per-frame texture reallocation churn.
pub struct TargetPool {
    inner: SlotPool<GpuTarget>,
}

impl Default for TargetPool {
    fn default() -> Self {
        Self::new(DEFAULT_TARGET_POOL_BUDGET)
    }
}

impl TargetPool {
    /// Creates an empty target pool capped at `budget_bytes`.
    #[must_use]
    pub fn new(budget_bytes: u64) -> Self {
        Self { inner: SlotPool::new(budget_bytes) }
    }

    /// Configured maximum logical texel byte budget.
    #[must_use]
    pub const fn budget_bytes(&self) -> u64 {
        self.inner.budget_bytes()
    }

    /// Updates the maximum byte budget and immediately evicts idle textures above the new cap.
    pub fn set_budget_bytes(&mut self, budget_bytes: u64) {
        self.inner.set_budget_bytes(budget_bytes);
    }

    /// Sets how many unused frames an idle texture stays warm before automatic release.
    pub fn set_max_idle_frames(&mut self, frames: u64) {
        self.inner.set_max_idle_frames(frames);
    }

    /// Leases one `(width, height, format)` target slot, reusing a warm idle texture when present.
    pub fn acquire_one(
        &mut self,
        device: &rune_gpu::Device,
        width: u32,
        height: u32,
        format: rune_gpu::TextureFormat,
    ) -> Result<usize, GradeError> {
        self.inner.acquire(width, height, format, || create_gpu_target(device, width, height, format))
    }

    /// Leases two distinct `(width, height, format)` slots for ping-pong pass execution.
    pub fn acquire_pair(
        &mut self,
        device: &rune_gpu::Device,
        width: u32,
        height: u32,
        format: rune_gpu::TextureFormat,
    ) -> Result<[usize; 2], GradeError> {
        let a = self.acquire_one(device, width, height, format)?;
        match self.acquire_one(device, width, height, format) {
            Ok(b) => Ok([a, b]),
            Err(err) => {
                self.release_all();
                Err(err)
            }
        }
    }

    /// Returns the `rune_gpu::TextureView` for an active slot index.
    #[must_use]
    pub fn view(&self, slot: usize) -> Option<&rune_gpu::TextureView> {
        self.inner.get(slot).map(|t| &t.view)
    }

    /// Returns the underlying `rune_gpu::Texture` for an active slot index.
    #[must_use]
    pub fn texture(&self, slot: usize) -> Option<&rune_gpu::Texture> {
        self.inner.get(slot).map(|t| t.texture.as_ref())
    }

    /// Returns all active slots to the warm idle pool, advances the frame generation, and prunes
    /// expired or over-budget idle textures.
    pub fn release_all(&mut self) {
        self.inner.release_all();
    }

    /// Immediately releases all pooled GPU textures.
    pub fn clear(&mut self) {
        self.inner.clear();
    }

    /// Returns current residency and cache-reuse counters.
    #[must_use]
    pub fn stats(&self) -> TargetPoolStats {
        self.inner.stats()
    }
}

fn create_gpu_target(
    device: &rune_gpu::Device,
    width: u32,
    height: u32,
    format: rune_gpu::TextureFormat,
) -> GpuTarget {
    let texture = rune_staging::OwnedTexture::from(device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some("grade intermediate"),
        size: rune_gpu::Extent3d { width, height, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format,
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT
            | rune_gpu::TextureUsages::TEXTURE_BINDING
            | rune_gpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    }));
    let view = texture.create_view(&rune_gpu::TextureViewDescriptor::default());
    GpuTarget { texture, view }
}
struct CachedLut {
    content_hash: u64,
    format: rune_gpu::TextureFormat,
    _texture: rune_staging::OwnedTexture,
    view: rune_gpu::TextureView,
    last_used: u64,
}

/// Bounded LRU cache of uploaded 3D LUT GPU textures keyed by `(content_hash, format)`.
pub(crate) struct LutTextureCache {
    entries: Vec<CachedLut>,
    max_entries: usize,
    stamp: u64,
    evictions: u64,
}

impl LutTextureCache {
    pub(crate) fn new(max_entries: usize) -> Self {
        Self { entries: Vec::new(), max_entries: max_entries.max(1), stamp: 0, evictions: 0 }
    }

    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    pub(crate) fn evictions(&self) -> u64 {
        self.evictions
    }

    pub(crate) fn contains(&self, content_hash: u64, format: rune_gpu::TextureFormat) -> bool {
        self.entries.iter().any(|e| e.content_hash == content_hash && e.format == format)
    }

    pub(crate) fn get_or_upload(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        lut: &Arc<Lut3d>,
        format: rune_gpu::TextureFormat,
    ) -> rune_gpu::TextureView {
        self.stamp = self.stamp.wrapping_add(1);
        let stamp = self.stamp;
        let hash = lut.content_hash();
        if let Some(entry) =
            self.entries.iter_mut().find(|e| e.content_hash == hash && e.format == format)
        {
            entry.last_used = stamp;
            return entry.view.clone();
        }

        let n = lut.size();
        let (bytes, bpp, upload_format) = if format == rune_gpu::TextureFormat::Rgba16Float {
            (lut.pack_rgba16f(), 8u32, rune_gpu::TextureFormat::Rgba16Float)
        } else {
            (lut.pack_rgba8_unorm(), 4u32, rune_gpu::TextureFormat::Rgba8Unorm)
        };
        let size = rune_gpu::Extent3d { width: n, height: n, depth_or_array_layers: n };
        let texture = device.create_texture(&rune_gpu::TextureDescriptor {
            label: Some("grade 3d lut"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: rune_gpu::TextureDimension::D3,
            format: upload_format,
            usage: rune_gpu::TextureUsages::TEXTURE_BINDING | rune_gpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        queue.write_texture(
            rune_gpu::TexelCopyTextureInfo {
                texture: &texture,
                mip_level: 0,
                origin: rune_gpu::Origin3d::ZERO,
                aspect: rune_gpu::TextureAspect::All,
            },
            &bytes,
            rune_gpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(n * bpp),
                rows_per_image: Some(n),
            },
            size,
        );
        let view = texture.create_view(&rune_gpu::TextureViewDescriptor {
            dimension: Some(rune_gpu::TextureViewDimension::D3),
            ..Default::default()
        });
        if self.entries.len() >= self.max_entries
            && let Some(victim) = self
                .entries
                .iter()
                .enumerate()
                .min_by_key(|(_, e)| e.last_used)
                .map(|(i, _)| i)
        {
            self.entries.swap_remove(victim);
            self.evictions = self.evictions.saturating_add(1);
        }
        let view_clone = view.clone();
        self.entries.push(CachedLut {
            content_hash: hash,
            format,
            _texture: texture.into(),
            view,
            last_used: stamp,
        });
        view_clone
    }
}
