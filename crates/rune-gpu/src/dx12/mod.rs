//! Direct static Windows DX12 backend (`windows 0.62`, zero `wgpu` vtables).
//!
//! Concrete `Dx12*` handles expose Rune's GPU API directly over D3D12/DXGI with:
//! - System32-only DLL loading (`d3d12.dll`, `dxgi.dll`, lazy `dcomp.dll`, lazy `d3dcompiler_47.dll`)
//! - Zero-device DXGI adapter enumeration (no sleeping dGPU / WARP wake during enumeration)
//! - Persistently mapped committed `UPLOAD` / `READBACK` buffers and 2 MiB upload slabs
//! - Legacy-Intel-safe 4 MiB TLSF placed `DEFAULT` heaps
//! - Exact D3D12 Root Signature ABI matching Rune's precompiled `.dxbc` shaders
//! - Explicit state machines for swapchain, DirectComposition, command encoding, allocator
//!   trimming, and buffer readback mapping

#![allow(unsafe_code)]

pub(crate) mod blob;
pub mod command;
pub mod dcomp;
pub mod descriptor_heap;
pub mod device;
mod dxc;
pub mod exports;
pub mod pipeline;
pub mod readback;
pub mod shader;
pub mod swapchain;
pub mod sync;
pub mod upload;

pub use crate::types;

pub use command::{
    AllocatorPeak, AllocatorTrimEffect, AllocatorTrimEvent, AllocatorTrimState, Dx12CommandBuffer,
    Dx12CommandEncoder, Dx12ComputePass, Dx12ComputePassDescriptor, Dx12QuerySet, Dx12RenderPass,
    Dx12RenderPassColorAttachment, Dx12RenderPassDepthStencilAttachment, Dx12RenderPassDescriptor,
    EncodingEffect, EncodingEvent, EncodingState, ListState, SubmissionStats,
};
pub use dcomp::{DCompBound, DCompEffect, DCompEvent, DCompState};
pub use descriptor_heap::{
    CpuHandle, DescriptorHeapStats, DescriptorHeaps, DualHandle, GeneralHeap, RetiredHeaps,
    SamplerDescKey, SamplerHeap, SamplerIndexBuffer, SamplerIndexCache, StageVec,
};
pub use device::{
    CommandSignatures, D3d12Lib, DeviceKey, Dx12Adapter, Dx12Device, Dx12Instance,
    supports_d3d12_placed_suballocation,
};
pub use pipeline::{
    BindGroupRootInfo, Dx12BindGroup, Dx12BindGroupDescriptor, Dx12BindGroupEntry,
    Dx12BindGroupLayout, Dx12BindingResource, Dx12BufferBinding, Dx12ComputePipeline,
    Dx12ComputePipelineDescriptor, Dx12PipelineCache, Dx12PipelineLayout,
    Dx12PipelineLayoutDescriptor, PipelineCacheIdentity,
    Dx12RenderPipeline, Dx12RenderPipelineDescriptor, Dx12VertexState, Dx12FragmentState,
};
pub use readback::{
    BufferMapEffect, BufferMapEvent, BufferMapState, Dx12BufferView, Dx12BufferViewMut,
    Dx12MappedRange, Dx12MappedRangeMut,
};
pub use shader::{
    Dx12ShaderBinary, Dx12ShaderModule, Dx12WgslCompilerHooks, RootSignatureBindings, ShaderError,
    ShaderStageKind, register_wgsl_compiler,
};
pub use swapchain::{
    Dx12Surface, Dx12SurfaceTexture, SurfaceError, SwapchainEffect, SwapchainEvent, SwapchainState,
    ensure_factory_has_adapter_luid, map_surface_color_space, swapchain_flags,
};
pub use sync::{DrainTracker, Dx12Fence, Dx12Queue, Dx12SyncState, RemovalFence};
pub use upload::{
    Dx12Buffer, Dx12MemoryAllocator, Dx12Sampler, Dx12Texture, Dx12TextureView, MemoryStats,
    UploadRef, UploadRing, UploadRingStats, UploadSlice,
};

use std::fmt;
use std::mem::{self, ManuallyDrop};

use crate::win_com::{
    D3D_PRIMITIVE_TOPOLOGY, D3D_PRIMITIVE_TOPOLOGY_LINELIST, D3D_PRIMITIVE_TOPOLOGY_LINESTRIP,
    D3D_PRIMITIVE_TOPOLOGY_POINTLIST, D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST,
    D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP, DxWrapper, HResult, hr_message, wide_nul,
};
use crate::win_com::d3d12::*;
use crate::win_com::dxgi::*;

