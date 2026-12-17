use std::{cell::RefCell, rc::Rc};

use rune::{Color, Cx, Direction, El, Env, Pixels, Runtime, col, el};

use super::*;
use crate::over;

const fn rgb(r: f32, g: f32, b: f32) -> Color {
    Color { r, g, b, a: 1.0 }
}

const TEXT_BASE: Color = rgb(0.92, 0.93, 0.95);
const TEXT_MUTED: Color = rgb(0.62, 0.64, 0.68);
const TEXT_FAINT: Color = rgb(0.42, 0.44, 0.48);
const TEXT_CONTRAST: Color = rgb(0.08, 0.09, 0.11);
const SUBMIT_FG: Color = rgb(0.98, 0.96, 0.90);
const DANGER_FG: Color = rgb(0.92, 0.25, 0.28);
const WARNING_FG: Color = rgb(0.90, 0.68, 0.18);
const ICON_BASE: Color = rgb(0.80, 0.84, 0.88);
const ICON_MUTED: Color = rgb(0.50, 0.54, 0.60);
const ICON_FAINT: Color = rgb(0.34, 0.38, 0.42);
const SWATCH: Color = rgb(0.18, 0.68, 0.46);

fn distinct_slot_kit() -> Kit {
    let mut k = Kit::neutral(true);
    k.c.text_base = TEXT_BASE;
    k.c.text_muted = TEXT_MUTED;
    k.c.text_faint = TEXT_FAINT;
    k.c.text_contrast = TEXT_CONTRAST;
    k.c.submit_fg = SUBMIT_FG;
    k.c.danger.fg = DANGER_FG;
    k.c.warning.fg = WARNING_FG;
    k.c.icon_base = ICON_BASE;
    k.c.icon_muted = ICON_MUTED;
    k.c.icon_faint = ICON_FAINT;
    k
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
fn button_leading_and_trailing_with_pass_resolved_icon_color_across_variants_and_states() {
    let k = distinct_slot_kit();

    let collect_leading = |configure: fn(Button) -> Button| -> Vec<Color> {
        let seen = Rc::new(RefCell::new(Vec::new()));
        let sink = Rc::clone(&seen);
        // Attach `leading_with` before caller-chained `.variant(...)` / `.pressed(...)` / `.expanded(...)`.
        let base = Button::new("Action").leading_with(move |color| {
            sink.borrow_mut().push(color);
            el().size(14.0, 14.0).fill(color)
        });
        let _built = configure(base).build(&k);
        seen.borrow().clone()
    };

    let collect_trailing = |configure: fn(Button) -> Button| -> Vec<Color> {
        let seen = Rc::new(RefCell::new(Vec::new()));
        let sink = Rc::clone(&seen);
        let base = Button::new("Action").trailing_with(move |color| {
            sink.borrow_mut().push(color);
            el().size(12.0, 12.0).fill(color)
        });
        let _built = configure(base).build(&k);
        seen.borrow().clone()
    };

    let cases: &[(fn(Button) -> Button, Color)] = &[
        (|b| b, TEXT_BASE),
        (|b| b.variant(ButtonVariant::Neutral), TEXT_BASE),
        (|b| b.variant(ButtonVariant::Outline), TEXT_BASE),
        (|b| b.variant(ButtonVariant::Ghost), TEXT_BASE),
        (|b| b.variant(ButtonVariant::Loading), TEXT_BASE),
        (|b| b.variant(ButtonVariant::Contrast), TEXT_CONTRAST),
        (|b| b.variant(ButtonVariant::Submit), SUBMIT_FG),
        (|b| b.variant(ButtonVariant::Danger), DANGER_FG),
        (|b| b.variant(ButtonVariant::Warning), WARNING_FG),
        (|b| b.variant(ButtonVariant::GhostMuted), ICON_MUTED),
        (|b| b.variant(ButtonVariant::GhostMuted).pressed(false), ICON_MUTED),
        (|b| b.variant(ButtonVariant::GhostMuted).expanded(false), ICON_MUTED),
        (|b| b.variant(ButtonVariant::GhostMuted).pressed(true), ICON_BASE),
        (|b| b.variant(ButtonVariant::GhostMuted).expanded(true), ICON_BASE),
        (|b| b.variant(ButtonVariant::GhostMuted).disabled(true), ICON_MUTED),
        (|b| b.variant(ButtonVariant::GhostMuted).pressed(true).disabled(true), ICON_MUTED),
        (|b| b.variant(ButtonVariant::GhostMuted).expanded(true).disabled(true), ICON_MUTED),
        (|b| b.variant(ButtonVariant::GhostMuted).state(State::Hover), ICON_MUTED),
        (|b| b.variant(ButtonVariant::GhostMuted).state(State::Pressed), ICON_MUTED),
        (|b| b.variant(ButtonVariant::GhostMuted).state(State::Focus), ICON_MUTED),
        (|b| b.variant(ButtonVariant::GhostMuted).pressed(true).state(State::Hover), ICON_BASE),
        (|b| b.variant(ButtonVariant::GhostFaint), ICON_FAINT),
        (|b| b.variant(ButtonVariant::GhostFaint).pressed(true), ICON_FAINT),
        (|b| b.variant(ButtonVariant::Contrast).state(State::Hover), TEXT_CONTRAST),
        (|b| b.variant(ButtonVariant::Contrast).state(State::Pressed), TEXT_CONTRAST),
        (|b| b.variant(ButtonVariant::Contrast).disabled(true), TEXT_CONTRAST),
        (|b| b.variant(ButtonVariant::Danger).state(State::Hover), DANGER_FG),
        (|b| b.variant(ButtonVariant::Danger).disabled(true), DANGER_FG),
    ];

    for &(configure, expected) in cases {
        assert_eq!(collect_leading(configure), vec![expected]);
        assert_eq!(collect_trailing(configure), vec![expected]);
    }

    // Chaining `.leading(El)` after `.leading_with` replaces the callback (and vice versa).
    let overridden_lead = Rc::new(RefCell::new(0usize));
    let sink = Rc::clone(&overridden_lead);
    let _built = Button::new("Replaced")
        .leading_with(move |c| {
            *sink.borrow_mut() += 1;
            el().size(10.0, 10.0).fill(c)
        })
        .leading(el().size(10.0, 10.0).fill(SWATCH))
        .build(&k);
    assert_eq!(*overridden_lead.borrow(), 0);

    let replaced_lead = Rc::new(RefCell::new(Vec::new()));
    let sink = Rc::clone(&replaced_lead);
    let _built = Button::new("Replaced")
        .leading(el().size(10.0, 10.0).fill(SWATCH))
        .leading_with(move |c| {
            sink.borrow_mut().push(c);
            el().size(10.0, 10.0).fill(c)
        })
        .variant(ButtonVariant::Danger)
        .build(&k);
    assert_eq!(*replaced_lead.borrow(), vec![DANGER_FG]);

    let overridden_trail = Rc::new(RefCell::new(0usize));
    let sink = Rc::clone(&overridden_trail);
    let _built = Button::new("Replaced")
        .trailing_with(move |c| {
            *sink.borrow_mut() += 1;
            el().size(10.0, 10.0).fill(c)
        })
        .trailing(el().size(10.0, 10.0).fill(SWATCH))
        .build(&k);
    assert_eq!(*overridden_trail.borrow(), 0);

    let replaced_trail = Rc::new(RefCell::new(Vec::new()));
    let sink = Rc::clone(&replaced_trail);
    let _built = Button::new("Replaced")
        .trailing(el().size(10.0, 10.0).fill(SWATCH))
        .trailing_with(move |c| {
            sink.borrow_mut().push(c);
            el().size(10.0, 10.0).fill(c)
        })
        .variant(ButtonVariant::Warning)
        .build(&k);
    assert_eq!(*replaced_trail.borrow(), vec![WARNING_FG]);
}

#[test]
fn button_leading_and_trailing_with_preserve_gaps_and_match_icon_color() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let k = distinct_slot_kit();
        let slotted = |size: ControlSize, key: &'static str| {
            Button::new("Snap")
                .leading_with(|c| el().key("lead").size(10.0, 10.0).fill(c))
                .trailing_with(|c| el().key("trail").size(8.0, 8.0).fill(c))
                .control_size(size)
                .variant(ButtonVariant::GhostMuted)
                .pressed(true)
                .build(&k)
                .key(key)
        };
        col()
            .padding(8.0)
            .gap(8.0)
            .child(slotted(ControlSize::Mini, "mini"))
            .child(slotted(ControlSize::Small, "small"))
            .child(slotted(ControlSize::Regular, "regular"))
            .child(slotted(ControlSize::Large, "large"))
            .child(
                Button::new("Both")
                    .leading_with(|c| el().key("lead").size(10.0, 10.0).fill(c))
                    .icon(k.glyph.check)
                    .trailing_with(|c| el().key("trail").size(8.0, 8.0).fill(c))
                    .control_size(ControlSize::Mini)
                    .variant(ButtonVariant::GhostMuted)
                    .build(&k)
                    .key("mini-both"),
            )
    }

    let mut rt = Runtime::new((), view, (320.0, 260.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);

    let k = distinct_slot_kit();
    let els = rt.elements();
    let find = |key: &str| {
        els.iter()
            .find(|e| e.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("missing {key}"))
    };
    let child_of = |parent_key: &str, child_key: &str| {
        let path = format!("{}/{child_key}", find(parent_key).path);
        els.iter()
            .find(|e| e.path == path)
            .unwrap_or_else(|| panic!("missing {path}"))
    };

    for (key, size, expected_gap) in [
        ("mini", ControlSize::Mini, 4.0f32),
        ("small", ControlSize::Small, 6.0f32),
        ("regular", ControlSize::Regular, 6.0f32),
        ("large", ControlSize::Large, 6.0f32),
    ] {
        let btn = find(key);
        let lead = child_of(key, "lead");
        let label = child_of(key, "label");
        let trail = child_of(key, "trail");
        assert_eq!(btn.rect[3], k.button_metrics(size).height, "{key} height");
        assert_eq!(lead.fill, ICON_BASE, "{key} leading color");
        assert_eq!(trail.fill, ICON_BASE, "{key} trailing color");
        let lead_gap = label.rect[0] - (lead.rect[0] + lead.rect[2]);
        let trail_gap = trail.rect[0] - (label.rect[0] + label.rect[2]);
        assert!(
            (lead_gap - expected_gap).abs() < 0.5,
            "{key} leading gap {lead_gap} != {expected_gap}"
        );
        assert!(
            (trail_gap - expected_gap).abs() < 0.5,
            "{key} trailing gap {trail_gap} != {expected_gap}"
        );
    }

    // `leading_with` and `trailing_with` match `Button::icon`'s exact resolved colour and 4 pt Mini gap.
    let lead = child_of("mini-both", "lead");
    let ic = child_of("mini-both", "icon");
    let label = child_of("mini-both", "label");
    let trail = child_of("mini-both", "trail");
    assert_eq!(ic.text_color, Some(ICON_MUTED));
    assert_eq!(lead.fill, ICON_MUTED);
    assert_eq!(trail.fill, ICON_MUTED);
    assert!((ic.rect[0] - (lead.rect[0] + lead.rect[2]) - 4.0).abs() < 0.5);
    assert!((label.rect[0] - (ic.rect[0] + ic.rect[2]) - 4.0).abs() < 0.5);
    assert!((trail.rect[0] - (label.rect[0] + label.rect[2]) - 4.0).abs() < 0.5);
}

