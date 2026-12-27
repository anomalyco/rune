//! Per-device lazy cache of render-pass mipmap downsample shader state and pipelines.
//!
//! Each backend stores [`DeviceMipmapCache`] on its outer `Device` handle (never inside an inner
//! state owned back by `RenderPipeline`, `ShaderModule`, or `Sampler`), so there is no reference
//! cycle: cloned `Device` handles, distinct [`super::MipmapGenerator`] instances, and
//! [`super::generate_mipmaps`] calls share one [`DownsampleCore`] and one `RenderPipeline` per
//! target [`TextureFormat`], while `Device::destroy` (terminally, even before `Device::poll`
//! flips `is_lost`) and dropping the last handle retaining the cache (`Device`, native
//! `CommandEncoder`, or Metal `CommandBuffer` on DX12/Vulkan/Metal) release all cached GPU objects.
//!
//! GPU resource creation, `Device::is_lost` queries, and drops of replaced or cleared entries all
//! run strictly outside `self.inner` so the mutex remains a pure leaf lock.

#![forbid(unsafe_code)]

use core::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use crate::{
    AddressMode, BindGroupLayout, BindGroupLayoutDescriptor, BindGroupLayoutEntry, BindingType,
    ColorTargetState, ColorWrites, Device, FilterMode, FragmentState, MipmapFilterMode,
    PipelineLayout, PipelineLayoutDescriptor, RenderPipeline, RenderPipelineDescriptor, Sampler,
    SamplerBindingType, SamplerDescriptor, ShaderModule, ShaderModuleDescriptor, ShaderSource,
    ShaderStages, TextureFormat, TextureSampleType, TextureViewDimension, VertexState,
};

/// Shared refcounted pointer matching the active backend's threading model (`Rc` on single-threaded
/// browser WebGPU; `Arc` elsewhere).
#[cfg(target_arch = "wasm32")]
type Shared<T> = std::rc::Rc<T>;
#[cfg(not(target_arch = "wasm32"))]
type Shared<T> = std::sync::Arc<T>;

static NEXT_DOWNSAMPLE_CACHE_ID: AtomicU64 = AtomicU64::new(1);

fn next_cache_id() -> u64 {
    NEXT_DOWNSAMPLE_CACHE_ID.fetch_add(1, Ordering::Relaxed)
}

#[derive(Debug)]
pub(super) struct DownsampleCore {
    pub(super) id: u64,
    shader: ShaderModule,
    pub(super) sampler: Sampler,
    pub(super) bind_group_layout: BindGroupLayout,
    pipeline_layout: PipelineLayout,
}

