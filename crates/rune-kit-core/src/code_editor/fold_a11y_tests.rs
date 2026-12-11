use rune::accesskit::Action;
use rune::{Color, Cx, El, Env, Key, KeyEvent, Runtime, SystemAccent, TextEdit, col, row};
use serde_json::Value;

use super::{CodeEditor, CodeView, FoldLabel, FoldRange, LineNumberGutter, toggle_fold};
use crate::{Kit, State};

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);
}

fn find_el<S: 'static>(rt: &Runtime<S>, key: &str) -> Option<rune::runtime::ElementInfo> {
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key))
}

fn find_text<S: 'static>(rt: &Runtime<S>, key: &str) -> String {
    find_el(rt, key)
        .and_then(|e| e.text)
        .unwrap_or_else(|| panic!("missing text on element {key:?}"))
}

fn focused_key<S: 'static>(rt: &Runtime<S>) -> Option<String> {
    rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key)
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

fn click_key<S: 'static>(rt: &mut Runtime<S>, key: &str) {
    let r = find_el(rt, key).unwrap_or_else(|| panic!("missing element {key:?}")).rect;
    let cx = r[0] + r[2] * 0.5;
    let cy = r[1] + r[3] * 0.5;
    rt.pointer_move(cx, cy);
    rt.frame(1.0 / 60.0);
    rt.pointer_down(cx, cy);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(cx, cy);
    settle(rt);
}

fn premul_for_runtime(srgb: bool, c: Color) -> [f32; 4] {
    if srgb { c.premul_srgb(1.0) } else { c.premul(1.0) }
}

fn rgba_close(a: [f32; 4], b: [f32; 4]) -> bool {
    a.iter().zip(b.iter()).all(|(x, y)| (x - y).abs() < 0.02)
}

fn rect_close(a: [f32; 4], b: [f32; 4]) -> bool {
    a.iter().zip(b.iter()).all(|(x, y)| (x - y).abs() < 0.5)
}

fn assert_inset_kit_focus_ring<S: 'static>(
    rt: &Runtime<S>,
    target_key: &str,
    default_accent: Color,
    kit_color: Color,
) {
    let default_ring = premul_for_runtime(rt.srgb_blend(), default_accent.alpha(0.5));
    let kit_ring = premul_for_runtime(rt.srgb_blend(), kit_color);
    assert!(
        !rt.instances.iter().any(|i| rgba_close(i.border, default_ring)),
        "fold button drew Rune's outward default focus ring instead of Kit::focus_ring"
    );
    let rect = find_el(rt, target_key).unwrap_or_else(|| panic!("missing {target_key:?}")).rect;
    let has_ring = rt.instances.iter().any(|i| {
        rgba_close(i.border, kit_ring) && (i.params[0] - 2.0).abs() < 0.1 && rect_close(i.rect, rect)
    });
    assert!(
        has_ring,
        "expected inset Kit::focus_ring (width=2, offset=-2) matching {target_key:?} rect {rect:?}"
    );
}

