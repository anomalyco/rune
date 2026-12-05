use super::{ImeStep, ImeSync, ime_core, ime_sync_step, winit_ime_purpose};
use crate::{Cx, El, Env, Ime, ImePurpose, Runtime, TextEdit, TextStyle, col, el, text_input};

#[test]
fn ime_sync_publishes_terminal_purpose_once_and_restores_normal_on_field_focus() {
    #[derive(Default)]
    struct S {
        caret_x: f32,
        field: TextEdit,
        purpose: ImePurpose,
        show_caret: bool,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        col().size(240.0, 120.0)
            .child(
                text_input(&s.field, TextStyle::new(14.0, 400.0))
                    .key("field")
                    .label("Field")
                    .size(200.0, 32.0)
                    .on_edit(|s: &mut S| &mut s.field),
            )
            .children(s.show_caret.then(|| {
                el().key("caret")
                    .absolute(s.caret_x, 40.0)
                    .size(2.0, 18.0)
                    .ime_cursor()
                    .ime_purpose(s.purpose)
            }))
    }

    let mut rt = Runtime::new(
        S { caret_x: 16.0, purpose: ImePurpose::Terminal, show_caret: true, ..Default::default() },
        view,
        (240.0, 120.0),
        Env::default(),
    );
    rt.frame(0.0);

    let mut ime = ImeSync::default();
    let first = ime_sync_step(rt.core_mut(), &mut ime, true);
    assert_eq!(
        first,
        ImeStep {
            cancel: false,
            set_allowed: Some(true),
            set_purpose: Some(ImePurpose::Terminal),
            cursor_area: Some([16.0, 40.0, 2.0, 18.0]),
        }
    );

    // Unchanged subsequent frames do not resend set_ime_purpose or cursor area.
    rt.frame(0.0);
    assert_eq!(
        ime_sync_step(rt.core_mut(), &mut ime, true),
        ImeStep { cancel: false, set_allowed: None, set_purpose: None, cursor_area: None }
    );

    // Moving the terminal caret sends only the new cursor area, not set_ime_purpose.
    rt.update(|s, tx| { s.caret_x = 48.0; tx.instant(); });
    rt.frame(0.0);
    assert_eq!(
        ime_sync_step(rt.core_mut(), &mut ime, true),
        ImeStep {
            cancel: false,
            set_allowed: None,
            set_purpose: None,
            cursor_area: Some([48.0, 40.0, 2.0, 18.0]),
        }
    );

    // Focusing an ordinary text field while IME stays enabled restores Normal once.
    let (fx, fy) = rt.find("field").unwrap();
    rt.pointer_down(fx, fy);
    rt.pointer_up(fx, fy);
    rt.frame(0.0);
    let to_field = ime_sync_step(rt.core_mut(), &mut ime, true);
    assert_eq!(to_field.set_purpose, Some(ImePurpose::Normal));
    assert!(to_field.cursor_area.is_some());
    assert!(ime.is_enabled());

    // Subsequent unchanged frames on the ordinary field do not resend Normal.
    rt.frame(0.0);
    assert_eq!(
        ime_sync_step(rt.core_mut(), &mut ime, true),
        ImeStep { cancel: false, set_allowed: None, set_purpose: None, cursor_area: None }
    );

    // Returning focus to the terminal caret publishes Terminal again once.
    rt.update(|s, _| { s.field.focused = false; });
    rt.frame(0.0);
    let back = ime_sync_step(rt.core_mut(), &mut ime, true);
    assert_eq!(back.set_purpose, Some(ImePurpose::Terminal));
    assert_eq!(back.cursor_area, Some([48.0, 40.0, 2.0, 18.0]));
    assert!(ime.is_enabled());

    rt.frame(0.0);
    assert_eq!(
        ime_sync_step(rt.core_mut(), &mut ime, true),
        ImeStep { cancel: false, set_allowed: None, set_purpose: None, cursor_area: None }
    );
}

#[test]
fn ime_sync_switches_purpose_while_ime_stays_enabled_without_reset() {
    struct S {
        purpose: Option<ImePurpose>,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut caret = el().key("caret").absolute(20.0, 20.0).size(2.0, 18.0).ime_cursor();
        if let Some(p) = s.purpose {
            caret = caret.ime_purpose(p);
        }
        el().size(200.0, 100.0).child(caret)
    }

    // Ordinary ime_cursor() defaults to Normal and emits no redundant set_purpose on first enable.
    let mut rt = Runtime::new(S { purpose: None }, view, (200.0, 100.0), Env::default());
    rt.frame(0.0);
    let mut ime = ImeSync::default();
    assert_eq!(
        ime_sync_step(rt.core_mut(), &mut ime, true),
        ImeStep {
            cancel: false,
            set_allowed: Some(true),
            set_purpose: None,
            cursor_area: Some([20.0, 20.0, 2.0, 18.0]),
        }
    );

    // Switching Normal -> Terminal -> Password -> Normal while IME stays enabled without ime_reset.
    for next in [ImePurpose::Terminal, ImePurpose::Password, ImePurpose::Normal] {
        rt.update(|s, tx| { s.purpose = Some(next); tx.instant(); });
        rt.frame(0.0);
        assert_eq!(
            ime_sync_step(rt.core_mut(), &mut ime, true),
            ImeStep {
                cancel: false,
                set_allowed: None,
                set_purpose: Some(next),
                cursor_area: None,
            }
        );
        rt.frame(0.0);
        assert_eq!(
            ime_sync_step(rt.core_mut(), &mut ime, true),
            ImeStep { cancel: false, set_allowed: None, set_purpose: None, cursor_area: None }
        );
    }
}

