//! Tests for shared-state `PopupHost` popups (`open_shared`, `poll_shared`, `App::popup_host`)
//! (#13725).

use std::cell::Cell;
use std::rc::Rc;

use crate::{App, AppSpec, Color, Cx, El, Env, Key, KeyEvent, Mods, Tx, el, text};

use super::super::{
    PopupDismissReason, PopupHost, PopupId, PopupNotification, PopupOutcome, PopupPlacement,
    PopupSpec,
};

const BG: Color = Color { r: 0.1, g: 0.1, b: 0.2, a: 1.0 };
const GREEN: Color = Color { r: 0.0, g: 0.7, b: 0.2, a: 1.0 };

#[test]
fn shared_popup_syncs_window_and_popup_both_ways_via_app_popup_host() {
    #[derive(Default)]
    struct State {
        host: PopupHost,
        count: u32,
        popup_id: Option<PopupId>,
        window_seen: Rc<Cell<u32>>,
        popup_seen: Rc<Cell<u32>>,
        dismissed: Vec<PopupDismissReason>,
    }

    fn add(s: &mut State, _: &mut Tx) {
        s.count += 1;
    }

    fn popup_view(s: &State, _: &mut Cx<State>) -> El {
        s.popup_seen.set(s.count);
        el().w_full().h_full().fill(GREEN).child(
            el().key("popup-add")
                .role("button")
                .label(format!("Add ({})", s.count))
                .absolute(10.0, 10.0)
                .size(120.0, 30.0)
                .on_press(add)
                .child(text(format!("count={}", s.count))),
        )
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        s.window_seen.set(s.count);
        el().w_full()
            .h_full()
            .fill(BG)
            .child(
                el().key("open-popup")
                    .role("button")
                    .absolute(20.0, 20.0)
                    .size(100.0, 30.0)
                    .on_press(|s: &mut State, _: &mut Tx| {
                        let spec =
                            PopupSpec::new(PopupPlacement::at_point(20.0, 70.0, (200.0, 100.0)));
                        if let PopupOutcome::Native(h) = s.host.open_shared(&spec, popup_view) {
                            s.popup_id = Some(h.id());
                        }
                    }),
            )
            .child(
                el().key("win-add")
                    .role("button")
                    .absolute(140.0, 20.0)
                    .size(100.0, 30.0)
                    .on_press(add),
            )
    }

    fn poll(s: &mut State, _: f64, _: &mut Tx) -> bool {
        for note in s.host.poll_events() {
            if let PopupNotification::Dismissed { reason, .. } = note {
                s.dismissed.push(reason);
            }
        }
        false
    }

    let app = App::new(AppSpec {
        poll: Some(poll),
        ..AppSpec::new("shared-popup", (420.0, 260.0), State::default, view)
    })
    .popup_host(|s| &mut s.host);

    let mut rt = app.headless_runtime((420.0, 260.0), Env::default());
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.window_seen.get(), 0);

    // Step 1: press "Add 1" in the window -> count = 1.
    rt.click("win-add");
    assert_eq!(rt.state.count, 1);
    assert_eq!(rt.state.window_seen.get(), 1);

    // Step 2: press "Popup" -> popup opens and immediately shows 1.
    rt.click("open-popup");
    let id = rt.state.popup_id.expect("shared popup opened");
    assert!(rt.state.host.has_shared_popups());
    assert_eq!(rt.state.popup_seen.get(), 1);

    // Step 3: press "Add 1" in the popup -> both show 2 on the next frame.
    rt.state
        .host
        .simulate_click_key(id, "popup-add")
        .expect("queue popup click");
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.count, 2);
    assert_eq!(rt.state.popup_seen.get(), 2);
    assert_eq!(rt.state.window_seen.get(), 2);

    // Step 4: press "Add 1" in the window -> both show 3 in the same frame.
    rt.click("win-add");
    assert_eq!(rt.state.count, 3);
    assert_eq!(rt.state.window_seen.get(), 3);
    assert_eq!(rt.state.popup_seen.get(), 3);

    // `update_popup_state` never panics on a shared popup and returns false.
    assert!(!rt.state.host.update_popup_state::<State>(id, |s| s.count = 99));
    assert_eq!(rt.state.count, 3);

    // Escape dismisses the shared popup and delivers Dismissed to the app's poll.
    assert!(rt.state.host.simulate_key(id, KeyEvent { key: Key::Escape, mods: Mods::default() }));
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.host.has_live_popups());
    assert_eq!(rt.state.dismissed, vec![PopupDismissReason::Escape]);
}

