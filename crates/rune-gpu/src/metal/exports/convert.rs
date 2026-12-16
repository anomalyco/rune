//! Thin zero-allocation type conversions between `crate::types::*` and `wgpu::*` while
//! `cfg(wgpu_backend)` coexists with `metal::exports`, plus direct `IOSurfaceRef` -> `MTLTexture`
//! import via `-[MTLDevice newTextureWithDescriptor:iosurface:plane:]`.

#![allow(unsafe_code)]

use core::ffi::c_void;

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_metal::{MTLDevice, MTLPixelFormat, MTLStorageMode, MTLTexture, MTLTextureDescriptor, MTLTextureType, MTLTextureUsage};

use crate::types;

/// Zero-copy `IOSurfaceRef` -> `MTLTexture` import via
/// `-[MTLDevice newTextureWithDescriptor:iosurface:plane:]` without `CVMetalTextureCache`.
///
/// # Safety
/// `io_surface` must be a valid non-null `IOSurfaceRef` matching `desc` and `plane`.
pub(super) unsafe fn new_texture_from_iosurface(
    device: &ProtocolObject<dyn MTLDevice>,
    io_surface: *mut c_void,
    plane: usize,
    metal_format: MTLPixelFormat,
    desc: &types::TextureDescriptor<types::Label<'_>, &[types::TextureFormat]>,
) -> Result<Retained<ProtocolObject<dyn MTLTexture>>, String> {
    if io_surface.is_null() {
        return Err("texture_from_iosurface: null IOSurfaceRef".to_owned());
    }
    if desc.dimension != types::TextureDimension::D2 {
        return Err(format!(
            "texture_from_iosurface: requires TextureDimension::D2, got {:?}",
            desc.dimension
        ));
    }
    if desc.mip_level_count != 1 {
        return Err(format!(
            "texture_from_iosurface: requires mip_level_count == 1, got {}",
            desc.mip_level_count
        ));
    }
    if desc.sample_count != 1 {
        return Err(format!(
            "texture_from_iosurface: requires sample_count == 1, got {}",
            desc.sample_count
        ));
    }
    if desc.size.width == 0 || desc.size.height == 0 || desc.size.depth_or_array_layers != 1 {
        return Err(format!(
            "texture_from_iosurface: invalid 2D single-layer extent {:?}",
            desc.size
        ));
    }
    if plane >= 3 {
        return Err(format!("texture_from_iosurface: plane index {plane} out of range (0..3)"));
    }
    if metal_format == MTLPixelFormat::Invalid {
        return Err("texture_from_iosurface: MTLPixelFormat::Invalid is not allowed".to_owned());
    }
    let wgpu_fmt = to_wgpu_texture_format(desc.format);
    let expected_mtl = super::super::format::try_pixel_format(wgpu_fmt);
    let planar_ok = matches!(
        (desc.format, plane, metal_format),
        (types::TextureFormat::NV12, 0, MTLPixelFormat::R8Unorm)
            | (types::TextureFormat::NV12, 1, MTLPixelFormat::RG8Unorm)
            | (types::TextureFormat::P010, 0, MTLPixelFormat::R16Unorm)
            | (types::TextureFormat::P010, 1, MTLPixelFormat::RG16Unorm)
    );
    let compact_ok = super::super::format::compact_format_of_mtl(metal_format).is_some()
        && desc.format == types::TextureFormat::Rgba16Float;
    if !planar_ok && !compact_ok {
        if plane != 0 {
            return Err(format!(
                "texture_from_iosurface: non-zero plane {plane} requires planar format (NV12/P010), got {:?}",
                desc.format
            ));
        }
        if expected_mtl != Some(metal_format) {
            return Err(format!(
                "texture_from_iosurface: metal_format {metal_format:?} does not match descriptor format {:?}",
                desc.format
            ));
        }
    }
    let mtl_desc = MTLTextureDescriptor::new();
    mtl_desc.setTextureType(MTLTextureType::Type2D);
    mtl_desc.setPixelFormat(metal_format);
    // SAFETY: validated non-zero width/height for a single-mip 2D IOSurface plane.
    unsafe {
        mtl_desc.setWidth(desc.size.width as usize);
        mtl_desc.setHeight(desc.size.height as usize);
        mtl_desc.setDepth(1);
        mtl_desc.setArrayLength(1);
        mtl_desc.setMipmapLevelCount(1);
    }
    let mut usage = MTLTextureUsage::Unknown;
    if desc.usage.intersects(types::TextureUsages::TEXTURE_BINDING | types::TextureUsages::STORAGE_BINDING) {
        usage |= MTLTextureUsage::ShaderRead;
    }
    if desc.usage.contains(types::TextureUsages::STORAGE_BINDING) {
        usage |= MTLTextureUsage::ShaderWrite;
    }
    if desc.usage.contains(types::TextureUsages::RENDER_ATTACHMENT) {
        usage |= MTLTextureUsage::RenderTarget;
    }
    mtl_desc.setUsage(usage);
    mtl_desc.setStorageMode(MTLStorageMode::Shared);

    // SAFETY: caller guarantees `io_surface` is a valid `IOSurfaceRef` compatible with `mtl_desc`
    // and `plane`. `-[MTLDevice newTextureWithDescriptor:iosurface:plane:]` returns an owned
    // `id<MTLTexture>` (+1 retained, `new*` Cocoa naming convention) or `nil`.
    let tex: Option<Retained<ProtocolObject<dyn MTLTexture>>> = unsafe {
        objc2::msg_send![
            device,
            newTextureWithDescriptor: &*mtl_desc,
            iosurface: io_surface,
            plane: plane
        ]
    };
    tex.ok_or_else(|| {
        format!(
            "-[MTLDevice newTextureWithDescriptor:iosurface:plane:{plane}] returned nil ({}x{}, format={metal_format:?})",
            desc.size.width, desc.size.height
        )
    })
}

