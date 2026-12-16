//! Unit tests for Rune's native Metal lazy WGSL->MSL compiler hook (`WGSL_COMPILER_HOOK`) and
//! `metal-wgsl-compiler` feature gate.

use super::shader::{missing_wgsl_compiler_error, source_hash};
use super::builtin;

#[test]
fn builtin_table_contains_core_unique_sorted_shader_hashes() {
    let hashes = builtin::source_hashes();
    let expected = if cfg!(target_os = "macos") { 7 } else { 9 };
    assert_eq!(hashes.len(), expected, "expected {expected} flat-frame core precompiled built-in Metal shaders");
    for pair in hashes.windows(2) {
        assert!(pair[0] < pair[1], "builtin SOURCES must be strictly sorted: {:?} >= {:?}", pair[0], pair[1]);
    }
    let effects_hashes = builtin::effects_source_hashes();
    assert_eq!(effects_hashes.len(), 15, "expected 15 lazy effects precompiled Metal shaders");
    for pair in effects_hashes.windows(2) {
        assert!(pair[0] < pair[1], "effects SOURCES must be strictly sorted: {:?} >= {:?}", pair[0], pair[1]);
    }
    let mipmap_hash = source_hash(crate::mipmap::DOWNSAMPLE_WGSL);
    let short = builtin::short_hash(&mipmap_hash);
    assert!(
        hashes.binary_search(&short.as_str()).is_err(),
        "DOWNSAMPLE_WGSL hash {short} must live in effects_table.rs, not core builtin_table.rs"
    );
    assert!(
        effects_hashes.binary_search(&short.as_str()).is_ok(),
        "DOWNSAMPLE_WGSL hash {short} missing from effects_table.rs"
    );
}

#[test]
fn missing_wgsl_compiler_error_is_descriptive() {
    let msg = missing_wgsl_compiler_error("custom_effect");
    assert!(msg.contains("custom_effect"), "expected shader label in message: {msg}");
    assert!(
        msg.contains("metal-wgsl-compiler") || msg.contains("register_metal_wgsl_compiler"),
        "expected actionable guidance in message: {msg}"
    );
}

#[cfg(feature = "metal-wgsl-compiler")]
#[test]
fn entry_point_resources_debug_matches_naga_msl_byte_for_byte() {
    use std::collections::BTreeMap;

    use super::shader::{
        BindExternalTextureTarget, BindSamplerTarget, BindTarget, EntryPointResources,
        ResourceBinding, ShaderStage,
    };
    use super::wgsl_compiler::{to_naga_resources, to_naga_stage};

    for stage in [ShaderStage::Vertex, ShaderStage::Fragment, ShaderStage::Compute] {
        assert_eq!(format!("{stage:?}"), format!("{:?}", to_naga_stage(stage)));
    }

    let mut resources = BTreeMap::new();
    resources.insert(
        ResourceBinding { group: 0, binding: 0 },
        BindTarget { buffer: Some(0), mutable: false, ..BindTarget::default() },
    );
    resources.insert(
        ResourceBinding { group: 0, binding: 1 },
        BindTarget { buffer: Some(1), mutable: true, ..BindTarget::default() },
    );
    resources.insert(
        ResourceBinding { group: 0, binding: 2 },
        BindTarget { texture: Some(0), mutable: false, ..BindTarget::default() },
    );
    resources.insert(
        ResourceBinding { group: 0, binding: 3 },
        BindTarget { sampler: Some(BindSamplerTarget::Resource(0)), ..BindTarget::default() },
    );
    resources.insert(
        ResourceBinding { group: 1, binding: 0 },
        BindTarget {
            external_texture: Some(BindExternalTextureTarget { planes: [1, 2, 3], params: 2 }),
            ..BindTarget::default()
        },
    );
    let ours = EntryPointResources {
        resources,
        immediates_buffer: Some(0),
        sizes_buffer: Some(3),
    };
    let nagas = to_naga_resources(&ours);
    assert_eq!(
        format!("{ours:?}"),
        format!("{nagas:?}"),
        "EntryPointResources Debug output must stay byte-for-byte identical to naga::back::msl so builtin_table.rs keys match"
    );
}

