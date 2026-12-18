//! Regression tests for deferring precomposed Latin-1 LTR rows (e.g. `café`, `résumé`, `naïve`)
//! on initial open and across narrow/wide resizes with 0-ULP query parity (#9251).

use super::*;

const INTER: &[u8] = include_bytes!("../../../rune/assets/Inter-Regular.ttf");

fn local_ts() -> TextSystem {
    TextSystem::new_local(&[INTER], ("Inter", "Inter"))
}

fn editor_input(content: &str, style: TextStyle) -> TextInput<'_> {
    TextInput {
        by_paragraph: true,
        dir: TextDir::Plaintext(Some(Flow::Ltr)),
        ..TextInput::plain(content, &[], style)
    }
}

fn build_rows(
    count: usize,
    sep: &str,
    make: impl Fn(usize) -> String,
) -> (String, Vec<(usize, usize)>) {
    let mut doc = String::new();
    let mut ranges = Vec::with_capacity(count);
    for i in 0..count {
        if i > 0 {
            doc.push_str(sep);
        }
        let s = doc.len();
        doc.push_str(&make(i));
        ranges.push((s, doc.len()));
    }
    (doc, ranges)
}

fn drain_clone(pl: &Rc<ParagraphLayout>) -> Rc<ParagraphLayout> {
    let mut ts = local_ts();
    let mut out = Rc::clone(pl);
    let _ = ts.fill_paragraphs_in_place(
        &mut out,
        std::time::Duration::MAX,
        (0.0, f32::INFINITY),
        f32::INFINITY,
    );
    assert!(!out.waiting(), "drain must settle every waiting row");
    out
}

fn assert_row_parity(
    pl: &ParagraphLayout,
    drained: &ParagraphLayout,
    doc: &str,
    (ms, me): (usize, usize),
    label: &str,
) {
    let (wf, df) = (TextFlow::Paragraphs(pl), TextFlow::Paragraphs(drained));
    let slice = &doc[ms..me];
    let mut boundaries: Vec<usize> = slice.char_indices().map(|(i, _)| ms + i).collect();
    boundaries.push(me);
    for &at in &boundaries {
        for side in [crate::Affinity::Upstream, crate::Affinity::Downstream] {
            assert_eq!(
                wf.visual_line(at, side),
                df.visual_line(at, side),
                "{label} at={at} {side:?}"
            );
            assert_eq!(
                wf.line_edge_with_affinity(at, side, false),
                df.line_edge_with_affinity(at, side, false),
                "{label} start at={at} {side:?}"
            );
            assert_eq!(
                wf.line_edge_with_affinity(at, side, true),
                df.line_edge_with_affinity(at, side, true),
                "{label} end at={at} {side:?}"
            );
            let (wc, dc) = (wf.caret(at, side, 1.5), df.caret(at, side, 1.5));
            assert_eq!(
                wc.x0.to_bits(),
                dc.x0.to_bits(),
                "{label} caret x0 at={at} {side:?}"
            );
            assert_eq!(
                wc.y0.to_bits(),
                dc.y0.to_bits(),
                "{label} caret y0 at={at} {side:?}"
            );
        }
    }
    // Hit sweep across every visual line of the row (including past end on trailing UTF-8 char).
    let mut seen_lines = Vec::new();
    for &at in &boundaries {
        let vl = df.visual_line(at, crate::Affinity::Downstream);
        if !seen_lines.contains(&vl) {
            seen_lines.push(vl);
            let (y0, y1) = wf.line_bounds(at, crate::Affinity::Downstream);
            let ym = 0.5 * (y0 + y1);
            let max_x = pl.max_width.unwrap_or(800.0) + 20.0;
            let mut x = 0.0_f32;
            while x <= max_x {
                let (wh, dh) = (wf.hit(x, ym), df.hit(x, ym));
                assert!(
                    doc.is_char_boundary(wh.index),
                    "{label} hit non-boundary at x={x}"
                );
                if (wh.index, wh.side) != (dh.index, dh.side) {
                    // Allow half-ULP midpoint tie only when directly adjacent.
                    panic!(
                        "{label} hit mismatch at x={x} y={ym}: ({}, {:?}, {:?}) vs ({}, {:?}, {:?})",
                        wh.index, wh.side, wh.before, dh.index, dh.side, dh.before
                    );
                }
                x += 3.5;
            }
        }
    }
    // Range & inline boxes across the accented word and trailing newline.
    let mid_a = boundaries[boundaries.len() / 4];
    let mid_b = boundaries[(boundaries.len() * 3) / 4];
    let nl_end = if doc.as_bytes().get(me..me + 2) == Some(b"\r\n") {
        me + 2
    } else {
        me + 1
    };
    for (a, b) in [(ms, me), (mid_a, mid_b), (ms, nl_end)] {
        if b > doc.len() {
            continue;
        }
        let (wb, db) = (wf.range_boxes(a, b, false), df.range_boxes(a, b, false));
        assert_eq!(wb.len(), db.len(), "{label} range {a}..{b} len");
        for (w, d) in wb.iter().zip(&db) {
            assert_eq!(
                (
                    w.0.x0.to_bits(),
                    w.0.x1.to_bits(),
                    w.0.y0.to_bits(),
                    w.0.y1.to_bits()
                ),
                (
                    d.0.x0.to_bits(),
                    d.0.x1.to_bits(),
                    d.0.y0.to_bits(),
                    d.0.y1.to_bits()
                ),
                "{label} range {a}..{b}"
            );
        }
    }
    let (wi, di) = (
        wf.inline_range_boxes(mid_a, mid_b),
        df.inline_range_boxes(mid_a, mid_b),
    );
    assert_eq!(wi.len(), di.len(), "{label} inline len");
    for (w, d) in wi.iter().zip(&di) {
        assert_eq!(
            (
                w.x0.to_bits(),
                w.x1.to_bits(),
                w.y0.to_bits(),
                w.y1.to_bits()
            ),
            (
                d.x0.to_bits(),
                d.x1.to_bits(),
                d.y0.to_bits(),
                d.y1.to_bits()
            ),
            "{label} inline"
        );
    }
    // A11y waiting line handler (when wrapped) covers the full UTF-8 run with valid boundaries.
    let piece = wf.piece_at(ms);
    if pl.paragraphs[piece.index].is_fixed_wrap() {
        let mut cursor = piece.start;
        let handled = pl.for_each_waiting_a11y_line(&piece, |s, e, _, _, _, _, _, _| {
            assert!(doc.is_char_boundary(s) && doc.is_char_boundary(e));
            cursor = e;
            true
        });
        assert!(handled);
        assert_eq!(cursor, piece.end);
    }
}

