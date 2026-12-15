use super::super::{CpuPainter, Scene, Target, paint};
use super::propagate_backdrop_damage as propagate_blur_damage;
use crate::pixels::ImageAtlas;
use super::super::bin::{Bins, TILE_H, TILE_W};
use crate::render::{Instance, KIND_BACKDROP_BLUR, KIND_RECT, NO_CLIP};
use crate::text::Atlas;

const CLEAR: [f32; 4] = [0.06, 0.08, 0.12, 1.0];

fn rect(bounds: [f32; 4], fill: [f32; 4]) -> Instance {
    rect_clipped(bounds, fill, NO_CLIP)
}

fn rect_clipped(bounds: [f32; 4], fill: [f32; 4], clip: [f32; 4]) -> Instance {
    Instance {
        rect: bounds,
        radii: [0.0; 4],
        fill,
        border: [0.0; 4],
        params: [0.0, KIND_RECT, 0.0, 1.0],
        uv: [0.0; 4],
        clip,
        fade: [0; 4],
    }
}

fn blur(bounds: [f32; 4], sigma: f32, alpha: f32) -> Instance {
    Instance {
        rect: bounds,
        radii: [6.0; 4],
        fill: [0.0, 0.0, 0.0, alpha],
        border: [0.0; 4],
        params: [sigma, KIND_BACKDROP_BLUR, 0.0, 1.0],
        uv: [0.0; 4],
        clip: NO_CLIP,
        fade: [0; 4],
    }
}

fn full_frame(instances: &[Instance], size: (u32, u32)) -> Vec<u8> {
    let (atlas, images) = (Atlas::new(), ImageAtlas::default());
    let scene = Scene::new(instances, &atlas, &images, size, CLEAR).srgb_blend(true);
    let mut out = vec![0u8; (size.0 * size.1 * 4) as usize];
    paint(&scene, &mut Target::new(&mut out, size.0, size.1), 1)
        .expect("full-frame CPU paint must succeed");
    out
}

/// High-contrast backdrop + 3 cascading overlapping frosted panels (A, B, C in paint order)
/// plus a disjoint 4th frosted panel (D) separated by a clean tile column.
///
/// With `sigma = 6.0`, `reach = 20.0`:
/// - Blur A: rect `[8..104]`, region `[0..124]` -> tile cols `0..=1`
/// - Blur B: rect `[100..196]`, region `[80..216]` -> tile cols `1..=3` (overlaps A in col 1)
/// - Blur C: rect `[192..288]`, region `[172..308]` -> tile cols `2..=4` (overlaps B in cols 2..=3)
/// - Clean gap: tile col `5` (`x = 320..384`)
/// - Blur D: rect `[408..488]`, region `[388..508]` -> tile cols `6..=7` (disjoint)
fn cascading_scene(
    left_badge: ([f32; 4], [f32; 4]),
    mid_badge: ([f32; 4], [f32; 4]),
    right_badge: ([f32; 4], [f32; 4]),
    extra: &[Instance],
) -> Vec<Instance> {
    let (w, h) = (512u32, 64u32);
    let mut out = Vec::new();
    for y in (0..h).step_by(8) {
        for x in (0..w).step_by(8) {
            let fill = if ((x / 8) + (y / 8)) % 2 == 0 {
                [0.88, 0.14, 0.12, 1.0]
            } else {
                [0.10, 0.78, 0.86, 1.0]
            };
            out.push(rect([x as f32, y as f32, 8.0, 8.0], fill));
        }
    }
    out.push(rect(left_badge.0, left_badge.1));
    out.push(rect(mid_badge.0, mid_badge.1));
    out.push(rect(right_badge.0, right_badge.1));
    out.extend_from_slice(extra);

    // Three cascading frosted panels (blur + premultiplied translucent tint overlay so sampling
    // previous-frame post-blur/post-tint pixels would produce strong compounding halos).
    out.push(blur([8.0, 8.0, 96.0, 48.0], 6.0, 0.92));
    out.push(rect([8.0, 8.0, 96.0, 48.0], [0.35, 0.08, 0.05, 0.45]));

    out.push(blur([100.0, 8.0, 96.0, 48.0], 6.0, 0.90));
    out.push(rect([100.0, 8.0, 96.0, 48.0], [0.05, 0.32, 0.10, 0.45]));

    out.push(blur([192.0, 8.0, 96.0, 48.0], 6.0, 0.88));
    out.push(rect([192.0, 8.0, 96.0, 48.0], [0.06, 0.10, 0.38, 0.45]));

    // Disjoint panel in tile cols 6..=7.
    out.push(blur([408.0, 8.0, 80.0, 48.0], 6.0, 0.90));
    out.push(rect([408.0, 8.0, 80.0, 48.0], [0.30, 0.25, 0.05, 0.40]));
    out
}

#[test]
fn cascading_backdrop_blurs_forward_damage_matches_full_frame() {
    let size = (512u32, 64u32);
    let (atlas, images) = (Atlas::new(), ImageAtlas::default());
    let mut painter = CpuPainter::new(2);
    let mut buf = vec![0u8; (size.0 * size.1 * 4) as usize];

    let frames = [
        cascading_scene(
            ([4.0, 12.0, 20.0, 20.0], [0.95, 0.95, 0.10, 1.0]),
            ([140.0, 16.0, 18.0, 18.0], [0.20, 0.20, 0.90, 1.0]),
            ([272.0, 16.0, 20.0, 20.0], [0.90, 0.10, 0.85, 1.0]),
            &[],
        ),
        // Non-recolour change in col 0 (under Blur A only): moved badge + added quad.
        cascading_scene(
            ([12.0, 24.0, 24.0, 24.0], [0.10, 0.95, 0.20, 1.0]),
            ([140.0, 16.0, 18.0, 18.0], [0.20, 0.20, 0.90, 1.0]),
            ([272.0, 16.0, 20.0, 20.0], [0.90, 0.10, 0.85, 1.0]),
            &[rect([2.0, 2.0, 14.0, 14.0], [1.0, 1.0, 1.0, 1.0])],
        ),
        // Repeat updates in col 0 to verify zero multi-frame compounding smear.
        cascading_scene(
            ([20.0, 10.0, 22.0, 36.0], [0.05, 0.05, 0.05, 1.0]),
            ([140.0, 16.0, 18.0, 18.0], [0.20, 0.20, 0.90, 1.0]),
            ([272.0, 16.0, 20.0, 20.0], [0.90, 0.10, 0.85, 1.0]),
            &[],
        ),
        cascading_scene(
            ([6.0, 28.0, 28.0, 18.0], [0.98, 0.45, 0.05, 1.0]),
            ([140.0, 16.0, 18.0, 18.0], [0.20, 0.20, 0.90, 1.0]),
            ([272.0, 16.0, 20.0, 20.0], [0.90, 0.10, 0.85, 1.0]),
            &[rect([30.0, 8.0, 16.0, 16.0], [0.95, 0.05, 0.95, 1.0])],
        ),
    ];

    for (idx, insts) in frames.iter().enumerate() {
        let scene = Scene::new(insts, &atlas, &images, size, CLEAR).srgb_blend(true);
        let painted = painter
            .paint(&scene, &mut Target::new(&mut buf, size.0, size.1))
            .expect("partial-damage paint must succeed");
        if idx > 0 {
            assert!(
                painted.dirty_tiles < painted.tiles,
                "frame {idx}: disjoint blur column should stay clean (dirty={}, total={})",
                painted.dirty_tiles,
                painted.tiles,
            );
            assert_eq!(
                painted.dirty_tiles, 10,
                "frame {idx}: expected cols 0..=4 (5x2 = 10 tiles) dirty",
            );
        }
        assert_eq!(
            buf,
            full_frame(insts, size),
            "frame {idx}: forward cascading BackdropBlur partial render drifted from full frame",
        );
    }
}

