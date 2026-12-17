use std::{cell::RefCell, rc::Rc};

use rune::{Color, Cx, Direction, El, Env, Key, KeyEvent, Pixels, Runtime, col, el, row, text};

use super::*;
use crate::{PaletteSeed, over};

const fn rgb(r: f32, g: f32, b: f32) -> Color {
    Color { r, g, b, a: 1.0 }
}

const DANGER_BG: Color = rgb(0.45, 0.12, 0.14);
const DANGER_FG: Color = rgb(0.92, 0.25, 0.28);
const DANGER_BORDER: Color = rgb(0.75, 0.22, 0.24);
const BORDER_BASE: Color = rgb(0.25, 0.35, 0.45);
const TEXT_BASE: Color = rgb(0.85, 0.88, 0.90);
const ICON_MUTED: Color = rgb(0.55, 0.58, 0.62);
const SWATCH: Color = rgb(0.18, 0.68, 0.46);

fn distinct_kit() -> Kit {
    let mut k = Kit::neutral(true);
    k.c.danger.bg = DANGER_BG;
    k.c.danger.fg = DANGER_FG;
    k.c.danger.border = DANGER_BORDER;
    k.c.border_base = BORDER_BASE;
    k.c.text_base = TEXT_BASE;
    k.c.icon_muted = ICON_MUTED;
    k
}

#[derive(Default)]
struct Counter {
    rest_presses: usize,
    disabled_presses: usize,
}

fn view(_: &Counter, _: &mut Cx<Counter>) -> El {
    let k = distinct_kit();
    let pal = Kit::from_palette(PaletteSeed {
        bg: rgb(0.08, 0.09, 0.10),
        fg: rgb(0.95, 0.95, 0.96),
        accent: rgb(0.20, 0.50, 0.90),
    });
    col()
        .gap(8.0)
        .child(
            IconButton::new(k.glyph.close)
                .variant(IconButtonVariant::Danger)
                .label("Close")
                .on_press(|s: &mut Counter| s.rest_presses += 1)
                .build(&k)
                .key("danger-rest"),
        )
        .child(
            IconButton::new(k.glyph.close)
                .variant(IconButtonVariant::Danger)
                .state(State::Hover)
                .label("Close hover")
                .build(&k)
                .key("danger-hover"),
        )
        .child(
            IconButton::new(k.glyph.close)
                .variant(IconButtonVariant::Danger)
                .state(State::Pressed)
                .label("Close pressed")
                .build(&k)
                .key("danger-pressed"),
        )
        .child(
            IconButton::new(k.glyph.close)
                .variant(IconButtonVariant::Danger)
                .disabled(true)
                .label("Close disabled")
                .on_press(|s: &mut Counter| s.disabled_presses += 1)
                .build(&k)
                .key("danger-disabled"),
        )
        .child(
            IconButton::new(k.glyph.close)
                .variant(IconButtonVariant::Ghost)
                .label("Ghost")
                .build(&k)
                .key("ghost-rest"),
        )
        .child(
            IconButton::new(pal.glyph.close)
                .variant(IconButtonVariant::Danger)
                .label("Palette danger")
                .build(&pal)
                .key("palette-danger"),
        )
}

