use crate::{Cx, El, Env, Key, KeyEvent, Mods, Runtime, col, el, text};

fn button(key: &str) -> El {
    el().key(key).size(120.0, 28.0).role("button").label(key).focusable(true)
}

fn press<S: 'static>(rt: &mut Runtime<S>, key: Key) {
    rt.key(KeyEvent { key, mods: Mods::default() });
    for _ in 0..10 { rt.frame(0.016); }
}

fn shift_tab<S: 'static>(rt: &mut Runtime<S>) {
    rt.key(KeyEvent { key: Key::Tab, mods: Mods { shift: true, ..Mods::default() } });
    for _ in 0..10 { rt.frame(0.016); }
}

fn click<S: 'static>(rt: &mut Runtime<S>, key: &str) {
    let (x, y) = rt.find(key).unwrap_or_else(|| panic!("element {key:?} not found"));
    rt.pointer_move(x, y);
    rt.frame(0.016);
    rt.pointer_down(x, y);
    rt.frame(0.016);
    rt.pointer_up(x, y);
    for _ in 0..10 { rt.frame(0.016); }
}

fn elem<S: 'static>(rt: &Runtime<S>, key: &str) -> crate::ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("element {key:?} missing"))
}

fn focused_key<S: 'static>(rt: &Runtime<S>) -> Option<String> {
    rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key)
}

fn find_a11y<'a>(node: &'a rune_json::Value, key: &str) -> Option<&'a rune_json::Value> {
    if node["key"] == key { return Some(node); }
    node["children"].as_array()?.iter().find_map(|c| find_a11y(c, key))
}

fn a11y_states(node: &rune_json::Value) -> Vec<&str> {
    node["states"].as_array().map(|a| a.iter().filter_map(|v| v.as_str()).collect()).unwrap_or_default()
}

fn web_a11y_has_key<S: 'static>(rt: &Runtime<S>, key: &str) -> bool {
    let items: Vec<rune_json::Value> = rune_json::parse_owned(&rt.a11y_json()).expect("valid web a11y json").into_array().expect("json array");
    let suffix = format!("/{key}");
    items.iter().any(|item| item["p"].as_str().is_some_and(|p| p == key || p.ends_with(&suffix)))
}

#[test]
fn scoped_modal_isolates_host_pointer_hover_and_keeps_outside_interactive() {
    #[derive(Default)]
    struct S {
        modal: bool,
        click_outside: bool,
        use_trap: bool,
        outside_clicks: usize,
        host_clicks: usize,
        modal_clicks: usize,
        root_clicks: usize,
        outside_hovered: bool,
        host_hovered: bool,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut host = col().key("host").size(300.0, 200.0)
            .child(button("host-btn")
                .on_press(|s: &mut S| s.host_clicks += 1)
                .on_hover_change(|s: &mut S, on, _| s.host_hovered = on));
        if s.modal {
            let mut drawer = col().key("drawer").absolute(140.0, 20.0).size(140.0, 120.0)
                .role("dialog").label("Hosted drawer")
                .child(button("modal-btn").on_press(|s: &mut S| s.modal_clicks += 1));
            drawer = if s.use_trap {
                drawer.modal_trap().modal_scope("host")
            } else {
                drawer.modal(s.click_outside, |s: &mut S| s.modal = false).modal_scope("host")
            };
            host = host.child(drawer);
        }
        col().key("root").w_full().h_full().on_press(|s: &mut S| s.root_clicks += 1)
            .child(button("outside-btn")
                .on_press(|s: &mut S| s.outside_clicks += 1)
                .on_hover_change(|s: &mut S, on, _| s.outside_hovered = on))
            .child(host)
    }

    let mut rt = Runtime::new(S { modal: true, click_outside: true, ..S::default() }, view, (400.0, 320.0), Env::new(true, 1.0));
    for _ in 0..10 { rt.frame(0.016); }

    assert!(!elem(&rt, "outside-btn").inert, "control outside host must stay non-inert");
    assert!(elem(&rt, "host-btn").inert, "sibling inside host must become inert");
    assert!(!elem(&rt, "modal-btn").inert, "control inside scoped modal must stay non-inert");

    // Hovering inside inert host must not trigger hover; hovering outside host must work.
    let (hx, hy) = rt.find("host-btn").unwrap();
    rt.pointer_move(hx, hy);
    rt.frame(0.016);
    assert!(!rt.state.host_hovered, "inert host sibling must not receive hover");

    let (ox, oy) = rt.find("outside-btn").unwrap();
    rt.pointer_move(ox, oy);
    rt.frame(0.016);
    assert!(rt.state.outside_hovered, "control outside host must receive hover");

    // Clicking outside host fires its handler and leaves the scoped modal open.
    click(&mut rt, "outside-btn");
    assert_eq!(rt.state.outside_clicks, 1);
    assert!(rt.state.modal, "clicking outside host must not dismiss scoped modal");

    // Clicking inside scoped modal fires modal button.
    click(&mut rt, "modal-btn");
    assert_eq!(rt.state.modal_clicks, 1);

    // With modal_trap(), clicking inside host backdrop is swallowed without piercing to root or host-btn.
    rt.update(|s, _| s.use_trap = true);
    for _ in 0..5 { rt.frame(0.016); }
    click(&mut rt, "host-btn");
    assert_eq!(rt.state.host_clicks, 0, "inert host button must not fire");
    assert_eq!(rt.state.root_clicks, 0, "host backdrop must not pierce through to root");
    assert!(rt.state.modal, "modal_trap keeps modal open on host backdrop click");
    click(&mut rt, "outside-btn");
    assert_eq!(rt.state.outside_clicks, 2, "outside host stays clickable even with modal_trap");

    // With click_outside == true, clicking inside host outside modal dismisses modal without firing host-btn.
    rt.update(|s, _| { s.use_trap = false; s.click_outside = true; });
    for _ in 0..5 { rt.frame(0.016); }
    click(&mut rt, "host-btn");
    assert!(!rt.state.modal, "clicking inside host backdrop dismisses scoped modal");
    assert_eq!(rt.state.host_clicks, 0, "dismissing click must not activate inert host button");
    assert_eq!(rt.state.root_clicks, 0, "dismissing click must not pierce to root");
    assert!(!elem(&rt, "host-btn").inert, "host button becomes interactive again after dismissal");
}

