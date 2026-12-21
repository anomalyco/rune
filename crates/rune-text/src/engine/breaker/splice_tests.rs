//! Stage-2 prefix/suffix-converging incremental line breaker & inline `PackedMask` splice
//! parity, fractional DPI, and scaling tests (`#8116`).

use std::cell::Cell;

use super::*;
use crate::atlas::AtlasGlyph;
use crate::engine::breaker::{
    MASK_PLACED, MAX_INLINE_GLYPHS, MaskEpochStamp, PackedMask,
};
use crate::engine::incremental::{IncrementalShapeParams, scan_text_flags};
use crate::engine::{
    Alignment, AlignmentOptions, AnalysisMode, BaseDirection, BreakParams, BrokenParagraph,
    EngineScratch, FamilyStack, LineBreakConfig, LineHeight, SpanInput,
};
use crate::fonts::blob::FontBlob;
use crate::fonts::collection::FontCollection;
use crate::fonts::locale::{FontStyle, FontWeight, GenericFamily};

const INTER: &[u8] = include_bytes!("../../../../rune/assets/Inter-Regular.ttf");

fn strip_gsub(base: &[u8]) -> Vec<u8> {
    let num = u16::from_be_bytes([base[4], base[5]]) as usize;
    let mut tables: Vec<([u8; 4], &[u8])> = Vec::with_capacity(num);
    for rec in base[12..12 + num * 16].as_chunks::<16>().0 {
        let tag: [u8; 4] = rec[0..4].try_into().unwrap();
        if tag == *b"GSUB" { continue; }
        let off = u32::from_be_bytes(rec[8..12].try_into().unwrap()) as usize;
        let len = u32::from_be_bytes(rec[12..16].try_into().unwrap()) as usize;
        tables.push((tag, &base[off..off + len]));
    }
    tables.sort_by_key(|(tag, _)| *tag);
    let count = tables.len() as u16;
    let mut entry_sel = 0u16;
    while (1u16 << (entry_sel + 1)) <= count { entry_sel += 1; }
    let search_range = (1u16 << entry_sel) * 16;
    let range_shift = count * 16 - search_range;
    let mut out = Vec::new();
    out.extend_from_slice(&base[0..4]);
    out.extend_from_slice(&count.to_be_bytes());
    out.extend_from_slice(&search_range.to_be_bytes());
    out.extend_from_slice(&entry_sel.to_be_bytes());
    out.extend_from_slice(&range_shift.to_be_bytes());
    let mut offset = 12 + tables.len() * 16;
    for (tag, data) in &tables {
        out.extend_from_slice(tag);
        out.extend_from_slice(&0u32.to_be_bytes());
        out.extend_from_slice(&(offset as u32).to_be_bytes());
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        offset += (data.len() + 3) & !3;
    }
    for (_, data) in tables {
        out.extend_from_slice(data);
        while !out.len().is_multiple_of(4) { out.push(0); }
    }
    out
}

fn make_collection() -> (FontCollection, FamilyStack) {
    let mut fonts = FontCollection::new();
    fonts.register_fonts(FontBlob::from_vec(strip_gsub(INTER)), None);
    let mut sans = FamilyStack::new();
    if let Some(id) = fonts.family_id("Inter") {
        fonts.set_generic_families(GenericFamily::SansSerif, [id]);
        sans.push(id);
    }
    (fonts, sans)
}

