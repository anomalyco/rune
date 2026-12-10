use std::time::Duration;

use super::{
    CaLinkState, FrameRateRange, HIGH_REFRESH_THRESHOLD_HZ, MAX_PROMOTION_HZ, PROMOTION_MIN_HZ,
    PromotionEffect, PromotionEvent, PromotionState, ca_period_ns, compute_promotion_range,
    effective_refresh_hz, hz_period_ns, media_target_time, media_tick_age, resolve_ca_target_secs,
    resolved_frame_rate_range, step,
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
    let src = concat!(include_str!("promotion.rs"), include_str!("promotion/native.rs"));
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

#[test]
fn frame_rate_range_default_and_resolved_range_behavior() {
    assert_eq!(FrameRateRange::DEFAULT, range(0.0, 0.0, 0.0));
    assert_eq!(resolved_frame_rate_range(None), FrameRateRange::DEFAULT);
    let r120 = range(80.0, 120.0, 120.0);
    assert_eq!(resolved_frame_rate_range(Some(r120)), r120);
}

#[test]
fn ca_link_state_deduplicates_range_pause_and_invalidate() {
    let r120 = range(80.0, 120.0, 120.0);
    let r144 = range(80.0, 144.0, 144.0);
    let mut state = CaLinkState::new(true);
    assert!(state.is_paused());
    assert!(!state.is_invalidated());
    assert_eq!(state.applied_range(), FrameRateRange::DEFAULT);

    // 60 Hz panel / uncapped default emits zero preferredFrameRateRange writes.
    assert_eq!(state.set_desired_range(None), None);
    assert!(!state.set_paused(true));

    // Active 120 Hz ProMotion writes once, then deduplicates steady ticks.
    assert_eq!(state.set_desired_range(Some(r120)), Some(r120));
    assert_eq!(state.set_desired_range(Some(r120)), None);
    assert!(state.set_paused(false));
    assert!(!state.set_paused(false));

    // Moving to 144 Hz updates once; dropping to Low Power Mode / 60 Hz resets to DEFAULT once.
    assert_eq!(state.set_desired_range(Some(r144)), Some(r144));
    assert_eq!(state.set_desired_range(None), Some(FrameRateRange::DEFAULT));
    assert_eq!(state.set_desired_range(None), None);

    // Pausing emits once; invalidate is idempotent and suppresses all subsequent updates.
    assert!(state.set_paused(true));
    assert!(!state.set_paused(true));
    assert!(state.invalidate());
    assert!(state.is_invalidated());
    assert!(state.is_paused());
    assert!(!state.invalidate());
    assert_eq!(state.set_desired_range(Some(r120)), None);
    assert!(!state.set_paused(false));

    // Link without setPreferredFrameRateRange: skips range writes while still pausing/unpausing.
    let mut no_range = CaLinkState::new(false);
    assert_eq!(no_range.set_desired_range(Some(r120)), None);
    assert!(no_range.set_paused(false));
    assert!(no_range.set_paused(true));
    assert!(no_range.invalidate());
}

#[test]
fn ca_period_and_target_timestamp_resolution() {
    let p120 = 1.0 / 120.0;
    let p60 = 1.0 / 60.0;

    // Prefers `duration` even when a dropped frame stretches `targetTimestamp - timestamp`.
    let ns_120 = ca_period_ns(10.0, 10.0 + 4.0 * p120, p120).expect("120 Hz duration");
    assert!((1.0 / Duration::from_nanos(ns_120).as_secs_f64() - 120.0).abs() < 0.01);

    // Falls back to `targetTimestamp - timestamp` when `duration` is zero/invalid.
    let ns_60 = ca_period_ns(10.0, 10.0 + p60, 0.0).expect("60 Hz fallback delta");
    assert!((1.0 / Duration::from_nanos(ns_60).as_secs_f64() - 60.0).abs() < 0.01);

    // Rejects bogus, non-finite, negative, zero, and >1 s periods.
    assert_eq!(ca_period_ns(10.0, 10.0, 0.0), None);
    assert_eq!(ca_period_ns(10.0, 9.0, 0.0), None);
    assert_eq!(ca_period_ns(10.0, 12.5, 0.0), None);
    assert_eq!(ca_period_ns(f64::NAN, 10.016, f64::NAN), None);
    assert_eq!(ca_period_ns(0.0, 0.016, -0.016), None);

    // Target timestamp resolution prefers targetTimestamp, then timestamp + duration, then media_now.
    assert_eq!(resolve_ca_target_secs(100.008, 100.0, p120, 100.001, 16_666_666), 100.008);
    assert_eq!(resolve_ca_target_secs(0.0, 100.0, p120, 100.001, 16_666_666), 100.0 + p120);
    assert_eq!(resolve_ca_target_secs(f64::NAN, 0.0, 0.0, 100.0, 16_000_000), 100.016);
    assert_eq!(resolve_ca_target_secs(0.0, 0.0, 0.0, 0.0, 16_000_000), 0.0);
}

#[test]
fn media_target_time_and_tick_age_conversion() {
    let t0 = crate::time::now();
    let ms = |n| t0 + Duration::from_millis(n);

    assert_eq!(media_target_time(t0, 50.0, 50.016), ms(16));
    assert_eq!(media_target_time(ms(32), 50.032, 50.016), ms(16));
    assert_eq!(media_target_time(t0, f64::NAN, 50.0), t0);
    assert_eq!(media_target_time(t0, 50.0, f64::INFINITY), t0);

    assert_eq!(media_tick_age(50.004, 50.001), Duration::from_millis(3));
    assert_eq!(media_tick_age(50.001, 50.004), Duration::ZERO);
    assert_eq!(media_tick_age(50.004, 0.0), Duration::ZERO);
    assert_eq!(media_tick_age(f64::NAN, 50.0), Duration::ZERO);
}

#[test]
fn unified_ca_display_link_source_guards() {
    let promo_src = concat!(include_str!("promotion.rs"), include_str!("promotion/native.rs"));
    let link_src = concat!(
        include_str!("display_link/mod.rs"),
        include_str!("display_link/backend.rs"),
        include_str!("display_link/callback.rs"),
        include_str!("display_link/slots.rs"),
        include_str!("display_link/timing.rs"),
    );
    for required in [
        "fn CACurrentMediaTime() -> f64;",
        "msg_send![&*link, timestamp]",
        "msg_send![&*link, targetTimestamp]",
        "msg_send![&*link, duration]",
        "catch_unwind",
        "RuneMacDisplayLinkTarget",
    ] {
        assert!(promo_src.contains(required), "promotion.rs must contain {required}");
    }
    assert!(!promo_src.contains("RefCell"), "promotion.rs must not borrow RefCell in callbacks");
    assert!(!link_src.contains("RefCell"), "display_link.rs must not borrow RefCell in callbacks");
    assert!(link_src.contains("CaDisplayLink::new"), "display_link.rs must probe unified CaDisplayLink");
    assert!(link_src.contains("create_cv_link"), "display_link.rs must keep CVDisplayLink fallback");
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

#[test]
fn hz_period_ns_handles_valid_and_invalid_refresh_rates() {
    let ns_120 = hz_period_ns(120.0).unwrap();
    assert!((1.0 / Duration::from_nanos(ns_120).as_secs_f64() - 120.0).abs() < 0.01);
    let ns_60 = hz_period_ns(60.0).unwrap();
    assert!((1.0 / Duration::from_nanos(ns_60).as_secs_f64() - 60.0).abs() < 0.01);
    for bad in [0.0, -60.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(hz_period_ns(bad), None);
    }
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod test_mocks {
    use std::sync::atomic::{AtomicPtr, AtomicU64, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use objc2::rc::Retained;
    use objc2::runtime::{AnyObject, NSObject, Sel};
    use objc2::{AnyThread, ClassType, DefinedClass, define_class, msg_send, sel};
    use objc2_app_kit::NSView;

    use super::FrameRateRange;

    /// Thread-safe class-level check for `-[NSView displayLinkWithTarget:selector:]` (macOS 14+).
    pub(super) fn ns_view_instances_respond_to_display_link() -> bool {
        // SAFETY: `+instancesRespondToSelector:` is a thread-safe `NSObject` class method.
        unsafe {
            msg_send![
                NSView::class(),
                instancesRespondToSelector: sel!(displayLinkWithTarget:selector:)
            ]
        }
    }

    #[derive(Default)]
    pub(super) struct MockLinkRecorder {
        pub(super) timestamp_bits: AtomicU64,
        pub(super) target_timestamp_bits: AtomicU64,
        pub(super) duration_bits: AtomicU64,
        pub(super) paused_writes: Mutex<Vec<bool>>,
        pub(super) range_writes: Mutex<Vec<FrameRateRange>>,
        pub(super) invalidations: AtomicUsize,
        retained_target: AtomicPtr<AnyObject>,
    }

    impl MockLinkRecorder {
        pub(super) fn set_times(&self, timestamp: f64, target_timestamp: f64, duration: f64) {
            self.timestamp_bits.store(timestamp.to_bits(), Ordering::SeqCst);
            self.target_timestamp_bits.store(target_timestamp.to_bits(), Ordering::SeqCst);
            self.duration_bits.store(duration.to_bits(), Ordering::SeqCst);
        }

        pub(super) fn target_ptr(&self) -> *mut AnyObject {
            self.retained_target.load(Ordering::SeqCst)
        }

        fn release_target(&self) {
            let ptr = self.retained_target.swap(std::ptr::null_mut(), Ordering::SeqCst);
            if !ptr.is_null() {
                // SAFETY: `ptr` was stored from `Retained::into_raw` when retained.
                drop(unsafe { Retained::from_raw(ptr) });
            }
        }
    }

    impl Drop for MockLinkRecorder {
        fn drop(&mut self) {
            self.release_target();
        }
    }

    pub(super) struct MockLinkIvars {
        rec: Arc<MockLinkRecorder>,
    }

    define_class!(
        /// Thread-safe mock `CADisplayLink` exercising real Objective-C `CAFrameRateRange`,
        /// `CFTimeInterval`, `paused`, strong target retain, and `invalidate` semantics.
        #[unsafe(super(NSObject))]
        #[name = "RuneTestMockCaDisplayLink"]
        #[ivars = MockLinkIvars]
        pub(super) struct MockDisplayLink;

        impl MockDisplayLink {
            #[unsafe(method(timestamp))]
            fn timestamp(&self) -> f64 {
                f64::from_bits(self.ivars().rec.timestamp_bits.load(Ordering::SeqCst))
            }

            #[unsafe(method(targetTimestamp))]
            fn target_timestamp(&self) -> f64 {
                f64::from_bits(self.ivars().rec.target_timestamp_bits.load(Ordering::SeqCst))
            }

            #[unsafe(method(duration))]
            fn duration(&self) -> f64 {
                f64::from_bits(self.ivars().rec.duration_bits.load(Ordering::SeqCst))
            }

            #[unsafe(method(setPaused:))]
            fn set_paused(&self, paused: bool) {
                crate::sync::lock_unpoisoned(&self.ivars().rec.paused_writes).push(paused);
            }

            #[unsafe(method(setPreferredFrameRateRange:))]
            fn set_preferred_frame_rate_range(&self, range: FrameRateRange) {
                crate::sync::lock_unpoisoned(&self.ivars().rec.range_writes).push(range);
            }

            #[unsafe(method(invalidate))]
            fn invalidate(&self) {
                self.ivars().rec.invalidations.fetch_add(1, Ordering::SeqCst);
                self.ivars().rec.release_target();
            }
        }
    );

    impl MockDisplayLink {
        pub(super) fn new(rec: Arc<MockLinkRecorder>) -> Retained<Self> {
            let this = Self::alloc().set_ivars(MockLinkIvars { rec });
            // SAFETY: `NSObject`'s `-init` initializes a freshly allocated instance.
            unsafe { msg_send![super(this), init] }
        }
    }

    pub(super) struct MockViewIvars {
        rec: Arc<MockLinkRecorder>,
        return_nil: bool,
    }

    define_class!(
        /// Mock view implementing macOS 14+ `-[NSView displayLinkWithTarget:selector:]`.
        #[unsafe(super(NSObject))]
        #[name = "RuneTestMockSupportedView"]
        #[ivars = MockViewIvars]
        pub(super) struct MockViewSupported;

        impl MockViewSupported {
            #[unsafe(method(displayLinkWithTarget:selector:))]
            fn display_link(&self, target: *mut AnyObject, _sel: Sel) -> *mut AnyObject {
                if self.ivars().return_nil {
                    return std::ptr::null_mut();
                }
                let link = MockDisplayLink::new(Arc::clone(&self.ivars().rec));
                if !target.is_null() {
                    // SAFETY: `target` is a live ObjC object passed by caller; simulate
                    // `CADisplayLink`'s strong retain on its target until `invalidate`.
                    if let Some(retained) = unsafe { Retained::retain(target) } {
                        let prev = self
                            .ivars()
                            .rec
                            .retained_target
                            .swap(Retained::into_raw(retained), Ordering::SeqCst);
                        if !prev.is_null() {
                            // SAFETY: `prev` came from `Retained::into_raw`.
                            drop(unsafe { Retained::from_raw(prev) });
                        }
                    }
                }
                Retained::autorelease_return(link).cast::<AnyObject>()
            }
        }
    );

    impl MockViewSupported {
        pub(super) fn new(rec: Arc<MockLinkRecorder>, return_nil: bool) -> Retained<Self> {
            let this = Self::alloc().set_ivars(MockViewIvars { rec, return_nil });
            // SAFETY: `NSObject`'s `-init` initializes a freshly allocated instance.
            unsafe { msg_send![super(this), init] }
        }
    }

    define_class!(
        /// Mock view lacking `displayLinkWithTarget:selector:` (simulates macOS 12–13).
        #[unsafe(super(NSObject))]
        #[name = "RuneTestMockUnsupportedView"]
        pub(super) struct MockViewUnsupported;
    );

    impl MockViewUnsupported {
        pub(super) fn new() -> Retained<Self> {
            // SAFETY: `MockViewUnsupported` inherits directly from `NSObject` with no ivars.
            unsafe { msg_send![Self::class(), new] }
        }
    }
}

#[cfg(target_os = "macos")]
#[test]
#[allow(unsafe_code)]
fn macos_ca_display_link_availability_and_fallback_detection() {
    use std::sync::Arc;
    use test_mocks::{
        MockLinkRecorder, MockViewSupported, MockViewUnsupported,
        ns_view_instances_respond_to_display_link,
    };

    // Thread-safe class query on real NSView and QuartzCore clock smoke check.
    let _supported_on_host: bool = ns_view_instances_respond_to_display_link();
    let media_now = super::current_media_time();
    assert!(media_now.is_finite() && media_now > 0.0, "CACurrentMediaTime must be positive");

    use objc2::rc::Retained;
    use objc2::runtime::AnyObject;

    // macOS 12-13 simulation: view without displayLinkWithTarget:selector: returns None -> CV fallback.
    let unsupported = MockViewUnsupported::new();
    // SAFETY: `unsupported` is a live NSObject subclass instance owned by this test.
    let attached = unsafe {
        let obj: &AnyObject = &*Retained::as_ptr(&unsupported).cast::<AnyObject>();
        super::CaDisplayLink::attach_to_object(obj, None, 0, |_, _, _| {})
    };
    assert!(attached.is_none(), "unsupported NSView must return None for CVDisplayLink fallback");

    // View whose displayLinkWithTarget:selector: returns nil also falls back cleanly to CVDisplayLink.
    let rec = Arc::new(MockLinkRecorder::default());
    let nil_view = MockViewSupported::new(rec, true);
    // SAFETY: `nil_view` is a live NSObject subclass instance owned by this test.
    let attached_nil = unsafe {
        let obj: &AnyObject = &*Retained::as_ptr(&nil_view).cast::<AnyObject>();
        super::CaDisplayLink::attach_to_object(obj, None, 0, |_, _, _| {})
    };
    assert!(attached_nil.is_none(), "nil CADisplayLink must return None for CVDisplayLink fallback");
}

#[cfg(target_os = "macos")]
#[test]
#[allow(unsafe_code)]
fn macos_ca_display_link_range_updates_ticks_and_invalidate_cleanup() {
    use std::sync::atomic::Ordering;
    use std::sync::{Arc, Mutex};
    use objc2::msg_send;
    use objc2::rc::{Retained, autoreleasepool};
    use objc2::runtime::AnyObject;
    use test_mocks::{MockLinkRecorder, MockViewSupported};

    let drop_probe = Arc::new(());
    let r120 = range(80.0, 120.0, 120.0);

    autoreleasepool(|_| {
        let rec = Arc::new(MockLinkRecorder::default());
        let view = MockViewSupported::new(Arc::clone(&rec), false);
        let ticks = Arc::new(Mutex::new(Vec::<(f64, f64, f64)>::new()));
        let ticks_cb = Arc::clone(&ticks);
        let probe_cb = Arc::clone(&drop_probe);

        // SAFETY: `view` is a live mock NSObject responding to `displayLinkWithTarget:selector:`.
        let mut ca = unsafe {
            let obj: &AnyObject = &*Retained::as_ptr(&view).cast::<AnyObject>();
            super::CaDisplayLink::attach_to_object(obj, None, 0, move |ts, target, dur| {
                let _keep = &probe_cb;
                crate::sync::lock_unpoisoned(&ticks_cb).push((ts, target, dur));
            })
        }
        .expect("supported mock view attaches CaDisplayLink");

        // Starts paused with zero preferredFrameRateRange writes on 60 Hz / default.
        assert_eq!(*crate::sync::lock_unpoisoned(&rec.paused_writes), vec![true]);
        ca.set_desired_range(None);
        assert!(crate::sync::lock_unpoisoned(&rec.range_writes).is_empty());

        // ProMotion 120 Hz write crosses real ObjC CAFrameRateRange ABI and deduplicates repeats.
        ca.set_desired_range(Some(r120));
        ca.set_desired_range(Some(r120));
        assert_eq!(*crate::sync::lock_unpoisoned(&rec.range_writes), vec![r120]);

        // Unpause and deliver a native tick carrying timestamp / targetTimestamp / duration.
        ca.set_paused(false);
        ca.set_paused(false);
        assert_eq!(*crate::sync::lock_unpoisoned(&rec.paused_writes), vec![true, false]);

        let p120 = 1.0 / 120.0;
        rec.set_times(200.0, 200.0 + p120, p120);
        ca.fire_test_tick();
        assert_eq!(*crate::sync::lock_unpoisoned(&ticks), vec![(200.0, 200.0 + p120, p120)]);

        // Low Power Mode / 60 Hz cap resets CAFrameRateRange to DEFAULT while staying unpaused.
        ca.set_desired_range(None);
        assert_eq!(
            *crate::sync::lock_unpoisoned(&rec.range_writes),
            vec![r120, FrameRateRange::DEFAULT],
        );

        // Retain the target temporarily to verify post-invalidate callbacks are disarmed.
        let target_ptr = rec.target_ptr();
        assert!(!target_ptr.is_null(), "mock CADisplayLink strongly retains target while live");
        // SAFETY: `target_ptr` is strongly retained by `rec` right now.
        let lingering: Retained<AnyObject> =
            unsafe { Retained::retain(target_ptr) }.expect("retain target");

        // Invalidate detaches once, releases mock link's strong retain, and suppresses later ops.
        ca.invalidate();
        ca.invalidate();
        assert_eq!(rec.invalidations.load(Ordering::SeqCst), 1);
        assert!(rec.target_ptr().is_null(), "invalidate must break CADisplayLink target retain");

        ca.set_paused(true);
        ca.set_paused(false);
        ca.set_desired_range(Some(r120));
        assert_eq!(*crate::sync::lock_unpoisoned(&rec.paused_writes), vec![true, false]);
        assert_eq!(
            *crate::sync::lock_unpoisoned(&rec.range_writes),
            vec![r120, FrameRateRange::DEFAULT],
        );

        // Even a stray callback delivered after invalidate is ignored cleanly.
        // SAFETY: `lingering` is a live `RuneMacDisplayLinkTarget`; passing null link is valid.
        unsafe {
            let nil: *mut AnyObject = std::ptr::null_mut();
            let _: () = msg_send![&*lingering, onDisplayLink: nil];
        }
        assert_eq!(crate::sync::lock_unpoisoned(&ticks).len(), 1);

        drop(lingering);
        drop(ca);
        drop(view);
    });

    assert_eq!(
        Arc::strong_count(&drop_probe),
        1,
        "CaDisplayLinkTarget and closure must deallocate with zero retain cycles after invalidate",
    );
}