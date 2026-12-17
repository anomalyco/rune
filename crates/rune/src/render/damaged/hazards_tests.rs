use bytemuck::Zeroable;

use super::*;
use crate::render::{
    ElementShaderDraw, Gpu, KIND_BACKDROP_BLUR, KIND_RECT, KeptDraw, LayerSpec, NO_CLIP,
    OFFSCREEN_FORMAT,
};

fn rect_inst(rect: [f32; 4], fill: [f32; 4]) -> Instance {
    Instance {
        rect,
        fill,
        clip: NO_CLIP,
        params: [0.0, KIND_RECT, 0.0, 1.0],
        ..Instance::zeroed()
    }
}

fn blur_inst(rect: [f32; 4], sigma: f32) -> Instance {
    Instance {
        rect,
        fill: [0.0, 0.0, 0.0, 1.0],
        clip: NO_CLIP,
        params: [sigma, KIND_BACKDROP_BLUR, 0.0, 1.0],
        ..Instance::zeroed()
    }
}

fn mode_ok() -> FrameRenderMode {
    FrameRenderMode { viewport_matches: true, dst_copy_src: true, srgb_blend: true, fade_stops: [0; 2], allow_layer_redraw: true }
}

fn sample_blur(bounds: [i32; 4], sigma: f32) -> BlurHazard {
    sample_blur_at(0, bounds, bounds, sigma)
}

fn sample_blur_at(at: u32, rect_bounds: [i32; 4], bounds: [i32; 4], sigma: f32) -> BlurHazard {
    let inst = blur_inst([rect_bounds[0] as f32, rect_bounds[1] as f32, 40.0, 40.0], sigma);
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
        cache_eligible: false,
        pyramid_cached: false,
    }
}

fn sample_layer(local_bounds: [i32; 4], screen_bounds: [i32; 4], blur: f32, turn: Option<(f32, [f32; 2])>) -> LayerHazard {
    LayerHazard {
        local_bounds,
        screen_bounds,
        rect_bits: f32x4_bits([
            local_bounds[0] as f32,
            local_bounds[1] as f32,
            (local_bounds[2] - local_bounds[0]) as f32,
            (local_bounds[3] - local_bounds[1]) as f32,
        ]),
        clip_bits: f32x4_bits(NO_CLIP),
        enclosing: None,
        opacity_bits: f32_bits(1.0),
        blur_bits: f32_bits(blur),
        blend: 0,
        turn_bits: turn.map(|(a, p)| [1, f32_bits(a), f32_bits(p[0]), f32_bits(p[1]), 0, 0, 0, 0, 0, 0]),
        free: turn.is_some(),
        fade: [0; 4],
        hole_bits: [0; 4],
        effect_sig: (0, 0),
        partial_mode: LayerPartialMode::DisjointOnly,
        content: LayerContentSig::Rendered { len: 3, hash: (0x1111, 0x2222) },
    }
}

#[test]
fn padded_edges_to_i32_handles_rounding_clamping_empty_and_non_finite() {
    assert_eq!(padded_edges_to_i32([10.2, 20.8, 50.1, 60.9], 1.0, (200, 100)), Some([9, 19, 52, 62]));
    assert_eq!(padded_edges_to_i32([-5.0, -2.0, 250.0, 120.0], 1.0, (200, 100)), Some([0, 0, 200, 100]));
    assert_eq!(padded_edges_to_i32([30.0, 10.0, 30.0, 40.0], 1.0, (200, 100)), Some([0; 4]));
    assert_eq!(padded_edges_to_i32([40.0, 10.0, 20.0, 40.0], 1.0, (200, 100)), Some([0; 4]));
    assert_eq!(padded_edges_to_i32([210.0, 10.0, 240.0, 40.0], 1.0, (200, 100)), Some([0; 4]));
    assert_eq!(padded_edges_to_i32([10.0, 10.0, 20.0, 20.0], 1.0, (0, 100)), Some([0; 4]));
    assert_eq!(padded_edges_to_i32([f32::NAN, 0.0, 10.0, 10.0], 1.0, (100, 100)), None);
    assert_eq!(padded_edges_to_i32([0.0, f32::INFINITY, 10.0, 10.0], 1.0, (100, 100)), None);
    assert_eq!(padded_edges_to_i32([0.0, 0.0, 10.0, f32::NEG_INFINITY], 1.0, (100, 100)), None);
    assert_eq!(padded_edges_to_i32([0.0, 0.0, 10.0, 10.0], f32::NAN, (100, 100)), None);
    assert_eq!(padded_edges_to_i32([0.0, 0.0, 10.0, 10.0], -1.0, (100, 100)), None);
    assert_eq!(f32_bits(-0.0), f32_bits(0.0));
}

#[test]
fn rect_intersects_enforces_half_open_disjointness_and_empty_rects() {
    let a = [10, 20, 50, 60];
    assert!(rect_intersects(&a, &[49, 59, 80, 90]));
    assert!(rect_intersects(&a, &[0, 0, 11, 21]));
    assert!(!rect_intersects(&a, &[50, 20, 80, 60]));
    assert!(!rect_intersects(&a, &[10, 60, 50, 90]));
    assert!(!rect_intersects(&a, &[0, 20, 10, 60]));
    assert!(!rect_intersects(&a, &[10, 0, 50, 20]));
    assert!(!rect_intersects(&a, &[20, 30, 20, 40]));
    assert!(!rect_intersects(&[0; 4], &a));
}

#[test]
fn check_hazards_allows_strictly_disjoint_blur_and_turned_blurred_layers() {
    let blurs = vec![sample_blur([13, 0, 127, 91], 8.0)];
    let layers = LayerHazards {
        has_shader: false,
        non_finite: false,
        entries: vec![
            sample_layer([19, 99, 61, 141], [19, 99, 61, 141], 6.0, None),
            sample_layer([19, 150, 51, 182], [189, 150, 221, 182], 0.0, Some((std::f32::consts::PI, [120.0, 166.0]))),
        ],
        scopes: vec![(1, 3), (4, 6)],
    };
    let prev = RetainedHazards {
        blurs: blurs.clone(),
        layers: layers.entries.clone(),
        srgb_blend: true,
        ..Default::default()
    };
    // Exactly outside every padded bound (including in the gap between local and rotated bounds).
    let disjoint = [[127, 0, 160, 40], [80, 150, 160, 182], [221, 150, 260, 182]];
    assert_eq!(check_hazards_for_rects(None, &blurs, &layers, &disjoint, mode_ok(), BlurPrefix::NONE), Ok(()));
    assert_eq!(check_hazards_for_rects(Some(&prev), &blurs, &layers, &disjoint, mode_ok(), BlurPrefix::NONE), Ok(()));
}

#[test]
fn check_hazards_rejects_touching_overlapping_shader_non_finite_and_viewport_mismatch() {
    let blurs = vec![sample_blur([13, 0, 127, 91], 8.0)];
    let empty_layers = LayerHazards::default();
    let prev_blur = RetainedHazards {
        blurs: blurs.clone(),
        srgb_blend: true,
        ..Default::default()
    };
    // Touches raw plan_region edge x=126 (inside +1 px bilinear pad [13..127)).
    assert_eq!(
        check_hazards_for_rects(Some(&prev_blur), &blurs, &empty_layers, &[[126, 20, 140, 40]], mode_ok(), BlurPrefix::NONE),
        Err("backdrop blur"),
    );
    // Viewport mismatch while a blur is active rejects conservatively.
    let bad_vp = FrameRenderMode { viewport_matches: false, ..mode_ok() };
    assert_eq!(
        check_hazards_for_rects(None, &blurs, &empty_layers, &[[200, 20, 220, 40]], bad_vp, BlurPrefix::NONE),
        Err("backdrop blur"),
    );
    // Empty hazards do not reject viewport mismatch (preserves pre-prepare arm_cycle calls).
    assert_eq!(check_hazards_for_rects(None, &[], &empty_layers, &[[0, 0, 10, 10]], bad_vp, BlurPrefix::NONE), Ok(()));

    // Turned layer with disjoint local and rotated screen bounds rejects hit on EITHER box.
    let turned = LayerHazards {
        entries: vec![sample_layer(
            [19, 59, 51, 91],
            [189, 69, 221, 101],
            0.0,
            Some((std::f32::consts::PI, [120.0, 80.0])),
        )],
        scopes: vec![(0, 2)],
        ..Default::default()
    };
    assert_eq!(check_hazards_for_rects(None, &[], &turned, &[[50, 70, 70, 80]], mode_ok(), BlurPrefix::NONE), Err("layer"));
    assert_eq!(check_hazards_for_rects(None, &[], &turned, &[[180, 75, 190, 85]], mode_ok(), BlurPrefix::NONE), Err("layer"));
    assert_eq!(check_hazards_for_rects(None, &[], &turned, &[[100, 70, 140, 90]], bad_vp, BlurPrefix::NONE), Err("layer"));

    // Active El::shader and non-finite layers always abort even with strictly disjoint rects.
    let shader = LayerHazards { has_shader: true, ..Default::default() };
    assert_eq!(check_hazards_for_rects(None, &[], &shader, &[[300, 300, 310, 310]], mode_ok(), BlurPrefix::NONE), Err("layer"));
    let bad_float = LayerHazards { non_finite: true, ..Default::default() };
    assert_eq!(check_hazards_for_rects(None, &[], &bad_float, &[[300, 300, 310, 310]], mode_ok(), BlurPrefix::NONE), Err("layer"));
}