#[test]
fn ime_sync_clear_resyncs_purpose_after_terminal_and_keeps_composition_working() {
    struct S {
        purpose: ImePurpose,
        heard: Vec<Ime>,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        el().size(200.0, 100.0).child(
            el().key("caret")
                .absolute(10.0, 12.0)
                .size(2.0, 18.0)
                .ime_cursor()
                .ime_purpose(s.purpose),
        )
    }
    let mut rt = Runtime::new(
        S { purpose: ImePurpose::Terminal, heard: Vec::new() },
        view,
        (200.0, 100.0),
        Env::default(),
    );
    rt.hooks.on_ime = Some(|s, ime, _| { s.heard.push(ime.clone()); true });
    rt.frame(0.0);

    let mut ime = ImeSync::default();
    let step = ime_sync_step(rt.core_mut(), &mut ime, true);
    assert_eq!(step.set_purpose, Some(ImePurpose::Terminal));

    // IME composition (Preedit + Commit) works normally while Terminal purpose is active and
    // does not re-emit set_purpose.
    ime_core(rt.core_mut(), None, Ime::Preedit("に".into(), Some((0, 3)), Vec::new()));
    ime_core(rt.core_mut(), None, Ime::Commit("日".into()));
    rt.frame(0.0);
    assert_eq!(
        ime_sync_step(rt.core_mut(), &mut ime, true),
        ImeStep { cancel: false, set_allowed: None, set_purpose: None, cursor_area: None }
    );
    assert_eq!(
        rt.state.heard,
        vec![
            Ime::Preedit("に".into(), Some((0, 3)), Vec::new()),
            Ime::Commit("日".into()),
        ]
    );

    // Blur/recreation clear() after Terminal invalidates the cached purpose so returning to Normal
    // explicitly restores Normal on the window.
    ime.clear();
    rt.update(|s, tx| { s.purpose = ImePurpose::Normal; tx.instant(); });
    rt.frame(0.0);
    let after_clear = ime_sync_step(rt.core_mut(), &mut ime, true);
    assert_eq!(after_clear.set_allowed, Some(true));
    assert_eq!(after_clear.set_purpose, Some(ImePurpose::Normal));

    // Clear() when the cached purpose is already Normal avoids a redundant Normal send on refocus.
    ime.clear();
    let refocus_normal = ime_sync_step(rt.core_mut(), &mut ime, true);
    assert_eq!(refocus_normal.set_allowed, Some(true));
    assert_eq!(refocus_normal.set_purpose, None);
}

#[test]
fn winit_ime_purpose_maps_all_variants() {
    assert_eq!(winit_ime_purpose(ImePurpose::Normal), winit::window::ImePurpose::Normal);
    assert_eq!(winit_ime_purpose(ImePurpose::Password), winit::window::ImePurpose::Password);
    assert_eq!(winit_ime_purpose(ImePurpose::Terminal), winit::window::ImePurpose::Terminal);
}

#[test]
fn ime_ops_skips_redundant_disable_on_initial_enable_and_toggles_only_when_resetting_active_session() {
    use super::{ImeOp, ime_ops};

    let area = [12.0, 24.0, 2.0, 18.0];

    // Cold start or post-blur enable (Disabled -> Enabled), even with ime_reset set:
    // must NOT emit a spurious SetAllowed(false) before SetAllowed(true).
    let initial: Vec<_> = ime_ops(
        false,
        ImeStep {
            cancel: true,
            set_allowed: Some(true),
            set_purpose: Some(ImePurpose::Terminal),
            cursor_area: Some(area),
        },
    )
    .into_iter()
    .collect();
    assert_eq!(
        initial,
        vec![
            ImeOp::Cancel,
            ImeOp::SetPurpose(ImePurpose::Terminal),
            ImeOp::SetAllowed(true),
            ImeOp::SetCursorArea(area),
        ],
    );

    // Ordinary Disabled -> Enabled without reset emits SetAllowed(true) + cursor area only.
    let enable: Vec<_> = ime_ops(
        false,
        ImeStep {
            cancel: false,
            set_allowed: Some(true),
            set_purpose: None,
            cursor_area: Some(area),
        },
    )
    .into_iter()
    .collect();
    assert_eq!(enable, vec![ImeOp::SetAllowed(true), ImeOp::SetCursorArea(area)]);

    // Switching between editable fields (Enabled -> Enabled with ime_reset):
    // must still toggle SetAllowed(false) -> SetAllowed(true) to drop prior composition.
    let reset_active: Vec<_> = ime_ops(
        true,
        ImeStep {
            cancel: true,
            set_allowed: Some(true),
            set_purpose: Some(ImePurpose::Normal),
            cursor_area: Some(area),
        },
    )
    .into_iter()
    .collect();
    assert_eq!(
        reset_active,
        vec![
            ImeOp::Cancel,
            ImeOp::SetAllowed(false),
            ImeOp::SetPurpose(ImePurpose::Normal),
            ImeOp::SetAllowed(true),
            ImeOp::SetCursorArea(area),
        ],
    );

    // Disabling IME (Enabled -> Disabled) emits only SetAllowed(false).
    let disable: Vec<_> = ime_ops(
        true,
        ImeStep {
            cancel: false,
            set_allowed: Some(false),
            set_purpose: None,
            cursor_area: None,
        },
    )
    .into_iter()
    .collect();
    assert_eq!(disable, vec![ImeOp::SetAllowed(false)]);
}

