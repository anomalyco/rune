// The arguments are written as they would be passed by reference; the extra `&` is noise.
#![allow(clippy::needless_borrow)]

use super::*;

/// Called by `scripts/precompile-metal-shaders.sh` (`--ignored --exact --nocapture`) to emit
/// the Naga-translated MSL and BLAKE3 digests for the current `shader.wgsl` + `clip.wgsl`.
#[cfg(all(target_os = "macos", any(feature = "wgpu-metal-fallback", feature = "metal-wgsl-compiler")))]
#[test]
#[ignore]
fn dump_uber_msl() {
    let wgsl = uber_wgsl();
    let wgsl_hash = uber_wgsl_hash(&wgsl);
    let (vs_msl, fs_msl, options_hash) =
        uber_msl(&wgsl, &UBER_VERTEX_ATTRS, std::mem::size_of::<super::super::Instance>() as u32);
    let msl_hash = uber_msl_hash(&vs_msl, &fs_msl);
    println!("---BEGIN_WGSL_BLAKE3---\n{}\n---END_WGSL_BLAKE3---", wgsl_hash.to_hex());
    println!("---BEGIN_MSL_BLAKE3---\n{}\n---END_MSL_BLAKE3---", msl_hash.to_hex());
    println!("---BEGIN_METAL_FLAGS---\n{METAL_COMPILE_FLAGS}\n---END_METAL_FLAGS---");
    println!("---BEGIN_ABI_FNV64---\n{:016x}\n---END_ABI_FNV64---", uber_abi_hash());
    println!("---BEGIN_OPTIONS_FNV64---\n{options_hash:016x}\n---END_OPTIONS_FNV64---");
    println!("---BEGIN_VS_MSL---\n{vs_msl}---END_VS_MSL---");
    println!("---BEGIN_FS_MSL---\n{fs_msl}---END_FS_MSL---");
    #[cfg(all(feature = "metal-backend", feature = "metal-wgsl-compiler"))]
    {
        let native = native_uber_msl(&wgsl);
        println!("---BEGIN_NATIVE_MSL_BLAKE3---\n{}\n---END_NATIVE_MSL_BLAKE3---", native_uber_msl_hash(&native).to_hex());
        println!("---BEGIN_NATIVE_METAL_FLAGS---\n{NATIVE_METAL_COMPILE_FLAGS}\n---END_NATIVE_METAL_FLAGS---");
        println!("---BEGIN_NATIVE_VS_MSL---\n{}---END_NATIVE_VS_MSL---", native[0]);
        println!("---BEGIN_NATIVE_FS_MSL---\n{}---END_NATIVE_FS_MSL---", native[1]);
    }
    // The Windfoil variant (render/variant.rs), for uber_windfoil{,_native}.metallib.
    let windfoil = super::super::variant::windfoil_wgsl();
    let entries = super::super::variant::windfoil_bind_entries();
    let (vs_msl, fs_msl, _) = uber_msl_with(&windfoil, &entries, &UBER_VERTEX_ATTRS, std::mem::size_of::<super::super::Instance>() as u32);
    println!("---BEGIN_WINDFOIL_WGSL_BLAKE3---\n{}\n---END_WINDFOIL_WGSL_BLAKE3---", uber_wgsl_hash(&windfoil).to_hex());
    println!("---BEGIN_WINDFOIL_ABI_FNV64---\n{:016x}\n---END_WINDFOIL_ABI_FNV64---", super::super::variant::windfoil_abi_hash());
    println!("---BEGIN_WINDFOIL_VS_MSL---\n{vs_msl}---END_WINDFOIL_VS_MSL---");
    println!("---BEGIN_WINDFOIL_FS_MSL---\n{fs_msl}---END_WINDFOIL_FS_MSL---");
    #[cfg(all(feature = "metal-backend", feature = "metal-wgsl-compiler"))]
    {
        let native = crate::gpu::metal::render_msl(&windfoil, &entries, NATIVE_MSL_VERSION);
        println!("---BEGIN_WINDFOIL_NATIVE_VS_MSL---\n{}---END_WINDFOIL_NATIVE_VS_MSL---", native[0]);
        println!("---BEGIN_WINDFOIL_NATIVE_FS_MSL---\n{}---END_WINDFOIL_NATIVE_FS_MSL---", native[1]);
    }
}

