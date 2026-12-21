//! Unit and 0-ULP differential parity tests for per-[`super::Shaper`] ASCII face-coverage caching,
//! `same_font_query_as` sub-run splitting in `shape_segment`, and contextual `!whole_text` ASCII
//! shaping.

#![forbid(unsafe_code)]

use std::sync::Arc;

use crate::engine::shaped::RUN_FLAG_HAS_MULTI_SPAN;
use crate::engine::{
    AnalysisMode, BaseDirection, EngineScratch, FamilyStack, Feature, LineBreakConfig,
    ShapedParagraph, SpanInput, Variation,
};
use crate::fonts::blob::FontBlob;
use crate::fonts::collection::{FamilyId, FontCollection};
use crate::fonts::locale::{Attributes, FontStyle, FontWeight, FontWidth, GenericFamily, Script};

use super::super::ascii_table::{scan_plain_ascii, scan_plain_ascii_or_ui_punct};
use super::AsciiFontHint;
use super::cluster_map::GraphemeCluster;
use super::face_select::{ASCII_COV_CACHE_SLOTS, FaceBucketCache, select_face_for_cluster_cached};

const INTER_REG: &[u8] = include_bytes!("../../../../rune-text-fonts/assets/Inter-Regular.ttf");
const INTER_SEMI: &[u8] = include_bytes!("../../../../rune-text-fonts/assets/Inter-SemiBold.ttf");
const IBM_MONO: &[u8] =
    include_bytes!("../../../../rune-text-fonts/assets/IBMPlexMono-Regular.ttf");
const INTER_VAR: &[u8] =
    include_bytes!("../../../../../themes/opencode/assets/fonts/InterVariable.ttf");

fn assert_shaped_0ulp(expected: &ShapedParagraph, actual: &ShapedParagraph, label: &str) {
    assert_eq!(expected.runs.len(), actual.runs.len(), "{label}: run count");
    for (i, (er, ar)) in expected.runs.iter().zip(actual.runs.iter()).enumerate() {
        assert_eq!(er.byte_start, ar.byte_start, "{label}: run {i} byte_start");
        assert_eq!(er.byte_end, ar.byte_end, "{label}: run {i} byte_end");
        assert_eq!(
            er.cluster_start, ar.cluster_start,
            "{label}: run {i} cluster_start"
        );
        assert_eq!(
            er.cluster_end, ar.cluster_end,
            "{label}: run {i} cluster_end"
        );
        assert_eq!(
            er.glyph_start, ar.glyph_start,
            "{label}: run {i} glyph_start"
        );
        assert_eq!(er.glyph_end, ar.glyph_end, "{label}: run {i} glyph_end");
        assert_eq!(er.span_id, ar.span_id, "{label}: run {i} span_id");
        assert_eq!(
            er.font_size.to_bits(),
            ar.font_size.to_bits(),
            "{label}: run {i} font_size"
        );
        assert_eq!(
            er.advance.to_bits(),
            ar.advance.to_bits(),
            "{label}: run {i} advance"
        );
        assert_eq!(er.bidi_level, ar.bidi_level, "{label}: run {i} bidi_level");
        assert_eq!(er.flags, ar.flags, "{label}: run {i} flags");
        let ef = &expected.faces[er.face_id as usize];
        let af = &actual.faces[ar.face_id as usize];
        assert_eq!(ef.blob.id(), af.blob.id(), "{label}: run {i} face blob_id");
        assert_eq!(ef.index, af.index, "{label}: run {i} face index");
        assert_eq!(
            ef.synthesis, af.synthesis,
            "{label}: run {i} face synthesis"
        );
    }
    assert_eq!(
        expected.clusters.len(),
        actual.clusters.len(),
        "{label}: cluster count"
    );
    for (i, (ec, ac)) in expected
        .clusters
        .iter()
        .zip(actual.clusters.iter())
        .enumerate()
    {
        assert_eq!(
            ec.byte_start, ac.byte_start,
            "{label}: cluster {i} byte_start"
        );
        assert_eq!(ec.byte_len, ac.byte_len, "{label}: cluster {i} byte_len");
        assert_eq!(
            ec.advance.to_bits(),
            ac.advance.to_bits(),
            "{label}: cluster {i} advance"
        );
        assert_eq!(
            ec.glyph_data, ac.glyph_data,
            "{label}: cluster {i} glyph_data"
        );
        assert_eq!(ec.flags, ac.flags, "{label}: cluster {i} flags");
    }
    assert_eq!(
        expected.glyphs.len(),
        actual.glyphs.len(),
        "{label}: glyph count"
    );
    for (i, (eg, ag)) in expected.glyphs.iter().zip(actual.glyphs.iter()).enumerate() {
        assert_eq!(eg.id, ag.id, "{label}: glyph {i} id");
        assert_eq!(eg.x.to_bits(), ag.x.to_bits(), "{label}: glyph {i} x");
        assert_eq!(eg.y.to_bits(), ag.y.to_bits(), "{label}: glyph {i} y");
        assert_eq!(
            eg.advance.to_bits(),
            ag.advance.to_bits(),
            "{label}: glyph {i} advance"
        );
    }
    assert_eq!(
        expected.run_style_indices, actual.run_style_indices,
        "{label}: run_style_indices"
    );
    assert_eq!(
        expected.cluster_style_indices(),
        actual.cluster_style_indices(),
        "{label}: cluster_style_indices",
    );
    assert_eq!(
        expected.normalized_coords, actual.normalized_coords,
        "{label}: normalized_coords"
    );
}

