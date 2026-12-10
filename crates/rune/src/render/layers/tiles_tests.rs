use std::collections::HashMap;

use super::super::plan::{Disposition, Layer, Planned};
use super::*;
use std::sync::atomic::Ordering;

use crate::render::{
    Blend, BlendMode, Gpu, Instance, KIND_GLYPH, KIND_RECT, KIND_SHADOW, Kind, LayerSpec, NO_CLIP,
    Renderer, pack_u64_f32, unpack_u64_f32,
};

fn dummy_layer(begin: u32, end: u32, parent: Option<usize>) -> Layer {
    Layer {
        begin,
        end,
        parent,
        edges: [0.0, 0.0, 6000.0, 1000.0],
        vis: [0.0, 0.0, 1000.0, 1000.0],
        clip: NO_CLIP,
        limit: NO_CLIP,
        fade: [0; 4],
        opacity: 1.0,
        blend: Blend::SourceOver,
        blend_mode: BlendMode::Normal,
        blur: 0.0,
        shader: None,
        mask: None,
        motion_blur: None,
        motion_blur_reach: [0.0; 2],
        scroll_fade_blur: None,
        support: 0.0,
        cache: None,
        cached_hit: false,
        planned: Planned::Inline,
        turn: None,
        free: false, hw_bilinear: false,
        frame: [0.0; 4],
        hole: [0.0; 4],
    }
}

fn find_cache_marker(instances: &[Instance]) -> Option<(usize, u64, u64, bool)> {
    let start = instances
        .iter()
        .position(|i| i.kind() == Some(Kind::Layer) && i.params[3] == 1.0)?;
    let m = &instances[start];
    let node = unpack_u64_f32(m.radii);
    let sig = unpack_u64_f32(m.uv);
    let elided = instances.get(start + 1).is_some_and(|n| n.kind() == Some(Kind::LayerEnd));
    Some((start, node, sig, elided))
}

#[test]
fn effective_tile_size_respects_bucket_and_cap() {
    assert_eq!(TileGrid::effective_tile_size(0), None);
    assert_eq!(TileGrid::effective_tile_size(63), None);
    assert_eq!(TileGrid::effective_tile_size(64), Some(64));
    assert_eq!(TileGrid::effective_tile_size(127), Some(64));
    assert_eq!(TileGrid::effective_tile_size(256), Some(256));
    assert_eq!(TileGrid::effective_tile_size(511), Some(448));
    assert_eq!(TileGrid::effective_tile_size(512), Some(CACHE_TILE_SIZE));
    assert_eq!(TileGrid::effective_tile_size(4096), Some(CACHE_TILE_SIZE));
    assert_eq!(TileGrid::effective_tile_size(16384), Some(CACHE_TILE_SIZE));
}

#[test]
fn can_tile_cache_bounds_guards_limits_and_non_finite() {
    assert!(can_tile_cache_bounds([0.0, 0.0, 1000.0, 20_000.0]));
    assert!(can_tile_cache_bounds([0.0, 0.0, MAX_TILED_CACHE_DIM as f32, 64.0]));
    assert!(can_tile_cache_bounds([-MAX_TILED_COORD, -100.0, -MAX_TILED_COORD + 5000.0, 100.0]));
    assert!(!can_tile_cache_bounds([0.0, 0.0, 0.0, 5000.0]));
    assert!(!can_tile_cache_bounds([10.0, 0.0, 5.0, 5000.0]));
    assert!(!can_tile_cache_bounds([0.0, 0.0, (MAX_TILED_CACHE_DIM + 1) as f32, 64.0]));
    assert!(!can_tile_cache_bounds([0.0, 0.0, 64.0, (MAX_TILED_CACHE_DIM + 1) as f32]));
    assert!(!can_tile_cache_bounds([-(MAX_TILED_COORD + 1.0), 0.0, 0.0, 64.0]));
    assert!(!can_tile_cache_bounds([0.0, 0.0, MAX_TILED_COORD + 1.0, 64.0]));
    assert!(!can_tile_cache_bounds([f32::NAN, 0.0, 5000.0, 64.0]));
    assert!(!can_tile_cache_bounds([0.0, f32::NEG_INFINITY, 5000.0, 64.0]));
    assert!(!can_tile_cache_bounds([0.0, 0.0, f32::INFINITY, 64.0]));
}

#[test]
fn tile_grid_partitions_20k_tall_layer_with_seam_free_bounds() {
    // 1000x20_000 element scrolled down by 10_300 px in a 1280x720 viewport.
    let edges = [0.0, -10_300.0, 1000.0, 9_700.0];
    let vis = [0.0, 0.0, 1000.0, 720.0];
    let grid = TileGrid::compute(edges, vis, CACHE_TILE_SIZE).expect("valid 20k grid");
    assert_eq!(grid.layer_size, [1000, 20_000]);
    assert_eq!((grid.cols, grid.rows), (2, 40));
    // ly0 = 10_300 -> row 20 (10_240..10_752); ly1 = 11_020 -> row 21 (10_752..11_264).
    assert_eq!((grid.col_start, grid.col_end), (0, 2));
    assert_eq!((grid.row_start, grid.row_end), (20, 22));
    assert_eq!(grid.visible_count(), 4, "only 4 of 80 tiles are visible");

    let tiles: Vec<TilePlacement> = grid.visible_tiles().collect();
    assert_eq!(tiles.len(), 4);
    assert_eq!((tiles[0].col, tiles[0].row), (0, 20));
    assert_eq!((tiles[1].col, tiles[1].row), (1, 20));
    assert_eq!((tiles[2].col, tiles[2].row), (0, 21));
    assert_eq!((tiles[3].col, tiles[3].row), (1, 21));

    // Bit-exact seam alignment between horizontal and vertical neighbours.
    assert_eq!(tiles[0].rect[0] + tiles[0].rect[2], tiles[1].rect[0]);
    assert_eq!(tiles[2].rect[0] + tiles[2].rect[2], tiles[3].rect[0]);
    assert_eq!(tiles[0].rect[1] + tiles[0].rect[3], tiles[2].rect[1]);
    assert_eq!(tiles[1].rect[1] + tiles[1].rect[3], tiles[3].rect[1]);

    // Strictly disjoint interiors.
    for i in 0..tiles.len() {
        for j in (i + 1)..tiles.len() {
            let a = tiles[i].rect;
            let b = tiles[j].rect;
            let overlap_x = a[0] < b[0] + b[2] && b[0] < a[0] + a[2];
            let overlap_y = a[1] < b[1] + b[3] && b[1] < a[1] + a[3];
            assert!(!(overlap_x && overlap_y), "tiles {i} and {j} must not overlap");
        }
    }

    // Union covers every pixel inside `vis`.
    let ux0 = tiles.iter().map(|t| t.rect[0]).fold(f32::INFINITY, f32::min);
    let uy0 = tiles.iter().map(|t| t.rect[1]).fold(f32::INFINITY, f32::min);
    let ux1 = tiles.iter().map(|t| t.rect[0] + t.rect[2]).fold(f32::NEG_INFINITY, f32::max);
    let uy1 = tiles.iter().map(|t| t.rect[1] + t.rect[3]).fold(f32::NEG_INFINITY, f32::max);
    assert!(ux0 <= vis[0] && uy0 <= vis[1] && ux1 >= vis[2] && uy1 >= vis[3]);

    // Narrow bottom-edge tile rounds to exact 64-px bucket instead of full 512x512.
    let narrow = TileGrid::compute([0.0, 0.0, 200.0, 20_000.0], [0.0, 19_900.0, 200.0, 20_000.0], 512).unwrap();
    let last = narrow.placement(0, narrow.rows - 1);
    assert_eq!(last.rect, [0.0, 39.0 * 512.0, 200.0, 32.0]);
    assert_eq!(last.bucket, [256, 64]);
}

#[test]
fn tile_grid_handles_wide_5k_canvas_offscreen_culling_and_invalid_inputs() {
    let wide = TileGrid::compute([0.0, 0.0, 5120.0, 1440.0], [4800.0, 1100.0, 5120.0, 1440.0], 512).unwrap();
    assert_eq!((wide.cols, wide.rows), (10, 3));
    assert_eq!((wide.col_start, wide.col_end), (9, 10));
    assert_eq!((wide.row_start, wide.row_end), (2, 3));
    assert_eq!(wide.visible_count(), 1);
    let corner = wide.placement(9, 2);
    assert_eq!(corner.rect, [4608.0, 1024.0, 512.0, 416.0]);
    assert_eq!(corner.bucket, [512, 448]);

    // Wholly offscreen clip yields zero visible tiles without failing computation.
    let off = TileGrid::compute([0.0, 0.0, 5120.0, 1440.0], [6000.0, 0.0, 7000.0, 500.0], 512).unwrap();
    assert_eq!(off.visible_count(), 0);
    assert_eq!(off.visible_tiles().count(), 0);

    // Invalid tile sizes and non-finite visibility clip return None.
    assert!(TileGrid::compute([0.0, 0.0, 5000.0, 500.0], [0.0, 0.0, 500.0, 500.0], 0).is_none());
    assert!(TileGrid::compute([0.0, 0.0, 5000.0, 500.0], [0.0, 0.0, 500.0, 500.0], 32).is_none());
    assert!(TileGrid::compute([0.0, 0.0, 5000.0, 500.0], [0.0, 0.0, 500.0, 500.0], 100).is_none());
    assert!(TileGrid::compute([0.0, 0.0, 5000.0, 500.0], [f32::NAN, 0.0, 500.0, 500.0], 512).is_none());
    assert!(TileGrid::compute([0.0, 0.0, 5000.0, 500.0], [0.0, 0.0, f32::INFINITY, 500.0], 512).is_none());
}

