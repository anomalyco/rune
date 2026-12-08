use bytemuck::Zeroable;

use super::plan::{
    LayerStep, MAX_BATCH_MEMBERS, PreparedInput, batch_pyramid_passes, pack_area_limit, pack_batch,
    plan_batches, tile_level_scissor,
};
use super::{
    MAX_BACKDROP_BLURS, MIPS, SIGMAS, SLOT, SLOTS, STEP, levels, plan_region, pyramid_target_size,
    target_capacity,
};
use crate::render::{
    Gpu, Instance, KIND_BACKDROP_BLUR, KIND_EFFECT, NO_CLIP, OFFSCREEN_FORMAT, Offscreen, Renderer,
    pass,
};

fn rect_inst(rect: [f32; 4], fill: [f32; 4]) -> Instance {
    Instance { rect, fill, clip: NO_CLIP, ..Zeroable::zeroed() }
}

fn blur_inst(rect: [f32; 4], sigma: f32) -> Instance {
    Instance {
        rect,
        fill: [0.0, 0.0, 0.0, 1.0],
        clip: NO_CLIP,
        params: [sigma, KIND_BACKDROP_BLUR, 0.0, 1.0],
        ..Zeroable::zeroed()
    }
}

fn effect_inst(rect: [f32; 4], reads_backdrop: bool) -> Instance {
    Instance {
        rect,
        fill: [0.0, 0.0, 0.0, 1.0],
        clip: NO_CLIP,
        params: [if reads_backdrop { 1.0 } else { 0.0 }, KIND_EFFECT, 0.0, 1.0],
        ..Zeroable::zeroed()
    }
}

fn collect_inputs(instances: &[Instance], viewport: (u32, u32)) -> Vec<PreparedInput> {
    instances
        .iter()
        .enumerate()
        .filter_map(|(i, inst)| {
            if inst.params[1] != KIND_BACKDROP_BLUR { return None; }
            Some(PreparedInput { at: i as u32, target: None, plan: plan_region(inst, viewport)? })
        })
        .collect()
}

fn total_passes(inputs: &[PreparedInput], groups: &[super::plan::BatchGroup]) -> usize {
    groups
        .iter()
        .map(|g| {
            let max_n = g.members.iter().map(|&i| inputs[i].plan.levels).max().unwrap();
            batch_pyramid_passes(max_n)
        })
        .sum()
}

fn unbatched_passes(inputs: &[PreparedInput]) -> usize {
    inputs.iter().map(|i| batch_pyramid_passes(i.plan.levels)).sum()
}

#[test]
fn levels_cover_the_range_continuously() {
    let top = SIGMAS.len() - 1;
    assert_eq!(levels(0.0, top), (1, 0.0));
    assert_eq!(levels(SIGMAS[top] * 4.0, top), (top, 1.0));
    let mut last = 0.0;
    for k in 1..400 {
        let sigma = k as f32 * 0.5;
        let (n, share) = levels(sigma, top);
        let (a, b) = (SIGMAS[n - 1], SIGMAS[n]);
        let got = (a * a + share * (b * b - a * a)).sqrt();
        assert!((got - sigma.clamp(SIGMAS[0], SIGMAS[top])).abs() < 1e-3, "sigma {sigma}: {got}");
        assert!(got >= last);
        last = got;
    }
}

#[test]
fn plan_region_handles_zero_tiny_huge_negative_nan_and_edges() {
    let vp = (1080, 2424);
    // sigma == 0 still yields valid clamped level 1 with share 0 and 2 px reach.
    let zero = plan_region(&blur_inst([100.0, 100.0, 40.0, 20.0], 0.0), vp).unwrap();
    assert_eq!((zero.levels, zero.share), (1, 0.0));
    assert_eq!(zero.region, [98.0, 98.0, 142.0, 122.0]);

    // Negative sigma clamps reach cleanly to non-negative 2 px.
    let neg = plan_region(&blur_inst([100.0, 100.0, 40.0, 20.0], -5.0), vp).unwrap();
    assert_eq!(neg.region, [98.0, 98.0, 142.0, 122.0]);

    // Tiny 1x1 rect at viewport corner clamps to [0, vp].
    let tiny = plan_region(&blur_inst([0.0, 0.0, 1.0, 1.0], 2.0), vp).unwrap();
    assert_eq!(tiny.region[0], 0.0);
    assert_eq!(tiny.region[1], 0.0);
    assert!(tiny.size[0] >= STEP && tiny.size[1] >= STEP);

    // Huge sigma caps at top mip level (MIPS - 1) and clamps region to viewport.
    let huge = plan_region(&blur_inst([400.0, 400.0, 200.0, 200.0], 10_000.0), vp).unwrap();
    assert_eq!((huge.levels, huge.share), (MIPS as usize - 1, 1.0));
    assert_eq!(huge.region[0], 0.0);
    assert_eq!(huge.region[1], 0.0);
    assert_eq!(huge.region[2], 1080.0);

    // Off-viewport and non-finite inputs return None.
    assert!(plan_region(&blur_inst([2000.0, 2000.0, 20.0, 20.0], 4.0), vp).is_none());
    assert!(plan_region(&blur_inst([10.0, 10.0, 20.0, 20.0], f32::NAN), vp).is_none());
    assert!(plan_region(&blur_inst([f32::NAN, 10.0, 20.0, 20.0], 4.0), vp).is_none());
    assert!(plan_region(&blur_inst([10.0, 10.0, 20.0, 20.0], 4.0), (0, 0)).is_none());
}

