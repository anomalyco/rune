//! Unit tests for spatial layer screen-bounds expansion in `cull::bounds` and `loop_units`.

use bytemuck::Zeroable;

use super::{patched_bounds, units};
use crate::damaged::cull::{cull_runs, patch_loop_units};
use crate::{Instance, KIND_RECT, LAYER_DROP_SHADOW_PARAM, LAYER_MOTION_BLUR_PARAM, LayerSpec, NO_CLIP};

fn rect_inst(rect: [f32; 4]) -> Instance {
    Instance {
        rect,
        fill: [0.8, 0.3, 0.2, 1.0],
        params: [0.0, KIND_RECT, 0.0, 1.0],
        clip: NO_CLIP,
        ..Zeroable::zeroed()
    }
}

#[test]
fn units_and_cull_expand_rotated_layer_to_cover_transformed_screen_quad() {
    let size = (320u32, 160u32);
    // Local [20..50, 60..90] rotated 180 deg around (120, 80) -> screen [190..220, 70..100].
    let insts = [
        Instance::begin_layer([20.0, 60.0, 30.0, 30.0], NO_CLIP, LayerSpec::default())
            .turned(std::f32::consts::PI, [120.0, 80.0]),
        rect_inst([20.0, 60.0, 30.0, 30.0]),
        Instance::end_layer(),
    ];

    let u = units(&insts, size).expect("balanced turned layer units");
    assert_eq!(u.len(), 1);
    let b = u[0].1;
    assert!(b[0] <= 19 && b[1] <= 59 && b[2] >= 221 && b[3] >= 101, "expected union covering local + rotated screen bounds, got {b:?}");

    // Damage rect hitting only the rotated screen rect (strictly disjoint from local [20..50])
    // must NOT cull the turned layer!
    let (_, runs, has_layer) = cull_runs(&insts, &u, &[[195, 75, 210, 90]], &[]);
    assert!(has_layer, "rotated composite quad intersecting damage rect must set layers_reached");
    assert_eq!(runs.as_slice(), &[vec![0..3]]);

    // Damage rect strictly below both local and rotated rects still culls the layer cleanly.
    let (_, far_runs, far_layer) = cull_runs(&insts, &u, &[[100, 120, 130, 145]], &[]);
    assert!(!far_layer);
    assert!(far_runs[0].is_empty());

    // `patched_bounds` matches the expanded transformed footprint.
    let pb = patched_bounds(&insts, 0, size.0 as i32, size.1 as i32);
    assert_eq!(pb, b);
}

#[test]
fn units_expand_blurred_motion_blurred_and_drop_shadow_layers_with_loop_patch_parity() {
    let size = (320u32, 160u32);
    // Blurred layer [40..80, 40..80] with sigma = 6.0 -> +3*sigma (18) + 1 px = [21..99, 21..99).
    let mut insts = vec![
        Instance::begin_layer([40.0, 40.0, 40.0, 40.0], NO_CLIP, LayerSpec { blur: 6.0, ..Default::default() }),
        rect_inst([40.0, 40.0, 40.0, 40.0]),
        Instance::end_layer(),
    ];
    let mut u = units(&insts, size).expect("blurred units");
    assert_eq!(u.len(), 1);
    assert!(u[0].1[0] <= 21 && u[0].1[1] <= 21 && u[0].1[2] >= 99 && u[0].1[3] >= 99, "blur halo missing: {:?}", u[0].1);

    // Damage rect touching only the outer blur halo (x = 97..105) must still emit the blurred layer.
    let (_, runs, has_layer) = cull_runs(&insts, &u, &[[97, 50, 105, 70]], &[]);
    assert!(has_layer);
    assert_eq!(runs.as_slice(), &[vec![0..3]]);

    // Patching an interior child via `patch_loop_units` preserves exact parity with `units`.
    insts[1] = rect_inst([45.0, 40.0, 45.0, 40.0]);
    assert!(patch_loop_units(&mut u, &insts, &[1], size));
    assert_eq!(u, units(&insts, size).expect("rebuilt blurred units"));

    // Motion-blurred layer expands beyond its local rect.
    let mut mb = Instance::begin_layer([120.0, 60.0, 20.0, 20.0], NO_CLIP, LayerSpec::default());
    mb.params[3] = LAYER_MOTION_BLUR_PARAM;
    let mb_insts = [mb, rect_inst([120.0, 60.0, 20.0, 20.0]), Instance::end_layer()];
    let mb_u = units(&mb_insts, size).expect("motion blur units");
    assert!(mb_u[0].1[0] == 0 && mb_u[0].1[2] >= 268, "motion blur pad expected: {:?}", mb_u[0].1);

    // Drop-shadow layer fails closed to its clip (or viewport when NO_CLIP).
    let mut ds = Instance::begin_layer([40.0, 40.0, 20.0, 20.0], [10.0, 10.0, 150.0, 120.0], LayerSpec::default());
    ds.params[3] = LAYER_DROP_SHADOW_PARAM;
    let ds_insts = [ds, rect_inst([40.0, 40.0, 20.0, 20.0]), Instance::end_layer()];
    let ds_u = units(&ds_insts, size).expect("drop shadow units");
    assert!(ds_u[0].1[0] <= 9 && ds_u[0].1[1] <= 9 && ds_u[0].1[2] >= 151 && ds_u[0].1[3] >= 121, "drop shadow clip bounds expected: {:?}", ds_u[0].1);
}

#[test]
fn nested_off_viewport_child_rotated_into_viewport_by_parent_is_not_culled() {
    let size = (320u32, 160u32);
    // Child blurred layer sits completely off-viewport at [-40..-20, 20..40] with sigma = 4.0
    // (+12 px blur -> [-52..-8, 8..52]). Outer parent rotates 180 deg around (60, 30), mapping
    // [-52..-8, 8..52] into the viewport at [128..172, 8..52] (+1 px -> [127..173, 7..53]).
    let insts = [
        Instance::begin_layer([0.0, 0.0, 0.0, 0.0], NO_CLIP, LayerSpec::default())
            .turned(std::f32::consts::PI, [60.0, 30.0]),
        Instance::begin_layer(
            [-40.0, 20.0, 20.0, 20.0],
            NO_CLIP,
            LayerSpec { blur: 4.0, ..Default::default() },
        ),
        rect_inst([-40.0, 20.0, 20.0, 20.0]),
        Instance::end_layer(),
        Instance::end_layer(),
    ];

    let u = units(&insts, size).expect("nested off-viewport units");
    assert_eq!(u.len(), 1);
    let b = u[0].1;
    assert!(
        b[0] <= 127 && b[1] <= 7 && b[2] >= 173 && b[3] >= 53,
        "off-viewport blurred child rotated into viewport must not be dropped: {b:?}",
    );

    let (_, runs, has_layer) = cull_runs(&insts, &u, &[[130, 12, 165, 48]], &[]);
    assert!(has_layer, "rotated off-viewport child intersecting damage rect must set layers_reached");
    assert_eq!(runs.as_slice(), &[vec![0..5]]);
}
