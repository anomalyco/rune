use super::{LayerCtx, plan_scope, primitive_layer_bounds};
use crate::{NO_CLIP, Primitive};

fn prim(kind: f32, p0: f32, p2: f32) -> Primitive {
    Primitive {
        node: 0,
        source: String::new(),
        rect: [20.0, 30.0, 40.0, 50.0],
        radii: [0.0; 4],
        fill: [1.0; 4],
        border: [0.0; 4],
        params: [p0, kind, p2, 0.0],
        uv: [0.0; 4],
        clip: NO_CLIP,
        fade: [0.0; 4],
        fade_origin: None,
        turn: None,
        clip_radii: None,
    }
}

#[test]
fn non_image_non_backdrop_layer_bounds_stay_unchanged() {
    // Rect: 1 + 2 * params[2]
    assert_eq!(primitive_layer_bounds(&prim(0.0, 0.0, 3.0)), [13.0, 23.0, 67.0, 87.0]);
    // Shadow: 1 + 3 * params[2]
    assert_eq!(primitive_layer_bounds(&prim(1.0, 0.0, 4.0)), [7.0, 17.0, 73.0, 93.0]);
    // Glyph (unrotated): exact rect
    assert_eq!(primitive_layer_bounds(&prim(2.0, 0.0, 5.0)), [20.0, 30.0, 60.0, 80.0]);
    // Inset, Segment, Triangle: flat 1 px
    for kind in [3.0, 5.0, 6.0] {
        assert_eq!(primitive_layer_bounds(&prim(kind, 0.0, 9.0)), [19.0, 29.0, 61.0, 81.0], "kind {kind}");
    }
    // Gradient, Dashed, Radial: 1 + 2 * params[2]
    for kind in [4.0, 10.0, 11.0] {
        assert_eq!(primitive_layer_bounds(&prim(kind, 0.0, 2.5)), [14.0, 24.0, 66.0, 86.0], "kind {kind}");
    }
    // Effect: 1 + params[2]
    assert_eq!(primitive_layer_bounds(&prim(12.0, 0.0, 6.0)), [13.0, 23.0, 67.0, 87.0]);
    // Banded shadow clamps to uv window.
    let mut banded = prim(1.0, 0.0, 10.0);
    banded.uv = [2.0, 4.0, -30.0, 40.0];
    assert_eq!(primitive_layer_bounds(&banded), [22.0, 34.0, 50.0, 70.0]);
}

#[test]
fn image_flags_backdrop_blur_and_unknown_kinds_grow_by_flat_one() {
    // Kind 7 (Image): params[2] is a flags bitmask (premul/tint/nearest), never a softness radius.
    assert_eq!(primitive_layer_bounds(&prim(7.0, 0.0, 7.0)), [19.0, 29.0, 61.0, 81.0]);
    // Kind 13 (BackdropBlur): grows by BACKDROP_COMPOSITE_GROW (1 px), never 1 + 2 * params[2].
    assert_eq!(primitive_layer_bounds(&prim(13.0, 6.0, 12.0)), [19.0, 29.0, 61.0, 81.0]);
    // Unknown / out-of-range kinds grow by 1 px and do not trigger Rect/Shadow band clamping.
    for bad in [-1.0, 1.5, 14.0, 99.0] {
        let mut p = prim(bad, 0.0, 10.0);
        p.uv = [2.0, 4.0, -30.0, 40.0];
        assert_eq!(primitive_layer_bounds(&p), [19.0, 29.0, 61.0, 81.0], "kind {bad}");
    }
}