/// Errors returned by direct DX12 operations.
#[derive(Clone, Debug)]
pub enum Dx12Error {
    /// Required Windows system DLL or export could not be loaded from System32.
    MissingLibrary(&'static str),
    /// The GPU device was lost or removed (`DXGI_ERROR_DEVICE_REMOVED` / `DEVICE_HUNG` /
    /// `DEVICE_RESET` / `DRIVER_INTERNAL_ERROR`).
    DeviceLost(String),
    /// GPU or host memory allocation failed (`E_OUTOFMEMORY`).
    OutOfMemory(String),
    /// Invalid descriptor, size, or usage parameter.
    InvalidArgument(String),
    /// Adapter reports a D3D12 Resource Binding Tier below Tier 2 (or failed capability query);
    /// Rune's DX12 root signatures require Tier 2 or higher.
    UnsupportedResourceBindingTier { adapter: String, tier: i32 },
    /// Underlying Win32 / D3D12 / DXGI HRESULT failure.
    HResult { context: &'static str, message: String },
}

/// Returns whether `code` is a DXGI device-loss HRESULT (`DXGI_ERROR_DEVICE_REMOVED`,
/// `DXGI_ERROR_DEVICE_HUNG`, `DXGI_ERROR_DEVICE_RESET`, or `DXGI_ERROR_DRIVER_INTERNAL_ERROR`).
#[inline]
#[must_use]
pub const fn is_dxgi_device_lost_hresult(code: u32) -> bool {
    matches!(code, 0x887A_0005 | 0x887A_0006 | 0x887A_0007 | 0x887A_0020)
}

impl Dx12Error {
    #[cold]
    #[inline(never)]
    pub fn from_win(context: &'static str, err: &HResult) -> Self {
        let code = err.0 as u32;
        let msg = hr_message(*err);
        if is_dxgi_device_lost_hresult(code) {
            Self::DeviceLost(format!("{context}: {msg}"))
        } else if code == 0x8007_000E {
            Self::OutOfMemory(format!("{context}: {msg}"))
        } else {
            Self::HResult {
                context,
                message: msg,
            }
        }
    }

    pub fn is_device_lost(&self) -> bool {
        matches!(self, Self::DeviceLost(_))
    }
}

impl fmt::Display for Dx12Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingLibrary(s) => write!(f, "DX12 missing system library: {s}"),
            Self::DeviceLost(s) => write!(f, "DX12 device lost: {s}"),
            Self::OutOfMemory(s) => write!(f, "DX12 out of memory: {s}"),
            Self::InvalidArgument(s) => write!(f, "DX12 invalid argument: {s}"),
            Self::UnsupportedResourceBindingTier { adapter, tier } => write!(
                f,
                "DX12 adapter {adapter:?} reports Resource Binding Tier {tier}; Tier 2 or higher is required"
            ),
            Self::HResult { context, message } => write!(f, "DX12 {context}: {message}"),
        }
    }
}

impl std::error::Error for Dx12Error {}

/// Borrows a live COM interface pointer without incrementing its reference count for passing into
/// a short-lived Win32 descriptor struct. The returned `ManuallyDrop` must never be dropped.
///
/// # Safety
/// `src` must outlive any use of the returned `ManuallyDrop<Option<I>>`.
#[inline]
pub(crate) unsafe fn borrow_interface_temporarily<I: DxWrapper>(
    src: &I,
) -> ManuallyDrop<Option<I>> {
    // SAFETY: `I` is a transparent non-null COM pointer with niche layout matching `Option<I>`.
    unsafe { mem::transmute_copy(src) }
}

/// Borrows a live [`ID3D12GraphicsCommandList`] as its base [`ID3D12CommandList`] without calling
/// `QueryInterface`, `AddRef`, or `Release`, for synchronous `ExecuteCommandLists` submission. The
/// returned `ManuallyDrop` must never be dropped.
///
/// # Safety
/// `src` must outlive any use of the returned `ManuallyDrop<Option<ID3D12CommandList>>`.
#[inline]
pub(crate) unsafe fn borrow_command_list_temporarily(
    src: &ID3D12GraphicsCommandList,
) -> ManuallyDrop<Option<ID3D12CommandList>> {
    const {
        assert!(
            mem::size_of::<ID3D12GraphicsCommandList>()
                == mem::size_of::<ManuallyDrop<Option<ID3D12CommandList>>>()
        );
        assert!(
            mem::align_of::<ID3D12GraphicsCommandList>()
                == mem::align_of::<ManuallyDrop<Option<ID3D12CommandList>>>()
        );
    }
    // SAFETY: Both `ID3D12GraphicsCommandList` and `ID3D12CommandList` are `#[repr(transparent)]`
    // over `ComPtr` (`NonNull<*const Vtbl>`). `ID3D12GraphicsCommandListVtbl` is `#[repr(C)]` with
    // `base: ID3D12CommandListVtbl` at offset 0 (single-inheritance COM prefix), `Option` uses the
    // null-pointer niche, and `ManuallyDrop` suppresses `Release`.
    unsafe { mem::transmute_copy(src) }
}

