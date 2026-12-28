use rune_core::HashMap;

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
        isolated: false, filter: crate::render::LayerFilter::Linear, mips: false,
        blur: 0.0,
        blur_atlas: false,
        shader: None,
        mask: None,
        motion_blur: None,
        motion_blur_reach: [0.0; 2],
        drop_shadow: None,
        drop_shadow_reach: [0.0; 4], render_effect: None, render_effect_reach: [0.0; 4],
        scroll_fade_blur: None,
        fade_stops: None,
        support: 0.0,
        cache: None,
        cached_hit: false,
        planned: Planned::Inline,
        turn: None,
        free: false, hw_bilinear: false,
        frame: [0.0; 4],
        hole: [0.0; 4],
        inline_cutout: cutout::InlineCutout::None, dither: Default::default(),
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
    let mut map: HashMap<u64, ResidentTileEntry> = Default::default();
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
        Layer { drop_shadow: Some(0), ..dummy_layer(2, 6, Some(0)) },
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
fn gpu_drop_shadow_cached_layer_and_descendant_are_rejected_from_tiled() {
    let Some(gpu) = Gpu::test_headless() else { return };
    const W: u32 = 320;
    const H: u32 = 320;
    let target = crate::render::Offscreen::new(&gpu.device, W, H);

    // 1. Cached parent containing a drop_shadow child: scope_is_tileable must reject tiling.
    fn child_shadow_view(_: &(), _: &mut crate::Cx<()>) -> crate::El {
        let shadow = crate::Color { r: 0.0, g: 0.0, b: 0.0, a: 0.8 };
        let sheet = crate::el()
            .size(640.0, 6000.0)
            .cache()
            .fill(crate::Color { r: 0.2, g: 0.3, b: 0.4, a: 1.0 })
            .child(
                crate::el()
                    .absolute(20.0, 20.0)
                    .size(120.0, 80.0)
                    .fill(crate::Color { r: 0.9, g: 0.9, b: 0.9, a: 1.0 })
                    .drop_shadow(0.0, 8.0, 12.0, shadow),
            );
        crate::el().size(W as f32, H as f32).child(sheet)
    }
    let mut rt_child = crate::Runtime::new((), child_shadow_view, (W as f32, H as f32), crate::Env::new(true, 1.0));
    rt_child.frame(0.0);
    let mut ren_child = Renderer::new(&gpu.device, crate::render::OFFSCREEN_FORMAT);
    ren_child.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt_child);
    assert!(
        ren_child.layers_fx().planner.dispositions.iter().all(|d| !matches!(d, Disposition::Tiled { .. })),
        "cached scope containing a drop_shadow descendant must never route to Disposition::Tiled: {:?}",
        ren_child.layers_fx().planner.dispositions,
    );

    // 2. Same-element .cache().drop_shadow(..): runtime emits the drop_shadow wrapper outside the
    //    separate inner cache marker, so the outer wrapper renders offscreen and preserves its shadow.
    fn same_el_view(_: &(), _: &mut crate::Cx<()>) -> crate::El {
        let white = crate::Color { r: 1.0, g: 1.0, b: 1.0, a: 1.0 };
        let black = crate::Color { r: 0.0, g: 0.0, b: 0.0, a: 1.0 };
        crate::el().size(W as f32, H as f32).fill(white).child(
            crate::el()
                .absolute(20.0, 20.0)
                .size(120.0, 6000.0)
                .cache()
                .fill(white)
                .drop_shadow(24.0, 0.0, 4.0, black),
        )
    }
    let mut rt_same = crate::Runtime::new((), same_el_view, (W as f32, H as f32), crate::Env::new(true, 1.0));
    rt_same.frame(0.0);
    let mut ren_same = Renderer::new(&gpu.device, crate::render::OFFSCREEN_FORMAT);
    ren_same.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt_same);
    let ds_idx = ren_same
        .layers_fx()
        .plan
        .iter()
        .position(|l| l.drop_shadow.is_some())
        .expect("same-element .cache().drop_shadow() must emit outer drop_shadow layer");
    assert!(
        matches!(ren_same.layers_fx().planner.dispositions[ds_idx], Disposition::Render { .. }),
        "outer drop_shadow wrapper must render offscreen, not tile: {:?}",
        ren_same.layers_fx().planner.dispositions,
    );
    let img = target.read(&gpu.device);
    let shadow_idx = ((60 * W + 152) * 4) as usize;
    assert!(
        img[shadow_idx + 1] < 200,
        "drop shadow on cached element must remain visible: rgba={:?}",
        &img[shadow_idx..shadow_idx + 4],
    );
}

