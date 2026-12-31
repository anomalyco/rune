//! Unit tests for the fail-closed full-window standalone `El::shader` in-place gates.

#![forbid(unsafe_code)]

use super::*;
use crate::layers::cutout::InlineCutout;
use rune_paint::dither::LayerDither;

const VIEWPORT: (u32, u32) = (1920, 1080);
const FULL_RECT: [f32; 4] = [0.0, 0.0, 1920.0, 1080.0];

fn base_layer() -> Layer {
    Layer {
        begin: 0,
        end: 2,
        parent: None,
        edges: FULL_RECT,
        vis: FULL_RECT,
        clip: NO_CLIP,
        limit: NO_CLIP,
        fade: [0; 4],
        opacity: 1.0,
        blend: Blend::SourceOver,
        blend_mode: BlendMode::Normal,
        isolated: false,
        filter: crate::LayerFilter::Linear,
        mips: false,
        blur: 0.0,
        blur_atlas: false,
        shader: Some(0),
        mask: None,
        motion_blur: None,
        motion_blur_reach: [0.0; 2],
        scroll_fade_blur: None,
        drop_shadow: None,
        drop_shadow_reach: [0.0; 4],
        render_effect: None,
        render_effect_reach: [0.0; 4],
        fade_stops: None,
        support: 0.0,
        cache: None,
        cached_hit: false,
        planned: Planned::Inline,
        turn: None,
        free: false,
        hw_bilinear: false,
        frame: [0.0; 4],
        hole: [0.0; 4],
        inline_cutout: InlineCutout::None,
        dither: LayerDither::None,
    }
}

fn full_disp() -> Disposition {
    Disposition::Render { rect: FULL_RECT, cache: None }
}

#[test]
fn standalone_source_scan_accepts_pure_and_aux_texture_shaders() {
    let pure = r#"
@fragment
fn fs_main(in: RuneShaderIn) -> @location(0) vec4<f32> {
    let pos = in.uv * u_rune.size;
    let t = rune_tex0_srgb(in.uv);
    return rune_from_srgb(vec4<f32>(fract(pos.x), t.g, rune_param(0u), 1.0));
}
"#;
    assert!(shader_source_stands_alone(pure));
    assert!(shader_source_stands_alone("fn fs_main(in: RuneShaderIn) -> @location(0) vec4<f32> { let x = s.position; return vec4<f32>(x); }"));
}

#[test]
fn standalone_source_scan_rejects_under_reads_builtins_and_bindings() {
    for bad in [
        "textureLoad(t_src, vec2<i32>(0), 0)",
        "// t_src mentioned in a comment",
        "rune_sample(in.uv)",
        "rune_sample_srgb(in.uv)",
        "rune_src_uv(in.uv)",
        "let p = in.pos.xy;",
        "let p = in . pos;",
        "let p = in./* comment */pos;",
        "fn fs_main(@builtin(position) p: vec4<f32>) -> @location(0) vec4<f32>",
        "fn fs_main(@ builtin(front_facing) f: bool) -> @location(0) vec4<f32>",
        "@group(0) @binding(0) var x: texture_2d<f32>;",
        "@ group(0) var x: sampler;",
        "@/*c*/binding(1) var x: sampler;",
    ] {
        assert!(!shader_source_stands_alone(bad), "expected rejection for: {bad}");
    }
}

#[test]
fn layer_eligible_accepts_full_window_plain_shader_and_exact_clip() {
    let mut l = base_layer();
    assert!(layer_eligible(&l, full_disp(), false, VIEWPORT, true));
    l.clip = FULL_RECT;
    assert!(layer_eligible(&l, full_disp(), false, VIEWPORT, true));
    l.clip = [-10.0, -5.0, 2000.0, 1200.0];
    assert!(layer_eligible(&l, full_disp(), false, VIEWPORT, true));
    // SDR 8-bit layers ignore `l.dither` when `blur == 0.0`.
    l.dither = LayerDither::Full;
    assert!(layer_eligible(&l, full_disp(), false, VIEWPORT, true));
    // Float layers only qualify when `l.dither == None`.
    assert!(!layer_eligible(&l, full_disp(), false, VIEWPORT, false));
    l.dither = LayerDither::None;
    assert!(layer_eligible(&l, full_disp(), false, VIEWPORT, false));
}

