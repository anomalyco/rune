//! Unit, 0-ULP parity, and work-counter tests for the pass-scoped ASCII pair-advance table.

#![forbid(unsafe_code)]

use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use crate::engine::ascii_table::take_pair_delta_lookups;

use super::ascii::PAIR_TABLE_MIN_BYTES;
use super::super::*;
use super::{AsciiFastBreak, AsciiKern, AsciiPairCache, take_pair_table_builds};

const INTER: &[u8] = include_bytes!("../../../../rune/assets/Inter-Regular.ttf");
const PLEX: &[u8] = include_bytes!("../../../../rune/assets/IBMPlexMono-Regular.ttf");

fn local_text_system() -> TextSystem {
    TextSystem::new_local(&[INTER, PLEX], ("Inter", "IBM Plex Mono"))
}

fn editor_input(content: &str, style: TextStyle) -> TextInput<'_> {
    TextInput {
        by_paragraph: true,
        dir: TextDir::Plaintext(Some(Flow::Ltr)),
        ..TextInput::plain(content, &[], style)
    }
}

fn unwrap_pl(tl: TextLayout) -> Rc<ParagraphLayout> {
    match tl {
        TextLayout::Paragraphs(p) => p,
        _ => panic!("expected ParagraphLayout"),
    }
}

fn opt_bits(v: Option<(f32, f32)>) -> Option<(u32, u32)> {
    v.map(|(h, w)| (h.to_bits(), w.to_bits()))
}

fn warm_pair_cache(bytes: usize) -> AsciiPairCache {
    let cache = AsciiPairCache::default();
    cache.add_scan_bytes(bytes);
    cache
}