#[test]
fn cascading_backdrop_blurs_reverse_damage_matches_full_frame() {
    let size = (512u32, 64u32);
    let (atlas, images) = (Atlas::new(), ImageAtlas::default());
    let mut painter = CpuPainter::new(2);
    let mut buf = vec![0u8; (size.0 * size.1 * 4) as usize];

    let frames = [
        cascading_scene(
            ([8.0, 14.0, 20.0, 20.0], [0.95, 0.95, 0.10, 1.0]),
            ([140.0, 16.0, 18.0, 18.0], [0.20, 0.20, 0.90, 1.0]),
            ([270.0, 12.0, 20.0, 20.0], [0.90, 0.10, 0.85, 1.0]),
            &[],
        ),
        // Non-recolour change in col 4 (under Blur C only): must propagate C -> B -> A.
        cascading_scene(
            ([8.0, 14.0, 20.0, 20.0], [0.95, 0.95, 0.10, 1.0]),
            ([140.0, 16.0, 18.0, 18.0], [0.20, 0.20, 0.90, 1.0]),
            ([264.0, 28.0, 26.0, 22.0], [0.10, 0.98, 0.30, 1.0]),
            &[rect([290.0, 4.0, 14.0, 14.0], [1.0, 1.0, 1.0, 1.0])],
        ),
        cascading_scene(
            ([8.0, 14.0, 20.0, 20.0], [0.95, 0.95, 0.10, 1.0]),
            ([140.0, 16.0, 18.0, 18.0], [0.20, 0.20, 0.90, 1.0]),
            ([276.0, 6.0, 18.0, 42.0], [0.02, 0.02, 0.02, 1.0]),
            &[],
        ),
    ];

    for (idx, insts) in frames.iter().enumerate() {
        let scene = Scene::new(insts, &atlas, &images, size, CLEAR).srgb_blend(true);
        let painted = painter
            .paint(&scene, &mut Target::new(&mut buf, size.0, size.1))
            .expect("partial-damage paint must succeed");
        if idx > 0 {
            assert_eq!(
                painted.dirty_tiles, 10,
                "frame {idx}: reverse cascade must dirty cols 0..=4 (10 tiles) and keep col 5 + D clean",
            );
        }
        assert_eq!(
            buf,
            full_frame(insts, size),
            "frame {idx}: reverse cascading BackdropBlur partial render drifted from full frame",
        );
    }
}

#[test]
fn cascading_backdrop_blurs_recoloured_fast_path_matches_full_frame() {
    let size = (512u32, 64u32);
    let (atlas, images) = (Atlas::new(), ImageAtlas::default());
    let mut painter = CpuPainter::new(2);
    let mut buf = vec![0u8; (size.0 * size.1 * 4) as usize];

    let left = [10.0, 14.0, 20.0, 20.0];
    let mid = [142.0, 18.0, 18.0, 18.0];
    let right = [272.0, 16.0, 20.0, 20.0];

    let frames = [
        cascading_scene((left, [0.95, 0.95, 0.10, 1.0]), (mid, [0.20, 0.20, 0.90, 1.0]), (right, [0.90, 0.10, 0.85, 1.0]), &[]),
        // Reverse trigger in recoloured() fast path (col 4 under Blur C -> B -> A).
        cascading_scene((left, [0.95, 0.95, 0.10, 1.0]), (mid, [0.20, 0.20, 0.90, 1.0]), (right, [0.05, 0.95, 0.15, 1.0]), &[]),
        // Forward trigger in recoloured() fast path (col 0 under Blur A -> B -> C).
        cascading_scene((left, [0.05, 0.15, 0.98, 1.0]), (mid, [0.20, 0.20, 0.90, 1.0]), (right, [0.05, 0.95, 0.15, 1.0]), &[]),
        // Middle trigger in recoloured() fast path (col 2 under Blur B -> A and C).
        cascading_scene((left, [0.05, 0.15, 0.98, 1.0]), (mid, [0.98, 0.98, 0.98, 1.0]), (right, [0.05, 0.95, 0.15, 1.0]), &[]),
        // Second reverse trigger to catch any compounding drift in recoloured().
        cascading_scene((left, [0.05, 0.15, 0.98, 1.0]), (mid, [0.98, 0.98, 0.98, 1.0]), (right, [0.02, 0.02, 0.02, 1.0]), &[]),
    ];

    for (idx, insts) in frames.iter().enumerate() {
        let scene = Scene::new(insts, &atlas, &images, size, CLEAR).srgb_blend(true);
        let painted = painter
            .paint(&scene, &mut Target::new(&mut buf, size.0, size.1))
            .expect("paint must succeed");
        if idx > 0 {
            assert_eq!(painted.report.binned, 0, "frame {idx}: expected recoloured() fast path");
            assert_eq!(painted.dirty_tiles, 10, "frame {idx}: expected cols 0..=4 (10 tiles) dirty");
        }
        assert_eq!(
            buf,
            full_frame(insts, size),
            "frame {idx}: recoloured() cascading BackdropBlur drifted from full frame",
        );
    }
}

#[test]
fn two_backdrop_blurs_region_overlap_and_exact_tile_boundary_match_full_frame() {
    let size = (256u32, 64u32);
    let (atlas, images) = (Atlas::new(), ImageAtlas::default());
    let mut painter = CpuPainter::new(2);
    let mut buf = vec![0u8; (size.0 * size.1 * 4) as usize];

    // Blur B has sigma = 4.0 -> reach = 14.0, rect.x0 = 78.0 -> rec.region[0] = 64.0 (exact tile
    // boundary between col 0 and col 1). Its first down-pass bilinear clamp samples pixel x = 63
    // in col 0 with weight 0.5. Blur A sits in col 0 ([4..50], region [0..64]), completely
    // disjoint from Blur B's unpadded region, and `edge_strip` is clipped strictly to col 0 so
    // only the 1 px bilinear border couples col 0 and col 1.
    let make_scene = |edge_color: [f32; 4], blur_a_width: f32, extra_right: Option<Instance>| {
        let mut out = vec![
            rect_clipped([0.0, 0.0, 64.0, 64.0], [0.18, 0.18, 0.22, 1.0], [0.0, 0.0, 64.0, 64.0]),
            rect_clipped([48.0, 0.0, 16.0, 64.0], edge_color, [0.0, 0.0, 64.0, 64.0]),
            rect([64.0, 0.0, 64.0, 64.0], [0.10, 0.25, 0.85, 1.0]),
            rect([128.0, 0.0, 128.0, 64.0], [0.85, 0.70, 0.12, 1.0]),
            blur([4.0, 8.0, blur_a_width, 48.0], 4.0, 0.92),
            rect([4.0, 8.0, blur_a_width, 48.0], [0.35, 0.05, 0.30, 0.45]),
            blur([78.0, 8.0, 44.0, 48.0], 4.0, 0.92),
            rect([78.0, 8.0, 44.0, 48.0], [0.05, 0.35, 0.25, 0.45]),
        ];
        if let Some(inst) = extra_right {
            out.insert(4, inst);
        }
        out
    };

    // f1 -> f2: recolour strip strictly in col 0 touching pixel x = 63 against Blur B's x = 64 edge.
    let f1 = make_scene([0.95, 0.12, 0.10, 1.0], 46.0, None);
    let f2 = make_scene([0.10, 0.95, 0.18, 1.0], 46.0, None);
    // f3: disjoint bounds ([4..60] vs [78..122]) whose dilated regions overlap ([0..74] vs [64..136]).
    let f3 = make_scene([0.10, 0.95, 0.18, 1.0], 56.0, Some(rect([96.0, 12.0, 20.0, 20.0], [1.0, 0.2, 0.0, 1.0])));

    for (idx, insts) in [&f1, &f2, &f3].into_iter().enumerate() {
        let scene = Scene::new(insts, &atlas, &images, size, CLEAR).srgb_blend(true);
        painter
            .paint(&scene, &mut Target::new(&mut buf, size.0, size.1))
            .expect("paint must succeed");
        assert_eq!(
            buf,
            full_frame(insts, size),
            "frame {idx}: tile-boundary adjacent BackdropBlur drifted from full frame",
        );
    }
}

