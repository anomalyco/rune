//! Headless tests for `CodeEditor` and `CodeView` paint-only `text_decoration` /
//! `text_decorations` forwarding (styles, folds, IME preedit, and masked secure fields).

use rune::render::KIND_DASHED;
use rune::text::DecoPattern;
use rune::{
    Color, Cx, DecorationStyle, El, Env, FrameSnapshot, Ime, PaintCommand, Runtime, TextDecoration,
    TextEdit, col,
};

use super::{CodeEditor, CodeView, FoldRange};
use crate::Kit;

const RED: Color = Color { r: 0.95, g: 0.16, b: 0.16, a: 1.0 };
const BLUE: Color = Color { r: 0.2, g: 0.45, b: 0.95, a: 1.0 };
const GREEN: Color = Color { r: 0.18, g: 0.82, b: 0.32, a: 1.0 };
const AMBER: Color = Color { r: 0.95, g: 0.72, b: 0.15, a: 1.0 };
const VIOLET: Color = Color { r: 0.72, g: 0.32, b: 0.95, a: 1.0 };

#[derive(Clone, Debug)]
struct DecoFill {
    role: &'static str,
    style: DecorationStyle,
    color: Color,
    rect: [f32; 4],
}

fn approx_color(a: Color, b: Color) -> bool {
    (a.r - b.r).abs() < 0.03
        && (a.g - b.g).abs() < 0.03
        && (a.b - b.b).abs() < 0.03
        && (a.a - b.a).abs() < 0.03
}

fn approx_premul(inst: &[f32; 4], c: Color) -> bool {
    let want = c.premul_srgb(1.0);
    (inst[0] - want[0]).abs() < 0.03
        && (inst[1] - want[1]).abs() < 0.03
        && (inst[2] - want[2]).abs() < 0.03
        && (inst[3] - want[3]).abs() < 0.03
}

fn deco_fills(snap: &FrameSnapshot) -> Vec<DecoFill> {
    snap.commands
        .iter()
        .filter_map(|cmd| match cmd {
            PaintCommand::Fill {
                role,
                color,
                shape,
                decoration_style: Some(style),
                ..
            } if matches!(*role, "underline" | "strikethrough" | "overline") => Some(DecoFill {
                role,
                style: *style,
                color: *color,
                rect: shape.rect,
            }),
            _ => None,
        })
        .collect()
}

fn find_by_style_and_color(
    fills: &[DecoFill],
    style: DecorationStyle,
    color: Color,
) -> Vec<&DecoFill> {
    fills
        .iter()
        .filter(|f| f.style == style && approx_color(f.color, color))
        .collect()
}

#[allow(clippy::reversed_empty_ranges)]
fn five_style_extra_decorations() -> [TextDecoration; 6] {
    [
        TextDecoration::underline(5..11).dotted().color(BLUE),
        TextDecoration::underline(12..18).dashed().color(GREEN),
        TextDecoration::underline(19..25).double().color(AMBER),
        TextDecoration::strikethrough(26..31).solid().color(VIOLET),
        // Empty and reversed ranges are ignored cleanly.
        TextDecoration::underline(4..4).wavy().color(RED),
        TextDecoration::underline(9..2).wavy().color(RED),
    ]
}

