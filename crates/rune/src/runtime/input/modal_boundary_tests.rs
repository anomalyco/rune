use crate::{
    Align, Cx, El, Env, Key, KeyEvent, Keymap, Mods, OverlayTarget, Runtime, Side, col, el,
};

const POPOVERS: OverlayTarget = OverlayTarget::new("popovers");

fn button(key: &str) -> El {
    el().key(key).size(100.0, 24.0).role("button").label(key).focusable(true)
}

fn focus_key<S: 'static>(rt: &mut Runtime<S>, key: &str) {
    rt.update(|_, tx| tx.focus(key, true));
    for _ in 0..3 {
        rt.frame(0.016);
    }
    let got = rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key);
    assert_eq!(got.as_deref(), Some(key), "expected focus on {key:?}");
}

fn press_enter<S: 'static>(rt: &mut Runtime<S>) {
    rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
    rt.frame(0.016);
}

fn press_ctrls<S: 'static>(rt: &mut Runtime<S>, keys: &[char]) {
    for &c in keys {
        rt.key(KeyEvent { key: Key::Command(c), mods: Mods { ctrl: true, ..Mods::default() } });
        rt.frame(0.016);
    }
}

#[test]
fn exempt_descendants_inside_scoped_modal_stop_at_modal_boundary() {
    #[derive(Default)]
    struct S {
        log: Vec<&'static str>,
    }

    fn view(_: &S, cx: &mut Cx<S>) -> El {
        cx.web_focus();
        let ex_pop = col()
            .key("ex-pop")
            .size(120.0, 40.0)
            .on_key(|s: &mut S, ev, _| {
                if ev.key == Key::Enter { s.log.push("ex-pop"); }
                false
            })
            .on_action_id("ex_pop.act", |s: &mut S, _| { s.log.push("ex-pop-act"); true })
            .child(button("ex-pop-btn"));
        let pop = col()
            .key("pop")
            .size(120.0, 40.0)
            .on_key(|s: &mut S, ev, _| {
                if ev.key == Key::Enter { s.log.push("pop"); }
                false
            })
            .on_action_id("pop.act", |s: &mut S, _| { s.log.push("pop-act"); true })
            .child(
                col().key("pop-ex")
                    .size(110.0, 30.0)
                    .modal_exempt(true)
                    .on_key(|s: &mut S, ev, _| {
                        if ev.key == Key::Enter { s.log.push("pop-ex"); }
                        false
                    })
                    .child(button("pop-ex-btn")),
            );
        let ex = col()
            .key("ex")
            .size(160.0, 60.0)
            .modal_exempt(true)
            .on_key(|s: &mut S, ev, _| {
                if ev.key == Key::Enter { s.log.push("ex"); }
                false
            })
            .on_action_id("ex.act", |s: &mut S, _| { s.log.push("ex-act"); true })
            .child(button("ex-btn").on_key(|s: &mut S, ev, _| {
                if ev.key == Key::Enter { s.log.push("ex-btn"); }
                false
            }))
            .child(button("ex-portal-trig").portal(POPOVERS, ex_pop));
        let m2 = col()
            .key("m2")
            .size(200.0, 140.0)
            .role("dialog")
            .modal(true, |_: &mut S| {})
            .modal_scope("pane")
            .on_key(|s: &mut S, ev, _| {
                if ev.key == Key::Enter { s.log.push("m2"); }
                false
            })
            .on_action_id("m2.act", |s: &mut S, _| { s.log.push("m2-act"); true })
            .child(ex)
            .child(button("portal-trig").portal(POPOVERS, pop))
            .child(button("m2-btn"));
        let m1 = col()
            .key("m1")
            .size(240.0, 180.0)
            .role("dialog")
            .modal(true, |_: &mut S| {})
            .modal_scope("pane")
            .on_key_preview(|s: &mut S, _, _| { s.log.push("m1-pre"); false })
            .on_key(|s: &mut S, _, _| { s.log.push("m1"); false })
            .on_action_id("m1.act", |s: &mut S, _| { s.log.push("m1-act"); true })
            .child(m2);
        let titlebar = col()
            .key("titlebar")
            .size(160.0, 32.0)
            .modal_exempt(true)
            .on_key(|s: &mut S, ev, _| {
                if ev.key == Key::Enter { s.log.push("tb"); }
                false
            })
            .on_action_id("tb.act", |s: &mut S, _| { s.log.push("tb-act"); true })
            .child(button("tb-btn"));
        let overlay_host = col()
            .key("overlay-host")
            .size(200.0, 120.0)
            .overlay_target(POPOVERS)
            .on_key(|s: &mut S, _, _| { s.log.push("host"); false })
            .on_action_id("host.act", |s: &mut S, _| { s.log.push("host-act"); true });
        col().key("root")
            .size(500.0, 500.0)
            .on_key_preview(|s: &mut S, ev, _| {
                if ev.key == Key::Enter { s.log.push("root-pre"); }
                false
            })
            .on_key(|s: &mut S, ev, _| {
                if ev.key == Key::Enter { s.log.push("root"); }
                false
            })
            .on_action_id("root.act", |s: &mut S, _| { s.log.push("root-act"); true })
            .child(col().key("pane").size(100.0, 40.0))
            .child(titlebar)
            .child(m1)
            .child(overlay_host)
    }

    let km = Keymap::new()
        .bind("ctrl+r", "root.act")
        .bind("ctrl+o", "m1.act")
        .bind("ctrl+g", "host.act")
        .bind("ctrl+k", "m2.act")
        .bind("ctrl+e", "ex.act")
        .bind("ctrl+p", "pop.act")
        .bind("ctrl+u", "ex_pop.act")
        .bind("ctrl+t", "tb.act");
    let mut rt = Runtime::new(S::default(), view, (500.0, 500.0), Env::new(true, 1.0)).with_keymap(km);
    for _ in 0..3 {
        rt.frame(0.016);
    }

    // Exempt button physically inside m2 reaches m2 and stops before m1/root.
    focus_key(&mut rt, "ex-btn");
    press_enter(&mut rt);
    press_ctrls(&mut rt, &['r', 'o', 'g', 'e', 'k']);
    assert_eq!(rt.state.log, ["ex-btn", "ex", "m2", "ex-act", "m2-act"]);

    // Exempt button inside a non-exempt portal owned by m2 bubbles to m2 and stops before m1/host/root.
    rt.update(|s, _| s.log.clear());
    focus_key(&mut rt, "pop-ex-btn");
    press_enter(&mut rt);
    press_ctrls(&mut rt, &['r', 'o', 'g', 'p']);
    assert_eq!(rt.state.log, ["pop-ex", "pop", "m2", "pop-act"]);

    // Button inside an exempt portal owned by an exempt node inside m2 also stops at m2 / portal boundary.
    rt.update(|s, _| s.log.clear());
    focus_key(&mut rt, "ex-pop-btn");
    press_enter(&mut rt);
    press_ctrls(&mut rt, &['r', 'o', 'g', 'u']);
    assert_eq!(rt.state.log, ["ex-pop", "ex", "m2", "ex-pop-act"]);

    // Exempt titlebar chrome outside m2 keeps normal bubbling and FocusLocal dispatch to root.
    rt.update(|s, _| s.log.clear());
    focus_key(&mut rt, "tb-btn");
    press_enter(&mut rt);
    press_ctrls(&mut rt, &['t', 'r']);
    assert_eq!(rt.state.log, ["root-pre", "tb", "root", "tb-act", "root-act"]);
}

