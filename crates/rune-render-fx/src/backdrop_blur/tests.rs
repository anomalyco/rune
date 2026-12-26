#[allow(unused_imports)]
use crate::RendererFxAccessExt as _;
use std::cell::Cell;

use bytemuck::Zeroable;
use rune_alloc::SmallVec;

use super::batches::{GAP_INLINE_CAP, indexed_gap_touches_region, summarize_indexed_gap};
use super::{
    BatchGroup, GapSummary, INLINE_BATCH_CAP, LayerStep, MAX_BATCH_MEMBERS, PackedBatch, PackedTile, Plan,
    PreparedInput, STEP, gap_touches_region, pack_batch, padded_tile, plan_batches, plan_region, rects_overlap,
    single_batch_item, summarize_gap,
};
use crate::layers::fx_ext::BackdropBlurDrawFxExt as _;
use crate::{Instance, KIND_BACKDROP_BLUR, KIND_EFFECT, KIND_LAYER, KIND_LAYER_END, NO_CLIP};

fn rect_inst(rect: [f32; 4]) -> Instance {
    Instance { rect, fill: [1.0; 4], clip: NO_CLIP, ..Zeroable::zeroed() }
}

fn empty_inst() -> Instance {
    Instance {
        rect: [0.0; 4],
        fill: [0.0; 4],
        clip: NO_CLIP,
        params: [0.0, KIND_LAYER_END, 0.0, 1.0],
        ..Zeroable::zeroed()
    }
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

fn layer_inst() -> Instance {
    Instance {
        rect: [0.0; 4],
        fill: [0.0; 4],
        clip: NO_CLIP,
        params: [0.0, KIND_LAYER, 0.0, 1.0],
        ..Zeroable::zeroed()
    }
}

fn effect_inst(rect: [f32; 4]) -> Instance {
    Instance {
        rect,
        fill: [0.0; 4],
        clip: NO_CLIP,
        params: [1.0, KIND_EFFECT, 0.0, 1.0],
        ..Zeroable::zeroed()
    }
}

fn ref_is_better(cand: &PackedBatch, best: &PackedBatch, frame_need: [u32; 2]) -> bool {
    let metrics = |b: &PackedBatch| {
        let [w, h] = b.total_size;
        let cw = w.max(frame_need[0]);
        let ch = h.max(frame_need[1]);
        let combined = u64::from(cw).saturating_mul(u64::from(ch));
        let area = u64::from(w).saturating_mul(u64::from(h));
        let compact = cw <= ch.saturating_mul(4) && ch <= cw.saturating_mul(4);
        (combined, area, w.max(h), compact)
    };
    let (cc, ca, cm, c_ok) = metrics(cand);
    let (bc, ba, bm, b_ok) = metrics(best);
    if c_ok != b_ok {
        if c_ok && cc.saturating_mul(4) <= bc.saturating_mul(5) {
            return true;
        }
        if b_ok && bc.saturating_mul(4) <= cc.saturating_mul(5) {
            return false;
        }
    }
    (cc, ca, cm) < (bc, ba, bm)
}

fn ref_pack_batch(plans: &[Plan], frame_need: [u32; 2], max_dim: u32, max_area: u64) -> Option<PackedBatch> {
    if plans.is_empty() {
        return None;
    }
    if plans.len() == 1 {
        let p = plans[0];
        return Some(PackedBatch {
            tiles: single_batch_item(PackedTile { origin: p.origin, tile_origin: [0, 0], tile_size: p.size }),
            total_size: p.size,
        });
    }
    let aligned_max = (max_dim / STEP) * STEP;
    if aligned_max < STEP {
        return None;
    }
    let (mut max_w, mut sum_w, mut sum_area) = (STEP, 0u32, 0u64);
    for (idx, p) in plans.iter().enumerate() {
        let (_, s_left) = padded_tile(p, idx > 0, false);
        let (_, s_zero) = padded_tile(p, false, idx > 0);
        max_w = max_w.max(s_zero[0]);
        sum_w = sum_w.saturating_add(s_left[0]);
        sum_area = sum_area.saturating_add(u64::from(s_left[0]) * u64::from(s_left[1]));
    }
    if max_w > aligned_max {
        return None;
    }
    let sqrt_w = ((sum_area as f64).sqrt().ceil() as u32)
        .min(aligned_max)
        .next_multiple_of(STEP)
        .clamp(max_w, aligned_max);
    let candidates = [max_w, sum_w.min(aligned_max), sqrt_w, frame_need[0].clamp(max_w, aligned_max)];
    let mut best: Option<PackedBatch> = None;
    for (ci, &tw) in candidates.iter().enumerate() {
        if candidates[..ci].contains(&tw) {
            continue;
        }
        let mut tiles = SmallVec::with_capacity(plans.len());
        let (mut cx, mut sy, mut sh, mut used_w) = (0u32, 0u32, 0u32, 0u32);
        let mut ok = true;
        for plan in plans {
            let (mut origin, mut size) = padded_tile(plan, cx > 0, sy > 0);
            if cx > 0 && cx.saturating_add(size[0]) > tw {
                let Some(next_sy) = sy.checked_add(sh) else { ok = false; break };
                (sy, cx, sh) = (next_sy, 0, 0);
                (origin, size) = padded_tile(plan, false, sy > 0);
            }
            let (Some(nx), Some(ny)) = (cx.checked_add(size[0]), sy.checked_add(size[1])) else {
                ok = false;
                break;
            };
            if nx > aligned_max || ny > aligned_max {
                ok = false;
                break;
            }
            tiles.push(PackedTile { origin, tile_origin: [cx, sy], tile_size: size });
            cx = nx;
            used_w = used_w.max(cx);
            sh = sh.max(size[1]);
        }
        if !ok {
            continue;
        }
        let Some(total_h) = sy.checked_add(sh) else { continue };
        let combined = u64::from(used_w.max(frame_need[0])).saturating_mul(u64::from(total_h.max(frame_need[1])));
        if total_h > aligned_max || combined > max_area {
            continue;
        }
        let cand = PackedBatch { tiles, total_size: [used_w, total_h] };
        if best.as_ref().is_none_or(|b| ref_is_better(&cand, b, frame_need)) {
            best = Some(cand);
        }
    }
    best
}

fn assert_tiles_bit_eq(got: &[PackedTile], want: &[PackedTile]) {
    assert_eq!(got.len(), want.len());
    for (g, w) in got.iter().zip(want) {
        assert_eq!(g.origin[0].to_bits(), w.origin[0].to_bits());
        assert_eq!(g.origin[1].to_bits(), w.origin[1].to_bits());
        assert_eq!(g.tile_origin, w.tile_origin);
        assert_eq!(g.tile_size, w.tile_size);
    }
}

fn assert_groups_bit_eq(got: &[BatchGroup], want: &[BatchGroup]) {
    assert_eq!(got.len(), want.len());
    for (g, w) in got.iter().zip(want) {
        assert_eq!(g.members, w.members);
        assert_eq!(g.total_size, w.total_size);
        assert_tiles_bit_eq(&g.tiles, &w.tiles);
    }
}

fn ref_gap_touches(
    start: u32,
    end: u32,
    region_px: [f32; 4],
    instances: &[Instance],
    layer_at: &impl Fn(u32) -> Option<LayerStep>,
) -> bool {
    let mut idx = start;
    while idx < end {
        let Some(inst) = instances.get(idx as usize) else { return true };
        if inst.kind() == Some(crate::Kind::Layer) {
            match layer_at(idx) {
                Some(LayerStep::Skip { end: le }) if le >= idx => idx = le.saturating_add(1),
                Some(LayerStep::Inline) => idx += 1,
                Some(LayerStep::Composite { end: le, bounds: lb }) if le >= idx => {
                    if !lb.iter().all(|v| v.is_finite()) {
                        return true;
                    }
                    if lb[2] > lb[0] && lb[3] > lb[1] && rects_overlap(lb, region_px) {
                        return true;
                    }
                    idx = le.saturating_add(1);
                }
                _ => return true,
            }
            continue;
        }
        if inst.kind() == Some(crate::Kind::Effect) {
            return true;
        }
        if inst.kind() != Some(crate::Kind::LayerEnd)
            && let Some((x0, y0, x1, y1)) = inst.damage_quad_bounds()
        {
            let r = [(x0 - 1.0).max(inst.clip[0] - 1.0), (y0 - 1.0).max(inst.clip[1] - 1.0), (x1 + 1.0).min(inst.clip[2] + 1.0), (y1 + 1.0).min(inst.clip[3] + 1.0)];
            if r[2] > r[0] && r[3] > r[1] && rects_overlap(r, region_px) {
                return true;
            }
        }
        idx += 1;
    }
    false
}

#[test]
fn plan_batches_matches_reference_packing_across_32_records_and_diagonal_gaps() {
    crate::install_fx_bootstrap();
    let (vp, max_dim, max_area) = ((2048, 2048), 4096u32, 4096u64 * 4096);

    // 1. Singleton and 33-pill (MAX_BATCH_MEMBERS + 1) batches match reference packing bit-for-bit.
    let mut pill_insts = Vec::with_capacity(MAX_BATCH_MEMBERS + 1);
    let mut pill_inputs = Vec::with_capacity(MAX_BATCH_MEMBERS + 1);
    for i in 0..=MAX_BATCH_MEMBERS {
        let col = (i % 6) as f32;
        let row = (i / 6) as f32;
        let inst = blur_inst([col * 300.0 + 10.0, row * 260.0 + 10.0, 64.0 + (i % 4) as f32 * 24.0, 32.0 + (i % 3) as f32 * 16.0], 4.0 + (i % 5) as f32 * 3.0);
        let plan = plan_region(&inst, vp).expect("pill plan");
        pill_insts.push(inst);
        pill_inputs.push(PreparedInput { at: i as u32, target: None, batchable: true, plan });
    }
    let single = plan_batches(&pill_inputs[..1], &pill_insts, &[], true, max_dim, max_area, |_| None);
    let want_single = ref_pack_batch(&[pill_inputs[0].plan], pill_inputs[0].plan.size, max_dim, max_area).unwrap();
    assert_groups_bit_eq(
        &single,
        &[BatchGroup { members: single_batch_item(0), tiles: want_single.tiles, total_size: want_single.total_size }],
    );
    assert!(!single[0].members.spilled() && !single[0].tiles.spilled());

    let plans: Vec<Plan> = pill_inputs.iter().map(|i| i.plan).collect();
    for len in 1..=MAX_BATCH_MEMBERS {
        let got = pack_batch(&plans[..len], [STEP * 2, STEP], max_dim, max_area).unwrap();
        let want = ref_pack_batch(&plans[..len], [STEP * 2, STEP], max_dim, max_area).unwrap();
        assert_eq!(got.total_size, want.total_size);
        assert_tiles_bit_eq(&got.tiles, &want.tiles);
        assert_eq!(got.tiles.spilled(), len > INLINE_BATCH_CAP, "pack_batch len={len}");
    }
    let mut frame_need = [STEP; 2];
    for p in &plans {
        frame_need = [frame_need[0].max(p.size[0]), frame_need[1].max(p.size[1])];
    }
    let want_first = ref_pack_batch(&plans[..MAX_BATCH_MEMBERS], frame_need, max_dim, max_area).unwrap();
    let want_second = ref_pack_batch(&plans[MAX_BATCH_MEMBERS..], [frame_need[0].max(want_first.total_size[0]), frame_need[1].max(want_first.total_size[1])], max_dim, max_area).unwrap();
    let got_many = plan_batches(&pill_inputs, &pill_insts, &[], true, max_dim, max_area, |_| None);
    assert_groups_bit_eq(
        &got_many,
        &[
            BatchGroup { members: (0..MAX_BATCH_MEMBERS).collect(), tiles: want_first.tiles, total_size: want_first.total_size },
            BatchGroup { members: single_batch_item(MAX_BATCH_MEMBERS), tiles: want_second.tiles, total_size: want_second.total_size },
        ],
    );
    assert!(got_many[0].members.spilled() && got_many[0].tiles.spilled());
    assert!(!got_many[1].members.spilled() && !got_many[1].tiles.spilled());

    // 2. Inline-exact gap (<= 8 writes, including Skip/Inline/Composite layers) answers in O(1)
    // without touching `layer_at` during `gap_touches_region`.
    let mut small = vec![empty_inst(); 64];
    for k in 0..(GAP_INLINE_CAP - 1) {
        let p = (k as f32) * 100.0;
        small[k * 5] = rect_inst([p, p, 8.0, 8.0]);
    }
    small[40] = layer_inst();
    small[41] = effect_inst([0.0, 0.0, 1000.0, 1000.0]);
    small[45] = layer_inst();
    small[50] = layer_inst();
    let small_layers = |idx: u32| match idx {
        40 => Some(LayerStep::Skip { end: 42 }),
        45 => Some(LayerStep::Inline),
        50 => Some(LayerStep::Composite { end: 52, bounds: [700.0, 700.0, 720.0, 720.0] }),
        _ => None,
    };
    let small_gap = summarize_indexed_gap(0, small.len() as u32, &small, &[], &small_layers);
    assert!(small_gap.inline_exact);
    assert_eq!(small_gap.inline_len as usize, GAP_INLINE_CAP);
    // `GapSummary` preserves its original four-field struct-literal contract and parity.
    let literal_barrier = GapSummary { start: 0, end: 1, barrier: true, bounds: None };
    assert!(gap_touches_region(literal_barrier, [0.0, 0.0, 1.0, 1.0], &small, &small_layers));
    let plain_small = summarize_gap(0, small.len() as u32, &small, &[], &small_layers);
    assert_eq!(plain_small.bounds, small_gap.summary.bounds);
    let calls = Cell::new(0usize);
    let counted_small = |idx: u32| {
        calls.set(calls.get() + 1);
        small_layers(idx)
    };
    for query in [
        [600.0, 20.0, 620.0, 40.0],
        [102.0, 102.0, 106.0, 106.0],
        [705.0, 705.0, 710.0, 710.0],
        [450.0, 150.0, 470.0, 170.0],
    ] {
        let got = indexed_gap_touches_region(small_gap, query, &small, &counted_small);
        assert_eq!(got, ref_gap_touches(0, small.len() as u32, query, &small, &small_layers));
        assert_eq!(got, gap_touches_region(plain_small, query, &small, &small_layers));
    }
    assert_eq!(calls.get(), 0, "inline-exact gap must not call layer_at during queries");

    // 3. 5,000-instance bucketed diagonal gap (with a Skip layer crossing a bucket boundary and
    // containing a barrier/giant rect inside the skipped range).
    let mut diag = Vec::with_capacity(5000);
    for k in 0..5000usize {
        let p = (k as f32) * 0.2;
        diag.push(rect_inst([p, p, 4.0, 4.0]));
    }
    diag[600] = layer_inst();
    diag[650] = effect_inst([0.0, 0.0, 2000.0, 2000.0]);
    diag[660] = rect_inst([0.0, 0.0, 2000.0, 2000.0]);
    diag[2500] = layer_inst();
    let diag_layers = |idx: u32| match idx {
        600 => Some(LayerStep::Skip { end: 700 }),
        2500 => Some(LayerStep::Composite { end: 2510, bounds: [500.0, 500.0, 506.0, 506.0] }),
        _ => None,
    };
    let diag_gap = summarize_indexed_gap(0, diag.len() as u32, &diag, &[], &diag_layers);
    assert!(!diag_gap.inline_exact);

    // Off-diagonal query intersects the full union box but misses every bucket -> 0 `layer_at` calls.
    calls.set(0);
    let counted_diag = |idx: u32| {
        calls.set(calls.get() + 1);
        diag_layers(idx)
    };
    let off_diag = [900.0, 10.0, 920.0, 30.0];
    assert!(!indexed_gap_touches_region(diag_gap, off_diag, &diag, &counted_diag));
    assert_eq!(calls.get(), 0, "non-overlapping bucket query must skip all layer_at calls");

    // Query inside bucket 1's bounding box hitting only the skipped layer must stay `false`.
    for query in [
        [200.0, 160.0, 205.0, 165.0],
        [0.0, 0.0, 3.0, 3.0],
        [502.0, 502.0, 504.0, 504.0],
        [998.0, 998.0, 1002.0, 1002.0],
        [130.0, 130.0, 132.0, 132.0],
    ] {
        let got = indexed_gap_touches_region(diag_gap, query, &diag, &diag_layers);
        assert_eq!(got, ref_gap_touches(0, diag.len() as u32, query, &diag, &diag_layers), "query {query:?}");
    }

    // `plan_batches` straddling the 5,000-instance diagonal gap merges off-diagonal blur and splits on-diagonal.
    let lead = blur_inst([10.0, 900.0, 20.0, 20.0], 2.0);
    let miss_blur = blur_inst([900.0, 10.0, 20.0, 20.0], 2.0);
    let hit_blur = blur_inst([495.0, 495.0, 20.0, 20.0], 2.0);
    let mut seq = Vec::with_capacity(diag.len() + 2);
    seq.push(lead);
    seq.extend_from_slice(&diag);
    seq.push(miss_blur);
    let end_at = (seq.len() - 1) as u32;
    let shifted_layers = |idx: u32| idx.checked_sub(1).and_then(diag_layers).map(|step| match step {
        LayerStep::Skip { end } => LayerStep::Skip { end: end + 1 },
        LayerStep::Inline => LayerStep::Inline,
        LayerStep::Composite { end, bounds } => LayerStep::Composite { end: end + 1, bounds },
        LayerStep::Barrier => LayerStep::Barrier,
    });
    let miss_inputs = [
        PreparedInput { at: 0, target: None, batchable: true, plan: plan_region(&lead, vp).unwrap() },
        PreparedInput { at: end_at, target: None, batchable: true, plan: plan_region(&miss_blur, vp).unwrap() },
    ];
    let merged = plan_batches(&miss_inputs, &seq, &[], true, max_dim, max_area, shifted_layers);
    assert_eq!(merged.len(), 1);
    assert_eq!(merged[0].members, vec![0, 1]);
    seq[end_at as usize] = hit_blur;
    let hit_inputs = [
        miss_inputs[0],
        PreparedInput { at: end_at, target: None, batchable: true, plan: plan_region(&hit_blur, vp).unwrap() },
    ];
    let split = plan_batches(&hit_inputs, &seq, &[], true, max_dim, max_area, shifted_layers);
    assert_eq!(split.len(), 2);
}

#[test]
fn packed_batch_and_groups_inline_within_cap_and_spill_past_cap() {
    let (vp, max_dim, max_area) = ((2048, 2048), 4096u32, 4096u64 * 4096);
    let total = INLINE_BATCH_CAP + 2;
    let mut insts = Vec::with_capacity(total);
    let mut inputs = Vec::with_capacity(total);
    for i in 0..total {
        let col = (i % 5) as f32;
        let row = (i / 5) as f32;
        let inst = blur_inst([col * 360.0 + 10.0, row * 320.0 + 10.0, 64.0, 48.0], 6.0);
        let plan = plan_region(&inst, vp).expect("blur plan");
        insts.push(inst);
        inputs.push(PreparedInput { at: i as u32, target: None, batchable: true, plan });
    }
    let plans: Vec<Plan> = inputs.iter().map(|i| i.plan).collect();
    for len in [1, INLINE_BATCH_CAP, INLINE_BATCH_CAP + 1, total] {
        let expect_spilled = len > INLINE_BATCH_CAP;
        let mut frame_need = [STEP; 2];
        for p in &plans[..len] {
            frame_need = [frame_need[0].max(p.size[0]), frame_need[1].max(p.size[1])];
        }
        let want = ref_pack_batch(&plans[..len], frame_need, max_dim, max_area).unwrap();
        let groups = plan_batches(&inputs[..len], &insts, &[], true, max_dim, max_area, |_| None);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].members.as_slice(), (0..len).collect::<Vec<_>>().as_slice());
        assert_eq!(groups[0].total_size, want.total_size);
        assert_tiles_bit_eq(&groups[0].tiles, &want.tiles);
        assert_eq!(groups[0].members.spilled(), expect_spilled, "group members len={len}");
        assert_eq!(groups[0].tiles.spilled(), expect_spilled, "group tiles len={len}");
    }
    let unbatched = plan_batches(&inputs[..3], &insts, &[], false, max_dim, max_area, |_| None);
    assert_eq!(unbatched.len(), 3);
    for (idx, g) in unbatched.iter().enumerate() {
        assert_eq!(g.members.as_slice(), [idx].as_slice());
        assert!(!g.members.spilled() && !g.tiles.spilled());
    }
    // More than 4 distinct targets spill `by_target` while keeping groups inline and sorted by `at`.
    let multi_target: Vec<PreparedInput> = inputs[..7]
        .iter()
        .copied()
        .enumerate()
        .map(|(i, mut inp)| {
            inp.target = if i == 6 { Some(1) } else { Some(i) };
            inp
        })
        .collect();
    let groups = plan_batches(&multi_target, &insts, &[], true, max_dim, max_area, |_| None);
    assert_eq!(groups.len(), 6);
    for (g_idx, g) in groups.iter().enumerate() {
        assert!(!g.members.spilled() && !g.tiles.spilled());
        if g_idx == 1 {
            assert_eq!(g.members.as_slice(), [1, 6].as_slice());
        } else {
            assert_eq!(g.members.as_slice(), [g_idx].as_slice());
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn test_device_and_queue() -> Option<(rune_gpu::Device, rune_gpu::Queue)> {
    let instance = rune_gpu::Instance::new(rune_gpu::InstanceDescriptor::new_without_display_handle());
    if let Ok(adapter) =
        rune_core::task::block_on(instance.request_adapter(&rune_gpu::RequestAdapterOptions::default()))
        && let Ok(pair) =
            rune_core::task::block_on(adapter.request_device(&rune_gpu::DeviceDescriptor::default()))
    {
        return Some(pair);
    }
    #[cfg(feature = "test-gpu-noop")]
    {
        let mut descriptor = rune_gpu::InstanceDescriptor::new_without_display_handle();
        descriptor.backends = rune_gpu::Backends::NOOP;
        descriptor.backend_options.noop.enable = true;
        let instance = rune_gpu::Instance::new(descriptor);
        let adapter =
            rune_core::task::block_on(instance.request_adapter(&rune_gpu::RequestAdapterOptions::default()))
                .ok()?;
        rune_core::task::block_on(adapter.request_device(&rune_gpu::DeviceDescriptor::default())).ok()
    }
    #[cfg(not(feature = "test-gpu-noop"))]
    {
        None
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn unsubmitted_blur_encoder_rotates_pyramid_and_uniform_buffers() {
    crate::install_fx_bootstrap();
    let Some((device, queue)) = test_device_and_queue() else { return };
    let mut renderer = crate::Renderer::new(&device, crate::OFFSCREEN_FORMAT);
    let mut atlas = rune_text::Atlas::new();
    let vp = (128u32, 128u32);
    let target = device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some("backdrop blur rotation target"),
        size: rune_gpu::Extent3d { width: vp.0, height: vp.1, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format: crate::OFFSCREEN_FORMAT,
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT
            | rune_gpu::TextureUsages::COPY_SRC
            | rune_gpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    });
    let view = target.create_view(&Default::default());

    let mut filtered_blur = blur_inst([16.0, 16.0, 64.0, 48.0], 8.0);
    filtered_blur.params[2] = super::super::BACKDROP_FILTER_PARAM;
    let instances = [rect_inst([0.0, 0.0, 128.0, 128.0]), filtered_blur];
    renderer.set_backdrop_filters(&[super::super::BackdropFilterDraw::new(
        1,
        rune_core::ColorMatrix::saturate(1.6),
    )]);
    let snapshot = |r: &crate::Renderer| {
        let blur = r.backdrop_blur_fx().expect("backdrop blur");
        let pyr = blur.pyramid.as_ref().expect("pyramid");
        let filter = blur.filter.as_ref().expect("filter gpu");
        (pyr.generation, blur.uniforms.clone_handle(), filter.uniforms.clone_handle())
    };

    // Frame 1: initial prepare, then steady-state re-prepare keeps all GPU handles identical.
    renderer.prepare(&device, &queue, &mut atlas, &instances, vp);
    let (g1, b1, f1) = snapshot(&renderer);
    renderer.prepare_backdrop_blur_impl(&device, &queue, &instances, vp, false, false, false);
    let (g2, b2, f2) = snapshot(&renderer);
    assert_eq!(g2, g1);
    assert_eq!(b2, b1);
    assert_eq!(f2, f1);

    // Frame 1 encoder held unsubmitted -> next prepare rotates pyramid, blur uniforms, and filter uniforms.
    let mut enc1 = device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc1, &view, [0.0, 0.0, 0.0, 1.0]);
    renderer.prepare(&device, &queue, &mut atlas, &instances, vp);
    let (g3, b3, f3) = snapshot(&renderer);
    assert_ne!(g3, g1);
    assert_ne!(b3, b1);
    assert_ne!(f3, f1);
    {
        let blur = renderer.backdrop_blur_fx().unwrap();
        assert!(blur.has_backdrop_binding(crate::OFFSCREEN_FORMAT));
        let filter = blur.filter.as_ref().unwrap();
        assert!(filter.result.is_some());
        assert_eq!(filter.result_pyramid_gen, g3);
        assert!(filter.pending_records.is_empty());
        assert!(filter.pending_records.capacity() >= 1);
        assert_eq!(
            filter.cpu_heap_bytes(),
            filter.composites.capacity()
                * std::mem::size_of::<(rune_gpu::TextureFormat, super::super::filter::FilterPipelines)>()
                + filter.scratch.capacity()
                + filter.pending_records.capacity()
                    * std::mem::size_of::<(usize, super::super::BackdropCompositeUniform)>(),
        );
    }

    // Explicit `has_unsubmitted()` with `unsubmitted_flush == false` also rotates all handles.
    let mut enc2 = device.create_command_encoder(&Default::default());
    let sync = std::sync::Arc::clone(&renderer.backdrop_blur_fx().unwrap().pyramid.as_ref().unwrap().encode_sync);
    let seq = renderer.layers.encode_tracker.alloc_seq();
    sync.on_record(seq);
    renderer.layers.encode_tracker.record_encoder(&mut enc2, vec![(sync, seq)]);
    renderer.prepare_backdrop_blur_impl(&device, &queue, &instances, vp, false, false, false);
    let (g4, b4, f4) = snapshot(&renderer);
    assert_ne!(g4, g3);
    assert_ne!(b4, b3);
    assert_ne!(f4, f3);

    // Explicit `has_unsubmitted_readers()` with `unsubmitted_flush == false` also rotates all handles.
    let mut enc3 = device.create_command_encoder(&Default::default());
    renderer.record_backdrop_blur_read(&mut enc3);
    renderer.prepare_backdrop_blur_impl(&device, &queue, &instances, vp, false, false, false);
    let (g5, b5, f5) = snapshot(&renderer);
    assert_ne!(g5, g4);
    assert_ne!(b5, b4);
    assert_ne!(f5, f4);

    // Unsubmitted flush during an empty (`!any`) prepare clears `white_uploaded` so the next
    // active blur re-stages the 1x1 white mask instead of assuming an unsubmitted frame landed.
    renderer.prepare_backdrop_blur_impl(&device, &queue, &instances, (0, 0), false, true, false);
    assert!(!renderer.backdrop_blur_fx().unwrap().white_uploaded);
    renderer.prepare_backdrop_blur_impl(&device, &queue, &instances, vp, false, false, false);
    assert!(renderer.backdrop_blur_fx().unwrap().white_uploaded);

    // Dropping the pyramid releases reusable `pending_records` scratch capacity and updates `cpu_heap_bytes`.
    renderer.backdrop_blur_fx_mut().unwrap().drop_pyramid();
    let filter = renderer.backdrop_blur_fx().unwrap().filter.as_ref().unwrap();
    assert_eq!(filter.pending_records.capacity(), 0);
    assert_eq!(filter.scratch.capacity(), 0);
    assert_eq!(
        filter.cpu_heap_bytes(),
        filter.composites.capacity()
            * std::mem::size_of::<(rune_gpu::TextureFormat, super::super::filter::FilterPipelines)>(),
    );
    drop((enc1, enc2, enc3, b1, f1, b2, f2, b3, f3, b4, f4, b5, f5));
    // Forced rotation with `shrink_pending` settles in one allocation; consecutive stable frame reuses it.
    assert!(renderer.backdrop_blur_fx().is_some());
    if let Some(blur) = renderer.backdrop_blur_fx_mut() {
        assert_eq!(blur.ensure_capacity(&device, 512, &[]), 512);
        blur.drop_pyramid();
        assert!(blur.shrink_pending);
        assert_eq!(super::super::draw::recreate_uniforms_cold(blur, &device, 64, &[]), 64);
        assert!(!blur.shrink_pending);
        let settled = blur.uniforms.clone_handle();
        assert_eq!(blur.ensure_capacity(&device, 64, &[]), 64);
        assert!(blur.uniforms.clone_handle() == settled);

        // Active pyramid rebuild invalidates filter result without bypassing 4× hysteresis; idle `drop_pyramid` latches it.
        assert!(blur.filter.is_some());
        if let Some(f) = blur.filter.as_mut() {
            assert_eq!(f.ensure_capacity(&device, 16), 16);
            assert!(!f.shrink_pending);
        }
        blur.ensure_pyramid(&device, [STEP * 2, STEP * 2], [STEP * 4, STEP * 4]);
        if let Some(f) = blur.filter.as_mut() {
            assert!(!f.shrink_pending);
            assert_eq!(f.ensure_capacity(&device, 8), 16);
            assert_eq!(f.ensure_capacity(&device, 9), 16);
            assert_eq!(f.ensure_capacity(&device, 4), 8);
        }
        blur.drop_pyramid();
        assert!(blur.filter.as_ref().is_some_and(|f| f.shrink_pending));

        // `give_back` drops `filter` (pipelines stay in `DevicePipelineCache`) and latches `shrink_pending`.
        blur.give_back();
        assert!(blur.filter.is_none() && blur.shrink_pending && blur.is_idle());
        blur.shrink_to_initial(&device);
        assert_eq!(blur.capacity, super::super::MAX_BACKDROP_BLURS);
        assert!(!blur.shrink_pending);
    }
}

#[test]
fn draw_backdrop_blur_clamps_scissor_to_smaller_owned_attachment_and_saturates_bounds() {
    crate::install_fx_bootstrap();
    use super::super::draw::clamp_blur_scissor;

    let full_rect = [0.0, 0.0, 128.0, 128.0];
    assert_eq!(
        clamp_blur_scissor(full_rect, NO_CLIP, [0.0, 0.0], [64, 48], None, None),
        Some(([0, 0, 64, 48], None)),
    );
    assert_eq!(
        clamp_blur_scissor(full_rect, NO_CLIP, [0.0, 0.0], [64, 48], Some([10, 10, u32::MAX, u32::MAX]), None),
        Some(([10, 10, 54, 38], Some([10, 10, 54, 38]))),
    );
    assert_eq!(
        clamp_blur_scissor(full_rect, NO_CLIP, [0.0, 0.0], [64, 48], None, Some([10, 10, u32::MAX, u32::MAX])),
        Some(([10, 10, 54, 38], None)),
    );
    assert_eq!(
        clamp_blur_scissor(full_rect, NO_CLIP, [0.0, 0.0], [64, 48], Some([0, 0, 200, 200]), None),
        Some(([0, 0, 64, 48], Some([0, 0, 64, 48]))),
    );
    assert_eq!(clamp_blur_scissor(full_rect, NO_CLIP, [0.0, 0.0], [0, 48], None, None), None);
    assert_eq!(clamp_blur_scissor(full_rect, NO_CLIP, [0.0, 0.0], [64, 0], None, None), None);
    assert_eq!(clamp_blur_scissor(full_rect, NO_CLIP, [0.0, 0.0], [64, 48], Some([100, 100, 16, 16]), None), None);
    assert_eq!(
        clamp_blur_scissor([25.0, 15.0, 200.0, 200.0], NO_CLIP, [20.0, 10.0], [64, 48], None, None),
        Some(([5, 5, 59, 43], None)),
    );

    #[cfg(not(target_arch = "wasm32"))]
    if let Some((device, queue)) = test_device_and_queue() {
        let mut renderer = crate::Renderer::new(&device, crate::OFFSCREEN_FORMAT);
        let mut atlas = rune_text::Atlas::new();
        let instances = [rect_inst([0.0, 0.0, 128.0, 128.0]), blur_inst(full_rect, 8.0)];
        renderer.prepare(&device, &queue, &mut atlas, &instances, (128, 128));
        let small = device.create_texture(&rune_gpu::TextureDescriptor {
            label: Some("small owned attachment"),
            size: rune_gpu::Extent3d { width: 48, height: 32, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: rune_gpu::TextureDimension::D2,
            format: crate::OFFSCREEN_FORMAT,
            usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT
                | rune_gpu::TextureUsages::COPY_SRC
                | rune_gpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let view = small.create_view(&Default::default());
        let mut enc = device.create_command_encoder(&Default::default());
        renderer.flush_uploads(&mut enc);
        let pass = enc
            .begin_render_pass(&rune_gpu::RenderPassDescriptor {
                label: Some("small pass"),
                color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: rune_gpu::Operations { load: rune_gpu::LoadOp::Load, store: rune_gpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            })
            .forget_lifetime();
        let mut active = crate::pass::ActivePass::owned_timed(pass, &mut enc, &view, None);
        if let crate::pass::ActivePass::Owned(owned) = &mut active {
            owned.scissor = Some([10, 10, u32::MAX, u32::MAX]);
        }
        assert_eq!(super::super::draw::active_pass_size(&active, [128, 128]), [48, 32]);
        renderer.draw_backdrop_blur_impl(&mut active, crate::OFFSCREEN_FORMAT, 1, &instances[1], None, 2);
        assert_eq!(active.scissor(), Some([10, 10, 38, 22]));
    }
}

fn ref_plan_batches(
    inputs: &[PreparedInput],
    instances: &[Instance],
    surfaces: &[u32],
    max_dim: u32,
    max_area: u64,
    layer_at: impl Fn(u32) -> Option<LayerStep>,
) -> Vec<BatchGroup> {
    if inputs.is_empty() {
        return Vec::new();
    }
    let mut by_target: Vec<(Option<usize>, Vec<usize>)> = Vec::new();
    for (idx, inp) in inputs.iter().enumerate() {
        if let Some((_, list)) = by_target.iter_mut().find(|(t, _)| *t == inp.target) {
            list.push(idx);
        } else {
            by_target.push((inp.target, vec![idx]));
        }
    }
    let mut frame_need = [STEP; 2];
    for inp in inputs {
        frame_need[0] = frame_need[0].max(inp.plan.size[0]);
        frame_need[1] = frame_need[1].max(inp.plan.size[1]);
    }
    let mut out = Vec::with_capacity(inputs.len());
    for (_, list) in by_target {
        let gaps: Vec<GapSummary> = list
            .windows(2)
            .map(|w| {
                summarize_gap(inputs[w[0]].at, inputs[w[1]].at, instances, surfaces, &layer_at)
            })
            .collect();
        let mut batch_start = 0usize;
        let mut cand = vec![inputs[list[0]].plan];
        let mut cur = ref_pack_batch(&cand, frame_need, max_dim, max_area).unwrap();
        for pos in 1..list.len() {
            let r = inputs[list[pos]].plan.region;
            let region_px = [r[0].floor(), r[1].floor(), r[2].ceil(), r[3].ceil()];
            let independent = inputs[list[batch_start]].batchable
                && inputs[list[pos]].batchable
                && cand.len() < MAX_BATCH_MEMBERS
                && (batch_start..pos)
                    .all(|g| !gap_touches_region(gaps[g], region_px, instances, &layer_at));
            let next = if independent {
                cand.push(inputs[list[pos]].plan);
                ref_pack_batch(&cand, frame_need, max_dim, max_area)
            } else {
                None
            };
            if let Some(packed) = next {
                cur = packed;
            } else {
                frame_need[0] = frame_need[0].max(cur.total_size[0]);
                frame_need[1] = frame_need[1].max(cur.total_size[1]);
                out.push(BatchGroup {
                    members: SmallVec::from(&list[batch_start..pos]),
                    tiles: cur.tiles,
                    total_size: cur.total_size,
                });
                batch_start = pos;
                cand.clear();
                cand.push(inputs[list[pos]].plan);
                cur = ref_pack_batch(&cand, frame_need, max_dim, max_area).unwrap();
            }
        }
        frame_need[0] = frame_need[0].max(cur.total_size[0]);
        frame_need[1] = frame_need[1].max(cur.total_size[1]);
        out.push(BatchGroup {
            members: SmallVec::from(&list[batch_start..]),
            tiles: cur.tiles,
            total_size: cur.total_size,
        });
    }
    rune_core::sort::small_sort_unstable_by(&mut out, |a, b| {
        inputs[a.members[0]].at < inputs[b.members[0]].at
    });
    out
}

#[test]
fn precomputed_tile_packing_and_running_gap_union_match_reference() {
    let custom = Plan {
        levels: 2,
        share: 0.5,
        region: [12.25, 18.75, 44.5, 50.25],
        origin: [-0.0, 16.0],
        size: [STEP * 3, STEP * 2],
    };
    assert!(pack_batch(&[], [STEP; 2], 4096, 4096 * 4096).is_none());
    assert!(pack_batch(&[custom, custom], [STEP; 2], STEP - 1, u64::MAX).is_none());
    for (max_dim, max_area) in [(0, 0), (STEP - 1, 0), (4096, 4096 * 4096)] {
        let got = pack_batch(&[custom], [STEP * 5, STEP], max_dim, max_area).unwrap();
        assert_eq!(got.total_size, custom.size);
        assert_tiles_bit_eq(
            &got.tiles,
            &[PackedTile { origin: [-0.0, 16.0], tile_origin: [0, 0], tile_size: custom.size }],
        );
    }

    let plans: Vec<Plan> = (0..MAX_BATCH_MEMBERS)
        .map(|i| {
            let f = i as f32;
            let ox = if i % 7 == 0 { -0.0 } else { f * 17.25 - 8.5 };
            let oy = f * 11.75;
            let w = 24.5 + (i % 6) as f32 * 41.25;
            let h = 19.75 + (i % 4) as f32 * 37.5;
            Plan {
                levels: 1 + (i % 5),
                share: 0.25,
                region: [ox, oy, ox + w, oy + h],
                origin: [ox, oy],
                size: [STEP * (1 + (i % 2) as u32), STEP * (1 + u32::from(i % 3 == 0))],
            }
        })
        .collect();
    let empties = vec![empty_inst(); MAX_BATCH_MEMBERS];
    let batch_inputs: Vec<PreparedInput> = plans
        .iter()
        .copied()
        .enumerate()
        .map(|(i, plan)| PreparedInput { at: i as u32, target: None, batchable: i != 9, plan })
        .collect();
    let step_sq = u64::from(STEP) * u64::from(STEP);
    for (max_dim, max_area, frame_need) in [
        (STEP - 1, u64::MAX, [STEP, STEP]),
        (STEP, step_sq * 4, [STEP, STEP]),
        (STEP * 3, step_sq * 18, [STEP * 2, STEP]),
        (STEP * 5, step_sq * 64, [STEP * 4, STEP * 2]),
        (4096, 4096 * 4096, [STEP * 3, STEP]),
    ] {
        for len in 1..=MAX_BATCH_MEMBERS {
            let got = pack_batch(&plans[..len], frame_need, max_dim, max_area);
            let want = ref_pack_batch(&plans[..len], frame_need, max_dim, max_area);
            assert_eq!(got.is_some(), want.is_some(), "len={len} max_dim={max_dim}");
            if let (Some(g), Some(w)) = (got, want) {
                assert_eq!(g.total_size, w.total_size, "len={len} max_dim={max_dim}");
                assert_tiles_bit_eq(&g.tiles, &w.tiles);
            }
        }
        let got = plan_batches(&batch_inputs, &empties, &[], true, max_dim, max_area, |_| None);
        let want = ref_plan_batches(&batch_inputs, &empties, &[], max_dim, max_area, |_| None);
        assert_groups_bit_eq(&got, &want);
    }

    // Disjoint empty, inline, and bucketed gaps merge in one batch with a single summary visit.
    let mk_plan = |x: f32, y: f32| Plan {
        levels: 1,
        share: 0.0,
        region: [x, y, x + 20.0, y + 20.0],
        origin: [x, y],
        size: [STEP, STEP],
    };
    let mut disjoint = vec![empty_inst(); 20];
    disjoint[2] = rect_inst([0.0, 0.0, 8.0, 8.0]);
    for k in 0..12usize {
        let p = k as f32 * 2.0;
        disjoint[4 + k] = rect_inst([p, p, 4.0, 4.0]);
    }
    disjoint[10] = layer_inst();
    let d_inputs: Vec<PreparedInput> = [0u32, 1, 3, 16, 17, 18]
        .into_iter()
        .enumerate()
        .map(|(i, at)| PreparedInput {
            at,
            target: None,
            batchable: true,
            plan: mk_plan(400.0 + i as f32 * 40.0, 400.0),
        })
        .collect();
    let calls = Cell::new(0usize);
    let d_step = |idx: u32| {
        if idx == 10 {
            Some(LayerStep::Composite { end: 11, bounds: [10.0, 10.0, 18.0, 18.0] })
        } else {
            None
        }
    };
    let d_layers = |idx: u32| {
        calls.set(calls.get() + 1);
        d_step(idx)
    };
    let d_got = plan_batches(&d_inputs, &disjoint, &[], true, 4096, 4096 * 4096, &d_layers);
    assert_eq!(calls.get(), 1, "running gap-union prune must avoid rescanning disjoint buckets");
    let d_want = ref_plan_batches(&d_inputs, &disjoint, &[], 4096, 4096 * 4096, d_step);
    assert_eq!(d_got.len(), 1);
    assert_groups_bit_eq(&d_got, &d_want);

    // Overlapping gaps, barriers, non-finite composite bounds, and NaN regions/origins.
    let mut nan_clip = rect_inst([10.0, 10.0, 20.0, 20.0]);
    nan_clip.clip = [f32::NAN, 0.0, 100.0, 100.0];
    let stream = [
        empty_inst(),                         // 0: in[0]
        rect_inst([50.0, 50.0, 20.0, 20.0]),  // 1: overlaps in[1]
        empty_inst(),                         // 2: in[1]
        effect_inst([0.0, 0.0, 5.0, 5.0]),    // 3: effect barrier
        empty_inst(),                         // 4: in[2]
        empty_inst(),                         // 5: surface barrier before 5; in[3]
        layer_inst(),                         // 6: LayerStep::Barrier
        empty_inst(),                         // 7: in[4]
        nan_clip,                             // 8: NaN clip -> barrier
        empty_inst(),                         // 9: in[5]
        layer_inst(),                         // 10: -inf composite [-inf, 0, 80, 80] -> barrier
        empty_inst(),                         // 11: in[6] (post-barrier split)
        empty_inst(),                         // 12: in[7] (empty gap -> merges with in[6])
        empty_inst(),                         // 13: in[8] (empty gap -> merges with in[6..=7])
        layer_inst(),                         // 14: NaN composite bounds -> barrier
        empty_inst(),                         // 15: in[9] (NaN origin; post-barrier split)
        empty_inst(),                         // 16: in[10] (NaN region over empty gap -> merges)
        rect_inst([0.0, 0.0, 10.0, 10.0]),    // 17: finite write
        empty_inst(),                         // 18: in[11] (all-NaN over non-empty -> splits)
        rect_inst([0.0, 0.0, 10.0, 10.0]),    // 19: finite write
        empty_inst(),                         // 20: in[12] (partial-NaN region)
    ];
    let mut nan_origin = mk_plan(240.0, 20.0);
    nan_origin.origin = [f32::NAN, 0.0];
    let mut nan_region_all = mk_plan(280.0, 20.0);
    nan_region_all.region = [f32::NAN; 4];
    let mut nan_region_part = mk_plan(320.0, 20.0);
    nan_region_part.region = [500.0, 500.0, f32::NAN, 520.0];
    let s_inputs = [
        PreparedInput { at: 0, target: None, batchable: true, plan: mk_plan(300.0, 300.0) },
        PreparedInput { at: 2, target: None, batchable: true, plan: mk_plan(55.0, 55.0) },
        PreparedInput { at: 4, target: None, batchable: true, plan: mk_plan(300.0, 300.0) },
        PreparedInput { at: 5, target: None, batchable: true, plan: mk_plan(300.0, 300.0) },
        PreparedInput { at: 7, target: None, batchable: true, plan: mk_plan(300.0, 300.0) },
        PreparedInput { at: 9, target: None, batchable: true, plan: mk_plan(300.0, 300.0) },
        PreparedInput { at: 11, target: None, batchable: true, plan: mk_plan(200.0, 20.0) },
        PreparedInput { at: 12, target: None, batchable: true, plan: mk_plan(-100.0, 20.0) },
        PreparedInput { at: 13, target: None, batchable: true, plan: mk_plan(-200.0, 20.0) },
        PreparedInput { at: 15, target: None, batchable: true, plan: nan_origin },
        PreparedInput { at: 16, target: None, batchable: true, plan: nan_region_all },
        PreparedInput { at: 18, target: None, batchable: true, plan: nan_region_all },
        PreparedInput { at: 20, target: None, batchable: true, plan: nan_region_part },
    ];
    let s_layers = |idx: u32| match idx {
        6 => Some(LayerStep::Barrier),
        10 => Some(LayerStep::Composite { end: 10, bounds: [f32::NEG_INFINITY, 0.0, 80.0, 80.0] }),
        14 => Some(LayerStep::Composite { end: 14, bounds: [f32::NAN, 0.0, 50.0, 50.0] }),
        _ => None,
    };
    let s_got = plan_batches(&s_inputs, &stream, &[5], true, 4096, 4096 * 4096, s_layers);
    let s_want = ref_plan_batches(&s_inputs, &stream, &[5], 4096, 4096 * 4096, s_layers);
    assert_groups_bit_eq(&s_got, &s_want);
    let groups: Vec<&[usize]> = s_got.iter().map(|g| g.members.as_slice()).collect();
    let expected: &[&[usize]] =
        &[&[0], &[1], &[2], &[3], &[4], &[5], &[6, 7, 8], &[9, 10], &[11, 12]];
    assert_eq!(groups.as_slice(), expected);
}

#[test]
fn leader_tile_skips_padded_overflow_and_returns_none() {
    // At `levels = 6` (`align = 128`), unpadded span rounds to `4_294_967_040` (fits `u32`), while
    // left/top padding pushes `(span / 2.0).ceil() as u32` to `u32::MAX` (`next_multiple_of(64)`
    // overflow). Batch leaders (`idx == 0`) are never padded and must reject cleanly instead.
    let leader_x = Plan {
        levels: 6,
        share: 0.0,
        region: [384.0, 0.0, 8_589_934_592.0, 128.0],
        origin: [384.0, 0.0],
        size: [STEP, STEP],
    };
    let leader_y = Plan {
        levels: 6,
        share: 0.0,
        region: [0.0, 384.0, 128.0, 8_589_934_592.0],
        origin: [0.0, 384.0],
        size: [STEP, STEP],
    };
    let ordinary = Plan {
        levels: 1,
        share: 0.0,
        region: [0.0, 0.0, 32.0, 32.0],
        origin: [0.0, 0.0],
        size: [STEP, STEP],
    };
    assert!(pack_batch(&[leader_x, ordinary], [STEP; 2], 4096, 4096 * 4096).is_none());
    assert!(pack_batch(&[leader_y, ordinary], [STEP; 2], 4096, 4096 * 4096).is_none());

    // Initial leader and post-barrier fresh leader both use `from_leader` in `plan_batches`.
    let insts =
        [empty_inst(), empty_inst(), effect_inst([0.0, 0.0, 4.0, 4.0]), empty_inst(), empty_inst()];
    let inputs = [
        PreparedInput { at: 0, target: None, batchable: true, plan: leader_x },
        PreparedInput { at: 1, target: None, batchable: true, plan: ordinary },
        PreparedInput { at: 3, target: None, batchable: true, plan: leader_y },
        PreparedInput { at: 4, target: None, batchable: true, plan: ordinary },
    ];
    let got = plan_batches(&inputs, &insts, &[], true, 4096, 4096 * 4096, |_| None);
    let want = ref_plan_batches(&inputs, &insts, &[], 4096, 4096 * 4096, |_| None);
    assert_groups_bit_eq(&got, &want);
    let members: Vec<&[usize]> = got.iter().map(|g| g.members.as_slice()).collect();
    let expected: &[&[usize]] = &[&[0], &[1], &[2], &[3]];
    assert_eq!(members.as_slice(), expected);
}
