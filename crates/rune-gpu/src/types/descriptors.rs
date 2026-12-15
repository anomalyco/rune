//! Device, buffer, texture, sampler, query, command, shader, and error descriptors matching
//! `wgpu` / `wgpu-types` 30.0.1.

use core::fmt;
use core::marker::PhantomData;
use core::ops::Range;
use std::borrow::Cow;

use super::{
    BufferAddress, BufferUsages, BufferUses, CompareFunction, ExperimentalFeatures, Extent3d,
    Features, Label, Limits, MemoryHints, Origin3d, PipelineStatisticsTypes, TextureFormat,
    TextureUsages, TextureUses, Trace,
};

#[derive(Clone, Debug, Default)]
pub struct DeviceDescriptor<L = Label<'static>> {
    pub label: L,
    pub required_features: Features,
    pub required_limits: Limits,
    pub experimental_features: ExperimentalFeatures,
    pub memory_hints: MemoryHints,
    pub trace: Trace,
}

impl<L> DeviceDescriptor<L> {
    #[must_use]
    pub fn map_label<'a, K>(&'a self, fun: impl FnOnce(&'a L) -> K) -> DeviceDescriptor<K> {
        DeviceDescriptor {
            label: fun(&self.label),
            required_features: self.required_features,
            required_limits: self.required_limits.clone(),
            experimental_features: self.experimental_features,
            memory_hints: self.memory_hints.clone(),
            trace: self.trace.clone(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct RequestDeviceError {
    message: String,
}

impl RequestDeviceError {
    pub fn from_message(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for RequestDeviceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl core::error::Error for RequestDeviceError {}

#[repr(u8)]
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub enum DeviceLostReason {
    Unknown = 0,
    Destroyed = 1,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, PartialOrd)]
pub enum ErrorFilter {
    OutOfMemory,
    Validation,
    Internal,
}

pub type ErrorSource = Box<dyn core::error::Error + Send + Sync + 'static>;

#[derive(Debug)]
pub enum Error {
    OutOfMemory {
        source: ErrorSource,
    },
    Validation {
        source: ErrorSource,
        description: String,
    },
    Internal {
        source: ErrorSource,
        description: String,
    },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OutOfMemory { source } => write!(f, "Out of memory: {source}"),
            Self::Validation { description, .. } => write!(f, "Validation Error: {description}"),
            Self::Internal { description, .. } => write!(f, "Internal Error: {description}"),
        }
    }
}

impl core::error::Error for Error {
    fn source(&self) -> Option<&(dyn core::error::Error + 'static)> {
        match self {
            Self::OutOfMemory { source }
            | Self::Validation { source, .. }
            | Self::Internal { source, .. } => Some(&**source),
        }
    }
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum MapMode {
    Read,
    Write,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct BufferAsyncError;

impl fmt::Display for BufferAsyncError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Error occurred")
    }
}

impl core::error::Error for BufferAsyncError {}

#[derive(Clone, Debug)]
pub struct MapRangeError(pub String);

impl fmt::Display for MapRangeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl core::error::Error for MapRangeError {}

#[repr(C)]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct BufferDescriptor<L = Label<'static>> {
    pub label: L,
    pub size: BufferAddress,
    pub usage: BufferUsages,
    pub mapped_at_creation: bool,
}

impl<L> BufferDescriptor<L> {
    #[must_use]
    pub fn map_label<'a, K>(&'a self, fun: impl FnOnce(&'a L) -> K) -> BufferDescriptor<K> {
        BufferDescriptor {
            label: fun(&self.label),
            size: self.size,
            usage: self.usage,
            mapped_at_creation: self.mapped_at_creation,
        }
    }
}

#[derive(Clone, Debug)]
pub struct BufferTransition<T> {
    pub buffer: T,
    pub state: BufferUses,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Hash, Eq, PartialEq)]
pub enum TextureDimension {
    D1,
    D2,
    D3,
}

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq, Hash)]
pub enum TextureDataOrder {
    #[default]
    LayerMajor,
    MipMajor,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Hash, Eq, PartialEq)]
pub enum TextureViewDimension {
    D1,
    #[default]
    D2,
    D2Array,
    Cube,
    CubeArray,
    D3,
}

impl TextureViewDimension {
    #[must_use]
    pub fn compatible_texture_dimension(self) -> TextureDimension {
        match self {
            Self::D1 => TextureDimension::D1,
            Self::D2 | Self::D2Array | Self::Cube | Self::CubeArray => TextureDimension::D2,
            Self::D3 => TextureDimension::D3,
        }
    }
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Hash, Eq, PartialEq)]
pub enum TextureAspect {
    #[default]
    All,
    StencilOnly,
    DepthOnly,
    Plane0,
    Plane1,
    Plane2,
}

