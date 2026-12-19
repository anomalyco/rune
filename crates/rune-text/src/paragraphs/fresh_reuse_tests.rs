//! Tests for 1-slot pass-local reuse of adjacent identical plain nonempty paragraphs during fresh
//! layout passes (`anomalyco/rune#9202`).

use std::rc::Rc;

use crate::Affinity;

use super::layout::rebreak_reuse::{FreshRowReuse, without_fresh_row_reuse};
use super::*;

const INTER: &[u8] = include_bytes!("../../../rune/assets/Inter-Regular.ttf");
const PLEX: &[u8] = include_bytes!("../../../rune/assets/IBMPlexMono-Regular.ttf");

fn local_text_system() -> TextSystem {
    TextSystem::new_local(&[INTER, PLEX], ("Inter", "IBM Plex Mono"))
}

fn editor_style() -> TextStyle {
    TextStyle::new(14.0, 400.0).lh(20.0)
}

fn make_spec<'a>(
    content: &'a str,
    spans: &'a [Span],
    style: TextStyle,
    by_line: bool,
    dir: TextDir,
    pretty: bool,
) -> TextInput<'a> {
    TextInput {
        by_paragraph: true,
        by_line,
        dir,
        pretty,
        ..TextInput::plain(content, spans, style)
    }
}

fn expect_paragraphs(tl: TextLayout) -> Rc<ParagraphLayout> {
    let TextLayout::Paragraphs(pl) = tl else {
        panic!("expected ParagraphLayout");
    };
    pl
}

fn join_lines(lines: &[String], sep: &str) -> (String, Vec<(usize, usize)>) {
    let mut doc = String::new();
    let mut ranges = Vec::with_capacity(lines.len());
    for (i, line) in lines.iter().enumerate() {
        if i > 0 {
            doc.push_str(sep);
        }
        let s = doc.len();
        doc.push_str(line);
        ranges.push((s, doc.len()));
    }
    (doc, ranges)
}

fn glyph_bits(l: &BrokenParagraph) -> Vec<u32> {
    let mut out = Vec::new();
    for line in l.lines() {
        for item in line.items() {
            if let crate::PositionedItem::GlyphRun(run) = item {
                out.extend(run.positioned_glyphs().flat_map(|g| [g.id, g.x.to_bits(), g.y.to_bits()]));
            }
        }
    }
    out
}

fn sample_offsets(ranges: &[(usize, usize)]) -> Vec<usize> {
    let mut out = Vec::with_capacity(ranges.len() * 2);
    for &(s, e) in ranges {
        out.push(s);
        if e > s {
            out.push(s + 1);
            out.push(e);
        }
    }
    out
}

fn assert_full_parity(
    actual: &ParagraphLayout,
    expected: &ParagraphLayout,
    samples: &[usize],
    label: &str,
) {
    assert_eq!(actual.paragraphs.len(), expected.paragraphs.len(), "{label}: paragraph count");
    assert_eq!(actual.height.to_bits(), expected.height.to_bits(), "{label}: height");
    assert_eq!(actual.width.to_bits(), expected.width.to_bits(), "{label}: width");
    assert_eq!(actual.full_width.to_bits(), expected.full_width.to_bits(), "{label}: full_width");
    for (i, (a, b)) in actual.resolved_paragraphs().zip(expected.resolved_paragraphs()).enumerate() {
        assert_eq!((a.start, a.end), (b.start, b.end), "{label}: para {i} range");
        assert_eq!(a.y.to_bits(), b.y.to_bits(), "{label}: para {i} y");
        assert_eq!(a.y_frac.to_bits(), b.y_frac.to_bits(), "{label}: para {i} y_frac");
        assert_eq!(a.height.to_bits(), b.height.to_bits(), "{label}: para {i} height");
        assert_eq!(a.widths[0].to_bits(), b.widths[0].to_bits(), "{label}: para {i} width");
        assert_eq!(a.widths[1].to_bits(), b.widths[1].to_bits(), "{label}: para {i} full_width");
        assert_eq!(a.line_offset, b.line_offset, "{label}: para {i} line_offset");
        assert_eq!(a.flow(), b.flow(), "{label}: para {i} flow");
        assert_eq!(a.key, b.key, "{label}: para {i} key");
        assert_eq!(a.raw.is_base_clean(), b.raw.is_base_clean(), "{label}: para {i} base_clean");
        assert_eq!(glyph_bits(&a.layout), glyph_bits(&b.layout), "{label}: para {i} glyphs");
    }
    let (fa, fe) = (TextFlow::Paragraphs(actual), TextFlow::Paragraphs(expected));
    for &at in samples {
        for side in [Affinity::Downstream, Affinity::Upstream] {
            let ca = fa.caret(at, side, 1.5);
            let ce = fe.caret(at, side, 1.5);
            assert_eq!(
                (ca.x0.to_bits(), ca.y0.to_bits(), ca.x1.to_bits(), ca.y1.to_bits()),
                (ce.x0.to_bits(), ce.y0.to_bits(), ce.x1.to_bits(), ce.y1.to_bits()),
                "{label}: caret at {at} ({side:?})",
            );
            let (ba, be) = (fa.line_bounds(at, side), fe.line_bounds(at, side));
            assert_eq!(
                (ba.0.to_bits(), ba.1.to_bits()),
                (be.0.to_bits(), be.1.to_bits()),
                "{label}: line_bounds at {at} ({side:?})",
            );
            assert_eq!(fa.visual_line(at, side), fe.visual_line(at, side), "{label}: visual_line at {at}");
            let ha = fa.hit(ca.x0 + 1.0, (ca.y0 + ca.y1) * 0.5);
            let he = fe.hit(ce.x0 + 1.0, (ce.y0 + ce.y1) * 0.5);
            assert_eq!((ha.index, ha.side, ha.before), (he.index, he.side, he.before), "{label}: hit at {at}");
        }
    }
}

/// Layouts `doc` with [`without_fresh_row_reuse`] active, giving an exact un-reused oracle on an
/// isolated `TextSystem`.
fn layout_oracle(
    doc: &str,
    spans: &[Span],
    style: TextStyle,
    by_line: bool,
    dir: TextDir,
    pretty: bool,
    input: bool,
    scale: f32,
    max_w: Option<f32>,
    align: Alignment,
) -> Rc<ParagraphLayout> {
    let mut ts = local_text_system();
    let oracle = without_fresh_row_reuse(|| {
        expect_paragraphs(ts.layout_text(
            &make_spec(doc, spans, style, by_line, dir, pretty),
            input,
            scale,
            max_w,
            align,
            None,
        ))
    });
    for w in oracle.paragraphs.windows(2) {
        if w[0].is_shaped() && w[1].is_shaped() && !w[0].is_blank() && !w[1].is_blank() {
            assert!(
                !Rc::ptr_eq(&w[0].layout, &w[1].layout),
                "oracle must not share adjacent nonempty layouts",
            );
        }
    }
    oracle
}