#[test]
fn precompiled_uber_metallib_is_fresh() {
    let wgsl = uber_wgsl();
    #[cfg(not(target_os = "macos"))]
    assert_eq!(
        uber_wgsl_hash(&wgsl).to_hex().as_str(),
        UBER_WGSL_BLAKE3,
        "WGSL changed; run this freshness test on macOS to check whether MSL needs regeneration"
    );
    assert!(
        UBER_METALLIB.starts_with(b"MTLB") && UBER_METALLIB.len() > 1024,
        "uber.metallib must be a valid Metal library binary"
    );
    assert_eq!(
        fnv1a64(UBER_METALLIB),
        UBER_METALLIB_FNV64,
        "crates/rune-render/src/shaders/uber.metallib does not match recorded hash; run scripts/precompile-metal-shaders.sh"
    );

    #[cfg(all(target_os = "macos", any(feature = "wgpu-metal-fallback", feature = "metal-wgsl-compiler")))]
    {
        let stride = std::mem::size_of::<super::super::Instance>() as u32;
        let (vs_msl, fs_msl, options_hash) = uber_msl(&wgsl, &UBER_VERTEX_ATTRS, stride);
        assert_eq!(
            uber_msl_hash(&vs_msl, &fs_msl).to_hex().as_str(),
            UBER_MSL_BLAKE3,
            "generated MSL or Metal compile flags changed; run scripts/precompile-metal-shaders.sh"
        );

        let wgsl_hash = uber_wgsl_hash(&wgsl).to_hex().to_string();
        assert!(uber_abi_hash() == UBER_ABI_FNV64
            && options_hash == UBER_MSL_OPTIONS_FNV64
            && wgsl_hash == UBER_WGSL_BLAKE3,
            "MSL is byte-identical; no Xcode or metallib regeneration needed. Paste these lines into crates/rune-render/src/uber/metallib_hash.rs:\n\
pub const UBER_ABI_FNV64: u64 = 0x{:016x};\n\
pub const UBER_MSL_OPTIONS_FNV64: u64 = 0x{options_hash:016x};\n\
pub const UBER_WGSL_BLAKE3: &str = \"{wgsl_hash}\";", uber_abi_hash());

        // Perturbing WGSL or vertex layout must change the hash so staleness cannot hide.
        let mut altered_wgsl = wgsl.to_owned();
        altered_wgsl.push_str("\n// perturbed\n");
        assert_ne!(uber_wgsl_hash(&altered_wgsl).to_hex().as_str(), UBER_WGSL_BLAKE3);

        let (vs_stride_changed, _, changed_options) = uber_msl(&wgsl, &UBER_VERTEX_ATTRS, stride + 16);
        assert_ne!(changed_options, options_hash);
        assert_ne!(
            uber_msl_hash(&vs_stride_changed, &fs_msl).to_hex().as_str(),
            UBER_MSL_BLAKE3
        );
    }
    #[cfg(all(target_os = "macos", feature = "metal-backend"))]
    {
        assert!(UBER_NATIVE_METALLIB.starts_with(b"MTLB") && UBER_NATIVE_METALLIB.len() > 1024);
        assert_eq!(fnv1a64(UBER_NATIVE_METALLIB), UBER_NATIVE_METALLIB_FNV64,
            "crates/rune-render/src/shaders/uber_native.metallib does not match recorded hash; run scripts/precompile-metal-shaders.sh");
        #[cfg(feature = "metal-wgsl-compiler")]
        assert_eq!(native_uber_msl_hash(&native_uber_msl(&wgsl)).to_hex().as_str(), UBER_NATIVE_MSL_BLAKE3,
            "the Metal backend's MSL or its compile flags changed; run scripts/precompile-metal-shaders.sh");
    }
    #[cfg(not(target_os = "macos"))]
    assert_eq!(uber_abi_hash(), UBER_ABI_FNV64,
        "descriptor fingerprint changed; run this test on macOS for exact replacement hash lines (no Xcode if MSL is unchanged)");
}