#[test]
fn scroll_shift_straddling_overlapping_backdrop_blurs_matches_full_frame() {
    let size = (384u32, 320u32); // 6x10 = 60 tiles
    let clip = [0.0, 0.0, 256.0, 320.0];
    let (atlas, images) = (Atlas::new(), ImageAtlas::default());
    let mut painter = CpuPainter::new(2);
    let mut buf = vec![0u8; (size.0 * size.1 * 4) as usize];

    let make_scene = |scroll_y: f32| {
        let mut out = vec![
            rect([0.0, 0.0, 384.0, 320.0], [0.12, 0.14, 0.18, 1.0]),
        ];
        // Scrolling rows inside x = 0..192 (leaving x = 192..256 uniform under Blur A so A's
        // hash inside the scroll clip stays unchanged while `touched(s, t)` still dirties it).
        for row in 0..16 {
            let y = row as f32 * 24.0 + scroll_y;
            let shade = if row % 2 == 0 { [0.85, 0.22, 0.18, 1.0] } else { [0.18, 0.72, 0.85, 1.0] };
            out.push(rect_clipped([8.0, y, 160.0, 16.0], shade, clip));
        }
        // High-contrast static stripes behind the right-side overlapping frosted panels.
        for x in (256..384).step_by(8) {
            let fill = if (x / 8) % 2 == 0 { [0.92, 0.82, 0.12, 1.0] } else { [0.14, 0.20, 0.82, 1.0] };
            out.push(rect([x as f32, 64.0, 8.0, 128.0], fill));
        }
        // Blur A straddles the scroll clip right edge (x = 256) and overlaps Blur B outside it.
        out.push(blur([236.0, 80.0, 64.0, 80.0], 6.0, 0.90));
        out.push(rect([236.0, 80.0, 64.0, 80.0], [0.35, 0.10, 0.10, 0.45]));
        out.push(blur([288.0, 80.0, 72.0, 80.0], 6.0, 0.90));
        out.push(rect([288.0, 80.0, 72.0, 80.0], [0.10, 0.10, 0.35, 0.45]));
        out
    };

    for (idx, sy) in [0.0f32, -32.0, -64.0, -32.0].into_iter().enumerate() {
        let insts = make_scene(sy);
        let scene = Scene::new(&insts, &atlas, &images, size, CLEAR).srgb_blend(true);
        painter
            .paint(&scene, &mut Target::new(&mut buf, size.0, size.1))
            .expect("scroll paint must succeed");
        assert_eq!(
            buf,
            full_frame(&insts, size),
            "frame {idx}: scroll straddling overlapping BackdropBlurs drifted from full frame",
        );
    }
}

#[test]
fn propagate_blur_damage_handles_reverse_chain_and_preserves_disjoint_blurs() {
    let size = (512u32, 32u32); // 8x1 tiles
    let insts = [
        blur([8.0, 4.0, 96.0, 24.0], 6.0, 1.0),    // cols 0..=1
        blur([100.0, 4.0, 96.0, 24.0], 6.0, 1.0),  // cols 1..=3
        blur([192.0, 4.0, 96.0, 24.0], 6.0, 1.0),  // cols 2..=4
        blur([408.0, 4.0, 80.0, 24.0], 6.0, 1.0),  // cols 6..=7
    ];
    let (atlas, images) = (Atlas::new(), ImageAtlas::default());
    let scene = Scene::new(&insts, &atlas, &images, size, CLEAR).srgb_blend(true);
    let bins = Bins::of(&scene);
    assert_eq!((bins.cols, bins.rows), (512 / TILE_W, 32 / TILE_H));

    // Clean mask stays clean.
    let mut dirty = vec![false; bins.tile_count()];
    propagate_blur_damage(&bins, &mut dirty);
    assert!(dirty.iter().all(|&d| !d));

    // Single dirty tile at tail of reverse chain expands cols 0..=4 only.
    dirty[4] = true;
    propagate_blur_damage(&bins, &mut dirty);
    assert_eq!(dirty, vec![true, true, true, true, true, false, false, false]);

    // Empty blurs list is a no-op.
    let empty_scene = Scene::new(&[], &atlas, &images, size, CLEAR).srgb_blend(true);
    let empty_bins = Bins::of(&empty_scene);
    let mut single = vec![false, true, false, false, false, false, false, false];
    propagate_blur_damage(&empty_bins, &mut single);
    assert_eq!(single, vec![false, true, false, false, false, false, false, false]);
}

#[test]
fn raster_extra_threads_scales_with_dense_localized_damage() {
    use super::raster_extra_threads;

    let size = (256u32, 64u32); // 4x2 = 8 tiles
    let (atlas, images) = (Atlas::new(), ImageAtlas::default());

    // Sparse localized damage (4 tiles, 4 total instances) stays on the caller thread.
    let sparse = [rect([2.0, 2.0, 200.0, 20.0], [0.5, 0.2, 0.2, 0.5])];
    let sparse_bins = Bins::of(&Scene::new(&sparse, &atlas, &images, size, CLEAR).srgb_blend(true));
    assert_eq!(raster_extra_threads(8, &[0, 1, 2, 3], &sparse_bins), 0);

    // Dense localized damage (4 tiles, 2,400 binned translucent instances) wakes up to dirty-1=3 workers.
    let dense: Vec<Instance> = (0..600).map(|_| rect([2.0, 2.0, 200.0, 20.0], [0.1, 0.2, 0.3, 0.2])).collect();
    let dense_bins = Bins::of(&Scene::new(&dense, &atlas, &images, size, CLEAR).srgb_blend(true));
    assert_eq!(raster_extra_threads(8, &[0, 1, 2, 3], &dense_bins), 3);
    assert_eq!(raster_extra_threads(8, &[0], &dense_bins), 0);
    assert_eq!(raster_extra_threads(1, &[0, 1, 2, 3], &dense_bins), 0);
}

