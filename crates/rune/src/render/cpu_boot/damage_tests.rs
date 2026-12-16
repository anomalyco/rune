use bytemuck::Zeroable;

use super::super::Scene;
use super::super::bin::{Bins, TILE_H, TILE_W};
use super::super::image_stamps::ImageStamps;
use super::super::raster::Spawn;
use super::{Flat, MAX_RECTS, RectList, RectScratch, hashes, rects_into, rehash};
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

fn reference_merge(runs: &mut Vec<[u32; 4]>, max: usize) {
    while runs.len() > max {
        let area = |r: &[u32; 4]| u64::from(r[2] - r[0]) * u64::from(r[3] - r[1]);
        let union = |a: &[u32; 4], b: &[u32; 4]| {
            [
                a[0].min(b[0]),
                a[1].min(b[1]),
                a[2].max(b[2]),
                a[3].max(b[3]),
            ]
        };
        let mut best = (0, 1, u64::MAX);
        for a in 0..runs.len() {
            for b in a + 1..runs.len() {
                let waste = area(&union(&runs[a], &runs[b]))
                    .saturating_sub(area(&runs[a]) + area(&runs[b]));
                if waste < best.2 {
                    best = (a, b, waste);
                }
            }
        }
        let b = runs.swap_remove(best.1);
        runs[best.0] = union(&runs[best.0], &b);
    }
}

fn reference_rects(dirty: &[u32], cols: u32, size: (u32, u32), max: usize) -> Vec<[u32; 4]> {
    let mut runs: Vec<[u32; 4]> = Vec::new();
    let mut k = 0;
    while k < dirty.len() {
        let (t0, row) = (dirty[k], dirty[k] / cols);
        let mut t1 = t0;
        while k + 1 < dirty.len() && dirty[k + 1] == t1 + 1 && dirty[k + 1] / cols == row {
            k += 1;
            t1 += 1;
        }
        k += 1;
        let r = [
            (t0 % cols) * TILE_W,
            row * TILE_H,
            ((t1 % cols + 1) * TILE_W).min(size.0),
            ((row + 1) * TILE_H).min(size.1),
        ];
        match runs
            .iter_mut()
            .find(|p| p[0] == r[0] && p[2] == r[2] && p[3] == r[1])
        {
            Some(p) => p[3] = r[3],
            None => runs.push(r),
        }
    }
    reference_merge(&mut runs, max);
    runs
}

#[test]
fn rect_list_and_rects_into_stay_inline_and_reuse_spill_scratch() {
    let size = (512u32, 256u32); // 8 x 8 tiles
    let cols = size.0 / TILE_W;
    let mut scratch = RectScratch::default();
    let mut out = RectList::default();

    // Empty dirty slice produces empty RectList and never allocates spill scratch.
    rects_into(&[], cols, size, &mut scratch, &mut out);
    assert!(out.is_empty());
    assert!(out.to_vec().is_empty());
    assert_eq!(scratch.capacity(), 0);

    // <= MAX_RECTS runs stay completely inline with zero spill allocation.
    let inline_dirty = [0u32, 1, 8, 9, 18, 26]; // two stacked rectangles
    rects_into(&inline_dirty, cols, size, &mut scratch, &mut out);
    assert_eq!(
        scratch.capacity(),
        0,
        "inline damage must not allocate spill scratch"
    );
    assert_eq!(out.as_slice(), &[[0, 0, 128, 64], [128, 64, 192, 128]]);

    // > MAX_RECTS disjoint tiles spill into `scratch`, merge to <= MAX_RECTS, and reuse capacity.
    let mut checker = Vec::new();
    for ty in 0..8u32 {
        for tx in 0..8u32 {
            if (tx + ty) % 2 == 0 {
                checker.push(ty * cols + tx);
            }
        }
    }
    rects_into(&checker, cols, size, &mut scratch, &mut out);
    assert!(out.len() <= MAX_RECTS);
    assert!(scratch.capacity() > 0);
    let cap_after_first = scratch.capacity();
    let first_merged = out;
    rects_into(&checker, cols, size, &mut scratch, &mut out);
    assert_eq!(out, first_merged);
    assert_eq!(
        scratch.capacity(),
        cap_after_first,
        "repeated spill must reuse scratch capacity"
    );

    // clear() (called by CpuPainter::forget on buffer swaps) preserves peak_runs so a subsequent
    // active trim_unused() in the same interval keeps actively used spill capacity warm.
    scratch.clear();
    scratch.trim_unused();
    assert!(scratch.capacity() >= 32);
    rects_into(&inline_dirty, cols, size, &mut scratch, &mut out);
    scratch.trim_unused();
    assert_eq!(
        scratch.capacity(),
        0,
        "inline-only window must reclaim unused spill scratch"
    );
}