#[test]
fn gpu_warm_tiled_cache_stays_visible_when_ancestor_activates_scroll_fade_blur() {
    let Some(gpu) = Gpu::test_headless() else { return };
    const W: u32 = 240;
    const H: u32 = 240;

    fn view(&oversized: &bool, _: &mut crate::Cx<bool>) -> crate::El {
        let child_h = if oversized { 6000.0 } else { 2048.0 };
        let content = crate::el()
            .size(W as f32, child_h)
            .cache()
            .fill(crate::Color { r: 0.0, g: 1.0, b: 0.0, a: 1.0 });
        crate::el()
            .size(W as f32, H as f32)
            .fill(crate::Color { r: 0.05, g: 0.05, b: 0.08, a: 1.0 })
            .child(
                crate::col()
                    .key("vp")
                    .size(W as f32, H as f32)
                    .scroll(crate::ScrollSpec::default())
                    .scroll_fade(crate::ScrollFade::strength(48.0).blur(7.7).with_end(crate::ScrollFade::strength(16.0)))
                    .child(content),
            )
    }

    let target = crate::render::Offscreen::new(&gpu.device, W, H);
    for oversized in [true, false] {
        let mut rt = crate::Runtime::new(oversized, view, (W as f32, H as f32), crate::Env::new(true, 1.0));
        let mut renderer = Renderer::new(&gpu.device, crate::render::OFFSCREEN_FORMAT);
        if !oversized {
            renderer.set_cache_budget(512 * 1024);
        }

        // Frame 1 at scroll 0: ScrollFade::blur is inactive, so El::cache warms and tiles.
        rt.frame(0.0);
        renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
        assert!(
            renderer.layers_fx().planner.dispositions.iter().any(|d| matches!(d, Disposition::Tiled { .. })),
            "at scroll 0 (blur inactive) cache should tile first (oversized={oversized}): {:?}",
            renderer.layers_fx().planner.dispositions,
        );
        assert!(
            !rt.text.atlas.resident_cache_tiles.is_empty(),
            "tiled cache must populate resident_cache_tiles before blur activates (oversized={oversized})",
        );

        // Frame 2: scrolling activates ancestor ScrollFade::blur; runtime must not elide warm tiles.
        rt.update(|_, tx| tx.scroll_to_instant("vp", 0.0, 120.0));
        rt.frame(1.0 / 60.0);
        renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
        assert!(
            renderer.layers_fx().planner.dispositions.iter().any(|d| matches!(d, Disposition::ScrollFadeBlur { .. })),
            "scrolled outer viewport must activate ScrollFadeBlur (oversized={oversized}): {:?}",
            renderer.layers_fx().planner.dispositions,
        );
        assert!(
            renderer.layers_fx().planner.dispositions.iter().all(|d| !matches!(d, Disposition::Tiled { .. })),
            "warm tiled cache must fall off Disposition::Tiled under active ScrollFadeBlur (oversized={oversized}): {:?}",
            renderer.layers_fx().planner.dispositions,
        );
        let img = target.read(&gpu.device);
        let idx = ((36 * W + 120) * 4) as usize;
        assert!(
            img[idx + 1] > 80,
            "warm tiled cache must stay visible inside blurred strip on transition frame (oversized={oversized}): rgba={:?}",
            &img[idx..idx + 4],
        );
    }
}

#[test]
fn gpu_cached_child_inside_scroll_fade_blur_is_not_tiled_and_stays_visible() {
    let Some(gpu) = Gpu::test_headless() else { return };
    const W: u32 = 240;
    const H: u32 = 240;

    fn view(&oversized: &bool, _: &mut crate::Cx<bool>) -> crate::El {
        let child_h = if oversized { 6000.0 } else { 2048.0 };
        let content = crate::el()
            .size(W as f32, child_h)
            .cache()
            .fill(crate::Color { r: 0.0, g: 1.0, b: 0.0, a: 1.0 });
        crate::el()
            .size(W as f32, H as f32)
            .fill(crate::Color { r: 0.05, g: 0.05, b: 0.08, a: 1.0 })
            .child(
                crate::col()
                    .key("vp")
                    .size(W as f32, H as f32)
                    .scroll(crate::ScrollSpec::default())
                    .scroll_fade(crate::ScrollFade::strength(48.0).blur(7.7))
                    .child(content),
            )
    }

    let target = crate::render::Offscreen::new(&gpu.device, W, H);
    for oversized in [true, false] {
        let mut rt = crate::Runtime::new(oversized, view, (W as f32, H as f32), crate::Env::new(true, 1.0));
        rt.frame(0.0);
        rt.update(|_, tx| tx.scroll_to_instant("vp", 0.0, 120.0));
        rt.frame(1.0 / 60.0);

        let mut renderer = Renderer::new(&gpu.device, crate::render::OFFSCREEN_FORMAT);
        if !oversized {
            renderer.set_cache_budget(512 * 1024);
        }
        renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
        assert!(
            renderer.layers_fx().planner.dispositions.iter().any(|d| matches!(d, Disposition::ScrollFadeBlur { .. })),
            "outer scroll container must keep ScrollFadeBlur (oversized={oversized}): {:?}",
            renderer.layers_fx().planner.dispositions,
        );
        assert!(
            renderer.layers_fx().planner.dispositions.iter().all(|d| !matches!(d, Disposition::Tiled { .. })),
            "El::cache inside ScrollFadeBlur must never route to Disposition::Tiled (oversized={oversized}): {:?}",
            renderer.layers_fx().planner.dispositions,
        );
        let img = target.read(&gpu.device);
        let idx = ((36 * W + 120) * 4) as usize;
        assert!(
            img[idx + 1] > 80,
            "cached content inside blurred strip must remain visible (oversized={oversized}): rgba={:?}",
            &img[idx..idx + 4],
        );
    }
}

#[path = "tiles_gpu_tests.rs"]
mod gpu_cache_tests;
#[path = "tiles_cull_tests.rs"]
mod cull_tests;