#[test]
fn button_leading_and_trailing_with_render_variants_hover_disabled_a11y_and_rtl() {
    #[derive(Default)]
    struct App {
        rtl: bool,
        presses: usize,
        disabled_presses: usize,
        mask: Option<Pixels>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = distinct_slot_kit();
        let dir = if s.rtl { Direction::Rtl } else { Direction::Ltr };
        let mask = s.mask.as_ref().unwrap().clone();
        col()
            .dir(dir)
            .padding(8.0)
            .gap(8.0)
            .child(
                Button::new("Save")
                    .leading_with(move |c| el().key("lead").size(12.0, 12.0).pixels(&mask).pixels_tint(c))
                    .trailing_with(|c| el().key("trail").size(10.0, 10.0).fill(c))
                    .variant(ButtonVariant::Contrast)
                    .on_press(|s: &mut App| s.presses += 1)
                    .build(&k)
                    .key("contrast"),
            )
            .child(
                Button::new("Delete")
                    .leading_with(|c| el().key("lead").size(12.0, 12.0).fill(c))
                    .variant(ButtonVariant::Danger)
                    .build(&k)
                    .key("danger"),
            )
            .child(
                Button::new("Grid")
                    .leading_with(|c| el().key("lead").size(12.0, 12.0).fill(c))
                    .variant(ButtonVariant::GhostMuted)
                    .build(&k)
                    .key("gm-rest"),
            )
            .child(
                Button::new("Grid active")
                    .leading_with(|c| el().key("lead").size(12.0, 12.0).fill(c))
                    .trailing_with(|c| el().key("trail").size(10.0, 10.0).fill(c))
                    .variant(ButtonVariant::GhostMuted)
                    .pressed(true)
                    .build(&k)
                    .key("gm-pressed"),
            )
            .child(
                Button::new("Layers")
                    .leading_with(|c| el().key("lead").size(12.0, 12.0).fill(c))
                    .variant(ButtonVariant::GhostMuted)
                    .expanded(true)
                    .build(&k)
                    .key("gm-expanded"),
            )
            .child(
                Button::new("Hover muted")
                    .leading_with(|c| el().key("lead").size(12.0, 12.0).fill(c))
                    .variant(ButtonVariant::GhostMuted)
                    .state(State::Hover)
                    .build(&k)
                    .key("gm-hover"),
            )
            .child(
                Button::new("Disabled muted")
                    .leading_with(|c| el().key("lead").size(12.0, 12.0).fill(c))
                    .variant(ButtonVariant::GhostMuted)
                    .pressed(true)
                    .disabled(true)
                    .on_press(|s: &mut App| s.disabled_presses += 1)
                    .build(&k)
                    .key("gm-disabled"),
            )
            .child(
                Button::new("Disabled contrast")
                    .leading_with(|c| el().key("lead").size(12.0, 12.0).fill(c))
                    .variant(ButtonVariant::Contrast)
                    .disabled(true)
                    .build(&k)
                    .key("contrast-disabled"),
            )
            .child(
                Button::new("Fixed")
                    .leading(el().key("fixed-lead").size(12.0, 12.0).fill(SWATCH))
                    .variant(ButtonVariant::Contrast)
                    .build(&k)
                    .key("fixed"),
            )
            .child(
                Button::new("Rolling")
                    .rolling("roll-slot-key")
                    .leading_with(|c| el().key("roll-lead").size(10.0, 10.0).fill(c))
                    .trailing_with(|c| el().key("roll-trail").size(10.0, 10.0).fill(c))
                    .build(&k)
                    .key("rolling"),
            )
    }

    let mask = Pixels::from_rgba(4, 4, vec![255; 4 * 4 * 4]);
    let app = App { mask: Some(mask), ..App::default() };
    let mut rt = Runtime::new(app, view, (320.0, 480.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);

    let k = distinct_slot_kit();
    let find_key = |rt: &Runtime<App>, key: &str| {
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("missing {key}"))
    };
    let find_sub = |rt: &Runtime<App>, parent_key: &str, child_key: &str| {
        let p = find_key(rt, parent_key).path;
        let full = format!("{p}/{child_key}");
        rt.elements()
            .into_iter()
            .find(|e| e.path == full)
            .unwrap_or_else(|| panic!("missing {full}"))
    };

    assert_eq!(find_sub(&rt, "contrast", "trail").fill, TEXT_CONTRAST);
    assert_eq!(find_sub(&rt, "danger", "lead").fill, DANGER_FG);
    assert_eq!(find_sub(&rt, "gm-rest", "lead").fill, ICON_MUTED);
    assert_eq!(find_sub(&rt, "gm-pressed", "lead").fill, ICON_BASE);
    assert_eq!(find_sub(&rt, "gm-pressed", "trail").fill, ICON_BASE);
    assert_eq!(find_sub(&rt, "gm-expanded", "lead").fill, ICON_BASE);
    assert_eq!(find_sub(&rt, "gm-hover", "lead").fill, ICON_MUTED);
    assert_eq!(find_key(&rt, "gm-hover").fill, over(k.c.hover, Color::TRANSPARENT));

    // Disabled buttons keep dimmed opacity and stay unfocusable.
    assert_eq!(find_sub(&rt, "gm-disabled", "lead").fill, ICON_MUTED);
    assert_eq!(find_key(&rt, "gm-disabled").layer_opacity, 0.5);
    assert!(!find_key(&rt, "gm-disabled").focusable);
    assert_eq!(find_sub(&rt, "contrast-disabled", "lead").fill, TEXT_CONTRAST);
    assert_eq!(find_key(&rt, "contrast-disabled").layer_opacity, 0.4);
    assert!(!find_key(&rt, "contrast-disabled").focusable);

    // Fixed `Button::leading(El)` stays backward-compatible and untouched by variant tinting.
    assert_eq!(find_sub(&rt, "fixed", "fixed-lead").fill, SWATCH);

    // Rolling button carries `leading_with` and `trailing_with` with resolved icon colour.
    assert_eq!(find_sub(&rt, "rolling", "roll-lead").fill, TEXT_BASE);
    assert_eq!(find_sub(&rt, "rolling", "roll-trail").fill, TEXT_BASE);

    // Accessibility tree names the button and omits custom leading/trailing slots.
    let a11y = rt.accessibility_json();
    let a11y_btn = find_a11y(&a11y, "contrast").expect("contrast in a11y tree");
    assert_eq!(a11y_btn["role"], "button");
    assert_eq!(a11y_btn["name"], "Save");
    assert!(find_a11y(&a11y, "lead").is_none());
    assert!(find_a11y(&a11y, "trail").is_none());

    // Live hover on GhostMuted lights the hover surface while preserving the leading slot; clicks fire only when enabled.
    assert_eq!(find_key(&rt, "gm-rest").hover, 0.0);
    let (gx, gy) = rt.find("gm-rest").unwrap();
    rt.pointer_move(gx, gy);
    rt.frame(0.016);
    rt.settle_all();
    rt.frame(0.032);
    assert_eq!(find_key(&rt, "gm-rest").hover, 1.0);
    assert_eq!(find_sub(&rt, "gm-rest", "lead").fill, ICON_MUTED);

    let (cx, cy) = rt.find("contrast").unwrap();
    rt.pointer_down(cx, cy);
    rt.pointer_up(cx, cy);
    let (dx, dy) = rt.find("gm-disabled").unwrap();
    rt.pointer_down(dx, dy);
    rt.pointer_up(dx, dy);
    rt.frame(0.048);
    assert_eq!(rt.state.presses, 1);
    assert_eq!(rt.state.disabled_presses, 0);

    // RTL flips inline order: trail < label < lead.
    rt.state.rtl = true;
    rt.frame(0.064);
    rt.settle_all();
    rt.frame(0.08);
    let r_lead = find_sub(&rt, "gm-pressed", "lead");
    let r_label = find_sub(&rt, "gm-pressed", "label");
    let r_trail = find_sub(&rt, "gm-pressed", "trail");
    assert!(
        r_trail.rect[0] < r_label.rect[0] && r_label.rect[0] < r_lead.rect[0],
        "RTL order: trail < label < lead"
    );
}

