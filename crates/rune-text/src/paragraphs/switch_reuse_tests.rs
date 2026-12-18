//! Regression tests for reusing a cached settled other-width [`ParagraphLayout`] when switching
//! back to an unchanged document after resizing another document (`anomalyco/rune#9836`).

use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use crate::Affinity;
use crate::layout::cache::Entry;

use super::*;

const INTER: &[u8] = include_bytes!("../../../rune/assets/Inter-Regular.ttf");
const PLEX: &[u8] = include_bytes!("../../../rune/assets/IBMPlexMono-Regular.ttf");

fn local_text_system() -> TextSystem {
    TextSystem::new_local(&[INTER, PLEX], ("Inter", "IBM Plex Mono"))
}

fn editor_style() -> TextStyle {
    TextStyle::new(14.0, 400.0).lh(20.0)
}

fn make_spec<'a>(content: &'a str, style: TextStyle, redacted: bool) -> TextInput<'a> {
    TextInput {
        by_paragraph: true,
        dir: TextDir::Plaintext(Some(Flow::Ltr)),
        redacted,
        ..TextInput::plain(content, &[], style)
    }
}

fn build_eager_doc(prefix: char, rows: usize) -> (String, Vec<(usize, usize)>) {
    // Include U+0101 (outside Latin-1) so every row shapes eagerly without waiting runs, using
    // only the bundled Inter font for deterministic cross-platform results.
    let mut doc = String::new();
    let mut ranges = Vec::with_capacity(rows);
    for i in 0..rows {
        let start = doc.len();
        doc.push_str(&format!(
            "{prefix}{i:05} caf\u{00E9}\u{0101} lantern orchard bright maple river stone finite"
        ));
        let end = doc.len();
        ranges.push((start, end));
        doc.push('\n');
    }
    (doc, ranges)
}

fn expect_paragraphs(tl: TextLayout) -> Rc<ParagraphLayout> {
    let TextLayout::Paragraphs(pl) = tl else {
        panic!("expected TextLayout::Paragraphs");
    };
    pl
}

fn glyph_bits(l: &BrokenParagraph) -> Vec<u32> {
    let mut out = Vec::new();
    for line in l.lines() {
        for item in line.items() {
            if let PositionedItem::GlyphRun(run) = item {
                out.extend(
                    run.positioned_glyphs()
                        .flat_map(|g| [g.id, g.x.to_bits(), g.y.to_bits()]),
                );
            }
        }
    }
    out
}

fn sample_offsets(ranges: &[(usize, usize)]) -> Vec<usize> {
    let mut out = Vec::new();
    for &idx in &[0, 1, 12, ranges.len() / 2, ranges.len() - 1] {
        if let Some(&(s, e)) = ranges.get(idx) {
            out.push(s);
            if s + 1 < e {
                out.push(s + 1);
            }
            if s + 6 < e {
                out.push(s + 6);
            }
            out.push(e);
        }
    }
    out
}