#[test]
fn shared_popup_handler_can_open_submenu_dismiss_self_and_reenter_poll_safely() {
    struct State {
        host: PopupHost,
        count: u32,
        root_id: Option<PopupId>,
        sub_id: Option<PopupId>,
        root_seen: Rc<Cell<u32>>,
        sub_seen: Rc<Cell<u32>>,
        reentrant_empty: bool,
    }

    fn sub_view(s: &State, _: &mut Cx<State>) -> El {
        s.sub_seen.set(s.count);
        el().w_full()
            .h_full()
            .child(
                el().key("sub-inc")
                    .absolute(0.0, 0.0)
                    .size(80.0, 30.0)
                    .on_press(|s: &mut State, _: &mut Tx| {
                        s.count += 10;
                        let (notes, changed) = PopupHost::poll_shared(s, |s| &mut s.host);
                        s.reentrant_empty = notes.is_empty() && !changed;
                    }),
            )
            .child(
                el().key("sub-close")
                    .absolute(0.0, 30.0)
                    .size(80.0, 30.0)
                    .on_press(|s: &mut State, _: &mut Tx| {
                        if let Some(id) = s.sub_id {
                            s.host.dismiss(id, PopupDismissReason::Programmatic);
                        }
                    }),
            )
    }

    fn root_view(s: &State, _: &mut Cx<State>) -> El {
        s.root_seen.set(s.count);
        el().w_full().h_full().child(
            el().key("open-sub")
                .absolute(0.0, 0.0)
                .size(100.0, 30.0)
                .on_press(|s: &mut State, _: &mut Tx| {
                    if let Some(root) = s.root_id {
                        let spec = PopupSpec::nested(
                            root,
                            PopupPlacement::at_point(100.0, 0.0, (100.0, 80.0)),
                        );
                        if let PopupOutcome::Native(h) = s.host.open_shared(&spec, sub_view) {
                            s.sub_id = Some(h.id());
                        }
                    }
                }),
        )
    }

    let mut s = State {
        host: PopupHost::simulated((400.0, 300.0)),
        count: 1,
        root_id: None,
        sub_id: None,
        root_seen: Rc::new(Cell::new(0)),
        sub_seen: Rc::new(Cell::new(0)),
        reentrant_empty: false,
    };

    let root = s
        .host
        .open_shared(
            &PopupSpec::new(PopupPlacement::at_point(10.0, 10.0, (100.0, 60.0))),
            root_view,
        )
        .into_handle()
        .expect("root opens");
    s.root_id = Some(root.id());
    let _ = PopupHost::poll_shared(&mut s, |s| &mut s.host);
    assert_eq!(s.root_seen.get(), 1);

    // Opening a submenu from inside the root popup's handler works without RefCell panics.
    s.host.simulate_click_key(root.id(), "open-sub").expect("click open-sub");
    let _ = PopupHost::poll_shared(&mut s, |s| &mut s.host);
    let sub = s.sub_id.expect("submenu opened from handler");
    assert_eq!(s.sub_seen.get(), 1);

    // Mutating `count` in the submenu updates BOTH submenu and root popup, and re-entrant
    // `poll_shared` is a safe no-op.
    s.host.simulate_click_key(sub, "sub-inc").expect("click sub-inc");
    let (_, mutated) = PopupHost::poll_shared(&mut s, |s| &mut s.host);
    assert!(mutated);
    assert!(s.reentrant_empty);
    assert_eq!(s.count, 11);
    assert_eq!(s.sub_seen.get(), 11);
    assert_eq!(s.root_seen.get(), 11);

    // Dismissing self from inside the submenu's handler leaves the root popup live.
    s.host.simulate_click_key(sub, "sub-close").expect("click sub-close");
    let (notes, _) = PopupHost::poll_shared(&mut s, |s| &mut s.host);
    assert!(notes.iter().any(|n| matches!(
        n,
        PopupNotification::Dismissed { id, reason: PopupDismissReason::Programmatic } if *id == sub
    )));
    assert_eq!(s.host.live_ids(), vec![root.id()]);
}

