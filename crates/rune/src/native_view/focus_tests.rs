//! Cross-platform deterministic tests for hosted [`NativeView`] keyboard focus handoff,
//! state-machine sequencing, Tab/Shift+Tab entry and exit, anti-bounce protection, and click-in
//! synchronization.

use std::cell::Cell;
use std::rc::Rc;

use crate::{Cx, El, Env, Key, KeyEvent, Mods, NativeView, Runtime, TextEdit, TextStyle, col, el, text_input};

use super::focus::{
    FocusDir, FocusInbox, KeyboardOwner, NativeViewFocus, PlatformFocusEvent, ResponderCommand,
};

fn env() -> Env {
    Env::new(true, 1.0)
}

fn focused_key<S: 'static>(rt: &Runtime<S>) -> Option<String> {
    rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key)
}

fn tab<S: 'static>(rt: &mut Runtime<S>) {
    rt.key(KeyEvent { key: Key::Tab, mods: Mods::default() });
    rt.frame(0.0);
}

fn shift_tab<S: 'static>(rt: &mut Runtime<S>) {
    rt.key(KeyEvent { key: Key::Tab, mods: Mods { shift: true, ..Mods::default() } });
    rt.frame(0.0);
}

fn apply_events<S: 'static>(rt: &mut Runtime<S>, events: Vec<PlatformFocusEvent>) -> bool {
    let (core, mut app) = rt.split_mut();
    core.apply_native_view_focus_events(&mut app, events)
}

fn take_cmd<S: 'static>(rt: &mut Runtime<S>) -> Option<ResponderCommand> {
    rt.core_mut().take_native_view_focus_command()
}

fn owner<S: 'static>(rt: &Runtime<S>) -> KeyboardOwner {
    rt.core().kbd.native_view_focus.owner()
}

fn has_default_ring<S: 'static>(rt: &Runtime<S>) -> bool {
    rt.core().default_ring_owner().is_some()
}

#[test]
fn state_machine_sequences_supersedes_and_guards_stale_confirmations() {
    let a = NativeView::new().id();
    let b = NativeView::new().id();
    let mut sm = NativeViewFocus::default();
    assert_eq!(sm.owner(), KeyboardOwner::Rune);
    assert_eq!(sm.take_command(), None);

    // Forward entry into `a`.
    sm.set_next_entry_dir(FocusDir::Forward);
    sm.reconcile(Some(a), true, false);
    let cmd1 = sm.take_command();
    let seq1 = match cmd1 {
        Some(ResponderCommand::Enter { view, dir: FocusDir::Forward, seq }) if view == a => seq,
        other => panic!("expected Enter(a, Forward), got {other:?}"),
    };
    assert_eq!(sm.owner(), KeyboardOwner::Hosted { view: a, confirmed: false });
    assert!(!sm.suppresses_default_ring(a));

    // Passive commit keeping focus on `a` emits nothing.
    sm.reconcile(Some(a), false, true);
    assert_eq!(sm.take_command(), None);

    // Confirming with matching sequence flips `confirmed` and suppresses default ring.
    assert!(sm.on_entered(a, seq1));
    assert!(!sm.on_entered(a, seq1), "duplicate Entered must be a no-op");
    assert_eq!(sm.owner(), KeyboardOwner::Hosted { view: a, confirmed: true });
    assert!(sm.suppresses_default_ring(a));

    // Direct move to `b` backward supersedes `a` with a fresh sequence.
    sm.set_next_entry_dir(FocusDir::Backward);
    sm.reconcile(Some(b), true, false);
    let seq2 = match sm.take_command() {
        Some(ResponderCommand::Enter { view, dir: FocusDir::Backward, seq }) if view == b => seq,
        other => panic!("expected Enter(b, Backward), got {other:?}"),
    };
    assert_ne!(seq2, seq1);

    // Stale Refused/Entered from `seq1` is ignored.
    assert!(!sm.on_refused(a, seq1));
    assert!(!sm.on_entered(a, seq1));
    assert_eq!(sm.owner(), KeyboardOwner::Hosted { view: b, confirmed: false });

    // Current Refused for `b` rolls back to Rune.
    assert!(sm.on_refused(b, seq2));
    assert_eq!(sm.owner(), KeyboardOwner::Rune);
    assert!(!sm.suppresses_default_ring(b));

    // Explicit re-focus (`keep_entry: false`) after Refused re-issues Enter.
    sm.reconcile(Some(b), false, false);
    assert!(matches!(
        sm.take_command(),
        Some(ResponderCommand::Enter { view, dir: FocusDir::Forward, .. }) if view == b
    ));

    // Leaving to Rune emits Reclaim and resets owner.
    sm.reconcile(None, true, false);
    assert!(matches!(
        sm.take_command(),
        Some(ResponderCommand::Reclaim { view: Some(v) }) if v == b
    ));
    assert_eq!(sm.owner(), KeyboardOwner::Rune);

    // Leftover Backward dir on a non-native target resets to Forward for the next native target.
    sm.set_next_entry_dir(FocusDir::Backward);
    sm.reconcile(None, true, false);
    sm.reconcile(Some(a), true, false);
    assert!(matches!(
        sm.take_command(),
        Some(ResponderCommand::Enter { view, dir: FocusDir::Forward, .. }) if view == a
    ));
}

