//! Tests for `SharedWindowSpec::popup_host` and `SharedWindowSpec::popup_host_with_key` (#14028).

use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;

use crate::{
    App, AppSpec, Cx, El, Env, Ime, Key, KeyEvent, Mods, PhysicalInput, Runtime, SharedWindowSpec,
    TextEdit, TextStyle, Tx, el, text_input,
};

use super::super::super::{
    PopupDismissReason, PopupHost, PopupId, PopupNotification, PopupOutcome, PopupPlacement,
    PopupSpec,
};

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
}

fn plain_popup_spec() -> PopupSpec {
    PopupSpec::new(PopupPlacement::at_point(40.0, 100.0, (200.0, 100.0)))
        .dismiss_on_outside_click(false)
        .dismiss_on_parent_deactivate(false)
}

#[test]
fn shared_window_spec_popup_host_stays_send_for_non_send_state() {
    fn assert_send<T: Send>() {}
    struct NotSend {
        _rc: Rc<Cell<u32>>,
        host: PopupHost,
    }
    fn view(_: &NotSend, _: &mut Cx<NotSend>) -> El {
        el()
    }
    assert_send::<SharedWindowSpec<NotSend>>();
    let _a = SharedWindowSpec::new("a", "A", (200.0, 120.0), view).popup_host(|s| &mut s.host);
    let _b = SharedWindowSpec::new("b", "B", (200.0, 120.0), view)
        .popup_host_with_key(|s, _key| &mut s.host);
}

