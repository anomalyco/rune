//! Parity tests verifying styled [`Collapsible`] and [`Accordion`] consume
//! [`crate::headless::Disclosure`] as their single source of truth for disclosure semantics.

use std::f32::consts::FRAC_PI_2;

use rune::a11y::{Action, Node, NodeId};
use rune::{Cx, Direction, El, Env, Key, KeyEvent, Mods, PaintCommand, Runtime, Spring, col, row, text};
use rune::rune_json::{Value, json};

use super::Collapsible;
use crate::headless::{Disclosure, DisclosureEffect, DisclosureEvent, DisclosureState};
#[cfg(feature = "extra-widgets")]
use crate::{Accordion, AccordionItem};
use crate::{Button, Kit};

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);
}

fn press_key<S: 'static>(rt: &mut Runtime<S>, key: Key) {
    rt.key(KeyEvent { key, mods: Mods::default() });
    settle(rt);
}

fn click_rect<S: 'static>(rt: &mut Runtime<S>, rect: [f32; 4]) {
    let (x, y) = (rect[0] + rect[2] * 0.5, rect[1] + rect[3] * 0.5);
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    settle(rt);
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

fn find_a11y<'a>(node: &'a Value, key: &str) -> Option<&'a Value> {
    if node["key"] == key {
        return Some(node);
    }
    node["children"].as_array()?.iter().find_map(|c| find_a11y(c, key))
}

fn req_a11y<'a>(root: &'a Value, key: &str) -> &'a Value {
    match find_a11y(root, key) {
        Some(n) => n,
        None => panic!("missing a11y node keyed {key:?} in {root}"),
    }
}

fn states(node: &Value) -> Vec<&str> {
    node["states"].as_array().map_or(Vec::new(), |arr| arr.iter().filter_map(Value::as_str).collect())
}

fn actions(node: &Value) -> Vec<&str> {
    node["actions"].as_array().map_or(Vec::new(), |arr| arr.iter().filter_map(Value::as_str).collect())
}

fn has_descendant_role(node: &Value, role: &str) -> bool {
    node["children"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|c| c["role"] == role || has_descendant_role(c, role))
}

fn ak_find_in_subtree(nodes: &[(NodeId, Node)], root: NodeId, key: &str) -> Option<NodeId> {
    let (_, node) = nodes.iter().find(|(id, _)| *id == root)?;
    if node.author_id() == Some(key) {
        return Some(root);
    }
    node.children().iter().find_map(|&child| ak_find_in_subtree(nodes, child, key))
}

