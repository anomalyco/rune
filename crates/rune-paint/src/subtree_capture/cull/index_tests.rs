//! Parity, block-summary classification, and TLS scratch-pool tests for [`super::SubtreeTileCuller`].

#![forbid(unsafe_code)]

use core::f32::consts::FRAC_PI_4;

use bytemuck::{Zeroable, bytes_of};
use rune_core::rest_hooks::{run_thread_rest_hooks, run_thread_trim_hooks};
use rune_core::{BlendMode, ColorMatrix};

use super::{
    BlockSummary, CULL_BLOCK_SIZE, CullScratchStats, MAX_KEPT_CAP, MAX_STACK_CAP, ScopeFrame,
    ScopeMode, pooled_stats, rest_epoch, with_cull_scratch,
};
use crate::{
    BackdropFilterDraw, DropShadowEntry, EffectBackdropDraw, ElementShaderDraw, Instance,
    KIND_BACKDROP_BLUR, KIND_EFFECT, KIND_GLYPH, KIND_RECT, LAYER_DROP_SHADOW_PARAM,
    LAYER_MASK_PARAM, LAYER_MOTION_BLUR_PARAM, LAYER_SCROLL_FADE_BLUR_PARAM, LAYER_SHADER_PARAM,
    LayerDropShadowDraw, LayerMaskDraw, LayerMotionBlurDraw, LayerScrollFadeBlurDraw, LayerSpec,
    NO_CLIP, ScrollFadeBlurEdge, ScrollFadeExemptRange, ShaderSpec, SubtreeCapture, pack_u64_f32,
};

fn empty_capture(size: (u32, u32)) -> SubtreeCapture<u8> {
    SubtreeCapture {
        instances: Vec::new(),
        size,
        srgb_blend: true,
        fade_stops: [0.25, 0.75],
        font_smoothing: 3,
        has_surfaces: false,
        element_shaders: Vec::new(),
        layer_masks: Vec::new(),
        layer_motion_blurs: Vec::new(),
        layer_scroll_fade_blurs: Vec::new(),
        layer_drop_shadows: Vec::new(),
        layer_render_effects: Vec::new(),
        backdrop_filters: Vec::new(),
        effect_backdrops: Vec::new(),
    }
}

