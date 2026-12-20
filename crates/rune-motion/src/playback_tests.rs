use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use super::*;

fn hash_of(v: impl Hash) -> u64 {
    let mut h = DefaultHasher::new();
    v.hash(&mut h);
    h.finish()
}

#[test]
fn playback_builders_normalize_and_hash_canonically() {
    assert_eq!(AnimPlayback::default(), AnimPlayback::AUTO);
    assert!(AnimPlayback::AUTO.is_auto());
    assert!(!AnimPlayback::play().is_auto());
    assert!(AnimPlayback::play().is_playing());
    assert!(AnimPlayback::paused().is_paused());

    assert_eq!(AnimPlayback::progress(-0.5).explicit_progress(), Some(0.0));
    assert_eq!(AnimPlayback::progress(1.5).explicit_progress(), Some(1.0));
    assert_eq!(AnimPlayback::progress(f32::NAN).explicit_progress(), Some(0.0));
    assert_eq!(AnimPlayback::progress(f32::INFINITY).explicit_progress(), Some(1.0));
    assert_eq!(AnimPlayback::progress(f32::NEG_INFINITY).explicit_progress(), Some(0.0));
    assert_eq!(hash_of(AnimPlayback::progress(-0.0)), hash_of(AnimPlayback::progress(0.0)));

    assert_eq!(AnimPlayback::seconds(-1.0).explicit_seconds(), Some(0.0));
    assert_eq!(AnimPlayback::seconds(f32::NAN).explicit_seconds(), Some(0.0));
    assert_eq!(AnimPlayback::seconds(0.75).explicit_seconds(), Some(0.75));
    assert_eq!(hash_of(AnimPlayback::seconds(-0.0)), hash_of(AnimPlayback::seconds(0.0)));

    assert_eq!(AnimPlayback::play().speed(f32::NAN).speed_factor(), 1.0);
    assert_eq!(AnimPlayback::play().speed(-0.0).speed_factor().to_bits(), 0.0f32.to_bits());
    assert_eq!(AnimPlayback::play().speed(2.0).reverse().speed_factor(), -2.0);
    assert_eq!(AnimPlayback::play().speed(0.0).reverse().speed_factor(), -1.0);
    assert_eq!(AnimPlayback::play().speed(2.5).reversed(true).speed_factor(), -2.5);
    assert_eq!(AnimPlayback::play().speed(-2.5).reversed(false).speed_factor(), 2.5);
    assert_eq!(hash_of(AnimPlayback::play().speed(-0.0)), hash_of(AnimPlayback::play().speed(0.0)));

    assert_eq!(AnimPlayback::play().resolve_loop(false), AnimLoop::Once);
    assert_eq!(AnimPlayback::play().resolve_loop(true), AnimLoop::Loop);
    assert_eq!(AnimPlayback::play().once().resolve_loop(true), AnimLoop::Once);
    assert_eq!(AnimPlayback::play().looping().resolve_loop(false), AnimLoop::Loop);
    assert_eq!(AnimPlayback::play().ping_pong().resolve_loop(false), AnimLoop::PingPong);
}

#[test]
fn once_forward_and_mid_flight_reverse_and_pause_resume() {
    let mut clock = PlaybackClock::new();
    let dur = 1.0;

    let s0 = clock.advance(AnimPlayback::play().once(), dur, false, 10.0, false);
    assert!((s0.sample_t - 0.0).abs() < 1e-9);
    assert!(s0.advancing);
    assert_eq!(s0.velocity, 1.0);

    let s1 = clock.advance(AnimPlayback::play().once(), dur, false, 10.4, false);
    assert!((s1.sample_t - 0.4).abs() < 1e-9);
    assert!(s1.advancing);

    let s2 = clock.advance(AnimPlayback::paused(), dur, false, 10.5, false);
    assert!((s2.sample_t - 0.5).abs() < 1e-9);
    assert!(!s2.advancing);

    let s3 = clock.advance(AnimPlayback::paused(), dur, false, 15.0, false);
    assert!((s3.sample_t - 0.5).abs() < 1e-9);
    assert!(!s3.advancing);

    let rev = AnimPlayback::play().once().speed(-2.0);
    let s4 = clock.advance(rev, dur, false, 15.0, false);
    assert!((s4.sample_t - 0.5).abs() < 1e-9);
    assert!(s4.advancing);
    assert_eq!(s4.velocity, -2.0);

    let s5 = clock.advance(rev, dur, false, 15.1, false);
    assert!((s5.sample_t - 0.3).abs() < 1e-9);
    assert!(s5.advancing);

    let s6 = clock.advance(rev, dur, false, 15.3, false);
    assert!((s6.sample_t - 0.0).abs() < 1e-9);
    assert!(!s6.advancing);

    let s7 = clock.advance(AnimPlayback::play().once().restart(1), dur, false, 16.0, false);
    assert!((s7.sample_t - 0.0).abs() < 1e-9);
    assert!(s7.advancing);

    let s8 = clock.advance(AnimPlayback::play().once().restart(1), dur, false, 17.5, false);
    assert!((s8.sample_t - 1.0).abs() < 1e-9);
    assert!(!s8.advancing);
    assert!(s8.hold_end);

    let s9 = clock.advance(AnimPlayback::play().once().reverse().restart(1), dur, false, 17.5, false);
    assert!((s9.sample_t - 1.0).abs() < 1e-9);
    assert!(s9.advancing);
    assert!(s9.hold_end);

    let s10 = clock.advance(AnimPlayback::play().once().reverse().restart(1), dur, false, 17.75, false);
    assert!((s10.sample_t - 0.75).abs() < 1e-9);
    assert!(s10.advancing);
}

