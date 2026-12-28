//! Poster answers that arrive too late to count: after the clip failed, or after a newer request
//! or a native player took over from the request. Each runs the real [`step`] and turn on the scripted player.

use super::*;

fn clip(audio: bool, script: &[Sym]) -> New {
    let mut new = New::new(audio, rune_core::time::now());
    for &sym in script {
        new.run(sym);
    }
    new
}

fn posters_shown(new: &New) -> usize {
    new.fake.log.iter().filter(|cmd| matches!(cmd, Cmd::Poster(_))).count()
}

#[test]
fn a_poster_after_a_failed_one_keeps_surface_empty_without_placeholder() {
    let mut new = clip(false, &[Pull(Script::LOADING), Seek(0.3), Pull(Script::LOADING), Land(Done::Err), Pull(Script::LOADING)]);
    assert_eq!(new.fake.log.iter().filter(|cmd| matches!(cmd, Cmd::Ask(_))).count(), 2, "two decodes queued");
    assert!(!new.c.failed(), "the first decode was for a time the handle left");
    new.run(Land(Done::Err));
    new.run(Pull(Script::LOADING));
    assert_eq!(new.c.run, Run::Failed { error: "load failed".into(), drawn: true });
    assert_eq!(posters_shown(&new), 0, "no frame or synthetic placeholder is pushed on failure");
    assert!(!new.fake.log.iter().any(|cmd| matches!(cmd, Cmd::Frame(_))));
    let frame_id = new.c.frame_id;

    new.fake.done = Some((new.fake.asked, Done::Frame));
    new.run(Pull(Script::LOADING));

    assert_eq!(posters_shown(&new), 0, "a late poster never paints over a failed clip");
    assert_eq!(new.c.frame_id, frame_id);
    assert_eq!(new.c.run, Run::Failed { error: "load failed".into(), drawn: true });
}

#[test]
fn a_late_poster_error_leaves_a_working_player_playing() {
    let mut new = clip(false, &[Preload, Play, Pull(Script::FRAME)]);
    assert!(new.fake.log.contains(&Cmd::Frame(1)), "a native frame arrived");
    let generation = new.c.generation;

    new.run(Land(Done::Err));
    new.run(Pull(Script::FRAME));

    assert!(new.c.playing());
    assert!(new.c.stage.ready());
    assert!(!new.fake.log.contains(&Cmd::Drop));
    assert_eq!(new.c.generation, generation);
}

#[test]
fn a_request_from_before_a_player_does_not_answer_the_one_after_it() {
    let mut new = clip(false, &[Preload, Play, Pull(Script::LOADING), Pause, Park, Pull(Script::LOADING)]);
    let (stale, current) = (Attempt::default(), new.fake.asked);
    assert_ne!(stale, current);
    assert_eq!(new.c.stage, Stage::Poster);

    new.fake.done = Some((stale, Done::Frame));
    new.run(Pull(Script::LOADING));
    assert_eq!(posters_shown(&new), 0, "the stale frame is for an older position");
    assert!(new.c.meta.is_some(), "its facts still count");

    new.fake.done = Some((current, Done::Frame));
    new.run(Pull(Script::LOADING));
    assert_eq!(posters_shown(&new), 1);
}

#[test]
fn a_poster_for_an_older_paused_seek_neither_shows_nor_fails() {
    let mut new = clip(false, &[Pull(Script::LOADING), Seek(0.3), Pull(Script::LOADING)]);
    assert_eq!(new.fake.log.iter().filter(|cmd| matches!(cmd, Cmd::Ask(_))).count(), 2, "a decode at 0, then at 0.3");
    let (older, newer) = (new.fake.pending[0], new.fake.asked);
    assert_ne!(older, newer);

    new.fake.done = Some((older, Done::Frame));
    new.run(Pull(Script::LOADING));
    assert_eq!(posters_shown(&new), 0, "frame 0 isn't the picture at 0.3");
    assert!(new.c.meta.is_some(), "its facts still count");
    new.fake.done = Some((older, Done::Err));
    new.run(Pull(Script::LOADING));
    assert!(!new.c.failed(), "0.3 may still decode");

    new.fake.done = Some((newer, Done::Frame));
    new.run(Pull(Script::LOADING));
    assert_eq!(posters_shown(&new), 1);
}

