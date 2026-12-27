//! Unit tests for inline multi-span `UploadCleanSpan` / `UploadCleanSpans` validation,
//! sentinel-guard fail-closed fallback, telemetry accounting, and byte-for-byte shadow diff parity.

#![forbid(unsafe_code)]

use bytemuck::Zeroable;

use crate::{
    DeviceKey, Instance, KIND_BACKDROP_BLUR, KIND_EFFECT, KIND_LAYER, KIND_LAYER_END, KIND_RECT,
    NO_CLIP,
};

use super::super::super::Uploads;
use super::super::super::block_hash::{BLOCK, diff_shadow_with, same};
use super::super::super::write::spans::diff_shadow_with_clean_spans;
use super::super::{
    MAX_UPLOAD_CLEAN_SPANS, PrefixDecision, PrefixEnv, RejectReason, ShadowPrefixStamp,
    UploadCleanSpan, UploadCleanSpans, UploadPrefixProof, check_release_span_guard,
    validate_prefix_proof_with_mode,
};

fn rect_inst(x: f32, y: f32, r: f32) -> Instance {
    Instance {
        rect: [x, y, 16.0, 16.0],
        fill: [r, 0.25, 0.5, 1.0],
        params: [0.0, KIND_RECT, 0.0, 0.0],
        clip: NO_CLIP,
        ..Zeroable::zeroed()
    }
}

fn make_scene(count: usize) -> Vec<Instance> {
    (0..count)
        .map(|i| rect_inst((i % 32) as f32 * 8.0, (i / 32) as f32 * 8.0, 0.2))
        .collect()
}

fn base_fixture(
    device_key: DeviceKey,
    len: usize,
) -> (ShadowPrefixStamp, PrefixEnv, UploadPrefixProof) {
    let vp_bits = [800.0f32.to_bits(), 600.0f32.to_bits()];
    let srgb_mode = (true, true, [0.0f32.to_bits(), 0.0f32.to_bits()]);
    let stamp = ShadowPrefixStamp {
        device_key,
        buffer_gen: 3,
        buffer_size: (4096 * std::mem::size_of::<Instance>()) as u64,
        buffer_capacity: 4096,
        stream_gen: 11,
        atlas_resets: 2,
        atlas_binding_gen: 5,
        atlas_page_count: 1,
        atlas_structural_gen: 9,
        lcd_frame: false,
        text_emit_key: 0xABCD_1234,
        image_epoch: 4,
        scale_bits: 2.0f32.to_bits(),
        paint_vp_bits: vp_bits,
        target_viewport: (800, 600),
        srgb_mode,
        nonlayered: true,
        has_effect_or_backdrop: false,
    };
    let env = PrefixEnv {
        device_key,
        buffer_gen: 3,
        buffer_size: stamp.buffer_size,
        buffer_capacity: stamp.buffer_capacity,
        buffer_reallocated: false,
        staging_lost: false,
        unsubmitted_flush: false,
        host_lost: false,
        atlas_reset_or_rebound: false,
        atlas_structural_gen_before: 9,
        atlas_resets: 2,
        atlas_binding_gen: 5,
        atlas_page_count: 1,
        lcd_frame: false,
        image_epoch: 4,
        target_viewport: (800, 600),
        srgb_mode,
        has_surfaces: false,
        first_custom_layer_draw: usize::MAX,
        last_custom_layer_draw_end: 0,
        baseline_nonlayered: true,
        baseline_has_effect_or_backdrop: false,
    };
    let proof = UploadPrefixProof {
        base_paint: 7,
        base_stream_gen: 11,
        base_len: len,
        next_stream_gen: 12,
        prefix_len: 76,
        suffix_len: 0,
        clean_spans: [UploadCleanSpan::EMPTY; MAX_UPLOAD_CLEAN_SPANS],
        span_count: 0,
        prefix_has_layers: false,
        scale_bits: 2.0f32.to_bits(),
        paint_vp_bits: vp_bits,
        text_emit_key: 0xABCD_1234,
        proof_compared_instances: 1,
        strict_verify: true,
    };
    (stamp, env, proof)
}

