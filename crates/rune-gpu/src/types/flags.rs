//! All 15 `bitflags!` flag sets matching `wgpu-types` 30.0.1 bit layouts.

use super::Backend;

rune_alloc::bitflags! {
    #[repr(transparent)]
    #[derive(Copy, Clone, PartialEq, Eq, Hash)]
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

rune_alloc::bitflags! {
    #[repr(transparent)]
    #[derive(Copy, Clone, PartialEq, Eq, Hash)]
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
            rune_core::env::var(key).and_then(|s| parse_env_bool(&s))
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

/// Parses an environment boolean override: empty/whitespace returns `None`,
/// `0`/`false`/`off`/`no` (ASCII case-insensitive) return `Some(false)`, and any other
/// non-empty value returns `Some(true)`.
pub(crate) fn parse_env_bool(val: &str) -> Option<bool> {
    let trimmed = val.trim();
    if trimmed.is_empty() {
        return None;
    }
    let falsy = trimmed == "0"
        || trimmed.eq_ignore_ascii_case("false")
        || trimmed.eq_ignore_ascii_case("off")
        || trimmed.eq_ignore_ascii_case("no");
    Some(!falsy)
}

rune_alloc::bitflags! {
    #[repr(transparent)]
    #[derive(Copy, Clone, PartialEq, Eq, Hash)]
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
    }
}

rune_alloc::bitflags! {
    #[derive(Copy, Clone, PartialEq, Eq, Hash)]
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

rune_alloc::bitflags! {
    #[repr(transparent)]
    #[derive(Copy, Clone, PartialEq, Eq, Hash)]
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

rune_alloc::bitflags! {
    #[derive(Copy, Clone, PartialEq, Eq, Hash)]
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

rune_alloc::bitflags! {
    #[repr(transparent)]
    #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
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

rune_alloc::bitflags! {
    #[repr(transparent)]
    #[derive(Copy, Clone, PartialEq, Eq, Hash)]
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

rune_alloc::bitflags! {
    #[repr(transparent)]
    #[derive(Copy, Clone, PartialEq, Eq, Hash)]
    pub struct ShaderStages: u32 {
        const NONE = 0;
        const VERTEX = 1 << 0;
        const FRAGMENT = 1 << 1;
        const COMPUTE = 1 << 2;
        const VERTEX_FRAGMENT = Self::VERTEX.bits() | Self::FRAGMENT.bits();
    }
}

rune_alloc::bitflags! {
    #[repr(transparent)]
    #[derive(Copy, Clone, PartialEq, Eq, Hash)]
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

rune_alloc::bitflags! {
    #[repr(transparent)]
    #[derive(Copy, Clone, PartialEq, Eq, Hash)]
    pub struct SurfaceColorSpaces: u32 {
        const SRGB = 1 << 0;
        const EXTENDED_SRGB_LINEAR = 1 << 1;
        const DISPLAY_P3 = 1 << 2;
        const BT2100_PQ = 1 << 3;
        const BT2100_HLG = 1 << 4;
        const EXTENDED_SRGB = 1 << 5;
        const EXTENDED_DISPLAY_P3 = 1 << 6;
        const PASS_THROUGH = 1 << 7;
    }
}

rune_alloc::bitflags! {
    #[derive(Clone, Copy, PartialEq, PartialOrd, Ord, Eq, Hash)]
    pub struct WgslLanguageFeatures: u32 {
        #[allow(non_upper_case_globals)]
        const ReadOnlyAndReadWriteStorageTextures = 1 << 0;
        #[allow(non_upper_case_globals)]
        const Packed4x8IntegerDotProduct = 1 << 1;
        #[allow(non_upper_case_globals)]
        const UnrestrictedPointerParameters = 1 << 2;
        #[allow(non_upper_case_globals)]
        const PointerCompositeAccess = 1 << 3;
    }
}

/// Formats a bitmask body matching `bitflags` 2's `Debug` output (`A | B`, `A | 0x80`, or `0x0`).
pub(super) fn fmt_flags_body(
    f: &mut core::fmt::Formatter<'_>,
    raw: u64,
    iter: impl Iterator<Item = (&'static str, u64)>,
) -> core::fmt::Result {
    let mut written = false;
    let mut remaining = raw;
    for (flag, bits) in iter {
        if written {
            f.write_str(" | ")?;
        }
        f.write_str(flag)?;
        remaining &= !bits;
        written = true;
    }
    if !written || remaining != 0 {
        if written {
            f.write_str(" | ")?;
        }
        write!(f, "{remaining:#x}")?;
    }
    Ok(())
}

macro_rules! impl_flags_debug {
    ($($ty:ident),+ $(,)?) => {
        $(
            impl core::fmt::Debug for $ty {
                fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                    struct Body($ty);
                    impl core::fmt::Debug for Body {
                        fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                            fmt_flags_body(
                                f,
                                u64::from(self.0.bits()),
                                self.0.iter_names().map(|(n, b)| (n, u64::from(b.bits()))),
                            )
                        }
                    }
                    f.debug_tuple(stringify!($ty)).field(&Body(*self)).finish()
                }
            }
        )+
    };
}

impl_flags_debug!(
    Backends,
    InstanceFlags,
    BufferUsages,
    BufferUses,
    TextureUsages,
    TextureUses,
    TextureChannel,
    TextureFormatFeatureFlags,
    ShaderStages,
    ColorWrites,
    SurfaceColorSpaces,
    WgslLanguageFeatures,
);
