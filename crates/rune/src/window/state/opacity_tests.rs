#[cfg(not(target_arch = "wasm32"))]
use std::sync::Arc;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::{AtomicUsize, Ordering};

#[cfg(not(target_arch = "wasm32"))]
use rune_core::live::{Bound, Property, Tween, Wake};
use rune_core::live::Live;
#[cfg(not(target_arch = "wasm32"))]
use rune_motion::{Curve, Easing};
use rune_motion::Spring;

use super::*;

#[test]
fn clamp_opacity_handles_bounds_and_non_finite_values() {
    assert_eq!(clamp_opacity(0.0), 0.0);
    assert_eq!(clamp_opacity(-0.0).to_bits(), 0.0_f32.to_bits());
    assert_eq!(clamp_opacity(0.4), 0.4);
    assert_eq!(clamp_opacity(1.0), 1.0);
    assert_eq!(clamp_opacity(-0.5), 0.0);
    assert_eq!(clamp_opacity(1.5), 1.0);
    assert_eq!(clamp_opacity(f32::NEG_INFINITY), 0.0);
    assert_eq!(clamp_opacity(f32::INFINITY), 1.0);
    assert_eq!(clamp_opacity(f32::NAN), 1.0);
}

#[test]
fn opacity_xor_encoding_defaults_zero_to_one_and_round_trips() {
    assert_eq!(decode_opacity_xor(0), 1.0);
    assert_eq!(encode_opacity_xor(1.0), 0);
    for &sample in &[0.0_f32, 0.001, 0.25, 0.4, 0.5, 0.75, 0.999, 1.0] {
        assert_eq!(decode_opacity_xor(encode_opacity_xor(sample)), sample);
    }
    assert_eq!(decode_opacity_xor(encode_opacity_xor(-0.0)).to_bits(), 0.0_f32.to_bits());
    assert_eq!(decode_opacity_xor(encode_opacity_xor(f32::NAN)), 1.0);
    assert_eq!(decode_opacity_xor(encode_opacity_xor(-2.0)), 0.0);
    assert_eq!(decode_opacity_xor(encode_opacity_xor(3.0)), 1.0);
}

#[test]
fn opacity_to_alpha_u8_rounds_and_clamps() {
    assert_eq!(opacity_to_alpha_u8(-1.0), 0);
    assert_eq!(opacity_to_alpha_u8(0.0), 0);
    assert_eq!(opacity_to_alpha_u8(0.4), 102);
    assert_eq!(opacity_to_alpha_u8(0.5), 128);
    assert_eq!(opacity_to_alpha_u8(1.0), 255);
    assert_eq!(opacity_to_alpha_u8(2.0), 255);
    assert_eq!(opacity_to_alpha_u8(f32::NAN), 255);
    assert_eq!(opacity_to_alpha_u8(f32::NEG_INFINITY), 0);
}

#[test]
fn resolve_tx_opacity_spring_respects_precedence_instant_and_reduce_motion() {
    let custom = Spring::new(0.45, 0.1);
    let color = Spring::new(0.2, 0.0);
    assert_eq!(
        resolve_tx_opacity_spring(false, false, None, None),
        Some(crate::tok::motion::DEFAULT),
    );
    assert_eq!(
        resolve_tx_opacity_spring(false, false, None, Some(color)),
        Some(color),
    );
    assert_eq!(
        resolve_tx_opacity_spring(false, false, Some(custom), Some(color)),
        Some(custom),
    );
    assert_eq!(resolve_tx_opacity_spring(true, false, Some(custom), Some(color)), None);
    assert_eq!(resolve_tx_opacity_spring(false, true, Some(custom), Some(color)), None);
    assert_eq!(resolve_tx_opacity_spring(false, false, Some(Spring::NONE), Some(color)), None);
    assert_eq!(resolve_tx_opacity_spring(false, false, None, Some(Spring::NONE)), None);
}