fn shape_with(
    eng: &mut EngineScratch,
    col: &FontCollection,
    text: &str,
    base: &SpanInput<'_>,
    overrides: &[SpanInput<'_>],
    dir: BaseDirection,
) -> Arc<ShapedParagraph> {
    eng.shape_paragraph(
        text,
        base,
        overrides,
        &[],
        &[],
        dir,
        AnalysisMode::default(),
        LineBreakConfig::default(),
        true,
        col,
    )
}

fn check_parity(
    ref_eng: &mut EngineScratch,
    fast_eng: &mut EngineScratch,
    col: &FontCollection,
    text: &str,
    base: &SpanInput<'_>,
    overrides: &[SpanInput<'_>],
    dir: BaseDirection,
    label: &str,
) -> (u64, Arc<ShapedParagraph>) {
    let expected = shape_with(ref_eng, col, text, base, overrides, dir);
    let hits_before = fast_eng.shaper.ascii_hits;
    let actual = shape_with(fast_eng, col, text, base, overrides, dir);
    assert_shaped_0ulp(&expected, &actual, label);
    (fast_eng.shaper.ascii_hits - hits_before, actual)
}

fn warm_span(eng: &mut EngineScratch, col: &FontCollection, span: &SpanInput<'_>) {
    let long = "amber lantern orchard quiet harbor copper meadow signal drift pebble willow breeze";
    let _ = shape_with(eng, col, long, span, &[], BaseDirection::Ltr);
}

#[test]
fn ascii_coverage_cache_persists_across_shapes_evicts_and_invalidates_on_epoch_and_clear() {
    let mut col = FontCollection::new();
    let reg = col.register_fonts(FontBlob::from_static(INTER_REG), None);
    let inter = reg[0].0;
    let inter_face = reg[0].1[0].clone();
    col.set_generic_families(GenericFamily::SansSerif, [inter]);

    let base = SpanInput::plain(FamilyStack::from_slice(&[inter]), 14.0);
    let mut eng = EngineScratch::new();
    assert_eq!(eng.shaper.face_buckets.ascii_cov_misses(), 0);

    let _ = shape_with(
        &mut eng,
        &col,
        "first paragraph hello",
        &base,
        &[],
        BaseDirection::Ltr,
    );
    let misses_after_first = eng.shaper.face_buckets.ascii_cov_misses();
    assert_eq!(misses_after_first, 1);

    // Subsequent paragraphs must hit the cross-shape ASCII coverage cache without probing cmap.
    let _ = shape_with(
        &mut eng,
        &col,
        "second paragraph world",
        &base,
        &[],
        BaseDirection::Ltr,
    );
    let _ = shape_with(
        &mut eng,
        &col,
        "third 0123456789 !@#$%",
        &base,
        &[],
        BaseDirection::Ltr,
    );
    assert_eq!(
        eng.shaper.face_buckets.ascii_cov_misses(),
        misses_after_first
    );

    // Matching ascii_font_hint bypasses coverage lookup even on a fresh epoch.
    eng.shaper.clear_caches();
    assert_eq!(eng.shaper.face_buckets.ascii_cov_len(), 0);
    assert_eq!(eng.shaper.retained_bytes(), 0);
    let misses_cleared = eng.shaper.face_buckets.ascii_cov_misses();
    eng.shaper.ascii_font_hint = Some(AsciiFontHint {
        blob_id: inter_face.blob().id(),
        index: inter_face.index(),
    });
    let _ = shape_with(
        &mut eng,
        &col,
        "hinted ascii line",
        &base,
        &[],
        BaseDirection::Ltr,
    );
    assert_eq!(eng.shaper.face_buckets.ascii_cov_misses(), misses_cleared);
    eng.shaper.ascii_font_hint = None;

    // Adding a face bumps collection.mutation_epoch() and invalidates cached coverage entries.
    let _ = shape_with(
        &mut eng,
        &col,
        "populate before add",
        &base,
        &[],
        BaseDirection::Ltr,
    );
    let misses_before_add = eng.shaper.face_buckets.ascii_cov_misses();
    assert_eq!(misses_before_add, misses_cleared + 1);
    col.register_fonts(FontBlob::from_static(INTER_SEMI), None);
    let _ = shape_with(
        &mut eng,
        &col,
        "after epoch bump",
        &base,
        &[],
        BaseDirection::Ltr,
    );
    assert_eq!(
        eng.shaper.face_buckets.ascii_cov_misses(),
        misses_before_add + 1
    );

    // Removing a face also bumps mutation_epoch() and invalidates cached coverage entries.
    let misses_before_rm = eng.shaper.face_buckets.ascii_cov_misses();
    assert!(col.unregister_font(
        inter,
        FontWidth::NORMAL,
        FontStyle::Normal,
        FontWeight::new(600.0)
    ));
    let _ = shape_with(
        &mut eng,
        &col,
        "after unregister",
        &base,
        &[],
        BaseDirection::Ltr,
    );
    assert_eq!(
        eng.shaper.face_buckets.ascii_cov_misses(),
        misses_before_rm + 1
    );

    // Per-cluster probe_face_coverage reuses the same cache across distinct printable ASCII chars.
    let mut cache = FaceBucketCache::default();
    let mut fam_buf = Vec::new();
    let latn = Script::from_bytes(*b"Latn");
    let mut cluster = GraphemeCluster::default();
    for ch in ['A', 'z', '5', ':'] {
        cluster.chars.clear();
        cluster.chars.push((ch, false, true));
        assert!(
            select_face_for_cluster_cached(
                &col,
                0,
                &[inter],
                1,
                Attributes::default(),
                latn,
                None,
                &cluster,
                &mut fam_buf,
                &mut cache,
            )
            .is_some()
        );
    }
    assert_eq!(cache.ascii_cov_misses(), 1);

    // UI punctuation virtual bits are checked from the same cached entry.
    let epoch = col.mutation_epoch();
    let punct_mask = scan_plain_ascii_or_ui_punct("a\u{2014}b".as_bytes()).expect("ui punct");
    assert!(cache.face_covers_ascii_or_punct(epoch, &inter_face, punct_mask, false));
    assert!(cache.face_covers_ascii_or_punct(epoch, &inter_face, punct_mask, true));
    assert_eq!(cache.ascii_cov_misses(), 1);

    // Even if a reused raw blob ID were re-registered after unregistering, the epoch bump resets it.
    let reused_id = 999_001_u64;
    let reg_raw = col.register_fonts(
        FontBlob::from_raw_parts(Arc::new(INTER_REG.to_vec()), reused_id),
        None,
    );
    let raw_face = reg_raw[0].1[0].clone();
    let e1 = col.mutation_epoch();
    let ascii_mask = scan_plain_ascii(b"hello").expect("ascii");
    assert!(cache.face_covers_ascii_or_punct(e1, &raw_face, ascii_mask, false));
    let misses_e1 = cache.ascii_cov_misses();
    assert!(cache.face_covers_ascii_or_punct(e1 + 1, &raw_face, ascii_mask, false));
    assert_eq!(cache.ascii_cov_misses(), misses_e1 + 1);

    // Cache stays strictly bounded at ASCII_COV_CACHE_SLOTS with LRU eviction.
    let mut bounded = FaceBucketCache::default();
    let mut faces = Vec::with_capacity(ASCII_COV_CACHE_SLOTS + 1);
    for _ in 0..=ASCII_COV_CACHE_SLOTS {
        let mut c = FontCollection::new();
        let r = c.register_fonts(FontBlob::from_static(INTER_REG), None);
        faces.push(r[0].1[0].clone());
    }
    for f in &faces {
        assert!(bounded.face_covers_ascii_or_punct(1, f, 1_u128 << b'A', false));
    }
    assert_eq!(bounded.ascii_cov_len(), ASCII_COV_CACHE_SLOTS);
    assert_eq!(bounded.ascii_cov_misses(), ASCII_COV_CACHE_SLOTS + 1);
    assert!(bounded.face_covers_ascii_or_punct(1, faces.last().unwrap(), 1_u128 << b'A', false));
    assert_eq!(bounded.ascii_cov_misses(), ASCII_COV_CACHE_SLOTS + 1);
    assert!(bounded.face_covers_ascii_or_punct(1, &faces[0], 1_u128 << b'A', false));
    assert_eq!(bounded.ascii_cov_misses(), ASCII_COV_CACHE_SLOTS + 2);
}

#[test]
fn multi_span_markdown_and_context_parity_0ulp() {
    let mut col = FontCollection::new();
    for bytes in [INTER_REG, INTER_SEMI, IBM_MONO] {
        col.register_fonts(FontBlob::from_static(bytes), None);
    }
    let inter: FamilyId = col.family_id("Inter").expect("Inter");
    let mono: FamilyId = col.family_id("IBM Plex Mono").expect("IBM Plex Mono");
    col.set_generic_families(GenericFamily::SansSerif, [inter]);
    col.set_generic_families(GenericFamily::Monospace, [mono]);

    let mut ref_eng = EngineScratch::new();
    ref_eng.shaper.ascii_fast_path = false;
    let mut fast_eng = EngineScratch::new();

    let base = SpanInput::plain(FamilyStack::from_slice(&[inter]), 14.0);
    let mut bold = base.clone();
    bold.weight = FontWeight::new(600.0);
    bold.span_id = 1;
    let mut italic = base.clone();
    italic.font_style = FontStyle::Italic;
    italic.span_id = 2;
    let mut code = base.clone();
    code.families = FamilyStack::from_slice(&[mono]);
    code.span_id = 3;

    for s in [&base, &bold, &italic, &code] {
        warm_span(&mut fast_eng, &col, s);
    }

    // Rich Markdown-like multi-span text: bold, italic (synthetic oblique), inline code, and ':'.
    let md = "Item 1.a: bold and italic and code_fn plus ()*+-:<=>@[]{}~";
    let b_rng = md.find("bold").unwrap()..md.find("bold").unwrap() + 4;
    let i_rng = md.find("italic").unwrap()..md.find("italic").unwrap() + 6;
    let c_rng = md.find("code_fn").unwrap()..md.find("code_fn").unwrap() + 7;
    let mut ov_b = bold.clone();
    ov_b.range = b_rng;
    let mut ov_i = italic.clone();
    ov_i.range = i_rng;
    let mut ov_c = code.clone();
    ov_c.range = c_rng;
    let (hits, _) = check_parity(
        &mut ref_eng,
        &mut fast_eng,
        &col,
        md,
        &base,
        &[ov_b, ov_i, ov_c],
        BaseDirection::Ltr,
        "markdown mixed bold/italic/code",
    );
    assert!(
        hits >= 4,
        "expected safe multi-span ASCII runs to hit fast path, got {hits}"
    );

    // Safe `Item a: ` prefix split before `bold` must hit AsciiShapeTable via can_shape_in_context.
    let mut ov_tail = bold.clone();
    ov_tail.range = 8..12;
    let (item_hits, _) = check_parity(
        &mut ref_eng,
        &mut fast_eng,
        &col,
        "Item a: bold",
        &base,
        &[ov_tail],
        BaseDirection::Ltr,
        "item prefix colon context",
    );
    assert_eq!(item_hits, 2);

    // Color-only syntax-highlighted spans share same_font_query_as and MUST NOT split a run.
    let color_text = "AV To Wa a->b ()*+-:<=>@[]{}~";
    let color_overrides: Vec<SpanInput<'_>> = (0..color_text.len())
        .map(|i| {
            let mut s = base.clone();
            s.range = i..i + 1;
            s.span_id = (i + 10) as u32;
            s
        })
        .collect();
    let (_, color_para) = check_parity(
        &mut ref_eng,
        &mut fast_eng,
        &col,
        color_text,
        &base,
        &color_overrides,
        BaseDirection::Ltr,
        "color-only syntax spans stay merged",
    );
    assert_eq!(color_para.runs.len(), 1);
    assert_ne!(color_para.runs[0].flags & RUN_FLAG_HAS_MULTI_SPAN, 0);

    // Adjacent different weights resolving to the exact same static Inter-Regular instance merge.
    let mut w410 = base.clone();
    w410.weight = FontWeight::new(410.0);
    w410.range = 2..4;
    w410.span_id = 4;
    let (_, merged_para) = check_parity(
        &mut ref_eng,
        &mut fast_eng,
        &col,
        "AVTo",
        &base,
        &[w410],
        BaseDirection::Ltr,
        "same resolved instance merges",
    );
    assert_eq!(merged_para.runs.len(), 1);
    assert_ne!(merged_para.runs[0].flags & RUN_FLAG_HAS_MULTI_SPAN, 0);

    // Boundary-sensitive punctuation pairs split across bold/regular boundaries.
    for (text, split) in [
        ("1:30", 1..2),
        ("A-B", 1..2),
        ("A- b", 1..4),
        ("a->b", 1..2),
        ("a-b", 1..2),
        ("hello\r\nworld", 6..12),
    ] {
        let mut ov = bold.clone();
        ov.range = split;
        let _ = check_parity(
            &mut ref_eng,
            &mut fast_eng,
            &col,
            text,
            &base,
            &[ov],
            BaseDirection::Ltr,
            text,
        );
    }

    // Combining mark at span boundary (e + U+0301) and multi-byte UTF-8 prefix before ASCII spans.
    let comb = "e\u{0301} bold";
    let mut ov_comb = bold.clone();
    ov_comb.range = 0..1;
    let _ = check_parity(
        &mut ref_eng,
        &mut fast_eng,
        &col,
        comb,
        &base,
        &[ov_comb],
        BaseDirection::Ltr,
        "combining mark at span boundary",
    );

    let prefixed = "h\u{00E9}llo \u{2014} foo bold bar";
    let bs = prefixed.find("bold").unwrap();
    let mut ov_pre = bold.clone();
    ov_pre.range = bs..bs + 4;
    let _ = check_parity(
        &mut ref_eng,
        &mut fast_eng,
        &col,
        prefixed,
        &base,
        &[ov_pre],
        BaseDirection::Ltr,
        "multibyte utf8 prefix before mixed ascii",
    );

    // Mixed RTL/LTR bidi under both LTR and RTL base directions.
    let bidi = "hello \u{05E9}\u{05DC}\u{05D5}\u{05DD} bold world";
    let b_pos = bidi.find("bold").unwrap();
    let mut ov_bidi = bold.clone();
    ov_bidi.range = b_pos..b_pos + 4;
    for dir in [BaseDirection::Ltr, BaseDirection::Rtl] {
        let _ = check_parity(
            &mut ref_eng,
            &mut fast_eng,
            &col,
            bidi,
            &base,
            std::slice::from_ref(&ov_bidi),
            dir,
            "mixed bidi bold",
        );
    }

    // Spacing, size, and feature overrides alongside bold.
    let feats = [Feature::new(*b"tnum", 1)];
    let mut spaced = bold.clone();
    spaced.range = 6..12;
    spaced.letter_spacing = 0.75;
    spaced.word_spacing = 2.0;
    spaced.font_size = 16.0;
    spaced.features = &feats;
    let _ = check_parity(
        &mut ref_eng,
        &mut fast_eng,
        &col,
        "alpha 12 345 omega",
        &base,
        &[spaced],
        BaseDirection::Ltr,
        "spacing size features",
    );

    // InterVariable: 'x' between letters stays fast; '2x3' across span boundaries stays 0-ULP.
    let mut vcol = FontCollection::new();
    vcol.register_fonts(FontBlob::from_static(INTER_VAR), None);
    let vinter = vcol.family_id("Inter").expect("InterVariable");
    vcol.set_generic_families(GenericFamily::SansSerif, [vinter]);
    let mut vref = EngineScratch::new();
    vref.shaper.ascii_fast_path = false;
    let mut vfast = EngineScratch::new();
    let vbase = SpanInput::plain(FamilyStack::from_slice(&[vinter]), 14.0);
    let vars = [Variation::new(*b"wght", 650.0)];
    let mut vbold = vbase.clone();
    vbold.weight = FontWeight::new(650.0);
    vbold.span_id = 1;
    warm_span(&mut vfast, &vcol, &vbase);
    warm_span(&mut vfast, &vcol, &vbold);

    let mut ov_vx = vbold.clone();
    ov_vx.range = 8..12;
    let (vhits, _) = check_parity(
        &mut vref,
        &mut vfast,
        &vcol,
        "alpha x bold text",
        &vbase,
        &[ov_vx],
        BaseDirection::Ltr,
        "InterVariable safe x in multi-span",
    );
    assert_eq!(vhits, 3);

    for (text, split) in [
        ("2x3", 1..2),
        ("2x3", 0..1),
        ("2x3", 2..3),
        ("2x3 + 4x5", 1..2),
    ] {
        let mut ov = vbold.clone();
        ov.range = split;
        let _ = check_parity(
            &mut vref,
            &mut vfast,
            &vcol,
            text,
            &vbase,
            &[ov],
            BaseDirection::Ltr,
            "InterVariable 2x3 boundary",
        );
    }

    let mut vvar = vbase.clone();
    vvar.range = 1..2;
    vvar.variations = &vars;
    let _ = check_parity(
        &mut vref,
        &mut vfast,
        &vcol,
        "2x3",
        &vbase,
        &[vvar],
        BaseDirection::Ltr,
        "InterVariable variation override on 2x3",
    );
}

#[test]
fn shape_ascii_font_runs_handles_mixed_font_isolates_and_nnbsp_0ulp() {
    let mut col = FontCollection::new();
    for bytes in [INTER_REG, INTER_SEMI, IBM_MONO] {
        col.register_fonts(FontBlob::from_static(bytes), None);
    }
    let inter = col.family_id("Inter").expect("Inter");
    let mono = col.family_id("IBM Plex Mono").expect("IBM Plex Mono");
    col.set_generic_families(GenericFamily::SansSerif, [inter]);
    col.set_generic_families(GenericFamily::Monospace, [mono]);

    let base = SpanInput::plain(FamilyStack::from_slice(&[inter]), 14.0);
    let mut bold = base.clone();
    bold.weight = FontWeight::new(600.0);
    bold.span_id = 1;
    let mut italic = base.clone();
    italic.font_style = FontStyle::Italic;
    italic.span_id = 2;
    let mut code = base.clone();
    code.families = FamilyStack::from_slice(&[mono]);
    code.span_id = 3;

    let mut ref_eng = EngineScratch::new();
    ref_eng.shaper.ascii_fast_path = false;
    let mut fast_eng = EngineScratch::new();
    for s in [&base, &bold, &italic, &code] {
        warm_span(&mut fast_eng, &col, s);
        let _ = shape_with(&mut fast_eng, &col, "a\u{202f}b", s, &[], BaseDirection::Ltr);
    }

    let para = "Paragraph 1.0 describes the key invariants for \u{2066}\u{202f}\u{202f}\u{2066}subsystem_1\u{2069}\u{202f}\u{202f}\u{2069} including incremental layout\u{202f}and bounded caches.";
    let range_of = |needle: &str| {
        let start = para.find(needle).unwrap();
        start..start + needle.len()
    };
    let mut ov_b = bold.clone();
    ov_b.range = range_of("key invariants");
    let mut ov_c = code.clone();
    ov_c.range = range_of("subsystem_1");
    let mut ov_i = italic.clone();
    ov_i.range = range_of("incremental layout");
    let calls0 = fast_eng.shaper.face_buckets.cluster_select_calls();
    let harf0 = fast_eng.shaper.harf_bytes_submitted();
    let (hits, _) = check_parity(
        &mut ref_eng,
        &mut fast_eng,
        &col,
        para,
        &base,
        &[ov_b, ov_c, ov_i],
        BaseDirection::Ltr,
        "mixed-font segment with isolates and NNBSP",
    );
    assert!(hits >= 6, "expected fast ASCII/punct hits, got {hits}");
    assert_eq!(fast_eng.shaper.harf_bytes_submitted(), harf0);
    assert_eq!(
        fast_eng.shaper.face_buckets.cluster_select_calls(),
        calls0,
        "mixed-font ASCII+punct segment must stay on shape_ascii_font_runs"
    );

    // Adjacent CRLF across a font-query change alongside NNBSP and UI punctuation.
    let crlf = "alpha \u{2014} bold\r\n\u{202f}tail";
    let mut ov_crlf = bold.clone();
    ov_crlf.range = crlf.find("bold").unwrap()..crlf.find("bold").unwrap() + 5;
    let calls1 = fast_eng.shaper.face_buckets.cluster_select_calls();
    let (_, _) = check_parity(
        &mut ref_eng,
        &mut fast_eng,
        &col,
        crlf,
        &base,
        &[ov_crlf],
        BaseDirection::Ltr,
        "mixed-font CRLF + em-dash + NNBSP",
    );
    assert_eq!(fast_eng.shaper.face_buckets.cluster_select_calls(), calls1);
}

#[test]
fn first_face_cache_prefix_match_epoch_invalidation_clear_and_finalize_metrics() {
    use super::face_select::{FIRST_FACE_CACHE_SLOTS, FirstFaceCache};
    use crate::engine::BidiLevel;
    use crate::engine::shaped::ShapedParagraphBuilder;
    use crate::engine::spans::{
        SpanScratch, finalize_span_metrics, finalize_span_metrics_cached, flatten_spans,
    };

    let mut col = FontCollection::new();
    let inter = col.register_fonts(FontBlob::from_static(INTER_REG), None)[0].0;
    let mono = col.register_fonts(FontBlob::from_static(IBM_MONO), None)[0].0;
    col.set_generic_families(GenericFamily::SansSerif, [inter]);
    let (m0, m1, m2, m3, m4) = (
        FamilyId::new(9000),
        FamilyId::new(9001),
        FamilyId::new(9002),
        FamilyId::new(9003),
        FamilyId::new(9004),
    );
    let attrs = Attributes::default();
    let mut cache = FirstFaceCache::default();

    assert!(cache.get_or_insert(&col, &[], attrs).is_none());
    assert_eq!(cache.misses(), 0);

    // Winning family at index 1 in a 5-family stack caches the 2-family prefix [m0, inter].
    let got = cache.get_or_insert(&col, &[m0, inter, mono, m1, m2], attrs).expect("inter");
    assert_eq!(got.family, inter);
    assert_eq!(cache.misses(), 1);
    assert_eq!(cache.get_or_insert(&col, &[m0, inter], attrs).unwrap().family, inter);
    assert_eq!(cache.get_or_insert(&col, &[m0, inter, m4], attrs).unwrap().family, inter);
    assert_eq!(cache.misses(), 1);

    // Negative entry matches only the exact family slice, never a longer stack that adds a match.
    assert!(cache.get_or_insert(&col, &[m0], attrs).is_none());
    assert_eq!(cache.misses(), 2);
    assert!(cache.get_or_insert(&col, &[m0], attrs).is_none());
    assert_eq!(cache.misses(), 2);
    assert_eq!(cache.get_or_insert(&col, &[m0, mono], attrs).unwrap().family, mono);
    assert_eq!(cache.misses(), 3);

    // Entries past the 4-family inline prefix cap are not cached.
    assert!(cache.get_or_insert(&col, &[m0, m1, m2, m3, m4], attrs).is_none());
    assert!(cache.get_or_insert(&col, &[m0, m1, m2, m3, m4], attrs).is_none());
    assert_eq!(cache.misses(), 5);
    assert_eq!(cache.get_or_insert(&col, &[m0, m1, m2, m3, inter], attrs).unwrap().family, inter);
    assert_eq!(cache.get_or_insert(&col, &[m0, m1, m2, m3, inter], attrs).unwrap().family, inter);
    assert_eq!(cache.misses(), 7);

    // Sanitized attributes collapse NaN / out-of-range values onto the same entry.
    let clamped = Attributes::new(
        FontWidth::from_ratio(999.0),
        FontStyle::Oblique(Some(120.0)),
        FontWeight::new(9999.0),
    );
    let exact_max = Attributes::new(
        FontWidth::from_ratio(100.0),
        FontStyle::Oblique(Some(90.0)),
        FontWeight::new(1000.0),
    );
    let m_before = cache.misses();
    assert!(cache.get_or_insert(&col, &[inter], clamped).is_some());
    assert!(cache.get_or_insert(&col, &[inter], exact_max).is_some());
    assert_eq!(cache.misses(), m_before + 1);

    // Epoch bump invalidates cached faces so newly registered SemiBold wins immediately.
    let bold_attrs = Attributes::new(FontWidth::NORMAL, FontStyle::Normal, FontWeight::new(600.0));
    let before_blob = cache.get_or_insert(&col, &[inter], bold_attrs).unwrap().face.blob().id();
    let m_pre_add = cache.misses();
    col.register_fonts(FontBlob::from_static(INTER_SEMI), None);
    let after_blob = cache.get_or_insert(&col, &[inter], bold_attrs).unwrap().face.blob().id();
    assert_ne!(after_blob, before_blob);
    assert_eq!(cache.misses(), m_pre_add + 1);
    assert_eq!(cache.len(), 1);

    // Capacity stays bounded at FIRST_FACE_CACHE_SLOTS.
    for i in 0..=FIRST_FACE_CACHE_SLOTS {
        let _ = cache.get_or_insert(&col, &[FamilyId::new(10_000 + i as u32)], attrs);
    }
    assert_eq!(cache.len(), FIRST_FACE_CACHE_SLOTS);

    // finalize_span_metrics_cached matches finalize_span_metrics and reserves exact capacity.
    let base = SpanInput::plain(FamilyStack::from_slice(&[inter]), 14.0);
    let mut scratch = SpanScratch::default();
    let flat = flatten_spans("hello", &base, &[], &mut scratch);
    let mut b_ref = ShapedParagraphBuilder::new(5, BidiLevel::new(0), true);
    let mut b_cached = ShapedParagraphBuilder::new(5, BidiLevel::new(0), true);
    finalize_span_metrics(&flat, &col, &mut b_ref, true);
    let mut ff = FirstFaceCache::default();
    finalize_span_metrics_cached(&flat, &col, &mut b_cached, true, Some(&mut ff));
    assert_eq!(b_cached.span_metrics, b_ref.span_metrics);
    assert_eq!(b_cached.span_flags, b_ref.span_flags);
    assert_eq!(b_cached.style_span_ids, b_ref.style_span_ids);
    assert_eq!(b_cached.span_metrics.capacity(), flat.styles.len());
    assert_eq!(b_cached.span_flags.capacity(), flat.styles.len());
    assert!(b_cached.style_span_ids.is_empty());
    assert_eq!(b_cached.style_span_ids.capacity(), 0);
    let ff_m = ff.misses();
    finalize_span_metrics_cached(&flat, &col, &mut b_cached, true, Some(&mut ff));
    assert_eq!(ff.misses(), ff_m);

    // Shaper::clear_caches clears FirstFaceCache and zeros retained_bytes.
    let mut eng = EngineScratch::new();
    let _ = shape_with(&mut eng, &col, "hello world", &base, &[], BaseDirection::Ltr);
    let m1 = eng.shaper.face_buckets.first_face_misses();
    assert!(m1 >= 1 && eng.shaper.face_buckets.first_face_len() >= 1);
    let _ = shape_with(&mut eng, &col, "second para", &base, &[], BaseDirection::Ltr);
    assert_eq!(eng.shaper.face_buckets.first_face_misses(), m1);
    eng.shaper.clear_caches();
    assert_eq!(eng.shaper.face_buckets.first_face_len(), 0);
    assert_eq!(eng.shaper.retained_bytes(), 0);
}

#[test]
fn first_face_cache_isolates_distinct_collections_and_cow_clones_at_same_epoch() {
    let mut c1 = FontCollection::new();
    let f1 = c1.register_fonts(FontBlob::from_static(INTER_REG), None)[0].0;
    let mut c2 = FontCollection::new();
    let f2 = c2.register_fonts(FontBlob::from_static(IBM_MONO), None)[0].0;
    assert_eq!(f1, f2);
    assert_eq!(c1.mutation_epoch(), c2.mutation_epoch());
    assert_ne!(c1.cache_identity().0, c2.cache_identity().0);

    let span = SpanInput::plain(FamilyStack::from_slice(&[f1]), 14.0);
    let mut eng = EngineScratch::new();
    let s1 = shape_with(&mut eng, &c1, "hello", &span, &[], BaseDirection::Ltr);
    let s2 = shape_with(&mut eng, &c2, "hello", &span, &[], BaseDirection::Ltr);
    let b1 = s1.faces[s1.runs[0].face_id as usize].blob.id();
    let b2 = s2.faces[s2.runs[0].face_id as usize].blob.id();
    assert_ne!(b1, b2, "distinct collections sharing FamilyId and epoch must not alias");

    // Diverged COW clones brought back to the same mutation_epoch must stay isolated (including None).
    let mut base_col = FontCollection::new();
    let base_fam = base_col.register_fonts(FontBlob::from_static(INTER_REG), None)[0].0;
    let mut fork_a = base_col.clone();
    assert_eq!(base_col.cache_identity(), fork_a.cache_identity());
    let attrs = Attributes::default();
    let bold_attrs = Attributes::new(FontWidth::NORMAL, FontStyle::Normal, FontWeight::new(600.0));
    let mut cache = super::face_select::FirstFaceCache::default();
    let _ = cache.get_or_insert(&base_col, &[base_fam], attrs);
    assert_eq!(cache.misses(), 1);
    // Un-diverged COW clone shares the same immutable identity and hits.
    let _ = cache.get_or_insert(&fork_a, &[base_fam], attrs);
    assert_eq!(cache.misses(), 1);

    // Mutate both to the same mutation_epoch with different faces (regular vs SemiBold).
    let _ = fork_a.register_fonts(FontBlob::from_static(INTER_SEMI), None);
    let mono_fam = base_col.register_fonts(FontBlob::from_static(IBM_MONO), None)[0].0;
    assert_eq!(base_col.mutation_epoch(), fork_a.mutation_epoch());
    assert_ne!(base_col.cache_identity().0, fork_a.cache_identity().0);

    let orig_bold = cache.get_or_insert(&base_col, &[base_fam], bold_attrs).unwrap().face.blob().id();
    let fork_bold = cache.get_or_insert(&fork_a, &[base_fam], bold_attrs).unwrap().face.blob().id();
    assert_ne!(orig_bold, fork_bold, "diverged COW clones at matching epoch must not alias");

    // A cached None for `mono_fam` on `fork_a` must not shadow `mono_fam` on `base_col`.
    assert!(cache.get_or_insert(&fork_a, &[mono_fam], attrs).is_none());
    let found_mono = cache.get_or_insert(&base_col, &[mono_fam], attrs).expect("mono present on base_col");
    assert_eq!(found_mono.family, mono_fam);

    // Distinct empty collections also avoid stale None shadowing after matching-epoch mutation.
    let mut empty_a = FontCollection::new();
    let mut empty_b = empty_a.clone();
    let fid = empty_b.register_fonts(FontBlob::from_static(INTER_REG), None)[0].0;
    empty_a.set_generic_families(GenericFamily::SansSerif, [fid]);
    assert_eq!(empty_a.mutation_epoch(), empty_b.mutation_epoch());
    assert!(cache.get_or_insert(&empty_a, &[fid], attrs).is_none());
    assert!(cache.get_or_insert(&empty_b, &[fid], attrs).is_some());

    // `make_shared()` forks a fresh collection_id away from any retained private sibling.
    let mut shared_col = base_col.clone();
    shared_col.make_shared();
    assert_ne!(shared_col.cache_identity().0, base_col.cache_identity().0);
    let shared_twin = shared_col.clone();
    assert_eq!(shared_col.cache_identity(), shared_twin.cache_identity());
}

#[test]
fn engine_shape_reuses_first_face_cache_in_finalize_span_metrics() {
    let mut col = FontCollection::new();
    col.register_fonts(FontBlob::from_static(INTER_REG), None);
    let inter = col.family_id("Inter").expect("Inter registered");
    let base = SpanInput::plain(FamilyStack::from_slice(&[inter]), 14.0);
    let mut eng = EngineScratch::new();

    // Empty text skips `Shaper::shape_into`, so only `finalize_span_metrics_cached` queries faces.
    let s1 = shape_with(&mut eng, &col, "", &base, &[], BaseDirection::Ltr);
    assert_eq!(eng.shaper.face_buckets.first_face_len(), 1);
    assert_eq!(eng.shaper.face_buckets.first_face_misses(), 1);
    let s2 = shape_with(&mut eng, &col, "", &base, &[], BaseDirection::Ltr);
    assert_eq!(eng.shaper.face_buckets.first_face_misses(), 1);
    assert_eq!(s1.span_metrics, s2.span_metrics);
}

#[test]
fn first_face_ref_and_finalize_span_metrics_dedup_isolation() {
    use std::borrow::Cow;

    use super::face_select::FirstFaceCache;
    use crate::engine::shaped::ShapedParagraphBuilder;
    use crate::engine::spans::{
        SpanScratch, finalize_span_metrics, finalize_span_metrics_cached, flatten_spans,
    };
    use crate::engine::{BidiLevel, LineHeight, VerticalAlign};

    let mut col = FontCollection::new();
    let inter = col.register_fonts(FontBlob::from_static(INTER_VAR), None)[0].0;
    let mono = col.register_fonts(FontBlob::from_static(IBM_MONO), None)[0].0;
    let (m0, m1, m2, m3) = (FamilyId::new(9100), FamilyId::new(9101), FamilyId::new(9102), FamilyId::new(9103));
    let attrs = Attributes::default();

    let mut cache = FirstFaceCache::default();
    assert!(matches!(cache.get_or_insert_ref(&col, &[inter], attrs), Some(Cow::Borrowed(m)) if m.family == inter));
    assert_eq!(cache.misses(), 1);
    assert!(matches!(cache.get_or_insert_ref(&col, &[inter], attrs), Some(Cow::Borrowed(m)) if m.family == inter));
    assert_eq!(cache.misses(), 1);
    assert!(cache.get_or_insert_ref(&col, &[m0], attrs).is_none());
    assert!(cache.get_or_insert_ref(&col, &[m0], attrs).is_none());
    assert_eq!(cache.misses(), 2);
    assert!(matches!(
        cache.get_or_insert_ref(&col, &[m0, m1, m2, m3, inter], attrs),
        Some(Cow::Owned(m)) if m.family == inter
    ));
    assert_eq!(cache.misses(), 3);

    // Distinct collections with matching FamilyId/epoch stay isolated through `get_or_insert_ref`.
    let mut other = FontCollection::new();
    let other_mono = other.register_fonts(FontBlob::from_static(IBM_MONO), None)[0].0;
    let mono_blob = other.first_matching_face(&[other_mono], attrs).unwrap().face.blob().id();
    assert_eq!(cache.get_or_insert_ref(&other, &[other_mono], attrs).unwrap().face.blob().id(), mono_blob);
    assert_eq!(cache.misses(), 4);

    // Dedup reuses `FontMetrics` for matching `(font_query, size_bits, variations)` while keeping
    // distinct `span_id`, spacing, `line_height`, `vertical_align`, and layout flags isolated.
    let opsz_14 = [Variation::new(*b"opsz", 14.0)];
    let opsz_32 = [Variation::new(*b"opsz", 32.0)];
    let mut base = SpanInput::plain(FamilyStack::from_slice(&[inter]), 14.0);
    base.variations = &opsz_14;
    let mut dup1 = SpanInput { range: 0..1, span_id: 10, letter_spacing: 1.5, word_spacing: 2.0, ..base.clone() };
    dup1.line_height = LineHeight::Absolute(28.0);
    dup1.vertical_align = VerticalAlign::TEXT_TOP;
    dup1.text_wrap = false;
    dup1.preserve_whitespace = false;
    let dup2 = SpanInput { range: 1..2, span_id: 11, overflow_wrap: true, vertical_align: VerticalAlign::TOP, ..base.clone() };
    let diff_size = SpanInput { range: 2..3, span_id: 12, font_size: 20.0, ..base.clone() };
    let diff_weight = SpanInput { range: 3..4, span_id: 13, weight: FontWeight::new(700.0), ..base.clone() };
    let diff_style = SpanInput { range: 4..5, span_id: 14, font_style: FontStyle::Italic, ..base.clone() };
    let diff_fam = SpanInput { range: 5..6, span_id: 15, families: FamilyStack::from_slice(&[mono]), ..base.clone() };
    let diff_var = SpanInput { range: 6..7, span_id: 16, variations: &opsz_32, ..base.clone() };
    let overrides = [dup1, dup2, diff_size, diff_weight, diff_style, diff_fam, diff_var];

    let mut scratch = SpanScratch::default();
    let flat = flatten_spans("abcdefg", &base, &overrides, &mut scratch);
    let mut b_ref = ShapedParagraphBuilder::new(7, BidiLevel::new(0), false);
    let mut b_cached = ShapedParagraphBuilder::new(7, BidiLevel::new(0), false);
    finalize_span_metrics(&flat, &col, &mut b_ref, false);
    let mut ff = FirstFaceCache::default();
    finalize_span_metrics_cached(&flat, &col, &mut b_cached, false, Some(&mut ff));
    assert_eq!(b_cached.span_metrics, b_ref.span_metrics);
    assert_eq!(b_cached.span_flags, b_ref.span_flags);
    assert_eq!(b_cached.style_span_ids, b_ref.style_span_ids);
    assert_eq!(ff.misses(), 4);
    assert_eq!(b_cached.span_metrics[1].ascent.to_bits(), b_cached.span_metrics[0].ascent.to_bits());
    assert_ne!(b_cached.span_metrics[1], b_cached.span_metrics[0]);
    assert_ne!(b_cached.span_flags[1], b_cached.span_flags[0]);
    assert_ne!(b_cached.span_flags[2], b_cached.span_flags[0]);
    assert_eq!(b_cached.style_span_ids, [0, 10, 11, 12, 13, 14, 15, 16]);
    assert_eq!(b_cached.style_span_ids.capacity(), flat.styles.len());
}
