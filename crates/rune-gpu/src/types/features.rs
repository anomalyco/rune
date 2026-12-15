//! GPU feature flags (`FeaturesWebGPU`, `FeaturesWGPU`, and composite `Features`) matching
//! `wgpu-types` 30.0.1 bit assignments.

use core::ops::{
    BitAnd, BitAndAssign, BitOr, BitOrAssign, BitXor, BitXorAssign, Not, Sub, SubAssign,
};

use super::VertexFormat;

bitflags::bitflags! {
    #[repr(transparent)]
    #[derive(Debug, Copy, Clone, Default, PartialEq, Eq, Hash)]
    pub struct FeaturesWebGPU: u64 {
        const DEPTH_CLIP_CONTROL = 1 << 0;
        const DEPTH32FLOAT_STENCIL8 = 1 << 1;
        const TEXTURE_COMPRESSION_BC = 1 << 2;
        const TEXTURE_COMPRESSION_BC_SLICED_3D = 1 << 3;
        const TEXTURE_COMPRESSION_ETC2 = 1 << 4;
        const TEXTURE_COMPRESSION_ASTC = 1 << 5;
        const TEXTURE_COMPRESSION_ASTC_SLICED_3D = 1 << 6;
        const TIMESTAMP_QUERY = 1 << 7;
        const INDIRECT_FIRST_INSTANCE = 1 << 8;
        const SHADER_F16 = 1 << 9;
        const RG11B10UFLOAT_RENDERABLE = 1 << 10;
        const BGRA8UNORM_STORAGE = 1 << 11;
        const FLOAT32_FILTERABLE = 1 << 12;
        const FLOAT32_BLENDABLE = 1 << 13;
        const DUAL_SOURCE_BLENDING = 1 << 14;
        const CLIP_DISTANCES = 1 << 15;
        const IMMEDIATES = 1 << 16;
        const PRIMITIVE_INDEX = 1 << 17;
    }
}

