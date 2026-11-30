use super::super::{CpuPainter, Scene, Target, paint};
use super::{Bins, Show};
use crate::pixels::ImageAtlas;
use crate::render::{Instance, KIND_RECT, LayerSpec, NO_CLIP};
use crate::text::Atlas;

const SIZE: (u32, u32) = (64, 32);
const RED: [f32; 4] = [1.0, 0.0, 0.0, 1.0];
const BLUE: [f32; 4] = [0.0, 0.0, 1.0, 1.0];

fn quad(bounds: [f32; 4], fill: [f32; 4]) -> Instance {
    Instance { rect: bounds, radii: [0.0; 4], fill, border: [0.0; 4], params: [0.0, KIND_RECT, 0.0, 1.0], uv: [0.0; 4], clip: NO_CLIP, fade: [0; 4] }
}

fn layer() -> Instance { Instance::begin_layer([0.0, 0.0, 64.0, 32.0], NO_CLIP, LayerSpec { opacity: 0.5, ..LayerSpec::default() }) }

/// Paints `instances` twice through a painter into one buffer (the second frame diffs against the
/// first) and once through `paint`, returning the pixel at (4, 4) and the one at (40, 20) of each.
fn painted(instances: &[Instance]) -> Vec<[[u8; 4]; 2]> {
    let (atlas, images) = (Atlas::new(), ImageAtlas::default());
    let scene = Scene::new(instances, &atlas, &images, SIZE, [0.0, 0.0, 0.0, 1.0]).srgb_blend(true);
    let at = |buf: &[u8], x: usize, y: usize| { let i = (y * SIZE.0 as usize + x) * 4; [buf[i], buf[i + 1], buf[i + 2], buf[i + 3]] };
    let mut frames = Vec::new();
    let mut painter = CpuPainter::new(2);
    let mut out = vec![0u8; (SIZE.0 * SIZE.1 * 4) as usize];
    for _ in 0..2 {
        painter.paint(&scene, &mut Target::new(&mut out, SIZE.0, SIZE.1)).expect("a painter paints the frame");
        frames.push([at(&out, 4, 4), at(&out, 40, 20)]);
    }
    let mut out = vec![0u8; (SIZE.0 * SIZE.1 * 4) as usize];
    paint(&scene, &mut Target::new(&mut out, SIZE.0, SIZE.1), 2).expect("paint paints the frame");
    frames.push([at(&out, 4, 4), at(&out, 40, 20)]);
    frames
}

/// A layer opened after the frame's first instance and never closed draws nothing, and what came
/// before it still paints.
#[test]
fn an_unclosed_layer_after_the_first_instance_paints_nothing() {
    let red = quad([0.0, 0.0, 16.0, 16.0], RED);
    let instances = [red, layer(), quad([32.0, 16.0, 16.0, 16.0], BLUE)];
    let bins = Bins::of(&Scene::new(&instances, &Atlas::new(), &ImageAtlas::default(), SIZE, [0.0; 4]).srgb_blend(true));
    assert_eq!((bins.layers[0].show, bins.layers[0].end), (Show::Hidden, 2), "the scope runs to the frame's end, hidden");
    for [left, right] in painted(&instances) {
        assert_eq!(left, [0, 0, 255, 255], "the quad before the layer paints");
        assert_eq!(right, [0, 0, 0, 255], "the unclosed layer's contents don't");
    }
}

/// An outer layer left open around a closed inner one hides both; a stray end closes nothing.
#[test]
fn unbalanced_layer_ends_paint_what_is_outside_them() {
    let red = quad([0.0, 0.0, 16.0, 16.0], RED);
    let blue = quad([32.0, 16.0, 16.0, 16.0], BLUE);
    for [left, right] in painted(&[red, layer(), layer(), blue, Instance::end_layer()]) {
        assert_eq!((left, right), ([0, 0, 255, 255], [0, 0, 0, 255]), "only the quad outside the open layer paints");
    }
    for [left, right] in painted(&[Instance::end_layer(), red, Instance::end_layer(), blue]) {
        assert_eq!((left, right), ([0, 0, 255, 255], [255, 0, 0, 255]), "stray ends draw nothing and hide nothing");
    }
}