#[test]
fn ime_sync_enables_immediately_on_window_refocus_even_while_runtime_is_stale() {
    use super::{ImeOp, ime_ops};

    let mut edit = TextEdit::new("");
    edit.focused = true;
    let mut rt = Runtime::new(
        edit,
        |s: &TextEdit, _: &mut Cx<TextEdit>| {
            text_input(s, TextStyle::new(14.0, 400.0))
                .key("field")
                .label("Field")
                .size(200.0, 32.0)
                .on_edit(|s: &mut TextEdit| s)
        },
        (240.0, 100.0),
        Env::default(),
    );
    rt.frame(0.0);

    let mut ime = ImeSync::default();
    let was_enabled = ime.is_enabled();
    let first = ime_sync_step(rt.core_mut(), &mut ime, true);
    let first_ops: Vec<_> = ime_ops(was_enabled, first).into_iter().collect();
    assert!(
        !first_ops.contains(&ImeOp::SetAllowed(false))
            && first_ops.contains(&ImeOp::SetAllowed(true))
            && first_ops.iter().any(|op| matches!(op, ImeOp::SetCursorArea(_))),
        "initial enable must emit SetAllowed(true) + SetCursorArea without SetAllowed(false): {first_ops:?}",
    );

    // Window loses focus: host clears ImeSync and disables IME.
    rt.window_focus(false);
    ime.clear();
    assert!(!ime.is_enabled());

    // Window regains focus: window_focus(true) marks the runtime stale to repaint the caret,
    // yet sync_ime runs immediately without waiting for the next redraw and without a spurious
    // disable toggle.
    rt.window_focus(true);
    assert!(rt.core().stale(), "window_focus(true) marks a focused field dirty for caret repaint");
    let was_enabled = ime.is_enabled();
    let refocus_step = ime_sync_step(rt.core_mut(), &mut ime, true);
    let refocus_ops: Vec<_> = ime_ops(was_enabled, refocus_step).into_iter().collect();
    assert!(
        !refocus_ops.contains(&ImeOp::SetAllowed(false))
            && refocus_ops.contains(&ImeOp::SetAllowed(true))
            && refocus_ops.iter().any(|op| matches!(op, ImeOp::SetCursorArea(_))),
        "refocus must immediately re-enable IME without waiting for redraw or spurious disable: {refocus_ops:?}",
    );
    assert!(ime.is_enabled());

    // The redraw that follows sees IME already synced and emits no redundant ops.
    rt.frame(0.0);
    let after_redraw = ime_sync_step(rt.core_mut(), &mut ime, true);
    assert!(ime_ops(ime.is_enabled(), after_redraw).is_empty());
}

