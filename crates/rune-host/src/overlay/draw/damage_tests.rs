use rune_gpu::{Backend, CompositeAlphaMode};
use rune_render_core::damaged::RetainedDamagePolicy;

use super::{
    WindowsOverlayPartialGate, resolve_windows_overlay_present_rects,
    should_set_windows_overlay_present_rects, windows_overlay_retained_damage_policy,
};
use crate::render::KeptDraw;
use crate::window::damage::RectList;
use crate::window::surface::configure::should_prefer_dx12_flip_discard;

const ALL_POLICIES: [RetainedDamagePolicy; 5] = [
    RetainedDamagePolicy::Standard,
    RetainedDamagePolicy::Disabled,
    RetainedDamagePolicy::AppleTbdr,
    RetainedDamagePolicy::MobileTbdr,
    RetainedDamagePolicy::LowFillRateUma,
];

const ALL_ALPHA_MODES: [CompositeAlphaMode; 5] = [
    CompositeAlphaMode::Auto,
    CompositeAlphaMode::Opaque,
    CompositeAlphaMode::PreMultiplied,
    CompositeAlphaMode::PostMultiplied,
    CompositeAlphaMode::Inherit,
];

#[test]
fn flip_discard_stays_enabled_for_opaque_discrete_and_off_for_premultiplied() {
    for alpha in ALL_ALPHA_MODES {
        let expected = alpha != CompositeAlphaMode::PreMultiplied;
        assert_eq!(
            should_prefer_dx12_flip_discard(RetainedDamagePolicy::Disabled, alpha, false),
            expected,
            "alpha={alpha:?}"
        );
        // Forcing whole frames restores FLIP_DISCARD on discrete GPUs even for premultiplied.
        assert!(
            should_prefer_dx12_flip_discard(RetainedDamagePolicy::Disabled, alpha, true),
            "forced whole alpha={alpha:?}"
        );
    }

    for policy in ALL_POLICIES {
        if policy == RetainedDamagePolicy::Disabled {
            continue;
        }
        for alpha in ALL_ALPHA_MODES {
            for forced in [false, true] {
                assert!(
                    !should_prefer_dx12_flip_discard(policy, alpha, forced),
                    "policy={policy:?} alpha={alpha:?} forced={forced}"
                );
            }
        }
    }
}

#[test]
fn overlay_policy_promotes_only_dx12_premultiplied_discrete_and_matches_swap_effect() {
    assert_eq!(
        windows_overlay_retained_damage_policy(
            RetainedDamagePolicy::Disabled,
            Backend::Dx12,
            CompositeAlphaMode::PreMultiplied,
            false,
        ),
        RetainedDamagePolicy::Standard
    );
    assert_eq!(
        windows_overlay_retained_damage_policy(
            RetainedDamagePolicy::Disabled,
            Backend::Dx12,
            CompositeAlphaMode::PreMultiplied,
            true,
        ),
        RetainedDamagePolicy::Disabled
    );

    for alpha in ALL_ALPHA_MODES {
        if alpha == CompositeAlphaMode::PreMultiplied {
            continue;
        }
        assert_eq!(
            windows_overlay_retained_damage_policy(
                RetainedDamagePolicy::Disabled,
                Backend::Dx12,
                alpha,
                false,
            ),
            RetainedDamagePolicy::Disabled,
            "alpha={alpha:?}"
        );
    }

    for backend in [Backend::Vulkan, Backend::Metal, Backend::Gl, Backend::Noop] {
        assert_eq!(
            windows_overlay_retained_damage_policy(
                RetainedDamagePolicy::Disabled,
                backend,
                CompositeAlphaMode::PreMultiplied,
                false,
            ),
            RetainedDamagePolicy::Disabled,
            "backend={backend:?}"
        );
    }

    for policy in ALL_POLICIES {
        if policy == RetainedDamagePolicy::Disabled {
            continue;
        }
        assert_eq!(
            windows_overlay_retained_damage_policy(
                policy,
                Backend::Dx12,
                CompositeAlphaMode::PreMultiplied,
                false,
            ),
            policy
        );
    }

    // Invariant: whenever a DX12 overlay enables retained damage, configure_checked must select
    // FLIP_SEQUENTIAL (never FLIP_DISCARD) so CopyRing and Present1 dirty rects stay valid.
    for policy in ALL_POLICIES {
        for alpha in ALL_ALPHA_MODES {
            for forced in [false, true] {
                let effective =
                    windows_overlay_retained_damage_policy(policy, Backend::Dx12, alpha, forced);
                if !effective.is_disabled() {
                    assert!(
                        !should_prefer_dx12_flip_discard(policy, alpha, forced),
                        "policy={policy:?} alpha={alpha:?} forced={forced}"
                    );
                }
            }
        }
    }
}

