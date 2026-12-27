//! Native window focus transitions, unfocused stale modifier/key clearing, and `keys_lost` IME
//! finishing tests.

use std::cell::Cell;

use crate::{
    Cursor, Cx, El, Env, Ime, Key, KeyModifierState, Modifier, Mods, PhysicalInput, PhysicalKeyCode,
    RetainedRegion, Runtime, TextEdit, TextStyle, Tx, col, el, memo, region, text, text_input,
};

#[test]
fn window_focus_false_when_already_unfocused_clears_stale_modifiers_and_keys() {
    #[derive(Default)]
    struct State {
        app_focus: Vec<bool>,
        el_focus: Vec<bool>,
        press_mods: Vec<(Mods, KeyModifierState)>,
        mod_events: Vec<(Modifier, bool)>,
        focus_lost: usize,
    }
    fn view(_: &State, _: &mut Cx<State>) -> El {
        el().key("root")
            .size(120.0, 80.0)
            .focusable(true)
            .on_window_focus(|s: &mut State, f, _| s.el_focus.push(f))
            .on_press(|s: &mut State, tx: &mut Tx| s.press_mods.push((tx.mods(), tx.key_modifier_state())))
            .on_physical_input(|s: &mut State, ev, _| {
                if matches!(ev, PhysicalInput::FocusLost) {
                    s.focus_lost += 1;
                }
                false
            })
    }

    let mut rt = Runtime::new(State::default(), view, (120.0, 80.0), Env::new(true, 1.0));
    rt.set_modifier_keys(true);
    rt.hooks.on_focus = Some(|s, f, _| s.app_focus.push(f));
    rt.on_key = Some(|s, ev, _| {
        if let Key::Modifier { modifier, pressed } = ev.key {
            s.mod_events.push((modifier, pressed));
        }
        true
    });
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("root", false));
    rt.frame(0.0);

    // Initial focus -> blur fires focus callbacks once.
    rt.window_focus(true);
    rt.frame(0.0);
    rt.window_focus(false);
    rt.frame(0.0);
    assert_eq!(rt.state.app_focus, [true, false]);
    assert_eq!(rt.state.el_focus, [true, false]);
    assert_eq!(rt.state.focus_lost, 1);

    // While already unfocused, modifiers + extended modifier state + physical Fn key arrive.
    let shift_ctrl = Mods { shift: true, ctrl: true, ..Mods::default() };
    let ext = KeyModifierState::default()
        .with_caps_lock(true)
        .with_alt_graph(true)
        .with_hyper(true)
        .with_xkb_meta(true);
    rt.physical_input(PhysicalInput::Modifiers(shift_ctrl));
    rt.set_key_modifier_state(ext);
    rt.physical_input(PhysicalInput::Key {
        key: PhysicalKeyCode::Fn,
        mods: shift_ctrl,
        pressed: true,
        repeat: false,
        text: None,
        consumed_mods: Mods::default(),
    });
    rt.frame(0.0);
    assert_eq!(rt.kbd.held_mods, shift_ctrl);
    assert_eq!(rt.key_modifier_state(), ext);
    assert_eq!(rt.state.mod_events, [(Modifier::Fn, true)]);

    // Repeat window_focus(false) clears stale held_mods, extended held modifiers, and held Fn
    // without re-firing App::on_focus(false) or El::on_window_focus(false).
    let changed = {
        let (core, mut app) = rt.split_mut();
        core.window_focus(&mut app, false)
    };
    assert!(!changed, "window was already unfocused");
    assert_eq!(rt.kbd.held_mods, Mods::default());
    assert_eq!(
        rt.key_modifier_state(),
        KeyModifierState::default().with_caps_lock(true),
        "held extended modifiers clear immediately while caps_lock stays latched"
    );
    rt.frame(0.0);
    assert_eq!(rt.state.app_focus, [true, false], "App::on_focus must not re-fire");
    assert_eq!(rt.state.el_focus, [true, false], "El::on_window_focus must not re-fire");
    assert_eq!(rt.state.focus_lost, 2, "FocusLost ran to clear stale unfocused keys");
    assert_eq!(rt.state.mod_events, [(Modifier::Fn, true), (Modifier::Fn, false)]);

    // A subsequent press observes the cleared modifier state.
    rt.pointer_down(40.0, 40.0);
    rt.pointer_up(40.0, 40.0);
    rt.frame(0.0);
    assert_eq!(
        rt.state.press_mods,
        [(Mods::default(), KeyModifierState::default().with_caps_lock(true))]
    );

    // Another window_focus(false) when already clean is a complete no-op (even with caps_lock on).
    let commits_before = rt.stats.commits;
    rt.window_focus(false);
    assert!(!rt.core().keys_queued(), "clean repeat blur queues no FocusLost");
    rt.frame(0.0);
    assert_eq!(rt.stats.commits, commits_before);
    assert_eq!(rt.state.focus_lost, 2);

    // Combined #5895 + #5896: unfocused event with Shift followed by window_focus(false) in the
    // same batch lets the earlier press see Shift while still clearing held_mods afterward.
    rt.state.press_mods.clear();
    let shift = Mods { shift: true, ..Mods::default() };
    rt.physical_input(PhysicalInput::Modifiers(shift));
    rt.pointer_down(40.0, 40.0);
    rt.pointer_up(40.0, 40.0);
    rt.window_focus(false);
    rt.frame(0.0);
    assert_eq!(
        rt.state.press_mods,
        [(shift, KeyModifierState::default().with_caps_lock(true))]
    );
    assert_eq!(rt.kbd.held_mods, Mods::default());
    assert_eq!(rt.state.app_focus, [true, false]);
    assert_eq!(rt.state.el_focus, [true, false]);
}

