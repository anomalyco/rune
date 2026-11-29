use bytemuck::Zeroable;

use super::{moved_by, movable};
use crate::render::{Instance, KIND_GLYPH, KIND_IMAGE, KIND_LAYER, KIND_RECT, KIND_SEGMENT, KIND_TRIANGLE, Kind};

fn at(kind: f32) -> Instance {
    Instance {
        rect: [8.0, 40.0, 30.0, 12.0],
        fill: [1.0; 4],
        params: [0.0, kind, 0.0, 0.0],
        clip: [0.0, 16.0, 200.0, 300.0],
        ..Instance::zeroed()
    }
}

/// `old` drawn `dy` rows further down, the way a scroll paints it: its rect, its points and
/// its clip all moved.
fn scrolled(old: &Instance, dy: i32) -> Instance {
    let mut i = *old;
    i.translate(0.0, dy as f32);
    i
}

#[test]
fn a_box_moved_with_its_clip_or_under_a_still_one_counts_as_moved() {
    let old = Instance { radii: [3.0; 4], ..at(KIND_RECT) };
    assert!(moved_by(&scrolled(&old, -24), &old, -24));
    let kept_clip = Instance { rect: [8.0, 16.0, 30.0, 12.0], ..old };
    assert!(moved_by(&kept_clip, &old, -24), "a clip that stayed put is the caller's to judge");
    assert!(!moved_by(&scrolled(&old, -24), &old, -23));
    let mut recoloured = scrolled(&old, -24);
    recoloured.fill[0] = 0.5;
    assert!(!moved_by(&recoloured, &old, -24));
    let mut slid = scrolled(&old, -24);
    slid.rect[0] += 1.0;
    assert!(!moved_by(&slid, &old, -24));
}

#[test]
fn points_outside_the_rect_move_with_it() {
    let segment = Instance { radii: [10.0, 44.0, 30.0, 50.0], params: [1.5, KIND_SEGMENT, 1.0, 0.0], ..at(KIND_SEGMENT) };
    let triangle = Instance { radii: [10.0, 44.0, 30.0, 50.0], uv: [20.0, 52.0, 0.0, 0.0], ..at(KIND_TRIANGLE) };
    let wrapped = Instance { border: [4.0, 30.0, 16.0, 16.0], uv: [0.0, 0.0, 8.0, 8.0], params: [0.0, KIND_IMAGE, 1.0, 3.0], ..at(KIND_IMAGE) };
    let outline = Instance { radii: [9.5, 50.25, 0.75, 1.5], ..at(KIND_GLYPH) };
    let cutout = Instance { radii: [20.0, 46.0, 3.0, 5.0], ..at(KIND_LAYER) };
    for (name, old) in [("segment", segment), ("triangle", triangle), ("wrapped image", wrapped), ("outline glyph", outline), ("cutout layer", cutout)] {
        assert!(movable(old.kind()), "{name}");
        assert!(moved_by(&scrolled(&old, 48), &old, 48), "{name}");
        // Its rect moved but a point it draws from didn't: that draws something else.
        let mut stale = old;
        stale.rect[1] += 48.0;
        stale.clip[1] += 48.0;
        stale.clip[3] += 48.0;
        assert!(!moved_by(&stale, &old, 48), "{name} with a stale point");
    }
}

#[test]
fn slots_that_draw_what_is_under_them_never_move() {
    assert!(!movable(Some(Kind::Effect)));
    assert!(!movable(Some(Kind::BackdropBlur)));
    assert!(!movable(None));
}
