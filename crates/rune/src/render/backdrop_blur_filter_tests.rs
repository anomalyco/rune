//! Unit tests for composable 5×4 sRGB [`ColorMatrix`] vibrancy filter chains on
//! [`crate::BackdropBlur`] across builder composition, `cpu_boot` pixel parity, GPU parity,
//! WGSL/Naga uniform ABI validation, and core type-size invariants.

use std::mem::{align_of, offset_of, size_of};

use crate::color::srgb_decode;
use crate::render::cpu_boot::{Pixels, Scene, Target, drift, paint};
use crate::render::{
    BACKDROP_FILTER_PARAM, BackdropCompositeUniform, BackdropFilterDraw, Globals, Gpu, Kind,
    Offscreen, Renderer, pack_u64_f32, shader_consts,
};
use crate::runtime::Node;
use crate::{BackdropBlur, Color, ColorMatrix, El, Env, Runtime, Tx, el};

fn srgb_color(r: u8, g: u8, b: u8) -> Color {
    Color {
        r: srgb_decode(r as f32 / 255.0),
        g: srgb_decode(g as f32 / 255.0),
        b: srgb_decode(b as f32 / 255.0),
        a: 1.0,
    }
}

fn pixel_rgba_from_bgra(buf: &[u8], w: u32, x: u32, y: u32) -> [u8; 4] {
    let i = ((y * w + x) * 4) as usize;
    [buf[i + 2], buf[i + 1], buf[i], buf[i + 3]]
}

fn render_cpu_rt<S: 'static>(rt: &mut Runtime<S>, w: u32, h: u32, clear: [f32; 4]) -> Vec<u8> {
    let core = rt.core();
    let scene = Scene::new(&core.instances, &core.text.atlas, &core.images, (w, h), clear)
        .srgb_blend(core.srgb_blend())
        .fade_stops(core.fade_stops())
        .backdrop_filters(core.backdrop_filters());
    assert_eq!(scene.needs_gpu(), None, "top-level filtered BackdropBlur must paint natively on cpu_boot");
    let mut buf = vec![0u8; (w * h * 4) as usize];
    paint(&scene, &mut Target::new(&mut buf, w, h), 1).expect("cpu_boot paints filtered BackdropBlur");
    buf
}

fn render_gpu_rt<S: 'static>(gpu: &Gpu, rt: &mut Runtime<S>, w: u32, h: u32, clear: [f32; 4]) -> Vec<u8> {
    let format = rune_gpu::TextureFormat::Bgra8Unorm;
    let mut renderer = Renderer::new(&gpu.device, format);
    renderer.set_srgb_blend(true);
    let core = rt.core_mut();
    renderer.set_fade_stops(core.fade_stops());
    renderer.set_backdrop_filters(core.backdrop_filters());
    renderer.prepare_ui(&gpu.device, &gpu.queue, &mut core.text.atlas, &core.instances, (w, h));
    let target = Offscreen::with_format(&gpu.device, w, h, format);
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc, &target.view, clear);
    target.copy(&mut enc);
    renderer.submit(&gpu.queue, enc);
    target.read(&gpu.device)
}

#[test]
fn core_type_sizes_remain_within_budget() {
    assert_eq!(size_of::<El>(), 160, "El must remain strictly 160 bytes");
    #[cfg(target_pointer_width = "64")]
    assert!(size_of::<Node>() <= 104, "Node must remain <= 104 bytes");
    assert!(size_of::<Tx>() <= 400, "Tx must remain <= 400 bytes, got {}", size_of::<Tx>());
}