#[test]
fn scoped_modal_traps_tab_inside_modal_allows_outside_click_focus_and_restores_on_dismiss() {
    #[derive(Default)]
    struct S { modal: bool, outside_clicks: usize }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut host = col().key("host").size(300.0, 200.0)
            .child(button("host-opener").on_press(|s: &mut S| s.modal = true))
            .child(button("host-other"));
        if s.modal {
            host = host.child(
                col().key("drawer").absolute(140.0, 10.0).size(150.0, 120.0)
                    .role("dialog").label("Drawer")
                    .modal(true, |s: &mut S| s.modal = false)
                    .modal_scope("host")
                    .child(button("modal-a"))
                    .child(button("modal-b")),
            );
        }
        col().w_full().h_full()
            .child(button("outside-1").on_press(|s: &mut S| s.outside_clicks += 1))
            .child(button("outside-2"))
            .child(host)
    }

    let mut rt = Runtime::new(S::default(), view, (420.0, 320.0), Env::new(true, 1.0));
    rt.frame(0.016);

    // Tab to host-opener and activate it with Space.
    press(&mut rt, Key::Tab);
    assert_eq!(focused_key(&rt).as_deref(), Some("outside-1"));
    press(&mut rt, Key::Tab);
    assert_eq!(focused_key(&rt).as_deref(), Some("outside-2"));
    press(&mut rt, Key::Tab);
    assert_eq!(focused_key(&rt).as_deref(), Some("host-opener"));
    press(&mut rt, Key::Text(" ".into()));
    assert!(rt.state.modal);
    assert_eq!(focused_key(&rt).as_deref(), Some("modal-a"), "opening scoped modal focuses its own first Tab stop");

    // Tab and Shift+Tab trap strictly inside the scoped modal.
    press(&mut rt, Key::Tab);
    assert_eq!(focused_key(&rt).as_deref(), Some("modal-b"));
    press(&mut rt, Key::Tab);
    assert_eq!(focused_key(&rt).as_deref(), Some("modal-a"), "Tab wraps within scoped modal");
    shift_tab(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("modal-b"), "Shift+Tab wraps within scoped modal");

    // Clicking a focusable button outside host moves focus there and keeps it across commits.
    click(&mut rt, "outside-1");
    assert_eq!(rt.state.outside_clicks, 1);
    assert_eq!(focused_key(&rt).as_deref(), Some("outside-1"), "clicking outside host focuses it");
    assert!(rt.state.modal, "scoped modal stays open when outside host takes focus");

    // Pressing Escape while focused outside host must not unexpectedly close the scoped modal.
    press(&mut rt, Key::Escape);
    assert!(rt.state.modal, "Escape while focused outside host does not dismiss scoped modal");

    // Tab from outside-1 moves to outside-2 and never lands on inert host-opener or host-other.
    press(&mut rt, Key::Tab);
    assert_eq!(focused_key(&rt).as_deref(), Some("outside-2"));

    // Click back into modal -> Tab traps again, and Escape dismisses and restores focus to host-opener.
    click(&mut rt, "modal-a");
    assert_eq!(focused_key(&rt).as_deref(), Some("modal-a"));
    press(&mut rt, Key::Tab);
    assert_eq!(focused_key(&rt).as_deref(), Some("modal-b"));
    press(&mut rt, Key::Escape);
    assert!(!rt.state.modal);
    assert_eq!(focused_key(&rt).as_deref(), Some("host-opener"), "dismissing scoped modal restores host-local opener focus");
}

