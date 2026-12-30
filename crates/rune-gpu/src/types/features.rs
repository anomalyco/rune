//! GPU feature flags supported across Rune's direct GPU backends.

rune_alloc::bitflags! {
    #[repr(transparent)]
    #[derive(Copy, Clone, Default, PartialEq, Eq, Hash)]
    pub struct Features: u64 {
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
        const TEXTURE_FORMAT_16BIT_NORM = 1 << 18;
        const TEXTURE_COMPRESSION_ASTC_HDR = 1 << 19;
        const TIMESTAMP_QUERY_INSIDE_ENCODERS = 1 << 20;
        const TIMESTAMP_QUERY_INSIDE_PASSES = 1 << 21;
        const POLYGON_MODE_LINE = 1 << 22;
        const POLYGON_MODE_POINT = 1 << 23;
        const CLEAR_TEXTURE = 1 << 24;
        const MULTIVIEW = 1 << 25;
        const VERTEX_ATTRIBUTE_64BIT = 1 << 26;
        const TEXTURE_FORMAT_NV12 = 1 << 27;
        const TEXTURE_FORMAT_P010 = 1 << 28;
        const EXTERNAL_TEXTURE = 1 << 29;
        const SUBGROUP = 1 << 30;
        const PIPELINE_CACHE = 1 << 31;
        const VULKAN_EXTERNAL_MEMORY_DMA_BUF = 1 << 32;
        const EXPERIMENTAL_MESH_SHADER = 1 << 33;
        const TEXTURE_INT64_ATOMIC = 1 << 34;
        const TEXTURE_FORMAT_AYUV = 1 << 35;
        const TEXTURE_FORMAT_Y410 = 1 << 36;
        const SHADER_F16_ARITHMETIC = 1 << 37;
        const TEXTURE_ADAPTER_SPECIFIC_FORMAT_FEATURES = 1 << 38;
        const MULTISAMPLE_ARRAY = 1 << 39;
        const VULKAN_FRAGMENT_DENSITY_MAP = 1 << 40;
        const TEXTURE_BINDING_ARRAY = 1 << 41;
        const SAMPLED_TEXTURE_AND_STORAGE_BUFFER_ARRAY_NON_UNIFORM_INDEXING = 1 << 42;
        const MULTI_DRAW_INDIRECT_COUNT = 1 << 43;
    }
}

impl Features {
    #[must_use]
    pub const fn all_webgpu_mask() -> Self {
        Self::from_bits_truncate((1 << 18) - 1)
    }

    #[must_use]
    pub const fn all_wgpu_mask() -> Self {
        Self::from_bits_truncate(Self::all().bits() & !Self::all_webgpu_mask().bits())
    }

    #[must_use]
    pub const fn all_experimental_mask() -> Self {
        Self::EXPERIMENTAL_MESH_SHADER
    }
}

impl core::fmt::Debug for Features {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        struct Body(Features);
        impl core::fmt::Debug for Body {
            fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                super::flags::fmt_flags_body(
                    f,
                    self.0.bits(),
                    self.0.iter_names().map(|(n, b)| (n, b.bits())),
                )
            }
        }
        f.debug_tuple("Features").field(&Body(*self)).finish()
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
