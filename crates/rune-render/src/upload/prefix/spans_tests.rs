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
