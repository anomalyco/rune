use crate::{Atlas, Frame, NO_CLIP, Primitive, Scene, UnsupportedReason, blame_pixel, generate};

fn rect_prim(node: u32, source: &str, rect: [f32; 4], fill: [f32; 4]) -> Primitive {
    Primitive {
        node,
        source: source.into(),
        rect,
        radii: [0.0; 4],
        fill,
        border: [0.0; 4],
        params: [0.0, 0.0, 0.0, 0.0],
        uv: [0.0; 4],
        clip: NO_CLIP,
        fade: [0.0; 4],
        fade_origin: None,
        turn: None,
        clip_radii: None,
    }
}

fn layer_open(node: u32, clip: [f32; 4], alpha: f32, blur: f32) -> Primitive {
    Primitive {
        node,
        source: "layer_open".into(),
        rect: [0.0; 4],
        radii: [0.0; 4],
        fill: [alpha, alpha, alpha, alpha],
        border: [0.0; 4],
        params: [0.0, 8.0, blur, 0.0],
        uv: [0.0; 4],
        clip,
        fade: [0.0; 4],
        fade_origin: None,
        turn: None,
        clip_radii: None,
    }
}

fn layer_close(node: u32) -> Primitive {
    Primitive {
        node,
        source: "layer_close".into(),
        rect: [0.0; 4],
        radii: [0.0; 4],
        fill: [0.0; 4],
        border: [0.0; 4],
        params: [0.0, 9.0, 0.0, 0.0],
        uv: [0.0; 4],
        clip: NO_CLIP,
        fade: [0.0; 4],
        fade_origin: None,
        turn: None,
        clip_radii: None,
    }
}

fn tiny_atlas() -> Atlas {
    // 4x4 atlas with a translucent pixel at (0,0) and opaque pixel at (1,0).
    let mut data = vec![0u8; 16];
    data[0] = 64;
    data[1] = 255;
    Atlas {
        width: 4,
        height: 4,
        data,
    }
}

#[test]
fn blame_pixel_matches_full_frame_owners_and_rgba_on_flat_seeded_scenes() {
    for seed in 0..4u64 {
        let mut scene = generate::seeded(seed, 10);
        // Filter out non-inline layers if `generate::seeded` emitted any; keep flat primitives.
        scene
            .primitives
            .retain(|p| p.params[1] != 8.0 && p.params[1] != 9.0 && p.params[1] != 12.0);
        scene.validate().expect("valid flat scene");

        let mut frame = Frame::new(scene.width, scene.height, true);
        frame.render(&scene);
        let owners = frame.owners.as_ref().expect("owners enabled");

        for y in (0..scene.height).step_by(3) {
            for x in (0..scene.width).step_by(3) {
                let attr = blame_pixel(&scene, x, y);
                assert!(attr.in_bounds);
                assert!(
                    attr.complete,
                    "seed={seed} ({x},{y}) unexpected unsupported: {:?}",
                    attr.unsupported
                );
                let idx = (y * scene.width + x) as usize;
                assert_eq!(
                    attr.last_contributor.as_ref().map(|c| c.index),
                    owners[idx],
                    "owner mismatch at seed={seed} ({x},{y})"
                );
                let expected_px = &frame.rgba[idx * 4..idx * 4 + 4];
                assert_eq!(
                    &attr.resolved_rgba[..],
                    expected_px,
                    "rgba mismatch at seed={seed} ({x},{y})"
                );
            }
        }
    }
}

#[test]
fn blame_pixel_matches_frame_owners_with_inline_scissor_layers() {
    let scene = Scene {
        width: 32,
        height: 32,
        clear: [0.0, 0.0, 0.0, 1.0],
        primitives: vec![
            rect_prim(1, "bg", [0.0, 0.0, 32.0, 32.0], [0.2, 0.2, 0.2, 1.0]),
            layer_open(2, [8.0, 8.0, 20.0, 20.0], 1.0, 0.0),
            rect_prim(
                3,
                "clipped_red",
                [0.0, 0.0, 32.0, 32.0],
                [0.8, 0.1, 0.1, 1.0],
            ),
            layer_close(2),
        ],
        atlas: tiny_atlas(),
    };
    scene.validate().expect("valid inline scissor scene");
    let mut frame = Frame::new(32, 32, true);
    frame.render(&scene);
    let owners = frame.owners.as_ref().unwrap();

    for y in 0..32 {
        for x in 0..32 {
            let attr = scene.blame_pixel(x, y);
            assert!(attr.complete);
            let at = (y * 32 + x) as usize;
            assert_eq!(attr.last_contributor.map(|c| c.index), owners[at]);
        }
    }
}

