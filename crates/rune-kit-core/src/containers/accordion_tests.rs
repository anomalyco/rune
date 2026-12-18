//! Tests for [`Accordion`], [`AccordionItem`], and [`AccordionMetrics`].

use std::f32::consts::PI;

use rune::{Color, Cx, El, Env, PaintCommand, Runtime, col, row, text};
use rune::rune_json::{Value, json};

use super::{Accordion, AccordionItem};
use crate::{AccordionMetrics, Button, Kit};

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);
}

fn find_el<S: 'static>(rt: &Runtime<S>, suffix: &str) -> rune::ElementInfo {
    let els = rt.elements();
    match els.iter().find(|e| e.path.ends_with(suffix)) {
        Some(found) => found.clone(),
        None => {
            let paths: Vec<&str> = els.iter().map(|e| e.path.as_str()).collect();
            panic!("missing element ending with {suffix:?} in {paths:?}");
        }
    }
}

fn click_rect<S: 'static>(rt: &mut Runtime<S>, rect: [f32; 4]) {
    let (x, y) = (rect[0] + rect[2] * 0.5, rect[1] + rect[3] * 0.5);
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    settle(rt);
}

fn find_a11y<'a>(node: &'a Value, key: &str) -> Option<&'a Value> {
    if node["key"] == key {
        return Some(node);
    }
    node["children"].as_array()?.iter().find_map(|c| find_a11y(c, key))
}

fn req_a11y<'a>(root: &'a Value, key: &str) -> &'a Value {
    find_a11y(root, key).unwrap_or_else(|| panic!("missing a11y node {key:?} in {root}"))
}

#[test]
fn accordion_preserves_aria_controls_and_custom_item_key_and_a11y_label() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let k = Kit::neutral(true);
        Accordion::new()
            .item(
                AccordionItem::new("General")
                    .key("general-section")
                    .a11y_label("General settings")
                    .expanded(true)
                    .child(text("Body")),
            )
            .item(AccordionItem::new("Blank Key").key("   ").a11y_label("  "))
            .build(&k)
            .key("acc")
    }

    let mut rt = Runtime::new((), view, (360.0, 200.0), Env::new(true, 1.0));
    settle(&mut rt);

    let tree = rt.accessibility_json();
    let general = req_a11y(&tree, "general-section");
    let trig = req_a11y(general, "trigger");
    assert_eq!(trig["name"], "General settings");
    assert_eq!(trig["controls"], json!(["content"]));
    assert_eq!(req_a11y(general, "content")["name"], "General settings");

    let item1 = req_a11y(&tree, "item1");
    let trig1 = req_a11y(item1, "trigger");
    assert_eq!(trig1["name"], "Blank Key");
    assert!(trig1.get("controls").is_none());
}

#[test]
fn accordion_inline_trailing_and_trailing_stay_siblings_of_trigger_button() {
    #[derive(Default)]
    struct App {
        toggles: u32,
        inline_clicks: u32,
        trailing_clicks: u32,
    }

    fn view(_: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        Accordion::new()
            .chevron(true)
            .item(
                AccordionItem::new("Audio")
                    .key("audio")
                    .on_toggle(|s: &mut App| s.toggles += 1)
                    .leading(text("L").key("lead-dot"))
                    .inline_trailing(
                        Button::new("Info")
                            .on_press(|s: &mut App| s.inline_clicks += 1)
                            .build(&k)
                            .key("info-btn"),
                    )
                    .trailing(
                        Button::new("Reset")
                            .on_press(|s: &mut App| s.trailing_clicks += 1)
                            .build(&k)
                            .key("reset-btn"),
                    ),
            )
            .build(&k)
            .key("acc")
    }

    let mut rt = Runtime::new(App::default(), view, (420.0, 160.0), Env::new(true, 1.0));
    settle(&mut rt);

    let tree = rt.accessibility_json();
    let audio = req_a11y(&tree, "audio");
    let trig = req_a11y(audio, "trigger");
    assert_eq!(trig["role"], "button");
    // Neither inline_trailing nor trailing may be nested inside role="button".
    assert!(find_a11y(trig, "info-btn").is_none(), "inline_trailing must not nest inside trigger: {trig}");
    assert!(find_a11y(trig, "reset-btn").is_none(), "trailing must not nest inside trigger: {trig}");
    assert_eq!(req_a11y(audio, "info-btn")["role"], "button");
    assert_eq!(req_a11y(audio, "reset-btn")["role"], "button");

    let info_rect = find_el(&rt, "/info-btn").rect;
    click_rect(&mut rt, info_rect);
    assert_eq!(rt.state.inline_clicks, 1);
    assert_eq!(rt.state.toggles, 0);

    let reset_rect = find_el(&rt, "/reset-btn").rect;
    click_rect(&mut rt, reset_rect);
    assert_eq!(rt.state.trailing_clicks, 1);
    assert_eq!(rt.state.toggles, 0);

    let trig_rect = find_el(&rt, "/audio/header/heading/trigger").rect;
    click_rect(&mut rt, trig_rect);
    assert_eq!(rt.state.toggles, 1);
}

