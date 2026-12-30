use super::*;
#[test]
fn sequence_delays_interpolates_holds_and_finishes_without_restarting() {
    const BEATS: &[Beat] = &[
        Beat::new(0.0).opacity(0.0).scale(0.8),
        Beat::new(0.3).easing(Easing::LINEAR),
        Beat::new(0.6).opacity(0.5).scale(1.1).easing(Easing::LINEAR),
        Beat::new(0.9).easing(Easing::LINEAR),
    ];
    let spec = LoopSpec::sequence(Sequence::new(BEATS).delay(0.2));
    let mut track = LoopTrack::new(spec, 4.0);
    assert_eq!(track.pending_start(4.0), Some(4.2));
    assert!(!track.active(4.1));
    let pose = track.pose(4.35, false).unwrap();
    assert!((pose.opacity - 0.5).abs() < 1e-5 && (pose.scale - 0.9).abs() < 1e-5);
    track.retime(spec, 4.35);
    assert_eq!(track.pose(4.35, false).unwrap(), pose);
    assert!(track.active(4.35));
    assert!(!track.active(5.2));
    assert_eq!(track.pose(5.2, false).unwrap().opacity, 1.0);
    assert_eq!(track.pose(4.35, true).unwrap().scale, 1.0);
    track.finish();
    assert!(!track.active(4.35));
    assert_eq!(track.pending_start(4.0), None);
    assert_eq!(track.pose(4.35, false).unwrap().scale, 1.0);
}
#[test]
fn a_finished_sequence_stays_done_when_enabled_again() {
    const BEATS: &[Beat] = &[Beat::new(0.0).opacity(0.0), Beat::new(0.5).opacity(1.0)];
    let spec = LoopSpec::sequence(Sequence::new(BEATS).delay(0.2));
    let mut t = LoopTrack::new(spec, 0.0);
    t.finish();
    assert!(!t.active(0.3), "a finished sequence asks for no frames");
    assert_eq!(t.pending_start(0.3), None);
    assert_eq!(t.pose(0.3, false).unwrap().opacity, 1.0, "and holds its last pose");
    t.advance(1.0);
    assert_eq!(t.pose(0.3, false).unwrap().opacity, 1.0, "a sequence keeps its place");
    t.enabled(false, 1.0);
    assert!(!t.active(10.0), "cooled to rest");
    t.enabled(true, 2.0);
    assert_eq!(t.pending_start(2.0), None, "enabling again doesn't wait on a delay");
    assert!(!t.active(2.1), "and asks for no frames");
    assert_eq!(t.pose(2.1, false).unwrap().opacity, 1.0, "holding its last pose");
    assert_eq!(t.pose(0.3, false).unwrap().opacity, 1.0, "it never replays");
}
#[test]
fn a_sequence_that_ran_out_while_cooled_rests_instead_of_replaying() {
    const BEATS: &[Beat] = &[Beat::new(0.0).opacity(0.0), Beat::new(0.5).opacity(1.0)];
    let spec = LoopSpec::sequence(Sequence::new(BEATS).delay(0.2));
    let mut t = LoopTrack::new(spec, 0.0);
    assert!(t.active(0.5), "playing until 0.7");
    t.enabled(false, 0.5);
    assert!(!t.active(0.5), "cooled to rest");
    t.enabled(true, 2.0);
    assert_eq!(t.pending_start(2.0), None, "the delay is not paid again");
    assert!(!t.active(2.1));
    assert_eq!(t.pose(2.1, false).unwrap().opacity, 1.0, "it rests where it ran out");
}
#[test]
fn enabling_a_cooled_sequence_carries_on_from_its_presented_phase() {
    const BEATS: &[Beat] = &[
        Beat::new(0.0).opacity(0.0).easing(Easing::LINEAR),
        Beat::new(1.0).opacity(1.0).easing(Easing::LINEAR),
    ];
    let spec = LoopSpec::sequence(Sequence::new(BEATS).delay(0.2));
    let mut t = LoopTrack::new(spec, 0.0);
    let cooled = t.phase(0.7);
    assert!((cooled - 0.5).abs() < 1e-9, "mid-run, half way");
    t.enabled(false, 0.7);
    assert!(!t.active(0.7), "cooled to rest");
    t.enabled(true, 0.9);
    assert!(t.active(0.9), "it warms back up and asks for frames");
    assert_eq!(t.pending_start(0.9), None, "it does not wait out the delay again");
    assert!((t.phase(0.9) - 0.7).abs() < 1e-9, "it carries on from where it had reached");
    assert!(
        (t.pose(0.9, false).unwrap().opacity - 0.7).abs() < 1e-5,
        "presenting the pose its phase reached, not its first pose"
    );
    assert!(!t.active(1.3), "and still ends where its own clock does");
    assert_eq!(t.pose(1.3, false).unwrap().opacity, 1.0);
}
#[test]
fn enabling_leaves_a_looping_tracks_phase_alone() {
    let specs = [
        LoopSpec::opacity(1.0, 0.0, 0.2, 0.8),
        LoopSpec::rotation(0.9),
        LoopSpec::slide(2.0, [-1.0, 0.0], [3.0, 0.0]),
    ];
    for spec in specs {
        let mut cooled = LoopTrack::new(spec, 0.0);
        let plain = LoopTrack::new(spec, 0.0);
        cooled.enabled(false, 0.4);
        assert!(cooled.active(0.41), "cooling keeps its settle frames");
        cooled.enabled(true, 1.1);
        for i in 0..50 {
            let now = 1.1 + i as f64 * 0.037;
            assert_eq!(cooled.phase(now), plain.phase(now), "{spec:?} keeps its phase");
            assert_eq!(cooled.active(now), plain.active(now));
            assert_eq!(cooled.pending_start(now), plain.pending_start(now));
        }
        assert!((cooled.sample(5.0, false) - plain.sample(5.0, false)).abs() < 1e-6);
        match (cooled.offset(5.0, false), plain.offset(5.0, false)) {
            (Some(warmed), Some(never)) => {
                assert!((warmed[0] - never[0]).abs() < 1e-6, "its amplitude warms back to full");
            }
            (None, None) => {}
            _ => panic!("the same spec asks for the same offsets"),
        }
    }
}
#[test]
fn a_delayed_loop_shifts_and_advances_its_start() {
    let mut t = LoopTrack::new(LoopSpec::opacity(1.0, 2.0, 0.0, 1.0), 3.0);
    assert_eq!(t.pending_start(3.0), Some(5.0));
    t.shift(0.5);
    assert_eq!(t.pending_start(3.0), Some(5.5), "a clock shift moves the start with it");
    t.advance(0.25);
    assert_eq!(t.pending_start(3.0), Some(5.25), "time the clock didn't see starts it sooner");
    assert!(!t.active(5.0));
    assert!(t.active(5.25));
}
#[test]
fn cycle_preserves_wall_phase_stops_still_and_cadence() {
    let c = Cycle { period: 1.7, phase: 0.3, stops: &[(0.0, 0.2), (0.2, 1.0), (0.7, 0.1), (1.0, 0.2)], still: 0.4, fps: 30.0 };
    let track = LoopTrack::new(LoopSpec::cycle(c), 4.0);
    for i in 0..200 {
        let wall = i as f64 * 0.037;
        assert_eq!(track.sample_at(4.0, wall, false), c.sample(wall));
        assert_eq!(track.sample_at(4.0, wall, true), c.still);
    }
    assert_eq!(track.frame_interval(), Some(1.0 / 30.0));
}
#[test]
fn delay_has_one_wake_and_no_active_frames() {
    let track = LoopTrack::new(LoopSpec::opacity(1.0, 2.0, 0.0, 1.0), 3.0);
    assert_eq!(track.pending_start(3.0), Some(5.0));
    assert!(!track.active(4.999));
    assert_eq!(track.sample(4.999, false), 0.0);
    assert_eq!(track.pending_start(5.0), None);
    assert!(track.active(5.0));
    assert_eq!(track.phase(5.0), 0.0);
}
#[test]
fn phase_continuity_and_clock_sampling() {
    let mut t = LoopTrack::new(LoopSpec::rotation(0.9), 4.0);
    for i in 0..200 {
        let now = 4.0 + i as f64 * 0.037;
        let before = t.phase(now);
        t.retime(LoopSpec::rotation(0.2 + (i % 9) as f64 * 0.1), now);
        assert!((before - t.phase(now)).abs() < 1e-12);
        assert_eq!(t.sample(now, false), t.sample(now, false));
    }
    assert_eq!(t.sample(100.0, true), 0.0);
}
#[test]
fn slide_sweeps_wraps_holds_midpoint_reduced_and_cools_to_rest() {
    let mut t = LoopTrack::new(LoopSpec::slide(2.0, [-1.0, 0.0], [3.0, 0.0]), 0.0);
    assert_eq!(t.offset(0.0, false), Some([-1.0, 0.0]));
    assert_eq!(t.offset(1.0, false), Some([1.0, 0.0]));
    assert_eq!(t.offset(2.0, false), t.offset(0.0, false));
    let xs: Vec<f32> = (0..200).map(|i| t.offset(i as f64 * 0.01, false).unwrap()[0]).collect();
    assert!(xs.windows(2).all(|w| w[1] >= w[0]), "a sweep only moves forward within a period");
    assert_eq!(t.offset(0.37, true), Some([1.0, 0.0]));
    assert_eq!(t.sample(0.37, false), 1.0, "a slide never changes opacity");
    assert_eq!(LoopTrack::new(LoopSpec::rotation(1.0), 0.0).offset(0.5, false), None);
    t.enabled(false, 1.0);
    assert!(t.active(1.01));
    assert!(!t.active(10.0));
    assert_eq!(t.offset(10.0, false), Some([0.0, 0.0]));
}
#[test]
fn a_linear_slide_sweeps_at_a_constant_speed_and_holds_its_midpoint_reduced() {
    let spec = LoopSpec::slide(2.0, [-1.0, 0.0], [3.0, 0.0]).easing(Easing::LINEAR);
    let t = LoopTrack::new(spec, 0.0);
    // 240 frames at 120 Hz: one period, each frame the same step forward.
    let xs: Vec<f32> = (0..240).map(|i| t.offset(i as f64 / 120.0, false).unwrap()[0]).collect();
    assert_eq!(xs[0], -1.0);
    for pair in xs.windows(2) {
        assert!((pair[1] - pair[0] - 4.0 / 240.0).abs() < 1e-4, "step {} -> {}", pair[0], pair[1]);
    }
    assert_eq!(t.offset(2.0, false), Some([-1.0, 0.0]), "wraps after a period");
    assert_eq!(t.offset(0.37, true), Some([1.0, 0.0]), "reduced motion holds the midpoint");
    assert_eq!(t.sample(0.37, false), 1.0);
    // The default stays ease-in-out, and naming it is the same spec.
    let eased = LoopSpec::slide(2.0, [-1.0, 0.0], [3.0, 0.0]);
    assert_eq!(eased.easing(Easing::LINEAR).easing(Easing::EASE_IN_OUT).kind,
        LoopKind::SlideEased { from: [-1.0, 0.0], to: [3.0, 0.0], easing: Easing::EASE_IN_OUT });
    let e = LoopTrack::new(eased, 0.0);
    let steps: Vec<f32> = (0..121).map(|i| e.offset(i as f64 / 120.0, false).unwrap()[0]).collect::<Vec<_>>()
        .windows(2).map(|w| w[1] - w[0]).collect();
    assert!(steps[60] > steps[0] * 4.0, "ease-in-out starts slow");
    assert_eq!(LoopSpec::rotation(1.0).easing(Easing::LINEAR), LoopSpec::rotation(1.0), "only slides take a curve");
}
#[test]
fn cooling_keeps_phase_and_settles() {
    let mut t = LoopTrack::new(LoopSpec::opacity(1.0, 0.0, 0.15, 0.65), 0.0);
    let before = t.sample(0.3, false);
    t.enabled(false, 0.3);
    assert_eq!(t.sample(0.3, false), before);
    assert!(t.active(0.31));
    assert!(!t.active(10.0));
    assert_eq!(t.sample(10.0, false), 0.15);
}
#[test]
fn clock_pause_scale_step_and_seek_match_reference() {
    let spec = LoopSpec::rotation(0.9);
    let t = LoopTrack::new(spec, 0.0);
    let mut clock = crate::ManualClock::new(120.0);
    for _ in 0..17 { clock.step(); }
    let first = t.sample(clock.now(), false);
    clock.pause();
    for _ in 0..40 { clock.step(); }
    assert_eq!(t.sample(clock.now(), false), first);
    clock.resume();
    clock.set_scale(0.25);
    clock.step();
    let reference = ((17.0 / 120.0 + 0.25 / 120.0) / 0.9) as f32 * core::f32::consts::TAU;
    assert!((t.sample(clock.now(), false) - reference).abs() < 1e-6);
    clock.seek(0.45);
    assert!((t.sample(clock.now(), false) - core::f32::consts::PI).abs() < 1e-6);
}
#[test]
fn repeating_sequence_wraps_holds_first_pose_reduced_cools_and_retimes_smoothly() {
    const BEATS: &[Beat] = &[
        Beat::new(0.0).opacity(0.4).scale(0.8),
        Beat::new(0.5).opacity(1.0).scale(1.0).easing(Easing::LINEAR),
        Beat::new(1.0).opacity(0.4).scale(0.8).easing(Easing::LINEAR),
    ];
    const FAST: &[Beat] = &[
        Beat::new(0.0).opacity(0.4).scale(0.8),
        Beat::new(0.25).opacity(1.0).scale(1.0).easing(Easing::LINEAR),
        Beat::new(0.5).opacity(0.4).scale(0.8).easing(Easing::LINEAR),
    ];
    let spec = LoopSpec::sequence(Sequence::new(BEATS).delay(0.2).repeating());
    let mut t = LoopTrack::new(spec, 1.0);
    assert!(!t.is_finite());
    assert_eq!(t.pending_start(1.0), Some(1.2));
    assert!(!t.active(1.1));
    assert!(t.active(1.2));
    // Wraps across multiple periods.
    let p1 = t.pose(1.45, false).unwrap();
    let p2 = t.pose(2.45, false).unwrap();
    assert!((p1.opacity - 0.7).abs() < 1e-5 && (p1.scale - 0.9).abs() < 1e-5);
    assert!((p2.opacity - p1.opacity).abs() < 1e-5 && (p2.scale - p1.scale).abs() < 1e-5);
    assert!(t.active(5.0), "repeating sequence stays active past its period");
    // Reduced motion holds the calm first pose.
    let red = t.pose(1.45, true).unwrap();
    assert_eq!((red.opacity, red.scale), (0.4, 0.8));
    assert_eq!(t.sample(1.45, true), 0.4);
    // finish() leaves periodic loops alone; advance() moves their rhythm.
    t.finish();
    assert!(t.active(1.45));
    t.advance(0.25);
    let peak = t.pose(1.45, false).unwrap();
    assert!((peak.opacity - 1.0).abs() < 1e-5 && (peak.scale - 1.0).abs() < 1e-5);
    // Retiming preserves presented phase.
    let before = t.phase(1.6);
    t.retime(LoopSpec::sequence(Sequence::new(FAST).repeating()), 1.6);
    assert!((t.phase(1.6) - before).abs() < 1e-9);
    // Cooling via enabled(false) eases opacity and scale smoothly toward neutral (1.0, 1.0).
    let at_cool = t.pose(2.0, false).unwrap();
    t.enabled(false, 2.0);
    assert_eq!(t.pose(2.0, false).unwrap(), at_cool);
    assert!(t.active(2.01), "cooling keeps settle frames");
    assert!(!t.active(10.0), "settled cooled track stops asking for frames");
    let rested = t.pose(10.0, false).unwrap();
    assert!((rested.opacity - 1.0).abs() < 1e-5 && (rested.scale - 1.0).abs() < 1e-5);
}
#[test]
fn finite_slide_plays_n_periods_and_rests_at_end_pose() {
    let linear = LoopSpec::slide(0.5, [0.0, 0.0], [2.0, 0.0]).easing(Easing::LINEAR);
    // n = 0 rests immediately at `to` with no active frames and no pending wake.
    let zero = LoopTrack::with_times(LoopSpec { delay: 0.2, ..linear }, 0, 1.0);
    assert!(zero.is_finite());
    assert_eq!(zero.times(), Some(0));
    assert!(!zero.active(1.0));
    assert_eq!(zero.pending_start(1.0), None);
    assert_eq!(zero.phase(1.0), 1.0);
    assert_eq!(zero.offset(1.0, false), Some([2.0, 0.0]));
    assert_eq!(zero.offset(1.0, true), Some([2.0, 0.0]));

    // n = 1 with delay waits, sweeps once, and rests at `to`.
    let delayed = LoopSpec { delay: 0.1, ..linear };
    let once = LoopTrack::with_times(delayed, 1, 2.0);
    assert_eq!(once.pending_start(2.0), Some(2.1));
    assert!(!once.active(2.05));
    assert_eq!(once.offset(2.05, false), Some([0.0, 0.0]));
    assert!(once.active(2.1));
    assert!((once.offset(2.35, false).unwrap()[0] - 1.0).abs() < 1e-5);
    assert!(once.active(2.59));
    assert!(!once.active(2.6), "inactive once total duration elapses");
    assert_eq!(once.phase(2.6), 1.0);
    assert_eq!(once.offset(2.6, false), Some([2.0, 0.0]));
    assert_eq!(once.offset(2.2, true), Some([2.0, 0.0]), "reduced motion lands at end pose");
    // advance() leaves finite slides alone; finish() lands them early.
    let mut early = LoopTrack::with_times(linear, 2, 0.0);
    early.advance(0.4);
    assert_eq!(early.phase(0.25), 0.5);
    early.finish();
    assert!(!early.active(0.25));
    assert_eq!(early.offset(0.25, false), Some([2.0, 0.0]));

    // n = 2 wraps after the first period and rests at `to` after the second.
    let twice = LoopTrack::with_times(linear, 2, 0.0);
    assert!((twice.offset(0.25, false).unwrap()[0] - 1.0).abs() < 1e-5);
    assert!(twice.active(0.5));
    assert_eq!(twice.phase(0.5), 0.0, "wraps at period 1");
    assert!((twice.offset(0.75, false).unwrap()[0] - 1.0).abs() < 1e-5);
    assert!(!twice.active(1.0), "stops after 2 periods");
    assert_eq!(twice.phase(1.0), 1.0);
    assert_eq!(twice.offset(1.0, false), Some([2.0, 0.0]));

    // Default eased slide works identically and retime_with_times restarts on change.
    let eased = LoopSpec::slide(0.5, [-1.0, 0.0], [3.0, 0.0]);
    let mut track = LoopTrack::with_times(eased, 1, 0.0);
    assert!((track.offset(0.25, false).unwrap()[0] - 1.0).abs() < 1e-5);
    assert!(!track.active(0.5));
    assert_eq!(track.offset(0.5, false), Some([3.0, 0.0]));
    // Unchanged (spec, times) is a no-op.
    track.retime_with_times(eased, Some(1), 1.0);
    assert!(!track.active(1.0));
    // Changing times restarts from now.
    track.retime_with_times(eased, Some(2), 1.0);
    assert!(track.active(1.25));
    assert!(!track.active(2.0));
    // Switching back to infinite resumes periodic wrapping.
    track.retime_with_times(eased, None, 2.0);
    assert!(!track.is_finite());
    assert_eq!(track.times(), None);
    assert!(track.active(10.0));

    // Non-slide loop kinds ignore `times`.
    let spin = LoopTrack::with_times(LoopSpec::rotation(1.0), 2, 0.0);
    assert!(!spin.is_finite());
    assert_eq!(spin.times(), None);
    assert!(spin.active(10.0));
    let _ = once.offset(3.0, false);
}
#[test]
fn a_sequence_blends_translate_and_rotate_and_only_moving_ones_report_motion() {
    const SHAKE: &[Beat] = &[
        Beat::new(0.0),
        Beat::new(0.1).translate(-4.0, 0.0).rotate(0.2).easing(Easing::LINEAR),
        Beat::new(0.2).easing(Easing::LINEAR),
    ];
    const FADE: &[Beat] = &[Beat::new(0.0).opacity(0.0), Beat::new(0.2)];
    let track = LoopTrack::new(LoopSpec::sequence(Sequence::new(SHAKE)), 0.0);
    let ([x, y], turn) = track.motion(0.05, false).unwrap();
    assert!((x + 2.0).abs() < 1e-5 && y == 0.0 && (turn - 0.1).abs() < 1e-5);
    assert_eq!(track.motion(0.5, false), Some(([0.0; 2], 0.0)));
    assert_eq!(LoopTrack::new(LoopSpec::sequence(Sequence::new(FADE)), 0.0).motion(0.1, false), None);
    // A one-shot sequence the element dropped lets go of its motion at once.
    let mut dropped = track;
    dropped.enabled(false, 0.05);
    assert_eq!(dropped.motion(0.05, false), None);
    // So does a repeating one: the element's own springs take it home, not a cooling tail.
    let mut looping = LoopTrack::new(LoopSpec::sequence(Sequence::new(SHAKE).repeating()), 0.0);
    assert!(looping.motion(0.15, false).is_some());
    looping.enabled(false, 0.1);
    assert_eq!(looping.motion(0.15, false), None);
    looping.enabled(true, 0.2);
    assert!(looping.motion(0.25, false).is_some());
}
#[test]
fn releasing_sequence_returns_to_neutral_rest_when_not_playing_and_leaves_default_unchanged() {
    const FLOURISH: &[Beat] = &[
        Beat::new(0.0).opacity(0.4).scale(0.8).translate(-4.0, 2.0).rotate(-0.5),
        Beat::new(0.4).opacity(0.6).scale(1.2).translate(8.0, -6.0).rotate(core::f32::consts::PI).easing(Easing::LINEAR),
    ];
    let held = Sequence::new(FLOURISH).delay(0.2);
    let released = Sequence::new(FLOURISH).delay(0.2).release();
    // Default one-shot still rests at its last beat; release rests at neutral.
    assert_eq!(held.rest(), FLOURISH[1]);
    let rest = released.rest();
    assert_eq!((rest.opacity, rest.scale, rest.translate, rest.rotate), (1.0, 1.0, [0.0, 0.0], 0.0));
    assert!(released.moves());

    let spec = LoopSpec::sequence(released);
    let mut track = LoopTrack::new(spec, 1.0);
    assert!(track.is_finite());
    // Before delay (CSS animation-fill-mode: none): neutral rest pose, asleep with one wake.
    assert_eq!(track.pending_start(1.0), Some(1.2));
    assert!(!track.active(1.1));
    assert_eq!(track.pose(1.1, false), Some(rest));
    assert_eq!(track.sample(1.1, false), 1.0);
    assert_eq!(track.motion(1.1, false), Some(([0.0, 0.0], 0.0)));
    // At start and mid-play: active and sampling beats.
    assert!(track.active(1.2));
    assert_eq!(track.pose(1.2, false), Some(FLOURISH[0]));
    let mid = track.pose(1.4, false).unwrap();
    assert!((mid.opacity - 0.5).abs() < 1e-5 && (mid.scale - 1.0).abs() < 1e-5);
    assert!((mid.translate[0] - 2.0).abs() < 1e-5 && (mid.translate[1] + 2.0).abs() < 1e-5);
    assert!((mid.rotate - (core::f32::consts::PI - 0.5) * 0.5).abs() < 1e-5);
    // Unchanged spec does not restart.
    track.retime(spec, 1.4);
    assert_eq!(track.pose(1.4, false).unwrap(), mid);
    // At and after end: inactive, phase rests at 1.0, pose returns to neutral.
    assert!(!track.active(1.6));
    assert_eq!(track.pending_start(1.6), None);
    assert_eq!(track.phase(1.6), 1.0);
    assert_eq!(track.pose(1.6, false), Some(rest));
    assert_eq!(track.sample(1.6, false), 1.0);
    assert_eq!(track.motion(1.6, false), Some(([0.0, 0.0], 0.0)));
    // Reduce Motion rests immediately at neutral at any time.
    assert_eq!(track.pose(1.4, true), Some(rest));
    assert_eq!(track.sample(1.4, true), 1.0);
    assert_eq!(track.motion(1.4, true), Some(([0.0, 0.0], 0.0)));
    // finish() lands immediately at neutral and stays done when re-enabled.
    let mut settled = LoopTrack::new(spec, 1.0);
    settled.finish();
    assert!(!settled.active(1.4));
    assert_eq!(settled.pending_start(1.0), None);
    assert_eq!(settled.pose(1.4, false), Some(rest));
    settled.enabled(false, 1.4);
    settled.enabled(true, 1.5);
    assert!(!settled.active(1.5));
    assert_eq!(settled.pose(1.5, false), Some(rest));
    // Cooling mid-play lets go, re-enabling before end resumes and still releases on end.
    let mut cooled = LoopTrack::new(spec, 1.0);
    cooled.enabled(false, 1.3);
    assert!(!cooled.active(1.3));
    assert_eq!(cooled.pose(1.3, false), Some(rest));
    assert_eq!(cooled.motion(1.3, false), None);
    cooled.enabled(true, 1.4);
    assert!(cooled.active(1.4));
    assert!((cooled.pose(1.4, false).unwrap().opacity - 0.5).abs() < 1e-5);
    assert!(!cooled.active(1.6));
    assert_eq!(cooled.pose(1.6, false), Some(rest));
    // Switching between hold and release restarts the finite track.
    track.retime(LoopSpec::sequence(held), 2.0);
    assert_eq!(track.pending_start(2.0), Some(2.2));
    assert_eq!(track.pose(3.0, false), Some(FLOURISH[1]));
}
#[test]
fn rotation_fps_paces_interval_normalizes_preserves_phase_and_keeps_default() {
    // Default rotation stays at display rate with no independent timer.
    let plain = LoopSpec::rotation(1.0);
    assert_eq!(plain.kind, LoopKind::Rotation);
    assert_eq!(LoopTrack::new(plain, 0.0).frame_interval(), None);

    // Paced rotation carries its rate and reports the timer interval.
    let paced = LoopSpec::rotation(1.0).fps(24.0);
    assert_eq!(paced.kind, LoopKind::RotationPaced { fps: 24.0 });
    let mut track = LoopTrack::new(paced, 0.0);
    assert_eq!(track.frame_interval(), Some(1.0 / 24.0));
    assert!(!track.is_finite());
    assert_eq!(track.offset(0.25, false), None);
    assert_eq!(track.motion(0.25, false), None);
    assert_eq!(track.pose(0.25, false), None);
    assert!((track.sample(0.25, false) - core::f32::consts::FRAC_PI_2).abs() < 1e-6);
    assert_eq!(track.sample(0.25, true), 0.0, "reduced motion holds 0 rad");

    // Small positive values clamp to 1.0 Hz; DISPLAY_RATE, <= 0, and non-finite return to display rate.
    assert_eq!(LoopSpec::rotation(1.0).fps(0.25).kind, LoopKind::RotationPaced { fps: 1.0 });
    assert_eq!(LoopTrack::new(LoopSpec::rotation(1.0).fps(0.25), 0.0).frame_interval(), Some(1.0));
    for raw in [Cycle::DISPLAY_RATE, -12.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert_eq!(paced.fps(raw), plain, "raw {raw:?} returns to continuous rotation");
        let literal = LoopSpec { period: 1.0, delay: 0.0, kind: LoopKind::RotationPaced { fps: raw }, essential: false, follow_clock: false };
        assert_eq!(LoopTrack::new(literal, 0.0).frame_interval(), None, "literal {raw:?} normalizes");
    }
    let small_literal = LoopSpec { period: 1.0, delay: 0.0, kind: LoopKind::RotationPaced { fps: 0.25 }, essential: false, follow_clock: false };
    assert_eq!(LoopTrack::new(small_literal, 0.0).frame_interval(), Some(1.0));

    // Retiming between paced, continuous, and other periods/rates preserves presented phase.
    let before = track.phase(0.37);
    track.retime(LoopSpec::rotation(0.5).fps(12.0), 0.37);
    assert!((track.phase(0.37) - before).abs() < 1e-12);
    assert_eq!(track.frame_interval(), Some(1.0 / 12.0));
    let before = track.phase(0.61);
    track.retime(LoopSpec::rotation(0.5), 0.61);
    assert!((track.phase(0.61) - before).abs() < 1e-12);
    assert_eq!(track.frame_interval(), None);

    // Delayed paced rotation waits on pending_start, and with_times ignores times.
    let delayed = LoopSpec { delay: 0.5, ..paced };
    let dt_track = LoopTrack::with_times(delayed, 2, 1.0);
    assert!(!dt_track.is_finite());
    assert_eq!(dt_track.times(), None);
    assert_eq!(dt_track.pending_start(1.0), Some(1.5));
    assert!(!dt_track.active(1.4));
    assert!(dt_track.active(1.5));
    assert_eq!(dt_track.frame_interval(), Some(1.0 / 24.0));

    // Opacity cycles also accept `.fps(..)`; other loop kinds keep theirs unchanged.
    let c = Cycle { period: 1.0, phase: 0.0, stops: &[(0.0, 0.2), (1.0, 1.0)], still: 0.5, fps: Cycle::DISPLAY_RATE };
    let paced_cycle = LoopSpec::cycle(c).fps(24.0);
    assert_eq!(LoopTrack::new(paced_cycle, 0.0).frame_interval(), Some(1.0 / 24.0));
    assert_eq!(LoopTrack::new(paced_cycle.fps(Cycle::DISPLAY_RATE), 0.0).frame_interval(), None);
    let slide = LoopSpec::slide(1.0, [-1.0, 0.0], [2.0, 0.0]);
    assert_eq!(LoopTrack::new(slide.fps(24.0), 0.0).frame_interval(), Some(1.0 / 24.0));
    let fade = LoopSpec::opacity(1.0, 0.0, 0.2, 1.0);
    assert_eq!(fade.fps(24.0), fade);
}