pub(crate) fn from_wgpu_features(f: wgpu::Features) -> types::Features {
    types::Features {
        features_wgpu: types::FeaturesWGPU::from_bits_truncate(f.features_wgpu.bits()),
        features_webgpu: types::FeaturesWebGPU::from_bits_truncate(f.features_webgpu.bits()),
    }
}

pub(crate) fn to_wgpu_features(f: types::Features) -> wgpu::Features {
    wgpu::Features {
        features_wgpu: wgpu::FeaturesWGPU::from_bits_truncate(f.features_wgpu.bits()),
        features_webgpu: wgpu::FeaturesWebGPU::from_bits_truncate(f.features_webgpu.bits()),
    }
}

macro_rules! copy_limits {
    ($dst:ident, $src:ident) => {
        $dst.max_texture_dimension_1d = $src.max_texture_dimension_1d;
        $dst.max_texture_dimension_2d = $src.max_texture_dimension_2d;
        $dst.max_texture_dimension_3d = $src.max_texture_dimension_3d;
        $dst.max_texture_array_layers = $src.max_texture_array_layers;
        $dst.max_bind_groups = $src.max_bind_groups;
        $dst.max_bind_groups_plus_vertex_buffers = $src.max_bind_groups_plus_vertex_buffers;
        $dst.max_bindings_per_bind_group = $src.max_bindings_per_bind_group;
        $dst.max_dynamic_uniform_buffers_per_pipeline_layout = $src.max_dynamic_uniform_buffers_per_pipeline_layout;
        $dst.max_dynamic_storage_buffers_per_pipeline_layout = $src.max_dynamic_storage_buffers_per_pipeline_layout;
        $dst.max_sampled_textures_per_shader_stage = $src.max_sampled_textures_per_shader_stage;
        $dst.max_samplers_per_shader_stage = $src.max_samplers_per_shader_stage;
        $dst.max_storage_buffers_per_shader_stage = $src.max_storage_buffers_per_shader_stage;
        $dst.max_storage_textures_per_shader_stage = $src.max_storage_textures_per_shader_stage;
        $dst.max_uniform_buffers_per_shader_stage = $src.max_uniform_buffers_per_shader_stage;
        $dst.max_binding_array_elements_per_shader_stage = $src.max_binding_array_elements_per_shader_stage;
        $dst.max_binding_array_acceleration_structure_elements_per_shader_stage =
            $src.max_binding_array_acceleration_structure_elements_per_shader_stage;
        $dst.max_binding_array_sampler_elements_per_shader_stage =
            $src.max_binding_array_sampler_elements_per_shader_stage;
        $dst.max_uniform_buffer_binding_size = $src.max_uniform_buffer_binding_size;
        $dst.max_storage_buffer_binding_size = $src.max_storage_buffer_binding_size;
        $dst.max_vertex_buffers = $src.max_vertex_buffers;
        $dst.max_buffer_size = $src.max_buffer_size;
        $dst.max_vertex_attributes = $src.max_vertex_attributes;
        $dst.max_vertex_buffer_array_stride = $src.max_vertex_buffer_array_stride;
        $dst.max_inter_stage_shader_variables = $src.max_inter_stage_shader_variables;
        $dst.min_uniform_buffer_offset_alignment = $src.min_uniform_buffer_offset_alignment;
        $dst.min_storage_buffer_offset_alignment = $src.min_storage_buffer_offset_alignment;
        $dst.max_color_attachments = $src.max_color_attachments;
        $dst.max_color_attachment_bytes_per_sample = $src.max_color_attachment_bytes_per_sample;
        $dst.max_compute_workgroup_storage_size = $src.max_compute_workgroup_storage_size;
        $dst.max_compute_invocations_per_workgroup = $src.max_compute_invocations_per_workgroup;
        $dst.max_compute_workgroup_size_x = $src.max_compute_workgroup_size_x;
        $dst.max_compute_workgroup_size_y = $src.max_compute_workgroup_size_y;
        $dst.max_compute_workgroup_size_z = $src.max_compute_workgroup_size_z;
        $dst.max_compute_workgroups_per_dimension = $src.max_compute_workgroups_per_dimension;
        $dst.max_immediate_size = $src.max_immediate_size;
        $dst.max_non_sampler_bindings = $src.max_non_sampler_bindings;
        $dst.max_task_workgroup_total_count = $src.max_task_workgroup_total_count;
        $dst.max_task_workgroups_per_dimension = $src.max_task_workgroups_per_dimension;
        $dst.max_mesh_workgroup_total_count = $src.max_mesh_workgroup_total_count;
        $dst.max_mesh_workgroups_per_dimension = $src.max_mesh_workgroups_per_dimension;
        $dst.max_task_invocations_per_workgroup = $src.max_task_invocations_per_workgroup;
        $dst.max_task_invocations_per_dimension = $src.max_task_invocations_per_dimension;
        $dst.max_mesh_invocations_per_workgroup = $src.max_mesh_invocations_per_workgroup;
        $dst.max_mesh_invocations_per_dimension = $src.max_mesh_invocations_per_dimension;
        $dst.max_task_payload_size = $src.max_task_payload_size;
        $dst.max_mesh_output_vertices = $src.max_mesh_output_vertices;
        $dst.max_mesh_output_primitives = $src.max_mesh_output_primitives;
        $dst.max_mesh_output_layers = $src.max_mesh_output_layers;
        $dst.max_mesh_multiview_view_count = $src.max_mesh_multiview_view_count;
        $dst.max_blas_primitive_count = $src.max_blas_primitive_count;
        $dst.max_blas_geometry_count = $src.max_blas_geometry_count;
        $dst.max_tlas_instance_count = $src.max_tlas_instance_count;
        $dst.max_acceleration_structures_per_shader_stage = $src.max_acceleration_structures_per_shader_stage;
        $dst.max_buffers_and_acceleration_structures_per_shader_stage =
            $src.max_buffers_and_acceleration_structures_per_shader_stage;
        $dst.max_multiview_view_count = $src.max_multiview_view_count;
        $dst.max_ray_dispatch_count = $src.max_ray_dispatch_count;
        $dst.max_ray_recursion_depth = $src.max_ray_recursion_depth;
    };
}