#[test]
fn target_capacity_handles_large_buffer_limits_without_overflow_or_over_allocation() {
    let stride = SLOTS as u64 * SLOT;
    assert_eq!(target_capacity(MAX_BACKDROP_BLURS, 10, 4 << 30), 16);
    assert_eq!(target_capacity(MAX_BACKDROP_BLURS, 10, u64::MAX), 16);
    assert_eq!(target_capacity(MAX_BACKDROP_BLURS, MAX_BACKDROP_BLURS, u64::MAX), MAX_BACKDROP_BLURS);

    let cap = target_capacity(MAX_BACKDROP_BLURS, usize::MAX, u64::MAX);
    assert_eq!(cap, (u32::MAX as u64 / stride) as usize);
    let max_offset = ((cap - 1) * SLOTS + (SLOTS - 1)) as u64 * SLOT;
    assert!(max_offset <= u32::MAX as u64);
    assert!(cap as u64 * stride <= u32::MAX as u64);

    assert_eq!(target_capacity(MAX_BACKDROP_BLURS, 10, 4096), MAX_BACKDROP_BLURS);
}

#[test]
fn pyramid_target_size_shrinks_past_four_times_area_and_keeps_hysteresis() {
    let cap = [1472, 832];
    assert_eq!(pyramid_target_size(None, [128, 64], cap), [128, 64]);
    assert_eq!(pyramid_target_size(Some([192, 64]), [128, 64], cap), [192, 64]);
    assert_eq!(pyramid_target_size(Some([128, 128]), [128, 64], cap), [128, 128]);
    assert_eq!(pyramid_target_size(Some([128, 128]), [192, 64], cap), [192, 128]);
    assert_eq!(pyramid_target_size(Some([1408, 768]), [64, 64], cap), [64, 64]);
    assert_eq!(pyramid_target_size(Some([1408, 768]), [960, 576], [1024, 640]), [1024, 640]);
    assert_eq!(pyramid_target_size(Some([64, 512]), [256, 64], cap), [256, 64]);
    assert_eq!(pyramid_target_size(None, [0, 0], cap), [STEP, STEP]);
}

#[test]
fn backdrop_retention_releases_after_idle_frames_and_resets_on_use() {
    use pass::{
        BACKDROP_IDLE_FRAMES, BackdropRetention, BackdropRetentionEffect, BackdropRetentionEvent,
    };
    let mut state = BackdropRetention::default();
    assert_eq!(state, BackdropRetention::Active);
    for frame in 1..BACKDROP_IDLE_FRAMES {
        assert_eq!(state.step(BackdropRetentionEvent::Unused), BackdropRetentionEffect::Keep);
        assert_eq!(state, BackdropRetention::IdleCounting { idle_frames: frame });
    }
    assert_eq!(state.step(BackdropRetentionEvent::Used), BackdropRetentionEffect::Keep);
    assert_eq!(state, BackdropRetention::Active);
    for _ in 1..BACKDROP_IDLE_FRAMES {
        assert_eq!(state.step(BackdropRetentionEvent::Unused), BackdropRetentionEffect::Keep);
    }
    assert_eq!(state.step(BackdropRetentionEvent::Unused), BackdropRetentionEffect::Release);
    assert_eq!(state, BackdropRetention::Active);
}

