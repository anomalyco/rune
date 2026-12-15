//! Tests for lazy suffix shifts (`ShiftTable`), packed `visual_lines_cap`, 0-ULP parity,
//! span-cap materialization, `Lazy` fills, resize rebreaks, `fallback_retain`, and overflow guards.

use std::path::PathBuf;
use std::rc::Rc;

use crate::fonts::system_fonts::tests::make_test_font;
use crate::{Affinity, Alignment, BrokenParagraph, Flow, FontBlob as Blob, FontConfig, Span, TextDir, TextFlow, TextInput, TextSystem};
use rune_core::tok::TextStyle;

use super::*;
use crate::paragraphs::{keying, splice};

const INTER: &[u8] = include_bytes!("../../../../rune/assets/Inter-Regular.ttf");
const INTER_SEMI: &[u8] = include_bytes!("../../../../rune/assets/Inter-SemiBold.ttf");
const PLEX: &[u8] = include_bytes!("../../../../rune/assets/IBMPlexMono-Regular.ttf");

fn local_text_system() -> TextSystem {
    TextSystem::new_local(&[INTER, INTER_SEMI, PLEX], ("Inter", "IBM Plex Mono"))
}

fn editor_input<'a>(content: &'a str, spans: &'a [Span], style: TextStyle) -> TextInput<'a> {
    TextInput {
        by_paragraph: true,
        dir: TextDir::Plaintext(Some(Flow::Ltr)),
        ..TextInput::plain(content, spans, style)
    }
}

fn expect_pl(tl: TextLayout, label: &str) -> Rc<ParagraphLayout> {
    match tl {
        TextLayout::Paragraphs(p) => p,
        _ => panic!("{label}: expected TextLayout::Paragraphs"),
    }
}

fn finish_fill(ts: &mut TextSystem, mut pl: Rc<ParagraphLayout>) -> Rc<ParagraphLayout> {
    if pl.waiting() {
        let _ = ts.fill_paragraphs_in_place(&mut pl, std::time::Duration::MAX, (0.0, f32::INFINITY), f32::INFINITY);
    }
    assert!(!pl.waiting(), "finish_fill must drain all waiting paragraphs");
    pl
}

fn cold_settled(content: &str, style: TextStyle, scale: f32, max_w: Option<f32>) -> Rc<ParagraphLayout> {
    let mut ts = local_text_system();
    let pl = expect_pl(ts.layout_text(&editor_input(content, &[], style), true, scale, max_w, Alignment::Start, None), "cold");
    finish_fill(&mut ts, pl)
}

fn build_doc(count: usize, sep: &str, mut mk: impl FnMut(usize) -> String) -> (String, Vec<(usize, usize)>) {
    let mut doc = String::new();
    let mut ranges = Vec::with_capacity(count);
    for i in 0..count {
        if i > 0 { doc.push_str(sep); }
        let s = doc.len();
        doc.push_str(&mk(i));
        ranges.push((s, doc.len()));
    }
    (doc, ranges)
}

fn note_splice(doc: &str, model: u64, prev_rev: u64, prev_hash: u64, at: usize, rem: usize, ins: usize) -> u64 {
    let new_hash = keying::fx_hash_bytes(doc.as_bytes());
    ParagraphLayout::note_edit_hint(
        doc.as_ptr().addr(),
        doc.len(),
        model,
        prev_rev + 1,
        new_hash,
        Some((prev_rev, prev_rev + 1, prev_hash, new_hash, at as u32, rem as u32, ins as u32)),
    );
    new_hash
}

fn assert_bit_exact_parity(inc: &ParagraphLayout, cold: &ParagraphLayout, sample_bytes: &[usize], label: &str) {
    assert_eq!(inc.paragraphs.len(), cold.paragraphs.len(), "{label}: paragraph count");
    assert_eq!(inc.height.to_bits(), cold.height.to_bits(), "{label}: height");
    assert_eq!(inc.width.to_bits(), cold.width.to_bits(), "{label}: width");
    assert_eq!(inc.full_width.to_bits(), cold.full_width.to_bits(), "{label}: full_width");
    assert_eq!(inc.total_visual_lines(), cold.total_visual_lines(), "{label}: total_visual_lines");
    for (i, (a, b)) in inc.resolved_paragraphs().zip(cold.resolved_paragraphs()).enumerate() {
        assert_eq!((a.start, a.end), (b.start, b.end), "{label}: para {i} range");
        assert_eq!(a.y.to_bits(), b.y.to_bits(), "{label}: para {i} y");
        assert_eq!(a.y_frac.to_bits(), b.y_frac.to_bits(), "{label}: para {i} y_frac");
        assert_eq!(a.height.to_bits(), b.height.to_bits(), "{label}: para {i} height");
        assert_eq!(a.widths[0].to_bits(), b.widths[0].to_bits(), "{label}: para {i} width");
        assert_eq!(a.widths[1].to_bits(), b.widths[1].to_bits(), "{label}: para {i} full_width");
        assert_eq!(a.line_offset, b.line_offset, "{label}: para {i} line_offset");
        assert_eq!(a.flow(), b.flow(), "{label}: para {i} flow");
        assert_eq!(a.is_shaped(), b.is_shaped(), "{label}: para {i} shaped");
        assert_eq!(a.visual_lines(), b.visual_lines(), "{label}: para {i} visual_lines");
    }
    let (fi, fc) = (TextFlow::Paragraphs(inc), TextFlow::Paragraphs(cold));
    for &at in sample_bytes {
        let (ci, cc) = (fi.caret(at, Affinity::Downstream, 2.0), fc.caret(at, Affinity::Downstream, 2.0));
        assert_eq!((ci.x0.to_bits(), ci.y0.to_bits(), ci.x1.to_bits(), ci.y1.to_bits()), (cc.x0.to_bits(), cc.y0.to_bits(), cc.x1.to_bits(), cc.y1.to_bits()), "{label}: caret {at}");
        assert_eq!(fi.visual_line(at, Affinity::Downstream), fc.visual_line(at, Affinity::Downstream), "{label}: visual_line {at}");
        let hi = fi.hit(ci.x0 + 1.0, (ci.y0 + ci.y1) * 0.5);
        let hc = fc.hit(cc.x0 + 1.0, (cc.y0 + cc.y1) * 0.5);
        assert_eq!((hi.index, hi.side), (hc.index, hc.side), "{label}: hit {at}");
    }
    let band_top = inc.height * 0.4;
    let band_bot = band_top + 240.0;
    let pi: Vec<_> = fi.pieces_in(band_top, band_bot).map(|p| (p.index, p.start, p.end, p.y.to_bits())).collect();
    let pc: Vec<_> = fc.pieces_in(band_top, band_bot).map(|p| (p.index, p.start, p.end, p.y.to_bits())).collect();
    assert_eq!(pi, pc, "{label}: pieces_in band");
}

