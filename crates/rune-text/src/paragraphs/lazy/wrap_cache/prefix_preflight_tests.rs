//! Regression tests for preflighting misaligned disjoint prefix insertions in
//! `FixedWrapCache::merge_staged_with_cap` before materializing pending byte shifts (`#9177`).

#![forbid(unsafe_code)]

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use super::super::super::*;
use super::super::{AsciiLine, FixedWrapCfg};
use super::rows::{CHUNK_MIN_BUDGET, CHUNK_ROWS, row_chunk_box_bytes, take_row_chunk_allocs};
use super::{
    BreakGroupPlan, FIXED_WRAP_CACHE_MAX_BYTES, FixedWrapCache, WrapCacheStamp, WrapStage,
    encode_break_groups, finish_layout_wrap_cache, finish_spliced_wrap_cache,
    take_wrap_cache_merge_peak_bytes,
};

const INTER: &[u8] = include_bytes!("../../../../../rune/assets/Inter-Regular.ttf");
const PLEX: &[u8] = include_bytes!("../../../../../rune/assets/IBMPlexMono-Regular.ttf");
const STYLE_KEY: u64 = 0x9177_beef;
const SAMPLE_LINE: &str =
    "AV To alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu nu xi omicron";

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
    Rc::clone(
        pl.lazy
            .as_deref()
            .and_then(|l| l.wrap_cache.as_ref())
            .expect("wrap_cache"),
    )
}

fn drain_clone(pl: &Rc<ParagraphLayout>) -> Rc<ParagraphLayout> {
    let mut ts = local_text_system();
    let mut out = Rc::clone(pl);
    if out.waiting() {
        assert!(
            ts.fill_paragraphs_in_place(
                &mut out,
                Duration::MAX,
                (0.0, f32::INFINITY),
                f32::INFINITY
            )
            .is_some()
        );
        assert!(!out.waiting(), "drain must settle every waiting paragraph");
    }
    out
}

fn assert_layout_bits_eq(got: &ParagraphLayout, want: &ParagraphLayout, label: &str) {
    assert_eq!(
        got.height.to_bits(),
        want.height.to_bits(),
        "{label}: height"
    );
    assert_eq!(got.width.to_bits(), want.width.to_bits(), "{label}: width");
    assert_eq!(
        got.full_width.to_bits(),
        want.full_width.to_bits(),
        "{label}: full_width"
    );
    assert_eq!(
        got.total_visual_lines(),
        want.total_visual_lines(),
        "{label}: visual lines"
    );
    assert_eq!(
        got.paragraphs.len(),
        want.paragraphs.len(),
        "{label}: paragraph count"
    );
    for (idx, (g, w)) in got
        .resolved_paragraphs()
        .zip(want.resolved_paragraphs())
        .enumerate()
    {
        assert_eq!(
            (
                g.start,
                g.end,
                g.lines,
                g.key,
                g.flow(),
                g.is_shaped(),
                g.is_run(),
                g.is_fixed_wrap(),
                g.height.to_bits(),
                g.widths[0].to_bits(),
                g.widths[1].to_bits(),
            ),
            (
                w.start,
                w.end,
                w.lines,
                w.key,
                w.flow(),
                w.is_shaped(),
                w.is_run(),
                w.is_fixed_wrap(),
                w.height.to_bits(),
                w.widths[0].to_bits(),
                w.widths[1].to_bits(),
            ),
            "{label}: paragraph {idx} mismatch",
        );
    }
}

