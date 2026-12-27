use super::*;

fn effects(phase: &mut Phase, event: Event) -> Vec<Effect> {
    step(phase, event).into_iter().collect()
}

fn playing(pos: f64) -> (Phase, Anchor) {
    let clock = Anchor { at: rune_core::time::now(), pos, rate: 1.0 };
    (Phase::Playing { clock }, clock)
}

#[test]
fn a_clip_opens_where_it_was_parked() {
    let mut phase = Phase::Idle { at: 3.0, seek: None };
    assert_eq!(effects(&mut phase, Event::Open { play: true }), vec![Effect::Open { at: 3.0, exact: true }]);
    assert_eq!(phase, Phase::Opening { at: 3.0, play: true, seeking: false });
    assert!(!phase.is_seeking());
    assert_eq!(effects(&mut phase, Event::Opened), vec![]);
    assert_eq!(phase, Phase::Buffering { at: 3.0, play: true, seeking: false });
    assert!(!phase.is_seeking());
}

#[test]
fn the_first_picture_starts_the_clock_of_a_playing_clip() {
    let target = rune_core::time::now();
    let mut phase = Phase::Buffering { at: 3.0, play: true, seeking: false };
    let clock = Anchor { at: target, pos: 3.5, rate: 2.0 };
    assert_eq!(effects(&mut phase, Event::Shown { pts: 3.0, target, lead: 0.5, rate: 2.0 }), vec![Effect::Clock(Some(clock))]);
    assert_eq!(phase, Phase::Playing { clock });
}

#[test]
fn the_first_picture_holds_on_a_paused_clip() {
    let mut phase = Phase::Buffering { at: 3.0, play: false, seeking: false };
    assert_eq!(effects(&mut phase, Event::Shown { pts: 3.02, target: rune_core::time::now(), lead: 0.0, rate: 1.0 }), vec![]);
    assert_eq!(phase, Phase::Paused { at: 3.02 });
}

#[test]
fn a_pause_stops_the_clock_at_the_picture_on_screen() {
    let (mut phase, _) = playing(5.0);
    assert_eq!(effects(&mut phase, Event::Pause { at: 5.2 }), vec![Effect::Clock(None)]);
    assert_eq!(phase, Phase::Paused { at: 5.2 });
}

#[test]
fn a_seek_while_playing_stops_the_clock_and_plays_on_from_the_target() {
    let (mut phase, _) = playing(5.0);
    assert_eq!(effects(&mut phase, Event::Seek { to: 9.0, exact: true }), vec![Effect::Clock(None), Effect::Seek { to: 9.0, exact: true }]);
    assert_eq!(phase, Phase::Buffering { at: 9.0, play: true, seeking: true });
    assert!(phase.is_seeking());
}

#[test]
fn a_seek_while_paused_or_ended_waits_for_its_picture_paused() {
    for mut phase in [Phase::Paused { at: 5.0 }, Phase::Ended { at: 5.0 }] {
        assert_eq!(effects(&mut phase, Event::Seek { to: 9.0, exact: true }), vec![Effect::Seek { to: 9.0, exact: true }]);
        assert_eq!(phase, Phase::Buffering { at: 9.0, play: false, seeking: true });
        assert!(phase.is_seeking());
    }
}

#[test]
fn a_stall_holds_the_clock_until_the_next_picture() {
    let (mut phase, _) = playing(5.0);
    assert_eq!(effects(&mut phase, Event::Stalled { at: 5.1 }), vec![Effect::Clock(None)]);
    assert_eq!(phase, Phase::Buffering { at: 5.1, play: true, seeking: false });
    assert!(!phase.is_seeking());
}

#[test]
fn the_last_picture_ends_a_playing_clip() {
    let (mut phase, _) = playing(5.0);
    assert_eq!(effects(&mut phase, Event::Ended { at: 5.9 }), vec![Effect::Clock(None)]);
    assert_eq!(phase, Phase::Ended { at: 5.9 });
}

#[test]
fn a_released_decoder_parks_the_clip_at_its_picture() {
    let mut phase = Phase::Paused { at: 5.0 };
    assert_eq!(effects(&mut phase, Event::Released { at: 5.0 }), vec![Effect::Clock(None)]);
    assert_eq!(phase, Phase::Idle { at: 5.0, seek: None });
}

#[test]
fn a_failed_clip_stays_failed() {
    let mut phase = Phase::Failed;
    assert_eq!(effects(&mut phase, Event::Open { play: true }), vec![]);
    assert_eq!(phase, Phase::Failed);
}