#[test]
fn danger_icon_button_paints_danger_tokens_and_ghost_states() {
    let k = distinct_kit();
    let pal = Kit::from_palette(PaletteSeed {
        bg: rgb(0.08, 0.09, 0.10),
        fg: rgb(0.95, 0.95, 0.96),
        accent: rgb(0.20, 0.50, 0.90),
    });

    let mut rt = Runtime::new(Counter::default(), view, (200.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);

    let els = rt.elements();
    let find = |key: &str| els.iter().find(|e| e.key.as_deref() == Some(key)).unwrap_or_else(|| panic!("missing {key}"));
    let icon_color = |key: &str| {
        let path = format!("{}/icon", find(key).path);
        els.iter().find(|e| e.path == path).unwrap_or_else(|| panic!("missing {path}")).text_color
    };
    let assert_danger_ring = |key: &str, expected: Color| {
        let pose = rt.presented_pose(key).unwrap_or_else(|| panic!("missing pose {key}"));
        let shadows = pose.shadows();
        assert_eq!(shadows.len(), 1, "{key}: expected single inset ring, got {shadows:?}");
        assert!(shadows[0].inset && shadows[0].spread == 1.0 && shadows[0].blur == 0.0, "{key}: {shadows:?}");
        assert_eq!(shadows[0].color, expected, "{key}: ring color");
    };

    // Rest: danger fill, danger.fg glyph, 1 pt inset danger.border ring, unfaded, focusable.
    let rest = find("danger-rest");
    assert_eq!(rest.fill, DANGER_BG);
    assert_eq!(icon_color("danger-rest"), Some(DANGER_FG));
    assert_eq!(rest.layer_opacity, 1.0);
    assert!(rest.focusable);
    assert_danger_ring("danger-rest", DANGER_BORDER);

    // Hover and Pressed composite the ghost hover/press overlays over danger.bg.
    assert_eq!(find("danger-hover").fill, over(k.c.hover, DANGER_BG));
    assert_eq!(icon_color("danger-hover"), Some(DANGER_FG));
    assert_danger_ring("danger-hover", DANGER_BORDER);

    assert_eq!(find("danger-pressed").fill, over(k.c.pressed, DANGER_BG));
    assert_eq!(icon_color("danger-pressed"), Some(DANGER_FG));
    assert_danger_ring("danger-pressed", DANGER_BORDER);

    // Disabled keeps the danger surface and ring, dims to ghost's 0.5 opacity, drops focus and press.
    let dis = find("danger-disabled");
    assert_eq!(dis.fill, DANGER_BG);
    assert_eq!(icon_color("danger-disabled"), Some(DANGER_FG));
    assert_eq!(dis.layer_opacity, 0.5);
    assert!(!dis.focusable);
    assert_danger_ring("danger-disabled", DANGER_BORDER);

    // Ghost default stays transparent with no shadows and text_base glyph.
    let ghost = find("ghost-rest");
    assert_eq!(ghost.fill, Color::TRANSPARENT);
    assert_eq!(icon_color("ghost-rest"), Some(TEXT_BASE));
    assert!(rt.presented_pose("ghost-rest").unwrap().shadows().is_empty());

    // Kit::from_palette sets `kit.ring`, which must not overwrite the danger inset ring.
    assert_eq!(find("palette-danger").fill, pal.c.danger.bg);
    assert_eq!(icon_color("palette-danger"), Some(pal.c.danger.fg));
    assert_danger_ring("palette-danger", pal.c.danger.border);

    // Clicking rest fires on_press; clicking disabled does not.
    let (rx, ry) = rt.find("danger-rest").unwrap();
    rt.pointer_down(rx, ry);
    rt.pointer_up(rx, ry);
    let (dx, dy) = rt.find("danger-disabled").unwrap();
    rt.pointer_down(dx, dy);
    rt.pointer_up(dx, dy);
    rt.frame(0.016);
    assert_eq!(rt.state.rest_presses, 1);
    assert_eq!(rt.state.disabled_presses, 0);
}

fn find_a11y<'a>(v: &'a rune::rune_json::Value, key: &str) -> Option<&'a rune::rune_json::Value> {
    if v.get("key").and_then(|k| k.as_str()) == Some(key) {
        return Some(v);
    }
    v.get("children")
        .and_then(|c| c.as_array())
        .and_then(|arr| arr.iter().find_map(|child| find_a11y(child, key)))
}

#[test]
fn icon_button_from_el_keeps_metrics_chrome_a11y_and_disabled_state() {
    #[derive(Default)]
    struct App {
        presses: usize,
        disabled_presses: usize,
        mask: Option<Pixels>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = distinct_kit();
        let swatch = el().key("swatch").size(12.0, 12.0).radius(3.0).fill(SWATCH);
        let mask_glyph = el()
            .key("mask")
            .size(16.0, 16.0)
            .pixels(s.mask.as_ref().unwrap())
            .pixels_tint(TEXT_BASE);
        col()
            .gap(8.0)
            .child(
                IconButton::from_el(swatch)
                    .control_size(ControlSize::Large)
                    .variant(IconButtonVariant::Neutral)
                    .label("Accent")
                    .help("Pick accent colour")
                    .on_press(|s: &mut App| s.presses += 1)
                    .build(&k)
                    .key("swatch-btn"),
            )
            .child(
                IconButton::from_el(mask_glyph)
                    .variant(IconButtonVariant::Ghost)
                    .label("Raster icon")
                    .build(&k)
                    .key("pixels-btn"),
            )
            .child(
                IconButton::from_el(el().key("dis-swatch").size(12.0, 12.0).fill(SWATCH))
                    .label("Disabled swatch")
                    .disabled(true)
                    .on_press(|s: &mut App| s.disabled_presses += 1)
                    .build(&k)
                    .key("dis-btn"),
            )
    }

    let mask = Pixels::from_rgba(4, 4, vec![255; 4 * 4 * 4]);
    let app = App { mask: Some(mask), ..App::default() };
    let mut rt = Runtime::new(app, view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);

    let k = distinct_kit();
    let els = rt.elements();
    let find = |key: &str| els.iter().find(|e| e.key.as_deref() == Some(key)).unwrap_or_else(|| panic!("missing {key}"));

    // Large IconButton::from_el gets Large metrics (28x28), neutral surface/elevation, centred swatch.
    let btn = find("swatch-btn");
    let sw = find("swatch");
    let large = k.icon_button_metrics(ControlSize::Large);
    assert_eq!(btn.rect[2], large.size);
    assert_eq!(btn.rect[3], large.size);
    assert_eq!(btn.fill, k.c.bg_button_neutral);
    assert!(btn.focusable);
    assert_eq!(btn.layer_opacity, 1.0);
    assert_eq!(sw.fill, SWATCH);
    assert!(((sw.rect[0] + sw.rect[2] * 0.5) - (btn.rect[0] + btn.rect[2] * 0.5)).abs() < 0.5);
    assert!(((sw.rect[1] + sw.rect[3] * 0.5) - (btn.rect[1] + btn.rect[3] * 0.5)).abs() < 0.5);

    // Rasterized El::pixels glyph sits centred inside regular IconButton (24x24).
    let pbtn = find("pixels-btn");
    let pglyph = find("mask");
    let regular = k.icon_button_metrics(ControlSize::Regular);
    assert_eq!(pbtn.rect[2], regular.size);
    assert_eq!(pbtn.rect[3], regular.size);
    assert_eq!(pbtn.fill, Color::TRANSPARENT);
    assert!(((pglyph.rect[0] + pglyph.rect[2] * 0.5) - (pbtn.rect[0] + pbtn.rect[2] * 0.5)).abs() < 0.5);

    // Accessibility: button is named "Accent" and its custom glyph stays hidden from the a11y tree.
    let a11y = rt.accessibility_json();
    let a11y_btn = find_a11y(&a11y, "swatch-btn").expect("swatch-btn in a11y tree");
    assert_eq!(a11y_btn["role"], "button");
    assert_eq!(a11y_btn["name"], "Accent");
    assert!(find_a11y(&a11y, "swatch").is_none(), "custom glyph stays out of a11y tree");

    // Disabled dims to 0.5, drops focus and press.
    let dis = find("dis-btn");
    assert_eq!(dis.layer_opacity, 0.5);
    assert!(!dis.focusable);

    let (x, y) = rt.find("swatch-btn").unwrap();
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    let (dx, dy) = rt.find("dis-btn").unwrap();
    rt.pointer_down(dx, dy);
    rt.pointer_up(dx, dy);
    rt.frame(0.016);
    assert_eq!(rt.state.presses, 1);
    assert_eq!(rt.state.disabled_presses, 0);
}

