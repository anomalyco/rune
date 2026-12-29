//! Direct-sampled Vulkan `VkSamplerYcbcrConversion` / `VkExternalFormatANDROID` sampler, layout,
//! and pipeline caches for Android `AHardwareBuffer` frames rendered by `SurfaceRenderer`.

use super::ycbcr_blit::BlitKey;
use crate::native_surface::pipeline::blend_state;
use rune_core::Blend;
use rune_gpu::{AlignedSpv, VkYcbcrConversionDesc, VkYcbcrSampler};
use std::sync::Arc;

pub(crate) static VIDEO_YCBCR_VS_SPV: &AlignedSpv<[u8]> =
    &AlignedSpv(*include_bytes!("../../../shaders/vulkan/video_ycbcr_vs.spv"));
pub(crate) static VIDEO_YCBCR_FS_SPV: &AlignedSpv<[u8]> =
    &AlignedSpv(*include_bytes!("../../../shaders/vulkan/video_ycbcr_fs.spv"));

const MAX_CACHED_SAMPLERS: usize = 8;
const MAX_CACHED_LAYOUTS: usize = 8;
const MAX_CACHED_PIPELINES: usize = 16;

/// Immutable-sampler YCbCr metadata carried by a direct-sampled Android `AHardwareBuffer` import.
#[derive(Clone, Debug)]
pub(crate) struct DirectYcbcrBinding {
    pub(crate) sampler: VkYcbcrSampler,
    pub(crate) opaque_alpha: bool,
}

impl DirectYcbcrBinding {
    #[inline]
    pub(crate) const fn id(&self) -> u64 {
        self.sampler.id()
    }
}

pub(super) fn conversion_desc_from_blit_key(key: &BlitKey) -> VkYcbcrConversionDesc {
    VkYcbcrConversionDesc {
        format: key.vk_format,
        external_format: key.external_format,
        ycbcr_model: key.ycbcr_model,
        ycbcr_range: key.ycbcr_range,
        components: key.components,
        x_chroma_offset: key.x_chroma_offset,
        y_chroma_offset: key.y_chroma_offset,
        linear_filter: key.linear_filter,
    }
}

