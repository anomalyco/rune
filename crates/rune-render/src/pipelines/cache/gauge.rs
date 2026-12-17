//! Rust-heap accounting (`rune.gpu.wgpu_cpu`) for [`DevicePipelineCache`] and its backing [`Store`].

use std::collections::VecDeque;
use std::mem::size_of;

use super::{BoundedList, BoundedLru, DevicePipelineCache, Store};
use crate::dxbc;

/// Type-erased cached pipeline entry carrying its GPU handle counts for `rune.gpu.wgpu_cpu`
/// accounting so [`Store`] stays decoupled from optional effect-pipeline types.
#[derive(Clone)]
pub struct ErasedCachedEntry {
    #[cfg(not(target_arch = "wasm32"))]
    pub value: std::sync::Arc<dyn std::any::Any + Send + Sync>,
    #[cfg(target_arch = "wasm32")]
    pub value: std::rc::Rc<dyn std::any::Any>,
    pub pipelines: usize,
    pub layouts: usize,
    pub samplers: usize,
}

impl ErasedCachedEntry {
    /// Wraps `value` together with the pipeline, layout, and sampler counts it retains.
    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    pub fn new<T: std::any::Any + Send + Sync>(
        value: T,
        pipelines: usize,
        layouts: usize,
        samplers: usize,
    ) -> Self {
        Self { value: std::sync::Arc::new(value), pipelines, layouts, samplers }
    }

    /// Wraps `value` together with the pipeline, layout, and sampler counts it retains.
    #[cfg(target_arch = "wasm32")]
    #[inline]
    pub fn new<T: std::any::Any>(
        value: T,
        pipelines: usize,
        layouts: usize,
        samplers: usize,
    ) -> Self {
        Self { value: std::rc::Rc::new(value), pipelines, layouts, samplers }
    }

    /// Downcasts the erased payload to `T` and returns a clone when the type matches.
    #[inline]
    pub fn downcast_clone<T: Clone + 'static>(&self) -> Option<T> {
        self.value.downcast_ref::<T>().cloned()
    }
}

impl Default for Store {
    fn default() -> Self {
        Self {
            shader_purge: Default::default(),
            ubers: Default::default(),
            uber_pipelines: Default::default(),
            fill_pipelines: Default::default(),
            lcd_shaders: Default::default(),
            lcd_atlas_shaders: Default::default(),
            lcd_pipelines: Default::default(),
            #[cfg(any(target_os = "windows", target_os = "android", target_os = "linux"))]
            pinned: Default::default(),
            layer_blur: Default::default(),
            blur_atlas: Default::default(),
            backdrop_blur_base: Default::default(),
            backdrop_composite_base: Default::default(),
            backdrop_composite_pipelines: Default::default(),
            backdrop_blit_base: None,
            backdrop_blit: Default::default(),
            #[cfg(not(target_arch = "wasm32"))]
            csd_corners_shader: None,
            #[cfg(not(target_arch = "wasm32"))]
            csd_corners: Default::default(),
            damage_blit_base: None,
            damage_blit: Default::default(),
            damage_clear_base: None,
            damage_clear: Default::default(),
            surface_alpha_base: Default::default(),
            surface_alpha: Default::default(),
            compact: Default::default(),
            element_shader_base: None,
            element_shader_pipelines: Default::default(),
            element_shader_failed: Default::default(),
            element_shader_watchers: Vec::new(),
            #[cfg(any(target_os = "android", target_os = "linux"))]
            disk_caches: Default::default(),
            gauge: rune_gpu::wgpu_cpu_lease(),
        }
    }
}

#[inline]
fn deque_bytes<T>(d: &VecDeque<T>) -> usize {
    d.capacity().saturating_mul(size_of::<T>())
}

#[inline]
fn list_bytes<K, V>(l: &BoundedList<K, V>) -> usize {
    deque_bytes(&l.entries)
}

#[inline]
fn lru_bytes<K, V, const CAP: usize>(l: &BoundedLru<K, V, CAP>) -> usize {
    deque_bytes(&l.entries)
}

#[inline]
fn shaders_module_count(s: &dxbc::Shaders) -> usize {
    if s.vertex == s.fragment { 1 } else { 2 }
}

