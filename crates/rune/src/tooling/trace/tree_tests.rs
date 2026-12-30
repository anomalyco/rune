use rune_json::{Value, json};

use crate::tooling::tree_json;
use crate::{Color, Cx, El, Env, Key, KeyEvent, Runtime};

fn find_el<'a>(tree: &'a Value, key: &str) -> &'a Value {
    tree["elements"]
        .as_array()
        .expect("elements array")
        .iter()
        .find(|e| e["key"].as_str() == Some(key))
        .unwrap_or_else(|| panic!("missing element {key:?} in tree"))
}

fn center_of(rt: &Runtime<()>, key: &str) -> (f32, f32) {
    let els = rt.elements();
    let el = els
        .iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element {key:?}"));
    (el.rect[0] + el.rect[2] * 0.5, el.rect[1] + el.rect[3] * 0.5)
}

fn settle(rt: &mut Runtime<()>) {
    for _ in 0..40 {
        rt.frame(1.0 / 60.0);
    }
}

#[test]
fn tree_json_emits_effective_fill_for_hover_press_focus_and_preserves_base_fill() {
    const BASE: Color = Color { r: 0.0, g: 0.56, b: 0.89, a: 1.0 };
    const HOVER_FILL: Color = Color { r: 0.20, g: 0.72, b: 1.0, a: 1.0 };
    const PRESS_FILL: Color = Color { r: 0.0, g: 0.35, b: 0.65, a: 1.0 };
    const HOVER_OVERLAY: Color = Color { r: 1.0, g: 1.0, b: 1.0, a: 0.25 };
    const FOCUS_FILL: Color = Color { r: 0.15, g: 0.6, b: 0.25, a: 1.0 };
    const FOCUS_HL: Color = Color { r: 0.5, g: 0.2, b: 0.8, a: 1.0 };
    const BORDER: Color = Color { r: 0.3, g: 0.3, b: 0.4, a: 1.0 };

    let view = |_: &(), _: &mut Cx<()>| {
        crate::col()
            .key("root")
            .size(300.0, 260.0)
            .gap(8.0)
            .child(crate::el().key("plain").size(80.0, 24.0))
            .child(
                crate::el()
                    .key("btn")
                    .label("Primary")
                    .focusable(true)
                    .size(120.0, 32.0)
                    .fill(BASE)
                    .hover_fill(HOVER_FILL)
                    .press_fill(PRESS_FILL)
                    .border(1.0, BORDER)
                    .on_press(|_: &mut ()| {}),
            )
            .child(
                crate::el()
                    .key("dim-overlay")
                    .size(120.0, 32.0)
                    .fill(BASE)
                    .hover(HOVER_OVERLAY)
                    .opacity(0.5),
            )
            .child(
                crate::el()
                    .key("foc-fill")
                    .label("Focus Fill")
                    .focusable(true)
                    .size(120.0, 32.0)
                    .fill(BASE)
                    .focus_fill(FOCUS_FILL),
            )
            .child(
                crate::el()
                    .key("foc-hl")
                    .label("Focus Highlight")
                    .focusable(true)
                    .size(120.0, 32.0)
                    .focus_highlight(FOCUS_HL),
            )
    };

    let mut rt = Runtime::new((), view, (300.0, 260.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // At rest: transparent elements omit effectiveFill; solid controls match fill.
    let rest = tree_json(&rt, 0.0);
    assert_eq!(find_el(&rest, "plain")["fill"], json!(Color::TRANSPARENT.hex()));
    assert!(find_el(&rest, "plain").get("effectiveFill").is_none());
    assert!(find_el(&rest, "foc-hl").get("effectiveFill").is_none());
    assert_eq!(find_el(&rest, "btn")["fill"], json!(BASE.hex()));
    assert_eq!(find_el(&rest, "btn")["effectiveFill"], json!(BASE.hex()));
    assert_eq!(find_el(&rest, "btn")["borderColor"], json!(BORDER.hex()));

    // Hover btn: fill stays at BASE for compatibility while effectiveFill resolves to HOVER_FILL.
    let (bx, by) = center_of(&rt, "btn");
    rt.pointer_move(bx, by);
    settle(&mut rt);
    let hovered = tree_json(&rt, 0.5);
    let btn_hov = find_el(&hovered, "btn");
    assert_eq!(btn_hov["hover"], json!(1.0));
    assert_eq!(btn_hov["fill"], json!(BASE.hex()));
    assert_eq!(btn_hov["effectiveFill"], json!(HOVER_FILL.hex()));
    assert_eq!(btn_hov["borderColor"], json!(BORDER.hex()));

    // Press btn: fill stays at BASE while effectiveFill resolves to PRESS_FILL.
    rt.pointer_down(bx, by);
    settle(&mut rt);
    let pressed = tree_json(&rt, 1.0);
    let btn_prs = find_el(&pressed, "btn");
    assert_eq!(btn_prs["press"], json!(1.0));
    assert_eq!(btn_prs["fill"], json!(BASE.hex()));
    assert_eq!(btn_prs["effectiveFill"], json!(PRESS_FILL.hex()));
    rt.pointer_up(bx, by);

    // Hover dimmed overlay element: effectiveFill is reported prior to element opacity and matches ElementInfo.
    let (dx, dy) = center_of(&rt, "dim-overlay");
    rt.pointer_move(dx, dy);
    settle(&mut rt);
    let dim_tree = tree_json(&rt, 1.5);
    let dim_el = find_el(&dim_tree, "dim-overlay");
    let expected_dim = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("dim-overlay"))
        .unwrap()
        .effective_fill
        .expect("dim-overlay effective_fill");
    assert_eq!(dim_el["opacity"], json!(0.5));
    assert_eq!(dim_el["fill"], json!(BASE.hex()));
    assert_eq!(dim_el["effectiveFill"], json!(expected_dim.hex()));
    assert_ne!(dim_el["effectiveFill"], dim_el["fill"]);

    // Move pointer away and Tab from `btn` onto `foc-fill`, then `foc-hl`.
    rt.pointer_move(295.0, 255.0);
    rt.key(KeyEvent::from(Key::Tab));
    settle(&mut rt);
    let foc_tree = tree_json(&rt, 2.0);
    let foc_el = find_el(&foc_tree, "foc-fill");
    assert_eq!(foc_el["focused"], json!(true));
    assert_eq!(foc_el["fill"], json!(BASE.hex()));
    assert_eq!(foc_el["effectiveFill"], json!(FOCUS_FILL.hex()));

    rt.key(KeyEvent::from(Key::Tab));
    settle(&mut rt);
    let hl_tree = tree_json(&rt, 2.5);
    let hl_el = find_el(&hl_tree, "foc-hl");
    assert_eq!(hl_el["focused"], json!(true));
    assert_eq!(hl_el["fill"], json!(Color::TRANSPARENT.hex()));
    assert_eq!(hl_el["effectiveFill"], json!(FOCUS_HL.hex()));
}

#[test]
fn tree_json_emits_visible_outline_on_drawing_element_in_logical_units() {
    const RING_BLUE: Color = Color { r: 0.0, g: 0.48, b: 1.0, a: 1.0 };
    const PARENT_RING: Color = Color { r: 0.9, g: 0.4, b: 0.1, a: 1.0 };
    const SIBLING_RING: Color = Color { r: 0.2, g: 0.8, b: 0.4, a: 1.0 };
    const STATIC_OUTLINE: Color = Color { r: 0.7, g: 0.7, b: 0.2, a: 1.0 };

    let view = |_: &(), _: &mut Cx<()>| {
        crate::col()
            .key("root")
            .size(320.0, 320.0)
            .gap(8.0)
            .child(
                crate::el()
                    .key("custom-btn")
                    .label("Custom")
                    .focusable(true)
                    .size(120.0, 28.0)
                    .focus_ring(2.5, 1.5, RING_BLUE),
            )
            .child(crate::el().key("default-btn").label("Default").focusable(true).size(120.0, 28.0))
            .child(
                crate::row()
                    .key("within-parent")
                    .size(140.0, 32.0)
                    .focus_visible_within_ring(2.0, 3.0, PARENT_RING)
                    .child(
                        crate::el()
                            .key("within-child")
                            .label("Within")
                            .focusable(true)
                            .no_focus_ring()
                            .size(100.0, 24.0),
                    ),
            )
            .child(
                crate::row()
                    .size(140.0, 32.0)
                    .child(
                        crate::el()
                            .key("for-target")
                            .label("Target")
                            .focusable(true)
                            .no_focus_ring()
                            .size(80.0, 24.0),
                    )
                    .child(
                        crate::el()
                            .key("for-drawer")
                            .size(40.0, 24.0)
                            .focus_ring_for("for-target", 1.75, 2.25, SIBLING_RING),
                    ),
            )
            .child(
                crate::el()
                    .key("static-ol")
                    .label("Static Outline")
                    .focusable(true)
                    .size(120.0, 28.0)
                    .outline(1.25, 0.5, STATIC_OUTLINE)
                    .focus_ring(3.0, 2.0, RING_BLUE),
            )
            .child(
                crate::el()
                    .key("invisible-ol")
                    .size(40.0, 20.0)
                    .outline(0.0, 2.0, STATIC_OUTLINE),
            )
            .child(
                crate::el()
                    .key("transparent-ol")
                    .size(40.0, 20.0)
                    .outline(2.0, 1.0, Color::TRANSPARENT),
            )
            .child(
                crate::el()
                    .key("contents-ol")
                    .contents()
                    .outline(2.0, 1.0, STATIC_OUTLINE),
            )
    };

    for scale in [1.0f32, 2.0f32] {
        let mut rt = Runtime::new((), view, (320.0, 320.0), Env::new(true, scale));
        rt.frame(0.0);

        // At rest: focus rings are omitted; only visible static outline is emitted.
        let rest = tree_json(&rt, 0.0);
        for k in ["custom-btn", "default-btn", "within-parent", "within-child", "for-target", "for-drawer", "invisible-ol", "transparent-ol"] {
            assert!(find_el(&rest, k).get("outline").is_none(), "scale={scale} rest {k} must omit outline");
        }
        if let Some(contents) = rest["elements"].as_array().unwrap().iter().find(|e| e["key"].as_str() == Some("contents-ol")) {
            assert!(contents.get("outline").is_none(), "display: contents must omit outline");
        }
        assert_eq!(
            find_el(&rest, "static-ol")["outline"],
            json!({ "color": STATIC_OUTLINE.hex(), "width": 1.25, "offset": 0.5 }),
            "scale={scale} static outline must report logical units"
        );

        // Pointer focus on custom-btn (no focus_ring_always): focus ring is not visible -> omitted.
        let (cx, cy) = center_of(&rt, "custom-btn");
        rt.pointer_down(cx, cy);
        rt.pointer_up(cx, cy);
        rt.frame(1.0 / 60.0);
        let ptr_tree = tree_json(&rt, 0.1);
        assert_eq!(find_el(&ptr_tree, "custom-btn")["focusVisible"], json!(false));
        assert!(find_el(&ptr_tree, "custom-btn").get("outline").is_none());

        // Keyboard focus (Tab after clicking outside to clear focus) onto custom-btn -> outline reports logical width/offset/color.
        rt.pointer_down(310.0, 310.0);
        rt.pointer_up(310.0, 310.0);
        rt.frame(1.0 / 60.0);
        rt.key(KeyEvent::from(Key::Tab));
        rt.frame(1.0 / 60.0);
        let t1 = tree_json(&rt, 0.2);
        let btn1 = find_el(&t1, "custom-btn");
        assert_eq!(btn1["focused"], json!(true));
        assert_eq!(btn1["focusVisible"], json!(true));
        assert_eq!(
            btn1["outline"],
            json!({ "color": RING_BLUE.hex(), "width": 2.5, "offset": 1.5 }),
            "scale={scale} custom focus_ring must report logical units"
        );
        // Verify parity with PaintCommand::Outline on the same element.
        let snap1 = rt.frame_snapshot(0.0);
        let snap_els = rt.elements();
        let btn1_idx = snap_els.iter().position(|e| e.key.as_deref() == Some("custom-btn")).unwrap();
        assert!(snap1.snapshot.commands.iter().any(|cmd| matches!(
            cmd,
            &crate::PaintCommand::Outline { element_index: Some(idx), width, offset, color, .. }
                if idx == btn1_idx && (width - 2.5).abs() < 1e-4 && (offset - 1.5).abs() < 1e-4 && color == RING_BLUE
        )));

        // Tab to default-btn -> default focus ring emitted on default-btn.
        rt.key(KeyEvent::from(Key::Tab));
        rt.frame(1.0 / 60.0);
        let t2 = tree_json(&rt, 0.3);
        let def_ring = rt.core().default_focus_ring();
        assert!(find_el(&t2, "custom-btn").get("outline").is_none());
        assert_eq!(
            find_el(&t2, "default-btn")["outline"],
            json!({
                "color": def_ring.color.hex(),
                "width": (f64::from(def_ring.width) * 100.0).round() / 100.0,
                "offset": (f64::from(def_ring.offset) * 100.0).round() / 100.0,
            })
        );

        // Tab to within-child -> parent draws the ring; child omits outline, parent emits it.
        rt.key(KeyEvent::from(Key::Tab));
        rt.frame(1.0 / 60.0);
        let t3 = tree_json(&rt, 0.4);
        assert_eq!(find_el(&t3, "within-child")["focused"], json!(true));
        assert_eq!(find_el(&t3, "within-child")["focusVisible"], json!(true));
        assert!(find_el(&t3, "within-child").get("outline").is_none());
        assert_eq!(
            find_el(&t3, "within-parent")["outline"],
            json!({ "color": PARENT_RING.hex(), "width": 2.0, "offset": 3.0 })
        );

        // Tab to for-target -> sibling for-drawer draws the ring; for-target omits outline.
        rt.key(KeyEvent::from(Key::Tab));
        rt.frame(1.0 / 60.0);
        let t4 = tree_json(&rt, 0.5);
        assert_eq!(find_el(&t4, "for-target")["focused"], json!(true));
        assert!(find_el(&t4, "for-target").get("outline").is_none());
        assert!(find_el(&t4, "within-parent").get("outline").is_none());
        assert_eq!(
            find_el(&t4, "for-drawer")["outline"],
            json!({ "color": SIBLING_RING.hex(), "width": 1.75, "offset": 2.25 })
        );

        // Tab to static-ol -> active focus_ring overrides static El::outline, matching paint.
        rt.key(KeyEvent::from(Key::Tab));
        rt.frame(1.0 / 60.0);
        let t5 = tree_json(&rt, 0.6);
        assert_eq!(find_el(&t5, "static-ol")["focused"], json!(true));
        assert_eq!(
            find_el(&t5, "static-ol")["outline"],
            json!({ "color": RING_BLUE.hex(), "width": 3.0, "offset": 2.0 })
        );
    }
}

#[test]
fn tree_json_emits_cx_default_focus_ring_override() {
    const CX_RING: Color = Color { r: 0.95, g: 0.25, b: 0.55, a: 1.0 };
    let view = |_: &(), cx: &mut Cx<()>| -> El {
        cx.focus_ring(2.25, 1.0, CX_RING);
        crate::col()
            .key("root")
            .size(200.0, 100.0)
            .child(crate::el().key("btn").label("Button").focusable(true).size(100.0, 30.0))
    };
    let mut rt = Runtime::new((), view, (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(find_el(&tree_json(&rt, 0.0), "btn").get("outline").is_none());

    rt.key(KeyEvent::from(Key::Tab));
    rt.frame(1.0 / 60.0);
    let tree = tree_json(&rt, 0.1);
    assert_eq!(
        find_el(&tree, "btn")["outline"],
        json!({ "color": CX_RING.hex(), "width": 2.25, "offset": 1.0 })
    );
}
