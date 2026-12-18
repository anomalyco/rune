//! Unit and integration tests for the 8-slot pass-local [`FreshRowReuse`] window
//! (`anomalyco/rune#9745`).

use rune_core::tok::TextStyle;

use super::*;
use crate::paragraphs::types::TextLayout;
use crate::{Affinity, TextDir, TextFlow, TextSystem};

const INTER: &[u8] = include_bytes!("../../../../rune/assets/Inter-Regular.ttf");
const PLEX: &[u8] = include_bytes!("../../../../rune/assets/IBMPlexMono-Regular.ttf");

fn local_text_system() -> TextSystem {
    TextSystem::new_local(&[INTER, PLEX], ("Inter", "IBM Plex Mono"))
}

fn editor_style() -> TextStyle {
    TextStyle::new(14.0, 400.0).lh(20.0)
}

fn make_spec<'a>(content: &'a str, spans: &'a [Span], style: TextStyle) -> TextInput<'a> {
    TextInput {
        by_paragraph: true,
        dir: TextDir::Plaintext(Some(Flow::Ltr)),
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
                out.extend(
                    run.positioned_glyphs()
                        .flat_map(|g| [g.id, g.x.to_bits(), g.y.to_bits()]),
                );
            }
        }
    }
    out
}

fn sample_offsets(doc: &str, ranges: &[(usize, usize)]) -> Vec<usize> {
    let mut out = Vec::with_capacity(ranges.len() * 3);
    for &(s, e) in ranges {
        out.push(s);
        if s + 1 < e && doc.is_char_boundary(s + 1) {
            out.push(s + 1);
        }
        if e > s {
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
    assert_eq!(
        actual.paragraphs.len(),
        expected.paragraphs.len(),
        "{label}: count"
    );
    assert_eq!(
        actual.height.to_bits(),
        expected.height.to_bits(),
        "{label}: height"
    );
    assert_eq!(
        actual.width.to_bits(),
        expected.width.to_bits(),
        "{label}: width"
    );
    assert_eq!(
        actual.full_width.to_bits(),
        expected.full_width.to_bits(),
        "{label}: full_width"
    );
    for (i, (a, b)) in actual
        .resolved_paragraphs()
        .zip(expected.resolved_paragraphs())
        .enumerate()
    {
        assert_eq!(
            (a.start, a.end),
            (b.start, b.end),
            "{label}: para {i} range"
        );
        assert_eq!(a.y.to_bits(), b.y.to_bits(), "{label}: para {i} y");
        assert_eq!(
            a.y_frac.to_bits(),
            b.y_frac.to_bits(),
            "{label}: para {i} y_frac"
        );
        assert_eq!(
            a.height.to_bits(),
            b.height.to_bits(),
            "{label}: para {i} height"
        );
        assert_eq!(
            a.widths[0].to_bits(),
            b.widths[0].to_bits(),
            "{label}: para {i} width"
        );
        assert_eq!(
            a.widths[1].to_bits(),
            b.widths[1].to_bits(),
            "{label}: para {i} full_width"
        );
        assert_eq!(
            a.line_offset, b.line_offset,
            "{label}: para {i} line_offset"
        );
        assert_eq!(a.flow(), b.flow(), "{label}: para {i} flow");
        assert_eq!(a.key, b.key, "{label}: para {i} key");
        assert_eq!(
            a.raw.is_base_clean(),
            b.raw.is_base_clean(),
            "{label}: para {i} base_clean"
        );
        assert_eq!(
            glyph_bits(&a.layout),
            glyph_bits(&b.layout),
            "{label}: para {i} glyphs"
        );
    }
    let (fa, fe) = (TextFlow::Paragraphs(actual), TextFlow::Paragraphs(expected));
    for &at in samples {
        for side in [Affinity::Downstream, Affinity::Upstream] {
            let ca = fa.caret(at, side, 1.5);
            let ce = fe.caret(at, side, 1.5);
            assert_eq!(
                (
                    ca.x0.to_bits(),
                    ca.y0.to_bits(),
                    ca.x1.to_bits(),
                    ca.y1.to_bits()
                ),
                (
                    ce.x0.to_bits(),
                    ce.y0.to_bits(),
                    ce.x1.to_bits(),
                    ce.y1.to_bits()
                ),
                "{label}: caret at {at} ({side:?})",
            );
        }
    }
}

fn layout_oracle(
    doc: &str,
    spans: &[Span],
    scale: f32,
    max_w: Option<f32>,
    align: Alignment,
) -> (Rc<ParagraphLayout>, u32) {
    let style = editor_style();
    let mut ts = local_text_system();
    let pl = without_fresh_row_reuse(|| {
        expect_paragraphs(ts.layout_text(
            &make_spec(doc, spans, style),
            true,
            scale,
            max_w,
            align,
            None,
        ))
    });
    (pl, ts.shaped)
}

#[test]
fn recent_window_threshold_clear_guards_and_incremental_isolation() {
    let lines: Vec<String> = (0..40)
        .map(|i| format!("R{i:02} caf\u{00E9}\u{0101} end."))
        .collect();
    let (doc, ranges) = join_lines(&lines, "\n");
    let (pl, _) = layout_oracle(&doc, &[], 1.0, Some(600.0), Alignment::Start);
    assert!(!pl.waiting() && pl.paragraphs.len() == 40);
    assert_eq!(pl.paragraphs[0].layout.len(), 1);
    let epoch = 7u64;

    // Fresh pass stays strictly 1-slot until `FRESH_RECENT_MIN_PLACED` records have been placed.
    let mut reuse = FreshRowReuse::for_pass(true, false, false, 0, epoch);
    for i in 0..FRESH_RECENT_MIN_PLACED as usize {
        let p = &pl.paragraphs[i];
        let (s, e) = ranges[i];
        reuse.record(true, i, s, e, p.key, p.flow(), epoch, &p.layout, 0.0);
        assert!(
            reuse
                .lookup(&pl.paragraphs, &doc, &lines[i], p.key, p.flow(), epoch, 0.0)
                .is_some(),
            "adjacent slot must hit at row {i}",
        );
        if i > 0 {
            let prev = &pl.paragraphs[i - 1];
            let (ps, pe) = ranges[i - 1];
            assert!(
                reuse
                    .lookup(
                        &pl.paragraphs,
                        &doc,
                        &doc[ps..pe],
                        prev.key,
                        prev.flow(),
                        epoch,
                        0.0
                    )
                    .is_none(),
                "recent window must stay inactive while placed < 28 (row {i})",
            );
        }
    }

    // Recording row 28 evicts row 27 into `recent`, so both row 27 and row 28 hit.
    let p28 = &pl.paragraphs[28];
    reuse.record(
        true,
        28,
        ranges[28].0,
        ranges[28].1,
        p28.key,
        p28.flow(),
        epoch,
        &p28.layout,
        0.0,
    );
    let p27 = &pl.paragraphs[27];
    let hit27 = reuse
        .lookup(
            &pl.paragraphs,
            &doc,
            &lines[27],
            p27.key,
            p27.flow(),
            epoch,
            0.0,
        )
        .expect("row 27 must hit recent after row 28 is recorded");
    assert!(Rc::ptr_eq(&hit27.0, &p27.layout));
    assert!(
        reuse
            .lookup(
                &pl.paragraphs,
                &doc,
                &lines[28],
                p28.key,
                p28.flow(),
                epoch,
                0.0
            )
            .is_some()
    );

    // `clear()` invalidates both `slot` and `recent` while preserving per-pass `placed`.
    reuse.clear();
    assert!(
        reuse
            .lookup(
                &pl.paragraphs,
                &doc,
                &lines[27],
                p27.key,
                p27.flow(),
                epoch,
                0.0
            )
            .is_none()
    );
    assert!(
        reuse
            .lookup(
                &pl.paragraphs,
                &doc,
                &lines[28],
                p28.key,
                p28.flow(),
                epoch,
                0.0
            )
            .is_none()
    );

    // After `clear()`, recording 8 distinct rows fills `slot` + all 7 `recent` entries.
    for i in 0..8 {
        let p = &pl.paragraphs[i];
        reuse.record(
            true,
            i,
            ranges[i].0,
            ranges[i].1,
            p.key,
            p.flow(),
            epoch,
            &p.layout,
            0.0,
        );
    }
    for i in 0..8 {
        let p = &pl.paragraphs[i];
        let hit = reuse
            .lookup(&pl.paragraphs, &doc, &lines[i], p.key, p.flow(), epoch, 0.0)
            .expect("all 8 recorded rows must hit");
        assert!(Rc::ptr_eq(&hit.0, &p.layout));
    }

    // Validity guards on a `recent` entry (row 0, since row 7 occupies `slot`):
    // equal-length hash collision, flow mismatch, epoch mismatch, and out-of-bounds index.
    let p0 = &pl.paragraphs[0];
    assert_eq!(p0.flow(), Flow::Ltr);
    let diff_words = "R00 caf\u{00E8}\u{0101} end.";
    assert_eq!(diff_words.len(), lines[0].len());
    assert!(
        reuse
            .lookup(
                &pl.paragraphs,
                &doc,
                diff_words,
                p0.key,
                p0.flow(),
                epoch,
                0.0
            )
            .is_none()
    );
    assert!(
        reuse
            .lookup(
                &pl.paragraphs,
                &doc,
                &lines[0],
                p0.key,
                Flow::Rtl,
                epoch,
                0.0
            )
            .is_none()
    );
    assert!(
        reuse
            .lookup(
                &pl.paragraphs,
                &doc,
                &lines[0],
                p0.key,
                p0.flow(),
                epoch + 1,
                0.0
            )
            .is_none()
    );
    let mut oob = pl.paragraphs.as_ref().clone();
    oob[0].set_shaped(false);
    assert!(
        reuse
            .lookup(&oob, &doc, &lines[0], p0.key, p0.flow(), epoch, 0.0)
            .is_none()
    );
    oob.clear();
    assert!(
        reuse
            .lookup(&oob, &doc, &lines[0], p0.key, p0.flow(), epoch, 0.0)
            .is_none()
    );

    // `begin_row` returning `false` clears both `slot` and `recent`.
    assert!(!reuse.begin_row(false, || true));
    assert!(
        reuse
            .lookup(
                &pl.paragraphs,
                &doc,
                &lines[0],
                p0.key,
                p0.flow(),
                epoch,
                0.0
            )
            .is_none()
    );
    assert!(
        reuse
            .lookup(
                &pl.paragraphs,
                &doc,
                &lines[7],
                pl.paragraphs[7].key,
                pl.paragraphs[7].flow(),
                epoch,
                0.0,
            )
            .is_none()
    );

    // Wrapped paragraph in `recent`: reject fractional lookup `y` and non-zero stored `y_frac`,
    // and clear both `slot` and `recent` when recording a wrapped row at fractional `y`.
    let wrap_a = format!("W0 {}caf\u{00E9}\u{0101} end.", "word ".repeat(14));
    let wrap_b = format!("W1 {}caf\u{00E9}\u{0101} end.", "word ".repeat(14));
    let (w_doc, w_ranges) = join_lines(&[wrap_a.clone(), wrap_b.clone()], "\n");
    let (w_pl, _) = layout_oracle(&w_doc, &[], 1.0, Some(180.0), Alignment::Start);
    let (wa, wb) = (&w_pl.paragraphs[0], &w_pl.paragraphs[1]);
    assert!(wa.layout.len() > 1 && wb.layout.len() > 1);
    assert_eq!(wa.y_frac, 0.0);
    reuse.record(
        true,
        0,
        w_ranges[0].0,
        w_ranges[0].1,
        wa.key,
        wa.flow(),
        epoch,
        &wa.layout,
        0.0,
    );
    reuse.record(
        true,
        1,
        w_ranges[1].0,
        w_ranges[1].1,
        wb.key,
        wb.flow(),
        epoch,
        &wb.layout,
        0.0,
    );
    assert!(
        reuse
            .lookup(
                &w_pl.paragraphs,
                &w_doc,
                &wrap_a,
                wa.key,
                wa.flow(),
                epoch,
                0.0
            )
            .is_some()
    );
    assert!(
        reuse
            .lookup(
                &w_pl.paragraphs,
                &w_doc,
                &wrap_a,
                wa.key,
                wa.flow(),
                epoch,
                26.5
            )
            .is_none()
    );
    let mut frac_paras = w_pl.paragraphs.as_ref().clone();
    frac_paras[0].y_frac = 0.5;
    assert!(
        reuse
            .lookup(&frac_paras, &w_doc, &wrap_a, wa.key, wa.flow(), epoch, 0.0)
            .is_none()
    );
    reuse.record(
        true,
        1,
        w_ranges[1].0,
        w_ranges[1].1,
        wb.key,
        wb.flow(),
        epoch,
        &wb.layout,
        26.5,
    );
    assert!(
        reuse
            .lookup(
                &w_pl.paragraphs,
                &w_doc,
                &wrap_a,
                wa.key,
                wa.flow(),
                epoch,
                0.0
            )
            .is_none()
    );
    assert!(
        reuse
            .lookup(
                &w_pl.paragraphs,
                &w_doc,
                &wrap_b,
                wb.key,
                wb.flow(),
                epoch,
                0.0
            )
            .is_none()
    );

    // Incremental pass (`has_prev == true`) stays strictly 1-slot even past 28 records.
    let mut inc = FreshRowReuse::for_pass(true, true, true, 40, epoch);
    for i in 0..40 {
        let p = &pl.paragraphs[i];
        inc.record(
            true,
            i,
            ranges[i].0,
            ranges[i].1,
            p.key,
            p.flow(),
            epoch,
            &p.layout,
            0.0,
        );
    }
    let p38 = &pl.paragraphs[38];
    let p39 = &pl.paragraphs[39];
    assert!(
        inc.lookup(
            &pl.paragraphs,
            &doc,
            &lines[39],
            p39.key,
            p39.flow(),
            epoch,
            0.0
        )
        .is_some()
    );
    assert!(
        inc.lookup(
            &pl.paragraphs,
            &doc,
            &lines[38],
            p38.key,
            p38.flow(),
            epoch,
            0.0
        )
        .is_none()
    );
}

#[test]
fn fresh_pass_reuses_two_to_eight_interleaved_non_ascii_labels_and_keeps_unique_unshared() {
    let style = editor_style();
    let suffix = "caf\u{00E9}\u{0101} \u{05E9}\u{05DC}\u{05D5}\u{05DD} end.";

    // Small cycling pass (27 rows < 28): no interleaved reuse (preserves #9202).
    let small: Vec<String> = (0..27).map(|i| format!("S{:02} {suffix}", i % 4)).collect();
    let (small_doc, _) = join_lines(&small, "\n");
    let mut ts_small = local_text_system();
    let pl_small = expect_paragraphs(ts_small.layout_text(
        &make_spec(&small_doc, &[], style),
        true,
        1.0,
        Some(600.0),
        Alignment::Start,
        None,
    ));
    let (_, oracle_small_shaped) =
        layout_oracle(&small_doc, &[], 1.0, Some(600.0), Alignment::Start);
    assert_eq!(ts_small.shaped, oracle_small_shaped);
    assert!(
        pl_small
            .paragraphs
            .iter()
            .all(|p| Rc::strong_count(&p.layout) == 1)
    );

    // Unique-only pass past 28 rows: every row keeps `Rc::strong_count == 1`.
    let unique: Vec<String> = (0..64).map(|i| format!("U{i:03} {suffix}")).collect();
    let (unique_doc, _) = join_lines(&unique, "\n");
    let mut ts_u = local_text_system();
    let pl_u = expect_paragraphs(ts_u.layout_text(
        &make_spec(&unique_doc, &[], style),
        true,
        1.0,
        Some(600.0),
        Alignment::Start,
        None,
    ));
    assert!(!pl_u.waiting() && pl_u.paragraphs.len() == 64);
    assert!(
        pl_u.paragraphs
            .iter()
            .all(|p| Rc::strong_count(&p.layout) == 1)
    );

    // Large fresh pass: 2..=8 interleaved distinct non-ASCII labels settle and share `Rc`,
    // while unique prefix and tail rows remain unshared (`strong_count == 1`).
    for k in 2..=8usize {
        let mut lines: Vec<String> = (0..32).map(|i| format!("P{i:03} {suffix}")).collect();
        lines.extend((0..128).map(|i| format!("L{:02} {suffix}", i % k)));
        lines.extend((0..8).map(|i| format!("T{i:03} {suffix}")));
        let (doc, ranges) = join_lines(&lines, "\n");
        let mut ts = local_text_system();
        let pl = expect_paragraphs(ts.layout_text(
            &make_spec(&doc, &[], style),
            true,
            1.25,
            Some(600.0),
            Alignment::Start,
            None,
        ));
        let (oracle, oracle_shaped) = layout_oracle(&doc, &[], 1.25, Some(600.0), Alignment::Start);
        assert!(!pl.waiting() && pl.paragraphs.len() == 168);
        assert!(
            ts.shaped + 100 <= oracle_shaped,
            "k={k}: expected substantial reuse (got {}, oracle {oracle_shaped})",
            ts.shaped,
        );
        for i in (0..32).chain(160..168) {
            assert_eq!(
                Rc::strong_count(&pl.paragraphs[i].layout),
                1,
                "k={k} unique row {i}"
            );
        }
        for i in 96..160 {
            assert!(
                Rc::ptr_eq(&pl.paragraphs[i].layout, &pl.paragraphs[i - k].layout),
                "k={k}: settled row {i} must reuse row {}",
                i - k,
            );
        }
        for a in 0..k {
            for b in (a + 1)..k {
                assert!(
                    !Rc::ptr_eq(&pl.paragraphs[96 + a].layout, &pl.paragraphs[96 + b].layout),
                    "k={k}: distinct labels {a} and {b} must not alias",
                );
            }
        }
        assert_full_parity(
            &pl,
            &oracle,
            &sample_offsets(&doc, &ranges[..40]),
            &format!("k={k}"),
        );
    }

    // 9-label cycle does not defeat the index-mixed eviction policy like FIFO.
    let mut lines9: Vec<String> = (0..32).map(|i| format!("P{i:03} {suffix}")).collect();
    lines9.extend((0..180).map(|i| format!("N{:02} {suffix}", i % 9)));
    let (doc9, ranges9) = join_lines(&lines9, "\n");
    let mut ts9 = local_text_system();
    let pl9 = expect_paragraphs(ts9.layout_text(
        &make_spec(&doc9, &[], style),
        true,
        1.0,
        Some(600.0),
        Alignment::Start,
        None,
    ));
    let (oracle9, oracle9_shaped) = layout_oracle(&doc9, &[], 1.0, Some(600.0), Alignment::Start);
    assert!(
        ts9.shaped + 80 <= oracle9_shaped,
        "k=9: expected index-mixed eviction to beat FIFO (got {}, oracle {oracle9_shaped})",
        ts9.shaped,
    );
    assert_full_parity(
        &pl9,
        &oracle9,
        &sample_offsets(&doc9, &ranges9[32..50]),
        "k=9",
    );
}

#[test]
fn fresh_recent_window_clears_on_barriers_and_matches_oracle_on_crlf_and_fractional_wrap() {
    let style = editor_style();
    let suffix = "caf\u{00E9}\u{0101} \u{05E9}\u{05DC}\u{05D5}\u{05DD} end.";

    // Blank line and styled span each clear `recent` on a pass past 28 rows.
    let mut blank_lines: Vec<String> = (0..32).map(|i| format!("P{i:03} {suffix}")).collect();
    blank_lines.extend((0..4).map(|i| format!("B{i} {suffix}")));
    blank_lines.push(String::new());
    blank_lines.extend((0..4).map(|i| format!("B{i} {suffix}")));
    let (blank_doc, _) = join_lines(&blank_lines, "\n");
    let mut ts_b = local_text_system();
    let pl_b = expect_paragraphs(ts_b.layout_text(
        &make_spec(&blank_doc, &[], style),
        true,
        1.0,
        Some(600.0),
        Alignment::Start,
        None,
    ));
    for i in 0..4 {
        assert!(
            !Rc::ptr_eq(
                &pl_b.paragraphs[32 + i].layout,
                &pl_b.paragraphs[37 + i].layout
            ),
            "blank row must clear recent entry {i}",
        );
    }

    let mut span_lines: Vec<String> = (0..32).map(|i| format!("P{i:03} {suffix}")).collect();
    span_lines.extend((0..4).map(|i| format!("C{i} {suffix}")));
    span_lines.push(format!("BARRIER {suffix}"));
    span_lines.extend((0..4).map(|i| format!("C{i} {suffix}")));
    let (span_doc, span_ranges) = join_lines(&span_lines, "\n");
    let spans = [Span::new(span_ranges[36].0, span_ranges[36].1).bold()];
    let mut ts_s = local_text_system();
    let pl_s = expect_paragraphs(ts_s.layout_text(
        &make_spec(&span_doc, &spans, style),
        true,
        1.0,
        Some(600.0),
        Alignment::Start,
        None,
    ));
    for i in 0..4 {
        assert!(
            !Rc::ptr_eq(
                &pl_s.paragraphs[32 + i].layout,
                &pl_s.paragraphs[37 + i].layout
            ),
            "spanned row must clear recent entry {i}",
        );
    }

    // CRLF parity across alignments on 8 interleaved labels, plus fractional-scale wrapped parity
    // and edit/resize/undo snapshot immutability.
    let body = "word ".repeat(10);
    let mut crlf_lines: Vec<String> = (0..32).map(|i| format!("P{i:03} {body}{suffix}")).collect();
    crlf_lines.extend((0..64).map(|i| format!("L{:02} {body}{suffix}", i % 8)));
    for align in [Alignment::Start, Alignment::Center, Alignment::End] {
        let (doc, ranges) = join_lines(&crlf_lines, "\r\n");
        let mut ts = local_text_system();
        let pl = expect_paragraphs(ts.layout_text(
            &make_spec(&doc, &[], style),
            true,
            1.333,
            Some(173.0),
            align,
            None,
        ));
        let (oracle, _) = layout_oracle(&doc, &[], 1.333, Some(173.0), align);
        assert_full_parity(
            &pl,
            &oracle,
            &sample_offsets(&doc, &ranges[28..48]),
            &format!("crlf-frac-{align:?}"),
        );
    }

    // Editing one shared interleaved row, resizing, and undoing keep the held snapshot immutable.
    let mut base_lines: Vec<String> = (0..32).map(|i| format!("P{i:03} {suffix}")).collect();
    base_lines.extend((0..96).map(|i| format!("L{:02} {suffix}", i % 8)));
    let (base_doc, base_ranges) = join_lines(&base_lines, "\n");
    let mut ts = local_text_system();
    let snap = expect_paragraphs(ts.layout_text(
        &make_spec(&base_doc, &[], style),
        true,
        1.25,
        Some(600.0),
        Alignment::Start,
        None,
    ));
    let snap_h = snap.height.to_bits();
    let snap_glyphs = glyph_bits(&snap.paragraphs[104].layout);
    assert!(Rc::ptr_eq(
        &snap.paragraphs[96].layout,
        &snap.paragraphs[104].layout
    ));

    let mut edited_lines = base_lines.clone();
    edited_lines[104] = format!("L00 EDITED {suffix}");
    let (edited_doc, edited_ranges) = join_lines(&edited_lines, "\n");
    let edited = expect_paragraphs(ts.layout_text(
        &make_spec(&edited_doc, &[], style),
        true,
        1.25,
        Some(600.0),
        Alignment::Start,
        Some(&TextLayout::Paragraphs(Rc::clone(&snap))),
    ));
    assert!(!Rc::ptr_eq(
        &edited.paragraphs[104].layout,
        &snap.paragraphs[104].layout
    ));
    assert!(!Rc::ptr_eq(
        &edited.paragraphs[104].layout,
        &edited.paragraphs[96].layout
    ));
    let (edited_oracle, _) = layout_oracle(&edited_doc, &[], 1.25, Some(600.0), Alignment::Start);
    assert_full_parity(
        &edited,
        &edited_oracle,
        &sample_offsets(&edited_doc, &edited_ranges[96..112]),
        "edit-one",
    );

    for width in [220.0_f32, 600.0] {
        let resized = expect_paragraphs(ts.layout_text(
            &make_spec(&edited_doc, &[], style),
            true,
            1.25,
            Some(width),
            Alignment::Start,
            Some(&TextLayout::Paragraphs(Rc::clone(&edited))),
        ));
        let (o, _) = layout_oracle(&edited_doc, &[], 1.25, Some(width), Alignment::Start);
        assert_full_parity(
            &resized,
            &o,
            &sample_offsets(&edited_doc, &edited_ranges[96..112]),
            &format!("resize-{width}"),
        );
    }

    let undone = expect_paragraphs(ts.layout_text(
        &make_spec(&base_doc, &[], style),
        true,
        1.25,
        Some(600.0),
        Alignment::Start,
        Some(&TextLayout::Paragraphs(Rc::clone(&edited))),
    ));
    let (undone_oracle, _) = layout_oracle(&base_doc, &[], 1.25, Some(600.0), Alignment::Start);
    assert_full_parity(
        &undone,
        &undone_oracle,
        &sample_offsets(&base_doc, &base_ranges[96..112]),
        "undo",
    );
    assert_eq!(snap.height.to_bits(), snap_h);
    assert_eq!(glyph_bits(&snap.paragraphs[104].layout), snap_glyphs);
    assert!(Rc::ptr_eq(
        &snap.paragraphs[96].layout,
        &snap.paragraphs[104].layout
    ));
}
