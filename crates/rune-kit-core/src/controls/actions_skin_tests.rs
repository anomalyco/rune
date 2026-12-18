use std::{cell::RefCell, rc::Rc};

use rune::{Color, Cx, El, Env, PaintCommand, Runtime, col, el, text};

use super::*;
use crate::{FocusRingMetrics, over};

const fn rgb(r: f32, g: f32, b: f32) -> Color {
    Color { r, g, b, a: 1.0 }
}

const CUSTOM_FILL: Color = rgb(0.12, 0.56, 0.28);
const CUSTOM_HOVER: Color = Color { r: 0.20, g: 0.72, b: 0.38, a: 0.35 };
const CUSTOM_PRESSED: Color = Color { r: 0.08, g: 0.38, b: 0.18, a: 0.55 };
const CUSTOM_INK: Color = rgb(0.98, 0.99, 0.96);
const CUSTOM_ICON: Color = rgb(0.84, 0.98, 0.88);
const CUSTOM_RING: Color = rgb(0.06, 0.42, 0.20);
const ALT_FILL: Color = rgb(0.76, 0.16, 0.20);
const ALT_INK: Color = rgb(1.0, 0.95, 0.95);
const ALT_ICON: Color = rgb(0.96, 0.82, 0.84);
const FOCUS_COLOR: Color = rgb(0.25, 0.55, 0.98);

fn skin_test_kit() -> Kit {
    let mut k = Kit::neutral(true);
    k.c.border_focus = FOCUS_COLOR;
    k.c.icon_base = rgb(0.84, 0.86, 0.88);
    k.c.icon_muted = rgb(0.50, 0.52, 0.56);
    k.metrics.focus_ring = Some(FocusRingMetrics::inset(1.5));
    k
}

fn custom_green_skin(k: &Kit) -> ButtonSkin {
    ButtonSkin::for_variant(k, ButtonVariant::Contrast)
        .fill(CUSTOM_FILL)
        .hover(CUSTOM_HOVER)
        .pressed(CUSTOM_PRESSED)
        .ink(CUSTOM_INK)
        .icon(CUSTOM_ICON)
        .ring(Some((1.0, CUSTOM_RING)))
        .sheen(None)
        .shadows(Vec::new())
        .disabled_opacity(0.35)
}

fn find_key<'a>(els: &'a [rune::runtime::ElementInfo], key: &str) -> &'a rune::runtime::ElementInfo {
    els.iter().find(|e| e.key.as_deref() == Some(key)).unwrap_or_else(|| panic!("missing {key}"))
}

