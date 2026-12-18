use rune::color::hex;

use super::*;
use super::super::look::{Look, LookSpec};
use crate::syntax::{Syntax, SyntaxTheme};
use crate::tokens::palette::contrast;
use crate::{Kit, PaletteSeed};

const ALL_SYNTAX: [Syntax; Syntax::COUNT] = [
    Syntax::Keyword,
    Syntax::String,
    Syntax::Number,
    Syntax::Comment,
    Syntax::Type,
    Syntax::Function,
    Syntax::Property,
    Syntax::Punctuation,
    Syntax::Inserted,
    Syntax::Deleted,
    Syntax::Parameter,
    Syntax::Heading,
    Syntax::Link,
    Syntax::Operator,
    Syntax::Regex,
    Syntax::Attribute,
    Syntax::Variable,
];

#[test]
#[allow(clippy::single_range_in_vec_init)]
fn word_backgrounds_cut_syntax_colours() {
    let red = Color::WHITE;
    let green = Color::BLACK;
    let surface = LineSurface {
        line_fill: Color::BLACK,
        base_ink: Color::WHITE,
        word_fill: Some(green),
        contrast_floor: 4.5,
    };
    // "let total = 1;" with `let` and `1` coloured, `total` changed.
    let (ink, spans) = layer(14, &[(0..3, red), (12..13, red)], &[4..9], surface);
    assert_eq!(ink, Color::WHITE);
    let got: Vec<(u32, u32, Option<Color>, Option<Color>)> = spans.iter().map(|s| (s.start, s.end, s.color, s.bg)).collect();
    assert_eq!(got, vec![(0, 3, Some(red), None), (4, 9, None, Some(green)), (12, 13, Some(red), None)]);
    // A change across a coloured token splits it.
    let (_, spans) = layer(10, &[(0..6, red)], &[3..8], surface);
    let got: Vec<(u32, u32, Option<Color>, Option<Color>)> = spans.iter().map(|s| (s.start, s.end, s.color, s.bg)).collect();
    assert_eq!(got, vec![(0, 3, Some(red), None), (3, 6, Some(red), Some(green)), (6, 8, None, Some(green))]);
}

fn opencode_like_kit(dark: bool) -> Kit {
    let mut k = Kit::from_palette(PaletteSeed {
        bg: hex(if dark { "#161616" } else { "#ffffff" }).unwrap(),
        fg: hex(if dark { "#fafafa" } else { "#161616" }).unwrap(),
        accent: hex(if dark { "#fabbff" } else { "#912a9a" }).unwrap(),
    });
    k.c.success.icon = hex(if dark { "#25ff18" } else { "#197414" }).unwrap();
    k.c.danger.icon = hex(if dark { "#f17471" } else { "#b82d35" }).unwrap();
    k.c.info.icon = hex(if dark { "#fabbff" } else { "#912a9a" }).unwrap();
    k
}

