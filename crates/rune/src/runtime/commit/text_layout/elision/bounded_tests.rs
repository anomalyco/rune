use super::*;

#[test]
fn hard_break_prefix_end_stops_after_max_lines_breaks_including_crlf_and_unicode() {
    let lf = "line0\nline1\nline2\nline3\nline4";
    assert_eq!(hard_break_prefix_end(lf, 3, lf.len()), Some("line0\nline1\nline2\nl".len()));
    assert_eq!(hard_break_prefix_end("only\ntwo", 3, 100), None);
    assert_eq!(hard_break_prefix_end("a\nb\nc\n", 3, 100), None);

    let crlf = "a\r\nb\r\nc\r\n\r\nrest";
    // Break 3 ends right before the fourth CRLF; advancing one grapheme keeps `\r\n` whole.
    assert_eq!(hard_break_prefix_end(crlf, 3, crlf.len()), Some("a\r\nb\r\nc\r\n\r\n".len()));

    let combining = "a\nb\nc\ne\u{0301}rest";
    assert_eq!(hard_break_prefix_end(combining, 3, combining.len()), Some("a\nb\nc\ne\u{0301}".len()));

    let ls = "a\u{2028}b\u{2028}c\u{2028}d";
    assert_eq!(hard_break_prefix_end(ls, 3, ls.len()), Some(ls.len()));
}

#[test]
fn hard_break_suffix_start_stops_after_trailing_breaks() {
    let text = "a\nb\nc\nd\ne";
    // With lines = 2, scanning backwards crosses \n before e (1), before d (2), before c (3 > 2).
    assert_eq!(hard_break_suffix_start(text, 2, 0), Some("a\nb\n".len()));
    assert_eq!(hard_break_suffix_start("one\ntwo", 3, 0), None);

    let crlf = "a\r\nb\r\nc\r\nd\r\ne";
    assert_eq!(hard_break_suffix_start(crlf, 2, 0), Some("a\r\nb\r\n".len()));
}

#[test]
fn grapheme_boundary_snapping_never_splits_combining_zwj_flags_or_crlf() {
    let s = "e\u{0301} 👩‍👩‍👧‍👦 🇯🇵 a\r\nb";
    let fam_start = s.find("👩‍👩‍👧‍👦").unwrap();
    let fam_end = fam_start + "👩‍👩‍👧‍👦".len();
    let flag_start = s.find("🇯🇵").unwrap();
    let flag_end = flag_start + "🇯🇵".len();
    let cr_pos = s.find('\r').unwrap();

    // Combining mark after 'e' (byte 1 is between 'e' and '\u{0301}').
    assert_eq!(ceil_grapheme_boundary(s, 1), "e\u{0301}".len());
    assert_eq!(floor_grapheme_boundary(s, 1), 0);

    // Interior of ZWJ family emoji.
    for mid in (fam_start + 1)..fam_end {
        assert_eq!(ceil_grapheme_boundary(s, mid), fam_end, "ceil mid={mid}");
        assert_eq!(floor_grapheme_boundary(s, mid), fam_start, "floor mid={mid}");
    }

    // Interior of regional indicator flag pair.
    for mid in (flag_start + 1)..flag_end {
        assert_eq!(ceil_grapheme_boundary(s, mid), flag_end, "ceil flag mid={mid}");
        assert_eq!(floor_grapheme_boundary(s, mid), flag_start, "floor flag mid={mid}");
    }

    // CRLF pair.
    assert_eq!(ceil_grapheme_boundary(s, cr_pos + 1), cr_pos + 2);
    assert_eq!(floor_grapheme_boundary(s, cr_pos + 1), cr_pos);
}

#[test]
fn snap_prefix_and_suffix_keep_no_wrap_ranges_whole() {
    let s = "alpha superlongtoken omega";
    let tok_start = s.find("superlongtoken").unwrap();
    let tok_end = tok_start + "superlongtoken".len();
    let mut spec = TextSpec::new(s.into());
    spec.cold.no_wrap_ranges.push((tok_start as u32, tok_end as u32));

    assert_eq!(snap_prefix_end(s, tok_start + 5, &spec), tok_end);
    assert_eq!(snap_suffix_start(s, tok_start + 5, &spec), tok_start);
}

#[test]
fn find_tail_grapheme_offset_stays_bounded_on_huge_string() {
    let mut huge = "a".repeat(256 * 1024);
    huge.push_str("👩‍👩‍👧‍👦_e\u{0301}.xlsx");
    let spec = TextSpec::new(huge.as_str().into());

    reset_clamp_probe_stats();
    // Last 8 graphemes: `👩‍👩‍👧‍👦`, `_`, `e\u{0301}`, `.`, `x`, `l`, `s`, `x`.
    let off = find_tail_grapheme_offset(&huge, 8, &spec, &[]).expect("offset found");
    assert_eq!(&huge[off..], "👩‍👩‍👧‍👦_e\u{0301}.xlsx");
    let (_, max_cut_bytes) = clamp_probe_stats();
    assert!(
        max_cut_bytes < 1024,
        "tail offset lookup must segment only a tiny suffix, saw {max_cut_bytes} bytes"
    );

    assert_eq!(find_tail_grapheme_offset("abc", 3, &spec, &[]), None);
    assert_eq!(find_tail_grapheme_offset("abc", 10, &spec, &[]), None);
}