#[test]
fn scoped_modal_a11y_tree_and_web_mirror_isolate_only_host() {
    #[derive(Default)]
    struct S { modal: bool }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut host = col().key("host").size(260.0, 180.0)
            .child(button("host-btn").child(text("Inside host")));
        if s.modal {
            host = host.child(
                col().key("drawer").size(160.0, 100.0)
                    .role("dialog").label("Hosted modal")
                    .modal(true, |s: &mut S| s.modal = false)
                    .modal_scope("host")
                    .child(button("modal-btn").child(text("Inside modal"))),
            );
        }
        col().w_full().h_full()
            .child(button("outside-host").child(text("Outside host")))
            .child(host)
    }

    let mut rt = Runtime::new(S::default(), view, (400.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(0.0);

    let before = rt.accessibility_json();
    assert!(find_a11y(&before, "outside-host").is_some());
    assert!(find_a11y(&before, "host-btn").is_some());
    assert!(web_a11y_has_key(&rt, "outside-host"));
    assert!(web_a11y_has_key(&rt, "host-btn"));

    rt.update(|s, _| s.modal = true);
    rt.frame(0.0);
    rt.frame(0.0);

    let open = rt.accessibility_json();
    assert!(find_a11y(&open, "outside-host").is_some(), "outside-host stays in a11y tree: {open}");
    assert!(find_a11y(&open, "host-btn").is_none(), "host sibling hidden from a11y tree: {open}");
    let drawer = find_a11y(&open, "drawer").expect("scoped dialog in a11y tree");
    assert_eq!(drawer["role"].as_str(), Some("dialog"));
    assert!(!a11y_states(drawer).contains(&"modal"), "host-scoped dialog must not set window-wide modal state");
    assert!(find_a11y(&open, "modal-btn").is_some(), "modal child in a11y tree");

    assert!(web_a11y_has_key(&rt, "outside-host"), "outside-host stays in web DOM mirror");
    assert!(!web_a11y_has_key(&rt, "host-btn"), "host sibling omitted from web DOM mirror");
    assert!(web_a11y_has_key(&rt, "modal-btn"), "modal child present in web DOM mirror");

    rt.update(|s, _| s.modal = false);
    rt.frame(0.0);
    rt.frame(0.0);
    let closed = rt.accessibility_json();
    assert!(find_a11y(&closed, "host-btn").is_some(), "host sibling returns to a11y tree after close");
    assert!(web_a11y_has_key(&rt, "host-btn"), "host sibling returns to web DOM mirror after close");
}

#[test]
fn scoped_modal_gates_key_layer_only_inside_host() {
    #[derive(Default)]
    struct S {
        modal: bool,
        outside_layer: bool,
        modal_layer: bool,
        log: Vec<&'static str>,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut root = col().w_full().h_full();
        if s.outside_layer {
            root = root.child(
                col().key("outside-layer").size(80.0, 30.0).key_layer(|s: &mut S, ev, _| {
                    if ev.key == Key::Down { s.log.push("outside-layer"); return true; }
                    false
                }),
            );
        }
        let mut host = col().key("host").size(260.0, 180.0)
            .child(col().key("host-layer").size(80.0, 30.0).key_layer(|s: &mut S, ev, _| {
                if ev.key == Key::Down { s.log.push("host-layer"); return true; }
                false
            }));
        if s.modal {
            let mut drawer = col().key("drawer").size(160.0, 100.0)
                .modal(true, |s: &mut S| s.modal = false)
                .modal_scope("host")
                .child(button("modal-btn").on_key(|s: &mut S, ev, _| {
                    if ev.key == Key::Down { s.log.push("modal-btn"); return true; }
                    false
                }));
            if s.modal_layer {
                drawer = drawer.child(col().key("modal-layer").size(60.0, 20.0).key_layer(|s: &mut S, ev, _| {
                    if ev.key == Key::Down { s.log.push("modal-layer"); return true; }
                    false
                }));
            }
            host = host.child(drawer);
        }
        root.child(host)
    }

    let mut rt = Runtime::new(S { modal: true, ..S::default() }, view, (360.0, 260.0), Env::new(true, 1.0));
    rt.frame(0.016);

    // host-layer is inside host outside drawer -> inert/inactive, so Down reaches modal-btn.
    press(&mut rt, Key::Down);
    assert_eq!(rt.state.log, ["modal-btn"], "key_layer inside isolated host must be inactive");

    // outside-layer is outside host -> stays active and handles Down.
    rt.update(|s, _| s.outside_layer = true);
    rt.frame(0.016);
    press(&mut rt, Key::Down);
    assert_eq!(rt.state.log.last(), Some(&"outside-layer"), "key_layer outside host stays active");

    // modal-layer inside drawer (later in tree order) takes priority over outside-layer.
    rt.update(|s, _| s.modal_layer = true);
    rt.frame(0.016);
    press(&mut rt, Key::Down);
    assert_eq!(rt.state.log.last(), Some(&"modal-layer"), "key_layer inside scoped modal is active");
}

#[test]
fn nested_scoped_modals_independent_panes_and_enclosing_window_modal_precedence() {
    #[derive(Default)]
    struct S {
        pane_a_outer: bool,
        pane_a_inner: bool,
        pane_b_modal: bool,
        global_modal: bool,
        wrap_window_modal: bool,
        toolbar_clicks: usize,
        win_toolbar_clicks: usize,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut pane_a = col().key("pane-a").size(180.0, 160.0)
            .child(button("a-bg"));
        if s.pane_a_outer {
            let mut outer = col().key("a-outer").size(160.0, 110.0)
                .role("dialog").label("Outer drawer")
                .modal(true, |s: &mut S| s.pane_a_outer = false)
                .modal_scope("pane-a")
                .child(button("a-outer-btn"));
            if s.pane_a_inner {
                outer = outer.child(
                    col().key("a-inner").size(120.0, 60.0)
                        .role("dialog").label("Inner confirm")
                        .modal(true, |s: &mut S| s.pane_a_inner = false)
                        .modal_scope("a-outer")
                        .child(button("a-inner-btn")),
                );
            }
            pane_a = pane_a.child(outer);
        }
        let mut pane_b = col().key("pane-b").size(180.0, 160.0)
            .child(button("b-bg"));
        if s.pane_b_modal {
            pane_b = pane_b.child(
                col().key("b-drawer").absolute(10.0, 35.0).size(150.0, 90.0)
                    .role("dialog").label("Pane B drawer")
                    .modal(true, |s: &mut S| s.pane_b_modal = false)
                    .modal_scope("pane-b")
                    .child(button("b-modal-btn")),
            );
        }
        let mut root = col().w_full().h_full()
            .child(button("toolbar").on_press(|s: &mut S| s.toolbar_clicks += 1));
        if s.wrap_window_modal {
            root = root.child(
                col().key("enclosing-win").size(400.0, 260.0)
                    .role("dialog").label("Enclosing window modal")
                    .modal(true, |s: &mut S| s.wrap_window_modal = false)
                    .child(button("win-toolbar").on_press(|s: &mut S| s.win_toolbar_clicks += 1))
                    .child(pane_a),
            );
        } else {
            root = root.child(pane_a).child(pane_b);
        }
        if s.global_modal {
            root = root.child(
                col().key("global-modal").absolute(50.0, 50.0).size(200.0, 120.0)
                    .role("dialog").label("Global modal")
                    .modal(true, |s: &mut S| s.global_modal = false)
                    .child(button("global-btn")),
            );
        }
        root
    }

    let mut rt = Runtime::new(S::default(), view, (420.0, 380.0), Env::new(true, 1.0));
    rt.frame(0.016);

    // 1. Nested scoped modals inside pane-a: inner isolates outer and a-bg while toolbar & pane-b stay live.
    rt.update(|_, tx| tx.focus("a-bg", true));
    rt.frame(0.016);
    rt.update(|s, _| s.pane_a_outer = true);
    for _ in 0..5 { rt.frame(0.016); }
    assert_eq!(focused_key(&rt).as_deref(), Some("a-outer-btn"));
    assert!(elem(&rt, "a-bg").inert);
    assert!(!elem(&rt, "toolbar").inert);

    rt.update(|s, _| s.pane_a_inner = true);
    for _ in 0..5 { rt.frame(0.016); }
    assert_eq!(focused_key(&rt).as_deref(), Some("a-inner-btn"));
    assert!(elem(&rt, "a-bg").inert);
    assert!(elem(&rt, "a-outer-btn").inert, "outer drawer button inert behind inner scoped modal");
    assert!(!elem(&rt, "a-inner-btn").inert);
    assert!(!elem(&rt, "toolbar").inert, "toolbar outside pane-a stays live behind nested scoped modals");

    // Closing inner returns focus to outer; closing outer returns focus to a-bg.
    press(&mut rt, Key::Escape);
    assert!(!rt.state.pane_a_inner && rt.state.pane_a_outer);
    assert_eq!(focused_key(&rt).as_deref(), Some("a-outer-btn"));
    press(&mut rt, Key::Escape);
    assert!(!rt.state.pane_a_outer);
    assert_eq!(focused_key(&rt).as_deref(), Some("a-bg"));

    // 2. Two independent panes with simultaneous scoped modals; closing pane A leaves pane B intact.
    rt.update(|s, _| { s.pane_a_outer = true; s.pane_b_modal = true; });
    for _ in 0..5 { rt.frame(0.016); }
    assert!(!elem(&rt, "toolbar").inert);
    assert!(elem(&rt, "a-bg").inert);
    assert!(elem(&rt, "b-bg").inert);
    assert!(!elem(&rt, "a-outer-btn").inert);
    assert!(!elem(&rt, "b-modal-btn").inert);
    click(&mut rt, "a-outer-btn");
    press(&mut rt, Key::Escape);
    assert!(!rt.state.pane_a_outer && rt.state.pane_b_modal, "Escape in pane A closes only pane A's modal");
    assert!(!elem(&rt, "a-bg").inert);
    assert!(elem(&rt, "b-bg").inert);

    // 3. Whole-window modal takes precedence over a sibling pane's scoped modal.
    rt.update(|s, _| s.global_modal = true);
    for _ in 0..5 { rt.frame(0.016); }
    assert!(elem(&rt, "toolbar").inert, "whole-window modal isolates toolbar");
    assert!(elem(&rt, "b-modal-btn").inert, "whole-window modal isolates sibling scoped modal");
    assert!(!elem(&rt, "global-btn").inert);
    let tree = rt.accessibility_json();
    let g = find_a11y(&tree, "global-modal").expect("global modal in a11y");
    assert!(a11y_states(g).contains(&"modal"), "whole-window modal retains modal a11y state");

    // 4. Enclosing whole-window modal containing a host with a scoped drawer:
    //    toolbar outside window modal is inert, win-toolbar inside window modal is live,
    //    a-bg inside host is inert, a-outer-btn inside drawer is live.
    rt.update(|s, _| {
        s.global_modal = false;
        s.pane_b_modal = false;
        s.wrap_window_modal = true;
        s.pane_a_outer = true;
    });
    for _ in 0..5 { rt.frame(0.016); }
    assert!(elem(&rt, "toolbar").inert, "enclosing whole-window modal blocks outside toolbar");
    assert!(!elem(&rt, "win-toolbar").inert, "sibling inside enclosing window modal outside host stays live");
    assert!(elem(&rt, "a-bg").inert, "host background inside enclosing window modal is inert");
    assert!(!elem(&rt, "a-outer-btn").inert, "scoped drawer inside enclosing window modal is live");
    click(&mut rt, "win-toolbar");
    assert_eq!(rt.state.win_toolbar_clicks, 1);
    assert!(rt.state.wrap_window_modal && rt.state.pane_a_outer);
}

#[test]
fn window_wide_modal_fallback_and_portal_anchored_modal_scope() {
    #[derive(Clone, Copy, PartialEq)]
    enum Mode { WindowWide, EmptyScope, MissingScope, PortalScoped }
    struct S { mode: Mode, open: bool, outside_clicks: usize }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut host = col().key("host").size(240.0, 140.0)
            .child(button("host-trigger"));
        let mut root = col().w_full().h_full()
            .child(button("outside-btn").on_press(|s: &mut S| s.outside_clicks += 1));
        if s.open && s.mode != Mode::PortalScoped {
            let mut m = col().key("dlg").size(160.0, 80.0).role("dialog").label("Dialog")
                .modal(true, |s: &mut S| s.open = false)
                .child(button("dlg-btn"));
            m = match s.mode {
                Mode::WindowWide => m,
                Mode::EmptyScope => m.modal_scope(""),
                Mode::MissingScope => m.modal_scope("does-not-exist"),
                Mode::PortalScoped => unreachable!(),
            };
            host = host.child(m);
        }
        root = root.child(host);
        if s.open && s.mode == Mode::PortalScoped {
            root = root.child(
                col().key("portal-dlg").size(160.0, 80.0)
                    .above("host-trigger", 4.0)
                    .role("dialog").label("Portal drawer")
                    .modal(true, |s: &mut S| s.open = false)
                    .modal_scope("host")
                    .child(button("portal-btn")),
            );
        }
        root
    }

    // Window-wide, empty scope, and missing host key all isolate the entire window (regression check).
    for mode in [Mode::WindowWide, Mode::EmptyScope, Mode::MissingScope] {
        let mut rt = Runtime::new(S { mode, open: true, outside_clicks: 0 }, view, (400.0, 300.0), Env::new(true, 1.0));
        for _ in 0..5 { rt.frame(0.016); }
        assert!(elem(&rt, "outside-btn").inert, "outside-btn must be inert for whole-window fallback");
        assert!(elem(&rt, "host-trigger").inert);
        assert!(!elem(&rt, "dlg-btn").inert);
        let tree = rt.accessibility_json();
        assert!(find_a11y(&tree, "outside-btn").is_none());
        assert!(a11y_states(find_a11y(&tree, "dlg").unwrap()).contains(&"modal"));
    }

    // Portal modal mounted as a root sibling resolves its host through its anchor chain.
    let mut rt = Runtime::new(S { mode: Mode::PortalScoped, open: true, outside_clicks: 0 }, view, (400.0, 300.0), Env::new(true, 1.0));
    for _ in 0..5 { rt.frame(0.016); }
    assert!(!elem(&rt, "outside-btn").inert, "portal scoped modal keeps outside-btn live");
    assert!(elem(&rt, "host-trigger").inert, "portal scoped modal isolates host trigger");
    assert!(!elem(&rt, "portal-btn").inert, "portal scoped modal content stays live");
    click(&mut rt, "outside-btn");
    assert_eq!(rt.state.outside_clicks, 1);
    assert!(rt.state.open, "clicking outside host does not dismiss portal scoped modal");
}