#[test]
fn blame_pixel_reports_multiple_contributors_translucent_top_and_truncation() {
    let mut glyph = rect_prim(2, "glyph_edge", [4.0, 4.0, 2.0, 1.0], [1.0, 1.0, 1.0, 1.0]);
    glyph.params = [0.0, 2.0, 0.0, 1.0];
    glyph.uv = [0.0, 0.0, 0.0, 0.0];

    let scene = Scene {
        width: 16,
        height: 16,
        clear: [0.0, 0.0, 0.0, 1.0],
        primitives: vec![
            rect_prim(1, "bg", [0.0, 0.0, 16.0, 16.0], [0.1, 0.2, 0.3, 1.0]),
            glyph,
        ],
        atlas: tiny_atlas(),
    };
    scene.validate().unwrap();
    let edge = scene.blame_pixel(4, 4);
    assert!(edge.complete);
    assert_eq!(edge.total_contributors, 2);
    assert_eq!(edge.contributors.len(), 2);
    assert_eq!(edge.contributors[0].node, 1);
    assert_eq!(edge.contributors[1].node, 2);
    assert!(
        edge.translucent_top,
        "antialiased glyph edge must flag translucent_top"
    );

    // 10 stacked quads with max_contributors = 3 keeps topmost 3 and flags truncation.
    let stack = Scene {
        width: 8,
        height: 8,
        clear: [0.0; 4],
        primitives: (0..10u32)
            .map(|i| rect_prim(i + 1, "layer", [0.0, 0.0, 8.0, 8.0], [0.1, 0.1, 0.1, 0.5]))
            .collect(),
        atlas: tiny_atlas(),
    };
    let capped = stack.blame_pixel_with_limit(2, 2, 3);
    assert_eq!(capped.total_contributors, 10);
    assert_eq!(capped.contributors.len(), 3);
    assert!(capped.contributors_truncated);
    assert_eq!(capped.dropped_contributors, 7);
    assert_eq!(
        capped
            .contributors
            .iter()
            .map(|c| c.index)
            .collect::<Vec<_>>(),
        vec![7, 8, 9]
    );
    assert_eq!(capped.last_contributor.unwrap().index, 9);

    // Zero-limit still reports exact last_contributor without storing list items.
    let zero_cap = stack.blame_pixel_with_limit(2, 2, 0);
    assert_eq!(zero_cap.contributors.len(), 0);
    assert!(zero_cap.contributors_truncated);
    assert_eq!(zero_cap.dropped_contributors, 10);
    assert_eq!(zero_cap.last_contributor.unwrap().index, 9);
}

#[test]
fn blame_pixel_explicitly_flags_blur_image_and_custom_shader_without_full_buffer() {
    let mut img = rect_prim(10, "avatar", [10.0, 10.0, 20.0, 20.0], [1.0; 4]);
    img.params[1] = 7.0;
    let mut backdrop = rect_prim(11, "frosted", [10.0, 10.0, 20.0, 20.0], [1.0; 4]);
    backdrop.params[1] = 13.0;
    let mut shader_slot = rect_prim(12, "custom_fx", [10.0, 10.0, 20.0, 20.0], [0.0; 4]);
    shader_slot.params[1] = 12.0;
    let mut conic = rect_prim(13, "wheel", [10.0, 10.0, 20.0, 20.0], [1.0; 4]);
    conic.params[1] = 11.0;
    conic.uv[2] = -1.0;

    // 4K viewport: succeeds instantly with no 126.56 MiB owner buffer allocated!
    let scene = Scene {
        width: 3840,
        height: 2160,
        clear: [0.0, 0.0, 0.0, 1.0],
        primitives: vec![
            rect_prim(1, "bg", [0.0, 0.0, 3840.0, 2160.0], [0.05, 0.05, 0.05, 1.0]),
            img,
            backdrop,
            shader_slot,
            conic,
            layer_open(14, NO_CLIP, 1.0, 4.0),
            rect_prim(
                15,
                "inside_blur",
                [10.0, 10.0, 20.0, 20.0],
                [0.9, 0.0, 0.0, 1.0],
            ),
            layer_close(14),
        ],
        atlas: tiny_atlas(),
    };

    let hit = scene.blame_pixel(15, 15);
    assert!(hit.in_bounds);
    assert!(
        !hit.complete,
        "unsupported primitives must mark attribution incomplete"
    );
    let reasons: Vec<UnsupportedReason> = hit.unsupported.iter().map(|u| u.reason).collect();
    assert!(reasons.contains(&UnsupportedReason::Image));
    assert!(reasons.contains(&UnsupportedReason::BackdropBlur));
    assert!(reasons.contains(&UnsupportedReason::CustomShader));
    assert!(reasons.contains(&UnsupportedReason::ConicGradient));
    assert!(reasons.contains(&UnsupportedReason::LayerBlur));
    // Child inside blurred layer was skipped rather than misattributed as a flat draw.
    assert_eq!(hit.last_contributor.unwrap().node, 1);

    // Out-of-bounds pixel returns cleanly with in_bounds = false.
    let oob = scene.blame_pixel(3840, 0);
    assert!(!oob.in_bounds);
    assert!(!oob.complete);
    assert!(oob.last_contributor.is_none());
}

