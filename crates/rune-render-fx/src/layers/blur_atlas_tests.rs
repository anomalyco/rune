#[allow(unused_imports)]
use crate::RendererFxAccessExt as _;
use super::plan::LayersBlurAtlasPlanFxExt as _;
use super::rebind::LayersBlurAtlasRebindSuperFxExt as _;
use std::mem::size_of;

use bytemuck::Zeroable;
use rune_core::{Blend, BlendMode};

use super::super::Layers;
use super::super::cutout::InlineCutout;
use super::super::plan::{Layer, Planned};
use super::gpu::quads_bytes_eq_3;
use super::pack::{
    GUTTER, area_u64, bucket_dim, emit_one_page_into, measure_one_page, pack_depth_pages,
    pack_depth_pages_into, pack_reduced_layout, pack_reduced_layout_into, padded_tile_area,
};
use super::plan::reuse::{
    Depth0PageView, MAX_ACTIVE_SLOT_SCAN, MAX_DUPLICATE_NODE_ID_RUN, MAX_POOLED_PLAN_PAGES,
    pack_depth0_with_cohort_into, take_slot_tree_scans, try_reuse_depth0_cohort,
    try_reuse_depth0_pages_into,
};
use super::plan::{finalize_packed_range, has_blur_atlas_candidate};
use super::{
    ActiveAtlasTile, BlurAtlasPlan, BlurAtlasQuad, BlurAtlasScratch, BlurAtlasState,
    BlurCohortSlot, BlurCompositeSource, BlurTier, CaptureCmd, CapturedTileRecord,
    CohortSlotPlacement, PackInput, PackedPage, PackedTile,
};
use crate::{BatchBind, Instance, NO_CLIP};

fn make_layer(planned: Planned, blur: f32) -> Layer {
    Layer {
        begin: 0,
        end: 2,
        parent: None,
        edges: [0.0, 0.0, 64.0, 64.0],
        vis: [0.0, 0.0, 64.0, 64.0],
        clip: NO_CLIP,
        limit: NO_CLIP,
        fade: [0; 4],
        opacity: 1.0,
        blend: Blend::SourceOver,
        blend_mode: BlendMode::Normal,
        isolated: false, filter: crate::LayerFilter::Linear, mips: false,
        blur,
        blur_atlas: false,
        shader: None,
        mask: None,
        motion_blur: None,
        motion_blur_reach: [0.0; 2],
        scroll_fade_blur: None,
        drop_shadow: None,
        drop_shadow_reach: [0.0; 4], render_effect: None, render_effect_reach: [0.0; 4],
        fade_stops: None,
        support: 0.0,
        cache: None,
        cached_hit: false,
        planned,
        turn: None,
        free: false,
        hw_bilinear: false,
        frame: [0.0, 0.0, 64.0, 64.0],
        hole: [0.0; 4],
        inline_cutout: InlineCutout::None, dither: Default::default(),
    }
}

fn quad(seed: f32) -> BlurAtlasQuad {
    BlurAtlasQuad {
        dst_rect: [seed, seed + 1.0, seed + 2.0, seed + 3.0],
        src_rect: [seed + 4.0, seed + 5.0, seed + 6.0, seed + 7.0],
        taps0: [seed + 8.0, seed + 9.0, seed + 10.0, seed + 11.0],
        taps1: [seed + 12.0, seed + 13.0, seed + 14.0, seed + 15.0],
        taps2: [seed + 16.0, seed + 17.0, seed + 18.0, seed + 19.0],
    }
}

#[test]
fn fast_exit_skips_when_no_cohort_and_no_positive_finite_inline_blur() {
    crate::install_fx_bootstrap();
    // Empty plan without a cohort exits immediately; a live/decaying cohort stays active.
    assert!(!has_blur_atlas_candidate(&[], false));
    assert!(has_blur_atlas_candidate(&[], true));

    // Zero, negative, NaN, infinite, and non-inline blurred layers never trigger blur-atlas work.
    let ineligible = [
        make_layer(Planned::Inline, 0.0),
        make_layer(Planned::Inline, -0.0),
        make_layer(Planned::Inline, -3.5),
        make_layer(Planned::Inline, f32::NAN),
        make_layer(Planned::Inline, f32::INFINITY),
        make_layer(Planned::Inline, f32::NEG_INFINITY),
        make_layer(Planned::Hidden, 6.0),
        make_layer(Planned::Covered, 6.0),
    ];
    assert!(!has_blur_atlas_candidate(&ineligible, false));
    assert!(has_blur_atlas_candidate(&ineligible, true));

    // Any positive finite inline blur wakes the planner.
    let mut with_blur = ineligible.to_vec();
    with_blur.push(make_layer(Planned::Inline, 0.5));
    assert!(has_blur_atlas_candidate(&with_blur, false));
}

#[test]
fn quads_bytes_eq_3_matches_three_slices_and_detects_every_mismatch() {
    crate::install_fx_bootstrap();
    // Empty equality.
    assert!(quads_bytes_eq_3(&[], &[], &[], &[]));
    assert!(!quads_bytes_eq_3(&[quad(0.0)], &[], &[], &[]));

    let pre = [quad(1.0), quad(2.0)];
    let h = [quad(10.0), quad(20.0)];
    let v = [quad(100.0), quad(200.0)];
    let mut cached = Vec::with_capacity(6);
    cached.extend_from_slice(&pre);
    cached.extend_from_slice(&h);
    cached.extend_from_slice(&v);

    assert!(quads_bytes_eq_3(&cached, &pre, &h, &v));

    // Length mismatches in any position fail.
    assert!(!quads_bytes_eq_3(&cached[..5], &pre, &h, &v));
    assert!(!quads_bytes_eq_3(&cached, &pre[..1], &h, &v));
    assert!(!quads_bytes_eq_3(&cached, &pre, &h, &v[..1]));

    // Reordered slices fail.
    assert!(!quads_bytes_eq_3(&cached, &h, &pre, &v));
    assert!(!quads_bytes_eq_3(&cached, &pre, &v, &h));

    // Perturbation in any of the three slices fails.
    let mut bad_pre = pre;
    bad_pre[1].taps2[3] += 0.25;
    assert!(!quads_bytes_eq_3(&cached, &bad_pre, &h, &v));

    let mut bad_h = h;
    bad_h[0].src_rect[2] += 0.25;
    assert!(!quads_bytes_eq_3(&cached, &pre, &bad_h, &v));

    let mut bad_v = v;
    bad_v[1].dst_rect[0] += 0.25;
    assert!(!quads_bytes_eq_3(&cached, &pre, &h, &bad_v));

    // Bit-level signed-zero difference is detected, matching raw byte comparison.
    let mut pos_zero = [quad(0.0)];
    let mut neg_zero = [quad(0.0)];
    pos_zero[0].dst_rect[0] = 0.0;
    neg_zero[0].dst_rect[0] = -0.0;
    let cached_pos = [pos_zero[0], h[0], v[0]];
    assert!(quads_bytes_eq_3(&cached_pos, &pos_zero, &h[..1], &v[..1]));
    assert!(!quads_bytes_eq_3(&cached_pos, &neg_zero, &h[..1], &v[..1]));
}

