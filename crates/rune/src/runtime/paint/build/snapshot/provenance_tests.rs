//! Unit tests for `ElementInfo::disabled`, `ElementInfo::effective_fill`,
//! `ElementInfo::material_fallback` in `frame_snapshot`, `PaintCommand` element provenance, and
//! `PaintTextRun` / decoration `Fill` line-grouping and decoration-style metadata.

use crate::edit::{Ime, Key, KeyEvent};
use crate::text::Icon;
use crate::{
    Color, Cx, DecorationStyle, El, ElementInfo, Env, Link, PaintCommand, Pixels, Runtime, Span,
    SystemMaterial, TextDecoration, TextEdit, TextHighlight, TextStyle, Tx, col, el, icon, rich,
    row, text, text_input,
};

static ICON_SAMPLE: Icon = Icon {
    name: "prov-check",
    view: 24.0,
    body: r#"<path d="M4 12l6 6L20 6"/>"#,
};

fn approx_color(a: Color, b: Color, eps: f32) -> bool {
    (a.r - b.r).abs() <= eps
        && (a.g - b.g).abs() <= eps
        && (a.b - b.b).abs() <= eps
        && (a.a - b.a).abs() <= eps
}

fn find_el<'a>(els: &'a [ElementInfo], key: &str) -> &'a ElementInfo {
    els.iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element {key:?}"))
}

#[test]
fn hot_struct_sizes_stay_within_budget() {
    assert_eq!(std::mem::size_of::<El>(), 160, "El must remain 160 bytes");
    assert!(std::mem::size_of::<crate::runtime::types::Node>() <= 104,
        "Node must remain <= 104 bytes"
    );
    assert!(
        std::mem::size_of::<Tx>() <= 400,
        "Tx grew to {} bytes (limit 400)",
        std::mem::size_of::<Tx>()
    );
}

