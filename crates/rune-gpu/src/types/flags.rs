//! All 15 `bitflags!` flag sets matching `wgpu-types` 30.0.1 bit layouts.

use super::Backend;

bitflags::bitflags! {
    #[repr(transparent)]
    #[derive(Debug, Copy, Clone, PartialEq, Eq, Hash)]
    pub struct Backends: u32 {
        const NOOP = 1 << Backend::Noop as u32;
        const VULKAN = 1 << Backend::Vulkan as u32;
        const GL = 1 << Backend::Gl as u32;
        const METAL = 1 << Backend::Metal as u32;
        const DX12 = 1 << Backend::Dx12 as u32;
        const BROWSER_WEBGPU = 1 << Backend::BrowserWebGpu as u32;
        const PRIMARY = Self::VULKAN.bits()
            | Self::METAL.bits()
            | Self::DX12.bits()
            | Self::BROWSER_WEBGPU.bits();
        const SECONDARY = Self::GL.bits();
    }
}

impl Default for Backends {
    fn default() -> Self {
        Self::all()
    }
}

impl From<Backend> for Backends {
    fn from(backend: Backend) -> Self {
        Self::from_bits(1 << backend as u32).unwrap()
    }
}

impl Backends {
    pub fn from_env() -> Option<Self> {
        let env = rune_core::env::var("WGPU_BACKEND")?;
        Some(Self::from_comma_list(&env))
    }

    pub fn with_env(&self) -> Self {
        Self::from_env().unwrap_or(*self)
    }

    pub fn from_comma_list(string: &str) -> Self {
        let mut backends = Self::empty();
        for backend in string.to_ascii_lowercase().split(',') {
            backends |= match backend.trim() {
                "vulkan" | "vk" => Self::VULKAN,
                "dx12" | "d3d12" => Self::DX12,
                "metal" | "mtl" => Self::METAL,
                "opengl" | "gles" | "gl" => Self::GL,
                "webgpu" => Self::BROWSER_WEBGPU,
                "noop" => Self::NOOP,
                _ => continue,
            };
        }
        backends
    }
}

bitflags::bitflags! {
    #[repr(transparent)]
    #[derive(Debug, Copy, Clone, PartialEq, Eq, Hash)]
    pub struct InstanceFlags: u32 {
        const DEBUG = 1 << 0;
        const VALIDATION = 1 << 1;
        const DISCARD_HAL_LABELS = 1 << 2;
        const ALLOW_UNDERLYING_NONCOMPLIANT_ADAPTER = 1 << 3;
        const GPU_BASED_VALIDATION = 1 << 4;
        const VALIDATION_INDIRECT_CALL = 1 << 5;
        const AUTOMATIC_TIMESTAMP_NORMALIZATION = 1 << 6;
        const STRICT_WEBGPU_COMPLIANCE = 1 << 7;
    }
}

impl Default for InstanceFlags {
    fn default() -> Self {
        Self::from_build_config()
    }
}

impl InstanceFlags {
    #[must_use]
    pub fn debugging() -> Self {
        Self::DEBUG | Self::VALIDATION | Self::VALIDATION_INDIRECT_CALL
    }

    #[must_use]
    pub fn advanced_debugging() -> Self {
        Self::debugging() | Self::GPU_BASED_VALIDATION
    }

    #[must_use]
    pub fn from_build_config() -> Self {
        if cfg!(debug_assertions) {
            Self::debugging()
        } else {
            Self::VALIDATION_INDIRECT_CALL
        }
    }

    #[must_use]
    pub fn from_env_or_default() -> Self {
        Self::default().with_env()
    }

    #[must_use]
    pub fn with_env(mut self) -> Self {
        fn env(key: &str) -> Option<bool> {
            rune_core::env::var(key).map(|s| s != "0")
        }
        if let Some(bit) = env("WGPU_VALIDATION") {
            self.set(Self::VALIDATION, bit);
        }
        if let Some(bit) = env("WGPU_DEBUG") {
            self.set(Self::DEBUG, bit);
        }
        if let Some(bit) = env("WGPU_DISCARD_HAL_LABELS") {
            self.set(Self::DISCARD_HAL_LABELS, bit);
        }
        if let Some(bit) = env("WGPU_ALLOW_UNDERLYING_NONCOMPLIANT_ADAPTER") {
            self.set(Self::ALLOW_UNDERLYING_NONCOMPLIANT_ADAPTER, bit);
        }
        if let Some(bit) = env("WGPU_GPU_BASED_VALIDATION") {
            self.set(Self::GPU_BASED_VALIDATION, bit);
        }
        if let Some(bit) = env("WGPU_VALIDATION_INDIRECT_CALL") {
            self.set(Self::VALIDATION_INDIRECT_CALL, bit);
        }
        if let Some(bit) = env("WGPU_STRICT_WEBGPU_COMPLIANCE") {
            self.set(Self::STRICT_WEBGPU_COMPLIANCE, bit);
        }
        self
    }
}

