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