#[test]
fn backdrop_blur_builder_composes_and_defaults_to_identity() {
    assert_eq!(BackdropBlur::default().sigma(), 0.0);
    assert_eq!(BackdropBlur::default().matrix(), ColorMatrix::IDENTITY);

    let plain = BackdropBlur::new(16.0);
    assert_eq!(plain.sigma(), 16.0);
    assert_eq!(plain.matrix(), ColorMatrix::IDENTITY);
    assert_eq!(BackdropBlur::from(16.0), plain);

    // Non-finite or negative sigma clamps cleanly to 0.0.
    for bad in [-5.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert_eq!(BackdropBlur::new(bad).sigma(), 0.0);
    }

    // Composable vibrancy chain evaluates left-to-right via ColorMatrix::then.
    let vibrant = BackdropBlur::new(20.0).saturate(1.8).contrast(1.1);
    assert_eq!(vibrant.sigma(), 20.0);
    assert_eq!(
        vibrant.matrix(),
        ColorMatrix::saturate(1.8).then(ColorMatrix::contrast(1.1))
    );

    let full_chain = BackdropBlur::new(14.0)
        .brightness(1.15)
        .saturate(1.6)
        .contrast(1.05)
        .color_matrix(ColorMatrix::sepia(0.25));
    let expected = ColorMatrix::brightness(1.15)
        .then(ColorMatrix::saturate(1.6))
        .then(ColorMatrix::contrast(1.05))
        .then(ColorMatrix::sepia(0.25));
    assert_eq!(full_chain.matrix(), expected);

    // Non-finite ColorMatrix stages are ignored without poisoning the chain.
    let guarded = vibrant.color_matrix(ColorMatrix::from_array([f32::NAN; 20]));
    assert_eq!(guarded.matrix(), vibrant.matrix());

    // Zero sigma never allocates VisualCold on an untouched element.
    let empty = el().backdrop_blur(0.0);
    assert!(empty.vis.cold.is_empty(), "backdrop_blur(0.0) must not allocate VisualCold");

    // Identity filters stay on the zero-allocation, zero-overhead plain blur path.
    let plain_el = el().backdrop_blur(12.0);
    assert_eq!(plain_el.vis.backdrop_blur, 12.0);
    assert!(plain_el.vis.backdrop_color_matrix.is_none());

    let noop_el = el().backdrop_blur(BackdropBlur::new(12.0).saturate(1.0).contrast(1.0).brightness(1.0));
    assert_eq!(noop_el.vis.backdrop_blur, 12.0);
    assert!(noop_el.vis.backdrop_color_matrix.is_none());

    // Non-identity filter stores the composed matrix and clears cleanly on backdrop_blur(0.0).
    let filtered_el = el().backdrop_blur(vibrant);
    assert_eq!(filtered_el.vis.backdrop_blur, 20.0);
    assert_eq!(filtered_el.vis.backdrop_color_matrix.as_deref().copied(), Some(vibrant.matrix()));

    let cleared_el = filtered_el.backdrop_blur(0.0);
    assert_eq!(cleared_el.vis.backdrop_blur, 0.0);
    assert!(cleared_el.vis.backdrop_color_matrix.is_none());
}

#[test]
fn runtime_emits_zero_filters_for_identity_and_tracks_hash_for_filtered() {
    let env = Env::new(true, 1.0);
    let mut rt = Runtime::new(
        BackdropBlur::new(10.0),
        |blur, _| {
            el().size(80.0, 60.0)
                .fill(srgb_color(180, 100, 80))
                .child(el().absolute(10.0, 10.0).size(60.0, 40.0).backdrop_blur(*blur))
        },
        (80.0, 60.0),
        env,
    );
    rt.frame(0.0);
    assert!(rt.backdrop_filters().is_empty(), "plain blur emits zero BackdropFilterDraw entries");
    let plain_inst = rt
        .core()
        .instances
        .iter()
        .find(|i| i.kind() == Some(Kind::BackdropBlur))
        .expect("plain blur instance emitted");
    assert_eq!(plain_inst.params[2], 0.0);
    assert_eq!(plain_inst.uv, [0.0; 4]);

    // Switching to a vibrant filter emits one BackdropFilterDraw with matching instance index & hash.
    let vibrant = BackdropBlur::new(10.0).saturate(1.8).contrast(1.1);
    rt.state = vibrant;
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.backdrop_filters().len(), 1);
    let draw = rt.backdrop_filters()[0];
    assert_eq!(draw.matrix, vibrant.matrix());
    let filt_inst = &rt.core().instances[draw.instance as usize];
    assert_eq!(filt_inst.kind(), Some(Kind::BackdropBlur));
    assert_eq!(filt_inst.params[2], BACKDROP_FILTER_PARAM);
    assert_eq!(filt_inst.uv, pack_u64_f32(draw.state_hash));

    // Reduce Transparency skips both the blur record and its filter draw.
    rt.set_system_reduced_transparency(true);
    rt.frame(2.0 / 60.0);
    assert!(rt.backdrop_filters().is_empty());
    assert!(rt.core().instances.iter().all(|i| i.kind() != Some(Kind::BackdropBlur)));
}