pub(crate) fn from_wgpu_limits(l: &wgpu::Limits) -> types::Limits {
    let mut out = types::Limits::defaults();
    copy_limits!(out, l);
    out
}

pub(crate) fn to_wgpu_limits(l: &types::Limits) -> wgpu::Limits {
    let mut out = wgpu::Limits::defaults();
    copy_limits!(out, l);
    out
}

pub(crate) fn from_wgpu_adapter_info(info: wgpu::AdapterInfo) -> types::AdapterInfo {
    let device_type = match info.device_type {
        wgpu::DeviceType::IntegratedGpu => types::DeviceType::IntegratedGpu,
        wgpu::DeviceType::DiscreteGpu => types::DeviceType::DiscreteGpu,
        wgpu::DeviceType::VirtualGpu => types::DeviceType::VirtualGpu,
        wgpu::DeviceType::Cpu => types::DeviceType::Cpu,
        wgpu::DeviceType::Other => types::DeviceType::Other,
    };
    let mut out = types::AdapterInfo::new(device_type, types::Backend::Metal);
    out.name = info.name;
    out.vendor = info.vendor;
    out.device = info.device;
    out.device_pci_bus_id = info.device_pci_bus_id;
    out.driver = info.driver;
    out.driver_info = info.driver_info;
    out.subgroup_min_size = info.subgroup_min_size;
    out.subgroup_max_size = info.subgroup_max_size;
    out.transient_saves_memory = info.transient_saves_memory;
    out
}

pub(crate) fn to_wgpu_power_pref(p: types::PowerPreference) -> wgpu::PowerPreference {
    match p {
        types::PowerPreference::None => wgpu::PowerPreference::None,
        types::PowerPreference::LowPower => wgpu::PowerPreference::LowPower,
        types::PowerPreference::HighPerformance => wgpu::PowerPreference::HighPerformance,
    }
}

pub(crate) fn to_wgpu_buffer_usages(u: types::BufferUsages) -> wgpu::BufferUsages {
    wgpu::BufferUsages::from_bits_truncate(u.bits())
}

pub(crate) fn from_wgpu_buffer_usages(u: wgpu::BufferUsages) -> types::BufferUsages {
    types::BufferUsages::from_bits_truncate(u.bits())
}

pub(crate) fn to_wgpu_texture_usages(u: types::TextureUsages) -> wgpu::TextureUsages {
    wgpu::TextureUsages::from_bits_truncate(u.bits())
}

pub(crate) fn from_wgpu_texture_usages(u: wgpu::TextureUsages) -> types::TextureUsages {
    types::TextureUsages::from_bits_truncate(u.bits())
}