#[test]
fn code_editor_fold_buttons_support_localized_labels_keyboard_activation_a11y_and_focus_ring() {
    struct S {
        code: TextEdit,
        folds: Vec<FoldRange>,
        disabled: bool,
        interactive: bool,
        toggles: Vec<usize>,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        let mut ed = CodeEditor::new(&s.code)
            .width(Some(300.0))
            .height(140.0)
            .first_line(10)
            .folds(&s.folds)
            .fold_labels(|label| match label {
                FoldLabel::Expand(line) => Some(format!("Déplier la ligne {line}")),
                FoldLabel::Collapse(line) => Some(format!("Replier la ligne {line}")),
            })
            .on_edit(|st: &mut S| &mut st.code);
        if s.interactive {
            ed = ed.on_fold_toggle(|st: &mut S, line, _| {
                st.toggles.push(line);
                toggle_fold(&mut st.folds, line);
            });
        }
        if s.disabled {
            ed = ed.state(State::Disabled);
        }
        ed.build(&k).key("ed")
    }

    let src = [
        "fn outer() {",   // 0 -> line 10
        "    if a {",     // 1 -> line 11
        "        body();",// 2 -> line 12
        "    }",          // 3 -> line 13
        "}",              // 4 -> line 14
        "fn tail() {}",   // 5 -> line 15
    ]
    .join("\n");

    let pink = Color { r: 1.0, g: 0.0, b: 0.5, a: 1.0 };
    let kit_focus = Kit::neutral(true).c.border_focus;

    let mut rt = Runtime::new(
        S {
            code: TextEdit::new(&src),
            folds: vec![FoldRange::expanded(0, 4), FoldRange::collapsed(1, 3)],
            disabled: false,
            interactive: true,
            toggles: Vec::new(),
        },
        view,
        (340.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.set_tab_visits_controls(true);
    rt.set_system_accent(SystemAccent::new(pink, pink));
    settle(&mut rt);

    // Custom localized labels, Role::Button, expanded/collapsed states, and actions appear in accessibility_json().
    let tree = rt.accessibility_json();
    let f0 = req_a11y(&tree, "fold-0");
    let f1 = req_a11y(&tree, "fold-1");
    assert_eq!(f0["role"], "button");
    assert_eq!(f0["name"], "Replier la ligne 10");
    assert!(states(f0).contains(&"expanded"));
    assert!(actions(f0).contains(&"focus"));
    assert!(actions(f0).contains(&"click"));
    assert!(actions(f0).contains(&"collapse"));

    assert_eq!(f1["role"], "button");
    assert_eq!(f1["name"], "Déplier la ligne 11");
    assert!(states(f1).contains(&"collapsed"));
    assert!(actions(f1).contains(&"focus"));
    assert!(actions(f1).contains(&"click"));
    assert!(actions(f1).contains(&"expand"));

    // Tab reaches fold-0 and paints the kit inset focus ring.
    rt.key(KeyEvent::from(Key::Tab));
    settle(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("fold-0"));
    assert_inset_kit_focus_ring(&rt, "fold-0", pink, kit_focus);

    // Enter collapses fold-0 identically to pointer click, updating state, label, and gutter lines.
    rt.key(KeyEvent::from(Key::Enter));
    settle(&mut rt);
    assert!(rt.state.folds[0].collapsed);
    assert_eq!(rt.state.toggles, vec![0]);
    assert_eq!(find_text(&rt, "gutter-numbers"), "10\n15");
    let tree = rt.accessibility_json();
    let f0 = req_a11y(&tree, "fold-0");
    assert_eq!(f0["name"], "Déplier la ligne 10");
    assert!(states(f0).contains(&"collapsed"));
    assert!(actions(f0).contains(&"expand"));

    // Space re-expands fold-0 identically to pointer click.
    rt.key(KeyEvent::from(Key::Text(" ".into())));
    settle(&mut rt);
    assert!(!rt.state.folds[0].collapsed);
    assert_eq!(rt.state.toggles, vec![0, 0]);
    assert_eq!(find_text(&rt, "gutter-numbers"), "10\n11\n14\n15");
    let tree = rt.accessibility_json();
    let f0 = req_a11y(&tree, "fold-0");
    assert_eq!(f0["name"], "Replier la ligne 10");
    assert!(states(f0).contains(&"expanded"));
    assert!(actions(f0).contains(&"collapse"));

    // Pointer click still toggles cleanly.
    click_key(&mut rt, "fold-0");
    assert!(rt.state.folds[0].collapsed);
    assert_eq!(rt.state.toggles, vec![0, 0, 0]);

    // AccessKit Click, Expand, and Collapse actions toggle cleanly.
    assert!(rt.accessibility_action("fold-0", Action::Click, None));
    settle(&mut rt);
    assert!(!rt.state.folds[0].collapsed);
    assert!(rt.accessibility_action("fold-0", Action::Collapse, None));
    settle(&mut rt);
    assert!(rt.state.folds[0].collapsed);
    assert!(rt.accessibility_action("fold-0", Action::Expand, None));
    settle(&mut rt);
    assert!(!rt.state.folds[0].collapsed);

    // Disabled CodeEditor marks fold buttons disabled and blocks keyboard/assistive activation.
    rt.update(|s, _| s.disabled = true);
    settle(&mut rt);
    let tree = rt.accessibility_json();
    let f0_dis = req_a11y(&tree, "fold-0");
    assert!(states(f0_dis).contains(&"disabled"));
    assert!(!actions(f0_dis).contains(&"click"));
    assert!(!actions(f0_dis).contains(&"focus"));
    assert!(!rt.accessibility_action("fold-0", Action::Click, None));
    rt.key(KeyEvent::from(Key::Enter));
    settle(&mut rt);
    assert!(!rt.state.folds[0].collapsed);

    // Non-interactive folds (no on_fold_toggle) stay non-focusable without click/focus actions.
    rt.update(|s, _| {
        s.disabled = false;
        s.interactive = false;
    });
    settle(&mut rt);
    let tree = rt.accessibility_json();
    let f0_ro = req_a11y(&tree, "fold-0");
    assert!(!actions(f0_ro).contains(&"focus"));
    assert!(!actions(f0_ro).contains(&"click"));
    assert!(!actions(f0_ro).contains(&"collapse"));
}

#[test]
fn code_view_and_line_number_gutter_localize_fold_labels_with_fallback_and_keyboard_toggle() {
    struct S {
        view_folds: Vec<FoldRange>,
        gutter_folds: Vec<FoldRange>,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        col()
            .gap(8.0)
            .child(
                CodeView::new("a\nb\nc\nd")
                    .width(Some(220.0))
                    .first_line(20)
                    .folds(&s.view_folds)
                    .fold_labels(|label| match label {
                        // Override Expand, return blank for Collapse to verify default English fallback.
                        FoldLabel::Expand(line) => Some(format!("Unfold line {line}")),
                        FoldLabel::Collapse(_) => Some("   ".into()),
                    })
                    .on_fold_toggle(|st: &mut S, line, _| {
                        toggle_fold(&mut st.view_folds, line);
                    })
                    .build(&k)
                    .key("cv"),
            )
            .child(
                row().key("lng").role("region").label("Gutter").items_start().child(
                    LineNumberGutter::new("x\ny\nz")
                        .first_line(50)
                        .folds(&s.gutter_folds)
                        .fold_labels(|label| match label {
                            FoldLabel::Expand(line) => Some(format!("Zeile {line} öffnen")),
                            FoldLabel::Collapse(line) => Some(format!("Zeile {line} schließen")),
                        })
                        .on_fold_toggle(|st: &mut S, line, _| {
                            toggle_fold(&mut st.gutter_folds, line);
                        })
                        .build(&k),
                ),
            )
    }

    let mut rt = Runtime::new(
        S {
            view_folds: vec![FoldRange::collapsed(0, 2)],
            gutter_folds: vec![FoldRange::expanded(0, 2)],
        },
        view,
        (280.0, 260.0),
        Env::new(true, 1.0),
    );
    rt.set_tab_visits_controls(true);
    settle(&mut rt);

    // CodeView fold button starts collapsed with custom Expand label; LineNumberGutter starts expanded.
    let tree = rt.accessibility_json();
    let cv_fold = req_a11y(req_a11y(&tree, "cv"), "fold-0");
    let lng_fold = req_a11y(req_a11y(&tree, "lng"), "fold-0");
    assert_eq!(cv_fold["name"], "Unfold line 20");
    assert!(states(cv_fold).contains(&"collapsed"));
    assert_eq!(lng_fold["name"], "Zeile 50 schließen");
    assert!(states(lng_fold).contains(&"expanded"));

    // Tab to CodeView's fold-0 and press Enter -> expands and falls back from blank to English default.
    rt.key(KeyEvent::from(Key::Tab));
    settle(&mut rt);
    rt.key(KeyEvent::from(Key::Enter));
    settle(&mut rt);
    assert!(!rt.state.view_folds[0].collapsed);
    let tree = rt.accessibility_json();
    let cv_fold = req_a11y(req_a11y(&tree, "cv"), "fold-0");
    assert_eq!(cv_fold["name"], "Collapse fold at line 20");
    assert!(states(cv_fold).contains(&"expanded"));

    // Space collapses CodeView's fold-0 again.
    rt.key(KeyEvent::from(Key::Text(" ".into())));
    settle(&mut rt);
    assert!(rt.state.view_folds[0].collapsed);

    // Tab to LineNumberGutter's fold-0 and press Space -> collapses and updates localized label + state.
    rt.key(KeyEvent::from(Key::Tab));
    settle(&mut rt);
    rt.key(KeyEvent::from(Key::Text(" ".into())));
    settle(&mut rt);
    assert!(rt.state.gutter_folds[0].collapsed);
    let tree = rt.accessibility_json();
    let lng_fold = req_a11y(req_a11y(&tree, "lng"), "fold-0");
    assert_eq!(lng_fold["name"], "Zeile 50 öffnen");
    assert!(states(lng_fold).contains(&"collapsed"));

    // Enter re-expands LineNumberGutter's fold-0.
    rt.key(KeyEvent::from(Key::Enter));
    settle(&mut rt);
    assert!(!rt.state.gutter_folds[0].collapsed);
}