#[test]
fn visible_tile_residency_detects_hits_misses_sig_and_size_drift() {
    assert!(pack_tile_coord(1, 0) < pack_tile_coord(0, 1));
    assert!(pack_tile_coord(0, 1) < pack_tile_coord(1, 1));

    let edges = [0.0, 0.0, 1500.0, 8000.0];
    let vis = [0.0, 512.0, 1500.0, 1536.0]; // cols 0..3, rows 1..3 (6 tiles)
    let grid = TileGrid::compute(edges, vis, 512).unwrap();
    assert_eq!(grid.visible_count(), 6);

    let mut coords = vec![
        pack_tile_coord(0, 0), // extra offscreen warm tile
        pack_tile_coord(0, 1),
        pack_tile_coord(1, 1),
        pack_tile_coord(2, 1),
        pack_tile_coord(0, 2),
        pack_tile_coord(1, 2),
        pack_tile_coord(2, 2),
        pack_tile_coord(0, 5), // extra offscreen warm tile
    ];
    coords.sort_unstable();
    assert!(all_visible_tiles_resident(&coords, &grid));

    // Drop a single interior visible tile -> must fail residency check.
    let mut missing = coords.clone();
    missing.retain(|&c| c != pack_tile_coord(1, 2));
    assert!(!all_visible_tiles_resident(&missing, &grid));

    // Empty visible grid is never considered resident for elision.
    let empty_grid = TileGrid::compute(edges, [9000.0, 0.0, 9500.0, 500.0], 512).unwrap();
    assert!(!all_visible_tiles_resident(&coords, &empty_grid));

    // Map lookup validates signature, tile_size, and exact layer_size (1-px drift guard).
    let mut map: HashMap<u64, ResidentTileEntry> = HashMap::new();
    map.insert(7, (99, 512, [1500, 8000], coords));
    assert!(tiled_cache_resident(&map, 7, 99, edges, vis));
    assert!(!tiled_cache_resident(&map, 7, 100, edges, vis), "wrong signature");
    assert!(!tiled_cache_resident(&map, 8, 99, edges, vis), "wrong node");
    assert!(
        !tiled_cache_resident(&map, 7, 99, [0.0, 0.0, 1500.0, 8001.0], vis),
        "1-px layer height drift must force repaint",
    );
}

#[test]
fn admission_enforces_byte_budget_target_cap_and_elided_safety() {
    let bpp = 4u64;
    let tile_bytes = 512 * 512 * bpp; // 1 MiB
    let grid = TileGrid::compute([0.0, 0.0, 1024.0, 10_000.0], [0.0, 0.0, 1024.0, 1024.0], 512).unwrap();
    assert_eq!(grid.visible_count(), 4);

    // Cold frame within budget admits all 4 as misses.
    assert_eq!(
        evaluate_tile_admission(1, 42, &grid, true, bpp, &[], 4 * tile_bytes, 16),
        TileAdmission::Admit { bytes: 4 * tile_bytes, target_count: 4, hits: 0, misses: 4, complete: true },
    );

    // One byte under budget -> clean Fallback.
    assert_eq!(
        evaluate_tile_admission(1, 42, &grid, true, bpp, &[], 4 * tile_bytes - 1, 16),
        TileAdmission::Fallback,
    );

    // Target count ceiling -> clean Fallback.
    assert_eq!(
        evaluate_tile_admission(1, 42, &grid, true, bpp, &[], 16 * tile_bytes, 3),
        TileAdmission::Fallback,
    );

    // Two resident tiles (plus one with stale 1-px content_size mismatch): 2 hits, 2 misses.
    let retained = [
        RetainedTileInfo { key: TileKey { node: 1, sig: 42, col: 0, row: 0 }, tile_size: 512, layer_size: [1024, 10_000], content_size: [512, 512], bytes: tile_bytes },
        RetainedTileInfo { key: TileKey { node: 1, sig: 42, col: 1, row: 0 }, tile_size: 512, layer_size: [1024, 10_000], content_size: [512, 512], bytes: tile_bytes },
        RetainedTileInfo { key: TileKey { node: 1, sig: 42, col: 0, row: 1 }, tile_size: 512, layer_size: [1024, 10_000], content_size: [512, 511], bytes: tile_bytes },
    ];
    assert_eq!(
        evaluate_tile_admission(1, 42, &grid, true, bpp, &retained, 4 * tile_bytes, 16),
        TileAdmission::Admit { bytes: 4 * tile_bytes, target_count: 4, hits: 2, misses: 2, complete: true },
    );

    // Elided scope (`has_contents == false`) with partial hits never allocates blank misses
    // and sets `complete = false` so residency is withheld for next frame.
    assert_eq!(
        evaluate_tile_admission(1, 42, &grid, false, bpp, &retained, 4 * tile_bytes, 16),
        TileAdmission::Admit { bytes: 2 * tile_bytes, target_count: 2, hits: 2, misses: 0, complete: false },
    );

    // Elided scope with zero resident tiles falls back cleanly.
    assert_eq!(
        evaluate_tile_admission(1, 42, &grid, false, bpp, &[], 4 * tile_bytes, 16),
        TileAdmission::Fallback,
    );

    // Degenerate viewport exceeding MAX_VISIBLE_TILES_PER_LAYER (17x17 = 289 > 256) falls back.
    let huge_vis = TileGrid::compute([0.0, 0.0, 10_000.0, 10_000.0], [0.0, 0.0, 8_704.0, 8_704.0], 512).unwrap();
    assert!(huge_vis.visible_count() > MAX_VISIBLE_TILES_PER_LAYER);
    assert_eq!(
        evaluate_tile_admission(1, 42, &huge_vis, true, bpp, &[], u64::MAX, usize::MAX),
        TileAdmission::Fallback,
    );
}

#[test]
fn admission_rejects_stale_tile_size_and_layer_size_matches() {
    let bpp = 4u64;
    let tile_bytes = 512 * 512 * bpp;
    let grid = TileGrid::compute([0.0, 0.0, 1024.0, 10_000.0], [0.0, 0.0, 1024.0, 1024.0], 512).unwrap();
    let mixed = [
        RetainedTileInfo { key: TileKey { node: 1, sig: 42, col: 0, row: 0 }, tile_size: 512, layer_size: [1024, 10_000], content_size: [512, 512], bytes: tile_bytes },
        RetainedTileInfo { key: TileKey { node: 1, sig: 42, col: 1, row: 0 }, tile_size: 256, layer_size: [1024, 10_000], content_size: [512, 512], bytes: tile_bytes },
        RetainedTileInfo { key: TileKey { node: 1, sig: 42, col: 0, row: 1 }, tile_size: 512, layer_size: [1024, 10_001], content_size: [512, 512], bytes: tile_bytes },
        RetainedTileInfo { key: TileKey { node: 1, sig: 42, col: 1, row: 1 }, tile_size: 512, layer_size: [1025, 10_000], content_size: [512, 512], bytes: tile_bytes },
    ];
    assert_eq!(
        evaluate_tile_admission(1, 42, &grid, true, bpp, &mixed, 4 * tile_bytes, 16),
        TileAdmission::Admit { bytes: 4 * tile_bytes, target_count: 4, hits: 1, misses: 3, complete: true },
    );
    assert_eq!(
        evaluate_tile_admission(1, 42, &grid, false, bpp, &mixed, 4 * tile_bytes, 16),
        TileAdmission::Admit { bytes: tile_bytes, target_count: 1, hits: 1, misses: 0, complete: false },
    );
    assert_eq!(
        evaluate_tile_admission(1, 42, &grid, false, bpp, &mixed[1..], 4 * tile_bytes, 16),
        TileAdmission::Fallback,
    );
}

