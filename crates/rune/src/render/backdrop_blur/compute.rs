//! Portable, capability-gated region-bounded compute mip down-filter for [`super::BackdropBlur`].
//!
//! Samples a filterable `texture_2d<f32>` input (never a read-only `bgra8unorm` storage texture,
//! respecting Chrome 140's WebGPU deprecation and core WebGPU format rules) and writes legal
//! write-only RGBA offscreen mip views (`rgba8unorm` or `rgba16float`).
//!
//! Each mip level runs in its own compute pass without assuming cross-workgroup WGSL barriers or
//! coherent last-workgroup handoffs, so subresource transitions are explicit on Vulkan, DX12,
//! Metal, and browser WebGPU. The upsample reconstruction chain remains the existing scissored
//! 9-tap tent graphics pass so per-radius crossfade weights and edge spread stay identical.
//!
//! Built lazily only when [`ResolvedBackend::ComputeDown`] is actively selected, keeping cold
//! startup cost zero and leaving precompiled raster Metal `.metallib` and DXBC tables untouched.

use bytemuck::{Pod, Zeroable};

use super::Level;

/// Raw compute downsample WGSL (`backdrop_blur_down.wgsl`, canonical `rgba16float` template).
pub(crate) const DOWN_WGSL: &str = crate::render::uber_wgsl::BACKDROP_BLUR_DOWN;

/// Anchor token inside [`DOWN_WGSL`] replaced when specializing for [`StorageTargetFormat`].
const STORAGE_ANCHOR: &str = "texture_storage_2d<rgba16float, write>";

/// Compute workgroup edge length in texels (`8 × 8 = 64` invocations, matching core WebGPU limits).
pub(super) const WORKGROUP_SIZE: u32 = 8;

/// Downsample filter backend policy for in-window `El::backdrop_blur` pyramids.
///
/// The 9-tap tent upsample reconstruction always runs through the scissored raster pass.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum BackdropFilterBackend {
    /// Picks the safest portable backend from device limits, target format, and platform shader
    /// precompilation status. Always selects [`Self::RasterDual`] on WebGL2 / downlevel devices
    /// lacking storage textures and on hardware `*Srgb` formats (which prohibit `STORAGE_BINDING`).
    #[default]
    Auto,
    /// Always runs the scissored Jimenez 13-tap raster dual-filter downsample chain.
    RasterDual,
    /// Runs the region-bounded Jimenez 13-tap compute downsample chain writing legal RGBA
    /// offscreen mip views (`rgba8unorm` or `rgba16float` — never `bgra8unorm` storage textures),
    /// falling back automatically to [`Self::RasterDual`] when device limits or texture format
    /// prohibit compute storage output.
    ComputeDown,
}

/// Legal WebGPU core write-only storage texture formats for the compute downsample mip chain.
///
/// `Bgra8Unorm` is intentionally unrepresentable: `Bgra8Unorm` surfaces sample the filterable
/// BGRA backdrop copy and write a legal `Rgba8Unorm` offscreen downsample chain at identical
/// 4 B/px residency.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum StorageTargetFormat {
    /// 4 B/px normalized RGBA storage (`rgba8unorm`), used for `Rgba8Unorm` and `Bgra8Unorm`.
    Rgba8Unorm,
    /// 8 B/px extended-range half-float RGBA storage (`rgba16float`), preserving negative
    /// wide-gamut primaries and `> 1.0` EDR highlights unclamped.
    Rgba16Float,
}

impl StorageTargetFormat {
    /// Maps a pyramid's target format to its legal core RGBA storage texture format, or returns
    /// `None` when the format must stay on the raster downsample path (for example `*Srgb` formats
    /// that forbid `STORAGE_BINDING` and rely on hardware sRGB encode/decode, or 10-bit/32F).
    #[inline]
    pub(super) const fn for_pyramid(format: wgpu::TextureFormat) -> Option<Self> {
        use wgpu::TextureFormat as F;
        match format {
            F::Rgba8Unorm | F::Bgra8Unorm => Some(Self::Rgba8Unorm),
            F::Rgba16Float => Some(Self::Rgba16Float),
            _ => None,
        }
    }

