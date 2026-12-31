//! Host-side unit tests for Android [`PendingImeSync`] coalescing and selection delivery alongside
//! non-restarting `Effect::SetIme` (re-tapping an already-focused field with an active selection).

use crate::edit::{ImeText, TextEdit};
use crate::{Cx, El, Env, Runtime, TextStyle, TouchPhase, col, text_input};

use super::editor::{self, EditorConfig};
#[cfg(target_os = "android")]
use super::host::{PendingImeState, PendingImeSync, encode_ime_dismiss_command};
#[cfg(not(target_os = "android"))]
use super::host_ime::{PendingImeState, PendingImeSync, encode_ime_dismiss_command};
use super::ime_window::{ImeEdit, ImeWindow, SelectionState, WindowSync, apply_ime_edit};
use super::machine::{self, Effect, Event, State};

struct SingleLineState {
    note: TextEdit,
}

fn single_line_view(s: &SingleLineState, _: &mut Cx<SingleLineState>) -> El {
    col().size(320.0, 120.0).child(
        text_input(&s.note, TextStyle::new(14.0, 400.0))
            .key("note")
            .single_line()
            .on_edit(|st: &mut SingleLineState| &mut st.note)
            .size(280.0, 44.0),
    )
}

struct SyncHost {
    rt: Runtime<SingleLineState>,
    ime_window: ImeWindow,
    machine: State,
}

impl SyncHost {
    fn new(initial: &str) -> Self {
        let mut rt = Runtime::new(
            SingleLineState {
                note: TextEdit::new(initial),
            },
            single_line_view,
            (320.0, 120.0),
            Env::new(true, 2.0),
        );
        rt.frame(0.016);
        let mut host = State::default();
        let _ = machine::step(&mut host, Event::Resumed);
        let _ = machine::step(
            &mut host,
            Event::SurfaceCreated {
                width_px: 640,
                height_px: 240,
                scale: 2.0,
                dark: true,
            },
        );
        Self {
            rt,
            ime_window: ImeWindow::default(),
            machine: host,
        }
    }

    fn step_frame(&mut self) -> (Vec<Effect>, WindowSync) {
        let _ = machine::step(&mut self.machine, Event::Frame);
        self.rt.frame(0.016);
        let core = self.rt.core_mut();
        let ed = editor::sample_editor(core);
        let ime_allowed = ed.config.is_some();
        let prev_start = if ed.reset {
            None
        } else {
            self.ime_window.origin()
        };
        let ime_text = if ime_allowed {
            core.ime_text_window(prev_start)
        } else {
            None
        };
        let preedit = if ime_allowed {
            core.focused_preedit()
        } else {
            None
        };
        let sync = self
            .ime_window
            .sync_after_frame(ime_allowed, ime_text, preedit, ed.reset);
        let effects = machine::step(
            &mut self.machine,
            Event::FrameDone {
                drew: true,
                animating: false,
                wake_after_secs: None,
                editor: ed.config,
                ime_restart: ed.reset || sync.restart_input,
                field_tap: ed.field_tap,
            },
        )
        .into_iter()
        .collect();
        (effects, sync)
    }

    fn tap(&mut self, id: u64, x: f32, y: f32, t: f64) -> (Vec<Effect>, WindowSync) {
        // Advance the runtime clock to `t` so separate taps spaced by >= 1s are not paired as
        // double/triple clicks by `record_input_clicks` (which reads `now_clock()`).
        for _ in 0..64 {
            let gap = t - self.rt.core().clock;
            if gap <= 1e-6 {
                break;
            }
            self.rt.frame(gap.min(0.1));
        }
        self.rt.touch(id, TouchPhase::Started, x, y, t);
        self.rt.frame(0.016);
        self.rt.touch(id, TouchPhase::Ended, x, y, t + 0.04);
        self.step_frame()
    }
}

