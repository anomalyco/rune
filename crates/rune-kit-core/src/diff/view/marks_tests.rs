#![allow(clippy::reversed_empty_ranges)]

use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;

use rune::color::hex;
use rune::{Color, Cx, El, Env, Runtime, Span, TextHighlight, col, el, oklch, oklcha};

use super::super::spans::tabbed;
use super::*;
use crate::Kit;
use crate::diff::{Annotation, DiffMode, DiffState, DiffView, FileDiff, LineRef, Mark, Side, parse};

type MarksMap = HashMap<(usize, LineRef), Vec<(Range<usize>, Mark)>>;

fn approx_color(a: [f32; 4], b: [f32; 4]) -> bool {
    (0..4).all(|i| (a[i] - b[i]).abs() < 1e-3)
}

fn rect_instances_with_fill<S: 'static>(rt: &Runtime<S>, color: Color) -> Vec<&rune::render::Instance> {
    let want = color.premul(1.0);
    rt.instances
        .iter()
        .filter(|i| i.params[1] == rune::render::KIND_RECT && approx_color(i.fill, want))
        .collect()
}

fn run_frames<S: 'static>(rt: &mut Runtime<S>, count: usize) {
    rt.frame(0.0);
    for _ in 0..count {
        rt.frame(1.0 / 60.0);
    }
}

#[test]
fn clamp_char_range_handles_empty_inverted_oob_and_multibyte_utf8() {
    assert_eq!(clamp_char_range("", 0..0), None);
    assert_eq!(clamp_char_range("", 0..5), None);

    // ASCII: empty, inverted, oob, trailing clamp.
    assert_eq!(clamp_char_range("hello", 2..2), None);
    assert_eq!(clamp_char_range("hello", 4..2), None);
    assert_eq!(clamp_char_range("hello", 5..8), None);
    assert_eq!(clamp_char_range("hello", 99..200), None);
    assert_eq!(clamp_char_range("hello", 2..100), Some(2..5));
    assert_eq!(clamp_char_range("hello", 0..usize::MAX), Some(0..5));
    assert_eq!(clamp_char_range("hello", 1..4), Some(1..4));

    // Multi-byte UTF-8: 'a' (0..1), 'é' (1..3), '🚀' (3..7), 'z' (7..8).
    let s = "aé🚀z";
    assert_eq!(s.len(), 8);
    // Empty range even inside a multi-byte char is dropped.
    assert_eq!(clamp_char_range(s, 2..2), None);
    assert_eq!(clamp_char_range(s, 5..5), None);
    assert_eq!(clamp_char_range(s, 6..4), None);
    // Partial bytes expand to enclosing char boundaries.
    assert_eq!(clamp_char_range(s, 1..2), Some(1..3));
    assert_eq!(clamp_char_range(s, 2..3), Some(1..3));
    assert_eq!(clamp_char_range(s, 4..6), Some(3..7));
    assert_eq!(clamp_char_range(s, 2..5), Some(1..7));
    assert_eq!(clamp_char_range(s, 5..99), Some(3..8));
    assert_eq!(clamp_char_range(s, 8..10), None);

    // 3-byte CJK characters: each 3 bytes (0..3, 3..6, 6..9).
    let cjk = "日本語";
    assert_eq!(clamp_char_range(cjk, 1..2), Some(0..3));
    assert_eq!(clamp_char_range(cjk, 2..4), Some(0..6));
    assert_eq!(clamp_char_range(cjk, 4..8), Some(3..9));
}