#[test]
fn cpu_painter_reuses_worker_and_caller_scratch_and_releases_on_give_back() {
    let size = (512u32, 256u32); // 8x8 = 64 tiles -> wakes worker 1 on a 2-thread pool
    let (atlas, images) = (Atlas::new(), ImageAtlas::default());
    let mut painter = CpuPainter::new(2);
    assert_eq!(painter.scratch_stats().slots, 2);
    assert_eq!(painter.scratch_stats().populated, 0);

    let mut buf = vec![0u8; size.0 as usize * size.1 as usize * 4];
    for frame in 0..4u32 {
        let shade = 0.2 + frame as f32 * 0.15;
        let insts = [
            rect([0.0, 0.0, 512.0, 256.0], [shade, 0.3, 0.5, 1.0]),
            rect([16.0, 16.0, 480.0, 224.0], [0.8, 0.2, 0.4, 0.5]),
        ];
        let scene = Scene::new(&insts, &atlas, &images, size, CLEAR).srgb_blend(true);
        painter.paint(&scene, &mut Target::new(&mut buf, size.0, size.1)).expect("paint");
        assert_eq!(buf, full_frame(&insts, size), "frame {frame} drifted from full_frame");
    }
    let warm = painter.scratch_stats();
    assert!(warm.populated >= 1 && warm.populated <= 2);
    assert!(warm.hits >= 3, "expected steady-state scratch reuse hits, got {warm:?}");
    let misses_after_warm = warm.misses;

    // One more full-frame repaint must hit existing worker/caller slots with zero new misses.
    let insts = [rect([0.0, 0.0, 512.0, 256.0], [0.9, 0.6, 0.1, 1.0])];
    let scene = Scene::new(&insts, &atlas, &images, size, CLEAR).srgb_blend(true);
    painter.paint(&scene, &mut Target::new(&mut buf, size.0, size.1)).expect("paint");
    let after = painter.scratch_stats();
    assert_eq!(after.misses, misses_after_warm, "steady repaint must not allocate new scratch slots");
    assert!(after.hits > warm.hits);

    // Hidden rest give_back(true) drops all retained worker & caller scratch buffers.
    let mut resident = std::collections::HashMap::new();
    painter.give_back(true, &mut resident);
    let rested = painter.scratch_stats();
    assert_eq!(rested.populated, 0);
    assert_eq!(rested.retained_bytes, 0);
}

#[cfg(all(feature = "png", not(all(target_arch = "wasm32", target_os = "unknown"))))]
#[test]
fn cpu_painter_reading_released_gpu_only_image_triggers_reload_and_repaints() {
    use std::sync::{Arc, mpsc};
    use std::time::Duration;
    use crate::pixels::Backing;
    use crate::render::{KIND_IMAGE, instance::shader_consts as sc};
    use crate::{ImageCache, ImageLimits};

    let (tx, rx) = mpsc::channel();
    let cache = ImageCache::new(Arc::new(move || {
        tx.send(()).ok();
    }));

    // Encode a solid 16x16 opaque RGBA PNG ([200, 40, 60, 255]).
    let mut png_bytes = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut png_bytes, 16, 16);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        let mut writer = enc.write_header().expect("png header");
        writer.write_image_data(&[200u8, 40, 60, 255].repeat(16 * 16)).expect("png data");
    }

    let img = cache.load_with_limits(
        png_bytes,
        ImageLimits::new().with_mips(false).with_gpu_only(true),
    );
    assert_eq!(img.wait(), Ok([16, 16]));
    assert!(rx.try_recv().is_ok(), "initial decode wake must arrive before wait() returns");
    while rx.try_recv().is_ok() {}

    // Upload to a GPU-backed atlas so CPU pixels are released while the slot remains live.
    let mut images = ImageAtlas::default();
    images.set_backing(Backing::Gpu);
    let placed = images.place(img.pixels(), [16.0, 16.0]).expect("place gpu_only image");
    images.drain_page_uploads(placed.page, false, |_, _, _, _, _| {});
    assert_eq!(img.decoded_bytes(), 0);
    assert!(images.pages[placed.page].dirty.is_none());

    let size = (64u32, 32u32);
    let black = [0.0, 0.0, 0.0, 1.0];
    let atlas = Atlas::new();
    let insts = [Instance {
        rect: [0.0, 0.0, 16.0, 16.0],
        radii: [0.0; 4],
        fill: [0.0, 0.0, 0.0, 1.0],
        border: [0.0; 4],
        params: [placed.page as f32, KIND_IMAGE, sc::IMAGE_FLAG_PREMULTIPLIED as f32, 1.0],
        uv: placed.rect.map(|v| v as f32),
        clip: NO_CLIP,
        fade: [0; 4],
    }];

    // Frame 1: CpuPainter paints via read_page_rgba() fallback -> triggers async reload.
    let mut painter = CpuPainter::new(1);
    let mut buf = vec![0u8; (size.0 * size.1 * 4) as usize];
    painter
        .paint(&Scene::new(&insts, &atlas, &images, size, black).srgb_blend(true), &mut Target::new(&mut buf, size.0, size.1))
        .expect("frame 1 paint");
    let center = ((8 * size.0 + 8) * 4) as usize;
    assert_eq!(&buf[center..center + 4], &[0, 0, 0, 255], "frame 1 draws transparent before reload");
    assert!(
        rx.recv_timeout(Duration::from_secs(5)).is_ok(),
        "CpuPainter read_page_rgba() fallback must trigger gpu_only reload"
    );
    assert_eq!(img.decoded_bytes(), 16 * 16 * 4);

    // Frame 2: same CpuPainter and identical instances repaint once reloaded pixels arrive.
    let p2 = painter
        .paint(&Scene::new(&insts, &atlas, &images, size, black).srgb_blend(true), &mut Target::new(&mut buf, size.0, size.1))
        .expect("frame 2 paint");
    assert!(p2.dirty_tiles > 0, "reloaded gpu_only image must dirty and repaint its tile");
    let mut expected = vec![0u8; (size.0 * size.1 * 4) as usize];
    paint(&Scene::new(&insts, &atlas, &images, size, black).srgb_blend(true), &mut Target::new(&mut expected, size.0, size.1), 1)
        .expect("reference paint");
    assert_eq!(buf, expected);
    // BGRA8 target: R=200 -> buf[center+2], G=40 -> buf[center+1], B=60 -> buf[center].
    assert!(buf[center] > 40 && buf[center + 2] > 180, "reloaded pixel must be painted: {:?}", &buf[center..center + 4]);

    // Frame 3: steady frame with unchanged reloaded pixels repaints 0 tiles.
    let p3 = painter
        .paint(&Scene::new(&insts, &atlas, &images, size, black).srgb_blend(true), &mut Target::new(&mut buf, size.0, size.1))
        .expect("frame 3 paint");
    assert_eq!(p3.dirty_tiles, 0, "unchanged reconstructed page must stay clean");
}

