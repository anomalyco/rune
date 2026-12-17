use super::*;
use crate::pass::blit::{CopyPlan, plan_copy};
use rune_paint::backdrop_math::LayerStep;
use crate::pass::{CopyRect, clamp_copy_rect};
use crate::{KIND_BACKDROP_BLUR, KIND_EFFECT, KIND_RECT, LayerSpec, NO_CLIP};

fn rect_inst(rect: [f32; 4], clip: [f32; 4]) -> Instance {
    Instance {
        rect,
        fill: [1.0, 0.0, 0.0, 1.0],
        params: [0.0, KIND_RECT, 0.0, 1.0],
        clip,
        ..bytemuck::Zeroable::zeroed()
    }
}

fn effect_inst(rect: [f32; 4], clip: [f32; 4], backdrop: bool, bleed_px: f32) -> Instance {
    Instance {
        rect,
        fill: [0.0, 0.0, 0.0, 1.0],
        params: [if backdrop { 1.0 } else { 0.0 }, KIND_EFFECT, bleed_px, 1.0],
        clip,
        ..bytemuck::Zeroable::zeroed()
    }
}

fn blur_inst(rect: [f32; 4]) -> Instance {
    Instance {
        rect,
        fill: [0.0, 0.0, 0.0, 1.0],
        params: [8.0, KIND_BACKDROP_BLUR, 0.0, 1.0],
        clip: NO_CLIP,
        ..bytemuck::Zeroable::zeroed()
    }
}

fn input(at: u32, region_px: [f32; 4], coalesce: bool) -> EffectBackdropInput {
    EffectBackdropInput { at, target: None, region_px, coalesce }
}

#[test]
fn default_unbounded_slot_keeps_full_target_copy_and_clip_scissor() {
    let slot = effect_inst([100.0, 200.0, 80.0, 40.0], [50.0, 50.0, 500.0, 400.0], true, 0.0);
    let (scissor, copy_px) =
        slot_scissor(&slot, None, [0.0, 0.0], [800, 600], None, None).expect("visible slot");
    assert_eq!(scissor, [50, 50, 450, 350], "unbounded slot preserves clip scissor");
    assert_eq!(copy_px, None, "default El::effect_backdrop(true) stays full-target");

    let plan = plan_copy(None, [0.0, 0.0], [800, 600], [0, 0], [800, 600]);
    assert_eq!(
        plan,
        CopyPlan::Single(CopyRect { src_x: 0, src_y: 0, dst_x: 0, dst_y: 0, w: 800, h: 600 }),
    );
}

#[test]
fn non_backdrop_slot_ignores_bounded_entry() {
    let slot = effect_inst([100.0, 200.0, 80.0, 40.0], NO_CLIP, false, 0.0);
    let draw = EffectBackdropDraw::bounded(0);
    let (scissor, copy_px) =
        slot_scissor(&slot, Some(&draw), [0.0, 0.0], [800, 600], None, None).expect("visible");
    assert_eq!(scissor, [0, 0, 800, 600]);
    assert_eq!(copy_px, None);
}

