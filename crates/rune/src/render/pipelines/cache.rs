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

use super::super::{Blend, dxbc, element_shader::MAX_SHADER_PIPELINES, layer_blur, variant};

/// Upper bound on format-keyed pipeline entries retained per built-in pipeline family on a single
/// device. Real apps use 1-4 surface/layer formats; this bounds cache growth if exotic formats
/// are cycled on one device.
pub(crate) const MAX_PIPELINES_PER_FAMILY: usize = 16;

/// Stable identity of a live `wgpu::Device`, distinct across separate `wgpu::Instance`s (unlike
/// `wgpu::Device`'s `PartialEq`/`Hash`, which compares per-instance `DeviceId`s on `wgpu-core`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum DeviceId {
    #[cfg(not(target_arch = "wasm32"))]
    Hal(usize),
    #[cfg(all(target_arch = "wasm32", feature = "webgl"))]
    Hal(usize),
    #[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
    NativeMetal(usize),
    #[cfg(target_arch = "wasm32")]
    WebGpu(u64),
}

impl DeviceId {
    /// Extracts a unique identity for `device` without retaining any handle to it, or `None` if
    /// the backend cannot be identified safely.
    #[allow(unsafe_code)]
    pub(crate) fn of(device: &wgpu::Device) -> Option<Self> {
        #[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
        if let Some(ptr) = crate::gpu::metal::device_identity(device) {
            return Some(Self::NativeMetal(ptr));
        }
        #[cfg(target_os = "windows")]
        // SAFETY: borrows the HAL device only to read its heap address as an identity key.
        if let Some(hal) = unsafe { device.as_hal::<wgpu::hal::api::Dx12>() } {
            return Some(Self::Hal(std::ptr::from_ref(&*hal) as usize));
        }
        #[cfg(target_vendor = "apple")]
        // SAFETY: borrows the HAL device only to read its heap address as an identity key.
        if let Some(hal) = unsafe { device.as_hal::<wgpu::hal::api::Metal>() } {
            return Some(Self::Hal(std::ptr::from_ref(&*hal) as usize));
        }
        #[cfg(all(not(target_vendor = "apple"), not(target_arch = "wasm32"), not(target_os = "windows")))]
        // SAFETY: borrows the HAL device only to read its heap address as an identity key.
        if let Some(hal) = unsafe { device.as_hal::<wgpu::hal::api::Vulkan>() } {
            return Some(Self::Hal(std::ptr::from_ref(&*hal) as usize));
        }
        #[cfg(any(target_os = "android", all(target_arch = "wasm32", feature = "webgl")))]
        // SAFETY: borrows the HAL device only to read its heap address as an identity key.
        if let Some(hal) = unsafe { device.as_hal::<wgpu::hal::api::Gles>() } {
            return Some(Self::Hal(std::ptr::from_ref(&*hal) as usize));
        }
        #[cfg(feature = "test-gpu-noop")]
        // SAFETY: borrows the HAL device only to read its heap address as an identity key.
        if let Some(hal) = unsafe { device.as_hal::<wgpu::hal::api::Noop>() } {
            return Some(Self::Hal(std::ptr::from_ref(&*hal) as usize));
        }
        #[cfg(target_arch = "wasm32")]
        if device.as_webgpu().is_some() {
            return Some(Self::WebGpu(webgpu_device_id(device)));
        }
        #[cfg(target_arch = "wasm32")]
        {
            None
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let _ = device;
            None
        }
    }
}

/// Extracts `WebDevice`'s process-unique `wgpu::cmp::Identifier` (`NonZeroU64`) via its `Hash`
/// implementation (`DispatchDevice` discriminant + `WebDevice::ident`).
#[cfg(target_arch = "wasm32")]
fn webgpu_device_id(device: &wgpu::Device) -> u64 {
    use std::hash::{Hash, Hasher};
    struct CaptureU64(u64);
    impl Hasher for CaptureU64 {
        fn finish(&self) -> u64 { self.0 }
        fn write(&mut self, bytes: &[u8]) {
            for &b in bytes {
                self.0 = self.0.wrapping_mul(0x100000001b3) ^ u64::from(b);
            }
        }
        fn write_u64(&mut self, i: u64) { self.0 = i; }
    }
    let mut h = CaptureU64(0xcbf29ce484222325);
    device.hash(&mut h);
    h.finish()
}

