//! Unit tests for [`PaintCommand::Fill::text_bytes`] and [`PaintCommand::Fill::composition_target`]
//! across text-bound fills (`"selection"`, `"highlight"`, `"span_background"`, `"underline"`,
//! `"strikethrough"`, `"overline"`, `"spelling"`, `"composition"`, and collapsed highlight carets)
//! and non-text fills (`"surface"`, `"dot_cycle"`, `"block_background"`, `"line_fill"`).

use std::ops::Range;

use crate::edit::{Clause, Ime};
use crate::{
    Block, Color, Cx, DecorationStyle, DotCycle, DotCycleDot, El, Env, FrameSnapshot, LineFill,
    PaintCommand, RichStyle, Runtime, Span, TextDecoration, TextEdit, TextHighlight, TextStyle,
    col, el, rich, text, text_input,
};

const BG_C: Color = Color { r: 0.20, g: 0.25, b: 0.35, a: 1.0 };
const HL_C: Color = Color { r: 1.00, g: 0.90, b: 0.20, a: 0.40 };
const UL_C: Color = Color { r: 0.20, g: 0.70, b: 1.00, a: 1.0 };
const CARET_C: Color = Color { r: 1.00, g: 0.20, b: 0.20, a: 1.0 };

const TEST_DOTS: &[DotCycleDot] = &[DotCycleDot {
    x: 4.0,
    y: 4.0,
    size: 4.0,
    radius: 0.0,
    still: 0.8,
    cycle: None,
}];

fn fills_for(
    snap: &FrameSnapshot,
    key: &str,
) -> Vec<(&'static str, Option<usize>, Option<Range<usize>>, Option<DecorationStyle>, bool)> {
    snap.commands
        .iter()
        .filter_map(|cmd| match cmd {
            PaintCommand::Fill {
                key: Some(k),
                role,
                text_line_index,
                text_bytes,
                decoration_style,
                composition_target,
                ..
            } if k.as_ref() == key => Some((
                *role,
                *text_line_index,
                text_bytes.clone(),
                *decoration_style,
                *composition_target,
            )),
            _ => None,
        })
        .collect()
}