#[test]
fn loop_and_ping_pong_forward_and_reverse() {
    let dur = 1.0;

    let mut c = PlaybackClock::new();
    let lp = AnimPlayback::play().looping().speed(2.0);
    assert!((c.advance(lp, dur, false, 0.0, false).sample_t - 0.0).abs() < 1e-9);
    assert!((c.advance(lp, dur, false, 0.3, false).sample_t - 0.6).abs() < 1e-9);
    let wrap = c.advance(lp, dur, false, 0.7, false);
    assert!((wrap.sample_t - 0.4).abs() < 1e-9);
    assert!(wrap.advancing);

    let mut cr = PlaybackClock::new();
    let rev_lp = AnimPlayback::play().looping().reverse();
    let r0 = cr.advance(rev_lp, dur, false, 0.0, false);
    assert!((r0.sample_t - 1.0).abs() < 1e-9);
    assert!(r0.hold_end);
    assert!((cr.advance(rev_lp, dur, false, 0.25, false).sample_t - 0.75).abs() < 1e-9);
    assert!((cr.advance(rev_lp, dur, false, 1.25, false).sample_t - 0.75).abs() < 1e-9);

    let mut pp = PlaybackClock::new();
    let mode = AnimPlayback::play().ping_pong();
    assert!((pp.advance(mode, dur, false, 0.0, false).sample_t - 0.0).abs() < 1e-9);
    assert!((pp.advance(mode, dur, false, 0.5, false).sample_t - 0.5).abs() < 1e-9);
    let apex = pp.advance(mode, dur, false, 1.0, false);
    assert!((apex.sample_t - 1.0).abs() < 1e-9);
    assert!(apex.hold_end);
    assert_eq!(apex.velocity, -1.0);
    let back = pp.advance(mode, dur, false, 1.5, false);
    assert!((back.sample_t - 0.5).abs() < 1e-9);
    assert_eq!(back.velocity, -1.0);
    let trough = pp.advance(mode, dur, false, 2.0, false);
    assert!((trough.sample_t - 0.0).abs() < 1e-9);
    assert_eq!(trough.velocity, 1.0);
    assert!((pp.advance(mode, dur, false, 2.25, false).sample_t - 0.25).abs() < 1e-9);

    let peeked = pp.peek(mode, dur, false, 2.75, false);
    assert!((peeked.sample_t - 0.75).abs() < 1e-9);
    assert!((pp.position() - 0.25).abs() < 1e-9);
}