#[test]
fn blame_pixel_skips_off_pixel_blurred_and_transformed_layers() {
    let mut rotated = layer_open(20, NO_CLIP, 1.0, 0.0);
    rotated.turn = Some([0.3, 900.0, 900.0]);
    let scene = Scene {
        width: 1024,
        height: 1024,
        clear: [0.0, 0.0, 0.0, 1.0],
        primitives: vec![
            rect_prim(1, "bg", [0.0, 0.0, 1024.0, 1024.0], [0.1, 0.1, 0.1, 1.0]),
            layer_open(10, NO_CLIP, 1.0, 4.0),
            rect_prim(
                11,
                "far_blur",
                [500.0, 500.0, 40.0, 40.0],
                [0.8, 0.2, 0.2, 1.0],
            ),
            layer_close(10),
            rotated,
            rect_prim(
                21,
                "far_rot",
                [880.0, 880.0, 40.0, 40.0],
                [0.2, 0.8, 0.2, 1.0],
            ),
            layer_close(20),
        ],
        atlas: tiny_atlas(),
    };

    // Unrelated pixel (10, 10) stays complete with zero false unsupported flags.
    let clean = scene.blame_pixel(10, 10);
    assert!(
        clean.complete,
        "off-pixel layers should not taint (10,10): {:?}",
        clean.unsupported
    );
    assert_eq!(clean.last_contributor.unwrap().node, 1);

    // On-pixel hits still flag LayerBlur and TransformedLayer accurately.
    let on_blur = scene.blame_pixel(520, 520);
    assert!(!on_blur.complete);
    assert_eq!(on_blur.unsupported[0].reason, UnsupportedReason::LayerBlur);

    let on_rot = scene.blame_pixel(900, 900);
    assert!(!on_rot.complete);
    assert_eq!(
        on_rot.unsupported[0].reason,
        UnsupportedReason::TransformedLayer
    );
}

#[test]
fn blame_pixel_keeps_inline_depth_synced_on_non_finite_layer_delimiters() {
    // 1. Non-finite layer open inside a valid inline layer skips its matching close instead of
    //    letting the inner close pop the outer inline depth.
    let mut bad_open = layer_open(2, NO_CLIP, 1.0, 0.0);
    bad_open.fill[0] = f32::NAN;
    let scene_open = Scene {
        width: 32,
        height: 32,
        clear: [0.0; 4],
        primitives: vec![
            layer_open(1, [0.0, 0.0, 32.0, 32.0], 1.0, 0.0),
            bad_open,
            rect_prim(3, "skipped_child", [0.0, 0.0, 32.0, 32.0], [1.0, 0.0, 0.0, 1.0]),
            layer_close(2),
            rect_prim(4, "after_inner", [0.0, 0.0, 32.0, 32.0], [0.0, 1.0, 0.0, 1.0]),
            layer_close(1),
        ],
        atlas: tiny_atlas(),
    };
    let attr = scene_open.blame_pixel(8, 8);
    assert!(!attr.complete);
    assert_eq!(attr.unsupported.len(), 1);
    assert_eq!(attr.unsupported[0].reason, UnsupportedReason::NonFinitePrimitive);
    assert_eq!(attr.unsupported[0].kind, 8);
    assert_eq!(attr.total_contributors, 1);
    assert_eq!(attr.last_contributor.unwrap().node, 4);

    // 2. Non-finite layer close still decrements the open inline depth without UnbalancedLayer.
    let mut bad_close = layer_close(1);
    bad_close.rect[0] = f32::NAN;
    let scene_close = Scene {
        width: 32,
        height: 32,
        clear: [0.0; 4],
        primitives: vec![
            layer_open(1, [0.0, 0.0, 16.0, 16.0], 1.0, 0.0),
            rect_prim(2, "inside", [0.0, 0.0, 16.0, 16.0], [0.2, 0.2, 0.2, 1.0]),
            bad_close.clone(),
            rect_prim(3, "outside", [0.0, 0.0, 32.0, 32.0], [0.0, 0.0, 1.0, 1.0]),
        ],
        atlas: tiny_atlas(),
    };
    let attr_close = scene_close.blame_pixel(8, 8);
    assert!(!attr_close.complete);
    assert_eq!(attr_close.unsupported.len(), 1);
    assert_eq!(attr_close.unsupported[0].reason, UnsupportedReason::NonFinitePrimitive);
    assert_eq!(attr_close.unsupported[0].kind, 9);
    assert_eq!(attr_close.total_contributors, 2);

    // 3. Unclosed non-finite layer open records both NonFinitePrimitive and UnbalancedLayer and stops.
    let mut unclosed_open = layer_open(5, NO_CLIP, 1.0, 0.0);
    unclosed_open.clip[0] = f32::INFINITY;
    let scene_unclosed = Scene {
        width: 16,
        height: 16,
        clear: [0.0; 4],
        primitives: vec![
            unclosed_open,
            rect_prim(6, "trailing", [0.0, 0.0, 16.0, 16.0], [1.0; 4]),
        ],
        atlas: tiny_atlas(),
    };
    let attr_unclosed = scene_unclosed.blame_pixel(4, 4);
    assert_eq!(attr_unclosed.total_contributors, 0);
    assert_eq!(attr_unclosed.unsupported.len(), 2);
    assert_eq!(attr_unclosed.unsupported[0].reason, UnsupportedReason::NonFinitePrimitive);
    assert_eq!(attr_unclosed.unsupported[0].kind, 8);
    assert_eq!(attr_unclosed.unsupported[1].reason, UnsupportedReason::UnbalancedLayer);
    assert_eq!(attr_unclosed.unsupported[1].kind, 8);

    // 4. Stray non-finite layer close at depth 0 records both NonFinitePrimitive and UnbalancedLayer.
    let scene_stray = Scene {
        width: 16,
        height: 16,
        clear: [0.0; 4],
        primitives: vec![bad_close],
        atlas: tiny_atlas(),
    };
    let attr_stray = scene_stray.blame_pixel(4, 4);
    assert_eq!(attr_stray.unsupported.len(), 2);
    assert_eq!(attr_stray.unsupported[0].reason, UnsupportedReason::NonFinitePrimitive);
    assert_eq!(attr_stray.unsupported[0].kind, 9);
    assert_eq!(attr_stray.unsupported[1].reason, UnsupportedReason::UnbalancedLayer);
    assert_eq!(attr_stray.unsupported[1].kind, 9);
}

