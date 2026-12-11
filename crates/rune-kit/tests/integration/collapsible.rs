//! Collapsible header options: an always-visible arrow at the row's end with its own size,
//! leading and custom title slots inside the trigger, trailing controls beside the trigger that
//! press without toggling the section, and compact [`ControlSize`] header sizing.

use rune::{Cx, El, Env, Runtime, col, el, icon, row, text};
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
    let find_node = |root: &serde_json::Value, key: &str| -> serde_json::Value {
        fn walk(n: &serde_json::Value, key: &str) -> Option<serde_json::Value> {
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
