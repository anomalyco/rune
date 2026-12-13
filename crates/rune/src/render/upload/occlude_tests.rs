use super::occlude::{
    AA_MARGIN, MAX_BLUR_GUARDS, MAX_OCCLUDERS, MIN_OCCLUDER_AREA, Occlusion, occluder_opaque_box,
};
use super::*;

fn rect(x: f32, y: f32, w: f32, h: f32, fill: [f32; 4]) -> Instance {
    Instance {
        rect: [x, y, w, h],
        fill,
        params: [0.0, KIND_RECT, 0.0, 1.0],
        clip: NO_CLIP,
        ..Zeroable::zeroed()
    }
}

fn opaque_rect(x: f32, y: f32, w: f32, h: f32) -> Instance {
    rect(x, y, w, h, [0.2, 0.4, 0.8, 1.0])
}

fn glyph(x: f32, y: f32, w: f32, h: f32) -> Instance {
    Instance {
        rect: [x, y, w, h],
        fill: [1.0, 1.0, 1.0, 1.0],
        params: [0.0, KIND_GLYPH, 0.0, 1.0],
        clip: NO_CLIP,
        ..Zeroable::zeroed()
    }
}

fn image_inst(x: f32, y: f32, w: f32, h: f32, page: f32) -> Instance {
    Instance {
        rect: [x, y, w, h],
        fill: [1.0, 1.0, 1.0, 1.0],
        params: [page, KIND_IMAGE, 0.0, 1.0],
        uv: [0.0, 0.0, w, h],
        clip: NO_CLIP,
        ..Zeroable::zeroed()
    }
}

fn blur_inst(x: f32, y: f32, w: f32, h: f32, sigma: f32) -> Instance {
    Instance {
        rect: [x, y, w, h],
        fill: [1.0, 1.0, 1.0, 1.0],
        params: [sigma, KIND_BACKDROP_BLUR, 0.0, 1.0],
        clip: NO_CLIP,
        ..Zeroable::zeroed()
    }
}

fn effect_inst(x: f32, y: f32, w: f32, h: f32) -> Instance {
    Instance {
        rect: [x, y, w, h],
        fill: [1.0, 1.0, 1.0, 1.0],
        params: [0.0, KIND_EFFECT, 0.0, 1.0],
        clip: NO_CLIP,
        ..Zeroable::zeroed()
    }
}

fn layer_begin(param0: f32, param3: f32) -> Instance {
    Instance {
        rect: [0.0, 0.0, 400.0, 400.0],
        fill: [1.0, 1.0, 1.0, 1.0],
        params: [param0, KIND_LAYER, 0.0, param3],
        clip: NO_CLIP,
        ..Zeroable::zeroed()
    }
}

fn layer_end() -> Instance {
    Instance {
        params: [0.0, KIND_LAYER_END, 0.0, 0.0],
        clip: NO_CLIP,
        ..Zeroable::zeroed()
    }
}

fn build(instances: &[Instance]) -> Occlusion {
    let mut occ = Occlusion::default();
    occ.rebuild_with_fences(instances, &[]);
    occ
}

fn visible_ranges(occ: &Occlusion, span: std::ops::Range<u32>, cull_end: u32) -> Vec<std::ops::Range<u32>> {
    let mut out = Vec::new();
    occ.for_each_visible(span, cull_end, |r| out.push(r));
    out
}