bitflags::bitflags! {
    #[repr(transparent)]
    #[derive(Debug, Copy, Clone, PartialEq, Eq, Hash)]
    pub struct BufferUsages: u32 {
        const MAP_READ = 1 << 0;
        const MAP_WRITE = 1 << 1;
        const COPY_SRC = 1 << 2;
        const COPY_DST = 1 << 3;
        const INDEX = 1 << 4;
        const VERTEX = 1 << 5;
        const UNIFORM = 1 << 6;
        const STORAGE = 1 << 7;
        const INDIRECT = 1 << 8;
        const QUERY_RESOLVE = 1 << 9;
        const BLAS_INPUT = 1 << 10;
        const TLAS_INPUT = 1 << 11;
    }
}

bitflags::bitflags! {
    #[derive(Debug, Copy, Clone, PartialEq, Eq, Hash)]
    pub struct BufferUses: u16 {
        const MAP_READ = 1 << 0;
        const MAP_WRITE = 1 << 1;
        const COPY_SRC = 1 << 2;
        const COPY_DST = 1 << 3;
        const INDEX = 1 << 4;
        const VERTEX = 1 << 5;
        const UNIFORM = 1 << 6;
        const STORAGE_READ_ONLY = 1 << 7;
        const STORAGE_READ_WRITE = 1 << 8;
        const INDIRECT = 1 << 9;
        const QUERY_RESOLVE = 1 << 10;
        const ACCELERATION_STRUCTURE_SCRATCH = 1 << 11;
        const BOTTOM_LEVEL_ACCELERATION_STRUCTURE_INPUT = 1 << 12;
        const TOP_LEVEL_ACCELERATION_STRUCTURE_INPUT = 1 << 13;
        const ACCELERATION_STRUCTURE_QUERY = 1 << 14;
        const RAY_TRACING_PIPELINE_SHADER_DATA = 1 << 15;
        const INCLUSIVE = Self::MAP_READ.bits()
            | Self::COPY_SRC.bits()
            | Self::INDEX.bits()
            | Self::VERTEX.bits()
            | Self::UNIFORM.bits()
            | Self::STORAGE_READ_ONLY.bits()
            | Self::INDIRECT.bits()
            | Self::BOTTOM_LEVEL_ACCELERATION_STRUCTURE_INPUT.bits()
            | Self::TOP_LEVEL_ACCELERATION_STRUCTURE_INPUT.bits()
            | Self::RAY_TRACING_PIPELINE_SHADER_DATA.bits();
        const EXCLUSIVE = Self::MAP_WRITE.bits()
            | Self::COPY_DST.bits()
            | Self::STORAGE_READ_WRITE.bits()
            | Self::ACCELERATION_STRUCTURE_SCRATCH.bits();
    }
}

bitflags::bitflags! {
    #[repr(transparent)]
    #[derive(Debug, Copy, Clone, PartialEq, Eq, Hash)]
    pub struct TextureUsages: u32 {
        const COPY_SRC = 1 << 0;
        const COPY_DST = 1 << 1;
        const TEXTURE_BINDING = 1 << 2;
        const STORAGE_BINDING = 1 << 3;
        const RENDER_ATTACHMENT = 1 << 4;
        const TRANSIENT_ATTACHMENT = 1 << 5;
        const STORAGE_ATOMIC = 1 << 16;
    }
}

bitflags::bitflags! {
    #[derive(Debug, Copy, Clone, PartialEq, Eq, Hash)]
    pub struct TextureUses: u16 {
        const UNINITIALIZED = 1 << 0;
        const PRESENT = 1 << 1;
        const COPY_SRC = 1 << 2;
        const COPY_DST = 1 << 3;
        const RESOURCE = 1 << 4;
        const COLOR_TARGET = 1 << 5;
        const DEPTH_STENCIL_READ = 1 << 6;
        const DEPTH_STENCIL_WRITE = 1 << 7;
        const STORAGE_READ_ONLY = 1 << 8;
        const STORAGE_WRITE_ONLY = 1 << 9;
        const STORAGE_READ_WRITE = 1 << 10;
        const STORAGE_ATOMIC = 1 << 11;
        const TRANSIENT = 1 << 12;
        const INCLUSIVE = Self::COPY_SRC.bits()
            | Self::RESOURCE.bits()
            | Self::DEPTH_STENCIL_READ.bits()
            | Self::STORAGE_READ_ONLY.bits();
        const EXCLUSIVE = Self::COPY_DST.bits()
            | Self::COLOR_TARGET.bits()
            | Self::DEPTH_STENCIL_WRITE.bits()
            | Self::STORAGE_WRITE_ONLY.bits()
            | Self::STORAGE_READ_WRITE.bits()
            | Self::STORAGE_ATOMIC.bits()
            | Self::PRESENT.bits();
        const COMPLEX = 1 << 13;
        const UNKNOWN = 1 << 14;
    }
}