#[test]
fn settled_4096_wrap_shift_enter_and_backspace_zero_tail_visits_and_bit_exact_parity() {
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let scale = 1.0;
    let max_w = Some(260.0);
    let model = 7991_001u64;
    let (mut doc, ranges) = build_doc(4_096, "\n", |i| format!("row {i:04} steady line"));
    let mut ts = local_text_system();
    let mut hash = keying::fx_hash_bytes(doc.as_bytes());
    let mut rev = 1u64;
    ParagraphLayout::note_edit_hint(doc.as_ptr().addr(), doc.len(), model, rev, hash, None);
    let pl0_raw = expect_pl(ts.layout_text_owned(&editor_input(&doc, &[], style), true, scale, max_w, Alignment::Start, None), "init");
    let pl0 = finish_fill(&mut ts, pl0_raw);
    assert_eq!(pl0.paragraphs.len(), 4_096);
    assert_eq!(pl0.shift_span_count(), 0, "initial settled layout starts with ShiftTable::Empty");
    let vec_ptr = pl0.paragraphs.as_ptr();
    let tail_rc_before = Rc::as_ptr(&pl0.paragraphs[4_095].layout);
    let mid_rc_before = Rc::as_ptr(&pl0.paragraphs[2_000].layout);

    // 1. Insert text on paragraph 4 so it wraps from 1 -> 2 visual lines (`Empty -> One`).
    let extra = " with extra prose words forcing a clean second wrapped line";
    let at4 = ranges[4].1;
    doc.insert_str(at4, extra);
    hash = note_splice(&doc, model, rev, hash, at4, 0, extra.len());
    rev += 1;
    let _ = (splice::take_tail_records_visited(), splice::take_tail_layout_reads());
    let pl1 = expect_pl(
        ts.layout_text_owned(&editor_input(&doc, &[], style), true, scale, max_w, Alignment::Start, Some(TextLayout::Paragraphs(pl0))),
        "wrap-shift",
    );
    assert_eq!(splice::take_tail_records_visited(), 0, "wrap shift must visit 0 tail paragraphs");
    assert_eq!(splice::take_tail_layout_reads(), 0, "wrap shift must read 0 tail layouts");
    assert_eq!(pl1.paragraphs.as_ptr(), vec_ptr, "in-place Vec<Paragraph> must not reallocate");
    assert_eq!(pl1.shift_span_count(), 1, "single wrap shift must stay in ShiftTable::One");
    assert_eq!(Rc::as_ptr(&pl1.paragraphs[2_000].layout), mid_rc_before);
    assert_eq!(Rc::as_ptr(&pl1.paragraphs[4_095].layout), tail_rc_before);
    assert!(pl1.paragraphs[4].has_multiple_visual_lines());
    let cold1 = cold_settled(&doc, style, scale, max_w);
    assert_bit_exact_parity(&pl1, &cold1, &[0, at4, ranges[5].0 + extra.len(), ranges[2_000].0 + extra.len(), doc.len()], "wrap-shift");

    // 2. Backspace the inserted prose back to 1 visual line (`One -> Empty` cancellation).
    doc.replace_range(at4..at4 + extra.len(), "");
    hash = note_splice(&doc, model, rev, hash, at4, extra.len(), 0);
    rev += 1;
    let _ = (splice::take_tail_records_visited(), splice::take_tail_layout_reads());
    let pl2 = expect_pl(
        ts.layout_text_owned(&editor_input(&doc, &[], style), true, scale, max_w, Alignment::Start, Some(TextLayout::Paragraphs(pl1))),
        "backspace-cancel",
    );
    assert_eq!(splice::take_tail_records_visited(), 0, "backspace cancellation must visit 0 tail paragraphs");
    assert_eq!(splice::take_tail_layout_reads(), 0, "backspace cancellation must read 0 tail layouts");
    assert_eq!(pl2.paragraphs.as_ptr(), vec_ptr);
    assert_eq!(pl2.shift_span_count(), 0, "inverse backspace must cancel One -> Empty");
    assert_eq!(Rc::as_ptr(&pl2.paragraphs[4_095].layout), tail_rc_before);
    assert_bit_exact_parity(&pl2, &cold_settled(&doc, style, scale, max_w), &[0, at4, ranges[2_000].0, doc.len()], "backspace-cancel");

    // 3. Insert CRLF newline on paragraph 4 (and remove it): zero tail visits AND zero O(P) cache-cost scans!
    let at4_nl = ranges[4].1;
    doc.insert_str(at4_nl, "\r\n");
    hash = note_splice(&doc, model, rev, hash, at4_nl, 0, 2);
    rev += 1;
    let _ = (splice::take_tail_records_visited(), splice::take_tail_layout_reads(), take_cache_cost_scans());
    let pl3 = expect_pl(
        ts.layout_text_owned(&editor_input(&doc, &[], style), true, scale, max_w, Alignment::Start, Some(TextLayout::Paragraphs(pl2))),
        "crlf-enter",
    );
    assert_eq!(splice::take_tail_records_visited(), 0);
    assert_eq!(splice::take_tail_layout_reads(), 0);
    assert_eq!(take_cache_cost_scans(), 0, "Enter inserting a blank paragraph must not trigger an O(P) cache-cost scan");
    assert_eq!(pl3.paragraphs.len(), 4_097);
    assert_eq!(pl3.shift_span_count(), 1);
    assert_eq!(pl3.cache_cost_fast(), pl3.cache_cost_parts_uncounted().0);
    assert_bit_exact_parity(&pl3, &cold_settled(&doc, style, scale, max_w), &[0, at4_nl, at4_nl + 2, doc.len()], "crlf-enter");

    // Second consecutive Enter inserts a shared blank paragraph: still 0 tail visits and 0 cache-cost scans.
    doc.insert_str(at4_nl + 2, "\r\n");
    hash = note_splice(&doc, model, rev, hash, at4_nl + 2, 0, 2);
    rev += 1;
    let _ = (splice::take_tail_records_visited(), splice::take_tail_layout_reads(), take_cache_cost_scans());
    let pl3b = expect_pl(
        ts.layout_text_owned(&editor_input(&doc, &[], style), true, scale, max_w, Alignment::Start, Some(TextLayout::Paragraphs(pl3))),
        "crlf-double-enter",
    );
    assert_eq!(splice::take_tail_records_visited(), 0);
    assert_eq!(splice::take_tail_layout_reads(), 0);
    assert_eq!(take_cache_cost_scans(), 0, "second Enter inserting shared blank must stay O(1)");
    assert_eq!(pl3b.paragraphs.len(), 4_098);
    assert_eq!(pl3b.cache_cost_fast(), pl3b.cache_cost_parts_uncounted().0);

    doc.replace_range(at4_nl..at4_nl + 4, "");
    let _ = note_splice(&doc, model, rev, hash, at4_nl, 4, 0);
    let _ = (splice::take_tail_records_visited(), splice::take_tail_layout_reads(), take_cache_cost_scans());
    let pl4 = expect_pl(
        ts.layout_text_owned(&editor_input(&doc, &[], style), true, scale, max_w, Alignment::Start, Some(TextLayout::Paragraphs(pl3b))),
        "crlf-backspace",
    );
    assert_eq!(splice::take_tail_records_visited(), 0);
    assert_eq!(splice::take_tail_layout_reads(), 0);
    assert_eq!(pl4.cache_cost_fast(), pl4.cache_cost_parts_uncounted().0);
    assert_eq!(pl4.paragraphs.len(), 4_096);
    assert_eq!(pl4.shift_span_count(), 0);
    assert_bit_exact_parity(&pl4, &cold_settled(&doc, style, scale, max_w), &[0, at4_nl, doc.len()], "crlf-backspace");
}