#[test]
fn diff_shadow_with_clean_spans_matches_full_diff_for_same_and_changed_lengths() {
    // Mirrors dev-595 layout: clean prefix [0..76), dirty DotCycle [76..101), large clean interior
    // [101..540) + [580..720), dirty tail [720..768) (both same-len and length-shifted!).
    let base = make_scene(768);
    let scopes = [(20u32, 50u32), (200u32, 300u32)];

    let mut same_len_next = base.clone();
    for idx in 76..101 {
        same_len_next[idx].fill[3] = 0.77;
    }
    same_len_next[560].fill[0] = 0.91;
    same_len_next[740].fill[1] = 0.82;

    let clean_same = UploadCleanSpans::from_edges_and_spans(
        76,
        &[
            UploadCleanSpan::new(101, 540),
            UploadCleanSpan::new(580, 720),
        ],
        0,
        base.len(),
        true,
    );

    let (mut held_ref, mut held_fast) = (base.clone(), base.clone());
    let (mut spans_ref, mut spans_fast) = (Vec::new(), Vec::new());
    let (out_ref, cmp_ref) = diff_shadow_with(
        &mut held_ref,
        &same_len_next,
        true,
        Some(&scopes),
        0,
        |s, sl| {
            spans_ref.push((s, sl.to_vec()));
        },
    );
    let (out_fast, cmp_fast) = diff_shadow_with_clean_spans(
        &mut held_fast,
        &same_len_next,
        true,
        Some(&scopes),
        clean_same,
        |s, sl| spans_fast.push((s, sl.to_vec())),
    );
    assert_eq!(out_fast, out_ref);
    assert_eq!(spans_fast.len(), spans_ref.len());
    for ((sr, dr), (sf, df)) in spans_ref.iter().zip(&spans_fast) {
        assert_eq!(sf, sr);
        assert!(same(df, dr));
    }
    assert!(same(&held_fast, &held_ref));
    assert!(
        cmp_fast < cmp_ref / 2,
        "interior clean spans must slash comparisons: fast={cmp_fast}, full={cmp_ref}"
    );

    // Growing tail (new_len > base_len) with interior span [101..720) still matches full diff!
    let mut grown = same_len_next.clone();
    for k in 0..37 {
        grown.push(rect_inst(k as f32 * 4.0, 500.0, 0.6));
    }
    let clean_grown = UploadCleanSpans::from_edges_and_spans(
        76,
        &[
            UploadCleanSpan::new(101, 540),
            UploadCleanSpan::new(580, 720),
        ],
        0,
        base.len().min(grown.len()),
        false,
    );
    let (mut h_g_ref, mut h_g_fast) = (base.clone(), base.clone());
    let (mut s_g_ref, mut s_g_fast) = (Vec::new(), Vec::new());
    let (o_g_ref, _) = diff_shadow_with(&mut h_g_ref, &grown, true, Some(&scopes), 0, |s, sl| {
        s_g_ref.push((s, sl.to_vec()));
    });
    let (o_g_fast, _) = diff_shadow_with_clean_spans(
        &mut h_g_fast,
        &grown,
        true,
        Some(&scopes),
        clean_grown,
        |s, sl| s_g_fast.push((s, sl.to_vec())),
    );
    assert_eq!(o_g_fast, o_g_ref);
    assert_eq!(s_g_fast.len(), s_g_ref.len());
    assert!(same(&h_g_fast, &h_g_ref));

    // Shrinking tail (new_len < base_len) + exact BLOCK (64) clean span joining parity.
    let mut shrunk = same_len_next[..730].to_vec();
    shrunk[165].fill[2] = 0.88;
    let clean_block = UploadCleanSpans::from_edges_and_spans(
        76,
        &[
            UploadCleanSpan::new(101, 101 + BLOCK as u32),
            UploadCleanSpan::new(200, 540),
        ],
        0,
        base.len().min(shrunk.len()),
        false,
    );
    let (mut h_s_ref, mut h_s_fast) = (base.clone(), base.clone());
    let (mut s_s_ref, mut s_s_fast) = (Vec::new(), Vec::new());
    let (o_s_ref, _) = diff_shadow_with(&mut h_s_ref, &shrunk, true, None, 0, |s, sl| {
        s_s_ref.push((s, sl.to_vec()));
    });
    let (o_s_fast, _) =
        diff_shadow_with_clean_spans(&mut h_s_fast, &shrunk, true, None, clean_block, |s, sl| {
            s_s_fast.push((s, sl.to_vec()))
        });
    assert_eq!(o_s_fast, o_s_ref);
    assert_eq!(s_s_fast.len(), s_s_ref.len());
    assert!(same(&h_s_fast, &h_s_ref));
}

