//! Per-animation settle thresholds (`Anim::rest_within` / `AnimExt::rest_within`).
use rune_motion::prelude::*;
use rune_motion::{MotionEvent, PropClass};

const DT: f64 = 1.0 / 120.0;

fn run_offset_slide(scale: f32, anim: Anim) -> (usize, Vec<f32>, Vec2, Vec2) {
    let mut store = AnimationStore::new();
    store.set_pixel_scale(scale);
    let node = NodeId(1);
    store.set(node, prop::OFFSET, Vec2::new(-390.0, 0.0));
    store.tick_at(0.0);
    store.animate_with_velocity(node, prop::OFFSET, Vec2::ZERO, Vec2::ZERO, anim);

    let mut samples = Vec::new();
    let mut frames = 0;
    while frames < 360 {
        frames += 1;
        store.tick_at(frames as f64 * DT);
        samples.push(store.get(node, prop::OFFSET).unwrap().x);
        if !store.is_animating(node, prop::OFFSET) {
            break;
        }
    }
    let final_pos = store.get(node, prop::OFFSET).unwrap();
    let final_vel = store.velocity(node, prop::OFFSET).unwrap();
    (frames, samples, final_pos, final_vel)
}

#[test]
fn anim_defaults_leave_rest_within_none_and_sanitize_invalid_values() {
    assert_eq!(Anim::INSTANT.rest_within, None);
    assert_eq!(Anim::new(Curve::Spring(Spring::SMOOTH)).rest_within, None);
    assert_eq!(Curve::tween_proportional(0.2, Easing::EASE_OUT).rest_within, None);

    let spring = Spring::new(0.3, 0.0);
    let custom = spring.rest_within(0.25);
    assert_eq!(custom.rest_within, Some(0.25));
    assert_eq!(custom.curve, Curve::Spring(spring));

    for bad in [0.0, -0.0, -1.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let cleared = custom.rest_within(bad);
        assert_eq!(cleared.rest_within, None, "expected None for {bad:?}");
        assert_eq!(cleared, Anim::from(spring));
    }
}

#[test]
fn coarser_threshold_settles_earlier_at_exact_target_with_zero_velocity() {
    let spring = Spring::new(0.3, 0.0);
    let scale = 2.0;
    let half_px = 0.5 / scale;

    let (default_frames, default_samples, def_pos, def_vel) =
        run_offset_slide(scale, Anim::from(spring));
    let (custom_frames, custom_samples, cur_pos, cur_vel) =
        run_offset_slide(scale, spring.rest_within(half_px));

    // Default PropClass::Spatial and Spring::settling_duration_from keep their coupled
    // (pos, 10 * pos) thresholds unchanged (~0.714 s, 86 frames at 120 Hz).
    let expected_default =
        (spring.settling_duration_from(-390.0, 0.0, 0.0, PropClass::Spatial.eps(scale).pos) as f64 / DT).ceil() as usize;
    let coupled_custom =
        (spring.settling_duration_from(-390.0, 0.0, 0.0, half_px) as f64 / DT).ceil() as usize;
    assert_eq!(default_frames, expected_default);
    // Position-only rest_within settles without the 4-frame quarter-pixel speed tail
    // (~0.464 s, 56 frames vs coupled ~0.498 s, 60 frames).
    assert!(
        custom_frames < coupled_custom,
        "position-only rest_within ({custom_frames}) must settle earlier than speed-coupled ({coupled_custom})"
    );
    let last_outside_frame = custom_samples
        .iter()
        .rposition(|x| x.abs() >= half_px)
        .expect("slide starts well outside half_px")
        + 1;
    assert!(
        custom_frames - last_outside_frame <= 2,
        "must settle within <= 2 frames of last frame >= 0.5 device px: settle={custom_frames}, last_outside={last_outside_frame}"
    );
    assert!(
        default_frames - custom_frames >= 20,
        "expected >= 20 fewer 120 Hz frames: default={default_frames}, custom={custom_frames}"
    );

    // Trajectory before the settle frame is bit-for-bit identical to default.
    for i in 0..custom_frames - 1 {
        assert_eq!(
            custom_samples[i].to_bits(),
            default_samples[i].to_bits(),
            "frame {}: custom threshold must not alter in-flight curve",
            i + 1
        );
    }

    // Both snap cleanly to exact (target, 0) with no residual offset or velocity.
    assert_eq!(def_pos, Vec2::ZERO);
    assert_eq!(def_vel, Vec2::ZERO);
    assert_eq!(cur_pos, Vec2::ZERO);
    assert_eq!(cur_vel, Vec2::ZERO);
}

