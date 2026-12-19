//! Headless `Runtime` regression tests for preserving focus and keyboard routing on offscreen
//! virtualized non-input controls (`VirtualFocus`).

use std::collections::HashSet;

use super::*;
use crate::{Keymap, TextEdit, TextStyle, text_input};

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    for _ in 0..120 {
        if !rt.frame(1.0 / 120.0) {
            return;
        }
    }
    panic!("runtime did not settle");
}

fn click<S: 'static>(rt: &mut Runtime<S>, key: &str) {
    let (x, y) = rt
        .find(key)
        .unwrap_or_else(|| panic!("missing element {key:?}"));
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    settle(rt);
}

fn press_shift<S: 'static>(rt: &mut Runtime<S>, key: Key) {
    rt.key(KeyEvent {
        key,
        mods: Mods {
            shift: true,
            ..Mods::default()
        },
    });
    rt.frame(0.0);
}

fn focused_path<S: 'static>(rt: &Runtime<S>) -> Option<&str> {
    rt.core().kbd.focus.path()
}

fn scroll_bottom<S: 'static>(rt: &mut Runtime<S>, key: &'static str) {
    rt.update(move |_, tx| {
        tx.scroll_to_bottom(key);
        tx.instant();
    });
    settle(rt);
}

fn scroll_to_y<S: 'static>(rt: &mut Runtime<S>, key: &'static str, y: f32) {
    rt.update(move |_, tx| tx.scroll_to_instant(key, 0.0, y));
    settle(rt);
}

fn text_style() -> TextStyle {
    TextStyle::new(14.0, 400.0)
}

