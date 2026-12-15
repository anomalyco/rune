use super::{
    ImeOp, ImeOutcome, ImeStep, ImeSync, ime_core, ime_event_core, ime_event_core_for, ime_ops,
    ime_sync_step, ime_sync_step_with_compose,
};
use crate::platform::layer_shell_machine::text_input::{self, CursorRect, Effect, Event};
use crate::{Cx, El, Env, Ime, Runtime, TextEdit, TextStyle, col, el, text_input};

#[derive(Default)]
struct TwoFields {
    first: TextEdit,
    second: TextEdit,
}

fn two_field_runtime() -> (Runtime<TwoFields>, ImeSync) {
    fn view(s: &TwoFields, _: &mut Cx<TwoFields>) -> El {
        let st = TextStyle::new(14.0, 400.0);
        col()
            .size(240.0, 120.0)
            .child(
                text_input(&s.first, st)
                    .key("first")
                    .size(200.0, 32.0)
                    .on_edit(|s: &mut TwoFields| &mut s.first),
            )
            .child(
                text_input(&s.second, st)
                    .key("second")
                    .size(200.0, 32.0)
                    .on_edit(|s: &mut TwoFields| &mut s.second),
            )
    }
    let mut first = TextEdit::new("");
    first.focused = true;
    let mut rt = Runtime::new(TwoFields { first, ..Default::default() }, view, (240.0, 120.0), Env::default());
    rt.frame(0.0);
    let mut ime = ImeSync::default();
    assert_eq!(ime_sync_step(rt.core_mut(), &mut ime, true).set_allowed, Some(true));
    (rt, ime)
}

#[test]
fn idle_field_switch_and_session_remount_do_not_toggle_ime_allowed_on_desktop() {
    #[derive(Default)]
    struct S {
        session: u8,
        draft: TextEdit,
        reply: TextEdit,
        search: TextEdit,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let st = TextStyle::new(14.0, 400.0);
        let page = match s.session {
            0 => col().key("draft-page").child(
                text_input(&s.draft, st)
                    .key("prompt")
                    .size(200.0, 32.0)
                    .on_edit(|s: &mut S| &mut s.draft),
            ),
            _ => col().key("session-page").child(
                text_input(&s.reply, st)
                    .key("prompt")
                    .size(200.0, 32.0)
                    .on_edit(|s: &mut S| &mut s.reply),
            ),
        };
        col()
            .size(240.0, 200.0)
            .child(page)
            .child(
                text_input(&s.search, st)
                    .key("search")
                    .size(200.0, 32.0)
                    .on_edit(|s: &mut S| &mut s.search),
            )
    }

    let mut draft = TextEdit::new("");
    draft.focused = true;
    let mut rt = Runtime::new(S { draft, ..Default::default() }, view, (240.0, 200.0), Env::default());
    rt.frame(0.0);

    let mut ime = ImeSync::default();
    let initial = ime_sync_step(rt.core_mut(), &mut ime, true);
    assert_eq!(initial.set_allowed, Some(true));
    assert!(ime.is_enabled());

    // Switching from draft-page/prompt to session-page/prompt while idle keeps IME continuously
    // enabled on desktop (including Linux Wayland & X11) so fcitx5 never resets to default.
    rt.update(|s, _| {
        s.session = 1;
        s.draft.focused = false;
        s.reply.focused = true;
    });
    rt.frame(0.0);
    let was = ime.is_enabled();
    let step = ime_sync_step(rt.core_mut(), &mut ime, true);
    let ops: Vec<_> = ime_ops(was, step).into_iter().collect();
    if cfg!(target_os = "android") {
        assert!(ops.contains(&ImeOp::SetAllowed(false)) && ops.contains(&ImeOp::SetAllowed(true)));
    } else {
        assert!(!step.cancel, "idle session remount must not emit Cancel");
        assert_eq!(step.set_allowed, None, "idle session remount must not toggle SetAllowed");
        assert!(!ops.iter().any(|op| matches!(op, ImeOp::SetAllowed(_))));
    }

    // Intra-window focus move between two idle text fields updates cursor area without toggling.
    let (sx, sy) = rt.find("search").unwrap();
    rt.pointer_down(sx, sy);
    rt.pointer_up(sx, sy);
    rt.frame(0.0);
    let was = ime.is_enabled();
    let step = ime_sync_step(rt.core_mut(), &mut ime, true);
    let ops: Vec<_> = ime_ops(was, step).into_iter().collect();
    let search_area = step.cursor_area.expect("search field cursor area");
    if cfg!(target_os = "android") {
        assert_eq!(
            ops,
            vec![
                ImeOp::Cancel,
                ImeOp::SetAllowed(false),
                ImeOp::SetAllowed(true),
                ImeOp::SetCursorArea(search_area),
            ],
        );
    } else {
        assert_eq!(ops, vec![ImeOp::SetCursorArea(search_area)]);
    }

    // Leaving an active composition still commits the departing preedit and emits the full
    // Cancel + SetAllowed(false -> true) reset everywhere so stale preedit never leaks.
    ime_core(rt.core_mut(), None, Ime::Preedit("に".into(), Some((0, 3)), Vec::new()));
    rt.frame(0.0);
    let _ = ime_sync_step(rt.core_mut(), &mut ime, true);

    let (px, py) = rt.find("prompt").unwrap();
    rt.pointer_down(px, py);
    rt.pointer_up(px, py);
    rt.frame(0.0);
    assert_eq!(rt.state.search.text, "に");
    let was = ime.is_enabled();
    let step = ime_sync_step(rt.core_mut(), &mut ime, true);
    let prompt_area = step.cursor_area.expect("prompt cursor area");
    assert_eq!(
        ime_ops(was, step).into_iter().collect::<Vec<_>>(),
        vec![
            ImeOp::Cancel,
            ImeOp::SetAllowed(false),
            ImeOp::SetAllowed(true),
            ImeOp::SetCursorArea(prompt_area),
        ],
    );
}