#[cfg(feature = "metal-wgsl-compiler")]
#[test]
fn register_wgsl_compiler_is_idempotent_and_translates_custom_wgsl() {
    use super::shader::{EntryPointResources, Ir, Point, ShaderStage, translate};

    super::register_wgsl_compiler();
    super::register_wgsl_compiler();
    assert!(super::wgsl_compiler_registered());

    let wgsl = "@compute @workgroup_size(4, 1, 1) fn main() {}";
    let ir = Ir::parse("hook_test", wgsl, wgpu::ShaderRuntimeChecks::checked());
    let point = Point { kind: ShaderStage::Compute, entry: Some("main"), constants: &[] };
    let msl = translate(&ir, &point, &EntryPointResources::default(), false, (3, 0))
        .expect("registered WGSL compiler hook must translate custom WGSL to MSL");
    assert!(msl.source.contains("kernel void"), "expected Metal kernel in MSL:\n{}", msl.source);
    assert_eq!(msl.workgroup, [4, 1, 1]);
}

#[cfg(target_os = "macos")]
#[test]
fn unregistered_hook_reports_errors_without_panicking() {
    use std::collections::BTreeMap;

    use super::MetalDevice;
    use super::derive::{Use, layout_with_hooks};
    use super::layout::PipelineLayout;
    use super::shader::{
        CompileErrorKind, EntryPointResources, Ir, Point, ShaderStage, Stage, compile_with_hooks,
        translate_with_hooks,
    };

    const CUSTOM_WGSL: &str = "@vertex fn vs() -> @builtin(position) vec4<f32> { return vec4<f32>(0.0, 0.0, 0.0, 1.0); }";

    let instance = super::custom_test::instance();
    let Ok(adapter) = rune_core::task::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default())) else {
        return;
    };
    let (device, _queue) = rune_core::task::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default()))
        .expect("native Metal device");
    let shared = device.as_custom::<MetalDevice>().expect("native MetalDevice").shared.clone();

    // 1. Creating an Ir for a non-builtin WGSL shader without hooks reports a validation error and never panics.
    let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let ir = Ir::new_with_hooks(&shared, "custom_no_hook", CUSTOM_WGSL, wgpu::ShaderRuntimeChecks::checked(), None);
    let validation_err = rune_core::task::block_on(scope.pop());
    assert!(validation_err.is_some(), "expected validation error when WGSL compiler hook is absent");
    assert!(!ir.ready(), "uncompiled custom shader must not report ready");

    // 2. Translating without hooks returns a descriptive Err without panicking.
    let point = Point { kind: ShaderStage::Vertex, entry: Some("vs"), constants: &[] };
    let err = match translate_with_hooks(
        &ir,
        &point,
        &EntryPointResources::default(),
        &BTreeMap::new(),
        false,
        (3, 0),
        None,
    ) {
        Ok(_) => panic!("translate without hook must fail"),
        Err(err) => err,
    };
    assert!(err.contains("custom_no_hook"), "unexpected error: {err}");

    // 3. Compiling a non-builtin ShaderModule without hooks returns CompileErrorKind::Internal.
    let create_scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("custom_module"),
        source: wgpu::ShaderSource::Wgsl(CUSTOM_WGSL.into()),
    });
    let _ = rune_core::task::block_on(create_scope.pop());
    let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("empty"),
        bind_group_layouts: &[],
        immediate_size: 0,
    });
    let layout_raw = &layout.as_custom::<PipelineLayout>().expect("Metal PipelineLayout").raw;
    let stage = Stage { module: &module, entry: Some("vs"), constants: &[], kind: ShaderStage::Vertex };
    let compile_err = match compile_with_hooks(&shared, &stage, layout_raw, 0, false, None) {
        Ok(_) => panic!("compile_with_hooks without hook must fail for non-builtin WGSL"),
        Err(err) => err,
    };
    match compile_err.into_kind() {
        CompileErrorKind::Internal(msg) => {
            assert!(
                msg.contains("metal-wgsl-compiler") || msg.contains("register_metal_wgsl_compiler"),
                "unexpected compile error: {msg}"
            );
        }
        CompileErrorKind::Validation(msg) => panic!("expected Internal compile error, got Validation: {msg}"),
    }

    // 4. Deriving a layout without hooks returns Err without panicking.
    let derive_err = layout_with_hooks(
        &[Use { module: &module, entry: Some("vs"), kind: ShaderStage::Vertex }],
        shared.device_features,
        shared.binding_array_limits,
        shared.ray_query_limits,
        None,
    )
    .expect_err("derive::layout_with_hooks without hook must fail");
    assert!(derive_err.contains("derived pipeline layout"), "unexpected derive error: {derive_err}");
}