fn build_shifted_suffix_cache(
    ascii: &AsciiLine,
    style: TextStyle,
    mw: f32,
    prefix_lines: usize,
    cached_lines: usize,
) -> (
    String,
    Vec<(usize, usize)>,
    FixedWrapCfg,
    Rc<RefCell<FixedWrapCache>>,
    Rc<RefCell<FixedWrapCache>>,
) {
    let base_spec = editor_input("", style);
    let fw = FixedWrapCfg::from_ascii(
        ascii,
        style.family,
        1.0,
        Some(mw),
        base_spec.mono_tab_columns,
        base_spec.wrap_anywhere,
    )
    .expect("fixed wrap cfg");
    let metrics = fw.measure_line(ascii, SAMPLE_LINE, false).expect("measure");
    let plan = BreakGroupPlan::from_ascii_cfg(ascii, fw).expect("group plan");
    let mut gbuf = Vec::new();
    assert!(encode_break_groups(
        plan,
        fw,
        ascii,
        SAMPLE_LINE.as_bytes(),
        Flow::Ltr,
        false,
        false,
        None,
        &mut gbuf,
    ));

    let total = prefix_lines + cached_lines;
    let mut doc = String::new();
    let mut ranges = Vec::with_capacity(total);
    for i in 0..total {
        if i > 0 {
            doc.push('\n');
        }
        let s = doc.len();
        doc.push_str(SAMPLE_LINE);
        ranges.push((s, doc.len()));
    }

    let mut stage = WrapStage::with_max_bytes(FIXED_WRAP_CACHE_MAX_BYTES);
    for &(s, e) in &ranges[prefix_lines..] {
        stage.push_row_with_groups(s, e - s, metrics, true, false, &gbuf);
    }
    let stamp = WrapCacheStamp::from_ascii_cfg(doc.len(), STYLE_KEY, 1, 0, ascii, fw);
    let initial =
        finish_layout_wrap_cache(None, Some((stamp, stamp)), None, stage).expect("initial cache");
    assert!(initial.borrow().is_chunked());
    assert_eq!(initial.borrow().row_count(), cached_lines);

    // Insert 7 bytes inside line 0 while holding `initial` so every chunk stays shared and a lazy
    // byte shift span records the +7 shift across all cached suffix rows. Use a trailing space
    // (not `"prefix-"`) so proportional `Inter` does not decline `"-A"` in `AsciiShapeTable::can_shape`.
    let old_len = doc.len();
    doc.insert_str(0, "prefix ");
    let shifted_ranges: Vec<(usize, usize)> = ranges
        .into_iter()
        .enumerate()
        .map(|(i, (s, e))| (if i == 0 { 0 } else { s + 7 }, e + 7))
        .collect();
    let spec = editor_input(&doc, style);
    let empty_stage =
        WrapStage::with_existing_bytes(FIXED_WRAP_CACHE_MAX_BYTES, initial.borrow().heap_bytes());
    let _ = take_row_chunk_allocs();
    let shifted = finish_spliced_wrap_cache(
        Some(Rc::clone(&initial)),
        ascii,
        &spec,
        1.0,
        Some(mw),
        STYLE_KEY,
        true,
        old_len,
        (0, 0, 7),
        1,
        1,
        0,
        empty_stage,
    )
    .expect("shifted cache");
    assert_eq!(take_row_chunk_allocs(), 0, "shift must remain lazy");
    assert_eq!(shifted.borrow().shift_count(), 1);
    (doc, shifted_ranges, fw, initial, shifted)
}