#[test]
fn code_editor_and_code_view_emit_all_five_decoration_styles() {
    const SRC: &str = "wavy dotted dashed double solid";

    fn ed_view(edit: &TextEdit, _: &mut Cx<TextEdit>) -> El {
        let k = Kit::neutral(true);
        col().w(420.0).h(120.0).child(
            CodeEditor::new(edit)
                .text_decoration(TextDecoration::underline(0..4).wavy().color(RED))
                .text_decorations(five_style_extra_decorations())
                .on_edit(|e: &mut TextEdit| e)
                .build(&k),
        )
    }

    fn cv_view(_: &(), _: &mut Cx<()>) -> El {
        let k = Kit::neutral(true);
        col().w(420.0).h(120.0).child(
            CodeView::new(SRC)
                .text_decoration(TextDecoration::underline(0..4).wavy().color(RED))
                .text_decorations(five_style_extra_decorations())
                .build(&k),
        )
    }

    let mut rt_ed = Runtime::new(TextEdit::new(SRC), ed_view, (420.0, 120.0), Env::new(true, 1.0));
    let ed_fills = deco_fills(&rt_ed.frame_snapshot(0.0).snapshot);

    let mut rt_cv = Runtime::new((), cv_view, (420.0, 120.0), Env::new(true, 1.0));
    let cv_fills = deco_fills(&rt_cv.frame_snapshot(0.0).snapshot);

    for (label, fills) in [("CodeEditor", &ed_fills), ("CodeView", &cv_fills)] {
        let wavy = find_by_style_and_color(fills, DecorationStyle::Wavy, RED);
        let dotted = find_by_style_and_color(fills, DecorationStyle::Dotted, BLUE);
        let dashed = find_by_style_and_color(fills, DecorationStyle::Dashed, GREEN);
        let double = find_by_style_and_color(fills, DecorationStyle::Double, AMBER);
        let solid = find_by_style_and_color(fills, DecorationStyle::Solid, VIOLET);

        assert_eq!(wavy.len(), 1, "{label}: wavy emits 1 fill, got {wavy:?}");
        assert_eq!(wavy[0].role, "underline");
        assert!(wavy[0].rect[2] > 0.0 && wavy[0].rect[3] > 0.0);

        assert_eq!(dotted.len(), 1, "{label}: dotted emits 1 fill, got {dotted:?}");
        assert_eq!(dotted[0].role, "underline");
        assert!(dotted[0].rect[2] > 0.0);

        assert_eq!(dashed.len(), 1, "{label}: dashed emits 1 fill, got {dashed:?}");
        assert_eq!(dashed[0].role, "underline");
        assert!(dashed[0].rect[2] > 0.0);

        assert_eq!(double.len(), 2, "{label}: double emits 2 parallel fills, got {double:?}");
        assert_eq!(double[0].role, "underline");
        assert!(double[0].rect[2] > 0.0 && double[1].rect[2] > 0.0);

        assert_eq!(solid.len(), 1, "{label}: solid strikethrough emits 1 fill, got {solid:?}");
        assert_eq!(solid[0].role, "strikethrough");
        assert!(solid[0].rect[2] > 0.0);
    }
}