bitflags::bitflags! {
    #[repr(transparent)]
    #[derive(Debug, Copy, Clone, Default, PartialEq, Eq, Hash)]
    pub struct FeaturesWGPU: u64 {
        const SHADER_FLOAT32_ATOMIC = 1 << 0;
        const TEXTURE_FORMAT_16BIT_NORM = 1 << 1;
        const TEXTURE_COMPRESSION_ASTC_HDR = 1 << 2;
        const TEXTURE_ADAPTER_SPECIFIC_FORMAT_FEATURES = 1 << 3;
        const PIPELINE_STATISTICS_QUERY = 1 << 4;
        const TIMESTAMP_QUERY_INSIDE_ENCODERS = 1 << 5;
        const TIMESTAMP_QUERY_INSIDE_PASSES = 1 << 6;
        const MAPPABLE_PRIMARY_BUFFERS = 1 << 7;
        const TEXTURE_BINDING_ARRAY = 1 << 8;
        const BUFFER_BINDING_ARRAY = 1 << 9;
        const STORAGE_RESOURCE_BINDING_ARRAY = 1 << 10;
        const SAMPLED_TEXTURE_AND_STORAGE_BUFFER_ARRAY_NON_UNIFORM_INDEXING = 1 << 11;
        const STORAGE_TEXTURE_ARRAY_NON_UNIFORM_INDEXING = 1 << 12;
        const PARTIALLY_BOUND_BINDING_ARRAY = 1 << 13;
        const MULTI_DRAW_INDIRECT_COUNT = 1 << 15;
        const ADDRESS_MODE_CLAMP_TO_ZERO = 1 << 17;
        const ADDRESS_MODE_CLAMP_TO_BORDER = 1 << 18;
        const POLYGON_MODE_LINE = 1 << 19;
        const POLYGON_MODE_POINT = 1 << 20;
        const CONSERVATIVE_RASTERIZATION = 1 << 21;
        const VERTEX_WRITABLE_STORAGE = 1 << 22;
        const CLEAR_TEXTURE = 1 << 23;
        const EXPERIMENTAL_RAY_TRACING_PIPELINES = 1 << 24;
        const MULTIVIEW = 1 << 26;
        const VERTEX_ATTRIBUTE_64BIT = 1 << 27;
        const TEXTURE_ATOMIC = 1 << 28;
        const TEXTURE_FORMAT_NV12 = 1 << 29;
        const TEXTURE_FORMAT_P010 = 1 << 30;
        const EXTERNAL_TEXTURE = 1 << 31;
        const EXPERIMENTAL_RAY_QUERY = 1 << 32;
        const SHADER_F64 = 1 << 33;
        const SHADER_I16 = 1 << 34;
        const VULKAN_EXTERNAL_MEMORY_FD = 1 << 35;
        const SHADER_EARLY_DEPTH_TEST = 1 << 36;
        const SHADER_INT64 = 1 << 37;
        const SUBGROUP = 1 << 38;
        const SUBGROUP_VERTEX = 1 << 39;
        const SUBGROUP_BARRIER = 1 << 40;
        const PIPELINE_CACHE = 1 << 41;
        const SHADER_INT64_ATOMIC_MIN_MAX = 1 << 42;
        const SHADER_INT64_ATOMIC_ALL_OPS = 1 << 43;
        const VULKAN_GOOGLE_DISPLAY_TIMING = 1 << 44;
        const VULKAN_EXTERNAL_MEMORY_WIN32 = 1 << 45;
        const TEXTURE_INT64_ATOMIC = 1 << 46;
        const UNIFORM_BUFFER_BINDING_ARRAYS = 1 << 47;
        const EXPERIMENTAL_MESH_SHADER = 1 << 48;
        const EXPERIMENTAL_RAY_HIT_VERTEX_RETURN = 1 << 49;
        const EXPERIMENTAL_MESH_SHADER_MULTIVIEW = 1 << 50;
        const EXTENDED_ACCELERATION_STRUCTURE_VERTEX_FORMATS = 1 << 51;
        const PASSTHROUGH_SHADERS = 1 << 52;
        const SHADER_BARYCENTRICS = 1 << 53;
        const SELECTIVE_MULTIVIEW = 1 << 54;
        const EXPERIMENTAL_MESH_SHADER_POINTS = 1 << 55;
        const MULTISAMPLE_ARRAY = 1 << 56;
        const EXPERIMENTAL_COOPERATIVE_MATRIX = 1 << 57;
        const SHADER_PER_VERTEX = 1 << 58;
        const SHADER_DRAW_INDEX = 1 << 59;
        const ACCELERATION_STRUCTURE_BINDING_ARRAY = 1 << 60;
        const MEMORY_DECORATION_COHERENT = 1 << 61;
        const MEMORY_DECORATION_VOLATILE = 1 << 62;
        const VULKAN_EXTERNAL_MEMORY_DMA_BUF = 1 << 63;
    }
}

/// Composite 128-bit GPU feature mask matching `wgpu_types::Features`.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Features {
    pub features_wgpu: FeaturesWGPU,
    pub features_webgpu: FeaturesWebGPU,
}

macro_rules! feature_consts {
    (webgpu: [$($w:ident),* $(,)?], wgpu: [$($n:ident),* $(,)?]) => {
        impl Features {
            $(pub const $w: Self = Self { features_wgpu: FeaturesWGPU::empty(), features_webgpu: FeaturesWebGPU::$w };)*
            $(pub const $n: Self = Self { features_wgpu: FeaturesWGPU::$n, features_webgpu: FeaturesWebGPU::empty() };)*
        }
    };
}

