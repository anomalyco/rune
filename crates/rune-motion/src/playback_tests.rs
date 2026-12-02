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