#[test]
fn precompiled_builtin_and_windfoil_metallibs_match_rune_wgsl() {
    if std::env::var_os("RUNE_METAL_CAPTURE").is_some() {
        return;
    }
    let windfoil_hash_rs = include_str!("../../../rune-render/src/uber/windfoil_hash.rs");
    let expected_windfoil = format!("WINDFOIL_WGSL_BLAKE3: &str = \"{}\";", super::super::uber_wgsl::WINDFOIL_BLAKE3);
    assert!(
        windfoil_hash_rs.contains(&expected_windfoil),
        "Windfoil uber WGSL changed (now {}); run scripts/precompile-metal-shaders.sh on a Mac",
        super::super::uber_wgsl::WINDFOIL_BLAKE3
    );

    let table = include_str!("../../../rune-gpu/src/metal/builtin_table.rs");
    fn parse_sources<'a>(src: &'a str, marker: &str) -> Vec<&'a str> {
        let block = src
            .split(marker)
            .nth(1)
            .and_then(|s| s.split("];").next())
            .unwrap_or_else(|| panic!("missing {marker}"));
        block.split('"').skip(1).step_by(2).collect()
    }
    let macos_recorded = parse_sources(table, "const MACOS_SOURCES:");
    let ios_recorded = parse_sources(table, "const IOS_SOURCES:");
    assert!(!macos_recorded.is_empty(), "builtin_table.rs MACOS_SOURCES must not be empty");
    assert!(!ios_recorded.is_empty(), "builtin_table.rs IOS_SOURCES must not be empty");

    let clip = include_str!("../../../rune-render/src/shaders/clip.wgsl");
    let core_shaders: [(&str, String); 3] = [
        (
            "rune/glyph_compact.wgsl",
            format!("{clip}\n{}", include_str!("../../../rune-render/src/shaders/glyph_compact.wgsl")),
        ),
        (
            "rune/glyph_compact_unfaded.wgsl",
            include_str!("../../../rune-render/src/shaders/glyph_compact_unfaded.wgsl").to_owned(),
        ),
        (
            "rune/surface_alpha.wgsl",
            include_str!("../../../rune-render/src/shaders/surface_alpha.wgsl").to_owned(),
        ),
    ];
    for (name, wgsl) in &core_shaders {
        let hash = super::super::builtin_wgsl_hash(wgsl);
        assert!(
            macos_recorded.binary_search(&hash.as_str()).is_ok(),
            "core built-in shader {name} (blake3 {hash}) is missing from MACOS_SOURCES in crates/rune-gpu/src/metal/builtin_table.rs; run scripts/precompile-metal-shaders.sh on a Mac"
        );
        assert!(
            ios_recorded.binary_search(&hash.as_str()).is_ok(),
            "core built-in shader {name} (blake3 {hash}) is missing from IOS_SOURCES in crates/rune-gpu/src/metal/builtin_table.rs; run scripts/precompile-metal-shaders.sh on a Mac"
        );
    }

    // Offscreen layer effects and backdrop blur live in lazy effects_table.rs, not core builtin_table.rs.
    let effects_table = include_str!("../../../rune-gpu/src/metal/effects_table.rs");
    let effects_recorded = parse_sources(effects_table, "const SOURCES:");
    assert!(!effects_recorded.is_empty(), "effects_table.rs SOURCES must not be empty");
    let effects_shaders: [(&str, String); 3] = [
        ("rune/backdrop_blur.wgsl", include_str!("../../../rune-render/src/shaders/backdrop_blur.wgsl").to_owned()),
        ("rune/backdrop_composite.wgsl", format!("{clip}\n{}", include_str!("../../../rune-render/src/shaders/backdrop_composite.wgsl"))),
        ("rune/layer_blur.wgsl", include_str!("../../../rune-render/src/shaders/layer_blur.wgsl").to_owned()),
    ];
    for (name, wgsl) in &effects_shaders {
        let hash = super::super::builtin_wgsl_hash(wgsl);
        assert!(
            macos_recorded.binary_search(&hash.as_str()).is_err()
                && ios_recorded.binary_search(&hash.as_str()).is_err(),
            "lazy effects shader {name} must not be duplicated in core builtin_table.rs"
        );
        assert!(
            effects_recorded.binary_search(&hash.as_str()).is_ok(),
            "lazy effects shader {name} (blake3 {hash}) is missing from crates/rune-gpu/src/metal/effects_table.rs; run scripts/precompile-metal-shaders.sh on a Mac"
        );
    }

    // Classic uber is loaded via uber_native.metallib on macOS and stays in IOS_SOURCES only.
    let uber_hash = super::super::builtin_wgsl_hash(super::super::uber_wgsl::classic());
    assert!(
        macos_recorded.binary_search(&uber_hash.as_str()).is_err(),
        "uber (classic) must be excluded from macOS builtin_table.rs MACOS_SOURCES"
    );
    assert!(
        ios_recorded.binary_search(&uber_hash.as_str()).is_ok(),
        "uber (classic) (blake3 {uber_hash}) is missing from IOS_SOURCES in crates/rune-gpu/src/metal/builtin_table.rs"
    );

    // rune-media/video.wgsl lives in rune-media's crate-local metal_table.rs, not core builtin_table.rs.
    let video_hash = super::super::builtin_wgsl_hash(include_str!("../../../rune-media/src/native_surface/video.wgsl"));
    let media_table = include_str!("../../../rune-media/src/native_surface/metal_table.rs");
    let media_recorded = parse_sources(media_table, "const SOURCES:");
    assert!(
        macos_recorded.binary_search(&video_hash.as_str()).is_err()
            && ios_recorded.binary_search(&video_hash.as_str()).is_err(),
        "rune-media/video.wgsl must not be duplicated in core builtin_table.rs"
    );
    assert!(
        media_recorded.binary_search(&video_hash.as_str()).is_ok(),
        "rune-media/video.wgsl (blake3 {video_hash}) is missing from crates/rune-media/src/native_surface/metal_table.rs"
    );
}