#[test]
fn validate_clean_spans_admits_same_and_changed_length_and_fails_closed_on_mismatch() {
    let dev = DeviceKey::next();
    let mut held = make_scene(640);
    held[16].params[1] = KIND_LAYER;
    held[48].params[1] = KIND_LAYER_END;
    held[200].params[1] = KIND_LAYER;
    held[260].params[1] = KIND_LAYER_END;
    let scopes = [(16u32, 48u32), (200u32, 260u32)];

    let mut live = held.clone();
    for idx in 76..101 {
        live[idx].fill[0] = 0.9;
    }
    live[580].fill[1] = 0.8;

    let (mut stamp, mut env, mut proof) = base_fixture(dev, held.len());
    stamp.nonlayered = false;
    env.baseline_nonlayered = false;
    proof.prefix_len = 76;
    proof.clean_spans[0] = UploadCleanSpan::new(101, 520);
    proof.span_count = 1;
    proof.prefix_has_layers = true;

    let check = |p: &UploadPrefixProof, e: &PrefixEnv, insts: &[Instance], full: bool| {
        validate_prefix_proof_with_mode(
            Some(p),
            true,
            Some((&held, Some(7))),
            Some(&stamp),
            e,
            Some(&scopes),
            insts,
            full,
        )
    };

    // 1. Admits interior span with same length in both strict and release modes + telemetry sum.
    let rel = check(&proof, &env, &live, false);
    assert_eq!(
        rel,
        PrefixDecision::Admitted {
            prefix_len: 76,
            suffix_len: 0,
            clean_spans: proof.clean_spans,
            span_count: 1,
            guard_compared: 6,
        }
    );
    let mut uploads = Uploads::default();
    uploads.record_prefix_upload_stats(rel, live.len(), 40, 1, 2, 26);
    assert_eq!(uploads.prefix_stats.prefix_hits, 1);
    assert_eq!(uploads.prefix_stats.skipped_prefix_instances, 76 + 419);
    assert_eq!(
        uploads.prefix_stats.skipped_prefix_bytes,
        (76 + 419) * std::mem::size_of::<Instance>() as u64
    );

    // 2. Admits interior span even when `new_len != base_len` (growing tail, suffix_len == 0)!
    let mut grown = live.clone();
    grown.push(rect_inst(10.0, 20.0, 0.5));
    assert!(matches!(
        check(&proof, &env, &grown, true),
        PrefixDecision::Admitted {
            prefix_len: 76,
            suffix_len: 0,
            span_count: 1,
            ..
        }
    ));

    // 3. Admits interior-only proof (`prefix_len == 0, suffix_len == 0, span_count == 1`).
    let mut interior_only = proof;
    interior_only.prefix_len = 0;
    assert!(interior_only.has_clean_ranges());
    assert!(matches!(
        check(&interior_only, &env, &grown, false),
        PrefixDecision::Admitted {
            prefix_len: 0,
            suffix_len: 0,
            span_count: 1,
            guard_compared: 3,
            ..
        }
    ));

    // 4. Rejects invalid bounds: unsorted, overlapping, empty, out-of-range, span_count > MAX_UPLOAD_CLEAN_SPANS.
    let make_spans = |items: &[UploadCleanSpan]| {
        let mut arr = [UploadCleanSpan::EMPTY; MAX_UPLOAD_CLEAN_SPANS];
        for (dst, &src) in arr.iter_mut().zip(items) {
            *dst = src;
        }
        arr
    };
    let bad_spans: &[(u8, [UploadCleanSpan; MAX_UPLOAD_CLEAN_SPANS])] = &[
        (
            MAX_UPLOAD_CLEAN_SPANS as u8 + 1,
            make_spans(&[UploadCleanSpan::new(101, 200)]),
        ),
        (1, make_spans(&[UploadCleanSpan::new(101, 101)])),
        (1, make_spans(&[UploadCleanSpan::new(50, 200)])),
        (
            2,
            make_spans(&[
                UploadCleanSpan::new(101, 250),
                UploadCleanSpan::new(240, 400),
            ]),
        ),
        (1, make_spans(&[UploadCleanSpan::new(101, 700)])),
    ];
    for &(cnt, sp) in bad_spans {
        let mut bad = proof;
        bad.span_count = cnt;
        bad.clean_spans = sp;
        assert_eq!(
            check(&bad, &env, &live, true),
            PrefixDecision::Rejected {
                reason: RejectReason::StreamOrPaintMismatch,
                guard_compared: 0,
            }
        );
    }

    // 5. Rejects custom draw overlapping an interior span, layer straddling span, and dirty-gap effect.
    let mut custom_env = env;
    custom_env.first_custom_layer_draw = 150;
    custom_env.last_custom_layer_draw_end = 160;
    assert_eq!(
        check(&proof, &custom_env, &live, true),
        PrefixDecision::Rejected {
            reason: RejectReason::SurfaceOrEnvChanged,
            guard_compared: 0,
        }
    );

    let mut straddle = proof;
    straddle.clean_spans[0] = UploadCleanSpan::new(220, 520); // starts inside layer 200..=260
    assert_eq!(
        check(&straddle, &env, &live, true),
        PrefixDecision::Rejected {
            reason: RejectReason::LayerOrEffectActive,
            guard_compared: 0,
        }
    );

    for bad_kind in [KIND_EFFECT, KIND_BACKDROP_BLUR] {
        let mut with_fx = live.clone();
        with_fx[80].params[1] = bad_kind; // inside dirty gap [76..101)
        assert_eq!(
            check(&proof, &env, &with_fx, true),
            PrefixDecision::Rejected {
                reason: RejectReason::LayerOrEffectActive,
                guard_compared: 0,
            }
        );
    }

    // 6. Sentinel mismatch at start (101), midpoint (310), and end - 1 (519) fails closed and
    //    records `prefix_fallbacks` + `reject_reasons.guard_mismatch`.
    let sp = proof.clean_spans[0];
    for bad_idx in [
        sp.start as usize,
        (sp.start as usize) + sp.len() / 2,
        sp.end as usize - 1,
    ] {
        let mut drifted = live.clone();
        drifted[bad_idx].fill[2] = 0.99;
        let (ok, cmp) = check_release_span_guard(&drifted, &held, sp);
        assert!(!ok && (1..=3).contains(&cmp));
        let dec = check(&proof, &env, &drifted, false);
        assert!(matches!(
            dec,
            PrefixDecision::Rejected {
                reason: RejectReason::GuardMismatch,
                ..
            }
        ));
        let mut u = Uploads::default();
        u.record_prefix_upload_stats(dec, drifted.len(), drifted.len() as u64, 1, 1, 1);
        assert_eq!(u.prefix_stats.prefix_fallbacks, 1);
        assert_eq!(u.prefix_stats.reject_reasons.guard_mismatch, 1);
        assert_eq!(u.prefix_stats.skipped_prefix_instances, 0);
    }
}

