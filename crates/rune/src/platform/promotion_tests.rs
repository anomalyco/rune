use std::time::Duration;

use super::{
    FrameRateRange, HIGH_REFRESH_THRESHOLD_HZ, MAX_PROMOTION_HZ, PROMOTION_MIN_HZ,
    PromotionEffect, PromotionEvent, PromotionState, compute_promotion_range, effective_refresh_hz,
    step,
};
use crate::machine::Effects;
use crate::platform::display_link_machine::{
    DisplayLinkCore, LOW_POWER_FRAME, STEERED_IDLE, ThermalState,
};

fn range(min: f32, max: f32, pref: f32) -> FrameRateRange {
    FrameRateRange { minimum: min, maximum: max, preferred: pref }
}

fn assert_valid_range(r: FrameRateRange) {
    assert!(r.minimum.is_finite() && r.maximum.is_finite() && r.preferred.is_finite());
    assert!(r.minimum > 60.0, "expected minimum > 60 Hz, got {}", r.minimum);
    assert!(r.minimum <= r.preferred, "minimum {} > preferred {}", r.minimum, r.preferred);
    assert!(r.preferred <= r.maximum, "preferred {} > maximum {}", r.preferred, r.maximum);
}

#[test]
fn frame_rate_range_matches_ca_frame_rate_range_layout() {
    assert_eq!(std::mem::size_of::<FrameRateRange>(), 12);
    assert_eq!(std::mem::align_of::<FrameRateRange>(), 4);
}

#[test]
fn sixty_hz_and_lower_return_none() {
    let low_power_hz = 1.0 / LOW_POWER_FRAME.as_secs_f64();
    assert!(low_power_hz > 60.0, "integer ns truncation puts LOW_POWER_FRAME slightly above 60.0");
    for hz in [24.0, 30.0, 48.0, 50.0, 59.94, 60.0, low_power_hz, 60.1, 60.25, HIGH_REFRESH_THRESHOLD_HZ] {
        assert_eq!(compute_promotion_range(hz, true), None, "active {hz} Hz must not request ProMotion");
        assert_eq!(compute_promotion_range(hz, false), None, "idle {hz} Hz must not request ProMotion");
    }
}

#[test]
fn promotion_120_hz_active_and_idle() {
    assert_eq!(compute_promotion_range(120.0, true), Some(range(80.0, 120.0, 120.0)));
    assert_eq!(compute_promotion_range(120.0, false), None);

    // Integer-nanosecond truncation from `1_000_000_000 / 120` (~120.0000048 Hz) and 2x NTSC
    // (119.88 Hz) both round cleanly to 120 Hz.
    let ns_120_hz = 1.0 / Duration::from_nanos(1_000_000_000 / 120).as_secs_f64();
    assert_eq!(compute_promotion_range(ns_120_hz, true), Some(range(80.0, 120.0, 120.0)));
    assert_eq!(compute_promotion_range(119.88, true), Some(range(80.0, 120.0, 120.0)));
}

#[test]
fn high_refresh_144_240_and_intermediate_rates() {
    assert_eq!(compute_promotion_range(144.0, true), Some(range(80.0, 144.0, 144.0)));
    assert_eq!(compute_promotion_range(144.0, false), None);
    assert_eq!(compute_promotion_range(240.0, true), Some(range(80.0, 240.0, 240.0)));
    assert_eq!(compute_promotion_range(240.0, false), None);
    assert_eq!(compute_promotion_range(360.0, true), Some(range(80.0, 360.0, 360.0)));
    assert_eq!(compute_promotion_range(90.0, true), Some(range(80.0, 90.0, 90.0)));
    assert_eq!(compute_promotion_range(100.0, true), Some(range(80.0, 100.0, 100.0)));
    assert_eq!(compute_promotion_range(80.0, true), Some(range(80.0, 80.0, 80.0)));

    // Panels between 60.5 Hz and 80 Hz clamp minimum down to maximum so ordering stays valid.
    for hz in [60.6, 72.0, 75.0] {
        let got = compute_promotion_range(hz, true).expect("above threshold");
        assert_valid_range(got);
        let expected = hz.round() as f32;
        assert_eq!(got, range(expected, expected, expected));
        assert!(got.minimum < PROMOTION_MIN_HZ);
    }
}