#[test]
fn semantic_fingerprint_tracks_descriptors_not_source_text() {
    let entries = uber_bind_entries();
    let vertex = uber_vertex_layout();
    let primitive = uber_primitive();
    let baseline = layout_hash(&entries, &vertex, primitive);
    let mut changed = entries;
    changed[0].visibility = rune_gpu::ShaderStages::VERTEX;
    assert_ne!(layout_hash(&changed, &vertex, primitive), baseline);
    changed = entries;
    changed[0].binding = 9;
    assert_ne!(layout_hash(&changed, &vertex, primitive), baseline);
    changed = entries;
    changed[4].ty = rune_gpu::BindingType::Sampler(rune_gpu::SamplerBindingType::NonFiltering);
    assert_ne!(layout_hash(&changed, &vertex, primitive), baseline);
    let mut changed_vertex = uber_vertex_layout();
    changed_vertex.array_stride += 16;
    assert_ne!(layout_hash(&entries, &changed_vertex, primitive), baseline);
    changed_vertex = uber_vertex_layout();
    changed_vertex.step_mode = rune_gpu::VertexStepMode::Vertex;
    assert_ne!(layout_hash(&entries, &changed_vertex, primitive), baseline);
    let mut attrs = UBER_VERTEX_ATTRS;
    attrs[0].offset += 4;
    changed_vertex = uber_vertex_layout();
    changed_vertex.attributes = &attrs;
    assert_ne!(layout_hash(&entries, &changed_vertex, primitive), baseline);
    let mut changed_primitive = primitive;
    changed_primitive.strip_index_format = Some(rune_gpu::IndexFormat::Uint32);
    assert_ne!(layout_hash(&entries, &vertex, changed_primitive), baseline);
    changed_primitive = primitive;
    changed_primitive.topology = rune_gpu::PrimitiveTopology::TriangleList;
    assert_ne!(layout_hash(&entries, &vertex, changed_primitive), baseline);
    let groups = [None];
    let mut layout = uber_pipeline_layout(&groups);
    layout.immediate_size = 16;
    assert_ne!(descriptor_hash(&entries, &vertex, primitive, layout.bind_group_layouts.len(), layout.immediate_size), baseline);
    assert_ne!(descriptor_hash(&entries, &vertex, primitive, 2, 0), baseline);
    // Labels, comments, and unrelated Rust source are deliberately not inputs.
    assert_eq!(layout_hash(&entries, &vertex, primitive), baseline);
    #[cfg(all(target_os = "macos", any(feature = "wgpu-metal-fallback", feature = "metal-wgsl-compiler")))]
    {
        let wgsl = uber_wgsl();
        let stride = vertex.array_stride as u32;
        let original = uber_msl(&wgsl, vertex.attributes, stride);
        let comment_only = uber_msl(&format!("{wgsl}\n// unrelated comment\n"), vertex.attributes, stride);
        assert_eq!(original, comment_only, "comment edits must not require a Metal compiler");
    }
}