/// Which built-in uber shader variant a renderer uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum UberKey {
    /// Classic `shader.wgsl` (`vs`, 4 bind-group entries).
    Classic { precompiled: bool },
    /// Windfoil `shader.wgsl` + `outline.wgsl` (`vs`, 5 bind-group entries).
    Windfoil { precompiled: bool },
}

/// Whether Windfoil precompiled bytecode is enabled for the current thread/process.
pub(crate) fn windfoil_precompiled() -> bool {
    #[cfg(target_os = "windows")]
    { super::super::dxbc::enabled() }
    #[cfg(target_os = "macos")]
    { super::super::metallib::metallib_enabled() }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    { false }
}

/// Whether Classic precompiled bytecode is enabled for the current thread/process.
pub(crate) fn classic_precompiled() -> bool {
    #[cfg(target_os = "macos")]
    { super::super::metallib::metallib_enabled() }
    #[cfg(not(target_os = "macos"))]
    { false }
}

/// Whether DXBC precompiled pass shaders (`surface_alpha`, `layer_blur`, `backdrop_blur`) are
/// enabled on this target.
pub(crate) fn pass_precompiled() -> bool {
    #[cfg(target_os = "windows")]
    { super::super::dxbc::enabled() }
    #[cfg(not(target_os = "windows"))]
    { false }
}

/// True in tests that force precompiled DXBC off (`dxbc::with_dxbc_enabled(false, ...)`) so
/// Naga HLSL freshness checks always compile WGSL fresh and emit logs.
pub(crate) fn bypass_for_test() -> bool {
    #[cfg(all(test, target_os = "windows"))]
    { super::super::dxbc::is_forced_off() }
    #[cfg(not(all(test, target_os = "windows")))]
    { false }
}

#[cfg(any(target_arch = "wasm32", test))]
std::thread_local! {
    static BYPASS_DEPTH: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn is_bypassed() -> bool {
    #[cfg(any(target_arch = "wasm32", test))]
    { BYPASS_DEPTH.with(|d| d.get() > 0) }
    #[cfg(not(any(target_arch = "wasm32", test)))]
    { false }
}

/// Runs `f` with the per-device pipeline cache bypassed on the current thread so throwaway,
/// diverted, or link-deferred renderers (such as WebGPU async pipeline warming and WebGL2
/// deferred `KHR_parallel_shader_compile` linking in `platform::web::pipelines`) neither read
/// from nor populate the shared device cache.
#[cfg(any(target_arch = "wasm32", test))]
pub(crate) fn without_cache<R>(f: impl FnOnce() -> R) -> R {
    struct Restore(usize);
    impl Drop for Restore {
        fn drop(&mut self) {
            BYPASS_DEPTH.with(|d| d.set(self.0));
        }
    }
    let prev = BYPASS_DEPTH.with(|d| {
        let prev = d.get();
        d.set(prev + 1);
        prev
    });
    let _restore = Restore(prev);
    f()
}

/// Immutable uber shader layouts and modules cached per `(DeviceId, UberKey)`.
#[derive(Clone)]
pub(crate) struct CachedUber {
    pub bind_layout: wgpu::BindGroupLayout,
    pub layout: wgpu::PipelineLayout,
    pub shader: Option<dxbc::Shaders>,
    pub source: variant::Source,
}

/// Key for a cached uber `RenderPipeline` (main pass, `extra` formats, isolated layer target,
/// layer composite, or `Blend::PlusLighter`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct UberPipelineKey {
    pub uber: UberKey,
    pub format: wgpu::TextureFormat,
    pub vertex_entry: &'static str,
    pub blend: Blend,
}

/// Key for a cached dual-source subpixel LCD `RenderPipeline`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct LcdPipelineKey {
    pub uber: UberKey,
    pub format: wgpu::TextureFormat,
    pub vertex_entry: &'static str,
    pub precompiled: bool,
}

/// Immutable down/up pipelines, bind-group layouts, and sampler for [`super::super::backdrop_blur`].
#[derive(Clone)]
pub(crate) struct BackdropBlurBase {
    pub down: wgpu::RenderPipeline,
    pub up: wgpu::RenderPipeline,
    pub level_layout: wgpu::BindGroupLayout,
    pub result_layout: wgpu::BindGroupLayout,
    pub sampler: wgpu::Sampler,
}