#[test]
fn dead_key_focus_move_cancels_compose_without_toggling_ime_allowed() {
    use winit::keyboard::{Key as WKey, NamedKey};

    let (mut rt, mut ime) = two_field_runtime();

    assert!(!ime.step_dead_key_parts(&WKey::Dead(Some('\'')), None, true, false));
    let (sx, sy) = rt.find("second").unwrap();
    rt.pointer_down(sx, sy);
    rt.pointer_up(sx, sy);
    rt.frame(0.0);

    let was = ime.is_enabled();
    let step = ime_sync_step(rt.core_mut(), &mut ime, true);
    let ops: Vec<_> = ime_ops(was, step).into_iter().collect();
    let area = step.cursor_area.expect("second field cursor area");
    assert!(step.cancel, "pending dead key across focus move must cancel XKB compose");
    if !cfg!(target_os = "android") {
        assert_eq!(step.set_allowed, None, "dead-key-only cancel must not toggle SetAllowed");
        assert_eq!(ops, vec![ImeOp::Cancel, ImeOp::SetCursorArea(area)]);
    }
    assert!(
        !ime.step_dead_key_parts(&WKey::Named(NamedKey::Escape), None, true, false),
        "dead-key state must be cleared after cross-field cancel",
    );
}

#[test]
fn secure_field_non_field_blur_and_window_focus_loss_disable_ime_strictly() {
    #[derive(Default)]
    struct S {
        normal: TextEdit,
        secret: TextEdit,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let st = TextStyle::new(14.0, 400.0);
        col()
            .size(240.0, 180.0)
            .child(el().key("btn").size(160.0, 32.0).focusable(true))
            .child(
                text_input(&s.normal, st)
                    .key("normal")
                    .size(200.0, 32.0)
                    .on_edit(|s: &mut S| &mut s.normal),
            )
            .child(
                text_input(&s.secret, st)
                    .key("secret")
                    .secure()
                    .size(200.0, 32.0)
                    .on_edit(|s: &mut S| &mut s.secret),
            )
    }

    let mut normal = TextEdit::new("");
    normal.focused = true;
    let mut rt = Runtime::new(S { normal, ..Default::default() }, view, (240.0, 180.0), Env::default());
    rt.frame(0.0);
    let mut ime = ImeSync::default();
    assert_eq!(ime_sync_step(rt.core_mut(), &mut ime, true).set_allowed, Some(true));

    // Moving to a `.secure()` password field MUST disable IME and keep it disabled across frames
    // and window refocuses.
    let (px, py) = rt.find("secret").unwrap();
    rt.pointer_down(px, py);
    rt.pointer_up(px, py);
    rt.frame(0.0);
    let was = ime.is_enabled();
    let step = ime_sync_step(rt.core_mut(), &mut ime, true);
    assert_eq!(step.set_allowed, Some(false));
    assert!(!ime.is_enabled());
    assert!(ime_ops(was, step).into_iter().any(|op| op == ImeOp::SetAllowed(false)));

    // Steady frame & window blur/refocus on `.secure()` never re-enables IME.
    rt.frame(0.0);
    assert_eq!(ime_sync_step(rt.core_mut(), &mut ime, true).set_allowed, None);
    assert!(!ime.is_enabled());
    ime.clear();
    assert_eq!(ime_sync_step(rt.core_mut(), &mut ime, false).set_allowed, None);
    assert_eq!(ime_sync_step(rt.core_mut(), &mut ime, true).set_allowed, None);
    assert!(!ime.is_enabled());

    // Returning to an ordinary text field re-enables IME cleanly.
    let (nx, ny) = rt.find("normal").unwrap();
    rt.pointer_down(nx, ny);
    rt.pointer_up(nx, ny);
    rt.frame(0.0);
    let was = ime.is_enabled();
    let step = ime_sync_step(rt.core_mut(), &mut ime, true);
    assert_eq!(step.set_allowed, Some(true));
    assert!(ime.is_enabled());
    assert!(!ime_ops(was, step).into_iter().any(|op| op == ImeOp::SetAllowed(false)));

    // Non-field blur disables IME; refocusing re-enables without spurious SetAllowed(false).
    let (bx, by) = rt.find("btn").unwrap();
    rt.pointer_down(bx, by);
    rt.pointer_up(bx, by);
    rt.frame(0.0);
    assert_eq!(ime_sync_step(rt.core_mut(), &mut ime, true).set_allowed, Some(false));
    assert!(!ime.is_enabled());

    rt.pointer_down(nx, ny);
    rt.pointer_up(nx, ny);
    rt.frame(0.0);
    assert_eq!(ime_sync_step(rt.core_mut(), &mut ime, true).set_allowed, Some(true));
    assert!(ime.is_enabled());

    // Window focus loss disables IME; refocus restores it.
    assert_eq!(ime_sync_step(rt.core_mut(), &mut ime, false).set_allowed, Some(false));
    assert!(!ime.is_enabled());
    assert_eq!(ime_sync_step(rt.core_mut(), &mut ime, true).set_allowed, Some(true));
    assert!(ime.is_enabled());
}