feature_consts!(
    webgpu: [
        DEPTH_CLIP_CONTROL,
        DEPTH32FLOAT_STENCIL8,
        TEXTURE_COMPRESSION_BC,
        TEXTURE_COMPRESSION_BC_SLICED_3D,
        TEXTURE_COMPRESSION_ETC2,
        TEXTURE_COMPRESSION_ASTC,
        TEXTURE_COMPRESSION_ASTC_SLICED_3D,
        TIMESTAMP_QUERY,
        INDIRECT_FIRST_INSTANCE,
        SHADER_F16,
        RG11B10UFLOAT_RENDERABLE,
        BGRA8UNORM_STORAGE,
        FLOAT32_FILTERABLE,
        FLOAT32_BLENDABLE,
        DUAL_SOURCE_BLENDING,
        CLIP_DISTANCES,
        IMMEDIATES,
        PRIMITIVE_INDEX,
    ],
    wgpu: [
        SHADER_FLOAT32_ATOMIC,
        TEXTURE_FORMAT_16BIT_NORM,
        TEXTURE_COMPRESSION_ASTC_HDR,
        TEXTURE_ADAPTER_SPECIFIC_FORMAT_FEATURES,
        PIPELINE_STATISTICS_QUERY,
        TIMESTAMP_QUERY_INSIDE_ENCODERS,
        TIMESTAMP_QUERY_INSIDE_PASSES,
        MAPPABLE_PRIMARY_BUFFERS,
        TEXTURE_BINDING_ARRAY,
        BUFFER_BINDING_ARRAY,
        STORAGE_RESOURCE_BINDING_ARRAY,
        SAMPLED_TEXTURE_AND_STORAGE_BUFFER_ARRAY_NON_UNIFORM_INDEXING,
        STORAGE_TEXTURE_ARRAY_NON_UNIFORM_INDEXING,
        PARTIALLY_BOUND_BINDING_ARRAY,
        MULTI_DRAW_INDIRECT_COUNT,
        ADDRESS_MODE_CLAMP_TO_ZERO,
        ADDRESS_MODE_CLAMP_TO_BORDER,
        POLYGON_MODE_LINE,
        POLYGON_MODE_POINT,
        CONSERVATIVE_RASTERIZATION,
        VERTEX_WRITABLE_STORAGE,
        CLEAR_TEXTURE,
        EXPERIMENTAL_RAY_TRACING_PIPELINES,
        MULTIVIEW,
        VERTEX_ATTRIBUTE_64BIT,
        TEXTURE_ATOMIC,
        TEXTURE_FORMAT_NV12,
        TEXTURE_FORMAT_P010,
        EXTERNAL_TEXTURE,
        EXPERIMENTAL_RAY_QUERY,
        SHADER_F64,
        SHADER_I16,
        VULKAN_EXTERNAL_MEMORY_FD,
        SHADER_EARLY_DEPTH_TEST,
        SHADER_INT64,
        SUBGROUP,
        SUBGROUP_VERTEX,
        SUBGROUP_BARRIER,
        PIPELINE_CACHE,
        SHADER_INT64_ATOMIC_MIN_MAX,
        SHADER_INT64_ATOMIC_ALL_OPS,
        VULKAN_GOOGLE_DISPLAY_TIMING,
        VULKAN_EXTERNAL_MEMORY_WIN32,
        TEXTURE_INT64_ATOMIC,
        UNIFORM_BUFFER_BINDING_ARRAYS,
        EXPERIMENTAL_MESH_SHADER,
        EXPERIMENTAL_RAY_HIT_VERTEX_RETURN,
        EXPERIMENTAL_MESH_SHADER_MULTIVIEW,
        EXTENDED_ACCELERATION_STRUCTURE_VERTEX_FORMATS,
        PASSTHROUGH_SHADERS,
        SHADER_BARYCENTRICS,
        SELECTIVE_MULTIVIEW,
        EXPERIMENTAL_MESH_SHADER_POINTS,
        MULTISAMPLE_ARRAY,
        EXPERIMENTAL_COOPERATIVE_MATRIX,
        SHADER_PER_VERTEX,
        SHADER_DRAW_INDEX,
        ACCELERATION_STRUCTURE_BINDING_ARRAY,
        MEMORY_DECORATION_COHERENT,
        MEMORY_DECORATION_VOLATILE,
        VULKAN_EXTERNAL_MEMORY_DMA_BUF,
    ]
);

/// Raw 128-bit feature bit storage (`[wgpu_bits, webgpu_bits]`) matching `wgpu_types::FeatureBits`.
#[derive(Default, Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct FeatureBits(pub [u64; 2]);

impl Features {
    #[must_use]
    pub const fn empty() -> Self {
        Self {
            features_wgpu: FeaturesWGPU::empty(),
            features_webgpu: FeaturesWebGPU::empty(),
        }
    }

    #[must_use]
    pub const fn all() -> Self {
        Self {
            features_wgpu: FeaturesWGPU::all(),
            features_webgpu: FeaturesWebGPU::all(),
        }
    }

    #[must_use]
    pub const fn bits(&self) -> FeatureBits {
        FeatureBits([self.features_wgpu.bits(), self.features_webgpu.bits()])
    }

    #[must_use]
    pub const fn from_bits(bits: FeatureBits) -> Option<Self> {
        let Some(features_wgpu) = FeaturesWGPU::from_bits(bits.0[0]) else {
            return None;
        };
        let Some(features_webgpu) = FeaturesWebGPU::from_bits(bits.0[1]) else {
            return None;
        };
        Some(Self {
            features_wgpu,
            features_webgpu,
        })
    }

