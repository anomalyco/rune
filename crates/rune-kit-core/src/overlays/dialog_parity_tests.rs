use rune::{Cx, El, Env, Key, KeyEvent, KeyHandler, Mods, Runtime, Tx, col, el, row};

use super::*;
use crate::{Button, root};

fn key(k: Key) -> KeyEvent {
    KeyEvent { key: k, mods: Mods::default() }
}

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);
}

fn click<S: 'static>(rt: &mut Runtime<S>, x: f32, y: f32) {
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
}

fn find_el<S: 'static>(rt: &Runtime<S>, key: &str) -> rune::ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element keyed {key:?}"))
}

fn focused_key<S: 'static>(rt: &Runtime<S>) -> Option<String> {
    rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key)
}

fn find_a11y<'a>(v: &'a rune::rune_json::Value, key: &str) -> Option<&'a rune::rune_json::Value> {
    if v["key"] == key {
        return Some(v);
    }
    v["children"].as_array()?.iter().find_map(|c| find_a11y(c, key))
}

#[test]
fn alert_constructor_sets_alertdialog_role_and_allows_click_outside_override() {
    struct App {
        open: bool,
        override_outside: bool,
        closes: usize,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let mut dlg = Dialog::alert("del", "Delete workspace?")
            .open(s.open)
            .fit()
            .on_close(|s: &mut App| {
                s.closes += 1;
                s.open = false;
            })
            .child(Button::new("Keep").build(&k).key("keep"));
        if s.override_outside {
            dlg = dlg.click_outside(true);
        }
        dlg.build(&k, &mut layer);
        root(col().w_full().h_full(), layer)
    }

    let mut rt = Runtime::new(
        App { open: true, override_outside: false, closes: 0 },
        view,
        (600.0, 400.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    let tree = rt.accessibility_json();
    let dlg = find_a11y(&tree, "del-dialog").expect("alertdialog node");
    assert_eq!(dlg["role"], "alert-dialog");

    // Outside click is blocked by default for Dialog::alert.
    click(&mut rt, 8.0, 8.0);
    settle(&mut rt);
    assert!(rt.state.open && rt.state.closes == 0);

    // Escape still dismisses.
    rt.key(key(Key::Escape));
    settle(&mut rt);
    assert!(!rt.state.open && rt.state.closes == 1);

    // Later .click_outside(true) overrides the alert default.
    rt.update(|s, _| {
        s.override_outside = true;
        s.open = true;
    });
    settle(&mut rt);
    click(&mut rt, 8.0, 8.0);
    settle(&mut rt);
    assert!(!rt.state.open && rt.state.closes == 2);
}

#[test]
fn role_setter_applies_nonblank_and_ignores_blank() {
    struct App {
        role: &'static str,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        Dialog::new("r", "Role test")
            .open(true)
            .fit()
            .role(s.role)
            .child(el().size(120.0, 40.0))
            .build(&k, &mut layer);
        root(col().w_full().h_full(), layer)
    }

    let mut rt = Runtime::new(App { role: "alertdialog" }, view, (500.0, 400.0), Env::new(true, 1.0));
    settle(&mut rt);
    assert_eq!(find_a11y(&rt.accessibility_json(), "r-dialog").expect("dialog")["role"], "alert-dialog");

    rt.update(|s, _| s.role = "   ");
    settle(&mut rt);
    assert_eq!(find_a11y(&rt.accessibility_json(), "r-dialog").expect("dialog")["role"], "dialog");
}

#[test]
fn content_key_overrides_panel_key_and_preserves_movable_drag_clamping() {
    struct App {
        at: [f32; 2],
        custom_key: &'static str,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        Dialog::new("mov", "Inspector")
            .open(true)
            .modal(false)
            .width(240.0)
            .height(160.0)
            .content_key(s.custom_key)
            .movable(s.at, |s: &mut App, at| s.at = at)
            .child(el().w_full().h(60.0))
            .build(&k, &mut layer);
        root(col().w_full().h_full(), layer)
    }

    let mut rt = Runtime::new(
        App { at: [0.0, 0.0], custom_key: "inspector-panel" },
        view,
        (600.0, 400.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);

    assert!(rt.elements().iter().any(|e| e.key.as_deref() == Some("inspector-panel")));
    assert!(!rt.elements().iter().any(|e| e.key.as_deref() == Some("mov-dialog")));
    assert!(rt.elements().iter().any(|e| e.key.as_deref() == Some("mov-layer")));

    // Drag far past right/bottom edge: clamping must still read memo::layout("inspector-panel").
    let [hx, hy, _, hh] = find_el(&rt, "header").rect;
    let (gx, gy) = (hx + 24.0, hy + hh * 0.5);
    rt.pointer_down(gx, gy);
    rt.frame(0.016);
    rt.pointer_move(gx + 2000.0, gy + 2000.0);
    rt.frame(0.032);
    rt.pointer_up(gx + 2000.0, gy + 2000.0);
    rt.frame(0.048);

    assert_eq!(rt.state.at, [164.0, 104.0], "movable drag must clamp with custom content_key");
    let (panel, _) = rt.presented("inspector-panel").expect("custom keyed panel");
    assert!(panel[0] + panel[2] <= 600.0 - 16.0 + 0.5, "clamped inside right margin: {panel:?}");
    assert!(panel[1] + panel[3] <= 400.0 - 16.0 + 0.5, "clamped inside bottom margin: {panel:?}");

    // Blank content_key restores the default "{key}-dialog" panel key.
    rt.update(|s, _| s.custom_key = "  ");
    settle(&mut rt);
    assert!(rt.elements().iter().any(|e| e.key.as_deref() == Some("mov-dialog")));
}

#[test]
fn focus_return_restores_focus_to_named_trigger_on_close() {
    struct App {
        open: bool,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let trigger = Button::new("Launch").build(&k).key("launch-btn");
        let other = Button::new("Other").build(&k).key("other-btn");
        Dialog::new("fr", "Settings")
            .open(s.open)
            .fit()
            .close_button(false)
            .focus_return("launch-btn")
            .on_close(|s: &mut App| s.open = false)
            .child(Button::new("Save").build(&k).key("save-btn"))
            .build(&k, &mut layer);
        root(row().gap(8.0).child(other).child(trigger), layer)
    }

    let mut rt = Runtime::new(App { open: false }, view, (500.0, 400.0), Env::new(true, 1.0));
    settle(&mut rt);

    // Focus "other-btn" before opening so only explicit focus_return("launch-btn") moves focus there.
    rt.key(key(Key::Tab));
    rt.frame(1.0 / 60.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("other-btn"));

    rt.update(|s, _| s.open = true);
    settle(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("save-btn"));

    rt.key(key(Key::Escape));
    settle(&mut rt);
    assert!(!rt.state.open);
    assert_eq!(focused_key(&rt).as_deref(), Some("launch-btn"));
}

#[test]
fn modal_scope_keeps_controls_outside_host_interactive() {
    #[derive(Default)]
    struct App {
        scope: &'static str,
        in_clicks: usize,
        out_clicks: usize,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        Dialog::new("sc", "Pane modal")
            .open(true)
            .fit()
            .width(200.0)
            .modal_scope(s.scope)
            .child(Button::new("Done").build(&k).key("done"))
            .build(&k, &mut layer);
        let pane_a = col().key("pane-a").size(280.0, 360.0).child(
            Button::new("Blocked")
                .on_press(|s: &mut App| s.in_clicks += 1)
                .build(&k)
                .key("blocked"),
        );
        let pane_b = col().key("pane-b").size(280.0, 360.0).child(
            Button::new("Live")
                .on_press(|s: &mut App| s.out_clicks += 1)
                .build(&k)
                .key("live"),
        );
        root(row().size(600.0, 400.0).child(pane_a).child(pane_b), layer)
    }

    let mut rt = Runtime::new(
        App { scope: "pane-a", ..App::default() },
        view,
        (600.0, 400.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    let live = find_el(&rt, "live").target;
    click(&mut rt, live[0] + live[2] * 0.5, live[1] + live[3] * 0.5);
    settle(&mut rt);
    assert_eq!(rt.state.out_clicks, 1);

    let blocked = find_el(&rt, "blocked").target;
    click(&mut rt, blocked[0] + blocked[2] * 0.5, blocked[1] + blocked[3] * 0.5);
    settle(&mut rt);
    assert_eq!(rt.state.in_clicks, 0);

    // Blank scope restores whole-window modal isolation.
    rt.update(|s, _| s.scope = "");
    settle(&mut rt);
    let live = find_el(&rt, "live").target;
    click(&mut rt, live[0] + live[2] * 0.5, live[1] + live[3] * 0.5);
    settle(&mut rt);
    assert_eq!(rt.state.out_clicks, 1);
}

#[test]
fn on_key_and_on_key_handler_handle_shortcuts_and_compose_with_escape() {
    #[derive(Default)]
    struct App {
        open: bool,
        block_escape: bool,
        erased: bool,
        confirms: usize,
        closes: usize,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let handler = |s: &mut App, ev: &KeyEvent, _: &mut Tx| match ev.key {
            Key::Enter => {
                s.confirms += 1;
                true
            }
            Key::Escape => s.block_escape,
            _ => false,
        };
        let dlg = Dialog::new("keys", "Confirm")
            .open(s.open)
            .fit()
            .close_button(false)
            .on_close(|s: &mut App| {
                s.closes += 1;
                s.open = false;
            })
            .child(el().focusable(true).size(80.0, 28.0).key("focus"));
        let dlg = if s.erased {
            dlg.on_key_handler(KeyHandler::new(handler))
        } else {
            dlg.on_key(handler)
        };
        dlg.build(&k, &mut layer);
        root(col().w_full().h_full(), layer)
    }

    let mut rt = Runtime::new(
        App { open: true, block_escape: true, erased: false, confirms: 0, closes: 0 },
        view,
        (500.0, 400.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    // Typed on_key catches Enter and blocks Escape when returning true.
    rt.key(key(Key::Enter));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.confirms, 1);

    rt.key(key(Key::Escape));
    settle(&mut rt);
    assert!(rt.state.open && rt.state.closes == 0);

    // Returning false on Escape lets on_close dismiss the dialog.
    rt.update(|s, _| s.block_escape = false);
    settle(&mut rt);
    rt.key(key(Key::Escape));
    settle(&mut rt);
    assert!(!rt.state.open && rt.state.closes == 1);

    // Pre-erased on_key_handler works identically.
    rt.update(|s, _| {
        s.open = true;
        s.erased = true;
    });
    settle(&mut rt);
    rt.key(key(Key::Enter));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.confirms, 2);
    rt.key(key(Key::Escape));
    settle(&mut rt);
    assert!(!rt.state.open && rt.state.closes == 2);
}