#[test]
fn x11_preedit_start_before_first_nonempty_update_resets_on_field_switch_and_clears_on_end() {
    let (mut rt, mut ime) = two_field_runtime();

    // X11 ImeEvent::Start emits Preedit("", Some((0, 0))) before the first non-empty draw callback.
    let start = Ime::Preedit(String::new(), Some((0, 0)), Vec::new());
    let outcome = ime_event_core_for(rt.core_mut(), false, &mut ime, None, start.clone(), true);
    assert_eq!(outcome, ImeOutcome { redraw: false, sync_area: false });
    assert!(rt.core().edit.ime_empty_preedit);

    // An intermediate steady frame preserves the open Start session while focus stays on field 1.
    rt.frame(0.0);
    assert_eq!(
        ime_sync_step(rt.core_mut(), &mut ime, true),
        ImeStep { cancel: false, set_allowed: None, set_purpose: None, cursor_area: None },
    );
    assert!(rt.core().edit.ime_empty_preedit);

    // Switching fields right after Start (before any non-empty preedit text arrives) MUST emit the
    // full Cancel + SetAllowed(false -> true) reset so composition never carries into field 2.
    rt.update(|_, tx| tx.focus("second", false));
    rt.frame(0.0);
    assert!(rt.core().edit.ime_reset, "field switch after X11 Start must set ime_reset");
    assert!(!rt.core().edit.ime_empty_preedit);
    let was = ime.is_enabled();
    let step = ime_sync_step(rt.core_mut(), &mut ime, true);
    let second_area = step.cursor_area.expect("second cursor area");
    assert_eq!(
        ime_ops(was, step).into_iter().collect::<Vec<_>>(),
        vec![
            ImeOp::Cancel,
            ImeOp::SetAllowed(false),
            ImeOp::SetAllowed(true),
            ImeOp::SetCursorArea(second_area),
        ],
    );

    // Start followed immediately by End (Preedit("", None)) clears the session cleanly so a later
    // idle field switch does NOT toggle SetAllowed on desktop.
    let _ = ime_event_core_for(rt.core_mut(), false, &mut ime, None, start.clone(), true);
    assert!(rt.core().edit.ime_empty_preedit);
    let end = Ime::Preedit(String::new(), None, Vec::new());
    assert_eq!(
        ime_event_core_for(rt.core_mut(), false, &mut ime, None, end, true),
        ImeOutcome { redraw: false, sync_area: false },
    );
    assert!(!rt.core().edit.ime_empty_preedit);

    rt.update(|_, tx| tx.focus("first", false));
    rt.frame(0.0);
    let was = ime.is_enabled();
    let step = ime_sync_step(rt.core_mut(), &mut ime, true);
    let first_area = step.cursor_area.expect("first cursor area");
    if !cfg!(target_os = "android") {
        assert_eq!(
            ime_ops(was, step).into_iter().collect::<Vec<_>>(),
            vec![ImeOp::SetCursorArea(first_area)],
        );
    }

    // X11 Start + window blur (`keys_lost`) also sets `ime_reset` and clears `ime_empty_preedit`.
    let _ = ime_event_core_for(rt.core_mut(), false, &mut ime, None, start, true);
    assert!(rt.core().edit.ime_empty_preedit);
    rt.keys_lost();
    assert!(rt.core().edit.ime_reset, "keys_lost after X11 Start must set ime_reset");
    rt.frame(0.0);
    assert!(!rt.core().edit.ime_empty_preedit);
}