#[test]
fn scale_loop_pulses_paces_cools_and_respects_reduced_motion() {
    let spec = LoopSpec::scale(1.0, 0.0, 0.8, 1.2);
    let mut track = LoopTrack::new(spec, 0.0);
    assert!(!track.is_finite());
    assert_eq!(track.frame_interval(), None);
    assert!((track.scale(0.0, false).unwrap() - 0.8).abs() < 1e-5);
    assert!((track.scale(0.5, false).unwrap() - 1.2).abs() < 1e-5);
    assert!((track.scale(1.0, false).unwrap() - 0.8).abs() < 1e-5);
    assert!((track.scale(0.5, true).unwrap() - 0.8).abs() < 1e-5);
    let paced = spec.fps(20.0);
    assert_eq!(paced.kind, LoopKind::ScalePaced { low: 0.8, high: 1.2, fps: 20.0 });
    assert_eq!(LoopTrack::new(paced, 0.0).frame_interval(), Some(1.0 / 20.0));
    assert_eq!(paced.fps(Cycle::DISPLAY_RATE), spec);
    track.retime(LoopSpec::scale(2.0, 0.0, 0.8, 1.2), 0.5);
    assert!((track.scale(0.5, false).unwrap() - 1.2).abs() < 1e-4);
    track.enabled(false, 0.5);
    assert!((track.scale(2.0, false).unwrap() - 1.0).abs() < 1e-3);
}