#[test]
fn fractional_scale_same_height_zero_visits_and_line_shift_skips_single_line_layout_reads() {
    let style = TextStyle::new(13.0, 400.0);
    for (idx_s, scale) in [1.25_f32, 1.333_333_4_f32].into_iter().enumerate() {
        let max_w = Some(300.0 * scale);
        let model = 7991_100 + idx_s as u64;
        // All single-line paragraphs so a fractional-scale line-shift fallback reads 0 `p.layout`s.
        let (mut doc, ranges) = build_doc(512, "\n", |i| format!("frac {i:03} short"));
        let mut ts = local_text_system();
        let mut hash = keying::fx_hash_bytes(doc.as_bytes());
        let mut rev = 1u64;
        ParagraphLayout::note_edit_hint(doc.as_ptr().addr(), doc.len(), model, rev, hash, None);
        let pl0_raw = expect_pl(ts.layout_text_owned(&editor_input(&doc, &[], style), true, scale, max_w, Alignment::Start, None), "frac-init");
        let pl0 = finish_fill(&mut ts, pl0_raw);

        // 1. Same-height edit at fractional scale: 0 tail visits and 0-ULP verbatim raw_y.
        let at5 = ranges[5].1;
        doc.insert(at5, '!');
        hash = note_splice(&doc, model, rev, hash, at5, 0, 1);
        rev += 1;
        let _ = (splice::take_tail_records_visited(), splice::take_tail_layout_reads());
        let pl1 = expect_pl(
            ts.layout_text_owned(&editor_input(&doc, &[], style), true, scale, max_w, Alignment::Start, Some(TextLayout::Paragraphs(pl0))),
            "frac-same-h",
        );
        assert_eq!(splice::take_tail_records_visited(), 0, "scale={scale}: same-height edit must visit 0 tail records");
        assert_eq!(splice::take_tail_layout_reads(), 0, "scale={scale}: same-height edit must read 0 tail layouts");
        assert_eq!(pl1.shift_span_count(), 1);
        assert_bit_exact_parity(&pl1, &cold_settled(&doc, style, scale, max_w), &[0, at5, ranges[256].0 + 1, doc.len()], "frac-same-h");

        // 2. Height-changing Enter at fractional scale: fallback walks tail but reads 0 single-line layouts.
        doc.insert(at5 + 1, '\n');
        let _ = note_splice(&doc, model, rev, hash, at5 + 1, 0, 1);
        let _ = (splice::take_tail_records_visited(), splice::take_tail_layout_reads());
        let pl2 = expect_pl(
            ts.layout_text_owned(&editor_input(&doc, &[], style), true, scale, max_w, Alignment::Start, Some(TextLayout::Paragraphs(pl1))),
            "frac-enter",
        );
        assert_eq!(splice::take_tail_records_visited(), 512 - 6, "scale={scale}: fractional line-shift walks tail");
        assert_eq!(splice::take_tail_layout_reads(), 0, "scale={scale}: single-line tail must read 0 p.layout pointers");
        assert_eq!(pl2.shift_span_count(), 0);
        assert_bit_exact_parity(&pl2, &cold_settled(&doc, style, scale, max_w), &[0, at5 + 2, ranges[256].0 + 2, doc.len()], "frac-enter");
    }

    // Wrapped tail paragraphs at 1.333x rebreak accurately on fractional line-shift fallback.
    let scale = 1.333_333_4_f32;
    let max_w = Some(170.0 * scale);
    let model = 7991_109u64;
    let (mut doc, ranges) = build_doc(320, "\n", |i| {
        if i % 32 == 0 {
            format!("wrapped paragraph {i:03} carrying plenty of words to wrap across several visual lines")
        } else {
            format!("short {i:03}")
        }
    });
    let mut ts = local_text_system();
    let hash0 = keying::fx_hash_bytes(doc.as_bytes());
    ParagraphLayout::note_edit_hint(doc.as_ptr().addr(), doc.len(), model, 1, hash0, None);
    let pl0_raw = expect_pl(ts.layout_text_owned(&editor_input(&doc, &[], style), true, scale, max_w, Alignment::Start, None), "frac-wrap-init");
    let pl0 = finish_fill(&mut ts, pl0_raw);
    let at3 = ranges[3].1;
    doc.insert(at3, '\n');
    let _ = note_splice(&doc, model, 1, hash0, at3, 0, 1);
    let _ = (splice::take_tail_records_visited(), splice::take_tail_layout_reads());
    let pl1 = expect_pl(
        ts.layout_text_owned(&editor_input(&doc, &[], style), true, scale, max_w, Alignment::Start, Some(TextLayout::Paragraphs(pl0))),
        "frac-wrap-enter",
    );
    let wrapped_tail = pl1.paragraphs[5..].iter().filter(|p| p.has_multiple_visual_lines()).count();
    assert!(wrapped_tail > 0);
    assert!(splice::take_tail_layout_reads() <= wrapped_tail, "only wrapped tail paragraphs may touch p.layout");
    assert_bit_exact_parity(&pl1, &cold_settled(&doc, style, scale, max_w), &[0, at3 + 1, doc.len()], "frac-wrap-enter");
}

