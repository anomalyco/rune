use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

use rune::{Color, Cx, El, Env, Key, KeyEvent, Runtime, col, el, icon, row, text};

use super::*;
use crate::over;

const fn rgb(r: f32, g: f32, b: f32) -> Color {
    Color { r, g, b, a: 1.0 }
}

const TEXT_BASE: Color = rgb(0.96, 0.96, 0.98);
const ICON_BASE: Color = rgb(0.84, 0.86, 0.88);
const ICON_MUTED: Color = rgb(0.50, 0.52, 0.56);
const ICON_ACCENT: Color = rgb(0.25, 0.52, 0.96);
const SWATCH: Color = rgb(0.18, 0.72, 0.46);

fn distinct_ghost_kit() -> Kit {
    let mut k = Kit::neutral(true);
    k.c.text_base = TEXT_BASE;
    k.c.icon_base = ICON_BASE;
    k.c.icon_muted = ICON_MUTED;
    k.c.icon_accent = ICON_ACCENT;
    k
}

fn contrast_ratio(fg: Color, bg: Color) -> f32 {
    let fg_over = over(fg, bg);
    let (la, lb) = (fg_over.luminance() + 0.05, bg.luminance() + 0.05);
    la.max(lb) / la.min(lb)
}

fn settle<S: 'static>(rt: &mut Runtime<S>, t: &mut f64) {
    for _ in 0..60 {
        *t += 1.0 / 60.0;
        if !rt.frame(1.0 / 60.0) {
            break;
        }
    }
}