pub(crate) fn to_wgpu_extent(e: types::Extent3d) -> wgpu::Extent3d {
    wgpu::Extent3d { width: e.width, height: e.height, depth_or_array_layers: e.depth_or_array_layers }
}

pub(crate) fn from_wgpu_extent(e: wgpu::Extent3d) -> types::Extent3d {
    types::Extent3d { width: e.width, height: e.height, depth_or_array_layers: e.depth_or_array_layers }
}

pub(crate) fn to_wgpu_texture_dim(d: types::TextureDimension) -> wgpu::TextureDimension {
    match d {
        types::TextureDimension::D1 => wgpu::TextureDimension::D1,
        types::TextureDimension::D2 => wgpu::TextureDimension::D2,
        types::TextureDimension::D3 => wgpu::TextureDimension::D3,
    }
}

pub(crate) fn from_wgpu_texture_dim(d: wgpu::TextureDimension) -> types::TextureDimension {
    match d {
        wgpu::TextureDimension::D1 => types::TextureDimension::D1,
        wgpu::TextureDimension::D2 => types::TextureDimension::D2,
        wgpu::TextureDimension::D3 => types::TextureDimension::D3,
    }
}

macro_rules! map_texture_format {
    ($val:expr, $src:ident, $dst:ident) => {{
        use $src::{AstcBlock as Sb, AstcChannel as Sc, TextureFormat as S};
        use $dst::{AstcBlock as Db, AstcChannel as Dc, TextureFormat as D};
        match $val {
            S::R8Unorm => D::R8Unorm,
            S::R8Snorm => D::R8Snorm,
            S::R8Uint => D::R8Uint,
            S::R8Sint => D::R8Sint,
            S::R16Uint => D::R16Uint,
            S::R16Sint => D::R16Sint,
            S::R16Unorm => D::R16Unorm,
            S::R16Snorm => D::R16Snorm,
            S::R16Float => D::R16Float,
            S::Rg8Unorm => D::Rg8Unorm,
            S::Rg8Snorm => D::Rg8Snorm,
            S::Rg8Uint => D::Rg8Uint,
            S::Rg8Sint => D::Rg8Sint,
            S::R32Uint => D::R32Uint,
            S::R32Sint => D::R32Sint,
            S::R32Float => D::R32Float,
            S::Rg16Uint => D::Rg16Uint,
            S::Rg16Sint => D::Rg16Sint,
            S::Rg16Unorm => D::Rg16Unorm,
            S::Rg16Snorm => D::Rg16Snorm,
            S::Rg16Float => D::Rg16Float,
            S::Rgba8Unorm => D::Rgba8Unorm,
            S::Rgba8UnormSrgb => D::Rgba8UnormSrgb,
            S::Rgba8Snorm => D::Rgba8Snorm,
            S::Rgba8Uint => D::Rgba8Uint,
            S::Rgba8Sint => D::Rgba8Sint,
            S::Bgra8Unorm => D::Bgra8Unorm,
            S::Bgra8UnormSrgb => D::Bgra8UnormSrgb,
            S::Rgb9e5Ufloat => D::Rgb9e5Ufloat,
            S::Rgb10a2Uint => D::Rgb10a2Uint,
            S::Rgb10a2Unorm => D::Rgb10a2Unorm,
            S::Rg11b10Ufloat => D::Rg11b10Ufloat,
            S::R64Uint => D::R64Uint,
            S::Rg32Uint => D::Rg32Uint,
            S::Rg32Sint => D::Rg32Sint,
            S::Rg32Float => D::Rg32Float,
            S::Rgba16Uint => D::Rgba16Uint,
            S::Rgba16Sint => D::Rgba16Sint,
            S::Rgba16Unorm => D::Rgba16Unorm,
            S::Rgba16Snorm => D::Rgba16Snorm,
            S::Rgba16Float => D::Rgba16Float,
            S::Rgba32Uint => D::Rgba32Uint,
            S::Rgba32Sint => D::Rgba32Sint,
            S::Rgba32Float => D::Rgba32Float,
            S::Stencil8 => D::Stencil8,
            S::Depth16Unorm => D::Depth16Unorm,
            S::Depth24Plus => D::Depth24Plus,
            S::Depth24PlusStencil8 => D::Depth24PlusStencil8,
            S::Depth32Float => D::Depth32Float,
            S::Depth32FloatStencil8 => D::Depth32FloatStencil8,
            S::NV12 => D::NV12,
            S::P010 => D::P010,
            S::Bc1RgbaUnorm => D::Bc1RgbaUnorm,
            S::Bc1RgbaUnormSrgb => D::Bc1RgbaUnormSrgb,
            S::Bc2RgbaUnorm => D::Bc2RgbaUnorm,
            S::Bc2RgbaUnormSrgb => D::Bc2RgbaUnormSrgb,
            S::Bc3RgbaUnorm => D::Bc3RgbaUnorm,
            S::Bc3RgbaUnormSrgb => D::Bc3RgbaUnormSrgb,
            S::Bc4RUnorm => D::Bc4RUnorm,
            S::Bc4RSnorm => D::Bc4RSnorm,
            S::Bc5RgUnorm => D::Bc5RgUnorm,
            S::Bc5RgSnorm => D::Bc5RgSnorm,
            S::Bc6hRgbUfloat => D::Bc6hRgbUfloat,
            S::Bc6hRgbFloat => D::Bc6hRgbFloat,
            S::Bc7RgbaUnorm => D::Bc7RgbaUnorm,
            S::Bc7RgbaUnormSrgb => D::Bc7RgbaUnormSrgb,
            S::Etc2Rgb8Unorm => D::Etc2Rgb8Unorm,
            S::Etc2Rgb8UnormSrgb => D::Etc2Rgb8UnormSrgb,
            S::Etc2Rgb8A1Unorm => D::Etc2Rgb8A1Unorm,
            S::Etc2Rgb8A1UnormSrgb => D::Etc2Rgb8A1UnormSrgb,
            S::Etc2Rgba8Unorm => D::Etc2Rgba8Unorm,
            S::Etc2Rgba8UnormSrgb => D::Etc2Rgba8UnormSrgb,
            S::EacR11Unorm => D::EacR11Unorm,
            S::EacR11Snorm => D::EacR11Snorm,
            S::EacRg11Unorm => D::EacRg11Unorm,
            S::EacRg11Snorm => D::EacRg11Snorm,
            S::Astc { block, channel } => D::Astc {
                block: match block {
                    Sb::B4x4 => Db::B4x4,
                    Sb::B5x4 => Db::B5x4,
                    Sb::B5x5 => Db::B5x5,
                    Sb::B6x5 => Db::B6x5,
                    Sb::B6x6 => Db::B6x6,
                    Sb::B8x5 => Db::B8x5,
                    Sb::B8x6 => Db::B8x6,
                    Sb::B8x8 => Db::B8x8,
                    Sb::B10x5 => Db::B10x5,
                    Sb::B10x6 => Db::B10x6,
                    Sb::B10x8 => Db::B10x8,
                    Sb::B10x10 => Db::B10x10,
                    Sb::B12x10 => Db::B12x10,
                    Sb::B12x12 => Db::B12x12,
                },
                channel: match channel {
                    Sc::Unorm => Dc::Unorm,
                    Sc::UnormSrgb => Dc::UnormSrgb,
                    Sc::Hdr => Dc::Hdr,
                },
            },
        }
    }};
}

