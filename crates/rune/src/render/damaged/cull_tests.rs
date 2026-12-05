use super::*;
use crate::render::{KIND_RECT, LayerSpec, NO_CLIP};

fn rect_inst(rect: [f32; 4]) -> Instance {
    Instance {
        rect,
        radii: [0.0; 4],
        fill: [1.0; 4],
        border: [0.0; 4],
        params: [0.0, KIND_RECT, 0.0, 1.0],
        uv: [0.0; 4],
        clip: NO_CLIP,
        fade: [0; 4],
    }
}

#[test]
fn patched_bounds_unions_overflowing_child_inside_layer_and_respects_clip() {
    let layer = Instance::begin_layer([10.0, 10.0, 16.0, 16.0], NO_CLIP, LayerSpec { opacity: 0.5, ..Default::default() });
    let fill = rect_inst([10.0, 10.0, 16.0, 16.0]);
    let overflow = rect_inst([10.0, 10.0, 60.0, 16.0]);
    let insts = [layer, fill, overflow, Instance::end_layer()];

    let b = patched_bounds(&insts, 0, 200, 100);
    assert!(b[0] <= 10 && b[1] <= 10, "origin covered: {b:?}");
    assert!(b[2] >= 70 && b[3] >= 26, "overflowing child covered: {b:?}");

    let (rects, _, has_layer) = cycle_cull(&insts, &[0], (200, 100)).expect("cycle_cull");
    assert!(has_layer, "patched layer marks layers_reached");
    assert_eq!(rects.len(), 1);
    assert!(rects[0][0] + rects[0][2] >= 70, "damage rect covers overflowing child: {rects:?}");

    // Clipped layer bounds stay clamped to the layer's clip rectangle.
    let clipped = Instance::begin_layer([10.0, 10.0, 16.0, 16.0], [10.0, 10.0, 40.0, 26.0], LayerSpec { opacity: 0.5, ..Default::default() });
    let insts_clipped = [clipped, fill, overflow, Instance::end_layer()];
    let cb = patched_bounds(&insts_clipped, 0, 200, 100);
    assert!(cb[2] <= 40, "clipped layer stops at clip right edge: {cb:?}");
}