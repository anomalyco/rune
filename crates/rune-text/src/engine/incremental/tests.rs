//! Stage-1 incremental shaping & 21-field `ShapedParagraph` splice parity, fallback, and
//! deterministic `O(window)` work-counter tests (`#8115`).

use std::sync::Arc;

use super::*;
use crate::engine::{EngineScratch, FamilyStack, LineBreakConfig, LineHeight, SpanInput};
use crate::fonts::blob::FontBlob;
use crate::fonts::collection::FontCollection;
use crate::fonts::locale::{FontStyle, FontWeight, GenericFamily};

const INTER: &[u8] = include_bytes!("../../../../rune/assets/Inter-Regular.ttf");

/// Clean ASCII prose containing zero contextual/ligature pairs under bundled `Inter-Regular`.
const CLEAN_GAP: &str = "Amber lantern orchard quiet harbor, copper meadow signal drift \
    under a steady coastal breeze. Pebble willow ember tide along the breakwater ";

fn strip_sfnt_tables(base: &[u8], drop_tags: &[[u8; 4]]) -> Vec<u8> {
    let num = u16::from_be_bytes([base[4], base[5]]) as usize;
    let mut tables: Vec<([u8; 4], &[u8])> = Vec::with_capacity(num);
    for rec in base[12..12 + num * 16].as_chunks::<16>().0 {
        let tag: [u8; 4] = rec[0..4].try_into().unwrap();
        if drop_tags.contains(&tag) { continue; }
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

struct XorShift64(u64);
impl XorShift64 {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    fn range(&mut self, bound: usize) -> usize {
        if bound == 0 { 0 } else { (self.next() as usize) % bound }
    }
}

/// Non-contextual font collection (`Inter` with `GSUB` stripped, preserving full `GPOS` kerning
/// and multi-script coverage) for testing arbitrary HarfRust windowed shaping.
fn make_collection() -> (FontCollection, FamilyStack) {
    let mut fonts = FontCollection::new();
    fonts.register_fonts(FontBlob::from_vec(strip_sfnt_tables(INTER, &[*b"GSUB"])), None);
    let mut sans = FamilyStack::new();
    if let Some(id) = fonts.family_id("Inter") {
        fonts.set_generic_families(GenericFamily::SansSerif, [id]);
        sans.push(id);
    }
    (fonts, sans)
}

fn make_contextual_inter() -> (FontCollection, FamilyStack) {
    let mut fonts = FontCollection::new();
    fonts.register_fonts(FontBlob::from_static(INTER), None);
    let mut sans = FamilyStack::new();
    if let Some(id) = fonts.family_id("Inter") {
        fonts.set_generic_families(GenericFamily::SansSerif, [id]);
        sans.push(id);
    }
    (fonts, sans)
}

fn default_span(sans: &FamilyStack, font_size: f32) -> SpanInput<'static> {
    let mut s = SpanInput::plain(sans.clone(), font_size);
    s.weight = FontWeight::NORMAL;
    s.font_style = FontStyle::Normal;
    s.line_height = LineHeight::Absolute(font_size * 1.4);
    s
}

fn assert_shaped_eq_0ulp(label: &str, a: &ShapedParagraph, b: &ShapedParagraph) {
    assert_eq!(a.text_len, b.text_len, "{label}: text_len");
    assert_eq!(a.base_level, b.base_level, "{label}: base_level");
    assert_eq!(a.quantize, b.quantize, "{label}: quantize");
    assert_eq!(a.runs.len(), b.runs.len(), "{label}: runs.len");
    for (i, (ra, rb)) in a.runs.iter().zip(b.runs.iter()).enumerate() {
        assert_eq!(ra.byte_range(), rb.byte_range(), "{label}: run {i} bytes");
        assert_eq!(ra.cluster_range(), rb.cluster_range(), "{label}: run {i} clusters");
        assert_eq!(ra.bidi_level, rb.bidi_level, "{label}: run {i} bidi_level");
        assert_eq!(ra.font_size.to_bits(), rb.font_size.to_bits(), "{label}: run {i} font_size");
        assert_eq!(ra.advance.to_bits(), rb.advance.to_bits(), "{label}: run {i} advance");
        assert_eq!(ra.synth_bold, rb.synth_bold, "{label}: run {i} synth_bold");
        assert_eq!(ra.flags, rb.flags, "{label}: run {i} flags");
        assert_eq!(a.run_coords(i), b.run_coords(i), "{label}: run {i} coords");
        let (fa, fb) = (&a.faces[ra.face_id as usize], &b.faces[rb.face_id as usize]);
        assert_eq!((fa.blob.id(), fa.index, fa.synthesis), (fb.blob.id(), fb.index, fb.synthesis), "{label}: run {i} face");
    }
    assert_eq!(a.clusters.len(), b.clusters.len(), "{label}: clusters.len");
    for (i, (ca, cb)) in a.clusters.iter().zip(b.clusters.iter()).enumerate() {
        assert_eq!(a.cluster_byte_range(i), b.cluster_byte_range(i), "{label}: cluster {i} byte_range");
        assert_eq!(ca.flags, cb.flags, "{label}: cluster {i} flags");
        assert_eq!(ca.advance.to_bits(), cb.advance.to_bits(), "{label}: cluster {i} advance");
        assert_eq!(a.l1_class(i), b.l1_class(i), "{label}: cluster {i} l1_class");
        if ca.is_inline_glyph() {
            assert_eq!(ca.glyph_data, cb.glyph_data, "{label}: cluster {i} inline glyph_id");
        } else {
            let (gla, glb) = (a.cluster_glyph_len(i), b.cluster_glyph_len(i));
            assert_eq!(gla, glb, "{label}: cluster {i} glyph_len");
            for k in 0..gla {
                let (ga, gb) = (a.glyphs[ca.glyph_data as usize + k], b.glyphs[cb.glyph_data as usize + k]);
                assert_eq!(
                    (ga.id, ga.x.to_bits(), ga.y.to_bits(), ga.advance.to_bits()),
                    (gb.id, gb.x.to_bits(), gb.y.to_bits(), gb.advance.to_bits()),
                    "{label}: cluster {i} glyph {k}",
                );
            }
        }
    }
    assert_eq!(a.ligature_advances().len(), b.ligature_advances().len(), "{label}: ligature_advances.len");
    for ((ca, va), (cb, vb)) in a.ligature_advances().iter().zip(b.ligature_advances().iter()) {
        assert_eq!((ca, va.to_bits()), (cb, vb.to_bits()), "{label}: ligature_advances");
    }
    assert_eq!(a.l1_resettable_clusters(), b.l1_resettable_clusters(), "{label}: l1_resettable");
    assert_eq!(a.logical_items(), b.logical_items(), "{label}: logical_items");
}

fn shape_cold(
    fonts: &FontCollection,
    span: &SpanInput<'_>,
    text: &str,
    base: BaseDirection,
    ascii_fast: bool,
) -> Arc<ShapedParagraph> {
    let mut sc = EngineScratch::new();
    sc.shaper.ascii_fast_path = ascii_fast;
    sc.shape_paragraph(
        text, span, &[], &[], &[], base, AnalysisMode::default(), LineBreakConfig::default(), true, fonts,
    )
}

#[test]
fn stage1_prng_edit_trace_0ulp_parity_ascii_and_harfrust() {
    let (fonts, sans) = make_collection();
    let span = default_span(&sans, 16.0);
    let snippets = ["AV", "To", "WA", "fi", "ffi", "fl", " ", "quick ", "office ", "WAV"];
    for ascii_fast in [true, false] {
        let mut rng = XorShift64(0x5A17_8115_0001 ^ u64::from(ascii_fast));
        let mut text = "The quick brown fox jumps over the lazy dog with AV To WA fi ffi office workflow. ".repeat(12);
        let mut scratch = EngineScratch::new();
        scratch.shaper.ascii_fast_path = ascii_fast;
        let mut cur = scratch.shape_paragraph(
            &text, &span, &[], &[], &[], BaseDirection::Auto,
            AnalysisMode::default(), LineBreakConfig::default(), true, &fonts,
        );
        let mut hits = 0usize;
        for step in 0_usize..80 {
            let old_text = text.clone();
            let pos = rng.range(text.len() + 1);
            let del = rng.range((text.len() - pos).min(6) + 1);
            let ins = if step.is_multiple_of(3) { "" } else { snippets[rng.range(snippets.len())] };
            text.replace_range(pos..pos + del, ins);
            let (is_plain, has_bidi, has_brack) = scan_text_flags(&text);
            let params = IncrementalShapeParams {
                old_shaped: &cur,
                old_text: &old_text,
                new_text: &text,
                edit_start: pos,
                old_edit_end: pos + del,
                new_edit_end: pos + ins.len(),
                default_span: &span,
                default_style_idx: 0,
                base_direction: BaseDirection::Auto,
                mode: AnalysisMode::default(),
                line_break: LineBreakConfig::default(),
                whole_text_is_plain_ascii: is_plain,
                has_bidi,
                has_brackets_or_explicit: has_brack,
                verified_faces: None,
                old_certified_ascii_table: None,
            };
            let cold = shape_cold(&fonts, &span, &text, BaseDirection::Auto, ascii_fast);
            if let Some(out) = scratch.try_shape_incremental(&fonts, &params) {
                hits += 1;
                assert_shaped_eq_0ulp(&format!("ascii_fast={ascii_fast} step={step}"), &out.shaped, &cold);
                cur = out.shaped;
            } else {
                cur = cold;
            }
        }
        assert!(hits >= 70, "expected most edits to hit Stage-1 incremental (got {hits}/80)");
    }
}

#[test]
fn stage1_scaling_2k_vs_32k_bounded_work_counters() {
    let (fonts, sans) = make_collection();
    let span = default_span(&sans, 15.0);
    let seed = "The quick brown fox jumps over the lazy dog with AV To WA fi ffi kerning. ";
    for target_len in [2_048_usize, 32_768_usize] {
        let mut text = seed.repeat(target_len / seed.len() + 1);
        text.truncate(target_len);
        let mut scratch = EngineScratch::new();
        scratch.shaper.ascii_fast_path = false; // Force HarfRust so harf_bytes_submitted measures shaping directly.
        let old = scratch.shape_paragraph(
            &text, &span, &[], &[], &[], BaseDirection::Ltr,
            AnalysisMode::default(), LineBreakConfig::default(), true, &fonts,
        );
        let before_analyzed = scratch.analyzer.analyzed_bytes();
        let before_harf = scratch.shaper.harf_bytes_submitted();

        let mid = text.len() / 2;
        let mut next = text.clone();
        next.insert(mid, 'X');
        let params = IncrementalShapeParams {
            old_shaped: &old,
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
        };
        let out = scratch.try_shape_incremental(&fonts, &params).expect("incremental hit");
        let delta_analyzed = scratch.analyzer.analyzed_bytes() - before_analyzed;
        let delta_harf = scratch.shaper.harf_bytes_submitted() - before_harf;
        assert!(delta_analyzed <= 1_024, "len={target_len}: analyzed_bytes={delta_analyzed} > 1024");
        assert!(delta_harf <= 1_024, "len={target_len}: harf_bytes={delta_harf} > 1024");

        let cold = shape_cold(&fonts, &span, &next, BaseDirection::Ltr, false);
        assert_shaped_eq_0ulp(&format!("scaling len={target_len}"), &out.shaped, &cold);
    }
}

#[test]
fn stage1_fail_closed_on_brackets_newlines_controls_and_unseen_face() {
    let (fonts, sans) = make_collection();
    let span = default_span(&sans, 14.0);
    let base_text = "Alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu nu xi omicron pi. ".repeat(6);
    let mut scratch = EngineScratch::new();
    let old = scratch.shape_paragraph(
        &base_text, &span, &[], &[], &[], BaseDirection::Auto,
        AnalysisMode::default(), LineBreakConfig::default(), true, &fonts,
    );
    let mid = base_text.len() / 2;
    for bad in ["\n", "\r", "\t", "\u{2029}", "\u{0085}", "\u{200B}", "\u{2066}", "(", ")", "\u{E000}"] {
        let mut next = base_text.clone();
        next.insert_str(mid, bad);
        let params = IncrementalShapeParams {
            old_shaped: &old,
            old_text: &base_text,
            new_text: &next,
            edit_start: mid,
            old_edit_end: mid,
            new_edit_end: mid + bad.len(),
            default_span: &span,
            default_style_idx: 0,
            base_direction: BaseDirection::Auto,
            mode: AnalysisMode::default(),
            line_break: LineBreakConfig::default(),
            whole_text_is_plain_ascii: false,
            has_bidi: false,
            has_brackets_or_explicit: false,
            verified_faces: None,
            old_certified_ascii_table: None,
        };
        assert!(scratch.try_shape_incremental(&fonts, &params).is_none(), "must fail closed on {bad:?}");
    }

    // Unseen face outside verified_faces must abort to cold.
    let mut next = base_text.clone();
    next.insert(mid, 'Z');
    let params = IncrementalShapeParams {
        old_shaped: &old,
        old_text: &base_text,
        new_text: &next,
        edit_start: mid,
        old_edit_end: mid,
        new_edit_end: mid + 1,
        default_span: &span,
        default_style_idx: 0,
        base_direction: BaseDirection::Auto,
        mode: AnalysisMode::default(),
        line_break: LineBreakConfig::default(),
        whole_text_is_plain_ascii: true,
        has_bidi: false,
        has_brackets_or_explicit: false,
        verified_faces: Some(&[VerifiedFace { blob_id: 0xDEAD_BEEF, face_index: 99, window_safe: true }]),
        old_certified_ascii_table: None,
    };
    assert!(scratch.try_shape_incremental(&fonts, &params).is_none(), "unseen face must abort");
}

#[test]
fn stage1_preserves_adjacent_same_face_distinct_script_prefix_and_suffix_runs() {
    use crate::engine::breaker::splice::{IncrementalBreakDiff, rebreak_incremental_from, scan_broken_top2};
    use crate::engine::{Alignment, BreakParams, BrokenParagraph};

    let (fonts, sans) = make_collection();
    let span = default_span(&sans, 14.0);
    let prefix = "Hello Привет Alpha Бета Gamma Дельта ";
    let mid_part = "The quick brown fox jumps over the lazy dog repeatedly in the middle section. ".repeat(5);
    let suffix = " Tail Latin Кириллица Omega Сигма end.";
    let old_text = format!("{prefix}{mid_part}{suffix}");

    let mut scratch = EngineScratch::new();
    let old_shaped = scratch.shape_paragraph(
        &old_text, &span, &[], &[], &[], BaseDirection::Ltr,
        AnalysisMode::default(), LineBreakConfig::default(), true, &fonts,
    );
    // Inter covers both Latin and Cyrillic, so the prefix must contain multiple adjacent
    // same-face runs split only by script boundary.
    assert!(old_shaped.runs.len() >= 6, "expected distinct Latin/Cyrillic runs (got {})", old_shaped.runs.len());
    assert_eq!(old_shaped.faces.len(), 1, "Inter must serve both Latin and Cyrillic with one face");

    let break_params = BreakParams { max_width: Some(240.0), alignment: Alignment::Start, ..BreakParams::default() };
    let old_bp = scratch.break_paragraph(Arc::clone(&old_shaped), &break_params);

    let edit_at = prefix.len() + mid_part.len() / 2;
    let mut new_text = old_text.clone();
    new_text.insert_str(edit_at, "XYZ");
    let params = IncrementalShapeParams {
        old_shaped: &old_shaped,
        old_text: &old_text,
        new_text: &new_text,
        edit_start: edit_at,
        old_edit_end: edit_at,
        new_edit_end: edit_at + 3,
        default_span: &span,
        default_style_idx: 0,
        base_direction: BaseDirection::Ltr,
        mode: AnalysisMode::default(),
        line_break: LineBreakConfig::default(),
        whole_text_is_plain_ascii: false,
        has_bidi: false,
        has_brackets_or_explicit: false,
        verified_faces: None,
        old_certified_ascii_table: None,
    };
    let out = scratch.try_shape_incremental(&fonts, &params).expect("must hit Stage-1 incremental");
    assert_eq!(out.run_delta, 0, "untouched prefix/suffix distinct-script runs must not coalesce");
    let cold_shaped = shape_cold(&fonts, &span, &new_text, BaseDirection::Ltr, true);
    assert_shaped_eq_0ulp("same_face_distinct_script_prefix", &out.shaped, &cold_shaped);

    let diff = IncrementalBreakDiff {
        diff_start_byte: out.diff_start_byte,
        diff_end_old_byte: out.diff_end_old_byte,
        diff_end_new_byte: out.diff_end_new_byte,
        byte_delta: out.byte_delta,
        cluster_delta: out.cluster_delta,
        run_delta: out.run_delta,
    };
    let mut target = BrokenParagraph::empty();
    let _ = rebreak_incremental_from(
        &old_bp, &mut target, &out.shaped, diff, &break_params,
        Some(scan_broken_top2(&old_bp)), &mut scratch.breaker_scratch,
    )
    .expect("must hit Stage-2 incremental with untouched multi-run prefix");
    let mut cold_sc = EngineScratch::new();
    let cold_bp = cold_sc.break_paragraph(cold_shaped, &break_params);
    assert_eq!(target.lines.len(), cold_bp.lines.len());
    assert_eq!(target.glyph_slices, cold_bp.glyph_slices, "prefix/suffix glyph_slices must match cold 1:1");
}

#[test]
fn stage1_run_advance_0ulp_parity_on_2048_n_to_h_no_kern_14px() {
    use crate::engine::Feature;

    let (fonts, sans) = make_collection();
    let no_kern = [Feature::new(*b"kern", 0)];
    let mut span = default_span(&sans, 14.0);
    span.features = &no_kern;

    let old_text = "n".repeat(2_048);
    let mut new_text = old_text.clone();
    new_text.replace_range(1_024..1_025, "h");

    for ascii_fast in [true, false] {
        let mut scratch = EngineScratch::new();
        scratch.shaper.ascii_fast_path = ascii_fast;
        let old_shaped = scratch.shape_paragraph(
            &old_text, &span, &[], &[], &[], BaseDirection::Ltr,
            AnalysisMode::default(), LineBreakConfig::default(), true, &fonts,
        );
        let params = IncrementalShapeParams {
            old_shaped: &old_shaped,
            old_text: &old_text,
            new_text: &new_text,
            edit_start: 1_024,
            old_edit_end: 1_025,
            new_edit_end: 1_025,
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
        };
        let out = scratch.try_shape_incremental(&fonts, &params).expect("must hit Stage-1 incremental");
        let cold = shape_cold(&fonts, &span, &new_text, BaseDirection::Ltr, ascii_fast);
        assert_eq!(out.shaped.runs.len(), 1);
        assert_eq!(cold.runs.len(), 1);
        assert_eq!(
            out.shaped.runs[0].advance.to_bits(),
            cold.runs[0].advance.to_bits(),
            "ascii_fast={ascii_fast}: 2048 'n'->'h' at 14px kern=0 must match ShapedRun.advance bit-for-bit",
        );
        assert_shaped_eq_0ulp(&format!("2048_n_to_h ascii_fast={ascii_fast}"), &out.shaped, &cold);
    }
}

#[test]
fn stage1_contextual_face_audit_certifies_clean_ascii_and_rejects_harfrust_window() {
    assert!(!face_is_window_safe(INTER, 0), "bundled Inter carries contextual GSUB lookups");
    let stripped = strip_sfnt_tables(INTER, &[*b"GSUB"]);
    assert!(face_is_window_safe(&stripped, 0), "GSUB-stripped Inter with GPOS PairPos only is window-safe");
    assert!(!face_is_window_safe(&[], 0), "unparseable font must fail closed");

    let (fonts, sans) = make_contextual_inter();
    let span = default_span(&sans, 14.0);
    let old_text = CLEAN_GAP.repeat(12);
    let mid = old_text.len() / 2;
    let mut new_text = old_text.clone();
    new_text.insert(mid, 'm');

    // With AsciiShapeTable enabled, clean ASCII prose under contextual Inter is certified & hits.
    let mut fast_sc = EngineScratch::new();
    let old_fast = fast_sc.shape_paragraph(
        &old_text, &span, &[], &[], &[], BaseDirection::Ltr,
        AnalysisMode::default(), LineBreakConfig::default(), true, &fonts,
    );
    let params = IncrementalShapeParams {
        old_shaped: &old_fast,
        old_text: &old_text,
        new_text: &new_text,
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
    };
    let out = fast_sc.try_shape_incremental(&fonts, &params).expect("clean ASCII on Inter must hit via AsciiShapeTable");
    let cold = shape_cold(&fonts, &span, &new_text, BaseDirection::Ltr, false);
    assert_shaped_eq_0ulp("contextual_inter_clean_ascii", &out.shaped, &cold);

    // With AsciiShapeTable disabled (forced HarfRust), contextual Inter MUST fail closed!
    let mut harf_sc = EngineScratch::new();
    harf_sc.shaper.ascii_fast_path = false;
    assert!(
        harf_sc.try_shape_incremental(&fonts, &params).is_none(),
        "contextual face without AsciiShapeTable certification must fail closed to full-run shaping",
    );
}

fn expected_builder_bytes(b: &ShapedParagraphBuilder) -> usize {
    fn vb<T>(v: &Vec<T>) -> usize {
        v.capacity().saturating_mul(std::mem::size_of::<T>())
    }
    let ShapedParagraphBuilder {
        text_len: _,
        base_level: _,
        quantize: _,
        has_notdef: _,
        runs,
        run_style_indices,
        clusters,
        glyphs,
        faces,
        font_metrics,
        normalized_coords,
        span_metrics,
        span_flags,
        style_span_ids,
        cluster_style_indices,
        has_multi_span_cluster: _,
        expected_clusters: _,
        ligature_advances,
        large_cluster_byte_lens,
        large_cluster_glyph_lens,
        large_run_coords,
        para_base_levels,
        l1_resettable_clusters,
        isolate_events,
    } = b;
    std::mem::size_of::<ShapedParagraphBuilder>()
        + vb(runs)
        + vb(run_style_indices)
        + vb(clusters)
        + vb(glyphs)
        + vb(faces)
        + vb(font_metrics)
        + vb(normalized_coords)
        + vb(span_metrics)
        + vb(span_flags)
        + vb(style_span_ids)
        + vb(cluster_style_indices)
        + vb(ligature_advances)
        + vb(large_cluster_byte_lens)
        + vb(large_cluster_glyph_lens)
        + vb(large_run_coords)
        + vb(para_base_levels)
        + vb(l1_resettable_clusters)
        + vb(isolate_events)
}

fn plain_ltr_params<'a>(
    old_shaped: &'a ShapedParagraph,
    old_text: &'a str,
    new_text: &'a str,
    edit_start: usize,
    old_edit_end: usize,
    new_edit_end: usize,
    default_span: &'a SpanInput<'a>,
) -> IncrementalShapeParams<'a> {
    IncrementalShapeParams {
        old_shaped,
        old_text,
        new_text,
        edit_start,
        old_edit_end,
        new_edit_end,
        default_span,
        default_style_idx: 0,
        base_direction: BaseDirection::Ltr,
        mode: AnalysisMode::default(),
        line_break: LineBreakConfig::default(),
        whole_text_is_plain_ascii: true,
        has_bidi: false,
        has_brackets_or_explicit: false,
        verified_faces: None,
        old_certified_ascii_table: None,
    }
}