/// The worker answers for a time the handle left before the next pull can ask for the seek's
/// time: its error is for a poster nobody wants, and the seek still decodes. // differs from dev
#[test]
fn a_poster_error_overtaken_by_a_seek_waits_for_the_new_time() {
    let mut new = clip(false, &[Pull(Script::LOADING), Seek(0.3)]);
    let stale = new.fake.asked;
    new.fake.done = Some((stale, Done::Err));
    new.run(Pull(Script::LOADING));

    assert!(!new.c.failed(), "the seek at 0.3 may still decode");
    assert!(new.fake.log.contains(&Cmd::Ask(0.3)), "the same pull asked for the time the handle wants");
    let current = new.fake.asked;
    assert_ne!(current, stale);

    new.fake.done = Some((current, Done::Frame));
    new.run(Pull(Script::LOADING));
    assert_eq!(posters_shown(&new), 1, "the poster at 0.3 shows");
}

/// A successful answer for a time the handle left brings the clip's facts but never its frame.
/// // differs from dev: dev showed it until the new time decoded.
#[test]
fn a_poster_frame_overtaken_by_a_seek_does_not_show_before_the_new_time() {
    let mut new = clip(false, &[Pull(Script::LOADING), Seek(0.3)]);
    let stale = new.fake.asked;
    new.fake.done = Some((stale, Done::Frame));
    new.run(Pull(Script::LOADING));

    assert_eq!(posters_shown(&new), 0, "frame 0 isn't the picture at 0.3");
    assert!(new.c.meta.is_some(), "its facts still count");
    let current = new.fake.asked;
    assert_ne!(current, stale, "the pull asked for 0.3");

    new.fake.done = Some((current, Done::Frame));
    new.run(Pull(Script::LOADING));
    assert_eq!(posters_shown(&new), 1);
}

/// A seek past the end that the clip's own length clamps back onto the poster's time is the same
/// picture, so the finished poster shows rather than waiting for a redundant decode of the end.
/// // differs from dev: dev compared the raw times, which left the surface blank.
#[test]
fn a_seek_past_the_end_still_shows_the_poster_its_length_clamps_to() {
    let mut new = clip(false, &[Seek(1.0), Pull(Script::LOADING), Seek(2.0)]);
    let stale = new.fake.asked;
    new.fake.done = Some((stale, Done::Frame));
    new.run(Pull(Script::LOADING));

    assert_eq!(new.c.duration, Some(1.0), "the answer opened the clip");
    assert_eq!(posters_shown(&new), 1, "the poster at the end is the picture the seek asks for");
}

/// A slow worker, each answer one request behind, while the app seeks to the same time again
/// and again: every answer is for the time asked for, so each shows.
#[test]
fn posters_for_repeated_seeks_to_one_time_all_show() {
    let mut c = Control::default();
    let meta = Meta { duration: 1.0, size: Some((64, 36)), frame: Some(0.25), sound: false };
    let (mut owed, mut shown) = (None, 0);
    for _ in 0..30 {
        step(&mut c, Event::Seek { to: 0.3, exact: true });
        let AskPoster(_, attempt) = only(step(&mut c, Event::Pull)) else { panic!("asks for a poster") };
        if let Some(answered) = owed.replace(attempt)
            && step(&mut c, Event::PosterDone { attempt: answered, result: Ok(meta) }) == Effects::one(Effect::ShowPoster)
        {
            shown += 1;
        }
    }
    assert_eq!(shown, 29);
}

