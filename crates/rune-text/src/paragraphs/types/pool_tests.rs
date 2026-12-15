//! Unit and end-to-end tests for `Paragraph` vec pooling and capped large-vector splice growth.

use std::rc::Rc;

use parley::layout::Affinity;
use crate::{Alignment, BrokenParagraph};
use rune_core::color::Color;
use rune_core::tok::TextStyle;

use super::*;
use crate::paragraphs::keying;
use crate::paragraphs::types::{ParagraphLayout, TextLayout};
use crate::{Flow, TextDir, TextFlow, TextInput, TextSystem};

const INTER: &[u8] = include_bytes!("../../../../rune/assets/Inter-Regular.ttf");
const INTER_SEMI: &[u8] = include_bytes!("../../../../rune/assets/Inter-SemiBold.ttf");
const PLEX: &[u8] = include_bytes!("../../../../rune/assets/IBMPlexMono-Regular.ttf");

fn local_text_system() -> TextSystem {
    TextSystem::new_local(&[INTER, INTER_SEMI, PLEX], ("Inter", "IBM Plex Mono"))
}

fn plain_para_input<'a>(content: &'a str, style: TextStyle) -> TextInput<'a> {
    TextInput {
        by_paragraph: true,
        dir: TextDir::Plaintext(Some(Flow::Ltr)),
        ..TextInput::plain(content, &[], style)
    }
}

fn dummy_paragraph(empty: &Rc<BrokenParagraph>) -> Paragraph {
    Paragraph {
        key: 0,
        layout: Rc::clone(empty),
        extra: None,
        start: 0,
        end: 0,
        y: 0.0,
        y_frac: 0.0,
        height: 0.0,
        widths: [0.0, 0.0],
        lines: 1,
        line_offset: 0,
        flags: Paragraph::pack_flags(Flow::Ltr, false, false),
    }
}

fn expected_large_cap(len: usize, additional: usize) -> usize {
    let min_target = len + additional.max(len / 8);
    let target = min_target.div_ceil(PAGE_ALIGN_RECORDS) * PAGE_ALIGN_RECORDS;
    assert_eq!(
        (target * size_of::<Paragraph>()) % PAGE_BYTES,
        0,
        "target capacity {target} must be an exact 4 KiB page multiple"
    );
    target
}

fn finish_fill(ts: &mut TextSystem, mut pl: Rc<ParagraphLayout>) -> Rc<ParagraphLayout> {
    if !pl.waiting() {
        return pl;
    }
    ts.fill_paragraphs_in_place(
        &mut pl,
        std::time::Duration::MAX,
        (0.0, f32::INFINITY),
        f32::INFINITY,
    )
    .expect("waiting paragraphs fill");
    assert!(!pl.waiting(), "finish_fill must drain all waiting paragraphs");
    pl
}

fn note_splice_edit(
    doc: &str,
    model: u64,
    prev_rev: u64,
    prev_hash: u64,
    at: usize,
    removed: usize,
    inserted: usize,
) -> u64 {
    let new_hash = keying::fx_hash_bytes(doc.as_bytes());
    ParagraphLayout::note_edit_hint(
        doc.as_ptr().addr(),
        doc.len(),
        model,
        prev_rev + 1,
        new_hash,
        Some((prev_rev, prev_rev + 1, prev_hash, new_hash, at as u32, removed as u32, inserted as u32)),
    );
    new_hash
}

fn assert_layouts_bit_exact(inc: &ParagraphLayout, cold: &ParagraphLayout, label: &str) {
    assert_eq!(inc.paragraphs.len(), cold.paragraphs.len(), "{label}: paragraph count");
    assert_eq!(inc.height.to_bits(), cold.height.to_bits(), "{label}: height");
    assert_eq!(inc.width.to_bits(), cold.width.to_bits(), "{label}: width");
    assert_eq!(inc.full_width.to_bits(), cold.full_width.to_bits(), "{label}: full_width");
    for (i, (a, b)) in inc.paragraphs.iter().zip(cold.paragraphs.iter()).enumerate() {
        assert_eq!((a.start, a.end), (b.start, b.end), "{label}: para {i} byte range");
        assert_eq!(a.y.to_bits(), b.y.to_bits(), "{label}: para {i} y");
        assert_eq!(a.y_frac.to_bits(), b.y_frac.to_bits(), "{label}: para {i} y_frac");
        assert_eq!(a.height.to_bits(), b.height.to_bits(), "{label}: para {i} height");
        assert_eq!(a.widths[0].to_bits(), b.widths[0].to_bits(), "{label}: para {i} width");
        assert_eq!(a.widths[1].to_bits(), b.widths[1].to_bits(), "{label}: para {i} full_width");
        assert_eq!(a.line_offset, b.line_offset, "{label}: para {i} line_offset");
        assert_eq!(a.flow(), b.flow(), "{label}: para {i} flow");
    }
}