fn coalesce(
    effects: &[Effect],
    ime_active: bool,
    sync: WindowSync,
) -> (Option<PendingImeState>, Option<SelectionState>) {
    let mut pending = PendingImeSync::new();
    for effect in effects {
        if let Effect::SetIme { editor, restart } = *effect {
            pending.record_set_ime(editor, Some([0, 0, 280, 44]), restart);
        }
    }
    let _queued = pending.record_selection(ime_active, sync.update_selection);
    pending.take()
}

#[test]
fn tapping_focused_field_with_selection_syncs_collapsed_caret_alongside_set_ime() {
    // Reproduces #9672: tapping an already-focused single-line field with full selection collapses
    // the caret and emits `SetIme { editor: Some(_), restart: false }`; `update_selection` must
    // still flush on the same frame so the next Backspace deletes one character instead of all.
    let mut h = SyncHost::new("12.50");
    let (init_fx, init_sync) = h.tap(1, 260.0, 20.0, 0.0);
    let (init_ime, init_sel) = coalesce(&init_fx, h.machine.ime_editor.is_some(), init_sync);
    assert!(matches!(
        init_ime,
        Some(PendingImeState {
            editor: Some(_),
            restart: true,
            ..
        })
    ));
    assert_eq!(init_sel, None);

    h.rt.state.note.set_selection(0, 5);
    h.rt.invalidate();
    let _ = h.step_frame();
    assert_eq!(
        h.ime_window.selection_state(),
        Some(SelectionState {
            sel_start: 0,
            sel_end: 5,
            composing_start: -1,
            composing_end: -1
        }),
    );

    let (effects, sync) = h.tap(2, 260.0, 20.0, 1.0);
    assert!(matches!(
        effects.as_slice(),
        [Effect::SetIme {
            editor: Some(_),
            restart: false
        }]
    ));
    let (ime, sel) = coalesce(&effects, h.machine.ime_editor.is_some(), sync);
    assert!(matches!(
        ime,
        Some(PendingImeState {
            editor: Some(_),
            restart: false,
            ..
        })
    ));
    let collapsed = SelectionState {
        sel_start: 5,
        sel_end: 5,
        composing_start: -1,
        composing_end: -1,
    };
    assert_eq!(sel, Some(collapsed));

    // Steady frame and a second tap at the unchanged caret emit no duplicate selection update.
    let (idle_fx, idle_sync) = h.step_frame();
    assert_eq!(
        coalesce(&idle_fx, h.machine.ime_editor.is_some(), idle_sync),
        (None, None)
    );
    let (retap_fx, retap_sync) = h.tap(3, 260.0, 20.0, 2.0);
    let (retap_ime, retap_sel) = coalesce(&retap_fx, h.machine.ime_editor.is_some(), retap_sync);
    assert!(matches!(
        retap_ime,
        Some(PendingImeState {
            editor: Some(_),
            restart: false,
            ..
        })
    ));
    assert_eq!(retap_sel, None);

    // Backspace after the tap deletes only the single character before the collapsed caret.
    assert!(apply_ime_edit(
        h.rt.core_mut(),
        &mut h.ime_window,
        ImeEdit::DeleteSurrounding {
            before: 1,
            after: 0,
            in_code_points: false
        },
    ));
    let _ = h.step_frame();
    assert_eq!(h.rt.state.note.text, "12.5");

    // Multi-byte surrogate pair: "😀12.50" (9 UTF-8 bytes, 7 UTF-16 units) collapses to UTF-16 7.
    let mut emoji = SyncHost::new("😀12.50");
    let _ = emoji.tap(1, 260.0, 20.0, 0.0);
    emoji.rt.state.note.set_selection(0, "😀12.50".len());
    emoji.rt.invalidate();
    let _ = emoji.step_frame();
    let (e_fx, e_sync) = emoji.tap(2, 260.0, 20.0, 1.0);
    let (_, e_sel) = coalesce(&e_fx, emoji.machine.ime_editor.is_some(), e_sync);
    assert_eq!(
        e_sel,
        Some(SelectionState {
            sel_start: 7,
            sel_end: 7,
            composing_start: -1,
            composing_end: -1
        }),
    );
}

