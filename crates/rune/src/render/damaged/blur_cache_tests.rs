use bytemuck::Zeroable;

use super::*;
use crate::render::{Gpu, KIND_BACKDROP_BLUR, KIND_RECT, KeptDraw, NO_CLIP, OFFSCREEN_FORMAT};

fn rect_inst(rect: [f32; 4], fill: [f32; 4]) -> Instance {
    Instance {
        rect,
        fill,
        clip: NO_CLIP,
        params: [0.0, KIND_RECT, 0.0, 1.0],
        ..Instance::zeroed()
    }
}

fn rounded_blur_inst(rect: [f32; 4], radii: [f32; 4], sigma: f32, alpha: f32) -> Instance {
    Instance {
        rect,
        radii,
        fill: [0.0, 0.0, 0.0, alpha],
        clip: NO_CLIP,
        params: [sigma, KIND_BACKDROP_BLUR, 0.0, 1.0],
        ..Instance::zeroed()
    }
}

fn mode_ok() -> FrameRenderMode {
    FrameRenderMode { viewport_matches: true, dst_copy_src: true, srgb_blend: true, fade_stops: [0; 2], allow_layer_redraw: true }
}

fn sample_blur_cached(at: u32, rect_bounds: [i32; 4], bounds: [i32; 4], cache_eligible: bool, pyramid_cached: bool) -> BlurHazard {
    let inst = rounded_blur_inst([rect_bounds[0] as f32, rect_bounds[1] as f32, 80.0, 36.0], [8.0; 4], 10.0, 1.0);
    let mut words = [0u32; INSTANCE_WORDS];
    words.copy_from_slice(bytemuck::cast_slice(std::slice::from_ref(&inst)));
    BlurHazard {
        at,
        rect_bounds,
        bounds,
        instance_words: words,
        region_bits: f32x4_bits([bounds[0] as f32, bounds[1] as f32, bounds[2] as f32, bounds[3] as f32]),
        has_fade: false,
        prepared: true,
        is_root: true,
        enclosing: None,
        cache_eligible,
        pyramid_cached,
    }
}

fn striped_bg(size: (u32, u32)) -> Vec<Instance> {
    vec![
        rect_inst([0.0, 0.0, size.0 as f32, size.1 as f32], [0.08, 0.1, 0.14, 1.0]),
        rect_inst([20.0, 0.0, 40.0, size.1 as f32], [0.9, 0.25, 0.2, 1.0]),
        rect_inst([75.0, 0.0, 40.0, size.1 as f32], [0.2, 0.65, 0.95, 1.0]),
        rect_inst([130.0, 0.0, 40.0, size.1 as f32], [0.2, 0.85, 0.45, 1.0]),
    ]
}

fn render_armed(
    gpu: &Gpu,
    renderer: &mut Renderer,
    atlas: &mut crate::text::Atlas,
    instances: &[Instance],
    rects: Option<&[[u32; 4]]>,
    clear: [f32; 4],
    size: (u32, u32),
) -> (Vec<u8>, super::super::Drawn) {
    let texture = gpu.device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some("blur-cache-test-target"),
        size: rune_gpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format: OFFSCREEN_FORMAT,
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT
            | rune_gpu::TextureUsages::COPY_DST
            | rune_gpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = texture.create_view(&Default::default());
    let readback = rune_staging::Readback::new(&gpu.device, "blur-cache-test-readback", size.0, size.1, 4);
    if let Some(rects) = rects {
        renderer.arm_damage_culled(&gpu.device, &gpu.queue, instances, rects, clear, size, OFFSCREEN_FORMAT, true);
    }
    renderer.prepare_ui(&gpu.device, &gpu.queue, atlas, instances, size);
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    renderer.draw(&mut encoder, &view, clear);
    let drawn = renderer.damage_drawn();
    readback.copy_from(&mut encoder, &texture);
    renderer.submit(&gpu.queue, encoder);
    (readback.read(&gpu.device), drawn)
}

fn render_fresh(
    gpu: &Gpu,
    atlas: &mut crate::text::Atlas,
    instances: &[Instance],
    clear: [f32; 4],
    size: (u32, u32),
) -> Vec<u8> {
    let mut fresh = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    render_armed(gpu, &mut fresh, atlas, instances, None, clear, size).0
}

#[test]
fn blur_hits_rects_reuses_cached_pyramid_only_when_after_blur_and_cached() {
    let empty_layers = LayerHazards::default();
    let rect_hit = [[58, 30, 64, 46]];
    let halo_only = [[58, 60, 64, 80]];
    let after = BlurPrefix { first_changed: Some(4), allow_seed_halo: false };
    let at_blur = BlurPrefix { first_changed: Some(3), allow_seed_halo: false };
    let before = BlurPrefix { first_changed: Some(2), allow_seed_halo: false };
    let seed = BlurPrefix { first_changed: None, allow_seed_halo: true };

    let cached = sample_blur_cached(3, [39, 19, 121, 57], [7, 0, 153, 89], true, true);
    let uncached = sample_blur_cached(3, [39, 19, 121, 57], [7, 0, 153, 89], true, false);
    let ineligible = sample_blur_cached(3, [39, 19, 121, 57], [7, 0, 153, 89], false, false);
    let prev = RetainedHazards { blurs: vec![cached.clone()], srgb_blend: true, ..Default::default() };

    // Valid cached pyramid + strictly after blur -> stays partial even on rect_bounds overlap.
    assert_eq!(check_hazards_for_rects(Some(&prev), &[cached.clone()], &empty_layers, &rect_hit, mode_ok(), after), Ok(()));
    // Uncached pyramid -> rejects rect_bounds overlap, still allows halo-only after blur.
    assert_eq!(check_hazards_for_rects(Some(&prev), &[uncached.clone()], &empty_layers, &rect_hit, mode_ok(), after), Err("backdrop blur"));
    assert_eq!(check_hazards_for_rects(Some(&prev), &[uncached], &empty_layers, &halo_only, mode_ok(), after), Ok(()));
    // Mutation at/before blur, unknown prefix, changed fade_stops, or shifted index -> always aborts.
    assert_eq!(check_hazards_for_rects(Some(&prev), &[cached.clone()], &empty_layers, &rect_hit, mode_ok(), at_blur), Err("backdrop blur"));
    assert_eq!(check_hazards_for_rects(Some(&prev), &[cached.clone()], &empty_layers, &rect_hit, mode_ok(), before), Err("backdrop blur"));
    assert_eq!(check_hazards_for_rects(Some(&prev), &[cached.clone()], &empty_layers, &rect_hit, mode_ok(), BlurPrefix::NONE), Err("backdrop blur"));
    let fade_changed = FrameRenderMode { fade_stops: [1, 2], ..mode_ok() };
    assert_eq!(check_hazards_for_rects(Some(&prev), &[cached.clone()], &empty_layers, &rect_hit, fade_changed, after), Err("backdrop blur"));
    let shifted = sample_blur_cached(4, [39, 19, 121, 57], [7, 0, 153, 89], true, true);
    assert_eq!(
        check_hazards_for_rects(Some(&prev), &[shifted], &empty_layers, &rect_hit, mode_ok(), BlurPrefix { first_changed: Some(5), allow_seed_halo: false }),
        Err("backdrop blur"),
    );
    // Seed frame allows rect_bounds overlap only when cache_eligible && allow_seed_halo.
    assert_eq!(check_hazards_for_rects(None, &[cached.clone()], &empty_layers, &rect_hit, mode_ok(), seed), Ok(()));
    assert_eq!(check_hazards_for_rects(None, &[cached], &empty_layers, &rect_hit, mode_ok(), BlurPrefix::NONE), Err("backdrop blur"));
    assert_eq!(check_hazards_for_rects(None, &[ineligible], &empty_layers, &rect_hit, mode_ok(), seed), Err("backdrop blur"));
}

