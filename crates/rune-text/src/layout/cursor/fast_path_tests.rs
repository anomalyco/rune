use super::*;
use parley::layout::Affinity;

fn linear_line_for_cursor(
    layout: &BrokenParagraph,
    at: usize,
    affinity: Affinity,
) -> Option<usize> {
    let n = layout.len();
    if n == 0 { return None; }
    for (li, line) in layout.lines().enumerate() {
        let lr = line.text_range();
        if lr.start > lr.end { continue; }
        if at < lr.end {
            if at == lr.start && li > 0 && affinity == Affinity::Upstream
                && let Some(prev) = layout.get(li - 1) && prev.break_reason() != BreakReason::Explicit
            {
                return Some(li - 1);
            }
            return Some(li);
        }
        if at == lr.end {
            if li + 1 < n {
                if line.break_reason() != BreakReason::Explicit && affinity == Affinity::Upstream {
                    return Some(li);
                }
                continue;
            }
            return Some(li);
        }
    }
    Some(n - 1)
}

fn reference_cursor_geometry(
    cursor: &Cursor,
    layout: &BrokenParagraph,
    size: f32,
) -> BoundingBox {
    let at = cursor.index();
    let Some((_, line)) = line_for_cursor(layout, at, cursor.affinity()) else {
        return BoundingBox::default();
    };
    let (y0, y1) = line_vertical_bounds(&line.metrics());
    let clusters = line_clusters(&line);
    let x = primary_x_on_line(&clusters, layout.is_rtl(), &line, at);
    let mut bb = BoundingBox::new(x, y0 as f32, x + size, y1 as f32);
    if let Some(px) = pill_edge(layout, &line, at) {
        let w = bb.x1 - bb.x0;
        bb.x0 = px;
        bb.x1 = bb.x0 + w;
    }
    bb
}

fn bb_bits(bb: BoundingBox) -> [u32; 4] {
    [bb.x0.to_bits(), bb.y0.to_bits(), bb.x1.to_bits(), bb.y1.to_bits()]
}