#[test]
fn invalid_thresholds_including_direct_field_writes_match_default() {
    let spring = Spring::new(0.3, 0.0);
    let (default_frames, default_samples, _, _) = run_offset_slide(2.0, Anim::from(spring));

    for bad in [0.0, -0.0, -0.5, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let via_builder = spring.rest_within(bad);
        let (frames_b, samples_b, pos_b, vel_b) = run_offset_slide(2.0, via_builder);
        assert_eq!(frames_b, default_frames, "builder {bad:?} must match default");
        assert_eq!(samples_b, default_samples);
        assert_eq!((pos_b, vel_b), (Vec2::ZERO, Vec2::ZERO));

        let mut direct = Anim::from(spring);
        direct.rest_within = Some(bad);
        let (frames_d, samples_d, pos_d, vel_d) = run_offset_slide(2.0, direct);
        assert_eq!(frames_d, default_frames, "direct field {bad:?} must match default");
        assert_eq!(samples_d, default_samples);
        assert_eq!((pos_d, vel_d), (Vec2::ZERO, Vec2::ZERO));
    }
}

#[test]
fn tighter_threshold_settles_later_than_default() {
    let spring = Spring::new(0.3, 0.0);
    let (default_frames, _, _, _) = run_offset_slide(2.0, Anim::from(spring));
    let (tight_frames, _, pos, vel) = run_offset_slide(2.0, spring.rest_within(1e-4));
    assert!(tight_frames > default_frames, "tight={tight_frames} must exceed default={default_frames}");
    assert_eq!((pos, vel), (Vec2::ZERO, Vec2::ZERO));
}

#[test]
fn already_within_threshold_snaps_on_first_tick_and_emits_events() {
    let mut store = AnimationStore::new();
    let node = NodeId(7);
    store.set(node, prop::OFFSET, Vec2::new(-0.1, 0.0));
    store.tick_at(0.0);
    let anim = Spring::new(0.3, 0.0).rest_within(0.25).completion(42);
    let track = store.animate(node, prop::OFFSET, Vec2::ZERO, anim);

    // Even between ticks, sampling sees exact (target, 0).
    assert_eq!(store.sample(node, prop::OFFSET), Some(Vec2::ZERO));
    assert_eq!(store.sample_velocity(node, prop::OFFSET), Some(Vec2::ZERO));

    store.tick_at(0.0);
    assert!(!store.running());
    assert!(!store.is_animating(node, prop::OFFSET));
    assert_eq!(store.get(node, prop::OFFSET), Some(Vec2::ZERO));
    assert_eq!(store.velocity(node, prop::OFFSET), Some(Vec2::ZERO));
    assert!(store.events().contains(&MotionEvent::Settled { track, node, prop: prop::OFFSET.id }));
    assert!(store.events().contains(&MotionEvent::Completed {
        token: 42,
        node,
        prop: prop::OFFSET.id,
        finished: true,
    }));
}

#[test]
fn extreme_f32_max_threshold_does_not_overflow_velocity_or_produce_nan() {
    for spring in [Spring::new(0.3, 0.0), Spring::new(0.3, 0.3), Spring::new(0.3, -0.3)] {
        let (frames, _, pos, vel) = run_offset_slide(2.0, spring.rest_within(f32::MAX));
        assert_eq!(frames, 1, "f32::MAX threshold settles immediately for {spring:?}");
        assert_eq!(pos, Vec2::ZERO);
        assert_eq!(vel, Vec2::ZERO);
    }
}

#[test]
fn underdamped_overdamped_and_decay_honor_rest_within() {
    for spring in [Spring::new(0.3, 0.25), Spring::new(0.3, -0.3)] {
        let (def_f, _, _, _) = run_offset_slide(2.0, Anim::from(spring));
        let (cus_f, _, pos, vel) = run_offset_slide(2.0, spring.rest_within(0.5));
        assert!(cus_f < def_f, "{spring:?}: custom={cus_f} must be < default={def_f}");
        assert_eq!((pos, vel), (Vec2::ZERO, Vec2::ZERO));
    }

    let step_decay = |anim: Anim| -> (usize, f32, f32) {
        let mut s = AnimationStore::new();
        s.set_pixel_scale(2.0);
        let n = NodeId(9);
        s.set(n, prop::BLUR, 0.0);
        s.tick_at(0.0);
        s.animate_with_velocity(n, prop::BLUR, 0.0, 200.0, anim);
        let mut f = 0;
        while f < 1000 {
            f += 1;
            s.tick_at(f as f64 * DT);
            if !s.is_animating(n, prop::BLUR) {
                break;
            }
        }
        (f, s.get(n, prop::BLUR).unwrap(), s.velocity(n, prop::BLUR).unwrap())
    };
    let (def_f, def_x, def_v) = step_decay(Anim::from(Curve::Decay(Decay::IOS_FAST)));
    let (cus_f, cus_x, cus_v) = step_decay(Curve::Decay(Decay::IOS_FAST).rest_within(0.5));
    assert!(cus_f < def_f, "decay custom={cus_f} must be < default={def_f}");
    assert_eq!(cus_x, def_x, "decay lands on exact projected rest point");
    assert_eq!(def_v, 0.0);
    assert_eq!(cus_v, 0.0);
}

