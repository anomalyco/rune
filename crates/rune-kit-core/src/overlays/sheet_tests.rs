use std::cell::Cell;

use rune::a11y::{Action as Ak, ActionData};
use rune::{
    Cx, Direction, El, Env, Haptic, ImpactStrength, Key, KeyEvent, Mods, Runtime, TouchPhase, col,
    el, row, text,
};

use super::{
    Sheet, SheetConfig, SheetDesktopPresentation, SheetDetent, SheetPresentation, SheetState,
    sheet_grabber_key, sheet_key,
};
use crate::{Button, Kit, root};

thread_local! {
    pub(super) static VIEW_BUILDS: Cell<usize> = const { Cell::new(0) };
}

pub(super) struct App {
    pub(super) sheet: SheetState,
    desktop: SheetDesktopPresentation,
    with_trigger: bool,
    show_close_btn: Option<bool>,
    reduced: bool,
    pub(super) closes: usize,
    detents: Vec<SheetDetent>,
}

impl App {
    pub(super) fn new(detent: SheetDetent) -> Self {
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

pub(super) fn view(s: &App, cx: &mut Cx<App>) -> El {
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

pub(super) fn settle(rt: &mut Runtime<App>) {
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);
}

fn find_a11y<'a>(v: &'a rune::rune_json::Value, key: &str) -> Option<&'a rune::rune_json::Value> {
    if v["key"] == key {
        return Some(v);
    }
    v["children"].as_array()?.iter().find_map(|c| find_a11y(c, key))
}

fn a11y_bounds(v: &rune::rune_json::Value) -> [f32; 4] {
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

fn elem<S: 'static>(rt: &Runtime<S>, key: &str) -> rune::ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element key {key:?}"))
}

pub(super) fn assert_near(actual: f32, expected: f32, msg: &str) {
    assert!((actual - expected).abs() < 0.5, "{msg}: expected {expected}, got {actual}");
}

