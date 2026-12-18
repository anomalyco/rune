//! Additional regression coverage for lazy width-change re-deferral (`#7351`).

#![forbid(unsafe_code)]

use std::rc::Rc;
use std::time::Duration;

use crate::Affinity;

use super::rebreak_defer_tests::{
    assert_bb_eq, build_doc, editor_input, expect_pl, glyph_bits, local_text_system,
    settle_in_place,
};
use super::*;

fn assert_settled_parity(a: &ParagraphLayout, b: &ParagraphLayout, rows: &[usize], label: &str) {
    assert_eq!(a.paragraphs.len(), b.paragraphs.len(), "{label}: len");
    assert_eq!(
        a.total_visual_lines(),
        b.total_visual_lines(),
        "{label}: lines"
    );
    assert_eq!(a.height.to_bits(), b.height.to_bits(), "{label}: height");
    assert_eq!(a.width.to_bits(), b.width.to_bits(), "{label}: width");
    assert_eq!(
        a.full_width.to_bits(),
        b.full_width.to_bits(),
        "{label}: full_width"
    );
    for &idx in rows {
        let pa = a.paragraph(idx).expect("a row");
        let pb = b.paragraph(idx).expect("b row");
        assert_eq!(
            (pa.start, pa.end),
            (pb.start, pb.end),
            "{label}: r{idx} range"
        );
        assert_eq!(pa.flow(), pb.flow(), "{label}: r{idx} flow");
        assert_eq!(pa.y.to_bits(), pb.y.to_bits(), "{label}: r{idx} y");
        assert_eq!(
            pa.height.to_bits(),
            pb.height.to_bits(),
            "{label}: r{idx} h"
        );
        assert_eq!(
            glyph_bits(&pa.layout),
            glyph_bits(&pb.layout),
            "{label}: r{idx} glyphs"
        );
    }
}