#[test]
fn reserve_paragraph_growth_below_at_and_above_pool_cap() {
    let empty = Rc::new(BrokenParagraph::default());

    // Below `PARAGRAPH_POOL_MAX_CAP`: uses standard geometric doubling (`Vec::reserve`).
    let mut small = Vec::with_capacity(128);
    small.resize_with(128, || dummy_paragraph(&empty));
    reserve_paragraph_growth(&mut small, 0);
    assert_eq!(small.capacity(), 128, "additional == 0 must not reallocate");
    reserve_paragraph_growth(&mut small, 1);
    assert!(small.capacity() >= 256, "len < pool cap should use standard Vec::reserve doubling");

    // At `PARAGRAPH_POOL_MAX_CAP` (4,096): still uses standard `Vec::reserve`.
    let mut at_cap = Vec::with_capacity(PARAGRAPH_POOL_MAX_CAP);
    at_cap.resize_with(PARAGRAPH_POOL_MAX_CAP, || dummy_paragraph(&empty));
    reserve_paragraph_growth(&mut at_cap, 1);
    assert!(
        at_cap.capacity() >= PARAGRAPH_POOL_MAX_CAP * 2,
        "len == PARAGRAPH_POOL_MAX_CAP should still delegate to Vec::reserve"
    );

    // Above `PARAGRAPH_POOL_MAX_CAP`: 4,097 and 8,191 cap growth to ~len/8 page-aligned and
    // never reallocate back-to-back on Press 1 followed by Press 2.
    for len in [PARAGRAPH_POOL_MAX_CAP + 1, 8_191, 5_001] {
        let mut v = Vec::with_capacity(len);
        v.resize_with(len, || dummy_paragraph(&empty));
        assert_eq!(v.capacity(), len);

        reserve_paragraph_growth(&mut v, 1);
        let expected = expected_large_cap(len, 1);
        assert_eq!(v.capacity(), expected, "len={len}: expected page-aligned +12.5% capacity");
        assert_eq!(
            (v.capacity() * size_of::<Paragraph>()) % PAGE_BYTES,
            0,
            "len={len}: allocated bytes must be an exact 4 KiB OS page multiple"
        );
        assert!(v.capacity() < len * 2, "len={len}: must not double capacity");
        assert!(v.capacity() >= len + len / 8, "len={len}: must keep >= len/8 headroom");

        // Press 1 pushes a record; Press 2 must hit the fast path without reallocating.
        let ptr_after_press1 = v.as_ptr();
        v.push(dummy_paragraph(&empty));
        reserve_paragraph_growth(&mut v, 1);
        assert_eq!(v.capacity(), expected, "len={len}: Press 2 must not reallocate");
        assert_eq!(v.as_ptr(), ptr_after_press1, "len={len}: Press 2 must keep same buffer");
    }

    // Multi-record burst (`additional > len / 8`): allocates enough for the entire burst in one
    // page-aligned step without doubling.
    let burst_len = 5_000;
    let burst_add = 1_500;
    let mut burst = Vec::with_capacity(burst_len);
    burst.resize_with(burst_len, || dummy_paragraph(&empty));
    reserve_paragraph_growth(&mut burst, burst_add);
    let expected_burst = expected_large_cap(burst_len, burst_add);
    assert_eq!(burst.capacity(), expected_burst);
    assert_eq!((burst.capacity() * size_of::<Paragraph>()) % PAGE_BYTES, 0);
    assert!(burst.capacity() >= burst_len + burst_add);
    assert!(burst.capacity() < burst_len * 2);

    // Pure alignment check across both 64-bit (64 B) and 32-bit (56 B) Paragraph element sizes.
    assert_eq!(page_align_records(64), 64);
    assert_eq!(page_align_records(56), 512);
    for (elem_size, len, add, want) in [
        (64usize, 4_097usize, 1usize, 4_672usize),
        (64, 5_001, 1, 5_632),
        (64, 8_191, 1, 9_216),
        (56, 4_097, 1, 5_120),
        (56, 5_001, 1, 5_632),
        (56, 5_632, 1, 6_656),
        (56, 8_191, 1, 9_216),
        (56, 5_000, 1_500, 6_656),
    ] {
        let target = large_paragraph_growth_target(len, add, elem_size).expect("no overflow");
        assert_eq!(target, want, "elem_size={elem_size}, len={len}, add={add}");
        assert_eq!(
            (target * elem_size) % PAGE_BYTES,
            0,
            "elem_size={elem_size}, len={len}, add={add}: target={target} must align to 4 KiB"
        );
        assert!(target >= len + add.max(len / 8));
        assert!(target < len * 2);
    }
}