#[test]
fn collapsible_matches_headless_disclosure_aria_controls_and_keyboard() {
    #[derive(Default)]
    struct App {
        headless: DisclosureState,
        styled: DisclosureState,
        headless_effects: Vec<DisclosureEffect>,
        styled_effects: Vec<DisclosureEffect>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        col()
            .gap(8.0)
            .padding(8.0)
            .child(
                Disclosure::new("hd", s.headless.is_open())
                    .label("Details")
                    .trigger(row().size(120.0, 32.0).child(text("Details").a11y_hidden()))
                    .content_with(|| col().size(120.0, 24.0).child(text("Headless body")))
                    .on_toggle(|s: &mut App| {
                        s.headless_effects = s.headless.step(DisclosureEvent::Toggle).into_iter().collect();
                    })
                    .build(),
            )
            .child(
                Collapsible::new("Details", s.styled.is_open())
                    .child(text("Styled body"))
                    .on_toggle(|s: &mut App| {
                        s.styled_effects = s.styled.step(DisclosureEvent::Toggle).into_iter().collect();
                    })
                    .build(&k)
                    .key("styled"),
            )
    }

    let mut rt = Runtime::new(App::default(), view, (360.0, 240.0), Env::new(true, 1.0));
    settle(&mut rt);

    // Closed state parity: role, name, collapsed state, actions, no controls, no content region.
    let tree = rt.accessibility_json();
    let hd_trig = req_a11y(&tree, "hd-trigger");
    let st_root = req_a11y(&tree, "styled");
    let st_trig = req_a11y(st_root, "trigger");
    assert_eq!(st_root["role"], req_a11y(&tree, "hd")["role"]);
    assert_eq!(st_trig["role"], hd_trig["role"]);
    assert_eq!(st_trig["role"], "button");
    assert_eq!(st_trig["name"], hd_trig["name"]);
    assert_eq!(states(st_trig), states(hd_trig));
    assert!(states(st_trig).contains(&"collapsed"));
    assert_eq!(actions(st_trig), actions(hd_trig));
    assert!(actions(st_trig).contains(&"expand"));
    assert!(hd_trig.get("controls").is_none());
    assert!(st_trig.get("controls").is_none());
    assert!(find_a11y(&tree, "hd-content").is_none());
    assert!(find_a11y(st_root, "content").is_none());

    // Enter activates both focused triggers.
    rt.update(|_, tx| tx.focus("hd-trigger", true));
    settle(&mut rt);
    press_key(&mut rt, Key::Enter);
    assert!(rt.state.headless.is_open());
    assert_eq!(rt.state.headless_effects, vec![DisclosureEffect::FocusContent]);

    rt.update(|_, tx| tx.focus("trigger", true));
    settle(&mut rt);
    press_key(&mut rt, Key::Enter);
    assert!(rt.state.styled.is_open());
    assert_eq!(rt.state.styled_effects, vec![DisclosureEffect::FocusContent]);

    // Open state parity: expanded state, collapse action, controls relation, region role & name.
    let tree = rt.accessibility_json();
    let hd_trig = req_a11y(&tree, "hd-trigger");
    let hd_content = req_a11y(&tree, "hd-content");
    let st_root = req_a11y(&tree, "styled");
    let st_trig = req_a11y(st_root, "trigger");
    let st_content = req_a11y(st_root, "content");
    assert!(states(hd_trig).contains(&"expanded"));
    assert!(states(st_trig).contains(&"expanded"));
    assert_eq!(actions(st_trig), actions(hd_trig));
    assert!(actions(st_trig).contains(&"collapse"));
    assert_eq!(hd_trig["controls"], json!(["hd-content"]));
    assert_eq!(st_trig["controls"], json!(["content"]));
    assert_eq!(st_content["role"], hd_content["role"]);
    assert_eq!(st_content["role"], "region");
    assert_eq!(st_content["name"], hd_content["name"]);
    assert_eq!(st_content["name"], "Details");

    // Space closes both focused triggers and clears controls + content region.
    press_key(&mut rt, Key::Text(" ".into()));
    assert!(!rt.state.styled.is_open());
    assert_eq!(rt.state.styled_effects, vec![DisclosureEffect::FocusTrigger]);

    rt.update(|_, tx| tx.focus("hd-trigger", true));
    settle(&mut rt);
    press_key(&mut rt, Key::Text(" ".into()));
    assert!(!rt.state.headless.is_open());
    assert_eq!(rt.state.headless_effects, vec![DisclosureEffect::FocusTrigger]);

    let tree = rt.accessibility_json();
    assert!(req_a11y(&tree, "hd-trigger").get("controls").is_none());
    assert!(req_a11y(req_a11y(&tree, "styled"), "trigger").get("controls").is_none());
    assert!(find_a11y(req_a11y(&tree, "styled"), "content").is_none());

    // Assistive Expand / Collapse toggles styled Collapsible cleanly.
    assert!(rt.accessibility_action("trigger", Action::Expand, None));
    settle(&mut rt);
    assert!(rt.state.styled.is_open());
    assert!(rt.accessibility_action("trigger", Action::Collapse, None));
    settle(&mut rt);
    assert!(!rt.state.styled.is_open());
}

