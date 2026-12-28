//! Opt-in `.modal_wheel_outside(bool)` on `Menu`, `context_menu`, `Popover`, `PopupList`,
//! `Select`, and `Combobox`.

use rune::{Cx, El, Env, Key, KeyEvent, Mods, PointerPress, Runtime, ScrollSpec, WheelEvent, col, el, text};
use rune_kit::{
    Combobox, ComboboxEvent, ComboboxOption, ComboboxState, Kit, Menu, MenuEntry, MenuItem,
    Popover, PopupItem, PopupList, Select, root,
};

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    rt.frame(0.0);
    for _ in 0..30 {
        rt.frame(1.0 / 60.0);
    }
}

fn scroll_y<S: 'static>(rt: &Runtime<S>, child_key: &str) -> f32 {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(child_key))
        .map_or(-1.0, |e| e.scrolled[1])
}

fn scrollable_bg() -> El {
    col()
        .key("scroller")
        .size(400.0, 300.0)
        .scroll(ScrollSpec::default())
        .child(el().key("tall").size(400.0, 1200.0))
}

#[test]
fn menu_and_context_menu_modal_wheel_outside_dismiss_and_scroll_beneath() {
    #[derive(Clone, Copy)]
    enum Variant {
        MenuDefault,
        MenuWheelOutside,
        MenuWheelBeforeClose,
        ContextMenuWheelOutside,
    }
    struct S {
        variant: Variant,
        open: bool,
        sub_open: bool,
        closes: usize,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let list = scrollable_bg();
        let body = match s.variant {
            Variant::MenuDefault => Menu::new("ctx")
                .trigger(list)
                .at(10.0, 10.0)
                .open(s.open)
                .item(MenuItem::new("Open"))
                .on_close(|s: &mut S| {
                    s.open = false;
                    s.closes += 1;
                })
                .build(&k, &mut layer),
            Variant::MenuWheelOutside => {
                let mut m = Menu::new("ctx")
                    .trigger(list)
                    .at(10.0, 10.0)
                    .open(s.open)
                    .item(
                        MenuItem::new("Share")
                            .submenu(vec![MenuEntry::item(MenuItem::new("Mail"))], s.sub_open)
                            .on_submenu(|s: &mut S, open| s.sub_open = open),
                    );
                for i in 0..20 {
                    m = m.item(MenuItem::new(format!("Item {i}")));
                }
                m.on_close(|s: &mut S| {
                    s.open = false;
                    s.closes += 1;
                })
                .modal_wheel_outside(true)
                .build(&k, &mut layer)
            }
            Variant::MenuWheelBeforeClose => Menu::new("ctx")
                .trigger(list)
                .at(10.0, 10.0)
                .open(s.open)
                .item(MenuItem::new("Open"))
                .modal_wheel_outside(true)
                .on_close(|s: &mut S| {
                    s.open = false;
                    s.closes += 1;
                })
                .build(&k, &mut layer),
            Variant::ContextMenuWheelOutside => {
                let pt = s.open.then_some(PointerPress { x: 10.0, y: 10.0 });
                rune_kit::context_menu("ctx", list, pt)
                    .item(MenuItem::new("Copy"))
                    .on_close(|s: &mut S| {
                        s.open = false;
                        s.closes += 1;
                    })
                    .modal_wheel_outside(true)
                    .build(&k, &mut layer)
            }
        };
        root(body, layer)
    }

    // 1. Default Menu swallows outside wheel (backwards compatible).
    let mut rt = Runtime::new(
        S { variant: Variant::MenuDefault, open: true, sub_open: false, closes: 0 },
        view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);
    rt.wheel(320.0, 220.0, -120.0);
    settle(&mut rt);
    assert!(rt.state.open && rt.state.closes == 0, "default Menu must keep swallowing outside wheels");
    assert_eq!(scroll_y(&rt, "tall"), 0.0);

    // 2. Menu with modal_wheel_outside(true): inside wheel scrolls menu (and submenu stays open),
    //    momentum outside wheel does not dismiss, and non-momentum outside wheel dismisses + scrolls.
    let mut rt = Runtime::new(
        S { variant: Variant::MenuWheelOutside, open: true, sub_open: true, closes: 0 },
        view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    // Wheel inside menu scrolls its own list without closing.
    let (mx, my) = rt.find("ctx-menu").expect("menu mounted");
    rt.wheel(mx, my, -40.0);
    settle(&mut rt);
    assert!(rt.state.open && rt.state.closes == 0, "inside wheel must not dismiss Menu");
    assert_eq!(scroll_y(&rt, "tall"), 0.0, "inside wheel must not scroll background");
    assert!(scroll_y(&rt, "rows") > 0.0, "inside wheel scrolls the overflowing menu");

    // Wheel inside open submenu must not dismiss Menu.
    let (sx, sy) = rt.find("ctx-item0-sub-menu").expect("submenu mounted");
    rt.wheel(sx, sy, -30.0);
    settle(&mut rt);
    assert!(rt.state.open && rt.state.sub_open && rt.state.closes == 0, "wheel inside submenu must not dismiss");

    // Momentum wheel outside must not dismiss Menu.
    rt.wheel_event(WheelEvent::new(0.0, -60.0).at(360.0, 260.0).momentum(true));
    settle(&mut rt);
    assert!(rt.state.open && rt.state.closes == 0, "momentum wheel outside must not dismiss Menu");
    assert_eq!(scroll_y(&rt, "tall"), 0.0);

    // Non-momentum outside wheel dismisses Menu (and its submenu) and scrolls background list.
    rt.wheel(360.0, 260.0, -120.0);
    settle(&mut rt);
    assert!(!rt.state.open && !rt.state.sub_open && rt.state.closes == 1);
    assert!((scroll_y(&rt, "tall") - 120.0).abs() < 0.5, "got {}", scroll_y(&rt, "tall"));

    // 3. Call-order independence (modal_wheel_outside before on_close) and context_menu helper.
    for variant in [Variant::MenuWheelBeforeClose, Variant::ContextMenuWheelOutside] {
        let mut rt = Runtime::new(
            S { variant, open: true, sub_open: false, closes: 0 },
            view,
            (400.0, 300.0),
            Env::new(true, 1.0),
        );
        settle(&mut rt);
        rt.wheel(320.0, 220.0, -90.0);
        settle(&mut rt);
        assert!(!rt.state.open && rt.state.closes == 1);
        assert!((scroll_y(&rt, "tall") - 90.0).abs() < 0.5, "got {}", scroll_y(&rt, "tall"));
    }
}

#[test]
fn popover_modal_wheel_outside_dismisses_and_scrolls_while_inside_wheel_stays_open() {
    struct S {
        open: bool,
        wheel_outside: bool,
        use_tx: bool,
        closes: usize,
        canvas_wheels: usize,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let list = scrollable_bg();
        let inner_scroll = col()
            .key("pop-scroll")
            .w_full()
            .h(70.0)
            .scroll(ScrollSpec::default())
            .child(el().key("pop-tall").w_full().h(400.0));
        let mut pop = Popover::new("pop")
            .trigger(el().key("trig").size(40.0, 24.0).role("button").label("Open"))
            .label("Options")
            .open(s.open)
            .modal_wheel_outside(s.wheel_outside)
            .child(inner_scroll);
        pop = if s.use_tx {
            pop.on_close_tx(|s: &mut S, tx| {
                s.open = false;
                s.closes += 1;
                tx.instant();
            })
        } else {
            pop.on_close(|s: &mut S| {
                s.open = false;
                s.closes += 1;
            })
        };
        let trig = pop.build(&k, &mut layer);
        let canvas = el()
            .key("canvas")
            .absolute(260.0, 200.0)
            .size(120.0, 80.0)
            .on_wheel(|s: &mut S, _, _| {
                s.canvas_wheels += 1;
                true
            });
        root(el().w_full().h_full().child(list).child(canvas).child(el().absolute(10.0, 10.0).child(trig)), layer)
    }

    // 1. Default Popover (modal_wheel_outside=false) swallows outside wheel.
    let mut rt = Runtime::new(
        S { open: true, wheel_outside: false, use_tx: false, closes: 0, canvas_wheels: 0 },
        view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);
    rt.wheel(300.0, 150.0, -120.0);
    settle(&mut rt);
    assert!(rt.state.open && rt.state.closes == 0);
    assert_eq!(scroll_y(&rt, "tall"), 0.0);

    // 2. Popover::modal_wheel_outside(true) stays non-modal (trigger stays in a11y tree),
    //    scrolls its own content on inside wheel without closing, ignores momentum, and
    //    dismisses + scrolls underlying viewport on outside wheel.
    rt.update(|s, _| s.wheel_outside = true);
    settle(&mut rt);
    assert!(
        rt.accessibility_json().to_string().contains(r#""key":"trig""#),
        "Popover::modal_wheel_outside(true) must stay non-modal and keep its trigger in a11y",
    );

    // Wheel inside Popover scrolls pop-scroll without dismissing.
    let (px, py) = rt.find("pop-scroll").expect("pop-scroll mounted");
    rt.wheel(px, py, -50.0);
    settle(&mut rt);
    assert!(rt.state.open && rt.state.closes == 0, "inside wheel must not dismiss Popover");
    assert!((scroll_y(&rt, "pop-tall") - 50.0).abs() < 0.5, "got {}", scroll_y(&rt, "pop-tall"));
    assert_eq!(scroll_y(&rt, "tall"), 0.0, "inside wheel must not scroll background");

    // Momentum outside wheel must not dismiss Popover.
    rt.wheel_event(WheelEvent::new(0.0, -60.0).at(300.0, 150.0).momentum(true));
    settle(&mut rt);
    assert!(rt.state.open && rt.state.closes == 0);
    assert_eq!(scroll_y(&rt, "tall"), 0.0);

    // Non-momentum outside wheel dismisses Popover and scrolls underlying viewport.
    rt.wheel(300.0, 150.0, -120.0);
    settle(&mut rt);
    assert!(!rt.state.open && rt.state.closes == 1);
    assert!((scroll_y(&rt, "tall") - 120.0).abs() < 0.5, "got {}", scroll_y(&rt, "tall"));

    // 3. Works with on_close_tx and forwards outside wheel to an on_wheel target beneath.
    rt.update(|s, _| {
        s.open = true;
        s.use_tx = true;
    });
    settle(&mut rt);
    rt.wheel_event(WheelEvent::new(0.0, -30.0).at(300.0, 240.0));
    settle(&mut rt);
    assert!(!rt.state.open && rt.state.closes == 2);
    assert_eq!(rt.state.canvas_wheels, 1);

    // 4. Dynamic reopen frame-0 inside wheel does not falsely dismiss during entrance fade.
    rt.update(|s, _| s.open = true);
    rt.frame(0.0);
    let (px, py) = rt.find("pop-content").expect("pop-content laid out on frame 0");
    rt.wheel(px, py, -20.0);
    settle(&mut rt);
    assert!(rt.state.open && rt.state.closes == 2, "frame-0 inside wheel must not dismiss Popover");
}

#[test]
fn select_popup_list_and_combobox_modal_wheel_outside() {
    // 1. Select
    {
        struct S {
            open: bool,
            wheel_outside: bool,
            closes: usize,
        }
        fn view(s: &S, _: &mut Cx<S>) -> El {
            let k = Kit::neutral(true);
            let mut layer = Vec::new();
            let opts: Vec<String> = (0..15).map(|i| format!("Option {i}")).collect();
            let sel = Select::new("fruit", &opts)
                .open(s.open)
                .modal_wheel_outside(s.wheel_outside)
                .on_close(|s: &mut S| {
                    s.open = false;
                    s.closes += 1;
                })
                .build(&k, &mut layer);
            root(
                el().w_full()
                    .h_full()
                    .child(scrollable_bg())
                    .child(el().absolute(10.0, 10.0).child(sel)),
                layer,
            )
        }

        let mut rt = Runtime::new(
            S { open: true, wheel_outside: false, closes: 0 },
            view,
            (400.0, 300.0),
            Env::new(true, 1.0),
        );
        settle(&mut rt);
        rt.wheel(320.0, 220.0, -80.0);
        settle(&mut rt);
        assert!(rt.state.open && rt.state.closes == 0 && scroll_y(&rt, "tall") == 0.0);

        rt.update(|s, _| s.wheel_outside = true);
        settle(&mut rt);
        let (lx, ly) = rt.find("fruit-content").expect("select listbox");
        rt.wheel(lx, ly, -40.0);
        settle(&mut rt);
        assert!(rt.state.open && rt.state.closes == 0, "inside wheel scrolls Select without closing");
        assert!(scroll_y(&rt, "rows") > 0.0);
        assert_eq!(scroll_y(&rt, "tall"), 0.0);

        rt.wheel(320.0, 220.0, -80.0);
        settle(&mut rt);
        assert!(!rt.state.open && rt.state.closes == 1);
        assert!((scroll_y(&rt, "tall") - 80.0).abs() < 0.5, "got {}", scroll_y(&rt, "tall"));
    }

    // 2. PopupList: keeps keyboard focus on outside composer while dismissing + scrolling beneath.
    {
        struct S {
            open: bool,
            wheel_outside: bool,
            closes: usize,
        }
        fn view(s: &S, _: &mut Cx<S>) -> El {
            let k = Kit::neutral(true);
            let mut layer = Vec::new();
            let items: Vec<PopupItem> = (0..15).map(|i| PopupItem::new(format!("id{i}"), format!("Item {i}"))).collect();
            PopupList::<S>::new("mentions", "composer")
                .open(s.open)
                .width(160.0)
                .max_height(120.0)
                .items(items)
                .modal_wheel_outside(s.wheel_outside)
                .on_close(|s: &mut S| {
                    s.open = false;
                    s.closes += 1;
                })
                .build(&k, &mut layer);
            let composer = el()
                .key("composer")
                .absolute(10.0, 250.0)
                .size(160.0, 28.0)
                .role("button")
                .label("Composer")
                .focusable(true)
                .child(text("Composer"));
            root(el().w_full().h_full().child(scrollable_bg()).child(composer), layer)
        }

        let mut rt = Runtime::new(
            S { open: true, wheel_outside: false, closes: 0 },
            view,
            (400.0, 300.0),
            Env::new(true, 1.0),
        );
        rt.set_full_keyboard_access(true);
        settle(&mut rt);
        rt.key(KeyEvent { key: Key::Tab, mods: Mods::default() });
        settle(&mut rt);
        assert_eq!(
            rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key),
            Some("composer".into()),
        );

        rt.wheel(320.0, 100.0, -70.0);
        settle(&mut rt);
        assert!(rt.state.open && rt.state.closes == 0 && scroll_y(&rt, "tall") == 0.0);

        rt.update(|s, _| s.wheel_outside = true);
        settle(&mut rt);
        let (px, py) = rt.find("mentions-content").expect("popup list");
        rt.wheel(px, py, -35.0);
        settle(&mut rt);
        assert!(rt.state.open && rt.state.closes == 0, "inside wheel scrolls PopupList without closing");
        assert_eq!(scroll_y(&rt, "tall"), 0.0);

        rt.wheel(320.0, 100.0, -70.0);
        settle(&mut rt);
        assert!(!rt.state.open && rt.state.closes == 1);
        assert!((scroll_y(&rt, "tall") - 70.0).abs() < 0.5, "got {}", scroll_y(&rt, "tall"));
        assert_eq!(
            rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key),
            Some("composer".into()),
            "PopupList outside wheel dismissal must keep focus in outside composer",
        );
    }

    // 3. Combobox
    {
        struct S {
            combo: ComboboxState,
            wheel_outside: bool,
        }
        fn view(s: &S, _: &mut Cx<S>) -> El {
            let k = Kit::neutral(true);
            let mut layer = Vec::new();
            let opts = [ComboboxOption::new("a", "Alpha"), ComboboxOption::new("b", "Beta")];
            let picker = Combobox::new("model", &s.combo, &opts, |s: &mut S| &mut s.combo)
                .width(160.0)
                .modal_wheel_outside(s.wheel_outside)
                .build(&k, &mut layer);
            root(
                el().w_full()
                    .h_full()
                    .child(scrollable_bg())
                    .child(el().absolute(10.0, 10.0).child(picker)),
                layer,
            )
        }

        let mut combo = ComboboxState::default();
        combo.step(ComboboxEvent::Toggle { current: None });
        let mut rt = Runtime::new(
            S { combo, wheel_outside: false },
            view,
            (400.0, 300.0),
            Env::new(true, 1.0),
        );
        settle(&mut rt);
        rt.wheel(320.0, 220.0, -60.0);
        settle(&mut rt);
        assert!(rt.state.combo.is_open() && scroll_y(&rt, "tall") == 0.0);

        rt.update(|s, _| s.wheel_outside = true);
        settle(&mut rt);
        rt.wheel(320.0, 220.0, -60.0);
        settle(&mut rt);
        assert!(!rt.state.combo.is_open());
        assert!((scroll_y(&rt, "tall") - 60.0).abs() < 0.5, "got {}", scroll_y(&rt, "tall"));
    }
}