fn assert_broken_eq_0ulp(label: &str, a: &BrokenParagraph, b: &BrokenParagraph) {
    assert_eq!(a.lines.len(), b.lines.len(), "{label}: lines.len");
    assert_eq!(a.width.to_bits(), b.width.to_bits(), "{label}: width");
    assert_eq!(a.full_width.to_bits(), b.full_width.to_bits(), "{label}: full_width");
    assert_eq!(a.height.to_bits(), b.height.to_bits(), "{label}: height");
    assert_eq!(a.line_extras.len(), b.line_extras.len(), "{label}: line_extras.len");
    for (i, (la, lb)) in a.lines.iter().zip(b.lines.iter()).enumerate() {
        assert_eq!((la.byte_start, la.byte_end), (lb.byte_start, lb.byte_end), "{label}: line {i} byte_range");
        assert_eq!(la.break_reason(), lb.break_reason(), "{label}: line {i} break_reason");
        assert_eq!(la.top.to_bits(), lb.top.to_bits(), "{label}: line {i} top");
        assert_eq!(la.baseline.to_bits(), lb.baseline.to_bits(), "{label}: line {i} baseline");
        assert_eq!(la.bottom.to_bits(), lb.bottom.to_bits(), "{label}: line {i} bottom");
        assert_eq!(la.advance.to_bits(), lb.advance.to_bits(), "{label}: line {i} advance");
        assert_eq!(la.item_start, lb.item_start, "{label}: line {i} item_start");
        assert_eq!(la.item_len, lb.item_len, "{label}: line {i} item_len");
        assert_eq!(la.flags, lb.flags, "{label}: line {i} flags");
    }
    for (i, (ea, eb)) in a.line_extras.iter().zip(b.line_extras.iter()).enumerate() {
        assert_eq!(ea.line_index, eb.line_index, "{label}: extra {i} line_index");
        assert_eq!(ea.offset.to_bits(), eb.offset.to_bits(), "{label}: extra {i} offset");
        assert_eq!(ea.indent.to_bits(), eb.indent.to_bits(), "{label}: extra {i} indent");
        assert_eq!(ea.hanging_advance.to_bits(), eb.hanging_advance.to_bits(), "{label}: extra {i} hanging");
        assert_eq!(ea.content_top.to_bits(), eb.content_top.to_bits(), "{label}: extra {i} content_top");
        assert_eq!(ea.content_bottom.to_bits(), eb.content_bottom.to_bits(), "{label}: extra {i} content_bottom");
        assert_eq!(ea.line_height.to_bits(), eb.line_height.to_bits(), "{label}: extra {i} line_height");
        assert_eq!(ea.justify_per_gap.to_bits(), eb.justify_per_gap.to_bits(), "{label}: extra {i} justify_per_gap");
        assert_eq!(ea.justify_end_cluster, eb.justify_end_cluster, "{label}: extra {i} justify_end_cluster");
        assert_eq!(ea.num_justify_gaps, eb.num_justify_gaps, "{label}: extra {i} num_justify_gaps");
    }
    let mut bt = Vec::new();
    let sa = a.borrow_inline_glyphs(&mut bt).0;
    let sb = b.borrow_inline_glyphs(&mut bt).0;
    assert_eq!(sa.is_some(), sb.is_some(), "{label}: has_inline_glyphs");
    if let (Some(sa), Some(sb)) = (sa, sb) {
        assert_eq!(sa.line_glyph_ranges, sb.line_glyph_ranges, "{label}: line_glyph_ranges");
        assert_eq!(sa.broken_runs.len(), sb.broken_runs.len(), "{label}: broken_runs.len");
        for (i, (ra, rb)) in sa.broken_runs.iter().zip(sb.broken_runs.iter()).enumerate() {
            assert_eq!((ra.coords_key, ra.run_index, ra.baseline.to_bits()), (rb.coords_key, rb.run_index, rb.baseline.to_bits()), "{label}: broken_run {i}");
        }
        assert_eq!(sa.broken_glyphs.len(), sb.broken_glyphs.len(), "{label}: broken_glyphs.len");
        for (i, (ga, gb)) in sa.broken_glyphs.iter().zip(sb.broken_glyphs.iter()).enumerate() {
            assert_eq!(
                (ga.pen_x.to_bits(), ga.y.to_bits(), ga.byte, ga.id, ga.run_meta),
                (gb.pen_x.to_bits(), gb.y.to_bits(), gb.byte, gb.id, gb.run_meta),
                "{label}: broken_glyph {i}",
            );
        }
    }
}