#[test]
fn offscreen_scroll_leaves_sibling_text_input_untouched() {
    #[derive(Default)]
    struct Form {
        field: TextEdit,
        pressed: Option<usize>,
        with_press: bool,
        eager: bool,
    }

    fn view(s: &Form, _: &mut Cx<Form>) -> El {
        let with_press = s.with_press;
        let list = if s.eager {
            let mut c = col().key("rows").w_full().growth(GrowthSpec::default()).virtualize(40.0);
            for i in 0..64 {
                c = c.child(el().key(format!("r{i}")).size(300.0, 40.0).focusable(true));
            }
            c
        } else {
            col()
                .key("rows")
                .growth(GrowthSpec::default())
                .virtual_rows(
                    64,
                    40.0,
                    |_: &Form, i| Cow::Owned(format!("r{i}")),
                    move |_: &Form, i| {
                        let item = el().size(300.0, 40.0).focusable(true);
                        if with_press {
                            item.on_press(move |s: &mut Form| s.pressed = Some(i))
                        } else {
                            item
                        }
                    },
                )
        };
        col()
            .size(300.0, 230.0)
            .child(
                text_input(&s.field, text_style())
                    .key("search")
                    .size(300.0, 30.0)
                    .on_edit(|s: &mut Form| &mut s.field),
            )
            .child(
                col()
                    .key("pane")
                    .size(300.0, 200.0)
                    .scroll(ScrollSpec {
                        stick_bottom: false,
                    })
                    .child(list),
            )
    }

    let make = |with_press: bool, eager: bool| {
        let mut rt = Runtime::new(
            Form {
                with_press,
                eager,
                ..Form::default()
            },
            view,
            (300.0, 230.0),
            Env::new(true, 1.0),
        );
        rt.set_system_reduced_motion(true);
        rt.set_full_keyboard_access(true);
        settle(&mut rt);
        rt
    };

    // 1. Programmatic instant scroll after clicking a pressable row.
    let mut rt = make(true, false);
    click(&mut rt, "r2");
    assert_eq!(rt.state.pressed, Some(2));
    assert!(!rt.state.field.focused);
    scroll_bottom(&mut rt, "pane");
    assert!(rt.find("r2").is_none() && rt.find("r63").is_some());
    assert!(
        !rt.state.field.focused,
        "programmatic scroll must not rescue focus to sibling input"
    );
    assert!(focused_path(&rt).is_some_and(|p| p.ends_with("/r2")));
    assert!(rt.core().commit.prev_virtual_focus.is_none());
    press(&mut rt, Key::Text("Y".into()));
    settle(&mut rt);
    assert!(
        rt.state.field.text.is_empty(),
        "keystroke must not reach sibling input"
    );
    assert!(focused_path(&rt).is_some_and(|p| p.ends_with("/r2")));

    // 2. Wheel scroll after clicking a pressable row.
    let mut rt = make(true, false);
    click(&mut rt, "r2");
    for _ in 0..8 {
        rt.wheel(150.0, 120.0, -400.0);
        settle(&mut rt);
    }
    assert!(rt.find("r2").is_none(), "wheel scroll should cull r2");
    assert!(!rt.state.field.focused);
    press(&mut rt, Key::Text("Y".into()));
    settle(&mut rt);
    assert!(rt.state.field.text.is_empty());
    assert!(focused_path(&rt).is_some_and(|p| p.ends_with("/r2")));

    // 3. Local Tab focus move (no commit) before scrolling.
    let mut rt = make(true, false);
    click(&mut rt, "r0");
    press(&mut rt, Key::Tab);
    assert_eq!(rt.presented_focus_key(), Some("r1"));
    scroll_bottom(&mut rt, "pane");
    assert!(rt.find("r1").is_none());
    assert!(!rt.state.field.focused);
    assert!(focused_path(&rt).is_some_and(|p| p.ends_with("/r1")));
    press(&mut rt, Key::Text("Y".into()));
    assert!(rt.state.field.text.is_empty());

    // 4. Pure focusable row (non-mutating click, no on_press).
    let mut rt = make(false, false);
    click(&mut rt, "r2");
    assert_eq!(rt.presented_focus_key(), Some("r2"));
    scroll_bottom(&mut rt, "pane");
    assert!(rt.find("r2").is_none());
    assert!(!rt.state.field.focused);
    assert!(focused_path(&rt).is_some_and(|p| p.ends_with("/r2")));
    press(&mut rt, Key::Text("Y".into()));
    assert!(rt.state.field.text.is_empty());

    // 5. Eager `.virtualize(..)` list.
    let mut rt = make(false, true);
    click(&mut rt, "r2");
    scroll_bottom(&mut rt, "pane");
    assert!(rt.find("r2").is_none());
    assert!(!rt.state.field.focused);
    assert!(focused_path(&rt).is_some_and(|p| p.ends_with("/r2")));
    press(&mut rt, Key::Text("Y".into()));
    assert!(rt.state.field.text.is_empty());
}