#[test]
fn layer_eligible_fails_closed_on_every_incompatible_gate() {
    let ok = base_layer();
    assert!(!layer_eligible(&ok, full_disp(), true, VIEWPORT, true), "child layer");
    assert!(!layer_eligible(&ok, full_disp(), false, (0, 1080), true), "zero width");
    assert!(!layer_eligible(&ok, full_disp(), false, (1920, 0), true), "zero height");
    assert!(
        !layer_eligible(&ok, Disposition::Render { rect: [0.0, 0.0, 1919.0, 1080.0], cache: None }, false, VIEWPORT, true),
        "partial rect"
    );
    assert!(
        !layer_eligible(&ok, Disposition::Render { rect: [1.0, 0.0, 1920.0, 1080.0], cache: None }, false, VIEWPORT, true),
        "offset rect"
    );
    assert!(
        !layer_eligible(&ok, Disposition::Render { rect: FULL_RECT, cache: Some((1, 2)) }, false, VIEWPORT, true),
        "cached disposition"
    );
    assert!(
        !layer_eligible(&ok, Disposition::Cached { rect: FULL_RECT, cache: Some((1, 2)) }, false, VIEWPORT, true),
        "reused cache disposition"
    );
    assert!(!layer_eligible(&ok, Disposition::Inline, false, VIEWPORT, true), "inline disposition");

    let mutations: [(&str, fn(&mut Layer)); 28] = [
        ("hidden", |l| l.planned = Planned::Hidden),
        ("covered", |l| l.planned = Planned::Covered),
        ("parent", |l| l.parent = Some(0)),
        ("no shader", |l| l.shader = None),
        ("opacity", |l| l.opacity = 0.99),
        ("blend", |l| l.blend = Blend::PlusLighter),
        ("blend_mode", |l| l.blend_mode = BlendMode::Multiply),
        ("isolated", |l| l.isolated = true),
        ("filter", |l| l.filter = crate::LayerFilter::Nearest),
        ("mips", |l| l.mips = true),
        ("fade", |l| l.fade = [1, 0, 0, 0]),
        ("rounded clip", |l| l.fade = [0, 0, 0, 8]),
        ("fade_stops", |l| l.fade_stops = Some([0.2, 0.8])),
        ("inset clip", |l| l.clip = [0.25, 0.0, 1920.0, 1080.0]),
        ("nan clip", |l| l.clip = [f32::NAN, 0.0, 1920.0, 1080.0]),
        ("hole", |l| l.hole = [100.0, 100.0, 10.0, 20.0]),
        ("blur", |l| l.blur = 1.0),
        ("blur_atlas", |l| l.blur_atlas = true),
        ("turn", |l| l.turn = Some(LayerTransform::Rotate { angle: 0.1, pivot: [0.0, 0.0] })),
        ("free", |l| l.free = true),
        ("hw_bilinear", |l| l.hw_bilinear = true),
        ("mask", |l| l.mask = Some(0)),
        ("motion_blur", |l| l.motion_blur = Some(0)),
        ("scroll_fade_blur", |l| l.scroll_fade_blur = Some(0)),
        ("drop_shadow", |l| l.drop_shadow = Some(0)),
        ("render_effect", |l| l.render_effect = Some(0)),
        ("cache", |l| l.cache = Some((1, 2))),
        ("cached_hit", |l| l.cached_hit = true),
    ];
    for (name, mutate) in mutations {
        let mut l = base_layer();
        mutate(&mut l);
        assert!(!layer_eligible(&l, full_disp(), false, VIEWPORT, true), "must reject {name}");
    }
}