#[test]
fn validate_clean_spans_admits_16_spans_and_balanced_interior_layer_descent() {
    let dev = DeviceKey::next();
    let mut held = make_scene(1024);
    // Outer balanced layer wrapping [10..990] with 16 disjoint 32-instance clean spans inside it.
    held[10].params[1] = KIND_LAYER;
    held[990].params[1] = KIND_LAYER_END;
    let scopes = [(10u32, 990u32)];

    let mut live = held.clone();
    live[20].fill[0] = 0.91;
    let (mut stamp, mut env, mut proof) = base_fixture(dev, held.len());
    stamp.nonlayered = false;
    env.baseline_nonlayered = false;
    proof.prefix_len = 0;
    proof.prefix_has_layers = true;
    proof.span_count = MAX_UPLOAD_CLEAN_SPANS as u8;
    for k in 0..MAX_UPLOAD_CLEAN_SPANS {
        let s = (32 + k * 56) as u32;
        proof.clean_spans[k] = UploadCleanSpan::new(s, s + 32);
    }

    let check = |p: &UploadPrefixProof, insts: &[Instance], full: bool| {
        validate_prefix_proof_with_mode(
            Some(p),
            true,
            Some((&held, Some(7))),
            Some(&stamp),
            &env,
            Some(&scopes),
            insts,
            full,
        )
    };

    // Admits all 16 spans strictly inside the balanced top-level layer (10..=990).
    assert!(matches!(
        check(&proof, &live, true),
        PrefixDecision::Admitted {
            prefix_len: 0,
            suffix_len: 0,
            span_count: 16,
            ..
        }
    ));

    // Rejects when `prefix_has_layers` is false for a span inside a layer scope.
    let mut missing_flag = proof;
    missing_flag.prefix_has_layers = false;
    assert_eq!(
        check(&missing_flag, &live, true),
        PrefixDecision::Rejected {
            reason: RejectReason::LayerOrEffectActive,
            guard_compared: 0,
        }
    );

    // Rejects when the outer opening `Kind::Layer` was removed in the live stream (unbalanced).
    let mut unbalanced = live.clone();
    unbalanced[10].params[1] = KIND_RECT;
    assert_eq!(
        check(&proof, &unbalanced, true),
        PrefixDecision::Rejected {
            reason: RejectReason::LayerOrEffectActive,
            guard_compared: 0,
        }
    );

    // Rejects a span straddling the closing `Kind::LayerEnd` at 990.
    let mut straddle = proof;
    straddle.span_count = 1;
    straddle.clean_spans[0] = UploadCleanSpan::new(900, 1000);
    assert_eq!(
        check(&straddle, &live, true),
        PrefixDecision::Rejected {
            reason: RejectReason::LayerOrEffectActive,
            guard_compared: 0,
        }
    );

    // Rejects an interior span carrying an unclosed nested `Kind::Layer` even when its matching
    // `Kind::LayerEnd` was removed in a later dirty gap (leaving outer depth balanced at 0).
    let mut nested_held = held.clone();
    nested_held[40].params[1] = KIND_LAYER;
    nested_held[75].params[1] = KIND_LAYER_END;
    let mut nested_live = nested_held.clone();
    nested_live[75].params[1] = KIND_RECT; // closing marker removed in dirty gap!
    let mut nested_proof = proof;
    nested_proof.span_count = 1;
    nested_proof.clean_spans[0] = UploadCleanSpan::new(32, 64);
    assert_eq!(
        validate_prefix_proof_with_mode(
            Some(&nested_proof),
            true,
            Some((&nested_held, Some(7))),
            Some(&stamp),
            &env,
            Some(&scopes),
            &nested_live,
            false,
        ),
        PrefixDecision::Rejected {
            reason: RejectReason::LayerOrEffectActive,
            guard_compared: 0,
        }
    );
}