#[test]
fn resize_then_edit_then_full_fill_and_scroll_anchor_parity() {
    const N: usize = 2_200;
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let (doc0, ranges) = build_doc(N, "\n", |i| {
        format!("row {i:04} amber lantern orchard quiet harbor breeze")
    });
    let model = 73_510_200u64;
    let h0 = keying::fx_hash_bytes(doc0.as_bytes());
    let mut ts = local_text_system();
    ParagraphLayout::note_edit_hint(doc0.as_ptr().addr(), doc0.len(), model, 1, h0, None);
    let mut pl0 = expect_pl(
        ts.layout_text_owned(
            &editor_input(&doc0, &[], style),
            true,
            1.0,
            Some(760.0),
            Alignment::Start,
            None,
        ),
        "init",
    );
    settle_in_place(&mut ts, &mut pl0, "init");

    // Resize 760 -> 260 defers interior rows and preserves scroll anchor before/after fill.
    let pl_rz = expect_pl(
        ts.layout_text_owned(
            &editor_input(&doc0, &[], style),
            true,
            1.0,
            Some(260.0),
            Alignment::Start,
            Some(TextLayout::Paragraphs(pl0)),
        ),
        "resize",
    );
    assert!(pl_rz.waiting());
    let anchor = ranges[1_000].0;
    let anchor_y_before = TextFlow::Paragraphs(&pl_rz)
        .line_bounds(anchor, Affinity::Downstream)
        .0;
    let anchor_caret_before = TextFlow::Paragraphs(&pl_rz).caret(anchor, Affinity::Downstream, 2.0);

    let mut cold_ts = local_text_system();
    let mut cold_rz = expect_pl(
        cold_ts.layout_text(
            &editor_input(&doc0, &[], style),
            true,
            1.0,
            Some(260.0),
            Alignment::Start,
            None,
        ),
        "cold-rz",
    );
    settle_in_place(&mut cold_ts, &mut cold_rz, "cold-rz");
    assert_eq!(
        anchor_y_before.to_bits(),
        TextFlow::Paragraphs(&cold_rz)
            .line_bounds(anchor, Affinity::Downstream)
            .0
            .to_bits()
    );

    let mut scroll_pl = Rc::clone(&pl_rz);
    let moved = ts.fill_paragraphs_in_place(
        &mut scroll_pl,
        Duration::MAX,
        (anchor_y_before, anchor_y_before + 200.0),
        0.0,
    );
    assert_ne!(
        moved,
        Some(true),
        "visible fill must not drift scroll anchor"
    );
    assert_eq!(
        TextFlow::Paragraphs(&scroll_pl)
            .line_bounds(anchor, Affinity::Downstream)
            .0
            .to_bits(),
        anchor_y_before.to_bits()
    );
    assert_bb_eq(
        TextFlow::Paragraphs(&scroll_pl).caret(anchor, Affinity::Downstream, 2.0),
        anchor_caret_before,
        true,
        0.0,
        "scroll-caret",
    );
    drop(scroll_pl);

    // Edit a deferred interior row (row 500) after resize, then full-fill and compare against cold.
    let edit_at = ranges[500].0;
    assert!(!pl_rz.piece_at(edit_at).shaped);
    let mut doc1 = doc0.clone();
    let ins = "EDITED ";
    doc1.insert_str(edit_at, ins);
    let h1 = keying::fx_hash_bytes(doc1.as_bytes());
    ParagraphLayout::note_edit_hint(
        doc1.as_ptr().addr(),
        doc1.len(),
        model,
        2,
        h1,
        Some((1, 2, h0, h1, edit_at as u32, 0, ins.len() as u32)),
    );
    let mut pl_ed = expect_pl(
        ts.layout_text_owned(
            &editor_input(&doc1, &[], style),
            true,
            1.0,
            Some(260.0),
            Alignment::Start,
            Some(TextLayout::Paragraphs(pl_rz)),
        ),
        "edit-after-rz",
    );
    settle_in_place(&mut ts, &mut pl_ed, "edit-after-rz");
    let mut cold_ed = expect_pl(
        cold_ts.layout_text(
            &editor_input(&doc1, &[], style),
            true,
            1.0,
            Some(260.0),
            Alignment::Start,
            None,
        ),
        "cold-ed",
    );
    settle_in_place(&mut cold_ts, &mut cold_ed, "cold-ed");
    assert_settled_parity(&pl_ed, &cold_ed, &[0, 1, 500, 1_000, N - 1], "rz-edit");
    keying::clear_edit_hints();
}

#[test]
fn non_finite_and_negative_widths_stay_settled_and_match_cold() {
    const N: usize = 2_200;
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let (doc, _) = build_doc(N, "\n", |i| format!("guard {i:04} amber lantern orchard"));
    let spec = editor_input(&doc, &[], style);

    for (label, bad_w) in [
        ("nan", f32::NAN),
        ("neg", -100.0_f32),
        ("inf", f32::INFINITY),
    ] {
        let mut ts = local_text_system();
        let mut p0 = expect_pl(
            ts.layout_text_owned(&spec, true, 1.0, Some(760.0), Alignment::Start, None),
            label,
        );
        settle_in_place(&mut ts, &mut p0, label);
        let p1 = expect_pl(
            ts.layout_text_owned(
                &spec,
                true,
                1.0,
                Some(bad_w),
                Alignment::Start,
                Some(TextLayout::Paragraphs(p0)),
            ),
            label,
        );
        assert!(
            !p1.waiting() && p1.paragraphs.len() == N,
            "{label}: width={bad_w} must stay settled"
        );
        let mut cold_ts = local_text_system();
        let mut cold = expect_pl(
            cold_ts.layout_text(&spec, true, 1.0, Some(bad_w), Alignment::Start, None),
            label,
        );
        settle_in_place(&mut cold_ts, &mut cold, label);
        assert_eq!(
            p1.total_visual_lines(),
            cold.total_visual_lines(),
            "{label}: lines"
        );
        assert_eq!(
            p1.height.is_nan(),
            cold.height.is_nan(),
            "{label}: height nan"
        );
        if !p1.height.is_nan() {
            assert_eq!(
                p1.height.to_bits(),
                cold.height.to_bits(),
                "{label}: height"
            );
        }
    }
}