bitflags::bitflags! {
    #[repr(transparent)]
    #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
    pub struct TextureChannel: u16 {
        const RED = 1 << 0;
        const GREEN = 1 << 1;
        const BLUE = 1 << 2;
        const ALPHA = 1 << 3;
        const STENCIL = 1 << 4;
        const DEPTH = 1 << 5;
        const LUMINANCE = 1 << 6;
        const CHROMINANCE_BLUE = 1 << 7;
        const CHROMINANCE_RED = 1 << 8;
        const RG = Self::RED.bits() | Self::GREEN.bits();
        const RGB = Self::RG.bits() | Self::BLUE.bits();
        const RGBA = Self::RGB.bits() | Self::ALPHA.bits();
        const DEPTH_STENCIL = Self::DEPTH.bits() | Self::STENCIL.bits();
        const LUMINANCE_CHROMINANCE =
            Self::LUMINANCE.bits() | Self::CHROMINANCE_BLUE.bits() | Self::CHROMINANCE_RED.bits();
    }
}

bitflags::bitflags! {
    #[repr(transparent)]
    #[derive(Debug, Copy, Clone, PartialEq, Eq, Hash)]
    pub struct TextureFormatFeatureFlags: u32 {
        const FILTERABLE = 1 << 0;
        const MULTISAMPLE_X2 = 1 << 1;
        const MULTISAMPLE_X4 = 1 << 2;
        const MULTISAMPLE_X8 = 1 << 3;
        const MULTISAMPLE_X16 = 1 << 4;
        const MULTISAMPLE_RESOLVE = 1 << 5;
        const STORAGE_READ_ONLY = 1 << 6;
        const STORAGE_WRITE_ONLY = 1 << 7;
        const STORAGE_READ_WRITE = 1 << 8;
        const STORAGE_ATOMIC = 1 << 9;
        const BLENDABLE = 1 << 10;
    }
}

impl TextureFormatFeatureFlags {
    #[must_use]
    pub fn sample_count_supported(&self, count: u32) -> bool {
        match count {
            1 => true,
            2 => self.contains(Self::MULTISAMPLE_X2),
            4 => self.contains(Self::MULTISAMPLE_X4),
            8 => self.contains(Self::MULTISAMPLE_X8),
            16 => self.contains(Self::MULTISAMPLE_X16),
            _ => false,
        }
    }

    #[must_use]
    pub fn supported_sample_counts(&self) -> Vec<u32> {
        [1, 2, 4, 8, 16]
            .into_iter()
            .filter(|&sc| self.sample_count_supported(sc))
            .collect()
    }
}

bitflags::bitflags! {
    #[repr(transparent)]
    #[derive(Debug, Copy, Clone, PartialEq, Eq, Hash)]
    pub struct ShaderStages: u32 {
        const NONE = 0;
        const VERTEX = 1 << 0;
        const FRAGMENT = 1 << 1;
        const COMPUTE = 1 << 2;
        const VERTEX_FRAGMENT = Self::VERTEX.bits() | Self::FRAGMENT.bits();
        const TASK = 1 << 3;
        const MESH = 1 << 4;
        const RAY_GENERATION = 1 << 5;
        const ANY_HIT = 1 << 6;
        const CLOSEST_HIT = 1 << 7;
        const MISS = 1 << 8;
    }
}

bitflags::bitflags! {
    #[repr(transparent)]
    #[derive(Debug, Copy, Clone, PartialEq, Eq, Hash)]
    pub struct ColorWrites: u32 {
        const RED = 1 << 0;
        const GREEN = 1 << 1;
        const BLUE = 1 << 2;
        const ALPHA = 1 << 3;
        const COLOR = Self::RED.bits() | Self::GREEN.bits() | Self::BLUE.bits();
        const ALL = Self::RED.bits() | Self::GREEN.bits() | Self::BLUE.bits() | Self::ALPHA.bits();
    }
}

impl Default for ColorWrites {
    fn default() -> Self {
        Self::ALL
    }
}