#[test]
fn scoped_modal_wheel_isolates_host_and_keeps_outside_scrolling() {
    #[derive(Default)]
    struct S { open: bool, wheel_outside: bool }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut host = col().key("host").absolute(200.0, 0.0).size(200.0, 240.0)
            .child(
                col().key("host-scroll").size(200.0, 240.0).scroll_xy()
                    .child(el().size(200.0, 800.0)),
            );
        if s.open {
            host = host.child(
                col().key("drawer").absolute(100.0, 20.0).size(90.0, 120.0)
                    .role("dialog").label("Drawer")
                    .modal(true, |s: &mut S| s.open = false)
                    .modal_wheel_outside(s.wheel_outside)
                    .modal_scope("host"),
            );
        }
        col().key("root").w_full().h_full()
            .child(
                col().key("outside-scroll").absolute(0.0, 0.0).size(180.0, 240.0).scroll_xy()
                    .child(el().size(180.0, 800.0)),
            )
            .child(host)
    }

    let scroll_y = |rt: &Runtime<S>, key: &str| -> f64 {
        let id = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some(key)).unwrap().id;
        rt.scroll.scrolls[&id].offset
    };

    let mut rt = Runtime::new(S { open: true, wheel_outside: false }, view, (420.0, 260.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Wheel outside host scrolls outside-scroll while scoped modal stays open.
    rt.wheel(60.0, 80.0, -40.0);
    rt.frame(0.016);
    assert!(rt.state.open, "wheeling outside host must not dismiss scoped modal");
    assert_eq!(scroll_y(&rt, "outside-scroll"), 40.0);

    // Wheel inside host (outside drawer) is blocked while modal_wheel_outside is false.
    rt.wheel(240.0, 80.0, -50.0);
    rt.frame(0.016);
    assert!(rt.state.open);
    assert_eq!(scroll_y(&rt, "host-scroll"), 0.0, "inert host scroller must not scroll");

    // With modal_wheel_outside(true), wheel inside host dismisses scoped modal and reposts scroll.
    rt.update(|s, _| s.wheel_outside = true);
    rt.frame(0.016);
    rt.wheel(240.0, 80.0, -50.0);
    rt.frame(0.016);
    assert!(!rt.state.open, "wheel inside host dismisses modal_wheel_outside scoped modal");
    assert_eq!(scroll_y(&rt, "host-scroll"), 50.0, "reposted wheel scrolls host scroller");
}

#[test]
fn scoped_modal_returning_focus_to_nothing_does_not_leak_to_behind_controls() {
    #[derive(Default)]
    struct S { open: bool, field: crate::TextEdit }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut pane = col().key("pane").size(220.0, 200.0).child(button("pane-behind"));
        if s.open {
            pane = pane.child(
                col().key("drawer").absolute(20.0, 20.0).size(180.0, 100.0)
                    .modal(true, |s: &mut S| s.open = false)
                    .modal_scope("pane")
                    .child(crate::text_input(&s.field, crate::TextStyle::new(14.0, 400.0))
                        .key("drawer-field").size(160.0, 28.0).on_edit(|s: &mut S| &mut s.field)),
            );
        }
        col().w_full().h_full().child(button("outside")).child(pane)
    }
    let mut rt = Runtime::new(S::default(), view, (420.0, 240.0), Env::new(true, 1.0));
    rt.set_tab_visits_controls(true);
    rt.frame(0.0);
    rt.update(|s, tx| { s.open = true; tx.focus_when_shown("drawer-field", true); });
    for _ in 0..30 { rt.frame(1.0 / 60.0); }
    assert_eq!(focused_key(&rt).as_deref(), Some("drawer-field"));
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.open);
    for _ in 0..60 {
        rt.update(|_, _| {});
        rt.frame(1.0 / 60.0);
    }
    assert!(!rt.has_focus(), "scoped modal returning focus to nothing must stay unfocused across commits");
}