#[test]
fn take_paragraph_vec_large_preserves_warm_pool_slots() {
    clear_paragraph_vec_pool();
    recycle_paragraph_vec(Vec::with_capacity(256));
    recycle_paragraph_vec(Vec::with_capacity(1_024));

    let pool_caps = || {
        PARAGRAPH_VEC_POOL.with(|cell| {
            let mut caps: Vec<usize> = cell
                .borrow()
                .slots
                .iter()
                .map(Vec::capacity)
                .filter(|&c| c > 0)
                .collect();
            caps.sort_unstable();
            caps
        })
    };
    assert_eq!(pool_caps(), vec![256, 1_024]);

    // A large request (`> PARAGRAPH_POOL_MAX_CAP`) must bypass the pool rather than draining
    // warm `<= 4096` slots.
    let large = take_paragraph_vec(5_001);
    assert_eq!(large.capacity(), 5_001);
    assert_eq!(pool_caps(), vec![256, 1_024], "large take must preserve warm <= 4096 slots");

    // Warm slots remain available for normal-sized requests.
    let small_hit = take_paragraph_vec(200);
    assert_eq!(small_hit.capacity(), 256);
    let mid_hit = take_paragraph_vec(900);
    assert_eq!(mid_hit.capacity(), 1_024);
    assert!(pool_caps().is_empty());

    clear_paragraph_vec_pool();
}

