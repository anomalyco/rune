//! End-to-end tests for `El::on_sequence_end` / `El::on_sequence_end_any` /
//! `El::on_sequence_end_handler` and `LoopTrack::take_sequence_end`.

use std::cell::Cell;
use std::rc::Rc;

use super::*;
use crate::el::{col, el};
use rune_motion::LoopTrack;
use crate::{Beat, Easing, El, Env, LoopSpec, Runtime, Sequence, Transition, TxHandler};

const DT: f64 = 1.0 / 60.0;

const FADE_IN: &[Beat] = &[
    Beat::new(0.0).opacity(0.0),
    Beat::new(0.2).opacity(1.0).easing(Easing::LINEAR),
];

const FADE_SLOW: &[Beat] = &[
    Beat::new(0.0).opacity(0.0),
    Beat::new(0.5).opacity(1.0).easing(Easing::LINEAR),
];

const FADE_TINY: &[Beat] = &[
    Beat::new(0.0).opacity(0.0),
    Beat::new(1e-6).opacity(1.0).easing(Easing::LINEAR),
];

fn run_to_rest<S: 'static>(rt: &mut Runtime<S>, max_frames: usize) -> usize {
    for i in 1..=max_frames {
        if !rt.frame(DT) {
            return i;
        }
    }
    max_frames
}

#[test]
fn loop_track_take_sequence_end_is_one_shot_and_respects_retime_and_finish() {
    let mut track = LoopTrack::new(LoopSpec::sequence(Sequence::new(FADE_IN)), 0.0);
    assert!(track.is_one_shot_sequence());
    assert!(!track.take_sequence_end(0.1));
    assert!(!track.sequence_end_reported());
    assert!(track.take_sequence_end(0.2));
    assert!(track.sequence_end_reported());
    assert!(!track.take_sequence_end(0.5));
    // Calling finish() again must not clear the reported flag.
    track.finish();
    assert!(track.sequence_end_reported());
    assert!(!track.take_sequence_end(1.0));

    // Retiming to a different sequence starts a fresh unreported play.
    track.retime(LoopSpec::sequence(Sequence::new(FADE_SLOW)), 1.0);
    assert!(!track.sequence_end_reported());
    assert!(!track.take_sequence_end(1.2));
    assert!(track.take_sequence_end(1.5));

    // Disabled tracks and repeating/non-sequence tracks never report.
    let mut disabled = LoopTrack::new(LoopSpec::sequence(Sequence::new(FADE_IN)), 0.0);
    disabled.set_enabled(false, 0.05, true);
    assert!(!disabled.take_sequence_end(1.0));

    let mut repeating =
        LoopTrack::new(LoopSpec::sequence(Sequence::new(FADE_IN).repeating()), 0.0);
    assert!(!repeating.is_one_shot_sequence());
    repeating.finish();
    assert!(!repeating.take_sequence_end(10.0));

    let mut slide = LoopTrack::with_times(LoopSpec::slide(0.2, [0.0, 0.0], [1.0, 0.0]), 1, 0.0);
    assert!(!slide.is_one_shot_sequence());
    assert!(!slide.take_sequence_end(1.0));
}

#[test]
fn one_shot_sequence_fires_once_after_delay_and_duration_and_can_unmount_self() {
    #[derive(Default)]
    struct App {
        ends: usize,
        hide_on_end: bool,
        gone: bool,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut root = col().size(200.0, 120.0);
        if !s.gone {
            root = root.child(
                el().key("badge")
                    .size(40.0, 20.0)
                    .transition(Transition::none())
                    .sequence(Sequence::new(FADE_IN).delay(0.1))
                    .on_sequence_end(|st: &mut App, _| {
                        st.ends += 1;
                        if st.hide_on_end {
                            st.gone = true;
                        }
                    }),
            );
        }
        root
    }

    let mut rt = Runtime::new(App::default(), view, (200.0, 120.0), Env::new(true, 1.0));
    assert!(!rt.frame(0.0));
    assert_eq!(rt.state.ends, 0);
    assert!(rt.frame(0.15));
    assert_eq!(rt.state.ends, 0, "must not fire mid-sequence");
    // Advance past delay (0.1) + duration (0.2): queues the callback and requests one more frame.
    assert!(rt.frame(0.2));
    assert_eq!(rt.state.ends, 0, "queued for next frame, not invoked inline");
    assert!(!rt.frame(0.0));
    assert_eq!(rt.state.ends, 1);

    // Subsequent frames and unrelated commits must not fire again.
    rt.invalidate();
    for _ in 0..5 {
        assert!(!rt.frame(DT));
    }
    assert_eq!(rt.state.ends, 1);

    // Removing the element from inside the handler commits cleanly with no re-entrancy panic.
    let mut self_remove = Runtime::new(
        App { hide_on_end: true, ..Default::default() },
        view,
        (200.0, 120.0),
        Env::new(true, 1.0),
    );
    self_remove.frame(0.0);
    assert!(self_remove.frame(0.35));
    assert!(!self_remove.frame(0.0));
    assert_eq!(self_remove.state.ends, 1);
    assert!(self_remove.state.gone);
    assert!(self_remove.elements().into_iter().all(|e| e.key.as_deref() != Some("badge")));
}