#[test]
fn collapsible_matches_headless_disclosure_disabled_blocking() {
    #[derive(Default)]
    struct App {
        headless_toggles: u32,
        styled_toggles: u32,
        styled_tx_toggles: u32,
    }

    fn view(_: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        col()
            .gap(8.0)
            .padding(8.0)
            .child(
                Disclosure::new("hd", false)
                    .label("Locked")
                    .disabled(true)
                    .trigger(row().size(120.0, 32.0).child(text("Locked").a11y_hidden()))
                    .on_toggle(|s: &mut App| s.headless_toggles += 1)
                    .build(),
            )
            .child(
                Collapsible::new("Locked", false)
                    .disabled(true)
                    .on_toggle(|s: &mut App| s.styled_toggles += 1)
                    .on_toggle_tx(|s: &mut App, _| s.styled_tx_toggles += 1)
                    .build(&k)
                    .key("styled"),
            )
    }

    let mut rt = Runtime::new(App::default(), view, (360.0, 200.0), Env::new(true, 1.0));
    settle(&mut rt);

    let tree = rt.accessibility_json();
    let hd_trig = req_a11y(&tree, "hd-trigger");
    let st_trig = req_a11y(req_a11y(&tree, "styled"), "trigger");
    assert_eq!(st_trig["role"], hd_trig["role"]);
    assert_eq!(states(st_trig), states(hd_trig));
    assert!(states(st_trig).contains(&"disabled"));
    assert!(states(st_trig).contains(&"collapsed"));
    assert!(actions(hd_trig).is_empty());
    assert!(actions(st_trig).is_empty());
    assert!(st_trig.get("controls").is_none());

    // Pointer clicks are ignored on both.
    let hd_rect = find_el(&rt, "/hd/hd-trigger").rect;
    let st_rect = find_el(&rt, "/styled/trigger").rect;
    click_rect(&mut rt, hd_rect);
    click_rect(&mut rt, st_rect);

    // Focus requests + keyboard activation are ignored on both.
    rt.update(|_, tx| tx.focus("hd-trigger", true));
    settle(&mut rt);
    press_key(&mut rt, Key::Enter);
    press_key(&mut rt, Key::Text(" ".into()));

    rt.update(|_, tx| tx.focus("trigger", true));
    settle(&mut rt);
    press_key(&mut rt, Key::Enter);
    press_key(&mut rt, Key::Text(" ".into()));

    assert_eq!((rt.state.headless_toggles, rt.state.styled_toggles, rt.state.styled_tx_toggles), (0, 0, 0));
}