#[test]
fn ghost_muted_lights_icon_on_hover_and_press_with_zero_view_commits() {
    #[derive(Default)]
    struct App {
        view_runs: Rc<Cell<usize>>,
        presses: usize,
        disabled_presses: usize,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        s.view_runs.set(s.view_runs.get() + 1);
        let k = distinct_ghost_kit();
        let mut no_hover_kit = distinct_ghost_kit();
        no_hover_kit.c.hover = Color::TRANSPARENT;
        let mut same_ink_kit = distinct_ghost_kit();
        same_ink_kit.c.icon_muted = ICON_BASE;

        col()
            .padding(16.0)
            .gap(8.0)
            .child(
                row()
                    .key("row")
                    .w(320.0)
                    .h(32.0)
                    .px(8.0)
                    .gap(6.0)
                    .center_y()
                    .hover_group()
                    .child(text("Row").key("row-label").grow(1.0))
                    .child(
                        IconButton::new(k.glyph.copy)
                            .variant(IconButtonVariant::GhostMuted)
                            .label("Copy")
                            .on_press(|s: &mut App| s.presses += 1)
                            .build(&k)
                            .key("gm-live"),
                    )
                    .child(
                        IconButton::new(k.glyph.close)
                            .variant(IconButtonVariant::GhostMuted)
                            .label("Close revealed")
                            .build(&k)
                            .key("gm-revealed")
                            .group_opacity(0.0, 1.0)
                            .focusable(false),
                    )
                    .child(
                        IconButton::new(k.glyph.check_small)
                            .variant(IconButtonVariant::GhostMuted)
                            .pressed(false)
                            .label("Off toggle")
                            .build(&k)
                            .key("gm-off-pressed"),
                    )
                    .child(
                        IconButton::new(k.glyph.caret_right)
                            .variant(IconButtonVariant::GhostMuted)
                            .expanded(false)
                            .label("Closed menu")
                            .build(&k)
                            .key("gm-off-expanded"),
                    )
                    .child(
                        IconButton::new(k.glyph.copy)
                            .variant(IconButtonVariant::Ghost)
                            .label("Full ghost")
                            .build(&k)
                            .key("gm-ghost"),
                    ),
            )
            .child(
                row()
                    .key("row-no-hover")
                    .w(320.0)
                    .h(32.0)
                    .px(8.0)
                    .gap(6.0)
                    .center_y()
                    .hover_group()
                    .child(text("No hover").key("row-no-hover-label").grow(1.0))
                    .child(
                        IconButton::new(k.glyph.copy)
                            .variant(IconButtonVariant::GhostMuted)
                            .label("Transparent hover")
                            .build(&no_hover_kit)
                            .key("gm-no-hover"),
                    )
                    .child(
                        IconButton::new(k.glyph.copy)
                            .variant(IconButtonVariant::GhostMuted)
                            .state(State::Focus)
                            .label("Forced focus")
                            .build(&k)
                            .key("gm-forced-focus"),
                    )
                    .child(
                        IconButton::new(k.glyph.copy)
                            .variant(IconButtonVariant::GhostMuted)
                            .label("Same ink")
                            .build(&same_ink_kit)
                            .key("gm-same-ink"),
                    ),
            )
            .child(
                row()
                    .gap(6.0)
                    .child(
                        IconButton::from_el(icon(k.glyph.check_small, 16.0).key("custom-icon").color(SWATCH))
                            .variant(IconButtonVariant::GhostMuted)
                            .label("Custom icon")
                            .build(&k)
                            .key("gm-custom-icon"),
                    )
                    .child(
                        IconButton::from_el(text("x").key("custom-text").color(SWATCH))
                            .variant(IconButtonVariant::GhostMuted)
                            .label("Custom text")
                            .build(&k)
                            .key("gm-custom-text"),
                    )
                    .child(
                        IconButton::new(k.glyph.copy)
                            .variant(IconButtonVariant::GhostMuted)
                            .disabled(true)
                            .label("Disabled")
                            .on_press(|s: &mut App| s.disabled_presses += 1)
                            .build(&k)
                            .key("gm-disabled"),
                    )
                    .child(
                        IconButton::new(k.glyph.copy)
                            .variant(IconButtonVariant::GhostMuted)
                            .pressed(true)
                            .disabled(true)
                            .label("Active disabled")
                            .on_press(|s: &mut App| s.disabled_presses += 1)
                            .build(&k)
                            .key("gm-active-disabled"),
                    ),
            )
            .child(
                row()
                    .gap(6.0)
                    .child(
                        IconButton::new(k.glyph.copy)
                            .variant(IconButtonVariant::GhostMuted)
                            .pressed(true)
                            .label("Active pressed")
                            .build(&k)
                            .key("gm-active-pressed"),
                    )
                    .child(
                        IconButton::new(k.glyph.copy)
                            .variant(IconButtonVariant::GhostMuted)
                            .expanded(true)
                            .label("Active expanded")
                            .build(&k)
                            .key("gm-active-expanded"),
                    )
                    .child(
                        IconButton::new(k.glyph.copy)
                            .variant(IconButtonVariant::GhostMuted)
                            .pressed(true)
                            .expanded(false)
                            .label("Active mixed")
                            .build(&k)
                            .key("gm-active-mixed"),
                    )
                    .child(
                        IconButton::new(k.glyph.copy)
                            .variant(IconButtonVariant::GhostMuted)
                            .state(State::Hover)
                            .label("Forced hover")
                            .build(&k)
                            .key("gm-forced-hover"),
                    )
                    .child(
                        IconButton::new(k.glyph.copy)
                            .variant(IconButtonVariant::GhostMuted)
                            .state(State::Hover)
                            .label("Forced hover no fill")
                            .build(&no_hover_kit)
                            .key("gm-forced-hover-no-fill"),
                    )
                    .child(
                        IconButton::new(k.glyph.copy)
                            .variant(IconButtonVariant::GhostMuted)
                            .state(State::Pressed)
                            .label("Forced pressed")
                            .build(&k)
                            .key("gm-forced-pressed"),
                    )
                    .child(
                        IconButton::new(k.glyph.copy)
                            .variant(IconButtonVariant::GhostMuted)
                            .state(State::Pressed)
                            .label("Forced pressed no fill")
                            .build(&no_hover_kit)
                            .key("gm-forced-pressed-no-fill"),
                    ),
            )
    }

    let k = distinct_ghost_kit();
    let mut rt = Runtime::new(App::default(), view, (360.0, 260.0), Env::new(true, 1.0));
    let mut t = 0.0;
    rt.frame(t);
    rt.settle_all();
    rt.frame(t);

    let find_key = |rt: &Runtime<App>, key: &str| {
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("missing {key}"))
    };
    let icon_color = |rt: &Runtime<App>, key: &str| {
        let els = rt.elements();
        let parent = els.iter().find(|e| e.key.as_deref() == Some(key)).unwrap_or_else(|| panic!("missing {key}"));
        let path = format!("{}/icon", parent.path);
        els.iter().find(|e| e.path == path).unwrap_or_else(|| panic!("missing {path}")).text_color
    };

    // Rest state and forced static states.
    assert_eq!(find_key(&rt, "gm-live").fill, Color::TRANSPARENT);
    assert_eq!(icon_color(&rt, "gm-live"), Some(ICON_MUTED));
    assert_eq!(find_key(&rt, "gm-revealed").opacity, 0.0);
    assert_eq!(icon_color(&rt, "gm-revealed"), Some(ICON_MUTED));
    assert_eq!(icon_color(&rt, "gm-off-pressed"), Some(ICON_MUTED));
    assert_eq!(icon_color(&rt, "gm-off-expanded"), Some(ICON_MUTED));
    assert_eq!(icon_color(&rt, "gm-ghost"), Some(TEXT_BASE));
    assert_eq!(icon_color(&rt, "gm-no-hover"), Some(ICON_MUTED));
    assert_eq!(icon_color(&rt, "gm-forced-focus"), Some(ICON_MUTED));
    assert_eq!(icon_color(&rt, "gm-same-ink"), Some(ICON_BASE));
    assert_eq!(find_key(&rt, "custom-icon").text_color, Some(SWATCH));
    assert_eq!(find_key(&rt, "custom-text").text_color, Some(SWATCH));

    assert_eq!(find_key(&rt, "gm-disabled").layer_opacity, 0.5);
    assert!(!find_key(&rt, "gm-disabled").focusable);
    assert_eq!(icon_color(&rt, "gm-disabled"), Some(ICON_MUTED));
    assert_eq!(find_key(&rt, "gm-active-disabled").fill, k.c.pressed);
    assert_eq!(find_key(&rt, "gm-active-disabled").layer_opacity, 0.5);
    assert!(!find_key(&rt, "gm-active-disabled").focusable);
    assert_eq!(icon_color(&rt, "gm-active-disabled"), Some(ICON_BASE));

    for active_key in ["gm-active-pressed", "gm-active-expanded", "gm-active-mixed"] {
        assert_eq!(find_key(&rt, active_key).fill, k.c.pressed, "{active_key} holds pressed fill");
        assert_eq!(icon_color(&rt, active_key), Some(ICON_BASE), "{active_key} keeps full-strength icon");
    }

    assert_eq!(find_key(&rt, "gm-forced-hover").fill, over(k.c.hover, Color::TRANSPARENT));
    assert_eq!(icon_color(&rt, "gm-forced-hover"), Some(ICON_BASE));
    assert_eq!(find_key(&rt, "gm-forced-hover-no-fill").fill, Color::TRANSPARENT);
    assert_eq!(icon_color(&rt, "gm-forced-hover-no-fill"), Some(ICON_MUTED));
    assert_eq!(icon_color(&rt, "gm-forced-pressed"), Some(ICON_BASE));
    assert_eq!(icon_color(&rt, "gm-forced-pressed-no-fill"), Some(ICON_BASE));

    rt.check_live_only(false);
    let (runs_before, commits_before) = (rt.state.view_runs.get(), rt.stats.commits);

    // Hovering the enclosing row reveals `gm-revealed` without prematurely lighting any button icon.
    let (rx, ry) = rt.find("row-label").unwrap();
    rt.pointer_move(rx, ry);
    settle(&mut rt, &mut t);
    assert_eq!(icon_color(&rt, "gm-live"), Some(ICON_MUTED), "row hover must not light GhostMuted icon");
    assert_eq!(find_key(&rt, "gm-revealed").opacity, 1.0, "row hover still reveals group_opacity button");
    assert_eq!(icon_color(&rt, "gm-revealed"), Some(ICON_MUTED), "revealed icon stays muted until directly hovered");
    assert_eq!(icon_color(&rt, "gm-off-pressed"), Some(ICON_MUTED));
    assert_eq!(icon_color(&rt, "gm-off-expanded"), Some(ICON_MUTED));

    // Direct hover and press-hold on `gm-live` brighten to `icon_base`; drag-off release restores `icon_muted`.
    let (bx, by) = rt.find("gm-live").unwrap();
    rt.pointer_move(bx, by);
    settle(&mut rt, &mut t);
    assert_eq!(icon_color(&rt, "gm-live"), Some(ICON_BASE), "hovering GhostMuted lights icon to icon_base");
    rt.pointer_down(bx, by);
    settle(&mut rt, &mut t);
    assert_eq!(icon_color(&rt, "gm-live"), Some(ICON_BASE), "pressing GhostMuted keeps icon at icon_base");
    rt.pointer_move(rx, ry);
    rt.pointer_up(rx, ry);
    settle(&mut rt, &mut t);
    assert_eq!(icon_color(&rt, "gm-live"), Some(ICON_MUTED), "leaving GhostMuted restores icon_muted");

    // Hovering a row-revealed button keeps it visible and brightens its icon.
    let (vx, vy) = rt.find("gm-revealed").unwrap();
    rt.pointer_move(vx, vy);
    settle(&mut rt, &mut t);
    assert_eq!(find_key(&rt, "gm-revealed").opacity, 1.0);
    assert_eq!(icon_color(&rt, "gm-revealed"), Some(ICON_BASE));

    // Off toggles brighten to neutral `icon_base` (not flashing `icon_accent` before neutral active state).
    for off_key in ["gm-off-pressed", "gm-off-expanded"] {
        let (ox, oy) = rt.find(off_key).unwrap();
        rt.pointer_move(ox, oy);
        settle(&mut rt, &mut t);
        assert_eq!(icon_color(&rt, off_key), Some(ICON_BASE), "{off_key} hovers in icon_base");
        assert_ne!(icon_color(&rt, off_key), Some(ICON_ACCENT));
    }

    // `Ghost` keeps full-contrast `text_base` on hover instead of dimming to `icon_base`.
    let (gx, gy) = rt.find("gm-ghost").unwrap();
    rt.pointer_move(gx, gy);
    settle(&mut rt, &mut t);
    assert_eq!(icon_color(&rt, "gm-ghost"), Some(TEXT_BASE));

    // Transparent hover fill and forced `Focus` neither brighten nor leak row hover.
    let (nlx, nly) = rt.find("row-no-hover-label").unwrap();
    rt.pointer_move(nlx, nly);
    settle(&mut rt, &mut t);
    assert_eq!(icon_color(&rt, "gm-no-hover"), Some(ICON_MUTED));
    assert_eq!(icon_color(&rt, "gm-forced-focus"), Some(ICON_MUTED));
    let (nhx, nhy) = rt.find("gm-no-hover").unwrap();
    rt.pointer_move(nhx, nhy);
    settle(&mut rt, &mut t);
    assert_eq!(icon_color(&rt, "gm-no-hover"), Some(ICON_MUTED));

    // Same-ink theme stays at `icon_base`.
    let (six, siy) = rt.find("gm-same-ink").unwrap();
    rt.pointer_move(six, siy);
    settle(&mut rt, &mut t);
    assert_eq!(icon_color(&rt, "gm-same-ink"), Some(ICON_BASE));

    // Explicit colour overrides via `from_el` stay untouched on hover and press.
    for (btn_key, glyph_key) in [("gm-custom-icon", "custom-icon"), ("gm-custom-text", "custom-text")] {
        let (cx, cy) = rt.find(btn_key).unwrap();
        rt.pointer_move(cx, cy);
        settle(&mut rt, &mut t);
        assert_eq!(find_key(&rt, glyph_key).text_color, Some(SWATCH), "hover keeps {glyph_key} override");
        rt.pointer_down(cx, cy);
        settle(&mut rt, &mut t);
        assert_eq!(find_key(&rt, glyph_key).text_color, Some(SWATCH), "press keeps {glyph_key} override");
        rt.pointer_up(cx, cy);
        settle(&mut rt, &mut t);
    }

    // Disabled and active buttons keep their resolved colours on hover.
    let (dx, dy) = rt.find("gm-disabled").unwrap();
    rt.pointer_move(dx, dy);
    settle(&mut rt, &mut t);
    assert_eq!(icon_color(&rt, "gm-disabled"), Some(ICON_MUTED));
    for active_key in ["gm-active-pressed", "gm-active-expanded", "gm-active-mixed"] {
        let (ax, ay) = rt.find(active_key).unwrap();
        rt.pointer_move(ax, ay);
        settle(&mut rt, &mut t);
        assert_eq!(icon_color(&rt, active_key), Some(ICON_BASE));
    }

    // Leaving the row hides `gm-revealed` again.
    rt.pointer_move(1.0, 1.0);
    settle(&mut rt, &mut t);
    assert_eq!(find_key(&rt, "gm-revealed").opacity, 0.0);
    assert_eq!(icon_color(&rt, "gm-live"), Some(ICON_MUTED));

    assert_eq!(
        (rt.state.view_runs.get(), rt.stats.commits),
        (runs_before, commits_before),
        "pointer hover and press tinting must commit zero views"
    );
    rt.check_live_only(true);

    // Keyboard focus inside the enclosing `hover_group` row must not prematurely light the icon.
    rt.key(KeyEvent::from(Key::Tab));
    settle(&mut rt, &mut t);
    assert!(find_key(&rt, "gm-live").focused, "Tab reaches gm-live");
    assert_eq!(icon_color(&rt, "gm-live"), Some(ICON_MUTED), "focus must not trigger hover icon colour");

    // Disabled clicks are ignored; live click fires `on_press`.
    rt.pointer_down(dx, dy);
    rt.pointer_up(dx, dy);
    let (adx, ady) = rt.find("gm-active-disabled").unwrap();
    rt.pointer_down(adx, ady);
    rt.pointer_up(adx, ady);
    rt.pointer_move(bx, by);
    rt.pointer_down(bx, by);
    rt.pointer_up(bx, by);
    t += 1.0 / 60.0;
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.presses, 1);
    assert_eq!(rt.state.disabled_presses, 0);
}

