//! Stage-1 incremental shaping & 21-field `ShapedParagraph` splice parity, fallback, and
//! deterministic `O(window)` work-counter tests (`#8115`).

use std::sync::Arc;

use super::*;
use crate::engine::{EngineScratch, FamilyStack, LineBreakConfig, LineHeight, SpanInput};
use crate::fonts::blob::FontBlob;
use crate::fonts::collection::FontCollection;
use crate::fonts::locale::{FontStyle, FontWeight, GenericFamily};

const INTER: &[u8] = include_bytes!("../../../../rune/assets/Inter-Regular.ttf");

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

fn make_collection() -> (FontCollection, FamilyStack) {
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
    assert_eq!(a.ligature_advances.len(), b.ligature_advances.len(), "{label}: ligature_advances.len");
    for ((ca, va), (cb, vb)) in a.ligature_advances.iter().zip(b.ligature_advances.iter()) {
        assert_eq!((ca, va.to_bits()), (cb, vb.to_bits()), "{label}: ligature_advances");
    }
    assert_eq!(a.l1_resettable_clusters, b.l1_resettable_clusters, "{label}: l1_resettable");
    assert_eq!(a.logical_items, b.logical_items, "{label}: logical_items");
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
        next.insert_str(mid, "X");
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
        };
        assert!(scratch.try_shape_incremental(&fonts, &params).is_none(), "must fail closed on {bad:?}");
    }

    // Unseen face outside verified_faces must abort to cold.
    let mut next = base_text.clone();
    next.insert_str(mid, "Z");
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
        verified_faces: Some(&[(0xDEAD_BEEF, 99)]),
    };
    assert!(scratch.try_shape_incremental(&fonts, &params).is_none(), "unseen face must abort");
}