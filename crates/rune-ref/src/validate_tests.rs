use crate::{
    Atlas, Frame, LayerBudget, MAX_LAYER_DEPTH, MAX_LIVE_LAYER_PIXELS, MAX_TOTAL_LAYER_PIXELS,
    NO_CLIP, Primitive, Scene,
};

fn base_scene(width: u32, height: u32, primitives: Vec<Primitive>) -> Scene {
    Scene {
        width,
        height,
        clear: [0.0, 0.0, 0.0, 1.0],
        primitives,
        atlas: Atlas {
            width: 1,
            height: 1,
            data: vec![0],
        },
    }
}

fn layer_open(node: u32, rect: [f32; 4], alpha: f32) -> Primitive {
    Primitive {
        node,
        source: format!("layer/{node}"),
        rect,
        radii: [0.0; 4],
        fill: [0.0, 0.0, 0.0, alpha],
        border: [0.0; 4],
        params: [0.0, 8.0, 0.0, 0.0],
        uv: [0.0; 4],
        clip: NO_CLIP,
        fade: [0.0; 4],
        fade_origin: None,
        turn: None,
        clip_radii: None,
    }
}

fn affine_layer_open(node: u32, rect: [f32; 4], scale: f32) -> Primitive {
    let mut p = layer_open(node, rect, 1.0);
    p.params[3] = 3.0;
    p.border = [scale, 0.0, 0.0, scale];
    p
}

fn perspective_layer_open(node: u32, rect: [f32; 4], scale: f32) -> Primitive {
    let mut p = layer_open(node, rect, 1.0);
    p.params[3] = 5.0;
    p.border = [scale, 0.0, 0.0, scale];
    p.fill = [0.0, 0.0, 1.0, 1.0];
    p
}