#[test]
fn check_hazards_rejects_added_removed_moved_or_modified_blur_and_layer() {
    let disjoint = [[260, 100, 290, 120]];
    let blur_a = sample_blur([10, 10, 80, 60], 8.0);
    let empty_prev = RetainedHazards { srgb_blend: true, ..Default::default() };
    let blur_prev = RetainedHazards { blurs: vec![blur_a.clone()], srgb_blend: true, ..Default::default() };
    let empty_layers = LayerHazards::default();

    // Blur added / removed / moved / sigma changed / prepared flipped / enclosing changed.
    assert_eq!(check_hazards_for_rects(Some(&empty_prev), &[blur_a.clone()], &empty_layers, &disjoint, mode_ok(), BlurPrefix::NONE), Err("backdrop blur"));
    assert_eq!(check_hazards_for_rects(Some(&blur_prev), &[], &empty_layers, &disjoint, mode_ok(), BlurPrefix::NONE), Err("backdrop blur"));
    assert_eq!(check_hazards_for_rects(Some(&blur_prev), &[sample_blur([14, 10, 84, 60], 8.0)], &empty_layers, &disjoint, mode_ok(), BlurPrefix::NONE), Err("backdrop blur"));
    assert_eq!(check_hazards_for_rects(Some(&blur_prev), &[sample_blur([10, 10, 80, 60], 12.0)], &empty_layers, &disjoint, mode_ok(), BlurPrefix::NONE), Err("backdrop blur"));
    let mut unprepared = blur_a.clone();
    unprepared.prepared = false;
    assert_eq!(check_hazards_for_rects(Some(&blur_prev), &[unprepared], &empty_layers, &disjoint, mode_ok(), BlurPrefix::NONE), Err("backdrop blur"));
    let mut wrapped = blur_a.clone();
    wrapped.enclosing = Some(EnclosingLayerSig { depth: 1, hash: (7, 9) });
    assert_eq!(check_hazards_for_rects(Some(&blur_prev), &[wrapped], &empty_layers, &disjoint, mode_ok(), BlurPrefix::NONE), Err("backdrop blur"));

    // Blend mode flip invalidates active blur; fade_stops flip invalidates faded blur only.
    let linear_mode = FrameRenderMode { srgb_blend: false, ..mode_ok() };
    assert_eq!(check_hazards_for_rects(Some(&blur_prev), &[blur_a.clone()], &empty_layers, &disjoint, linear_mode, BlurPrefix::NONE), Err("backdrop blur"));
    let fade_mode = FrameRenderMode { fade_stops: [1, 2], ..mode_ok() };
    assert_eq!(check_hazards_for_rects(Some(&blur_prev), &[blur_a.clone()], &empty_layers, &disjoint, fade_mode, BlurPrefix::NONE), Ok(()));
    let mut faded = blur_a;
    faded.has_fade = true;
    let faded_prev = RetainedHazards { blurs: vec![faded.clone()], srgb_blend: true, ..Default::default() };
    assert_eq!(check_hazards_for_rects(Some(&faded_prev), &[faded], &empty_layers, &disjoint, fade_mode, BlurPrefix::NONE), Err("backdrop blur"));

    // Layer added / removed / rotated / content hash changed / cached texture swapped.
    let layer_a = sample_layer([10, 10, 50, 50], [10, 10, 50, 50], 4.0, None);
    let layer_haz = |l: LayerHazard| LayerHazards { entries: vec![l], scopes: vec![(0, 2)], ..Default::default() };
    let layer_prev = RetainedHazards { layers: vec![layer_a.clone()], srgb_blend: true, ..Default::default() };
    assert_eq!(check_hazards_for_rects(Some(&empty_prev), &[], &layer_haz(layer_a.clone()), &disjoint, mode_ok(), BlurPrefix::NONE), Err("layer"));
    assert_eq!(check_hazards_for_rects(Some(&layer_prev), &[], &empty_layers, &disjoint, mode_ok(), BlurPrefix::NONE), Err("layer"));
    let mut edited_child = layer_a.clone();
    edited_child.content = LayerContentSig::Rendered { len: 3, hash: (0x1111, 0x9999) };
    assert_eq!(check_hazards_for_rects(Some(&layer_prev), &[], &layer_haz(edited_child), &disjoint, mode_ok(), BlurPrefix::NONE), Err("layer"));
    let mut cached_a = layer_a.clone();
    cached_a.content = LayerContentSig::Cached { target_identity: 1, cache: Some((10, 20)), content_size: [40, 40] };
    let mut cached_b = cached_a.clone();
    cached_b.content = LayerContentSig::Cached { target_identity: 2, cache: Some((10, 20)), content_size: [40, 40] };
    let cached_prev = RetainedHazards { layers: vec![cached_a], srgb_blend: true, ..Default::default() };
    assert_eq!(check_hazards_for_rects(Some(&cached_prev), &[], &layer_haz(cached_b), &disjoint, mode_ok(), BlurPrefix::NONE), Err("layer"));
    // Unrelated shift in `scopes` (instance index moved) does NOT invalidate an unchanged layer.
    let shifted_scope = LayerHazards { entries: vec![layer_a], scopes: vec![(10, 12)], ..Default::default() };
    assert_eq!(check_hazards_for_rects(Some(&layer_prev), &[], &shifted_scope, &disjoint, mode_ok(), BlurPrefix::NONE), Ok(()));
}

#[test]
fn check_hazards_rejects_cascading_overlapping_blurs_when_either_intersects_dirty() {
    let blur_a = sample_blur([13, 5, 117, 99], 8.0);
    let blur_b = sample_blur([73, 5, 177, 99], 8.0);
    let blurs = vec![blur_a.clone(), blur_b.clone()];
    let prev = RetainedHazards { blurs: blurs.clone(), srgb_blend: true, ..Default::default() };
    let empty_layers = LayerHazards::default();

    // Dirty rect strictly outside both A and B stays partial.
    assert_eq!(check_hazards_for_rects(Some(&prev), &blurs, &empty_layers, &[[177, 20, 210, 60]], mode_ok(), BlurPrefix::NONE), Ok(()));
    // Dirty overlaps only A (which overlaps B) -> full redraw abort.
    assert_eq!(check_hazards_for_rects(Some(&prev), &blurs, &empty_layers, &[[10, 20, 30, 60]], mode_ok(), BlurPrefix::NONE), Err("backdrop blur"));
    // Dirty overlaps only B (which overlaps A) -> full redraw abort.
    assert_eq!(check_hazards_for_rects(Some(&prev), &blurs, &empty_layers, &[[170, 20, 190, 60]], mode_ok(), BlurPrefix::NONE), Err("backdrop blur"));
    // Moving A while keeping B stationary aborts even with a distant dirty rect.
    let moved = vec![sample_blur([20, 5, 124, 99], 8.0), blur_b];
    assert_eq!(check_hazards_for_rects(Some(&prev), &moved, &empty_layers, &[[240, 20, 260, 60]], mode_ok(), BlurPrefix::NONE), Err("backdrop blur"));
}