#[test]
fn opaque_panel_culls_hidden_rects_glyphs_and_images_behind_it() {
    let modal = opaque_rect(100.0, 100.0, 300.0, 200.0); // opaque box [101, 101, 399, 299]
    let instances = [
        opaque_rect(10.0, 10.0, 40.0, 40.0),   // 0: completely outside -> visible
        opaque_rect(120.0, 120.0, 50.0, 30.0), // 1: quad [119..171, 119..151] inside -> culled
        glyph(140.0, 140.0, 12.0, 16.0),       // 2: glyph [140..152, 140..156] inside -> culled
        image_inst(200.0, 150.0, 64.0, 64.0, 1.0), // 3: image quad [199..265, 149..215] inside -> culled
        opaque_rect(80.0, 150.0, 60.0, 40.0),  // 4: partially outside left edge -> visible
        opaque_rect(101.0, 150.0, 40.0, 40.0), // 5: quad x0=100.0 < 101.0 (AA margin) -> visible
        opaque_rect(102.0, 102.0, 40.0, 40.0), // 6: quad [101..143, 101..143] exact boundary -> culled
        modal,                                 // 7: occluder -> visible
        opaque_rect(150.0, 150.0, 20.0, 20.0), // 8: painted AFTER modal -> visible
    ];
    let occ = build(&instances);
    assert_eq!(occ.culled_count(), 4);
    assert_eq!(occ.occluded_by(0), None);
    assert_eq!(occ.occluded_by(1), Some(7));
    assert_eq!(occ.occluded_by(2), Some(7));
    assert_eq!(occ.occluded_by(3), Some(7));
    assert_eq!(occ.occluded_by(4), None);
    assert_eq!(occ.occluded_by(5), None);
    assert_eq!(occ.occluded_by(6), Some(7));
    assert_eq!(occ.occluded_by(7), None);
    assert_eq!(occ.occluded_by(8), None);
    assert_eq!(visible_ranges(&occ, 0..9, 9), vec![0..1, 4..6, 7..9]);
}

#[test]
fn non_opaque_faded_soft_slanted_banded_and_border_only_rects_never_cull() {
    let base = opaque_rect(0.0, 0.0, 300.0, 300.0);
    assert!(occluder_opaque_box(&base).is_some());

    let rejected: [(&str, Instance); 14] = [
        ("alpha 0.999", rect(0.0, 0.0, 300.0, 300.0, [1.0, 0.0, 0.0, 0.999])),
        ("alpha 0.5", rect(0.0, 0.0, 300.0, 300.0, [0.5, 0.0, 0.0, 0.5])),
        ("alpha 0.0", rect(0.0, 0.0, 300.0, 300.0, [0.0; 4])),
        ("alpha > 1.0", rect(0.0, 0.0, 300.0, 300.0, [1.0, 0.0, 0.0, 1.2])),
        ("soft fade word0", Instance { fade: [0x3c00, 0, 0, 0], ..base }),
        ("soft fade word1", Instance { fade: [0, 0x3c00, 0, 0], ..base }),
        ("fade stops bit", Instance { fade: [0, 0, 0x80, 0], ..base }),
        ("rounded clip radii", Instance { fade: [0, 0, 0, pack_clip_radii([0.0, 0.0, 300.0, 300.0], [8.0; 4])], ..base }),
        ("positive soft edge", Instance { params: [0.0, KIND_RECT, 1.0, 1.0], ..base }),
        ("negative soft edge", Instance { params: [0.0, KIND_RECT, -0.5, 1.0], ..base }),
        ("slanted rect", Instance { uv: [0.25, 0.0, 0.0, -1.0], ..base }),
        ("banded border ring", Instance { uv: [0.0, 0.0, -30.0, 300.0], ..base }),
        (
            "border-only ring",
            Instance {
                fill: [0.0; 4],
                border: [1.0, 1.0, 1.0, 1.0],
                params: [4.0, KIND_RECT, 0.0, 1.0],
                ..base
            },
        ),
        ("below min area", opaque_rect(0.0, 0.0, 64.0, 64.0)), // 62 * 62 = 3844 < 4096
    ];

    for (label, candidate_occ) in rejected {
        assert_eq!(occluder_opaque_box(&candidate_occ), None, "{label} must not be an occluder");
        let scene = [opaque_rect(100.0, 100.0, 40.0, 40.0), candidate_occ];
        let occ = build(&scene);
        assert!(occ.is_empty(), "{label} must not cull instances behind it");
    }

    // Just above `MIN_OCCLUDER_AREA`: 66 x 66 shrinks to 64 x 64 = 4096 px².
    let exact_min = opaque_rect(0.0, 0.0, 66.0, 66.0);
    let b = occluder_opaque_box(&exact_min).expect("64x64 inscribed box meets MIN_OCCLUDER_AREA");
    assert_eq!((b[2] - b[0]) * (b[3] - b[1]), MIN_OCCLUDER_AREA);

    // Non-Rect kinds never occlude.
    for kind in [KIND_GRADIENT, KIND_IMAGE, KIND_SHADOW, KIND_INSET, KIND_RADIAL, KIND_TRIANGLE] {
        let non_rect = Instance { params: [0.0, kind, 0.0, 1.0], ..base };
        assert_eq!(occluder_opaque_box(&non_rect), None);
    }
}