#[test]
fn shadow_sequence_repeating_release_hold_fps_and_reduced_motion() {
    use crate::{ShadowBeat, ShadowSequence};
    const RING: &[ShadowBeat] = &[
        ShadowBeat::new(0.0).offset(0.0, 1.0).blur(2.0).spread(0.0).alpha(0.6),
        ShadowBeat::new(1.0).offset(0.0, 1.0).blur(12.0).spread(10.0).alpha(0.0).easing(Easing::LINEAR),
    ];
    let seq = ShadowSequence::new(RING).repeating().fps(24.0);
    let spec = LoopSpec::shadow(seq);
    let mut track = LoopTrack::new(spec, 0.0);
    assert!(!track.is_finite());
    assert_eq!(track.frame_interval(), Some(1.0 / 24.0));
    let (mid, w) = track.shadow_pose(0.5, false).unwrap();
    assert!((mid.blur - 7.0).abs() < 1e-4);
    assert!((mid.spread - 5.0).abs() < 1e-4);
    assert!((mid.alpha - 0.3).abs() < 1e-4);
    assert_eq!(w, 1.0);
    let (red, rw) = track.shadow_pose(0.5, true).unwrap();
    assert_eq!(red, RING[0]);
    assert_eq!(rw, 1.0);
    track.enabled(false, 0.5);
    let (_, w_cool) = track.shadow_pose(2.0, false).unwrap();
    assert!(w_cool < 1e-3);

    const PULSE: &[Beat] = &[
        Beat::new(0.0).scale(0.8),
        Beat::new(0.5).scale(1.0).easing(Easing::LINEAR),
        Beat::new(1.0).scale(0.8).easing(Easing::LINEAR),
    ];
    let paced_seq = LoopSpec::sequence(Sequence::new(PULSE).repeating()).fps(30.0);
    assert_eq!(LoopTrack::new(paced_seq, 0.0).frame_interval(), Some(1.0 / 30.0));
    assert_eq!(LoopTrack::new(paced_seq.fps(0.0), 0.0).frame_interval(), None);

    let hold = LoopTrack::new(LoopSpec::shadow(ShadowSequence::new(RING)), 0.0);
    assert!(hold.is_finite());
    assert_eq!(hold.shadow_pose(2.0, false).unwrap().0, RING[1]);
    assert_eq!(hold.shadow_pose(0.5, true).unwrap().0, RING[1]);

    let rel = LoopTrack::new(LoopSpec::shadow(ShadowSequence::new(RING).delay(0.2).release()), 0.0);
    assert!(rel.is_finite());
    assert!(rel.shadow_pose(0.1, false).is_none());
    assert!(rel.shadow_pose(0.7, false).is_some());
    assert!(rel.shadow_pose(1.5, false).is_none());
    assert!(rel.shadow_pose(0.7, true).is_none());
}