#[test]
fn non_finite_zero_negative_and_extreme_rates_are_handled_safely() {
    for bad in [
        0.0,
        -0.0,
        -1.0,
        -60.0,
        -120.0,
        f64::MIN_POSITIVE,
        f64::NAN,
        f64::INFINITY,
        f64::NEG_INFINITY,
    ] {
        assert_eq!(compute_promotion_range(bad, true), None, "expected None for {bad:?}");
        assert_eq!(compute_promotion_range(bad, false), None, "expected None for idle {bad:?}");
    }

    for huge in [1200.0, 1e9, f64::MAX] {
        let got = compute_promotion_range(huge, true).expect("clamped finite ceiling");
        assert_valid_range(got);
        assert_eq!(got, range(80.0, MAX_PROMOTION_HZ as f32, MAX_PROMOTION_HZ as f32));
    }
}

#[test]
fn effective_refresh_hz_respects_low_power_mode_screen_ceiling_and_caps() {
    let p120 = Duration::from_nanos(1_000_000_000 / 120);
    let p60 = Duration::from_nanos(1_000_000_000 / 60);
    let p90 = Duration::from_nanos(1_000_000_000 / 90);
    let p30 = Duration::from_nanos(1_000_000_000 / 30);

    // Low Power Mode caps 120 Hz ProMotion down to 60 Hz even when NSScreen still reports 120 Hz.
    let lpm_hz = effective_refresh_hz(p120, Some(LOW_POWER_FRAME), Some(120.0));
    assert_eq!(compute_promotion_range(lpm_hz, true), None);

    // ProMotion temporarily dipping its CVDisplayLink period to 60 Hz still uses NSScreen's 120 Hz
    // ceiling when uncapped, so it can vote to ramp back up.
    let dipped_hz = effective_refresh_hz(p60, None, Some(120.0));
    assert_eq!(compute_promotion_range(dipped_hz, true), Some(range(80.0, 120.0, 120.0)));

    // Same dipped period WITH Low Power Mode ON must still stay suppressed.
    let dipped_lpm_hz = effective_refresh_hz(p60, Some(LOW_POWER_FRAME), Some(120.0));
    assert_eq!(compute_promotion_range(dipped_lpm_hz, true), None);

    // Moving from a 120 Hz screen to a 60 Hz external monitor drops the vote immediately before
    // CVDisplayLink delivers a new period.
    let moved_to_60 = effective_refresh_hz(p120, None, Some(60.0));
    assert_eq!(compute_promotion_range(moved_to_60, true), None);

    // Without NSScreen.maximumFramesPerSecond (or with invalid values), fall back to hw_period.
    for invalid in [None, Some(0.0), Some(-120.0), Some(f64::NAN), Some(f64::INFINITY)] {
        let hz = effective_refresh_hz(p120, None, invalid);
        assert_eq!(compute_promotion_range(hz, true), Some(range(80.0, 120.0, 120.0)));
    }
    assert_eq!(effective_refresh_hz(Duration::ZERO, None, None), 0.0);

    // Opt-in caps below 120 Hz clamp the voted range cleanly.
    let capped_90 = effective_refresh_hz(p120, Some(p90), Some(120.0));
    assert_eq!(compute_promotion_range(capped_90, true), Some(range(80.0, 90.0, 90.0)));
    let capped_30 = effective_refresh_hz(p120, Some(p30), Some(120.0));
    assert_eq!(compute_promotion_range(capped_30, true), None);
    // A 90 Hz cap never inflates a 60 Hz monitor above 60 Hz.
    let cap_above_panel = effective_refresh_hz(p60, Some(p90), Some(60.0));
    assert_eq!(compute_promotion_range(cap_above_panel, true), None);
}

