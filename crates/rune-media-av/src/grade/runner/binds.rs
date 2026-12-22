//! Bounded frame-aged LRU caches for grading pass plane views and bind groups.
//!
//! Keeps steady-state 60 fps color grading free of per-frame `TextureView` and `BindGroup`
//! allocations when a caller cycles a bounded video ring and reuses pooled ping-pong targets and
//! uploaded 3D LUTs.
//!
//! Retention invariants:
//! - One-shot, non-reusable `ImportedSurface` frames (`!imported.is_reusable()`) are not cached on
//!   first sight; a tiny non-owning `SeenRing` of weak frame tokens detects repeats without keeping
//!   GPU textures alive, promoting an imported frame to the cache only once it is seen a second time
//!   (while bounded pool/ring frames with `is_reusable() == true` cache directly).
//! - Plane views are bounded by both entry count ([`MAX_PLANE_VIEWS`]) and logical byte footprint
//!   ([`MAX_PLANE_VIEW_BYTES`]); frames larger than the byte budget bypass the cache.
//! - Whenever a plane-view entry leaves `plane_views` (entry cap, byte cap, stream resize/format
//!   change, or idle-frame expiry), every `dual` bind group referencing either of its views is
//!   removed immediately so evicted planes can never stay pinned alive by a bind group.
//! - Whenever `LutTextureCache` evicts a LUT, stale entries are dropped immediately from `lut`.
//! - External-texture inputs (`GradeInput::External` / `RawExternal`) intentionally bypass this
//!   cache because WebGPU `GPUExternalTexture` handles expire after their synchronous frame turn.

use crate::grade::pool::DEFAULT_MAX_IDLE_FRAMES;
use crate::grade::shader::UNIFORM_SIZE_BYTES;
use crate::native_surface::{Format, ImportedSurface, ImportedToken};
use std::collections::VecDeque;
use std::num::NonZeroU64;
use std::ops::Deref;

/// Matches `KEPT_BINDS` in `native_surface::pipeline::frame` so typical 2–8 slot decoder rings
/// stay hot without retaining unbounded one-shot frames.
pub(super) const MAX_PLANE_VIEWS: usize = 8;
/// Logical byte cap across retained imported plane-view entries (128 MiB: holds 8× 4K NV12 slots
/// or 2× 4K `Rgba16Float` slots without retaining unbounded multi-4K surfaces).
pub(super) const MAX_PLANE_VIEW_BYTES: u64 = 128 * 1024 * 1024;
/// Bounded non-owning ring tracking recently observed non-reusable imports so single-use frames
/// never retain GPU handles while repeated/paused frames promote on their second visit.
const MAX_SEEN_ONCE: usize = 16;
/// Cap for cached single-input and dual-input pass bind groups across uniform slots and ping-pong
/// permutations.
const MAX_PASS_BINDS: usize = 32;
/// Cap for cached 3D LUT pass bind groups.
const MAX_LUT_BINDS: usize = 16;

/// Borrowed cached bind group on the steady path, or an ephemeral uncached bind group dropped at
/// the end of the pass for one-shot or oversized imports.
pub(super) enum BindRef<'a> {
    Cached(&'a rune_gpu::BindGroup),
    Owned(rune_gpu::BindGroup),
}

impl Deref for BindRef<'_> {
    type Target = rune_gpu::BindGroup;

    #[inline]
    fn deref(&self) -> &Self::Target {
        match self {
            Self::Cached(bg) => bg,
            Self::Owned(bg) => bg,
        }
    }
}

/// Non-owning bounded FIFO tracking keys that have been seen once.
pub(super) struct SeenRing<T> {
    entries: VecDeque<T>,
    max_entries: usize,
}

impl<T> SeenRing<T> {
    pub(super) const fn new(max_entries: usize) -> Self {
        Self { entries: VecDeque::new(), max_entries }
    }

    pub(super) fn clear(&mut self) {
        self.entries.clear();
    }

    pub(super) fn prune(&mut self, is_alive: impl Fn(&T) -> bool) {
        self.entries.retain(|entry| is_alive(entry));
    }