#[test]
fn slide_fps_paces_normalizes_preserves_easing_phase_and_times() {
    let plain = LoopSpec::slide(2.0, [0.0, 0.0], [-0.5, 0.0]);
    assert_eq!(LoopTrack::new(plain, 0.0).frame_interval(), None);
    let eased = plain.easing(Easing::LINEAR);
    assert_eq!(LoopTrack::new(eased, 0.0).frame_interval(), None);

    // Chaining `.fps()` and `.easing()` produces identical specs in either order.
    let paced_a = plain.easing(Easing::LINEAR).fps(30.0);
    let paced_b = plain.fps(30.0).easing(Easing::LINEAR);
    assert_eq!(paced_a, paced_b);
    assert_eq!(
        paced_a.kind,
        LoopKind::SlidePaced { from: [0.0, 0.0], to: [-0.5, 0.0], easing: Easing::LINEAR, fps: 30.0 }
    );
    let mut track = LoopTrack::new(paced_a, 0.0);
    assert_eq!(track.frame_interval(), Some(1.0 / 30.0));
    assert_eq!(track.sample(0.5, false), 1.0);
    assert_eq!(track.offset(1.0, false), Some([-0.25, 0.0]));
    assert_eq!(track.offset(2.0, false), Some([0.0, 0.0]));
    assert_eq!(track.offset(0.3, true), Some([-0.25, 0.0]));

    // Sub-1 Hz clamps to 1.0 Hz; DISPLAY_RATE, <= 0, and non-finite return to unpaced variants.
    assert_eq!(LoopTrack::new(plain.fps(0.25), 0.0).frame_interval(), Some(1.0));
    for raw in [Cycle::DISPLAY_RATE, -15.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert_eq!(plain.fps(30.0).fps(raw), plain, "plain raw {raw:?}");
        assert_eq!(eased.fps(30.0).fps(raw), eased, "eased raw {raw:?}");
        let lit = LoopSpec {
            period: 2.0,
            delay: 0.0,
            kind: LoopKind::SlidePaced { from: [0.0, 0.0], to: [-0.5, 0.0], easing: Easing::LINEAR, fps: raw },
            essential: false,
            follow_clock: false,
        };
        assert_eq!(LoopTrack::new(lit, 0.0).frame_interval(), None, "literal {raw:?}");
    }
    let small_lit = LoopSpec {
        period: 2.0,
        delay: 0.0,
        kind: LoopKind::SlidePaced { from: [0.0, 0.0], to: [-0.5, 0.0], easing: Easing::LINEAR, fps: 0.1 },
        essential: false,
        follow_clock: false,
    };
    assert_eq!(LoopTrack::new(small_lit, 0.0).frame_interval(), Some(1.0));

    // Retiming between paced and continuous preserves phase with no jump.
    let before = track.phase(0.73);
    track.retime(LoopSpec::slide(4.0, [0.0, 0.0], [-0.5, 0.0]).easing(Easing::LINEAR).fps(60.0), 0.73);
    assert!((track.phase(0.73) - before).abs() < 1e-12);
    assert_eq!(track.frame_interval(), Some(1.0 / 60.0));
    let before = track.phase(1.1);
    track.retime(eased, 1.1);
    assert!((track.phase(1.1) - before).abs() < 1e-12);
    assert_eq!(track.frame_interval(), None);

    // Finite paced slide respects `with_times` and rests at `to`.
    let fin = LoopTrack::with_times(paced_a, 2, 0.0);
    assert!(fin.is_finite());
    assert_eq!(fin.times(), Some(2));
    assert_eq!(fin.frame_interval(), Some(1.0 / 30.0));
    assert!(fin.active(3.5));
    assert!(!fin.active(4.0));
    assert_eq!(fin.offset(4.0, false), Some([-0.5, 0.0]));
}