#[test]
fn mixed_unicode_including_latin1_only_row_matches_cold() {
    const N: usize = 2_200;
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let (doc, ranges) = build_doc(N, "\n", |i| match i {
        400 => "café".to_owned(),
        401 => "café résumé naïve über Straße éclair protégé".to_owned(),
        800 => "日本語テスト文字列".to_owned(),
        1_200 => "emoji launch 🚀✨".to_owned(),
        _ => format!("plain {i:04} amber lantern orchard quiet harbor"),
    });
    let spec = editor_input(&doc, &[], style);
    let mut ts = local_text_system();
    let mut pl0 = expect_pl(
        ts.layout_text_owned(&spec, true, 1.0, Some(760.0), Alignment::Start, None),
        "uni-init",
    );
    settle_in_place(&mut ts, &mut pl0, "uni-init");
    let mut pl1 = expect_pl(
        ts.layout_text_owned(
            &spec,
            true,
            1.0,
            Some(260.0),
            Alignment::Start,
            Some(TextLayout::Paragraphs(pl0)),
        ),
        "uni-rz",
    );
    assert!(pl1.waiting());
    assert!(!pl1.piece_at(ranges[200].0).shaped);
    assert!(pl1.piece_at(ranges[800].0).shaped);
    assert!(pl1.piece_at(ranges[1_200].0).shaped);

    let mut cold_ts = local_text_system();
    let mut cold = expect_pl(
        cold_ts.layout_text(&spec, true, 1.0, Some(260.0), Alignment::Start, None),
        "uni-cold",
    );
    settle_in_place(&mut cold_ts, &mut cold, "uni-cold");
    assert_eq!(pl1.height.to_bits(), cold.height.to_bits());
    for at in [ranges[400].0, ranges[401].0, ranges[800].0, ranges[1_200].0] {
        assert_bb_eq(
            TextFlow::Paragraphs(&pl1).caret(at, Affinity::Downstream, 2.0),
            TextFlow::Paragraphs(&cold).caret(at, Affinity::Downstream, 2.0),
            true,
            1e-3,
            "uni-pre-fill-caret",
        );
    }
    settle_in_place(&mut ts, &mut pl1, "uni-drain");
    assert_settled_parity(&pl1, &cold, &[0, 200, 400, 401, 800, 1_200, N - 1], "uni");
}