#[test]
fn distant_accented_latin1_rows_defer_on_open_and_narrow_resize_with_exact_parity() {
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let scale = 1.25_f32;
    let w680 = Some(680.0 * scale);
    let w1440 = Some(1_440.0 * scale);

    // 1. Issue #9251 short case (1024 rows, repeats = 2): 960 distant `café` rows stay deferred.
    let words2 = "words here. ".repeat(2);
    let (short_doc, short_ranges) = build_rows(1_024, "\n", |i| {
        let label = if i >= 64 { "café" } else { "cafe" };
        format!("A_{i:06} {words2}{label} end.")
    });
    let mut ts_s = local_ts();
    let TextLayout::Paragraphs(pl_s) = ts_s.layout_text(
        &editor_input(&short_doc, style),
        true,
        scale,
        w680,
        Alignment::Start,
        None,
    ) else {
        panic!("expected ParagraphLayout");
    };
    assert!(pl_s.waiting(), "short accented doc must stay waiting");
    let shaped_s = pl_s.paragraphs.iter().filter(|p| p.is_shaped()).count();
    assert!(
        shaped_s <= EAGER_START + EAGER_END + 2,
        "expected <= 30 shaped, got {shaped_s}"
    );
    assert!(
        !pl_s.piece_at(short_ranges[500].0).shaped,
        "row 500 must be deferred"
    );
    let dr_s = drain_clone(&pl_s);
    assert_eq!(pl_s.total_visual_lines(), dr_s.total_visual_lines());
    assert_eq!(pl_s.height.to_bits(), dr_s.height.to_bits());
    assert_eq!(pl_s.width.to_bits(), dr_s.width.to_bits());
    assert_row_parity(&pl_s, &dr_s, &short_doc, short_ranges[500], "short-500");

    // 2. Issue #9251 long case (repeats = 9): wide 1440 -> narrow 680 resize keeps rows deferred.
    let words9 = "words here. ".repeat(9);
    let (long_doc, long_ranges) = build_rows(256, "\n", |i| {
        let label = if i >= 64 {
            "café résumé naïve"
        } else {
            "cafe resume naive"
        };
        format!("A_{i:06} {words9}{label} end.")
    });
    let mut ts_l = local_ts();
    let TextLayout::Paragraphs(pl_wide) = ts_l.layout_text(
        &editor_input(&long_doc, style),
        true,
        scale,
        w1440,
        Alignment::Start,
        None,
    ) else {
        panic!("expected wide ParagraphLayout");
    };
    assert!(
        !pl_wide.piece_at(long_ranges[128].0).shaped,
        "wide row 128 must defer"
    );
    let shaped_before_narrow = ts_l.shaped;
    let TextLayout::Paragraphs(pl_nar) = ts_l.layout_text(
        &editor_input(&long_doc, style),
        true,
        scale,
        w680,
        Alignment::Start,
        Some(&TextLayout::Paragraphs(Rc::clone(&pl_wide))),
    ) else {
        panic!("expected narrow ParagraphLayout");
    };
    assert!(
        !pl_nar.piece_at(long_ranges[128].0).shaped,
        "narrow row 128 must stay deferred"
    );
    assert!(
        ts_l.shaped - shaped_before_narrow <= (EAGER_START + EAGER_END + 2) as u32,
        "narrow resize shaped too many rows: {}",
        ts_l.shaped - shaped_before_narrow
    );
    let dr_nar = drain_clone(&pl_nar);
    assert_eq!(pl_nar.total_visual_lines(), dr_nar.total_visual_lines());
    assert_eq!(pl_nar.height.to_bits(), dr_nar.height.to_bits());
    assert_row_parity(&pl_nar, &dr_nar, &long_doc, long_ranges[128], "narrow-128");

    // 3. CRLF, trailing `é`, leading `école`, and non-Latin-1 fail-closed (`Ω`, `日本語`).
    for (sep, width, align) in [
        ("\n", Some(260.0), Alignment::Start),
        ("\r\n", Some(260.0), Alignment::Center),
        ("\r\n", Some(600.0), Alignment::Right),
    ] {
        let (doc, ranges) = build_rows(100, sep, |i| {
            format!("école ligne {i:03} naïve façade Tété café")
        });
        let mut ts = local_ts();
        let TextLayout::Paragraphs(pl) =
            ts.layout_text(&editor_input(&doc, style), true, 1.0, width, align, None)
        else {
            panic!("expected ParagraphLayout");
        };
        assert!(
            !pl.piece_at(ranges[50].0).shaped,
            "row 50 must defer ({align:?} {width:?})"
        );
        let dr = drain_clone(&pl);
        assert_eq!(pl.total_visual_lines(), dr.total_visual_lines());
        assert_eq!(pl.height.to_bits(), dr.height.to_bits());
        assert_row_parity(
            &pl,
            &dr,
            &doc,
            ranges[50],
            &format!("edge-{align:?}-{width:?}"),
        );
    }

    // Greek / CJK and mutable-punctuation Latin-1 rows fail closed and stay eager.
    let (fail_doc, fail_ranges) = build_rows(100, "\n", |i| {
        if i % 2 == 0 {
            format!("row {i:03} café Ω")
        } else {
            format!("row {i:03} café -> bar")
        }
    });
    let mut ts_f = local_ts();
    let TextLayout::Paragraphs(pl_f) = ts_f.layout_text(
        &editor_input(&fail_doc, style),
        true,
        1.0,
        Some(600.0),
        Alignment::Start,
        None,
    ) else {
        panic!("expected ParagraphLayout");
    };
    assert!(
        !pl_f.waiting(),
        "Greek/contextual-punct Latin-1 rows must remain eager"
    );
    assert_eq!(pl_f.paragraphs.len(), fail_ranges.len());
}