#[test]
fn binary_line_for_cursor_and_direct_hit_match_reference_across_all_shapes() {
    let mut ts = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0);

    let ltr_multi = "fi office   \nshort\n\nline with trailing spaces   \n";
    let wrapped = "alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu nu xi omicron";
    let rtl_mixed = "مرحبا Hello 123\nالشحنة world وصلت\nنهاية\n";
    let rtl_pure = "تمام يا أستاذ هذا نص عربي طويل يلتف على أكثر من سطر بدون فواصل صريحة";
    // Independent pre-optimization reference walking `line.runs()` + `Cursor::from_byte_index`.
    fn reference_point_on_plain_line(
        layout: &BrokenParagraph,
        line_ix: usize,
        line: &LineView<'_>,
        x: f32,
    ) -> (usize, Affinity) {
        let rtl = layout.is_rtl();
        let (m, r) = (line.metrics(), line.text_range());
        if r.start == r.end
            && line_ix + 1 == layout.len()
            && line.runs().all(|run| run.visual_clusters().next().is_none())
        {
            let c = Cursor { index: r.start, affinity: Affinity::Downstream };
            return (c.index(), c.affinity());
        }
        if line_has_mixed_dir(line, rtl) {
            let clusters = line_clusters(line);
            let stops = line_stops(&clusters, rtl, line);
            let chosen = if x <= stops[0].1 {
                stops[0].0
            } else if x >= stops.last().unwrap().1 {
                stops.last().unwrap().0
            } else {
                stops
                    .windows(2)
                    .find_map(|w| {
                        (x <= w[1].1).then(|| {
                            if x - w[0].1 <= (w[1].1 - w[0].1) * 0.5 { w[0].0 } else { w[1].0 }
                        })
                    })
                    .unwrap_or_else(|| stops.last().unwrap().0)
            };
            let c = Cursor::from_byte_index(layout, chosen, trailing_affinity(layout, line, line_ix, chosen));
            return (c.index(), c.affinity());
        }
        let explicit_start = || {
            if line.break_reason() == BreakReason::Explicit && r.end > r.start {
                layout.cluster_at_byte( r.end - 1).map(|c| c.text_range().start)
            } else {
                None
            }
        };
        if x <= m.inline_min_coord + m.offset {
            let c = if rtl {
                if let Some(s) = explicit_start() {
                    Cursor::from_byte_index(layout, s, Affinity::Downstream)
                } else {
                    Cursor::from_byte_index(layout, r.end, Affinity::Upstream)
                }
            } else {
                Cursor::from_byte_index(layout, r.start, Affinity::Downstream)
            };
            return (c.index(), c.affinity());
        }
        for run in line.runs() {
            let mut cx = run_start_x(&run);
            for cl in run.visual_clusters() {
                let adv = cl.advance();
                if x <= cx + adv {
                    let leading = cluster_leading_half(x, cx, adv);
                    let (idx, aff) = if cl.is_rtl() {
                        if cl.is_hard_line_break() {
                            (cl.text_range().start, Affinity::Downstream)
                        } else if leading {
                            (cl.text_range().end, Affinity::Upstream)
                        } else {
                            (cl.text_range().start, Affinity::Downstream)
                        }
                    } else if leading || cl.is_hard_line_break() {
                        (cl.text_range().start, Affinity::Downstream)
                    } else {
                        (cl.text_range().end, Affinity::Upstream)
                    };
                    let c = Cursor::from_byte_index(layout, idx, aff);
                    return (c.index(), c.affinity());
                }
                cx += adv;
            }
        }
        let c = if rtl {
            Cursor::from_byte_index(layout, r.start, Affinity::Downstream)
        } else if let Some(s) = explicit_start() {
            Cursor::from_byte_index(layout, s, Affinity::Downstream)
        } else {
            Cursor::from_byte_index(layout, r.end, Affinity::Upstream)
        };
        (c.index(), c.affinity())
    }

    let emoji_lig = "fi fl 👨‍👩‍👧‍👦 café 👍🏽\nnext line\n";
    let empty = "";
    let neg_track_text = "tight tracking across multiple runs\nsecond line";
    let neg_track_style = TextStyle::new(14.0, 400.0).tracking(-6.0);

    let layouts: Vec<(&str, Rc<BrokenParagraph>, usize)> = vec![
        ("ltr_multi", ts.layout_rich(ltr_multi, &[], style, 2.0, Some(600.0)), ltr_multi.len()),
        ("wrapped", ts.layout_rich(wrapped, &[], style, 2.0, Some(150.0)), wrapped.len()),
        ("rtl_mixed", ts.layout_rich_with(rtl_mixed, &[], style, 2.0, Some(600.0), RichLayoutOptions::new().direction(Direction::Auto)), rtl_mixed.len()),
        ("rtl_pure", ts.layout_rich_with(rtl_pure, &[], style, 2.0, Some(220.0), RichLayoutOptions::new().direction(Direction::Auto)), rtl_pure.len()),
        ("emoji_lig", ts.layout_rich(emoji_lig, &[], style, 2.0, Some(600.0)), emoji_lig.len()),
        ("neg_track", ts.layout_rich(neg_track_text, &[], neg_track_style, 2.0, Some(600.0)), neg_track_text.len()),
        ("empty", ts.layout_rich(empty, &[], style, 2.0, Some(300.0)), empty.len()),
        (
            "inline_box_only_line",
            ts.layout_inline_with(
                "top\n\nbottom",
                &[],
                &[InlineBoxRun { at: 4, slot: InlineBox::new(36.0, 16.0), child: 0 }],
                style,
                1.0,
                Some(200.0),
                RichLayoutOptions::default(),
            ),
            "top\n\nbottom".len(),
        ),
    ];

    for (label, l, text_len) in &layouts {
        // Verify binary-search `line_for_cursor` matches linear scan on every byte + past EOF.
        for byte in 0..=(text_len + 2) {
            for aff in [Affinity::Downstream, Affinity::Upstream] {
                let got = line_for_cursor(l, byte, aff).map(|(i, _)| i);
                let want = linear_line_for_cursor(l, byte, aff);
                assert_eq!(got, want, "{label}: line_for_cursor mismatch at byte={byte} aff={aff:?}");
            }
        }

        // Verify `byte_and_affinity_from_point_on_line` matches the independent reference across all x.
        if l.inline_boxes().next().is_none() {
            let max_x = l.full_width().max(l.width()) + 40.0;
            for li in 0..l.len() {
                let line = l.get(li).unwrap();
                for step in 0..=32 {
                    let x = -20.0 + (max_x + 20.0) * (step as f32 / 32.0);
                    let direct = byte_and_affinity_from_point_on_line(l, li, &line, x);
                    let reference = reference_point_on_plain_line(l, li, &line, x);
                    assert_eq!(direct, reference, "{label}: line={li} x={x:.2} mismatch");
                }
            }
        }
    }
}