#[test]
fn bounded_slot_clamps_scissor_and_copy_to_rect_plus_bleed_and_clip() {
    let slot = effect_inst([100.0, 200.0, 80.0, 40.0], NO_CLIP, true, 6.0);
    let draw = EffectBackdropDraw::bounded(0);
    let (scissor, copy_px) =
        slot_scissor(&slot, Some(&draw), [0.0, 0.0], [800, 600], None, None).expect("visible");
    assert_eq!(scissor, [94, 194, 92, 52]);
    let copy_px = copy_px.expect("bounded sub-rect");
    assert_eq!(copy_px, [94.0, 194.0, 186.0, 246.0]);

    // `plan_copy` copies only the bounded sub-rect, not the full 800x600 target.
    let copy_slice = [copy_px];
    let plan = plan_copy(Some(&copy_slice), [0.0, 0.0], [800, 600], [0, 0], [800, 600]);
    assert_eq!(
        plan,
        CopyPlan::Single(CopyRect { src_x: 94, src_y: 194, dst_x: 94, dst_y: 194, w: 92, h: 52 }),
    );

    // Ancestor clip shrinks both scissor and copy rect identically.
    let clipped = effect_inst([100.0, 200.0, 80.0, 40.0], [100.0, 190.0, 150.0, 230.0], true, 6.0);
    let (sc2, cp2) =
        slot_scissor(&clipped, Some(&draw), [0.0, 0.0], [800, 600], None, None).expect("clipped");
    assert_eq!(sc2, [100, 194, 50, 36]);
    assert_eq!(cp2, Some([100.0, 194.0, 150.0, 230.0]));

    // Viewport edge clamp (bleed extends past top-left origin).
    let edge_slot = effect_inst([0.0, 0.0, 20.0, 20.0], NO_CLIP, true, 10.0);
    let (sc_edge, cp_edge) =
        slot_scissor(&edge_slot, Some(&draw), [0.0, 0.0], [800, 600], None, None).expect("edge");
    assert_eq!(sc_edge, [0, 0, 30, 30]);
    assert_eq!(cp_edge, Some([0.0, 0.0, 30.0, 30.0]));

    // Inline outer scissor and partial-damage bound both clamp the copy rect.
    let (sc_b, cp_b) = slot_scissor(
        &slot,
        Some(&draw),
        [0.0, 0.0],
        [800, 600],
        Some([100, 190, 60, 100]),
        Some([110, 200, 100, 30]),
    )
    .expect("clamped by outer & bound");
    assert_eq!(sc_b, [110, 200, 50, 30]);
    assert_eq!(cp_b, Some([110.0, 200.0, 160.0, 230.0]));

    // Disjoint bound skips the slot cleanly.
    assert!(slot_scissor(&slot, Some(&draw), [0.0, 0.0], [800, 600], None, Some([400, 400, 50, 50])).is_none());
}

#[test]
fn bounded_slot_inside_isolated_layer_maps_target_scissor_and_window_copy_rect() {
    let slot = effect_inst([80.0, 60.0, 40.0, 30.0], NO_CLIP, true, 4.0);
    let draw = EffectBackdropDraw::bounded(0);
    let (scissor, copy_px) =
        slot_scissor(&slot, Some(&draw), [50.0, 40.0], [200, 150], None, None).expect("layer slot");
    assert_eq!(scissor, [26, 16, 48, 38], "scissor is target-local");
    let copy_px = copy_px.expect("window-space copy rect");
    assert_eq!(copy_px, [76.0, 56.0, 124.0, 94.0]);

    let clamped = clamp_copy_rect(copy_px, [50.0, 40.0], [200, 150], [0, 0], [800, 600]).expect("clamped");
    assert_eq!(clamped, CopyRect { src_x: 26, src_y: 16, dst_x: 76, dst_y: 56, w: 48, h: 38 });
}

#[test]
fn explicit_backdrop_rect_overrides_canvas_wide_slot_and_translates() {
    let canvas_slot = effect_inst([0.0, 0.0, 1920.0, 1080.0], NO_CLIP, true, 0.0);
    let mut draw = EffectBackdropDraw::with_rect(0, [300.0, 400.0, 360.0, 450.0], true);
    let (scissor, copy_px) =
        slot_scissor(&canvas_slot, Some(&draw), [0.0, 0.0], [1920, 1080], None, None).expect("visible");
    assert_eq!(scissor, [300, 400, 60, 50]);
    assert_eq!(copy_px, Some([300.0, 400.0, 360.0, 450.0]));

    draw.translate(-100.0, -50.0);
    assert_eq!(draw.rect_px, Some([200.0, 350.0, 260.0, 400.0]));

    // Non-finite explicit rect canonicalizes to an empty rect and is rejected by `slot_scissor`.
    let bad = EffectBackdropDraw::new(0, Some([f32::NAN, 0.0, 10.0, 10.0]), true);
    assert_eq!(bad.rect_px, Some([0.0; 4]));
    assert!(slot_unclipped_rect_px(&canvas_slot, &bad).is_none());
    assert!(slot_scissor(&canvas_slot, Some(&bad), [0.0, 0.0], [1920, 1080], None, None).is_none());
}