#[test]
fn reduced_motion_pauses_automatic_play_but_honors_explicit_seeks_and_optional_snap() {
    let dur = 0.8;
    let mut c = PlaybackClock::new();

    let p = c.advance(AnimPlayback::play(), dur, false, 1.0, true);
    assert_eq!(p.sample_t, 0.0);
    assert!(!p.advancing);

    let snap_fwd = c.advance(AnimPlayback::play().once().snap_on_reduced_motion(true), dur, false, 1.5, true);
    assert!((snap_fwd.sample_t - 0.8).abs() < 1e-9);
    assert!(!snap_fwd.advancing);
    assert!(snap_fwd.hold_end);

    let snap_rev = c.advance(AnimPlayback::play().once().reverse().snap_on_reduced_motion(true), dur, false, 2.0, true);
    assert_eq!(snap_rev.sample_t, 0.0);
    assert!(!snap_rev.advancing);

    let snap_loop = c.advance(AnimPlayback::play().looping().snap_on_reduced_motion(true), dur, false, 2.5, true);
    assert_eq!(snap_loop.sample_t, 0.0);
    assert!(!snap_loop.advancing);

    let seek_p = c.advance(AnimPlayback::progress(0.5), dur, false, 3.0, true);
    assert!((seek_p.sample_t - 0.4).abs() < 1e-9);
    assert!(!seek_p.advancing);

    let seek_s = c.advance(AnimPlayback::seconds(0.25), dur, false, 3.5, true);
    assert!((seek_s.sample_t - 0.25).abs() < 1e-9);
    assert!(!seek_s.advancing);
}

#[test]
fn transitions_from_auto_and_explicit_seek_and_zero_speed_or_duration() {
    let dur = 1.0;

    // Auto finite -> Pause -> Reverse is continuous.
    let mut c = PlaybackClock::new();
    let a0 = c.advance(AnimPlayback::AUTO, dur, false, 5.0, false);
    assert!((a0.sample_t - 0.0).abs() < 1e-9);
    assert!(a0.advancing);
    let a1 = c.advance(AnimPlayback::AUTO, dur, false, 5.3, false);
    assert!((a1.sample_t - 0.3).abs() < 1e-9);
    let p = c.advance(AnimPlayback::paused(), dur, false, 5.4, false);
    assert!((p.sample_t - 0.4).abs() < 1e-9);
    assert!(!p.advancing);
    let r = c.advance(AnimPlayback::play().once().reverse(), dur, false, 5.6, false);
    assert!((r.sample_t - 0.4).abs() < 1e-9);
    assert!(r.advancing);
    let r2 = c.advance(AnimPlayback::play().once().reverse(), dur, false, 5.8, false);
    assert!((r2.sample_t - 0.2).abs() < 1e-9);

    // Explicit seek -> Play continues from sought position.
    let mut s = PlaybackClock::new();
    let sk = s.advance(AnimPlayback::progress(0.6), dur, false, 1.0, false);
    assert!((sk.sample_t - 0.6).abs() < 1e-6);
    assert!(!sk.advancing);
    let go = s.advance(AnimPlayback::play().once(), dur, false, 2.0, false);
    assert!((go.sample_t - 0.6).abs() < 1e-6);
    assert!(go.advancing);
    let go2 = s.advance(AnimPlayback::play().once(), dur, false, 2.2, false);
    assert!((go2.sample_t - 0.8).abs() < 1e-6);

    // Zero speed holds position and does not advance.
    let z = s.advance(AnimPlayback::play().speed(0.0), dur, false, 3.0, false);
    assert!(!z.advancing);
    assert_eq!(z.velocity, 0.0);

    // Zero-duration clip stays finite and non-advancing; explicit seconds still works.
    let mut zc = PlaybackClock::new();
    let zd = zc.advance(AnimPlayback::play().looping(), 0.0, true, 1.0, false);
    assert_eq!(zd.sample_t, 0.0);
    assert!(!zd.advancing);
    let zs = zc.advance(AnimPlayback::seconds(0.5), 0.0, false, 2.0, false);
    assert!((zs.sample_t - 0.5).abs() < 1e-9);
    assert!(!zs.advancing);
}