#[test]
fn admission_keeps_elided_all_resident_tiles_under_tight_budget() {
    let bpp = 4u64;
    let tile_bytes = 512 * 512 * bpp;
    let grid = TileGrid::compute([0.0, 0.0, 1024.0, 10_000.0], [0.0, 0.0, 1024.0, 1024.0], 512).unwrap();
    let all_resident: Vec<RetainedTileInfo> = grid
        .visible_tiles()
        .map(|tp| RetainedTileInfo {
            key: TileKey { node: 1, sig: 42, col: tp.col, row: tp.row },
            tile_size: 512,
            layer_size: [1024, 10_000],
            content_size: [512, 512],
            bytes: tile_bytes,
        })
        .collect();

    // Within budget: complete = true so residency stays published.
    assert_eq!(
        evaluate_tile_admission(1, 42, &grid, false, bpp, &all_resident, 4 * tile_bytes, 4),
        TileAdmission::Admit { bytes: 4 * tile_bytes, target_count: 4, hits: 4, misses: 0, complete: true },
    );

    // Over byte budget (and even zero remaining bytes): elided scope still composites all 4 hits
    // with complete = false to avoid a 1-frame blank flash, while non-elided falls back cleanly.
    for rem_bytes in [2 * tile_bytes, 0] {
        assert_eq!(
            evaluate_tile_admission(1, 42, &grid, false, bpp, &all_resident, rem_bytes, 16),
            TileAdmission::Admit { bytes: 4 * tile_bytes, target_count: 4, hits: 4, misses: 0, complete: false },
        );
        assert_eq!(
            evaluate_tile_admission(1, 42, &grid, true, bpp, &all_resident, rem_bytes, 16),
            TileAdmission::Fallback,
        );
    }

    // Over target-count ceiling: same resident-hit protection for elided scopes.
    for rem_targets in [2, 0] {
        assert_eq!(
            evaluate_tile_admission(1, 42, &grid, false, bpp, &all_resident, 16 * tile_bytes, rem_targets),
            TileAdmission::Admit { bytes: 4 * tile_bytes, target_count: 4, hits: 4, misses: 0, complete: false },
        );
        assert_eq!(
            evaluate_tile_admission(1, 42, &grid, true, bpp, &all_resident, 16 * tile_bytes, rem_targets),
            TileAdmission::Fallback,
        );
    }

    // Zero resident hits still falls back even when elided under zero budget.
    assert_eq!(
        evaluate_tile_admission(1, 42, &grid, false, bpp, &[], 0, 0),
        TileAdmission::Fallback,
    );
}

#[test]
fn lru_eviction_order_is_deterministic_under_byte_and_count_caps() {
    let mib = 1024 * 1024;
    // (last_used, bytes)
    let entries = [
        (5, mib), // idx 0
        (2, mib), // idx 1 (oldest)
        (2, mib), // idx 2 (tie -> evicted after idx 1)
        (9, mib), // idx 3 (newest)
        (4, mib), // idx 4
    ];
    assert_eq!(plan_lru_evictions(&entries, 2 * mib, 10), vec![1, 2, 4]);
    assert_eq!(plan_lru_evictions(&entries, 10 * mib, 2), vec![1, 2, 4]);
    assert_eq!(plan_lru_evictions(&entries, 5 * mib, 5), Vec::<usize>::new());
}

#[test]
fn scope_is_tileable_allows_inline_scissor_and_rejects_isolated_or_effects() {
    use bytemuck::Zeroable;
    let parent = dummy_layer(0, 10, None);
    let inline_child = Layer { clip: [0.0, 100.0, 500.0, 900.0], ..dummy_layer(2, 6, Some(0)) };
    let hidden_child = Layer { opacity: 0.0, planned: Planned::Hidden, ..dummy_layer(7, 9, Some(0)) };
    assert!(scope_is_tileable(0, &[parent, inline_child, hidden_child], &[], None));

    // Isolated descendants disqualify tiling.
    let bad_children = [
        Layer { opacity: 0.5, ..dummy_layer(2, 6, Some(0)) },
        Layer { blur: 2.0, ..dummy_layer(2, 6, Some(0)) },
        Layer { blend: Blend::PlusLighter, ..dummy_layer(2, 6, Some(0)) },
        Layer { fade: [0, 0, 0, 1], ..dummy_layer(2, 6, Some(0)) },
        Layer { clip: [0.5, 0.0, 100.0, 100.0], ..dummy_layer(2, 6, Some(0)) },
        Layer { cache: Some((9, 1)), ..dummy_layer(2, 6, Some(0)) },
        Layer { shader: Some(0), ..dummy_layer(2, 6, Some(0)) },
        Layer { mask: Some(0), ..dummy_layer(2, 6, Some(0)) },
        Layer { motion_blur: Some(0), ..dummy_layer(2, 6, Some(0)) },
        Layer { hole: [50.0, 50.0, 10.0, 20.0], ..dummy_layer(2, 6, Some(0)) },
    ];
    for child in bad_children {
        assert!(!scope_is_tileable(0, &[parent, child], &[], None), "must reject {child:?}");
    }

    // Effect inside scope disqualifies; effect outside scope is allowed.
    let eff = Instance::zeroed();
    assert!(!scope_is_tileable(0, &[parent], &[(5, eff)], None));
    assert!(scope_is_tileable(0, &[parent], &[(11, eff)], None));
}

#[test]
fn runtime_elides_oversized_el_cache_only_when_all_visible_tiles_are_resident() {
    fn view(_: &(), _: &mut crate::Cx<()>) -> crate::El {
        let mut sheet = crate::el().size(600.0, 8000.0).cache().fill(crate::Color { r: 0.2, g: 0.3, b: 0.4, a: 1.0 });
        sheet = sheet
            .child(crate::el().absolute(0.0, 0.0).size(600.0, 400.0).fill(crate::Color { r: 0.9, g: 0.2, b: 0.1, a: 1.0 }))
            .child(crate::el().absolute(0.0, 600.0).size(600.0, 400.0).fill(crate::Color { r: 0.1, g: 0.8, b: 0.3, a: 1.0 }))
            .child(crate::el().absolute(0.0, 1200.0).size(600.0, 400.0).fill(crate::Color { r: 0.1, g: 0.4, b: 0.9, a: 1.0 }));
        crate::el()
            .key("list")
            .size(600.0, 600.0)
            .scroll(crate::ScrollSpec { stick_bottom: false })
            .child(sheet)
    }

    let mut rt = crate::Runtime::new((), view, (600.0, 600.0), crate::Env::new(true, 1.0));
    rt.frame(0.0);
    let (start, node, sig, elided) = find_cache_marker(&rt.instances).expect("oversized El::cache emits cache marker");
    assert!(!elided, "cold frame must emit children");
    // `cached_bounds` expands `Kind::Rect` fills by 1 px `GROW_RECT_PAD` on each side.
    let layer_size = [rt.instances[start].rect[2] as u32, rt.instances[start].rect[3] as u32];
    assert_eq!(layer_size, [602, 8002]);

    // Partial tile residency (only row 0, missing row 1 [511..600)) must NOT elide.
    rt.text.atlas.resident_caches.insert(node, sig);
    rt.text.atlas.resident_cache_tiles.insert(
        node,
        (sig, 512, layer_size, vec![pack_tile_coord(0, 0), pack_tile_coord(1, 0)]),
    );
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    let (_, _, sig2, elided2) = find_cache_marker(&rt.instances).expect("still cached");
    assert_eq!(sig2, sig);
    assert!(!elided2, "missing visible tile row 1 must prevent elision");

    // Full visible tile set (cols 0..2, rows 0..2) enables RasterPass::Elide.
    rt.text.atlas.resident_cache_tiles.insert(
        node,
        (
            sig,
            512,
            layer_size,
            vec![
                pack_tile_coord(0, 0),
                pack_tile_coord(1, 0),
                pack_tile_coord(0, 1),
                pack_tile_coord(1, 1),
            ],
        ),
    );
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    let (_, _, _, elided3) = find_cache_marker(&rt.instances).expect("still cached");
    assert!(elided3, "all visible tiles resident must elide subtree");

    // Clearing only `resident_caches` must invalidate tiled elision automatically.
    rt.text.atlas.resident_caches.clear();
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    let (_, _, _, elided4) = find_cache_marker(&rt.instances).expect("still cached");
    assert!(!elided4, "clearing resident_caches must disable tiled elision");

    // Re-insert rows 0..2, then scroll down to bring row 2 [1024..1536) into view -> must re-emit.
    rt.text.atlas.resident_caches.insert(node, sig);
    rt.update(|_, tx| { tx.scroll_to_y("list", 600.0); });
    rt.frame(1.0 / 60.0);
    let (_, _, _, elided5) = find_cache_marker(&rt.instances).expect("still cached after scroll");
    assert!(!elided5, "scrolling into uncached row 2 must re-emit children");
}

