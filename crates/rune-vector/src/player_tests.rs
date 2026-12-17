use std::sync::Arc;

use rune_motion::{AnimPlayback, AnimRate};

use rune_core::color::Color;
use rune_core::live::Live;
use rune_shape::{LiveShape, Op};

use super::*;

fn fade_scene(indefinite: bool) -> Arc<VectorScene> {
    Arc::new(
        VectorScene::new(200.0, 100.0)
            .indefinite(indefinite)
            .shape(
                VectorShape::rect([0.0, 0.0, 100.0, 50.0])
                    .fill_color(Color::WHITE)
                    .opacity(Track::at(0.0, 0.1).linear(1.0, 1.0)),
            ),
    )
}

fn hold_scene() -> Arc<VectorScene> {
    Arc::new(
        VectorScene::new(100.0, 100.0)
            .duration_secs(2.5)
            .shape(
                VectorShape::rect([0.0, 0.0, 50.0, 50.0])
                    .fill_color(Color::WHITE)
                    .opacity(
                        Track::at(0.0, 0.2)
                            .linear(0.2, 1.0)
                            .linear(1.5, 1.0)
                            .linear(2.0, 0.2),
                    ),
            ),
    )
}

#[test]
fn player_playback_controls_mid_flight_pause_reverse_restart_and_end_hold() {
    let mut player = VectorPlayer::new(fade_scene(false))
        .with_playback(AnimPlayback::play().once());

    let s0 = player.step(0.0, false, true);
    assert!(s0.changed && s0.advancing);
    assert_eq!(s0.next_wake_at, Some(0.0));
    assert!((s0.sample_t - 0.0).abs() < 1e-6);

    let s1 = player.step(0.4, false, true);
    assert!(s1.changed && s1.advancing);
    assert!((s1.sample_t - 0.4).abs() < 1e-6);

    // Pause preserves position without waking.
    player.set_playback(AnimPlayback::paused());
    let sp = player.step(0.6, false, true);
    assert!(!sp.advancing && sp.next_wake_at.is_none());
    assert!((sp.sample_t - 0.6).abs() < 1e-6, "catches up elapsed Play time before pausing");
    let sp2 = player.step(1.2, false, true);
    assert!(!sp2.changed && !sp2.advancing);
    assert!((sp2.sample_t - 0.6).abs() < 1e-6);

    // Reverse from 0.6 at 2x speed.
    player.set_playback(AnimPlayback::play().once().speed(-2.0));
    let sr = player.step(1.2, false, true);
    assert!(sr.advancing && (sr.velocity - (-2.0)).abs() < 1e-6);
    let sr2 = player.step(1.4, false, true);
    assert!(sr2.changed && sr2.advancing);
    assert!((sr2.sample_t - 0.2).abs() < 1e-6);
    let sr3 = player.step(1.6, false, true);
    assert!(!sr3.advancing && sr3.next_wake_at.is_none());
    assert!((sr3.sample_t - 0.0).abs() < 1e-6);

    // Restart token jumps back to start without recreating player.
    player.set_playback(AnimPlayback::play().once().restart(1));
    let s_end = player.step(3.0, false, true);
    assert!((s_end.sample_t - 0.0).abs() < 1e-6);
    let s_done = player.step(4.5, false, true);
    assert!(!s_done.advancing && s_done.hold_end && (s_done.sample_t - 1.0).abs() < 1e-6);
}

#[test]
fn player_sampling_rate_pacing_and_playback_override() {
    let mut player = VectorPlayer::new(fade_scene(true))
        .with_playback(AnimPlayback::play().looping())
        .with_fps(10.0);

    let a = player.step(0.0, false, true);
    assert!(a.changed && a.advancing);
    assert!((a.next_wake_at.expect("wake") - 0.1).abs() < 1e-6);

    // Mid-interval poll does not emit a new frame.
    let b = player.step(0.04, false, true);
    assert!(!b.changed && b.advancing);
    assert!((b.sample_t - 0.0).abs() < 1e-6);
    assert!((b.next_wake_at.expect("wake") - 0.1).abs() < 1e-6);

    // Explicit seek bypasses rate cap immediately.
    player.set_playback(AnimPlayback::progress(0.75));
    let c = player.step(0.05, false, true);
    assert!(c.changed && !c.advancing && c.next_wake_at.is_none());
    assert!((c.sample_t - 0.75).abs() < 1e-6);

    // Resuming at 10 Hz advances once 0.1s elapses.
    player.set_playback(AnimPlayback::play().looping());
    let resumed = player.step(0.05, false, true);
    assert!(resumed.advancing);
    let d = player.step(0.16, false, true);
    assert!(d.changed && d.advancing);
    assert!((d.sample_t - 0.86).abs() < 1e-6);
}