#[test]
fn accordion_chevron_metrics_gap_and_borderless_disable_overlap() {
    #[derive(Default)]
    struct App {
        open: bool,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut k = Kit::neutral(true);
        k.metrics.accordion = Some(AccordionMetrics {
            chevron: true,
            gap: 8.0,
            border_width: 0.0,
            radius: 10.0,
            ..AccordionMetrics::kit(&k)
        });
        col().size(320.0, 260.0).child(
            Accordion::new()
                .header_padding(16.0, 6.0)
                .header_fill(Color { r: 0.2, g: 0.2, b: 0.2, a: 1.0 })
                .content_fill(Color { r: 0.1, g: 0.1, b: 0.1, a: 1.0 })
                .item(
                    AccordionItem::new("First")
                        .expanded(s.open)
                        .chevron_icon(k.glyph.chevron_down)
                        .chevron_color(k.c.icon_base)
                        .title_with(|font, ink| row().child(text("Custom First").font(font).color(ink)))
                        .child(text("Body 1")),
                )
                .item(AccordionItem::new("Second").chevron(false))
                .build(&k)
                .key("acc"),
        )
    }

    let mut rt = Runtime::new(App { open: false }, view, (320.0, 260.0), Env::new(true, 1.0));
    rt.set_system_reduced_motion(true);
    settle(&mut rt);

    // Item 1 starts 8 pt below Item 0 (gap = 8.0, no -1.0 border overlap).
    let r0 = find_el(&rt, "/acc/item0").rect;
    let r1 = find_el(&rt, "/acc/item1").rect;
    assert!(
        (r1[1] - (r0[1] + r0[3]) - 8.0).abs() < 0.5,
        "gap=8.0 must not overlap items: r0={r0:?}, r1={r1:?}",
    );

    // Item 0 has chevron, Item 1 opted out via `.chevron(false)`.
    assert!(rt.elements().iter().any(|e| e.path.ends_with("/acc/item0/heading/trigger/chevron")));
    assert!(!rt.elements().iter().any(|e| e.path.ends_with("/acc/item1/heading/trigger/chevron")));

    // Expanding rotates the chevron icon to PI under reduced motion.
    rt.update(|s, _| s.open = true);
    let snap = rt.frame_snapshot(1.0 / 60.0);
    let chev_idx = rt
        .elements()
        .iter()
        .position(|e| e.path.ends_with("/acc/item0/heading/trigger/chevron"))
        .expect("chevron element");
    let rot = snap
        .snapshot
        .commands
        .iter()
        .find_map(|cmd| match cmd {
            PaintCommand::Icon { element_index: Some(ei), rotation, .. } if *ei == chev_idx => Some(*rotation),
            _ => None,
        })
        .expect("chevron paint command");
    assert!((rot - PI).abs() < 1e-3, "expanded chevron should rotate PI, got {rot}");
}

#[test]
fn accordion_wrap_and_grow_header_expand_past_min_height() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let k = Kit::neutral(true);
        col().size(140.0, 200.0).child(
            Accordion::new()
                .width(140.0)
                .border(0.0, Color::TRANSPARENT)
                .item(
                    AccordionItem::new("A long accordion header title that wraps across several lines")
                        .wrap()
                        .grow_header(),
                )
                .build(&k)
                .key("acc"),
        )
    }

    let mut rt = Runtime::new((), view, (140.0, 200.0), Env::new(true, 1.0));
    settle(&mut rt);

    let trig = find_el(&rt, "/acc/item0/heading/trigger").rect;
    assert!(trig[3] > 32.0, "wrapping header should grow past 32 pt minimum height: {trig:?}");
}