/// Assigns an optional UTF-16 debug name to any `ID3D12Object`.
pub(crate) fn set_debug_name<T: DxWrapper>(obj: &T, label: types::Label<'_>) {
    let Some(name) = label else {
        return;
    };
    if name.is_empty() {
        return;
    }
    if let Ok(d3d_obj) = obj.cast::<ID3D12Object>() {
        let wide = wide_nul(name);
        // SAFETY: `d3d_obj` is a live `ID3D12Object` and `wide` is NUL-terminated UTF-16.
        unsafe { d3d_obj.SetName(wide.as_ptr()) }.ok();
    }
}

/// Maps a `TextureFormat` to its exact `DXGI_FORMAT`.
pub fn map_texture_format(format: types::TextureFormat) -> DXGI_FORMAT {
    use types::TextureFormat as Tf;
    match format {
        Tf::R8Unorm => DXGI_FORMAT_R8_UNORM,
        Tf::R8Snorm => DXGI_FORMAT_R8_SNORM,
        Tf::R8Uint => DXGI_FORMAT_R8_UINT,
        Tf::R8Sint => DXGI_FORMAT_R8_SINT,
        Tf::R16Uint => DXGI_FORMAT_R16_UINT,
        Tf::R16Sint => DXGI_FORMAT_R16_SINT,
        Tf::R16Unorm => DXGI_FORMAT_R16_UNORM,
        Tf::R16Snorm => DXGI_FORMAT_R16_SNORM,
        Tf::R16Float => DXGI_FORMAT_R16_FLOAT,
        Tf::Rg8Unorm => DXGI_FORMAT_R8G8_UNORM,
        Tf::Rg8Snorm => DXGI_FORMAT_R8G8_SNORM,
        Tf::Rg8Uint => DXGI_FORMAT_R8G8_UINT,
        Tf::Rg8Sint => DXGI_FORMAT_R8G8_SINT,
        Tf::R32Uint => DXGI_FORMAT_R32_UINT,
        Tf::R32Sint => DXGI_FORMAT_R32_SINT,
        Tf::R32Float => DXGI_FORMAT_R32_FLOAT,
        Tf::Rg16Uint => DXGI_FORMAT_R16G16_UINT,
        Tf::Rg16Sint => DXGI_FORMAT_R16G16_SINT,
        Tf::Rg16Unorm => DXGI_FORMAT_R16G16_UNORM,
        Tf::Rg16Snorm => DXGI_FORMAT_R16G16_SNORM,
        Tf::Rg16Float => DXGI_FORMAT_R16G16_FLOAT,
        Tf::Rgba8Unorm => DXGI_FORMAT_R8G8B8A8_UNORM,
        Tf::Rgba8UnormSrgb => DXGI_FORMAT_R8G8B8A8_UNORM_SRGB,
        Tf::Rgba8Snorm => DXGI_FORMAT_R8G8B8A8_SNORM,
        Tf::Rgba8Uint => DXGI_FORMAT_R8G8B8A8_UINT,
        Tf::Rgba8Sint => DXGI_FORMAT_R8G8B8A8_SINT,
        Tf::Bgra8Unorm => DXGI_FORMAT_B8G8R8A8_UNORM,
        Tf::Bgra8UnormSrgb => DXGI_FORMAT_B8G8R8A8_UNORM_SRGB,
        Tf::Rgb9e5Ufloat => DXGI_FORMAT_R9G9B9E5_SHAREDEXP,
        Tf::Rgb10a2Uint => DXGI_FORMAT_R10G10B10A2_UINT,
        Tf::Rgb10a2Unorm => DXGI_FORMAT_R10G10B10A2_UNORM,
        Tf::Rg11b10Ufloat => DXGI_FORMAT_R11G11B10_FLOAT,
        Tf::R64Uint => DXGI_FORMAT_R32G32_UINT,
        Tf::Rg32Uint => DXGI_FORMAT_R32G32_UINT,
        Tf::Rg32Sint => DXGI_FORMAT_R32G32_SINT,
        Tf::Rg32Float => DXGI_FORMAT_R32G32_FLOAT,
        Tf::Rgba16Uint => DXGI_FORMAT_R16G16B16A16_UINT,
        Tf::Rgba16Sint => DXGI_FORMAT_R16G16B16A16_SINT,
        Tf::Rgba16Unorm => DXGI_FORMAT_R16G16B16A16_UNORM,
        Tf::Rgba16Snorm => DXGI_FORMAT_R16G16B16A16_SNORM,
        Tf::Rgba16Float => DXGI_FORMAT_R16G16B16A16_FLOAT,
        Tf::Rgba32Uint => DXGI_FORMAT_R32G32B32A32_UINT,
        Tf::Rgba32Sint => DXGI_FORMAT_R32G32B32A32_SINT,
        Tf::Rgba32Float => DXGI_FORMAT_R32G32B32A32_FLOAT,
        Tf::Stencil8 => DXGI_FORMAT_D24_UNORM_S8_UINT,
        Tf::Depth16Unorm => DXGI_FORMAT_D16_UNORM,
        Tf::Depth24Plus => DXGI_FORMAT_D32_FLOAT,
        Tf::Depth24PlusStencil8 => DXGI_FORMAT_D24_UNORM_S8_UINT,
        Tf::Depth32Float => DXGI_FORMAT_D32_FLOAT,
        Tf::Depth32FloatStencil8 => DXGI_FORMAT_D32_FLOAT_S8X24_UINT,
        Tf::NV12 => DXGI_FORMAT_NV12,
        Tf::P010 => DXGI_FORMAT_P010,
        Tf::AYUV => DXGI_FORMAT_AYUV,
        Tf::Y410 => DXGI_FORMAT_Y410,
        Tf::Bc1RgbaUnorm => DXGI_FORMAT_BC1_UNORM,
        Tf::Bc1RgbaUnormSrgb => DXGI_FORMAT_BC1_UNORM_SRGB,
        Tf::Bc2RgbaUnorm => DXGI_FORMAT_BC2_UNORM,
        Tf::Bc2RgbaUnormSrgb => DXGI_FORMAT_BC2_UNORM_SRGB,
        Tf::Bc3RgbaUnorm => DXGI_FORMAT_BC3_UNORM,
        Tf::Bc3RgbaUnormSrgb => DXGI_FORMAT_BC3_UNORM_SRGB,
        Tf::Bc4RUnorm => DXGI_FORMAT_BC4_UNORM,
        Tf::Bc4RSnorm => DXGI_FORMAT_BC4_SNORM,
        Tf::Bc5RgUnorm => DXGI_FORMAT_BC5_UNORM,
        Tf::Bc5RgSnorm => DXGI_FORMAT_BC5_SNORM,
        Tf::Bc6hRgbUfloat => DXGI_FORMAT_BC6H_UF16,
        Tf::Bc6hRgbFloat => DXGI_FORMAT_BC6H_SF16,
        Tf::Bc7RgbaUnorm => DXGI_FORMAT_BC7_UNORM,
        Tf::Bc7RgbaUnormSrgb => DXGI_FORMAT_BC7_UNORM_SRGB,
        _ => DXGI_FORMAT_UNKNOWN,
    }
}

