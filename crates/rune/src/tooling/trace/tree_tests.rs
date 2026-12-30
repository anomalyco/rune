//! Tests for `effectiveFill` and `outline` in `tree_json` / `tree_json_core`.

use rune_json::{Value, json};

use crate::tooling::tree_json;
use crate::{Color, Cx, Env, Key, KeyEvent, Runtime};

const BASE: Color = Color { r: 0.0, g: 0.56, b: 0.89, a: 1.0 };
const HOVER: Color = Color { r: 0.2, g: 0.68, b: 0.96, a: 1.0 };
const PRESS: Color = Color { r: 0.0, g: 0.4, b: 0.7, a: 1.0 };
const RING: Color = Color { r: 0.1, g: 0.5, b: 1.0, a: 1.0 };
const DEFAULT_RING: Color = Color { r: 0.3, g: 0.7, b: 0.4, a: 0.8 };
const PARENT_RING: Color = Color { r: 0.9, g: 0.4, b: 0.1, a: 1.0 };
const STATIC_OL: Color = Color { r: 0.6, g: 0.6, b: 0.6, a: 1.0 };

fn find_el<'a>(tree: &'a Value, key: &str) -> &'a Value {
    tree["elements"]
        .as_array()
        .expect("elements array")
        .iter()
        .find(|e| e["key"].as_str() == Some(key))
        .unwrap_or_else(|| panic!("missing element {key:?}"))
}

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    for _ in 0..30 {
        rt.frame(1.0 / 60.0);
    }
    rt.settle_all();
    rt.frame(0.0);
}

#[test]
fn tree_json_emits_effective_fill_for_rest_hover_and_press_before_opacity() {
    let view = |_: &(), _: &mut Cx<()>| {
        crate::col()
            .key("root")
            .size(240.0, 160.0)
            .child(crate::el().key("plain").size(80.0, 24.0))
            .child(
                crate::el()
                    .key("btn")
                    .size(80.0, 24.0)
                    .fill(BASE)
                    .hover_fill(HOVER)
                    .press_fill(PRESS)
                    .on_press(|_: &mut ()| {}),
            )
            .child(crate::el().key("dim").size(80.0, 24.0).fill(BASE).opacity(0.5))
    };
    let mut rt = Runtime::new((), view, (240.0, 160.0), Env::new(false, 1.0));
    rt.frame(0.0);

    let rest = tree_json(&rt, 0.0);
    assert!(find_el(&rest, "plain").get("effectiveFill").is_none());
    assert_eq!(find_el(&rest, "btn")["fill"], json!(BASE.hex()));
    assert_eq!(find_el(&rest, "btn")["effectiveFill"], json!(BASE.hex()));
    assert_eq!(find_el(&rest, "dim")["opacity"], json!(0.5));
    assert_eq!(find_el(&rest, "dim")["effectiveFill"], json!(BASE.hex()));

    let rect = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("btn"))
        .expect("btn element")
        .rect;
    let (cx, cy) = (rect[0] + rect[2] * 0.5, rect[1] + rect[3] * 0.5);

    rt.pointer_move(cx, cy);
    settle(&mut rt);
    let hovered = tree_json(&rt, 0.5);
    assert_eq!(find_el(&hovered, "btn")["fill"], json!(BASE.hex()));
    assert_eq!(find_el(&hovered, "btn")["effectiveFill"], json!(HOVER.hex()));

    rt.pointer_down(cx, cy);
    settle(&mut rt);
    let pressed = tree_json(&rt, 1.0);
    assert_eq!(find_el(&pressed, "btn")["fill"], json!(BASE.hex()));
    assert_eq!(find_el(&pressed, "btn")["effectiveFill"], json!(PRESS.hex()));

    rt.pointer_up(cx, cy);
    rt.pointer_move(220.0, 140.0);
    settle(&mut rt);
    let back = tree_json(&rt, 1.5);
    assert_eq!(find_el(&back, "btn")["effectiveFill"], json!(BASE.hex()));
}