#[test]
fn deferred_latin1_with_opentype_features_and_arrow_ligatures_matches_shaped_layout() {
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let feature_sets: &[(&str, &[([u8; 4], u16)])] = &[
        ("default", &[]),
        ("ss05", &[(*b"ss05", 1)]),
        ("ss06", &[(*b"ss06", 1)]),
        ("tnum", &[(*b"tnum", 1)]),
        ("dlig", &[(*b"dlig", 1)]),
        ("calt", &[(*b"calt", 1)]),
    ];
    let rows = ["é x=>x", "é x->x", "é *I", "é simple", "café 0123456789"];
    for row in rows {
        let (doc, ranges) = build_rows(112, "\n", |_| row.to_owned());
        for &(tag_name, feats) in feature_sets {
            let mut input = editor_input(&doc, style);
            input.element_features = feats;
            let mut ts = local_ts();
            let TextLayout::Paragraphs(pl) =
                ts.layout_text(&input, true, 1.333, Some(610.0), Alignment::Start, None)
            else {
                panic!("expected ParagraphLayout");
            };
            let dr = drain_clone(&pl);
            assert_eq!(pl.total_visual_lines(), dr.total_visual_lines(), "{row} {tag_name} lines");
            assert_eq!(pl.height.to_bits(), dr.height.to_bits(), "{row} {tag_name} height");
            assert_eq!(pl.width.to_bits(), dr.width.to_bits(), "{row} {tag_name} width");
            assert_row_parity(&pl, &dr, &doc, ranges[45], &format!("{row}-{tag_name}"));
        }
    }

    // Additional scales (1.0x, 1.25x, 1.333x) and narrow wrapping width for `é x=>x` + `ss05=1`,
    // plus pure ASCII `x=>x` parity with `ss05=1`.
    for row in ["é x=>x", "x=>x"] {
        let (doc, ranges) = build_rows(112, "\n", |_| row.to_owned());
        for &(scale, max_w) in &[(1.0_f32, 610.0_f32), (1.25, 610.0), (1.333, 40.0)] {
            let ss05 = [(*b"ss05", 1)];
            let mut input = editor_input(&doc, style);
            input.element_features = &ss05;
            let mut ts = local_ts();
            let TextLayout::Paragraphs(pl) =
                ts.layout_text(&input, true, scale, Some(max_w * scale), Alignment::Start, None)
            else {
                panic!("expected ParagraphLayout");
            };
            let dr = drain_clone(&pl);
            assert_eq!(pl.total_visual_lines(), dr.total_visual_lines(), "{row} {scale} {max_w}");
            assert_eq!(pl.height.to_bits(), dr.height.to_bits(), "{row} {scale} {max_w}");
            if row == "x=>x" && max_w > 40.0 {
                // Wide plain-ASCII `!can_shape` rows (`=>`) intentionally stay deferred on initial
                // open with `AsciiLine::one_line_with_pairs`'s conservative `max_x_advance` upper
                // bound (`lazy/ascii.rs:623-640`), while `assert_row_parity` verifies exact geometry.
                assert!(!pl.piece_at(ranges[45].0).shaped, "{row} {scale} {max_w} should defer");
                let ascii = ts.ascii_line_with(style, scale, false, &ss05).expect("ascii");
                assert!(
                    ascii.one_line_with_pairs_exact(row, Some(max_w * scale), 0.0, true, None).is_none(),
                    "{row} {scale} {max_w} must fail closed for exact width",
                );
                let (_, expected_bound) = ascii
                    .one_line_with_pairs(row, Some(max_w * scale), 0.0, true, None)
                    .expect("conservative bound");
                assert_eq!(pl.width.to_bits(), expected_bound.to_bits(), "{row} {scale} {max_w} bound");
                assert!(dr.width <= pl.width && pl.width <= max_w * scale, "{row} {scale} {max_w} range");
            } else {
                assert_eq!(pl.width.to_bits(), dr.width.to_bits(), "{row} {scale} {max_w}");
            }
            assert_row_parity(&pl, &dr, &doc, ranges[45], &format!("{row}-{scale}-{max_w}"));
        }
    }

    // Plain Latin-1 without ligature-enabling punctuation still defers (no perf regression).
    let (plain_doc, plain_ranges) = build_rows(112, "\n", |_| "é café".to_owned());
    let mut ts = local_ts();
    let TextLayout::Paragraphs(pl_plain) = ts.layout_text(
        &editor_input(&plain_doc, style),
        true,
        1.333,
        Some(610.0),
        Alignment::Start,
        None,
    ) else {
        panic!("expected ParagraphLayout");
    };
    assert!(!pl_plain.piece_at(plain_ranges[45].0).shaped, "plain Latin-1 row must still defer");
    let dr_plain = drain_clone(&pl_plain);
    assert_row_parity(&pl_plain, &dr_plain, &plain_doc, plain_ranges[45], "plain-cafe");
}