#[test]
fn tiled_cache_signature_preserves_integer_scroll_and_changes_on_subpixel_phase() {
    fn view(&(ox, oy): &(f32, f32), _: &mut crate::Cx<(f32, f32)>) -> crate::El {
        crate::el().size(600.0, 600.0).child(
            crate::el()
                .absolute(ox, oy)
                .size(600.0, 8000.0)
                .motion(crate::Spring::NONE)
                .pixel_snap(false)
                .cache()
                .fill(crate::Color { r: 0.2, g: 0.3, b: 0.4, a: 1.0 })
                .child(
                    crate::el()
                        .absolute(16.0, 520.0)
                        .size(120.0, 80.0)
                        .fill(crate::Color { r: 0.9, g: 0.2, b: 0.1, a: 1.0 }),
                ),
        )
    }

    let mut rt = crate::Runtime::new((0.0f32, 0.0f32), view, (600.0, 600.0), crate::Env::new(true, 1.0));
    rt.frame(0.0);
    let (_, _, sig_zero, _) = find_cache_marker(&rt.instances).expect("tiled cache marker at origin");

    // Integer scroll keeps the exact same snapped-origin phase -> warm hit signature.
    rt.update(|p, tx| { *p = (-12.0, -250.0); tx.motion(crate::Spring::NONE); });
    rt.frame(1.0 / 60.0);
    let (_, _, sig_int, _) = find_cache_marker(&rt.instances).expect("tiled cache marker after int scroll");
    assert_eq!(sig_int, sig_zero, "integer-snapped scroll must preserve tiled cache signature");

    // Fractional Y shift changes snapped-origin subpixel phase -> distinct signature.
    // `Kind::Rect` fill adds 1 px `GROW_RECT_PAD`, so `-250.5 - 1.0 = -251.5` floors to `-252.0`.
    rt.update(|p, tx| { *p = (-12.0, -250.5); tx.motion(crate::Spring::NONE); });
    rt.frame(1.0 / 60.0);
    let (idx_fy, _, sig_frac_y, _) = find_cache_marker(&rt.instances).expect("tiled cache marker after frac y");
    assert_eq!(rt.instances[idx_fy].rect[1], -252.0, "fractional origin with 1 px rect AA pad must floor to -252");
    assert_ne!(sig_frac_y, sig_zero, "fractional Y phase shift must change tiled cache signature");

    // Integer step keeping the same fractional Y phase preserves that phase's signature.
    rt.update(|p, tx| { *p = (-12.0, -512.5); tx.motion(crate::Spring::NONE); });
    rt.frame(1.0 / 60.0);
    let (_, _, sig_frac_y_int, _) = find_cache_marker(&rt.instances).expect("tiled cache marker after same-phase scroll");
    assert_eq!(sig_frac_y_int, sig_frac_y, "integer step at identical subpixel Y phase must preserve signature");

    // Fractional X shift changes snapped-origin subpixel phase -> distinct signature.
    // `-12.25 - 1.0 = -13.25` floors to `-14.0`.
    rt.update(|p, tx| { *p = (-12.25, -250.0); tx.motion(crate::Spring::NONE); });
    rt.frame(1.0 / 60.0);
    let (idx_fx, _, sig_frac_x, _) = find_cache_marker(&rt.instances).expect("tiled cache marker after frac x");
    assert_eq!(rt.instances[idx_fx].rect[0], -14.0, "fractional X origin with 1 px rect AA pad must floor to -14");
    assert_ne!(sig_frac_x, sig_zero, "fractional X phase shift must change tiled cache signature");
}

#[test]
fn gpu_tiled_el_cache_matches_uncached_across_seam_and_reuses_on_scroll() {
    const W: u32 = 640;
    const H: u32 = 640;
    fn view(&(cached, scroll_y): &(bool, f32), _: &mut crate::Cx<(bool, f32)>) -> crate::El {
        let mut sheet = crate::el()
            .absolute(0.0, -scroll_y)
            .size(640.0, 6000.0)
            .motion(crate::Spring::NONE)
            .opacity(0.75)
            .fill(crate::Color { r: 0.15, g: 0.25, b: 0.45, a: 1.0 })
            // Spans the vertical x=512 tile seam and horizontal y=512 tile seam.
            .child(crate::el().absolute(480.0, 480.0).size(80.0, 80.0).fill(crate::Color { r: 0.9, g: 0.3, b: 0.1, a: 1.0 }))
            // Overlapping translucent rect verifying single-pass group opacity across seams.
            .child(crate::el().absolute(496.0, 496.0).size(48.0, 48.0).fill(crate::Color { r: 0.1, g: 0.85, b: 0.4, a: 0.5 }))
            // Band in row 2 (y = 1024..1536) revealed on scroll.
            .child(crate::el().absolute(20.0, 1050.0).size(600.0, 120.0).fill(crate::Color { r: 0.95, g: 0.8, b: 0.1, a: 1.0 }));
        if cached {
            sheet = sheet.cache();
        }
        crate::el()
            .size(W as f32, H as f32)
            .fill(crate::Color { r: 0.08, g: 0.09, b: 0.12, a: 1.0 })
            .child(sheet)
    }

    let Some(gpu) = Gpu::test_headless() else { return };
    let fmt = wgpu::TextureFormat::Bgra8Unorm;
    let out_cached = crate::render::Offscreen::with_format(&gpu.device, W, H, fmt);
    let out_ref = crate::render::Offscreen::with_format(&gpu.device, W, H, fmt);
    let mut renderer = Renderer::new(&gpu.device, fmt);
    let mut ref_renderer = Renderer::new(&gpu.device, fmt);

    let mut rt = crate::Runtime::new((true, 0.0), view, (W as f32, H as f32), crate::Env::new(true, 1.0));
    let mut rt_ref = crate::Runtime::new((false, 0.0), view, (W as f32, H as f32), crate::Env::new(true, 1.0));
    rt.set_srgb_blend(true);
    rt_ref.set_srgb_blend(true);

    // Frame 1: cold 640x6000 cached layer (642x6002 with 1 px rect AA pad) in 640x640 viewport
    // -> 2x2 = 4 tiles: 512x512 + 130x512 (rounded to 192x512 64-px bucket) per row.
    rt.frame(0.0);
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &out_cached, &mut rt);
    assert!(
        renderer.layers.planner.dispositions.iter().any(|d| matches!(d, Disposition::Tiled { .. })),
        "oversized cache must use Disposition::Tiled: {:?}",
        renderer.layers.planner.dispositions,
    );
    let s1 = renderer.layer_stats();
    let row_bytes = (512u64 + 192) * 512 * 4;
    assert_eq!(s1.targets, 4);
    assert_eq!(s1.bytes, 2 * row_bytes, "must allocate only visible 2x2 tiles");
    assert_eq!(s1.extra_passes, 4);

    // Pixel parity vs uncached reference, including directly across x=511/512 and y=511/512 seams.
    rt_ref.frame(0.0);
    ref_renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &out_ref, &mut rt_ref);
    let px_c = out_cached.read(&gpu.device);
    let px_r = out_ref.read(&gpu.device);
    for y in [10u32, 490, 511, 512, 520, 620] {
        for x in [10u32, 490, 511, 512, 520, 620] {
            let at = ((y * W + x) * 4) as usize;
            for c in 0..4 {
                assert!(
                    px_c[at + c].abs_diff(px_r[at + c]) <= 2,
                    "seam/parity mismatch at ({x},{y}) ch={c}: tiled={} ref={}",
                    px_c[at + c],
                    px_r[at + c],
                );
            }
        }
    }

    // Frame 2: warm static frame hits all 4 tiles with zero GPU raster passes & elides children.
    let allocs_after_f1 = s1.allocations;
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    let (_, _, _, elided) = find_cache_marker(&rt.instances).expect("marker present");
    assert!(elided, "warm tiled frame must elide subtree");
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &out_cached, &mut rt);
    assert_eq!(renderer.layer_stats().extra_passes, 0);
    assert_eq!(renderer.layer_stats().allocations, allocs_after_f1);

    // Frame 3: small scroll inside rows 0..2 reuses all 4 tiles with zero raster passes.
    rt.update(|s, tx| { s.1 = 100.0; tx.motion(crate::Spring::NONE); });
    rt.frame(1.0 / 60.0);
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &out_cached, &mut rt);
    assert_eq!(renderer.layer_stats().extra_passes, 0);
    assert_eq!(renderer.layer_stats().allocations, allocs_after_f1);

    // Frame 4: scroll revealing row 2 (y = 1023..1535) rasterizes ONLY the 2 new row-2 tiles.
    rt.update(|s, tx| { s.1 = 450.0; tx.motion(crate::Spring::NONE); });
    rt.frame(1.0 / 60.0);
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &out_cached, &mut rt);
    let s4 = renderer.layer_stats();
    assert_eq!(s4.extra_passes, 2, "only row 2 (2 tiles) should rasterize");
    assert_eq!(s4.targets, 6);
    assert_eq!(s4.bytes, 3 * row_bytes);

    rt_ref.update(|s, tx| { s.1 = 450.0; tx.motion(crate::Spring::NONE); });
    rt_ref.frame(1.0 / 60.0);
    ref_renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &out_ref, &mut rt_ref);
    let px_c4 = out_cached.read(&gpu.device);
    let px_r4 = out_ref.read(&gpu.device);
    let band_at = ((610 * W + 100) * 4) as usize; // world y = 1060 inside yellow row-2 band
    for c in 0..4 {
        assert!(
            px_c4[band_at + c].abs_diff(px_r4[band_at + c]) <= 2,
            "row-2 band mismatch ch={c}: tiled={} ref={}",
            px_c4[band_at + c],
            px_r4[band_at + c],
        );
    }
}