#[test]
fn multi_site_70_jump_edits_cap_materialization_and_snapshot_immutability() {
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let scale = 1.0;
    let max_w = Some(260.0);
    let model = 7991_200u64;
    let (mut doc, _) = build_doc(1_024, "\n", |i| format!("site {i:04} body text"));
    let mut ts = local_text_system();
    let mut hash = keying::fx_hash_bytes(doc.as_bytes());
    let mut rev = 1u64;
    ParagraphLayout::note_edit_hint(doc.as_ptr().addr(), doc.len(), model, rev, hash, None);
    let cur_raw = expect_pl(ts.layout_text_owned(&editor_input(&doc, &[], style), true, scale, max_w, Alignment::Start, None), "jump-init");
    let mut cur = finish_fill(&mut ts, cur_raw);
    let snap0 = Rc::clone(&cur);
    let snap0_p500 = { let p = snap0.paragraph(500).unwrap(); (p.start, p.end, p.y.to_bits(), p.line_offset) };
    let mut held_before_cap: Option<(Rc<ParagraphLayout>, (u32, u32, u32, u32))> = None;
    let mut materializations = 0usize;

    // Descending jump sites (900, 890, 880, ...) guarantee each edit prepends a distinct new span.
    for step in 0..70usize {
        let target_line = 900 - step * 10;
        let p = cur.paragraph(target_line).unwrap();
        let at = p.end_byte();
        let before_spans = cur.shift_span_count();
        if before_spans == MAX_SHIFT_SPANS && held_before_cap.is_none() {
            let sp = cur.paragraph(950).unwrap();
            held_before_cap = Some((Rc::clone(&cur), (sp.start, sp.end, sp.y.to_bits(), sp.line_offset)));
        }
        let ins = if step % 3 == 0 { "\n" } else { "+" };
        doc.insert_str(at, ins);
        hash = note_splice(&doc, model, rev, hash, at, 0, ins.len());
        rev += 1;
        let _ = (splice::take_tail_records_visited(), splice::take_tail_layout_reads());
        cur = expect_pl(
            ts.layout_text_owned(&editor_input(&doc, &[], style), true, scale, max_w, Alignment::Start, Some(TextLayout::Paragraphs(cur))),
            "jump-edit",
        );
        let visited = splice::take_tail_records_visited();
        let layout_reads = splice::take_tail_layout_reads();
        assert_eq!(layout_reads, 0, "step {step}: jump edits and cap materialization must read 0 tail layouts");
        if before_spans < MAX_SHIFT_SPANS {
            assert_eq!(visited, 0, "step {step}: <= 64 spans must visit 0 tail records");
            assert!(cur.shift_span_count() <= MAX_SHIFT_SPANS);
        } else {
            assert!(visited > 0, "step {step}: exceeding 64 spans must materialize tail");
            assert_eq!(cur.shift_span_count(), 0, "step {step}: cap materialization must reset to Empty");
            materializations += 1;
        }
    }
    assert_eq!(materializations, 1, "70 descending jump edits must trigger exactly one 65th-span materialization");
    assert!(cur.shift_span_count() > 0 && cur.shift_span_count() < MAX_SHIFT_SPANS);

    // Held snapshots (both initial and pre-cap) remain completely immutable.
    assert_eq!({ let p = snap0.paragraph(500).unwrap(); (p.start, p.end, p.y.to_bits(), p.line_offset) }, snap0_p500);
    let (snap_cap, want_cap) = held_before_cap.expect("captured pre-cap snapshot");
    assert_eq!(snap_cap.shift_span_count(), MAX_SHIFT_SPANS);
    assert_eq!({ let p = snap_cap.paragraph(950).unwrap(); (p.start, p.end, p.y.to_bits(), p.line_offset) }, want_cap);

    assert_bit_exact_parity(&cur, &cold_settled(&doc, style, scale, max_w), &[0, doc.len() / 3, (doc.len() * 2) / 3, doc.len()], "jump-70-final");
}