#[test]
fn text_bound_decoration_highlight_and_non_text_fills_report_exact_text_bytes() {
    const CONTENT: &str = "alpha αβγ\ngamma delta\nepsilon zeta";
    let alpha_r = 0.."alpha".len();
    let greek_s = CONTENT.find("αβγ").unwrap();
    let greek_r = greek_s..greek_s + "αβγ".len();
    let gamma_s = CONTENT.find("gamma").unwrap();
    let gamma_r = gamma_s..gamma_s + "gamma".len();
    let delta_s = CONTENT.find("delta").unwrap();
    let delta_r = delta_s..delta_s + "delta".len();
    let eps_s = CONTENT.find("epsilon").unwrap();
    let eps_r = eps_s..eps_s + "epsilon".len();
    let zeta_s = CONTENT.find("zeta").unwrap();
    let zeta_r = zeta_s..zeta_s + "zeta".len();

    struct State {
        code_edit: TextEdit,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let style = TextStyle::new(14.0, 400.0).lh(20.0);
        let greek_s = CONTENT.find("αβγ").unwrap();
        let greek_r = greek_s..greek_s + "αβγ".len();
        let gamma_s = CONTENT.find("gamma").unwrap();
        let gamma_r = gamma_s..gamma_s + "gamma".len();
        let delta_s = CONTENT.find("delta").unwrap();
        let delta_r = delta_s..delta_s + "delta".len();
        let eps_s = CONTENT.find("epsilon").unwrap();
        let eps_r = eps_s..eps_s + "epsilon".len();
        let zeta_s = CONTENT.find("zeta").unwrap();
        let zeta_r = zeta_s..zeta_s + "zeta".len();

        let mut s_eps = Span::new(eps_r.start, eps_r.end);
        s_eps.bg = Some(BG_C);
        s_eps.underline = Some(UL_C);

        col()
            .size(360.0, 320.0)
            .child(el().key("card").size(80.0, 24.0).fill(BG_C))
            .child(
                el().key("dots").size(16.0, 16.0).dot_cycle(DotCycle {
                    view: 16.0,
                    color: Color::WHITE,
                    fps: 30.0,
                    dots: TEST_DOTS,
                    essential: false,
                }),
            )
            .child(
                rich(CONTENT, vec![s_eps])
                    .key("rich_decos")
                    .font(style)
                    .color(Color::WHITE)
                    .text_decoration(TextDecoration::underline(0.."alpha".len()).wavy().color(UL_C))
                    .text_decoration(TextDecoration::underline(greek_r.clone()).dotted().color(UL_C))
                    .strike(gamma_r.start, gamma_r.end, Some(Color::WHITE))
                    .text_decoration(TextDecoration::overline(delta_r.clone()).dashed().color(Color::WHITE))
                    .text_highlight(TextHighlight::new(zeta_r.clone(), HL_C))
                    .line_fill(LineFill::new(0, 5).bg(BG_C)),
            )
            .child(
                text_input(&s.code_edit, style)
                    .key("code_blk")
                    .size(200.0, 40.0)
                    .color(Color::WHITE)
                    .rich_style(RichStyle::default())
                    .on_edit(|st: &mut State| &mut st.code_edit),
            )
            .child(
                text("line0\nline1")
                    .key("hl_carets")
                    .font(style)
                    .color(Color::WHITE)
                    .text_highlight(TextHighlight::caret(2, CARET_C))
                    .text_highlight(TextHighlight::caret(8, CARET_C)),
            )
    }

    let code_edit = TextEdit::from_parts("let x = 1;", Vec::new(), vec![Block::Code]);
    let mut rt = Runtime::new(State { code_edit }, view, (360.0, 320.0), Env::new(true, 1.0));
    let snap = rt.frame_snapshot(0.0).snapshot;

    // Non-text fills: `text_bytes == None`, `composition_target == false`.
    let card = fills_for(&snap, "card");
    assert_eq!(card, vec![("surface", None, None, None, false)]);

    let dots = fills_for(&snap, "dots");
    assert!(!dots.is_empty());
    assert!(dots.iter().all(|f| f.0 == "dot_cycle" && f.1.is_none() && f.2.is_none() && !f.4));

    let code_blk = fills_for(&snap, "code_blk");
    assert!(code_blk.iter().any(|f| f.0 == "block_background" && f.1.is_none() && f.2.is_none() && !f.4));

    // Text-bound decorations, span background, highlight, and non-text `line_fill`.
    let rich_f = fills_for(&snap, "rich_decos");
    assert!(rich_f.contains(&("line_fill", None, None, None, false)), "{rich_f:?}");
    assert!(rich_f.contains(&("underline", Some(0), Some(alpha_r), Some(DecorationStyle::Wavy), false)), "{rich_f:?}");
    assert!(rich_f.contains(&("underline", Some(0), Some(greek_r), Some(DecorationStyle::Dotted), false)), "{rich_f:?}");
    assert!(rich_f.contains(&("strikethrough", Some(1), Some(gamma_r), Some(DecorationStyle::Solid), false)), "{rich_f:?}");
    assert!(rich_f.contains(&("overline", Some(1), Some(delta_r), Some(DecorationStyle::Dashed), false)), "{rich_f:?}");
    assert!(rich_f.contains(&("span_background", Some(2), Some(eps_r.clone()), None, false)), "{rich_f:?}");
    assert!(rich_f.contains(&("underline", Some(2), Some(eps_r), Some(DecorationStyle::Solid), false)), "{rich_f:?}");
    assert!(rich_f.contains(&("highlight", Some(2), Some(zeta_r), None, false)), "{rich_f:?}");

    // Collapsed highlight carets carry `text_line_index: Some(line_idx)` and empty `byte..byte`.
    let carets = fills_for(&snap, "hl_carets");
    assert_eq!(
        carets,
        vec![
            ("highlight", Some(0), Some(2..2), None, false),
            ("highlight", Some(1), Some(8..8), None, false),
        ],
    );
}

