//! Unit tests for pairwise-disjoint `end_layer` inline clip/fade folding and fail-closed
//! boundaries (opacity < 1, LCD glyphs, overlapping bounds, `> 8` primitives, rounded clips,
//! rotated glyphs, non-finite fields, and non-leaf kinds).

#![forbid(unsafe_code)]

use bytemuck::Zeroable;

use super::*;

fn rect(x: f32, y: f32, w: f32, h: f32) -> Instance {
    Instance {
        rect: [x, y, w, h],
        fill: [0.8, 0.4, 0.2, 1.0],
        border: [0.1, 0.2, 0.3, 0.5],
        params: [1.0, KIND_RECT, 0.0, 1.0],
        clip: NO_CLIP,
        ..Zeroable::zeroed()
    }
}

fn glyph(x: f32, y: f32, w: f32, h: f32, rot: f32) -> Instance {
    Instance {
        rect: [x, y, w, h],
        fill: [0.9, 0.9, 0.9, 1.0],
        border: [4.0, 5.0, 6.0, 0.0], // grayscale Windfoil outline payload must stay untouched
        params: [rot, KIND_GLYPH, 0.0, 1.0],
        uv: [0.0, 0.0, w, h],
        clip: NO_CLIP,
        ..Zeroable::zeroed()
    }
}

fn image(x: f32, y: f32, w: f32, h: f32) -> Instance {
    Instance {
        rect: [x, y, w, h],
        fill: [0.0, 0.0, 0.0, 0.9],
        border: [x, y, w, h],
        params: [0.0, KIND_IMAGE, 1.0, 1.0],
        uv: [0.0, 0.0, w, h],
        clip: NO_CLIP,
        ..Zeroable::zeroed()
    }
}

fn shadow(x: f32, y: f32, w: f32, h: f32, sigma: f32) -> Instance {
    Instance {
        rect: [x, y, w, h],
        fill: [0.0, 0.0, 0.0, 0.4],
        params: [0.0, KIND_SHADOW, sigma, 0.0],
        clip: NO_CLIP,
        ..Zeroable::zeroed()
    }
}

fn triangle(x: f32, y: f32, w: f32, h: f32) -> Instance {
    Instance {
        rect: [x, y, w, h],
        radii: [x, y, x + w, y],
        fill: [0.2, 0.7, 0.3, 1.0],
        params: [7.0, KIND_TRIANGLE, 0.0, 0.0],
        uv: [x + w * 0.5, y + h, 0.0, 0.0],
        clip: NO_CLIP,
        ..Zeroable::zeroed()
    }
}

#[test]
fn disjoint_fade_layer_folds_up_to_8_mixed_leaves_and_aligns_marks() {
    let scope_clip = [0.0, 0.0, 400.0, 40.0];
    let mut scope =
        Instance::begin_layer([0.0, 0.0, 400.0, 40.0], scope_clip, LayerSpec::default());
    scope.fade = pack_fade([12.0, 0.0, 12.0, 0.0], scope_clip, scope_clip);
    assert_ne!(scope.fade, [0; 4]);
    assert_eq!(scope.fade[3], 0);

    // 8 strictly disjoint non-LCD leaves: rounded circle rect, grayscale glyph, image, shadow
    // (`sigma=2` -> `grow=7`), triangle, plus 3 disjoint bars.
    let mut circle = rect(10.0, 10.0, 16.0, 16.0);
    circle.radii = [8.0; 4];
    let leaves = [
        circle,
        glyph(34.0, 10.0, 12.0, 16.0, 0.0),
        image(54.0, 10.0, 16.0, 16.0),
        shadow(88.0, 10.0, 16.0, 16.0, 2.0), // quad [81..111], +1 apron -> [80..112]
        triangle(120.0, 10.0, 14.0, 14.0),
        rect(150.0, 10.0, 16.0, 16.0),
        rect(180.0, 10.0, 16.0, 16.0),
        rect(210.0, 10.0, 16.0, 16.0),
    ];

    let mut list = vec![rect(0.0, 0.0, 4.0, 4.0), scope];
    list.extend_from_slice(&leaves);
    let mut marks = vec![10, 20, 101, 102, 103, 104, 105, 106, 107, 108];

    end_layer(&mut list, &mut [], &mut marks, 1, 0);

    assert_eq!(list.len(), 1 + leaves.len());
    assert_eq!(marks, vec![10, 101, 102, 103, 104, 105, 106, 107, 108]);
    assert!(
        list.iter()
            .all(|i| !matches!(i.kind(), Some(Kind::Layer | Kind::LayerEnd)))
    );

    for (got, orig) in list[1..].iter().zip(&leaves) {
        let mut expected = *orig;
        expected.clip = scope_clip;
        expected.fade = scope.fade;
        assert_eq!(bytemuck::bytes_of(got), bytemuck::bytes_of(&expected));
    }
}