/// Immutable composite pipeline layout and shader stages for [`super::super::backdrop_blur`].
#[derive(Clone)]
pub(crate) struct BackdropCompositeBase {
    pub composite_layout: wgpu::PipelineLayout,
    pub composite: Option<dxbc::Shaders>,
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    pub composite_precompiled: bool,
}

/// Composite render pipelines for [`super::super::backdrop_blur`] on one target format.
#[derive(Clone)]
pub(crate) struct BackdropCompositePipelines {
    /// Single-pass `SourceOver` composite for targets whose pixels are guaranteed opaque (`a == 1`).
    pub source_over: wgpu::RenderPipeline,
    /// Pass 1 for translucent targets: scales destination RGBA by `1 - cov` using a 1x1 white mask.
    pub erase: wgpu::RenderPipeline,
    /// Pass 2 for translucent targets: adds premultiplied `col * cov` onto the attenuated target.
    pub add: wgpu::RenderPipeline,
}

/// Immutable bind-group layout, pipeline layout, and shader for `damaged::Blit`.
#[derive(Clone)]
pub(crate) struct DamageBlitBase {
    pub layout: wgpu::BindGroupLayout,
    pub pipeline_layout: wgpu::PipelineLayout,
    pub module: Option<wgpu::ShaderModule>,
}

/// Immutable bind-group layout, pipeline layout, and shader for `pass::blit::BackdropBlit`.
#[derive(Clone)]
pub(crate) struct BackdropBlitBase {
    pub layout: wgpu::BindGroupLayout,
    pub pipeline_layout: wgpu::PipelineLayout,
    pub module: Option<wgpu::ShaderModule>,
}

/// Immutable pipeline layout and shader for `damaged::Clear`.
#[derive(Clone)]
pub(crate) struct DamageClearBase {
    pub pipeline_layout: wgpu::PipelineLayout,
    pub module: Option<wgpu::ShaderModule>,
}

/// Immutable bind-group layout, pipeline layout, and shaders for `surface_alpha::AlphaSurface`.
#[derive(Clone)]
pub(crate) struct SurfaceAlphaBase {
    pub layout: wgpu::BindGroupLayout,
    pub pipeline_layout: wgpu::PipelineLayout,
    pub shaders: Option<dxbc::Shaders>,
}

/// Key for a cached custom `El::shader` `RenderPipeline` (`ShaderSpec::content_hash`, target
/// `TextureFormat`).
///
/// All other pipeline descriptor fields (`ElementShaderBase` layouts, `rune_vs_main` vertex entry,
/// default primitive/multisample state, `blend: None`, `ColorWrites::ALL`, `depth_stencil: None`)
/// are invariant across custom element shaders; the fragment entry point is hashed into
/// `content_hash`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct ElementShaderPipelineKey {
    pub content_hash: u64,
    pub format: wgpu::TextureFormat,
}

/// Immutable bind-group layout, pipeline layout, and sampler for custom `El::shader` passes.
#[derive(Clone)]
pub(crate) struct ElementShaderBase {
    pub bind_layout: wgpu::BindGroupLayout,
    pub pipeline_layout: wgpu::PipelineLayout,
    pub sampler: wgpu::Sampler,
}

/// Bounded LRU key-value list (front = least recently used, back = most recently used) with zero
/// heap allocation until first insert.
struct BoundedLru<K, V, const CAP: usize> {
    entries: Vec<(K, V)>,
}

impl<K, V, const CAP: usize> Default for BoundedLru<K, V, CAP> {
    fn default() -> Self { Self { entries: Vec::new() } }
}

impl<K: PartialEq, V: Clone, const CAP: usize> BoundedLru<K, V, CAP> {
    fn get(&mut self, key: &K) -> Option<V> {
        let pos = self.entries.iter().position(|(k, _)| k == key)?;
        if pos + 1 < self.entries.len() {
            self.entries[pos..].rotate_left(1);
        }
        Some(self.entries.last()?.1.clone())
    }