#[test]
fn delayed_animation_preserves_rest_within_when_due() {
    let run_delayed = |anim: Anim| -> (usize, Vec2, Vec2) {
        let mut s = AnimationStore::new();
        s.set_pixel_scale(2.0);
        let n = NodeId(3);
        s.set(n, prop::OFFSET, Vec2::new(-390.0, 0.0));
        s.tick_at(0.0);
        s.animate(n, prop::OFFSET, Vec2::ZERO, anim.delay(0.1));
        let mut f = 0;
        while f < 360 {
            f += 1;
            s.tick_at(f as f64 * DT);
            if !s.is_animating(n, prop::OFFSET) {
                break;
            }
        }
        (f, s.get(n, prop::OFFSET).unwrap(), s.velocity(n, prop::OFFSET).unwrap())
    };

    let spring = Spring::new(0.3, 0.0);
    let (def_f, _, _) = run_delayed(Anim::from(spring));
    let (cus_f, pos, vel) = run_delayed(spring.rest_within(0.25));
    assert!(def_f - cus_f >= 20, "delayed custom={cus_f} must beat default={def_f}");
    assert_eq!((pos, vel), (Vec2::ZERO, Vec2::ZERO));
}

#[test]
fn delayed_default_animation_still_uses_updated_pixel_scale() {
    let mut s = AnimationStore::new();
    s.set_pixel_scale(1.0);
    let n = NodeId(4);
    s.set(n, prop::OFFSET, Vec2::new(-100.0, 0.0));
    s.tick_at(0.0);
    // Exact binary fraction so `delay as f64` equals `0.0625` bit-for-bit.
    const DELAY: f32 = 0.0625;
    const DELAY_F64: f64 = 0.0625;
    s.animate(n, prop::OFFSET, Vec2::ZERO, Spring::new(0.3, 0.0).delay(DELAY));
    s.set_pixel_scale(4.0);
    s.tick_at(DELAY_F64);

    let mut ref_store = AnimationStore::new();
    ref_store.set_pixel_scale(4.0);
    ref_store.set(n, prop::OFFSET, Vec2::new(-100.0, 0.0));
    ref_store.tick_at(DELAY_F64);
    ref_store.animate(n, prop::OFFSET, Vec2::ZERO, Spring::new(0.3, 0.0));
    ref_store.tick_at(DELAY_F64);

    let mut f = 0;
    while f < 300 && (s.is_animating(n, prop::OFFSET) || ref_store.is_animating(n, prop::OFFSET)) {
        f += 1;
        let t = DELAY_F64 + f as f64 * DT;
        s.tick_at(t);
        ref_store.tick_at(t);
        assert_eq!(s.is_animating(n, prop::OFFSET), ref_store.is_animating(n, prop::OFFSET));
    }
}

#[test]
fn animated_value_honors_and_retargets_with_rest_within() {
    let spring = Spring::new(0.3, 0.0);
    let mut def = Animated::new(-390.0f32).with_class(PropClass::Spatial);
    let mut cus = Animated::new(-390.0f32).with_class(PropClass::Spatial);
    def.animate_to(0.0, spring, 0.0);
    cus.animate_to(0.0, spring.rest_within(0.25), 0.0);
    assert!(cus.settle_time() < def.settle_time() - 0.15);
    let t_done = cus.settle_time();
    assert!(cus.is_settled(t_done));
    assert_eq!(cus.sample(t_done), 0.0);
    assert_eq!(cus.velocity(t_done), 0.0);

    // Retarget keeps the custom threshold.
    def.retarget(390.0, 0.1);
    cus.retarget(390.0, 0.1);
    assert!(cus.settle_time() < def.settle_time() - 0.15);
}