mod unified_focus {
    use super::*;
    use crate::{Ime, Runtime, TextEdit, TextStyle, text_input};
    use super::super::super::PopupGrabPolicy;

    #[derive(Default)]
    struct FocusState {
        host: PopupHost,
        popup: Option<PopupId>,
        second_popup: Option<PopupId>,
        window_text: TextEdit,
        popup_text: TextEdit,
        second_text: TextEdit,
        dismissed: Vec<PopupDismissReason>,
    }

    fn btn(key: &'static str, x: f32, y: f32) -> El {
        el().key(key)
            .role("button")
            .label(key)
            .absolute(x, y)
            .size(90.0, 28.0)
            .focusable(true)
            .child(text(key))
    }

    fn input_field(
        edit: &TextEdit,
        key: &'static str,
        x: f32,
        y: f32,
        get: fn(&mut FocusState) -> &mut TextEdit,
    ) -> El {
        text_input(edit, TextStyle::new(14.0, 400.0))
            .key(key)
            .label(key)
            .single_line()
            .absolute(x, y)
            .size(160.0, 28.0)
            .on_edit(get)
    }

    fn second_popup_view(s: &FocusState, _: &mut Cx<FocusState>) -> El {
        el().w_full().h_full().fill(GREEN).child(input_field(
            &s.second_text,
            "second-field",
            8.0,
            8.0,
            |s| &mut s.second_text,
        ))
    }

    fn popup_view(s: &FocusState, _: &mut Cx<FocusState>) -> El {
        el().w_full()
            .h_full()
            .fill(GREEN)
            .child(input_field(&s.popup_text, "popup-field", 10.0, 10.0, |s| {
                &mut s.popup_text
            }))
            .child(
                btn("focus-window", 10.0, 46.0)
                    .on_press(|_: &mut FocusState, tx: &mut Tx| tx.focus("window-field", true)),
            )
            .child(
                btn("focus-self", 110.0, 46.0)
                    .on_press(|_: &mut FocusState, tx: &mut Tx| tx.focus("popup-field", true)),
            )
            .child(
                btn("focus-second", 10.0, 80.0)
                    .on_press(|_: &mut FocusState, tx: &mut Tx| tx.focus("second-field", true)),
            )
            .child(
                btn("focus-missing", 110.0, 80.0)
                    .on_press(|_: &mut FocusState, tx: &mut Tx| tx.focus("does-not-exist", true)),
            )
    }

    fn open_popup(s: &mut FocusState, grab: PopupGrabPolicy) {
        let spec = PopupSpec::new(PopupPlacement::at_point(40.0, 100.0, (220.0, 120.0)))
            .grab(grab)
            .dismiss_on_outside_click(false);
        if let PopupOutcome::Native(h) = s.host.open_shared(&spec, popup_view) {
            s.popup = Some(h.id());
        }
    }

    fn window_view(s: &FocusState, _: &mut Cx<FocusState>) -> El {
        el().w_full()
            .h_full()
            .fill(BG)
            .child(
                btn("open-plain", 10.0, 10.0)
                    .on_press(|s: &mut FocusState, _: &mut Tx| open_popup(s, PopupGrabPolicy::None)),
            )
            .child(btn("open-grab", 110.0, 10.0).on_press(|s: &mut FocusState, _: &mut Tx| {
                open_popup(s, PopupGrabPolicy::PreferGrab);
            }))
            .child(btn("open-and-focus", 210.0, 10.0).on_press(
                |s: &mut FocusState, tx: &mut Tx| {
                    open_popup(s, PopupGrabPolicy::None);
                    tx.focus("popup-field", true);
                },
            ))
            .child(
                btn("focus-popup", 310.0, 10.0)
                    .on_press(|_: &mut FocusState, tx: &mut Tx| tx.focus("popup-field", true)),
            )
            .child(btn("open-second", 310.0, 50.0).on_press(|s: &mut FocusState, _: &mut Tx| {
                let spec = PopupSpec::new(PopupPlacement::at_point(270.0, 100.0, (180.0, 60.0)))
                    .grab(PopupGrabPolicy::None)
                    .dismiss_on_outside_click(false);
                if let PopupOutcome::Native(h) = s.host.open_shared(&spec, second_popup_view) {
                    s.second_popup = Some(h.id());
                }
            }))
            .child(input_field(&s.window_text, "window-field", 10.0, 50.0, |s| {
                &mut s.window_text
            }))
    }

