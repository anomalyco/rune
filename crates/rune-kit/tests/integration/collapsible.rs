//! Collapsible header options: an always-visible arrow at the row's end with its own size,
//! leading and custom title slots inside the trigger, trailing controls beside the trigger that
//! press without toggling the section, and compact [`ControlSize`] header sizing.

use std::f32::consts::FRAC_PI_2;

use rune::{Cx, Direction, El, Env, Key, KeyEvent, Mods, PaintCommand, Runtime, col, el, icon, row, text};
use rune_kit::{Button, ButtonMetrics, BySize, Collapsible, ControlSize, Kit};

#[derive(Default)]
struct App {
    open: bool,
    toggles: u32,
    resets: u32,
}

fn view(s: &App, _: &mut Cx<App>) -> El {
    let k = Kit::neutral(true);
    col().child(Collapsible::new("Plain", false).build(&k).key("plain")).child(
        Collapsible::new("Transform", s.open)
            .arrow_always()
            .arrow_end()
            .arrow_size(18.0)
            .trailing(Button::new("Reset").on_press(|s: &mut App| s.resets += 1).build(&k).key("reset"))
            .on_toggle(|s: &mut App| {
                s.open = !s.open;
                s.toggles += 1;
            })
            .build(&k)
            .key("tf"),
    )
}