#[test]
fn release_targets_shrinks_blur_atlas_scratch_to_zero_bytes() {
    crate::install_fx_bootstrap();
    let mut state = BlurAtlasState::default();
    assert_eq!(state.scratch.heap_bytes(), 0);

    state.scratch.eligible.push(true); state.scratch.rects.push([0, 0, 32, 32]);
    state.scratch.plan_flags.push(1); state.scratch.depths.push(0);
    state.scratch.depth_offsets.push(0); state.scratch.depth_items.push((0, [0, 0, 32, 32]));
    #[cfg(feature = "media")] state.scratch.media_before.push(0);
    state.scratch.red_inputs.push(PackInput { layer_index: 0, width: 16, height: 16 });
    state.scratch.page_reused.push(false); state.scratch.inner_sigs.push(Some((1, 2)));
    state.scratch.tile_sigs.push(((1, 2), 3, false));
    state.scratch.tile_dirty.push(true);
    state.scratch.red_rect_by_slot.push(Some([0.0, 0.0, 16.0, 16.0]));
    state.scratch.capture_inst_scratch.push(Instance::zeroed());
    state.scratch.nested_quad_scratch.push(Instance::zeroed());
    state.scratch.capture_cmd_scratch.push(CaptureCmd::Plain {
        bind: BatchBind::Image(0),
        scissor: [0, 0, 32, 32],
        range: (0, 1),
        additive: false,
    });
    state.scratch.direct_scratch.push(quad(1.0));
    state.scratch.red_pre.push(quad(2.0));
    state.scratch.red_h.push(quad(3.0));
    state.scratch.red_v.push(quad(4.0));
    state.scratch.comp_scratch.push(Instance::zeroed());
    state.scratch.active_tiles.push(ActiveAtlasTile {
        layer_index: 0,
        rect: [0.0, 0.0, 32.0, 32.0],
        capture_rect: [0, 0, 32, 32],
        atlas_pos: [0, 0],
        size: [32, 32],
        sub_offset: [0, 0],
        sub_size: [32, 32],
        tier: BlurTier::Direct,
        source: BlurCompositeSource::DirectOut,
        composite_quad: Instance::zeroed(),
    });
    state.prev_pool_clobbered = true;
    state.layer_map.push(Some((0, 0)));

    assert!(state.scratch.heap_bytes() > 0);

    state.release_targets();
    assert_eq!(state.scratch.heap_bytes(), 0);
    assert_eq!(state.active_pages, 0);
    assert!(state.pages.is_empty());
    assert!(state.layer_map.is_empty());
    assert!(!state.prev_pool_clobbered);
}

fn next_u32(seed: &mut u64) -> u32 {
    let mut x = *seed;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *seed = x;
    (x >> 32) as u32
}

fn ref_pack_one_page(
    rem: &[PackInput],
    page_w: u32,
    max_dim: u32,
) -> (Vec<PackedTile>, [u32; 2], Vec<usize>) {
    let mut tiles = Vec::new();
    let mut placed = Vec::new();
    let (mut sx, mut sy, mut sh, mut uw, mut uh) = (0u32, 0u32, 0u32, 0u32, 0u32);
    for (idx, &item) in rem.iter().enumerate() {
        if item.width > page_w || item.height > max_dim {
            continue;
        }
        let (ax, ay, nx, ny, nh) = if sx == 0 {
            if sy.saturating_add(item.height) > max_dim {
                continue;
            }
            (0, sy, item.width.saturating_add(GUTTER), sy, item.height)
        } else if sx.saturating_add(item.width) <= page_w
            && sy.saturating_add(sh.max(item.height)) <= max_dim
        {
            (
                sx,
                sy,
                sx.saturating_add(item.width).saturating_add(GUTTER),
                sy,
                sh.max(item.height),
            )
        } else {
            let new_y = sy.saturating_add(sh).saturating_add(GUTTER);
            if new_y.saturating_add(item.height) > max_dim {
                continue;
            }
            (0, new_y, item.width.saturating_add(GUTTER), new_y, item.height)
        };
        uw = uw.max(ax.saturating_add(item.width));
        uh = uh.max(ay.saturating_add(item.height));
        (sx, sy, sh) = (nx, ny, nh);
        tiles.push(PackedTile {
            layer_index: item.layer_index,
            atlas_pos: [ax, ay],
            size: [item.width, item.height],
            capture_rect: [0, 0, item.width as i32, item.height as i32],
            sub_offset: [0, 0],
            sub_size: [item.width, item.height],
        });
        placed.push(idx);
    }
    let size = if tiles.is_empty() {
        [0, 0]
    } else {
        [bucket_dim(uw, max_dim), bucket_dim(uh, max_dim)]
    };
    (tiles, size, placed)
}

fn ref_best_page(rem: &[PackInput], max_dim: u32) -> (Vec<PackedTile>, [u32; 2], Vec<usize>) {
    if rem.len() == 1 {
        let item = rem[0];
        if item.width > max_dim || item.height > max_dim {
            return Default::default();
        }
        return (
            vec![PackedTile {
                layer_index: item.layer_index,
                atlas_pos: [0, 0],
                size: [item.width, item.height],
                capture_rect: [0, 0, item.width as i32, item.height as i32],
                sub_offset: [0, 0],
                sub_size: [item.width, item.height],
            }],
            [bucket_dim(item.width, max_dim), bucket_dim(item.height, max_dim)],
            vec![0],
        );
    }
    let mut max_w = 1u32;
    let mut total_area = 0u64;
    for &item in rem {
        max_w = max_w.max(item.width);
        total_area = total_area.saturating_add(padded_tile_area([item.width, item.height]));
    }
    let sqrt_w = (total_area as f64).sqrt().ceil().clamp(1.0, max_dim as f64) as u32;
    let step_w = max_w.saturating_add(GUTTER).max(1);
    let base_cols = (sqrt_w / step_w).max(1);
    let mut candidates = Vec::new();
    let mut push_cand = |w: u32| {
        let clamped = bucket_dim(w.max(max_w), max_dim);
        if !candidates.contains(&clamped) && candidates.len() < 12 {
            candidates.push(clamped);
        }
    };
    push_cand(sqrt_w);
    for delta in -3i32..=4i32 {
        let cols = (base_cols as i32 + delta).max(1) as u32;
        push_cand(cols.saturating_mul(step_w).saturating_sub(GUTTER).min(max_dim));
    }
    push_cand(max_dim);
    let mut best: Option<(Vec<PackedTile>, [u32; 2], Vec<usize>)> = None;
    for cw in candidates {
        let (tiles, size, placed) = ref_pack_one_page(rem, cw, max_dim);
        if tiles.is_empty() {
            continue;
        }
        let better = match &best {
            None => true,
            Some((bt, bs, _)) => {
                tiles.len() > bt.len()
                    || (tiles.len() == bt.len() && area_u64(size) < area_u64(*bs))
            }
        };
        if better {
            best = Some((tiles, size, placed));
        }
    }
    best.unwrap_or_default()
}