#[test]
fn check_patched_slots_rejects_blur_unsafe_layer_and_child_inside_hazard_scope() {
    let plain_layer = Instance::begin_layer([0.0, 0.0, 20.0, 20.0], NO_CLIP, LayerSpec { opacity: 0.5, ..Default::default() });
    let blurred_layer = Instance::begin_layer([0.0, 0.0, 20.0, 20.0], NO_CLIP, LayerSpec { blur: 4.0, ..Default::default() });
    let turned_layer = Instance::begin_layer([0.0, 0.0, 20.0, 20.0], NO_CLIP, LayerSpec::default()).turned(0.5, [10.0, 10.0]);
    let mut shader_layer = plain_layer;
    shader_layer.params[3] = LAYER_SHADER_PARAM;

    let insts = [
        plain_layer,
        rect_inst([0.0, 0.0, 20.0, 20.0], [1.0; 4]),
        Instance::end_layer(),
        blur_inst([40.0, 0.0, 30.0, 20.0], 6.0),
        rect_inst([200.0, 0.0, 20.0, 20.0], [1.0; 4]),
    ];
    let layers = LayerHazards {
        entries: vec![sample_layer([0, 0, 20, 20], [0, 0, 20, 20], 4.0, None)],
        scopes: vec![(0, 2)],
        ..Default::default()
    };

    assert_eq!(check_patched_slots(&[4], &insts, Some(&insts), &layers), Ok(()));
    assert_eq!(check_patched_slots(&[3], &insts, Some(&insts), &layers), Err("backdrop blur"));
    assert_eq!(check_patched_slots(&[1], &insts, Some(&insts), &layers), Err("layer"));
    assert_eq!(check_patched_slots(&[0], &insts, Some(&insts), &layers), Err("layer"));

    // Transitioning a plain layer to blurred, turned, or shader (in either `held` or `instances`).
    let empty_layers = LayerHazards::default();
    for unsafe_l in [blurred_layer, turned_layer, shader_layer] {
        let mut next = insts;
        next[0] = unsafe_l;
        assert_eq!(check_patched_slots(&[0], &next, Some(&insts), &empty_layers), Err("layer"));
        assert_eq!(check_patched_slots(&[0], &insts, Some(&next), &empty_layers), Err("layer"));
    }
    let with_shader = LayerHazards { has_shader: true, ..Default::default() };
    assert_eq!(check_patched_slots(&[4], &insts, None, &with_shader), Err("layer"));
}

#[test]
fn hash_instances_detects_single_word_and_length_changes() {
    let a = [rect_inst([10.0, 20.0, 30.0, 40.0], [1.0, 0.0, 0.0, 1.0])];
    let b = [rect_inst([10.0, 20.0, 30.0, 40.0], [0.0, 1.0, 0.0, 1.0])];
    let c = [a[0], a[0]];
    assert_eq!(hash_instances(&a), hash_instances(&a));
    assert_ne!(hash_instances(&a), hash_instances(&b));
    assert_ne!(hash_instances(&a), hash_instances(&c));
}

fn render_armed_scene(
    gpu: &Gpu,
    renderer: &mut Renderer,
    atlas: &mut crate::text::Atlas,
    instances: &[Instance],
    rects: Option<&[[u32; 4]]>,
    clear: [f32; 4],
    size: (u32, u32),
) -> (Vec<u8>, super::super::Drawn) {
    let texture = gpu.device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some("hazard-test-target"),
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
    let readback = rune_staging::Readback::new(&gpu.device, "hazard-test-readback", size.0, size.1, 4);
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
    render_armed_scene(gpu, &mut fresh, atlas, instances, None, clear, size).0
}

fn striped_bg(size: (u32, u32)) -> Vec<Instance> {
    vec![
        rect_inst([0.0, 0.0, size.0 as f32, size.1 as f32], [0.08, 0.1, 0.14, 1.0]),
        rect_inst([20.0, 0.0, 40.0, size.1 as f32], [0.9, 0.25, 0.2, 1.0]),
        rect_inst([75.0, 0.0, 40.0, size.1 as f32], [0.2, 0.65, 0.95, 1.0]),
    ]
}

#[test]
fn gpu_partial_damage_backdrop_blur_disjoint_overlap_and_changes() {
    let Some(gpu) = Gpu::test_headless() else { return };
    rune_render_fx::backdrop_blur::register_backdrop_blur();
    let size = (320, 128);
    let clear = [0.05, 0.05, 0.08, 1.0];
    let mut rt = crate::Runtime::new((), |_: &(), _| crate::el().size(1.0, 1.0), (1.0, 1.0), crate::Env::default());
    rt.frame(0.0);
    let atlas = &mut rt.core_mut().text.atlas;
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);

    // Blur at [40, 24, 60, 40] with sigma = 8.0 -> reach = 26.0 -> region [14, 0, 126, 90], padded [13, 0, 127, 91).
    let build = |blur: Option<([f32; 4], f32)>, swatch: [f32; 4], extra_before: bool, mid_bar: Option<[f32; 4]>| {
        let mut v = striped_bg(size);
        if let Some(col) = mid_bar {
            v.push(rect_inst([110.0, 40.0, 10.0, 10.0], col));
        }
        if extra_before {
            v.push(rect_inst([244.0, 44.0, 8.0, 8.0], [1.0, 1.0, 0.0, 1.0]));
        }
        if let Some((r, sigma)) = blur {
            v.push(blur_inst(r, sigma));
        }
        v.push(rect_inst([240.0, 40.0, 32.0, 32.0], swatch));
        v
    };
    let blur_rect = [40.0, 24.0, 60.0, 40.0];
    let swatch_dirty = [[238u32, 38, 36, 36]];

    // Frames 1..2: prime direct then seed retained texture whole despite active disjoint BackdropBlur.
    let s1 = build(Some((blur_rect, 8.0)), [1.0, 0.0, 0.0, 1.0], false, None);
    assert_eq!(render_armed_scene(&gpu, &mut renderer, atlas, &s1, Some(&swatch_dirty), clear, size).1, Ok(KeptDraw::Whole));
    let (px1, d1) = render_armed_scene(&gpu, &mut renderer, atlas, &s1, Some(&swatch_dirty), clear, size);
    assert_eq!(d1, Ok(KeptDraw::Whole));
    assert_eq!(px1, render_fresh(&gpu, atlas, &s1, clear, size));
    assert!(renderer.redraws_in_place(false).is_err(), "global redraws_in_place stays conservative");

    // Frame 2: strictly disjoint swatch change takes GPU partial damage.
    let s2 = build(Some((blur_rect, 8.0)), [0.0, 1.0, 0.0, 1.0], false, None);
    let (px2, d2) = render_armed_scene(&gpu, &mut renderer, atlas, &s2, Some(&swatch_dirty), clear, size);
    assert_eq!(d2, Ok(KeptDraw::Partial));
    assert_eq!(px2, render_fresh(&gpu, atlas, &s2, clear, size));

    // Frame 3: inserting an unrelated instance before the blur (shifting its index) stays partial.
    let s3 = build(Some((blur_rect, 8.0)), [0.0, 0.8, 0.4, 0.5], true, None);
    let (px3, d3) = render_armed_scene(&gpu, &mut renderer, atlas, &s3, Some(&swatch_dirty), clear, size);
    assert_eq!(d3, Ok(KeptDraw::Partial));
    assert_eq!(px3, render_fresh(&gpu, atlas, &s3, clear, size));

    // Frame 4: dirty rect touching plan_region right edge x=126 (inside +1 px pad [13..127)) aborts.
    let (px4, d4) = render_armed_scene(&gpu, &mut renderer, atlas, &s2, Some(&[[126, 40, 16, 16]]), clear, size);
    assert_eq!(d4, Err("backdrop blur"));
    assert_eq!(px4, render_fresh(&gpu, atlas, &s2, clear, size));

    // Frame 5-6: re-seed, then dirty rect at x=127 (strictly outside padded footprint) stays partial.
    let (_, d5) = render_armed_scene(&gpu, &mut renderer, atlas, &s2, Some(&swatch_dirty), clear, size);
    assert_eq!(d5, Ok(KeptDraw::Whole));
    let (px6, d6) = render_armed_scene(&gpu, &mut renderer, atlas, &s2, Some(&[[127, 40, 16, 16]]), clear, size);
    assert_eq!(d6, Ok(KeptDraw::Partial));
    assert_eq!(px6, render_fresh(&gpu, atlas, &s2, clear, size));

    // Frame 7: pixel change inside +3σ source footprint [110..120] (outside blur rect [40..100]) aborts.
    let s7 = build(Some((blur_rect, 8.0)), [0.0, 1.0, 0.0, 1.0], false, Some([1.0, 1.0, 1.0, 1.0]));
    let (px7, d7) = render_armed_scene(&gpu, &mut renderer, atlas, &s7, Some(&[[108, 38, 14, 14]]), clear, size);
    assert_eq!(d7, Err("backdrop blur"));
    assert_eq!(px7, render_fresh(&gpu, atlas, &s7, clear, size));

    // Moving, changing sigma, or removing the blur aborts even with a disjoint dirty rect.
    for next in [
        build(Some(([46.0, 24.0, 60.0, 40.0], 8.0)), [0.0, 1.0, 0.0, 1.0], false, None),
        build(Some((blur_rect, 12.0)), [0.0, 1.0, 0.0, 1.0], false, None),
        build(None, [0.0, 1.0, 0.0, 1.0], false, None),
    ] {
        let (_, seed) = render_armed_scene(&gpu, &mut renderer, atlas, &s2, Some(&swatch_dirty), clear, size);
        assert_eq!(seed, Ok(KeptDraw::Whole));
        let (px, drawn) = render_armed_scene(&gpu, &mut renderer, atlas, &next, Some(&swatch_dirty), clear, size);
        assert_eq!(drawn, Err("backdrop blur"));
        assert_eq!(px, render_fresh(&gpu, atlas, &next, clear, size));
    }
}