#[test]
fn rects_into_and_add_merged_match_reference_vec_merge_and_ignore_stale_tail() {
    let size = (512u32, 256u32);
    let cols = size.0 / TILE_W;
    let mut scratch = RectScratch::default();
    let mut out = RectList::default();

    let mut checker = Vec::new();
    for ty in 0..8u32 {
        for tx in 0..8u32 {
            if (tx + ty) % 2 == 0 {
                checker.push(ty * cols + tx);
            }
        }
    }
    let exact_8: Vec<u32> = (0..8).map(|i| i * cols + (i % cols)).collect();
    let exact_9: Vec<u32> = [0u32, 2, 4, 6, 9, 11, 13, 15, 16].to_vec();

    for pattern in [
        &[][..],
        &[0u32, 1, 8, 9][..],
        &exact_8[..],
        &exact_9[..],
        &checker[..],
    ] {
        let mut expected = reference_rects(pattern, cols, size, MAX_RECTS);
        rects_into(pattern, cols, size, &mut scratch, &mut out);
        assert_eq!(
            out.as_slice(),
            expected.as_slice(),
            "rects_into diverged from Vec reference"
        );

        let extra = [32u32, 16, 160, 112];
        out.add_merged(extra);
        expected.push(extra);
        reference_merge(&mut expected, MAX_RECTS);
        assert_eq!(
            out.as_slice(),
            expected.as_slice(),
            "add_merged diverged from Vec reference"
        );
    }

    // Shrinking a reused RectList from 8 entries down to 1 must equal a fresh 1-entry RectList
    // and format only active entries in Debug.
    let mut fresh = RectList::default();
    rects_into(&[0u32], cols, size, &mut scratch, &mut out);
    rects_into(&[0u32], cols, size, &mut scratch, &mut fresh);
    assert_eq!(out, fresh);
    assert_eq!(format!("{out:?}"), format!("{fresh:?}"));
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

#[test]
fn tile_two_pointer_matches_binary_search_with_empty_and_trailing_entries() {
    use super::super::bin::covers;
    use super::{base_hash, bounds_cover, inside, mix, tile};

    let size = (256u32, 128u32);
    let insts = [
        rect([2.0, 2.0, 12.0, 12.0], [0.2, 0.2, 0.2, 0.5]),
        rect([0.0, 0.0, 256.0, 128.0], [0.1, 0.2, 0.3, 1.0]),
        rect([0.0, 0.0, 128.0, 64.0], [0.4, 0.5, 0.6, 0.6]),
        rect([8.0, 8.0, 10.0, 10.0], [0.9, 0.1, 0.1, 0.8]),
        rect([64.0, 32.0, 128.0, 64.0], [0.3, 0.8, 0.2, 0.7]),
        rect([16.0, 16.0, 20.0, 12.0], [0.7, 0.3, 0.9, 0.5]),
        rect([200.0, 100.0, 16.0, 12.0], [0.5, 0.5, 0.5, 0.9]),
    ];
    let (atlas, images) = (Atlas::new(), ImageAtlas::default());
    let scene = Scene::new(&insts, &atlas, &images, size, [0.0, 0.0, 0.0, 1.0]);
    let bins = Bins::of(&scene);
    let (mut each, mut out, mut flats, mut stamps) =
        (Vec::new(), Vec::new(), Vec::new(), ImageStamps::default());
    hashes(&scene, &bins, &mut each, &mut out, &mut flats, &mut stamps, &Spawn(1));
    assert!(flats.len() >= 2);
    assert!(flats.windows(2).all(|w| w[0].0 < w[1].0));
    let base = base_hash(&scene);
    for t in 0..bins.tile_count() {
        let (tx, ty) = (t as u32 % bins.cols, t as u32 / bins.cols);
        let r = [
            (tx * TILE_W) as f32,
            (ty * TILE_H) as f32,
            ((tx + 1) * TILE_W).min(size.0) as f32,
            ((ty + 1) * TILE_H).min(size.1) as f32,
        ];
        let mut want = mix(mix(base, u64::from(bins.covered[t])), u64::from(bins.quiet[t]));
        for &n in bins.tile(t) {
            let idx = n as usize;
            let tok = if bounds_cover(bins.bounds[idx], r)
                && let Ok(k) = flats.binary_search_by_key(&n, |f| f.0)
                && (inside(r, flats[k].1.sure) || covers(Some(&flats[k].1.solid), &flats[k].1.clip, r))
            {
                flats[k].1.token
            } else {
                each[idx]
            };
            want = mix(want, tok);
        }
        assert_eq!(tile(&scene, &bins, &each, t, base, &flats), want, "tile {t} diverged");
    }
}

#[test]
fn tile_gallop_matches_binary_search_with_disjoint_and_sparse_flats() {
    use super::super::bin::covers;
    use super::{base_hash, bounds_cover, gallop_flat, inside, mix, tile};

    let (cols, rows) = (8u32, 5u32);
    let size = (cols * TILE_W, rows * TILE_H);
    // Non-flat strictly before the first flat rect.
    let mut insts = vec![rect([((cols - 2) * TILE_W + 4) as f32, ((rows - 1) * TILE_H + 4) as f32, 10.0, 10.0], [0.2, 0.3, 0.4, 0.5])];
    // One disjoint tile-sized flat rect per tile across the first three rows (24 tiles).
    for t in 0..24u32 {
        let (tx, ty) = (t % cols, t / cols);
        insts.push(rect(
            [(tx * TILE_W) as f32, (ty * TILE_H) as f32, TILE_W as f32, TILE_H as f32],
            [(t as f32 + 1.0) / 32.0, 0.4, 0.6, 0.8],
        ));
    }
    // Second flat rect on tile 0 after a 23-flat gap to exercise exponential galloping.
    insts.push(rect([0.0, 0.0, TILE_W as f32, TILE_H as f32], [0.9, 0.2, 0.1, 0.7]));
    // Non-flat strictly after `last_flat_idx` in the bottom-right tile.
    insts.push(rect([((cols - 1) * TILE_W + 4) as f32, ((rows - 1) * TILE_H + 4) as f32, 10.0, 10.0], [0.5, 0.6, 0.7, 0.9]));

    let (atlas, images) = (Atlas::new(), ImageAtlas::default());
    let scene = Scene::new(&insts, &atlas, &images, size, [0.0, 0.0, 0.0, 1.0]);
    let bins = Bins::of(&scene);
    let (mut each, mut out, mut flats, mut stamps) =
        (Vec::new(), Vec::new(), Vec::new(), ImageStamps::default());
    hashes(&scene, &bins, &mut each, &mut out, &mut flats, &mut stamps, &Spawn(1));
    assert!(flats.len() >= 25);
    for start in 0..=flats.len() {
        for target in 0..=(insts.len() as u32 + 2) {
            let want = start + flats[start..].partition_point(|f| f.0 < target);
            assert_eq!(gallop_flat(&flats, start, target), want, "start={start} target={target}");
        }
    }
    let base = base_hash(&scene);
    for t in 0..bins.tile_count() {
        let (tx, ty) = (t as u32 % bins.cols, t as u32 / bins.cols);
        let r = [
            (tx * TILE_W) as f32,
            (ty * TILE_H) as f32,
            ((tx + 1) * TILE_W).min(size.0) as f32,
            ((ty + 1) * TILE_H).min(size.1) as f32,
        ];
        let mut want = mix(mix(base, u64::from(bins.covered[t])), u64::from(bins.quiet[t]));
        for &n in bins.tile(t) {
            let idx = n as usize;
            let tok = if bounds_cover(bins.bounds[idx], r)
                && let Ok(k) = flats.binary_search_by_key(&n, |f| f.0)
                && (inside(r, flats[k].1.sure) || covers(Some(&flats[k].1.solid), &flats[k].1.clip, r))
            {
                flats[k].1.token
            } else {
                each[idx]
            };
            want = mix(want, tok);
        }
        assert_eq!(tile(&scene, &bins, &each, t, base, &flats), want, "tile {t} diverged");
    }
    assert_eq!(
        tile(&scene, &bins, &each, 0, base, &[]),
        bins.tile(0).iter().fold(
            mix(mix(base, u64::from(bins.covered[0])), u64::from(bins.quiet[0])),
            |h, &n| mix(h, each[n as usize]),
        ),
    );
}
