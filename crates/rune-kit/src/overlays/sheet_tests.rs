use std::cell::Cell;

use rune::accesskit::{Action as Ak, ActionData};
use rune::{
    Cx, El, Env, Haptic, ImpactStrength, Key, KeyEvent, Mods, Runtime, TouchPhase, col, row, text,
};

use super::{
    Sheet, SheetConfig, SheetDesktopPresentation, SheetDetent, SheetPresentation, SheetState,
    sheet_grabber_key, sheet_key,
};
use crate::{Button, Kit, root};

thread_local! {
    static VIEW_BUILDS: Cell<usize> = const { Cell::new(0) };
}

struct App {
    sheet: SheetState,
    desktop: SheetDesktopPresentation,
    with_trigger: bool,
    show_close_btn: Option<bool>,
    reduced: bool,
    closes: usize,
    detents: Vec<SheetDetent>,
}

impl App {
    fn new(detent: SheetDetent) -> Self {
        let mut sheet = SheetState::new();
        drop(sheet.open_at(detent));
        Self {
            sheet,
            desktop: SheetDesktopPresentation::Dialog,
            with_trigger: false,
            show_close_btn: None,
            reduced: false,
            closes: 0,
            detents: Vec::new(),
        }
    }
}

fn view(s: &App, cx: &mut Cx<App>) -> El {
    VIEW_BUILDS.with(|c| c.set(c.get() + 1));
    if s.reduced {
        cx.reduced_motion(true);
    }
    let k = Kit::neutral(true);
    let mut layer = Vec::new();
    let mut builder = Sheet::new("details", &s.sheet)
        .title("Share document")
        .description("Choose who can view this file")
        .desktop_presentation(s.desktop)
        .child(text("Sheet body content").key("body-copy"))
        .footer(
            row().child(
                Button::new("Done")
                    .on_press(|s: &mut App| drop(s.sheet.close()))
                    .build(&k)
                    .key("done-btn"),
            ),
        )
        .bind(|s: &mut App| &mut s.sheet)
        .on_close(|s: &mut App| s.closes += 1)
        .on_detent(|s: &mut App, d, _| s.detents.push(d));
    if let Some(show) = s.show_close_btn {
        builder = builder.close_button(show);
    }
    let base = if s.with_trigger {
        let trigger = Button::new("Open")
            .on_press(|s: &mut App| drop(s.sheet.open()))
            .build(&k)
            .key("open-trigger");
        let anchored = builder.trigger(trigger).build_with_trigger(&k, cx, &mut layer);
        col().padding(24.0).child(anchored)
    } else {
        builder.build(&k, cx, &mut layer);
        col().padding(24.0).child(text("Background"))
    };
    root(base, layer)
}

fn settle(rt: &mut Runtime<App>) {
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);
}

fn find_a11y<'a>(v: &'a serde_json::Value, key: &str) -> Option<&'a serde_json::Value> {
    if v["key"] == key {
        return Some(v);
    }
    v["children"].as_array()?.iter().find_map(|c| find_a11y(c, key))
}

fn a11y_bounds(v: &serde_json::Value) -> [f32; 4] {
    let b = &v["bounds"];
    if let Some(arr) = b.as_array() {
        [
            arr[0].as_f64().unwrap() as f32,
            arr[1].as_f64().unwrap() as f32,
            arr[2].as_f64().unwrap() as f32,
            arr[3].as_f64().unwrap() as f32,
        ]
    } else {
        let x0 = b["x0"].as_f64().or_else(|| b["x"].as_f64()).unwrap() as f32;
        let y0 = b["y0"].as_f64().or_else(|| b["y"].as_f64()).unwrap() as f32;
        let x1 = b["x1"].as_f64().unwrap_or(f64::from(x0) + b["width"].as_f64().unwrap_or(0.0)) as f32;
        let y1 = b["y1"].as_f64().unwrap_or(f64::from(y0) + b["height"].as_f64().unwrap_or(0.0)) as f32;
        [x0, y0, x1 - x0, y1 - y0]
    }
}