#[test]
fn gpu_tiled_el_cache_evicts_lru_and_recycles_within_tight_budget() {
    // 500x12000 expands to 502x12002 with 1 px `GROW_RECT_PAD`, fitting in a single 512x512
    // column/row tile bucket per 512 px scroll step inside the 500x500 viewport.
    const W: u32 = 500;
    const H: u32 = 500;
    fn view(scroll_y: &f32, _: &mut crate::Cx<f32>) -> crate::El {
        crate::el().size(W as f32, H as f32).child(
            crate::el()
                .absolute(0.0, -*scroll_y)
                .size(W as f32, 12_000.0)
                .motion(crate::Spring::NONE)
                .cache()
                .fill(crate::Color { r: 0.2, g: 0.5, b: 0.8, a: 1.0 }),
        )
    }

    let Some(gpu) = Gpu::test_headless() else { return };
    let fmt = wgpu::TextureFormat::Bgra8Unorm;
    let out = crate::render::Offscreen::with_format(&gpu.device, W, H, fmt);
    let mut renderer = Renderer::new(&gpu.device, fmt);
    let budget = 3 * 512 * 512 * 4; // 3 full SDR tiles max (3 MiB)
    renderer.set_cache_budget(budget);
    let mut rt = crate::Runtime::new(0.0f32, view, (W as f32, H as f32), crate::Env::new(true, 1.0));
    rt.set_srgb_blend(true);

    let mut allocs_at_cap = 0u64;
    for row in 0..6u32 {
        rt.update(|y, tx| { *y = (row * 512) as f32; tx.motion(crate::Spring::NONE); });
        rt.frame(1.0 / 60.0);
        renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &out, &mut rt);
        assert!(
            renderer.layers.planner.dispositions.iter().any(|d| matches!(d, Disposition::Tiled { .. })),
            "row {row}: oversized cache must use Disposition::Tiled",
        );
        let stats = renderer.layer_stats();
        assert!(stats.bytes <= budget, "row {row}: bytes {} exceeded budget {budget}", stats.bytes);
        assert!(stats.targets <= 3, "row {row}: targets {} exceeded 3", stats.targets);
        if row == 2 {
            allocs_at_cap = stats.allocations;
        } else if row > 2 {
            assert_eq!(
                stats.allocations, allocs_at_cap,
                "row {row}: scrolling past budget must recycle exact 512x512 tile textures with zero new allocations",
            );
        }
    }
}

#[test]
fn gpu_tiled_el_cache_falls_back_when_visible_tiles_exceed_budget() {
    const W: u32 = 512;
    const H: u32 = 800; // requires 2 rows = 2 MiB at 4 B/px SDR
    fn view(_: &(), _: &mut crate::Cx<()>) -> crate::El {
        crate::el().size(W as f32, H as f32).child(
            crate::el()
                .size(512.0, 8000.0)
                .cache()
                .fill(crate::Color { r: 0.7, g: 0.2, b: 0.3, a: 1.0 }),
        )
    }

    let Some(gpu) = Gpu::test_headless() else { return };
    let fmt = wgpu::TextureFormat::Bgra8Unorm;
    let out = crate::render::Offscreen::with_format(&gpu.device, W, H, fmt);
    let mut renderer = Renderer::new(&gpu.device, fmt);
    renderer.set_cache_budget(512 * 512 * 4); // 1 MiB < 2 MiB needed for visible tiles
    let mut rt = crate::Runtime::new((), view, (W as f32, H as f32), crate::Env::new(true, 1.0));
    rt.set_srgb_blend(true);

    rt.frame(0.0);
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &out, &mut rt);
    assert!(
        !renderer.layers.planner.dispositions.iter().any(|d| matches!(d, Disposition::Tiled { .. })),
        "over-budget visible tile set must fall back cleanly",
    );
    assert!(rt.text.atlas.resident_caches.is_empty());
    assert!(rt.text.atlas.resident_cache_tiles.is_empty());
    let px = out.read(&gpu.device);
    let mid = ((600 * W + 256) * 4) as usize;
    assert_eq!(px[mid + 3], 255, "fallback must still draw visible lower pixels");
    assert!(px[mid + 2] > px[mid + 1], "fallback must preserve red-dominant BGRA fill");
}

#[test]
fn subpixel_phase_hashing_applies_to_4096_or_smaller_tileable_el_cache() {
    fn view(&(ox, oy): &(f32, f32), _: &mut crate::Cx<(f32, f32)>) -> crate::El {
        crate::el().size(1600.0, 1200.0).child(
            crate::el()
                .absolute(ox, oy)
                .size(1600.0, 3000.0)
                .motion(crate::Spring::NONE)
                .pixel_snap(false)
                .cache()
                .fill(crate::Color { r: 0.2, g: 0.3, b: 0.4, a: 1.0 })
                .child(
                    crate::el()
                        .absolute(16.0, 520.0)
                        .size(120.0, 80.0)
                        .fill(crate::Color { r: 0.9, g: 0.2, b: 0.1, a: 1.0 }),
                ),
        )
    }

    let mut rt = crate::Runtime::new((0.0f32, 0.0f32), view, (1600.0, 1200.0), crate::Env::new(true, 1.0));
    rt.frame(0.0);
    let (_, _, sig_zero, _) = find_cache_marker(&rt.instances).expect("1600x3000 cache marker");

    rt.update(|p, tx| { *p = (-12.0, -250.0); tx.motion(crate::Spring::NONE); });
    rt.frame(1.0 / 60.0);
    let (_, _, sig_int, _) = find_cache_marker(&rt.instances).expect("after int scroll");
    assert_eq!(sig_int, sig_zero, "integer scroll must preserve <= 4096 px tileable signature");

    rt.update(|p, tx| { *p = (-12.0, -250.5); tx.motion(crate::Spring::NONE); });
    rt.frame(1.0 / 60.0);
    let (_, _, sig_frac_y, _) = find_cache_marker(&rt.instances).expect("after frac y");
    assert_ne!(sig_frac_y, sig_zero, "fractional Y phase must change <= 4096 px tileable signature");

    rt.update(|p, tx| { *p = (-12.0, -512.5); tx.motion(crate::Spring::NONE); });
    rt.frame(1.0 / 60.0);
    let (_, _, sig_same_phase, _) = find_cache_marker(&rt.instances).expect("after same-phase scroll");
    assert_eq!(sig_same_phase, sig_frac_y, "integer step at same fractional phase must preserve signature");

    rt.update(|p, tx| { *p = (-12.25, -250.0); tx.motion(crate::Spring::NONE); });
    rt.frame(1.0 / 60.0);
    let (_, _, sig_frac_x, _) = find_cache_marker(&rt.instances).expect("after frac x");
    assert_ne!(sig_frac_x, sig_zero, "fractional X phase must change <= 4096 px tileable signature");
}