#[test]
fn a_playing_seek_the_decoder_ends_with_no_picture_ends_where_it_was_asked_to_stand() {
    let mut phase = Phase::Buffering { at: 9.99, play: true, seeking: true };
    assert_eq!(effects(&mut phase, Event::Ended { at: 9.99 }), vec![]);
    assert_eq!(phase, Phase::Ended { at: 9.99 });
    assert!(!phase.is_seeking());
}

#[test]
fn a_paused_seek_the_decoder_ends_with_no_picture_holds_there() {
    let mut phase = Phase::Buffering { at: 9.99, play: false, seeking: true };
    assert_eq!(effects(&mut phase, Event::Ended { at: 9.99 }), vec![]);
    assert_eq!(phase, Phase::Paused { at: 9.99 });
    assert!(!phase.is_seeking());
}

#[test]
fn a_seek_while_parked_forgets_the_picture_and_opens_at_the_target() {
    let mut phase = Phase::Idle { at: 3.0, seek: None };
    assert_eq!(effects(&mut phase, Event::Seek { to: 7.5, exact: true }), vec![Effect::Seek { to: 7.5, exact: true }]);
    assert_eq!(phase, Phase::Idle { at: 7.5, seek: Some(SeekMode::Exact) });
    assert!(phase.is_seeking());
    assert_eq!(effects(&mut phase, Event::Open { play: false }), vec![Effect::Open { at: 7.5, exact: true }]);
    assert_eq!(phase, Phase::Opening { at: 7.5, play: false, seeking: true });
    assert!(phase.is_seeking());
}

#[test]
fn seek_fast_propagates_exact_false_and_tracks_is_seeking_until_shown() {
    let now = rune_core::time::now();
    // Parked -> seek_fast -> Open -> Opened -> Shown.
    let mut phase = Phase::Idle { at: 1.0, seek: None };
    assert!(!phase.is_seeking());
    assert_eq!(effects(&mut phase, Event::Seek { to: 6.4, exact: false }), vec![Effect::Seek { to: 6.4, exact: false }]);
    assert_eq!(phase, Phase::Idle { at: 6.4, seek: Some(SeekMode::Keyframe) });
    assert!(phase.is_seeking());
    assert_eq!(effects(&mut phase, Event::Open { play: false }), vec![Effect::Open { at: 6.4, exact: false }]);
    assert_eq!(phase, Phase::Opening { at: 6.4, play: false, seeking: true });
    assert!(phase.is_seeking());
    assert_eq!(effects(&mut phase, Event::Opened), vec![]);
    assert_eq!(phase, Phase::Buffering { at: 6.4, play: false, seeking: true });
    assert!(phase.is_seeking());
    assert_eq!(effects(&mut phase, Event::Shown { pts: 5.0, target: now, lead: 0.0, rate: 1.0 }), vec![]);
    assert_eq!(phase, Phase::Paused { at: 5.0 });
    assert!(!phase.is_seeking());

    // Playing -> seek_fast -> Play/Pause preserve seeking -> Shown clears it.
    let (mut phase, _) = playing(2.0);
    assert_eq!(effects(&mut phase, Event::Seek { to: 7.5, exact: false }), vec![Effect::Clock(None), Effect::Seek { to: 7.5, exact: false }]);
    assert_eq!(phase, Phase::Buffering { at: 7.5, play: true, seeking: true });
    assert_eq!(effects(&mut phase, Event::Pause { at: 7.5 }), vec![]);
    assert_eq!(phase, Phase::Buffering { at: 7.5, play: false, seeking: true });
    assert!(phase.is_seeking());
    assert_eq!(effects(&mut phase, Event::Play { target: now, lead: 0.0, rate: 1.0 }), vec![]);
    assert_eq!(phase, Phase::Buffering { at: 7.5, play: true, seeking: true });
    assert!(phase.is_seeking());
    assert_eq!(effects(&mut phase, Event::Shown { pts: 6.0, target: now, lead: 0.0, rate: 1.0 }), vec![Effect::Clock(Some(Anchor { at: now, pos: 6.0, rate: 1.0 }))]);
    assert!(!phase.is_seeking());
}

#[test]
fn a_synced_clock_updates_a_playing_clip_without_emitting_effects() {
    let (mut phase, clock) = playing(5.0);
    let nudged = Anchor { pos: 5.006, ..clock };
    assert_eq!(effects(&mut phase, Event::Synced { clock: nudged }), vec![]);
    assert_eq!(phase, Phase::Playing { clock: nudged });
}