#[test]
fn tabbed_maps_highlights_across_tabs_wrap_breaks_utf8_and_preserves_paint() {
    let bg = oklcha(0.85, 0.14, 85.0, 0.4);
    let fg = Color::WHITE;
    let ring = oklch(0.7, 0.16, 70.0);
    let styled = |r: Range<usize>| {
        TextHighlight::new(r, bg)
            .color(fg)
            .ring(ring, 1.5)
            .pad(2.0)
            .radius(3.0)
            .vpad(0.5)
            .key("k")
    };

    // Plain line without tabs or wrap breaks still clamps, snaps UTF-8, drops invalid, keeps metadata.
    let raw = "aé🚀z";
    let (shown, _, hl, pads) = tabbed(
        raw,
        Vec::new(),
        vec![
            styled(2..5),
            TextHighlight::new(3..3, bg),
            TextHighlight::new(6..2, bg),
            TextHighlight::new(20..30, bg),
            TextHighlight::new(7..99, bg),
        ],
        false,
    );
    assert_eq!(shown, raw);
    assert!(pads.is_empty());
    assert_eq!(hl.len(), 2);
    assert_eq!(&shown[hl[0].range()], "é🚀");
    assert_eq!(hl[0].bg, bg);
    assert_eq!(hl[0].fg, Some(fg));
    assert_eq!(hl[0].ring, Some((ring, 1.5)));
    assert_eq!(hl[0].pad, 2.0);
    assert_eq!(hl[0].radius, 3.0);
    assert_eq!(hl[0].vpad, 0.5);
    assert_eq!(hl[0].key.as_deref(), Some("k"));
    assert_eq!(&shown[hl[1].range()], "z");

    // Tab expansion: "a\tb\t\tc" -> "a\t  b\t  \t   c".
    let tab_raw = "a\tb\t\tc";
    let (shown, spans, hl, _) = tabbed(
        tab_raw,
        vec![Span::new(2, 3)],
        vec![
            TextHighlight::new(0..1, bg), // "a"
            TextHighlight::new(1..2, bg), // "\t" -> full 4-col visual tab "\t  "
            TextHighlight::new(2..3, bg), // "b"
            TextHighlight::new(5..6, bg), // "c"
            TextHighlight::new(1..3, bg), // "\tb" -> "\t  b"
            TextHighlight::new(5..99, bg), // clamped "c"
            TextHighlight::new(99..120, bg), // dropped
        ],
        false,
    );
    assert_eq!(shown, "a\t  b\t  \t   c");
    assert_eq!(&shown[spans[0].start as usize..spans[0].end as usize], "b");
    let slices: Vec<&str> = hl.iter().map(|h| &shown[h.range()]).collect();
    assert_eq!(slices, vec!["a", "\t  ", "b", "c", "\t  b", "c"]);

    // Multi-byte UTF-8 mixed with tabs: 'é' (0..2), '\t' (2..3), '🚀' (3..7).
    let utf8_tab = "é\t🚀";
    let (shown, _, hl, _) = tabbed(
        utf8_tab,
        Vec::new(),
        vec![
            TextHighlight::new(1..2, bg), // partial 'é' -> "é"
            TextHighlight::new(2..3, bg), // '\t' (col 1 -> pad 2 spaces) -> "\t  "
            TextHighlight::new(4..6, bg), // partial '🚀' -> "🚀"
        ],
        false,
    );
    assert_eq!(shown, "é\t  🚀");
    let slices: Vec<&str> = hl.iter().map(|h| &shown[h.range()]).collect();
    assert_eq!(slices, vec!["é", "\t  ", "🚀"]);

    // Wrapped zero-width spaces: "a\t.b" -> "a\t  .\u{200B}b".
    // Trailing ZWSP at range end is excluded; tab pad at range end is included.
    let mix = "a\t.b";
    let (shown, _, hl, _) = tabbed(
        mix,
        Vec::new(),
        vec![
            TextHighlight::new(1..2, bg), // "\t" -> "\t  "
            TextHighlight::new(2..3, bg), // "." -> "." (no trailing ZWSP)
            TextHighlight::new(3..4, bg), // "b" -> "b" (after ZWSP)
            TextHighlight::new(1..3, bg), // "\t." -> "\t  ." (no trailing ZWSP)
            TextHighlight::new(2..4, bg), // ".b" -> ".\u{200B}b" (crosses ZWSP)
        ],
        true,
    );
    assert_eq!(shown, "a\t  .\u{200B}b");
    for h in &hl {
        let r = h.range();
        assert!(r.start < r.end && r.end <= shown.len());
        assert!(shown.is_char_boundary(r.start) && shown.is_char_boundary(r.end));
    }
    let slices: Vec<&str> = hl.iter().map(|h| &shown[h.range()]).collect();
    assert_eq!(slices, vec!["\t  ", ".", "b", "\t  .", ".\u{200B}b"]);
}