fn kind_inst(kind: f32, rect: [f32; 4], tag: f32) -> Instance {
    Instance {
        rect,
        fill: [tag, 0.25, 0.5, 1.0],
        params: [0.0, kind, 0.0, 1.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    }
}

fn rect_inst(rect: [f32; 4], tag: f32) -> Instance {
    kind_inst(KIND_RECT, rect, tag)
}

fn plain_layer(bounds: [f32; 4], clip: [f32; 4]) -> Instance {
    Instance::begin_layer(bounds, clip, LayerSpec::default())
}

fn tagged_layer(bounds: [f32; 4], clip: [f32; 4], param3: f32, state_hash: u64) -> Instance {
    let mut inst = plain_layer(bounds, clip);
    inst.params[3] = param3;
    inst.uv = pack_u64_f32(state_hash);
    inst
}

fn assert_capture_eq(a: &SubtreeCapture<u8>, b: &SubtreeCapture<u8>, label: &str) {
    assert_eq!(a.size, b.size, "{label}: size");
    assert_eq!(a.srgb_blend, b.srgb_blend, "{label}: srgb_blend");
    assert_eq!(a.fade_stops, b.fade_stops, "{label}: fade_stops");
    assert_eq!(a.font_smoothing, b.font_smoothing, "{label}: font_smoothing");
    assert_eq!(a.has_surfaces, b.has_surfaces, "{label}: has_surfaces");
    assert_eq!(a.instances.len(), b.instances.len(), "{label}: instances.len");
    for (idx, (ia, ib)) in a.instances.iter().zip(&b.instances).enumerate() {
        assert_eq!(bytes_of(ia), bytes_of(ib), "{label}: instance {idx}");
    }
    assert_eq!(a.element_shaders.len(), b.element_shaders.len(), "{label}: element_shaders.len");
    for (idx, (sa, sb)) in a.element_shaders.iter().zip(&b.element_shaders).enumerate() {
        assert_eq!(sa.layer_instance, sb.layer_instance, "{label}: shader {idx} layer_instance");
        assert_eq!(sa.spec.content_hash(), sb.spec.content_hash(), "{label}: shader {idx} spec");
        assert_eq!(sa.logical_size, sb.logical_size, "{label}: shader {idx} logical_size");
        assert_eq!(sa.element_rect, sb.element_rect, "{label}: shader {idx} element_rect");
        assert_eq!(sa.scale, sb.scale, "{label}: shader {idx} scale");
        assert_eq!(sa.time, sb.time, "{label}: shader {idx} time");
        assert_eq!(sa.params, sb.params, "{label}: shader {idx} params");
        assert_eq!(sa.param_count, sb.param_count, "{label}: shader {idx} param_count");
        assert_eq!(sa.pending, sb.pending, "{label}: shader {idx} pending");
        assert_eq!(sa.textures, sb.textures, "{label}: shader {idx} textures");
        assert_eq!(sa.state_hash, sb.state_hash, "{label}: shader {idx} state_hash");
    }
    assert_eq!(a.layer_masks, b.layer_masks, "{label}: layer_masks");
    assert_eq!(a.layer_motion_blurs, b.layer_motion_blurs, "{label}: layer_motion_blurs");
    assert_eq!(
        a.layer_scroll_fade_blurs, b.layer_scroll_fade_blurs,
        "{label}: layer_scroll_fade_blurs"
    );
    assert_eq!(
        a.layer_drop_shadows.len(),
        b.layer_drop_shadows.len(),
        "{label}: layer_drop_shadows.len"
    );
    // `layer_drop_shadows` may hold intentional `NaN` `reach_px` in fail-closed tests.
    assert_eq!(
        format!("{:?}", a.layer_drop_shadows),
        format!("{:?}", b.layer_drop_shadows),
        "{label}: layer_drop_shadows"
    );
    assert_eq!(a.backdrop_filters, b.backdrop_filters, "{label}: backdrop_filters");
    assert_eq!(a.effect_backdrops, b.effect_backdrops, "{label}: effect_backdrops");
}

#[test]
fn block_summary_classification_and_can_skip_predicates() {
    let mut cap = empty_capture((2000, 2000));
    assert!(cap.tile_culler().blocks().is_empty());

    // Plain block with unrotated glyphs (`0.0` and `-0.0`) and open infinite clip edges.
    let mut neg_zero_glyph = kind_inst(KIND_GLYPH, [20.0, 20.0, 8.0, 12.0], 2.0);
    neg_zero_glyph.params[0] = -0.0;
    let mut inf_clip = rect_inst([40.0, 40.0, 10.0, 10.0], 3.0);
    inf_clip.clip = [f32::NEG_INFINITY, f32::NEG_INFINITY, f32::INFINITY, f32::INFINITY];
    cap.instances = vec![
        rect_inst([0.0, 0.0, 10.0, 10.0], 1.0),
        kind_inst(KIND_GLYPH, [10.0, 10.0, 8.0, 12.0], 1.5),
        neg_zero_glyph,
        inf_clip,
    ];
    let culler = cap.tile_culler();
    assert!(matches!(culler.blocks(), [BlockSummary::Plain { .. }]));

    // 64 plain instances all clipped completely away -> `BlockSummary::Empty`.
    cap.instances = (0..CULL_BLOCK_SIZE)
        .map(|i| {
            let mut inst = rect_inst([0.0, 0.0, 10.0, 10.0], i as f32);
            inst.clip = [500.0, 500.0, 510.0, 510.0];
            inst
        })
        .collect();
    assert_eq!(cap.tile_culler().blocks(), &[BlockSummary::Empty]);

    // Every fail-closed trigger forces `HasScopeOrKeepAll` even inside a 64-instance plain block.
    let mut rot_glyph = kind_inst(KIND_GLYPH, [10.0, 10.0, 8.0, 8.0], 1.0);
    rot_glyph.params[0] = FRAC_PI_4;
    let mut nan_glyph = kind_inst(KIND_GLYPH, [10.0, 10.0, 8.0, 8.0], 1.0);
    nan_glyph.params[0] = f32::NAN;
    let mut nan_clip = rect_inst([10.0, 10.0, 8.0, 8.0], 1.0);
    nan_clip.clip = [f32::NAN, 0.0, 100.0, 100.0];
    let triggers = [
        rect_inst([10.0, 10.0, 8.0, 8.0], 1.0).with_spatial_id(1),
        kind_inst(KIND_EFFECT, [10.0, 10.0, 8.0, 8.0], 1.0),
        kind_inst(KIND_BACKDROP_BLUR, [10.0, 10.0, 8.0, 8.0], 1.0),
        plain_layer([0.0, 0.0, 10.0, 10.0], NO_CLIP),
        Instance::end_layer(),
        kind_inst(99.0, [10.0, 10.0, 8.0, 8.0], 1.0),
        rot_glyph,
        nan_glyph,
        rect_inst([f32::NAN, 0.0, 10.0, 10.0], 1.0),
        rect_inst([f32::INFINITY, 0.0, 10.0, 10.0], 1.0),
        rect_inst([0.0, 0.0, -1.0, 10.0], 1.0),
        rect_inst([0.0, 0.0, 10.0, -1.0], 1.0),
        nan_clip,
    ];
    for (ti, trigger) in triggers.into_iter().enumerate() {
        cap.instances = vec![rect_inst([0.0, 0.0, 10.0, 10.0], 0.0); CULL_BLOCK_SIZE];
        cap.instances[CULL_BLOCK_SIZE - 1] = trigger;
        assert_eq!(
            cap.tile_culler().blocks(),
            &[BlockSummary::HasScopeOrKeepAll],
            "trigger {ti} must fail closed"
        );
    }

    // `can_skip` boundary, partial-`NaN`, `KeepAll`, and `skip_depth` semantics.
    let plain = BlockSummary::Plain {
        union_aabb: [10.0, 10.0, 50.0, 50.0],
    };
    assert!(plain.can_skip(0, ScopeMode::Cull([50.0, 0.0, 100.0, 100.0])));
    assert!(plain.can_skip(0, ScopeMode::Cull([0.0, 50.0, 100.0, 100.0])));
    assert!(!plain.can_skip(0, ScopeMode::Cull([49.5, 49.5, 100.0, 100.0])));
    assert!(!plain.can_skip(0, ScopeMode::Cull([f32::NAN, 0.0, 100.0, 100.0])));
    assert!(!plain.can_skip(0, ScopeMode::Cull([f32::NAN, 60.0, 100.0, 100.0])));
    assert!(!plain.can_skip(0, ScopeMode::Cull([60.0, f32::NAN, 100.0, 100.0])));
    assert!(!plain.can_skip(0, ScopeMode::Cull([f32::INFINITY, 60.0, 100.0, 100.0])));
    assert!(!plain.can_skip(0, ScopeMode::KeepAll));
    assert!(!plain.can_skip(1, ScopeMode::KeepAll));
    assert!(!plain.can_skip(1, ScopeMode::Cull([50.0, 0.0, 100.0, 100.0])));
    assert!(BlockSummary::Empty.can_skip(0, ScopeMode::Cull([0.0, 0.0, 100.0, 100.0])));
    assert!(!BlockSummary::Empty.can_skip(0, ScopeMode::KeepAll));
    assert!(BlockSummary::Empty.can_skip(1, ScopeMode::KeepAll));
    assert!(!BlockSummary::HasScopeOrKeepAll.can_skip(0, ScopeMode::Cull([500.0, 500.0, 510.0, 510.0])));
    assert!(!BlockSummary::HasScopeOrKeepAll.can_skip(1, ScopeMode::Cull([500.0, 500.0, 510.0, 510.0])));
}

#[test]
fn tile_culler_matches_shifted_tile_across_lengths_and_boundaries() {
    for len in [0usize, 1, 63, 64, 65, 128, 129, 255, 500] {
        let mut cap = empty_capture((1024, 1024));
        cap.instances = (0..len)
            .map(|i| {
                let bx = ((i / CULL_BLOCK_SIZE) as f32) * 120.0 + ((i % 4) as f32) * 5.0;
                let by = ((i / CULL_BLOCK_SIZE) as f32) * 120.0 + (((i / 4) % 4) as f32) * 5.0;
                rect_inst([bx, by, 20.0, 20.0], i as f32)
            })
            .collect();
        let culler = cap.tile_culler();
        assert_eq!(culler.blocks().len(), len.div_ceil(CULL_BLOCK_SIZE));
        let tiles = [
            (0, 0, 1024, 1024),
            (0, 0, 2048, 2048),
            (0, 0, 0, 64),
            (0, 0, 64, 0),
            (0, 0, 64, 64),
            (118, 118, 40, 40),
            (156, 156, 40, 40),
            (240, 240, 120, 120),
            (900, 0, 100, 100),
            (1 << 24, 0, 64, 64),
            (u32::MAX, 0, 16, 16),
        ];
        for (x, y, w, h) in tiles {
            let expected = cap.shifted_tile(x, y, w, h);
            let actual = culler.shifted_tile(x, y, w, h);
            assert_capture_eq(&actual, &expected, &format!("len={len} tile=({x},{y},{w},{h})"));
        }
    }

    // Fine boundary scan around a single plain block at `[100..120, 100..120]`.
    let mut cap = empty_capture((300, 300));
    cap.instances = vec![rect_inst([100.0, 100.0, 20.0, 20.0], 7.0); CULL_BLOCK_SIZE];
    let culler = cap.tile_culler();
    for edge in 96..=124u32 {
        assert_capture_eq(
            &culler.shifted_tile(edge, 96, 30, 30),
            &cap.shifted_tile(edge, 96, 30, 30),
            &format!("left edge={edge}"),
        );
        assert_capture_eq(
            &culler.shifted_tile(0, 96, edge, 30),
            &cap.shifted_tile(0, 96, edge, 30),
            &format!("right edge={edge}"),
        );
    }
}

#[test]
fn tile_culler_matches_shifted_tile_with_scopes_sidecars_and_fail_closed() {
    let mut cap = empty_capture((1200, 1200));
    cap.has_surfaces = true;
    let mut insts = Vec::new();

    // 0: KeepAll blurred layer spanning an aligned 64-instance plain block plus 64 empty-clipped rects.
    let blur = LayerSpec { blur: 6.0, ..LayerSpec::default() };
    insts.push(Instance::begin_layer([0.0, 0.0, 50.0, 50.0], NO_CLIP, blur));
    for i in 0..CULL_BLOCK_SIZE * 2 {
        insts.push(rect_inst([900.0, 900.0, 10.0, 10.0], i as f32));
    }
    for i in 0..CULL_BLOCK_SIZE {
        let mut clipped = rect_inst([0.0, 0.0, 10.0, 10.0], 300.0 + i as f32);
        clipped.clip = [800.0, 800.0, 810.0, 810.0];
        insts.push(clipped);
    }
    insts.push(Instance::end_layer());

    // Disjoint clipped plain layer (`skip_depth > 0`) spanning an entire 64-instance plain block.
    insts.push(plain_layer([950.0, 950.0, 40.0, 40.0], [950.0, 950.0, 990.0, 990.0]));
    for i in 0..CULL_BLOCK_SIZE + 8 {
        insts.push(rect_inst([10.0, 10.0, 10.0, 10.0], 500.0 + i as f32));
    }
    insts.push(Instance::end_layer());

    // Mask, shader, motion blur, scroll-fade blur, sharp + NaN drop shadows, backdrop filter, effect.
    let mask_a_idx = insts.len() as u32;
    let mask_a = LayerMaskDraw::new(mask_a_idx, [10.0, 10.0, 80.0, 80.0], 0.0, &[(0.0, 1.0)]);
    insts.push(tagged_layer([10.0, 10.0, 80.0, 80.0], NO_CLIP, LAYER_MASK_PARAM, mask_a.state_hash));
    insts.push(rect_inst([20.0, 20.0, 12.0, 12.0], 601.0));
    insts.push(plain_layer([10.0, 10.0, 20.0, 20.0], NO_CLIP).with_blend_mode(BlendMode::Multiply));
    insts.push(Instance::end_layer());
    insts.push(Instance::end_layer());

    let mask_b_idx = insts.len() as u32;
    let mask_b = LayerMaskDraw::new(mask_b_idx, [600.0, 600.0, 80.0, 80.0], 0.0, &[(0.0, 1.0)]);
    insts.push(tagged_layer([600.0, 600.0, 80.0, 80.0], NO_CLIP, LAYER_MASK_PARAM, mask_b.state_hash));
    insts.push(rect_inst([610.0, 610.0, 12.0, 12.0], 602.0));
    insts.push(Instance::end_layer());

    let shader_idx = insts.len() as u32;
    let shader = ElementShaderDraw::new(
        shader_idx,
        ShaderSpec::new("fn fs_main() -> vec4<f32> { return vec4<f32>(1.0); }"),
        [30.0, 30.0],
        [5.0, 5.0, 30.0, 30.0],
        1.0,
        0.5,
        [[0.0; 4]; 16],
        0,
    );
    insts.push(tagged_layer([5.0, 5.0, 30.0, 30.0], NO_CLIP, LAYER_SHADER_PARAM, shader.state_hash));
    insts.push(rect_inst([700.0, 700.0, 10.0, 10.0], 603.0));
    insts.push(Instance::end_layer());

    let mb_idx = insts.len() as u32;
    let mb = LayerMotionBlurDraw::new(
        mb_idx,
        [0.0, 0.0, 50.0, 50.0],
        [25.0, 25.0],
        [20.0, 0.0],
        [0.0; 4],
        32.0,
        false,
    )
    .expect("motion blur");
    insts.push(tagged_layer([0.0, 0.0, 50.0, 50.0], NO_CLIP, LAYER_MOTION_BLUR_PARAM, mb.state_hash));
    insts.push(rect_inst([105.0, 10.0, 10.0, 10.0], 604.0));
    insts.push(Instance::end_layer());

    let sfb_idx = insts.len() as u32;
    let mut sfb = LayerScrollFadeBlurDraw::new(
        sfb_idx,
        [0.0, 0.0, 200.0, 200.0],
        [
            ScrollFadeBlurEdge { strip_width_px: 8.0, sigma_edge_px: 2.0 },
            ScrollFadeBlurEdge::default(),
            ScrollFadeBlurEdge::default(),
            ScrollFadeBlurEdge::default(),
        ],
    )
    .expect("scroll fade blur");
    sfb.exempt_ranges = vec![ScrollFadeExemptRange {
        start: sfb_idx + 1,
        end: sfb_idx + 3,
        edge_mask: 1,
    }];
    sfb.refresh_hash();
    insts.push(tagged_layer([0.0, 0.0, 200.0, 200.0], NO_CLIP, LAYER_SCROLL_FADE_BLUR_PARAM, sfb.state_hash));
    insts.push(rect_inst([950.0, 10.0, 10.0, 10.0], 605.0));
    insts.push(rect_inst([25.0, 25.0, 10.0, 10.0], 606.0));
    insts.push(Instance::end_layer());

    let ds_idx = insts.len() as u32;
    let mut ds = LayerDropShadowDraw::new(
        ds_idx,
        [0.0, 0.0, 20.0, 20.0],
        &[DropShadowEntry { offset_px: [2.0, 0.0], sigma_px: 0.0, color: [0.0, 0.0, 0.0, 1.0] }],
    )
    .expect("drop shadow");
    ds.reach_px[0] = f32::NAN;
    insts.push(tagged_layer([0.0, 0.0, 20.0, 20.0], NO_CLIP, LAYER_DROP_SHADOW_PARAM, ds.state_hash));
    insts.push(rect_inst([880.0, 880.0, 10.0, 10.0], 607.0));
    insts.push(Instance::end_layer());

    let bf_idx = insts.len() as u32;
    insts.push(kind_inst(KIND_BACKDROP_BLUR, [12.0, 12.0, 20.0, 20.0], 608.0));
    let eb_idx = insts.len() as u32;
    insts.push(kind_inst(KIND_EFFECT, [12.0, 12.0, 20.0, 20.0], 609.0));
    // Turned layer, rotated glyph, spatial-tagged rect, and NaN-clip rect.
    insts.push(plain_layer([0.0, 0.0, 10.0, 10.0], NO_CLIP).turned(FRAC_PI_4, [50.0, 50.0]));
    insts.push(rect_inst([770.0, 770.0, 10.0, 10.0], 610.0));
    insts.push(Instance::end_layer());
    let mut rot_glyph = kind_inst(KIND_GLYPH, [760.0, 760.0, 10.0, 10.0], 611.0);
    rot_glyph.params[0] = FRAC_PI_4;
    insts.push(rot_glyph);
    insts.push(rect_inst([750.0, 750.0, 10.0, 10.0], 612.0).with_spatial_id(4));
    let mut nan_clip = rect_inst([740.0, 740.0, 10.0, 10.0], 613.0);
    nan_clip.clip[2] = f32::NAN;
    insts.push(nan_clip);

    cap.instances = insts;
    cap.element_shaders = vec![shader];
    cap.layer_motion_blurs = vec![mb];
    cap.layer_scroll_fade_blurs = vec![sfb];
    cap.layer_drop_shadows = vec![ds];
    cap.backdrop_filters = vec![BackdropFilterDraw::new(bf_idx, ColorMatrix::grayscale(1.0))];
    cap.effect_backdrops = vec![EffectBackdropDraw::with_rect(eb_idx, [12.0, 12.0, 32.0, 32.0], true)];

    let tiles = [(0, 0, 100, 100), (15, 25, 100, 100), (580, 580, 120, 120), (940, 940, 80, 80)];
    for unsorted in [false, true] {
        cap.layer_masks = if unsorted {
            vec![mask_b.clone(), mask_a.clone()]
        } else {
            vec![mask_a.clone(), mask_b.clone()]
        };
        let culler = cap.tile_culler();
        for (x, y, w, h) in tiles {
            assert_capture_eq(
                &culler.shifted_tile(x, y, w, h),
                &cap.shifted_tile(x, y, w, h),
                &format!("unsorted={unsorted} tile=({x},{y},{w},{h})"),
            );
        }
    }

    // Unclosed disjoint scope spanning a plain block falls back identically.
    let mut unclosed = empty_capture((600, 600));
    unclosed.instances.push(plain_layer([400.0, 400.0, 20.0, 20.0], [400.0, 400.0, 420.0, 420.0]));
    for i in 0..CULL_BLOCK_SIZE * 2 {
        unclosed.instances.push(rect_inst([10.0, 10.0, 10.0, 10.0], i as f32));
    }
    let uc = unclosed.tile_culler();
    assert_capture_eq(&uc.shifted_tile(10, 20, 100, 100), &unclosed.shifted_tile(10, 20, 100, 100), "unclosed");

    // Aligned 64-instance `Plain` and `Empty` blocks inside a `KeepAll` layer stay preserved.
    let mut keep_all = empty_capture((1200, 1200));
    keep_all.instances.push(Instance::begin_layer([0.0, 0.0, 50.0, 50.0], NO_CLIP, blur));
    keep_all.instances.extend(
        (1..CULL_BLOCK_SIZE * 2).map(|i| rect_inst([900.0, 900.0, 10.0, 10.0], i as f32)),
    );
    keep_all.instances.extend((0..CULL_BLOCK_SIZE).map(|i| {
        let mut clipped = rect_inst([0.0, 0.0, 10.0, 10.0], 300.0 + i as f32);
        clipped.clip = [800.0, 800.0, 810.0, 810.0];
        clipped
    }));
    keep_all.instances.push(Instance::end_layer());
    let kc = keep_all.tile_culler();
    assert!(matches!(
        kc.blocks(),
        [
            BlockSummary::HasScopeOrKeepAll,
            BlockSummary::Plain { .. },
            BlockSummary::Empty,
            BlockSummary::HasScopeOrKeepAll,
        ]
    ));
    let kept = kc.shifted_tile(0, 0, 100, 100);
    assert_eq!(kept.instances.len(), CULL_BLOCK_SIZE * 3 + 1);
    assert_capture_eq(&kept, &keep_all.shifted_tile(0, 0, 100, 100), "aligned keep_all");
}

#[test]
fn cull_scratch_reuse_caps_and_reentrancy() {
    with_cull_scratch(|_| {});
    run_thread_rest_hooks();
    assert_eq!(pooled_stats(), None);

    // Oversized buffers shrink to steady-state caps and clear length to 0.
    with_cull_scratch(|s| {
        s.kept_old.reserve(MAX_KEPT_CAP + 256);
        s.kept_old.push(1);
        s.stack.reserve(MAX_STACK_CAP + 32);
        s.stack.push(ScopeFrame { mode: ScopeMode::KeepAll, open_out_idx: 0, can_elide_empty: false });
    });
    let st = pooled_stats().expect("pool retained");
    assert_eq!(st.kept_len, 0);
    assert!(st.kept_cap <= MAX_KEPT_CAP);
    assert_eq!(st.stack_len, 0);
    assert!(st.stack_cap <= MAX_STACK_CAP);

    // Under-cap allocation stays warm and is reused without reallocating; re-entry uses fresh fallback.
    run_thread_rest_hooks();
    with_cull_scratch(|s| {
        s.kept_old.reserve(64);
        s.stack.reserve(8);
    });
    let warm = pooled_stats().expect("warm pool");
    assert!(warm.kept_cap >= 64 && warm.kept_cap <= MAX_KEPT_CAP);
    assert!(warm.stack_cap >= 8 && warm.stack_cap <= MAX_STACK_CAP);

    with_cull_scratch(|outer| {
        assert_eq!(pooled_stats(), None);
        outer.kept_old.push(42);
        outer.stack.push(ScopeFrame { mode: ScopeMode::KeepAll, open_out_idx: 3, can_elide_empty: true });
        let outer_ptr = outer.kept_old.as_ptr();
        let outer_cap = outer.kept_old.capacity();

        with_cull_scratch(|inner| {
            assert!(inner.kept_old.is_empty());
            assert!(inner.stack.is_empty());
            inner.kept_old.extend([7, 8, 9]);
        });

        assert_eq!(outer.kept_old.as_slice(), &[42]);
        assert_eq!(outer.kept_old.as_ptr(), outer_ptr);
        assert_eq!(outer.kept_old.capacity(), outer_cap);
        assert_eq!(outer.stack.len(), 1);
    });
    let restored = pooled_stats().expect("outer restored");
    assert_eq!(restored, CullScratchStats { kept_len: 0, kept_cap: warm.kept_cap, stack_len: 0, stack_cap: warm.stack_cap });

    // End-to-end `shifted_tile` and `tile_culler().shifted_tile` warm and reuse the same pool.
    run_thread_rest_hooks();
    let mut cap = empty_capture((400, 400));
    cap.instances = vec![
        plain_layer([0.0, 0.0, 200.0, 200.0], NO_CLIP),
        rect_inst([10.0, 10.0, 20.0, 20.0], 1.0),
        kind_inst(KIND_EFFECT, [15.0, 15.0, 10.0, 10.0], 2.0),
        Instance::end_layer(),
    ];
    cap.effect_backdrops = vec![EffectBackdropDraw::with_rect(2, [15.0, 15.0, 25.0, 25.0], false)];
    let one = cap.shifted_tile(0, 0, 100, 100);
    let after_one = pooled_stats().expect("shifted_tile warms pool");
    assert_eq!(after_one.kept_len, 0);
    assert!(after_one.kept_cap > 0);
    assert_eq!(after_one.stack_len, 0);
    assert!(after_one.stack_cap > 0);
    let two = cap.tile_culler().shifted_tile(0, 0, 100, 100);
    assert_capture_eq(&two, &one, "pooled e2e");
    assert_eq!(pooled_stats(), Some(after_one));

    run_thread_rest_hooks();
}

#[test]
fn cull_scratch_trim_and_rest_hooks_release_and_fence() {
    with_cull_scratch(|s| s.kept_old.reserve(64));
    assert!(pooled_stats().is_some());

    let e0 = rest_epoch();
    run_thread_trim_hooks();
    assert_eq!(pooled_stats(), None);
    assert_eq!(rest_epoch(), e0.wrapping_add(1));

    // Repeated checkouts do not duplicate hook registration.
    for _ in 0..8 {
        with_cull_scratch(|s| s.kept_old.reserve(64));
    }
    let e1 = rest_epoch();
    run_thread_rest_hooks();
    assert_eq!(pooled_stats(), None);
    assert_eq!(rest_epoch(), e1.wrapping_add(1));

    // Mid-scope trim and rest hooks prevent put-back on guard drop.
    with_cull_scratch(|s| {
        s.kept_old.reserve(64);
        run_thread_trim_hooks();
    });
    assert_eq!(pooled_stats(), None);

    with_cull_scratch(|s| {
        s.kept_old.reserve(64);
        run_thread_rest_hooks();
    });
    assert_eq!(pooled_stats(), None);

    // Stale outer guard cannot overwrite a newer inner scratch created after the hook fired.
    with_cull_scratch(|outer| {
        outer.kept_old.reserve(256);
        run_thread_rest_hooks();
        with_cull_scratch(|inner| {
            inner.kept_old.reserve(32);
        });
    });
    let st = pooled_stats().expect("post-hook inner scratch retained");
    assert!(st.kept_cap >= 32 && st.kept_cap < 256);

    run_thread_rest_hooks();
    assert_eq!(pooled_stats(), None);
}

#[cfg(panic = "unwind")]
#[test]
fn cull_scratch_unwind_clears_caps_and_returns_slot() {
    with_cull_scratch(|_| {});
    run_thread_rest_hooks();

    let res = std::panic::catch_unwind(|| {
        with_cull_scratch(|s| {
            s.kept_old.reserve(MAX_KEPT_CAP + 128);
            s.kept_old.push(9);
            s.stack.reserve(MAX_STACK_CAP + 16);
            s.stack.push(ScopeFrame { mode: ScopeMode::KeepAll, open_out_idx: 0, can_elide_empty: false });
            panic!("simulated cull panic");
        });
    });
    assert!(res.is_err());

    let st = pooled_stats().expect("guard returns scratch on unwind");
    assert_eq!(st.kept_len, 0);
    assert_eq!(st.stack_len, 0);
    assert!(st.kept_cap <= MAX_KEPT_CAP);
    assert!(st.stack_cap <= MAX_STACK_CAP);
    run_thread_rest_hooks();
}