/// Maps a `TextureFormat` to its non-sRGB `DXGI_FORMAT` (required for flip-model swapchains).
pub fn map_texture_format_nosrgb(format: types::TextureFormat) -> DXGI_FORMAT {
    match format {
        types::TextureFormat::Rgba8UnormSrgb => DXGI_FORMAT_R8G8B8A8_UNORM,
        types::TextureFormat::Bgra8UnormSrgb => DXGI_FORMAT_B8G8R8A8_UNORM,
        types::TextureFormat::Bc1RgbaUnormSrgb => DXGI_FORMAT_BC1_UNORM,
        types::TextureFormat::Bc2RgbaUnormSrgb => DXGI_FORMAT_BC2_UNORM,
        types::TextureFormat::Bc3RgbaUnormSrgb => DXGI_FORMAT_BC3_UNORM,
        types::TextureFormat::Bc7RgbaUnormSrgb => DXGI_FORMAT_BC7_UNORM,
        other => map_texture_format(other),
    }
}

/// Maps a `TextureFormat` to its typeless `DXGI_FORMAT` when view-format aliasing or
/// depth-SRV sampling is requested.
pub fn map_texture_format_typeless(format: types::TextureFormat) -> DXGI_FORMAT {
    use types::TextureFormat as Tf;
    match format {
        Tf::Rgba8Unorm | Tf::Rgba8UnormSrgb => DXGI_FORMAT_R8G8B8A8_TYPELESS,
        Tf::Bgra8Unorm | Tf::Bgra8UnormSrgb => DXGI_FORMAT_B8G8R8A8_TYPELESS,
        Tf::Bc1RgbaUnorm | Tf::Bc1RgbaUnormSrgb => DXGI_FORMAT_BC1_TYPELESS,
        Tf::Bc2RgbaUnorm | Tf::Bc2RgbaUnormSrgb => DXGI_FORMAT_BC2_TYPELESS,
        Tf::Bc3RgbaUnorm | Tf::Bc3RgbaUnormSrgb => DXGI_FORMAT_BC3_TYPELESS,
        Tf::Bc7RgbaUnorm | Tf::Bc7RgbaUnormSrgb => DXGI_FORMAT_BC7_TYPELESS,
        Tf::Depth16Unorm => DXGI_FORMAT_R16_TYPELESS,
        Tf::Depth24Plus | Tf::Depth32Float => DXGI_FORMAT_R32_TYPELESS,
        Tf::Depth24PlusStencil8 | Tf::Stencil8 => DXGI_FORMAT_R24G8_TYPELESS,
        Tf::Depth32FloatStencil8 => DXGI_FORMAT_R32G8X24_TYPELESS,
        other => map_texture_format(other),
    }
}

