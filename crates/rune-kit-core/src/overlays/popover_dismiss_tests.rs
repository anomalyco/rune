use rune::{
    Color, Cx, El, Env, Key, KeyEvent, KeyHandler, Mods, PointerButton, Runtime, Shadow, Tx, col,
    el, row, text,
};

use super::Popover;
use crate::{Button, Kit, Placement, root};

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);
}

fn live_el<S: 'static>(rt: &Runtime<S>, key: &str) -> Option<rune::ElementInfo> {
    rt.elements().into_iter().find(|e| !e.exiting && e.key.as_deref() == Some(key))
}

fn click_key<S: 'static>(rt: &mut Runtime<S>, key: &str) {
    let (x, y) = rt.find(key).unwrap_or_else(|| panic!("missing clickable element {key:?}"));
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    settle(rt);
}

fn press_key<S: 'static>(rt: &mut Runtime<S>, key: Key) {
    rt.key(KeyEvent { key, mods: Mods::default() });
    settle(rt);
}

#[test]
fn non_blocking_popover_excludes_anchor_and_nested_children_by_default() {
    struct S {
        open: bool,
        use_external_anchor: bool,
        exclude_anchor: bool,
        closes: usize,
        toggle_clicks: usize,
        extra_clicks: usize,
        outside_clicks: usize,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let outside = Button::new("Outside")
            .on_press(|s: &mut S| s.outside_clicks += 1)
            .build(&k)
            .key("outside-btn")
            .absolute(16.0, 16.0)
            .size(90.0, 32.0);
        let extra = row()
            .key("extra-tool")
            .absolute(120.0, 16.0)
            .size(90.0, 32.0)
            .center_y()
            .on_press(|s: &mut S| s.extra_clicks += 1)
            .child(el().key("extra-icon").size(16.0, 16.0))
            .child(text("Pin").key("extra-label"));

        let toggle_el = row()
            .key("toggle-btn")
            .size(110.0, 32.0)
            .center_y()
            .on_press(|s: &mut S| {
                s.toggle_clicks += 1;
                s.open = !s.open;
            })
            .child(el().key("toggle-icon").size(16.0, 16.0))
            .child(text("Share").key("toggle-label"));

        let mut pop = Popover::new("share")
            .label("Share")
            .placement(Placement::BottomStart)
            .width(180.0)
            .open(s.open)
            .non_blocking_dismiss(true)
            .exclude_anchor_press(s.exclude_anchor)
            .exclude_dismiss_key("extra-tool")
            .on_close(|s: &mut S| {
                s.open = false;
                s.closes += 1;
            })
            .child(text("Body").key("pop-body"));

        let trigger_slot = if s.use_external_anchor {
            pop = pop.anchor_key("ext-anchor");
            pop.build_overlay(&k, &mut layer);
            toggle_el.key("ext-anchor").absolute(240.0, 16.0)
        } else {
            pop.trigger(toggle_el).build(&k, &mut layer).absolute(240.0, 16.0)
        };

        root(
            el().size(480.0, 320.0).child(outside).child(extra).child(trigger_slot),
            layer,
        )
    }

    // 1. Built-in trigger (`{key}-trigger`): pressing nested icon/label closes once (no double-toggle).
    let mut rt = Runtime::new(
        S {
            open: true,
            use_external_anchor: false,
            exclude_anchor: true,
            closes: 0,
            toggle_clicks: 0,
            extra_clicks: 0,
            outside_clicks: 0,
        },
        view,
        (480.0, 320.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);
    assert!(live_el(&rt, "share-content").is_some());

    // Clicking nested child inside `{key}-trigger` does NOT fire on_close; toggle closes cleanly.
    click_key(&mut rt, "toggle-icon");
    assert!(!rt.state.open, "toggle button closes once without reopening");
    assert_eq!(rt.state.toggle_clicks, 1);
    assert_eq!(rt.state.closes, 0, "excluded anchor press must not call on_close");

    // Reopen via toggle, then click nested child of extra excluded key: stays open.
    click_key(&mut rt, "toggle-label");
    assert!(rt.state.open);
    click_key(&mut rt, "extra-icon");
    assert!(rt.state.open, "excluded key descendant must keep popover open");
    assert_eq!(rt.state.extra_clicks, 1);
    assert_eq!(rt.state.closes, 0);

    // Clicking an unrelated outside button dismisses AND passes through.
    click_key(&mut rt, "outside-btn");
    assert!(!rt.state.open);
    assert_eq!(rt.state.closes, 1);
    assert_eq!(rt.state.outside_clicks, 1);

    // 2. External `anchor_key`: nested child inside anchor is also excluded by default.
    rt.update(|s, _| {
        s.use_external_anchor = true;
        s.open = true;
        s.closes = 0;
        s.toggle_clicks = 0;
    });
    settle(&mut rt);
    click_key(&mut rt, "toggle-icon");
    assert!(!rt.state.open, "external anchor toggle closes cleanly");
    assert_eq!(rt.state.toggle_clicks, 1);
    assert_eq!(rt.state.closes, 0);

    // 3. Opting out via `exclude_anchor_press(false)` lets anchor press fire `on_close`.
    rt.update(|s, _| {
        s.exclude_anchor = false;
        s.open = true;
        s.closes = 0;
        s.toggle_clicks = 0;
    });
    settle(&mut rt);
    click_key(&mut rt, "toggle-icon");
    assert_eq!(rt.state.closes, 1, "exclude_anchor_press(false) invokes on_close on anchor press");
    assert_eq!(rt.state.toggle_clicks, 1);
    assert!(rt.state.open, "without exclusion, close + toggle reopens on the same click");
}

#[test]
fn popover_exclude_dismiss_keys_ignores_multiple_targets() {
    struct S {
        open: bool,
        closes: usize,
        a_clicks: usize,
        b_clicks: usize,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let a = el().key("keep-a").absolute(16.0, 16.0).size(60.0, 28.0).on_press(|s: &mut S| s.a_clicks += 1);
        let b = el().key("keep-b").absolute(90.0, 16.0).size(60.0, 28.0).on_press(|s: &mut S| s.b_clicks += 1);
        let anchor = el().key("anc").absolute(200.0, 16.0).size(60.0, 28.0);
        Popover::new("multi")
            .anchor_key("anc")
            .open(s.open)
            .non_blocking_dismiss(true)
            .exclude_dismiss_keys(["keep-a", "", "keep-b"])
            .on_close(|s: &mut S| {
                s.open = false;
                s.closes += 1;
            })
            .child(text("Hi"))
            .build_overlay(&k, &mut layer);
        root(el().size(400.0, 260.0).child(a).child(b).child(anchor), layer)
    }

    let mut rt = Runtime::new(
        S { open: true, closes: 0, a_clicks: 0, b_clicks: 0 },
        view,
        (400.0, 260.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);
    click_key(&mut rt, "keep-a");
    click_key(&mut rt, "keep-b");
    assert!(rt.state.open);
    assert_eq!((rt.state.a_clicks, rt.state.b_clicks, rt.state.closes), (1, 1, 0));

    // Clicking empty background outside all excluded keys dismisses.
    rt.pointer_down(20.0, 220.0);
    rt.pointer_up(20.0, 220.0);
    settle(&mut rt);
    assert!(!rt.state.open);
    assert_eq!(rt.state.closes, 1);
}

#[test]
fn popover_content_key_escape_override_focus_return_shadows_and_on_key() {
    struct S {
        open: bool,
        kit_escape: bool,
        close_on_escape: Option<bool>,
        focus_return: bool,
        focus_return_key: Option<String>,
        custom_shadows: Option<Vec<Shadow>>,
        consume_escape: bool,
        use_handler: bool,
        keys_seen: Vec<Key>,
        closes: usize,
    }

    fn view(s: &S, cx: &mut Cx<S>) -> El {
        // Disable default neighbor focus rescue (which picks the last focusable sibling before the
        // overlay layer) so step 6 isolates `focus_return(false)`; step 4's explicit `focus_return`
        // still restores `custom-return`.
        cx.no_focus_rescue();
        let mut k = Kit::neutral(true);
        k.popover_escape = s.kit_escape;
        let mut layer = Vec::new();
        let other = Button::new("Other")
            .on_press(|_: &mut S| {})
            .build(&k)
            .key("other-focus")
            .absolute(16.0, 16.0)
            .size(90.0, 28.0);
        let custom_return = Button::new("CustomReturn")
            .on_press(|_: &mut S| {})
            .build(&k)
            .key("custom-return")
            .absolute(120.0, 16.0)
            .size(110.0, 28.0);

        let mut pop = Popover::new("cfg")
            .content_key("custom-panel")
            .trigger(
                Button::new("Trigger")
                    .on_press(|s: &mut S| s.open = true)
                    .build(&k)
                    .key("trig-btn"),
            )
            .open(s.open)
            .focus_return(s.focus_return)
            .on_close(|s: &mut S| {
                s.open = false;
                s.closes += 1;
            })
            .child(
                Button::new("Inside")
                    .on_press(|_: &mut S| {})
                    .build(&k)
                    .key("inside-btn"),
            );

        if let Some(esc) = s.close_on_escape {
            pop = pop.close_on_escape(esc);
        }
        if let Some(key) = &s.focus_return_key {
            pop = pop.focus_return_key(key.clone());
        }
        if let Some(sh) = &s.custom_shadows {
            pop = pop.shadows(sh.clone());
        }
        let consume = s.consume_escape;
        if s.use_handler {
            pop = pop.on_key_handler(KeyHandler::new(move |s: &mut S, ev: &KeyEvent, _tx: &mut Tx| {
                s.keys_seen.push(ev.key.clone());
                consume && ev.key == Key::Escape
            }));
        } else {
            pop = pop.on_key(move |s: &mut S, ev: &KeyEvent, _tx: &mut Tx| {
                s.keys_seen.push(ev.key.clone());
                consume && ev.key == Key::Escape
            });
        }

        let trigger = pop.build(&k, &mut layer).absolute(260.0, 16.0);
        root(
            col().size(480.0, 320.0).child(other).child(custom_return).child(trigger),
            layer,
        )
    }

    let mut rt = Runtime::new(
        S {
            open: true,
            kit_escape: false,
            close_on_escape: Some(true),
            focus_return: true,
            focus_return_key: Some("custom-return".into()),
            custom_shadows: None,
            consume_escape: false,
            use_handler: false,
            keys_seen: Vec::new(),
            closes: 0,
        },
        view,
        (480.0, 320.0),
        Env::new(true, 1.0),
    );
    rt.set_full_keyboard_access(true);
    settle(&mut rt);

    // 1. Custom `content_key` mounts panel under "custom-panel" instead of "cfg-content".
    assert!(live_el(&rt, "custom-panel").is_some());
    assert!(live_el(&rt, "cfg-content").is_none());

    // Default shadows match kit elevation.
    let default_shadow_len = rt.presented_pose("custom-panel").expect("pose").shadows().len();
    assert!(default_shadow_len > 0, "default popover paints elevation shadows");

    // 2. `shadows(Vec::new())` clears elevation shadows; custom `Shadow` paints exactly that layer.
    rt.update(|s, _| s.custom_shadows = Some(Vec::new()));
    settle(&mut rt);
    assert!(
        rt.presented_pose("custom-panel").expect("pose").shadows().is_empty(),
        "empty shadows disables elevation"
    );

    let custom_sh = Shadow {
        x: 0.0,
        y: 8.0,
        blur: 16.0,
        spread: 2.0,
        color: Color { r: 0.1, g: 0.2, b: 0.3, a: 0.6 },
        inset: false,
    };
    rt.update(move |s, _| s.custom_shadows = Some(vec![custom_sh]));
    settle(&mut rt);
    let presented = rt.presented_pose("custom-panel").expect("pose");
    assert_eq!(presented.shadows().len(), 1);
    assert!((presented.shadows()[0].blur - 16.0).abs() < 0.05);

    // 3. `on_key` receives keys bubbling from inside; consuming Escape prevents dismiss.
    rt.update(|s, tx| {
        s.consume_escape = true;
        tx.focus("inside-btn", true);
    });
    settle(&mut rt);
    press_key(&mut rt, Key::Down);
    press_key(&mut rt, Key::Escape);
    assert!(rt.state.open, "consumed Escape in on_key must not dismiss");
    assert_eq!(rt.state.keys_seen, vec![Key::Down, Key::Escape]);

    // 4. Declining Escape in `on_key_handler` lets `close_on_escape(true)` override `kit_escape = false`
    //    and returns focus to `focus_return_key("custom-return")`.
    rt.update(|s, _| {
        s.consume_escape = false;
        s.use_handler = true;
        s.keys_seen.clear();
    });
    settle(&mut rt);
    press_key(&mut rt, Key::Escape);
    assert!(!rt.state.open, "close_on_escape(true) overrides kit_escape = false");
    assert_eq!(rt.state.closes, 1);
    assert_eq!(rt.state.keys_seen, vec![Key::Escape]);
    assert_eq!(rt.presented_focus_key(), Some("custom-return"));

    // 5. `close_on_escape(false)` overrides `kit_escape = true`.
    rt.update(|s, tx| {
        s.open = true;
        s.kit_escape = true;
        s.close_on_escape = Some(false);
        s.closes = 0;
        tx.focus("inside-btn", true);
    });
    settle(&mut rt);
    press_key(&mut rt, Key::Escape);
    assert!(rt.state.open, "close_on_escape(false) overrides kit_escape = true");
    assert_eq!(rt.state.closes, 0);

    // 6. `focus_return(false)` does not steal focus back to trigger or custom-return on close.
    rt.update(|s, tx| {
        s.focus_return = false;
        s.close_on_escape = Some(true);
        tx.focus("inside-btn", true);
    });
    settle(&mut rt);
    press_key(&mut rt, Key::Escape);
    assert!(!rt.state.open);
    assert_ne!(rt.presented_focus_key(), Some("custom-return"));
    assert_ne!(rt.presented_focus_key(), Some("trig-btn"));
}

#[test]
fn non_blocking_popover_ignores_back_forward_and_other_buttons() {
    struct S {
        open: bool,
        non_blocking: bool,
        exclude_anchor: bool,
        closes: usize,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let anchor = el().key("anc").absolute(200.0, 16.0).size(60.0, 28.0);
        Popover::new("nav")
            .anchor_key("anc")
            .placement(Placement::BottomStart)
            .width(160.0)
            .open(s.open)
            .non_blocking_dismiss(s.non_blocking)
            .exclude_anchor_press(s.exclude_anchor)
            .on_close(|s: &mut S| {
                s.open = false;
                s.closes += 1;
            })
            .child(text("Body"))
            .build_overlay(&k, &mut layer);
        root(el().size(400.0, 260.0).child(anchor), layer)
    }

    let mut rt = Runtime::new(
        S { open: true, non_blocking: false, exclude_anchor: true, closes: 0 },
        view,
        (400.0, 260.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    for (non_blocking, exclude_anchor) in [(false, true), (true, true), (true, false)] {
        rt.update(|s, _| {
            s.open = true;
            s.non_blocking = non_blocking;
            s.exclude_anchor = exclude_anchor;
            s.closes = 0;
        });
        settle(&mut rt);
        assert!(live_el(&rt, "nav-content").is_some());

        for btn in [PointerButton::Back, PointerButton::Forward, PointerButton::Other(6)] {
            rt.button_down(20.0, 220.0, btn);
            rt.button_up(20.0, 220.0, btn);
            settle(&mut rt);
            assert!(
                rt.state.open,
                "outside {btn:?} must keep popover open (non_blocking={non_blocking}, exclude_anchor={exclude_anchor})"
            );
            assert_eq!(rt.state.closes, 0);
        }

        rt.pointer_down(20.0, 220.0);
        rt.pointer_up(20.0, 220.0);
        settle(&mut rt);
        assert!(!rt.state.open, "outside primary press must close popover");
        assert_eq!(rt.state.closes, 1);

        rt.update(|s, _| s.open = true);
        settle(&mut rt);
        rt.secondary_down(20.0, 220.0);
        rt.secondary_up(20.0, 220.0);
        settle(&mut rt);
        assert!(!rt.state.open, "outside secondary press must close popover");
        assert_eq!(rt.state.closes, 2);
    }
}