#[test]
fn gpu_partial_damage_aborts_for_cascading_overlapping_backdrop_blurs() {
    let Some(gpu) = Gpu::test_headless() else { return };
    rune_render_fx::backdrop_blur::register_backdrop_blur();
    let size = (320, 128);
    let clear = [0.05, 0.05, 0.08, 1.0];
    let mut rt = crate::Runtime::new((), |_: &(), _| crate::el().size(1.0, 1.0), (1.0, 1.0), crate::Env::default());
    rt.frame(0.0);
    let atlas = &mut rt.core_mut().text.atlas;
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);

    // A: [40..90] sigma=8 -> region [14..116]; B: [100..150] sigma=8 -> region [74..176] overlaps A.
    let build = |include_a: bool, left_bar: [f32; 4], swatch: [f32; 4]| {
        let mut v = striped_bg(size);
        v.push(rect_inst([20.0, 40.0, 16.0, 24.0], left_bar));
        if include_a {
            v.push(blur_inst([40.0, 32.0, 50.0, 40.0], 8.0));
        }
        v.push(blur_inst([100.0, 32.0, 50.0, 40.0], 8.0));
        v.push(rect_inst([240.0, 40.0, 24.0, 24.0], swatch));
        v
    };
    let swatch_dirty = [[238u32, 38, 28, 28]];
    let s1 = build(true, [0.9, 0.1, 0.1, 1.0], [1.0, 0.0, 0.0, 1.0]);
    for _ in 0..2 { assert_eq!(render_armed_scene(&gpu, &mut renderer, atlas, &s1, Some(&swatch_dirty), clear, size).1, Ok(KeptDraw::Whole)); }

    // Strictly disjoint from both A and B stays partial.
    let s2 = build(true, [0.9, 0.1, 0.1, 1.0], [0.0, 0.9, 0.2, 1.0]);
    let (px2, d2) = render_armed_scene(&gpu, &mut renderer, atlas, &s2, Some(&swatch_dirty), clear, size);
    assert_eq!(d2, Ok(KeptDraw::Partial));
    assert_eq!(px2, render_fresh(&gpu, atlas, &s2, clear, size));

    // Dirty bar overlaps only A's padded footprint (disjoint from B and from A's own rect) -> aborts whole.
    let s3 = build(true, [0.1, 1.0, 0.9, 1.0], [0.0, 0.9, 0.2, 1.0]);
    let (px3, d3) = render_armed_scene(&gpu, &mut renderer, atlas, &s3, Some(&[[18, 38, 20, 28]]), clear, size);
    assert_eq!(d3, Err("backdrop blur"));
    assert_eq!(px3, render_fresh(&gpu, atlas, &s3, clear, size));

    // Removing A while B stays (cascading background change) aborts even with a disjoint rect.
    assert_eq!(render_armed_scene(&gpu, &mut renderer, atlas, &s3, Some(&swatch_dirty), clear, size).1, Ok(KeptDraw::Whole));
    let s4 = build(false, [0.1, 1.0, 0.9, 1.0], [0.0, 0.9, 0.2, 1.0]);
    let (px4, d4) = render_armed_scene(&gpu, &mut renderer, atlas, &s4, Some(&swatch_dirty), clear, size);
    assert_eq!(d4, Err("backdrop blur"));
    assert_eq!(px4, render_fresh(&gpu, atlas, &s4, clear, size));
}