#[test]
fn empty_and_non_finite_bounded_rects_rejected_before_fractional_rounding() {
    let canvas_slot = effect_inst([0.0, 0.0, 800.0, 600.0], NO_CLIP, true, 0.0);

    // Zero-width, zero-height, 0x0, inverted, and non-finite explicit rects at fractional coords
    // must all return `None` instead of rounding outward via floor/ceil into a 1px scissor/copy.
    for raw in [
        [10.3, 20.4, 10.3, 40.6],
        [10.3, 20.4, 50.7, 20.4],
        [10.3, 20.4, 10.3, 20.4],
        [50.2, 20.4, 10.8, 40.6],
        [f32::NAN, 20.4, 50.7, 40.6],
        [10.3, f32::INFINITY, 50.7, 40.6],
    ] {
        let constructed = EffectBackdropDraw::with_rect(0, raw, true);
        assert!(
            slot_scissor(&canvas_slot, Some(&constructed), [0.0, 0.0], [800, 600], None, None).is_none(),
            "constructed empty/non-finite rect {raw:?} must not round into a non-empty copy",
        );
        let literal = EffectBackdropDraw { at: 0, rect_px: Some(raw), coalesce: true };
        assert!(
            slot_scissor(&canvas_slot, Some(&literal), [0.0, 0.0], [800, 600], None, None).is_none(),
            "literal empty/non-finite rect {raw:?} must not round into a non-empty copy",
        );
    }

    // Zero-area instance rect with zero bleed at fractional coords is also rejected before rounding.
    let zero_inst = effect_inst([10.3, 20.4, 0.0, 0.0], NO_CLIP, true, 0.0);
    let bounded = EffectBackdropDraw::bounded(0);
    assert!(slot_scissor(&zero_inst, Some(&bounded), [0.0, 0.0], [800, 600], None, None).is_none());
}

#[test]
fn pairwise_disjoint_coalesced_slots_group_into_one_batch() {
    let instances = [
        rect_inst([0.0, 0.0, 800.0, 600.0], NO_CLIP),
        effect_inst([10.0, 10.0, 40.0, 40.0], NO_CLIP, true, 0.0),
        rect_inst([300.0, 300.0, 20.0, 20.0], NO_CLIP),
        effect_inst([50.0, 10.0, 40.0, 40.0], NO_CLIP, true, 0.0), // touching edge at x=50
        effect_inst([600.0, 400.0, 80.0, 60.0], NO_CLIP, true, 0.0),
    ];
    let inputs = [
        input(1, [10.0, 10.0, 50.0, 50.0], true),
        input(3, [50.0, 10.0, 90.0, 50.0], true),
        input(4, [600.0, 400.0, 680.0, 460.0], true),
    ];
    let groups = plan_effect_backdrop_batches(&inputs, &instances, &[], |_| None);
    assert_eq!(groups, vec![vec![0, 1, 2]], "disjoint slots with clean gap coalesce into one split");

    // Far-apart coalesced rects use `CopyPlan::Many` instead of copying dead space between them.
    let copy_rects = [inputs[0].region_px, inputs[2].region_px];
    let plan = plan_copy(Some(&copy_rects), [0.0, 0.0], [800, 600], [0, 0], [800, 600]);
    assert!(matches!(plan, CopyPlan::Many(_)));

    // Adjacent touching rects merge into one tight union `CopyPlan::Single`.
    let close_rects = [inputs[0].region_px, inputs[1].region_px];
    let close_plan = plan_copy(Some(&close_rects), [0.0, 0.0], [800, 600], [0, 0], [800, 600]);
    assert_eq!(
        close_plan,
        CopyPlan::Single(CopyRect { src_x: 10, src_y: 10, dst_x: 10, dst_y: 10, w: 80, h: 40 }),
    );
}

