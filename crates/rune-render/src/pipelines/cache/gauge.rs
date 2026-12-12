//! Rust-heap accounting (`rune.gpu.wgpu_cpu`) for [`DevicePipelineCache`] and its backing [`Store`].

use std::collections::VecDeque;
use std::mem::size_of;

use super::{BoundedList, BoundedLru, DevicePipelineCache, Store};
use crate::dxbc;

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
            compact_glyph_base: Default::default(),
            compact_glyph_pipelines: Default::default(),
            compact_glyph_lcd_pipelines: Default::default(),
            element_shader_base: None,
            element_shader_pipelines: Default::default(),
            element_shader_failed: Default::default(),
            element_shader_watchers: Vec::new(),
            #[cfg(any(target_os = "android", target_os = "linux"))]
            disk_cache: None,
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
            .saturating_add(list_bytes(&self.backdrop_blur_base))
            .saturating_add(list_bytes(&self.backdrop_composite_base))
            .saturating_add(list_bytes(&self.backdrop_composite_pipelines))
            .saturating_add(list_bytes(&self.backdrop_blit))
            .saturating_add(list_bytes(&self.damage_blit))
            .saturating_add(list_bytes(&self.damage_clear))
            .saturating_add(list_bytes(&self.surface_alpha_base))
            .saturating_add(list_bytes(&self.surface_alpha))
            .saturating_add(list_bytes(&self.compact_glyph_base))
            .saturating_add(list_bytes(&self.compact_glyph_pipelines))
            .saturating_add(list_bytes(&self.compact_glyph_lcd_pipelines))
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
                    vec.capacity().saturating_mul(size_of::<Option<wgpu::RenderPipeline>>()),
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
            + self.layer_blur.entries.len() * 5
            + self.backdrop_blur_base.entries.len() * 2
            + self.backdrop_composite_pipelines.entries.len() * 3
            + self.backdrop_blit.entries.len()
            + self.damage_blit.entries.len()
            + self.damage_clear.entries.len()
            + self.surface_alpha.entries.len()
            + self.compact_glyph_pipelines.entries.len()
            + self.compact_glyph_lcd_pipelines.entries.len()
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
            + self
                .compact_glyph_base
                .entries
                .iter()
                .map(|(_, b)| {
                    b.shaders.as_ref().map_or(0, shaders_module_count)
                        + b.lcd_shaders.as_ref().map_or(0, shaders_module_count)
                })
                .sum::<usize>()
            + usize::from(self.backdrop_blit_base.as_ref().is_some_and(|b| b.module.is_some()))
            + usize::from(self.damage_blit_base.as_ref().is_some_and(|b| b.module.is_some()))
            + usize::from(self.damage_clear_base.as_ref().is_some_and(|b| b.module.is_some()));
        #[cfg(not(target_arch = "wasm32"))]
        let shader_modules = shader_modules + usize::from(self.csd_corners_shader.is_some());

        let layouts = self.ubers.entries.len() * 2
            + self.layer_blur.entries.len()
            + self.backdrop_blur_base.entries.len() * 2
            + self.backdrop_composite_base.entries.len()
            + usize::from(self.backdrop_blit_base.is_some()) * 2
            + usize::from(self.damage_blit_base.is_some()) * 2
            + usize::from(self.damage_clear_base.is_some())
            + self.surface_alpha_base.entries.len() * 2
            + self.compact_glyph_base.entries.len() * 2
            + usize::from(self.element_shader_base.is_some()) * 2;

        let samplers = self.layer_blur.entries.len()
            + self.backdrop_blur_base.entries.len()
            + usize::from(self.element_shader_base.is_some());

        #[cfg(any(target_os = "android", target_os = "linux"))]
        let disk_cache_bytes = match &self.disk_cache {
            Some(dc) if dc.is_handle_open() => rune_gpu::WGPU_CPU_PIPELINE_CACHE_BYTES
                .saturating_add(rune_gpu::WGPU_CPU_PIPELINE_CACHE_COORD_BYTES),
            Some(_) => rune_gpu::WGPU_CPU_PIPELINE_CACHE_COORD_BYTES,
            None => 0,
        };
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
}
