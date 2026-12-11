use bytemuck::Zeroable;

use super::super::Scene;
use super::super::bin::{Bins, TILE_H, TILE_W};
use super::super::image_stamps::ImageStamps;
use super::super::raster::Spawn;
use super::{Flat, MAX_RECTS, RectList, hashes, rects_into, rehash};
use crate::pixels::ImageAtlas;
use crate::render::{Instance, KIND_RECT, NO_CLIP};
use crate::text::Atlas;

fn rect(bounds: [f32; 4], fill: [f32; 4]) -> Instance {
    Instance {
        rect: bounds,
        fill,
        params: [0.0, KIND_RECT, 0.0, 1.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    }
}

#[test]
fn rect_list_and_rects_into_stay_inline_and_reuse_spill_scratch() {
    let size = (512u32, 256u32); // 8 x 8 tiles
    let cols = size.0 / TILE_W;
    let mut runs = Vec::new();
    let mut out = RectList::default();

    // Empty dirty slice produces empty RectList and never allocates spill scratch.
    rects_into(&[], cols, size, &mut runs, &mut out);
    assert!(out.is_empty());
    assert!(out.to_vec().is_empty());
    assert_eq!(runs.capacity(), 0);

    // <= MAX_RECTS runs stay completely inline with zero spill allocation.
    let inline_dirty = [0u32, 1, 8, 9, 18, 26]; // two stacked rectangles
    rects_into(&inline_dirty, cols, size, &mut runs, &mut out);
    assert_eq!(
        runs.capacity(),
        0,
        "inline damage must not allocate runs scratch"
    );
    assert_eq!(out.as_slice(), &[[0, 0, 128, 64], [128, 64, 192, 128]],);

    // > MAX_RECTS disjoint tiles spill into `runs`, merge to <= MAX_RECTS, and cover every tile.
    let mut checker = Vec::new();
    for ty in 0..8u32 {
        for tx in 0..8u32 {
            if (tx + ty) % 2 == 0 {
                checker.push(ty * cols + tx);
            }
        }
    }
    rects_into(&checker, cols, size, &mut runs, &mut out);
    assert!(out.len() <= MAX_RECTS);
    assert!(runs.capacity() > 0);
    for &t in &checker {
        let (tx, ty) = (t % cols, t / cols);
        let (x0, y0, x1, y1) = (
            tx * TILE_W,
            ty * TILE_H,
            (tx + 1) * TILE_W,
            (ty + 1) * TILE_H,
        );
        assert!(
            out.iter()
                .any(|r| r[0] <= x0 && r[1] <= y0 && r[2] >= x1 && r[3] >= y1),
            "tile ({tx},{ty}) not covered by merged rects {:?}",
            out.as_slice(),
        );
    }
    let cap_after_first = runs.capacity();
    let first_merged = out;
    rects_into(&checker, cols, size, &mut runs, &mut out);
    assert_eq!(out, first_merged);
    assert_eq!(
        runs.capacity(),
        cap_after_first,
        "repeated spill must reuse runs capacity"
    );

    // add_merged merges inline on stack when already at MAX_RECTS.
    let extra = [0u32, 0, 16, 16];
    let mut with_extra = out;
    with_extra.add_merged(extra);
    assert!(with_extra.len() <= MAX_RECTS);
    assert!(
        with_extra
            .iter()
            .any(|r| r[0] <= extra[0] && r[1] <= extra[1] && r[2] >= extra[2] && r[3] >= extra[3])
    );
}

#[test]
fn rehash_reuses_flats_scratch_and_matches_full_hashes() {
    let size = (256u32, 128u32);
    let insts = [
        rect([0.0, 0.0, 256.0, 128.0], [0.1, 0.2, 0.3, 1.0]),
        rect([0.0, 0.0, 128.0, 64.0], [0.8, 0.2, 0.1, 1.0]),
        rect([16.0, 16.0, 24.0, 24.0], [0.2, 0.9, 0.4, 0.5]),
    ];
    let atlas = Atlas::new();
    let images = ImageAtlas::default();
    let scene = Scene::new(&insts, &atlas, &images, size, [0.0, 0.0, 0.0, 1.0]);
    let bins = Bins::of(&scene);
    let mut each = Vec::new();
    let mut full = Vec::new();
    let mut flats: Vec<(u32, Flat)> = Vec::new();
    let mut stamps = ImageStamps::default();
    hashes(
        &scene,
        &bins,
        &mut each,
        &mut full,
        &mut flats,
        &mut stamps,
        &Spawn(1),
    );

    let mut scratch: Vec<(u32, Flat)> = Vec::new();
    for (t, &expected) in full.iter().enumerate() {
        let got = rehash(&scene, &bins, &each, &mut scratch, t);
        assert_eq!(got, expected, "tile {t} rehash must match full hashes");
    }
    let cap_warm = scratch.capacity();
    assert!(cap_warm > 0);
    for (t, &expected) in full.iter().enumerate() {
        let got = rehash(&scene, &bins, &each, &mut scratch, t);
        assert_eq!(got, expected);
    }
    assert_eq!(
        scratch.capacity(),
        cap_warm,
        "rehash must reuse flats scratch across tiles"
    );
}