#[test]
fn stage1_window_builder_reused_accounted_shrunk_and_cleared() {
    let fresh = Shaper::new();
    assert!(fresh.window_builder.is_none());
    assert_eq!(fresh.window_builder_retained_bytes(), 0);
    assert_eq!(fresh.retained_bytes(), 0);

    let (fonts, sans) = make_collection();
    let span = default_span(&sans, 14.0);
    let mid = 1_024;

    for ascii_fast in [true, false] {
        let mut scratch = EngineScratch::new();
        scratch.shaper.ascii_fast_path = ascii_fast;
        let mut text = "a".repeat(2_048);
        let mut cur = scratch.shape_paragraph(
            &text,
            &span,
            &[],
            &[],
            &[],
            BaseDirection::Ltr,
            AnalysisMode::default(),
            LineBreakConfig::default(),
            true,
            &fonts,
        );
        assert!(
            scratch.shaper.window_builder.is_none(),
            "static shape_paragraph must stay lazy",
        );
        assert_eq!(scratch.shaper.window_builder_retained_bytes(), 0);

        let mut next = text.clone();
        next.replace_range(mid..mid + 1, "n");
        let params = plain_ltr_params(&cur, &text, &next, mid, mid + 1, mid + 1, &span);
        let out = scratch
            .try_shape_incremental(&fonts, &params)
            .expect("first incremental hit");
        let cold = shape_cold(&fonts, &span, &next, BaseDirection::Ltr, ascii_fast);
        assert_shaped_eq_0ulp(
            &format!("wb_reuse ascii_fast={ascii_fast} init"),
            &out.shaped,
            &cold,
        );
        text = next;
        cur = out.shaped;

        let b = scratch
            .shaper
            .window_builder
            .as_deref()
            .expect("window_builder allocated");
        let box_ptr = std::ptr::from_ref(b);
        let runs_id = (b.runs.as_ptr(), b.runs.capacity());
        let run_style_id = (b.run_style_indices.as_ptr(), b.run_style_indices.capacity());
        let clusters_id = (b.clusters.as_ptr(), b.clusters.capacity());
        let glyphs_id = (b.glyphs.as_ptr(), b.glyphs.capacity());
        let faces_id = (b.faces.as_ptr(), b.faces.capacity());
        let metrics_id = (b.font_metrics.as_ptr(), b.font_metrics.capacity());
        assert!(
            runs_id.1 > 0
                && run_style_id.1 > 0
                && clusters_id.1 > 0
                && faces_id.1 > 0
                && metrics_id.1 > 0
        );
        let expected_wb = expected_builder_bytes(b);
        assert_eq!(scratch.shaper.window_builder_retained_bytes(), expected_wb);

        let with_wb = scratch.shaper.retained_bytes();
        let saved = scratch.shaper.window_builder.take();
        assert_eq!(with_wb - scratch.shaper.retained_bytes(), expected_wb);
        scratch.shaper.window_builder = saved;
        assert!(crate::engine::shaper::total_retained_bytes() >= with_wb);

        for (step, ch) in ["h", "m", "n", "o"].into_iter().enumerate() {
            let mut next = text.clone();
            next.replace_range(mid..mid + 1, ch);
            let params = plain_ltr_params(&cur, &text, &next, mid, mid + 1, mid + 1, &span);
            let out = scratch
                .try_shape_incremental(&fonts, &params)
                .expect("warm incremental hit");
            let cold = shape_cold(&fonts, &span, &next, BaseDirection::Ltr, ascii_fast);
            assert_shaped_eq_0ulp(
                &format!("wb_reuse ascii_fast={ascii_fast} step={step}"),
                &out.shaped,
                &cold,
            );
            text = next;
            cur = out.shaped;

            let b = scratch
                .shaper
                .window_builder
                .as_deref()
                .expect("window_builder retained");
            assert_eq!(std::ptr::from_ref(b), box_ptr);
            assert_eq!((b.runs.as_ptr(), b.runs.capacity()), runs_id);
            assert_eq!(
                (b.run_style_indices.as_ptr(), b.run_style_indices.capacity()),
                run_style_id,
            );
            assert_eq!((b.clusters.as_ptr(), b.clusters.capacity()), clusters_id);
            assert_eq!((b.glyphs.as_ptr(), b.glyphs.capacity()), glyphs_id);
            assert_eq!((b.faces.as_ptr(), b.faces.capacity()), faces_id);
            assert_eq!(
                (b.font_metrics.as_ptr(), b.font_metrics.capacity()),
                metrics_id
            );
            assert_eq!(scratch.shaper.retained_bytes(), with_wb);
        }

        // Dirty metadata and oversized capacity (> 4,096) are reset and shrunk on the next call.
        let b = scratch
            .shaper
            .window_builder
            .as_deref_mut()
            .expect("window_builder mut");
        b.clusters.reserve(16_384);
        assert!(b.clusters.capacity() > 4_096);
        b.has_multi_span_cluster = true;
        b.l1_resettable_clusters.push(0);
        b.isolate_events.push((0, 1));
        b.para_base_levels.push((0, BidiLevel::new(1)));

        let mut next = text.clone();
        next.replace_range(mid..mid + 1, "r");
        let params = plain_ltr_params(&cur, &text, &next, mid, mid + 1, mid + 1, &span);
        let out = scratch
            .try_shape_incremental(&fonts, &params)
            .expect("hit after reset");
        let cold = shape_cold(&fonts, &span, &next, BaseDirection::Ltr, ascii_fast);
        assert_shaped_eq_0ulp(
            &format!("wb_reset ascii_fast={ascii_fast}"),
            &out.shaped,
            &cold,
        );
        text = next;
        cur = out.shaped;

        let b = scratch
            .shaper
            .window_builder
            .as_deref()
            .expect("window_builder retained");
        assert!(
            b.clusters.capacity() <= 4_096,
            "oversized vec must shrink (got {})",
            b.clusters.capacity(),
        );
        assert!(!b.has_multi_span_cluster);
        assert!(b.l1_resettable_clusters.is_empty());
        assert!(b.isolate_events.is_empty());
        assert!(b.para_base_levels.is_empty());
        assert_eq!(
            scratch.shaper.window_builder_retained_bytes(),
            expected_builder_bytes(b),
        );

        // Failing window shaping restores and clears the pooled builder rather than dropping it.
        let box_before_fail = std::ptr::from_ref(b);
        scratch.analyzer.analyze_window(
            &text,
            0..16,
            BaseDirection::Ltr,
            AnalysisMode::default(),
            LineBreakConfig::default(),
            &[],
            true,
            &mut scratch.analysis,
        );
        assert!(
            scratch
                .shaper
                .shape_window(
                    text.len() as u32,
                    cur.base_level,
                    cur.quantize,
                    &text,
                    0..16,
                    &scratch.analysis,
                    &span,
                    &fonts,
                    Some(&[]),
                    false,
                )
                .is_none(),
            "empty verified_faces must reject window shaping",
        );
        let b = scratch
            .shaper
            .window_builder
            .as_deref()
            .expect("builder restored on failure");
        assert_eq!(std::ptr::from_ref(b), box_before_fail);
        assert!(b.runs.is_empty() && b.clusters.is_empty() && b.faces.is_empty());

        scratch.shaper.clear_caches();
        assert!(scratch.shaper.window_builder.is_none());
        assert_eq!(scratch.shaper.window_builder_retained_bytes(), 0);
        assert_eq!(scratch.shaper.retained_bytes(), 0);
    }
}