#[test]
fn collapsible_trailing_stays_outside_trigger_button_and_controls_stays_scoped() {
    #[derive(Default)]
    struct App {
        first_open: bool,
        second_open: bool,
        toggles: u32,
        resets: u32,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        col()
            .gap(8.0)
            .child(
                Collapsible::new("First", s.first_open)
                    .trailing(Button::new("Reset").on_press(|s: &mut App| s.resets += 1).build(&k).key("reset"))
                    .on_toggle(|s: &mut App| {
                        s.first_open = !s.first_open;
                        s.toggles += 1;
                    })
                    .child(text("First body"))
                    .build(&k)
                    .key("first"),
            )
            .child(
                Collapsible::new("Second", s.second_open)
                    .on_toggle(|s: &mut App| s.second_open = !s.second_open)
                    .child(text("Second body"))
                    .build(&k)
                    .key("second"),
            )
    }

    let mut rt = Runtime::new(App { first_open: false, second_open: true, toggles: 0, resets: 0 }, view, (400.0, 240.0), Env::new(true, 1.0));
    settle(&mut rt);

    // Trailing button lives beside `trigger` inside `header`, never nested inside Role::Button.
    let tree = rt.accessibility_json();
    let first = req_a11y(&tree, "first");
    let header = req_a11y(first, "header");
    let first_trig = req_a11y(header, "trigger");
    let trailing = req_a11y(header, "trailing");
    let reset = req_a11y(trailing, "reset");
    assert_eq!(first_trig["role"], "button");
    assert!(!has_descendant_role(first_trig, "button"), "trailing button must stay outside trigger button: {first_trig}");
    assert_eq!(reset["role"], "button");
    assert_eq!(reset["name"], "Reset");
    assert!(find_a11y(first_trig, "reset").is_none());

    // Pressing trailing does not toggle the section.
    let reset_rect = find_el(&rt, "/first/header/trailing/reset").rect;
    click_rect(&mut rt, reset_rect);
    assert_eq!((rt.state.resets, rt.state.toggles, rt.state.first_open), (1, 0, false));

    // Pressing trigger opens `first`; each open collapsible controls its own content NodeId.
    let trig_rect = find_el(&rt, "/first/header/trigger").rect;
    click_rect(&mut rt, trig_rect);
    assert_eq!((rt.state.resets, rt.state.toggles, rt.state.first_open), (1, 1, true));

    let tree = rt.accessibility_json();
    assert_eq!(req_a11y(req_a11y(&tree, "first"), "trigger")["controls"], json!(["content"]));
    assert_eq!(req_a11y(req_a11y(&tree, "second"), "trigger")["controls"], json!(["content"]));

    let update = rt.accessibility_tree();
    let find_root = |key: &str| match update.nodes.iter().find(|(_, n)| n.author_id() == Some(key)) {
        Some((id, _)) => *id,
        None => panic!("missing AccessKit node keyed {key:?}"),
    };
    let first_id = find_root("first");
    let second_id = find_root("second");
    let first_trig_id = ak_find_in_subtree(&update.nodes, first_id, "trigger").unwrap_or_else(|| panic!("no first trigger"));
    let first_content_id = ak_find_in_subtree(&update.nodes, first_id, "content").unwrap_or_else(|| panic!("no first content"));
    let second_trig_id = ak_find_in_subtree(&update.nodes, second_id, "trigger").unwrap_or_else(|| panic!("no second trigger"));
    let second_content_id = ak_find_in_subtree(&update.nodes, second_id, "content").unwrap_or_else(|| panic!("no second content"));
    assert_ne!(first_content_id, second_content_id);

    let node_of = |target: NodeId| -> &Node {
        match update.nodes.iter().find(|(id, _)| *id == target) {
            Some((_, n)) => n,
            None => panic!("missing node {target:?}"),
        }
    };
    assert_eq!(node_of(first_trig_id).controls(), &[first_content_id]);
    assert_eq!(node_of(second_trig_id).controls(), &[second_content_id]);
}

#[cfg(feature = "extra-widgets")]
#[test]
fn accordion_consumes_disclosure_and_preserves_golden_without_controls() {
    #[derive(Default)]
    struct App {
        open: bool,
        disabled_toggles: u32,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        Accordion::new()
            .item(
                AccordionItem::new("General")
                    .expanded(s.open)
                    .on_toggle(|s: &mut App| s.open = !s.open)
                    .child(text("Name and icon")),
            )
            .item(
                AccordionItem::new("Advanced")
                    .disabled(true)
                    .on_toggle(|s: &mut App| s.disabled_toggles += 1),
            )
            .build(&k)
            .key("acc")
    }

    let mut rt = Runtime::new(App::default(), view, (360.0, 200.0), Env::new(true, 1.0));
    settle(&mut rt);

    // Focus item0 trigger and toggle with Enter (inherited from headless::Disclosure).
    rt.update(|_, tx| tx.focus("item0", true));
    settle(&mut rt);
    press_key(&mut rt, Key::Enter);
    assert!(rt.state.open);

    let tree = rt.accessibility_json();
    let item0 = req_a11y(&tree, "item0");
    let trig = req_a11y(item0, "trigger");
    let content = req_a11y(item0, "content");
    assert_eq!(trig["role"], "button");
    assert!(states(trig).contains(&"expanded"));
    assert_eq!(trig["controls"], json!(["content"]));
    assert_eq!(content["role"], "region");
    assert_eq!(content["name"], "General");

    // Space closes item0.
    press_key(&mut rt, Key::Text(" ".into()));
    assert!(!rt.state.open);

    // Disabled item blocks pointer clicks and stays non-actionable.
    let item1 = req_a11y(&tree, "item1");
    let dis_trig = req_a11y(item1, "trigger");
    assert!(states(dis_trig).contains(&"disabled"));
    assert!(actions(dis_trig).is_empty());
    let dis_rect = find_el(&rt, "acc/item1/heading/trigger").rect;
    click_rect(&mut rt, dis_rect);
    assert_eq!(rt.state.disabled_toggles, 0);
}

