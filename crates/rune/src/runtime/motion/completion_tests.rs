//! End-to-end tests for `AnimExt::completion` / `MotionEvent::Completed` wiring in `RuntimeCore` (#5072).

use super::*;
use crate::el::{col, el};
use crate::{AnimExt, Curve, Easing, El, Env, MotionEvent, Runtime, Spring, Transition, Tx};

const DT: f64 = 1.0 / 60.0;

fn run_to_rest<S: 'static>(rt: &mut Runtime<S>, max_frames: usize) -> usize {
    for i in 1..=max_frames {
        if !rt.frame(DT) {
            return i;
        }
    }
    max_frames
}

#[test]
fn natural_settle_fires_el_tx_and_motion_events() {
    #[derive(Default)]
    struct App {
        faded: bool,
        wide: bool,
        el_log: Vec<(u64, bool)>,
        tx_log: Vec<(u64, bool)>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        col().size(200.0, 120.0).child(
            el().key("card")
                .size(if s.wide { 140.0 } else { 60.0 }, 40.0)
                .opacity(if s.faded { 0.25 } else { 1.0 })
                .opacity_motion(Curve::tween(0.12, Easing::LINEAR).completion(11))
                .frame_motion(Curve::tween(0.12, Easing::LINEAR).completion(22))
                .on_anim_complete(|st: &mut App, token, finished, _| {
                    st.el_log.push((token, finished));
                }),
        )
    }

    let mut rt = Runtime::new(App::default(), view, (200.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(rt.motion_events().is_empty(), "initial mount emits no completions");

    rt.update(|s, tx| {
        s.faded = true;
        s.wide = true;
        tx.on_anim_complete(11, |st: &mut App, finished, _| st.tx_log.push((11, finished)));
        tx.on_anim_complete(22, |st: &mut App, finished, _| st.tx_log.push((22, finished)));
    });
    run_to_rest(&mut rt, 60);

    assert_eq!(rt.state.el_log.len(), 2, "both opacity and frame settle once: {:?}", rt.state.el_log);
    assert!(rt.state.el_log.contains(&(11, true)));
    assert!(rt.state.el_log.contains(&(22, true)));
    assert_eq!(rt.state.tx_log.len(), 2, "both Tx callbacks fire once: {:?}", rt.state.tx_log);
    assert!(rt.state.tx_log.contains(&(11, true)));
    assert!(rt.state.tx_log.contains(&(22, true)));
    assert_eq!(rt.motion.completions.pending_callback_count(), 0);

    let events = rt.take_motion_events();
    assert_eq!(events.len(), 2, "take_motion_events returns both completed events: {events:?}");
    assert!(events.iter().any(|e| matches!(e, MotionEvent::Completed { token: 11, finished: true, .. })));
    assert!(events.iter().any(|e| matches!(e, MotionEvent::Completed { token: 22, finished: true, .. })));
    assert!(rt.take_motion_events().is_empty(), "second take_motion_events is empty");
}

#[test]
fn mid_flight_retarget_fires_cancelled_then_settled() {
    #[derive(Default)]
    struct App {
        opacity: f32,
        token: u64,
        el_log: Vec<(u64, bool)>,
        tx_log: Vec<(u64, bool)>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        col().size(200.0, 120.0).child(
            el().key("card")
                .size(80.0, 40.0)
                .opacity(s.opacity)
                .opacity_motion(Curve::tween(0.3, Easing::LINEAR).completion(s.token))
                .on_anim_complete(|st: &mut App, token, finished, _| {
                    st.el_log.push((token, finished));
                }),
        )
    }

    let mut rt = Runtime::new(
        App { opacity: 1.0, token: 1, el_log: Vec::new(), tx_log: Vec::new() },
        view,
        (200.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    rt.update(|s, tx| {
        s.opacity = 0.0;
        s.token = 1;
        tx.on_anim_complete(1, |st: &mut App, finished, _| st.tx_log.push((1, finished)));
    });
    // Step partway through the 0.3 s tween; nothing has settled yet.
    assert!(rt.frame(0.05));
    assert!(rt.frame(0.05));
    assert!(rt.state.el_log.is_empty());
    assert!(rt.state.tx_log.is_empty());

    // Interrupt and retarget mid-flight with token 2.
    rt.update(|s, tx| {
        s.opacity = 0.8;
        s.token = 2;
        tx.on_anim_complete(2, |st: &mut App, finished, _| st.tx_log.push((2, finished)));
    });
    run_to_rest(&mut rt, 120);

    assert_eq!(rt.state.el_log, [(1, false), (2, true)]);
    assert_eq!(rt.state.tx_log, [(1, false), (2, true)]);
    assert_eq!(rt.motion.completions.pending_callback_count(), 0);

    let events = rt.take_motion_events();
    assert_eq!(events.len(), 2);
    assert!(matches!(events[0], MotionEvent::Completed { token: 1, finished: false, .. }));
    assert!(matches!(events[1], MotionEvent::Completed { token: 2, finished: true, .. }));
}

#[test]
fn mid_flight_retarget_same_token_delivers_fifo() {
    #[derive(Default)]
    struct App {
        x: f32,
        log: Vec<(&'static str, bool)>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        col().size(200.0, 120.0).child(
            el().key("pill")
                .size(40.0, 40.0)
                .offset(s.x, 0.0)
                .offset_motion(Curve::tween(0.3, Easing::LINEAR).completion(7)),
        )
    }

    let mut rt = Runtime::new(App::default(), view, (200.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);

    rt.update(|s, tx| {
        s.x = 100.0;
        tx.on_anim_complete(7, |st: &mut App, finished, _| st.log.push(("first", finished)));
    });
    assert!(rt.frame(0.05));
    assert!(rt.frame(0.05));

    rt.update(|s, tx| {
        s.x = 20.0;
        tx.on_anim_complete(7, |st: &mut App, finished, _| st.log.push(("second", finished)));
    });
    run_to_rest(&mut rt, 120);

    assert_eq!(rt.state.log, [("first", false), ("second", true)]);
    assert_eq!(rt.motion.completions.pending_callback_count(), 0);
}

#[test]
fn reduced_motion_instant_settles_with_finished_true() {
    #[derive(Default)]
    struct App {
        moved: bool,
        el_log: Vec<(u64, bool)>,
        tx_log: Vec<(u64, bool)>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        col().size(200.0, 120.0).child(
            el().key("box")
                .size(if s.moved { 120.0 } else { 60.0 }, 40.0)
                .offset(if s.moved { 40.0 } else { 0.0 }, 0.0)
                .scale(if s.moved { 1.25 } else { 1.0 })
                .rotate(if s.moved { 0.5 } else { 0.0 })
                .blur(if s.moved { 4.0 } else { 0.0 })
                .frame_motion(Spring::SMOOTH.completion(101))
                .offset_motion(Spring::SMOOTH.completion(102))
                .scale_motion(Spring::SMOOTH.completion(103))
                .rotate_motion(Spring::SMOOTH.completion(104))
                .blur_motion(Spring::SMOOTH.completion(105))
                .on_anim_complete(|st: &mut App, token, finished, _| {
                    st.el_log.push((token, finished));
                }),
        )
    }

    let mut rt = Runtime::new(App::default(), view, (200.0, 120.0), Env::new(true, 1.0));
    rt.set_system_reduced_motion(true);
    rt.frame(0.0);

    rt.update(|s, tx| {
        s.moved = true;
        for tok in 101..=105 {
            tx.on_anim_complete(tok, move |st: &mut App, finished, _| {
                st.tx_log.push((tok, finished));
            });
        }
    });
    // Under Reduce Motion, spatial/scale/rotation/blur snap on the commit frame and queue
    // completions for immediate delivery on the next pass (no multi-frame tween).
    assert!(rt.frame(0.0), "settling frame stays awake to deliver queued completions");
    assert!(!rt.frame(0.0), "callbacks deliver and rest immediately under Reduce Motion");

    for tok in 101..=105 {
        assert!(rt.state.el_log.contains(&(tok, true)), "El::on_anim_complete missing {tok}: {:?}", rt.state.el_log);
        assert!(rt.state.tx_log.contains(&(tok, true)), "Tx::on_anim_complete missing {tok}: {:?}", rt.state.tx_log);
    }
    assert_eq!(rt.state.el_log.len(), 5);
    assert_eq!(rt.state.tx_log.len(), 5);
    assert_eq!(rt.take_motion_events().len(), 5);
    assert_eq!(rt.motion.completions.pending_callback_count(), 0);
}

#[test]
fn node_unmount_mid_flight_fires_false_without_panic_or_leak() {
    #[derive(Default)]
    struct App {
        mounted: bool,
        opacity: f32,
        el_log: Vec<(u64, bool)>,
        tx_log: Vec<(u64, bool)>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut root = col().size(200.0, 120.0);
        if s.mounted {
            root = root.child(
                el().key("ephemeral")
                    .size(80.0, 40.0)
                    .opacity(s.opacity)
                    .transition(Transition::opacity())
                    .opacity_motion(Curve::tween(2.0, Easing::LINEAR).completion(55))
                    .on_anim_complete(|st: &mut App, token, finished, _| {
                        st.el_log.push((token, finished));
                    }),
            );
        }
        root
    }

    // 1. Instant unmount mid-flight.
    let mut rt = Runtime::new(
        App { mounted: true, opacity: 1.0, el_log: Vec::new(), tx_log: Vec::new() },
        view,
        (200.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.update(|s, tx| {
        s.opacity = 0.0;
        tx.on_anim_complete(55, |st: &mut App, finished, _| st.tx_log.push((55, finished)));
    });
    assert!(rt.frame(0.05));
    rt.update(|s, tx| {
        s.mounted = false;
        tx.instant();
    });
    run_to_rest(&mut rt, 30);
    // Extra idle frames must not duplicate the unmount event.
    assert!(!rt.frame(DT));
    assert!(!rt.frame(DT));

    assert!(rt.state.el_log.is_empty(), "unmounted element must not fire stale El callback");
    assert_eq!(rt.state.tx_log, [(55, false)], "Tx callback hears mid-flight unmount exactly once");
    assert_eq!(rt.motion.completions.pending_callback_count(), 0);
    let events = rt.take_motion_events();
    assert_eq!(events.len(), 1);
    assert!(matches!(events[0], MotionEvent::Completed { token: 55, finished: false, .. }));

    // 2. Exit-transition unmount mid-flight (retires inside Scene::frame's post-tick loop).
    let mut rt2 = Runtime::new(
        App { mounted: true, opacity: 1.0, el_log: Vec::new(), tx_log: Vec::new() },
        view,
        (200.0, 120.0),
        Env::new(true, 1.0),
    );
    rt2.frame(0.0);
    rt2.update(|s, tx| {
        s.opacity = 0.0;
        tx.on_anim_complete(55, |st: &mut App, finished, _| st.tx_log.push((55, finished)));
    });
    assert!(rt2.frame(0.02));
    rt2.update(|s, _| {
        s.mounted = false;
    });
    run_to_rest(&mut rt2, 120);
    assert!(!rt2.frame(DT));
    assert_eq!(rt2.state.tx_log, [(55, false)], "post-tick Scene::frame removal fires completion once");
    assert_eq!(rt2.motion.completions.pending_callback_count(), 0);
    assert_eq!(rt2.take_motion_events().len(), 1, "post-tick removal is not duplicated on the next frame");
}

#[test]
fn completion_callback_state_mutation_wakes_poll_and_commits() {
    #[derive(Default)]
    struct App {
        faded: bool,
        completed_flag: bool,
        poll_saw_completed: bool,
        poll_calls: usize,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        col().size(200.0, 120.0)
            .child(
                el().key("fader")
                    .size(80.0, 40.0)
                    .opacity(if s.faded { 0.0 } else { 1.0 })
                    .opacity_motion(Curve::tween(0.1, Easing::LINEAR).completion(99))
                    .on_anim_complete(|st: &mut App, token, finished, _| {
                        if token == 99 && finished {
                            st.completed_flag = true;
                        }
                    }),
            )
            .children(s.poll_saw_completed.then(|| el().key("after").size(40.0, 20.0)))
    }

    fn poll(s: &mut App, _now: f64, _tx: &mut Tx) -> bool {
        s.poll_calls += 1;
        if s.completed_flag && !s.poll_saw_completed {
            s.poll_saw_completed = true;
            return true;
        }
        false
    }

    let mut rt = Runtime::new(App::default(), view, (200.0, 120.0), Env::new(true, 1.0));
    rt.poll = Some(poll);
    rt.frame(0.0);
    assert!(rt.presented("after").is_none());

    rt.update(|s, _| s.faded = true);
    let commits_before = rt.stats.commits;
    run_to_rest(&mut rt, 120);

    assert!(rt.state.completed_flag, "El::on_anim_complete mutated app state");
    assert!(rt.state.poll_saw_completed, "state mutation in completion callback woke follow-up poll");
    assert!(rt.stats.commits > commits_before + 1, "mutated state triggered a follow-up commit");
    assert!(rt.presented("after").is_some(), "view rebuilt with newly mounted element from completion + poll");
}

#[test]
fn zero_token_animations_incur_zero_events_and_callbacks() {
    #[derive(Default)]
    struct App {
        faded: bool,
        called: usize,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        col().size(200.0, 120.0).child(
            el().key("plain")
                .size(80.0, 40.0)
                .opacity(if s.faded { 0.2 } else { 1.0 })
                .opacity_motion(Curve::tween(0.1, Easing::LINEAR))
                .on_anim_complete(|st: &mut App, _, _, _| st.called += 1),
        )
    }

    let mut rt = Runtime::new(App::default(), view, (200.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|s, tx| {
        s.faded = true;
        tx.on_anim_complete(0, |st: &mut App, _, _| st.called += 1);
    });
    run_to_rest(&mut rt, 60);

    assert_eq!(rt.state.called, 0, "token 0 must never invoke callbacks");
    assert!(rt.motion_events().is_empty(), "token 0 must emit zero MotionEvent::Completed entries");
    assert!(rt.take_motion_events().is_empty());
    assert_eq!(rt.motion.completions.pending_callback_count(), 0);
}

#[test]
fn frame_motion_completion_survives_unrelated_commits_mid_flight() {
    #[derive(Default)]
    struct App {
        wide: bool,
        counter: u32,
        el_log: Vec<(u64, bool)>,
        tx_log: Vec<(u64, bool)>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        col().size(240.0, 120.0)
            .child(
                el().key("card")
                    .size(if s.wide { 160.0 } else { 60.0 }, 40.0)
                    .frame_motion(Curve::tween(0.24, Easing::LINEAR).completion(22))
                    .on_anim_complete(|st: &mut App, token, finished, _| {
                        st.el_log.push((token, finished));
                    }),
            )
            .child(
                el().key("badge")
                    .size(40.0, 20.0)
                    .opacity(if s.counter % 2 == 0 { 1.0 } else { 0.5 }),
            )
    }

    let mut rt = Runtime::new(App::default(), view, (240.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);

    rt.update(|s, tx| {
        s.wide = true;
        tx.on_anim_complete(22, |st: &mut App, finished, _| st.tx_log.push((22, finished)));
    });
    assert!(rt.frame(0.05));
    assert!(rt.frame(0.05));
    assert!(rt.state.el_log.is_empty());
    assert!(rt.state.tx_log.is_empty());

    // Unrelated commits while `"card"` is mid-flight toward the same target frame.
    rt.update(|s, _| s.counter += 1);
    assert!(rt.frame(0.02));
    rt.update(|s, _| s.counter += 1);
    assert!(rt.frame(0.02));
    assert!(rt.state.el_log.is_empty(), "unrelated commits must not cancel frame_motion: {:?}", rt.state.el_log);
    assert!(rt.state.tx_log.is_empty(), "unrelated commits must not cancel Tx callback: {:?}", rt.state.tx_log);
    assert!(rt.motion_events().is_empty());

    run_to_rest(&mut rt, 60);
    assert_eq!(rt.state.el_log, [(22, true)]);
    assert_eq!(rt.state.tx_log, [(22, true)]);
    assert_eq!(rt.motion.completions.pending_callback_count(), 0);
    let events = rt.take_motion_events();
    assert_eq!(events.len(), 1);
    assert!(matches!(events[0], MotionEvent::Completed { token: 22, finished: true, .. }));
}

#[test]
fn matched_motion_completion_fires_once_at_settle_normal_and_reduced_motion() {
    #[derive(Default)]
    struct App {
        right: bool,
        instant_mount: bool,
        split_presence: bool,
        both_presence_tokenized: bool,
        el_log: Vec<(u64, bool)>,
        tx_log: Vec<(u64, bool)>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut hero = el()
            .key(if s.right { "hero-b" } else { "hero-a" })
            .matched("hero")
            .size(40.0, 40.0)
            .fill(if s.right { Color::WHITE } else { Color::BLACK })
            .opacity(if s.right { 0.85 } else { 1.0 })
            .matched_motion(Curve::tween(0.20, Easing::LINEAR).completion(77))
            .on_anim_complete(|st: &mut App, token, finished, _| {
                st.el_log.push((token, finished));
            });
        if s.instant_mount {
            hero = hero.transition(Transition::none());
        } else if s.split_presence || s.both_presence_tokenized {
            let fx_enter = if s.both_presence_tokenized {
                Curve::tween(0.14, Easing::LINEAR).completion(77)
            } else {
                Curve::tween(0.14, Easing::LINEAR).into()
            };
            hero = hero
                .transition(Transition::opacity())
                .transition_motion(Curve::tween(0.14, Easing::LINEAR).completion(77), Curve::tween(0.14, Easing::LINEAR))
                .transition_opacity_motion(fx_enter, Curve::tween(0.14, Easing::LINEAR));
        }
        let mut spacer = el().size(200.0, 40.0);
        if s.instant_mount {
            spacer = spacer.transition(Transition::none());
        }
        let mut root = crate::el::row().size(240.0, 60.0);
        if s.right {
            root = root.child(spacer).child(hero);
        } else {
            root = root.child(hero).child(spacer);
        }
        root
    }

    // 1. Normal mode: morphing fill + opacity + radius emits zero frame-0 completions and settles once.
    let mut rt = Runtime::new(App::default(), view, (240.0, 60.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|s, tx| {
        s.right = true;
        tx.on_anim_complete(77, |st: &mut App, finished, _| st.tx_log.push((77, finished)));
    });
    assert!(rt.frame(0.0));
    assert!(rt.motion_events().is_empty(), "matched flight must emit zero frame-0 completions");
    assert!(rt.frame(0.08));
    assert!(rt.state.el_log.is_empty());
    assert!(rt.state.tx_log.is_empty());
    run_to_rest(&mut rt, 60);
    assert_eq!(rt.state.el_log, [(77, true)]);
    assert_eq!(rt.state.tx_log, [(77, true)]);
    assert_eq!(rt.motion.completions.pending_callback_count(), 0);
    let events = rt.take_motion_events();
    assert_eq!(events.len(), 1);
    assert!(matches!(events[0], MotionEvent::Completed { token: 77, finished: true, .. }));

    // 2. Reduce Motion with default fade-in: attaches to presence fade and fires once at settle.
    let mut rm = Runtime::new(App::default(), view, (240.0, 60.0), Env::new(true, 1.0));
    rm.set_system_reduced_motion(true);
    rm.frame(0.0);
    rm.update(|s, tx| {
        s.right = true;
        tx.on_anim_complete(77, |st: &mut App, finished, _| st.tx_log.push((77, finished)));
    });
    assert!(rm.frame(0.0));
    assert!(rm.motion_events().is_empty(), "Reduce Motion fade must emit zero frame-0 completions");
    assert!(rm.frame(0.08));
    assert!(rm.state.el_log.is_empty());
    assert!(rm.state.tx_log.is_empty());
    run_to_rest(&mut rm, 60);
    assert_eq!(rm.state.el_log, [(77, true)]);
    assert_eq!(rm.state.tx_log, [(77, true)]);
    assert_eq!(rm.motion.completions.pending_callback_count(), 0);
    let rm_events = rm.take_motion_events();
    assert_eq!(rm_events.len(), 1);
    assert!(matches!(rm_events[0], MotionEvent::Completed { token: 77, finished: true, .. }));

    // 3. Reduce Motion with instant mount (`Transition::none()`): emits via zero-delay `prop::TRAVEL`.
    let mut inst = Runtime::new(
        App { instant_mount: true, ..App::default() },
        view,
        (240.0, 60.0),
        Env::new(true, 1.0),
    );
    inst.set_system_reduced_motion(true);
    inst.frame(0.0);
    inst.update(|s, tx| {
        s.right = true;
        tx.on_anim_complete(77, |st: &mut App, finished, _| st.tx_log.push((77, finished)));
    });
    assert!(inst.frame(0.0), "instant Reduce Motion matched fallback queues completion");
    let hero_b = inst.elements().into_iter().find(|e| e.key.as_deref() == Some("hero-b")).expect("hero-b mounted");
    assert!((hero_b.opacity - 0.85).abs() < 1e-4, "Transition::none() must not fade in under Reduce Motion: {}", hero_b.opacity);
    assert!(!inst.frame(0.0), "callbacks deliver and rest immediately");
    assert_eq!(inst.state.el_log, [(77, true)]);
    assert_eq!(inst.state.tx_log, [(77, true)]);
    assert_eq!(inst.motion.completions.pending_callback_count(), 0);
    assert_eq!(inst.take_motion_events().len(), 1);

    // 4. Reduce Motion with split presence tracks where spatial `transition_motion` already owns
    //    token 77 and `transition_opacity_motion` is untokened: fires `(77, true)` strictly once.
    let mut split = Runtime::new(
        App { split_presence: true, ..App::default() },
        view,
        (240.0, 60.0),
        Env::new(true, 1.0),
    );
    split.set_system_reduced_motion(true);
    split.frame(0.0);
    split.update(|s, tx| {
        s.right = true;
        tx.on_anim_complete(77, |st: &mut App, finished, _| st.tx_log.push((77, finished)));
    });
    assert!(split.frame(0.0));
    assert!(split.motion_events().is_empty());
    assert!(split.frame(0.06));
    assert!(split.state.el_log.is_empty());
    run_to_rest(&mut split, 60);
    assert_eq!(split.state.el_log, [(77, true)]);
    assert_eq!(split.state.tx_log, [(77, true)]);
    assert_eq!(split.motion.completions.pending_callback_count(), 0);
    assert_eq!(split.take_motion_events().len(), 1);

    // 5. Reduce Motion when BOTH `transition_motion` and `transition_opacity_motion` already carry
    //    token 77: clears the duplicate off the secondary track so `(77, true)` fires exactly once.
    let mut both = Runtime::new(
        App { both_presence_tokenized: true, ..App::default() },
        view,
        (240.0, 60.0),
        Env::new(true, 1.0),
    );
    both.set_system_reduced_motion(true);
    both.frame(0.0);
    both.update(|s, tx| {
        s.right = true;
        tx.on_anim_complete(77, |st: &mut App, finished, _| st.tx_log.push((77, finished)));
    });
    assert!(both.frame(0.0));
    assert!(both.motion_events().is_empty());
    assert!(both.frame(0.06));
    assert!(both.state.el_log.is_empty());
    run_to_rest(&mut both, 60);
    assert_eq!(both.state.el_log, [(77, true)]);
    assert_eq!(both.state.tx_log, [(77, true)]);
    assert_eq!(both.motion.completions.pending_callback_count(), 0);
    assert_eq!(both.take_motion_events().len(), 1);
}