#[test]
fn fresh_adjacent_reuse_shares_rc_and_cuts_shapes_on_repeated_nonempty_rows() {
    let style = editor_style();
    let dir = TextDir::Plaintext(Some(Flow::Ltr));
    let scale = 1.25;
    let max_w = Some(400.0);
    let body = "words here. ".repeat(5);

    for (label, suffix, expect_all_shaped) in [
        ("hebrew", "\u{05E9}\u{05DC}\u{05D5}\u{05DD} end.", true),
        ("arabic", "\u{0645}\u{0631}\u{062D}\u{0628}\u{0627} end.", true),
        ("accented", "caf\u{00E9} end.", true),
        ("hyphen-ascii", "item-tag end.", false),
    ] {
        let grouped_lines: Vec<String> = (0..24).map(|i| format!("A_{:04} {body}{suffix}", i / 4)).collect();
        let cycling_lines: Vec<String> = (0..24).map(|i| format!("A_{:04} {body}{suffix}", i % 4)).collect();
        let unique_lines: Vec<String> = (0..24).map(|i| format!("A_{i:04} {body}{suffix}")).collect();

        let (g_doc, g_ranges) = join_lines(&grouped_lines, "\n");
        let (c_doc, _) = join_lines(&cycling_lines, "\n");
        let (u_doc, _) = join_lines(&unique_lines, "\n");

        let mut ts_g = local_text_system();
        let pl_g = expect_paragraphs(ts_g.layout_text(&make_spec(&g_doc, &[], style, false, dir, false), true, scale, max_w, Alignment::Start, None));
        let shaped_g = ts_g.shaped;

        let mut ts_c = local_text_system();
        let pl_c = expect_paragraphs(ts_c.layout_text(&make_spec(&c_doc, &[], style, false, dir, false), true, scale, max_w, Alignment::Start, None));
        let shaped_c = ts_c.shaped;

        let mut ts_u = local_text_system();
        let pl_u = expect_paragraphs(ts_u.layout_text(&make_spec(&u_doc, &[], style, false, dir, false), true, scale, max_w, Alignment::Start, None));
        let shaped_u = ts_u.shaped;

        assert_eq!(shaped_c, shaped_u, "{label}: non-adjacent cycling must not reuse");
        assert!(
            pl_c.paragraphs.windows(2).all(|w| !Rc::ptr_eq(&w[0].layout, &w[1].layout)),
            "{label}: cycling rows must not alias",
        );
        for p in pl_u.paragraphs.iter().filter(|p| p.is_shaped()) {
            assert_eq!(Rc::strong_count(&p.layout), 1, "{label}: unique rows keep strong_count == 1");
        }

        let resolved: Vec<_> = pl_g.resolved_paragraphs().collect();
        let mut shared_pairs = 0usize;
        for w in resolved.windows(2) {
            if w[0].raw.is_shaped()
                && w[1].raw.is_shaped()
                && g_doc[w[0].start as usize..w[0].end as usize] == g_doc[w[1].start as usize..w[1].end as usize]
            {
                assert!(Rc::ptr_eq(&w[0].layout, &w[1].layout), "{label}: adjacent identical rows must share Rc");
                shared_pairs += 1;
            }
        }
        assert!(shared_pairs > 0, "{label}: expected shared adjacent pairs");
        assert_eq!(shaped_g + shared_pairs as u32, shaped_u, "{label}: exact shape reduction");
        if expect_all_shaped {
            assert_eq!(shared_pairs, 18, "{label}: 6 groups of 4 -> 18 adjacent duplicates");
        }

        let oracle = layout_oracle(&g_doc, &[], style, false, dir, false, true, scale, max_w, Alignment::Start);
        assert_full_parity(&pl_g, &oracle, &sample_offsets(&g_ranges), label);
    }
}

#[test]
fn fresh_adjacent_reuse_parity_across_alignments_crlf_and_edit_resize() {
    let style = editor_style();
    let dir = TextDir::Plaintext(Some(Flow::Ltr));
    let scale = 1.25;
    let body = "words here. ".repeat(5);
    let lines: Vec<String> = (0..12).map(|i| format!("A_{:04} {body}caf\u{00E9} end.", i / 4)).collect();

    for align in [Alignment::Start, Alignment::Center, Alignment::End] {
        for sep in ["\n", "\r\n"] {
            let (doc, ranges) = join_lines(&lines, sep);
            let mut ts = local_text_system();
            let pl = expect_paragraphs(ts.layout_text(&make_spec(&doc, &[], style, false, dir, false), true, scale, Some(400.0), align, None));
            assert!(Rc::ptr_eq(&pl.paragraphs[0].layout, &pl.paragraphs[1].layout), "{align:?} {sep:?}: shared");
            let oracle = layout_oracle(&doc, &[], style, false, dir, false, true, scale, Some(400.0), align);
            assert_full_parity(&pl, &oracle, &sample_offsets(&ranges), &format!("{align:?} sep={}", sep.len()));
        }
    }

    // Edit one copy inside a shared group and widen/narrow while holding the original snapshot.
    let (doc, _) = join_lines(&lines, "\n");
    let mut ts = local_text_system();
    let snap = expect_paragraphs(ts.layout_text(&make_spec(&doc, &[], style, false, dir, false), true, scale, Some(400.0), Alignment::Start, None));
    let snap_h = snap.height.to_bits();
    let snap_glyphs: Vec<Vec<u32>> = snap.paragraphs.iter().map(|p| glyph_bits(&p.layout)).collect();
    assert!(Rc::ptr_eq(&snap.paragraphs[1].layout, &snap.paragraphs[2].layout));

    let mut edited_lines = lines.clone();
    edited_lines[1] = format!("A_0000 EDITED {body}caf\u{00E9} end.");
    let (edited_doc, edited_ranges) = join_lines(&edited_lines, "\n");
    let edited = expect_paragraphs(ts.layout_text(
        &make_spec(&edited_doc, &[], style, false, dir, false),
        true,
        scale,
        Some(400.0),
        Alignment::Start,
        Some(&TextLayout::Paragraphs(Rc::clone(&snap))),
    ));
    assert!(!Rc::ptr_eq(&edited.paragraphs[1].layout, &snap.paragraphs[1].layout));
    assert!(!Rc::ptr_eq(&edited.paragraphs[1].layout, &edited.paragraphs[2].layout));
    let edited_oracle = layout_oracle(&edited_doc, &[], style, false, dir, false, true, scale, Some(400.0), Alignment::Start);
    assert_full_parity(&edited, &edited_oracle, &sample_offsets(&edited_ranges), "edit-one");

    for width in [600.0, 220.0] {
        let resized = expect_paragraphs(ts.layout_text(
            &make_spec(&edited_doc, &[], style, false, dir, false),
            true,
            scale,
            Some(width),
            Alignment::Start,
            Some(&TextLayout::Paragraphs(Rc::clone(&edited))),
        ));
        let oracle = layout_oracle(&edited_doc, &[], style, false, dir, false, true, scale, Some(width), Alignment::Start);
        assert_full_parity(&resized, &oracle, &sample_offsets(&edited_ranges), &format!("resize-{width}"));
    }

    // Held snapshot stayed completely immutable.
    assert_eq!(snap.height.to_bits(), snap_h);
    assert!(Rc::ptr_eq(&snap.paragraphs[1].layout, &snap.paragraphs[2].layout));
    for (i, p) in snap.paragraphs.iter().enumerate() {
        assert_eq!(glyph_bits(&p.layout), snap_glyphs[i], "snapshot para {i} mutated");
    }
}