#[test]
fn validate_prefix_admits_atlas_page_growth_without_reset_and_rejects_shrink_or_rebind() {
    let dev = DeviceKey::next();
    let held = make_scene(256);
    let mut live = held.clone();
    live[200].fill[0] = 0.91;
    let (stamp, env, mut proof) = base_fixture(dev, held.len());
    proof.prefix_len = 128;

    // Appending new secondary glyph atlas pages (`atlas_page_count > stamp.atlas_page_count`)
    // with preserved generations admits cleanly in both strict and release modes.
    let mut grown_atlas = env;
    grown_atlas.atlas_page_count = stamp.atlas_page_count + 2;
    assert_eq!(
        validate_prefix_proof_with_mode(
            Some(&proof),
            true,
            Some((&held, Some(7))),
            Some(&stamp),
            &grown_atlas,
            None,
            &live,
            true,
        ),
        PrefixDecision::Admitted {
            prefix_len: 128,
            suffix_len: 0,
            clean_spans: proof.clean_spans,
            span_count: 0,
            guard_compared: 0,
        }
    );

    // Real page shrink, reset, structural bump, rebind, or LCD/emit-key change still rejects.
    for mutate in [
        |e: &mut PrefixEnv| e.atlas_page_count = 0,
        |e: &mut PrefixEnv| e.atlas_reset_or_rebound = true,
        |e: &mut PrefixEnv| e.atlas_structural_gen_before += 1,
        |e: &mut PrefixEnv| e.atlas_resets += 1,
        |e: &mut PrefixEnv| e.atlas_binding_gen += 1,
        |e: &mut PrefixEnv| e.lcd_frame = true,
    ] {
        let mut bad = grown_atlas;
        mutate(&mut bad);
        assert_eq!(
            validate_prefix_proof_with_mode(
                Some(&proof),
                true,
                Some((&held, Some(7))),
                Some(&stamp),
                &bad,
                None,
                &live,
                true,
            ),
            PrefixDecision::Rejected {
                reason: RejectReason::AtlasEpochChanged,
                guard_compared: 0,
            }
        );
    }
}