/// Structural seam guard for #2946: vendored winit's X11 backend must drain queued `ImeRequest`s
/// before `XFilterEvent` and after `Resumed`/`RedrawRequested`/`AboutToWait`, restore
/// `XSetICFocus` + flush Xlib when recreating an XIC for a focused window, and record the patch
/// in `vendor/winit.patch`.
#[test]
fn vendored_winit_x11_ime_drains_before_key_filter_and_refocuses_replacement_xic() {
    let ep_rs = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../vendor/winit/src/platform_impl/linux/x11/event_processor.rs"
    ))
    .expect("read vendor/winit x11/event_processor.rs");
    let process_event_body = ep_rs
        .split("pub fn process_event")
        .nth(1)
        .and_then(|s| s.split("fn filter_event").next())
        .expect("process_event body");
    let pre_drain = process_event_body.find("self.drain_ime(&mut callback);").expect("pre-event drain_ime");
    let process_xevent = process_event_body.find("self.process_xevent(xev, &mut callback);").expect("process_xevent");
    let post_drain = process_event_body.rfind("self.drain_ime(&mut callback);").expect("post-event drain_ime");
    assert!(
        pre_drain < process_xevent && process_xevent < post_drain,
        "process_event must drain IME requests both before and after process_xevent",
    );

    let x11_mod_rs = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../vendor/winit/src/platform_impl/linux/x11/mod.rs"
    ))
    .expect("read vendor/winit x11/mod.rs");
    assert!(
        x11_mod_rs.contains("self.event_processor.has_pending_ime_events()"),
        "X11 EventLoop::has_pending must include buffered IME events",
    );
    let single_iter = x11_mod_rs
        .split("fn single_iteration")
        .nth(1)
        .and_then(|s| s.split("fn drain_ime").next())
        .expect("single_iteration body");
    let redraw_pos = single_iter.find("WindowEvent::RedrawRequested").expect("RedrawRequested");
    let drain_after_redraw = single_iter.rfind("self.drain_ime(callback);").expect("drain_ime after redraw");
    let about_to_wait = single_iter.find("Event::AboutToWait").expect("AboutToWait");
    let post_atw = single_iter.find("self.event_processor.process_ime_requests();").expect("post-AboutToWait process_ime_requests");
    assert!(
        redraw_pos < drain_after_redraw && drain_after_redraw < about_to_wait && about_to_wait < post_atw,
        "single_iteration must drain IME after RedrawRequested before AboutToWait and flush after AboutToWait",
    );

    let ime_mod_rs = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../vendor/winit/src/platform_impl/linux/x11/ime/mod.rs"
    ))
    .expect("read vendor/winit x11/ime/mod.rs");
    let set_allowed_body = ime_mod_rs
        .split("pub fn set_ime_allowed")
        .nth(1)
        .and_then(|s| s.split("pub fn is_ime_allowed").next())
        .expect("set_ime_allowed body");
    assert!(
        set_allowed_body.contains("self.inner.focused_windows.contains(&window)")
            && set_allowed_body.contains("self.focus(window)")
            && set_allowed_body.contains("flush_requests()"),
        "X11 Ime::set_ime_allowed must refocus replacement XIC and flush Xlib requests",
    );

    let keys_rs = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/src/window/host/events/window/keys.rs"
    ))
    .expect("read window/host/events/window/keys.rs");
    let on_focus_body = keys_rs
        .split("pub(super) fn on_focus(")
        .nth(1)
        .and_then(|s| s.split("pub(super) fn on_keyboard_input(").next())
        .expect("on_focus body");
    assert!(
        on_focus_body.contains("host_events::sync_ime(&l.window, rt, &mut self.ime, true);")
            && !on_focus_body.contains("rt.edit.ime_reset = true;"),
        "Host::on_focus(true) must sync IME immediately without deferring behind rt.stale()",
    );

    let patch = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../vendor/winit.patch"
    ))
    .expect("read vendor/winit.patch");
    assert!(
        patch.contains("focused_windows: HashSet<ffi::Window>")
            && patch.contains("pub fn process_ime_requests(&mut self)")
            && patch.contains("self.event_processor.has_pending_ime_events()"),
        "vendor/winit.patch must record the X11 XIM request-drain and focus-restoration fix",
    );
}

#[test]
fn should_take_select_waits_for_non_empty_preedit_or_commit() {
    use super::should_take_select;
    use winit::event::Ime as WIme;

    assert!(!should_take_select(&WIme::Enabled));
    assert!(!should_take_select(&WIme::Disabled));
    assert!(!should_take_select(&WIme::Preedit(String::new(), None)));
    assert!(!should_take_select(&WIme::Commit(String::new())));
    assert!(should_take_select(&WIme::Preedit("に".into(), Some((0, 3)))));
    assert!(should_take_select(&WIme::Commit("👍".into())));

    // Clearing Preedit("", None) ahead of Commit leaves a pending replacement range for the
    // Commit itself so TextEdit transitions Composing -> Idle before applying Ime::Select.
    let mut edit = TextEdit::new("cafe");
    edit.focused = true;
    edit.set_caret(4);
    let mut rt = Runtime::new(
        edit,
        |s: &TextEdit, _: &mut Cx<TextEdit>| {
            text_input(s, TextStyle::new(14.0, 400.0))
                .key("field")
                .label("Field")
                .size(200.0, 32.0)
                .on_edit(|s: &mut TextEdit| s)
        },
        (240.0, 80.0),
        Env::default(),
    );
    rt.frame(0.0);

    ime_core(rt.core_mut(), None, Ime::Preedit("´".into(), Some((0, 2)), Vec::new()));
    rt.frame(0.0);
    let mut pending_select = Some(3..4); // "e" in "cafe"
    let clear = WIme::Preedit(String::new(), None);
    let clear_select = should_take_select(&clear).then(|| pending_select.take()).flatten();
    ime_core(rt.core_mut(), clear_select, Ime::Preedit(String::new(), None, Vec::new()));
    assert_eq!(pending_select, Some(3..4), "clearing preedit must not consume replacement range");

    let commit = WIme::Commit("é".into());
    let commit_select = should_take_select(&commit).then(|| pending_select.take()).flatten();
    ime_core(rt.core_mut(), commit_select, Ime::Commit("é".into()));
    rt.frame(0.0);
    assert_eq!(rt.state.text, "café");
    assert_eq!(pending_select, None);
}