fn ref_pack_depth_pages(items: &[PackInput], depth: u16, max_dim: u32) -> Vec<PackedPage> {
    if items.is_empty() || max_dim == 0 {
        return Vec::new();
    }
    let mut rem: Vec<PackInput> = items
        .iter()
        .copied()
        .filter(|i| i.width > 0 && i.height > 0 && i.width <= max_dim && i.height <= max_dim)
        .collect();
    rem.sort_unstable_by(|a, b| {
        b.height
            .cmp(&a.height)
            .then_with(|| b.width.cmp(&a.width))
            .then_with(|| a.layer_index.cmp(&b.layer_index))
    });
    let mut pages = Vec::new();
    while !rem.is_empty() {
        let (mut tiles, size, placed) = ref_best_page(&rem, max_dim);
        if tiles.is_empty() {
            break;
        }
        let reserved_padded_area = tiles
            .iter()
            .fold(0u64, |acc, t| acc.saturating_add(padded_tile_area(t.size)));
        tiles.sort_unstable_by_key(|t| t.layer_index);
        pages.push(PackedPage {
            depth,
            size,
            reserved_padded_area,
            tiles,
            ..Default::default()
        });
        if placed.len() == rem.len() {
            break;
        }
        let mut keep = Vec::new();
        let mut cursor = 0usize;
        for (i, item) in rem.into_iter().enumerate() {
            if cursor < placed.len() && placed[cursor] == i {
                cursor += 1;
            } else {
                keep.push(item);
            }
        }
        rem = keep;
    }
    pages
}

fn ref_pack_reduced_layout(
    items: &[PackInput],
    max_dim: u32,
) -> Option<(Vec<(usize, [u32; 2], [u32; 2])>, [u32; 2])> {
    if items.is_empty() || max_dim == 0 {
        return None;
    }
    let mut sorted = items.to_vec();
    sorted.sort_unstable_by(|a, b| {
        b.height
            .cmp(&a.height)
            .then_with(|| b.width.cmp(&a.width))
            .then_with(|| a.layer_index.cmp(&b.layer_index))
    });
    let (mut tiles, size, placed) = ref_best_page(&sorted, max_dim);
    if placed.len() != sorted.len() || tiles.is_empty() {
        return None;
    }
    tiles.sort_unstable_by_key(|t| t.layer_index);
    Some((tiles.into_iter().map(|t| (t.layer_index, t.atlas_pos, t.size)).collect(), size))
}

#[test]
fn shelf_packer_zero_candidate_alloc_bit_identical_across_mixed_and_overflow_inputs() {
    crate::install_fx_bootstrap();
    let edge_cases = [
        (vec![], 0u16, 1024u32),
        (vec![PackInput { layer_index: 0, width: 64, height: 64 }], 0, 0),
        (vec![PackInput { layer_index: 3, width: 0, height: 16 }], 0, 128),
        (vec![PackInput { layer_index: 4, width: 20, height: 12 }], 1, 32),
        (vec![PackInput { layer_index: 5, width: 129, height: 64 }], 0, 128),
        (vec![PackInput { layer_index: 6, width: 128, height: 128 }], 2, 128),
        (
            vec![
                PackInput { layer_index: 9, width: 64, height: 64 },
                PackInput { layer_index: 2, width: 256, height: 16 },
                PackInput { layer_index: 4, width: 16, height: 64 },
            ],
            0,
            128,
        ),
        (
            (0..30).map(|i| PackInput { layer_index: i * 3 + 1, width: 500, height: 500 }).collect(),
            0,
            1024,
        ),
        (
            (0..100).map(|i| PackInput { layer_index: i, width: 478, height: 324 }).collect(),
            0,
            8192,
        ),
    ];

    let mut scratch = BlurAtlasScratch::default();
    let mut red_out = Vec::new();
    for (items, depth, max_dim) in &edge_cases {
        assert_eq!(pack_depth_pages(items, *depth, *max_dim), ref_pack_depth_pages(items, *depth, *max_dim));
        let expected_red = ref_pack_reduced_layout(items, *max_dim);
        assert_eq!(pack_reduced_layout(items, *max_dim), expected_red);
        let got_size = pack_reduced_layout_into(
            items,
            *max_dim,
            &mut scratch.pack_sort,
            &mut scratch.pack_keep,
            &mut scratch.pack_tiles,
            &mut red_out,
        );
        assert_eq!(got_size.map(|sz| (red_out.clone(), sz)), expected_red);
    }

    // Randomized deterministic mixed and overflow workloads across widths and aspect ratios.
    let mut seed = 0x9E37_79B9_7F4A_7C15u64;
    let mut largest_items = Vec::new();
    for &max_dim in &[64u32, 256, 512, 1024, 2048, 8192] {
        for &n in &[2usize, 3, 7, 15, 32, 64, 128, 256] {
            let mut items = Vec::with_capacity(n);
            for i in 0..n {
                let r = next_u32(&mut seed);
                let (w, h) = match r % 7 {
                    0 => (0, 32),
                    1 => (max_dim + 1 + (r % 16), 24),
                    2 => (1 + (r % max_dim), 1 + ((r >> 11) % 32)),
                    3 => (1 + (r % 32), 1 + ((r >> 11) % max_dim)),
                    4 => (63 + (r % 3), 63 + ((r >> 3) % 3)),
                    _ => (1 + (r % (max_dim / 2).max(1)), 1 + ((r >> 10) % (max_dim / 2).max(1))),
                };
                items.push(PackInput { layer_index: i ^ 0xA5, width: w, height: h });
            }
            let expected = ref_pack_depth_pages(&items, 1, max_dim);
            let mut pages = scratch.take_plan_vec();
            pack_depth_pages_into(&items, 1, max_dim, &mut scratch.pack_sort, &mut scratch.pack_keep, &mut scratch.plan_pages_pool, &mut pages);
            assert_eq!(pages, expected, "depth pack mismatch for n={n} max_dim={max_dim}");
            scratch.recycle_plan(BlurAtlasPlan { pages });
            if n <= 32 {
                let valid: Vec<PackInput> = items.iter().copied().filter(|i| i.width > 0 && i.height > 0).collect();
                let sz = pack_reduced_layout_into(&valid, max_dim, &mut scratch.pack_sort, &mut scratch.pack_keep, &mut scratch.pack_tiles, &mut red_out);
                assert_eq!(sz.map(|s| (red_out.clone(), s)), ref_pack_reduced_layout(&valid, max_dim));
            }
            if max_dim == 1024 && n == 256 {
                largest_items = items;
            }
        }
    }

    // Saturating GUTTER arithmetic at u32::MAX must never wrap and measure must match emit.
    let sat_items = [
        PackInput { layer_index: 1, width: u32::MAX, height: 10 },
        PackInput { layer_index: 2, width: u32::MAX - 1, height: u32::MAX },
        PackInput { layer_index: 3, width: 4, height: u32::MAX - 1 },
    ];
    let mut emit_tiles = Vec::new();
    let mut emit_keep = Vec::new();
    for &(pw, md) in &[(u32::MAX, u32::MAX), (u32::MAX - 1, u32::MAX), (u32::MAX, 16)] {
        let (m_placed, m_size) = measure_one_page(&sat_items, pw, md);
        let e_size = emit_one_page_into(&sat_items, pw, md, &mut emit_tiles, &mut emit_keep);
        assert_eq!((m_placed, m_size), (emit_tiles.len(), e_size));
        assert_eq!(emit_tiles.len() + emit_keep.len(), sat_items.len());
    }

    // Warm steady-state scratch packing must incur zero capacity growth across repeated calls.
    let mut warm_scratch = BlurAtlasScratch::default();
    let warm_red: Vec<PackInput> = (0..64)
        .map(|i| PackInput { layer_index: i, width: 48 + (i as u32 % 19), height: 40 + (i as u32 % 13) })
        .collect();
    let mut warm_red_out = Vec::new();
    let run_warm = |s: &mut BlurAtlasScratch, out: &mut Vec<(usize, [u32; 2], [u32; 2])>, red: bool| {
        let mut pages = s.take_plan_vec();
        pack_depth_pages_into(&largest_items, 0, 2048, &mut s.pack_sort, &mut s.pack_keep, &mut s.plan_pages_pool, &mut pages);
        assert!(pages.len() <= MAX_POOLED_PLAN_PAGES);
        s.recycle_plan(BlurAtlasPlan { pages });
        if red {
            assert!(pack_reduced_layout_into(&warm_red, 2048, &mut s.pack_sort, &mut s.pack_keep, &mut s.pack_tiles, out).is_some());
        }
    };
    run_warm(&mut warm_scratch, &mut warm_red_out, false);
    for _ in 0..4 { run_warm(&mut warm_scratch, &mut warm_red_out, true); }
    let (baseline, plan_ptr) = (warm_scratch.heap_bytes(), warm_scratch.recycled_plan_vec.as_ptr());
    let (red_ptr, red_cap) = (warm_red_out.as_ptr(), warm_red_out.capacity());
    for _ in 0..32 {
        run_warm(&mut warm_scratch, &mut warm_red_out, true);
        assert_eq!((warm_scratch.heap_bytes(), warm_scratch.recycled_plan_vec.as_ptr()), (baseline, plan_ptr));
        assert_eq!((warm_red_out.as_ptr(), warm_red_out.capacity()), (red_ptr, red_cap));
    }
}

