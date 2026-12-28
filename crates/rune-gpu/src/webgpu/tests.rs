//! Native-testable unit tests for WebGPU descriptor conversions, feature/limit validation,
//! monotonic device & encoder identities, unaligned buffer-init padding, `MapRangeError` range
//! checks, `GPUAdapterInfo::isFallbackAdapter` classification, HDR surface tone mapping, and
//! UTF-16 -> UTF-8 compilation spans.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use super::*;
use crate::types::{
    AddressMode, AstcBlock, AstcChannel, BlendFactor, BlendOperation, BufferBindingType,
    CompareFunction, CompositeAlphaMode, DeviceType, ErrorFilter, Face, Features, FilterMode,
    FrontFace, IndexFormat, Limits, MipmapFilterMode, PowerPreference, PredefinedColorSpace,
    PrimitiveTopology, QueryType, SamplerBindingType, StencilOperation, StorageTextureAccess,
    StoreOp, SurfaceColorSpace, TextureAspect, TextureDimension, TextureFormat, TextureSampleType,
    TextureViewDimension, VertexFormat, VertexStepMode,
};

#[test]
fn device_and_encoder_identities_are_strictly_monotonic_and_hash_distinct() {
    let d1 = next_device_identity();
    let d2 = next_device_identity();
    assert!(d1.get() < d2.get());

    let e1 = next_encoder_identity();
    let e2 = next_encoder_identity();
    assert!(e1.get() < e2.get());

    let hash_of = |v: core::num::NonZeroU64| {
        let mut h = DefaultHasher::new();
        v.hash(&mut h);
        h.finish()
    };
    assert_ne!(hash_of(e1), hash_of(e2));
}

#[test]
fn create_buffer_init_padding_rounds_unaligned_lengths_to_4_bytes() {
    assert_eq!(padded_buffer_init_size(0), 0);
    assert_eq!(padded_buffer_init_size(1), 4);
    assert_eq!(padded_buffer_init_size(3), 4);
    assert_eq!(padded_buffer_init_size(4), 4);
    assert_eq!(padded_buffer_init_size(5), 8);
    assert_eq!(padded_buffer_init_size(7), 8);
    assert_eq!(padded_buffer_init_size(8), 8);
}

#[test]
fn adapter_info_fallback_flag_classifies_cpu_vs_hardware() {
    assert_eq!(classify_adapter_device_type(true), DeviceType::Cpu);
    assert_eq!(classify_adapter_device_type(false), DeviceType::Other);
}

#[test]
fn mapped_subrange_validation_enforces_bounds_writability_and_non_overlap() {
    // Disjoint mutable views inside [0..64] succeed.
    assert!(validate_mapped_subrange(0, 64, true, 0, 16, true, &[]).is_ok());
    assert!(validate_mapped_subrange(0, 64, true, 16, 32, true, &[(0, 16, true)]).is_ok());

    // Overlapping mutable views return MapRangeError.
    assert!(validate_mapped_subrange(0, 64, true, 8, 24, true, &[(0, 16, true)]).is_err());
    // Overlapping immutable view against an active mutable view returns MapRangeError.
    assert!(validate_mapped_subrange(0, 64, true, 8, 24, false, &[(0, 16, true)]).is_err());
    // Multiple overlapping read-only views are permitted.
    assert!(validate_mapped_subrange(0, 64, false, 8, 24, false, &[(0, 16, false)]).is_ok());
    // Writing on a read-only mapping fails.
    assert!(validate_mapped_subrange(0, 64, false, 0, 16, true, &[]).is_err());
    // Out-of-bounds fails.
    assert!(validate_mapped_subrange(16, 64, true, 0, 32, true, &[]).is_err());
    assert!(validate_mapped_subrange(0, 64, true, 32, 80, false, &[]).is_err());
}