#[test]
fn owned_splice_caps_large_settled_doc_growth_with_cold_parity() {
    let style = TextStyle::new(14.0, 400.0);
    let scale = 1.0;
    let max_w = Some(600.0);
    let model = 750_501_u64;

    // Build a 5,000-line unique ASCII doc and settle it completely.
    let mut doc = String::with_capacity(5_001 * 11 + 650);
    for i in 0..5_000usize {
        if i > 0 {
            doc.push('\n');
        }
        doc.push_str(&format!("p{i:04}q{i:04}"));
    }

    let mut ts = local_text_system();
    let mut rev = 1u64;
    let mut hash = keying::fx_hash_bytes(doc.as_bytes());
    ParagraphLayout::note_edit_hint(doc.as_ptr().addr(), doc.len(), model, rev, hash, None);
    let TextLayout::Paragraphs(pl_5000) = ts.layout_text_owned(
        &plain_para_input(&doc, style),
        true,
        scale,
        max_w,
        Alignment::Start,
        None,
    ) else {
        panic!("expected ParagraphLayout");
    };
    let pl_5000 = finish_fill(&mut ts, pl_5000);
    assert_eq!(pl_5000.paragraphs.len(), 5_000);

    // Pin `pl_5000` so appending line 5,000 takes the borrowed path (`take_paragraph_vec(5_001)`),
    // yielding a settled 5,001-paragraph layout with exact `len == capacity == 5,001`.
    let _pin = Rc::clone(&pl_5000);
    let append_at = doc.len();
    let appended = "\np5000q5000";
    doc.push_str(appended);
    hash = note_splice_edit(&doc, model, rev, hash, append_at, 0, appended.len());
    rev += 1;
    let TextLayout::Paragraphs(pl_5001) = ts.layout_text_owned(
        &plain_para_input(&doc, style),
        true,
        scale,
        max_w,
        Alignment::Start,
        Some(TextLayout::Paragraphs(pl_5000)),
    ) else {
        panic!("expected ParagraphLayout");
    };
    drop(_pin);
    assert!(!pl_5001.waiting(), "5,001-paragraph baseline must be fully settled");
    assert_eq!(pl_5001.paragraphs.len(), 5_001);
    assert_eq!(pl_5001.paragraphs.capacity(), 5_001);

    // Keep an external snapshot clone of the settled baseline; edit #1 forks cleanly via CoW
    // leaving `held_snapshot` untouched and giving edit #2..#650 a single-owner copy.
    let held_snapshot = Rc::clone(&pl_5001);
    let snap_ptr = held_snapshot.paragraphs.as_ptr();
    let snap_height = held_snapshot.height.to_bits();
    let snap_mid = (
        held_snapshot.paragraphs[100].start,
        held_snapshot.paragraphs[100].end,
        held_snapshot.paragraphs[100].y.to_bits(),
    );

    let mut cur = pl_5001;
    let mut prev_cap = cur.paragraphs.capacity();
    let mut prev_ptr = cur.paragraphs.as_ptr();
    let mut expansions = 0usize;
    let mut in_place_reuses = 0usize;

    // Insert 650 single newlines, splitting unique lines `100..750` into `pXXXX` + `qXXXX`.
    for step in 0..650usize {
        let at = 100 * 11 + 5 + step * 12;
        assert_eq!(&doc[at - 5..at + 5], format!("p{0:04}q{0:04}", 100 + step));
        doc.insert(at, '\n');
        hash = note_splice_edit(&doc, model, rev, hash, at, 0, 1);
        rev += 1;
        let TextLayout::Paragraphs(next) = ts.layout_text_owned(
            &plain_para_input(&doc, style),
            true,
            scale,
            max_w,
            Alignment::Start,
            Some(TextLayout::Paragraphs(cur)),
        ) else {
            panic!("expected ParagraphLayout");
        };
        assert!(!next.waiting());
        let cap = next.paragraphs.capacity();
        let ptr = next.paragraphs.as_ptr();
        if cap > prev_cap {
            expansions += 1;
        }
        if ptr == prev_ptr {
            in_place_reuses += 1;
        }
        prev_cap = cap;
        prev_ptr = ptr;
        cur = next;
    }

    assert_eq!(cur.paragraphs.len(), 5_651);
    assert!(
        cur.paragraphs.capacity() < 10_002,
        "capacity {} must stay well below 2x doubling (10,002)",
        cur.paragraphs.capacity()
    );
    assert!(
        (2..=3).contains(&expansions),
        "650 Enters past 5,001 should take 2..=3 bounded expansions, got {expansions}"
    );
    assert!(
        in_place_reuses >= 640,
        "owned in-place splices should reuse the same allocation across most Enters (got {in_place_reuses})"
    );

    // Held snapshot clone must remain completely untouched.
    assert_eq!(held_snapshot.paragraphs.len(), 5_001);
    assert_eq!(held_snapshot.paragraphs.capacity(), 5_001);
    assert_eq!(held_snapshot.paragraphs.as_ptr(), snap_ptr);
    assert_eq!(held_snapshot.height.to_bits(), snap_height);
    assert_eq!(
        (
            held_snapshot.paragraphs[100].start,
            held_snapshot.paragraphs[100].end,
            held_snapshot.paragraphs[100].y.to_bits(),
        ),
        snap_mid
    );

    // Cold-layout parity: geometry, glyphs, caret/selection, cache_cost, and LAYOUTS_GAUGE.
    let mut cold_ts = local_text_system();
    let TextLayout::Paragraphs(cold_raw) = cold_ts.layout_text(
        &plain_para_input(&doc, style),
        true,
        scale,
        max_w,
        Alignment::Start,
        None,
    ) else {
        panic!("expected cold ParagraphLayout");
    };
    let cold = finish_fill(&mut cold_ts, cold_raw);
    assert_layouts_bit_exact(&cur, &cold, "owned-splice-650-enters");
    assert_eq!(cur.cache_cost(), cold.cache_cost(), "cache_cost must match cold layout");

    ts.set_glyph_inks(Color::WHITE, &[]);
    cold_ts.set_glyph_inks(Color::WHITE, &[]);
    let (mut inc_quads, mut cold_quads) = (Vec::new(), Vec::new());
    for idx in [0, 99, 100, 101, 749, 750, 1_399, 5_650] {
        inc_quads.clear();
        cold_quads.clear();
        let a = &cur.paragraphs[idx];
        let b = &cold.paragraphs[idx];
        ts.glyphs_for_layout(&a.layout, scale, [0.0, a.y], true, &mut inc_quads);
        cold_ts.glyphs_for_layout(&b.layout, scale, [0.0, b.y], true, &mut cold_quads);
        assert_eq!(inc_quads.len(), cold_quads.len(), "para {idx} glyph count");
        for (qa, qb) in inc_quads.iter().zip(cold_quads.iter()) {
            assert_eq!(qa.rect.map(f32::to_bits), qb.rect.map(f32::to_bits), "para {idx} glyph rect");
            assert_eq!(qa.byte, qb.byte, "para {idx} glyph byte");
        }
    }

    let inc_view = TextFlow::Paragraphs(&cur);
    let cold_view = TextFlow::Paragraphs(&cold);
    for off in [0, 1_100, 1_105, 1_106, 5_000, doc.len()] {
        let ca = inc_view.caret(off, Affinity::Downstream, 1.5 * scale);
        let cb = cold_view.caret(off, Affinity::Downstream, 1.5 * scale);
        assert_eq!(
            (ca.x0.to_bits(), ca.y0.to_bits(), ca.x1.to_bits(), ca.y1.to_bits()),
            (cb.x0.to_bits(), cb.y0.to_bits(), cb.x1.to_bits(), cb.y1.to_bits()),
            "caret mismatch at byte {off}"
        );
    }

    let sel_start = cur.paragraphs[98].start_byte();
    let sel_end = cur.paragraphs[106].end_byte();
    let inc_sel = inc_view.range_boxes(sel_start, sel_end, false);
    let cold_sel = cold_view.range_boxes(sel_start, sel_end, false);
    assert_eq!(inc_sel.len(), cold_sel.len(), "selection box count");
    for ((ab, abase), (bb, bbase)) in inc_sel.iter().zip(cold_sel.iter()) {
        assert_eq!(
            (ab.x0.to_bits(), ab.y0.to_bits(), ab.x1.to_bits(), ab.y1.to_bits(), abase.to_bits()),
            (bb.x0.to_bits(), bb.y0.to_bits(), bb.x1.to_bits(), bb.y1.to_bits(), bbase.to_bits()),
            "selection box mismatch"
        );
    }

    if procwatch::gauges_enabled() {
        assert!(ts.paragraphs.tracked_active_bytes() > 0);
        assert!(
            crate::layout::cache::LAYOUTS_GAUGE.get()
                >= (ts.paragraphs.tracked_active_bytes() + ts.paragraphs.detached_gauge_bytes()) as i64,
            "LAYOUTS_GAUGE must cover active and detached tracked paragraph layouts"
        );
    }
}