fn create_ycbcr_bind_layout(
    device: &rune_gpu::Device,
    sampler: &VkYcbcrSampler,
) -> Result<rune_gpu::BindGroupLayout, String> {
    let entries = [
        rune_gpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: rune_gpu::ShaderStages::VERTEX_FRAGMENT,
            ty: rune_gpu::BindingType::Buffer {
                ty: rune_gpu::BufferBindingType::Uniform,
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        },
        rune_gpu::BindGroupLayoutEntry {
            binding: 1,
            visibility: rune_gpu::ShaderStages::FRAGMENT,
            ty: rune_gpu::BindingType::Texture {
                sample_type: rune_gpu::TextureSampleType::Float { filterable: true },
                view_dimension: rune_gpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        },
    ];
    device.create_bind_group_layout_with_ycbcr_sampler(
        &rune_gpu::BindGroupLayoutDescriptor {
            label: Some("video ycbcr direct"),
            entries: &entries,
        },
        1,
        sampler,
    )
}

/// Bounded per-device LRU cache of `VkYcbcrSampler` handles owned by `android::Importer`.
#[derive(Default)]
pub(super) struct YcbcrSamplerCache {
    entries: Vec<(VkYcbcrConversionDesc, VkYcbcrSampler)>,
    shaders_ok: Option<bool>,
}

impl YcbcrSamplerCache {
    /// Returns `true` when the device can create the precompiled direct-YCbCr SPIR-V modules.
    /// Probed once per importer so unsupported devices fail closed to the pooled blit.
    pub(super) fn is_disabled(&self) -> bool {
        self.shaders_ok == Some(false)
    }

    pub(super) fn get_or_create(
        &mut self,
        device: &rune_gpu::Device,
        desc: VkYcbcrConversionDesc,
    ) -> Result<VkYcbcrSampler, String> {
        if self.shaders_ok.is_none() {
            let ok = device.try_create_shader_spv(VIDEO_YCBCR_VS_SPV.as_words()).is_ok()
                && device.try_create_shader_spv(VIDEO_YCBCR_FS_SPV.as_words()).is_ok();
            self.shaders_ok = Some(ok);
        }
        if self.shaders_ok != Some(true) {
            return Err("direct YCbCr SPIR-V shader module creation failed".into());
        }
        if let Some(pos) = self.entries.iter().position(|(k, _)| *k == desc) {
            let entry = self.entries.remove(pos);
            let sampler = entry.1.clone();
            self.entries.push(entry);
            return Ok(sampler);
        }
        let sampler = device.create_vk_ycbcr_sampler(&desc)?;
        // Probe immutable-sampler layout creation up front so layout failures fall back to blit.
        let _ = create_ycbcr_bind_layout(device, &sampler)?;
        if self.entries.len() >= MAX_CACHED_SAMPLERS {
            self.entries.remove(0);
        }
        self.entries.push((desc, sampler.clone()));
        Ok(sampler)
    }
}

/// Bounded per-renderer LRU cache of immutable-sampler bind-group layouts and graphics pipelines
/// keyed by [`VkYcbcrSampler::id`], target format, and [`Blend`].
#[derive(Default)]
pub(crate) struct YcbcrPipelineCache {
    vs: Option<rune_gpu::ShaderModule>,
    fs: Option<rune_gpu::ShaderModule>,
    layouts: Vec<(u64, rune_gpu::BindGroupLayout)>,
    pipelines: Vec<((u64, rune_gpu::TextureFormat, Blend), Arc<rune_gpu::RenderPipeline>)>,
}

impl YcbcrPipelineCache {
    fn ensure_shaders(
        &mut self,
        device: &rune_gpu::Device,
    ) -> Result<(&rune_gpu::ShaderModule, &rune_gpu::ShaderModule), String> {
        if self.vs.is_none() {
            self.vs = Some(device.try_create_shader_spv(VIDEO_YCBCR_VS_SPV.as_words())?);
        }
        if self.fs.is_none() {
            self.fs = Some(device.try_create_shader_spv(VIDEO_YCBCR_FS_SPV.as_words())?);
        }
        match (&self.vs, &self.fs) {
            (Some(vs), Some(fs)) => Ok((vs, fs)),
            _ => Err("direct YCbCr shader modules unavailable".into()),
        }
    }

    pub(crate) fn layout_for(
        &mut self,
        device: &rune_gpu::Device,
        binding: &DirectYcbcrBinding,
    ) -> Result<rune_gpu::BindGroupLayout, String> {
        let id = binding.id();
        if let Some(pos) = self.layouts.iter().position(|(k, _)| *k == id) {
            let entry = self.layouts.remove(pos);
            let layout = entry.1.clone();
            self.layouts.push(entry);
            return Ok(layout);
        }
        let layout = create_ycbcr_bind_layout(device, &binding.sampler)?;
        if self.layouts.len() >= MAX_CACHED_LAYOUTS {
            self.layouts.remove(0);
        }
        self.layouts.push((id, layout.clone()));
        Ok(layout)
    }

    pub(crate) fn pipeline_for(
        &mut self,
        device: &rune_gpu::Device,
        binding: &DirectYcbcrBinding,
        format: rune_gpu::TextureFormat,
        blend: Blend,
    ) -> Result<Arc<rune_gpu::RenderPipeline>, String> {
        let key = (binding.id(), format, blend);
        if let Some(pos) = self.pipelines.iter().position(|(k, _)| *k == key) {
            let entry = self.pipelines.remove(pos);
            let pipe = Arc::clone(&entry.1);
            self.pipelines.push(entry);
            return Ok(pipe);
        }
        let layout = self.layout_for(device, binding)?;
        let (vs, fs) = self.ensure_shaders(device)?;
        let pl = device.create_pipeline_layout(&rune_gpu::PipelineLayoutDescriptor {
            label: Some("video ycbcr direct"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let pipeline = Arc::new(device.create_render_pipeline(&rune_gpu::RenderPipelineDescriptor {
            label: Some("video ycbcr direct"),
            layout: Some(&pl),
            vertex: rune_gpu::VertexState {
                module: vs,
                entry_point: Some("main"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            primitive: rune_gpu::PrimitiveState {
                topology: rune_gpu::PrimitiveTopology::TriangleStrip,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(rune_gpu::FragmentState {
                module: fs,
                entry_point: Some("main"),
                compilation_options: Default::default(),
                targets: &[Some(rune_gpu::ColorTargetState {
                    format,
                    blend: Some(blend_state(blend)),
                    write_mask: rune_gpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: None,
        }));
        if self.pipelines.len() >= MAX_CACHED_PIPELINES {
            self.pipelines.remove(0);
        }
        self.pipelines.push((key, Arc::clone(&pipeline)));
        Ok(pipeline)
    }

    /// Drops cached shader modules when no surfaces are being drawn; compiled pipelines stay valid.
    pub(crate) fn trim_idle(&mut self) {
        self.vs = None;
        self.fs = None;
    }
}

/// Builds a 2-binding `BindGroup` (uniform buffer + immutable-sampler `COMBINED_IMAGE_SAMPLER`
/// view) for a direct-sampled Android YCbCr `AHardwareBuffer`.
pub(crate) fn bind_group(
    device: &rune_gpu::Device,
    layout: &rune_gpu::BindGroupLayout,
    uniform: &rune_gpu::Buffer,
    texture: &rune_gpu::Texture,
) -> rune_gpu::BindGroup {
    let view = texture.create_view(&Default::default());
    device.create_bind_group(&rune_gpu::BindGroupDescriptor {
        label: Some("video ycbcr frame"),
        layout,
        entries: &[
            rune_gpu::BindGroupEntry {
                binding: 0,
                resource: uniform.as_entire_binding(),
            },
            rune_gpu::BindGroupEntry {
                binding: 1,
                resource: rune_gpu::BindingResource::TextureView(&view),
            },
        ],
    })
}