#[test]
fn gpu_partial_damage_blurred_turned_and_shader_layers() {
    let Some(gpu) = Gpu::test_headless() else { return };
    rune_render_core::element_shader::register_element_shader_render();
    let size = (320, 160);
    let clear = [0.06, 0.06, 0.09, 1.0];
    let mut rt = crate::Runtime::new((), |_: &(), _| crate::el().size(1.0, 1.0), (1.0, 1.0), crate::Env::default());
    rt.frame(0.0);
    let atlas = &mut rt.core_mut().text.atlas;
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);

    // 1. Blurred layer at [40, 40, 40, 40], blur = 6.0 -> grow = 18 -> vis [22..98], padded [21..99).
    let blurred = |sigma: f32, child: [f32; 4], swatch: [f32; 4]| vec![
        Instance::begin_layer([40.0, 40.0, 40.0, 40.0], NO_CLIP, LayerSpec { blur: sigma, ..Default::default() }),
        rect_inst([40.0, 40.0, 40.0, 40.0], child),
        Instance::end_layer(),
        rect_inst([240.0, 60.0, 32.0, 32.0], swatch),
    ];
    let far_dirty = [[238u32, 58, 36, 36]];
    let b1 = blurred(6.0, [1.0, 0.2, 0.2, 1.0], [0.2, 0.2, 1.0, 1.0]);
    for _ in 0..2 { assert_eq!(render_armed_scene(&gpu, &mut renderer, atlas, &b1, Some(&far_dirty), clear, size).1, Ok(KeptDraw::Whole)); }
    assert!(!renderer.layers_fx().in_place(), "global Layers::in_place stays false for blurred layer");
    let b2 = blurred(6.0, [1.0, 0.2, 0.2, 1.0], [0.2, 1.0, 0.2, 1.0]);
    let (px_b2, d_b2) = render_armed_scene(&gpu, &mut renderer, atlas, &b2, Some(&far_dirty), clear, size);
    assert_eq!(d_b2, Ok(KeptDraw::Partial));
    assert_eq!(px_b2, render_fresh(&gpu, atlas, &b2, clear, size));
    // Touching vis right edge x=98 stays partial for an unchanged blurred layer with exact pixels.
    let (px_b_hit, d_b_hit) = render_armed_scene(&gpu, &mut renderer, atlas, &b2, Some(&[[98, 60, 12, 12]]), clear, size);
    assert_eq!(d_b_hit, Ok(KeptDraw::Partial));
    assert_eq!(px_b_hit, render_fresh(&gpu, atlas, &b2, clear, size));
    // Child color edit inside blurred layer still aborts when dirty rect does not cover the layer.
    let b3 = blurred(6.0, [0.1, 0.9, 0.9, 1.0], [0.2, 1.0, 0.2, 1.0]);
    let (px_b3, d_b3) = render_armed_scene(&gpu, &mut renderer, atlas, &b3, Some(&far_dirty), clear, size);
    assert_eq!(d_b3, Err("layer"));
    assert_eq!(px_b3, render_fresh(&gpu, atlas, &b3, clear, size));

    // 2. Turned layer rotated 180 deg around (120, 80): local [20..50, 60..90], screen [190..220, 70..100].
    let turned = |angle: f32, mid: [f32; 4]| vec![
        Instance::begin_layer([20.0, 60.0, 30.0, 30.0], NO_CLIP, LayerSpec::default()).turned(angle, [120.0, 80.0]),
        rect_inst([20.0, 60.0, 30.0, 30.0], [1.0, 0.6, 0.1, 1.0]),
        Instance::end_layer(),
        rect_inst([100.0, 68.0, 24.0, 24.0], mid),
    ];
    let mid_dirty = [[98u32, 66, 28, 28]];
    let t1 = turned(std::f32::consts::PI, [0.9, 0.1, 0.5, 1.0]);
    assert_eq!(render_armed_scene(&gpu, &mut renderer, atlas, &t1, Some(&mid_dirty), clear, size).1, Ok(KeptDraw::Whole));
    let t2 = turned(std::f32::consts::PI, [0.1, 0.9, 0.5, 1.0]);
    let (px_t2, d_t2) = render_armed_scene(&gpu, &mut renderer, atlas, &t2, Some(&mid_dirty), clear, size);
    assert_eq!(d_t2, Ok(KeptDraw::Partial));
    assert_eq!(px_t2, render_fresh(&gpu, atlas, &t2, clear, size));
    // Hit rotated screen bounds (disjoint from local): unchanged turned layer stays partial with exact pixels.
    let (px_t_scr, d_t_scr) = render_armed_scene(&gpu, &mut renderer, atlas, &t2, Some(&[[195, 75, 16, 16]]), clear, size);
    assert_eq!(d_t_scr, Ok(KeptDraw::Partial));
    assert_eq!(px_t_scr, render_fresh(&gpu, atlas, &t2, clear, size));
    // Hit unrotated local bounds (disjoint from rotated screen): also stays partial with exact pixels.
    let (px_t_loc, d_t_loc) = render_armed_scene(&gpu, &mut renderer, atlas, &t2, Some(&[[25, 65, 16, 16]]), clear, size);
    assert_eq!(d_t_loc, Ok(KeptDraw::Partial));
    assert_eq!(px_t_loc, render_fresh(&gpu, atlas, &t2, clear, size));
    // Rotating the layer itself still aborts with the disjoint middle rect.
    let t3 = turned(std::f32::consts::PI + 0.25, [0.1, 0.9, 0.5, 1.0]);
    let (px_t3, d_t3) = render_armed_scene(&gpu, &mut renderer, atlas, &t3, Some(&mid_dirty), clear, size);
    assert_eq!(d_t3, Err("layer"));
    assert_eq!(px_t3, render_fresh(&gpu, atlas, &t3, clear, size));

    // 3. Static El::shader layer stays partial for disjoint dirty rects (#6475) while global
    //    `Layers::in_place` / `redraws_in_place` remain conservative and non-covering edits abort (#4369).
    const TINT_WGSL: &str = "@fragment fn fs_main(in: RuneShaderIn) -> @location(0) vec4<f32> { return rune_sample(in.uv); }";
    let mut shader_marker = Instance::begin_layer([16.0, 16.0, 32.0, 32.0], NO_CLIP, LayerSpec::default());
    shader_marker.params[3] = LAYER_SHADER_PARAM;
    let shader_scene = |child: [f32; 4], swatch: [f32; 4]| vec![
        shader_marker,
        rect_inst([16.0, 16.0, 32.0, 32.0], child),
        Instance::end_layer(),
        rect_inst([240.0, 80.0, 24.0, 24.0], swatch),
    ];
    let draw_desc = ElementShaderDraw::new(
        0,
        crate::ShaderSpec::new(TINT_WGSL),
        [32.0, 32.0],
        [16.0, 16.0, 32.0, 32.0],
        1.0,
        0.0,
        [[0.0; 4]; 16],
        0,
    );
    renderer.set_element_shaders(&[draw_desc]);
    let sh1 = shader_scene([1.0, 0.0, 0.0, 1.0], [0.0, 1.0, 0.0, 1.0]);
    let (_, d_seed) = render_armed_scene(&gpu, &mut renderer, atlas, &sh1, Some(&[[238, 78, 28, 28]]), clear, size);
    assert!(!renderer.layers_fx().in_place());
    assert_eq!(renderer.redraws_in_place(false), Err("layer"));
    assert_eq!(d_seed, Ok(KeptDraw::Whole));
    let sh2 = shader_scene([1.0, 0.0, 0.0, 1.0], [0.2, 0.4, 1.0, 1.0]);
    let (px_sh2, d_sh2) = render_armed_scene(&gpu, &mut renderer, atlas, &sh2, Some(&[[238, 78, 28, 28]]), clear, size);
    assert_eq!(d_sh2, Ok(KeptDraw::Partial));
    assert_eq!(px_sh2, {
        let mut fresh = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
        fresh.set_element_shaders(&[ElementShaderDraw::new(
            0, crate::ShaderSpec::new(TINT_WGSL), [32.0, 32.0], [16.0, 16.0, 32.0, 32.0], 1.0, 0.0, [[0.0; 4]; 16], 0,
        )]);
        render_armed_scene(&gpu, &mut fresh, atlas, &sh2, None, clear, size).0
    });
    // Child edit inside shader with non-covering dirty rect still aborts (#4369).
    let sh3 = shader_scene([0.0, 1.0, 1.0, 1.0], [0.2, 0.4, 1.0, 1.0]);
    let (_, d_sh3) = render_armed_scene(&gpu, &mut renderer, atlas, &sh3, Some(&[[16, 16, 12, 12]]), clear, size);
    assert_eq!(d_sh3, Err("layer"));
    renderer.set_element_shaders(&[]);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn gpu_arm_loop_keeps_partial_with_disjoint_blur_and_turned_layer_and_aborts_on_overlap() {
    let Some(gpu) = Gpu::test_headless() else { return };
    rune_render_fx::backdrop_blur::register_backdrop_blur();
    let size = (320, 128);
    let clear = [0.05, 0.05, 0.08, 1.0];
    let mut rt = crate::Runtime::new((), |_: &(), _| crate::el().size(1.0, 1.0), (1.0, 1.0), crate::Env::default());
    rt.frame(0.0);
    let atlas = &mut rt.core_mut().text.atlas;
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);

    // Space > 16 unrelated rects around the turned layer so cull_runs skips the layer gap.
    let mut insts = vec![
        rect_inst([0.0, 0.0, size.0 as f32, size.1 as f32], [0.08, 0.1, 0.14, 1.0]),
        rect_inst([20.0, 0.0, 30.0, size.1 as f32], [0.85, 0.25, 0.2, 1.0]),
    ];
    let near_blur_idx = insts.len() as u32;
    insts.push(rect_inst([68.0, 30.0, 10.0, 10.0], [0.2, 0.7, 0.9, 1.0]));
    let blur_idx = insts.len() as u32;
    // Blur [20, 20, 40, 30], sigma=6 -> reach=20 -> region [0, 0, 80, 70], padded [0, 0, 81, 71).
    insts.push(blur_inst([20.0, 20.0, 40.0, 30.0], 6.0));
    for _ in 0..18 {
        insts.push(rect_inst([8.0, 96.0, 4.0, 4.0], [0.3, 0.3, 0.3, 1.0]));
    }
    insts.push(
        Instance::begin_layer([120.0, 20.0, 30.0, 30.0], NO_CLIP, LayerSpec::default())
            .turned(std::f32::consts::FRAC_PI_4, [135.0, 35.0]),
    );
    let turned_child_idx = insts.len() as u32;
    insts.push(rect_inst([120.0, 20.0, 30.0, 30.0], [0.95, 0.75, 0.15, 1.0]));
    insts.push(Instance::end_layer());
    for _ in 0..18 {
        insts.push(rect_inst([16.0, 96.0, 4.0, 4.0], [0.3, 0.3, 0.3, 1.0]));
    }
    let indicator_idx = insts.len() as u32;
    insts.push(rect_inst([260.0, 80.0, 20.0, 20.0], [1.0, 0.0, 0.0, 1.0]));

    // Prime then seed held instances and retained frame with the disjoint indicator rect.
    for _ in 0..2 {
        renderer.next_instances(1, None, &insts);
        assert_eq!(render_armed_scene(&gpu, &mut renderer, atlas, &insts, Some(&[[258, 78, 24, 24]]), clear, size).1, Ok(KeptDraw::Whole));
    }

    // Patch the disjoint indicator via arm_loop -> keeps partial damage and leaves layers untouched.
    insts[indicator_idx as usize].fill = [0.0, 1.0, 0.3, 1.0];
    let armed = renderer.arm_loop(
        &gpu.device, &gpu.queue, 1, &insts, &[indicator_idx], clear, size, OFFSCREEN_FORMAT, true,
    );
    assert!(armed.is_ok(), "disjoint arm_loop should succeed: {armed:?}");
    assert!(renderer.cycle_leaves_layers(), "disjoint indicator must leave layers untouched");
    renderer.next_instances(1, Some(vec![indicator_idx]), &insts);
    let (px, drawn) = render_armed_scene(&gpu, &mut renderer, atlas, &insts, None, clear, size);
    assert_eq!(drawn, Ok(KeptDraw::Partial));
    assert_eq!(px, render_fresh(&gpu, atlas, &insts, clear, size));

    // Patching inside BackdropBlur's padded footprint aborts arm_loop.
    let mut hit_blur = insts.clone();
    hit_blur[near_blur_idx as usize].fill = [1.0, 1.0, 1.0, 1.0];
    assert_eq!(
        renderer.arm_loop(&gpu.device, &gpu.queue, 1, &hit_blur, &[near_blur_idx], clear, size, OFFSCREEN_FORMAT, true),
        Err("backdrop blur"),
    );

    // Patching the BackdropBlur itself aborts arm_loop.
    let mut edit_blur = insts.clone();
    edit_blur[blur_idx as usize].params[0] = 10.0;
    assert_eq!(
        renderer.arm_loop(&gpu.device, &gpu.queue, 1, &edit_blur, &[blur_idx], clear, size, OFFSCREEN_FORMAT, true),
        Err("backdrop blur"),
    );

    // Patching a child inside the turned Layer aborts arm_loop.
    let mut hit_layer = insts.clone();
    hit_layer[turned_child_idx as usize].fill = [0.2, 0.2, 1.0, 1.0];
    assert_eq!(
        renderer.arm_loop(&gpu.device, &gpu.queue, 1, &hit_layer, &[turned_child_idx], clear, size, OFFSCREEN_FORMAT, true),
        Err("layer"),
    );
}