#[test]
fn plan_scope_ignores_empty_declared_rect_when_unioning_children() {
    let mut open = prim(8.0, 0.0, 4.0);
    open.rect = [0.0; 4];
    let mut child = prim(0.0, 0.0, 0.0);
    child.rect = [500.0, 500.0, 40.0, 40.0];
    let mut close = prim(9.0, 0.0, 0.0);
    close.rect = [0.0; 4];

    let prims = [open.clone(), child.clone(), close.clone()];
    let scope = plan_scope(&prims, 0, 2, LayerCtx::root((1024, 1024)), 0).unwrap();
    assert!(scope.visible);
    assert_eq!(scope.target, [499, 499, 541, 541]);
    assert_eq!(scope.outer, [499.0, 499.0, 541.0, 541.0]);

    // Non-origin empty rect also must not anchor bounds past the child.
    let mut offset_open = open.clone();
    offset_open.rect = [20.0, 20.0, 0.0, 0.0];
    let offset_prims = [offset_open, child, close.clone()];
    let offset_scope = plan_scope(&offset_prims, 0, 2, LayerCtx::root((1024, 1024)), 0).unwrap();
    assert!(offset_scope.visible);
    assert_eq!(offset_scope.target, [499, 499, 541, 541]);

    // Empty layer with no children stays invisible.
    let empty_prims = [open, close];
    let empty_scope = plan_scope(&empty_prims, 0, 1, LayerCtx::root((1024, 1024)), 0).unwrap();
    assert!(!empty_scope.visible);
}

#[test]
fn plan_scope_preserves_exact_f32_target_edges_and_clamps_i32_target() {
    let mut open = prim(8.0, 0.0, 0.0);
    open.rect = [0.0; 4];
    open.params[3] = 3.0; // affine
    open.border = [1e-8, 0.0, 0.0, 1.0];

    let mut child = prim(0.0, 0.0, 0.0);
    child.rect = [3_000_000_000.0, 10.0, 512.0, 20.0];
    child.clip = [-4e9, -4e9, 4e9, 4e9];

    let mut close = prim(9.0, 0.0, 0.0);
    close.rect = [0.0; 4];

    let pos = [open.clone(), child.clone(), close.clone()];
    let scope = plan_scope(&pos, 0, 2, LayerCtx::root((64, 64)), 0).unwrap();
    assert!(scope.visible);
    assert_eq!(scope.target_edges, [3_000_000_000.0, 9.0, 3_000_000_512.0, 31.0]);
    assert_eq!(scope.target, [i32::MAX, 9, i32::MAX, 31]);

    open.border = [-1e-8, 0.0, 0.0, 1.0];
    child.rect = [-3_000_000_512.0, 10.0, 512.0, 20.0];
    let neg = [open, child, close];
    let neg_scope = plan_scope(&neg, 0, 2, LayerCtx::root((64, 64)), 0).unwrap();
    assert!(neg_scope.visible);
    assert_eq!(neg_scope.target_edges, [-3_000_000_512.0, 9.0, -3_000_000_000.0, 31.0]);
    assert_eq!(neg_scope.target, [i32::MIN, 9, i32::MIN, 31]);
}

#[test]
fn plan_scope_caps_recursion_at_max_layer_depth() {
    let build = |levels: usize| {
        let mut prims = Vec::with_capacity(levels * 2 + 1);
        for _ in 0..levels {
            let mut open = prim(8.0, 0.0, 0.0);
            open.rect = [0.0; 4];
            prims.push(open);
        }
        prims.push(prim(0.0, 0.0, 0.0));
        for _ in 0..levels {
            let mut close = prim(9.0, 0.0, 0.0);
            close.rect = [0.0; 4];
            prims.push(close);
        }
        prims
    };

    let at_limit = build(crate::MAX_LAYER_DEPTH);
    let scope = plan_scope(&at_limit, 0, at_limit.len() - 1, LayerCtx::root((128, 128)), 0)
        .expect("MAX_LAYER_DEPTH nested scopes must still plan");
    assert!(scope.visible);

    let over_limit = build(crate::MAX_LAYER_DEPTH + 1);
    assert!(
        plan_scope(&over_limit, 0, over_limit.len() - 1, LayerCtx::root((128, 128)), 0).is_none()
    );

    let deep = build(4096);
    assert!(plan_scope(&deep, 0, deep.len() - 1, LayerCtx::root((128, 128)), 0).is_none());
}