#[test]
fn element_info_disabled_distinguishes_disabled_controls_from_plain_containers_and_tree_json() {
    struct State {
        disabled: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        col().key("root").size(300.0, 200.0)
            .child(el().key("plain-div").size(60.0, 24.0))
            .child(el().key("btn-enabled").role("button").focusable(true).size(60.0, 24.0))
            .child(el().key("btn-disabled").role("button").focusable(true).disabled(s.disabled).size(60.0, 24.0))
            .child(el().key("btn-aria-dis").role("button").focusable(true).aria_disabled(true).size(60.0, 24.0))
            .child(
                col().key("dis-group").disabled(s.disabled).size(120.0, 40.0)
                    .child(el().key("child-in-dis").role("button").focusable(true).size(60.0, 24.0)),
            )
            .child(
                text("Visit docs and mark")
                    .key("dis-text")
                    .disabled(s.disabled)
                    .link(Link::new(6..10, "docs"))
                    .text_highlight(TextHighlight::new(15..19, Color { r: 1.0, g: 0.9, b: 0.2, a: 0.4 }).key("mk")),
            )
    }

    assert!(!ElementInfo::default().disabled);
    assert!(!ElementInfo::stub("stub").disabled);
    assert_eq!(ElementInfo::default().effective_fill, None);
    assert_eq!(ElementInfo::stub("stub").effective_fill, None);

    let mut rt = Runtime::new(State { disabled: true }, view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let els = rt.elements();

    let plain = find_el(&els, "plain-div");
    assert!(!plain.focusable && !plain.disabled, "plain container is neither focusable nor disabled");

    let enabled = find_el(&els, "btn-enabled");
    assert!(enabled.focusable && !enabled.disabled);

    let btn_dis = find_el(&els, "btn-disabled");
    assert!(!btn_dis.focusable && btn_dis.disabled, ".disabled(true) sets disabled=true and clears focusable");

    let aria_dis = find_el(&els, "btn-aria-dis");
    assert!(aria_dis.focusable && aria_dis.disabled, ".aria_disabled(true) keeps focusable=true and sets disabled=true");

    let child_dis = find_el(&els, "child-in-dis");
    assert!(!child_dis.focusable && child_dis.disabled, "ancestor .disabled(true) propagates to descendants");

    assert!(find_el(&els, "docs").disabled, "inline link inside disabled text reports disabled=true");
    assert!(!find_el(&els, "mk").disabled, "non-interactive highlight mark reports disabled=false");

    let tree = crate::tooling::tree_json(&rt, 0.0);
    let tree_els = tree["elements"].as_array().expect("tree elements array");
    let json_by_key = |k: &str| {
        tree_els
            .iter()
            .find(|e| e["key"].as_str() == Some(k))
            .unwrap_or_else(|| panic!("missing {k} in --tree"))
    };
    assert!(json_by_key("plain-div").get("disabled").is_none());
    assert!(json_by_key("btn-enabled").get("disabled").is_none());
    assert_eq!(json_by_key("btn-disabled")["disabled"], rune_json::json!(true));
    assert_eq!(json_by_key("btn-aria-dis")["disabled"], rune_json::json!(true));
    assert_eq!(json_by_key("child-in-dis")["disabled"], rune_json::json!(true));

    // Clearing disabled resets both ElementInfo::disabled and --tree JSON.
    rt.update(|s, _| s.disabled = false);
    rt.frame(1.0 / 60.0);
    let els2 = rt.elements();
    assert!(!find_el(&els2, "btn-disabled").disabled);
    assert!(find_el(&els2, "btn-disabled").focusable);
    assert!(!find_el(&els2, "child-in-dis").disabled);
    let tree2 = crate::tooling::tree_json(&rt, 1.0 / 60.0);
    let btn2 = tree2["elements"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["key"].as_str() == Some("btn-disabled"))
        .unwrap();
    assert!(btn2.get("disabled").is_none());
}

#[test]
fn paint_command_element_index_correlates_unkeyed_overlapping_surfaces_and_primitives() {
    const BASE: Color = Color { r: 0.1, g: 0.2, b: 0.3, a: 1.0 };
    const CHILD: Color = Color { r: 0.2, g: 0.5, b: 0.4, a: 1.0 };
    const SCRIM: Color = Color { r: 0.0, g: 0.0, b: 0.0, a: 0.5 };
    const BORDER: Color = Color { r: 0.8, g: 0.7, b: 0.2, a: 1.0 };
    const OUTLINE: Color = Color { r: 0.3, g: 0.6, b: 1.0, a: 1.0 };
    let px = Pixels::from_rgba(2, 2, vec![255; 16]);

    fn view(px: &Pixels, _: &mut Cx<Pixels>) -> El {
        // Three unkeyed elements sharing the exact same [0, 0, 120, 60] bounding rect, plus
        // unkeyed border/outline/icon/image leaves.
        el().size(200.0, 120.0)
            .child(
                el().absolute(0.0, 0.0).size(120.0, 60.0).fill(BASE).role("region").label("container")
                    .child(
                        el().absolute(0.0, 0.0)
                            .size(120.0, 60.0)
                            .fill(CHILD)
                            .border(1.0, BORDER)
                            .outline(2.0, 1.0, OUTLINE)
                            .role("button")
                            .label("inner"),
                    )
                    .child(el().absolute(0.0, 0.0).size(120.0, 60.0).fill(SCRIM).role("presentation").label("scrim")),
            )
            .child(icon(&ICON_SAMPLE, 20.0).color(Color::WHITE).absolute(130.0, 10.0).label("ic"))
            .child(el().absolute(160.0, 10.0).size(24.0, 24.0).pixels(px).label("img"))
    }

    let mut rt = Runtime::new(px, view, (200.0, 120.0), Env::new(true, 1.0));
    let out = rt.frame_snapshot(0.0);
    let els = rt.elements();

    let surface_fills: Vec<(Option<usize>, [f32; 4], Color)> = out
        .snapshot
        .commands
        .iter()
        .filter_map(|c| match c {
            PaintCommand::Fill { element_index, key: None, role: "surface", shape, color, text_line_index, decoration_style, .. } => {
                assert_eq!(*text_line_index, None);
                assert_eq!(*decoration_style, None);
                Some((*element_index, shape.rect, *color))
            }
            _ => None,
        })
        .collect();
    assert_eq!(surface_fills.len(), 3, "expected 3 unkeyed overlapping surface fills");
    assert_eq!(surface_fills[0].1, [0.0, 0.0, 120.0, 60.0]);
    assert_eq!(surface_fills[1].1, [0.0, 0.0, 120.0, 60.0]);
    assert_eq!(surface_fills[2].1, [0.0, 0.0, 120.0, 60.0]);

    let labels: Vec<Option<&str>> = surface_fills
        .iter()
        .map(|(idx, _, _)| els[idx.expect("surface must carry element_index")].label.as_deref())
        .collect();
    assert_eq!(labels, vec![Some("container"), Some("inner"), Some("scrim")]);

    let inner_idx = surface_fills[1].0.unwrap();
    let border_idx = out.snapshot.commands.iter().find_map(|c| match c {
        PaintCommand::Border { element_index, .. } => *element_index,
        _ => None,
    });
    let outline_idx = out.snapshot.commands.iter().find_map(|c| match c {
        PaintCommand::Outline { element_index, .. } => *element_index,
        _ => None,
    });
    assert_eq!(border_idx, Some(inner_idx));
    assert_eq!(outline_idx, Some(inner_idx));

    let icon_idx = out.snapshot.commands.iter().find_map(|c| match c {
        PaintCommand::Icon { element_index, .. } => *element_index,
        _ => None,
    });
    assert_eq!(els[icon_idx.expect("icon element_index")].label.as_deref(), Some("ic"));

    let img_idx = out.snapshot.commands.iter().find_map(|c| match c {
        PaintCommand::Image { element_index, .. } => *element_index,
        _ => None,
    });
    assert_eq!(els[img_idx.expect("image element_index")].label.as_deref(), Some("img"));
}

#[test]
fn frame_snapshot_populates_material_fallback_and_effective_fill_for_dynamic_states() {
    const BASE: Color = Color { r: 0.15, g: 0.15, b: 0.2, a: 1.0 };
    const HOV_FILL: Color = Color { r: 0.3, g: 0.4, b: 0.8, a: 1.0 };
    const PRESS_OV: Color = Color { r: 1.0, g: 0.2, b: 0.2, a: 0.5 };
    const FOC_FILL: Color = Color { r: 0.2, g: 0.7, b: 0.3, a: 1.0 };
    const FOC_HL: Color = Color { r: 0.9, g: 0.6, b: 0.1, a: 1.0 };

    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().size(240.0, 200.0)
            .child(el().key("plain").size(80.0, 20.0))
            .child(el().key("glass").size(80.0, 24.0).system_material(SystemMaterial::Glass))
            .child(
                el().key("hov-btn")
                    .role("button")
                    .focusable(false)
                    .size(80.0, 24.0)
                    .fill(BASE)
                    .hover_fill(HOV_FILL)
                    .press(PRESS_OV)
                    .on_press(|_: &mut ()| {}),
            )
            .child(el().key("foc-btn").role("button").focusable(true).tab_always(true).size(80.0, 24.0).focus_fill(FOC_FILL))
            .child(el().key("hl-row").role("option").focusable(true).tab_always(true).size(80.0, 24.0).focus_highlight(FOC_HL))
    }

    let mut rt = Runtime::new((), view, (240.0, 200.0), Env::new(true, 1.0));
    let out0 = rt.frame_snapshot(0.0);
    let els0 = rt.elements();

    assert_eq!(find_el(&els0, "plain").effective_fill, None);

    // System material in frame_snapshot reports material_fallback=true and resolves fallback_fill.
    let glass = find_el(&els0, "glass");
    let expected_fallback = crate::system_material::fallback_fill(Color::TRANSPARENT, true);
    assert!(glass.material_fallback, "frame_snapshot must populate material_fallback when falling back");
    assert_eq!(glass.fill, Color::TRANSPARENT);
    assert!(
        glass.effective_fill.is_some_and(|c| approx_color(c, expected_fallback, 1e-4)),
        "effective_fill {:?} should match fallback_fill {:?}",
        glass.effective_fill,
        expected_fallback
    );
    let glass_cmd_color = out0
        .snapshot
        .commands
        .iter()
        .find_map(|c| match c {
            PaintCommand::Fill { key: Some(k), role: "surface", color, .. } if k.as_ref() == "glass" => Some(*color),
            _ => None,
        })
        .expect("glass surface fill command");
    assert!(approx_color(glass_cmd_color, glass.effective_fill.unwrap(), 1e-4));

    // Hover over hov-btn -> effective_fill tracks hover_fill while base fill stays BASE.
    let hov_rect = find_el(&els0, "hov-btn").rect;
    rt.pointer_move(hov_rect[0] + hov_rect[2] * 0.5, hov_rect[1] + hov_rect[3] * 0.5);
    for _ in 0..30 {
        rt.frame_snapshot(1.0 / 60.0);
    }
    let out_hov = rt.frame_snapshot(1.0 / 60.0);
    let els_hov = rt.elements();
    let hov_el = find_el(&els_hov, "hov-btn");
    assert!(approx_color(hov_el.fill, BASE, 1e-4));
    assert!(
        hov_el.effective_fill.is_some_and(|c| approx_color(c, HOV_FILL, 1e-3)),
        "hovered effective_fill {:?} should match hover_fill {:?}",
        hov_el.effective_fill,
        HOV_FILL
    );
    let hov_cmd_color = out_hov
        .snapshot
        .commands
        .iter()
        .find_map(|c| match c {
            PaintCommand::Fill { key: Some(k), role: "surface", color, .. } if k.as_ref() == "hov-btn" => Some(*color),
            _ => None,
        })
        .expect("hov-btn surface fill");
    assert!(approx_color(hov_cmd_color, hov_el.effective_fill.unwrap(), 1e-4));

    // Press hov-btn -> effective_fill composites press overlay over hover_fill, matching painted Fill.
    rt.pointer_down(hov_rect[0] + hov_rect[2] * 0.5, hov_rect[1] + hov_rect[3] * 0.5);
    for _ in 0..30 {
        rt.frame_snapshot(1.0 / 60.0);
    }
    let out_prs = rt.frame_snapshot(1.0 / 60.0);
    let els_prs = rt.elements();
    let prs_el = find_el(&els_prs, "hov-btn");
    let prs_cmd_color = out_prs
        .snapshot
        .commands
        .iter()
        .find_map(|c| match c {
            PaintCommand::Fill { key: Some(k), role: "surface", color, .. } if k.as_ref() == "hov-btn" => Some(*color),
            _ => None,
        })
        .expect("pressed hov-btn surface fill");
    assert!(
        prs_el.effective_fill.is_some_and(|c| approx_color(c, prs_cmd_color, 1e-4)),
        "pressed effective_fill {:?} must match painted fill {:?}",
        prs_el.effective_fill,
        prs_cmd_color
    );
    assert!(!approx_color(prs_el.effective_fill.unwrap(), HOV_FILL, 1e-2));
    rt.pointer_up(hov_rect[0] + hov_rect[2] * 0.5, hov_rect[1] + hov_rect[3] * 0.5);

    // Tab focus onto foc-btn -> effective_fill reports FOC_FILL.
    rt.key(KeyEvent::from(Key::Tab));
    let out_f1 = rt.frame_snapshot(1.0 / 60.0);
    let els_f1 = rt.elements();
    let foc_el = find_el(&els_f1, "foc-btn");
    assert!(foc_el.focused);
    assert!(foc_el.effective_fill.is_some_and(|c| approx_color(c, FOC_FILL, 1e-4)));
    assert!(out_f1.snapshot.commands.iter().any(|c| matches!(
        c,
        PaintCommand::Fill { key: Some(k), role: "surface", color, .. }
            if k.as_ref() == "foc-btn" && approx_color(*color, FOC_FILL, 1e-4)
    )));

    // Tab focus onto hl-row -> effective_fill reports FOC_HL.
    rt.key(KeyEvent::from(Key::Tab));
    let out_f2 = rt.frame_snapshot(1.0 / 60.0);
    let els_f2 = rt.elements();
    let hl_el = find_el(&els_f2, "hl-row");
    assert!(hl_el.focused);
    assert!(hl_el.effective_fill.is_some_and(|c| approx_color(c, FOC_HL, 1e-4)));
    assert!(out_f2.snapshot.commands.iter().any(|c| matches!(
        c,
        PaintCommand::Fill { key: Some(k), role: "surface", color, .. }
            if k.as_ref() == "hl-row" && approx_color(*color, FOC_HL, 1e-4)
    )));
}