fn probe_titlebar_drag<S: 'static>(
    rt: &mut Runtime<S>,
    x: f32,
    y: f32,
) -> Option<crate::runtime::TitlebarAction> {
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    let mut action = rt.take_titlebar_action();
    if action.is_none() {
        rt.pointer_move(x + 10.0, y);
        action = rt.take_titlebar_action();
    }
    rt.pointer_up(x, y);
    rt.frame(1.0);
    action
}

#[test]
fn modal_exempt_keeps_chrome_live_for_pointer_drag_resize_and_a11y() {
    use crate::{Cursor, ResizeEdge, row};

    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(std::mem::size_of::<El>(), 160, "El must remain 160 bytes");
        assert!(std::mem::size_of::<crate::runtime::Node>() <= 104, "Node must remain <= 104 bytes");
    }
    assert!(el().modal_exempt(false).cold.is_empty(), "modal_exempt(false) must not allocate ElCold");
    assert!(!el().modal_exempt(true).cold.is_empty());

    struct S {
        open: bool,
        exempt: bool,
        close_clicks: usize,
        inert_clicks: usize,
        bg_clicks: usize,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut root = el()
            .size(600.0, 400.0)
            .child(el().key("plain-bar").absolute(0.0, 40.0).size(600.0, 32.0).window_drag())
            .child(
                el().key("bg-btn")
                    .absolute(20.0, 80.0)
                    .size(100.0, 32.0)
                    .role("button")
                    .label("Background")
                    .on_press(|s: &mut S| s.bg_clicks += 1),
            );
        if s.open {
            root = root.child(
                col()
                    .key("dlg")
                    .absolute(150.0, 140.0)
                    .size(300.0, 160.0)
                    .role("dialog")
                    .label("Confirm")
                    .modal(true, |s: &mut S| s.open = false)
                    .child(button("dlg-btn")),
            );
        }
        let chrome = row()
            .key("chrome-bar")
            .absolute(0.0, 0.0)
            .size(600.0, 32.0)
            .window_drag()
            .preserve_focus_on_press(true)
            .modal_exempt(s.exempt)
            .child(el().key("resize-n").size(20.0, 32.0).window_resize(ResizeEdge::North))
            .child(el().grow(1.0).h_full())
            .child(el().key("nodrag-gap").size(40.0, 32.0).no_window_drag())
            .child(
                el().key("inert-btn")
                    .size(40.0, 32.0)
                    .role("button")
                    .label("Inert")
                    .inert()
                    .on_press(|s: &mut S| s.inert_clicks += 1),
            )
            .child(
                el().key("exempt-close")
                    .size(80.0, 32.0)
                    .role("button")
                    .label("Close")
                    .cursor(Cursor::Pointer)
                    .focusable(false)
                    .no_window_drag()
                    .on_press(|s: &mut S| s.close_clicks += 1),
            );
        root.child(chrome)
    }

    let mut rt = Runtime::new(
        S { open: true, exempt: true, close_clicks: 0, inert_clicks: 0, bg_clicks: 0 },
        view,
        (600.0, 400.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.frame(0.0);

    // Exempt button stays hoverable, clickable, and does not dismiss the modal.
    rt.pointer_move(560.0, 16.0);
    assert_eq!(rt.cursor(), Cursor::Pointer);
    click(&mut rt, "exempt-close");
    assert_eq!(rt.state.close_clicks, 1);
    assert!(rt.state.open, "clicking modal_exempt control must not dismiss modal");

    // Exempt drag band drags the window; no_window_drag descendant does not; neither dismisses.
    assert_eq!(
        probe_titlebar_drag(&mut rt, 200.0, 16.0),
        Some(crate::runtime::TitlebarAction::Drag),
    );
    assert!(rt.state.open, "dragging modal_exempt titlebar must not dismiss modal");
    assert_eq!(probe_titlebar_drag(&mut rt, 460.0, 16.0), None);
    assert!(rt.state.open, "pressing no_window_drag inside modal_exempt must not dismiss modal");

    // Exempt resize strip stays live while the modal is open.
    rt.pointer_move(10.0, 16.0);
    assert_eq!(rt.cursor(), Cursor::ResizeNs);
    rt.pointer_down(10.0, 16.0);
    assert_eq!(rt.take_resize_action(), Some(ResizeEdge::North));
    rt.pointer_up(10.0, 16.0);
    rt.frame(1.0);
    assert!(rt.state.open, "resizing from modal_exempt edge must not dismiss modal");

    // Inert descendant inside modal_exempt remains blocked.
    let inert_idx = rt.core().tree.nodes.iter().position(|n| n.key.as_deref() == Some("inert-btn")).unwrap();
    assert!(!rt.core().allowed(inert_idx));
    assert_eq!(rt.state.inert_clicks, 0);

    // On Windows, WM_NCHITTEST drag queries keep only exempt bare drag regions alive.
    #[cfg(target_os = "windows")]
    {
        use crate::runtime::input::titlebar::DragHitKind;
        assert!(!rt.core().window_drag_hits().is_empty());
        assert_eq!(rt.core().window_drag_hit_at(200.0, 16.0), DragHitKind::Caption { double_click: true });
        assert_eq!(rt.core().window_drag_hit_at(460.0, 16.0), DragHitKind::Client);
        assert_eq!(rt.core().window_drag_hit_at(560.0, 16.0), DragHitKind::Client);
        assert_eq!(rt.core().window_drag_hit_at(200.0, 56.0), DragHitKind::Client);
    }

    // Accessibility tree, web mirror, and assistive actions stay live for exempt chrome only.
    let tree = rt.accessibility_json();
    assert!(find_a11y(&tree, "exempt-close").is_some(), "exempt control stays in a11y tree: {tree}");
    assert!(find_a11y(&tree, "bg-btn").is_none(), "background control stays hidden: {tree}");
    assert!(web_a11y_has_key(&rt, "exempt-close"));
    assert!(!web_a11y_has_key(&rt, "bg-btn"));
    assert!(rt.accessibility_action("exempt-close", crate::rune_a11y::Action::Click, None));
    rt.frame(0.016);
    assert_eq!(rt.state.close_clicks, 2);
    assert!(rt.state.open);
    assert!(!rt.accessibility_action("bg-btn", crate::rune_a11y::Action::Click, None));
    assert_eq!(rt.state.bg_clicks, 0);

    // Toggling modal_exempt(false) while open invalidates a11y and restores modal isolation.
    rt.update(|s, _| s.exempt = false);
    rt.frame(0.0);
    rt.frame(0.0);
    #[cfg(target_os = "windows")]
    assert!(rt.core().window_drag_hits().is_empty(), "non-exempt bar must clear win32 drag hits");
    let tree_off = rt.accessibility_json();
    assert!(find_a11y(&tree_off, "exempt-close").is_none(), "clearing modal_exempt hides control: {tree_off}");
    assert!(!rt.accessibility_action("exempt-close", crate::rune_a11y::Action::Click, None));

    // Clicking a non-exempt drag bar or button is blocked and dismisses the modal.
    rt.update(|s, _| s.exempt = true);
    rt.frame(0.0);
    assert_eq!(probe_titlebar_drag(&mut rt, 200.0, 56.0), None);
    assert!(!rt.state.open, "pressing non-exempt drag bar dismisses click-outside modal");
    rt.update(|s, _| s.open = true);
    rt.frame(0.0);
    click(&mut rt, "bg-btn");
    assert_eq!(rt.state.bg_clicks, 0);
    assert!(!rt.state.open, "pressing background button dismisses click-outside modal");
}

#[test]
fn modal_exempt_keeps_initial_focus_and_tab_trapped_in_modal_and_works_when_scoped() {
    use crate::row;

    #[derive(Default)]
    struct S {
        open: bool,
        scoped: bool,
        chrome_clicks: usize,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let chrome = row().key("chrome").modal_exempt(true)
            .child(button("chrome-auto").autofocus().on_press(|s: &mut S| s.chrome_clicks += 1))
            .child(button("chrome-second"));
        let mut host = col().key("host").size(400.0, 260.0).child(chrome).child(button("host-behind"));
        if s.open {
            let mut dlg = col().key("dlg").size(200.0, 120.0).role("dialog").label("Dialog")
                .modal(true, |s: &mut S| s.open = false)
                .child(button("dlg-a")).child(button("dlg-b"));
            if s.scoped { dlg = dlg.modal_scope("host"); }
            host = host.child(dlg);
        }
        col().w_full().h_full().child(button("outside-btn")).child(host)
    }

    let mut rt = Runtime::new(S::default(), view, (400.0, 300.0), Env::new(true, 1.0));
    rt.set_tab_visits_controls(true);
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("chrome-auto", true));
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("chrome-auto"));

    // Opening a whole-window modal moves initial focus into the modal despite earlier autofocus.
    rt.update(|s, _| s.open = true);
    rt.frame(0.016);
    assert_eq!(focused_key(&rt).as_deref(), Some("dlg-a"));
    press(&mut rt, Key::Tab);
    assert_eq!(focused_key(&rt).as_deref(), Some("dlg-b"));
    press(&mut rt, Key::Tab);
    assert_eq!(focused_key(&rt).as_deref(), Some("dlg-a"));
    shift_tab(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("dlg-b"));

    // Clicking the exempt button fires it without dismissing, and Tab returns strictly to the modal.
    click(&mut rt, "chrome-auto");
    assert_eq!(rt.state.chrome_clicks, 1);
    assert!(rt.state.open);
    press(&mut rt, Key::Tab);
    assert_eq!(focused_key(&rt).as_deref(), Some("dlg-a"));

    // Closing restores focus to the exempt opener.
    press(&mut rt, Key::Escape);
    assert!(!rt.state.open);
    assert_eq!(focused_key(&rt).as_deref(), Some("chrome-auto"));

    // Scoped modal inside `host`: exempt chrome stays live and a11y-visible; Tab stays trapped.
    rt.update(|s, _| {
        s.scoped = true;
        s.open = true;
    });
    rt.frame(0.016);
    rt.frame(0.016);
    assert_eq!(focused_key(&rt).as_deref(), Some("dlg-a"));
    press(&mut rt, Key::Tab);
    assert_eq!(focused_key(&rt).as_deref(), Some("dlg-b"));
    press(&mut rt, Key::Tab);
    assert_eq!(focused_key(&rt).as_deref(), Some("dlg-a"));
    let tree = rt.accessibility_json();
    assert!(find_a11y(&tree, "chrome-auto").is_some());
    assert!(find_a11y(&tree, "host-behind").is_none());
    click(&mut rt, "chrome-auto");
    assert_eq!(rt.state.chrome_clicks, 2);
    assert!(rt.state.open);
    assert_eq!(focused_key(&rt).as_deref(), Some("chrome-auto"));
    press(&mut rt, Key::Tab);
    assert_eq!(focused_key(&rt).as_deref(), Some("dlg-a"), "Tab from scoped exempt button returns to modal");
    click(&mut rt, "chrome-auto");
    shift_tab(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("dlg-b"), "Shift+Tab from scoped exempt button returns to modal");
    click(&mut rt, "chrome-second");
    assert!(rt.state.open);
    assert_eq!(focused_key(&rt).as_deref(), Some("chrome-second"));
    press(&mut rt, Key::Tab);
    assert_eq!(focused_key(&rt).as_deref(), Some("dlg-a"));
    click(&mut rt, "chrome-second");
    shift_tab(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("dlg-b"));
}

