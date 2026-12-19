//! Adversarial regression tests for post-retained shift-table certification, lifted-tail boundary
//! and full-length caps, malformed layer/effect tails, and GPU `PoseOnly` baseline invalidation.

#![forbid(unsafe_code)]

use bytemuck::Zeroable;
use rune_paint::{
    Instance, KIND_BACKDROP_BLUR, KIND_EFFECT, KIND_LAYER, KIND_LAYER_END, KIND_RECT, NO_CLIP,
};
#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;

use super::super::spans::{
    CompositeShift, classify_layer_and_effect, collect_coalesced_shifts,
    for_each_matched_shift_segment,
};
use crate::present::{
    PopulatedRange, PoseRejectReason, RetainedLayerId, RetainedLayerSpec, ScrollConfig,
};
use crate::render::upload::same;
use crate::{Color, Cx, El, Env, GesturePhase, Runtime, ScrollSpec, WheelEvent, col, el};

const fn rgb(r: f32, g: f32, b: f32) -> Color {
    Color { r, g, b, a: 1.0 }
}

fn block(prefix: &str, count: usize, h: f32) -> El {
    (0..count).fold(col().key(prefix).w_full(), |c, i| {
        c.child(
            el().key(format!("{prefix}-{i}"))
                .size(12.0, h)
                .fill(rgb(0.2 + (i % 3) as f32 * 0.1, 0.3, 0.5)),
        )
    })
}

fn shift(z_slot: usize, surface_slot: usize, inserted: usize) -> CompositeShift {
    CompositeShift { z_slot, surface_slot, inserted }
}

fn inst_kind(kind: f32) -> Instance {
    Instance { params: [0.0, kind, 0.0, 0.0], clip: NO_CLIP, ..Zeroable::zeroed() }
}

#[test]
fn shift_table_duplicate_slots_compensating_deltas_and_overflow_guards() {
    // Duplicate z_slot entries coalesce and zero-inserted entries are ignored.
    let (co, n) = collect_coalesced_shifts(
        &[shift(10, 0, 3), shift(10, 2, 4), shift(20, 0, 0), shift(30, 1, 5)],
        50,
        62,
    )
    .expect("valid duplicate-slot table");
    assert_eq!(&co[..n as usize], &[(10, 7), (30, 5)]);

    // Equal-length compensating delta: shifted middle [10..50) is skipped, [50..80) matches.
    let mut segs = Vec::new();
    for_each_matched_shift_segment(&[(10, 6), (50, 4)], &[(10, 4), (50, 6)], 80, |a, b, s| {
        segs.push((a, b, s));
    });
    assert_eq!(segs, vec![(50, 80, 10)]);

    // Shifted z_slot boundary: only post-overlap segments with matching cumulative shift emit.
    segs.clear();
    for_each_matched_shift_segment(&[(10, 5), (40, 5)], &[(20, 5), (40, 5)], 80, |a, b, s| {
        segs.push((a, b, s));
    });
    assert_eq!(segs, vec![(20, 40, 5), (40, 80, 10)]);

    // Overflow (> 8), unsorted z_slot, out-of-bounds z_slot, and mismatched total fail closed.
    let nine: Vec<_> = (0..9).map(|i| shift(i * 2, 0, 1)).collect();
    assert_eq!(collect_coalesced_shifts(&nine, 40, 49), None);
    assert_eq!(collect_coalesced_shifts(&[shift(20, 0, 2), shift(10, 0, 2)], 40, 44), None);
    assert_eq!(collect_coalesced_shifts(&[shift(41, 0, 2)], 40, 42), None);
    assert_eq!(collect_coalesced_shifts(&[shift(10, 0, 2)], 40, 43), None);
}