#[test]
fn display_link_core_cap_period_integrates_power_thermal_and_steering() {
    let p120 = Duration::from_nanos(1_000_000_000 / 120);
    let p30 = Duration::from_nanos(1_000_000_000 / 30);
    let t0 = crate::time::now();
    let mut core = DisplayLinkCore::new(p120);

    // Uncapped ambient window on 120 Hz (e.g. terminal stream / benchmark without live input)
    // still requests 120 Hz ProMotion.
    assert_eq!(core.cap_period_at(t0), None);
    assert_eq!(
        compute_promotion_range(effective_refresh_hz(p120, core.cap_period_at(t0), Some(120.0)), true),
        Some(range(80.0, 120.0, 120.0)),
    );

    // Low Power Mode suppresses ProMotion even during live user input.
    core.note_input(t0);
    core.set_capped(true);
    assert_eq!(
        compute_promotion_range(effective_refresh_hz(p120, core.cap_period_at(t0), Some(120.0)), true),
        None,
    );
    core.set_capped(false);

    // Thermal::Fair allows 120 Hz while steered, suppresses once idle steering expires.
    core.set_thermal(ThermalState::Fair);
    assert_eq!(
        compute_promotion_range(effective_refresh_hz(p120, core.cap_period_at(t0), Some(120.0)), true),
        Some(range(80.0, 120.0, 120.0)),
    );
    let after_idle = t0 + STEERED_IDLE + Duration::from_millis(1);
    assert_eq!(
        compute_promotion_range(effective_refresh_hz(p120, core.cap_period_at(after_idle), Some(120.0)), true),
        None,
    );

    // Thermal::Serious and Critical suppress even when steered.
    core.note_input(after_idle);
    for thermal in [ThermalState::Serious, ThermalState::Critical] {
        core.set_thermal(thermal);
        assert_eq!(
            compute_promotion_range(effective_refresh_hz(p120, core.cap_period_at(after_idle), Some(120.0)), true),
            None,
        );
    }
    core.set_thermal(ThermalState::Nominal);

    // Opt-in unfocused cap engages immediately on focus loss and yields to live pointer input.
    core.set_unfocused_period(Some(p30));
    core.set_focused(false);
    assert_eq!(
        compute_promotion_range(effective_refresh_hz(p120, core.cap_period_at(after_idle), Some(120.0)), true),
        None,
    );
    core.note_input(after_idle);
    assert_eq!(
        compute_promotion_range(effective_refresh_hz(p120, core.cap_period_at(after_idle), Some(120.0)), true),
        Some(range(80.0, 120.0, 120.0)),
    );
}

#[test]
fn promotion_state_machine_deduplicates_transitions_and_honors_unsupported() {
    let r120 = range(80.0, 120.0, 120.0);
    let r144 = range(80.0, 144.0, 144.0);
    let mut state = PromotionState::default();
    assert_eq!(state, PromotionState::Uninitialized);

    // 60 Hz / idle never allocates a CADisplayLink.
    assert_eq!(step(&mut state, PromotionEvent::Sync(None)), Effects::none());
    assert_eq!(step(&mut state, PromotionEvent::Invalidate), Effects::none());
    assert_eq!(state, PromotionState::Uninitialized);

    // First >60 Hz frame requests lazy creation; stays Uninitialized until Attached confirms.
    assert_eq!(
        step(&mut state, PromotionEvent::Sync(Some(r120))),
        Effects::one(PromotionEffect::Create { range: r120 }),
    );
    assert_eq!(state, PromotionState::Uninitialized);
    assert_eq!(step(&mut state, PromotionEvent::Attached { range: r120 }), Effects::none());
    assert_eq!(state, PromotionState::Active { range: r120 });

    // Identical active frames emit zero Objective-C updates.
    assert_eq!(step(&mut state, PromotionEvent::Sync(Some(r120))), Effects::none());

    // Live monitor switch 120 -> 144 updates only the range while staying unpaused.
    assert_eq!(
        step(&mut state, PromotionEvent::Sync(Some(r144))),
        Effects::one(PromotionEffect::SetRange(r144)),
    );
    assert_eq!(state, PromotionState::Active { range: r144 });

    // Going idle / Low Power Mode / 60 Hz pauses once; repeated Sync(None) is a no-op.
    assert_eq!(
        step(&mut state, PromotionEvent::Sync(None)),
        Effects::one(PromotionEffect::SetPaused(true)),
    );
    assert_eq!(state, PromotionState::Paused { last_range: Some(r144) });
    assert_eq!(step(&mut state, PromotionEvent::Sync(None)), Effects::none());

    // Resuming with the same range only unpauses (no redundant SetRange).
    assert_eq!(
        step(&mut state, PromotionEvent::Sync(Some(r144))),
        Effects::one(PromotionEffect::SetPaused(false)),
    );
    assert_eq!(state, PromotionState::Active { range: r144 });

    // Resuming with a different range updates preferredFrameRateRange BEFORE unpausing.
    assert_eq!(
        step(&mut state, PromotionEvent::Sync(None)),
        Effects::one(PromotionEffect::SetPaused(true)),
    );
    assert_eq!(
        step(&mut state, PromotionEvent::Sync(Some(r120))),
        Effects::two(PromotionEffect::SetRange(r120), PromotionEffect::SetPaused(false)),
    );
    assert_eq!(state, PromotionState::Active { range: r120 });

    // Invalidate returns to Uninitialized for clean re-creation or drop.
    assert_eq!(
        step(&mut state, PromotionEvent::Invalidate),
        Effects::one(PromotionEffect::Invalidate),
    );
    assert_eq!(state, PromotionState::Uninitialized);

    // macOS < 14 latches Unsupported and ignores all future events without re-probing.
    assert_eq!(step(&mut state, PromotionEvent::MarkUnsupported), Effects::none());
    assert_eq!(state, PromotionState::Unsupported);
    assert_eq!(step(&mut state, PromotionEvent::Sync(Some(r120))), Effects::none());
    assert_eq!(step(&mut state, PromotionEvent::Sync(None)), Effects::none());
    assert_eq!(step(&mut state, PromotionEvent::Invalidate), Effects::none());
    assert_eq!(state, PromotionState::Unsupported);
}

