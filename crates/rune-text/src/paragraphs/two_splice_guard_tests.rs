//! Regression tests for narrow wrap-cache retained-byte verification and cross-boundary
//! oversized waiting-run splitting (`#9177`).

use std::rc::Rc;

use super::two_splice_tests::{
    assert_bit_exact, build_doc, build_doc_sep, cold_settled, editor_style, finish_fill,
    layout_doc, local_ts, note_two, splice_str,
};
use super::*;

#[test]
fn unreported_mutation_in_same_packed_record_invalidates_full_wrap_cache_record() {
    let style = editor_style();
    let mw = 320.0f32;
    let needle = "alpha beta gamma delta epsilon zeta eta";
    let repl = "alpha_beta_gamma_delta_epsilon_zeta_eta";
    assert_eq!(needle.len(), repl.len());

    // Blank lines at 8, 500, and 505 create two 4-row packed fixed-wrap waiting runs
    // (lines 4..8 and 501..505) with > 512 cached rows remaining after both runs.
    let (doc0, ranges) = build_doc_sep(1_100, "\n", |i| {
        if i == 8 || i == 500 || i == 505 {
            String::new()
        } else {
            format!(
                "row {i:04} alpha beta gamma delta epsilon zeta eta theta iota word word word end"
            )
        }
    });

    // (label, row1, rem1, ins1, row2, tamper_row, expect_narrow, model)
    let cases = [
        (
            "clean-two-packed",
            5usize,
            0usize,
            "XYZ",
            502usize,
            None,
            true,
            91_7750u64,
        ),
        (
            "step1-suffix-tamper",
            5,
            1,
            "Q",
            1_099,
            Some(6usize),
            false,
            91_7751,
        ),
        (
            "step1-prefix-tamper",
            6,
            1,
            "Q",
            1_099,
            Some(4usize),
            false,
            91_7752,
        ),
        (
            "step2-suffix-tamper-shifted",
            5,
            0,
            "XYZ",
            502,
            Some(503usize),
            false,
            91_7753,
        ),
        (
            "step2-prefix-tamper-shifted",
            5,
            0,
            "XYZ",
            503,
            Some(501usize),
            false,
            91_7754,
        ),
    ];

    for (label, row1, rem1, ins1, row2, tamper_row, expect_narrow, model) in cases {
        let mut ts = local_ts();
        let h0 = keying::fx_hash_bytes(doc0.as_bytes());
        ParagraphLayout::note_edit_hint(doc0.as_ptr().addr(), doc0.len(), model, 1, h0, None);
        let pl0 = layout_doc(&mut ts, &doc0, style, mw, None, label);
        let r1 = pl0
            .partition_point_start_byte_le(ranges[row1].0)
            .saturating_sub(1);
        assert!(
            !pl0.paragraphs[r1].is_shaped() && pl0.paragraphs[r1].is_run(),
            "{label}: row {row1} must sit in a 4-row packed waiting record"
        );
        let held = Rc::clone(&pl0);

        let at1 = ranges[row1].0 + 9;
        let doc1 = splice_str(&doc0, at1, at1 + rem1, ins1);
        let h1 = keying::fx_hash_bytes(doc1.as_bytes());
        let delta1 = ins1.len() as isize - rem1 as isize;
        let at2 = (ranges[row2].0 + 9).checked_add_signed(delta1).unwrap();
        let mut doc2 = splice_str(&doc1, at2, at2 + 1, "Q");
        if let Some(tr) = tamper_row {
            let shift = if tr > row1 { delta1 } else { 0 };
            let t_pos = (ranges[tr].0 + 9).checked_add_signed(shift).unwrap();
            assert_eq!(&doc2[t_pos..t_pos + needle.len()], needle);
            doc2.replace_range(t_pos..t_pos + needle.len(), repl);
        }
        let h2 = keying::fx_hash_bytes(doc2.as_bytes());
        note_two(
            &doc2,
            model,
            (1, 2, h0, h1, at1 as u32, rem1 as u32, ins1.len() as u32),
            (2, 3, h1, h2, at2 as u32, 1, 1),
        );

        let _ = splice::take_two_splice_hits();
        let _ = lazy::take_row_chunk_allocs();
        let pl1 = layout_doc(&mut ts, &doc2, style, mw, Some(pl0), label);
        let allocs = lazy::take_row_chunk_allocs();
        assert_eq!(
            splice::take_two_splice_hits(),
            1,
            "{label}: must hit dual splice"
        );
        if expect_narrow {
            assert_eq!(
                allocs, 2,
                "{label}: clean dual edit in two packed records must allocate 2 CoW RowChunks"
            );
        } else {
            assert!(
                allocs > 10,
                "{label}: unreported mutation must fall back to full-record invalidation (got {allocs})"
            );
        }

        // Held layout stays bit-exact with fresh doc0.
        let mut held_ts = local_ts();
        let held_settled = finish_fill(&mut held_ts, held);
        assert_bit_exact(
            &held_settled,
            &cold_settled(&doc0, style, mw, label),
            &format!("{label}-held"),
        );

        // Updated layout stays bit-exact at base, narrowed, and widened widths (no stale wrap rows).
        for (tag, w) in [("base", mw), ("narrow", 220.0), ("wide", 480.0)] {
            let resized = if (w - mw).abs() < f32::EPSILON {
                Rc::clone(&pl1)
            } else {
                layout_doc(&mut ts, &doc2, style, w, Some(Rc::clone(&pl1)), tag)
            };
            let settled = finish_fill(&mut ts, resized);
            assert_bit_exact(
                &settled,
                &cold_settled(&doc2, style, w, tag),
                &format!("{label}-{tag}"),
            );
        }
    }
}

