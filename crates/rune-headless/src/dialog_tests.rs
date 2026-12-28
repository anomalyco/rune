use rune::{Cx, El, Env, Key, KeyEvent, KeyHandler, Mods, Runtime, Tx, col, row, text};

use super::*;
use crate::Button;

fn key(k: Key) -> KeyEvent {
    KeyEvent { key: k, mods: Mods::default() }
}

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);
}

fn press_key<S: 'static>(rt: &mut Runtime<S>, k: Key) {
    rt.key(key(k));
    rt.frame(1.0 / 60.0);
}

fn click<S: 'static>(rt: &mut Runtime<S>, x: f32, y: f32) {
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
}

fn find_a11y<'a>(v: &'a rune::rune_json::Value, key: &str) -> Option<&'a rune::rune_json::Value> {
    if v["key"] == key {
        return Some(v);
    }
    v["children"].as_array()?.iter().find_map(|c| find_a11y(c, key))
}

fn has_state(node: &rune::rune_json::Value, state: &str) -> bool {
    node["states"].as_array().is_some_and(|arr| arr.iter().any(|s| s == state))
}

fn focused_key<S: 'static>(rt: &Runtime<S>) -> Option<String> {
    rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key)
}

fn find_el<S: 'static>(rt: &Runtime<S>, key: &str) -> rune::ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element keyed {key:?}"))
}

#[test]
fn closed_dialog_mounts_nothing_and_skips_lazy_content() {
    use std::cell::Cell;
    use std::rc::Rc;

    let mut layer = Vec::new();
    let called = Rc::new(Cell::new(0usize));
    let bump = |flag: &Rc<Cell<usize>>, key: &'static str| {
        let flag = Rc::clone(flag);
        move || {
            flag.set(flag.get() + 1);
            col().child(col().key(key))
        }
    };

    Dialog::new("confirm")
        .open(false)
        .content_with(bump(&called, "never-1"))
        .build(&mut layer);
    Dialog::new("confirm")
        .content_with(bump(&called, "never-2"))
        .open(false)
        .build(&mut layer);
    Dialog::new("confirm")
        .open(true)
        .content_with(bump(&called, "never-3"))
        .open(false)
        .build(&mut layer);
    assert!(layer.is_empty());
    assert_eq!(called.get(), 0);

    // Calling `content_with` before `open(true)` evaluates lazily during `build()`.
    Dialog::new("confirm")
        .content_with(bump(&called, "body"))
        .open(true)
        .build(&mut layer);
    assert_eq!(layer.len(), 2);
    assert_eq!(called.get(), 1);

    layer.clear();
    AlertDialog::new("alert-confirm")
        .content_with(bump(&called, "alert-body"))
        .open(true)
        .build(&mut layer);
    assert_eq!(layer.len(), 2);
    assert_eq!(called.get(), 2);

    // Subsequent `content` replaces a pending lazy closure without invoking it.
    layer.clear();
    Dialog::new("override")
        .content_with(bump(&called, "skipped"))
        .content(col().child(col().key("eager-body")))
        .open(true)
        .build(&mut layer);
    assert_eq!(layer.len(), 2);
    assert_eq!(called.get(), 2);

    fn view(_: &(), _: &mut Cx<()>) -> El {
        let mut layer = Vec::new();
        Dialog::new("lazy")
            .content_with(|| col().size(120.0, 60.0).child(col().size(80.0, 24.0).key("lazy-body")))
            .open(true)
            .build(&mut layer);
        crate::root(col().size(300.0, 200.0), layer)
    }
    let mut rt = Runtime::new((), view, (300.0, 200.0), Env::new(true, 1.0));
    settle(&mut rt);
    assert_eq!(find_el(&rt, "lazy-body").key.as_deref(), Some("lazy-body"));
}