#[test]
fn lazy_waiting_runs_fill_in_place_resize_rebreak_and_fallback_retain_with_active_shifts() {
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let scale = 1.0;
    let max_w = Some(360.0);
    let model = 7991_300u64;
    let (mut doc, ranges) = build_doc(1_200, "\n", |i| format!("lazy {i:04} ascii line"));
    let mut ts = local_text_system();
    let hash0 = keying::fx_hash_bytes(doc.as_bytes());
    ParagraphLayout::note_edit_hint(doc.as_ptr().addr(), doc.len(), model, 1, hash0, None);
    let pl0 = expect_pl(ts.layout_text_owned(&editor_input(&doc, &[], style), true, scale, max_w, Alignment::Start, None), "lazy-init");
    assert!(pl0.waiting(), "1,200-line doc must defer waiting runs");

    // 1. Insert newline at paragraph 2 while runs are waiting -> non-empty ShiftTable + 0 tail visits.
    let at2 = ranges[2].1;
    doc.insert(at2, '\n');
    let _ = note_splice(&doc, model, 1, hash0, at2, 0, 1);
    let _ = (splice::take_tail_records_visited(), splice::take_tail_layout_reads());
    let mut pl1 = expect_pl(
        ts.layout_text_owned(&editor_input(&doc, &[], style), true, scale, max_w, Alignment::Start, Some(TextLayout::Paragraphs(pl0))),
        "lazy-enter",
    );
    assert_eq!(splice::take_tail_records_visited(), 0);
    assert_eq!(splice::take_tail_layout_reads(), 0);
    assert!(pl1.waiting());
    assert_eq!(pl1.shift_span_count(), 1);

    // `has_waiting_in_rows` honors shifted y bounds.
    let mid_y = pl1.height * 0.5;
    assert!(pl1.has_waiting_in_rows(mid_y, mid_y + 40.0));
    assert!(!pl1.has_waiting_in_rows(-100.0, -10.0));
    assert!(!pl1.has_waiting_in_rows(pl1.height + 10.0, pl1.height + 100.0));

    // 2. Partial `fill_paragraphs_in_place` splits a waiting run under active shifts.
    let moved = ts.fill_paragraphs_in_place(&mut pl1, std::time::Duration::MAX, (mid_y, mid_y + 120.0), 0.0).expect("fill");
    assert!(!moved);
    assert!(pl1.waiting());
    let mut drain_ts = local_text_system();
    let drained1 = finish_fill(&mut drain_ts, Rc::clone(&pl1));
    assert_bit_exact_parity(&drained1, &cold_settled(&doc, style, scale, max_w), &[0, at2 + 1, doc.len() / 2, doc.len()], "lazy-partial-fill");

    // 3. Resize rebreak while shifts are active (narrow then restore).
    let pl_narrow = expect_pl(
        ts.layout_text_owned(&editor_input(&doc, &[], style), true, scale, Some(150.0), Alignment::Start, Some(TextLayout::Paragraphs(pl1))),
        "lazy-resize-narrow",
    );
    let drained_narrow = finish_fill(&mut local_text_system(), pl_narrow);
    assert_bit_exact_parity(&drained_narrow, &cold_settled(&doc, style, scale, Some(150.0)), &[0, at2 + 1, doc.len() / 2, doc.len()], "lazy-resize-narrow");

    // 4. `fallback_retain`: Tier 2 dirty refresh AND `prepare_prev_across_fallback` poison path under active shifts!
    let mut fb_ts = TextSystem::with_config(FontConfig::new().fonts(&[INTER]).families("Inter", "Inter").system_fonts(false));
    let (mut fb_doc, fb_ranges) = build_doc(320, "\n", |i| {
        if i == 20 { "line 020 with 漢字 CJK".into() } else { format!("plain {i:03} latin row") }
    });
    let fb_model = 7991_350u64;
    let mut fb_hash = keying::fx_hash_bytes(fb_doc.as_bytes());
    let mut fb_rev = 1u64;
    ParagraphLayout::note_edit_hint(fb_doc.as_ptr().addr(), fb_doc.len(), fb_model, fb_rev, fb_hash, None);
    let fb0_raw = expect_pl(fb_ts.layout_text_owned(&editor_input(&fb_doc, &[], style), true, scale, max_w, Alignment::Start, None), "fb-init");
    let fb0 = finish_fill(&mut fb_ts, fb0_raw);
    // Create active shift on paragraph 2 before fallback arrival.
    let fb_at2 = fb_ranges[2].1;
    fb_doc.insert(fb_at2, '\n');
    fb_hash = note_splice(&fb_doc, fb_model, fb_rev, fb_hash, fb_at2, 0, 1);
    fb_rev += 1;
    let fb1 = expect_pl(
        fb_ts.layout_text_owned(&editor_input(&fb_doc, &[], style), true, scale, max_w, Alignment::Start, Some(TextLayout::Paragraphs(fb0))),
        "fb-shifted",
    );
    assert_eq!(fb1.shift_span_count(), 1);
    let fb1_snap = Rc::clone(&fb1);

    // Register synthetic CJK fallback font -> Tier 2 same-key refresh under active shift.
    let blob = Blob::from_vec(make_test_font("Test CJK Shift 7991", &['漢', '字'], false));
    assert!(fb_ts.register_cjk_entries(vec![(PathBuf::from("test-cjk-shift-7991.ttf"), blob)]));
    fb_ts.invalidate_for_system_fallback();
    let fb_tier2_raw = expect_pl(
        fb_ts.layout_text(&editor_input(&fb_doc, &[], style), true, scale, max_w, Alignment::Start, Some(&TextLayout::Paragraphs(Rc::clone(&fb1_snap)))),
        "fb-tier2",
    );
    let fb_tier2 = finish_fill(&mut fb_ts, fb_tier2_raw);
    let mut fb_cold_ts = TextSystem::with_config(FontConfig::new().fonts(&[INTER]).families("Inter", "Inter").system_fonts(false));
    let blob2 = Blob::from_vec(make_test_font("Test CJK Shift 7991", &['漢', '字'], false));
    assert!(fb_cold_ts.register_cjk_entries(vec![(PathBuf::from("test-cjk-shift-7991.ttf"), blob2)]));
    let fb_cold2_raw = expect_pl(fb_cold_ts.layout_text(&editor_input(&fb_doc, &[], style), true, scale, max_w, Alignment::Start, None), "fb-cold2");
    let fb_cold2 = finish_fill(&mut fb_cold_ts, fb_cold2_raw);
    assert_bit_exact_parity(&fb_tier2, &fb_cold2, &[0, fb_at2 + 1, fb_doc.len()], "fb-tier2");

    // Edit + arrival poison path (`prepare_prev_across_fallback`) using the shifted stale snapshot `fb1_snap`.
    assert_eq!(fb1_snap.shift_span_count(), 1);
    let mut fb_doc_ed = fb_doc.clone();
    fb_doc_ed.insert_str(fb_at2 + 1, "edit");
    let _ = note_splice(&fb_doc_ed, fb_model, fb_rev, fb_hash, fb_at2 + 1, 0, 4);
    let fb_poison_raw = expect_pl(
        fb_ts.layout_text_owned(&editor_input(&fb_doc_ed, &[], style), true, scale, max_w, Alignment::Start, Some(TextLayout::Paragraphs(fb1_snap))),
        "fb-poison",
    );
    let fb_poison = finish_fill(&mut fb_ts, fb_poison_raw);
    let fb_cold_ed_raw = expect_pl(fb_cold_ts.layout_text(&editor_input(&fb_doc_ed, &[], style), true, scale, max_w, Alignment::Start, None), "fb-cold-ed");
    let fb_cold_ed = finish_fill(&mut fb_cold_ts, fb_cold_ed_raw);
    assert_bit_exact_parity(&fb_poison, &fb_cold_ed, &[0, fb_at2 + 1, fb_doc_ed.len()], "fb-poison");
}