#[test]
fn fresh_adjacent_reuse_respects_fractional_y_exclusions_and_epoch() {
    let style = editor_style();
    let dir = TextDir::Plaintext(Some(Flow::Ltr));
    let body = "words here. ".repeat(5);
    let line = format!("A_0000 {body}caf\u{00E9} end.");
    let lines = vec![line.clone(); 6];
    let (doc, ranges) = join_lines(&lines, "\n");

    // Fractional scale (1.333x) wrapped rows: never share across non-zero y_frac, parity holds.
    let mut ts_frac = local_text_system();
    let pl_frac = expect_paragraphs(ts_frac.layout_text(&make_spec(&doc, &[], style, false, dir, false), true, 1.333, Some(220.0), Alignment::Start, None));
    assert!(pl_frac.paragraphs[0].layout.len() > 1, "expected wrapped row");
    for i in 1..pl_frac.paragraphs.len() {
        if pl_frac.paragraphs[i].layout.len() > 1 && pl_frac.paragraphs[i].y_frac != 0.0 {
            assert!(!Rc::ptr_eq(&pl_frac.paragraphs[i - 1].layout, &pl_frac.paragraphs[i].layout));
        }
    }
    let oracle_frac = layout_oracle(&doc, &[], style, false, dir, false, true, 1.333, Some(220.0), Alignment::Start);
    assert_full_parity(&pl_frac, &oracle_frac, &sample_offsets(&ranges), "frac-1.333");

    // Direct fractional-y unit check on wrapped paragraph layout.
    let mut frac_reuse = FreshRowReuse::new(true, 1);
    let p0 = &pl_frac.paragraphs[0];
    frac_reuse.record(true, 0, ranges[0].0, ranges[0].1, p0.key, p0.flow(), 1, &p0.layout, 26.5);
    assert!(frac_reuse.lookup(&pl_frac.paragraphs, &doc, &line, p0.key, p0.flow(), 1, 26.5).is_none());
    frac_reuse.record(true, 0, ranges[0].0, ranges[0].1, p0.key, p0.flow(), 1, &p0.layout, 0.0);
    assert!(frac_reuse.lookup(&pl_frac.paragraphs, &doc, &line, p0.key, p0.flow(), 1, 26.5).is_none());

    // Styled span on row 1 prevents sharing with row 0 and breaks adjacency to row 2;
    // reuse resumes on plain rows 2..3 when row 1 preserves integral y (same line height).
    let bold_spans = [Span::new(ranges[1].0, ranges[1].1).bold()];
    let mut ts_span = local_text_system();
    let pl_span = expect_paragraphs(ts_span.layout_text(&make_spec(&doc, &bold_spans, style, false, dir, false), true, 1.25, Some(400.0), Alignment::Start, None));
    assert!(!Rc::ptr_eq(&pl_span.paragraphs[0].layout, &pl_span.paragraphs[1].layout));
    assert!(!Rc::ptr_eq(&pl_span.paragraphs[1].layout, &pl_span.paragraphs[2].layout));
    assert_eq!(pl_span.paragraphs[2].y_frac, 0.0);
    assert!(Rc::ptr_eq(&pl_span.paragraphs[2].layout, &pl_span.paragraphs[3].layout));

    // A taller span (22 pt > 20 pt line height) shifts subsequent wrapped rows to fractional y,
    // so FreshRowReuse declines sharing across rows 2..3 as well while matching the oracle.
    let tall_spans = [Span::new(ranges[1].0, ranges[1].1).size(22.0)];
    let mut ts_tall = local_text_system();
    let pl_tall = expect_paragraphs(ts_tall.layout_text(&make_spec(&doc, &tall_spans, style, false, dir, false), true, 1.25, Some(400.0), Alignment::Start, None));
    assert!(!Rc::ptr_eq(&pl_tall.paragraphs[0].layout, &pl_tall.paragraphs[1].layout));
    assert!(!Rc::ptr_eq(&pl_tall.paragraphs[1].layout, &pl_tall.paragraphs[2].layout));
    if pl_tall.paragraphs[2].layout.len() > 1 && pl_tall.paragraphs[2].y_frac != 0.0 {
        assert!(!Rc::ptr_eq(&pl_tall.paragraphs[2].layout, &pl_tall.paragraphs[3].layout));
    }
    let oracle_tall = layout_oracle(&doc, &tall_spans, style, false, dir, false, true, 1.25, Some(400.0), Alignment::Start);
    assert_full_parity(&pl_tall, &oracle_tall, &sample_offsets(&ranges), "tall-span");

    // TextDir::ByteOrder disables fresh adjacent reuse.
    let mut ts_bo = local_text_system();
    let pl_bo = expect_paragraphs(ts_bo.layout_text(&make_spec(&doc, &[], style, false, TextDir::ByteOrder, false), true, 1.25, Some(400.0), Alignment::Start, None));
    assert!(pl_bo.paragraphs.windows(2).all(|w| !Rc::ptr_eq(&w[0].layout, &w[1].layout)));

    // pretty wrapping disables fresh adjacent reuse (by_line + !input + non-mono).
    let mut ts_pretty = local_text_system();
    let pl_pretty = expect_paragraphs(ts_pretty.layout_text(&make_spec(&doc, &[], style, true, dir, true), false, 1.25, Some(400.0), Alignment::Start, None));
    assert!(pl_pretty.paragraphs.windows(2).all(|w| !Rc::ptr_eq(&w[0].layout, &w[1].layout)));

    // Blank line between identical nonempty rows breaks adjacency.
    let gapped = format!("{line}\n\n{line}");
    let mut ts_gap = local_text_system();
    let pl_gap = expect_paragraphs(ts_gap.layout_text(&make_spec(&gapped, &[], style, false, dir, false), true, 1.25, Some(400.0), Alignment::Start, None));
    assert!(!Rc::ptr_eq(&pl_gap.paragraphs[0].layout, &pl_gap.paragraphs[2].layout));

    // shaped_epoch bump, byte mismatch, flow mismatch, and begin_row failure clear/reject reuse.
    let single = "A_0000 caf\u{00E9} end.";
    let single_doc = format!("{single}\n{single}");
    let mut ts_ep = local_text_system();
    let pl_ep = expect_paragraphs(ts_ep.layout_text(&make_spec(&single_doc, &[], style, false, dir, false), true, 1.25, Some(600.0), Alignment::Start, None));
    let ep0 = &pl_ep.paragraphs[0];
    let mut reuse = FreshRowReuse::new(true, 10);
    reuse.record(true, 0, 0, single.len(), ep0.key, ep0.flow(), 10, &ep0.layout, 0.0);
    assert!(reuse.lookup(&pl_ep.paragraphs, &single_doc, single, ep0.key, ep0.flow(), 10, 25.0).is_some());
    assert!(reuse.lookup(&pl_ep.paragraphs, &single_doc, single, ep0.key, ep0.flow(), 11, 25.0).is_none());
    let same_len_diff = "A_0000 diffe end.";
    assert_eq!(same_len_diff.len(), single.len());
    assert!(reuse.lookup(&pl_ep.paragraphs, &single_doc, same_len_diff, ep0.key, ep0.flow(), 10, 25.0).is_none());
    assert!(reuse.lookup(&pl_ep.paragraphs, &single_doc, single, ep0.key, Flow::Rtl, 10, 25.0).is_none());
    assert!(!reuse.begin_row(false, || true));
    assert!(reuse.lookup(&pl_ep.paragraphs, &single_doc, single, ep0.key, ep0.flow(), 10, 25.0).is_none());
    reuse.record(true, 0, 0, single.len(), ep0.key, ep0.flow(), 11, &ep0.layout, 0.0);
    assert!(reuse.lookup(&pl_ep.paragraphs, &single_doc, single, ep0.key, ep0.flow(), 10, 25.0).is_none());
}