#[test]
fn cohort_256_reuse_and_scratch_accounting_zero_growth_and_clean_release() {
    crate::install_fx_bootstrap();
    const N: usize = 256;
    let cohort: Vec<BlurCohortSlot> = (0..N)
        .map(|i| BlurCohortSlot {
            node_id: ((i * 73 + 19) % N + 1000) as u64,
            rect: [(i as i32) * 200, 0, 120, 60],
            needs_direct_scratch: i % 3 == 0,
        })
        .collect();
    let active_sorted: Vec<(usize, [i32; 4])> = (0..128)
        .map(|i| (i * 2, [(i as i32) * 200 + 4, 2, 112, 56]))
        .collect();
    let mut active_unsorted = active_sorted.clone();
    active_unsorted.reverse();

    // Unsorted `active` must produce the exact same sorted plan via the `active_meta` sort guard.
    let mut scratch = BlurAtlasScratch::default();
    let mut pages_sorted = scratch.take_plan_vec();
    pack_depth0_with_cohort_into(&active_sorted, &cohort, 1024, 8192, |_| [0; 4], &mut scratch, &mut pages_sorted);
    let mut pages_unsorted = Vec::new();
    let mut scratch_u = BlurAtlasScratch::default();
    pack_depth0_with_cohort_into(&active_unsorted, &cohort, 1024, 8192, |_| [0; 4], &mut scratch_u, &mut pages_unsorted);
    assert_eq!(pages_sorted, pages_unsorted);
    assert_eq!(pages_sorted.iter().map(|p| p.cohort_slots.len()).sum::<usize>(), N);
    assert_eq!(pages_sorted.iter().map(|p| p.tiles.len()).sum::<usize>(), 128);

    // Snapshot physical page layouts, recycle Frame 1, and warm-up 256-slot cohort reuse.
    let layouts: Vec<([u32; 2], Vec<CohortSlotPlacement>)> = pages_sorted
        .iter()
        .map(|p| (p.size, p.cohort_slots.clone()))
        .collect();
    scratch.recycle_plan(BlurAtlasPlan { pages: pages_sorted });
    assert_eq!(scratch.plan_pages_pool.len(), layouts.len());
    assert!(scratch.recycled_plan_vec.is_empty());

    let all_active: Vec<(usize, [i32; 4])> = (0..N)
        .map(|i| (i, [(i as i32) * 200 + 6, 4, 108, 52]))
        .collect();
    let mut updated_cohort = cohort.clone();
    for (i, cs) in updated_cohort.iter_mut().enumerate() {
        if i % 5 == 0 {
            cs.needs_direct_scratch = !cs.needs_direct_scratch;
        }
    }
    let view_at = |pi: usize| Depth0PageView {
        active_size: layouts[pi].0,
        tex_size: layouts[pi].0,
        cohort_layout: &layouts[pi].1,
        occupied_tiles: &[],
    };
    for _ in 0..2 {
        let mut pages = scratch.take_plan_vec();
        let ok = try_reuse_depth0_cohort(layouts.len(), view_at, &all_active, &updated_cohort, 8192, &mut scratch, &mut pages);
        assert!(ok);
        assert_eq!(pages.iter().map(|p| p.tiles.len()).sum::<usize>(), N);
        for p in &pages {
            for slot in &p.cohort_slots {
                let want = updated_cohort.iter().find(|cs| cs.node_id == slot.node_id).unwrap().needs_direct_scratch;
                assert_eq!(slot.needs_direct_scratch, want);
            }
        }
        scratch.recycle_plan(BlurAtlasPlan { pages });
    }

    // Steady-state 256-slot reuse must keep heap_bytes and pooled buffer pointers strictly flat.
    assert_eq!(layouts.len(), 1);
    let baseline = scratch.heap_bytes();
    assert!(baseline > 0);
    let plan_ptr = scratch.recycled_plan_vec.as_ptr();
    let cohort_idx_ptr = scratch.cohort_by_node.as_ptr();
    let placed_idx_ptr = scratch.placed_by_node.as_ptr();
    let slot_max_end_ptr = scratch.slot_max_end.as_ptr();
    let first_tile_ptr = scratch.plan_pages_pool[0].tiles.as_ptr();
    for _ in 0..64 {
        let mut pages = scratch.take_plan_vec();
        assert!(try_reuse_depth0_cohort(layouts.len(), view_at, &all_active, &updated_cohort, 8192, &mut scratch, &mut pages));
        scratch.recycle_plan(BlurAtlasPlan { pages });
        assert_eq!(scratch.heap_bytes(), baseline);
        assert_eq!(scratch.recycled_plan_vec.as_ptr(), plan_ptr);
        assert_eq!(scratch.cohort_by_node.as_ptr(), cohort_idx_ptr);
        assert_eq!(scratch.placed_by_node.as_ptr(), placed_idx_ptr);
        assert_eq!(scratch.slot_max_end.as_ptr(), slot_max_end_ptr);
        assert_eq!(scratch.plan_pages_pool[0].tiles.as_ptr(), first_tile_ptr);
    }

    // Fail-closed reuse checks: missing node, outgrown rect, unmatched active, oversized tex, >1.25x slack.
    let mut missing_node = updated_cohort.clone();
    missing_node[123].node_id = 999_999;
    let mut grown_rect = updated_cohort.clone();
    grown_rect[77].rect[2] += 1;
    let mut bad_active = all_active.clone();
    bad_active[42].1 = [999_999, 0, 10, 10];
    let shrunk_cohort = updated_cohort[..N / 2].to_vec();
    for (act, coh, max_d) in [
        (&all_active[..], &missing_node[..], 8192u32),
        (&all_active[..], &grown_rect[..], 8192u32),
        (&bad_active[..], &updated_cohort[..], 8192u32),
        (&all_active[..], &updated_cohort[..], 64u32),
        (&all_active[..N / 2], &shrunk_cohort[..], 8192u32),
    ] {
        let mut pages = scratch.take_plan_vec();
        let ok = try_reuse_depth0_cohort(layouts.len(), view_at, act, coh, max_d, &mut scratch, &mut pages);
        assert!(!ok);
        assert!(pages.is_empty());
        assert_eq!(scratch.plan_pages_pool.len(), layouts.len());
        scratch.recycle_plan(BlurAtlasPlan { pages });
    }

    // Duplicate `node_id` parity: matches each entry against first fitting slot and takes first `ci` flag.
    let dup_layout = [
        CohortSlotPlacement { node_id: 7, rect: [0, 0, 40, 40], atlas_pos: [0, 0], size: [40, 40], needs_direct_scratch: false },
        CohortSlotPlacement { node_id: 7, rect: [100, 0, 60, 60], atlas_pos: [41, 0], size: [60, 60], needs_direct_scratch: false },
    ];
    let dup_cohort = [
        BlurCohortSlot { node_id: 7, rect: [100, 0, 50, 50], needs_direct_scratch: true },
        BlurCohortSlot { node_id: 7, rect: [0, 0, 30, 30], needs_direct_scratch: false },
    ];
    let dup_view = |_pi: usize| Depth0PageView { active_size: [128, 64], tex_size: [128, 64], cohort_layout: &dup_layout, occupied_tiles: &[] };
    let mut dup_pages = scratch.take_plan_vec();
    assert!(try_reuse_depth0_cohort(1, dup_view, &[], &dup_cohort, 8192, &mut scratch, &mut dup_pages));
    assert!(dup_pages[0].cohort_slots.iter().all(|s| s.needs_direct_scratch));
    scratch.recycle_plan(BlurAtlasPlan { pages: dup_pages });

    // Pool cap retains at most MAX_POOLED_PLAN_PAGES (16) cleared shells with retained inner capacity.
    let mut cap_scratch = BlurAtlasScratch::default();
    let burst: Vec<PackedPage> = (0..24).map(|i| PackedPage {
        depth: 1, size: [64, 64], reserved_padded_area: 4225,
        tiles: vec![PackedTile { layer_index: i, atlas_pos: [0, 0], size: [64, 64], capture_rect: [0, 0, 64, 64], sub_offset: [0, 0], sub_size: [64, 64] }],
        cohort_slots: vec![dup_layout[0]], reduced_tiles: vec![(0, [0, 0], [32, 32])], ..Default::default()
    }).collect();
    cap_scratch.recycle_plan(BlurAtlasPlan { pages: burst });
    assert_eq!(cap_scratch.plan_pages_pool.len(), MAX_POOLED_PLAN_PAGES);
    assert!(cap_scratch.plan_pages_pool.iter().all(|p| p.tiles.is_empty() && p.cohort_slots.is_empty()
        && p.reduced_tiles.is_empty() && p.tiles.capacity() > 0 && p.cohort_slots.capacity() > 0
        && p.reduced_tiles.capacity() > 0));

    // Exact `heap_bytes()` accounting for every new scratch buffer + inner `PackedPage` capacities,
    // plus clean zeroing on `release_targets()` and `Layers::cpu_heap_bytes()`.
    let mut layers = Layers::default();
    let s = &mut layers.blur_atlas.scratch;
    assert_eq!(s.heap_bytes(), 0);
    s.pack_inputs.reserve_exact(3); s.pack_sort.reserve_exact(5);
    s.pack_keep.reserve_exact(7); s.pack_tiles.reserve_exact(2);
    s.depth0_page_indices.reserve_exact(4); s.flat_matched.reserve_exact(11);
    s.per_page_reserved.reserve_exact(8); s.per_page_live.reserve_exact(9);
    s.cohort_by_node.reserve_exact(10); s.placed_by_node.reserve_exact(6);
    s.slot_max_end.reserve_exact(19); s.active_meta.reserve_exact(12);
    let make_page = |a, b, c| {
        let mut p = PackedPage::default();
        p.tiles.reserve_exact(a);
        p.cohort_slots.reserve_exact(b);
        p.reduced_tiles.reserve_exact(c);
        p
    };
    s.plan_pages_pool.push(make_page(13, 14, 15));
    s.recycled_plan_vec.push(make_page(16, 17, 18));
    s.split_reduced_out.push(make_page(23, 24, 25));

    let page_inner = |p: &PackedPage| {
        p.tiles.capacity() * size_of::<PackedTile>()
            + p.cohort_slots.capacity() * size_of::<CohortSlotPlacement>()
            + p.reduced_tiles.capacity() * size_of::<(usize, [u32; 2], [u32; 2])>()
    };
    let expected_bytes = s.pack_inputs.capacity() * size_of::<PackInput>()
        + s.pack_sort.capacity() * size_of::<PackInput>()
        + s.pack_keep.capacity() * size_of::<PackInput>()
        + s.pack_tiles.capacity() * size_of::<PackedTile>()
        + s.depth0_page_indices.capacity() * size_of::<usize>()
        + s.flat_matched.capacity() * size_of::<bool>()
        + s.per_page_reserved.capacity() * size_of::<u64>()
        + s.per_page_live.capacity() * size_of::<usize>()
        + s.cohort_by_node.capacity() * size_of::<(u64, usize)>()
        + s.placed_by_node.capacity() * size_of::<(u64, u32, u32)>()
        + s.slot_max_end.capacity() * size_of::<i32>()
        + s.active_meta.capacity() * size_of::<(usize, [i32; 4], [i32; 4], Option<(u64, bool)>)>()
        + s.plan_pages_pool.capacity() * size_of::<PackedPage>()
        + s.recycled_plan_vec.capacity() * size_of::<PackedPage>()
        + s.split_reduced_out.capacity() * size_of::<PackedPage>()
        + page_inner(&s.plan_pages_pool[0])
        + page_inner(&s.recycled_plan_vec[0])
        + page_inner(&s.split_reduced_out[0]);
    assert_eq!(s.heap_bytes(), expected_bytes);
    assert_eq!(layers.cpu_heap_bytes(), expected_bytes);

    layers.blur_atlas.release_targets();
    let s = &layers.blur_atlas.scratch;
    assert_eq!((s.heap_bytes(), s.plan_pages_pool.capacity(), s.recycled_plan_vec.capacity()), (0, 0, 0));
    assert_eq!((s.split_reduced_out.capacity(), s.placed_by_node.capacity(), s.slot_max_end.capacity()), (0, 0, 0));
    assert_eq!(layers.cpu_heap_bytes(), 0);
}