#[test]
fn promotion_native_source_uses_linked_common_modes_and_runtime_guards() {
    let src = include_str!("promotion.rs");
    assert!(
        src.contains("static NSRunLoopCommonModes: &'static NSString;"),
        "promotion.rs must link Foundation's NSRunLoopCommonModes extern static"
    );
    assert!(
        src.contains("forMode: NSRunLoopCommonModes"),
        "promotion.rs must pass NSRunLoopCommonModes directly to addToRunLoop:forMode:"
    );
    for forbidden in [
        "NSString::from_str(\"NSRunLoopCommonModes\"",
        "NSString::from_str(\"kCFRunLoopCommonModes\"",
        "std::time::Instant::now",
        "Instant::now(",
    ] {
        assert!(!src.contains(forbidden), "promotion.rs must not contain {forbidden}");
    }
    assert!(
        src.contains("respondsToSelector(sel!(displayLinkWithTarget:selector:))"),
        "macOS < 14 requires runtime respondsToSelector: guard on NSView"
    );
    assert!(
        src.contains("respondsToSelector: sel!(setPreferredFrameRateRange:)"),
        "CADisplayLink requires runtime respondsToSelector: guard before setPreferredFrameRateRange:"
    );
}

#[test]
fn wake_invalidation_forces_recreate_from_paused_and_is_idempotent() {
    let r120 = range(80.0, 120.0, 120.0);
    let mut state = PromotionState::default();

    // Attach on a 120 Hz display, then pause as the display sleeps / occludes.
    assert_eq!(
        step(&mut state, PromotionEvent::Sync(Some(r120))),
        Effects::one(PromotionEffect::Create { range: r120 }),
    );
    assert_eq!(step(&mut state, PromotionEvent::Attached { range: r120 }), Effects::none());
    assert_eq!(
        step(&mut state, PromotionEvent::Sync(None)),
        Effects::one(PromotionEffect::SetPaused(true)),
    );
    assert_eq!(state, PromotionState::Paused { last_range: Some(r120) });

    // On Occluded(false) / wake with an unchanged NSView*, invalidate discards the stale
    // CADisplayLink so the next active frame emits Create instead of SetPaused(false).
    assert_eq!(
        step(&mut state, PromotionEvent::Invalidate),
        Effects::one(PromotionEffect::Invalidate),
    );
    assert_eq!(state, PromotionState::Uninitialized);

    // Repeated Invalidate (for example rebuild followed by Drop) is strictly idempotent.
    assert_eq!(step(&mut state, PromotionEvent::Invalidate), Effects::none());
    assert_eq!(state, PromotionState::Uninitialized);

    // Sync(None) stays Uninitialized; Sync(Some(r120)) recreates a fresh CADisplayLink.
    assert_eq!(step(&mut state, PromotionEvent::Sync(None)), Effects::none());
    assert_eq!(
        step(&mut state, PromotionEvent::Sync(Some(r120))),
        Effects::one(PromotionEffect::Create { range: r120 }),
    );
    assert_eq!(step(&mut state, PromotionEvent::Attached { range: r120 }), Effects::none());
    assert_eq!(state, PromotionState::Active { range: r120 });

    // Invalidate while Active also resets cleanly and is idempotent on repeat.
    assert_eq!(
        step(&mut state, PromotionEvent::Invalidate),
        Effects::one(PromotionEffect::Invalidate),
    );
    assert_eq!(step(&mut state, PromotionEvent::Invalidate), Effects::none());
}

#[cfg(target_os = "macos")]
#[test]
fn macos_promotion_target_and_encoding_smoke() {
    use objc2::encode::{Encode, Encoding};
    assert_eq!(
        FrameRateRange::ENCODING,
        Encoding::Struct("CAFrameRateRange", &[f32::ENCODING, f32::ENCODING, f32::ENCODING]),
    );
    assert!(super::native::smoke_test_target());
    let mut hint = super::PromotionHint::default();
    hint.sync(None);
    hint.invalidate();
}