#[test]
fn fill_paragraphs_in_place_caps_large_lazy_split_run_capacity() {
    let style = TextStyle::new(14.0, 400.0);
    let scale = 1.0;
    let max_w = Some(600.0);
    let doc: String = (0..5_000).map(|_| "alpha beta").collect::<Vec<_>>().join("\n");

    let mut ts = local_text_system();
    let TextLayout::Paragraphs(mut pl) = ts.layout_text(
        &plain_para_input(&doc, style),
        true,
        scale,
        max_w,
        Alignment::Start,
        None,
    ) else {
        panic!("expected ParagraphLayout");
    };
    assert!(pl.waiting(), "5,000-line doc must start lazy");

    // Fill lines 0..4,200 so `paragraphs.len() > PARAGRAPH_POOL_MAX_CAP` while trailing runs remain.
    let line_h = pl.waiting_ascii().expect("waiting ascii").height;
    ts.fill_paragraphs_in_place(
        &mut pl,
        std::time::Duration::MAX,
        (0.0, 4_200.0 * line_h),
        0.0,
    )
    .expect("partial fill should shape lines 0..4,200");
    assert!(pl.paragraphs.len() > PARAGRAPH_POOL_MAX_CAP);
    assert!(pl.waiting());
    assert!(pl.paragraphs.iter().any(|p| p.is_run()), "trailing run must still be unsplit");

    // Clone via `fill_paragraphs` on an already-shaped top window (`reach = 0`) to obtain a
    // single-owner lazy layout with exact `capacity == len > PARAGRAPH_POOL_MAX_CAP`.
    let (mut pl_exact, _) = ts
        .fill_paragraphs(&pl, std::time::Duration::MAX, (0.0, 0.0), 0.0)
        .expect("exact-capacity lazy clone");
    drop(pl);
    let len_before = pl_exact.paragraphs.len();
    assert!(len_before > PARAGRAPH_POOL_MAX_CAP);
    assert_eq!(pl_exact.paragraphs.capacity(), len_before);

    let run_y = pl_exact
        .paragraphs
        .iter()
        .find(|p| p.is_run())
        .expect("unsplit run must remain")
        .y;
    let run_mid_y = run_y + 0.5 * line_h;
    let moved = ts
        .fill_paragraphs_in_place(
            &mut pl_exact,
            std::time::Duration::MAX,
            (run_mid_y, run_mid_y),
            0.0,
        )
        .expect("in-place split_run fill");
    assert!(!moved, "plain ASCII waiting lines must not shift height");

    let len_after = pl_exact.paragraphs.len();
    let cap_after = pl_exact.paragraphs.capacity();
    assert!(len_after > len_before, "split_run must expand the waiting run");
    assert_eq!(
        cap_after,
        expected_large_cap(len_before, len_after - len_before),
        "split_run in-place fill must use capped page-aligned growth"
    );
    assert!(cap_after < len_before * 2, "split_run must not double paragraphs capacity");

    // Draining the rest matches a cold layout bit-for-bit.
    let filled = finish_fill(&mut ts, pl_exact);
    let mut cold_ts = local_text_system();
    let TextLayout::Paragraphs(cold_raw) = cold_ts.layout_text(
        &plain_para_input(&doc, style),
        true,
        scale,
        max_w,
        Alignment::Start,
        None,
    ) else {
        panic!("expected cold ParagraphLayout");
    };
    let cold = finish_fill(&mut cold_ts, cold_raw);
    assert_layouts_bit_exact(&filled, &cold, "lazy-split-run-capped-growth");
}