#[test]
fn deferred_latin1_bracket_contextual_rules_defer_when_unmatched_and_match_parity() {
    let style = TextStyle::new(14.0, 400.0).lh(20.0);

    // Lowercase bracketed rows whose Inter `calt` neighbour rules cannot match must defer at
    // 610 px and keep exact 0-ULP parity across 610 -> 92 -> 610 resizes.
    for (label, doc, ranges) in [
        {
            let (d, r) = build_rows(112, "\n", |i| format!("row {i:03} a[tea]m école"));
            ("ateam", d, r)
        },
        {
            let (d, r) = build_rows(112, "\n", |i| {
                format!("{i:06} [draft], café résumé numéro {:06} en cours", 112 - i)
            });
            ("draft-comma", d, r)
        },
    ] {
        let mut ts = local_ts();
        let input = editor_input(&doc, style);
        let TextLayout::Paragraphs(pl_w1) =
            ts.layout_text(&input, true, 1.0, Some(610.0), Alignment::Start, None)
        else {
            panic!("expected ParagraphLayout");
        };
        assert!(!pl_w1.piece_at(ranges[45].0).shaped, "{label} row 45 must defer at 610 px");
        let dr_w1 = drain_clone(&pl_w1);
        assert_eq!(pl_w1.total_visual_lines(), dr_w1.total_visual_lines(), "{label} w1 lines");
        assert_eq!(pl_w1.height.to_bits(), dr_w1.height.to_bits(), "{label} w1 height");
        assert_eq!(pl_w1.width.to_bits(), dr_w1.width.to_bits(), "{label} w1 width");
        assert_row_parity(&pl_w1, &dr_w1, &doc, ranges[45], &format!("{label}-610"));

        let TextLayout::Paragraphs(pl_nar) = ts.layout_text(
            &input,
            true,
            1.0,
            Some(92.0),
            Alignment::Start,
            Some(&TextLayout::Paragraphs(Rc::clone(&pl_w1))),
        ) else {
            panic!("expected ParagraphLayout");
        };
        let dr_nar = drain_clone(&pl_nar);
        assert_eq!(pl_nar.total_visual_lines(), dr_nar.total_visual_lines(), "{label} nar lines");
        assert_eq!(pl_nar.height.to_bits(), dr_nar.height.to_bits(), "{label} nar height");
        assert_eq!(pl_nar.width.to_bits(), dr_nar.width.to_bits(), "{label} nar width");
        assert_row_parity(&pl_nar, &dr_nar, &doc, ranges[45], &format!("{label}-92"));

        let TextLayout::Paragraphs(pl_w2) = ts.layout_text(
            &input,
            true,
            1.0,
            Some(610.0),
            Alignment::Start,
            Some(&TextLayout::Paragraphs(Rc::clone(&pl_nar))),
        ) else {
            panic!("expected ParagraphLayout");
        };
        let dr_w2 = drain_clone(&pl_w2);
        assert_eq!(pl_w2.total_visual_lines(), dr_w2.total_visual_lines(), "{label} w2 lines");
        assert_eq!(pl_w2.height.to_bits(), dr_w2.height.to_bits(), "{label} w2 height");
        assert_eq!(pl_w2.width.to_bits(), dr_w2.width.to_bits(), "{label} w2 width");
        assert_row_parity(&pl_w2, &dr_w2, &doc, ranges[45], &format!("{label}-610-again"));
    }

    // Unsafe bracket/punctuation contexts must stay eager and match shaped output at 0 ULP.
    for (label, row) in [
        ("Draft-comma", "000045 [Draft], café résumé numéro 000067 en cours"),
        ("bracket-A", "000045 [A] café"),
        ("bracket-9", "000045 [9] café"),
        ("upper-before", "row 045 A[tea]m école"),
        ("upper-after", "row 045 a[tea]M école"),
        ("latin1-upper-before", "000045 É[draft]"),
        ("latin1-upper-after", "000045 [draft]É"),
        ("star-I", "é *I"),
    ] {
        let (doc, ranges) = build_rows(112, "\n", |_| row.to_owned());
        let mut ts = local_ts();
        let TextLayout::Paragraphs(pl) = ts.layout_text(
            &editor_input(&doc, style),
            true,
            1.333,
            Some(610.0),
            Alignment::Start,
            None,
        ) else {
            panic!("expected ParagraphLayout");
        };
        assert!(pl.piece_at(ranges[45].0).shaped, "{label} must remain eager");
        let dr = drain_clone(&pl);
        assert_row_parity(&pl, &dr, &doc, ranges[45], label);
    }

    // Controls `[draft] ` (single and double space after `]`) and bracketed rows under optional
    // OpenType features must match shaped output at 0 ULP, with `[9]` staying eager under `tnum=1`.
    for (label, gap) in [("draft-space-1", " "), ("draft-space-2", "  ")] {
        let (sp_doc, sp_ranges) = build_rows(112, "\n", |i| {
            format!("{i:06} [draft]{gap}café résumé numéro {:06} en cours", 112 - i)
        });
        let mut ts = local_ts();
        let TextLayout::Paragraphs(pl_sp) = ts.layout_text(
            &editor_input(&sp_doc, style),
            true,
            1.333,
            Some(610.0),
            Alignment::Start,
            None,
        ) else {
            panic!("expected ParagraphLayout");
        };
        let dr_sp = drain_clone(&pl_sp);
        assert_eq!(pl_sp.total_visual_lines(), dr_sp.total_visual_lines(), "{label} lines");
        assert_eq!(pl_sp.height.to_bits(), dr_sp.height.to_bits(), "{label} height");
        assert_eq!(pl_sp.width.to_bits(), dr_sp.width.to_bits(), "{label} width");
        assert_row_parity(&pl_sp, &dr_sp, &sp_doc, sp_ranges[45], label);
    }

    let feature_sets: &[(&str, &[([u8; 4], u16)])] = &[
        ("default", &[]),
        ("ss05", &[(*b"ss05", 1)]),
        ("ss06", &[(*b"ss06", 1)]),
        ("tnum", &[(*b"tnum", 1)]),
        ("dlig", &[(*b"dlig", 1)]),
        ("calt", &[(*b"calt", 1)]),
    ];
    let (f_doc, f_ranges) = build_rows(112, "\n", |i| format!("{i:06} [draft], café"));
    for &(tag_name, feats) in feature_sets {
        let mut input = editor_input(&f_doc, style);
        input.element_features = feats;
        let mut ts = local_ts();
        let TextLayout::Paragraphs(pl) =
            ts.layout_text(&input, true, 1.333, Some(610.0), Alignment::Start, None)
        else {
            panic!("expected ParagraphLayout");
        };
        let dr = drain_clone(&pl);
        assert_eq!(pl.height.to_bits(), dr.height.to_bits(), "draft-{tag_name} height");
        assert_eq!(pl.width.to_bits(), dr.width.to_bits(), "draft-{tag_name} width");
        assert_row_parity(&pl, &dr, &f_doc, f_ranges[45], &format!("draft-{tag_name}"));
    }
    let (t9_doc, t9_ranges) = build_rows(112, "\n", |_| "000045 [9] café".to_owned());
    let tnum = [(*b"tnum", 1)];
    let mut t9_in = editor_input(&t9_doc, style);
    t9_in.element_features = &tnum;
    let mut ts = local_ts();
    let TextLayout::Paragraphs(pl_t9) =
        ts.layout_text(&t9_in, true, 1.333, Some(610.0), Alignment::Start, None)
    else {
        panic!("expected ParagraphLayout");
    };
    assert!(pl_t9.piece_at(t9_ranges[45].0).shaped, "[9] must stay eager under tnum=1");
    let dr_t9 = drain_clone(&pl_t9);
    assert_row_parity(&pl_t9, &dr_t9, &t9_doc, t9_ranges[45], "bracket-9-tnum");
}