    /// Returns `true` (and removes the token) if a live entry already matches; otherwise records
    /// `make()` without retaining the caller's strong handle and returns `false`.
    pub(super) fn observe(
        &mut self,
        is_alive: impl Fn(&T) -> bool,
        matches: impl Fn(&T) -> bool,
        make: impl FnOnce() -> T,
    ) -> bool {
        self.prune(&is_alive);
        if let Some(pos) = self.entries.iter().position(matches) {
            self.entries.remove(pos);
            return true;
        }
        if self.entries.len() >= self.max_entries {
            self.entries.pop_front();
        }
        self.entries.push_back(make());
        false
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.entries.len()
    }
}

struct CacheEntry<K, V> {
    key: K,
    value: V,
    last_frame: u64,
    last_stamp: u64,
}

/// Small bounded LRU cache with idle-frame expiration and zero-clone lookups on hits.
pub(super) struct BoundedCache<K, V> {
    entries: Vec<CacheEntry<K, V>>,
    max_entries: usize,
    max_idle_frames: u64,
    stamp: u64,
}

impl<K, V> BoundedCache<K, V> {
    pub(super) const fn new(max_entries: usize, max_idle_frames: u64) -> Self {
        Self { entries: Vec::new(), max_entries, max_idle_frames, stamp: 0 }
    }

    pub(super) fn len(&self) -> usize {
        self.entries.len()
    }

    pub(super) fn clear(&mut self) {
        self.entries.clear();
    }

    pub(super) fn retain_keys(&mut self, mut keep: impl FnMut(&K) -> bool) {
        self.entries.retain(|entry| keep(&entry.key));
    }

    /// Removes entries where `keep(&key)` is `false`, invoking `on_evict(key, value)` for each.
    pub(super) fn retain_with(
        &mut self,
        mut keep: impl FnMut(&K) -> bool,
        mut on_evict: impl FnMut(K, V),
    ) {
        let mut i = 0usize;
        while i < self.entries.len() {
            if keep(&self.entries[i].key) {
                i += 1;
            } else {
                let evicted = self.entries.swap_remove(i);
                on_evict(evicted.key, evicted.value);
            }
        }
    }

    pub(super) fn prune_idle(&mut self, frame: u64) {
        let max_idle = self.max_idle_frames;
        self.entries.retain(|entry| frame.saturating_sub(entry.last_frame) <= max_idle);
    }

    pub(super) fn prune_idle_with(&mut self, frame: u64, mut on_evict: impl FnMut(K, V)) {
        let max_idle = self.max_idle_frames;
        let mut i = 0usize;
        while i < self.entries.len() {
            if frame.saturating_sub(self.entries[i].last_frame) <= max_idle {
                i += 1;
            } else {
                let evicted = self.entries.swap_remove(i);
                on_evict(evicted.key, evicted.value);
            }
        }
    }

    fn next_stamp(&mut self) -> u64 {
        self.stamp = self.stamp.wrapping_add(1);
        self.stamp
    }

    pub(super) fn touch(&mut self, frame: u64, matches: impl Fn(&K) -> bool) -> Option<usize> {
        let idx = self.entries.iter().position(|entry| matches(&entry.key))?;
        let stamp = self.next_stamp();
        let entry = &mut self.entries[idx];
        entry.last_frame = frame;
        entry.last_stamp = stamp;
        Some(idx)
    }

    pub(super) fn evict_lru(&mut self) -> Option<(K, V)> {
        let victim = self
            .entries
            .iter()
            .enumerate()
            .min_by_key(|(_, entry)| (entry.last_frame, entry.last_stamp))
            .map(|(i, _)| i)?;
        let evicted = self.entries.swap_remove(victim);
        Some((evicted.key, evicted.value))
    }

    pub(super) fn push(&mut self, frame: u64, key: K, value: V) -> usize {
        let stamp = self.next_stamp();
        let idx = self.entries.len();
        self.entries.push(CacheEntry { key, value, last_frame: frame, last_stamp: stamp });
        idx
    }

    #[cfg(test)]
    pub(super) fn get_or_insert_by(
        &mut self,
        frame: u64,
        matches: impl Fn(&K) -> bool,
        make: impl FnOnce() -> (K, V),
    ) -> (&K, &V) {
        let idx = self.get_or_insert_index(frame, matches, make);
        let entry = &self.entries[idx];
        (&entry.key, &entry.value)
    }