    /// Corresponding `wgpu::TextureFormat` (guaranteed never to be `Bgra8Unorm` or `*Srgb`).
    #[inline]
    pub(super) const fn wgpu_format(self) -> wgpu::TextureFormat {
        match self {
            Self::Rgba8Unorm => wgpu::TextureFormat::Rgba8Unorm,
            Self::Rgba16Float => wgpu::TextureFormat::Rgba16Float,
        }
    }

    /// WGSL texel format identifier used in `texture_storage_2d<<fmt>, write>`.
    #[inline]
    pub(super) const fn wgsl_token(self) -> &'static str {
        match self {
            Self::Rgba8Unorm => "rgba8unorm",
            Self::Rgba16Float => "rgba16float",
        }
    }
}

/// Concrete downsample backend chosen for a pyramid after capability gating.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum ResolvedBackend {
    RasterDual,
    ComputeDown(StorageTargetFormat),
}

/// Device capability snapshot used to gate [`BackdropFilterBackend::ComputeDown`] without calling
/// `Device::limits()` on every frame (which crosses JS interop on browser WebGPU).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ComputeDownCaps {
    pub(super) max_storage_textures_per_shader_stage: u32,
    pub(super) max_sampled_textures_per_shader_stage: u32,
    pub(super) max_samplers_per_shader_stage: u32,
    pub(super) max_uniform_buffers_per_shader_stage: u32,
    pub(super) max_compute_invocations_per_workgroup: u32,
    pub(super) max_compute_workgroup_size_x: u32,
    pub(super) max_compute_workgroup_size_y: u32,
    pub(super) max_compute_workgroups_per_dimension: u32,
    /// When `true`, [`BackdropFilterBackend::Auto`] stays on the precompiled raster dual-filter
    /// path (avoiding unprecompiled cold shader compiles and preserving framebuffer compression on
    /// tile-based GPUs), while explicit [`BackdropFilterBackend::ComputeDown`] still opts in.
    pub(super) prefer_raster_in_auto: bool,
}

impl ComputeDownCaps {
    /// Captures compute downsample limits from `limits`.
    #[inline]
    pub(super) const fn from_limits(limits: &wgpu::Limits, prefer_raster_in_auto: bool) -> Self {
        Self {
            max_storage_textures_per_shader_stage: limits.max_storage_textures_per_shader_stage,
            max_sampled_textures_per_shader_stage: limits.max_sampled_textures_per_shader_stage,
            max_samplers_per_shader_stage: limits.max_samplers_per_shader_stage,
            max_uniform_buffers_per_shader_stage: limits.max_uniform_buffers_per_shader_stage,
            max_compute_invocations_per_workgroup: limits.max_compute_invocations_per_workgroup,
            max_compute_workgroup_size_x: limits.max_compute_workgroup_size_x,
            max_compute_workgroup_size_y: limits.max_compute_workgroup_size_y,
            max_compute_workgroups_per_dimension: limits.max_compute_workgroups_per_dimension,
            prefer_raster_in_auto,
        }
    }

    /// Reads limits once from `device`. Defaults `prefer_raster_in_auto` to `true` because the
    /// raster dual-filter pipeline ships precompiled in Metal `.metallib` and DX12 DXBC and avoids
    /// adding `STORAGE_BINDING` to default frames until compute wins are explicitly opted into.
    pub(super) fn from_device(device: &wgpu::Device) -> Self {
        let limits = device.limits();
        Self::from_limits(&limits, true)
    }