#[cfg(target_os = "macos")]
#[test]
fn builtin_shader_resolves_from_metallib_with_no_wgsl_compiler_hook() {
    use super::MetalDevice;
    use super::layout::PipelineLayout;
    use super::shader::{Ir, ShaderModule, ShaderStage, Stage, compile_with_hooks};

    if rune_core::env::flag("RUNE_DISABLE_METALLIB") || std::env::var_os("RUNE_METAL_CAPTURE").is_some() {
        return;
    }

    let instance = super::custom_test::instance();
    let Ok(adapter) = rune_core::task::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default())) else {
        return;
    };
    let (device, _queue) = rune_core::task::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default()))
        .expect("native Metal device");
    let shared = device.as_custom::<MetalDevice>().expect("native MetalDevice").shared.clone();
    if !shared.builtin_usable() {
        return;
    }

    // Register the lazy effects library (which holds DOWNSAMPLE_WGSL) as MipmapGenerator::new does.
    builtin::register_effects_metallib();

    // 1. Built-in shader Ir skips parsing completely even when hooks = None.
    let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let ir = Ir::new_with_hooks(
        &shared,
        "rune_gpu mipmap downsample shader",
        crate::mipmap::DOWNSAMPLE_WGSL,
        wgpu::ShaderRuntimeChecks::checked(),
        None,
    );
    assert!(rune_core::task::block_on(scope.pop()).is_none(), "built-in shader must not emit validation errors");
    assert!(builtin::known(&ir.hash), "DOWNSAMPLE_WGSL must be recognized as a built-in shader");
    assert!(!ir.was_parsed(), "built-in shader must not invoke the WGSL parser");
    assert!(ir.ready());

    // 2. Both stages of DOWNSAMPLE_WGSL compile directly from builtin_native.metallib with hooks = None.
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("rune_gpu mipmap downsample shader"),
        source: wgpu::ShaderSource::Wgsl(crate::mipmap::DOWNSAMPLE_WGSL.into()),
    });
    let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("rune_gpu mipmap bgl"),
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                count: None,
            },
        ],
    });
    let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("rune_gpu mipmap pipeline layout"),
        bind_group_layouts: &[Some(&bgl)],
        immediate_size: 0,
    });
    let layout_raw = &layout.as_custom::<PipelineLayout>().expect("Metal PipelineLayout").raw;

    let vs_stage = Stage { module: &module, entry: Some("vs_main"), constants: &[], kind: ShaderStage::Vertex };
    let fs_stage = Stage { module: &module, entry: Some("fs_main"), constants: &[], kind: ShaderStage::Fragment };
    let vs = compile_with_hooks(&shared, &vs_stage, layout_raw, 0, false, None)
        .unwrap_or_else(|_| panic!("vs_main must resolve from builtin_native.metallib with hooks = None"));
    let fs = compile_with_hooks(&shared, &fs_stage, layout_raw, 1, false, None)
        .unwrap_or_else(|_| panic!("fs_main must resolve from builtin_native.metallib with hooks = None"));
    assert!(vs.from_builtin, "vs_main must load from builtin_native.metallib");
    assert!(fs.from_builtin, "fs_main must load from builtin_native.metallib");

    let Some(ShaderModule::Naga(mod_ir)) = module.as_custom::<ShaderModule>() else {
        panic!("expected ShaderModule::Naga");
    };
    assert!(!mod_ir.was_parsed(), "built-in module must stay unparsed after resolving from metallib");
}