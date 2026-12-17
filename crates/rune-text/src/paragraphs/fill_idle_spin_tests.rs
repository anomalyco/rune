//! Regression tests for `AnimSource::TEXT_FILL` idle repaint spin fixes in deferred paragraph fill
//! and off-screen eviction (`Refs anomalyco/opencode#72385`).

#![forbid(unsafe_code)]

use std::rc::Rc;
use std::time::Duration;

use super::*;

const INTER: &[u8] = include_bytes!("../../../rune/assets/Inter-Regular.ttf");
const PLEX: &[u8] = include_bytes!("../../../rune/assets/IBMPlexMono-Regular.ttf");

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

fn expect_paragraphs(tl: TextLayout) -> Rc<ParagraphLayout> {
    let TextLayout::Paragraphs(pl) = tl else {
        panic!("expected ParagraphLayout");
    };
    pl
}

fn find_rounding_boundary(py: f32) -> (f32, f32, f32) {
    for i in 1..2_000 {
        let r1 = py * 0.4 + i as f32 * 0.031;
        let diff = py - r1;
        if diff.is_finite() && diff > 0.0 {
            let reach = f32::from_bits(diff.to_bits() - 1);
            if r1 + reach == py && py - r1 > reach {
                return (r1 - reach, r1, reach);
            }
        }
    }
    panic!("expected f32 rounding counterexample for py={py}");
}

#[test]
fn fill_matches_has_waiting_in_rows_at_f32_rounding_boundary_and_noop_returns_none() {
    // Verify the exact `f32` asymmetry where `rows.1 + reach == bottom` while `bottom - rows.1 > reach`.
    let rows_exact = (0.3_f32, 129.0_f32);
    let reach_exact = (rows_exact.1 - rows_exact.0) + 1.0_f32;
    let bottom_exact = rows_exact.1 + reach_exact;
    assert_eq!(reach_exact.to_bits(), 0x4301_b333);
    assert!(bottom_exact - rows_exact.1 > reach_exact);
    assert_eq!(types::fill_band(rows_exact, reach_exact), Some((rows_exact.0 - reach_exact, bottom_exact)));

    let style = TextStyle::new(13.0, 400.0).mono().lh(18.0);
    let doc: String = (0..120).map(|i| format!("row {i:03} plain ascii payload")).collect::<Vec<_>>().join("\n");
    let mut ts = local_text_system();
    let mut pl = expect_paragraphs(ts.layout_text(&editor_input(&doc, style), true, 1.0, Some(640.0), Alignment::Start, None));
    assert!(pl.waiting());

    // Place a single waiting paragraph boundary at `py` using exact `lh = 18.0` rows (0..16 shaped).
    let _ = ts.fill_paragraphs_in_place(&mut pl, Duration::MAX, (0.0, 270.0), 0.0).expect("seed top rows");
    let first_wait_y = pl.resolved_paragraphs().find(|p| !p.is_shaped()).expect("waiting row").y;
    let (r0, r1, reach) = find_rounding_boundary(first_wait_y);
    let (top, bottom) = types::fill_band((r0, r1), reach).expect("finite band");
    assert_eq!(bottom, first_wait_y);
    assert!(first_wait_y - r1 > reach, "old subtraction distance must exceed reach by 1 ULP");
    assert!(pl.has_waiting_in_rows(top, bottom), "boundary waiting row overlaps [top, bottom]");

    // Shared `fill_paragraphs` and in-place `fill_paragraphs_in_place` must shape the boundary row
    // and then return `None` without bumping `ParagraphLayout::id()`.
    let (cloned_filled, moved_clone) = ts
        .fill_paragraphs(&pl, Duration::MAX, (r0, r1), reach)
        .expect("boundary row must be filled instead of returning None");
    assert!(!moved_clone);
    assert!(!cloned_filled.has_waiting_in_rows(top, bottom));
    let clone_id = cloned_filled.id();
    assert!(ts.fill_paragraphs(&cloned_filled, Duration::MAX, (r0, r1), reach).is_none());
    assert_eq!(cloned_filled.id(), clone_id);

    let moved = ts
        .fill_paragraphs_in_place(&mut pl, Duration::MAX, (r0, r1), reach)
        .expect("in-place boundary row must be filled");
    assert!(!moved);
    assert!(!pl.has_waiting_in_rows(top, bottom));
    let settled_id = pl.id();
    assert!(
        ts.fill_paragraphs_in_place(&mut pl, Duration::MAX, (r0, r1), reach).is_none(),
        "second fill on empty band must return None without spinning",
    );
    assert_eq!(pl.id(), settled_id, "no-op in-place fill must not bump ParagraphLayoutId");
    assert!(
        ts.fill_paragraphs_in_place(&mut pl, Duration::MAX, (-1_000.0, -900.0), 0.0).is_none(),
        "out-of-reach fill must return None",
    );
    assert_eq!(pl.id(), settled_id);
}