#[test]
fn gpu_partial_damage_reuses_cached_backdrop_blur_on_foreground_updates_with_zero_blur_passes() {
    let Some(gpu) = Gpu::test_headless() else { return };
    rune_render::backdrop_blur::register_backdrop_blur();
    let size = (240, 180);
    let mut rt = crate::Runtime::new((), |_: &(), _| crate::el().size(1.0, 1.0), (1.0, 1.0), crate::Env::default());
    rt.frame(0.0);
    let atlas = &mut rt.core_mut().text.atlas;

    // Rounded frosted header [32, 16, 128, 44] with sigma=10 + glass tint + foreground caret/hover
    // overlapping both the interior and the rounded top-left corner of the blur quad.
    let header_blur = rounded_blur_inst([32.0, 16.0, 128.0, 44.0], [10.0; 4], 10.0, 0.92);
    let glass_tint = Instance {
        rect: [32.0, 16.0, 128.0, 44.0],
        radii: [10.0; 4],
        fill: [0.15, 0.18, 0.24, 0.35],
        clip: NO_CLIP,
        params: [0.0, KIND_RECT, 0.0, 1.0],
        ..Instance::zeroed()
    };
    let footer_blur = rounded_blur_inst([32.0, 124.0, 128.0, 36.0], [8.0; 4], 8.0, 1.0);
    let caret_dirty = [[62u32, 26, 8, 22], [30, 14, 18, 18]];

    // Verify both opaque clear (`source_over` composite) and transparent clear (`erase + add` composite),
    // and both 1-blur and single-batch 2-blur scenes.
    for (clear, with_footer) in [
        ([0.05, 0.05, 0.08, 1.0], false),
        ([0.0, 0.0, 0.0, 0.0], false),
        ([0.05, 0.05, 0.08, 1.0], true),
    ] {
        let build = |caret_col: [f32; 4], corner_hover: [f32; 4]| {
            let mut v = if clear[3] == 0.0 {
                vec![
                    rect_inst([20.0, 0.0, 40.0, size.1 as f32], [0.9, 0.25, 0.2, 0.75]),
                    rect_inst([75.0, 0.0, 40.0, size.1 as f32], [0.2, 0.65, 0.95, 0.75]),
                ]
            } else {
                striped_bg(size)
            };
            v.push(header_blur);
            if with_footer {
                v.push(footer_blur);
            }
            v.push(glass_tint);
            v.push(rect_inst([64.0, 28.0, 2.0, 18.0], caret_col));
            v.push(rect_inst([34.0, 18.0, 10.0, 10.0], corner_hover));
            v
        };

        let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
        let f1 = build([1.0, 1.0, 1.0, 1.0], [0.2, 0.4, 0.9, 0.25]);
        // Frame 1 (Priming Whole) & Frame 2 (Behind -> Current Whole) seed retained + pyramid even
        // when the dirty rects already overlap header_blur's rect_bounds.
        assert_eq!(render_armed(&gpu, &mut renderer, atlas, &f1, Some(&caret_dirty), clear, size).1, Ok(KeptDraw::Whole));
        let (p2, d2) = render_armed(&gpu, &mut renderer, atlas, &f1, Some(&caret_dirty), clear, size);
        assert_eq!(d2, Ok(KeptDraw::Whole));
        assert_eq!(p2, render_fresh(&gpu, atlas, &f1, clear, size));
        assert_eq!(renderer.backdrop_blur_fx().unwrap().batch_count(), 1);
        let passes_after_seed = renderer.backdrop_blur_encoded_passes();
        assert!(passes_after_seed > 0, "seed frame must encode blur pyramid");

        // Frames 3..4: foreground caret blink + rounded-corner hover update strictly after blur ->
        // stays Partial, runs 0 blur downsample/upsample passes, and matches full-frame bit-for-bit.
        for (caret_col, hover_col) in [
            ([0.0, 0.0, 0.0, 0.0], [0.9, 0.5, 0.1, 0.45]),
            ([1.0, 1.0, 1.0, 1.0], [0.1, 0.8, 0.4, 0.3]),
        ] {
            let next = build(caret_col, hover_col);
            let (px, drawn) = render_armed(&gpu, &mut renderer, atlas, &next, Some(&caret_dirty), clear, size);
            assert_eq!(drawn, Ok(KeptDraw::Partial), "clear={clear:?} with_footer={with_footer}");
            assert_eq!(
                renderer.backdrop_blur_encoded_passes(),
                passes_after_seed,
                "foreground partial damage must run 0 backdrop-blur passes",
            );
            assert_eq!(px, render_fresh(&gpu, atlas, &next, clear, size));
        }
    }
}

