use crate::runtime::paint::PaintSlotExt as _;
use std::time::Duration;

use crate::el::KeyboardDismissMode;
use crate::runtime::Action;
use crate::runtime::app_ime::{KeyboardEdit, KeyboardTarget};
use crate::{
    App, AppSpec, Cx, El, Env, Ime, Key, KeyEvent, Keymap, Mods, PanicPhase, Phase, PopupItem,
    PopupMenu, PopupMenuRequest, Runtime, ScrollSpec, TextEdit, TextStyle, TouchPhase, Tx, col,
    el, text, text_input,
};

const DT: f64 = 1.0 / 60.0;

fn has_key<S: 'static>(rt: &Runtime<S>, key: &str) -> bool {
    rt.core()
        .tree
        .nodes
        .iter()
        .any(|n| n.key.as_deref() == Some(key) && !rt.core().is_exiting(n.id))
}

fn focused_key<S: 'static>(rt: &Runtime<S>) -> Option<String> {
    rt.elements()
        .into_iter()
        .find(|e| e.focused)
        .and_then(|e| e.key)
}

fn press_key<S: 'static>(rt: &mut Runtime<S>, key: Key, mods: Mods) {
    rt.key(KeyEvent { key, mods });
    rt.frame(DT);
}

#[test]
fn default_fallback_buttons_are_keyboard_focusable_and_reload_via_enter_and_space() {
    struct State {
        broken: bool,
    }
    let spec = AppSpec::new(
        "fallback-kbd",
        (640.0, 400.0),
        || State { broken: true },
        |s: &State, _| {
            if s.broken {
                panic!("view exploded");
            }
            col().key("healthy-root").child(text("ok"))
        },
    );
    let mut rt = App::new(spec)
        .recover_panics(true)
        .headless_runtime((640.0, 400.0), Env::default());
    rt.set_full_keyboard_access(false);
    rt.frame(0.0);

    let elems = rt.elements();
    let reload = elems.iter().find(|e| e.key.as_deref() == Some("rune-panic-reload")).expect("reload");
    let copy = elems.iter().find(|e| e.key.as_deref() == Some("rune-panic-copy")).expect("copy");
    assert_eq!(reload.role, "button");
    assert!(reload.focusable);
    assert_eq!(copy.role, "button");
    assert!(copy.focusable);

    press_key(&mut rt, Key::Tab, Mods::default());
    assert_eq!(focused_key(&rt).as_deref(), Some("rune-panic-reload"));

    press_key(&mut rt, Key::Tab, Mods::default());
    assert_eq!(focused_key(&rt).as_deref(), Some("rune-panic-copy"));

    crate::clipboard::register_clipboard();
    press_key(&mut rt, Key::Enter, Mods::default());
    assert_eq!(
        rt.copy_request.as_ref().map(|c| c.content().text()),
        Some("[view] view exploded")
    );

    press_key(&mut rt, Key::Tab, Mods { shift: true, ..Mods::default() });
    assert_eq!(focused_key(&rt).as_deref(), Some("rune-panic-reload"));

    rt.state.broken = false;
    press_key(&mut rt, Key::Enter, Mods::default());
    assert!(rt.panic_report().is_none(), "Enter must reload fallback");
    assert!(has_key(&rt, "healthy-root"));

    rt.state.broken = true;
    rt.invalidate();
    rt.frame(DT);
    assert!(rt.panic_report().is_some());

    press_key(&mut rt, Key::Tab, Mods::default());
    assert_eq!(focused_key(&rt).as_deref(), Some("rune-panic-reload"));

    rt.state.broken = false;
    press_key(&mut rt, Key::Text(" ".into()), Mods::default());
    assert!(rt.panic_report().is_none(), "Space must reload fallback");
    assert!(has_key(&rt, "healthy-root"));
}

