//! Regression tests for pass-local reuse of repeated fixed-wrap rows during deferred fill (#9399).

#![forbid(unsafe_code)]

use std::time::Duration;

use crate::Affinity;

use super::layout::rebreak_reuse::without_fresh_row_reuse;
use super::*;

const INTER: &[u8] = include_bytes!("../../../rune/assets/Inter-Regular.ttf");
const PLEX: &[u8] = include_bytes!("../../../rune/assets/IBMPlexMono-Regular.ttf");

fn local_text_system() -> TextSystem {
    TextSystem::new_local(&[INTER, PLEX], ("Inter", "IBM Plex Mono"))
}

fn editor_input<'a>(content: &'a str, spans: &'a [Span], style: TextStyle) -> TextInput<'a> {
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

fn grouped_wrapped_lines(count: usize, group: usize) -> Vec<String> {
    (0..count)
        .map(|i| {
            format!(
                "Status {:04} The quick brown fox gets on the same train today and tomorrow at noon",
                i / group,
            )
        })
        .collect()
}

fn build_doc(lines: &[String]) -> (String, Vec<(usize, usize)>) {
    let mut doc = String::new();
    let mut ranges = Vec::with_capacity(lines.len());
    for (i, line) in lines.iter().enumerate() {
        if i > 0 {
            doc.push('\n');
        }
        let s = doc.len();
        doc.push_str(line);
        ranges.push((s, doc.len()));
    }
    (doc, ranges)
}

fn eager_oracle(
    doc: &str,
    style: TextStyle,
    scale: f32,
    max_width: Option<f32>,
    align: Alignment,
) -> Rc<ParagraphLayout> {
    let mut ts = local_text_system();
    let spec = TextInput { by_line: true, ..editor_input(doc, &[], style) };
    let pl = without_fresh_row_reuse(|| {
        expect_paragraphs(ts.layout_text(&spec, false, scale, max_width, align, None))
    });
    assert!(!pl.waiting(), "proportional by_line oracle must be non-deferred");
    pl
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

fn sample_rows(ranges: &[(usize, usize)], indices: &[usize]) -> Vec<usize> {
    let mut out = Vec::with_capacity(indices.len() * 3);
    for &i in indices {
        let (s, e) = ranges[i];
        out.push(s);
        out.push(s + (e - s) / 2);
        out.push(e);
    }
    out
}

fn assert_row_parity(a: &types::ResolvedParagraph<'_>, b: &types::ResolvedParagraph<'_>, label: &str) {
    assert_eq!((a.start, a.end), (b.start, b.end), "{label}: range");
    assert_eq!(a.y.to_bits(), b.y.to_bits(), "{label}: y");
    assert_eq!(a.y_frac.to_bits(), b.y_frac.to_bits(), "{label}: y_frac");
    assert_eq!(a.height.to_bits(), b.height.to_bits(), "{label}: height");
    assert_eq!(a.widths[0].to_bits(), b.widths[0].to_bits(), "{label}: width");
    assert_eq!(a.widths[1].to_bits(), b.widths[1].to_bits(), "{label}: full_width");
    assert_eq!(a.line_offset, b.line_offset, "{label}: line_offset");
    assert_eq!(a.flow(), b.flow(), "{label}: flow");
    assert_eq!(a.key, b.key, "{label}: key");
    assert_eq!(a.layout.len(), b.layout.len(), "{label}: visual line count");
    assert_eq!(glyph_bits(&a.layout), glyph_bits(&b.layout), "{label}: glyphs");
}

fn assert_full_parity(actual: &ParagraphLayout, expected: &ParagraphLayout, samples: &[usize], label: &str) {
    assert_eq!(actual.paragraphs.len(), expected.paragraphs.len(), "{label}: paragraph count");
    assert_eq!(actual.height.to_bits(), expected.height.to_bits(), "{label}: height");
    assert_eq!(actual.width.to_bits(), expected.width.to_bits(), "{label}: width");
    assert_eq!(actual.full_width.to_bits(), expected.full_width.to_bits(), "{label}: full_width");
    for (i, (a, b)) in actual.resolved_paragraphs().zip(expected.resolved_paragraphs()).enumerate() {
        assert_row_parity(&a, &b, &format!("{label}: para {i}"));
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

fn find_row_index(layout: &ParagraphLayout, ranges: &[(usize, usize)], idx: usize) -> usize {
    let (s, e) = ranges[idx];
    layout
        .resolved_paragraphs()
        .find(|p| p.start as usize == s && p.end as usize == e)
        .unwrap_or_else(|| panic!("missing unpacked row {idx} ({s}..{e})"))
        .index
}

fn assert_waiting_fixed_wrap_single(p: &Paragraph, idx: usize) {
    assert!(
        !p.is_shaped() && !p.is_run() && p.is_fixed_wrap() && p.lines > 1,
        "row {idx} must be an unpacked waiting fixed-wrap paragraph",
    );
}

#[test]
fn wrapped_fill_reuses_middle_viewport_matches_eager_and_isolates_edits() {
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let width = Some(180.0);
    let mut lines = grouped_wrapped_lines(180, 12);
    let (doc, ranges) = build_doc(&lines);
    let cold = eager_oracle(&doc, style, 1.0, width, Alignment::Start);
    assert!(cold.paragraphs[18].layout.len() > 1, "expected wrapped row 18");

    let mut ts = local_text_system();
    let mut pl = expect_paragraphs(ts.layout_text(&editor_input(&doc, &[], style), true, 1.0, width, Alignment::Start, None));
    assert!(
        pl.waiting() && pl.paragraphs.iter().any(|p| !p.is_shaped() && p.is_run() && p.is_fixed_wrap()),
        "wrapped rows must defer as fixed_wrap runs",
    );

    // Fill a middle viewport spanning rows 18..30 (two distinct groups of 12) first.
    let (y18, y29, h29) = {
        let r18 = cold.resolved_paragraphs().nth(18).expect("cold row 18");
        let r29 = cold.resolved_paragraphs().nth(29).expect("cold row 29");
        (r18.y, r29.y, r29.height)
    };
    let shaped_before = ts.shaped;
    let _ = types::take_cache_cost_scans();
    let moved = ts
        .fill_paragraphs_in_place(&mut pl, Duration::MAX, (y18 + 1.0, y29 + h29 - 1.0), 0.0)
        .expect("middle viewport fill");
    assert!(!moved, "integral fixed-wrap partial fill must not move heights");
    assert!(pl.waiting(), "rows outside middle viewport must remain waiting");
    assert_eq!(types::take_cache_cost_scans(), 0, "partial wrapped fill must stay O(1) for cache_cost");
    assert_eq!(pl.cache_cost_fast(), pl.cache_cost_parts_uncounted().0, "partial fill cache_cost parity");
    let shaped_delta = ts.shaped - shaped_before;
    assert!(shaped_delta <= 4, "expected <= 4 shapes for 12 rows across 2 groups, got {shaped_delta}");

    let i18 = find_row_index(&pl, &ranges, 18);
    let i24 = find_row_index(&pl, &ranges, 24);
    assert!(!Rc::ptr_eq(&pl.paragraphs[i18].layout, &pl.paragraphs[i24].layout), "distinct groups must not share");
    for idx in 18..30 {
        let pi = find_row_index(&pl, &ranges, idx);
        let a = pl.resolved_paragraphs().nth(pi).expect("partial row");
        let b = cold.resolved_paragraphs().nth(idx).expect("cold row");
        assert!(a.is_shaped() && a.layout.len() > 1, "row {idx} must be shaped and wrapped");
        assert_row_parity(&a, &b, &format!("partial-row-{idx}"));
        let want = if idx < 24 { &pl.paragraphs[i18].layout } else { &pl.paragraphs[i24].layout };
        assert!(Rc::ptr_eq(&pl.paragraphs[pi].layout, want), "partial row {idx} must share its group Rc");
    }

    // Drain remaining waiting rows and verify full parity and sharing within a drained group.
    let _ = types::take_cache_cost_scans();
    let moved_drain = ts
        .fill_paragraphs_in_place(&mut pl, Duration::MAX, (0.0, f32::INFINITY), f32::INFINITY)
        .expect("drain fill");
    assert!(!moved_drain, "drain must not move heights");
    assert!(!pl.waiting(), "drain must settle every waiting row");
    assert_eq!(types::take_cache_cost_scans(), 0, "drain must stay O(1) for cache_cost");
    assert_eq!(pl.cache_cost_fast(), pl.cache_cost_parts_uncounted().0, "drained cache_cost parity");
    assert!(Rc::ptr_eq(&pl.paragraphs[18].layout, &pl.paragraphs[19].layout), "rows 18 and 19 stay shared");
    assert!(!Rc::ptr_eq(&pl.paragraphs[18].layout, &pl.paragraphs[24].layout), "row 24 stays separate");
    for idx in 49..60 {
        assert!(Rc::ptr_eq(&pl.paragraphs[48].layout, &pl.paragraphs[idx].layout), "drained group row {idx} shares");
    }
    let samples = sample_rows(&ranges, &[0, 4, 17, 18, 19, 24, 48, 59, 155, 179]);
    assert_full_parity(&pl, &cold, &samples, "drained-vs-eager");

    // Edit one shared row while holding the original snapshot.
    let snap = Rc::clone(&pl);
    let shared_rc = Rc::clone(&snap.paragraphs[18].layout);
    let snap_18_glyphs = glyph_bits(&snap.paragraphs[18].layout);
    lines[18] = "Status 9999 Edited wrapped message with different words on every line today at noon".to_owned();
    let (doc_ed, ranges_ed) = build_doc(&lines);
    let edited = expect_paragraphs(ts.layout_text(
        &editor_input(&doc_ed, &[], style),
        true,
        1.0,
        width,
        Alignment::Start,
        Some(&TextLayout::Paragraphs(Rc::clone(&snap))),
    ));
    assert!(!Rc::ptr_eq(&edited.paragraphs[18].layout, &shared_rc), "edited row 18 must detach");
    for idx in 19..24 {
        assert!(Rc::ptr_eq(&edited.paragraphs[idx].layout, &shared_rc), "untouched sibling {idx} keeps shared Rc");
    }
    assert!(Rc::ptr_eq(&snap.paragraphs[18].layout, &shared_rc), "snapshot row 18 must stay unchanged");
    assert_eq!(glyph_bits(&snap.paragraphs[18].layout), snap_18_glyphs);
    let cold_ed = eager_oracle(&doc_ed, style, 1.0, width, Alignment::Start);
    let samples_ed = sample_rows(&ranges_ed, &[17, 18, 19, 24, 179]);
    assert_full_parity(&edited, &cold_ed, &samples_ed, "edited-vs-eager");
}

#[test]
fn wrapped_fill_reuses_across_start_center_and_end_alignments() {
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let width = Some(180.0);
    let lines = grouped_wrapped_lines(120, 12);
    let (doc, ranges) = build_doc(&lines);
    let samples = sample_rows(&ranges, &[0, 12, 18, 23, 24, 35, 119]);

    for align in [Alignment::Start, Alignment::Center, Alignment::End] {
        let cold = eager_oracle(&doc, style, 1.0, width, align);
        for in_place in [false, true] {
            let label = format!("{align:?}-{}", if in_place { "in_place" } else { "shared" });
            let mut ts = local_text_system();
            let mut pl = expect_paragraphs(ts.layout_text(&editor_input(&doc, &[], style), true, 1.0, width, align, None));
            assert!(
                pl.waiting() && pl.paragraphs.iter().any(|p| !p.is_shaped() && p.is_run() && p.is_fixed_wrap()),
                "{label}: expected deferred fixed_wrap run",
            );
            let moved = if in_place {
                ts.fill_paragraphs_in_place(&mut pl, Duration::MAX, (0.0, f32::INFINITY), f32::INFINITY).expect("fill")
            } else {
                let (next, moved) = ts.fill_paragraphs(&pl, Duration::MAX, (0.0, f32::INFINITY), f32::INFINITY).expect("fill");
                pl = next;
                moved
            };
            assert!(!moved && !pl.waiting(), "{label}: drain must succeed without moving");
            assert!(pl.paragraphs[12].layout.len() > 1, "{label}: expected wrapped group");
            for idx in 13..24 {
                assert!(Rc::ptr_eq(&pl.paragraphs[12].layout, &pl.paragraphs[idx].layout), "{label}: group 1 row {idx}");
            }
            assert!(!Rc::ptr_eq(&pl.paragraphs[12].layout, &pl.paragraphs[24].layout), "{label}: distinct groups");
            for idx in 25..36 {
                assert!(Rc::ptr_eq(&pl.paragraphs[24].layout, &pl.paragraphs[idx].layout), "{label}: group 2 row {idx}");
            }
            assert_eq!(pl.cache_cost_fast(), pl.cache_cost_parts_uncounted().0, "{label}: cache_cost parity");
            assert_full_parity(&pl, &cold, &samples, &label);
        }
    }
}

#[test]
fn wrapped_fill_declines_fractional_line_height_inexact_y_and_nonzero_y_frac() {
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let lines = grouped_wrapped_lines(120, 12);
    let (doc, ranges) = build_doc(&lines);

    // 1. Fractional scaled line height must stay unshared.
    let frac_scale = 1.333_f32;
    let frac_w = Some(180.0 * frac_scale);
    let mut ts_frac = local_text_system();
    let mut pl_frac = expect_paragraphs(ts_frac.layout_text(&editor_input(&doc, &[], style), true, frac_scale, frac_w, Alignment::Start, None));
    assert!(
        pl_frac.waiting() && pl_frac.waiting_ascii().expect("ascii").height.fract() != 0.0,
        "expected deferred layout with fractional line height",
    );
    let _ = ts_frac.fill_paragraphs_in_place(&mut pl_frac, Duration::MAX, (0.0, f32::INFINITY), f32::INFINITY).expect("frac fill");
    assert!(!pl_frac.waiting() && pl_frac.paragraphs[18].layout.len() > 1);
    for idx in 12..23 {
        assert!(!Rc::ptr_eq(&pl_frac.paragraphs[idx].layout, &pl_frac.paragraphs[idx + 1].layout), "fractional lh row {idx} must stay unshared");
    }
    let cold_frac = eager_oracle(&doc, style, frac_scale, frac_w, Alignment::Start);
    assert_full_parity(&pl_frac, &cold_frac, &sample_rows(&ranges, &[12, 18, 24, 119]), "frac-lh-vs-eager");

    // 2. `prev_exact_int_y == false` disables wrapped fill reuse.
    let width = Some(180.0);
    let mut ts_inexact = local_text_system();
    let pl = expect_paragraphs(ts_inexact.layout_text(&editor_input(&doc, &[], style), true, 1.0, width, Alignment::Start, None));
    assert!(pl.waiting());
    let mut raw_inexact = (*pl).clone();
    raw_inexact.keyed.as_mut().expect("keyed").exact_int_y = false;
    let (filled_inexact, moved_inexact) = ts_inexact
        .fill_paragraphs(&Rc::new(raw_inexact), Duration::MAX, (0.0, f32::INFINITY), f32::INFINITY)
        .expect("inexact fill");
    assert!(!moved_inexact && !filled_inexact.waiting() && filled_inexact.paragraphs[18].layout.len() > 1);
    for idx in 12..23 {
        assert!(
            !Rc::ptr_eq(&filled_inexact.paragraphs[idx].layout, &filled_inexact.paragraphs[idx + 1].layout),
            "inexact_y row {idx} must stay unshared",
        );
    }

    // 3. A waiting wrapped row with `y_frac != 0.0` declines lookup and insertion while siblings share.
    // Use a fresh `TextSystem` so Subcase 2's cached filled layout is not returned.
    let cold = eager_oracle(&doc, style, 1.0, width, Alignment::Start);
    let y18 = cold.resolved_paragraphs().nth(18).expect("cold row 18").y;
    let mut ts_yf = local_text_system();
    let mut pl_yf = expect_paragraphs(ts_yf.layout_text(&editor_input(&doc, &[], style), true, 1.0, width, Alignment::Start, None));
    let _ = ts_yf.fill_paragraphs_in_place(&mut pl_yf, Duration::MAX, (y18 + 1.0, y18 + 2.0), 0.0).expect("unpack");
    let k19 = find_row_index(&pl_yf, &ranges, 19);
    assert_waiting_fixed_wrap_single(&pl_yf.paragraphs[k19], 19);
    let mut raw_yf = (*pl_yf).clone();
    Rc::make_mut(&mut raw_yf.paragraphs)[k19].y_frac = 0.25;
    let (filled_yf, moved_yf) = ts_yf
        .fill_paragraphs(&Rc::new(raw_yf), Duration::MAX, (0.0, f32::INFINITY), f32::INFINITY)
        .expect("y_frac fill");
    assert!(!moved_yf && !filled_yf.waiting());
    assert!(!Rc::ptr_eq(&filled_yf.paragraphs[17].layout, &filled_yf.paragraphs[19].layout), "y_frac row 19 must not reuse");
    assert!(!Rc::ptr_eq(&filled_yf.paragraphs[19].layout, &filled_yf.paragraphs[20].layout), "y_frac row 19 must not insert");
    assert!(Rc::ptr_eq(&filled_yf.paragraphs[16].layout, &filled_yf.paragraphs[17].layout), "zero y_frac prefix still shares");
    assert!(Rc::ptr_eq(&filled_yf.paragraphs[20].layout, &filled_yf.paragraphs[21].layout), "zero y_frac suffix still shares");
    assert_eq!(filled_yf.cache_cost_fast(), filled_yf.cache_cost_parts_uncounted().0, "y_frac cache_cost parity");
}

#[test]
fn wrapped_fill_mid_fill_fractional_shift_detaches_and_preserves_cost() {
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let width = Some(180.0);
    let lines = grouped_wrapped_lines(120, 12);
    let (doc, ranges) = build_doc(&lines);
    let cold = eager_oracle(&doc, style, 1.0, width, Alignment::Start);
    let y18 = cold.resolved_paragraphs().nth(18).expect("cold row 18").y;

    let mut ts = local_text_system();
    let mut pl = expect_paragraphs(ts.layout_text(&editor_input(&doc, &[], style), true, 1.0, width, Alignment::Start, None));
    let _ = ts.fill_paragraphs_in_place(&mut pl, Duration::MAX, (y18 + 1.0, y18 + 2.0), 0.0).expect("unpack");
    assert!(pl.keyed.as_ref().is_some_and(|k| k.exact_int_y), "expected exact_int_y before shift");
    assert!(pl.lazy.as_ref().is_some_and(|l| l.cost_stats.0 == pl.id), "expected valid cost_stats before shift");

    let k17 = find_row_index(&pl, &ranges, 17);
    let k18 = find_row_index(&pl, &ranges, 18);
    let k19 = find_row_index(&pl, &ranges, 19);
    let k25 = find_row_index(&pl, &ranges, 25);
    assert!(pl.paragraphs[k18].is_shaped(), "row 18 must be shaped between 17 and 19");
    assert_waiting_fixed_wrap_single(&pl.paragraphs[k17], 17);
    assert_waiting_fixed_wrap_single(&pl.paragraphs[k19], 19);
    assert_waiting_fixed_wrap_single(&pl.paragraphs[k25], 25);

    // Force `moved = true` on row 25 so fallback placement runs while row 18 introduces a +0.5
    // vertical phase between shared wrapped siblings 12..18 and 19..24.
    let mut raw = (*pl).clone();
    {
        let ps = Rc::make_mut(&mut raw.paragraphs);
        ps[k18].height += 0.5;
        ps[k25].height += 1.0;
    }
    let (filled, moved) = ts
        .fill_paragraphs(&Rc::new(raw), Duration::MAX, (0.0, f32::INFINITY), f32::INFINITY)
        .expect("shift fill");
    assert!(moved && !filled.waiting(), "perturbed row 25 must trigger fallback placement and drain");
    assert_eq!(filled.cache_cost_fast(), filled.cache_cost_parts_uncounted().0, "cost_stats must stay exact after COW split");
    assert!(Rc::ptr_eq(&filled.paragraphs[12].layout, &filled.paragraphs[17].layout), "pre-shift siblings stay shared");
    assert_eq!(filled.paragraphs[17].y_frac, 0.0, "pre-shift sibling keeps integral phase");
    assert!(!Rc::ptr_eq(&filled.paragraphs[17].layout, &filled.paragraphs[19].layout), "post-shift sibling must detach");
    assert!((filled.paragraphs[19].y_frac - 0.5).abs() < 1e-4, "post-shift sibling gets 0.5 fractional phase");
    assert_eq!(
        glyph_bits(&filled.paragraphs[17].layout),
        glyph_bits(&cold.paragraphs[17].layout),
        "COW rebreak of row 19 must not mutate surviving sibling glyphs",
    );
    assert!(!filled.keyed.as_ref().expect("keyed").exact_int_y, "fractional placement clears exact_int_y");
}