#[test]
fn shared_window_popup_host_routes_keys_text_ime_modifiers_and_scroll_multiplier() {
    #[derive(Default)]
    struct State {
        hosts: [PopupHost; 2],
        popups: [Option<PopupId>; 2],
        keys: [Vec<Key>; 2],
        focus: [Vec<bool>; 2],
        second_text: TextEdit,
        second_mods: Vec<Mods>,
    }

    fn win_view(_: &State, _: &mut Cx<State>) -> El {
        el().w_full().h_full()
    }

    fn popup_view<const N: usize>(s: &State, _: &mut Cx<State>) -> El {
        let root = el().w_full().h_full().child(
            el().key("box")
                .role("button")
                .label("box")
                .absolute(0.0, 0.0)
                .size(180.0, 40.0)
                .focusable(true)
                .on_key(|s: &mut State, ev: &KeyEvent, _: &mut Tx| {
                    s.keys[N].push(ev.key.clone());
                    true
                })
                .on_focus_change(|s: &mut State, has: bool, _: &mut Tx| {
                    s.focus[N].push(has);
                }),
        );
        if N == 1 {
            root.child(
                text_input(&s.second_text, TextStyle::new(14.0, 400.0))
                    .key("field")
                    .label("field")
                    .single_line()
                    .absolute(8.0, 48.0)
                    .size(160.0, 28.0)
                    .on_edit(|s: &mut State| &mut s.second_text),
            )
        } else {
            root
        }
    }

    let mut app = App::new(AppSpec::new("first", (400.0, 300.0), State::default, win_view))
        .trackpad_scroll_multiplier(2.5)
        .popup_host(|s| &mut s.hosts[0]);
    let _second = app.shared_window(
        SharedWindowSpec::new("second", "Second", (400.0, 300.0), win_view)
            .popup_host(|s| &mut s.hosts[1])
            .on_mods(|s, mods, _| s.second_mods.push(mods)),
    );

    let mut rt = app.headless_runtime((400.0, 300.0), Env::default());
    settle(&mut rt);
    rt.with_window("second", settle).expect("second window");

    // Secondary window's PopupHost inherits App::trackpad_scroll_multiplier.
    assert_eq!(rt.state.hosts[1].trackpad_scroll_multiplier(), 2.5);

    // Open a shared popup on each window.
    rt.update(|s, _| {
        if let PopupOutcome::Native(h) = s.hosts[0].open_shared(&plain_popup_spec(), popup_view::<0>)
        {
            s.popups[0] = Some(h.id());
        }
        if let PopupOutcome::Native(h) = s.hosts[1].open_shared(&plain_popup_spec(), popup_view::<1>)
        {
            s.popups[1] = Some(h.id());
        }
    });
    settle(&mut rt);
    rt.with_window("second", settle).expect("second window");

    let first_id = rt.state.popups[0].expect("first popup opened");
    let second_id = rt.state.popups[1].expect("second popup opened");
    assert_eq!(
        rt.state.hosts[1]
            .content_core_mut(second_id)
            .expect("second popup core")
            .trackpad_scroll_multiplier(),
        2.5
    );

    // Click the focusable box in the second window's popup and press `a` on the second window.
    rt.state.hosts[1].simulate_click_key(second_id, "box").expect("click second popup box");
    rt.with_window("second", |w| {
        settle(w);
        assert!(w.core().shared_popup_owns_focus());
        w.key(KeyEvent { key: Key::Text("a".into()), mods: Mods::default() });
        w.frame(1.0 / 60.0);
    })
    .expect("second window");

    assert_eq!(rt.state.focus[1].last(), Some(&true));
    assert_eq!(rt.state.keys[1], vec![Key::Text("a".into())]);
    assert!(rt.state.keys[0].is_empty());

    // Keys sent to the first window go to the first window's own popup, not the second's.
    rt.state.hosts[0].simulate_click_key(first_id, "box").expect("click first popup box");
    settle(&mut rt);
    rt.key(KeyEvent { key: Key::Text("z".into()), mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.keys[0], vec![Key::Text("z".into())]);
    assert_eq!(rt.state.keys[1], vec![Key::Text("a".into())]);

    // Text input, IME cursor area, and IME preedit/commit route into the second window's popup.
    rt.with_window("second", |w| {
        w.update(|_, tx| tx.focus("field", true));
        settle(w);
        w.key(KeyEvent { key: Key::Text("b".into()), mods: Mods::default() });
        w.frame(1.0 / 60.0);
        let area = w.window_ime_area().expect("popup IME area exposed on second window");
        assert!(area[0] >= 40.0 && area[1] >= 100.0, "unexpected translated IME area: {area:?}");
        w.ime(Ime::Preedit("ni".into(), Some((2, 2)), Vec::new()));
        w.frame(1.0 / 60.0);
        assert!(w.state.second_text.is_composing());
        w.ime(Ime::Commit("你".into()));
        w.frame(1.0 / 60.0);

        // Modifier changes while the popup owns focus fire `SharedWindowSpec::on_mods` at once.
        w.state.second_mods.clear();
        let shift = Mods { shift: true, ..Mods::default() };
        let none = Mods::default();
        assert!(w.physical_observation(PhysicalInput::Modifiers(shift)));
        w.frame(1.0 / 60.0);
        assert!(w.physical_observation(PhysicalInput::Modifiers(none)));
        w.frame(1.0 / 60.0);
        assert_eq!(w.state.second_mods, vec![shift, none]);
    })
    .expect("second window");

    assert!(!rt.state.second_text.is_composing());
    assert_eq!(rt.state.second_text.text.as_str(), "b你");
}

#[test]
fn shared_window_popup_host_with_key_dynamic_open_and_dismiss_before_on_close() {
    #[derive(Default)]
    struct State {
        hosts: HashMap<String, PopupHost>,
        popups: HashMap<String, PopupId>,
        keys: Vec<(&'static str, Key)>,
        closed_reasons: Vec<(String, PopupDismissReason)>,
    }

    fn win_view(_: &State, _: &mut Cx<State>) -> El {
        el().w_full().h_full()
    }

    fn popup_for(tag: &'static str) -> El {
        el().w_full().h_full().child(
            el().key("box")
                .role("button")
                .label("box")
                .size(160.0, 60.0)
                .focusable(true)
                .on_key(move |s: &mut State, ev: &KeyEvent, _: &mut Tx| {
                    s.keys.push((tag, ev.key.clone()));
                    true
                }),
        )
    }

    fn popup_a(_: &State, _: &mut Cx<State>) -> El {
        popup_for("doc-a")
    }

    fn popup_b(_: &State, _: &mut Cx<State>) -> El {
        popup_for("doc-b")
    }

    fn host_for_key<'a>(s: &'a mut State, key: &str) -> &'a mut PopupHost {
        s.hosts.get_mut(key).expect("popup host for open shared window")
    }

    fn on_close(s: &mut State, tx: &mut Tx) {
        let Some(key) = tx.window_key().map(str::to_owned) else { return };
        if let Some(mut host) = s.hosts.remove(&key) {
            for note in host.take_notifications() {
                if let PopupNotification::Dismissed { reason, .. } = note {
                    s.closed_reasons.push((key.clone(), reason));
                }
            }
        }
    }

    let app = App::new(AppSpec::new("main", (400.0, 300.0), State::default, win_view));
    let mut rt = app.headless_runtime((400.0, 300.0), Env::default());
    settle(&mut rt);

    rt.update(|s, tx| {
        for key in ["doc-a", "doc-b"] {
            s.hosts.insert(key.to_owned(), PopupHost::new());
            let _ = tx.open_shared_window(
                SharedWindowSpec::new(key, key, (320.0, 240.0), win_view)
                    .popup_host_with_key(host_for_key)
                    .on_close(on_close),
            );
        }
    });
    settle(&mut rt);

    for (key, view) in [
        ("doc-a", popup_a as fn(&State, &mut Cx<State>) -> El),
        ("doc-b", popup_b as fn(&State, &mut Cx<State>) -> El),
    ] {
        rt.with_window(key, |w| {
            w.update(|s, tx| {
                let host = s.hosts.get_mut(key).expect("host");
                if let PopupOutcome::Native(h) = host.open_shared(&plain_popup_spec(), view) {
                    s.popups.insert(key.to_owned(), h.id());
                }
                tx.focus("box", true);
            });
            settle(w);
        })
        .expect("dynamic shared window");
    }

    rt.with_window("doc-a", |w| {
        w.key(KeyEvent { key: Key::Text("a".into()), mods: Mods::default() });
        w.frame(1.0 / 60.0);
    })
    .expect("doc-a");
    rt.with_window("doc-b", |w| {
        w.key(KeyEvent { key: Key::Text("b".into()), mods: Mods::default() });
        w.frame(1.0 / 60.0);
    })
    .expect("doc-b");
    assert_eq!(
        rt.state.keys,
        vec![("doc-a", Key::Text("a".into())), ("doc-b", Key::Text("b".into()))]
    );

    // Closing `doc-a` dismisses its popup with `ParentClosed` before `on_close` removes its host,
    // leaving `doc-b`'s popup open and still receiving keys.
    assert!(rt.request_close_window("doc-a"));
    assert!(!rt.state.hosts.contains_key("doc-a"));
    assert_eq!(
        rt.state.closed_reasons,
        vec![("doc-a".to_owned(), PopupDismissReason::ParentClosed)]
    );

    rt.with_window("doc-b", |w| {
        w.key(KeyEvent { key: Key::Text("c".into()), mods: Mods::default() });
        w.frame(1.0 / 60.0);
    })
    .expect("doc-b still open");
    assert_eq!(rt.state.keys.last(), Some(&("doc-b", Key::Text("c".into()))));
}