#[test]
fn arrow_stays_visible_at_the_end_and_trailing_controls_press_on_their_own() {
    let mut rt = Runtime::new(App::default(), view, (400.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);
    let els = rt.elements();
    let find = |suffix: &str| els.iter().find(|e| e.path.ends_with(suffix)).unwrap_or_else(|| panic!("no {suffix}"));

    // Defaults are unchanged: a closed, unhovered arrow is hidden right after the title.
    let plain_arrow = find("/plain/trigger/#0/arrow");
    assert_eq!(plain_arrow.opacity, 0.0);
    assert_eq!((plain_arrow.rect[2], plain_arrow.rect[3]), (24.0, 24.0));
    assert!(
        plain_arrow.rect[0] < find("/plain/trigger/#0/title").rect[0] + find("/plain/trigger/#0/title").rect[2] + 16.0
    );

    // The options: visible while closed, at the trigger's end, before the trailing control.
    let trigger = find("/tf/header/trigger").rect;
    let arrow = find("/tf/header/trigger/#0/arrow");
    let reset = find("/tf/header/trailing/reset").rect;
    assert_eq!(arrow.opacity, 1.0);
    assert!(
        (arrow.rect[0] + arrow.rect[2] - (trigger[0] + trigger[2])).abs() < 0.5,
        "arrow at the trigger's end: {:?} in {trigger:?}",
        arrow.rect
    );
    assert!(reset[0] >= trigger[0] + trigger[2], "trailing sits after the trigger: {reset:?} vs {trigger:?}");
    assert!((reset[0] + reset[2] - 400.0).abs() < 0.5, "trailing ends the row: {reset:?}");
    assert_eq!(arrow.rect[3], 24.0, "an 18 pt arrow keeps the 24 pt box");
    assert_eq!(find("/tf/header/trigger/#0/arrow/#0").rect[3], 18.0, "the icon takes arrow_size");
    drop(els);

    // Pressing the trailing control does not toggle the section; the trigger still does.
    let click = |rt: &mut Runtime<App>, r: [f32; 4]| {
        let (x, y) = (r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.0);
    };
    click(&mut rt, reset);
    assert_eq!((rt.state.resets, rt.state.toggles, rt.state.open), (1, 0, false));
    click(&mut rt, trigger);
    assert_eq!((rt.state.resets, rt.state.toggles, rt.state.open), (1, 1, true));
}

#[test]
fn control_size_scales_header_height_and_arrow_box() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let k = Kit::neutral(true);
        col()
            .child(Collapsible::new("Default", false).arrow_always().build(&k).key("default"))
            .child(Collapsible::new("Mini", false).control_size(ControlSize::Mini).arrow_always().build(&k).key("mini"))
            .child(
                Collapsible::new("Small", false).control_size(ControlSize::Small).arrow_always().build(&k).key("small"),
            )
            .child(
                Collapsible::new("SmallTrailing", false)
                    .control_size(ControlSize::Small)
                    .arrow_always()
                    .trailing(el().key("tag").size(20.0, 12.0))
                    .build(&k)
                    .key("small-trailing"),
            )
            .child(
                Collapsible::new("SmallCustomArrow", false)
                    .control_size(ControlSize::Small)
                    .arrow_always()
                    .arrow_size(14.0)
                    .build(&k)
                    .key("small-arrow"),
            )
            .child(
                Collapsible::new("Regular", false)
                    .control_size(ControlSize::Regular)
                    .arrow_always()
                    .build(&k)
                    .key("regular"),
            )
            .child(
                Collapsible::new("Large", false).control_size(ControlSize::Large).arrow_always().build(&k).key("large"),
            )
            .child(
                Collapsible::new("ExtraLarge", false)
                    .control_size(ControlSize::ExtraLarge)
                    .arrow_always()
                    .build(&k)
                    .key("xl"),
            )
    }

    let mut rt = Runtime::new((), view, (400.0, 400.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let els = rt.elements();
    let find = |suffix: &str| els.iter().find(|e| e.path.ends_with(suffix)).unwrap_or_else(|| panic!("no {suffix}"));

    for (key, expected_h, expected_box, expected_icon) in [
        ("default", 32.0, 24.0, 14.0),
        ("mini", 16.0, 16.0, 10.0),
        ("small", 20.0, 16.0, 12.0),
        ("regular", 24.0, 20.0, 12.0),
        ("large", 28.0, 24.0, 14.0),
        ("xl", 36.0, 24.0, 14.0),
    ] {
        let trigger = find(&format!("/{key}/trigger")).rect;
        let arrow = find(&format!("/{key}/trigger/#0/arrow")).rect;
        let glyph = find(&format!("/{key}/trigger/#0/arrow/#0")).rect;
        assert_eq!(trigger[3], expected_h, "{key} trigger height");
        assert_eq!((arrow[2], arrow[3]), (expected_box, expected_box), "{key} arrow box");
        assert!(arrow[3] <= trigger[3], "{key} arrow box fits inside header height");
        assert_eq!(glyph[3], expected_icon, "{key} arrow icon size");
    }

    // Compact header with trailing content scales both header and trigger height.
    assert_eq!(find("/small-trailing/header").rect[3], 20.0);
    assert_eq!(find("/small-trailing/header/trigger").rect[3], 20.0);

    // Explicit arrow_size overrides the ControlSize default icon size while respecting the compact box.
    assert_eq!(find("/small-arrow/trigger/#0/arrow").rect[3], 16.0);
    assert_eq!(find("/small-arrow/trigger/#0/arrow/#0").rect[3], 14.0);
}

#[test]
fn control_size_follows_themed_button_metrics_while_default_stays_on_disclosure_height() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let mut k = Kit::neutral(true);
        let m = |height| ButtonMetrics { height, padding_x: 10.0, radius: 6.0, icon: 16.0 };
        k.metrics.button =
            Some(BySize { mini: m(22.0), small: m(26.0), regular: m(30.0), large: m(34.0), extra_large: m(40.0) });
        k.metrics.disclosure_header_height = Some(38.0);
        col()
            .child(Collapsible::new("Default", false).build(&k).key("default"))
            .child(
                Collapsible::new("ThemedSmall", false)
                    .control_size(ControlSize::Small)
                    .trailing(Button::new("Act").control_size(ControlSize::Small).build(&k).key("act"))
                    .build(&k)
                    .key("themed-small"),
            )
            .child(Collapsible::new("ThemedMini", false).control_size(ControlSize::Mini).build(&k).key("themed-mini"))
    }

    let mut rt = Runtime::new((), view, (400.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let els = rt.elements();
    let find = |suffix: &str| els.iter().find(|e| e.path.ends_with(suffix)).unwrap_or_else(|| panic!("no {suffix}"));

    assert_eq!(find("/default/trigger").rect[3], 38.0, "unset control_size still uses disclosure_header_height");
    assert_eq!(find("/themed-small/header").rect[3], 26.0, "themed Small header matches themed ButtonMetrics");
    assert_eq!(find("/themed-small/header/trigger").rect[3], 26.0);
    assert_eq!(
        find("/themed-small/header/trailing/act").rect[3],
        26.0,
        "trailing button at same ControlSize fits cleanly"
    );
    assert_eq!(find("/themed-mini/trigger").rect[3], 22.0, "themed Mini header matches themed ButtonMetrics");
}

#[test]
fn leading_and_title_with_toggle_section_and_keep_accessible_name() {
    #[derive(Default)]
    struct RowApp {
        open: bool,
        toggles: u32,
        disabled_toggles: u32,
        trailing_clicks: u32,
    }

    fn view(s: &RowApp, _: &mut Cx<RowApp>) -> El {
        let k = Kit::neutral(true);
        let muted = k.c.text_muted;
        let expected_font = k.ty.small_medium;
        let expected_ink = k.c.std_text;
        col()
            .child(
                Collapsible::new("Read lib.rs — 42 lines", s.open)
                    .control_size(ControlSize::Small)
                    .arrow_always()
                    .arrow_end()
                    .leading(
                        el().key("status")
                            .size(12.0, 12.0)
                            .child(icon(k.glyph.check_small, 12.0).color(k.c.success.icon)),
                    )
                    .leading(el().key("kind").size(12.0, 12.0).child(icon(k.glyph.search, 12.0).color(muted)))
                    .title_with(move |font, ink| {
                        assert_eq!(font.size, expected_font.size);
                        assert_eq!(ink, expected_ink);
                        row()
                            .key("rich-title")
                            .gap(4.0)
                            .center_y()
                            .child(text("Read lib.rs").font(font).color(ink))
                            .child(text("42 lines").font(font).color(muted))
                    })
                    .trailing(
                        Button::new("Copy")
                            .control_size(ControlSize::Mini)
                            .on_press(|s: &mut RowApp| s.trailing_clicks += 1)
                            .build(&k)
                            .key("copy"),
                    )
                    .on_toggle(|s: &mut RowApp| {
                        s.open = !s.open;
                        s.toggles += 1;
                    })
                    .child(text("fn main() {}"))
                    .build(&k)
                    .key("tool"),
            )
            .child(
                Collapsible::new("Disabled tool", false)
                    .control_size(ControlSize::Small)
                    .disabled(true)
                    .leading(el().key("dis-status").size(12.0, 12.0))
                    .on_toggle(|s: &mut RowApp| s.disabled_toggles += 1)
                    .build(&k)
                    .key("disabled-tool"),
            )
    }

    let mut rt = Runtime::new(RowApp::default(), view, (400.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let els = rt.elements();
    let find = |suffix: &str| els.iter().find(|e| e.path.ends_with(suffix)).unwrap_or_else(|| panic!("no {suffix}"));

    let trigger = find("/tool/header/trigger").rect;
    let status = find("/tool/header/trigger/#0/leading/status").rect;
    let kind = find("/tool/header/trigger/#0/leading/kind").rect;
    let rich_title = find("/tool/header/trigger/#0/rich-title").rect;
    let arrow = find("/tool/header/trigger/#0/arrow").rect;
    let copy = find("/tool/header/trailing/copy").rect;
    let dis_status = find("/disabled-tool/trigger/#0/leading/dis-status").rect;

    assert_eq!(trigger[3], 20.0);
    assert!(status[0] < kind[0], "leading items lay out in order: {status:?} vs {kind:?}");
    assert!(kind[0] + kind[2] <= rich_title[0], "leading sits before custom title: {kind:?} vs {rich_title:?}");
    assert!(
        rich_title[0] + rich_title[2] <= arrow[0],
        "custom title sits before end arrow: {rich_title:?} vs {arrow:?}"
    );
    assert!((arrow[0] + arrow[2] - (trigger[0] + trigger[2])).abs() < 0.5, "arrow sits at trigger end");
    assert!(copy[0] >= trigger[0] + trigger[2], "trailing sits outside trigger");
    drop(els);

    // Accessibility: trigger keeps the plain title and hides leading/custom-title internals (no echo).
    let tree = rt.accessibility_json();
    let a11y_str = tree.to_string();
    assert!(a11y_str.contains("\"Read lib.rs — 42 lines\""));
    assert!(!a11y_str.contains("\"42 lines\""), "custom title children stay a11y_hidden: {a11y_str}");

    let click = |rt: &mut Runtime<RowApp>, r: [f32; 4]| {
        let (x, y) = (r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.0);
    };

    // Clicking leading status icon toggles open.
    click(&mut rt, status);
    assert_eq!((rt.state.open, rt.state.toggles, rt.state.trailing_clicks), (true, 1, 0));

    // Clicking custom title toggles closed.
    click(&mut rt, rich_title);
    assert_eq!((rt.state.open, rt.state.toggles, rt.state.trailing_clicks), (false, 2, 0));

    // Clicking trailing button does not toggle.
    click(&mut rt, copy);
    assert_eq!((rt.state.open, rt.state.toggles, rt.state.trailing_clicks), (false, 2, 1));

    // Disabled collapsible ignores presses on its leading slot.
    click(&mut rt, dis_status);
    assert_eq!(rt.state.disabled_toggles, 0);
}

#[test]
fn a11y_label_overrides_trigger_and_region_accessible_name() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let k = Kit::neutral(true);
        col()
            .child(Collapsible::new("Plain title", true).child(text("Plain body")).build(&k).key("plain"))
            .child(
                Collapsible::new("Visual title", true)
                    .a11y_label("Spoken disclosure label")
                    .title_with(|font, ink| row().child(text("Visual title").font(font).color(ink)))
                    .child(text("Custom body"))
                    .build(&k)
                    .key("labeled"),
            )
    }

    let mut rt = Runtime::new((), view, (400.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let tree = rt.accessibility_json();
    let find_node = |root: &rune::rune_json::Value, key: &str| -> rune::rune_json::Value {
        fn walk(n: &rune::rune_json::Value, key: &str) -> Option<rune::rune_json::Value> {
            if n["key"] == key {
                return Some(n.clone());
            }
            n["children"].as_array()?.iter().find_map(|c| walk(c, key))
        }
        walk(root, key).unwrap_or_else(|| panic!("missing a11y node {key:?} in {root}"))
    };

    let plain = find_node(&tree, "plain");
    assert_eq!(find_node(&plain, "trigger")["name"], "Plain title");
    assert_eq!(find_node(&plain, "content")["name"], "Plain title");

    let labeled = find_node(&tree, "labeled");
    assert_eq!(find_node(&labeled, "trigger")["name"], "Spoken disclosure label");
    assert_eq!(find_node(&labeled, "content")["name"], "Spoken disclosure label");
}

struct ArrowSnap {
    name: String,
    rect: [f32; 4],
    rotation: f32,
    mirror_tx: Option<[f32; 6]>,
}

fn arrow_icon_in_commands(commands: &[PaintCommand], els: &[rune::ElementInfo], suffix: &str) -> ArrowSnap {
    let idx = els.iter().position(|e| e.path.ends_with(suffix)).unwrap_or_else(|| {
        let paths: Vec<&str> = els.iter().map(|e| e.path.as_str()).collect();
        panic!("missing element ending with {suffix:?} in {paths:?}");
    });
    let mut stack: Vec<Option<[f32; 6]>> = Vec::new();
    for cmd in commands {
        match cmd {
            PaintCommand::PushTransform(m) => stack.push(Some(*m)),
            PaintCommand::PushClip(_) | PaintCommand::PushOpacityGroup(_) => stack.push(None),
            PaintCommand::Pop => {
                stack.pop();
            }
            PaintCommand::Icon { element_index: Some(ei), rect, name, rotation, .. } if *ei == idx => {
                let mirror_tx = stack.iter().rev().find_map(|m| *m);
                return ArrowSnap {
                    name: name.as_ref().to_owned(),
                    rect: *rect,
                    rotation: *rotation,
                    mirror_tx,
                };
            }
            _ => {}
        }
    }
    panic!("missing PaintCommand::Icon for element {idx} ({suffix:?})");
}

fn assert_mirror_transform(snap: &ArrowSnap, expected_mirrored: bool) {
    if expected_mirrored {
        let cx = snap.rect[0] + snap.rect[2] * 0.5;
        let m = snap.mirror_tx.expect("RTL disclosure glyph must push a horizontal mirror transform");
        assert!(
            (m[0] + 1.0).abs() < 1e-5
                && m[1].abs() < 1e-5
                && m[2].abs() < 1e-5
                && (m[3] - 1.0).abs() < 1e-5
                && (m[4] - 2.0 * cx).abs() < 1e-3
                && m[5].abs() < 1e-5,
            "expected horizontal mirror around cx={cx}, got {m:?}",
        );
    } else {
        assert!(
            snap.mirror_tx.is_none(),
            "LTR disclosure glyph must not push a mirror transform, got {:?}",
            snap.mirror_tx,
        );
    }
}

#[test]
fn arrow_start_ltr_rtl_precedence_and_disclosure_motion() {
    #[derive(Default)]
    struct MotionApp {
        open: bool,
    }

    fn view(s: &MotionApp, _: &mut Cx<MotionApp>) -> El {
        let k = Kit::neutral(true);
        col()
            .w_full()
            .child(
                Collapsible::new("Default", false)
                    .arrow_always()
                    .leading(el().key("badge").size(12.0, 12.0))
                    .build(&k)
                    .key("default"),
            )
            .child(
                Collapsible::new("StartLTR", s.open)
                    .arrow_always()
                    .arrow_start()
                    .leading(el().key("badge").size(12.0, 12.0))
                    .trailing(el().key("tag").size(24.0, 16.0))
                    .build(&k)
                    .key("start-ltr"),
            )
            .child(
                col().w_full().dir(Direction::Rtl).child(
                    Collapsible::new("StartRTL", s.open)
                        .arrow_always()
                        .arrow_start()
                        .leading(el().key("badge").size(12.0, 12.0))
                        .trailing(el().key("tag").size(24.0, 16.0))
                        .build(&k)
                        .key("start-rtl"),
                ),
            )
            .child(
                Collapsible::new("StartWins", false)
                    .arrow_always()
                    .arrow_end()
                    .arrow_start()
                    .build(&k)
                    .key("start-wins"),
            )
            .child(
                Collapsible::new("EndWins", false)
                    .arrow_always()
                    .arrow_start()
                    .arrow_end()
                    .build(&k)
                    .key("end-wins"),
            )
    }

    let mut rt = Runtime::new(MotionApp::default(), view, (400.0, 320.0), Env::new(true, 1.0));
    let ltr_glyph = "/start-ltr/header/trigger/#0/arrow/#0";
    let rtl_glyph = "/start-rtl/header/trigger/#0/arrow/#0";

    let closed_out = rt.frame_snapshot(0.0);
    let els = rt.elements();
    let closed_ltr = arrow_icon_in_commands(&closed_out.snapshot.commands, &els, ltr_glyph);
    let closed_rtl = arrow_icon_in_commands(&closed_out.snapshot.commands, &els, rtl_glyph);
    assert_eq!(closed_ltr.name, "kit-triangle-right");
    assert_eq!(closed_rtl.name, "kit-triangle-right");
    assert_mirror_transform(&closed_ltr, false);
    assert_mirror_transform(&closed_rtl, true);
    assert!(closed_ltr.rotation.abs() < 1e-4);
    assert!(closed_rtl.rotation.abs() < 1e-4);
    let find = |suffix: &str| els.iter().find(|e| e.path.ends_with(suffix)).unwrap_or_else(|| panic!("no {suffix}"));

    // Default layout unchanged: leading -> title -> arrow, fixed 32 pt height.
    let def_trigger = find("/default/trigger").rect;
    let def_leading = find("/default/trigger/#0/leading/badge").rect;
    let def_title = find("/default/trigger/#0/title").rect;
    let def_arrow = find("/default/trigger/#0/arrow").rect;
    assert_eq!(def_trigger[3], 32.0);
    assert!(def_leading[0] + def_leading[2] <= def_title[0] + 0.5);
    assert!(def_title[0] + def_title[2] <= def_arrow[0] + 0.5);
    assert!(def_arrow[0] < def_title[0] + def_title[2] + 16.0);

    // `.arrow_start()` LTR order: arrow -> leading -> title inside trigger, trailing after trigger.
    let ltr_trigger = find("/start-ltr/header/trigger").rect;
    let ltr_arrow = find("/start-ltr/header/trigger/#0/arrow").rect;
    let ltr_leading = find("/start-ltr/header/trigger/#0/leading/badge").rect;
    let ltr_title = find("/start-ltr/header/trigger/#0/title").rect;
    let ltr_trailing = find("/start-ltr/header/trailing/tag").rect;
    assert_eq!(ltr_trigger[3], 32.0);
    assert!((ltr_arrow[0] - ltr_trigger[0]).abs() < 0.5, "LTR start arrow flush with trigger start: {ltr_arrow:?}");
    assert!(ltr_arrow[0] + ltr_arrow[2] <= ltr_leading[0] + 0.5);
    assert!(ltr_leading[0] + ltr_leading[2] <= ltr_title[0] + 0.5);
    assert!(ltr_trigger[0] + ltr_trigger[2] <= ltr_trailing[0] + 0.5);

    // `.arrow_start()` RTL order: trailing at physical left, trigger at physical right with title <- leading <- arrow.
    let rtl_header = find("/start-rtl/header").rect;
    let rtl_trigger = find("/start-rtl/header/trigger").rect;
    let rtl_arrow = find("/start-rtl/header/trigger/#0/arrow").rect;
    let rtl_leading = find("/start-rtl/header/trigger/#0/leading/badge").rect;
    let rtl_title = find("/start-rtl/header/trigger/#0/title").rect;
    let rtl_trailing = find("/start-rtl/header/trailing/tag").rect;
    assert_eq!(rtl_trigger[3], 32.0);
    assert!((rtl_trailing[0] - rtl_header[0]).abs() < 0.5, "RTL trailing at physical left: {rtl_trailing:?}");
    assert!(rtl_trailing[0] + rtl_trailing[2] <= rtl_trigger[0] + 0.5);
    assert!(
        (rtl_arrow[0] + rtl_arrow[2] - (rtl_trigger[0] + rtl_trigger[2])).abs() < 0.5,
        "RTL start arrow flush with trigger's physical right edge: {rtl_arrow:?} in {rtl_trigger:?}",
    );
    assert!(rtl_leading[0] + rtl_leading[2] <= rtl_arrow[0] + 0.5);
    assert!(rtl_title[0] + rtl_title[2] <= rtl_leading[0] + 0.5);

    // Last-call-wins precedence between `.arrow_start()` and `.arrow_end()`.
    let sw_trigger = find("/start-wins/trigger").rect;
    let sw_arrow = find("/start-wins/trigger/#0/arrow").rect;
    let sw_title = find("/start-wins/trigger/#0/title").rect;
    assert!((sw_arrow[0] - sw_trigger[0]).abs() < 0.5);
    assert!(sw_arrow[0] + sw_arrow[2] <= sw_title[0] + 0.5);

    let ew_trigger = find("/end-wins/trigger").rect;
    let ew_arrow = find("/end-wins/trigger/#0/arrow").rect;
    let ew_title = find("/end-wins/trigger/#0/title").rect;
    assert!(ew_title[0] + ew_title[2] <= ew_arrow[0] + 0.5);
    assert!((ew_arrow[0] + ew_arrow[2] - (ew_trigger[0] + ew_trigger[2])).abs() < 0.5);
    drop(els);

    // Disclosure rotation motion and RTL mirror stay preserved with `.arrow_start()`.
    rt.update(|s, _| s.open = true);
    rt.frame(1.0 / 60.0);
    let mid_out = rt.frame_snapshot(2.0 / 60.0);
    let mid_els = rt.elements();
    let mid_ltr = arrow_icon_in_commands(&mid_out.snapshot.commands, &mid_els, ltr_glyph);
    let mid_rtl = arrow_icon_in_commands(&mid_out.snapshot.commands, &mid_els, rtl_glyph);
    assert_mirror_transform(&mid_ltr, false);
    assert_mirror_transform(&mid_rtl, true);
    assert!(mid_ltr.rotation > 0.05 && mid_ltr.rotation < FRAC_PI_2 - 0.05, "LTR mid rot: {}", mid_ltr.rotation);
    assert!(mid_rtl.rotation > 0.05 && mid_rtl.rotation < FRAC_PI_2 - 0.05, "RTL mid rot: {}", mid_rtl.rotation);
    drop(mid_els);
    for _ in 0..60 {
        rt.frame(1.0 / 60.0);
    }
    let open_out = rt.frame_snapshot(1.0 / 60.0);
    let open_els = rt.elements();
    let open_ltr = arrow_icon_in_commands(&open_out.snapshot.commands, &open_els, ltr_glyph);
    let open_rtl = arrow_icon_in_commands(&open_out.snapshot.commands, &open_els, rtl_glyph);
    assert_mirror_transform(&open_ltr, false);
    assert_mirror_transform(&open_rtl, true);
    assert!((open_ltr.rotation - FRAC_PI_2).abs() < 1e-3);
    assert!((open_rtl.rotation - FRAC_PI_2).abs() < 1e-3);
}

#[test]
fn grow_header_title_with_wraps_cleanly_in_ltr_and_rtl_and_keeps_single_line_height() {
    const LONG_TITLE: &str =
        "Long wrapping collapsible section title that spans multiple lines inside a narrow header without crushing controls";

    fn view(_: &(), _: &mut Cx<()>) -> El {
        let k = Kit::neutral(true);
        el().w_full().h_full().child(
            col()
                .w(220.0)
                .gap(8.0)
                .child(
                    Collapsible::new("Accessible multi-line LTR", false)
                        .arrow_always()
                        .arrow_start()
                        .grow_header()
                        .title_with(|font, ink| {
                            text(LONG_TITLE).key("wrap-title").font(font).color(ink).wrap().shrink().min_w(0.0)
                        })
                        .trailing(Button::new("Act").control_size(ControlSize::Small).build(&k).key("act"))
                        .build(&k)
                        .key("multi-ltr"),
                )
                .child(
                    col().w_full().dir(Direction::Rtl).child(
                        Collapsible::new("Accessible multi-line RTL", false)
                            .arrow_always()
                            .arrow_start()
                            .grow_header()
                            .title_with(|font, ink| {
                                text(LONG_TITLE).key("wrap-title").font(font).color(ink).wrap().shrink().min_w(0.0)
                            })
                            .trailing(Button::new("Act").control_size(ControlSize::Small).build(&k).key("act"))
                            .build(&k)
                            .key("multi-rtl"),
                    ),
                )
                .child(
                    Collapsible::new("Short", false)
                        .arrow_always()
                        .arrow_start()
                        .grow_header()
                        .title_with(|font, ink| {
                            text("Short").key("wrap-title").font(font).color(ink).wrap().shrink().min_w(0.0)
                        })
                        .trailing(Button::new("Act").control_size(ControlSize::Small).build(&k).key("act"))
                        .build(&k)
                        .key("single-default"),
                )
                .child(
                    Collapsible::new("Short small", false)
                        .control_size(ControlSize::Small)
                        .arrow_always()
                        .arrow_start()
                        .grow_header()
                        .title_with(|font, ink| {
                            text("Short").key("wrap-title").font(font).color(ink).wrap().shrink().min_w(0.0)
                        })
                        .trailing(Button::new("Act").control_size(ControlSize::Mini).build(&k).key("act"))
                        .build(&k)
                        .key("single-small"),
                ),
        )
    }

    let mut rt = Runtime::new((), view, (260.0, 600.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let els = rt.elements();
    let find = |suffix: &str| els.iter().find(|e| e.path.ends_with(suffix)).unwrap_or_else(|| panic!("no {suffix}"));

    // Multi-line LTR wraps and grows past 32 pt without crushing arrow or trailing button.
    let l_header = find("/multi-ltr/header").rect;
    let l_trigger = find("/multi-ltr/header/trigger").rect;
    let l_arrow = find("/multi-ltr/header/trigger/#0/arrow").rect;
    let l_title = find("/multi-ltr/header/trigger/#0/wrap-title").rect;
    let l_act = find("/multi-ltr/header/trailing/act").rect;
    assert!(l_header[3] > 32.0, "LTR multi-line header must grow past 32 pt: {l_header:?}");
    assert!(l_trigger[3] > 32.0, "LTR multi-line trigger must grow past 32 pt: {l_trigger:?}");
    assert!((l_header[3] - l_trigger[3]).abs() < 1.0);
    assert!(l_title[3] > 32.0, "LTR title must wrap across multiple lines: {l_title:?}");
    assert_eq!((l_arrow[2], l_arrow[3]), (24.0, 24.0), "LTR arrow keeps full 24x24 box");
    assert!(l_act[2] > 20.0 && l_act[0] + l_act[2] <= 220.5, "LTR trailing uncrushed inside 220 pt: {l_act:?}");
    assert!(l_arrow[0] + l_arrow[2] <= l_title[0] + 0.5);
    assert!(l_title[0] + l_title[2] <= l_trigger[0] + l_trigger[2] + 0.5);
    assert!(l_trigger[0] + l_trigger[2] <= l_act[0] + 0.5);

    // Multi-line RTL wraps and grows past 32 pt without crushing arrow or trailing button.
    let r_header = find("/multi-rtl/header").rect;
    let r_trigger = find("/multi-rtl/header/trigger").rect;
    let r_arrow = find("/multi-rtl/header/trigger/#0/arrow").rect;
    let r_title = find("/multi-rtl/header/trigger/#0/wrap-title").rect;
    let r_act = find("/multi-rtl/header/trailing/act").rect;
    assert!(r_header[3] > 32.0, "RTL multi-line header must grow past 32 pt: {r_header:?}");
    assert!(r_trigger[3] > 32.0, "RTL multi-line trigger must grow past 32 pt: {r_trigger:?}");
    assert!((r_header[3] - r_trigger[3]).abs() < 1.0);
    assert!(r_title[3] > 32.0, "RTL title must wrap across multiple lines: {r_title:?}");
    assert_eq!((r_arrow[2], r_arrow[3]), (24.0, 24.0), "RTL arrow keeps full 24x24 box");
    assert!(r_act[2] > 20.0 && r_act[0] >= -0.5, "RTL trailing uncrushed inside 220 pt: {r_act:?}");
    assert!(r_act[0] + r_act[2] <= r_trigger[0] + 0.5);
    assert!((r_arrow[0] + r_arrow[2] - (r_trigger[0] + r_trigger[2])).abs() < 0.5);
    assert!(r_title[0] + r_title[2] <= r_arrow[0] + 0.5);
    assert!(r_title[0] >= r_trigger[0] - 0.5);

    // Single-line `.grow_header()` stays at exact `m.height` (32 pt default, 20 pt Small).
    assert_eq!(find("/single-default/header").rect[3], 32.0);
    assert_eq!(find("/single-default/header/trigger").rect[3], 32.0);
    assert_eq!(find("/single-small/header").rect[3], 20.0);
    assert_eq!(find("/single-small/header/trigger").rect[3], 20.0);
}

#[test]
fn grow_header_start_arrow_interactions_keyboard_and_clean_a11y() {
    const VISUAL_TITLE: &str =
        "Visual multi-line header text rendered via title_with that must stay hidden from accessibility";

    #[derive(Default)]
    struct InteractiveApp {
        open: bool,
        toggles: u32,
        trailing_clicks: u32,
    }

    fn view(s: &InteractiveApp, _: &mut Cx<InteractiveApp>) -> El {
        let k = Kit::neutral(true);
        el().w_full().h_full().child(
            col().w(220.0).child(
                Collapsible::new("Accessible summary", s.open)
                    .arrow_always()
                    .arrow_start()
                    .grow_header()
                    .title_with(|font, ink| {
                        text(VISUAL_TITLE).key("wrap-title").font(font).color(ink).wrap().shrink().min_w(0.0)
                    })
                    .trailing(
                        Button::new("Reset")
                            .control_size(ControlSize::Small)
                            .on_press(|s: &mut InteractiveApp| s.trailing_clicks += 1)
                            .build(&k)
                            .key("reset"),
                    )
                    .on_toggle(|s: &mut InteractiveApp| {
                        s.open = !s.open;
                        s.toggles += 1;
                    })
                    .child(text("Section body"))
                    .build(&k)
                    .key("section"),
            ),
        )
    }

    let mut rt = Runtime::new(InteractiveApp::default(), view, (260.0, 400.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);

    let els = rt.elements();
    let find = |suffix: &str| els.iter().find(|e| e.path.ends_with(suffix)).unwrap_or_else(|| panic!("no {suffix}"));
    let arrow = find("/section/header/trigger/#0/arrow").rect;
    let wrap_title = find("/section/header/trigger/#0/wrap-title").rect;
    let reset = find("/section/header/trailing/reset").rect;
    drop(els);

    let click = |rt: &mut Runtime<InteractiveApp>, r: [f32; 4]| {
        let (x, y) = (r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.0);
    };

    // Independent trailing click does not toggle the section.
    click(&mut rt, reset);
    assert_eq!((rt.state.trailing_clicks, rt.state.toggles, rt.state.open), (1, 0, false));

    // Pointer click on start arrow toggles open; clicking wrapped title toggles closed.
    click(&mut rt, arrow);
    assert_eq!((rt.state.trailing_clicks, rt.state.toggles, rt.state.open), (1, 1, true));
    click(&mut rt, wrap_title);
    assert_eq!((rt.state.trailing_clicks, rt.state.toggles, rt.state.open), (1, 2, false));

    // Enter and Space toggle the focused disclosure trigger.
    rt.update(|_, tx| tx.focus("trigger", true));
    rt.frame(0.0);
    rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
    rt.frame(0.0);
    assert_eq!((rt.state.toggles, rt.state.open), (3, true));

    // Open accessibility tree exposes trigger and content region without echoing custom title text.
    let tree = rt.accessibility_json();
    let tree_str = tree.to_string();
    assert!(tree_str.contains("\"Accessible summary\""));
    assert!(!tree_str.contains(VISUAL_TITLE), "custom title children must remain a11y_hidden: {tree_str}");
    let find_node = |root: &rune::rune_json::Value, key: &str| -> rune::rune_json::Value {
        fn walk(n: &rune::rune_json::Value, key: &str) -> Option<rune::rune_json::Value> {
            if n["key"] == key {
                return Some(n.clone());
            }
            n["children"].as_array()?.iter().find_map(|c| walk(c, key))
        }
        walk(root, key).unwrap_or_else(|| panic!("missing a11y node {key:?} in {root}"))
    };
    let section = find_node(&tree, "section");
    let trigger_a11y = find_node(&section, "trigger");
    let content_a11y = find_node(&section, "content");
    assert_eq!(trigger_a11y["role"], "button");
    assert_eq!(trigger_a11y["name"], "Accessible summary");
    assert_eq!(content_a11y["role"], "region");
    assert_eq!(content_a11y["name"], "Accessible summary");
    assert_eq!(find_node(&section, "reset")["role"], "button");

    // Space closes the section again.
    rt.key(KeyEvent { key: Key::Text(" ".into()), mods: Mods::default() });
    rt.frame(0.0);
    assert_eq!((rt.state.toggles, rt.state.open), (4, false));
}

#[test]
fn wrap_wraps_default_title_across_all_three_arrow_placements() {
    const LONG_TITLE: &str =
        "Long default collapsible title that wraps cleanly across multiple lines in every arrow placement without overflow";

    fn view(_: &(), _: &mut Cx<()>) -> El {
        let k = Kit::neutral(true);
        el().w_full().h_full().child(
            col()
                .w(220.0)
                .gap(8.0)
                .child(Collapsible::new(LONG_TITLE, false).arrow_always().wrap().build(&k).key("after"))
                .child(Collapsible::new(LONG_TITLE, false).arrow_always().arrow_start().wrap().build(&k).key("start"))
                .child(Collapsible::new(LONG_TITLE, false).arrow_always().arrow_end().wrap().build(&k).key("end"))
                .child(
                    Collapsible::new(LONG_TITLE, false)
                        .arrow_always()
                        .wrap()
                        .trailing(Button::new("Go").control_size(ControlSize::Small).build(&k).key("go"))
                        .build(&k)
                        .key("after-trailing"),
                )
                .child(
                    Collapsible::new(LONG_TITLE, false)
                        .arrow_always()
                        .arrow_start()
                        .wrap()
                        .trailing(Button::new("Go").control_size(ControlSize::Small).build(&k).key("go"))
                        .build(&k)
                        .key("start-trailing"),
                )
                .child(
                    Collapsible::new(LONG_TITLE, false)
                        .arrow_always()
                        .arrow_end()
                        .wrap()
                        .trailing(Button::new("Go").control_size(ControlSize::Small).build(&k).key("go"))
                        .build(&k)
                        .key("end-trailing"),
                )
                .child(Collapsible::new("Short", false).arrow_always().wrap().build(&k).key("short"))
                .child(
                    col().w_full().dir(Direction::Rtl).child(
                        Collapsible::new(LONG_TITLE, false)
                            .arrow_always()
                            .arrow_end()
                            .wrap()
                            .build(&k)
                            .key("end-rtl"),
                    ),
                ),
        )
    }

    let mut rt = Runtime::new((), view, (260.0, 1400.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let els = rt.elements();
    let find = |suffix: &str| els.iter().find(|e| e.path.ends_with(suffix)).unwrap_or_else(|| panic!("no {suffix}"));

    for (key, start_arrow, end_arrow) in [("after", false, false), ("start", true, false), ("end", false, true)] {
        let trigger = find(&format!("/{key}/trigger")).rect;
        let title = find(&format!("/{key}/trigger/#0/title")).rect;
        let arrow = find(&format!("/{key}/trigger/#0/arrow")).rect;
        assert!(trigger[3] > 32.0, "{key} trigger must grow past 32 pt: {trigger:?}");
        assert!(title[3] > 32.0, "{key} title must wrap across lines: {title:?}");
        assert_eq!((arrow[2], arrow[3]), (24.0, 24.0), "{key} arrow keeps 24x24 box");
        assert!(title[0] + title[2] <= trigger[0] + trigger[2] + 0.5, "{key} title fits inside trigger");
        assert!(arrow[0] + arrow[2] <= trigger[0] + trigger[2] + 0.5, "{key} arrow fits inside trigger");
        if start_arrow {
            assert!((arrow[0] - trigger[0]).abs() < 0.5, "{key} arrow at start: {arrow:?}");
            assert!(arrow[0] + arrow[2] <= title[0] + 0.5);
        } else {
            assert!(title[0] + title[2] <= arrow[0] + 0.5);
            if end_arrow {
                assert!((arrow[0] + arrow[2] - (trigger[0] + trigger[2])).abs() < 0.5, "{key} arrow at end");
            }
        }
    }

    for key in ["after-trailing", "start-trailing", "end-trailing"] {
        let header = find(&format!("/{key}/header")).rect;
        let trigger = find(&format!("/{key}/header/trigger")).rect;
        let title = find(&format!("/{key}/header/trigger/#0/title")).rect;
        let arrow = find(&format!("/{key}/header/trigger/#0/arrow")).rect;
        let go = find(&format!("/{key}/header/trailing/go")).rect;
        assert!(header[3] > 32.0 && trigger[3] > 32.0, "{key} header and trigger grow past 32 pt");
        assert!(title[3] > 32.0, "{key} title wraps cleanly beside trailing");
        assert_eq!((arrow[2], arrow[3]), (24.0, 24.0), "{key} arrow uncrushed");
        assert!(trigger[0] + trigger[2] <= go[0] + 0.5, "{key} trailing stays after trigger");
        assert!(go[0] + go[2] <= 220.5, "{key} trailing stays inside 220 pt row: {go:?}");
    }

    // Short wrapped title keeps exact 32 pt height.
    assert_eq!(find("/short/trigger").rect[3], 32.0);

    // RTL `.arrow_end().wrap()` pins arrow to physical left edge and wraps title to its right.
    let rtl_trigger = find("/end-rtl/trigger").rect;
    let rtl_title = find("/end-rtl/trigger/#0/title").rect;
    let rtl_arrow = find("/end-rtl/trigger/#0/arrow").rect;
    assert!(rtl_trigger[3] > 32.0 && rtl_title[3] > 32.0);
    assert_eq!((rtl_arrow[2], rtl_arrow[3]), (24.0, 24.0));
    assert!((rtl_arrow[0] - rtl_trigger[0]).abs() < 0.5, "RTL end arrow sits at physical left: {rtl_arrow:?}");
    assert!(rtl_arrow[0] + rtl_arrow[2] <= rtl_title[0] + 0.5);
}

#[test]
fn build_parts_key_inline_trailing_and_custom_surface_styling() {
    use rune::Color;
    #[derive(Default)]
    struct S {
        open: bool,
        toggles: u32,
        infos: u32,
        resets: u32,
    }
    const BG: Color = Color { r: 0.12, g: 0.14, b: 0.18, a: 1.0 };
    const HDR: Color = Color { r: 0.18, g: 0.22, b: 0.28, a: 1.0 };
    const HOV: Color = Color { r: 0.26, g: 0.30, b: 0.38, a: 1.0 };
    const INK: Color = Color { r: 0.90, g: 0.60, b: 0.20, a: 1.0 };

    fn parts_view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        let (hdr, body) = Collapsible::new("Details", s.open)
            .key("sec")
            .arrow_always()
            .arrow_end()
            .arrow_glyph(k.glyph.caret_right)
            .arrow_color(INK)
            .arrow_rotation(0.25, 1.25)
            .header_fill(HDR)
            .hover_fill(HOV)
            .radius(6.0)
            .focus_ring_inset()
            .inline_trailing(Button::new("Info").on_press(|s: &mut S| s.infos += 1).build(&k).key("info"))
            .trailing(Button::new("Reset").on_press(|s: &mut S| s.resets += 1).build(&k).key("reset"))
            .child(text("Split body").key("body-txt"))
            .on_toggle(|s: &mut S| { s.open = !s.open; s.toggles += 1; })
            .build_parts(&k);
        let card = Collapsible::new("Card", false)
            .key("card")
            .fill(BG)
            .header_fill(HDR)
            .hover_fill(HOV)
            .radius(9.0)
            .focus_ring(3.0, -1.0)
            .build(&k);
        col()
            .w(360.0)
            .child(el().key("hdr-host").w_full().child(hdr))
            .child(el().key("body-host").w_full().children(body))
            .child(card)
    }

    let mut rt = Runtime::new(S::default(), parts_view, (400.0, 320.0), Env::new(true, 1.0));
    rt.set_system_reduced_motion(true);
    rt.frame(0.0);
    let els = rt.elements();
    let by_key = |key: &str| els.iter().find(|e| e.key.as_deref() == Some(key)).unwrap_or_else(|| panic!("no {key}"));

    let header = by_key("header");
    let trig = by_key("sec-trigger");
    let info = by_key("info");
    let reset = by_key("reset");
    assert_eq!(header.fill, HDR);
    assert_eq!(header.radius, 6.0);
    assert_eq!(trig.radius, 6.0);
    assert!(!info.path.starts_with(&format!("{}/", trig.path)), "inline_trailing must be sibling of trigger");
    assert!(info.rect[0] >= trig.rect[0] + trig.rect[2] - 0.5, "inline_trailing sits beside trigger");
    assert!(reset.rect[0] > info.rect[0] + info.rect[2] + 40.0, "spacer separates inline_trailing from trailing");

    let end_arrow = els.iter().find(|e| e.path.ends_with("/header/arrow")).expect("end arrow");
    assert!(end_arrow.rect[0] > info.rect[0] + info.rect[2] + 40.0, "arrow_end stays after spacer past inline_trailing");
    assert!(end_arrow.rect[0] + end_arrow.rect[2] <= reset.rect[0] + 0.5, "arrow_end sits before trailing");

    let card = by_key("card");
    let card_trig = by_key("card-trigger");
    assert_eq!((card.fill, card.radius, card_trig.fill, card_trig.radius), (BG, 9.0, HDR, 9.0));
    let arrow_ic = els.iter().find(|e| e.path.ends_with("/header/arrow/#0")).expect("arrow icon");
    assert_eq!(arrow_ic.text_color, Some(INK));

    // Hovering trigger applies hover_fill; pressing inline_trailing/trailing does not toggle.
    rt.pointer_move(card_trig.rect[0] + 10.0, card_trig.rect[1] + 10.0);
    rt.frame(1.0);
    assert_eq!(rt.elements().iter().find(|e| e.key.as_deref() == Some("card-trigger")).unwrap().effective_fill, Some(HOV));

    rt.click("info");
    rt.click("reset");
    rt.frame(0.0);
    assert_eq!((rt.state.infos, rt.state.resets, rt.state.toggles, rt.state.open), (1, 1, 0, false));

    // Pressing trigger opens split content under body-host; pressing far-end arrow toggles it closed.
    rt.click("sec-trigger");
    rt.frame(0.0);
    assert_eq!((rt.state.toggles, rt.state.open), (1, true));
    let content = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("sec-content")).expect("sec-content");
    assert!(content.path.contains("/body-host/sec-content"), "content mounted in separate host: {}", content.path);
    let (ax, ay) = (end_arrow.rect[0] + end_arrow.rect[2] * 0.5, end_arrow.rect[1] + end_arrow.rect[3] * 0.5);
    rt.pointer_down(ax, ay);
    rt.pointer_up(ax, ay);
    rt.frame(0.0);
    assert_eq!((rt.state.toggles, rt.state.open), (2, false));
}