#[test]
fn caught_panic_clears_app_ime_composition_unblocks_idle_paint_and_restores_field_ime() {
    #[derive(Default)]
    struct State {
        field: TextEdit,
        panic_ime: bool,
        app_log: Vec<String>,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        col().key("root").size(300.0, 200.0).child(
            text_input(&s.field, TextStyle::new(14.0, 400.0))
                .key("field")
                .size(200.0, 30.0)
                .on_edit(|s: &mut State| &mut s.field),
        )
    }
    fn on_ime(s: &mut State, ev: &Ime, _: &mut Tx) -> bool {
        if s.panic_ime {
            panic!("ime boom");
        }
        s.app_log.push(format!("{ev:?}"));
        true
    }

    let mut rt = Runtime::new(State::default(), view, (300.0, 200.0), Env::new(true, 1.0));
    rt.core_mut().set_panic_recovery_enabled(true);
    rt.hooks.on_ime = Some(on_ime);
    rt.set_live_visible(true);
    rt.frame(0.0);
    rt.invalidate();
    rt.frame(DT);
    assert!(rt.core().paint.fast.or_init().idle_stamp.is_some());

    rt.ime(Ime::Preedit("か".into(), Some((0, 3)), Vec::new()));
    rt.frame(DT);
    rt.core_mut().edit.app_ime_owner = Some("caret".into());
    rt.core_mut().edit.ime_reset = false;
    let gen0 = rt.core().edit.composition_gen;
    assert!(rt.core().edit.app_ime_composing());
    assert!(rt.core().paint.fast.or_init().idle_stamp.is_none());

    rt.state.panic_ime = true;
    rt.ime(Ime::Preedit("か2".into(), Some((0, 4)), Vec::new()));
    rt.frame(DT);
    assert!(rt.panic_report().is_some_and(|r| r.phase() == PanicPhase::Handler));
    assert!(!rt.core().edit.app_ime_composing());
    assert!(rt.core().edit.app_ime_owner.is_none());
    assert!(rt.core().edit.ime_reset);
    assert_eq!(rt.core().edit.composition_gen, gen0.wrapping_add(1));

    rt.state.panic_ime = false;
    rt.recover_panic();
    rt.frame(DT);
    rt.invalidate();
    rt.frame(DT);
    assert!(rt.core().paint.fast.or_init().idle_stamp.is_some());

    // Queued IME actions are retained out while non-IME actions remain, and empty-preedit clears.
    let gen1 = rt.core().edit.composition_gen;
    let target = KeyboardTarget::App { path: "caret".into(), composition_gen: gen1 };
    let key_ev = |ch: &str| KeyEvent { key: Key::Text(ch.into()), mods: Mods::default() };
    rt.core_mut().frame.queue.push(Action::Blur);
    rt.core_mut().frame.queue.push(Action::Key { ev: key_ev("x"), repeat: false, stage: false, ime_commit: false });
    rt.core_mut().frame.queue.push(Action::Key { ev: key_ev("s"), repeat: false, stage: false, ime_commit: true });
    rt.ime(Ime::Commit("stale".into()));
    rt.finish_composition();
    rt.core_mut().queue_keyboard_edit(target.clone(), KeyboardEdit::FinishComposition);
    rt.core_mut().queue_keyboard_closed(target);
    rt.core_mut().edit.ime_empty_preedit = true;
    rt.core_mut().edit.ime_reset = false;
    rt.update(|_, _| panic!("update boom"));
    assert_eq!(rt.core().frame.queue.len(), 2);
    assert!(matches!(rt.core_mut().frame.queue.last_mut(), Some(Action::Key { ime_commit: false, .. })));
    assert!(!rt.core().edit.ime_empty_preedit);
    assert!(rt.core().edit.ime_reset);
    assert_eq!(rt.core().edit.composition_gen, gen1.wrapping_add(1));

    rt.recover_panic();
    rt.frame(DT);
    let log_len = rt.state.app_log.len();
    rt.update(|s, _| s.field.focused = true);
    rt.frame(0.0);
    rt.ime(Ime::Preedit("に".into(), Some((0, 3)), Vec::new()));
    rt.frame(DT);
    assert_eq!(rt.state.field.preedit().map(|(s, _)| s), Some("に"));
    rt.ime(Ime::Commit("日".into()));
    rt.frame(DT);
    assert_eq!(rt.state.field.text, "日");
    assert_eq!(rt.state.app_log.len(), log_len);
}