#[test]
fn overlapping_slots_and_subpixel_shared_columns_split_separately() {
    let instances = [
        effect_inst([0.0, 0.0, 60.0, 60.0], NO_CLIP, true, 0.0),
        effect_inst([40.0, 0.0, 60.0, 60.0], NO_CLIP, true, 0.0),
    ];
    let inputs = [
        input(0, [0.0, 0.0, 60.0, 60.0], true),
        input(1, [40.0, 0.0, 100.0, 60.0], true),
    ];
    let groups = plan_effect_backdrop_batches(&inputs, &instances, &[], |_| None);
    assert_eq!(groups, vec![vec![0], vec![1]], "overlapping slots must not share a split");

    // Slot 2 overlaps slot 0 even though disjoint from slot 1 -> starts a new batch.
    let three_insts = [
        effect_inst([0.0, 0.0, 50.0, 50.0], NO_CLIP, true, 0.0),
        effect_inst([200.0, 0.0, 50.0, 50.0], NO_CLIP, true, 0.0),
        effect_inst([25.0, 25.0, 50.0, 50.0], NO_CLIP, true, 0.0),
    ];
    let three_inputs = [
        input(0, [0.0, 0.0, 50.0, 50.0], true),
        input(1, [200.0, 0.0, 250.0, 50.0], true),
        input(2, [25.0, 25.0, 75.0, 75.0], true),
    ];
    let three_groups = plan_effect_backdrop_batches(&three_inputs, &three_insts, &[], |_| None);
    assert_eq!(three_groups, vec![vec![0, 1], vec![2]]);

    // Sub-pixel adjacent boxes that share integer pixel column 10 after floor/ceil must separate.
    let a = effect_inst([0.0, 0.0, 10.4, 10.0], NO_CLIP, true, 0.0);
    let b = effect_inst([10.6, 0.0, 9.4, 10.0], NO_CLIP, true, 0.0);
    let d0 = EffectBackdropDraw::coalesced(0);
    let d1 = EffectBackdropDraw::coalesced(1);
    let (_, ra) = slot_scissor(&a, Some(&d0), [0.0, 0.0], [100, 100], None, None).unwrap();
    let (_, rb) = slot_scissor(&b, Some(&d1), [0.0, 0.0], [100, 100], None, None).unwrap();
    let sub_groups = plan_effect_backdrop_batches(
        &[input(0, ra.unwrap(), true), input(1, rb.unwrap(), true)],
        &[a, b],
        &[],
        |_| None,
    );
    assert_eq!(sub_groups, vec![vec![0], vec![1]], "shared integer pixel column must separate");
}