    fn poll(s: &mut FocusState, _: f64, _: &mut Tx) -> bool {
        for note in s.host.poll_events() {
            if let PopupNotification::Dismissed { reason, .. } = note {
                s.dismissed.push(reason);
            }
        }
        false
    }

    fn start(open_btn: &str) -> Runtime<FocusState> {
        let app = App::new(AppSpec {
            poll: Some(poll),
            ..AppSpec::new("shared-focus", (480.0, 300.0), FocusState::default, window_view)
        })
        .popup_host(|s| &mut s.host);
        let mut rt = app.headless_runtime((480.0, 300.0), Env::default());
        for _ in 0..2 {
            rt.frame(1.0 / 60.0);
        }
        rt.click(open_btn);
        for _ in 0..2 {
            rt.frame(1.0 / 60.0);
        }
        rt
    }

    fn is_focused_in_window(rt: &Runtime<FocusState>, key: &str) -> bool {
        rt.elements()
            .iter()
            .any(|e| e.key.as_deref() == Some(key) && e.focused)
    }

    fn is_focused_in_popup(rt: &Runtime<FocusState>, id: PopupId, key: &str) -> bool {
        rt.state
            .host
            .popup_elements(id)
            .iter()
            .any(|e| e.key.as_deref() == Some(key) && e.focused)
    }

    #[test]
    fn window_handler_focuses_shared_popup_and_blurs_window() {
        let mut rt = start("open-plain");
        let id = rt.state.popup.expect("popup");
        rt.click("window-field");
        rt.frame(1.0 / 60.0);
        assert!(is_focused_in_window(&rt, "window-field"));

        rt.click("focus-popup");
        for _ in 0..2 {
            rt.frame(1.0 / 60.0);
        }
        assert!(is_focused_in_popup(&rt, id, "popup-field"));
        assert!(!rt.has_focus(), "window must blur when shared popup takes focus");
    }