#[test]
fn shared_window_keep_running_close_dismisses_popup_and_clears_focus() {
    #[derive(Default)]
    struct State {
        host: PopupHost,
        popup: Option<PopupId>,
        text: TextEdit,
    }

    fn win_view(_: &State, _: &mut Cx<State>) -> El {
        el().w_full().h_full()
    }

    fn popup_view(s: &State, _: &mut Cx<State>) -> El {
        el().w_full().h_full().child(
            text_input(&s.text, TextStyle::new(14.0, 400.0))
                .key("field")
                .label("field")
                .single_line()
                .size(160.0, 28.0)
                .on_edit(|s: &mut State| &mut s.text),
        )
    }

    let mut app = App::new(AppSpec::new("main", (400.0, 300.0), State::default, win_view));
    let handle = app.shared_window(
        SharedWindowSpec::new("palette", "Palette", (320.0, 240.0), win_view)
            .keep_running()
            .popup_host(|s| &mut s.host),
    );
    let mut rt = app.headless_runtime((400.0, 300.0), Env::default());
    settle(&mut rt);

    rt.with_window("palette", |w| {
        w.update(|s, tx| {
            if let PopupOutcome::Native(h) = s.host.open_shared(&plain_popup_spec(), popup_view) {
                s.popup = Some(h.id());
            }
            tx.focus("field", true);
        });
        settle(w);
        assert!(w.core().shared_popup_owns_focus());
        assert!(w.window_ime_area().is_some());
    })
    .expect("palette");

    let id = rt.state.popup.expect("popup opened");
    assert!(rt.request_close_window("palette"));
    assert!(rt.state.host.take_notifications().contains(&PopupNotification::Dismissed {
        id,
        reason: PopupDismissReason::ParentClosed,
    }));

    handle.open();
    settle(&mut rt);
    rt.with_window("palette", |w| {
        assert!(!w.core().shared_popup_owns_focus());
        assert!(w.window_ime_area().is_none());
    })
    .expect("reopened palette");
}