fn assert_full_parity(
    actual: &ParagraphLayout,
    expected: &ParagraphLayout,
    samples: &[usize],
    label: &str,
) {
    assert_eq!(actual.paragraphs.len(), expected.paragraphs.len(), "{label}: paragraph count");
    assert_eq!(actual.height.to_bits(), expected.height.to_bits(), "{label}: height");
    assert_eq!(actual.width.to_bits(), expected.width.to_bits(), "{label}: width");
    assert_eq!(actual.full_width.to_bits(), expected.full_width.to_bits(), "{label}: full_width");
    for (i, (a, b)) in actual.resolved_paragraphs().zip(expected.resolved_paragraphs()).enumerate() {
        assert_eq!((a.start, a.end), (b.start, b.end), "{label}: para {i} range");
        assert_eq!(a.y.to_bits(), b.y.to_bits(), "{label}: para {i} y");
        assert_eq!(a.y_frac.to_bits(), b.y_frac.to_bits(), "{label}: para {i} y_frac");
        assert_eq!(a.height.to_bits(), b.height.to_bits(), "{label}: para {i} height");
        assert_eq!(a.widths[0].to_bits(), b.widths[0].to_bits(), "{label}: para {i} width");
        assert_eq!(a.widths[1].to_bits(), b.widths[1].to_bits(), "{label}: para {i} full_width");
        assert_eq!(a.line_offset, b.line_offset, "{label}: para {i} line_offset");
        assert_eq!(a.flow(), b.flow(), "{label}: para {i} flow");
        assert_eq!(a.key, b.key, "{label}: para {i} key");
        assert_eq!(a.raw.is_base_clean(), b.raw.is_base_clean(), "{label}: para {i} base_clean");
        assert_eq!(glyph_bits(&a.layout), glyph_bits(&b.layout), "{label}: para {i} glyphs");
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
            assert_eq!(
                fa.visual_line(at, side),
                fe.visual_line(at, side),
                "{label}: visual_line at {at} ({side:?})",
            );
            let ha = fa.hit(ca.x0 + 1.0, (ca.y0 + ca.y1) * 0.5);
            let he = fe.hit(ce.x0 + 1.0, (ce.y0 + ce.y1) * 0.5);
            assert_eq!(
                (ha.index, ha.side, ha.before),
                (he.index, he.side, he.before),
                "{label}: hit at {at} ({side:?})",
            );
        }
    }
}

fn note_certified(doc: &str, model_id: u64, rev: u64, scale: f32) -> (u64, u64) {
    let h = keying::fx_hash_bytes(doc.as_bytes());
    let sk = 0x9836_0000_0000_0000u64 ^ h ^ u64::from(scale.to_bits());
    ParagraphLayout::note_edit_hint(doc.as_ptr().addr(), doc.len(), model_id, rev, h, None);
    ParagraphLayout::certify_edit_hint_shape(doc.as_ptr().addr(), doc.len(), h, sk);
    (h, sk)
}

