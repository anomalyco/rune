use super::{
    METAL_FEATURES, MetalCapabilities, SHADER_F16_MIN_MSL, SampleCounts, metal_features,
    supports_float32_filterable, supports_rg11b10ufloat_renderable, supports_shader_f16,
    texture_format_features,
};

const ALL_THREE: wgpu::Features = wgpu::Features::FLOAT32_FILTERABLE
    .union(wgpu::Features::RG11B10UFLOAT_RENDERABLE)
    .union(wgpu::Features::SHADER_F16);

const BASELINE: wgpu::Features = wgpu::Features::IMMEDIATES
    .union(wgpu::Features::DEPTH32FLOAT_STENCIL8)
    .union(wgpu::Features::DEPTH_CLIP_CONTROL)
    .union(wgpu::Features::PIPELINE_CACHE);

const ALL_SAMPLES: SampleCounts = SampleCounts {
    x2: true,
    x4: true,
    x8: true,
};

#[test]
fn metal_features_constant_includes_baseline_and_three_optional_features() {
    assert!(METAL_FEATURES.contains(BASELINE));
    assert!(METAL_FEATURES.contains(wgpu::Features::TIMESTAMP_QUERY));
    assert!(METAL_FEATURES.contains(ALL_THREE));
    assert_eq!(SHADER_F16_MIN_MSL, (2, 3));
}

#[test]
fn apple_silicon_m3_and_m4_macos_offer_all_three_features() {
    let m3_max = MetalCapabilities {
        timestamp_query: true,
        apple1: true,
        apple3: true,
        apple9: true,
        mac2: true,
        metal3: true,
        float32_filtering: Some(true),
        msl_version: (4, 0),
    };
    let offered = metal_features(m3_max);
    assert_eq!(offered, METAL_FEATURES);
    assert!(supports_float32_filterable(m3_max));
    assert!(supports_rg11b10ufloat_renderable(m3_max));
    assert!(supports_shader_f16(m3_max));
}

#[test]
fn apple_silicon_m1_and_m2_macos_and_capture_proxy_offer_all_three() {
    let m1 = MetalCapabilities {
        timestamp_query: true,
        apple1: true,
        apple3: true,
        apple9: false,
        mac2: true,
        metal3: true,
        float32_filtering: Some(true),
        msl_version: (3, 2),
    };
    assert!(metal_features(m1).contains(ALL_THREE));

    // Under CaptureMTLDevice the class may not declare `supports32BitFloatFiltering`; `Mac2`
    // guarantees 32-bit float filtering per Metal Feature Set Tables.
    let capture_proxy = MetalCapabilities {
        float32_filtering: None,
        ..m1
    };
    assert!(metal_features(capture_proxy).contains(ALL_THREE));
}

#[test]
fn ios_apple_gpu_families_gate_float32_and_rg11b10_accurately() {
    // A17 Pro / A18 (Apple9) without Mac2: supports all three (both via runtime query and fallback).
    let a17 = MetalCapabilities {
        timestamp_query: true,
        apple1: true,
        apple3: true,
        apple9: true,
        mac2: false,
        metal3: true,
        float32_filtering: None,
        msl_version: (3, 2),
    };
    assert!(metal_features(a17).contains(ALL_THREE));

    // A14-A16 (Apple7/Apple8) on iOS: lacks 32-bit float filtering.
    let a15 = MetalCapabilities {
        timestamp_query: true,
        apple1: true,
        apple3: true,
        apple9: false,
        mac2: false,
        metal3: true,
        float32_filtering: Some(false),
        msl_version: (3, 1),
    };
    let a15_features = metal_features(a15);
    assert!(!a15_features.contains(wgpu::Features::FLOAT32_FILTERABLE));
    assert!(a15_features.contains(wgpu::Features::RG11B10UFLOAT_RENDERABLE));
    assert!(a15_features.contains(wgpu::Features::SHADER_F16));

    // Pre-A9 (Apple1/Apple2): supports half in shaders, lacks full RG11B10Float & float32 filter.
    let a8 = MetalCapabilities {
        timestamp_query: false,
        apple1: true,
        apple3: false,
        apple9: false,
        mac2: false,
        metal3: false,
        float32_filtering: Some(false),
        msl_version: (2, 3),
    };
    let a8_features = metal_features(a8);
    assert!(!a8_features.contains(wgpu::Features::TIMESTAMP_QUERY));
    assert!(!a8_features.contains(wgpu::Features::FLOAT32_FILTERABLE));
    assert!(!a8_features.contains(wgpu::Features::RG11B10UFLOAT_RENDERABLE));
    assert!(a8_features.contains(wgpu::Features::SHADER_F16));
    assert!(a8_features.contains(BASELINE));
}