#[test]
fn stage2_alignments_indents_and_fractional_scales_0ulp_parity() {
    let (fonts, sans) = make_collection();
    let base_text = "Typography wraps cleanly across narrow columns while preserving fractional line heights and exact widths. ".repeat(14);
    let alignments = [Alignment::Start, Alignment::Center, Alignment::Right, Alignment::Justify];
    let scales = [1.0_f32, 1.25, 1.333_333_4, 1.5, 1.75, 2.0];

    for &scale in &scales {
        for &align in &alignments {
            let mut span = SpanInput::plain(sans.clone(), 14.0 * scale);
            span.weight = FontWeight::NORMAL;
            span.font_style = FontStyle::Normal;
            span.line_height = LineHeight::Absolute(14.0 * 1.35 * scale);
            let params = BreakParams {
                max_width: Some(260.0 * scale),
                alignment: align,
                alignment_options: AlignmentOptions::default(),
                first_indent: (12.0 * scale).round(),
                hanging_indent: (8.0 * scale).round(),
                ..BreakParams::default()
            };
            let mut scratch = EngineScratch::new();
            let old_shaped = scratch.shape_paragraph(
                &base_text, &span, &[], &[], &[], BaseDirection::Ltr,
                AnalysisMode::default(), LineBreakConfig::default(), true, &fonts,
            );
            let old_bp = scratch.break_paragraph(old_shaped, &params);
            let old_top2 = scan_broken_top2(&old_bp);

            // Test same-line-count edit, line-adding edit, and line-removing edit.
            for (kind, ins, del) in [
                ("same", "X", 1usize),
                ("add_line", "extraordinary typography verification words added mid paragraph ", 0usize),
                ("remove_line", "", 90usize),
            ] {
                let pos = base_text.len() / 2;
                let mut next = base_text.clone();
                next.replace_range(pos..pos + del, ins);
                let (is_plain, has_bidi, has_brack) = scan_text_flags(&next);
                let s1_params = IncrementalShapeParams {
                    old_shaped: &old_bp.shaped,
                    old_text: &base_text,
                    new_text: &next,
                    edit_start: pos,
                    old_edit_end: pos + del,
                    new_edit_end: pos + ins.len(),
                    default_span: &span,
                    default_style_idx: 0,
                    base_direction: BaseDirection::Ltr,
                    mode: AnalysisMode::default(),
                    line_break: LineBreakConfig::default(),
                    whole_text_is_plain_ascii: is_plain,
                    has_bidi,
                    has_brackets_or_explicit: has_brack,
                    verified_faces: None,
                    old_certified_ascii_table: None,
                };
                let s1 = scratch.try_shape_incremental(&fonts, &s1_params).expect("s1 hit");
                let diff = IncrementalBreakDiff {
                    diff_start_byte: s1.diff_start_byte,
                    diff_end_old_byte: s1.diff_end_old_byte,
                    diff_end_new_byte: s1.diff_end_new_byte,
                    byte_delta: s1.byte_delta,
                    cluster_delta: s1.cluster_delta,
                    run_delta: s1.run_delta,
                };
                let mut target = BrokenParagraph::empty();
                target.layout_id.set(999);
                let out = rebreak_incremental_from(
                    &old_bp, &mut target, &s1.shaped, diff, &params, Some(old_top2),
                    &mut scratch.breaker_scratch,
                )
                .expect("s2 hit");
                assert_eq!(target.layout_id.get(), 0, "layout_id must be cleared before mutation");
                assert!(out.rebuilt_lines > 0);

                let mut cold_scratch = EngineScratch::new();
                let cold_shaped = cold_scratch.shape_paragraph(
                    &next, &span, &[], &[], &[], BaseDirection::Ltr,
                    AnalysisMode::default(), LineBreakConfig::default(), true, &fonts,
                );
                let cold_bp = cold_scratch.break_paragraph(cold_shaped, &params);
                assert_broken_eq_0ulp(
                    &format!("scale={scale} align={align:?} kind={kind}"),
                    &target,
                    &cold_bp,
                );
            }
        }
    }
}