#[test]
fn gpu_partial_damage_backdrop_blur_falls_back_on_background_mutation_eviction_and_multi_batch() {
    let Some(gpu) = Gpu::test_headless() else { return };
    rune_render::backdrop_blur::register_backdrop_blur();
    let size = (240, 160);
    let clear = [0.05, 0.05, 0.08, 1.0];
    let mut rt = crate::Runtime::new((), |_: &(), _| crate::el().size(1.0, 1.0), (1.0, 1.0), crate::Env::default());
    rt.frame(0.0);
    let atlas = &mut rt.core_mut().text.atlas;

    // 1. Background mutation before `b.at` inside `+3σ` halo (and behind blur rect) must recompute.
    let blur = rounded_blur_inst([48.0, 24.0, 80.0, 36.0], [6.0; 4], 10.0, 1.0);
    let build = |halo_bg: [f32; 4], far_bg: [f32; 4], caret: [f32; 4]| {
        let mut v = striped_bg(size);
        v.push(rect_inst([136.0, 32.0, 12.0, 16.0], halo_bg)); // inside +3σ halo of blur (x=128..160)
        v.push(rect_inst([210.0, 120.0, 16.0, 16.0], far_bg)); // strictly disjoint from blur
        v.push(blur);
        v.push(rect_inst([72.0, 34.0, 2.0, 16.0], caret));
        v
    };
    let caret_dirty = [[70u32, 32, 6, 20]];
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let s1 = build([0.9, 0.2, 0.2, 1.0], [0.2, 0.2, 0.9, 1.0], [1.0, 1.0, 1.0, 1.0]);
    for _ in 0..2 {
        assert_eq!(render_armed(&gpu, &mut renderer, atlas, &s1, Some(&caret_dirty), clear, size).1, Ok(KeptDraw::Whole));
    }
    let passes_before = renderer.backdrop_blur_encoded_passes();
    let s_bg_halo = build([0.1, 0.95, 0.3, 1.0], [0.2, 0.2, 0.9, 1.0], [1.0, 1.0, 1.0, 1.0]);
    let (px_bg, d_bg) = render_armed(&gpu, &mut renderer, atlas, &s_bg_halo, Some(&[[134, 30, 16, 20]]), clear, size);
    assert_eq!(d_bg, Err("backdrop blur"));
    assert!(renderer.backdrop_blur_encoded_passes() > passes_before, "background halo edit must recompute blur");
    assert_eq!(px_bg, render_fresh(&gpu, atlas, &s_bg_halo, clear, size));

    // 2. Pyramid eviction (`drop_pyramid`) invalidates cached reuse even when retained is Current.
    let mut r_evict = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    for _ in 0..2 {
        assert_eq!(render_armed(&gpu, &mut r_evict, atlas, &s1, Some(&caret_dirty), clear, size).1, Ok(KeptDraw::Whole));
    }
    r_evict.backdrop_blur_fx_mut().unwrap().drop_pyramid();
    let passes_evict = r_evict.backdrop_blur_encoded_passes();
    let s_caret = build([0.9, 0.2, 0.2, 1.0], [0.2, 0.2, 0.9, 1.0], [0.1, 0.1, 0.1, 1.0]);
    let (px_ev, d_ev) = render_armed(&gpu, &mut r_evict, atlas, &s_caret, Some(&caret_dirty), clear, size);
    assert_eq!(d_ev, Err("backdrop blur"));
    assert!(r_evict.backdrop_blur_encoded_passes() > passes_evict, "evicted pyramid must recompute");
    assert_eq!(px_ev, render_fresh(&gpu, atlas, &s_caret, clear, size));

    // 3. Prior disjoint partial mutation before `b.at` conservatively invalidates cached reuse on later rect overlap.
    let mut r_dirty_prefix = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    for _ in 0..2 {
        assert_eq!(render_armed(&gpu, &mut r_dirty_prefix, atlas, &s1, Some(&caret_dirty), clear, size).1, Ok(KeptDraw::Whole));
    }
    let s_far = build([0.9, 0.2, 0.2, 1.0], [0.95, 0.95, 0.1, 1.0], [1.0, 1.0, 1.0, 1.0]);
    assert_eq!(render_armed(&gpu, &mut r_dirty_prefix, atlas, &s_far, Some(&[[208, 118, 20, 20]]), clear, size).1, Ok(KeptDraw::Partial));
    let s_far_caret = build([0.9, 0.2, 0.2, 1.0], [0.95, 0.95, 0.1, 1.0], [0.2, 0.9, 0.9, 1.0]);
    let (px_dp, d_dp) = render_armed(&gpu, &mut r_dirty_prefix, atlas, &s_far_caret, Some(&caret_dirty), clear, size);
    assert_eq!(d_dp, Err("backdrop blur"));
    assert_eq!(px_dp, render_fresh(&gpu, atlas, &s_far_caret, clear, size));

    // 4. Multi-batch frame (`batches.len() == 2`, batch 1 overwrites batch 0 in `Pyramid.up[0]`)
    //    must reject foreground overlap on batch 0 and match full-frame pixels bit-for-bit.
    let build_multi = |caret: [f32; 4]| {
        let mut v = striped_bg(size);
        v.push(rounded_blur_inst([24.0, 20.0, 64.0, 36.0], [4.0; 4], 8.0, 1.0)); // batch 0
        v.push(rect_inst([112.0, 20.0, 64.0, 36.0], [0.85, 0.4, 0.1, 0.6])); // overlaps batch 1's region -> forces split
        v.push(rounded_blur_inst([112.0, 20.0, 64.0, 36.0], [4.0; 4], 8.0, 1.0)); // batch 1 (overwrites up[0])
        v.push(rect_inst([48.0, 30.0, 2.0, 16.0], caret)); // strictly after both blurs, inside batch 0's rect
        v
    };
    let mut r_multi = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let m1 = build_multi([1.0, 1.0, 1.0, 1.0]);
    let far_dirty = [[210u32, 120, 20, 20]];
    for _ in 0..2 {
        assert_eq!(render_armed(&gpu, &mut r_multi, atlas, &m1, Some(&far_dirty), clear, size).1, Ok(KeptDraw::Whole));
    }
    assert_eq!(r_multi.backdrop_blur_fx().unwrap().batch_count(), 2);
    let m2 = build_multi([0.1, 0.9, 0.9, 1.0]);
    let (px_m, d_m) = render_armed(&gpu, &mut r_multi, atlas, &m2, Some(&[[46, 28, 6, 20]]), clear, size);
    assert_eq!(d_m, Err("backdrop blur"));
    assert_eq!(px_m, render_fresh(&gpu, atlas, &m2, clear, size));
}

fn render_whole_owned(
    gpu: &Gpu,
    renderer: &mut Renderer,
    atlas: &mut crate::text::Atlas,
    instances: &[Instance],
    clear: [f32; 4],
    size: (u32, u32),
) -> (Vec<u8>, rune_render::FrameDrawStats) {
    let target = Offscreen::with_format(&gpu.device, size.0, size.1, OFFSCREEN_FORMAT);
    renderer.prepare_ui(&gpu.device, &gpu.queue, atlas, instances, size);
    renderer.reset_frame_draw_stats();
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    renderer.draw(&mut encoder, &target.view, clear);
    let stats = renderer.take_frame_draw_stats();
    target.copy(&mut encoder);
    renderer.submit(&gpu.queue, encoder);
    (target.read(&gpu.device), stats)
}

fn image_inst(rect: [f32; 4], page: usize, uv: [u32; 4]) -> Instance {
    Instance {
        rect,
        fill: [0.0, 0.0, 0.0, 1.0],
        params: [page as f32, KIND_IMAGE, 0.0, 1.0],
        uv: uv.map(|v| v as f32),
        clip: NO_CLIP,
        ..Instance::zeroed()
    }
}

fn cached_layer_begin(rect: [f32; 4], clip: [f32; 4], node_id: u64, sig: u64) -> Instance {
    let mut layer = Instance::begin_layer(rect, clip, LayerSpec::default());
    layer.params[3] = 1.0;
    layer.radii = pack_u64_f32(node_id);
    layer.uv = pack_u64_f32(sig);
    layer
}