#[test]
fn a_synced_clock_with_a_different_rate_or_outside_playing_is_ignored() {
    let (mut phase, clock) = playing(5.0);
    let other_rate = Anchor { pos: 5.01, rate: 2.0, ..clock };
    assert_eq!(effects(&mut phase, Event::Synced { clock: other_rate }), vec![]);
    assert_eq!(phase, Phase::Playing { clock });

    let mut paused = Phase::Paused { at: 5.0 };
    assert_eq!(effects(&mut paused, Event::Synced { clock }), vec![]);
    assert_eq!(paused, Phase::Paused { at: 5.0 });
}

#[test]
fn step_always_pauses_and_issues_exact_seek_across_every_phase() {
    let now = rune_core::time::now();
    // Playing -> stops clock, pauses (play: false), exact seek, is_seeking == true.
    let (mut phase, _) = playing(2.0);
    assert_eq!(effects(&mut phase, Event::Step { to: 2.0 + 1.0 / 30.0 }), vec![Effect::Clock(None), Effect::Seek { to: 2.0 + 1.0 / 30.0, exact: true }]);
    assert_eq!(phase, Phase::Buffering { at: 2.0 + 1.0 / 30.0, play: false, seeking: true });
    assert!(phase.is_seeking());
    assert_eq!(effects(&mut phase, Event::Shown { pts: 2.0 + 1.0 / 30.0, target: now, lead: 0.0, rate: 1.0 }), vec![]);
    assert_eq!(phase, Phase::Paused { at: 2.0 + 1.0 / 30.0 });
    assert!(!phase.is_seeking());

    // Paused and Ended -> Buffering { play: false, seeking: true } with exact seek.
    for mut phase in [Phase::Paused { at: 5.0 }, Phase::Ended { at: 10.0 }] {
        assert_eq!(effects(&mut phase, Event::Step { to: 4.5 }), vec![Effect::Seek { to: 4.5, exact: true }]);
        assert_eq!(phase, Phase::Buffering { at: 4.5, play: false, seeking: true });
        assert!(phase.is_seeking());
    }

    // Idle (parked) -> remembers exact seek and opens paused when drawn.
    let mut idle = Phase::Idle { at: 3.0, seek: None };
    assert_eq!(effects(&mut idle, Event::Step { to: 3.1 }), vec![Effect::Seek { to: 3.1, exact: true }]);
    assert_eq!(idle, Phase::Idle { at: 3.1, seek: Some(SeekMode::Exact) });
    assert!(idle.is_seeking());
    assert_eq!(effects(&mut idle, Event::Open { play: false }), vec![Effect::Open { at: 3.1, exact: true }]);
    assert_eq!(idle, Phase::Opening { at: 3.1, play: false, seeking: true });

    // Opening (playing) -> flips to paused (play: false) and exact seek.
    let mut opening = Phase::Opening { at: 1.0, play: true, seeking: false };
    assert_eq!(effects(&mut opening, Event::Step { to: 1.1 }), vec![Effect::Seek { to: 1.1, exact: true }]);
    assert_eq!(opening, Phase::Opening { at: 1.1, play: false, seeking: true });

    // Failed -> no-op.
    let mut failed = Phase::Failed;
    assert_eq!(effects(&mut failed, Event::Step { to: 1.0 }), vec![]);
    assert_eq!(failed, Phase::Failed);
}

#[test]
fn audio_held_at_uses_live_clock_while_video_keeps_shown_picture() {
    use std::time::Duration;

    let t0 = rune_core::time::now();
    let t1 = t0 + Duration::from_millis(790);
    let clock = Anchor { at: t0, pos: 0.0, rate: 1.0 };
    let playing = Phase::Playing { clock };

    // Audio ignores stale `shown` (from open/seek) and holds at the elapsed clock position.
    let held_audio = playing.held_at(Kind::Audio, Some(0.0), Some(clock), t1);
    assert!((held_audio - 0.79).abs() < 1e-9, "got {held_audio}");

    // Video default must not move: holds at the picture on screen (`shown`), not the clock.
    assert_eq!(playing.held_at(Kind::Video, Some(0.0), Some(clock), t1), 0.0);
    assert_eq!(playing.held_at(Kind::Video, None, Some(clock), t1), 0.0);

    // Same-rate WASAPI drift nudge is honored; mismatched-rate clock is ignored.
    let nudged = Anchor { pos: 0.012, ..clock };
    let held_nudged = playing.held_at(Kind::Audio, Some(0.0), Some(nudged), t1);
    assert!((held_nudged - 0.802).abs() < 1e-9, "got {held_nudged}");
    let wrong_rate = Anchor { pos: 5.0, rate: 2.0, ..clock };
    let held_same_rate = playing.held_at(Kind::Audio, Some(0.0), Some(wrong_rate), t1);
    assert!((held_same_rate - 0.79).abs() < 1e-9, "got {held_same_rate}");

    // Playback rate != 1.0 scales elapsed time; non-positive / non-finite positions sanitize to 0.
    let fast = Phase::Playing { clock: Anchor { at: t0, pos: 1.0, rate: 2.0 } };
    assert!((fast.held_at(Kind::Audio, Some(1.0), None, t0 + Duration::from_millis(500)) - 2.0).abs() < 1e-9);
    let neg = Phase::Playing { clock: Anchor { at: t1, pos: 0.0, rate: 1.0 } };
    assert_eq!(neg.held_at(Kind::Audio, Some(0.0), None, t0), 0.0);
    let nan = Phase::Playing { clock: Anchor { at: t0, pos: f64::NAN, rate: 1.0 } };
    assert_eq!(nan.held_at(Kind::Audio, Some(0.0), None, t1), 0.0);

    // Non-playing audio phases return the phase's own time even if `shown` was stale.
    assert_eq!(Phase::Paused { at: 4.2 }.held_at(Kind::Audio, Some(3.0), None, t1), 4.2);
    assert_eq!(Phase::Ended { at: 8.0 }.held_at(Kind::Audio, Some(0.0), None, t1), 8.0);
    assert_eq!(Phase::Buffering { at: 3.0, play: false, seeking: true }.held_at(Kind::Audio, Some(0.0), None, t1), 3.0);
    assert_eq!(Phase::Failed.held_at(Kind::Audio, Some(3.0), None, t1), 0.0);
}

