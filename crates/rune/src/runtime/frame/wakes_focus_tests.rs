//! Native window focus transitions, unfocused stale modifier/key clearing, and `keys_lost` IME
//! finishing tests.

use crate::{
    Cx, El, Env, Ime, Key, KeyModifierState, Modifier, Mods, PhysicalInput, PhysicalKeyCode,
    Runtime, TextEdit, TextStyle, Tx, el, text_input,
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
    //    `InputSpec` snapshot is still idle, yet direct `keys_lost()` must inspect live bound
    //    edit state, request IME reset, wake hidden hosts, and commit on the next frame.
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
        rt.core().edit.ime_reset,
        "direct keys_lost must detect live pre-commit bound-edit composition"
    );
    assert!(
        rt.core().keys_queued(),
        "direct keys_lost must queue FinishIme for pre-commit bound-edit composition"
    );
    rt.frame(0.0);
    assert_eq!(rt.state.edit.text, "ni");
    assert!(rt.state.edit.preedit().is_none());

    // 2. Conversely, if a committed composition is finished on the bound `TextEdit` before the
    //    next view commit, `keys_lost()` observes the live non-composing state and queues no
    //    spurious `FinishIme` or `ime_reset`.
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
    assert!(!rt.core().edit.ime_reset, "pre-commit cleared bound edit must not request ime_reset");
    assert!(!rt.core().keys_queued(), "pre-commit cleared bound edit must not queue FinishIme");
    rt.frame(0.0);
    assert_eq!(rt.state.edit.text, "nihao");
    assert!(rt.state.edit.preedit().is_none());
}
