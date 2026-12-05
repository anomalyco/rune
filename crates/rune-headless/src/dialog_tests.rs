use rune::{Cx, El, Env, Key, KeyEvent, Mods, Runtime, Tx, col, row, text};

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

fn find_a11y<'a>(v: &'a serde_json::Value, key: &str) -> Option<&'a serde_json::Value> {
    if v["key"] == key {
        return Some(v);
    }
    v["children"].as_array()?.iter().find_map(|c| find_a11y(c, key))
}

fn has_state(node: &serde_json::Value, state: &str) -> bool {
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
    let mut layer = Vec::new();
    let mut called = false;
    Dialog::new("confirm")
        .open(false)
        .content_with(|| {
            called = true;
            col()
        })
        .build(&mut layer);
    assert!(layer.is_empty());
    assert!(!called);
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