#[test]
fn narrow_viewport_renders_sheet_with_grabber_and_respects_keyboard_inset() {
    let mut rt = Runtime::new(App::new(SheetDetent::Large), view, (390.0, 844.0), Env::new(true, 1.0));
    rt.set_safe_area([59.0, 0.0, 34.0, 0.0]);
    settle(&mut rt);

    let tree = rt.accessibility_json();
    let sheet = find_a11y(&tree, &sheet_key("details")).expect("sheet dialog mounted");
    assert_eq!(sheet["role"], "dialog");
    assert_eq!(sheet["name"], "Share document");
    let grabber = find_a11y(&tree, &sheet_grabber_key("details")).expect("grabber mounted");
    assert_eq!(grabber["role"], "button");

    let [_, y_open, w_open, h_open] = a11y_bounds(sheet);
    assert!((w_open - 390.0).abs() < 1.0);
    // Max height = 844 - 59 - 12 = 773.
    assert!((h_open - 773.0).abs() < 1.5, "got h={h_open}");
    assert!((y_open + h_open - 844.0).abs() < 1.5, "bottom should sit at viewport bottom");

    // Raise software keyboard by 320 pt: sheet bottom rises by 320 pt and top stays below safe_top.
    rt.set_keyboard_inset(320.0);
    settle(&mut rt);
    let tree_kb = rt.accessibility_json();
    let sheet_kb = find_a11y(&tree_kb, &sheet_key("details")).expect("sheet still mounted");
    let [_, y_kb, _, h_kb] = a11y_bounds(sheet_kb);
    assert!((h_kb - 453.0).abs() < 1.5, "expected clamped height ~453, got {h_kb}");
    assert!(y_kb >= 59.0 + 11.0, "sheet top must remain below top safe area + margin, got {y_kb}");
    assert!(
        (y_kb + h_kb - (844.0 - 320.0)).abs() < 1.5,
        "sheet bottom must sit above keyboard inset: y={y_kb}, h={h_kb}"
    );
}

#[test]
fn touch_drag_to_detent_uses_live_only_and_emits_light_haptic() {
    let mut rt = Runtime::new(App::new(SheetDetent::Medium), view, (390.0, 844.0), Env::new(true, 1.0));
    rt.set_safe_area([59.0, 0.0, 34.0, 0.0]);
    settle(&mut rt);
    drop(rt.take_haptics());

    let tree = rt.accessibility_json();
    let [gx, gy, gw, gh] = a11y_bounds(find_a11y(&tree, &sheet_grabber_key("details")).unwrap());
    let cx = gx + gw * 0.5;
    let cy = gy + gh * 0.5;

    VIEW_BUILDS.with(|c| c.set(0));
    rt.touch(1, TouchPhase::Started, cx, cy, 0.0);
    rt.touch(1, TouchPhase::Moved, cx, cy - 80.0, 0.2);
    rt.touch(1, TouchPhase::Moved, cx, cy - 220.0, 0.5);
    let builds_during_drag = VIEW_BUILDS.with(Cell::get);
    assert_eq!(builds_during_drag, 0, "drag moves must run live-only without view rebuilds");

    // Release slowly above midpoint -> snaps to Large.
    rt.touch(1, TouchPhase::Ended, cx, cy - 220.0, 0.9);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.sheet.detent(), SheetDetent::Large);
    assert_eq!(rt.state.detents, vec![SheetDetent::Large]);
    assert_eq!(rt.take_haptics(), vec![Haptic::Impact(ImpactStrength::Light)]);
}

#[test]
fn touch_drag_to_dismiss_closes_sheet_and_calls_on_close() {
    let mut rt = Runtime::new(App::new(SheetDetent::Medium), view, (390.0, 844.0), Env::new(true, 1.0));
    settle(&mut rt);

    let tree = rt.accessibility_json();
    let [gx, gy, gw, gh] = a11y_bounds(find_a11y(&tree, &sheet_grabber_key("details")).unwrap());
    let cx = gx + gw * 0.5;
    let cy = gy + gh * 0.5;

    // Drag down past 35% of 422 pt (147.7 pt) and release.
    rt.touch(1, TouchPhase::Started, cx, cy, 0.0);
    rt.touch(1, TouchPhase::Moved, cx, cy + 200.0, 0.3);
    rt.touch(1, TouchPhase::Ended, cx, cy + 200.0, 0.6);
    settle(&mut rt);

    assert!(!rt.state.sheet.is_open());
    assert_eq!(rt.state.closes, 1);
    let after = rt.accessibility_json();
    assert!(find_a11y(&after, &sheet_key("details")).is_none());
}