#[test]
fn gpu_over_budget_2048_to_4096_panes_route_to_tiled_within_default_sdr_budget() {
    const W: u32 = 1600;
    const H: u32 = 1200;
    const DEFAULT_SDR_BUDGET: u64 = 16 * 1024 * 1024;
    fn view(&(cached, pane_w, pane_h, scroll_y): &(bool, f32, f32, f32), _: &mut crate::Cx<(bool, f32, f32, f32)>) -> crate::El {
        let mut sheet = crate::el()
            .absolute(0.0, -scroll_y)
            .size(pane_w, pane_h)
            .motion(crate::Spring::NONE)
            .opacity(0.8)
            .fill(crate::Color { r: 0.14, g: 0.24, b: 0.44, a: 1.0 })
            .child(crate::el().absolute(480.0, 480.0).size(80.0, 80.0).fill(crate::Color { r: 0.9, g: 0.3, b: 0.1, a: 1.0 }))
            .child(crate::el().absolute(496.0, 496.0).size(48.0, 48.0).fill(crate::Color { r: 0.1, g: 0.85, b: 0.4, a: 0.5 }))
            .child(crate::el().absolute(40.0, 1600.0).size(600.0, 120.0).fill(crate::Color { r: 0.95, g: 0.8, b: 0.1, a: 1.0 }));
        if cached {
            sheet = sheet.cache();
        }
        crate::el()
            .size(W as f32, H as f32)
            .fill(crate::Color { r: 0.08, g: 0.09, b: 0.12, a: 1.0 })
            .child(sheet)
    }

    let Some(gpu) = Gpu::test_headless() else { return };
    let fmt = wgpu::TextureFormat::Bgra8Unorm;
    let out_cached = crate::render::Offscreen::with_format(&gpu.device, W, H, fmt);
    let out_ref = crate::render::Offscreen::with_format(&gpu.device, W, H, fmt);
    let mut renderer = Renderer::new(&gpu.device, fmt);
    let mut ref_renderer = Renderer::new(&gpu.device, fmt);
    assert_eq!(renderer.cache_budget(), DEFAULT_SDR_BUDGET);

    // 1. 1600x3000 (4.8M px, 19.09 MiB monolithic > 16 MiB) in 1600x1200 viewport -> Tiled (9.75 MiB).
    let mut rt = crate::Runtime::new((true, 1600.0, 3000.0, 0.0), view, (W as f32, H as f32), crate::Env::new(true, 1.0));
    let mut rt_ref = crate::Runtime::new((false, 1600.0, 3000.0, 0.0), view, (W as f32, H as f32), crate::Env::new(true, 1.0));
    rt.set_srgb_blend(true);
    rt_ref.set_srgb_blend(true);

    rt.frame(0.0);
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &out_cached, &mut rt);
    assert!(
        renderer.layers.planner.dispositions.iter().any(|d| matches!(d, Disposition::Tiled { .. })),
        "1600x3000 pane must route to Disposition::Tiled: {:?}",
        renderer.layers.planner.dispositions,
    );
    let s1 = renderer.layer_stats();
    assert!(s1.bytes <= DEFAULT_SDR_BUDGET, "1600x3000 tiles {} exceeded 16 MiB", s1.bytes);
    assert!(s1.targets <= MAX_RETAINED_TARGETS);
    assert_eq!(s1.targets, 12);
    assert_eq!(s1.extra_passes, 12);

    rt_ref.frame(0.0);
    ref_renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &out_ref, &mut rt_ref);
    let px_c = out_cached.read(&gpu.device);
    let px_r = out_ref.read(&gpu.device);
    for y in [10u32, 490, 511, 512, 520, 1100] {
        for x in [10u32, 490, 511, 512, 520, 1550] {
            let at = ((y * W + x) * 4) as usize;
            for c in 0..4 {
                assert!(
                    px_c[at + c].abs_diff(px_r[at + c]) <= 2,
                    "1600x3000 parity mismatch at ({x},{y}) ch={c}: tiled={} ref={}",
                    px_c[at + c],
                    px_r[at + c],
                );
            }
        }
    }

    // Warm unchanged frame elides children with zero raster passes or allocations.
    let allocs_f1 = s1.allocations;
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    assert!(find_cache_marker(&rt.instances).expect("marker").3, "warm tiled 1600x3000 must elide");
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &out_cached, &mut rt);
    assert_eq!(renderer.layer_stats().extra_passes, 0);
    assert_eq!(renderer.layer_stats().allocations, allocs_f1);

    // Scrolling into row 3 rasterizes only the 4 newly visible tiles and stays <= 16 MiB.
    rt.update(|s, tx| { s.3 = 600.0; tx.motion(crate::Spring::NONE); });
    rt.frame(1.0 / 60.0);
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &out_cached, &mut rt);
    let s3 = renderer.layer_stats();
    assert_eq!(s3.extra_passes, 4, "only newly exposed row-3 tiles should rasterize");
    assert!(s3.bytes <= DEFAULT_SDR_BUDGET);
    rt_ref.update(|s, tx| { s.3 = 600.0; tx.motion(crate::Spring::NONE); });
    rt_ref.frame(1.0 / 60.0);
    ref_renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &out_ref, &mut rt_ref);
    let px_c3 = out_cached.read(&gpu.device);
    let px_r3 = out_ref.read(&gpu.device);
    let band_at = ((1050 * W + 200) * 4) as usize;
    for c in 0..4 {
        assert!(px_c3[band_at + c].abs_diff(px_r3[band_at + c]) <= 2);
    }

    // 2. 2880x1800 (5.18M px, 20.84 MiB monolithic > 16 MiB) clipped inside 1440x900 -> Tiled (6 MiB).
    let (rw, rh) = (1440u32, 900u32);
    let out_r = crate::render::Offscreen::with_format(&gpu.device, rw, rh, fmt);
    let mut ren_r = Renderer::new(&gpu.device, fmt);
    let mut rt_r = crate::Runtime::new((true, 2880.0, 1800.0, 0.0), view, (rw as f32, rh as f32), crate::Env::new(true, 1.0));
    rt_r.set_srgb_blend(true);
    rt_r.frame(0.0);
    ren_r.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &out_r, &mut rt_r);
    assert!(
        ren_r.layers.planner.dispositions.iter().any(|d| matches!(d, Disposition::Tiled { .. })),
        "clipped 2880x1800 pane must route to Disposition::Tiled",
    );
    let sr = ren_r.layer_stats();
    assert!(sr.bytes <= DEFAULT_SDR_BUDGET, "2880x1800 clipped tiles {} exceeded 16 MiB", sr.bytes);
    assert_eq!(sr.targets, 6);
    rt_r.invalidate();
    rt_r.frame(1.0 / 60.0);
    assert!(find_cache_marker(&rt_r.instances).expect("marker").3, "warm 2880x1800 must elide");
    ren_r.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &out_r, &mut rt_r);
    assert_eq!(ren_r.layer_stats().extra_passes, 0);
}

#[test]
fn gpu_monolithic_tiled_transitions_and_budget_contention_stay_within_cap() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let fmt = wgpu::TextureFormat::Bgra8Unorm;

    // Part 1: Monolithic -> Tiled -> Monolithic transition cleanup under default 16 MiB SDR.
    const W1: u32 = 1600;
    const H1: u32 = 1024;
    const DEFAULT_SDR_BUDGET: u64 = 16 * 1024 * 1024;
    fn grow_view(pane_h: &f32, _: &mut crate::Cx<f32>) -> crate::El {
        crate::el().size(W1 as f32, H1 as f32).child(
            crate::el()
                .size(1600.0, *pane_h)
                .motion(crate::Spring::NONE)
                .cache()
                .fill(crate::Color { r: 0.2, g: 0.4, b: 0.7, a: 1.0 }),
        )
    }
    let out1 = crate::render::Offscreen::with_format(&gpu.device, W1, H1, fmt);
    let mut ren1 = Renderer::new(&gpu.device, fmt);
    let mut rt1 = crate::Runtime::new(1024.0f32, grow_view, (W1 as f32, H1 as f32), crate::Env::new(true, 1.0));
    rt1.set_srgb_blend(true);

    // Frame 1: 1600x1024 fits monolithically (~6.9 MiB <= 16 MiB).
    rt1.frame(0.0);
    ren1.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &out1, &mut rt1);
    assert!(ren1.layers.planner.dispositions.iter().any(|d| matches!(d, Disposition::Render { cache: Some(_), .. })));
    assert!(ren1.layers.tiled.active.is_empty());
    assert!(rt1.text.atlas.resident_cache_tiles.is_empty());

    // Frame 2: Grow to 1600x3000 -> routes to Tiled and drops stale monolithic entry from `retained`.
    rt1.update(|h, tx| { *h = 3000.0; tx.motion(crate::Spring::NONE); });
    rt1.frame(1.0 / 60.0);
    ren1.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &out1, &mut rt1);
    assert!(ren1.layers.planner.dispositions.iter().any(|d| matches!(d, Disposition::Tiled { .. })));
    assert!(ren1.layers.retained.is_empty(), "stale monolithic target must be dropped on mono->tiled transition");
    assert!(!rt1.text.atlas.resident_cache_tiles.is_empty());
    assert!(ren1.layer_stats().bytes <= DEFAULT_SDR_BUDGET);

    // Frame 3: Shrink back to 1600x1024 -> transitions cleanly back to monolithic and drops tiles.
    rt1.update(|h, tx| { *h = 1024.0; tx.motion(crate::Spring::NONE); });
    rt1.frame(1.0 / 60.0);
    ren1.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &out1, &mut rt1);
    assert!(ren1.layers.planner.dispositions.iter().any(|d| matches!(d, Disposition::Render { cache: Some(_), .. })));
    assert!(ren1.layers.tiled.active.is_empty() && ren1.layers.tiled.retained.is_empty());
    assert!(rt1.text.atlas.resident_cache_tiles.is_empty());
    assert!(ren1.layer_stats().bytes <= DEFAULT_SDR_BUDGET);

    // Part 2: Multi-layer contention + elided warm-tile preservation when sibling disappears.
    const W2: u32 = 1024;
    const H2: u32 = 500;
    const CONTENTION_BUDGET: u64 = 8 * 1024 * 1024;
    fn contention_view(show_a: &bool, _: &mut crate::Cx<bool>) -> crate::El {
        let mut root = crate::el().size(W2 as f32, H2 as f32);
        if *show_a {
            root = root.child(
                crate::el()
                    .key("pane-a")
                    .absolute(0.0, 0.0)
                    .size(1000.0, 1000.0)
                    .cache()
                    .fill(crate::Color { r: 0.15, g: 0.25, b: 0.65, a: 1.0 }),
            );
        }
        root.child(
            crate::el()
                .key("pane-b")
                .absolute(0.0, 0.0)
                .size(1000.0, 1200.0)
                .cache()
                .fill(crate::Color { r: 0.2, g: 0.8, b: 0.3, a: 1.0 }),
        )
    }
    let out2 = crate::render::Offscreen::with_format(&gpu.device, W2, H2, fmt);
    let mut ren2 = Renderer::new(&gpu.device, fmt);
    ren2.set_cache_budget(CONTENTION_BUDGET);
    let mut rt2 = crate::Runtime::new(true, contention_view, (W2 as f32, H2 as f32), crate::Env::new(true, 1.0));
    rt2.set_srgb_blend(true);

    // Frame 1: A claims 4 MiB monolithic; B (4.75 MiB mono > 4 MiB remaining) routes to 2 MiB tiles.
    rt2.frame(0.0);
    ren2.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &out2, &mut rt2);
    assert!(ren2.layers.planner.dispositions.iter().any(|d| matches!(d, Disposition::Render { cache: Some(_), .. })));
    assert!(ren2.layers.planner.dispositions.iter().any(|d| matches!(d, Disposition::Tiled { .. })));
    assert!(ren2.layer_stats().bytes <= CONTENTION_BUDGET);

    // Frame 2: Warm hit keeps A monolithic Cached (never routed to tiling) and B Tiled with 0 passes.
    rt2.invalidate();
    rt2.frame(1.0 / 60.0);
    ren2.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &out2, &mut rt2);
    assert!(ren2.layers.planner.dispositions.iter().any(|d| matches!(d, Disposition::Cached { cache: Some(_), .. })));
    assert!(ren2.layers.planner.dispositions.iter().any(|d| matches!(d, Disposition::Tiled { .. })));
    assert_eq!(ren2.layer_stats().extra_passes, 0);

    // Frame 3: Hide A while B stays elided -> B must keep compositing from its warm tiles (no blank flash).
    rt2.update(|show_a, tx| { *show_a = false; tx.motion(crate::Spring::NONE); });
    rt2.frame(1.0 / 60.0);
    ren2.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &out2, &mut rt2);
    assert!(ren2.layers.planner.dispositions.iter().any(|d| matches!(d, Disposition::Tiled { .. })));
    assert_eq!(ren2.layer_stats().extra_passes, 0);
    assert!(ren2.layer_stats().bytes <= CONTENTION_BUDGET);
    let px = out2.read(&gpu.device);
    let sample = ((250 * W2 + 500) * 4) as usize;
    assert_eq!(px[sample + 3], 255, "elided warm-tiled pane must never flash blank");
    assert!(px[sample + 1] > px[sample + 2], "green-dominant BGRA fill must remain visible");
}