#[test]
fn misaligned_disjoint_prefix_preflight_skips_unfit_keeps_shifts_lazy_and_matches_boundaries() {
    let mut ts = local_text_system();
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let ascii = ts.ascii_line_with(style, 1.0, false, &[]).expect("ascii");
    let mw = 320.0;
    let prefix_lines = 32usize;
    let cached_lines = 4096usize;
    let chunk_box = row_chunk_box_bytes();
    let ptr_sz = size_of::<usize>();

    let (doc, ranges, fw, _snap, cache) =
        build_shifted_suffix_cache(&ascii, style, mw, prefix_lines, cached_lines);
    let m0 = fw
        .measure_line(&ascii, &doc[ranges[0].0..ranges[0].1], false)
        .expect("m0");
    let live = cache.borrow().heap_bytes();
    assert!(
        live > CHUNK_MIN_BUDGET,
        "cache must exceed CHUNK_MIN_BUDGET"
    );
    let before_snap = cache.borrow().full_row_snapshot();
    let before_groups = cache.borrow().group_block_count();

    // 1. Misaligned 1-row disjoint prefix whose rebuilt chunks cannot fit in scratch:
    // passes the pre-build no-trim check, skips insertion, leaves shifts lazy, allocates 0 chunks.
    let mut staged_one = WrapStage::with_max_bytes(FIXED_WRAP_CACHE_MAX_BYTES);
    staged_one.push_row(ranges[0].0, ranges[0].1 - ranges[0].0, m0, true, false);
    let est_req_one = (cached_lines + 1).div_ceil(CHUNK_ROWS) * ptr_sz + ptr_sz + chunk_box;
    let min_rep_one = (cached_lines + 1).div_ceil(CHUNK_ROWS) * ptr_sz
        + cached_lines.div_ceil(CHUNK_ROWS) * chunk_box;
    let tight_cap = live + staged_one.allocated_bytes() + est_req_one + 4 * chunk_box;
    assert!(
        tight_cap - live < min_rep_one,
        "test cap must leave less scratch than minimum misaligned replacement"
    );
    let _ = (take_row_chunk_allocs(), take_wrap_cache_merge_peak_bytes());
    cache
        .borrow_mut()
        .merge_staged_with_cap(staged_one, tight_cap);
    assert_eq!(
        take_row_chunk_allocs(),
        0,
        "must neither materialize shifts nor rebuild doomed chunks"
    );
    assert!(take_wrap_cache_merge_peak_bytes() <= tight_cap);
    {
        let c = cache.borrow();
        assert_eq!(c.shift_count(), 1, "pending shift must stay lazy");
        assert_eq!(c.row_count(), cached_lines);
        assert_eq!(c.group_block_count(), before_groups);
        assert_eq!(c.full_row_snapshot(), before_snap);
        assert_eq!(c.gauge_bytes(), c.heap_bytes());
        assert!(c.heap_bytes() <= tight_cap);
    }

    // 2. Aligned 16-row disjoint prefix under similar tight scratch is NOT skipped (0 old chunks
    // need rebuilding, so shift materialization + prefix insertion succeeds).
    let mut staged_16 = WrapStage::with_max_bytes(FIXED_WRAP_CACHE_MAX_BYTES);
    for &(s, e) in &ranges[..CHUNK_ROWS] {
        let m = fw.measure_line(&ascii, &doc[s..e], false).expect("m");
        staged_16.push_row(s, e - s, m, true, false);
    }
    let est_req_16 = (cached_lines + CHUNK_ROWS).div_ceil(CHUNK_ROWS) * ptr_sz + ptr_sz + chunk_box;
    let aligned_cap = live + staged_16.allocated_bytes() + est_req_16 + 4 * chunk_box;
    cache
        .borrow_mut()
        .merge_staged_with_cap(staged_16, aligned_cap);
    {
        let c = cache.borrow();
        assert_eq!(
            c.shift_count(),
            0,
            "aligned 16-row prefix must materialize and insert"
        );
        assert_eq!(c.row_count(), cached_lines + CHUNK_ROWS);
        assert!(
            c.lookup_hit(&c.stamp, ranges[0].0, ranges[0].1 - ranges[0].0, mw)
                .is_some()
        );
        assert_eq!(c.gauge_bytes(), c.heap_bytes());
        assert!(c.heap_bytes() <= aligned_cap);
    }

    // 3. When `old_live + staged + est_req > row_budget`, preflight excludes the case so
    // `merge_sorted`'s trim/strip branch still runs (stripping groups on a uniquely owned cache).
    let (doc2, ranges2, fw2, snap2, cache2) =
        build_shifted_suffix_cache(&ascii, style, mw, prefix_lines, cached_lines);
    drop(snap2);
    let m0_2 = fw2
        .measure_line(&ascii, &doc2[ranges2[0].0..ranges2[0].1], false)
        .expect("m0_2");
    let mut staged_trim = WrapStage::with_max_bytes(FIXED_WRAP_CACHE_MAX_BYTES);
    staged_trim.push_row(ranges2[0].0, ranges2[0].1 - ranges2[0].0, m0_2, true, false);
    let live2 = cache2.borrow().heap_bytes();
    let groups2_before = cache2.borrow().group_block_count();
    // Stay strictly below any recoverable staging pointer-vec shrink slack (e.g. 8 -> 1 slots)
    // so `strip_words_to_fit` alone cannot satisfy `row_budget` and `strip_groups_to_fit` runs.
    let trim_cap = live2 + est_req_one;
    cache2
        .borrow_mut()
        .merge_staged_with_cap(staged_trim, trim_cap);
    {
        let c = cache2.borrow();
        assert_eq!(
            c.shift_count(),
            0,
            "trim-eligible merge must not be skipped by preflight"
        );
        assert!(
            c.group_block_count() < groups2_before,
            "trim branch must still strip group blocks when old_live + staged + est_req > budget"
        );
        assert_eq!(c.gauge_bytes(), c.heap_bytes());
        assert!(c.heap_bytes() <= trim_cap);
    }

    // 4. With generous scratch, the misaligned 1-row prefix merges cleanly and hits on lookup.
    let (doc3, ranges3, fw3, _snap3, cache3) =
        build_shifted_suffix_cache(&ascii, style, mw, prefix_lines, cached_lines);
    let m0_3 = fw3
        .measure_line(&ascii, &doc3[ranges3[0].0..ranges3[0].1], false)
        .expect("m0_3");
    let mut staged_big = WrapStage::with_max_bytes(FIXED_WRAP_CACHE_MAX_BYTES);
    staged_big.push_row(ranges3[0].0, ranges3[0].1 - ranges3[0].0, m0_3, true, false);
    cache3
        .borrow_mut()
        .merge_staged_with_cap(staged_big, FIXED_WRAP_CACHE_MAX_BYTES);
    {
        let c = cache3.borrow();
        assert_eq!(c.shift_count(), 0);
        assert_eq!(c.row_count(), cached_lines + 1);
        assert!(
            c.lookup_hit(&c.stamp, ranges3[0].0, ranges3[0].1 - ranges3[0].0, mw)
                .is_some()
        );
        assert_eq!(c.gauge_bytes(), c.heap_bytes());
    }
}