#[test]
fn wayland_empty_preedit_with_zero_cursor_clears_to_idle_without_redundant_ime_reset() {
    let (mut rt, mut ime) = two_field_runtime();

    // 1. Wayland preedit "ni" -> frame -> Wayland preedit-clearing `Preedit("", Some((0, 0)))`
    //    must clear composition cleanly to idle (never arm `ime_empty_preedit`), so a subsequent
    //    idle field switch does NOT set `ime_reset` or toggle `SetAllowed` on desktop.
    let preedit_ni = Ime::Preedit("ni".into(), Some((2, 2)), Vec::new());
    let clear_zero = Ime::Preedit(String::new(), Some((0, 0)), Vec::new());
    assert_eq!(
        ime_event_core(rt.core_mut(), false, &mut ime, None, preedit_ni.clone()),
        ImeOutcome { redraw: true, sync_area: false },
    );
    rt.frame(0.0);
    assert_eq!(rt.state.first.preedit(), Some(("ni", Some((2, 2)))));
    let _ = ime_sync_step(rt.core_mut(), &mut ime, true);

    assert_eq!(
        ime_event_core(rt.core_mut(), false, &mut ime, None, clear_zero.clone()),
        ImeOutcome { redraw: true, sync_area: false },
    );
    assert!(!rt.core().edit.ime_empty_preedit);
    rt.frame(0.0);
    assert_eq!(rt.state.first.preedit(), None);
    assert_eq!(rt.state.first.text, "");
    assert!(!rt.core().edit.ime_empty_preedit);
    let _ = ime_sync_step(rt.core_mut(), &mut ime, true);

    rt.update(|_, tx| tx.focus("second", false));
    rt.frame(0.0);
    if !cfg!(target_os = "android") {
        assert!(
            !rt.core().edit.ime_reset,
            "idle field switch after Wayland Preedit(\"\", Some((0, 0))) clear must not set ime_reset",
        );
    }
    let was = ime.is_enabled();
    let step = ime_sync_step(rt.core_mut(), &mut ime, true);
    let second_area = step.cursor_area.expect("second cursor area");
    if !cfg!(target_os = "android") {
        assert!(!step.cancel);
        assert_eq!(step.set_allowed, None);
        assert_eq!(
            ime_ops(was, step).into_iter().collect::<Vec<_>>(),
            vec![ImeOp::SetCursorArea(second_area)],
        );
    }

    // 2. Same-turn "ni" -> `Preedit("", Some((0, 0)))` without an intervening frame also clears
    //    cleanly to idle before a pointer field switch back to `first`.
    assert_eq!(
        ime_event_core(rt.core_mut(), false, &mut ime, None, preedit_ni.clone()),
        ImeOutcome { redraw: true, sync_area: false },
    );
    assert_eq!(
        ime_event_core(rt.core_mut(), false, &mut ime, None, clear_zero.clone()),
        ImeOutcome { redraw: true, sync_area: false },
    );
    assert!(!rt.core().edit.ime_empty_preedit);
    assert!(!rt.core().has_active_or_queued_ime_composition());
    rt.frame(0.0);
    assert_eq!(rt.state.second.preedit(), None);

    let (fx, fy) = rt.find("first").unwrap();
    rt.pointer_down(fx, fy);
    rt.pointer_up(fx, fy);
    rt.frame(0.0);
    let was = ime.is_enabled();
    let step = ime_sync_step(rt.core_mut(), &mut ime, true);
    let first_area = step.cursor_area.expect("first cursor area");
    if !cfg!(target_os = "android") {
        assert!(!step.cancel);
        assert_eq!(step.set_allowed, None);
        assert_eq!(
            ime_ops(was, step).into_iter().collect::<Vec<_>>(),
            vec![ImeOp::SetCursorArea(first_area)],
        );
    }

    // 3. Direct `ImeSync::note_ime` (layer-shell path): "ni" -> two `Preedit("", Some((0, 0)))`
    //    clears keep composing idle so a focus switch does not emit a redundant reset.
    ime.note_ime(&preedit_ni);
    ime.note_ime(&clear_zero);
    ime.note_ime(&clear_zero);
    rt.update(|_, tx| tx.focus("second", false));
    rt.frame(0.0);
    let step = ime_sync_step(rt.core_mut(), &mut ime, true);
    if !cfg!(target_os = "android") {
        assert!(!step.cancel);
        assert_eq!(step.set_allowed, None);
    }
}