pub(crate) fn to_wgpu_texture_format(f: types::TextureFormat) -> wgpu::TextureFormat {
    map_texture_format!(f, types, wgpu)
}

pub(crate) fn from_wgpu_texture_format(f: wgpu::TextureFormat) -> types::TextureFormat {
    map_texture_format!(f, wgpu, types)
}

pub(crate) fn to_wgpu_index_format(f: types::IndexFormat) -> wgpu::IndexFormat {
    match f {
        types::IndexFormat::Uint16 => wgpu::IndexFormat::Uint16,
        types::IndexFormat::Uint32 => wgpu::IndexFormat::Uint32,
    }
}

pub(crate) fn to_wgpu_poll_type(p: types::PollType) -> wgpu::wgt::PollType<u64> {
    match p {
        types::PollType::Poll => wgpu::wgt::PollType::Poll,
        types::PollType::Wait { submission_index, timeout } => wgpu::wgt::PollType::Wait {
            submission_index: submission_index.map(|s| s.index),
            timeout,
        },
    }
}

pub(crate) fn from_wgpu_poll_status(s: wgpu::PollStatus) -> types::PollStatus {
    match s {
        wgpu::PollStatus::QueueEmpty => types::PollStatus::QueueEmpty,
        wgpu::PollStatus::WaitSucceeded => types::PollStatus::WaitSucceeded,
        wgpu::PollStatus::Poll => types::PollStatus::Poll,
    }
}

pub(crate) fn from_wgpu_poll_error(e: wgpu::PollError) -> types::PollError {
    match e {
        wgpu::PollError::Timeout => types::PollError::Timeout,
        wgpu::PollError::WrongSubmissionIndex(a, b) => types::PollError::WrongSubmissionIndex(a, b),
    }
}