#[test]
fn shift_table_zero_ulp_negative_zero_partition_point_and_2_24_u32_max_fallbacks() {
    // 1. 0-ULP verbatim raw_y preservation when d_y == 0 (including `-0.0` and fractional bits).
    let empty = Rc::new(BrokenParagraph::default());
    let mut p = Paragraph::waiting_record(10, 20, 0.0, 16.0, 0.0, 0, None, Rc::clone(&empty), 1, 5, Flow::Ltr, false);
    p.set_raw_y_for_test(-0.0_f32);
    assert_eq!(p.y_shifted(ShiftDelta { d_byte: 4, d_y: 0, d_line: 0 }).to_bits(), (-0.0_f32).to_bits());
    p.set_raw_y_for_test(123.375_f32);
    assert_eq!(p.y_shifted(ShiftDelta { d_byte: -3, d_y: 0, d_line: 0 }).to_bits(), 123.375_f32.to_bits());
    assert_eq!(p.byte_range_shifted(ShiftDelta { d_byte: -3, d_y: 0, d_line: 0 }), (7, 17));
    p.set_raw_y_for_test(100.0_f32);
    assert_eq!(p.y_shifted(ShiftDelta { d_byte: 0, d_y: 40, d_line: 2 }).to_bits(), 140.0_f32.to_bits());

    // 2. ShiftTable::try_splice unit invariants: One -> Empty, overflow rejection, partition_point parity.
    let s1 = ShiftTable::Empty.try_splice(100, 10, 11, 1, ShiftDelta { d_byte: 3, d_y: 20, d_line: 1 }).unwrap();
    assert!(matches!(s1, ShiftTable::One(_)));
    let s0 = s1.try_splice(100, 10, 11, 1, ShiftDelta { d_byte: -3, d_y: -20, d_line: -1 }).unwrap();
    assert_eq!(s0, ShiftTable::Empty, "inverse delta must cancel One -> Empty");
    assert!(s1.try_splice(100, 10, 11, 1, ShiftDelta { d_byte: i32::MAX, d_y: 0, d_line: 0 }).is_none(), "i32 overflow must return None");

    let mut tbl = ShiftTable::Empty;
    let mut paras: Vec<Paragraph> = (0..128)
        .map(|i| Paragraph::waiting_record(i * 10, i * 10 + 8, (i * 20) as f64, 20.0, 50.0, i as u64, None, Rc::clone(&empty), 1, i as u32, Flow::Ltr, false))
        .collect();
    for step in 0..8usize {
        let idx = 110 - step * 12;
        tbl = tbl.try_splice(paras.len(), idx, idx + 1, 1, ShiftDelta { d_byte: 5, d_y: 20, d_line: 1 }).unwrap();
        paras[idx].set_bytes(idx * 10, idx * 10 + 8);
        let prev_sh = tbl.delta_at(idx - 1);
        let (prev_y, prev_lo) = (paras[idx - 1].y_shifted(prev_sh), paras[idx - 1].line_offset_shifted(prev_sh));
        paras[idx].set_placement(prev_y + 20.0, 0.0, prev_lo + 1);
    }
    for probe in (0..=150).map(|k| k as f32 * 20.0) {
        let got = tbl.partition_point(&paras, |q, sh| q.y_shifted(sh) + q.height < probe);
        let want = (0..paras.len()).position(|i| paras[i].y_shifted(tbl.delta_at(i)) + paras[i].height >= probe).unwrap_or(paras.len());
        assert_eq!(got, want, "partition_point mismatch at probe={probe}");
    }

    // 3. `2^24` height & `u32::MAX` line-offset fallback parity on real splice path.
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let scale = 1.0;
    let max_w = Some(300.0);
    for (case_idx, high_y, high_line_off) in [(0u64, true, false), (1u64, false, true)] {
        let (mut doc, ranges) = build_doc(16, "\n", |i| format!("edge {i:02} row"));
        let mut ts = local_text_system();
        let model = 7991_400 + case_idx;
        let hash0 = keying::fx_hash_bytes(doc.as_bytes());
        ParagraphLayout::note_edit_hint(doc.as_ptr().addr(), doc.len(), model, 1, hash0, None);
        let pl0_raw = expect_pl(ts.layout_text(&editor_input(&doc, &[], style), true, scale, max_w, Alignment::Start, None), "edge-init");
        let mut pl0 = finish_fill(&mut ts, pl0_raw);
        // Clone and push synthetic `2^24` height or `u32::MAX - 2` line_offset to exercise fallback guards.
        let mut synth = (*pl0).clone();
        if high_y {
            synth.height = 16_777_216.0;
        }
        if high_line_off {
            for (i, p) in Rc::make_mut(&mut synth.paragraphs).iter_mut().enumerate() {
                p.set_placement((i * 20) as f32, 0.0, (u32::MAX - 4).saturating_add(i as u32));
            }
        }
        pl0 = Rc::new(synth);
        let at0 = ranges[0].1;
        doc.insert(at0, '\n');
        let _ = note_splice(&doc, model, 1, hash0, at0, 0, 1);
        let _ = (splice::take_tail_records_visited(), splice::take_tail_layout_reads());
        let pl1 = expect_pl(
            ts.layout_text(&editor_input(&doc, &[], style), true, scale, max_w, Alignment::Start, Some(&TextLayout::Paragraphs(pl0))),
            "edge-fallback",
        );
        assert_eq!(pl1.shift_span_count(), 0, "case={case_idx}: 2^24 / u32::MAX guard must materialize fallback");
        assert!(splice::take_tail_records_visited() > 0, "case={case_idx}: guard must take fallback walk");
        assert_eq!(splice::take_tail_layout_reads(), 0, "case={case_idx}: single-line fallback must read 0 layouts");
        assert_eq!(pl1.paragraphs.len(), 17);
        assert_eq!(pl1.paragraph(16).unwrap().end_byte(), doc.len());
    }
}