#[test]
fn text_runs_and_decoration_fills_carry_exact_element_index_line_index_and_styles() {
    const UL_C: Color = Color { r: 0.2, g: 0.7, b: 1.0, a: 1.0 };
    const HL_C: Color = Color { r: 1.0, g: 0.9, b: 0.2, a: 0.35 };
    const BG_C: Color = Color { r: 0.2, g: 0.2, b: 0.3, a: 1.0 };

    // 4 lines:
    //   line 0: "alpha beta" (alpha = wavy underline, beta = double underline)
    //   line 1: "gamma delta" (gamma = dotted underline + solid strike, delta = dashed overline)
    //   line 2: "epsilon zeta" (epsilon = span underline + span bg, zeta = highlight)
    // Plus a row of two unkeyed side-by-side text() siblings with underlines.
    const CONTENT: &str = "alpha beta\ngamma delta\nepsilon zeta";

    fn view(_: &(), _: &mut Cx<()>) -> El {
        let eps_start = CONTENT.find("epsilon").unwrap();
        let eps_end = eps_start + "epsilon".len();
        let zeta_start = CONTENT.find("zeta").unwrap();
        let zeta_end = zeta_start + "zeta".len();
        let mut s_eps = Span::new(eps_start, eps_end);
        s_eps.underline = Some(UL_C);
        s_eps.bg = Some(BG_C);

        let alpha_end = "alpha".len();
        let beta_start = CONTENT.find("beta").unwrap();
        let beta_end = beta_start + "beta".len();
        let gamma_start = CONTENT.find("gamma").unwrap();
        let gamma_end = gamma_start + "gamma".len();
        let delta_start = CONTENT.find("delta").unwrap();
        let delta_end = delta_start + "delta".len();

        let mut s_left = Span::new(0, 4);
        s_left.underline = Some(UL_C);
        let mut s_right = Span::new(0, 5);
        s_right.underline = Some(UL_C);

        col().size(320.0, 240.0)
            .child(
                rich(CONTENT, vec![s_eps])
                    .key("multi")
                    .font(TextStyle::new(14.0, 400.0))
                    .color(Color::WHITE)
                    .text_decoration(TextDecoration::underline(0..alpha_end).wavy().color(UL_C))
                    .double_underline(beta_start, beta_end, Some(UL_C))
                    .text_decoration(TextDecoration::underline(gamma_start..gamma_end).dotted().color(UL_C))
                    .strike(gamma_start, gamma_end, Some(Color::WHITE))
                    .text_decoration(TextDecoration::overline(delta_start..delta_end).dashed().color(Color::WHITE))
                    .text_highlight(TextHighlight::new(zeta_start..zeta_end, HL_C)),
            )
            .child(
                row().size(200.0, 30.0)
                    .child(rich("Left", vec![s_left]).font(TextStyle::new(14.0, 400.0)).color(Color::WHITE))
                    .child(rich("Right", vec![s_right]).font(TextStyle::new(14.0, 400.0)).color(Color::WHITE)),
            )
    }

    let mut rt = Runtime::new((), view, (320.0, 240.0), Env::new(true, 1.0));
    let out = rt.frame_snapshot(0.0);
    let els = rt.elements();
    let multi_idx = els.iter().position(|e| e.key.as_deref() == Some("multi")).unwrap();

    // Check PaintTextRun provenance, line_index, and decoration styles on "multi".
    let multi_runs: Vec<_> = out
        .snapshot
        .commands
        .iter()
        .filter_map(|c| match c {
            PaintCommand::Text(r) if r.element_index == Some(multi_idx) => Some(r),
            _ => None,
        })
        .collect();
    assert!(!multi_runs.is_empty());

    let run_with = |needle: &str| {
        multi_runs
            .iter()
            .find(|r| r.display[r.bytes.clone()].contains(needle))
            .unwrap_or_else(|| panic!("missing run containing {needle:?} in {multi_runs:?}"))
    };
    let r_alpha = run_with("alpha");
    assert_eq!(r_alpha.line_index, 0);
    assert_eq!(r_alpha.underline, Some(DecorationStyle::Wavy));
    assert_eq!(r_alpha.strikethrough, None);

    let r_beta = run_with("beta");
    assert_eq!(r_beta.line_index, 0);
    assert_eq!(r_beta.underline, Some(DecorationStyle::Double));

    let r_gamma = run_with("gamma");
    assert_eq!(r_gamma.line_index, 1);
    assert_eq!(r_gamma.underline, Some(DecorationStyle::Dotted));
    assert_eq!(r_gamma.strikethrough, Some(DecorationStyle::Solid));

    let r_delta = run_with("delta");
    assert_eq!(r_delta.line_index, 1);
    assert_eq!(r_delta.overline, Some(DecorationStyle::Dashed));

    let r_eps = run_with("epsilon");
    assert_eq!(r_eps.line_index, 2);
    assert_eq!(r_eps.underline, Some(DecorationStyle::Solid));

    // Check text-bound Fill commands carry exact (element_index, text_line_index, decoration_style).
    let deco_fills: Vec<(&'static str, Option<usize>, Option<DecorationStyle>)> = out
        .snapshot
        .commands
        .iter()
        .filter_map(|c| match c {
            PaintCommand::Fill { element_index, role, text_line_index, decoration_style, .. }
                if *element_index == Some(multi_idx) =>
            {
                Some((*role, *text_line_index, *decoration_style))
            }
            _ => None,
        })
        .collect();
    assert!(deco_fills.contains(&("underline", Some(0), Some(DecorationStyle::Wavy))), "{deco_fills:?}");
    assert!(deco_fills.contains(&("underline", Some(0), Some(DecorationStyle::Double))), "{deco_fills:?}");
    assert!(deco_fills.contains(&("underline", Some(1), Some(DecorationStyle::Dotted))), "{deco_fills:?}");
    assert!(deco_fills.contains(&("strikethrough", Some(1), Some(DecorationStyle::Solid))), "{deco_fills:?}");
    assert!(deco_fills.contains(&("overline", Some(1), Some(DecorationStyle::Dashed))), "{deco_fills:?}");
    assert!(deco_fills.contains(&("underline", Some(2), Some(DecorationStyle::Solid))), "{deco_fills:?}");
    assert!(deco_fills.contains(&("span_background", Some(2), None)), "{deco_fills:?}");
    assert!(deco_fills.contains(&("highlight", Some(2), None)), "{deco_fills:?}");

    // Side-by-side unkeyed text() siblings in a row have distinct element_index values linking
    // each text run and its underline Fill deterministically.
    let left_run = out
        .snapshot
        .commands
        .iter()
        .find_map(|c| match c {
            PaintCommand::Text(r) if r.key.is_none() && r.display.as_ref() == "Left" => Some(r),
            _ => None,
        })
        .expect("Left text run");
    let right_run = out
        .snapshot
        .commands
        .iter()
        .find_map(|c| match c {
            PaintCommand::Text(r) if r.key.is_none() && r.display.as_ref() == "Right" => Some(r),
            _ => None,
        })
        .expect("Right text run");
    let left_idx = left_run.element_index.expect("Left element_index");
    let right_idx = right_run.element_index.expect("Right element_index");
    assert_ne!(left_idx, right_idx, "side-by-side unkeyed text siblings must have distinct element_index");
    assert_eq!(els[left_idx].text.as_deref(), Some("Left"));
    assert_eq!(els[right_idx].text.as_deref(), Some("Right"));
    assert!(out.snapshot.commands.iter().any(|c| matches!(
        c,
        PaintCommand::Fill {
            element_index: Some(idx),
            role: "underline",
            text_line_index: Some(0),
            decoration_style: Some(DecorationStyle::Solid),
            ..
        } if *idx == left_idx
    )));
    assert!(out.snapshot.commands.iter().any(|c| matches!(
        c,
        PaintCommand::Fill {
            element_index: Some(idx),
            role: "underline",
            text_line_index: Some(0),
            decoration_style: Some(DecorationStyle::Solid),
            ..
        } if *idx == right_idx
    )));
}

#[test]
fn text_input_selection_composition_and_caret_carry_provenance_and_line_index() {
    struct State {
        sel: TextEdit,
        comp: TextEdit,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        col().size(240.0, 140.0)
            .child(
                text_input(&s.sel, TextStyle::new(14.0, 400.0))
                    .key("sel-field")
                    .size(200.0, 50.0)
                    .color(Color::WHITE)
                    .on_edit(|st: &mut State| &mut st.sel),
            )
            .child(
                text_input(&s.comp, TextStyle::new(14.0, 400.0))
                    .key("comp-field")
                    .single_line()
                    .size(200.0, 32.0)
                    .color(Color::WHITE)
                    .on_edit(|st: &mut State| &mut st.comp),
            )
    }

    let mut sel = TextEdit::new("line0\nline1");
    sel.focused = true;
    sel.anchor = 0;
    sel.focus = 11;
    let comp = TextEdit::new("");

    let mut rt = Runtime::new(State { sel, comp }, view, (240.0, 140.0), Env::new(true, 1.0));
    rt.window_focus(true);
    let out = rt.frame_snapshot(0.0);
    let els = rt.elements();
    let sel_idx = els.iter().position(|e| e.key.as_deref() == Some("sel-field")).unwrap();

    let sel_lines: Vec<usize> = out
        .snapshot
        .commands
        .iter()
        .filter_map(|c| match c {
            PaintCommand::Fill { element_index, role: "selection", text_line_index, decoration_style, .. }
                if *element_index == Some(sel_idx) =>
            {
                assert_eq!(*decoration_style, None);
                *text_line_index
            }
            _ => None,
        })
        .collect();
    assert_eq!(sel_lines, vec![0, 1], "multiline selection fills must report 0-based line indices");

    // Switch focus to comp-field and start an IME preedit -> caret + composition underline provenance.
    rt.update(|s, _| {
        s.sel.focused = false;
        s.comp.focused = true;
        assert!(!s.comp.ime(&Ime::Preedit("abc".to_owned(), Some((3, 3)), Vec::new())).submit);
    });
    let out2 = rt.frame_snapshot(1.0 / 60.0);
    let els2 = rt.elements();
    let comp_idx = els2.iter().position(|e| e.key.as_deref() == Some("comp-field")).unwrap();

    assert!(out2.snapshot.commands.iter().any(|c| matches!(
        c,
        PaintCommand::Fill {
            element_index: Some(idx),
            role: "composition",
            text_line_index: Some(0),
            decoration_style: Some(DecorationStyle::Solid),
            ..
        } if *idx == comp_idx
    )));
    assert!(out2.snapshot.commands.iter().any(|c| matches!(
        c,
        PaintCommand::Caret { element_index: Some(idx), .. } if *idx == comp_idx
    )));
}

#[test]
fn square_span_bg_separates_role_from_underline_and_sorts_below_ringed_chip() {
    const PLAIN_BG: Color = Color { r: 0.2, g: 0.25, b: 0.35, a: 1.0 };
    const RING_BG: Color = Color { r: 0.25, g: 0.4, b: 0.25, a: 1.0 };
    const RING_C: Color = Color { r: 0.4, g: 0.85, b: 0.4, a: 1.0 };
    const LINK_BG: Color = Color { r: 0.35, g: 0.2, b: 0.3, a: 1.0 };
    const UL_C: Color = Color { r: 0.95, g: 0.35, b: 0.2, a: 1.0 };

    fn view(_: &(), _: &mut Cx<()>) -> El {
        let spans = vec![
            Span::new(0, 5).bg(PLAIN_BG, 0.0),
            Span::new(6, 12).bg(RING_BG, 2.0),
            Span::new(13, 19).bg(LINK_BG, 0.0).underline(UL_C),
        ];
        col().size(280.0, 60.0).child(
            rich("plain ringed linked", spans)
                .key("sq")
                .font(TextStyle::new(14.0, 400.0))
                .color(Color::WHITE)
                .span_radius(0.0)
                .span_ring(6, 12, RING_C, 1.0),
        )
    }

    let mut rt = Runtime::new((), view, (280.0, 60.0), Env::new(true, 1.0));
    let out = rt.frame_snapshot(0.0);
    let fills: Vec<(usize, &'static str, Color, [f32; 4], Option<DecorationStyle>)> = out
        .snapshot
        .commands
        .iter()
        .enumerate()
        .filter_map(|(idx, c)| match c {
            PaintCommand::Fill { key: Some(k), role, shape, color, decoration_style, .. }
                if k.as_ref() == "sq" =>
            {
                Some((idx, *role, *color, shape.radii, *decoration_style))
            }
            _ => None,
        })
        .collect();

    let find_fill = |want: Color| {
        fills
            .iter()
            .copied()
            .find(|&(_, _, c, _, _)| approx_color(c, want, 1e-4))
            .unwrap_or_else(|| panic!("missing fill for {want:?} in {fills:?}"))
    };
    let (plain_i, plain_role, _, plain_radii, plain_style) = find_fill(PLAIN_BG);
    let (ring_i, ring_role, _, _, ring_style) = find_fill(RING_BG);
    let (link_bg_i, link_bg_role, _, link_bg_radii, link_bg_style) = find_fill(LINK_BG);
    let (ul_i, ul_role, _, _, ul_style) = find_fill(UL_C);

    assert_eq!((plain_role, plain_style, plain_radii), ("span_background", None, [0.0; 4]));
    assert_eq!((ring_role, ring_style), ("span_background", None));
    assert_eq!((link_bg_role, link_bg_style, link_bg_radii), ("span_background", None, [0.0; 4]));
    assert_eq!((ul_role, ul_style), ("underline", Some(DecorationStyle::Solid)));
    assert!(
        plain_i < ring_i && link_bg_i < ring_i && ring_i < ul_i,
        "expected sort order square_bg < ringed_chip < underline, got plain={plain_i}, link_bg={link_bg_i}, ring={ring_i}, ul={ul_i}"
    );
}

#[test]
fn hovered_link_with_zero_span_radius_recolors_square_bg_in_place_without_confusing_underline() {
    const REST_BG: Color = Color { r: 0.2, g: 0.25, b: 0.35, a: 1.0 };
    const HOV_BG: Color = Color { r: 0.3, g: 0.45, b: 0.85, a: 1.0 };
    const REST_UL: Color = Color { r: 0.2, g: 0.7, b: 0.9, a: 1.0 };
    const HOV_UL: Color = Color { r: 0.95, g: 0.25, b: 0.3, a: 1.0 };

    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().size(240.0, 60.0).child(
            rich("open docs now", vec![Span::new(5, 9).bg(REST_BG, 2.0).underline(REST_UL)])
                .key("sq-link")
                .font(TextStyle::new(14.0, 400.0))
                .color(Color::WHITE)
                .span_radius(0.0)
                .link(
                    Link::new(5..9, "docs")
                        .hover(crate::text::LinkPaint::new().bg(HOV_BG).underline(HOV_UL)),
                ),
        )
    }

    let mut rt = Runtime::new((), view, (240.0, 60.0), Env::new(true, 1.0));
    let out0 = rt.frame_snapshot(0.0);
    let rest_fills: Vec<(&'static str, Color, [f32; 4], Option<DecorationStyle>)> = out0
        .snapshot
        .commands
        .iter()
        .filter_map(|c| match c {
            PaintCommand::Fill { key: Some(k), role, shape, color, decoration_style, .. }
                if k.as_ref() == "sq-link" =>
            {
                Some((*role, *color, shape.radii, *decoration_style))
            }
            _ => None,
        })
        .collect();
    assert_eq!(rest_fills.len(), 2, "resting square link should emit 1 bg + 1 underline: {rest_fills:?}");
    assert!(rest_fills.iter().any(|&(r, c, rad, st)| r == "span_background" && approx_color(c, REST_BG, 1e-4) && rad == [0.0; 4] && st.is_none()));
    assert!(rest_fills.iter().any(|&(r, c, _, st)| r == "underline" && approx_color(c, REST_UL, 1e-4) && st == Some(DecorationStyle::Solid)));

    let (x, y) = rt.find("docs").expect("docs link target");
    rt.pointer_move(x, y);
    let out1 = rt.frame_snapshot(1.0 / 60.0);
    let hov_fills: Vec<(&'static str, Color, [f32; 4], Option<DecorationStyle>)> = out1
        .snapshot
        .commands
        .iter()
        .filter_map(|c| match c {
            PaintCommand::Fill { key: Some(k), role, shape, color, decoration_style, .. }
                if k.as_ref() == "sq-link" =>
            {
                Some((*role, *color, shape.radii, *decoration_style))
            }
            _ => None,
        })
        .collect();
    assert_eq!(hov_fills.len(), 2, "hovered square link must recolor in place without duplicating bg: {hov_fills:?}");
    assert!(hov_fills.iter().any(|&(r, c, rad, st)| r == "span_background" && approx_color(c, HOV_BG, 1e-4) && rad == [0.0; 4] && st.is_none()));
    assert!(hov_fills.iter().any(|&(r, c, _, st)| r == "underline" && approx_color(c, HOV_UL, 1e-4) && st == Some(DecorationStyle::Solid)));
}

struct CustomDecoMeasurer {
    cell_w: f32,
    line_h: f32,
}

impl crate::text::TextMeasurer for CustomDecoMeasurer {
    fn layout(&self, req: &crate::text::TextMeasureRequest<'_>) -> Option<crate::text::MeasuredText> {
        use crate::text::{CaretSide, CaretStop, LineEnd, MeasuredLine, MeasuredText, PlainWrap, TextWidth, VisualCluster};
        let cw = self.cell_w;
        let max_w = match req.width {
            TextWidth::MaxContent => f32::INFINITY,
            TextWidth::MinContent => 0.0,
            TextWidth::AtMost(w) => w.max(0.0),
        };
        let mut lines = Vec::new();
        let mut top = 0.0f32;
        let mut pstart = 0usize;
        let bytes = req.display.as_bytes();
        loop {
            let nl = bytes[pstart..].iter().position(|&b| b == b'\n').map(|o| pstart + o);
            let pend = nl.unwrap_or(req.display.len());
            let chars: Vec<(usize, usize)> = req.display[pstart..pend]
                .char_indices()
                .map(|(i, c)| (i, i + c.len_utf8()))
                .collect();
            if chars.is_empty() {
                lines.push(MeasuredLine {
                    bytes: pstart..pend,
                    end: if nl.is_some() { LineEnd::HardBreak } else { LineEnd::EndOfText },
                    top,
                    height: self.line_h,
                    baseline: top + self.line_h * 0.8,
                    advance: 0.0,
                    full_advance: 0.0,
                    clusters: Vec::new(),
                    carets: vec![CaretStop { byte: pstart, side: CaretSide::Downstream, x: 0.0 }],
                });
                top += self.line_h;
            } else {
                let mut i = 0;
                while i < chars.len() {
                    let lstart = chars[i].0;
                    let mut x = 0.0f32;
                    let mut clusters = Vec::new();
                    let mut lend = lstart;
                    let mut wrapped = false;
                    while i < chars.len() {
                        let (cs, ce) = chars[i];
                        if req.wrap != PlainWrap::NoWrap && !clusters.is_empty() && x + cw > max_w + 1e-4 {
                            wrapped = true;
                            break;
                        }
                        clusters.push(VisualCluster { bytes: (pstart + cs)..(pstart + ce), x: x..(x + cw) });
                        x += cw;
                        lend = ce;
                        i += 1;
                    }
                    let mut carets = vec![CaretStop { byte: pstart + lstart, side: CaretSide::Downstream, x: 0.0 }];
                    for (ci, cl) in clusters.iter().enumerate() {
                        carets.push(CaretStop {
                            byte: cl.bytes.end,
                            side: if wrapped && ci + 1 == clusters.len() { CaretSide::Upstream } else { CaretSide::Downstream },
                            x: cl.x.end,
                        });
                    }
                    lines.push(MeasuredLine {
                        bytes: (pstart + lstart)..(pstart + lend),
                        end: if wrapped { LineEnd::SoftWrap } else if nl.is_some() { LineEnd::HardBreak } else { LineEnd::EndOfText },
                        top,
                        height: self.line_h,
                        baseline: top + self.line_h * 0.8,
                        advance: x,
                        full_advance: x,
                        clusters,
                        carets,
                    });
                    top += self.line_h;
                }
            }
            match nl {
                Some(pos) => pstart = pos + 1,
                None => break,
            }
        }
        Some(MeasuredText { lines })
    }
}

#[test]
fn custom_measurer_text_decoration_preserves_color_thickness_offset_and_updates() {
    const RED: Color = Color { r: 0.95, g: 0.15, b: 0.2, a: 1.0 };
    const BLUE: Color = Color { r: 0.15, g: 0.4, b: 0.95, a: 1.0 };

    fn view(ul_color: &Color, _: &mut Cx<Color>) -> El {
        let style = TextStyle::new(14.0, 400.0);
        row().size(240.0, 40.0)
            .child(
                text("abcdef")
                    .key("base")
                    .size(100.0, 20.0)
                    .font(style)
                    .color(Color::WHITE)
                    .text_decoration(TextDecoration::underline(0..3).color(RED)),
            )
            .child(
                text("abcdef")
                    .key("styled")
                    .size(100.0, 20.0)
                    .font(style)
                    .color(Color::WHITE)
                    .text_decoration(TextDecoration::underline(0..3).color(*ul_color).thickness(2.0).offset(3.0)),
            )
    }

    let ts = crate::text::TextSystem::default()
        .with_measurer(std::rc::Rc::new(CustomDecoMeasurer { cell_w: 10.0, line_h: 20.0 }));
    let mut rt = Runtime::with_text(RED, view, (240.0, 40.0), Env::new(true, 1.0), ts);
    let out0 = rt.frame_snapshot(0.0);
    assert_eq!(rt.core().text.shaped, 0, "custom measurer must avoid Parley shaping");

    let ul_for = |snap: &crate::FrameSnapshot, key: &str| {
        snap.commands
            .iter()
            .find_map(|c| match c {
                PaintCommand::Fill { key: Some(k), role: "underline", shape, color, text_line_index, decoration_style, .. }
                    if k.as_ref() == key =>
                {
                    Some((shape.rect, *color, *text_line_index, *decoration_style))
                }
                _ => None,
            })
            .unwrap_or_else(|| panic!("missing underline fill for {key:?}"))
    };

    let (base_rect, _, _, _) = ul_for(&out0.snapshot, "base");
    let (styled_rect, styled_col, styled_line, styled_style) = ul_for(&out0.snapshot, "styled");
    assert!(approx_color(styled_col, RED, 1e-4));
    assert_eq!(styled_line, Some(0));
    assert_eq!(styled_style, Some(DecorationStyle::Solid));
    assert!((styled_rect[2] - 30.0).abs() < 1e-3, "width={}", styled_rect[2]);
    assert!((styled_rect[3] - 2.0).abs() < 1e-3, "thickness={}", styled_rect[3]);
    // Baseline is line_h * 0.8 = 16.0; auto offset is 1.0 (y = 17.0), explicit offset(3.0) is
    // measured from the baseline (y = 19.0).
    assert!((base_rect[1] - 17.0).abs() < 1e-3, "base y={}", base_rect[1]);
    assert!((styled_rect[1] - 19.0).abs() < 1e-3, "styled y={} vs base={}", styled_rect[1], base_rect[1]);

    rt.update(|c, _| *c = BLUE);
    let out1 = rt.frame_snapshot(1.0 / 60.0);
    let (styled_rect2, styled_col2, _, _) = ul_for(&out1.snapshot, "styled");
    assert!(approx_color(styled_col2, BLUE, 1e-4), "dynamic color must update RED -> BLUE");
    assert!((styled_rect2[3] - 2.0).abs() < 1e-3);
    assert!((styled_rect2[1] - styled_rect[1]).abs() < 1e-3);
}

#[test]
fn custom_measurer_multiline_decorations_cover_styles_line_indices_overline_and_elision() {
    const UL_C: Color = Color { r: 0.2, g: 0.7, b: 1.0, a: 1.0 };
    const DBL_C: Color = Color { r: 0.9, g: 0.5, b: 0.1, a: 1.0 };
    const ST_C: Color = Color { r: 0.9, g: 0.2, b: 0.3, a: 1.0 };
    const OV_C: Color = Color { r: 0.3, g: 0.9, b: 0.4, a: 1.0 };

    fn view(_: &(), _: &mut Cx<()>) -> El {
        let style = TextStyle::new(14.0, 400.0);
        col().size(200.0, 140.0)
            .child(
                text("abcdefgh")
                    .key("wrapped")
                    .font(style)
                    .color(Color::WHITE)
                    .wrap()
                    .w(40.0)
                    .text_decoration(TextDecoration::underline(0..8).wavy().color(UL_C))
                    .double_underline(0, 8, Some(DBL_C))
                    .text_decoration(TextDecoration::strikethrough(0..8).color(ST_C))
                    .text_decoration(TextDecoration::overline(0..8).color(OV_C)),
            )
            .child(
                text("line1\nline2\nline3")
                    .key("elided")
                    .font(style)
                    .color(Color::WHITE)
                    .size(120.0, 80.0)
                    .max_lines(2)
                    .text_decoration(TextDecoration::underline(0..17).color(UL_C))
                    .overline(12, 17, Some(OV_C)),
            )
    }

    let ts = crate::text::TextSystem::default()
        .with_measurer(std::rc::Rc::new(CustomDecoMeasurer { cell_w: 10.0, line_h: 20.0 }));
    let mut rt = Runtime::with_text((), view, (200.0, 140.0), Env::new(true, 1.0), ts);
    let out = rt.frame_snapshot(0.0);
    assert_eq!(rt.core().text.shaped, 0);

    let fills_for = |key: &str| -> Vec<(&'static str, Option<usize>, Option<DecorationStyle>, [f32; 4])> {
        out.snapshot
            .commands
            .iter()
            .filter_map(|c| match c {
                PaintCommand::Fill { key: Some(k), role, shape, text_line_index, decoration_style, .. }
                    if k.as_ref() == key =>
                {
                    Some((*role, *text_line_index, *decoration_style, shape.rect))
                }
                _ => None,
            })
            .collect()
    };

    let wrapped = fills_for("wrapped");
    for line in [0usize, 1usize] {
        assert!(wrapped.iter().any(|&(r, l, st, _)| r == "underline" && l == Some(line) && st == Some(DecorationStyle::Wavy)));
        assert_eq!(
            wrapped.iter().filter(|&&(r, l, st, _)| r == "underline" && l == Some(line) && st == Some(DecorationStyle::Double)).count(),
            2,
            "double underline must emit 2 strokes on line {line}: {wrapped:?}"
        );
        assert!(wrapped.iter().any(|&(r, l, st, _)| r == "strikethrough" && l == Some(line) && st == Some(DecorationStyle::Solid)));
    }
    let ov0 = wrapped.iter().find(|&&(r, l, st, _)| r == "overline" && l == Some(0) && st == Some(DecorationStyle::Solid)).expect("line-0 overline");
    let ov1 = wrapped.iter().find(|&&(r, l, st, _)| r == "overline" && l == Some(1) && st == Some(DecorationStyle::Solid)).expect("line-1 overline");
    assert!((ov0.3[1] - 0.0).abs() < 1e-3, "line-0 overline y={}", ov0.3[1]);
    assert!((ov1.3[1] - 20.0).abs() < 1e-3, "line-1 overline must sit at line 1 top (20.0), got {}", ov1.3[1]);

    let elided = fills_for("elided");
    let elided_ul_lines: Vec<Option<usize>> = elided.iter().filter(|&&(r, _, _, _)| r == "underline").map(|&(_, l, _, _)| l).collect();
    assert_eq!(elided_ul_lines, vec![Some(0), Some(1)], "max_lines(2) elision must clamp underline to lines 0..2");
    assert!(!elided.iter().any(|&(r, _, _, _)| r == "overline"), "elided line3 overline must be dropped: {elided:?}");
}