#[test]
fn modal_dialog_scrim_escape_outside_click_and_focus_trap() {
    #[derive(Default)]
    struct App {
        open: bool,
        click_outside: bool,
        close_disabled: bool,
        closes: usize,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut layer = Vec::new();
        let trigger = Button::new(text("Open").size(80.0, 28.0))
            .label("Open")
            .on_press(|s: &mut App| s.open = true)
            .build()
            .key("open-btn");
        let panel = col()
            .size(200.0, 120.0)
            .child(Button::new(text("First").size(80.0, 28.0)).label("First").build().key("first"))
            .child(Button::new(text("Second").size(80.0, 28.0)).label("Second").build().key("second"));
        // Deliberately call `on_close` before `click_outside` and `close_disabled` to verify call-order independence.
        Dialog::new("confirm")
            .open(s.open)
            .label("Delete file?")
            .description("This cannot be undone.")
            .focus_return("open-btn")
            .on_close(|s: &mut App| {
                s.closes += 1;
                s.open = false;
            })
            .click_outside(s.click_outside)
            .close_disabled(s.close_disabled)
            .content(panel)
            .build(&mut layer);
        crate::root(col().child(trigger), layer)
    }

    let mut rt = Runtime::new(
        App { open: false, click_outside: true, close_disabled: false, closes: 0 },
        view,
        (600.0, 400.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    // Focus trigger, then open modal dialog.
    press_key(&mut rt, Key::Tab);
    assert_eq!(focused_key(&rt).as_deref(), Some("open-btn"));
    rt.update(|s, _| s.open = true);
    settle(&mut rt);

    let tree = rt.accessibility_json();
    let dlg = find_a11y(&tree, "confirm-dialog").expect("dialog node");
    assert_eq!(dlg["role"], "dialog");
    assert_eq!(dlg["name"], "Delete file?");
    assert_eq!(dlg["description"], "This cannot be undone.");
    assert!(has_state(dlg, "modal"));
    assert!(find_a11y(&tree, "open-btn").is_none(), "background pruned while modal is open");
    assert!(find_a11y(&tree, "confirm-scrim").is_none(), "scrim is hidden from a11y");
    assert!(rt.elements().iter().any(|e| e.key.as_deref() == Some("confirm-scrim")));
    assert!(rt.elements().iter().any(|e| e.key.as_deref() == Some("confirm-layer")));

    // Tab cycles inside the modal focus trap.
    assert_eq!(focused_key(&rt).as_deref(), Some("first"));
    press_key(&mut rt, Key::Tab);
    assert_eq!(focused_key(&rt).as_deref(), Some("second"));
    press_key(&mut rt, Key::Tab);
    assert_eq!(focused_key(&rt).as_deref(), Some("first"));

    // Escape closes and focus_return restores focus to trigger.
    press_key(&mut rt, Key::Escape);
    settle(&mut rt);
    assert!(!rt.state.open && rt.state.closes == 1);
    assert_eq!(focused_key(&rt).as_deref(), Some("open-btn"));

    // Outside click closes when click_outside is true.
    rt.update(|s, _| s.open = true);
    settle(&mut rt);
    click(&mut rt, 10.0, 10.0);
    settle(&mut rt);
    assert!(!rt.state.open && rt.state.closes == 2);

    // click_outside(false) blocks outside click while Escape still dismisses.
    rt.update(|s, _| {
        s.click_outside = false;
        s.open = true;
    });
    settle(&mut rt);
    click(&mut rt, 10.0, 10.0);
    settle(&mut rt);
    assert!(rt.state.open && rt.state.closes == 2);
    press_key(&mut rt, Key::Escape);
    settle(&mut rt);
    assert!(!rt.state.open && rt.state.closes == 3);

    // close_disabled(true) keeps modal trap while ignoring Escape and outside click.
    rt.update(|s, _| {
        s.click_outside = true;
        s.close_disabled = true;
        s.open = true;
    });
    settle(&mut rt);
    assert!(has_state(find_a11y(&rt.accessibility_json(), "confirm-dialog").expect("dialog"), "modal"));
    click(&mut rt, 10.0, 10.0);
    press_key(&mut rt, Key::Escape);
    settle(&mut rt);
    assert!(rt.state.open && rt.state.closes == 3);
}

#[test]
fn dialog_without_on_close_traps_focus_and_ignores_escape() {
    struct App {
        open: bool,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut layer = Vec::new();
        Dialog::new("locked")
            .open(s.open)
            .label("Working")
            .content(
                col()
                    .size(200.0, 100.0)
                    .child(
                        Button::new(text("Cancel").size(80.0, 28.0))
                            .label("Cancel")
                            .on_press(|s: &mut App| s.open = false)
                            .build()
                            .key("cancel"),
                    ),
            )
            .build(&mut layer);
        crate::root(col(), layer)
    }

    let mut rt = Runtime::new(App { open: true }, view, (500.0, 400.0), Env::new(true, 1.0));
    settle(&mut rt);
    let tree = rt.accessibility_json();
    assert!(has_state(find_a11y(&tree, "locked-dialog").expect("dialog"), "modal"));
    press_key(&mut rt, Key::Escape);
    click(&mut rt, 5.0, 5.0);
    settle(&mut rt);
    assert!(rt.state.open, "modal_trap ignores Escape and outside click");
}

#[test]
fn alert_dialog_uses_alertdialog_role_and_disables_outside_click_by_default() {
    struct App {
        open: bool,
        allow_outside: bool,
        closes: usize,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut layer = Vec::new();
        let mut alert = AlertDialog::new("danger")
            .open(s.open)
            .labelled_by("alert-heading")
            .described_by("alert-body")
            .on_close_tx(|s: &mut App, tx: &mut Tx| {
                s.closes += 1;
                s.open = false;
                tx.focus("after", true);
            })
            .content(
                col()
                    .size(240.0, 120.0)
                    .child(text("Erase workspace?").key("alert-heading"))
                    .child(text("All unsaved changes will be lost.").key("alert-body"))
                    .child(Button::new(text("Keep").size(80.0, 28.0)).label("Keep").build().key("keep")),
            );
        if s.allow_outside {
            alert = alert.click_outside(true);
        }
        alert.build(&mut layer);
        let after = Button::new(text("After").size(80.0, 28.0)).label("After").build().key("after");
        crate::root(col().child(after), layer)
    }

    let mut rt = Runtime::new(
        App { open: true, allow_outside: false, closes: 0 },
        view,
        (600.0, 400.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    let tree = rt.accessibility_json();
    let dlg = find_a11y(&tree, "danger-dialog").expect("alertdialog node");
    assert_eq!(dlg["role"], "alert-dialog");
    assert_eq!(dlg["name"], "Erase workspace?", "resolved via aria-labelledby");
    assert_eq!(dlg["description"], "All unsaved changes will be lost.", "resolved via aria-describedby");
    assert!(has_state(dlg, "modal"));

    // Outside click blocked by default on AlertDialog.
    click(&mut rt, 10.0, 10.0);
    settle(&mut rt);
    assert!(rt.state.open && rt.state.closes == 0);

    // Escape closes and on_close_tx focuses "after".
    press_key(&mut rt, Key::Escape);
    settle(&mut rt);
    assert!(!rt.state.open && rt.state.closes == 1);
    assert_eq!(focused_key(&rt).as_deref(), Some("after"));

    // Explicit click_outside(true) enables outside click on AlertDialog.
    rt.update(|s, _| {
        s.allow_outside = true;
        s.open = true;
    });
    settle(&mut rt);
    click(&mut rt, 10.0, 10.0);
    settle(&mut rt);
    assert!(!rt.state.open && rt.state.closes == 2);
}

#[test]
fn non_modal_dialog_leaves_background_accessible_and_dismisses_on_escape() {
    struct App {
        open: bool,
        close_disabled: bool,
        bg_presses: usize,
        closes: usize,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut layer = Vec::new();
        let bg = Button::new(text("Bg").size(80.0, 28.0))
            .label("Bg")
            .on_press(|s: &mut App| s.bg_presses += 1)
            .build()
            .key("bg-btn");
        Dialog::new("inspector")
            .open(s.open)
            .on_close(|s: &mut App| {
                s.closes += 1;
                s.open = false;
            })
            .modal(false)
            .close_disabled(s.close_disabled)
            .role("   ") // blank ignored -> keeps "dialog"
            .label("Inspector")
            .content(col().size(200.0, 100.0).child(text("Details")))
            .build(&mut layer);
        crate::root(col().child(bg), layer)
    }

    let mut rt = Runtime::new(
        App { open: true, close_disabled: false, bg_presses: 0, closes: 0 },
        view,
        (600.0, 400.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    let tree = rt.accessibility_json();
    let dlg = find_a11y(&tree, "inspector-dialog").expect("dialog node");
    assert_eq!(dlg["role"], "dialog");
    assert!(!has_state(dlg, "modal"));
    assert!(find_a11y(&tree, "bg-btn").is_some(), "background remains accessible");
    assert!(!rt.elements().iter().any(|e| e.key.as_deref() == Some("inspector-scrim")));

    // Clicking background button runs it without closing non-modal dialog.
    let r = find_el(&rt, "bg-btn").target;
    click(&mut rt, r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
    settle(&mut rt);
    assert_eq!(rt.state.bg_presses, 1);
    assert!(rt.state.open);

    // close_disabled blocks Escape.
    rt.update(|s, _| s.close_disabled = true);
    settle(&mut rt);
    press_key(&mut rt, Key::Escape);
    settle(&mut rt);
    assert!(rt.state.open && rt.state.closes == 0);

    // Re-enabling allows Escape dismissal.
    rt.update(|s, _| s.close_disabled = false);
    settle(&mut rt);
    press_key(&mut rt, Key::Escape);
    settle(&mut rt);
    assert!(!rt.state.open && rt.state.closes == 1);
}

#[test]
fn dialog_focus_shield_preserves_focus_on_empty_press() {
    #[derive(Default)]
    struct App {
        clicks: usize,
    }
    fn view(_: &App, _: &mut Cx<App>) -> El {
        let mut layer = Vec::new();
        let panel = col()
            .size(260.0, 160.0)
            .child(Dialog::focus_shield())
            .child(
                row()
                    .child(
                        Button::new(text("First").size(80.0, 28.0))
                            .label("First")
                            .build()
                            .key("btn-a"),
                    )
                    .child(
                        Button::new(text("Second").size(80.0, 28.0))
                            .label("Second")
                            .on_press(|s: &mut App| s.clicks += 1)
                            .build()
                            .key("btn-b"),
                    ),
            );
        Dialog::new("shielded")
            .open(true)
            .label("Shielded")
            .content(panel)
            .build(&mut layer);
        crate::root(col(), layer)
    }

    let mut rt = Runtime::new(App::default(), view, (600.0, 400.0), Env::new(true, 1.0));
    settle(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("btn-a"));
    press_key(&mut rt, Key::Tab);
    assert_eq!(focused_key(&rt).as_deref(), Some("btn-b"));

    // Clicking empty area in the bottom half of the dialog panel keeps focus on btn-b.
    let p = find_el(&rt, "shielded-dialog").target;
    click(&mut rt, p[0] + p[2] * 0.5, p[1] + p[3] - 20.0);
    settle(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("btn-b"));
    assert_eq!(rt.state.clicks, 0);
}

#[test]
fn dialog_key_helpers_match_canonical_format() {
    assert_eq!(dialog_key("settings"), "settings-dialog");
    assert_eq!(dialog_layer_key("settings"), "settings-layer");
}
#[test]
fn content_key_overrides_panel_while_preserving_scrim_and_layer_keys() {
    struct App {
        custom: Option<&'static str>,
        alert: bool,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut layer = Vec::new();
        let body = col().size(200.0, 100.0).child(text("Body"));
        if s.alert {
            let mut dlg = AlertDialog::new("confirm")
                .open(true)
                .label("Confirm")
                .content(body);
            if let Some(ck) = s.custom {
                dlg = dlg.content_key(ck);
            }
            dlg.build(&mut layer);
        } else {
            let mut dlg = Dialog::new("confirm")
                .open(true)
                .label("Confirm")
                .content(body);
            if let Some(ck) = s.custom {
                dlg = dlg.content_key(ck);
            }
            dlg.build(&mut layer);
        }
        crate::root(col(), layer)
    }

    let mut rt = Runtime::new(
        App { custom: Some("custom-panel"), alert: false },
        view,
        (500.0, 400.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);
    assert!(rt.elements().iter().any(|e| e.key.as_deref() == Some("custom-panel")));
    assert!(!rt.elements().iter().any(|e| e.key.as_deref() == Some("confirm-dialog")));
    assert!(rt.elements().iter().any(|e| e.key.as_deref() == Some("confirm-scrim")));
    assert!(rt.elements().iter().any(|e| e.key.as_deref() == Some("confirm-layer")));

    // Blank content_key restores the canonical "{key}-dialog" panel key.
    rt.update(|s, _| s.custom = Some("   "));
    settle(&mut rt);
    assert!(rt.elements().iter().any(|e| e.key.as_deref() == Some("confirm-dialog")));

    // AlertDialog forwards content_key identically.
    rt.update(|s, _| {
        s.alert = true;
        s.custom = Some("alert-panel");
    });
    settle(&mut rt);
    let tree = rt.accessibility_json();
    let dlg = find_a11y(&tree, "alert-panel").expect("alertdialog panel under custom key");
    assert_eq!(dlg["role"], "alert-dialog");
    assert!(rt.elements().iter().any(|e| e.key.as_deref() == Some("confirm-scrim")));
    assert!(rt.elements().iter().any(|e| e.key.as_deref() == Some("confirm-layer")));
}

#[test]
fn modal_scope_confines_isolation_to_host_container_and_forwards_on_alert() {
    #[derive(Default)]
    struct App {
        open: bool,
        alert: bool,
        scope: Option<&'static str>,
        in_pane_clicks: usize,
        out_pane_clicks: usize,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut layer = Vec::new();
        let panel = col()
            .size(180.0, 100.0)
            .child(Button::new(text("OK").size(60.0, 28.0)).label("OK").build().key("ok"));
        if s.alert {
            let mut dlg = AlertDialog::new("scoped").open(s.open).label("Scoped").content(panel);
            if let Some(scope) = s.scope {
                dlg = dlg.modal_scope(scope);
            }
            dlg.build(&mut layer);
        } else {
            let mut dlg = Dialog::new("scoped").open(s.open).label("Scoped").content(panel);
            if let Some(scope) = s.scope {
                dlg = dlg.modal_scope(scope);
            }
            dlg.build(&mut layer);
        }
        let pane_a = col()
            .key("pane-a")
            .size(260.0, 360.0)
            .child(
                Button::new(text("Inside").size(90.0, 30.0))
                    .label("Inside")
                    .on_press(|s: &mut App| s.in_pane_clicks += 1)
                    .build()
                    .key("in-pane"),
            );
        let pane_b = col()
            .key("pane-b")
            .size(260.0, 360.0)
            .child(
                Button::new(text("Outside").size(90.0, 30.0))
                    .label("Outside")
                    .on_press(|s: &mut App| s.out_pane_clicks += 1)
                    .build()
                    .key("out-pane"),
            );
        crate::root(row().size(600.0, 400.0).child(pane_a).child(pane_b), layer)
    }

    let mut rt = Runtime::new(
        App { open: true, scope: Some("pane-a"), ..App::default() },
        view,
        (600.0, 400.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    // Button outside the scoped host stays interactive while button inside pane-a is inert.
    let out_r = find_el(&rt, "out-pane").target;
    click(&mut rt, out_r[0] + out_r[2] * 0.5, out_r[1] + out_r[3] * 0.5);
    settle(&mut rt);
    assert_eq!(rt.state.out_pane_clicks, 1, "control outside modal_scope remains clickable");

    let in_r = find_el(&rt, "in-pane").target;
    click(&mut rt, in_r[0] + in_r[2] * 0.5, in_r[1] + in_r[3] * 0.5);
    settle(&mut rt);
    assert_eq!(rt.state.in_pane_clicks, 0, "control inside modal_scope is inert");

    // AlertDialog also forwards modal_scope.
    rt.update(|s, _| s.alert = true);
    settle(&mut rt);
    let out_r = find_el(&rt, "out-pane").target;
    click(&mut rt, out_r[0] + out_r[2] * 0.5, out_r[1] + out_r[3] * 0.5);
    settle(&mut rt);
    assert_eq!(rt.state.out_pane_clicks, 2, "AlertDialog modal_scope leaves pane-b clickable");

    // Blank scope restores whole-window isolation (out-pane becomes inert).
    rt.update(|s, _| s.scope = Some("   "));
    settle(&mut rt);
    let out_r = find_el(&rt, "out-pane").target;
    click(&mut rt, out_r[0] + out_r[2] * 0.5, out_r[1] + out_r[3] * 0.5);
    settle(&mut rt);
    assert_eq!(rt.state.out_pane_clicks, 2, "blank modal_scope falls back to whole-window modal");
}

#[test]
fn on_key_and_on_key_handler_compose_with_content_and_escape_dismissal() {
    #[derive(Default)]
    struct App {
        open: bool,
        content_takes_enter: bool,
        dialog_takes_escape: bool,
        use_erased: bool,
        alert: bool,
        log: Vec<&'static str>,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut layer = Vec::new();
        let panel = col()
            .size(220.0, 120.0)
            .on_key(|s: &mut App, ev: &KeyEvent, _| {
                if ev.key == Key::Enter {
                    s.log.push("content-enter");
                    return s.content_takes_enter;
                }
                false
            })
            .child(
                Button::new(text("Focus").size(80.0, 28.0))
                    .label("Focus")
                    .press_on_return(false)
                    .build()
                    .key("btn"),
            );
        let key_cb = |s: &mut App, ev: &KeyEvent, _: &mut Tx| match ev.key {
            Key::Enter => {
                s.log.push("dialog-enter");
                true
            }
            Key::Escape => {
                s.log.push("dialog-escape");
                s.dialog_takes_escape
            }
            _ => false,
        };
        if s.alert {
            let dlg = AlertDialog::new("k")
                .open(s.open)
                .label("Keys")
                .content(panel)
                .on_close(|s: &mut App| {
                    s.log.push("closed");
                    s.open = false;
                });
            let dlg = if s.use_erased {
                dlg.on_key_handler(KeyHandler::new(key_cb))
            } else {
                dlg.on_key(key_cb)
            };
            dlg.build(&mut layer);
        } else {
            let dlg = Dialog::new("k")
                .open(s.open)
                .label("Keys")
                .content(panel)
                .on_close(|s: &mut App| {
                    s.log.push("closed");
                    s.open = false;
                });
            let dlg = if s.use_erased {
                dlg.on_key_handler(KeyHandler::new(key_cb))
            } else {
                dlg.on_key(key_cb)
            };
            dlg.build(&mut layer);
        }
        crate::root(col(), layer)
    }

    let mut rt = Runtime::new(
        App {
            open: true,
            content_takes_enter: true,
            dialog_takes_escape: true,
            ..App::default()
        },
        view,
        (500.0, 400.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    // Content's own on_key runs first and short-circuits when returning true.
    press_key(&mut rt, Key::Enter);
    assert_eq!(rt.state.log, vec!["content-enter"]);

    // When content declines, Dialog::on_key receives the key.
    rt.update(|s, _| s.content_takes_enter = false);
    settle(&mut rt);
    press_key(&mut rt, Key::Enter);
    assert_eq!(rt.state.log, vec!["content-enter", "content-enter", "dialog-enter"]);

    // Consuming Escape in Dialog::on_key suppresses dismissal.
    press_key(&mut rt, Key::Escape);
    settle(&mut rt);
    assert!(rt.state.open, "consumed Escape must not dismiss");
    assert_eq!(rt.state.log.last(), Some(&"dialog-escape"));

    // Declining Escape lets modal dismissal run.
    rt.update(|s, _| s.dialog_takes_escape = false);
    settle(&mut rt);
    press_key(&mut rt, Key::Escape);
    settle(&mut rt);
    assert!(!rt.state.open, "declined Escape must dismiss dialog");
    assert_eq!(rt.state.log.last(), Some(&"closed"));

    // AlertDialog with pre-erased on_key_handler behaves identically.
    rt.update(|s, _| {
        s.open = true;
        s.alert = true;
        s.use_erased = true;
        s.dialog_takes_escape = false;
        s.log.clear();
    });
    settle(&mut rt);
    press_key(&mut rt, Key::Enter);
    assert_eq!(rt.state.log, vec!["content-enter", "dialog-enter"]);
    press_key(&mut rt, Key::Escape);
    settle(&mut rt);
    assert!(!rt.state.open);
    assert_eq!(rt.state.log, vec!["content-enter", "dialog-enter", "dialog-escape", "closed"]);
}

#[test]
fn non_modal_dialog_chains_caller_on_escape_on_content() {
    struct App {
        open: bool,
        log: Vec<&'static str>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut layer = Vec::new();
        Dialog::new("chain-esc")
            .open(s.open)
            .modal(false)
            .label("Inspector")
            .on_close(|a: &mut App| {
                a.log.push("builder-close");
                a.open = false;
            })
            .content(
                col()
                    .size(200.0, 100.0)
                    .on_escape(|a: &mut App, _| a.log.push("caller-escape"))
                    .child(text("Body")),
            )
            .build(&mut layer);
        crate::root(col().w_full().h_full(), layer)
    }

    let mut rt =
        Runtime::new(App { open: true, log: Vec::new() }, view, (400.0, 300.0), Env::new(true, 1.0));
    settle(&mut rt);
    press_key(&mut rt, Key::Escape);
    settle(&mut rt);
    assert!(!rt.state.open);
    assert_eq!(rt.state.log, ["caller-escape", "builder-close"]);
}

#[test]
fn dialog_and_alert_dialog_omit_blank_description() {
    fn view_dlg(_: &(), _: &mut Cx<()>) -> El {
        let mut layer = Vec::new();
        Dialog::new("d-blank")
            .open(true)
            .label("Info")
            .description("   ")
            .described_by("d-hint")
            .content(col().size(200.0, 80.0).child(text("Fallback").key("d-hint")))
            .build(&mut layer);
        crate::root(col(), layer)
    }
    fn view_alert(_: &(), _: &mut Cx<()>) -> El {
        let mut layer = Vec::new();
        AlertDialog::new("a-blank")
            .open(true)
            .label("Warn")
            .description("")
            .content(col().size(200.0, 80.0))
            .build(&mut layer);
        crate::root(col(), layer)
    }

    let mut rt_d = Runtime::new((), view_dlg, (300.0, 200.0), Env::new(true, 1.0));
    settle(&mut rt_d);
    let d_node = find_a11y(&rt_d.accessibility_json(), "d-blank-dialog").unwrap().clone();
    assert_eq!(d_node["description"], "Fallback");

    let mut rt_a = Runtime::new((), view_alert, (300.0, 200.0), Env::new(true, 1.0));
    settle(&mut rt_a);
    let a_node = find_a11y(&rt_a.accessibility_json(), "a-blank-dialog").unwrap().clone();
    assert!(a_node["description"].is_null());
}

#[test]
fn dialog_and_alert_on_key_fire_under_web_focus_on_open_and_button_disable() {
    #[derive(Default)]
    struct App {
        open: bool,
        alert: bool,
        disabled: bool,
        take_escape: bool,
        log: Vec<&'static str>,
    }

    fn view(s: &App, cx: &mut Cx<App>) -> El {
        cx.web_focus();
        let mut layer = Vec::new();
        let panel = col()
            .size(220.0, 120.0)
            .child(
                Button::new(text("Action").size(80.0, 28.0))
                    .label("Action")
                    .disabled(s.disabled)
                    .build()
                    .key("action"),
            )
            .child(Button::new(text("Keep").size(80.0, 28.0)).label("Keep").build().key("keep"));
        let on_key = |s: &mut App, ev: &KeyEvent, _: &mut Tx| match ev.key {
            Key::Enter => {
                s.log.push("enter");
                true
            }
            Key::Escape => {
                s.log.push("escape");
                s.take_escape
            }
            _ => false,
        };
        let on_close = |s: &mut App| {
            s.log.push("closed");
            s.open = false;
        };
        if s.alert {
            AlertDialog::new("wf")
                .open(s.open)
                .label("Web focus")
                .content(panel)
                .on_close(on_close)
                .on_key(on_key)
                .build(&mut layer);
        } else {
            Dialog::new("wf")
                .open(s.open)
                .label("Web focus")
                .content(panel)
                .on_close(on_close)
                .on_key(on_key)
                .build(&mut layer);
        }
        crate::root(col().w_full().h_full(), layer)
    }

    for alert in [false, true] {
        let mut rt = Runtime::new(
            App { open: true, alert, take_escape: true, ..App::default() },
            view,
            (500.0, 400.0),
            Env::new(true, 1.0),
        );
        settle(&mut rt);
        assert_eq!(focused_key(&rt).as_deref(), Some("wf-dialog"), "alert={alert}");

        press_key(&mut rt, Key::Enter);
        press_key(&mut rt, Key::Escape);
        settle(&mut rt);
        assert!(rt.state.open, "alert={alert}: consumed Escape must not dismiss");
        assert_eq!(rt.state.log, ["enter", "escape"], "alert={alert}");

        press_key(&mut rt, Key::Tab);
        assert_eq!(focused_key(&rt).as_deref(), Some("action"), "alert={alert}");
        rt.update(|s, _| {
            s.disabled = true;
            s.log.clear();
        });
        settle(&mut rt);
        assert_eq!(focused_key(&rt).as_deref(), Some("wf-dialog"), "alert={alert}");

        press_key(&mut rt, Key::Enter);
        press_key(&mut rt, Key::Escape);
        settle(&mut rt);
        assert!(rt.state.open, "alert={alert}: consumed Escape after disable must not dismiss");
        assert_eq!(rt.state.log, ["enter", "escape"], "alert={alert}");

        rt.update(|s, _| s.take_escape = false);
        settle(&mut rt);
        press_key(&mut rt, Key::Escape);
        settle(&mut rt);
        assert!(!rt.state.open, "alert={alert}: declined Escape must dismiss");
        assert_eq!(rt.state.log, ["enter", "escape", "escape", "closed"], "alert={alert}");
    }
}

#[test]
fn build_panel_decorates_standalone_dialog_without_layer_or_scrim() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let card = Dialog::new("preview")
            .label("Command bar")
            .description("Run an action")
            .labelled_by("hdr")
            .described_by("sub")
            .focus_return("opener")
            .content_with(|| col().size(200.0, 80.0).child(text("Body")))
            .build_panel();
        let alert = AlertDialog::new("warn")
            .content_key("custom-warn")
            .label("Heads up")
            .content(col().size(160.0, 60.0))
            .build_panel();
        col().size(400.0, 300.0)
            .child(text("Title").key("hdr"))
            .child(text("Detail").key("sub"))
            .child(card)
            .child(alert)
    }
    let mut rt = Runtime::new((), view, (400.0, 300.0), Env::new(true, 1.0));
    settle(&mut rt);
    let tree = rt.accessibility_json();
    let dlg = find_a11y(&tree, "preview-dialog").expect("standalone dialog node");
    assert_eq!(dlg["role"], "dialog");
    assert!(!has_state(dlg, "modal"));
    assert!(rt.elements().iter().all(|e| e.key.as_deref() != Some("preview-scrim")));
    assert!(rt.elements().iter().all(|e| e.key.as_deref() != Some("preview-layer")));
    let alert = find_a11y(&tree, "custom-warn").expect("standalone alertdialog node");
    assert_eq!(alert["role"], "alert-dialog");
    assert_eq!(alert["name"], "Heads up");
    assert!(!has_state(alert, "modal"));
}

#[test]
fn escape_dismiss_false_leaves_escape_to_host_while_keeping_trap_and_outside_click() {
    #[derive(Default)]
    struct App { open: bool, modal: bool, closes: usize, host_escapes: usize }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut layer = Vec::new();
        let panel = col().size(200.0, 100.0)
            .child(Button::new(text("A").size(60.0, 24.0)).label("A").build().key("a"))
            .child(Button::new(text("B").size(60.0, 24.0)).label("B").build().key("b"));
        Dialog::new("esc")
            .open(s.open)
            .modal(s.modal)
            .click_outside(true)
            .escape_dismiss(false)
            .label("Layered")
            .on_close(|s: &mut App| { s.closes += 1; s.open = false; })
            .content(panel)
            .build(&mut layer);
        crate::root(col().child(Button::new(text("Bg").size(60.0, 24.0)).label("Bg").build().key("bg")), layer)
    }
    let mut rt = Runtime::new(App { open: true, modal: true, ..Default::default() }, view, (600.0, 400.0), Env::new(true, 1.0));
    rt.on_key = Some(|s, ev, _| if ev.key == Key::Escape { s.host_escapes += 1; true } else { false });
    settle(&mut rt);

    // Modal focus trap stays active.
    assert_eq!(focused_key(&rt).as_deref(), Some("a"));
    press_key(&mut rt, Key::Tab);
    assert_eq!(focused_key(&rt).as_deref(), Some("b"));
    press_key(&mut rt, Key::Tab);
    assert_eq!(focused_key(&rt).as_deref(), Some("a"));

    // Escape reaches the host app handler instead of dismissing the modal.
    press_key(&mut rt, Key::Escape);
    assert!(rt.state.open && rt.state.closes == 0 && rt.state.host_escapes == 1);

    // Outside click still dismisses.
    click(&mut rt, 10.0, 10.0);
    settle(&mut rt);
    assert!(!rt.state.open && rt.state.closes == 1);

    // Non-modal dialog with escape_dismiss(false) also leaves Escape to the host.
    rt.update(|s, _| { s.modal = false; s.open = true; });
    settle(&mut rt);
    press_key(&mut rt, Key::Escape);
    assert!(rt.state.open && rt.state.closes == 1 && rt.state.host_escapes == 2);
}