#[test]
fn decorations_follow_collapsed_and_reexpanded_folds_in_editor_and_view() {
    const SRC: &str = "fn alpha() {\n    let hidden = 1;\n    let also = 2;\n}\nfn beta() {}";
    let alpha_start = SRC.find("alpha").unwrap();
    let hidden_start = SRC.find("hidden").unwrap();
    let beta_start = SRC.find("beta").unwrap();
    let decos = [
        TextDecoration::underline(alpha_start..alpha_start + 5).wavy().color(RED),
        TextDecoration::underline(hidden_start..hidden_start + 6).dotted().color(BLUE),
        TextDecoration::underline(beta_start..beta_start + 4).dashed().color(GREEN),
    ];

    struct EdState {
        edit: TextEdit,
        collapsed: bool,
        decos: [TextDecoration; 3],
    }

    struct CvState {
        collapsed: bool,
        decos: [TextDecoration; 3],
    }

    fn ed_view(s: &EdState, _: &mut Cx<EdState>) -> El {
        let k = Kit::neutral(true);
        let fold = if s.collapsed { FoldRange::collapsed(0, 3) } else { FoldRange::expanded(0, 3) };
        col().w(420.0).h(200.0).child(
            CodeEditor::new(&s.edit)
                .fold(fold)
                .text_decorations(s.decos)
                .on_edit(|s: &mut EdState| &mut s.edit)
                .build(&k),
        )
    }

    fn cv_view(s: &CvState, _: &mut Cx<CvState>) -> El {
        let k = Kit::neutral(true);
        let fold = if s.collapsed { FoldRange::collapsed(0, 3) } else { FoldRange::expanded(0, 3) };
        col().w(420.0).h(200.0).child(
            CodeView::new(SRC)
                .fold(fold)
                .text_decorations(s.decos)
                .build(&k),
        )
    }

    let mut rt_ed = Runtime::new(
        EdState { edit: TextEdit::new(SRC), collapsed: false, decos },
        ed_view,
        (420.0, 200.0),
        Env::new(true, 1.0),
    );
    let mut rt_cv = Runtime::new(
        CvState { collapsed: false, decos },
        cv_view,
        (420.0, 200.0),
        Env::new(true, 1.0),
    );

    let ed_exp = deco_fills(&rt_ed.frame_snapshot(0.0).snapshot);
    let cv_exp = deco_fills(&rt_cv.frame_snapshot(0.0).snapshot);

    let ed_beta_y_exp = find_by_style_and_color(&ed_exp, DecorationStyle::Dashed, GREEN)[0].rect[1];
    let cv_beta_y_exp = find_by_style_and_color(&cv_exp, DecorationStyle::Dashed, GREEN)[0].rect[1];
    assert_eq!(find_by_style_and_color(&ed_exp, DecorationStyle::Dotted, BLUE).len(), 1);
    assert_eq!(find_by_style_and_color(&cv_exp, DecorationStyle::Dotted, BLUE).len(), 1);

    // Collapse lines 0..=3: hidden line decoration vanishes; trailing beta decoration shifts up.
    rt_ed.update(|s, _| s.collapsed = true);
    rt_cv.update(|s, _| s.collapsed = true);
    let ed_col = deco_fills(&rt_ed.frame_snapshot(1.0 / 60.0).snapshot);
    let cv_col = deco_fills(&rt_cv.frame_snapshot(1.0 / 60.0).snapshot);

    for (label, fills, beta_y_exp) in [
        ("CodeEditor", &ed_col, ed_beta_y_exp),
        ("CodeView", &cv_col, cv_beta_y_exp),
    ] {
        assert_eq!(
            find_by_style_and_color(fills, DecorationStyle::Wavy, RED).len(),
            1,
            "{label}: fold header decoration stays visible",
        );
        assert!(
            find_by_style_and_color(fills, DecorationStyle::Dotted, BLUE).is_empty(),
            "{label}: decoration inside collapsed fold body must disappear",
        );
        let beta = find_by_style_and_color(fills, DecorationStyle::Dashed, GREEN);
        assert_eq!(beta.len(), 1, "{label}: decoration after collapsed fold stays visible");
        assert!(
            beta[0].rect[1] < beta_y_exp - 20.0,
            "{label}: trailing decoration must shift up when fold collapses ({} vs {beta_y_exp})",
            beta[0].rect[1],
        );
    }

    // Re-expand: all three decorations return to their original rows.
    rt_ed.update(|s, _| s.collapsed = false);
    rt_cv.update(|s, _| s.collapsed = false);
    let ed_re = deco_fills(&rt_ed.frame_snapshot(1.0 / 60.0).snapshot);
    let cv_re = deco_fills(&rt_cv.frame_snapshot(1.0 / 60.0).snapshot);

    for (label, fills, beta_y_exp) in [
        ("CodeEditor", &ed_re, ed_beta_y_exp),
        ("CodeView", &cv_re, cv_beta_y_exp),
    ] {
        assert_eq!(find_by_style_and_color(fills, DecorationStyle::Wavy, RED).len(), 1, "{label}");
        assert_eq!(find_by_style_and_color(fills, DecorationStyle::Dotted, BLUE).len(), 1, "{label}");
        let beta = find_by_style_and_color(fills, DecorationStyle::Dashed, GREEN);
        assert_eq!(beta.len(), 1, "{label}");
        assert!(
            (beta[0].rect[1] - beta_y_exp).abs() < 1.0,
            "{label}: re-expanded trailing decoration returns to original row ({} vs {beta_y_exp})",
            beta[0].rect[1],
        );
    }
}