#[test]
fn disjoint_sibling_blurs_collapse_splits_and_pyramid_passes() {
    // 1080x2424 Android phone at 2.625x scale: sigma 10 pt = 26.25 px (levels = 4, 9 passes each).
    let vp = (1080, 2424);
    let sigma = 26.25;
    let (max_dim, max_area) = pack_area_limit(vp.0, vp.1, 4096);

    // 1. Two independent bars (nav bar + tab bar): 2 splits / 18 passes -> 1 split / 9 passes.
    let two_bars = [
        rect_inst([0.0, 0.0, 1080.0, 2424.0], [0.2, 0.2, 0.2, 1.0]),
        blur_inst([0.0, 0.0, 1080.0, 120.0], sigma),
        rect_inst([0.0, 0.0, 1080.0, 120.0], [1.0, 1.0, 1.0, 0.2]),
        blur_inst([0.0, 2260.0, 1080.0, 164.0], sigma),
        rect_inst([0.0, 2260.0, 1080.0, 164.0], [1.0, 1.0, 1.0, 0.2]),
    ];
    let inputs = collect_inputs(&two_bars, vp);
    let groups = plan_batches(&inputs, &two_bars, &[], true, max_dim, max_area, |_| None);
    assert_eq!(groups.len(), 1, "two distant bars share one split");
    assert_eq!(unbatched_passes(&inputs), 18);
    assert_eq!(total_passes(&inputs, &groups), 9);

    // 2. Four mutually disjoint controls: 4 splits / 36 passes -> 1 split / 9 passes.
    let four_disjoint = [
        blur_inst([40.0, 80.0, 160.0, 100.0], sigma),
        rect_inst([40.0, 80.0, 160.0, 100.0], [1.0, 1.0, 1.0, 0.2]),
        blur_inst([880.0, 80.0, 160.0, 100.0], sigma),
        rect_inst([880.0, 80.0, 160.0, 100.0], [1.0, 1.0, 1.0, 0.2]),
        blur_inst([40.0, 2100.0, 160.0, 100.0], sigma),
        rect_inst([40.0, 2100.0, 160.0, 100.0], [1.0, 1.0, 1.0, 0.2]),
        blur_inst([880.0, 2100.0, 160.0, 100.0], sigma),
        rect_inst([880.0, 2100.0, 160.0, 100.0], [1.0, 1.0, 1.0, 0.2]),
    ];
    let inputs = collect_inputs(&four_disjoint, vp);
    let groups = plan_batches(&inputs, &four_disjoint, &[], true, max_dim, max_area, |_| None);
    assert_eq!(groups.len(), 1, "four disjoint controls collapse into one split");
    assert_eq!(unbatched_passes(&inputs), 36);
    assert_eq!(total_passes(&inputs, &groups), 9);

    // 3. Issue #4473 4-control phone layout: 3 adjacent top controls (within reach ~80 px) + tab bar.
    // Top 3 stay separate; tab bar merges into the 3rd control's split (36 -> 27 passes, 4 -> 3 splits).
    let phone_four = [
        blur_inst([42.0, 126.0, 578.0, 116.0], sigma),
        rect_inst([42.0, 126.0, 578.0, 116.0], [1.0, 1.0, 1.0, 0.2]),
        blur_inst([650.0, 126.0, 116.0, 116.0], sigma), // gap 30 px < ~81 px reach
        rect_inst([650.0, 126.0, 116.0, 116.0], [1.0, 1.0, 1.0, 0.2]),
        blur_inst([796.0, 126.0, 116.0, 116.0], sigma), // gap 30 px < ~81 px reach
        rect_inst([796.0, 126.0, 116.0, 116.0], [1.0, 1.0, 1.0, 0.2]),
        blur_inst([42.0, 2205.0, 996.0, 168.0], sigma), // distant bottom tab bar
        rect_inst([42.0, 2205.0, 996.0, 168.0], [1.0, 1.0, 1.0, 0.2]),
    ];
    let inputs = collect_inputs(&phone_four, vp);
    let groups = plan_batches(&inputs, &phone_four, &[], true, max_dim, max_area, |_| None);
    assert_eq!(groups.len(), 3);
    assert_eq!(groups[2].members, vec![2, 3]);
    assert_eq!(unbatched_passes(&inputs), 36);
    assert_eq!(total_passes(&inputs, &groups), 27);

    // 4. Mixed sigmas (levels 2 = 5 passes, levels 4 = 9 passes): 14 -> 9 passes in 1 split.
    let mixed = [
        blur_inst([0.0, 0.0, 300.0, 80.0], 8.0),
        blur_inst([0.0, 2200.0, 300.0, 80.0], 26.25),
    ];
    let inputs = collect_inputs(&mixed, vp);
    let groups = plan_batches(&inputs, &mixed, &[], true, max_dim, max_area, |_| None);
    assert_eq!(groups.len(), 1);
    assert_eq!(unbatched_passes(&inputs), 14);
    assert_eq!(total_passes(&inputs, &groups), 9);
}

#[test]
fn overlapping_read_regions_without_overlapping_writes_still_batch() {
    // sigma = 10 -> reach = 32 px. A writes [0..40], B writes [80..120], B reads [48..152].
    // A's read region [0..72] overlaps B's [48..152], but nothing drawn at/between A and B writes in [48..152].
    let vp = (400, 200);
    let (max_dim, max_area) = pack_area_limit(vp.0, vp.1, 4096);
    let insts = [
        blur_inst([0.0, 20.0, 40.0, 40.0], 10.0),
        rect_inst([0.0, 20.0, 40.0, 40.0], [1.0, 0.0, 0.0, 0.4]),
        blur_inst([80.0, 20.0, 40.0, 40.0], 10.0),
    ];
    let inputs = collect_inputs(&insts, vp);
    let groups = plan_batches(&inputs, &insts, &[], true, max_dim, max_area, |_| None);
    assert_eq!(groups.len(), 1);
}

