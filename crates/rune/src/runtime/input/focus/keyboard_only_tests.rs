//! Tests for [`Cx::keyboard_focus_only`] and [`El::focus_on_press`]: keeping pointer presses from
//! focusing non-textbox controls across a window while preserving text fields, opt-in controls,
//! Tab, modals, `Tx::focus` and assistive technology.

use crate::edit::TextEdit;
use crate::{
    App, AppSpec, Cx, El, Env, Key, KeyEvent, Mods, Runtime, SharedWindowSpec, TextStyle,
    TouchPhase, col, el, text, text_input,
};

fn focused_key<S: 'static>(rt: &Runtime<S>) -> Option<String> {
    rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key)
}

fn click_key<S: 'static>(rt: &mut Runtime<S>, key: &str) {
    let (x, y) = rt.find(key).unwrap_or_else(|| panic!("element '{key}' not found"));
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.0);
}

fn tap_key<S: 'static>(rt: &mut Runtime<S>, key: &str) {
    let (x, y) = rt.find(key).unwrap_or_else(|| panic!("element '{key}' not found"));
    rt.touch(1, TouchPhase::Started, x, y, 0.0);
    rt.touch(1, TouchPhase::Ended, x, y, 0.05);
    rt.frame(1.0 / 60.0);
}

fn secondary_click_key<S: 'static>(rt: &mut Runtime<S>, key: &str) {
    let (x, y) = rt.find(key).unwrap_or_else(|| panic!("element '{key}' not found"));
    rt.secondary_down(x, y);
    rt.secondary_up(x, y);
    rt.frame(0.0);
}

fn send_key<S: 'static>(rt: &mut Runtime<S>, key: Key) {
    rt.key(KeyEvent { key, mods: Mods::default() });
    rt.frame(0.0);
}

#[test]
fn default_without_cx_keyboard_focus_only_is_unchanged_and_focus_on_press_overrides_order() {
    #[derive(Default)]
    struct State {
        pressed: Vec<&'static str>,
    }

    fn btn(key: &'static str) -> El {
        el().key(key)
            .role("button")
            .size(100.0, 24.0)
            .focusable(true)
            .on_press(move |s: &mut State| s.pressed.push(key))
    }

    fn view(_: &State, _: &mut Cx<State>) -> El {
        col().size(200.0, 180.0)
            .child(btn("normal"))
            .child(btn("opted-in").focus_on_press())
            .child(el().key("plain-opted").size(100.0, 24.0).focus_on_press())
            .child(btn("kbd-then-press").keyboard_focus_only().focus_on_press())
            .child(btn("press-then-kbd").focus_on_press().keyboard_focus_only())
    }

    let mut rt = Runtime::new(State::default(), view, (200.0, 180.0), Env::new(true, 1.0));
    rt.frame(0.0);

    click_key(&mut rt, "normal");
    assert_eq!(focused_key(&rt).as_deref(), Some("normal"), "default window still focuses clicked controls");

    click_key(&mut rt, "opted-in");
    assert_eq!(focused_key(&rt).as_deref(), Some("opted-in"), "focus_on_press is a no-op when window default allows press focus");

    click_key(&mut rt, "plain-opted");
    assert_eq!(focused_key(&rt), None, "focus_on_press must not make an unfocusable element focusable");

    click_key(&mut rt, "kbd-then-press");
    assert_eq!(focused_key(&rt).as_deref(), Some("kbd-then-press"), "focus_on_press overrides an earlier keyboard_focus_only");

    click_key(&mut rt, "press-then-kbd");
    assert_eq!(focused_key(&rt), None, "keyboard_focus_only overrides an earlier focus_on_press");
    assert_eq!(rt.state.pressed, ["normal", "opted-in", "kbd-then-press", "press-then-kbd"]);
}