#[test]
fn bordered_opaque_rect_culls_only_strictly_inside_border_interior() {
    // Uniform 8 px translucent border on an opaque rect: interior inset is 8 + 1 = 9 px.
    let uniform = Instance {
        border: [0.25, 0.25, 0.25, 0.25],
        params: [8.0, KIND_RECT, 0.0, 1.0],
        ..opaque_rect(0.0, 0.0, 200.0, 200.0)
    };
    assert_eq!(occluder_opaque_box(&uniform), Some([9.0, 9.0, 191.0, 191.0]));
    let scene_u = [
        opaque_rect(4.0, 50.0, 30.0, 30.0),  // overlaps border ring -> visible
        opaque_rect(12.0, 12.0, 40.0, 40.0), // quad [11..53] inside [9..191] -> culled
        uniform,
    ];
    let occ_u = build(&scene_u);
    assert_eq!(occ_u.occluded_by(0), None);
    assert_eq!(occ_u.occluded_by(1), Some(2));

    // Per-side border [top=12, right=4, bottom=20, left=16].
    let sided = Instance {
        border: [1.0, 0.0, 0.0, 0.5],
        params: [1.0, KIND_RECT, 0.0, 1.0],
        uv: [12.0, 4.0, 20.0, 16.0],
        ..opaque_rect(0.0, 0.0, 200.0, 200.0)
    };
    assert_eq!(occluder_opaque_box(&sided), Some([17.0, 13.0, 195.0, 179.0]));

    // Negative per-side width is rejected.
    let bad_side = Instance { uv: [12.0, -1.0, 0.0, 0.0], ..sided };
    assert_eq!(occluder_opaque_box(&bad_side), None);
}

#[test]
fn rounded_and_continuous_corner_rects_only_cull_inside_inscribed_box() {
    let rounded = Instance {
        radii: [32.0, 32.0, 32.0, 32.0],
        ..opaque_rect(0.0, 0.0, 300.0, 300.0)
    };
    assert_eq!(occluder_opaque_box(&rounded), Some([33.0, 33.0, 267.0, 267.0]));

    let scene = [
        opaque_rect(4.0, 4.0, 16.0, 16.0),     // 0: TL corner arc -> visible
        opaque_rect(275.0, 6.0, 16.0, 16.0),   // 1: TR corner arc -> visible
        opaque_rect(275.0, 275.0, 16.0, 16.0), // 2: BR corner arc -> visible
        opaque_rect(6.0, 275.0, 16.0, 16.0),   // 3: BL corner arc -> visible
        opaque_rect(40.0, 40.0, 80.0, 80.0),   // 4: inscribed interior -> culled
        rounded,
    ];
    let occ = build(&scene);
    for corner in 0..4 {
        assert_eq!(occ.occluded_by(corner), None, "corner {corner} must never be culled");
    }
    assert_eq!(occ.occluded_by(4), Some(5));

    // Asymmetric circular radii: [tl=40, tr=0, br=12, bl=24].
    let asym = Instance {
        radii: [40.0, 0.0, 12.0, 24.0],
        ..opaque_rect(10.0, 20.0, 300.0, 300.0)
    };
    assert_eq!(
        occluder_opaque_box(&asym),
        Some([
            10.0 + 40.0 + AA_MARGIN,
            20.0 + 40.0 + AA_MARGIN,
            310.0 - 12.0 - AA_MARGIN,
            320.0 - 24.0 - AA_MARGIN,
        ]),
    );

    // Negative Apple continuous corners shrink by `r * CONTINUOUS_K + AA_MARGIN`.
    let cont = Instance {
        radii: [-24.0; 4],
        ..opaque_rect(0.0, 0.0, 300.0, 300.0)
    };
    let e = 24.0 * CONTINUOUS_K + AA_MARGIN;
    assert_eq!(occluder_opaque_box(&cont), Some([e, e, 300.0 - e, 300.0 - e]));

    // Continuous square pill (`r = -half`) leaves no inscribed box because `CONTINUOUS_K > 1`.
    let pill = Instance {
        radii: [-100.0; 4],
        ..opaque_rect(0.0, 0.0, 200.0, 200.0)
    };
    assert_eq!(occluder_opaque_box(&pill), None);
}