#[test]
fn blame_pixel_rejects_non_finite_shader_output_and_guards_degenerate_uv() {
    let make_scene = |primitives| Scene {
        width: 16,
        height: 16,
        clear: [0.0; 4],
        primitives,
        atlas: tiny_atlas(),
    };

    // Dashed border with zero or negative dash/gap returns 0 coverage instead of NaN.
    for uv in [[0.0, 0.0, 0.0, 0.0], [-2.0, 4.0, 0.0, 0.0], [4.0, -2.0, 0.0, 0.0]] {
        let mut dashed = rect_prim(1, "dash", [0.0, 0.0, 16.0, 16.0], [1.0; 4]);
        dashed.border = [1.0; 4];
        dashed.params = [4.0, 10.0, 0.0, 1.0];
        dashed.uv = uv;
        let attr = make_scene(vec![dashed]).blame_pixel(1, 1);
        assert!(attr.complete);
        assert_eq!(attr.total_contributors, 0);
    }

    // Radial gradient with uv[2] > 0 and uv[3] <= 0 returns transparent instead of dividing by <= 0.
    for uv in [[8.5, 8.5, 4.0, 0.0], [8.5, 8.5, 4.0, -2.0]] {
        let mut radial = rect_prim(2, "radial", [0.0, 0.0, 16.0, 16.0], [1.0; 4]);
        radial.border = [1.0; 4];
        radial.params = [0.0, 11.0, 0.0, 1.0];
        radial.uv = uv;
        let attr = make_scene(vec![radial]).blame_pixel(8, 8);
        assert!(attr.complete);
        assert_eq!(attr.total_contributors, 0);
    }

    // Shadow cutout hole requires both uv[2] > 0 and uv[3] > 0.
    let mut base_shadow = rect_prim(3, "shadow", [0.0, 0.0, 16.0, 16.0], [0.5, 0.5, 0.5, 1.0]);
    base_shadow.params = [0.0, 1.0, 2.0, 0.0];
    let expected = make_scene(vec![base_shadow.clone()]).blame_pixel(8, 8);
    assert_eq!(expected.total_contributors, 1);
    for uv in [[2.0, 2.0, 8.0, 0.0], [2.0, 2.0, 8.0, -4.0]] {
        let mut shadow = base_shadow.clone();
        shadow.uv = uv;
        let attr = make_scene(vec![shadow]).blame_pixel(8, 8);
        assert!(attr.complete);
        assert_eq!(attr.resolved_rgba, expected.resolved_rgba);
        assert_eq!(attr.contributors[0].premul_rgba, expected.contributors[0].premul_rgba);
    }

    // Finite inputs that overflow shader output to +Inf are recorded as NonFinitePrimitive
    // instead of poisoning contributor JSON with non-finite floats.
    let mut overflow = rect_prim(4, "overflow", [0.0, 0.0, 16.0, 16.0], [f32::MAX, 0.0, 0.0, 1.0]);
    overflow.border = [f32::MAX, 0.0, 0.0, 0.0];
    overflow.params = [16.0, 0.0, 0.0, 1.0];
    let attr = make_scene(vec![overflow]).blame_pixel(8, 8);
    assert!(!attr.complete);
    assert_eq!(attr.total_contributors, 0);
    assert!(attr.contributors.is_empty());
    assert_eq!(attr.unsupported.len(), 1);
    assert_eq!(attr.unsupported[0].reason, UnsupportedReason::NonFinitePrimitive);
    assert_eq!(attr.unsupported[0].kind, 0);
    let encoded = crate::json::to_string(&attr).expect("attribution JSON must serialize");
    assert!(!encoded.contains("NaN") && !encoded.contains("Infinity"));
    assert!(rune_json::parse(&encoded).is_ok());

    // Atlas::load uses checked arithmetic and out-of-range glyph UVs stay silent.
    let huge_atlas = Atlas {
        width: u32::MAX,
        height: u32::MAX,
        data: vec![255],
    };
    assert_eq!(huge_atlas.load(0, 0), 1.0);
    assert_eq!(huge_atlas.load(-1, 0), 0.0);
    assert_eq!(huge_atlas.load(i32::MAX, i32::MAX), 0.0);
    let mut glyph = rect_prim(5, "glyph", [0.0, 0.0, 8.0, 8.0], [1.0; 4]);
    glyph.params = [0.0, 2.0, 0.0, 1.0];
    glyph.uv = [3e9, 3e9, 4.0, 4.0];
    let glyph_attr = make_scene(vec![glyph]).blame_pixel(2, 2);
    assert!(glyph_attr.complete);
    assert_eq!(glyph_attr.total_contributors, 0);
}