    /// Returns `true` when device limits support an `8 × 8` compute pass sampling one filtered
    /// texture and writing one write-only RGBA storage texture with a dynamic uniform buffer.
    #[inline]
    pub(super) const fn supports_compute(self) -> bool {
        let invocations = WORKGROUP_SIZE * WORKGROUP_SIZE;
        self.max_storage_textures_per_shader_stage >= 1
            && self.max_sampled_textures_per_shader_stage >= 1
            && self.max_samplers_per_shader_stage >= 1
            && self.max_uniform_buffers_per_shader_stage >= 1
            && self.max_compute_invocations_per_workgroup >= invocations
            && self.max_compute_workgroup_size_x >= WORKGROUP_SIZE
            && self.max_compute_workgroup_size_y >= WORKGROUP_SIZE
            && self.max_compute_workgroups_per_dimension >= 1
    }

    /// Returns `true` when a dispatch of `(width, height)` texels fits within
    /// `max_compute_workgroups_per_dimension`.
    #[inline]
    pub(super) const fn fits_extent(self, width: u32, height: u32) -> bool {
        let (gx, gy) = workgroup_counts(width, height);
        gx <= self.max_compute_workgroups_per_dimension
            && gy <= self.max_compute_workgroups_per_dimension
    }
}

/// Resolves the concrete downsample backend for `(policy, pyramid_format, pyramid_size, caps)`.
#[inline]
pub(super) const fn resolve_backend(
    policy: BackdropFilterBackend,
    pyramid_format: wgpu::TextureFormat,
    pyramid_size: [u32; 2],
    caps: ComputeDownCaps,
) -> ResolvedBackend {
    let want_compute = match policy {
        BackdropFilterBackend::RasterDual => false,
        BackdropFilterBackend::Auto => !caps.prefer_raster_in_auto,
        BackdropFilterBackend::ComputeDown => true,
    };
    if !want_compute
        || !caps.supports_compute()
        || !caps.fits_extent(pyramid_size[0], pyramid_size[1])
    {
        return ResolvedBackend::RasterDual;
    }
    match StorageTargetFormat::for_pyramid(pyramid_format) {
        Some(storage_fmt) => ResolvedBackend::ComputeDown(storage_fmt),
        None => ResolvedBackend::RasterDual,
    }
}

/// Computes `(workgroups_x, workgroups_y)` covering `(width, height)` texels with `8 × 8` tiles.
#[inline]
pub(super) const fn workgroup_counts(width: u32, height: u32) -> (u32, u32) {
    (
        width.div_ceil(WORKGROUP_SIZE),
        height.div_ceil(WORKGROUP_SIZE),
    )
}

/// Dynamic uniform payload read by `backdrop_blur_down.wgsl::cs_down`.
///
/// Extends [`Level`] (bytes `0..64`) in-place inside the existing 256-byte dynamic uniform slot
/// (`super::SLOT`), adding `scissor: [x, y, width, height]` at bytes `64..80` with zero extra GPU
/// buffer allocations or ABI changes to `backdrop_blur.wgsl` / `backdrop_composite.wgsl`.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub(super) struct DownLevel {
    pub(super) level: Level,
    pub(super) scissor: [u32; 4],
}

const _: () = {
    assert!(std::mem::size_of::<DownLevel>() == 80);
    assert!(std::mem::offset_of!(DownLevel, level) == 0);
    assert!(std::mem::offset_of!(DownLevel, scissor) == 64);
    assert!(std::mem::size_of::<DownLevel>() as u64 <= super::SLOT);
};

/// Specializes [`DOWN_WGSL`] for `format` (`rgba8unorm` or `rgba16float`).
pub(super) fn compute_down_wgsl(format: StorageTargetFormat) -> String {
    debug_assert_eq!(
        DOWN_WGSL.matches(STORAGE_ANCHOR).count(),
        1,
        "backdrop_blur_down.wgsl must contain `{STORAGE_ANCHOR}` exactly once",
    );
    match format {
        StorageTargetFormat::Rgba16Float => DOWN_WGSL.to_owned(),
        StorageTargetFormat::Rgba8Unorm => DOWN_WGSL.replacen(
            STORAGE_ANCHOR,
            &format!("texture_storage_2d<{}, write>", format.wgsl_token()),
            1,
        ),
    }
}