fn placed_slot(node_id: u64, rect: [i32; 4], atlas_pos: [u32; 2]) -> CohortSlotPlacement {
    CohortSlotPlacement { node_id, rect, atlas_pos, size: [rect[2] as u32, rect[3] as u32], needs_direct_scratch: false }
}

fn cohort_slot(node_id: u64, rect: [i32; 4], needs_direct_scratch: bool) -> BlurCohortSlot {
    BlurCohortSlot { node_id, rect, needs_direct_scratch }
}

fn page_view<'a>(sz: [u32; 2], cohort_layout: &'a [CohortSlotPlacement], occupied_tiles: &'a [CapturedTileRecord]) -> Depth0PageView<'a> {
    Depth0PageView { active_size: sz, tex_size: sz, cohort_layout, occupied_tiles }
}

#[cfg(not(target_arch = "wasm32"))]
fn test_device() -> Option<rune_gpu::Device> {
    let (opts, desc) = (rune_gpu::RequestAdapterOptions::default(), rune_gpu::DeviceDescriptor::default());
    let inst = rune_gpu::Instance::new(rune_gpu::InstanceDescriptor::new_without_display_handle());
    if let Ok(a) = rune_core::task::block_on(inst.request_adapter(&opts))
        && let Ok((d, _)) = rune_core::task::block_on(a.request_device(&desc)) { return Some(d); }
    #[cfg(feature = "test-gpu-noop")] {
        let mut id = rune_gpu::InstanceDescriptor::new_without_display_handle();
        (id.backends, id.backend_options.noop.enable) = (rune_gpu::Backends::NOOP, true);
        let a = rune_core::task::block_on(rune_gpu::Instance::new(id).request_adapter(&opts)).ok()?;
        rune_core::task::block_on(a.request_device(&desc)).ok().map(|(d, _)| d)
    }
    #[cfg(not(feature = "test-gpu-noop"))] { None }
}