#[test]
fn overlapping_blurs_and_intervening_draws_never_share_a_snapshot() {
    let vp = (800, 800);
    let (max_dim, max_area) = pack_area_limit(vp.0, vp.1, 4096);

    // 1. Directly overlapping blurs.
    let direct = [
        blur_inst([100.0, 100.0, 100.0, 100.0], 6.0),
        blur_inst([150.0, 150.0, 100.0, 100.0], 6.0),
    ];
    let inputs = collect_inputs(&direct, vp);
    assert_eq!(plan_batches(&inputs, &direct, &[], true, max_dim, max_area, |_| None).len(), 2);

    // 2. Non-overlapping rects, but B's reach (3*10+2 = 32 px) touches A's composite rect.
    let halo = [
        blur_inst([100.0, 100.0, 60.0, 60.0], 10.0),
        blur_inst([185.0, 100.0, 60.0, 60.0], 10.0), // gap 25 px < 32 px reach
    ];
    let inputs = collect_inputs(&halo, vp);
    assert_eq!(plan_batches(&inputs, &halo, &[], true, max_dim, max_area, |_| None).len(), 2);

    // 3. Intervening rect touches B's blur region (outside B's rect, inside reach).
    let intervening = [
        blur_inst([20.0, 20.0, 60.0, 60.0], 8.0),
        rect_inst([480.0, 500.0, 10.0, 60.0], [1.0, 0.0, 0.0, 1.0]), // within 26 px of x = 500
        blur_inst([500.0, 500.0, 60.0, 60.0], 8.0),
    ];
    let inputs = collect_inputs(&intervening, vp);
    assert_eq!(plan_batches(&inputs, &intervening, &[], true, max_dim, max_area, |_| None).len(), 2);

    // 4. Three blurs: rect between r0 and r1 misses r1 (middle) but hits r2 (bottom).
    // r0 and r1 share a batch; r2 must split to see the rect!
    let three = [
        blur_inst([20.0, 20.0, 60.0, 40.0], 4.0),
        rect_inst([20.0, 690.0, 60.0, 10.0], [1.0, 0.0, 0.0, 1.0]),
        blur_inst([20.0, 350.0, 60.0, 40.0], 4.0),
        blur_inst([20.0, 700.0, 60.0, 40.0], 4.0),
    ];
    let inputs = collect_inputs(&three, vp);
    let groups = plan_batches(&inputs, &three, &[], true, max_dim, max_area, |_| None);
    assert_eq!(groups.len(), 2);
    assert_eq!(groups[0].members, vec![0, 1]);
    assert_eq!(groups[1].members, vec![2]);

    // 5. Intervening Kind::Effect slot breaks the batch.
    let with_effect = [
        blur_inst([20.0, 20.0, 60.0, 40.0], 4.0),
        effect_inst([300.0, 300.0, 20.0, 20.0], false),
        blur_inst([20.0, 700.0, 60.0, 40.0], 4.0),
    ];
    let inputs = collect_inputs(&with_effect, vp);
    assert_eq!(plan_batches(&inputs, &with_effect, &[], true, max_dim, max_area, |_| None).len(), 2);

    // 6. Native surface between leader and candidate breaks the batch; before leader or after candidate does not.
    let pair = [
        blur_inst([20.0, 20.0, 60.0, 40.0], 4.0),
        blur_inst([20.0, 700.0, 60.0, 40.0], 4.0),
    ];
    let inputs = collect_inputs(&pair, vp);
    assert_eq!(plan_batches(&inputs, &pair, &[0], true, max_dim, max_area, |_| None).len(), 1);
    assert_eq!(plan_batches(&inputs, &pair, &[1], true, max_dim, max_area, |_| None).len(), 2);
    assert_eq!(plan_batches(&inputs, &pair, &[2], true, max_dim, max_area, |_| None).len(), 1);

    // 7. Non-finite intervening rect conservatively breaks the batch.
    let nan_mid = [
        blur_inst([20.0, 20.0, 60.0, 40.0], 4.0),
        rect_inst([f32::NAN, 0.0, 10.0, 10.0], [1.0; 4]),
        blur_inst([20.0, 700.0, 60.0, 40.0], 4.0),
    ];
    let inputs = collect_inputs(&nan_mid, vp);
    assert_eq!(plan_batches(&inputs, &nan_mid, &[], true, max_dim, max_area, |_| None).len(), 2);

    // 8. GPU springs disable batching entirely (`allow_batching = false`).
    let inputs = collect_inputs(&pair, vp);
    assert_eq!(plan_batches(&inputs, &pair, &[], false, max_dim, max_area, |_| None).len(), 2);
}