impl DownsampleCore {
    fn new(device: &Device) -> Self {
        let shader = device.create_shader_module(ShaderModuleDescriptor {
            label: Some("rune_gpu mipmap downsample shader"),
            source: ShaderSource::Wgsl(super::DOWNSAMPLE_WGSL.into()),
        });
        let sampler = device.create_sampler(&SamplerDescriptor {
            label: Some("rune_gpu mipmap linear sampler"),
            address_mode_u: AddressMode::ClampToEdge,
            address_mode_v: AddressMode::ClampToEdge,
            address_mode_w: AddressMode::ClampToEdge,
            mag_filter: FilterMode::Linear,
            min_filter: FilterMode::Linear,
            mipmap_filter: MipmapFilterMode::Nearest,
            ..Default::default()
        });
        let bind_group_layout = device.create_bind_group_layout(&BindGroupLayoutDescriptor {
            label: Some("rune_gpu mipmap bgl"),
            entries: &[
                BindGroupLayoutEntry {
                    binding: 0,
                    visibility: ShaderStages::FRAGMENT,
                    ty: BindingType::Texture {
                        sample_type: TextureSampleType::Float { filterable: true },
                        view_dimension: TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                BindGroupLayoutEntry {
                    binding: 1,
                    visibility: ShaderStages::FRAGMENT,
                    ty: BindingType::Sampler(SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&PipelineLayoutDescriptor {
            label: Some("rune_gpu mipmap pipeline layout"),
            bind_group_layouts: &[Some(&bind_group_layout)],
            immediate_size: 0,
        });
        Self {
            id: next_cache_id(),
            shader,
            sampler,
            bind_group_layout,
            pipeline_layout,
        }
    }

    fn create_pipeline(&self, device: &Device, format: TextureFormat) -> RenderPipeline {
        device.create_render_pipeline(&RenderPipelineDescriptor {
            label: Some("rune_gpu mipmap downsample pipeline"),
            layout: Some(&self.pipeline_layout),
            vertex: VertexState {
                module: &self.shader,
                entry_point: Some("vs_main"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            fragment: Some(FragmentState {
                module: &self.shader,
                entry_point: Some("fs_main"),
                compilation_options: Default::default(),
                targets: &[Some(ColorTargetState {
                    format,
                    blend: None,
                    write_mask: ColorWrites::ALL,
                })],
            }),
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            multiview_mask: None,
            cache: None,
        })
    }
}

#[derive(Debug)]
struct DownsampleCache {
    core: Shared<DownsampleCore>,
    /// One pipeline per target format; a device sees only a handful of render-downsample formats,
    /// so a linear scan of a small `Vec` avoids hashing `TextureFormat` on every lookup.
    pipelines: Vec<(TextureFormat, RenderPipeline)>,
}

impl DownsampleCache {
    fn find_pipeline(&self, format: TextureFormat) -> Option<RenderPipeline> {
        self.pipelines.iter().find(|(f, _)| *f == format).map(|(_, p)| p.clone())
    }
}

#[derive(Debug, Default)]
struct CacheState {
    /// Set permanently by [`DeviceMipmapCache::destroy`] (from `Device::destroy`) so calls made
    /// after `destroy()` — including before a deferred `Device::poll()` flips `is_lost()` — never
    /// repopulate the cache.
    destroyed: bool,
    /// Incremented on every clear or destroy so an in-flight cold init racing `clear_if_id` or
    /// `destroy` cannot insert a superseded entry.
    epoch: u64,
    entry: Option<DownsampleCache>,
}

/// Per-device, lazily populated cache of mipmap downsample resources (strict leaf lock).
#[derive(Debug, Default)]
pub(crate) struct DeviceMipmapCache {
    inner: Mutex<CacheState>,
}

impl DeviceMipmapCache {
    /// Returns the active cache generation ID without creating GPU resources.
    pub(super) fn cache_id(&self) -> Option<u64> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.entry.as_ref().map(|cache| cache.core.id)
    }

    /// Number of per-format downsample pipelines currently cached for this device.
    pub(super) fn pipeline_count(&self) -> usize {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.entry.as_ref().map_or(0, |cache| cache.pipelines.len())
    }

    /// Returns the shared core and cached pipeline for `format`, compiling missing entries outside
    /// the mutex, refusing to retain invalid handles or populate a destroyed/lost device, and
    /// dropping any superseded candidate outside the mutex.
    pub(super) fn acquire(
        &self,
        device: &Device,
        format: TextureFormat,
    ) -> (Shared<DownsampleCore>, RenderPipeline) {
        self.acquire_with(
            device,
            format,
            DownsampleCore::create_pipeline,
            core_is_valid,
            pipeline_is_valid,
        )
    }

    fn acquire_with(
        &self,
        device: &Device,
        format: TextureFormat,
        create_pipeline: impl FnOnce(&DownsampleCore, &Device, TextureFormat) -> RenderPipeline,
        is_core_valid: impl FnOnce(&DownsampleCore) -> bool,
        is_pipeline_valid: impl FnOnce(&RenderPipeline) -> bool,
    ) -> (Shared<DownsampleCore>, RenderPipeline) {
        let (destroyed, start_epoch, existing) = {
            let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let hit = guard
                .entry
                .as_ref()
                .map(|cache| (Shared::clone(&cache.core), cache.find_pipeline(format)));
            (guard.destroyed, guard.epoch, hit)
        };
        if destroyed {
            let core = Shared::new(DownsampleCore::new(device));
            let pipeline = create_pipeline(&core, device, format);
            return (core, pipeline);
        }
        let core = match existing {
            Some((core, Some(pipeline))) => return (core, pipeline),
            Some((core, None)) => core,
            None => {
                let candidate = Shared::new(DownsampleCore::new(device));
                let core_valid = is_core_valid(&candidate);
                let lost = device.is_lost();
                let (chosen, hit, dropped) = {
                    let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                    if guard.destroyed {
                        (candidate, None, None)
                    } else if let Some(cache) = guard.entry.as_ref() {
                        (Shared::clone(&cache.core), cache.find_pipeline(format), Some(candidate))
                    } else if lost || guard.epoch != start_epoch || !core_valid {
                        (candidate, None, None)
                    } else {
                        guard.entry = Some(DownsampleCache {
                            core: Shared::clone(&candidate),
                            pipelines: Vec::new(),
                        });
                        (candidate, None, None)
                    }
                };
                drop(dropped);
                if let Some(pipeline) = hit {
                    return (chosen, pipeline);
                }
                chosen
            }
        };
        let candidate = create_pipeline(&core, device, format);
        if !is_pipeline_valid(&candidate) {
            // Never cache an invalid pipeline; also drop an unvalidated core that has not yet
            // produced any valid pipeline so a lazily-failed shader module can retry fresh.
            let dropped = {
                let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                if guard
                    .entry
                    .as_ref()
                    .is_some_and(|cache| cache.core.id == core.id && cache.pipelines.is_empty())
                {
                    guard.epoch = guard.epoch.wrapping_add(1);
                    guard.entry.take()
                } else {
                    None
                }
            };
            drop(dropped);
            return (core, candidate);
        }
        let lost = device.is_lost();
        let (pipeline, dropped) = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let destroyed = guard.destroyed;
            match guard.entry.as_mut() {
                Some(cache) if !destroyed && cache.core.id == core.id && !lost => {
                    if let Some(existing) = cache.find_pipeline(format) {
                        (existing, Some(candidate))
                    } else {
                        cache.pipelines.push((format, candidate.clone()));
                        (candidate, None)
                    }
                }
                _ => (candidate, None),
            }
        };
        drop(dropped);
        (core, pipeline)
    }

    /// Terminally marks this cache destroyed (called from `Device::destroy`) and drops any cached
    /// shader state and pipelines strictly outside `self.inner`.
    pub(crate) fn destroy(&self) {
        let dropped = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.destroyed = true;
            guard.epoch = guard.epoch.wrapping_add(1);
            guard.entry.take()
        };
        drop(dropped);
    }

    /// Non-terminally drops the cached shader state and pipelines strictly outside `self.inner`.
    #[cfg(all(test, not(target_arch = "wasm32")))]
    pub(super) fn clear(&self) {
        let dropped = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.epoch = guard.epoch.wrapping_add(1);
            guard.entry.take()
        };
        drop(dropped);
    }

    /// Non-terminally drops the cached entry only if its generation matches `id`, strictly outside
    /// `self.inner`.
    pub(super) fn clear_if_id(&self, id: u64) {
        let dropped = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if guard.entry.as_ref().is_some_and(|cache| cache.core.id == id) {
                guard.epoch = guard.epoch.wrapping_add(1);
                guard.entry.take()
            } else {
                None
            }
        };
        drop(dropped);
    }

    #[cfg(all(
        test,
        any(target_os = "linux", target_os = "android", all(target_os = "windows", feature = "dx12-backend")),
        not(feature = "test-gpu-noop"),
    ))]
    pub(super) fn replace_sampler_for_test(&self, sampler: Sampler) -> u64 {
        let (bad_id, old) = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let cache = guard.entry.as_mut().expect("cache");
            let bad_id = next_cache_id();
            let old = Shared::clone(&cache.core);
            cache.core = Shared::new(DownsampleCore {
                id: bad_id,
                shader: old.shader.clone(),
                sampler,
                bind_group_layout: old.bind_group_layout.clone(),
                pipeline_layout: old.pipeline_layout.clone(),
            });
            (bad_id, old)
        };
        drop(old);
        bad_id
    }

    #[cfg(all(test, not(target_arch = "wasm32")))]
    pub(super) fn shader_for_test(&self) -> Option<ShaderModule> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.entry.as_ref().map(|cache| cache.core.shader.clone())
    }

    #[cfg(all(test, not(target_arch = "wasm32")))]
    pub(super) fn pipeline_for_test(&self, format: TextureFormat) -> Option<RenderPipeline> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.entry.as_ref().and_then(|cache| cache.find_pipeline(format))
    }
}

