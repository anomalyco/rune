//! Headless tests for `El::aria_disabled_pressable(bool)` and raw-`El` keyboard suppression
//! parity across pointer, touch, keyboard, AccessKit, and the web accessibility mirror.

#[allow(unused_imports)]
use crate::runtime::web_ext::*;
use crate::a11y::Action as Ak;
use rune_json::{Value, json};

use crate::el::{Cursor, Drag, El, col, el, row, text, text_input};
use crate::runtime::motion::props::P_HOVER;
use crate::runtime::web_a11y::A11yMirror;
use crate::runtime::{Env, Node, Runtime};
use crate::{Color, Cx, Key, KeyEvent, Mods, PointerButton, ScrollSpec, TextEdit, TextStyle, TouchPhase};

const DT: f64 = 1.0 / 60.0;

fn ak_node<'a>(tree: &'a crate::a11y::TreeUpdate, key: &str) -> &'a crate::a11y::Node {
    tree.nodes
        .iter()
        .find(|(_, n)| n.author_id() == Some(key))
        .map(|(_, n)| n)
        .unwrap_or_else(|| panic!("missing AccessKit node {key}"))
}

fn send_key<S: 'static>(rt: &mut Runtime<S>, key: Key) {
    rt.key(KeyEvent { key, mods: Mods::default() });
    rt.frame(DT);
}

fn focused_key<S: 'static>(rt: &Runtime<S>) -> Option<String> {
    let tree = rt.accessibility_tree();
    tree.nodes
        .iter()
        .find(|(id, _)| *id == tree.focus)
        .and_then(|(_, n)| n.author_id().map(str::to_owned))
}

#[test]
fn aria_disabled_pressable_preserves_el_node_sizes_and_zero_cold_alloc_when_false() {
    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(std::mem::size_of::<El>(), 160, "El must remain strictly 160 bytes");
        assert_eq!(std::mem::size_of::<Node>(), 136, "Node must remain strictly 136 bytes");
    }

    let fresh = el().aria_disabled_pressable(false);
    assert!(
        fresh.cold.is_empty(),
        "aria_disabled_pressable(false) on fresh El must not allocate cold storage"
    );
    assert!(!fresh.cold.a11y.disabled_pressable());

    let opted_in = el().aria_disabled(true).aria_disabled_pressable(true);
    assert!(opted_in.cold.a11y.disabled);
    assert!(opted_in.cold.a11y.disabled_pressable());

    let cleared = opted_in.aria_disabled_pressable(false);
    assert!(cleared.cold.a11y.disabled);
    assert!(!cleared.cold.a11y.disabled_pressable());
}