#[test]
fn panic_in_on_popup_menu_or_while_point_popup_open_dismisses_fallback_and_unblocks_menus() {
    #[derive(Default)]
    struct S {
        panic_open: bool,
        broken: bool,
        popup: Option<PopupMenuRequest>,
        opened: u32,
        log: Vec<String>,
    }

    let spec = AppSpec::new("popup-panic", (300.0, 200.0), S::default, |s: &S, _| {
        if s.broken {
            panic!("view boom");
        }
        col().key("root").size(300.0, 200.0)
    });
    let mut rt = App::new(spec)
        .recover_panics(true)
        .on_panic(|s: &mut S, _, _| s.log.push("on-panic".into()))
        .on_popup_menu(|s: &mut S, req: PopupMenuRequest, _| {
            if s.panic_open {
                panic!("popup open boom");
            }
            s.opened += 1;
            s.popup = Some(req);
        })
        .headless_runtime((300.0, 200.0), Env::new(true, 1.0));
    rt.core_mut().host.force_popup_menu_fallback = true;
    rt.window_focus(true);
    rt.frame(0.0);

    // 1. Panic inside on_popup_menu cancels the menu before on_panic and clears fallback state.
    rt.state.panic_open = true;
    rt.update(|_, tx| {
        let menu = PopupMenu::new().item(PopupItem::new("a", "A"));
        tx.popup_menu(menu, (10.0, 10.0), |s: &mut S, p, _| s.log.push(format!("pick1:{p:?}")));
    });
    rt.frame(0.0);
    assert!(rt.panic_report().is_some());
    assert!(!rt.core().host.popup_fallback.is_active());
    assert!(rt.popup_menu().is_none());
    assert!(!rt.core().commit.panic.in_teardown());
    assert_eq!(rt.state.log, ["pick1:None", "on-panic"]);

    // 2. Recover, open a point-anchored menu, then panic in view -> dismissed before on_panic.
    rt.state.panic_open = false;
    rt.recover_panic();
    rt.frame(0.0);
    rt.update(|_, tx| {
        let menu = PopupMenu::new().item(PopupItem::new("b", "B"));
        tx.popup_menu(menu, (20.0, 20.0), |s: &mut S, p, _| s.log.push(format!("pick2:{p:?}")));
    });
    rt.frame(0.0);
    let req2 = rt.state.popup.clone().expect("second menu opens");
    assert!(rt.state.opened == 1 && req2.is_open());

    rt.state.broken = true;
    rt.invalidate();
    rt.frame(0.0);
    assert!(!req2.is_open());
    assert!(!rt.core().host.popup_fallback.is_active());
    assert!(rt.popup_menu().is_none());
    assert_eq!(rt.state.log, ["pick1:None", "on-panic", "pick2:None", "on-panic"]);

    // 3. A panicking on_pick(None) during teardown is caught and remaining queued menus drain.
    rt.state.broken = false;
    rt.recover_panic();
    rt.frame(0.0);
    rt.update(|_, tx| {
        let c = PopupMenu::new().item(PopupItem::new("c", "C"));
        let d = PopupMenu::new().item(PopupItem::new("d", "D"));
        tx.popup_menu(c, (30.0, 30.0), |_: &mut S, _, _| panic!("pick3 boom"));
        tx.popup_menu(d, (30.0, 30.0), |s: &mut S, p, _| s.log.push(format!("pick4:{p:?}")));
    });
    rt.frame(0.0);
    assert_eq!(rt.core().host.popups.len(), 2);

    rt.update(|_, _| panic!("boom"));
    assert!(!rt.core().commit.panic.in_teardown());
    assert!(rt.core().host.popups.is_empty());
    assert!(!rt.core().host.popup_fallback.is_active());
    assert_eq!(
        rt.state.log,
        ["pick1:None", "on-panic", "pick2:None", "on-panic", "pick4:None", "on-panic"]
    );

    rt.recover_panic();
    rt.frame(0.0);
    rt.update(|_, tx| {
        let e = PopupMenu::new().item(PopupItem::new("e", "E"));
        tx.popup_menu(e, (40.0, 40.0), |_: &mut S, _, _| {});
    });
    rt.frame(0.0);
    assert_eq!(rt.state.opened, 3);
}