#[test]
fn occluder_intersects_with_own_clip_rect() {
    let clipped_modal = Instance {
        clip: [100.0, 100.0, 300.0, 300.0],
        ..opaque_rect(0.0, 0.0, 800.0, 600.0)
    };
    assert_eq!(occluder_opaque_box(&clipped_modal), Some([101.0, 101.0, 299.0, 299.0]));

    // Candidate whose unclipped rect pokes outside `clipped_modal`, but whose own clip stays
    // strictly inside (`clip ± 1 px` inside `[101, 299]`).
    let clipped_cand = Instance {
        clip: [120.0, 120.0, 200.0, 200.0],
        ..opaque_rect(50.0, 50.0, 400.0, 400.0)
    };
    let scene = [
        opaque_rect(20.0, 20.0, 40.0, 40.0),   // 0: outside modal's clip -> visible
        opaque_rect(101.0, 150.0, 40.0, 40.0), // 1: quad x0=100 crosses clip AA edge -> visible
        opaque_rect(120.0, 120.0, 40.0, 40.0), // 2: inside modal's clipped opaque box -> culled
        clipped_cand,                          // 3: clipped inside modal -> culled
        clipped_modal,                         // 4
    ];
    let occ = build(&scene);
    assert_eq!(occ.occluded_by(0), None);
    assert_eq!(occ.occluded_by(1), None);
    assert_eq!(occ.occluded_by(2), Some(4));
    assert_eq!(occ.occluded_by(3), Some(4));
}

#[test]
fn backdrop_blur_protects_3sigma_plus_2_halo_between_candidate_and_occluder() {
    // Blur at [100, 100, 100, 100] with sigma = 10 -> reach = 32 px (+1 px guard = 33 px):
    // protected box [67, 67, 233, 233]. Modal starts at y=105 so a top strip of the blur stays
    // exposed (visible blur exercises BlurGuard halo protection).
    let blur = blur_inst(100.0, 100.0, 100.0, 100.0, 10.0);
    let modal = opaque_rect(0.0, 105.0, 800.0, 495.0);
    let scene = [
        opaque_rect(120.0, 120.0, 40.0, 40.0), // 0: under blur rect, behind pre-blur panel -> culled by 1
        opaque_rect(110.0, 110.0, 80.0, 80.0), // 1: pre-blur opaque panel inside blur -> visible (read by blur!)
        opaque_rect(72.0, 120.0, 16.0, 16.0),  // 2: outside blur rect, INSIDE 3σ+2 halo -> visible!
        opaque_rect(225.0, 120.0, 16.0, 16.0), // 3: touches halo x1=233 -> visible!
        opaque_rect(400.0, 300.0, 80.0, 80.0), // 4: FAR outside blur halo, behind modal -> culled by 7!
        blur,                                  // 5: BackdropBlur (top strip exposed above modal)
        opaque_rect(120.0, 120.0, 40.0, 40.0), // 6: painted AFTER blur, BEFORE modal -> culled by 7!
        modal,                                 // 7: lower sheet covering y=105..600
    ];
    let occ = build(&scene);
    assert_eq!(occ.occluded_by(0), Some(1));
    assert_eq!(occ.occluded_by(1), None);
    assert_eq!(occ.occluded_by(2), None);
    assert_eq!(occ.occluded_by(3), None);
    assert_eq!(occ.occluded_by(4), Some(7));
    assert_eq!(occ.occluded_by(5), None);
    assert_eq!(occ.occluded_by(6), Some(7));
    assert_eq!(occ.occluded_by(7), None);

    // Non-finite blur sigma safely clears all active occluders.
    let bad_blur = [
        opaque_rect(400.0, 300.0, 80.0, 80.0),
        blur_inst(100.0, 100.0, 50.0, 50.0, f32::NAN),
        modal,
    ];
    assert!(build(&bad_blur).is_empty());

    // More than `MAX_BLUR_GUARDS` visible blurs overlapping modal safely clear active occluders.
    let mut many = vec![opaque_rect(500.0, 400.0, 40.0, 40.0)];
    for k in 0..=MAX_BLUR_GUARDS {
        many.push(blur_inst(10.0 + k as f32 * 5.0, 100.0, 20.0, 20.0, 4.0));
    }
    many.push(modal);
    assert_eq!(build(&many).occluded_by(0), None);
}