    fn insert(&mut self, key: K, value: V) -> Option<V> {
        if CAP == 0 {
            return Some(value);
        }
        if let Some(pos) = self.entries.iter().position(|(k, _)| *k == key) {
            let old = std::mem::replace(&mut self.entries[pos].1, value);
            if pos + 1 < self.entries.len() {
                self.entries[pos..].rotate_left(1);
            }
            return Some(old);
        }
        let evicted = (self.entries.len() >= CAP).then(|| self.entries.remove(0).1);
        self.entries.push((key, value));
        evicted
    }

    #[cfg(test)]
    fn len(&self) -> usize { self.entries.len() }
}

/// Bounded FIFO key-value list with zero heap allocation until first insert.
struct BoundedList<K, V> {
    entries: Vec<(K, V)>,
}

impl<K, V> Default for BoundedList<K, V> {
    fn default() -> Self { Self { entries: Vec::new() } }
}

impl<K: PartialEq, V: Clone> BoundedList<K, V> {
    fn get(&self, key: &K) -> Option<V> {
        self.entries.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone())
    }

    fn insert(&mut self, key: K, value: V) -> Option<V> {
        if let Some(slot) = self.entries.iter_mut().find(|(k, _)| *k == key) {
            return Some(std::mem::replace(&mut slot.1, value));
        }
        let evicted = (self.entries.len() >= MAX_PIPELINES_PER_FAMILY).then(|| self.entries.remove(0).1);
        self.entries.push((key, value));
        evicted
    }

    #[cfg(test)]
    fn len(&self) -> usize { self.entries.len() }
}