#[test]
fn classify_layer_and_effect_rejects_malformed_and_effect_tails() {
    let (l, le, r, fx, bb) = (
        inst_kind(KIND_LAYER),
        inst_kind(KIND_LAYER_END),
        inst_kind(KIND_RECT),
        inst_kind(KIND_EFFECT),
        inst_kind(KIND_BACKDROP_BLUR),
    );
    assert!(!classify_layer_and_effect(&[le]).2);
    assert!(!classify_layer_and_effect(&[l, le, le, l]).2);
    assert!(!classify_layer_and_effect(&[l, r]).2);
    assert_eq!(classify_layer_and_effect(&[l, r, le]), (true, false, true));
    assert!(classify_layer_and_effect(&[fx]).1);
    assert!(classify_layer_and_effect(&[l, bb, le]).1);
}

#[test]
fn compensating_multi_retained_skips_shifted_mid_and_certifies_tail() {
    struct S { da: usize, db: usize }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let ra = col().key("ra").size(200.0, 100.0)
            .retained_layer(RetainedLayerSpec::new(RetainedLayerId(9231)))
            .child(block("ra-i", 20 + s.da, 2.0));
        let rb = col().key("rb").size(200.0, 100.0)
            .retained_layer(RetainedLayerSpec::new(RetainedLayerId(9232)))
            .child(block("rb-i", 20 + s.db, 2.0));
        col().key("root").size(320.0, 640.0).fill(rgb(0.06, 0.07, 0.10))
            .child(block("lead", 64, 2.0)).child(ra)
            .child(block("mid", 40, 2.0)).child(rb)
            .child(block("trail", 40, 2.0))
    }
    let mut rt = Runtime::new(S { da: 0, db: 4 }, view, (320.0, 640.0), Env::new(true, 1.0));
    rt.set_paint_keep_strict(true);
    rt.set_paint_keep_copies(true);
    rt.frame(0.0);
    let prev = rt.instances.clone();
    rt.update(|s, tx| { s.da = 4; s.db = 0; tx.instant(); });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.instances.len(), prev.len());
    let (ra_s, rb_e) = {
        let b = rt.core().paint.present.as_deref().expect("present bridge");
        let (e0, e1) = (b.shifts.entries[0], b.shifts.entries[1]);
        (e0.z_slot, e1.z_slot + e0.inserted + e1.inserted)
    };
    let p = rt.upload_prefix_proof().expect("compensating proof");
    assert!(p.base_stream_gen != 0 && p.prefix_len >= 64 && p.prefix_len <= ra_s, "p={p:?}");
    assert!(p.suffix_len >= 40, "p={p:?}");
    assert!(p.clean_spans().iter().all(|sp| (sp.end as usize) <= ra_s || (sp.start as usize) >= rb_e));
    let suf = rt.instances.len() - p.suffix_len;
    assert!(same(&rt.instances[..p.prefix_len], &prev[..p.prefix_len]));
    assert!(same(&rt.instances[suf..], &prev[suf..]));
}