#[test]
fn view_panic_mid_drag_and_chord_cancels_repeat_timers_keymap_and_interactive_keyboard() {
    #[derive(Default)]
    struct DragState {
        broken: bool,
    }
    let km = Keymap::new()
        .bind("ctrl+k ctrl+s", "app.save_all")
        .chord_timeout(Duration::from_millis(500));
    let drag_spec = AppSpec::new("drag-panic", (200.0, 120.0), DragState::default, |s: &DragState, _| {
        if s.broken {
            panic!("drag view boom");
        }
        col()
            .size(200.0, 120.0)
            .on_action_id("app.save_all", |_: &mut DragState, _| true)
            .child(
                el().key("btn")
                    .size(80.0, 40.0)
                    .focusable(true)
                    .autofocus()
                    .on_drag(|_: &mut DragState, d, tx| {
                        if d.phase == Phase::Down {
                            tx.drag_repeat_after(Duration::from_millis(500));
                        }
                    }),
            )
    });
    let mut rt = App::new(drag_spec)
        .recover_panics(true)
        .keymap(km)
        .headless_runtime((200.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);

    rt.pointer_down(10.0, 10.0);
    rt.frame(DT);
    assert!(rt.core().press_repeat_waiting());
    assert!(rt.core().pointer.press_held().is_some());

    press_key(&mut rt, Key::Command('k'), Mods { ctrl: true, ..Mods::default() });
    assert!(rt.pending_key_sequence().is_some());
    assert!(rt.core().press_repeat_waiting());

    rt.core_mut().queue_paste_request(None);
    assert!(rt.has_pending_paste());

    rt.state.broken = true;
    rt.invalidate();
    rt.frame(DT);
    assert!(rt.panic_report().is_some_and(|r| r.phase() == PanicPhase::View));
    assert!(!rt.core().press_repeat_waiting());
    assert!(rt.core().pointer.press_held().is_none());
    assert!(rt.pending_key_sequence().is_none());
    assert!(!rt.has_pending_paste());
    assert!(!rt.core().drag_edge_scroll_active());
    assert_eq!(rt.wake_deadline(), None);

    // Interactive touch keyboard dismiss is cancelled (restored, not dismissed) on view panic.
    struct ChatState {
        broken: bool,
        draft: TextEdit,
    }
    let chat_spec = AppSpec::new(
        "kbd-panic",
        (393.0, 852.0),
        || ChatState { broken: false, draft: TextEdit::new("typing") },
        |s: &ChatState, cx| {
            if s.broken {
                panic!("chat view boom");
            }
            let list_h = (852.0 - 48.0 - cx.keyboard_inset()).max(120.0);
            let mut list = col()
                .key("feed")
                .size(393.0, list_h)
                .scroll(ScrollSpec::default())
                .keyboard_dismiss_mode(KeyboardDismissMode::Interactive);
            for i in 0..30 {
                list = list.child(el().key(format!("row-{i}")).w(393.0).h(60.0));
            }
            let field = text_input(&s.draft, TextStyle::new(14.0, 400.0))
                .key("composer")
                .size(393.0, 48.0)
                .on_edit(|st: &mut ChatState| &mut st.draft);
            col().size(393.0, 852.0).child(list).child(field)
        },
    );
    let mut chat = App::new(chat_spec)
        .recover_panics(true)
        .headless_runtime((393.0, 852.0), Env::default());
    chat.window_focus(true);
    chat.frame(0.0);
    let (fx, fy) = chat.find("composer").expect("composer");
    chat.pointer_down(fx, fy);
    chat.pointer_up(fx, fy);
    chat.frame(0.0);
    chat.set_keyboard_inset(312.0);
    chat.frame(0.0);

    chat.touch(1, TouchPhase::Started, 100.0, 400.0, 0.0);
    chat.touch(1, TouchPhase::Moved, 100.0, 430.0, 0.02);
    chat.touch(1, TouchPhase::Moved, 100.0, 600.0, 0.50);
    assert!(chat.keyboard_interactive_dismiss_active());

    chat.state.broken = true;
    chat.invalidate();
    chat.frame(DT);
    assert!(chat.panic_report().is_some_and(|r| r.phase() == PanicPhase::View));
    assert!(!chat.keyboard_interactive_dismiss_active());
    assert!(!chat.core().host.keyboard_inset.has_interactive());
    assert!(!chat.keyboard_dismiss_requested());
    assert_eq!(chat.keyboard_inset_target(), 312.0);
}
