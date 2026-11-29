use super::primitive_layer_bounds;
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