#[test]
fn intel_amd_and_legacy_mac_gpus_never_falsely_advertise_unsupported_features() {
    // Modern Intel/AMD Mac2 GPU (Metal 2 capped at MSL 3.1).
    let intel_mac2 = MetalCapabilities {
        timestamp_query: true,
        apple1: false,
        apple3: false,
        apple9: false,
        mac2: true,
        metal3: false,
        float32_filtering: Some(true),
        msl_version: (3, 1),
    };
    assert!(metal_features(intel_mac2).contains(ALL_THREE));

    // If a driver explicitly reports `supports32BitFloatFiltering == false`, trust it over Mac2.
    let no_f32_filter = MetalCapabilities {
        float32_filtering: Some(false),
        ..intel_mac2
    };
    assert!(!metal_features(no_f32_filter).contains(wgpu::Features::FLOAT32_FILTERABLE));
    assert!(metal_features(no_f32_filter).contains(wgpu::Features::RG11B10UFLOAT_RENDERABLE));
    assert!(metal_features(no_f32_filter).contains(wgpu::Features::SHADER_F16));

    // Legacy pre-Mac2 (e.g. OCLP Intel HD 4000 / unknown GPU): offers none of the three.
    let legacy = MetalCapabilities {
        timestamp_query: false,
        apple1: false,
        apple3: false,
        apple9: false,
        mac2: false,
        metal3: false,
        float32_filtering: None,
        msl_version: (2, 3),
    };
    let legacy_features = metal_features(legacy);
    assert!(!legacy_features.intersects(ALL_THREE));
    assert_eq!(legacy_features, BASELINE);
}

#[test]
fn paravirtual_gpu_and_low_msl_version_gating() {
    let pv_no_filter = MetalCapabilities {
        timestamp_query: false,
        apple1: true,
        apple3: true,
        apple9: false,
        mac2: false,
        metal3: false,
        float32_filtering: Some(false),
        msl_version: (3, 1),
    };
    assert!(!metal_features(pv_no_filter).contains(wgpu::Features::FLOAT32_FILTERABLE));
    assert!(metal_features(pv_no_filter).contains(wgpu::Features::RG11B10UFLOAT_RENDERABLE));
    assert!(metal_features(pv_no_filter).contains(wgpu::Features::SHADER_F16));

    let pv_with_filter = MetalCapabilities {
        float32_filtering: Some(true),
        ..pv_no_filter
    };
    assert!(metal_features(pv_with_filter).contains(ALL_THREE));

    // MSL below 2.3 disables SHADER_F16 even on Apple1/Mac2.
    let old_msl = MetalCapabilities {
        apple1: true,
        apple3: true,
        mac2: true,
        float32_filtering: Some(true),
        msl_version: (2, 2),
        ..MetalCapabilities::default()
    };
    assert!(!metal_features(old_msl).contains(wgpu::Features::SHADER_F16));
    assert!(metal_features(old_msl).contains(wgpu::Features::FLOAT32_FILTERABLE));
    assert!(metal_features(old_msl).contains(wgpu::Features::RG11B10UFLOAT_RENDERABLE));
}