#[test]
fn accordion_metrics_kit_defaults_keep_chevron_false() {
    let k = Kit::neutral(true);
    let m = AccordionMetrics::kit(&k);
    assert!(!m.chevron);
    assert_eq!(m.radius, k.radius.lg);
    assert_eq!(m.border_width, 1.0);
    assert_eq!(m.header_padding_x, 12.0);
    assert_eq!(m.header_padding_y, 8.0);
    assert_eq!(m.gap, 0.0);
    assert!(m.header_fill.is_none());
    assert!(m.content_fill.is_none());
}

#[test]
fn accordion_wraps_triggers_in_headings_and_navigates_enabled_headers_with_arrows() {
    use rune::{Key, KeyEvent, Mods};

    struct App {
        level: u8,
        outer_keys: usize,
    }
    fn focused_path(rt: &Runtime<App>) -> Option<String> {
        rt.elements().into_iter().find(|e| e.focused).map(|e| e.path)
    }
    fn press(rt: &mut Runtime<App>, key: Key, mods: Mods) {
        rt.key(KeyEvent { key, mods });
        settle(rt);
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        col()
            .on_key(|s: &mut App, _, _| {
                s.outer_keys += 1;
                true
            })
            .child(
                Accordion::new()
                    .heading_level(s.level)
                    .item(
                        AccordionItem::new("First")
                            .key("s0")
                            .expanded(true)
                            .child(Button::new("Inside").build(&k).key("inside-btn")),
                    )
                    .item(AccordionItem::new("Disabled").key("s1").disabled(true))
                    .item(AccordionItem::new("Third").key("s2").trailing(Button::new("Act").build(&k).key("act")))
                    .item(AccordionItem::new("Fourth").key("s3"))
                    .build(&k)
                    .key("acc"),
            )
    }

    let mut rt = Runtime::new(App { level: 2, outer_keys: 0 }, view, (360.0, 260.0), Env::new(true, 1.0));
    settle(&mut rt);

    let tree = rt.accessibility_json();
    let h0 = req_a11y(req_a11y(&tree, "s0"), "heading");
    assert_eq!((h0["role"].as_str(), h0["level"].as_u64()), (Some("heading"), Some(2)));
    assert!(find_a11y(h0, "trigger").is_some());
    assert!(find_a11y(h0, "content").is_none());
    let h2 = req_a11y(req_a11y(&tree, "s2"), "heading");
    assert!(find_a11y(h2, "act").is_none(), "trailing button must stay outside heading");

    // Out-of-range heading_level clamps to 1..=6.
    rt.update(|s, _| s.level = 0);
    settle(&mut rt);
    assert_eq!(req_a11y(req_a11y(&rt.accessibility_json(), "s0"), "heading")["level"], 1);
    rt.update(|s, _| s.level = 9);
    settle(&mut rt);
    assert_eq!(req_a11y(req_a11y(&rt.accessibility_json(), "s0"), "heading")["level"], 6);

    // ArrowDown skips disabled s1, wraps s3 -> s0; ArrowUp wraps s0 -> s3; Home/End jump to ends.
    let plain = Mods::default();
    rt.update(|_, tx| tx.focus_in("s0", "trigger", true));
    settle(&mut rt);
    assert!(focused_path(&rt).is_some_and(|p| p.ends_with("/s0/heading/trigger")));

    press(&mut rt, Key::Down, plain);
    assert!(focused_path(&rt).is_some_and(|p| p.ends_with("/s2/header/heading/trigger")));
    press(&mut rt, Key::Down, plain);
    assert!(focused_path(&rt).is_some_and(|p| p.ends_with("/s3/heading/trigger")));
    press(&mut rt, Key::Down, plain);
    assert!(focused_path(&rt).is_some_and(|p| p.ends_with("/s0/heading/trigger")));
    press(&mut rt, Key::Up, plain);
    assert!(focused_path(&rt).is_some_and(|p| p.ends_with("/s3/heading/trigger")));
    press(&mut rt, Key::Home, plain);
    assert!(focused_path(&rt).is_some_and(|p| p.ends_with("/s0/heading/trigger")));
    press(&mut rt, Key::End, plain);
    assert!(focused_path(&rt).is_some_and(|p| p.ends_with("/s3/heading/trigger")));
    assert_eq!(rt.state.outer_keys, 0);

    // Unrelated and modified keys are not swallowed; keys inside panel content are not intercepted.
    press(&mut rt, Key::Down, Mods { ctrl: true, ..plain });
    assert_eq!(rt.state.outer_keys, 1);
    rt.update(|_, tx| tx.focus("inside-btn", true));
    settle(&mut rt);
    press(&mut rt, Key::Down, plain);
    assert_eq!(rt.state.outer_keys, 2);
}