#[test]
fn ghost_muted_from_el_with_and_high_contrast_legibility() {
    let k = distinct_ghost_kit();
    let mut no_hover = distinct_ghost_kit();
    no_hover.c.hover = Color::TRANSPARENT;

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

    // Live GhostMuted keeps the single-invocation `from_el_with` contract; forced Hover uses icon_base when filled.
    assert_eq!(collect(|b| b.variant(IconButtonVariant::GhostMuted), &k), vec![ICON_MUTED]);
    assert_eq!(collect(|b| b.variant(IconButtonVariant::GhostMuted).state(State::Hover), &k), vec![ICON_BASE]);
    assert_eq!(
        collect(|b| b.variant(IconButtonVariant::GhostMuted).state(State::Hover), &no_hover),
        vec![ICON_MUTED]
    );
    assert_eq!(collect(|b| b.variant(IconButtonVariant::GhostMuted).state(State::Pressed), &k), vec![ICON_BASE]);
    assert_eq!(collect(|b| b.variant(IconButtonVariant::GhostMuted).pressed(true), &k), vec![ICON_BASE]);
    assert_eq!(collect(|b| b.variant(IconButtonVariant::GhostMuted).expanded(true), &k), vec![ICON_BASE]);
    assert_eq!(collect(|b| b.variant(IconButtonVariant::GhostMuted).disabled(true), &k), vec![ICON_MUTED]);

    // High-contrast themes stay strictly more legible on hover in both dark and light modes.
    for dark in [false, true] {
        let high = Kit::neutral(dark).increased_contrast();
        let hover_bg = over(high.c.hover, high.c.bg_base);
        let rest_ratio = contrast_ratio(high.c.icon_muted, hover_bg);
        let hover_ratio = contrast_ratio(high.c.icon_base, hover_bg);
        assert!(
            hover_ratio > rest_ratio && hover_ratio >= 4.5,
            "dark={dark}: hover icon contrast {hover_ratio:.2} must exceed rest {rest_ratio:.2} and meet 4.5:1"
        );
    }
}