#[test]
fn incremental_paste_reuses_adjacent_repeated_rows_and_matches_oracle() {
    let style = editor_style();
    let dir = TextDir::Plaintext(Some(Flow::Ltr));
    let base_lines: Vec<String> = ["keep before", "tail to keep", "and after"].into_iter().map(str::to_owned).collect();

    // 80 rows = 79 newlines (> CLASSIFIED_SPLICE_MAX_NEWLINES = 64), so `try_splice_paragraphs`
    // returns `Fallback` and every assertion below exercises the general `lay_out_paragraphs` path.
    // Include U+0101 (outside Latin-1) so rows shape eagerly rather than deferring via Latin-1.
    for (label, suffix) in [
        ("accented", "caf\u{00E9}\u{0101}, r\u{00E9}sum\u{00E9} and na\u{00EF}ve fa\u{00E7}ade for the daily log."),
        ("mixed-bidi", "caf\u{00E9}, Hebrew \u{05E9}\u{05DC}\u{05D5}\u{05DD} end."),
    ] {
        let inserted: Vec<String> = (0..80).map(|i| format!("001 row {:04} {suffix}", i / 4)).collect();
        let mut pasted_lines = vec![base_lines[0].clone()];
        pasted_lines.extend(inserted.iter().cloned());
        pasted_lines.push(base_lines[1].clone());
        pasted_lines.push(base_lines[2].clone());

        for sep in ["\n", "\r\n"] {
            let (base_doc, _) = join_lines(&base_lines, sep);
            let (pasted_doc, pasted_ranges) = join_lines(&pasted_lines, sep);
            for align in [Alignment::Start, Alignment::Center, Alignment::Right] {
                for scale in [1.0_f32, 1.25, 2.0] {
                    let mut ts = local_text_system();
                    let prev_tl = ts.layout_text(&make_spec(&base_doc, &[], style, false, dir, false), true, scale, Some(220.0), align, None);
                    let prev_pl = match &prev_tl { TextLayout::Paragraphs(p) => Rc::clone(p), _ => panic!("expected Paragraphs") };
                    let _ = ts.ascii_line_with(style, scale, false, &[]);
                    let shaped_before = ts.shaped;
                    let pasted = expect_paragraphs(ts.layout_text(&make_spec(&pasted_doc, &[], style, false, dir, false), true, scale, Some(220.0), align, Some(&prev_tl)));
                    assert!(!pasted.waiting() && pasted.paragraphs.len() == 83, "{label}: expected 83 eagerly shaped rows");
                    assert!(Rc::ptr_eq(&pasted.paragraphs[0].layout, &prev_pl.paragraphs[0].layout), "{label}: head row must be kept");
                    assert_eq!(ts.shaped - shaped_before, 20, "{label} sep={sep:?} align={align:?} scale={scale}: expected 20 shapes for 20x4 repeated rows");
                    for g in 0..20 {
                        let first = 1 + g * 4;
                        for j in 1..4 {
                            assert!(
                                Rc::ptr_eq(&pasted.paragraphs[first].layout, &pasted.paragraphs[first + j].layout),
                                "{label} sep={sep:?} align={align:?} scale={scale}: group {g} row {j} must share Rc",
                            );
                        }
                    }
                    let oracle = layout_oracle(&pasted_doc, &[], style, false, dir, false, true, scale, Some(220.0), align);
                    assert_full_parity(&pasted, &oracle, &sample_offsets(&pasted_ranges), &format!("paste-{label}-{scale}"));
                }
            }
        }

        // Fractional scale (1.333x) wrapped rows: decline sharing across non-zero y_frac while matching oracle.
        let (base_doc, _) = join_lines(&base_lines, "\n");
        let (pasted_doc, pasted_ranges) = join_lines(&pasted_lines, "\n");
        let mut ts_f = local_text_system();
        let prev_f = ts_f.layout_text(&make_spec(&base_doc, &[], style, false, dir, false), true, 1.333, Some(220.0), Alignment::Start, None);
        let pasted_f = expect_paragraphs(ts_f.layout_text(&make_spec(&pasted_doc, &[], style, false, dir, false), true, 1.333, Some(220.0), Alignment::Start, Some(&prev_f)));
        assert!(!pasted_f.waiting() && pasted_f.paragraphs.len() == 83, "{label}: expected 83 eagerly shaped rows");
        for i in 2..=80 {
            if pasted_f.paragraphs[i].layout.len() > 1 && pasted_f.paragraphs[i].y_frac != 0.0 {
                assert!(!Rc::ptr_eq(&pasted_f.paragraphs[i - 1].layout, &pasted_f.paragraphs[i].layout));
            }
        }
        let oracle_f = layout_oracle(&pasted_doc, &[], style, false, dir, false, true, 1.333, Some(220.0), Alignment::Start);
        assert_full_parity(&pasted_f, &oracle_f, &sample_offsets(&pasted_ranges), &format!("paste-frac-{label}"));
    }

    // Subsequent middle edit, widen, narrow, and undo remain exact and pasted Rcs drop on rest_held_only.
    let (base_doc, base_ranges) = join_lines(&base_lines, "\n");
    let mut pasted_lines = vec![base_lines[0].clone()];
    pasted_lines.extend((0..80).map(|i| format!("001 row {:04} caf\u{00E9}\u{0101} log.", i / 4)));
    pasted_lines.push(base_lines[1].clone());
    pasted_lines.push(base_lines[2].clone());
    let (pasted_doc, _) = join_lines(&pasted_lines, "\n");
    let mut ts = local_text_system();
    let prev_tl = ts.layout_text(&make_spec(&base_doc, &[], style, false, dir, false), true, 2.0, Some(220.0), Alignment::Start, None);
    let pasted = expect_paragraphs(ts.layout_text(&make_spec(&pasted_doc, &[], style, false, dir, false), true, 2.0, Some(220.0), Alignment::Start, Some(&prev_tl)));
    assert!(!pasted.waiting() && pasted.paragraphs.len() == 83);
    assert!(Rc::ptr_eq(&pasted.paragraphs[1].layout, &pasted.paragraphs[2].layout));
    let weak_pasted = Rc::downgrade(&pasted.paragraphs[1].layout);
    let mut edited_lines = pasted_lines.clone();
    edited_lines[2] = "001 row EDITED caf\u{00E9}\u{0101} log.".into();
    let (edited_doc, edited_ranges) = join_lines(&edited_lines, "\n");
    let edited = expect_paragraphs(ts.layout_text(&make_spec(&edited_doc, &[], style, false, dir, false), true, 2.0, Some(220.0), Alignment::Start, Some(&TextLayout::Paragraphs(Rc::clone(&pasted)))));
    let edited_oracle = layout_oracle(&edited_doc, &[], style, false, dir, false, true, 2.0, Some(220.0), Alignment::Start);
    assert_full_parity(&edited, &edited_oracle, &sample_offsets(&edited_ranges), "paste-edit-mid");
    for w in [600.0, 220.0] {
        let resized = expect_paragraphs(ts.layout_text(&make_spec(&edited_doc, &[], style, false, dir, false), true, 2.0, Some(w), Alignment::Start, Some(&TextLayout::Paragraphs(Rc::clone(&edited)))));
        let o = layout_oracle(&edited_doc, &[], style, false, dir, false, true, 2.0, Some(w), Alignment::Start);
        assert_full_parity(&resized, &o, &sample_offsets(&edited_ranges), &format!("paste-resize-{w}"));
    }
    let undone = expect_paragraphs(ts.layout_text(&make_spec(&base_doc, &[], style, false, dir, false), true, 2.0, Some(220.0), Alignment::Start, Some(&TextLayout::Paragraphs(Rc::clone(&edited)))));
    let undone_oracle = layout_oracle(&base_doc, &[], style, false, dir, false, true, 2.0, Some(220.0), Alignment::Start);
    assert_full_parity(&undone, &undone_oracle, &sample_offsets(&base_ranges), "paste-undo");
    drop(edited);
    drop(pasted);
    ts.end_commit();
    ts.rest_held_only();
    assert!(weak_pasted.upgrade().is_none(), "pasted shared row Rc must drop after undo, end_commit, and rest_held_only");
}