#[test]
fn popover_modal_wheel_through_scrolls_beneath_while_staying_open() {
    struct S {
        open: bool,
        headless_modal: bool,
        closes: usize,
        canvas_wheels: usize,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let list = scrollable_bg();
        let inner_scroll = col()
            .key("pop-scroll")
            .w(120.0)
            .h(70.0)
            .scroll(ScrollSpec::default())
            .child(el().key("pop-tall").w_full().h(400.0));
        let trigger = el().key("trig").size(40.0, 24.0).role("button").label("Open");
        let trig = if s.headless_modal {
            rune_kit::headless::Popover::new("pop")
                .trigger(trigger)
                .label("Details")
                .open(s.open)
                .modal(true)
                .modal_wheel_through(true)
                .on_close(|s: &mut S| { s.open = false; s.closes += 1; })
                .content(col().child(inner_scroll))
                .build(&mut layer)
        } else {
            Popover::new("pop")
                .trigger(trigger)
                .label("Details")
                .open(s.open)
                .modal_wheel_through(true)
                .on_close(|s: &mut S| { s.open = false; s.closes += 1; })
                .child(inner_scroll)
                .build(&k, &mut layer)
        };
        let canvas = el()
            .key("canvas")
            .absolute(260.0, 200.0)
            .size(120.0, 80.0)
            .on_wheel(|s: &mut S, _, _| { s.canvas_wheels += 1; true });
        root(el().w_full().h_full().child(list).child(canvas).child(el().absolute(10.0, 10.0).child(trig)), layer)
    }

    for headless_modal in [false, true] {
        let mut rt = Runtime::new(
            S { open: true, headless_modal, closes: 0, canvas_wheels: 0 },
            view,
            (400.0, 300.0),
            Env::new(true, 1.0),
        );
        settle(&mut rt);

        // Outside wheel and momentum scroll the viewport beneath without closing the popover.
        rt.wheel(300.0, 120.0, -80.0);
        settle(&mut rt);
        assert!(rt.state.open && rt.state.closes == 0, "headless_modal={headless_modal}");
        assert!((scroll_y(&rt, "tall") - 80.0).abs() < 0.5, "headless_modal={headless_modal}: got {}", scroll_y(&rt, "tall"));

        rt.wheel_event(WheelEvent::new(0.0, -40.0).at(300.0, 120.0).momentum(true));
        settle(&mut rt);
        assert!(rt.state.open && rt.state.closes == 0, "headless_modal={headless_modal}");
        assert!((scroll_y(&rt, "tall") - 120.0).abs() < 0.5, "headless_modal={headless_modal}: got {}", scroll_y(&rt, "tall"));

        // Outside wheel reaches an on_wheel handler beneath.
        rt.wheel_event(WheelEvent::new(0.0, -20.0).at(300.0, 240.0));
        settle(&mut rt);
        assert!(rt.state.open && rt.state.closes == 0 && rt.state.canvas_wheels == 1, "headless_modal={headless_modal}");

        // Inside wheel scrolls the popover's own content and not the background.
        let (px, py) = rt.find("pop-scroll").expect("pop-scroll mounted");
        rt.wheel(px, py, -50.0);
        settle(&mut rt);
        assert!(rt.state.open && rt.state.closes == 0, "headless_modal={headless_modal}");
        assert!((scroll_y(&rt, "pop-tall") - 50.0).abs() < 0.5, "headless_modal={headless_modal}: got {}", scroll_y(&rt, "pop-tall"));
        assert!((scroll_y(&rt, "tall") - 120.0).abs() < 0.5, "headless_modal={headless_modal}: bg moved");

        // Outside press still dismisses the popover.
        rt.pointer_down(300.0, 120.0);
        rt.pointer_up(300.0, 120.0);
        settle(&mut rt);
        assert!(!rt.state.open && rt.state.closes == 1, "headless_modal={headless_modal}");
    }
}