#[test]
fn wayland_consecutive_empty_preedit_clears_stay_idle_while_x11_arms_start() {
    let (mut rt, mut ime) = two_field_runtime();
    let preedit_ni = Ime::Preedit("ni".into(), Some((2, 2)), Vec::new());
    let clear_zero = Ime::Preedit(String::new(), Some((0, 0)), Vec::new());

    // Wayland (non-X11): active preedit followed by two consecutive `Preedit("", Some((0, 0)))`
    // clears must clear on the first and stay idle on the second (never mistaking it for X11 Start).
    assert_eq!(
        ime_event_core(rt.core_mut(), false, &mut ime, None, preedit_ni),
        ImeOutcome { redraw: true, sync_area: false },
    );
    rt.frame(0.0);
    let _ = ime_sync_step(rt.core_mut(), &mut ime, true);
    assert_eq!(
        ime_event_core(rt.core_mut(), false, &mut ime, None, clear_zero.clone()),
        ImeOutcome { redraw: true, sync_area: false },
    );
    assert_eq!(
        ime_event_core(rt.core_mut(), false, &mut ime, None, clear_zero.clone()),
        ImeOutcome::default(),
    );
    assert!(!rt.core().edit.ime_empty_preedit);
    assert!(!rt.core().has_active_or_queued_ime_composition());
    rt.frame(0.0);
    let _ = ime_sync_step(rt.core_mut(), &mut ime, true);

    // Two consecutive Wayland `Preedit("", Some((0, 0)))` clears while already idle stay idle.
    for _ in 0..2 {
        assert_eq!(ime_event_core_for(rt.core_mut(), false, &mut ime, None, clear_zero.clone(), false), ImeOutcome::default());
    }
    // Direct `Runtime::ime(Preedit("", Some((0, 0))))` while idle stays idle queued and committed.
    rt.ime(clear_zero.clone());
    assert!(!rt.core().has_active_or_queued_ime_composition());
    rt.keys_lost();
    assert!(!rt.core().edit.ime_reset);
    rt.frame(0.0);
    assert!(!rt.core().edit.ime_empty_preedit && !rt.core().edit.ime_reset);

    // Idle field switch after the consecutive Wayland clears emits ZERO redundant `ime_reset`.
    rt.update(|_, tx| tx.focus("second", false));
    rt.frame(0.0);
    if !cfg!(target_os = "android") {
        assert!(!rt.core().edit.ime_reset, "consecutive Wayland clears must not set ime_reset");
    }
    let was = ime.is_enabled();
    let step = ime_sync_step(rt.core_mut(), &mut ime, true);
    let second_area = step.cursor_area.expect("second cursor area");
    if !cfg!(target_os = "android") {
        assert!(!step.cancel);
        assert_eq!(step.set_allowed, None);
        assert_eq!(
            ime_ops(was, step).into_iter().collect::<Vec<_>>(),
            vec![ImeOp::SetCursorArea(second_area)],
        );
    }

    // X11 `Preedit("", Some((0, 0)))` while idle still marks active compose and resets on switch.
    assert_eq!(
        ime_event_core_for(rt.core_mut(), false, &mut ime, None, clear_zero, true),
        ImeOutcome::default(),
    );
    assert!(rt.core().edit.ime_empty_preedit);
    assert!(rt.core().has_active_or_queued_ime_composition());
    rt.update(|_, tx| tx.focus("first", false));
    rt.frame(0.0);
    assert!(rt.core().edit.ime_reset, "X11 Start must set ime_reset on field switch");
    let was = ime.is_enabled();
    let step = ime_sync_step(rt.core_mut(), &mut ime, true);
    let first_area = step.cursor_area.expect("first cursor area");
    assert_eq!(
        ime_ops(was, step).into_iter().collect::<Vec<_>>(),
        vec![
            ImeOp::Cancel,
            ImeOp::SetAllowed(false),
            ImeOp::SetAllowed(true),
            ImeOp::SetCursorArea(first_area),
        ],
    );
}