    pub(super) fn get_or_insert_index(
        &mut self,
        frame: u64,
        matches: impl Fn(&K) -> bool,
        make: impl FnOnce() -> (K, V),
    ) -> usize {
        if let Some(idx) = self.touch(frame, matches) {
            return idx;
        }
        let (key, value) = make();
        if self.entries.len() >= self.max_entries {
            self.evict_lru();
        }
        self.push(frame, key, value)
    }

    pub(super) fn get_value(&self, idx: usize) -> &V {
        &self.entries[idx].value
    }
}

pub(super) struct PlaneViewKey<Tex> {
    pub(super) stream_slot: usize,
    pub(super) plane0: Tex,
    pub(super) plane1: Option<Tex>,
    pub(super) size: [u32; 2],
    pub(super) format: Format,
    pub(super) byte_size: u64,
}

pub(super) struct CachedPlaneViews<View> {
    pub(super) view0: View,
    pub(super) view1: Option<View>,
}

pub(super) struct DualKey<View> {
    pub(super) uniform_slot: usize,
    pub(super) a_view: View,
    pub(super) b_view: View,
    pub(super) size: [u32; 2],
}

/// Drops every entry in `dual` whose binding references either view of an evicted plane entry.
fn drop_dependent_dual_binds<View: PartialEq, Bind>(
    dual: &mut BoundedCache<DualKey<View>, Bind>,
    evicted: &CachedPlaneViews<View>,
) {
    let v0 = &evicted.view0;
    let v1 = evicted.view1.as_ref();
    dual.retain_keys(|k| {
        k.a_view != *v0 && k.b_view != *v0 && v1.is_none_or(|c| k.a_view != *c && k.b_view != *c)
    });
}

/// Coupled plane-view cache + dual-bind store enforcing entry cap, byte cap, idle expiry, and
/// immediate removal of dependent dual bind groups whenever any plane view is evicted.
pub(super) struct CoupledIngestCache<Tex, View, Bind> {
    pub(super) plane_views: BoundedCache<PlaneViewKey<Tex>, CachedPlaneViews<View>>,
    pub(super) dual: BoundedCache<DualKey<View>, Bind>,
    pub(super) plane_view_bytes: u64,
    max_plane_views: usize,
    max_plane_view_bytes: u64,
}

impl<Tex: PartialEq, View: PartialEq, Bind> CoupledIngestCache<Tex, View, Bind> {
    pub(super) const fn new(
        max_plane_views: usize,
        max_plane_view_bytes: u64,
        max_dual_binds: usize,
        max_idle_frames: u64,
    ) -> Self {
        Self {
            plane_views: BoundedCache::new(max_plane_views, max_idle_frames),
            dual: BoundedCache::new(max_dual_binds, max_idle_frames),
            plane_view_bytes: 0,
            max_plane_views,
            max_plane_view_bytes,
        }
    }

    pub(super) const fn max_bytes(&self) -> u64 {
        self.max_plane_view_bytes
    }

    pub(super) fn clear_all(&mut self) {
        self.plane_views.clear();
        self.dual.clear();
        self.plane_view_bytes = 0;
    }

    pub(super) fn invalidate_stream_mismatch(
        &mut self,
        stream_slot: usize,
        size: [u32; 2],
        format: Format,
    ) {
        let bytes = &mut self.plane_view_bytes;
        let dual = &mut self.dual;
        self.plane_views.retain_with(
            |k| !(k.stream_slot == stream_slot && (k.size != size || k.format != format)),
            |ev_key, ev_val| {
                *bytes = bytes.saturating_sub(ev_key.byte_size);
                drop_dependent_dual_binds(dual, &ev_val);
            },
        );
    }

    pub(super) fn prune_idle(&mut self, frame: u64) {
        let bytes = &mut self.plane_view_bytes;
        let dual = &mut self.dual;
        self.plane_views.prune_idle_with(frame, |ev_key, ev_val| {
            *bytes = bytes.saturating_sub(ev_key.byte_size);
            drop_dependent_dual_binds(dual, &ev_val);
        });
        self.dual.prune_idle(frame);
    }

