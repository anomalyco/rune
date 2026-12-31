//! Unit tests verifying `PopupHost` flushes copy/paste requests and delivers async clipboard
//! replies for popup child runtimes (#13727).

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::popup::host::BackendKeyEvent;
use crate::{
    Cx, El, Key, KeyEvent, KeyModifierState, Mods, PhysicalKeyCode, PointerButton, TextEdit,
    TextStyle, Tx, el, text, text_input,
};

use super::*;

fn primary_mods() -> Mods {
    Mods {
        cmd: true,
        ctrl: !cfg!(target_os = "macos"),
        logo: cfg!(target_os = "macos"),
        ..Mods::default()
    }
}

fn key_ev(
    id: PopupId,
    serial: u32,
    physical: Option<PhysicalKeyCode>,
    key: Key,
    mods: Mods,
) -> BackendEvent {
    BackendEvent::KeyboardKey(Box::new(BackendKeyEvent {
        id,
        seat: 1,
        serial,
        physical,
        logical: Some(KeyEvent { key, mods }),
        text: None,
        consumed_mods: Mods::default(),
        logical_modifier: None,
        mods,
        modifier_state: KeyModifierState::default(),
        pressed: true,
        repeat: false,
    }))
}

fn push_click(shared: &Rc<RefCell<MockShared>>, id: PopupId, serial: u32, x: f32, y: f32) {
    let mut s = shared.borrow_mut();
    for (offset, pressed) in [(0, true), (1, false)] {
        s.pending_events.push_back(BackendEvent::PointerButton {
            id,
            seat: 1,
            serial: serial + offset,
            button: PointerButton::Primary,
            pressed,
            x,
            y,
        });
    }
}

fn present_count(shared: &Rc<RefCell<MockShared>>, id: PopupId) -> usize {
    shared
        .borrow()
        .ops
        .iter()
        .filter(|op| matches!(op, MockOp::PresentFrame { id: oid, .. } if *oid == id))
        .count()
}

#[test]
fn popup_text_field_paste_copy_and_tx_copy_round_trip() {
    #[derive(Default)]
    struct State {
        edit: TextEdit,
        observed: Rc<RefCell<String>>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        s.observed.borrow_mut().clone_from(&s.edit.text);
        el().w_full()
            .h_full()
            .child(
                el().key("copy-btn")
                    .absolute(20.0, 20.0)
                    .size(120.0, 30.0)
                    .on_press(|_: &mut State, tx: &mut Tx| tx.copy("popup button"))
                    .child(text("copy")),
            )
            .child(
                text_input(&s.edit, TextStyle::new(14.0, 400.0))
                    .key("field")
                    .single_line()
                    .absolute(20.0, 60.0)
                    .size(180.0, 28.0)
                    .on_edit(|s: &mut State| &mut s.edit)
                    .autofocus(),
            )
    }

    let (mut host, shared) = host_with_mock();
    let clipboard = crate::clipboard::memory();
    clipboard.set_text("outside");
    host.use_memory_clipboard(&clipboard);

    let observed = Rc::new(RefCell::new(String::new()));
    let obs_init = Rc::clone(&observed);
    let rect = PopupAnchorRect::new(20.0, 110.0, 220.0, 100.0);
    let spec = PopupSpec::new(PopupPlacement::at_point(20.0, 110.0, (220.0, 100.0)));
    let popup = host
        .open_stateful(
            &spec,
            move |_| State {
                edit: TextEdit::default(),
                observed: obs_init,
            },
            view,
        )
        .into_handle()
        .expect("native popup");
    let id = popup.id();
    map_popup(&mut host, &shared, id, rect, 1);

    // Focus the popup and type "p", then paste "outside" with Ctrl/Cmd+V.
    {
        let mut s = shared.borrow_mut();
        s.pending_events
            .push_back(BackendEvent::KeyboardFocus { id, focused: true });
        s.pending_events.push_back(key_ev(
            id,
            2,
            Some(PhysicalKeyCode::KeyP),
            Key::Text("p".into()),
            Mods::default(),
        ));
        s.pending_events.push_back(key_ev(
            id,
            3,
            Some(PhysicalKeyCode::KeyV),
            Key::Command('v'),
            primary_mods(),
        ));
    }
    let _ = host.poll_events();
    assert_eq!(&*observed.borrow(), "poutside");
    assert!(
        host.content_core_mut(id)
            .expect("live popup")
            .take_paste_requests()
            .is_empty(),
        "paste request must be drained by PopupHost"
    );

    // Select all and copy with Ctrl/Cmd+A, Ctrl/Cmd+C.
    {
        let mut s = shared.borrow_mut();
        s.pending_events.push_back(key_ev(
            id,
            4,
            Some(PhysicalKeyCode::KeyA),
            Key::Command('a'),
            primary_mods(),
        ));
        s.pending_events.push_back(key_ev(
            id,
            5,
            Some(PhysicalKeyCode::KeyC),
            Key::Command('c'),
            primary_mods(),
        ));
    }
    let _ = host.poll_events();
    assert_eq!(
        clipboard.text().as_deref().map(String::as_str),
        Some("poutside")
    );
    assert!(
        host.content_core_mut(id)
            .expect("live popup")
            .copy_request
            .is_none(),
        "copy request must be drained by PopupHost"
    );

    // Press the `tx.copy` button inside the popup.
    push_click(&shared, id, 6, 40.0, 30.0);
    let _ = host.poll_events();
    assert_eq!(
        clipboard.text().as_deref().map(String::as_str),
        Some("popup button")
    );
}