#[test]
fn a_superseded_poster_keeps_the_clips_frame_timing() {
    let mut c = Control::default();
    let AskPoster(0.0, stale) = only(step(&mut c, Event::Preload)) else { panic!("asks for a poster") };
    step(&mut c, Event::Play);
    step(&mut c, Event::PlayerMade { created: rune_core::time::now() });
    // The poster lands after the player took over, before its item is ready.
    let sixty = Meta { duration: 1.0, size: Some((64, 36)), frame: Some(1.0 / 60.0), sound: false };
    assert!(step(&mut c, Event::PosterDone { attempt: stale, result: Ok(sixty) }).is_empty());
    let now = rune_core::time::now();
    for effect in step(&mut c, Event::Item { item: Item::Ready, now }) {
        if effect == Effect::ReadFacts {
            // What a ready item reports, which has no frame timing of its own.
            c.open(Ok(Meta { duration: 1.0, size: Some((64, 36)), frame: Some(1.0 / 30.0), sound: false }));
        }
    }
    step(&mut c, Event::Framed { shown: 0.0 });
    step(&mut c, Event::Pause);
    step(&mut c, Event::Seek { to: 0.02, exact: true });
    step(&mut c, Event::Reconcile { now });

    assert_eq!(c.meta.and_then(|m| m.frame), Some(1.0 / 60.0));
    let Stage::Ready { settle, .. } = c.stage else { panic!("ready") };
    assert!(settle.waiting(), "20 ms is the next frame at 60 fps, so the pull waits for it");
}

fn only(effects: Effects<Effect>) -> Effect {
    let mut effects = effects.into_iter();
    let effect = effects.next().unwrap();
    assert!(effects.next().is_none());
    effect
}

use Effect::AskPoster;

#[test]
fn an_audio_load_failure_fails_the_clip() {
    let new = clip(true, &[LoadAudio, Land(Done::Err), Pull(Script::READY)]);
    assert_eq!(new.c.state(), PlayerState::Failed("load failed".into()));
}

#[test]
fn an_audio_load_error_after_another_open_changes_nothing() {
    let mut new = clip(true, &[LoadAudio, Open, Play, Pull(Script::READY)]);
    assert!(new.c.stage.ready());
    let generation = new.c.generation;

    new.run(Land(Done::Err));
    new.run(Pull(Script::READY));

    assert_eq!(new.c.state(), PlayerState::Playing);
    assert!(!new.fake.log.contains(&Cmd::Drop));
    assert_eq!(new.c.generation, generation);
}

#[test]
fn an_audio_load_error_before_another_open_fails_the_clip() {
    let mut new = clip(true, &[LoadAudio, Play, Land(Done::Err), Pull(Script::READY)]);
    assert_eq!(new.c.state(), PlayerState::Failed("load failed".into()));
    new.run(Open);
    new.run(Pull(Script::READY));
    assert_eq!(new.c.state(), PlayerState::Failed("load failed".into()));
    assert!(!new.fake.log.contains(&Cmd::Make));
}

/// A request before a player and one after it, both owed: each answer carries its own request.
#[test]
fn overlapping_requests_either_side_of_a_player_answer_for_themselves() {
    walk(
        &[Preload, Play, Pull(Script::LOADING), Pause, Park, Pull(Script::LOADING)],
        &[Play, Pause, Seek(0.3), Land(Done::Err), Land(Done::Frame), Land(Done::Facts), Park, Pull(Script::LOADING), Pull(Script::FRAME)],
        6,
    );
}

/// Two paused seeks' requests, both owed, and what lands for each in any order.
#[test]
fn paused_seeks_answer_for_their_own_requests() {
    walk(
        &[Pull(Script::LOADING), Seek(0.3), Pull(Script::LOADING)],
        &[Seek(0.6), Land(Done::Err), Land(Done::Frame), Land(Done::FrameFails), Open, Play, Pull(Script::LOADING), Pull(Script::FRAME)],
        6,
    );
}

/// Every order of two requests either side of a player, with answers that fail or land.
#[test]
fn late_poster_answers_in_any_order_match_the_fenced_flags() {
    walk(
        &[],
        &[Play, Pause, Seek(0.3), Preload, Land(Done::Err), Land(Done::Frame), Land(Done::FrameFails), Fail, Park, Pull(Script::LOADING), Pull(Script::FRAME)],
        6,
    );
}

#[test]
fn placeholder_playlist_open_reads_facts_once_item_is_ready() {
    for kind in [Kind::Audio, Kind::Video] {
        let mut c = Control { kind, ..Control::default() };
        let placeholder = Meta { duration: f64::NAN, size: None, frame: None, sound: kind == Kind::Audio };
        c.open(Ok(placeholder));
        assert!(c.opened());
        assert_eq!(c.duration, None);
        assert_eq!(c.size, None);

        let now = rune_core::time::now();
        step(&mut c, Event::Play);
        step(&mut c, Event::PlayerMade { created: now });
        let effects = step(&mut c, Event::Item { item: Item::Ready, now });
        assert!(effects.into_iter().any(|e| e == Effect::ReadFacts), "{kind:?} must read facts on ready");

        let size = (kind == Kind::Video).then_some((1280, 720));
        c.open(Ok(Meta { duration: 12.0, size, frame: None, sound: true }));
        assert_eq!(c.duration, Some(12.0));
        assert_eq!(c.size, size);
    }
}