#[test]
fn hebrew_digits_short_english_keeps_rtl_alignment_before_fill() {
    const N: usize = 2_200;
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let (doc, ranges) = build_doc(N, "\n", |i| match i {
        500 => "שלום עולם".to_owned(),
        501 => "1234567890".to_owned(),
        502 => "9876543210".to_owned(),
        503 => "ok".to_owned(),
        504 => "hi".to_owned(),
        _ => format!("row {i:04} amber lantern orchard"),
    });
    let spec = editor_input(&doc, &[], style);
    let (heb, dig1, dig2, eng1, eng2) = (
        ranges[500].0,
        ranges[501].0,
        ranges[502].0,
        ranges[503].0,
        ranges[504].0,
    );

    for (mw, align) in [
        (500.0_f32, Alignment::Start),
        (500.0_f32, Alignment::Center),
        (500.0_f32, Alignment::Right),
        (260.0_f32, Alignment::Start),
    ] {
        let label = format!("rtl-{mw}-{align:?}");
        let mut ts = local_text_system();
        let mut pl0 = expect_pl(
            ts.layout_text_owned(&spec, true, 1.0, Some(760.0), align, None),
            &label,
        );
        settle_in_place(&mut ts, &mut pl0, &label);
        let mut pl1 = expect_pl(
            ts.layout_text_owned(
                &spec,
                true,
                1.0,
                Some(mw),
                align,
                Some(TextLayout::Paragraphs(pl0)),
            ),
            &label,
        );
        assert!(pl1.waiting(), "{label}: expected deferred resize");
        assert_eq!(pl1.piece_at(heb).flow, Flow::Rtl, "{label}: hebrew flow");
        assert_eq!(
            pl1.piece_at(dig1).flow,
            Flow::Rtl,
            "{label}: dig1 pre-fill RTL"
        );
        assert_eq!(
            pl1.piece_at(dig2).flow,
            Flow::Rtl,
            "{label}: dig2 pre-fill RTL"
        );
        assert_eq!(
            pl1.piece_at(eng1).flow,
            Flow::Ltr,
            "{label}: eng1 pre-fill LTR"
        );
        assert_eq!(
            pl1.piece_at(eng2).flow,
            Flow::Ltr,
            "{label}: eng2 pre-fill LTR"
        );

        let mut cold_ts = local_text_system();
        let mut cold = expect_pl(
            cold_ts.layout_text(&spec, true, 1.0, Some(mw), align, None),
            &label,
        );
        settle_in_place(&mut cold_ts, &mut cold, &label);
        let (wf, cf) = (TextFlow::Paragraphs(&pl1), TextFlow::Paragraphs(&cold));
        for at in [heb, dig1, dig2, eng1, eng2] {
            assert_bb_eq(
                wf.caret(at, Affinity::Downstream, 2.0),
                cf.caret(at, Affinity::Downstream, 2.0),
                true,
                1e-3,
                &format!("{label}: pre-fill caret {at}"),
            );
        }
        settle_in_place(&mut ts, &mut pl1, &label);
        assert_settled_parity(&pl1, &cold, &[500, 501, 502, 503, 504], &label);
    }
}

fn detach_sole_owned(ts: &mut TextSystem, pl: &Rc<ParagraphLayout>, label: &str) {
    // Use `remove_for_inplace` rather than `paragraphs.clear()` so the memory-gauge tracker does
    // not attach a detached `Weak` to `pl.paragraphs` while the caller still holds `pl`.
    assert_eq!(ts.paragraphs.len(), 1, "{label}: expected sole cache entry");
    let key = *ts.paragraphs.keys().next().expect("sole cache key");
    let removed = ts
        .paragraphs
        .remove_for_inplace(&key)
        .expect("cached entry");
    assert!(
        Rc::ptr_eq(&removed.value, pl),
        "{label}: cached entry must match layout"
    );
    drop(removed);
    ts.last_paragraphs = None;
    ts.flush_retired_paragraphs();
    assert_eq!(
        (
            Rc::strong_count(pl),
            Rc::weak_count(pl),
            Rc::strong_count(&pl.paragraphs),
            Rc::weak_count(&pl.paragraphs),
        ),
        (1, 0, 1, 0),
        "{label}: layout and paragraph vec must be uniquely owned with zero weak refs"
    );
}