#[test]
fn window_focus_false_when_already_unfocused_finishes_active_composition() {
    #[derive(Default)]
    struct State {
        edit: TextEdit,
        app_focus: Vec<bool>,
        el_focus: Vec<bool>,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        text_input(&s.edit, TextStyle::new(14.0, 400.0))
            .single_line()
            .key("field")
            .size(180.0, 32.0)
            .on_window_focus(|s: &mut State, f, _| s.el_focus.push(f))
            .on_edit(|s: &mut State| &mut s.edit)
    }

    let mut rt = Runtime::new(State::default(), view, (200.0, 60.0), Env::new(true, 1.0));
    rt.hooks.on_focus = Some(|s, f, _| s.app_focus.push(f));
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("field", false));
    rt.frame(0.0);
    rt.window_focus(false);
    rt.frame(0.0);
    assert_eq!(rt.state.app_focus, [false]);
    assert_eq!(rt.state.el_focus, [false]);

    // Preedit opened while unfocused is committed by a repeat window_focus(false).
    rt.ime(Ime::Preedit("ni".into(), None, Vec::new()));
    rt.frame(0.0);
    assert!(rt.state.edit.preedit().is_some());
    rt.window_focus(false);
    rt.frame(0.0);
    assert_eq!(rt.state.edit.text, "ni");
    assert!(rt.state.edit.preedit().is_none());
    assert_eq!(rt.state.app_focus, [false], "repeat blur must not re-fire App::on_focus");
    assert_eq!(rt.state.el_focus, [false], "repeat blur must not re-fire El::on_window_focus");
}