#[test]
fn blame_pixel_tracks_off_viewport_blurred_layer_growth_and_huge_target_edges() {
    // Off-viewport shadow grows by 1 + 3 * 5 = 16 px (right edge -20 -> -4), then the layer
    // blur pad (1 + 3 * 2 = 7 px) reaches x = 3.0, covering pixel (1, 20) (center 1.5).
    let mut shadow = rect_prim(11, "offscreen_shadow", [-30.0, 10.0, 10.0, 20.0], [1.0; 4]);
    shadow.params = [0.0, 1.0, 5.0, 0.0];
    let blur_scene = Scene {
        width: 64,
        height: 64,
        clear: [0.0; 4],
        primitives: vec![layer_open(10, NO_CLIP, 1.0, 2.0), shadow, layer_close(10)],
        atlas: tiny_atlas(),
    };
    let hit = blur_scene.blame_pixel(1, 20);
    assert!(!hit.complete);
    assert_eq!(hit.unsupported.len(), 1);
    assert_eq!(hit.unsupported[0].reason, UnsupportedReason::LayerBlur);
    assert!(blur_scene.blame_pixel(20, 20).complete);

    // Nested layer delimiters (kinds 8 and 9) and empty-clipped children do not trigger a hit.
    let mut clipped_empty = rect_prim(22, "empty", [0.0, 0.0, 10.0, 10.0], [1.0; 4]);
    clipped_empty.clip = [0.0; 4];
    let empty_blur = Scene {
        width: 64,
        height: 64,
        clear: [0.0; 4],
        primitives: vec![
            layer_open(20, NO_CLIP, 1.0, 2.0),
            layer_open(21, NO_CLIP, 1.0, 0.0),
            layer_close(21),
            clipped_empty,
            layer_close(20),
        ],
        atlas: tiny_atlas(),
    };
    assert!(empty_blur.blame_pixel(1, 1).complete);

    // Visible affine layer beyond i32::MAX still projects via exact f32 target_edges.
    let mut affine_open = layer_open(30, NO_CLIP, 1.0, 0.0);
    affine_open.params[3] = 3.0;
    affine_open.border = [1e-8, 0.0, 0.0, 1.0];
    let mut far_child = rect_prim(31, "far_child", [3_000_000_000.0, 10.0, 200_000_000.0, 20.0], [1.0; 4]);
    far_child.clip = [-4e9, -4e9, 4e9, 4e9];
    let affine_scene = Scene {
        width: 64,
        height: 64,
        clear: [0.0; 4],
        primitives: vec![affine_open, far_child, layer_close(30)],
        atlas: tiny_atlas(),
    };
    let affine_hit = affine_scene.blame_pixel(31, 20);
    assert!(!affine_hit.complete);
    assert_eq!(affine_hit.unsupported.len(), 1);
    assert_eq!(affine_hit.unsupported[0].reason, UnsupportedReason::TransformedLayer);
    assert!(affine_scene.blame_pixel(21, 20).complete);
}