#[test]
fn diagonal_fast_reject_fallback_and_isolated_layer_steps() {
    let vp = (800, 800);
    let (max_dim, max_area) = pack_area_limit(vp.0, vp.1, 4096);

    // Two small rects at top-right and bottom-left whose union covers bottom-right,
    // yet neither individual rect touches the bottom-right blur.
    let diag = [
        blur_inst([20.0, 20.0, 60.0, 60.0], 4.0),
        rect_inst([700.0, 20.0, 40.0, 40.0], [1.0; 4]),
        rect_inst([20.0, 700.0, 40.0, 40.0], [1.0; 4]),
        blur_inst([700.0, 700.0, 60.0, 60.0], 4.0),
    ];
    let inputs = collect_inputs(&diag, vp);
    assert_eq!(plan_batches(&inputs, &diag, &[], true, max_dim, max_area, |_| None).len(), 1);

    // Intervening isolated layer with an inner blur & inner effect:
    // - when its composite quad misses the second root blur, root blurs [0, 2] share one batch!
    // - when its composite quad overlaps the second root blur, root blurs split.
    let with_layer = [
        blur_inst([20.0, 20.0, 60.0, 40.0], 4.0),
        Instance::begin_layer([20.0, 20.0, 60.0, 40.0], NO_CLIP, Default::default()),
        effect_inst([20.0, 20.0, 60.0, 40.0], true),
        blur_inst([20.0, 20.0, 40.0, 30.0], 4.0),
        Instance::end_layer(),
        blur_inst([20.0, 700.0, 60.0, 40.0], 4.0),
    ];
    let inputs = vec![
        PreparedInput { at: 0, target: None, plan: plan_region(&with_layer[0], vp).unwrap() },
        PreparedInput { at: 3, target: Some(0), plan: plan_region(&with_layer[3], vp).unwrap() },
        PreparedInput { at: 5, target: None, plan: plan_region(&with_layer[5], vp).unwrap() },
    ];
    let disjoint_layer = plan_batches(&inputs, &with_layer, &[], true, max_dim, max_area, |b| {
        (b == 1).then_some(LayerStep::Composite { end: 4, bounds: [19.0, 19.0, 81.0, 61.0] })
    });
    assert_eq!(disjoint_layer.len(), 2, "root [0, 2] + isolated layer [1]");
    assert_eq!(disjoint_layer[0].members, vec![0, 2]);
    assert_eq!(disjoint_layer[1].members, vec![1]);

    let hitting_layer = plan_batches(&inputs, &with_layer, &[], true, max_dim, max_area, |b| {
        (b == 1).then_some(LayerStep::Composite { end: 4, bounds: [0.0, 690.0, 100.0, 750.0] })
    });
    assert_eq!(hitting_layer.len(), 3, "overlapping composite quad splits root blurs");

    let skipped_layer = plan_batches(&inputs, &with_layer, &[], true, max_dim, max_area, |b| {
        (b == 1).then_some(LayerStep::Skip { end: 4 })
    });
    assert_eq!(skipped_layer[0].members, vec![0, 2], "skipped layer does not block batching");
}