#[test]
fn tab_shift_tab_ring_suppression_refused_and_tabbed_out_round_trip() {
    struct State {
        slot: NativeView,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        col()
            .size(240.0, 200.0)
            .child(el().key("before").role("button").label("Before").size(80.0, 24.0).focusable(true))
            .child(el().key("host").size(80.0, 40.0).native_view(&s.slot))
            .child(el().key("after").role("button").label("After").size(80.0, 24.0).focusable(true))
    }

    let slot = NativeView::new();
    slot.set_test_occupied(true);
    let mut rt = Runtime::new(State { slot: slot.clone() }, view, (240.0, 200.0), env());
    rt.set_tab_visits_controls(true);
    rt.frame(0.0);

    // Tab -> before (no command).
    tab(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("before"));
    assert_eq!(take_cmd(&mut rt), None);

    // Tab -> host (emits Enter Forward).
    tab(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("host"));
    let seq = match take_cmd(&mut rt) {
        Some(ResponderCommand::Enter { view, dir: FocusDir::Forward, seq })
            if view == slot.id() =>
        {
            seq
        }
        other => panic!("expected Enter(Forward), got {other:?}"),
    };
    assert!(has_default_ring(&rt), "ring waits until platform confirms Entered");

    // Platform confirms Entered -> ring suppressed, repaint requested.
    assert!(apply_events(&mut rt, vec![PlatformFocusEvent::Entered { view: slot.id(), seq }]));
    assert!(!has_default_ring(&rt), "confirmed native view draws its own focus ring");

    // Idle frames keep focus untouched and emit zero commands.
    rt.invalidate();
    rt.frame(0.016);
    assert_eq!(take_cmd(&mut rt), None);
    assert_eq!(owner(&rt), KeyboardOwner::Hosted { view: slot.id(), confirmed: true });

    // User tabs past end of hosted view -> advances to `after` with keyboard ring and reclaims.
    assert!(apply_events(
        &mut rt,
        vec![PlatformFocusEvent::TabbedOut { view: slot.id(), dir: FocusDir::Forward }],
    ));
    assert_eq!(focused_key(&rt).as_deref(), Some("after"));
    assert!(has_default_ring(&rt));
    assert!(matches!(
        take_cmd(&mut rt),
        Some(ResponderCommand::Reclaim { view: Some(v) }) if v == slot.id()
    ));

    // Duplicate/stale TabbedOut does NOT skip past `after` (anti-bounce).
    assert!(!apply_events(
        &mut rt,
        vec![PlatformFocusEvent::TabbedOut { view: slot.id(), dir: FocusDir::Forward }],
    ));
    assert_eq!(focused_key(&rt).as_deref(), Some("after"));
    assert!(matches!(
        take_cmd(&mut rt),
        Some(ResponderCommand::Reclaim { view: Some(v) }) if v == slot.id()
    ));

    // Shift+Tab from `after` enters `host` Backward.
    shift_tab(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("host"));
    let back_seq = match take_cmd(&mut rt) {
        Some(ResponderCommand::Enter { view, dir: FocusDir::Backward, seq })
            if view == slot.id() =>
        {
            seq
        }
        other => panic!("expected Enter(Backward), got {other:?}"),
    };

    // If platform refuses first responder, owner rolls back to Rune and default ring stays on.
    assert!(apply_events(&mut rt, vec![PlatformFocusEvent::Refused { view: slot.id(), seq: back_seq }]));
    assert_eq!(owner(&rt), KeyboardOwner::Rune);
    assert!(has_default_ring(&rt));
    assert_eq!(focused_key(&rt).as_deref(), Some("host"));

    // Shift+Tab exit from `host` moves back to `before` and reclaims.
    assert!(apply_events(
        &mut rt,
        vec![PlatformFocusEvent::TabbedOut { view: slot.id(), dir: FocusDir::Backward }],
    ));
    assert_eq!(focused_key(&rt).as_deref(), Some("before"));
    assert!(has_default_ring(&rt));
}

