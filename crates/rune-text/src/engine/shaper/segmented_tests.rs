//! Deterministic 0-ULP parity, incremental reuse, guard-rollback, `protect_hot`, quiet-run shrink,
//! `Keep::Secret` isolation, and `SHAPER_GAUGE` tests for segmented plain-ASCII shaping (`#7835`).

#![forbid(unsafe_code)]

use std::fmt::Write as _;
use std::sync::Arc;

use crate::engine::{
    AnalysisMode, BaseDirection, EngineScratch, FamilyStack, Feature, LineBreakConfig,
    ShapedParagraph, SpanInput, Variation,
};
use crate::fonts::blob::FontBlob;
use crate::fonts::collection::{FamilyId, FontCollection};
use crate::fonts::locale::{FontWeight, GenericFamily};
use crate::layout::shaper_gauge::{SHAPER_GAUGE, sync_shaper_gauge};
use crate::{Alignment, Keep, TextInput, TextStyle, TextSystem};

use super::super::ascii_table::{
    ASCII_EDIT_HEADROOM_MIN_LEN, ASCII_INITIAL_EDIT_HEADROOM, ascii_edit_headroom_extra,
    reserve_ascii_edit_headroom,
};
use super::segmented::{CACHED_SPAN_BYTES, SEG_OVERSIZED_QUIET_LIMIT, SEG_SCRATCH_SHRINK_CAP};
use super::total_retained_bytes;

const INTER_REG: &[u8] = include_bytes!("../../../../rune-text-fonts/assets/Inter-Regular.ttf");
const INTER_SEMI: &[u8] = include_bytes!("../../../../rune-text-fonts/assets/Inter-SemiBold.ttf");
const IBM_MONO: &[u8] = include_bytes!("../../../../rune-text-fonts/assets/IBMPlexMono-Regular.ttf");

/// Clean ASCII prose containing zero contextual/ligature pairs under `Inter-Regular`.
const CLEAN_GAP: &str = "Amber lantern orchard quiet harbor, copper meadow signal drift \
    under a steady coastal breeze. Pebble willow ember tide along the breakwater ";

/// ~376-byte clean gap so 520 dirty spans span ~200 KiB.
const CLEAN_GAP_LONG: &str = "Amber lantern orchard quiet harbor, copper meadow signal drift \
    under a steady coastal breeze. Pebble willow ember tide along the breakwater \
    silver cedar meadow quiet harbor, copper willow signal drift under a steady \
    coastal breeze. Amber lantern orchard ember tide along the breakwater pebble \
    meadow lantern harbor under a steady coastal breeze along the quiet breakwater ";

fn segmented_paragraph(spans: usize, gap: &str) -> String {
    let mut out = String::with_capacity(spans * (9 + gap.len()));
    for i in 0..spans {
        write!(&mut out, "[{i:06}] {gap}").expect("writing to String cannot fail");
    }
    out
}

fn make_collection() -> (FontCollection, FamilyId, FamilyId) {
    let mut col = FontCollection::new();
    for bytes in [INTER_REG, INTER_SEMI, IBM_MONO] {
        col.register_fonts(FontBlob::from_static(bytes), None);
    }
    let inter = col.family_id("Inter").expect("Inter registered");
    let mono = col.family_id("IBM Plex Mono").expect("IBM Plex Mono registered");
    col.set_generic_families(GenericFamily::SansSerif, [inter]);
    col.set_generic_families(GenericFamily::Monospace, [mono]);
    (col, inter, mono)
}

fn assert_shaped_0ulp(expected: &ShapedParagraph, actual: &ShapedParagraph, label: &str) {
    assert_eq!(expected.runs.len(), actual.runs.len(), "{label}: run count");
    for (i, (er, ar)) in expected.runs.iter().zip(actual.runs.iter()).enumerate() {
        assert_eq!(er.byte_start, ar.byte_start, "{label}: run {i} byte_start");
        assert_eq!(er.byte_end, ar.byte_end, "{label}: run {i} byte_end");
        assert_eq!(er.cluster_start, ar.cluster_start, "{label}: run {i} cluster_start");
        assert_eq!(er.cluster_end, ar.cluster_end, "{label}: run {i} cluster_end");
        assert_eq!(er.glyph_start, ar.glyph_start, "{label}: run {i} glyph_start");
        assert_eq!(er.glyph_end, ar.glyph_end, "{label}: run {i} glyph_end");
        assert_eq!(er.span_id, ar.span_id, "{label}: run {i} span_id");
        assert_eq!(er.font_size.to_bits(), ar.font_size.to_bits(), "{label}: run {i} font_size");
        assert_eq!(er.advance.to_bits(), ar.advance.to_bits(), "{label}: run {i} advance");
        assert_eq!(er.bidi_level, ar.bidi_level, "{label}: run {i} bidi_level");
        assert_eq!(er.flags, ar.flags, "{label}: run {i} flags");
    }
    assert_eq!(expected.clusters.len(), actual.clusters.len(), "{label}: cluster count");
    for (i, (ec, ac)) in expected.clusters.iter().zip(actual.clusters.iter()).enumerate() {
        assert_eq!(ec.byte_start, ac.byte_start, "{label}: cluster {i} byte_start");
        assert_eq!(ec.byte_len, ac.byte_len, "{label}: cluster {i} byte_len");
        assert_eq!(ec.advance.to_bits(), ac.advance.to_bits(), "{label}: cluster {i} advance");
        assert_eq!(ec.glyph_data, ac.glyph_data, "{label}: cluster {i} glyph_data");
        assert_eq!(ec.flags, ac.flags, "{label}: cluster {i} flags");
    }
    assert_eq!(expected.glyphs.len(), actual.glyphs.len(), "{label}: glyph count");
    for (i, (eg, ag)) in expected.glyphs.iter().zip(actual.glyphs.iter()).enumerate() {
        assert_eq!(eg.id, ag.id, "{label}: glyph {i} id");
        assert_eq!(eg.x.to_bits(), ag.x.to_bits(), "{label}: glyph {i} x");
        assert_eq!(eg.y.to_bits(), ag.y.to_bits(), "{label}: glyph {i} y");
        assert_eq!(eg.advance.to_bits(), ag.advance.to_bits(), "{label}: glyph {i} advance");
    }
    assert_eq!(expected.run_style_indices, actual.run_style_indices, "{label}: run_style_indices");
    assert_eq!(expected.cluster_style_indices(), actual.cluster_style_indices(), "{label}: cluster_style_indices");
    assert_eq!(expected.ligature_advances().len(), actual.ligature_advances().len(), "{label}: ligature_advances len");
    for (i, (el, al)) in expected.ligature_advances().iter().zip(actual.ligature_advances().iter()).enumerate() {
        assert_eq!(el.0, al.0, "{label}: ligature {i} cluster");
        assert_eq!(el.1.to_bits(), al.1.to_bits(), "{label}: ligature {i} advance");
    }
    assert_eq!(expected.l1_resettable_clusters(), actual.l1_resettable_clusters(), "{label}: l1_resettable");
    assert_eq!(expected.isolate_events, actual.isolate_events, "{label}: isolate_events");
    assert_eq!(expected.normalized_coords, actual.normalized_coords, "{label}: normalized_coords");
}