    #[must_use]
    pub const fn from_bits_truncate(bits: FeatureBits) -> Self {
        Self {
            features_wgpu: FeaturesWGPU::from_bits_truncate(bits.0[0]),
            features_webgpu: FeaturesWebGPU::from_bits_truncate(bits.0[1]),
        }
    }

    #[must_use]
    pub const fn from_bits_retain(bits: FeatureBits) -> Self {
        Self {
            features_wgpu: FeaturesWGPU::from_bits_retain(bits.0[0]),
            features_webgpu: FeaturesWebGPU::from_bits_retain(bits.0[1]),
        }
    }

    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.features_wgpu.is_empty() && self.features_webgpu.is_empty()
    }

    #[must_use]
    pub const fn is_all(&self) -> bool {
        self.features_wgpu.is_all() && self.features_webgpu.is_all()
    }

    #[must_use]
    pub const fn complement(self) -> Self {
        Self {
            features_wgpu: self.features_wgpu.complement(),
            features_webgpu: self.features_webgpu.complement(),
        }
    }

    #[must_use]
    pub const fn contains(&self, other: Self) -> bool {
        self.features_wgpu.contains(other.features_wgpu)
            && self.features_webgpu.contains(other.features_webgpu)
    }

    #[must_use]
    pub const fn intersects(&self, other: Self) -> bool {
        self.features_wgpu.intersects(other.features_wgpu)
            || self.features_webgpu.intersects(other.features_webgpu)
    }

    pub fn insert(&mut self, other: Self) {
        self.features_wgpu.insert(other.features_wgpu);
        self.features_webgpu.insert(other.features_webgpu);
    }

    pub fn remove(&mut self, other: Self) {
        self.features_wgpu.remove(other.features_wgpu);
        self.features_webgpu.remove(other.features_webgpu);
    }

    pub fn toggle(&mut self, other: Self) {
        self.features_wgpu.toggle(other.features_wgpu);
        self.features_webgpu.toggle(other.features_webgpu);
    }

    pub fn set(&mut self, other: Self, value: bool) {
        self.features_wgpu.set(other.features_wgpu, value);
        self.features_webgpu.set(other.features_webgpu, value);
    }

    #[must_use]
    pub const fn union(self, other: Self) -> Self {
        Self {
            features_wgpu: self.features_wgpu.union(other.features_wgpu),
            features_webgpu: self.features_webgpu.union(other.features_webgpu),
        }
    }

    #[must_use]
    pub const fn intersection(self, other: Self) -> Self {
        Self {
            features_wgpu: self.features_wgpu.intersection(other.features_wgpu),
            features_webgpu: self.features_webgpu.intersection(other.features_webgpu),
        }
    }

    #[must_use]
    pub const fn difference(self, other: Self) -> Self {
        Self {
            features_wgpu: self.features_wgpu.difference(other.features_wgpu),
            features_webgpu: self.features_webgpu.difference(other.features_webgpu),
        }
    }

    #[must_use]
    pub const fn symmetric_difference(self, other: Self) -> Self {
        Self {
            features_wgpu: self.features_wgpu.symmetric_difference(other.features_wgpu),
            features_webgpu: self
                .features_webgpu
                .symmetric_difference(other.features_webgpu),
        }
    }

    pub fn iter(&self) -> impl Iterator<Item = Self> + '_ {
        self.features_wgpu
            .iter()
            .map(|f| Self {
                features_wgpu: f,
                features_webgpu: FeaturesWebGPU::empty(),
            })
            .chain(self.features_webgpu.iter().map(|f| Self {
                features_wgpu: FeaturesWGPU::empty(),
                features_webgpu: f,
            }))
    }

    pub fn iter_names(&self) -> impl Iterator<Item = (&'static str, Self)> + '_ {
        self.features_wgpu
            .iter_names()
            .map(|(name, f)| {
                (
                    name,
                    Self {
                        features_wgpu: f,
                        features_webgpu: FeaturesWebGPU::empty(),
                    },
                )
            })
            .chain(self.features_webgpu.iter_names().map(|(name, f)| {
                (
                    name,
                    Self {
                        features_wgpu: FeaturesWGPU::empty(),
                        features_webgpu: f,
                    },
                )
            }))
    }

    #[must_use]
    pub const fn all_webgpu_mask() -> Self {
        Self {
            features_wgpu: FeaturesWGPU::empty(),
            features_webgpu: FeaturesWebGPU::all(),
        }
    }

    #[must_use]
    pub const fn all_native_mask() -> Self {
        Self {
            features_wgpu: FeaturesWGPU::all(),
            features_webgpu: FeaturesWebGPU::empty(),
        }
    }

    #[must_use]
    pub const fn all_experimental_mask() -> Self {
        Self {
            features_wgpu: FeaturesWGPU::from_bits_truncate(
                FeaturesWGPU::EXPERIMENTAL_MESH_SHADER.bits()
                    | FeaturesWGPU::EXPERIMENTAL_MESH_SHADER_MULTIVIEW.bits()
                    | FeaturesWGPU::EXPERIMENTAL_MESH_SHADER_POINTS.bits()
                    | FeaturesWGPU::EXPERIMENTAL_RAY_QUERY.bits()
                    | FeaturesWGPU::EXPERIMENTAL_RAY_HIT_VERTEX_RETURN.bits()
                    | FeaturesWGPU::EXPERIMENTAL_COOPERATIVE_MATRIX.bits()
                    | FeaturesWGPU::EXPERIMENTAL_RAY_TRACING_PIPELINES.bits(),
            ),
            features_webgpu: FeaturesWebGPU::empty(),
        }
    }

    #[must_use]
    pub fn allowed_vertex_formats_for_blas(&self) -> Vec<VertexFormat> {
        let mut formats = Vec::new();
        if self.intersects(Self::EXPERIMENTAL_RAY_QUERY | Self::EXPERIMENTAL_RAY_TRACING_PIPELINES)
        {
            formats.push(VertexFormat::Float32x3);
        }
        if self.contains(Self::EXTENDED_ACCELERATION_STRUCTURE_VERTEX_FORMATS) {
            formats.extend([
                VertexFormat::Float32x2,
                VertexFormat::Float16x2,
                VertexFormat::Float16x4,
                VertexFormat::Snorm16x2,
                VertexFormat::Snorm16x4,
            ]);
        }
        formats
    }
}