#[test]
fn programmatic_focus_blur_modal_inert_unmount_and_slot_swap_reclaim_or_enter() {
    struct State {
        slot: NativeView,
        modal: bool,
        inert: bool,
        shown: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut root = col()
            .size(240.0, 200.0)
            .child(el().key("btn").role("button").label("Btn").size(80.0, 24.0).focusable(true));
        if s.shown {
            let mut host = el().key("host").size(80.0, 40.0).native_view(&s.slot);
            if s.inert {
                host = el().inert().child(host);
            }
            root = root.child(host);
        }
        if s.modal {
            root = root.child(
                el().key("dialog")
                    .size(160.0, 80.0)
                    .modal(true, |_: &mut State| {})
                    .child(el().key("ok").role("button").label("OK").size(60.0, 24.0).focusable(true)),
            );
        }
        root
    }

    let slot_a = NativeView::new();
    slot_a.set_test_occupied(true);
    let slot_b = NativeView::new();
    slot_b.set_test_occupied(true);

    let mut rt = Runtime::new(
        State { slot: slot_a.clone(), modal: false, inert: false, shown: true },
        view,
        (240.0, 200.0),
        env(),
    );
    rt.set_tab_visits_controls(true);
    rt.frame(0.0);

    // Programmatic Tx::focus("host", true) enters forward.
    rt.update(|_, tx| tx.focus("host", true));
    rt.frame(0.016);
    assert_eq!(focused_key(&rt).as_deref(), Some("host"));
    assert!(matches!(
        take_cmd(&mut rt),
        Some(ResponderCommand::Enter { view, dir: FocusDir::Forward, .. }) if view == slot_a.id()
    ));

    // Programmatic Tx::focus("btn", true) reclaims.
    rt.update(|_, tx| tx.focus("btn", true));
    rt.frame(0.032);
    assert_eq!(focused_key(&rt).as_deref(), Some("btn"));
    assert!(matches!(
        take_cmd(&mut rt),
        Some(ResponderCommand::Reclaim { view: Some(v) }) if v == slot_a.id()
    ));

    // Re-focus host then Tx::blur() reclaims.
    rt.update(|_, tx| tx.focus("host", true));
    rt.frame(0.048);
    assert!(matches!(take_cmd(&mut rt), Some(ResponderCommand::Enter { .. })));
    rt.update(|_, tx| tx.blur());
    rt.frame(0.064);
    assert_eq!(focused_key(&rt), None);
    assert!(matches!(
        take_cmd(&mut rt),
        Some(ResponderCommand::Reclaim { view: Some(v) }) if v == slot_a.id()
    ));

    // Re-focus host then open modal -> focus moves into modal and reclaims.
    rt.update(|_, tx| tx.focus("host", true));
    rt.frame(0.080);
    assert!(matches!(take_cmd(&mut rt), Some(ResponderCommand::Enter { .. })));
    rt.state.modal = true;
    rt.invalidate();
    rt.frame(0.096);
    assert_eq!(focused_key(&rt).as_deref(), Some("ok"));
    assert!(matches!(
        take_cmd(&mut rt),
        Some(ResponderCommand::Reclaim { view: Some(v) }) if v == slot_a.id()
    ));

    // Direct ClickedIn while modal covers host is rejected with Reclaim; modal focus stays intact.
    assert!(!apply_events(&mut rt, vec![PlatformFocusEvent::ClickedIn { view: slot_a.id() }]));
    assert_eq!(focused_key(&rt).as_deref(), Some("ok"));
    assert!(matches!(
        take_cmd(&mut rt),
        Some(ResponderCommand::Reclaim { view: Some(v) }) if v == slot_a.id()
    ));

    // Close modal -> modal focus return restores host and re-enters it.
    rt.state.modal = false;
    rt.invalidate();
    rt.frame(0.112);
    assert_eq!(focused_key(&rt).as_deref(), Some("host"));
    assert!(matches!(
        take_cmd(&mut rt),
        Some(ResponderCommand::Enter { view, .. }) if view == slot_a.id()
    ));

    // Swapping the slot on the same key/path emits Enter for the new slot.
    rt.state.slot = slot_b.clone();
    rt.invalidate();
    rt.frame(0.128);
    assert_eq!(focused_key(&rt).as_deref(), Some("host"));
    assert!(matches!(
        take_cmd(&mut rt),
        Some(ResponderCommand::Enter { view, dir: FocusDir::Forward, .. }) if view == slot_b.id()
    ));

    // Marking host inert moves focus away and reclaims.
    rt.state.inert = true;
    rt.invalidate();
    rt.frame(0.144);
    assert_ne!(focused_key(&rt).as_deref(), Some("host"));
    assert!(matches!(
        take_cmd(&mut rt),
        Some(ResponderCommand::Reclaim { view: Some(v) }) if v == slot_b.id()
    ));
    rt.state.inert = false;
    rt.invalidate();
    rt.frame(0.160);

    // Unmounting focused host moves focus away and reclaims.
    rt.update(|_, tx| tx.focus("host", true));
    rt.frame(0.176);
    assert!(matches!(take_cmd(&mut rt), Some(ResponderCommand::Enter { .. })));
    rt.state.shown = false;
    rt.invalidate();
    rt.frame(0.192);
    assert_ne!(focused_key(&rt).as_deref(), Some("host"));
    assert!(matches!(
        take_cmd(&mut rt),
        Some(ResponderCommand::Reclaim { view: Some(v) }) if v == slot_b.id()
    ));
}