#[test]
fn validate_prefix_admits_depth_zero_spans_disjoint_from_custom_draws_and_effectful_scopes() {
    use super::super::super::block_hash::{DiffOutcome, classify_shadow_span_counted};
    use super::super::{
        PrefixExclusionRanges, PrefixScopeContext, validate_prefix_proof_with_mode_and_context,
    };

    let dev = DeviceKey::next();
    let mut held = make_scene(640);
    // Two effectful/custom top-level layer scopes: 16..=48 (with Effect) and 540..=580 (with BackdropBlur).
    held[16].params[1] = KIND_LAYER;
    held[30].params[1] = KIND_EFFECT;
    held[48].params[1] = KIND_LAYER_END;
    held[540].params[1] = KIND_LAYER;
    held[560].params[1] = KIND_BACKDROP_BLUR;
    held[580].params[1] = KIND_LAYER_END;
    let scopes = [(16u32, 48u32), (540u32, 580u32)];

    let mut live = held.clone();
    live[24].fill[0] = 0.85; // modified inside top scope 16..=48
    live[555].fill[1] = 0.75; // modified inside bottom scope 540..=580

    let (mut stamp, mut env, mut proof) = base_fixture(dev, held.len());
    stamp.nonlayered = false;
    stamp.has_effect_or_backdrop = true;
    env.baseline_nonlayered = false;
    env.baseline_has_effect_or_backdrop = true;
    // Hull spans 16..581 (would blanket-reject interior span 100..500 without exact ranges).
    env.first_custom_layer_draw = 16;
    env.last_custom_layer_draw_end = 581;
    proof.prefix_len = 12;
    proof.suffix_len = 40; // [600..640)
    proof.clean_spans[0] = UploadCleanSpan::new(100, 500);
    proof.span_count = 1;
    proof.prefix_has_layers = false;

    let mut custom_ex = PrefixExclusionRanges::EMPTY;
    custom_ex.push(540, 581);
    custom_ex.push(16, 49);
    custom_ex.finalize();
    let mut fx_ex = PrefixExclusionRanges::EMPTY;
    fx_ex.push(16, 49);
    fx_ex.push(540, 581);
    fx_ex.finalize();
    let ctx = PrefixScopeContext {
        custom_ranges: custom_ex.as_exact_slice(),
        effect_ranges: fx_ex.as_exact_slice(),
        baseline_layer_free: false,
    };

    // 1. Admits all three depth-0 clean ranges strictly outside both custom/effectful scopes.
    assert_eq!(
        validate_prefix_proof_with_mode_and_context(
            Some(&proof),
            true,
            Some((&held, Some(7))),
            Some(&stamp),
            &env,
            Some(&scopes),
            Some(&ctx),
            &live,
            false,
        ),
        PrefixDecision::Admitted {
            prefix_len: 12,
            suffix_len: 40,
            clean_spans: proof.clean_spans,
            span_count: 1,
            guard_compared: 9,
        }
    );
    assert!(matches!(
        validate_prefix_proof_with_mode_and_context(
            Some(&proof),
            true,
            Some((&held, Some(7))),
            Some(&stamp),
            &env,
            Some(&scopes),
            Some(&ctx),
            &live,
            true,
        ),
        PrefixDecision::Admitted {
            prefix_len: 12,
            suffix_len: 40,
            span_count: 1,
            guard_compared: 0,
            ..
        }
    ));

    // 2. Rejects any clean span overlapping either custom draw or effectful scope.
    let mut overlap = proof;
    overlap.clean_spans[0] = UploadCleanSpan::new(40, 500);
    assert_eq!(
        validate_prefix_proof_with_mode_and_context(
            Some(&overlap),
            true,
            Some((&held, Some(7))),
            Some(&stamp),
            &env,
            Some(&scopes),
            Some(&ctx),
            &live,
            true,
        ),
        PrefixDecision::Rejected {
            reason: RejectReason::SurfaceOrEnvChanged,
            guard_compared: 0,
        }
    );

    // 3. Release 3-point sentinel still fails closed on drift inside the admitted depth-0 span.
    let mut drifted = live.clone();
    drifted[300].fill[2] = 0.99;
    assert!(matches!(
        validate_prefix_proof_with_mode_and_context(
            Some(&proof),
            true,
            Some((&held, Some(7))),
            Some(&stamp),
            &env,
            Some(&scopes),
            Some(&ctx),
            &drifted,
            false,
        ),
        PrefixDecision::Rejected {
            reason: RejectReason::GuardMismatch,
            ..
        }
    ));

    // 4. `classify_shadow_span_counted` skips 128 B `same()` comparisons when occlusion is
    //    already invalidated and `scopes` is empty, while still detecting layer records and early-exiting.
    let a = make_scene(64);
    let mut b = a.clone();
    b[20].rect[0] += 4.0;
    let mut out = DiffOutcome {
        invalidate_occlusion: true,
        ..DiffOutcome::default()
    };
    let mut compared = 0u64;
    let scan = classify_shadow_span_counted(&a, &b, 0..64, &[], &mut out, &mut compared);
    assert_eq!(
        compared, 0,
        "empty scopes + invalidated occlusion must skip 128 B same() compares"
    );
    assert!(!out.rebatch && !out.layer_structure_changed && !out.layers_touched);
    assert_eq!(
        scan,
        super::super::super::image_fast::SpanImageScan::ProvenNone
    );

    // Introducing a Layer record in empty-scopes span still triggers `layers_touched` & early exit.
    let mut c = a.clone();
    c[10].params[1] = KIND_LAYER;
    let mut out2 = DiffOutcome {
        invalidate_occlusion: true,
        ..DiffOutcome::default()
    };
    let mut cmp2 = 0u64;
    let scan2 = classify_shadow_span_counted(&a, &c, 0..64, &[], &mut out2, &mut cmp2);
    assert_eq!(cmp2, 1, "only the Layer slot should run same()");
    assert!(out2.rebatch && out2.layer_structure_changed && out2.layers_touched);
    assert_eq!(
        scan2,
        super::super::super::image_fast::SpanImageScan::Prefix {
            scanned: 11,
            bounds: None,
        }
    );
}