#[test]
fn lifted_tail_changed_or_unknown_pass0_boundary_fails_closed() {
    struct S { early: bool, shift: bool }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let early = el().key("early").size(10.0, 10.0)
            .fill(if s.early { rgb(0.9, 0.2, 0.2) } else { rgb(0.2, 0.2, 0.9) });
        let badge = el().key("badge").size(12.0, 4.0).fill(rgb(0.8, 0.4, 0.1));
        let mut root = col().key("root").size(320.0, 480.0).fill(rgb(0.06, 0.07, 0.10))
            .child(early).child(block("body", 72, 2.0));
        let mut ov = col().key("ov").raise().w_full();
        if s.shift {
            ov = ov.child(el().key("pad-p1").size(12.0, 2.0).fill(rgb(0.4, 0.4, 0.4)));
        } else {
            root = root.child(el().key("pad-p0").size(12.0, 2.0).fill(rgb(0.4, 0.4, 0.4)));
        }
        root.child(ov.child(badge))
    }
    let mut rt = Runtime::new(S { early: false, shift: false }, view, (320.0, 480.0), Env::new(true, 1.0));
    rt.set_paint_keep_strict(true);
    rt.set_paint_keep_copies(true);
    rt.frame(0.0);
    let p0_before = rt.core().paint.fast.get().unwrap().upload_prefix.active_pass0_inst_end;
    let prev1 = rt.instances.clone();
    // Moving 1 quad from Pass 0 to Pass 1 keeps total_len equal but changes pass0_end: fail closed.
    rt.update(|s, tx| { s.early = true; s.shift = true; tx.instant(); });
    rt.frame(1.0 / 60.0);
    let p0_after = rt.core().paint.fast.get().unwrap().upload_prefix.active_pass0_inst_end;
    assert_eq!(rt.instances.len(), prev1.len());
    assert_ne!(p0_before, p0_after);
    assert_eq!(rt.upload_prefix_proof().expect("boundary shift proof").suffix_len, 0);

    // Matching pass0_end on the next frame certifies suffix again.
    let prev2 = rt.instances.clone();
    rt.update(|s, tx| { s.early = false; tx.instant(); });
    rt.frame(1.0 / 60.0);
    let p2 = rt.upload_prefix_proof().expect("steady lifted proof");
    assert!(p2.suffix_len >= 74, "p2={p2:?}");
    let suf2 = rt.instances.len() - p2.suffix_len;
    assert!(same(&rt.instances[suf2..], &prev2[suf2..]));

    // Unknown prev_pass0_inst_end (`None`) must fail closed even when pass0_end is unchanged.
    rt.core_mut().paint.fast.get_mut().unwrap().upload_prefix.active_pass0_inst_end = None;
    rt.update(|s, tx| { s.early = true; tx.instant(); });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.upload_prefix_proof().expect("unknown pass0 proof").suffix_len, 0);
}

#[test]
fn lifted_tail_over_256_fails_closed_even_when_suffix_floor_is_inside_tail() {
    struct S { early: bool }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let early = el().key("early").size(10.0, 10.0)
            .fill(if s.early { rgb(0.9, 0.2, 0.2) } else { rgb(0.2, 0.2, 0.9) });
        let ov = block("ov-i", 260, 1.0).key("ov").raise();
        col().key("root").size(320.0, 640.0).fill(rgb(0.06, 0.07, 0.10))
            .child(early).child(block("body", 72, 2.0)).child(ov)
    }
    let mut rt = Runtime::new(S { early: false }, view, (320.0, 640.0), Env::new(true, 1.0));
    rt.set_paint_keep_strict(true);
    rt.set_paint_keep_copies(true);
    rt.frame(0.0);
    let prev = rt.instances.clone();
    rt.update(|s, tx| { s.early = true; tx.instant(); });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.instances.len(), prev.len());
    let p = rt.upload_prefix_proof().expect("oversized lifted proof");
    assert_eq!(p.suffix_len, 0);
    assert!(p.base_stream_gen != 0 && p.span_count >= 1);
    let (pass0, tree_order, n, len) = {
        let core = rt.core();
        let fast = core.paint.fast.get().unwrap();
        (fast.upload_prefix.active_pass0_inst_end.expect("pass0"), fast.last_build_tree_order, core.tree.nodes.len(), core.instances.len())
    };
    assert!(len - pass0 > 256, "expected > 256 lifted tail, got {}", len - pass0);
    let mut cmp = 0u64;
    let (slen, slayers) = rt.core().compute_certified_upload_suffix_in(n, tree_order, pass0 + 100, len, &mut cmp);
    assert_eq!((slen, slayers, cmp), (0, false, 0));
}