/// Maps a depth/stencil or color `TextureFormat` to its SRV-compatible `DXGI_FORMAT`.
pub fn map_texture_format_srv(
    format: types::TextureFormat,
    aspect: types::TextureAspect,
) -> DXGI_FORMAT {
    use types::{TextureAspect as Ta, TextureFormat as Tf};
    match (format, aspect) {
        (Tf::Depth16Unorm, _) => DXGI_FORMAT_R16_UNORM,
        (Tf::Depth24Plus | Tf::Depth32Float, _) => DXGI_FORMAT_R32_FLOAT,
        (Tf::Depth24PlusStencil8, Ta::StencilOnly) | (Tf::Stencil8, _) => {
            DXGI_FORMAT_X24_TYPELESS_G8_UINT
        }
        (Tf::Depth24PlusStencil8, _) => DXGI_FORMAT_R24_UNORM_X8_TYPELESS,
        (Tf::Depth32FloatStencil8, Ta::StencilOnly) => DXGI_FORMAT_X32_TYPELESS_G8X24_UINT,
        (Tf::Depth32FloatStencil8, _) => DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS,
        (Tf::NV12, Ta::Plane0) => DXGI_FORMAT_R8_UNORM,
        (Tf::NV12, Ta::Plane1) => DXGI_FORMAT_R8G8_UNORM,
        (Tf::P010, Ta::Plane0) => DXGI_FORMAT_R16_UNORM,
        (Tf::P010, Ta::Plane1) => DXGI_FORMAT_R16G16_UNORM,
        (Tf::AYUV, _) => DXGI_FORMAT_R8G8B8A8_UNORM,
        (Tf::Y410, _) => DXGI_FORMAT_R10G10B10A2_UNORM,
        _ => map_texture_format(format),
    }
}