#[test]
fn hard_clip_layer_intersects_child_clips_cleanly_and_rejects_faded_clipped_child() {
    let scope_clip = [10.0, 0.0, 200.0, 40.0];
    let scope = Instance::begin_layer([0.0, 0.0, 220.0, 40.0], scope_clip, LayerSpec::default());
    let mut a = rect(12.0, 8.0, 20.0, 16.0);
    a.clip = [0.0, 4.0, 120.0, 36.0];
    let mut b = rect(60.0, 8.0, 20.0, 16.0);
    b.clip = NO_CLIP;

    let mut list = vec![scope, a, b];
    let mut marks = vec![1, 2, 3];
    end_layer(&mut list, &mut [], &mut marks, 0, 0);
    assert_eq!(list.len(), 2);
    assert_eq!(marks, vec![2, 3]);
    assert_eq!(list[0].clip, [10.0, 4.0, 120.0, 36.0]);
    assert_eq!(list[1].clip, scope_clip);
    assert_eq!(list[0].fade, [0; 4]);
    assert_eq!(list[1].fade, [0; 4]);

    // When `scope.fade != [0; 4]`, a child carrying `c.clip != NO_CLIP` must NOT fold.
    let mut faded_scope = scope;
    faded_scope.fade = pack_fade([8.0, 0.0, 8.0, 0.0], scope_clip, scope_clip);
    let mut list_faded = vec![faded_scope, a, b];
    let mut marks_faded = vec![1, 2, 3];
    end_layer(&mut list_faded, &mut [], &mut marks_faded, 0, 0);
    assert_eq!(list_faded.len(), 4);
    assert_eq!(marks_faded, vec![1, 2, 3, 1]);

    // Fractional hard clips within < 1 px of each other must fail closed (avoid AA ramp mismatch).
    let mut frac_a = a;
    frac_a.clip = [10.3, 0.0, 120.0, 36.0];
    let mut frac_scope = scope;
    frac_scope.clip = [10.6, 0.0, 200.0, 40.0];
    let mut list_frac = vec![frac_scope, frac_a, b];
    end_layer(&mut list_frac, &mut [], &mut Vec::new(), 0, 0);
    assert_eq!(list_frac.len(), 4);
}

