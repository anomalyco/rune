//! Regression tests for in-place single-row replacement in `FixedWrapCache` (`#9178`).

#![forbid(unsafe_code)]

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use super::super::super::*;
use super::super::{AsciiLine, FixedWrapCfg, FixedWrapMetrics};
use super::rows::{CHUNK_MIN_BUDGET, CHUNK_ROWS, take_row_chunk_allocs};
use super::{
    BreakGroupPlan, FIXED_WRAP_CACHE_MAX_BYTES, FIXED_WRAP_ROW_MAX_BYTES, FixedWrapCache,
    MonoCellSums, WrapCacheCursor, WrapCacheLookup, WrapCacheStamp, WrapStage, encode_break_groups,
    finish_layout_wrap_cache, finish_spliced_wrap_cache, finish_spliced_wrap_cache_with_len, measure_break_groups,
    take_wrap_cache_merge_peak_bytes, try_rebreak_fixed_wrap_run,
};

const INTER: &[u8] = include_bytes!("../../../../../rune/assets/Inter-Regular.ttf");
const PLEX: &[u8] = include_bytes!("../../../../../rune/assets/IBMPlexMono-Regular.ttf");
const STYLE_KEY: u64 = 0x9178_cafe;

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

fn wc_of(pl: &ParagraphLayout) -> Rc<RefCell<FixedWrapCache>> {
    Rc::clone(pl.lazy.as_deref().and_then(|l| l.wrap_cache.as_ref()).expect("wrap_cache"))
}

fn build_doc(count: usize, sep: &str, trailing_sep: bool, make_line: impl Fn(usize) -> String) -> (String, Vec<(usize, usize)>) {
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
    if trailing_sep {
        doc.push_str(sep);
    }
    (doc, ranges)
}

fn drain_clone(pl: &Rc<ParagraphLayout>) -> Rc<ParagraphLayout> {
    let mut ts = local_text_system();
    let mut out = Rc::clone(pl);
    if out.waiting() {
        assert!(ts.fill_paragraphs_in_place(&mut out, Duration::MAX, (0.0, f32::INFINITY), f32::INFINITY).is_some());
        assert!(!out.waiting(), "drain must settle every waiting paragraph");
    }
    out
}

fn assert_layout_bits_eq(got: &ParagraphLayout, want: &ParagraphLayout, label: &str) {
    assert_eq!(got.height.to_bits(), want.height.to_bits(), "{label}: height");
    assert_eq!(got.width.to_bits(), want.width.to_bits(), "{label}: width");
    assert_eq!(got.full_width.to_bits(), want.full_width.to_bits(), "{label}: full_width");
    assert_eq!(got.total_visual_lines(), want.total_visual_lines(), "{label}: visual lines");
    assert_eq!(got.paragraphs.len(), want.paragraphs.len(), "{label}: paragraph count");
    for (idx, (g, w)) in got.resolved_paragraphs().zip(want.resolved_paragraphs()).enumerate() {
        assert_eq!(
            (g.start, g.end, g.lines, g.key, g.flow(), g.is_shaped(), g.is_run(), g.is_fixed_wrap(), g.height.to_bits(), g.widths[0].to_bits(), g.widths[1].to_bits()),
            (w.start, w.end, w.lines, w.key, w.flow(), w.is_shaped(), w.is_run(), w.is_fixed_wrap(), w.height.to_bits(), w.widths[0].to_bits(), w.widths[1].to_bits()),
            "{label}: paragraph {idx} mismatch",
        );
    }
}

fn prop_style() -> TextStyle {
    TextStyle::new(14.0, 400.0).lh(20.0)
}

fn make_uniform_cache(
    ascii: &AsciiLine,
    style: TextStyle,
    mw: f32,
    count: usize,
    line: &str,
    sep: &str,
    trailing_sep: bool,
    cap: usize,
    with_groups: bool,
) -> (String, Vec<(usize, usize)>, FixedWrapCfg, Rc<RefCell<FixedWrapCache>>) {
    let base_spec = editor_input("", style);
    let fw = FixedWrapCfg::from_ascii(ascii, style.family, 1.0, Some(mw), base_spec.mono_tab_columns, base_spec.wrap_anywhere)
        .expect("fixed wrap cfg");
    let (doc, ranges) = build_doc(count, sep, trailing_sep, |_| line.to_owned());
    let crlf = sep == "\r\n";
    let metrics = fw.measure_line(ascii, line, false).expect("measure line");
    let mut gbuf = Vec::new();
    if with_groups {
        let plan = BreakGroupPlan::from_ascii_cfg(ascii, fw).expect("group plan");
        assert!(encode_break_groups(plan, fw, ascii, line.as_bytes(), Flow::Ltr, false, false, None, &mut gbuf));
        let mut mono = MonoCellSums::default();
        assert!(measure_break_groups(plan, &gbuf, mw, ascii.height, &mut mono).is_some());
    }
    let mut stage = WrapStage::with_max_bytes(cap);
    for (i, &(s, e)) in ranges.iter().enumerate() {
        let row_crlf = crlf && (trailing_sep || i + 1 < count);
        if with_groups {
            stage.push_row_with_groups(s, e - s, metrics, true, row_crlf, &gbuf);
        } else {
            stage.push_row(s, e - s, metrics, true, row_crlf);
        }
    }
    let stamp = WrapCacheStamp::from_ascii_cfg(doc.len(), STYLE_KEY, 1, 0, ascii, fw);
    let rc = finish_layout_wrap_cache(None, Some((stamp, stamp)), None, stage).expect("wrap cache");
    assert_eq!(rc.borrow().row_count(), count);
    assert_eq!(rc.borrow().gauge_bytes(), rc.borrow().heap_bytes());
    (doc, ranges, fw, rc)
}

fn run_splice_edit(
    prev: Rc<RefCell<FixedWrapCache>>,
    ascii: &AsciiLine,
    spec: &TextInput<'_>,
    mw: f32,
    old_len: usize,
    edit: (usize, usize, usize),
    cap: usize,
) -> Rc<RefCell<FixedWrapCache>> {
    let staged = WrapStage::with_existing_bytes(cap, prev.borrow().heap_bytes());
    finish_spliced_wrap_cache(Some(prev), ascii, spec, 1.0, Some(mw), STYLE_KEY, true, old_len, edit, 1, 1, 0, staged)
        .expect("spliced wrap cache")
}