#[test]
fn non_finite_timestamps_and_overflowing_wrap_stay_finite() {
    let mut lp_clock = PlaybackClock::new();
    let lp = AnimPlayback::play().looping().speed(f32::MAX);
    assert_eq!(lp_clock.advance(lp, 1.0, false, 0.0, false).sample_t, 0.0);
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let s = lp_clock.advance(lp, 1.0, false, bad, false);
        assert!(s.sample_t.is_finite() && (0.0..=1.0).contains(&s.sample_t), "bad={bad:?}");
    }
    let lp_over = lp_clock.advance(lp, 1.0, false, f64::MAX, false);
    assert!(lp_over.sample_t.is_finite() && (0.0..=1.0).contains(&lp_over.sample_t));

    // `2.0 * dur` overflow in `PingPong` reflects across `dur` instead of stalling or emitting `NaN`.
    let mut pp = PlaybackClock::new();
    let mode = AnimPlayback::play().ping_pong();
    assert_eq!(pp.advance(mode, f64::MAX, false, 0.0, false).sample_t, 0.0);
    let p1 = pp.advance(mode, f64::MAX, false, 0.5, false);
    assert!((p1.sample_t - 0.5).abs() < 1e-12);
    let p2 = pp.advance(mode.speed(f32::MAX), f64::MAX, false, f64::MAX, false);
    assert!(p2.sample_t.is_finite() && (0.0..=f64::MAX).contains(&p2.sample_t));

    let mut pp_refl = PlaybackClock::new();
    assert_eq!(pp_refl.advance(mode, 1e308, false, 0.0, false).sample_t, 0.0);
    let reflected = pp_refl.advance(mode, 1e308, false, 1.25e308, false);
    assert!((reflected.sample_t - 7.5e307).abs() <= 1e294, "got {}", reflected.sample_t);
    assert_eq!(reflected.velocity, -1.0);

    let mut pp_rev = PlaybackClock::new();
    let pr0 = pp_rev.advance(mode.reverse(), f64::MAX, false, 0.0, false);
    assert!(pr0.sample_t.is_finite() && (0.0..=f64::MAX).contains(&pr0.sample_t));
    let pr1 = pp_rev.advance(mode.reverse().speed(f32::MAX), f64::MAX, false, f64::MAX, false);
    assert!(pr1.sample_t.is_finite() && (0.0..=f64::MAX).contains(&pr1.sample_t));

    // `phase + dt * speed` overflow in `PingPong` with finite `dur`.
    let mut pp_fast = PlaybackClock::new();
    let fast_pp = mode.speed(f32::MAX);
    let _ = pp_fast.advance(fast_pp, 1.0, false, 0.0, false);
    let pf = pp_fast.advance(fast_pp, 1.0, false, f64::MAX, false);
    assert!(pf.sample_t.is_finite() && (0.0..=1.0).contains(&pf.sample_t));

    // `now - last_t` overflow to `+inf` across `Loop`, `PingPong`, `Once`, and finite `Auto`.
    for (pb, indef) in [
        (AnimPlayback::play().looping(), false),
        (AnimPlayback::play().ping_pong(), false),
        (AnimPlayback::play().once(), false),
        (AnimPlayback::AUTO, false),
        (AnimPlayback::AUTO, true),
    ] {
        let mut c = PlaybackClock::new();
        let _ = c.advance(pb, 1.0, indef, -f64::MAX, false);
        let s = c.advance(pb, 1.0, indef, f64::MAX, false);
        assert!(s.sample_t.is_finite(), "pb={pb:?} indef={indef}");
    }
}

#[test]
fn pause_preserves_indefinite_auto_sample_time() {
    let mut clock = PlaybackClock::new();

    let moving = clock.advance(AnimPlayback::AUTO, 3.0, true, 4.25, false);
    assert_eq!(moving.sample_t, 4.25);
    assert!(moving.advancing);
    assert!(!moving.hold_end);

    let paused = clock.advance(AnimPlayback::paused(), 3.0, true, 4.25, false);
    assert_eq!(paused.sample_t, moving.sample_t);
    assert!(!paused.advancing);
    assert_eq!(paused.velocity, 0.0);
    assert!(!paused.hold_end);
    // For a 2 s rotation + 3 s opacity SVG, keeping 4.25 s unwrapped preserves the 2 s phase (12.5%).
    assert_eq!(paused.sample_t.rem_euclid(2.0) / 2.0, 0.125);
    assert_eq!(paused.sample_t.rem_euclid(3.0), 1.25);

    // Staying paused holds the exact timestamp as wall time advances.
    let held = clock.advance(AnimPlayback::paused(), 3.0, true, 10.0, false);
    assert_eq!(held.sample_t, 4.25);
    assert!(!held.advancing);
    assert!(!held.hold_end);

    // Non-finite wall time while paused holds the current pose.
    let nan_held = clock.advance(AnimPlayback::paused(), 3.0, true, f64::NAN, false);
    assert_eq!(nan_held.sample_t, 4.25);
    assert!(!nan_held.advancing);

    // Continuous resume via explicit Play wraps modulo `duration` (1.25 -> 1.75).
    let mut play_clock = clock;
    let resumed_play = play_clock.advance(AnimPlayback::play().looping(), 3.0, true, 10.0, false);
    assert_eq!(resumed_play.sample_t, 1.25);
    assert!(resumed_play.advancing);
    assert_eq!(resumed_play.velocity, 1.0);
    assert!(!resumed_play.hold_end);
    let stepped_play = play_clock.advance(AnimPlayback::play().looping(), 3.0, true, 10.5, false);
    assert_eq!(stepped_play.sample_t, 1.75);
    assert!(stepped_play.advancing);
    assert_eq!(stepped_play.velocity, 1.0);

    // Returning to indefinite Auto stays lockstep on the runtime clock.
    let resumed_auto = clock.advance(AnimPlayback::AUTO, 3.0, true, 10.0, false);
    assert_eq!(resumed_auto.sample_t, 10.0);
    assert!(resumed_auto.advancing);
    assert_eq!(resumed_auto.velocity, 1.0);
    assert!(!resumed_auto.hold_end);
    let stepped_auto = clock.advance(AnimPlayback::AUTO, 3.0, true, 10.5, false);
    assert_eq!(stepped_auto.sample_t, 10.5);
    assert!(stepped_auto.advancing);
    assert_eq!(stepped_auto.velocity, 1.0);
    let nan_pause = clock.advance(AnimPlayback::paused(), 3.0, true, f64::NAN, false);
    assert_eq!(nan_pause.sample_t, 10.5);
    assert!(!nan_pause.advancing);
}