#[test]
fn popup_tx_copy_flushes_before_same_handler_close() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        el().w_full().h_full().child(
            el().key("copy-close")
                .absolute(0.0, 0.0)
                .size(120.0, 40.0)
                .on_press(|_: &mut (), tx: &mut Tx| {
                    tx.copy("copied before close");
                    tx.close_window();
                })
                .child(text("copy and close")),
        )
    }

    let (mut host, shared) = host_with_mock();
    let clipboard = crate::clipboard::memory();
    host.use_memory_clipboard(&clipboard);

    let rect = PopupAnchorRect::new(0.0, 0.0, 120.0, 40.0);
    let spec = PopupSpec::new(PopupPlacement::at_point(0.0, 0.0, (120.0, 40.0)));
    let id = host
        .open_stateful(&spec, |_| (), view)
        .into_handle()
        .expect("native popup")
        .id();
    map_popup(&mut host, &shared, id, rect, 1);

    push_click(&shared, id, 2, 20.0, 20.0);
    let notes = host.poll_events();
    assert!(
        notes
            .iter()
            .any(|n| matches!(n, PopupNotification::Dismissed { id: did, .. } if *did == id)),
        "popup should dismiss on tx.close_window"
    );
    assert_eq!(
        clipboard.text().as_deref().map(String::as_str),
        Some("copied before close")
    );
}

#[test]
fn popup_async_clipboard_reply_wakes_and_stays_isolated_per_popup() {
    struct State {
        pasted: Rc<RefCell<Vec<String>>>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let count = s.pasted.borrow().len();
        el().w_full()
            .h_full()
            .on_paste(|s: &mut State, value, _| s.pasted.borrow_mut().push(value.to_owned()))
            .child(text(count.to_string()).key("count"))
    }

    let (mut host, shared) = host_with_mock();
    let clipboard = crate::clipboard::memory();
    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_cb = Arc::clone(&wakes);
    host.use_memory_clipboard(&clipboard);
    host.set_clipboard_waker_for_test(Arc::new(move || {
        wakes_cb.fetch_add(1, Ordering::SeqCst);
    }));

    let rect = PopupAnchorRect::new(0.0, 0.0, 120.0, 40.0);
    let spec = PopupSpec::new(PopupPlacement::at_point(0.0, 0.0, (120.0, 40.0)));
    let pasted_a = Rc::new(RefCell::new(Vec::new()));
    let pasted_b = Rc::new(RefCell::new(Vec::new()));
    let pa = Rc::clone(&pasted_a);
    let pb = Rc::clone(&pasted_b);
    let id_a = host
        .open_stateful(&spec, move |_| State { pasted: pa }, view)
        .into_handle()
        .expect("popup a")
        .id();
    let id_b = host
        .open_stateful(&spec, move |_| State { pasted: pb }, view)
        .into_handle()
        .expect("popup b")
        .id();
    map_popup(&mut host, &shared, id_a, rect, 1);
    map_popup(&mut host, &shared, id_b, rect, 2);
    let before_b = present_count(&shared, id_b);

    clipboard.set_text("async-for-b");
    assert!(host.trigger_clipboard_read_for_test(id_b));
    assert_eq!(wakes.load(Ordering::SeqCst), 1, "reply must invoke waker");

    let _ = host.poll_events();
    assert!(
        pasted_a.borrow().is_empty(),
        "sibling popup must not consume another popup's reply"
    );
    assert_eq!(&*pasted_b.borrow(), &["async-for-b".to_owned()]);
    assert!(
        present_count(&shared, id_b) > before_b,
        "popup b must present after applying an async clipboard reply"
    );
}