#[test]
fn incremental_paste_reuse_breaks_on_kept_row_and_respects_exclusions() {
    let style = editor_style();
    let dir = TextDir::Plaintext(Some(Flow::Ltr));
    // Include U+0101 (outside Latin-1) so rows shape eagerly rather than coalescing into a waiting run.
    let keep = "caf\u{00E9}\u{0101} keep";
    let dup = "caf\u{00E9}\u{0101} dup";
    let tail = "caf\u{00E9}\u{0101} tail";
    let base_doc = format!("{keep}\n{tail}");

    // 1. Kept row breaks adjacency (> 64 pasted newlines bypasses `try_splice_paragraphs`):
    //    row 0 (kept) != row 1 (new), while row 1 == row 2 (both new).
    let mut kept_lines = vec![keep.to_owned()];
    kept_lines.extend((0..4).map(|_| keep.to_owned()));
    kept_lines.extend((0..68).map(|_| dup.to_owned()));
    kept_lines.push(tail.to_owned());
    let (next_doc, _) = join_lines(&kept_lines, "\n");
    let mut ts = local_text_system();
    let prev_tl = ts.layout_text(&make_spec(&base_doc, &[], style, false, dir, false), true, 1.0, Some(400.0), Alignment::Start, None);
    let prev_pl = match &prev_tl { TextLayout::Paragraphs(p) => Rc::clone(p), _ => panic!("expected Paragraphs") };
    let next_pl = expect_paragraphs(ts.layout_text(&make_spec(&next_doc, &[], style, false, dir, false), true, 1.0, Some(400.0), Alignment::Start, Some(&prev_tl)));
    assert!(!next_pl.waiting() && next_pl.paragraphs.len() == 74);
    assert!(Rc::ptr_eq(&next_pl.paragraphs[0].layout, &prev_pl.paragraphs[0].layout));
    assert!(!Rc::ptr_eq(&next_pl.paragraphs[0].layout, &next_pl.paragraphs[1].layout), "kept row must break adjacency");
    assert!(Rc::ptr_eq(&next_pl.paragraphs[1].layout, &next_pl.paragraphs[2].layout), "adjacent inserted rows share Rc");
    assert!(Rc::ptr_eq(&next_pl.paragraphs[73].layout, &prev_pl.paragraphs[1].layout));

    // 2. Single-row edit (replaced_len == 1) on the general path (trailing `Block::Code` sets
    //    `no_pills_or_blocks = false`, bypassing `try_splice_paragraphs`).
    let one_doc = format!("{keep}\n{keep}\n{tail}");
    let prev_blocks = [Block::Paragraph, Block::Code];
    let one_blocks = [Block::Paragraph, Block::Paragraph, Block::Code];
    let mut ts1 = local_text_system();
    let mut prev1_spec = make_spec(&base_doc, &[], style, false, dir, false);
    prev1_spec.blocks = &prev_blocks;
    let prev1 = ts1.layout_text(&prev1_spec, true, 1.0, Some(400.0), Alignment::Start, None);
    let mut one_spec = make_spec(&one_doc, &[], style, false, dir, false);
    one_spec.blocks = &one_blocks;
    let one_pl = expect_paragraphs(ts1.layout_text(&one_spec, true, 1.0, Some(400.0), Alignment::Start, Some(&prev1)));
    assert!(!Rc::ptr_eq(&one_pl.paragraphs[0].layout, &one_pl.paragraphs[1].layout));

    // 3. Non-input incremental pass, width rebreak, text_indent rebreak_first, and pretty_active
    //    all stay unshared (using 72 inserted rows so `try_splice_paragraphs` is bypassed).
    let mut ts_ni = local_text_system();
    let prev_ni = ts_ni.layout_text(&make_spec(&base_doc, &[], style, false, dir, false), false, 1.0, Some(400.0), Alignment::Start, None);
    let pl_ni = expect_paragraphs(ts_ni.layout_text(&make_spec(&next_doc, &[], style, false, dir, false), false, 1.0, Some(400.0), Alignment::Start, Some(&prev_ni)));
    assert!(!Rc::ptr_eq(&pl_ni.paragraphs[1].layout, &pl_ni.paragraphs[2].layout), "input == false must skip incremental fresh reuse");

    let mut ts_rb = local_text_system();
    let prev_rb = ts_rb.layout_text(&make_spec(&base_doc, &[], style, false, dir, false), true, 1.0, Some(400.0), Alignment::Start, None);
    let pl_rb = expect_paragraphs(ts_rb.layout_text(&make_spec(&next_doc, &[], style, false, dir, false), true, 1.0, Some(300.0), Alignment::Start, Some(&prev_rb)));
    assert!(!Rc::ptr_eq(&pl_rb.paragraphs[1].layout, &pl_rb.paragraphs[2].layout), "rebreak must disable incremental fresh reuse");

    let mut ts_ind = local_text_system();
    let prev_ind = ts_ind.layout_text(&make_spec(&base_doc, &[], style, false, dir, false), true, 1.0, Some(400.0), Alignment::Start, None);
    let mut ind_spec = make_spec(&next_doc, &[], style, false, dir, false);
    ind_spec.text_indent = 16.0;
    let pl_ind = expect_paragraphs(ts_ind.layout_text(&ind_spec, true, 1.0, Some(400.0), Alignment::Start, Some(&prev_ind)));
    assert!(!Rc::ptr_eq(&pl_ind.paragraphs[1].layout, &pl_ind.paragraphs[2].layout), "rebreak_first (text_indent) must disable incremental fresh reuse");

    let mut ts_pr = local_text_system();
    let prev_pr = ts_pr.layout_text(&make_spec(&base_doc, &[], style, true, dir, true), false, 1.0, Some(400.0), Alignment::Start, None);
    let pl_pr = expect_paragraphs(ts_pr.layout_text(&make_spec(&next_doc, &[], style, true, dir, true), false, 1.0, Some(400.0), Alignment::Start, Some(&prev_pr)));
    assert!(!Rc::ptr_eq(&pl_pr.paragraphs[1].layout, &pl_pr.paragraphs[2].layout), "pretty_active must disable incremental fresh reuse");

    // 4. Direct `FreshRowReuse::for_pass` guard matrix, nested restoration, and panic-safe guard.
    assert!(FreshRowReuse::for_pass(true, false, false, 0, 1).begin_row(true, || true));
    assert!(!FreshRowReuse::for_pass(false, false, true, 10, 1).begin_row(true, || true));
    assert!(!FreshRowReuse::for_pass(true, true, false, 10, 1).begin_row(true, || true));
    assert!(!FreshRowReuse::for_pass(true, true, true, 1, 1).begin_row(true, || true));
    assert!(FreshRowReuse::for_pass(true, true, true, 2, 1).begin_row(true, || true));
    without_fresh_row_reuse(|| {
        assert!(!FreshRowReuse::for_pass(true, true, true, 8, 1).begin_row(true, || true));
        without_fresh_row_reuse(|| {
            assert!(!FreshRowReuse::for_pass(true, true, true, 8, 1).begin_row(true, || true));
        });
        assert!(!FreshRowReuse::for_pass(true, true, true, 8, 1).begin_row(true, || true), "outer guard must stay disabled after inner returns");
    });
    assert!(FreshRowReuse::for_pass(true, true, true, 8, 1).begin_row(true, || true));
    let err = std::panic::catch_unwind(|| {
        without_fresh_row_reuse(|| {
            assert!(!FreshRowReuse::for_pass(true, true, true, 8, 1).begin_row(true, || true));
            panic!("sentinel");
        });
    })
    .expect_err("expected intentional sentinel panic");
    assert_eq!(err.downcast_ref::<&str>().copied(), Some("sentinel"));
    assert!(FreshRowReuse::for_pass(true, true, true, 8, 1).begin_row(true, || true));
}