#[test]
fn single_row_edit_replaces_in_place_unique_cow_and_drops_only_edited_groups() {
    let style = prop_style();
    let mw = 320.0;
    let deferred = 600usize;
    let total_rows = EAGER_START + deferred + EAGER_END;
    let (base_doc, _) = build_doc(total_rows, "\n", false, |i| {
        format!("row {i:04} AV To alpha beta gamma delta epsilon zeta eta theta iota word word word word end")
    });

    let prepare = |doc: &str| {
        let mut ts = local_text_system();
        let spec = editor_input(doc, style);
        let mut pl = unwrap_pl(ts.layout_text_owned(&spec, true, 1.0, Some(mw), Alignment::Start, None));
        let y = pl.height * 0.25;
        assert!(ts.fill_paragraphs_in_place(&mut pl, Duration::MAX, (y, y + 20.0), 0.0).is_some());
        ts.last_paragraphs = None;
        ts.paragraphs.clear();
        let wc = wc_of(&pl);
        let c = wc.borrow();
        assert!(c.is_chunked() && c.row_count() == deferred);
        let snap = c.row_snapshot();
        let (cache_idx, row_start, row_end) = pl
            .resolved_paragraphs()
            .find_map(|p| {
                if !p.is_shaped() {
                    return None;
                }
                let (start, end) = (p.start as usize, p.end as usize);
                let idx = snap.binary_search_by_key(&start, |r| r.0).ok()?;
                (idx >= CHUNK_ROWS && idx + CHUNK_ROWS * 4 < snap.len()).then_some((idx, start, end))
            })
            .expect("shaped cached middle row");
        assert!(c.row_has_groups_at(cache_idx));
        drop(c);
        drop(wc);
        (ts, pl, cache_idx, row_start, row_end)
    };

    // Unique owner: 0 RowChunk allocations, edited row's groups dropped, 15 siblings kept.
    let (mut ts_u, mut pl_u, cache_idx, row_start, row_end) = prepare(&base_doc);
    let mut edited = base_doc.clone();
    edited.insert_str(row_start + 12, "Q");
    let edit_spec = editor_input(&edited, style);
    let _ = take_row_chunk_allocs();
    pl_u = unwrap_pl(ts_u.layout_text_owned(&edit_spec, true, 1.0, Some(mw), Alignment::Start, Some(TextLayout::Paragraphs(pl_u))));
    assert_eq!(take_row_chunk_allocs(), 0, "unique 1-byte edit must allocate 0 RowChunks");
    {
        let wc = wc_of(&pl_u);
        let c = wc.borrow();
        assert!(c.is_chunked() && c.row_count() == deferred);
        assert!(!c.row_has_groups_at(cache_idx), "edited row must drop stale break groups");
        let chunk_base = (cache_idx / CHUNK_ROWS) * CHUNK_ROWS;
        for ri in 0..CHUNK_ROWS {
            let idx = chunk_base + ri;
            if idx != cache_idx {
                assert!(c.row_has_groups_at(idx), "sibling row {idx} must retain break groups");
            }
        }
        assert_eq!(c.row_snapshot()[cache_idx].1, (row_end - row_start) + 1);
        assert_eq!(c.gauge_bytes(), c.heap_bytes());
    }

    // Evict edited row and verify narrow/widen reflow parity against fresh cold layouts.
    let _ = ts_u.evict_offscreen_paragraphs_in_place(&mut pl_u, &edited, (0.0, 20.0), &[], Duration::MAX);
    let mut cold_ts = local_text_system();
    for w in [240.0f32, 319.5, 420.0] {
        pl_u = unwrap_pl(ts_u.layout_text_owned(&edit_spec, true, 1.0, Some(w), Alignment::Start, Some(TextLayout::Paragraphs(pl_u))));
        let cold = unwrap_pl(cold_ts.layout_text(&edit_spec, true, 1.0, Some(w), Alignment::Start, None));
        assert_eq!(
            (pl_u.height.to_bits(), pl_u.width.to_bits(), pl_u.full_width.to_bits(), pl_u.total_visual_lines()),
            (cold.height.to_bits(), cold.width.to_bits(), cold.full_width.to_bits(), cold.total_visual_lines()),
            "reflow parity at width {w}",
        );
        assert_layout_bits_eq(&drain_clone(&pl_u), &drain_clone(&cold), "drained-reflow");
    }

    // CoW-shared owner: exactly 1 RowChunk allocation; all other chunks/GroupBlocks stay shared
    // and the retained snapshot remains byte-for-byte immutable.
    let (mut ts_s, pl_s, idx_s, rs_s, _) = prepare(&base_doc);
    let snap = Rc::clone(&pl_s);
    let snap_wc = wc_of(&snap);
    let (snap_rows, snap_bytes, snap_gb) = {
        let c = snap_wc.borrow();
        (c.full_row_snapshot(), c.heap_bytes(), c.group_block_count())
    };
    let total_chunks = deferred.div_ceil(CHUNK_ROWS);
    let mut edited_s = base_doc;
    edited_s.insert_str(rs_s + 12, "Q");
    let edit_spec_s = editor_input(&edited_s, style);
    let _ = take_row_chunk_allocs();
    let pl_s2 = unwrap_pl(ts_s.layout_text_owned(&edit_spec_s, true, 1.0, Some(mw), Alignment::Start, Some(TextLayout::Paragraphs(pl_s))));
    assert_eq!(take_row_chunk_allocs(), 1, "shared CoW 1-byte edit must allocate exactly 1 RowChunk");
    let wc_s2 = wc_of(&pl_s2);
    assert_ne!(Rc::as_ptr(&wc_s2), Rc::as_ptr(&snap_wc));
    {
        let (old_c, new_c) = (snap_wc.borrow(), wc_s2.borrow());
        assert_eq!(old_c.full_row_snapshot(), snap_rows);
        assert_eq!((old_c.heap_bytes(), old_c.gauge_bytes()), (snap_bytes, snap_bytes));
        assert_eq!(old_c.shared_chunk_count(&new_c), total_chunks - 1);
        assert_eq!(old_c.shared_group_block_count(&new_c), snap_gb - 1);
        assert!(old_c.row_has_groups_at(idx_s));
        assert!(!new_c.row_has_groups_at(idx_s));
        assert_eq!(new_c.row_count(), deferred);
        assert_eq!(new_c.gauge_bytes(), new_c.heap_bytes());
    }
}