#[test]
fn stage1_window_builder_resets_across_outer_pad_retry() {
    let (fonts, sans) = make_collection();
    let span = default_span(&sans, 14.0);
    let old_text = "a".repeat(2_048);
    let mid = 1_024;
    let mut new_text = old_text.clone();
    new_text.replace_range(mid..mid + 1, "h");

    let mut scratch = EngineScratch::new();
    scratch.shaper.ascii_fast_path = false;
    let mut old_shaped = scratch.shape_paragraph(
        &old_text,
        &span,
        &[],
        &[],
        &[],
        BaseDirection::Ltr,
        AnalysisMode::default(),
        LineBreakConfig::default(),
        true,
        &fonts,
    );

    let mut warm_text = old_text.clone();
    warm_text.replace_range(mid..mid + 1, "n");
    let warm_params = plain_ltr_params(
        &old_shaped,
        &old_text,
        &warm_text,
        mid,
        mid + 1,
        mid + 1,
        &span,
    );
    let _ = scratch
        .try_shape_incremental(&fonts, &warm_params)
        .expect("warm incremental hit");
    let box_ptr = std::ptr::from_ref(
        scratch
            .shaper
            .window_builder
            .as_deref()
            .expect("pooled builder"),
    );

    // Perturb the entire OUTER_PADS[0] (96) left seam collar so pass 0 fails seam verification
    // and retries with OUTER_PADS[1] (384) against the same pooled builder.
    for c in &mut Arc::get_mut(&mut old_shaped)
        .expect("unique old_shaped")
        .clusters[920..=996]
    {
        c.advance += 1.0;
    }
    let before_harf = scratch.shaper.harf_bytes_submitted();
    let retry_params = plain_ltr_params(
        &old_shaped,
        &old_text,
        &new_text,
        mid,
        mid + 1,
        mid + 1,
        &span,
    );
    let out = scratch
        .try_shape_incremental(&fonts, &retry_params)
        .expect("retry pass must succeed");
    let harf_delta = scratch.shaper.harf_bytes_submitted() - before_harf;
    assert!(
        out.diff_start_byte < mid - OUTER_PADS[0],
        "expected expansion past OUTER_PADS[0]",
    );
    assert!(
        harf_delta > 2 * OUTER_PADS[1],
        "expected both OUTER_PADS passes to run (got {harf_delta})",
    );

    let b = scratch
        .shaper
        .window_builder
        .as_deref()
        .expect("builder retained after retry");
    assert_eq!(std::ptr::from_ref(b), box_ptr);
    assert!(
        b.clusters.len() < harf_delta,
        "builder must reset between OUTER_PADS passes",
    );
    assert_eq!(
        scratch.shaper.window_builder_retained_bytes(),
        expected_builder_bytes(b),
    );

    let cold = shape_cold(&fonts, &span, &new_text, BaseDirection::Ltr, false);
    assert_shaped_eq_0ulp("outer_pad_retry_pooled_builder", &out.shaped, &cold);
}