#[test]
fn spring_fade_from_one_to_point_four_steps_smoothly_and_settles() {
    let mut state = WindowOpacity::new();
    assert!(!state.is_touched());
    assert_eq!(state.current(), 1.0);
    assert!(!state.is_animating());

    let spring = Spring::new(0.3, 0.0);
    state.set(OpacityRequest::new(0.4, Some(spring)), 0.0, false, true);
    assert!(state.is_touched());
    assert!(state.is_animating());
    assert_eq!(state.target(), 0.4);

    let dt = 1.0 / 60.0;
    let mut prev = state.current();
    let mut saw_mid = false;
    for k in 1..=180 {
        let now = k as f64 * dt;
        state.step(now, false, true);
        let cur = state.current();
        assert!((0.4..=1.0).contains(&cur), "frame {k}: {cur} out of [0.4, 1.0]");
        assert!(cur <= prev + 1e-6, "critically damped fade must be monotonic: {cur} > {prev}");
        if cur > 0.45 && cur < 0.95 {
            saw_mid = true;
        }
        prev = cur;
        if !state.is_animating() {
            break;
        }
    }
    assert!(saw_mid, "expected intermediate spring samples");
    assert!(!state.is_animating(), "spring should settle within 3s");
    assert!((state.current() - 0.4).abs() <= 0.005);
    assert_eq!(state.current(), 0.4);
}

#[test]
fn bouncy_spring_overshoot_clamps_to_unit_interval() {
    let mut state = WindowOpacity::new();
    let bouncy = Spring::new(0.35, 0.65);
    state.set(OpacityRequest::new(0.0, Some(bouncy)), 0.0, false, true);
    for k in 1..=360 {
        state.step(k as f64 / 120.0, false, true);
        let v = state.current();
        assert!((0.0..=1.0).contains(&v) && v.is_finite(), "frame {k}: {v}");
    }
    assert_eq!(state.current(), 0.0);

    state.set(OpacityRequest::new(1.0, Some(bouncy)), 4.0, false, true);
    for k in 1..=360 {
        state.step(4.0 + k as f64 / 120.0, false, true);
        let v = state.current();
        assert!((0.0..=1.0).contains(&v) && v.is_finite(), "up frame {k}: {v}");
    }
    assert_eq!(state.current(), 1.0);
}

#[test]
fn retarget_mid_flight_preserves_position_and_velocity() {
    let mut state = WindowOpacity::new();
    let spring = Spring::new(0.4, 0.0);
    state.set(OpacityRequest::new(0.0, Some(spring)), 0.0, false, true);
    state.step(0.08, false, true);
    let at_retarget = state.current();
    assert!(at_retarget > 0.2 && at_retarget < 0.95);

    // Reverse upward mid-flight: position at retarget instant must stay continuous, and downward
    // momentum dips slightly before climbing to 0.9.
    state.set(OpacityRequest::new(0.9, Some(spring)), 0.08, false, true);
    assert!((state.current() - at_retarget).abs() < 1e-6);
    state.step(0.09, false, true);
    assert!(state.current() < at_retarget, "downward velocity should carry across retarget");
    state.step(2.0, false, true);
    assert!(!state.is_animating());
    assert_eq!(state.current(), 0.9);
}

