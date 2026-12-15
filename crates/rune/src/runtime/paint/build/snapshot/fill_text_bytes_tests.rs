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

#[test]
fn bidi_disjoint_fragments_crlf_utf8_boundaries_and_multiline_reveal_byte() {
    // 1. Mixed LTR + RTL disjoint visual boxes on line 0 emit distinct byte ranges for
    //    selection, highlight, and styled underline (never duplicate identical ranges).
    const BIDI: &str = "hello مرحبا world";
    let bidi_a = BIDI.find("lo").unwrap();
    let bidi_mid = BIDI.find("مرح").unwrap();
    let bidi_b = bidi_mid + "مرح".len();
    assert_eq!(&BIDI[bidi_a..bidi_mid], "lo ");
    assert_eq!(&BIDI[bidi_mid..bidi_b], "مرح");

    // 2. RTL with embedded LTR suffix + explicit newline (`cursor_tests.rs:163-169`):
    //    disjoint "2048" and "\n" fragments on line 0 get separate byte ranges.
    const RTL_MIX: &str = "تمام INV-2048\nالشحنة وصلت";
    let rtl_nl = RTL_MIX.find('\n').unwrap();
    let rtl_suf = RTL_MIX.find("2048").unwrap();

    // 3. CRLF paragraph separator (`\r\n`): line 0 retains both `\r` and `\n` (2..7).
    const CRLF: &str = "hello\r\nworld";
    assert_eq!(&CRLF[2..7], "llo\r\n");
    assert_eq!(&CRLF[7..10], "wor");

    // 4. Mid-character UTF-8 highlight endpoints (0..1 and 1..2 inside 2-byte "é") snap to 0..2.
    const UTF8: &str = "éx";

    struct State {
        bidi_edit: TextEdit,
        crlf_edit: TextEdit,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let style = TextStyle::new(14.0, 400.0).lh(20.0);
        let bidi_a = BIDI.find("lo").unwrap();
        let bidi_b = BIDI.find("مرح").unwrap() + "مرح".len();
        let rtl_nl = RTL_MIX.find('\n').unwrap();
        let rtl_suf = RTL_MIX.find("2048").unwrap();
        col()
            .size(480.0, 360.0)
            .child(
                text_input(&s.bidi_edit, style)
                    .key("bidi_sel")
                    .size(440.0, 32.0)
                    .color(Color::WHITE)
                    .on_edit(|st: &mut State| &mut st.bidi_edit),
            )
            .child(
                text(BIDI)
                    .key("bidi_decos")
                    .font(style)
                    .color(Color::WHITE)
                    .text_highlight(TextHighlight::new(bidi_a..bidi_b, HL_C))
                    .text_decoration(TextDecoration::underline(bidi_a..bidi_b).wavy().color(UL_C)),
            )
            .child(
                text(RTL_MIX)
                    .key("rtl_nl_hl")
                    .font(style)
                    .color(Color::WHITE)
                    .text_highlight(TextHighlight::new(rtl_suf..rtl_nl + 1, HL_C)),
            )
            .child(
                text_input(&s.crlf_edit, style)
                    .key("crlf_sel")
                    .size(440.0, 60.0)
                    .color(Color::WHITE)
                    .on_edit(|st: &mut State| &mut st.crlf_edit),
            )
            .child(
                text(CRLF)
                    .key("crlf_hl")
                    .by_line()
                    .font(style)
                    .color(Color::WHITE)
                    .text_highlight(TextHighlight::new(2..10, HL_C)),
            )
            .child(
                text(UTF8)
                    .key("utf8_hl")
                    .font(style)
                    .color(Color::WHITE)
                    .text_highlight(TextHighlight::new(0..1, HL_C))
                    .text_highlight(TextHighlight::new(1..2, HL_C)),
            )
    }

    let mut bidi_edit = TextEdit::new(BIDI);
    bidi_edit.focused = true;
    bidi_edit.set_selection(bidi_a, bidi_b);

    let mut crlf_edit = TextEdit::new(CRLF);
    crlf_edit.set_selection(2, 10);

    let mut rt = Runtime::new(
        State { bidi_edit, crlf_edit },
        view,
        (480.0, 360.0),
        Env::new(true, 1.0),
    );
    rt.window_focus(true);
    let snap1 = rt.frame_snapshot(0.0).snapshot;

    // BiDi selection emits 2 disjoint fragments on line 0 with distinct ranges ("lo " and "مرح").
    let mut bidi_sel_ranges: Vec<Range<usize>> = fills_for(&snap1, "bidi_sel")
        .into_iter()
        .filter(|f| f.0 == "selection")
        .map(|f| {
            assert_eq!(f.1, Some(0));
            f.2.expect("bidi selection text_bytes")
        })
        .collect();
    bidi_sel_ranges.sort_by_key(|r| (r.start, r.end));
    assert_eq!(bidi_sel_ranges, vec![bidi_a..bidi_mid, bidi_mid..bidi_b]);

    // BiDi highlight & styled underline each emit 2 disjoint fragments with distinct ranges.
    for role in ["highlight", "underline"] {
        let mut ranges: Vec<Range<usize>> = fills_for(&snap1, "bidi_decos")
            .into_iter()
            .filter(|f| f.0 == role)
            .map(|f| {
                assert_eq!(f.1, Some(0));
                f.2.expect("bidi deco text_bytes")
            })
            .collect();
        ranges.sort_by_key(|r| (r.start, r.end));
        assert_eq!(ranges, vec![bidi_a..bidi_mid, bidi_mid..bidi_b], "role={role}");
    }

    // RTL + embedded LTR suffix + explicit newline: disjoint "2048" and "\n" fragments on line 0.
    let mut rtl_ranges: Vec<Range<usize>> = fills_for(&snap1, "rtl_nl_hl")
        .into_iter()
        .filter(|f| f.0 == "highlight")
        .map(|f| {
            assert_eq!(f.1, Some(0));
            f.2.expect("rtl newline text_bytes")
        })
        .collect();
    rtl_ranges.sort_by_key(|r| (r.start, r.end));
    assert_eq!(rtl_ranges, vec![rtl_suf..rtl_nl, rtl_nl..rtl_nl + 1]);

    // CRLF multi-paragraph highlight preserves both \r and \n on line 0 (2..7) and 7..10 on line 1.
    let crlf_hl: Vec<_> = fills_for(&snap1, "crlf_hl")
        .into_iter()
        .filter(|f| f.0 == "highlight")
        .map(|f| (f.1, f.2))
        .collect();
    assert_eq!(crlf_hl, vec![(Some(0), Some(2..7)), (Some(1), Some(7..10))]);

    // Mid-char UTF-8 highlight endpoints snap cleanly to valid char boundaries (0..2 = "é").
    let utf8_hl: Vec<Range<usize>> = fills_for(&snap1, "utf8_hl")
        .into_iter()
        .filter(|f| f.0 == "highlight")
        .map(|f| f.2.expect("utf8 highlight text_bytes"))
        .collect();
    assert_eq!(utf8_hl, vec![0..2, 0..2]);
    for r in &utf8_hl {
        assert!(UTF8.is_char_boundary(r.start) && UTF8.is_char_boundary(r.end));
        assert_eq!(&UTF8[r.clone()], "é");
    }

    // Switch focus to crlf_sel: CRLF multi-paragraph selection preserves \r\n on line 0 (2..7).
    rt.update(|s, _| {
        s.bidi_edit.focused = false;
        s.crlf_edit.focused = true;
    });
    let snap2 = rt.frame_snapshot(1.0 / 60.0).snapshot;
    let crlf_sel: Vec<_> = fills_for(&snap2, "crlf_sel")
        .into_iter()
        .filter(|f| f.0 == "selection")
        .map(|f| (f.1, f.2))
        .collect();
    assert_eq!(crlf_sel, vec![(Some(0), Some(2..7)), (Some(1), Some(7..10))]);

    // Multi-line highlight preserves whole-highlight reveal byte (`d.byte == len - 1`) on line 0
    // while recording per-line `start_byte..end_byte` for snapshot `text_bytes`.
    let mut ts = crate::text::TextSystem::default();
    let ml = "one\ntwo";
    let layout = ts.layout_rich(ml, &[], TextStyle::new(14.0, 400.0), 1.0, None);
    let mut decos = Vec::new();
    ts.highlight_decorations_flow(
        crate::text::TextFlow::Single(&layout),
        &[TextHighlight::new(0..ml.len(), HL_C)],
        ml.len(),
        1.0,
        [0.0, 0.0],
        f32::NEG_INFINITY..f32::INFINITY,
        &mut decos,
    );
    assert_eq!(decos.len(), 2);
    assert_eq!(decos[0].byte, (ml.len() - 1) as u32, "line 0 keeps trailing reveal byte");
    assert_eq!(decos[0].start_byte..decos[0].end_byte, 0..4);
    assert_eq!(decos[1].byte, (ml.len() - 1) as u32);
    assert_eq!(decos[1].start_byte..decos[1].end_byte, 4..7);
}