#[test]
fn layer_holds_every_syntax_token_to_floor_on_diff_tints_and_preserves_plain_surface() {
    let kits = [
        ("neutral-light", Kit::neutral(false)),
        ("neutral-dark", Kit::neutral(true)),
        ("neutral-light-hc", Kit::neutral(false).increased_contrast()),
        ("neutral-dark-hc", Kit::neutral(true).increased_contrast()),
        ("opencode-light", opencode_like_kit(false)),
        ("opencode-dark", opencode_like_kit(true)),
        ("opencode-light-hc", opencode_like_kit(false).increased_contrast()),
        ("opencode-dark-hc", opencode_like_kit(true).increased_contrast()),
        (
            "seed-light",
            Kit::from_palette(PaletteSeed {
                bg: hex("#fdf6e3").unwrap(),
                fg: hex("#1f2937").unwrap(),
                accent: hex("#268bd2").unwrap(),
            }),
        ),
        (
            "seed-dark-hc",
            Kit::from_palette(PaletteSeed {
                bg: hex("#0a0a0a").unwrap(),
                fg: hex("#ededed").unwrap(),
                accent: hex("#e5484d").unwrap(),
            })
            .increased_contrast(),
        ),
    ];

    for (label, k) in &kits {
        let look = Look::new(k, LookSpec::default());
        let theme = SyntaxTheme::from_kit(k);
        let floor = k.text_floor();
        assert_eq!(look.text_floor, floor, "{label}");

        // Plain context surface leaves every SyntaxTheme token untouched.
        for kind in ALL_SYNTAX {
            let raw = theme.color(kind);
            let (_, spans) = layer(
                4,
                &[(0..4, raw)],
                &[],
                LineSurface {
                    line_fill: look.bg,
                    base_ink: look.text,
                    word_fill: None,
                    contrast_floor: floor,
                },
            );
            assert_eq!(spans.len(), 1);
            assert_eq!(spans[0].color, Some(raw), "{label} {kind:?} on plain bg must stay unchanged");
        }

        // Added, removed, and selected line + word surfaces hold every token to `floor`
        // while keeping opaque backgrounds and preserving chromatic hue identity.
        let cases = [
            ("add-line+word", look.add.line, Some(look.add.word)),
            ("del-line+word", look.del.line, Some(look.del.word)),
            ("selected-add-word", look.selected, Some(look.add.word)),
            ("selected-del-word", look.selected, Some(look.del.word)),
            ("selected-context", look.selected, None),
        ];
        for (case_name, line_fill, word_fill) in cases {
            assert_eq!(line_fill.a, 1.0, "{label} {case_name} line_fill must be opaque");
            if let Some(wf) = word_fill {
                assert_eq!(wf.a, 1.0, "{label} {case_name} word_fill must be opaque");
            }
            let word_range = 2..6;
            for kind in ALL_SYNTAX {
                let raw = theme.color(kind);
                let words: &[Range<usize>] = if word_fill.is_some() { std::slice::from_ref(&word_range) } else { &[] };
                let (line_ink, spans) = layer(
                    8,
                    &[(0..4, raw)],
                    words,
                    LineSurface {
                        line_fill,
                        base_ink: look.text,
                        word_fill,
                        contrast_floor: floor,
                    },
                );
                assert!(
                    contrast(line_ink, line_fill) >= floor,
                    "{label} {case_name} line_ink contrast {} < {floor}",
                    contrast(line_ink, line_fill),
                );
                for sp in &spans {
                    let bg = sp.bg.unwrap_or(line_fill);
                    assert_eq!(bg.a, 1.0, "{label} {case_name} span bg must be opaque");
                    let fg = sp.color.unwrap_or(line_ink);
                    assert_eq!(fg.a, 1.0, "{label} {case_name} {kind:?} span fg must be opaque");
                    let ratio = contrast(fg, bg);
                    assert!(
                        ratio >= floor,
                        "{label} {case_name} {kind:?} range {}..{}: contrast {ratio} < {floor}",
                        sp.start,
                        sp.end,
                    );
                    // For syntax token spans, verify OKLab hue angle stays aligned whenever
                    // both source and adjusted colours remain chromatic.
                    if sp.start < 4 {
                        let oa = raw.to_oklab();
                        let ob = fg.to_oklab();
                        if oa[1].hypot(oa[2]) >= 0.01 && ob[1].hypot(ob[2]) >= 0.01 {
                            let ha = oa[2].atan2(oa[1]);
                            let hb = ob[2].atan2(ob[1]);
                            let mut delta = (ha - hb).abs().to_degrees();
                            if delta > 180.0 {
                                delta = 360.0 - delta;
                            }
                            assert!(
                                delta < 1.0,
                                "{label} {case_name} {kind:?} hue drifted by {delta:.3} deg",
                            );
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn layer_composites_translucent_word_tint_and_lifts_unhighlighted_word_ink() {
    let line_fill = hex("#18241c").unwrap();
    let muted_ink = hex("#9aa69e").unwrap();
    let word_range = 2..7;

    // A translucent word tint whose composited luminance leaves 7.0:1 headroom composites
    // opaquely over `line_fill` and lifts unhighlighted word text independently of `line_ink`.
    let translucent_word = hex("#4ade80").unwrap().alpha(0.14);
    let composited = opaque_over(translucent_word, line_fill);
    let (line_ink, spans) = layer(
        10,
        &[],
        std::slice::from_ref(&word_range),
        LineSurface {
            line_fill,
            base_ink: muted_ink,
            word_fill: Some(translucent_word),
            contrast_floor: 7.0,
        },
    );
    assert!(contrast(line_ink, line_fill) >= 7.0);
    assert!(contrast(line_ink, composited) < 7.0, "line_ink alone must fall short on word tint");
    assert_eq!(spans.len(), 1);
    assert_eq!(spans[0].bg, Some(composited));
    assert_eq!(spans[0].bg.unwrap().a, 1.0);
    assert!(spans[0].color.is_some(), "word span must lift unhighlighted ink over line_ink");
    let fg = spans[0].color.unwrap_or(line_ink);
    assert!(contrast(fg, composited) >= 7.0, "word span ink contrast {} < 7.0", contrast(fg, composited));

    // When a caller passes a mid-luminance translucent word tint where neither white nor black
    // can reach 7.0:1 (linear luminance inside (0.10, 0.30)), `layer` still composites the
    // highlight opaquely and picks the higher-contrast pole.
    let mid_word = hex("#4ade80").unwrap().alpha(0.35);
    let mid_composited = opaque_over(mid_word, line_fill);
    let (_, mid_spans) = layer(
        10,
        &[],
        std::slice::from_ref(&word_range),
        LineSurface {
            line_fill,
            base_ink: muted_ink,
            word_fill: Some(mid_word),
            contrast_floor: 7.0,
        },
    );
    assert_eq!(mid_spans.len(), 1);
    assert_eq!(mid_spans[0].bg, Some(mid_composited));
    assert_eq!(mid_spans[0].bg.unwrap().a, 1.0);
    let best_pole = if contrast(Color::BLACK, mid_composited) >= contrast(Color::WHITE, mid_composited) {
        Color::BLACK
    } else {
        Color::WHITE
    };
    assert_eq!(mid_spans[0].color, Some(best_pole));
}

#[test]
fn tabs_pad_to_four_columns_without_copying_the_padding() {
    let (shown, spans, _, pads) = tabbed("a\tb\t\tc", vec![Span::new(2, 3)], Vec::new(), false);
    assert_eq!(shown, "a\t  b\t  \t   c");
    assert_eq!(pads, vec![2..4, 6..8, 9..12]);
    assert_eq!(&shown[spans[0].start as usize..spans[0].end as usize], "b");
    let copied: String = shown.char_indices().filter(|(i, _)| !pads.iter().any(|r| r.contains(i))).map(|(_, c)| c).collect();
    assert_eq!(copied, "a\tb\t\tc");
}

#[test]
fn wrapped_lines_can_break_inside_call_chains() {
    let (shown, spans, _, pads) = tabbed("a.b(c) x/ y", vec![Span::new(2, 3)], Vec::new(), true);
    assert_eq!(shown, "a.\u{200B}b(\u{200B}c) x/ y");
    assert_eq!(&shown[spans[0].start as usize..spans[0].end as usize], "b");
    let copied: String = shown.char_indices().filter(|(i, _)| !pads.iter().any(|r| r.contains(i))).map(|(_, c)| c).collect();
    assert_eq!(copied, "a.b(c) x/ y");
}

#[test]
fn layer_reuses_and_bounds_cuts_scratch_buffer() {
    let surface = LineSurface {
        line_fill: Color::BLACK,
        base_ink: Color::WHITE,
        word_fill: Some(Color::BLACK),
        contrast_floor: 4.5,
    };
    let huge_syntax: Vec<(Range<usize>, Color)> = (0..1_024).map(|i| (i * 2..i * 2 + 1, Color::WHITE)).collect();
    let (_, spans) = layer(2_048, &huge_syntax, &[], surface);
    assert_eq!(spans.len(), 1_024);
    CUTS_SCRATCH.with_borrow(|buf| {
        assert!(buf.is_empty(), "scratch buffer must be cleared after layer()");
        assert!(
            buf.capacity() <= CUTS_SCRATCH_MAX_CAP,
            "giant line must not pin cuts scratch past CUTS_SCRATCH_MAX_CAP: cap={}",
            buf.capacity(),
        );
    });

    let (_, small) = layer(10, &[(0..3, Color::WHITE)], &[2..6], surface);
    assert_eq!(small.len(), 3);
    CUTS_SCRATCH.with_borrow(|buf| {
        assert!(buf.is_empty());
        assert!(buf.capacity() > 0 && buf.capacity() <= CUTS_SCRATCH_MAX_CAP);
    });

    clear_cuts_scratch();
    CUTS_SCRATCH.with_borrow(|buf| assert_eq!(buf.capacity(), 0));
}

#[test]
fn raw_byte_from_tabbed_inverts_tabs_utf8_and_wrap_breaks() {
    assert_eq!(raw_byte_from_tabbed("", 0, false), 0);
    assert_eq!(raw_byte_from_tabbed("hello", 0, false), 0);
    assert_eq!(raw_byte_from_tabbed("hello", 3, false), 3);
    assert_eq!(raw_byte_from_tabbed("hello", 99, false), 5);

    // Multi-byte UTF-8: mid-character display offsets floor to the char boundary.
    assert_eq!(raw_byte_from_tabbed("héllo🦀", 1, false), 1);
    assert_eq!(raw_byte_from_tabbed("héllo🦀", 2, false), 1);
    assert_eq!(raw_byte_from_tabbed("héllo🦀", 3, false), 3);
    assert_eq!(raw_byte_from_tabbed("héllo🦀", "héllo🦀".len(), false), "héllo🦀".len());

    // 4-column tab: "\tx" -> "\t   x" (left half -> 0, right half -> 1).
    let (shown_tab, _, _, _) = tabbed("\tx", Vec::new(), Vec::new(), false);
    assert_eq!(shown_tab, "\t   x");
    assert_eq!(raw_byte_from_tabbed("\tx", 0, false), 0);
    assert_eq!(raw_byte_from_tabbed("\tx", 1, false), 0);
    assert_eq!(raw_byte_from_tabbed("\tx", 2, false), 1);
    assert_eq!(raw_byte_from_tabbed("\tx", 3, false), 1);
    assert_eq!(raw_byte_from_tabbed("\tx", 4, false), 1);
    assert_eq!(raw_byte_from_tabbed("\tx", 5, false), 2);

    // 3-column tab: "a\tb" -> "a\t  b" (disp 1..4).
    assert_eq!(raw_byte_from_tabbed("a\tb", 1, false), 1);
    assert_eq!(raw_byte_from_tabbed("a\tb", 2, false), 1);
    assert_eq!(raw_byte_from_tabbed("a\tb", 3, false), 2);
    assert_eq!(raw_byte_from_tabbed("a\tb", 4, false), 2);

    // Wrap zero-width spaces: "a.b(c) x/ y" -> "a.\u{200B}b(\u{200B}c) x/ y".
    let raw = "a.b(c) x/ y";
    let (shown_wrap, _, _, _) = tabbed(raw, Vec::new(), Vec::new(), true);
    assert_eq!(shown_wrap, "a.\u{200B}b(\u{200B}c) x/ y");
    assert_eq!(raw_byte_from_tabbed(raw, 1, true), 1);
    assert_eq!(raw_byte_from_tabbed(raw, 2, true), 2);
    assert_eq!(raw_byte_from_tabbed(raw, 5, true), 2);
    assert_eq!(raw_byte_from_tabbed(raw, 6, true), 3);
    assert_eq!(raw_byte_from_tabbed(raw, 7, true), 4);
    assert_eq!(raw_byte_from_tabbed(raw, 10, true), 4);
    assert_eq!(raw_byte_from_tabbed(raw, 11, true), 5);
    assert_eq!(raw_byte_from_tabbed(raw, shown_wrap.len(), true), raw.len());
}

#[test]
#[allow(clippy::reversed_empty_ranges)]
fn layer_clamps_overlong_and_overlapping_runs_and_edit_code_snaps_utf8_marks() {
    use std::rc::Rc;

    use rune::{Cx, El, Env, Runtime, col};

    use crate::diff::{
        DiffHighlightProvider, DiffOptions, DiffState, DiffView, FileDiff, LineRef, ProvidedHighlights, Side,
    };
    use crate::syntax::Paint;

    let red = hex("#f87171").unwrap();
    let blue = hex("#60a5fa").unwrap();
    let word_bg = hex("#1f2937").unwrap();
    let surface = LineSurface {
        line_fill: Color::BLACK,
        base_ink: Color::WHITE,
        word_fill: Some(word_bg),
        contrast_floor: 4.5,
    };
    let red_out = legible(red, Color::BLACK, 4.5);
    let blue_out = legible(blue, Color::BLACK, 4.5);
    let unpack = |spans: Vec<Span>| -> Vec<(u32, u32, Option<Color>, Option<Color>)> {
        spans.into_iter().map(|s| (s.start, s.end, s.color, s.bg)).collect()
    };

    // Overlong syntax and word runs clamp to `len`; empty, inverted, and OOB ranges drop cleanly.
    let (_, spans) = layer(5, &[(2..100, red)], &[], surface);
    assert_eq!(unpack(spans), vec![(2, 5, Some(red_out), None)]);
    let (_, spans) = layer(5, &[(1..1, red), (4..1, blue), (5..9, red)], &[2..2, 4..2, 9..12], surface);
    assert!(spans.is_empty());
    let (_, spans) = layer(5, &[], &[3..99], surface);
    assert_eq!(spans.len(), 1);
    assert_eq!((spans[0].start, spans[0].end, spans[0].bg), (3, 5, Some(word_bg)));
    let (_, spans) = layer(0, &[(0..4, red)], &[0..4], surface);
    assert!(spans.is_empty());

    // Overlapping syntax runs use last-writer-wins; unsorted syntax and overlapping words resolve cleanly.
    let (_, spans) = layer(6, &[(0..6, red), (2..4, blue)], &[], surface);
    assert_eq!(unpack(spans), vec![(0, 2, Some(red_out), None), (2, 4, Some(blue_out), None), (4, 6, Some(red_out), None)]);
    let (_, spans) = layer(6, &[(4..6, blue), (0..3, red)], &[], surface);
    assert_eq!(unpack(spans), vec![(0, 3, Some(red_out), None), (4, 6, Some(blue_out), None)]);
    let (_, spans) = layer(6, &[], &[3..6, 0..4, 10..20], surface);
    assert_eq!(spans.len(), 1);
    assert_eq!((spans[0].start, spans[0].end, spans[0].bg), (0, 6, Some(word_bg)));

    // Multi-byte UTF-8 range snapping check for 2-byte and 4-byte characters.
    assert_eq!(clamp_char_range("aé🚀z", 2..5), Some(1..7));

    // Inline `edit_code` and read-only `code` clamp/snap unsorted mid-UTF-8 provider runs and highlights.
    struct RawProvider {
        runs: Vec<(Range<usize>, Paint)>,
    }
    impl DiffHighlightProvider for RawProvider {
        fn line_version(&self, _file: usize, _at: LineRef) -> u64 {
            1
        }
        fn line_highlights(&self, _file: usize, _at: LineRef, _text: &str) -> ProvidedHighlights {
            ProvidedHighlights { runs: self.runs.clone(), pending: false }
        }
    }
    struct App {
        diff: DiffState,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        let mark_bg = Color { r: 0.9, g: 0.8, b: 0.2, a: 0.5 };
        let exact_bg = Color { r: 0.2, g: 0.8, b: 0.9, a: 0.5 };
        col().w_full().h_full().child(
            DiffView::new(|a: &App| &a.diff, |a: &mut App| &mut a.diff)
                .text_highlights(move |_, _, at| {
                    if at == LineRef::new(Side::New, 1) {
                        vec![
                            TextHighlight::new(2..4, mark_bg).key("edit-utf8-hit"),
                            TextHighlight::new(1..4, exact_bg).key("edit-exact-hit"),
                            TextHighlight::new(99..120, mark_bg).key("edit-oob-hit"),
                            TextHighlight::new(4..1, mark_bg).key("edit-inv-hit"),
                            TextHighlight::new(2..2, mark_bg).key("edit-empty-hit"),
                        ]
                    } else {
                        Vec::new()
                    }
                })
                .build(s, &k),
        )
    }

    // "aé_z": 'a' (0..1), 'é' (1..3), '_' (3..4), 'z' (4..5).
    let mut diff = DiffState::new(vec![FileDiff::from_texts("a.rs", "aé_x\n", "aé_z\n")]);
    diff.set_highlight_provider(Rc::new(RawProvider {
        runs: vec![
            (2..4, Paint::Color(red)),
            (1..3, Paint::Color(blue)),
            (4..1, Paint::Color(red)),
            (3..99, Paint::Color(blue)),
        ],
    }));
    assert!(diff.start_edit(0, 1, DiffOptions::new()));

    let mut rt = Runtime::new(App { diff }, view, (600.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    for _ in 0..10 {
        rt.frame(1.0 / 60.0);
    }
    assert!(rt.elements().iter().any(|e| e.path.ends_with("/df0.edit/code/field") && !e.exiting));
    let snapped = rt.find("edit-utf8-hit").expect("snapped edit highlight");
    let exact = rt.find("edit-exact-hit").expect("exact edit highlight");
    assert!((snapped.0 - exact.0).abs() < 1e-3 && (snapped.1 - exact.1).abs() < 1e-3);
    assert!(rt.find("edit-oob-hit").is_none());
    assert!(rt.find("edit-inv-hit").is_none());
    assert!(rt.find("edit-empty-hit").is_none());
}

#[test]
#[allow(clippy::reversed_empty_ranges)]
fn code_and_edit_code_snap_mid_utf8_word_changes() {
    use std::rc::Rc;

    use rune::{Cx, El, Env, FrameSnapshot, PaintCommand, Runtime, col};

    use super::super::Cell;
    use super::super::edit::edit_spans;
    use super::super::rows::code_spans;
    use crate::diff::{
        DiffHighlightProvider, DiffOptions, DiffState, DiffView, FileDiff, LineKind, LineRef, ProvidedHighlights, Side,
    };

    struct NoSyntax;
    impl DiffHighlightProvider for NoSyntax {
        fn line_version(&self, _file: usize, _at: LineRef) -> u64 {
            1
        }
        fn line_highlights(&self, _file: usize, _at: LineRef, _text: &str) -> ProvidedHighlights {
            ProvidedHighlights { runs: Vec::new(), pending: false }
        }
    }
    struct App {
        diff: DiffState,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        col().w_full().h_full().child(DiffView::new(|a: &App| &a.diff, |a: &mut App| &mut a.diff).build(s, &k))
    }
    let span_bgs = |snap: &FrameSnapshot, target: &str| -> Vec<Range<usize>> {
        snap.commands
            .iter()
            .filter_map(|cmd| match cmd {
                PaintCommand::Fill { key: Some(k), role: "span_background", text_bytes: Some(r), .. }
                    if k.as_ref() == target =>
                {
                    Some(r.clone())
                }
                _ => None,
            })
            .collect()
    };

    // "aéz": 'a' (0..1), 'é' (1..3), 'z' (3..4); byte 2 is mid-'é'.
    let line = "aéz";
    let k = Kit::neutral(true);
    let look = Look::new(&k, LookSpec::default());
    let provider: Rc<dyn DiffHighlightProvider> = Rc::new(NoSyntax);
    let make_file = |changes: Vec<Range<usize>>| {
        let mut file = FileDiff::from_texts("a.txt", "xyz\n", "aéz\n");
        for l in &mut file.hunks[0].lines {
            l.changes.clear();
        }
        let added = file.hunks[0].lines.iter_mut().find(|l| l.kind == LineKind::Added).expect("added line");
        assert_eq!(added.text, line);
        added.changes = changes;
        file
    };

    for bad in [2..3, 1..2] {
        let changes = [bad.clone()];
        let mut diff = DiffState::new(vec![make_file(vec![bad.clone()])]);
        diff.set_highlight_provider(Rc::clone(&provider));
        let cell = Cell {
            kind: LineKind::Added,
            old: None,
            new: Some(1),
            text: line,
            changes: &changes,
            no_newline: false,
        };

        // Verify the exact spans emitted by `code` and `edit_code` (before downstream snapshot clamping).
        let (_, shown, code_out, _, _) = code_spans(&look, &diff, 0, &cell, Side::New, 1, Vec::new(), look.add.line);
        assert_eq!(shown, line);
        assert_eq!(code_out.len(), 1, "code {bad:?}: got {code_out:?}");
        assert!(shown.is_char_boundary(code_out[0].start as usize) && shown.is_char_boundary(code_out[0].end as usize));
        assert_eq!((code_out[0].start, code_out[0].end), (1, 3), "code {bad:?}");
        assert!(code_out[0].bg.is_some(), "code {bad:?}: expected word-change background");

        let (_, edit_out) = edit_spans(&look, &diff, 0, &cell, line, look.add.line);
        assert_eq!(edit_out.len(), 1, "edit_code {bad:?}: got {edit_out:?}");
        assert!(line.is_char_boundary(edit_out[0].start as usize) && line.is_char_boundary(edit_out[0].end as usize));
        assert_eq!((edit_out[0].start, edit_out[0].end), (1, 3), "edit_code {bad:?}");
        assert!(edit_out[0].bg.is_some(), "edit_code {bad:?}: expected word-change background");

        // Render both read-only `code` and inline `edit_code` end-to-end without panicking.
        let mut rt = Runtime::new(App { diff }, view, (600.0, 300.0), Env::new(true, 1.0));
        rt.frame(0.0);
        for _ in 0..10 {
            rt.frame(1.0 / 60.0);
        }
        let snap = rt.frame_snapshot(1.0 / 60.0).snapshot;
        assert_eq!(span_bgs(&snap, "text"), [1..3], "rendered code {bad:?}");

        let file = make_file(vec![bad.clone()]);
        rt.update(|a, _| {
            assert!(a.diff.start_edit(0, 1, DiffOptions::new()));
            a.diff.set_files(vec![file]);
            assert_eq!(a.diff.editing(), Some(0));
        });
        rt.frame(0.0);
        for _ in 0..10 {
            rt.frame(1.0 / 60.0);
        }
        assert!(rt.elements().iter().any(|e| e.path.ends_with("/df0.edit/code/field") && !e.exiting));
        let snap = rt.frame_snapshot(1.0 / 60.0).snapshot;
        assert_eq!(span_bgs(&snap, "field"), [1..3], "rendered edit_code {bad:?}");
    }

    // Empty, inverted, and out-of-bounds word ranges drop cleanly, and tabs shift after clamping.
    let empty = [2..2, 3..1, 4..8];
    let mut diff = DiffState::new(vec![make_file(empty.to_vec())]);
    diff.set_highlight_provider(provider);
    let empty_cell = Cell {
        kind: LineKind::Added,
        old: None,
        new: Some(1),
        text: line,
        changes: &empty,
        no_newline: false,
    };
    assert!(code_spans(&look, &diff, 0, &empty_cell, Side::New, 1, Vec::new(), look.add.line).2.is_empty());
    assert!(edit_spans(&look, &diff, 0, &empty_cell, line, look.add.line).1.is_empty());

    let tabbed_changes = [3..4];
    let tabbed_cell = Cell {
        kind: LineKind::Added,
        old: None,
        new: Some(1),
        text: "\taéz",
        changes: &tabbed_changes,
        no_newline: false,
    };
    let (_, shown, tabbed_out, _, _) =
        code_spans(&look, &diff, 0, &tabbed_cell, Side::New, 1, Vec::new(), look.add.line);
    assert_eq!(shown, "\t   aéz");
    assert_eq!(tabbed_out.len(), 1);
    assert_eq!((tabbed_out[0].start, tabbed_out[0].end), (5, 7));
    assert_eq!(&shown[5..7], "é");
}

#[test]
fn highlights_for_into_and_code_spans_match_allocating_across_chunks_providers_and_reentrancy() {
    use std::cell::Cell;
    use std::rc::Rc;

    use super::super::Cell as DiffCell;
    use super::super::rows::code_spans;
    use crate::diff::{
        DiffHighlightProvider, DiffState, FileDiff, LineKind, LineRef, ProvidedHighlights, Side,
    };
    use crate::syntax::{Highlighter, Paint};

    let unpack = |spans: Vec<Span>| -> Vec<(u32, u32, Option<Color>, Option<Color>)> {
        spans.into_iter().map(|s| (s.start, s.end, s.color, s.bg)).collect()
    };

    let mut lines: Vec<String> = vec![
        String::from("let x = 1;"),
        String::from("/* a"),
        String::new(),
        String::from("b */"),
        String::from("\tfn foo() {}"),
    ];
    for n in 6..=135usize {
        lines.push(format!("let v{n} = {n};"));
    }
    let mut new_text = lines.join("\n");
    new_text.push('\n');

    let accent = hex("#60a5fa").unwrap();
    let mut diff = DiffState::new(vec![FileDiff::from_texts("a.rs", "old\n", &new_text)]);
    diff.set_highlighter(Highlighter::new(move |_, src| {
        let mut out = Vec::new();
        let mut off = 0usize;
        for (idx, line) in src.split('\n').enumerate() {
            if line == "/* a" && src[off..].starts_with("/* a\n\nb */") {
                out.push((off..off + "/* a\n\nb */".len(), Paint::Kind(Syntax::Comment)));
            } else if line.starts_with("let ") || line.starts_with("\tfn ") {
                let paint = if idx % 2 == 0 { Paint::Kind(Syntax::Keyword) } else { Paint::Color(accent) };
                out.push((off..off + 3, paint));
            }
            off += line.len() + 1;
        }
        out
    }));

    let kit = Kit::neutral(true);
    let look = Look::new(&kit, LookSpec::default());
    let mut reused = Vec::new();
    let reference = |st: &DiffState, line: &str, n: u32, changes: &[Range<usize>]| {
        let syntax: Vec<(Range<usize>, Color)> = st
            .highlights_for(0, Side::New, n, line)
            .into_iter()
            .filter_map(|(r, p)| clamp_char_range(line, r).map(|r| (r, look.syntax.paint(p))))
            .collect();
        let word = look.tints(LineKind::Added).map(|t| t.word);
        let words: Vec<Range<usize>> = if word.is_some() {
            changes.iter().filter_map(|r| clamp_char_range(line, r.clone())).collect()
        } else {
            Vec::new()
        };
        let surface = LineSurface {
            line_fill: look.add.line,
            base_ink: look.text,
            word_fill: word,
            contrast_floor: look.text_floor,
        };
        let (ink, spans) = layer(line.len(), &syntax, &words, surface);
        let (shown, spans, _, pads) = tabbed(line, spans, Vec::new(), st.wraps());
        (ink, shown.into_owned(), unpack(spans), pads)
    };

    // Exercise chunk 0 (including multi-line comment across blank line and tabs), chunk 1 (129..),
    // line 0, and an edited line that bypasses the cached chunk.
    for (n, text, changes) in [
        (0u32, "let z = 0;", &[][..]),
        (1, lines[0].as_str(), &[4..5][..]),
        (2, lines[1].as_str(), &[][..]),
        (3, lines[2].as_str(), &[][..]),
        (4, lines[3].as_str(), &[0..1][..]),
        (5, lines[4].as_str(), &[2..4][..]),
        (128, lines[127].as_str(), &[4..7][..]),
        (129, lines[128].as_str(), &[4..7][..]),
        (135, lines[134].as_str(), &[][..]),
        (1, "let edited = 2;", &[4..10][..]),
    ] {
        // Seed stale content to confirm highlights_for_into always clears first.
        reused.push((0..1, Paint::Kind(Syntax::Deleted)));
        let expected_hl = diff.highlights_for(0, Side::New, n, text);
        diff.highlights_for_into(0, Side::New, n, text, &mut reused);
        assert_eq!(reused, expected_hl, "line {n} ({text:?})");

        let cell = DiffCell { kind: LineKind::Added, old: None, new: Some(n), text, changes, no_newline: false };
        let (ink, shown, spans, _, pads) =
            code_spans(&look, &diff, 0, &cell, Side::New, n, Vec::new(), look.add.line);
        let (ref_ink, ref_shown, ref_spans, ref_pads) = reference(&diff, text, n, changes);
        assert_eq!((ink, shown.into_owned(), unpack(spans), pads), (ref_ink, ref_shown, ref_spans, ref_pads));
    }

    // Custom provider: covers both growing out.capacity() and reusing existing capacity, plus n == 0.
    struct StaticProvider(Vec<Highlight>);
    impl DiffHighlightProvider for StaticProvider {
        fn line_version(&self, _file: usize, _at: LineRef) -> u64 {
            1
        }
        fn line_highlights(&self, _file: usize, _at: LineRef, _text: &str) -> ProvidedHighlights {
            ProvidedHighlights { runs: self.0.clone(), pending: false }
        }
    }
    let runs = vec![(0..3, Paint::Kind(Syntax::Keyword)), (4..5, Paint::Color(accent))];
    diff.set_highlight_provider(Rc::new(StaticProvider(runs.clone())));
    let mut fresh = Vec::new();
    diff.highlights_for_into(0, Side::New, 1, "let x = 1;", &mut fresh);
    assert_eq!(fresh, runs);
    let cap_after_first = fresh.capacity();
    fresh.push((9..10, Paint::Kind(Syntax::Number)));
    diff.highlights_for_into(0, Side::New, 1, "let x = 1;", &mut fresh);
    assert_eq!(fresh, runs);
    assert!(fresh.capacity() >= cap_after_first);
    diff.highlights_for_into(0, Side::New, 0, "let x = 1;", &mut fresh);
    assert!(fresh.is_empty());

    // Re-entrant custom provider calling code_spans while the outer TLS scratch is borrowed must
    // fall back to a local scratch without panicking and return bit-identical spans for both calls.
    let mut inner = DiffState::new(vec![FileDiff::from_texts("b.rs", "y\n", "let beta = 2;\n")]);
    inner.set_highlight_provider(Rc::new(StaticProvider(vec![(4..8, Paint::Color(Color::WHITE))])));
    let inner_changes = [0..3];
    let inner_cell = DiffCell {
        kind: LineKind::Added,
        old: None,
        new: Some(1),
        text: "let beta = 2;",
        changes: &inner_changes,
        no_newline: false,
    };
    let expected_inner = unpack(
        code_spans(&look, &inner, 0, &inner_cell, Side::New, 1, Vec::new(), look.add.line).2,
    );

    struct ReentrantProvider {
        reentered: Cell<bool>,
        inner: DiffState,
        inner_out: RefCell<Vec<(u32, u32, Option<Color>, Option<Color>)>>,
        accent: Color,
    }
    impl DiffHighlightProvider for ReentrantProvider {
        fn line_version(&self, _file: usize, _at: LineRef) -> u64 {
            1
        }
        fn line_highlights(&self, _file: usize, _at: LineRef, _text: &str) -> ProvidedHighlights {
            if !self.reentered.get() {
                self.reentered.set(true);
                let inner_kit = Kit::neutral(true);
                let inner_look = Look::new(&inner_kit, LookSpec::default());
                let changes = [0..3];
                let cell = DiffCell {
                    kind: LineKind::Added,
                    old: None,
                    new: Some(1),
                    text: "let beta = 2;",
                    changes: &changes,
                    no_newline: false,
                };
                let (_, _, spans, _, _) =
                    code_spans(&inner_look, &self.inner, 0, &cell, Side::New, 1, Vec::new(), inner_look.add.line);
                *self.inner_out.borrow_mut() = spans.into_iter().map(|s| (s.start, s.end, s.color, s.bg)).collect();
            }
            ProvidedHighlights { runs: vec![(0..3, Paint::Color(self.accent))], pending: false }
        }
    }

    let provider = Rc::new(ReentrantProvider {
        reentered: Cell::new(false),
        inner,
        inner_out: RefCell::new(Vec::new()),
        accent,
    });
    let mut outer = DiffState::new(vec![FileDiff::from_texts("a.rs", "x\n", "let alpha = 1;\n")]);
    outer.set_highlight_provider(Rc::clone(&provider) as Rc<dyn DiffHighlightProvider>);
    let outer_changes = [4..9];
    let outer_cell = DiffCell {
        kind: LineKind::Added,
        old: None,
        new: Some(1),
        text: "let alpha = 1;",
        changes: &outer_changes,
        no_newline: false,
    };
    let (_, _, outer_spans, _, _) =
        code_spans(&look, &outer, 0, &outer_cell, Side::New, 1, Vec::new(), look.add.line);
    assert!(provider.reentered.get());
    assert_eq!(*provider.inner_out.borrow(), expected_inner);

    let mut plain_outer = DiffState::new(vec![FileDiff::from_texts("a.rs", "x\n", "let alpha = 1;\n")]);
    plain_outer.set_highlight_provider(Rc::new(StaticProvider(vec![(0..3, Paint::Color(accent))])));
    let (_, _, expected_outer, _, _) =
        code_spans(&look, &plain_outer, 0, &outer_cell, Side::New, 1, Vec::new(), look.add.line);
    assert_eq!(unpack(outer_spans), unpack(expected_outer));
}

#[test]
fn code_spans_reuses_bounds_and_releases_scratch_buffers() {
    use std::rc::Rc;

    use rune::{Cx, Env, Runtime, col};

    use super::super::Cell as DiffCell;
    use super::super::rows::code_spans;
    use crate::diff::{
        DiffHighlightProvider, DiffState, FileDiff, LineKind, LineRef, ProvidedHighlights, Side,
    };
    use crate::syntax::Paint;

    struct VecProvider(Vec<Highlight>);
    impl DiffHighlightProvider for VecProvider {
        fn line_version(&self, _file: usize, _at: LineRef) -> u64 {
            1
        }
        fn line_highlights(&self, _file: usize, _at: LineRef, _text: &str) -> ProvidedHighlights {
            ProvidedHighlights { runs: self.0.clone(), pending: false }
        }
    }

    let big_line = "a".repeat(2_048);
    let big_changes: Vec<Range<usize>> = (0..700).map(|i| i * 2..i * 2 + 1).collect();
    let big_runs: Vec<Highlight> = (0..700).map(|i| (i * 2..i * 2 + 1, Paint::Color(Color::WHITE))).collect();
    let mut big_diff = DiffState::new(vec![FileDiff::from_texts("big.rs", "x\n", &format!("{big_line}\n"))]);
    big_diff.set_highlight_provider(Rc::new(VecProvider(big_runs)));

    let kit = Kit::neutral(true);
    let look = Look::new(&kit, LookSpec::default());
    let big_cell = DiffCell {
        kind: LineKind::Added,
        old: None,
        new: Some(1),
        text: &big_line,
        changes: &big_changes,
        no_newline: false,
    };
    let (_, _, spans, _, _) =
        code_spans(&look, &big_diff, 0, &big_cell, Side::New, 1, Vec::new(), look.add.line);
    assert_eq!(spans.len(), 700);

    let (caps, ptrs) = CODE_SPANS_SCRATCH.with_borrow(|s| {
        assert!(s.highlights.is_empty() && s.syntax.is_empty() && s.words.is_empty());
        let caps = (s.highlights.capacity(), s.syntax.capacity(), s.words.capacity());
        assert!(caps.0 > 0 && caps.0 <= CODE_SPANS_SCRATCH_MAX_CAP, "highlights cap={}", caps.0);
        assert!(caps.1 > 0 && caps.1 <= CODE_SPANS_SCRATCH_MAX_CAP, "syntax cap={}", caps.1);
        assert!(caps.2 > 0 && caps.2 <= CODE_SPANS_SCRATCH_MAX_CAP, "words cap={}", caps.2);
        (caps, (s.highlights.as_ptr(), s.syntax.as_ptr(), s.words.as_ptr()))
    });

    // Subsequent small cell reuses the exact pooled buffers without reallocating.
    let small_changes = [0..3];
    let mut small_diff = DiffState::new(vec![FileDiff::from_texts("s.rs", "x\n", "let a = 1;\n")]);
    small_diff.set_highlight_provider(Rc::new(VecProvider(vec![(0..3, Paint::Color(Color::WHITE))])));
    let small_cell = DiffCell {
        kind: LineKind::Added,
        old: None,
        new: Some(1),
        text: "let a = 1;",
        changes: &small_changes,
        no_newline: false,
    };
    let (_, _, small_spans, _, _) =
        code_spans(&look, &small_diff, 0, &small_cell, Side::New, 1, Vec::new(), look.add.line);
    assert_eq!(small_spans.len(), 1);
    CODE_SPANS_SCRATCH.with_borrow(|s| {
        assert!(s.highlights.is_empty() && s.syntax.is_empty() && s.words.is_empty());
        assert_eq!((s.highlights.capacity(), s.syntax.capacity(), s.words.capacity()), caps);
        assert_eq!((s.highlights.as_ptr(), s.syntax.as_ptr(), s.words.as_ptr()), ptrs);
    });

    let assert_released = |ctx: &str| {
        CODE_SPANS_SCRATCH.with_borrow(|s| {
            assert_eq!(s.highlights.capacity(), 0, "{ctx}: highlights");
            assert_eq!(s.syntax.capacity(), 0, "{ctx}: syntax");
            assert_eq!(s.words.capacity(), 0, "{ctx}: words");
        });
    };

    clear_code_spans_scratch();
    assert_released("direct clear");

    // Verify both registered thread hooks: resting one runtime while a sibling stays active runs
    // thread trim hooks; resting the final runtime runs thread rest hooks.
    let mut rt_a = Runtime::new((), |_: &(), _: &mut Cx<()>| col(), (100.0, 100.0), Env::new(true, 1.0));
    let mut rt_b = Runtime::new((), |_: &(), _: &mut Cx<()>| col(), (100.0, 100.0), Env::new(true, 1.0));
    rt_a.frame(0.0);
    rt_b.frame(0.0);

    let _ = code_spans(&look, &small_diff, 0, &small_cell, Side::New, 1, Vec::new(), look.add.line);
    CODE_SPANS_SCRATCH.with_borrow(|s| {
        assert!(s.highlights.capacity() > 0 && s.syntax.capacity() > 0 && s.words.capacity() > 0);
    });
    rt_b.rest();
    assert_released("thread trim hook");

    let _ = code_spans(&look, &small_diff, 0, &small_cell, Side::New, 1, Vec::new(), look.add.line);
    CODE_SPANS_SCRATCH.with_borrow(|s| {
        assert!(s.highlights.capacity() > 0 && s.syntax.capacity() > 0 && s.words.capacity() > 0);
    });
    rt_a.rest();
    assert_released("thread rest hook");
}