fn test_rect(rect: [f32; 4], fill: [f32; 4], clip: [f32; 4]) -> Instance {
    Instance { rect, radii: [0.0; 4], fill, border: [0.0; 4], params: [0.0, KIND_RECT, 0.0, 1.0], uv: [0.0; 4], clip, fade: [0; 4] }
}

fn test_shadow(rect: [f32; 4], sigma: f32, fill: [f32; 4]) -> Instance {
    Instance { rect, radii: [4.0; 4], fill, border: [0.0; 4], params: [0.0, KIND_SHADOW, sigma, 1.0], uv: [0.0; 4], clip: NO_CLIP, fade: [0; 4] }
}

fn test_rotated_glyph(rect: [f32; 4], angle: f32, fill: [f32; 4]) -> Instance {
    Instance { rect, radii: [0.0; 4], fill, border: [0.0; 4], params: [angle, KIND_GLYPH, 0.0, 1.0], uv: [0.0, 0.0, 16.0, 16.0], clip: NO_CLIP, fade: [0; 4] }
}

#[test]
fn instance_tile_bounds_covers_shadows_rotated_glyphs_clips_and_unknowns() {
    let r = test_rect([10.0, 20.0, 40.0, 30.0], [1.0; 4], NO_CLIP);
    assert_eq!(instance_tile_bounds(&r), TileBounds::Box([8.0, 18.0, 52.0, 52.0]));
    let sh = test_shadow([490.0, 490.0, 15.0, 15.0], 10.0, [0.0, 0.0, 0.0, 0.6]);
    assert_eq!(instance_tile_bounds(&sh), TileBounds::Box([458.0, 458.0, 537.0, 537.0]));
    let rg = test_rotated_glyph([500.0, 100.0, 12.0, 40.0], std::f32::consts::FRAC_PI_2, [1.0; 4]);
    let TileBounds::Box(b) = instance_tile_bounds(&rg) else { panic!("expected finite box") };
    assert!(b[0] <= 485.1 && b[2] >= 526.9, "rotated glyph must cross x=512 seam: {b:?}");
    let clipped = test_rect([0.0, 0.0, 1024.0, 1024.0], [1.0; 4], [600.0, 600.0, 700.0, 700.0]);
    assert_eq!(instance_tile_bounds(&clipped), TileBounds::Box([599.0, 599.0, 701.0, 701.0]));
    let empty_clip = test_rect([0.0, 0.0, 100.0, 100.0], [1.0; 4], [200.0, 0.0, 100.0, 100.0]);
    assert_eq!(instance_tile_bounds(&empty_clip), TileBounds::Empty);
    assert_eq!(instance_tile_bounds(&Instance { params: [0.0, 99.0, 0.0, 1.0], ..r }), TileBounds::Unbounded);
    assert_eq!(instance_tile_bounds(&test_rect([f32::NAN, 0.0, 10.0, 10.0], [1.0; 4], NO_CLIP)), TileBounds::Unbounded);
    let runs = [2..5, 10..15, 30..31];
    assert!(!has_visible_in_range(&runs, &(0..2)) && has_visible_in_range(&runs, &(4..6)));
    assert!(!has_visible_in_range(&runs, &(5..10)) && has_visible_in_range(&runs, &(12..13)));
    assert!(!has_visible_in_range(&runs, &(31..50)) && !has_visible_in_range(&runs, &(10..10)));
}

#[test]
fn dirty_tile_runs_cull_disjoint_instances_preserve_seams_and_skip_markers() {
    let grid = TileGrid::compute([0.0, 0.0, 1024.0, 6000.0], [0.0, 0.0, 1024.0, 1024.0], 512).unwrap();
    let coords = [(0, 0), (1, 0), (0, 1), (1, 1)];
    let mut unknown = test_rect([10.0, 10.0, 10.0, 10.0], [1.0; 4], NO_CLIP);
    unknown.params[1] = 99.0;
    let instances = vec![
        Instance::begin_layer([0.0, 0.0, 1024.0, 6000.0], NO_CLIP, LayerSpec::default()),
        test_rect([16.0, 16.0, 64.0, 64.0], [1.0; 4], NO_CLIP),          // 1: tile (0,0)
        test_rect([120.0, 40.0, 64.0, 64.0], [1.0; 4], NO_CLIP),         // 2: tile (0,0) -> coalesced 1..3
        test_rect([600.0, 40.0, 64.0, 64.0], [1.0; 4], NO_CLIP),         // 3: tile (1,0)
        test_rect([600.0, 600.0, 64.0, 64.0], [1.0; 4], NO_CLIP),        // 4: tile (1,1)
        test_rect([40.0, 1200.0, 64.0, 64.0], [1.0; 4], NO_CLIP),        // 5: offscreen row 2
        test_shadow([490.0, 490.0, 15.0, 15.0], 10.0, [0.0, 0.0, 0.0, 0.7]), // 6: bleeds into all 4 tiles
        test_rotated_glyph([500.0, 100.0, 12.0, 40.0], std::f32::consts::FRAC_PI_2, [1.0; 4]), // 7: (0,0)+(1,0)
        Instance::begin_layer([0.0, 520.0, 400.0, 200.0], [0.0, 520.0, 400.0, 720.0], LayerSpec::default()), // 8
        test_rect([40.0, 560.0, 80.0, 80.0], [1.0; 4], NO_CLIP),         // 9: inline child in (0,1)
        Instance::end_layer(),                                           // 10
        Instance::begin_layer([0.0, 0.0, 200.0, 200.0], NO_CLIP, LayerSpec { opacity: 0.0, ..Default::default() }), // 11
        test_rect([20.0, 20.0, 50.0, 50.0], [1.0; 4], NO_CLIP),          // 12: hidden child -> skipped
        Instance::end_layer(),                                           // 13
        unknown,                                                         // 14: unbounded -> all 4 tiles
        Instance::end_layer(),                                           // 15
    ];
    let plan = vec![
        Layer { edges: [0.0, 0.0, 1024.0, 6000.0], vis: [0.0, 0.0, 1024.0, 1024.0], ..dummy_layer(0, 15, None) },
        Layer { clip: [0.0, 520.0, 400.0, 720.0], ..dummy_layer(8, 10, Some(0)) },
        Layer { opacity: 0.0, planned: Planned::Hidden, ..dummy_layer(11, 13, Some(0)) },
    ];
    let runs = compute_dirty_tile_runs(&instances, &plan, 0, &grid, &coords);
    assert_eq!(runs[0], vec![1..3, 6..8, 14..15], "tile (0,0)");
    assert_eq!(runs[1], vec![3..4, 6..8, 14..15], "tile (1,0)");
    assert_eq!(runs[2], vec![6..7, 9..10, 14..15], "tile (0,1)");
    assert_eq!(runs[3], vec![4..5, 6..7, 14..15], "tile (1,1)");
}