#[derive(Default)]
struct Store {
    ubers: BoundedList<UberKey, CachedUber>,
    uber_pipelines: BoundedList<UberPipelineKey, wgpu::RenderPipeline>,
    fill_pipelines: BoundedList<UberKey, wgpu::RenderPipeline>,
    lcd_shaders: BoundedList<bool, dxbc::Shaders>,
    lcd_pipelines: BoundedList<LcdPipelineKey, wgpu::RenderPipeline>,
    #[cfg(any(target_os = "windows", target_os = "android", target_os = "linux"))]
    pinned: BoundedList<(wgpu::TextureFormat, bool), Vec<Option<wgpu::RenderPipeline>>>,
    layer_blur: BoundedList<(wgpu::TextureFormat, bool), layer_blur::Pipeline>,
    backdrop_blur_base: BoundedList<(wgpu::TextureFormat, bool), BackdropBlurBase>,
    backdrop_composite_base: BoundedList<(UberKey, bool), BackdropCompositeBase>,
    backdrop_composite_pipelines: BoundedList<(UberKey, wgpu::TextureFormat, bool), BackdropCompositePipelines>,
    backdrop_blit_base: Option<BackdropBlitBase>,
    backdrop_blit: BoundedList<wgpu::TextureFormat, wgpu::RenderPipeline>,
    #[cfg(not(target_arch = "wasm32"))]
    csd_corners_shader: Option<wgpu::ShaderModule>,
    #[cfg(not(target_arch = "wasm32"))]
    csd_corners: BoundedList<wgpu::TextureFormat, wgpu::RenderPipeline>,
    damage_blit_base: Option<DamageBlitBase>,
    damage_blit: BoundedList<wgpu::TextureFormat, wgpu::RenderPipeline>,
    damage_clear_base: Option<DamageClearBase>,
    damage_clear: BoundedList<wgpu::TextureFormat, wgpu::RenderPipeline>,
    surface_alpha_base: BoundedList<bool, SurfaceAlphaBase>,
    surface_alpha: BoundedList<(wgpu::TextureFormat, bool), wgpu::RenderPipeline>,
    element_shader_base: Option<ElementShaderBase>,
    element_shader_pipelines: BoundedLru<ElementShaderPipelineKey, wgpu::RenderPipeline, MAX_SHADER_PIPELINES>,
    #[cfg(any(target_os = "android", target_os = "linux"))]
    disk_cache: Option<super::vulkan_cache::DeviceDiskCache>,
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
                pub(crate) fn $get(&self, $($arg: $ty),*) -> Option<$value> {
                    self.read(|s| s.$field.get(&($($arg),*))).flatten()
                }
                $(#[$list_meta])*
                pub(crate) fn $put(&self, $($arg: $ty),*, value: $value) {
                    let displaced = self.write(|s| s.$field.insert(($($arg),*), value));
                    drop(displaced);
                }
            )*
            $(
                $(#[$one_meta])*
                pub(crate) fn $sget(&self) -> Option<$svalue> {
                    self.read(|s| s.$single.clone()).flatten()
                }
                $(#[$one_meta])*
                pub(crate) fn $sput(&self, value: $svalue) {
                    let displaced = self.write(|s| s.$single.replace(value));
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
            #[cfg(test)]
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
                n + self.element_shader_pipelines.len()
            }
        }
    };
}

cached_pipelines! {
    ubers: get_uber / put_uber (key: UberKey) -> CachedUber;
    uber_pipelines: get_uber_pipeline / put_uber_pipeline (key: UberPipelineKey) -> wgpu::RenderPipeline;
    fill_pipelines: get_fill_pipeline / put_fill_pipeline (key: UberKey) -> wgpu::RenderPipeline;
    lcd_shaders: get_lcd_shader / put_lcd_shader (precompiled: bool) -> dxbc::Shaders;
    lcd_pipelines: get_lcd_pipeline / put_lcd_pipeline (key: LcdPipelineKey) -> wgpu::RenderPipeline;
    #[cfg(any(target_os = "windows", target_os = "android", target_os = "linux"))]
    pinned: get_pinned / put_pinned (format: wgpu::TextureFormat, precompiled: bool) -> Vec<Option<wgpu::RenderPipeline>>;
    layer_blur: get_layer_blur / put_layer_blur (format: wgpu::TextureFormat, precompiled: bool) -> layer_blur::Pipeline;
    backdrop_blur_base: get_backdrop_blur_base / put_backdrop_blur_base (format: wgpu::TextureFormat, precompiled: bool) -> BackdropBlurBase;
    backdrop_composite_base: get_backdrop_composite_base / put_backdrop_composite_base (uber: UberKey, precompiled: bool) -> BackdropCompositeBase;
    backdrop_composite_pipelines: get_backdrop_composite_pipeline / put_backdrop_composite_pipeline (uber: UberKey, format: wgpu::TextureFormat, precompiled: bool) -> BackdropCompositePipelines;
    backdrop_blit: get_backdrop_blit / put_backdrop_blit (format: wgpu::TextureFormat) -> wgpu::RenderPipeline;
    #[cfg(not(target_arch = "wasm32"))]
    csd_corners: get_csd_corners / put_csd_corners (format: wgpu::TextureFormat) -> wgpu::RenderPipeline;
    damage_blit: get_damage_blit / put_damage_blit (format: wgpu::TextureFormat) -> wgpu::RenderPipeline;
    damage_clear: get_damage_clear / put_damage_clear (format: wgpu::TextureFormat) -> wgpu::RenderPipeline;
    surface_alpha_base: get_surface_alpha_base / put_surface_alpha_base (precompiled: bool) -> SurfaceAlphaBase;
    surface_alpha: get_surface_alpha / put_surface_alpha (format: wgpu::TextureFormat, precompiled: bool) -> wgpu::RenderPipeline;
    =>
    #[cfg(not(target_arch = "wasm32"))]
    csd_corners_shader: get_csd_corners_shader / put_csd_corners_shader -> wgpu::ShaderModule;
    backdrop_blit_base: get_backdrop_blit_base / put_backdrop_blit_base -> BackdropBlitBase;
    damage_blit_base: get_damage_blit_base / put_damage_blit_base -> DamageBlitBase;
    damage_clear_base: get_damage_clear_base / put_damage_clear_base -> DamageClearBase;
    element_shader_base: get_element_shader_base / put_element_shader_base -> ElementShaderBase;
}
#[cfg(not(target_arch = "wasm32"))]
pub(crate) type CacheHandle = Arc<DevicePipelineCache>;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) type WeakCache = Weak<DevicePipelineCache>;

#[cfg(target_arch = "wasm32")]
pub(crate) type CacheHandle = Rc<DevicePipelineCache>;
#[cfg(target_arch = "wasm32")]
pub(crate) type WeakCache = Weak<DevicePipelineCache>;