#[test]
fn packed_tiles_and_level_scissors_stay_disjoint_and_guard_bilinear_taps() {
    let vp = (1080, 2424);
    let specs = [
        ([0.0, 0.0, 120.0, 60.0], 0.0),        // top-left edge, sigma 0
        ([960.0, 0.0, 120.0, 60.0], 26.25),    // top-right edge, sigma 26.25 (levels = 4)
        ([0.0, 2364.0, 1.0, 1.0], 1.5),        // tiny 1x1 near bottom-left
        ([900.0, 2260.0, 180.0, 164.0], 80.0), // bottom-right edge, high sigma (levels = 6)
        ([400.0, 1100.0, 128.0, 128.0], 12.0), // interior exact STEP multiple
    ];
    let plans: Vec<_> = specs
        .iter()
        .map(|&(r, s)| plan_region(&blur_inst(r, s), vp).unwrap())
        .collect();
    let packed = pack_batch(&plans, 4096, 4096 * 4096).expect("batch fits");
    // Simulate a larger pooled pyramid from hysteresis slack.
    let pyramid_size = [packed.total_size[0] + STEP, packed.total_size[1] + STEP];

    for (i, (&plan, &tile)) in plans.iter().zip(&packed.tiles).enumerate() {
        assert!(tile.tile_origin[0].is_multiple_of(STEP));
        assert!(tile.tile_origin[1].is_multiple_of(STEP));
        assert!(tile.tile_size[0] >= STEP && tile.tile_size[0].is_multiple_of(STEP));
        assert!(tile.tile_size[1] >= STEP && tile.tile_size[1].is_multiple_of(STEP));
        assert!(tile.tile_origin[0] + tile.tile_size[0] <= packed.total_size[0]);
        assert!(tile.tile_origin[1] + tile.tile_size[1] <= packed.total_size[1]);
        // Origin stays aligned to level `plan.levels` texel grid (no scroll swimming).
        let align = (2u32 << plan.levels) as f32;
        assert_eq!(tile.origin[0].rem_euclid(align), 0.0);
        assert_eq!(tile.origin[1].rem_euclid(align), 0.0);

        for m in 0..=plan.levels {
            let (sx, sy, sw, sh) = tile_level_scissor(
                plan.region, tile.origin, tile.tile_origin, tile.tile_size, pyramid_size, true, m,
            );
            assert!(sw >= 1 && sh >= 1);
            let tx0 = tile.tile_origin[0] >> m;
            let ty0 = tile.tile_origin[1] >> m;
            let tx1 = (tile.tile_origin[0] + tile.tile_size[0]) >> m;
            let ty1 = (tile.tile_origin[1] + tile.tile_size[1]) >> m;
            assert!(sx >= tx0 && sx + sw <= tx1, "tile {i} mip {m} x scissor inside tile");
            assert!(sy >= ty0 && sy + sh <= ty1, "tile {i} mip {m} y scissor inside tile");

            // Check bilinear tap bounds for clamped `u.region` stay strictly inside rendered scissor.
            let k = (2u32 << m) as f32;
            let u_lo_x = (plan.region[0] - tile.origin[0]) / k;
            let u_lo_y = (plan.region[1] - tile.origin[1]) / k;
            let u_hi_x = (plan.region[2] - tile.origin[0]) / k;
            let u_hi_y = (plan.region[3] - tile.origin[1]) / k;
            let min_tx = if tile.tile_origin[0] > 0 {
                assert!(u_lo_x >= 1.0, "interior tile {i} mip {m} left guard: {u_lo_x}");
                (u_lo_x - 0.5).floor() as u32
            } else {
                (u_lo_x - 0.5).floor().max(0.0) as u32
            };
            let min_ty = if tile.tile_origin[1] > 0 {
                assert!(u_lo_y >= 1.0, "interior tile {i} mip {m} top guard: {u_lo_y}");
                (u_lo_y - 0.5).floor() as u32
            } else {
                (u_lo_y - 0.5).floor().max(0.0) as u32
            };
            // Conservatively include right/bottom texel on exact half-integer hit.
            let max_tx = (u_hi_x + 0.5).floor() as u32;
            let max_ty = (u_hi_y + 0.5).floor() as u32;
            assert!(tx0 + min_tx >= sx && tx0 + max_tx < sx + sw, "tile {i} mip {m} x bilinear safe");
            assert!(ty0 + min_ty >= sy && ty0 + max_ty < sy + sh, "tile {i} mip {m} y bilinear safe");
        }

        // Pairwise disjointness at every shared mip level.
        for j in (i + 1)..plans.len() {
            let other = packed.tiles[j];
            let shared = plan.levels.min(plans[j].levels);
            for m in 0..=shared {
                let (ax, ay, aw, ah) = tile_level_scissor(
                    plan.region, tile.origin, tile.tile_origin, tile.tile_size, pyramid_size, true, m,
                );
                let (bx, by, bw, bh) = tile_level_scissor(
                    plans[j].region, other.origin, other.tile_origin, other.tile_size, pyramid_size, true, m,
                );
                assert!(
                    ax + aw <= bx || bx + bw <= ax || ay + ah <= by || by + bh <= ay,
                    "tiles {i} and {j} overlap at mip {m}",
                );
            }
        }
    }
}

#[test]
fn pack_limits_and_max_batch_members_split_gracefully() {
    let vp = (4000, 4000);
    // Tight area cap forces each 64x64+ tile into its own batch instead of failing.
    let pair = [blur_inst([0.0, 0.0, 80.0, 80.0], 8.0), blur_inst([3000.0, 3000.0, 80.0, 80.0], 8.0)];
    let inputs = collect_inputs(&pair, vp);
    let groups = plan_batches(&inputs, &pair, &[], true, STEP, u64::from(STEP) * u64::from(STEP), |_| None);
    assert_eq!(groups.len(), 2);

    // Exceeding MAX_BATCH_MEMBERS splits into consecutive bounded batches.
    let count = MAX_BATCH_MEMBERS + 5;
    let mut many = Vec::with_capacity(count);
    for i in 0..count {
        let col = (i % 8) as f32;
        let row = (i / 8) as f32;
        many.push(blur_inst([col * 400.0, row * 400.0, 20.0, 20.0], 2.0));
    }
    let inputs = collect_inputs(&many, vp);
    let groups = plan_batches(&inputs, &many, &[], true, 4096, 4096 * 4096, |_| None);
    assert_eq!(groups.len(), 2);
    assert_eq!(groups[0].members.len(), MAX_BATCH_MEMBERS);
    assert_eq!(groups[1].members.len(), 5);
}