#[test]
fn gpu_tiled_el_cache_culls_disjoint_instances_with_bit_exact_seam_parity() {
    // 1020x6000 expands to 1022x6002 with 1 px `GROW_RECT_PAD`, yielding 2x2 = 4 visible 512x512 tiles.
    const W: u32 = 1020;
    const H: u32 = 1020;
    fn view(_: &(), _: &mut crate::Cx<()>) -> crate::El {
        let mut sheet = crate::el()
            .size(1020.0, 6000.0)
            .cache()
            .fill(crate::Color { r: 0.12, g: 0.16, b: 0.24, a: 1.0 });
        for q in 0..4u32 {
            let (ox, oy) = ((q & 1) as f32 * 512.0, (q >> 1) as f32 * 512.0);
            for i in 0..40u32 {
                let (x, y) = (ox + 20.0 + (i % 8) as f32 * 52.0, oy + 20.0 + (i / 8) as f32 * 76.0);
                sheet = sheet.child(crate::el().absolute(x, y).size(36.0, 36.0).fill(crate::Color {
                    r: 0.2 + 0.18 * q as f32, g: 0.25 + 0.015 * i as f32, b: 0.85 - 0.15 * q as f32, a: 1.0,
                }));
            }
        }
        for i in 0..160u32 {
            sheet = sheet.child(
                crate::el()
                    .absolute(24.0 + (i % 10) as f32 * 90.0, 1200.0 + (i / 10) as f32 * 260.0)
                    .size(48.0, 48.0)
                    .fill(crate::Color { r: 0.9, g: 0.5, b: 0.1, a: 1.0 }),
            );
        }
        // Shadow in tile (0,0) bleeding across x=511/512 and y=511/512, bordered rect, and clipped sublayer.
        sheet = sheet
            .child(
                crate::el().absolute(484.0, 484.0).size(22.0, 22.0).radius(6.0)
                    .shadow(4.0, 14.0, crate::Color { r: 0.0, g: 0.0, b: 0.0, a: 0.85 })
                    .fill(crate::Color { r: 0.95, g: 0.35, b: 0.15, a: 1.0 }),
            )
            .child(
                crate::el().absolute(492.0, 220.0).size(44.0, 64.0).radius(10.0)
                    .border(4.0, crate::Color { r: 0.95, g: 0.9, b: 0.2, a: 1.0 })
                    .fill(crate::Color { r: 0.15, g: 0.65, b: 0.85, a: 0.9 }),
            )
            .child(
                crate::el().absolute(460.0, 720.0).size(120.0, 80.0).clip_soft(0.0).child(
                    crate::el().absolute(-20.0, -10.0).size(160.0, 100.0)
                        .fill(crate::Color { r: 0.2, g: 0.85, b: 0.45, a: 0.8 }),
                ),
            );
        crate::el().size(W as f32, H as f32).fill(crate::Color { r: 0.05, g: 0.06, b: 0.08, a: 1.0 }).child(sheet)
    }

    let Some(gpu) = Gpu::test_headless() else { return };
    let fmt = wgpu::TextureFormat::Bgra8Unorm;
    let out_c = crate::render::Offscreen::with_format(&gpu.device, W, H, fmt);
    let out_u = crate::render::Offscreen::with_format(&gpu.device, W, H, fmt);
    let (mut culled, mut unculled) = (Renderer::new(&gpu.device, fmt), Renderer::new(&gpu.device, fmt));
    unculled.layers.tiled.disable_spatial_cull = true;
    let mut rt_c = crate::Runtime::new((), view, (W as f32, H as f32), crate::Env::new(true, 1.0));
    let mut rt_u = crate::Runtime::new((), view, (W as f32, H as f32), crate::Env::new(true, 1.0));
    rt_c.set_srgb_blend(true);
    rt_u.set_srgb_blend(true);
    rt_c.frame(0.0);
    rt_u.frame(0.0);

    culled.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &out_c, &mut rt_c);
    unculled.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &out_u, &mut rt_u);
    assert_eq!((culled.layer_stats().extra_passes, unculled.layer_stats().extra_passes), (4, 4));
    let (dc, du) = (
        culled.layers.tiled.drawn_instances.load(Ordering::Relaxed),
        unculled.layers.tiled.drawn_instances.load(Ordering::Relaxed),
    );
    assert!(dc * 4 < du, "spatial tile culling must slash submitted instances: culled={dc} unculled={du}");
    assert_eq!(out_c.read(&gpu.device), out_u.read(&gpu.device), "culled tiled render must be bit-identical");
}

#[test]
fn gpu_tiled_cull_matches_unculled_for_rotated_glyphs_shadows_and_inline_scissors() {
    const W: u32 = 1024;
    const H: u32 = 512;
    let Some(gpu) = Gpu::test_headless() else { return };
    let fmt = wgpu::TextureFormat::Bgra8Unorm;
    let out_c = crate::render::Offscreen::with_format(&gpu.device, W, H, fmt);
    let out_u = crate::render::Offscreen::with_format(&gpu.device, W, H, fmt);
    let (mut culled, mut unculled) = (Renderer::new(&gpu.device, fmt), Renderer::new(&gpu.device, fmt));
    unculled.layers.tiled.disable_spatial_cull = true;

    let mut atlas_c = crate::text::Atlas::new();
    atlas_c.data.resize((crate::text::ATLAS_SIZE * crate::text::ATLAS_SIZE) as usize, 0);
    for y in 0..16usize {
        for x in 0..16usize {
            atlas_c.data[y * crate::text::ATLAS_SIZE as usize + x] = ((x * 15 + y * 9) & 0xff) as u8;
        }
    }
    atlas_c.dirty = Some((0, 16));
    let mut atlas_u = crate::text::Atlas::new();
    atlas_u.data = atlas_c.data.clone();
    atlas_u.dirty = Some((0, 16));

    // Oversized 1024x6000 cached layer -> 2 visible 512x512 tiles with seam at x=511/512.
    let mut open = Instance::begin_layer([0.0, 0.0, 1024.0, 6000.0], NO_CLIP, LayerSpec::default());
    open.params[3] = 1.0;
    open.radii = pack_u64_f32(77);
    open.uv = pack_u64_f32(1);
    let mut instances = vec![
        open,
        test_rect([2.0, 2.0, 1020.0, 5996.0], [0.1, 0.14, 0.2, 1.0], NO_CLIP),
        test_shadow([485.0, 120.0, 20.0, 40.0], 12.0, [0.0, 0.0, 0.0, 0.85]),
        test_rotated_glyph([500.0, 240.0, 12.0, 48.0], std::f32::consts::FRAC_PI_2, [0.95, 0.85, 0.2, 1.0]),
        Instance::begin_layer([460.0, 320.0, 104.0, 80.0], [460.0, 320.0, 564.0, 400.0], LayerSpec::default()),
        test_rect([420.0, 300.0, 180.0, 120.0], [0.2, 0.8, 0.5, 1.0], NO_CLIP),
        Instance::end_layer(),
        Instance::begin_layer([40.0, 40.0, 100.0, 100.0], NO_CLIP, LayerSpec { opacity: 0.0, ..Default::default() }),
        test_rect([40.0, 40.0, 100.0, 100.0], [1.0, 0.0, 0.0, 1.0], NO_CLIP),
        Instance::end_layer(),
    ];
    for i in 0..80u32 {
        instances.push(test_rect([20.0, 900.0 + i as f32 * 50.0, 40.0, 30.0], [0.8, 0.2, 0.2, 1.0], NO_CLIP));
    }
    instances.push(Instance::end_layer());

    let clear = [0.0, 0.0, 0.0, 1.0];
    culled.prepare(&gpu.device, &gpu.queue, &mut atlas_c, &instances, (W, H));
    let mut enc_c = gpu.device.create_command_encoder(&Default::default());
    culled.draw(&mut enc_c, &out_c.view, clear);
    out_c.copy(&mut enc_c);
    let _ = culled.submit(&gpu.queue, enc_c);

    unculled.prepare(&gpu.device, &gpu.queue, &mut atlas_u, &instances, (W, H));
    let mut enc_u = gpu.device.create_command_encoder(&Default::default());
    unculled.draw(&mut enc_u, &out_u.view, clear);
    out_u.copy(&mut enc_u);
    let _ = unculled.submit(&gpu.queue, enc_u);

    assert_eq!(culled.layer_stats().extra_passes, 2);
    let (dc, du) = (
        culled.layers.tiled.drawn_instances.load(Ordering::Relaxed),
        unculled.layers.tiled.drawn_instances.load(Ordering::Relaxed),
    );
    assert!(dc < 20 && du > 150, "offscreen instances must be culled: culled={dc} unculled={du}");
    assert_eq!(out_c.read(&gpu.device), out_u.read(&gpu.device), "seam render must be bit-identical");
}