#[test]
fn cpu_painter_give_back_releases_prev_and_scratch_without_thrashing_active_frames() {
    use std::collections::HashMap;

    let size = (256u32, 128u32);
    let tiles = (size.0.div_ceil(TILE_W) * size.1.div_ceil(TILE_H)) as usize;
    let (atlas, images) = (Atlas::new(), ImageAtlas::default());
    let mut painter = CpuPainter::new(1);
    let mut buf = vec![0u8; (size.0 * size.1 * 4) as usize];
    let mut resident = HashMap::new();

    let make_scene = |dx: f32, first_fill: [f32; 4]| -> Vec<Instance> {
        let mut out = Vec::with_capacity(64);
        out.push(rect([4.0 + dx, 4.0, 20.0, 20.0], first_fill));
        for i in 1..64usize {
            let x = ((i * 19) % 220) as f32 + dx;
            let y = ((i * 13) % 100) as f32;
            out.push(rect([x, y, 16.0, 12.0], [0.2, 0.4, 0.7, 1.0]));
        }
        out
    };

    // Frame 1 + structural Frame 2 (full path -> populates `spare_bins`) + localized-patch Frame 3
    // (crosses tile boundaries -> populates `patch_scratch`) + recoloured Frame 4 populate `prev`
    // and every scratch vector.
    let f1 = make_scene(0.0, [0.8, 0.2, 0.2, 1.0]);
    let mut f2_full = make_scene(1.0, [0.8, 0.2, 0.2, 1.0]);
    f2_full.push(rect([220.0, 100.0, 16.0, 12.0], [0.5, 0.5, 0.2, 1.0]));
    let mut f2_patch = make_scene(20.0, [0.8, 0.2, 0.2, 1.0]);
    f2_patch.push(rect([220.0, 100.0, 16.0, 12.0], [0.5, 0.5, 0.2, 1.0]));
    let mut f3 = make_scene(20.0, [0.2, 0.8, 0.2, 1.0]);
    f3.push(rect([220.0, 100.0, 16.0, 12.0], [0.5, 0.5, 0.2, 1.0]));
    for insts in [&f1, &f2_full, &f2_patch, &f3] {
        let scene = Scene::new(insts, &atlas, &images, size, CLEAR).srgb_blend(true);
        painter.paint(&scene, &mut Target::new(&mut buf, size.0, size.1)).unwrap();
    }
    // Active soft trim keeps `prev` and scratch warm so active frames never reallocate.
    painter.trim_unused(&mut resident);
    assert!(painter.prev.is_some());
    assert_eq!(painter.hashes.len(), tiles);
    assert!(painter.next.capacity() > 0);
    assert!(painter.each.capacity() > 0);
    assert!(painter.changed.capacity() > 0);
    assert!(painter.marked.capacity() > 0);
    assert!(painter.patch_scratch.retained_bytes() > 0);
    assert!(painter.spare_bins.bounds.capacity() > 0);
    assert!(painter.redo.capacity() > 0);

    // Visible idle rest (`give_back(false)`) frees `prev` and scratch while keeping tile `hashes`.
    assert!(!painter.give_back(false, &mut resident));
    assert!(painter.prev.is_none());
    assert_eq!(painter.next.capacity(), 0);
    assert_eq!(painter.each.capacity(), 0);
    assert_eq!(painter.dirty.capacity(), 0);
    assert!(painter.dirty_rects.is_empty());
    assert_eq!(painter.rect_scratch.capacity(), 0);
    assert_eq!(painter.changed.capacity(), 0);
    assert_eq!(painter.marked.capacity(), 0);
    assert_eq!(painter.patch_scratch.retained_bytes(), 0);
    assert_eq!(painter.spare_bins.bounds.capacity(), 0);
    assert_eq!(painter.flats.capacity(), 0);
    assert_eq!(painter.redo.capacity(), 0);
    assert_eq!(painter.hashes.len(), tiles, "tile hashes stay intact for incremental wake");

    // Waking on the unchanged scene skips every tile and rebuilds `prev` cleanly.
    let scene3 = Scene::new(&f3, &atlas, &images, size, CLEAR).srgb_blend(true);
    let wake = painter.paint(&scene3, &mut Target::new(&mut buf, size.0, size.1)).unwrap();
    assert_eq!(wake.dirty_tiles, 0);
    assert!(wake.rects.is_empty());
    assert!(painter.prev.is_some());
    assert_eq!(buf, full_frame(&f3, size));

    // Hidden rest (`give_back(true)`) releases tile hashes too and repaints whole cleanly on wake.
    assert!(!painter.give_back(true, &mut resident));
    assert!(painter.prev.is_none());
    assert_eq!(painter.hashes.capacity(), 0);
    assert!(painter.flags.is_none());
    assert_eq!(painter.size, (0, 0));
    assert_eq!(painter.stride, 0);

    buf.fill(0);
    let restored = painter.paint(&scene3, &mut Target::new(&mut buf, size.0, size.1)).unwrap();
    assert_eq!(restored.dirty_tiles, tiles);
    assert_eq!(buf, full_frame(&f3, size));
}