/// Maps a `VertexFormat` to `DXGI_FORMAT`.
pub fn map_vertex_format(format: types::VertexFormat) -> DXGI_FORMAT {
    use types::VertexFormat as Vf;
    match format {
        Vf::Uint8 => DXGI_FORMAT_R8_UINT,
        Vf::Uint8x2 => DXGI_FORMAT_R8G8_UINT,
        Vf::Uint8x4 => DXGI_FORMAT_R8G8B8A8_UINT,
        Vf::Sint8 => DXGI_FORMAT_R8_SINT,
        Vf::Sint8x2 => DXGI_FORMAT_R8G8_SINT,
        Vf::Sint8x4 => DXGI_FORMAT_R8G8B8A8_SINT,
        Vf::Unorm8 => DXGI_FORMAT_R8_UNORM,
        Vf::Unorm8x2 => DXGI_FORMAT_R8G8_UNORM,
        Vf::Unorm8x4 => DXGI_FORMAT_R8G8B8A8_UNORM,
        Vf::Snorm8 => DXGI_FORMAT_R8_SNORM,
        Vf::Snorm8x2 => DXGI_FORMAT_R8G8_SNORM,
        Vf::Snorm8x4 => DXGI_FORMAT_R8G8B8A8_SNORM,
        Vf::Uint16 => DXGI_FORMAT_R16_UINT,
        Vf::Uint16x2 => DXGI_FORMAT_R16G16_UINT,
        Vf::Uint16x4 => DXGI_FORMAT_R16G16B16A16_UINT,
        Vf::Sint16 => DXGI_FORMAT_R16_SINT,
        Vf::Sint16x2 => DXGI_FORMAT_R16G16_SINT,
        Vf::Sint16x4 => DXGI_FORMAT_R16G16B16A16_SINT,
        Vf::Unorm16 => DXGI_FORMAT_R16_UNORM,
        Vf::Unorm16x2 => DXGI_FORMAT_R16G16_UNORM,
        Vf::Unorm16x4 => DXGI_FORMAT_R16G16B16A16_UNORM,
        Vf::Snorm16 => DXGI_FORMAT_R16_SNORM,
        Vf::Snorm16x2 => DXGI_FORMAT_R16G16_SNORM,
        Vf::Snorm16x4 => DXGI_FORMAT_R16G16B16A16_SNORM,
        Vf::Float16 => DXGI_FORMAT_R16_FLOAT,
        Vf::Float16x2 => DXGI_FORMAT_R16G16_FLOAT,
        Vf::Float16x4 => DXGI_FORMAT_R16G16B16A16_FLOAT,
        Vf::Float32 => DXGI_FORMAT_R32_FLOAT,
        Vf::Float32x2 => DXGI_FORMAT_R32G32_FLOAT,
        Vf::Float32x3 => DXGI_FORMAT_R32G32B32_FLOAT,
        Vf::Float32x4 => DXGI_FORMAT_R32G32B32A32_FLOAT,
        Vf::Uint32 => DXGI_FORMAT_R32_UINT,
        Vf::Uint32x2 => DXGI_FORMAT_R32G32_UINT,
        Vf::Uint32x3 => DXGI_FORMAT_R32G32B32_UINT,
        Vf::Uint32x4 => DXGI_FORMAT_R32G32B32A32_UINT,
        Vf::Sint32 => DXGI_FORMAT_R32_SINT,
        Vf::Sint32x2 => DXGI_FORMAT_R32G32_SINT,
        Vf::Sint32x3 => DXGI_FORMAT_R32G32B32_SINT,
        Vf::Sint32x4 => DXGI_FORMAT_R32G32B32A32_SINT,
        Vf::Float64 | Vf::Float64x2 | Vf::Float64x3 | Vf::Float64x4 => DXGI_FORMAT_UNKNOWN,
        Vf::Unorm10_10_10_2 => DXGI_FORMAT_R10G10B10A2_UNORM,
        Vf::Unorm8x4Bgra => DXGI_FORMAT_B8G8R8A8_UNORM,
    }
}

pub fn map_address_mode(mode: types::AddressMode) -> D3D12_TEXTURE_ADDRESS_MODE {
    match mode {
        types::AddressMode::ClampToEdge => D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
        types::AddressMode::Repeat => D3D12_TEXTURE_ADDRESS_MODE_WRAP,
        types::AddressMode::MirrorRepeat => D3D12_TEXTURE_ADDRESS_MODE_MIRROR,
        types::AddressMode::ClampToBorder => D3D12_TEXTURE_ADDRESS_MODE_BORDER,
    }
}

/// Returns the effective clamped D3D12 `MaxAnisotropy` (`1..=16`), enabling anisotropic filtering
/// only when `anisotropy > 1` and minification, magnification, and mipmap filters are all linear.
pub(crate) fn effective_anisotropy(
    min: types::FilterMode,
    mag: types::FilterMode,
    mip: types::MipmapFilterMode,
    anisotropy: u16,
) -> u32 {
    if anisotropy > 1
        && min == types::FilterMode::Linear
        && mag == types::FilterMode::Linear
        && mip == types::MipmapFilterMode::Linear
    {
        u32::from(anisotropy).clamp(1, 16)
    } else {
        1
    }
}

pub fn map_filter(
    min: types::FilterMode,
    mag: types::FilterMode,
    mip: types::MipmapFilterMode,
    compare: bool,
    anisotropy: u16,
) -> D3D12_FILTER {
    let reduction = if compare {
        D3D12_FILTER_REDUCTION_TYPE_COMPARISON.0
    } else {
        D3D12_FILTER_REDUCTION_TYPE_STANDARD.0
    };
    if effective_anisotropy(min, mag, mip, anisotropy) > 1 {
        let base = if compare {
            D3D12_FILTER_COMPARISON_ANISOTROPIC.0
        } else {
            D3D12_FILTER_ANISOTROPIC.0
        };
        return D3D12_FILTER(base);
    }
    let min_bit = if min == types::FilterMode::Linear { 1 << 4 } else { 0 };
    let mag_bit = if mag == types::FilterMode::Linear { 1 << 2 } else { 0 };
    let mip_bit = if mip == types::MipmapFilterMode::Linear { 1 } else { 0 };
    D3D12_FILTER(min_bit | mag_bit | mip_bit | (reduction << 7))
}

