use std::{cell::RefCell, rc::Rc};

use rune::{Color, Cx, Direction, El, Env, PaintCommand, Runtime, col, el, icon};

use super::{IconButton, IconButtonVariant};
use crate::{
    Button, ButtonVariant, BySize, ControlSize, IconButtonLook, IconButtonMetrics, Kit, PaletteSeed, State, over,
};

const fn rgb(r: f32, g: f32, b: f32) -> Color {
    Color { r, g, b, a: 1.0 }
}

const BORDER_MUTED: Color = rgb(0.32, 0.36, 0.42);
const DANGER_BG: Color = rgb(0.45, 0.12, 0.14);
const DANGER_FG: Color = rgb(0.92, 0.25, 0.28);
const TEXT_BASE: Color = rgb(0.85, 0.88, 0.90);
const ICON_BASE: Color = rgb(0.76, 0.80, 0.84);
const ICON_MUTED: Color = rgb(0.55, 0.58, 0.62);
const SWATCH: Color = rgb(0.18, 0.68, 0.46);
const ACTIVE_FILL: Color = Color { r: 0.18, g: 0.38, b: 0.78, a: 0.35 };
const ACTIVE_HOVER: Color = Color { r: 0.24, g: 0.48, b: 0.92, a: 0.50 };
const ACTIVE_INK: Color = rgb(0.42, 0.74, 1.0);

fn distinct_kit() -> Kit {
    let mut k = Kit::neutral(true);
    k.c.border_muted = BORDER_MUTED;
    k.c.danger.bg = DANGER_BG;
    k.c.danger.fg = DANGER_FG;
    k.c.text_base = TEXT_BASE;
    k.c.icon_base = ICON_BASE;
    k.c.icon_muted = ICON_MUTED;
    k
}

fn approx_color(a: Color, b: Color, eps: f32) -> bool {
    (a.r - b.r).abs() <= eps
        && (a.g - b.g).abs() <= eps
        && (a.b - b.b).abs() <= eps
        && (a.a - b.a).abs() <= eps
}

fn find_key<'a>(els: &'a [rune::runtime::ElementInfo], key: &str) -> &'a rune::runtime::ElementInfo {
    els.iter().find(|e| e.key.as_deref() == Some(key)).unwrap_or_else(|| panic!("missing {key}"))
}

fn icon_color_of(els: &[rune::runtime::ElementInfo], key: &str) -> Option<Color> {
    let path = format!("{}/icon", find_key(els, key).path);
    els.iter().find(|e| e.path == path).unwrap_or_else(|| panic!("missing {path}")).text_color
}

fn assert_inset_ring<S: 'static>(rt: &Runtime<S>, key: &str, expected: Color) {
    let pose = rt.presented_pose(key).unwrap_or_else(|| panic!("missing pose {key}"));
    let shadows = pose.shadows();
    assert_eq!(shadows.len(), 1, "{key}: expected single inset ring, got {shadows:?}");
    assert!(shadows[0].inset && shadows[0].spread == 1.0 && shadows[0].blur == 0.0, "{key}: {shadows:?}");
    assert_eq!(shadows[0].color, expected, "{key}: inset ring color");
}