#[test]
fn gpu_owned_pass_reuses_backdrop_blur_during_nested_sheet_scroll_filter_and_mobile_tbdr() {
    let Some(gpu) = Gpu::test_headless() else { return };
    rune_render::backdrop_blur::register_backdrop_blur();
    let mut rt = crate::Runtime::new((), |_: &(), _| crate::el().size(1.0, 1.0), (1.0, 1.0), crate::Env::default());
    rt.frame(0.0);
    let atlas = &mut rt.core_mut().text.atlas;
    let clear = [0.05, 0.06, 0.09, 1.0];

    // 1. Plain nested frosted sheet scroll on ActivePass::Owned: 0 blur passes, 1 main pass, 0 splits.
    let size = (240u32, 180u32);
    let sheet_blur = rounded_blur_inst([24.0, 20.0, 192.0, 140.0], [12.0; 4], 10.0, 0.92);
    let sheet_tint = Instance {
        rect: [24.0, 20.0, 192.0, 140.0],
        radii: [12.0; 4],
        fill: [0.12, 0.14, 0.2, 0.35],
        clip: NO_CLIP,
        params: [0.0, KIND_RECT, 0.0, 1.0],
        ..Instance::zeroed()
    };
    let build_sheet = |scroll_y: f32, filter_param: f32, filter_uv: [f32; 4]| {
        let mut v = striped_bg(size);
        let mut blur = sheet_blur;
        blur.params[2] = filter_param;
        blur.uv = filter_uv;
        v.push(blur);
        v.push(sheet_tint);
        for row in 0..4u32 {
            let y = 32.0 + row as f32 * 30.0 - scroll_y;
            let c = 0.25 + row as f32 * 0.18;
            v.push(Instance {
                rect: [36.0, y, 168.0, 22.0],
                radii: [4.0; 4],
                fill: [c, 0.4, 1.0 - c * 0.5, 0.9],
                clip: [24.0, 20.0, 216.0, 160.0],
                params: [0.0, KIND_RECT, 0.0, 1.0],
                ..Instance::zeroed()
            });
        }
        v
    };

    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    renderer.attach_gpu(&gpu);
    let s0 = build_sheet(0.0, 0.0, [0.0; 4]);
    let (p0, stats0) = render_whole_owned(&gpu, &mut renderer, atlas, &s0, clear, size);
    assert_eq!(p0, render_fresh(&gpu, atlas, &s0, clear, size));
    let passes_seed = renderer.backdrop_blur_encoded_passes();
    assert!(passes_seed > 0, "seed frame must encode backdrop blur pyramid");
    assert!(stats0.render_passes > 1, "seed frame must split main pass");

    for scroll_y in [6.0, 14.0, 23.0] {
        let next = build_sheet(scroll_y, 0.0, [0.0; 4]);
        let (px, stats) = render_whole_owned(&gpu, &mut renderer, atlas, &next, clear, size);
        assert_eq!(renderer.backdrop_blur_encoded_passes(), passes_seed, "scroll_y={scroll_y}: 0 blur passes");
        assert_eq!(stats.render_passes, 1, "scroll_y={scroll_y}: unsplit single main pass");
        assert_eq!(px, render_fresh(&gpu, atlas, &next, clear, size), "scroll_y={scroll_y}: bit-for-bit parity");
    }

    // 2. ColorMatrix vibrancy filter on frosted sheet scroll: 0 blur passes, 1 main pass, parity.
    let matrix = crate::ColorMatrix::saturate(1.75).then(crate::ColorMatrix::contrast(1.1));
    let filter_draw = BackdropFilterDraw::new(4, matrix);
    let filter_uv = pack_u64_f32(filter_draw.state_hash);
    let mut r_filter = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    r_filter.attach_gpu(&gpu);
    r_filter.set_backdrop_filters(&[filter_draw]);
    let f0 = build_sheet(0.0, BACKDROP_FILTER_PARAM, filter_uv);
    let (_, _) = render_whole_owned(&gpu, &mut r_filter, atlas, &f0, clear, size);
    let filter_passes = r_filter.backdrop_blur_encoded_passes();
    assert!(filter_passes > 0);
    let f1 = build_sheet(12.0, BACKDROP_FILTER_PARAM, filter_uv);
    r_filter.set_backdrop_filters(&[filter_draw]);
    let (px_f, stats_f) = render_whole_owned(&gpu, &mut r_filter, atlas, &f1, clear, size);
    assert_eq!(r_filter.backdrop_blur_encoded_passes(), filter_passes, "filtered scroll must run 0 blur passes");
    assert_eq!(stats_f.render_passes, 1, "filtered scroll must keep 1 unsplit main pass");
    let mut fresh_f = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    fresh_f.set_backdrop_filters(&[filter_draw]);
    let (expected_f, _) = render_whole_owned(&gpu, &mut fresh_f, atlas, &f1, clear, size);
    assert_eq!(px_f, expected_f, "filtered scroll must match fresh Renderer::new bit-for-bit");

    // 3. MobileTbdr > 8 MiB viewport (1600x1400 = 8.96 MiB): large sheet scroll stays on whole-frame
    //    ActivePass::Owned with 0 blur passes, 1 main pass, and bit-for-bit parity.
    let big = (1600u32, 1400u32);
    let big_build = |scroll_y: f32| {
        vec![
            rect_inst([0.0, 0.0, big.0 as f32, big.1 as f32], [0.06, 0.08, 0.12, 1.0]),
            rect_inst([240.0, 0.0, 320.0, big.1 as f32], [0.85, 0.25, 0.2, 1.0]),
            rect_inst([760.0, 0.0, 320.0, big.1 as f32], [0.2, 0.65, 0.9, 1.0]),
            rounded_blur_inst([200.0, 120.0, 1200.0, 1100.0], [16.0; 4], 12.0, 0.9),
            rect_inst([240.0, 200.0 - scroll_y, 1120.0, 180.0], [0.9, 0.85, 0.2, 0.85]),
        ]
    };
    let mut r_tbdr = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    r_tbdr.attach_gpu(&gpu);
    r_tbdr.set_retained_damage_policy(RetainedDamagePolicy::MobileTbdr);
    let big_target = Offscreen::with_format(&gpu.device, big.0, big.1, OFFSCREEN_FORMAT);
    let big_dirty = [[200u32, 120, 1200, 1100]];
    let b0 = big_build(0.0);
    r_tbdr.arm_damage_culled(&gpu.device, &gpu.queue, &b0, &big_dirty, clear, big, OFFSCREEN_FORMAT, true);
    r_tbdr.prepare_ui(&gpu.device, &gpu.queue, atlas, &b0, big);
    let mut enc0 = gpu.device.create_command_encoder(&Default::default());
    r_tbdr.draw(&mut enc0, &big_target.view, clear);
    r_tbdr.submit(&gpu.queue, enc0);
    let tbdr_passes = r_tbdr.backdrop_blur_encoded_passes();
    assert!(tbdr_passes > 0);

    let b1 = big_build(24.0);
    r_tbdr.arm_damage_culled(&gpu.device, &gpu.queue, &b1, &big_dirty, clear, big, OFFSCREEN_FORMAT, true);
    r_tbdr.prepare_ui(&gpu.device, &gpu.queue, atlas, &b1, big);
    r_tbdr.reset_frame_draw_stats();
    let mut enc1 = gpu.device.create_command_encoder(&Default::default());
    r_tbdr.draw(&mut enc1, &big_target.view, clear);
    let tbdr_stats = r_tbdr.take_frame_draw_stats();
    big_target.copy(&mut enc1);
    r_tbdr.submit(&gpu.queue, enc1);
    assert_eq!(r_tbdr.backdrop_blur_encoded_passes(), tbdr_passes, "MobileTbdr >8 MiB scroll must run 0 blur passes");
    assert_eq!(tbdr_stats.render_passes, 1, "MobileTbdr >8 MiB scroll must stay in 1 unsplit main pass");
    assert_eq!(big_target.read(&gpu.device), render_fresh(&gpu, atlas, &b1, clear, big));

    // 4. draw_armed catch-up whole draw preserves k.hazards.pyramid_epoch when reusing cached blur.
    let mut r_armed = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    r_armed.attach_gpu(&gpu);
    r_armed.set_retained_damage_policy(RetainedDamagePolicy::Standard);
    let caret_dirty = [[40u32, 30, 160, 26]];
    assert_eq!(render_armed(&gpu, &mut r_armed, atlas, &s0, Some(&caret_dirty), clear, size).1, Ok(KeptDraw::Whole));
    let armed_passes = r_armed.backdrop_blur_encoded_passes();
    assert!(armed_passes > 0);
    // Frame 2 (Behind -> Current catch-up Whole) reuses Frame 1's pyramid with 0 blur passes and
    // preserves `k.hazards.pyramid_epoch` so Frame 3 stays Partial with 0 blur passes too.
    let (p2, d2) = render_armed(&gpu, &mut r_armed, atlas, &s0, Some(&caret_dirty), clear, size);
    assert_eq!(d2, Ok(KeptDraw::Whole));
    assert_eq!(r_armed.backdrop_blur_encoded_passes(), armed_passes, "catch-up whole draw must reuse pyramid");
    assert_eq!(p2, render_fresh(&gpu, atlas, &s0, clear, size));
    let s1 = build_sheet(4.0, 0.0, [0.0; 4]);
    let (p3, d3) = render_armed(&gpu, &mut r_armed, atlas, &s1, Some(&[[34, 24, 174, 130]]), clear, size);
    assert_eq!(d3, Ok(KeptDraw::Partial), "preserved pyramid_epoch must keep subsequent foreground frame Partial");
    assert_eq!(r_armed.backdrop_blur_encoded_passes(), armed_passes, "subsequent partial frame must run 0 blur passes");
    assert_eq!(p3, render_fresh(&gpu, atlas, &s1, clear, size));
}