#[test]
fn click_in_blurs_rune_input_without_echoing_enter_and_click_out_reclaims() {
    struct State {
        field: TextEdit,
        slot: NativeView,
        host_log: Vec<bool>,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        col()
            .size(240.0, 200.0)
            .child(
                text_input(&s.field, TextStyle::new(14.0, 400.0))
                    .key("search")
                    .size(160.0, 28.0)
                    .on_edit(|s: &mut State| &mut s.field),
            )
            .child(
                el().key("host")
                    .size(160.0, 60.0)
                    .native_view(&s.slot)
                    .on_focus_change(|s: &mut State, focused, _| s.host_log.push(focused)),
            )
            .child(el().key("after").role("button").label("After").size(80.0, 24.0).focusable(true))
    }

    let slot = NativeView::new();
    slot.set_test_occupied(true);
    let mut rt = Runtime::new(
        State { field: TextEdit::new("hello"), slot: slot.clone(), host_log: Vec::new() },
        view,
        (240.0, 200.0),
        env(),
    );
    rt.set_tab_visits_controls(true);
    rt.frame(0.0);

    // Focus Rune text field first.
    rt.update(|_, tx| tx.focus("search", true));
    rt.frame(0.016);
    assert_eq!(focused_key(&rt).as_deref(), Some("search"));
    assert!(rt.state.field.focused);

    // User clicks directly into the hosted native view.
    assert!(apply_events(&mut rt, vec![PlatformFocusEvent::ClickedIn { view: slot.id() }]));
    assert_eq!(focused_key(&rt).as_deref(), Some("host"));
    assert!(!rt.state.field.focused, "Rune text input must blur when user clicks into native view");
    assert_eq!(rt.state.host_log, vec![true]);
    assert_eq!(owner(&rt), KeyboardOwner::Hosted { view: slot.id(), confirmed: true });
    assert_eq!(
        take_cmd(&mut rt),
        None,
        "ClickedIn must not echo Enter and clobber the user's clicked subview"
    );

    // Tabbing out after click-in advances straight to `after` with keyboard ring and reclaims.
    assert!(apply_events(
        &mut rt,
        vec![PlatformFocusEvent::TabbedOut { view: slot.id(), dir: FocusDir::Forward }],
    ));
    assert_eq!(focused_key(&rt).as_deref(), Some("after"));
    assert_eq!(rt.state.host_log, vec![true, false]);
    assert!(matches!(
        take_cmd(&mut rt),
        Some(ResponderCommand::Reclaim { view: Some(v) }) if v == slot.id()
    ));

    // Clicking empty Rune area after click-in also blurs host and reclaims.
    assert!(apply_events(&mut rt, vec![PlatformFocusEvent::ClickedIn { view: slot.id() }]));
    rt.frame(0.032);
    rt.pointer_down(220.0, 180.0);
    rt.pointer_up(220.0, 180.0);
    rt.frame(0.048);
    assert_eq!(focused_key(&rt), None);
    assert!(matches!(
        take_cmd(&mut rt),
        Some(ResponderCommand::Reclaim { view: Some(v) }) if v == slot.id()
    ));
}