#[test]
fn fill_exact_0_3_129_0_boundary_with_shifted_waiting_paragraph() {
    let style = TextStyle::new(13.0, 400.0).mono().lh(18.0);
    let doc: String = (0..64).map(|i| format!("line {i:03} ascii")).collect::<Vec<_>>().join("\n");
    let mut ts = local_text_system();
    let pl0 = expect_paragraphs(ts.layout_text(&editor_input(&doc, style), true, 1.0, Some(640.0), Alignment::Start, None));
    let rows = (0.3_f32, 129.0_f32);
    let reach = (rows.1 - rows.0) + 1.0_f32;
    let bottom = rows.1 + reach;

    let mut raw = (*pl0).clone();
    let mut paras = raw.paragraphs.to_vec();
    let w_idx = paras.iter().position(|p| !p.is_shaped()).expect("waiting record");
    let mut y = bottom;
    let mut line_off = w_idx as u32;
    for p in &mut paras[w_idx..] {
        p.set_placement(y, 0.0, line_off);
        line_off += u32::from(p.lines);
        y += p.height;
    }
    raw.height = y;
    raw.paragraphs = Rc::new(paras);
    let pl = Rc::new(raw);
    assert!(pl.has_waiting_in_rows(rows.0 - reach, bottom));

    let (filled, _) = ts.fill_paragraphs(&pl, Duration::MAX, rows, reach).expect("must fill waiting row at exact bottom");
    assert!(filled.id() != pl.id());
    assert!(ts.fill_paragraphs(&filled, Duration::MAX, (-500.0, -400.0), 0.0).is_none());
}

#[test]
fn evict_doc_len_mismatch_stamps_evict_done() {
    let style = TextStyle::new(13.0, 400.0).mono().lh(18.0);
    let doc: String = (0..1_000).map(|i| format!("ascii evict row {i:04} payload text")).collect::<Vec<_>>().join("\n");
    let mut ts = local_text_system();
    let mut pl = expect_paragraphs(ts.layout_text_owned(&editor_input(&doc, style), true, 1.0, Some(640.0), Alignment::Start, None));
    let _ = ts.fill_paragraphs_in_place(&mut pl, Duration::MAX, (0.0, f32::INFINITY), f32::INFINITY);
    let keep_rows = (16_000.0, 16_200.0);
    assert!(ParagraphLayout::has_evictable_offscreen(&pl, keep_rows, &[]));

    let evicted = ts.evict_offscreen_paragraphs_in_place(&mut pl, "short", keep_rows, &[], Duration::MAX);
    assert!(!evicted, "doc_len mismatch must decline eviction");
    assert!(
        !ParagraphLayout::has_evictable_offscreen(&pl, keep_rows, &[]),
        "doc_len mismatch must stamp EVICT_DONE so has_evictable_offscreen stops returning true",
    );
}
