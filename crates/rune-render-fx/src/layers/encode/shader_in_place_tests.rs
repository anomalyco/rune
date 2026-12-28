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