#[test]
fn edits_crossing_two_adjacent_oversized_waiting_runs_stay_on_splice_path() {
    let style = editor_style();
    let cap = splice::CLASSIFIED_SPLICE_MAX_NEWLINES as u32;
    let (doc0, ranges) = build_doc(1_100, |i| {
        format!("0 words here. words here. words here. words here. words here. {i:04}")
    });

    for (label, mw, dual, model) in [
        ("unwrapped-dual", 660.0f32, true, 91_7760u64),
        ("fixed-wrap-dual", 320.0f32, true, 91_7761u64),
        ("unwrapped-single", 660.0f32, false, 91_7762u64),
        ("fixed-wrap-single", 320.0f32, false, 91_7763u64),
    ] {
        let mut ts = local_ts();
        let h0 = keying::fx_hash_bytes(doc0.as_bytes());
        ParagraphLayout::note_edit_hint(doc0.as_ptr().addr(), doc0.len(), model, 1, h0, None);
        let pl0 = layout_doc(&mut ts, &doc0, style, mw, None, label);
        let k = (0..pl0.paragraphs.len().saturating_sub(1))
            .find(|&i| {
                let (a, b) = (&pl0.paragraphs[i], &pl0.paragraphs[i + 1]);
                !a.is_shaped()
                    && a.is_run()
                    && a.lines > cap
                    && !b.is_shaped()
                    && b.is_run()
                    && b.lines > cap
            })
            .expect("expected two adjacent oversized waiting runs");
        let left_end = pl0.paragraph(k).unwrap().end_byte();
        let right_start = pl0.paragraph(k + 1).unwrap().start_byte();
        assert_eq!(right_start, left_end + 1);

        let at1 = left_end - 4;
        let end1 = right_start + 4;
        let rem1 = end1 - at1;
        let ins1 = "_JOIN_";
        let doc1 = splice_str(&doc0, at1, end1, ins1);
        let h1 = keying::fx_hash_bytes(doc1.as_bytes());
        let delta1 = ins1.len() as isize - rem1 as isize;

        let final_doc = if dual {
            let at2 = (ranges[1_099].0 + 4).checked_add_signed(delta1).unwrap();
            let doc2 = splice_str(&doc1, at2, at2, "Z");
            let h2 = keying::fx_hash_bytes(doc2.as_bytes());
            note_two(
                &doc2,
                model,
                (1, 2, h0, h1, at1 as u32, rem1 as u32, ins1.len() as u32),
                (2, 3, h1, h2, at2 as u32, 0, 1),
            );
            doc2
        } else {
            ParagraphLayout::note_edit_hint(
                doc1.as_ptr().addr(),
                doc1.len(),
                model,
                2,
                h1,
                Some((1, 2, h0, h1, at1 as u32, rem1 as u32, ins1.len() as u32)),
            );
            doc1
        };

        let _ = splice::take_two_splice_hits();
        let _ = layout::take_staged_found_stats();
        let pl1 = layout_doc(&mut ts, &final_doc, style, mw, Some(pl0), label);
        assert_eq!(
            splice::take_two_splice_hits(),
            usize::from(dual),
            "{label}: unexpected dual-splice hit count"
        );
        assert_eq!(
            layout::take_staged_found_stats().0,
            0,
            "{label}: cross-boundary edit must not fall back to staging"
        );
        assert!(
            pl1.waiting(),
            "{label}: untouched waiting runs must remain packed"
        );
        for (tag, w) in [("base", mw), ("narrow", 220.0), ("wide", 480.0)] {
            let resized = if (w - mw).abs() < f32::EPSILON {
                Rc::clone(&pl1)
            } else {
                layout_doc(&mut ts, &final_doc, style, w, Some(Rc::clone(&pl1)), tag)
            };
            let settled = finish_fill(&mut ts, resized);
            assert_bit_exact(
                &settled,
                &cold_settled(&final_doc, style, w, tag),
                &format!("{label}-{tag}"),
            );
        }
    }
}