impl TextureAspect {
    #[must_use]
    pub fn from_plane(plane: u32) -> Option<Self> {
        match plane {
            0 => Some(Self::Plane0),
            1 => Some(Self::Plane1),
            2 => Some(Self::Plane2),
            _ => None,
        }
    }

    #[must_use]
    pub fn to_plane(&self) -> Option<u32> {
        match self {
            Self::Plane0 => Some(0),
            Self::Plane1 => Some(1),
            Self::Plane2 => Some(2),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextureSelector {
    pub mips: Range<u32>,
    pub layers: Range<u32>,
}

#[derive(Clone, Debug)]
pub struct TextureTransition<T> {
    pub texture: T,
    pub selector: Option<TextureSelector>,
    pub state: TextureUses,
}

#[repr(C)]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct TextureDescriptor<L, V> {
    pub label: L,
    pub size: Extent3d,
    pub mip_level_count: u32,
    pub sample_count: u32,
    pub dimension: TextureDimension,
    pub format: TextureFormat,
    pub usage: TextureUsages,
    pub view_formats: V,
}

impl<L, V> TextureDescriptor<L, V> {
    #[must_use]
    pub fn mip_level_size(&self, level: u32) -> Option<Extent3d> {
        (level < self.mip_level_count).then(|| self.size.mip_level_size(level, self.dimension))
    }

    #[must_use]
    pub fn array_layer_count(&self) -> u32 {
        match self.dimension {
            TextureDimension::D1 | TextureDimension::D3 => 1,
            TextureDimension::D2 => self.size.depth_or_array_layers,
        }
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TextureViewDescriptor<L = Label<'static>> {
    pub label: L,
    pub format: Option<TextureFormat>,
    pub dimension: Option<TextureViewDimension>,
    pub usage: Option<TextureUsages>,
    pub aspect: TextureAspect,
    pub base_mip_level: u32,
    pub mip_level_count: Option<u32>,
    pub base_array_layer: u32,
    pub array_layer_count: Option<u32>,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ImageSubresourceRange {
    pub aspect: TextureAspect,
    pub base_mip_level: u32,
    pub mip_level_count: Option<u32>,
    pub base_array_layer: u32,
    pub array_layer_count: Option<u32>,
}

impl ImageSubresourceRange {
    #[must_use]
    pub fn is_full_resource(
        &self,
        format: TextureFormat,
        mip_levels: u32,
        array_layers: u32,
    ) -> bool {
        let mips = self.mip_level_count.unwrap_or(mip_levels);
        let layers = self.array_layer_count.unwrap_or(array_layers);
        Some(format) == format.aspect_specific_format(self.aspect)
            && self.base_mip_level == 0
            && mips == mip_levels
            && self.base_array_layer == 0
            && layers == array_layers
    }

    #[must_use]
    pub fn mip_range(&self, mip_level_count: u32) -> Range<u32> {
        self.base_mip_level..match self.mip_level_count {
            Some(c) => self.base_mip_level.saturating_add(c),
            None => mip_level_count,
        }
    }

    #[must_use]
    pub fn layer_range(&self, array_layer_count: u32) -> Range<u32> {
        self.base_array_layer..match self.array_layer_count {
            Some(c) => self.base_array_layer.saturating_add(c),
            None => array_layer_count,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct TexelCopyBufferLayout {
    pub offset: BufferAddress,
    pub bytes_per_row: Option<u32>,
    pub rows_per_image: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BufferTextureCopyInfo {
    pub copy_width: u64,
    pub copy_height: u64,
    pub depth_or_array_layers: u64,
    pub offset: u64,
    pub block_size_bytes: u64,
    pub block_width_texels: u64,
    pub block_height_texels: u64,
    pub width_blocks: u64,
    pub height_blocks: u64,
    pub row_bytes_dense: u64,
    pub row_stride_bytes: u64,
    pub image_stride_rows: u64,
    pub image_stride_bytes: u64,
    pub image_rows_dense: u64,
    pub image_bytes_dense: u64,
    pub bytes_in_copy: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BufferTextureCopyInfoError {
    InvalidBytesPerRow,
    InvalidRowsPerImage,
    ImageStrideOverflow,
    ImageBytesOverflow(bool),
    ArraySizeOverflow(bool),
}

impl TexelCopyBufferLayout {
    #[inline(always)]
    pub fn get_buffer_texture_copy_info(
        &self,
        format: TextureFormat,
        aspect: TextureAspect,
        copy_size: &Extent3d,
    ) -> Result<BufferTextureCopyInfo, BufferTextureCopyInfoError> {
        let copy_width = u64::from(copy_size.width);
        let copy_height = u64::from(copy_size.height);
        let depth_or_array_layers = u64::from(copy_size.depth_or_array_layers);
        let block_size_bytes = u64::from(format.block_copy_size(Some(aspect)).unwrap());
        let (bw, bh) = format.block_dimensions();
        let (block_width_texels, block_height_texels) = (u64::from(bw), u64::from(bh));
        let width_blocks = copy_width.div_ceil(block_width_texels);
        let height_blocks = copy_height.div_ceil(block_height_texels);
        let row_bytes_dense = width_blocks * block_size_bytes;
        let row_stride_bytes = match self.bytes_per_row.map(u64::from) {
            Some(bpr) if bpr >= row_bytes_dense => bpr,
            Some(_) => return Err(BufferTextureCopyInfoError::InvalidBytesPerRow),
            None => row_bytes_dense,
        };
        let image_rows_dense = height_blocks;
        let image_stride_rows = match self.rows_per_image.map(u64::from) {
            Some(rpi) if rpi >= image_rows_dense => rpi,
            Some(_) => return Err(BufferTextureCopyInfoError::InvalidRowsPerImage),
            None => image_rows_dense,
        };
        let image_bytes_dense = match image_rows_dense.checked_sub(1) {
            Some(r) => r
                .checked_mul(row_stride_bytes)
                .ok_or(BufferTextureCopyInfoError::ImageBytesOverflow(false))?
                .checked_add(row_bytes_dense)
                .ok_or(BufferTextureCopyInfoError::ImageBytesOverflow(true))?,
            None => 0,
        };
        let image_stride_bytes = row_stride_bytes
            .checked_mul(image_stride_rows)
            .ok_or(BufferTextureCopyInfoError::ImageStrideOverflow)?;
        let bytes_in_copy = if depth_or_array_layers <= 1 {
            depth_or_array_layers * image_bytes_dense
        } else {
            (depth_or_array_layers - 1)
                .checked_mul(image_stride_bytes)
                .ok_or(BufferTextureCopyInfoError::ArraySizeOverflow(false))?
                .checked_add(image_bytes_dense)
                .ok_or(BufferTextureCopyInfoError::ArraySizeOverflow(true))?
        };
        Ok(BufferTextureCopyInfo {
            copy_width,
            copy_height,
            depth_or_array_layers,
            offset: self.offset,
            block_size_bytes,
            block_width_texels,
            block_height_texels,
            width_blocks,
            height_blocks,
            row_bytes_dense,
            row_stride_bytes,
            image_stride_rows,
            image_stride_bytes,
            image_rows_dense,
            image_bytes_dense,
            bytes_in_copy,
        })
    }
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct TexelCopyBufferInfo<B> {
    pub buffer: B,
    pub layout: TexelCopyBufferLayout,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct TexelCopyTextureInfo<T> {
    pub texture: T,
    pub mip_level: u32,
    pub origin: Origin3d,
    pub aspect: TextureAspect,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum PredefinedColorSpace {
    Srgb,
    DisplayP3,
}

#[derive(Copy, Clone, Debug)]
pub struct CopyExternalImageDestInfo<T> {
    pub texture: T,
    pub mip_level: u32,
    pub origin: Origin3d,
    pub aspect: TextureAspect,
    pub color_space: PredefinedColorSpace,
    pub premultiplied_alpha: bool,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum ExternalTextureFormat {
    Rgba,
    Nv12,
    Yu12,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, bytemuck::Zeroable, bytemuck::Pod)]
pub struct ExternalTextureTransferFunction {
    pub a: f32,
    pub b: f32,
    pub g: f32,
    pub k: f32,
}

impl Default for ExternalTextureTransferFunction {
    fn default() -> Self {
        Self {
            a: 1.0,
            b: 1.0,
            g: 1.0,
            k: 1.0,
        }
    }
}

#[repr(C)]
#[derive(Clone, Debug, PartialEq)]
pub struct ExternalTextureDescriptor<L = Label<'static>> {
    pub label: L,
    pub width: u32,
    pub height: u32,
    pub format: ExternalTextureFormat,
    pub yuv_conversion_matrix: [f32; 16],
    pub gamut_conversion_matrix: [f32; 9],
    pub src_transfer_function: ExternalTextureTransferFunction,
    pub dst_transfer_function: ExternalTextureTransferFunction,
    pub sample_transform: [f32; 6],
    pub load_transform: [f32; 6],
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Hash, Eq, PartialEq)]
pub enum AddressMode {
    #[default]
    ClampToEdge = 0,
    Repeat = 1,
    MirrorRepeat = 2,
    ClampToBorder = 3,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Hash, Eq, PartialEq)]
pub enum FilterMode {
    #[default]
    Nearest = 0,
    Linear = 1,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Hash, Eq, PartialEq)]
pub enum MipmapFilterMode {
    #[default]
    Nearest = 0,
    Linear = 1,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum SamplerBorderColor {
    TransparentBlack,
    OpaqueBlack,
    OpaqueWhite,
    Zero,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SamplerDescriptor<L = Label<'static>> {
    pub label: L,
    pub address_mode_u: AddressMode,
    pub address_mode_v: AddressMode,
    pub address_mode_w: AddressMode,
    pub mag_filter: FilterMode,
    pub min_filter: FilterMode,
    pub mipmap_filter: MipmapFilterMode,
    pub lod_min_clamp: f32,
    pub lod_max_clamp: f32,
    pub compare: Option<CompareFunction>,
    pub anisotropy_clamp: u16,
    pub border_color: Option<SamplerBorderColor>,
}

impl<L: Default> Default for SamplerDescriptor<L> {
    fn default() -> Self {
        Self {
            label: Default::default(),
            address_mode_u: Default::default(),
            address_mode_v: Default::default(),
            address_mode_w: Default::default(),
            mag_filter: Default::default(),
            min_filter: Default::default(),
            mipmap_filter: Default::default(),
            lod_min_clamp: 0.0,
            lod_max_clamp: 32.0,
            compare: None,
            anisotropy_clamp: 1,
            border_color: None,
        }
    }
}

#[repr(C)]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct CommandEncoderDescriptor<L = Label<'static>> {
    pub label: L,
}

impl<T> Default for CommandEncoderDescriptor<Option<T>> {
    fn default() -> Self {
        Self { label: None }
    }
}

#[repr(C)]
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct CommandBufferDescriptor<L = Label<'static>> {
    pub label: L,
}

#[derive(Clone, Debug)]
pub struct QuerySetDescriptor<L = Label<'static>> {
    pub label: L,
    pub ty: QueryType,
    pub count: u32,
}

#[derive(Copy, Clone, Debug)]
pub enum QueryType {
    Occlusion,
    Timestamp,
    PipelineStatistics(PipelineStatisticsTypes),
}

#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum ShaderSource<'a> {
    Wgsl(Cow<'a, str>),
    Dummy(PhantomData<&'a ()>),
}

#[derive(Clone, Debug)]
pub struct ShaderModuleDescriptor<'a> {
    pub label: Label<'a>,
    pub source: ShaderSource<'a>,
}

#[derive(Debug, Clone)]
pub struct PassthroughShaderEntryPoint<'a> {
    pub name: Cow<'a, str>,
    pub workgroup_size: (u32, u32, u32),
}

#[derive(Debug, Clone)]
pub struct CreateShaderModuleDescriptorPassthrough<'a, L> {
    pub label: L,
    pub entry_points: Cow<'a, [PassthroughShaderEntryPoint<'a>]>,
    pub spirv: Option<Cow<'a, [u32]>>,
    pub dxil: Option<Cow<'a, [u8]>>,
    pub hlsl: Option<Cow<'a, str>>,
    pub metallib: Option<Cow<'a, [u8]>>,
    pub msl: Option<Cow<'a, str>>,
    pub glsl: Option<Cow<'a, str>>,
    pub wgsl: Option<Cow<'a, str>>,
}

impl<L: Default> Default for CreateShaderModuleDescriptorPassthrough<'_, L> {
    fn default() -> Self {
        Self {
            label: Default::default(),
            entry_points: Cow::Borrowed(&[]),
            spirv: None,
            dxil: None,
            metallib: None,
            msl: None,
            hlsl: None,
            glsl: None,
            wgsl: None,
        }
    }
}

pub type ShaderModuleDescriptorPassthrough<'a> =
    CreateShaderModuleDescriptorPassthrough<'a, Label<'a>>;

#[derive(Debug, Clone)]
pub struct CompilationInfo {
    pub messages: Vec<CompilationMessage>,
}

#[derive(Debug, Clone)]
pub struct CompilationMessage {
    pub message: String,
    pub message_type: CompilationMessageType,
    pub location: Option<SourceLocation>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompilationMessageType {
    Error,
    Warning,
    Info,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct SourceLocation {
    pub line_number: u32,
    pub line_position: u32,
    pub offset: u32,
    pub length: u32,
}