#[test]
fn utf16_to_utf8_compilation_span_handles_ascii_multibyte_and_surrogate_pairs() {
    let src = "// 😀 ok\nfn 中文() {}";
    assert_eq!(utf16_offset_to_utf8_byte(src, 0), 0);
    assert_eq!(utf16_offset_to_utf8_byte(src, 3), 3);
    assert_eq!(utf16_offset_to_utf8_byte(src, 5), 7);
    assert_eq!(utf16_offset_to_utf8_byte(src, 6), 8);
    assert_eq!(utf16_offset_to_utf8_byte(src, 9), 11);
    assert_eq!(utf16_offset_to_utf8_byte(src, 9999), src.len() as u32);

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
fn device_request_validation_accepts_supported_and_rejects_unsupported() {
    let supported_features = features_from_webgpu_names([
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
    let supported_limits = Limits::default();

    let ok_req = Features::SHADER_F16 | Features::DUAL_SOURCE_BLENDING;
    let granted = validate_webgpu_device_request(
        ok_req,
        supported_features,
        &supported_limits,
        &supported_limits,
    )
    .expect("supported features and limits should validate");
    assert_eq!(granted, ok_req);
    assert_eq!(features_to_webgpu_names(granted), vec!["shader-f16", "dual-source-blending"]);

    // Unsupported native-only feature must be rejected rather than silently stripped.
    let bad_feat = ok_req | Features::POLYGON_MODE_LINE;
    assert!(
        validate_webgpu_device_request(bad_feat, supported_features, &supported_limits, &supported_limits)
            .is_err()
    );

    // Requested limit exceeding adapter capabilities must be rejected.
    let mut too_high = supported_limits.clone();
    too_high.max_texture_dimension_2d = supported_limits.max_texture_dimension_2d + 1;
    assert!(
        validate_webgpu_device_request(ok_req, supported_features, &too_high, &supported_limits)
            .is_err()
    );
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
        webgpu_tone_mapping_mode(TextureFormat::Bgra8Unorm, SurfaceColorSpace::ExtendedSrgb),
        "extended"
    );
    assert_eq!(
        webgpu_tone_mapping_mode(TextureFormat::Bgra8Unorm, SurfaceColorSpace::ExtendedDisplayP3),
        "extended"
    );
    assert_eq!(
        webgpu_tone_mapping_mode(TextureFormat::Bgra8Unorm, SurfaceColorSpace::ExtendedSrgbLinear),
        "standard"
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

#[test]
fn acquire_exception_classification_maps_unconfigured_and_invalid_state_to_outdated() {
    assert_eq!(
        classify_acquire_exception(Some("InvalidStateError"), None),
        AcquireExceptionStatus::Outdated
    );
    assert_eq!(
        classify_acquire_exception(Some("invalidstateerror"), Some("context lost")),
        AcquireExceptionStatus::Outdated
    );
    assert_eq!(
        classify_acquire_exception(Some("INVALIDSTATEERROR"), Some("")),
        AcquireExceptionStatus::Outdated
    );
    assert_eq!(
        classify_acquire_exception(None, Some("DOMException: InvalidStateError: canvas changed")),
        AcquireExceptionStatus::Outdated
    );
    assert_eq!(
        classify_acquire_exception(Some("Error"), Some("GPUCanvasContext is not configured")),
        AcquireExceptionStatus::Outdated
    );
    assert_eq!(
        classify_acquire_exception(None, Some("Canvas context NOT CONFIGURED for presentation")),
        AcquireExceptionStatus::Outdated
    );
    assert_eq!(
        classify_acquire_exception(None, Some("Surface is Unconfigured")),
        AcquireExceptionStatus::Outdated
    );
    assert_eq!(
        classify_acquire_exception(Some("OperationError"), Some("device lost")),
        AcquireExceptionStatus::Lost
    );
    assert_eq!(
        classify_acquire_exception(Some("AbortError"), Some("aborted")),
        AcquireExceptionStatus::Lost
    );
    assert_eq!(
        classify_acquire_exception(Some("TypeError"), Some("unexpected surface error")),
        AcquireExceptionStatus::Lost
    );
    assert_eq!(
        classify_acquire_exception(None, Some("swapchain allocation failed")),
        AcquireExceptionStatus::Lost
    );
    assert_eq!(classify_acquire_exception(None, None), AcquireExceptionStatus::Lost);
}

#[test]
fn device_lost_scope_rejection_matches_operation_and_abort_errors_only() {
    assert!(is_device_lost_scope_rejection(Some("OperationError")));
    assert!(is_device_lost_scope_rejection(Some("AbortError")));
    assert!(!is_device_lost_scope_rejection(Some("GPUValidationError")));
    assert!(!is_device_lost_scope_rejection(Some("GPUOutOfMemoryError")));
    assert!(!is_device_lost_scope_rejection(Some("GPUInternalError")));
    assert!(!is_device_lost_scope_rejection(Some("InvalidStateError")));
    assert!(!is_device_lost_scope_rejection(Some("operationerror")));
    assert!(!is_device_lost_scope_rejection(Some("")));
    assert!(!is_device_lost_scope_rejection(None));
}

#[test]
fn error_hub_outer_scopes_capture_post_configure_acquire_and_steady_state_routes_uncaptured() {
    use std::sync::{Arc, Mutex};

    let hub = crate::error_hub::ErrorHub::new();
    let uncaptured = Arc::new(Mutex::new(Vec::<String>::new()));
    let uncaptured_sink = Arc::clone(&uncaptured);
    hub.on_uncaptured_error(Arc::new(move |err| {
        uncaptured_sink.lock().unwrap().push(err.to_string());
    }));

    // Post-configure acquire: caller pushes outer scopes and acquires with zero inner scopes,
    // so swapchain GPU errors surface in the outer scope instead of being swallowed.
    let outer_validation = hub.push_error_scope(ErrorFilter::Validation);
    let outer_oom = hub.push_error_scope(ErrorFilter::OutOfMemory);
    let outer_internal = hub.push_error_scope(ErrorFilter::Internal);
    hub.report_internal("SharedImage GOB-alignment swapchain failure");
    let internal_err = rune_core::task::block_on(outer_internal.pop())
        .expect("outer internal scope must capture post-configure swapchain error");
    assert!(internal_err.to_string().contains("SharedImage GOB-alignment"));
    assert!(rune_core::task::block_on(outer_oom.pop()).is_none());
    assert!(rune_core::task::block_on(outer_validation.pop()).is_none());
    assert!(uncaptured.lock().unwrap().is_empty());

    // Steady-state acquire: zero scopes pushed, so runtime swapchain errors route directly to
    // the device's uncapturederror handler.
    hub.report_internal("steady-state swapchain error");
    let seen = uncaptured.lock().unwrap();
    assert_eq!(seen.len(), 1);
    assert!(seen[0].contains("steady-state swapchain error"));
}

fn strip_rust_comments(src: &str) -> String {
    let bytes = src.as_bytes();
    let mut out = String::with_capacity(src.len());
    let mut i = 0;
    let mut block_depth = 0usize;
    let mut in_string = false;
    while i < bytes.len() {
        if block_depth > 0 {
            if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
                block_depth += 1;
                i += 2;
            } else if i + 1 < bytes.len() && bytes[i] == b'*' && bytes[i + 1] == b'/' {
                block_depth -= 1;
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        if in_string {
            let ch = src[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
            if ch == '\\' && i < bytes.len() {
                let esc = src[i..].chars().next().unwrap();
                out.push(esc);
                i += esc.len_utf8();
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'/' {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            block_depth = 1;
            i += 2;
            continue;
        }
        let ch = src[i..].chars().next().unwrap();
        if ch == '"' {
            in_string = true;
        }
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

#[test]
fn webgpu_surface_get_current_texture_pushes_zero_error_scopes() {
    let code = strip_rust_comments(include_str!("surface.rs"));
    assert!(code.contains("configured: Cell<Option<(TextureFormat, TextureUsages)>>"));
    assert!(code.contains("classify_acquire_exception"));
    for forbidden in ["push_error_scope", "pop_error_scope", "ErrorFilter", "spawn_local", "RefCell"] {
        assert!(
            !code.contains(forbidden),
            "surface.rs must not use `{forbidden}` in executable code"
        );
    }
}

fn contains_js_ident(src: &str, ident: &str) -> bool {
    let bytes = src.as_bytes();
    let needle = ident.as_bytes();
    let is_ident = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'$';
    let mut start = 0;
    while let Some(pos) = src[start..].find(ident) {
        let abs = start + pos;
        let before_ok = abs == 0 || !is_ident(bytes[abs - 1]);
        let after = abs + needle.len();
        let after_ok = after == bytes.len() || !is_ident(bytes[after]);
        if before_ok && after_ok {
            return true;
        }
        start = abs + 1;
    }
    false
}

#[test]
fn webgpu_atom_table_is_unique_bijective_and_non_empty() {
    use std::collections::HashSet;

    use super::cache::Atom;

    assert_eq!(Atom::ALL.len(), Atom::COUNT);
    assert!(Atom::COUNT >= 140);

    let mut seen = HashSet::with_capacity(Atom::COUNT);
    for (idx, &atom) in Atom::ALL.iter().enumerate() {
        assert_eq!(atom as usize, idx, "Atom discriminant must match ALL index for {atom:?}");
        let idl = atom.as_str();
        assert!(!idl.is_empty(), "Atom::{atom:?} must not map to an empty string");
        assert!(idl.is_ascii(), "Atom::{atom:?} must be ASCII IDL text");
        assert!(seen.insert(idl), "duplicate WebGPU IDL atom string `{idl}`");
    }

    assert_eq!(Atom::ColorAttachments.as_str(), "colorAttachments");
    assert_eq!(Atom::MaxTextureDimension2D.as_str(), "maxTextureDimension2D");
    assert_eq!(Atom::Code.as_str(), "code");
    assert_eq!(Atom::Auto.as_str(), "auto");
    assert_eq!(Atom::Extended.as_str(), "extended");
}

#[test]
fn webgpu_enum_atoms_match_idl_string_converters() {
    use super::cache::{error_filter_atom, index_format_atom, store_op_atom, texture_aspect_atom};

    for op in [StoreOp::Store, StoreOp::Discard] {
        assert_eq!(store_op_atom(op).as_str(), store_op_to_webgpu(op));
    }
    for fmt in [IndexFormat::Uint16, IndexFormat::Uint32] {
        assert_eq!(index_format_atom(fmt).as_str(), index_format_to_webgpu(fmt));
    }
    for aspect in [
        TextureAspect::All,
        TextureAspect::StencilOnly,
        TextureAspect::DepthOnly,
        TextureAspect::Plane0,
        TextureAspect::Plane1,
        TextureAspect::Plane2,
    ] {
        assert_eq!(texture_aspect_atom(aspect).as_str(), texture_aspect_to_webgpu(aspect));
    }
    for filter in [ErrorFilter::Validation, ErrorFilter::OutOfMemory, ErrorFilter::Internal] {
        assert_eq!(error_filter_atom(filter).as_str(), error_filter_to_webgpu(filter));
    }
}

#[test]
fn bounded_str_cache_caps_at_128_entries_64_bytes_and_bypasses_oversize_without_eviction() {
    use super::cache::{BoundedStrCache, MAX_STR_CACHE_BYTES, MAX_STR_CACHE_ENTRIES};

    assert_eq!(MAX_STR_CACHE_ENTRIES, 128);
    assert_eq!(MAX_STR_CACHE_BYTES, 64);
    assert_eq!(MAX_STR_CACHE_ENTRIES * MAX_STR_CACHE_BYTES, 8 * 1024);

    let mut cache = BoundedStrCache::<usize>::new();
    let mut made = 0usize;
    let mut keys = Vec::with_capacity(MAX_STR_CACHE_ENTRIES);

    for i in 0..MAX_STR_CACHE_ENTRIES {
        let key = if i == MAX_STR_CACHE_ENTRIES - 1 {
            "x".repeat(MAX_STR_CACHE_BYTES)
        } else {
            format!("k-{i}")
        };
        let got = cache.with_or_insert(
            &key,
            |_| {
                let id = made;
                made += 1;
                id
            },
            |&v| v,
        );
        assert_eq!(got, i);
        keys.push(key);
    }
    assert_eq!(made, MAX_STR_CACHE_ENTRIES);
    assert_eq!(cache.len(), MAX_STR_CACHE_ENTRIES);
    assert!(cache.total_key_bytes() <= MAX_STR_CACHE_ENTRIES * MAX_STR_CACHE_BYTES);

    // Every resident entry hits without re-decoding.
    for (i, key) in keys.iter().enumerate() {
        let got = cache.with_or_insert(
            key,
            |_| {
                made += 1;
                usize::MAX
            },
            |&v| v,
        );
        assert_eq!(got, i);
    }
    assert_eq!(made, MAX_STR_CACHE_ENTRIES);

    // Strings strictly longer than 64 bytes bypass the cache without evicting any resident entry.
    let oversize = "w".repeat(MAX_STR_CACHE_BYTES + 1);
    for expected in [MAX_STR_CACHE_ENTRIES, MAX_STR_CACHE_ENTRIES + 1] {
        let got = cache.with_or_insert(
            &oversize,
            |_| {
                let id = made;
                made += 1;
                id
            },
            |&v| v,
        );
        assert_eq!(got, expected);
    }
    assert!(!cache.contains(&oversize));
    assert_eq!(cache.len(), MAX_STR_CACHE_ENTRIES);
    for key in &keys {
        assert!(cache.contains(key), "oversize bypass must not evict `{key}`");
    }

    // Inserting a 129th short string evicts the oldest entry (FIFO) while preserving the cap.
    let evictor = "k-evictor";
    let got = cache.with_or_insert(
        evictor,
        |_| {
            let id = made;
            made += 1;
            id
        },
        |&v| v,
    );
    assert_eq!(got, MAX_STR_CACHE_ENTRIES + 2);
    assert_eq!(cache.len(), MAX_STR_CACHE_ENTRIES);
    assert!(cache.contains(evictor));
    assert!(!cache.contains(&keys[0]));
    assert!(cache.contains(&keys[1]));
    assert!(cache.total_key_bytes() <= MAX_STR_CACHE_ENTRIES * MAX_STR_CACHE_BYTES);
}

#[test]
fn webgpu_hot_paths_stay_zero_from_str_zero_inline_js_and_stateless_es_module() {
    let rust_sources = [
        ("bindings.rs", include_str!("bindings.rs")),
        ("command.rs", include_str!("command.rs")),
        ("resources.rs", include_str!("resources.rs")),
        ("pipeline.rs", include_str!("pipeline.rs")),
        ("device.rs", include_str!("device.rs")),
        ("staged_write.rs", include_str!("staged_write.rs")),
        ("surface.rs", include_str!("surface.rs")),
        ("mod.rs", include_str!("mod.rs")),
    ];
    for (name, src) in rust_sources {
        let code = strip_rust_comments(src);
        for forbidden in ["JsValue::from_str", "inline_js", "Function::new", "js_sys::eval"] {
            assert!(
                !code.contains(forbidden),
                "{name} must not use `{forbidden}` in executable code"
            );
        }
    }

    let bindings_code = strip_rust_comments(include_str!("bindings.rs"));
    assert!(bindings_code.contains("module = \"/src/webgpu/hot.js\""));
    assert!(bindings_code.contains("wasm_bindgen::memory()"));
    for dead_getter in [
        "fn depth_or_array_layers",
        "fn mip_level_count",
        "fn sample_count",
        "fn dimension",
        "fn format",
        "fn usage",
    ] {
        assert!(
            !bindings_code.contains(dead_getter),
            "bindings.rs must not keep dead GpuTexture getter `{dead_getter}`"
        );
    }

    let pipeline_code = strip_rust_comments(include_str!("pipeline.rs"));
    assert!(
        pipeline_code.contains("set_fresh_str(&obj, Atom::Code, code)"),
        "WGSL shader source must bypass the string cache via set_fresh_str"
    );

    let hot_js = strip_rust_comments(include_str!("hot.js"));
    for forbidden_ident in ["let", "var", "Map", "Set", "eval", "Function"] {
        assert!(
            !contains_js_ident(&hot_js, forbidden_ident),
            "hot.js must remain stateless and CSP-safe (found `{forbidden_ident}`)"
        );
    }
}

#[test]
fn canvas_dimension_updates_skips_unchanged_axes_to_prevent_dom_canvas_reset() {
    assert_eq!(canvas_dimension_updates((800, 600), (800, 600)), (false, false));
    assert_eq!(canvas_dimension_updates((800, 600), (1024, 600)), (true, false));
    assert_eq!(canvas_dimension_updates((800, 600), (800, 768)), (false, true));
    assert_eq!(canvas_dimension_updates((800, 600), (1024, 768)), (true, true));
    assert_eq!(canvas_dimension_updates((0, 0), (0, 0)), (false, false));
}

#[derive(Default)]
struct FakeBufferInner {
    in_use: core::cell::Cell<u32>,
    last_retained_encoder: core::cell::Cell<u64>,
    pending_destroy: core::cell::Cell<bool>,
    destroyed: core::cell::Cell<bool>,
}

#[derive(Clone, Default)]
struct FakeBuffer(std::rc::Rc<FakeBufferInner>);

impl FakeBuffer {
    fn destroy(&self) {
        if self.0.in_use.get() == 0 {
            self.0.destroyed.set(true);
        } else {
            self.0.pending_destroy.set(true);
        }
    }

    fn state(&self) -> (u32, u64, bool, bool) {
        (
            self.0.in_use.get(),
            self.0.last_retained_encoder.get(),
            self.0.pending_destroy.get(),
            self.0.destroyed.get(),
        )
    }
}

impl RetainableBuffer for FakeBuffer {
    fn last_retained_encoder(&self) -> u64 {
        self.0.last_retained_encoder.get()
    }

    fn set_last_retained_encoder(&self, encoder_id: u64) {
        self.0.last_retained_encoder.set(encoder_id);
    }

    fn acquire_use(&self) {
        self.0.in_use.set(self.0.in_use.get().saturating_add(1));
    }

    fn release_use(&self) {
        let next = self.0.in_use.get().saturating_sub(1);
        self.0.in_use.set(next);
        if next == 0 && self.0.pending_destroy.get() {
            self.0.destroyed.set(true);
        }
    }
}

#[test]
fn retained_buffer_stamp_dedups_and_skips_refcell_borrow_on_hit() {
    let enc = core::num::NonZeroU64::new(7).unwrap();
    let list = core::cell::RefCell::new(Some(Vec::new()));
    let buf_a = FakeBuffer::default();
    let buf_b = FakeBuffer::default();

    retain_stamped(enc, &list, &buf_a);
    assert_eq!(list.borrow().as_ref().unwrap().len(), 1);
    assert_eq!(buf_a.state(), (1, 7, false, false));

    // Holding a shared borrow proves already-stamped and empty calls never invoke `borrow_mut`.
    {
        let _held = list.borrow();
        retain_stamped(enc, &list, &buf_a);
        retain_slice_stamped(enc, &list, &[]);
        retain_slice_stamped(enc, &list, &[buf_a.clone(), buf_a.clone()]);
    }
    assert_eq!(list.borrow().as_ref().unwrap().len(), 1);
    assert_eq!(buf_a.state(), (1, 7, false, false));

    retain_slice_stamped(enc, &list, &[buf_a.clone(), buf_b.clone(), buf_b.clone()]);
    assert_eq!(list.borrow().as_ref().unwrap().len(), 2);
    assert_eq!(buf_a.state(), (1, 7, false, false));
    assert_eq!(buf_b.state(), (1, 7, false, false));
}

#[test]
fn retained_buffer_interleaved_encoders_keep_refcounts_and_destroy_balanced() {
    let enc_a = core::num::NonZeroU64::new(1).unwrap();
    let enc_b = core::num::NonZeroU64::new(2).unwrap();
    let list_a = core::cell::RefCell::new(Some(Vec::new()));
    let list_b = core::cell::RefCell::new(Some(Vec::new()));
    let buf = FakeBuffer::default();

    retain_stamped(enc_a, &list_a, &buf);
    retain_stamped(enc_b, &list_b, &buf);
    retain_stamped(enc_a, &list_a, &buf);
    assert_eq!(list_a.borrow().as_ref().unwrap().len(), 2);
    assert_eq!(list_b.borrow().as_ref().unwrap().len(), 1);
    assert_eq!(buf.state(), (3, 1, false, false));

    buf.destroy();
    assert_eq!(buf.state(), (3, 1, true, false));

    for b in list_a.borrow_mut().take().unwrap() {
        b.release_use();
    }
    assert_eq!(buf.state(), (1, 1, true, false));

    for b in list_b.borrow_mut().take().unwrap() {
        b.release_use();
    }
    assert_eq!(buf.state(), (0, 1, true, true));
}

#[test]
fn retained_buffer_unsubmitted_drop_clears_only_matching_stamp_and_recycles() {
    let enc_a = core::num::NonZeroU64::new(10).unwrap();
    let enc_b = core::num::NonZeroU64::new(11).unwrap();
    let pool = core::cell::RefCell::new(Vec::<Vec<FakeBuffer>>::new());
    let closed = core::cell::Cell::new(false);
    let list_a = core::cell::RefCell::new(Some(Vec::with_capacity(8)));
    let list_b = core::cell::RefCell::new(Some(Vec::with_capacity(4)));
    let ptr_a = list_a.borrow().as_ref().unwrap().as_ptr();
    let buf_a = FakeBuffer::default();
    let buf_b = FakeBuffer::default();

    retain_stamped(enc_a, &list_a, &buf_a);
    retain_stamped(enc_a, &list_a, &buf_b);
    retain_stamped(enc_b, &list_b, &buf_b);
    buf_a.destroy();

    let mut dropped_a = list_a.borrow_mut().take().unwrap();
    assert!(list_a.borrow().is_none());
    release_unsubmitted_retained(enc_a, &mut dropped_a);
    assert!(dropped_a.is_empty());
    recycle_retained_scratch(&pool, &closed, dropped_a);

    assert_eq!(buf_a.state(), (0, 0, true, true));
    assert_eq!(buf_b.state(), (1, 11, false, false));
    assert_eq!(pool.borrow().len(), 1);
    let reused = pop_retained_scratch(&pool);
    assert_eq!(reused.as_ptr(), ptr_a);
    assert!(reused.is_empty());

    let mut dropped_b = list_b.borrow_mut().take().unwrap();
    release_unsubmitted_retained(enc_b, &mut dropped_b);
    assert_eq!(buf_b.state(), (0, 0, false, false));
}

#[test]
fn retained_buffer_closed_list_ignores_detached_pass_binds() {
    let enc_a = core::num::NonZeroU64::new(20).unwrap();
    let enc_b = core::num::NonZeroU64::new(21).unwrap();
    let list_a = std::rc::Rc::new(core::cell::RefCell::new(Some(Vec::with_capacity(4))));
    let list_b = core::cell::RefCell::new(Some(Vec::new()));
    let detached = std::rc::Rc::clone(&list_a);
    let buf_a = FakeBuffer::default();
    let buf_new = FakeBuffer::default();
    let buf_other = FakeBuffer::default();

    retain_stamped(enc_a, &list_a, &buf_a);
    retain_stamped(enc_b, &list_b, &buf_other);

    // Simulate unsubmitted encoder drop closing the shared list before a detached pass binds.
    let mut taken = list_a.borrow_mut().take().unwrap();
    drop(list_a);
    release_unsubmitted_retained(enc_a, &mut taken);
    assert_eq!(buf_a.state(), (0, 0, false, false));

    retain_stamped(enc_a, &detached, &buf_a);
    retain_stamped(enc_a, &detached, &buf_new);
    retain_stamped(enc_a, &detached, &buf_other);
    retain_slice_stamped(enc_a, &detached, &[buf_a.clone(), buf_new.clone(), buf_other.clone()]);
    assert!(detached.borrow().is_none());
    assert_eq!(buf_a.state(), (0, 0, false, false));
    assert_eq!(buf_new.state(), (0, 0, false, false));
    assert_eq!(buf_other.state(), (1, 21, false, false));
    assert_eq!(std::rc::Rc::strong_count(&buf_new.0), 1);

    // Simulate `finish()` closing the list while a buffer still holds `enc_a`'s stamp: fast path
    // stays a no-op without calling `borrow_mut`, and an unstamped buffer is ignored.
    let finished_list = std::rc::Rc::new(core::cell::RefCell::new(Some(Vec::new())));
    let detached_finished = std::rc::Rc::clone(&finished_list);
    let buf_finished = FakeBuffer::default();
    retain_stamped(enc_a, &finished_list, &buf_finished);
    let moved = finished_list.borrow_mut().take().unwrap();
    drop(finished_list);
    {
        let _held = detached_finished.borrow();
        retain_stamped(enc_a, &detached_finished, &buf_finished);
        retain_slice_stamped(enc_a, &detached_finished, &[buf_finished.clone()]);
    }
    retain_stamped(enc_a, &detached_finished, &buf_new);
    assert_eq!(buf_finished.state(), (1, 20, false, false));
    assert_eq!(buf_new.state(), (0, 0, false, false));
    for b in moved {
        b.release_use();
    }
    assert_eq!(buf_finished.state(), (0, 20, false, false));
}

#[test]
fn retained_scratch_pool_merges_bounds_capacity_handles_reentrancy_and_clears() {
    let pool = core::cell::RefCell::new(Vec::<Vec<u32>>::new());
    let closed = core::cell::Cell::new(false);

    recycle_retained_scratch(&pool, &closed, Vec::new());
    recycle_retained_scratch(&pool, &closed, Vec::with_capacity(MAX_RETAINED_SCRATCH_CAP + 1));
    assert!(pool.borrow().is_empty());

    let exact = Vec::with_capacity(MAX_RETAINED_SCRATCH_CAP);
    recycle_retained_scratch(&pool, &closed, exact);
    assert_eq!(pool.borrow().len(), 1);
    assert_eq!(pop_retained_scratch(&pool).capacity(), MAX_RETAINED_SCRATCH_CAP);

    for _ in 0..(MAX_RETAINED_SCRATCH_POOLED + 4) {
        recycle_retained_scratch(&pool, &closed, Vec::with_capacity(16));
    }
    assert_eq!(pool.borrow().len(), MAX_RETAINED_SCRATCH_POOLED);

    {
        let _held = pool.borrow();
        assert_eq!(pop_retained_scratch(&pool).capacity(), 0);
        recycle_retained_scratch(&pool, &closed, Vec::with_capacity(16));
    }
    assert_eq!(pool.borrow().len(), MAX_RETAINED_SCRATCH_POOLED);

    pool.borrow_mut().clear();
    {
        let _held = pool.borrow();
        recycle_retained_scratch(&pool, &closed, Vec::with_capacity(16));
    }
    assert!(pool.borrow().is_empty());
    let mut dst = Vec::new();
    let mut first = Vec::with_capacity(8);
    first.extend_from_slice(&[1, 2]);
    let first_ptr = first.as_ptr();
    merge_retained_scratch(&pool, &closed, &mut dst, Vec::with_capacity(12));
    assert!(dst.is_empty());
    assert_eq!(pool.borrow().len(), 1);

    merge_retained_scratch(&pool, &closed, &mut dst, first);
    assert_eq!(dst.as_ptr(), first_ptr);
    assert_eq!(dst, [1, 2]);

    let mut second = Vec::with_capacity(6);
    second.extend_from_slice(&[3, 4]);
    let second_ptr = second.as_ptr();
    merge_retained_scratch(&pool, &closed, &mut dst, second);
    assert_eq!(dst, [1, 2, 3, 4]);
    assert_eq!(pool.borrow().len(), 2);
    assert_eq!(pop_retained_scratch(&pool).as_ptr(), second_ptr);

    let mut oversized = Vec::with_capacity(MAX_RETAINED_SCRATCH_CAP + 1);
    oversized.push(5);
    merge_retained_scratch(&pool, &closed, &mut dst, oversized);
    assert_eq!(dst, [1, 2, 3, 4, 5]);
    assert_eq!(pool.borrow().len(), 1);

    clear_retained_scratch(&pool, &closed);
    assert!(closed.get());
    assert!(pool.borrow().is_empty());
    recycle_retained_scratch(&pool, &closed, Vec::with_capacity(16));
    assert!(pool.borrow().is_empty());
}

#[test]
fn bind_group_buffers_use_smallbuf_inline_and_shared_empty_rc() {
    #[derive(Clone, Debug, PartialEq, Eq)]
    struct Handle(std::rc::Rc<u32>);

    fn empty_handles() -> std::rc::Rc<[Handle]> {
        thread_local! { static EMPTY: std::rc::Rc<[Handle]> = std::rc::Rc::from([]); }
        EMPTY.with(std::rc::Rc::clone)
    }

    let shared = empty_handles();
    assert!(shared.is_empty());
    assert!(std::rc::Rc::ptr_eq(&shared, &empty_handles()));

    for n in 0..=8u32 {
        let handles: Vec<Handle> = (0..n).map(|i| Handle(std::rc::Rc::new(i))).collect();
        let mut buf: rune_alloc::SmallBuf<Handle, 4> = rune_alloc::SmallBuf::new();
        for h in handles.iter().chain(handles.iter()) {
            if !buf.iter().any(|existing| existing == h) {
                buf.push(h.clone());
            }
        }
        assert_eq!(buf.spilled(), n > 4);
        let collected = if buf.is_empty() { empty_handles() } else { buf.with_slice(|slice| std::rc::Rc::from(slice)) };
        assert_eq!(collected.as_ref(), handles.as_slice());
        if n == 0 {
            assert!(std::rc::Rc::ptr_eq(&collected, &shared));
        }
        for h in &handles {
            assert_eq!(std::rc::Rc::strong_count(&h.0), 2);
        }
    }
}

#[test]
fn webgpu_bind_group_and_write_scratch_source_guards() {
    let command_code = strip_rust_comments(include_str!("command.rs"));
    assert!(!command_code.contains("Uint32Array::from"));
    assert!(command_code.contains("Uint32Array::view(offsets)"));
    assert!(command_code.contains("!buffers.is_empty()"));

    let pipeline_code = strip_rust_comments(include_str!("pipeline.rs"));
    assert!(pipeline_code.contains("SmallBuf<WebGpuBuffer, 4>"));
    assert!(pipeline_code.contains("empty_buffers()"));
    assert!(pipeline_code.contains("buffers.with_slice(|slice| Rc::from(slice))"));

    let resources_code = strip_rust_comments(include_str!("resources.rs"));
    assert!(resources_code.contains("MAX_WRITE_SCRATCH_CAP: usize = 1 << 20"));
    assert!(resources_code.contains("take_write_scratch("));
    assert!(resources_code.contains("recycle_write_scratch("));
    assert!(resources_code.contains("clear_write_scratch("));
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
#[test]
fn wasm_write_scratch_reuses_caps_handles_reentrancy_and_clears() {
    let slot = core::cell::RefCell::new(Vec::<u8>::new());
    let closed = core::cell::Cell::new(false);

    let mut first = resources::take_write_scratch(&slot, 64);
    assert_eq!(first.len(), 64);
    assert!(first.iter().all(|&b| b == 0));
    first.fill(0xAB);
    let (first_ptr, first_cap) = (first.as_ptr(), first.capacity());
    resources::recycle_write_scratch(&slot, &closed, first);
    assert!(slot.borrow().is_empty());
    assert_eq!(slot.borrow().capacity(), first_cap);

    let second = resources::take_write_scratch(&slot, 32);
    assert_eq!((second.as_ptr(), second.len()), (first_ptr, 32));
    assert!(second.iter().all(|&b| b == 0));
    let second_cap = second.capacity();

    let nested = resources::take_write_scratch(&slot, second_cap + 64);
    assert_ne!(nested.as_ptr(), first_ptr);
    let nested_cap = nested.capacity();
    assert!(nested_cap > second_cap);
    resources::recycle_write_scratch(&slot, &closed, second);
    resources::recycle_write_scratch(&slot, &closed, nested);
    assert_eq!(slot.borrow().capacity(), nested_cap);
    resources::recycle_write_scratch(&slot, &closed, Vec::with_capacity(8));
    assert_eq!(slot.borrow().capacity(), nested_cap);

    let exact = Vec::with_capacity(resources::MAX_WRITE_SCRATCH_CAP);
    resources::recycle_write_scratch(&slot, &closed, exact);
    assert_eq!(slot.borrow().capacity(), resources::MAX_WRITE_SCRATCH_CAP);
    resources::recycle_write_scratch(&slot, &closed, Vec::with_capacity(resources::MAX_WRITE_SCRATCH_CAP + 1));
    assert_eq!(slot.borrow().capacity(), resources::MAX_WRITE_SCRATCH_CAP);

    {
        let _held = slot.borrow();
        assert_eq!(resources::take_write_scratch(&slot, 16).len(), 16);
        resources::recycle_write_scratch(&slot, &closed, Vec::with_capacity(64));
        resources::clear_write_scratch(&slot);
    }
    resources::clear_write_scratch(&slot);
    assert_eq!(slot.borrow().capacity(), 0);
    resources::recycle_write_scratch(&slot, &closed, Vec::with_capacity(resources::MAX_WRITE_SCRATCH_CAP + 1));
    resources::recycle_write_scratch(&slot, &closed, Vec::new());
    assert_eq!(slot.borrow().capacity(), 0);
    closed.set(true);
    resources::recycle_write_scratch(&slot, &closed, Vec::with_capacity(64));
    assert_eq!(slot.borrow().capacity(), 0);
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
#[test]
fn wasm_empty_buffers_shares_single_rc() {
    let a = pipeline::empty_buffers();
    let b = pipeline::empty_buffers();
    assert!(a.is_empty());
    assert!(std::rc::Rc::ptr_eq(&a, &b));
}
#[path = "cache_tests.rs"]
mod cache_tests;