#[test]
fn cx_keyboard_focus_only_keeps_clicks_and_taps_off_controls_while_text_fields_focus() {
    #[derive(Default)]
    struct State {
        field: TextEdit,
        mode: usize,
        pressed: Vec<&'static str>,
        window_keys: Vec<Key>,
    }

    fn btn(key: &'static str) -> El {
        el().key(key)
            .role("button")
            .label(key)
            .size(100.0, 24.0)
            .focusable(true)
            .on_press(move |s: &mut State| s.pressed.push(key))
    }

    fn view(s: &State, cx: &mut Cx<State>) -> El {
        cx.keyboard_focus_only();
        col().size(240.0, 260.0)
            .child(
                text_input(&s.field, TextStyle::new(14.0, 400.0))
                    .key("field")
                    .size(120.0, 24.0)
                    .on_edit(|s: &mut State| &mut s.field),
            )
            .child(btn("toolbar"))
            .child(btn("preserve").preserve_focus_on_press(true))
            .child(
                col().key("segments")
                    .role("radiogroup")
                    .focus_group()
                    .size(120.0, 48.0)
                    .child(
                        el().key("seg0")
                            .role("radio")
                            .label("Lines")
                            .size(100.0, 24.0)
                            .focusable(true)
                            .focus_selected(s.mode == 0)
                            .on_press(|s: &mut State| s.mode = 0),
                    )
                    .child(
                        el().key("seg1")
                            .role("radio")
                            .label("Points")
                            .size(100.0, 24.0)
                            .focusable(true)
                            .focus_selected(s.mode == 1)
                            .on_press(|s: &mut State| s.mode = 1),
                    ),
            )
            .child(btn("disabled-opt").disabled(true).focus_on_press())
            .child(btn("inert-opt").inert().focus_on_press())
    }

    let mut rt = Runtime::new(State::default(), view, (240.0, 260.0), Env::new(true, 1.0));
    rt.on_key = Some(|s, ev, _| {
        s.window_keys.push(ev.key.clone());
        false
    });
    rt.frame(0.0);

    // Clicking an ordinary button fires on_press, leaves nothing focused, and keeps window on_key live.
    click_key(&mut rt, "toolbar");
    assert_eq!(rt.state.pressed, ["toolbar"]);
    assert_eq!(focused_key(&rt), None);
    send_key(&mut rt, Key::Text(" ".into()));
    assert_eq!(rt.state.window_keys, [Key::Text(" ".into())]);
    assert_eq!(rt.state.pressed, ["toolbar"], "Space must not re-press unfocused toolbar button");

    // Clicking a child inside a composite roving group leaves focus with the window so Left hits window on_key.
    click_key(&mut rt, "seg1");
    assert_eq!(rt.state.mode, 1);
    assert_eq!(focused_key(&rt), None);
    send_key(&mut rt, Key::Left);
    assert_eq!(rt.state.mode, 1, "Left must not rove focus back to seg0");
    assert_eq!(rt.state.window_keys.last(), Some(&Key::Left));

    // Touch tap on a button runs on_press without focusing it.
    tap_key(&mut rt, "toolbar");
    assert_eq!(rt.state.pressed, ["toolbar", "toolbar"]);
    assert_eq!(focused_key(&rt), None);

    // Text fields still take focus on mouse click and accept typed input.
    click_key(&mut rt, "field");
    assert_eq!(focused_key(&rt).as_deref(), Some("field"));
    send_key(&mut rt, Key::Text("a".into()));
    assert_eq!(rt.state.field.text, "a");

    // Clicking a preserve_focus_on_press button keeps the text field focused.
    click_key(&mut rt, "preserve");
    assert_eq!(rt.state.pressed.last(), Some(&"preserve"));
    assert_eq!(focused_key(&rt).as_deref(), Some("field"));

    // Clicking a regular button acts like plain content for focus and blurs the text field.
    click_key(&mut rt, "toolbar");
    assert_eq!(focused_key(&rt), None);

    // Touch tap on a text field still focuses it.
    tap_key(&mut rt, "field");
    assert_eq!(focused_key(&rt).as_deref(), Some("field"));

    // Disabled and inert controls with focus_on_press cannot take focus (and inert does not press).
    click_key(&mut rt, "disabled-opt");
    assert_eq!(focused_key(&rt), None, "disabled focus_on_press control must not take focus");
    click_key(&mut rt, "field");
    click_key(&mut rt, "inert-opt");
    assert!(!rt.state.pressed.contains(&"inert-opt"));
    assert_eq!(focused_key(&rt), None, "inert focus_on_press control must not take focus");
}