#[test]
fn clamp_copy_rect_and_union_stay_in_bounds_for_shifted_layers() {
    let a = pass::clamp_copy_rect([0.0, 0.0, 40.0, 30.0], [-10.0, -5.0], [100, 100], [0, 0], [80, 80]).unwrap();
    let b = pass::clamp_copy_rect([50.0, 40.0, 90.0, 90.0], [-10.0, -5.0], [100, 100], [0, 0], [80, 80]).unwrap();
    let u = a.union(b);
    assert_eq!((u.src_x, u.src_y, u.dst_x, u.dst_y, u.w, u.h), (10, 5, 0, 0, 80, 80));
    assert!(u.src_x + u.w <= 100 && u.src_y + u.h <= 100);
    assert!(u.dst_x + u.w <= 80 && u.dst_y + u.h <= 80);
    assert!(pass::clamp_copy_rect([200.0, 200.0, 220.0, 220.0], [0.0, 0.0], [100, 100], [0, 0], [100, 100]).is_none());
}

#[test]
fn gpu_batched_disjoint_blurs_match_isolated_pixels_without_edge_bleed() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let size = (320u32, 240u32);
    let mut text = crate::text::TextSystem::new(&[], ("Inter", "Inter"));
    let render_scene = |insts: &[Instance], text: &mut crate::text::TextSystem| -> (Vec<u8>, usize, usize) {
        let mut renderer = Renderer::new(device, OFFSCREEN_FORMAT);
        let target = Offscreen::new(device, size.0, size.1);
        renderer.prepare(device, queue, &mut text.atlas, insts, size);
        let bb = renderer.backdrop_blur.as_ref().unwrap();
        let stats = (bb.batch_count(), bb.planned_pyramid_passes());
        let mut encoder = device.create_command_encoder(&Default::default());
        renderer.draw(&mut encoder, &target.view, [0.0, 0.0, 0.0, 1.0]);
        target.copy(&mut encoder);
        queue.submit([encoder.finish()]);
        (target.read(device), stats.0, stats.1)
    };

    // Solid black top-left (blur A) beside pure white bottom-right (blur B) at viewport edges:
    // tests zero neighbor bleed across packed tile boundary AND zero edge darkening.
    let bg = [
        rect_inst([0.0, 0.0, 160.0, 120.0], [0.0, 0.0, 0.0, 1.0]),
        rect_inst([160.0, 120.0, 160.0, 120.0], [1.0, 1.0, 1.0, 1.0]),
        // Vertical red/blue stripe seam under an interior blur C in bottom-left.
        rect_inst([0.0, 120.0, 40.0, 120.0], [1.0, 0.0, 0.0, 1.0]),
        rect_inst([40.0, 120.0, 120.0, 120.0], [0.0, 0.0, 1.0, 1.0]),
    ];
    let blur_a = blur_inst([0.0, 0.0, 60.0, 40.0], 8.0);
    let blur_b = blur_inst([240.0, 190.0, 80.0, 50.0], 14.0);
    let blur_c = blur_inst([20.0, 180.0, 40.0, 40.0], 4.0);

    let mut both = bg.to_vec();
    both.extend_from_slice(&[blur_a, blur_b, blur_c]);
    let (batched_px, batches, passes) = render_scene(&both, &mut text);
    assert_eq!(batches, 1, "three disjoint blurs share one batch");
    assert_eq!(passes, 7, "mixed batch (levels 2, 3, 1) runs 7 passes instead of 15 unbatched");

    let px_at = |buf: &[u8], x: u32, y: u32| -> [u8; 4] {
        let i = ((y * size.0 + x) * 4) as usize;
        [buf[i], buf[i + 1], buf[i + 2], buf[i + 3]]
    };
    // Pure white corner blur stays white even when packed beside a black blur tile.
    for (x, y) in [(245, 195), (319, 239), (319, 195), (245, 239)] {
        assert!(px_at(&batched_px, x, y)[..3].iter().all(|&c| c >= 254), "white edge at {x},{y}");
    }
    // Pure black corner blur stays black even when packed beside a white blur tile.
    for (x, y) in [(0, 0), (55, 35)] {
        assert!(px_at(&batched_px, x, y)[..3].iter().all(|&c| c <= 1), "black edge at {x},{y}");
    }
    // Compare interior mixed-sigma seam blur C against rendering C alone.
    let mut only_c = bg.to_vec();
    only_c.push(blur_c);
    let (solo_px, _, _) = render_scene(&only_c, &mut text);
    for y in 182..218 {
        for x in 22..58 {
            let a = px_at(&batched_px, x, y);
            let b = px_at(&solo_px, x, y);
            for ch in 0..4 {
                assert!(
                    (a[ch] as i32 - b[ch] as i32).abs() <= 1,
                    "parity drift at ({x},{y}) ch {ch}: batched={a:?} solo={b:?}",
                );
            }
        }
    }
}