fn build_doc(count: usize, sep: &str, make_line: impl Fn(usize) -> String) -> (String, Vec<(usize, usize)>) {
    let mut doc = String::new();
    let mut ranges = Vec::with_capacity(count);
    for i in 0..count {
        if i > 0 {
            doc.push_str(sep);
        }
        let s = doc.len();
        doc.push_str(&make_line(i));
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

fn assert_layout_parity(a: &ParagraphLayout, b: &ParagraphLayout, sample_bytes: &[usize], label: &str) {
    assert_eq!(a.paragraphs.len(), b.paragraphs.len(), "{label}: para count");
    assert_eq!(a.height.to_bits(), b.height.to_bits(), "{label}: height");
    assert_eq!(a.width.to_bits(), b.width.to_bits(), "{label}: width");
    assert_eq!(a.full_width.to_bits(), b.full_width.to_bits(), "{label}: full_width");
    for (i, (pa, pb)) in a.resolved_paragraphs().zip(b.resolved_paragraphs()).enumerate() {
        assert_eq!((pa.start, pa.end), (pb.start, pb.end), "{label}: para {i} range");
        assert_eq!(pa.y.to_bits(), pb.y.to_bits(), "{label}: para {i} y");
        assert_eq!(pa.y_frac.to_bits(), pb.y_frac.to_bits(), "{label}: para {i} y_frac");
        assert_eq!(pa.height.to_bits(), pb.height.to_bits(), "{label}: para {i} height");
        assert_eq!(pa.widths[0].to_bits(), pb.widths[0].to_bits(), "{label}: para {i} w0");
        assert_eq!(pa.widths[1].to_bits(), pb.widths[1].to_bits(), "{label}: para {i} w1");
        assert_eq!(pa.line_offset, pb.line_offset, "{label}: para {i} line_offset");
        assert_eq!(pa.flow(), pb.flow(), "{label}: para {i} flow");
        assert_eq!(pa.is_shaped(), pb.is_shaped(), "{label}: para {i} is_shaped");
        assert_eq!(pa.is_run(), pb.is_run(), "{label}: para {i} is_run");
        assert_eq!(pa.key, pb.key, "{label}: para {i} key");
        if pa.is_shaped() {
            assert_eq!(glyph_bits(&pa.layout), glyph_bits(&pb.layout), "{label}: para {i} glyphs");
        }
    }
    let (fa, fb) = (TextFlow::Paragraphs(a), TextFlow::Paragraphs(b));
    for &at in sample_bytes {
        let ca = fa.caret(at, crate::Affinity::Downstream, 2.0);
        let cb = fb.caret(at, crate::Affinity::Downstream, 2.0);
        assert_eq!(
            (ca.x0.to_bits(), ca.y0.to_bits(), ca.x1.to_bits(), ca.y1.to_bits()),
            (cb.x0.to_bits(), cb.y0.to_bits(), cb.x1.to_bits(), cb.y1.to_bits()),
            "{label}: caret at {at}"
        );
        let ha = fa.hit((ca.x0 + ca.x1) * 0.5, (ca.y0 + ca.y1) * 0.5);
        let hb = fb.hit((cb.x0 + cb.x1) * 0.5, (cb.y0 + cb.y1) * 0.5);
        assert_eq!((ha.index, ha.side, ha.before), (hb.index, hb.side, hb.before), "{label}: hit at {at}");
    }
}

fn assert_found_parity(a: &[Found], b: &[Found], label: &str) {
    assert_eq!(a.len(), b.len(), "{label}: found len");
    for (i, (fa, fb)) in a.iter().zip(b).enumerate() {
        assert_eq!((fa.0, fa.1, fa.2, fa.3), (fb.0, fb.1, fb.2, fb.3), "{label}: found {i} head");
        assert_eq!(fa.4, fb.4, "{label}: found {i} isolates");
        match (fa.5, fb.5) {
            (Some(ra), Some(rb)) => {
                assert_eq!(ra.height.to_bits(), rb.height.to_bits(), "{label}: found {i} height");
                assert_eq!(ra.widths[0].to_bits(), rb.widths[0].to_bits(), "{label}: found {i} w0");
                assert_eq!(ra.widths[1].to_bits(), rb.widths[1].to_bits(), "{label}: found {i} w1");
                assert_eq!((ra.lines, ra.fixed_wrap), (rb.lines, rb.fixed_wrap), "{label}: found {i} meta");
            }
            (None, None) => {}
            _ => panic!("{label}: found {i} run mismatch"),
        }
    }
}

#[test]
fn exhaustive_pair_matrix_and_negative_zero_match_zero_ulp() {
    let mut ts = local_text_system();
    let style = TextStyle::new(14.0, 400.0);
    let scales = [1.0_f32, 1.1, 1.25, 1.333, 1.5, 1.75, 2.0];
    let mut expected = Vec::with_capacity(95 * 95);

    for scale in scales {
        let ascii = ts.ascii_line_with(style, scale, false, &[]).expect("inter ascii_line");
        assert!(ascii.kern.is_some(), "Inter must expose kerning at scale={scale}");
        expected.clear();
        for b1 in 0x20u8..0x7f {
            for b2 in 0x20u8..0x7f {
                let buf = [b1, b2];
                let s = std::str::from_utf8(&buf).expect("ascii pair");
                expected.push((b1, b2, ascii.one_line(s, None, 0.0, true), ascii.char_advance(b1, Some(b2))));
            }
        }
        let cache = warm_pair_cache(PAIR_TABLE_MIN_BYTES);
        let _ = take_pair_table_builds();
        let _ = take_pair_delta_lookups();
        for &(b1, b2, want_line, want_pair) in &expected {
            let buf = [b1, b2];
            let s = std::str::from_utf8(&buf).expect("ascii pair");
            let got_line = ascii.one_line_with_pairs(s, None, 0.0, true, Some(&cache));
            assert_eq!(opt_bits(got_line), opt_bits(want_line), "scale={scale} pair=({b1:#x},{b2:#x})");
            let got_pair = cache.cached_pair(b1, b2).expect("cached pair");
            assert_eq!(got_pair.to_bits(), want_pair.to_bits(), "scale={scale} entry=({b1:#x},{b2:#x})");
        }
        assert_eq!(take_pair_table_builds(), 1, "scale={scale}: expected one table build");
        assert_eq!(take_pair_delta_lookups(), 0, "scale={scale}: expected zero pair_delta lookups");
    }

    let base_ascii = ts.ascii_line_with(style, 1.0, false, &[]).expect("inter ascii_line");
    let kern = base_ascii.kern.as_ref().expect("inter kern");
    let mut neg_zero_adv = base_ascii.advance;
    for b in *b" AVW" {
        neg_zero_adv[(b - 0x20) as usize] = -0.0_f32;
    }
    for px_scale in [kern.px_scale, -kern.px_scale, -0.0_f32] {
        let synth = AsciiLine {
            advance: neg_zero_adv,
            widest: base_ascii.widest,
            height: base_ascii.height,
            line_height: base_ascii.line_height,
            over: base_ascii.over,
            empty_line_height: base_ascii.empty_line_height,
            box_bounds: base_ascii.box_bounds,
            caret_bounds: base_ascii.caret_bounds,
            kern: Some(AsciiKern { table: Arc::clone(&kern.table), px_scale }),
            shape_plan: None,
            fast_break: AsciiFastBreak::Ineligible,
            fixed_pitch: false,
            all_positive: false,
            has_letter_spacing: base_ascii.has_letter_spacing,
            empty: Rc::clone(&base_ascii.empty),
        };
        let cache = warm_pair_cache(PAIR_TABLE_MIN_BYTES);
        for b1 in 0x20u8..0x7f {
            for b2 in 0x20u8..0x7f {
                let buf = [b1, b2];
                let s = std::str::from_utf8(&buf).expect("ascii pair");
                let want_line = synth.one_line(s, None, 0.0, true);
                let got_line = synth.one_line_with_pairs(s, None, 0.0, true, Some(&cache));
                assert_eq!(opt_bits(got_line), opt_bits(want_line), "px_scale={px_scale:?} ({b1:#x},{b2:#x})");
                let got_pair = cache.cached_pair(b1, b2).expect("cached pair");
                let want_pair = synth.char_advance(b1, Some(b2));
                assert_eq!(got_pair.to_bits(), want_pair.to_bits(), "px_scale={px_scale:?} entry ({b1:#x},{b2:#x})");
            }
        }
        for s in ["", " ", "A", "V", "A ", "AA", "AV", "VA", "AW", "~"] {
            assert_eq!(
                opt_bits(synth.one_line_with_pairs(s, None, 0.0, true, Some(&cache))),
                opt_bits(synth.one_line(s, None, 0.0, true)),
                "px_scale={px_scale:?} s={s:?}"
            );
        }
    }
}

#[test]
fn boundary_and_rejection_parity() {
    let mut ts = local_text_system();
    let inter = ts.ascii_line_with(TextStyle::new(14.0, 400.0), 1.333, false, &[]).expect("inter");
    let mono = ts.ascii_line_with(TextStyle::new(13.0, 400.0).mono(), 1.333, false, &[]).expect("mono");
    assert!(inter.kern.is_some());
    assert!(mono.kern.is_none());

    // Non-printable rows must not trigger initial table allocation before validation.
    let reject_cache = warm_pair_cache(PAIR_TABLE_MIN_BYTES);
    let _ = take_pair_table_builds();
    for bad in ["\x1f", "A\x1f", "A\x7f", "\x7fA", "AV\tXY", "\tAVXY", "AV\rXY", "A\u{0080}", "\u{0080}A", "AVéXY", "café", "日本語"] {
        assert!(inter.one_line_with_pairs(bad, None, 0.0, false, Some(&reject_cache)).is_none(), "bad={bad:?}");
        assert!(inter.one_line(bad, None, 0.0, false).is_none(), "ref bad={bad:?}");
    }
    assert_eq!(take_pair_table_builds(), 0, "rejected lines must not allocate pair table");
    assert!(inter.one_line_with_pairs("AVXY", None, 0.0, false, Some(&reject_cache)).is_some());
    assert_eq!(take_pair_table_builds(), 1, "first printable line must materialize table");

    let samples = [
        "", " ", "A", "~", "\x20", "\x7e", " ~", "AV", "To WAY AV Ta 0123456789",
        "\x00", "\x1f", "\x7f", "\t", "\r", "A\x1f", "A\x7f", "A\tB", "AB\r", "A\u{0080}", "éAV", "AVé",
    ];
    let floors = [-1.0_f32, 0.0, 0.5, 5.0, 100.0, 10_000.0];
    let widths = [None, Some(-1.0_f32), Some(0.0), Some(1.0), Some(2.0), Some(10.0), Some(50.0), Some(1_000.0)];

    for (name, ascii, expect_builds) in [("inter", &inter, 1usize), ("mono", &mono, 0usize)] {
        let _ = take_pair_table_builds();
        let cache = warm_pair_cache(PAIR_TABLE_MIN_BYTES);
        for &s in &samples {
            let is_plain = super::printable(s.as_bytes());
            for &floor in &floors {
                for &mw in &widths {
                    let known_cases: &[bool] = if is_plain { &[false, true] } else { &[false] };
                    for &known in known_cases {
                        let want = ascii.one_line(s, mw, floor, known);
                        let got = ascii.one_line_with_pairs(s, mw, floor, known, Some(&cache));
                        assert_eq!(opt_bits(got), opt_bits(want), "{name} s={s:?} floor={floor} mw={mw:?} known={known}");
                    }
                }
            }
        }
        assert_eq!(take_pair_table_builds(), expect_builds, "{name} build count");
    }

    let probe = "To WAY AV Ta 0123456789";
    let (_, w) = inter.one_line(probe, None, 0.0, true).expect("probe fits");
    let edge = w * 1.03 + 2.0;
    let bound = probe.len() as f32 * inter.widest;
    let bound_edge = bound * 1.03 + 2.0;
    for (idx, mw) in [edge.next_down(), edge, edge.next_up()].into_iter().enumerate() {
        let want = inter.one_line(probe, Some(mw), 0.0, true);
        let got = inter.one_line_with_pairs(probe, Some(mw), 0.0, true, Some(&reject_cache));
        assert_eq!(opt_bits(got), opt_bits(want), "max_width edge={mw:?}");
        if idx == 0 {
            assert!(got.is_none(), "edge.next_down() must reject");
        } else {
            assert!(got.is_some(), "edge and edge.next_up() must accept");
        }
    }
    for floor in [bound.next_down(), bound, bound.next_up()] {
        for mw in [bound_edge.next_down(), bound_edge, bound_edge.next_up()] {
            let want = inter.one_line(probe, Some(mw), floor, true);
            let got = inter.one_line_with_pairs(probe, Some(mw), floor, true, Some(&reject_cache));
            assert_eq!(opt_bits(got), opt_bits(want), "floor={floor:?} mw={mw:?}");
        }
    }
}

#[test]
fn end_to_end_large_doc_partial_fill_drain_and_scale_change_parity() {
    let style = TextStyle::new(14.0, 400.0);
    for sep in ["\n", "\r\n"] {
        let (doc, ranges) = build_doc(1_900, sep, |i| {
            format!("AV row {i:04} To Wa LT Ta {}", "k".repeat(i % 29))
        });
        assert!(doc.len() >= 64 * 1024, "doc must be >= 64 KiB, got {}", doc.len());
        let spec = editor_input(&doc, style);
        let samples = [ranges[0].0, ranges[10].0 + 3, ranges[600].0 + 5, ranges[1_200].0 + 2, ranges[1_899].0];

        // Direct key_paragraphs 0-ULP parity (pairs: None vs Some) and zero pair_delta lookups.
        let mut ts_key = local_text_system();
        for scale in [2.0_f32, 1.333] {
            let max_w = Some(1_600.0 * scale);
            let ascii = ts_key.ascii_line_with(style, scale, false, &[]).expect("inter ascii");
            let (mut found_ref, mut found_tab) = (Vec::new(), Vec::new());
            let (mut scan_ref, mut scan_tab) = (None, None);
            let base_runs = Runs {
                ascii: &ascii,
                max_width: max_w,
                edit: true,
                eager: (EAGER_START, EAGER_END),
                fixed_wrap: None,
                pairs: None,
                wrap_stage: None,
                wrap_lookup: None,
            };
            key_paragraphs(&spec, &[], 0x55aa, true, 0, doc.len(), Flow::Ltr, None, Some(base_runs), &mut scan_ref, &mut found_ref);
            let cache = AsciiPairCache::default();
            let tab_runs = Runs {
                ascii: &ascii,
                max_width: max_w,
                edit: true,
                eager: (EAGER_START, EAGER_END),
                fixed_wrap: None,
                pairs: Some(&cache),
                wrap_stage: None,
                wrap_lookup: None,
            };
            let _ = take_pair_table_builds();
            let _ = take_pair_delta_lookups();
            key_paragraphs(&spec, &[], 0x55aa, true, 0, doc.len(), Flow::Ltr, None, Some(tab_runs), &mut scan_tab, &mut found_tab);
            assert_eq!(take_pair_table_builds(), 1, "sep={sep:?} scale={scale}: builds");
            assert_eq!(take_pair_delta_lookups(), 0, "sep={sep:?} scale={scale}: pair_delta lookups");
            assert_found_parity(&found_tab, &found_ref, "key_paragraphs");
        }

        // End-to-end open at 2.0, partial fills, full drain, and 2.0 -> 1.333 scale change.
        let mut ts = local_text_system();
        let mut pl = unwrap_pl(ts.layout_text_owned(&spec, true, 2.0, Some(3_200.0), Alignment::Start, None));
        assert!(pl.waiting(), "sep={sep:?}: large doc must start waiting");
        let lh = pl.waiting_ascii().expect("waiting ascii").height;
        for rows in [(30.0 * lh, 40.0 * lh), (600.0 * lh, 610.0 * lh), (1_100.0 * lh, 1_110.0 * lh)] {
            let moved = ts.fill_paragraphs_in_place(&mut pl, Duration::MAX, rows, 0.0).expect("partial fill");
            assert!(!moved, "sep={sep:?}: partial fill must not shift height");
            assert!(pl.waiting(), "sep={sep:?}: doc must remain waiting after partial fill");
        }
        let moved_all = ts.fill_paragraphs_in_place(&mut pl, Duration::MAX, (0.0, f32::INFINITY), f32::INFINITY).expect("drain");
        assert!(!moved_all, "sep={sep:?}: drain must not shift height");
        assert!(!pl.waiting(), "sep={sep:?}: doc must finish draining");

        let mut ts_ref = local_text_system();
        let mut pl_ref = unwrap_pl(ts_ref.layout_text_owned(&spec, true, 2.0, Some(3_200.0), Alignment::Start, None));
        let _ = ts_ref.fill_paragraphs_in_place(&mut pl_ref, Duration::MAX, (0.0, f32::INFINITY), f32::INFINITY);
        assert_layout_parity(&pl, &pl_ref, &samples, "drained 2.0");

        let mut ts_scale = local_text_system();
        let pl_2x = unwrap_pl(ts_scale.layout_text_owned(&spec, true, 2.0, Some(3_200.0), Alignment::Start, None));
        let _ = take_pair_table_builds();
        let mut pl_frac = unwrap_pl(ts_scale.layout_text_owned(
            &spec,
            true,
            1.333,
            Some(1_600.0 * 1.333),
            Alignment::Start,
            Some(TextLayout::Paragraphs(pl_2x)),
        ));
        assert_eq!(take_pair_table_builds(), 1, "sep={sep:?}: scale change must build once");
        assert!(pl_frac.waiting(), "sep={sep:?}: scale change must stay waiting");

        let mut ts_cold = local_text_system();
        let mut pl_cold = unwrap_pl(ts_cold.layout_text_owned(&spec, true, 1.333, Some(1_600.0 * 1.333), Alignment::Start, None));
        assert_layout_parity(&pl_frac, &pl_cold, &samples, "waiting 1.333");
        let _ = ts_scale.fill_paragraphs_in_place(&mut pl_frac, Duration::MAX, (0.0, f32::INFINITY), f32::INFINITY);
        let _ = ts_cold.fill_paragraphs_in_place(&mut pl_cold, Duration::MAX, (0.0, f32::INFINITY), f32::INFINITY);
        assert_layout_parity(&pl_frac, &pl_cold, &samples, "drained 1.333");
    }
}

#[test]
fn work_counters_and_bypass_controls() {
    let style = TextStyle::new(14.0, 400.0);
    let (doc, ranges) = build_doc(2_000, "\n", |i| format!("AV row {i:04} To Wa ok {}", "m".repeat(i % 23)));
    assert!(doc.len() >= 64 * 1024);

    // Cold open builds once.
    let mut ts = local_text_system();
    let _ = take_pair_table_builds();
    let pl_open = unwrap_pl(ts.layout_text_owned(&editor_input(&doc, style), true, 1.0, Some(2_000.0), Alignment::Start, None));
    assert!(pl_open.waiting());
    assert_eq!(take_pair_table_builds(), 1, "cold open must build once");

    // Single-char splices (eager head and waiting interior) bypass the table.
    let mut edited_head = doc.clone();
    edited_head.insert(2, 'x');
    let _ = take_pair_table_builds();
    let _ = ts.layout_text_owned(
        &editor_input(&edited_head, style),
        true,
        1.0,
        Some(2_000.0),
        Alignment::Start,
        Some(TextLayout::Paragraphs(pl_open)),
    );
    assert_eq!(take_pair_table_builds(), 0, "single-char head splice must bypass");

    let mut ts_mid = local_text_system();
    let pl_mid_base = unwrap_pl(ts_mid.layout_text_owned(&editor_input(&doc, style), true, 1.0, Some(2_000.0), Alignment::Start, None));
    let mut edited_mid = doc.clone();
    edited_mid.insert(ranges[200].0 + 2, 'y');
    let _ = take_pair_table_builds();
    let _ = ts_mid.layout_text_owned(
        &editor_input(&edited_mid, style),
        true,
        1.0,
        Some(2_000.0),
        Alignment::Start,
        Some(TextLayout::Paragraphs(pl_mid_base)),
    );
    assert_eq!(take_pair_table_builds(), 0, "single-char waiting-run splice must bypass");

    // Multi-run width narrowing shares a single table across re-keyed waiting runs.
    let (narrow_doc, _) = build_doc(2_600, "\n", |i| {
        if i % 400 == 100 {
            "AV To Wa ".repeat(22)
        } else {
            format!("AV {i:04} To Wa ok {}", "a".repeat(i % 17))
        }
    });
    assert!(narrow_doc.len() >= 64 * 1024);
    let mut ts_narrow = local_text_system();
    let pl_wide = unwrap_pl(ts_narrow.layout_text_owned(
        &editor_input(&narrow_doc, style),
        true,
        1.0,
        Some(4_000.0),
        Alignment::Start,
        None,
    ));
    let wide_runs = pl_wide.paragraphs.iter().filter(|p| !p.is_shaped() && p.is_run()).count();
    assert!(wide_runs >= 4, "expected >= 4 waiting runs, got {wide_runs}");
    let target_w = Some(pl_wide.width * 0.5);
    let _ = take_pair_table_builds();
    let pl_narrow = unwrap_pl(ts_narrow.layout_text_owned(
        &editor_input(&narrow_doc, style),
        true,
        1.0,
        target_w,
        Alignment::Start,
        Some(TextLayout::Paragraphs(pl_wide)),
    ));
    assert!(pl_narrow.waiting());
    assert_eq!(take_pair_table_builds(), 1, "multi-run narrowing must build once");

    // Bypass: < 32 KiB document.
    let (small_doc, _) = build_doc(500, "\n", |i| format!("AV small {i:03} To Wa ok"));
    assert!(small_doc.len() < PAIR_TABLE_MIN_BYTES);
    let mut ts_small = local_text_system();
    let _ = take_pair_table_builds();
    let pl_small = unwrap_pl(ts_small.layout_text(&editor_input(&small_doc, style), true, 1.0, Some(2_000.0), Alignment::Start, None));
    assert!(pl_small.waiting());
    assert_eq!(take_pair_table_builds(), 0, "< 32 KiB doc must bypass");

    // Bypass: Some(0.0) min-content probe (both wrap_anywhere = false and true, cold and prewarmed).
    for wrap_anywhere in [false, true] {
        let mut ts_min = local_text_system();
        let spec_min = TextInput { wrap_anywhere, ..editor_input(&doc, style) };
        let _ = take_pair_table_builds();
        let _ = ts_min.layout_text(&spec_min, true, 1.0, Some(0.0), Alignment::Start, None);
        assert_eq!(take_pair_table_builds(), 0, "Some(0.0) min-content probe (wrap_anywhere={wrap_anywhere}) must bypass");

        let ascii_wa = ts_min.ascii_line_with(style, 1.0, wrap_anywhere, &[]).expect("inter ascii");
        let prewarmed = warm_pair_cache(PAIR_TABLE_MIN_BYTES);
        let (mut scan, mut found) = (None, Vec::new());
        let runs = Runs { ascii: &ascii_wa, max_width: Some(0.0), edit: true, eager: (EAGER_START, EAGER_END), fixed_wrap: None, pairs: Some(&prewarmed), wrap_stage: None, wrap_lookup: None };
        let _ = take_pair_table_builds();
        key_paragraphs(&spec_min, &[], 0x55aa, true, 0, doc.len(), Flow::Ltr, None, Some(runs), &mut scan, &mut found);
        assert_eq!(take_pair_table_builds(), 0, "prewarmed Some(0.0) probe (wrap_anywhere={wrap_anywhere}) must bypass");
    }

    // Bypass: IBM Plex Mono (unkerned).
    let mono_style = TextStyle::new(13.0, 400.0).mono();
    let mut ts_mono = local_text_system();
    let _ = take_pair_table_builds();
    let pl_mono = unwrap_pl(ts_mono.layout_text(&editor_input(&doc, mono_style), true, 1.0, Some(4_000.0), Alignment::Start, None));
    assert!(pl_mono.waiting());
    assert_eq!(take_pair_table_builds(), 0, "IBM Plex Mono must bypass");

    // Bypass: <= 28-line all-eager document even when >= 64 KiB.
    let (eager_doc, _) = build_doc(28, "\n", |i| format!("AV {i:02} {}", "To Wa ".repeat(400)));
    assert!(eager_doc.len() >= 64 * 1024);
    let mut ts_eager = local_text_system();
    let _ = take_pair_table_builds();
    let pl_eager = unwrap_pl(ts_eager.layout_text(&editor_input(&eager_doc, style), true, 1.0, None, Alignment::Start, None));
    assert!(!pl_eager.waiting());
    assert_eq!(take_pair_table_builds(), 0, "<= 28-line all-eager doc must bypass");

    // Bypass: pure non-ASCII and tab-indented / mid-tab >= 64 KiB documents (Inter).
    for (label, line) in [
        ("non-ascii-lead", format!("ééé {}", "café Ω ".repeat(90))),
        ("non-ascii-mid", format!("AV {}", "To Wa é ".repeat(90))),
        ("tab-indented", format!("\tAV {}", "To Wa ".repeat(120))),
        ("tab-mid", format!("AV\t{}", "To Wa ".repeat(120))),
    ] {
        let (bad_doc, _) = build_doc(100, "\n", |i| format!("{line}{i:02}"));
        assert!(bad_doc.len() >= 64 * 1024, "{label}: expected >= 64 KiB");
        let mut ts_bad = local_text_system();
        let _ = take_pair_table_builds();
        let _ = ts_bad.layout_text(&editor_input(&bad_doc, style), true, 1.0, Some(8_000.0), Alignment::Start, None);
        assert_eq!(take_pair_table_builds(), 0, "{label} must bypass");
    }
}
fn sample_tail_row(pl: &ParagraphLayout, at: usize, scale: f32) -> (u32, u32, u32, u32, u32) {
    let q = pl.resolved_paragraphs().find(|q| q.start_byte() == at).expect("tail paragraph");
    assert!(q.is_shaped(), "tail paragraph at byte {at} must stay eagerly shaped");
    let bits = glyph_bits(&q.layout);
    let caret = TextFlow::Paragraphs(pl).caret(at + 3, crate::Affinity::Downstream, scale);
    (
        q.y.to_bits(),
        q.y_frac.to_bits(),
        bits[0],
        (f32::from_bits(bits[2]) + q.y).to_bits(),
        caret.y0.to_bits(),
    )
}

#[test]
fn fractional_fill_keeps_prepared_tail_still_across_full_partial_and_evict() {
    let scale = 1.667_f32;
    let style = TextStyle::new(14.0, 400.0).lh(22.0);
    let max_w = Some(175.75 * scale);
    let (doc, ranges) = build_doc(149, "\n", |i| {
        format!("A_{i:06} {}end.", "words here. ".repeat(9))
    });
    let spec = editor_input(&doc, style);
    let at = ranges[125].0;

    // 1. Full drain: tail paragraph, first glyph y, caret y0, and total height stay identical.
    let mut ts = local_text_system();
    let mut pl = unwrap_pl(ts.layout_text_owned(&spec, true, scale, max_w, Alignment::Start, None));
    assert!(pl.waiting());
    let before = sample_tail_row(&pl, at, scale);
    let h_before = pl.height.to_bits();
    let moved = ts
        .fill_paragraphs_in_place(&mut pl, Duration::MAX, (0.0, f32::INFINITY), f32::INFINITY)
        .expect("fill");
    assert!(!moved);
    assert!(!pl.waiting());
    assert_eq!(sample_tail_row(&pl, at, scale), before, "full drain shifted shaped tail");
    assert_eq!(pl.height.to_bits(), h_before, "full drain shifted total height");

    // 2. Evict offscreen rows above the pinned tail, then refill to completion.
    let tail_y = f32::from_bits(before.0);
    let evicted = ts.evict_offscreen_paragraphs_in_place(
        &mut pl,
        &doc,
        ((tail_y - 40.0).max(0.0), tail_y + 400.0),
        &[ranges[125]],
        Duration::MAX,
    );
    assert!(evicted && pl.waiting(), "offscreen rows above tail should evict back to waiting");
    assert_eq!(sample_tail_row(&pl, at, scale), before, "evict shifted shaped tail");
    let moved_refill = ts
        .fill_paragraphs_in_place(&mut pl, Duration::MAX, (0.0, f32::INFINITY), f32::INFINITY)
        .expect("refill");
    assert!(!moved_refill);
    assert!(!pl.waiting());
    assert_eq!(sample_tail_row(&pl, at, scale), before, "refill shifted shaped tail");
    assert_eq!(pl.height.to_bits(), h_before, "refill shifted total height");

    // 3. Deterministic 8-step partial fill bands followed by full drain.
    let mut ts_part = local_text_system();
    let mut pl_part =
        unwrap_pl(ts_part.layout_text_owned(&spec, true, scale, max_w, Alignment::Start, None));
    assert!(pl_part.waiting());
    let band = (pl_part.height / 8.0).max(1.0);
    for step in 0..8 {
        let top = step as f32 * band;
        if let Some(m) =
            ts_part.fill_paragraphs_in_place(&mut pl_part, Duration::MAX, (top, top + band * 0.5), 0.0)
        {
            assert!(!m, "partial step {step} reported movement");
        }
        assert_eq!(sample_tail_row(&pl_part, at, scale), before, "partial step {step} shifted tail");
    }
    if pl_part.waiting() {
        let m = ts_part
            .fill_paragraphs_in_place(&mut pl_part, Duration::MAX, (0.0, f32::INFINITY), f32::INFINITY)
            .expect("final drain");
        assert!(!m);
    }
    assert!(!pl_part.waiting());
    assert_eq!(sample_tail_row(&pl_part, at, scale), before, "final drain shifted tail");
    assert_eq!(pl_part.height.to_bits(), h_before, "final drain shifted total height");
}

#[test]
fn fractional_fill_mixed_wrap_counts_and_1333_scale_keep_tail_still() {
    let cases = [
        ("mixed-1.667", 1.667_f32, 22.0_f32),
        ("mixed-1.333", 1.333_f32, 20.0_f32),
    ];
    let deferred = 180usize;
    let count = EAGER_START + deferred + EAGER_END;
    for (label, scale, lh_pt) in cases {
        let style = TextStyle::new(14.0, 400.0).lh(lh_pt);
        let max_w = Some(175.75 * scale);
        // Adjacent 2-line and 6-line paragraphs pack into the same fixed-wrap waiting run,
        // interleaved with 1-line paragraphs to exercise mixed wrap counts.
        let (doc, ranges) = build_doc(count, "\n", |i| match i % 4 {
            0 => format!("M_{i:04} ok."),
            1 | 3 => format!("M_{i:04} two line wrap sample text here."),
            _ => format!("M_{i:04} {}end.", "words here. ".repeat(9)),
        });
        let spec = editor_input(&doc, style);
        let at = ranges[EAGER_START + deferred].0;

        let mut ts = local_text_system();
        let mut pl =
            unwrap_pl(ts.layout_text_owned(&spec, true, scale, max_w, Alignment::Start, None));
        assert!(
            pl.paragraphs.iter().any(|r| !r.is_shaped() && r.is_run() && r.is_fixed_wrap()),
            "{label}: expected packed fixed-wrap waiting run"
        );
        let before = sample_tail_row(&pl, at, scale);
        let h_before = pl.height.to_bits();

        let band = (pl.height / 6.0).max(1.0);
        for step in 0..6 {
            let top = step as f32 * band;
            if let Some(m) =
                ts.fill_paragraphs_in_place(&mut pl, Duration::MAX, (top, top + band * 0.5), 0.0)
            {
                assert!(!m, "{label}: partial step {step} reported movement");
            }
            assert_eq!(sample_tail_row(&pl, at, scale), before, "{label}: step {step} shifted tail");
        }
        if pl.waiting() {
            let m = ts
                .fill_paragraphs_in_place(&mut pl, Duration::MAX, (0.0, f32::INFINITY), f32::INFINITY)
                .expect("drain");
            assert!(!m, "{label}: drain reported movement");
        }
        assert_eq!(sample_tail_row(&pl, at, scale), before, "{label}: drain shifted tail");
        assert_eq!(pl.height.to_bits(), h_before, "{label}: drain shifted total height");
    }
}

#[test]
fn advance_paragraph_y_keeps_f64_height_when_f32_rounds_to_integer() {
    // 6 * 36.666668_f32 rounds to 220.0_f32 while the exact f64 sum is 220.00000762939453.
    let lh = 36.666668_f32;
    let exact = super::advance_waiting_y(0.0, 6, lh);
    assert_eq!(exact as f32, 220.0_f32);
    assert_ne!(exact, 220.0_f64);

    let mut bp = BrokenParagraph::empty();
    bp.height_f64 = exact;
    bp.height = exact as f32;
    let para = Paragraph::shaped_record(
        0, 1, 0.0, 0.0, bp.height, [10.0, 10.0], 1, None, Rc::new(bp), 0, Flow::Ltr, true,
    );
    assert_eq!(super::advance_paragraph_y(0.0, &para, Some(lh)).to_bits(), exact.to_bits());
    assert_eq!(super::advance_paragraph_y(0.0, &para, Some(20.0)).to_bits(), exact.to_bits());
    assert_eq!(super::advance_paragraph_y(0.0, &para, None).to_bits(), exact.to_bits());
}