#[test]
fn full_budget_cache_replaces_in_place_without_dropping_or_repacking() {
    let mut ts = local_text_system();
    let style = prop_style();
    let ascii = ts.ascii_line_with(style, 1.0, false, &[]).expect("ascii");
    let mw = 320.0;
    let line = "alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu";
    let count = 3_000usize;

    // 1. Plain chunked cache at exact cap (zero shift headroom): delta == 0 and delta == +1.
    let (mut doc, ranges, fw, rc) = make_uniform_cache(&ascii, style, mw, count, line, "\n", true, 512 * 1024, false);
    let exact_cap = rc.borrow().heap_bytes();
    assert!(rc.borrow().is_chunked() && exact_cap >= CHUNK_MIN_BUDGET);

    let (s, e) = ranges[40];
    let old_len = doc.len();
    doc.replace_range(s..s + 1, "A");
    let spec0 = editor_input(&doc, style);
    let _ = take_row_chunk_allocs();
    let rc = run_splice_edit(rc, &ascii, &spec0, mw, old_len, (s, e + 1, e + 1), exact_cap);
    assert_eq!(take_row_chunk_allocs(), 0, "full-budget delta=0 allocs");
    {
        let c = rc.borrow();
        let stamp = WrapCacheStamp::from_ascii_cfg(doc.len(), STYLE_KEY, 1, 0, &ascii, fw);
        assert_eq!((c.row_count(), c.heap_bytes(), c.gauge_bytes()), (count, exact_cap, exact_cap));
        assert!(c.lookup_hit(&stamp, s, e - s, mw).is_some());
    }

    let old_len = doc.len();
    doc.insert(s + 2, 'Z');
    let spec1 = editor_input(&doc, style);
    let _ = take_row_chunk_allocs();
    let rc = run_splice_edit(rc, &ascii, &spec1, mw, old_len, (s, e + 1, e + 2), exact_cap);
    assert_eq!(take_row_chunk_allocs(), 0, "full-budget delta=+1 allocs");
    {
        let c = rc.borrow();
        assert_eq!((c.row_count(), c.heap_bytes(), c.gauge_bytes()), (count, exact_cap, exact_cap));
        let snap = c.row_snapshot();
        assert_eq!(snap[40].1, (e - s) + 1);
        assert_eq!(snap[41].0, ranges[41].0 + 1);
    }

    // 2. Full-budget cache with GroupBlocks: edited row drops groups while 15 siblings stay intact.
    let (mut doc_g, ranges_g, _, rc_g) = make_uniform_cache(&ascii, style, mw, count, line, "\n", true, 2 * 1024 * 1024, true);
    let exact_cap_g = rc_g.borrow().heap_bytes();
    assert!(rc_g.borrow().is_chunked() && exact_cap_g >= CHUNK_MIN_BUDGET);
    let (sg, eg) = ranges_g[72];
    let old_len_g = doc_g.len();
    doc_g.insert(sg + 3, 'W');
    let spec_g = editor_input(&doc_g, style);
    let _ = take_row_chunk_allocs();
    let rc_g = run_splice_edit(rc_g, &ascii, &spec_g, mw, old_len_g, (sg, eg + 1, eg + 2), exact_cap_g);
    assert_eq!(take_row_chunk_allocs(), 0, "full-budget grouped delta=+1 allocs");
    {
        let c = rc_g.borrow();
        assert_eq!(c.row_count(), count);
        assert!(c.heap_bytes() <= exact_cap_g && c.gauge_bytes() == c.heap_bytes());
        assert!(!c.row_has_groups_at(72));
        let base = (72 / CHUNK_ROWS) * CHUNK_ROWS;
        for ri in 0..CHUNK_ROWS {
            if base + ri != 72 {
                assert!(c.row_has_groups_at(base + ri), "sibling {} must stay grouped", base + ri);
            }
        }
    }
}

