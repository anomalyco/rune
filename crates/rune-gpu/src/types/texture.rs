//! Texture, view, transfer, external-texture, and sampler descriptors matching
//! `wgpu` / `wgpu-types` 30.0.1.

use core::ops::Range;

use super::{
    BufferAddress, CompareFunction, Extent3d, Label, Origin3d, TextureFormat, TextureUsages,
    TextureUses,
};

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
    pub fn map_label<'a, K>(&'a self, fun: impl FnOnce(&'a L) -> K) -> TextureDescriptor<K, V>
    where
        V: Clone,
    {
        TextureDescriptor {
            label: fun(&self.label),
            size: self.size,
            mip_level_count: self.mip_level_count,
            sample_count: self.sample_count,
            dimension: self.dimension,
            format: self.format,
            usage: self.usage,
            view_formats: self.view_formats.clone(),
        }
    }

    #[must_use]
    pub fn map_label_and_view_formats<'a, K, M>(
        &'a self,
        l_fun: impl FnOnce(&'a L) -> K,
        v_fun: impl FnOnce(&'a V) -> M,
    ) -> TextureDescriptor<K, M> {
        TextureDescriptor {
            label: l_fun(&self.label),
            size: self.size,
            mip_level_count: self.mip_level_count,
            sample_count: self.sample_count,
            dimension: self.dimension,
            format: self.format,
            usage: self.usage,
            view_formats: v_fun(&self.view_formats),
        }
    }

    #[must_use]
    pub fn mip_level_size(&self, level: u32) -> Option<Extent3d> {
        (level < self.mip_level_count).then(|| self.size.mip_level_size(level, self.dimension))
    }

    #[must_use]
    pub fn compute_render_extent(&self, mip_level: u32, plane: Option<u32>) -> Extent3d {
        let Extent3d { width, height, .. } =
            self.mip_level_size(mip_level).expect("invalid mip level");
        let (w_subsampling, h_subsampling) = self.format.subsampling_factors(plane);
        Extent3d {
            width: width / w_subsampling,
            height: height / h_subsampling,
            depth_or_array_layers: 1,
        }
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

impl<L> TextureViewDescriptor<L> {
    #[must_use]
    pub fn map_label<'a, K>(&'a self, fun: impl FnOnce(&'a L) -> K) -> TextureViewDescriptor<K> {
        TextureViewDescriptor {
            label: fun(&self.label),
            format: self.format,
            dimension: self.dimension,
            usage: self.usage,
            aspect: self.aspect,
            base_mip_level: self.base_mip_level,
            mip_level_count: self.mip_level_count,
            base_array_layer: self.base_array_layer,
            array_layer_count: self.array_layer_count,
        }
    }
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
    UnknownFormatCopySize,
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
        let block_size_bytes = u64::from(
            format
                .block_copy_size(Some(aspect))
                .ok_or(BufferTextureCopyInfoError::UnknownFormatCopySize)?,
        );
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

impl<T> TexelCopyTextureInfo<T> {
    pub fn to_tagged(
        self,
        color_space: PredefinedColorSpace,
        premultiplied_alpha: bool,
    ) -> CopyExternalImageDestInfo<T> {
        CopyExternalImageDestInfo {
            texture: self.texture,
            mip_level: self.mip_level,
            origin: self.origin,
            aspect: self.aspect,
            color_space,
            premultiplied_alpha,
        }
    }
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

impl<T> CopyExternalImageDestInfo<T> {
    pub fn to_untagged(self) -> TexelCopyTextureInfo<T> {
        TexelCopyTextureInfo {
            texture: self.texture,
            mip_level: self.mip_level,
            origin: self.origin,
            aspect: self.aspect,
        }
    }
}

#[repr(C)]
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum ExternalTextureFormat {
    Rgba,
    Nv12,
    Yu12,
}

macro_rules! impl_pod_zeroable {
    ($name:ident { $($field:ident : $ty:ty),+ $(,)? }) => {
        const _: () = {
            const fn assert_pod<T: bytemuck::Pod>() {}
            $(assert_pod::<$ty>();)+
            const fn _check_fields(v: &$name) {
                let $name { $($field),+ } = v;
                $(let _: &$ty = $field;)+
            }
            let _ = _check_fields;
            assert!(
                core::mem::size_of::<$name>() == 0 $(+ core::mem::size_of::<$ty>())+
            );
        };
        // SAFETY: `#[repr(C)]` struct whose fields are exhaustively matched with exact types above,
        // every field implements `bytemuck::Pod` (hence `Zeroable`), and `size_of` equals the sum
        // of field sizes so there are zero implicit padding bytes.
        #[allow(unsafe_code)]
        unsafe impl bytemuck::Zeroable for $name {}
        // SAFETY: Every bit pattern is valid for every `Pod` field and zero padding bytes exist.
        #[allow(unsafe_code)]
        unsafe impl bytemuck::Pod for $name {}
    };
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ExternalTextureTransferFunction {
    pub a: f32,
    pub b: f32,
    pub g: f32,
    pub k: f32,
}
impl_pod_zeroable!(ExternalTextureTransferFunction { a: f32, b: f32, g: f32, k: f32 });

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

impl<L> ExternalTextureDescriptor<L> {
    #[must_use]
    pub fn map_label<'a, K>(
        &'a self,
        fun: impl FnOnce(&'a L) -> K,
    ) -> ExternalTextureDescriptor<K> {
        ExternalTextureDescriptor {
            label: fun(&self.label),
            width: self.width,
            height: self.height,
            format: self.format,
            yuv_conversion_matrix: self.yuv_conversion_matrix,
            gamut_conversion_matrix: self.gamut_conversion_matrix,
            src_transfer_function: self.src_transfer_function,
            dst_transfer_function: self.dst_transfer_function,
            sample_transform: self.sample_transform,
            load_transform: self.load_transform,
        }
    }

    pub fn num_planes(&self) -> usize {
        match self.format {
            ExternalTextureFormat::Rgba => 1,
            ExternalTextureFormat::Nv12 => 2,
            ExternalTextureFormat::Yu12 => 3,
        }
    }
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

impl<L> SamplerDescriptor<L> {
    #[must_use]
    pub fn map_label<'a, K>(&'a self, fun: impl FnOnce(&'a L) -> K) -> SamplerDescriptor<K> {
        SamplerDescriptor {
            label: fun(&self.label),
            address_mode_u: self.address_mode_u,
            address_mode_v: self.address_mode_v,
            address_mode_w: self.address_mode_w,
            mag_filter: self.mag_filter,
            min_filter: self.min_filter,
            mipmap_filter: self.mipmap_filter,
            lod_min_clamp: self.lod_min_clamp,
            lod_max_clamp: self.lod_max_clamp,
            compare: self.compare,
            anisotropy_clamp: self.anisotropy_clamp,
            border_color: self.border_color,
        }
    }
}

/// Exact byte size of the 208-byte `ExternalTextureParams` uniform buffer shared by Metal, DX12,
/// and Vulkan `BindingType::ExternalTexture` bindings (16-byte aligned).
pub const EXTERNAL_TEXTURE_PARAMS_BYTES: usize = 208;

/// Uniform parameter block for `BindingType::ExternalTexture` (`texture_external`) shared across
/// Metal, DX12, and Vulkan backends.
///
/// Matches the 208-byte std140 / MSL / HLSL / SPIR-V external-texture parameter struct layout:
/// - `0..64`: `yuv_conversion_matrix` (`mat4x4<f32>`, column-major)
/// - `64..112`: `gamut_conversion_matrix` (`mat3x3<f32>`, 3 columns padded to 16 bytes each)
/// - `112..128`: `src_transfer_function` (`{ a, b, g, k }`)
/// - `128..144`: `dst_transfer_function` (`{ a, b, g, k }`)
/// - `144..168`: `sample_transform` (`mat3x2<f32>`, column-major)
/// - `168..192`: `load_transform` (`mat3x2<f32>`, column-major)
/// - `192..200`: `size` (`vec2<u32>`, `[0, 0]` queries plane 0 dimensions)
/// - `200..204`: `num_planes` (`u32`, 1 = RGBA, 2 = NV12, 3 = YU12)
/// - `204..208`: trailing padding to 16-byte struct span (`208`)
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ExternalTextureParams {
    pub yuv_conversion_matrix: [f32; 16],
    pub gamut_conversion_matrix: [f32; 12],
    pub src_transfer_function: ExternalTextureTransferFunction,
    pub dst_transfer_function: ExternalTextureTransferFunction,
    pub sample_transform: [f32; 6],
    pub load_transform: [f32; 6],
    pub size: [u32; 2],
    pub num_planes: u32,
    pub _padding: [u8; 4],
}

const _: () = {
    assert!(core::mem::size_of::<ExternalTextureParams>() == EXTERNAL_TEXTURE_PARAMS_BYTES);
    assert!(core::mem::offset_of!(ExternalTextureParams, yuv_conversion_matrix) == 0);
    assert!(core::mem::offset_of!(ExternalTextureParams, gamut_conversion_matrix) == 64);
    assert!(core::mem::offset_of!(ExternalTextureParams, src_transfer_function) == 112);
    assert!(core::mem::offset_of!(ExternalTextureParams, dst_transfer_function) == 128);
    assert!(core::mem::offset_of!(ExternalTextureParams, sample_transform) == 144);
    assert!(core::mem::offset_of!(ExternalTextureParams, load_transform) == 168);
    assert!(core::mem::offset_of!(ExternalTextureParams, size) == 192);
    assert!(core::mem::offset_of!(ExternalTextureParams, num_planes) == 200);
    assert!(core::mem::offset_of!(ExternalTextureParams, _padding) == 204);
};
impl_pod_zeroable!(ExternalTextureParams {
    yuv_conversion_matrix: [f32; 16], gamut_conversion_matrix: [f32; 12],
    src_transfer_function: ExternalTextureTransferFunction, dst_transfer_function: ExternalTextureTransferFunction,
    sample_transform: [f32; 6], load_transform: [f32; 6], size: [u32; 2], num_planes: u32, _padding: [u8; 4],
});

impl ExternalTextureParams {
    /// Packs `desc` into the 208-byte GPU uniform layout, padding each column of the 3x3
    /// `gamut_conversion_matrix` to 16 bytes.
    #[must_use]
    pub fn from_desc<L>(desc: &ExternalTextureDescriptor<L>) -> Self {
        let g = desc.gamut_conversion_matrix;
        Self {
            yuv_conversion_matrix: desc.yuv_conversion_matrix,
            gamut_conversion_matrix: [
                g[0], g[1], g[2], 0.0,
                g[3], g[4], g[5], 0.0,
                g[6], g[7], g[8], 0.0,
            ],
            src_transfer_function: desc.src_transfer_function,
            dst_transfer_function: desc.dst_transfer_function,
            sample_transform: desc.sample_transform,
            load_transform: desc.load_transform,
            size: [desc.width, desc.height],
            num_planes: desc.num_planes() as u32,
            _padding: [0; 4],
        }
    }

    /// Identity single-plane parameters used when a regular `TextureView` is bound directly to a
    /// `BindingType::ExternalTexture` layout entry (`size: [0, 0]` queries plane 0 dimensions).
    #[must_use]
    pub fn default_for_texture_view() -> Self {
        Self {
            yuv_conversion_matrix: [
                1.0, 0.0, 0.0, 0.0,
                0.0, 1.0, 0.0, 0.0,
                0.0, 0.0, 1.0, 0.0,
                0.0, 0.0, 0.0, 1.0,
            ],
            gamut_conversion_matrix: [
                1.0, 0.0, 0.0, 0.0,
                0.0, 1.0, 0.0, 0.0,
                0.0, 0.0, 1.0, 0.0,
            ],
            src_transfer_function: ExternalTextureTransferFunction::default(),
            dst_transfer_function: ExternalTextureTransferFunction::default(),
            sample_transform: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
            load_transform: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
            size: [0, 0],
            num_planes: 1,
            _padding: [0; 4],
        }
    }

    /// Raw 208-byte representation suitable for uploading to a uniform buffer.
    #[inline]
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        bytemuck::bytes_of(self)
    }
}