#[test]
fn button_leading_and_trailing_place_slots_and_keep_defaults() {
    #[derive(Default)]
    struct App {
        rtl: bool,
        presses: usize,
        disabled_presses: usize,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = distinct_kit();
        let dir = if s.rtl { Direction::Rtl } else { Direction::Ltr };
        col()
            .dir(dir)
            .gap(8.0)
            .child(
                Button::new("Save")
                    .leading(el().key("lead").size(12.0, 12.0).fill(SWATCH))
                    .trailing(el().key("trail").size(10.0, 10.0).fill(DANGER_FG))
                    .on_press(|s: &mut App| s.presses += 1)
                    .build(&k)
                    .key("slotted"),
            )
            .child(
                Button::new("Both")
                    .leading(el().key("both-lead").size(10.0, 10.0).fill(SWATCH))
                    .icon(k.glyph.check)
                    .trailing(el().key("both-trail").size(10.0, 10.0).fill(DANGER_FG))
                    .build(&k)
                    .key("both"),
            )
            .child(
                Button::new("Rolling")
                    .rolling("roll-key")
                    .leading(el().key("roll-lead").size(10.0, 10.0).fill(SWATCH))
                    .trailing(el().key("roll-trail").size(10.0, 10.0).fill(DANGER_FG))
                    .build(&k)
                    .key("rolling"),
            )
            .child(
                Button::new("Disabled")
                    .leading(el().key("dis-lead").size(10.0, 10.0).fill(SWATCH))
                    .disabled(true)
                    .on_press(|s: &mut App| s.disabled_presses += 1)
                    .build(&k)
                    .key("disabled"),
            )
            .child(Button::new("Plain").build(&k).key("plain"))
    }

    let mut rt = Runtime::new(App::default(), view, (300.0, 260.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);

    let k = distinct_kit();
    let els = rt.elements();
    let find = |key: &str| els.iter().find(|e| e.key.as_deref() == Some(key)).unwrap_or_else(|| panic!("missing {key}"));
    let child_of = |parent_key: &str, child_key: &str| {
        let path = format!("{}/{child_key}", find(parent_key).path);
        els.iter().find(|e| e.path == path).unwrap_or_else(|| panic!("missing {path}"))
    };

    // Standard metrics preserved on slotted button and LTR order: lead < label < trail.
    let slotted = find("slotted");
    assert_eq!(slotted.rect[3], k.button_metrics(ControlSize::Regular).height);
    assert_eq!(slotted.fill, k.c.bg_button_neutral);
    let lead = child_of("slotted", "lead");
    let label = child_of("slotted", "label");
    let trail = child_of("slotted", "trail");
    assert!(lead.rect[0] < label.rect[0] && label.rect[0] < trail.rect[0], "LTR order: lead < label < trail");

    // Combining leading + icon + trailing preserves all slots in order.
    let b_lead = child_of("both", "both-lead");
    let b_icon = child_of("both", "icon");
    let b_label = child_of("both", "label");
    let b_trail = child_of("both", "both-trail");
    assert!(b_lead.rect[0] < b_icon.rect[0] && b_icon.rect[0] < b_label.rect[0] && b_label.rect[0] < b_trail.rect[0]);

    // Rolling button carries leading and trailing slots.
    let _ = child_of("rolling", "roll-lead");
    let _ = child_of("rolling", "roll-trail");

    // Plain default keeps only its label child and unchanged height.
    let plain_path = find("plain").path.clone();
    let plain_children: Vec<_> = els.iter().filter(|e| e.path.starts_with(&format!("{plain_path}/"))).collect();
    assert_eq!(plain_children.len(), 1);
    assert_eq!(plain_children[0].key.as_deref(), Some("label"));

    // Leading and trailing stay out of the accessibility tree.
    let a11y = rt.accessibility_json();
    let a11y_slotted = find_a11y(&a11y, "slotted").expect("slotted in a11y tree");
    assert_eq!(a11y_slotted["role"], "button");
    assert_eq!(a11y_slotted["name"], "Save");
    assert!(find_a11y(&a11y, "lead").is_none());
    assert!(find_a11y(&a11y, "trail").is_none());

    // Disabled dims to 0.5 and drops clicks; enabled fires on_press.
    assert_eq!(find("disabled").layer_opacity, 0.5);
    assert!(!find("disabled").focusable);
    let (sx, sy) = rt.find("slotted").unwrap();
    rt.pointer_down(sx, sy);
    rt.pointer_up(sx, sy);
    let (dx, dy) = rt.find("disabled").unwrap();
    rt.pointer_down(dx, dy);
    rt.pointer_up(dx, dy);
    rt.frame(0.016);
    assert_eq!(rt.state.presses, 1);
    assert_eq!(rt.state.disabled_presses, 0);

    // RTL flips inline order: trail < label < lead.
    rt.state.rtl = true;
    rt.frame(0.032);
    rt.settle_all();
    rt.frame(0.032);
    let els_rtl = rt.elements();
    let find_rtl = |parent: &str, child: &str| {
        let p = &els_rtl.iter().find(|e| e.key.as_deref() == Some(parent)).unwrap().path;
        let path = format!("{p}/{child}");
        els_rtl.iter().find(|e| e.path == path).unwrap()
    };
    let r_lead = find_rtl("slotted", "lead");
    let r_label = find_rtl("slotted", "label");
    let r_trail = find_rtl("slotted", "trail");
    assert!(r_trail.rect[0] < r_label.rect[0] && r_label.rect[0] < r_lead.rect[0], "RTL order: trail < label < lead");
}

#[test]
fn ghost_danger_icon_button_stays_ghost_at_rest_and_turns_danger_on_hover_and_press() {
    #[derive(Default)]
    struct App {
        presses: usize,
        disabled_presses: usize,
    }

    fn view(_: &App, _: &mut Cx<App>) -> El {
        let k = distinct_kit();
        col()
            .gap(8.0)
            .child(
                // Row with its own hover_group: hovering the row outside the delete button must
                // leave the button neutral/ghost until the button itself is hovered.
                row()
                    .key("row")
                    .w(160.0)
                    .h(32.0)
                    .px(8.0)
                    .gap(8.0)
                    .center_y()
                    .hover_group()
                    .child(text("Layer 1").key("row-label").grow(1.0))
                    .child(
                        IconButton::new(k.glyph.close)
                            .variant(IconButtonVariant::GhostDanger)
                            .label("Delete layer")
                            .on_press(|s: &mut App| s.presses += 1)
                            .build(&k)
                            .key("gd-live"),
                    ),
            )
            .child(
                IconButton::new(k.glyph.close)
                    .variant(IconButtonVariant::GhostDanger)
                    .state(State::Hover)
                    .label("Hover")
                    .build(&k)
                    .key("gd-hover"),
            )
            .child(
                IconButton::new(k.glyph.close)
                    .variant(IconButtonVariant::GhostDanger)
                    .state(State::Pressed)
                    .label("Pressed")
                    .build(&k)
                    .key("gd-pressed"),
            )
            .child(
                IconButton::new(k.glyph.close)
                    .variant(IconButtonVariant::GhostDanger)
                    .pressed(true)
                    .label("Active")
                    .build(&k)
                    .key("gd-active"),
            )
            .child(
                IconButton::new(k.glyph.close)
                    .variant(IconButtonVariant::GhostDanger)
                    .disabled(true)
                    .label("Disabled")
                    .on_press(|s: &mut App| s.disabled_presses += 1)
                    .build(&k)
                    .key("gd-disabled"),
            )
            .child(
                IconButton::new(k.glyph.close)
                    .variant(IconButtonVariant::GhostDanger)
                    .pressed(true)
                    .disabled(true)
                    .label("Active disabled")
                    .on_press(|s: &mut App| s.disabled_presses += 1)
                    .build(&k)
                    .key("gd-active-disabled"),
            )
            .child(
                IconButton::from_el(el().key("gd-el-swatch").size(12.0, 12.0).fill(SWATCH))
                    .variant(IconButtonVariant::GhostDanger)
                    .state(State::Hover)
                    .label("Custom danger hover")
                    .build(&k)
                    .key("gd-el-hover"),
            )
            .child(
                IconButton::from_el(text("x").key("gd-el-glyph").color(SWATCH))
                    .variant(IconButtonVariant::GhostDanger)
                    .label("Custom danger live")
                    .build(&k)
                    .key("gd-el-live"),
            )
    }

    let k = distinct_kit();
    let mut rt = Runtime::new(App::default(), view, (200.0, 320.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);

    let icon_color = |rt: &Runtime<App>, key: &str| {
        let els = rt.elements();
        let parent = els.iter().find(|e| e.key.as_deref() == Some(key)).unwrap();
        let path = format!("{}/icon", parent.path);
        els.iter().find(|e| e.path == path).unwrap().text_color
    };

    // Rest: transparent fill, no shadows/ring, muted icon, unfaded, focusable.
    let els = rt.elements();
    let find = |key: &str| els.iter().find(|e| e.key.as_deref() == Some(key)).unwrap();
    let live = find("gd-live");
    assert_eq!(live.fill, Color::TRANSPARENT);
    assert_eq!(icon_color(&rt, "gd-live"), Some(ICON_MUTED));
    assert!(rt.presented_pose("gd-live").unwrap().shadows().is_empty());
    assert_eq!(live.layer_opacity, 1.0);
    assert!(live.focusable);

    // Forced Hover: danger.bg fill, danger.fg icon, no border ring.
    assert_eq!(find("gd-hover").fill, over(DANGER_BG, Color::TRANSPARENT));
    assert_eq!(icon_color(&rt, "gd-hover"), Some(DANGER_FG));
    assert!(rt.presented_pose("gd-hover").unwrap().shadows().is_empty());

    // Forced Pressed: over(pressed, danger.bg) fill, danger.fg icon.
    let expected_pressed = over(k.c.pressed, DANGER_BG);
    assert_eq!(find("gd-pressed").fill, over(expected_pressed, Color::TRANSPARENT));
    assert_eq!(icon_color(&rt, "gd-pressed"), Some(DANGER_FG));

    // Active toggle (pressed(true)) holds pressed danger fill and danger.fg icon.
    assert_eq!(find("gd-active").fill, expected_pressed);
    assert_eq!(icon_color(&rt, "gd-active"), Some(DANGER_FG));

    // Plain disabled stays transparent with muted icon and 0.5 opacity.
    let dis = find("gd-disabled");
    assert_eq!(dis.fill, Color::TRANSPARENT);
    assert_eq!(icon_color(&rt, "gd-disabled"), Some(ICON_MUTED));
    assert_eq!(dis.layer_opacity, 0.5);
    assert!(!dis.focusable);

    // Active disabled matches Ghost/GhostMuted: holds pressed danger surface and icon, dimmed at 0.5.
    let act_dis = find("gd-active-disabled");
    assert_eq!(act_dis.fill, expected_pressed);
    assert_eq!(icon_color(&rt, "gd-active-disabled"), Some(DANGER_FG));
    assert_eq!(act_dis.layer_opacity, 0.5);
    assert!(!act_dis.focusable);

    // Custom El glyph on GhostDanger gets danger.bg on Hover while keeping its own colours.
    assert_eq!(find("gd-el-hover").fill, over(DANGER_BG, Color::TRANSPARENT));
    assert_eq!(find("gd-el-swatch").fill, SWATCH);
    assert_eq!(find("gd-el-glyph").text_color, Some(SWATCH));

    // Live hover over the enclosing row (outside the button) keeps the button neutral/muted.
    let (lx, ly) = rt.find("row-label").unwrap();
    rt.pointer_move(lx, ly);
    rt.frame(0.016);
    rt.settle_all();
    rt.frame(0.016);
    assert_eq!(icon_color(&rt, "gd-live"), Some(ICON_MUTED), "row hover must not tint delete icon red");

    // Live hover over the GhostDanger button itself tints the icon to danger.fg.
    let (bx, by) = rt.find("gd-live").unwrap();
    rt.pointer_move(bx, by);
    rt.frame(0.032);
    rt.settle_all();
    rt.frame(0.032);
    assert_eq!(icon_color(&rt, "gd-live"), Some(DANGER_FG), "hovering GhostDanger tints icon to danger.fg");

    // Live hover and press on a custom El GhostDanger button keep the custom El's own colour.
    let (ex, ey) = rt.find("gd-el-live").unwrap();
    rt.pointer_move(ex, ey);
    rt.frame(0.048);
    rt.settle_all();
    rt.frame(0.048);
    let el_glyph_color = |rt: &Runtime<App>| {
        rt.elements().into_iter().find(|e| e.key.as_deref() == Some("gd-el-glyph")).unwrap().text_color
    };
    assert_eq!(el_glyph_color(&rt), Some(SWATCH), "hovering GhostDanger leaves custom El colour unchanged");
    rt.pointer_down(ex, ey);
    rt.frame(0.064);
    rt.settle_all();
    rt.frame(0.064);
    assert_eq!(el_glyph_color(&rt), Some(SWATCH), "pressing GhostDanger leaves custom El colour unchanged");
    rt.pointer_up(ex, ey);

    // Leaving the button returns the icon to muted.
    rt.pointer_move(lx, ly);
    rt.frame(0.5);
    rt.settle_all();
    rt.frame(0.5);
    assert_eq!(icon_color(&rt, "gd-live"), Some(ICON_MUTED), "leaving GhostDanger restores muted icon");

    // Clicking live fires on_press; clicking disabled buttons does not.
    rt.pointer_move(bx, by);
    rt.pointer_down(bx, by);
    rt.pointer_up(bx, by);
    let (dx, dy) = rt.find("gd-disabled").unwrap();
    rt.pointer_down(dx, dy);
    rt.pointer_up(dx, dy);
    let (adx, ady) = rt.find("gd-active-disabled").unwrap();
    rt.pointer_down(adx, ady);
    rt.pointer_up(adx, ady);
    rt.frame(0.55);
    assert_eq!(rt.state.presses, 1);
    assert_eq!(rt.state.disabled_presses, 0);
}

#[test]
fn icon_button_from_el_with_passes_resolved_ink_across_variants_and_states() {
    let k = distinct_kit();
    let collect = |configure: fn(IconButton) -> IconButton, kit: &Kit| -> Vec<Color> {
        let seen = Rc::new(RefCell::new(Vec::new()));
        let sink = Rc::clone(&seen);
        let _built = configure(IconButton::from_el_with(move |ink| {
            sink.borrow_mut().push(ink);
            el().size(14.0, 14.0).fill(ink)
        }))
        .label("Action")
        .build(kit);
        seen.borrow().clone()
    };

    assert_eq!(collect(|b| b.variant(IconButtonVariant::Neutral), &k), vec![TEXT_BASE]);
    assert_eq!(collect(|b| b.variant(IconButtonVariant::Danger), &k), vec![DANGER_FG]);
    assert_eq!(collect(|b| b.variant(IconButtonVariant::Contrast), &k), vec![k.c.submit_icon]);
    assert_eq!(collect(|b| b.variant(IconButtonVariant::Submit), &k), vec![k.c.submit_icon]);
    assert_eq!(collect(|b| b.variant(IconButtonVariant::Ghost), &k), vec![TEXT_BASE]);
    assert_eq!(collect(|b| b.variant(IconButtonVariant::GhostMuted), &k), vec![ICON_MUTED]);
    assert_eq!(
        collect(|b| b.variant(IconButtonVariant::GhostMuted).state(State::Pressed), &k),
        vec![k.c.icon_base]
    );
    assert_eq!(
        collect(|b| b.variant(IconButtonVariant::GhostMuted).expanded(true), &k),
        vec![k.c.icon_base]
    );

    // Live inactive GhostDanger invokes the callback twice: rest ink then danger.fg.
    assert_eq!(
        collect(|b| b.variant(IconButtonVariant::GhostDanger), &k),
        vec![ICON_MUTED, DANGER_FG]
    );
    // Forced states, disabled, and active toggles invoke the callback once with that state's ink.
    assert_eq!(
        collect(|b| b.variant(IconButtonVariant::GhostDanger).state(State::Hover), &k),
        vec![DANGER_FG]
    );
    assert_eq!(
        collect(|b| b.variant(IconButtonVariant::GhostDanger).state(State::Pressed), &k),
        vec![DANGER_FG]
    );
    assert_eq!(
        collect(|b| b.variant(IconButtonVariant::GhostDanger).state(State::Focus), &k),
        vec![ICON_MUTED]
    );
    assert_eq!(
        collect(|b| b.variant(IconButtonVariant::GhostDanger).disabled(true), &k),
        vec![ICON_MUTED]
    );
    assert_eq!(
        collect(|b| b.variant(IconButtonVariant::GhostDanger).pressed(true), &k),
        vec![DANGER_FG]
    );
    assert_eq!(
        collect(|b| b.variant(IconButtonVariant::GhostDanger).expanded(true), &k),
        vec![DANGER_FG]
    );
    assert_eq!(
        collect(|b| b.variant(IconButtonVariant::GhostDanger).pressed(true).disabled(true), &k),
        vec![DANGER_FG]
    );

    // When a theme sets icon_muted == danger.fg, live GhostDanger avoids duplicating the glyph.
    let mut same_ink_kit = distinct_kit();
    same_ink_kit.c.icon_muted = DANGER_FG;
    assert_eq!(
        collect(|b| b.variant(IconButtonVariant::GhostDanger), &same_ink_kit),
        vec![DANGER_FG]
    );
}

#[test]
fn icon_button_from_el_with_ghost_danger_cross_fades_on_live_hover_and_press() {
    #[derive(Default)]
    struct App {
        presses: usize,
        pixel_presses: usize,
        disabled_presses: usize,
        mask: Option<Pixels>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = distinct_kit();
        let mut trans_kit = distinct_kit();
        trans_kit.c.danger.bg = Color::TRANSPARENT;
        let mask = s.mask.as_ref().unwrap().clone();
        col()
            .gap(8.0)
            .child(
                // Enclosing hover_group row: hovering the row or tab-focusing the button must not
                // leak red hover tint into the button's own custom glyph.
                row()
                    .key("row")
                    .w(180.0)
                    .h(32.0)
                    .px(8.0)
                    .gap(8.0)
                    .center_y()
                    .hover_group()
                    .child(text("Layer 1").key("row-label").grow(1.0))
                    .child(
                        IconButton::from_el_with(|ink| {
                            el().key("custom-glyph").size(12.0, 12.0).radius(2.0).fill(ink)
                        })
                        .variant(IconButtonVariant::GhostDanger)
                        .label("Delete item")
                        .on_press(|s: &mut App| s.presses += 1)
                        .build(&k)
                        .key("gd-live"),
                    ),
            )
            .child(
                // Even when danger.bg is transparent, hover_group_pointer isolates the button.
                row()
                    .key("row-trans")
                    .w(180.0)
                    .h(32.0)
                    .px(8.0)
                    .gap(8.0)
                    .center_y()
                    .hover_group()
                    .child(text("Layer 2").key("row-trans-label").grow(1.0))
                    .child(
                        IconButton::from_el_with(|ink| {
                            el().key("custom-glyph").size(12.0, 12.0).fill(ink)
                        })
                        .variant(IconButtonVariant::GhostDanger)
                        .label("Delete transparent")
                        .build(&trans_kit)
                        .key("gd-trans"),
                    ),
            )
            .child(
                IconButton::from_el_with(move |ink| {
                    el().key("mask").size(16.0, 16.0).pixels(&mask).pixels_tint(ink)
                })
                .control_size(ControlSize::Large)
                .variant(IconButtonVariant::GhostDanger)
                .label("Delete raster")
                .on_press(|s: &mut App| s.pixel_presses += 1)
                .build(&k)
                .key("gd-pixels"),
            )
            .child(
                IconButton::from_el_with(|ink| el().key("single").size(12.0, 12.0).fill(ink))
                    .variant(IconButtonVariant::GhostDanger)
                    .pressed(true)
                    .label("Active danger")
                    .build(&k)
                    .key("gd-active"),
            )
            .child(
                IconButton::from_el_with(|ink| el().key("single").size(12.0, 12.0).fill(ink))
                    .variant(IconButtonVariant::GhostDanger)
                    .disabled(true)
                    .label("Disabled danger")
                    .on_press(|s: &mut App| s.disabled_presses += 1)
                    .build(&k)
                    .key("gd-disabled"),
            )
    }

    let mask = Pixels::from_rgba(4, 4, vec![255; 4 * 4 * 4]);
    let app = App { mask: Some(mask), ..App::default() };
    let mut rt = Runtime::new(app, view, (240.0, 320.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);

    let find_key = |rt: &Runtime<App>, key: &str| {
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("missing {key}"))
    };
    let find_sub = |rt: &Runtime<App>, parent_key: &str, suffix: &str| {
        let p = find_key(rt, parent_key).path;
        let full = format!("{p}/{suffix}");
        rt.elements()
            .into_iter()
            .find(|e| e.path == full)
            .unwrap_or_else(|| panic!("missing {full}"))
    };

    // Rest state: rest layer visible (ICON_MUTED), hover layer hidden (DANGER_FG), both centred.
    let btn = find_key(&rt, "gd-live");
    let rest_g = find_sub(&rt, "gd-live", "glyph-rest/custom-glyph");
    let hover_g = find_sub(&rt, "gd-live", "glyph-hover/custom-glyph");
    assert_eq!(rest_g.fill, ICON_MUTED);
    assert_eq!(hover_g.fill, DANGER_FG);
    assert_eq!(rest_g.opacity, 1.0);
    assert_eq!(hover_g.opacity, 0.0);
    for g in [&rest_g, &hover_g] {
        assert!(((g.rect[0] + g.rect[2] * 0.5) - (btn.rect[0] + btn.rect[2] * 0.5)).abs() < 0.5);
        assert!(((g.rect[1] + g.rect[3] * 0.5) - (btn.rect[1] + btn.rect[3] * 0.5)).abs() < 0.5);
    }

    // Active and disabled GhostDanger mount a single direct child (no cross-fade wrapper).
    assert_eq!(find_sub(&rt, "gd-active", "single").fill, DANGER_FG);
    assert_eq!(find_sub(&rt, "gd-disabled", "single").fill, ICON_MUTED);
    assert_eq!(find_key(&rt, "gd-disabled").layer_opacity, 0.5);
    assert!(!find_key(&rt, "gd-disabled").focusable);

    // Accessibility tree names the button and omits both custom glyph layers.
    let a11y = rt.accessibility_json();
    let a11y_btn = find_a11y(&a11y, "gd-live").expect("gd-live in a11y tree");
    assert_eq!(a11y_btn["role"], "button");
    assert_eq!(a11y_btn["name"], "Delete item");
    assert!(find_a11y(&a11y, "glyph-rest").is_none());
    assert!(find_a11y(&a11y, "glyph-hover").is_none());
    assert!(find_a11y(&a11y, "custom-glyph").is_none());

    // Keyboard focus inside the hover_group row does not prematurely tint the danger glyph.
    rt.key(KeyEvent::from(Key::Tab));
    rt.frame(0.016);
    rt.settle_all();
    rt.frame(0.016);
    assert!(find_key(&rt, "gd-live").focused, "Tab reaches gd-live");
    assert_eq!(find_sub(&rt, "gd-live", "glyph-rest/custom-glyph").opacity, 1.0);
    assert_eq!(find_sub(&rt, "gd-live", "glyph-hover/custom-glyph").opacity, 0.0);

    // Hovering the enclosing row outside the button keeps the rest glyph visible.
    let (lx, ly) = rt.find("row-label").unwrap();
    rt.pointer_move(lx, ly);
    rt.frame(0.032);
    rt.settle_all();
    rt.frame(0.032);
    assert_eq!(find_sub(&rt, "gd-live", "glyph-rest/custom-glyph").opacity, 1.0);
    assert_eq!(find_sub(&rt, "gd-live", "glyph-hover/custom-glyph").opacity, 0.0);

    // Hovering the button cross-fades to the danger glyph; pressing keeps it danger and clicks.
    let (bx, by) = rt.find("gd-live").unwrap();
    rt.pointer_move(bx, by);
    rt.frame(0.048);
    rt.settle_all();
    rt.frame(0.048);
    assert_eq!(find_sub(&rt, "gd-live", "glyph-rest/custom-glyph").opacity, 0.0);
    assert_eq!(find_sub(&rt, "gd-live", "glyph-hover/custom-glyph").opacity, 1.0);
    rt.pointer_down(bx, by);
    rt.frame(0.064);
    rt.settle_all();
    rt.frame(0.064);
    assert_eq!(find_sub(&rt, "gd-live", "glyph-rest/custom-glyph").opacity, 0.0);
    assert_eq!(find_sub(&rt, "gd-live", "glyph-hover/custom-glyph").opacity, 1.0);
    rt.pointer_up(bx, by);
    rt.frame(0.08);
    assert_eq!(rt.state.presses, 1);

    // Leaving the button restores the rest glyph.
    rt.pointer_move(lx, ly);
    rt.frame(0.2);
    rt.settle_all();
    rt.frame(0.2);
    assert_eq!(find_sub(&rt, "gd-live", "glyph-rest/custom-glyph").opacity, 1.0);
    assert_eq!(find_sub(&rt, "gd-live", "glyph-hover/custom-glyph").opacity, 0.0);

    // Transparent danger.bg theme still isolates row hover and swaps on direct button hover.
    let (tlx, tly) = rt.find("row-trans-label").unwrap();
    rt.pointer_move(tlx, tly);
    rt.frame(0.25);
    rt.settle_all();
    rt.frame(0.25);
    assert_eq!(find_sub(&rt, "gd-trans", "glyph-rest/custom-glyph").opacity, 1.0);
    assert_eq!(find_sub(&rt, "gd-trans", "glyph-hover/custom-glyph").opacity, 0.0);
    let (tbx, tby) = rt.find("gd-trans").unwrap();
    rt.pointer_move(tbx, tby);
    rt.frame(0.3);
    rt.settle_all();
    rt.frame(0.3);
    assert_eq!(find_sub(&rt, "gd-trans", "glyph-rest/custom-glyph").opacity, 0.0);
    assert_eq!(find_sub(&rt, "gd-trans", "glyph-hover/custom-glyph").opacity, 1.0);

    // Large El::pixels + pixels_tint custom glyph keeps Large metrics, cross-fades, and fires.
    let k = distinct_kit();
    let large = k.icon_button_metrics(ControlSize::Large);
    let pbtn = find_key(&rt, "gd-pixels");
    assert_eq!(pbtn.rect[2], large.size);
    assert_eq!(pbtn.rect[3], large.size);
    let (px, py) = rt.find("gd-pixels").unwrap();
    rt.pointer_move(px, py);
    rt.frame(0.35);
    rt.settle_all();
    rt.frame(0.35);
    assert_eq!(find_sub(&rt, "gd-pixels", "glyph-rest/mask").opacity, 0.0);
    assert_eq!(find_sub(&rt, "gd-pixels", "glyph-hover/mask").opacity, 1.0);
    rt.pointer_down(px, py);
    rt.pointer_up(px, py);

    // Disabled button ignores clicks.
    let (dx, dy) = rt.find("gd-disabled").unwrap();
    rt.pointer_down(dx, dy);
    rt.pointer_up(dx, dy);
    rt.frame(0.4);
    assert_eq!(rt.state.pixel_presses, 1);
    assert_eq!(rt.state.disabled_presses, 0);
}