#[test]
fn row_highlights_version_hashes_sides_fields_and_normalizes_floats() {
    let empty = RowHighlights::default();
    assert_eq!(empty.version(), 0);

    let bg = oklcha(0.85, 0.14, 85.0, 0.4);
    let base = TextHighlight::new(1..4, bg);
    let on_new = RowHighlights { old: Vec::new(), new: vec![base.clone()] };
    let on_old = RowHighlights { old: vec![base.clone()], new: Vec::new() };
    assert_ne!(on_new.version(), 0);
    assert_ne!(on_new.version(), on_old.version());
    assert_eq!(on_new.version(), RowHighlights { old: Vec::new(), new: vec![base.clone()] }.version());

    let diff_range = RowHighlights { old: Vec::new(), new: vec![TextHighlight::new(1..5, bg)] };
    let diff_bg = RowHighlights { old: Vec::new(), new: vec![TextHighlight::new(1..4, Color::WHITE)] };
    let diff_fg = RowHighlights { old: Vec::new(), new: vec![base.clone().color(Color::BLACK)] };
    let diff_ring = RowHighlights { old: Vec::new(), new: vec![base.clone().ring(Color::WHITE, 1.0)] };
    let diff_pad = RowHighlights { old: Vec::new(), new: vec![base.clone().pad(3.0)] };
    let diff_radius = RowHighlights { old: Vec::new(), new: vec![base.clone().radius(0.0)] };
    let diff_vpad = RowHighlights { old: Vec::new(), new: vec![base.clone().vpad(2.5)] };
    let diff_key = RowHighlights { old: Vec::new(), new: vec![base.clone().key("m1")] };

    for other in [diff_range, diff_bg, diff_fg, diff_ring, diff_pad, diff_radius, diff_vpad, diff_key] {
        assert_ne!(on_new.version(), other.version());
    }

    let pos_zero = RowHighlights { old: Vec::new(), new: vec![base.clone().pad(0.0)] };
    let neg_zero = RowHighlights { old: Vec::new(), new: vec![base.clone().pad(-0.0)] };
    assert_eq!(pos_zero.version(), neg_zero.version());

    let nan_a = f32::from_bits(0x7fc0_0001);
    let nan_b = f32::from_bits(0x7fc0_0002);
    let hl_nan_a = RowHighlights { old: Vec::new(), new: vec![base.clone().pad(nan_a)] };
    let hl_nan_b = RowHighlights { old: Vec::new(), new: vec![base.pad(nan_b)] };
    assert_eq!(hl_nan_a.version(), hl_nan_b.version());
}

#[test]
fn file_diff_and_state_line_text_cover_whole_texts_folded_lines_and_parsed_patches() {
    let old = (1..=12).map(|i| format!("line {i}")).collect::<Vec<_>>().join("\n") + "\n";
    let new = (1..=12)
        .map(|i| if i == 11 { "changed 11".to_owned() } else { format!("line {i}") })
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    let file = FileDiff::from_texts("a.txt", &old, &new);
    // Line 1 is folded outside the hunk (default context 3 around line 11).
    assert_eq!(file.line_text(LineRef::new(Side::Old, 1)), Some("line 1"));
    assert_eq!(file.line_text(LineRef::new(Side::New, 1)), Some("line 1"));
    assert_eq!(file.line_text(LineRef::new(Side::Old, 11)), Some("line 11"));
    assert_eq!(file.line_text(LineRef::new(Side::New, 11)), Some("changed 11"));
    assert_eq!(file.line_text(LineRef::new(Side::Old, 0)), None);
    assert_eq!(file.line_text(LineRef::new(Side::New, 13)), None);

    let added = FileDiff::from_texts("new.txt", "", "only new\n");
    assert_eq!(added.line_text(LineRef::new(Side::Old, 1)), None);
    assert_eq!(added.line_text(LineRef::new(Side::New, 1)), Some("only new"));

    let patch = "\
--- a/p.rs
+++ b/p.rs
@@ -10,3 +10,3 @@
 ctx ten
-old eleven
+new eleven
 ctx twelve
";
    let parsed = parse(patch);
    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed[0].line_text(LineRef::new(Side::Old, 10)), Some("ctx ten"));
    assert_eq!(parsed[0].line_text(LineRef::new(Side::New, 10)), Some("ctx ten"));
    assert_eq!(parsed[0].line_text(LineRef::new(Side::Old, 11)), Some("old eleven"));
    assert_eq!(parsed[0].line_text(LineRef::new(Side::New, 11)), Some("new eleven"));
    assert_eq!(parsed[0].line_text(LineRef::new(Side::Old, 1)), None);
    assert_eq!(parsed[0].line_text(LineRef::new(Side::New, 0)), None);

    let st = DiffState::new(vec![file, parsed[0].clone()]);
    assert_eq!(st.line_text(0, LineRef::new(Side::New, 1)), Some("line 1"));
    assert_eq!(st.line_text(0, LineRef::new(Side::New, 11)), Some("changed 11"));
    assert_eq!(st.line_text(1, LineRef::new(Side::Old, 11)), Some("old eleven"));
    assert_eq!(st.line_text(1, LineRef::new(Side::New, 11)), Some("new eleven"));
    assert_eq!(st.line_text(2, LineRef::new(Side::New, 1)), None);
    assert_eq!(st.line_text(1, LineRef::new(Side::Old, 0)), None);
}

