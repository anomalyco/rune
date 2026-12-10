use bytemuck::Zeroable;

use super::{Prev, key, movable, moved_by, plan};
use crate::render::cpu_boot::{Scene, bin::Bins, image_stamps::ImageStamps, raster::Spawn};
use crate::pixels::ImageAtlas;
use crate::render::{Instance, KIND_GLYPH, KIND_IMAGE, KIND_LAYER, KIND_RECT, KIND_SEGMENT, KIND_TRIANGLE, Kind};
use crate::text::Atlas;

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

#[test]
fn rect_and_atlas_glyph_scroll_votes_stay_unchanged() {
    let size = (256u32, 320u32);
    let clip = [0.0, 16.0, 256.0, 304.0];
    let build = |dy: f32| -> Vec<Instance> {
        let mut out = Vec::new();
        for row in 0..12u32 {
            let y = 32.0 + row as f32 * 24.0 + dy;
            out.push(Instance {
                rect: [8.0, y, 40.0, 14.0],
                radii: [2.0; 4],
                fill: [0.2 + row as f32 * 0.05, 0.3, 0.4, 1.0],
                params: [0.0, KIND_RECT, 0.0, 0.0],
                clip,
                ..Instance::zeroed()
            });
            out.push(Instance {
                rect: [60.0 + row as f32 * 8.0, y, 10.0, 12.0],
                radii: [1.0, 0.0, 0.0, 0.0],
                fill: [1.0; 4],
                uv: [16.0 + row as f32 * 12.0, 8.0, 0.0, 0.0],
                params: [0.0, KIND_GLYPH, 0.0, 1.0],
                clip,
                ..Instance::zeroed()
            });
        }
        out
    };
    let atlas = Atlas::new();
    let images = ImageAtlas::default();
    let old_insts = build(0.0);
    let old_scene = Scene::new(&old_insts, &atlas, &images, size, [0.0; 4]);
    let prev = Prev { bins: Bins::of(&old_scene), instances: old_insts };
    for i in &prev.instances {
        let mut moved = *i;
        moved.translate_geometry(0.0, -24.0);
        assert_eq!(key(&moved), key(i));
    }
    // Identical scene produces no scroll shift.
    let same_scene = Scene::new(&prev.instances, &atlas, &images, size, [0.0; 4]);
    assert!(plan(&prev, &same_scene, &Bins::of(&same_scene), &ImageStamps::default(), &Spawn(1)).is_none());
    // Scrolled scene produces dy = -24 with clean moved tiles.
    let new_insts = build(-24.0);
    let new_scene = Scene::new(&new_insts, &atlas, &images, size, [0.0; 4]);
    let shift = plan(&prev, &new_scene, &Bins::of(&new_scene), &ImageStamps::default(), &Spawn(1)).expect("rect+atlas scroll shift");
    assert_eq!(shift.dy, -24);
    assert!(shift.clean.iter().any(|&c| c), "at least one moved tile should be clean");
}

#[test]
fn key_drops_every_y_point_from_instance_points_and_keeps_other_words() {
    let segment = Instance { radii: [10.0, 44.0, 30.0, 50.0], params: [1.5, KIND_SEGMENT, 1.0, 0.0], ..at(KIND_SEGMENT) };
    let triangle = Instance { radii: [10.0, 44.0, 30.0, 50.0], uv: [20.0, 52.0, 0.0, 0.0], ..at(KIND_TRIANGLE) };
    let wrapped = Instance { border: [4.0, 30.0, 16.0, 16.0], uv: [0.0, 0.0, 8.0, 8.0], params: [0.0, KIND_IMAGE, 1.0, 3.0], ..at(KIND_IMAGE) };
    let outline = Instance { radii: [9.5, 50.25, 0.75, 1.5], border: [3.0, 17.0, 0.5, 0.0], ..at(KIND_GLYPH) };
    let cutout = Instance { radii: [20.0, 46.0, 3.0, 5.0], ..at(KIND_LAYER) };
    let turned = Instance { border: [0.0, 0.25, 40.0, 60.0], ..at(KIND_LAYER) };
    for (name, old) in [
        ("segment", segment),
        ("triangle", triangle),
        ("wrapped image", wrapped),
        ("outline glyph", outline),
        ("cutout layer", cutout),
        ("turned layer", turned),
    ] {
        assert_eq!(key(&scrolled(&old, -32)), key(&old), "{name} should hash alike after a vertical scroll");
        let mut x_shifted = old;
        x_shifted.translate(1.0, 0.0);
        assert_ne!(key(&x_shifted), key(&old), "{name} should hash differently after an x move");
    }
    // Non-y words on an outline glyph (pen x, scale, zoom, record) still distinguish keys.
    let mut diff_pen_x = outline;
    diff_pen_x.radii[0] += 0.5;
    assert_ne!(key(&diff_pen_x), key(&outline));
    let mut diff_zoom = outline;
    diff_zoom.radii[3] += 0.5;
    assert_ne!(key(&diff_zoom), key(&outline));
}

#[test]
fn outline_glyphs_vote_for_a_vertical_scroll_shift() {
    let size = (256u32, 320u32);
    let clip = [0.0, 16.0, 256.0, 304.0];
    let build = |dy: f32| -> Vec<Instance> {
        (0..16u32)
            .map(|row| {
                let y = 32.0 + row as f32 * 16.0 + dy;
                // Alternate subpixel pen offsets (+0.25 / +0.75) on identical glyph records at the
                // same x to ensure subpixel-mismatched rows don't steal votes for a smaller |dy|.
                let sub = if row % 2 == 0 { 0.25 } else { 0.75 };
                Instance {
                    rect: [16.0, y, 12.0, 14.0],
                    radii: [18.5, y + 11.0 + sub, 0.75, 2.0],
                    fill: [1.0; 4],
                    border: [(row % 4) as f32, 0.0, 0.5, 0.0],
                    params: [0.0, KIND_GLYPH, 0.0, 1.0],
                    clip,
                    ..Instance::zeroed()
                }
            })
            .collect()
    };
    let atlas = Atlas::new();
    let images = ImageAtlas::default();
    let old_insts = build(0.0);
    let old_scene = Scene::new(&old_insts, &atlas, &images, size, [0.0; 4]);
    let prev = Prev { bins: Bins::of(&old_scene), instances: old_insts };

    let new_insts = build(-24.0);
    let new_scene = Scene::new(&new_insts, &atlas, &images, size, [0.0; 4]);
    let shift = plan(&prev, &new_scene, &Bins::of(&new_scene), &ImageStamps::default(), &Spawn(1))
        .expect("outline glyphs must vote for vertical scroll shift");
    assert_eq!(shift.dy, -24);
    assert!(shift.clean.iter().any(|&c| c), "moved outline-glyph tiles should be marked clean");

    // Stale pen_y (rect moved by -24, radii[1] left behind) must NOT vote for a shift.
    let mut stale_insts = build(0.0);
    for inst in &mut stale_insts {
        inst.rect[1] -= 24.0;
    }
    let stale_scene = Scene::new(&stale_insts, &atlas, &images, size, [0.0; 4]);
    assert!(
        plan(&prev, &stale_scene, &Bins::of(&stale_scene), &ImageStamps::default(), &Spawn(1)).is_none(),
        "outline glyphs with stale pen_y must not vote for a scroll shift"
    );
}