#[test]
fn stage2_32k_preserves_warm_prefix_and_suffix_packed_masks_and_bounds_rebuilt_lines() {
    let (fonts, sans) = make_collection();
    let mut span = SpanInput::plain(sans.clone(), 14.0);
    span.line_height = LineHeight::Absolute(20.0);
    let seed = "The quick brown fox jumps over the lazy dog and wraps cleanly. ";
    let mut text = seed.repeat(30_000 / seed.len());
    text.truncate(24_000);
    let params = BreakParams {
        max_width: Some(320.0),
        alignment: Alignment::Start,
        ..BreakParams::default()
    };

    let mut scratch = EngineScratch::new();
    let old_shaped = scratch.shape_paragraph(
        &text, &span, &[], &[], &[], BaseDirection::Ltr,
        AnalysisMode::default(), LineBreakConfig::default(), true, &fonts,
    );
    let old_bp = scratch.break_paragraph(old_shaped, &params);
    assert!(!old_bp.has_inline_glyphs());
    assert!(old_bp.ensure_inline_glyphs(&mut Vec::new()));
    assert!(old_bp.lines.len() > 100);

    // Stamp warm `MASK_PLACED` onto every glyph in `old_bp` and set a valid `mask_stamp`.
    let fake_mask = PackedMask::pack_atlas(
        AtlasGlyph { x: 10, y: 20, w: 8, h: 12, left: 0, top: 10, page: 0, lcd: false },
        [0, 0],
        0,
    )
    .expect("valid packed mask");
    let stamp = MaskEpochStamp { owner_id: 42, k_bits: 1.0_f32.to_bits(), ..MaskEpochStamp::default() };
    {
        let og = old_bp.inline_glyphs.borrow();
        let og = og.as_deref().expect("populated");
        for slot in &og.glyph_masks {
            slot.set(fake_mask);
        }
        og.mask_stamp.set(stamp);
    }

    let mid = text.len() / 2;
    let mut next = text.clone();
    next.insert(mid, 'a');
    let s1 = scratch
        .try_shape_incremental(
            &fonts,
            &IncrementalShapeParams {
                old_shaped: &old_bp.shaped,
                old_text: &text,
                new_text: &next,
                edit_start: mid,
                old_edit_end: mid,
                new_edit_end: mid + 1,
                default_span: &span,
                default_style_idx: 0,
                base_direction: BaseDirection::Ltr,
                mode: AnalysisMode::default(),
                line_break: LineBreakConfig::default(),
                whole_text_is_plain_ascii: true,
                has_bidi: false,
                has_brackets_or_explicit: false,
                verified_faces: None,
                old_certified_ascii_table: None,
            },
        )
        .expect("s1 hit");
    let diff = IncrementalBreakDiff {
        diff_start_byte: s1.diff_start_byte,
        diff_end_old_byte: s1.diff_end_old_byte,
        diff_end_new_byte: s1.diff_end_new_byte,
        byte_delta: s1.byte_delta,
        cluster_delta: s1.cluster_delta,
        run_delta: s1.run_delta,
    };
    let mut target = BrokenParagraph::empty();
    let out = rebreak_incremental_from(
        &old_bp, &mut target, &s1.shaped, diff, &params, Some(scan_broken_top2(&old_bp)),
        &mut scratch.breaker_scratch,
    )
    .expect("s2 hit");
    assert!(out.rebuilt_lines <= 6, "rebuilt_lines={} > 6", out.rebuilt_lines);
    assert_eq!(last_rebuilt_lines(), out.rebuilt_lines);
    let tg_guard = target.inline_glyphs.borrow();
    let tg = tg_guard.as_deref().expect("populated");
    assert_eq!(tg.mask_stamp.get(), stamp, "warm mask_stamp must be preserved");
    let first_line_end = tg.line_glyph_ranges[0].1 as usize;
    let last_line_start = tg.line_glyph_ranges.last().unwrap().0 as usize;
    assert!(first_line_end > 0);
    assert!(
        tg.glyph_masks[..first_line_end].iter().all(|m| m.get().state() == MASK_PLACED),
        "untouched prefix MASK_PLACED must be preserved",
    );
    assert!(
        tg.glyph_masks[last_line_start..].iter().all(|m| m.get().state() == MASK_PLACED),
        "untouched suffix MASK_PLACED must be preserved",
    );
    drop(tg_guard);
    assert!(
        target.placed_inline_mask_count()
            > old_bp.inline_glyphs.borrow().as_deref().expect("populated").broken_glyphs.len() - 600
    );
}