fn make_sparse_note(paragraphs: usize) -> String {
    assert!(paragraphs >= 10);
    let mut s = String::with_capacity(paragraphs + 64);
    s.push_str("Title line\nSecond line\nThird line");
    for _ in 3..paragraphs - 1 {
        s.push('\n');
    }
    s.push_str("\nTail line");
    s
}

fn build_oversized_shrunk_layout(
    ts: &mut TextSystem,
    style: TextStyle,
    scale: f32,
    max_w: Option<f32>,
    model: u64,
) -> (String, Rc<ParagraphLayout>) {
    let mut doc = make_sparse_note(20_001);
    let rev = 1u64;
    let hash0 = keying::fx_hash_bytes(doc.as_bytes());
    ParagraphLayout::note_edit_hint(doc.as_ptr().addr(), doc.len(), model, rev, hash0, None);
    let TextLayout::Paragraphs(pl_large) = ts.layout_text_owned(
        &plain_para_input(&doc, style),
        true,
        scale,
        max_w,
        Alignment::Start,
        None,
    ) else {
        panic!("expected large ParagraphLayout");
    };
    assert!(!pl_large.waiting(), "sparse note must settle eagerly");
    assert_eq!(pl_large.paragraphs.len(), 20_001);
    assert!(pl_large.paragraphs.capacity() >= 20_001);

    let del_start = "Title line\nSecond line\nThird line".len() + 500;
    doc.drain(del_start..del_start + 19_000);
    let _hash1 = note_splice_edit(&doc, model, rev, hash0, del_start, 19_000, 0);
    let TextLayout::Paragraphs(pl_small) = ts.layout_text_owned(
        &plain_para_input(&doc, style),
        true,
        scale,
        max_w,
        Alignment::Start,
        Some(TextLayout::Paragraphs(pl_large)),
    ) else {
        panic!("expected shrunk ParagraphLayout");
    };
    assert!(!pl_small.waiting());
    assert_eq!(pl_small.paragraphs.len(), 1_001);
    assert!(
        pl_small.paragraphs.capacity() >= 20_001,
        "in-place deletion should leave oversized capacity before idle trim (got {})",
        pl_small.paragraphs.capacity()
    );
    (doc, pl_small)
}