#[test]
fn tree_json_emits_visible_outline_and_focus_ring_on_drawing_element() {
    let view = |_: &(), cx: &mut Cx<()>| {
        cx.focus_ring(2.5, 1.0, DEFAULT_RING);
        crate::col()
            .key("root")
            .size(240.0, 200.0)
            .child(crate::el().key("plain").size(80.0, 20.0))
            .child(crate::el().key("zero-w").size(80.0, 20.0).outline(0.0, 2.0, STATIC_OL))
            .child(crate::el().key("clear-ol").size(80.0, 20.0).outline(2.0, 1.0, Color::TRANSPARENT))
            .child(crate::el().key("static-ol").size(80.0, 20.0).outline(1.5, 2.5, STATIC_OL))
            .child(
                crate::el()
                    .key("custom-btn")
                    .size(80.0, 20.0)
                    .focusable(true)
                    .tab_always(true)
                    .outline(1.0, 0.5, STATIC_OL)
                    .focus_ring(2.0, 3.0, RING),
            )
            .child(crate::el().key("default-btn").size(80.0, 20.0).focusable(true).tab_always(true))
            .child(
                crate::col()
                    .key("ring-parent")
                    .size(80.0, 24.0)
                    .focus_visible_within_ring(2.0, 4.0, PARENT_RING)
                    .child(
                        crate::el()
                            .key("ring-child")
                            .size(60.0, 16.0)
                            .focusable(true)
                            .tab_always(true)
                            .no_focus_ring(),
                    ),
            )
    };
    let mut rt = Runtime::new((), view, (240.0, 200.0), Env::new(false, 1.0));
    rt.frame(0.0);

    // At rest: only non-zero, non-transparent static outlines are emitted.
    let rest = tree_json(&rt, 0.0);
    for key in ["plain", "zero-w", "clear-ol", "default-btn", "ring-parent", "ring-child"] {
        assert!(find_el(&rest, key).get("outline").is_none(), "{key} should omit outline");
    }
    assert_eq!(
        find_el(&rest, "static-ol")["outline"],
        json!({ "color": STATIC_OL.hex(), "width": 1.5, "offset": 2.5 })
    );
    assert_eq!(
        find_el(&rest, "custom-btn")["outline"],
        json!({ "color": STATIC_OL.hex(), "width": 1.0, "offset": 0.5 })
    );

    // Tab to custom-btn: active focus ring overrides its static outline, matching paint.
    rt.key(KeyEvent::from(Key::Tab));
    rt.frame(1.0 / 60.0);
    let t1 = tree_json(&rt, 0.02);
    assert_eq!(find_el(&t1, "custom-btn")["focusVisible"], json!(true));
    assert_eq!(
        find_el(&t1, "custom-btn")["outline"],
        json!({ "color": RING.hex(), "width": 2.0, "offset": 3.0 })
    );

    // Tab to default-btn: reports Cx::focus_ring and restores custom-btn's static outline.
    rt.key(KeyEvent::from(Key::Tab));
    rt.frame(1.0 / 60.0);
    let t2 = tree_json(&rt, 0.04);
    assert_eq!(
        find_el(&t2, "custom-btn")["outline"],
        json!({ "color": STATIC_OL.hex(), "width": 1.0, "offset": 0.5 })
    );
    assert_eq!(
        find_el(&t2, "default-btn")["outline"],
        json!({ "color": DEFAULT_RING.hex(), "width": 2.5, "offset": 1.0 })
    );

    // Tab to ring-child: parent draws the ring via focus_visible_within_ring, child omits it.
    rt.key(KeyEvent::from(Key::Tab));
    rt.frame(1.0 / 60.0);
    let t3 = tree_json(&rt, 0.06);
    assert!(find_el(&t3, "default-btn").get("outline").is_none());
    assert_eq!(find_el(&t3, "ring-child")["focused"], json!(true));
    assert!(find_el(&t3, "ring-child").get("outline").is_none());
    assert_eq!(
        find_el(&t3, "ring-parent")["outline"],
        json!({ "color": PARENT_RING.hex(), "width": 2.0, "offset": 4.0 })
    );
    assert!(rune_json::to_string(&t3).is_ok());
}