#[test]
fn pose_only_invalidates_retained_upload_prefix_baseline() {
    struct S { tick: u32 }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let rows = (0..12).map(|i| el().key(format!("r{i}")).size(120.0, 30.0).fill(rgb(0.8, 0.24, 0.28)));
        let spec = RetainedLayerSpec::new(RetainedLayerId(9221))
            .with_scroll(ScrollConfig::vertical(PopulatedRange::vertical(0.0, 360.0), 0.0));
        let vp = col().key("vp").absolute(0.0, 140.0).size(120.0, 120.0)
            .scroll(ScrollSpec { stick_bottom: false }).children(rows).retained_layer(spec);
        let dot = el().key("dot").absolute(0.0, 400.0).size(8.0, 8.0)
            .fill(if s.tick % 2 == 0 { rgb(0.2, 0.2, 0.8) } else { rgb(0.8, 0.2, 0.2) });
        el().key("root").size(320.0, 480.0).fill(rgb(0.08, 0.10, 0.14))
            .child(block("lead", 64, 2.0)).child(vp).child(block("trail", 48, 2.0).absolute(0.0, 280.0)).child(dot)
    }
    let mut rt = Runtime::new(S { tick: 0 }, view, (320.0, 480.0), Env::new(true, 1.0));
    rt.set_paint_keep_copies(true);
    let _ = rt.frame(0.0);
    let p0 = rt.upload_prefix_proof().expect("initial proof");
    let (paint0, len0) = (rt.core().paint_count(), rt.instances.len());
    rt.core_mut().note_upload_prefix_submitted(paint0, Some(p0), len0);

    {
        let bridge = rt.core_mut().paint.present.as_deref_mut().expect("present bridge");
        let frame = bridge.latest_frame().expect("latest frame");
        let (armed, _) = bridge.plan_arm_single_layer(&frame, [320, 480], 1, 1).expect("arm PoseOnly");
        let _ = bridge.commit_armed_pose(armed);
    }
    rt.wheel_event(WheelEvent::new(0.0, -30.0).at(60.0, 200.0).phase(GesturePhase::Began).precise(true).notch(false));
    let plan = rt.core_mut().step_retained_pose_only([320, 480], 1, 1).expect("PoseOnly step");
    assert_eq!(rt.core().paint.fast.get().unwrap().upload_prefix.active_stream_gen, 0);
    {
        let bridge = rt.core_mut().paint.present.as_deref_mut().unwrap();
        assert!(bridge.has_pose_diverged_baseline() && bridge.has_upload_prefix_blocker());
        bridge.note_pose_submit_succeeded(plan.encoded_frame_id);
        assert!(bridge.has_pose_diverged_baseline() && bridge.has_upload_prefix_blocker());
    }

    // Two consecutive full builds after PoseOnly with NO submission between them must both stay
    // diverged and emit empty proofs (never certifying build #2 against unsubmitted build #1).
    rt.update(|s, tx| { s.tick += 1; tx.instant(); });
    let _ = rt.frame(1.0 / 60.0);
    let p_after1 = rt.upload_prefix_proof().expect("post-pose proof #1");
    let (paint1, len1) = (rt.core().paint_count(), rt.instances.len());
    assert_eq!((p_after1.base_stream_gen, p_after1.prefix_len, p_after1.suffix_len, p_after1.span_count), (0, 0, 0, 0));
    assert!(rt.core().paint.present.as_deref().unwrap().has_pose_diverged_baseline());

    rt.update(|s, tx| { s.tick += 1; tx.instant(); });
    let _ = rt.frame(1.0 / 60.0);
    let p_after2 = rt.upload_prefix_proof().expect("post-pose proof #2");
    assert_ne!(p_after2.next_stream_gen, p_after1.next_stream_gen);
    assert_eq!((p_after2.base_stream_gen, p_after2.prefix_len, p_after2.suffix_len, p_after2.span_count), (0, 0, 0, 0));
    assert!(rt.core().paint.present.as_deref().unwrap().has_pose_diverged_baseline());

    // A stale submission of build #1 must not clear divergence; only matching build #2 clears it.
    rt.core_mut().note_upload_prefix_submitted(paint1, Some(p_after1), len1);
    assert!(rt.core().paint.present.as_deref().unwrap().has_pose_diverged_baseline());
    let (paint2, len2) = (rt.core().paint_count(), rt.instances.len());
    rt.core_mut().note_upload_prefix_submitted(paint2, Some(p_after2), len2);
    assert!(!rt.core().paint.present.as_deref().unwrap().has_pose_diverged_baseline());

    // Following build recovers cleanly against the newly submitted baseline.
    rt.update(|s, tx| { s.tick += 1; tx.instant(); });
    let _ = rt.frame(1.0 / 60.0);
    let p_rec = rt.upload_prefix_proof().expect("recovered proof");
    assert_eq!(p_rec.base_stream_gen, p_after2.next_stream_gen);
    assert!(p_rec.prefix_len >= 64, "p_rec={p_rec:?}");

    // Bridge-only divergence without rebuilding must also scrub the already-cached proof, and
    // re-submitting the pre-divergence proof must not clear `pose_baseline_diverged`.
    #[cfg(not(target_arch = "wasm32"))]
    {
        rt.core_mut().paint.present.as_deref_mut().unwrap()
            .note_lease_frame_presented(plan.encoded_frame_id, rune_motion::Vec2::ZERO);
        let p_cached = rt.upload_prefix_proof().expect("cached proof after lease diverge");
        assert_eq!((p_cached.base_stream_gen, p_cached.prefix_len, p_cached.suffix_len, p_cached.span_count), (0, 0, 0, 0));
    }
    let (paint_rec, len_rec) = (rt.core().paint_count(), rt.instances.len());
    rt.core_mut().note_upload_prefix_submitted(paint_rec, Some(p_rec), len_rec);
    #[cfg(not(target_arch = "wasm32"))]
    assert!(rt.core().paint.present.as_deref().unwrap().has_pose_diverged_baseline());
    rt.core_mut().paint.present.as_deref_mut().unwrap()
        .note_pose_submit_failed(plan.encoded_frame_id, PoseRejectReason::SubmitFailed);
    let p_cached2 = rt.upload_prefix_proof().expect("cached proof after pose fail");
    assert_eq!((p_cached2.base_stream_gen, p_cached2.prefix_len, p_cached2.suffix_len, p_cached2.span_count), (0, 0, 0, 0));

    rt.update(|s, tx| { s.tick += 1; tx.instant(); });
    let _ = rt.frame(1.0 / 60.0);
    let p_div1 = rt.upload_prefix_proof().expect("direct bridge diverge proof #1");
    assert_eq!((p_div1.base_stream_gen, p_div1.prefix_len, p_div1.suffix_len, p_div1.span_count), (0, 0, 0, 0));
    rt.update(|s, tx| { s.tick += 1; tx.instant(); });
    let _ = rt.frame(1.0 / 60.0);
    let p_div2 = rt.upload_prefix_proof().expect("direct bridge diverge proof #2");
    assert_eq!((p_div2.base_stream_gen, p_div2.prefix_len, p_div2.suffix_len, p_div2.span_count), (0, 0, 0, 0));

    // Even without bridge divergence, `invalidate_upload_prefix()` keeps `submission_tracked` so
    // two consecutive unsubmitted builds cannot certify against the first intermediate build.
    let (paint_div, len_div) = (rt.core().paint_count(), rt.instances.len());
    rt.core_mut().note_upload_prefix_submitted(paint_div, Some(p_div2), len_div);
    assert!(!rt.core().paint.present.as_deref().unwrap().has_pose_diverged_baseline());
    rt.core_mut().invalidate_upload_prefix();
    rt.update(|s, tx| { s.tick += 1; tx.instant(); });
    let _ = rt.frame(1.0 / 60.0);
    let p_inv1 = rt.upload_prefix_proof().expect("post-invalidate proof #1");
    assert_eq!((p_inv1.base_stream_gen, p_inv1.prefix_len, p_inv1.suffix_len, p_inv1.span_count), (0, 0, 0, 0));
    rt.update(|s, tx| { s.tick += 1; tx.instant(); });
    let _ = rt.frame(1.0 / 60.0);
    let p_inv2 = rt.upload_prefix_proof().expect("post-invalidate proof #2");
    assert_eq!((p_inv2.base_stream_gen, p_inv2.prefix_len, p_inv2.suffix_len, p_inv2.span_count), (0, 0, 0, 0));
}
