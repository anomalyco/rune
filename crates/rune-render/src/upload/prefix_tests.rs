//! Pure unit tests for `diff_shadow_with` prefix-skip equivalence and `validate_prefix_proof`
//! fail-closed rejection across every `RejectReason`.

#![forbid(unsafe_code)]

use bytemuck::Zeroable;

use crate::{
    DeviceKey, Instance, KIND_BACKDROP_BLUR, KIND_EFFECT, KIND_GLYPH, KIND_IMAGE, KIND_LAYER,
    KIND_LAYER_END, KIND_RECT, NO_CLIP,
};

use super::Uploads;
use super::block_hash::{BLOCK, diff_shadow_with, same};
use super::prefix::{
    PrefixDecision, PrefixEnv, RejectReason, ShadowPrefixStamp, UploadPrefixProof,
    check_release_boundary_guard, next_patched_stream_gen, prefix_at_layer_depth_zero,
    tail_layers_valid, validate_prefix_proof_with_mode,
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

fn base_stamp(
    device_key: DeviceKey,
    len: usize,
) -> (ShadowPrefixStamp, PrefixEnv, UploadPrefixProof) {
    let vp_bits = [800.0f32.to_bits(), 600.0f32.to_bits()];
    let srgb_mode = (true, true, [0.0f32.to_bits(), 0.0f32.to_bits()]);
    let stamp = ShadowPrefixStamp {
        device_key,
        buffer_gen: 3,
        buffer_size: (512 * std::mem::size_of::<Instance>()) as u64,
        buffer_capacity: 512,
        stream_gen: 11,
        atlas_resets: 2,
        atlas_binding_gen: 5,
        atlas_page_count: 1,
        atlas_content_gen: 9,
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
        atlas_gen_before: 9,
        atlas_resets: 2,
        atlas_binding_gen: 5,
        atlas_page_count: 1,
        lcd_frame: false,
        image_epoch: 4,
        target_viewport: (800, 600),
        srgb_mode,
        has_surfaces: false,
        first_custom_layer_draw: usize::MAX,
        baseline_nonlayered: true,
        baseline_has_effect_or_backdrop: false,
    };
    let proof = UploadPrefixProof {
        base_paint: 7,
        base_stream_gen: 11,
        base_len: len,
        next_stream_gen: 12,
        prefix_len: 192,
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
fn diff_shadow_with_prefix_matches_full_diff_across_block_alignments_and_length_changes() {
    let base = make_scene(5 * BLOCK + 19);
    let scopes = [(280u32, 310u32)];

    for &prefix in &[
        0usize,
        1,
        31,
        BLOCK - 1,
        BLOCK,
        BLOCK + 1,
        2 * BLOCK + 17,
        4 * BLOCK,
    ] {
        // Case A: tail mutation right at `prefix` and another separated block, same length.
        let mut next = base.clone();
        next[prefix].rect[0] += 3.0;
        next[4 * BLOCK + 5].params[2] = 2.0; // soft-edge blur invalidates occlusion
        next[290].fill[0] = 0.9; // touches layer scope

        let mut held_ref = base.clone();
        let mut spans_ref = Vec::new();
        let (out_ref, cmp_ref) = diff_shadow_with(
            &mut held_ref,
            &next,
            true,
            Some(&scopes),
            0,
            |start, slice| spans_ref.push((start, slice.to_vec())),
        );

        let mut held_fast = base.clone();
        let mut spans_fast = Vec::new();
        let (out_fast, cmp_fast) = diff_shadow_with(
            &mut held_fast,
            &next,
            true,
            Some(&scopes),
            prefix,
            |start, slice| spans_fast.push((start, slice.to_vec())),
        );

        assert_eq!(out_fast, out_ref, "DiffOutcome mismatch at prefix={prefix}");
        assert_eq!(
            spans_fast.len(),
            spans_ref.len(),
            "span count mismatch at prefix={prefix}"
        );
        for ((s0, a), (s1, b)) in spans_fast.iter().zip(&spans_ref) {
            assert_eq!(s0, s1, "span offset mismatch at prefix={prefix}");
            assert!(same(a, b), "span bytes mismatch at prefix={prefix}");
        }
        assert!(
            same(&held_fast, &held_ref),
            "updated shadow mismatch at prefix={prefix}"
        );
        if prefix >= BLOCK {
            assert!(
                cmp_fast < cmp_ref,
                "expected fewer comparisons for prefix={prefix}: fast={cmp_fast} ref={cmp_ref}"
            );
        }

        // Case B: stream grew past previous length with zero changes before `base.len()`.
        let mut grown = base.clone();
        grown.extend([rect_inst(12.0, 12.0, 0.8), rect_inst(28.0, 12.0, 0.7)]);
        let mut held_grow_ref = base.clone();
        let mut spans_grow_ref = Vec::new();
        let (out_grow_ref, _) =
            diff_shadow_with(&mut held_grow_ref, &grown, true, None, 0, |start, slice| {
                spans_grow_ref.push((start, slice.len()))
            });
        let mut held_grow_fast = base.clone();
        let mut spans_grow_fast = Vec::new();
        let (out_grow_fast, cmp_grow_fast) = diff_shadow_with(
            &mut held_grow_fast,
            &grown,
            true,
            None,
            base.len(),
            |start, slice| spans_grow_fast.push((start, slice.len())),
        );
        assert_eq!(out_grow_fast, out_grow_ref);
        assert_eq!(spans_grow_fast, spans_grow_ref);
        assert_eq!(spans_grow_fast, vec![(base.len(), 2)]);
        assert!(same(&held_grow_fast, &held_grow_ref));
        assert_eq!(
            cmp_grow_fast, 2,
            "skipping entire shared prefix compares only the 2 appended tail slots in write_shadow_span"
        );

        // Case C: stream shrank with unchanged prefix.
        let shrunk = &base[..4 * BLOCK + 3];
        let mut held_shr_ref = base.clone();
        let mut spans_shr_ref = Vec::new();
        let (out_shr_ref, _) =
            diff_shadow_with(&mut held_shr_ref, shrunk, true, None, 0, |start, slice| {
                spans_shr_ref.push((start, slice.len()))
            });
        let mut held_shr_fast = base.clone();
        let mut spans_shr_fast = Vec::new();
        let (out_shr_fast, _) = diff_shadow_with(
            &mut held_shr_fast,
            shrunk,
            true,
            None,
            prefix.min(shrunk.len()),
            |start, slice| spans_shr_fast.push((start, slice.len())),
        );
        assert_eq!(out_shr_fast, out_shr_ref);
        assert!(spans_shr_fast.is_empty());
        assert_eq!(held_shr_fast.len(), shrunk.len());
        assert!(same(&held_shr_fast, &held_shr_ref));
    }
}

#[test]
fn diff_shadow_with_detects_rebatch_across_glyph_and_image_pages_in_unskipped_tail() {
    let mut base = make_scene(3 * BLOCK);
    base[2 * BLOCK + 4] = Instance {
        params: [0.0, KIND_GLYPH, 0.0, 1.0],
        ..rect_inst(10.0, 10.0, 1.0)
    };
    base[2 * BLOCK + 9] = Instance {
        params: [0.0, KIND_IMAGE, 0.0, 1.0],
        ..rect_inst(20.0, 10.0, 1.0)
    };

    let mut next = base.clone();
    next[2 * BLOCK + 4].params[2] = 1.0; // glyph page 0 -> 1 triggers rebatch

    let mut held = base.clone();
    let (out, _) = diff_shadow_with(&mut held, &next, true, None, 2 * BLOCK, |_, _| {});
    assert!(out.rebatch, "glyph atlas page switch in tail must rebatch");
    assert_eq!(out.uploaded_spans, 1);
    assert_eq!(out.uploaded_instances, 1);
}

#[test]
fn validate_prefix_proof_fails_closed_on_every_invariant_violation() {
    let dev_a = DeviceKey::next();
    let dev_b = DeviceKey::next();
    let held = make_scene(256);
    let mut live = held.clone();
    live[220].rect[1] += 4.0;

    let (stamp, env, proof) = base_stamp(dev_a, held.len());

    // Happy path admits `prefix_len == 192`.
    assert_eq!(
        validate_prefix_proof_with_mode(
            Some(&proof),
            true,
            Some((&held, Some(7))),
            Some(&stamp),
            &env,
            None,
            &live,
            true,
        ),
        PrefixDecision::Admitted {
            prefix_len: 192,
            guard_compared: 0,
        }
    );

    // 1. Non-UI upload or missing shadow baseline.
    assert_eq!(
        validate_prefix_proof_with_mode(
            Some(&proof),
            false,
            Some((&held, Some(7))),
            Some(&stamp),
            &env,
            None,
            &live,
            true,
        ),
        PrefixDecision::Rejected {
            reason: RejectReason::NoShadowBaseline,
            guard_compared: 0,
        }
    );
    assert_eq!(
        validate_prefix_proof_with_mode(
            Some(&proof),
            true,
            None,
            Some(&stamp),
            &env,
            None,
            &live,
            true
        ),
        PrefixDecision::Rejected {
            reason: RejectReason::NoShadowBaseline,
            guard_compared: 0,
        }
    );

    // 2. Device change, buffer_gen bump, buffer reallocation, staging loss, unsubmitted flush.
    let mut bad_env = env;
    bad_env.device_key = dev_b;
    assert_eq!(
        validate_prefix_proof_with_mode(
            Some(&proof),
            true,
            Some((&held, Some(7))),
            Some(&stamp),
            &bad_env,
            None,
            &live,
            true,
        ),
        PrefixDecision::Rejected {
            reason: RejectReason::DeviceOrBufferChanged,
            guard_compared: 0,
        }
    );
    for mutate in [
        |e: &mut PrefixEnv| e.buffer_gen += 1,
        |e: &mut PrefixEnv| e.buffer_reallocated = true,
        |e: &mut PrefixEnv| e.staging_lost = true,
        |e: &mut PrefixEnv| e.unsubmitted_flush = true,
        |e: &mut PrefixEnv| e.host_lost = true,
    ] {
        let mut e = env;
        mutate(&mut e);
        assert_eq!(
            validate_prefix_proof_with_mode(
                Some(&proof),
                true,
                Some((&held, Some(7))),
                Some(&stamp),
                &e,
                None,
                &live,
                true,
            ),
            PrefixDecision::Rejected {
                reason: RejectReason::DeviceOrBufferChanged,
                guard_compared: 0,
            }
        );
    }

    // 3. Stream / paint provenance mismatch.
    for mutate_proof in [
        |p: &mut UploadPrefixProof| p.base_paint += 1,
        |p: &mut UploadPrefixProof| p.base_stream_gen += 1,
        |p: &mut UploadPrefixProof| p.base_stream_gen = 0,
        |p: &mut UploadPrefixProof| p.base_len += 1,
        |p: &mut UploadPrefixProof| p.prefix_len = 300,
    ] {
        let mut p = proof;
        mutate_proof(&mut p);
        assert_eq!(
            validate_prefix_proof_with_mode(
                Some(&p),
                true,
                Some((&held, Some(7))),
                Some(&stamp),
                &env,
                None,
                &live,
                true,
            ),
            PrefixDecision::Rejected {
                reason: RejectReason::StreamOrPaintMismatch,
                guard_compared: 0,
            }
        );
    }

    // 4. Resize, scale, blend/precision, native surfaces, custom shaders.
    for mutate in [
        |e: &mut PrefixEnv| e.target_viewport = (1024, 600),
        |e: &mut PrefixEnv| e.srgb_mode.0 = !e.srgb_mode.0,
        |e: &mut PrefixEnv| e.has_surfaces = true,
        |e: &mut PrefixEnv| e.first_custom_layer_draw = 0,
    ] {
        let mut e = env;
        mutate(&mut e);
        assert_eq!(
            validate_prefix_proof_with_mode(
                Some(&proof),
                true,
                Some((&held, Some(7))),
                Some(&stamp),
                &e,
                None,
                &live,
                true,
            ),
            PrefixDecision::Rejected {
                reason: RejectReason::SurfaceOrEnvChanged,
                guard_compared: 0,
            }
        );
    }
    let mut bad_scale = proof;
    bad_scale.scale_bits = 1.5f32.to_bits();
    assert_eq!(
        validate_prefix_proof_with_mode(
            Some(&bad_scale),
            true,
            Some((&held, Some(7))),
            Some(&stamp),
            &env,
            None,
            &live,
            true,
        ),
        PrefixDecision::Rejected {
            reason: RejectReason::SurfaceOrEnvChanged,
            guard_compared: 0,
        }
    );

    // 5. Glyph atlas & image atlas epoch bumps.
    for mutate in [
        |e: &mut PrefixEnv| e.atlas_reset_or_rebound = true,
        |e: &mut PrefixEnv| e.atlas_gen_before += 1,
        |e: &mut PrefixEnv| e.atlas_resets += 1,
        |e: &mut PrefixEnv| e.atlas_binding_gen += 1,
        |e: &mut PrefixEnv| e.atlas_page_count += 1,
        |e: &mut PrefixEnv| e.lcd_frame = true,
    ] {
        let mut e = env;
        mutate(&mut e);
        assert_eq!(
            validate_prefix_proof_with_mode(
                Some(&proof),
                true,
                Some((&held, Some(7))),
                Some(&stamp),
                &e,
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
    let mut bad_img = env;
    bad_img.image_epoch += 1;
    assert_eq!(
        validate_prefix_proof_with_mode(
            Some(&proof),
            true,
            Some((&held, Some(7))),
            Some(&stamp),
            &bad_img,
            None,
            &live,
            true,
        ),
        PrefixDecision::Rejected {
            reason: RejectReason::ImageEpochChanged,
            guard_compared: 0,
        }
    );

    // 6. Layer / effect / backdrop-blur activation in baseline or tail.
    let mut layered_env = env;
    layered_env.baseline_nonlayered = false;
    assert_eq!(
        validate_prefix_proof_with_mode(
            Some(&proof),
            true,
            Some((&held, Some(7))),
            Some(&stamp),
            &layered_env,
            None,
            &live,
            true,
        ),
        PrefixDecision::Rejected {
            reason: RejectReason::LayerOrEffectActive,
            guard_compared: 0,
        }
    );
    for kind in [KIND_LAYER, KIND_LAYER_END, KIND_EFFECT, KIND_BACKDROP_BLUR] {
        let mut tail_layered = live.clone();
        tail_layered[200].params[1] = kind;
        assert_eq!(
            validate_prefix_proof_with_mode(
                Some(&proof),
                true,
                Some((&held, Some(7))),
                Some(&stamp),
                &env,
                None,
                &tail_layered,
                true,
            ),
            PrefixDecision::Rejected {
                reason: RejectReason::LayerOrEffectActive,
                guard_compared: 0,
            }
        );
    }

    // 7. Release boundary guard spot-check catches sentinel drift and records fallback stats.
    for bad_idx in [0usize, proof.prefix_len / 2, proof.prefix_len - 1] {
        let mut drifted = live.clone();
        drifted[bad_idx].fill[2] = 0.99;
        let (ok, guard_cmp) = check_release_boundary_guard(&drifted, &held, proof.prefix_len);
        assert!(!ok);
        assert!((1..=3).contains(&guard_cmp));
        let decision = validate_prefix_proof_with_mode(
            Some(&proof),
            true,
            Some((&held, Some(7))),
            Some(&stamp),
            &env,
            None,
            &drifted,
            false,
        );
        assert!(matches!(
            decision,
            PrefixDecision::Rejected {
                reason: RejectReason::GuardMismatch,
                ..
            }
        ));
        let mut uploads = Uploads::default();
        uploads.record_prefix_upload_stats(decision, drifted.len(), 64, 1, 1, 1);
        assert_eq!(uploads.prefix_stats.prefix_fallbacks, 1);
        assert_eq!(uploads.prefix_stats.reject_reasons.guard_mismatch, 1);
        assert_eq!(uploads.prefix_stats.skipped_prefix_instances, 0);
        assert_eq!(uploads.prefix_stats.scanned_instances, drifted.len() as u64);
    }
}

#[test]
#[should_panic(expected = "verified upload prefix mismatch at instance 77/192")]
fn strict_prefix_verification_panics_with_exact_offending_index() {
    let dev = DeviceKey::next();
    let held = make_scene(256);
    let mut corrupted = held.clone();
    corrupted[77].rect[2] += 1.0; // interior non-sentinel index
    let (stamp, env, proof) = base_stamp(dev, held.len());
    let _ = validate_prefix_proof_with_mode(
        Some(&proof),
        true,
        Some((&held, Some(7))),
        Some(&stamp),
        &env,
        None,
        &corrupted,
        true,
    );
}

#[test]
fn validate_prefix_proof_admits_balanced_layered_prefixes_and_rejects_half_open_or_custom() {
    let dev = DeviceKey::next();
    let mut held = make_scene(256);
    // Balanced top-level layer inside [0..192) at 16..=48, and a second layer in tail at 200..=230.
    held[16].params[1] = KIND_LAYER;
    held[48].params[1] = KIND_LAYER_END;
    held[200].params[1] = KIND_LAYER;
    held[230].params[1] = KIND_LAYER_END;
    let scopes = [(16u32, 48u32), (200u32, 230u32)];

    let mut live = held.clone();
    live[215].fill[0] = 0.95; // edit inside tail layer while [0..192) stays identical

    let (mut stamp, mut env, mut proof) = base_stamp(dev, held.len());
    stamp.nonlayered = false;
    env.baseline_nonlayered = false;
    proof.prefix_len = 192;
    proof.prefix_has_layers = true;

    // 1. Balanced prefix ending at layer depth 0 admits with both full assert and release guard.
    assert!(prefix_at_layer_depth_zero(&scopes, 0));
    assert!(prefix_at_layer_depth_zero(&scopes, 16));
    assert!(!prefix_at_layer_depth_zero(&scopes, 17));
    assert!(!prefix_at_layer_depth_zero(&scopes, 48));
    assert!(prefix_at_layer_depth_zero(&scopes, 49));
    assert!(prefix_at_layer_depth_zero(&scopes, 192));
    assert!(prefix_at_layer_depth_zero(&scopes, 200));
    assert!(!prefix_at_layer_depth_zero(&scopes, 201));
    assert!(!prefix_at_layer_depth_zero(&scopes, 230));
    assert!(prefix_at_layer_depth_zero(&scopes, 231));
    assert!(tail_layers_valid(&live[192..]));

    assert_eq!(
        validate_prefix_proof_with_mode(
            Some(&proof),
            true,
            Some((&held, Some(7))),
            Some(&stamp),
            &env,
            Some(&scopes),
            &live,
            true,
        ),
        PrefixDecision::Admitted {
            prefix_len: 192,
            guard_compared: 0,
        }
    );
    assert_eq!(
        validate_prefix_proof_with_mode(
            Some(&proof),
            true,
            Some((&held, Some(7))),
            Some(&stamp),
            &env,
            Some(&scopes),
            &live,
            false,
        ),
        PrefixDecision::Admitted {
            prefix_len: 192,
            guard_compared: 3,
        }
    );

    // 2. Half-open layer straddling `prefix_len` fails closed to `LayerOrEffectActive`.
    for straddle in [17usize, 32, 48, 201, 230] {
        let mut bad_p = proof;
        bad_p.prefix_len = straddle;
        assert_eq!(
            validate_prefix_proof_with_mode(
                Some(&bad_p),
                true,
                Some((&held, Some(7))),
                Some(&stamp),
                &env,
                Some(&scopes),
                &live,
                true,
            ),
            PrefixDecision::Rejected {
                reason: RejectReason::LayerOrEffectActive,
                guard_compared: 0,
            },
            "straddling prefix_len={straddle} must reject"
        );
    }

    // 3. Missing `baseline_top_scopes` or claiming `prefix_has_layers = false` when a layer
    //    exists inside `[0..prefix_len)` fails closed.
    assert_eq!(
        validate_prefix_proof_with_mode(
            Some(&proof),
            true,
            Some((&held, Some(7))),
            Some(&stamp),
            &env,
            None,
            &live,
            true,
        ),
        PrefixDecision::Rejected {
            reason: RejectReason::LayerOrEffectActive,
            guard_compared: 0,
        }
    );
    let mut wrong_flag = proof;
    wrong_flag.prefix_has_layers = false;
    assert_eq!(
        validate_prefix_proof_with_mode(
            Some(&wrong_flag),
            true,
            Some((&held, Some(7))),
            Some(&stamp),
            &env,
            Some(&scopes),
            &live,
            true,
        ),
        PrefixDecision::Rejected {
            reason: RejectReason::LayerOrEffectActive,
            guard_compared: 0,
        }
    );

    // 4. Custom layer draw at `>= prefix_len` admits, while `< prefix_len` rejects.
    let mut tail_custom = env;
    tail_custom.first_custom_layer_draw = 200;
    assert_eq!(
        validate_prefix_proof_with_mode(
            Some(&proof),
            true,
            Some((&held, Some(7))),
            Some(&stamp),
            &tail_custom,
            Some(&scopes),
            &live,
            true,
        ),
        PrefixDecision::Admitted {
            prefix_len: 192,
            guard_compared: 0,
        }
    );
    let mut prefix_custom = env;
    prefix_custom.first_custom_layer_draw = 16;
    assert_eq!(
        validate_prefix_proof_with_mode(
            Some(&proof),
            true,
            Some((&held, Some(7))),
            Some(&stamp),
            &prefix_custom,
            Some(&scopes),
            &live,
            true,
        ),
        PrefixDecision::Rejected {
            reason: RejectReason::SurfaceOrEnvChanged,
            guard_compared: 0,
        }
    );

    // 5. Effect / BackdropBlur in baseline rejects fail-closed even with valid scopes.
    let mut fx_env = env;
    fx_env.baseline_has_effect_or_backdrop = true;
    assert_eq!(
        validate_prefix_proof_with_mode(
            Some(&proof),
            true,
            Some((&held, Some(7))),
            Some(&stamp),
            &fx_env,
            Some(&scopes),
            &live,
            true,
        ),
        PrefixDecision::Rejected {
            reason: RejectReason::LayerOrEffectActive,
            guard_compared: 0,
        }
    );

    // 6. Patched stream generations are monotonic, non-zero, and use the high bit space.
    let g1 = next_patched_stream_gen();
    let g2 = next_patched_stream_gen();
    assert_ne!(g1, 0);
    assert!(g2 > g1);
    assert_ne!(g1 & (1u64 << 63), 0);
}