#[test]
fn disjoint_fold_fails_closed_on_translucent_lcd_overlap_count_rounded_rot_and_non_leaf() {
    let base_scope = Instance::begin_layer(
        [0.0, 0.0, 400.0, 80.0],
        [0.0, 0.0, 400.0, 80.0],
        LayerSpec::default(),
    );

    let assert_stays_open = |label: &str, scope: Instance, children: &[Instance]| {
        let mut list = Vec::with_capacity(children.len() + 2);
        list.push(scope);
        list.extend_from_slice(children);
        let mut marks: Vec<u32> = (1..=(children.len() + 1) as u32).collect();
        end_layer(&mut list, &mut [], &mut marks, 0, 0);
        assert_eq!(
            list.len(),
            children.len() + 2,
            "{label}: must stay isolated"
        );
        assert_eq!(list[0].kind(), Some(Kind::Layer), "{label}");
        assert_eq!(
            list.last().and_then(Instance::kind),
            Some(Kind::LayerEnd),
            "{label}"
        );
        assert_eq!(marks.len(), list.len(), "{label}: marks alignment");
    };

    // 1. Translucent scope (`scope.fill[3] < 1.0`) folds pairwise-disjoint non-LCD leaves inline
    //    via `scale_opacity`, while overlapping translucent leaves stay isolated.
    let mut faded = base_scope;
    faded.fill[3] = 0.65;
    {
        let r0 = rect(10.0, 10.0, 16.0, 16.0);
        let r1 = rect(60.0, 10.0, 16.0, 16.0);
        let mut list = vec![faded, r0, r1];
        let mut marks = vec![10, 20, 30];
        end_layer(&mut list, &mut [], &mut marks, 0, 0);
        assert_eq!(list.len(), 2, "disjoint translucent scope must fold inline");
        assert_eq!(marks, vec![20, 30]);
        let mut want0 = r0;
        want0.clip = faded.clip;
        want0.scale_opacity(0.65);
        assert_eq!(bytemuck::bytes_of(&list[0]), bytemuck::bytes_of(&want0));
    }
    assert_stays_open(
        "translucent_overlapping",
        faded,
        &[rect(10.0, 10.0, 20.0, 16.0), rect(20.0, 10.0, 20.0, 16.0)],
    );

    // 2. Atlas LCD glyph (`radii[0] > 0.5`) and Windfoil outline LCD glyph stay isolated.
    let mut atlas_lcd = glyph(10.0, 10.0, 12.0, 16.0, 0.0);
    atlas_lcd.radii[0] = 1.0;
    assert_stays_open(
        "atlas_lcd_glyph",
        base_scope,
        &[atlas_lcd, rect(60.0, 10.0, 16.0, 16.0)],
    );
    let mut outline_lcd = glyph(10.0, 10.0, 12.0, 16.0, 0.0);
    outline_lcd.radii[3] = 1.0;
    outline_lcd.border[3] = shader_consts::OUTLINE_MODE_RGB as f32;
    assert_stays_open(
        "outline_lcd_glyph",
        base_scope,
        &[outline_lcd, rect(60.0, 10.0, 16.0, 16.0)],
    );

    // 3. Overlapping rects & shadow blur halo (`sigma = 4.0` -> `grow = 13.0`, +1 apron -> `14.0`).
    assert_stays_open(
        "overlapping_rects",
        base_scope,
        &[rect(10.0, 10.0, 20.0, 20.0), rect(29.0, 10.0, 20.0, 20.0)],
    );
    assert_stays_open(
        "overlapping_shadow_halo",
        base_scope,
        &[
            shadow(20.0, 20.0, 16.0, 16.0, 4.0),
            rect(48.0, 20.0, 16.0, 16.0),
        ],
    );

    // 4. More than 8 disjoint children (`9 > MAX_DISJOINT_FOLD_PRIMITIVES`).
    let nine: Vec<Instance> = (0..9)
        .map(|k| rect(k as f32 * 40.0, 10.0, 16.0, 16.0))
        .collect();
    assert_stays_open("nine_children", base_scope, &nine);

    // 5. Rounded clip (`scope.fade[3] != 0`), rotated glyph, non-leaf kinds, NaN, faded child.
    let mut rounded_scope = base_scope;
    rounded_scope.round_clip(6.0, ClipCurve::Circular);
    assert_stays_open(
        "rounded_clip_scope",
        rounded_scope,
        &[rect(10.0, 10.0, 16.0, 16.0), rect(60.0, 10.0, 16.0, 16.0)],
    );
    assert_stays_open(
        "rotated_glyph",
        base_scope,
        &[
            glyph(10.0, 10.0, 16.0, 16.0, 0.35),
            rect(60.0, 10.0, 16.0, 16.0),
        ],
    );
    for (name, bad_kind) in [
        ("backdrop_blur", KIND_BACKDROP_BLUR),
        ("effect", KIND_EFFECT),
        ("nested_layer", KIND_LAYER),
        ("unknown_kind", 99.0),
    ] {
        let mut special = rect(60.0, 10.0, 16.0, 16.0);
        special.params[1] = bad_kind;
        assert_stays_open(name, base_scope, &[rect(10.0, 10.0, 16.0, 16.0), special]);
    }
    assert_stays_open(
        "nan_rect",
        base_scope,
        &[
            rect(f32::NAN, 10.0, 16.0, 16.0),
            rect(60.0, 10.0, 16.0, 16.0),
        ],
    );
    let mut faded_child = rect(60.0, 10.0, 16.0, 16.0);
    faded_child.fade = pack_fade(
        [4.0, 0.0, 0.0, 0.0],
        [50.0, 0.0, 100.0, 40.0],
        [50.0, 0.0, 100.0, 40.0],
    );
    assert_stays_open(
        "faded_child",
        base_scope,
        &[rect(10.0, 10.0, 16.0, 16.0), faded_child],
    );
}

