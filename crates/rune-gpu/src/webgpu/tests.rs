//! Native-testable unit tests for WebGPU descriptor conversions, feature/limit intersection,
//! monotonic device identity, HDR surface tone-mapping, and UTF-16 -> UTF-8 compilation spans.

use super::*;
use crate::types::{
    AddressMode, AstcBlock, AstcChannel, BlendFactor, BlendOperation, BufferBindingType,
    CompareFunction, CompositeAlphaMode, ErrorFilter, Face, Features, FilterMode, FrontFace,
    IndexFormat, Limits, MipmapFilterMode, PowerPreference, PredefinedColorSpace,
    PrimitiveTopology, QueryType, SamplerBindingType, StencilOperation, StorageTextureAccess,
    StoreOp, SurfaceColorSpace, TextureAspect, TextureDimension, TextureFormat, TextureSampleType,
    TextureViewDimension, VertexFormat, VertexStepMode,
};

#[test]
fn device_identity_is_strictly_monotonic_non_zero() {
    let a = next_device_identity();
    let b = next_device_identity();
    let c = next_device_identity();
    assert!(a.get() < b.get());
    assert!(b.get() < c.get());
}

#[test]
fn utf16_to_utf8_compilation_span_handles_ascii_multibyte_and_surrogate_pairs() {
    // Line 1: "// 😀 ok\n" -> "// " (3 bytes, 3 u16), "😀" (4 bytes, 2 u16), " ok\n" (4 bytes, 4 u16)
    // Line 2: "fn 中文() {}" -> "fn " (3 bytes, 3 u16), "中" (3 bytes, 1 u16), "文" (3 bytes, 1 u16)
    let src = "// 😀 ok\nfn 中文() {}";
    // Start of "ok" is after "// " (3) + "😀" (2 u16) + " " (1) = utf16 offset 6 -> byte 8.
    assert_eq!(utf16_offset_to_utf8_byte(src, 0), 0);
    assert_eq!(utf16_offset_to_utf8_byte(src, 3), 3);
    assert_eq!(utf16_offset_to_utf8_byte(src, 5), 7);
    assert_eq!(utf16_offset_to_utf8_byte(src, 6), 8);
    // Start of line 2 "fn": utf16 offset 9 -> byte 11.
    assert_eq!(utf16_offset_to_utf8_byte(src, 9), 11);
    // Out-of-bounds clamps cleanly to source.len().
    assert_eq!(utf16_offset_to_utf8_byte(src, 9999), src.len() as u32);

    // Highlight "中文" on line 2: line_num=2, line_pos_utf16=4 (1-based after "fn "),
    // offset_utf16 = 9 + 3 = 12, length_utf16 = 2 -> UTF-8 bytes 14..20 (len 6).
    let loc = map_compilation_location(src, 2, 4, 12, 2);
    assert_eq!(loc.line_number, 2);
    assert_eq!(loc.line_position, 4);
    assert_eq!(loc.offset, 14);
    assert_eq!(loc.length, 6);
    assert_eq!(
        &src[loc.offset as usize..(loc.offset + loc.length) as usize],
        "中文"
    );
}