#[test]
fn incremental_paste_latin1_defers_and_matches_oracle_after_fill() {
    let style = editor_style();
    let dir = TextDir::Plaintext(Some(Flow::Ltr));
    let base_lines = [
        "keep before".to_owned(),
        "tail to keep".to_owned(),
        "and after".to_owned(),
    ];
    let suffix =
        "caf\u{00E9}, r\u{00E9}sum\u{00E9} and na\u{00EF}ve fa\u{00E7}ade for the daily log.";
    let mut pasted_lines = vec![base_lines[0].clone()];
    pasted_lines.extend((0..80).map(|i| format!("001 row {:04} {suffix}", i / 4)));
    pasted_lines.push(base_lines[1].clone());
    pasted_lines.push(base_lines[2].clone());
    let (base_doc, _) = join_lines(&base_lines, "\n");
    let (pasted_doc, pasted_ranges) = join_lines(&pasted_lines, "\n");

    let mut ts = local_text_system();
    let prev_tl = ts.layout_text(
        &make_spec(&base_doc, &[], style, false, dir, false),
        true,
        1.0,
        Some(220.0),
        Alignment::Start,
        None,
    );
    let prev_pl = match &prev_tl {
        TextLayout::Paragraphs(p) => Rc::clone(p),
        _ => panic!("expected Paragraphs"),
    };
    let pasted = expect_paragraphs(ts.layout_text(
        &make_spec(&pasted_doc, &[], style, false, dir, false),
        true,
        1.0,
        Some(220.0),
        Alignment::Start,
        Some(&prev_tl),
    ));
    assert!(
        pasted.waiting(),
        "plain Latin-1 paste should defer offscreen rows"
    );
    let filled = two_splice_tests::finish_fill(&mut ts, pasted);
    assert_eq!(filled.paragraphs.len(), 83);
    assert!(Rc::ptr_eq(
        &filled.paragraphs[0].layout,
        &prev_pl.paragraphs[0].layout
    ));

    let mut oracle_ts = local_text_system();
    let oracle_raw = without_fresh_row_reuse(|| {
        expect_paragraphs(oracle_ts.layout_text(
            &make_spec(&pasted_doc, &[], style, false, dir, false),
            true,
            1.0,
            Some(220.0),
            Alignment::Start,
            None,
        ))
    });
    let oracle = two_splice_tests::finish_fill(&mut oracle_ts, oracle_raw);
    assert_full_parity(
        &filled,
        &oracle,
        &sample_offsets(&pasted_ranges),
        "paste-latin1-deferred",
    );
}