fn solid_rect(rect: [f32; 4]) -> Instance {
    Instance {
        rect,
        fill: [0.2, 0.3, 0.4, 1.0],
        params: [0.0, Kind::Rect.as_f32(), 0.0, 0.0],
        clip: NO_CLIP,
        ..bytemuck::Zeroable::zeroed()
    }
}

fn shader_scope(vp: (u32, u32)) -> Vec<Instance> {
    let mut begin = Instance::begin_layer(
        [0.0, 0.0, vp.0 as f32, vp.1 as f32],
        NO_CLIP,
        LayerSpec::default(),
    );
    begin.params[3] = LAYER_SHADER_PARAM;
    vec![begin, Instance::end_layer()]
}

fn kind_marker(kind: Kind) -> Instance {
    Instance {
        params: [0.0, kind.as_f32(), 0.0, 0.0],
        clip: NO_CLIP,
        ..bytemuck::Zeroable::zeroed()
    }
}

#[test]
fn visible_rows_trims_top_bottom_stacked_and_full_covers() {
    let vp = (100, 200);

    // Top + bottom covers leave the middle band and track the last contributing instance.
    let mut insts = shader_scope(vp);
    insts.push(solid_rect([0.0, 0.0, 100.0, 40.0])); // idx 2 -> end 3
    insts.push(solid_rect([0.0, 150.0, 100.0, 50.0])); // idx 3 -> end 4
    insts.push(solid_rect([0.0, 80.0, 100.0, 20.0])); // idx 4 (isolated middle, ignored)
    assert_eq!(compute_visible_rows(&insts, 0, 1, vp, &[], None), Some(([40, 150], 4)));

    // Out-of-order adjacent strips chain from the top edge.
    let mut chained = shader_scope(vp);
    chained.push(solid_rect([0.0, 30.0, 100.0, 50.0])); // idx 2
    chained.push(solid_rect([-10.0, -5.0, 120.0, 35.0])); // idx 3 (covers [0, 30))
    assert_eq!(compute_visible_rows(&chained, 0, 1, vp, &[], None), Some(([80, 200], 4)));

    // Full cover collapses to [0, 0].
    let mut full = shader_scope(vp);
    full.push(solid_rect([0.0, 0.0, 100.0, 120.0]));
    full.push(solid_rect([0.0, 120.0, 100.0, 80.0]));
    assert_eq!(compute_visible_rows(&full, 0, 1, vp, &[], None), Some(([0, 0], 4)));

    // Middle-only cover cannot shrink a single scissor band.
    let mut mid = shader_scope(vp);
    mid.push(solid_rect([0.0, 20.0, 100.0, 160.0]));
    assert_eq!(compute_visible_rows(&mid, 0, 1, vp, &[], None), None);

    // Axis-aligned integer clip trims the covered vertical range.
    let mut clipped = shader_scope(vp);
    let mut r = solid_rect([0.0, 0.0, 100.0, 200.0]);
    r.clip = [0.0, 0.0, 100.0, 60.0];
    clipped.push(r);
    assert_eq!(compute_visible_rows(&clipped, 0, 1, vp, &[], None), Some(([60, 200], 3)));
}

