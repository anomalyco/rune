//! Tests for post-callback focus re-validation and in-pass `live_only` focus redirects in
//! `settle_reads_and_focus` / `sync_requested_focus` (`#7293`).

use std::cell::Cell;

use super::*;
use crate::{Cx, El, Env, Spring, col, el};

fn focused_key<S: 'static>(rt: &Runtime<S>) -> Option<String> {
    rt.core()
        .focused_index()
        .and_then(|i| rt.core().tree.node(i).key.as_deref().map(str::to_owned))
}

fn btn(key: &'static str) -> El {
    el().key(key)
        .role("button")
        .label(key)
        .size(96.0, 28.0)
        .focusable(true)
}

#[test]
fn on_focus_change_disabling_or_unmounting_target_revalidates_in_same_commit() {
    #[derive(Default)]
    struct S {
        disable_a: bool,
        unmount_a: bool,
        action_on_focus: u8, // 1 = disable, 2 = unmount
        no_rescue: bool,
        events: Vec<(&'static str, bool)>,
    }

    fn view(s: &S, cx: &mut Cx<S>) -> El {
        if s.no_rescue {
            cx.no_focus_rescue();
        }
        col().key("root").size(240.0, 160.0)
            .children((!s.unmount_a).then(|| {
                btn("a")
                    .disabled(s.disable_a)
                    .on_focus_change(|s: &mut S, focused, _| {
                        s.events.push(("a", focused));
                        if focused {
                            match s.action_on_focus {
                                1 => s.disable_a = true,
                                2 => s.unmount_a = true,
                                _ => {}
                            }
                        }
                    })
            }))
            .child(btn("b").on_focus_change(|s: &mut S, focused, _| {
                s.events.push(("b", focused));
            }))
    }

    // 1. Disabling newly focused target inside on_focus_change drops focus in the same commit
    //    under no_focus_rescue (and rescues to sibling "b" when rescue is enabled).
    for no_rescue in [true, false] {
        let mut rt = Runtime::new(
            S { action_on_focus: 1, no_rescue, ..S::default() },
            view,
            (240.0, 160.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.update(|_, tx| tx.focus("a", true));
        rt.frame(0.0);
        assert_ne!(
            focused_key(&rt).as_deref(),
            Some("a"),
            "no_rescue={no_rescue}: disabled target must not remain focused after commit"
        );
        if no_rescue {
            assert_eq!(focused_key(&rt), None);
            assert!(rt.core().kbd.focus.path().is_none(), "disabled target must clear raw focus path");
        } else {
            assert_eq!(focused_key(&rt).as_deref(), Some("b"));
        }
    }

    // 2. Unmounting newly focused target inside on_focus_change re-validates in the same commit.
    let mut rt = Runtime::new(
        S { action_on_focus: 2, no_rescue: true, ..S::default() },
        view,
        (240.0, 160.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("a", true));
    rt.frame(0.0);
    assert_eq!(focused_key(&rt), None, "unmounted target must not retain stale focus");
    assert!(rt.core().kbd.focus.path().is_none(), "unmounted target must clear raw focus path");
}

#[test]
fn revalidation_preserves_focus_returned_and_pending_focus_step() {
    // 1. Re-validating after a non-live_only on_focus_change keeps `focus_returned` intact so a
    //    modal opening in the same commit restores to `focus_before_commit` ("origin") rather than
    //    the returned-to trigger ("trigger").
    #[derive(Default)]
    struct ReturnState {
        modal_open: bool,
        noted: usize,
        redirect_target: Option<&'static str>,
    }
    fn return_view(s: &ReturnState, _: &mut Cx<ReturnState>) -> El {
        col().key("root").size(240.0, 200.0)
            .child(btn("origin"))
            .child(btn("other"))
            .child(
                btn("trigger").on_focus_change(|s: &mut ReturnState, focused, tx| {
                    if focused {
                        s.noted += 1;
                        if let Some(target) = s.redirect_target {
                            tx.focus(target, true);
                        }
                    }
                }),
            )
            .children(s.modal_open.then(|| {
                col().key("dialog")
                    .role("dialog")
                    .size(180.0, 100.0)
                    .modal_trap()
                    .child(btn("inside"))
            }))
    }

    let mut rt = Runtime::new(ReturnState::default(), return_view, (240.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("origin", true));
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("origin"));

    // 1a. Return focus to "trigger" (whose non-live_only on_focus_change triggers re-validation)
    //     in the same commit that opens "dialog". Preserving `focus_returned` makes the dialog
    //     record "origin" as its restore target.
    rt.update(|s, tx| {
        s.modal_open = true;
        tx.return_focus("trigger", true);
    });
    rt.frame(0.0);
    assert_eq!(rt.state.noted, 1);
    assert_eq!(focused_key(&rt).as_deref(), Some("inside"));

    rt.update(|s, _| s.modal_open = false);
    rt.frame(0.0);
    assert_eq!(
        focused_key(&rt).as_deref(),
        Some("origin"),
        "re-validation must preserve focus_returned for modal restore target"
    );

    // 1b. When re-validation receives an explicit redirect to "other", `focus_returned` clears
    //     so the newly opened dialog records "other" (not "origin") as its restore target.
    rt.update(|s, tx| {
        s.redirect_target = Some("other");
        s.modal_open = true;
        tx.return_focus("trigger", true);
    });
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("inside"));

    rt.update(|s, _| {
        s.redirect_target = None;
        s.modal_open = false;
    });
    rt.frame(0.0);
    assert_eq!(
        focused_key(&rt).as_deref(),
        Some("other"),
        "re-validation redirect must clear focus_returned"
    );

    // 1c. Even an UNRESOLVED explicit request (`tx.focus("missing", true)`) during re-validation
    //     must clear `focus_returned` rather than falling through as if no request arrived.
    rt.update(|_, tx| tx.focus("origin", true));
    rt.frame(0.0);
    rt.update(|s, tx| {
        s.redirect_target = Some("missing");
        s.modal_open = true;
        tx.return_focus("trigger", true);
    });
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("inside"));

    rt.update(|s, _| {
        s.redirect_target = None;
        s.modal_open = false;
    });
    rt.frame(0.0);
    assert_eq!(
        focused_key(&rt).as_deref(),
        Some("trigger"),
        "unresolved explicit tx.focus during re-validation must still clear focus_returned"
    );

    // 2. Re-validating after a non-live_only on_focus_change(false) must preserve
    //    `pending_focus_step` (`Tx::focus_next_in`) so `sync_focus_step` advances inside the scope.
    #[derive(Default)]
    struct StepState {
        hide_a: bool,
        blur_notes: usize,
    }
    fn step_view(s: &StepState, _: &mut Cx<StepState>) -> El {
        col().key("root").size(240.0, 200.0)
            .child(btn("outside"))
            .child(
                col().key("panel").size(200.0, 140.0)
                    .children((!s.hide_a).then(|| {
                        btn("a").on_focus_change(|s: &mut StepState, focused, _| {
                            if !focused {
                                s.blur_notes += 1;
                            }
                        })
                    }))
                    .child(btn("b"))
                    .child(btn("c")),
            )
    }

    let mut srt = Runtime::new(StepState::default(), step_view, (240.0, 200.0), Env::new(true, 1.0));
    srt.frame(0.0);
    srt.update(|_, tx| tx.focus("a", true));
    srt.frame(0.0);
    assert_eq!(focused_key(&srt).as_deref(), Some("a"));

    // Unmount "a" (so its non-live_only on_focus_change(false) forces re-validation) while asking
    // `tx.focus_next_in("panel", true)`. `pending_focus_step` must survive re-validation and land
    // on "b" instead of being overwritten with `None`.
    srt.update(|s, tx| {
        s.hide_a = true;
        tx.focus_next_in("panel", true);
    });
    srt.frame(0.0);
    assert_eq!(srt.state.blur_notes, 1);
    assert_eq!(
        focused_key(&srt).as_deref(),
        Some("b"),
        "pending_focus_step must survive post-callback re-validation"
    );
}

#[test]
fn live_only_focus_redirect_and_blur_settle_in_pass_without_remeasure_or_instant_snap() {
    #[derive(Default)]
    struct RedirectState {
        shifted: bool,
        blur_instead: bool,
        builds: Cell<usize>,
        a_focused: usize,
        c_focused: usize,
    }

    fn view(s: &RedirectState, _: &mut Cx<RedirectState>) -> El {
        s.builds.set(s.builds.get() + 1);
        col().key("root").size(240.0, 220.0)
            .child(
                el().key("spring_box")
                    .mt(if s.shifted { 80.0 } else { 0.0 })
                    .size(40.0, 20.0)
                    .motion(Spring::new(0.4, 0.0)),
            )
            .child(btn("a").on_focus_change(|s: &mut RedirectState, focused, tx| {
                tx.live_only();
                if focused {
                    s.a_focused += 1;
                    if s.blur_instead {
                        tx.blur();
                    } else {
                        tx.focus("c", true);
                    }
                }
            }))
            .child(btn("c").on_focus_change(|s: &mut RedirectState, focused, tx| {
                tx.live_only();
                if focused {
                    s.c_focused += 1;
                }
            }))
    }

    for blur_instead in [false, true] {
        let mut rt = Runtime::new(
            RedirectState { blur_instead, ..RedirectState::default() },
            view,
            (240.0, 220.0),
            Env::new(true, 1.0),
        );
        rt.check_live_only(false);
        rt.frame(0.0);

        let y0 = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("spring_box")).unwrap().rect[1];
        let builds0 = rt.state.builds.get();
        let commits0 = rt.stats.commits;

        rt.update(|s, tx| {
            s.shifted = true;
            tx.animated();
            tx.focus("a", true);
        });
        let animating = rt.frame(1.0 / 60.0);
        let y1 = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("spring_box")).unwrap().rect[1];

        let expected = if blur_instead { None } else { Some("c") };
        assert_eq!(focused_key(&rt).as_deref(), expected, "blur_instead={blur_instead}");
        assert_eq!(rt.state.a_focused, 1);
        assert_eq!(rt.state.c_focused, usize::from(!blur_instead));
        assert_eq!(
            rt.state.builds.get(),
            builds0 + 1,
            "blur_instead={blur_instead}: live_only focus redirect/blur must do 0 extra view re-measures"
        );
        assert_eq!(
            rt.stats.commits,
            commits0 + 1,
            "blur_instead={blur_instead}: must settle in a single commit without focus_follow_up"
        );
        assert!(
            animating && y1 < y0 + 79.0,
            "blur_instead={blur_instead}: must not snap concurrent spring via Commit::Instant (y0={y0}, y1={y1})"
        );
    }
}
#[test]
fn focus_next_in_ignores_exiting_tail_node_for_lost_from() {
    #[derive(Default)]
    struct State {
        remove_first: bool,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        col()
            .key("root")
            .size(240.0, 160.0)
            .child(
                col()
                    .key("scope")
                    .size(220.0, 140.0)
                    .children((!s.remove_first).then(|| {
                        btn("first").transition(rune_motion::Transition::opacity())
                    }))
                    .child(btn("second"))
                    .child(btn("third")),
            )
    }

    let mut rt = Runtime::new(State::default(), view, (240.0, 160.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("first", true));
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("first"));

    // Unmount "first" with an active exit transition while stepping forward inside "scope".
    // The exiting node stays marked exiting in `TreeState`, so `lost_from` must ignore it
    // instead of placing `tab_sort_key` past "second" and "third".
    rt.update(|s, tx| {
        s.remove_first = true;
        tx.animated();
        tx.focus_next_in("scope", true);
    });
    rt.frame(1.0 / 60.0);
    assert!(
        rt.core()
            .tree
            .find_slot(|n| n.key.as_deref() == Some("first")).is_some(),
        "unmounted button must remain in the exiting tail during its exit transition"
    );
    assert_eq!(
        focused_key(&rt).as_deref(),
        Some("second"),
        "focus_next_in must land on the first live stop instead of failing past exiting tail nodes"
    );
}