#[test]
fn accordion_arrow_navigation_stays_within_owning_default_keyed_instance() {
    use rune::{Key, KeyEvent, Mods};

    fn view(_: &(), _: &mut Cx<()>) -> El {
        let k = Kit::neutral(true);
        col()
            .size(360.0, 260.0)
            .child(Accordion::new().item(AccordionItem::new("A0")).item(AccordionItem::new("A1")).build(&k))
            .child(
                Accordion::new()
                    .item(AccordionItem::new("B0"))
                    .item(AccordionItem::new("B1").trailing(Button::new("X").build(&k).key("bx")))
                    .item(AccordionItem::new("B2").key("sec/2"))
                    .build(&k),
            )
    }
    let focused_path = |rt: &Runtime<()>| rt.elements().into_iter().find(|e| e.focused).map(|e| e.path);
    let press = |rt: &mut Runtime<()>, key: Key| {
        rt.key(KeyEvent { key, mods: Mods::default() });
        settle(rt);
    };

    let mut rt = Runtime::new((), view, (360.0, 260.0), Env::new(true, 1.0));
    settle(&mut rt);

    // Tab past A0 and A1 into the second default-keyed accordion's first header (B0).
    for _ in 0..3 {
        press(&mut rt, Key::Tab);
    }
    let b0 = focused_path(&rt).expect("B0 focused");
    assert!(b0.ends_with("/#1/item0/heading/trigger"), "expected B0, got {b0}");

    press(&mut rt, Key::Down);
    let b1 = focused_path(&rt).expect("B1 focused");
    assert!(b1.ends_with("/#1/item1/header/heading/trigger"), "expected B1, got {b1}");

    press(&mut rt, Key::Down);
    let b2 = focused_path(&rt).expect("B2 focused");
    assert!(b2.ends_with("/#1/#!sec%2F2/heading/trigger"), "expected B2, got {b2}");

    press(&mut rt, Key::Down);
    assert_eq!(focused_path(&rt).as_deref(), Some(b0.as_str()));

    press(&mut rt, Key::End);
    assert_eq!(focused_path(&rt).as_deref(), Some(b2.as_str()));

    press(&mut rt, Key::Home);
    assert_eq!(focused_path(&rt).as_deref(), Some(b0.as_str()));
}

#[test]
fn focus_in_keeps_literal_slash_key_distinct_from_canonical_focus_in_path() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let k = Kit::neutral(true);
        col()
            .key("page")
            .size(320.0, 160.0)
            .child(col().key("row").child(Button::new("Nested").build(&k).key("trigger")))
            .child(col().key("page/row").child(Button::new("Literal").build(&k).key("trigger")))
    }
    let focused_path = |rt: &Runtime<()>| rt.elements().into_iter().find(|e| e.focused).map(|e| e.path);

    let mut rt = Runtime::new((), view, (320.0, 160.0), Env::new(true, 1.0));
    settle(&mut rt);

    let nested = find_el(&rt, "/row/trigger").path;
    let literal = find_el(&rt, "/#!page%2Frow/trigger").path;
    let nested_scope = nested.strip_suffix("/trigger").unwrap().to_owned();
    assert_eq!(nested_scope, "page/row");

    // `focus_in("page/row", ...)` must match the literal `"page/row"` ancestor, not canonical `page/row`.
    rt.update(|_, tx| tx.focus_in("page/row", "trigger", true));
    settle(&mut rt);
    assert_eq!(focused_path(&rt).as_deref(), Some(literal.as_str()));

    // `focus_in_path` matches only the canonical path prefix.
    rt.update(|_, tx| tx.focus_in_path("page/row", "trigger", true));
    settle(&mut rt);
    assert_eq!(focused_path(&rt).as_deref(), Some(nested.as_str()));

    let literal_scope = literal.strip_suffix("/trigger").unwrap().to_owned();
    rt.update(move |_, tx| tx.focus_in_path(literal_scope, "trigger", true));
    settle(&mut rt);
    assert_eq!(focused_path(&rt).as_deref(), Some(literal.as_str()));
}