#[test]
fn active_shifts_small_budget_crlf_eof_and_fail_closed_fallbacks() {
    let mut ts = local_text_system();
    let style = prop_style();
    let ascii = ts.ascii_line_with(style, 1.0, false, &[]).expect("ascii");
    let mw = 320.0;
    let cap = 256 * 1024usize;
    let line = "alpha beta gamma delta epsilon zeta eta theta iota kappa";
    let count = 600usize;

    // 1. Active shifts before the edited row: 0 allocs and exact coordinates across all rows.
    let (mut doc, ranges, fw, mut rc) = make_uniform_cache(&ascii, style, mw, count, line, "\n", true, cap, false);
    let (s20, e20) = ranges[20];
    let old_len = doc.len();
    doc.insert_str(s20 + 2, "12345");
    rc = run_splice_edit(rc, &ascii, &editor_input(&doc, style), mw, old_len, (s20, e20 + 1, e20 + 6), cap);
    assert!(rc.borrow().shift_count() >= 1);
    let (s100, e100) = (ranges[100].0 + 5, ranges[100].1 + 5);
    let old_len = doc.len();
    doc.replace_range(s100 + 2..s100 + 5, "");
    let _ = take_row_chunk_allocs();
    rc = run_splice_edit(rc, &ascii, &editor_input(&doc, style), mw, old_len, (s100, e100 + 1, e100 - 2), cap);
    assert_eq!(take_row_chunk_allocs(), 0, "edit with prior active shift must allocate 0 RowChunks");
    {
        let c = rc.borrow();
        let stamp = WrapCacheStamp::from_ascii_cfg(doc.len(), STYLE_KEY, 1, 0, &ascii, fw);
        assert_eq!(c.row_count(), count);
        assert!(c.shift_count() >= 2);
        assert!(c.lookup_hit(&stamp, s100, (e100 - s100) - 3, mw).is_some());
        let snap = c.row_snapshot();
        assert_eq!(snap[50], (ranges[50].0 + 5, line.len(), snap[50].2));
        assert_eq!(snap[100].0, s100);
        assert_eq!(snap[100].1, line.len() - 3);
        assert_eq!(snap[200], (ranges[200].0 + 2, line.len(), snap[200].2));
        assert_eq!(c.gauge_bytes(), c.heap_bytes());
    }

    // 2. Small-budget cache stays flat (no replacement); shrinking cap below threshold downgrades.
    let (mut doc_f, ranges_f, _, rc_f) = make_uniform_cache(&ascii, style, mw, count, line, "\n", true, CHUNK_MIN_BUDGET - 1, false);
    assert!(!rc_f.borrow().is_chunked());
    let (sf, ef) = ranges_f[30];
    let old_len_f = doc_f.len();
    doc_f.insert(sf + 1, 'X');
    let rc_f = run_splice_edit(rc_f, &ascii, &editor_input(&doc_f, style), mw, old_len_f, (sf, ef + 1, ef + 2), CHUNK_MIN_BUDGET - 1);
    assert!(!rc_f.borrow().is_chunked() && rc_f.borrow().row_count() == count - 1);

    let (mut doc_d, ranges_d, _, rc_d) = make_uniform_cache(&ascii, style, mw, count, line, "\n", true, cap, false);
    let (sd, ed) = ranges_d[30];
    let old_len_d = doc_d.len();
    doc_d.insert(sd + 1, 'X');
    let rc_d = run_splice_edit(rc_d, &ascii, &editor_input(&doc_d, style), mw, old_len_d, (sd, ed + 1, ed + 2), CHUNK_MIN_BUDGET - 1);
    assert!(!rc_d.borrow().is_chunked() && rc_d.borrow().row_count() == count - 1);

    // 3. CRLF edit preserves `crlf` flag and 0 chunk allocs; CRLF end-to-end matches cold layout.
    let (mut doc_cr, ranges_cr, _, rc_cr) = make_uniform_cache(&ascii, style, mw, count, line, "\r\n", true, cap, false);
    let (sc, ec) = ranges_cr[30];
    let old_len_cr = doc_cr.len();
    doc_cr.insert(sc + 1, 'Q');
    let _ = take_row_chunk_allocs();
    let rc_cr = run_splice_edit(rc_cr, &ascii, &editor_input(&doc_cr, style), mw, old_len_cr, (sc, ec + 2, ec + 3), cap);
    assert_eq!(take_row_chunk_allocs(), 0, "CRLF 1-byte edit allocs");
    {
        let c = rc_cr.borrow();
        assert_eq!(c.row_count(), count);
        assert!(c.rows.get(30).expect("row 30").crlf());
        assert_eq!(c.row_snapshot()[31].0, ranges_cr[31].0 + 1);
    }
    let (mut cr_doc, _) = build_doc(EAGER_START + count + EAGER_END, "\r\n", false, |i| format!("row {i:04} {line}"));
    let mut ts_cr = local_text_system();
    let mut pl_cr = unwrap_pl(ts_cr.layout_text_owned(&editor_input(&cr_doc, style), true, 1.0, Some(mw), Alignment::Start, None));
    let y_cr = pl_cr.height * 0.25;
    assert!(ts_cr.fill_paragraphs_in_place(&mut pl_cr, Duration::MAX, (y_cr, y_cr + 20.0), 0.0).is_some());
    ts_cr.last_paragraphs = None;
    ts_cr.paragraphs.clear();
    let snap_cr = wc_of(&pl_cr).borrow().row_snapshot();
    let cr_at = pl_cr
        .resolved_paragraphs()
        .find_map(|p| {
            let start = p.start as usize;
            (p.is_shaped() && snap_cr.binary_search_by_key(&start, |r| r.0).is_ok()).then_some(start)
        })
        .expect("shaped CRLF row");
    cr_doc.insert(cr_at + 10, 'Z');
    let _ = take_row_chunk_allocs();
    pl_cr = unwrap_pl(ts_cr.layout_text_owned(&editor_input(&cr_doc, style), true, 1.0, Some(mw), Alignment::Start, Some(TextLayout::Paragraphs(pl_cr))));
    assert_eq!(take_row_chunk_allocs(), 0, "end-to-end CRLF edit allocs");
    let mut cold_ts = local_text_system();
    let cold_cr = unwrap_pl(cold_ts.layout_text(&editor_input(&cr_doc, style), true, 1.0, Some(mw), Alignment::Start, None));
    assert_layout_bits_eq(&drain_clone(&pl_cr), &drain_clone(&cold_cr), "crlf-e2e");

    // 4. Exact EOF row without trailing newline replaces in place; gaining `\n` or bare `\r` fails closed.
    let (mut doc_eof, ranges_eof, _, rc_eof) = make_uniform_cache(&ascii, style, mw, count, line, "\n", false, cap, false);
    let (sl, el) = ranges_eof[count - 1];
    let old_len_eof = doc_eof.len();
    doc_eof.insert(sl + 1, 'E');
    let _ = take_row_chunk_allocs();
    let rc_eof = run_splice_edit(rc_eof, &ascii, &editor_input(&doc_eof, style), mw, old_len_eof, (sl, el, el + 1), cap);
    assert_eq!(take_row_chunk_allocs(), 0, "EOF without newline allocs");
    assert_eq!(rc_eof.borrow().row_count(), count);

    // 5. Non-ASCII replacement keeps an invalid alignment slot (miss, 0 groups); other
    //    fail-closed fallbacks still remove the edited row(s).
    {
        let (mut d, r, _, base_rc) = make_uniform_cache(&ascii, style, mw, count, line, "\n", true, cap, true);
        let (a, b) = r[30];
        let olen = d.len();
        let rep = "alph\u{00e9} beta";
        d.replace_range(a..b, rep);
        let spec = TextInput { by_paragraph: true, dir: TextDir::Plaintext(Some(Flow::Ltr)), ..TextInput::plain(&d, &[], style) };
        let out = run_splice_edit(base_rc, &ascii, &spec, mw, olen, (a, b + 1, a + rep.len() + 1), cap);
        let c = out.borrow();
        assert_eq!(c.row_count(), count, "non-ascii: keeps alignment placeholder slot");
        assert!(c.lookup_hit(&c.stamp, a, rep.len(), mw).is_none(), "non-ascii: must miss");
        assert!(!c.row_has_groups_at(30), "non-ascii: must clear stale break groups");
        assert_eq!(c.gauge_bytes(), c.heap_bytes(), "non-ascii: gauge");
    }
    let long_row = "a".repeat(FIXED_WRAP_ROW_MAX_BYTES + 1);
    let cases: [(&str, &str, TextDir); 6] = [
        ("no-letter", "12345 67890 !@#", TextDir::Plaintext(Some(Flow::Ltr))),
        ("newline-insert", "alpha\nbeta", TextDir::Plaintext(Some(Flow::Ltr))),
        ("bare-cr", "alpha\rbeta", TextDir::Plaintext(Some(Flow::Ltr))),
        ("empty-row", "", TextDir::Plaintext(Some(Flow::Ltr))),
        ("rtl-forced", "alpha beta gamma", TextDir::Fixed(Flow::Rtl)),
        ("over-max-bytes", &long_row, TextDir::Plaintext(Some(Flow::Ltr))),
    ];
    for (label, replacement, dir) in cases {
        let (mut d, r, _, base_rc) = make_uniform_cache(&ascii, style, mw, count, line, "\n", true, cap, false);
        let (a, b) = r[30];
        let olen = d.len();
        d.replace_range(a..b, replacement);
        let spec = TextInput { by_paragraph: true, dir, ..TextInput::plain(&d, &[], style) };
        let out = run_splice_edit(base_rc, &ascii, &spec, mw, olen, (a, b + 1, a + replacement.len() + 1), cap);
        let c = out.borrow();
        assert_eq!(c.row_count(), count - 1, "{label}: must fall back to removal");
        assert_eq!(c.gauge_bytes(), c.heap_bytes(), "{label}: gauge");
    }

    // Row join across two cached rows (`r_hi - r_lo == 2`).
    let (mut dj, rj, _, rcj) = make_uniform_cache(&ascii, style, mw, count, line, "\n", true, cap, false);
    let (ja, jb) = (rj[30].0, rj[31].1 + 1);
    let olen_j = dj.len();
    dj.remove(rj[30].1);
    let out_j = run_splice_edit(rcj, &ascii, &editor_input(&dj, style), mw, olen_j, (ja, jb, jb - 1), cap);
    assert_eq!(out_j.borrow().row_count(), count - 2, "join must remove both rows");

    // Straddling edit bounds (extending past an uncached neighbor row so span doesn't match).
    let (mut ds, rs, _, rcs) = make_uniform_cache(&ascii, style, mw, count, line, "\n", true, cap, false);
    let olen_s = ds.len();
    let (a29, b29) = rs[29];
    ds.replace_range(a29..b29, "123"); // make row 29 drop via fallback first
    let rcs = run_splice_edit(rcs, &ascii, &editor_input(&ds, style), mw, olen_s, (a29, b29 + 1, a29 + 4), cap);
    assert_eq!(rcs.borrow().row_count(), count - 1);
    let delta_s = 3isize - (b29 - a29) as isize;
    let b30_end = ((rs[30].1 + 1) as isize + delta_s) as usize;
    let olen_s2 = ds.len();
    ds.replace_range(a29..b30_end - 1, "joined line");
    let out_s = run_splice_edit(rcs, &ascii, &editor_input(&ds, style), mw, olen_s2, (a29, b30_end, a29 + "joined line".len() + 1), cap);
    assert_eq!(out_s.borrow().row_count(), count - 2, "straddling prefix must fall back");

    // EOF gaining `\n`, EOF ending in bare `\r`, and trailing-`\n` row losing `\n`.
    let (mut de1, re1, _, rce1) = make_uniform_cache(&ascii, style, mw, count, line, "\n", false, cap, false);
    let (ea1, eb1) = re1[count - 1];
    let oe1 = de1.len();
    de1.push('\n');
    let oe_out1 = run_splice_edit(rce1, &ascii, &editor_input(&de1, style), mw, oe1, (ea1, eb1, eb1 + 1), cap);
    assert_eq!(oe_out1.borrow().row_count(), count - 1, "EOF gaining LF must fall back");

    let (mut de2, re2, _, rce2) = make_uniform_cache(&ascii, style, mw, count, line, "\n", false, cap, false);
    let (ea2, eb2) = re2[count - 1];
    let oe2 = de2.len();
    de2.push('\r');
    let oe_out2 = run_splice_edit(rce2, &ascii, &editor_input(&de2, style), mw, oe2, (ea2, eb2, eb2 + 1), cap);
    assert_eq!(oe_out2.borrow().row_count(), count - 1, "EOF bare CR must fall back");

    let (mut de3, re3, _, rce3) = make_uniform_cache(&ascii, style, mw, count, line, "\n", true, cap, false);
    let (ea3, eb3) = re3[count - 1];
    let oe3 = de3.len();
    de3.pop();
    let oe_out3 = run_splice_edit(rce3, &ascii, &editor_input(&de3, style), mw, oe3, (ea3, eb3 + 1, eb3), cap);
    assert_eq!(oe_out3.borrow().row_count(), count - 1, "trailing-LF row losing LF must fall back");
}