#[test]
fn blame_pixel_off_viewport_blur_respects_nested_layer_clips() {
    let make_scene = |primitives| Scene {
        width: 64,
        height: 64,
        clear: [0.0; 4],
        primitives,
        atlas: tiny_atlas(),
    };

    // A visible rect inside a completely clipped nested layer must not trigger a false LayerBlur.
    let empty_nested = make_scene(vec![
        layer_open(1, NO_CLIP, 1.0, 2.0),
        layer_open(2, [0.0; 4], 1.0, 0.0),
        rect_prim(3, "hidden", [0.0, 0.0, 32.0, 32.0], [1.0; 4]),
        layer_close(2),
        layer_close(1),
    ]);
    assert!(empty_nested.blame_pixel(10, 10).complete);

    // Disjoint nested clips yield an empty intersection and skip the inner rect.
    let disjoint = make_scene(vec![
        layer_open(1, NO_CLIP, 1.0, 2.0),
        layer_open(2, [-100.0, -100.0, -50.0, -50.0], 1.0, 0.0),
        layer_open(3, [-10.0, -10.0, 10.0, 10.0], 1.0, 0.0),
        rect_prim(4, "disjoint", [-5.0, 10.0, 10.0, 10.0], [1.0; 4]),
        layer_close(3),
        layer_close(2),
        layer_close(1),
    ]);
    assert!(disjoint.blame_pixel(1, 15).complete);

    // Partial nested clip trims the child away from the viewport; popping restores the outer
    // clip so a subsequent off-viewport sibling within blur reach (pad = 7) still flags LayerBlur.
    let partial = make_scene(vec![
        layer_open(1, NO_CLIP, 1.0, 2.0),
        layer_open(2, [-100.0, -100.0, -50.0, -50.0], 1.0, 0.0),
        rect_prim(3, "trimmed", [-60.0, -60.0, 58.0, 80.0], [1.0; 4]),
        layer_close(2),
        layer_close(1),
    ]);
    assert!(partial.blame_pixel(1, 10).complete);

    let with_sibling = make_scene(vec![
        layer_open(1, NO_CLIP, 1.0, 2.0),
        layer_open(2, [-100.0, -100.0, -50.0, -50.0], 1.0, 0.0),
        rect_prim(3, "trimmed", [-60.0, -60.0, 58.0, 80.0], [1.0; 4]),
        layer_close(2),
        rect_prim(4, "sibling", [-4.0, 10.0, 2.0, 20.0], [1.0; 4]),
        layer_close(1),
    ]);
    let sib_hit = with_sibling.blame_pixel(1, 20);
    assert!(!sib_hit.complete);
    assert_eq!(sib_hit.unsupported[0].reason, UnsupportedReason::LayerBlur);

    // Nested transformed layer with a finite parent-space clip is bounded conservatively by that
    // clip rather than intersecting its local-space child with the parent-space clip.
    let mut rotated = layer_open(2, [-10.0, 0.0, 0.0, 40.0], 1.0, 0.0);
    rotated.turn = Some([std::f32::consts::FRAC_PI_2, -10.0, 20.0]);
    let nested_rot = make_scene(vec![
        layer_open(1, NO_CLIP, 1.0, 2.0),
        rotated,
        rect_prim(3, "local_child", [-20.0, 10.0, 10.0, 10.0], [1.0; 4]),
        layer_close(2),
        layer_close(1),
    ]);
    let rot_hit = nested_rot.blame_pixel(1, 15);
    assert!(!rot_hit.complete);
    assert_eq!(rot_hit.unsupported[0].reason, UnsupportedReason::LayerBlur);
    assert!(nested_rot.blame_pixel(40, 15).complete);
}