    pub(super) fn touch_plane(
        &mut self,
        frame: u64,
        stream_slot: usize,
        plane0: &Tex,
        plane1: Option<&Tex>,
        size: [u32; 2],
        format: Format,
    ) -> Option<usize> {
        self.plane_views.touch(frame, |k| {
            k.stream_slot == stream_slot
                && k.size == size
                && k.format == format
                && k.plane0 == *plane0
                && k.plane1.as_ref() == plane1
        })
    }

    /// Evicts LRU plane views (and all dependent dual bind groups) until an entry of
    /// `key.byte_size` fits under both entry and byte caps, then inserts it.
    pub(super) fn insert_plane(
        &mut self,
        frame: u64,
        key: PlaneViewKey<Tex>,
        value: CachedPlaneViews<View>,
    ) -> usize {
        while self.plane_views.len() >= self.max_plane_views
            || self.plane_view_bytes.saturating_add(key.byte_size) > self.max_plane_view_bytes
        {
            let Some((ev_key, ev_val)) = self.plane_views.evict_lru() else { break };
            self.plane_view_bytes = self.plane_view_bytes.saturating_sub(ev_key.byte_size);
            drop_dependent_dual_binds(&mut self.dual, &ev_val);
        }
        self.plane_view_bytes = self.plane_view_bytes.saturating_add(key.byte_size);
        self.plane_views.push(frame, key, value)
    }
}

struct SingleKey {
    uniform_slot: usize,
    src_view: rune_gpu::TextureView,
    size: [u32; 2],
}

struct LutKey {
    uniform_slot: usize,
    src_view: rune_gpu::TextureView,
    lut_view: rune_gpu::TextureView,
    lut_hash: u64,
    lut_format: rune_gpu::TextureFormat,
    size: [u32; 2],
}

/// Per-[`super::GradeRunner`] cache of imported plane views and grading pass bind groups.
pub(super) struct BindCache {
    frame: u64,
    last_pool_evictions: u64,
    last_lut_evictions: u64,
    ingest: CoupledIngestCache<rune_gpu::Texture, rune_gpu::TextureView, rune_gpu::BindGroup>,
    seen_once: SeenRing<ImportedToken>,
    single: BoundedCache<SingleKey, rune_gpu::BindGroup>,
    lut: BoundedCache<LutKey, rune_gpu::BindGroup>,
    #[cfg(test)]
    pub(super) stats: BindCacheStats,
}

/// Aligned single-pass uniform slab subrange bound at `@binding(0)`.
#[derive(Clone, Copy)]
pub(super) struct UniformBinding<'a> {
    pub(super) slot: usize,
    pub(super) buffer: &'a rune_gpu::Buffer,
    pub(super) offset: u64,
}