#[test]
fn code_editor_decorations_shift_across_ime_preedit_and_clear_when_masked_secure() {
    const SRC: &str = "alpha beta gamma";
    let gamma_start = SRC.find("gamma").unwrap();
    let deco = TextDecoration::underline(gamma_start..gamma_start + 5).wavy().color(RED);

    struct ImeSecureState {
        edit: TextEdit,
        deco: TextDecoration,
    }

    fn view(s: &ImeSecureState, _: &mut Cx<ImeSecureState>) -> El {
        let k = Kit::neutral(true);
        col().w(460.0).h(120.0).child(
            CodeEditor::new(&s.edit)
                .text_decoration(s.deco)
                .on_edit(|s: &mut ImeSecureState| &mut s.edit)
                .build(&k),
        )
    }

    let count_wavy_instances = |rt: &Runtime<ImeSecureState>| -> usize {
        rt.instances
            .iter()
            .filter(|q| {
                q.params[1] == KIND_DASHED
                    && q.uv[3] == DecoPattern::WAVY
                    && approx_premul(&q.fill, RED)
            })
            .count()
    };

    let mut rt = Runtime::new(
        ImeSecureState { edit: TextEdit::new(SRC), deco },
        view,
        (460.0, 120.0),
        Env::new(true, 1.0),
    );

    let base_fills = deco_fills(&rt.frame_snapshot(0.0).snapshot);
    let base_wavy = find_by_style_and_color(&base_fills, DecorationStyle::Wavy, RED);
    assert_eq!(base_wavy.len(), 1);
    let base_x = base_wavy[0].rect[0];
    // `frame_snapshot` suppresses GPU instance emission; run one GPU frame before checking instances.
    rt.frame(0.0);
    assert_eq!(count_wavy_instances(&rt), 1);

    // Focus the inner input so `RuntimeCore` focus sync keeps IME preedit active on the bound edit.
    rt.update(|_, tx| tx.focus("input", false));
    rt.frame(0.0);
    assert!(rt.state.edit.focused);

    // Active IME preedit at byte 0 shifts the trailing decoration rightward.
    rt.update(|s, _| {
        s.edit.set_selection(0, 0);
        s.edit.ime(&Ime::Preedit("PREEDIT".into(), Some((7, 7)), Vec::new()));
    });
    let ime_fills = deco_fills(&rt.frame_snapshot(1.0 / 60.0).snapshot);
    assert!(rt.state.edit.is_composing());
    let ime_wavy = find_by_style_and_color(&ime_fills, DecorationStyle::Wavy, RED);
    assert_eq!(ime_wavy.len(), 1);
    assert!(
        ime_wavy[0].rect[0] > base_x + 20.0,
        "IME preedit before range must shift decoration right ({} vs {base_x})",
        ime_wavy[0].rect[0],
    );

    // Clearing IME preedit restores the original x coordinate.
    rt.update(|s, _| {
        s.edit.ime(&Ime::Preedit(String::new(), None, Vec::new()));
    });
    let cleared_fills = deco_fills(&rt.frame_snapshot(1.0 / 60.0).snapshot);
    let cleared_wavy = find_by_style_and_color(&cleared_fills, DecorationStyle::Wavy, RED);
    assert_eq!(cleared_wavy.len(), 1);
    assert!((cleared_wavy[0].rect[0] - base_x).abs() < 1.0);

    // Masked secure field clears mapped decorations; revealing restores them in live paint
    // (`frame_snapshot` stays redacted for secure nodes, so verify via `rt.instances`).
    rt.update(|s, _| s.edit.set_secure(true));
    rt.frame(1.0 / 60.0);
    assert_eq!(count_wavy_instances(&rt), 0, "masked secure CodeEditor must clear mapped decorations");

    rt.update(|s, _| s.edit.set_revealed(true));
    rt.frame(1.0 / 60.0);
    assert_eq!(count_wavy_instances(&rt), 1, "revealed secure CodeEditor restores decorations in live paint");
    assert!(
        deco_fills(&rt.frame_snapshot(1.0 / 60.0).snapshot).is_empty(),
        "revealed secure CodeEditor snapshot must stay redacted",
    );

    rt.update(|s, _| s.edit.set_revealed(false));
    rt.frame(1.0 / 60.0);
    assert_eq!(count_wavy_instances(&rt), 0, "re-masking secure CodeEditor must clear mapped decorations");
}