#[test]
fn instant_reduce_motion_and_non_painting_snap_in_one_step() {
    let spring = Spring::new(0.3, 0.0);
    for (req, reduced, painting) in [
        (OpacityRequest::new(0.35, None), false, true),
        (OpacityRequest::new(0.35, Some(Spring::NONE)), false, true),
        (OpacityRequest::new(0.35, Some(spring)), true, true),
        (OpacityRequest::new(0.35, Some(spring)), false, false),
    ] {
        let mut state = WindowOpacity::new();
        state.set(req, 0.0, reduced, painting);
        assert!(!state.is_animating());
        assert_eq!(state.current(), 0.35);
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn live_binding_steps_smooth_tween_pulse_and_unbinds_on_set() {
    let live = Live::new(0.8_f32);
    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_c = Arc::clone(&wakes);
    let wake = Wake::new(Arc::new(move || { wakes_c.fetch_add(1, Ordering::Relaxed); }));
    wake.visible(true);

    let enter = Spring::new(0.3, 0.0);
    let leave = Spring::new(0.15, 0.0);
    let bound = Bound::new(live.smooth(enter).rest(leave), Property::Opacity);
    let mut state = WindowOpacity::new();
    state.bind(bound, 0.0, false, true, Some(wake));
    assert_eq!(state.current(), 0.8);
    assert!(!state.is_animating());

    // Live write wakes the subscriber and sets live_dirty until polled.
    live.set(0.2);
    assert_eq!(wakes.load(Ordering::Relaxed), 1);
    assert!(state.take_wake());
    assert!(state.has_pending_live());

    state.step(0.05, false, true);
    assert!(!state.has_pending_live());
    assert!(state.is_animating());
    // Step further to observe leave spring moving downward and landing cleanly.
    state.step(0.1, false, true);
    assert!(state.current() < 0.8 && state.current() > 0.2);
    state.step(1.5, false, true);
    assert_eq!(state.current(), 0.2);
    assert!(!state.is_animating());

    // Out-of-range/infinite live writes clamp; NaN is rejected by LiveValue::encode.
    live.snap(f32::NEG_INFINITY);
    state.step(1.6, false, true);
    assert_eq!(state.current(), 0.0);
    assert!(!live.snap(f32::NAN));
    state.step(1.65, false, true);
    assert_eq!(state.current(), 0.0);
    live.snap(f32::INFINITY);
    state.step(1.7, false, true);
    assert_eq!(state.current(), 1.0);

    // Pulse transitions to active, holds, then returns to rest.
    live.pulse(0.3, 0.9, std::time::Duration::from_millis(100));
    state.step(2.0, false, true);
    assert!(state.is_animating());
    assert_eq!(state.target(), 0.9);
    state.step(2.12, false, true);
    state.step(4.0, false, true);
    assert_eq!(state.current(), 0.9);
    assert!(!state.is_animating());

    // Explicit `set` unbinds and deactivates subscription so future live writes never wake.
    let before = wakes.load(Ordering::Relaxed);
    state.set(OpacityRequest::new(0.5, None), 4.1, false, true);
    assert_eq!(state.current(), 0.5);
    live.set(0.1);
    assert_eq!(wakes.load(Ordering::Relaxed), before);

    // Linear Tween binding ramps smoothly.
    let tween = Tween::linear(0.0_f32, 1.0_f32, std::time::Duration::from_millis(200));
    state.bind(Bound::new(&tween, Property::Opacity), 5.0, false, true, None);
    state.step(5.1, false, true);
    assert!((state.current() - 0.5).abs() < 0.05, "got {}", state.current());
    state.step(5.3, false, true);
    assert_eq!(state.current(), 1.0);
    assert!(!state.is_animating());

    // Curve::tween smoothing works too.
    let eased = Live::new(1.0_f32);
    state.bind(
        Bound::new(eased.smooth_with(Curve::tween(0.2, Easing::LINEAR)), Property::Opacity),
        6.0,
        false,
        true,
        None,
    );
    eased.set(0.0);
    state.step(6.0, false, true);
    state.step(6.1, false, true);
    assert!((state.current() - 0.5).abs() < 1e-4, "got {}", state.current());
    state.step(6.25, false, true);
    assert_eq!(state.current(), 0.0);
    assert!(!state.is_animating());
}

#[test]
fn land_snaps_active_spring_and_occlude_policy_preserves_upward_fade_from_zero() {
    let mut state = WindowOpacity::new();
    state.set(OpacityRequest::new(0.0, None), 0.0, false, true);
    state.set(OpacityRequest::new(1.0, Some(Spring::new(0.3, 0.0))), 0.0, false, true);
    assert!(!should_land_opacity_on_occlude(state.current(), state.target(), state.is_animating()));
    assert!(should_land_opacity_on_occlude(0.5, 0.0, true));
    assert!(!should_land_opacity_on_occlude(0.5, 0.5, false));

    let landed = state.land();
    assert_eq!(landed, Some(1.0));
    assert!(!state.is_animating());
    assert_eq!(state.current(), 1.0);
}

#[test]
fn window_handle_opacity_clamps_updates_queues_and_ignores_closed_handle() {
    let handle = crate::WindowHandle::new("hud");
    assert_eq!(handle.opacity(), 1.0);

    // Instant set updates getter immediately and queues WakeEvent::Opacity.
    handle.set_opacity(0.4, None);
    assert_eq!(handle.opacity(), 0.4);
    handle.set_opacity(f32::NAN, None);
    assert_eq!(handle.opacity(), 1.0);
    handle.set_opacity(-5.0, None);
    assert_eq!(handle.opacity(), 0.0);
    handle.set_opacity(f32::INFINITY, None);
    assert_eq!(handle.opacity(), 1.0);

    // Spring set preserves current opacity until the host steps it.
    let spring = Spring::new(0.25, 0.0);
    handle.set_opacity(0.3, Some(spring));
    assert_eq!(handle.opacity(), 1.0);

    // Live binding publishes initial clamped value immediately.
    let live = Live::new(0.65_f32);
    handle.bind_opacity(live.smooth(spring));
    assert_eq!(handle.opacity(), 0.65);

    let events = handle.take_headless();
    assert_eq!(events.len(), 6);
    assert!(matches!(events[0], crate::window::WakeEvent::Opacity(0, r) if r.target == 0.4 && r.spring.is_none()));
    assert!(matches!(events[4], crate::window::WakeEvent::Opacity(0, r) if r.target == 0.3 && r.spring == Some(spring)));
    assert!(matches!(events[5], crate::window::WakeEvent::BindOpacity(0, _)));

    // Permanently closed handle drops further opacity calls without altering cached opacity.
    handle.mark_closed(None);
    handle.set_opacity(0.1, None);
    handle.bind_opacity(&live);
    assert_eq!(handle.opacity(), 0.65);
    assert!(!handle.headless_pending());
}

#[test]
fn tx_set_window_opacity_latches_clamped_value_and_resolved_spring() {
    fn view(_: &(), _: &mut crate::Cx<()>) -> crate::El { crate::el() }
    let mut rt = crate::Runtime::new((), view, (200.0, 120.0), crate::Env::default());

    // Default spring when no Tx::motion / Tx::color_motion is set; last call wins.
    rt.update(|_, tx| {
        tx.set_window_opacity(0.9);
        tx.set_window_opacity(0.4);
    });
    assert_eq!(
        rt.core_mut().host.window_opacity.take(),
        Some(OpacityRequest::new(0.4, Some(crate::tok::motion::DEFAULT))),
    );

    // Tx::color_motion used when Tx::motion is absent.
    let color_s = Spring::new(0.18, 0.0);
    rt.update(|_, tx| {
        tx.color_motion(color_s);
        tx.set_window_opacity(1.5);
    });
    assert_eq!(
        rt.core_mut().host.window_opacity.take(),
        Some(OpacityRequest::new(1.0, Some(color_s))),
    );

    // Tx::motion overrides Tx::color_motion.
    let motion_s = Spring::new(0.42, 0.0);
    rt.update(|_, tx| {
        tx.color_motion(color_s);
        tx.motion(motion_s);
        tx.set_window_opacity(-0.2);
    });
    assert_eq!(
        rt.core_mut().host.window_opacity.take(),
        Some(OpacityRequest::new(0.0, Some(motion_s))),
    );

    // Tx::instant and Reduce Motion snap (spring = None), and NaN maps to 1.0.
    rt.update(|_, tx| {
        tx.instant();
        tx.set_window_opacity(f32::NAN);
    });
    assert_eq!(
        rt.core_mut().host.window_opacity.take(),
        Some(OpacityRequest::new(1.0, None)),
    );

    rt.set_system_reduced_motion(true);
    rt.frame(0.0);
    rt.update(|_, tx| {
        tx.motion(motion_s);
        tx.set_window_opacity(0.25);
    });
    assert_eq!(
        rt.core_mut().host.window_opacity.take(),
        Some(OpacityRequest::new(0.25, None)),
    );
}