#[test]
fn visible_rows_rejects_non_opaque_rounded_clipped_and_nested_rects() {
    let vp = (100, 200);
    let mutations: [(&str, fn(&mut Instance)); 13] = [
        ("translucent", |r| r.fill[3] = 0.99),
        ("over-opaque", |r| r.fill[3] = 1.5),
        ("rounded", |r| r.radii[0] = 4.0),
        ("bordered width", |r| r.params[0] = 1.0),
        ("bordered color", |r| r.border = [1.0, 0.0, 0.0, 1.0]),
        ("feathered", |r| r.params[2] = 1.0),
        ("slanted uv", |r| r.uv = [0.0, 0.0, 0.0, -1.0]),
        ("fractional rect", |r| r.rect[3] = 40.5),
        ("fractional clip", |r| r.clip = [0.0, 0.0, 100.0, 40.5]),
        ("soft fade", |r| r.fade[0] = 1),
        ("rounded clip", |r| r.fade[3] = 8),
        ("narrow rect", |r| r.rect[2] = 99.0),
        ("narrow clip", |r| r.clip = [1.0, 0.0, 100.0, 200.0]),
    ];
    for (name, mutate) in mutations {
        let mut insts = shader_scope(vp);
        let mut r = solid_rect([0.0, 0.0, 100.0, 200.0]);
        mutate(&mut r);
        insts.push(r);
        assert_eq!(compute_visible_rows(&insts, 0, 1, vp, &[], None), None, "must reject {name}");
    }

    // Rect inside a nested layer must never occlude (layer may have opacity/transform/mask/etc.),
    // while a normal-blend layer does not block a later top-level opaque rect.
    let mut nested = shader_scope(vp);
    nested.push(Instance::begin_layer([0.0, 0.0, 100.0, 200.0], NO_CLIP, LayerSpec::default()));
    nested.push(solid_rect([0.0, 0.0, 100.0, 100.0]));
    nested.push(Instance::end_layer());
    assert_eq!(compute_visible_rows(&nested, 0, 1, vp, &[], None), None);
    nested.push(solid_rect([0.0, 160.0, 100.0, 40.0])); // idx 5 -> end 6
    assert_eq!(compute_visible_rows(&nested, 0, 1, vp, &[], None), Some(([0, 160], 6)));
}

#[test]
fn visible_rows_stops_at_backdrop_reads_and_non_normal_layers() {
    let vp = (100, 200);
    let unknown = Instance {
        params: [0.0, 99.0, 0.0, 0.0],
        clip: NO_CLIP,
        ..bytemuck::Zeroable::zeroed()
    };
    let multiply = Instance::begin_layer([0.0, 0.0, 100.0, 200.0], NO_CLIP, LayerSpec::default())
        .with_blend_mode(BlendMode::Multiply);
    let additive = Instance::begin_layer(
        [0.0, 0.0, 100.0, 200.0],
        NO_CLIP,
        LayerSpec { blend: Blend::PlusLighter, ..Default::default() },
    );
    for (name, barrier) in [
        ("backdrop blur", kind_marker(Kind::BackdropBlur)),
        ("effect", kind_marker(Kind::Effect)),
        ("unknown kind", unknown),
        ("multiply layer", multiply),
        ("additive layer", additive),
    ] {
        let mut insts = shader_scope(vp);
        insts.push(solid_rect([0.0, 0.0, 100.0, 25.0])); // idx 2: before barrier, kept
        insts.push(barrier); // idx 3: stops scan
        insts.push(solid_rect([0.0, 100.0, 100.0, 100.0])); // idx 4: after barrier, ignored
        assert_eq!(
            compute_visible_rows(&insts, 0, 1, vp, &[], None),
            Some(([25, 200], 3)),
            "barrier {name} must stop scanning"
        );
    }

    // Explicit `stop_before` effect-hook index also stops scanning.
    let mut insts = shader_scope(vp);
    insts.push(solid_rect([0.0, 0.0, 100.0, 25.0]));
    insts.push(solid_rect([0.0, 100.0, 100.0, 100.0]));
    assert_eq!(compute_visible_rows(&insts, 0, 1, vp, &[], Some(3)), Some(([25, 200], 3)));
    assert_eq!(compute_visible_rows(&insts, 0, 1, vp, &[], Some(2)), None);
}