#[test]
fn dirty_advances_inline_dedup_and_heap_spill_parity() {
    let mut d = splice::DirtyAdvances::new();
    assert!(d.as_slice().is_empty());
    assert!(matches!(d, splice::DirtyAdvances::Inline { .. }));

    for idx in [3, 1, 3, 4, 1, 2] {
        d.push(idx);
    }
    assert_eq!(d.as_slice(), [3, 1, 4, 2]);
    assert!(matches!(d, splice::DirtyAdvances::Inline { .. }));

    d.push(9);
    assert_eq!(d.as_slice(), [3, 1, 4, 2, 9]);
    assert!(matches!(d, splice::DirtyAdvances::Heap(_)));

    for idx in [3, 9, 7, 0] {
        d.push(idx);
    }
    assert_eq!(d.as_slice(), [3, 1, 4, 2, 9, 7, 0]);

    let mut rng = XorShift64(0xD1A7_0082_0001);
    let mut dut = splice::DirtyAdvances::new();
    let mut oracle: Vec<usize> = Vec::new();
    for _ in 0..64 {
        let idx = rng.range(16);
        dut.push(idx);
        if !oracle.contains(&idx) {
            oracle.push(idx);
        }
        assert_eq!(dut.as_slice(), oracle.as_slice());
        assert_eq!(
            matches!(dut, splice::DirtyAdvances::Heap(_)),
            oracle.len() > 4,
        );
    }
}