#[test]
fn single_pass_batch_tables_tail_matches_full_rebuild_and_incremental_resume() {
    use super::super::super::surfaces::{batch_tables, batch_tables_from};
    use crate::{KIND_GLYPH, KIND_IMAGE, LayerSpec};

    let mut mixed = make_scene(96);
    mixed[5] = Instance {
        params: [1.0, KIND_IMAGE, 0.0, 0.0],
        ..rect_inst(10.0, 0.0, 0.2)
    };
    mixed[20] = Instance {
        params: [0.0, KIND_GLYPH, 2.0, 1.0],
        ..rect_inst(20.0, 0.0, 0.2)
    };
    mixed[40] = Instance::begin_layer([0.0, 0.0, 64.0, 64.0], NO_CLIP, LayerSpec::default());
    mixed[45] = Instance {
        params: [0.0, KIND_EFFECT, 0.0, 1.0],
        ..rect_inst(30.0, 0.0, 0.2)
    };
    mixed[50] = Instance::end_layer();

    let (mut kinds_full, mut batches_full, mut fx_full, mut fl_full) =
        (Vec::new(), Vec::new(), Vec::new(), None);
    batch_tables(
        &mut kinds_full,
        &mut batches_full,
        &mut fx_full,
        &mut fl_full,
        &mixed,
    );
    assert_eq!(kinds_full.len(), mixed.len());
    assert_eq!(fl_full, Some(40));
    assert_eq!(fx_full.len(), 1);
    assert_eq!(fx_full[0].0, 45);

    let (mut kinds_inc, mut batches_inc, mut fx_inc, mut fl_inc) = (
        kinds_full.clone(),
        batches_full.clone(),
        fx_full.clone(),
        fl_full,
    );
    mixed[45].fill[0] = 0.5;
    mixed[60] = Instance {
        params: [2.0, KIND_IMAGE, 0.0, 0.0],
        ..rect_inst(40.0, 0.0, 0.2)
    };
    assert!(batch_tables_from(
        &mut kinds_inc,
        &mut batches_inc,
        &mut fx_inc,
        &mut fl_inc,
        45,
        mixed.len(),
        &mixed,
    ));
    batch_tables(
        &mut kinds_full,
        &mut batches_full,
        &mut fx_full,
        &mut fl_full,
        &mixed,
    );
    assert_eq!(kinds_inc, kinds_full);
    assert_eq!(batches_inc, batches_full);
    assert_eq!(fl_inc, fl_full);
    assert_eq!(fx_inc.len(), fx_full.len());
    assert_eq!(fx_inc[0].0, fx_full[0].0);
    assert!(same(&[fx_inc[0].1], &[fx_full[0].1]));
}