#[test]
fn chunked_shared_refresh_under_tight_cap_preserves_existing_rows() {
    let cap = 8 * 1024 * 1024usize;
    if FIXED_WRAP_CACHE_MAX_BYTES < cap {
        return;
    }
    let mut ts = local_text_system();
    let style = prop_style();
    let scale = 1.25_f32;
    let ascii = ts.ascii_line_with(style, scale, false, &[]).expect("inter ascii");
    let line = format!("{}abc", "words here. ".repeat(5));
    let tab = std::num::NonZeroU8::new(4).unwrap();
    let fw_wide = FixedWrapCfg::from_ascii(&ascii, style.family, scale, Some(850.0), tab, false).expect("wide fw");
    let fw_narrow = FixedWrapCfg::from_ascii(&ascii, style.family, scale, Some(422.5), tab, false).expect("narrow fw");
    let m_wide = fw_wide.measure_line(&ascii, &line, false).expect("wide m");
    let m_narrow = fw_narrow.measure_line(&ascii, &line, false).expect("narrow m");
    assert_eq!((m_wide.lines, m_narrow.lines), (1, 2));

    let plan = BreakGroupPlan::from_ascii_cfg(&ascii, fw_wide).expect("group plan");
    let mut gbuf = Vec::new();
    assert!(encode_break_groups(plan, fw_wide, &ascii, line.as_bytes(), Flow::Ltr, false, false, None, &mut gbuf));

    let count = 131_067usize;
    let stamp = WrapCacheStamp::from_ascii_cfg(count * 64, STYLE_KEY, 1, 0, &ascii, fw_wide);
    assert_eq!(stamp, WrapCacheStamp::from_ascii_cfg(count * 64, STYLE_KEY, 1, 0, &ascii, fw_narrow));

    let mut s1 = WrapStage::with_max_bytes(cap);
    for i in 0..count {
        s1.push_row_with_groups(i * 64, line.len(), m_wide, true, false, &gbuf);
    }
    let rc1 = finish_layout_wrap_cache(None, Some((stamp, stamp)), None, s1).expect("base cache");
    assert_eq!(rc1.borrow().row_count(), count);
    let base_groups = rc1.borrow().group_block_count();
    assert!(base_groups > 0);
    let existing_live = rc1.borrow().heap_bytes();
    let snap_mid = rc1.borrow().lookup_hit(&stamp, 40 * 64, line.len(), 850.0);
    let snap_last = rc1.borrow().lookup_hit(&stamp, (count - 1) * 64, line.len(), 850.0);
    assert!(snap_mid.is_some() && snap_last.is_some());

    let held = Rc::clone(&rc1);
    let mut s2 = WrapStage::with_existing_bytes(cap, existing_live);
    for i in 40..count {
        s2.push_row_keep_groups(i * 64, line.len(), m_narrow, true, false);
    }
    assert!(s2.row_len() > count / 8, "refresh must bypass in-place len/8 path, got {}", s2.row_len());

    let _ = take_wrap_cache_merge_peak_bytes();
    let rc2 = finish_layout_wrap_cache(Some(rc1), Some((stamp, stamp)), None, s2).expect("refreshed cache");
    let peak = take_wrap_cache_merge_peak_bytes();
    assert!(peak <= cap, "merge peak {peak} exceeded cap {cap}");
    {
        let c = rc2.borrow();
        assert_eq!(c.row_count(), count, "truncated merge must not discard existing cached rows");
        assert_eq!(c.group_block_count(), base_groups, "break groups must remain intact");
        assert!(c.lookup_hit(&stamp, 0, line.len(), 850.0).is_some());
        assert_eq!(c.lookup_hit(&stamp, (count - 1) * 64, line.len(), 850.0), snap_last);
        assert!(c.heap_bytes() <= cap && c.gauge_bytes() == c.heap_bytes());
    }
    assert!(!Rc::ptr_eq(&held, &rc2));
    assert_eq!(held.borrow().row_count(), count);
    assert_eq!(held.borrow().lookup_hit(&stamp, 40 * 64, line.len(), 850.0), snap_mid);
    assert_eq!(held.borrow().lookup_hit(&stamp, (count - 1) * 64, line.len(), 850.0), snap_last);
}