#[test]
fn disclosure_custom_keys_override_defaults_and_blank_falls_back() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .child(
                Disclosure::new("custom", false)
                    .open(true)
                    .trigger_key("head")
                    .content_key("body")
                    .label("Custom")
                    .trigger(row().size(80.0, 20.0))
                    .content_with(|| col().size(80.0, 20.0).child(text("Inside")))
                    .build(),
            )
            .child(
                Disclosure::new("fallback", true)
                    .trigger_key("   ")
                    .content_key("")
                    .label("Fallback")
                    .trigger(row().size(80.0, 20.0))
                    .content_with(|| col().size(80.0, 20.0).child(text("Default")))
                    .build(),
            )
    }

    let mut rt = Runtime::new((), view, (240.0, 160.0), Env::new(true, 1.0));
    settle(&mut rt);

    let tree = rt.accessibility_json();
    let custom = req_a11y(&tree, "custom");
    let head = req_a11y(custom, "head");
    assert_eq!(head["controls"], json!(["body"]));
    assert_eq!(req_a11y(custom, "body")["role"], "region");

    let fallback = req_a11y(&tree, "fallback");
    let fb_trig = req_a11y(fallback, "fallback-trigger");
    assert_eq!(fb_trig["controls"], json!(["fallback-content"]));
    assert_eq!(req_a11y(fallback, "fallback-content")["role"], "region");
}

struct ArrowSnap {
    name: String,
    rect: [f32; 4],
    rotation: f32,
    mirror_tx: Option<[f32; 6]>,
}