#[cfg(all(target_os = "macos", feature = "wgpu-metal-fallback"))]
#[test]
fn uber_shader_loads_precompiled_metallib_and_falls_back_cleanly() {
    use super::super::{Gpu, OFFSCREEN_FORMAT, Renderer};

    if crate::gpu::backend::native_instance(&Gpu::wgpu_instance()) {
        // Under direct Metal (`metal-backend`), `Gpu::wgpu_instance()` is Rune's native Metal
        // backend, which loads `uber_native.metallib` without `PASSTHROUGH_SHADERS`
        // (verified by `native_backend_loads_its_metallib_and_falls_back_cleanly`).
        return;
    }
    let Some(gpu) = Gpu::test_headless_wgpu() else { return };
    assert!(
        gpu.device.features().contains(rune_gpu::Features::PASSTHROUGH_SHADERS),
        "Metal device must enable PASSTHROUGH_SHADERS"
    );

    let before = thread_loads();
    let _r_on = with_metallib_enabled(true, || Renderer::new(&gpu.device, OFFSCREEN_FORMAT));
    let after_on = thread_loads();
    assert_eq!(after_on, before + 1, "Renderer::new must load precompiled uber.metallib on macOS");

    let _r_off = with_metallib_enabled(false, || Renderer::new(&gpu.device, OFFSCREEN_FORMAT));
    let after_off = thread_loads();
    assert_eq!(after_off, after_on, "disabled metallib must fall back to WGSL");

    assert!(
        try_uber_metallib(&gpu.device, UBER_METALLIB, "stale-hash", |_| ()).is_none(),
        "hash mismatch must fall back"
    );
    assert!(
        try_uber_metallib(&gpu.device, b"not-mtlb", UBER_WGSL_BLAKE3, |_| ()).is_none(),
        "missing MTLB magic must fall back"
    );
    assert!(
        try_uber_metallib(&gpu.device, b"MTLBcorrupt-payload", UBER_WGSL_BLAKE3, |_| ()).is_none(),
        "foreign or corrupt metallib must be rejected before passing bytes to the driver"
    );

    // Device created without PASSTHROUGH_SHADERS must fall back cleanly to WGSL.
    let (no_pt_device, _no_pt_queue) = rune_core::task::block_on(gpu.adapter.request_device(
        &rune_gpu::DeviceDescriptor {
            label: Some("no-passthrough"),
            required_features: rune_gpu::Features::empty(),
            required_limits: rune_gpu::Limits::default(),
            experimental_features: Default::default(),
            memory_hints: rune_gpu::MemoryHints::Performance,
            trace: Default::default(),
        },
    ))
    .expect("device without passthrough");
    assert!(
        try_uber_metallib(&no_pt_device, UBER_METALLIB, UBER_WGSL_BLAKE3, |_| ()).is_none(),
        "device without PASSTHROUGH_SHADERS must fall back"
    );
    let _r_fallback = Renderer::new(&no_pt_device, OFFSCREEN_FORMAT);
}