#[test]
fn offscreen_focus_routes_press_keys_preview_and_keymap() {
    #[derive(Default)]
    struct S {
        log: Vec<(&'static str, bool)>,
        consume_row_preview: bool,
        takes_return: bool,
        pressed: usize,
        default_pressed: usize,
        pinged: usize,
        row_starred: usize,
        row_intercepts_ping: bool,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let takes_return = s.takes_return;
        col()
            .key("outer")
            .size(300.0, 200.0)
            .on_key_preview(|s: &mut S, ev, tx| {
                if ev.key == Key::Text("x".into()) {
                    s.log.push(("outer-pre", tx.key_on_focused()));
                }
                false
            })
            .on_key(|s: &mut S, ev, tx| {
                if ev.key == Key::Text("x".into()) {
                    s.log.push(("outer-key", tx.key_on_focused()));
                }
                false
            })
            .child(
                el().key("def")
                    .size(60.0, 24.0)
                    .default_button()
                    .on_press(|s: &mut S| s.default_pressed += 1),
            )
            .child(
                col()
                    .key("pane")
                    .size(300.0, 120.0)
                    .scroll(ScrollSpec {
                        stick_bottom: false,
                    })
                    .child(
                        col()
                            .key("rows")
                            .key_context("ListCtx")
                            .on_action_id("list.ping", |s: &mut S, _| {
                                s.pinged += 1;
                                true
                            })
                            .on_key_preview(|s: &mut S, ev, tx| {
                                if ev.key == Key::Text("x".into()) {
                                    s.log.push(("list-pre", tx.key_on_focused()));
                                }
                                false
                            })
                            .on_key(|s: &mut S, ev, tx| {
                                if ev.key == Key::Text("x".into()) {
                                    s.log.push(("list-key", tx.key_on_focused()));
                                }
                                false
                            })
                            .growth(GrowthSpec::default())
                            .virtual_rows(
                                64,
                                40.0,
                                |_: &S, i| Cow::Owned(format!("r{i}")),
                                move |_: &S, i| {
                                    let btn = el()
                                        .key(format!("b{i}"))
                                        .size(100.0, 30.0)
                                        .focusable(true)
                                        .on_press(|s: &mut S| s.pressed += 1)
                                        .on_key_preview(|s: &mut S, ev, tx| {
                                            if ev.key == Key::Text("x".into()) {
                                                s.log.push(("btn-pre", tx.key_on_focused()));
                                            }
                                            false
                                        })
                                        .on_key(|s: &mut S, ev, tx| {
                                            if ev.key == Key::Text("x".into()) {
                                                s.log.push(("btn-key", tx.key_on_focused()));
                                            }
                                            false
                                        });
                                    let btn = if takes_return {
                                        btn.press_on_return()
                                    } else {
                                        btn
                                    };
                                    col()
                                        .size(300.0, 40.0)
                                        .key_context("RowCtx")
                                        .on_action_id("row.star", |s: &mut S, _| {
                                            s.row_starred += 1;
                                            true
                                        })
                                        .on_action_id("list.ping", |s: &mut S, _| {
                                            if s.row_intercepts_ping {
                                                s.row_starred += 10;
                                                true
                                            } else {
                                                false
                                            }
                                        })
                                        .on_key_preview(|s: &mut S, ev, tx| {
                                            if ev.key == Key::Text("x".into()) {
                                                s.log.push(("row-pre", tx.key_on_focused()));
                                                return s.consume_row_preview;
                                            }
                                            false
                                        })
                                        .on_key(|s: &mut S, ev, tx| {
                                            if ev.key == Key::Text("x".into()) {
                                                s.log.push(("row-key", tx.key_on_focused()));
                                            }
                                            false
                                        })
                                        .child(btn)
                                },
                            ),
                    ),
            )
    }

    let km = Keymap::new()
        .bind_when("ctrl+k", "ListCtx", "list.ping")
        .bind_when("ctrl+s", "RowCtx", "row.star");
    let mut rt = Runtime::new(
        S {
            takes_return: true,
            ..S::default()
        },
        view,
        (300.0, 200.0),
        Env::new(true, 1.0),
    )
    .with_keymap(km);
    rt.set_system_reduced_motion(true);
    settle(&mut rt);

    click(&mut rt, "b2");
    assert_eq!(rt.state.pressed, 1);
    rt.state.pressed = 0;
    scroll_bottom(&mut rt, "pane");
    assert!(rt.find("b2").is_none());
    assert!(focused_path(&rt).is_some_and(|p| p.ends_with("/r2/b2")));

    // Space and Enter (with press_on_return) activate the offscreen control, not default_button.
    press(&mut rt, Key::Text(" ".into()));
    press(&mut rt, Key::Enter);
    assert_eq!(rt.state.pressed, 2);
    assert_eq!(rt.state.default_pressed, 0);

    // Without press_on_return, Enter reaches default_button.
    rt.update(|s, _| s.takes_return = false);
    settle(&mut rt);
    press(&mut rt, Key::Enter);
    assert_eq!(rt.state.pressed, 2);
    assert_eq!(rt.state.default_pressed, 1);

    // Preview runs outermost-to-target, on_key runs target-to-outermost, key_on_focused only on target.
    press(&mut rt, Key::Text("x".into()));
    assert_eq!(
        rt.state.log,
        vec![
            ("outer-pre", false),
            ("list-pre", false),
            ("row-pre", false),
            ("btn-pre", true),
            ("btn-key", true),
            ("row-key", false),
            ("list-key", false),
            ("outer-key", false),
        ]
    );

    // Consuming preview stops propagation before target and bubble phase.
    rt.update(|s, _| {
        s.log.clear();
        s.consume_row_preview = true;
    });
    settle(&mut rt);
    press(&mut rt, Key::Text("x".into()));
    assert_eq!(
        rt.state.log,
        vec![
            ("outer-pre", false),
            ("list-pre", false),
            ("row-pre", false)
        ]
    );

    // Row-local keymap context & action resolve first; declined actions bubble to host list.
    assert!(rt.active_key_context().has_tag("RowCtx"));
    assert!(rt.core().is_action_available("row.star"));
    rt.key(KeyEvent { key: Key::Command('s'), mods: Mods { ctrl: true, ..Mods::default() } });
    settle(&mut rt);
    assert_eq!(rt.state.row_starred, 1);

    rt.update(|s, _| s.row_intercepts_ping = true);
    settle(&mut rt);
    rt.key(KeyEvent { key: Key::Command('k'), mods: Mods { ctrl: true, ..Mods::default() } });
    settle(&mut rt);
    assert_eq!(rt.state.row_starred, 11);
    assert_eq!(rt.state.pinged, 0);

    rt.update(|s, _| s.row_intercepts_ping = false);
    settle(&mut rt);
    rt.key(KeyEvent { key: Key::Command('k'), mods: Mods { ctrl: true, ..Mods::default() } });
    settle(&mut rt);
    assert_eq!(rt.state.pinged, 1);
}

#[test]
fn offscreen_focus_tab_and_shift_tab_order() {
    struct S {
        grouped: bool,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut list = col()
            .key("rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                64,
                ROW_H,
                |_: &S, i| Cow::Owned(format!("r{i}")),
                |_: &S, _| el().size(240.0, ROW_H).role("option").focusable(true),
            )
            .virtual_overscan(0.0, 0.0);
        if s.grouped {
            list = list.role("listbox").focus_group();
        }
        col()
            .size(240.0, 200.0)
            .child(el().key("before").size(100.0, 24.0).focusable(true))
            .child(
                col()
                    .key("pane")
                    .size(240.0, VP_H)
                    .scroll(ScrollSpec {
                        stick_bottom: false,
                    })
                    .child(list),
            )
            .child(el().key("after").size(100.0, 24.0).focusable(true))
    }

    let make = |grouped: bool| {
        let mut rt = Runtime::new(S { grouped }, view, (240.0, 200.0), Env::new(true, 1.0));
        rt.set_system_reduced_motion(true);
        rt.set_full_keyboard_access(true);
        settle(&mut rt);
        rt
    };

    // Non-group: offscreen above mounted window.
    let mut rt = make(false);
    click(&mut rt, "r2");
    scroll_bottom(&mut rt, "pane");
    let first_mounted = format!("r{}", virtual_range(&rt).start);
    assert!(!virtual_range(&rt).contains(&2));
    press(&mut rt, Key::Tab);
    assert_eq!(rt.presented_focus_key(), Some(first_mounted.as_str()));

    scroll_to_y(&mut rt, "pane", 0.0);
    click(&mut rt, "r2");
    scroll_bottom(&mut rt, "pane");
    press_shift(&mut rt, Key::Tab);
    assert_eq!(rt.presented_focus_key(), Some("before"));

    // Non-group: offscreen below mounted window.
    scroll_bottom(&mut rt, "pane");
    click(&mut rt, "r60");
    scroll_to_y(&mut rt, "pane", 0.0);
    let last_mounted = format!("r{}", virtual_range(&rt).end - 1);
    assert!(!virtual_range(&rt).contains(&60));
    press(&mut rt, Key::Tab);
    assert_eq!(rt.presented_focus_key(), Some("after"));

    scroll_bottom(&mut rt, "pane");
    click(&mut rt, "r60");
    scroll_to_y(&mut rt, "pane", 0.0);
    press_shift(&mut rt, Key::Tab);
    assert_eq!(rt.presented_focus_key(), Some(last_mounted.as_str()));

    // Roving group: Tab exits forward to `after`, Shift+Tab exits backward to `before`.
    let mut rt = make(true);
    click(&mut rt, "r2");
    scroll_bottom(&mut rt, "pane");
    assert!(!virtual_range(&rt).contains(&2));
    press(&mut rt, Key::Tab);
    assert_eq!(rt.presented_focus_key(), Some("after"));

    scroll_to_y(&mut rt, "pane", 0.0);
    click(&mut rt, "r2");
    scroll_bottom(&mut rt, "pane");
    press_shift(&mut rt, Key::Tab);
    assert_eq!(rt.presented_focus_key(), Some("before"));
}

#[test]
fn offscreen_roving_group_navigation_and_prefix_bootstrap() {
    let mut labels: Vec<String> = (0..600).map(|i| format!("Item {i:03}")).collect();
    labels[0] = "Alpha 0".into();
    labels[300] = "Zephyr".into();
    let mut rt = Runtime::new(
        ListApp {
            role: "listbox",
            labels,
        },
        list_view,
        (240.0, VP_H),
        Env::new(true, 1.0),
    );
    rt.set_system_reduced_motion(true);
    rt.frame(0.0);
    // Focus via pure-local keyboard moves so Frame-0 PrefixBootstrap remains unhydrated.
    press(&mut rt, Key::Tab);
    press(&mut rt, Key::Down);
    press(&mut rt, Key::Down);
    assert_eq!(rt.presented_focus_key(), Some("row-2"));
    assert!(rt.core().has_unhydrated_virtual_prefix());

    let wheel_down = |rt: &mut Runtime<ListApp>| {
        for _ in 0..3 {
            rt.wheel(120.0, 60.0, -200.0);
        }
        settle(rt);
    };

    // Wheel-scroll via remount so row-2 culls while the tail > 256 stays unhydrated.
    wheel_down(&mut rt);
    assert!(!virtual_range(&rt).contains(&2));
    assert!(focused_path(&rt).is_some_and(|p| p.ends_with("/row-2")));
    assert!(rt.core().has_unhydrated_virtual_prefix());

    press(&mut rt, Key::Down);
    settle(&mut rt);
    assert_eq!(rt.presented_focus_key(), Some("row-3"));
    assert!(rt.core().has_unhydrated_virtual_prefix());

    wheel_down(&mut rt);
    assert!(!virtual_range(&rt).contains(&3) && rt.core().has_unhydrated_virtual_prefix());
    press(&mut rt, Key::Up);
    settle(&mut rt);
    assert_eq!(rt.presented_focus_key(), Some("row-2"));

    wheel_down(&mut rt);
    assert!(!virtual_range(&rt).contains(&2) && rt.core().has_unhydrated_virtual_prefix());
    press(&mut rt, Key::PageDown);
    settle(&mut rt);
    assert_eq!(rt.presented_focus_key(), Some("row-6"));

    wheel_down(&mut rt);
    assert!(!virtual_range(&rt).contains(&6) && rt.core().has_unhydrated_virtual_prefix());
    press(&mut rt, Key::Home);
    settle(&mut rt);
    assert_eq!(rt.presented_focus_key(), Some("row-0"));

    // Type-select from an offscreen focused row hydrates only as far as row-300.
    wheel_down(&mut rt);
    assert!(!virtual_range(&rt).contains(&0) && rt.core().has_unhydrated_virtual_prefix());
    press(&mut rt, Key::Text("z".into()));
    settle(&mut rt);
    assert_eq!(rt.presented_focus_key(), Some("row-300"));
    assert!(rt.core().has_unhydrated_virtual_prefix());

    // End from offscreen row-300 hydrates the remaining tail and lands on row-599.
    wheel_down(&mut rt);
    assert!(!virtual_range(&rt).contains(&300) && rt.core().has_unhydrated_virtual_prefix());
    press(&mut rt, Key::End);
    settle(&mut rt);
    assert_eq!(rt.presented_focus_key(), Some("row-599"));
    assert!(!rt.core().has_unhydrated_virtual_prefix());

    // Clamped `list` role: Up at row 0 and Down at last row while unmounted scroll back & remount.
    let mut clamped = Runtime::new(
        ListApp {
            role: "list",
            labels: (0..64).map(|i| format!("Row {i}")).collect(),
        },
        list_view,
        (240.0, VP_H),
        Env::new(true, 1.0),
    );
    clamped.set_system_reduced_motion(true);
    clamped.frame(0.0);
    clamped.update(|_, tx| tx.focus("row-0", true));
    settle(&mut clamped);
    scroll_bottom(&mut clamped, "vp");
    assert!(!virtual_range(&clamped).contains(&0));
    press(&mut clamped, Key::Up);
    settle(&mut clamped);
    assert_eq!(clamped.presented_focus_key(), Some("row-0"));

    scroll_bottom(&mut clamped, "vp");
    clamped.update(|_, tx| tx.focus("row-63", true));
    settle(&mut clamped);
    scroll_to_y(&mut clamped, "vp", 0.0);
    assert!(!virtual_range(&clamped).contains(&63));
    press(&mut clamped, Key::Down);
    settle(&mut clamped);
    assert_eq!(clamped.presented_focus_key(), Some("row-63"));
}

#[test]
fn offscreen_deletion_disabling_scroll_back_and_callbacks() {
    struct S {
        field: TextEdit,
        ids: Vec<usize>,
        disabled: HashSet<usize>,
        list_disabled: bool,
        focus_log: Vec<(usize, bool)>,
        within_log: Vec<(usize, bool)>,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut list = col()
            .key("rows")
            .growth(GrowthSpec::default())
            .virtual_rows(
                s.ids.len(),
                40.0,
                |s: &S, i| Cow::Owned(format!("r{}", s.ids[i])),
                |s: &S, i| {
                    let id = s.ids[i];
                    let dis = s.disabled.contains(&id);
                    col()
                        .size(300.0, 40.0)
                        .on_focus_within_change(move |s: &mut S, on, _| s.within_log.push((id, on)))
                        .child(
                            el().key(format!("b{id}"))
                                .size(300.0, 40.0)
                                .focusable(true)
                                .disabled(dis)
                                .on_focus_change(move |s: &mut S, on, _| {
                                    s.focus_log.push((id, on))
                                }),
                        )
                },
            );
        if s.list_disabled {
            list = list.disabled(true);
        }
        col()
            .size(300.0, 230.0)
            .child(
                text_input(&s.field, text_style())
                    .key("search")
                    .size(300.0, 30.0)
                    .on_edit(|s: &mut S| &mut s.field),
            )
            .child(
                col()
                    .key("pane")
                    .size(300.0, 200.0)
                    .scroll(ScrollSpec {
                        stick_bottom: false,
                    })
                    .child(list),
            )
    }

    let make = || {
        let mut rt = Runtime::new(
            S {
                field: TextEdit::default(),
                ids: (0..64).collect(),
                disabled: HashSet::new(),
                list_disabled: false,
                focus_log: Vec::new(),
                within_log: Vec::new(),
            },
            view,
            (300.0, 230.0),
            Env::new(true, 1.0),
        );
        rt.set_system_reduced_motion(true);
        rt.set_full_keyboard_access(true);
        settle(&mut rt);
        rt
    };

    // 1. Mounted deletion still rescues to next neighbor.
    let mut rt = make();
    click(&mut rt, "b2");
    rt.update(|s, _| s.ids.retain(|&id| id != 2));
    settle(&mut rt);
    assert_eq!(rt.presented_focus_key(), Some("b3"));

    // 2. Offscreen deletion drops focus to None (does not jump to search) and fires blur callbacks.
    let mut rt = make();
    click(&mut rt, "b2");
    scroll_bottom(&mut rt, "pane");
    assert!(rt.find("b2").is_none());
    rt.update(|s, _| {
        s.focus_log.clear();
        s.within_log.clear();
        s.ids.retain(|&id| id != 2);
    });
    settle(&mut rt);
    assert_eq!(focused_path(&rt), None);
    assert!(!rt.state.field.focused);
    assert_eq!(rt.state.focus_log, vec![(2, false)]);
    assert_eq!(rt.state.within_log, vec![(2, false)]);
    assert!(rt.core().commit.prev_virtual_focus.is_none());

    // 3. Offscreen disabling drops focus to None and fires blur callback.
    let mut rt = make();
    click(&mut rt, "b2");
    scroll_bottom(&mut rt, "pane");
    rt.update(|s, _| {
        s.focus_log.clear();
        s.disabled.insert(2);
    });
    settle(&mut rt);
    assert_eq!(focused_path(&rt), None);
    assert!(!rt.state.field.focused);
    assert_eq!(rt.state.focus_log, vec![(2, false)]);

    // 4. Disabling the host list while offscreen drops focus to None.
    let mut rt = make();
    click(&mut rt, "b2");
    scroll_bottom(&mut rt, "pane");
    rt.update(|s, _| {
        s.focus_log.clear();
        s.list_disabled = true;
    });
    settle(&mut rt);
    assert_eq!(focused_path(&rt), None);
    assert_eq!(rt.state.focus_log, vec![(2, false)]);

    // 5. Offscreen item scrolling back onscreen disabled rescues to next sibling.
    let mut rt = make();
    click(&mut rt, "b2");
    scroll_bottom(&mut rt, "pane");
    assert!(rt.find("b2").is_none());
    rt.update(|s, _| {
        s.disabled.insert(2);
    });
    for _ in 0..8 {
        rt.wheel(150.0, 120.0, 500.0);
    }
    settle(&mut rt);
    assert!(
        rt.find("b2").is_some(),
        "b2 must be mounted again after scrolling back"
    );
    assert_eq!(rt.presented_focus_key(), Some("b3"));
    assert!(!rt.state.field.focused);
    assert!(rt.core().commit.virtual_focus.is_none());
    assert!(rt.core().commit.prev_virtual_focus.is_none());

    // 6. Local focus move away from an offscreen item fires blur callbacks without leaking.
    let mut rt = make();
    click(&mut rt, "b2");
    scroll_bottom(&mut rt, "pane");
    rt.state.focus_log.clear();
    rt.state.within_log.clear();
    click(&mut rt, "search");
    assert!(rt.state.field.focused);
    assert_eq!(rt.state.focus_log, vec![(2, false)]);
    assert_eq!(rt.state.within_log, vec![(2, false)]);
    assert!(rt.core().commit.prev_virtual_focus.is_none());
}

#[test]
fn offscreen_focus_inside_and_behind_modal() {
    #[derive(Default)]
    struct Inside {
        pressed: Vec<usize>,
    }

    fn inside_view(_: &Inside, _: &mut Cx<Inside>) -> El {
        col().size(300.0, 240.0).child(
            col()
                .key("dlg")
                .size(280.0, 220.0)
                .modal(true, |_: &mut Inside| {})
                .child(
                    el().key("m-top")
                        .size(80.0, 24.0)
                        .focusable(true)
                        .tab_always(true),
                )
                .child(
                    col()
                        .key("pane")
                        .size(280.0, 120.0)
                        .scroll(ScrollSpec {
                            stick_bottom: false,
                        })
                        .child(
                            col()
                                .key("rows")
                                .growth(GrowthSpec::default())
                                .virtual_rows(
                                    64,
                                    40.0,
                                    |_: &Inside, i| Cow::Owned(format!("r{i}")),
                                    |_: &Inside, i| {
                                        el().size(280.0, 40.0)
                                            .focusable(true)
                                            .on_press(move |s: &mut Inside| s.pressed.push(i))
                                    },
                                ),
                        ),
                ),
        )
    }

    let mut rt = Runtime::new(
        Inside::default(),
        inside_view,
        (300.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.set_system_reduced_motion(true);
    rt.set_full_keyboard_access(true);
    settle(&mut rt);
    click(&mut rt, "r2");
    assert_eq!(rt.state.pressed, vec![2]);
    rt.state.pressed.clear();
    scroll_bottom(&mut rt, "pane");
    assert!(rt.find("r2").is_none());
    assert!(
        focused_path(&rt).is_some_and(|p| p.ends_with("/r2")),
        "scrolling inside modal must not trigger FocusOutside back to m-top"
    );
    press(&mut rt, Key::Text(" ".into()));
    assert_eq!(rt.state.pressed, vec![2]);

    #[derive(Default)]
    struct Over {
        open: bool,
        pressed: usize,
        blurred: bool,
    }

    fn over_view(s: &Over, _: &mut Cx<Over>) -> El {
        let mut root = col().size(300.0, 240.0).child(
            col()
                .key("pane")
                .size(300.0, 120.0)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(
                    col()
                        .key("rows")
                        .growth(GrowthSpec::default())
                        .virtual_rows(
                            64,
                            40.0,
                            |_: &Over, i| Cow::Owned(format!("r{i}")),
                            |_: &Over, _| {
                                el().size(300.0, 40.0)
                                    .focusable(true)
                                    .on_press(|s: &mut Over| s.pressed += 1)
                                    .on_focus_change(|s: &mut Over, on, _| {
                                        if !on {
                                            s.blurred = true;
                                        }
                                    })
                            },
                        ),
                ),
        );
        if s.open {
            root = root.child(
                col()
                    .key("dlg")
                    .absolute(0.0, 0.0)
                    .size(200.0, 120.0)
                    .modal(true, |s: &mut Over| s.open = false)
                    .child(
                        el().key("m-btn")
                            .size(80.0, 24.0)
                            .focusable(true)
                            .tab_always(true),
                    ),
            );
        }
        root
    }

    let mut rt = Runtime::new(
        Over::default(),
        over_view,
        (300.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.set_system_reduced_motion(true);
    rt.set_full_keyboard_access(true);
    settle(&mut rt);
    click(&mut rt, "r2");
    assert_eq!(rt.state.pressed, 1);
    rt.state.pressed = 0;
    scroll_bottom(&mut rt, "pane");
    assert!(rt.find("r2").is_none());
    rt.update(|s, _| {
        s.blurred = false;
        s.open = true;
    });
    settle(&mut rt);
    assert_eq!(rt.presented_focus_key(), Some("m-btn"));
    assert!(
        rt.state.blurred,
        "opening modal over offscreen focus must deliver blur"
    );
    assert!(rt.core().commit.virtual_focus.is_none());
    assert!(rt.core().commit.prev_virtual_focus.is_none());
    press(&mut rt, Key::Text(" ".into()));
    assert_eq!(rt.state.pressed, 0);
}

#[path = "virtual_focus_extra_tests.rs"]
mod virtual_focus_extra_tests;