#[test]
fn modal_exempt_inside_dialog_and_duplicate_anchor_keys() {
    use crate::{Align, Side, row};

    #[derive(Default)]
    struct S { open: bool, inner: bool, dlg_ex_clicks: usize, pop_bg_clicks: usize, pop_ex_clicks: usize }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut root = el()
            .size(600.0, 400.0)
            .child(col().key("bg-first").absolute(0.0, 80.0).size(140.0, 28.0).child(button("dup")))
            .child(
                row().key("chrome-wrap").absolute(0.0, 0.0).size(600.0, 32.0).modal_exempt(true)
                    .child(button("dup")).child(el().size(180.0, 1.0)).child(button("dup-ex")),
            )
            .child(col().key("bg-second").absolute(200.0, 80.0).size(140.0, 28.0).child(button("dup-ex")));
        if s.open {
            let mut dlg_chrome = col().key("dlg-chrome").modal_exempt(true)
                .child(button("dlg-ex-auto").autofocus().on_press(|s: &mut S| s.dlg_ex_clicks += 1));
            if s.inner {
                dlg_chrome = dlg_chrome.child(
                    col().key("inner").size(160.0, 36.0).role("dialog").label("Inner")
                        .modal(true, |s: &mut S| s.inner = false).modal_scope("dlg").child(button("inner-btn")),
                );
            }
            root = root.child(
                col().key("dlg").absolute(150.0, 200.0).size(300.0, 160.0).role("dialog").label("Dialog")
                    .modal(true, |s: &mut S| s.open = false).child(dlg_chrome).child(button("dlg-a")).child(button("dlg-b")),
            );
        }
        root.child(col().key("pop-bg").size(120.0, 32.0).above("dup", 4.0)
                .child(button("pop-bg-btn").on_press(|s: &mut S| s.pop_bg_clicks += 1)))
            .child(col().key("pop-ex").size(120.0, 32.0).anchored("dup-ex", Side::Bottom, Align::Start, 4.0)
                .child(button("pop-ex-btn").on_press(|s: &mut S| s.pop_ex_clicks += 1)))
    }

    let mut rt = Runtime::new(S::default(), view, (600.0, 400.0), Env::new(true, 1.0));
    rt.set_tab_visits_controls(true);
    rt.frame(0.0);
    rt.update(|s, _| s.open = true);
    rt.frame(0.016);
    rt.frame(0.016);

    // Exempt subtree inside the dialog stays excluded from initial focus and Tab cycling.
    assert_eq!(focused_key(&rt).as_deref(), Some("dlg-a"));
    press(&mut rt, Key::Tab);
    assert_eq!(focused_key(&rt).as_deref(), Some("dlg-b"));
    press(&mut rt, Key::Tab);
    assert_eq!(focused_key(&rt).as_deref(), Some("dlg-a"));
    shift_tab(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("dlg-b"));
    click(&mut rt, "dlg-ex-auto");
    assert_eq!(rt.state.dlg_ex_clicks, 1);
    assert!(rt.state.open);
    press(&mut rt, Key::Tab);
    assert_eq!(focused_key(&rt).as_deref(), Some("dlg-a"));

    // Duplicate anchor keys follow the resolved anchor (first live match), never any match.
    assert!(elem(&rt, "pop-bg-btn").inert, "earlier non-exempt anchor keeps overlay inert");
    assert!(!elem(&rt, "pop-ex-btn").inert, "earlier exempt anchor keeps overlay live");
    let tree = rt.accessibility_json();
    assert!(find_a11y(&tree, "pop-bg-btn").is_none());
    assert!(find_a11y(&tree, "pop-ex-btn").is_some());
    assert!(!rt.accessibility_action("pop-bg-btn", crate::rune_a11y::Action::Click, None));
    assert!(rt.accessibility_action("pop-ex-btn", crate::rune_a11y::Action::Click, None));
    rt.frame(0.016);
    assert_eq!(rt.state.pop_bg_clicks, 0);
    assert_eq!(rt.state.pop_ex_clicks, 1);
    assert!(rt.state.open);

    // A nested scoped modal inside the dialog's exempt chrome stays owned and active.
    rt.update(|s, _| s.inner = true);
    for _ in 0..5 { rt.frame(0.016); }
    assert!(!elem(&rt, "inner-btn").inert);
    assert!(elem(&rt, "dlg-a").inert);
    assert_eq!(focused_key(&rt).as_deref(), Some("inner-btn"));
    click(&mut rt, "dlg-ex-auto");
    assert!(rt.state.inner && rt.state.open);
    press(&mut rt, Key::Tab);
    assert_eq!(focused_key(&rt).as_deref(), Some("inner-btn"));
}