pub(crate) fn to_wgpu_sampler_desc<'a>(
    d: &types::SamplerDescriptor<types::Label<'a>>,
) -> wgpu::SamplerDescriptor<'a> {
    let addr = |m: types::AddressMode| match m {
        types::AddressMode::ClampToEdge => wgpu::AddressMode::ClampToEdge,
        types::AddressMode::Repeat => wgpu::AddressMode::Repeat,
        types::AddressMode::MirrorRepeat => wgpu::AddressMode::MirrorRepeat,
        types::AddressMode::ClampToBorder => wgpu::AddressMode::ClampToBorder,
    };
    let filt = |m: types::FilterMode| match m {
        types::FilterMode::Nearest => wgpu::FilterMode::Nearest,
        types::FilterMode::Linear => wgpu::FilterMode::Linear,
    };
    let mip = |m: types::MipmapFilterMode| match m {
        types::MipmapFilterMode::Nearest => wgpu::MipmapFilterMode::Nearest,
        types::MipmapFilterMode::Linear => wgpu::MipmapFilterMode::Linear,
    };
    let cmp = |c: types::CompareFunction| match c {
        types::CompareFunction::Never => wgpu::CompareFunction::Never,
        types::CompareFunction::Less => wgpu::CompareFunction::Less,
        types::CompareFunction::Equal => wgpu::CompareFunction::Equal,
        types::CompareFunction::LessEqual => wgpu::CompareFunction::LessEqual,
        types::CompareFunction::Greater => wgpu::CompareFunction::Greater,
        types::CompareFunction::NotEqual => wgpu::CompareFunction::NotEqual,
        types::CompareFunction::GreaterEqual => wgpu::CompareFunction::GreaterEqual,
        types::CompareFunction::Always => wgpu::CompareFunction::Always,
    };
    let border = |b: types::SamplerBorderColor| match b {
        types::SamplerBorderColor::TransparentBlack => wgpu::SamplerBorderColor::TransparentBlack,
        types::SamplerBorderColor::OpaqueBlack => wgpu::SamplerBorderColor::OpaqueBlack,
        types::SamplerBorderColor::OpaqueWhite => wgpu::SamplerBorderColor::OpaqueWhite,
        types::SamplerBorderColor::Zero => wgpu::SamplerBorderColor::Zero,
    };
    wgpu::SamplerDescriptor {
        label: d.label,
        address_mode_u: addr(d.address_mode_u),
        address_mode_v: addr(d.address_mode_v),
        address_mode_w: addr(d.address_mode_w),
        mag_filter: filt(d.mag_filter),
        min_filter: filt(d.min_filter),
        mipmap_filter: mip(d.mipmap_filter),
        lod_min_clamp: d.lod_min_clamp,
        lod_max_clamp: d.lod_max_clamp,
        compare: d.compare.map(cmp),
        anisotropy_clamp: d.anisotropy_clamp,
        border_color: d.border_color.map(border),
    }
}

pub(crate) fn from_wgpu_surface_caps(c: wgpu::SurfaceCapabilities) -> types::SurfaceCapabilities {
    let present = |m: wgpu::PresentMode| match m {
        wgpu::PresentMode::AutoVsync => types::PresentMode::AutoVsync,
        wgpu::PresentMode::AutoNoVsync => types::PresentMode::AutoNoVsync,
        wgpu::PresentMode::Fifo => types::PresentMode::Fifo,
        wgpu::PresentMode::FifoRelaxed => types::PresentMode::FifoRelaxed,
        wgpu::PresentMode::Immediate => types::PresentMode::Immediate,
        wgpu::PresentMode::Mailbox => types::PresentMode::Mailbox,
    };
    let alpha = |a: wgpu::CompositeAlphaMode| match a {
        wgpu::CompositeAlphaMode::Auto => types::CompositeAlphaMode::Auto,
        wgpu::CompositeAlphaMode::Opaque => types::CompositeAlphaMode::Opaque,
        wgpu::CompositeAlphaMode::PreMultiplied => types::CompositeAlphaMode::PreMultiplied,
        wgpu::CompositeAlphaMode::PostMultiplied => types::CompositeAlphaMode::PostMultiplied,
        wgpu::CompositeAlphaMode::Inherit => types::CompositeAlphaMode::Inherit,
    };
    types::SurfaceCapabilities {
        formats: c.formats.into_iter().map(from_wgpu_texture_format).collect(),
        format_capabilities: c
            .format_capabilities
            .into_iter()
            .map(|fc| types::SurfaceFormatCapabilities {
                format: from_wgpu_texture_format(fc.format),
                color_spaces: types::SurfaceColorSpaces::from_bits_truncate(fc.color_spaces.bits()),
            })
            .collect(),
        present_modes: c.present_modes.into_iter().map(present).collect(),
        alpha_modes: c.alpha_modes.into_iter().map(alpha).collect(),
        usages: from_wgpu_texture_usages(c.usages),
    }
}