#[test]
fn cpu_painter_reuses_layer_scroll_blur_recolour_and_fill_scratch_and_reclaims_on_trim_and_rest() {
    use crate::FontSmoothing;
    use crate::render::LayerSpec;
    use crate::text::TextSystem;
    use crate::tok::TextStyle;

    let size = (384u32, 320u32); // 6x10 = 60 tiles
    // Keep scroll clip strictly disjoint from the blur at x = 264 (sigma = 6 -> 21 px reach down to x = 243).
    let clip = [0.0, 0.0, 192.0, 320.0];
    let images = ImageAtlas::default();
    let mut text = TextSystem::default();
    text.set_font_smoothing(FontSmoothing::WindfoilChromium);
    super::super::attach_text(&mut text.atlas);

    let mut painter = CpuPainter::new(2);
    let mut buf = vec![0u8; (size.0 * size.1 * 4) as usize];
    let mut resident = std::collections::HashMap::new();

    // 1. Fill glyph masks through CpuPainter::fill_masks -> populates fill_scratch.
    text.begin_frame();
    let style = TextStyle::new(14.0, 400.0);
    let layout = text.layout_rich("Steady CPU scratch reuse", &[], style, 1.0, None);
    let mut quads = Vec::new();
    text.glyphs_for_layout(&layout, 1.0, [0.0, 0.0], true, &mut quads);
    let fill_rep = painter.fill_masks(&mut text.atlas);
    assert!(fill_rep.masks > 0);
    assert!(painter.fill_scratch.get_mut().unwrap().retained_bytes() > 0);
    // Calling fill_masks with no pending fills is a zero-work early-out.
    assert_eq!(painter.fill_masks(&mut text.atlas).masks, 0);

    // 2. Scene combining nested Show::Render translucent layers, scrollable rows, and cascading
    // backdrop blurs exercises worker_scratch, scroll_scratch, blur_scratch, and flats reuse.
    let make_scene = |scroll_y: f32, badge_fill: [f32; 4]| -> Vec<Instance> {
        let mut out = vec![rect([0.0, 0.0, 384.0, 320.0], [0.12, 0.14, 0.18, 1.0])];
        for row in 0..24 {
            let y = row as f32 * 24.0 + scroll_y;
            let shade = [0.12 + row as f32 * 0.035, 0.20 + (row % 5) as f32 * 0.14, 0.90 - row as f32 * 0.03, 1.0];
            out.push(rect_clipped([8.0, y, 160.0, 16.0], shade, clip));
        }
        // Nested Show::Render translucent layers (depth 2).
        out.push(Instance::begin_layer([260.0, 12.0, 112.0, 56.0], NO_CLIP, LayerSpec { opacity: 0.75, ..LayerSpec::default() }));
        out.push(rect([264.0, 16.0, 104.0, 48.0], [0.25, 0.45, 0.85, 1.0]));
        out.push(Instance::begin_layer([272.0, 20.0, 88.0, 36.0], NO_CLIP, LayerSpec { opacity: 0.6, ..LayerSpec::default() }));
        out.push(rect([276.0, 24.0, 80.0, 28.0], badge_fill));
        out.push(Instance::end_layer());
        out.push(Instance::end_layer());
        // Static backdrop + overlapping frosted blur panels.
        for x in (256..384).step_by(8) {
            let fill = if (x / 8) % 2 == 0 { [0.92, 0.82, 0.12, 1.0] } else { [0.14, 0.20, 0.82, 1.0] };
            out.push(rect([x as f32, 80.0, 8.0, 120.0], fill));
        }
        out.push(blur([264.0, 96.0, 56.0, 80.0], 6.0, 0.90));
        out.push(blur([312.0, 96.0, 56.0, 80.0], 6.0, 0.88));
        out
    };

    // Frame 0: initial paint populates worker scratch (including layer tiles) and blur scratch.
    let f0 = make_scene(0.0, [0.95, 0.35, 0.15, 1.0]);
    painter
        .paint(&Scene::new(&f0, &text.atlas, &images, size, CLEAR).srgb_blend(true), &mut Target::new(&mut buf, size.0, size.1))
        .expect("frame 0");
    assert_eq!(buf, full_frame(&f0, size));
    assert!(painter.blur_scratch.retained_bytes() > 0);

    // Frame 1 & 2: scroll shifts populate and reuse scroll_scratch with bit-exact pixels.
    for sy in [-32.0f32, -64.0] {
        let fs = make_scene(sy, [0.95, 0.35, 0.15, 1.0]);
        let painted = painter
            .paint(&Scene::new(&fs, &text.atlas, &images, size, CLEAR).srgb_blend(true), &mut Target::new(&mut buf, size.0, size.1))
            .expect("scroll frame");
        assert!(painted.scrolled.is_some(), "expected scroll shift at sy={sy}");
        assert_eq!(buf, full_frame(&fs, size), "scrolled frame drifted at sy={sy}");
    }
    assert!(painter.scroll_scratch.retained_bytes() > 0);

    // Frame 3: recoloured fast path updates badge inside a Show::Render layer, reusing `flats` in
    // `damage::rehash` and keeping pixels identical to full_frame.
    let f_recol = make_scene(-64.0, [0.15, 0.95, 0.35, 1.0]);
    let p_recol = painter
        .paint(&Scene::new(&f_recol, &text.atlas, &images, size, CLEAR).srgb_blend(true), &mut Target::new(&mut buf, size.0, size.1))
        .expect("recoloured frame");
    assert_eq!(p_recol.report.binned, 0, "expected recoloured() fast path");
    assert_eq!(buf, full_frame(&f_recol, size));

    // 3. Periodic active trim: first tick closes the active window; second tick with no scroll,
    // blur, or fill activity reclaims all three auxiliary scratch pools cleanly to 0 bytes.
    painter.trim_unused(&mut resident);
    painter.trim_unused(&mut resident);
    assert_eq!(painter.scroll_scratch.retained_bytes(), 0);
    assert_eq!(painter.blur_scratch.retained_bytes(), 0);
    assert_eq!(painter.fill_scratch.get_mut().unwrap().retained_bytes(), 0);

    // Re-populate scroll and blur scratch, then verify rest `give_back(false)` and `give_back(true)`
    // release every transient scratch allocation cleanly to 0 bytes.
    let f_next = make_scene(-96.0, [0.15, 0.95, 0.35, 1.0]);
    painter
        .paint(&Scene::new(&f_next, &text.atlas, &images, size, CLEAR).srgb_blend(true), &mut Target::new(&mut buf, size.0, size.1))
        .expect("post-trim scroll frame");
    assert_eq!(buf, full_frame(&f_next, size));
    assert!(painter.scroll_scratch.retained_bytes() > 0);

    painter.give_back(false, &mut resident);
    assert_eq!(painter.scroll_scratch.retained_bytes(), 0);
    assert_eq!(painter.blur_scratch.retained_bytes(), 0);
    assert_eq!(painter.fill_scratch.get_mut().unwrap().retained_bytes(), 0);
    assert_eq!(painter.dirty.capacity(), 0);
    assert_eq!(painter.rect_scratch.capacity(), 0);
    assert_eq!(painter.changed.capacity(), 0);
    assert_eq!(painter.marked.capacity(), 0);
    assert_eq!(painter.flats.capacity(), 0);
    assert_eq!(painter.redo.capacity(), 0);
    assert_eq!(painter.next.capacity(), 0);

    // Frame after rest still paints bit-for-bit identically; dirtying under the blur repopulates
    // blur_scratch so we can verify forget() (used when hiding overlays) releases it immediately.
    let mut f_wake = make_scene(-128.0, [0.90, 0.20, 0.70, 1.0]);
    let blur_insert = f_wake.len() - 2;
    f_wake.insert(blur_insert, rect([272.0, 104.0, 16.0, 16.0], [0.95, 0.10, 0.85, 1.0]));
    painter
        .paint(&Scene::new(&f_wake, &text.atlas, &images, size, CLEAR).srgb_blend(true), &mut Target::new(&mut buf, size.0, size.1))
        .expect("post-rest wake frame");
    assert_eq!(buf, full_frame(&f_wake, size));
    assert!(painter.blur_scratch.retained_bytes() > 0);
    painter.forget();
    assert_eq!(painter.blur_scratch.retained_bytes(), 0);

    painter.give_back(true, &mut resident);
    assert_eq!(painter.scratch_stats().retained_bytes, 0);
    assert_eq!(painter.scroll_scratch.retained_bytes(), 0);
    assert_eq!(painter.blur_scratch.retained_bytes(), 0);
    assert_eq!(painter.fill_scratch.get_mut().unwrap().retained_bytes(), 0);
}

fn assert_bins_match_fresh(painter: &CpuPainter, scene: &Scene<'_>, label: &str) {
    let prev = painter.prev.as_ref().expect("prev populated");
    let fresh = Bins::of(scene);
    assert_eq!(prev.bins.bounds, fresh.bounds, "{label}: bounds mismatch");
    assert_eq!(prev.bins.covered, fresh.covered, "{label}: covered mismatch");
    assert_eq!(prev.bins.culled, fresh.culled, "{label}: culled mismatch");
    for t in 0..fresh.tile_count() {
        assert_eq!(prev.bins.tile(t), fresh.tile(t), "{label}: tile {t} bins mismatch");
    }
}

fn hidden_slot() -> Instance {
    Instance { rect: [0.0; 4], radii: [0.0; 4], fill: [0.0; 4], border: [0.0; 4], params: [0.0, KIND_RECT, 0.0, 1.0], uv: [0.0; 4], clip: [0.0; 4], fade: [0; 4] }
}