#[test]
fn blame_pixel_off_viewport_blur_skips_non_finite_nested_layers() {
    let make_scene = |primitives| Scene {
        width: 64,
        height: 64,
        clear: [0.0; 4],
        primitives,
        atlas: tiny_atlas(),
    };

    // Non-finite nested layer open is skipped together with its subtree (no false LayerBlur).
    for mutate in [0usize, 1] {
        let mut bad_open = layer_open(2, NO_CLIP, 1.0, 0.0);
        if mutate == 0 {
            bad_open.fill[0] = f32::NAN;
        } else {
            bad_open.clip[0] = f32::NAN;
        }
        let scene = make_scene(vec![
            layer_open(1, NO_CLIP, 1.0, 2.0),
            bad_open,
            rect_prim(3, "inside_bad", [0.0, 0.0, 32.0, 32.0], [1.0; 4]),
            layer_close(2),
            layer_close(1),
        ]);
        assert!(scene.blame_pixel(10, 10).complete, "mutate={mutate}");
    }

    // Non-finite leaf inside an empty-clipped nested layer is skipped with its enclosing layer.
    let bad_leaf = rect_prim(3, "nan_leaf", [f32::NAN, 0.0, 10.0, 10.0], [1.0; 4]);
    let clipped_bad = make_scene(vec![
        layer_open(1, NO_CLIP, 1.0, 2.0),
        layer_open(2, [0.0; 4], 1.0, 0.0),
        bad_leaf.clone(),
        layer_close(2),
        layer_close(1),
    ]);
    assert!(clipped_bad.blame_pixel(10, 10).complete);

    // Non-finite leaf inside a far finite nested clip stays bounded by that clip.
    let far_clipped_bad = make_scene(vec![
        layer_open(1, NO_CLIP, 1.0, 2.0),
        layer_open(2, [-100.0, -100.0, -50.0, -50.0], 1.0, 0.0),
        bad_leaf.clone(),
        layer_close(2),
        layer_close(1),
    ]);
    assert!(far_clipped_bad.blame_pixel(10, 10).complete);

    // Reachable unclipped non-finite leaf conservatively reports LayerBlur.
    let unclipped_bad = make_scene(vec![
        layer_open(1, NO_CLIP, 1.0, 2.0),
        bad_leaf,
        layer_close(1),
    ]);
    let hit = unclipped_bad.blame_pixel(10, 10);
    assert!(!hit.complete);
    assert_eq!(hit.unsupported[0].reason, UnsupportedReason::LayerBlur);

    // Non-finite nested close still pops the enclosing clip without falsely flagging empty scopes,
    // and leaves a subsequent reachable sibling able to flag LayerBlur.
    let mut bad_close = layer_close(2);
    bad_close.rect[0] = f32::NAN;
    let close_only = make_scene(vec![
        layer_open(1, NO_CLIP, 1.0, 2.0),
        layer_open(2, [-100.0, -100.0, -50.0, -50.0], 1.0, 0.0),
        bad_close.clone(),
        layer_close(1),
    ]);
    assert!(close_only.blame_pixel(1, 20).complete);

    let close_then_sibling = make_scene(vec![
        layer_open(1, NO_CLIP, 1.0, 2.0),
        layer_open(2, [-100.0, -100.0, -50.0, -50.0], 1.0, 0.0),
        bad_close,
        rect_prim(4, "sibling", [-4.0, 10.0, 2.0, 20.0], [1.0; 4]),
        layer_close(1),
    ]);
    let sib_hit = close_then_sibling.blame_pixel(1, 20);
    assert!(!sib_hit.complete);
    assert_eq!(sib_hit.unsupported[0].reason, UnsupportedReason::LayerBlur);
}

#[test]
fn blame_pixel_ignores_negative_rect_dimensions_and_negative_sigma() {
    let make_scene = |primitives| Scene {
        width: 16,
        height: 16,
        clear: [0.0; 4],
        primitives,
        atlas: tiny_atlas(),
    };

    // Negative rect[3] shadow previously panicked in f32::clamp(lo > hi) inside sdf::shadow.
    let mut neg_h_shadow = rect_prim(1, "neg_h_shadow", [0.0, 0.0, 10.0, -2.0], [1.0; 4]);
    neg_h_shadow.params = [0.0, 1.0, 10.0, 1.0];
    let attr = make_scene(vec![neg_h_shadow]).blame_pixel(0, 0);
    assert!(attr.complete);
    assert_eq!(attr.total_contributors, 0);

    // Negative rect[2] and negative sigma shadows are also skipped cleanly.
    let mut neg_w_shadow = rect_prim(2, "neg_w_shadow", [0.0, 0.0, -10.0, 4.0], [1.0; 4]);
    neg_w_shadow.params = [0.0, 1.0, 10.0, 1.0];
    let attr = make_scene(vec![neg_w_shadow]).blame_pixel(0, 0);
    assert!(attr.complete);
    assert_eq!(attr.total_contributors, 0);

    let mut neg_sigma_shadow = rect_prim(3, "neg_sigma", [0.0, 0.0, 10.0, 10.0], [1.0; 4]);
    neg_sigma_shadow.params = [0.0, 1.0, -5.0, 1.0];
    let attr = make_scene(vec![neg_sigma_shadow]).blame_pixel(5, 5);
    assert!(attr.complete);
    assert_eq!(attr.total_contributors, 0);

    // Slanted kind 0 and kind 11 with negative rect[2] previously panicked in sdf::sd_slanted.
    let mut neg_slanted_rect = rect_prim(4, "neg_slanted_rect", [0.0, 0.0, -4.0, 10.0], [1.0; 4]);
    neg_slanted_rect.params = [0.0, 0.0, 5.0, 1.0];
    neg_slanted_rect.uv = [0.5, 0.0, 0.0, -1.0];
    let attr = make_scene(vec![neg_slanted_rect]).blame_pixel(0, 5);
    assert!(attr.complete);
    assert_eq!(attr.total_contributors, 0);

    let mut neg_slanted_grad = rect_prim(5, "neg_slanted_grad", [0.0, 0.0, -4.0, 10.0], [1.0; 4]);
    neg_slanted_grad.border = [0.0, 0.0, 1.0, 1.0];
    neg_slanted_grad.params = [0.0, 11.0, 5.0, 1.0];
    neg_slanted_grad.uv = [0.1, 0.0, 0.0, 0.5];
    let attr = make_scene(vec![neg_slanted_grad]).blame_pixel(0, 5);
    assert!(attr.complete);
    assert_eq!(attr.total_contributors, 0);

    // Valid shadow and valid slanted rect continue to contribute as before.
    let mut ok_shadow = rect_prim(6, "ok_shadow", [2.0, 2.0, 10.0, 10.0], [0.5, 0.5, 0.5, 1.0]);
    ok_shadow.params = [0.0, 1.0, 2.0, 1.0];
    let attr = make_scene(vec![ok_shadow]).blame_pixel(7, 7);
    assert!(attr.complete);
    assert_eq!(attr.total_contributors, 1);

    let mut ok_slanted = rect_prim(7, "ok_slanted", [2.0, 2.0, 10.0, 8.0], [1.0, 0.0, 0.0, 1.0]);
    ok_slanted.params = [0.0, 0.0, 0.0, 1.0];
    ok_slanted.uv = [0.5, 0.0, 0.0, -1.0];
    let attr = make_scene(vec![ok_slanted]).blame_pixel(7, 6);
    assert!(attr.complete);
    assert_eq!(attr.total_contributors, 1);
}