#[test]
fn unbreakable_tail_detects_ascii_identifiers_and_rejects_breaks() {
    assert!(is_unbreakable_tail("abc123", "def_456", false));
    assert!(!is_unbreakable_tail("abc123", "def_456", true));
    assert!(!is_unbreakable_tail("abc ", "def", false));
    assert!(!is_unbreakable_tail("abc", "def ghi", false));
    assert!(!is_unbreakable_tail("abc", "def-ghi", false));
    assert!(!is_unbreakable_tail("abc", "漢字", false));
}

#[test]
fn fixed_tail_middle_elision_terminates_on_whitespace_after_max_lines_newline() {
    use crate::runtime::{Cx, Env, Runtime};
    use crate::{El, MiddleTruncate, TextStyle, col, text};

    let tail = "final_budget_v3.xlsx";
    let huge = format!("line0\nline1\n   {}{tail}", "padding ".repeat(600));
    let ref_s = format!("line0\nline1\n   padding padding {tail}");
    let run = |content: String| {
        fn view(s: &String, _: &mut Cx<String>) -> El {
            let st = TextStyle::new(13.0, 400.0).lh(16.0);
            col().w_full().child(
                text(s.as_str())
                    .key("t")
                    .w(360.0)
                    .font(st)
                    .max_lines(2)
                    .elide_middle_with(MiddleTruncate::tail(20).ellipsis("...")),
            )
        }
        reset_clamp_probe_stats();
        let mut rt = Runtime::new(content, view, (400.0, 400.0), Env::new(true, 2.0));
        rt.frame(0.0);
        let stats = clamp_probe_stats();
        let n = rt.tree.iter_nodes().find(|n| n.key.as_deref() == Some("t")).unwrap();
        let e = n.elided.expect("fixed-tail middle elision");
        let spec = n.text().unwrap();
        let lines = n.text_layout().and_then(crate::text::TextLayout::single).unwrap().len();
        (e.drawn_text(spec, spec.content_str()), lines, stats)
    };

    let (h_shown, h_lines, (h_lay, h_cut)) = run(huge);
    let (r_shown, r_lines, _) = run(ref_s);
    assert_eq!(h_shown, r_shown, "bounded fixed-tail middle elision must match full layout");
    assert_eq!(h_shown, format!("line0\nline1...{tail}"));
    assert_eq!((h_lines, r_lines), (2, 2));
    assert!(
        h_lay < 1024 && h_cut < 1024,
        "whitespace after max_lines newline must terminate immediately (lay={h_lay}B cut={h_cut}B)"
    );
}

#[test]
fn custom_fixed_tail_middle_elision_terminates_on_whitespace_after_max_lines_newline() {
    use std::cell::Cell;
    use std::rc::Rc;

    use crate::runtime::{Cx, Env, Runtime};
    use crate::text::{
        FontConfig, LineEnd, MeasuredLine, MeasuredText, TextLayout, TextMeasureRequest,
        TextMeasurer, TextSystem,
    };
    use crate::{El, MiddleTruncate, TextStyle, col, text};

    struct NewlineMeasurer(Rc<Cell<usize>>);

    impl TextMeasurer for NewlineMeasurer {
        fn layout(&self, req: &TextMeasureRequest<'_>) -> Option<MeasuredText> {
            let n = self.0.get() + 1;
            assert!(n < 128, "custom middle-elision probe loop did not terminate");
            self.0.set(n);
            let s = req.display;
            let mut lines = Vec::new();
            let mut start = 0usize;
            let mut top = 0.0f32;
            for (i, b) in s.bytes().enumerate() {
                if b == b'\n' {
                    let adv = (s[start..i].chars().count() as f32) * 8.0;
                    lines.push(MeasuredLine {
                        bytes: start..i,
                        end: LineEnd::HardBreak,
                        top,
                        height: 16.0,
                        baseline: top + 12.0,
                        advance: adv,
                        full_advance: adv,
                        clusters: Vec::new(),
                        carets: Vec::new(),
                    });
                    top += 16.0;
                    start = i + 1;
                }
            }
            let adv = (s[start..].chars().count() as f32) * 8.0;
            lines.push(MeasuredLine {
                bytes: start..s.len(),
                end: LineEnd::EndOfText,
                top,
                height: 16.0,
                baseline: top + 12.0,
                advance: adv,
                full_advance: adv,
                clusters: Vec::new(),
                carets: Vec::new(),
            });
            Some(MeasuredText { lines })
        }
    }

    fn view(s: &String, _: &mut Cx<String>) -> El {
        let st = TextStyle::new(13.0, 400.0).lh(16.0);
        col().w_full().child(
            text(s.as_str())
                .key("t")
                .w(360.0)
                .font(st)
                .max_lines(2)
                .elide_middle_with(MiddleTruncate::tail(20).ellipsis("...")),
        )
    }

    let tail = "final_budget_v3.xlsx";
    let huge = format!("line0\nline1\n   {}{tail}", "padding ".repeat(600));
    let calls = Rc::new(Cell::new(0));
    let ts = TextSystem::with_config(
        FontConfig::new().measurer(Rc::new(NewlineMeasurer(Rc::clone(&calls)))),
    );
    let mut rt = Runtime::with_text(huge, view, (400.0, 400.0), Env::new(true, 1.0), ts);
    rt.frame(0.0);

    let n = rt.tree.iter_nodes().find(|n| n.key.as_deref() == Some("t")).unwrap();
    let e = n.elided.expect("custom fixed-tail middle elision");
    let spec = n.text().unwrap();
    let line_count = n.text_layout().and_then(TextLayout::custom).unwrap().lines.len();
    assert_eq!(e.drawn_text(spec, spec.content_str()), format!("line0\nline1...{tail}"));
    assert_eq!(line_count, 2);
    assert!(calls.get() > 0);
}