#[test]
fn texture_format_features_gate_float32_filtering_and_rg11b10_renderability() {
    use wgpu::{TextureFormat as Tf, TextureFormatFeatureFlags as F, TextureUsages as U};

    for fmt in [Tf::R32Float, Tf::Rg32Float, Tf::Rgba32Float] {
        let with = texture_format_features(fmt, METAL_FEATURES, ALL_SAMPLES);
        assert!(with.flags.contains(F::FILTERABLE), "{fmt:?} filterable with feature");

        let without = texture_format_features(
            fmt,
            METAL_FEATURES - wgpu::Features::FLOAT32_FILTERABLE,
            ALL_SAMPLES,
        );
        assert!(!without.flags.contains(F::FILTERABLE), "{fmt:?} unfilterable without feature");
    }

    // 16-bit float remains filterable even without FLOAT32_FILTERABLE.
    let f16_tex = texture_format_features(
        Tf::Rgba16Float,
        METAL_FEATURES - wgpu::Features::FLOAT32_FILTERABLE,
        ALL_SAMPLES,
    );
    assert!(f16_tex.flags.contains(F::FILTERABLE));

    // Rg11b10Ufloat always filters, and gains render/blend/MSAA/storage only with the feature.
    let rg11_on = texture_format_features(Tf::Rg11b10Ufloat, METAL_FEATURES, ALL_SAMPLES);
    assert!(rg11_on.allowed_usages.contains(U::RENDER_ATTACHMENT | U::STORAGE_BINDING | U::TEXTURE_BINDING));
    assert!(rg11_on.flags.contains(F::FILTERABLE | F::BLENDABLE | F::MULTISAMPLE_RESOLVE | F::MULTISAMPLE_X4));

    let rg11_off = texture_format_features(
        Tf::Rg11b10Ufloat,
        METAL_FEATURES - wgpu::Features::RG11B10UFLOAT_RENDERABLE,
        ALL_SAMPLES,
    );
    assert!(rg11_off.allowed_usages.contains(U::TEXTURE_BINDING | U::COPY_SRC | U::COPY_DST));
    assert!(!rg11_off.allowed_usages.intersects(U::RENDER_ATTACHMENT | U::STORAGE_BINDING));
    assert!(rg11_off.flags.contains(F::FILTERABLE));
    assert!(!rg11_off.flags.intersects(
        F::BLENDABLE | F::MULTISAMPLE_RESOLVE | F::MULTISAMPLE_X2 | F::MULTISAMPLE_X4 | F::MULTISAMPLE_X8
    ));

    // Integer formats stay non-filterable and keep their MSAA sample counts.
    let uint_tex = texture_format_features(Tf::Rgba8Uint, METAL_FEATURES, SampleCounts { x2: false, x4: true, x8: false });
    assert!(!uint_tex.flags.intersects(F::FILTERABLE | F::BLENDABLE | F::MULTISAMPLE_RESOLVE));
    assert!(uint_tex.flags.contains(F::MULTISAMPLE_X4));
    assert!(!uint_tex.flags.intersects(F::MULTISAMPLE_X2 | F::MULTISAMPLE_X8));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn naga_validates_enable_f16_wgsl_only_with_shader_float16_capability() {
    use wgpu::naga::{
        self,
        valid::{Capabilities, ValidationFlags, Validator},
    };

    let wgsl = r#"
enable f16;
@group(0) @binding(0) var<storage, read> src: array<vec4<f16>>;
@group(0) @binding(1) var<storage, read_write> dst: array<vec4<f16>>;
@compute @workgroup_size(1)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
    dst[id.x] = fma(src[id.x], vec4<f16>(1.5h), vec4<f16>(0.25h));
}
"#;
    let module = naga::front::wgsl::parse_str(wgsl).expect("parse f16 WGSL");
    Validator::new(ValidationFlags::all(), Capabilities::all())
        .validate(&module)
        .expect("validate f16 WGSL with SHADER_FLOAT16");
    let without_f16 = Validator::new(
        ValidationFlags::all(),
        Capabilities::all() - Capabilities::SHADER_FLOAT16,
    )
    .validate(&module);
    assert!(without_f16.is_err(), "f16 WGSL must fail validation without SHADER_FLOAT16");
}