#[test]
fn check_hazards_rejects_root_blur_without_dst_copy_src() {
    let empty_layers = LayerHazards::default();
    let disjoint = [[240, 20, 280, 60]];
    let no_copy_src = FrameRenderMode { dst_copy_src: false, ..mode_ok() };

    let root_blur = sample_blur([13, 0, 127, 91], 8.0);
    assert_eq!(
        check_hazards_for_rects(None, &[root_blur.clone()], &empty_layers, &disjoint, no_copy_src, BlurPrefix::NONE),
        Err("backdrop blur"),
    );
    // An isolated layer's own target always has COPY_SRC, so a nested blur still stays partial.
    let mut nested_blur = root_blur;
    nested_blur.is_root = false;
    assert_eq!(check_hazards_for_rects(None, &[nested_blur], &empty_layers, &disjoint, no_copy_src, BlurPrefix::NONE), Ok(()));
    assert_eq!(check_hazards_for_rects(None, &[], &empty_layers, &disjoint, no_copy_src, BlurPrefix::NONE), Ok(()));
}

#[test]
fn cull_runs_does_not_bridge_short_gap_across_layer_blur_or_effect() {
    use super::super::cull::{cull_runs, units};
    use crate::render::KIND_EFFECT;

    let size = (320, 128);
    let dirty = [[240, 40, 280, 80]];
    let bg = rect_inst([0.0, 0.0, 320.0, 128.0], [0.1; 4]);
    let far = rect_inst([248.0, 48.0, 20.0, 20.0], [1.0; 4]);
    let off_rect = rect_inst([10.0, 10.0, 20.0, 20.0], [0.5; 4]);

    // Plain rect gap (<= 16 instances) still merges into one run.
    let plain = [bg, off_rect, off_rect, far];
    let u = units(&plain, size).unwrap_or_default();
    let (_, runs, has_layer) = cull_runs(&plain, &u, &dirty, &[]);
    assert!(!has_layer);
    assert_eq!(*runs, vec![vec![0..4]]);

    // Skipped Kind::Layer inside a 3-instance gap must NOT be bridged (keeps layers_reached=false).
    let with_layer = [
        bg,
        Instance::begin_layer([10.0, 10.0, 20.0, 20.0], NO_CLIP, LayerSpec { blur: 4.0, ..Default::default() }),
        off_rect,
        Instance::end_layer(),
        far,
    ];
    let u = units(&with_layer, size).unwrap_or_default();
    let (_, runs, has_layer) = cull_runs(&with_layer, &u, &dirty, &[]);
    assert!(!has_layer, "disjoint layer must not be pulled into a bridged gap");
    assert_eq!(*runs, vec![vec![0..1, 4..5]]);

    // Skipped Kind::BackdropBlur must NOT be bridged.
    let with_blur = [bg, blur_inst([10.0, 10.0, 20.0, 20.0], 6.0), far];
    let u = units(&with_blur, size).unwrap_or_default();
    let (_, runs, _) = cull_runs(&with_blur, &u, &dirty, &[]);
    assert_eq!(*runs, vec![vec![0..1, 2..3]]);

    // Skipped Kind::Effect must NOT be bridged.
    let eff = Instance {
        rect: [10.0, 10.0, 20.0, 20.0],
        clip: NO_CLIP,
        params: [0.0, KIND_EFFECT, 0.0, 1.0],
        ..Instance::zeroed()
    };
    let with_effect = [bg, eff, far];
    let u = units(&with_effect, size).unwrap_or_default();
    let (_, runs, _) = cull_runs(&with_effect, &u, &dirty, &[]);
    assert_eq!(*runs, vec![vec![0..1, 2..3]]);
}