#[test]
fn verify_damage_skip_ranges_preserves_spans_drops_on_len_change_and_fails_closed() {
    use super::super::verify_damage_skip_ranges;

    let held = make_scene(640);
    let mut live = held.clone();
    for idx in (40..64).chain(280..320).chain(500..540) {
        live[idx].fill[0] = 0.9;
    }
    let (stamp, _env, mut proof) = base_fixture(DeviceKey::next(), held.len());
    proof.strict_verify = false;
    proof.prefix_len = 40;
    proof.clean_spans[0] = UploadCleanSpan::new(64, 280);
    proof.clean_spans[1] = UploadCleanSpan::new(320, 500);
    proof.span_count = 2;
    proof.suffix_len = 100;

    let expected = [
        UploadCleanSpan::new(0, 40),
        UploadCleanSpan::new(64, 280),
        UploadCleanSpan::new(320, 500),
        UploadCleanSpan::new(540, 640),
    ];
    for full in [false, true] {
        let got = verify_damage_skip_ranges(Some(proof), Some((&held, Some(7))), Some(&stamp), &live, full);
        assert_eq!(got.as_slice(), &expected, "same-len full={full}");
    }

    // Zero-prefix proof still preserves certified interior spans and suffix.
    let mut no_prefix = proof;
    no_prefix.prefix_len = 0;
    assert_eq!(
        verify_damage_skip_ranges(Some(no_prefix), Some((&held, Some(7))), Some(&stamp), &live, true).as_slice(),
        &expected[1..],
    );

    // Adjacent prefix + interior + suffix coalesce into one normalized span.
    let mut coalesced = proof;
    coalesced.prefix_len = 64;
    coalesced.clean_spans[0] = UploadCleanSpan::new(64, 540);
    coalesced.span_count = 1;
    assert_eq!(
        verify_damage_skip_ranges(Some(coalesced), Some((&held, Some(7))), Some(&stamp), &held, true).as_slice(),
        &[UploadCleanSpan::new(0, 640)],
    );

    // Unequal length (grown and shrunk) drops interior spans and suffix, retaining only prefix.
    let mut grown = live.clone();
    grown.push(rect_inst(0.0, 0.0, 0.5));
    for slice in [&grown[..], &live[..600]] {
        assert_eq!(
            verify_damage_skip_ranges(Some(proof), Some((&held, Some(7))), Some(&stamp), slice, true).as_slice(),
            &[UploadCleanSpan::new(0, 40)],
        );
        assert_eq!(
            verify_damage_skip_ranges(Some(no_prefix), Some((&held, Some(7))), Some(&stamp), slice, true),
            UploadCleanSpans::EMPTY,
        );
    }

    // Release 3-point sentinel guards fail closed to EMPTY on mismatch in prefix, interior, or suffix.
    for &bad_idx in &[0usize, 20, 39, 64, 172, 279, 540, 590, 639] {
        let mut corrupted = live.clone();
        corrupted[bad_idx].fill[2] += 0.25;
        assert_eq!(
            verify_damage_skip_ranges(Some(proof), Some((&held, Some(7))), Some(&stamp), &corrupted, false),
            UploadCleanSpans::EMPTY,
            "release guard must fail closed at index {bad_idx}",
        );
    }

    // Missing shadow/proof/stamp, mismatched metadata, or overlapping/unsorted spans fail closed.
    assert_eq!(verify_damage_skip_ranges(None, Some((&held, Some(7))), Some(&stamp), &live, true), UploadCleanSpans::EMPTY);
    assert_eq!(verify_damage_skip_ranges(Some(proof), None, Some(&stamp), &live, true), UploadCleanSpans::EMPTY);
    assert_eq!(verify_damage_skip_ranges(Some(proof), Some((&held, Some(7))), None, &live, true), UploadCleanSpans::EMPTY);
    let mutations: [fn(&mut UploadPrefixProof); 7] = [
        |p| p.base_paint += 1,
        |p| p.base_stream_gen = 0,
        |p| p.base_stream_gen += 1,
        |p| p.scale_bits ^= 1,
        |p| p.paint_vp_bits[0] ^= 1,
        |p| p.text_emit_key ^= 1,
        |p| p.clean_spans[1] = UploadCleanSpan::new(270, 500),
    ];
    for (k, mutate) in mutations.iter().enumerate() {
        let mut bad = proof;
        mutate(&mut bad);
        assert_eq!(
            verify_damage_skip_ranges(Some(bad), Some((&held, Some(7))), Some(&stamp), &live, true),
            UploadCleanSpans::EMPTY,
            "mutation {k} must fail closed",
        );
    }
}

#[test]
#[should_panic(expected = "verified upload clean_span mismatch")]
fn verify_damage_skip_ranges_strict_panics_on_interior_span_mismatch() {
    use super::super::verify_damage_skip_ranges;

    let held = make_scene(256);
    let mut live = held.clone();
    live[100].fill[0] = 0.99;
    let (stamp, _env, mut proof) = base_fixture(DeviceKey::next(), held.len());
    proof.prefix_len = 16;
    proof.clean_spans[0] = UploadCleanSpan::new(32, 200);
    proof.span_count = 1;
    let _ = verify_damage_skip_ranges(Some(proof), Some((&held, Some(7))), Some(&stamp), &live, true);
}

#[test]
fn check_release_boundary_guard_and_range_guard_fail_closed_when_out_of_bounds() {
    use super::{check_release_boundary_guard, check_release_range_guard, check_release_suffix_guard};

    let inst = rect_inst(0.0, 0.0, 0.25);

    assert_eq!(check_release_boundary_guard(&[], &[], 0), (true, 0));
    assert_eq!(check_release_boundary_guard(&[], &[], 1), (false, 0));
    assert_eq!(check_release_boundary_guard(&[inst], &[], 1), (false, 0));
    assert_eq!(check_release_boundary_guard(&[], &[inst], 1), (false, 0));
    assert_eq!(check_release_boundary_guard(&[inst], &[inst], 2), (false, 0));
    assert_eq!(check_release_boundary_guard(&[inst], &[inst], 1), (true, 1));
    assert_eq!(check_release_range_guard(&[inst], &[inst], usize::MAX, 1), (false, 0));
    assert_eq!(check_release_suffix_guard(&[], &[], 1), (false, 0));
    assert_eq!(check_release_span_guard(&[], &[], UploadCleanSpan::new(0, 1)), (false, 0));
}