#[test]
fn switch_back_after_resizing_other_doc_reuses_cached_shapes_with_full_parity() {
    let style = editor_style();
    let rows = 64usize;
    let (doc_a, _) = build_eager_doc('0', rows);
    let (doc_b, ranges_b) = build_eager_doc('8', rows);
    let samples_b = sample_offsets(&ranges_b);
    let mut next_model = 983_600u64;

    for scale in [1.0_f32, 1.333] {
        let wide = Some(1100.0 * scale);
        let narrow = Some(173.0 * scale);
        let mut cold_ts = local_text_system();
        let cold_b_wide = expect_paragraphs(cold_ts.layout_text(
            &make_spec(&doc_b, style, false),
            true,
            scale,
            wide,
            Alignment::Start,
            None,
        ));
        let cold_b_narrow = expect_paragraphs(local_text_system().layout_text(
            &make_spec(&doc_b, style, false),
            true,
            scale,
            narrow,
            Alignment::Start,
            None,
        ));
        assert!(!cold_b_wide.waiting() && !cold_b_narrow.waiting());

        for with_hint in [false, true] {
            for shared_key in [true, false] {
                let label = format!("scale={scale} hint={with_hint} shared={shared_key}");
                let (model_a, model_b) = (next_model, next_model + 1);
                next_model += 2;

                let mut ts = local_text_system();
                let mut spec_a = make_spec(&doc_a, style, false);
                let mut spec_b = make_spec(&doc_b, style, false);
                if with_hint {
                    spec_a.shape_key = Some(note_certified(&doc_a, model_a, 1, scale).1);
                    spec_b.shape_key = Some(note_certified(&doc_b, model_b, 1, scale).1);
                }

                // Warm A -> B -> A -> B -> A at the wide width so B is promoted in `paragraphs`.
                let mut cur = expect_paragraphs(ts.layout_text_owned(&spec_a, true, scale, wide, Alignment::Start, None));
                ts.end_commit();
                let mut b_wide = expect_paragraphs(ts.layout_text_owned(
                    &spec_b,
                    true,
                    scale,
                    wide,
                    Alignment::Start,
                    shared_key.then(|| TextLayout::Paragraphs(cur)),
                ));
                ts.end_commit();
                cur = expect_paragraphs(ts.layout_text_owned(
                    &spec_a,
                    true,
                    scale,
                    wide,
                    Alignment::Start,
                    shared_key.then(|| TextLayout::Paragraphs(Rc::clone(&b_wide))),
                ));
                ts.end_commit();
                b_wide = expect_paragraphs(ts.layout_text_owned(
                    &spec_b,
                    true,
                    scale,
                    wide,
                    Alignment::Start,
                    shared_key.then(|| TextLayout::Paragraphs(cur)),
                ));
                ts.end_commit();
                cur = expect_paragraphs(ts.layout_text_owned(
                    &spec_a,
                    true,
                    scale,
                    wide,
                    Alignment::Start,
                    shared_key.then(|| TextLayout::Paragraphs(Rc::clone(&b_wide))),
                ));
                ts.end_commit();

                // Resize while A is visible (`last_paragraphs` moves to A@narrow).
                let a_narrow = expect_paragraphs(ts.layout_text_owned(
                    &spec_a,
                    true,
                    scale,
                    narrow,
                    Alignment::Start,
                    Some(TextLayout::Paragraphs(cur)),
                ));
                ts.end_commit();
                let b_wide_row12_glyphs = glyph_bits(&b_wide.paragraphs[12].layout);

                // Switch back to B at the new width (B3).
                if with_hint {
                    // Simulate fresh `sync_input_content` / `key_shape_with` hint refresh on B3.
                    spec_b.shape_key = Some(note_certified(&doc_b, model_b, 1, scale).1);
                }
                let shaped_before = ts.shaped;
                let _ = layout::take_shaped_rebreaks();
                let b_narrow = expect_paragraphs(ts.layout_text_owned(
                    &spec_b,
                    true,
                    scale,
                    narrow,
                    Alignment::Start,
                    shared_key.then(|| TextLayout::Paragraphs(Rc::clone(&a_narrow))),
                ));
                assert_eq!(ts.shaped, shaped_before, "{label}: B3 must shape 0 paragraphs");
                let rebreaks = layout::take_shaped_rebreaks();
                // Plain-text swaps with a shared element key can enter `try_splice_paragraphs`'s
                // `twin` branch (which does not increment `SHAPED_REBREAKS`); other paths run
                // `lay_out_paragraphs`'s main loop.
                if with_hint || !shared_key {
                    assert!(
                        rebreaks >= rows,
                        "{label}: B3 must rebreak all {rows} nonempty rows from cached B@wide (got {rebreaks})",
                    );
                }
                for i in 0..rows {
                    assert!(
                        Arc::ptr_eq(&b_narrow.paragraphs[i].layout.shaped, &b_wide.paragraphs[i].layout.shaped),
                        "{label}: row {i} must share Stage-1 ShapedParagraph with B@wide",
                    );
                    assert!(
                        !Rc::ptr_eq(&b_narrow.paragraphs[i].layout, &b_wide.paragraphs[i].layout),
                        "{label}: row {i} must not mutate B@wide BrokenParagraph in place",
                    );
                }
                assert_eq!(glyph_bits(&b_wide.paragraphs[12].layout), b_wide_row12_glyphs, "{label}: B@wide untouched");
                assert_full_parity(&b_wide, &cold_b_wide, &samples_b, &format!("{label} wide"));
                assert_full_parity(&b_narrow, &cold_b_narrow, &samples_b, &format!("{label} narrow"));

                // Switching back to B@wide still hits the original cached entry unchanged.
                let b_wide_again = expect_paragraphs(ts.layout_text_owned(
                    &spec_b,
                    true,
                    scale,
                    wide,
                    Alignment::Start,
                    None,
                ));
                assert!(Rc::ptr_eq(&b_wide_again, &b_wide), "{label}: B@wide stays cached");

                if with_hint {
                    ParagraphLayout::evict_model_edit_hints(model_a);
                    ParagraphLayout::evict_model_edit_hints(model_b);
                }
            }
        }
    }
}