#[test]
fn layer_effect_surface_additive_and_shader_fences_prevent_unsafe_culling() {
    let modal = opaque_rect(0.0, 0.0, 400.0, 400.0);

    // Layer open/close boundaries isolate occluders, while a plain layer still culls inside itself.
    let layered = [
        opaque_rect(50.0, 50.0, 40.0, 40.0),  // 0: before layer -> not culled by modal inside/after layer
        layer_begin(0.0, 0.0),                // 1
        opaque_rect(60.0, 60.0, 40.0, 40.0),  // 2: inside plain layer -> culled by 3
        opaque_rect(20.0, 20.0, 200.0, 200.0), // 3: inside plain layer -> visible (not culled by 5)
        layer_end(),                          // 4
        modal,                                // 5
    ];
    let occ_l = build(&layered);
    assert_eq!(occ_l.occluded_by(0), None);
    assert_eq!(occ_l.occluded_by(2), Some(3));
    assert_eq!(occ_l.occluded_by(3), None);

    // PlusLighter layer disables culling inside itself and nested layers.
    let additive = [
        layer_begin(shader_consts::LAYER_ADDITIVE_PARAM, 0.0),
        layer_begin(0.0, 0.0),
        opaque_rect(60.0, 60.0, 40.0, 40.0),
        modal,
        layer_end(),
        layer_end(),
    ];
    assert!(build(&additive).is_empty());

    // El::shader layer disables culling inside itself and nested layers.
    let shader = [
        layer_begin(0.0, LAYER_SHADER_PARAM),
        opaque_rect(60.0, 60.0, 40.0, 40.0),
        modal,
        layer_end(),
    ];
    assert!(build(&shader).is_empty());

    // Kind::Effect resets active occluders.
    let with_effect = [
        opaque_rect(60.0, 60.0, 40.0, 40.0),
        effect_inst(0.0, 0.0, 400.0, 400.0),
        modal,
    ];
    assert!(build(&with_effect).is_empty());

    // Native surface fence at `before_instance = 2`: prevents culling across 1 | 2 while keeping
    // culling within 0..2 and within 2..4.
    let surf_scene = [
        opaque_rect(60.0, 60.0, 40.0, 40.0), // 0: culled by 1 (both before surface)
        opaque_rect(20.0, 20.0, 200.0, 200.0), // 1: before surface -> NOT culled by 3!
        opaque_rect(60.0, 60.0, 40.0, 40.0), // 2: after surface -> culled by 3
        modal,                               // 3: after surface
    ];
    let mut occ_s = Occlusion::default();
    occ_s.rebuild_with_fences(&surf_scene, &[2]);
    assert_eq!(occ_s.occluded_by(0), Some(1));
    assert_eq!(occ_s.occluded_by(1), None);
    assert_eq!(occ_s.occluded_by(2), Some(3));
    assert_eq!(occ_s.occluded_by(3), None);

    // Fence placed directly on a `Kind::Effect` marker must still drain cleanly.
    let surf_on_marker = [
        opaque_rect(60.0, 60.0, 40.0, 40.0), // 0
        effect_inst(0.0, 0.0, 10.0, 10.0),   // 1 (fence at 1)
        opaque_rect(60.0, 60.0, 40.0, 40.0), // 2 -> culled by 3
        modal,                               // 3
    ];
    occ_s.rebuild_with_fences(&surf_on_marker, &[1, 1, 99]);
    assert_eq!(occ_s.occluded_by(0), None);
    assert_eq!(occ_s.occluded_by(2), Some(3));
}