#[test]
fn scene_layout_anim_honors_rest_within() {
    let run_scene = |anim: LayoutAnim| -> usize {
        let mut scene = Scene::new();
        scene.set_pixel_scale(2.0);
        let id = NodeId(1);
        scene.insert(id, NodeSpec::new(Rect::new(0.0, 0.0, 100.0, 40.0)), Mount::Initial);
        scene.frame_at(0.0);
        scene.set_frame(id, Rect::new(390.0, 0.0, 100.0, 40.0), anim);
        let mut f = 0;
        while f < 360 {
            f += 1;
            scene.frame_at(f as f64 * DT);
            if !scene.store().is_animating(id, prop::FRAME) {
                break;
            }
        }
        assert_eq!(scene.get(id, prop::FRAME), Some(Rect::new(390.0, 0.0, 100.0, 40.0)));
        f
    };

    let spring = Spring::new(0.3, 0.0);
    let def_f = run_scene(LayoutAnim::new(spring));
    let cus_f = run_scene(LayoutAnim::new(spring.rest_within(0.25)));
    assert!(def_f - cus_f >= 20, "layout custom={cus_f} must beat default={def_f}");
}

#[test]
fn underdamped_rest_within_does_not_snap_early_on_zero_crossing_or_overshoot() {
    let spring = Spring::new(0.3, 0.3);
    let pos_eps = 0.5;
    let (frames, samples, final_pos, final_vel) = run_offset_slide(2.0, spring.rest_within(pos_eps));

    // Must cross x = 0 at high speed and reach a large positive overshoot rather than snapping at
    // the zero crossing.
    let max_overshoot = samples.iter().copied().fold(0.0f32, f32::max);
    assert!(
        max_overshoot > 10.0,
        "bouncy spring must not snap at first zero crossing: max_overshoot={max_overshoot}"
    );
    assert_eq!((final_pos, final_vel), (Vec2::ZERO, Vec2::ZERO));

    // Once settled, the remaining analytical trajectory stays within `pos_eps`.
    let settle_t = frames as f64 * DT;
    for i in 0..200 {
        let t = (settle_t + i as f64 * 0.002) as f32;
        let (x, _) = spring.sample(-390.0, 0.0, 0.0, t);
        assert!(
            x.abs() <= pos_eps + 1e-4,
            "future underdamped offset exceeded rest_within at t={t}: |{x}| > {pos_eps}"
        );
    }

    // Starting directly at the target with high velocity must also wait for the oscillation envelope.
    let mut store = AnimationStore::new();
    let node = NodeId(21);
    store.set(node, prop::OFFSET, Vec2::ZERO);
    store.tick_at(0.0);
    store.animate_with_velocity(
        node,
        prop::OFFSET,
        Vec2::ZERO,
        Vec2::new(500.0, 0.0),
        spring.rest_within(pos_eps),
    );
    let mut peak = 0.0f32;
    let mut impulse_frames = 0;
    while impulse_frames < 360 {
        impulse_frames += 1;
        store.tick_at(impulse_frames as f64 * DT);
        peak = peak.max(store.get(node, prop::OFFSET).unwrap().x.abs());
        if !store.is_animating(node, prop::OFFSET) {
            break;
        }
    }
    assert!(peak > 5.0, "zero-offset high-velocity impulse must not snap at t=0: peak={peak}");
    assert!(impulse_frames > 10, "impulse must run until envelope decays: frames={impulse_frames}");
    assert_eq!(store.get(node, prop::OFFSET), Some(Vec2::ZERO));
    assert_eq!(store.velocity(node, prop::OFFSET), Some(Vec2::ZERO));
}