#[test]
fn cx_keyboard_focus_only_opt_in_focus_on_press_and_on_key_ancestors() {
    #[derive(Default)]
    struct State {
        pressed: Vec<&'static str>,
        list_keys: usize,
        host_keys: usize,
    }

    fn view(_: &State, cx: &mut Cx<State>) -> El {
        cx.keyboard_focus_only();
        col().size(240.0, 260.0)
            .child(
                el().key("opt-btn")
                    .role("button")
                    .size(100.0, 24.0)
                    .focusable(true)
                    .focus_on_press()
                    .on_press(|s: &mut State| s.pressed.push("opt-btn")),
            )
            .child(el().key("unfocusable-opt").size(100.0, 24.0).focus_on_press())
            .child(
                col().key("default-host")
                    .size(120.0, 48.0)
                    .focusable(true)
                    .on_key(|s: &mut State, _, _| { s.host_keys += 1; true })
                    .child(el().key("default-plain").size(100.0, 24.0).hit())
                    .child(
                        el().key("default-child-btn")
                            .role("button")
                            .size(100.0, 24.0)
                            .focusable(true)
                            .on_press(|s: &mut State| s.pressed.push("default-child-btn")),
                    ),
            )
            .child(
                col().key("opt-list")
                    .size(120.0, 48.0)
                    .focusable(true)
                    .focus_on_press()
                    .on_key(|s: &mut State, ev, _| {
                        if ev.key == Key::Down { s.list_keys += 1; return true; }
                        false
                    })
                    .child(el().key("opt-list-row").size(100.0, 24.0).hit())
                    .child(
                        el().key("opt-list-btn")
                            .role("button")
                            .size(100.0, 24.0)
                            .focusable(true)
                            .on_press(|s: &mut State| s.pressed.push("opt-list-btn")),
                    ),
            )
    }

    let mut rt = Runtime::new(State::default(), view, (240.0, 260.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Direct opt-in control takes focus on click and touch tap.
    click_key(&mut rt, "opt-btn");
    assert_eq!(focused_key(&rt).as_deref(), Some("opt-btn"));
    assert_eq!(rt.state.pressed, ["opt-btn"]);

    // Unfocusable element with focus_on_press blurs instead of taking focus.
    click_key(&mut rt, "unfocusable-opt");
    assert_eq!(focused_key(&rt), None);

    tap_key(&mut rt, "opt-btn");
    assert_eq!(focused_key(&rt).as_deref(), Some("opt-btn"));

    // Focusable on_key ancestor without focus_on_press is skipped on plain-child and child-button clicks.
    click_key(&mut rt, "default-plain");
    assert_eq!(focused_key(&rt), None, "plain child inside non-opted on_key host blurs instead of focusing host");
    click_key(&mut rt, "default-child-btn");
    assert_eq!(focused_key(&rt), None);
    assert_eq!(rt.state.pressed.last(), Some(&"default-child-btn"));

    // Focusable on_key ancestor WITH focus_on_press takes focus from plain children and skipped child buttons.
    click_key(&mut rt, "opt-list-row");
    assert_eq!(focused_key(&rt).as_deref(), Some("opt-list"));
    send_key(&mut rt, Key::Down);
    assert_eq!(rt.state.list_keys, 1);

    click_key(&mut rt, "default-plain");
    assert_eq!(focused_key(&rt), None);

    click_key(&mut rt, "opt-list-btn");
    assert_eq!(rt.state.pressed.last(), Some(&"opt-list-btn"));
    assert_eq!(focused_key(&rt).as_deref(), Some("opt-list"), "opt-in on_key ancestor takes focus on child press");
}

#[test]
fn cx_keyboard_focus_only_covers_scroll_regions_press_focuses_below_and_caret_browsing() {
    #[derive(Default)]
    struct State {
        field: TextEdit,
    }

    fn view(s: &State, cx: &mut Cx<State>) -> El {
        cx.keyboard_focus_only();
        col().size(240.0, 280.0)
            .child(
                text_input(&s.field, TextStyle::new(14.0, 400.0))
                    .key("field")
                    .size(120.0, 24.0)
                    .on_edit(|s: &mut State| &mut s.field),
            )
            // Focusable scroll region without opt-in, plus a press_focuses_below overlay over part of it.
            .child(
                col().size(120.0, 48.0)
                    .child(
                        col().key("default-scroll")
                            .size(120.0, 48.0)
                            .scroll(crate::ScrollSpec::default())
                            .focusable(true)
                            .child(el().key("default-scroll-content").size(120.0, 120.0).hit()),
                    )
                    .child(
                        el().key("below-default")
                            .absolute(0.0, 0.0)
                            .size(40.0, 24.0)
                            .hit()
                            .press_focuses_below(),
                    ),
            )
            // Focusable scroll region WITH focus_on_press, plus a press_focuses_below overlay.
            .child(
                col().size(120.0, 48.0)
                    .child(
                        col().key("opt-scroll")
                            .size(120.0, 48.0)
                            .scroll(crate::ScrollSpec::default())
                            .focusable(true)
                            .focus_on_press()
                            .child(el().key("opt-scroll-content").size(120.0, 120.0).hit()),
                    )
                    .child(
                        el().key("below-opt")
                            .absolute(0.0, 0.0)
                            .size(40.0, 24.0)
                            .hit()
                            .press_focuses_below(),
                    ),
            )
            // Caret-browsing selectable text without opt-in.
            .child(
                text("Default caret text")
                    .key("default-caret")
                    .size(160.0, 24.0)
                    .selectable(true)
                    .caret_browsing(true),
            )
            // Caret-browsing selectable text WITH focus_on_press.
            .child(
                text("Opt-in caret text")
                    .key("opt-caret")
                    .size(160.0, 24.0)
                    .selectable(true)
                    .caret_browsing(true)
                    .focus_on_press(),
            )
    }

    let mut rt = Runtime::new(State::default(), view, (240.0, 280.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Clicking inside default focusable scroll region blurs a focused field instead of focusing scroller.
    click_key(&mut rt, "field");
    assert_eq!(focused_key(&rt).as_deref(), Some("field"));
    let (sx, sy) = rt.find("default-scroll").unwrap();
    rt.pointer_down(sx + 30.0, sy);
    rt.pointer_up(sx + 30.0, sy);
    rt.frame(0.0);
    assert_eq!(focused_key(&rt), None, "default scroll region must not take click focus");

    // Clicking press_focuses_below above default scroll region blurs instead of focusing it.
    click_key(&mut rt, "field");
    click_key(&mut rt, "below-default");
    assert_eq!(focused_key(&rt), None, "press_focuses_below must not focus non-opted scroll region");

    // Clicking inside opt-in focusable scroll region focuses it.
    let (ox, oy) = rt.find("opt-scroll").unwrap();
    rt.pointer_down(ox + 30.0, oy);
    rt.pointer_up(ox + 30.0, oy);
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("opt-scroll"));

    // Clicking press_focuses_below above opt-in scroll region also focuses it.
    click_key(&mut rt, "field");
    click_key(&mut rt, "below-opt");
    assert_eq!(focused_key(&rt).as_deref(), Some("opt-scroll"));

    // Default caret-browsing host does not take focus on click.
    click_key(&mut rt, "default-caret");
    assert_eq!(focused_key(&rt), None, "default caret-browsing host must not take click focus");

    // Opt-in caret-browsing host takes focus on click.
    click_key(&mut rt, "opt-caret");
    assert_eq!(focused_key(&rt).as_deref(), Some("opt-caret"));
}

#[test]
fn cx_keyboard_focus_only_with_web_focus_covers_primary_and_secondary_clicks() {
    #[derive(Default)]
    struct State {
        field: TextEdit,
        pressed: Vec<&'static str>,
        secondary: Vec<&'static str>,
    }

    fn view(s: &State, cx: &mut Cx<State>) -> El {
        cx.web_focus();
        cx.keyboard_focus_only();
        col().size(240.0, 220.0)
            .child(
                el().key("web-btn")
                    .role("button")
                    .size(100.0, 24.0)
                    .on_press(|s: &mut State| s.pressed.push("web-btn"))
                    .on_secondary_press(|s: &mut State, _, _| s.secondary.push("web-btn")),
            )
            .child(
                el().key("web-opt")
                    .role("button")
                    .size(100.0, 24.0)
                    .focus_on_press()
                    .on_press(|s: &mut State| s.pressed.push("web-opt"))
                    .on_secondary_press(|s: &mut State, _, _| s.secondary.push("web-opt")),
            )
            .child(
                col().key("opt-panel")
                    .size(140.0, 48.0)
                    .focusable(true)
                    .focus_on_press()
                    .child(
                        text_input(&s.field, TextStyle::new(14.0, 400.0))
                            .key("panel-field")
                            .size(120.0, 24.0)
                            .on_edit(|s: &mut State| &mut s.field)
                            .on_secondary_press(|s: &mut State, _, _| s.secondary.push("panel-field")),
                    ),
            )
    }

    let mut rt = Runtime::new(State::default(), view, (240.0, 220.0), Env::new(true, 1.0));
    rt.set_tab_visits_controls(true);
    rt.frame(0.0);

    // Primary and secondary clicks on a web_focus pressable button run handlers without taking focus.
    click_key(&mut rt, "web-btn");
    assert_eq!(rt.state.pressed, ["web-btn"]);
    assert_eq!(focused_key(&rt), None);

    secondary_click_key(&mut rt, "web-btn");
    assert_eq!(rt.state.secondary, ["web-btn"]);
    assert_eq!(focused_key(&rt), None);

    // Opt-in button takes focus on both primary and secondary click under web_focus.
    secondary_click_key(&mut rt, "web-opt");
    assert_eq!(rt.state.secondary, ["web-btn", "web-opt"]);
    assert_eq!(focused_key(&rt).as_deref(), Some("web-opt"));

    click_key(&mut rt, "web-btn");
    assert_eq!(focused_key(&rt), None, "clicking non-opted button blurs previously focused control");

    click_key(&mut rt, "web-opt");
    assert_eq!(focused_key(&rt).as_deref(), Some("web-opt"));

    // Secondary click on a text field inside an opted-in focusable container must not focus the container.
    click_key(&mut rt, "web-btn");
    assert_eq!(focused_key(&rt), None);
    secondary_click_key(&mut rt, "panel-field");
    assert_eq!(rt.state.secondary.last(), Some(&"panel-field"));
    assert_ne!(focused_key(&rt).as_deref(), Some("opt-panel"), "right-clicking a text field must not steal focus to an outer focus_on_press container");
}

#[test]
fn cx_keyboard_focus_only_keeps_tab_tx_focus_modal_and_a11y_working() {
    use rune_a11y::{Action as Ak, ActionRequest, TreeId};

    #[derive(Default)]
    struct State {
        modal: Option<&'static str>,
        pressed: Vec<&'static str>,
    }

    fn btn(key: &'static str, label: &'static str) -> El {
        el().key(key)
            .role("button")
            .label(label)
            .size(100.0, 24.0)
            .focusable(true)
            .on_press(move |s: &mut State| s.pressed.push(key))
    }

    fn view(s: &State, cx: &mut Cx<State>) -> El {
        cx.keyboard_focus_only();
        let mut root = col().size(240.0, 180.0)
            .child(btn("first", "First"))
            .child(btn("second", "Second"));
        if let Some(kind) = s.modal {
            let mut dialog = col()
                .key(if kind == "first" { "dlg-first" } else { "dlg-auto" })
                .absolute(0.0, 0.0)
                .size(200.0, 100.0)
                .role("dialog")
                .modal(true, |s: &mut State| s.modal = None);
            dialog = if kind == "first" {
                dialog.child(btn("m-first", "Modal First")).child(btn("m-second", "Modal Second"))
            } else {
                dialog.child(btn("m-first", "Modal First")).child(btn("m-auto", "Modal Auto").autofocus())
            };
            root = root.child(dialog);
        }
        root
    }

    let mut rt = Runtime::new(State::default(), view, (240.0, 180.0), Env::new(true, 1.0));
    rt.set_tab_visits_controls(true);
    rt.frame(0.0);

    // Tab reaches controls and Space presses them.
    send_key(&mut rt, Key::Tab);
    assert_eq!(focused_key(&rt).as_deref(), Some("first"));
    send_key(&mut rt, Key::Text(" ".into()));
    assert_eq!(rt.state.pressed, ["first"]);

    // Clicking the focused control runs on_press and blurs it.
    click_key(&mut rt, "first");
    assert_eq!(rt.state.pressed, ["first", "first"]);
    assert_eq!(focused_key(&rt), None);

    // Tx::focus still focuses controls.
    rt.update(|_, tx| tx.focus("second", true));
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("second"));

    // AccessKit Action::Focus still focuses controls.
    let ak_tree = rt.accessibility_tree();
    let (id, _) = ak_tree.nodes.iter().find(|(_, n)| n.author_id() == Some("first")).unwrap();
    assert!(rt.a11y_action(&ActionRequest { action: Ak::Focus, target_tree: TreeId::ROOT, target_node: *id, data: None }));
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("first"));

    // Modal initial focus (first Tab stop and autofocus) still focuses controls.
    rt.update(|s, _| s.modal = Some("first"));
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("m-first"));

    rt.update(|s, _| s.modal = Some("auto"));
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("m-auto"));
}