#[test]
fn gpu_owned_pass_backdrop_blur_invalidates_on_bg_rect_images_page64_shader_and_cache() {
    let Some(gpu) = Gpu::test_headless() else { return };
    rune_render::backdrop_blur::register_backdrop_blur();
    let size = (240u32, 160u32);
    let clear = [0.05, 0.05, 0.08, 1.0];
    let mut rt = crate::Runtime::new((), |_: &(), _| crate::el().size(1.0, 1.0), (1.0, 1.0), crate::Env::default());
    rt.frame(0.0);
    let atlas = &mut rt.core_mut().text.atlas;
    let blur = rounded_blur_inst([32.0, 20.0, 140.0, 80.0], [8.0; 4], 10.0, 0.95);

    // 1. Background Rect mutation <= blur.at immediately invalidates cached blur.
    let mut r_bg = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    r_bg.attach_gpu(&gpu);
    let bg_scene = |bg_col: [f32; 4], fg_x: f32| {
        vec![
            rect_inst([0.0, 0.0, size.0 as f32, size.1 as f32], [0.08, 0.1, 0.14, 1.0]),
            rect_inst([40.0, 24.0, 60.0, 60.0], bg_col),
            blur,
            rect_inst([fg_x, 40.0, 20.0, 20.0], [0.95, 0.95, 0.2, 1.0]),
        ]
    };
    let a1 = bg_scene([0.9, 0.15, 0.15, 1.0], 50.0);
    let _ = render_whole_owned(&gpu, &mut r_bg, atlas, &a1, clear, size);
    let p_bg = r_bg.backdrop_blur_encoded_passes();
    let a2 = bg_scene([0.1, 0.9, 0.25, 1.0], 50.0);
    let (px_bg, _) = render_whole_owned(&gpu, &mut r_bg, atlas, &a2, clear, size);
    assert!(r_bg.backdrop_blur_encoded_passes() > p_bg, "bg rect mutation <= blur.at must recompute");
    assert_eq!(px_bg, render_fresh(&gpu, atlas, &a2, clear, size));

    // 2. Real ImageAtlas + Pixels in-place updates: foreground page (> blur.at) keeps 0 blur passes,
    //    background page (<= blur.at) immediately invalidates and matches fresh Renderer::new.
    let mut images = crate::pixels::ImageAtlas::default();
    let bg_px = crate::pixels::Pixels::new();
    bg_px.set(32, 32, [230, 30, 30, 255].repeat(32 * 32));
    let fg_px = crate::pixels::Pixels::new();
    fg_px.set(1025, 4, [30, 120, 240, 255].repeat(1025 * 4));
    let p_bg_img = images.place(&bg_px, [32.0, 32.0]).expect("place bg_px");
    let p_fg_img = images.place(&fg_px, [1025.0, 4.0]).expect("place fg_px on distinct page");
    assert_ne!(p_bg_img.page, p_fg_img.page, "fg_px must sit on a distinct atlas page");

    let mut r_img = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    r_img.attach_gpu(&gpu);
    r_img.upload_images(&gpu.device, &gpu.queue, &mut images);
    let img_scene = vec![
        rect_inst([0.0, 0.0, size.0 as f32, size.1 as f32], [0.05, 0.05, 0.08, 1.0]),
        image_inst([40.0, 24.0, 64.0, 64.0], p_bg_img.page, p_bg_img.rect),
        blur,
        image_inst([50.0, 40.0, 80.0, 16.0], p_fg_img.page, p_fg_img.rect),
    ];
    let _ = render_whole_owned(&gpu, &mut r_img, atlas, &img_scene, clear, size);
    let passes_img = r_img.backdrop_blur_encoded_passes();

    // Update foreground Pixels in place (> blur.at) -> 0 blur passes + 1 main pass + parity.
    fg_px.set(1025, 4, [240, 220, 40, 255].repeat(1025 * 4));
    let p_fg_img2 = images.place(&fg_px, [1025.0, 4.0]).expect("re-place fg_px");
    assert_eq!(p_fg_img2.page, p_fg_img.page);
    r_img.upload_images(&gpu.device, &gpu.queue, &mut images);
    let (px_fg_upd, stats_fg) = render_whole_owned(&gpu, &mut r_img, atlas, &img_scene, clear, size);
    assert_eq!(r_img.backdrop_blur_encoded_passes(), passes_img, "fg image page update must keep 0 blur passes");
    assert_eq!(stats_fg.render_passes, 1);
    let mut fresh_img = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    fresh_img.upload_images(&gpu.device, &gpu.queue, &mut images);
    assert_eq!(px_fg_upd, render_whole_owned(&gpu, &mut fresh_img, atlas, &img_scene, clear, size).0);

    // Update background Pixels in place (<= blur.at) -> must recompute blur + parity.
    bg_px.set(32, 32, [20, 235, 60, 255].repeat(32 * 32));
    let p_bg_img2 = images.place(&bg_px, [32.0, 32.0]).expect("re-place bg_px");
    assert_eq!(p_bg_img2.page, p_bg_img.page);
    r_img.upload_images(&gpu.device, &gpu.queue, &mut images);
    let (px_bg_upd, _) = render_whole_owned(&gpu, &mut r_img, atlas, &img_scene, clear, size);
    assert!(r_img.backdrop_blur_encoded_passes() > passes_img, "bg image page update must recompute blur");
    let mut fresh_img2 = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    fresh_img2.upload_images(&gpu.device, &gpu.queue, &mut images);
    assert_eq!(px_bg_upd, render_whole_owned(&gpu, &mut fresh_img2, atlas, &img_scene, clear, size).0);

    // 3. Page >= 63 (page 64 before blur vs page 65 after blur): zero 63-page bitmask aliasing.
    let mut r_hi = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    r_hi.attach_gpu(&gpu);
    r_hi.images.resize_with(66, || None);
    r_hi.layers_fx_mut().resize_image_versions(66);
    let hi_scene = vec![
        rect_inst([0.0, 0.0, size.0 as f32, size.1 as f32], [0.05, 0.05, 0.08, 1.0]),
        image_inst([40.0, 24.0, 40.0, 40.0], 64, [0, 0, 16, 16]),
        blur,
        image_inst([100.0, 40.0, 40.0, 20.0], 65, [0, 0, 16, 16]),
    ];
    let _ = render_whole_owned(&gpu, &mut r_hi, atlas, &hi_scene, clear, size);
    let passes_hi = r_hi.backdrop_blur_encoded_passes();
    r_hi.layers_fx_mut().bump_image_page_content(65);
    let _ = render_whole_owned(&gpu, &mut r_hi, atlas, &hi_scene, clear, size);
    assert_eq!(r_hi.backdrop_blur_encoded_passes(), passes_hi, "page 65 (> blur.at) must not alias page 64");
    r_hi.layers_fx_mut().bump_image_page_content(64);
    let _ = render_whole_owned(&gpu, &mut r_hi, atlas, &hi_scene, clear, size);
    assert!(r_hi.backdrop_blur_encoded_passes() > passes_hi, "page 64 (<= blur.at) must invalidate immediately");

    // 4. El::shader < blur.at: stable shader reuses blur; time/state update invalidates immediately.
    const TIME_WGSL: &str = "@fragment fn fs_main(in: RuneShaderIn) -> @location(0) vec4<f32> { let s = rune_sample(in.uv); let t = clamp(u_rune.time, 0.0, 1.0); return vec4<f32>(mix(s.rgb, vec3<f32>(0.0, 1.0, 0.0), t), s.a); }";
    let shader_spec = crate::ShaderSpec::new(TIME_WGSL);
    let build_shader = |time: f32, fg_x: f32| {
        let draw = ElementShaderDraw::new(
            1,
            shader_spec.clone(),
            [64.0, 64.0],
            [40.0, 24.0, 64.0, 64.0],
            1.0,
            time,
            [[0.0; 4]; 16],
            0,
        );
        let mut marker = Instance::begin_layer([40.0, 24.0, 64.0, 64.0], NO_CLIP, LayerSpec::default());
        marker.params[3] = LAYER_SHADER_PARAM;
        marker.uv = pack_u64_f32(draw.state_hash);
        let insts = vec![
            rect_inst([0.0, 0.0, size.0 as f32, size.1 as f32], [0.06, 0.07, 0.1, 1.0]),
            marker,
            rect_inst([40.0, 24.0, 64.0, 64.0], [0.9, 0.1, 0.1, 1.0]),
            Instance::end_layer(),
            blur,
            rect_inst([fg_x, 42.0, 20.0, 20.0], [0.9, 0.9, 0.9, 1.0]),
        ];
        (draw, insts)
    };
    let mut r_sh = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    r_sh.attach_gpu(&gpu);
    r_sh.set_sync_element_shaders(true);
    let (sh_d0, sh_i0) = build_shader(0.0, 50.0);
    r_sh.set_element_shaders(&[sh_d0]);
    let _ = render_whole_owned(&gpu, &mut r_sh, atlas, &sh_i0, clear, size);
    let passes_sh = r_sh.backdrop_blur_encoded_passes();
    let (sh_d1, sh_i1) = build_shader(0.0, 74.0);
    r_sh.set_element_shaders(&[sh_d1]);
    let (px_sh1, _) = render_whole_owned(&gpu, &mut r_sh, atlas, &sh_i1, clear, size);
    assert_eq!(r_sh.backdrop_blur_encoded_passes(), passes_sh, "unchanged El::shader < blur.at must reuse blur");
    let mut fresh_sh1 = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    fresh_sh1.set_sync_element_shaders(true);
    fresh_sh1.set_element_shaders(&[build_shader(0.0, 74.0).0]);
    assert_eq!(px_sh1, render_whole_owned(&gpu, &mut fresh_sh1, atlas, &sh_i1, clear, size).0);

    let (sh_d2, sh_i2) = build_shader(1.0, 74.0);
    r_sh.set_element_shaders(&[sh_d2]);
    let (px_sh2, _) = render_whole_owned(&gpu, &mut r_sh, atlas, &sh_i2, clear, size);
    assert!(r_sh.backdrop_blur_encoded_passes() > passes_sh, "mutated El::shader < blur.at must invalidate blur");
    let mut fresh_sh2 = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    fresh_sh2.set_sync_element_shaders(true);
    fresh_sh2.set_element_shaders(&[build_shader(1.0, 74.0).0]);
    assert_eq!(px_sh2, render_whole_owned(&gpu, &mut fresh_sh2, atlas, &sh_i2, clear, size).0);

    // 5. El::cache < blur.at: settled Cached layer reuses blur (0 blur passes, 1 main pass);
    //    mutating El::cache sig/content invalidates immediately.
    let build_cache = |sig: u64, fill: [f32; 4], fg_x: f32| {
        vec![
            rect_inst([0.0, 0.0, size.0 as f32, size.1 as f32], [0.06, 0.07, 0.1, 1.0]),
            cached_layer_begin([40.0, 24.0, 64.0, 64.0], NO_CLIP, 99, sig),
            rect_inst([40.0, 24.0, 64.0, 64.0], fill),
            Instance::end_layer(),
            blur,
            rect_inst([fg_x, 42.0, 20.0, 20.0], [0.95, 0.85, 0.2, 1.0]),
        ]
    };
    let mut r_cache = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    r_cache.attach_gpu(&gpu);
    let c0 = build_cache(1, [0.9, 0.2, 0.2, 1.0], 50.0);
    let _ = render_whole_owned(&gpu, &mut r_cache, atlas, &c0, clear, size); // Render
    let _ = render_whole_owned(&gpu, &mut r_cache, atlas, &c0, clear, size); // Cached transition
    let passes_cache = r_cache.backdrop_blur_encoded_passes();
    let c1 = build_cache(1, [0.9, 0.2, 0.2, 1.0], 82.0);
    let (px_c1, stats_c1) = render_whole_owned(&gpu, &mut r_cache, atlas, &c1, clear, size);
    assert_eq!(r_cache.backdrop_blur_encoded_passes(), passes_cache, "settled El::cache < blur.at must reuse blur");
    assert_eq!(stats_c1.render_passes, 1, "settled El::cache + cached blur must run 1 unsplit main pass");
    assert_eq!(px_c1, render_fresh(&gpu, atlas, &c1, clear, size));

    let c2 = build_cache(2, [0.15, 0.85, 0.35, 1.0], 82.0);
    let (px_c2, _) = render_whole_owned(&gpu, &mut r_cache, atlas, &c2, clear, size);
    assert!(r_cache.backdrop_blur_encoded_passes() > passes_cache, "mutated El::cache < blur.at must invalidate blur");
    assert_eq!(px_c2, render_fresh(&gpu, atlas, &c2, clear, size));
}