#[test]
fn same_length_edit_and_mismatched_metadata_do_not_reuse_stale_cached_other() {
    let style = editor_style();
    let rows = 32usize;
    let scale = 1.333_f32;
    let (wide, narrow) = (Some(1100.0 * scale), Some(173.0 * scale));
    let (doc_a, _) = build_eager_doc('0', rows);
    let (mut doc_b, ranges_b) = build_eager_doc('8', rows);
    let samples_b = sample_offsets(&ranges_b);
    let edit_at = ranges_b[12].0;

    // 1. Same-length edit (both plain text without hint and with updated hint) invalidates row 12.
    for with_hint in [false, true] {
        let mut ts = local_text_system();
        let (ma, mb) = if with_hint { (983_701, 983_702) } else { (0, 0) };
        let mut sa = make_spec(&doc_a, style, false);
        let mut sb = make_spec(&doc_b, style, false);
        if with_hint {
            sa.shape_key = Some(note_certified(&doc_a, ma, 1, scale).1);
            sb.shape_key = Some(note_certified(&doc_b, mb, 1, scale).1);
        }
        let b_wide = expect_paragraphs(ts.layout_text(&sb, true, scale, wide, Alignment::Start, None));
        let a_narrow = expect_paragraphs(ts.layout_text(&sa, true, scale, narrow, Alignment::Start, None));

        let mut edited_b = doc_b.clone();
        edited_b.replace_range(edit_at..edit_at + 1, "9");
        assert_eq!(edited_b.len(), doc_b.len());
        let mut sb_ed = make_spec(&edited_b, style, false);
        if with_hint {
            sb_ed.shape_key = Some(note_certified(&edited_b, mb, 2, scale).1);
        }
        let b_after = expect_paragraphs(ts.layout_text(
            &sb_ed,
            true,
            scale,
            narrow,
            Alignment::Start,
            Some(&TextLayout::Paragraphs(a_narrow)),
        ));
        assert!(!Arc::ptr_eq(&b_after.paragraphs[12].layout.shaped, &b_wide.paragraphs[12].layout.shaped));
        let cold = expect_paragraphs(local_text_system().layout_text(
            &make_spec(&edited_b, style, false),
            true,
            scale,
            narrow,
            Alignment::Start,
            None,
        ));
        assert_full_parity(&b_after, &cold, &samples_b, &format!("same-len hint={with_hint}"));
        if with_hint {
            ParagraphLayout::evict_model_edit_hints(ma);
            ParagraphLayout::evict_model_edit_hints(mb);
        }
    }

    // 2. Same-length in-place mutation even with a stale certified shape_key still rejects row 12
    //    via the per-row key hash.
    {
        let mut ts = local_text_system();
        let (ma, mb) = (983_703, 983_704);
        let mut sa = make_spec(&doc_a, style, false);
        sa.shape_key = Some(note_certified(&doc_a, ma, 1, scale).1);
        let stale_sk = note_certified(&doc_b, mb, 1, scale).1;
        let mut sb = make_spec(&doc_b, style, false);
        sb.shape_key = Some(stale_sk);
        let b_wide = expect_paragraphs(ts.layout_text(&sb, true, scale, wide, Alignment::Start, None));
        let _a_narrow = expect_paragraphs(ts.layout_text(&sa, true, scale, narrow, Alignment::Start, None));
        doc_b.replace_range(edit_at..edit_at + 1, "7");
        let mut sb_stale = make_spec(&doc_b, style, false);
        sb_stale.shape_key = Some(stale_sk);
        let b_after = expect_paragraphs(ts.layout_text(&sb_stale, true, scale, narrow, Alignment::Start, None));
        assert!(!Arc::ptr_eq(&b_after.paragraphs[12].layout.shaped, &b_wide.paragraphs[12].layout.shaped));
        let cold = expect_paragraphs(local_text_system().layout_text(
            &make_spec(&doc_b, style, false),
            true,
            scale,
            narrow,
            Alignment::Start,
            None,
        ));
        assert_full_parity(&b_after, &cold, &samples_b, "same-len stale shape_key");
        doc_b.replace_range(edit_at..edit_at + 1, "8");
        ParagraphLayout::evict_model_edit_hints(ma);
        ParagraphLayout::evict_model_edit_hints(mb);
    }

    // 3. Different model_id with identical text does not reuse across models.
    {
        let mut ts = local_text_system();
        let doc_b_copy = doc_b.clone();
        let mut sb1 = make_spec(&doc_b, style, false);
        sb1.shape_key = Some(note_certified(&doc_b, 983_705, 1, scale).1);
        let _b1 = ts.layout_text(&sb1, true, scale, wide, Alignment::Start, None);
        let _a = ts.layout_text(&make_spec(&doc_a, style, false), true, scale, narrow, Alignment::Start, None);
        let mut sb2 = make_spec(&doc_b_copy, style, false);
        sb2.shape_key = Some(note_certified(&doc_b_copy, 983_706, 1, scale).1);
        let shaped_before = ts.shaped;
        let _b2 = ts.layout_text(&sb2, true, scale, narrow, Alignment::Start, None);
        assert!(ts.shaped - shaped_before >= rows as u32, "distinct model_id must not reuse");
        ParagraphLayout::evict_model_edit_hints(983_705);
        ParagraphLayout::evict_model_edit_hints(983_706);
    }

    // 4. Stale shaped_epoch is rejected after system fallback invalidation.
    {
        let mut ts = local_text_system();
        let sb = make_spec(&doc_b, style, false);
        let _b1 = ts.layout_text(&sb, true, scale, wide, Alignment::Start, None);
        let _a = ts.layout_text(&make_spec(&doc_a, style, false), true, scale, narrow, Alignment::Start, None);
        ts.invalidate_for_system_fallback();
        let shaped_before = ts.shaped;
        let _b2 = ts.layout_text(&sb, true, scale, narrow, Alignment::Start, None);
        assert!(ts.shaped - shaped_before >= rows as u32, "stale shaped_epoch must not reuse");
    }

    // 5. Redacted candidates and redacted requests are both excluded.
    for (cached_redacted, req_redacted) in [(true, false), (false, true), (true, true)] {
        let mut ts = local_text_system();
        let _b1 = ts.layout_text(&make_spec(&doc_b, style, cached_redacted), true, scale, wide, Alignment::Start, None);
        let _a = ts.layout_text(&make_spec(&doc_a, style, false), true, scale, narrow, Alignment::Start, None);
        let shaped_before = ts.shaped;
        let _b2 = ts.layout_text(&make_spec(&doc_b, style, req_redacted), true, scale, narrow, Alignment::Start, None);
        assert!(
            ts.shaped - shaped_before >= rows as u32,
            "redacted ({cached_redacted} -> {req_redacted}) must not reuse cached other",
        );
    }

    // 6. Pending/waiting ASCII layout is skipped cleanly without index mismatch.
    {
        let mut ascii_doc = String::new();
        for i in 0..160usize {
            ascii_doc.push_str(&format!("row {i:04} plain ascii line for waiting check\n"));
        }
        let mut ts = local_text_system();
        let sa = make_spec(&ascii_doc, style, false);
        let b_wide = expect_paragraphs(ts.layout_text(&sa, true, 1.0, Some(1100.0), Alignment::Start, None));
        assert!(b_wide.waiting(), "expected pending ASCII layout");
        let _a = ts.layout_text(&make_spec(&doc_a, style, false), true, 1.0, Some(173.0), Alignment::Start, None);
        let mut actual = expect_paragraphs(ts.layout_text(&sa, true, 1.0, Some(173.0), Alignment::Start, None));
        let mut cold_ts = local_text_system();
        let mut expected = expect_paragraphs(cold_ts.layout_text(&sa, true, 1.0, Some(173.0), Alignment::Start, None));
        assert_eq!(actual.height.to_bits(), expected.height.to_bits());
        let _ = ts.fill_paragraphs_in_place(&mut actual, Duration::MAX, (0.0, f32::INFINITY), f32::INFINITY);
        let _ = cold_ts.fill_paragraphs_in_place(&mut expected, Duration::MAX, (0.0, f32::INFINITY), f32::INFINITY);
        assert_full_parity(&actual, &expected, &[0, 5, 40, ascii_doc.len()], "pending ascii skipped");
    }

    // 7. Scan stops once `paragraphs` exceeds `MAX_CACHED_OTHER_SCAN`.
    {
        let mut ts = local_text_system();
        let sb = make_spec(&doc_b, style, false);
        let _b1 = ts.layout_text(&sb, true, scale, wide, Alignment::Start, None);
        let dummy = expect_paragraphs(ts.layout_text(&make_spec("a\nb\n", style, false), true, scale, wide, Alignment::Start, None));
        for i in 0..layout::MAX_CACHED_OTHER_SCAN {
            ts.paragraphs.insert(0x5555_0000_0000u64 + i as u64, Entry::new(Rc::clone(&dummy), ts.generation, 1, 0));
        }
        let shaped_before = ts.shaped;
        let _b2 = ts.layout_text(&sb, true, scale, narrow, Alignment::Start, None);
        assert!(ts.shaped - shaped_before >= rows as u32, "scan above MAX_CACHED_OTHER_SCAN must bail out");
    }

    // 8. A cached layout whose second paragraph is redacted (first unredacted) is rejected.
    {
        let mut ts = local_text_system();
        let sb = make_spec(&doc_b, style, false);
        let b1 = expect_paragraphs(ts.layout_text(&sb, true, scale, wide, Alignment::Start, None));
        assert!(!b1.paragraphs[0].layout.redacted.get());
        b1.paragraphs[1].layout.redacted.set(true);
        let _a = ts.layout_text(&make_spec(&doc_a, style, false), true, scale, narrow, Alignment::Start, None);
        let shaped_before = ts.shaped;
        let _b2 = ts.layout_text(&sb, true, scale, narrow, Alignment::Start, None);
        assert!(ts.shaped - shaped_before >= rows as u32, "partially redacted cached layout must not reuse");
    }

    // 9. A cached layout built with `pretty = true` is rejected by a non-pretty request.
    {
        let mut ts = local_text_system();
        let mut sb_pretty = make_spec(&doc_b, style, false);
        sb_pretty.by_line = true;
        sb_pretty.pretty = true;
        let _b1 = ts.layout_text(&sb_pretty, false, scale, wide, Alignment::Start, None);
        let _a = ts.layout_text(&make_spec(&doc_a, style, false), false, scale, narrow, Alignment::Start, None);
        let mut sb_plain = make_spec(&doc_b, style, false);
        sb_plain.by_line = true;
        let shaped_before = ts.shaped;
        let _b2 = ts.layout_text(&sb_plain, false, scale, narrow, Alignment::Start, None);
        assert!(ts.shaped - shaped_before >= rows as u32, "cached pretty layout must not be reused");
    }

    // 10. Equal-ranked candidates (same width/gen, different alignment) tie-break on cache key.
    {
        let mut ts = local_text_system();
        let sb = make_spec(&doc_b, style, false);
        let b_start = expect_paragraphs(ts.layout_text(&sb, true, scale, wide, Alignment::Start, None));
        let b_center = expect_paragraphs(ts.layout_text(&sb, true, scale, wide, Alignment::Center, None));
        let max_key = *ts.paragraphs.keys().max().expect("two cached keys");
        let expected = Rc::clone(&ts.paragraphs.get(&max_key).expect("entry").value);
        let picked = ts.paragraphs
            .find_paragraph_by_whole(b_start.whole, ts.generation, layout::MAX_CACHED_OTHER_SCAN, |_, _| true)
            .expect("picked candidate");
        assert_eq!(ts.paragraphs.len(), 2);
        assert!(Rc::ptr_eq(&picked, &expected) && (Rc::ptr_eq(&picked, &b_start) || Rc::ptr_eq(&picked, &b_center)));
    }
}