#[test]
fn anchored_sibling_overlay_stops_at_popover_without_jumping_or_leaking() {
    #[derive(Default)]
    struct S {
        log: Vec<&'static str>,
    }

    fn view(_: &S, cx: &mut Cx<S>) -> El {
        cx.web_focus();
        let m2 = col()
            .key("m2")
            .size(180.0, 120.0)
            .role("dialog")
            .modal(true, |_: &mut S| {})
            .modal_scope("pane")
            .on_key(|s: &mut S, _, _| { s.log.push("m2"); false })
            .on_action_id("m2.act", |s: &mut S, _| { s.log.push("m2-act"); true })
            .child(button("m2-anchor"));
        let m1 = col()
            .key("m1")
            .size(220.0, 160.0)
            .role("dialog")
            .modal(true, |_: &mut S| {})
            .modal_scope("pane")
            .on_key(|s: &mut S, _, _| { s.log.push("m1"); false })
            .on_action_id("m1.act", |s: &mut S, _| { s.log.push("m1-act"); true })
            .child(m2);
        let pop = col()
            .key("pop")
            .size(140.0, 80.0)
            .gap(4.0)
            .anchored("m2-anchor", Side::Right, Align::Start, 8.0)
            .on_key(|s: &mut S, ev, _| {
                if ev.key == Key::Enter { s.log.push("pop"); }
                false
            })
            .on_action_id("pop.act", |s: &mut S, _| { s.log.push("pop-act"); true })
            .child(button("pop-btn"))
            .child(
                col().key("pop-ex")
                    .size(120.0, 30.0)
                    .modal_exempt(true)
                    .on_key(|s: &mut S, ev, _| {
                        if ev.key == Key::Enter { s.log.push("pop-ex"); }
                        false
                    })
                    .child(button("pop-ex-btn")),
            );
        col().key("root")
            .size(500.0, 400.0)
            .on_key(|s: &mut S, _, _| { s.log.push("root"); false })
            .on_action_id("root.act", |s: &mut S, _| { s.log.push("root-act"); true })
            .child(col().key("pane").size(100.0, 40.0))
            .child(m1)
            .child(pop)
    }

    let km = Keymap::new()
        .bind("ctrl+r", "root.act")
        .bind("ctrl+o", "m1.act")
        .bind("ctrl+k", "m2.act")
        .bind("ctrl+p", "pop.act");
    let mut rt = Runtime::new(S::default(), view, (500.0, 400.0), Env::new(true, 1.0)).with_keymap(km);
    for _ in 0..3 {
        rt.frame(0.016);
    }

    // Non-exempt button inside anchored popover stays within pop (no jump across anchor to m2, no leak).
    focus_key(&mut rt, "pop-btn");
    press_enter(&mut rt);
    press_ctrls(&mut rt, &['r', 'o', 'k', 'p']);
    assert_eq!(rt.state.log, ["pop", "pop-act"]);

    // Exempt button inside the same anchored popover also stops at pop without leaking to root.
    rt.update(|s, _| s.log.clear());
    focus_key(&mut rt, "pop-ex-btn");
    press_enter(&mut rt);
    press_ctrls(&mut rt, &['r', 'o', 'k', 'p']);
    assert_eq!(rt.state.log, ["pop-ex", "pop", "pop-act"]);
}

#[test]
fn web_focus_modal_without_input_focuses_first_tab_button_else_container() {
    struct S {
        with_buttons: bool,
        autofocus_second: bool,
    }
    fn view(s: &S, cx: &mut Cx<S>) -> El {
        cx.web_focus();
        let mut dlg = col().key("dlg").size(240.0, 140.0).role("dialog").modal(true, |_: &mut S| {});
        if s.with_buttons {
            let mut confirm = button("confirm").on_press(|_: &mut S| {});
            if s.autofocus_second {
                confirm = confirm.autofocus();
            }
            dlg = dlg.child(button("close").on_press(|_: &mut S| {})).child(confirm);
        }
        col().key("root").size(400.0, 300.0).child(dlg)
    }
    for (with_buttons, autofocus_second, want) in [
        (true, false, "close"),
        (true, true, "confirm"),
        (false, false, "dlg"),
    ] {
        let mut rt = Runtime::new(
            S { with_buttons, autofocus_second },
            view,
            (400.0, 300.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.016);
        let got = rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key);
        assert_eq!(got.as_deref(), Some(want), "with_buttons={with_buttons} autofocus={autofocus_second}");
    }
}