#[test]
fn desktop_dialog_presentation_pads_body_matching_sheet_and_respects_custom_padding() {
    struct PadApp {
        sheet: SheetState,
        with_header: bool,
        with_footer: bool,
        padding: Option<f32>,
    }

    fn pad_view(s: &PadApp, cx: &mut Cx<PadApp>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let mut builder = Sheet::new("pad", &s.sheet)
            .reduced_motion(true)
            .child(el().key("pad-content").w_full().h(40.0))
            .bind(|s: &mut PadApp| &mut s.sheet);
        if s.with_header {
            builder = builder.title("Details").description("Summary text");
        } else {
            builder = builder.close_button(false);
        }
        if s.with_footer {
            builder = builder.footer(
                row().child(Button::new("OK").on_press(|_: &mut PadApp| {}).build(&k).key("pad-ok")),
            );
        }
        if let Some(p) = s.padding {
            builder = builder.padding(p);
        }
        builder.build(&k, cx, &mut layer);
        root(col().w_full().h_full(), layer)
    }

    let mount = |with_header: bool, with_footer: bool, padding: Option<f32>, size: (f32, f32)| {
        let mut sheet = SheetState::new();
        drop(sheet.open_at(SheetDetent::Medium));
        let mut rt = Runtime::new(
            PadApp { sheet, with_header, with_footer, padding },
            pad_view,
            size,
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.settle_all();
        rt.frame(1.0 / 60.0);
        rt
    };

    // Default padding (16 pt) at >= 640 pt (including iPhone landscape 844x390) with header and
    // no footer matches narrow Sheet horizontal and bottom padding without doubling the gap under
    // the header.
    let rt_narrow = mount(true, false, None, (390.0, 844.0));
    let narrow_body = elem(&rt_narrow, "body");
    assert_eq!(narrow_body.inset[0], 16.0);
    assert_eq!(narrow_body.inset[2], 16.0);
    assert_eq!(narrow_body.inset[3], 16.0);

    for size in [(640.0, 480.0), (844.0, 390.0)] {
        let rt = mount(true, false, None, size);
        let panel = elem(&rt, "pad-dialog");
        let header = elem(&rt, "header");
        let body = elem(&rt, "body");
        let content = elem(&rt, "pad-content");
        assert_eq!(
            body.inset,
            [16.0, 0.0, 16.0, 16.0],
            "size={size:?} header omits top pad [l, t, r, b]"
        );
        assert_eq!(body.inset[0], narrow_body.inset[0], "left padding matches sheet");
        assert_eq!(body.inset[2], narrow_body.inset[2], "right padding matches sheet");
        assert_eq!(body.inset[3], narrow_body.inset[3], "bottom padding matches sheet");
        assert_near(content.rect[0], panel.rect[0] + 16.0, "left edge padded by 16 pt");
        assert_near(content.rect[2], panel.rect[2] - 32.0, "right edge padded by 16 pt");
        assert_near(content.rect[1], header.rect[1] + header.rect[3], "no doubled gap under header");
        assert_near(
            panel.rect[1] + panel.rect[3] - (content.rect[1] + content.rect[3]),
            16.0,
            "bottom edge padded by 16 pt",
        );
    }

    // Header + footer: bottom padding separates body content from the footer divider.
    let rt_footer = mount(true, true, None, (844.0, 390.0));
    let f_body = elem(&rt_footer, "body");
    let f_content = elem(&rt_footer, "pad-content");
    let footer = elem(&rt_footer, "footer");
    assert_eq!(f_body.inset, [16.0, 0.0, 16.0, 16.0]);
    assert_near(
        footer.rect[1] - (f_content.rect[1] + f_content.rect[3]),
        16.0,
        "bottom pad above footer",
    );

    // Header omitted (no title, description, or close button): pads all four sides.
    let rt_no_hdr = mount(false, false, None, (844.0, 390.0));
    assert!(rt_no_hdr.elements().iter().all(|e| e.key.as_deref() != Some("header")));
    let nh_panel = elem(&rt_no_hdr, "pad-dialog");
    let nh_body = elem(&rt_no_hdr, "body");
    let nh_content = elem(&rt_no_hdr, "pad-content");
    assert_eq!(nh_body.inset, [16.0; 4], "headerless dialog pads all four sides");
    assert_near(nh_content.rect[1], nh_panel.rect[1] + 16.0, "top padded when header omitted");
    assert_near(nh_panel.rect[3], 40.0 + 32.0, "panel height includes top and bottom padding");

    // Custom padding (24 pt) with and without header.
    let rt_custom = mount(true, false, Some(24.0), (844.0, 390.0));
    let c_panel = elem(&rt_custom, "pad-dialog");
    let c_body = elem(&rt_custom, "body");
    let c_content = elem(&rt_custom, "pad-content");
    assert_eq!(c_body.inset, [24.0, 0.0, 24.0, 24.0]);
    assert_near(c_content.rect[0], c_panel.rect[0] + 24.0, "custom left pad");
    assert_near(c_content.rect[2], c_panel.rect[2] - 48.0, "custom right pad");
    assert_near(
        c_panel.rect[1] + c_panel.rect[3] - (c_content.rect[1] + c_content.rect[3]),
        24.0,
        "custom bottom pad",
    );

    let rt_custom_no_hdr = mount(false, false, Some(24.0), (844.0, 390.0));
    assert_eq!(elem(&rt_custom_no_hdr, "body").inset, [24.0; 4]);

    // Zero padding opts out cleanly to edge-to-edge body layout (with and without header).
    let rt_zero = mount(true, false, Some(0.0), (844.0, 390.0));
    let z_panel = elem(&rt_zero, "pad-dialog");
    let z_body = elem(&rt_zero, "body");
    let z_content = elem(&rt_zero, "pad-content");
    assert_eq!(z_body.inset, [0.0; 4]);
    assert_near(z_content.rect[0], z_panel.rect[0], "zero padding starts at panel left edge");
    assert_near(z_content.rect[2], z_panel.rect[2], "zero padding spans full panel width");
    assert_near(
        z_panel.rect[1] + z_panel.rect[3] - (z_content.rect[1] + z_content.rect[3]),
        0.0,
        "zero padding sits on panel bottom edge",
    );

    let rt_zero_no_hdr = mount(false, false, Some(0.0), (844.0, 390.0));
    assert_eq!(elem(&rt_zero_no_hdr, "body").inset, [0.0; 4]);
    assert_near(
        elem(&rt_zero_no_hdr, "pad-dialog").rect[3],
        40.0,
        "zero padding headerless height",
    );
}

#[test]
fn landscape_sheet_insets_content_for_horizontal_safe_area() {
    struct SafeApp {
        sheet: SheetState,
        with_header: bool,
        with_footer: bool,
        padding: Option<f32>,
    }

    fn safe_view(s: &SafeApp, cx: &mut Cx<SafeApp>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let mut builder = Sheet::new("land", &s.sheet)
            .desktop_presentation(SheetDesktopPresentation::Sheet)
            .reduced_motion(true)
            .child(el().key("body-fill").w_full().h(32.0))
            .bind(|s: &mut SafeApp| &mut s.sheet);
        if s.with_header {
            builder = builder
                .title("Share document")
                .description("Choose who can view this file")
                .close_button(true);
        }
        if s.with_footer {
            builder = builder.footer(
                row().child(Button::new("Done").on_press(|_: &mut SafeApp| {}).build(&k).key("done-btn")),
            );
        }
        if let Some(p) = s.padding {
            builder = builder.padding(p);
        }
        builder.build(&k, cx, &mut layer);
        root(col().w_full().h_full(), layer)
    }

    let step = |rt: &mut Runtime<SafeApp>| {
        rt.frame(0.0);
        rt.settle_all();
        rt.frame(1.0 / 60.0);
    };
    let mount = |with_header: bool, with_footer: bool, padding: Option<f32>, safe: [f32; 4]| {
        let mut sheet = SheetState::new();
        drop(sheet.open_at(SheetDetent::Large));
        let mut rt = Runtime::new(
            SafeApp { sheet, with_header, with_footer, padding },
            safe_view,
            (844.0, 390.0),
            Env::new(true, 1.0),
        );
        rt.set_safe_area(safe);
        step(&mut rt);
        rt
    };
    let assert_full_width = |rt: &Runtime<SafeApp>| {
        let panel = elem(rt, &sheet_key("land"));
        let grabber = elem(rt, &sheet_grabber_key("land"));
        let pill = elem(rt, "pill");
        assert_near(panel.rect[0], 0.0, "panel starts at left viewport edge");
        assert_near(panel.rect[2], 844.0, "panel spans full viewport width");
        assert_near(grabber.rect[0], 0.0, "grabber starts at left viewport edge");
        assert_near(grabber.rect[2], 844.0, "grabber spans full viewport width");
        assert_near(pill.rect[0] + pill.rect[2] * 0.5, 422.0, "grabber pill stays centered");
    };
    let assert_within = |r: [f32; 4], safe_left: f32, safe_right: f32, label: &str| {
        assert!(r[0] >= safe_left, "{label} left {} intrudes into safe_left {safe_left}", r[0]);
        assert!(
            r[0] + r[2] <= 844.0 - safe_right,
            "{label} right {} intrudes into safe_right {safe_right}",
            r[0] + r[2]
        );
    };

    // Asymmetric landscape safe area (notch on left): [top, right, bottom, left].
    let mut rt = mount(true, true, None, [0.0, 18.0, 21.0, 59.0]);
    assert_full_width(&rt);
    assert_eq!(elem(&rt, "header").inset, [75.0, 4.0, 34.0, 8.0]);
    assert_eq!(elem(&rt, "body").inset, [75.0, 4.0, 34.0, 16.0]);
    assert_eq!(elem(&rt, "footer").inset, [75.0, 12.0, 34.0, 33.0]);
    let fill = elem(&rt, "body-fill");
    assert_near(fill.rect[0], 75.0, "body child left inset");
    assert_near(fill.rect[0] + fill.rect[2], 844.0 - 34.0, "body child right inset");
    assert_within(fill.rect, 59.0, 18.0, "body-fill");
    assert_within(elem(&rt, "close").rect, 59.0, 18.0, "close");
    assert_within(elem(&rt, "done-btn").rect, 59.0, 18.0, "done-btn");

    // Rotate 180 deg so notch moves to the right edge.
    rt.set_safe_area([0.0, 59.0, 21.0, 18.0]);
    step(&mut rt);
    assert_full_width(&rt);
    assert_eq!(elem(&rt, "header").inset, [34.0, 4.0, 75.0, 8.0]);
    assert_eq!(elem(&rt, "body").inset, [34.0, 4.0, 75.0, 16.0]);
    assert_eq!(elem(&rt, "footer").inset, [34.0, 12.0, 75.0, 33.0]);
    let fill_rot = elem(&rt, "body-fill");
    assert_near(fill_rot.rect[0], 34.0, "rotated body child left inset");
    assert_near(fill_rot.rect[0] + fill_rot.rect[2], 844.0 - 75.0, "rotated body child right inset");
    assert_within(fill_rot.rect, 18.0, 59.0, "rotated body-fill");
    assert_within(elem(&rt, "close").rect, 18.0, 59.0, "rotated close");
    assert_within(elem(&rt, "done-btn").rect, 18.0, 59.0, "rotated done-btn");

    // Custom padding (24 pt) without header or footer combines padding with horizontal + bottom insets.
    let rt_bare = mount(false, false, Some(24.0), [0.0, 18.0, 21.0, 59.0]);
    assert!(rt_bare.elements().iter().all(|e| e.key.as_deref() != Some("header") && e.key.as_deref() != Some("footer")));
    assert_full_width(&rt_bare);
    assert_eq!(elem(&rt_bare, "body").inset, [83.0, 4.0, 42.0, 45.0]);
    let bare_fill = elem(&rt_bare, "body-fill");
    assert_near(bare_fill.rect[0], 83.0, "custom padded body child left");
    assert_near(bare_fill.rect[0] + bare_fill.rect[2], 844.0 - 42.0, "custom padded body child right");
}

#[test]
fn landscape_sheet_preserves_physical_safe_area_insets_in_rtl() {
    struct RtlSafeApp {
        sheet: SheetState,
        rtl: bool,
    }

    fn rtl_safe_view(s: &RtlSafeApp, cx: &mut Cx<RtlSafeApp>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        Sheet::new("land-rtl", &s.sheet)
            .desktop_presentation(SheetDesktopPresentation::Sheet)
            .reduced_motion(true)
            .title("Share document")
            .description("Choose who can view this file")
            .close_button(true)
            .child(el().key("body-fill").w_full().h(32.0))
            .footer(
                row().child(
                    Button::new("Done").on_press(|_: &mut RtlSafeApp| {}).build(&k).key("done-btn"),
                ),
            )
            .bind(|s: &mut RtlSafeApp| &mut s.sheet)
            .build(&k, cx, &mut layer);
        let tree = root(col().w_full().h_full(), layer);
        if s.rtl { tree.dir(Direction::Rtl) } else { tree }
    }

    let step = |rt: &mut Runtime<RtlSafeApp>| {
        rt.frame(0.0);
        rt.settle_all();
        rt.frame(1.0 / 60.0);
    };
    let assert_within = |r: [f32; 4], safe_left: f32, safe_right: f32, label: &str| {
        assert!(
            r[0] > safe_left,
            "{label} left {} does not stay strictly inside safe_left {safe_left}",
            r[0]
        );
        assert!(
            r[0] + r[2] < 844.0 - safe_right,
            "{label} right {} does not stay strictly inside safe_right {safe_right}",
            r[0] + r[2]
        );
    };
    let assert_rtl_left_notch = |rt: &Runtime<RtlSafeApp>| {
        let panel = elem(rt, &sheet_key("land-rtl"));
        let grabber = elem(rt, &sheet_grabber_key("land-rtl"));
        let pill = elem(rt, "pill");
        assert_near(panel.rect[0], 0.0, "panel starts at left viewport edge");
        assert_near(panel.rect[2], 844.0, "panel spans full viewport width");
        assert_near(grabber.rect[0], 0.0, "grabber starts at left viewport edge");
        assert_near(grabber.rect[2], 844.0, "grabber spans full viewport width");
        assert_near(pill.rect[0] + pill.rect[2] * 0.5, 422.0, "grabber pill stays centered");
        assert_eq!(elem(rt, "header").inset, [75.0, 4.0, 34.0, 8.0]);
        assert_eq!(elem(rt, "body").inset, [75.0, 4.0, 34.0, 16.0]);
        assert_eq!(elem(rt, "footer").inset, [75.0, 12.0, 34.0, 33.0]);
        let fill = elem(rt, "body-fill");
        assert_near(fill.rect[0], 75.0, "RTL body child physical left inset");
        assert_near(fill.rect[0] + fill.rect[2], 844.0 - 34.0, "RTL body child physical right inset");
        assert_within(fill.rect, 59.0, 18.0, "RTL body-fill");
        let close = elem(rt, "close");
        let done = elem(rt, "done-btn");
        assert_within(close.rect, 59.0, 18.0, "RTL close");
        assert_within(done.rect, 59.0, 18.0, "RTL done-btn");
        assert!(close.rect[0] < 422.0, "RTL close button stays mirrored to physical left: {:?}", close.rect);
        assert!(done.rect[0] < 422.0, "RTL done button stays mirrored to physical left: {:?}", done.rect);
    };

    let mut sheet = SheetState::new();
    drop(sheet.open_at(SheetDetent::Large));
    let mut rt = Runtime::new(
        RtlSafeApp { sheet, rtl: true },
        rtl_safe_view,
        (844.0, 390.0),
        Env::new(true, 1.0),
    );
    // Asymmetric landscape safe area (notch on physical left): [top, right, bottom, left].
    rt.set_safe_area([0.0, 18.0, 21.0, 59.0]);
    rt.frame(0.0);
    assert_rtl_left_notch(&rt);
    step(&mut rt);
    assert_rtl_left_notch(&rt);

    // Rotate 180 deg in RTL so the 59 pt notch moves to the physical right edge.
    rt.set_safe_area([0.0, 59.0, 21.0, 18.0]);
    step(&mut rt);
    assert_eq!(elem(&rt, "header").inset, [34.0, 4.0, 75.0, 8.0]);
    assert_eq!(elem(&rt, "body").inset, [34.0, 4.0, 75.0, 16.0]);
    assert_eq!(elem(&rt, "footer").inset, [34.0, 12.0, 75.0, 33.0]);
    let fill_rot = elem(&rt, "body-fill");
    assert_near(fill_rot.rect[0], 34.0, "rotated RTL body child physical left inset");
    assert_near(fill_rot.rect[0] + fill_rot.rect[2], 844.0 - 75.0, "rotated RTL body child physical right inset");
    assert_within(fill_rot.rect, 18.0, 59.0, "rotated RTL body-fill");
    assert_within(elem(&rt, "close").rect, 18.0, 59.0, "rotated RTL close");
    assert_within(elem(&rt, "done-btn").rect, 18.0, 59.0, "rotated RTL done-btn");

    // Flipping direction back to LTR without changing safe_area keeps the same physical insets.
    rt.update(|s, _| s.rtl = false);
    rt.frame(1.0 / 60.0);
    assert_eq!(elem(&rt, "header").inset, [34.0, 4.0, 75.0, 8.0]);
    assert_eq!(elem(&rt, "body").inset, [34.0, 4.0, 75.0, 16.0]);
    assert_eq!(elem(&rt, "footer").inset, [34.0, 12.0, 75.0, 33.0]);
    assert!(elem(&rt, "close").rect[0] > 422.0, "LTR close button returns to physical right");
}

#[test]
fn desktop_popover_forwards_focus_return_and_omits_close_when_non_dismissible() {
    struct PopApp {
        sheet: SheetState,
        close_button: Option<bool>,
        closes: usize,
    }

    fn pop_view(s: &PopApp, cx: &mut Cx<PopApp>) -> El {
        let mut k = Kit::neutral(true);
        k.popover_escape = true;
        let mut layer = Vec::new();
        let ret_btn = Button::new("Return target")
            .on_press(|_: &mut PopApp| {})
            .build(&k)
            .key("custom-return");
        let mut builder = Sheet::new("pop", &s.sheet)
            .title("Details")
            .description("Info")
            .desktop_presentation(SheetDesktopPresentation::Popover)
            .focus_return("custom-return")
            .trigger(Button::new("Open").on_press(|_: &mut PopApp| {}).build(&k).key("open-btn"))
            .child(Button::new("Inside").on_press(|_: &mut PopApp| {}).build(&k).key("inside-btn"))
            .bind(|s: &mut PopApp| &mut s.sheet)
            .on_close(|s: &mut PopApp| s.closes += 1);
        if let Some(show) = s.close_button {
            builder = builder.close_button(show);
        }
        let anchored = builder.build_with_trigger(&k, cx, &mut layer);
        root(col().size(1024.0, 768.0).padding(24.0).gap(12.0).child(ret_btn).child(anchored), layer)
    }

    let step = |rt: &mut Runtime<PopApp>| {
        rt.frame(0.0);
        rt.settle_all();
        rt.frame(1.0 / 60.0);
    };
    let has_key = |rt: &Runtime<PopApp>, key: &str| {
        rt.elements().into_iter().any(|e| e.key.as_deref() == Some(key) && !e.exiting)
    };

    let mut sheet = SheetState::new();
    drop(sheet.open_at(SheetDetent::Medium));
    let mut rt = Runtime::new(PopApp { sheet, close_button: None, closes: 0 }, pop_view, (1024.0, 768.0), Env::new(true, 1.0));
    rt.set_full_keyboard_access(true);
    rt.window_focus(true);
    step(&mut rt);
    assert!(has_key(&rt, "close"), "dismissible popover mounts close button by default");
    assert_eq!(find_a11y(&rt.accessibility_json(), "pop-content").unwrap()["name"], "Details");

    rt.update(|_, tx| tx.focus("inside-btn", true));
    step(&mut rt);
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    step(&mut rt);
    assert!(!rt.state.sheet.is_open());
    assert_eq!(rt.state.closes, 1);
    assert_eq!(rt.presented_focus_key(), Some("custom-return"));

    rt.update(|s, _| {
        s.sheet.set_config(SheetConfig::default().dismissible(false));
        drop(s.sheet.open_at(SheetDetent::Medium));
    });
    step(&mut rt);
    assert!(!has_key(&rt, "close"), "non-dismissible popover must omit close button");
    assert!(has_key(&rt, "header") && has_key(&rt, "title") && has_key(&rt, "description"));
    assert!(
        elem(&rt, "title").rect[1] < elem(&rt, "description").rect[1],
        "non-dismissible popover must render title above description",
    );
    assert_eq!(find_a11y(&rt.accessibility_json(), "pop-content").unwrap()["name"], "Details");

    rt.update(|s, _| {
        s.sheet.set_config(SheetConfig::default().dismissible(true));
        s.close_button = Some(false);
    });
    step(&mut rt);
    assert!(!has_key(&rt, "close"), "close_button(false) popover must omit close button");
    assert!(has_key(&rt, "title") && has_key(&rt, "description"));
    assert!(
        elem(&rt, "title").rect[1] < elem(&rt, "description").rect[1],
        "close_button(false) popover must render title above description",
    );
}

#[test]
fn sheet_map_rest_prunes_unmounted_retains_dragging_and_isolates_runtimes() {
    use std::cell::{OnceCell, RefCell};
    use std::rc::Rc;

    struct MapApp {
        sheet: SheetState,
        mount: bool,
        extra: usize,
        map: OnceCell<Rc<RefCell<super::SheetMap>>>,
    }

    fn map_view(s: &MapApp, cx: &mut Cx<MapApp>) -> El {
        s.map.get_or_init(super::sheet_map);
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        if s.mount {
            Sheet::new("s-keep", &s.sheet).build(&k, cx, &mut layer);
        }
        for i in 0..s.extra {
            Sheet::new(format!("s-tmp-{i}"), &s.sheet).build(&k, cx, &mut layer);
        }
        root(col().w_full().h_full(), layer)
    }

    let make = || {
        let mut rt = Runtime::new(
            MapApp { sheet: SheetState::new(), mount: true, extra: 0, map: OnceCell::new() },
            map_view,
            (400.0, 600.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        let map = rt.state.map.get().expect("sheet map slot").clone();
        (rt, map)
    };

    let (mut rt_a, map_a) = make();
    let (mut rt_b, map_b) = make();
    assert!(!Rc::ptr_eq(&map_a, &map_b));

    rt_a.rest();
    assert!(map_a.borrow().0.contains_key("s-keep"), "mounted sheet survives rest");

    map_a.borrow().0["s-keep"].drag_active.set(true);
    rt_a.update(|s, _| s.mount = false);
    rt_a.frame(0.0);
    rt_a.rest();
    assert!(map_a.borrow().0.contains_key("s-keep"), "dragging sheet survives rest");

    map_a.borrow().0["s-keep"].drag_active.set(false);
    rt_a.rest();
    assert!(map_a.borrow().0.is_empty());
    assert_eq!(map_a.borrow().0.capacity(), 0);
    assert!(map_b.borrow().0.contains_key("s-keep"), "resting rt_a must not clear sibling rt_b");

    rt_a.update(|s, _| {
        s.mount = true;
        s.extra = 40;
    });
    rt_a.frame(0.0);
    let peak = map_a.borrow().0.capacity();
    rt_a.update(|s, _| s.extra = 0);
    rt_a.frame(0.0);
    rt_a.rest();
    assert_eq!(map_a.borrow().0.len(), 1);
    assert!(map_a.borrow().0.capacity() < peak, "rest must shrink excess sheet map capacity");
}

#[test]
fn sheet_snap_back_preserves_release_velocity_across_immediate_rebuild() {
    let make_rt = || {
        let mut app = App::new(SheetDetent::Medium);
        app.sheet.set_config(SheetConfig::default().dismissible(false));
        let mut rt = Runtime::new(app, view, (390.0, 844.0), Env::new(true, 1.0));
        settle(&mut rt);
        rt
    };

    let mut rt_fast = make_rt();
    let mut rt_slow = make_rt();
    let tree = rt_fast.accessibility_json();
    let [gx, gy, gw, gh] = a11y_bounds(find_a11y(&tree, &sheet_grabber_key("details")).unwrap());
    let (cx, cy) = (gx + gw * 0.5, gy + gh * 0.5);
    let y_rest = rt_fast.presented(&sheet_key("details")).expect("sheet presented").0[1];

    // Fast downward release from dy = +60 pt (snaps back because dismissible is false).
    rt_fast.pointer_down(cx, cy);
    rt_fast.frame(1.0 / 60.0);
    rt_fast.pointer_move(cx, cy + 20.0);
    rt_fast.frame(1.0 / 60.0);
    rt_fast.pointer_move(cx, cy + 60.0);
    rt_fast.frame(1.0 / 60.0);
    let y_held = rt_fast.presented(&sheet_key("details")).expect("sheet held").0[1];
    assert!(y_held > y_rest + 1.0, "dragging down must displace sheet");
    rt_fast.pointer_up(cx, cy + 60.0);
    rt_fast.frame(0.0);
    assert!(
        rt_fast.state.sheet.last_release_velocity() > 500.0,
        "expected fast downward release velocity, got {}",
        rt_fast.state.sheet.last_release_velocity()
    );
    assert!(rt_fast.state.sheet.is_open());
    rt_fast.frame(1.0 / 60.0);
    let y_fast = rt_fast.presented(&sheet_key("details")).expect("sheet fast").0[1];

    // Zero-velocity release from the exact same dy = +60 pt (held past STALE_VELOCITY_DT).
    rt_slow.pointer_down(cx, cy);
    rt_slow.frame(1.0 / 60.0);
    rt_slow.pointer_move(cx, cy + 60.0);
    rt_slow.frame(1.0 / 60.0);
    for _ in 0..10 {
        rt_slow.frame(0.02);
    }
    rt_slow.pointer_up(cx, cy + 60.0);
    rt_slow.frame(0.0);
    assert_eq!(rt_slow.state.sheet.last_release_velocity(), 0.0);
    assert!(rt_slow.state.sheet.is_open());
    rt_slow.frame(1.0 / 60.0);
    let y_slow = rt_slow.presented(&sheet_key("details")).expect("sheet slow").0[1];

    assert!(
        y_fast > y_slow + 1.0,
        "fast downward release velocity must carry spring further down than zero-velocity release (fast={y_fast}, slow={y_slow})"
    );

    settle(&mut rt_fast);
    settle(&mut rt_slow);
    assert_near(rt_fast.presented(&sheet_key("details")).unwrap().0[1], y_rest, "fast settles to rest");
    assert_near(rt_slow.presented(&sheet_key("details")).unwrap().0[1], y_rest, "slow settles to rest");
}

#[test]
fn sheet_latches_keyboard_inset_only_while_open_as_sheet() {
    let mut app = App::new(SheetDetent::Medium);
    app.sheet = SheetState::new();
    app.with_trigger = true;
    let mut rt = Runtime::new(app, view, (390.0, 844.0), Env::new(true, 1.0));
    settle(&mut rt);
    assert!(!rt.state.sheet.is_open());
    assert!(!rt.core().keyboard_inset_read(), "closed sheet must not latch keyboard_inset_read");
    assert!(!rt.core().app_handles_keyboard());

    // Opening on a narrow viewport renders SheetPresentation::Sheet and latches.
    rt.update(|s, _| drop(s.sheet.open_at(SheetDetent::Medium)));
    settle(&mut rt);
    assert!(rt.core().keyboard_inset_read(), "open mobile sheet must latch keyboard_inset_read");
    assert!(rt.core().app_handles_keyboard());

    // Closing releases the latch on the next commit.
    rt.update(|s, _| drop(s.sheet.close()));
    settle(&mut rt);
    assert!(!rt.core().keyboard_inset_read(), "closing sheet must release keyboard_inset_read");
    assert!(!rt.core().app_handles_keyboard());

    // Open desktop Dialog presentation does not read keyboard_inset.
    rt.set_viewport((1280.0, 800.0), 1.0);
    rt.update(|s, _| {
        s.desktop = SheetDesktopPresentation::Dialog;
        drop(s.sheet.open_at(SheetDetent::Medium));
    });
    settle(&mut rt);
    assert!(!rt.core().keyboard_inset_read(), "open desktop dialog must not latch keyboard_inset_read");
    assert!(!rt.core().app_handles_keyboard());

    // Open desktop Popover presentation does not read keyboard_inset either.
    rt.update(|s, _| s.desktop = SheetDesktopPresentation::Popover);
    settle(&mut rt);
    assert!(!rt.core().keyboard_inset_read(), "open desktop popover must not latch keyboard_inset_read");

    // Narrowing back to Sheet presentation while open latches again.
    rt.set_viewport((390.0, 844.0), 1.0);
    settle(&mut rt);
    assert!(rt.core().keyboard_inset_read());
    assert!(rt.core().app_handles_keyboard());
}