#[cfg(all(target_os = "macos", feature = "metal-backend"))]
#[test]
#[allow(unsafe_code)]
fn native_backend_loads_its_metallib_and_falls_back_cleanly() {
    use super::super::{Gpu, OFFSCREEN_FORMAT, Renderer};

    let Some(gpu) = Gpu::test_on(crate::gpu::metal::instance()) else { return };
    let before = thread_loads();
    let _on = with_metallib_enabled(true, || Renderer::new(&gpu.device, OFFSCREEN_FORMAT));
    assert_eq!(thread_loads(), before + 1, "Renderer::new must load uber_native.metallib");

    assert!(try_uber_metallib(&gpu.device, UBER_METALLIB, UBER_WGSL_BLAKE3, |_| ()).is_none(),
        "wgpu-hal's vertex-pulling library must not load on Rune's backend");
    let module = |bytes: &'static [u8], names: &'static [&'static str]| {
        let entry_points: Vec<_> = names.iter().map(|&n| (n, [0u32; 3])).collect();
        gpu.device
            .create_shader_metallib(None, bytes, &entry_points)
            .is_ok_and(|module| crate::gpu::metal::module_ready(&module))
    };
    assert!(module(UBER_NATIVE_METALLIB, &["vs", "fs"]));
    assert!(!module(UBER_NATIVE_METALLIB, &["vs", "missing"]), "a missing function must fall back");
    assert!(!module(b"MTLBcorrupt-payload", &["vs", "fs"]), "a library Metal refuses must fall back");
}

#[cfg(all(target_os = "macos", feature = "wgpu-metal-fallback"))]
#[test]
fn pipeline_linkage_failure_retries_wgsl_without_uncaptured_error() {
    use super::super::{Blend, Gpu, OFFSCREEN_FORMAT, Renderer};

    if crate::gpu::backend::native_instance(&Gpu::wgpu_instance()) {
        return;
    }
    let Some(gpu) = Gpu::test_headless_wgpu() else { return };
    let renderer = with_metallib_enabled(false, || Renderer::new(&gpu.device, OFFSCREEN_FORMAT));
    let before = thread_loads();
    let mut attempts = 0;
    let (_shader, _pipeline) = with_metallib_enabled(true, || {
        uber_shader_and_pipeline(&gpu.device, |shader| {
            attempts += 1;
            // Loading the library succeeds; resolving this function fails in HAL's
            // load_shader at pipeline creation. The default uncaptured handler panics
            // if the pipeline is outside the fallback's error scopes.
            let entry = if attempts == 1 { "missing_vertex_entry" } else { "vs" };
            Renderer::pipeline(&gpu.device, &renderer.layout, shader, OFFSCREEN_FORMAT,
                entry, Blend::SourceOver)
        })
        .expect("WGSL fallback succeeds")
    });
    assert_eq!(attempts, 2, "a loaded library can still fail at pipeline creation");
    assert_eq!(thread_loads(), before,
        "a failed pipeline must not retain the passthrough shader");
}