#[test]
fn undo_rev_bump_reuses_cached_other_and_same_doc_resize_stays_zero_shape() {
    let style = editor_style();
    let rows = 32usize;
    let scale = 1.25_f32;
    let (wide, narrow) = (Some(900.0 * scale), Some(190.0 * scale));
    let (doc_a, _) = build_eager_doc('0', rows);
    let (doc_b, _) = build_eager_doc('8', rows);
    let (ma, mb) = (983_711, 983_712);

    let mut ts = local_text_system();
    let mut sa = make_spec(&doc_a, style, false);
    sa.shape_key = Some(note_certified(&doc_a, ma, 1, scale).1);
    let mut sb = make_spec(&doc_b, style, false);
    sb.shape_key = Some(note_certified(&doc_b, mb, 1, scale).1);

    let _b_wide = expect_paragraphs(ts.layout_text_owned(&sb, true, scale, wide, Alignment::Start, None));
    let a_wide = expect_paragraphs(ts.layout_text_owned(&sa, true, scale, wide, Alignment::Start, None));
    let a_narrow = expect_paragraphs(ts.layout_text_owned(&sa, true, scale, narrow, Alignment::Start, Some(TextLayout::Paragraphs(a_wide))));

    // Returning to B after Undo (rev 3, identical text_hash) reuses B@wide with 0 cold shapes.
    sb.shape_key = Some(note_certified(&doc_b, mb, 3, scale).1);
    let shaped_before = ts.shaped;
    let b_narrow = expect_paragraphs(ts.layout_text_owned(&sb, true, scale, narrow, Alignment::Start, Some(TextLayout::Paragraphs(a_narrow))));
    assert_eq!(ts.shaped, shaped_before, "undo rev bump with identical text_hash must reuse");

    // Ordinary same-doc resize from B@narrow -> B@medium still works with 0 cold shapes.
    let shaped_before = ts.shaped;
    let _b_mid = expect_paragraphs(ts.layout_text_owned(&sb, true, scale, Some(420.0 * scale), Alignment::Start, Some(TextLayout::Paragraphs(b_narrow))));
    assert_eq!(ts.shaped, shaped_before, "same-doc resize must remain zero-shape");

    ParagraphLayout::evict_model_edit_hints(ma);
    ParagraphLayout::evict_model_edit_hints(mb);
}