#[test]
fn gpu_partial_damage_rejects_root_backdrop_blur_when_dst_lacks_copy_src() {
    let Some(gpu) = Gpu::test_headless() else { return };
    rune_render_fx::backdrop_blur::register_backdrop_blur();
    let size = (320, 128);
    let clear = [0.05, 0.05, 0.08, 1.0];
    let mut rt = crate::Runtime::new((), |_: &(), _| crate::el().size(1.0, 1.0), (1.0, 1.0), crate::Env::default());
    rt.frame(0.0);
    let atlas = &mut rt.core_mut().text.atlas;
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);

    // Simulates a WebGL2 / Android GL swapchain texture exposing RENDER_ATTACHMENT without COPY_SRC.
    let no_copy_src = gpu.device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some("hazard-no-copy-src"),
        size: rune_gpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format: OFFSCREEN_FORMAT,
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    let view = no_copy_src.create_view(&Default::default());
    let disjoint = [[238u32, 38, 28, 28]];

    // Root-target BackdropBlur must abort so retained frames do not flicker against direct fill-only draws.
    let mut root_scene = striped_bg(size);
    root_scene.push(blur_inst([40.0, 24.0, 60.0, 40.0], 8.0));
    root_scene.push(rect_inst([240.0, 40.0, 24.0, 24.0], [1.0, 0.0, 0.0, 1.0]));
    renderer.arm_damage_culled(&gpu.device, &gpu.queue, &root_scene, &disjoint, clear, size, OFFSCREEN_FORMAT, true);
    renderer.prepare_ui(&gpu.device, &gpu.queue, atlas, &root_scene, size);
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc, &view, clear);
    assert_eq!(renderer.damage_drawn(), Err("backdrop blur"));
    renderer.submit(&gpu.queue, enc);

    // BackdropBlur inside an isolated opacity layer copies from the layer target (which has COPY_SRC).
    let mut nested = vec![
        rect_inst([0.0, 0.0, size.0 as f32, size.1 as f32], [0.08, 0.1, 0.14, 1.0]),
        Instance::begin_layer([40.0, 24.0, 60.0, 40.0], NO_CLIP, LayerSpec { opacity: 0.8, ..Default::default() }),
        rect_inst([40.0, 24.0, 60.0, 40.0], [0.9, 0.2, 0.2, 1.0]),
        blur_inst([44.0, 28.0, 52.0, 32.0], 6.0),
        Instance::end_layer(),
        rect_inst([240.0, 40.0, 24.0, 24.0], [1.0, 0.0, 0.0, 1.0]),
    ];
    for expected in [Ok(KeptDraw::Whole), Ok(KeptDraw::Whole), Ok(KeptDraw::Partial)] {
        nested[5].fill = if expected == Ok(KeptDraw::Whole) { [1.0, 0.0, 0.0, 1.0] } else { [0.0, 1.0, 0.0, 1.0] };
        renderer.arm_damage_culled(&gpu.device, &gpu.queue, &nested, &disjoint, clear, size, OFFSCREEN_FORMAT, true);
        renderer.prepare_ui(&gpu.device, &gpu.queue, atlas, &nested, size);
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        renderer.draw(&mut enc, &view, clear);
        assert_eq!(renderer.damage_drawn(), expected);
        renderer.submit(&gpu.queue, enc);
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn gpu_rejected_arm_loop_fallback_replans_layers_and_clears_loop_units() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let size = (320, 160);
    let clear = [0.06, 0.06, 0.09, 1.0];
    let mut rt = crate::Runtime::new((), |_: &(), _| crate::el().size(1.0, 1.0), (1.0, 1.0), crate::Env::default());
    rt.frame(0.0);
    let atlas = &mut rt.core_mut().text.atlas;
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);

    // Adjacent turned layer (180 deg around (120, 80): local [20..50, 60..90], screen [190..220, 70..100];
    // `units_into` unions both to ~[19, 59, 221, 101]) and swatch placed below that union inside height 160.
    // Even without 16+ spacer rects, gap_barrier keeps the turned layer out of the swatch run.
    let mut insts = vec![
        rect_inst([0.0, 0.0, size.0 as f32, size.1 as f32], [0.08, 0.1, 0.14, 1.0]),
        Instance::begin_layer([20.0, 60.0, 30.0, 30.0], NO_CLIP, LayerSpec::default())
            .turned(std::f32::consts::PI, [120.0, 80.0]),
        rect_inst([20.0, 60.0, 30.0, 30.0], [1.0, 0.5, 0.1, 1.0]),
        Instance::end_layer(),
        rect_inst([100.0, 120.0, 24.0, 24.0], [0.9, 0.1, 0.5, 1.0]),
    ];
    let child_idx = 2u32;
    let mid_idx = 4u32;
    let mid_dirty = [[98u32, 118, 28, 28]];

    // Frames 1..2: prime then seed kept frame and held instances.
    for _ in 0..2 {
        renderer.next_instances(1, None, &insts);
        assert_eq!(render_armed_scene(&gpu, &mut renderer, atlas, &insts, Some(&mid_dirty), clear, size).1, Ok(KeptDraw::Whole));
    }

    // Frame 2: valid arm_loop on disjoint middle swatch populates cached `loop_units`.
    insts[mid_idx as usize].fill = [0.1, 0.9, 0.5, 1.0];
    assert!(renderer.arm_loop(&gpu.device, &gpu.queue, 1, &insts, &[mid_idx], clear, size, OFFSCREEN_FORMAT, true).is_ok());
    assert!(renderer.cycle_leaves_layers(), "gap_barrier must keep adjacent turned layer unreached");
    assert!(renderer.lock_damage().loop_units.is_some());
    renderer.next_instances(1, Some(vec![mid_idx]), &insts);
    assert_eq!(render_armed_scene(&gpu, &mut renderer, atlas, &insts, None, clear, size).1, Ok(KeptDraw::Partial));

    // Frame 3: mirror `window/host/render.rs:285` calling `next_instances(paint, Some(patched))`
    // BEFORE `arm_loop` rejects a moved+recolored child inside the turned layer.
    insts[child_idx as usize].fill = [0.1, 0.9, 1.0, 1.0];
    insts[child_idx as usize].rect = [20.0, 60.0, 28.0, 30.0];
    renderer.next_instances(1, Some(vec![child_idx]), &insts);
    assert_eq!(
        renderer.arm_loop(&gpu.device, &gpu.queue, 1, &insts, &[child_idx], clear, size, OFFSCREEN_FORMAT, true),
        Err("layer"),
    );
    assert!(
        renderer.lock_damage().loop_units.is_none(),
        "rejected arm_loop must still invalidate loop_units when a patched rect changed",
    );

    // Fallback `arm_damage_culled` with a disjoint rect must NOT skip `prepare_layers`, so the
    // updated child hash is detected and the frame aborts to a full redraw matching a fresh render.
    renderer.arm_damage_culled(&gpu.device, &gpu.queue, &insts, &mid_dirty, clear, size, OFFSCREEN_FORMAT, true);
    assert!(!renderer.cycle_leaves_layers(), "arm_damage_culled fallback must not skip prepare_layers");
    let (px, drawn) = render_armed_scene(&gpu, &mut renderer, atlas, &insts, None, clear, size);
    assert_eq!(drawn, Err("layer"));
    assert_eq!(px, render_fresh(&gpu, atlas, &insts, clear, size));
}

#[test]
fn check_hazards_prefix_allows_halo_only_when_after_blur_and_outside_rect() {
    let b0 = sample_blur_at(3, [39, 19, 121, 57], [7, 0, 153, 89], 10.0);
    let b1 = sample_blur_at(8, [39, 139, 121, 177], [7, 107, 153, 200], 10.0);
    let empty_layers = LayerHazards::default();
    let prev_one = RetainedHazards { blurs: vec![b0.clone()], srgb_blend: true, ..Default::default() };
    let halo = [[58, 60, 64, 80]];
    let rect_hit = [[58, 40, 64, 52]];
    let border_hit = [[58, 56, 64, 70]];
    let after_b0 = BlurPrefix { first_changed: Some(4), allow_seed_halo: false };
    let at_b0 = BlurPrefix { first_changed: Some(3), allow_seed_halo: false };
    let before_b0 = BlurPrefix { first_changed: Some(2), allow_seed_halo: false };

    // Case B: halo-only dirty rect with first_changed > blur.at is safe.
    assert_eq!(check_hazards_for_rects(Some(&prev_one), &[b0.clone()], &empty_layers, &halo, mode_ok(), after_b0), Ok(()));
    // Case A: overlapping blur.rect (or its +1 px AA pad at y=56) always aborts even when after blur.at.
    assert_eq!(check_hazards_for_rects(Some(&prev_one), &[b0.clone()], &empty_layers, &rect_hit, mode_ok(), after_b0), Err("backdrop blur"));
    assert_eq!(check_hazards_for_rects(Some(&prev_one), &[b0.clone()], &empty_layers, &border_hit, mode_ok(), after_b0), Err("backdrop blur"));
    // Case C: unknown prefix or change at/before blur.at aborts on halo.
    assert_eq!(check_hazards_for_rects(Some(&prev_one), &[b0.clone()], &empty_layers, &halo, mode_ok(), BlurPrefix::NONE), Err("backdrop blur"));
    assert_eq!(check_hazards_for_rects(Some(&prev_one), &[b0.clone()], &empty_layers, &halo, mode_ok(), at_b0), Err("backdrop blur"));
    assert_eq!(check_hazards_for_rects(Some(&prev_one), &[b0.clone()], &empty_layers, &halo, mode_ok(), before_b0), Err("backdrop blur"));
    // Changed fade_stops or shifted blur index also blocks the halo exemption.
    let fade_mode = FrameRenderMode { fade_stops: [1, 2], ..mode_ok() };
    assert_eq!(check_hazards_for_rects(Some(&prev_one), &[b0.clone()], &empty_layers, &halo, fade_mode, after_b0), Err("backdrop blur"));
    let shifted = sample_blur_at(4, [39, 19, 121, 57], [7, 0, 153, 89], 10.0);
    let after_shifted = BlurPrefix { first_changed: Some(5), allow_seed_halo: false };
    assert_eq!(check_hazards_for_rects(Some(&prev_one), &[shifted], &empty_layers, &halo, mode_ok(), after_shifted), Err("backdrop blur"));
    // Two blurs: change between b0 (at=3) and b1 (at=8) allows b0's halo when disjoint from b1, aborts b1's halo.
    let both = vec![b0.clone(), b1];
    let prev_both = RetainedHazards { blurs: both.clone(), srgb_blend: true, ..Default::default() };
    let mid = BlurPrefix { first_changed: Some(5), allow_seed_halo: false };
    assert_eq!(check_hazards_for_rects(Some(&prev_both), &both, &empty_layers, &halo, mode_ok(), mid), Ok(()));
    assert_eq!(check_hazards_for_rects(Some(&prev_both), &both, &empty_layers, &[[58, 112, 64, 130]], mode_ok(), mid), Err("backdrop blur"));
    // Seed frames (prev = None) allow halo only when allow_seed_halo is set, still rejecting rect_hit and !dst_copy_src.
    let seed = BlurPrefix { first_changed: None, allow_seed_halo: true };
    assert_eq!(check_hazards_for_rects(None, &[b0.clone()], &empty_layers, &halo, mode_ok(), seed), Ok(()));
    assert_eq!(check_hazards_for_rects(None, &[b0.clone()], &empty_layers, &rect_hit, mode_ok(), seed), Err("backdrop blur"));
    let no_copy = FrameRenderMode { dst_copy_src: false, ..mode_ok() };
    assert_eq!(check_hazards_for_rects(None, &[b0], &empty_layers, &halo, no_copy, seed), Err("backdrop blur"));
}