fn layer_close(node: u32) -> Primitive {
    Primitive {
        node,
        source: format!("layer-end/{node}"),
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

fn solid_rect(node: u32, rect: [f32; 4], fill: [f32; 4]) -> Primitive {
    Primitive {
        node,
        source: format!("rect/{node}"),
        rect,
        radii: [0.0; 4],
        fill,
        border: [0.0; 4],
        params: [0.0, 0.0, 0.0, 1.0],
        uv: [0.0; 4],
        clip: NO_CLIP,
        fade: [0.0; 4],
        fade_origin: None,
        turn: None,
        clip_radii: None,
    }
}

/// Builds a `1x1` scene with `depth` nested `dim x dim` affine layers around a single rect.
fn nested_affine_scene(dim: f32, depth: usize) -> Scene {
    let mut primitives = Vec::with_capacity(depth * 2 + 1);
    for i in 0..depth {
        let scale = if i == 0 { 1.0 / dim } else { 1.0 };
        primitives.push(affine_layer_open(i as u32 + 1, [0.0, 0.0, dim, dim], scale));
    }
    primitives.push(solid_rect(99, [0.0, 0.0, dim, dim], [1.0, 0.0, 0.0, 1.0]));
    for i in (0..depth).rev() {
        primitives.push(layer_close(i as u32 + 1));
    }
    base_scene(1, 1, primitives)
}

#[test]
fn validate_rejects_nested_affine_and_perspective_layers_exceeding_live_pixel_budget() {
    assert_eq!(MAX_LIVE_LAYER_PIXELS, 8192 * 8192);
    assert_eq!(MAX_TOTAL_LAYER_PIXELS, 8192 * 8192 * 4);

    // Exact issue scenario: 1x1 viewport, 16 nested 8192x8192 affine layers (33 primitives).
    let repro = nested_affine_scene(8192.0, MAX_LAYER_DEPTH);
    assert_eq!(repro.primitives.len(), 33);
    let err = repro.validate().unwrap_err();
    assert!(
        err.contains("offscreen pixel budget"),
        "expected pixel budget rejection, got: {err}"
    );

    // Boundary: 1 x 8192x8192 (= 64 MiPx) is accepted; 2 nested (= 128 MiPx) is rejected.
    nested_affine_scene(8192.0, 1).validate().unwrap();
    assert!(nested_affine_scene(8192.0, 2).validate().is_err());

    // 16 nested 2048x2048 affine layers (= 16 * 4 MiPx = 64 MiPx) fit the exact live budget.
    nested_affine_scene(2048.0, MAX_LAYER_DEPTH).validate().unwrap();

    // Perspective variant: 2 nested 8192x8192 perspective layers also exceed the live budget.
    let mut persp = vec![
        perspective_layer_open(1, [0.0, 0.0, 8192.0, 8192.0], 1.0 / 8192.0),
        perspective_layer_open(2, [0.0, 0.0, 8192.0, 8192.0], 1.0),
        solid_rect(3, [0.0, 0.0, 8192.0, 8192.0], [1.0, 0.0, 0.0, 1.0]),
        layer_close(2),
        layer_close(1),
    ];
    assert!(base_scene(1, 1, persp.clone()).validate().is_err());
    // Dropping the inner perspective layer brings live pixels back to 64 MiPx.
    persp.remove(3);
    persp.remove(1);
    base_scene(1, 1, persp).validate().unwrap();

    // Non-transformed 4096x4096 viewport: 4 nested opacity layers (= 64 MiPx) pass, 5 (= 80 MiPx) fail.
    let nested_opacity = |depth: usize| {
        let mut prims = Vec::with_capacity(depth * 2 + 1);
        for i in 0..depth {
            prims.push(layer_open(i as u32 + 1, [0.0, 0.0, 4096.0, 4096.0], 0.5));
        }
        prims.push(solid_rect(99, [0.0, 0.0, 4096.0, 4096.0], [1.0, 1.0, 1.0, 1.0]));
        for i in (0..depth).rev() {
            prims.push(layer_close(i as u32 + 1));
        }
        base_scene(4096, 4096, prims)
    };
    nested_opacity(4).validate().unwrap();
    assert!(nested_opacity(5).validate().is_err());
}

#[test]
fn validate_releases_sibling_live_pixels_and_caps_cumulative_churn() {
    let siblings = |count: usize| {
        let mut prims = Vec::with_capacity(count * 3);
        for i in 0..count {
            let id = i as u32 + 1;
            prims.push(affine_layer_open(id, [0.0, 0.0, 8192.0, 8192.0], 1.0 / 8192.0));
            prims.push(solid_rect(100 + id, [0.0, 0.0, 8192.0, 8192.0], [1.0, 0.0, 0.0, 1.0]));
            prims.push(layer_close(id));
        }
        base_scene(1, 1, prims)
    };

    // 4 sequential 8192x8192 siblings = 64 MiPx live peak, 256 MiPx total -> accepted.
    siblings(4).validate().unwrap();
    // 5 sequential 8192x8192 siblings = 320 MiPx total > MAX_TOTAL_LAYER_PIXELS -> rejected.
    let err = siblings(5).validate().unwrap_err();
    assert!(
        err.contains("offscreen pixel budget"),
        "expected cumulative budget rejection, got: {err}"
    );
}

#[test]
fn inline_layers_do_not_consume_offscreen_pixel_budget() {
    // 15 nested inline layers wrapping a single 8192x8192 affine layer stay at 64 MiPx.
    let mut prims = Vec::new();
    for i in 0..(MAX_LAYER_DEPTH - 1) {
        prims.push(layer_open(i as u32 + 1, [0.0, 0.0, 1.0, 1.0], 1.0));
    }
    prims.push(affine_layer_open(16, [0.0, 0.0, 8192.0, 8192.0], 1.0 / 8192.0));
    prims.push(solid_rect(99, [0.0, 0.0, 8192.0, 8192.0], [1.0, 0.0, 0.0, 1.0]));
    prims.push(layer_close(16));
    for i in (0..(MAX_LAYER_DEPTH - 1)).rev() {
        prims.push(layer_close(i as u32 + 1));
    }
    base_scene(1, 1, prims).validate().unwrap();

    // Empty-scissor inline layer skips nested over-budget layers in validate and render.
    let mut clipped_open = layer_open(1, [0.0, 0.0, 1.0, 1.0], 1.0);
    clipped_open.clip = [10.0, 10.0, 20.0, 20.0];
    let mut skipped = vec![clipped_open];
    skipped.push(affine_layer_open(2, [0.0, 0.0, 8192.0, 8192.0], 1.0 / 8192.0));
    skipped.push(affine_layer_open(3, [0.0, 0.0, 8192.0, 8192.0], 1.0));
    skipped.push(solid_rect(4, [0.0, 0.0, 8192.0, 8192.0], [1.0, 0.0, 0.0, 1.0]));
    skipped.push(layer_close(3));
    skipped.push(layer_close(2));
    skipped.push(layer_close(1));
    let scene = base_scene(1, 1, skipped);
    scene.validate().unwrap();
    let mut frame = Frame::new(1, 1, true);
    frame.render(&scene);
    assert_eq!(frame.rgba, [0, 0, 0, 255]);
    assert_eq!(frame.owners.as_deref(), Some(&[None][..]));
}

#[test]
fn frame_render_skips_over_budget_and_over_depth_layers_on_unvalidated_scenes() {
    // Direct Frame::render on an unvalidated scene: outer 2x2 opacity layer (4 px) + inner
    // 8192x8192 affine layer (scale = 1/4096 maps the 2x2 clip to exact 8192x8192 = 64 MiPx)
    // exceeds MAX_LIVE_LAYER_PIXELS by 4 px, so validate rejects on pixel budget and render
    // allocates only the tiny 2x2 outer buffer while skipping the 8192x8192 inner buffer.
    let mut outer = layer_open(1, [0.0, 0.0, 2.0, 2.0], 0.5);
    outer.clip = [0.0, 0.0, 2.0, 2.0];
    let inner = affine_layer_open(2, [0.0, 0.0, 8192.0, 8192.0], 1.0 / 4096.0);
    let fill = solid_rect(3, [1.0, 1.0, 8190.0, 8190.0], [1.0, 0.0, 0.0, 1.0]);
    // Alone, `inner` is an exact 8192x8192 target (passes per-layer dim and live budget).
    base_scene(2, 2, vec![inner.clone(), fill.clone(), layer_close(2)])
        .validate()
        .unwrap();
    let over_live = base_scene(2, 2, vec![outer, inner, fill, layer_close(2), layer_close(1)]);
    let err = over_live.validate().unwrap_err();
    assert!(
        err.contains("offscreen pixel budget"),
        "expected pixel budget rejection, got: {err}"
    );

    let mut frame = Frame::new(2, 2, true);
    frame.render(&over_live);
    assert!(frame.rgba.chunks_exact(4).all(|px| px == [0, 0, 0, 255]));
    assert!(frame.owners.as_ref().unwrap().iter().all(Option::is_none));

    // Tight custom budget: live cap = 64 px, total cap = 128 px.
    // Three sequential 8x8 (64 px) opacity layers draw the first two and skip the third.
    let mk_tile = |id: u32, x: f32, color: [f32; 4]| {
        let rect = [x, 0.0, 8.0, 8.0];
        let mut open = layer_open(id, rect, 0.5);
        open.clip = [x, 0.0, x + 8.0, 8.0];
        [open, solid_rect(id + 10, rect, color), layer_close(id)]
    };
    let mut prims = Vec::new();
    prims.extend(mk_tile(1, 0.0, [1.0, 0.0, 0.0, 1.0]));
    prims.extend(mk_tile(2, 8.0, [0.0, 1.0, 0.0, 1.0]));
    prims.extend(mk_tile(3, 16.0, [0.0, 0.0, 1.0, 1.0]));
    let siblings = base_scene(24, 8, prims);

    let mut tight = Frame::new(24, 8, true);
    let mut budget = LayerBudget::with_limits(64, 128);
    tight.render_with_budget(&siblings, &mut budget);
    let px = |x: usize| &tight.rgba[(4 * 24 + x) * 4..(4 * 24 + x) * 4 + 4];
    assert!(px(4)[0] > 180, "first tile within budget must draw: {:?}", px(4));
    assert!(px(12)[1] > 180, "second tile within total budget must draw: {:?}", px(12));
    assert_eq!(px(20), &[0, 0, 0, 255], "third tile over total budget must be skipped");
    assert_eq!(budget.live_pixels(), 0);
    assert_eq!(budget.total_pixels(), 128);

    // Tight custom budget with nested 8x8 layers: outer draws, inner is skipped due to live cap.
    let mut nested_outer = layer_open(1, [0.0, 0.0, 8.0, 8.0], 0.5);
    nested_outer.clip = [0.0, 0.0, 8.0, 8.0];
    let mut nested_inner = layer_open(2, [0.0, 0.0, 8.0, 8.0], 0.5);
    nested_inner.clip = [0.0, 0.0, 8.0, 8.0];
    let nested_scene = base_scene(
        8,
        8,
        vec![
            nested_outer,
            solid_rect(10, [0.0, 0.0, 8.0, 8.0], [1.0, 0.0, 0.0, 1.0]),
            nested_inner,
            solid_rect(11, [0.0, 0.0, 8.0, 8.0], [0.0, 1.0, 0.0, 1.0]),
            layer_close(2),
            layer_close(1),
        ],
    );
    let mut nested_frame = Frame::new(8, 8, true);
    let mut nested_budget = LayerBudget::with_limits(64, 128);
    nested_frame.render_with_budget(&nested_scene, &mut nested_budget);
    let center = &nested_frame.rgba[(4 * 8 + 4) * 4..(4 * 8 + 4) * 4 + 4];
    assert!(center[0] > 180 && center[1] == 0, "outer drew red, inner green skipped: {center:?}");
    assert_eq!(nested_budget.live_pixels(), 0);
    assert_eq!(nested_budget.total_pixels(), 64);

    // Unvalidated scene exceeding MAX_LAYER_DEPTH skips deeper layers cleanly without recursing.
    let mut deep = Vec::new();
    for i in 0..(MAX_LAYER_DEPTH + 4) {
        deep.push(layer_open(i as u32 + 1, [0.0, 0.0, 4.0, 4.0], 1.0));
    }
    deep.push(solid_rect(99, [0.0, 0.0, 4.0, 4.0], [1.0, 1.0, 1.0, 1.0]));
    for i in (0..(MAX_LAYER_DEPTH + 4)).rev() {
        deep.push(layer_close(i as u32 + 1));
    }
    let deep_scene = base_scene(4, 4, deep);
    assert!(deep_scene.validate().is_err());
    let mut deep_frame = Frame::new(4, 4, false);
    deep_frame.render(&deep_scene);
    assert!(deep_frame.rgba.chunks_exact(4).all(|px| px == [0, 0, 0, 255]));
}