struct DualEngine {
    col: FontCollection,
    inter: FamilyId,
    mono: FamilyId,
    reference: EngineScratch,
    no_reuse: EngineScratch,
    warm: EngineScratch,
}

impl DualEngine {
    fn new() -> Self {
        let (col, inter, mono) = make_collection();
        let mut reference = EngineScratch::new();
        reference.shaper.ascii_fast_path = false;
        let mut no_reuse = EngineScratch::new();
        no_reuse.set_ascii_edit_reuse_enabled(false);
        let warm = EngineScratch::new();
        Self { col, inter, mono, reference, no_reuse, warm }
    }

    fn warm_inter(&mut self) {
        let span = SpanInput::plain(FamilyStack::from_slice(&[self.inter]), 14.0);
        for _ in 0..4 {
            let _ = self.warm.shape_paragraph(
                "warmup plain ascii run", &span, &[], &[], &[],
                BaseDirection::Ltr, AnalysisMode::default(), LineBreakConfig::default(), true, &self.col,
            );
            let _ = self.no_reuse.shape_paragraph(
                "warmup plain ascii run", &span, &[], &[], &[],
                BaseDirection::Ltr, AnalysisMode::default(), LineBreakConfig::default(), true, &self.col,
            );
        }
    }

    fn check_span(
        &mut self,
        text: &str,
        span: &SpanInput<'_>,
        overrides: &[SpanInput<'_>],
        label: &str,
    ) -> (u64, usize, usize, usize, Arc<ShapedParagraph>) {
        let exp_ref = self.reference.shape_paragraph(
            text, span, overrides, &[], &[], BaseDirection::Ltr,
            AnalysisMode::default(), LineBreakConfig::default(), true, &self.col,
        );
        let exp_nr = self.no_reuse.shape_paragraph(
            text, span, overrides, &[], &[], BaseDirection::Ltr,
            AnalysisMode::default(), LineBreakConfig::default(), true, &self.col,
        );
        let hits_pre = self.warm.shaper.ascii_hits;
        let calls_pre = self.warm.shaper.ascii_segmented_harf_calls();
        let reused_pre = self.warm.shaper.ascii_segmented_reused_spans();
        let bytes_pre = self.warm.shaper.harf_bytes_submitted();
        let actual = self.warm.shape_paragraph(
            text, span, overrides, &[], &[], BaseDirection::Ltr,
            AnalysisMode::default(), LineBreakConfig::default(), true, &self.col,
        );
        assert_shaped_0ulp(&exp_ref, &actual, &format!("{label} vs full rune-font"));
        assert_shaped_0ulp(&exp_nr, &actual, &format!("{label} vs uncached segmented"));
        (
            self.warm.shaper.ascii_hits - hits_pre,
            self.warm.shaper.ascii_segmented_harf_calls() - calls_pre,
            self.warm.shaper.ascii_segmented_reused_spans() - reused_pre,
            self.warm.shaper.harf_bytes_submitted() - bytes_pre,
            actual,
        )
    }

    fn check_inter(&mut self, text: &str, label: &str) -> (u64, usize, usize, usize) {
        let span = SpanInput::plain(FamilyStack::from_slice(&[self.inter]), 14.0);
        let (h, c, r, b, _) = self.check_span(text, &span, &[], label);
        (h, c, r, b)
    }
}

#[test]
fn coalesced_520_span_200kib_cold_clean_dirty_edit_and_zero_ulp_parity() {
    let mut de = DualEngine::new();
    de.warm_inter();
    let mut current = segmented_paragraph(520, CLEAN_GAP_LONG);
    assert!(current.len() >= 190_000, "expected ~200 KiB paragraph, got {} B", current.len());

    // Cold shape: coalesces 520 raw spans into 512 post-coalesce dirty spans.
    let (hits, calls, reused, submitted) = de.check_inter(&current, "cold 520-span 200 KiB");
    assert_eq!((hits, calls, reused), (1, 512, 0));
    assert!(
        submitted < current.len() / 2,
        "segmented shaping must submit < half of bytes ({submitted} vs {})",
        current.len()
    );

    // Clean-only prose edit in a kept gap: 0 shaper bytes, 0 shaper calls, all 512 spans reused.
    let mid_tag = "[000260] ";
    let mid_pos = current.find(mid_tag).expect("mid tag") + mid_tag.len() + 90;
    current.insert_str(mid_pos, "steady ");
    let (hits, calls, reused, submitted) = de.check_inter(&current, "clean edit 520-span");
    assert_eq!((hits, calls, reused, submitted), (1, 0, 512, 0));

    // Single dirty-span edits across start, quarter, middle, three-quarters, and end:
    // each invokes rune-font for exactly 1 span and reuses 511 unchanged spans.
    for (label, from, to) in [
        ("start", "[000000]", "[000009]"),
        ("quarter", "[000130]", "[000139]"),
        ("middle", "[000260]", "[000269]"),
        ("three-quarters", "[000390]", "[000399]"),
        ("end", "[000519]", "[000518]"),
    ] {
        assert!(current.contains(from), "missing {from} for {label}");
        current = current.replacen(from, to, 1);
        let nr_pre = de.no_reuse.shaper.ascii_segmented_harf_calls();
        let (h, c, r, b) = de.check_inter(&current, &format!("dirty edit at {label}"));
        assert_eq!((h, c, r), (1, 1, 511), "dirty edit at {label} must shape 1 span and reuse 511");
        assert!(b > 0 && b < 8_192, "single-span submitted bytes out of range at {label}: {b}");
        assert_eq!(de.no_reuse.shaper.ascii_segmented_harf_calls() - nr_pre, 512);
    }
}

#[test]
fn mixed_16_step_seam_kerning_ligatures_styles_crlf_spacing_and_context_parity() {
    let mut de = DualEngine::new();
    de.warm_inter();

    // 1. 16-step interactive sequence exercising kerning seams, ligatures, insertions, backspaces,
    // staged multi-span mid-splices, suffix-free appends, prefix==0 edits, and tail truncation.
    let mut text = segmented_paragraph(32, CLEAN_GAP);
    assert_eq!(de.check_inter(&text, "step 1 initial").1, 32);

    text = text.replacen("copper meadow signal drift", "copper meadow warm signal drift", 1);
    let (_, c2, r2, b2) = de.check_inter(&text, "step 2 clean insert start");
    assert_eq!((c2, r2, b2), (0, 32, 0));

    let mid_pos = text.find("[000016] ").unwrap() + 9 + 60;
    text.insert_str(mid_pos, "steady ");
    let (_, c3, r3, b3) = de.check_inter(&text, "step 3 clean insert mid");
    assert_eq!((c3, r3, b3), (0, 32, 0));

    text = text.replacen("[000016]", "[100016]", 1);
    let (_, c4, r4, _) = de.check_inter(&text, "step 4 single span edit");
    assert_eq!((c4, r4), (1, 31));

    let gap5_mid = text.find("[000005] ").unwrap() + 9 + 70;
    text.insert_str(gap5_mid, "a->b ");
    let (_, c5, r5, _) = de.check_inter(&text, "step 5 insert arrow");
    assert_eq!((c5, r5), (1, 32));

    let gap6_pos = text.find("[000006] ").unwrap();
    text.insert_str(gap6_pos, "AVATAR Wait To ");
    let _ = de.check_inter(&text, "step 6 kerning pair near seam");

    let gap7_mid = text.find("[000007] ").unwrap() + 9 + 70;
    text.insert_str(gap7_mid, "c->d ");
    let _ = de.check_inter(&text, "step 7 second arrow");

    let gap8_mid = text.find("[000008] ").unwrap() + 9 + 71;
    text.insert_str(gap8_mid, "[999999] ");
    let _ = de.check_inter(&text, "step 8 insert bracket span");

    let gap9_mid = text.find("[000009] ").unwrap() + 9 + 70;
    text.insert_str(gap9_mid, "fi fl ffi ");
    let _ = de.check_inter(&text, "step 9 Latin ligatures");

    text = text.replacen("a->b ", "a-b ", 1);
    let (_, c10, r10, b10) = de.check_inter(&text, "step 10 backspace arrow");
    assert_eq!((c10, r10, b10), (0, 34, 0));

    text = text.replacen("[999999] ", "", 1);
    let (_, c11, _, b11) = de.check_inter(&text, "step 11 delete bracket");
    assert_eq!((c11, b11), (0, 0));

    let gap10_mid = text.find("[000010] ").unwrap() + 9 + 70;
    text.insert_str(gap10_mid, "[111] [222] ");
    let _ = de.check_inter(&text, "step 12 adjacent merged pair");

    text = text.replacen("[111] [222]", &format!("[111] {CLEAN_GAP}[222]"), 1);
    let (_, c13, r13, _) = de.check_inter(&text, "step 13 staged 2-span split");
    assert_eq!((c13, r13), (2, 33));

    let tail_start = text.len();
    text.push_str("[888888] ");
    text.push_str(CLEAN_GAP);
    text.push_str("[777777] ");
    text.push_str(CLEAN_GAP);
    let (_, c14, r14, _) = de.check_inter(&text, "step 14 append 2 spans");
    assert_eq!((c14, r14), (2, 35));

    text = text.replacen("[000000]", "[600000]", 1);
    let (_, c15, r15, _) = de.check_inter(&text, "step 15 edit first span");
    assert_eq!((c15, r15), (1, 36));

    text.truncate(tail_start);
    let (_, c16, r16, b16) = de.check_inter(&text, "step 16 truncate tail");
    assert_eq!((c16, r16, b16), (0, 35, 0));

    assert!(
        de.warm.shaper.ascii_segmented_harf_calls() * 4 < de.no_reuse.shaper.ascii_segmented_harf_calls(),
        "incremental reuse must slash shaper calls ({} vs {})",
        de.warm.shaper.ascii_segmented_harf_calls(),
        de.no_reuse.shaper.ascii_segmented_harf_calls()
    );

    // 2. Multi-span style override spanning across clean & dirty ligature clusters.
    let multi_text = format!("{CLEAN_GAP}office waffle a->b [000001] {CLEAN_GAP}efficient [000002] {CLEAN_GAP}");
    let base_span = SpanInput::plain(FamilyStack::from_slice(&[de.inter]), 14.0);
    let mut ov = base_span.clone();
    let arrow_pos = multi_text.find("->").unwrap();
    ov.range = (arrow_pos + 1)..(arrow_pos + 12);
    ov.span_id = 42;
    let (hm, _, _, _, shaped_multi) = de.check_span(&multi_text, &base_span, &[ov], "multi-span ligature");
    assert_eq!(hm, 1, "multi-span segmented ASCII run must hit segmented path");
    assert!(shaped_multi.runs.iter().any(|r| r.has_multi_span()), "RUN_FLAG_HAS_MULTI_SPAN must be set");
    assert!(!shaped_multi.cluster_style_indices().is_empty(), "cluster_style_indices must populate");
    assert!(shaped_multi.cluster_style_indices().contains(&1), "override style index must propagate");

    // 3. CRLF / LF / CR mixed with dirty spans.
    let crlf_text = format!(
        "line one\r\n{CLEAN_GAP}[000001] {CLEAN_GAP}line two\n{CLEAN_GAP}[000002] {CLEAN_GAP}line three\r{CLEAN_GAP}"
    );
    let (hc, _, _, _) = de.check_inter(&crlf_text, "CRLF + LF + CR segmented");
    assert_eq!(hc, 1);

    // 4. Letter spacing + word spacing parity (both combined and word_spacing-only with ligatures).
    for (ls, ws, lbl) in [
        (0.0_f32, 3.25_f32, "word_spacing only"),
        (0.75_f32, 2.25_f32, "letter+word spacing"),
        (-0.35_f32, -0.5_f32, "negative letter+word spacing"),
    ] {
        let mut sp = SpanInput::plain(FamilyStack::from_slice(&[de.inter]), 15.0);
        sp.letter_spacing = ls;
        sp.word_spacing = ws;
        let _ = de.check_span(&multi_text, &sp, &[], lbl);
    }

    // 5. Cross-run pre/post context parity (non-ASCII neighbours and size-split runs).
    let cross_text = format!("Привет {CLEAN_GAP}[000001] {CLEAN_GAP}AVATAR a->b {CLEAN_GAP}世界");
    let _ = de.check_inter(&cross_text, "cross-run non-ASCII context");

    let mut size_ov = base_span.clone();
    size_ov.font_size = 20.0;
    size_ov.range = 0..16;
    size_ov.span_id = 7;
    let _ = de.check_span(&multi_text, &base_span, &[size_ov], "cross-run font-size context");
}

#[test]
fn guard_rollback_protect_hot_quiet_shrink_keep_secret_and_shaper_gauge() {
    let mut de = DualEngine::new();
    de.warm_inter();

    // 1. Mid-paragraph guard failure rolls back without crediting reuse and recovers cleanly.
    let base16 = segmented_paragraph(16, CLEAN_GAP);
    assert_eq!(de.check_inter(&base16, "guard base 16").1, 16);

    let mut mid_fail = base16.clone();
    let span8 = mid_fail.find("[000008]").unwrap();
    mid_fail.insert_str(span8, &"\n".repeat(24));
    let (hf, _, rf, _) = de.check_inter(&mid_fail, "mid-paragraph guard fail");
    assert_eq!((hf, rf), (0, 0), "guard failure must fall back without crediting reuse");

    // Rebuilds cleanly and subsequent single-span edit reuses 15 spans.
    let (hr, cr, rr, _) = de.check_inter(&base16, "recovery after mid guard fail");
    assert_eq!((hr, cr, rr), (1, 16, 0));
    let edited16 = base16.replacen("[000008]", "[000088]", 1);
    let (he, ce, re, _) = de.check_inter(&edited16, "edit after guard recovery");
    assert_eq!((he, ce, re), (1, 1, 15));

    // Suffix-free multi-span append guard failure on 2nd span rolls back atomically.
    let mut tail_fail = edited16.clone();
    tail_fail.push_str("[777777] ");
    tail_fail.push_str(CLEAN_GAP);
    tail_fail.push_str(&"\n".repeat(24));
    tail_fail.push_str("[888888] ");
    tail_fail.push_str(CLEAN_GAP);
    let (htf, _, rtf, _) = de.check_inter(&tail_fail, "suffix-free 2-span guard fail");
    assert_eq!((htf, rtf), (0, 0));

    // 2. `protect_hot`: interleaved short <=8-span / <=512-byte UI labels must not evict hot 512-span cache.
    let over_512 = segmented_paragraph(520, CLEAN_GAP);
    let (h0, c0, r0, _) = de.check_inter(&over_512, "prime hot 512-span cache");
    assert_eq!((h0, c0, r0), (1, 512, 0));

    let short_bar = format!("[009912] {CLEAN_GAP}[000519] {CLEAN_GAP}");
    let (hs1, cs1, rs1, _) = de.check_inter(&short_bar, "protect_hot same-size short bar");
    assert_eq!((hs1, cs1, rs1), (1, 2, 0));

    let small_span = SpanInput::plain(FamilyStack::from_slice(&[de.inter]), 11.0);
    let (hs2, cs2, rs2, _, _) = de.check_span(&short_bar, &small_span, &[], "protect_hot diff-size short bar");
    assert_eq!((hs2, cs2, rs2), (1, 2, 0));

    let mono_span = SpanInput::plain(FamilyStack::from_slice(&[de.mono]), 14.0);
    let _ = de.check_span(&short_bar, &mono_span, &[], "protect_hot mono short bar");

    let edited_512 = over_512.replacen("[000260]", "[000269]", 1);
    let (ha, ca, ra, _) = de.check_inter(&edited_512, "512-span edit after protect_hot");
    assert_eq!((ha, ca, ra), (1, 1, 511), "short UI labels must not evict the hot 512-span cache");

    // 3. Invalidations: size, weight, feature, variation, and reuse toggle.
    let mut semi = SpanInput::plain(FamilyStack::from_slice(&[de.inter]), 14.0);
    semi.weight = FontWeight::new(600.0);
    let (_, cs_a, rs_a, _, _) = de.check_span(&base16, &semi, &[], "SemiBold prime");
    assert_eq!((cs_a, rs_a), (16, 0));
    let (_, cs_b, rs_b, _, _) = de.check_span(&base16, &semi, &[], "SemiBold repeat");
    assert_eq!((cs_b, rs_b), (0, 16));

    let kern_off = [Feature::new(*b"kern", 0)];
    let mut feat_span = SpanInput::plain(FamilyStack::from_slice(&[de.inter]), 14.0);
    feat_span.features = &kern_off;
    let (_, cf_a, rf_a, _, _) = de.check_span(&base16, &feat_span, &[], "kern=0 prime");
    assert_eq!((cf_a, rf_a), (16, 0));

    let wght_var = [Variation::new(*b"wght", 600.0)];
    let mut var_span = SpanInput::plain(FamilyStack::from_slice(&[de.inter]), 14.0);
    var_span.variations = &wght_var;
    let (_, cv_a, rv_a, _, _) = de.check_span(&base16, &var_span, &[], "wght var prime");
    assert_eq!((cv_a, rv_a), (16, 0));

    de.warm.shaper.set_ascii_segment_reuse_enabled(false);
    let (_, cd, rd, _, _) = de.check_span(&base16, &var_span, &[], "reuse disabled");
    assert_eq!((cd, rd), (16, 0));
    de.warm.shaper.set_ascii_segment_reuse_enabled(true);

    // 4. Quiet-run shrink (`SEG_OVERSIZED_QUIET_LIMIT = 32`) + live byte accounting exactness.
    let _ = de.check_inter(&over_512, "re-prime oversized for quiet shrink");
    let peak = de.warm.shaper.retained_bytes();
    assert!(total_retained_bytes() >= peak);
    let quiet_span = SpanInput::plain(FamilyStack::from_slice(&[de.inter]), 14.0);
    for _ in 0..(SEG_OVERSIZED_QUIET_LIMIT - 1) {
        let _ = de.warm.shape_paragraph(
            "quiet label", &quiet_span, &[], &[], &[],
            BaseDirection::Ltr, AnalysisMode::default(), LineBreakConfig::default(), true, &de.col,
        );
    }
    assert_eq!(de.warm.shaper.retained_bytes(), peak, "scratch must stay warm through 31 quiet runs");
    let _ = de.warm.shape_paragraph(
        "quiet label", &quiet_span, &[], &[], &[],
        BaseDirection::Ltr, AnalysisMode::default(), LineBreakConfig::default(), true, &de.col,
    );
    assert!(de.warm.shaper.retained_bytes() < peak, "32nd quiet run must shrink oversized scratch");

    let (_, cr_post, rr_post, _) = de.check_inter(&over_512, "rebuild after quiet shrink");
    assert_eq!((cr_post, rr_post), (512, 0));

    de.warm.clear_caches();
    assert_eq!(de.warm.shaper.retained_bytes(), 0, "clear_caches must zero retained_bytes");

    // 5. End-to-end `Keep::Secret` isolation & `SHAPER_GAUGE` non-underflow via `TextSystem`.
    let style = TextStyle::new(14.0, 400.0);
    let para = segmented_paragraph(40, CLEAN_GAP);
    let mut ts = TextSystem::default();
    let mut fresh = TextSystem::default();

    let base_l = ts.layout_rich(&para, &[], style, 1.0, Some(600.0));
    let ref_l = fresh.layout_rich(&para, &[], style, 1.0, Some(600.0));
    assert_eq!(base_l.width().to_bits(), ref_l.width().to_bits());
    assert_eq!(base_l.height().to_bits(), ref_l.height().to_bits());
    if procwatch::gauges_enabled() {
        sync_shaper_gauge();
        assert!(SHAPER_GAUGE.get() > 0, "SHAPER_GAUGE must reflect live shaper bytes");
    }

    let secret_text = segmented_paragraph(20, CLEAN_GAP);
    let secret_in = TextInput::plain(&secret_text, &[], style);
    let secret_l = ts.layout_input(&secret_in, 1.0, Some(600.0), Alignment::Start, Keep::Secret);
    let secret_ref = fresh.layout_rich(&secret_text, &[], style, 1.0, Some(600.0));
    assert_eq!(secret_l.width().to_bits(), secret_ref.width().to_bits());
    assert_eq!(secret_l.height().to_bits(), secret_ref.height().to_bits());

    let edited_para = para.replacen("[000020]", "[000029]", 1);
    let post_l = ts.layout_rich(&edited_para, &[], style, 1.0, Some(600.0));
    let post_ref = fresh.layout_rich(&edited_para, &[], style, 1.0, Some(600.0));
    assert_eq!(post_l.width().to_bits(), post_ref.width().to_bits());
    assert_eq!(post_l.height().to_bits(), post_ref.height().to_bits());

    ts.end_commit();
    ts.trim_unused();
    ts.rest();
    drop(ts);
    drop(fresh);
    drop(de);
    sync_shaper_gauge();
    assert!(SHAPER_GAUGE.get() >= 0, "SHAPER_GAUGE must never underflow");
}

#[test]
fn large_ascii_edit_headroom_avoids_doubling_cliff_and_keeps_small_and_secret_zero_overhead() {
    // 1. Direct headroom policy unit invariants (small, cold-open, cold-jump, proportional burst).
    let mut v: Vec<u8> = Vec::new();
    reserve_ascii_edit_headroom(&mut v, ASCII_EDIT_HEADROOM_MIN_LEN);
    assert_eq!(v.capacity(), ASCII_EDIT_HEADROOM_MIN_LEN);
    let mut cold: Vec<u8> = Vec::new();
    reserve_ascii_edit_headroom(&mut cold, ASCII_EDIT_HEADROOM_MIN_LEN + 1);
    assert_eq!(cold.capacity(), ASCII_EDIT_HEADROOM_MIN_LEN + 1 + ASCII_INITIAL_EDIT_HEADROOM);
    reserve_ascii_edit_headroom(&mut cold, 200_000);
    assert_eq!(cold.capacity(), 200_000 + ASCII_INITIAL_EDIT_HEADROOM);
    reserve_ascii_edit_headroom(&mut cold, 200_000 + ASCII_INITIAL_EDIT_HEADROOM + 1);
    assert_eq!(cold.capacity(), 200_000 + ASCII_INITIAL_EDIT_HEADROOM + 1 + 16_384);
    let mut mid: Vec<u8> = vec![0; 8_000];
    reserve_ascii_edit_headroom(&mut mid, 1);
    assert_eq!(mid.capacity(), 8_001 + (8_001 / 8));
    // `isize::MAX`-byte cap clamping: optional headroom never overflows when `needed` itself fits.
    let elem_size = std::mem::size_of::<rune_font::GlyphInfo>();
    let max_elems = (isize::MAX as usize) / elem_size;
    assert_eq!(ascii_edit_headroom_extra(0, max_elems, elem_size), 0);
    assert_eq!(ascii_edit_headroom_extra(0, max_elems - 10, elem_size), 10);
    assert_eq!(ascii_edit_headroom_extra(max_elems - 11, max_elems - 10, elem_size), 10);
    assert_eq!(ascii_edit_headroom_extra(max_elems - 101, max_elems - 100, elem_size), 100);
    assert_eq!(ascii_edit_headroom_extra(0, max_elems.saturating_add(1), elem_size), 0);
    assert_eq!(ascii_edit_headroom_extra(0, isize::MAX as usize - 5, 0), 5);

    // 2. Small-text (<= 4,096) zero extra headroom across Analyzer (wrap + no_wrap) & Shaper.
    let small_4k = "a ".repeat(ASCII_EDIT_HEADROOM_MIN_LEN / 2);
    assert_eq!(small_4k.len(), ASCII_EDIT_HEADROOM_MIN_LEN);
    let mut small_analyzer = crate::engine::Analyzer::new();
    let mut small_analysis = crate::engine::Analysis::default();
    small_analyzer.analyze(
        &small_4k, BaseDirection::Ltr, AnalysisMode::default(),
        LineBreakConfig::default(), &[], &mut small_analysis,
    );
    assert_eq!(small_analysis.info.capacity(), ASCII_EDIT_HEADROOM_MIN_LEN);
    let mut no_wrap_analysis = crate::engine::Analysis::default();
    let no_wrap = AnalysisMode { no_wrap: true, ..AnalysisMode::default() };
    small_analyzer.analyze(
        &small_4k, BaseDirection::Ltr, no_wrap,
        LineBreakConfig::default(), &[], &mut no_wrap_analysis,
    );
    assert_eq!(no_wrap_analysis.info.capacity(), ASCII_EDIT_HEADROOM_MIN_LEN);
    let mut small_de = DualEngine::new();
    small_de.warm_inter();
    let small_seg = segmented_paragraph(16, CLEAN_GAP);
    assert!(small_seg.len() <= ASCII_EDIT_HEADROOM_MIN_LEN);
    let (_, _, _, small_dirty) = small_de.check_inter(&small_seg, "small <= 4096 segmented");
    assert!(small_dirty <= ASCII_EDIT_HEADROOM_MIN_LEN);
    assert_eq!(small_de.warm.analysis.info.capacity(), small_seg.len());
    assert_eq!(small_de.warm.shaper.seg_scratch.dirty_caps(), (small_dirty, small_dirty, small_dirty));

    // 3. Cold ~206 KB 520-span plain-ASCII paragraph: exact +256 headroom (and 0 on Keep::Secret).
    let mut de = DualEngine::new();
    de.warm_inter();
    let gap_206k = format!("{CLEAN_GAP_LONG}quiet harbor breeze ");
    let mut current = segmented_paragraph(520, &gap_206k);
    assert!(current.len() >= 204_000, "expected ~206 KB paragraph, got {} B", current.len());

    let (hits, calls, reused, dirty_bytes) = de.check_inter(&current, "cold 206KB 520-span");
    assert_eq!((hits, calls, reused), (1, 512, 0));
    assert!(dirty_bytes > ASCII_EDIT_HEADROOM_MIN_LEN);
    let cold_info_cap = de.warm.analysis.info.capacity();
    let cold_retained = de.warm.shaper.retained_bytes();
    let cold_dirty_cap = dirty_bytes + ASCII_INITIAL_EDIT_HEADROOM;
    assert_eq!(cold_info_cap, current.len() + ASCII_INITIAL_EDIT_HEADROOM);
    assert_eq!(de.warm.shaper.seg_scratch.dirty_caps(), (cold_dirty_cap, cold_dirty_cap, cold_dirty_cap));
    // `no_reuse` (`set_ascii_edit_reuse_enabled(false)`, used by `Keep::Secret`) adds 0 headroom
    // in both `Analysis::info` (wrap + `no_wrap`) and `SegmentedAsciiScratch`.
    assert_eq!(de.no_reuse.analysis.info.capacity(), current.len());
    assert_eq!(de.no_reuse.shaper.seg_scratch.dirty_caps(), (dirty_bytes, dirty_bytes, 0));
    let mut secret_no_wrap = crate::engine::Analysis::default();
    de.no_reuse.analyzer.analyze(
        &current, BaseDirection::Ltr, no_wrap,
        LineBreakConfig::default(), &[], &mut secret_no_wrap,
    );
    assert_eq!(secret_no_wrap.info.capacity(), current.len());
    let dirty_elem_bytes = std::mem::size_of::<rune_font::GlyphInfo>()
        + std::mem::size_of::<rune_font::GlyphPosition>()
        + 1;
    assert_eq!(
        de.warm.shaper.seg_scratch.retained_bytes(),
        cold_dirty_cap * dirty_elem_bytes
            + 512 * (std::mem::size_of::<(u32, u32, u32)>() + CACHED_SPAN_BYTES),
    );
    assert_eq!(
        cold_retained - de.no_reuse.shaper.retained_bytes(),
        ASCII_INITIAL_EDIT_HEADROOM * dirty_elem_bytes + dirty_bytes + 512 * CACHED_SPAN_BYTES,
    );

    // 4. 8 single-byte edits across clean & unmerged dirty spans: 0 growth + 511 reused + 0-ULP.
    for (idx, span_id) in [50_usize, 150, 250, 350].into_iter().enumerate() {
        let clean_tag = format!("[{span_id:06}] ");
        let pos = current.find(&clean_tag).expect("clean tag") + clean_tag.len() + 120;
        current.insert(pos, char::from(b'a' + idx as u8));
        let (h, c, r, b) = de.check_inter(&current, &format!("clean 1B edit #{idx}"));
        assert_eq!((h, c, r, b), (1, 0, 512, 0));
        assert_eq!(de.warm.analysis.info.capacity(), cold_info_cap);
        assert_eq!(de.warm.shaper.retained_bytes(), cold_retained);

        let dirty_id = 100 + idx * 100;
        let from = format!("[{dirty_id:06}]");
        let to = format!("[00[0{dirty_id:03}]");
        assert!(current.contains(&from));
        current = current.replacen(&from, &to, 1);
        let (h, c, r, _) = de.check_inter(&current, &format!("dirty 1B edit #{idx}"));
        assert_eq!((h, c, r), (1, 1, 511));
        assert_eq!(de.warm.analysis.info.capacity(), cold_info_cap);
        assert_eq!(de.warm.shaper.retained_bytes(), cold_retained);
    }

    // 5. Continue past 260 single-byte dirty insertions: bounded <= 12.5% growth (never 2x) + 0-ULP.
    let inter_span = SpanInput::plain(FamilyStack::from_slice(&[de.inter]), 14.0);
    let mut dirty_inserted = 4_usize;
    let mut next_span = 101_usize;
    while dirty_inserted < 260 {
        if matches!(next_span, 100 | 200 | 300 | 400) {
            next_span += 1;
            continue;
        }
        let from = format!("[{next_span:06}]");
        let to = format!("[00[0{next_span:03}]");
        assert!(current.contains(&from), "missing {from}");
        current = current.replacen(&from, &to, 1);
        dirty_inserted += 1;
        next_span += 1;
        if matches!(dirty_inserted, 252 | 253 | 256 | 257 | 260) {
            let (h, c, r, _) = de.check_inter(&current, &format!("burst dirty #{dirty_inserted}"));
            assert_eq!((h, c, r), (1, 1, 511));
            if dirty_inserted == 252 {
                assert_eq!(de.warm.analysis.info.capacity(), cold_info_cap);
            }
            if dirty_inserted == 256 {
                assert_eq!(de.warm.shaper.retained_bytes(), cold_retained);
            }
        } else {
            let calls_pre = de.warm.shaper.ascii_segmented_harf_calls();
            let reused_pre = de.warm.shaper.ascii_segmented_reused_spans();
            let _ = de.warm.shape_paragraph(
                &current, &inter_span, &[], &[], &[],
                BaseDirection::Ltr, AnalysisMode::default(), LineBreakConfig::default(), true, &de.col,
            );
            assert_eq!(de.warm.shaper.ascii_segmented_harf_calls() - calls_pre, 1);
            assert_eq!(de.warm.shaper.ascii_segmented_reused_spans() - reused_pre, 511);
        }
    }
    let burst_info_cap = de.warm.analysis.info.capacity();
    assert!(burst_info_cap > cold_info_cap && burst_info_cap - cold_info_cap <= (cold_info_cap + 1) / 8 + 1);
    assert!(burst_info_cap < cold_info_cap * 2);
    let (gi_cap, gp_cap, cb_cap) = de.warm.shaper.seg_scratch.dirty_caps();
    assert!(gi_cap > cold_dirty_cap && gi_cap == gp_cap && gi_cap == cb_cap);
    assert!(gi_cap - cold_dirty_cap <= (cold_dirty_cap + 1) / 8 + 1 && gi_cap < cold_dirty_cap * 2);
    let burst_retained = de.warm.shaper.retained_bytes();
    assert!(burst_retained > cold_retained);
    assert!(burst_retained - cold_retained <= cold_retained / 8 + 2 * dirty_elem_bytes);

    // 6. 32 quiet runs shrink oversized scratch, `clear_caches()` zeros bytes, `SHAPER_GAUGE` settles.
    for _ in 0..(SEG_OVERSIZED_QUIET_LIMIT - 1) {
        let _ = de.warm.shape_paragraph(
            "quiet label", &inter_span, &[], &[], &[],
            BaseDirection::Ltr, AnalysisMode::default(), LineBreakConfig::default(), true, &de.col,
        );
    }
    assert_eq!(de.warm.shaper.retained_bytes(), burst_retained);
    let _ = de.warm.shape_paragraph(
        "quiet label", &inter_span, &[], &[], &[],
        BaseDirection::Ltr, AnalysisMode::default(), LineBreakConfig::default(), true, &de.col,
    );
    let (gi_s, gp_s, cb_s) = de.warm.shaper.seg_scratch.dirty_caps();
    assert!(gi_s <= SEG_SCRATCH_SHRINK_CAP && gp_s <= SEG_SCRATCH_SHRINK_CAP && cb_s == 0);
    assert!(de.warm.shaper.retained_bytes() < burst_retained);

    de.warm.clear_caches();
    de.no_reuse.clear_caches();
    de.reference.clear_caches();
    assert_eq!(de.warm.shaper.retained_bytes(), 0);
    assert_eq!(de.warm.shaper.last_reported_bytes, 0);
    assert_eq!(de.warm.shaper.seg_scratch.dirty_caps(), (0, 0, 0));
    drop(small_de);
    drop(de);
    sync_shaper_gauge();
    assert!(SHAPER_GAUGE.get() >= 0);
}

#[test]
fn single_span_numbered_lines_reuse_across_old_16_byte_clean_threshold() {
    // 66-byte prefix + 3-digit suffix = 69 bytes; under `Inter-Regular`, the single merged dirty
    // span is `1..59` (58 bytes), so 69- and 73-byte rows have 11 and 15 clean bytes (previously
    // rejected by the 16-byte threshold), while 74-byte rows have 16 clean bytes.
    let prefix = "fn example(x: u32) -> u32 { let y = x * 2 + 1; y } // pasted code ";
    let mut expected_bytes = None;
    for extra in [0_usize, 4, 5] {
        let mut de = DualEngine::new();
        de.warm_inter();
        let pad = "a".repeat(extra);
        let (mut calls, mut reused, mut bytes) = (0_usize, 0_usize, 0_usize);
        for i in 0..8 {
            let line = format!("{prefix}{pad}{:03}", (i * 137) % 1000);
            let (hits, c, r, b) = de.check_inter(&line, &line);
            assert_eq!(
                hits,
                1,
                "expected segmented ASCII hit for len {}",
                line.len()
            );
            calls += c;
            reused += r;
            bytes += b;
        }
        assert_eq!(
            (calls, reused),
            (1, 7),
            "extra={extra}: expected 1 segmented call and 7 reused spans",
        );
        let first = *expected_bytes.get_or_insert(bytes);
        assert_eq!(
            bytes, first,
            "extra={extra}: expected identical single-span byte count",
        );
        assert!(
            bytes > 0 && bytes < prefix.len() + 3,
            "expected partial dirty span, got {bytes}",
        );

        // Editing inside the dirty span must reshape instead of reusing, keeping 0-ULP parity.
        let edited = format!("{}{pad}999", prefix.replacen("2 + 1", "2 + 2", 1));
        let (hits, c, r, b) = de.check_inter(&edited, "edited dirty span");
        assert_eq!((hits, c, r, b), (1, 1, 0, first));
    }
}

const INTER_MED: &[u8] = include_bytes!("../../../../rune-text-fonts/assets/Inter-Medium.ttf");
const INTER_VAR: &[u8] = include_bytes!("../../../../../themes/opencode/assets/fonts/InterVariable.ttf");

#[test]
fn closed_span_cache_collapses_headings_and_preserves_0ulp_parity_across_fonts() {
    let mut de = DualEngine::new();
    de.col.register_fonts(FontBlob::from_static(INTER_MED), None);
    let mut semi = SpanInput::plain(FamilyStack::from_slice(&[de.inter]), 14.0);
    semi.weight = FontWeight::new(600.0);
    let mut med = SpanInput::plain(FamilyStack::from_slice(&[de.inter]), 14.0);
    med.weight = FontWeight::new(500.0);
    let reg = SpanInput::plain(FamilyStack::from_slice(&[de.inter]), 14.0);
    let mono = SpanInput::plain(FamilyStack::from_slice(&[de.mono]), 14.0);
    for sp in [&reg, &med, &semi, &mono] {
        for _ in 0..4 {
            let _ = de.warm.shape_paragraph(
                "warmup plain ascii run", sp, &[], &[], &[],
                BaseDirection::Ltr, AnalysisMode::default(), LineBreakConfig::default(), true, &de.col,
            );
        }
    }

    let calls_before = de.warm.shaper.ascii_segmented_harf_calls();
    for sec in 1..=600 {
        let heading = format!("## Section {sec}: Subsystem Design and Invariants");
        let (h, _, _, _, _) = de.check_span(&heading, &semi, &[], &heading);
        assert_eq!(h, 1, "heading {sec} must stay on segmented ASCII fast path");
    }
    let heading_calls = de.warm.shaper.ascii_segmented_harf_calls() - calls_before;
    assert!(heading_calls <= 10, "600 headings must collapse into <= 10 closed-span shapes, got {heading_calls}");
    assert!(de.warm.shaper.retained_bytes() > 0);
    assert_eq!(de.warm.shaper.last_reported_bytes, de.warm.shaper.retained_bytes());

    // Distinct features / sizes / fonts must not collide and must stay 0-ULP identical.
    let calt_off = [Feature::new(*b"calt", 0)];
    let mut no_calt = semi.clone();
    no_calt.features = &calt_off;
    let mut semi_18 = semi.clone();
    semi_18.font_size = 18.0;
    let edges = [
        "Item 1.a: validate invariants across subsystems",
        "Item 42.a: validate invariants across subsystems",
        "10:30",
        "A: b",
        "A:  B",
        "A:   c",
        "A:   C",
        "(123: S)",
        "foo(123456: S)",
        "amber lantern ): quiet harbor copper meadow",
        "amber lantern foo(123456: S) quiet harbor copper meadow",
        "Section 7: A:  B and A:   c and 10:30 quiet harbor",
        "amber lantern Section 9: Subsystem Design and quiet",
    ];
    for sp in [&reg, &med, &semi, &semi_18, &no_calt, &mono] {
        for s in edges {
            let _ = de.check_span(s, sp, &[], s);
        }
    }

    // Deterministic pseudo-random printable ASCII parity across Inter-SemiBold and InterVariable.
    let mut state = 0x9E37_79B9_7F4A_7C15_u64;
    let mut next_u64 = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    let mut vcol = FontCollection::new();
    vcol.register_fonts(FontBlob::from_static(INTER_VAR), None);
    let vinter = vcol.family_id("Inter").expect("InterVariable");
    vcol.set_generic_families(GenericFamily::SansSerif, [vinter]);
    let mut vref = EngineScratch::new();
    vref.shaper.ascii_fast_path = false;
    let mut vfast = EngineScratch::new();
    let vspan = SpanInput::plain(FamilyStack::from_slice(&[vinter]), 14.0);
    for _ in 0..4 {
        let _ = vfast.shape_paragraph(
            "warmup plain ascii run", &vspan, &[], &[], &[],
            BaseDirection::Ltr, AnalysisMode::default(), LineBreakConfig::default(), true, &vcol,
        );
    }
    let alphabet = b"abcdeABCDE01239 :()-[]{}*+<>=";
    for case in 0..120 {
        let len = 12 + (next_u64() as usize % 64);
        let mut s = String::with_capacity(len);
        for _ in 0..len {
            let idx = (next_u64() as usize) % alphabet.len();
            s.push(char::from(alphabet[idx]));
        }
        let label = format!("rand-{case}");
        let _ = de.check_span(&s, &semi, &[], &label);
        let exp = vref.shape_paragraph(
            &s, &vspan, &[], &[], &[], BaseDirection::Ltr,
            AnalysisMode::default(), LineBreakConfig::default(), true, &vcol,
        );
        let got = vfast.shape_paragraph(
            &s, &vspan, &[], &[], &[], BaseDirection::Ltr,
            AnalysisMode::default(), LineBreakConfig::default(), true, &vcol,
        );
        assert_shaped_0ulp(&exp, &got, &format!("ivar-{label}"));
    }

    de.warm.clear_caches();
    assert_eq!(de.warm.shaper.retained_bytes(), 0);
    assert_eq!(de.warm.shaper.last_reported_bytes, 0);
}

#[test]
fn emoji_and_non_ascii_outer_context_reuses_ascii_run_with_0ulp_parity() {
    let mut de = DualEngine::new();
    de.warm_inter();

    // Streaming append after a leading emoji: ~1,000 B of ASCII containing edge-unsafe punctuation
    // (`-`, `:`) and an interior contextual trigger (`1:30`). Only the leading edge and `1:30` are
    // shaped on the first frame; subsequent clean appends reuse both spans without reshaping the
    // ASCII run.
    let mut para = String::from("Done \u{2705} ");
    for i in 0..7 {
        para.push_str(CLEAN_GAP);
        if i == 2 {
            para.push_str("status: ok - checked at 1:30 ");
        }
    }
    assert!(para.len() > 1_000);
    let (hits0, calls0, _, bytes0) = de.check_inter(&para, "emoji stream initial");
    assert!(hits0 >= 1, "expected ASCII/segmented hit on long run after emoji");
    assert!(calls0 >= 1, "expected segmented edge shaping on first frame");
    assert!(bytes0 < 200, "expected only emoji + tiny dirty spans shaped, got {bytes0} of {}", para.len());

    let emoji_bytes = "\u{2705}".len();
    for step in 0..8 {
        write!(&mut para, "token{step} ").expect("write");
        let (hits, calls, reused, bytes) = de.check_inter(&para, &format!("emoji stream append {step}"));
        assert!(hits >= 1);
        assert_eq!(calls, 0, "append {step} should reuse retained edge + interior dirty spans");
        assert!(reused >= 2, "append {step} should reuse both retained spans, got {reused}");
        assert_eq!(bytes, emoji_bytes, "append {step} should only shape the emoji run, got {bytes}");
    }

    // Replacing the leading emoji changes the 5-codepoint pre-context and must reshape the edge.
    let swapped = para.replacen('\u{2705}', "\u{274C}", 1);
    let (_, calls_swap, reused_swap, bytes_swap) = de.check_inter(&swapped, "emoji swapped");
    assert_eq!(calls_swap, 1, "changing pre-context emoji must reshape only the left edge span");
    assert!(reused_swap >= 1, "interior dirty span stays reused after emoji swap");
    assert!(bytes_swap < 120, "expected only swapped emoji + left edge shaped, got {bytes_swap}");

    // 0-ULP parity for ZWJ sequences, skin-tone modifiers, VS15/VS16, keycaps, regional-indicator
    // flags, CJK, and RTL/bidi text flanking ASCII runs on the left, right, and both sides.
    let markers = [
        "\u{2705}",
        "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}\u{200D}\u{1F466}",
        "\u{1F469}\u{1F3FD}\u{200D}\u{1F4BB}",
        "\u{1F44D}\u{1F3FF}",
        "\u{263A}\u{FE0E}",
        "\u{2764}\u{FE0F}",
        "#\u{FE0F}\u{20E3}",
        "\u{1F1FA}\u{1F1F8}",
        "\u{1F1EF}\u{1F1F5}",
        "\u{65E5}\u{672C}\u{8A9E}",
        "\u{0645}\u{0631}\u{062D}\u{0628}\u{0627}",
        "\u{05E9}\u{05DC}\u{05D5}\u{05DD}",
    ];
    let body = format!(": - 1:30 {CLEAN_GAP}A: B -> 2x3 (ok) {CLEAN_GAP}9:45 - :");
    let reg = SpanInput::plain(FamilyStack::from_slice(&[de.inter]), 14.0);
    let mono = SpanInput::plain(FamilyStack::from_slice(&[de.mono]), 14.0);
    for _ in 0..4 {
        let _ = de.warm.shape_paragraph(
            "warmup plain ascii run", &mono, &[], &[], &[],
            BaseDirection::Ltr, AnalysisMode::default(), LineBreakConfig::default(), true, &de.col,
        );
    }
    for (mi, m) in markers.iter().enumerate() {
        for (kind, sample) in [
            ("left", format!("Done {m}{body}")),
            ("right", format!("{body}{m} end")),
            ("both", format!("{m} {body} {m}")),
        ] {
            let _ = de.check_span(&sample, &reg, &[], &format!("inter-{mi}-{kind}"));
            let _ = de.check_span(&sample, &mono, &[], &format!("mono-{mi}-{kind}"));
            if mi >= 10 {
                let exp = de.reference.shape_paragraph(
                    &sample, &reg, &[], &[], &[], BaseDirection::Rtl,
                    AnalysisMode::default(), LineBreakConfig::default(), true, &de.col,
                );
                let got = de.warm.shape_paragraph(
                    &sample, &reg, &[], &[], &[], BaseDirection::Rtl,
                    AnalysisMode::default(), LineBreakConfig::default(), true, &de.col,
                );
                assert_shaped_0ulp(&exp, &got, &format!("rtl-{mi}-{kind}"));
            }
        }
    }

    // Deterministic pseudo-random ASCII flanked by non-ASCII across InterVariable.
    let mut vcol = FontCollection::new();
    vcol.register_fonts(FontBlob::from_static(INTER_VAR), None);
    let vinter = vcol.family_id("Inter").expect("InterVariable");
    vcol.set_generic_families(GenericFamily::SansSerif, [vinter]);
    let mut vref = EngineScratch::new();
    vref.shaper.ascii_fast_path = false;
    let mut vfast = EngineScratch::new();
    let vspan = SpanInput::plain(FamilyStack::from_slice(&[vinter]), 14.0);
    for _ in 0..4 {
        let _ = vfast.shape_paragraph(
            "warmup plain ascii run", &vspan, &[], &[], &[],
            BaseDirection::Ltr, AnalysisMode::default(), LineBreakConfig::default(), true, &vcol,
        );
    }
    let mut state = 0xD1B5_4A32_D192_ED03_u64;
    let mut next_u64 = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    let alphabet = b"abcdexABCDEX01239 :()-[]*+<>=";
    for case in 0..100 {
        let len = 48 + (next_u64() as usize % 96);
        let mut s = String::with_capacity(len + 32);
        let left_m = markers[next_u64() as usize % markers.len()];
        let right_m = markers[next_u64() as usize % markers.len()];
        if case % 3 != 1 { s.push_str(left_m); }
        for _ in 0..len {
            s.push(char::from(alphabet[next_u64() as usize % alphabet.len()]));
        }
        if case % 3 != 0 { s.push_str(right_m); }
        let exp = vref.shape_paragraph(
            &s, &vspan, &[], &[], &[], BaseDirection::Ltr,
            AnalysisMode::default(), LineBreakConfig::default(), true, &vcol,
        );
        let got = vfast.shape_paragraph(
            &s, &vspan, &[], &[], &[], BaseDirection::Ltr,
            AnalysisMode::default(), LineBreakConfig::default(), true, &vcol,
        );
        assert_shaped_0ulp(&exp, &got, &format!("ivar-emoji-rand-{case}"));
    }
}