impl Store {
    /// Estimated CPU-side Rust-heap bytes retained by this device's `wgpu` handles, shader
    /// modules, compiled render pipelines, layouts, samplers, and cache containers.
    pub(super) fn wgpu_cpu_bytes(&self, has_device: bool) -> usize {
        let device_base = if has_device { rune_gpu::WGPU_CPU_DEVICE_BYTES } else { 0 };

        let mut containers = list_bytes(&self.ubers)
            .saturating_add(list_bytes(&self.uber_pipelines))
            .saturating_add(list_bytes(&self.fill_pipelines))
            .saturating_add(list_bytes(&self.lcd_shaders))
            .saturating_add(list_bytes(&self.lcd_atlas_shaders))
            .saturating_add(list_bytes(&self.lcd_pipelines))
            .saturating_add(list_bytes(&self.layer_blur))
            .saturating_add(list_bytes(&self.blur_atlas))
            .saturating_add(list_bytes(&self.backdrop_blur_base))
            .saturating_add(list_bytes(&self.backdrop_composite_base))
            .saturating_add(list_bytes(&self.backdrop_composite_pipelines))
            .saturating_add(list_bytes(&self.backdrop_blit))
            .saturating_add(list_bytes(&self.damage_blit))
            .saturating_add(list_bytes(&self.damage_clear))
            .saturating_add(list_bytes(&self.surface_alpha_base))
            .saturating_add(list_bytes(&self.surface_alpha))
            .saturating_add(self.compact.container_bytes())
            .saturating_add(lru_bytes(&self.element_shader_pipelines))
            .saturating_add(lru_bytes(&self.element_shader_failed))
            .saturating_add(
                self.element_shader_watchers.capacity().saturating_mul(size_of::<(
                    super::ElementShaderPipelineKey,
                    Vec<std::sync::Weak<rune_core::live::Wake>>,
                )>()),
            );
        for (_, list) in &self.element_shader_watchers {
            containers = containers.saturating_add(
                list.capacity()
                    .saturating_mul(size_of::<std::sync::Weak<rune_core::live::Wake>>()),
            );
        }
        #[cfg(any(target_os = "windows", target_os = "android", target_os = "linux"))]
        {
            containers = containers.saturating_add(list_bytes(&self.pinned));
            for (_, vec) in &self.pinned.entries {
                containers = containers.saturating_add(
                    vec.capacity().saturating_mul(size_of::<Option<rune_gpu::RenderPipeline>>()),
                );
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            containers = containers.saturating_add(list_bytes(&self.csd_corners));
        }

        let pipelines = self.uber_pipelines.entries.len()
            + self.fill_pipelines.entries.len()
            + self
                .lcd_pipelines
                .entries
                .iter()
                .map(|(_, v)| 1 + usize::from(v.atlas.is_some()))
                .sum::<usize>()
            + self.layer_blur.entries.iter().map(|(_, e)| e.pipelines).sum::<usize>()
            + self.blur_atlas.entries.iter().map(|(_, e)| e.pipelines).sum::<usize>()
            + self.backdrop_blur_base.entries.len() * 2
            + self.backdrop_composite_pipelines.entries.len() * 3
            + self.backdrop_blit.entries.len()
            + self.damage_blit.entries.len()
            + self.damage_clear.entries.len()
            + self.surface_alpha.entries.len()
            + self.compact.pipeline_count()
            + self.element_shader_pipelines.entries.len();
        #[cfg(any(target_os = "windows", target_os = "android", target_os = "linux"))]
        let pipelines = pipelines
            + self
                .pinned
                .entries
                .iter()
                .map(|(_, v)| v.iter().filter(|p| p.is_some()).count())
                .sum::<usize>();
        #[cfg(not(target_arch = "wasm32"))]
        let pipelines = pipelines + self.csd_corners.entries.len();

        let shader_modules = self
            .ubers
            .entries
            .iter()
            .filter_map(|(_, u)| u.shader.as_ref())
            .map(shaders_module_count)
            .sum::<usize>()
            + self
                .lcd_shaders
                .entries
                .iter()
                .map(|(_, s)| shaders_module_count(s))
                .sum::<usize>()
            + self
                .lcd_atlas_shaders
                .entries
                .iter()
                .map(|(_, s)| shaders_module_count(s))
                .sum::<usize>()
            + self
                .backdrop_composite_base
                .entries
                .iter()
                .filter_map(|(_, b)| b.composite.as_ref())
                .map(shaders_module_count)
                .sum::<usize>()
            + self
                .surface_alpha_base
                .entries
                .iter()
                .filter_map(|(_, b)| b.shaders.as_ref())
                .map(shaders_module_count)
                .sum::<usize>()
            + self.compact.shader_module_count(shaders_module_count)
            + usize::from(self.backdrop_blit_base.as_ref().is_some_and(|b| b.module.is_some()))
            + usize::from(self.damage_blit_base.as_ref().is_some_and(|b| b.module.is_some()))
            + usize::from(self.damage_clear_base.as_ref().is_some_and(|b| b.module.is_some()));
        #[cfg(not(target_arch = "wasm32"))]
        let shader_modules = shader_modules + usize::from(self.csd_corners_shader.is_some());

        let layouts = self.ubers.entries.len() * 2
            + self.layer_blur.entries.iter().map(|(_, e)| e.layouts).sum::<usize>()
            + self.blur_atlas.entries.iter().map(|(_, e)| e.layouts).sum::<usize>()
            + self.backdrop_blur_base.entries.len() * 2
            + self.backdrop_composite_base.entries.len()
            + usize::from(self.backdrop_blit_base.is_some()) * 2
            + usize::from(self.damage_blit_base.is_some()) * 2
            + usize::from(self.damage_clear_base.is_some())
            + self.surface_alpha_base.entries.len() * 2
            + self.compact.layout_count()
            + usize::from(self.element_shader_base.is_some()) * 2;

        let samplers = self.layer_blur.entries.iter().map(|(_, e)| e.samplers).sum::<usize>()
            + self.blur_atlas.entries.iter().map(|(_, e)| e.samplers).sum::<usize>()
            + self.backdrop_blur_base.entries.len()
            + usize::from(self.element_shader_base.is_some());

        #[cfg(any(target_os = "android", target_os = "linux"))]
        let disk_cache_bytes = [self.disk_caches.uber.as_ref(), self.disk_caches.aux.as_ref()]
            .into_iter()
            .flatten()
            .fold(0usize, |acc, dc| {
                let bytes = if dc.is_handle_open() {
                    rune_gpu::WGPU_CPU_PIPELINE_CACHE_BYTES
                        .saturating_add(rune_gpu::WGPU_CPU_PIPELINE_CACHE_COORD_BYTES)
                } else {
                    rune_gpu::WGPU_CPU_PIPELINE_CACHE_COORD_BYTES
                };
                acc.saturating_add(bytes)
            });
        #[cfg(not(any(target_os = "android", target_os = "linux")))]
        let disk_cache_bytes = 0usize;

        device_base
            .saturating_add(containers)
            .saturating_add(pipelines.saturating_mul(rune_gpu::WGPU_CPU_PIPELINE_BYTES))
            .saturating_add(
                shader_modules.saturating_mul(rune_gpu::WGPU_CPU_SHADER_MODULE_BYTES),
            )
            .saturating_add(layouts.saturating_mul(rune_gpu::WGPU_CPU_LAYOUT_BYTES))
            .saturating_add(samplers.saturating_mul(rune_gpu::WGPU_CPU_SAMPLER_BYTES))
            .saturating_add(disk_cache_bytes)
    }

    /// Syncs this device cache's `rune.gpu.wgpu_cpu` lease when `procwatch::gauges_enabled()` is
    /// true.
    #[inline]
    pub(super) fn sync_wgpu_cpu_gauge(&mut self, has_device: bool) {
        if procwatch::gauges_enabled() {
            let bytes = self.wgpu_cpu_bytes(has_device);
            self.gauge.set(bytes);
        }
    }
}

impl DevicePipelineCache {
    /// Creates a fresh [`Store`] initialized with its baseline `rune.gpu.wgpu_cpu` lease for
    /// `has_device`.
    pub(super) fn new_store(has_device: bool) -> Store {
        let mut store = Store::default();
        store.sync_wgpu_cpu_gauge(has_device);
        store
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn wgpu_cpu_leased_bytes(&self) -> usize {
        self.inspect_store(|s| s.gauge.bytes())
    }

    /// Looks up a cached [`crate::layer_blur::Pipeline`] from the type-erased `layer_blur` family.
    #[cfg(any(feature = "layer-effects", test))]
    #[inline]
    pub fn get_layer_blur(
        &self,
        format: rune_gpu::TextureFormat,
        precompiled: bool,
    ) -> Option<crate::layer_blur::Pipeline> {
        self.get_layer_blur_erased(format, precompiled)?.downcast_clone()
    }

    /// Inserts a [`crate::layer_blur::Pipeline`] into the type-erased `layer_blur` family.
    #[cfg(any(feature = "layer-effects", test))]
    #[inline]
    pub fn put_layer_blur(
        &self,
        format: rune_gpu::TextureFormat,
        precompiled: bool,
        value: crate::layer_blur::Pipeline,
    ) {
        self.put_layer_blur_erased(format, precompiled, ErasedCachedEntry::new(value, 5, 1, 1));
    }

    /// Looks up a cached [`crate::layers::blur_atlas::BlurAtlasPipelines`] from the type-erased
    /// `blur_atlas` family.
    #[cfg(any(feature = "layer-effects", test))]
    #[inline]
    pub fn get_blur_atlas(
        &self,
        uber: super::UberKey,
        layer_format: rune_gpu::TextureFormat,
        surface_format: rune_gpu::TextureFormat,
    ) -> Option<crate::layers::blur_atlas::BlurAtlasPipelines> {
        self.get_blur_atlas_erased(uber, layer_format, surface_format)?.downcast_clone()
    }

    /// Inserts a [`crate::layers::blur_atlas::BlurAtlasPipelines`] into the type-erased
    /// `blur_atlas` family.
    #[cfg(any(feature = "layer-effects", test))]
    #[inline]
    pub fn put_blur_atlas(
        &self,
        uber: super::UberKey,
        layer_format: rune_gpu::TextureFormat,
        surface_format: rune_gpu::TextureFormat,
        value: crate::layers::blur_atlas::BlurAtlasPipelines,
    ) {
        let pipelines = value.pipeline_count();
        self.put_blur_atlas_erased(
            uber,
            layer_format,
            surface_format,
            ErasedCachedEntry::new(value, pipelines, 3, 1),
        );
    }
}