#[test]
fn slide_piecewise_dwell_remaining_handles_lead_mid_wrap_delay_retime_and_cooling() {
    const LEAD: &[[f32; 2]] = &[[0.0, 0.0], [0.20, 0.0], [1.0, 1.0]];
    let spec = LoopSpec::slide(10.0, [0.0, 0.0], [-1.0, 0.0]).easing(Easing::Piecewise(LEAD));
    let mut track = LoopTrack::new(spec, 0.0);

    // Leading dwell [0.0, 0.20) wakes at 0.20 * period, then returns None on the ramp.
    let end = f64::from(0.20f32) * 10.0;
    assert!((track.dwell_remaining(0.0).unwrap() - end).abs() < 1e-9);
    assert!((track.dwell_remaining(0.75).unwrap() - (end - 0.75)).abs() < 1e-9);
    assert_eq!(track.dwell_remaining(end), None);
    assert_eq!(track.dwell_remaining(end - 1e-12), None, "sub-epsilon guard prevents busy wake");
    assert_eq!(track.dwell_remaining(5.0), None);
    assert_eq!(track.dwell_remaining(f64::NAN), None);
    // Wraps cleanly back into the second cycle's dwell.
    assert!((track.dwell_remaining(10.0).unwrap() - end).abs() < 1e-9);

    // Works identically when paced via `.fps()`.
    let paced = LoopTrack::new(spec.fps(30.0), 0.0);
    assert!((paced.dwell_remaining(0.0).unwrap() - end).abs() < 1e-9);
    assert_eq!(paced.dwell_remaining(end), None);

    // Mid-cycle flat shelf [0.4, 0.6].
    const MID: &[[f32; 2]] = &[[0.0, 0.0], [0.4, 0.5], [0.6, 0.5], [1.0, 1.0]];
    let mid = LoopTrack::new(LoopSpec::slide(5.0, [0.0, 0.0], [-1.0, 0.0]).easing(Easing::Piecewise(MID)), 0.0);
    assert_eq!(mid.dwell_remaining(1.0), None);
    let mid_start = f64::from(0.4f32) * 5.0;
    let mid_end = f64::from(0.6f32) * 5.0;
    assert!((mid.dwell_remaining(mid_start).unwrap() - (mid_end - mid_start)).abs() < 1e-9);
    assert!((mid.dwell_remaining(2.5).unwrap() - (mid_end - 2.5)).abs() < 1e-9);
    assert_eq!(mid.dwell_remaining(mid_end), None);

    // Continuous wrap-around flat dwell: [0.8, 1.0] (y=0) wraps into [0.0, 0.2] (y=0).
    const WRAP_CONT: &[[f32; 2]] = &[[0.0, 0.0], [0.2, 0.0], [0.5, 1.0], [0.8, 0.0], [1.0, 0.0]];
    let wrap_spec = LoopSpec::slide(10.0, [0.0, 0.0], [-1.0, 0.0]).easing(Easing::Piecewise(WRAP_CONT));
    let wrap = LoopTrack::new(wrap_spec, 0.0);
    let expected_wrap = (1.0 - 0.85 + f64::from(0.2f32)) * 10.0;
    assert!((wrap.dwell_remaining(8.5).unwrap() - expected_wrap).abs() < 1e-7);

    // Finite wrap extends across iteration 0 -> 1, then clamps at the end of the final iteration.
    let fin_wrap = LoopTrack::with_times(wrap_spec, 2, 0.0);
    assert!((fin_wrap.dwell_remaining(8.5).unwrap() - expected_wrap).abs() < 1e-7);
    assert!((fin_wrap.dwell_remaining(18.5).unwrap() - 1.5).abs() < 1e-7);
    assert_eq!(fin_wrap.dwell_remaining(20.0), None);

    // Jumping wrap: [0.8, 1.0] holds y=1.0, wrapping to y=0.0 at 1.0 must wake at 1.0.
    const WRAP_JUMP: &[[f32; 2]] = &[[0.0, 0.0], [0.2, 0.0], [0.8, 1.0], [1.0, 1.0]];
    let jump = LoopTrack::new(LoopSpec::slide(10.0, [0.0, 0.0], [-1.0, 0.0]).easing(Easing::Piecewise(WRAP_JUMP)), 0.0);
    assert!((jump.dwell_remaining(8.5).unwrap() - 1.5).abs() < 1e-7);

    // Delay returns None before `since` (`pending_start` owns that wait), then dwells at `since`.
    let delayed = LoopTrack::new(LoopSpec { delay: 1.5, ..spec }, 0.0);
    assert_eq!(delayed.pending_start(0.0), Some(1.5));
    assert_eq!(delayed.dwell_remaining(0.0), None);
    assert!((delayed.dwell_remaining(1.5).unwrap() - end).abs() < 1e-9);

    // Retime (`phase0`), shift, and advance all preserve accurate remaining dwell.
    track.retime(LoopSpec::slide(20.0, [0.0, 0.0], [-1.0, 0.0]).easing(Easing::Piecewise(LEAD)), 1.0);
    let expected_retimed = (f64::from(0.20f32) - 0.1) * 20.0;
    assert!((track.dwell_remaining(1.0).unwrap() - expected_retimed).abs() < 1e-7);
    track.shift(5.0);
    assert!((track.dwell_remaining(6.0).unwrap() - expected_retimed).abs() < 1e-7);
    track.advance(0.5);
    assert!((track.dwell_remaining(6.0).unwrap() - (expected_retimed - 0.5)).abs() < 1e-7);

    // Cooling amplitude envelope does not sleep across the flat segment.
    let mut cooling = LoopTrack::new(spec, 0.0);
    cooling.enabled(false, 0.5);
    assert_eq!(cooling.dwell_remaining(0.55), None);

    // Entirely flat curve sleeps one period at a time without spinning or returning infinity.
    const ALL_FLAT: &[[f32; 2]] = &[[0.0, 0.5], [1.0, 0.5]];
    let flat = LoopTrack::new(LoopSpec::slide(4.0, [0.0, 0.0], [-1.0, 0.0]).easing(Easing::Piecewise(ALL_FLAT)), 0.0);
    assert!((flat.dwell_remaining(0.0).unwrap() - 4.0).abs() < 1e-9);
    assert!((flat.dwell_remaining(1.0).unwrap() - 3.0).abs() < 1e-9);
}