#[test]
fn feature_name_roundtrip_and_intersection_strips_native_only_bits() {
    let supported = features_from_webgpu_names([
        "bgra8unorm-storage",
        "dual-source-blending",
        "float32-filterable",
        "rg11b10ufloat-renderable",
        "shader-f16",
        "timestamp-query",
        "texture-compression-bc",
        "texture-compression-etc2",
        "texture-compression-astc",
        "clip-distances",
        "unknown-future-feature",
    ]);
    assert!(supported.contains(Features::BGRA8UNORM_STORAGE));
    assert!(supported.contains(Features::DUAL_SOURCE_BLENDING));
    assert!(supported.contains(Features::FLOAT32_FILTERABLE));
    assert!(supported.contains(Features::RG11B10UFLOAT_RENDERABLE));
    assert!(supported.contains(Features::SHADER_F16));
    assert!(supported.contains(Features::TIMESTAMP_QUERY));
    assert!(supported.contains(Features::TEXTURE_COMPRESSION_BC));
    assert!(supported.contains(Features::TEXTURE_COMPRESSION_ETC2));
    assert!(supported.contains(Features::TEXTURE_COMPRESSION_ASTC));
    assert!(supported.contains(Features::CLIP_DISTANCES));

    let requested = Features::SHADER_F16
        | Features::DUAL_SOURCE_BLENDING
        | Features::EXPERIMENTAL_RAY_QUERY
        | Features::POLYGON_MODE_LINE;
    let granted = intersect_webgpu_features(requested, supported);
    assert_eq!(granted, Features::SHADER_F16 | Features::DUAL_SOURCE_BLENDING);

    let names = features_to_webgpu_names(granted);
    assert_eq!(names, vec!["shader-f16", "dual-source-blending"]);
}

#[test]
fn clamp_limits_clamps_to_adapter_and_zeroes_native_only_fields() {
    let mut supported = Limits::default();
    supported.max_texture_dimension_2d = 8192;
    supported.max_buffer_size = 512 * 1024 * 1024;
    supported.min_uniform_buffer_offset_alignment = 256;

    let mut requested = Limits::default();
    requested.max_texture_dimension_2d = 16384;
    requested.max_buffer_size = 1024 * 1024 * 1024;
    requested.min_uniform_buffer_offset_alignment = 64;
    requested.max_immediate_size = 128;
    requested.max_multiview_view_count = 4;

    let clamped = clamp_limits_for_webgpu(&requested, &supported);
    assert_eq!(clamped.max_texture_dimension_2d, 8192);
    assert_eq!(clamped.max_buffer_size, 512 * 1024 * 1024);
    assert_eq!(clamped.min_uniform_buffer_offset_alignment, 256);
    assert_eq!(clamped.max_immediate_size, 0);
    assert_eq!(clamped.max_multiview_view_count, 0);
}

#[test]
fn texture_format_and_surface_hdr_mappings_match_webgpu_spec() {
    assert_eq!(texture_format_to_webgpu(TextureFormat::Bgra8Unorm), Some("bgra8unorm"));
    assert_eq!(texture_format_to_webgpu(TextureFormat::Rgba8UnormSrgb), Some("rgba8unorm-srgb"));
    assert_eq!(texture_format_to_webgpu(TextureFormat::Rgba16Float), Some("rgba16float"));
    assert_eq!(texture_format_to_webgpu(TextureFormat::Depth24PlusStencil8), Some("depth24plus-stencil8"));
    assert_eq!(
        texture_format_to_webgpu(TextureFormat::Astc {
            block: AstcBlock::B4x4,
            channel: AstcChannel::UnormSrgb,
        }),
        Some("astc-4x4-unorm-srgb")
    );
    assert_eq!(
        texture_format_to_webgpu(TextureFormat::Astc {
            block: AstcBlock::B4x4,
            channel: AstcChannel::Hdr,
        }),
        None
    );
    assert_eq!(texture_format_to_webgpu(TextureFormat::NV12), None);
    assert_eq!(webgpu_to_texture_format("bgra8unorm"), Some(TextureFormat::Bgra8Unorm));
    assert_eq!(webgpu_to_texture_format("rgba16float"), Some(TextureFormat::Rgba16Float));
    assert_eq!(webgpu_to_texture_format("not-a-format"), None);

    assert_eq!(webgpu_alpha_mode(CompositeAlphaMode::PreMultiplied), "premultiplied");
    assert_eq!(webgpu_alpha_mode(CompositeAlphaMode::Opaque), "opaque");
    assert_eq!(webgpu_color_space(SurfaceColorSpace::DisplayP3), "display-p3");
    assert_eq!(webgpu_color_space(SurfaceColorSpace::Srgb), "srgb");
    assert_eq!(
        webgpu_tone_mapping_mode(TextureFormat::Rgba16Float, SurfaceColorSpace::Auto),
        "extended"
    );
    assert_eq!(
        webgpu_tone_mapping_mode(TextureFormat::Bgra8Unorm, SurfaceColorSpace::ExtendedSrgbLinear),
        "extended"
    );
    assert_eq!(
        webgpu_tone_mapping_mode(TextureFormat::Bgra8Unorm, SurfaceColorSpace::Srgb),
        "standard"
    );
}