#[test]
fn partial_gate_fails_closed_on_every_disqualifier() {
    let ok = WindowsOverlayPartialGate {
        whole: false,
        prewarm: false,
        backend: Backend::Dx12,
        alpha_mode: CompositeAlphaMode::PreMultiplied,
        policy_disabled: false,
        env_whole_frames: false,
        has_native_surfaces: false,
        surface_damage_changed: false,
        exceeds_size_cap: false,
        copy_dst: true,
    };
    assert!(ok.eligible());

    assert!(!WindowsOverlayPartialGate { whole: true, ..ok }.eligible());
    assert!(!WindowsOverlayPartialGate { prewarm: true, ..ok }.eligible());
    assert!(!WindowsOverlayPartialGate { backend: Backend::Vulkan, ..ok }.eligible());
    assert!(!WindowsOverlayPartialGate { alpha_mode: CompositeAlphaMode::Opaque, ..ok }.eligible());
    assert!(!WindowsOverlayPartialGate { alpha_mode: CompositeAlphaMode::PostMultiplied, ..ok }.eligible());
    assert!(!WindowsOverlayPartialGate { policy_disabled: true, ..ok }.eligible());
    assert!(!WindowsOverlayPartialGate { env_whole_frames: true, ..ok }.eligible());
    assert!(!WindowsOverlayPartialGate { has_native_surfaces: true, ..ok }.eligible());
    assert!(!WindowsOverlayPartialGate { surface_damage_changed: true, ..ok }.eligible());
    assert!(!WindowsOverlayPartialGate { exceeds_size_cap: true, ..ok }.eligible());
    assert!(!WindowsOverlayPartialGate { copy_dst: false, ..ok }.eligible());
}

#[test]
fn present_rects_resolve_only_for_true_partial_draws_and_fail_closed_at_present() {
    let rect = RectList::single([100, 200, 101, 201]);
    assert_eq!(
        resolve_windows_overlay_present_rects(Ok(KeptDraw::Partial), Some(rect)),
        Some(rect)
    );
    assert_eq!(resolve_windows_overlay_present_rects(Ok(KeptDraw::Partial), None), None);
    assert_eq!(
        resolve_windows_overlay_present_rects(Ok(KeptDraw::PartialWholePresent), Some(rect)),
        None
    );
    assert_eq!(resolve_windows_overlay_present_rects(Ok(KeptDraw::Whole), Some(rect)), None);
    assert_eq!(resolve_windows_overlay_present_rects(Err("not armed"), Some(rect)), None);

    assert!(should_set_windows_overlay_present_rects(
        false,
        false,
        false,
        false,
        CompositeAlphaMode::PreMultiplied,
        true,
    ));
    assert!(!should_set_windows_overlay_present_rects(
        true,
        false,
        false,
        false,
        CompositeAlphaMode::PreMultiplied,
        true,
    ));
    assert!(!should_set_windows_overlay_present_rects(
        false,
        true,
        false,
        false,
        CompositeAlphaMode::PreMultiplied,
        true,
    ));
    assert!(!should_set_windows_overlay_present_rects(
        false,
        false,
        true,
        false,
        CompositeAlphaMode::PreMultiplied,
        true,
    ));
    assert!(!should_set_windows_overlay_present_rects(
        false,
        false,
        false,
        true,
        CompositeAlphaMode::PreMultiplied,
        true,
    ));
    assert!(!should_set_windows_overlay_present_rects(
        false,
        false,
        false,
        false,
        CompositeAlphaMode::Opaque,
        true,
    ));
    assert!(!should_set_windows_overlay_present_rects(
        false,
        false,
        false,
        false,
        CompositeAlphaMode::PreMultiplied,
        false,
    ));
}

#[cfg(feature = "partial-damage")]
#[test]
fn fullscreen_overlay_copy_ring_narrows_to_single_pixel_after_seeding() {
    use rune_render_core::damaged::{CopyPlan, CopyRing, CopyRingTarget};

    let size = (2560, 1439);
    let target = CopyRingTarget::Preserving { generation: 1, buffer_count: 3 };
    let dirty = [[1280, 720, 1, 1]];
    let mut ring = CopyRing::default();

    // First 3 frames seed every back buffer in the 3-buffer FLIP_SEQUENTIAL ring.
    assert_eq!(ring.plan_copy(target, size, false, &dirty), CopyPlan::Whole);
    assert_eq!(ring.plan_copy(target, size, true, &dirty), CopyPlan::Whole);
    assert_eq!(ring.plan_copy(target, size, true, &dirty), CopyPlan::Whole);

    // Steady-state 1x1 update copies only the 1x1 sub-rectangle instead of 2560x1439.
    match ring.plan_copy(target, size, true, &dirty) {
        CopyPlan::SubRects(rects) => assert_eq!(rects.as_slice(), &dirty),
        CopyPlan::Whole => panic!("expected SubRects after seeding all 3 back buffers"),
    }

    // Surface reconfigure (new generation) forces a whole-frame reseed.
    let next_gen = CopyRingTarget::Preserving { generation: 2, buffer_count: 3 };
    assert_eq!(ring.plan_copy(next_gen, size, true, &dirty), CopyPlan::Whole);
}