#[test]
fn stage2_inline_glyph_overflow_above_32768_clears_and_shrinks() {
    let (fonts, sans) = make_collection();
    let mut span = SpanInput::plain(sans.clone(), 12.0);
    span.line_height = LineHeight::Absolute(16.0);
    let mut text = "word ".repeat(MAX_INLINE_GLYPHS / 5);
    text.truncate(MAX_INLINE_GLYPHS - 2);
    let params = BreakParams { max_width: Some(400.0), alignment: Alignment::Start, ..BreakParams::default() };
    let mut scratch = EngineScratch::new();
    let old_shaped = scratch.shape_paragraph(
        &text, &span, &[], &[], &[], BaseDirection::Ltr,
        AnalysisMode::default(), LineBreakConfig::default(), true, &fonts,
    );
    let old_bp = scratch.break_paragraph(old_shaped, &params);
    assert!(old_bp.ensure_inline_glyphs(&mut Vec::new()));

    let mid = text.len() / 2;
    let mut next = text.clone();
    next.insert_str(mid, "extra_overflow_glyphs");
    let s1 = scratch
        .try_shape_incremental(
            &fonts,
            &IncrementalShapeParams {
                old_shaped: &old_bp.shaped,
                old_text: &text,
                new_text: &next,
                edit_start: mid,
                old_edit_end: mid,
                new_edit_end: mid + "extra_overflow_glyphs".len(),
                default_span: &span,
                default_style_idx: 0,
                base_direction: BaseDirection::Ltr,
                mode: AnalysisMode::default(),
                line_break: LineBreakConfig::default(),
                whole_text_is_plain_ascii: true,
                has_bidi: false,
                has_brackets_or_explicit: false,
                verified_faces: None,
                old_certified_ascii_table: None,
            },
        )
        .expect("s1 hit");
    let diff = IncrementalBreakDiff {
        diff_start_byte: s1.diff_start_byte,
        diff_end_old_byte: s1.diff_end_old_byte,
        diff_end_new_byte: s1.diff_end_new_byte,
        byte_delta: s1.byte_delta,
        cluster_delta: s1.cluster_delta,
        run_delta: s1.run_delta,
    };
    let mut target = BrokenParagraph::empty();
    target
        .inline_glyphs
        .get_mut()
        .get_or_insert_with(Box::default)
        .glyph_masks
        .push(Cell::new(PackedMask::UNKNOWN));
    let _ = rebreak_incremental_from(
        &old_bp, &mut target, &s1.shaped, diff, &params, None, &mut scratch.breaker_scratch,
    )
    .expect("s2 hit");
    assert!(!target.has_inline_glyphs());
    assert!(target.inline_glyphs.borrow().is_none());
    assert!(target.inline_glyphs_oversized.get());
}

#[test]
fn stage2_rejects_mismatched_first_or_hanging_indent() {
    let (fonts, sans) = make_collection();
    let mut span = SpanInput::plain(sans.clone(), 14.0);
    span.line_height = LineHeight::Absolute(20.0);
    let text = "Changing paragraph indentation alongside an edit must never reuse stale prefix lines. ".repeat(10);
    let old_params = BreakParams {
        max_width: Some(260.0),
        alignment: Alignment::Start,
        first_indent: 16.0,
        hanging_indent: 8.0,
        ..BreakParams::default()
    };
    let mut scratch = EngineScratch::new();
    let old_shaped = scratch.shape_paragraph(
        &text, &span, &[], &[], &[], BaseDirection::Ltr,
        AnalysisMode::default(), LineBreakConfig::default(), true, &fonts,
    );
    let old_bp = scratch.break_paragraph(old_shaped, &old_params);
    assert!(old_bp.lines.len() >= 3);

    let mid = text.len() / 2;
    let mut next = text.clone();
    next.insert(mid, 'Z');
    let s1 = scratch
        .try_shape_incremental(
            &fonts,
            &IncrementalShapeParams {
                old_shaped: &old_bp.shaped,
                old_text: &text,
                new_text: &next,
                edit_start: mid,
                old_edit_end: mid,
                new_edit_end: mid + 1,
                default_span: &span,
                default_style_idx: 0,
                base_direction: BaseDirection::Ltr,
                mode: AnalysisMode::default(),
                line_break: LineBreakConfig::default(),
                whole_text_is_plain_ascii: true,
                has_bidi: false,
                has_brackets_or_explicit: false,
                verified_faces: None,
                old_certified_ascii_table: None,
            },
        )
        .expect("s1 hit");
    let diff = IncrementalBreakDiff {
        diff_start_byte: s1.diff_start_byte,
        diff_end_old_byte: s1.diff_end_old_byte,
        diff_end_new_byte: s1.diff_end_new_byte,
        byte_delta: s1.byte_delta,
        cluster_delta: s1.cluster_delta,
        run_delta: s1.run_delta,
    };

    let mut target = BrokenParagraph::empty();
    let bad_first = BreakParams { first_indent: 0.0, ..old_params };
    assert!(
        rebreak_incremental_from(&old_bp, &mut target, &s1.shaped, diff, &bad_first, None, &mut scratch.breaker_scratch).is_none(),
        "mismatched first_indent must reject incremental Stage-2",
    );
    let bad_hang = BreakParams { hanging_indent: 24.0, ..old_params };
    assert!(
        rebreak_incremental_from(&old_bp, &mut target, &s1.shaped, diff, &bad_hang, None, &mut scratch.breaker_scratch).is_none(),
        "mismatched hanging_indent must reject incremental Stage-2",
    );
}