#[cfg(not(target_arch = "wasm32"))]
pub(crate) struct DevicePipelineCache {
    id: Option<DeviceId>,
    owners: AtomicUsize,
    evicted: AtomicBool,
    store: Mutex<Store>,
    #[cfg(any(target_os = "android", target_os = "linux"))]
    save_coordinator: std::sync::OnceLock<Arc<super::vulkan_cache::SaveCoordinator>>,
}

#[cfg(target_arch = "wasm32")]
pub(crate) struct DevicePipelineCache {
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
            Self {
                id, owners: AtomicUsize::new(1), evicted: AtomicBool::new(id.is_none()),
                store: Mutex::new(Store::default()),
                #[cfg(any(target_os = "android", target_os = "linux"))]
                save_coordinator: std::sync::OnceLock::new(),
            }
        }
        #[cfg(target_arch = "wasm32")]
        {
            Self { id, owners: Cell::new(1), evicted: Cell::new(id.is_none()), store: RefCell::new(Store::default()) }
        }
    }

    pub(crate) fn is_evicted(&self) -> bool {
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
        { self.owners.fetch_sub(1, Ordering::AcqRel) == 1 }
        #[cfg(target_arch = "wasm32")]
        {
            let prev = self.owners.get();
            self.owners.set(prev.saturating_sub(1));
            prev == 1
        }
    }

    /// Marks this device's cache evicted, removes it from the registry, and drops all cached GPU
    /// handles outside any lock. Safe to call repeatedly or from a device-lost callback.
    pub(crate) fn evict(&self) {
        #[cfg(not(target_arch = "wasm32"))]
        self.evicted.store(true, Ordering::Release);
        #[cfg(any(target_os = "android", target_os = "linux"))]
        if let Some(coord) = self.save_coordinator.get() { coord.mark_shutdown(); }
        #[cfg(target_arch = "wasm32")]
        self.evicted.set(true);

        if let Some(id) = self.id {
            let self_ptr = std::ptr::from_ref(self);
            with_registry(|reg| {
                reg.retain(|(k, weak)| {
                    weak.strong_count() > 0 && !(*k == id && std::ptr::eq(weak.as_ptr(), self_ptr))
                });
            });
        }
        // Swap out the store under the lock, then drop GPU handles AFTER releasing the lock so
        // wgpu drop paths can never invert locks with `store` or `REGISTRY`.
        let dropped = {
            #[cfg(not(target_arch = "wasm32"))]
            { std::mem::take(&mut *self.store.lock().unwrap_or_else(|e| e.into_inner())) }
            #[cfg(target_arch = "wasm32")]
            { std::mem::take(&mut *self.store.borrow_mut()) }
        };
        drop(dropped);
    }

    /// Retrieves a validated custom `El::shader` pipeline from the per-device LRU cache,
    /// refreshing its recency.
    pub(crate) fn get_element_shader_pipeline(
        &self,
        key: ElementShaderPipelineKey,
    ) -> Option<wgpu::RenderPipeline> {
        self.write(|s| s.element_shader_pipelines.get(&key)).flatten()
    }

    /// Inserts a validated custom `El::shader` pipeline into the per-device LRU cache, dropping
    /// any displaced, evicted, or post-eviction handle outside `store`'s lock.
    pub(crate) fn put_element_shader_pipeline(
        &self,
        key: ElementShaderPipelineKey,
        value: wgpu::RenderPipeline,
    ) {
        let mut value = Some(value);
        let displaced = self.write(|s| {
            s.element_shader_pipelines.insert(key, value.take().expect("value taken once"))
        });
        drop((displaced, value));
    }

    /// Refills the cached uber shader on an existing `CachedUber` entry, dropping any displaced
    /// or uninserted handle outside `store`'s lock.
    pub(crate) fn set_uber_shader(&self, key: UberKey, shader: dxbc::Shaders) {
        let mut shader = Some(shader);
        let displaced = self.write(|s| {
            let (_, u) = s.ubers.entries.iter_mut().find(|(k, _)| *k == key)?;
            u.shader.replace(shader.take()?)
        });
        drop((displaced, shader));
    }

    /// Releases retained `wgpu::ShaderModule` handles while keeping compiled `RenderPipeline`s and layouts.
    /// Drops happen outside `store`'s lock so wgpu drop paths cannot invert lock order.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn drop_shader_modules(&self) {
        let mut dropped = Vec::new();
        self.write(|s| {
            let push = |out: &mut Vec<wgpu::ShaderModule>, sh: dxbc::Shaders| { out.push(sh.vertex); out.push(sh.fragment); };
            for (_, u) in &mut s.ubers.entries { if let Some(sh) = u.shader.take() { push(&mut dropped, sh); } }
            for (_, sh) in s.lcd_shaders.entries.drain(..) { push(&mut dropped, sh); }
            for (_, b) in &mut s.backdrop_composite_base.entries { if let Some(sh) = b.composite.take() { push(&mut dropped, sh); } }
            for (_, b) in &mut s.surface_alpha_base.entries { if let Some(sh) = b.shaders.take() { push(&mut dropped, sh); } }
            if let Some(b) = &mut s.backdrop_blit_base && let Some(m) = b.module.take() { dropped.push(m); }
            if let Some(b) = &mut s.damage_blit_base && let Some(m) = b.module.take() { dropped.push(m); }
            if let Some(b) = &mut s.damage_clear_base && let Some(m) = b.module.take() { dropped.push(m); }
            if let Some(m) = s.csd_corners_shader.take() { dropped.push(m); }
        });
        drop(dropped);
    }

    fn read<R>(&self, f: impl FnOnce(&Store) -> R) -> Option<R> {
        if self.is_evicted() { return None; }
        #[cfg(not(target_arch = "wasm32"))]
        let guard = self.store.lock().unwrap_or_else(|e| e.into_inner());
        #[cfg(target_arch = "wasm32")]
        let guard = self.store.borrow();
        if self.is_evicted() { return None; }
        Some(f(&guard))
    }

    fn write<R>(&self, f: impl FnOnce(&mut Store) -> R) -> Option<R> {
        if self.is_evicted() { return None; }
        #[cfg(not(target_arch = "wasm32"))]
        let mut guard = self.store.lock().unwrap_or_else(|e| e.into_inner());
        #[cfg(target_arch = "wasm32")]
        let mut guard = self.store.borrow_mut();
        if self.is_evicted() { return None; }
        Some(f(&mut guard))
    }

    #[cfg(test)]
    pub(crate) fn total_entries(&self) -> usize {
        #[cfg(not(target_arch = "wasm32"))]
        { self.store.lock().unwrap_or_else(|e| e.into_inner()).total_entries() }
        #[cfg(target_arch = "wasm32")]
        { self.store.borrow().total_entries() }
    }

    #[cfg(test)]
    pub(crate) fn uber_pipeline_count(&self) -> usize {
        #[cfg(not(target_arch = "wasm32"))]
        { self.store.lock().unwrap_or_else(|e| e.into_inner()).uber_pipelines.len() }
        #[cfg(target_arch = "wasm32")]
        { self.store.borrow().uber_pipelines.len() }
    }

    #[cfg(test)]
    pub(crate) fn element_shader_pipeline_count(&self) -> usize {
        #[cfg(not(target_arch = "wasm32"))]
        { self.store.lock().unwrap_or_else(|e| e.into_inner()).element_shader_pipelines.len() }
        #[cfg(target_arch = "wasm32")]
        { self.store.borrow().element_shader_pipelines.len() }
    }
}

