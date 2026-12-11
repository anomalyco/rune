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
    let texture = gpu.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("blur-cache-test-target"),
        size: wgpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: OFFSCREEN_FORMAT,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT
            | wgpu::TextureUsages::COPY_DST
            | wgpu::TextureUsages::COPY_SRC,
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
        assert_eq!(renderer.backdrop_blur.as_ref().unwrap().batch_count(), 1);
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
    r_evict.backdrop_blur.as_mut().unwrap().drop_pyramid();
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
    assert_eq!(r_multi.backdrop_blur.as_ref().unwrap().batch_count(), 2);
    let m2 = build_multi([0.1, 0.9, 0.9, 1.0]);
    let (px_m, d_m) = render_armed(&gpu, &mut r_multi, atlas, &m2, Some(&[[46, 28, 6, 20]]), clear, size);
    assert_eq!(d_m, Err("backdrop blur"));
    assert_eq!(px_m, render_fresh(&gpu, atlas, &m2, clear, size));
}