#[test]
fn rendered_unified_marks_match_kit_palette_update_via_memo_and_leave_selection_alone() {
    struct App {
        diff: DiffState,
        dark: bool,
        warn_override: Option<Color>,
        enable_marks: bool,
        marks: MarksMap,
        select_calls: usize,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut k = Kit::neutral(s.dark);
        if let Some(w) = s.warn_override {
            k.c.warning.icon = w;
        }
        let mut dv = DiffView::new(|a: &App| &a.diff, |a: &mut App| &mut a.diff)
            .on_select(|a: &mut App, _, _| a.select_calls += 1);
        if s.enable_marks {
            dv = dv.marks(|a: &App, file, at| a.marks.get(&(file, at)).cloned().unwrap_or_default());
        }
        col().w_full().h_full().child(dv.build(s, &k))
    }

    for dark in [false, true] {
        let k = Kit::neutral(dark);
        let colors = k.find_highlight_colors();
        let files = vec![FileDiff::from_texts(
            "src/lib.rs",
            "let alpha = 1;\nlet old_alpha = 2;\n",
            "let alpha = 1;\nlet new_alpha = 2;\n",
        )];
        let mut rt = Runtime::new(
            App {
                diff: DiffState::new(files),
                dark,
                warn_override: None,
                enable_marks: false,
                marks: HashMap::new(),
                select_calls: 0,
            },
            view,
            (640.0, 260.0),
            Env::new(dark, 1.0),
        );
        rt.set_srgb_blend(false);
        run_frames(&mut rt, 10);

        // No hook set: zero find-highlight quads emitted.
        assert!(rect_instances_with_fill(&rt, colors.bg).is_empty(), "dark={dark}");
        assert!(rect_instances_with_fill(&rt, colors.current_bg).is_empty(), "dark={dark}");

        // Context line (1) given marks on BOTH Old and New -> Unified uses New only (no double paint!).
        // Removed line (Old 2) gets Match; Added line (New 2) gets Active.
        rt.state.enable_marks = true;
        rt.state.marks.insert((0, LineRef::new(Side::Old, 1)), vec![(4..9, Mark::Match)]);
        rt.state.marks.insert((0, LineRef::new(Side::New, 1)), vec![(4..9, Mark::Match)]);
        rt.state.marks.insert((0, LineRef::new(Side::Old, 2)), vec![(8..13, Mark::Match)]);
        rt.state.marks.insert((0, LineRef::new(Side::New, 2)), vec![(8..13, Mark::Active)]);
        rt.invalidate();
        run_frames(&mut rt, 10);

        let inactive = rect_instances_with_fill(&rt, colors.bg);
        let active = rect_instances_with_fill(&rt, colors.current_bg);
        assert_eq!(inactive.len(), 2, "dark={dark}: context (once) + removed = 2 inactive matches");
        assert_eq!(active.len(), 1, "dark={dark}: 1 active match on added line");
        let (ring_c, ring_w) = colors.current_ring.expect("kit active highlight has ring");
        assert!(approx_color(active[0].border, ring_c.premul(1.0)), "dark={dark}: active ring color");
        assert!((active[0].params[0] - ring_w).abs() < 1e-3, "dark={dark}: active ring width");
        assert_eq!(rt.state.diff.selection(), None);
        assert_eq!(rt.state.select_calls, 0);

        // Unified context fallback: empty range on New falls back to Old.
        rt.state.marks.insert((0, LineRef::new(Side::New, 1)), vec![(4..4, Mark::Match)]);
        rt.state.marks.insert((0, LineRef::new(Side::Old, 1)), vec![(4..9, Mark::Active)]);
        rt.state.marks.remove(&(0, LineRef::new(Side::Old, 2)));
        rt.state.marks.remove(&(0, LineRef::new(Side::New, 2)));
        rt.invalidate();
        run_frames(&mut rt, 10);
        assert_eq!(rect_instances_with_fill(&rt, colors.bg).len(), 0, "dark={dark}");
        assert_eq!(rect_instances_with_fill(&rt, colors.current_bg).len(), 1, "dark={dark}: fell back to Old(1)");

        // Dark kit warning token override changes resolved color & invalidates row memo automatically.
        if dark {
            let custom_warn = hex("#06b6d4").expect("valid hex");
            let mut custom_kit = Kit::neutral(true);
            custom_kit.c.warning.icon = custom_warn;
            let custom_colors = custom_kit.find_highlight_colors();
            rt.state.warn_override = Some(custom_warn);
            rt.invalidate();
            run_frames(&mut rt, 10);
            assert_eq!(rect_instances_with_fill(&rt, custom_colors.current_bg).len(), 1);
            assert_eq!(rect_instances_with_fill(&rt, colors.current_bg).len(), 0);
        }

        // Clearing marks removes all highlight quads.
        rt.state.warn_override = None;
        rt.state.marks.clear();
        rt.invalidate();
        run_frames(&mut rt, 10);
        assert!(rect_instances_with_fill(&rt, colors.bg).is_empty(), "dark={dark}");
        assert!(rect_instances_with_fill(&rt, colors.current_bg).is_empty(), "dark={dark}");
    }
}