#[test]
fn slide_steps_dwell_remaining_wakes_on_step_boundaries() {
    use crate::StepPosition;
    let spec = LoopSpec::slide(1.0, [0.0, 0.0], [-1.0, 0.0]).easing(Easing::Steps(8, StepPosition::End));
    let mut track = LoopTrack::new(spec, 0.0);
    assert!((track.dwell_remaining(0.0).unwrap() - 0.125).abs() < 1e-9);
    assert!((track.dwell_remaining(0.05).unwrap() - 0.075).abs() < 1e-9);
    assert!((track.dwell_remaining(0.125).unwrap() - 0.125).abs() < 1e-9);
    assert!((track.dwell_remaining(0.9).unwrap() - 0.1).abs() < 1e-9);
    assert!((track.dwell_remaining(1.0).unwrap() - 0.125).abs() < 1e-9);
    assert_eq!(track.dwell_remaining(1.0 - 1e-12), None);
    let paced = LoopTrack::new(spec.fps(8.0), 0.0);
    assert!((paced.dwell_remaining(0.05).unwrap() - 0.075).abs() < 1e-9);
    let fin = LoopTrack::with_times(spec, 2, 0.0);
    assert!((fin.dwell_remaining(1.9).unwrap() - 0.1).abs() < 1e-9);
    assert_eq!(fin.dwell_remaining(2.0), None);
    let one = LoopTrack::new(LoopSpec::slide(2.0, [0.0, 0.0], [-1.0, 0.0]).easing(Easing::Steps(1, StepPosition::Start)), 0.0);
    assert!((one.dwell_remaining(0.0).unwrap() - 2.0).abs() < 1e-9);
    track.enabled(false, 0.2);
    assert_eq!(track.dwell_remaining(0.25), None);
}

#[test]
fn essential_builder_defaults_off_and_survives_fps_and_easing() {
    const BEATS: &[Beat] = &[Beat::new(0.0).opacity(0.2), Beat::new(1.0).opacity(1.0)];
    const SHADOWS: &[ShadowBeat] = &[ShadowBeat::new(0.0), ShadowBeat::new(1.0)];
    let specs = [
        LoopSpec::sequence(Sequence::new(BEATS)),
        LoopSpec::shadow(ShadowSequence::new(SHADOWS)),
        LoopSpec::cycle(Cycle { period: 1.0, phase: 0.0, stops: &[(0.0, 0.2), (1.0, 1.0)], still: 0.5, fps: 30.0 }),
        LoopSpec::opacity(1.0, 0.0, 0.2, 1.0),
        LoopSpec::scale(1.0, 0.0, 0.9, 1.1),
        LoopSpec::rotation(1.0),
        LoopSpec::conic_angle(1.0),
        LoopSpec::dash_phase(1.0),
        LoopSpec::slide(1.0, [0.0, 0.0], [1.0, 0.0]),
    ];
    for spec in specs {
        assert!(!spec.essential, "{:?} defaults to held under reduced motion", spec.kind);
        assert!(spec.held(true) && !spec.held(false));
        let on = spec.essential(true);
        assert!(on.essential && !on.held(true) && !on.held(false));
        assert_ne!(on, spec, "the flag is part of the spec a commit compares");
        assert_eq!(on.essential(false), spec);
        // Pacing and easing rewrite `kind` only, in either order.
        assert!(on.fps(24.0).essential && on.fps(Cycle::DISPLAY_RATE).essential && on.easing(Easing::LINEAR).essential);
        assert_eq!(spec.fps(24.0).essential(true), on.fps(24.0));
        assert_eq!(spec.easing(Easing::LINEAR).essential(true), on.easing(Easing::LINEAR));
        assert!(!LoopTrack::new(on, 0.0).held(true) && LoopTrack::new(spec, 0.0).held(true));
    }
}