#[test]
fn player_flat_hold_sleep_trailing_hold_and_loop_wrap() {
    let mut player = VectorPlayer::new(hold_scene())
        .with_playback(AnimPlayback::play().once().speed(2.0))
        .with_rate(AnimRate::DISPLAY_RATE);

    let s0 = player.step(0.0, false, true);
    assert_eq!(s0.next_wake_at, Some(0.0));

    // At wall 0.15 -> clip 0.30, inside flat hold [0.2, 1.5] at 2x speed:
    // remaining clip hold = 1.2s -> wall delta = 0.6s -> wake at 0.75.
    let sh = player.step(0.15, false, true);
    assert!(sh.advancing);
    assert!((sh.sample_t - 0.3).abs() < 1e-6);
    assert!((sh.next_wake_at.expect("hold wake") - 0.75).abs() < 1e-6);

    // At wall 1.05 -> clip 2.10, in trailing static hold [2.0, 2.5] under Once -> sleeps.
    let st = player.step(1.05, false, true);
    assert!(!st.advancing && st.next_wake_at.is_none());

    // Under Loop, the same trailing static hold wakes at wrap boundary (clip 2.5 -> +0.2s wall).
    let mut looper = VectorPlayer::new(hold_scene())
        .with_playback(AnimPlayback::play().looping().speed(2.0));
    let l0 = looper.step(0.0, false, true);
    assert!(l0.advancing);
    let sl = looper.step(1.05, false, true);
    assert!(sl.advancing);
    assert!((sl.next_wake_at.expect("wrap wake") - 1.25).abs() < 1e-6);
}

#[test]
fn player_reduced_motion_visibility_live_progress_and_live_shape_sync() {
    let scene = fade_scene(true);
    let mut player = VectorPlayer::new(scene.clone())
        .with_playback(AnimPlayback::play().once());

    // Decorative reduced motion holds resting t = 0.0 and sleeps.
    let rm0 = player.step(0.5, true, true);
    assert!(!rm0.advancing && rm0.next_wake_at.is_none() && (rm0.sample_t - 0.0).abs() < 1e-6);

    // State-change reduced motion snaps to end (holding final keyframe even on indefinite scene).
    player.set_playback(AnimPlayback::play().once().snap_on_reduced_motion(true));
    let rm1 = player.step(0.5, true, true);
    assert!(!rm1.advancing && rm1.hold_end && (rm1.sample_t - 1.0).abs() < 1e-6);
    let snapped = player.sample_shape();
    match &snapped.ops[0] {
        Op::Rect { color, .. } => assert!((color.a - 1.0).abs() < 1e-4, "expected final opacity 1.0"),
        other => panic!("expected Op::Rect, got {other:?}"),
    }

    // Live<f32> progress scrubbing works even under reduced motion without clobbering playback.
    let progress = Live::new(0.5_f32);
    let scrub = player.step_with_progress(&progress, 0.6, true, true);
    assert!(scrub.changed && !scrub.advancing && (scrub.sample_t - 0.5).abs() < 1e-6);
    assert!(player.playback().snaps_on_reduced_motion());

    // Hidden elements produce zero wakes and zero changes.
    let hidden = player.step(1.0, false, false);
    assert!(!hidden.changed && !hidden.advancing && hidden.next_wake_at.is_none());

    // LiveShape sync deduplicates equal frames cleanly.
    let live = LiveShape::default();
    assert!(player.sync_live_shape(&live));
    assert!(!player.sync_live_shape(&live), "identical shape must not re-wake");
    let rev_before = live.rev();

    let mut sync_player = VectorPlayer::new(fade_scene(false))
        .with_playback(AnimPlayback::play().once());
    let first = sync_player.step_and_sync(0.0, false, true, &live);
    assert!(first.changed);
    assert!(live.rev() > rev_before);
    let rev_after = live.rev();
    let repeat = sync_player.step_and_sync(0.0, false, true, &live);
    assert!(!repeat.changed);
    assert_eq!(live.rev(), rev_after);

    // Static scene yields one initial change then sleeps forever.
    let static_scene = VectorScene::new(20.0, 20.0)
        .shape(VectorShape::rect([0.0, 0.0, 10.0, 10.0]).fill_color(Color::WHITE));
    let mut sp = VectorPlayer::new(static_scene);
    assert!(sp.step(0.0, false, true).changed);
    let sp2 = sp.step(10.0, false, true);
    assert!(!sp2.changed && !sp2.advancing && sp2.next_wake_at.is_none());
}