#[test]
fn rendered_split_marks_target_each_pane_independently_and_respect_single_column() {
    struct App {
        diff: DiffState,
        marks: MarksMap,
        queried: Rc<RefCell<Vec<(usize, LineRef)>>>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        let q = s.queried.clone();
        col().w_full().h_full().child(
            DiffView::new(|a: &App| &a.diff, |a: &mut App| &mut a.diff)
                .marks(move |a: &App, file, at| {
                    q.borrow_mut().push((file, at));
                    a.marks.get(&(file, at)).cloned().unwrap_or_default()
                })
                .build(s, &k),
        )
    }

    let k = Kit::neutral(true);
    let colors = k.find_highlight_colors();
    let files = vec![
        FileDiff::from_texts(
            "both.rs",
            "ctx word\nold word\n",
            "ctx word\nnew word\n",
        ),
        FileDiff::from_texts("added.rs", "", "only added\n"),
    ];
    let mut diff = DiffState::new(files);
    diff.set_mode(DiffMode::Split);

    let mut marks = HashMap::new();
    // Both sides of context line 1 get Match.
    marks.insert((0, LineRef::new(Side::Old, 1)), vec![(4..8, Mark::Match)]);
    marks.insert((0, LineRef::new(Side::New, 1)), vec![(4..8, Mark::Match)]);
    // Paired line 2: Old gets Active, New gets Match.
    marks.insert((0, LineRef::new(Side::Old, 2)), vec![(0..3, Mark::Active)]);
    marks.insert((0, LineRef::new(Side::New, 2)), vec![(0..3, Mark::Match)]);
    // Single-column added file (file 1): New line 1 gets Active; bogus Old line 1 must not be queried.
    marks.insert((1, LineRef::new(Side::New, 1)), vec![(5..10, Mark::Active)]);

    let queried = Rc::new(RefCell::new(Vec::new()));
    let mut rt = Runtime::new(
        App { diff, marks, queried: queried.clone() },
        view,
        (760.0, 320.0),
        Env::new(true, 1.0),
    );
    rt.set_srgb_blend(false);
    run_frames(&mut rt, 10);

    let inactive = rect_instances_with_fill(&rt, colors.bg);
    let active = rect_instances_with_fill(&rt, colors.current_bg);
    assert_eq!(inactive.len(), 3, "old ctx + new ctx + new paired = 3 inactive highlights");
    assert_eq!(active.len(), 2, "old paired + added single-column = 2 active highlights");

    // In the two-column file, the Old(1) context mark sits strictly left of the New(1) context mark.
    let mut ctx_xs: Vec<f32> = inactive
        .iter()
        .filter(|i| (i.rect[1] - inactive[0].rect[1]).abs() < 2.0)
        .map(|i| i.rect[0])
        .collect();
    ctx_xs.sort_by(f32::total_cmp);
    assert_eq!(ctx_xs.len(), 2, "expected left & right context marks on same row");
    assert!(ctx_xs[0] + 200.0 < ctx_xs[1], "left pane x={} should be well left of right pane x={}", ctx_xs[0], ctx_xs[1]);

    // Single-column added file never queries Side::Old.
    assert!(
        !queried.borrow().iter().any(|&(f, at)| f == 1 && at.side == Side::Old),
        "single-column added file must not query Side::Old"
    );
    assert!(
        queried.borrow().iter().any(|&(f, at)| f == 1 && at == LineRef::new(Side::New, 1)),
        "single-column added file must query Side::New"
    );
}