#[test]
fn raw_el_aria_disabled_suppresses_keyboard_activation_by_default_and_allows_opt_in() {
    #[derive(Default)]
    struct App {
        plain_presses: u32,
        opted_presses: u32,
        default_blocked: u32,
        default_opted: u32,
        roving_blocked: u32,
        roving_opted: u32,
        combo_blocked: u32,
        combo_opted: u32,
        use_opted_default: bool,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut root = col()
            .size(320.0, 360.0)
            .gap(4.0)
            .child(
                row()
                    .key("plain")
                    .role("button")
                    .size(160.0, 28.0)
                    .focusable(true)
                    .press_on_return()
                    .aria_disabled(true)
                    .on_press(|s: &mut App| s.plain_presses += 1)
                    .child(text("Plain")),
            )
            .child(
                row()
                    .key("opted")
                    .role("button")
                    .size(160.0, 28.0)
                    .focusable(true)
                    .press_on_return()
                    .aria_disabled(true)
                    .aria_disabled_pressable(true)
                    .on_press(|s: &mut App| s.opted_presses += 1)
                    .child(text("Opted")),
            )
            .child(
                row()
                    .key("tabs")
                    .role("tablist")
                    .focus_group()
                    .size(280.0, 28.0)
                    .child(
                        row()
                            .key("tab-enabled")
                            .role("tab")
                            .size(80.0, 28.0)
                            .focusable(true)
                            .child(text("First")),
                    )
                    .child(
                        row()
                            .key("tab-blocked")
                            .role("tab")
                            .size(80.0, 28.0)
                            .focusable(true)
                            .aria_disabled(true)
                            .on_press(|s: &mut App| s.roving_blocked += 1)
                            .child(text("Blocked")),
                    )
                    .child(
                        row()
                            .key("tab-opted")
                            .role("tab")
                            .size(80.0, 28.0)
                            .focusable(true)
                            .aria_disabled(true)
                            .aria_disabled_pressable(true)
                            .on_press(|s: &mut App| s.roving_opted += 1)
                            .child(text("OptedTab")),
                    ),
            )
            .child(
                row()
                    .key("combo-blocked")
                    .role("combobox")
                    .size(160.0, 28.0)
                    .focusable(true)
                    .aria_disabled(true)
                    .on_press(|s: &mut App| s.combo_blocked += 1)
                    .child(text("Combo off")),
            )
            .child(
                row()
                    .key("combo-opted")
                    .role("combobox")
                    .size(160.0, 28.0)
                    .focusable(true)
                    .aria_disabled(true)
                    .aria_disabled_pressable(true)
                    .on_press(|s: &mut App| s.combo_opted += 1)
                    .child(text("Combo on")),
            );
        if s.use_opted_default {
            root = root.child(
                row()
                    .key("def-opted")
                    .role("button")
                    .size(160.0, 28.0)
                    .focusable(true)
                    .default_button()
                    .aria_disabled(true)
                    .aria_disabled_pressable(true)
                    .on_press(|s: &mut App| s.default_opted += 1)
                    .child(text("Default opted")),
            );
        } else {
            root = root.child(
                row()
                    .key("def-blocked")
                    .role("button")
                    .size(160.0, 28.0)
                    .focusable(true)
                    .default_button()
                    .aria_disabled(true)
                    .on_press(|s: &mut App| s.default_blocked += 1)
                    .child(text("Default blocked")),
            );
        }
        root
    }

    let mut rt = Runtime::new(App::default(), view, (320.0, 360.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // 1. Plain aria_disabled raw El suppresses Space and Enter even with on_press + press_on_return.
    rt.update(|_, tx| tx.focus("plain", true));
    rt.frame(0.0);
    send_key(&mut rt, Key::Text(" ".into()));
    send_key(&mut rt, Key::Enter);
    assert_eq!(rt.state.plain_presses, 0, "default aria_disabled must suppress Space and Enter");

    // 2. Opted-in aria_disabled_pressable raw El activates on Space and Enter.
    rt.update(|_, tx| tx.focus("opted", true));
    rt.frame(0.0);
    send_key(&mut rt, Key::Text(" ".into()));
    send_key(&mut rt, Key::Enter);
    assert_eq!(rt.state.opted_presses, 2, "aria_disabled_pressable must fire on Space and Enter");

    // 3. Roving tab auto-press suppresses plain aria_disabled while firing opted-in.
    rt.update(|_, tx| tx.focus("tab-enabled", true));
    rt.frame(0.0);
    send_key(&mut rt, Key::Right);
    assert_eq!(focused_key(&rt).as_deref(), Some("tab-blocked"));
    assert_eq!(rt.state.roving_blocked, 0, "roving_follows must suppress plain aria_disabled tab");
    send_key(&mut rt, Key::Right);
    assert_eq!(focused_key(&rt).as_deref(), Some("tab-opted"));
    assert_eq!(rt.state.roving_opted, 1, "roving_follows must fire opted-in aria_disabled tab");

    // 4. Non-input combobox Up/Down and Alt+Down suppress plain aria_disabled while firing opted-in.
    let alt_down = KeyEvent { key: Key::Down, mods: Mods { alt: true, ..Mods::default() } };
    rt.update(|_, tx| tx.focus("combo-blocked", true));
    rt.frame(0.0);
    send_key(&mut rt, Key::Down);
    send_key(&mut rt, Key::Up);
    rt.key(alt_down.clone());
    rt.frame(DT);
    assert_eq!(rt.state.combo_blocked, 0, "combobox Up/Down/Alt+Down must suppress plain aria_disabled");

    rt.update(|_, tx| tx.focus("combo-opted", true));
    rt.frame(0.0);
    send_key(&mut rt, Key::Down);
    rt.key(alt_down);
    rt.frame(DT);
    assert_eq!(rt.state.combo_opted, 2, "combobox Down and Alt+Down must fire opted-in aria_disabled");

    // 5. Default button suppresses plain aria_disabled on Enter while firing opted-in.
    rt.update(|_, tx| tx.blur());
    rt.frame(0.0);
    send_key(&mut rt, Key::Enter);
    assert_eq!(rt.state.default_blocked, 0, "default_button must suppress plain aria_disabled");

    rt.update(|s, tx| {
        s.use_opted_default = true;
        tx.blur();
    });
    rt.frame(0.0);
    send_key(&mut rt, Key::Enter);
    assert_eq!(rt.state.default_opted, 1, "default_button must fire opted-in aria_disabled");
}

#[test]
fn pointer_single_and_multi_frame_press_commit_sync_and_mid_press_cancel() {
    #[derive(Default)]
    struct App {
        presses_ab: u32,
        presses_ba: u32,
        on_down_presses: u32,
        pressable: bool,
        hard_disabled: bool,
        tick: u32,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut ab = row()
            .key("ab")
            .role("button")
            .size(160.0, 32.0)
            .focusable(true)
            .aria_disabled(true)
            .aria_disabled_pressable(s.pressable)
            .on_press(|s: &mut App| s.presses_ab += 1)
            .child(text(format!("AB {}", s.tick)));
        if s.hard_disabled {
            ab = ab.disabled(true);
        }
        col()
            .size(280.0, 200.0)
            .gap(8.0)
            .child(ab)
            .child(
                // Reversed builder order: aria_disabled_pressable before aria_disabled.
                row()
                    .key("ba")
                    .role("button")
                    .size(160.0, 32.0)
                    .focusable(true)
                    .aria_disabled_pressable(s.pressable)
                    .aria_disabled(true)
                    .on_press(|s: &mut App| s.presses_ba += 1)
                    .child(text("BA")),
            )
            .child(
                row()
                    .key("on-down")
                    .role("button")
                    .size(160.0, 32.0)
                    .focusable(true)
                    .aria_disabled(true)
                    .aria_disabled_pressable(s.pressable)
                    .press_on_down()
                    .on_press(|s: &mut App| s.on_down_presses += 1)
                    .child(text("Down")),
            )
    }

    let mut rt = Runtime::new(
        App { pressable: true, ..Default::default() },
        view,
        (280.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(
        ak_node(&rt.accessibility_tree(), "ab").is_disabled(),
        "ab must remain aria_disabled when hard_disabled is false"
    );

    // Single-frame click on both builder orders.
    let (ax, ay) = rt.find("ab").unwrap();
    rt.pointer_down(ax, ay);
    rt.pointer_up(ax, ay);
    rt.frame(DT);
    assert_eq!(rt.state.presses_ab, 1, "single-frame click fires on_press");

    let (bx, by) = rt.find("ba").unwrap();
    rt.pointer_down(bx, by);
    rt.pointer_up(bx, by);
    rt.frame(DT);
    assert_eq!(rt.state.presses_ba, 1, "reversed builder order fires on_press");

    // press_on_down fires on pointer down without double-firing on pointer up.
    let (dx, dy) = rt.find("on-down").unwrap();
    rt.pointer_down(dx, dy);
    rt.frame(DT);
    assert_eq!(rt.state.on_down_presses, 1, "press_on_down fires immediately");
    rt.pointer_up(dx, dy);
    rt.frame(DT);
    assert_eq!(rt.state.on_down_presses, 1, "press_on_down must not double-fire on release");

    // Multi-frame click with an intervening view commit survives sync_held_drag.
    rt.pointer_down(ax, ay);
    rt.update(|s, _| s.tick += 1);
    rt.frame(DT);
    rt.pointer_up(ax, ay);
    rt.frame(DT);
    assert_eq!(rt.state.presses_ab, 2, "held press must survive intervening view commits");

    // Flipping aria_disabled_pressable(false) mid-press cancels the held press on commit.
    rt.pointer_down(ax, ay);
    rt.update(|s, _| s.pressable = false);
    rt.frame(DT);
    rt.pointer_up(ax, ay);
    rt.frame(DT);
    assert_eq!(rt.state.presses_ab, 2, "turning aria_disabled_pressable off mid-press must cancel");

    // Flipping hard disabled(true) mid-press also cancels the held press on commit.
    rt.update(|s, _| s.pressable = true);
    rt.frame(DT);
    rt.pointer_down(ax, ay);
    rt.update(|s, _| s.hard_disabled = true);
    rt.frame(DT);
    rt.pointer_up(ax, ay);
    rt.frame(DT);
    assert_eq!(rt.state.presses_ab, 2, "hard-disabling mid-press must cancel");
}

#[test]
fn touch_tap_fires_and_touch_scroll_cancels_aria_disabled_pressable() {
    #[derive(Default)]
    struct App {
        taps: u32,
    }

    fn view(_: &App, _: &mut Cx<App>) -> El {
        col()
            .key("list")
            .w_full()
            .h(200.0)
            .scroll(ScrollSpec::default())
            .children((0..16).map(|i| {
                let mut item = row()
                    .key(format!("row-{i}"))
                    .role("button")
                    .w_full()
                    .h(44.0)
                    .focusable(true)
                    .aria_disabled(true)
                    .aria_disabled_pressable(true)
                    .child(text(format!("Row {i}")));
                if i == 2 {
                    item = item.on_press(|s: &mut App| s.taps += 1);
                }
                item
            }))
    }

    let mut rt = Runtime::new(App::default(), view, (240.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // 1. Clean touch tap on row-2 fires on_press.
    let (x, y) = rt.find("row-2").unwrap();
    rt.touch(1, TouchPhase::Started, x, y, 0.0);
    rt.frame(DT);
    rt.touch(1, TouchPhase::Ended, x, y, 0.05);
    rt.frame(DT);
    assert_eq!(rt.state.taps, 1, "touch tap on aria_disabled_pressable must fire on_press");

    // 2. Touch pan starting on row-2 past slop scrolls the list and cancels the held press.
    rt.touch(2, TouchPhase::Started, x, y, 0.20);
    rt.frame(DT);
    rt.touch(2, TouchPhase::Moved, x, y - 20.0, 0.22);
    rt.frame(DT);
    rt.touch(2, TouchPhase::Moved, x, y - 60.0, 0.25);
    rt.frame(DT);
    rt.touch(2, TouchPhase::Ended, x, y - 60.0, 0.28);
    rt.frame(DT);
    assert_eq!(rt.state.taps, 1, "touch scroll must cancel aria_disabled_pressable tap");
    let scroll_y = rt.scroll_offset_f64("list").map(|(_, sy)| sy).unwrap_or(0.0);
    assert!(scroll_y > 20.0, "touch pan over aria_disabled_pressable must still scroll: {scroll_y}");
}

#[test]
fn preserved_disabled_presentation_blocks_drag_secondary_double_middle_and_hover_feedback() {
    #[derive(Default)]
    struct App {
        presses: u32,
        drags: u32,
        secondary: u32,
        double_presses: u32,
        middle: u32,
    }

    fn view(_: &App, cx: &mut Cx<App>) -> El {
        cx.press_cursor(Cursor::Pointer);
        col()
            .size(280.0, 120.0)
            .gap(8.0)
            .child(
                row()
                    .key("btn")
                    .role("button")
                    .size(180.0, 40.0)
                    .fill(Color::BLACK)
                    .hover(Color::WHITE.alpha(0.2))
                    .hover_scale(1.15)
                    .focusable(true)
                    .aria_disabled(true)
                    .aria_disabled_pressable(true)
                    .on_press(|s: &mut App| s.presses += 1)
                    .on_drag(|s: &mut App, _: &mut Drag, _| s.drags += 1)
                    .on_secondary_press(|s: &mut App, _, _| s.secondary += 1)
                    .on_double_press(|s: &mut App| s.double_presses += 1)
                    .on_middle_press(|s: &mut App| s.middle += 1)
                    .child(text("Upgrade")),
            )
            .child(
                row()
                    .key("enabled-btn")
                    .role("button")
                    .size(180.0, 40.0)
                    .focusable(true)
                    .on_press(|_: &mut App| {})
                    .child(text("Enabled")),
            )
    }

    let mut rt = Runtime::new(App::default(), view, (280.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let (ex, ey) = rt.find("enabled-btn").unwrap();
    rt.pointer_move(ex, ey);
    rt.frame(DT);
    assert_eq!(rt.cursor(), Cursor::Pointer, "enabled pressable button uses press_cursor");

    let (x, y) = rt.find("btn").unwrap();
    let btn_id = rt.core().tree.nodes.iter().find(|n| n.key.as_deref() == Some("btn")).unwrap().id;

    // Hover keeps Cursor::Default and suppresses both P_HOVER paint and hover_scale.
    rt.pointer_move(x, y);
    for _ in 0..30 {
        rt.frame(DT);
    }
    assert_eq!(rt.cursor(), Cursor::Default, "aria_disabled_pressable must keep Cursor::Default");
    assert_eq!(
        rt.core().scene.store().target(btn_id, P_HOVER).unwrap_or(0.0),
        0.0,
        "P_HOVER paint must stay suppressed on aria_disabled_pressable"
    );
    let info = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("btn")).unwrap();
    assert!((info.scale - 1.0).abs() < 1e-4, "hover_scale must stay suppressed: {}", info.scale);

    // Drag gesture does not invoke on_drag.
    rt.pointer_down(x, y);
    rt.pointer_move(x + 30.0, y);
    rt.pointer_up(x + 30.0, y);
    rt.frame(DT);
    assert_eq!(rt.state.drags, 0, "on_drag must stay blocked on aria_disabled_pressable");

    // Two rapid primary clicks fire on_press twice and never on_double_press.
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(DT);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(DT);
    assert_eq!(rt.state.double_presses, 0, "on_double_press must stay blocked");
    assert!(rt.state.presses >= 2, "primary clicks must fire on_press");

    // Secondary and middle clicks stay blocked.
    rt.secondary_down(x, y);
    rt.secondary_up(x, y);
    rt.button_down(x, y, PointerButton::Middle);
    rt.button_up(x, y, PointerButton::Middle);
    rt.frame(DT);
    assert_eq!(rt.state.secondary, 0, "on_secondary_press must stay blocked");
    assert_eq!(rt.state.middle, 0, "on_middle_press must stay blocked");
}

#[test]
fn accesskit_and_web_mirror_advertise_and_dispatch_click_only_when_opted_in() {
    #[derive(Default)]
    struct App {
        pressable: bool,
        presses: u32,
        secondary: u32,
        custom: u32,
        input_edit: TextEdit,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        col()
            .size(320.0, 260.0)
            .gap(6.0)
            .child(
                row()
                    .key("btn")
                    .role("button")
                    .label("Upgrade")
                    .size(160.0, 32.0)
                    .focusable(true)
                    .expanded(false)
                    .aria_disabled(true)
                    .aria_disabled_pressable(s.pressable)
                    .on_press(|s: &mut App| s.presses += 1)
                    .on_secondary_press(|s: &mut App, _, _| s.secondary += 1)
                    .a11y_action("extra", "Extra", |s: &mut App, _| s.custom += 1)
                    .child(text("Upgrade")),
            )
            .child(
                text_input(&s.input_edit, TextStyle::new(14.0, 400.0))
                    .key("field")
                    .size(160.0, 28.0)
                    .aria_disabled(true)
                    .aria_disabled_pressable(true)
                    .on_edit(|s: &mut App| &mut s.input_edit),
            )
    }

    let mut rt = Runtime::new(App { pressable: false, ..Default::default() }, view, (320.0, 260.0), Env::new(true, 1.0));
    rt.a11y_activate("test");
    rt.frame(0.0);
    let _ = rt.a11y_update();

    let mut full_mirror = A11yMirror::default();
    let full0: Vec<Value> = rune_json::parse_owned(rt.web_a11y(&mut full_mirror).unwrap()).unwrap().into_array().unwrap();
    let mut mirror = A11yMirror::default();
    assert!(rt.web_a11y_patch(&mut mirror).is_some());
    assert!(rt.web_a11y_patch(&mut mirror).is_none());
    let btn0_item = rt.web_a11y_items().into_iter().find(|it| it.path.ends_with("/btn")).unwrap();
    let field_item = rt.web_a11y_items().into_iter().find(|it| it.path.ends_with("/field")).unwrap();
    assert!(btn0_item.disabled && !btn0_item.disabled_pressable);
    assert!(full0.iter().find(|v| v["p"] == btn0_item.path).unwrap().get("dp").is_none());

    // Without opt-in: AccessKit Click and web a11y_press are both refused.
    let tree0 = rt.accessibility_tree();
    let node0 = ak_node(&tree0, "btn");
    assert!(node0.is_disabled());
    assert!(node0.supports_action(Ak::Focus));
    assert!(!node0.supports_action(Ak::Click));
    assert!(!rt.accessibility_action("btn", Ak::Click, None));
    assert!(!rt.web_a11y_action(&json!({ "kind": "a11y_press", "path": &btn0_item.path })));

    // Toggle aria_disabled_pressable(true): invalidates AccessKit stamp & incremental patch.
    rt.update(|s, _| s.pressable = true);
    rt.frame(DT);
    let update = rt.a11y_update().expect("toggling aria_disabled_pressable must emit an AccessKit update");
    let updated = ak_node(&update, "btn");
    assert!(updated.is_disabled(), "is_disabled() must remain true");
    assert!(updated.supports_action(Ak::Focus));
    assert!(updated.supports_action(Ak::Click), "opted-in control must advertise Action::Click");
    assert!(!updated.supports_action(Ak::Expand), "Expand must stay suppressed");
    assert!(!updated.supports_action(Ak::Collapse), "Collapse must stay suppressed");
    assert!(!updated.supports_action(Ak::ShowContextMenu), "ShowContextMenu must stay suppressed");

    // AccessKit Click succeeds while Expand & ShowContextMenu stay rejected.
    assert!(rt.accessibility_action("btn", Ak::Click, None));
    assert!(!rt.accessibility_action("btn", Ak::Expand, None));
    assert!(!rt.accessibility_action("btn", Ak::ShowContextMenu, None));
    rt.frame(DT);
    assert_eq!(rt.state.presses, 1);
    assert_eq!(rt.state.secondary, 0);
    assert_eq!(rt.state.custom, 0);

    // Web mirror incremental patch emits dp: true and accepts a11y_press for btn (not disabled input).
    let patch_str = rt.web_a11y_patch(&mut mirror).expect("web mirror patch must reflect dp: true");
    let patch: Value = rune_json::parse_owned(patch_str).unwrap();
    let upserts = patch["u"].as_array().unwrap();
    let btn_u = upserts.iter().find(|v| v["p"] == btn0_item.path).expect("btn upsert missing");
    assert_eq!(btn_u["dis"], json!(true));
    assert_eq!(btn_u["dp"], json!(true));

    assert!(rt.web_a11y_action(&json!({ "kind": "a11y_press", "path": &btn0_item.path })));
    assert!(
        !rt.web_a11y_action(&json!({ "kind": "a11y_press", "path": field_item.path })),
        "disabled input without on_press must keep rejecting a11y_press"
    );
    rt.frame(DT);
    assert_eq!(rt.state.presses, 2);
}

#[test]
fn hard_disabled_and_non_pressable_aria_disabled_ancestors_always_block_press() {
    #[derive(Default)]
    struct App {
        blocked: u32,
    }

    fn view(_: &App, _: &mut Cx<App>) -> El {
        col()
            .size(320.0, 260.0)
            .gap(6.0)
            .child(
                row()
                    .key("hard-self")
                    .role("button")
                    .label("Hard self")
                    .size(160.0, 28.0)
                    .focusable(true)
                    .disabled(true)
                    .aria_disabled_pressable(true)
                    .on_press(|s: &mut App| s.blocked += 1)
                    .child(text("Hard self")),
            )
            .child(
                row()
                    .key("hard-anc")
                    .disabled(true)
                    .child(
                        row()
                            .key("in-hard-anc")
                            .role("button")
                            .label("In hard anc")
                            .size(160.0, 28.0)
                            .focusable(true)
                            .aria_disabled(true)
                            .aria_disabled_pressable(true)
                            .on_press(|s: &mut App| s.blocked += 1)
                            .child(text("In hard anc")),
                    ),
            )
            .child(
                row()
                    .key("aria-anc")
                    .aria_disabled(true)
                    .child(
                        row()
                            .key("in-aria-anc")
                            .role("button")
                            .label("In aria anc")
                            .size(160.0, 28.0)
                            .focusable(true)
                            .aria_disabled(true)
                            .aria_disabled_pressable(true)
                            .on_press(|s: &mut App| s.blocked += 1)
                            .child(text("In aria anc")),
                    ),
            )
    }

    let mut rt = Runtime::new(App::default(), view, (320.0, 260.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let tree = rt.accessibility_tree();
    let web_items = rt.web_a11y_items();

    for key in ["hard-self", "in-hard-anc", "in-aria-anc"] {
        let node = ak_node(&tree, key);
        assert!(node.is_disabled(), "{key} must stay disabled");
        assert!(!node.supports_action(Ak::Click), "{key} must not advertise Action::Click");
        assert!(!rt.accessibility_action(key, Ak::Click, None), "{key} must refuse Action::Click");

        let (x, y) = rt.find(key).unwrap();
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.touch(1, TouchPhase::Started, x, y, 0.0);
        rt.touch(1, TouchPhase::Ended, x, y, 0.05);
        rt.frame(DT);

        let item = web_items.iter().find(|it| it.path.ends_with(&format!("/{key}"))).unwrap();
        assert!(!item.disabled_pressable, "{key} must not emit dp: true");
        assert!(!rt.web_a11y_action(&json!({ "kind": "a11y_press", "path": &item.path })));
    }

    // Even when focused under a non-pressable aria_disabled ancestor, Space stays blocked.
    rt.update(|_, tx| tx.focus("in-aria-anc", true));
    rt.frame(0.0);
    send_key(&mut rt, Key::Text(" ".into()));
    send_key(&mut rt, Key::Enter);
    assert_eq!(rt.state.blocked, 0, "hard-disabled and non-pressable aria_disabled ancestors must block all press paths");
}

#[test]
fn disabled_secondary_press_stays_blocked_on_active_descendant_and_modal_repost() {
    #[derive(Default)]
    struct App {
        disabled: bool,
        menu_open: bool,
        active_desc: u32,
        reposted: u32,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut root = col()
            .size(320.0, 140.0)
            .child(
                col()
                    .key("list")
                    .role("listbox")
                    .size(160.0, 40.0)
                    .focusable(true)
                    .active_descendant("opt")
                    .child(
                        el().key("opt")
                            .role("option")
                            .size(160.0, 24.0)
                            .aria_disabled(s.disabled)
                            .on_secondary_press(|s: &mut App, _, _| s.active_desc += 1),
                    ),
            )
            .child(
                text("Copyable")
                    .key("sel")
                    .font(TextStyle::new(14.0, 400.0))
                    .absolute(0.0, 60.0)
                    .size(120.0, 30.0)
                    .selectable(true)
                    .aria_disabled(s.disabled)
                    .on_secondary_press(|s: &mut App, _, _| s.reposted += 1),
            );
        if s.menu_open {
            root = root.child(
                col().key("menu")
                    .role("menu")
                    .absolute(180.0, 0.0)
                    .size(100.0, 60.0)
                    .modal_tx(true, |s: &mut App, tx| {
                        s.menu_open = false;
                        tx.instant();
                    })
                    .modal_secondary_repost(true),
            );
        }
        root
    }

    let mut rt = Runtime::new(
        App { disabled: true, ..App::default() },
        view,
        (320.0, 140.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // 1. ContextMenu key skips disabled active descendant's on_secondary_press, then fires once enabled.
    rt.update(|_, tx| tx.focus("list", true));
    rt.frame(0.0);
    send_key(&mut rt, Key::ContextMenu);
    assert_eq!(rt.state.active_desc, 0, "ContextMenu must not invoke disabled active descendant");

    // 2. Same-frame modal repost onto a disabled selectable node must not invoke its on_secondary_press.
    rt.update(|s, tx| {
        s.menu_open = true;
        tx.instant();
    });
    rt.frame(0.0);
    rt.secondary_down(40.0, 75.0);
    rt.secondary_up(40.0, 75.0);
    rt.frame(0.0);
    assert!(!rt.state.menu_open, "outside secondary press must dismiss modal");
    assert_eq!(rt.state.reposted, 0, "modal repost must not invoke disabled selectable node's on_secondary_press");

    // 3. Re-enabling both nodes restores dispatch for both paths.
    rt.update(|s, tx| {
        s.disabled = false;
        tx.focus("list", true);
        tx.instant();
    });
    rt.frame(0.0);
    send_key(&mut rt, Key::ContextMenu);
    assert_eq!(rt.state.active_desc, 1, "enabled active descendant must receive ContextMenu");

    rt.update(|s, tx| {
        s.menu_open = true;
        tx.instant();
    });
    rt.frame(0.0);
    rt.secondary_down(40.0, 75.0);
    rt.secondary_up(40.0, 75.0);
    rt.frame(0.0);
    assert_eq!(rt.state.reposted, 1, "enabled selectable node must receive modal repost");
}