#[test]
fn merge_sorted_guards_budget_truncation_while_keeping_growth_and_collapse() {
    let mut ts = local_text_system();
    let style = prop_style();
    let ascii = ts.ascii_line_with(style, 1.0, false, &[]).expect("inter ascii");
    let tab = std::num::NonZeroU8::new(4).unwrap();
    let fw = FixedWrapCfg::from_ascii(&ascii, style.family, 1.0, Some(850.0), tab, false).expect("fw");
    let m_wide = FixedWrapMetrics { height: 20.0, widths: [200.0, 200.0], lines: 1, has_tab: false, w_lo: 200.0, w_hi: f32::INFINITY };
    let m_narrow = FixedWrapMetrics { height: 40.0, widths: [120.0, 120.0], lines: 2, has_tab: false, w_lo: 120.0, w_hi: 200.0 };

    // 1. Flat pre-loop guard: `avail_rows < full_target && avail_rows < self.len()` preserves `self`.
    {
        let cap = 4_096usize;
        let stamp = WrapCacheStamp::from_ascii_cfg(100 * 64, STYLE_KEY, 1, 0, &ascii, fw);
        let mut s1 = WrapStage::with_max_bytes(cap);
        for i in 0..100usize { s1.push_row(i * 64, 60, m_wide, true, false); }
        let rc1 = finish_layout_wrap_cache(None, Some((stamp, stamp)), None, s1).expect("flat base");
        assert!(!rc1.borrow().is_chunked() && rc1.borrow().row_count() == 100);
        let mut s2 = WrapStage::with_existing_bytes(cap, rc1.borrow().heap_bytes());
        for i in 20..40usize { s2.push_row(i * 64, 60, m_narrow, true, false); }
        assert_eq!(s2.row_len(), 20);
        let _ = take_wrap_cache_merge_peak_bytes();
        let out = finish_layout_wrap_cache(Some(rc1), Some((stamp, stamp)), None, s2).expect("flat out");
        assert!(take_wrap_cache_merge_peak_bytes() <= cap);
        let c = out.borrow();
        assert_eq!(c.row_count(), 100, "flat pre-loop must not truncate 100 rows to avail_rows");
        assert!(c.lookup_hit(&stamp, 0, 60, 850.0).is_some() && c.lookup_hit(&stamp, 99 * 64, 60, 850.0).is_some());
        assert!(c.heap_bytes() <= cap && c.gauge_bytes() == c.heap_bytes());
    }

    // 2. Chunked pre-loop `max_ptr_chunks` guard: tiny headroom preserves all 2,800 rows.
    {
        let base_n = 2_800usize;
        let stamp = WrapCacheStamp::from_ascii_cfg((base_n + 64) * 64, STYLE_KEY, 1, 0, &ascii, fw);
        let mut s1 = WrapStage::with_max_bytes(256 * 1024);
        for i in 0..base_n { s1.push_row(i * 64, 60, m_wide, true, false); }
        let rc1 = finish_layout_wrap_cache(None, Some((stamp, stamp)), None, s1).expect("chunked base");
        let existing_live = rc1.borrow().heap_bytes();
        assert!(rc1.borrow().is_chunked() && rc1.borrow().row_count() == base_n && existing_live >= CHUNK_MIN_BUDGET);
        let tight_cap = existing_live + 1_200;
        let held = Rc::clone(&rc1);
        let mut s2 = WrapStage::with_existing_bytes(tight_cap, existing_live);
        for i in 0..64usize { s2.push_row((base_n + i) * 64, 60, m_wide, true, false); }
        assert!(s2.row_len() > 0);
        let _ = take_wrap_cache_merge_peak_bytes();
        let out = finish_layout_wrap_cache(Some(rc1), Some((stamp, stamp)), None, s2).expect("chunked out");
        assert!(take_wrap_cache_merge_peak_bytes() <= tight_cap);
        assert_eq!(out.borrow().row_count(), base_n, "chunked pre-loop must not truncate to max_ptr_chunks");
        assert_eq!(held.borrow().row_count(), base_n);
        assert!(out.borrow().heap_bytes() <= tight_cap && out.borrow().gauge_bytes() == out.borrow().heap_bytes());
    }

    // 3. Merge that strictly grows coverage (`res.len() >= self.len()`) still installs.
    {
        let cap = CHUNK_MIN_BUDGET;
        let stamp = WrapCacheStamp::from_ascii_cfg(800 * 64, STYLE_KEY, 1, 0, &ascii, fw);
        let mut s1 = WrapStage::with_max_bytes(cap);
        for i in 0..600usize { s1.push_row(i * 64, 60, m_wide, true, false); }
        let rc1 = finish_layout_wrap_cache(None, Some((stamp, stamp)), None, s1).expect("grow base");
        let mut s2 = WrapStage::with_existing_bytes(cap, rc1.borrow().heap_bytes());
        for i in 600..800usize { s2.push_row(i * 64, 60, m_wide, true, false); }
        assert_eq!(s2.row_len(), 200);
        let out = finish_layout_wrap_cache(Some(rc1), Some((stamp, stamp)), None, s2).expect("grow out");
        assert_eq!(out.borrow().row_count(), 800, "growing merge must install");
        assert!(out.borrow().heap_bytes() <= cap && out.borrow().gauge_bytes() == out.borrow().heap_bytes());
    }

    // 4. Genuine overlapping-row shrink staying chunked (`res.len() == target < self.len()`) still installs.
    {
        let cap = 256 * 1024usize;
        let stamp = WrapCacheStamp::from_ascii_cfg(1_000 * 4, STYLE_KEY, 1, 0, &ascii, fw);
        let mut s1 = WrapStage::with_max_bytes(cap);
        for i in 0..1_000usize { s1.push_row(i * 4, 2, m_wide, true, false); }
        let rc1 = finish_layout_wrap_cache(None, Some((stamp, stamp)), None, s1).expect("collapse base");
        assert!(rc1.borrow().is_chunked() && rc1.borrow().row_count() == 1_000);
        let mut s2 = WrapStage::with_max_bytes(cap);
        s2.push_row(0, 400 * 4, m_wide, true, false);
        let out = finish_layout_wrap_cache(Some(rc1), Some((stamp, stamp)), None, s2).expect("collapse out");
        assert!(out.borrow().is_chunked() && out.borrow().row_count() == 601);
        assert_eq!(out.borrow().gauge_bytes(), out.borrow().heap_bytes());
    }
}