pub fn map_compare_function(func: types::CompareFunction) -> D3D12_COMPARISON_FUNC {
    match func {
        types::CompareFunction::Never => D3D12_COMPARISON_FUNC_NEVER,
        types::CompareFunction::Less => D3D12_COMPARISON_FUNC_LESS,
        types::CompareFunction::Equal => D3D12_COMPARISON_FUNC_EQUAL,
        types::CompareFunction::LessEqual => D3D12_COMPARISON_FUNC_LESS_EQUAL,
        types::CompareFunction::Greater => D3D12_COMPARISON_FUNC_GREATER,
        types::CompareFunction::NotEqual => D3D12_COMPARISON_FUNC_NOT_EQUAL,
        types::CompareFunction::GreaterEqual => D3D12_COMPARISON_FUNC_GREATER_EQUAL,
        types::CompareFunction::Always => D3D12_COMPARISON_FUNC_ALWAYS,
    }
}

pub fn map_blend_factor(factor: types::BlendFactor, is_alpha: bool) -> D3D12_BLEND {
    use types::BlendFactor as Bf;
    match factor {
        Bf::Zero => D3D12_BLEND_ZERO,
        Bf::One => D3D12_BLEND_ONE,
        Bf::Src if is_alpha => D3D12_BLEND_SRC_ALPHA,
        Bf::Src => D3D12_BLEND_SRC_COLOR,
        Bf::OneMinusSrc if is_alpha => D3D12_BLEND_INV_SRC_ALPHA,
        Bf::OneMinusSrc => D3D12_BLEND_INV_SRC_COLOR,
        Bf::SrcAlpha => D3D12_BLEND_SRC_ALPHA,
        Bf::OneMinusSrcAlpha => D3D12_BLEND_INV_SRC_ALPHA,
        Bf::Dst if is_alpha => D3D12_BLEND_DEST_ALPHA,
        Bf::Dst => D3D12_BLEND_DEST_COLOR,
        Bf::OneMinusDst if is_alpha => D3D12_BLEND_INV_DEST_ALPHA,
        Bf::OneMinusDst => D3D12_BLEND_INV_DEST_COLOR,
        Bf::DstAlpha => D3D12_BLEND_DEST_ALPHA,
        Bf::OneMinusDstAlpha => D3D12_BLEND_INV_DEST_ALPHA,
        Bf::SrcAlphaSaturated => D3D12_BLEND_SRC_ALPHA_SAT,
        Bf::Constant => D3D12_BLEND_BLEND_FACTOR,
        Bf::OneMinusConstant => D3D12_BLEND_INV_BLEND_FACTOR,
        Bf::Src1 if is_alpha => D3D12_BLEND_SRC1_ALPHA,
        Bf::Src1 => D3D12_BLEND_SRC1_COLOR,
        Bf::OneMinusSrc1 if is_alpha => D3D12_BLEND_INV_SRC1_ALPHA,
        Bf::OneMinusSrc1 => D3D12_BLEND_INV_SRC1_COLOR,
        Bf::Src1Alpha => D3D12_BLEND_SRC1_ALPHA,
        Bf::OneMinusSrc1Alpha => D3D12_BLEND_INV_SRC1_ALPHA,
    }
}

pub fn map_blend_op(op: types::BlendOperation) -> D3D12_BLEND_OP {
    match op {
        types::BlendOperation::Add => D3D12_BLEND_OP_ADD,
        types::BlendOperation::Subtract => D3D12_BLEND_OP_SUBTRACT,
        types::BlendOperation::ReverseSubtract => D3D12_BLEND_OP_REV_SUBTRACT,
        types::BlendOperation::Min => D3D12_BLEND_OP_MIN,
        types::BlendOperation::Max => D3D12_BLEND_OP_MAX,
    }
}