#[test]
fn non_finite_negative_size_rotated_glyph_and_extreme_coords_are_safe() {
    let modal = opaque_rect(0.0, 0.0, 500.0, 500.0);
    let mut rot_edge = glyph(100.0, 2.0, 40.0, 10.0);
    rot_edge.params[0] = std::f32::consts::FRAC_PI_4; // rotated bbox expands past y=1
    let mut rot_inside = glyph(100.0, 100.0, 20.0, 10.0);
    rot_inside.params[0] = std::f32::consts::FRAC_PI_4;
    let mut atlas_fill = glyph(100.0, 100.0, 20.0, 20.0);
    atlas_fill.params[3] = -1.0;

    let scene = [
        opaque_rect(f32::NAN, 50.0, 20.0, 20.0),          // 0: NaN rect
        opaque_rect(50.0, f32::INFINITY, 20.0, 20.0),     // 1: Inf rect
        Instance { clip: [f32::NAN, 0.0, 100.0, 100.0], ..opaque_rect(50.0, 50.0, 20.0, 20.0) }, // 2
        opaque_rect(100.0, 100.0, -20.0, 20.0),           // 3: negative width
        Instance { uv: [0.0, 0.0, f32::NAN, 0.0], ..opaque_rect(50.0, 50.0, 20.0, 20.0) }, // 4
        Instance { params: [0.0, 99.0, 0.0, 1.0], ..opaque_rect(50.0, 50.0, 20.0, 20.0) }, // 5: unknown kind
        rot_edge,                                         // 6: rotated near edge -> visible
        atlas_fill,                                       // 7: atlas fill glyph -> visible
        rot_inside,                                       // 8: rotated well inside -> culled
        modal,                                            // 9
    ];
    let occ = build(&scene);
    for idx in 0..8 {
        assert_eq!(occ.occluded_by(idx), None, "instance {idx} must not be culled");
    }
    assert_eq!(occ.occluded_by(8), Some(9));

    // Extreme occluder coordinate past f32 safe AA precision.
    assert_eq!(occluder_opaque_box(&opaque_rect(1e8, 0.0, 400.0, 400.0)), None);
    // Non-finite occluder border (guards `edge * 0.0` in WGSL).
    let nan_border = Instance { border: [f32::NAN, 0.0, 0.0, 1.0], params: [2.0, KIND_RECT, 0.0, 1.0], ..modal };
    assert_eq!(occluder_opaque_box(&nan_border), None);
}

#[test]
fn bounded_occluder_capacity_keeps_largest_and_reuses_allocation() {
    // Non-overlapping UI allocates zero occlusion map memory.
    let disjoint: Vec<_> = (0..32).map(|k| opaque_rect(k as f32 * 120.0, 0.0, 100.0, 100.0)).collect();
    let mut occ = Occlusion::default();
    occ.rebuild_with_fences(&disjoint, &[]);
    assert!(occ.is_empty());
    assert_eq!(occ.capacity(), 0);
    assert_eq!(visible_ranges(&occ, 0..32, 32), vec![0..32]);

    // 24 small opaque cards painted AFTER a fullscreen modal still let the fullscreen modal stay
    // active (replacing smaller entries beyond `MAX_OCCLUDERS = 16`) and cull all background rows.
    let mut scene = Vec::new();
    for r in 0..50 {
        scene.push(opaque_rect(50.0, 20.0 + r as f32 * 12.0, 200.0, 10.0));
    }
    let modal_idx = scene.len() as u32;
    scene.push(opaque_rect(0.0, 0.0, 1280.0, 720.0));
    for k in 0..(MAX_OCCLUDERS + 8) {
        scene.push(opaque_rect((k % 8) as f32 * 110.0 + 10.0, (k / 8) as f32 * 110.0 + 10.0, 100.0, 100.0));
    }
    occ.rebuild_with_fences(&scene, &[]);
    assert_eq!(occ.culled_count(), 50);
    for r in 0..50 {
        assert_eq!(occ.occluded_by(r), Some(modal_idx));
    }
    let cap_after_first = occ.capacity();
    assert!(cap_after_first >= scene.len());

    // Subsequent rebuild of the same size reuses the existing buffer with zero reallocation.
    occ.rebuild_with_fences(&scene, &[]);
    assert_eq!(occ.capacity(), cap_after_first);

    // Disjoint eviction: 20 small panels on the right fill `MAX_OCCLUDERS`, yet a larger disjoint
    // panel on the left evicts a smaller entry and still culls what sits behind it.
    let mut disjoint_evict = vec![opaque_rect(50.0, 50.0, 40.0, 40.0)];
    let left_panel = disjoint_evict.len() as u32;
    disjoint_evict.push(opaque_rect(0.0, 0.0, 400.0, 400.0));
    for k in 0..(MAX_OCCLUDERS + 4) {
        disjoint_evict.push(opaque_rect(500.0 + k as f32 * 110.0, 0.0, 100.0, 100.0));
    }
    occ.rebuild_with_fences(&disjoint_evict, &[]);
    assert_eq!(occ.occluded_by(0), Some(left_panel));
}