#[test]
fn gpu_overlapping_and_intervening_draws_and_clipped_leader_preserve_correctness() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let size = (256u32, 160u32);
    let mut text = crate::text::TextSystem::new(&[], ("Inter", "Inter"));
    let mut renderer = Renderer::new(device, OFFSCREEN_FORMAT);
    let target = Offscreen::new(device, size.0, size.1);

    // 1. Intervening bright green rect over blur B must appear blurred inside B (not stale black).
    let ordered = [
        rect_inst([0.0, 0.0, 256.0, 160.0], [0.0, 0.0, 0.0, 1.0]),
        blur_inst([0.0, 0.0, 40.0, 40.0], 6.0),
        rect_inst([180.0, 80.0, 60.0, 60.0], [0.0, 1.0, 0.0, 1.0]),
        blur_inst([180.0, 80.0, 60.0, 60.0], 6.0),
    ];
    renderer.prepare(device, queue, &mut text.atlas, &ordered, size);
    assert_eq!(renderer.backdrop_blur.as_ref().unwrap().batch_count(), 2);
    let mut encoder = device.create_command_encoder(&Default::default());
    renderer.draw(&mut encoder, &target.view, [0.0, 0.0, 0.0, 1.0]);
    target.copy(&mut encoder);
    queue.submit([encoder.finish()]);
    let px = target.read(device);
    let mid = ((110 * size.0 + 210) * 4) as usize;
    assert!(px[mid + 1] > 200, "second blur sees intervening green rect: {:?}", &px[mid..mid + 4]);

    // 2. Clipped-empty batch leader still allows its visible batched sibling to blur.
    let mut clipped_leader = blur_inst([0.0, 0.0, 40.0, 40.0], 6.0);
    clipped_leader.clip = [0.0, 0.0, 0.0, 0.0];
    let fallback = [
        rect_inst([0.0, 0.0, 200.0, 160.0], [1.0, 0.0, 0.0, 1.0]),
        rect_inst([200.0, 0.0, 56.0, 160.0], [0.0, 0.0, 1.0, 1.0]),
        clipped_leader,
        blur_inst([180.0, 80.0, 40.0, 40.0], 6.0),
    ];
    renderer.prepare(device, queue, &mut text.atlas, &fallback, size);
    assert_eq!(renderer.backdrop_blur.as_ref().unwrap().batch_count(), 1);
    let mut encoder = device.create_command_encoder(&Default::default());
    renderer.draw(&mut encoder, &target.view, [0.0, 0.0, 0.0, 1.0]);
    target.copy(&mut encoder);
    queue.submit([encoder.finish()]);
    let px = target.read(device);
    let seam = ((100 * size.0 + 200) * 4) as usize;
    assert!(px[seam] > 20 && px[seam + 2] > 20, "sibling blurs across seam even when leader is clipped: {:?}", &px[seam..seam + 4]);

    // 3. Starting draw_target_range_with mid-batch still encodes the remaining member cleanly.
    let split_ranges = [
        rect_inst([0.0, 0.0, 200.0, 160.0], [1.0, 0.0, 0.0, 1.0]),
        rect_inst([200.0, 0.0, 56.0, 160.0], [0.0, 0.0, 1.0, 1.0]),
        blur_inst([0.0, 0.0, 40.0, 40.0], 6.0),
        blur_inst([180.0, 80.0, 40.0, 40.0], 6.0),
    ];
    renderer.prepare(device, queue, &mut text.atlas, &split_ranges, size);
    assert_eq!(renderer.backdrop_blur.as_ref().unwrap().batch_count(), 1);
    let mut encoder = device.create_command_encoder(&Default::default());
    renderer.draw_target_range_with(&mut encoder, &target.view, OFFSCREEN_FORMAT, wgpu::LoadOp::Clear(wgpu::Color::BLACK), 0..3, &mut |_, _| {});
    renderer.draw_target_range_with(&mut encoder, &target.view, OFFSCREEN_FORMAT, wgpu::LoadOp::Load, 3..4, &mut |_, _| {});
    target.copy(&mut encoder);
    queue.submit([encoder.finish()]);
    let px = target.read(device);
    assert!(px[seam] > 20 && px[seam + 2] > 20, "mid-batch range draw still encodes sibling: {:?}", &px[seam..seam + 4]);
}