#[test]
fn release_and_tiny_duration_sequences_fire_once() {
    #[derive(Default)]
    struct App {
        release_ends: usize,
        tiny_ends: usize,
    }

    fn view(_: &App, _: &mut Cx<App>) -> El {
        col()
            .size(200.0, 120.0)
            .child(
                el().key("rel")
                    .size(40.0, 20.0)
                    .sequence(Sequence::new(FADE_IN).release())
                    .on_sequence_end(|s: &mut App, _| s.release_ends += 1),
            )
            .child(
                el().key("tiny")
                    .size(40.0, 20.0)
                    .sequence(Sequence::new(FADE_TINY))
                    .on_sequence_end(|s: &mut App, _| s.tiny_ends += 1),
            )
    }

    let mut rt = Runtime::new(App::default(), view, (200.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    run_to_rest(&mut rt, 30);
    assert_eq!(rt.state.tiny_ends, 1);
    assert_eq!(rt.state.release_ends, 1);
}

#[test]
fn reduced_motion_and_explicit_settle_fire_immediately_while_essential_plays_out() {
    #[derive(Default)]
    struct App {
        ends: usize,
        essential_ends: usize,
    }

    fn view(_: &App, _: &mut Cx<App>) -> El {
        col()
            .size(200.0, 120.0)
            .child(
                el().key("badge")
                    .size(40.0, 20.0)
                    .sequence(Sequence::new(FADE_SLOW))
                    .on_sequence_end(|s: &mut App, _| s.ends += 1),
            )
            .child(
                el().key("essential")
                    .size(40.0, 20.0)
                    .looping(LoopSpec::sequence(Sequence::new(FADE_SLOW)).essential(true))
                    .on_sequence_end(|s: &mut App, _| s.essential_ends += 1),
            )
    }

    let mut reduced = Runtime::new(App::default(), view, (200.0, 120.0), Env::new(true, 1.0));
    reduced.set_system_reduced_motion(true);
    assert!(reduced.frame(0.0));
    reduced.frame(0.0);
    assert_eq!(reduced.state.ends, 1, "reduced motion lands non-essential sequence right away");
    assert_eq!(reduced.state.essential_ends, 0, "essential sequence still plays out");
    assert!(reduced.frame(0.6));
    assert!(!reduced.frame(0.0));
    assert_eq!(reduced.state.ends, 1);
    assert_eq!(reduced.state.essential_ends, 1);

    // Explicit settle_all lands both immediately.
    let mut settled = Runtime::new(App::default(), view, (200.0, 120.0), Env::new(true, 1.0));
    settled.frame(0.0);
    settled.settle_all();
    assert!(settled.frame(0.0));
    assert!(!settled.frame(0.0));
    assert_eq!(settled.state.ends, 1);
    assert_eq!(settled.state.essential_ends, 1);
}

#[test]
fn repeating_sequence_never_fires() {
    fn view(_: &usize, _: &mut Cx<usize>) -> El {
        col().size(200.0, 120.0).child(
            el().key("pulse")
                .size(40.0, 20.0)
                .sequence(Sequence::new(FADE_IN).repeating())
                .on_sequence_end(|ends: &mut usize, _| *ends += 1),
        )
    }

    let mut rt = Runtime::new(0usize, view, (200.0, 120.0), Env::new(true, 1.0));
    for _ in 0..30 {
        rt.frame(DT);
    }
    rt.set_system_reduced_motion(true);
    rt.frame(0.0);
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);
    rt.frame(0.0);
    assert_eq!(rt.state, 0);
}

#[test]
fn replacing_dropping_rekeying_and_exiting_handle_callbacks_cleanly() {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Mode {
        Fast,
        Slow,
        Dropped,
        Removed,
    }

    struct App {
        mode: Mode,
        key: &'static str,
        ends: usize,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut root = col().size(200.0, 120.0);
        if s.mode != Mode::Removed {
            let mut badge = el()
                .key(s.key)
                .size(40.0, 20.0)
                .transition(Transition::opacity())
                .on_sequence_end(|st: &mut App, _| st.ends += 1);
            badge = match s.mode {
                Mode::Fast => badge.sequence(Sequence::new(FADE_IN)),
                Mode::Slow => badge.sequence(Sequence::new(FADE_SLOW)),
                Mode::Dropped | Mode::Removed => badge,
            };
            root = root.child(badge);
        }
        root
    }

    // Replace mid-play: only the replacement's end is reported.
    let mut rt = Runtime::new(
        App { mode: Mode::Fast, key: "a", ends: 0 },
        view,
        (200.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.frame(0.1);
    rt.update(|s, _| s.mode = Mode::Slow);
    rt.frame(0.0);
    rt.frame(0.2);
    rt.frame(0.0);
    assert_eq!(rt.state.ends, 0, "replaced fast sequence must not report");
    assert!(rt.frame(0.35));
    assert!(!rt.frame(0.0));
    assert_eq!(rt.state.ends, 1, "replacement slow sequence reports once");

    // Re-keying replays and reports again.
    rt.update(|s, _| {
        s.key = "b";
        s.mode = Mode::Fast;
    });
    rt.frame(0.0);
    run_to_rest(&mut rt, 30);
    assert_eq!(rt.state.ends, 2);

    // Dropping the sequence mid-play suppresses completion.
    let mut dropped = Runtime::new(
        App { mode: Mode::Fast, key: "a", ends: 0 },
        view,
        (200.0, 120.0),
        Env::new(true, 1.0),
    );
    dropped.frame(0.0);
    dropped.frame(0.05);
    dropped.update(|s, _| s.mode = Mode::Dropped);
    dropped.frame(0.0);
    dropped.frame(0.5);
    dropped.frame(0.0);
    assert_eq!(dropped.state.ends, 0);

    // Removing the element mid-play (with an exit transition) suppresses completion.
    let mut exiting = Runtime::new(
        App { mode: Mode::Fast, key: "a", ends: 0 },
        view,
        (200.0, 120.0),
        Env::new(true, 1.0),
    );
    exiting.frame(0.0);
    exiting.frame(0.05);
    exiting.update(|s, _| s.mode = Mode::Removed);
    run_to_rest(&mut exiting, 60);
    assert_eq!(exiting.state.ends, 0);
}

#[test]
fn on_sequence_end_any_and_handler_variants_fire_and_respect_live_only() {
    struct App {
        any_hits: Rc<Cell<usize>>,
        handler_hits: usize,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let hits = s.any_hits.clone();
        col()
            .size(200.0, 120.0)
            .child(
                el().key("any")
                    .size(40.0, 20.0)
                    .sequence(Sequence::new(FADE_IN))
                    .on_sequence_end_any(move |tx| {
                        hits.set(hits.get() + 1);
                        tx.live_only();
                    }),
            )
            .child(
                el().key("erased")
                    .size(40.0, 20.0)
                    .sequence(Sequence::new(FADE_IN))
                    .on_sequence_end_handler(TxHandler::new(|st: &mut App, _| {
                        st.handler_hits += 1;
                    })),
            )
    }

    let any_hits = Rc::new(Cell::new(0));
    let mut rt = Runtime::new(
        App { any_hits: any_hits.clone(), handler_hits: 0 },
        view,
        (200.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    run_to_rest(&mut rt, 30);
    assert_eq!(any_hits.get(), 1);
    assert_eq!(rt.state.handler_hits, 1);
}