#[test]
fn partial_draw_range_respects_cull_end_and_transitivity() {
    let scene = [
        opaque_rect(100.0, 100.0, 40.0, 40.0),   // 0: inside 1 and 2
        opaque_rect(50.0, 50.0, 200.0, 200.0),   // 1: inside 2
        opaque_rect(0.0, 0.0, 400.0, 400.0),     // 2: largest
    ];
    let occ = build(&scene);
    assert_eq!(occ.occluded_by(1), Some(2));
    // `0` is occluded by either `1` or `2` (both strictly cover it); for every `cull_end`, every
    // skipped index must be covered by an index actually emitted in `..cull_end`.
    assert_eq!(visible_ranges(&occ, 0..1, 1), vec![0..1]);
    let vis2 = visible_ranges(&occ, 0..2, 2);
    assert!(vis2.iter().any(|r| r.contains(&1)), "instance 1 must draw when 2 is excluded: {vis2:?}");
    let vis3 = visible_ranges(&occ, 0..3, 3);
    assert_eq!(vis3, vec![2..3]);
}

#[test]
fn renderer_updates_occlusion_without_rebatching() {
    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let mut renderer = Renderer::new(device, OFFSCREEN_FORMAT);
    let mut text = crate::text::TextSystem::new(&[], ("Inter", "Inter"));
    let viewport = (400, 300);

    let mut scene = vec![
        opaque_rect(50.0, 50.0, 40.0, 40.0),
        opaque_rect(0.0, 0.0, 300.0, 250.0),
    ];
    renderer.next_instances(1, None, &scene);
    renderer.prepare(device, queue, &mut text.atlas, &scene, viewport);
    assert_eq!(renderer.uploads.occlusion.culled_count(), 1);
    let batches_after_1 = renderer.uploads.batch_runs;
    let rebuilds_after_1 = renderer.uploads.occlusion.rebuilds;

    // Identical frame reuses cached occlusion with zero rebuilds.
    renderer.prepare(device, queue, &mut text.atlas, &scene, viewport);
    assert_eq!(renderer.uploads.occlusion.rebuilds, rebuilds_after_1);

    // Moving the modal off the background rect updates occlusion without triggering a rebatch.
    scene[1].rect[0] = 200.0;
    renderer.prepare(device, queue, &mut text.atlas, &scene, viewport);
    assert_eq!(renderer.uploads.batch_runs, batches_after_1, "motion must not rebatch");
    assert_eq!(renderer.uploads.occlusion.culled_count(), 0, "uncovered rect must become visible");

    // Moving it back re-culls; patching its alpha to 0.5 via loop-only `write_patched` un-culls.
    scene[1].rect[0] = 0.0;
    renderer.next_instances(2, None, &scene);
    renderer.prepare(device, queue, &mut text.atlas, &scene, viewport);
    assert_eq!(renderer.uploads.occlusion.culled_count(), 1);

    scene[1].fill[3] = 0.5;
    renderer.next_instances(2, Some(vec![1]), &scene);
    renderer.prepare(device, queue, &mut text.atlas, &scene, viewport);
    assert_eq!(renderer.uploads.occlusion.culled_count(), 0, "patched translucent modal must not cull");

    // `prepare_lists`: an opaque panel in list B must not hide list A when drawing `ranges[0]`.
    let list_a = [opaque_rect(50.0, 50.0, 40.0, 40.0)];
    let list_b = [opaque_rect(0.0, 0.0, 300.0, 250.0)];
    let ranges = renderer.prepare_lists(device, queue, &mut text.atlas, &[&list_a, &list_b], viewport);
    assert_eq!(ranges, vec![0..1, 1..2]);
    assert_eq!(visible_ranges(&renderer.uploads.occlusion, ranges[0].clone(), ranges[0].end), vec![0..1]);
}