#[test]
fn post_edit_invalidation_persists_when_tight_cap_declines_merge() {
    let mut ts = local_text_system();
    let style = prop_style();
    let ascii = ts.ascii_line_with(style, 1.0, false, &[]).expect("inter ascii");
    let tab = std::num::NonZeroU8::new(4).unwrap();
    let fw = FixedWrapCfg::from_ascii(&ascii, style.family, 1.0, Some(850.0), tab, false).expect("fw");
    let m_wide = FixedWrapMetrics { height: 20.0, widths: [200.0, 200.0], lines: 1, has_tab: false, w_lo: 200.0, w_hi: f32::INFINITY };
    let m_narrow = FixedWrapMetrics { height: 40.0, widths: [120.0, 120.0], lines: 2, has_tab: false, w_lo: 120.0, w_hi: 200.0 };

    let cap = 4_096usize;
    let stamp = WrapCacheStamp::from_ascii_cfg(100 * 64, STYLE_KEY, 1, 0, &ascii, fw);
    let mut s1 = WrapStage::with_max_bytes(cap);
    for i in 0..100usize { s1.push_row(i * 64, 60, m_wide, true, false); }
    let rc1 = finish_layout_wrap_cache(None, Some((stamp, stamp)), None, s1).expect("base");
    let held = Rc::clone(&rc1);

    // Stage 20 refresh rows outside the edited row 5 so `update_cache_in_place` runs
    // `apply_edit_and_insert` first and then `merge_staged_with_cap` (which declines truncation).
    let mut s2 = WrapStage::with_existing_bytes(cap, rc1.borrow().heap_bytes());
    for i in 20..40usize { s2.push_row(i * 64, 60, m_narrow, true, false); }
    assert_eq!(s2.row_len(), 20);

    let out = finish_layout_wrap_cache(
        Some(rc1),
        Some((stamp, stamp)),
        Some((5 * 64, 5 * 64 + 60, 5 * 64 + 60)),
        s2,
    )
    .expect("post-edit cache");
    let c = out.borrow();
    assert!(c.lookup_hit(&stamp, 5 * 64, 60, 850.0).is_none(), "edited row must remain invalidated");
    assert_eq!(c.row_count(), 99, "untouched 99 rows must survive declined follow-up merge");
    assert!(c.lookup_hit(&stamp, 0, 60, 850.0).is_some() && c.lookup_hit(&stamp, 99 * 64, 60, 850.0).is_some());
    assert!(c.heap_bytes() <= cap && c.gauge_bytes() == c.heap_bytes());
    assert_eq!(held.borrow().row_count(), 100);
    assert!(held.borrow().lookup_hit(&stamp, 5 * 64, 60, 850.0).is_some());
}
#[test]
fn accented_and_cjk_edits_preserve_chunk_alignment_and_invalidate_row() {
    let mut ts = local_text_system();
    let style = prop_style();
    let ascii = ts.ascii_line_with(style, 1.0, false, &[]).expect("ascii");
    let cap = FIXED_WRAP_CACHE_MAX_BYTES;
    let width = 320.0;
    let line = "alpha beta gamma delta epsilon zeta eta theta iota kappa";

    // 1. Editing one ASCII byte to `é` at 1024, 2048, and 3072 of a 4,096-row grouped cache
    //    must not repack the suffix (0 chunk allocs when unique), must discard the edited row's
    //    break groups, and must miss every direct/cursor/rebreak lookup while preserving neighbors.
    for idx in [1024usize, 2048, 3072] {
        let (mut doc, ranges, fw, cache) =
            make_uniform_cache(&ascii, style, width, 4096, line, "\n", true, cap, true);
        let (a, b) = ranges[idx];
        let old_len = doc.len();
        doc.replace_range(a + 2..a + 3, "\u{00e9}");
        let new_byte_len = b - a + 1;
        let _ = take_row_chunk_allocs();
        let next = run_splice_edit(
            cache,
            &ascii,
            &editor_input(&doc, style),
            width,
            old_len,
            (a, b + 1, b + 2),
            cap,
        );
        assert_eq!(take_row_chunk_allocs(), 0, "idx={idx}: untouched suffix must not repack");
        let c = next.borrow();
        assert_eq!(c.row_count(), 4096);
        assert!(c.lookup_hit(&c.stamp, a, new_byte_len, width).is_none());
        assert!(c.lookup_hit(&c.stamp, a, new_byte_len, 0.0).is_none());
        assert!(c.lookup_hit(&c.stamp, a, new_byte_len, f32::INFINITY).is_none());
        assert!(!c.row_has_groups_at(idx), "idx={idx}: stale break groups must be dropped");
        assert!(c.row_has_groups_at(idx + 1), "idx={idx}: neighbor break groups must stay");

        let (next_a, next_b) = (ranges[idx + 1].0 + 1, ranges[idx + 1].1 + 1);
        assert!(c.lookup_hit(&c.stamp, next_a, next_b - next_a, width).is_some());
        let mut cursor = WrapCacheCursor::default();
        cursor.seek_row(&c, a);
        assert!(cursor.current_row(&c).is_none(), "idx={idx}: cursor must miss invalid slot");
        let mut mono = MonoCellSums::default();
        let plan = BreakGroupPlan::from_ascii_cfg(&ascii, fw);
        let mut lookup = WrapCacheLookup::new(&c, &mut cursor, 0, 0);
        assert!(lookup.lookup_row(a, new_byte_len, width, ascii.height, plan, &mut mono, None).is_none());
        assert!(lookup.lookup_row(next_a, next_b - next_a, width, ascii.height, plan, &mut mono, None).is_some());

        let mut collected = Vec::new();
        assert!(!c.collect_run_rows(a, next_b, width, plan, &mut collected));
        let mut stage = WrapStage::with_max_bytes(cap);
        let mut found = Vec::new();
        let mut rb_cursor = WrapCacheCursor::default();
        assert!(!try_rebreak_fixed_wrap_run(
            &c,
            &c.stamp,
            &mut rb_cursor,
            &ascii,
            fw,
            &doc,
            a,
            next_b,
            0,
            2,
            0,
            Flow::Ltr,
            None,
            STYLE_KEY,
            None,
            &mut stage,
            &mut found,
        ));
        assert!(found.is_empty());
        assert_eq!(c.gauge_bytes(), c.heap_bytes());
    }

    // 2. Shared owner (CoW) allocates only 1 chunk and preserves the prior snapshot's valid row.
    let (mut doc_s, ranges_s, _, rc_s) =
        make_uniform_cache(&ascii, style, width, 1024, line, "\n", true, cap, true);
    let held = Rc::clone(&rc_s);
    let (sa, sb) = ranges_s[256];
    let olen_s = doc_s.len();
    doc_s.replace_range(sa + 2..sa + 3, "\u{00e9}");
    let _ = take_row_chunk_allocs();
    let rc_s2 = run_splice_edit(rc_s, &ascii, &editor_input(&doc_s, style), width, olen_s, (sa, sb + 1, sb + 2), cap);
    assert_eq!(take_row_chunk_allocs(), 1, "shared CoW accented edit must allocate only 1 chunk");
    assert!(rc_s2.borrow().lookup_hit(&rc_s2.borrow().stamp, sa, sb - sa + 1, width).is_none());
    assert!(!rc_s2.borrow().row_has_groups_at(256));
    assert!(held.borrow().lookup_hit(&held.borrow().stamp, sa, sb - sa, width).is_some());
    assert!(held.borrow().row_has_groups_at(256));
    assert_eq!(rc_s2.borrow().gauge_bytes(), rc_s2.borrow().heap_bytes());
    drop(held);

    // 3. Repeated non-ASCII -> CJK -> return-to-ASCII edits and CRLF preserve alignment and 0 allocs.
    let (mut doc_r, ranges_r, _, mut rc_r) =
        make_uniform_cache(&ascii, style, width, 1024, line, "\r\n", true, cap, true);
    let (ra, mut rb) = ranges_r[300];
    for rep in ["alph\u{00e9} beta", "\u{65e5}\u{672c}\u{8a9e}", line] {
        let olen = doc_r.len();
        doc_r.replace_range(ra..rb, rep);
        let new_rb = ra + rep.len();
        let _ = take_row_chunk_allocs();
        rc_r = run_splice_edit(rc_r, &ascii, &editor_input(&doc_r, style), width, olen, (ra, rb + 2, new_rb + 2), cap);
        assert_eq!(take_row_chunk_allocs(), 0, "rep={rep:?}: unique edit must allocate 0 chunks");
        let c = rc_r.borrow();
        assert_eq!(c.row_count(), 1024);
        assert!(c.rows.get(300).expect("row 300").crlf());
        let hit = c.lookup_hit(&c.stamp, ra, rep.len(), width);
        assert_eq!(hit.is_some(), rep.is_ascii(), "rep={rep:?}: hit parity");
        assert_eq!(c.gauge_bytes(), c.heap_bytes());
        rb = new_rb;
    }

    // 4. End-to-end accented edit + reflow + return to ASCII matches cold layout bit-for-bit.
    let (mut e2e_doc, _) = build_doc(EAGER_START + 600 + EAGER_END, "\n", true, |i| format!("row {i:04} {line}"));
    let mut pl = unwrap_pl(ts.layout_text_owned(&editor_input(&e2e_doc, style), true, 1.0, Some(width), Alignment::Start, None));
    let y = pl.height * 0.25;
    assert!(ts.fill_paragraphs_in_place(&mut pl, Duration::MAX, (y, y + 20.0), 0.0).is_some());
    ts.last_paragraphs = None;
    ts.paragraphs.clear();
    let snap = wc_of(&pl).borrow().row_snapshot();
    let at = pl
        .resolved_paragraphs()
        .find_map(|p| {
            let s = p.start as usize;
            (p.is_shaped() && snap.binary_search_by_key(&s, |r| r.0).is_ok()).then_some(s)
        })
        .expect("shaped cached row");
    let orig_byte = e2e_doc.as_bytes()[at + 10] as char;
    e2e_doc.replace_range(at + 10..at + 11, "\u{00e9}");
    let _ = take_row_chunk_allocs();
    pl = unwrap_pl(ts.layout_text_owned(&editor_input(&e2e_doc, style), true, 1.0, Some(width), Alignment::Start, Some(TextLayout::Paragraphs(pl))));
    assert_eq!(take_row_chunk_allocs(), 0, "e2e accented edit must allocate 0 chunks");
    let mut cold_ts = local_text_system();
    let cold_acc = unwrap_pl(cold_ts.layout_text(&editor_input(&e2e_doc, style), true, 1.0, Some(width), Alignment::Start, None));
    assert_layout_bits_eq(&drain_clone(&pl), &drain_clone(&cold_acc), "accent-e2e");

    ts.last_paragraphs = None;
    ts.paragraphs.clear();
    pl = unwrap_pl(ts.layout_text_owned(&editor_input(&e2e_doc, style), true, 1.0, Some(220.0), Alignment::Start, Some(TextLayout::Paragraphs(pl))));
    let cold_nar = unwrap_pl(cold_ts.layout_text(&editor_input(&e2e_doc, style), true, 1.0, Some(220.0), Alignment::Start, None));
    assert_layout_bits_eq(&drain_clone(&pl), &drain_clone(&cold_nar), "accent-narrow-e2e");

    ts.last_paragraphs = None;
    ts.paragraphs.clear();
    e2e_doc.replace_range(at + 10..at + 10 + "\u{00e9}".len(), &orig_byte.to_string());
    pl = unwrap_pl(ts.layout_text_owned(&editor_input(&e2e_doc, style), true, 1.0, Some(220.0), Alignment::Start, Some(TextLayout::Paragraphs(pl))));
    let cold_back = unwrap_pl(cold_ts.layout_text(&editor_input(&e2e_doc, style), true, 1.0, Some(220.0), Alignment::Start, None));
    assert_layout_bits_eq(&drain_clone(&pl), &drain_clone(&cold_back), "accent-return-ascii-e2e");
}