pub fn map_stencil_op(op: types::StencilOperation) -> D3D12_STENCIL_OP {
    match op {
        types::StencilOperation::Keep => D3D12_STENCIL_OP_KEEP,
        types::StencilOperation::Zero => D3D12_STENCIL_OP_ZERO,
        types::StencilOperation::Replace => D3D12_STENCIL_OP_REPLACE,
        types::StencilOperation::IncrementClamp => D3D12_STENCIL_OP_INCR_SAT,
        types::StencilOperation::DecrementClamp => D3D12_STENCIL_OP_DECR_SAT,
        types::StencilOperation::Invert => D3D12_STENCIL_OP_INVERT,
        types::StencilOperation::IncrementWrap => D3D12_STENCIL_OP_INCR,
        types::StencilOperation::DecrementWrap => D3D12_STENCIL_OP_DECR,
    }
}

pub fn map_topology(
    topology: types::PrimitiveTopology,
) -> (D3D12_PRIMITIVE_TOPOLOGY_TYPE, D3D_PRIMITIVE_TOPOLOGY) {
    match topology {
        types::PrimitiveTopology::PointList => {
            (D3D12_PRIMITIVE_TOPOLOGY_TYPE_POINT, D3D_PRIMITIVE_TOPOLOGY_POINTLIST)
        }
        types::PrimitiveTopology::LineList => {
            (D3D12_PRIMITIVE_TOPOLOGY_TYPE_LINE, D3D_PRIMITIVE_TOPOLOGY_LINELIST)
        }
        types::PrimitiveTopology::LineStrip => {
            (D3D12_PRIMITIVE_TOPOLOGY_TYPE_LINE, D3D_PRIMITIVE_TOPOLOGY_LINESTRIP)
        }
        types::PrimitiveTopology::TriangleList => {
            (D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE, D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST)
        }
        types::PrimitiveTopology::TriangleStrip => {
            (D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE, D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP)
        }
    }
}

pub fn map_shader_visibility(stages: types::ShaderStages) -> D3D12_SHADER_VISIBILITY {
    if stages == types::ShaderStages::VERTEX {
        D3D12_SHADER_VISIBILITY_VERTEX
    } else if stages == types::ShaderStages::FRAGMENT {
        D3D12_SHADER_VISIBILITY_PIXEL
    } else {
        D3D12_SHADER_VISIBILITY_ALL
    }
}

pub fn map_buffer_state(uses: types::BufferUses) -> D3D12_RESOURCE_STATES {
    let mut s = D3D12_RESOURCE_STATE_COMMON;
    if uses.contains(types::BufferUses::COPY_SRC) {
        s |= D3D12_RESOURCE_STATE_COPY_SOURCE;
    }
    if uses.contains(types::BufferUses::COPY_DST) {
        s |= D3D12_RESOURCE_STATE_COPY_DEST;
    }
    if uses.contains(types::BufferUses::INDEX) {
        s |= D3D12_RESOURCE_STATE_INDEX_BUFFER;
    }
    if uses.intersects(types::BufferUses::VERTEX | types::BufferUses::UNIFORM) {
        s |= D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER;
    }
    if uses.contains(types::BufferUses::STORAGE_READ_ONLY) {
        s |= D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE
            | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE;
    }
    if uses.contains(types::BufferUses::STORAGE_READ_WRITE) {
        s |= D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
    }
    if uses.contains(types::BufferUses::INDIRECT) {
        s |= D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT;
    }
    s
}

pub fn map_texture_state(uses: types::TextureUses) -> D3D12_RESOURCE_STATES {
    let mut s = D3D12_RESOURCE_STATE_COMMON;
    if uses.contains(types::TextureUses::COPY_SRC) {
        s |= D3D12_RESOURCE_STATE_COPY_SOURCE;
    }
    if uses.contains(types::TextureUses::COPY_DST) {
        s |= D3D12_RESOURCE_STATE_COPY_DEST;
    }
    if uses.contains(types::TextureUses::RESOURCE) {
        s |= D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE
            | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE;
    }
    if uses.contains(types::TextureUses::COLOR_TARGET) {
        s |= D3D12_RESOURCE_STATE_RENDER_TARGET;
    }
    if uses.contains(types::TextureUses::DEPTH_STENCIL_WRITE) {
        s |= D3D12_RESOURCE_STATE_DEPTH_WRITE;
    } else if uses.contains(types::TextureUses::DEPTH_STENCIL_READ) {
        s |= D3D12_RESOURCE_STATE_DEPTH_READ;
    }
    if uses.intersects(
        types::TextureUses::STORAGE_READ_ONLY
            | types::TextureUses::STORAGE_WRITE_ONLY
            | types::TextureUses::STORAGE_READ_WRITE,
    ) {
        s |= D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
    }
    if uses.contains(types::TextureUses::PRESENT) {
        s |= D3D12_RESOURCE_STATE_PRESENT;
    }
    s
}