#[test]
fn idle_paragraph_trim_target_respects_floor_hysteresis_and_bounds() {
    assert_eq!(PARAGRAPH_IDLE_TRIM_FLOOR, 4_096);
    for (len, cap, want) in [
        (0, 0, None),
        (0, 4_096, None),
        (0, 16_384, None),
        (0, 16_385, Some(4_096)),
        (1_001, 4_096, None),
        (1_001, 16_384, None),
        (1_001, 16_385, Some(4_096)),
        (1_001, 20_001, Some(4_096)),
        (4_096, 16_384, None),
        (4_096, 16_385, Some(8_192)),
        (5_000, 20_000, None),
        (5_000, 20_001, Some(10_000)),
        (usize::MAX, usize::MAX, None),
        (usize::MAX / 4 + 1, usize::MAX, None),
    ] {
        let got = idle_paragraph_trim_target(len, cap);
        assert_eq!(got, want, "len={len}, cap={cap}");
        if let Some(target) = got {
            assert_eq!(
                idle_paragraph_trim_target(len, target),
                None,
                "trim target must be idempotent for len={len}, target={target}"
            );
        }
    }
}

#[test]
fn trim_idle_paragraph_layout_preserves_identities_blocks_external_readers_and_matches_cold() {
    let style = TextStyle::new(14.0, 400.0);
    let scale = 2.0;
    let max_w = Some(600.0);
    let mut ts = local_text_system();
    let (doc, mut pl) = build_oversized_shrunk_layout(&mut ts, style, scale, max_w, 752_801);
    ts.end_commit();

    let cap_before = pl.paragraphs.capacity();
    let ptr_before = Rc::as_ptr(&pl);
    let vec_rc_before = Rc::as_ptr(&pl.paragraphs);
    let id_before = pl.id();
    assert_eq!(pl.idle_trim_target(), Some(PARAGRAPH_IDLE_TRIM_FLOOR));

    // Any external strong or weak reader on the outer `Rc` or `paragraphs` must block trimming.
    {
        let _ext_pl = Rc::clone(&pl);
        assert!(!ts.trim_idle_paragraph_layout(&mut pl));
        assert_eq!(pl.paragraphs.capacity(), cap_before);
    }
    {
        let _ext_vec = Rc::clone(&pl.paragraphs);
        assert!(!ts.trim_idle_paragraph_layout(&mut pl));
        assert_eq!(pl.paragraphs.capacity(), cap_before);
    }
    {
        let _ext_pl_weak = Rc::downgrade(&pl);
        assert!(!ts.trim_idle_paragraph_layout(&mut pl));
        assert_eq!(pl.paragraphs.capacity(), cap_before);
    }
    {
        let _ext_vec_weak = Rc::downgrade(&pl.paragraphs);
        assert!(!ts.trim_idle_paragraph_layout(&mut pl));
        assert_eq!(pl.paragraphs.capacity(), cap_before);
    }

    let active_before = ts.paragraphs.tracked_active_bytes();
    assert!(ts.trim_idle_paragraph_layout(&mut pl));
    assert_eq!(Rc::as_ptr(&pl), ptr_before, "outer Rc pointer must stay stable");
    assert_eq!(Rc::as_ptr(&pl.paragraphs), vec_rc_before, "paragraphs Rc pointer must stay stable");
    assert_eq!(pl.id(), id_before, "ParagraphLayout::id must stay stable");
    assert_eq!(pl.paragraphs.len(), 1_001);
    assert_eq!(pl.paragraphs.capacity(), PARAGRAPH_IDLE_TRIM_FLOOR);
    assert_eq!(pl.idle_trim_target(), None);

    let expected_drop = (cap_before - pl.paragraphs.capacity()) * size_of::<Paragraph>();
    if procwatch::gauges_enabled() {
        assert!(active_before > 0);
        assert_eq!(
            active_before - ts.paragraphs.tracked_active_bytes(),
            expected_drop,
            "active LAYOUTS_GAUGE must drop by the exact reclaimed Vec<Paragraph> capacity"
        );
        assert_eq!(ts.paragraphs.detached_count(), 0);
    }

    // Second trim is an idempotent no-op.
    let active_after = ts.paragraphs.tracked_active_bytes();
    assert!(!ts.trim_idle_paragraph_layout(&mut pl));
    assert_eq!(ts.paragraphs.tracked_active_bytes(), active_after);

    // Cache hit returns the exact preserved Rc after trimming.
    let TextLayout::Paragraphs(hit) = ts.layout_text(
        &plain_para_input(&doc, style),
        true,
        scale,
        max_w,
        Alignment::Start,
        None,
    ) else {
        panic!("expected ParagraphLayout cache hit");
    };
    assert!(Rc::ptr_eq(&hit, &pl), "trimmed entry must remain a direct cache hit");
    drop(hit);

    // Cold-layout parity must remain bit-exact.
    let mut cold_ts = local_text_system();
    let TextLayout::Paragraphs(cold) = cold_ts.layout_text(
        &plain_para_input(&doc, style),
        true,
        scale,
        max_w,
        Alignment::Start,
        None,
    ) else {
        panic!("expected cold ParagraphLayout");
    };
    assert_layouts_bit_exact(&pl, &cold, "idle-trimmed-paragraph-layout");
}

