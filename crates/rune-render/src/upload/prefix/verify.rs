use super::{PrefixDecision, PrefixEnv, RejectReason, ShadowPrefixStamp, UploadPrefixProof};
use crate::upload::block_hash::same;
use crate::{Instance, Kind};

/// Returns `true` when the exclusive split boundary `prefix_len` lies outside every sorted,
/// disjoint inclusive `(begin, end)` top-level layer scope (top-level layer depth `0`).
#[inline]
pub fn prefix_at_layer_depth_zero(scopes: &[(u32, u32)], prefix_len: usize) -> bool {
    let p = u32::try_from(prefix_len).unwrap_or(u32::MAX);
    let pos = scopes.partition_point(|&(_, end)| end < p);
    scopes.get(pos).is_none_or(|&(begin, _)| begin >= p)
}

/// Returns `true` when `slice` contains no `Kind::Effect` or `Kind::BackdropBlur` and every
/// `Kind::Layer` / `Kind::LayerEnd` marker in `slice` is balanced (depth starts and ends at `0`,
/// never underflowing).
#[inline]
pub fn tail_layers_valid(slice: &[Instance]) -> bool {
    let mut depth = 0u32;
    for inst in slice {
        match inst.kind() {
            Some(Kind::Layer) => depth += 1,
            Some(Kind::LayerEnd) => {
                let Some(next) = depth.checked_sub(1) else {
                    return false;
                };
                depth = next;
            }
            Some(Kind::Effect | Kind::BackdropBlur) => return false,
            _ => {}
        }
    }
    depth == 0
}

#[cold]
#[inline(never)]
fn panic_prefix_shadow_mismatch(instances: &[Instance], held: &[Instance], prefix_len: usize) -> ! {
    let bad = (0..prefix_len)
        .find(|&idx| !same(&instances[idx..=idx], &held[idx..=idx]))
        .unwrap_or(0);
    panic!(
        "rune-render: verified upload prefix mismatch at instance {bad}/{prefix_len}: \
         live={:?} shadow={:?}",
        instances[bad], held[bad]
    );
}

/// Asserts that every single skipped instance in `[0..prefix_len)` is bit-for-bit identical to
/// `Baseline::Shadow`. Panics with the exact offending index if any word differs.
#[inline]
pub fn assert_prefix_matches_shadow(instances: &[Instance], held: &[Instance], prefix_len: usize) {
    if prefix_len > 0 && !same(&instances[..prefix_len], &held[..prefix_len]) {
        panic_prefix_shadow_mismatch(instances, held, prefix_len);
    }
}

/// Cheap `O(1)` release boundary spot-check (`0`, `prefix_len / 2`, `prefix_len - 1`) returning
/// `(all_matched, instances_compared)`.
#[inline]
pub fn check_release_boundary_guard(
    instances: &[Instance],
    held: &[Instance],
    prefix_len: usize,
) -> (bool, u64) {
    if prefix_len == 0 {
        return (true, 0);
    }
    let a = 0usize;
    let b = prefix_len / 2;
    let c = prefix_len - 1;
    let mut compared = 1u64;
    if !same(&instances[a..=a], &held[a..=a]) {
        return (false, compared);
    }
    if b != a {
        compared += 1;
        if !same(&instances[b..=b], &held[b..=b]) {
            return (false, compared);
        }
    }
    if c != a && c != b {
        compared += 1;
        if !same(&instances[c..=c], &held[c..=c]) {
            return (false, compared);
        }
    }
    (true, compared)
}

/// Validates `proof` fail-closed against `held`, `held_paint`, `shadow_stamp`, and `env`.
#[allow(clippy::too_many_arguments)]
#[inline]
pub fn validate_prefix_proof(
    proof: Option<&UploadPrefixProof>,
    is_ui: bool,
    shadow: Option<(&[Instance], Option<u64>)>,
    shadow_stamp: Option<&ShadowPrefixStamp>,
    env: &PrefixEnv,
    baseline_top_scopes: Option<&[(u32, u32)]>,
    instances: &[Instance],
    strict_check: bool,
) -> PrefixDecision {
    let full_assert =
        cfg!(debug_assertions) || strict_check || proof.is_some_and(|p| p.strict_verify);
    validate_prefix_proof_with_mode(
        proof,
        is_ui,
        shadow,
        shadow_stamp,
        env,
        baseline_top_scopes,
        instances,
        full_assert,
    )
}

