//! Unit tests for tile-frustum instance and layer-scope culling in `SubtreeCapture::shifted_tile`.

#![forbid(unsafe_code)]

use core::f32::consts::FRAC_PI_4;

use bytemuck::{Zeroable, bytes_of};
use rune_core::{BlendMode, ColorMatrix};

use crate::{
    BackdropFilterDraw, DropShadowEntry, EffectBackdropDraw, ElementShaderDraw, Instance,
    KIND_BACKDROP_BLUR, KIND_DASHED, KIND_EFFECT, KIND_GLYPH, KIND_GRADIENT, KIND_IMAGE,
    KIND_INSET, KIND_RADIAL, KIND_RECT, KIND_SEGMENT, KIND_SHADOW, KIND_TRIANGLE, Kind,
    LAYER_DROP_SHADOW_PARAM, LAYER_MASK_PARAM, LAYER_MOTION_BLUR_PARAM,
    LAYER_SCROLL_FADE_BLUR_PARAM, LAYER_SHADER_PARAM, LayerDropShadowDraw, LayerFilter,
    LayerMaskDraw, LayerMotionBlurDraw, LayerScrollFadeBlurDraw, LayerSpec, NO_CLIP,
    ScrollFadeBlurEdge, ScrollFadeExemptRange, ShaderSpec, SubtreeCapture, pack_u64_f32,
};