    #[test]
    fn open_shared_and_focus_in_same_handler_focuses_popup_field() {
        let mut rt = start("open-and-focus");
        let id = rt.state.popup.expect("popup");
        assert!(is_focused_in_popup(&rt, id, "popup-field"));
        assert!(!rt.has_focus());

        rt.key(KeyEvent { key: Key::Text("z".into()), mods: Mods::default() });
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.popup_text.text.as_str(), "z");
    }

    #[test]
    fn ungrabbed_shared_popup_receives_window_keys_ime_and_escape() {
        let mut rt = start("open-plain");
        let id = rt.state.popup.expect("popup");

        rt.state.host.simulate_click_key(id, "focus-self").expect("click focus-self");
        for _ in 0..2 {
            rt.frame(1.0 / 60.0);
        }
        assert!(is_focused_in_popup(&rt, id, "popup-field"));
        assert!(!rt.has_focus());

        // Plain text key arriving on the parent window lands in the popup's text field.
        rt.key(KeyEvent { key: Key::Text("b".into()), mods: Mods::default() });
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.popup_text.text.as_str(), "b");
        assert_eq!(rt.state.window_text.text.as_str(), "");

        // IME cursor area is translated into parent-window coordinates (popup sits at 40, 100).
        let area = rt.window_ime_area().expect("popup IME area exposed on parent window");
        assert!(area[0] >= 40.0 && area[1] >= 100.0, "unexpected translated IME area: {area:?}");

        // IME preedit and commit arriving on the parent window route to the popup's field.
        rt.ime(Ime::Preedit("ni".into(), Some((2, 2)), Vec::new()));
        rt.frame(1.0 / 60.0);
        assert!(rt.state.popup_text.is_composing());
        rt.ime(Ime::Commit("你".into()));
        rt.frame(1.0 / 60.0);
        assert!(!rt.state.popup_text.is_composing());
        assert_eq!(rt.state.popup_text.text.as_str(), "b你");

        // Escape while `popup-field` is focused is consumed by `TextEdit` to blur the field.
        rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
        rt.frame(1.0 / 60.0);
        assert!(!is_focused_in_popup(&rt, id, "popup-field"));
        assert!(rt.window_ime_area().is_none());
        assert!(rt.state.host.has_live_popups());

        // Unhandled Escape while a non-input popup control is focused dismisses the shared popup.
        rt.state.host.simulate_click_key(id, "focus-missing").expect("click focus-missing");
        rt.frame(1.0 / 60.0);
        assert!(is_focused_in_popup(&rt, id, "focus-missing"));
        rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
        rt.frame(1.0 / 60.0);
        assert!(!rt.state.host.has_live_popups());
        assert_eq!(rt.state.dismissed, vec![PopupDismissReason::Escape]);
    }

    #[test]
    fn popup_handler_focuses_window_and_routes_keys_for_plain_and_grabbed_popups() {
        // Plain (ungrabbed): keys arrive on the parent window.
        let mut rt = start("open-plain");
        let id = rt.state.popup.expect("popup");
        rt.state.host.simulate_click_key(id, "focus-window").expect("click focus-window");
        for _ in 0..2 {
            rt.frame(1.0 / 60.0);
        }
        assert!(is_focused_in_window(&rt, "window-field"));
        assert!(!is_focused_in_popup(&rt, id, "focus-window"));
        rt.key(KeyEvent { key: Key::Text("c".into()), mods: Mods::default() });
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.window_text.text.as_str(), "c");

        // Grabbed: keys arrive on the popup surface and forward back to the focused window field.
        let mut rt = start("open-grab");
        let id = rt.state.popup.expect("popup");
        rt.state.host.simulate_click_key(id, "focus-window").expect("click focus-window");
        for _ in 0..2 {
            rt.frame(1.0 / 60.0);
        }
        assert!(is_focused_in_window(&rt, "window-field"));
        assert!(!is_focused_in_popup(&rt, id, "focus-window"));
        assert!(rt.state.host.simulate_key(
            id,
            KeyEvent { key: Key::Text("c".into()), mods: Mods::default() },
        ));
        for _ in 0..2 {
            rt.frame(1.0 / 60.0);
        }
        assert_eq!(rt.state.window_text.text.as_str(), "c");
        assert_eq!(rt.state.popup_text.text.as_str(), "");

        // Plain Escape on the grabbing popup still dismisses it.
        assert!(rt.state.host.simulate_key(
            id,
            KeyEvent { key: Key::Escape, mods: Mods::default() },
        ));
        rt.frame(1.0 / 60.0);
        assert!(!rt.state.host.has_live_popups());
    }

    #[test]
    fn focus_moves_between_shared_popups_and_missing_key_is_a_noop() {
        let mut rt = start("open-plain");
        let first = rt.state.popup.expect("first popup");
        rt.click("open-second");
        rt.frame(1.0 / 60.0);
        let second = rt.state.second_popup.expect("second popup");

        rt.state.host.simulate_click_key(first, "focus-second").expect("click focus-second");
        for _ in 0..2 {
            rt.frame(1.0 / 60.0);
        }
        assert!(is_focused_in_popup(&rt, second, "second-field"));
        assert!(!is_focused_in_popup(&rt, first, "focus-second"));
        assert!(!rt.has_focus());

        rt.key(KeyEvent { key: Key::Text("2".into()), mods: Mods::default() });
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.second_text.text.as_str(), "2");

        // Focusing a nonexistent key from a popup does not loop or blur the popup's own focus.
        rt.state.host.simulate_click_key(first, "focus-missing").expect("click focus-missing");
        for _ in 0..3 {
            rt.frame(1.0 / 60.0);
        }
        assert!(is_focused_in_popup(&rt, first, "focus-missing"));
        assert!(!is_focused_in_popup(&rt, second, "second-field"));
        assert!(!rt.has_focus());

        // Clicking back into the parent window field blurs the popup immediately.
        rt.click("window-field");
        rt.frame(1.0 / 60.0);
        assert!(is_focused_in_window(&rt, "window-field"));
        assert!(!is_focused_in_popup(&rt, first, "focus-missing"));
        rt.key(KeyEvent { key: Key::Text("w".into()), mods: Mods::default() });
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.window_text.text.as_str(), "w");
    }
}