#[test]
fn gpu_partial_damage_caret_painter_order_within_backdrop_blur_reach() {
    let Some(gpu) = Gpu::test_headless() else { return };
    rune_render_fx::backdrop_blur::register_backdrop_blur();
    let size = (220, 200);
    let clear = [0.05, 0.05, 0.08, 1.0];
    let mut rt = crate::Runtime::new((), |_: &(), _| crate::el().size(1.0, 1.0), (1.0, 1.0), crate::Env::default());
    rt.frame(0.0);
    let atlas = &mut rt.core_mut().text.atlas;
    // Toolbar blur [40, 20, 80, 36] sigma=10 -> reach=32 -> bounds [7, 0, 153, 89), rect_bounds [39, 19, 121, 57).
    let top_blur = blur_inst([40.0, 20.0, 80.0, 36.0], 10.0);
    let glass_tint = rect_inst([40.0, 20.0, 80.0, 36.0], [0.15, 0.15, 0.2, 0.4]);
    let bot_blur = blur_inst([40.0, 140.0, 80.0, 36.0], 10.0);
    let caret_rect = [60.0, 62.0, 2.0, 16.0];
    let caret_dirty = [[58u32, 60, 6, 20]];
    let white = [1.0, 1.0, 1.0, 1.0];
    let dim = [0.08, 0.1, 0.14, 1.0];

    // 1. Caret painted AFTER toolbar blur inside its 3σ halo (outside blur.rect): seeds Whole, then draws Partial.
    let scene_after = |col: [f32; 4], with_bot: bool| {
        let mut v = striped_bg(size);
        v.push(top_blur);
        v.push(glass_tint);
        v.push(rect_inst(caret_rect, col));
        if with_bot { v.push(bot_blur); }
        v
    };
    for with_bot in [false, true] {
        let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
        let f1 = scene_after(white, with_bot);
        assert_eq!(render_armed_scene(&gpu, &mut renderer, atlas, &f1, Some(&caret_dirty), clear, size).1, Ok(KeptDraw::Whole));
        let (p1, d1) = render_armed_scene(&gpu, &mut renderer, atlas, &f1, Some(&caret_dirty), clear, size);
        assert_eq!(d1, Ok(KeptDraw::Whole), "seed with_bot={with_bot}");
        assert_eq!(p1, render_fresh(&gpu, atlas, &f1, clear, size));
        for col in [dim, white] {
            let next = scene_after(col, with_bot);
            let (px, drawn) = render_armed_scene(&gpu, &mut renderer, atlas, &next, Some(&caret_dirty), clear, size);
            assert_eq!(drawn, Ok(KeptDraw::Partial), "partial caret with_bot={with_bot}");
            assert_eq!(px, render_fresh(&gpu, atlas, &next, clear, size));
        }
    }

    // 2. Caret painted BEFORE toolbar blur inside its 3σ halo aborts to whole redraw.
    let scene_before = |col: [f32; 4]| {
        let mut v = striped_bg(size);
        v.push(rect_inst(caret_rect, col));
        v.push(top_blur);
        v.push(glass_tint);
        v
    };
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let b1 = scene_before(white);
    for _ in 0..2 { assert_eq!(render_armed_scene(&gpu, &mut renderer, atlas, &b1, Some(&caret_dirty), clear, size).1, Ok(KeptDraw::Whole)); }
    let b2 = scene_before(dim);
    let (pb2, db2) = render_armed_scene(&gpu, &mut renderer, atlas, &b2, Some(&caret_dirty), clear, size);
    assert_eq!(db2, Err("backdrop blur"));
    assert_eq!(pb2, render_fresh(&gpu, atlas, &b2, clear, size));

    // 3. Caret painted AFTER a single-batch root blur overlapping blur.rect (or its +1 px AA border)
    //    reuses the cached pyramid on partial damage with 0 blur passes and bit-for-bit parity.
    for (overlap_rect, overlap_dirty) in [
        ([60.0, 30.0, 2.0, 16.0], [[58u32, 28, 6, 20]]),
        ([60.0, 56.0, 2.0, 12.0], [[58u32, 56, 6, 14]]),
    ] {
        let mut s = scene_after(white, false);
        s[5] = rect_inst(overlap_rect, white);
        let mut r = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
        for _ in 0..2 { assert_eq!(render_armed_scene(&gpu, &mut r, atlas, &s, Some(&overlap_dirty), clear, size).1, Ok(KeptDraw::Whole)); }
        let passes_before = r.backdrop_blur_encoded_passes();
        s[5] = rect_inst(overlap_rect, dim);
        let (po, do_res) = render_armed_scene(&gpu, &mut r, atlas, &s, Some(&overlap_dirty), clear, size);
        assert_eq!(do_res, Ok(KeptDraw::Partial));
        assert_eq!(r.backdrop_blur_encoded_passes(), passes_before);
        assert_eq!(po, render_fresh(&gpu, atlas, &s, clear, size));
    }

    // 4. arm_loop parity: caret after single-batch root blur stays Partial in both halo and blur.rect.
    #[cfg(not(target_arch = "wasm32"))]
    {
        let mut r = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
        let mut insts = scene_after(white, false);
        let caret_idx = 5u32;
        for _ in 0..2 {
            r.next_instances(1, None, &insts);
            assert_eq!(render_armed_scene(&gpu, &mut r, atlas, &insts, Some(&caret_dirty), clear, size).1, Ok(KeptDraw::Whole));
        }
        insts[caret_idx as usize].fill = dim;
        assert!(r.arm_loop(&gpu.device, &gpu.queue, 1, &insts, &[caret_idx], clear, size, OFFSCREEN_FORMAT, true).is_ok());
        r.next_instances(1, Some(vec![caret_idx]), &insts);
        let (pl, dl) = render_armed_scene(&gpu, &mut r, atlas, &insts, None, clear, size);
        assert_eq!(dl, Ok(KeptDraw::Partial));
        assert_eq!(pl, render_fresh(&gpu, atlas, &insts, clear, size));
        let passes_before = r.backdrop_blur_encoded_passes();
        let mut on_glass = insts.clone();
        on_glass[caret_idx as usize].rect = [60.0, 30.0, 2.0, 16.0];
        assert!(r.arm_loop(&gpu.device, &gpu.queue, 1, &on_glass, &[caret_idx], clear, size, OFFSCREEN_FORMAT, true).is_ok());
        r.next_instances(1, Some(vec![caret_idx]), &on_glass);
        let (pg, dg) = render_armed_scene(&gpu, &mut r, atlas, &on_glass, None, clear, size);
        assert_eq!(dg, Ok(KeptDraw::Partial));
        assert_eq!(r.backdrop_blur_encoded_passes(), passes_before);
        assert_eq!(pg, render_fresh(&gpu, atlas, &on_glass, clear, size));
    }
}