#[test]
fn textless_lines_keep_monotonic_line_byte_ranges_and_range_boxes() {
    use crate::engine::InlineBox;
    use crate::layout::cursor::range_boxes;

    let (fonts, sans) = make_collection();
    let mut span = SpanInput::plain(sans, 14.0);
    span.line_height = LineHeight::Absolute(20.0);
    let mut scratch = EngineScratch::new();
    let mut break_with = |text: &str, boxes: &[InlineBox], max_w: f32| {
        let shaped = scratch.shape_paragraph(
            text, &span, &[], boxes, &[], BaseDirection::Ltr,
            AnalysisMode::default(), LineBreakConfig::default(), true, &fonts,
        );
        scratch.break_paragraph(shaped, &BreakParams { max_width: Some(max_w), ..BreakParams::default() })
    };
    let ranges = |bp: &BrokenParagraph| -> Vec<(u32, u32)> {
        bp.lines.iter().map(|l| (l.byte_start, l.byte_end)).collect()
    };
    let assert_monotonic = |label: &str, bp: &BrokenParagraph, text_len: usize| {
        let rs = ranges(bp);
        assert!(!rs.is_empty(), "{label}: expected at least one line");
        for (i, &(s, e)) in rs.iter().enumerate() {
            assert!(s <= e && e as usize <= text_len, "{label}: invalid line {i} range {s}..{e} for len {text_len}");
            if i > 0 {
                let prev_e = rs[i - 1].1;
                assert!(prev_e <= s, "{label}: non-monotonic ranges: {rs:?}");
            }
        }
    };

    // 1. Leading inline-only line followed by a wrapped URL (`#9333`).
    let url = "https://verylongsubdomain.example.com/path/that/wraps";
    let bp = break_with(url, &[InlineBox::new(1, 0, 160.0, 16.0)], 180.0);
    assert_monotonic("leading", &bp, url.len());
    assert_eq!((bp.lines[0].byte_start, bp.lines[0].byte_end), (0, 0), "leading inline-only line must anchor at 0..0: {:?}", ranges(&bp));
    assert!(bp.lines.len() >= 2, "expected wrapped text after leading inline box: {:?}", ranges(&bp));
    let first_text = bp.line_at_byte(0).expect("line at byte 0");
    assert_eq!(first_text.index(), 1);
    assert!(first_text.text_range().start == 0 && !first_text.text_range().is_empty());
    let boxes = range_boxes(&bp, 0, url.len(), false);
    assert!(!boxes.is_empty(), "range_boxes must not stop at leading inline-only line");
    assert!(boxes.iter().all(|(_, li)| *li >= 1));

    // 2. Mid-paragraph inline-only line anchors to the preceding line's end byte.
    let mid = "hello world";
    let bp_mid = break_with(mid, &[InlineBox::new(1, 6, 200.0, 16.0)], 180.0);
    assert_monotonic("mid", &bp_mid, mid.len());
    assert_eq!(ranges(&bp_mid), vec![(0, 6), (6, 6), (6, 11)]);
    assert_eq!(bp_mid.line_at_byte(6).expect("line at byte 6").index(), 2);
    assert_eq!(range_boxes(&bp_mid, 0, mid.len(), false).len(), 2);

    // 3. Multiple consecutive leading inline-only lines stay anchored at 0..0.
    let bp_multi = break_with("world", &[InlineBox::new(1, 0, 200.0, 16.0), InlineBox::new(2, 0, 200.0, 16.0)], 180.0);
    assert_monotonic("multi", &bp_multi, 5);
    assert_eq!(ranges(&bp_multi), vec![(0, 0), (0, 0), (0, 5)]);
    assert_eq!(range_boxes(&bp_multi, 0, 5, false).len(), 1);

    // 4. Inline-only line after explicit newline, trailing empty lines, and empty paragraph.
    let bp_nl_mid = break_with("ab\ncd", &[InlineBox::new(1, 3, 200.0, 16.0)], 180.0);
    assert_eq!(ranges(&bp_nl_mid), vec![(0, 3), (3, 3), (3, 5)]);

    let bp_nl_end = break_with("ab\n", &[], 180.0);
    assert_eq!(ranges(&bp_nl_end), vec![(0, 3), (3, 3)]);

    let bp_empty = break_with("", &[], 180.0);
    assert_eq!(ranges(&bp_empty), vec![(0, 0)]);
}