#[test]
fn cpu_boot_pixels_match_exact_color_matrix_on_blurred_backdrop() {
    let (w, h) = (96u32, 64u32);
    // Muted warm chromatic background so saturate, contrast, grayscale, and brightness each shift
    // RGB channels distinctly without saturating straight to white or black.
    let bg = srgb_color(180, 110, 80);

    let run = |blur: BackdropBlur, tint: Option<Color>| -> [u8; 4] {
        let mut rt = Runtime::new(
            (w, h, bg, blur, tint),
            |&(w, h, bg, blur, tint), _| {
                let mut card = el().absolute(16.0, 12.0).size(64.0, 40.0).backdrop_blur(blur);
                if let Some(c) = tint {
                    card = card.fill(c);
                }
                el().size(w as f32, h as f32).fill(bg).child(card)
            },
            (w as f32, h as f32),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        let clear = rt.core().clear_color();
        let px = render_cpu_rt(&mut rt, w, h, clear);
        pixel_rgba_from_bgra(&px, w, 48, 32)
    };

    let identity_px = run(BackdropBlur::new(8.0), None);
    let id_norm = identity_px.map(|v| v as f32 / 255.0);

    let assert_matches_matrix = |label: &str, actual: [u8; 4], m: ColorMatrix| {
        let exp = m.apply_srgb(id_norm).map(|v| (v * 255.0).round() as u8);
        for ch in 0..4 {
            let diff = actual[ch].abs_diff(exp[ch]);
            assert!(
                diff <= 2,
                "{label}: channel {ch} actual={actual:?} expected={exp:?} (identity={identity_px:?})"
            );
        }
        assert_ne!(actual, identity_px, "{label} must visibly shift pixels relative to identity blur");
    };

    // 1. Grayscale (saturate(0.0)): R == G == B at BT.709 luminance.
    let gray_px = run(BackdropBlur::new(8.0).saturate(0.0), None);
    assert_matches_matrix("grayscale", gray_px, ColorMatrix::saturate(0.0));
    assert!(
        gray_px[0].abs_diff(gray_px[1]) <= 1 && gray_px[1].abs_diff(gray_px[2]) <= 1,
        "grayscale interior must be achromatic, got {gray_px:?}"
    );

    // 2. Composed vibrancy chain: saturate(1.8).contrast(1.1).
    let vibrant = BackdropBlur::new(8.0).saturate(1.8).contrast(1.1);
    let vibrant_px = run(vibrant, None);
    assert_matches_matrix("saturate(1.8).contrast(1.1)", vibrant_px, vibrant.matrix());

    // 3. Brightness darkening: brightness(0.5).
    let dim_px = run(BackdropBlur::new(8.0).brightness(0.5), None);
    assert_matches_matrix("brightness(0.5)", dim_px, ColorMatrix::brightness(0.5));

    // 4. ColorMatrix runs BEFORE the element's translucent tint fill composites over the blur.
    let tint = Color::WHITE.alpha(0.25);
    let tinted_gray = run(BackdropBlur::new(8.0).saturate(0.0), Some(tint));
    let gray_f = ColorMatrix::saturate(0.0).apply_srgb(id_norm);
    let tint_p = tint.premul_srgb(1.0);
    for ch in 0..3 {
        let exp = ((tint_p[ch] + gray_f[ch] * (1.0 - tint_p[3])) * 255.0).round() as u8;
        assert!(
            tinted_gray[ch].abs_diff(exp) <= 2,
            "tinted grayscale ch={ch}: got {tinted_gray:?}, expected ~{exp}"
        );
    }
}

#[test]
fn gpu_filtered_backdrop_blur_matches_cpu_boot_on_opaque_and_alpha_modifying_matrices() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let (w, h) = (128u32, 80u32);

    let cases: &[(&str, BackdropBlur, bool)] = &[
        ("vibrancy opaque", BackdropBlur::new(8.0).saturate(1.8).contrast(1.1), false),
        ("grayscale + brightness", BackdropBlur::new(6.0).saturate(0.0).brightness(1.2), false),
        ("alpha-modifying opacity", BackdropBlur::new(8.0).color_matrix(ColorMatrix::opacity(0.6)), true),
    ];

    for &(label, blur, transparent_bg) in cases {
        let mut rt = Runtime::new(
            (w, h, transparent_bg, blur),
            |&(w, h, transparent_bg, blur), _| {
                let mut root = el().size(w as f32, h as f32);
                if !transparent_bg {
                    root = root.fill(srgb_color(40, 60, 90));
                }
                root.child(el().absolute(0.0, 0.0).size(64.0, h as f32).fill(srgb_color(200, 90, 70)))
                    .child(el().absolute(64.0, 0.0).size(64.0, h as f32).fill(srgb_color(60, 175, 110)))
                    .child(
                        el().absolute(20.0, 14.0)
                            .size(88.0, 52.0)
                            .radius(10.0)
                            .backdrop_blur(blur)
                            .fill(Color::WHITE.alpha(0.15)),
                    )
            },
            (w as f32, h as f32),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);

        let clear = if transparent_bg { [0.0; 4] } else { rt.core().clear_color() };
        let cpu_px = render_cpu_rt(&mut rt, w, h, clear);
        let gpu_px = render_gpu_rt(&gpu, &mut rt, w, h, clear);
        let d = drift(
            Pixels::bgra(&cpu_px, w, h, w as usize * 4),
            Pixels::bgra(&gpu_px, w, h, w as usize * 4),
        );
        assert_eq!(d.over_two, 0, "{label}: GPU and cpu_boot filtered backdrop blur drifted: {d:?}");
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn filter_composite_wgsl_validates_with_naga_and_matches_uniform_abi() {
    use rune_wgsl::{FieldBinding, parse_and_validate, struct_layout};

    assert_eq!(size_of::<BackdropCompositeUniform>(), 96);
    assert!(align_of::<BackdropCompositeUniform>() <= 16);

    // Check packing & alpha-preservation classification.
    let m = ColorMatrix::saturate(1.8).then(ColorMatrix::contrast(1.1));
    let u = BackdropCompositeUniform::from_matrix([10.0, 20.0, 128.0, 64.0], m);
    assert_eq!(u.place, [10.0, 20.0, 128.0, 64.0]);
    assert!(u.preserves_alpha());
    let alpha_u = BackdropCompositeUniform::from_matrix([0.0; 4], ColorMatrix::opacity(0.5));
    assert!(!alpha_u.preserves_alpha());
    let luma_u = BackdropCompositeUniform::from_matrix([0.0; 4], ColorMatrix::luminance_to_alpha());
    assert!(!luma_u.preserves_alpha());

    // Validate WGSL and assert exact struct sizes & std140/WGSL field offsets.
    let source = rune_render_fx::backdrop_blur::filter_composite_wgsl();
    let module = parse_and_validate(&source)
        .unwrap_or_else(|e| panic!("filter_composite_wgsl validation failed: {e}"));

    let check_struct = |name: &str, expected_size: usize, expected_fields: &[(&str, usize)]| {
        let layout = struct_layout(&module, name)
            .unwrap_or_else(|| panic!("WGSL struct {name} not found"));
        assert_eq!(layout.size as usize, expected_size, "{name} size mismatch");
        assert_eq!(layout.fields.len(), expected_fields.len(), "{name} field count mismatch");
        for (member, &(field, off)) in layout.fields.iter().zip(expected_fields) {
            assert_eq!(member.name.as_str(), field, "{name}.{field} name mismatch");
            assert_eq!(member.offset as usize, off, "{name}.{field} offset mismatch");
        }
    };

    check_struct("Globals", size_of::<Globals>(), &[
        ("viewport", offset_of!(Globals, viewport)),
        ("pad", offset_of!(Globals, pad)),
        ("flags", offset_of!(Globals, flags)),
    ]);
    check_struct("BackdropCompositeUniform", size_of::<BackdropCompositeUniform>(), &[
        ("place", offset_of!(BackdropCompositeUniform, place)),
        ("r_row", offset_of!(BackdropCompositeUniform, r_row)),
        ("g_row", offset_of!(BackdropCompositeUniform, g_row)),
        ("b_row", offset_of!(BackdropCompositeUniform, b_row)),
        ("a_row", offset_of!(BackdropCompositeUniform, a_row)),
        ("bias", offset_of!(BackdropCompositeUniform, bias)),
    ]);

    // Verify vertex input @location(N) bindings agree with shader_consts.
    let in_s = struct_layout(&module, "In").expect("In struct");
    for &(field, loc) in &[
        ("rect", shader_consts::ATTR_RECT_LOC),
        ("radii", shader_consts::ATTR_RADII_LOC),
        ("fill", shader_consts::ATTR_FILL_LOC),
        ("clip", shader_consts::ATTR_CLIP_LOC),
        ("fade", shader_consts::ATTR_FADE_LOC),
    ] {
        let m = in_s.fields.iter().find(|m| m.name == field).expect(field);
        assert!(
            matches!(m.binding, Some(FieldBinding::Location { location, .. }) if location == loc),
            "In.{field} expected @location({loc}), got {:?}",
            m.binding
        );
    }

    // Sanity check BackdropFilterDraw hash stability across negative zero canonicalization.
    let mut neg = m.to_array();
    neg[3] = -0.0;
    let d1 = BackdropFilterDraw::new(3, m);
    let d2 = BackdropFilterDraw::new(3, ColorMatrix::from_array(neg));
    assert_eq!(d1, d2);
}

#[test]
fn backdrop_filter_pipelines_cache_in_device_cache_and_survive_idle_shader_drop() {
    use crate::render::OFFSCREEN_FORMAT;
    let Some(gpu) = Gpu::test_headless() else { return };
    crate::gpu::register_wgsl_compiler();
    let renderer_a = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let cache = crate::render::pipelines::cache::for_device(&gpu.device)
        .expect("headless GPU must register DevicePipelineCache");
    let precompiled = crate::render::pipelines::cache::pass_precompiled();

    let mut filter_a = crate::render::backdrop_blur::filter::BackdropFilterGpu::new(
        &gpu.device,
        &renderer_a.bind_layout,
        renderer_a.uber_key,
    );
    filter_a.ensure_composite(&gpu.device, OFFSCREEN_FORMAT);
    assert!(
        cache
            .get_backdrop_filter_pipeline(renderer_a.uber_key, OFFSCREEN_FORMAT, precompiled)
            .is_some(),
        "ensure_composite must populate DevicePipelineCache",
    );

    // Simulate a 5 s idle rest dropping retained ShaderModules while keeping RenderPipelines warm.
    filter_a.drop_shader_module();
    cache.drop_shader_modules();
    assert!(filter_a.shaders.is_none());

    // A second renderer on the same device must hit DevicePipelineCache without recreating shaders.
    let renderer_b = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let mut filter_b = crate::render::backdrop_blur::filter::BackdropFilterGpu::new(
        &gpu.device,
        &renderer_b.bind_layout,
        renderer_b.uber_key,
    );
    filter_b.ensure_composite(&gpu.device, OFFSCREEN_FORMAT);
    assert!(
        filter_b.shaders.is_none(),
        "cache hit after idle shader drop must not recreate or compile ShaderModules",
    );
    assert_eq!(filter_b.composites.len(), 1);

    // Cache-bypassed Classic renderer must compile WGSL against its Classic layout, never Windfoil DXBC.
    crate::render::pipelines::cache::without_cache(|| {
        let scope = gpu.device.push_error_scope(rune_gpu::ErrorFilter::Validation);
        let classic = Renderer::new_classic(&gpu.device, OFFSCREEN_FORMAT);
        let mut classic_filter = crate::render::backdrop_blur::filter::BackdropFilterGpu::new(
            &gpu.device,
            &classic.bind_layout,
            classic.uber_key,
        );
        classic_filter.ensure_composite(&gpu.device, OFFSCREEN_FORMAT);
        assert_eq!(classic_filter.composites.len(), 1);
        assert!(
            rune_core::task::block_on(scope.pop()).is_none(),
            "cache-bypassed Classic BackdropFilterGpu must emit zero validation errors",
        );
    });
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn prewarm_backdrop_blur_warms_filter_pipelines_without_allocating_filter_state() {
    use bytemuck::Zeroable;

    use crate::render::{
        Instance, KIND_BACKDROP_BLUR, KIND_RECT, NO_CLIP, OFFSCREEN_FORMAT, PrewarmEffects,
    };

    let Some(gpu) = Gpu::test_headless() else { return };
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    renderer.set_prewarm_effects(PrewarmEffects::BACKDROP_BLUR);
    let cache = crate::render::pipelines::cache::for_device(&gpu.device)
        .expect("headless GPU must register DevicePipelineCache");
    let precompiled = crate::render::pipelines::cache::pass_precompiled();
    let layer_fmt = renderer.layer_format();
    let target = Offscreen::new(&gpu.device, 64, 48);
    let mut atlas = crate::text::TextSystem::default().atlas;

    let rect = |bounds, fill| Instance {
        rect: bounds,
        fill,
        clip: NO_CLIP,
        params: [0.0, KIND_RECT, 0.0, 1.0],
        ..Instance::zeroed()
    };
    let draw = |renderer: &mut Renderer, atlas: &mut crate::text::Atlas, instances: &[Instance]| {
        renderer.prepare(&gpu.device, &gpu.queue, atlas, instances, (target.width, target.height));
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        renderer.draw(&mut enc, &target.view, [0.0; 4]);
        target.copy(&mut enc);
        renderer.submit(&gpu.queue, enc);
        target.read(&gpu.device)
    };

    // Frame 1: plain rect, then warm BACKDROP_BLUR off-thread.
    let _ = draw(&mut renderer, &mut atlas, &[rect([0.0, 0.0, 64.0, 48.0], [1.0, 0.0, 0.0, 1.0])]);
    #[cfg(target_os = "windows")]
    let (fallbacks, _tap) = {
        use std::sync::{Arc, Mutex};
        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let sink = Arc::clone(&seen);
        let guard = crate::tap_diagnostics(move |diag| {
            if diag.code() == crate::DiagnosticCode::ShaderPrecompiledFallback
                && diag.message().contains("backdrop blur filter composite")
            {
                sink.lock().unwrap().push(diag.message().to_owned());
            }
        });
        (seen, guard)
    };
    renderer.warm_effects(&gpu.device);
    renderer.wait_effect_warm();
    renderer.wait_pinned();

    #[cfg(target_os = "windows")]
    if gpu.backend() == rune_gpu::Backend::Dx12 {
        let list = fallbacks.lock().unwrap();
        assert!(list.is_empty(), "BACKDROP_BLUR filter prewarm fell back from DXBC: {:?}", *list);
    }

    // Both surface and layer-format filtered composite pipelines are cached with no retained
    // ShaderModules, and no BackdropBlur / BackdropFilterGpu GPU buffers are allocated yet.
    assert!(renderer.backdrop_blur_fx().is_none());
    let base = cache
        .get_backdrop_filter_base(renderer.uber_key, precompiled)
        .expect("BACKDROP_BLUR prewarm must cache BackdropFilterGpu base layouts");
    assert!(base.shaders.is_none(), "prewarmed BackdropFilterGpu must drop temporary shader modules");
    assert!(
        cache.get_backdrop_filter_pipeline(renderer.uber_key, OFFSCREEN_FORMAT, precompiled).is_some(),
        "BACKDROP_BLUR prewarm must cache surface-format filter composite pipelines",
    );
    assert!(
        cache.get_backdrop_filter_pipeline(renderer.uber_key, layer_fmt, precompiled).is_some(),
        "BACKDROP_BLUR prewarm must cache layer-format filter composite pipelines",
    );

    // First filtered BackdropBlur frame reuses the prewarmed pipelines with zero new compiles and
    // zero ShaderModule recreation.
    #[cfg(feature = "test-gpu-counters")]
    let before = gpu.device.get_internal_counters().hal.render_pipelines.read();
    let filtered = [
        rect([0.0, 0.0, 64.0, 48.0], [1.0, 0.0, 0.0, 1.0]),
        Instance {
            rect: [0.0, 0.0, 64.0, 48.0],
            fill: [0.0, 0.0, 0.0, 1.0],
            clip: NO_CLIP,
            params: [8.0, KIND_BACKDROP_BLUR, BACKDROP_FILTER_PARAM, 1.0],
            ..Instance::zeroed()
        },
    ];
    renderer.set_backdrop_filters(&[BackdropFilterDraw::new(1, ColorMatrix::saturate(0.0))]);
    let pixels = draw(&mut renderer, &mut atlas, &filtered);
    #[cfg(feature = "test-gpu-counters")]
    assert_eq!(
        gpu.device.get_internal_counters().hal.render_pipelines.read() - before,
        0,
        "first filtered backdrop blur frame must reuse prewarmed pipelines",
    );
    let filter_gpu = renderer
        .backdrop_blur_fx()
        .and_then(|b| b.filter.as_ref())
        .expect("filtered frame must instantiate BackdropFilterGpu");
    assert!(filter_gpu.shaders.is_none(), "cache hit must not recreate filter ShaderModules");
    let mid = ((24 * 64 + 32) * 4) as usize;
    let (c0, c1, c2) = (pixels[mid], pixels[mid + 1], pixels[mid + 2]);
    assert!(
        c0 > 20 && (c0 as i16 - c1 as i16).abs() <= 2 && (c1 as i16 - c2 as i16).abs() <= 2,
        "expected desaturated pixel, got {:?}",
        &pixels[mid..mid + 4],
    );
}