#[test]
fn gpu_owned_pass_backdrop_blur_fails_closed_on_clear_draw_over_dropped_encoder_evict_and_detached() {
    let Some(gpu) = Gpu::test_headless() else { return };
    rune_render::backdrop_blur::register_backdrop_blur();
    let size = (200u32, 120u32);
    let mut rt = crate::Runtime::new((), |_: &(), _| crate::el().size(1.0, 1.0), (1.0, 1.0), crate::Env::default());
    rt.frame(0.0);
    let atlas = &mut rt.core_mut().text.atlas;
    let scene = vec![
        rect_inst([24.0, 16.0, 40.0, 88.0], [0.9, 0.25, 0.2, 0.6]),
        rounded_blur_inst([20.0, 16.0, 160.0, 88.0], [8.0; 4], 10.0, 0.95),
        rect_inst([80.0, 48.0, 24.0, 24.0], [0.95, 0.95, 0.95, 1.0]),
    ];

    // 1. Clear color change WITHOUT calling prepare() must recompute blur immediately.
    let mut r = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    r.attach_gpu(&gpu);
    let clear_a = [0.05, 0.05, 0.1, 1.0];
    let clear_b = [0.85, 0.9, 0.95, 1.0];
    let _ = render_whole_owned(&gpu, &mut r, atlas, &scene, clear_a, size);
    let passes_a = r.backdrop_blur_encoded_passes();
    let target_b = Offscreen::with_format(&gpu.device, size.0, size.1, OFFSCREEN_FORMAT);
    let mut enc_b = gpu.device.create_command_encoder(&Default::default());
    r.draw(&mut enc_b, &target_b.view, clear_b);
    target_b.copy(&mut enc_b);
    r.submit(&gpu.queue, enc_b);
    assert!(r.backdrop_blur_encoded_passes() > passes_a, "clear color change without prepare() must recompute");
    assert_eq!(target_b.read(&gpu.device), render_fresh(&gpu, atlas, &scene, clear_b, size));

    // 2. draw_over (LoadOp::Load) must never reuse a cleared-pass cached blur pyramid.
    let passes_before_over = r.backdrop_blur_encoded_passes();
    let over_target = Offscreen::with_format(&gpu.device, size.0, size.1, OFFSCREEN_FORMAT);
    let mut enc_over = gpu.device.create_command_encoder(&Default::default());
    {
        let _clear = enc_over.begin_render_pass(&rune_gpu::RenderPassDescriptor {
            label: Some("draw_over seed"),
            color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                view: &over_target.view,
                depth_slice: None,
                resolve_target: None,
                ops: rune_gpu::Operations {
                    load: rune_gpu::LoadOp::Clear(rune_gpu::Color { r: 0.1, g: 0.8, b: 0.2, a: 1.0 }),
                    store: rune_gpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
    }
    r.draw_over(&mut enc_over, &over_target.view);
    r.submit(&gpu.queue, enc_over);
    assert!(r.backdrop_blur_encoded_passes() > passes_before_over, "draw_over (LoadOp::Load) must recompute");

    // 3. Dropped unsubmitted CommandEncoder fails closed -> next frame must recompute blur.
    let mut r_drop = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    r_drop.attach_gpu(&gpu);
    let drop_target = Offscreen::with_format(&gpu.device, size.0, size.1, OFFSCREEN_FORMAT);
    r_drop.prepare_ui(&gpu.device, &gpu.queue, atlas, &scene, size);
    {
        let mut dropped_enc = gpu.device.create_command_encoder(&Default::default());
        r_drop.draw(&mut dropped_enc, &drop_target.view, clear_a);
        // Intentionally drop `dropped_enc` without calling `submit`.
    }
    let passes_after_drop = r_drop.backdrop_blur_encoded_passes();
    assert!(passes_after_drop > 0);
    let (px_rec, _) = render_whole_owned(&gpu, &mut r_drop, atlas, &scene, clear_a, size);
    assert!(r_drop.backdrop_blur_encoded_passes() > passes_after_drop, "dropped encoder must fail closed");
    assert_eq!(px_rec, render_fresh(&gpu, atlas, &scene, clear_a, size));

    // 4. drop_pyramid() invalidates cached reuse on the next whole-frame draw.
    let passes_before_evict = r_drop.backdrop_blur_encoded_passes();
    r_drop.backdrop_blur_fx_mut().unwrap().drop_pyramid();
    let (px_ev, _) = render_whole_owned(&gpu, &mut r_drop, atlas, &scene, clear_a, size);
    assert!(r_drop.backdrop_blur_encoded_passes() > passes_before_evict, "drop_pyramid() must recompute");
    assert_eq!(px_ev, render_fresh(&gpu, atlas, &scene, clear_a, size));

    // 5. Detached Renderer::new (without attach_gpu) stays fail-closed on Owned passes.
    let mut r_det = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let _ = render_whole_owned(&gpu, &mut r_det, atlas, &scene, clear_a, size);
    let passes_det = r_det.backdrop_blur_encoded_passes();
    let _ = render_whole_owned(&gpu, &mut r_det, atlas, &scene, clear_a, size);
    assert!(r_det.backdrop_blur_encoded_passes() > passes_det, "detached renderer must fail closed");
    // 6. Out-of-order submission: held unsubmitted reader reusing pyramid A must NOT sample
    //    pyramid B when a newer frame prepares/encodes/submits pyramid B first.
    let mut r_ooo = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    r_ooo.attach_gpu(&gpu);
    let scene_a = vec![
        rect_inst([0.0, 0.0, size.0 as f32, size.1 as f32], [0.95, 0.1, 0.1, 1.0]),
        rounded_blur_inst([20.0, 16.0, 160.0, 88.0], [8.0; 4], 10.0, 0.95),
        rect_inst([80.0, 48.0, 20.0, 20.0], [0.95, 0.95, 0.95, 1.0]),
    ];
    let scene_a_scroll = vec![
        rect_inst([0.0, 0.0, size.0 as f32, size.1 as f32], [0.95, 0.1, 0.1, 1.0]),
        rounded_blur_inst([20.0, 16.0, 160.0, 88.0], [8.0; 4], 10.0, 0.95),
        rect_inst([104.0, 48.0, 20.0, 20.0], [0.95, 0.95, 0.95, 1.0]),
    ];
    let scene_b = vec![
        rect_inst([0.0, 0.0, size.0 as f32, size.1 as f32], [0.1, 0.95, 0.15, 1.0]),
        rounded_blur_inst([20.0, 16.0, 160.0, 88.0], [8.0; 4], 10.0, 0.95),
        rect_inst([80.0, 48.0, 20.0, 20.0], [0.95, 0.95, 0.95, 1.0]),
    ];
    let _ = render_whole_owned(&gpu, &mut r_ooo, atlas, &scene_a, clear_a, size);
    let passes_ooo = r_ooo.backdrop_blur_encoded_passes();
    // Encode enc_a reusing pyramid A and hold it unsubmitted.
    let target_a = Offscreen::with_format(&gpu.device, size.0, size.1, OFFSCREEN_FORMAT);
    r_ooo.prepare_ui(&gpu.device, &gpu.queue, atlas, &scene_a_scroll, size);
    let mut enc_a = gpu.device.create_command_encoder(&Default::default());
    r_ooo.draw(&mut enc_a, &target_a.view, clear_a);
    target_a.copy(&mut enc_a);
    assert_eq!(r_ooo.backdrop_blur_encoded_passes(), passes_ooo, "held enc_a must reuse pyramid A");
    // Encode and submit newer scene B first (allocates a fresh pyramid while enc_a holds A).
    let (px_b, _) = render_whole_owned(&gpu, &mut r_ooo, atlas, &scene_b, clear_a, size);
    assert_eq!(px_b, render_fresh(&gpu, atlas, &scene_b, clear_a, size));
    // Now submit held enc_a out of order: must still match scene_a_scroll (red), never scene_b (green).
    r_ooo.submit(&gpu.queue, enc_a);
    assert_eq!(
        target_a.read(&gpu.device),
        render_fresh(&gpu, atlas, &scene_a_scroll, clear_a, size),
        "out-of-order held reader must preserve pyramid A pixels",
    );

    // 7. upload_images() WITHOUT prepare() must invalidate cached blur immediately.
    let mut img_atlas = crate::pixels::ImageAtlas::default();
    let live_px = crate::pixels::Pixels::new();
    live_px.set(16, 16, [240, 20, 20, 255].repeat(16 * 16));
    let placed = img_atlas.place(&live_px, [16.0, 16.0]).expect("place live_px");
    let mut r_up = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    r_up.attach_gpu(&gpu);
    r_up.upload_images(&gpu.device, &gpu.queue, &mut img_atlas);
    let up_scene = vec![
        rect_inst([0.0, 0.0, size.0 as f32, size.1 as f32], [0.05, 0.05, 0.08, 1.0]),
        image_inst([24.0, 16.0, 80.0, 80.0], placed.page, placed.rect),
        rounded_blur_inst([20.0, 16.0, 160.0, 88.0], [8.0; 4], 10.0, 0.95),
    ];
    let _ = render_whole_owned(&gpu, &mut r_up, atlas, &up_scene, clear_a, size);
    let passes_up = r_up.backdrop_blur_encoded_passes();
    live_px.set(16, 16, [20, 235, 50, 255].repeat(16 * 16));
    let _ = img_atlas.place(&live_px, [16.0, 16.0]).expect("re-place live_px");
    r_up.upload_images(&gpu.device, &gpu.queue, &mut img_atlas);
    // Draw directly WITHOUT calling prepare_ui() again.
    let target_up = Offscreen::with_format(&gpu.device, size.0, size.1, OFFSCREEN_FORMAT);
    let mut enc_up = gpu.device.create_command_encoder(&Default::default());
    r_up.draw(&mut enc_up, &target_up.view, clear_a);
    target_up.copy(&mut enc_up);
    r_up.submit(&gpu.queue, enc_up);
    assert!(r_up.backdrop_blur_encoded_passes() > passes_up, "upload_images without prepare must recompute blur");
    let mut fresh_up = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    fresh_up.upload_images(&gpu.device, &gpu.queue, &mut img_atlas);
    assert_eq!(target_up.read(&gpu.device), render_whole_owned(&gpu, &mut fresh_up, atlas, &up_scene, clear_a, size).0);

    // 8. Partial-damage blur reuse fails closed on GPU error_gen bump.
    #[cfg(not(target_arch = "wasm32"))]
    {
    let mut r_err = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    r_err.attach_gpu(&gpu);
    r_err.set_retained_damage_policy(RetainedDamagePolicy::Standard);
    let fg_dirty = [[78u32, 46, 28, 28]];
    for _ in 0..2 {
        assert_eq!(render_armed(&gpu, &mut r_err, atlas, &scene, Some(&fg_dirty), clear_a, size).1, Ok(KeptDraw::Whole));
    }
    let passes_err = r_err.backdrop_blur_encoded_passes();
    gpu.bump_error_gen();
    let mut scene_fg = scene.clone();
    scene_fg[2].fill = [0.2, 0.9, 0.9, 1.0];
    let (px_err, d_err) = render_armed(&gpu, &mut r_err, atlas, &scene_fg, Some(&fg_dirty), clear_a, size);
    assert_eq!(d_err, Err("backdrop blur"), "error_gen bump must fail closed on partial blur reuse");
    assert!(r_err.backdrop_blur_encoded_passes() > passes_err, "error_gen bump must recompute blur");
    assert_eq!(px_err, render_fresh(&gpu, atlas, &scene_fg, clear_a, size));
    }
}