const FOCUS_MOVE_ALWAYS_RESETS_IME: bool = cfg!(any(
    target_os = "android",
    all(unix, not(target_os = "macos"), not(target_os = "ios")),
));

#[test]
fn ime_sync_disabled_to_disabled_emits_zero_ops_without_dead_key_and_cancels_pending_dead_key() {
    use super::{ImeOp, ime_ops};
    use winit::keyboard::{Key as WKey, NamedKey};

    // Direct step + ime_ops guard: Disabled -> Disabled with reset == true and no pending dead
    // key emits nothing.
    let mut ime = ImeSync::default();
    let step = ime.step(true, None, ImePurpose::Normal, false, true, 1.0);
    assert_eq!(
        step,
        ImeStep { cancel: false, set_allowed: None, set_purpose: None, cursor_area: None },
    );
    assert!(ime_ops(false, step).is_empty());

    // Direct step + ime_ops guard: Disabled -> Disabled WITH a pending dead key emits Cancel
    // (no SetAllowed(false)) so Linux/XKB resets its compose state alongside `ime.dead_key`.
    let _ = ime.step_dead_key_parts(&WKey::Dead(Some('\'')), None, true, false);
    let step = ime.step(true, None, ImePurpose::Normal, false, true, 1.0);
    assert_eq!(
        step,
        ImeStep { cancel: true, set_allowed: None, set_purpose: None, cursor_area: None },
    );
    assert_eq!(ime_ops(false, step).into_iter().collect::<Vec<_>>(), vec![ImeOp::Cancel]);
    assert!(!ime.step_dead_key_parts(&WKey::Named(NamedKey::Escape), None, true, false));

    // Direct ime_ops defensive guard: drops redundant SetAllowed(false) while keeping Cancel.
    assert!(
        ime_ops(
            false,
            ImeStep { cancel: false, set_allowed: Some(false), set_purpose: None, cursor_area: None },
        )
        .is_empty()
    );
    assert_eq!(
        ime_ops(
            false,
            ImeStep { cancel: true, set_allowed: Some(false), set_purpose: None, cursor_area: None },
        )
        .into_iter()
        .collect::<Vec<_>>(),
        vec![ImeOp::Cancel],
    );
    assert_eq!(
        ime_ops(
            false,
            ImeStep { cancel: true, set_allowed: None, set_purpose: None, cursor_area: None },
        )
        .into_iter()
        .collect::<Vec<_>>(),
        vec![ImeOp::Cancel],
    );

    // End-to-end: moving focus between non-input controls emits 0 ops when no dead key is pending
    // (even on Linux/Android where FocusEffect::Moved sets ime_reset = true).
    let mut rt = Runtime::new(
        (),
        |_: &(), _: &mut Cx<()>| {
            col()
                .size(200.0, 120.0)
                .child(el().key("a").size(160.0, 40.0).focusable(true))
                .child(el().key("b").size(160.0, 40.0).focusable(true))
        },
        (200.0, 120.0),
        Env::default(),
    );
    rt.frame(0.0);

    // Cold-start reset while staying Disabled is consumed and emits 0 ops.
    rt.core_mut().edit.ime_reset = true;
    let cold = ime_sync_step(rt.core_mut(), &mut ime, true);
    assert_eq!(cold, ImeStep { cancel: false, set_allowed: None, set_purpose: None, cursor_area: None });
    assert!(ime_ops(false, cold).is_empty());
    assert!(!rt.core().edit.ime_reset);

    for key in ["a", "b", "a"] {
        let (x, y) = rt.find(key).unwrap();
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.0);
        let was_enabled = ime.is_enabled();
        let s = ime_sync_step(rt.core_mut(), &mut ime, true);
        assert!(!was_enabled && !ime.is_enabled());
        assert_eq!(s, ImeStep { cancel: false, set_allowed: None, set_purpose: None, cursor_area: None });
        assert!(ime_ops(was_enabled, s).is_empty(), "Disabled -> Disabled click on {key} emitted ops");
    }

    // End-to-end Disabled -> Disabled focus move WITH a pending dead key emits [ImeOp::Cancel]
    // and clears local dead-key tracking so subsequent Escape is not swallowed.
    let _ = ime.step_dead_key_parts(&WKey::Dead(Some('\'')), None, true, false);
    let (bx, by) = rt.find("b").unwrap();
    rt.pointer_down(bx, by);
    rt.pointer_up(bx, by);
    rt.frame(0.0);
    let was_enabled = ime.is_enabled();
    let s = ime_sync_step(rt.core_mut(), &mut ime, true);
    assert!(!was_enabled && !ime.is_enabled());
    assert_eq!(s, ImeStep { cancel: true, set_allowed: None, set_purpose: None, cursor_area: None });
    assert_eq!(ime_ops(was_enabled, s).into_iter().collect::<Vec<_>>(), vec![ImeOp::Cancel]);
    assert!(!ime.step_dead_key_parts(&WKey::Named(NamedKey::Escape), None, true, false));
}