#[test]
fn selection_spelling_and_ime_composition_fills_report_text_bytes_and_target_flag() {
    let _spell_guard = crate::spell::with_test_misspelled(|s| {
        s.find("wrnog").map(|p| vec![(p, p + "wrnog".len())]).unwrap_or_default()
    });

    struct State {
        sel_edit: TextEdit,
        spell_edit: TextEdit,
        ime_edit: TextEdit,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let style = TextStyle::new(14.0, 400.0).lh(20.0);
        col()
            .size(360.0, 260.0)
            .child(
                text_input(&s.sel_edit, style)
                    .key("sel_field")
                    .size(300.0, 60.0)
                    .color(Color::WHITE)
                    .on_edit(|st: &mut State| &mut st.sel_edit),
            )
            .child(
                text_input(&s.spell_edit, style)
                    .key("spell_field")
                    .size(300.0, 40.0)
                    .color(Color::WHITE)
                    .spellcheck(true)
                    .on_edit(|st: &mut State| &mut st.spell_edit),
            )
            .child(
                text_input(&s.ime_edit, style)
                    .key("ime_field")
                    .single_line()
                    .size(300.0, 40.0)
                    .color(Color::WHITE)
                    .on_edit(|st: &mut State| &mut st.ime_edit),
            )
    }

    // 1. Multi-line selection across line 0 ("hello\n") and line 1 ("world"): bytes 2..9 -> 2..6 & 6..9.
    let mut sel_edit = TextEdit::new("hello\nworld");
    sel_edit.focused = true;
    sel_edit.set_selection(2, 9);

    // 2. Misspelled word "wrnog" at bytes 6..11 (caret at 0 so spelling marker is not suppressed).
    let mut spell_edit = TextEdit::new("hello wrnog end");
    spell_edit.set_selection(0, 0);

    // 3. IME composition field starts unfocused; focused on frame 2 after prefix "hi ".
    let mut ime_edit = TextEdit::new("hi !");
    ime_edit.set_selection(3, 3);

    let mut rt = Runtime::new(
        State { sel_edit, spell_edit, ime_edit },
        view,
        (360.0, 260.0),
        Env::new(true, 1.0),
    );
    rt.window_focus(true);
    let snap = rt.frame_snapshot(0.0).snapshot;

    // Selection fills split cleanly per visual line.
    let sel_fills: Vec<_> = fills_for(&snap, "sel_field")
        .into_iter()
        .filter(|f| f.0 == "selection")
        .collect();
    assert_eq!(sel_fills.len(), 2, "expected 2 per-line selection fills: {sel_fills:?}");
    assert_eq!(sel_fills[0], ("selection", Some(0), Some(2..6), None, false));
    assert_eq!(sel_fills[1], ("selection", Some(1), Some(6..9), None, false));

    // Spelling fill reports exact UTF-8 byte range of "wrnog" (6..11).
    let expected_spell_style = if cfg!(target_os = "macos") {
        DecorationStyle::Dotted
    } else {
        DecorationStyle::Wavy
    };
    let spell_fills: Vec<_> = fills_for(&snap, "spell_field")
        .into_iter()
        .filter(|f| f.0 == "spelling")
        .collect();
    assert_eq!(
        spell_fills,
        vec![("spelling", Some(0), Some(6..11), Some(expected_spell_style), false)],
    );

    // Switch focus to ime_field and start an IME preedit after 3-byte prefix "hi ".
    rt.update(|s, _| {
        s.sel_edit.focused = false;
        s.ime_edit.focused = true;
        assert!(!s
            .ime_edit
            .ime(&Ime::Preedit(
                "nihongo".to_owned(),
                Some((7, 7)),
                vec![
                    Clause::new(0..2),
                    Clause::new(2..5).target(),
                    Clause::new(5..7),
                ],
            ))
            .submit);
    });
    let snap2 = rt.frame_snapshot(1.0 / 60.0).snapshot;

    // IME composition fills preserve `role: "composition"`, offset `text_bytes` by `pa = 3`,
    // and set `composition_target` true ONLY on the active target clause.
    let ime_fills: Vec<_> = fills_for(&snap2, "ime_field")
        .into_iter()
        .filter(|f| f.0 == "composition")
        .collect();
    assert_eq!(
        ime_fills,
        vec![
            ("composition", Some(0), Some(3..5), Some(DecorationStyle::Solid), false),
            ("composition", Some(0), Some(5..8), Some(DecorationStyle::Solid), true),
            ("composition", Some(0), Some(8..10), Some(DecorationStyle::Solid), false),
        ],
    );
}