fn tight_symbol_font() -> std::sync::Arc<[u8]> {
    // Sorted unique codepoints map to 1-based glyph IDs in `make_test_font`: glyphs 1..=3 keep
    // IBM Plex Mono's empty control/space outlines, and glyphs 9..=14 (the guarded symbols) get
    // narrowed advances so `merge_symbol_spacing` must add clearance without host fallback fonts.
    let mut bytes = crate::fonts_tests::system_fonts::tests::make_test_font(
        "TightSymResizeTest",
        &['\u{0001}', '\u{0002}', ' ', 'a', 'b', 'c', 'ם', 'ש', '→', '∏', '∑', '✂', '✈', '✉'],
        false,
    );
    let num_tables = u16::from_be_bytes([bytes[4], bytes[5]]) as usize;
    let narrow = 300u16.to_be_bytes();
    for i in 0..num_tables {
        let rec = 12 + i * 16;
        if &bytes[rec..rec + 4] == b"hmtx" {
            let off = u32::from_be_bytes([
                bytes[rec + 8],
                bytes[rec + 9],
                bytes[rec + 10],
                bytes[rec + 11],
            ]) as usize;
            for gid in 9..=14 {
                bytes[off + gid * 4] = narrow[0];
                bytes[off + gid * 4 + 1] = narrow[1];
            }
            break;
        }
    }
    std::sync::Arc::from(bytes)
}

fn assert_single_parity(actual: &BrokenParagraph, expected: &BrokenParagraph, label: &str) {
    let lines = |p: &BrokenParagraph| p.lines().map(|l| l.text_range()).collect::<Vec<_>>();
    assert_eq!(lines(actual), lines(expected), "{label}: line ranges");
    assert_eq!(actual.height.to_bits(), expected.height.to_bits(), "{label}: height");
    assert_eq!(actual.width.to_bits(), expected.width.to_bits(), "{label}: width");
    assert_eq!(actual.full_width.to_bits(), expected.full_width.to_bits(), "{label}: full_width");
    assert_eq!(glyph_bits(actual), glyph_bits(expected), "{label}: glyphs");
}

#[test]
fn symbol_wrap_after_resize_matches_fresh_deterministic() {
    let font = tight_symbol_font();
    let make_ts = || {
        TextSystem::with_config(
            crate::FontConfig::new()
                .with_font(std::sync::Arc::clone(&font))
                .families("TightSymResizeTest", "TightSymResizeTest")
                .system_fonts(false),
        )
    };
    let style = editor_style();
    let dir = TextDir::Plaintext(Some(Flow::Ltr));

    // Confirm the narrowed test font actually activates adjacent-symbol spacing clearance.
    let mut probe = make_ts();
    let isolated_sum: f32 = ["✂", "✈", "✉"]
        .into_iter()
        .map(|s| probe.layout_rich(s, &[], style, 1.0, None).width())
        .sum();
    let joined = probe.layout_rich("✂✈✉", &[], style, 1.0, None).width();
    assert!(
        joined > isolated_sum + 2.0,
        "expected adjacent symbols to gain spacing clearance: joined={joined}, isolated_sum={isolated_sum}"
    );

    let check_case = |row: &str,
                      anywhere: bool,
                      scale: f32,
                      from: f32,
                      from_align: Alignment,
                      to: f32,
                      to_align: Alignment| {
        let mut single_spec = make_spec(row, &[], style, false, dir, false);
        single_spec.by_paragraph = false;
        single_spec.wrap_anywhere = anywhere;
        let doc = format!("abc\n{row}\ncba");
        let mut multi_spec = make_spec(&doc, &[], style, false, dir, false);
        multi_spec.wrap_anywhere = anywhere;

        let mut cold_single_ts = make_ts();
        let cold_single = Rc::clone(
            cold_single_ts
                .layout_text(&single_spec, false, scale, Some(to), to_align, None)
                .single()
                .expect("single layout"),
        );
        let mut ts = make_ts();
        let old = Rc::clone(
            ts.layout_text(&single_spec, false, scale, Some(from), from_align, None)
                .single()
                .expect("single layout"),
        );
        let warm = Rc::clone(
            ts.layout_text(&single_spec, false, scale, Some(to), to_align, None)
                .single()
                .expect("single layout"),
        );
        let label = format!(
            "single row={row:?} anywhere={anywhere} scale={scale} {from}({from_align:?})->{to}({to_align:?})"
        );
        assert_single_parity(&warm, &cold_single, &label);
        assert!(
            std::sync::Arc::ptr_eq(&old.shaped, &warm.shaped),
            "{label}: Stage-1 shaped paragraph must stay shared across resize"
        );

        let cold_multi = expect_paragraphs(make_ts().layout_text(
            &multi_spec,
            true,
            scale,
            Some(to),
            to_align,
            None,
        ));
        // Exercise both the kept path (`Some(&prev)`) and the twin path (`None`, backed by
        // `last_paragraphs` from the prior layout).
        for use_prior in [true, false] {
            let mut mts = make_ts();
            let prev = mts.layout_text(&multi_spec, true, scale, Some(from), from_align, None);
            let warm_multi = expect_paragraphs(mts.layout_text(
                &multi_spec,
                true,
                scale,
                Some(to),
                to_align,
                use_prior.then_some(&prev),
            ));
            let mlabel = format!(
                "multi prior={use_prior} row={row:?} anywhere={anywhere} scale={scale} {from}({from_align:?})->{to}({to_align:?})"
            );
            assert_full_parity(&warm_multi, &cold_multi, &[], &mlabel);
            assert_single_parity(
                &warm_multi.paragraphs[1].layout,
                &cold_multi.paragraphs[1].layout,
                &mlabel,
            );
        }
    };

    // Target widths straddle both unspaced and spaced line-break thresholds at 1x and 1.25x.
    for row in ["abc ✂✈✉ ∏∑", "abc→→ שם∑∏"] {
        for anywhere in [false, true] {
            for to in [10.0_f32, 14.0, 27.0, 35.0, 66.0, 70.0] {
                check_case(row, anywhere, 1.0, 1.0, Alignment::Start, to, Alignment::Start);
                check_case(row, anywhere, 1.0, 120.0, Alignment::Start, to, Alignment::Start);
            }
            for to in [14.0_f32, 18.0, 22.0, 84.0] {
                check_case(row, anywhere, 1.25, 1.0, Alignment::Start, to, Alignment::Start);
                check_case(row, anywhere, 1.25, 120.0, Alignment::Start, to, Alignment::Start);
            }
            check_case(row, anywhere, 1.0, 120.0, Alignment::Center, 14.0, Alignment::Start);
            check_case(row, anywhere, 1.0, 120.0, Alignment::Start, 14.0, Alignment::Center);
            check_case(row, anywhere, 1.0, 1.0, Alignment::Center, 70.0, Alignment::Start);
        }
    }
}

