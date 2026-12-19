#![cfg(feature = "media")]

use rune_image::place::SurfaceDraw;

use super::isolated_surfaces;
use crate::{BlendMode, Instance, LayerSpec, NO_CLIP};

fn draw_at(id: u32, before_instance: u32) -> SurfaceDraw<u32> {
    let mut draw = SurfaceDraw::new(id, [0.0, 0.0, 16.0, 16.0]);
    draw.before_instance = before_instance;
    draw
}

fn plain_layer() -> Instance {
    Instance::begin_layer([0.0, 0.0, 100.0, 100.0], NO_CLIP, LayerSpec::default())
}

fn faded_layer(opacity: f32) -> Instance {
    Instance::begin_layer(
        [0.0, 0.0, 100.0, 100.0],
        NO_CLIP,
        LayerSpec { opacity, ..LayerSpec::default() },
    )
}

#[test]
fn empty_inputs_return_expected_flags() {
    assert!(isolated_surfaces::<u32>(&[], &[]).is_empty());
    assert!(isolated_surfaces::<u32>(&[], &[plain_layer(), Instance::end_layer()]).is_empty());
    assert_eq!(isolated_surfaces(&[draw_at(0, 0), draw_at(1, 5)], &[]), vec![false, false]);
}

#[test]
fn unsorted_draws_spill_order_and_preserve_original_indices() {
    let instances = [plain_layer(), faded_layer(0.5), Instance::end_layer(), Instance::end_layer()];
    let befores = [4u32, 2, 0, 2, 3, 1, 2, 10, 0, 2, 1, 3];
    let draws: Vec<_> = befores.iter().enumerate().map(|(i, &b)| draw_at(i as u32, b)).collect();
    let expected: Vec<bool> = befores.iter().map(|&b| b == 2).collect();
    assert_eq!(isolated_surfaces(&draws, &instances), expected);

    // Trailing draws past an unclosed isolated layer remain marked isolated after spilling.
    let unclosed = [faded_layer(0.5)];
    let tail_befores = [9u32, 0, 1, 5, 0, 2, 8, 1, 3, 4];
    let tail_draws: Vec<_> =
        tail_befores.iter().enumerate().map(|(i, &b)| draw_at(i as u32, b)).collect();
    let tail_expected: Vec<bool> = tail_befores.iter().map(|&b| b >= 1).collect();
    assert_eq!(isolated_surfaces(&tail_draws, &unclosed), tail_expected);
}

#[test]
fn deep_nesting_spills_stack_and_blend_open_past_inline_cap() {
    // 20 nested plain layers (indices 0..=19) plus a visible Multiply child at index 20 (depth 21).
    let mut instances = Vec::with_capacity(42);
    for _ in 0..20 {
        instances.push(plain_layer());
    }
    instances.push(plain_layer().with_blend_mode(BlendMode::Multiply));
    for _ in 0..21 {
        instances.push(Instance::end_layer());
    }

    // Index 19 isolates because it directly parents the visible Multiply child at index 20.
    // Draws at 20, 21, and 22 fall inside index 19 (and/or 20); 19 and 23 sit outside both.
    let probes = [0u32, 18, 19, 20, 21, 22, 23, 41, 42];
    let draws: Vec<_> = probes.iter().enumerate().map(|(i, &b)| draw_at(i as u32, b)).collect();
    assert_eq!(
        isolated_surfaces(&draws, &instances),
        vec![false, false, false, true, true, true, false, false, false],
    );
}