#[test]
fn trim_idle_paragraph_layout_handles_detached_mounted_and_unpinned_rest() {
    let style = TextStyle::new(14.0, 400.0);
    let scale = 2.0;
    let max_w = Some(600.0);

    // 1. Detached mounted entry: evicted from cache while still held by a node.
    let mut ts = local_text_system();
    let (_doc, mut pl) = build_oversized_shrunk_layout(&mut ts, style, scale, max_w, 752_802);
    ts.end_commit();
    ts.paragraphs.clear();

    let cap_before = pl.paragraphs.capacity();
    let ptr_before = Rc::as_ptr(&pl);
    let vec_rc_before = Rc::as_ptr(&pl.paragraphs);
    let id_before = pl.id();
    let det_before = ts.paragraphs.detached_gauge_bytes();
    if procwatch::gauges_enabled() {
        assert_eq!(ts.paragraphs.detached_count(), 1);
        assert!(det_before > 0);
    }

    // External weak reference blocks detached shrink and restores detached gauge untouched.
    {
        let _ext_weak = Rc::downgrade(&pl.paragraphs);
        assert!(!ts.trim_idle_paragraph_layout(&mut pl));
        assert_eq!(pl.paragraphs.capacity(), cap_before);
        if procwatch::gauges_enabled() {
            assert_eq!(ts.paragraphs.detached_gauge_bytes(), det_before);
            assert_eq!(ts.paragraphs.detached_count(), 1);
        }
    }

    assert!(ts.trim_idle_paragraph_layout(&mut pl));
    assert_eq!(Rc::as_ptr(&pl), ptr_before);
    assert_eq!(Rc::as_ptr(&pl.paragraphs), vec_rc_before);
    assert_eq!(pl.id(), id_before);
    assert_eq!(pl.paragraphs.capacity(), PARAGRAPH_IDLE_TRIM_FLOOR);
    if procwatch::gauges_enabled() {
        let expected_drop = (cap_before - pl.paragraphs.capacity()) * size_of::<Paragraph>();
        assert_eq!(det_before - ts.paragraphs.detached_gauge_bytes(), expected_drop);
        assert_eq!(ts.paragraphs.detached_count(), 1);
    }
    assert!(!ts.trim_idle_paragraph_layout(&mut pl));

    // 2. Unpinned cache-only entry surviving `TextSystem::rest()` (`TrimMode::IdleRest`).
    let mut ts_unpinned = local_text_system();
    let (doc2, pl2) = build_oversized_shrunk_layout(&mut ts_unpinned, style, scale, max_w, 752_803);
    ts_unpinned.end_commit();
    let ptr2 = Rc::as_ptr(&pl2);
    let cap2_before = pl2.paragraphs.capacity();
    let active2_before = ts_unpinned.paragraphs.tracked_active_bytes();
    drop(pl2);

    let _ = ts_unpinned.rest();
    if procwatch::gauges_enabled() {
        let expected_drop = (cap2_before - PARAGRAPH_IDLE_TRIM_FLOOR) * size_of::<Paragraph>();
        assert_eq!(active2_before - ts_unpinned.paragraphs.tracked_active_bytes(), expected_drop);
    }

    let TextLayout::Paragraphs(hit2) = ts_unpinned.layout_text(
        &plain_para_input(&doc2, style),
        true,
        scale,
        max_w,
        Alignment::Start,
        None,
    ) else {
        panic!("expected surviving unpinned ParagraphLayout cache hit");
    };
    assert_eq!(Rc::as_ptr(&hit2), ptr2, "unpinned IdleRest trim must preserve cached Rc");
    assert_eq!(hit2.paragraphs.capacity(), PARAGRAPH_IDLE_TRIM_FLOOR);
}