fn ready_video_without_frame() -> (Control, Meta) {
    let mut c = Control::default();
    let meta = Meta { duration: 3.0, size: Some((32, 32)), frame: Some(0.1), sound: true };
    let now = rune_core::time::now();
    c.open(Ok(meta));
    step(&mut c, Event::Play);
    step(&mut c, Event::PlayerMade { created: now });
    step(&mut c, Event::Item { item: Item::Ready, now });
    (c, meta)
}

#[test]
fn a_ready_player_in_a_picture_gap_asks_once_and_shows_the_still() {
    let (mut c, meta) = ready_video_without_frame();
    let AskPoster(at, attempt) = only(step(&mut c, Event::PictureGap { at: 1.8 })) else {
        panic!("ready player with empty surface asks for a gap-fill poster");
    };
    assert_eq!(at, 1.8);
    assert!(c.stage.ready(), "gap-fill request keeps the native player stage");
    // Repeated pulls in the same gap must not queue duplicate poster decodes.
    assert!(step(&mut c, Event::PictureGap { at: 1.9 }).is_empty());

    assert_eq!(
        step(&mut c, Event::PosterDone { attempt, result: Ok(meta) }),
        Effects::one(Effect::ShowPoster),
    );
    step(&mut c, Event::PosterShown { shown: 1.45 });
    assert_eq!(c.presented, Some(1.45));
    assert!(step(&mut c, Event::PictureGap { at: 2.2 }).is_empty());
}

#[test]
fn a_real_player_frame_makes_an_in_flight_gap_still_stale() {
    let (mut c, meta) = ready_video_without_frame();
    let AskPoster(_, attempt) = only(step(&mut c, Event::PictureGap { at: 0.1 })) else {
        panic!("asks for gap-fill poster");
    };
    step(&mut c, Event::Framed { shown: 0.5 });
    assert_eq!(c.presented, Some(0.5));
    assert!(step(&mut c, Event::PosterDone { attempt, result: Ok(meta) }).is_empty());
    assert!(step(&mut c, Event::PictureGap { at: 2.0 }).is_empty());
}

#[test]
fn a_failed_gap_still_does_not_fail_a_ready_player() {
    let (mut c, _) = ready_video_without_frame();
    let AskPoster(_, attempt) = only(step(&mut c, Event::PictureGap { at: 2.0 })) else {
        panic!("asks for gap-fill poster");
    };
    let generation = c.generation;
    assert!(step(&mut c, Event::PosterDone { attempt, result: Err("decode failed".into()) }).is_empty());
    assert!(!c.failed(), "live playback continues when a gap-fill still fails");
    assert!(c.playing());
    assert_eq!(c.generation, generation);
    // Does not spin-retry after a failed gap-fill request.
    assert!(step(&mut c, Event::PictureGap { at: 2.1 }).is_empty());
}

#[test]
fn a_seek_while_ready_invalidates_an_in_flight_gap_still() {
    let (mut c, meta) = ready_video_without_frame();
    let AskPoster(_, stale) = only(step(&mut c, Event::PictureGap { at: 0.1 })) else {
        panic!("asks for leading gap-fill poster");
    };
    step(&mut c, Event::Seek { to: 2.2, exact: true });
    assert!(step(&mut c, Event::PosterDone { attempt: stale, result: Ok(meta) }).is_empty());

    let now = rune_core::time::now();
    step(&mut c, Event::Reconcile { now });
    let AskPoster(at, fresh) = only(step(&mut c, Event::PictureGap { at: 2.2 })) else {
        panic!("asks for trailing gap-fill poster after seek");
    };
    assert_eq!(at, 2.2);
    assert_ne!(fresh, stale);
    assert_eq!(
        step(&mut c, Event::PosterDone { attempt: fresh, result: Ok(meta) }),
        Effects::one(Effect::ShowPoster),
    );
}