#[test]
fn outline_icon_button_matches_button_outline_surface_states_and_palette() {
    #[derive(Default)]
    struct App {
        rest_presses: usize,
        disabled_presses: usize,
    }

    fn view(_: &App, _: &mut Cx<App>) -> El {
        let k = distinct_kit();
        let pal = Kit::from_palette(PaletteSeed {
            bg: rgb(0.08, 0.09, 0.10),
            fg: rgb(0.95, 0.95, 0.96),
            accent: rgb(0.20, 0.50, 0.90),
        });
        col()
            .gap(6.0)
            .child(
                IconButton::new(k.glyph.copy)
                    .variant(IconButtonVariant::Outline)
                    .label("Copy")
                    .on_press(|s: &mut App| s.rest_presses += 1)
                    .build(&k)
                    .key("outline-rest"),
            )
            .child(
                IconButton::new(k.glyph.copy)
                    .variant(IconButtonVariant::Outline)
                    .state(State::Hover)
                    .label("Copy hover")
                    .build(&k)
                    .key("outline-hover"),
            )
            .child(
                IconButton::new(k.glyph.copy)
                    .variant(IconButtonVariant::Outline)
                    .state(State::Pressed)
                    .label("Copy pressed")
                    .build(&k)
                    .key("outline-pressed"),
            )
            .child(
                IconButton::new(k.glyph.copy)
                    .variant(IconButtonVariant::Outline)
                    .disabled(true)
                    .label("Copy disabled")
                    .on_press(|s: &mut App| s.disabled_presses += 1)
                    .build(&k)
                    .key("outline-disabled"),
            )
            .child(
                Button::new("Edit")
                    .variant(ButtonVariant::Outline)
                    .build(&k)
                    .key("button-outline"),
            )
            .child(
                IconButton::new(pal.glyph.copy)
                    .variant(IconButtonVariant::Outline)
                    .label("Palette outline")
                    .build(&pal)
                    .key("palette-outline"),
            )
            .child(
                IconButton::from_el(el().key("outline-swatch").size(12.0, 12.0).fill(SWATCH))
                    .variant(IconButtonVariant::Outline)
                    .label("Outline swatch")
                    .build(&k)
                    .key("outline-from-el"),
            )
    }

    let k = distinct_kit();
    let pal = Kit::from_palette(PaletteSeed {
        bg: rgb(0.08, 0.09, 0.10),
        fg: rgb(0.95, 0.95, 0.96),
        accent: rgb(0.20, 0.50, 0.90),
    });

    let mut rt = Runtime::new(App::default(), view, (200.0, 320.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);

    let els = rt.elements();

    // Rest matches ButtonVariant::Outline: transparent fill, text_base icon, 1pt border_muted inset ring.
    let rest = find_key(&els, "outline-rest");
    let btn_outline = find_key(&els, "button-outline");
    assert_eq!(rest.fill, Color::TRANSPARENT);
    assert_eq!(rest.fill, btn_outline.fill);
    assert_eq!(icon_color_of(&els, "outline-rest"), Some(TEXT_BASE));
    assert_eq!(rest.layer_opacity, 1.0);
    assert!(rest.focusable);
    assert_inset_ring(&rt, "outline-rest", BORDER_MUTED);
    assert_inset_ring(&rt, "button-outline", BORDER_MUTED);

    // Hover and Pressed composite hover/pressed overlays over transparent and keep the inset ring.
    assert_eq!(find_key(&els, "outline-hover").fill, over(k.c.hover, Color::TRANSPARENT));
    assert_eq!(icon_color_of(&els, "outline-hover"), Some(TEXT_BASE));
    assert_inset_ring(&rt, "outline-hover", BORDER_MUTED);

    assert_eq!(find_key(&els, "outline-pressed").fill, over(k.c.pressed, Color::TRANSPARENT));
    assert_eq!(icon_color_of(&els, "outline-pressed"), Some(TEXT_BASE));
    assert_inset_ring(&rt, "outline-pressed", BORDER_MUTED);

    // Disabled keeps transparent surface and ring, dims to 0.5, drops focus and press.
    let dis = find_key(&els, "outline-disabled");
    assert_eq!(dis.fill, Color::TRANSPARENT);
    assert_eq!(icon_color_of(&els, "outline-disabled"), Some(TEXT_BASE));
    assert_eq!(dis.layer_opacity, 0.5);
    assert!(!dis.focusable);
    assert_inset_ring(&rt, "outline-disabled", BORDER_MUTED);

    // Palette theme keeps border_muted inset ring (kit.ring does not overwrite it).
    assert_eq!(find_key(&els, "palette-outline").fill, Color::TRANSPARENT);
    assert_eq!(icon_color_of(&els, "palette-outline"), Some(pal.c.text_base));
    assert_inset_ring(&rt, "palette-outline", pal.c.border_muted);

    // Custom `from_el` keeps swatch fill and gets the outline ring.
    assert_eq!(find_key(&els, "outline-swatch").fill, SWATCH);
    assert_inset_ring(&rt, "outline-from-el", BORDER_MUTED);

    // `from_el_with` receives `TEXT_BASE` at rest.
    let seen = Rc::new(RefCell::new(Vec::new()));
    let sink = Rc::clone(&seen);
    let _ = IconButton::from_el_with(move |ink| {
        sink.borrow_mut().push(ink);
        el().size(14.0, 14.0).fill(ink)
    })
    .variant(IconButtonVariant::Outline)
    .label("Outline with")
    .build(&k);
    assert_eq!(*seen.borrow(), vec![TEXT_BASE]);

    // Clicking rest fires on_press; clicking disabled does not.
    let (rx, ry) = rt.find("outline-rest").unwrap();
    rt.pointer_down(rx, ry);
    rt.pointer_up(rx, ry);
    let (dx, dy) = rt.find("outline-disabled").unwrap();
    rt.pointer_down(dx, dy);
    rt.pointer_up(dx, dy);
    rt.frame(0.016);
    assert_eq!(rt.state.rest_presses, 1);
    assert_eq!(rt.state.disabled_presses, 0);
}

#[test]
fn toggle_active_look_preserves_defaults_and_applies_theme_overrides() {
    #[derive(Default)]
    struct App {
        disabled_presses: usize,
    }

    fn themed_kit(look: Option<IconButtonLook>) -> Kit {
        let mut k = distinct_kit();
        k.metrics.icon_button_look = look;
        k
    }

    fn view(_: &App, _: &mut Cx<App>) -> El {
        let def = themed_kit(None);
        let explicit_def = themed_kit(Some(IconButtonLook::kit(&def)));
        let full = themed_kit(Some(IconButtonLook {
            active_fill: Some(ACTIVE_FILL),
            active_hover: Some(ACTIVE_HOVER),
            active_ink: Some(ACTIVE_INK),
        }));
        let fill_only = themed_kit(Some(IconButtonLook {
            active_fill: Some(ACTIVE_FILL),
            ..IconButtonLook::default()
        }));
        let ink_only = themed_kit(Some(IconButtonLook {
            active_ink: Some(ACTIVE_INK),
            ..IconButtonLook::default()
        }));

        col()
            .gap(4.0)
            // Unset / default look preserves existing active fills and inks.
            .child(
                IconButton::new(def.glyph.copy)
                    .variant(IconButtonVariant::Ghost)
                    .pressed(true)
                    .label("Default ghost active")
                    .build(&def)
                    .key("def-ghost-active"),
            )
            .child(
                IconButton::new(explicit_def.glyph.copy)
                    .variant(IconButtonVariant::GhostMuted)
                    .expanded(true)
                    .label("Explicit default muted active")
                    .build(&explicit_def)
                    .key("def-muted-active"),
            )
            .child(
                IconButton::new(def.glyph.copy)
                    .variant(IconButtonVariant::GhostDanger)
                    .pressed(true)
                    .label("Default danger active")
                    .build(&def)
                    .key("def-danger-active"),
            )
            .child(
                IconButton::new(def.glyph.copy)
                    .variant(IconButtonVariant::Outline)
                    .pressed(true)
                    .label("Default outline active")
                    .build(&def)
                    .key("def-outline-active"),
            )
            // Full theme override applies across active ghost/outline toggles (pressed & expanded).
            .child(
                IconButton::new(full.glyph.copy)
                    .variant(IconButtonVariant::Ghost)
                    .pressed(true)
                    .label("Themed ghost pressed")
                    .build(&full)
                    .key("themed-ghost-pressed"),
            )
            .child(
                IconButton::new(full.glyph.copy)
                    .variant(IconButtonVariant::Ghost)
                    .expanded(true)
                    .label("Themed ghost expanded")
                    .build(&full)
                    .key("themed-ghost-expanded"),
            )
            .child(
                IconButton::new(full.glyph.copy)
                    .variant(IconButtonVariant::GhostMuted)
                    .pressed(true)
                    .label("Themed muted active")
                    .build(&full)
                    .key("themed-muted-active"),
            )
            .child(
                IconButton::new(full.glyph.copy)
                    .variant(IconButtonVariant::GhostDanger)
                    .pressed(true)
                    .label("Themed danger active")
                    .build(&full)
                    .key("themed-danger-active"),
            )
            .child(
                IconButton::new(full.glyph.copy)
                    .variant(IconButtonVariant::Outline)
                    .pressed(true)
                    .label("Themed outline active")
                    .build(&full)
                    .key("themed-outline-active"),
            )
            .child(
                IconButton::new(full.glyph.copy)
                    .variant(IconButtonVariant::Ghost)
                    .pressed(true)
                    .state(State::Hover)
                    .label("Themed active forced hover")
                    .build(&full)
                    .key("themed-active-hover"),
            )
            .child(
                IconButton::new(full.glyph.copy)
                    .variant(IconButtonVariant::Ghost)
                    .pressed(true)
                    .disabled(true)
                    .label("Themed active disabled")
                    .on_press(|s: &mut App| s.disabled_presses += 1)
                    .build(&full)
                    .key("themed-active-disabled"),
            )
            // Inactive toggles and solid variants remain unaffected.
            .child(
                IconButton::new(full.glyph.copy)
                    .variant(IconButtonVariant::GhostMuted)
                    .pressed(false)
                    .label("Themed muted inactive")
                    .build(&full)
                    .key("themed-muted-inactive"),
            )
            .child(
                IconButton::new(full.glyph.copy)
                    .variant(IconButtonVariant::Neutral)
                    .pressed(true)
                    .label("Themed neutral active")
                    .build(&full)
                    .key("themed-neutral-active"),
            )
            // Partial overrides keep unset channels on their variant defaults.
            .child(
                IconButton::new(fill_only.glyph.copy)
                    .variant(IconButtonVariant::GhostMuted)
                    .pressed(true)
                    .label("Fill only muted")
                    .build(&fill_only)
                    .key("partial-fill-only"),
            )
            .child(
                IconButton::new(ink_only.glyph.copy)
                    .variant(IconButtonVariant::Ghost)
                    .pressed(true)
                    .label("Ink only ghost")
                    .build(&ink_only)
                    .key("partial-ink-only"),
            )
            // Custom `from_el` keeps its own swatch colour while receiving active_fill.
            .child(
                IconButton::from_el(el().key("themed-swatch").size(12.0, 12.0).fill(SWATCH))
                    .variant(IconButtonVariant::Ghost)
                    .pressed(true)
                    .label("Themed swatch")
                    .build(&full)
                    .key("themed-from-el"),
            )
    }

    let def = themed_kit(None);
    let full = themed_kit(Some(IconButtonLook {
        active_fill: Some(ACTIVE_FILL),
        active_hover: Some(ACTIVE_HOVER),
        active_ink: Some(ACTIVE_INK),
    }));

    let mut rt = Runtime::new(App::default(), view, (240.0, 600.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);

    let els = rt.elements();

    // Defaults unchanged when icon_button_look is None or IconButtonLook::kit(&k).
    assert_eq!(find_key(&els, "def-ghost-active").fill, def.c.pressed);
    assert_eq!(icon_color_of(&els, "def-ghost-active"), Some(TEXT_BASE));
    assert_eq!(find_key(&els, "def-muted-active").fill, def.c.pressed);
    assert_eq!(icon_color_of(&els, "def-muted-active"), Some(ICON_BASE));
    assert_eq!(find_key(&els, "def-danger-active").fill, over(def.c.pressed, DANGER_BG));
    assert_eq!(icon_color_of(&els, "def-danger-active"), Some(DANGER_FG));
    assert_eq!(find_key(&els, "def-outline-active").fill, def.c.pressed);
    assert_eq!(icon_color_of(&els, "def-outline-active"), Some(TEXT_BASE));
    assert_inset_ring(&rt, "def-outline-active", BORDER_MUTED);

    // Full overrides apply consistently across Ghost, GhostMuted, GhostDanger, and Outline.
    for key in [
        "themed-ghost-pressed",
        "themed-ghost-expanded",
        "themed-muted-active",
        "themed-danger-active",
        "themed-outline-active",
    ] {
        assert_eq!(find_key(&els, key).fill, ACTIVE_FILL, "{key} active_fill");
        assert_eq!(icon_color_of(&els, key), Some(ACTIVE_INK), "{key} active_ink");
    }
    assert_inset_ring(&rt, "themed-outline-active", BORDER_MUTED);

    // Forced Hover composites active_hover over active_fill while keeping active_ink.
    assert_eq!(find_key(&els, "themed-active-hover").fill, over(ACTIVE_HOVER, ACTIVE_FILL));
    assert_eq!(icon_color_of(&els, "themed-active-hover"), Some(ACTIVE_INK));

    // Disabled active keeps active_fill/active_ink, dims to 0.5, drops focus and press.
    let dis = find_key(&els, "themed-active-disabled");
    assert_eq!(dis.fill, ACTIVE_FILL);
    assert_eq!(icon_color_of(&els, "themed-active-disabled"), Some(ACTIVE_INK));
    assert_eq!(dis.layer_opacity, 0.5);
    assert!(!dis.focusable);

    // Inactive toggle and solid Neutral stay untouched.
    assert_eq!(find_key(&els, "themed-muted-inactive").fill, Color::TRANSPARENT);
    assert_eq!(icon_color_of(&els, "themed-muted-inactive"), Some(ICON_MUTED));
    assert_eq!(find_key(&els, "themed-neutral-active").fill, full.c.bg_button_neutral);
    assert_eq!(icon_color_of(&els, "themed-neutral-active"), Some(TEXT_BASE));

    // Partial overrides preserve unset defaults.
    assert_eq!(find_key(&els, "partial-fill-only").fill, ACTIVE_FILL);
    assert_eq!(icon_color_of(&els, "partial-fill-only"), Some(ICON_BASE));
    assert_eq!(find_key(&els, "partial-ink-only").fill, def.c.pressed);
    assert_eq!(icon_color_of(&els, "partial-ink-only"), Some(ACTIVE_INK));

    // Custom `from_el` keeps its own swatch colour while receiving active_fill.
    assert_eq!(find_key(&els, "themed-from-el").fill, ACTIVE_FILL);
    assert_eq!(find_key(&els, "themed-swatch").fill, SWATCH);

    // `from_el_with` receives `active_ink` when active.
    let seen = Rc::new(RefCell::new(Vec::new()));
    let sink = Rc::clone(&seen);
    let _ = IconButton::from_el_with(move |ink| {
        sink.borrow_mut().push(ink);
        el().size(14.0, 14.0).fill(ink)
    })
    .variant(IconButtonVariant::GhostMuted)
    .pressed(true)
    .label("Themed custom ink")
    .build(&full);
    assert_eq!(*seen.borrow(), vec![ACTIVE_INK]);

    // Live hover over active toggle composites `active_hover` over `active_fill`.
    let (hx, hy) = rt.find("themed-ghost-pressed").unwrap();
    rt.pointer_move(hx, hy);
    rt.frame(0.016);
    rt.settle_all();
    rt.frame(0.016);
    let els_hover = rt.elements();
    let hovered = find_key(&els_hover, "themed-ghost-pressed");
    let expected_hover = over(ACTIVE_HOVER, ACTIVE_FILL);
    assert!(
        hovered.effective_fill.is_some_and(|c| approx_color(c, expected_hover, 1e-3)),
        "live active hover fill {:?} should match {expected_hover:?}",
        hovered.effective_fill,
    );
    assert_eq!(icon_color_of(&els_hover, "themed-ghost-pressed"), Some(ACTIVE_INK));

    // Clicking disabled active toggle does not fire on_press.
    let (dx, dy) = rt.find("themed-active-disabled").unwrap();
    rt.pointer_down(dx, dy);
    rt.pointer_up(dx, dy);
    rt.frame(0.032);
    assert_eq!(rt.state.disabled_presses, 0);

    // `with_text_scale` and `increased_contrast` preserve `metrics.icon_button_look`.
    let scaled = full.with_text_scale(1.5);
    assert_eq!(scaled.metrics.icon_button_look, full.metrics.icon_button_look);
    let hc = full.increased_contrast();
    assert_eq!(hc.metrics.icon_button_look, full.metrics.icon_button_look);
}

#[test]
fn icon_button_explicit_pixel_dimensions_override_tiers_and_clamp_invalid() {
    #[derive(Default)]
    struct App {
        edge_presses: usize,
    }

    fn custom_metrics_kit() -> Kit {
        let mut k = distinct_kit();
        let m = |size, radius, icon| IconButtonMetrics { size, radius, icon };
        k.metrics.icon_button = Some(BySize {
            mini: m(18.0, 3.0, 10.0),
            small: m(22.0, 5.0, 14.0),
            regular: m(30.0, 7.0, 16.0),
            large: m(34.0, 9.0, 18.0),
            extra_large: m(42.0, 12.0, 22.0),
        });
        k
    }

    fn view(_: &App, _: &mut Cx<App>) -> El {
        let k = distinct_kit();
        let ck = custom_metrics_kit();
        col()
            .items_start()
            .gap(4.0)
            .child(
                IconButton::new(k.glyph.copy)
                    .label("Default regular")
                    .build(&k)
                    .key("tier-default"),
            )
            .child(
                IconButton::new(k.glyph.copy)
                    .size_px(18.0, 44.0)
                    .label("Panel edge toggle")
                    .on_press(|s: &mut App| s.edge_presses += 1)
                    .build(&k)
                    .key("rect-toggle"),
            )
            .child(
                IconButton::new(k.glyph.copy)
                    .control_size(ControlSize::Large)
                    .side(30.0)
                    .label("Custom square")
                    .build(&k)
                    .key("custom-side"),
            )
            .child(
                IconButton::new(k.glyph.copy)
                    .control_size(ControlSize::Small)
                    .width(40.0)
                    .label("Wide small")
                    .build(&k)
                    .key("width-only"),
            )
            .child(
                IconButton::new(k.glyph.copy)
                    .control_size(ControlSize::Small)
                    .height(36.0)
                    .label("Tall small")
                    .build(&k)
                    .key("height-only"),
            )
            .child(
                IconButton::new(k.glyph.copy)
                    .size_px(14.0, 32.0)
                    .control_size(ControlSize::Mini)
                    .label("Order A")
                    .build(&k)
                    .key("order-a"),
            )
            .child(
                IconButton::new(k.glyph.copy)
                    .control_size(ControlSize::Mini)
                    .size_px(14.0, 32.0)
                    .label("Order B")
                    .build(&k)
                    .key("order-b"),
            )
            .child(
                IconButton::new(ck.glyph.copy)
                    .control_size(ControlSize::Regular)
                    .width(16.0)
                    .label("Custom metrics width override")
                    .build(&ck)
                    .key("custom-metrics-override"),
            )
            .child(
                IconButton::new(k.glyph.copy)
                    .size_px(-10.0, f32::NAN)
                    .label("Invalid neg nan")
                    .build(&k)
                    .key("invalid-neg-nan"),
            )
            .child(
                IconButton::new(k.glyph.copy)
                    .size_px(f32::INFINITY, f32::NEG_INFINITY)
                    .label("Invalid inf")
                    .build(&k)
                    .key("invalid-inf"),
            )
    }

    let k = distinct_kit();
    let reg = k.icon_button_metrics(ControlSize::Regular);
    let small = k.icon_button_metrics(ControlSize::Small);
    let large = k.icon_button_metrics(ControlSize::Large);
    let mini = k.icon_button_metrics(ControlSize::Mini);

    let mut rt = Runtime::new(App::default(), view, (200.0, 460.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);

    let els = rt.elements();
    let child_icon = |key: &str| {
        let path = format!("{}/icon", find_key(&els, key).path);
        els.iter().find(|e| e.path == path).unwrap_or_else(|| panic!("missing {path}"))
    };

    // Unset dimensions stay square on the ControlSize tier.
    let def = find_key(&els, "tier-default");
    assert_eq!((def.rect[2], def.rect[3], def.radius), (reg.size, reg.size, reg.radius));

    // Rectangular `.size_px(18.0, 44.0)` overrides box size, keeps Regular radius/glyph, centres glyph.
    let rect_btn = find_key(&els, "rect-toggle");
    let rect_icon = child_icon("rect-toggle");
    assert_eq!((rect_btn.rect[2], rect_btn.rect[3], rect_btn.radius), (18.0, 44.0, reg.radius));
    assert_eq!((rect_icon.rect[2], rect_icon.rect[3]), (reg.icon, reg.icon));
    assert!(((rect_icon.rect[0] + rect_icon.rect[2] * 0.5) - (rect_btn.rect[0] + rect_btn.rect[2] * 0.5)).abs() < 0.5);
    assert!(((rect_icon.rect[1] + rect_icon.rect[3] * 0.5) - (rect_btn.rect[1] + rect_btn.rect[3] * 0.5)).abs() < 0.5);

    // `.side(30.0)` builds a 30x30 square with Large radius and glyph.
    let sq = find_key(&els, "custom-side");
    let sq_icon = child_icon("custom-side");
    assert_eq!((sq.rect[2], sq.rect[3], sq.radius), (30.0, 30.0, large.radius));
    assert_eq!((sq_icon.rect[2], sq_icon.rect[3]), (large.icon, large.icon));

    // Single-axis `.width` / `.height` keeps the opposite axis on the tier.
    let wo = find_key(&els, "width-only");
    assert_eq!((wo.rect[2], wo.rect[3], wo.radius), (40.0, small.size, small.radius));
    let ho = find_key(&els, "height-only");
    assert_eq!((ho.rect[2], ho.rect[3], ho.radius), (small.size, 36.0, small.radius));

    // Setter order between `.control_size` and `.size_px` does not matter.
    let oa = find_key(&els, "order-a");
    let ob = find_key(&els, "order-b");
    let oa_icon = child_icon("order-a");
    let ob_icon = child_icon("order-b");
    assert_eq!((oa.rect[2], oa.rect[3], oa.radius), (14.0, 32.0, mini.radius));
    assert_eq!((ob.rect[2], ob.rect[3], ob.radius), (14.0, 32.0, mini.radius));
    assert_eq!((oa_icon.rect[2], oa_icon.rect[3]), (mini.icon, mini.icon));
    assert_eq!((ob_icon.rect[2], ob_icon.rect[3]), (mini.icon, mini.icon));

    // Explicit width overrides custom `metrics.icon_button` while height/radius/glyph stay themed.
    let cm = find_key(&els, "custom-metrics-override");
    let cm_icon = child_icon("custom-metrics-override");
    assert_eq!((cm.rect[2], cm.rect[3], cm.radius), (16.0, 30.0, 7.0));
    assert_eq!((cm_icon.rect[2], cm_icon.rect[3]), (16.0, 16.0));

    // Negative and non-finite dimensions clamp cleanly to 0.0 without NaN.
    for key in ["invalid-neg-nan", "invalid-inf"] {
        let el = find_key(&els, key);
        assert_eq!((el.rect[2], el.rect[3]), (0.0, 0.0), "{key}: {el:?}");
        assert!(el.rect.iter().all(|v| v.is_finite()), "{key}: finite rect");
    }

    // Hit area covers the full custom rectangular box (near top and near bottom of 18x44 toggle).
    let cx = rect_btn.rect[0] + rect_btn.rect[2] * 0.5;
    for y in [rect_btn.rect[1] + 4.0, rect_btn.rect[1] + rect_btn.rect[3] - 4.0] {
        rt.pointer_down(cx, y);
        rt.pointer_up(cx, y);
        rt.frame(0.016);
    }
    assert_eq!(rt.state.edge_presses, 2);
}

#[test]
fn icon_button_mirror_in_rtl_flips_directional_glyphs_only_when_enabled_in_rtl() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let k = distinct_kit();
        let caret = k.glyph.caret_right;
        col()
            .gap(6.0)
            .child(
                col()
                    .dir(Direction::Rtl)
                    .gap(4.0)
                    .child(
                        IconButton::new(k.glyph.caret_right)
                            .label("RTL default")
                            .build(&k)
                            .key("rtl-default"),
                    )
                    .child(
                        IconButton::new(k.glyph.caret_right)
                            .mirror_in_rtl(true)
                            .label("RTL mirrored")
                            .build(&k)
                            .key("rtl-mirrored"),
                    )
                    .child(
                        IconButton::new(k.glyph.caret_right)
                            .mirror_in_rtl(true)
                            .mirror_in_rtl(false)
                            .label("RTL toggled off")
                            .build(&k)
                            .key("rtl-off"),
                    )
                    .child(
                        IconButton::from_el(icon(k.glyph.caret_right, 16.0).key("custom-el-icon").color(TEXT_BASE))
                            .mirror_in_rtl(true)
                            .label("RTL custom el")
                            .build(&k)
                            .key("rtl-from-el"),
                    )
                    .child(
                        IconButton::from_el_with(move |ink| {
                            icon(caret, 16.0).key("custom-with-icon").color(ink)
                        })
                        .mirror_in_rtl(true)
                        .label("RTL custom with")
                        .build(&k)
                        .key("rtl-from-el-with"),
                    ),
            )
            .child(
                col()
                    .dir(Direction::Ltr)
                    .gap(4.0)
                    .child(
                        IconButton::new(k.glyph.caret_right)
                            .mirror_in_rtl(true)
                            .label("LTR mirrored")
                            .build(&k)
                            .key("ltr-mirrored"),
                    )
                    .child(
                        IconButton::new(k.glyph.caret_right)
                            .label("LTR default")
                            .build(&k)
                            .key("ltr-default"),
                    ),
            )
    }

    let mut rt = Runtime::new((), view, (200.0, 300.0), Env::new(true, 1.0));
    let out = rt.frame_snapshot(0.0);
    let els = rt.elements();

    let icon_snap = |btn_key: &str, glyph_key: &str| -> ([f32; 4], Option<[f32; 6]>) {
        let path = format!("{}/{glyph_key}", find_key(&els, btn_key).path);
        let idx = els.iter().position(|e| e.path == path).unwrap_or_else(|| panic!("missing {path}"));
        let mut stack: Vec<Option<[f32; 6]>> = Vec::new();
        for cmd in &out.snapshot.commands {
            match cmd {
                PaintCommand::PushTransform(m) => stack.push(Some(*m)),
                PaintCommand::PushClip(_) | PaintCommand::PushOpacityGroup(_) => stack.push(None),
                PaintCommand::Pop => {
                    stack.pop();
                }
                PaintCommand::Icon { element_index: Some(ei), rect, .. } if *ei == idx => {
                    let mirror_tx = stack.iter().rev().find_map(|m| *m);
                    return (*rect, mirror_tx);
                }
                _ => {}
            }
        }
        panic!("missing PaintCommand::Icon for {path}");
    };

    let assert_mirrored = |btn_key: &str, glyph_key: &str, expected: bool| {
        let (rect, tx) = icon_snap(btn_key, glyph_key);
        if expected {
            let cx = rect[0] + rect[2] * 0.5;
            let m = tx.unwrap_or_else(|| panic!("{btn_key}: expected horizontal mirror transform in RTL"));
            assert!(
                (m[0] + 1.0).abs() < 1e-5
                    && m[1].abs() < 1e-5
                    && m[2].abs() < 1e-5
                    && (m[3] - 1.0).abs() < 1e-5
                    && (m[4] - 2.0 * cx).abs() < 1e-3
                    && m[5].abs() < 1e-5,
                "{btn_key}: expected mirror around cx={cx}, got {m:?}",
            );
        } else {
            assert!(tx.is_none(), "{btn_key}: expected no mirror transform, got {tx:?}");
        }
    };

    assert_mirrored("rtl-default", "icon", false);
    assert_mirrored("rtl-mirrored", "icon", true);
    assert_mirrored("rtl-off", "icon", false);
    assert_mirrored("rtl-from-el", "custom-el-icon", true);
    assert_mirrored("rtl-from-el-with", "custom-with-icon", true);
    assert_mirrored("ltr-mirrored", "icon", false);
    assert_mirrored("ltr-default", "icon", false);
}