#[cfg(all(
    any(
        all(target_vendor = "apple", feature = "metal-backend"),
        all(target_os = "windows", feature = "dx12-backend"),
        target_os = "linux",
        target_os = "android",
    ),
    not(feature = "test-gpu-noop"),
))]
fn pipeline_is_valid(pipeline: &RenderPipeline) -> bool {
    pipeline.raw().is_some()
}

#[cfg(not(all(
    any(
        all(target_vendor = "apple", feature = "metal-backend"),
        all(target_os = "windows", feature = "dx12-backend"),
        target_os = "linux",
        target_os = "android",
    ),
    not(feature = "test-gpu-noop"),
)))]
fn pipeline_is_valid(_pipeline: &RenderPipeline) -> bool {
    true
}

#[cfg(all(any(target_os = "linux", target_os = "android"), not(feature = "test-gpu-noop")))]
fn core_is_valid(core: &DownsampleCore) -> bool {
    core.shader.is_valid()
        && core.sampler.raw.is_some()
        && core.bind_group_layout.raw.is_some()
        && core.pipeline_layout.raw.is_some()
}

#[cfg(all(target_os = "windows", feature = "dx12-backend", not(feature = "test-gpu-noop")))]
fn core_is_valid(core: &DownsampleCore) -> bool {
    core.shader.raw.is_some() && core.sampler.raw.is_some() && core.pipeline_layout.raw.is_some()
}

#[cfg(all(target_vendor = "apple", feature = "metal-backend", not(feature = "test-gpu-noop")))]
fn core_is_valid(core: &DownsampleCore) -> bool {
    // Metal WGSL shaders parse lazily at pipeline creation, so shader failures surface via
    // `!pipeline_is_valid` and drop the empty-pipeline core in `acquire_with`.
    core.pipeline_layout.raw.is_some() && crate::metal::exports::sampler_is_valid(&core.sampler)
}

#[cfg(not(all(
    any(
        all(target_vendor = "apple", feature = "metal-backend"),
        all(target_os = "windows", feature = "dx12-backend"),
        target_os = "linux",
        target_os = "android",
    ),
    not(feature = "test-gpu-noop"),
)))]
fn core_is_valid(_core: &DownsampleCore) -> bool {
    true
}

#[cfg(test)]
#[path = "cache_tests.rs"]
mod tests;