impl BitOr for Features {
    type Output = Self;
    #[inline]
    fn bitor(self, rhs: Self) -> Self {
        self.union(rhs)
    }
}
impl BitOrAssign for Features {
    #[inline]
    fn bitor_assign(&mut self, rhs: Self) {
        *self = self.union(rhs);
    }
}
impl BitAnd for Features {
    type Output = Self;
    #[inline]
    fn bitand(self, rhs: Self) -> Self {
        self.intersection(rhs)
    }
}
impl BitAndAssign for Features {
    #[inline]
    fn bitand_assign(&mut self, rhs: Self) {
        *self = self.intersection(rhs);
    }
}
impl Sub for Features {
    type Output = Self;
    #[inline]
    fn sub(self, rhs: Self) -> Self {
        self.difference(rhs)
    }
}
impl SubAssign for Features {
    #[inline]
    fn sub_assign(&mut self, rhs: Self) {
        *self = self.difference(rhs);
    }
}
impl BitXor for Features {
    type Output = Self;
    #[inline]
    fn bitxor(self, rhs: Self) -> Self {
        Self {
            features_wgpu: self.features_wgpu ^ rhs.features_wgpu,
            features_webgpu: self.features_webgpu ^ rhs.features_webgpu,
        }
    }
}
impl BitXorAssign for Features {
    #[inline]
    fn bitxor_assign(&mut self, rhs: Self) {
        self.features_wgpu ^= rhs.features_wgpu;
        self.features_webgpu ^= rhs.features_webgpu;
    }
}
impl core::fmt::Display for Features {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let mut iter = self.iter_names();
        let mut next = iter.next();
        while let Some((name, _)) = next {
            f.write_str(name)?;
            next = iter.next();
            if next.is_some() {
                f.write_str(" | ")?;
            }
        }
        Ok(())
    }
}

impl Not for Features {
    type Output = Self;
    #[inline]
    fn not(self) -> Self {
        Self {
            features_wgpu: !self.features_wgpu,
            features_webgpu: !self.features_webgpu,
        }
    }
}