#[test]
fn grabber_click_and_custom_a11y_actions_toggle_and_dismiss() {
    let mut rt = Runtime::new(App::new(SheetDetent::Medium), view, (390.0, 844.0), Env::new(true, 1.0));
    settle(&mut rt);
    drop(rt.take_haptics());

    rt.click(&sheet_grabber_key("details"));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.sheet.detent(), SheetDetent::Large);
    assert_eq!(rt.take_haptics(), vec![Haptic::Selection]);

    // Custom a11y actions on grabber expose Collapse + Close while at Large.
    let tree = rt.accessibility_json();
    let grabber = find_a11y(&tree, &sheet_grabber_key("details")).unwrap();
    let actions = grabber["customActions"].as_array().expect("grabber customActions");
    assert_eq!(actions.len(), 2);
    assert_eq!(actions[0]["description"], "Collapse sheet");
    let collapse_id = actions[0]["id"].as_i64().unwrap() as i32;
    assert!(rt.accessibility_action(
        &sheet_grabber_key("details"),
        Ak::CustomAction,
        Some(ActionData::CustomAction(collapse_id)),
    ));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.sheet.detent(), SheetDetent::Medium);
}

#[test]
fn escape_and_scrim_dismiss_respect_dismissible_flag() {
    let mut app = App::new(SheetDetent::Medium);
    app.sheet.set_config(SheetConfig::default().dismissible(false));
    let mut rt = Runtime::new(app, view, (390.0, 844.0), Env::new(true, 1.0));
    settle(&mut rt);

    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert!(rt.state.sheet.is_open(), "non-dismissible sheet must ignore Escape");

    // Scrim tap above sheet (y = 50) also ignored when non-dismissible.
    rt.pointer_down(100.0, 50.0);
    rt.pointer_up(100.0, 50.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.sheet.is_open());

    // Re-enable dismissible -> Escape dismisses.
    rt.update(|s, _| s.sheet.set_config(SheetConfig::default().dismissible(true)));
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    settle(&mut rt);
    assert!(!rt.state.sheet.is_open());
    assert_eq!(rt.state.closes, 1);
}

#[test]
fn desktop_width_defaults_to_dialog_even_when_trigger_is_present() {
    let mut app = App::new(SheetDetent::Medium);
    app.with_trigger = true;
    // Note: default desktop presentation is explicitly Dialog (no automatic Popover switch).
    let mut rt = Runtime::new(app, view, (1024.0, 768.0), Env::new(true, 1.0));
    settle(&mut rt);

    let tree = rt.accessibility_json();
    assert!(find_a11y(&tree, &sheet_key("details")).is_none(), "narrow sheet key must not mount");
    assert!(find_a11y(&tree, "details-dialog").is_some(), "desktop default must mount Dialog");

    // Escape closes the desktop Dialog and invokes on_close.
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    settle(&mut rt);
    assert!(!rt.state.sheet.is_open());
    assert_eq!(rt.state.closes, 1);
}

#[test]
fn explicit_desktop_popover_and_sheet_presentations_work() {
    // Popover with trigger.
    let mut app = App::new(SheetDetent::Medium);
    app.desktop = SheetDesktopPresentation::Popover;
    app.with_trigger = true;
    let mut rt = Runtime::new(app, view, (1024.0, 768.0), Env::new(true, 1.0));
    settle(&mut rt);

    let tree = rt.accessibility_json();
    assert!(find_a11y(&tree, &sheet_key("details")).is_none());
    assert!(find_a11y(&tree, "details-content").is_some(), "explicit Popover mounts popover content");

    // Outside click dismisses the non-modal desktop Popover and invokes on_close.
    rt.pointer_down(900.0, 700.0);
    rt.pointer_up(900.0, 700.0);
    settle(&mut rt);
    assert!(!rt.state.sheet.is_open());
    assert_eq!(rt.state.closes, 1);

    // Popover WITHOUT trigger gracefully falls back to Dialog so overlay is never dropped.
    let state = SheetState::new();
    let builder = Sheet::new("no-trig", &state).desktop_presentation(SheetDesktopPresentation::Popover);
    assert_eq!(builder.resolved_presentation(1024.0), SheetPresentation::Dialog);

    // Explicit Sheet keeps bottom sheet on desktop width + Reduce Motion settles cleanly.
    let mut app2 = App::new(SheetDetent::Medium);
    app2.desktop = SheetDesktopPresentation::Sheet;
    app2.reduced = true;
    let mut rt2 = Runtime::new(app2, view, (1024.0, 768.0), Env::new(true, 1.0));
    settle(&mut rt2);
    let tree2 = rt2.accessibility_json();
    assert!(find_a11y(&tree2, &sheet_key("details")).is_some());
}