#[test]
fn adjacent_native_views_sole_host_wrap_duplicate_slot_and_public_tabbed_out() {
    let a = NativeView::new();
    let b = NativeView::new();
    a.set_test_occupied(true);
    b.set_test_occupied(true);

    // Adjacent native views: Tab out of `a` enters `b` forward; Shift+Tab out of `b` enters `a` backward.
    // Also mount `a` twice to verify duplicate slot deduplicates to one Tab stop.
    let mut rt = Runtime::new(
        (a.clone(), b.clone()),
        |s, _| {
            col()
                .size(200.0, 200.0)
                .child(el().key("a_dup").size(80.0, 30.0).native_view(&s.0))
                .child(el().key("a").size(80.0, 30.0).native_view(&s.0))
                .child(el().key("b").size(80.0, 30.0).native_view(&s.1))
        },
        (200.0, 200.0),
        env(),
    );
    rt.frame(0.0);
    tab(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("a"));
    assert!(matches!(
        take_cmd(&mut rt),
        Some(ResponderCommand::Enter { view, dir: FocusDir::Forward, .. }) if view == a.id()
    ));

    // Public `NativeView::tabbed_out` pushes into the attached inbox and invokes the wake hook.
    let inbox = Rc::new(FocusInbox::default());
    let wakes = Rc::new(Cell::new(0usize));
    let wakes_c = Rc::clone(&wakes);
    inbox.set_wake(Some(Rc::new(move || wakes_c.set(wakes_c.get() + 1))));
    a.set_inbox(Some(Rc::downgrade(&inbox)));
    a.tabbed_out(false);
    assert_eq!(wakes.get(), 1);
    let evs = inbox.take_all();
    assert_eq!(evs, vec![PlatformFocusEvent::TabbedOut { view: a.id(), dir: FocusDir::Forward }]);

    assert!(apply_events(&mut rt, evs));
    assert_eq!(focused_key(&rt).as_deref(), Some("b"));
    assert!(matches!(
        take_cmd(&mut rt),
        Some(ResponderCommand::Enter { view, dir: FocusDir::Forward, .. }) if view == b.id()
    ));

    assert!(apply_events(
        &mut rt,
        vec![PlatformFocusEvent::TabbedOut { view: b.id(), dir: FocusDir::Backward }],
    ));
    assert_eq!(focused_key(&rt).as_deref(), Some("a"));
    assert!(matches!(
        take_cmd(&mut rt),
        Some(ResponderCommand::Enter { view, dir: FocusDir::Backward, .. }) if view == a.id()
    ));

    // Sole Tab stop wraps cleanly via deferred Enter without looping synchronously.
    let solo = NativeView::new();
    solo.set_test_occupied(true);
    let mut rt_solo = Runtime::new(
        solo.clone(),
        |s, _| el().size(200.0, 200.0).child(el().key("solo").size(80.0, 40.0).native_view(s)),
        (200.0, 200.0),
        env(),
    );
    rt_solo.frame(0.0);
    tab(&mut rt_solo);
    let _first = take_cmd(&mut rt_solo);
    let _ = apply_events(
        &mut rt_solo,
        vec![PlatformFocusEvent::TabbedOut { view: solo.id(), dir: FocusDir::Forward }],
    );
    assert!(matches!(
        take_cmd(&mut rt_solo),
        Some(ResponderCommand::Enter { view, dir: FocusDir::Forward, .. }) if view == solo.id()
    ));
}