#[test]
fn modal_exempt_portaled_overlay_anchored_to_scoped_chrome_traps_tab() {
    use crate::{Align, OverlayTarget, Side};
    const POPOVERS: OverlayTarget = OverlayTarget::new("popovers");
    struct S { open: bool }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut host = col().key("host").absolute(0.0, 40.0).size(400.0, 260.0)
            .child(col().key("chrome").modal_exempt(true).child(button("chrome-btn")));
        if s.open {
            host = host.child(
                col().key("dlg").absolute(0.0, 100.0).size(200.0, 120.0).role("dialog").label("Dialog")
                    .modal(true, |s: &mut S| s.open = false).modal_scope("host")
                    .child(button("dlg-a")).child(button("dlg-b")),
            );
        }
        let pop = col().key("pop").size(120.0, 32.0)
            .anchored("chrome-btn", Side::Right, Align::Start, 8.0)
            .child(button("pop-btn"));
        el().size(400.0, 300.0)
            .child(button("outside-btn").portal(POPOVERS, pop))
            .child(host)
            .child(el().key("overlay-host").pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)).overlay_target(POPOVERS))
    }

    let mut rt = Runtime::new(S { open: true }, view, (400.0, 300.0), Env::new(true, 1.0));
    rt.set_tab_visits_controls(true);
    for _ in 0..5 { rt.frame(0.016); }
    assert_eq!(elem(&rt, "pop").path, format!("{}/#p/pop", elem(&rt, "outside-btn").path));
    assert!(!elem(&rt, "outside-btn").inert && !elem(&rt, "pop-btn").inert);
    click(&mut rt, "pop-btn");
    assert!(rt.state.open && focused_key(&rt).as_deref() == Some("pop-btn"));
    press(&mut rt, Key::Tab);
    assert_eq!(focused_key(&rt).as_deref(), Some("dlg-a"));
    click(&mut rt, "pop-btn");
    shift_tab(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("dlg-b"));
}