#[test]
fn cohort_reuse_matches_brute_force_and_caps_duplicate_node_ids() {
    crate::install_fx_bootstrap();
    let contains = |o: [i32; 4], i: [i32; 4]| {
        i[0] >= o[0] && i[1] >= o[1]
            && i[0].saturating_add(i[2]) <= o[0].saturating_add(o[2])
            && i[1].saturating_add(i[3]) <= o[1].saturating_add(o[3])
    };
    let mut seed = 0xD1B5_4A32_D192_ED03u64;
    let mut scratch = BlurAtlasScratch::default();
    for trial in 0..80u64 {
        let (m0, m1) = (1 + (next_u32(&mut seed) % 16) as usize, (next_u32(&mut seed) % 16) as usize);
        let mut layouts = [Vec::with_capacity(m0), Vec::with_capacity(m1)];
        let mut cohort = Vec::with_capacity(m0 + m1);
        for (pi, &cnt) in [m0, m1].iter().enumerate() {
            for si in 0..cnt {
                let r = match next_u32(&mut seed) % 5 {
                    0 => [i32::MAX - 10, 0, 20 + (next_u32(&mut seed) % 40) as i32, 20],
                    1 => [0, 0, 80, 80],
                    _ => [
                        (next_u32(&mut seed) % 100) as i32 - 50, (next_u32(&mut seed) % 100) as i32 - 50,
                        1 + (next_u32(&mut seed) % 70) as i32, 1 + (next_u32(&mut seed) % 70) as i32,
                    ],
                };
                let nid = trial * 1000 + (pi * 100 + si) as u64;
                layouts[pi].push(placed_slot(nid, r, [(si * 4) as u32, pi as u32]));
                cohort.push(cohort_slot(nid, r, false));
            }
        }
        let q_len = 1 + (next_u32(&mut seed) % 20) as usize;
        let active: Vec<(usize, [i32; 4])> = (0..q_len).map(|qi| {
            let r = if next_u32(&mut seed) % 5 == 0 {
                [i32::MAX - 5, 0, 1 + (next_u32(&mut seed) % 80) as i32, 10]
            } else {
                [
                    (next_u32(&mut seed) % 100) as i32 - 50, (next_u32(&mut seed) % 100) as i32 - 50,
                    1 + (next_u32(&mut seed) % 50) as i32, 1 + (next_u32(&mut seed) % 50) as i32,
                ]
            };
            (qi * 3, r)
        }).collect();
        let pc = if m1 > 0 { 2 } else { 1 };
        let (mut used, mut expected, mut bf_ok) = ([vec![false; m0], vec![false; m1]], Vec::new(), true);
        for &(li, r) in &active {
            let mut best: Option<(usize, usize, i64)> = None;
            for pi in 0..pc {
                for (si, s) in layouts[pi].iter().enumerate() {
                    if used[pi][si] || !contains(s.rect, r) { continue; }
                    let span = i64::from(s.rect[2]) + i64::from(s.rect[3]);
                    if best.is_none_or(|(_, _, bs)| span < bs) { best = Some((pi, si, span)); }
                }
            }
            if let Some((pi, si, _)) = best { used[pi][si] = true; expected.push((li, pi, si)); }
            else { bf_ok = false; break; }
        }
        let view_at = |pi: usize| page_view([1024, 1024], &layouts[pi], &[]);
        let mut pages = scratch.take_plan_vec();
        let ok = try_reuse_depth0_cohort(pc, view_at, &active, &cohort, 8192, &mut scratch, &mut pages);
        assert_eq!(ok, bf_ok, "trial {trial}");
        if ok {
            for (li, pi, si) in expected {
                let (want, got) = (layouts[pi][si], pages[pi].tiles.iter().find(|t| t.layer_index == li).unwrap());
                assert_eq!((got.atlas_pos, got.capture_rect), (want.atlas_pos, want.rect));
            }
        } else {
            assert!(pages.is_empty());
        }
        scratch.recycle_plan(BlurAtlasPlan { pages });
    }

    // Equal-`node_id` runs at `MAX_DUPLICATE_NODE_ID_RUN` (16) across 2 pages stay exact & zero-growth.
    let half = MAX_DUPLICATE_NODE_ID_RUN / 2;
    let dup_in: [Vec<CohortSlotPlacement>; 2] = std::array::from_fn(|pi| {
        (0..half).map(|si| placed_slot(7, [((pi * half + si) as i32) * 100, 0, 80, 40], [(si * 81) as u32, 0])).collect()
    });
    let dup_cohort: Vec<BlurCohortSlot> = (0..MAX_DUPLICATE_NODE_ID_RUN).rev()
        .map(|i| cohort_slot(7, [(i as i32) * 100 + 2, 2, 76, 36], i + 1 == MAX_DUPLICATE_NODE_ID_RUN))
        .collect();
    let dup_view = |pi: usize| page_view([1024, 128], &dup_in[pi], &[]);
    for _ in 0..2 {
        let mut pages = scratch.take_plan_vec();
        assert!(try_reuse_depth0_cohort(2, dup_view, &[], &dup_cohort, 8192, &mut scratch, &mut pages));
        assert_eq!((pages.len(), pages[0].reserved_padded_area, pages[1].reserved_padded_area),
            (2, half as u64 * padded_tile_area([80, 40]), half as u64 * padded_tile_area([80, 40])));
        assert!(pages.iter().flat_map(|p| &p.cohort_slots).all(|s| s.needs_direct_scratch));
        scratch.recycle_plan(BlurAtlasPlan { pages });
    }
    let base_bytes = scratch.heap_bytes();
    for _ in 0..8 {
        let mut pages = scratch.take_plan_vec();
        assert!(try_reuse_depth0_cohort(2, dup_view, &[], &dup_cohort, 8192, &mut scratch, &mut pages));
        scratch.recycle_plan(BlurAtlasPlan { pages });
        assert_eq!(scratch.heap_bytes(), base_bytes);
    }

    // 256 same-`node_id` overlapping slots (and `MAX + 1` on either side) fail closed in bounded visits.
    let ov_in: [Vec<CohortSlotPlacement>; 2] = std::array::from_fn(|pi| {
        (0..128usize).map(|si| placed_slot(7, [0, 0, 80 + si as i32, 80], [(si * 81) as u32, pi as u32])).collect()
    });
    let ov_cohort: Vec<BlurCohortSlot> = (0..256).map(|_| cohort_slot(7, [4, 4, 60, 60], false)).collect();
    let ov_active: Vec<(usize, [i32; 4])> = (0..256).map(|i| (i, [4, 4, 60, 60])).collect();
    let (visits, pool_n, mut pages) = (std::cell::Cell::new(0usize), scratch.plan_pages_pool.len(), scratch.take_plan_vec());
    let ov_view = |pi: usize| { visits.set(visits.get() + 1); page_view([2048, 2048], &ov_in[pi], &[]) };
    assert!(!try_reuse_depth0_cohort(2, ov_view, &ov_active, &ov_cohort, 8192, &mut scratch, &mut pages));
    assert!(pages.is_empty() && scratch.plan_pages_pool.len() == pool_n && visits.get() <= 4);
    visits.set(0);
    assert!(!try_reuse_depth0_cohort(2, ov_view, &ov_active[..1], &ov_cohort[..1], 8192, &mut scratch, &mut pages));
    assert!(pages.is_empty() && scratch.plan_pages_pool.len() == pool_n && visits.get() <= 4);
    assert!(!try_reuse_depth0_cohort(1, |_| page_view([2048, 2048], &ov_in[0][..MAX_DUPLICATE_NODE_ID_RUN + 1], &[]), &[], &ov_cohort[..1], 8192, &mut scratch, &mut pages));
    assert!(!try_reuse_depth0_cohort(1, |_| page_view([2048, 2048], &ov_in[0][..1], &[]), &[], &ov_cohort[..MAX_DUPLICATE_NODE_ID_RUN + 1], 8192, &mut scratch, &mut pages));
    // 256 unique-`node_id` overlapping active slots fail closed; 1 wide backdrop + 255 disjoint still reuse.
    let u_ov: Vec<_> = (1..=256u64).map(|id| placed_slot(id, [0, 0, 80, 80], [0, 0])).collect();
    let u_coh: Vec<_> = (1..=256u64).map(|id| cohort_slot(id, [4, 4, 60, 60], false)).collect();
    assert!(!try_reuse_depth0_cohort(1, |_| page_view([2048, 2048], &u_ov, &[]), &ov_active, &u_coh, 8192, &mut scratch, &mut pages));
    assert!(pages.is_empty() && scratch.plan_pages_pool.len() == pool_n);
    let mix_p: Vec<_> = (0..256usize).map(|i| placed_slot(i as u64 + 1, if i == 0 { [0, 0, 52000, 100] } else { [i as i32 * 200, 0, 120, 60] }, [0, 0])).collect();
    let mix_c: Vec<_> = mix_p.iter().map(|p| cohort_slot(p.node_id, p.rect, false)).collect();
    let mix_a: Vec<_> = (0..256usize).map(|i| (i, if i == 0 { [10, 10, 51000, 80] } else { [i as i32 * 200 + 4, 4, 112, 52] })).collect();
    assert!(try_reuse_depth0_cohort(1, |_| page_view([2048, 2048], &mix_p, &[]), &mix_a, &mix_c, 8192, &mut scratch, &mut pages));
    assert_eq!((pages[0].tiles.len(), pages[0].tiles[0].capture_rect, pages[0].tiles[128].capture_rect), (256, [0, 0, 52000, 100], [25600, 0, 120, 60]));
    scratch.recycle_plan(BlurAtlasPlan { pages });

    // Repack fallback & full `plan_blur_atlas` stay non-quadratic for duplicate runs & dense overlaps.
    let assert_all_packed = |packed: &[PackedPage], n: usize, expect_cohort: usize| {
        let mut ids: Vec<usize> = packed.iter().flat_map(|p| p.tiles.iter().map(|t| {
            assert_eq!((t.capture_rect, t.sub_offset, t.sub_size), ([4, 4, 60, 60], [0, 0], [60, 60]));
            t.layer_index
        })).collect();
        ids.sort_unstable();
        assert_eq!(ids, (0..n).collect::<Vec<_>>());
        assert_eq!(packed.iter().map(|p| p.cohort_slots.len()).sum::<usize>(), expect_cohort);
    };
    let cap = MAX_DUPLICATE_NODE_ID_RUN;
    for (act, coh, exp_cohort, max_scans) in [
        (&ov_active[..], &ov_cohort[..], 0usize, 0usize),
        (&ov_active[..1], &ov_cohort[..cap + 1], 0, 0),
        (&ov_active[..cap], &ov_cohort[..cap], cap, cap * cap),
        (&ov_active[..], &u_coh[..], 0, MAX_ACTIVE_SLOT_SCAN + 1),
    ] {
        let _ = take_slot_tree_scans();
        let mut p = scratch.take_plan_vec();
        pack_depth0_with_cohort_into(act, coh, act.len(), 8192, |_| [4, 4, 60, 60], &mut scratch, &mut p);
        assert!(take_slot_tree_scans() <= max_scans);
        assert_all_packed(&p, act.len(), exp_cohort);
        scratch.recycle_plan(BlurAtlasPlan { pages: p });
    }
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(device) = test_device() {
        use crate::{OFFSCREEN_FORMAT, Renderer, breaker::Feature};
        let is_warp = rune_gpu::present_policy::is_dx12_warp(&device.adapter_info());
        let mut r = Renderer::new(&device, OFFSCREEN_FORMAT);
        r.check_features(&device, |f| matches!(f, Feature::Isolation | Feature::LayerBlur));
        assert!(r.layers_fx().blur.is_some() && r.breakers.blur_atlas.working());
        let fmt = r.layer_format();
        for (layouts, coh, max_scans) in [(&ov_in[..], &ov_cohort[..], 0), (std::slice::from_ref(&u_ov), &u_coh[..], 2 * (MAX_ACTIVE_SLOT_SCAN + 1))] {
            r.layers_fx_mut().blur_atlas.pages.clear();
            for layout in layouts {
                let mut pg = r.make_atlas_page(&device, 0, [64, 64], [64, 64], fmt, layout.len());
                (pg.capture_valid, pg.cohort_layout) = (true, layout.clone());
                r.layers_fx_mut().blur_atlas.pages.push(pg);
            }
            {
                let fx = r.layers_fx_mut();
                fx.blur_atlas.active_pages = layouts.len();
                fx.plan = (0..256u32).map(|i| { let mut l = make_layer(Planned::Inline, 1.0); (l.begin, l.end, l.edges) = (i * 2, i * 2 + 2, [4.0, 4.0, 64.0, 64.0]); l }).collect();
            }
            r.set_presence_blur_cohort(coh);
            let _ = take_slot_tree_scans();
            let plan = r.plan_blur_atlas(true);
            assert!(take_slot_tree_scans() <= max_scans);
            if is_warp {
                assert!(plan.pages.is_empty() && r.layers_fx().plan.iter().all(|l| !l.blur_atlas));
            } else {
                assert_all_packed(&plan.pages, 256, 0);
                assert!(r.layers_fx().plan.iter().all(|l| l.blur_atlas));
            }
        }
    }

    // Multiplicity branches: p_len=1/c_len=2, p_len=2/c_len=1, and p_len=2/c_len=2 (earliest slot wins).
    let one = [placed_slot(7, [0, 0, 40, 40], [0, 0])];
    let one_v = |_: usize| page_view([64, 64], &one, &[]);
    let two_ok = [cohort_slot(7, [0, 0, 20, 20], false), cohort_slot(7, [10, 10, 20, 20], false)];
    let two_bad = [two_ok[0], cohort_slot(7, [0, 0, 41, 40], false)];
    let two_p = [placed_slot(7, [0, 0, 60, 60], [0, 0]), placed_slot(7, [0, 0, 50, 50], [0, 0])];
    let two_v = |_: usize| page_view([64, 64], &two_p, &[]);
    fn run_one<'a>(s: &mut BlurAtlasScratch, v: impl Fn(usize) -> Depth0PageView<'a>, c: &[BlurCohortSlot]) -> Option<u64> {
        let mut pages = s.take_plan_vec();
        let ok = try_reuse_depth0_cohort(1, v, &[], c, 8192, s, &mut pages);
        let res = ok.then(|| pages[0].reserved_padded_area);
        s.recycle_plan(BlurAtlasPlan { pages });
        res
    }
    assert_eq!(run_one(&mut scratch, one_v, &two_ok), Some(2 * padded_tile_area([40, 40])));
    assert_eq!(run_one(&mut scratch, one_v, &two_bad), None);
    assert_eq!(run_one(&mut scratch, two_v, &two_ok[..1]), Some(padded_tile_area([60, 60])));
    assert_eq!(run_one(&mut scratch, two_v, &two_ok), Some(2 * padded_tile_area([60, 60])));
}