/// Inner validation entry point parameterized over `full_assert` (`true` for debug/strict bit-exact
/// `[0..prefix_len)` assertion; `false` for the 3-point release boundary guard).
#[allow(clippy::too_many_arguments)]
pub fn validate_prefix_proof_with_mode(
    proof: Option<&UploadPrefixProof>,
    is_ui: bool,
    shadow: Option<(&[Instance], Option<u64>)>,
    shadow_stamp: Option<&ShadowPrefixStamp>,
    env: &PrefixEnv,
    baseline_top_scopes: Option<&[(u32, u32)]>,
    instances: &[Instance],
    full_assert: bool,
) -> PrefixDecision {
    let Some(proof) = proof else {
        return PrefixDecision::NoCandidate;
    };
    if proof.prefix_len == 0 {
        return PrefixDecision::NoCandidate;
    }
    if !is_ui {
        return PrefixDecision::Rejected {
            reason: RejectReason::NoShadowBaseline,
            guard_compared: 0,
        };
    }
    if env.buffer_reallocated || env.staging_lost || env.unsubmitted_flush || env.host_lost {
        return PrefixDecision::Rejected {
            reason: RejectReason::DeviceOrBufferChanged,
            guard_compared: 0,
        };
    }
    let (Some((held, held_paint)), Some(stamp)) = (shadow, shadow_stamp) else {
        return PrefixDecision::Rejected {
            reason: RejectReason::NoShadowBaseline,
            guard_compared: 0,
        };
    };
    if env.device_key != stamp.device_key
        || env.buffer_gen != stamp.buffer_gen
        || env.buffer_size != stamp.buffer_size
        || env.buffer_capacity != stamp.buffer_capacity
    {
        return PrefixDecision::Rejected {
            reason: RejectReason::DeviceOrBufferChanged,
            guard_compared: 0,
        };
    }
    if proof.base_stream_gen == 0
        || held_paint != Some(proof.base_paint)
        || stamp.stream_gen != proof.base_stream_gen
        || held.len() != proof.base_len
        || proof.prefix_len > instances.len().min(held.len())
    {
        return PrefixDecision::Rejected {
            reason: RejectReason::StreamOrPaintMismatch,
            guard_compared: 0,
        };
    }
    if env.target_viewport != stamp.target_viewport
        || proof.paint_vp_bits != stamp.paint_vp_bits
        || proof.scale_bits != stamp.scale_bits
        || env.srgb_mode != stamp.srgb_mode
        || env.has_surfaces
        || env.first_custom_layer_draw < proof.prefix_len
    {
        return PrefixDecision::Rejected {
            reason: RejectReason::SurfaceOrEnvChanged,
            guard_compared: 0,
        };
    }
    if env.atlas_reset_or_rebound
        || env.atlas_gen_before != stamp.atlas_content_gen
        || env.atlas_resets != stamp.atlas_resets
        || env.atlas_binding_gen != stamp.atlas_binding_gen
        || env.atlas_page_count != stamp.atlas_page_count
        || env.lcd_frame != stamp.lcd_frame
        || proof.text_emit_key != stamp.text_emit_key
    {
        return PrefixDecision::Rejected {
            reason: RejectReason::AtlasEpochChanged,
            guard_compared: 0,
        };
    }
    if env.image_epoch != stamp.image_epoch {
        return PrefixDecision::Rejected {
            reason: RejectReason::ImageEpochChanged,
            guard_compared: 0,
        };
    }
    let baseline_layered = !stamp.nonlayered || !env.baseline_nonlayered;
    let layer_ok = !stamp.has_effect_or_backdrop
        && !env.baseline_has_effect_or_backdrop
        && (!baseline_layered
            || baseline_top_scopes.is_some_and(|scopes| {
                !scopes.is_empty()
                    && prefix_at_layer_depth_zero(scopes, proof.prefix_len)
                    && (proof.prefix_has_layers
                        || scopes
                            .first()
                            .is_none_or(|&(begin, _)| (begin as usize) >= proof.prefix_len))
            }))
        && tail_layers_valid(&instances[proof.prefix_len..]);
    if !layer_ok {
        return PrefixDecision::Rejected {
            reason: RejectReason::LayerOrEffectActive,
            guard_compared: 0,
        };
    }
    if full_assert {
        assert_prefix_matches_shadow(instances, held, proof.prefix_len);
        return PrefixDecision::Admitted {
            prefix_len: proof.prefix_len,
            guard_compared: 0,
        };
    }
    let (ok, guard_compared) = check_release_boundary_guard(instances, held, proof.prefix_len);
    if !ok {
        return PrefixDecision::Rejected {
            reason: RejectReason::GuardMismatch,
            guard_compared,
        };
    }
    PrefixDecision::Admitted {
        prefix_len: proof.prefix_len,
        guard_compared,
    }
}