#[test]
fn critical_and_overdamped_launched_past_target_wait_for_peak_and_tail() {
    let pos_eps = 0.5;
    for (spring, v0) in [(Spring::new(0.3, 0.0), 1000.0), (Spring::new(0.3, -0.3), 2000.0)] {
        let mut store = AnimationStore::new();
        let node = NodeId(22);
        store.set(node, prop::OFFSET, Vec2::new(-10.0, 0.0));
        store.tick_at(0.0);
        store.animate_with_velocity(
            node,
            prop::OFFSET,
            Vec2::ZERO,
            Vec2::new(v0, 0.0),
            spring.rest_within(pos_eps),
        );

        let mut samples = Vec::new();
        let mut frames = 0;
        while frames < 360 {
            frames += 1;
            store.tick_at(frames as f64 * DT);
            samples.push(store.get(node, prop::OFFSET).unwrap().x);
            if !store.is_animating(node, prop::OFFSET) {
                break;
            }
        }

        let max_overshoot = samples.iter().copied().fold(0.0f32, f32::max);
        assert!(
            max_overshoot > 5.0,
            "{spring:?} launched with v0={v0} must cross 0 and overshoot past peak: max={max_overshoot}"
        );
        let last_outside_frame = samples
            .iter()
            .rposition(|x| x.abs() >= pos_eps)
            .expect("overshoot exceeds pos_eps")
            + 1;
        assert!(
            frames - last_outside_frame <= 2,
            "{spring:?} must settle promptly once tail enters pos_eps: frames={frames}, last_outside={last_outside_frame}"
        );
        let settle_t = frames as f64 * DT;
        for i in 0..100 {
            let t = (settle_t + i as f64 * 0.005) as f32;
            let (x, _) = spring.sample(-10.0, v0, 0.0, t);
            assert!(
                x.abs() <= pos_eps + 1e-4,
                "{spring:?} exceeded rest_within after settle at t={t}: |{x}| > {pos_eps}"
            );
        }
        assert_eq!(store.get(node, prop::OFFSET), Some(Vec2::ZERO));
        assert_eq!(store.velocity(node, prop::OFFSET), Some(Vec2::ZERO));
    }
}

#[test]
fn overdamped_already_within_threshold_snaps_immediately() {
    for bounce in [-0.01, -0.3] {
        let mut store = AnimationStore::new();
        let node = NodeId(23);
        store.set(node, prop::OFFSET, Vec2::new(-0.1, 0.0));
        store.tick_at(0.0);
        store.animate_with_velocity(
            node,
            prop::OFFSET,
            Vec2::ZERO,
            Vec2::ZERO,
            Spring::new(0.3, bounce).rest_within(0.25),
        );
        store.tick_at(0.0);
        assert!(!store.is_animating(node, prop::OFFSET), "bounce={bounce} must settle at t=0");
        assert_eq!(store.get(node, prop::OFFSET), Some(Vec2::ZERO));
        assert_eq!(store.velocity(node, prop::OFFSET), Some(Vec2::ZERO));
    }
}

#[test]
fn decay_rest_within_settles_at_position_threshold() {
    let decay = Decay::IOS_FAST;
    let pos_eps = 0.5;
    let mut store = AnimationStore::new();
    let node = NodeId(24);
    store.set(node, prop::BLUR, 0.0);
    store.tick_at(0.0);
    store.animate_with_velocity(
        node,
        prop::BLUR,
        0.0,
        200.0,
        Curve::Decay(decay).rest_within(pos_eps),
    );

    let mut samples = Vec::new();
    let mut frames = 0;
    while frames < 360 {
        frames += 1;
        store.tick_at(frames as f64 * DT);
        samples.push(store.get(node, prop::BLUR).unwrap());
        if !store.is_animating(node, prop::BLUR) {
            break;
        }
    }
    let rest_x = store.get(node, prop::BLUR).unwrap();
    let expected_rest = 200.0 / decay.rate;
    assert!((rest_x - expected_rest).abs() < 1e-3, "rest_x={rest_x}, expected={expected_rest}");
    assert_eq!(store.velocity(node, prop::BLUR), Some(0.0));

    let last_outside_frame = samples
        .iter()
        .rposition(|x| (x - rest_x).abs() >= pos_eps)
        .expect("decay starts outside pos_eps")
        + 1;
    assert!(
        frames - last_outside_frame <= 2,
        "decay must settle within <= 2 frames of |x - target| <= {pos_eps}: frames={frames}, last_outside={last_outside_frame}"
    );
    let analytic_rem = (200.0 / decay.rate) * (-decay.rate * (frames as f32 * DT as f32)).exp();
    assert!(analytic_rem <= pos_eps + 1e-4, "remaining decay offset={analytic_rem} > {pos_eps}");

    // Already within pos_eps (|a| = 2 / 10.05 ≈ 0.199 < 0.5) and f32::MAX settle immediately.
    for (v0, eps) in [(2.0, pos_eps), (200.0, f32::MAX)] {
        let mut s = AnimationStore::new();
        s.set(node, prop::BLUR, 0.0);
        s.tick_at(0.0);
        s.animate_with_velocity(node, prop::BLUR, 0.0, v0, Curve::Decay(decay).rest_within(eps));
        s.tick_at(0.0);
        assert!(!s.is_animating(node, prop::BLUR), "v0={v0} eps={eps} must settle at t=0");
        assert_eq!(s.velocity(node, prop::BLUR), Some(0.0));
        assert!((s.get(node, prop::BLUR).unwrap() - v0 / decay.rate).abs() < 1e-4);
    }
}