#[test]
fn rendered_text_highlights_compose_with_marks_word_diff_tabs_utf8_and_annotations() {
    struct App {
        diff: DiffState,
        custom_bg: Color,
        custom_ring: Color,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        col().w_full().h_full().child(
            DiffView::new(|a: &App| &a.diff, |a: &mut App| &mut a.diff)
                .annotation(|_, _| el().h(12.0).w_full())
                .marks(|_, _, at| {
                    // Annotated New line 1 + invalid/partial UTF-8 ranges must not panic.
                    if at == LineRef::new(Side::New, 1) {
                        vec![
                            (0..3, Mark::Match),
                            (15..16, Mark::Active), // inside 'é' of "café"
                            (99..120, Mark::Match), // out of bounds
                            (5..2, Mark::Match),    // inverted
                            (4..4, Mark::Match),    // empty
                        ]
                    } else {
                        Vec::new()
                    }
                })
                .text_highlights(|a: &App, _, at| {
                    // Mark "new" on New line 1 (byte 8..11) vs tabbed "let" on New line 2 (byte 1..4).
                    match at {
                        LineRef { side: Side::New, line: 1 } => {
                            vec![TextHighlight::new(8..11, a.custom_bg).ring(a.custom_ring, 1.0).key("word-hit")]
                        }
                        LineRef { side: Side::New, line: 2 } => {
                            vec![TextHighlight::new(1..4, a.custom_bg).key("tabbed-hit")]
                        }
                        _ => Vec::new(),
                    }
                })
                .build(s, &k),
        )
    }

    let custom_bg = oklcha(0.72, 0.16, 210.0, 0.55);
    let custom_ring = oklch(0.80, 0.16, 210.0);

    let files = vec![FileDiff::from_texts(
        "src/demo.rs",
        "let x = old_café;\n\tlet y = old_café;\n",
        "let x = new_café;\n\tlet y = new_café;\n",
    )];
    let mut diff = DiffState::new(files);
    diff.set_annotations(vec![Annotation::new(0, LineRef::new(Side::New, 1), "note-1")]);

    let mut rt = Runtime::new(
        App { diff, custom_bg, custom_ring },
        view,
        (700.0, 320.0),
        Env::new(true, 1.0),
    );
    rt.set_srgb_blend(false);
    run_frames(&mut rt, 10);

    let k = Kit::neutral(true);
    let colors = k.find_highlight_colors();
    // Marks on the annotated row both emitted: "let" (Match) and expanded "é" (Active).
    assert_eq!(rect_instances_with_fill(&rt, colors.bg).len(), 1);
    assert_eq!(rect_instances_with_fill(&rt, colors.current_bg).len(), 1);

    // Custom text_highlights also emitted alongside marks (2 quads total).
    let custom = rect_instances_with_fill(&rt, custom_bg);
    assert_eq!(custom.len(), 2, "both custom text_highlights must paint alongside marks");

    // Highlight after leading '\t' (column 4) sits further right than "let" at column 0.
    let col0_x = rect_instances_with_fill(&rt, colors.bg)[0].rect[0];
    let tabbed_rect = custom.iter().max_by(|a, b| a.rect[1].total_cmp(&b.rect[1])).expect("tabbed rect");
    assert!(
        tabbed_rect.rect[0] > col0_x + 15.0,
        "tabbed highlight x={} must shift past 4-column tab from col0 x={}",
        tabbed_rect.rect[0],
        col0_x
    );

    // Word-diff tint on added line still rendered ("new" word background preserved).
    let add_bar = k.role_color(crate::TextRole::Added);
    let word_tint = crate::tokens::palette::tint(k.c.bg_base, add_bar, 0.32);
    assert!(
        !rect_instances_with_fill(&rt, word_tint).is_empty(),
        "word-diff inline highlight must remain intact alongside text_highlights"
    );

    // Keyed highlights are registered in the runtime for find / scroll_into_view.
    assert!(rt.find("word-hit").is_some(), "keyed highlight should be discoverable via Runtime::find");
    assert!(rt.find("tabbed-hit").is_some(), "keyed tabbed highlight should be discoverable via Runtime::find");
}
