//! Tests for iOS VoiceOver Magic Tap (`El::on_magic_tap`, `App::on_magic_tap`,
//! `Runtime::perform_magic_tap`, and `Runtime::perform_magic_tap_node`).

use accesskit::NodeId;

use crate::a11y::tree::{ANNOUNCER, ROOT, TOOLTIP};
use crate::{App, AppSpec, Cx, El, Env, LiveRegion, Runtime, Transition, col, el, text};

fn a11y_id_by_key<S: 'static>(rt: &Runtime<S>, key: &str) -> NodeId {
    rt.accessibility_tree()
        .nodes
        .iter()
        .find(|(_, n)| n.author_id() == Some(key))
        .map(|(id, _)| *id)
        .unwrap_or_else(|| panic!("missing a11y node for key {key:?}"))
}

#[test]
fn magic_tap_bubbles_nearest_ancestor_from_focused_element_and_falls_back_to_app() {
    #[derive(Default)]
    struct State {
        self_accepts: bool,
        inner_accepts: bool,
        outer_accepts: bool,
        app_accepts: bool,
        log: Vec<&'static str>,
    }

    fn view(_: &State, _: &mut Cx<State>) -> El {
        col()
            .key("outer")
            .size(300.0, 200.0)
            .on_magic_tap(|s: &mut State, _| {
                s.log.push("outer");
                s.outer_accepts
            })
            .child(
                col()
                    .key("inner")
                    .size(200.0, 120.0)
                    .on_magic_tap(|s: &mut State, _| {
                        s.log.push("inner");
                        s.inner_accepts
                    })
                    .child(
                        el().key("leaf")
                            .role("button")
                            .label("Play")
                            .size(80.0, 32.0)
                            .focusable(true)
                            .on_magic_tap(|s: &mut State, _| {
                                s.log.push("leaf");
                                s.self_accepts
                            }),
                    ),
            )
            .child(
                el().key("outside")
                    .role("button")
                    .label("Outside")
                    .size(80.0, 32.0)
                    .focusable(true),
            )
    }

    let spec = AppSpec::new("Player", (300.0, 200.0), State::default, view);
    let mut rt = App::new(spec)
        .on_magic_tap(|s, _| {
            s.log.push("app");
            s.app_accepts
        })
        .headless_runtime((300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Focus "leaf" and let leaf itself consume Magic Tap.
    rt.update(|s, tx| {
        s.self_accepts = true;
        tx.focus("leaf", true);
    });
    rt.frame(0.0);
    assert!(rt.perform_magic_tap());
    assert_eq!(rt.state.log, ["leaf"]);

    // Leaf declines -> bubbles to nearest ancestor ("inner"), stopping before "outer" and app.
    rt.state.log.clear();
    rt.state.self_accepts = false;
    rt.state.inner_accepts = true;
    assert!(rt.perform_magic_tap());
    assert_eq!(rt.state.log, ["leaf", "inner"]);

    // Leaf and inner decline -> bubbles to "outer", stopping before app.
    rt.state.log.clear();
    rt.state.inner_accepts = false;
    rt.state.outer_accepts = true;
    assert!(rt.perform_magic_tap());
    assert_eq!(rt.state.log, ["leaf", "inner", "outer"]);

    // All focused ancestors decline -> falls back to App::on_magic_tap.
    rt.state.log.clear();
    rt.state.outer_accepts = false;
    rt.state.app_accepts = true;
    assert!(rt.perform_magic_tap());
    assert_eq!(rt.state.log, ["leaf", "inner", "outer", "app"]);

    // All ancestors and App::on_magic_tap decline -> returns false (UIKit NO).
    rt.state.log.clear();
    rt.state.app_accepts = false;
    assert!(!rt.perform_magic_tap());
    assert_eq!(rt.state.log, ["leaf", "inner", "outer", "app"]);

    // Focus on sibling outside "inner" skips "inner" and checks "outer" then app.
    rt.state.log.clear();
    rt.update(|s, tx| {
        s.outer_accepts = false;
        s.app_accepts = true;
        tx.focus("outside", true);
    });
    rt.frame(0.0);
    assert!(rt.perform_magic_tap());
    assert_eq!(rt.state.log, ["outer", "app"]);
}

#[test]
fn magic_tap_without_focus_or_handlers_falls_back_to_app_or_returns_false() {
    #[derive(Default)]
    struct State {
        toggles: usize,
    }

    fn view(_: &State, _: &mut Cx<State>) -> El {
        col().key("root").size(200.0, 120.0).child(
            el().key("card")
                .size(160.0, 80.0)
                .on_magic_tap(|s: &mut State, _| {
                    s.toggles += 10;
                    true
                })
                .child(text("Idle")),
        )
    }

    // No App::on_magic_tap and no focus -> returns false and leaves state untouched.
    let mut no_app = Runtime::new(State::default(), view, (200.0, 120.0), Env::new(true, 1.0));
    no_app.frame(0.0);
    assert!(!no_app.perform_magic_tap());
    assert_eq!(no_app.state.toggles, 0);

    // With App::on_magic_tap and no focused element -> app fallback handles it.
    let spec = AppSpec::new("Player", (200.0, 120.0), State::default, view);
    let mut with_app = App::new(spec)
        .on_magic_tap(|s, _| {
            s.toggles += 1;
            true
        })
        .headless_runtime((200.0, 120.0), Env::new(true, 1.0));
    with_app.frame(0.0);
    assert!(with_app.perform_magic_tap());
    assert_eq!(with_app.state.toggles, 1);
}

#[test]
fn magic_tap_node_targets_non_focusable_voiceover_element_and_handles_special_or_stale_ids() {
    #[derive(Default)]
    struct State {
        hits: Vec<&'static str>,
        mounted: bool,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut root = col().key("root").size(240.0, 160.0);
        if s.mounted {
            root = root.child(
                col()
                    .key("player")
                    .size(200.0, 80.0)
                    .transition(Transition::opacity())
                    .on_magic_tap(|st: &mut State, _| {
                        st.hits.push("player");
                        true
                    })
                    .child(el().key("track-title").label("Song A").size(160.0, 24.0).child(text("Song A"))),
            );
        }
        root
    }

    let spec = AppSpec::new("Player", (240.0, 160.0), || State { hits: Vec::new(), mounted: true }, view);
    let mut rt = App::new(spec)
        .on_magic_tap(|s, _| {
            s.hits.push("app");
            true
        })
        .headless_runtime((240.0, 160.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // VoiceOver focuses a non-focusable static label ("track-title"): no Rune keyboard focus,
    // yet perform_magic_tap_node resolves it and bubbles to its enclosing "player" container.
    assert!(!rt.has_focus());
    let title_id = a11y_id_by_key(&rt, "track-title");
    assert!(rt.perform_magic_tap_node(title_id));
    assert_eq!(rt.state.hits, ["player"]);

    // Special AccessKit ids (ROOT / TOOLTIP / ANNOUNCER) skip element lookup and fall back to app.
    rt.state.hits.clear();
    assert!(rt.perform_magic_tap_node(ROOT));
    assert!(rt.perform_magic_tap_node(TOOLTIP));
    assert!(rt.perform_magic_tap_node(ANNOUNCER));
    assert_eq!(rt.state.hits, ["app", "app", "app"]);

    // Unmounting "player" into an exiting opacity fade rejects its stale NodeId for element
    // dispatch and falls back cleanly to App::on_magic_tap.
    rt.state.hits.clear();
    rt.update(|s, _| s.mounted = false);
    rt.frame(0.016);
    assert!(rt.perform_magic_tap_node(title_id));
    assert_eq!(rt.state.hits, ["app"]);
}

#[test]
fn magic_tap_respects_disabled_inert_and_modal_boundaries() {
    #[derive(Default)]
    struct State {
        show_modal: bool,
        modal_handles: bool,
        log: Vec<&'static str>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut root = col()
            .key("bg-player")
            .size(300.0, 200.0)
            .on_magic_tap(|st: &mut State, _| {
                st.log.push("bg-player");
                true
            })
            .child(
                el().key("disabled-btn")
                    .role("button")
                    .label("Prev")
                    .size(80.0, 32.0)
                    .disabled(true)
                    .on_magic_tap(|st: &mut State, _| {
                        st.log.push("disabled-btn");
                        true
                    }),
            )
            .child(
                col()
                    .key("inert-box")
                    .size(100.0, 40.0)
                    .inert()
                    .on_magic_tap(|st: &mut State, _| {
                        st.log.push("inert-box");
                        true
                    })
                    .child(el().key("inert-child").label("Inert").size(60.0, 20.0)),
            );

        if s.show_modal {
            root = root.child(
                col()
                    .key("dialog")
                    .role("dialog")
                    .label("Sheet")
                    .size(200.0, 120.0)
                    .modal(false, |st: &mut State| st.show_modal = false)
                    .on_magic_tap(|st: &mut State, _| {
                        st.log.push("dialog");
                        st.modal_handles
                    })
                    .child(
                        el().key("modal-btn")
                            .role("button")
                            .label("OK")
                            .size(60.0, 28.0)
                            .focusable(true),
                    ),
            );
        }
        root
    }

    let spec = AppSpec::new("Player", (300.0, 200.0), State::default, view);
    let mut rt = App::new(spec)
        .on_magic_tap(|s, _| {
            s.log.push("app");
            false
        })
        .headless_runtime((300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Disabled button skips its own handler, then bubbles to its enabled "bg-player" ancestor.
    let disabled_id = a11y_id_by_key(&rt, "disabled-btn");
    assert!(rt.perform_magic_tap_node(disabled_id));
    assert_eq!(rt.state.log, ["bg-player"]);

    // Inert node is blocked from element dispatch (falls through to app, which declines -> false).
    rt.state.log.clear();
    let inert_idx = rt
        .core()
        .tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some("inert-child"))
        .expect("inert-child node");
    let inert_ak_id = crate::a11y::tree::element_id(rt.core().tree.nodes[inert_idx].id);
    assert!(!rt.perform_magic_tap_node(inert_ak_id));
    assert_eq!(rt.state.log, ["app"]);

    // Open modal: focus inside modal reaches modal's own handler when it accepts.
    rt.state.log.clear();
    rt.update(|s, tx| {
        s.show_modal = true;
        s.modal_handles = true;
        tx.focus("modal-btn", true);
    });
    rt.frame(0.0);
    assert!(rt.perform_magic_tap());
    assert_eq!(rt.state.log, ["dialog"]);

    // When modal declines, walk stops at modal boundary (occluded "bg-player" does NOT run) and
    // falls back to App::on_magic_tap (which declines -> false).
    rt.state.log.clear();
    rt.state.modal_handles = false;
    assert!(!rt.perform_magic_tap());
    assert_eq!(rt.state.log, ["dialog", "app"]);
}

#[test]
fn magic_tap_commits_tx_effects_respects_live_only_and_guards_reentrancy_and_panics() {
    #[derive(Default)]
    struct State {
        playing: bool,
        live_only_mode: bool,
        should_panic: bool,
        calls: usize,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        col()
            .key("root")
            .size(200.0, 120.0)
            .on_magic_tap(|st: &mut State, tx| {
                st.calls += 1;
                if st.should_panic {
                    panic!("magic tap boom");
                }
                st.playing = !st.playing;
                if st.live_only_mode {
                    tx.live_only();
                } else {
                    tx.announce(
                        if st.playing { "Playing" } else { "Paused" },
                        LiveRegion::Polite,
                    );
                }
                true
            })
            .child(
                el().key("btn")
                    .role("button")
                    .label(if s.playing { "Pause" } else { "Play" })
                    .size(80.0, 32.0)
                    .focusable(true),
            )
    }

    let spec = AppSpec::new("Player", (200.0, 120.0), State::default, view);
    let mut rt = App::new(spec)
        .recover_panics(true)
        .headless_runtime((200.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("btn", true));
    rt.frame(0.0);

    // Re-entrancy guard blocks nested dispatch cleanly without invoking any handler.
    rt.core_mut().kbd.in_magic_tap = true;
    assert!(!rt.perform_magic_tap());
    assert_eq!(rt.state.calls, 0);
    rt.core_mut().kbd.in_magic_tap = false;

    // Normal Magic Tap updates state, marks dirty, and commits on next frame.
    assert!(rt.perform_magic_tap());
    assert!(!rt.core().kbd.in_magic_tap);
    assert!(rt.state.playing);
    assert!(rt.core().needs_commit());
    rt.frame(0.016);
    assert!(!rt.core().needs_commit());

    // live_only Magic Tap still returns true without forcing a view commit.
    rt.state.live_only_mode = true;
    assert!(rt.perform_magic_tap());
    assert!(!rt.state.playing);
    assert!(!rt.core().needs_commit());

    // Caught panic resets in_magic_tap cleanly and enters panic recovery without unwinding.
    rt.state.live_only_mode = false;
    rt.state.should_panic = true;
    assert!(!rt.perform_magic_tap());
    assert!(!rt.core().kbd.in_magic_tap);
    assert!(rt.core().is_panicked());
    // Subsequent Magic Tap while panicked is a clean no-op returning false.
    let calls_before = rt.state.calls;
    assert!(!rt.perform_magic_tap());
    assert_eq!(rt.state.calls, calls_before);
}

#[test]
fn magic_tap_is_noop_during_normal_non_ios_turns_and_stays_cold_when_unused() {
    // Elements without on_magic_tap do not allocate HandlersRare.
    let hot = el().on_press(|_: &mut ()| {});
    assert!(hot.handlers.get().expect("on_press allocates Handlers").rare.is_empty());

    // Adding on_magic_tap allocates HandlersRare cleanly without disturbing normal frames/keys.
    #[derive(Default)]
    struct S {
        clicks: usize,
        magic_taps: usize,
    }
    fn view(_: &S, _: &mut Cx<S>) -> El {
        col()
            .key("root")
            .size(200.0, 100.0)
            .on_magic_tap(|s: &mut S, _| {
                s.magic_taps += 1;
                true
            })
            .child(
                el().key("btn")
                    .role("button")
                    .label("Go")
                    .size(80.0, 32.0)
                    .focusable(true)
                    .on_press(|s: &mut S| s.clicks += 1),
            )
    }

    let spec = AppSpec::new("Desktop", (200.0, 100.0), S::default, view);
    let mut rt = App::new(spec)
        .on_magic_tap(|s, _| {
            s.magic_taps += 10;
            true
        })
        .headless_runtime((200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.pointer_down(40.0, 16.0);
    rt.pointer_up(40.0, 16.0);
    rt.frame(0.016);
    assert_eq!(rt.state.clicks, 1);
    assert_eq!(rt.state.magic_taps, 0);
}