#[test]
fn symbol_wrap_after_resize_matches_fresh_local_fonts() {
    let dir = TextDir::Plaintext(Some(Flow::Ltr));
    let style = editor_style();
    for (row, scale, from, to, anywhere) in [
        ("Symbols ✂✈✉ and ⌫⏎⇥⎋", 1.25_f32, 80.0_f32, 28.0_f32, false),
        ("abc→→ שלום∑∏", 1.0_f32, 1.0_f32, 108.0_f32, true),
    ] {
        let mut single_spec = make_spec(row, &[], style, false, dir, false);
        single_spec.by_paragraph = false;
        single_spec.wrap_anywhere = anywhere;
        let mut cold_ts = local_text_system();
        let cold_single = Rc::clone(
            cold_ts
                .layout_text(&single_spec, false, scale, Some(to), Alignment::Start, None)
                .single()
                .expect("single layout"),
        );
        let mut warm_ts = local_text_system();
        let _old = warm_ts.layout_text(&single_spec, false, scale, Some(from), Alignment::Start, None);
        let warm_single = Rc::clone(
            warm_ts
                .layout_text(&single_spec, false, scale, Some(to), Alignment::Start, None)
                .single()
                .expect("single layout"),
        );
        assert_single_parity(
            &warm_single,
            &cold_single,
            &format!("local single row={row:?} {from}->{to} anywhere={anywhere}"),
        );

        let doc = format!("prefix\n{row}\nend");
        let mut multi_spec = make_spec(&doc, &[], style, false, dir, false);
        multi_spec.wrap_anywhere = anywhere;
        let cold_multi = expect_paragraphs(local_text_system().layout_text(
            &multi_spec,
            true,
            scale,
            Some(to),
            Alignment::Start,
            None,
        ));
        for use_prior in [true, false] {
            let mut mts = local_text_system();
            let prev = mts.layout_text(&multi_spec, true, scale, Some(from), Alignment::Start, None);
            let warm_multi = expect_paragraphs(mts.layout_text(
                &multi_spec,
                true,
                scale,
                Some(to),
                Alignment::Start,
                use_prior.then_some(&prev),
            ));
            let label = format!(
                "local multi prior={use_prior} row={row:?} {from}->{to} anywhere={anywhere}"
            );
            assert_full_parity(&warm_multi, &cold_multi, &[], &label);
            assert_single_parity(
                &warm_multi.paragraphs[1].layout,
                &cold_multi.paragraphs[1].layout,
                &label,
            );
        }
    }
}

#[test]
fn single_paragraph_owned_prev_recycles_unique_layout_and_skips_cached_or_redacted() {
    use std::sync::Arc;

    fn expect_single(tl: TextLayout) -> Rc<BrokenParagraph> {
        let TextLayout::Single(rc) = tl else {
            panic!("expected TextLayout::Single");
        };
        rc
    }

    let style = editor_style();
    let spec_a = make_spec("Owned single paragraph alpha", &[], style, false, TextDir::Auto, false);
    let spec_b = make_spec("Owned single paragraph beta!", &[], style, false, TextDir::Auto, false);
    let spec_c = make_spec("Second unique single line", &[], style, false, TextDir::Auto, false);

    let mut ts = local_text_system();
    let prev_owned = ts.layout_input(&spec_a, 1.0, Some(300.0), Alignment::Start, Keep::Owned);
    assert_eq!(Rc::strong_count(&prev_owned), 1);
    assert_eq!(Rc::weak_count(&prev_owned), 0);
    assert_eq!(Arc::strong_count(&prev_owned.shaped), 1);
    let prev_ptr = Rc::as_ptr(&prev_owned);
    let prev_shaped_ptr = Arc::as_ptr(&prev_owned.shaped);

    let next = expect_single(ts.layout_text_owned(
        &spec_b,
        true,
        1.0,
        Some(300.0),
        Alignment::Start,
        Some(TextLayout::Single(prev_owned)),
    ));
    assert_eq!(Rc::as_ptr(&next), prev_ptr, "unique owned prev Rc must be recycled into next edit");
    assert_eq!(Arc::as_ptr(&next.shaped), prev_shaped_ptr, "unique owned prev Stage-1 Arc must be recycled");
    assert_eq!(ts.layouts.recycled_total_slots(), 0);

    // On a cache hit, a uniquely owned prev is parked in the recycle pool rather than dropped.
    let owned_c = ts.layout_input(&spec_c, 1.0, Some(300.0), Alignment::Start, Keep::Owned);
    let hit = expect_single(ts.layout_text_owned(
        &spec_b,
        true,
        1.0,
        Some(300.0),
        Alignment::Start,
        Some(TextLayout::Single(owned_c)),
    ));
    assert!(Rc::ptr_eq(&hit, &next));
    assert_eq!(ts.layouts.recycled_count(), 1);

    // Cached (strong_count > 1) and redacted layouts must never be recycled.
    let mut ts2 = local_text_system();
    let cached_a = expect_single(ts2.layout_text_owned(&spec_a, true, 1.0, Some(300.0), Alignment::Start, None));
    let cached_a_ptr = Rc::as_ptr(&cached_a);
    let _cached_b = expect_single(ts2.layout_text_owned(&spec_b, true, 1.0, Some(300.0), Alignment::Start, None));
    let _ = expect_single(ts2.layout_text_owned(
        &spec_b,
        true,
        1.0,
        Some(300.0),
        Alignment::Start,
        Some(TextLayout::Single(cached_a)),
    ));
    assert_eq!(ts2.layouts.recycled_total_slots(), 0);
    let back_a = expect_single(ts2.layout_text_owned(&spec_a, true, 1.0, Some(300.0), Alignment::Start, None));
    assert_eq!(Rc::as_ptr(&back_a), cached_a_ptr, "cached prev must remain warm for undo/backspace");

    let red_prev = ts2.layout_input(&spec_c, 1.0, Some(300.0), Alignment::Start, Keep::Owned);
    red_prev.redacted.set(true);
    let _ = expect_single(ts2.layout_text_owned(
        &spec_b,
        true,
        1.0,
        Some(300.0),
        Alignment::Start,
        Some(TextLayout::Single(red_prev)),
    ));
    assert_eq!(ts2.layouts.recycled_total_slots(), 0);

    let plain_prev = ts2.layout_input(&spec_c, 1.0, Some(300.0), Alignment::Start, Keep::Owned);
    let spec_b_red = TextInput { redacted: true, ..spec_b };
    let _ = expect_single(ts2.layout_text_owned(
        &spec_b_red,
        true,
        1.0,
        Some(300.0),
        Alignment::Start,
        Some(TextLayout::Single(plain_prev)),
    ));
    assert_eq!(ts2.layouts.recycled_total_slots(), 0);
}
