//! TLS scratch-pool lifecycle, epoch fencing, and parity tests for total-fit alignment.

#![forbid(unsafe_code)]

use std::cell::Cell;
use std::sync::Arc;

use rune_core::rest_hooks::{run_thread_rest_hooks, run_thread_trim_hooks};

use crate::fonts::blob::FontBlob;
use crate::fonts::collection::FontCollection;
use crate::fonts::locale::GenericFamily;

use super::super::super::analyze::LineBreakConfig;
use super::super::super::shaped::ShapedParagraph;
use super::super::super::spans::SpanInput;
use super::super::super::{AnalysisMode, BaseDirection, EngineScratch, FamilyStack};
use super::{
    FitLine, MAX_CELL_CAP, MAX_WORD_CAP, TOTAL_FIT_REST_EPOCH, TOTAL_FIT_SCRATCH, TRIM_CELL_CAP,
    TRIM_WORD_CAP, TotalFitConfig, TotalFitScratch, TotalFitScratchGuard, plan_total_fit_vec,
    release_total_fit_scratch, trim_total_fit_scratch,
};

const INTER_REG: &[u8] = include_bytes!("../../../../rune-text-fonts/assets/Inter-Regular.ttf");

fn scratch_caps(s: &TotalFitScratch) -> (usize, usize, usize) {
    (s.paragraph.capacity(), s.solve.word_capacity(), s.solve.cell_capacity())
}

fn pooled_caps() -> Option<(usize, usize, usize)> {
    TOTAL_FIT_SCRATCH
        .try_with(|c| c.try_borrow().ok()?.as_ref().map(scratch_caps))
        .ok()
        .flatten()
}

fn rest_epoch() -> u64 {
    TOTAL_FIT_REST_EPOCH.try_with(Cell::get).unwrap_or(0u64)
}

fn fill_scratch(s: &mut TotalFitScratch, words: usize) -> (usize, usize, usize) {
    s.paragraph.clear(4.0);
    for i in 0..words {
        s.paragraph.push_word(12.0, 2.0, 0);
        if i + 1 < words {
            s.paragraph.push_gap(4.0, 1);
        }
    }
    let opts = rune_justify::Options::default();
    let solved = rune_justify::solve_with_scratch(&s.paragraph, &[96.0], &opts, &mut s.solve);
    assert!(solved.is_ok());
    scratch_caps(s)
}

fn shape_text(text: &str) -> Arc<ShapedParagraph> {
    let mut collection = FontCollection::new();
    collection.register_fonts(FontBlob::from_static(INTER_REG), None);
    let inter_id = collection.family_id("Inter").expect("Inter registered");
    collection.set_generic_families(GenericFamily::SansSerif, [inter_id]);
    let span = SpanInput::plain(FamilyStack::from_slice(&[inter_id]), 14.0);
    let mut scratch = EngineScratch::new();
    scratch.shape_paragraph(
        text,
        &span,
        &[],
        &[],
        &[],
        BaseDirection::Ltr,
        AnalysisMode::default(),
        LineBreakConfig::default(),
        true,
        &collection,
    )
}

fn fit_bits(rows: &[((usize, usize), FitLine)]) -> Vec<(usize, usize, u32, u32)> {
    rows.iter()
        .map(|&((p, l), f)| (p, l, f.cap.to_bits(), f.width.to_bits()))
        .collect()
}

#[test]
fn warm_reuse_and_steady_state_cap() {
    release_total_fit_scratch();
    assert!(pooled_caps().is_none());

    let mut guard = TotalFitScratchGuard::checkout();
    let s = guard.scratch.as_mut().expect("checked out scratch");
    let peak = fill_scratch(s, 1500);
    assert!(peak.0 >= 1500 && peak.2 >= 6000);
    drop(guard);

    let parked = pooled_caps().expect("scratch parked on drop");
    assert!(parked.0 <= MAX_WORD_CAP && parked.1 <= MAX_WORD_CAP && parked.2 <= MAX_CELL_CAP);

    let mut warm_guard = TotalFitScratchGuard::checkout();
    assert!(pooled_caps().is_none(), "checkout takes ownership via Option::take");
    let ws = warm_guard.scratch.as_mut().expect("warm scratch");
    assert!(ws.paragraph.is_empty());
    assert_eq!(scratch_caps(ws), parked);
    drop(warm_guard);

    assert_eq!(pooled_caps(), Some(parked));
    release_total_fit_scratch();
}

#[test]
fn trim_shrinks_and_rest_drops_via_hooks() {
    release_total_fit_scratch();
    let mut guard = TotalFitScratchGuard::checkout();
    let before = fill_scratch(guard.scratch.as_mut().expect("scratch"), 400);
    assert!(before.0 > TRIM_WORD_CAP && before.2 > TRIM_CELL_CAP);
    drop(guard);

    let e0 = rest_epoch();
    run_thread_trim_hooks();
    assert_ne!(rest_epoch(), e0);
    let trimmed = pooled_caps().expect("trimmed scratch stays parked");
    assert!(trimmed.0 <= TRIM_WORD_CAP && trimmed.1 <= TRIM_WORD_CAP && trimmed.2 <= TRIM_CELL_CAP);

    let e1 = rest_epoch();
    run_thread_rest_hooks();
    assert_ne!(rest_epoch(), e1);
    assert!(pooled_caps().is_none());
}