#[test]
fn try_reuse_depth0_pages_fails_closed_when_cohort_metadata_missing() {
    crate::install_fx_bootstrap();
    let occ = [CapturedTileRecord { atlas_pos: [0, 0], size: [64, 64], captured_rect: [0, 0, 64, 64], capture_sig: (1, 2), image_mask: 0 }];
    let active = [(0usize, [0i32, 0, 64, 64])];
    let cohort = [cohort_slot(42, [0, 0, 64, 64], false)];
    let placed = [placed_slot(42, [0, 0, 64, 64], [0, 0])];
    let no_meta = |_: usize| page_view([64, 64], &[], &occ);
    let mixed = |pi: usize| page_view([64, 64], if pi == 0 { &placed } else { &[] }, &occ);
    let mut scratch = BlurAtlasScratch::default();
    let mut pages = scratch.take_plan_vec();
    assert!(try_reuse_depth0_pages_into(1, no_meta, &active, &[], 8192, &mut scratch, &mut pages));
    assert_eq!(pages.len(), 1);
    scratch.recycle_plan(BlurAtlasPlan { pages });
    let mut pages = scratch.take_plan_vec();
    assert!(!try_reuse_depth0_pages_into(1, no_meta, &active, &cohort, 8192, &mut scratch, &mut pages));
    assert!(!try_reuse_depth0_pages_into(2, mixed, &active, &cohort, 8192, &mut scratch, &mut pages));
    assert!(pages.is_empty());
}