#[test]
fn unredacted_geometry_stamp_rejects_any_redacted_paragraph_and_tracks_id() {
    let style = editor_style();
    let (doc, _) = build_eager_doc('0', 4);
    let mut ts = local_text_system();
    let pl = expect_paragraphs(ts.layout_text(&make_spec(&doc, style, false), true, 1.0, Some(600.0), Alignment::Start, None));
    let stamp = pl.unredacted_geometry_stamp().expect("unredacted layout produces stamp");
    assert_eq!(stamp.0, pl.id());

    // Cloning a `ParagraphLayout` (including via `Rc::make_mut`) must mint a distinct monotonic id
    // so subsequent edits to the clone cannot reuse the original snapshot's stamp.
    let cloned = (*pl).clone();
    assert_ne!(cloned.id(), pl.id(), "ParagraphLayout::clone must mint a fresh id");
    let cloned_stamp = cloned.unredacted_geometry_stamp().expect("cloned stamp");
    assert_ne!(cloned_stamp, stamp);
    let mut shared = Rc::clone(&pl);
    let shared_mut = Rc::make_mut(&mut shared);
    Rc::make_mut(&mut shared_mut.paragraphs)[0].height += 12.0;
    assert_ne!(shared.id(), pl.id(), "Rc::make_mut mutation must invalidate prior layout id");
    assert_ne!(shared.unredacted_geometry_stamp().expect("mutated stamp"), stamp);

    // Unique-owner (`Rc::strong_count == 1`) in-place mutation via `Rc::get_mut` does not bump
    // `ParagraphLayout::id()`, so the 128-bit per-paragraph digest must still change the stamp.
    let (doc_u, _) = build_eager_doc('1', 4);
    let mut ts_u = local_text_system();
    let mut pl_u = expect_paragraphs(ts_u.layout_text(&make_spec(&doc_u, style, false), true, 1.0, Some(600.0), Alignment::Start, None));
    drop(ts_u);
    assert_eq!(Rc::strong_count(&pl_u), 1, "expected exclusive ParagraphLayout owner");
    let id_u = pl_u.id();
    let blank_idx = pl_u.paragraphs.len() - 1;
    assert!(pl_u.paragraphs[blank_idx].is_blank());
    let s_u0 = pl_u.unredacted_geometry_stamp().expect("initial unique stamp");
    Rc::make_mut(&mut Rc::get_mut(&mut pl_u).expect("unique").paragraphs)[blank_idx].height += 7.0;
    assert_eq!(pl_u.id(), id_u, "unique-owner in-place edit keeps id");
    let s_u1 = pl_u.unredacted_geometry_stamp().expect("height-mutated stamp");
    assert_ne!(s_u1, s_u0, "blank paragraph height edit must change geometry stamp");
    let next_lines = pl_u.paragraphs[0].lines.wrapping_add(1);
    Rc::make_mut(&mut Rc::get_mut(&mut pl_u).expect("unique").paragraphs)[0].lines = next_lines;
    let s_u2 = pl_u.unredacted_geometry_stamp().expect("lines-mutated stamp");
    assert_ne!(s_u2, s_u1, "paragraph lines edit must change geometry stamp");
    let swap_layout = Rc::clone(&pl_u.paragraphs[1].layout);
    Rc::make_mut(&mut Rc::get_mut(&mut pl_u).expect("unique").paragraphs)[0].layout = swap_layout;
    let s_u3 = pl_u.unredacted_geometry_stamp().expect("layout-mutated stamp");
    assert_ne!(s_u3, s_u2, "paragraph layout replacement must change geometry stamp");

    // Marking the second paragraph redacted (leaving the first unredacted) must reject reuse.
    assert!(!pl.paragraphs[0].layout.redacted.get());
    pl.paragraphs[1].layout.redacted.set(true);
    assert!(pl.unredacted_geometry_stamp().is_none());

    // A redacted layout created directly is also rejected.
    let mut ts_r = local_text_system();
    let pl_r = expect_paragraphs(ts_r.layout_text(&make_spec(&doc, style, true), true, 1.0, Some(600.0), Alignment::Start, None));
    assert!(pl_r.unredacted_geometry_stamp().is_none());

    // A waiting layout keeps its stamp on no-op and bumps id once a fill performs work.
    let mut ascii = String::new();
    for i in 0..200usize {
        ascii.push_str(&format!("row {i:04} plain ascii line for stamp fill check\n"));
    }
    let mut ts_w = local_text_system();
    let mut pl_w = expect_paragraphs(ts_w.layout_text(&make_spec(&ascii, style, false), true, 1.0, Some(600.0), Alignment::Start, None));
    assert!(pl_w.waiting());
    let s0 = pl_w.unredacted_geometry_stamp().expect("waiting unredacted layout produces stamp");
    let _ = ts_w.fill_paragraphs_in_place(&mut pl_w, Duration::MAX, (1000.0, 1200.0), 0.0);
    let s1 = pl_w.unredacted_geometry_stamp().expect("filled layout produces stamp");
    assert_ne!(s0.0, s1.0, "filling a deferred band must bump ParagraphLayout::id");
}