#[test]
fn pending_ime_sync_coalesces_restarts_disables_and_preserves_composing_span() {
    let cfg_a = EditorConfig::default_multiline();
    let cfg_b = cfg_a.with_accepts_content(true);
    let bounds = [10, 20, 300, 120];
    let comp = SelectionState {
        sel_start: 6,
        sel_end: 6,
        composing_start: 3,
        composing_end: 6,
    };
    let st_a = PendingImeState {
        editor: Some(cfg_a),
        bounds_px: Some(bounds),
        restart: false,
    };

    // Active UTF-16 composing span survives alongside a non-restarting SetIme.
    let mut w = ImeWindow::default();
    let base = ImeText {
        text: "a😀".into(),
        start: 0,
        selection: 5..5,
    };
    let _ = w.sync_after_frame(true, Some(base), None, true);
    let sync = w.sync_after_frame(true, None, Some(("é👋", Some((6, 6)))), false);
    assert_eq!(sync.update_selection, Some(comp));
    let mut p = PendingImeSync::new();
    p.record_set_ime(Some(cfg_a), Some(bounds), false);
    assert!(p.record_selection(true, sync.update_selection));
    assert_eq!(p.take(), (Some(st_a), Some(comp)));

    // Restarting SetIme suppresses selection and cannot be downgraded by a later restart: false.
    let mut p = PendingImeSync::new();
    p.record_set_ime(Some(cfg_a), Some(bounds), true);
    p.record_set_ime(Some(cfg_a), None, false);
    assert!(p.suppresses_selection());
    assert!(!p.record_selection(true, Some(comp)));
    assert_eq!(
        p.take(),
        (
            Some(PendingImeState {
                restart: true,
                ..st_a
            }),
            None
        )
    );

    // Switching editors or disabling clears any earlier queued selection and stale bounds.
    let mut p = PendingImeSync::new();
    p.record_set_ime(Some(cfg_a), Some(bounds), false);
    assert!(p.record_selection(true, Some(comp)));
    p.record_set_ime(Some(cfg_b), None, true);
    assert_eq!(
        p.take(),
        (
            Some(PendingImeState {
                editor: Some(cfg_b),
                bounds_px: None,
                restart: true
            }),
            None
        ),
    );

    let mut p = PendingImeSync::new();
    p.record_set_ime(Some(cfg_a), Some(bounds), false);
    assert!(p.record_selection(true, Some(comp)));
    p.record_set_ime(None, None, false);
    assert_eq!(
        p.take(),
        (
            Some(PendingImeState {
                editor: None,
                bounds_px: None,
                restart: false
            }),
            None
        ),
    );

    // Absent SetIme forwards selection unchanged; inactive IME clears any queued selection.
    let mut p = PendingImeSync::new();
    assert!(p.record_selection(true, Some(comp)));
    assert_eq!(p.take(), (None, Some(comp)));
    let mut p = PendingImeSync::new();
    assert!(p.record_selection(true, Some(comp)));
    assert!(!p.record_selection(false, Some(comp)));
    assert_eq!(p.take(), (None, None));
}