fn arrow_icon_in_snapshot<S: 'static>(rt: &mut Runtime<S>, dt: f64, suffix: &str) -> ArrowSnap {
    let out = rt.frame_snapshot(dt);
    let els = rt.elements();
    let idx = els.iter().position(|e| e.path.ends_with(suffix)).unwrap_or_else(|| {
        let paths: Vec<&str> = els.iter().map(|e| e.path.as_str()).collect();
        panic!("missing element ending with {suffix:?} in {paths:?}");
    });
    let mut stack: Vec<Option<[f32; 6]>> = Vec::new();
    for cmd in &out.snapshot.commands {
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
fn collapsible_disclosure_glyph_rotates_mirrors_in_rtl_and_snaps_under_reduced_motion() {
    struct App {
        open: bool,
        dir: Direction,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        col()
            .dir(s.dir)
            .size(320.0, 160.0)
            .child(
                Collapsible::new("Details", s.open)
                    .arrow_always()
                    .child(text("Body"))
                    .build(&k)
                    .key("item"),
            )
    }

    let suffix = "/item/trigger/#0/arrow/#0";
    for (dir, reduced) in [
        (Direction::Ltr, false),
        (Direction::Ltr, true),
        (Direction::Rtl, false),
        (Direction::Rtl, true),
    ] {
        let rtl = dir == Direction::Rtl;
        let mut rt = Runtime::new(App { open: false, dir }, view, (320.0, 160.0), Env::new(true, 1.0));
        rt.set_system_reduced_motion(reduced);

        let closed = arrow_icon_in_snapshot(&mut rt, 0.0, suffix);
        assert_eq!(closed.name, "kit-triangle-right");
        assert_mirror_transform(&closed, rtl);
        assert!(
            closed.rotation.abs() < 1e-4 && !closed.rotation.is_sign_negative(),
            "closed glyph starts at +0.0 in {dir:?}, got {}",
            closed.rotation,
        );

        // Expand: smooth rotation on k.motion.disclosure, or immediate snap under reduced motion.
        rt.update(|s, _| s.open = true);
        let f1 = arrow_icon_in_snapshot(&mut rt, 1.0 / 60.0, suffix);
        assert_eq!(f1.name, "kit-triangle-right");
        assert_mirror_transform(&f1, rtl);
        if reduced {
            assert!(
                (f1.rotation - FRAC_PI_2).abs() < 1e-4,
                "reduced motion opens at once in {dir:?}: {}",
                f1.rotation,
            );
        } else {
            let mid = arrow_icon_in_snapshot(&mut rt, 2.0 / 60.0, suffix);
            assert_eq!(mid.name, "kit-triangle-right");
            assert_mirror_transform(&mid, rtl);
            assert!(
                mid.rotation > 0.05 && mid.rotation < FRAC_PI_2 - 0.05,
                "mid-open rotation should be intermediate in {dir:?}: {}",
                mid.rotation,
            );
            for _ in 0..60 {
                rt.frame(1.0 / 60.0);
            }
            let settled = arrow_icon_in_snapshot(&mut rt, 1.0 / 60.0, suffix);
            assert_eq!(settled.name, "kit-triangle-right");
            assert_mirror_transform(&settled, rtl);
            assert!(
                (settled.rotation - FRAC_PI_2).abs() < 1e-3,
                "open rotation settles to 90deg in {dir:?}: {}",
                settled.rotation,
            );
        }

        // Collapse: smooth return to 0deg, or immediate snap under reduced motion.
        rt.update(|s, _| s.open = false);
        let f1_close = arrow_icon_in_snapshot(&mut rt, 1.0 / 60.0, suffix);
        assert_eq!(f1_close.name, "kit-triangle-right");
        assert_mirror_transform(&f1_close, rtl);
        if reduced {
            assert!(
                f1_close.rotation.abs() < 1e-4,
                "reduced motion closes at once in {dir:?}: {}",
                f1_close.rotation,
            );
        } else {
            let mid_close = arrow_icon_in_snapshot(&mut rt, 2.0 / 60.0, suffix);
            assert_eq!(mid_close.name, "kit-triangle-right");
            assert_mirror_transform(&mid_close, rtl);
            assert!(
                mid_close.rotation > 0.05 && mid_close.rotation < FRAC_PI_2 - 0.05,
                "mid-close rotation should be intermediate in {dir:?}: {}",
                mid_close.rotation,
            );
            for _ in 0..60 {
                rt.frame(1.0 / 60.0);
            }
            let settled = arrow_icon_in_snapshot(&mut rt, 1.0 / 60.0, suffix);
            assert_eq!(settled.name, "kit-triangle-right");
            assert_mirror_transform(&settled, rtl);
            assert!(
                settled.rotation.abs() < 1e-3,
                "closed rotation settles to 0deg in {dir:?}: {}",
                settled.rotation,
            );
        }
    }
}

#[test]
fn collapsible_disclosure_rotation_uses_kit_motion_disclosure() {
    struct App {
        open: bool,
        spring: Spring,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut k = Kit::neutral(true);
        k.motion.disclosure = s.spring;
        col().size(280.0, 120.0).child(
            Collapsible::new("Motion", s.open)
                .arrow_always()
                .child(text("Body"))
                .build(&k)
                .key("item"),
        )
    }

    let suffix = "/item/trigger/#0/arrow/#0";

    // `Spring::NONE` in `k.motion.disclosure` snaps on the first frame even without reduced motion.
    let mut instant_rt =
        Runtime::new(App { open: false, spring: Spring::NONE }, view, (280.0, 120.0), Env::new(true, 1.0));
    instant_rt.frame(0.0);
    instant_rt.update(|s, _| s.open = true);
    let instant_snap = arrow_icon_in_snapshot(&mut instant_rt, 1.0 / 60.0, suffix);
    assert!(
        (instant_snap.rotation - FRAC_PI_2).abs() < 1e-4,
        "Spring::NONE disclosure token must snap immediately: {}",
        instant_snap.rotation,
    );

    // A faster `k.motion.disclosure` spring advances farther than a slower one over the same frames.
    let sample_mid = |spring: Spring| -> f32 {
        let mut rt = Runtime::new(App { open: false, spring }, view, (280.0, 120.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.update(|s, _| s.open = true);
        rt.frame(1.0 / 60.0);
        arrow_icon_in_snapshot(&mut rt, 2.0 / 60.0, suffix).rotation
    };
    let fast = sample_mid(Spring::new(0.15, 0.0));
    let slow = sample_mid(Spring::new(0.8, 0.0));
    assert!(
        fast > slow + 0.1 && slow > 0.01 && fast < FRAC_PI_2 - 0.05,
        "k.motion.disclosure must control rotation pacing: fast={fast}, slow={slow}",
    );
}

#[test]
fn collapsible_a11y_label_overrides_title_and_blank_falls_back() {
    #[derive(Default)]
    struct App {
        open: bool,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        col()
            .gap(8.0)
            .child(Collapsible::new("Details", s.open).child(text("Default body")).build(&k).key("default"))
            .child(
                Collapsible::new("Transform", s.open)
                    .a11y_label("Expand transform controls")
                    .child(text("Custom body"))
                    .build(&k)
                    .key("custom"),
            )
            .child(
                Collapsible::new("", s.open)
                    .a11y_label("Read lib.rs, 42 lines")
                    .title_with(|font, ink| {
                        row()
                            .key("rich-title")
                            .gap(4.0)
                            .child(text("lib.rs").font(font).color(ink))
                            .child(text("42 lines").font(font).color(ink))
                    })
                    .child(text("Rich body"))
                    .build(&k)
                    .key("rich"),
            )
            .child(
                Collapsible::new("Fallback", s.open)
                    .a11y_label("   ")
                    .child(text("Blank body"))
                    .build(&k)
                    .key("blank"),
            )
    }

    let mut rt = Runtime::new(App::default(), view, (360.0, 320.0), Env::new(true, 1.0));
    settle(&mut rt);

    // Closed: default keeps title, a11y_label overrides both plain and title_with, blank falls back.
    let closed_tree = rt.accessibility_json();
    assert_eq!(req_a11y(req_a11y(&closed_tree, "default"), "trigger")["name"], "Details");
    assert_eq!(req_a11y(req_a11y(&closed_tree, "custom"), "trigger")["name"], "Expand transform controls");
    assert_eq!(req_a11y(req_a11y(&closed_tree, "rich"), "trigger")["name"], "Read lib.rs, 42 lines");
    assert_eq!(req_a11y(req_a11y(&closed_tree, "blank"), "trigger")["name"], "Fallback");

    // Visual plain title stays independent of a11y_label.
    let snap = rt.frame_snapshot(0.0);
    let els = rt.elements();
    let custom_title_idx = els
        .iter()
        .position(|e| e.path.ends_with("/custom/trigger/#0/title"))
        .expect("custom visible title element");
    let custom_title_drawn: String = snap
        .snapshot
        .commands
        .iter()
        .filter_map(|cmd| match cmd {
            PaintCommand::Text(run) if run.element_index == Some(custom_title_idx) => {
                Some(&run.display[run.bytes.clone()])
            }
            _ => None,
        })
        .collect();
    assert_eq!(custom_title_drawn, "Transform");

    // Open: opened content regions inherit the same accessible name as their triggers.
    rt.update(|s, _| s.open = true);
    settle(&mut rt);
    let open_tree = rt.accessibility_json();
    for (key, expected) in [
        ("default", "Details"),
        ("custom", "Expand transform controls"),
        ("rich", "Read lib.rs, 42 lines"),
        ("blank", "Fallback"),
    ] {
        let root = req_a11y(&open_tree, key);
        assert_eq!(req_a11y(root, "trigger")["name"], expected, "{key} trigger label");
        assert_eq!(req_a11y(root, "content")["role"], "region", "{key} content role");
        assert_eq!(req_a11y(root, "content")["name"], expected, "{key} content region label");
    }
    assert!(
        !open_tree.to_string().contains("\"42 lines\""),
        "title_with children must remain a11y_hidden: {open_tree}",
    );
}