pub(crate) fn from_wgpu_hdr_info(h: wgpu::DisplayHdrInfo) -> types::DisplayHdrInfo {
    types::DisplayHdrInfo {
        luminance: h.luminance.map(|l| types::DisplayLuminance {
            max_nits: l.max_nits,
            max_full_frame_nits: l.max_full_frame_nits,
            min_nits: l.min_nits,
            sdr_white_nits: l.sdr_white_nits,
        }),
        headroom: h.headroom.map(|r| types::DisplayHeadroom {
            current: r.current,
            potential: r.potential,
            reference: r.reference,
        }),
        chromaticity: h.chromaticity.map(|c| types::DisplayChromaticity {
            red: c.red,
            green: c.green,
            blue: c.blue,
            white: c.white,
        }),
        coarse: h.coarse.map(|c| types::DisplayCoarseRange {
            high_dynamic_range: c.high_dynamic_range,
            gamut: c.gamut.map(|g| match g {
                wgpu::DisplayGamut::Srgb => types::DisplayGamut::Srgb,
                wgpu::DisplayGamut::DisplayP3 => types::DisplayGamut::DisplayP3,
                wgpu::DisplayGamut::Rec2020 => types::DisplayGamut::Rec2020,
                _ => types::DisplayGamut::Srgb,
            }),
        }),
        bits_per_color: h.bits_per_color,
    }
}
pub(crate) fn to_wgpu_origin(o: types::Origin3d) -> wgpu::Origin3d {
    wgpu::Origin3d { x: o.x, y: o.y, z: o.z }
}

pub(crate) fn to_wgpu_aspect(a: types::TextureAspect) -> wgpu::TextureAspect {
    match a {
        types::TextureAspect::All => wgpu::TextureAspect::All,
        types::TextureAspect::StencilOnly => wgpu::TextureAspect::StencilOnly,
        types::TextureAspect::DepthOnly => wgpu::TextureAspect::DepthOnly,
        types::TextureAspect::Plane0 => wgpu::TextureAspect::Plane0,
        types::TextureAspect::Plane1 => wgpu::TextureAspect::Plane1,
        types::TextureAspect::Plane2 => wgpu::TextureAspect::Plane2,
    }
}

pub(crate) fn to_wgpu_texel_layout(l: types::TexelCopyBufferLayout) -> wgpu::TexelCopyBufferLayout {
    wgpu::TexelCopyBufferLayout {
        offset: l.offset,
        bytes_per_row: l.bytes_per_row,
        rows_per_image: l.rows_per_image,
    }
}

pub(crate) fn to_wgpu_color(c: types::Color) -> wgpu::Color {
    wgpu::Color { r: c.r, g: c.g, b: c.b, a: c.a }
}

pub(crate) fn to_wgpu_store_op(s: types::StoreOp) -> wgpu::StoreOp {
    match s {
        types::StoreOp::Store => wgpu::StoreOp::Store,
        types::StoreOp::Discard => wgpu::StoreOp::Discard,
    }
}

pub(crate) fn to_wgpu_load_op<T, U>(op: types::LoadOp<T>, f: impl FnOnce(T) -> U) -> wgpu::LoadOp<U> {
    match op {
        types::LoadOp::Clear(v) => wgpu::LoadOp::Clear(f(v)),
        types::LoadOp::Load => wgpu::LoadOp::Load,
        types::LoadOp::DontCare(_) => {
            // SAFETY: caller already constructed `types::LoadOpDontCare`.
            wgpu::LoadOp::DontCare(unsafe { wgpu::LoadOpDontCare::enabled() })
        }
    }
}

pub(crate) fn to_wgpu_subresource_range(r: &types::ImageSubresourceRange) -> wgpu::ImageSubresourceRange {
    wgpu::ImageSubresourceRange {
        aspect: to_wgpu_aspect(r.aspect),
        base_mip_level: r.base_mip_level,
        mip_level_count: r.mip_level_count,
        base_array_layer: r.base_array_layer,
        array_layer_count: r.array_layer_count,
    }
}

pub(crate) fn to_wgpu_surface_config(c: &types::SurfaceConfiguration) -> wgpu::SurfaceConfiguration {
    let present_mode = match c.present_mode {
        types::PresentMode::AutoVsync => wgpu::PresentMode::AutoVsync,
        types::PresentMode::AutoNoVsync => wgpu::PresentMode::AutoNoVsync,
        types::PresentMode::Fifo => wgpu::PresentMode::Fifo,
        types::PresentMode::FifoRelaxed => wgpu::PresentMode::FifoRelaxed,
        types::PresentMode::Immediate => wgpu::PresentMode::Immediate,
        types::PresentMode::Mailbox => wgpu::PresentMode::Mailbox,
    };
    let alpha_mode = match c.alpha_mode {
        types::CompositeAlphaMode::Auto => wgpu::CompositeAlphaMode::Auto,
        types::CompositeAlphaMode::Opaque => wgpu::CompositeAlphaMode::Opaque,
        types::CompositeAlphaMode::PreMultiplied => wgpu::CompositeAlphaMode::PreMultiplied,
        types::CompositeAlphaMode::PostMultiplied => wgpu::CompositeAlphaMode::PostMultiplied,
        types::CompositeAlphaMode::Inherit => wgpu::CompositeAlphaMode::Inherit,
    };
    let color_space = match c.color_space {
        types::SurfaceColorSpace::Auto => wgpu::SurfaceColorSpace::Auto,
        types::SurfaceColorSpace::Srgb => wgpu::SurfaceColorSpace::Srgb,
        types::SurfaceColorSpace::ExtendedSrgbLinear => wgpu::SurfaceColorSpace::ExtendedSrgbLinear,
        types::SurfaceColorSpace::DisplayP3 => wgpu::SurfaceColorSpace::DisplayP3,
        types::SurfaceColorSpace::Bt2100Pq => wgpu::SurfaceColorSpace::Bt2100Pq,
        types::SurfaceColorSpace::Bt2100Hlg => wgpu::SurfaceColorSpace::Bt2100Hlg,
        types::SurfaceColorSpace::ExtendedSrgb => wgpu::SurfaceColorSpace::ExtendedSrgb,
        types::SurfaceColorSpace::ExtendedDisplayP3 => wgpu::SurfaceColorSpace::ExtendedDisplayP3,
    };
    wgpu::SurfaceConfiguration {
        usage: to_wgpu_texture_usages(c.usage),
        format: to_wgpu_texture_format(c.format),
        color_space,
        width: c.width,
        height: c.height,
        present_mode,
        desired_maximum_frame_latency: c.desired_maximum_frame_latency,
        alpha_mode,
        view_formats: c.view_formats.iter().copied().map(to_wgpu_texture_format).collect(),
    }
}