/// Texture, sampler, and cache-key parameters for a cached 3D LUT pass bind group.
pub(super) struct LutBind<'a> {
    pub(super) sampler_linear: &'a rune_gpu::Sampler,
    pub(super) sampler_lut: &'a rune_gpu::Sampler,
    pub(super) src_view: &'a rune_gpu::TextureView,
    pub(super) lut_view: &'a rune_gpu::TextureView,
    pub(super) lut_hash: u64,
    pub(super) lut_format: rune_gpu::TextureFormat,
    pub(super) size: [u32; 2],
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct BindCacheStats {
    pub(crate) plane_view_creations: u64,
    pub(crate) bind_group_creations: u64,
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct BindCacheCounts {
    pub(crate) plane_views: usize,
    pub(crate) plane_view_bytes: u64,
    pub(crate) single_binds: usize,
    pub(crate) dual_binds: usize,
    pub(crate) lut_binds: usize,
    pub(crate) seen_once: usize,
}

impl Default for BindCache {
    fn default() -> Self {
        Self::new()
    }
}

impl BindCache {
    pub(super) const fn new() -> Self {
        Self {
            frame: 0,
            last_pool_evictions: 0,
            last_lut_evictions: 0,
            ingest: CoupledIngestCache::new(
                MAX_PLANE_VIEWS,
                MAX_PLANE_VIEW_BYTES,
                MAX_PASS_BINDS,
                DEFAULT_MAX_IDLE_FRAMES,
            ),
            seen_once: SeenRing::new(MAX_SEEN_ONCE),
            single: BoundedCache::new(MAX_PASS_BINDS, DEFAULT_MAX_IDLE_FRAMES),
            lut: BoundedCache::new(MAX_LUT_BINDS, DEFAULT_MAX_IDLE_FRAMES),
            #[cfg(test)]
            stats: BindCacheStats { plane_view_creations: 0, bind_group_creations: 0 },
        }
    }

    pub(super) fn begin_frame(&mut self, pool_evictions: u64) {
        self.frame = self.frame.saturating_add(1);
        self.sync_pool_evictions(pool_evictions);
    }

    pub(super) fn end_frame(&mut self, pool_evictions: u64) {
        self.sync_pool_evictions(pool_evictions);
        let frame = self.frame;
        self.ingest.prune_idle(frame);
        self.seen_once.prune(ImportedToken::is_alive);
        self.single.prune_idle(frame);
        self.lut.prune_idle(frame);
    }

    /// Drops every cached pass bind group referencing the uniform slab while keeping cached
    /// imported plane views and one-shot promotion tokens warm.
    pub(super) fn clear_uniform_binds(&mut self) {
        self.single.clear();
        self.ingest.dual.clear();
        self.lut.clear();
    }

    /// Drops cached pass bind groups whenever the intermediate target pool evicted a texture so
    /// evicted views are released immediately instead of waiting for idle expiry.
    pub(super) fn sync_pool_evictions(&mut self, pool_evictions: u64) {
        if pool_evictions != self.last_pool_evictions {
            self.last_pool_evictions = pool_evictions;
            self.clear_uniform_binds();
        }
    }

    /// Returns `true` when `LutTextureCache::evictions()` has advanced since the last check.
    pub(super) fn note_lut_evictions(&mut self, lut_evictions: u64) -> bool {
        if lut_evictions != self.last_lut_evictions {
            self.last_lut_evictions = lut_evictions;
            true
        } else {
            false
        }
    }

    /// Drops every cached 3D LUT bind group whose `(content_hash, format)` was evicted from
    /// `LutTextureCache`, preventing evicted LUT textures from remaining pinned alive.
    pub(super) fn retain_luts(
        &mut self,
        mut keep: impl FnMut(u64, rune_gpu::TextureFormat) -> bool,
    ) {
        self.lut.retain_keys(|k| keep(k.lut_hash, k.lut_format));
    }

    pub(super) fn clear(&mut self) {
        self.ingest.clear_all();
        self.seen_once.clear();
        self.clear_uniform_binds();
    }

    #[inline]
    fn record_bg(&mut self, created: bool) {
        #[cfg(test)]
        if created { self.stats.bind_group_creations += 1; }
        #[cfg(not(test))]
        let _ = created;
    }

    #[cfg(test)]
    pub(super) fn counts(&self) -> BindCacheCounts {
        BindCacheCounts {
            plane_views: self.ingest.plane_views.len(),
            plane_view_bytes: self.ingest.plane_view_bytes,
            single_binds: self.single.len(),
            dual_binds: self.ingest.dual.len(),
            lut_binds: self.lut.len(),
            seen_once: self.seen_once.len(),
        }
    }

    pub(super) fn ingest_bind_group(
        &mut self,
        device: &rune_gpu::Device,
        dual_bgl: &rune_gpu::BindGroupLayout,
        sampler_linear: &rune_gpu::Sampler,
        uniform: UniformBinding<'_>,
        imported: &ImportedSurface,
    ) -> BindRef<'_> {
        let uniform_slot = uniform.slot;
        let plane0 = imported.texture();
        let plane1 = imported.chroma();
        let size = imported.size();
        let format = imported.format();
        let byte_size = imported.logical_bytes();

        // Drop stale ring-slot views (and their dependent dual bind groups) when a stream resizes
        // or changes pixel format on this ingest slot.
        self.ingest.invalidate_stream_mismatch(uniform_slot, size, format);

        let frame = self.frame;
        let view_idx = if let Some(idx) =
            self.ingest.touch_plane(frame, uniform_slot, plane0, plane1, size, format)
        {
            idx
        } else {
            let fits_budget = byte_size <= self.ingest.max_bytes();
            let should_cache = fits_budget
                && (imported.is_reusable()
                    || self.seen_once.observe(
                        ImportedToken::is_alive,
                        |tok| tok.matches(imported),
                        || imported.weak_token(),
                    ));
            let view0 = plane0.create_view(&rune_gpu::TextureViewDescriptor::default());
            let view1 =
                plane1.map(|chroma| chroma.create_view(&rune_gpu::TextureViewDescriptor::default()));
            #[cfg(test)]
            {
                self.stats.plane_view_creations += 1;
            }
            if !should_cache {
                let view1_ref = view1.as_ref().unwrap_or(&view0);
                let bind = create_dual_bg(device, dual_bgl, sampler_linear, uniform, [&view0, view1_ref]);
                #[cfg(test)]
                {
                    self.stats.bind_group_creations += 1;
                }
                return BindRef::Owned(bind);
            }
            self.ingest.insert_plane(
                frame,
                PlaneViewKey {
                    stream_slot: uniform_slot,
                    plane0: plane0.clone(),
                    plane1: plane1.cloned(),
                    size,
                    format,
                    byte_size,
                },
                CachedPlaneViews { view0, view1 },
            )
        };

        let views = self.ingest.plane_views.get_value(view_idx);
        let view0 = &views.view0;
        let view1_ref = views.view1.as_ref().unwrap_or(view0);
        #[cfg(test)]
        let mut created_bg = false;
        let dual_idx = self.ingest.dual.get_or_insert_index(
            frame,
            |k| {
                k.uniform_slot == uniform_slot
                    && k.size == size
                    && k.a_view == *view0
                    && k.b_view == *view1_ref
            },
            || {
                #[cfg(test)]
                {
                    created_bg = true;
                }
                let bind = create_dual_bg(device, dual_bgl, sampler_linear, uniform, [view0, view1_ref]);
                (
                    DualKey {
                        uniform_slot,
                        a_view: view0.clone(),
                        b_view: view1_ref.clone(),
                        size,
                    },
                    bind,
                )
            },
        );
        #[cfg(test)]
        if created_bg {
            self.stats.bind_group_creations += 1;
        }
        BindRef::Cached(self.ingest.dual.get_value(dual_idx))
    }

    pub(super) fn single_bind_group(
        &mut self,
        device: &rune_gpu::Device,
        single_bgl: &rune_gpu::BindGroupLayout,
        sampler_linear: &rune_gpu::Sampler,
        uniform: UniformBinding<'_>,
        src_view: &rune_gpu::TextureView,
        size: [u32; 2],
    ) -> &rune_gpu::BindGroup {
        let uniform_slot = uniform.slot;
        let (frame, mut created) = (self.frame, false);
        let idx = self.single.get_or_insert_index(
            frame,
            |k| k.uniform_slot == uniform_slot && k.size == size && k.src_view == *src_view,
            || {
                created = true;
                let bind = device.create_bind_group(&rune_gpu::BindGroupDescriptor {
                    label: Some("grade single bg"),
                    layout: single_bgl,
                    entries: &[uniform_entry(0, uniform), bg_view(1, src_view), bg_sampler(2, sampler_linear)],
                });
                (SingleKey { uniform_slot, src_view: src_view.clone(), size }, bind)
            },
        );
        self.record_bg(created);
        self.single.get_value(idx)
    }

    pub(super) fn dual_bind_group(
        &mut self,
        device: &rune_gpu::Device,
        dual_bgl: &rune_gpu::BindGroupLayout,
        sampler_linear: &rune_gpu::Sampler,
        uniform: UniformBinding<'_>,
        views: [&rune_gpu::TextureView; 2],
        size: [u32; 2],
    ) -> &rune_gpu::BindGroup {
        let [a_view, b_view] = views;
        let uniform_slot = uniform.slot;
        let (frame, mut created) = (self.frame, false);
        let idx = self.ingest.dual.get_or_insert_index(
            frame,
            |k| k.uniform_slot == uniform_slot && k.size == size && k.a_view == *a_view && k.b_view == *b_view,
            || {
                created = true;
                let bind = create_dual_bg(device, dual_bgl, sampler_linear, uniform, views);
                (DualKey { uniform_slot, a_view: a_view.clone(), b_view: b_view.clone(), size }, bind)
            },
        );
        self.record_bg(created);
        self.ingest.dual.get_value(idx)
    }

    pub(super) fn lut_bind_group(
        &mut self,
        device: &rune_gpu::Device,
        lut_bgl: &rune_gpu::BindGroupLayout,
        uniform: UniformBinding<'_>,
        lut: LutBind<'_>,
    ) -> &rune_gpu::BindGroup {
        let uniform_slot = uniform.slot;
        // Drop bind groups referencing an evicted/re-uploaded texture for the same LUT key.
        self.lut.retain_keys(|k| {
            !(k.lut_hash == lut.lut_hash
                && k.lut_format == lut.lut_format
                && k.lut_view != *lut.lut_view)
        });
        let frame = self.frame;
        #[cfg(test)]
        let mut created_bg = false;
        let idx = self.lut.get_or_insert_index(
            frame,
            |k| {
                k.uniform_slot == uniform_slot
                    && k.size == lut.size
                    && k.lut_hash == lut.lut_hash
                    && k.lut_format == lut.lut_format
                    && k.src_view == *lut.src_view
                    && k.lut_view == *lut.lut_view
            },
            || {
                #[cfg(test)]
                {
                    created_bg = true;
                }
                let bind = device.create_bind_group(&rune_gpu::BindGroupDescriptor {
                    label: Some("grade lut bg"),
                    layout: lut_bgl,
                    entries: &[
                        uniform_entry(0, uniform),
                        bg_view(1, lut.src_view),
                        bg_sampler(2, lut.sampler_linear),
                        bg_view(3, lut.lut_view),
                        bg_sampler(4, lut.sampler_lut),
                    ],
                });
                (
                    LutKey {
                        uniform_slot,
                        src_view: lut.src_view.clone(),
                        lut_view: lut.lut_view.clone(),
                        lut_hash: lut.lut_hash,
                        lut_format: lut.lut_format,
                        size: lut.size,
                    },
                    bind,
                )
            },
        );
        #[cfg(test)]
        if created_bg {
            self.stats.bind_group_creations += 1;
        }
        self.lut.get_value(idx)
    }
}