#[test]
fn localized_patch_bar_chart_resizing_and_tile_boundary_crossings_match_full_frame() {
    use crate::render::{KIND_GRADIENT, KIND_SEGMENT};

    let size = (384u32, 192u32); // 6x6 = 36 tiles
    let chart_clip = [16.0, 16.0, 368.0, 176.0];
    let (atlas, images) = (Atlas::new(), ImageAtlas::default());
    let mut painter = CpuPainter::new(2);
    let mut buf = vec![0u8; (size.0 * size.1 * 4) as usize];

    let build_chart = |step: usize| -> Vec<Instance> {
        let mut out = Vec::with_capacity(100);
        out.push(rect([0.0, 0.0, size.0 as f32, size.1 as f32], [0.08, 0.09, 0.12, 1.0]));
        for i in 0..48usize {
            let x = 20.0 + i as f32 * 7.0;
            let h = 10.0 + (((i * 17 + step * 29) % 130) as f32);
            let y = 172.0 - h;
            if i % 2 == 0 {
                out.push(rect_clipped([x, y, 4.0, h], [0.22, 0.68, 0.92, 1.0], chart_clip));
            } else {
                out.push(Instance {
                    rect: [x, y, 4.0, h], radii: [0.0; 4], fill: [0.95, 0.72, 0.20, 1.0], border: [0.0; 4],
                    params: [0.0, KIND_GRADIENT, 0.0, 1.0], uv: [0.18, 0.35, 0.78, 1.0], clip: chart_clip, fade: [0; 4],
                });
            }
            out.push(if h > 95.0 { rect_clipped([x, y, 4.0, (h - 95.0).max(2.0)], [0.95, 0.20, 0.15, 1.0], chart_clip) } else { hidden_slot() });
        }
        let (ax, ay) = (24.0 + step as f32 * 16.0, 30.0 + step as f32 * 14.0);
        let (bx, by) = (320.0 - step as f32 * 12.0, 150.0 - step as f32 * 18.0);
        let pad = 2.5f32;
        out.push(Instance {
            rect: [ax.min(bx) - pad, ay.min(by) - pad, (ax - bx).abs() + pad * 2.0, (ay - by).abs() + pad * 2.0],
            radii: [ax, ay, bx, by], fill: [0.96, 0.32, 0.24, 1.0], border: [0.0; 4],
            params: [1.5, KIND_SEGMENT, 1.0, 1.0], uv: [0.0; 4], clip: chart_clip, fade: [0; 4],
        });
        out
    };

    for step in 0..6usize {
        let insts = build_chart(step);
        let scene = Scene::new(&insts, &atlas, &images, size, CLEAR).srgb_blend(true);
        let painted = painter.paint(&scene, &mut Target::new(&mut buf, size.0, size.1)).unwrap();
        if step > 0 {
            assert_eq!(painted.report.binned, 0, "step {step}: expected localized_patch fast path");
        }
        assert_bins_match_fresh(&painter, &scene, &format!("chart step {step}"));
        assert_eq!(buf, full_frame(&insts, size), "step {step}: chart drifted from full_frame");
    }

    // Warm both double-buffered CSR vectors on alternating frames, then prove zero steady-state allocs.
    let (a, b) = (build_chart(4), build_chart(5));
    for insts in [&a, &b] {
        painter.paint(&Scene::new(insts, &atlas, &images, size, CLEAR).srgb_blend(true), &mut Target::new(&mut buf, size.0, size.1)).unwrap();
    }
    let cap_sig = |p: &CpuPainter| {
        let (sa, sb) = (p.spare_bins.csr_capacities(), p.prev.as_ref().unwrap().bins.csr_capacities());
        (p.changed.capacity(), p.marked.capacity(), p.dirty.capacity(), p.patch_scratch.capacities(), (sa.0.min(sb.0), sa.0.max(sb.0), sa.1.min(sb.1), sa.1.max(sb.1)))
    };
    let expected_caps = cap_sig(&painter);
    for (idx, insts) in [&a, &b, &a, &b].into_iter().enumerate() {
        let scene = Scene::new(insts, &atlas, &images, size, CLEAR).srgb_blend(true);
        let painted = painter.paint(&scene, &mut Target::new(&mut buf, size.0, size.1)).unwrap();
        assert_eq!(painted.report.binned, 0);
        assert_eq!(cap_sig(&painter), expected_caps, "steady frame {idx} must not grow scratch/CSR");
        assert_bins_match_fresh(&painter, &scene, &format!("steady {idx}"));
        assert_eq!(buf, full_frame(insts, size), "steady frame {idx} drifted");
    }
}

#[test]
fn localized_patch_moving_glyph_rect_image_and_occluded_primitive_match_full_frame() {
    use crate::FontSmoothing;
    use crate::pixels::Pixels;
    use crate::render::{KIND_GLYPH, KIND_IMAGE};
    use crate::text::TextSystem;
    use crate::tok::TextStyle;

    let size = (256u32, 96u32); // 4x3 = 12 tiles
    let mut text = TextSystem::default();
    text.set_font_smoothing(FontSmoothing::WindfoilChromium);
    super::super::attach_text(&mut text.atlas);
    text.begin_frame();
    let layout = text.layout_rich("42ms", &[], TextStyle::new(14.0, 400.0), 1.0, None);
    let mut quads = Vec::new();
    text.glyphs_for_layout(&layout, 1.0, [0.0, 0.0], true, &mut quads);
    let mut painter = CpuPainter::new(2);
    painter.fill_masks(&mut text.atlas);
    let g = quads.into_iter().find(|q| q.outline.is_none() && q.rect[2] > 0.0 && q.rect[3] > 0.0).expect("bitmap glyph");

    let mut images = ImageAtlas::default();
    let icon = Pixels::from_rgba(12, 12, [40u8, 220, 120, 255].repeat(12 * 12));
    let slot = images.place(&icon, [12.0, 12.0]).expect("place icon");

    let make_scene = |dx: f32, dy: f32, occ_x: f32, show_img: bool| -> Vec<Instance> {
        let uv = g.atlas_uv();
        let glyph = Instance {
            rect: [56.0 + dx, 24.0 + dy, g.rect[2], g.rect[3]], radii: [g.lcd as u8 as f32, 0.0, 0.0, 0.0],
            fill: [0.95, 0.96, 0.98, 1.0], border: [0.0; 4],
            params: [0.0, KIND_GLYPH, g.atlas_page() as f32, 1.0], uv: [uv[0], uv[1], 0.0, 0.0],
            clip: NO_CLIP, fade: [0; 4],
        };
        let img = if show_img {
            Instance {
                rect: [120.0 + dx, 26.0 + dy, 12.0, 12.0], radii: [0.0; 4], fill: [1.0; 4], border: [0.0; 4],
                params: [slot.page as f32, KIND_IMAGE, 0.0, 1.0], uv: slot.rect.map(|v| v as f32),
                clip: NO_CLIP, fade: [0; 4],
            }
        } else {
            hidden_slot()
        };
        vec![
            rect([occ_x, 8.0, 20.0, 14.0], [1.0, 0.0, 1.0, 1.0]), // occluded behind index 1
            rect([0.0, 0.0, size.0 as f32, size.1 as f32], [0.10, 0.12, 0.16, 1.0]),
            rect([58.0 + dx, 26.0 + dy, 14.0, 12.0], [0.25, 0.50, 0.90, 0.85]),
            glyph,
            img,
        ]
    };

    let mut buf = vec![0u8; (size.0 * size.1 * 4) as usize];
    let steps = [
        (0.0, 0.0, 10.0, true, false),
        (14.0, 10.0, 10.0, true, false),  // glyph, rect, image cross tile boundaries
        (14.0, 10.0, 58.0, true, true),   // occluded inst 0 straddles 2 tiles (culled_delta = +1), 0 dirty
        (28.0, 22.0, 58.0, false, false), // image -> hidden_slot (`remove_image_hash`) + glyph/rect move
        (2.0, 4.0, 140.0, true, false),   // occluded inst 0 strictly inside tile 2 (culled_delta = -1) + image returns
    ];
    for (idx, (dx, dy, occ_x, show_img, expect_zero_dirty)) in steps.into_iter().enumerate() {
        let insts = make_scene(dx, dy, occ_x, show_img);
        let scene = Scene::new(&insts, &text.atlas, &images, size, CLEAR).srgb_blend(true);
        let painted = painter.paint(&scene, &mut Target::new(&mut buf, size.0, size.1)).unwrap();
        if idx > 0 {
            assert_eq!(painted.report.binned, 0, "step {idx}: expected localized_patch fast path");
        }
        if expect_zero_dirty {
            assert_eq!(painted.dirty_tiles, 0, "step {idx}: occluded-only move must dirty 0 tiles");
        }
        assert_bins_match_fresh(&painter, &scene, &format!("move step {idx}"));
        let mut expected = vec![0u8; (size.0 * size.1 * 4) as usize];
        paint(&scene, &mut Target::new(&mut expected, size.0, size.1), 1).unwrap();
        assert_eq!(buf, expected, "step {idx}: moving glyph/rect/image drifted");
    }
    // Dropping glyph page backing with unchanged `atlas_resets == 0` and an unchanged glyph on a
    // dirty tile must bail out to `NeedsGpu::OutlineGlyph` instead of silently omitting the glyph.
    let empty_atlas = Atlas::new();
    let mut sibling_only = make_scene(2.0, 4.0, 140.0, true);
    sibling_only[2].rect[0] += 2.0;
    let missing_scene = Scene::new(&sibling_only, &empty_atlas, &images, size, CLEAR).srgb_blend(true);
    assert_eq!(
        painter.paint(&missing_scene, &mut Target::new(&mut buf, size.0, size.1)).unwrap_err(),
        super::super::NeedsGpu::OutlineGlyph,
        "missing glyph page backing must never silently drop an unchanged glyph",
    );
}