bitflags::bitflags! {
    #[derive(Debug, Copy, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
    pub struct DownlevelFlags: u32 {
        const COMPUTE_SHADERS = 1 << 0;
        const FRAGMENT_WRITABLE_STORAGE = 1 << 1;
        const INDIRECT_EXECUTION = 1 << 2;
        const BASE_VERTEX = 1 << 3;
        const READ_ONLY_DEPTH_STENCIL = 1 << 4;
        const NON_POWER_OF_TWO_MIPMAPPED_TEXTURES = 1 << 5;
        const CUBE_ARRAY_TEXTURES = 1 << 6;
        const COMPARISON_SAMPLERS = 1 << 7;
        const INDEPENDENT_BLEND = 1 << 8;
        const VERTEX_STORAGE = 1 << 9;
        const ANISOTROPIC_FILTERING = 1 << 10;
        const FRAGMENT_STORAGE = 1 << 11;
        const MULTISAMPLED_SHADING = 1 << 12;
        const DEPTH_TEXTURE_AND_BUFFER_COPIES = 1 << 13;
        const WEBGPU_TEXTURE_FORMAT_SUPPORT = 1 << 14;
        const BUFFER_BINDINGS_NOT_16_BYTE_ALIGNED = 1 << 15;
        const UNRESTRICTED_INDEX_BUFFER = 1 << 16;
        const FULL_DRAW_INDEX_UINT32 = 1 << 17;
        const DEPTH_BIAS_CLAMP = 1 << 18;
        const VIEW_FORMATS = 1 << 19;
        const UNRESTRICTED_EXTERNAL_TEXTURE_COPIES = 1 << 20;
        const SURFACE_VIEW_FORMATS = 1 << 21;
        const NONBLOCKING_QUERY_RESOLVE = 1 << 22;
        const SHADER_F16_IN_F32 = 1 << 23;
        const MSL2_1 = 1 << 24;
        const TEXTURE_COMPRESSION = 1 << 25;
    }
}

impl DownlevelFlags {
    #[must_use]
    pub const fn compliant() -> Self {
        Self::from_bits_truncate(Self::all().bits() & !Self::ANISOTROPIC_FILTERING.bits())
    }
}

bitflags::bitflags! {
    #[repr(transparent)]
    #[derive(Debug, Copy, Clone, PartialEq, Eq, Hash)]
    pub struct PipelineStatisticsTypes: u8 {
        const VERTEX_SHADER_INVOCATIONS = 1 << 0;
        const CLIPPER_INVOCATIONS = 1 << 1;
        const CLIPPER_PRIMITIVES_OUT = 1 << 2;
        const FRAGMENT_SHADER_INVOCATIONS = 1 << 3;
        const COMPUTE_SHADER_INVOCATIONS = 1 << 4;
    }
}

bitflags::bitflags! {
    #[repr(transparent)]
    #[derive(Debug, Copy, Clone, PartialEq, Eq, Hash)]
    pub struct SurfaceColorSpaces: u32 {
        const SRGB = 1 << 0;
        const EXTENDED_SRGB_LINEAR = 1 << 1;
        const DISPLAY_P3 = 1 << 2;
        const BT2100_PQ = 1 << 3;
        const BT2100_HLG = 1 << 4;
        const EXTENDED_SRGB = 1 << 5;
        const EXTENDED_DISPLAY_P3 = 1 << 6;
    }
}

bitflags::bitflags! {
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    pub struct AccelerationStructureFlags: u8 {
        const ALLOW_UPDATE = 1 << 0;
        const ALLOW_COMPACTION = 1 << 1;
        const PREFER_FAST_TRACE = 1 << 2;
        const PREFER_FAST_BUILD = 1 << 3;
        const LOW_MEMORY = 1 << 4;
        const USE_TRANSFORM = 1 << 5;
        const ALLOW_RAY_HIT_VERTEX_RETURN = 1 << 6;
    }
}

bitflags::bitflags! {
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    pub struct AccelerationStructureGeometryFlags: u8 {
        const OPAQUE = 1 << 0;
        const NO_DUPLICATE_ANY_HIT_INVOCATION = 1 << 1;
    }
}

bitflags::bitflags! {
    #[derive(Debug, Clone, Copy, PartialEq, PartialOrd, Ord, Eq, Hash)]
    pub struct WgslLanguageFeatures: u32 {
        const ReadOnlyAndReadWriteStorageTextures = 1 << 0;
        const Packed4x8IntegerDotProduct = 1 << 1;
        const UnrestrictedPointerParameters = 1 << 2;
        const PointerCompositeAccess = 1 << 3;
    }
}