#[test]
fn splice_propagates_has_notdef_conservatively() {
    let (fonts, sans) = make_collection();
    let span = default_span(&sans, 14.0);
    let old_text = "a".repeat(2_048);
    let mid = 1_024;
    let mut scratch = EngineScratch::new();
    scratch.shaper.ascii_fast_path = false;
    let mut old = scratch.shape_paragraph(
        &old_text, &span, &[], &[], &[], BaseDirection::Ltr,
        AnalysisMode::default(), LineBreakConfig::default(), true, &fonts,
    );
    assert!(!old.has_notdef);

    // Clean edit into clean paragraph leaves both `has_notdef` and `window_has_notdef` false.
    let mut clean_text = old_text.clone();
    clean_text.replace_range(mid..mid + 1, "h");
    let clean_params = plain_ltr_params(&old, &old_text, &clean_text, mid, mid + 1, mid + 1, &span);
    let clean_out = scratch.try_shape_incremental(&fonts, &clean_params).expect("clean splice");
    assert!(!clean_out.shaped.has_notdef && !clean_out.window_has_notdef);

    // Edit inserting an unmapped glyph sets both `window_has_notdef` and `shaped.has_notdef`.
    let cjk = "\u{6F22}";
    let mut bad_text = old_text.clone();
    bad_text.replace_range(mid..mid + 1, cjk);
    let mut bad_params =
        plain_ltr_params(&old, &old_text, &bad_text, mid, mid + 1, mid + cjk.len(), &span);
    bad_params.whole_text_is_plain_ascii = false;
    let bad_out = scratch.try_shape_incremental(&fonts, &bad_params).expect("notdef splice");
    assert!(bad_out.window_has_notdef && bad_out.shaped.has_notdef);

    // Conservative propagation: `old.has_notdef` stays set on a clean window edit.
    Arc::get_mut(&mut old).expect("unique").has_notdef = true;
    let prop_params = plain_ltr_params(&old, &old_text, &clean_text, mid, mid + 1, mid + 1, &span);
    let prop_out = scratch.try_shape_incremental(&fonts, &prop_params).expect("prop splice");
    assert!(prop_out.shaped.has_notdef && !prop_out.window_has_notdef);
}