#[test]
fn gpu_pixel_parity_between_culled_and_unculled_scenes() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let (w, h) = (256u32, 160u32);
    let mut renderer = Renderer::new(device, OFFSCREEN_FORMAT);
    let mut text = crate::text::TextSystem::new(&[], ("Inter", "Inter"));
    let clear = [0.08, 0.1, 0.14, 1.0];

    let scene = vec![
        // Bright vivid background quads behind modals (any wrong cull leaks immediately).
        rect(0.0, 0.0, 256.0, 160.0, [0.9, 0.1, 0.1, 1.0]),
        rect(38.0, 38.0, 50.0, 50.0, [0.1, 0.95, 0.1, 1.0]),   // occluded by modal
        rect(48.0, 48.0, 80.0, 50.0, [0.95, 0.95, 0.1, 1.0]),  // occluded by modal
        rect(14.0, 14.0, 18.0, 18.0, [0.1, 0.95, 0.95, 1.0]),  // sits in rounded TL corner arc!
        rect(180.0, 40.0, 50.0, 50.0, [0.95, 0.1, 0.95, 1.0]), // inside right blur halo!
        // BackdropBlur on the right side.
        blur_inst(170.0, 30.0, 64.0, 64.0, 6.0),
        // Rounded opaque modal with translucent 2 px border.
        Instance {
            radii: [20.0, 12.0, 24.0, 8.0],
            border: [0.5, 0.5, 0.5, 0.5],
            params: [2.0, KIND_RECT, 0.0, 1.0],
            ..rect(10.0, 10.0, 150.0, 140.0, [0.18, 0.28, 0.52, 1.0])
        },
        // Semi-transparent overlay over part of the modal (must never cull modal).
        rect(40.0, 40.0, 180.0, 100.0, [0.2, 0.1, 0.3, 0.4]),
    ];

    renderer.prepare(device, queue, &mut text.atlas, &scene, (w, h));
    assert!(
        renderer.uploads.occlusion.culled_count() >= 2,
        "expected hidden background rects behind rounded modal to cull, got {}",
        renderer.uploads.occlusion.culled_count(),
    );

    let culled_target = Offscreen::new(device, w, h);
    let mut enc1 = device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc1, &culled_target.view, clear);
    culled_target.copy(&mut enc1);
    renderer.submit(queue, enc1);
    let culled_px = culled_target.read(device);

    // Draw the exact same uploaded GPU buffer with occlusion disabled as ground truth.
    renderer.uploads.occlusion.invalidate();
    let unculled_target = Offscreen::new(device, w, h);
    let mut enc2 = device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc2, &unculled_target.view, clear);
    unculled_target.copy(&mut enc2);
    renderer.submit(queue, enc2);
    let unculled_px = unculled_target.read(device);

    assert_eq!(culled_px.len(), (w * h * 4) as usize);
    assert_eq!(culled_px, unculled_px, "culled GPU output must match unculled output bit-for-bit");
}

#[test]
fn tall_rounded_settings_card_uses_full_width_vertical_opaque_core() {
    use super::occlude::occluder_opaque_box_max_area;
    // 912x1800 rounded card (`radius = 28 px`, ~12 pt at 2.4x): vertical-trimmed core keeps full
    // horizontal width `[155..1065]` instead of shrinking X by `29 px` on each side.
    let card = Instance {
        radii: [28.0; 4],
        ..opaque_rect(154.0, 300.0, 912.0, 1800.0)
    };
    let core = occluder_opaque_box_max_area(&card).expect("tall rounded card core");
    assert_eq!(core, [155.0, 329.0, 1065.0, 2071.0]);
    let scene = [
        image_inst(160.0, 500.0, 400.0, 300.0, 0.0), // 0: near left edge below top corners -> culled!
        image_inst(160.0, 304.0, 24.0, 24.0, 0.0),   // 1: inside TL rounded corner -> stays visible!
        card,                                        // 2
    ];
    let occ = build(&scene);
    assert_eq!(occ.occluded_by(0), Some(2));
    assert_eq!(occ.occluded_by(1), None);
}