#[test]
fn end_layer_generic_guards_bounds_sanitizes_opacity_and_saturates_index() {
    use rune_image::place::SurfaceDraw;

    // Out-of-bounds `start` and `surface_start` are clean no-ops.
    let mut empty_insts: Vec<Instance> = Vec::new();
    let mut empty_surfs: Vec<SurfaceDraw<u32>> = Vec::new();
    let mut marks: Vec<u32> = Vec::new();
    end_layer_generic(&mut empty_insts, &mut empty_surfs, &mut marks, 0, 0);
    assert!(empty_insts.is_empty());

    let scope = Instance::begin_layer([0.0, 0.0, 100.0, 100.0], NO_CLIP, LayerSpec::default());
    let mut one_inst = vec![scope];
    end_layer_generic(&mut one_inst, &mut empty_surfs, &mut marks, 1, 0);
    end_layer_generic(&mut one_inst, &mut empty_surfs, &mut marks, 0, 1);
    assert_eq!(one_inst.len(), 1);

    // Works regardless of `media` feature: transfers clip, scales opacity, saturates `before_instance`.
    let clip = [10.0, 20.0, 80.0, 90.0];
    let mut fold_scope = Instance::begin_layer(
        [0.0, 0.0, 100.0, 100.0],
        clip,
        LayerSpec { opacity: 0.5, ..LayerSpec::default() },
    );
    let mut list = vec![fold_scope];
    let mut surf = SurfaceDraw::new(1u32, [0.0, 0.0, 100.0, 100.0]);
    surf.opacity = 0.8;
    surf.before_instance = 0;
    let mut surfs = [surf];
    end_layer_generic(&mut list, &mut surfs, &mut marks, 0, 0);
    assert!(list.is_empty());
    assert_eq!(surfs[0].clip, clip);
    assert!((surfs[0].opacity - 0.4).abs() < 1e-6);
    assert_eq!(surfs[0].before_instance, 0);

    // Preserves Smart Invert sign bit on finite inverted surfaces and decrements `before_instance`.
    let mut inv_list = vec![fold_scope];
    let mut inv_surf = SurfaceDraw::new(2u32, [0.0, 0.0, 100.0, 100.0]).with_invert_colors(true);
    inv_surf.opacity = -0.8;
    inv_surf.before_instance = 3;
    let mut inv_surfs = [inv_surf];
    end_layer_generic(&mut inv_list, &mut inv_surfs, &mut marks, 0, 0);
    assert!(inv_surfs[0].invert_colors());
    assert!((inv_surfs[0].opacity - (-0.4)).abs() < 1e-6);
    assert_eq!(inv_surfs[0].before_instance, 2);

    // Scope and surface opacity magnitudes clamp to 0..=1; non-finite collapses while keeping sign bit.
    for (scope_alpha, surf_alpha, expected, expected_invert) in [
        (f32::NAN, 0.75, 0.0, Some(false)),
        (f32::INFINITY, 0.75, 0.0, Some(false)),
        (f32::NEG_INFINITY, 0.75, 0.0, Some(false)),
        (-0.5, 0.75, 0.0, Some(false)),
        (2.5, 0.75, 0.75, Some(false)),
        (0.5, 2.5, 0.5, Some(false)),
        (0.5, -2.5, -0.5, Some(true)),
        (0.0, -0.8, 0.0, Some(true)),
        (0.0, f32::INFINITY, 0.0, Some(false)),
        (0.5, f32::NAN, 0.0, None),
        (0.5, f32::NEG_INFINITY, 0.0, Some(true)),
    ] {
        fold_scope.fill[3] = scope_alpha;
        let mut l = vec![fold_scope];
        let mut s = SurfaceDraw::new(3u32, [0.0, 0.0, 10.0, 10.0]);
        s.opacity = surf_alpha;
        s.before_instance = 1;
        let mut arr = [s];
        end_layer_generic(&mut l, &mut arr, &mut marks, 0, 0);
        assert!(l.is_empty());
        assert_eq!(arr[0].opacity, expected, "scope={scope_alpha}, surf={surf_alpha}");
        assert!(arr[0].opacity.is_finite());
        if let Some(inv) = expected_invert {
            assert_eq!(arr[0].invert_colors(), inv, "scope={scope_alpha}, surf={surf_alpha}");
        }
    }
}