pub(crate) fn to_wgpu_bgl_entry(e: &types::BindGroupLayoutEntry) -> wgpu::BindGroupLayoutEntry {
    let visibility = wgpu::ShaderStages::from_bits_truncate(e.visibility.bits());
    let ty = match e.ty {
        types::BindingType::Buffer { ty, has_dynamic_offset, min_binding_size } => {
            wgpu::BindingType::Buffer {
                ty: match ty {
                    types::BufferBindingType::Uniform => wgpu::BufferBindingType::Uniform,
                    types::BufferBindingType::Storage { read_only } => {
                        wgpu::BufferBindingType::Storage { read_only }
                    }
                },
                has_dynamic_offset,
                min_binding_size,
            }
        }
        types::BindingType::Sampler(s) => wgpu::BindingType::Sampler(match s {
            types::SamplerBindingType::Filtering => wgpu::SamplerBindingType::Filtering,
            types::SamplerBindingType::NonFiltering => wgpu::SamplerBindingType::NonFiltering,
            types::SamplerBindingType::Comparison => wgpu::SamplerBindingType::Comparison,
        }),
        types::BindingType::Texture { sample_type, view_dimension, multisampled } => {
            wgpu::BindingType::Texture {
                sample_type: match sample_type {
                    types::TextureSampleType::Float { filterable } => {
                        wgpu::TextureSampleType::Float { filterable }
                    }
                    types::TextureSampleType::Depth => wgpu::TextureSampleType::Depth,
                    types::TextureSampleType::Sint => wgpu::TextureSampleType::Sint,
                    types::TextureSampleType::Uint => wgpu::TextureSampleType::Uint,
                },
                view_dimension: match view_dimension {
                    types::TextureViewDimension::D1 => wgpu::TextureViewDimension::D1,
                    types::TextureViewDimension::D2 => wgpu::TextureViewDimension::D2,
                    types::TextureViewDimension::D2Array => wgpu::TextureViewDimension::D2Array,
                    types::TextureViewDimension::Cube => wgpu::TextureViewDimension::Cube,
                    types::TextureViewDimension::CubeArray => wgpu::TextureViewDimension::CubeArray,
                    types::TextureViewDimension::D3 => wgpu::TextureViewDimension::D3,
                },
                multisampled,
            }
        }
        types::BindingType::StorageTexture { access, format, view_dimension } => {
            wgpu::BindingType::StorageTexture {
                access: match access {
                    types::StorageTextureAccess::WriteOnly => wgpu::StorageTextureAccess::WriteOnly,
                    types::StorageTextureAccess::ReadOnly => wgpu::StorageTextureAccess::ReadOnly,
                    types::StorageTextureAccess::ReadWrite => wgpu::StorageTextureAccess::ReadWrite,
                    types::StorageTextureAccess::Atomic => wgpu::StorageTextureAccess::Atomic,
                },
                format: to_wgpu_texture_format(format),
                view_dimension: match view_dimension {
                    types::TextureViewDimension::D1 => wgpu::TextureViewDimension::D1,
                    types::TextureViewDimension::D2 => wgpu::TextureViewDimension::D2,
                    types::TextureViewDimension::D2Array => wgpu::TextureViewDimension::D2Array,
                    types::TextureViewDimension::Cube => wgpu::TextureViewDimension::Cube,
                    types::TextureViewDimension::CubeArray => wgpu::TextureViewDimension::CubeArray,
                    types::TextureViewDimension::D3 => wgpu::TextureViewDimension::D3,
                },
            }
        }
        types::BindingType::ExternalTexture => wgpu::BindingType::ExternalTexture,
        types::BindingType::AccelerationStructure { vertex_return } => {
            wgpu::BindingType::AccelerationStructure { vertex_return }
        }
    };
    wgpu::BindGroupLayoutEntry { binding: e.binding, visibility, ty, count: e.count }
}