#[test]
fn intervening_gap_writes_and_barriers_separate_batches() {
    let s0 = effect_inst([10.0, 10.0, 40.0, 40.0], NO_CLIP, true, 0.0);
    let s1 = effect_inst([200.0, 10.0, 40.0, 40.0], NO_CLIP, true, 0.0);
    let pair = [input(0, [10.0, 10.0, 50.0, 50.0], true), input(2, [200.0, 10.0, 240.0, 50.0], true)];

    // Intervening draw hitting slot 1 splits the batch.
    let hits_second = [s0, rect_inst([210.0, 20.0, 20.0, 20.0], NO_CLIP), s1];
    assert_eq!(plan_effect_backdrop_batches(&pair, &hits_second, &[], |_| None).len(), 2);

    // Intervening draw hitting slot 0 splits the batch.
    let hits_first = [s0, rect_inst([20.0, 20.0, 20.0, 20.0], NO_CLIP), s1];
    assert_eq!(plan_effect_backdrop_batches(&pair, &hits_first, &[], |_| None).len(), 2);

    // Intervening draw in disjoint area coalesces cleanly.
    let disjoint = [s0, rect_inst([500.0, 500.0, 20.0, 20.0], NO_CLIP), s1];
    assert_eq!(plan_effect_backdrop_batches(&pair, &disjoint, &[], |_| None), vec![vec![0, 1]]);

    // Intervening non-coalescing `Kind::Effect` barrier splits the batch.
    let mid_effect = [s0, effect_inst([500.0, 500.0, 20.0, 20.0], NO_CLIP, false, 0.0), s1];
    assert_eq!(plan_effect_backdrop_batches(&pair, &mid_effect, &[], |_| None).len(), 2);

    // Intervening `Kind::BackdropBlur` splits the batch (would overwrite pooled backdrop).
    let mid_blur = [s0, blur_inst([500.0, 500.0, 20.0, 20.0]), s1];
    assert_eq!(plan_effect_backdrop_batches(&pair, &mid_blur, &[], |_| None).len(), 2);

    // Native surfaces strictly between `at_0` and `at_1` (`before in (at_0, at_1]`) split.
    assert_eq!(plan_effect_backdrop_batches(&pair, &disjoint, &[0], |_| None).len(), 1);
    assert_eq!(plan_effect_backdrop_batches(&pair, &disjoint, &[1], |_| None).len(), 2);
    assert_eq!(plan_effect_backdrop_batches(&pair, &disjoint, &[2], |_| None).len(), 2);
    assert_eq!(plan_effect_backdrop_batches(&pair, &disjoint, &[3], |_| None).len(), 1);

    // Non-finite intervening draw fails closed to separate batches.
    let nan_mid = [s0, rect_inst([f32::NAN, 500.0, 20.0, 20.0], NO_CLIP), s1];
    assert_eq!(plan_effect_backdrop_batches(&pair, &nan_mid, &[], |_| None).len(), 2);

    // Intervening `Kind::Layer` honours `LayerStep` bounds.
    let layer_open = Instance::begin_layer([500.0, 500.0, 30.0, 30.0], NO_CLIP, LayerSpec::default());
    let with_layer = [s0, layer_open, rect_inst([500.0, 500.0, 30.0, 30.0], NO_CLIP), Instance::end_layer(), s1];
    let layer_pair = [input(0, [10.0, 10.0, 50.0, 50.0], true), input(4, [200.0, 10.0, 240.0, 50.0], true)];
    assert_eq!(
        plan_effect_backdrop_batches(&layer_pair, &with_layer, &[], |b| {
            (b == 1).then_some(LayerStep::Skip { end: 3 })
        }),
        vec![vec![0, 1]],
    );
    assert_eq!(
        plan_effect_backdrop_batches(&layer_pair, &with_layer, &[], |b| {
            (b == 1).then_some(LayerStep::Composite { end: 3, bounds: [500.0, 500.0, 530.0, 530.0] })
        }),
        vec![vec![0, 1]],
    );
    assert_eq!(
        plan_effect_backdrop_batches(&layer_pair, &with_layer, &[], |b| {
            (b == 1).then_some(LayerStep::Composite { end: 3, bounds: [195.0, 10.0, 220.0, 40.0] })
        })
        .len(),
        2,
    );
    assert_eq!(
        plan_effect_backdrop_batches(&layer_pair, &with_layer, &[], |b| {
            (b == 1).then_some(LayerStep::Barrier)
        })
        .len(),
        2,
    );
}