#[test]
fn sync_requested_focus_reuses_topo_and_drains_swap_scratch_on_rest() {
    use crate::native_view::focus::{KeyboardOwner, ResponderCommand};
    use crate::{Link, NativeView, TextEdit, TextStyle, text, text_input};

    struct State {
        rows: usize,
        show_controls: bool,
        show_nv: bool,
        inp_a: TextEdit,
        inp_b: TextEdit,
        nv: NativeView,
        links: Vec<Option<String>>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let style = TextStyle::new(14.0, 400.0).lh(20.0);
        let mut root = col().key("root").w_full().h_full();
        for i in 0..s.rows {
            root = root.child(el().key(format!("r-{i}")).size(10.0, 1.0));
        }
        if s.show_controls {
            root = root
                .child(text_input(&s.inp_a, style).key("inp-a").size(140.0, 24.0).on_edit(|s: &mut State| &mut s.inp_a))
                .child(text_input(&s.inp_b, style).key("inp-b").size(140.0, 24.0).on_edit(|s: &mut State| &mut s.inp_b))
                .child(
                    text("Choose one or two.")
                        .key("para")
                        .selectable(true)
                        .font(style)
                        .w(240.0)
                        .link(Link::new(7..10, "l1"))
                        .link(Link::new(14..17, "l2"))
                        .on_link_focus(|s: &mut State, id, _, _| s.links.push(id.map(str::to_owned))),
                );
        }
        if s.show_nv {
            root = root.child(el().key("nv").size(80.0, 24.0).native_view(&s.nv));
        }
        root
    }

    let nv = NativeView::new();
    nv.set_test_occupied(true);
    let mut rt = Runtime::new(
        State {
            rows: 100,
            show_controls: false,
            show_nv: false,
            inp_a: TextEdit::new("a"),
            inp_b: TextEdit::new("b"),
            nv: nv.clone(),
            links: Vec::new(),
        },
        view,
        (300.0, 400.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(rt.core().kbd.swap_topo.is_empty());
    assert_eq!(rt.core().kbd.swap_topo.capacity(), 0);

    // Tier (a): unfocused width resize with no inputs skips the swap and topo rebuild.
    let commits_before = rt.core().commit.commits;
    let (_, resize_rebuilds) = count_focus_swap_topo_rebuilds(|| {
        rt.set_viewport((420.0, 400.0), 1.0);
        rt.frame(1.0 / 60.0);
    });
    assert!(rt.core().commit.commits > commits_before);
    assert_eq!(resize_rebuilds, 0, "unfocused width resize must skip swap topo rebuild");
    assert!(rt.core().kbd.swap_topo.is_empty());
    assert_eq!(rt.core().kbd.swap_topo.capacity(), 0);
    assert!(rt.core().tree.topo_is_synced());

    // Tier (c): changing topology while mounting/focusing controls no longer swaps or rebuilds topo.
    let (_, mount_rebuilds) = count_focus_swap_topo_rebuilds(|| {
        rt.update(|s, tx| {
            s.rows = 120;
            s.show_controls = true;
            s.show_nv = true;
            tx.focus("inp-a", true);
        });
        rt.frame(2.0 / 60.0);
    });
    assert_eq!(mount_rebuilds, 0);
    assert_eq!(focused_key(&rt).as_deref(), Some("inp-a"));
    assert!(rt.state.inp_a.focused && !rt.state.inp_b.focused);
    assert!(rt.core().kbd.swap_topo.is_empty());
    assert_eq!(rt.core().kbd.swap_topo.capacity(), 0);
    assert!(rt.core().tree.topo_is_synced());

    // Tier (b): focused width resize keeps identity topology without rebuilding SlotTopo.
    let commits_focused = rt.core().commit.commits;
    let (_, focused_resize_rebuilds) = count_focus_swap_topo_rebuilds(|| {
        rt.set_viewport((360.0, 400.0), 1.0);
        rt.frame(3.0 / 60.0);
    });
    assert!(rt.core().commit.commits > commits_focused);
    assert_eq!(focused_resize_rebuilds, 0, "focused identity-topology resize must skip topo rebuild");
    assert_eq!(focused_key(&rt).as_deref(), Some("inp-a"));
    assert!(rt.core().kbd.swap_topo.is_empty());
    assert!(rt.core().tree.topo_is_synced());

    // Tier (c) follow-up: smaller topology change + input-to-input focus keeps swap scratch empty.
    rt.update(|s, tx| {
        s.rows = 90;
        tx.focus("inp-b", true);
    });
    rt.frame(4.0 / 60.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("inp-b"));
    assert!(!rt.state.inp_a.focused && rt.state.inp_b.focused);
    assert!(rt.core().kbd.swap_topo.is_empty());
    assert_eq!(rt.core().kbd.swap_topo.capacity(), 0);

    // Link focus and blur continue to report enter/leave callbacks accurately.
    rt.state.links.clear();
    rt.update(|_, tx| tx.focus("l2", true));
    rt.frame(5.0 / 60.0);
    assert_eq!(rt.state.links, vec![Some("l2".to_owned())]);
    rt.update(|_, tx| tx.blur());
    rt.frame(6.0 / 60.0);
    assert_eq!(rt.state.links, vec![Some("l2".to_owned()), None]);

    // Native view focus enters on Tx::focus and reclaims on blur/unmount.
    rt.update(|_, tx| tx.focus("nv", true));
    rt.frame(7.0 / 60.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("nv"));
    assert!(matches!(
        rt.core_mut().take_native_view_focus_command(),
        Some(ResponderCommand::Enter { view, .. }) if view == nv.id()
    ));
    rt.update(|s, tx| {
        s.show_controls = false;
        s.show_nv = false;
        tx.blur();
    });
    rt.frame(8.0 / 60.0);
    assert_eq!(focused_key(&rt), None);
    assert_eq!(rt.core().kbd.native_view_focus.owner(), KeyboardOwner::Rune);
    assert!(matches!(
        rt.core_mut().take_native_view_focus_command(),
        Some(ResponderCommand::Reclaim { view: Some(view) }) if view == nv.id()
    ));

    // Soft trim and full rest keep unused swap scratch empty and zero-capacity.
    rt.core_mut().trim_unused();
    assert!(rt.core().kbd.swap_topo.is_empty());
    assert_eq!(rt.core().kbd.swap_topo.capacity(), 0);
    rt.rest();
    assert!(rt.core().kbd.swap_topo.is_empty());
    assert_eq!(rt.core().kbd.swap_topo.capacity(), 0);
}

#[test]
fn focus_return_prefers_inner_container_with_recycled_lower_slot() {
    #[derive(Default)]
    struct S {
        rows: usize,
        outer: bool,
        inner: bool,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut root = col()
            .size(600.0, 400.0)
            .child(btn("outer-trigger"))
            .child(btn("inner-trigger"))
            .child(
                col()
                    .key("list")
                    .children((0..s.rows).map(|i| el().key(format!("row-{i}")).size(40.0, 12.0))),
            );
        if s.outer {
            let mut outer = col()
                .key("outer-pop")
                .size(200.0, 200.0)
                .focus_return("outer-trigger");
            if s.inner {
                outer = outer.child(
                    col()
                        .key("inner-pop")
                        .size(120.0, 120.0)
                        .focus_return("inner-trigger")
                        .child(btn("inner-btn")),
                );
            }
            root = root.child(outer);
        }
        root
    }

    let settle = |rt: &mut Runtime<S>| {
        for _ in 0..40 {
            rt.frame(0.016);
        }
    };
    let slot_of = |rt: &Runtime<S>, key: &str| {
        rt.core()
            .tree
            .find_slot(|n| n.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("missing element {key:?}"))
    };

    let mut rt = Runtime::new(
        S { rows: 20, ..S::default() },
        view,
        (600.0, 400.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);
    rt.update(|s, _| s.outer = true);
    settle(&mut rt);
    rt.update(|s, _| s.rows = 2);
    settle(&mut rt);
    rt.update(|s, tx| {
        s.inner = true;
        tx.focus("inner-btn", true);
    });
    settle(&mut rt);

    let outer_slot = slot_of(&rt, "outer-pop");
    let inner_slot = slot_of(&rt, "inner-pop");
    assert!(inner_slot < outer_slot, "expected inner-pop ({inner_slot}) < outer-pop ({outer_slot})");
    assert_eq!(focused_key(&rt).as_deref(), Some("inner-btn"));

    rt.update(|s, _| {
        s.outer = false;
        s.inner = false;
    });
    settle(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("inner-trigger"));
}

#[test]
fn key_layer_and_default_button_prefer_later_sibling_with_recycled_lower_slot() {
    #[derive(Default)]
    struct S {
        rows: usize,
        first: bool,
        second: bool,
        layers: bool,
        log: Vec<&'static str>,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut root = col().size(600.0, 400.0).child(
            col()
                .key("list")
                .children((0..s.rows).map(|i| el().key(format!("row-{i}")).size(40.0, 12.0))),
        );
        if s.first {
            root = if s.layers {
                root.child(el().key("first").size(80.0, 28.0).key_layer(|_: &mut S, _, _| false))
            } else {
                root.child(btn("first").default_button().on_press(|st: &mut S| st.log.push("first")))
            };
        }
        if s.second {
            root = if s.layers {
                root.child(el().key("second").size(80.0, 28.0).key_layer(|_: &mut S, _, _| false))
            } else {
                root.child(btn("second").default_button().on_press(|st: &mut S| st.log.push("second")))
            };
        }
        root
    }

    let settle = |rt: &mut Runtime<S>| {
        for _ in 0..40 {
            rt.frame(0.016);
        }
    };
    let slot_of = |rt: &Runtime<S>, key: &str| {
        rt.core()
            .tree
            .find_slot(|n| n.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("missing element {key:?}"))
    };

    for layers in [true, false] {
        let mut rt = Runtime::new(
            S { rows: 20, layers, ..S::default() },
            view,
            (600.0, 400.0),
            Env::new(true, 1.0),
        );
        settle(&mut rt);
        rt.update(|s, _| s.first = true);
        settle(&mut rt);
        rt.update(|s, _| s.rows = 2);
        settle(&mut rt);
        rt.update(|s, _| s.second = true);
        settle(&mut rt);

        let first = slot_of(&rt, "first");
        let second = slot_of(&rt, "second");
        assert!(second < first, "layers={layers}: expected second ({second}) < first ({first})");
        if layers {
            assert_eq!(rt.core().active_key_layer(), Some(second));
        } else {
            rt.key(crate::KeyEvent { key: crate::Key::Enter, mods: crate::Mods::default() });
            settle(&mut rt);
            assert_eq!(rt.state.log, ["second"]);
        }
    }
}

#[test]
fn exempt_scoped_modal_walks_parent_slot_above_live_len() {
    #[derive(Default)]
    struct S {
        rows: usize,
        open: bool,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut root = col().size(600.0, 400.0).child(
            col()
                .key("list")
                .children((0..s.rows).map(|i| el().key(format!("row-{i}")).size(40.0, 12.0))),
        );
        if s.open {
            root = root.child(
                col()
                    .key("host")
                    .size(300.0, 200.0)
                    .child(
                        el().key("scoped-m")
                            .size(100.0, 100.0)
                            .role("dialog")
                            .label("Scoped")
                            .modal_trap()
                            .modal_scope("host"),
                    )
                    .child(btn("exempt-btn").modal_exempt(true)),
            );
        }
        root
    }

    let settle = |rt: &mut Runtime<S>| {
        for _ in 0..40 {
            rt.frame(0.016);
        }
    };
    let slot_of = |rt: &Runtime<S>, key: &str| {
        rt.core()
            .tree
            .find_slot(|n| n.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("missing element {key:?}"))
    };

    let mut rt = Runtime::new(
        S { rows: 20, open: false },
        view,
        (600.0, 400.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);
    rt.update(|s, _| s.open = true);
    settle(&mut rt);
    rt.update(|s, tx| {
        s.rows = 2;
        tx.focus("exempt-btn", true);
    });
    settle(&mut rt);

    let host = slot_of(&rt, "host");
    let live_len = rt.core().tree.live_len();
    assert!(host >= live_len, "expected sparse host slot ({host}) >= live_len ({live_len})");
    assert_eq!(focused_key(&rt).as_deref(), Some("exempt-btn"));
    assert_eq!(rt.core().modal_tab_scope(), Some(slot_of(&rt, "scoped-m")));
}

#[test]
fn focus_return_keeps_offscreen_virtual_row_focus_and_restores_on_close() {
    struct S {
        edit: crate::TextEdit,
        editing: bool,
        wrap_return: bool,
        pane_open: bool,
        show_pane: bool,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut root = col()
            .key("root")
            .size(320.0, 200.0)
            .child(btn("trigger"))
            .child(btn("pane-trigger"));
        if s.show_pane {
            let mut pane = col().key("pane").size(320.0, 120.0).focus_return("pane-trigger");
            if s.pane_open {
                pane = pane.child(
                    el().key("pane-open")
                        .size(0.0, 0.0)
                        .a11y_hidden()
                        .focus_return("pane-trigger"),
                );
            }
            let list = col()
                .key("rows")
                .w_full()
                .growth(crate::GrowthSpec::default())
                .virtual_rows(
                    120,
                    30.0,
                    |_: &S, i| std::borrow::Cow::Owned(format!("r{i}")),
                    |s: &S, i| match i {
                        0 if s.editing => {
                            let field = crate::text_input(&s.edit, crate::TextStyle::new(14.0, 400.0))
                                .key("field")
                                .label("field")
                                .w_full()
                                .h(30.0)
                                .on_edit(|s: &mut S| &mut s.edit);
                            if s.wrap_return {
                                col().w_full().h(30.0).child(
                                    col().key("wrap").w_full().h(30.0).focus_return("trigger").child(field),
                                )
                            } else {
                                col().w_full().h(30.0).child(field.focus_return("trigger"))
                            }
                        }
                        1 => col().w_full().h(30.0).child(btn("row-btn").focus_return("trigger")),
                        _ => el().w_full().h(30.0),
                    },
                );
            root = root.child(
                pane.child(
                    col()
                        .key("viewport")
                        .size(320.0, 100.0)
                        .scroll(crate::ScrollSpec { stick_bottom: false })
                        .child(list),
                ),
            );
        }
        root
    }

    let type_text = |rt: &mut Runtime<S>, ch: &str| {
        rt.key(crate::KeyEvent { key: crate::Key::Text(ch.into()), mods: crate::Mods::default() });
        rt.frame(0.0);
    };

    for wrap_return in [false, true] {
        let mut rt = Runtime::new(
            S {
                edit: crate::TextEdit::new("a"),
                editing: true,
                wrap_return,
                pane_open: true,
                show_pane: true,
            },
            view,
            (320.0, 200.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.update(|s, _| s.edit.focused = true);
        rt.frame(0.0);
        type_text(&mut rt, "b");
        assert_eq!(rt.state.edit.text, "ab", "wrap_return={wrap_return}");

        // Scrolling row 0 out of the mounted window must not trigger focus_return.
        rt.update(|_, tx| tx.scroll_to("viewport", 0.0, 2500.0));
        rt.frame(0.0);
        assert!(rt.core().focused_index().is_none(), "wrap_return={wrap_return}: row 0 should be culled");
        assert!(rt.core().focused_input().is_some(), "wrap_return={wrap_return}: field stays live offscreen");

        type_text(&mut rt, "c");
        assert_eq!(rt.state.edit.text, "abc", "wrap_return={wrap_return}: typing continues offscreen");

        // Scrolling back and genuinely closing the field still returns focus to its trigger.
        rt.update(|_, tx| tx.scroll_to("viewport", 0.0, 0.0));
        rt.frame(0.0);
        assert_eq!(focused_key(&rt).as_deref(), Some("field"), "wrap_return={wrap_return}");
        rt.update(|s, _| {
            s.editing = false;
            s.edit.focused = false;
        });
        rt.frame(0.0);
        assert_eq!(focused_key(&rt).as_deref(), Some("trigger"), "wrap_return={wrap_return}");
    }

    // Removing a still-mounted outer pane's zero-size sentinel or unmounting the outer pane still
    // returns focus while the focused virtual-row field is offscreen.
    for unmount_pane in [false, true] {
        let mut rt = Runtime::new(
            S {
                edit: crate::TextEdit::new("a"),
                editing: true,
                wrap_return: false,
                pane_open: true,
                show_pane: true,
            },
            view,
            (320.0, 200.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.update(|s, _| s.edit.focused = true);
        rt.frame(0.0);
        rt.update(|_, tx| tx.scroll_to("viewport", 0.0, 2500.0));
        rt.frame(0.0);
        assert!(rt.core().focused_index().is_none() && rt.core().focused_input().is_some());
        rt.update(|s, _| {
            if unmount_pane { s.show_pane = false; } else { s.pane_open = false; }
        });
        rt.frame(0.0);
        assert_eq!(
            focused_key(&rt).as_deref(),
            Some("pane-trigger"),
            "unmount_pane={unmount_pane}: outer focus_return still restores focus",
        );
    }

    // A focused non-input control with focus_return in a culled virtual row also keeps focus.
    let mut rt = Runtime::new(
        S {
            edit: crate::TextEdit::new(""),
            editing: false,
            wrap_return: false,
            pane_open: true,
            show_pane: true,
        },
        view,
        (320.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.set_system_reduced_motion(true);
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("row-btn", true));
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("row-btn"));
    rt.update(|_, tx| tx.scroll_to_instant("viewport", 0.0, 2500.0));
    for _ in 0..40 {
        if !rt.frame(1.0 / 60.0) { break; }
    }
    assert!(rt.core().focused_index().is_none(), "row 1 should be culled");
    assert_eq!(rt.core().focused_key().as_deref(), Some("row-btn"), "non-input control keeps focus offscreen");
    rt.update(|_, tx| tx.scroll_to_instant("viewport", 0.0, 0.0));
    for _ in 0..40 {
        if !rt.frame(1.0 / 60.0) { break; }
    }
    assert_eq!(focused_key(&rt).as_deref(), Some("row-btn"));
}