#[test]
fn audio_pause_seek_resume_sequence_holds_positions_with_zero_lead() {
    use std::time::Duration;

    let t0 = rune_core::time::now();
    assert_eq!(play_lead(Kind::Audio, 1.0 / 120.0), 0.0);
    assert_eq!(play_lead(Kind::Video, 1.0 / 120.0), 1.0 / 120.0);

    // Open at 0.0, play for 0.79 s, pause.
    let mut phase = Phase::Buffering { at: 0.0, play: true, seeking: false };
    effects(&mut phase, Event::Shown { pts: 0.0, target: t0, lead: 0.0, rate: 1.0 });
    let t1 = t0 + Duration::from_millis(790);
    let at1 = phase.held_at(Kind::Audio, Some(0.0), None, t1);
    effects(&mut phase, Event::Pause { at: at1 });
    assert_eq!(phase, Phase::Paused { at: at1 });
    assert!((audio_paused_clip_time(at1, Some(8.0), false) - 0.79).abs() < 1e-9);

    // Seek to 3.0, play for 1.20 s, pause at 4.20, resume at 4.20, check 0.60 s later.
    effects(&mut phase, Event::Seek { to: 3.0, exact: true });
    let t2 = t1 + Duration::from_millis(50);
    effects(&mut phase, Event::Shown { pts: 3.0, target: t2, lead: 0.0, rate: 1.0 });
    let lead = play_lead(Kind::Audio, 1.0 / 120.0);
    effects(&mut phase, Event::Play { target: t2, lead, rate: 1.0 });
    let t3 = t2 + Duration::from_millis(1200);
    let at2 = phase.held_at(Kind::Audio, Some(3.0), None, t3);
    effects(&mut phase, Event::Pause { at: at2 });
    assert!((at2 - 4.2).abs() < 1e-9, "got {at2}");
    assert!((audio_paused_clip_time(at2, Some(8.0), false) - 4.2).abs() < 1e-9);

    let t4 = t3 + Duration::from_millis(200);
    effects(&mut phase, Event::Play { target: t4, lead, rate: 1.0 });
    let Phase::Playing { clock } = phase else { panic!("{phase:?}") };
    assert!((clock.pos - 4.2).abs() < 1e-9);
    assert!((clock.position(t4 + Duration::from_millis(600)) - 4.8).abs() < 1e-9);

    // Clip-time mapping edge cases: non-looping clamps at/past duration; looping wraps.
    assert_eq!(audio_paused_clip_time(8.0, Some(8.0), false), 8.0);
    assert_eq!(audio_paused_clip_time(8.05, Some(8.0), false), 8.0);
    assert_eq!(audio_paused_clip_time(16.5, Some(8.0), false), 8.0);
    assert_eq!(audio_paused_clip_time(8.0, Some(8.0), true), 0.0);
    assert!((audio_paused_clip_time(10.5, Some(8.0), true) - 2.5).abs() < 1e-9);
    assert_eq!(audio_paused_clip_time(4.5, None, false), 4.5);
    assert_eq!(audio_paused_clip_time(4.5, Some(0.0), false), 4.5);
    assert_eq!(audio_paused_clip_time(-1.0, Some(8.0), false), 0.0);
    assert_eq!(audio_paused_clip_time(f64::NAN, Some(8.0), false), 0.0);
}