#[test]
fn ime_sync_enabled_to_enabled_skips_cancel_without_preedit_and_resets_with_preedit() {
    use super::{ImeOp, ime_ops};

    #[derive(Default)]
    struct S {
        first: TextEdit,
        second: TextEdit,
        swap_to_replacement: bool,
        replacement: TextEdit,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let st = TextStyle::new(14.0, 400.0);
        let top = if s.swap_to_replacement {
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
            .size(240.0, 200.0)
            .child(el().key("btn").size(160.0, 32.0).focusable(true))
            .child(top)
            .child(
                text_input(&s.second, st)
                    .key("second")
                    .size(200.0, 32.0)
                    .on_edit(|s: &mut S| &mut s.second),
            )
    }

    let mut rt = Runtime::new(S::default(), view, (240.0, 200.0), Env::default());
    rt.frame(0.0);
    let mut ime = ImeSync::default();

    // 1. Focus first field (Disabled -> Enabled).
    let (fx, fy) = rt.find("first").unwrap();
    rt.pointer_down(fx, fy);
    rt.pointer_up(fx, fy);
    rt.frame(0.0);
    let was = ime.is_enabled();
    let step = ime_sync_step(rt.core_mut(), &mut ime, true);
    let ops: Vec<_> = ime_ops(was, step).into_iter().collect();
    assert!(!ops.contains(&ImeOp::SetAllowed(false)));
    assert!(ops.contains(&ImeOp::SetAllowed(true)));
    assert_eq!(ops.contains(&ImeOp::Cancel), FOCUS_MOVE_ALWAYS_RESETS_IME);
    let first_area = step.cursor_area.expect("first field cursor area");

    // 2. Enabled -> Enabled without preedit: Windows/macOS skip Cancel and SetAllowed toggle;
    // Linux/Wayland (zwp_text_input_v3) and Android preserve the full disable/enable reset.
    let (sx, sy) = rt.find("second").unwrap();
    rt.pointer_down(sx, sy);
    rt.pointer_up(sx, sy);
    rt.frame(0.0);
    let was = ime.is_enabled();
    let step = ime_sync_step(rt.core_mut(), &mut ime, true);
    let ops: Vec<_> = ime_ops(was, step).into_iter().collect();
    let second_area = step.cursor_area.expect("second field cursor area");
    assert_ne!(first_area, second_area);
    if FOCUS_MOVE_ALWAYS_RESETS_IME {
        assert_eq!(
            ops,
            vec![
                ImeOp::Cancel,
                ImeOp::SetAllowed(false),
                ImeOp::SetAllowed(true),
                ImeOp::SetCursorArea(second_area),
            ],
        );
    } else {
        assert_eq!(ops, vec![ImeOp::SetCursorArea(second_area)]);
        assert!(!step.cancel);
        assert_eq!(step.set_allowed, None);
    }

    // 3. Enabled -> Enabled WITH active preedit: preserves full Cancel + SetAllowed(false -> true) + area.
    ime_core(rt.core_mut(), None, Ime::Preedit("に".into(), Some((0, 3)), Vec::new()));
    rt.frame(0.0);
    let _ = ime_sync_step(rt.core_mut(), &mut ime, true);

    rt.pointer_down(fx, fy);
    rt.pointer_up(fx, fy);
    rt.frame(0.0);
    assert_eq!(rt.state.second.text, "に", "departing preedit is committed");
    assert_eq!(rt.state.second.preedit(), None);
    let was = ime.is_enabled();
    let step = ime_sync_step(rt.core_mut(), &mut ime, true);
    let ops: Vec<_> = ime_ops(was, step).into_iter().collect();
    assert_eq!(
        ops,
        vec![
            ImeOp::Cancel,
            ImeOp::SetAllowed(false),
            ImeOp::SetAllowed(true),
            ImeOp::SetCursorArea(first_area),
        ],
    );

    // 4. Unmounting a composing field into a replacement field at the SAME coordinates still resets IME.
    ime_core(rt.core_mut(), None, Ime::Preedit("か".into(), Some((0, 3)), Vec::new()));
    rt.frame(0.0);
    let _ = ime_sync_step(rt.core_mut(), &mut ime, true);

    rt.update(|s, _| {
        s.swap_to_replacement = true;
        s.replacement.focused = true;
    });
    rt.frame(0.0);
    let was = ime.is_enabled();
    let step = ime_sync_step(rt.core_mut(), &mut ime, true);
    let ops: Vec<_> = ime_ops(was, step).into_iter().collect();
    assert_eq!(
        ops,
        vec![
            ImeOp::Cancel,
            ImeOp::SetAllowed(false),
            ImeOp::SetAllowed(true),
            ImeOp::SetCursorArea(first_area),
        ],
    );

    // 5. Unmounting an IDLE field into another field at the same coordinates.
    rt.update(|s, _| {
        s.swap_to_replacement = false;
        s.replacement.focused = false;
        s.first = TextEdit::default();
        s.first.focused = true;
    });
    rt.frame(0.0);
    let was = ime.is_enabled();
    let step = ime_sync_step(rt.core_mut(), &mut ime, true);
    if FOCUS_MOVE_ALWAYS_RESETS_IME {
        assert_eq!(
            ime_ops(was, step).into_iter().collect::<Vec<_>>(),
            vec![
                ImeOp::Cancel,
                ImeOp::SetAllowed(false),
                ImeOp::SetAllowed(true),
                ImeOp::SetCursorArea(first_area),
            ],
        );
    } else {
        assert_eq!(step, ImeStep { cancel: false, set_allowed: None, set_purpose: None, cursor_area: None });
        assert!(ime_ops(was, step).is_empty());
    }

    // 6. Enabled -> Disabled WITHOUT preedit.
    let (bx, by) = rt.find("btn").unwrap();
    rt.pointer_down(bx, by);
    rt.pointer_up(bx, by);
    rt.frame(0.0);
    let was = ime.is_enabled();
    let step = ime_sync_step(rt.core_mut(), &mut ime, true);
    let expected_disable = if FOCUS_MOVE_ALWAYS_RESETS_IME {
        vec![ImeOp::Cancel, ImeOp::SetAllowed(false)]
    } else {
        vec![ImeOp::SetAllowed(false)]
    };
    assert_eq!(ime_ops(was, step).into_iter().collect::<Vec<_>>(), expected_disable);
    assert!(!ime.is_enabled());

    // 7. Enabled -> Disabled WITH active preedit commits text and emits Cancel + SetAllowed(false).
    rt.pointer_down(fx, fy);
    rt.pointer_up(fx, fy);
    rt.frame(0.0);
    let _ = ime_sync_step(rt.core_mut(), &mut ime, true);
    ime_core(rt.core_mut(), None, Ime::Preedit("ほ".into(), Some((0, 3)), Vec::new()));
    rt.frame(0.0);
    let _ = ime_sync_step(rt.core_mut(), &mut ime, true);

    rt.pointer_down(bx, by);
    rt.pointer_up(bx, by);
    rt.frame(0.0);
    assert_eq!(rt.state.first.text, "ほ");
    assert_eq!(rt.state.first.preedit(), None);
    let was = ime.is_enabled();
    let step = ime_sync_step(rt.core_mut(), &mut ime, true);
    assert_eq!(
        ime_ops(was, step).into_iter().collect::<Vec<_>>(),
        vec![ImeOp::Cancel, ImeOp::SetAllowed(false)],
    );
    assert!(!ime.is_enabled());
}

#[test]
fn ime_sync_enabled_to_enabled_updates_purpose_without_toggle_when_idle_and_cancels_app_preedit() {
    use super::{ImeOp, ime_ops};

    struct S {
        field: TextEdit,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        col()
            .size(240.0, 120.0)
            .child(
                text_input(&s.field, TextStyle::new(14.0, 400.0))
                    .key("field")
                    .size(200.0, 32.0)
                    .on_edit(|s: &mut S| &mut s.field),
            )
            .child(
                el().key("caret")
                    .absolute(16.0, 60.0)
                    .size(2.0, 18.0)
                    .ime_cursor()
                    .ime_purpose(ImePurpose::Terminal),
            )
    }

    let mut rt = Runtime::new(
        S { field: TextEdit::default() },
        view,
        (240.0, 120.0),
        Env::default(),
    );
    rt.hooks.on_ime = Some(|_, _, _| true);
    rt.frame(0.0);

    let mut ime = ImeSync::default();
    let first = ime_sync_step(rt.core_mut(), &mut ime, true);
    assert_eq!(first.set_purpose, Some(ImePurpose::Terminal));

    // Idle Terminal ime_cursor -> Normal text_input: updates purpose + cursor area (no toggle on Windows/macOS).
    let (fx, fy) = rt.find("field").unwrap();
    rt.pointer_down(fx, fy);
    rt.pointer_up(fx, fy);
    rt.frame(0.0);
    let was = ime.is_enabled();
    let to_field = ime_sync_step(rt.core_mut(), &mut ime, true);
    let field_area = to_field.cursor_area.expect("field cursor area");
    let expected_to_field = if FOCUS_MOVE_ALWAYS_RESETS_IME {
        vec![
            ImeOp::Cancel,
            ImeOp::SetAllowed(false),
            ImeOp::SetPurpose(ImePurpose::Normal),
            ImeOp::SetAllowed(true),
            ImeOp::SetCursorArea(field_area),
        ]
    } else {
        vec![ImeOp::SetPurpose(ImePurpose::Normal), ImeOp::SetCursorArea(field_area)]
    };
    assert_eq!(ime_ops(was, to_field).into_iter().collect::<Vec<_>>(), expected_to_field);

    // Return to idle Terminal ime_cursor.
    rt.update(|s, _| { s.field.focused = false; });
    rt.frame(0.0);
    let was = ime.is_enabled();
    let back = ime_sync_step(rt.core_mut(), &mut ime, true);
    let expected_back = if FOCUS_MOVE_ALWAYS_RESETS_IME {
        vec![
            ImeOp::Cancel,
            ImeOp::SetAllowed(false),
            ImeOp::SetPurpose(ImePurpose::Terminal),
            ImeOp::SetAllowed(true),
            ImeOp::SetCursorArea([16.0, 60.0, 2.0, 18.0]),
        ]
    } else {
        vec![
            ImeOp::SetPurpose(ImePurpose::Terminal),
            ImeOp::SetCursorArea([16.0, 60.0, 2.0, 18.0]),
        ]
    };
    assert_eq!(ime_ops(was, back).into_iter().collect::<Vec<_>>(), expected_back);

    // App-owned ime_cursor WITH active preedit -> text_input: preserves full Cancel + reset toggle everywhere.
    ime_core(rt.core_mut(), None, Ime::Preedit("に".into(), Some((0, 3)), Vec::new()));
    rt.frame(0.0);
    rt.pointer_down(fx, fy);
    rt.pointer_up(fx, fy);
    rt.frame(0.0);
    let was = ime.is_enabled();
    let step = ime_sync_step(rt.core_mut(), &mut ime, true);
    assert_eq!(
        ime_ops(was, step).into_iter().collect::<Vec<_>>(),
        vec![
            ImeOp::Cancel,
            ImeOp::SetAllowed(false),
            ImeOp::SetPurpose(ImePurpose::Normal),
            ImeOp::SetAllowed(true),
            ImeOp::SetCursorArea(field_area),
        ],
    );
}

#[test]
fn ime_sync_note_ime_tracks_same_turn_preedit_and_commit_across_focus_moves() {
    use super::{ImeOp, ime_ops};

    #[derive(Default)]
    struct S {
        first: TextEdit,
        second: TextEdit,
        swap: bool,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let st = TextStyle::new(14.0, 400.0);
        if s.swap {
            text_input(&s.second, st)
                .key("second")
                .size(200.0, 32.0)
                .on_edit(|s: &mut S| &mut s.second)
        } else {
            text_input(&s.first, st)
                .key("first")
                .size(200.0, 32.0)
                .on_edit(|s: &mut S| &mut s.first)
        }
    }

    let mut first = TextEdit::default();
    first.focused = true;
    let mut rt = Runtime::new(S { first, ..Default::default() }, view, (240.0, 80.0), Env::default());
    rt.frame(0.0);
    let mut ime = ImeSync::default();
    let area = ime_sync_step(rt.core_mut(), &mut ime, true).cursor_area.expect("initial cursor area");

    // Same-turn Preedit (no intervening ime_sync_step) + unmount: note_ime forces Cancel + reset
    // even when rt.edit.ime_reset is clear.
    ime.note_ime(&Ime::Preedit("に".into(), Some((0, 3)), Vec::new()));
    rt.update(|s, _| { s.swap = true; s.second.focused = true; });
    rt.frame(0.0);
    rt.core_mut().edit.ime_reset = false;
    let was = ime.is_enabled();
    let step = ime_sync_step(rt.core_mut(), &mut ime, true);
    assert_eq!(
        ime_ops(was, step).into_iter().collect::<Vec<_>>(),
        vec![
            ImeOp::Cancel,
            ImeOp::SetAllowed(false),
            ImeOp::SetAllowed(true),
            ImeOp::SetCursorArea(area),
        ],
    );

    // Same-turn Preedit cleared by Commit, empty Preedit, or Disabled resets composing back to false.
    for clear_ev in [
        Ime::Commit("日".into()),
        Ime::Preedit(String::new(), None, Vec::new()),
        Ime::Disabled,
    ] {
        ime.note_ime(&Ime::Preedit("に".into(), Some((0, 3)), Vec::new()));
        ime.note_ime(&clear_ev);
        rt.update(|s, _| {
            s.swap = !s.swap;
            s.first.focused = !s.swap;
            s.second.focused = s.swap;
        });
        rt.frame(0.0);
        rt.core_mut().edit.ime_reset = false;
        let was = ime.is_enabled();
        let step = ime_sync_step(rt.core_mut(), &mut ime, true);
        assert_eq!(
            step,
            ImeStep { cancel: false, set_allowed: None, set_purpose: None, cursor_area: None },
            "expected cleared composition after {clear_ev:?}",
        );
        assert!(ime_ops(was, step).is_empty());
    }
}