/// RAII owner held on [`super::super::Gpu`] (declared ahead of `Gpu::device`) so dropping the
/// final `Gpu` for a device evicts its cached shaders and pipelines before `wgpu::Device` drops,
/// without requiring `impl Drop for Gpu` (preserving field destructuring of `Gpu`).
pub(crate) struct DevicePipelineGuard {
    cache: CacheHandle,
}

impl DevicePipelineGuard {
    pub(crate) fn register(adapter: &wgpu::Adapter, device: &wgpu::Device) -> Self {
        #[cfg(not(any(target_os = "android", target_os = "linux")))]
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
        #[cfg(any(target_os = "android", target_os = "linux"))]
        let mut disk_cache = super::vulkan_cache::DeviceDiskCache::open(adapter, device);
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
            #[cfg(any(target_os = "android", target_os = "linux"))]
            if let Some(dc) = disk_cache.take() {
                fresh.save_coordinator.set(dc.coordinator()).ok();
                drop(fresh.write(|s| s.disk_cache.replace(dc)));
            }
            reg.push((id, CacheHandle::downgrade(&fresh)));
            fresh
        });
        #[cfg(any(target_os = "android", target_os = "linux"))]
        drop(disk_cache);
        Self { cache }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn downgrade(&self) -> WeakCache { CacheHandle::downgrade(&self.cache) }

    #[cfg(target_arch = "wasm32")]
    pub(crate) fn id(&self) -> Option<DeviceId> { self.cache.id }

    pub(crate) fn evict(&self) { self.cache.evict(); }
}