#[test]
fn intermediate_accented_first_edit_keeps_probe_when_second_edit_changes_length() {
    let mut ts = local_text_system();
    let style = prop_style();
    let ascii = ts.ascii_line_with(style, 1.0, false, &[]).expect("ascii");
    let cap = FIXED_WRAP_CACHE_MAX_BYTES;
    let width = 320.0;
    let line = "alpha beta gamma delta epsilon zeta eta theta iota kappa";

    for (tag, grow) in [("grow-second", true), ("shrink-second", false)] {
        let (mut doc, ranges, _, cache) =
            make_uniform_cache(&ascii, style, width, 4096, line, "\n", true, cap, true);
        let (a1, b1) = ranges[1024];
        let old_len = doc.len();
        doc.replace_range(a1 + 2..a1 + 3, "\u{00e9}");
        let new_len1 = (b1 - a1) + 1;
        let mid_len = old_len + 1;
        let edit1 = (a1, b1 + 1, b1 + 2);

        let (a2, b2) = (ranges[3072].0 + 1, ranges[3072].1 + 1);
        let (edit2, delta2): ((usize, usize, usize), isize) = if grow {
            let ins = " extra padded words here";
            doc.insert_str(a2 + 5, ins);
            ((a2, b2 + 1, b2 + 1 + ins.len()), ins.len() as isize)
        } else {
            let rep = "short";
            doc.replace_range(a2..b2, rep);
            ((a2, b2 + 1, a2 + rep.len() + 1), rep.len() as isize - (b2 - a2) as isize)
        };
        let final_len = doc.len();
        assert_ne!(mid_len, final_len, "{tag}: second edit must change document length");

        let spec = editor_input(&doc, style);
        let _ = take_row_chunk_allocs();
        let staged1 = WrapStage::with_existing_bytes(cap, cache.borrow().heap_bytes());
        let mid = finish_spliced_wrap_cache_with_len(
            Some(cache),
            &ascii,
            &spec,
            1.0,
            Some(width),
            STYLE_KEY,
            true,
            old_len,
            mid_len,
            edit1,
            1,
            1,
            0,
            staged1,
        )
        .expect("intermediate step must keep wrap cache");
        assert_eq!(take_row_chunk_allocs(), 0, "{tag}: step 1 must preserve chunk alignment");
        {
            let mc = mid.borrow();
            assert_eq!(mc.row_count(), 4096, "{tag}: step 1 keeps invalid placeholder slot");
            assert!(mc.lookup_hit(&mc.stamp, a1, new_len1, width).is_none(), "{tag}: step 1 accented row must miss");
            assert!(!mc.row_has_groups_at(1024), "{tag}: step 1 clears stale break groups");
        }

        let staged2 = WrapStage::with_existing_bytes(cap, mid.borrow().heap_bytes());
        let out = finish_spliced_wrap_cache_with_len(
            Some(mid),
            &ascii,
            &spec,
            1.0,
            Some(width),
            STYLE_KEY,
            true,
            mid_len,
            final_len,
            edit2,
            1,
            1,
            0,
            staged2,
        )
        .expect("second step must keep wrap cache");
        assert_eq!(take_row_chunk_allocs(), 0, "{tag}: step 2 must preserve chunk alignment");
        let c = out.borrow();
        assert_eq!(c.row_count(), 4096, "{tag}: final row count preserved");
        assert!(c.lookup_hit(&c.stamp, a1, new_len1, width).is_none(), "{tag}: accented row remains invalid");
        assert!(!c.row_has_groups_at(1024), "{tag}: accented row keeps no break groups");
        assert!(c.lookup_hit(&c.stamp, ranges[1023].0, ranges[1023].1 - ranges[1023].0, width).is_some());
        assert!(c.lookup_hit(&c.stamp, ranges[1025].0 + 1, ranges[1025].1 - ranges[1025].0, width).is_some());
        let r3073 = ranges[3073].0.checked_add_signed(1 + delta2).unwrap();
        assert!(c.lookup_hit(&c.stamp, r3073, ranges[3073].1 - ranges[3073].0, width).is_some());
        assert_eq!(c.gauge_bytes(), c.heap_bytes(), "{tag}: gauge matches heap");
    }
}