#[test]
fn localized_patch_bails_on_opaque_box_clip_layer_tile_cap_and_clear_change() {
    use crate::render::LayerSpec;

    let (atlas, images) = (Atlas::new(), ImageAtlas::default());

    // 1. Opaque-box bailout: resizing or fading a full-tile opaque cover uncovers earlier primitives.
    let size = (256u32, 128u32);
    let mut painter = CpuPainter::new(2);
    let mut buf = vec![0u8; (size.0 * size.1 * 4) as usize];
    let under = rect([12.0, 8.0, 100.0, 48.0], [0.95, 0.15, 0.10, 1.0]);
    for (idx, insts) in [
        vec![under, rect([0.0, 0.0, 128.0, 64.0], [0.15, 0.25, 0.85, 1.0])],
        vec![under, rect([0.0, 0.0, 64.0, 32.0], [0.15, 0.25, 0.85, 1.0])],
        vec![under, rect([0.0, 0.0, 64.0, 32.0], [0.15, 0.25, 0.85, 0.5])],
    ].iter().enumerate() {
        let scene = Scene::new(insts, &atlas, &images, size, CLEAR).srgb_blend(true);
        let p = painter.paint(&scene, &mut Target::new(&mut buf, size.0, size.1)).unwrap();
        if idx > 0 { assert!(p.report.binned > 0, "opaque-box frame {idx} must bail"); }
        assert_bins_match_fresh(&painter, &scene, &format!("opaque-box {idx}"));
        assert_eq!(buf, full_frame(insts, size), "opaque-box frame {idx} drifted");
    }

    // 2. Clip-rect bailout: layer clip change or resizing a child inside a clipped layer must bail.
    painter.forget();
    buf.fill(0);
    for (idx, insts) in [
        vec![Instance::begin_layer([0.0, 0.0, 128.0, 64.0], [16.0, 8.0, 112.0, 56.0], LayerSpec::default()), rect([20.0, 12.0, 40.0, 20.0], [0.2, 0.85, 0.35, 1.0]), Instance::end_layer()],
        vec![Instance::begin_layer([0.0, 0.0, 128.0, 64.0], [32.0, 12.0, 96.0, 48.0], LayerSpec::default()), rect([20.0, 12.0, 40.0, 20.0], [0.2, 0.85, 0.35, 1.0]), Instance::end_layer()],
        vec![Instance::begin_layer([0.0, 0.0, 128.0, 64.0], [32.0, 12.0, 96.0, 48.0], LayerSpec::default()), rect([24.0, 10.0, 80.0, 32.0], [0.2, 0.85, 0.35, 1.0]), Instance::end_layer()],
    ].iter().enumerate() {
        let scene = Scene::new(insts, &atlas, &images, size, CLEAR).srgb_blend(true);
        let p = painter.paint(&scene, &mut Target::new(&mut buf, size.0, size.1)).unwrap();
        if idx > 0 { assert!(p.report.binned > 0, "clip-layer frame {idx} must bail"); }
        assert_bins_match_fresh(&painter, &scene, &format!("clip-layer {idx}"));
        assert_eq!(buf, full_frame(insts, size), "clip-layer frame {idx} drifted");
    }

    // 3. `> 128` tiles bailout (horizontal shift across 132 distinct tiles -> 0 scroll voters) + clear bailout.
    let big = (1024u32, 512u32); // 16x16 = 256 tiles
    let mut big_painter = CpuPainter::new(2);
    let mut big_buf = vec![0u8; (big.0 * big.1 * 4) as usize];
    let grid = |dx: f32| -> Vec<Instance> {
        (0..132u32)
            .map(|i| rect([((i % 16) * TILE_W) as f32 + 4.0 + dx, ((i / 16) * TILE_H) as f32 + 4.0, 12.0, 10.0], [0.3, 0.7, 0.9, 1.0]))
            .collect()
    };
    let (f0, f1) = (grid(0.0), grid(4.0));
    big_painter.paint(&Scene::new(&f0, &atlas, &images, big, CLEAR).srgb_blend(true), &mut Target::new(&mut big_buf, big.0, big.1)).unwrap();
    let p1 = big_painter.paint(&Scene::new(&f1, &atlas, &images, big, CLEAR).srgb_blend(true), &mut Target::new(&mut big_buf, big.0, big.1)).unwrap();
    assert!(p1.report.binned > 0, "132 dirty tiles must exceed LOCALIZED_MAX_TILES and bail");
    assert_eq!(big_buf, full_frame(&f1, big), ">128 tiles bailout drifted");

    let s2 = Scene::new(&f1, &atlas, &images, big, [0.22, 0.14, 0.08, 1.0]).srgb_blend(true);
    let p2 = big_painter.paint(&s2, &mut Target::new(&mut big_buf, big.0, big.1)).unwrap();
    assert!(p2.report.binned > 0, "clear colour change must bail to full path");
    assert_eq!(p2.dirty_tiles, 256);
    let mut expected = vec![0u8; (big.0 * big.1 * 4) as usize];
    paint(&s2, &mut Target::new(&mut expected, big.0, big.1), 1).unwrap();
    assert_eq!(big_buf, expected, "clear colour change drifted");

    // 4. Clear-colour change with 16 scrolling rects (no opaque backdrop) must disable ScrollBlit reuse.
    let s_size = (384u32, 320u32);
    let s_clip = [0.0, 0.0, 384.0, 320.0];
    let mut s_painter = CpuPainter::new(2);
    let mut s_buf = vec![0u8; (s_size.0 * s_size.1 * 4) as usize];
    let scroll_rows = |sy: f32| -> Vec<Instance> {
        (0..16u32)
            .map(|r| rect_clipped([8.0, r as f32 * 24.0 + sy, 160.0, 14.0], [0.2 + r as f32 * 0.04, 0.5, 0.85, 1.0], s_clip))
            .collect()
    };
    let sf0 = scroll_rows(0.0);
    s_painter.paint(&Scene::new(&sf0, &atlas, &images, s_size, CLEAR).srgb_blend(true), &mut Target::new(&mut s_buf, s_size.0, s_size.1)).unwrap();
    let sf1 = scroll_rows(-32.0);
    let sc1 = Scene::new(&sf1, &atlas, &images, s_size, [0.78, 0.24, 0.12, 1.0]).srgb_blend(true);
    let sp1 = s_painter.paint(&sc1, &mut Target::new(&mut s_buf, s_size.0, s_size.1)).unwrap();
    assert!(sp1.scrolled.is_none(), "clear-colour change must disable scroll pixel reuse");
    assert!(s_painter.upload_plan(&sp1, s_size).blit.is_none());
    let mut s_expected = vec![0u8; (s_size.0 * s_size.1 * 4) as usize];
    paint(&sc1, &mut Target::new(&mut s_expected, s_size.0, s_size.1), 1).unwrap();
    assert_eq!(s_buf, s_expected, "scrolling frame with clear-colour change drifted");
}