#[test]
fn pause_indefinite_auto_edge_cases_and_finite_behavior() {
    assert_eq!(PlaybackClock::default(), PlaybackClock::new());

    // Catch-up on Auto -> Pause, lockstep Auto re-entry, and subsequent Auto -> Pause.
    let mut catch = PlaybackClock::new();
    assert_eq!(catch.advance(AnimPlayback::AUTO, 3.0, true, 1.0, false).sample_t, 1.0);
    let p1 = catch.advance(AnimPlayback::paused(), 3.0, true, 4.25, false);
    assert_eq!(p1.sample_t, 4.25);
    assert!(!p1.advancing);
    let r = catch.advance(AnimPlayback::AUTO, 3.0, true, 10.0, false);
    assert_eq!(r.sample_t, 10.0);
    assert!(r.advancing);
    let p2 = catch.advance(AnimPlayback::paused(), 3.0, true, 10.5, false);
    assert_eq!(p2.sample_t, 10.5);
    assert!(!p2.advancing);

    // Pausing indefinite Auto exactly on `duration` preserves `hold_end == false`, while pausing
    // after an explicit end seek still preserves `hold_end == true`.
    let mut exact = PlaybackClock::new();
    let m = exact.advance(AnimPlayback::AUTO, 3.0, true, 3.0, false);
    let pe = exact.advance(AnimPlayback::paused(), 3.0, true, 3.0, false);
    assert_eq!(pe.sample_t, m.sample_t);
    assert_eq!(pe.sample_t, 3.0);
    assert!(!pe.advancing);
    assert!(!pe.hold_end);
    let _ = exact.advance(AnimPlayback::progress(1.0), 3.0, true, 4.0, false);
    let p_end = exact.advance(AnimPlayback::paused(), 3.0, true, 5.0, false);
    assert_eq!(p_end.sample_t, 3.0);
    assert!(p_end.hold_end);

    // Entering Play from an unwrapped indefinite Auto cursor wraps modulo `duration` as before,
    // while reverse restart still begins at `duration` with `hold_end == true`.
    for pb in [
        AnimPlayback::play().once(),
        AnimPlayback::play().ping_pong(),
        AnimPlayback::play().looping(),
        AnimPlayback::play().speed(0.0),
    ] {
        let mut c = PlaybackClock::new();
        let _ = c.advance(AnimPlayback::AUTO, 3.0, true, 4.25, false);
        let _ = c.advance(AnimPlayback::paused(), 3.0, true, 4.25, false);
        let s = c.advance(pb, 3.0, true, 10.0, false);
        assert_eq!(s.sample_t, 1.25, "pb={pb:?}");
        assert_eq!(s.advancing, pb.speed_factor() != 0.0, "pb={pb:?}");
        assert!(!s.hold_end, "pb={pb:?}");
    }
    let mut rev_r = PlaybackClock::new();
    let _ = rev_r.advance(AnimPlayback::AUTO, 3.0, true, 4.25, false);
    let rr = rev_r.advance(AnimPlayback::play().once().reverse().restart(1), 3.0, true, 4.25, false);
    assert_eq!(rr.sample_t, 3.0);
    assert!(rr.advancing);
    assert!(rr.hold_end);

    // Initial pause, reduced motion, zero duration, backward transition, lockstep peek, and overflow.
    let mut init_p = PlaybackClock::new();
    let ip = init_p.advance(AnimPlayback::paused(), 3.0, true, 4.25, false);
    assert_eq!(ip.sample_t, 0.0);
    assert!(!ip.advancing);

    let mut rm = PlaybackClock::new();
    let _ = rm.advance(AnimPlayback::AUTO, 3.0, true, 4.25, false);
    assert_eq!(rm.advance(AnimPlayback::paused(), 3.0, true, 4.25, false).sample_t, 4.25);
    let rm_on = rm.advance(AnimPlayback::AUTO, 3.0, true, 10.0, true);
    assert_eq!(rm_on.sample_t, 0.0);
    assert!(!rm_on.advancing);
    let rm_off = rm.advance(AnimPlayback::AUTO, 3.0, true, 12.0, false);
    assert_eq!(rm_off.sample_t, 12.0);
    assert!(rm_off.advancing);

    let mut zd = PlaybackClock::new();
    assert_eq!(zd.advance(AnimPlayback::AUTO, 0.0, true, 4.25, false).sample_t, 4.25);
    let zdp = zd.advance(AnimPlayback::paused(), 0.0, true, 4.25, false);
    assert_eq!(zdp.sample_t, 4.25);
    assert!(!zdp.advancing);
    assert!(!zdp.hold_end);

    let mut bw = PlaybackClock::new();
    let _ = bw.advance(AnimPlayback::AUTO, 3.0, true, 4.25, false);
    let bwp = bw.advance(AnimPlayback::paused(), 3.0, true, 2.0, false);
    assert_eq!(bwp.sample_t, 4.25);
    assert!(!bwp.advancing);

    let mut ls = PlaybackClock::new();
    assert_eq!(ls.advance(AnimPlayback::AUTO, 3.0, true, -5.0, false).sample_t, 0.0);
    assert_eq!(ls.advance(AnimPlayback::AUTO, 3.0, true, 2.0, false).sample_t, 2.0);
    assert_eq!(ls.peek(AnimPlayback::paused(), 3.0, true, 5.0, false).sample_t, 5.0);
    assert_eq!(ls.advance(AnimPlayback::AUTO, 3.0, true, 1.0, false).sample_t, 1.0);

    let mut ov = PlaybackClock::new();
    assert_eq!(ov.advance(AnimPlayback::AUTO, 3.0, true, f64::MAX, false).sample_t, f64::MAX);
    let ovp = ov.advance(AnimPlayback::paused(), 3.0, true, f64::MAX, false);
    assert_eq!(ovp.sample_t, f64::MAX);
    assert!(!ovp.advancing);
    let ov_play = ov.advance(AnimPlayback::play().looping(), 3.0, true, f64::MAX, false);
    assert!(ov_play.sample_t.is_finite() && (0.0..=3.0).contains(&ov_play.sample_t));

    // Finite animations preserve existing pause behavior: `Play::once` clamps to `duration`,
    // and finite `Auto` holds its elapsed timestamp without advancing.
    let mut fin_play = PlaybackClock::new();
    let _ = fin_play.advance(AnimPlayback::play().once(), 3.0, false, 0.0, false);
    let fp = fin_play.advance(AnimPlayback::paused(), 3.0, false, 4.25, false);
    assert_eq!(fp.sample_t, 3.0);
    assert!(!fp.advancing);
    assert!(fp.hold_end);

    let mut fin_auto = PlaybackClock::new();
    let _ = fin_auto.advance(AnimPlayback::AUTO, 3.0, false, 0.0, false);
    let fm = fin_auto.advance(AnimPlayback::AUTO, 3.0, false, 4.25, false);
    assert_eq!(fm.sample_t, 4.25);
    assert!(!fm.advancing);
    let fap = fin_auto.advance(AnimPlayback::paused(), 3.0, false, 4.25, false);
    assert_eq!(fap.sample_t, 4.25);
    assert!(!fap.advancing);
    assert!(!fap.hold_end);
    let fah = fin_auto.advance(AnimPlayback::paused(), 3.0, false, 10.0, false);
    assert_eq!(fah.sample_t, 4.25);
    assert!(!fah.advancing);
}