fn create_dual_bg(
    device: &rune_gpu::Device,
    dual_bgl: &rune_gpu::BindGroupLayout,
    sampler_linear: &rune_gpu::Sampler,
    uniform: UniformBinding<'_>,
    views: [&rune_gpu::TextureView; 2],
) -> rune_gpu::BindGroup {
    device.create_bind_group(&rune_gpu::BindGroupDescriptor {
        label: Some("grade dual bg"),
        layout: dual_bgl,
        entries: &[
            uniform_entry(0, uniform),
            bg_view(1, views[0]),
            bg_view(2, views[1]),
            bg_sampler(3, sampler_linear),
        ],
    })
}

pub(super) fn uniform_entry(
    binding: u32,
    uniform: UniformBinding<'_>,
) -> rune_gpu::BindGroupEntry<'_> {
    rune_gpu::BindGroupEntry {
        binding,
        resource: rune_gpu::BindingResource::Buffer(rune_gpu::BufferBinding {
            buffer: uniform.buffer,
            offset: uniform.offset,
            size: NonZeroU64::new(UNIFORM_SIZE_BYTES),
        }),
    }
}

fn bg_view(binding: u32, view: &rune_gpu::TextureView) -> rune_gpu::BindGroupEntry<'_> {
    rune_gpu::BindGroupEntry { binding, resource: rune_gpu::BindingResource::TextureView(view) }
}

fn bg_sampler(binding: u32, sampler: &rune_gpu::Sampler) -> rune_gpu::BindGroupEntry<'_> {
    rune_gpu::BindGroupEntry { binding, resource: rune_gpu::BindingResource::Sampler(sampler) }
}

#[cfg(test)]
#[path = "binds_tests.rs"]
mod tests;