#[test]
fn blame_pixel_bounds_deeply_nested_non_inline_and_blurred_layers() {
    let build_nested = |outer: Primitive, depth: usize, leaf: Option<Primitive>| {
        let mut primitives = Vec::with_capacity(depth * 2 + 3);
        primitives.push(outer);
        for i in 0..depth {
            primitives.push(layer_open(10 + i as u32, NO_CLIP, 1.0, 0.0));
        }
        if let Some(p) = leaf {
            primitives.push(p);
        }
        for i in (0..depth).rev() {
            primitives.push(layer_close(10 + i as u32));
        }
        primitives.push(layer_close(1));
        Scene {
            width: 64,
            height: 64,
            clear: [0.0; 4],
            primitives,
            atlas: tiny_atlas(),
        }
    };

    let depth = 4096;

    // Deeply nested layers inside a non-inline (alpha = 0.5) outer layer must not overflow
    // the stack and still localize hits via the iterative fallback bounds.
    let isolated = build_nested(
        layer_open(1, NO_CLIP, 0.5, 0.0),
        depth,
        Some(rect_prim(9999, "leaf", [0.0, 0.0, 8.0, 8.0], [1.0; 4])),
    );
    let hit = isolated.blame_pixel(2, 2);
    assert!(!hit.complete);
    assert_eq!(hit.unsupported.len(), 1);
    assert_eq!(hit.unsupported[0].reason, UnsupportedReason::IsolatedLayer);
    assert!(isolated.blame_pixel(30, 30).complete);

    // Deeply nested layers inside a blurred outer layer must not overflow the stack either.
    let blurred = build_nested(
        layer_open(1, NO_CLIP, 1.0, 2.0),
        depth,
        Some(rect_prim(9999, "leaf", [0.0, 0.0, 8.0, 8.0], [1.0; 4])),
    );
    let blur_hit = blurred.blame_pixel(2, 2);
    assert!(!blur_hit.complete);
    assert_eq!(blur_hit.unsupported.len(), 1);
    assert_eq!(blur_hit.unsupported[0].reason, UnsupportedReason::LayerBlur);
    assert!(blurred.blame_pixel(40, 40).complete);

    // Deeply nested cached layer with an explicit rect still flags IsolatedLayer on hit pixels.
    let mut cached_leaf = layer_open(9998, NO_CLIP, 1.0, 0.0);
    cached_leaf.rect = [0.0, 0.0, 8.0, 8.0];
    cached_leaf.params[3] = 1.0;
    let mut cached_prims = Vec::with_capacity(depth * 2 + 4);
    cached_prims.push(layer_open(1, NO_CLIP, 0.5, 0.0));
    for i in 0..depth {
        cached_prims.push(layer_open(10 + i as u32, NO_CLIP, 1.0, 0.0));
    }
    cached_prims.push(cached_leaf);
    cached_prims.push(layer_close(9998));
    for i in (0..depth).rev() {
        cached_prims.push(layer_close(10 + i as u32));
    }
    cached_prims.push(layer_close(1));
    let cached_scene = Scene {
        width: 64,
        height: 64,
        clear: [0.0; 4],
        primitives: cached_prims,
        atlas: tiny_atlas(),
    };
    let cached_hit = cached_scene.blame_pixel(2, 2);
    assert!(!cached_hit.complete);
    assert_eq!(cached_hit.unsupported[0].reason, UnsupportedReason::IsolatedLayer);
    assert!(cached_scene.blame_pixel(30, 30).complete);

    // Deeply nested empty layers do not taint the pixel.
    let empty = build_nested(layer_open(1, NO_CLIP, 0.5, 0.0), depth, None);
    assert!(empty.blame_pixel(2, 2).complete);
}