#[test]
fn essential_tracks_sample_as_if_motion_were_not_reduced() {
    let cycle = Cycle { period: 1.0, phase: 0.0, stops: &[(0.0, 0.2), (0.5, 1.0), (1.0, 0.2)], still: 0.5, fps: 30.0 };
    const BEATS: &[Beat] = &[Beat::new(0.0).opacity(0.2).scale(0.8), Beat::new(1.0).opacity(1.0).scale(1.2).easing(Easing::LINEAR)];
    const SHADOWS: &[ShadowBeat] = &[ShadowBeat::new(0.0).blur(2.0), ShadowBeat::new(1.0).blur(10.0).easing(Easing::LINEAR)];
    let specs = [
        LoopSpec::cycle(cycle),
        LoopSpec::opacity(1.0, 0.0, 0.2, 1.0),
        LoopSpec::rotation(1.0).fps(30.0),
        LoopSpec::conic_angle(1.0).fps(30.0),
        LoopSpec::dash_phase(1.0).fps(30.0),
        LoopSpec::scale(1.0, 0.0, 0.9, 1.1),
        LoopSpec::slide(1.0, [0.0, 0.0], [1.0, 0.0]).easing(Easing::LINEAR),
        LoopSpec::sequence(Sequence::new(BEATS).repeating()),
        LoopSpec::sequence(Sequence::new(BEATS)),
        LoopSpec::shadow(ShadowSequence::new(SHADOWS).repeating()),
    ];
    for spec in specs {
        let (held, kept) = (LoopTrack::new(spec, 0.0), LoopTrack::new(spec.essential(true), 0.0));
        let now = 0.3;
        // An essential track ignores the window's flag; a held one differs from its running self.
        assert_eq!(kept.sample_at(now, now, true), kept.sample_at(now, now, false), "{:?}", spec.kind);
        assert_eq!(kept.scale(now, true), kept.scale(now, false));
        assert_eq!(kept.offset(now, true), kept.offset(now, false));
        assert_eq!(kept.pose(now, true), kept.pose(now, false));
        assert_eq!(kept.shadow_pose(now, true), kept.shadow_pose(now, false));
        assert_eq!(kept.sample_at(now, now, false), held.sample_at(now, now, false));
        let moved = held.sample_at(now, now, true) != held.sample_at(now, now, false)
            || held.scale(now, true) != held.scale(now, false)
            || held.offset(now, true) != held.offset(now, false)
            || held.pose(now, true) != held.pose(now, false)
            || held.shadow_pose(now, true) != held.shadow_pose(now, false);
        assert!(moved, "{:?}: a held track holds its calm pose", spec.kind);
        assert!(!kept.held_still(now, true) && !held.held_still(now, false));
    }
}

#[test]
fn held_still_waits_for_the_cooling_envelope_on_kinds_that_use_it() {
    let cycle = Cycle { period: 1.0, phase: 0.0, stops: &[(0.0, 0.2), (1.0, 1.0)], still: 0.5, fps: 30.0 };
    const BEATS: &[Beat] = &[Beat::new(0.0).scale(0.8), Beat::new(1.0).scale(1.2)];
    const SHADOWS: &[ShadowBeat] = &[ShadowBeat::new(0.0).blur(2.0), ShadowBeat::new(1.0).blur(10.0)];
    for (spec, enveloped) in [
        (LoopSpec::cycle(cycle), false),
        (LoopSpec::rotation(1.0), false),
        (LoopSpec::rotation(1.0).fps(30.0), false),
        (LoopSpec::conic_angle(1.0), false),
        (LoopSpec::conic_angle(1.0).fps(30.0), false),
        (LoopSpec::dash_phase(1.0), false),
        (LoopSpec::dash_phase(1.0).fps(30.0), false),
        (LoopSpec::opacity(1.0, 0.0, 0.2, 1.0), false),
        // One-shots hold their end pose (or let go) whatever the envelope does.
        (LoopSpec::sequence(Sequence::new(BEATS)), false),
        (LoopSpec::sequence(Sequence::new(BEATS).release()), false),
        (LoopSpec::shadow(ShadowSequence::new(SHADOWS)), false),
        (LoopSpec::shadow(ShadowSequence::new(SHADOWS).release()), false),
        (LoopSpec::scale(1.0, 0.0, 0.9, 1.1), true),
        (LoopSpec::slide(1.0, [0.0, 0.0], [1.0, 0.0]), true),
        (LoopSpec::sequence(Sequence::new(BEATS).repeating()), true),
        (LoopSpec::shadow(ShadowSequence::new(SHADOWS).repeating()), true),
    ] {
        let mut track = LoopTrack::new(spec, 0.0);
        assert!(track.held_still(1.0, true), "{:?}: settled", spec.kind);
        track.enabled(false, 1.0);
        assert_eq!(track.held_still(1.05, true), !enveloped, "{:?}: cooling", spec.kind);
        let pose = |t: f64| (track.sample_at(t, t, true), track.scale(t, true), track.offset(t, true), track.pose(t, true), track.shadow_pose(t, true));
        if enveloped {
            // The held pose is what moves while it cools, so a step can't skip the node.
            assert_ne!(pose(1.02), pose(1.08), "{:?}: the held pose cools", spec.kind);
        } else {
            assert_eq!(pose(1.02), pose(1.08), "{:?}: the held pose ignores the envelope", spec.kind);
            assert_eq!(pose(1.02), pose(9.0));
        }
        assert!(track.held_still(9.0, true), "{:?}: cooled", spec.kind);
        assert!(!track.held_still(9.0, false) && !LoopTrack::new(spec.essential(true), 0.0).held_still(9.0, true));
    }
}

#[test]
fn reduced_motion_lands_a_finite_slide_unless_it_is_essential() {
    let spec = LoopSpec::slide(1.0, [0.0, 0.0], [2.0, 0.0]).easing(Easing::LINEAR);
    let held = LoopTrack::with_times(spec, 2, 0.0);
    let kept = LoopTrack::with_times(spec.essential(true), 2, 0.0);
    assert_eq!(held.offset(0.25, true), Some([2.0, 0.0]), "a held finite slide rests at its end pose");
    assert_eq!(kept.offset(0.25, true), Some([0.5, 0.0]), "an essential one plays out");
    assert!(kept.active(1.5) && !kept.active(2.0));
    let mut landed = kept;
    landed.finish();
    assert_eq!(landed.offset(0.25, true), Some([2.0, 0.0]), "an explicit settle still lands it");
}

#[test]
fn set_enabled_snap_lands_amplitude_immediately_without_cooling_tail() {
    let mut track = LoopTrack::new(LoopSpec::scale(1.0, 0.0, 0.8, 1.2), 0.0);
    assert!(track.active(0.25));
    track.set_enabled(false, 0.25, true);
    assert!(!track.active(0.25), "snapped disable must settle amplitude to 0 immediately");
    assert_eq!(track.scale(0.25, false), Some(1.0));

    track.set_enabled(true, 0.30, true);
    assert!(track.active(0.30), "snapped re-enable must restore amplitude to 1 immediately");
}