#[test]
fn enter_and_backspace_on_shared_blank_between_nonblank_paragraphs_zero_cost_and_tail_scans() {
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let scale = 1.0;
    let max_w = Some(300.0);
    let model = 7991_500u64;
    // Start with `a\n\nb\n\nc` followed by thousands of tail paragraphs containing additional shared blanks,
    // so paragraph 1 is an isolated shared blank with nonblank neighbors (`a` and `b`) and no adjacent blank seed.
    let (mut doc, ranges) = build_doc(4_096, "\n", |i| match i {
        0 => "a".to_string(),
        1 | 3 => String::new(),
        2 => "b".to_string(),
        4 => "c".to_string(),
        _ if i % 16 == 0 => String::new(),
        _ => format!("tail {i:04} steady line"),
    });
    let mut ts = local_text_system();
    let mut hash = keying::fx_hash_bytes(doc.as_bytes());
    let mut rev = 1u64;
    ParagraphLayout::note_edit_hint(doc.as_ptr().addr(), doc.len(), model, rev, hash, None);
    let pl0_raw = expect_pl(
        ts.layout_text_owned(&editor_input(&doc, &[], style), true, scale, max_w, Alignment::Start, None),
        "shared-blank-init",
    );
    let pl0 = finish_fill(&mut ts, pl0_raw);
    assert!(pl0.paragraphs[1].is_blank() && !pl0.paragraphs[0].is_blank() && !pl0.paragraphs[2].is_blank());
    assert!(Rc::strong_count(&pl0.paragraphs[1].layout) > 1, "paragraph 1 must share blank Rc with distant blanks");
    assert!(Rc::ptr_eq(&pl0.paragraphs[1].layout, &pl0.paragraphs[3].layout));
    let blank_ptr = Rc::as_ptr(&pl0.paragraphs[1].layout);

    // 1. Press Enter on paragraph 1 (`a\n\nb\n\nc` -> `a\n\n\nb\n\nc`): 0 tail visits AND 0 cache-cost scans!
    let at1 = ranges[1].0;
    doc.insert(at1, '\n');
    hash = note_splice(&doc, model, rev, hash, at1, 0, 1);
    rev += 1;
    let _ = (splice::take_tail_records_visited(), splice::take_tail_layout_reads(), take_cache_cost_scans());
    let pl1 = expect_pl(
        ts.layout_text_owned(&editor_input(&doc, &[], style), true, scale, max_w, Alignment::Start, Some(TextLayout::Paragraphs(pl0))),
        "shared-blank-enter",
    );
    assert_eq!(splice::take_tail_records_visited(), 0, "Enter on shared blank must visit 0 tail paragraphs");
    assert_eq!(splice::take_tail_layout_reads(), 0, "Enter on shared blank must read 0 tail layouts");
    assert_eq!(take_cache_cost_scans(), 0, "Enter on shared blank between nonblank rows must not scan paragraphs for cache_cost");
    assert_eq!(pl1.paragraphs.len(), 4_097);
    assert_eq!(pl1.shift_span_count(), 1);
    assert_eq!(Rc::as_ptr(&pl1.paragraphs[1].layout), blank_ptr);
    assert_eq!(Rc::as_ptr(&pl1.paragraphs[2].layout), blank_ptr);
    assert_eq!(Rc::as_ptr(&pl1.paragraphs[4].layout), blank_ptr);
    assert_eq!(pl1.cache_cost_fast(), pl1.cache_cost_parts_uncounted().0);
    let cold1 = cold_settled(&doc, style, scale, max_w);
    assert_eq!(pl1.cache_cost_fast(), cold1.cache_cost_parts_uncounted().0);
    assert_bit_exact_parity(&pl1, &cold1, &[0, at1, at1 + 1, ranges[2].0 + 1, doc.len()], "shared-blank-enter");

    // 2. Backspace that newline (`a\n\n\nb\n\nc` -> `a\n\nb\n\nc`): still 0 tail visits, 0 cache-cost scans, One -> Empty!
    doc.remove(at1);
    let _ = note_splice(&doc, model, rev, hash, at1, 1, 0);
    let _ = (splice::take_tail_records_visited(), splice::take_tail_layout_reads(), take_cache_cost_scans());
    let pl2 = expect_pl(
        ts.layout_text_owned(&editor_input(&doc, &[], style), true, scale, max_w, Alignment::Start, Some(TextLayout::Paragraphs(pl1))),
        "shared-blank-backspace",
    );
    assert_eq!(splice::take_tail_records_visited(), 0, "Backspace on shared blank must visit 0 tail paragraphs");
    assert_eq!(splice::take_tail_layout_reads(), 0);
    assert_eq!(take_cache_cost_scans(), 0, "Backspace on shared blank must not scan paragraphs for cache_cost");
    assert_eq!(pl2.paragraphs.len(), 4_096);
    assert_eq!(pl2.shift_span_count(), 0, "Backspace must cancel One -> Empty");
    assert_eq!(pl2.cache_cost_fast(), pl2.cache_cost_parts_uncounted().0);
    let cold2 = cold_settled(&doc, style, scale, max_w);
    assert_eq!(pl2.cache_cost_fast(), cold2.cache_cost_parts_uncounted().0);
    assert_bit_exact_parity(&pl2, &cold2, &[0, at1, ranges[2].0, doc.len()], "shared-blank-backspace");
}