fn find_sub<'a>(
    els: &'a [rune::runtime::ElementInfo],
    parent_key: &str,
    child_key: &str,
) -> &'a rune::runtime::ElementInfo {
    let path = format!("{}/{child_key}", find_key(els, parent_key).path);
    els.iter().find(|e| e.path == path).unwrap_or_else(|| panic!("missing {path}"))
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
fn button_custom_skin_overrides_colors_while_keeping_kit_metrics_and_focus_ring() {
    #[derive(Default)]
    struct App {
        enabled_presses: usize,
        disabled_presses: usize,
    }

    fn view(_: &App, _: &mut Cx<App>) -> El {
        let k = skin_test_kit();
        let green = custom_green_skin(&k);
        col()
            .padding(12.0)
            .gap(8.0)
            .child(
                Button::new("Accept")
                    .control_size(ControlSize::Regular)
                    .icon(k.glyph.check)
                    .shortcut("F5")
                    .show_shortcut()
                    .skin(green.clone())
                    .on_press(|s: &mut App| s.enabled_presses += 1)
                    .build(&k)
                    .key("custom-rest"),
            )
            .child(
                Button::new("Accept")
                    .control_size(ControlSize::Regular)
                    .icon(k.glyph.check)
                    .variant(ButtonVariant::Contrast)
                    .build(&k)
                    .key("default-contrast"),
            )
            .child(
                Button::new("Accept hover")
                    .control_size(ControlSize::Regular)
                    .skin(green.clone())
                    .state(State::Hover)
                    .build(&k)
                    .key("custom-hover"),
            )
            .child(
                Button::new("Accept pressed")
                    .control_size(ControlSize::Regular)
                    .skin(green.clone())
                    .state(State::Pressed)
                    .build(&k)
                    .key("custom-pressed"),
            )
            .child(
                Button::new("Accept focus")
                    .control_size(ControlSize::Regular)
                    .skin(green.clone())
                    .state(State::Focus)
                    .build(&k)
                    .key("custom-focus"),
            )
            .child(
                Button::new("Accept disabled")
                    .control_size(ControlSize::Regular)
                    .skin(green.clone())
                    .disabled(true)
                    .on_press(|s: &mut App| s.disabled_presses += 1)
                    .build(&k)
                    .key("custom-disabled"),
            )
            .child(
                Button::new("Mini")
                    .control_size(ControlSize::Mini)
                    .skin(green.clone())
                    .build(&k)
                    .key("custom-mini"),
            )
            .child(
                Button::new("Small")
                    .control_size(ControlSize::Small)
                    .skin(green.clone())
                    .build(&k)
                    .key("custom-small"),
            )
            .child(
                Button::new("Large")
                    .control_size(ControlSize::Large)
                    .skin(green)
                    .build(&k)
                    .key("custom-large"),
            )
    }

    let mut rt = Runtime::new(App::default(), view, (420.0, 420.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.settle_all();
    let snap = rt.frame_snapshot(0.0);
    let els = rt.elements();
    let k = skin_test_kit();

    // Custom skin replaces fill, hover, pressed, ink, icon, inline shortcut tint, ring, and disabled alpha.
    let rest = find_key(&els, "custom-rest");
    assert_eq!(rest.fill, CUSTOM_FILL);
    assert_eq!(find_sub(&els, "custom-rest", "label").text_color, Some(CUSTOM_INK));
    assert_eq!(find_sub(&els, "custom-rest", "icon").text_color, Some(CUSTOM_ICON));
    let sc_color = find_sub(&els, "custom-rest", "shortcut").text_color.expect("shortcut color");
    assert_eq!((sc_color.r, sc_color.g, sc_color.b), (CUSTOM_INK.r, CUSTOM_INK.g, CUSTOM_INK.b));
    assert!((sc_color.a - CUSTOM_INK.a * 0.6).abs() < 1e-5);
    assert_eq!(find_key(&els, "custom-hover").fill, over(CUSTOM_HOVER, CUSTOM_FILL));
    assert_eq!(find_key(&els, "custom-pressed").fill, over(CUSTOM_PRESSED, CUSTOM_FILL));

    let pose = rt.presented_pose("custom-rest").expect("custom-rest pose");
    let ring_shadows = pose.shadows();
    assert_eq!(ring_shadows.len(), 1);
    assert!(ring_shadows[0].inset && ring_shadows[0].spread == 1.0 && ring_shadows[0].blur == 0.0);
    assert_eq!(ring_shadows[0].color, CUSTOM_RING);

    // Exact kit button metrics (height, horizontal padding, corner radius, typography) are preserved.
    for (key, size) in [
        ("custom-mini", ControlSize::Mini),
        ("custom-small", ControlSize::Small),
        ("custom-rest", ControlSize::Regular),
        ("custom-large", ControlSize::Large),
    ] {
        let m = k.button_metrics(size);
        let info = find_key(&els, key);
        assert_eq!(info.rect[3], m.height, "{key} height");
        assert_eq!(info.inset[0], m.padding_x, "{key} left padding");
        assert_eq!(info.inset[2], m.padding_x, "{key} right padding");
        assert_eq!(info.radius, m.radius, "{key} radius");
    }
    let custom_font = find_sub(&els, "custom-rest", "label").text_style.as_ref().expect("custom font");
    let default_font = find_sub(&els, "default-contrast", "label").text_style.as_ref().expect("default font");
    assert_eq!(
        (custom_font.size, custom_font.weight, custom_font.line_height),
        (default_font.size, default_font.weight, default_font.line_height),
    );

    // Default Button without `.skin(...)` stays 100% unchanged.
    let expected_default = ButtonSkin::for_variant(&k, ButtonVariant::Contrast);
    let def = find_key(&els, "default-contrast");
    assert_eq!(def.fill, expected_default.fill);
    assert_eq!(find_sub(&els, "default-contrast", "label").text_color, Some(expected_default.ink));
    assert_eq!(find_sub(&els, "default-contrast", "icon").text_color, Some(expected_default.icon));
    assert_eq!(def.layer_opacity, 1.0);

    // Focus state keeps the kit's focus ring metrics and border_focus colour.
    let focus_idx = els
        .iter()
        .position(|e| e.key.as_deref() == Some("custom-focus"))
        .expect("custom-focus index");
    let fr = k.focus_ring_metrics();
    let outline = snap
        .snapshot
        .commands
        .iter()
        .find_map(|cmd| match cmd {
            PaintCommand::Outline { element_index: Some(ei), width, offset, color, .. } if *ei == focus_idx => {
                Some((*width, *offset, *color))
            }
            _ => None,
        })
        .expect("custom-focus outline command");
    assert_eq!(outline, (fr.width, fr.offset, FOCUS_COLOR));

    // Disabled state applies custom `disabled_opacity`, drops focusability, and ignores clicks.
    let dis = find_key(&els, "custom-disabled");
    assert_eq!(dis.fill, CUSTOM_FILL);
    assert!((dis.layer_opacity - 0.35).abs() < 1e-5);
    assert!(!dis.focusable);

    // Live hover and pointer press work on the custom-skinned button; disabled ignores presses.
    let (rx, ry) = rt.find("custom-rest").unwrap();
    rt.pointer_move(rx, ry);
    rt.frame(0.016);
    rt.settle_all();
    rt.frame(0.032);
    let hovered = rt.elements();
    assert_eq!(find_key(&hovered, "custom-rest").hover, 1.0);
    rt.pointer_down(rx, ry);
    rt.pointer_up(rx, ry);
    let (dx, dy) = rt.find("custom-disabled").unwrap();
    rt.pointer_down(dx, dy);
    rt.pointer_up(dx, dy);
    rt.frame(0.048);
    assert_eq!(rt.state.enabled_presses, 1);
    assert_eq!(rt.state.disabled_presses, 0);
}

#[test]
fn button_skin_with_and_interactions_with_slots_label_with_loading_and_precedence() {
    #[derive(Default)]
    struct App {
        loading_presses: usize,
    }

    let k = skin_test_kit();

    // `skin_with` transforms the resolved active `GhostMuted` skin without requiring `&k` up front.
    let seen_active_base = Rc::new(RefCell::new(None::<ButtonSkin>));
    let seen_clone = Rc::clone(&seen_active_base);
    let _active_gm = Button::new("Active")
        .variant(ButtonVariant::GhostMuted)
        .pressed(true)
        .skin_with(move |s| {
            *seen_clone.borrow_mut() = Some(s.clone());
            s.fill(ALT_FILL).ink(ALT_INK).icon(ALT_ICON)
        })
        .build(&k);
    let active_base = seen_active_base.borrow().clone().expect("skin_with invoked");
    assert_eq!(active_base.fill, k.c.pressed);
    assert_eq!(active_base.ink, k.c.text_base);
    assert_eq!(active_base.icon, k.c.icon_base);

    // Override precedence: `.skin(...)` after `.skin_with(...)` skips the replaced closure.
    let skipped = Rc::new(RefCell::new(0usize));
    let skipped_clone = Rc::clone(&skipped);
    let _replaced = Button::new("Replaced")
        .skin_with(move |s| {
            *skipped_clone.borrow_mut() += 1;
            s.fill(ALT_FILL)
        })
        .skin(custom_green_skin(&k))
        .build(&k);
    assert_eq!(*skipped.borrow(), 0);

    fn view(_: &App, _: &mut Cx<App>) -> El {
        let k = skin_test_kit();
        let green = custom_green_skin(&k);
        col()
            .padding(8.0)
            .gap(8.0)
            .child(
                Button::new("Deploy")
                    .help("Ship release")
                    .shortcut("F6")
                    .variant(ButtonVariant::Contrast)
                    .skin_with(|s| s.fill(ALT_FILL).ink(ALT_INK).icon(ALT_ICON).ring(Some((1.0, CUSTOM_RING))))
                    .leading_with(|c| el().key("lead").size(12.0, 12.0).fill(c))
                    .trailing_with(|c| el().key("trail").size(10.0, 10.0).fill(c))
                    .label_with(|font, ink| text("Deploy now").key("custom-label").font(font).color(ink))
                    .build(&k)
                    .key("slotted-custom"),
            )
            .child(
                Button::new("Saving")
                    .variant(ButtonVariant::Loading)
                    .skin(green.clone())
                    .on_press(|s: &mut App| s.loading_presses += 1)
                    .build(&k)
                    .key("loading-custom"),
            )
            .child(
                Button::new("Saving off")
                    .variant(ButtonVariant::Loading)
                    .skin(green.clone())
                    .disabled(true)
                    .build(&k)
                    .key("loading-disabled"),
            )
            .child(
                Button::new("Precedence")
                    .skin(green)
                    .skin_with(|s| s.fill(ALT_FILL).ink(ALT_INK).icon(ALT_ICON))
                    .build(&k)
                    .key("precedence-with"),
            )
    }

    let mut rt = Runtime::new(App::default(), view, (360.0, 260.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);
    let els = rt.elements();

    // `label_with`, `leading_with`, and `trailing_with` all receive the custom skin's `ink` and `icon`.
    let slotted = find_key(&els, "slotted-custom");
    assert_eq!(slotted.fill, ALT_FILL);
    assert_eq!(find_sub(&els, "slotted-custom", "custom-label").text_color, Some(ALT_INK));
    assert_eq!(find_sub(&els, "slotted-custom", "lead").fill, ALT_ICON);
    assert_eq!(find_sub(&els, "slotted-custom", "trail").fill, ALT_ICON);

    // Accessibility attributes stay intact and internal slots remain hidden.
    let a11y = rt.accessibility_json();
    let node = find_a11y(&a11y, "slotted-custom").expect("slotted-custom in a11y tree");
    assert_eq!(node["role"], "button");
    assert_eq!(node["name"], "Deploy");
    assert_eq!(node["description"], "Ship release");
    assert_eq!(node["shortcut"], "F6");
    assert!(find_a11y(&a11y, "lead").is_none());
    assert!(find_a11y(&a11y, "trail").is_none());
    assert!(find_a11y(&a11y, "custom-label").is_none());

    // `ButtonVariant::Loading` with custom skin keeps non-interactive disabled semantics while applying colours.
    let loading = find_key(&els, "loading-custom");
    assert_eq!(loading.fill, CUSTOM_FILL);
    assert_eq!(find_sub(&els, "loading-custom", "label").text_color, Some(CUSTOM_INK));
    assert_eq!(loading.layer_opacity, 1.0);
    assert!(!loading.focusable);
    let loading_node = find_a11y(&a11y, "loading-custom").expect("loading-custom in a11y tree");
    assert!(
        loading_node["states"]
            .as_array()
            .is_some_and(|arr| arr.iter().any(|s| s == "disabled")),
        "loading button stays disabled in a11y",
    );
    let (lx, ly) = rt.find("loading-custom").unwrap();
    rt.pointer_down(lx, ly);
    rt.pointer_up(lx, ly);
    rt.frame(0.016);
    assert_eq!(rt.state.loading_presses, 0);

    // Explicit `.disabled(true)` on `Loading` with custom skin applies the skin's `disabled_opacity`.
    assert!((find_key(&els, "loading-disabled").layer_opacity - 0.35).abs() < 1e-5);

    // `.skin_with(...)` chained after `.skin(...)` replaces the earlier fixed skin.
    assert_eq!(find_key(&els, "precedence-with").fill, ALT_FILL);
    assert_eq!(find_sub(&els, "precedence-with", "label").text_color, Some(ALT_INK));
}

#[test]
fn icon_button_custom_skin_and_skin_with_keep_metrics_and_override_colors() {
    #[derive(Default)]
    struct App {
        presses: usize,
        disabled_presses: usize,
    }

    fn view(_: &App, _: &mut Cx<App>) -> El {
        let k = skin_test_kit();
        let green = custom_green_skin(&k);
        col()
            .padding(8.0)
            .gap(8.0)
            .child(
                IconButton::new(k.glyph.check)
                    .control_size(ControlSize::Large)
                    .variant(IconButtonVariant::GhostDanger)
                    .skin(green.clone())
                    .label("Approve")
                    .on_press(|s: &mut App| s.presses += 1)
                    .build(&k)
                    .key("icon-custom"),
            )
            .child(
                IconButton::from_el_with(|ink| el().key("glyph").size(12.0, 12.0).fill(ink))
                    .size_px(32.0, 24.0)
                    .skin(green.clone())
                    .state(State::Hover)
                    .label("Approve hover")
                    .build(&k)
                    .key("icon-custom-hover"),
            )
            .child(
                IconButton::new(k.glyph.check)
                    .skin(green)
                    .disabled(true)
                    .label("Approve off")
                    .on_press(|s: &mut App| s.disabled_presses += 1)
                    .build(&k)
                    .key("icon-custom-disabled"),
            )
            .child(
                IconButton::new(k.glyph.check)
                    .variant(IconButtonVariant::Neutral)
                    .skin_with(|s| s.fill(ALT_FILL).icon(ALT_ICON))
                    .label("Reject")
                    .build(&k)
                    .key("icon-skin-with"),
            )
    }

    let mut rt = Runtime::new(App::default(), view, (240.0, 240.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);
    let els = rt.elements();
    let k = skin_test_kit();

    let large = k.icon_button_metrics(ControlSize::Large);
    let custom = find_key(&els, "icon-custom");
    assert_eq!(custom.rect[2], large.size);
    assert_eq!(custom.rect[3], large.size);
    assert_eq!(custom.radius, large.radius);
    assert_eq!(custom.fill, CUSTOM_FILL);
    assert_eq!(find_sub(&els, "icon-custom", "icon").text_color, Some(CUSTOM_ICON));

    // Custom `IconButton::skin` overrides GhostDanger so hovering does not replace the custom icon tint.
    let (ix, iy) = rt.find("icon-custom").unwrap();
    rt.pointer_move(ix, iy);
    rt.frame(0.016);
    rt.settle_all();
    rt.frame(0.032);
    let hovered = rt.elements();
    assert_eq!(find_key(&hovered, "icon-custom").hover, 1.0);
    assert_eq!(find_sub(&hovered, "icon-custom", "icon").text_color, Some(CUSTOM_ICON));

    // `from_el_with` + `size_px` keeps custom dimensions, hover composite, and custom icon ink.
    let hover_el = find_key(&els, "icon-custom-hover");
    assert_eq!(hover_el.rect[2], 32.0);
    assert_eq!(hover_el.rect[3], 24.0);
    assert_eq!(hover_el.fill, over(CUSTOM_HOVER, CUSTOM_FILL));
    assert_eq!(find_sub(&els, "icon-custom-hover", "glyph").fill, CUSTOM_ICON);

    // Disabled IconButton dims to custom `disabled_opacity` and drops presses.
    let dis = find_key(&els, "icon-custom-disabled");
    assert!((dis.layer_opacity - 0.35).abs() < 1e-5);
    assert!(!dis.focusable);
    rt.pointer_down(ix, iy);
    rt.pointer_up(ix, iy);
    let (dx, dy) = rt.find("icon-custom-disabled").unwrap();
    rt.pointer_down(dx, dy);
    rt.pointer_up(dx, dy);
    rt.frame(0.048);
    assert_eq!(rt.state.presses, 1);
    assert_eq!(rt.state.disabled_presses, 0);

    // `IconButton::skin_with` overrides fill and icon while keeping Regular metrics.
    let reg = k.icon_button_metrics(ControlSize::Regular);
    let sw = find_key(&els, "icon-skin-with");
    assert_eq!((sw.rect[2], sw.rect[3], sw.radius), (reg.size, reg.size, reg.radius));
    assert_eq!(sw.fill, ALT_FILL);
    assert_eq!(find_sub(&els, "icon-skin-with", "icon").text_color, Some(ALT_ICON));
}

#[test]
fn custom_skin_preserves_active_toggle_pressed_fill_on_ghost_button_and_icon_button() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let k = skin_test_kit();
        let green = custom_green_skin(&k);
        col()
            .padding(8.0)
            .gap(8.0)
            .child(
                Button::new("Bold")
                    .variant(ButtonVariant::Ghost)
                    .icon(k.glyph.check)
                    .pressed(true)
                    .skin(green.clone())
                    .build(&k)
                    .key("btn-ghost-pressed"),
            )
            .child(
                Button::new("Menu")
                    .variant(ButtonVariant::GhostMuted)
                    .expanded(true)
                    .skin(green.clone())
                    .build(&k)
                    .key("btn-ghost-muted-expanded"),
            )
            .child(
                Button::new("Disabled toggle")
                    .variant(ButtonVariant::Ghost)
                    .pressed(true)
                    .disabled(true)
                    .skin(green.clone())
                    .build(&k)
                    .key("btn-ghost-disabled"),
            )
            .child(
                Button::new("Neutral toggle")
                    .variant(ButtonVariant::Neutral)
                    .pressed(true)
                    .skin(green.clone())
                    .build(&k)
                    .key("btn-neutral-pressed"),
            )
            .child(
                IconButton::new(k.glyph.check)
                    .variant(IconButtonVariant::Ghost)
                    .pressed(true)
                    .skin(green.clone())
                    .label("Pin")
                    .build(&k)
                    .key("icon-ghost-pressed"),
            )
            .child(
                IconButton::new(k.glyph.check)
                    .variant(IconButtonVariant::Outline)
                    .expanded(true)
                    .skin(green.clone())
                    .label("More")
                    .build(&k)
                    .key("icon-outline-expanded"),
            )
            .child(
                IconButton::new(k.glyph.check)
                    .variant(IconButtonVariant::Neutral)
                    .pressed(true)
                    .skin(green)
                    .label("Neutral pin")
                    .build(&k)
                    .key("icon-neutral-pressed"),
            )
    }

    let mut rt = Runtime::new((), view, (320.0, 320.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);
    let els = rt.elements();

    // Active ghost Buttons with fixed `.skin(...)` hold the custom skin's `pressed` fill and keep custom inks.
    assert_eq!(find_key(&els, "btn-ghost-pressed").fill, CUSTOM_PRESSED);
    assert_eq!(find_sub(&els, "btn-ghost-pressed", "label").text_color, Some(CUSTOM_INK));
    assert_eq!(find_sub(&els, "btn-ghost-pressed", "icon").text_color, Some(CUSTOM_ICON));
    assert_eq!(find_key(&els, "btn-ghost-muted-expanded").fill, CUSTOM_PRESSED);
    assert_eq!(find_sub(&els, "btn-ghost-muted-expanded", "label").text_color, Some(CUSTOM_INK));

    // Disabled ghost Button and non-ghost Neutral Button keep the custom skin's rest fill.
    assert_eq!(find_key(&els, "btn-ghost-disabled").fill, CUSTOM_FILL);
    assert!((find_key(&els, "btn-ghost-disabled").layer_opacity - 0.35).abs() < 1e-5);
    assert_eq!(find_key(&els, "btn-neutral-pressed").fill, CUSTOM_FILL);

    // Active ghost/outline IconButtons with fixed `.skin(...)` hold the custom skin's `pressed` fill and custom icon ink.
    assert_eq!(find_key(&els, "icon-ghost-pressed").fill, CUSTOM_PRESSED);
    assert_eq!(find_sub(&els, "icon-ghost-pressed", "icon").text_color, Some(CUSTOM_ICON));
    assert_eq!(find_key(&els, "icon-outline-expanded").fill, CUSTOM_PRESSED);
    assert_eq!(find_sub(&els, "icon-outline-expanded", "icon").text_color, Some(CUSTOM_ICON));
    assert_eq!(find_key(&els, "icon-neutral-pressed").fill, CUSTOM_FILL);
}

#[test]
fn ghost_muted_skin_with_transparent_hover_matches_between_forced_and_live_hover() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let k = skin_test_kit();
        let mut no_hover_kit = skin_test_kit();
        no_hover_kit.c.hover = Color::TRANSPARENT;
        col()
            .padding(8.0)
            .gap(8.0)
            .child(
                IconButton::new(k.glyph.check)
                    .variant(IconButtonVariant::GhostMuted)
                    .skin_with(|s| s.hover(Color::TRANSPARENT))
                    .state(State::Hover)
                    .label("Forced transparent hover")
                    .build(&k)
                    .key("gm-forced-transparent"),
            )
            .child(
                IconButton::new(k.glyph.check)
                    .variant(IconButtonVariant::GhostMuted)
                    .skin_with(|s| s.hover(Color::TRANSPARENT))
                    .label("Live transparent hover")
                    .build(&k)
                    .key("gm-live-transparent"),
            )
            .child(
                IconButton::new(k.glyph.check)
                    .variant(IconButtonVariant::GhostMuted)
                    .skin_with(|s| s.hover(CUSTOM_HOVER))
                    .state(State::Hover)
                    .label("Forced added hover")
                    .build(&no_hover_kit)
                    .key("gm-forced-added"),
            )
            .child(
                IconButton::new(k.glyph.check)
                    .variant(IconButtonVariant::GhostMuted)
                    .skin_with(|s| s.hover(CUSTOM_HOVER))
                    .label("Live added hover")
                    .build(&no_hover_kit)
                    .key("gm-live-added"),
            )
    }

    let k = skin_test_kit();
    assert_ne!(k.c.icon_muted, k.c.icon_base, "test kit must use distinct muted and base icon inks");
    let mut rt = Runtime::new((), view, (240.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);

    // Setting a transparent hover via `skin_with` keeps `icon_muted` on both forced and live hover.
    let els = rt.elements();
    assert_eq!(find_key(&els, "gm-forced-transparent").fill, Color::TRANSPARENT);
    assert_eq!(find_sub(&els, "gm-forced-transparent", "icon").text_color, Some(k.c.icon_muted));

    let (tx, ty) = rt.find("gm-live-transparent").unwrap();
    rt.pointer_move(tx, ty);
    rt.frame(0.016);
    rt.settle_all();
    rt.frame(0.032);
    let els = rt.elements();
    assert_eq!(
        find_sub(&els, "gm-live-transparent", "icon").text_color,
        find_sub(&els, "gm-forced-transparent", "icon").text_color,
    );
    assert_eq!(find_sub(&els, "gm-live-transparent", "icon").text_color, Some(k.c.icon_muted));

    // Conversely, adding a non-transparent hover via `skin_with` brightens to `icon_base` on both forced and live hover.
    assert_eq!(find_sub(&els, "gm-forced-added", "icon").text_color, Some(k.c.icon_base));
    let (ax, ay) = rt.find("gm-live-added").unwrap();
    rt.pointer_move(ax, ay);
    rt.frame(0.048);
    rt.settle_all();
    rt.frame(0.064);
    let els = rt.elements();
    assert_eq!(find_key(&els, "gm-live-added").hover, 1.0);
    assert_eq!(
        find_sub(&els, "gm-live-added", "icon").text_color,
        find_sub(&els, "gm-forced-added", "icon").text_color,
    );
    assert_eq!(find_sub(&els, "gm-live-added", "icon").text_color, Some(k.c.icon_base));
}

#[test]
fn button_skin_icon_hover_and_pressed_preserve_resting_ink_and_legacy_defaults() {
    const RED_HOVER: Color = rgb(0.74, 0.05, 0.11);
    const RED_PRESS: Color = rgb(0.91, 0.07, 0.14);
    const PRESSED_INK: Color = rgb(1.0, 0.92, 0.60);

    let k = skin_test_kit();
    let both_el = IconButton::new(k.glyph.close)
        .variant(IconButtonVariant::GhostMuted)
        .label("Close")
        .skin_with(|s| s.fill(Color::TRANSPARENT).hover(RED_HOVER).pressed(RED_PRESS).icon_hover(Color::WHITE).icon_pressed(PRESSED_INK))
        .build(&k);
    assert_eq!(both_el.vis.cold.get().and_then(|c| c.press_color), Some(PRESSED_INK));

    let hover_only_el = IconButton::new(k.glyph.close)
        .variant(IconButtonVariant::GhostMuted)
        .label("Close")
        .skin_with(|s| s.hover(RED_HOVER).icon_hover(Color::WHITE))
        .build(&k);
    assert_eq!(hover_only_el.vis.cold.get().and_then(|c| c.press_color), Some(Color::WHITE));

    let press_only_el = IconButton::new(k.glyph.close)
        .variant(IconButtonVariant::GhostMuted)
        .label("Close")
        .skin_with(|s| s.icon_pressed(PRESSED_INK))
        .build(&k);
    assert_eq!(press_only_el.vis.cold.get().and_then(|c| c.press_color), Some(PRESSED_INK));

    fn view(_: &(), _: &mut Cx<()>) -> El {
        let k = skin_test_kit();
        let make_ib = |state| {
            IconButton::new(k.glyph.close)
                .variant(IconButtonVariant::GhostMuted)
                .label("Close")
                .state(state)
                .skin_with(|s| s.hover(RED_HOVER).pressed(RED_PRESS).icon_hover(Color::WHITE).icon_pressed(PRESSED_INK))
                .build(&k)
        };
        let fixed_skin = ButtonSkin::for_variant(&k, ButtonVariant::Neutral)
            .icon(CUSTOM_ICON)
            .icon_hover(Color::WHITE);
        let btn_rest = Button::new("Save").icon(k.glyph.check).skin(fixed_skin.clone()).build(&k);
        let btn_hover = Button::new("Save").icon(k.glyph.check).state(State::Hover).skin(fixed_skin.clone()).build(&k);
        let btn_press = Button::new("Save").icon(k.glyph.check).state(State::Pressed).skin(fixed_skin.icon_pressed(PRESSED_INK)).build(&k);
        col().gap(4.0)
            .child(make_ib(State::Rest).key("ib-live"))
            .child(make_ib(State::Hover).key("ib-hover"))
            .child(make_ib(State::Pressed).key("ib-press"))
            .child(IconButton::new(k.glyph.close).variant(IconButtonVariant::GhostMuted).label("Close").state(State::Pressed).skin_with(|s| s.icon_hover(Color::WHITE)).build(&k).key("ib-press-fallback"))
            .child(IconButton::new(k.glyph.close).variant(IconButtonVariant::GhostMuted).label("Close").state(State::Hover).skin_with(|s| s.icon_pressed(PRESSED_INK)).build(&k).key("ib-hover-default"))
            .child(btn_rest.key("btn-live"))
            .child(btn_hover.key("btn-hover"))
            .child(btn_press.key("btn-press"))
    }

    let mut rt = Runtime::new((), view, (240.0, 320.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);
    let els = rt.elements();
    assert_eq!(find_sub(&els, "ib-live", "icon").text_color, Some(k.c.icon_muted));
    assert_eq!(find_sub(&els, "ib-hover", "icon").text_color, Some(Color::WHITE));
    assert_eq!(find_sub(&els, "ib-press", "icon").text_color, Some(PRESSED_INK));
    assert_eq!(find_sub(&els, "ib-press-fallback", "icon").text_color, Some(Color::WHITE));
    assert_eq!(find_sub(&els, "ib-hover-default", "icon").text_color, Some(k.c.icon_base));
    assert_eq!(find_sub(&els, "btn-live", "icon").text_color, Some(CUSTOM_ICON));
    assert_eq!(find_sub(&els, "btn-hover", "icon").text_color, Some(Color::WHITE));
    assert_eq!(find_sub(&els, "btn-press", "icon").text_color, Some(PRESSED_INK));

    let (x, y) = rt.find("ib-live").unwrap();
    rt.pointer_move(x, y);
    rt.frame(0.016);
    rt.settle_all();
    rt.frame(0.032);
    assert_eq!(find_sub(&rt.elements(), "ib-live", "icon").text_color, Some(Color::WHITE));

    let (bx, by) = rt.find("btn-live").unwrap();
    rt.pointer_move(bx, by);
    rt.frame(0.048);
    rt.settle_all();
    rt.frame(0.064);
    assert_eq!(find_sub(&rt.elements(), "btn-live", "icon").text_color, Some(Color::WHITE));
}