#[test]
fn button_mirror_icon_in_rtl_flips_glyph_only_when_enabled_in_rtl() {
    use rune::PaintCommand;

    fn view(_: &(), _: &mut Cx<()>) -> El {
        let k = distinct_slot_kit();
        col()
            .gap(6.0)
            .child(
                col()
                    .dir(Direction::Rtl)
                    .gap(4.0)
                    .child(
                        Button::new("Next")
                            .icon(k.glyph.caret_right)
                            .build(&k)
                            .key("rtl-default"),
                    )
                    .child(
                        Button::new("Next")
                            .icon(k.glyph.caret_right)
                            .mirror_icon_in_rtl(true)
                            .build(&k)
                            .key("rtl-mirrored"),
                    )
                    .child(
                        Button::new("Next")
                            .icon(k.glyph.caret_right)
                            .mirror_icon_in_rtl(true)
                            .mirror_icon_in_rtl(false)
                            .build(&k)
                            .key("rtl-off"),
                    ),
            )
            .child(
                col()
                    .dir(Direction::Ltr)
                    .gap(4.0)
                    .child(
                        Button::new("Next")
                            .icon(k.glyph.caret_right)
                            .mirror_icon_in_rtl(true)
                            .build(&k)
                            .key("ltr-mirrored"),
                    ),
            )
    }

    let mut rt = Runtime::new((), view, (240.0, 220.0), Env::new(true, 1.0));
    let out = rt.frame_snapshot(0.0);
    let els = rt.elements();

    let icon_snap = |btn_key: &str| -> ([f32; 4], Option<[f32; 6]>) {
        let btn = els
            .iter()
            .find(|e| e.key.as_deref() == Some(btn_key))
            .unwrap_or_else(|| panic!("missing {btn_key}"));
        let path = format!("{}/icon", btn.path);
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

    let assert_mirrored = |btn_key: &str, expected: bool| {
        let (rect, tx) = icon_snap(btn_key);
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

    assert_mirrored("rtl-default", false);
    assert_mirrored("rtl-mirrored", true);
    assert_mirrored("rtl-off", false);
    assert_mirrored("ltr-mirrored", false);
}