#[test]
fn cx_keyboard_focus_only_toggles_dynamically_and_is_per_window() {
    #[derive(Default)]
    struct ToggleState {
        kbd_only: bool,
    }

    fn toggle_view(s: &ToggleState, cx: &mut Cx<ToggleState>) -> El {
        if s.kbd_only {
            cx.keyboard_focus_only();
        }
        col().size(160.0, 60.0)
            .child(el().key("btn").role("button").size(80.0, 24.0).focusable(true))
    }

    let mut rt = Runtime::new(ToggleState { kbd_only: true }, toggle_view, (160.0, 60.0), Env::new(true, 1.0));
    rt.frame(0.0);
    click_key(&mut rt, "btn");
    assert_eq!(focused_key(&rt), None, "enabled: click does not focus");

    rt.update(|s, _| s.kbd_only = false);
    rt.frame(0.0);
    click_key(&mut rt, "btn");
    assert_eq!(focused_key(&rt).as_deref(), Some("btn"), "disabled: click focuses immediately on next commit");

    rt.update(|s, _| s.kbd_only = true);
    rt.frame(0.0);
    click_key(&mut rt, "btn");
    assert_eq!(focused_key(&rt), None, "re-enabled: click blurs and does not focus");

    // Per-window isolation across shared windows.
    #[derive(Default)]
    struct Shared;

    fn primary_view(_: &Shared, _: &mut Cx<Shared>) -> El {
        col().size(160.0, 60.0)
            .child(el().key("primary-btn").role("button").size(80.0, 24.0).focusable(true))
    }

    fn canvas_view(_: &Shared, cx: &mut Cx<Shared>) -> El {
        cx.keyboard_focus_only();
        col().size(160.0, 60.0)
            .child(el().key("canvas-btn").role("button").size(80.0, 24.0).focusable(true))
    }

    let mut app = App::new(AppSpec::new("Primary", (160.0, 60.0), || Shared, primary_view));
    let _canvas = app.shared_window(SharedWindowSpec::new("canvas", "Canvas", (160.0, 60.0), canvas_view));
    let mut rt = app.headless_runtime((160.0, 60.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.with_window("canvas", |w| w.frame(0.0));

    click_key(&mut rt, "primary-btn");
    assert_eq!(focused_key(&rt).as_deref(), Some("primary-btn"), "primary window keeps click-focus");

    let canvas_focused = rt
        .with_window("canvas", |w| {
            let (cx_pt, cy_pt) = w.find("canvas-btn").unwrap();
            w.pointer_down(cx_pt, cy_pt);
            w.pointer_up(cx_pt, cy_pt);
            w.frame(0.0);
            w.elements().into_iter().find(|e| e.focused).and_then(|e| e.key)
        })
        .flatten();
    assert_eq!(canvas_focused, None, "secondary window with Cx::keyboard_focus_only skips click-focus");
}

#[test]
fn cx_controls_preserve_focus_on_press_keeps_field_focus_and_respects_exceptions() {
    struct State {
        preserve: bool,
        field: TextEdit,
        pressed: Vec<&'static str>,
    }

    fn ctrl(key: &'static str, role: &'static str) -> El {
        el().key(key)
            .role(role)
            .label(key)
            .size(100.0, 24.0)
            .focusable(true)
            .on_press(move |s: &mut State| s.pressed.push(key))
    }

    fn view(s: &State, cx: &mut Cx<State>) -> El {
        if s.preserve {
            cx.controls_preserve_focus_on_press();
        }
        col().size(240.0, 260.0)
            .child(
                text_input(&s.field, TextStyle::new(14.0, 400.0))
                    .key("field")
                    .size(120.0, 24.0)
                    .on_edit(|s: &mut State| &mut s.field),
            )
            .child(ctrl("toolbar", "button"))
            .child(ctrl("check", "checkbox"))
            .child(ctrl("opt-out", "button").focus_on_press())
            .child(ctrl("keyed-btn", "button").on_key(|_: &mut State, _, _| true))
            .child(
                col().key("pane")
                    .size(120.0, 30.0)
                    .focusable(true)
                    .on_key(|_: &mut State, _, _| true)
                    .child(ctrl("pane-btn", "button")),
            )
            .child(el().key("plain").size(100.0, 24.0).hit())
    }

    let mut rt = Runtime::new(
        State { preserve: true, field: TextEdit::default(), pressed: Vec::new() },
        view,
        (240.0, 260.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Pressing a control with nothing focused leaves nothing focused.
    click_key(&mut rt, "toolbar");
    assert_eq!(rt.state.pressed, ["toolbar"]);
    assert_eq!(focused_key(&rt), None);

    // Pressing a button or checkbox while a field is focused runs on_press and keeps field focus.
    click_key(&mut rt, "field");
    assert_eq!(focused_key(&rt).as_deref(), Some("field"));
    assert!(rt.state.field.focused);

    click_key(&mut rt, "toolbar");
    click_key(&mut rt, "check");
    assert_eq!(rt.state.pressed, ["toolbar", "toolbar", "check"]);
    assert_eq!(focused_key(&rt).as_deref(), Some("field"));
    assert!(rt.state.field.focused);

    // El::focus_on_press opts a control out.
    click_key(&mut rt, "opt-out");
    assert_eq!(focused_key(&rt).as_deref(), Some("opt-out"));

    // A control with its own on_key still takes focus on press.
    click_key(&mut rt, "field");
    click_key(&mut rt, "keyed-btn");
    assert_eq!(focused_key(&rt).as_deref(), Some("keyed-btn"));

    // A button inside a focusable on_key pane focuses the pane.
    click_key(&mut rt, "field");
    click_key(&mut rt, "pane-btn");
    assert_eq!(focused_key(&rt).as_deref(), Some("pane"));

    // Plain content still blurs.
    click_key(&mut rt, "field");
    click_key(&mut rt, "plain");
    assert_eq!(focused_key(&rt), None);

    // Tx::focus and Tab still reach controls.
    rt.update(|_, tx| tx.focus("toolbar", true));
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("toolbar"));
    send_key(&mut rt, Key::Tab);
    assert_eq!(focused_key(&rt).as_deref(), Some("check"));

    // Without the flag, clicking a button focuses it as before.
    rt.update(|s, _| s.preserve = false);
    rt.frame(0.0);
    click_key(&mut rt, "field");
    click_key(&mut rt, "toolbar");
    assert_eq!(focused_key(&rt).as_deref(), Some("toolbar"));
}