#[test]
fn owned_rebreak_preserves_shaped_hint_at_threshold_and_when_partially_waiting() {
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let min = layout::DEFER_SHAPED_REBREAK_MIN;

    // 1. Exact threshold (min - 1 stays settled; min defers and matches borrowed parity).
    for (n, expect_defer) in [(min - 1, false), (min, true)] {
        let label = format!("owned-n={n}");
        let (doc, _) = build_doc(n, "\n", |i| format!("row {i:04} amber lantern orchard"));
        let spec = editor_input(&doc, &[], style);

        let mut ts_own = local_text_system();
        let mut p0 = expect_pl(
            ts_own.layout_text_owned(&spec, true, 1.0, Some(760.0), Alignment::Start, None),
            &label,
        );
        settle_in_place(&mut ts_own, &mut p0, &label);
        detach_sole_owned(&mut ts_own, &p0, &label);

        let _ = layout::take_shaped_rebreaks();
        let p1 = expect_pl(
            ts_own.layout_text_owned(
                &spec,
                true,
                1.0,
                Some(300.0),
                Alignment::Start,
                Some(TextLayout::Paragraphs(p0)),
            ),
            &label,
        );
        let rebreaks = layout::take_shaped_rebreaks();
        assert_eq!(p1.waiting(), expect_defer, "{label}: waiting");
        if expect_defer {
            assert!(
                rebreaks <= EAGER_START + EAGER_END,
                "{label}: rebreaks={rebreaks}"
            );
            assert!(
                ts_own.has_retired_paragraphs(),
                "{label}: owned transfer must retire old vec asynchronously"
            );
        } else {
            assert_eq!(p1.paragraphs.len(), n, "{label}: stays settled");
        }

        let mut ts_bor = local_text_system();
        let mut b0 = expect_pl(
            ts_bor.layout_text(&spec, true, 1.0, Some(760.0), Alignment::Start, None),
            &label,
        );
        settle_in_place(&mut ts_bor, &mut b0, &label);
        let _snap = Rc::clone(&b0);
        let b1 = expect_pl(
            ts_bor.layout_text(
                &spec,
                true,
                1.0,
                Some(300.0),
                Alignment::Start,
                Some(&TextLayout::Paragraphs(b0)),
            ),
            &label,
        );
        assert_eq!(
            p1.waiting(),
            b1.waiting(),
            "{label}: owned/borrowed waiting parity"
        );
        assert_eq!(
            p1.paragraphs.len(),
            b1.paragraphs.len(),
            "{label}: owned/borrowed record count parity"
        );
        assert_eq!(
            p1.height.to_bits(),
            b1.height.to_bits(),
            "{label}: height parity"
        );
        assert_eq!(
            p1.total_visual_lines(),
            b1.total_visual_lines(),
            "{label}: line parity"
        );
        ts_own.flush_retired_paragraphs();
    }

    // 2. Owned partially-waiting layout with old_len >= min but shaped_record_hint() < min
    //    must preserve the shaped hint rather than conflating it with old_len.
    let (doc_w, ranges_w) = build_doc(3_000, "\n", |i| {
        if i % 2 == 0 {
            format!("note {i:04} alpha beta")
        } else {
            String::new()
        }
    });
    let mid_byte = ranges_w[1_000].0;
    let spec_w = editor_input(&doc_w, &[], style);
    let mut ts_w = local_text_system();
    let mut w0 = expect_pl(
        ts_w.layout_text_owned(&spec_w, true, 1.0, Some(760.0), Alignment::Start, None),
        "partial-init",
    );
    ts_w.prepare_byte(&mut w0, mid_byte);
    assert!(w0.piece_at(mid_byte).shaped);
    assert!(w0.paragraphs.len() >= min);
    assert!(w0.shaped_record_hint() < min);
    let waiting_before = w0.paragraphs.iter().filter(|p| !p.is_shaped()).count();
    detach_sole_owned(&mut ts_w, &w0, "partial-300");
    let w1 = expect_pl(
        ts_w.layout_text_owned(
            &spec_w,
            true,
            1.0,
            Some(300.0),
            Alignment::Start,
            Some(TextLayout::Paragraphs(w0)),
        ),
        "partial-300",
    );
    assert!(w1.waiting());
    assert!(
        w1.piece_at(mid_byte).shaped,
        "shaped interior row must stay shaped when shaped_record_hint() < min"
    );
    assert_eq!(
        w1.paragraphs.iter().filter(|p| !p.is_shaped()).count(),
        waiting_before
    );
    assert_eq!(w1.paragraphs.len(), 3_000);
    ts_w.flush_retired_paragraphs();
}