#[test]
fn finalize_packed_range_reuses_split_reduced_out_with_zero_growth() {
    crate::install_fx_bootstrap();
    // Direct + 4 Reduced + Small: fits in one 256x256 page, while the 4 reduced extents need
    // four shelves (> 256 px tall) and force `FinalizeOutcome::Split` into two valid pages.
    let specs = [(72u32, 119u32, 2.0f32), (109, 65, 3.6), (167, 116, 3.6), (182, 69, 3.3), (133, 66, 3.1), (10, 10, 0.5)];
    let inputs: Vec<PackInput> = specs.iter().enumerate()
        .map(|(i, &(width, height, _))| PackInput { layer_index: i, width, height }).collect();
    let mut layers: Vec<Layer> = specs.iter().map(|&(w, h, s)| {
        let mut l = make_layer(Planned::Inline, s);
        l.edges = [0.0, 0.0, w as f32, h as f32];
        l
    }).collect();
    let mut scratch = BlurAtlasScratch::default();
    let run_once = |layers: &mut [Layer], scratch: &mut BlurAtlasScratch| {
        for l in layers.iter_mut() { l.blur_atlas = false; }
        let mut pages = scratch.take_plan_vec();
        pack_depth_pages_into(&inputs, 0, 256, &mut scratch.pack_sort, &mut scratch.pack_keep, &mut scratch.plan_pages_pool, &mut pages);
        assert_eq!(pages.len(), 1);
        finalize_packed_range(layers, &mut pages, 0, 256, scratch);
        assert_eq!(pages.len(), 2);
        assert!(pages[0].direct_extent.is_some() && pages[0].reduced_extent.is_some());
        assert!(pages[1].direct_extent.is_none() && pages[1].reduced_extent.is_some());
        assert!(layers.iter().all(|l| l.blur_atlas) && scratch.split_reduced_out.is_empty());
        scratch.recycle_plan(BlurAtlasPlan { pages });
    };
    for _ in 0..4 { run_once(&mut layers, &mut scratch); }
    let (baseline, split_ptr, split_cap, plan_ptr) = (
        scratch.heap_bytes(), scratch.split_reduced_out.as_ptr(),
        scratch.split_reduced_out.capacity(), scratch.recycled_plan_vec.as_ptr(),
    );
    assert!(split_cap >= 2 && baseline > 0);
    for _ in 0..32 {
        run_once(&mut layers, &mut scratch);
        assert_eq!(scratch.heap_bytes(), baseline);
        assert_eq!((scratch.split_reduced_out.as_ptr(), scratch.split_reduced_out.capacity()), (split_ptr, split_cap));
        assert_eq!(scratch.recycled_plan_vec.as_ptr(), plan_ptr);
    }
    scratch.clear_and_shrink();
    assert_eq!((scratch.heap_bytes(), scratch.split_reduced_out.capacity()), (0, 0));
}