#[test]
fn set_selection_echo_preserves_active_preedit_and_real_move_finishes_it() {
    let mut h = SyncHost::new("a😀");
    let _ = h.tap(1, 260.0, 20.0, 0.0);

    // Open a multi-byte composition ("a😀" = 3 UTF-16, "é👋" = 3 UTF-16 -> caret at 6, comp 3..6).
    assert!(apply_ime_edit(
        h.rt.core_mut(),
        &mut h.ime_window,
        ImeEdit::SetComposingText {
            text: "é👋".into(),
            new_cursor_position: 1
        },
    ));
    // Same-batch echo before sync_after_frame leaves composition intact and emits no wake.
    assert!(!apply_ime_edit(
        h.rt.core_mut(),
        &mut h.ime_window,
        ImeEdit::SetSelection { start: 6, end: 6 },
    ));
    assert!(h.ime_window.is_composing());

    let (effects, sync) = h.step_frame();
    assert!(effects.is_empty());
    let expected = SelectionState {
        sel_start: 6,
        sel_end: 6,
        composing_start: 3,
        composing_end: 6,
    };
    assert_eq!(sync.update_selection, Some(expected));
    assert_eq!(h.rt.state.note.preedit(), Some(("é👋", Some((6, 6)))));

    // Post-frame IME echo of the exact reported caret preserves preedit without scheduling a wake
    // or echoing a redundant updateSelection.
    assert!(!apply_ime_edit(
        h.rt.core_mut(),
        &mut h.ime_window,
        ImeEdit::SetSelection { start: 6, end: 6 },
    ));
    assert!(h.ime_window.is_composing());
    assert_eq!(h.rt.state.note.preedit(), Some(("é👋", Some((6, 6)))));
    let (idle_fx, idle_sync) = h.step_frame();
    assert!(idle_fx.is_empty());
    assert_eq!(idle_sync, WindowSync::NONE);

    // Moving the selection away from the current caret still finishes composition and repositions.
    assert!(apply_ime_edit(
        h.rt.core_mut(),
        &mut h.ime_window,
        ImeEdit::SetSelection { start: 3, end: 3 },
    ));
    let (move_fx, move_sync) = h.step_frame();
    assert!(move_fx.is_empty());
    assert!(!h.ime_window.is_composing());
    assert_eq!(h.rt.state.note.preedit(), None);
    assert_eq!(h.rt.state.note.text, "a😀é👋");
    assert_eq!(h.rt.state.note.range(), (5, 5));
    assert_eq!(
        move_sync.update_selection,
        Some(SelectionState {
            sel_start: 3,
            sel_end: 3,
            composing_start: -1,
            composing_end: -1
        }),
    );
}

#[test]
fn encode_ime_dismiss_command_maps_phases_and_suppresses_redundant_dismiss_now() {
    use crate::runtime::InteractiveKeyboardCommand;
    assert_eq!(encode_ime_dismiss_command(None, false, 2.0), None);
    assert_eq!(encode_ime_dismiss_command(None, true, 2.0), Some((4, 0)));
    assert_eq!(
        encode_ime_dismiss_command(Some(InteractiveKeyboardCommand::Update { inset: 120.5 }), false, 2.0),
        Some((0, 241)),
    );
    assert_eq!(
        encode_ime_dismiss_command(Some(InteractiveKeyboardCommand::Update { inset: f32::NAN }), false, 2.0),
        Some((0, 0)),
    );
    assert_eq!(
        encode_ime_dismiss_command(
            Some(InteractiveKeyboardCommand::Finish { dismiss: true, duration_secs: 0.15 }),
            true,
            2.0,
        ),
        Some((1, 150)),
    );
    assert_eq!(
        encode_ime_dismiss_command(
            Some(InteractiveKeyboardCommand::Finish { dismiss: false, duration_secs: 0.2 }),
            false,
            2.0,
        ),
        Some((2, 200)),
    );

    let ctrl_src = include_str!("../../../android/src/main/java/dev/rune/RuneImeDismissController.kt");
    assert!(ctrl_src.contains("controlWindowInsetsAnimation("));
    assert!(ctrl_src.contains("WindowInsets.Type.ime()"));
    let view_src = include_str!("../../../android/src/main/java/dev/rune/RuneView.kt");
    assert!(view_src.contains("fun controlImeDismiss(phase: Int, value: Int)"));
    assert!(view_src.contains("if (Build.VERSION.SDK_INT < 30) return"));
}