#[test]
fn enum_to_webgpu_idl_strings_are_spec_exact() {
    assert_eq!(power_preference_to_webgpu(PowerPreference::None), None);
    assert_eq!(power_preference_to_webgpu(PowerPreference::LowPower), Some("low-power"));
    assert_eq!(power_preference_to_webgpu(PowerPreference::HighPerformance), Some("high-performance"));
    assert_eq!(error_filter_to_webgpu(ErrorFilter::OutOfMemory), "out-of-memory");
    assert_eq!(predefined_color_space_to_webgpu(PredefinedColorSpace::DisplayP3), "display-p3");
    assert_eq!(vertex_format_to_webgpu(VertexFormat::Float32x4), Some("float32x4"));
    assert_eq!(vertex_format_to_webgpu(VertexFormat::Unorm10_10_10_2), Some("unorm10-10-10-2"));
    assert_eq!(vertex_format_to_webgpu(VertexFormat::Float64), None);
    assert_eq!(blend_factor_to_webgpu(BlendFactor::OneMinusSrc1Alpha), "one-minus-src1-alpha");
    assert_eq!(blend_operation_to_webgpu(BlendOperation::ReverseSubtract), "reverse-subtract");
    assert_eq!(compare_function_to_webgpu(CompareFunction::GreaterEqual), "greater-equal");
    assert_eq!(stencil_operation_to_webgpu(StencilOperation::IncrementWrap), "increment-wrap");
    assert_eq!(primitive_topology_to_webgpu(PrimitiveTopology::TriangleStrip), "triangle-strip");
    assert_eq!(index_format_to_webgpu(IndexFormat::Uint16), "uint16");
    assert_eq!(front_face_to_webgpu(FrontFace::Ccw), "ccw");
    assert_eq!(cull_mode_to_webgpu(Some(Face::Back)), "back");
    assert_eq!(address_mode_to_webgpu(AddressMode::MirrorRepeat), "mirror-repeat");
    assert_eq!(filter_mode_to_webgpu(FilterMode::Linear), "linear");
    assert_eq!(mipmap_filter_mode_to_webgpu(MipmapFilterMode::Nearest), "nearest");
    assert_eq!(texture_dimension_to_webgpu(TextureDimension::D2), "2d");
    assert_eq!(texture_view_dimension_to_webgpu(TextureViewDimension::CubeArray), "cube-array");
    assert_eq!(texture_aspect_to_webgpu(TextureAspect::DepthOnly), "depth-only");
    assert_eq!(store_op_to_webgpu(StoreOp::Discard), "discard");
    assert_eq!(vertex_step_mode_to_webgpu(VertexStepMode::Instance), "instance");
    assert_eq!(
        buffer_binding_type_to_webgpu(BufferBindingType::Storage { read_only: true }),
        "read-only-storage"
    );
    assert_eq!(sampler_binding_type_to_webgpu(SamplerBindingType::Comparison), "comparison");
    assert_eq!(
        texture_sample_type_to_webgpu(TextureSampleType::Float { filterable: false }),
        "unfilterable-float"
    );
    assert_eq!(
        storage_texture_access_to_webgpu(StorageTextureAccess::ReadWrite),
        "read-write"
    );
    assert_eq!(query_type_to_webgpu(QueryType::Timestamp), Some("timestamp"));
}