#[test]
fn conic_angle_and_dash_phase_pacing_retime_and_finite_times() {
    let conic = LoopSpec::conic_angle(2.0);
    assert_eq!(conic.kind, LoopKind::ConicAngle);
    assert_eq!(conic.fps(24.0).kind, LoopKind::ConicAnglePaced { fps: 24.0 });
    assert_eq!(conic.fps(24.0).fps(Cycle::DISPLAY_RATE), conic);
    assert_eq!(LoopTrack::new(conic.fps(24.0), 0.0).frame_interval(), Some(1.0 / 24.0));

    let mut conic_track = LoopTrack::new(conic, 0.0);
    assert!((conic_track.sample(0.5, false) - core::f32::consts::FRAC_PI_2).abs() < 1e-6);
    assert_eq!(conic_track.sample(0.5, true), 0.0, "reduced motion holds conic rest angle");
    let before = conic_track.sample(0.5, false);
    conic_track.retime(LoopSpec::conic_angle(4.0).fps(20.0), 0.5);
    assert!((conic_track.sample(0.5, false) - before).abs() < 1e-6, "retime preserves conic phase");

    let finite_conic = LoopTrack::with_times(LoopSpec::conic_angle(1.0), 2, 0.0);
    assert!(finite_conic.is_finite());
    assert_eq!(finite_conic.times(), Some(2));
    assert!(finite_conic.active(1.5));
    assert!((finite_conic.sample(1.5, false) - core::f32::consts::PI).abs() < 1e-6);
    assert!(!finite_conic.active(2.0));
    assert!((finite_conic.sample(2.0, false) - core::f32::consts::TAU).abs() < 1e-6);

    let dash = LoopSpec::dash_phase(0.8);
    assert_eq!(dash.kind, LoopKind::DashPhase);
    assert_eq!(dash.fps(30.0).kind, LoopKind::DashPhasePaced { fps: 30.0 });
    assert_eq!(dash.fps(30.0).fps(Cycle::DISPLAY_RATE), dash);
    assert_eq!(LoopTrack::new(dash.fps(30.0), 0.0).frame_interval(), Some(1.0 / 30.0));

    let mut dash_track = LoopTrack::new(dash, 0.0);
    assert!((dash_track.sample(0.2, false) - 0.25).abs() < 1e-6);
    assert_eq!(dash_track.sample(0.2, true), 0.0, "reduced motion holds dash rest phase");
    let dash_before = dash_track.sample(0.2, false);
    dash_track.retime(LoopSpec::dash_phase(1.6), 0.2);
    assert!((dash_track.sample(0.2, false) - dash_before).abs() < 1e-6, "retime preserves dash phase");

    let finite_dash = LoopTrack::with_times(LoopSpec::dash_phase(0.5), 2, 0.0);
    assert!(finite_dash.is_finite());
    assert!(finite_dash.active(0.75));
    assert!((finite_dash.sample(0.75, false) - 0.5).abs() < 1e-6);
    assert!(!finite_dash.active(1.0));
    assert!((finite_dash.sample(1.0, false) - 1.0).abs() < 1e-6);
}

#[test]
fn finite_follow_clock_advances_and_retime_with_times_at_uses_start() {
    let base = LoopSpec::slide(4.0, [0.0, 0.0], [-1.0, 0.0]).easing(Easing::LINEAR);
    let wall = base.follow_clock(true);
    assert!(!base.follow_clock);
    assert!(wall.follow_clock);

    // Default finite track ignores advance(); follow_clock(true) advances its timeline.
    let mut keep = LoopTrack::with_times(base, 1, 0.0);
    let mut synced = LoopTrack::with_times(wall, 1, 0.0);
    keep.advance(0.75);
    synced.advance(0.75);
    assert!((keep.phase(1.25) - 0.3125).abs() < 1e-9);
    assert!((synced.phase(1.25) - 0.5).abs() < 1e-9);
    assert!(!synced.active(3.25), "reaches end after 4.0 s total elapsed (3.25 + 0.75)");

    // Delayed follow_clock finite track also starts sooner after advance().
    let mut delayed = LoopTrack::with_times(LoopSpec { delay: 2.0, ..wall }, 1, 0.0);
    delayed.advance(0.75);
    assert_eq!(delayed.pending_start(1.0), Some(1.25));
    assert!((delayed.phase(3.25) - 0.5).abs() < 1e-9);

    // retime_with_times_at starts restarted finite tracks at `start` (frame presented time),
    // not `now` (pre-step time), avoiding double-counting frame `dt`.
    let mut track = LoopTrack::with_times(wall, 1, 0.0);
    let shrunk = LoopSpec::slide(2.5, [0.0, 0.0], [-1.0, 0.0])
        .easing(Easing::LINEAR)
        .follow_clock(true);
    track.retime_with_times_at(shrunk, Some(1), 1.0, 1.5);
    assert_eq!(track.phase(1.5), 0.0, "at presented frame time start=1.5, elapsed must be 0");
    assert!((track.phase(2.0) - 0.2).abs() < 1e-9);
    assert!(!track.active(4.0), "finishes cleanly at start + 2.5 = 4.0");
}

#[test]
fn rotation_method_samples_continuous_paced_reduced_essential_and_disabled_tracks() {
    use core::f32::consts::{FRAC_PI_2, PI};

    // Continuous rotation: quarter turn and half turn.
    let mut continuous = LoopTrack::new(LoopSpec::rotation(2.0), 0.0);
    assert_eq!(continuous.rotation(0.0, false), Some(0.0));
    assert!((continuous.rotation(0.5, false).unwrap() - FRAC_PI_2).abs() < 1e-6);
    assert!((continuous.rotation(1.0, false).unwrap() - PI).abs() < 1e-6);
    assert_eq!(continuous.rotation(0.5, true), Some(0.0), "reduced motion holds 0.0 rad");

    // Paced (.fps(24.0)) rotation samples identically via rotation() and honors .essential(true).
    let paced_spec = LoopSpec::rotation(2.0).fps(24.0);
    let paced = LoopTrack::new(paced_spec, 0.0);
    assert!((paced.rotation(0.5, false).unwrap() - FRAC_PI_2).abs() < 1e-6);
    assert_eq!(paced.rotation(0.5, true), Some(0.0));

    let essential = LoopTrack::new(paced_spec.essential(true), 0.0);
    assert!((essential.rotation(0.5, true).unwrap() - FRAC_PI_2).abs() < 1e-6);
    assert!((essential.rotation(1.0, true).unwrap() - PI).abs() < 1e-6);

    // Dropping the loop (amplitude target <= 0.0) returns None immediately so commit can spring home.
    continuous.set_enabled(false, 0.5, false);
    assert_eq!(continuous.rotation(0.5, false), None);

    // Non-rotation loop kinds return None.
    assert_eq!(LoopTrack::new(LoopSpec::opacity(1.0, 0.0, 0.2, 1.0), 0.0).rotation(0.25, false), None);
    assert_eq!(LoopTrack::new(LoopSpec::scale(1.0, 0.0, 0.8, 1.2), 0.0).rotation(0.25, false), None);
    assert_eq!(LoopTrack::new(LoopSpec::slide(1.0, [0.0, 0.0], [1.0, 0.0]), 0.0).rotation(0.25, false), None);
    assert_eq!(LoopTrack::new(LoopSpec::conic_angle(1.0), 0.0).rotation(0.25, false), None);
    assert_eq!(LoopTrack::new(LoopSpec::dash_phase(1.0), 0.0).rotation(0.25, false), None);
}

#[test]
fn has_ended_tracks_finite_completion_delay_envelope_and_retime() {
    const BEATS: &[Beat] = &[Beat::new(0.0).opacity(0.0), Beat::new(0.2).opacity(1.0)];
    let mut seq = LoopTrack::new(LoopSpec::sequence(Sequence::new(BEATS)), 1.0);
    assert!(!seq.has_ended(1.0) && !seq.has_ended(1.19) && !seq.has_ended(f64::NAN));
    // 1.0 + 0.2 rounds to 1.2 while 1.2 - 1.0 < 0.2; has_ended and phase agree with active().
    assert!(!seq.active(1.2) && seq.has_ended(1.2) && seq.phase(1.2) == 1.0);
    seq.retime(LoopSpec::sequence(Sequence::new(BEATS).delay(0.5)), 2.0);
    assert!(!seq.has_ended(2.0) && !seq.has_ended(2.4) && !seq.has_ended(2.6) && seq.has_ended(2.7));
    // Disabled mid-play does not falsely report ended until its duration elapses or finish() runs.
    let mut mid = LoopTrack::new(LoopSpec::sequence(Sequence::new(BEATS)), 0.0);
    mid.enabled(false, 0.05);
    assert!(!mid.has_ended(0.1) && mid.has_ended(0.2));
    let mut settled = LoopTrack::new(LoopSpec::sequence(Sequence::new(BEATS)), 0.0);
    settled.finish();
    assert!(settled.has_ended(0.0));
    // Periodic tracks never end; finite slides wait for their cooling envelope to settle.
    assert!(!LoopTrack::new(LoopSpec::sequence(Sequence::new(BEATS).repeating()), 0.0).has_ended(99.0));
    let mut slide = LoopTrack::with_times(LoopSpec::slide(0.2, [0.0, 0.0], [1.0, 0.0]), 1, 0.0);
    assert!(!slide.has_ended(0.1) && slide.has_ended(0.2));
    slide.enabled(false, 0.2);
    assert!(!slide.has_ended(0.25) && slide.has_ended(5.0));
}