/// Lazily compiled compute downsample pipeline and bind-group layout for one
/// [`StorageTargetFormat`].
pub(super) struct ComputeDownPipeline {
    pub(super) format: StorageTargetFormat,
    pub(super) layout: wgpu::BindGroupLayout,
    pub(super) pipeline: wgpu::ComputePipeline,
}

impl ComputeDownPipeline {
    pub(super) fn new(device: &wgpu::Device, format: StorageTargetFormat) -> Self {
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("backdrop blur compute down"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::StorageTexture {
                        access: wgpu::StorageTextureAccess::WriteOnly,
                        format: format.wgpu_format(),
                        view_dimension: wgpu::TextureViewDimension::D2,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: true,
                        min_binding_size: wgpu::BufferSize::new(
                            std::mem::size_of::<DownLevel>() as u64
                        ),
                    },
                    count: None,
                },
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("backdrop blur compute down"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let wgsl = compute_down_wgsl(format);
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("backdrop blur compute down"),
            source: wgpu::ShaderSource::Wgsl(wgsl.into()),
        });
        let pipeline_cache = crate::render::pipelines::cache::wgpu_pipeline_cache(device);
        let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("backdrop blur compute down"),
            layout: Some(&pipeline_layout),
            module: &module,
            entry_point: Some("cs_down"),
            compilation_options: Default::default(),
            cache: pipeline_cache.as_ref(),
        });
        Self {
            format,
            layout,
            pipeline,
        }
    }

    pub(super) fn bind(
        &self,
        device: &wgpu::Device,
        src: &wgpu::TextureView,
        sampler: &wgpu::Sampler,
        dst: &wgpu::TextureView,
        uniforms: &wgpu::Buffer,
    ) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("backdrop blur compute down level"),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(src),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(dst),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                        buffer: uniforms,
                        offset: 0,
                        size: wgpu::BufferSize::new(std::mem::size_of::<DownLevel>() as u64),
                    }),
                },
            ],
        })
    }

    /// Encodes one region-bounded compute downsample pass per mip level `0..=max_n`.
    /// Each mip executes in its own compute pass so subresource transitions are explicit on every
    /// backend (including WebGPU) without assuming cross-workgroup WGSL barriers.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn encode_down_chain(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        first_bind: &wgpu::BindGroup,
        down_binds: &[wgpu::BindGroup],
        pyramid_size: [u32; 2],
        max_n: usize,
        members: &[u32],
        records: &[super::Record],
    ) {
        for m in 0..=max_n {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("backdrop blur compute down"),
                timestamp_writes: None,
            });
            pass.set_pipeline(&self.pipeline);
            let bind = if m == 0 {
                first_bind
            } else {
                &down_binds[m - 1]
            };
            let uniform = if m == 0 { super::MIPS as usize } else { m };
            for &idx in members {
                let record = &records[idx as usize];
                if record.levels < m {
                    continue;
                }
                let (_, _, w, h) = super::plan::tile_level_scissor(
                    record.region,
                    record.origin,
                    record.tile_origin,
                    record.tile_size,
                    pyramid_size,
                    record.batched,
                    m,
                );
                let (gx, gy) = workgroup_counts(w, h);
                if gx == 0 || gy == 0 {
                    continue;
                }
                let off = ((record.slot * super::SLOTS + uniform) as u64 * super::SLOT) as u32;
                pass.set_bind_group(0, bind, &[off]);
                pass.dispatch_workgroups(gx, gy, 1);
            }
        }
    }
}

#[cfg(test)]
#[path = "compute_tests.rs"]
mod tests;
