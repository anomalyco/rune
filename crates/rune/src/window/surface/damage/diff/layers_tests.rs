//! Unit tests for spatial layer screen-bounds expansion in `damage::diff::layers`.

use bytemuck::Zeroable;

use super::super::{Counts, hash};
use super::expand_changed_layers;
use crate::render::{Instance, KIND_RECT, LayerSpec, NO_CLIP};

fn rect_inst(rect: [f32; 4]) -> Instance {
    Instance {
        rect,
        fill: [0.9, 0.4, 0.1, 1.0],
        params: [0.0, KIND_RECT, 0.0, 1.0],
        clip: NO_CLIP,
        ..Zeroable::zeroed()
    }
}

fn cover_check(rects: &[[u32; 4]], target: [u32; 4]) -> bool {
    rects
        .iter()
        .any(|r| r[0] <= target[0] && r[1] <= target[1] && r[2] >= target[2] && r[3] >= target[3])
}

#[test]
fn expand_changed_layers_covers_rotated_local_and_screen_bounds() {
    let size = (320u32, 160u32);
    // Local [20..50, 60..90] rotated 180 deg around (120, 80) -> screen [190..220, 70..100].
    let full = vec![
        Instance::begin_layer([20.0, 60.0, 30.0, 30.0], NO_CLIP, LayerSpec::default())
            .turned(std::f32::consts::PI, [120.0, 80.0]),
        rect_inst([20.0, 60.0, 30.0, 30.0]),
        Instance::end_layer(),
    ];
    let hashes: Vec<u64> = full.iter().map(hash).collect();
    let mut counts = Counts::default();
    for (idx, &h) in hashes.iter().enumerate() {
        counts.insert(h, (1, idx));
    }
    let mut clip_stack = Vec::new();
    let mut each = Vec::new();
    assert!(expand_changed_layers(&full, 0, &hashes, &counts, size, &mut clip_stack, &mut each));

    // Must cover both local padded [19, 59, 51, 91] and rotated screen padded [189, 69, 221, 101].
    assert!(
        cover_check(&each, [19, 59, 51, 91]),
        "local bounds must be covered: {each:?}",
    );
    assert!(
        cover_check(&each, [189, 69, 221, 101]),
        "rotated screen bounds must be covered: {each:?}",
    );
}

#[test]
fn expand_changed_layers_covers_nested_spatial_layers_unchanged_ancestor_and_rejects_nan() {
    let size = (320u32, 160u32);
    // Outer rotated layer (180 deg around (120, 80)) wrapping an inner blurred layer
    // [20..50, 60..90] with sigma = 4.0 (+12 px blur -> [8..62, 48..102]).
    // Rotating [8..62, 48..102] 180 deg around (120, 80) yields [178..232, 58..112]
    // (+1 px pad -> [177..233, 57..113]).
    let nested = vec![
        Instance::begin_layer([20.0, 60.0, 30.0, 30.0], NO_CLIP, LayerSpec::default())
            .turned(std::f32::consts::PI, [120.0, 80.0]),
        Instance::begin_layer(
            [20.0, 60.0, 30.0, 30.0],
            NO_CLIP,
            LayerSpec { blur: 4.0, ..Default::default() },
        ),
        rect_inst([20.0, 60.0, 30.0, 30.0]),
        Instance::end_layer(),
        Instance::end_layer(),
    ];
    let hashes: Vec<u64> = nested.iter().map(hash).collect();

    // Case 1: outer rotated layer is UNCHANGED (`count == 0`, even in prefix `start = 1`),
    // while inner blurred child layer changed (`count == 1`). Must expand through the outer
    // rotated ancestor so both local and transformed screen bounds are covered.
    let mut counts = Counts::default();
    for (idx, &h) in hashes.iter().enumerate() {
        counts.insert(h, (if idx == 1 { 1 } else { 0 }, idx));
    }
    let mut clip_stack = Vec::new();
    let mut each = Vec::new();
    assert!(expand_changed_layers(
        &nested,
        1,
        &hashes[1..],
        &counts,
        size,
        &mut clip_stack,
        &mut each,
    ));
    assert!(
        cover_check(&each, [7, 47, 63, 103]),
        "nested blurred local bounds must be covered: {each:?}",
    );
    assert!(
        cover_check(&each, [177, 57, 233, 113]),
        "nested blurred child transformed through unchanged rotated parent must be covered: {each:?}",
    );

    // Case 2: unchanged outer rotated parent in middle slice (`start = 0`), changed leaf rect (`idx = 2`).
    counts.clear();
    for (idx, &h) in hashes.iter().enumerate() {
        counts.insert(h, (if idx == 2 { 1 } else { 0 }, idx));
    }
    each.clear();
    assert!(expand_changed_layers(&nested, 0, &hashes, &counts, size, &mut clip_stack, &mut each));
    assert!(
        cover_check(&each, [177, 57, 233, 113]),
        "changed leaf inside unchanged rotated+blurred ancestors must cover screen bounds: {each:?}",
    );

    // Case 3: non-finite blur parameter fails closed (`false`), prompting whole-frame fallback.
    let mut bad = nested;
    bad[1].params[2] = f32::NAN;
    let bad_hashes: Vec<u64> = bad.iter().map(hash).collect();
    let mut bad_counts = Counts::default();
    for (idx, &h) in bad_hashes.iter().enumerate() {
        bad_counts.insert(h, (1, idx));
    }
    each.clear();
    assert!(!expand_changed_layers(&bad, 0, &bad_hashes, &bad_counts, size, &mut clip_stack, &mut each));
}