#[test]
fn stale_epoch_discard_both_drop_orders_and_inflight_trim() {
    for (words_a, words_b, drop_a_first) in [
        (400usize, 16usize, true),
        (400usize, 16usize, false),
        (16usize, 400usize, true),
        (16usize, 400usize, false),
    ] {
        release_total_fit_scratch();
        let mut a = TotalFitScratchGuard::checkout();
        let cap_a = fill_scratch(a.scratch.as_mut().expect("a"), words_a);
        release_total_fit_scratch();
        let mut b = TotalFitScratchGuard::checkout();
        let cap_b = fill_scratch(b.scratch.as_mut().expect("b"), words_b);
        assert_ne!(cap_a, cap_b);
        assert!(cap_a.0 <= MAX_WORD_CAP && cap_a.2 <= MAX_CELL_CAP);
        assert!(cap_b.0 <= MAX_WORD_CAP && cap_b.2 <= MAX_CELL_CAP);

        if drop_a_first {
            drop(a);
            assert!(pooled_caps().is_none(), "stale A discarded before B drops");
            drop(b);
            assert_eq!(pooled_caps(), Some(cap_b), "fresh B parked");
        } else {
            drop(b);
            assert_eq!(pooled_caps(), Some(cap_b), "fresh B parked");
            drop(a);
            assert_eq!(pooled_caps(), Some(cap_b), "stale A does not replace B");
        }
    }

    release_total_fit_scratch();
    let mut inflight = TotalFitScratchGuard::checkout();
    let cap = fill_scratch(inflight.scratch.as_mut().expect("inflight"), 300);
    assert!(cap.0 >= 300);
    trim_total_fit_scratch();
    drop(inflight);
    assert!(pooled_caps().is_none(), "in-flight checkout discarded after trim");
}

#[test]
fn reentrancy_and_outer_borrow_contention() {
    release_total_fit_scratch();
    let mut outer = TotalFitScratchGuard::checkout();
    let cap_outer = fill_scratch(outer.scratch.as_mut().expect("outer"), 400);
    let mut inner = TotalFitScratchGuard::checkout();
    let cap_inner = fill_scratch(inner.scratch.as_mut().expect("inner"), 16);
    assert_ne!(cap_outer, cap_inner);
    drop(inner);
    assert_eq!(pooled_caps(), Some(cap_inner));
    drop(outer);
    assert_eq!(pooled_caps(), Some(cap_inner), "occupied slot is preserved");

    release_total_fit_scratch();
    TOTAL_FIT_SCRATCH.with(|cell| {
        let held = cell.borrow_mut();
        let mut contended = TotalFitScratchGuard::checkout();
        let cap = fill_scratch(contended.scratch.as_mut().expect("contended"), 32);
        assert!(cap.0 >= 32);
        drop(contended);
        drop(held);
    });
    assert!(pooled_caps().is_none());
}

#[cfg(panic = "unwind")]
#[test]
fn unwind_discards_checked_out_scratch() {
    release_total_fit_scratch();
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut guard = TotalFitScratchGuard::checkout();
        let cap = fill_scratch(guard.scratch.as_mut().expect("guard"), 300);
        assert!(cap.0 >= 300);
        panic!("simulated unwind");
    }));
    assert!(caught.is_err());
    assert!(pooled_caps().is_none());
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn threads_keep_distinct_scratch_slots() {
    release_total_fit_scratch();
    let mut main_guard = TotalFitScratchGuard::checkout();
    let main_cap = fill_scratch(main_guard.scratch.as_mut().expect("main"), 400);
    drop(main_guard);
    assert_eq!(pooled_caps(), Some(main_cap));

    let handle = std::thread::spawn(|| {
        assert!(pooled_caps().is_none());
        let mut worker = TotalFitScratchGuard::checkout();
        let wcap = fill_scratch(worker.scratch.as_mut().expect("worker"), 16);
        drop(worker);
        assert_eq!(pooled_caps(), Some(wcap));
        release_total_fit_scratch();
        assert!(pooled_caps().is_none());
    });
    handle.join().expect("worker joined");
    assert_eq!(pooled_caps(), Some(main_cap));
    release_total_fit_scratch();
}

#[test]
fn plan_total_fit_vec_reuses_scratch_across_hard_breaks_and_rest() {
    let text = "Alpha beta gamma delta epsilon zeta eta theta.\n\nShort second line   \nThird paragraph with several measured words for wrapping across lines.";
    let shaped = shape_text(text);
    let cfg = TotalFitConfig::default_with(0.0, &[]);

    release_total_fit_scratch();
    let cold = plan_total_fit_vec(&shaped, text, &cfg, |p, first| {
        if p == 2 && !first { Some(140.0) } else { Some(180.0) }
    });
    let after_cold = pooled_caps().expect("pooled after first plan");
    let warm = plan_total_fit_vec(&shaped, text, &cfg, |p, first| {
        if p == 2 && !first { Some(140.0) } else { Some(180.0) }
    });
    assert_eq!(fit_bits(&cold), fit_bits(&warm));
    assert_eq!(pooled_caps(), Some(after_cold));

    let nested = plan_total_fit_vec(&shaped, text, &cfg, |p, first| {
        if p == 0 && first {
            let inner = plan_total_fit_vec(&shaped, text, &cfg, |_, _| Some(180.0));
            assert!(!inner.is_empty());
            release_total_fit_scratch();
        }
        if p == 2 && !first { Some(140.0) } else { Some(180.0) }
    });
    assert_eq!(fit_bits(&cold), fit_bits(&nested));
    assert!(pooled_caps().is_none(), "rest during callback discards returning guard");
}