fn empty_capture(size: (u32, u32)) -> SubtreeCapture<u8> {
    SubtreeCapture {
        instances: Vec::new(),
        size,
        srgb_blend: true,
        fade_stops: [0.25, 0.75],
        font_smoothing: 7,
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

fn rect_inst(rect: [f32; 4], tag: f32) -> Instance {
    Instance {
        rect,
        fill: [tag, 0.5, 0.25, 1.0],
        params: [0.0, KIND_RECT, 0.0, 1.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    }
}

fn kind_inst(kind: f32, rect: [f32; 4], tag: f32) -> Instance {
    Instance {
        rect,
        fill: [tag, 0.0, 0.0, 1.0],
        params: [0.0, kind, 0.0, 1.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    }
}

fn shadow_inst(rect: [f32; 4], sigma: f32, tag: f32) -> Instance {
    Instance {
        rect,
        fill: [tag, 0.0, 0.0, 1.0],
        params: [0.0, KIND_SHADOW, sigma, 1.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    }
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

fn tags_of(instances: &[Instance]) -> Vec<f32> {
    instances
        .iter()
        .filter(|i| !matches!(i.kind(), Some(Kind::Layer | Kind::LayerEnd)))
        .map(|i| i.fill[0])
        .collect()
}

fn assert_layers_balanced(instances: &[Instance]) {
    let mut depth = 0usize;
    for inst in instances {
        match inst.kind() {
            Some(Kind::Layer) => depth += 1,
            Some(Kind::LayerEnd) => {
                assert!(depth > 0, "unmatched Kind::LayerEnd");
                depth -= 1;
            }
            _ => {}
        }
    }
    assert_eq!(depth, 0, "unclosed Kind::Layer");
}

fn shifted_ref(capture: &SubtreeCapture<u8>, x: u32, y: u32) -> Vec<Instance> {
    let mut out = capture.instances.clone();
    if x != 0 || y != 0 {
        let (dx, dy) = (-(x as f32), -(y as f32));
        for inst in &mut out {
            inst.translate(dx, dy);
        }
    }
    out
}

#[test]
fn basic_tile_culling_origin_tile_disjoint_and_zero_size() {
    let mut cap = empty_capture((400, 400));
    cap.has_surfaces = true;
    cap.instances = vec![
        rect_inst([0.0, 0.0, 40.0, 40.0], 1.0),
        rect_inst([80.0, 120.0, 30.0, 20.0], 2.0),
        rect_inst([120.0, 120.0, 30.0, 20.0], 3.0),
        rect_inst([190.0, 120.0, 30.0, 20.0], 4.0),
        rect_inst([250.0, 250.0, 20.0, 20.0], 5.0),
        kind_inst(KIND_GLYPH, [130.0, 150.0, 8.0, 12.0], 6.0),
        kind_inst(KIND_GLYPH, [350.0, 350.0, 8.0, 12.0], 7.0),
    ];

    let mid = cap.shifted_tile(100, 100, 100, 100);
    assert_eq!(mid.size, (100, 100));
    assert!(mid.srgb_blend);
    assert_eq!(mid.fade_stops, [0.25, 0.75]);
    assert_eq!(mid.font_smoothing, 7);
    assert!(mid.has_surfaces);
    assert_eq!(tags_of(&mid.instances), vec![2.0, 3.0, 4.0, 6.0]);
    let expected = shifted_ref(&cap, 100, 100);
    assert_eq!(bytes_of(&mid.instances[0]), bytes_of(&expected[1]));
    assert_eq!(bytes_of(&mid.instances[1]), bytes_of(&expected[2]));
    assert_eq!(bytes_of(&mid.instances[2]), bytes_of(&expected[3]));
    assert_eq!(bytes_of(&mid.instances[3]), bytes_of(&expected[5]));

    // Origin tile `(0, 0)` of a multi-tile capture still culls off-tile instances without shifting.
    let origin = cap.shifted_tile(0, 0, 100, 100);
    assert_eq!(tags_of(&origin.instances), vec![1.0]);
    assert_eq!(bytes_of(&origin.instances[0]), bytes_of(&cap.instances[0]));

    // Completely disjoint tile keeps zero instances and performs zero instance allocation.
    let disjoint = cap.shifted_tile(300, 0, 80, 80);
    assert!(disjoint.instances.is_empty());
    assert_eq!(disjoint.instances.capacity(), 0);

    // Zero-width / zero-height tile returns empty while preserving metadata.
    let zero_w = cap.shifted_tile(100, 100, 0, 100);
    assert!(zero_w.instances.is_empty());
    assert_eq!(zero_w.size, (0, 100));
    assert_eq!(zero_w.font_smoothing, 7);
    let zero_h = cap.shifted_tile(100, 100, 100, 0);
    assert!(zero_h.instances.is_empty());
    assert_eq!(zero_h.size, (100, 0));
}

#[test]
fn full_cover_fast_path_preserves_stream_verbatim() {
    let mut cap = empty_capture((200, 200));
    cap.instances = vec![
        rect_inst([10.0, 10.0, 20.0, 20.0], 1.0),
        rect_inst([500.0, 500.0, 20.0, 20.0], 2.0),
    ];
    let exact = cap.shifted_tile(0, 0, 200, 200);
    assert_eq!(tags_of(&exact.instances), vec![1.0, 2.0]);
    let larger = cap.shifted_tile(0, 0, 300, 250);
    assert_eq!(larger.size, (300, 250));
    assert_eq!(tags_of(&larger.instances), vec![1.0, 2.0]);
}

#[test]
fn outsets_bands_clips_and_open_edge_semantics() {
    let mut cap = empty_capture((1000, 1000));
    let mut soft_hit = rect_inst([108.0, 10.0, 20.0, 20.0], 1.0);
    soft_hit.params[2] = 5.0; // grow = 1 + 10 = 11, +1 pad = 12 -> 96 < 100
    let mut soft_miss = rect_inst([120.0, 10.0, 20.0, 20.0], 2.0);
    soft_miss.params[2] = 5.0; // 120 - 12 = 108 >= 100

    let shadow_hit = shadow_inst([150.0, 10.0, 20.0, 20.0], 20.0, 3.0); // 150 - 62 = 88 < 100
    let shadow_miss = shadow_inst([170.0, 10.0, 20.0, 20.0], 20.0, 4.0); // 170 - 62 = 108 >= 100

    let mut band_miss = shadow_inst([150.0, 10.0, 20.0, 20.0], 20.0, 5.0);
    band_miss.uv = [-5.0, -5.0, -25.0, 25.0]; // band [145, 5, 175, 35]
    let mut band_hit = shadow_inst([150.0, 10.0, 20.0, 20.0], 20.0, 6.0);
    band_hit.uv = [-60.0, -5.0, -25.0, 25.0]; // band [90, 5, 175, 35]

    let mut clipped_out = rect_inst([10.0, 10.0, 40.0, 40.0], 7.0);
    clipped_out.clip = [200.0, 200.0, 300.0, 300.0];

    let mut misc = vec![
        soft_hit,
        soft_miss,
        shadow_hit,
        shadow_miss,
        band_miss,
        band_hit,
        clipped_out,
    ];
    for (idx, kind) in [
        KIND_INSET,
        KIND_GRADIENT,
        KIND_SEGMENT,
        KIND_TRIANGLE,
        KIND_IMAGE,
        KIND_DASHED,
        KIND_RADIAL,
    ]
    .into_iter()
    .enumerate()
    {
        let base = 10.0 + idx as f32 * 2.0;
        misc.push(kind_inst(kind, [101.0, 10.0, 10.0, 10.0], base)); // 101 - 2 = 99 < 100
        misc.push(kind_inst(kind, [105.0, 10.0, 10.0, 10.0], base + 1.0)); // 105 - 2 = 103 >= 100
    }
    cap.instances = misc;

    let out = cap.shifted_tile(0, 0, 100, 100);
    assert_eq!(
        tags_of(&out.instances),
        vec![1.0, 3.0, 6.0, 10.0, 12.0, 14.0, 16.0, 18.0, 20.0, 22.0]
    );

    // `NO_CLIP` edges (`±1e6`) stay open past `1e6` so large exact-`f32` tiles keep overlapping rects.
    let mut big = empty_capture((2_000_000, 200));
    big.instances = vec![
        rect_inst([1_200_010.0, 10.0, 20.0, 20.0], 1.0),
        rect_inst([10.0, 10.0, 20.0, 20.0], 2.0),
    ];
    let slice = big.shifted_tile(1_200_000, 0, 100, 100);
    assert_eq!(tags_of(&slice.instances), vec![1.0]);
    assert_eq!(slice.instances[0].rect[0], 10.0);
}

#[test]
fn layer_scope_culling_nesting_empty_elision_and_blend_modes() {
    let mut cap = empty_capture((600, 600));
    cap.instances = vec![
        // Disjoint clipped outer scope containing nested inner scope and on-tile child: all dropped.
        plain_layer([0.0, 0.0, 50.0, 50.0], [400.0, 400.0, 500.0, 500.0]),
        plain_layer([0.0, 0.0, 50.0, 50.0], NO_CLIP),
        rect_inst([10.0, 10.0, 20.0, 20.0], 1.0),
        kind_inst(KIND_BACKDROP_BLUR, [10.0, 10.0, 20.0, 20.0], 2.0),
        Instance::end_layer(),
        Instance::end_layer(),
        // Nested unclipped layers with only off-tile children: cascaded empty-layer elision.
        plain_layer([0.0, 0.0, 50.0, 50.0], NO_CLIP),
        plain_layer([0.0, 0.0, 50.0, 50.0], NO_CLIP),
        rect_inst([300.0, 300.0, 20.0, 20.0], 3.0),
        Instance::end_layer(),
        Instance::end_layer(),
        // Unclipped layer whose `rect` hint is off-tile, but whose child overflows onto the tile.
        plain_layer([400.0, 400.0, 10.0, 10.0], NO_CLIP),
        rect_inst([500.0, 500.0, 10.0, 10.0], 4.0),
        rect_inst([20.0, 20.0, 10.0, 10.0], 5.0),
        Instance::end_layer(),
        // Non-transparent-preserving blend mode (`Darken`) must never elide or drop sibling bounds.
        plain_layer([0.0, 0.0, 10.0, 10.0], NO_CLIP).with_blend_mode(BlendMode::Darken),
        rect_inst([350.0, 10.0, 10.0, 10.0], 6.0),
        Instance::end_layer(),
        plain_layer([0.0, 0.0, 10.0, 10.0], NO_CLIP).with_blend_mode(BlendMode::SrcIn),
        Instance::end_layer(),
        plain_layer([0.0, 0.0, 10.0, 10.0], NO_CLIP).with_blend_mode(BlendMode::DstIn),
        Instance::end_layer(),
    ];

    let out = cap.shifted_tile(0, 0, 100, 100);
    assert_layers_balanced(&out.instances);
    assert_eq!(tags_of(&out.instances), vec![5.0, 6.0]);
    // Surviving: `[L, 5, E, L(Darken), 6, E, L(SrcIn), E, L(DstIn), E]`.
    assert_eq!(out.instances.len(), 10);

    // Stray end and unclosed layer are preserved conservatively without panicking.
    let mut malformed = empty_capture((200, 200));
    malformed.instances = vec![
        Instance::end_layer(),
        plain_layer([0.0, 0.0, 50.0, 50.0], NO_CLIP),
        rect_inst([10.0, 10.0, 10.0, 10.0], 9.0),
    ];
    let kept = malformed.shifted_tile(0, 0, 100, 100);
    assert_eq!(kept.instances.len(), 3);
    assert_eq!(kept.instances[0].kind(), Some(Kind::LayerEnd));
    assert_eq!(kept.instances[1].kind(), Some(Kind::Layer));
}

#[test]
fn cached_and_mipped_layers_preserve_full_contents_when_visible() {
    let mut cap = empty_capture((800, 800));
    let mut cache_miss = plain_layer([400.0, 400.0, 100.0, 100.0], NO_CLIP);
    cache_miss.params[3] = 1.0;
    let mut cache_hit = plain_layer([80.0, 0.0, 200.0, 100.0], NO_CLIP);
    cache_hit.params[3] = 1.0;
    let mipped = plain_layer([0.0, 0.0, 200.0, 100.0], NO_CLIP).with_layer_mips(true);
    let sharp = plain_layer([0.0, 0.0, 200.0, 100.0], NO_CLIP).with_layer_filter(LayerFilter::Sharp);

    cap.instances = vec![
        cache_miss,
        rect_inst([10.0, 10.0, 10.0, 10.0], 1.0),
        Instance::end_layer(),
        cache_hit,
        rect_inst([250.0, 10.0, 10.0, 10.0], 2.0),
        Instance::end_layer(),
        mipped,
        rect_inst([600.0, 10.0, 10.0, 10.0], 3.0),
        Instance::end_layer(),
        sharp,
        rect_inst([600.0, 10.0, 10.0, 10.0], 4.0),
        Instance::end_layer(),
    ];

    let out = cap.shifted_tile(0, 0, 100, 100);
    assert_layers_balanced(&out.instances);
    assert_eq!(tags_of(&out.instances), vec![2.0, 3.0]);
}

#[test]
fn layer_filter_outsets_expand_cull_rect() {
    let mut cap = empty_capture((1000, 1000));
    let blur_spec = LayerSpec {
        blur: 10.0,
        ..LayerSpec::default()
    };
    let half_blur = LayerSpec {
        blur: 5.0,
        ..LayerSpec::default()
    };

    // Unsorted drop-shadow sidecar attached to layer index 10.
    let ds = LayerDropShadowDraw::new(
        10,
        [0.0, 0.0, 50.0, 50.0],
        &[DropShadowEntry {
            offset_px: [30.0, 0.0],
            sigma_px: 0.0,
            color: [0.0, 0.0, 0.0, 1.0],
        }],
    )
    .expect("drop shadow");
    let ds_dummy = LayerDropShadowDraw::new(
        999,
        [0.0, 0.0, 10.0, 10.0],
        &[DropShadowEntry {
            offset_px: [1.0, 0.0],
            sigma_px: 0.0,
            color: [0.0, 0.0, 0.0, 1.0],
        }],
    )
    .expect("dummy drop shadow");
    let mb = LayerMotionBlurDraw::new(
        15,
        [0.0, 0.0, 50.0, 50.0],
        [25.0, 25.0],
        [40.0, 0.0],
        [0.0; 4],
        64.0,
        false,
    )
    .expect("motion blur");
    let sfb = LayerScrollFadeBlurDraw::new(
        19,
        [0.0, 0.0, 500.0, 500.0],
        [
            ScrollFadeBlurEdge::default(),
            ScrollFadeBlurEdge {
                strip_width_px: 40.0,
                sigma_edge_px: 10.0,
            },
            ScrollFadeBlurEdge::default(),
            ScrollFadeBlurEdge::default(),
        ],
    )
    .expect("scroll fade blur");

    cap.layer_drop_shadows = vec![ds_dummy, ds.clone()]; // intentionally unsorted
    cap.layer_motion_blurs = vec![mb.clone()];
    cap.layer_scroll_fade_blurs = vec![sfb.clone()];
    cap.instances = vec![
        // 0..3: Clipped disjoint blur layer (clip applies after blur -> skipped).
        Instance::begin_layer([0.0, 0.0, 50.0, 50.0], [500.0, 500.0, 600.0, 600.0], blur_spec),
        rect_inst([505.0, 505.0, 10.0, 10.0], 1.0),
        Instance::end_layer(),
        // 3..9: Visible nested Gaussian blur layers retain all children so tight bbox stays exact.
        Instance::begin_layer([0.0, 0.0, 10.0, 10.0], NO_CLIP, half_blur),
        Instance::begin_layer([0.0, 0.0, 10.0, 10.0], NO_CLIP, half_blur),
        rect_inst([75.0, 120.0, 10.0, 10.0], 2.0),
        rect_inst([10.0, 120.0, 10.0, 10.0], 3.0),
        Instance::end_layer(),
        Instance::end_layer(),
        // 9: padding rect (off-tile) so drop shadow sits at 10
        rect_inst([900.0, 900.0, 10.0, 10.0], 99.0),
        // 10..15: Drop shadow `offset = [+30, 0]` expands LEFT by 30 px, RIGHT by 0 px.
        tagged_layer([0.0, 0.0, 50.0, 50.0], NO_CLIP, LAYER_DROP_SHADOW_PARAM, ds.state_hash),
        rect_inst([75.0, 120.0, 10.0, 10.0], 4.0),  // casts right into [100, 200] -> kept
        rect_inst([20.0, 120.0, 10.0, 10.0], 5.0),  // too far left -> dropped
        rect_inst([215.0, 120.0, 10.0, 10.0], 6.0), // right of tile -> dropped
        Instance::end_layer(),
        // 15..19: Motion blur `reach_px = [20, 0]` (+1 pad = 21).
        tagged_layer([0.0, 0.0, 50.0, 50.0], NO_CLIP, LAYER_MOTION_BLUR_PARAM, mb.state_hash),
        rect_inst([82.0, 120.0, 10.0, 10.0], 7.0), // kept
        rect_inst([20.0, 120.0, 10.0, 10.0], 8.0), // dropped
        Instance::end_layer(),
        // 19..23: Scroll fade blur `sigma = 10` (`ceil(30) + 2 = 32 px` outset).
        tagged_layer(
            [0.0, 0.0, 500.0, 500.0],
            NO_CLIP,
            LAYER_SCROLL_FADE_BLUR_PARAM,
            sfb.state_hash,
        ),
        rect_inst([120.0, 68.0, 10.0, 10.0], 9.0),  // kept
        rect_inst([120.0, 10.0, 10.0, 10.0], 10.0), // dropped
        Instance::end_layer(),
        // 23..26: Missing motion-blur sidecar fails closed and keeps child.
        tagged_layer([0.0, 0.0, 10.0, 10.0], NO_CLIP, LAYER_MOTION_BLUR_PARAM, 0),
        rect_inst([800.0, 800.0, 10.0, 10.0], 11.0),
        Instance::end_layer(),
    ];

    let out = cap.shifted_tile(100, 100, 100, 100);
    assert_layers_balanced(&out.instances);
    assert_eq!(tags_of(&out.instances), vec![2.0, 3.0, 4.0, 7.0, 9.0, 11.0]);
    assert_eq!(out.layer_drop_shadows.len(), 1);
    assert_eq!(out.layer_drop_shadows[0].box_rect[0], -100.0);
    assert_eq!(out.layer_motion_blurs.len(), 1);
    assert_eq!(out.layer_scroll_fade_blurs.len(), 1);
}

#[test]
fn sidecars_and_scroll_fade_exempt_ranges_remap_and_refresh_hashes() {
    let mut cap = empty_capture((1000, 1000));
    let dropped_mask = LayerMaskDraw::new(0, [500.0, 500.0, 50.0, 50.0], 0.0, &[(0.0, 1.0)]);
    let dropped_bf = BackdropFilterDraw::new(1, ColorMatrix::brightness(1.2));
    let dropped_eb = EffectBackdropDraw::with_rect(2, [500.0, 500.0, 550.0, 550.0], false);

    let kept_mask = LayerMaskDraw::new(4, [20.0, 20.0, 60.0, 60.0], 0.0, &[(0.0, 1.0)]);
    let kept_shader = ElementShaderDraw::new(
        7,
        ShaderSpec::new("fn fs_main() -> vec4<f32> { return vec4<f32>(1.0); }"),
        [40.0, 40.0],
        [10.0, 10.0, 40.0, 40.0],
        1.0,
        0.0,
        [[0.0; 4]; 16],
        0,
    );
    let mut sfb = LayerScrollFadeBlurDraw::new(
        10,
        [0.0, 0.0, 200.0, 200.0],
        [
            ScrollFadeBlurEdge {
                strip_width_px: 10.0,
                sigma_edge_px: 2.0,
            },
            ScrollFadeBlurEdge::default(),
            ScrollFadeBlurEdge::default(),
            ScrollFadeBlurEdge::default(),
        ],
    )
    .expect("sfb");
    sfb.exempt_ranges = vec![
        ScrollFadeExemptRange { start: 11, end: 13, edge_mask: 0x1 }, // 11 dropped, 12 kept
        ScrollFadeExemptRange { start: 13, end: 14, edge_mask: 0x2 }, // 13 dropped -> removed
    ];
    sfb.refresh_hash();

    let kept_bf = BackdropFilterDraw::new(15, ColorMatrix::grayscale(1.0));
    let kept_eb = EffectBackdropDraw::with_rect(16, [12.0, 14.0, 40.0, 44.0], true);

    cap.layer_masks = vec![dropped_mask.clone(), kept_mask.clone()];
    cap.element_shaders = vec![kept_shader.clone()];
    cap.layer_scroll_fade_blurs = vec![sfb.clone()];
    cap.backdrop_filters = vec![dropped_bf, kept_bf];
    cap.effect_backdrops = vec![dropped_eb, kept_eb];
    cap.instances = vec![
        // 0..4: disjoint clipped layer with mask, backdrop blur, and effect.
        tagged_layer(
            [500.0, 500.0, 50.0, 50.0],
            [500.0, 500.0, 550.0, 550.0],
            LAYER_MASK_PARAM,
            dropped_mask.state_hash,
        ),
        kind_inst(KIND_BACKDROP_BLUR, [510.0, 510.0, 10.0, 10.0], 1.0),
        kind_inst(KIND_EFFECT, [510.0, 510.0, 10.0, 10.0], 2.0),
        Instance::end_layer(),
        // 4..7: kept mask layer.
        tagged_layer([20.0, 20.0, 60.0, 60.0], NO_CLIP, LAYER_MASK_PARAM, kept_mask.state_hash),
        rect_inst([25.0, 25.0, 10.0, 10.0], 3.0),
        Instance::end_layer(),
        // 7..10: kept element-shader layer (keeps even off-tile child).
        tagged_layer([10.0, 10.0, 40.0, 40.0], NO_CLIP, LAYER_SHADER_PARAM, kept_shader.state_hash),
        rect_inst([800.0, 800.0, 10.0, 10.0], 4.0),
        Instance::end_layer(),
        // 10..15: kept scroll-fade-blur layer.
        tagged_layer(
            [0.0, 0.0, 200.0, 200.0],
            NO_CLIP,
            LAYER_SCROLL_FADE_BLUR_PARAM,
            sfb.state_hash,
        ),
        rect_inst([800.0, 800.0, 10.0, 10.0], 5.0), // 11 dropped
        rect_inst([30.0, 30.0, 10.0, 10.0], 6.0),   // 12 kept
        rect_inst([850.0, 850.0, 10.0, 10.0], 7.0), // 13 dropped
        Instance::end_layer(),
        // 15, 16: top-level backdrop blur and effect.
        kind_inst(KIND_BACKDROP_BLUR, [12.0, 14.0, 20.0, 20.0], 8.0),
        kind_inst(KIND_EFFECT, [12.0, 14.0, 20.0, 20.0], 9.0),
    ];

    // Unshifted origin tile `(0, 0, 100, 100)`: remaps indices and refreshes SFB hash for ranges.
    let unshifted = cap.shifted_tile(0, 0, 100, 100);
    assert_layers_balanced(&unshifted.instances);
    // Kept old indices: [4, 5, 6, 7, 8, 9, 10, 12, 14, 15, 16].
    assert_eq!(unshifted.instances.len(), 11);
    assert_eq!(unshifted.layer_masks.len(), 1);
    assert_eq!(unshifted.layer_masks[0].layer_instance, 0);
    assert_eq!(unshifted.element_shaders.len(), 1);
    assert_eq!(unshifted.element_shaders[0].layer_instance, 3);
    assert_eq!(unshifted.layer_scroll_fade_blurs.len(), 1);
    let u_sfb = &unshifted.layer_scroll_fade_blurs[0];
    assert_eq!(u_sfb.layer_instance, 6);
    assert_eq!(
        u_sfb.exempt_ranges,
        vec![ScrollFadeExemptRange { start: 7, end: 8, edge_mask: 0x1 }]
    );
    assert_eq!(unshifted.instances[6].uv, pack_u64_f32(u_sfb.state_hash));
    assert_eq!(unshifted.backdrop_filters.len(), 1);
    assert_eq!(unshifted.backdrop_filters[0].instance, 9);
    assert_eq!(unshifted.effect_backdrops.len(), 1);
    assert_eq!(unshifted.effect_backdrops[0].at, 10);
    assert_eq!(unshifted.effect_backdrops[0].rect_px, Some([12.0, 14.0, 40.0, 44.0]));

    // Shifted tile `(10, 20, 100, 100)`: translates sidecars and refreshes packed `uv` hashes.
    let shifted = cap.shifted_tile(10, 20, 100, 100);
    assert_eq!(shifted.layer_masks[0].box_rect, [10.0, 0.0, 60.0, 60.0]);
    assert_eq!(
        shifted.instances[0].uv,
        pack_u64_f32(shifted.layer_masks[0].state_hash)
    );
    assert_eq!(shifted.element_shaders[0].element_rect, [0.0, -10.0, 40.0, 40.0]);
    assert_eq!(
        shifted.instances[3].uv,
        pack_u64_f32(shifted.element_shaders[0].state_hash)
    );
    assert_eq!(
        shifted.layer_scroll_fade_blurs[0].clip_rect,
        [-10.0, -20.0, 190.0, 180.0]
    );
    assert_eq!(
        shifted.instances[6].uv,
        pack_u64_f32(shifted.layer_scroll_fade_blurs[0].state_hash)
    );
    assert_eq!(shifted.effect_backdrops[0].rect_px, Some([2.0, -6.0, 30.0, 24.0]));
}

#[test]
fn fail_closed_instances_layers_and_large_coordinates() {
    let mut cap = empty_capture((1000, 1000));
    let mut rot_glyph = kind_inst(KIND_GLYPH, [800.0, 800.0, 16.0, 16.0], 2.0);
    rot_glyph.params[0] = FRAC_PI_4;
    let mut nan_clip = rect_inst([800.0, 800.0, 10.0, 10.0], 6.0);
    nan_clip.clip = [f32::NAN, 0.0, 10.0, 10.0];
    let unknown_kind = kind_inst(99.0, [800.0, 800.0, 10.0, 10.0], 7.0);
    let mut bad_blur_layer = plain_layer([0.0, 0.0, 10.0, 10.0], NO_CLIP);
    bad_blur_layer.params[2] = f32::NAN;
    let mut unknown_p3_layer = plain_layer([0.0, 0.0, 10.0, 10.0], NO_CLIP);
    unknown_p3_layer.params[3] = 42.0;

    let mut nan_ds = LayerDropShadowDraw::new(
        18,
        [0.0, 0.0, 10.0, 10.0],
        &[DropShadowEntry {
            offset_px: [2.0, 0.0],
            sigma_px: 0.0,
            color: [0.0, 0.0, 0.0, 1.0],
        }],
    )
    .expect("ds");
    nan_ds.reach_px[0] = f32::NAN;
    cap.layer_drop_shadows = vec![nan_ds.clone()];

    cap.instances = vec![
        rect_inst([800.0, 800.0, 10.0, 10.0], 1.0).with_spatial_id(3),
        rot_glyph,
        rect_inst([f32::NAN, 800.0, 10.0, 10.0], 3.0),
        rect_inst([f32::INFINITY, 800.0, 10.0, 10.0], 4.0),
        rect_inst([800.0, 800.0, -5.0, 10.0], 5.0),
        nan_clip,
        unknown_kind,
        kind_inst(KIND_EFFECT, [800.0, 800.0, 10.0, 10.0], 8.0),
        kind_inst(KIND_BACKDROP_BLUR, [800.0, 800.0, 10.0, 10.0], 9.0),
        // Spatial-tagged layer with disjoint clip still fails closed.
        plain_layer([0.0, 0.0, 10.0, 10.0], [800.0, 800.0, 900.0, 900.0]).with_spatial_id(2),
        rect_inst([810.0, 810.0, 10.0, 10.0], 10.0),
        Instance::end_layer(),
        // Non-finite blur & unknown `params[3]` layers fail closed.
        bad_blur_layer,
        rect_inst([810.0, 810.0, 10.0, 10.0], 11.0),
        Instance::end_layer(),
        unknown_p3_layer,
        rect_inst([810.0, 810.0, 10.0, 10.0], 12.0),
        Instance::end_layer(),
        // 18: NaN `reach_px` drop-shadow layer fails closed.
        tagged_layer([0.0, 0.0, 10.0, 10.0], NO_CLIP, LAYER_DROP_SHADOW_PARAM, nan_ds.state_hash),
        rect_inst([810.0, 810.0, 10.0, 10.0], 13.0),
        Instance::end_layer(),
        // Transformed layers overlapping tile keep all children; disjoint clipped turned drops.
        plain_layer([0.0, 0.0, 10.0, 10.0], NO_CLIP).turned(FRAC_PI_4, [50.0, 50.0]),
        rect_inst([810.0, 810.0, 10.0, 10.0], 14.0),
        Instance::end_layer(),
        plain_layer([0.0, 0.0, 10.0, 10.0], NO_CLIP).affine([1.0, 0.2, 0.0, 1.0, 0.0, 0.0]),
        rect_inst([810.0, 810.0, 10.0, 10.0], 15.0),
        Instance::end_layer(),
        plain_layer([0.0, 0.0, 10.0, 10.0], NO_CLIP)
            .perspective([1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]),
        rect_inst([810.0, 810.0, 10.0, 10.0], 16.0),
        Instance::end_layer(),
        plain_layer([0.0, 0.0, 10.0, 10.0], [800.0, 800.0, 900.0, 900.0])
            .turned(FRAC_PI_4, [850.0, 850.0]),
        rect_inst([810.0, 810.0, 10.0, 10.0], 99.0),
        Instance::end_layer(),
        // Empty element-shader layer is never elided when its clip overlaps the tile.
        tagged_layer([0.0, 0.0, 10.0, 10.0], NO_CLIP, LAYER_SHADER_PARAM, 0),
        Instance::end_layer(),
    ];

    let out = cap.shifted_tile(0, 0, 100, 100);
    assert_layers_balanced(&out.instances);
    assert_eq!(
        tags_of(&out.instances),
        (1..=16).map(|v| v as f32).collect::<Vec<_>>()
    );
    // All 35 instances except the 3-instance disjoint clipped turned layer survive.
    assert_eq!(out.instances.len(), 32);

    // Coordinates past `2^24` or overflowing `u32` fail closed to an unculled shift.
    let mut far = empty_capture((100, 100));
    far.instances = vec![rect_inst([0.0, 0.0, 10.0, 10.0], 1.0)];
    assert_eq!(far.shifted_tile((1 << 24) + 1, 0, 10, 10).instances.len(), 1);
    assert_eq!(far.shifted_tile(u32::MAX, 0, 10, 10).instances.len(), 1);
    assert_eq!(far.shifted_tile(0, u32::MAX, 10, 10).instances.len(), 1);
}

#[test]
fn tiled_capture_matches_unculled_and_avoids_over_allocation() {
    let tiles = 32u32;
    let tile_h = 4096u32;
    let per_tile = 64u32;
    let mut cap = empty_capture((4096, tiles * tile_h));
    for t in 0..tiles {
        for k in 0..per_tile {
            let y = (t * tile_h + k * 60 + 10) as f32;
            cap.instances.push(rect_inst([16.0, y, 200.0, 32.0], (t * per_tile + k) as f32));
        }
    }
    let target_tile = 17u32;
    let out = cap.shifted_tile(0, target_tile * tile_h, 4096, tile_h);
    assert_eq!(out.instances.len(), per_tile as usize);
    assert!(
        out.instances.capacity() < cap.instances.len(),
        "capacity {} must stay below full capture len {}",
        out.instances.capacity(),
        cap.instances.len()
    );
    let reference = shifted_ref(&cap, 0, target_tile * tile_h);
    let start = (target_tile * per_tile) as usize;
    for k in 0..per_tile as usize {
        assert_eq!(bytes_of(&out.instances[k]), bytes_of(&reference[start + k]));
    }
}

#[test]
fn visible_gaussian_blur_and_blurred_drop_shadow_retain_distant_children() {
    let mut cap = empty_capture((400, 200));
    let blur = LayerSpec { blur: 15.0, ..LayerSpec::default() };
    let ds_vis = LayerDropShadowDraw::new(
        7,
        [0.0, 0.0, 40.0, 40.0],
        &[DropShadowEntry { offset_px: [2.0, 2.0], sigma_px: 15.0, color: [0.0, 0.0, 0.0, 1.0] }],
    )
    .expect("visible blurred drop shadow");
    let ds_off = LayerDropShadowDraw::new(
        11,
        [250.0, 0.0, 40.0, 40.0],
        &[DropShadowEntry { offset_px: [2.0, 2.0], sigma_px: 15.0, color: [0.0, 0.0, 0.0, 1.0] }],
    )
    .expect("disjoint blurred drop shadow");
    cap.layer_drop_shadows = vec![ds_vis.clone(), ds_off.clone()];
    cap.instances = vec![
        // 0..4: 100-px tile, Gaussian blur sigma=15, visible rect + distant overflow at x=200.
        Instance::begin_layer([0.0, 0.0, 40.0, 40.0], NO_CLIP, blur),
        rect_inst([10.0, 10.0, 20.0, 20.0], 1.0),
        rect_inst([200.0, 10.0, 20.0, 20.0], 2.0),
        Instance::end_layer(),
        // 4..7: disjoint clipped Gaussian blur scope is still skipped.
        Instance::begin_layer([250.0, 0.0, 40.0, 40.0], [250.0, 0.0, 300.0, 40.0], blur),
        rect_inst([260.0, 10.0, 10.0, 10.0], 99.0),
        Instance::end_layer(),
        // 7..11: visible blurred drop shadow retains distant overflow child.
        tagged_layer([0.0, 0.0, 40.0, 40.0], NO_CLIP, LAYER_DROP_SHADOW_PARAM, ds_vis.state_hash),
        rect_inst([10.0, 10.0, 20.0, 20.0], 3.0),
        rect_inst([200.0, 10.0, 20.0, 20.0], 4.0),
        Instance::end_layer(),
        // 11..14: disjoint clipped blurred drop shadow is still skipped.
        tagged_layer(
            [250.0, 0.0, 40.0, 40.0],
            [250.0, 0.0, 300.0, 40.0],
            LAYER_DROP_SHADOW_PARAM,
            ds_off.state_hash,
        ),
        rect_inst([260.0, 10.0, 10.0, 10.0], 98.0),
        Instance::end_layer(),
    ];
    let out = cap.shifted_tile(0, 0, 100, 100);
    assert_layers_balanced(&out.instances);
    assert_eq!(tags_of(&out.instances), vec![1.0, 2.0, 3.0, 4.0]);
    assert_eq!(out.layer_drop_shadows.len(), 1);
    assert_eq!(out.layer_drop_shadows[0].layer_instance, 4);
}

#[test]
fn non_normal_blend_child_preserved_for_parent_isolation() {
    let mut cap = empty_capture((400, 200));
    let blur = LayerSpec { blur: 10.0, ..LayerSpec::default() };
    cap.instances = vec![
        // Nested non-normal blend children stay intact (empty, off-tile, disjoint, blurred).
        plain_layer([0.0, 0.0, 100.0, 100.0], NO_CLIP),
        plain_layer([10.0, 10.0, 20.0, 20.0], NO_CLIP).with_blend_mode(BlendMode::Multiply),
        Instance::end_layer(),
        plain_layer([10.0, 10.0, 20.0, 20.0], NO_CLIP).with_blend_mode(BlendMode::Multiply),
        rect_inst([300.0, 10.0, 10.0, 10.0], 1.0),
        Instance::end_layer(),
        plain_layer([300.0, 0.0, 40.0, 40.0], [300.0, 0.0, 340.0, 40.0])
            .with_blend_mode(BlendMode::Multiply),
        rect_inst([310.0, 10.0, 10.0, 10.0], 2.0),
        Instance::end_layer(),
        Instance::begin_layer([105.0, 0.0, 40.0, 40.0], [105.0, 0.0, 150.0, 40.0], blur)
            .with_blend_mode(BlendMode::Multiply),
        rect_inst([110.0, 10.0, 10.0, 10.0], 3.0),
        Instance::end_layer(),
        kind_inst(KIND_BACKDROP_BLUR, [0.0, 0.0, 50.0, 50.0], 4.0),
        Instance::end_layer(),
        // Rotated Multiply child clipped to x=60..90 inside parent clipped to x=0..50 stays intact.
        plain_layer([0.0, 0.0, 50.0, 100.0], [0.0, 0.0, 50.0, 100.0]),
        plain_layer([60.0, 10.0, 30.0, 30.0], [60.0, 10.0, 90.0, 40.0])
            .turned(FRAC_PI_4, [75.0, 25.0])
            .with_blend_mode(BlendMode::Multiply),
        rect_inst([65.0, 15.0, 10.0, 10.0], 5.0),
        Instance::end_layer(),
        kind_inst(KIND_BACKDROP_BLUR, [5.0, 5.0, 20.0, 20.0], 6.0),
        Instance::end_layer(),
        // Top-level disjoint Multiply has no parent to isolate and is still skipped.
        plain_layer([300.0, 0.0, 40.0, 40.0], [300.0, 0.0, 340.0, 40.0])
            .with_blend_mode(BlendMode::Multiply),
        rect_inst([310.0, 10.0, 10.0, 10.0], 99.0),
        Instance::end_layer(),
    ];
    let out = cap.shifted_tile(0, 0, 100, 100);
    assert_layers_balanced(&out.instances);
    assert_eq!(tags_of(&out.instances), vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);
    // 23 input instances minus the 3-instance top-level disjoint Multiply = 20.
    assert_eq!(out.instances.len(), 20);
    assert_eq!(out.instances[1].layer_blend_mode(), BlendMode::Multiply);
    assert_eq!(out.instances[2].kind(), Some(Kind::LayerEnd));
    assert_eq!(out.instances[15].layer_blend_mode(), BlendMode::Multiply);
    assert!(out.instances[15].layer_transform().is_some());
}

#[test]
fn missing_mask_sidecar_and_unclosed_disjoint_scope_fail_closed() {
    let mut cap = empty_capture((400, 200));
    cap.instances = vec![
        tagged_layer([0.0, 0.0, 20.0, 20.0], NO_CLIP, LAYER_MASK_PARAM, 0),
        rect_inst([300.0, 10.0, 10.0, 10.0], 1.0),
        Instance::end_layer(),
        // Empty missing-mask layer is also never elided.
        tagged_layer([0.0, 0.0, 20.0, 20.0], NO_CLIP, LAYER_MASK_PARAM, 0),
        Instance::end_layer(),
    ];
    let out = cap.shifted_tile(0, 0, 100, 100);
    assert_layers_balanced(&out.instances);
    assert_eq!(tags_of(&out.instances), vec![1.0]);
    assert_eq!(out.instances.len(), 5);

    // Unclosed disjoint scope falls back to the unculled shifted clone.
    let mut unclosed = empty_capture((400, 200));
    unclosed.instances = vec![
        rect_inst([300.0, 10.0, 10.0, 10.0], 1.0),
        plain_layer([250.0, 0.0, 20.0, 20.0], [250.0, 0.0, 280.0, 20.0]),
        rect_inst([10.0, 10.0, 10.0, 10.0], 2.0),
    ];
    let fb = unclosed.shifted_tile(10, 20, 100, 100);
    assert_eq!(fb.instances.len(), 3);
    assert_eq!(fb.instances[0].rect[0], 290.0);
    assert_eq!(fb.instances[2].rect[0], 0.0);
    assert_eq!(fb.instances[2].rect[1], -10.0);
}