#[test]
fn skipped_misaligned_prefix_stays_bit_exact_on_subsequent_resizes() {
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let deferred = 2048usize;
    let total = EAGER_START + deferred + EAGER_END;
    let mut doc = String::new();
    for i in 0..total {
        if i > 0 {
            doc.push('\n');
        }
        doc.push_str(&format!("row {i:04} {SAMPLE_LINE}"));
    }

    let mut ts = local_text_system();
    let pl0 = unwrap_pl(ts.layout_text_owned(
        &editor_input(&doc, style),
        true,
        1.0,
        Some(387.0),
        Alignment::Start,
        None,
    ));
    let _snap = Rc::clone(&pl0);

    // Edit line 0 (before the cached deferred suffix) so a lazy shift span stays active.
    doc.insert_str(0, "prefix-");
    let pl_ed = unwrap_pl(ts.layout_text_owned(
        &editor_input(&doc, style),
        true,
        1.0,
        Some(387.0),
        Alignment::Start,
        Some(TextLayout::Paragraphs(pl0)),
    ));
    let wc = wc_of(&pl_ed);
    let line0_end = doc.find('\n').expect("line 0 newline");
    let ascii = ts.ascii_line_with(style, 1.0, false, &[]).expect("ascii");
    let base_spec = editor_input("", style);
    let fw = FixedWrapCfg::from_ascii(
        &ascii,
        style.family,
        1.0,
        Some(387.0),
        base_spec.mono_tab_columns,
        base_spec.wrap_anywhere,
    )
    .expect("fw");
    let m0 = fw
        .measure_line(&ascii, &doc[..line0_end], false)
        .expect("m0");
    let mut staged = WrapStage::with_max_bytes(FIXED_WRAP_CACHE_MAX_BYTES);
    staged.push_row(0, line0_end, m0, true, false);
    let (live, rows_before, shifts_before) = {
        let c = wc.borrow();
        (c.heap_bytes(), c.row_count(), c.shift_count())
    };
    assert!(
        shifts_before > 0,
        "byte-0 edit with held snapshot must keep a lazy shift"
    );
    let chunk_box = row_chunk_box_bytes();
    let ptr_sz = size_of::<usize>();
    let est_req = (rows_before + 1).div_ceil(CHUNK_ROWS) * ptr_sz + ptr_sz + chunk_box;
    let tight_cap = live + staged.allocated_bytes() + est_req + 4 * chunk_box;
    let _ = take_row_chunk_allocs();
    wc.borrow_mut().merge_staged_with_cap(staged, tight_cap);
    assert_eq!(take_row_chunk_allocs(), 0);
    assert_eq!(wc.borrow().shift_count(), shifts_before);
    assert_eq!(wc.borrow().row_count(), rows_before);
    assert_eq!(wc.borrow().gauge_bytes(), wc.borrow().heap_bytes());

    let mut cur = pl_ed;
    for width in [760.0f32, 260.0f32] {
        let mut cold_ts = local_text_system();
        ts.last_paragraphs = None;
        ts.paragraphs.clear();
        cur = unwrap_pl(ts.layout_text_owned(
            &editor_input(&doc, style),
            true,
            1.0,
            Some(width),
            Alignment::Start,
            Some(TextLayout::Paragraphs(cur)),
        ));
        let cold = unwrap_pl(cold_ts.layout_text(
            &editor_input(&doc, style),
            true,
            1.0,
            Some(width),
            Alignment::Start,
            None,
        ));
        assert_layout_bits_eq(
            &drain_clone(&cur),
            &drain_clone(&cold),
            &format!("resize-{width}"),
        );
    }
}