#[test]
fn visible_rows_validates_spatial_nodes_strictly() {
    use rune_paint::{SpatialNode, pack_kind_spatial};
    let vp = (100, 200);
    let mut insts = shader_scope(vp);
    let mut r = solid_rect([0.0, 20.0, 100.0, 100.0]);
    r.params[1] = pack_kind_spatial(Kind::Rect, 1);
    insts.push(r);

    // Integer scroll offset (-20) shifts [20, 120) to [0, 100), clipped to [0, 60).
    let ok = SpatialNode {
        offset: [0.0, -20.0],
        clip: [0.0, 0.0, 100.0, 60.0],
        ..SpatialNode::IDENTITY
    };
    assert_eq!(
        compute_visible_rows(&insts, 0, 1, vp, &[SpatialNode::IDENTITY, ok], None),
        Some(([60, 200], 3))
    );
    // Missing / out-of-bounds spatial slot fails closed.
    assert_eq!(compute_visible_rows(&insts, 0, 1, vp, &[SpatialNode::IDENTITY], None), None);

    let bad_nodes = [
        SpatialNode { opacity: 0.9, ..ok },
        SpatialNode { fade: [1, 0, 0, 0], ..ok },
        SpatialNode { fade: [0, 0, 0, 4], ..ok },
        SpatialNode { meta: 0x0100, ..ok }, // ancestor fade_parent
        SpatialNode { meta: 1 << 20, ..ok }, // reserved bit
        SpatialNode { offset: [0.0, -20.5], ..ok },
        SpatialNode { clip: [0.0, 0.0, 100.0, 60.5], ..ok },
        SpatialNode { clip: [0.0, 0.0, 99.0, 60.0], ..ok },
        SpatialNode { offset: [0.0, -2_000_000.0], ..ok },
    ];
    for (i, bad) in bad_nodes.into_iter().enumerate() {
        assert_eq!(
            compute_visible_rows(&insts, 0, 1, vp, &[SpatialNode::IDENTITY, bad], None),
            None,
            "bad spatial node {i} must fail closed"
        );
    }
}

#[test]
fn scissor_for_rows_intersects_outer_and_bound() {
    let size = [100, 200];
    assert_eq!(scissor_for_rows([40, 150], size, None, None), Some([0, 40, 100, 110]));
    assert_eq!(
        scissor_for_rows([40, 150], size, Some([10, 20, 50, 100]), None),
        Some([10, 40, 50, 80])
    );
    // Disjoint from outer scissor or borrowed bound skips the draw.
    assert_eq!(scissor_for_rows([40, 150], size, Some([0, 0, 100, 40]), None), None);
    assert_eq!(scissor_for_rows([40, 150], size, None, Some([0, 150, 100, 50])), None);
    assert_eq!(scissor_for_rows([0, 0], size, None, None), None);
}

#[test]
fn layer_reads_no_input_accepts_only_empty_standalone_shaders() {
    let pure = "@fragment fn fs_main(in: RuneShaderIn) -> @location(0) vec4<f32> { return vec4<f32>(in.uv, 0.0, 1.0); }";
    let mut l = base_layer();
    l.begin = 4;
    l.end = 5;
    assert!(layer_reads_no_input(&l, false, pure));

    // Compositing attributes still apply to the full-size destination target, so they stay eligible.
    l.parent = Some(0);
    l.opacity = 0.5;
    l.blur = 2.0;
    l.blend_mode = BlendMode::Multiply;
    l.turn = Some(LayerTransform::Rotate { angle: 0.25, pivot: [0.0, 0.0] });
    assert!(layer_reads_no_input(&l, false, pure));

    // Any instance, effect/surface, missing shader, or input-observing source fails closed.
    assert!(!layer_reads_no_input(&l, true, pure), "effect or surface");
    l.end = 6;
    assert!(!layer_reads_no_input(&l, false, pure), "non-empty layer scope");
    l.end = 5;
    l.shader = None;
    assert!(!layer_reads_no_input(&l, false, pure), "missing shader");
    l.shader = Some(0);
    for bad in [
        "let d = textureDimensions(t_src);",
        "return rune_sample(in.uv);",
        "let u = rune_src_uv(in.uv);",
        "let p = in.pos.xy;",
        "@group(0) @binding(0) var alias: texture_2d<f32>;",
    ] {
        assert!(!layer_reads_no_input(&l, false, bad), "must reject: {bad}");
    }
}