#[test]
fn direct_keys_lost_finishes_active_and_queued_ime_composition() {
    #[derive(Default)]
    struct State {
        edit: TextEdit,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        text_input(&s.edit, TextStyle::new(14.0, 400.0))
            .single_line()
            .key("field")
            .size(180.0, 32.0)
            .on_edit(|s: &mut State| &mut s.edit)
    }

    let mut rt = Runtime::new(State::default(), view, (200.0, 60.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("field", false));
    rt.frame(0.0);

    // 1. Active composition on a focused field is committed by a direct `keys_lost()` call.
    rt.ime(Ime::Preedit("ni".into(), None, Vec::new()));
    rt.frame(0.0);
    assert!(rt.state.edit.preedit().is_some());
    rt.keys_lost();
    assert!(rt.core().edit.ime_reset, "direct keys_lost must request platform IME reset");
    assert!(rt.core().keys_queued(), "direct keys_lost must wake hidden hosts for FinishIme");
    rt.frame(0.0);
    assert_eq!(rt.state.edit.text, "ni");
    assert!(rt.state.edit.preedit().is_none());

    // 2. While `keys_lost` is already latched, a subsequent active composition is still finished
    //    and reported via `keys_queued()` by another direct `keys_lost()`.
    rt.ime(Ime::Preedit("hao".into(), None, Vec::new()));
    rt.frame(0.0);
    assert!(rt.state.edit.preedit().is_some());
    rt.core_mut().edit.ime_reset = false;
    rt.keys_lost();
    assert!(rt.core().edit.ime_reset);
    assert!(rt.core().keys_queued(), "repeat direct keys_lost still wakes hidden host for FinishIme");
    rt.frame(0.0);
    assert_eq!(rt.state.edit.text, "nihao");
    assert!(rt.state.edit.preedit().is_none());

    // 3. Same-turn queued preedit followed immediately by direct `keys_lost()` commits cleanly.
    rt.ime(Ime::Preedit("!".into(), None, Vec::new()));
    rt.keys_lost();
    rt.frame(0.0);
    assert_eq!(rt.state.edit.text, "nihao!");
    assert!(rt.state.edit.preedit().is_none());

    // 4. Clean repeat `keys_lost()` when no composition or held keys remain queues nothing.
    rt.core_mut().edit.ime_reset = false;
    rt.keys_lost();
    assert!(!rt.core().edit.ime_reset);
    assert!(!rt.core().keys_queued());
}

#[test]
fn direct_keys_lost_observes_pre_commit_bound_edit_composition() {
    #[derive(Default)]
    struct State {
        edit: TextEdit,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        text_input(&s.edit, TextStyle::new(14.0, 400.0))
            .single_line()
            .key("field")
            .size(180.0, 32.0)
            .on_edit(|s: &mut State| &mut s.edit)
    }

    let mut rt = Runtime::new(State::default(), view, (200.0, 60.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("field", false));
    rt.frame(0.0);

    // Latch `keys_lost` while clean so subsequent checks isolate `FinishIme` detection.
    rt.keys_lost();
    rt.frame(0.0);
    rt.core_mut().edit.ime_reset = false;

    // 1. Bound `TextEdit` enters composition before the next view commit: the last-committed
    //    `InputSpec` snapshot is still idle, and `keys_lost()` must not invoke the stale view's
    //    `on_edit` accessor. It queues `FinishIme` to wake hidden hosts; the next frame rebuilds
    //    the view first, commits the live composition, and requests the platform IME reset.
    rt.update(|s, _| {
        let _ = s.edit.ime(&Ime::Preedit("ni".into(), None, Vec::new()));
    });
    assert!(rt.state.edit.is_composing());
    assert!(
        rt.core().focused_input().is_some_and(|i| !i.edit.is_composing()),
        "last-committed view snapshot has not observed the pre-commit preedit"
    );
    rt.keys_lost();
    assert!(
        rt.core().keys_queued(),
        "direct keys_lost must queue FinishIme for a stale view with a focused bound edit"
    );
    rt.frame(0.0);
    assert!(
        rt.core().edit.ime_reset,
        "draining FinishIme after rebuild must request ime_reset for the live composition"
    );
    assert_eq!(rt.state.edit.text, "ni");
    assert!(rt.state.edit.preedit().is_none());

    // 2. Conversely, if a committed composition is finished on the bound `TextEdit` before the
    //    next view commit, `keys_lost()` defers inspection via `FinishIme` without eagerly
    //    requesting `ime_reset`, and draining it after rebuild emits no spurious `ime_reset`.
    rt.ime(Ime::Preedit("hao".into(), None, Vec::new()));
    rt.frame(0.0);
    assert!(rt.core().focused_input().is_some_and(|i| i.edit.is_composing()));
    // Clear the synthetic unkeyed-IME release marker so keys_lost() isolates FinishIme detection.
    rt.core_mut().kbd.clear_ime_key_up();
    rt.update(|s, _| {
        assert!(s.edit.finish_composition());
    });
    assert!(!rt.state.edit.is_composing());
    assert!(
        rt.core().focused_input().is_some_and(|i| i.edit.is_composing()),
        "last-committed view snapshot is still composing before the next commit"
    );
    rt.core_mut().edit.ime_reset = false;
    rt.keys_lost();
    assert!(!rt.core().edit.ime_reset, "stale view must not eagerly request ime_reset");
    assert!(rt.core().keys_queued(), "stale view queues FinishIme to inspect after rebuild");
    rt.frame(0.0);
    assert!(!rt.core().edit.ime_reset, "pre-commit cleared bound edit must not request ime_reset");
    assert_eq!(rt.state.edit.text, "nihao");
    assert!(rt.state.edit.preedit().is_none());
}

#[test]
fn covered_window_focus_loss_skips_removed_field_accessor_and_rests() {
    struct State {
        field: Option<TextEdit>,
        tick: u32,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut root = col().size(300.0, 300.0);
        if let Some(edit) = &s.field {
            root = root.child(
                text_input(edit, TextStyle::new(14.0, 400.0))
                    .single_line()
                    .key("field")
                    .transition(crate::Transition::none())
                    .size(120.0, 30.0)
                    .on_edit(|s: &mut State| {
                        s.field.as_mut().expect("field accessor called after state was removed")
                    }),
            );
        }
        root
    }

    // 1. Window blur while covered after the focused field's backing state was removed.
    let mut rt = Runtime::new(
        State { field: Some(TextEdit::default()), tick: 0 },
        view,
        (300.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.window_focus(true);
    rt.update(|_, tx| tx.focus("field", false));
    rt.frame(0.0);
    rt.update(|s, _| s.field = None);
    rt.covered_wake();
    assert!(rt.core().needs_commit(), "covered wake leaves ordinary state update uncommitted");
    rt.window_focus(false);
    rt.covered_wake();
    assert!(rt.elements().iter().all(|e| !e.focused));
    assert!(!rt.core().keys_queued());
    assert!(!rt.core().needs_commit());
    assert!(rt.core().rests_but_motion(), "waiting: {:?}", rt.core().waiting_work());

    // 2. Direct `keys_lost()` (hide / repeat blur) while covered after removing a composing field
    //    never runs the stale accessor, still resets IME when the composing field unmounts, and
    //    does not duplicate `FinishIme` across repeated `keys_lost()` calls.
    rt.window_focus(true);
    rt.update(|s, tx| {
        s.field = Some(TextEdit::default());
        tx.focus("field", false);
    });
    rt.frame(0.0);
    rt.ime(Ime::Preedit("ni".into(), None, Vec::new()));
    rt.frame(0.0);
    rt.update(|s, _| s.field = None);
    rt.covered_wake();
    rt.core_mut().edit.ime_reset = false;
    rt.keys_lost();
    let queued_len = rt.core().frame.queue.len();
    rt.keys_lost();
    assert_eq!(rt.core().frame.queue.len(), queued_len, "repeat keys_lost must not duplicate FinishIme");
    assert!(rt.core().keys_queued());
    rt.covered_wake();
    assert!(rt.elements().iter().all(|e| !e.focused));
    assert!(rt.core().edit.ime_reset, "unmounting a composing field still requests ime_reset");
    assert!(!rt.core().keys_queued());
    assert!(rt.core().rests_but_motion(), "waiting: {:?}", rt.core().waiting_work());

    // 3. When an unrelated update dirties a covered window and the focused field stays mounted
    //    mid-composition, `keys_lost()` finishes the composition once the view rebuilds.
    rt.window_focus(true);
    rt.update(|s, tx| {
        s.field = Some(TextEdit::default());
        tx.focus("field", false);
    });
    rt.frame(0.0);
    rt.ime(Ime::Preedit("hao".into(), None, Vec::new()));
    rt.frame(0.0);
    rt.update(|s, _| s.tick += 1);
    rt.covered_wake();
    rt.core_mut().edit.ime_reset = false;
    rt.keys_lost();
    rt.covered_wake();
    let edit = rt.state.field.as_ref().expect("field remains mounted");
    assert_eq!(edit.text, "hao");
    assert!(edit.preedit().is_none());
    assert!(rt.core().edit.ime_reset);
    assert!(!rt.core().keys_queued());
    assert!(rt.core().rests_but_motion(), "waiting: {:?}", rt.core().waiting_work());
}

#[test]
fn cx_window_focused_rebuilds_reading_view_and_matches_runtime() {
    struct State {
        views: Cell<u32>,
        seen: Cell<bool>,
        absorbed_seen: Cell<bool>,
    }
    fn view(s: &State, cx: &mut Cx<State>) -> El {
        s.views.set(s.views.get() + 1);
        let focused = cx.window_focused();
        s.seen.set(focused);
        let sub_cx: Cx<()> = cx.retype();
        s.absorbed_seen.set(sub_cx.window_focused());
        cx.absorb(sub_cx);
        // Disable exit fade so the swapped root unmounts before the resize-only `Relayout` check.
        el().key(if focused { "focused" } else { "blurred" })
            .transition(crate::Transition::none())
            .size(80.0, 40.0)
    }

    let mut rt = Runtime::new(
        State {
            views: Cell::new(0),
            seen: Cell::new(true),
            absorbed_seen: Cell::new(true),
        },
        view,
        (200.0, 100.0),
        Env::new(true, 1.0),
    );

    // Frame 0 before any focus notification: Runtime::window_focused() is false.
    rt.frame(0.0);
    assert!(!rt.window_focused());
    assert_eq!(rt.state.views.get(), 1);
    assert_eq!(rt.core().commit.commits, 1);
    assert_eq!(rt.state.seen.get(), rt.window_focused());
    assert_eq!(rt.state.absorbed_seen.get(), rt.window_focused());
    assert!(rt.find("blurred").is_some());

    // Initial unfocused notification does not change the boolean value (false -> false).
    rt.window_focus(false);
    rt.frame(1.0 / 60.0);
    assert!(!rt.window_focused());
    assert_eq!(rt.state.views.get(), 1);
    assert_eq!(rt.core().commit.commits, 1);

    // Focus gain rebuilds and matches Runtime::window_focused().
    rt.window_focus(true);
    rt.frame(2.0 / 60.0);
    assert!(rt.window_focused());
    assert_eq!(rt.state.views.get(), 2);
    assert_eq!(rt.core().commit.commits, 2);
    assert_eq!(rt.state.seen.get(), rt.window_focused());
    assert_eq!(rt.state.absorbed_seen.get(), rt.window_focused());
    assert!(rt.find("focused").is_some());

    // Repeated focus gain incurs zero extra commits.
    rt.window_focus(true);
    rt.frame(3.0 / 60.0);
    assert_eq!(rt.state.views.get(), 2);
    assert_eq!(rt.core().commit.commits, 2);

    // Resize-only Relayout preserves window_focused_read without running the view.
    let relayouts_before = rt.stats.relayouts;
    rt.set_viewport((260.0, 120.0), 1.0);
    rt.frame(4.0 / 60.0);
    assert_eq!(rt.stats.relayouts, relayouts_before + 1);
    assert_eq!(rt.state.views.get(), 2, "resize must take Relayout without rebuilding");

    // Focus loss after Relayout still rebuilds and matches Runtime::window_focused().
    rt.window_focus(false);
    rt.frame(5.0 / 60.0);
    assert!(!rt.window_focused());
    assert_eq!(rt.state.views.get(), 3);
    assert_eq!(rt.state.seen.get(), rt.window_focused());
    assert_eq!(rt.state.absorbed_seen.get(), rt.window_focused());
    assert!(rt.find("blurred").is_some());

    // Repeated focus loss incurs zero extra commits.
    let commits_after_blur = rt.core().commit.commits;
    rt.window_focus(false);
    rt.frame(6.0 / 60.0);
    assert_eq!(rt.state.views.get(), 3);
    assert_eq!(rt.core().commit.commits, commits_after_blur);
}

#[test]
fn cx_window_focused_non_reading_view_incurs_zero_commits_on_focus_changes() {
    struct State {
        views: Cell<u32>,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        s.views.set(s.views.get() + 1);
        el().key("static").size(80.0, 40.0)
    }

    let mut rt = Runtime::new(
        State { views: Cell::new(0) },
        view,
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(rt.state.views.get(), 1);
    assert_eq!(rt.core().commit.commits, 1);

    for (step, focused) in [true, false, true, false].into_iter().enumerate() {
        rt.window_focus(focused);
        assert!(
            !rt.core().needs_commit(),
            "non-reading view must not request a commit after window_focus({focused})",
        );
        rt.frame((step as f64 + 1.0) / 60.0);
        assert_eq!(rt.window_focused(), focused);
        assert_eq!(
            rt.state.views.get(),
            1,
            "non-reading view must not re-run on window_focus({focused})",
        );
        assert_eq!(
            rt.core().commit.commits,
            1,
            "non-reading view must incur 0 extra commits on window_focus({focused})",
        );
    }
}

#[test]
fn cx_window_focused_invalidates_reading_memo_while_sibling_stays_reused() {
    struct State {
        tick: u32,
        views: Cell<u32>,
        reader_builds: Cell<u32>,
        region_builds: Cell<u32>,
        sibling_builds: Cell<u32>,
        seen_memo: Cell<bool>,
        seen_region: Cell<bool>,
    }
    fn count_real(counter: &Cell<u32>) {
        if !crate::memo::is_verifying() {
            counter.set(counter.get() + 1);
        }
    }
    fn view(s: &State, cx: &mut Cx<State>) -> El {
        s.views.set(s.views.get() + 1);
        let reader = memo("focus-reader", 0u32, || {
            count_real(&s.reader_builds);
            let focused = cx.window_focused();
            s.seen_memo.set(focused);
            col().child(el().key(if focused { "m-focused" } else { "m-blurred" }).size(20.0, 20.0))
        });
        let reg = region("focus-region", || {
            count_real(&s.region_builds);
            let focused = cx.window_focused();
            s.seen_region.set(focused);
            col().child(el().key(if focused { "r-focused" } else { "r-blurred" }).size(20.0, 20.0))
        });
        let sibling = memo("static-sibling", 0u32, || {
            count_real(&s.sibling_builds);
            col().child(el().key("sibling-inner").size(20.0, 20.0))
        });
        col()
            .key(format!("root-{}", s.tick))
            .child(reader)
            .child(reg)
            .child(sibling)
    }

    let mut rt = Runtime::new(
        State {
            tick: 0,
            views: Cell::new(0),
            reader_builds: Cell::new(0),
            region_builds: Cell::new(0),
            sibling_builds: Cell::new(0),
            seen_memo: Cell::new(true),
            seen_region: Cell::new(true),
        },
        view,
        (200.0, 100.0),
        Env::new(true, 1.0),
    );

    rt.frame(0.0);
    assert_eq!(rt.state.views.get(), 1);
    assert_eq!(rt.state.reader_builds.get(), 1);
    assert_eq!(rt.state.region_builds.get(), 1);
    assert_eq!(rt.state.sibling_builds.get(), 1);
    assert!(!rt.state.seen_memo.get());
    assert!(!rt.state.seen_region.get());

    // Unrelated root rebuild reuses all three AND replays `Read::WindowFocused` to the view.
    rt.update(|s, _| s.tick = 1);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.views.get(), 2);
    assert_eq!(rt.state.reader_builds.get(), 1, "reading memo reused when focus unchanged");
    assert_eq!(rt.state.region_builds.get(), 1, "reading region reused when focus unchanged");
    assert_eq!(rt.state.sibling_builds.get(), 1, "sibling memo reused when focus unchanged");

    // Focus gain invalidates ONLY the reading memo & region, keeping the sibling memo reused.
    rt.window_focus(true);
    rt.frame(2.0 / 60.0);
    assert_eq!(rt.state.views.get(), 3);
    assert_eq!(rt.state.reader_builds.get(), 2, "reading memo must rebuild on focus gain");
    assert_eq!(rt.state.region_builds.get(), 2, "reading region must rebuild on focus gain");
    assert_eq!(rt.state.sibling_builds.get(), 1, "sibling memo must stay reused on focus gain");
    assert!(rt.state.seen_memo.get());
    assert!(rt.state.seen_region.get());
    assert!(rt.find("m-focused").is_some());
    assert!(rt.find("r-focused").is_some());

    // Focus loss invalidates ONLY the reading memo & region, keeping the sibling memo reused.
    rt.window_focus(false);
    rt.frame(3.0 / 60.0);
    assert_eq!(rt.state.views.get(), 4);
    assert_eq!(rt.state.reader_builds.get(), 3, "reading memo must rebuild on focus loss");
    assert_eq!(rt.state.region_builds.get(), 3, "reading region must rebuild on focus loss");
    assert_eq!(rt.state.sibling_builds.get(), 1, "sibling memo must stay reused on focus loss");
    assert!(!rt.state.seen_memo.get());
    assert!(!rt.state.seen_region.get());
    assert!(rt.find("m-blurred").is_some());
    assert!(rt.find("r-blurred").is_some());
}

#[test]
fn cx_window_focused_tracks_retained_region_latch_and_release() {
    struct RetainedState {
        region: RetainedRegion,
        read_focus: bool,
        views: Cell<u32>,
        panel_builds: Cell<u32>,
        seen_focus: Cell<Option<bool>>,
    }

    let mut rt = Runtime::new(
        RetainedState {
            region: RetainedRegion::new(),
            read_focus: false,
            views: Cell::new(0),
            panel_builds: Cell::new(0),
            seen_focus: Cell::new(None),
        },
        |s: &RetainedState, _cx: &mut Cx<RetainedState>| {
            s.views.set(s.views.get() + 1);
            let panel = s
                .region
                .view("panel", |s: &RetainedState, cx: &mut Cx<RetainedState>| {
                    s.panel_builds.set(s.panel_builds.get() + 1);
                    let label = if s.read_focus {
                        let focused = cx.window_focused();
                        s.seen_focus.set(Some(focused));
                        if focused { "focused" } else { "blurred" }
                    } else {
                        s.seen_focus.set(None);
                        "idle"
                    };
                    el().key("panel-body").w_full().h_full().child(text(label).key("lbl"))
                })
                .size(160.0, 40.0);
            col().key("root").w_full().h_full().child(panel)
        },
        (200.0, 100.0),
        Env::new(true, 1.0),
    );

    rt.frame(0.0);
    assert_eq!((rt.state.views.get(), rt.state.panel_builds.get()), (1, 1));

    // While the retained region does not read `cx.window_focused()`, focus changes incur 0 commits.
    rt.window_focus(true);
    rt.frame(1.0 / 60.0);
    assert_eq!((rt.state.views.get(), rt.state.panel_builds.get()), (1, 1));

    // Retained-only splice starts reading `cx.window_focused()` -> latches focus dependency.
    rt.update_retained(|s, tx| {
        s.read_focus = true;
        tx.instant();
        s.region.invalidate();
    });
    rt.frame(2.0 / 60.0);
    assert_eq!(rt.state.views.get(), 1, "retained splice must not rebuild outer view");
    assert_eq!(rt.state.panel_builds.get(), 2);
    assert_eq!(rt.retained_stats().splices, 1);
    assert_eq!(rt.state.seen_focus.get(), Some(true));

    // Focus loss now dirties and rebuilds so the retained region observes `false`.
    rt.window_focus(false);
    rt.frame(3.0 / 60.0);
    assert_eq!(rt.state.views.get(), 2);
    assert_eq!(rt.state.panel_builds.get(), 3);
    assert_eq!(rt.state.seen_focus.get(), Some(false));

    // Retained-only splice stops reading `cx.window_focused()` -> releases focus dependency.
    rt.update_retained(|s, tx| {
        s.read_focus = false;
        tx.instant();
        s.region.invalidate();
    });
    rt.frame(4.0 / 60.0);
    assert_eq!(rt.state.views.get(), 2);
    assert_eq!(rt.state.panel_builds.get(), 4);
    assert_eq!(rt.retained_stats().splices, 2);

    // Subsequent focus change incurs 0 commits again.
    rt.window_focus(true);
    rt.frame(5.0 / 60.0);
    assert_eq!((rt.state.views.get(), rt.state.panel_builds.get()), (2, 4));
}

#[test]
fn cx_window_focused_child_only_retype_propagates_through_absorb() {
    struct State {
        views: Cell<u32>,
        child_seen: Cell<bool>,
    }
    fn child_view(s: &State, cx: &mut Cx<()>) -> El {
        let focused = cx.window_focused();
        s.child_seen.set(focused);
        el().key(if focused { "child-focused" } else { "child-blurred" }).size(40.0, 20.0)
    }
    fn view(s: &State, cx: &mut Cx<State>) -> El {
        s.views.set(s.views.get() + 1);
        // Parent never reads `cx.window_focused()`; only the retyped child does.
        let mut sub_cx: Cx<()> = cx.retype();
        let child = child_view(s, &mut sub_cx);
        cx.absorb(sub_cx);
        col().key("parent").child(child)
    }

    let mut rt = Runtime::new(
        State {
            views: Cell::new(0),
            child_seen: Cell::new(true),
        },
        view,
        (200.0, 100.0),
        Env::new(true, 1.0),
    );

    rt.frame(0.0);
    assert_eq!(rt.state.views.get(), 1);
    assert!(!rt.state.child_seen.get());
    assert!(rt.core().window_focused_read());
    assert!(rt.find("child-blurred").is_some());

    rt.window_focus(true);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.views.get(), 2);
    assert!(rt.state.child_seen.get());
    assert!(rt.find("child-focused").is_some());

    rt.window_focus(false);
    rt.frame(2.0 / 60.0);
    assert_eq!(rt.state.views.get(), 3);
    assert!(!rt.state.child_seen.get());
    assert!(rt.find("child-blurred").is_some());
}

#[test]
fn cx_window_focused_duplicate_retained_region_preserves_second_builder_read() {
    struct DupState {
        region: RetainedRegion,
        views: Cell<u32>,
        second_seen: Cell<Option<bool>>,
    }

    let mut rt = Runtime::new(
        DupState {
            region: RetainedRegion::new(),
            views: Cell::new(0),
            second_seen: Cell::new(None),
        },
        |s: &DupState, _cx: &mut Cx<DupState>| {
            s.views.set(s.views.get() + 1);
            // Same `RetainedRegion` handle staged twice in one pass: only the second builder reads
            // `cx.window_focused()`. Duplicate staging must merge its reads into the retained entry.
            let first = s
                .region
                .view("first", |_s: &DupState, _cx: &mut Cx<DupState>| {
                    el().key("first-body").w_full().h_full().child(text("first").key("lbl-1"))
                })
                .size(160.0, 30.0);
            let second = s
                .region
                .view("second", |s: &DupState, cx: &mut Cx<DupState>| {
                    let focused = cx.window_focused();
                    s.second_seen.set(Some(focused));
                    let label = if focused { "second-focused" } else { "second-blurred" };
                    el().key("second-body").w_full().h_full().child(text(label).key("lbl-2"))
                })
                .size(160.0, 30.0);
            col().key("root").w_full().h_full().child(first).child(second)
        },
        (200.0, 100.0),
        Env::new(true, 1.0),
    );

    rt.frame(0.0);
    assert_eq!(rt.state.views.get(), 1);
    assert_eq!(rt.state.second_seen.get(), Some(false));
    assert!(
        rt.core().window_focused_read(),
        "duplicate retained region staging must preserve window_focused read from second builder",
    );

    rt.window_focus(true);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.views.get(), 2, "focus gain must rebuild duplicate retained region reader");
    assert_eq!(rt.state.second_seen.get(), Some(true));

    rt.window_focus(false);
    rt.frame(2.0 / 60.0);
    assert_eq!(rt.state.views.get(), 3, "focus loss must rebuild duplicate retained region reader");
    assert_eq!(rt.state.second_seen.get(), Some(false));
}

#[test]
fn window_focus_false_when_already_unfocused_cancels_active_pointer_and_restores_cursor() {
    #[derive(Default)]
    struct State {
        app_focus: Vec<bool>,
        el_focus: Vec<bool>,
        presses: usize,
    }
    fn view(_: &State, _: &mut Cx<State>) -> El {
        el().key("root")
            .size(120.0, 80.0)
            .cursor(Cursor::Pointer)
            .on_window_focus(|s: &mut State, f, _| s.el_focus.push(f))
            .on_press(|s: &mut State, _: &mut Tx| s.presses += 1)
    }

    let mut rt = Runtime::new(State::default(), view, (120.0, 80.0), Env::new(true, 1.0));
    rt.hooks.on_focus = Some(|s, f, _| s.app_focus.push(f));
    rt.frame(0.0);

    rt.window_focus(true);
    rt.frame(0.0);
    rt.window_focus(false);
    rt.frame(0.0);
    assert_eq!(rt.state.app_focus, [true, false]);
    assert_eq!(rt.state.el_focus, [true, false]);

    // Start a pointer press while already unfocused so the element holds capture and cursor.
    rt.pointer_move(40.0, 40.0);
    rt.pointer_down(40.0, 40.0);
    rt.frame(0.0);
    assert!(rt.pressing());
    assert!(rt.core().any_button_down());
    assert_eq!(rt.cursor(), Cursor::Pointer);

    // A second blur cancels the active pointer interaction and restores the default cursor
    // without re-firing focus callbacks.
    let changed = {
        let (core, mut app) = rt.split_mut();
        core.window_focus(&mut app, false)
    };
    assert!(!changed, "window was already unfocused");
    assert!(!rt.pressing());
    assert!(!rt.core().any_button_down());
    assert!(!rt.core().has_active_pointer_interaction());
    assert_eq!(rt.pointer(), None);
    assert_eq!(rt.cursor(), Cursor::Default);

    rt.pointer_up(40.0, 40.0);
    rt.frame(0.0);
    assert_eq!(rt.state.presses, 0, "cancelled press must not fire on_press");
    assert_eq!(rt.state.app_focus, [true, false]);
    assert_eq!(rt.state.el_focus, [true, false]);
}