#[test]
fn unidirectional_primary_x_matches_full_scan_zero_ulp_across_matrix() {
    let mut ts = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0);

    let runs_text = "ab".repeat(64);
    let runs_spans: Vec<Span> = (0..64)
        .map(|i| {
            let s = i * 2;
            Span::new(s, s + 2)
                .weight(if i % 2 == 0 { 400.0 } else { 700.0 })
                .size(if i % 2 == 0 { 14.0 } else { 15.0 })
        })
        .collect();

    let cases: Vec<(&str, &str, &[Span], Option<f32>, RichLayoutOptions)> = vec![
        ("ltr_unwrapped", "hello world caret fast path", &[], None, RichLayoutOptions::default()),
        ("ltr_wrapped", "alpha beta gamma delta epsilon zeta eta theta iota kappa", &[], Some(140.0), RichLayoutOptions::default()),
        ("rtl_pure_unwrapped", "مرحبا بكم في النص العربي الطويل", &[], None, RichLayoutOptions::new().direction(Direction::Auto)),
        ("rtl_pure_wrapped", "تمام يا أستاذ هذا نص عربي طويل يلتف على أكثر من سطر", &[], Some(160.0), RichLayoutOptions::new().direction(Direction::Auto)),
        ("mixed_bidi_ltr_isolates", "abc \u{2067}مرحبا 123\u{2069} def \u{2066}XYZ\u{2069} \u{2068}שלום\u{2069} end", &[], None, RichLayoutOptions::default()),
        ("mixed_bidi_rtl_isolates", "مرحبا \u{2066}Hello 123\u{2069} العالم \u{2068}world\u{2069}", &[], Some(180.0), RichLayoutOptions::new().direction(Direction::Auto)),
        ("styled_64_runs", &runs_text, &runs_spans, None, RichLayoutOptions::default()),
        ("combining_marks", "e\u{0301} a\u{0308}\u{0323} cafe\u{0301} n\u{0303}", &[], None, RichLayoutOptions::default()),
        ("emoji_zwj", "👨‍👩‍👧‍👦 👍🏽 🏳️‍🌈 a", &[], None, RichLayoutOptions::default()),
        ("ligatures", "fi fl ffi ffl office", &[], None, RichLayoutOptions::default()),
        ("tabs", "\tfoo\tbar\t", &[], None, RichLayoutOptions::default()),
        ("crlf_lf", "abc\r\ndef\r\n\r\nghi\n", &[], None, RichLayoutOptions::default()),
        ("trailing_spaces", "hello   \nworld   ", &[], Some(180.0), RichLayoutOptions::default()),
        ("empty", "", &[], None, RichLayoutOptions::default()),
        ("empty_lines", "\n\n", &[], None, RichLayoutOptions::default()),
    ];

    for scale in [1.0_f32, 1.25, 1.5, 2.0] {
        let caret_size = 1.5 * scale;
        for (label, text, spans, max_w, opts) in &cases {
            let l = ts.layout_rich_with(text, spans, style, scale, max_w.map(|w| w * scale), *opts);
            if *label == "styled_64_runs" {
                assert!(
                    l.get(0).unwrap().runs().count() >= 64,
                    "scale={scale}: styled_64_runs must produce >= 64 runs"
                );
            }
            for byte in 0..=text.len() {
                for aff in [Affinity::Downstream, Affinity::Upstream] {
                    let c = Cursor::from_byte_index(&l, byte, aff);
                    let got = cursor_geometry(&c, &l, caret_size);
                    let want = reference_cursor_geometry(&c, &l, caret_size);
                    assert_eq!(
                        bb_bits(got),
                        bb_bits(want),
                        "{label} scale={scale} byte={byte} aff={aff:?}: got={got:?} want={want:?}"
                    );
                    if let Some((_, line)) = line_for_cursor(&l, byte, aff) {
                        let px_got = primary_x(&l, &line, byte);
                        let px_want = primary_x_on_line(&line_clusters(&line), l.is_rtl(), &line, byte);
                        assert_eq!(
                            px_got.to_bits(),
                            px_want.to_bits(),
                            "{label} scale={scale} raw primary_x byte={byte} aff={aff:?}: got={px_got} want={px_want}"
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn unidirectional_primary_x_early_exits_in_constant_visits() {
    let mut ts = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0);

    // 1. 4,096-byte single-line LTR: byte 1 visits exactly 1 cluster and 1 run start.
    let long_ltr = "a".repeat(4096);
    let l_ltr = ts.layout_rich(&long_ltr, &[], style, 2.0, None);
    let line_ltr = l_ltr.get(0).unwrap();
    take_primary_x_cluster_visits();
    take_primary_x_run_start_visits();
    let x_ltr = primary_x(&l_ltr, &line_ltr, 1);
    assert_eq!(take_primary_x_cluster_visits(), 1, "byte 1 on 4,096 B LTR must visit 1 cluster");
    assert_eq!(take_primary_x_run_start_visits(), 1, "byte 1 on 4,096 B LTR must visit 1 run start");
    assert_eq!(
        x_ltr.to_bits(),
        primary_x_on_line(&line_clusters(&line_ltr), false, &line_ltr, 1).to_bits()
    );

    // 2. 64 alternating styled LTR runs: byte 1 and byte 2 visit <= 2 clusters and 1 run start.
    let multi_text = "abcd".repeat(64);
    let spans: Vec<Span> = (0..64)
        .map(|i| {
            let s = i * 4;
            Span::new(s, s + 4)
                .weight(if i % 2 == 0 { 400.0 } else { 700.0 })
                .size(if i % 2 == 0 { 14.0 } else { 15.0 })
        })
        .collect();
    let l_runs = ts.layout_rich(&multi_text, &spans, style, 2.0, None);
    let line_runs = l_runs.get(0).unwrap();
    assert!(line_runs.runs().count() >= 64, "expected >= 64 runs, got {}", line_runs.runs().count());
    for byte in [1usize, 2usize] {
        take_primary_x_cluster_visits();
        take_primary_x_run_start_visits();
        let x = primary_x(&l_runs, &line_runs, byte);
        let cl_visits = take_primary_x_cluster_visits();
        let run_visits = take_primary_x_run_start_visits();
        assert!(cl_visits <= 2, "64 runs byte={byte}: expected <= 2 cluster visits, got {cl_visits}");
        assert_eq!(run_visits, 1, "64 runs byte={byte}: expected 1 run_start visit, got {run_visits}");
        assert_eq!(
            x.to_bits(),
            primary_x_on_line(&line_clusters(&line_runs), false, &line_runs, byte).to_bits()
        );
    }

    // 3. Pure RTL logical end (visually leftmost cluster): visits exactly 1 cluster and 1 run start.
    let long_rtl = "م".repeat(512);
    let l_rtl = ts.layout_rich_with(
        &long_rtl,
        &[],
        style,
        2.0,
        None,
        RichLayoutOptions::new().direction(Direction::Auto),
    );
    assert!(l_rtl.is_rtl(), "expected pure RTL layout");
    assert_eq!(l_rtl.len(), 1);
    let line_rtl = l_rtl.get(0).unwrap();
    take_primary_x_cluster_visits();
    take_primary_x_run_start_visits();
    let x_rtl = primary_x(&l_rtl, &line_rtl, long_rtl.len());
    assert_eq!(take_primary_x_cluster_visits(), 1, "logical end of pure RTL must visit 1 cluster");
    assert_eq!(take_primary_x_run_start_visits(), 1, "logical end of pure RTL must visit 1 run start");
    assert_eq!(
        x_rtl.to_bits(),
        primary_x_on_line(&line_clusters(&line_rtl), true, &line_rtl, long_rtl.len()).to_bits()
    );
}

#[test]
fn auto_direction_mixed_paragraph_carets_use_per_paragraph_direction() {
    let mut ts = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0);
    let text = "Hello\nمرحبا";
    let l = ts.layout_rich_with(
        text,
        &[],
        style,
        2.0,
        Some(400.0),
        RichLayoutOptions::new().direction(Direction::Auto),
    );
    assert_eq!(l.len(), 2);
    assert!(!l.is_rtl(), "paragraph 0 (Hello) is LTR");

    // Paragraph 0 (LTR): byte 0 sits left of byte 5.
    let c_h0 = cursor_geometry(&Cursor::from_byte_index(&l, 0, Affinity::Downstream), &l, 2.0);
    let c_h5 = cursor_geometry(&Cursor::from_byte_index(&l, 5, Affinity::Upstream), &l, 2.0);
    assert!(c_h0.x0 < c_h5.x0, "LTR paragraph 0 caret must advance left-to-right: {c_h0:?} vs {c_h5:?}");

    // Paragraph 1 (RTL): byte 6 (logical start of "مرحبا") sits RIGHT of byte text.len() (logical end).
    let p1_start = "Hello\n".len();
    let c_r0 = cursor_geometry(&Cursor::from_byte_index(&l, p1_start, Affinity::Downstream), &l, 2.0);
    let c_r1 = cursor_geometry(&Cursor::from_byte_index(&l, text.len(), Affinity::Upstream), &l, 2.0);
    assert!(
        c_r0.x0 > c_r1.x0,
        "RTL paragraph 1 caret must advance right-to-left: start={c_r0:?} end={c_r1:?}",
    );

    // Hit-testing far right on paragraph 1 lands at logical start (`p1_start`), far left at logical end.
    let mid_y = (c_r0.y0 + c_r0.y1) * 0.5;
    let hit_right = cursor_from_point(&l, c_r0.x0 + 20.0, mid_y);
    let hit_left = cursor_from_point(&l, 0.0, mid_y);
    assert_eq!(hit_right.index(), p1_start, "right edge of RTL paragraph 1 hits logical start");
    assert_eq!(hit_left.index(), text.len(), "left edge of RTL paragraph 1 hits logical end");
}