#[test]
fn layer_shell_programmatic_field_switch_resets_native_compose_without_disabling_text_input() {
    #[derive(Default)]
    struct S {
        first: TextEdit,
        second: TextEdit,
        secret: TextEdit,
        swap_same_rect: bool,
        replacement: TextEdit,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let st = TextStyle::new(14.0, 400.0);
        let top = if s.swap_same_rect {
            text_input(&s.replacement, st)
                .key("replacement")
                .size(200.0, 32.0)
                .on_edit(|s: &mut S| &mut s.replacement)
        } else {
            text_input(&s.first, st)
                .key("first")
                .size(200.0, 32.0)
                .on_edit(|s: &mut S| &mut s.first)
        };
        col()
            .size(240.0, 180.0)
            .child(top)
            .child(
                text_input(&s.second, st)
                    .key("second")
                    .size(200.0, 32.0)
                    .on_edit(|s: &mut S| &mut s.second),
            )
            .child(
                text_input(&s.secret, st)
                    .key("secret")
                    .secure()
                    .size(200.0, 32.0)
                    .on_edit(|s: &mut S| &mut s.secret),
            )
            .child(el().key("btn_a").size(160.0, 24.0).focusable(true))
            .child(el().key("btn_b").size(160.0, 24.0).focusable(true))
    }

    let mut first = TextEdit::new("");
    first.focused = true;
    let mut rt = Runtime::new(S { first, ..Default::default() }, view, (240.0, 180.0), Env::default());
    rt.frame(0.0);

    let mut ime = ImeSync::default();
    let mut ti = text_input::State::default();
    let mut native_compose_active = false;
    let run_sync = |rt: &mut Runtime<S>,
                    ime: &mut ImeSync,
                    ti: &mut text_input::State,
                    compose_active: &mut bool|
     -> (ImeStep, Vec<Effect>) {
        let step = ime_sync_step_with_compose(rt.core_mut(), ime, true, *compose_active);
        let effects: Vec<_> = text_input::step(ti, Event::Sync(step)).into_iter().collect();
        if effects.contains(&Effect::ResetCompose) {
            *compose_active = false;
        }
        (step, effects)
    };

    // Enter zwp_text_input_v3 and enable on field 1.
    let _ = text_input::step(&mut ti, Event::Enter { ours: true });
    let (init_step, _) = run_sync(&mut rt, &mut ime, &mut ti, &mut native_compose_active);
    let first_rect = CursorRect::from_logical(init_step.cursor_area.expect("first area"));

    // 1. Native layer-shell compose is active (no winit dead-key event seen by ImeSync);
    //    programmatic field switch to `second` MUST emit Effect::ResetCompose + cursor update
    //    WITHOUT Disable/Enable on desktop.
    native_compose_active = true;
    rt.update(|_, tx| tx.focus("second", false));
    rt.frame(0.0);
    let (step, effects) = run_sync(&mut rt, &mut ime, &mut ti, &mut native_compose_active);
    let second_rect = CursorRect::from_logical(step.cursor_area.expect("second area"));
    assert!(step.cancel, "programmatic field switch with active native compose must set cancel");
    assert!(!native_compose_active, "Effect::ResetCompose must clear native compose state");
    if !cfg!(target_os = "android") {
        assert_eq!(step.set_allowed, None);
        assert_eq!(
            effects,
            vec![Effect::ResetCompose, Effect::SetCursorRectangle(second_rect), Effect::Commit],
        );
    }

    // 2. Idle programmatic field switch back to `first` (native_compose_active == false) emits
    //    only the cursor rectangle update (no ResetCompose, no Disable/Enable).
    rt.update(|_, tx| tx.focus("first", false));
    rt.frame(0.0);
    let (step, effects) = run_sync(&mut rt, &mut ime, &mut ti, &mut native_compose_active);
    if !cfg!(target_os = "android") {
        assert!(!step.cancel);
        assert_eq!(step.set_allowed, None);
        assert_eq!(effects, vec![Effect::SetCursorRectangle(first_rect), Effect::Commit]);
    }

    // 3. Programmatic unmount/remount at the SAME cursor coordinates while native compose is
    //    active emits ONLY Effect::ResetCompose (no empty Commit, no Disable/Enable).
    native_compose_active = true;
    rt.update(|s, _| {
        s.swap_same_rect = true;
        s.first.focused = false;
        s.replacement.focused = true;
    });
    rt.frame(0.0);
    let (step, effects) = run_sync(&mut rt, &mut ime, &mut ti, &mut native_compose_active);
    assert!(step.cancel);
    assert!(!native_compose_active);
    if !cfg!(target_os = "android") {
        assert_eq!(step.set_allowed, None);
        assert_eq!(effects, vec![Effect::ResetCompose]);
    }

    // 4. Programmatic switch to a `.secure()` password field while native compose is active
    //    resets compose AND disables text_input.
    native_compose_active = true;
    rt.update(|_, tx| tx.focus("secret", false));
    rt.frame(0.0);
    let (step, effects) = run_sync(&mut rt, &mut ime, &mut ti, &mut native_compose_active);
    assert!(step.cancel);
    assert_eq!(step.set_allowed, Some(false));
    assert!(!native_compose_active);
    assert_eq!(
        effects,
        vec![Effect::ResetCompose, Effect::Disable, Effect::Commit, Effect::Ime(Ime::Disabled)],
    );

    // 5. Programmatic focus move while EnteredDisabled (between non-input controls) with active
    //    native compose emits only Effect::ResetCompose.
    native_compose_active = true;
    rt.update(|_, tx| tx.focus("btn_a", false));
    rt.frame(0.0);
    let (step, effects) = run_sync(&mut rt, &mut ime, &mut ti, &mut native_compose_active);
    assert!(step.cancel);
    assert_eq!(step.set_allowed, None);
    assert_eq!(effects, vec![Effect::ResetCompose]);

    // 6. Programmatic focus move while Outside (before zwp_text_input_v3.enter) with active
    //    native compose still emits Effect::ResetCompose.
    let _ = text_input::step(&mut ti, Event::Leave { ours: true });
    native_compose_active = true;
    rt.update(|_, tx| tx.focus("btn_b", false));
    rt.frame(0.0);
    let (step, effects) = run_sync(&mut rt, &mut ime, &mut ti, &mut native_compose_active);
    assert!(step.cancel);
    assert_eq!(effects, vec![Effect::ResetCompose]);
}