#[test]
fn uncoalesced_slots_target_boundaries_and_batch_cap_are_respected() {
    let s0 = effect_inst([10.0, 10.0, 40.0, 40.0], NO_CLIP, true, 0.0);
    let s1 = effect_inst([200.0, 10.0, 40.0, 40.0], NO_CLIP, true, 0.0);
    let s2 = effect_inst([400.0, 10.0, 40.0, 40.0], NO_CLIP, true, 0.0);

    // Bounded slots without `coalesce: true` stay unbatched.
    let unbatched = [
        input(0, [10.0, 10.0, 50.0, 50.0], false),
        input(1, [200.0, 10.0, 240.0, 50.0], false),
    ];
    assert_eq!(plan_effect_backdrop_batches(&unbatched, &[s0, s1], &[], |_| None), vec![vec![0], vec![1]]);

    // Mixed coalesce flags split at the non-coalesced slot.
    let mixed = [
        input(0, [10.0, 10.0, 50.0, 50.0], true),
        input(1, [200.0, 10.0, 240.0, 50.0], false),
        input(2, [400.0, 10.0, 440.0, 50.0], true),
    ];
    assert_eq!(
        plan_effect_backdrop_batches(&mixed, &[s0, s1, s2], &[], |_| None),
        vec![vec![0], vec![1], vec![2]],
    );

    // Different render targets never merge.
    let diff_targets = [
        EffectBackdropInput { at: 0, target: None, region_px: [10.0, 10.0, 50.0, 50.0], coalesce: true },
        EffectBackdropInput { at: 1, target: Some(0), region_px: [200.0, 10.0, 240.0, 50.0], coalesce: true },
    ];
    assert_eq!(plan_effect_backdrop_batches(&diff_targets, &[s0, s1], &[], |_| None).len(), 2);

    // Batch size cap (`MAX_EFFECT_BACKDROP_BATCH`) splits overflowing runs cleanly.
    let count = MAX_EFFECT_BACKDROP_BATCH + 2;
    let many_insts: Vec<Instance> = (0..count)
        .map(|k| effect_inst([(k * 20) as f32, 0.0, 10.0, 10.0], NO_CLIP, true, 0.0))
        .collect();
    let many_inputs: Vec<EffectBackdropInput> = (0..count)
        .map(|k| {
            let x = (k * 20) as f32;
            input(k as u32, [x, 0.0, x + 10.0, 10.0], true)
        })
        .collect();
    let groups = plan_effect_backdrop_batches(&many_inputs, &many_insts, &[], |_| None);
    assert_eq!(groups.len(), 2);
    assert_eq!(groups[0].len(), MAX_EFFECT_BACKDROP_BATCH);
    assert_eq!(groups[1].len(), 2);
}

#[test]
fn slot_scissor_rejects_non_finite_clamps_above_2_24_and_saturates_bounds() {
    let draw = EffectBackdropDraw::bounded(0);
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let bad_clip = effect_inst([10.0, 10.0, 40.0, 40.0], [bad, 0.0, 100.0, 100.0], true, 0.0);
        assert_eq!(slot_scissor(&bad_clip, None, [0.0, 0.0], [800, 600], None, None), None);
        assert_eq!(slot_scissor(&bad_clip, Some(&draw), [0.0, 0.0], [800, 600], None, None), None);

        let ok = effect_inst([10.0, 10.0, 40.0, 40.0], NO_CLIP, true, 0.0);
        assert_eq!(slot_scissor(&ok, None, [bad, 0.0], [800, 600], None, None), None);
        assert_eq!(slot_scissor(&ok, Some(&draw), [0.0, bad], [800, 600], None, None), None);
    }

    // `16_777_219u32 as f32` rounds up to `16_777_220.0`; scissor must stay <= `size[0]`.
    let wide = effect_inst([0.0, 0.0, 20.0, 10.0], [0.0, 0.0, 20_000_000.0, 10.0], false, 0.0);
    let (sc, _) = slot_scissor(&wide, None, [0.0, 0.0], [16_777_219, 10], None, None).expect("wide");
    assert_eq!(sc, [0, 0, 16_777_219, 10]);

    // Overflowing `outer` / `bound` extents saturate instead of panicking or wrapping.
    let ok = effect_inst([0.0, 0.0, 100.0, 100.0], NO_CLIP, false, 0.0);
    assert_eq!(slot_scissor(&ok, None, [0.0, 0.0], [800, 600], Some([u32::MAX - 5, 0, 20, 10]), None), None);
    let (sat, _) = slot_scissor(&ok, None, [0.0, 0.0], [800, 600], None, Some([10, 10, u32::MAX, u32::MAX]))
        .expect("saturated bound");
    assert_eq!(sat, [10, 10, 790, 590]);
}

#[test]
fn instance_size_lock_stays_128_bytes() {
    assert_eq!(std::mem::size_of::<Instance>(), 128);
}