#[test]
fn empty_layer_scope_folds_with_rounded_clip_and_preserves_invariants() {
    use rune_core::{Blend, BlendMode};
    use rune_image::place::SurfaceDraw;

    let bounds = [0.0, 0.0, 320.0, 240.0];
    let prefix = rect(4.0, 4.0, 12.0, 12.0);

    let rounded_circular = Instance::begin_layer(
        bounds,
        bounds,
        LayerSpec { clip_radius: 16.0, clip_curve: ClipCurve::Circular, ..LayerSpec::default() },
    );
    assert_ne!(rounded_circular.fade[3], 0);

    let rounded_continuous = Instance::begin_layer(
        bounds,
        bounds,
        LayerSpec { clip_radius: 16.0, clip_curve: ClipCurve::Continuous, ..LayerSpec::default() },
    );
    assert_ne!(rounded_continuous.fade[3], 0);

    let mut rounded_and_faded = Instance::begin_layer(bounds, bounds, LayerSpec::default());
    rounded_and_faded.fade = pack_fade([12.0, 0.0, 12.0, 0.0], bounds, bounds);
    rounded_and_faded.round_clip(16.0, ClipCurve::Circular);
    assert_ne!(rounded_and_faded.fade[3], 0);

    let mut rounded_cutout = rounded_circular;
    rounded_cutout.radii = [40.0, 40.0, 12.0, 12.0];

    let rounded_turned = rounded_circular.turned(0.25, [160.0, 120.0]);
    let rounded_fade_stops = rounded_circular.with_fade_stops([0.2, 0.8]);

    let mut soft_fade_only = Instance::begin_layer(bounds, bounds, LayerSpec::default());
    soft_fade_only.fade = pack_fade([10.0, 0.0, 10.0, 0.0], bounds, bounds);

    for (label, scope) in [
        ("unclipped", Instance::begin_layer(bounds, NO_CLIP, LayerSpec::default())),
        ("hard_clip", Instance::begin_layer(bounds, bounds, LayerSpec::default())),
        ("soft_fade", soft_fade_only),
        ("rounded_circular", rounded_circular),
        ("rounded_continuous", rounded_continuous),
        ("rounded_and_faded", rounded_and_faded),
        ("rounded_cutout", rounded_cutout),
        ("rounded_turned", rounded_turned),
        ("rounded_fade_stops", rounded_fade_stops),
    ] {
        let mut list = vec![prefix, scope];
        let mut marks = vec![11, 22];
        end_layer(&mut list, &mut [], &mut marks, 1, 0);
        assert_eq!(list.len(), 1, "{label}: empty scope should fold");
        assert_eq!(marks, vec![11], "{label}: marks should stay aligned");
        assert_eq!(bytemuck::bytes_of(&list[0]), bytemuck::bytes_of(&prefix), "{label}");
    }

    // Single primitive inside a rounded clip must keep its isolated layer (unclipped or clipped).
    for (label, child) in [
        ("single_unclipped_child", prefix),
        ("single_clipped_child", {
            let mut c = prefix;
            c.clip = [2.0, 2.0, 20.0, 20.0];
            c
        }),
    ] {
        let mut list = vec![rounded_circular, child];
        let mut marks = vec![1, 2];
        end_layer(&mut list, &mut [], &mut marks, 0, 0);
        assert_eq!(list.len(), 3, "{label}: rounded scope with child must stay open");
        assert_eq!(marks, vec![1, 2, 1], "{label}: marks stay balanced");
        assert_eq!(list[0].kind(), Some(Kind::Layer), "{label}");
        assert_eq!(list[2].kind(), Some(Kind::LayerEnd), "{label}");
    }

    // Single surface inside a rounded clip must also keep its isolated layer.
    let mut surf_list = vec![rounded_circular];
    let mut surfs = [SurfaceDraw::new(1u32, bounds)];
    let mut surf_marks = vec![7];
    end_layer_generic(&mut surf_list, &mut surfs, &mut surf_marks, 0, 0);
    assert_eq!(surf_list.len(), 2, "rounded scope with surface must stay open");
    assert_eq!(surf_marks, vec![7, 7]);

    // Empty scopes with blend/isolation/filter/mips (`params[0]`), blur (`params[2]`),
    // or shader/cache (`params[3]`) must remain open even under a rounded clip.
    let mut shader_scope = rounded_circular;
    shader_scope.params[3] = 2.0;
    let mut cache_scope = rounded_circular;
    cache_scope.params[3] = 1.0;

    for (label, scope) in [
        (
            "plus_lighter",
            Instance::begin_layer(
                bounds,
                bounds,
                LayerSpec {
                    blend: Blend::PlusLighter,
                    clip_radius: 16.0,
                    ..LayerSpec::default()
                },
            ),
        ),
        ("blend_mode", rounded_circular.with_blend_mode(BlendMode::Multiply)),
        ("isolated", rounded_circular.isolated()),
        ("layer_filter", rounded_circular.with_layer_filter(LayerFilter::Nearest)),
        ("layer_mips", rounded_circular.with_layer_mips(true)),
        (
            "blur",
            Instance::begin_layer(
                bounds,
                bounds,
                LayerSpec { blur: 4.0, clip_radius: 16.0, ..LayerSpec::default() },
            ),
        ),
        ("shader", shader_scope),
        ("cache", cache_scope),
    ] {
        let mut list = vec![scope];
        let mut marks = vec![5];
        end_layer(&mut list, &mut [], &mut marks, 0, 0);
        assert_eq!(list.len(), 2, "{label}: non-foldable empty scope must stay open");
        assert_eq!(marks, vec![5, 5], "{label}: marks stay balanced");
        assert_eq!(list[0].kind(), Some(Kind::Layer), "{label}");
        assert_eq!(list[1].kind(), Some(Kind::LayerEnd), "{label}");
    }
}
