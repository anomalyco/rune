//! Per-`wgpu::Device` cache of Rune's immutable built-in shaders, bind-group layouts, pipeline
//! layouts, samplers, and `RenderPipeline`s.
//!
//! Multiple windows and overlays sharing one `Arc<Gpu>` construct separate `Renderer` instances
//! (each with its own mutable glyph/image atlases, uniform buffers, and layer targets), and each
//! window may also create `AlphaSurface`, `CsdCorners`, `BackdropBlur`, `layer_blur::Pipeline`,
//! and partial-damage passes. Caching the immutable shader modules and render pipelines per
//! `wgpu::Device` eliminates duplicate shader/PSO compilation across renderers on the same GPU.
//!
//! # Lifetime & zero-leak invariant
//!
//! The process-wide registry stores only weak references (`Weak<DevicePipelineCache>`), never a
//! strong `wgpu::Device` or strong pipeline handles. Each [`super::super::Gpu`] owns a
//! [`DevicePipelineGuard`] declared ahead of `Gpu::device`; dropping the last `Gpu` for a device
//! or observing device loss/removal (`Gpu::mark_lost`, `Gpu::sample_removal`, or wgpu's
//! `set_device_lost_callback`) immediately marks the cache evicted, removes it from the registry,
//! and drops all cached GPU handles outside any lock so removed D3D12/Vulkan/Metal devices are
//! never pinned.

use rune_core::time::Instant;
use std::collections::VecDeque;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::{
    Arc, Mutex, Weak,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
#[cfg(target_arch = "wasm32")]
use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
};

mod compact;
pub mod disk;
mod element_shaders;
pub(crate) mod fill_coord;
mod gauge;
pub use gauge::ErasedCachedEntry;
pub mod types;
pub use types::*;

pub use disk::{borrow_pipeline_cache, borrow_uber_pipeline_cache, flush_pipeline_cache_async, wgpu_pipeline_cache};

use super::super::{dxbc, element_shader::MAX_SHADER_PIPELINES};

/// Bounded LRU key-value list (front = least recently used, back = most recently used) with zero
/// heap allocation until first insert.
pub struct BoundedLru<K, V, const CAP: usize> {
    entries: VecDeque<(K, V)>,
}

impl<K, V, const CAP: usize> Default for BoundedLru<K, V, CAP> {
    fn default() -> Self {
        Self { entries: VecDeque::new() }
    }
}

impl<K: PartialEq, V: Clone, const CAP: usize> BoundedLru<K, V, CAP> {
    pub fn get(&mut self, key: &K) -> Option<V> {
        let pos = self.entries.iter().position(|(k, _)| k == key)?;
        if pos + 1 < self.entries.len()
            && let Some(entry) = self.entries.remove(pos)
        {
            self.entries.push_back(entry);
        }
        Some(self.entries.back()?.1.clone())
    }

    pub fn insert(&mut self, key: K, value: V) -> Option<V> {
        if CAP == 0 {
            return Some(value);
        }
        if let Some(pos) = self.entries.iter().position(|(k, _)| *k == key) {
            let old = std::mem::replace(&mut self.entries[pos].1, value);
            if pos + 1 < self.entries.len()
                && let Some(entry) = self.entries.remove(pos)
            {
                self.entries.push_back(entry);
            }
            return Some(old);
        }
        let evicted = if self.entries.len() >= CAP { self.entries.pop_front().map(|(_, v)| v) } else { None };
        self.entries.push_back((key, value));
        evicted
    }