impl Drop for DevicePipelineGuard {
    fn drop(&mut self) {
        if self.cache.release_owner() {
            self.cache.evict();
            #[cfg(any(target_os = "android", target_os = "linux"))]
            if let Some(coord) = self.cache.save_coordinator.get() { coord.shutdown_and_join(); }
        }
    }
}

/// Evicts any registered cache matching `id` on `wasm32` (callable from `Send` callbacks).
#[cfg(target_arch = "wasm32")]
pub(crate) fn evict_by_id(id: Option<DeviceId>) {
    let Some(id) = id else { return };
    let found = with_registry(|reg| {
        reg.iter().rev().find(|(k, _)| *k == id).and_then(|(_, weak)| weak.upgrade())
    });
    if let Some(cache) = found {
        cache.evict();
    }
}

/// Returns the active, non-evicted per-device built-in pipeline cache for `device`, if `device`
/// belongs to a live registered `Gpu` and no bypass scope is active.
pub(crate) fn for_device(device: &wgpu::Device) -> Option<CacheHandle> {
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

/// Returns the device's Vulkan `wgpu::PipelineCache` handle on Android and Linux desktop (or
/// `None` elsewhere or when `PIPELINE_CACHE` is unavailable).
pub(crate) fn wgpu_pipeline_cache(device: &wgpu::Device) -> Option<wgpu::PipelineCache> {
    #[cfg(any(target_os = "android", target_os = "linux"))]
    {
        for_device(device)?.read(|s| s.disk_cache.as_ref().map(|dc| dc.pipeline_cache())).flatten()
    }
    #[cfg(not(any(target_os = "android", target_os = "linux")))]
    {
        let _ = device;
        None
    }
}

/// Marks that a new render pipeline was created against `device`'s Vulkan `PipelineCache`.
pub(crate) fn note_pipeline_compiled(device: &wgpu::Device) {
    #[cfg(any(target_os = "android", target_os = "linux"))]
    if let Some(cache) = for_device(device) {
        cache.read(|s| {
            if let Some(dc) = &s.disk_cache {
                dc.mark_dirty();
            }
        });
    }
    #[cfg(not(any(target_os = "android", target_os = "linux")))]
    let _ = device;
}

/// Schedules a single-flight asynchronous save of `device`'s Vulkan `PipelineCache` when new
/// pipelines have been compiled since the last save.
pub(crate) fn flush_pipeline_cache_async(device: &wgpu::Device) {
    #[cfg(any(target_os = "android", target_os = "linux"))]
    if let Some(cache) = for_device(device)
        && let Some((key, coordinator)) = cache
            .read(|s| {
                s.disk_cache
                    .as_ref()
                    .filter(|dc| dc.has_pending())
                    .map(|dc| dc.save_handle())
            })
            .flatten()
    {
        let weak = CacheHandle::downgrade(&cache);
        drop(cache);
        super::vulkan_cache::DeviceDiskCache::flush_async(key, coordinator, move || {
            let strong = weak.upgrade()?;
            if strong.is_evicted() {
                return None;
            }
            let pc = strong
                .read(|store| store.disk_cache.as_ref().map(|d| d.pipeline_cache()))
                .flatten()?;
            drop(strong);
            pc.get_data()
        });
    }
    #[cfg(not(any(target_os = "android", target_os = "linux")))]
    let _ = device;
}

/// Test-only: whether `device` currently has an active entry in the global registry.
#[cfg(test)]
pub(crate) fn is_registered(device: &wgpu::Device) -> bool {
    let Some(id) = DeviceId::of(device) else { return false };
    with_registry(|reg| {
        reg.iter().any(|(k, weak)| *k == id && weak.upgrade().is_some_and(|c| !c.is_evicted()))
    })
}

#[cfg(test)]
#[path = "cache_tests.rs"]
mod tests;