/// The precompiled uber shader (a metallib on macOS, DXBC on Windows) and WGSL draw the same pixels.
#[cfg(any(all(target_os = "macos", feature = "wgpu-metal-fallback"), target_os = "windows"))]
#[test]
fn metallib_and_wgsl_render_identical_pixels() {
    #[cfg(target_os = "macos")]
    use super::with_metallib_enabled as with_precompiled;
    #[cfg(target_os = "windows")]
    use super::super::dxbc::with_dxbc_enabled as with_precompiled;
    use super::super::{
        Blend, ClipCurve, Gpu, Instance, KIND_GLYPH, KIND_GRADIENT, KIND_IMAGE, KIND_INSET,
        KIND_RADIAL,
        KIND_RECT, KIND_SEGMENT, KIND_SHADOW, KIND_TRIANGLE, LayerSpec, NO_CLIP,
        OFFSCREEN_FORMAT_LINEAR, Offscreen, Renderer, pack_fade,
    };
    use crate::{
        pixels::ImageAtlas,
        text::{ATLAS_SIZE, TextSystem},
    };
    use bytemuck::Zeroable;

    #[cfg(target_os = "macos")]
    if crate::gpu::backend::native_instance(&Gpu::wgpu_instance()) {
        return;
    }
    let Some(gpu) = Gpu::test_headless_wgpu() else { return };
    #[cfg(all(target_os = "macos", feature = "metal-backend"))]
    let Some(native) = Gpu::test_on(crate::gpu::metal::instance()) else { return };
    let (width, height) = (160u32, 120u32);

    let render_scene = |gpu: &Gpu, use_metallib: bool, format: rune_gpu::TextureFormat, srgb_blend: bool| {
        with_precompiled(use_metallib, || {
            let mut renderer = Renderer::new(&gpu.device, format);
            renderer.set_srgb_blend(srgb_blend);

            let mut text = TextSystem::default();
            text.atlas.data.resize((ATLAS_SIZE * ATLAS_SIZE) as usize, 0);
            for y in 0..16u32 {
                for x in 0..16u32 {
                    text.atlas.data[(y * ATLAS_SIZE + x) as usize] =
                        ((x * 15 + y * 9) & 0xff) as u8;
                }
            }
            text.atlas.dirty = Some((0, 16));

            let mut images = ImageAtlas::default();
            let px = crate::pixels::Pixels::new();
            px.set(
                4,
                4,
                (0..16)
                    .flat_map(|i| [200u8, (i * 12) as u8, 90, 255])
                    .collect(),
            );
            let placed = images.place(&px, [24.0, 24.0]).expect("place test pixels");
            renderer.upload_images(&gpu.device, &gpu.queue, &mut images);

            let mut instances = vec![
                // Rounded rect with border
                Instance {
                    rect: [8.0, 8.0, 44.0, 32.0],
                    radii: [8.0, 8.0, 8.0, 8.0],
                    fill: [0.2, 0.45, 0.85, 1.0],
                    border: [0.9, 0.95, 1.0, 1.0],
                    params: [2.0, KIND_RECT, 0.0, 0.0],
                    clip: NO_CLIP,
                    ..Instance::zeroed()
                },
                // Continuous-corner rect (negative radii) with edge fade
                Instance {
                    rect: [60.0, 8.0, 44.0, 32.0],
                    radii: [-10.0; 4],
                    fill: [0.85, 0.3, 0.4, 0.9],
                    params: [0.0, KIND_RECT, 0.0, 0.0],
                    clip: [58.0, 6.0, 106.0, 42.0],
                    fade: pack_fade([6.0, 6.0, 6.0, 6.0], [58.0, 6.0, 106.0, 42.0], [58.0, 6.0, 106.0, 42.0]),
                    ..Instance::zeroed()
                },
                // Drop shadow + inset shadow
                Instance {
                    rect: [112.0, 10.0, 36.0, 28.0],
                    radii: [6.0; 4],
                    fill: [0.0, 0.0, 0.0, 0.55],
                    params: [0.0, KIND_SHADOW, 6.0, 0.0],
                    clip: NO_CLIP,
                    ..Instance::zeroed()
                },
                Instance {
                    rect: [112.0, 10.0, 36.0, 28.0],
                    radii: [6.0; 4],
                    fill: [0.1, 0.1, 0.15, 0.5],
                    params: [2.0, KIND_INSET, 4.0, 0.0],
                    uv: [1.0, 2.0, 0.0, 0.0],
                    clip: NO_CLIP,
                    ..Instance::zeroed()
                },
                // Vertical gradient
                Instance {
                    rect: [8.0, 48.0, 44.0, 30.0],
                    radii: [6.0; 4],
                    fill: [0.15, 0.7, 0.55, 1.0],
                    border: [0.8, 0.8, 0.2, 1.0],
                    params: [1.5, KIND_GRADIENT, 0.0, 0.0],
                    uv: [0.05, 0.2, 0.35, 1.0],
                    clip: NO_CLIP,
                    ..Instance::zeroed()
                },
                // Stroke segment (round caps) + triangle
                Instance {
                    rect: [56.0, 48.0, 48.0, 30.0],
                    radii: [60.0, 52.0, 100.0, 74.0],
                    fill: [0.95, 0.6, 0.2, 1.0],
                    params: [2.5, KIND_SEGMENT, 1.0, 0.0],
                    clip: NO_CLIP,
                    ..Instance::zeroed()
                },
                Instance {
                    rect: [108.0, 48.0, 44.0, 30.0],
                    radii: [112.0, 74.0, 130.0, 50.0],
                    fill: [0.6, 0.35, 0.9, 0.95],
                    params: [7.0, KIND_TRIANGLE, 0.0, 0.0],
                    uv: [148.0, 74.0, 0.0, 0.0],
                    clip: NO_CLIP,
                    ..Instance::zeroed()
                },
                // Conic gradient
                Instance {
                    rect: [8.0, 82.0, 24.0, 24.0],
                    radii: [6.0; 4],
                    fill: [0.9, 0.2, 0.3, 1.0],
                    border: [0.2, 0.4, 0.95, 1.0],
                    params: [0.0, KIND_RADIAL, 0.0, 1.0],
                    uv: [12.0, 12.0, -1.0, 0.4],
                    clip: NO_CLIP,
                    ..Instance::zeroed()
                },
                // Glyph + image
                Instance {
                    rect: [12.0, 86.0, 16.0, 16.0],
                    fill: [1.0, 1.0, 1.0, 1.0],
                    params: [0.0, KIND_GLYPH, 0.0, 1.45],
                    uv: [0.0, 0.0, 16.0, 16.0],
                    clip: NO_CLIP,
                    ..Instance::zeroed()
                },
                Instance {
                    rect: [36.0, 84.0, 24.0, 24.0],
                    radii: [4.0; 4],
                    fill: [0.0, 0.0, 0.0, 0.9],
                    params: [placed.page as f32, KIND_IMAGE, 0.0, 0.0],
                    uv: placed.rect.map(|v| v as f32),
                    clip: NO_CLIP,
                    ..Instance::zeroed()
                },
            ];

            // Isolated layer with PlusLighter blend and rounded clip
            instances.push(Instance::begin_layer(
                [70.0, 82.0, 76.0, 30.0],
                [70.0, 82.0, 146.0, 112.0],
                LayerSpec {
                    opacity: 0.8,
                    blend: Blend::PlusLighter,
                    blur: 0.0,
                    clip_radius: 6.0,
                    clip_curve: ClipCurve::Circular,
                },
            ));
            instances.push(Instance {
                rect: [74.0, 86.0, 40.0, 22.0],
                radii: [5.0; 4],
                fill: [0.3, 0.5, 0.7, 0.85],
                params: [0.0, KIND_RECT, 0.0, 0.0],
                clip: NO_CLIP,
                ..Instance::zeroed()
            });
            instances.push(Instance {
                rect: [96.0, 86.0, 40.0, 22.0],
                radii: [5.0; 4],
                fill: [0.7, 0.3, 0.4, 0.85],
                params: [0.0, KIND_RECT, 0.0, 0.0],
                clip: NO_CLIP,
                ..Instance::zeroed()
            });
            instances.push(Instance::end_layer());

            renderer.prepare(&gpu.device, &gpu.queue, &mut text.atlas, &instances, (width, height));
            let target = Offscreen::with_format(&gpu.device, width, height, format);
            let mut encoder = gpu.device.create_command_encoder(&Default::default());
            renderer.draw(&mut encoder, &target.view, [0.08, 0.09, 0.12, 1.0]);
            target.copy(&mut encoder);
            renderer.submit(&gpu.queue, encoder);
            target.read(&gpu.device)
        })
    };

    for (format, srgb_blend) in [
        (OFFSCREEN_FORMAT_LINEAR, false),
        (rune_gpu::TextureFormat::Bgra8UnormSrgb, false),
        (rune_gpu::TextureFormat::Rgba8Unorm, true),
    ] {
        let metallib_pixels = render_scene(&gpu, true, format, srgb_blend);
        let wgsl_pixels = render_scene(&gpu, false, format, srgb_blend);
        assert_eq!(
            metallib_pixels, wgsl_pixels,
            "metallib and WGSL pixel output differed for format={format:?} srgb_blend={srgb_blend}"
        );
        #[cfg(all(target_os = "macos", feature = "metal-backend"))]
        for use_metallib in [true, false] {
            assert!(
                render_scene(&native, use_metallib, format, srgb_blend) == wgsl_pixels,
                "Rune's Metal backend and wgpu's differed for format={format:?} srgb_blend={srgb_blend} metallib={use_metallib}"
            );
        }
    }
}