    pub fn remove(&mut self, key: &K) -> Option<V> {
        let pos = self.entries.iter().position(|(k, _)| k == key)?;
        self.entries.remove(pos).map(|(_, v)| v)
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Bounded FIFO key-value list with zero heap allocation until first insert.
pub struct BoundedList<K, V> {
    entries: VecDeque<(K, V)>,
}

impl<K, V> Default for BoundedList<K, V> {
    fn default() -> Self {
        Self { entries: VecDeque::new() }
    }
}

impl<K: PartialEq, V: Clone> BoundedList<K, V> {
    pub fn get(&self, key: &K) -> Option<V> {
        self.entries.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone())
    }

    pub fn insert(&mut self, key: K, value: V) -> Option<V> {
        if let Some(slot) = self.entries.iter_mut().find(|(k, _)| *k == key) {
            return Some(std::mem::replace(&mut slot.1, value));
        }
        let evicted = if self.entries.len() >= MAX_PIPELINES_PER_FAMILY {
            self.entries.pop_front().map(|(_, v)| v)
        } else {
            None
        };
        self.entries.push_back((key, value));
        evicted
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Active retention after the last compilation before purging cached `ShaderModule`s and DX12 blobs.
pub(crate) const SHADER_CACHE_ACTIVE_RETENTION: std::time::Duration = std::time::Duration::from_secs(5);
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
enum ShaderCachePurge {
    #[default]
    Clean,
    Compiled {
        at: Instant,
    },
}

#[derive(Clone, Copy)]
enum ShaderEvent {
    Compiled(Instant),
    ActiveTrim(Instant),
    Release,
}

#[derive(Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum ShaderEffect {
    Keep,
    // Another window may have drained the shared cache before this renderer trimmed.
    DropLocal,
    Purge,
}

impl ShaderCachePurge {
    fn step(&mut self, event: ShaderEvent) -> ShaderEffect {
        match event {
            ShaderEvent::Compiled(at) => {
                *self = Self::Compiled { at };
                return ShaderEffect::Keep;
            }
            ShaderEvent::ActiveTrim(now) => {
                let Self::Compiled { at } = *self else { return ShaderEffect::DropLocal };
                if now.saturating_duration_since(at) < SHADER_CACHE_ACTIVE_RETENTION {
                    return ShaderEffect::Keep;
                }
            }
            ShaderEvent::Release => {}
        }
        *self = Self::Clean;
        ShaderEffect::Purge
    }
}

/// DX12 writes shader blobs *during* create_render_pipeline, before the caller
/// can publish its pipeline. Share the build gate until the cooldown is reset.
#[inline]
#[doc(hidden)]
pub fn create_render_pipeline(device: &rune_gpu::Device, desc: &rune_gpu::RenderPipelineDescriptor<'_>) -> rune_gpu::RenderPipeline {
    create_render_pipeline_with_meta(device, desc, false)
}

#[inline]
pub(crate) fn create_render_pipeline_with_meta(device: &rune_gpu::Device, desc: &rune_gpu::RenderPipelineDescriptor<'_>, bytecode_precompiled: bool) -> rune_gpu::RenderPipeline {
    crate::build_obs::observe_pipeline_build(desc.label, || bytecode_precompiled || (desc.cache.is_some() && disk::has_loaded_disk_cache(device)), || {
        #[cfg(target_os = "windows")]
        if let Some(cache) = for_device(device) {
            let _build = cache.shader_builds.read().unwrap_or_else(|e| e.into_inner());
            let pipeline = device.create_render_pipeline(desc);
            cache.write(Store::note_compiled);
            return pipeline;
        }
        device.create_render_pipeline(desc)
    })
}

/// Includes pipelines compiled outside the built-in families, e.g. layer effects.
pub fn note_pipeline_compiled(device: &rune_gpu::Device) {
    disk::note_pipeline_compiled(device);
    if let Some(cache) = for_device(device) { cache.write(Store::note_compiled); }
}

pub fn note_uber_pipeline_compiled(device: &rune_gpu::Device) {
    disk::note_uber_pipeline_compiled(device);
    if let Some(cache) = for_device(device) { cache.write(Store::note_compiled); }
}

impl Store {
    fn note_compiled(&mut self) {
        self.shader_purge.step(ShaderEvent::Compiled(rune_core::time::now()));
    }
}

struct Store {
    shader_purge: ShaderCachePurge,
    ubers: BoundedList<UberKey, CachedUber>,
    uber_pipelines: BoundedList<UberPipelineKey, rune_gpu::RenderPipeline>,
    fill_pipelines: BoundedList<UberKey, rune_gpu::RenderPipeline>,
    lcd_shaders: BoundedList<bool, dxbc::Shaders>,
    lcd_atlas_shaders: BoundedList<bool, dxbc::Shaders>,
    lcd_pipelines: BoundedList<LcdPipelineKey, CachedLcdPipelines>,
    #[cfg(any(target_os = "windows", target_os = "android", target_os = "linux", target_os = "macos"))]
    pinned: BoundedList<(rune_gpu::TextureFormat, bool, bool), Vec<Option<rune_gpu::RenderPipeline>>>,
    layer_blur: BoundedList<(rune_gpu::TextureFormat, bool), ErasedCachedEntry>,
    blur_atlas: BoundedList<(UberKey, rune_gpu::TextureFormat, rune_gpu::TextureFormat), ErasedCachedEntry>,
    backdrop_blur_base: BoundedList<(rune_gpu::TextureFormat, bool), BackdropBlurBase>,
    backdrop_composite_base: BoundedList<(UberKey, bool), BackdropCompositeBase>,
    backdrop_composite_pipelines: BoundedList<(UberKey, rune_gpu::TextureFormat, bool), BackdropCompositePipelines>,
    backdrop_blit_base: Option<BackdropBlitBase>,
    backdrop_blit: BoundedList<rune_gpu::TextureFormat, rune_gpu::RenderPipeline>,
    #[cfg(not(target_arch = "wasm32"))]
    csd_corners_shader: Option<rune_gpu::ShaderModule>,
    #[cfg(not(target_arch = "wasm32"))]
    csd_corners: BoundedList<rune_gpu::TextureFormat, rune_gpu::RenderPipeline>,
    damage_blit_base: Option<DamageBlitBase>,
    damage_blit: BoundedList<rune_gpu::TextureFormat, rune_gpu::RenderPipeline>,
    damage_clear_base: Option<DamageClearBase>,
    damage_clear: BoundedList<rune_gpu::TextureFormat, rune_gpu::RenderPipeline>,
    surface_alpha_base: BoundedList<bool, SurfaceAlphaBase>,
    surface_alpha: BoundedList<(rune_gpu::TextureFormat, bool), rune_gpu::RenderPipeline>,
    compact: compact::CompactStore,
    element_shader_base: Option<ElementShaderBase>,
    element_shader_pipelines: BoundedLru<ElementShaderPipelineKey, rune_gpu::RenderPipeline, MAX_SHADER_PIPELINES>,
    element_shader_failed: BoundedLru<ElementShaderPipelineKey, (), MAX_SHADER_PIPELINES>,
    element_shader_watchers: Vec<(ElementShaderPipelineKey, Vec<std::sync::Weak<rune_core::live::Wake>>)>,
    #[cfg(any(target_os = "android", target_os = "linux", target_os = "windows"))]
    disk_caches: super::vulkan_cache::VulkanDiskCaches,
    gauge: procwatch::Lease,
}

/// Declares the per-device pipeline cache's typed `get_*`/`put_*` accessors and keeps
/// `Store::total_entries` in step: every family is listed once, here.
///
/// A family keyed by its arguments (the common case) is
/// `field: get_x / put_x (a: A, b: B) -> Value;`; a one-off immutable base (`damage_blit_base`)
/// is `field: get_x / put_x -> Value;` in the `=>` group.
macro_rules! cached_pipelines {
    (
        $(
            $(#[$list_meta:meta])*
            $field:ident : $get:ident / $put:ident ($($arg:ident : $ty:ty),*) -> $value:ty;
        )*
        =>
        $(
            $(#[$one_meta:meta])*
            $single:ident : $sget:ident / $sput:ident -> $svalue:ty;
        )*
    ) => {
        impl DevicePipelineCache {
            $(
                $(#[$list_meta])*
                pub fn $get(&self, $($arg: $ty),*) -> Option<$value> {
                    self.read(|s| s.$field.get(&($($arg),*))).flatten()
                }
                $(#[$list_meta])*
                pub fn $put(&self, $($arg: $ty),*, value: $value) {
                    let displaced = self.write(|s| {
                        s.note_compiled();
                        s.$field.insert(($($arg),*), value)
                    });
                    drop(displaced);
                }
            )*
            $(
                $(#[$one_meta])*
                pub fn $sget(&self) -> Option<$svalue> {
                    self.read(|s| s.$single.clone()).flatten()
                }
                $(#[$one_meta])*
                pub fn $sput(&self, value: $svalue) {
                    let displaced = self.write(|s| {
                        s.note_compiled();
                        s.$single.replace(value)
                    });
                    drop(displaced);
                }
            )*
        }

        impl Store {
            /// Entries held across every family, so the cache's bound tests see one number.
            ///
            /// Each term shadows the running total rather than `n += …`: a platform-gated family's
            /// term carries a `#[cfg]`, which Rust accepts on a statement `let` but not on a bare
            /// expression statement. A stripped term leaves the previous total in place.
            #[cfg(any(test, feature = "test-hooks"))]
            fn total_entries(&self) -> usize {
                let n = 0usize;
                $(
                    $(#[$list_meta])*
                    let n = n + self.$field.len();
                )*
                $(
                    $(#[$one_meta])*
                    let n = n + usize::from(self.$single.is_some());
                )*
                n + self.compact.total_entries() + self.element_shader_pipelines.len()
            }
        }
    };
}

cached_pipelines! {
    ubers: get_uber / put_uber (key: UberKey) -> CachedUber;
    uber_pipelines: get_uber_pipeline / put_uber_pipeline (key: UberPipelineKey) -> rune_gpu::RenderPipeline;
    fill_pipelines: get_fill_pipeline / put_fill_pipeline (key: UberKey) -> rune_gpu::RenderPipeline;
    lcd_shaders: get_lcd_shader / put_lcd_shader (precompiled: bool) -> dxbc::Shaders;
    lcd_atlas_shaders: get_lcd_atlas_shader / put_lcd_atlas_shader (precompiled: bool) -> dxbc::Shaders;
    lcd_pipelines: get_lcd_pipeline / put_lcd_pipeline (key: LcdPipelineKey) -> CachedLcdPipelines;
    #[cfg(any(target_os = "windows", target_os = "android", target_os = "linux", target_os = "macos"))]
    pinned: get_pinned / put_pinned (format: rune_gpu::TextureFormat, precompiled: bool, windfoil: bool) -> Vec<Option<rune_gpu::RenderPipeline>>;
    layer_blur: get_layer_blur_erased / put_layer_blur_erased (format: rune_gpu::TextureFormat, precompiled: bool) -> ErasedCachedEntry;
    blur_atlas: get_blur_atlas_erased / put_blur_atlas_erased (uber: UberKey, layer_format: rune_gpu::TextureFormat, surface_format: rune_gpu::TextureFormat) -> ErasedCachedEntry;
    backdrop_blur_base: get_backdrop_blur_base / put_backdrop_blur_base (format: rune_gpu::TextureFormat, precompiled: bool) -> BackdropBlurBase;
    backdrop_composite_base: get_backdrop_composite_base / put_backdrop_composite_base (uber: UberKey, precompiled: bool) -> BackdropCompositeBase;
    backdrop_composite_pipelines: get_backdrop_composite_pipeline / put_backdrop_composite_pipeline (uber: UberKey, format: rune_gpu::TextureFormat, precompiled: bool) -> BackdropCompositePipelines;
    backdrop_blit: get_backdrop_blit / put_backdrop_blit (format: rune_gpu::TextureFormat) -> rune_gpu::RenderPipeline;
    #[cfg(not(target_arch = "wasm32"))]
    csd_corners: get_csd_corners / put_csd_corners (format: rune_gpu::TextureFormat) -> rune_gpu::RenderPipeline;
    damage_blit: get_damage_blit / put_damage_blit (format: rune_gpu::TextureFormat) -> rune_gpu::RenderPipeline;
    damage_clear: get_damage_clear / put_damage_clear (format: rune_gpu::TextureFormat) -> rune_gpu::RenderPipeline;
    surface_alpha_base: get_surface_alpha_base / put_surface_alpha_base (precompiled: bool) -> SurfaceAlphaBase;
    surface_alpha: get_surface_alpha / put_surface_alpha (format: rune_gpu::TextureFormat, precompiled: bool) -> rune_gpu::RenderPipeline;
    =>
    #[cfg(not(target_arch = "wasm32"))]
    csd_corners_shader: get_csd_corners_shader / put_csd_corners_shader -> rune_gpu::ShaderModule;
    backdrop_blit_base: get_backdrop_blit_base / put_backdrop_blit_base -> BackdropBlitBase;
    damage_blit_base: get_damage_blit_base / put_damage_blit_base -> DamageBlitBase;
    damage_clear_base: get_damage_clear_base / put_damage_clear_base -> DamageClearBase;
    element_shader_base: get_element_shader_base / put_element_shader_base -> ElementShaderBase;
}
#[cfg(not(target_arch = "wasm32"))]
pub type CacheHandle = Arc<DevicePipelineCache>;
#[cfg(not(target_arch = "wasm32"))]
pub type WeakCache = Weak<DevicePipelineCache>;

#[cfg(target_arch = "wasm32")]
pub type CacheHandle = Rc<DevicePipelineCache>;
#[cfg(target_arch = "wasm32")]
pub type WeakCache = Weak<DevicePipelineCache>;

#[cfg(not(target_arch = "wasm32"))]
pub struct DevicePipelineCache {
    id: Option<DeviceId>,
    owners: AtomicUsize,
    evicted: AtomicBool,
    store: Mutex<Store>,
    #[cfg(target_os = "windows")]
    shader_builds: std::sync::RwLock<()>,
    pinned_coordinator: Arc<crate::variant::coord::PinnedCoordinator<Vec<Option<rune_gpu::RenderPipeline>>>>,
    fill_coordinator: fill_coord::FillPipelineCoordinator,
    #[doc(hidden)]
    pub windfoil_coordinator: crate::variant::windfoil_warm::WindfoilWarmCoordinator,
    #[cfg(any(target_os = "android", target_os = "linux", target_os = "macos", target_os = "windows"))]
    save_coordinators: std::sync::OnceLock<super::vulkan_cache::SaveCoordinators>,
    #[cfg(target_os = "macos")]
    metal_disk_cache: Mutex<Option<super::vulkan_cache::DeviceDiskCache>>,
}

#[cfg(target_arch = "wasm32")]
pub struct DevicePipelineCache {
    id: Option<DeviceId>,
    owners: Cell<usize>,
    evicted: Cell<bool>,
    store: RefCell<Store>,
}

#[cfg(not(target_arch = "wasm32"))]
static REGISTRY: Mutex<Vec<(DeviceId, WeakCache)>> = Mutex::new(Vec::new());

#[cfg(target_arch = "wasm32")]
thread_local! {
    static REGISTRY: RefCell<Vec<(DeviceId, WeakCache)>> = const { RefCell::new(Vec::new()) };
}

fn with_registry<R>(f: impl FnOnce(&mut Vec<(DeviceId, WeakCache)>) -> R) -> R {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let mut reg = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
        f(&mut reg)
    }
    #[cfg(target_arch = "wasm32")]
    {
        REGISTRY.with(|reg| f(&mut reg.borrow_mut()))
    }
}

impl DevicePipelineCache {
    fn new(id: Option<DeviceId>) -> Self {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let pinned_coordinator = Arc::new(crate::variant::coord::PinnedCoordinator::new());
            let fill_coordinator = fill_coord::FillPipelineCoordinator::new();
            let windfoil_coordinator = crate::variant::windfoil_warm::WindfoilWarmCoordinator::new();
            if id.is_none() {
                pinned_coordinator.mark_shutdown();
                fill_coordinator.mark_shutdown();
                windfoil_coordinator.mark_shutdown();
            }
            Self {
                id, owners: AtomicUsize::new(1), evicted: AtomicBool::new(id.is_none()),
                store: Mutex::new(Self::new_store(id.is_some())),
                #[cfg(target_os = "windows")]
                shader_builds: std::sync::RwLock::new(()),
                pinned_coordinator, fill_coordinator, windfoil_coordinator,
                #[cfg(any(target_os = "android", target_os = "linux", target_os = "macos", target_os = "windows"))]
                save_coordinators: std::sync::OnceLock::new(),
                #[cfg(target_os = "macos")]
                metal_disk_cache: Mutex::new(None),
            }
        }
        #[cfg(target_arch = "wasm32")]
        {
            Self { id, owners: Cell::new(1), evicted: Cell::new(id.is_none()), store: RefCell::new(Self::new_store(id.is_some())) }
        }
    }

    pub fn is_evicted(&self) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        { self.evicted.load(Ordering::Acquire) }
        #[cfg(target_arch = "wasm32")]
        { self.evicted.get() }
    }

    fn add_owner(&self) {
        #[cfg(not(target_arch = "wasm32"))]
        { self.owners.fetch_add(1, Ordering::AcqRel); }
        #[cfg(target_arch = "wasm32")]
        { self.owners.set(self.owners.get() + 1); }
    }

    fn release_owner(&self) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.owners.fetch_sub(1, Ordering::AcqRel) == 1
        }
        #[cfg(target_arch = "wasm32")]
        {
            let prev = self.owners.get();
            self.owners.set(prev.saturating_sub(1));
            prev == 1
        }
    }

    /// Marks this device's cache evicted, removes it from the registry, and drops all cached GPU
    /// handles outside any lock. Safe to call repeatedly or from a device-lost callback.
    pub fn evict(&self) {
        // Publish `evicted` before shutting down `pinned_coordinator`: any in-flight worker racing
        // in between sees `put_pinned_returning_displaced` return `PublishOutcome::Rejected` and
        // aborts without returning evicted pipelines to waiters.
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.evicted.store(true, Ordering::Release);
            self.pinned_coordinator.mark_shutdown();
            self.fill_coordinator.mark_shutdown();
            self.windfoil_coordinator.mark_shutdown();
        }
        #[cfg(any(target_os = "android", target_os = "linux", target_os = "macos", target_os = "windows"))]
        if let Some(coords) = self.save_coordinators.get() { coords.mark_shutdown(); }
        #[cfg(target_arch = "wasm32")]
        self.evicted.set(true);

        if let Some(id) = self.id {
            let self_ptr = std::ptr::from_ref(self);
            with_registry(|reg| {
                reg.retain(|(k, weak)| weak.strong_count() > 0 && !(*k == id && std::ptr::eq(weak.as_ptr(), self_ptr)));
            });
        }
        // Swap out the store under the lock, then drop GPU handles AFTER releasing the lock so
        // wgpu drop paths can never invert locks with `store` or `REGISTRY`.
        let dropped = {
            #[cfg(not(target_arch = "wasm32"))]
            {
                std::mem::take(&mut *self.store.lock().unwrap_or_else(|e| e.into_inner()))
            }
            #[cfg(target_arch = "wasm32")]
            {
                std::mem::take(&mut *self.store.borrow_mut())
            }
        };
        drop(dropped);
        #[cfg(target_os = "macos")]
        {
            let dropped_metal = self.metal_disk_cache.lock().unwrap_or_else(|e| e.into_inner()).take();
            drop(dropped_metal);
        }
    }

    /// Returns the per-device coordinator that deduplicates and serializes background pinned-
    /// pipeline builds onto one on-demand worker thread.
    #[cfg(any(target_os = "windows", target_os = "android", target_os = "linux", target_os = "macos"))]
    pub(crate) fn pinned_coordinator(
        &self,
    ) -> Arc<crate::variant::coord::PinnedCoordinator<Vec<Option<rune_gpu::RenderPipeline>>>> {
        Arc::clone(&self.pinned_coordinator)
    }

    /// Inserts compiled pinned pipelines into the device cache while distinguishing concurrent
    /// eviction (`PublishOutcome::Rejected`) from a successful write (`PublishOutcome::Published`),
    /// returning any displaced or uninserted vector so callers holding an outer coordinator lock
    /// drop GPU handles outside all locks.
    #[cfg(any(target_os = "windows", target_os = "android", target_os = "linux", target_os = "macos"))]
    pub(crate) fn put_pinned_returning_displaced(
        &self,
        format: rune_gpu::TextureFormat,
        precompiled: bool, windfoil: bool,
        value: Vec<Option<rune_gpu::RenderPipeline>>,
    ) -> crate::variant::coord::PublishOutcome<Vec<Option<rune_gpu::RenderPipeline>>> {
        let mut value = Some(value);
        match self.write(|s| {
            s.note_compiled();
            s.pinned.merge_pinned_slots((format, precompiled, windfoil), value.take().expect("value taken once"))
        }) {
            Some(displaced) => crate::variant::coord::PublishOutcome::Published(displaced),
            None => crate::variant::coord::PublishOutcome::Rejected(
                value.expect("value untouched when write rejected by eviction"),
            ),
        }
    }

    /// Refills the cached uber shader on an existing `CachedUber` entry, dropping any displaced
    /// or uninserted handle outside `store`'s lock.
    pub fn set_uber_shader(&self, key: UberKey, shader: dxbc::Shaders) {
        let mut shader = Some(shader);
        let displaced = self.write(|s| {
            s.note_compiled();
            let (_, u) = s.ubers.entries.iter_mut().find(|(k, _)| *k == key)?;
            u.shader.replace(shader.take()?)
        });
        drop((displaced, shader));
    }

    /// Releases retained `wgpu::ShaderModule` handles while keeping compiled `RenderPipeline`s and layouts.
    /// Drops happen outside `store`'s lock so wgpu drop paths cannot invert lock order.
    pub fn drop_shader_modules(&self) {
        self.purge_shader_modules(ShaderEvent::Release);
    }

    #[doc(hidden)]
    pub fn trim_shader_modules(&self, now: Instant, apply: impl FnOnce(ShaderEffect)) {
        // Try once, never wait on a worker. Hold the gate across both the cooldown
        // decision and the HAL clear, but release the Store lock before dropping handles.
        #[cfg(target_os = "windows")]
        let Ok(_exclusive) = self.shader_builds.try_write() else { return };
        apply(self.purge_shader_modules(ShaderEvent::ActiveTrim(now)));
    }

    fn purge_shader_modules(&self, event: ShaderEvent) -> ShaderEffect {
        let mut dropped_shaders = Vec::new();
        let mut dropped_modules = Vec::new();
        // Check the cooldown and detach modules in the same critical section. A worker
        // publishing a new shader after this point starts a fresh cooldown.
        let purged = self.write(|s| {
            let effect = s.shader_purge.step(event);
            if effect != ShaderEffect::Purge {
                return effect;
            }
            for (_, u) in &mut s.ubers.entries {
                if let Some(sh) = u.shader.take() {
                    dropped_shaders.push(sh);
                }
            }
            for (_, sh) in s.lcd_shaders.entries.drain(..) {
                dropped_shaders.push(sh);
            }
            for (_, sh) in s.lcd_atlas_shaders.entries.drain(..) {
                dropped_shaders.push(sh);
            }
            for (_, b) in &mut s.backdrop_composite_base.entries {
                if let Some(sh) = b.composite.take() {
                    dropped_shaders.push(sh);
                }
            }
            for (_, b) in &mut s.surface_alpha_base.entries {
                if let Some(sh) = b.shaders.take() {
                    dropped_shaders.push(sh);
                }
            }
            s.compact.purge_shaders(&mut dropped_shaders);
            if let Some(b) = &mut s.backdrop_blit_base
                && let Some(m) = b.module.take()
            {
                dropped_modules.push(m);
            }
            if let Some(b) = &mut s.damage_blit_base
                && let Some(m) = b.module.take()
            {
                dropped_modules.push(m);
            }
            if let Some(b) = &mut s.damage_clear_base
                && let Some(m) = b.module.take()
            {
                dropped_modules.push(m);
            }
            #[cfg(not(target_arch = "wasm32"))]
            if let Some(m) = s.csd_corners_shader.take() {
                dropped_modules.push(m);
            }
            effect
        });
        drop((dropped_shaders, dropped_modules));
        purged.unwrap_or(ShaderEffect::Keep)
    }

    fn read<R>(&self, f: impl FnOnce(&Store) -> R) -> Option<R> {
        if self.is_evicted() {
            return None;
        }
        #[cfg(not(target_arch = "wasm32"))]
        let guard = self.store.lock().unwrap_or_else(|e| e.into_inner());
        #[cfg(target_arch = "wasm32")]
        let guard = self.store.borrow();
        if self.is_evicted() {
            return None;
        }
        Some(f(&guard))
    }

    fn write_unsynced<R>(&self, f: impl FnOnce(&mut Store) -> R) -> Option<R> {
        if self.is_evicted() { return None; }
        #[cfg(not(target_arch = "wasm32"))]
        let mut guard = self.store.lock().unwrap_or_else(|e| e.into_inner());
        #[cfg(target_arch = "wasm32")]
        let mut guard = self.store.borrow_mut();
        if self.is_evicted() { return None; }
        Some(f(&mut guard))
    }

    fn write<R>(&self, f: impl FnOnce(&mut Store) -> R) -> Option<R> {
        let has_device = self.id.is_some();
        self.write_unsynced(|s| { let out = f(s); s.sync_wgpu_cpu_gauge(has_device); out })
    }

    #[cfg(any(test, feature = "test-hooks"))]
    fn inspect_store<R>(&self, f: impl FnOnce(&Store) -> R) -> R {
        #[cfg(not(target_arch = "wasm32"))]
        { f(&self.store.lock().unwrap_or_else(|e| e.into_inner())) }
        #[cfg(target_arch = "wasm32")]
        { f(&self.store.borrow()) }
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn total_entries(&self) -> usize { self.inspect_store(Store::total_entries) }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn uber_pipeline_count(&self) -> usize { self.inspect_store(|s| s.uber_pipelines.len()) }
}

/// RAII owner held on [`super::super::Gpu`] (declared ahead of `Gpu::device`) so dropping the
/// final `Gpu` for a device evicts its cached shaders and pipelines before `wgpu::Device` drops,
/// without requiring `impl Drop for Gpu` (preserving field destructuring of `Gpu`).
pub struct DevicePipelineGuard {
    cache: CacheHandle,
}

impl DevicePipelineGuard {
    pub fn register(adapter: &rune_gpu::Adapter, device: &rune_gpu::Device) -> Self {
        #[cfg(not(any(target_os = "android", target_os = "linux", target_os = "macos", target_os = "windows")))]
        let _ = adapter;
        let Some(id) = DeviceId::of(device) else {
            return Self { cache: CacheHandle::new(DevicePipelineCache::new(None)) };
        };
        let existing = with_registry(|reg| {
            reg.retain(|(_, w)| w.strong_count() > 0);
            reg.iter()
                .find(|(k, _)| *k == id)
                .and_then(|(_, weak)| weak.upgrade())
                .filter(|c| !c.is_evicted())
                .inspect(|c| c.add_owner())
        });
        if let Some(cache) = existing {
            return Self { cache };
        }
        // Open the persisted Vulkan `wgpu::PipelineCache` outside `REGISTRY` so disk I/O and
        // `vkCreatePipelineCache` never contend with the global device-cache lock.
        #[cfg(any(target_os = "android", target_os = "linux", target_os = "macos", target_os = "windows"))]
        let mut disk_caches = super::vulkan_cache::VulkanDiskCaches::open(adapter, device);
        let cache = with_registry(|reg| {
            reg.retain(|(_, w)| w.strong_count() > 0);
            if let Some((_, weak)) = reg.iter().find(|(k, _)| *k == id)
                && let Some(existing) = weak.upgrade()
                && !existing.is_evicted()
            {
                existing.add_owner();
                return existing;
            }
            let fresh = CacheHandle::new(DevicePipelineCache::new(Some(id)));
            #[cfg(any(target_os = "android", target_os = "linux", target_os = "macos", target_os = "windows"))]
            if !disk_caches.is_empty() {
                fresh.save_coordinators.set(disk_caches.coordinators()).ok();
                fresh.install_disk_caches(std::mem::take(&mut disk_caches));
            }
            reg.push((id, CacheHandle::downgrade(&fresh)));
            fresh
        });
        #[cfg(any(target_os = "android", target_os = "linux", target_os = "macos", target_os = "windows"))]
        drop(disk_caches);
        Self { cache }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn downgrade(&self) -> WeakCache {
        CacheHandle::downgrade(&self.cache)
    }

    #[cfg(target_arch = "wasm32")]
    pub fn id(&self) -> Option<DeviceId> {
        self.cache.id
    }

    pub fn evict(&self) {
        self.cache.evict();
    }
}

impl Drop for DevicePipelineGuard {
    fn drop(&mut self) {
        if self.cache.release_owner() {
            self.cache.evict();
            #[cfg(target_arch = "wasm32")]
            crate::upload::on_wasm_device_teardown(with_registry(|r| r.iter().any(|(_, w)| w.upgrade().is_some_and(|c| !c.is_evicted()))));
            #[cfg(not(target_arch = "wasm32"))]
            {
                self.cache.windfoil_coordinator.shutdown_and_join();
                self.cache.pinned_coordinator.shutdown_and_join();
                self.cache.fill_coordinator.shutdown_and_join();
            }
            #[cfg(any(target_os = "android", target_os = "linux", target_os = "macos", target_os = "windows"))]
            if let Some(coords) = self.cache.save_coordinators.get() { coords.shutdown_and_join(); }
        }
    }
}

/// Evicts any registered cache matching `id` on `wasm32` (callable from `Send` callbacks).
#[cfg(target_arch = "wasm32")]
pub fn evict_by_id(id: Option<DeviceId>) {
    let Some(id) = id else { return };
    let found = with_registry(|reg| reg.iter().rev().find(|(k, _)| *k == id).and_then(|(_, weak)| weak.upgrade()));
    if let Some(cache) = found {
        cache.evict();
    }
}

/// Returns the active, non-evicted per-device built-in pipeline cache for `device`, if `device`
/// belongs to a live registered `Gpu` and no bypass scope is active.
pub fn for_device(device: &rune_gpu::Device) -> Option<CacheHandle> {
    if bypass_for_test() || is_bypassed() {
        return None;
    }
    let id = DeviceId::of(device)?;
    with_registry(|reg| {
        reg.iter()
            .rev()
            .find(|(k, _)| *k == id)
            .and_then(|(_, weak)| weak.upgrade())
            .filter(|cache| !cache.is_evicted())
    })
}

/// Test-only: whether `device` currently has an active entry in the global registry.
#[cfg(any(test, feature = "test-hooks"))]
pub fn is_registered(device: &rune_gpu::Device) -> bool {
    let Some(id) = DeviceId::of(device) else { return false };
    with_registry(|reg| reg.iter().any(|(k, weak)| *k == id && weak.upgrade().is_some_and(|c| !c.is_evicted())))
}

#[cfg(test)]
#[path = "cache_tests.rs"]
mod tests;
