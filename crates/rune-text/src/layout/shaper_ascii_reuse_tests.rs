use std::sync::Arc;

use parley::fontique::{Blob, Synthesis};
use parley_engine::itemize::Item;
use parley_engine::{
    Analysis, AnalysisOptions, Analyzer, FontData, FontInstance, ShapeOptions, ShapedText, Shaper,
};

use crate::fonts::default_fonts::DEFAULT_FONTS;
use crate::{TextStyle, TextSystem};

use super::super::{
    SingleFont, assert_shaped_bit_identical, inter_font, plex_mono_font, shape_with_options,
};
use super::{CLEAN_SEGMENT_GAP, segmented_paragraph, warm_inter_shaper};

fn shape_with_all_options(
    shaper: &mut Shaper,
    text: &str,
    font: &FontInstance,
    font_size: f32,
    features: &[parley::FontFeature],
    variations: &[parley::FontVariation],
) -> ShapedText {
    let mut analyzer = Analyzer::new();
    let mut analysis = Analysis::new();
    analyzer.analyze(text, &AnalysisOptions::default(), &mut analysis);
    let char_count = analysis.char_info().len();
    let styles = vec![0_u16; char_count];
    let mut shaped = ShapedText::new();
    if char_count == 0 {
        return shaped;
    }
    let items = [Item {
        char_end: u32::try_from(char_count).expect("test text fits in u32"),
        options: ShapeOptions {
            font_size,
            language: None,
            features,
            variations,
        },
    }];
    shaper.shape_text(
        text,
        &analysis,
        &styles,
        items,
        SingleFont(font.clone()),
        &mut shaped,
    );
    shaped
}

fn shape_multi_item_with_features(
    shaper: &mut Shaper,
    parts: &[(&str, f32)],
    font: &FontInstance,
    features: &[parley::FontFeature],
) -> ShapedText {
    let mut full = String::new();
    let mut items = Vec::with_capacity(parts.len());
    let mut char_end = 0_usize;
    for &(part, font_size) in parts {
        full.push_str(part);
        char_end += part.chars().count();
        items.push(Item {
            char_end: u32::try_from(char_end).expect("multi-item text fits in u32"),
            options: ShapeOptions {
                font_size,
                language: None,
                features,
                variations: &[],
            },
        });
    }
    let mut analyzer = Analyzer::new();
    let mut analysis = Analysis::new();
    analyzer.analyze(&full, &AnalysisOptions::default(), &mut analysis);
    let styles = vec![0_u16; analysis.char_info().len()];
    let mut shaped = ShapedText::new();
    shaper.shape_text(
        &full,
        &analysis,
        &styles,
        items,
        SingleFont(font.clone()),
        &mut shaped,
    );
    shaped
}

struct DualShapers {
    reference: Shaper,
    no_reuse: Shaper,
    warm: Shaper,
}

impl DualShapers {
    fn warmed_inter(inter: &FontInstance) -> Self {
        let warm = warm_inter_shaper(inter);
        let mut no_reuse = warm_inter_shaper(inter);
        no_reuse.set_ascii_segment_reuse_enabled(false);
        let mut reference = Shaper::default();
        reference.set_ascii_fast_path_enabled(false);
        Self { reference, no_reuse, warm }
    }

    fn fresh() -> Self {
        let warm = Shaper::default();
        let mut no_reuse = Shaper::default();
        no_reuse.set_ascii_segment_reuse_enabled(false);
        let mut reference = Shaper::default();
        reference.set_ascii_fast_path_enabled(false);
        Self { reference, no_reuse, warm }
    }

    fn check(
        &mut self,
        text: &str,
        font: &FontInstance,
        font_size: f32,
        features: &[parley::FontFeature],
        variations: &[parley::FontVariation],
        label: &str,
    ) -> (usize, usize, usize) {
        let exp_ref = shape_with_all_options(&mut self.reference, text, font, font_size, features, variations);
        let exp_nr = shape_with_all_options(&mut self.no_reuse, text, font, font_size, features, variations);
        let hits_pre = self.warm.ascii_table_hits();
        let calls_pre = self.warm.ascii_segmented_harf_calls();
        let reused_pre = self.warm.ascii_segmented_reused_spans();
        let actual = shape_with_all_options(&mut self.warm, text, font, font_size, features, variations);
        assert_shaped_bit_identical(&exp_ref, &actual, &format!("{label} vs full HarfRust"));
        assert_shaped_bit_identical(&exp_nr, &actual, &format!("{label} vs uncached segmented"));
        (
            self.warm.ascii_table_hits() - hits_pre,
            self.warm.ascii_segmented_harf_calls() - calls_pre,
            self.warm.ascii_segmented_reused_spans() - reused_pre,
        )
    }

    fn check_inter(&mut self, text: &str, inter: &FontInstance, label: &str) -> (usize, usize, usize) {
        self.check(text, inter, 14.0, &[], &[], label)
    }
}

fn assert_layout_metrics_bit_identical(
    a: &crate::Layout<crate::Ink>,
    b: &crate::Layout<crate::Ink>,
    label: &str,
) {
    assert_eq!(a.lines().count(), b.lines().count(), "{label}: line count");
    assert_eq!(a.width().to_bits(), b.width().to_bits(), "{label}: width");
    assert_eq!(a.height().to_bits(), b.height().to_bits(), "{label}: height");
}

#[test]
fn coalesced_520_span_paragraph_reuses_511_spans_per_edit_across_positions() {
    let inter = inter_font();
    let mut ds = DualShapers::warmed_inter(&inter);
    let mut current = segmented_paragraph(520, CLEAN_SEGMENT_GAP);

    // Cold shape of the 520-span coalesced paragraph shapes all 512 post-coalesce dirty spans.
    assert_eq!(ds.check_inter(&current, &inter, "initial 520-span coalesced"), (1, 512, 0));
    assert_eq!(ds.no_reuse.ascii_segmented_harf_calls(), 512);
    assert_eq!(ds.no_reuse.ascii_segmented_reused_spans(), 0);

    // Identical re-shape reuses all 512 dirty spans with 0 HarfRust calls.
    assert_eq!(ds.check_inter(&current, &inter, "identical 520-span reshape"), (1, 0, 512));

    // Single-span edits at start, quarter, middle, three-quarters, and end each execute exactly
    // 1 HarfRust call and reuse all 511 unchanged spans with 0-ULP parity.
    let edits = [
        ("start", "[000000]", "[000009]"),
        ("quarter", "[000130]", "[000139]"),
        ("middle", "[000260]", "[000269]"),
        ("three-quarters", "[000390]", "[000399]"),
        ("end", "[000519]", "[000518]"),
    ];
    for (label, from, to) in edits {
        assert!(current.contains(from), "expected {from} present for {label}");
        current = current.replacen(from, to, 1);
        let nr_pre = ds.no_reuse.ascii_segmented_harf_calls();
        assert_eq!(
            ds.check_inter(&current, &inter, &format!("520-span edit at {label}")),
            (1, 1, 511),
            "edit at {label} must call HarfRust once and reuse 511 spans"
        );
        assert_eq!(
            ds.no_reuse.ascii_segmented_harf_calls() - nr_pre,
            512,
            "disabled-reuse shaper must reshape all 512 spans at {label}"
        );
        assert_eq!(ds.no_reuse.ascii_segmented_reused_spans(), 0);
    }
}

#[test]
fn mixed_16_step_ligature_kerning_and_backspace_sequence_matches_zero_ulp() {
    let inter = inter_font();

    for (mode, initial_spans) in [("uncoalesced-32", 32_usize), ("coalesced-520", 520_usize)] {
        let mut ds = DualShapers::warmed_inter(&inter);
        let mut text = segmented_paragraph(initial_spans, CLEAN_SEGMENT_GAP);

        // Step 1: initial shape populates retained spans.
        assert_eq!(
            ds.check_inter(&text, &inter, &format!("{mode} step 1 initial")),
            (1, initial_spans.min(512), 0)
        );

        // Step 2: clean prose edit near start shifts later offsets.
        text = text.replacen("copper meadow signal drift", "copper meadow warm signal drift", 1);
        let (_, c2, r2) = ds.check_inter(&text, &inter, &format!("{mode} step 2 clean insert start"));
        if initial_spans == 32 {
            assert_eq!((c2, r2), (0, 32));
        }

        // Step 3: clean prose edit mid-paragraph (kept gap on both modes -> 0 HarfRust calls).
        let mid_tag = format!("[{:06}] ", initial_spans / 2);
        let mid_pos = text.find(&mid_tag).expect("mid tag present") + mid_tag.len() + 60;
        text.insert_str(mid_pos, "steady ");
        let (_, c3, r3) = ds.check_inter(&text, &inter, &format!("{mode} step 3 clean insert mid"));
        assert_eq!((c3, r3), (0, initial_spans.min(512)));

        // Step 4: edit 1 digit inside an existing dirty span (mid_new == 1, suffix > 0).
        let edit_from = format!("[{:06}]", initial_spans / 2);
        let edit_to = format!("[{:06}]", initial_spans / 2 + 100_000);
        text = text.replacen(&edit_from, &edit_to, 1);
        let (_, c4, r4) = ds.check_inter(&text, &inter, &format!("{mode} step 4 single span edit"));
        assert_eq!((c4, r4), (1, initial_spans.min(512) - 1));

        // Step 5: insert arrow ligature `a->b` inside clean gap #5 (grows dirty span count).
        let gap5_mid = text.find("[000005] ").expect("span 5 present") + 9 + 70;
        text.insert_str(gap5_mid, "a->b ");
        let (_, c5, r5) = ds.check_inter(&text, &inter, &format!("{mode} step 5 insert arrow"));
        if initial_spans == 32 {
            assert_eq!((c5, r5), (1, 32));
        }

        // Step 6: insert kerning-heavy uppercase words right before span #6.
        let gap6_pos = text.find("[000006] ").expect("span 6 present");
        text.insert_str(gap6_pos, "AVATAR Wait To ");
        let _ = ds.check_inter(&text, &inter, &format!("{mode} step 6 kerning pair near seam"));

        // Step 7: insert second arrow ligature `c->d` in clean gap #7.
        let gap7_mid = text.find("[000007] ").expect("span 7 present") + 9 + 70;
        text.insert_str(gap7_mid, "c->d ");
        let _ = ds.check_inter(&text, &inter, &format!("{mode} step 7 second arrow"));

        // Step 8: insert new bracket span `[999999]` in clean gap #8.
        let gap8_mid = text.find("[000008] ").expect("span 8 present") + 9 + 70;
        text.insert_str(gap8_mid, "[999999] ");
        let _ = ds.check_inter(&text, &inter, &format!("{mode} step 8 insert bracket span"));

        // Step 9: insert Latin ligature words `fi fl ffi` in clean gap #9.
        let gap9_mid = text.find("[000009] ").expect("span 9 present") + 9 + 70;
        text.insert_str(gap9_mid, "fi fl ffi ");
        let _ = ds.check_inter(&text, &inter, &format!("{mode} step 9 fi fl ffi"));

        // Step 10: backspace '>' in `a->b` -> `a-b` (shrinks span count on uncoalesced with 0 calls).
        text = text.replacen("a->b ", "a-b ", 1);
        let (_, c10, r10) = ds.check_inter(&text, &inter, &format!("{mode} step 10 backspace arrow"));
        if initial_spans == 32 {
            assert_eq!((c10, r10), (0, 34));
        }

        // Step 11: backspace `[999999] ` completely (shrinks span count again).
        text = text.replacen("[999999] ", "", 1);
        let (_, c11, _) = ds.check_inter(&text, &inter, &format!("{mode} step 11 delete bracket"));
        if initial_spans == 32 {
            assert_eq!(c11, 0);
        }

        // Step 12: insert adjacent merged pair `[111] [222]` in clean gap #10.
        let gap10_mid = text.find("[000010] ").expect("span 10 present") + 9 + 70;
        text.insert_str(gap10_mid, "[111] [222] ");
        let _ = ds.check_inter(&text, &inter, &format!("{mode} step 12 merged pair"));

        // Step 13: split `[111] [222]` with clean gap (mid_prev=1 -> mid_new=2, suffix > 0 staged splice).
        let split_replacement = format!("[111] {CLEAN_SEGMENT_GAP}[222]");
        text = text.replacen("[111] [222]", &split_replacement, 1);
        let (_, c13, r13) = ds.check_inter(&text, &inter, &format!("{mode} step 13 staged 2-span split"));
        if initial_spans == 32 {
            assert_eq!((c13, r13), (2, 33));
        }

        // Step 14: append 2 new dirty spans at end (suffix == 0, mid_new == 2 append path).
        let tail_start = text.len();
        text.push_str("[888888] ");
        text.push_str(CLEAN_SEGMENT_GAP);
        text.push_str("[777777] ");
        text.push_str(CLEAN_SEGMENT_GAP);
        let (_, c14, r14) = ds.check_inter(&text, &inter, &format!("{mode} step 14 append 2 spans"));
        if initial_spans == 32 {
            assert_eq!((c14, r14), (2, 35));
        }

        // Step 15: edit very first bracket span (`prefix == 0`, `mid_new == 1`, `suffix > 0`).
        text = text.replacen("[000000]", "[600000]", 1);
        let (_, c15, r15) = ds.check_inter(&text, &inter, &format!("{mode} step 15 edit first span"));
        if initial_spans == 32 {
            assert_eq!((c15, r15), (1, 36));
        }

        // Step 16: truncate appended tail back off (`suffix == 0`, `mid_new == 0` shrink).
        text.truncate(tail_start);
        let (_, c16, r16) = ds.check_inter(&text, &inter, &format!("{mode} step 16 truncate tail"));
        if initial_spans == 32 {
            assert_eq!((c16, r16), (0, 35));
        }

        assert!(
            ds.warm.ascii_segmented_harf_calls() * 4 < ds.no_reuse.ascii_segmented_harf_calls(),
            "{mode}: incremental reuse must slash HarfRust calls ({} vs {})",
            ds.warm.ascii_segmented_harf_calls(),
            ds.no_reuse.ascii_segmented_harf_calls()
        );
        assert!(ds.warm.ascii_segmented_reused_spans() > 0);
    }
}

#[test]
fn multi_run_cross_run_context_and_seam_kerning_edges_match_zero_ulp() {
    let inter = inter_font();
    let mut ds = DualShapers::warmed_inter(&inter);

    // 1. Multi-run `!whole_text` cross-run pre/post context (ASCII and non-ASCII neighboring runs).
    let ascii_mid = segmented_paragraph(12, CLEAN_SEGMENT_GAP);
    let arrow_gap = "Amber lantern cool harbor, copper meadow warm breeze, pebble oak wood road along the beach ";
    let mut arrow_mid = String::new();
    for _ in 0..10 {
        arrow_mid.push_str("a->b ");
        arrow_mid.push_str(arrow_gap);
    }
    let multi_cases: [(&str, [(&str, f32); 3]); 6] = [
        ("ascii-prefix-A", [("A", 12.0), (ascii_mid.as_str(), 14.0), ("Z", 12.0)]),
        ("ascii-prefix-B", [("Hello ", 12.0), (ascii_mid.as_str(), 14.0), (" world", 12.0)]),
        ("non-ascii-accent", [("é ", 12.0), (ascii_mid.as_str(), 14.0), (" ü", 12.0)]),
        ("non-ascii-cjk", [("你好 ", 12.0), (ascii_mid.as_str(), 14.0), (" 世界", 12.0)]),
        ("arrow-non-ascii-1", [("é ", 12.0), (arrow_mid.as_str(), 14.0), (" 世界", 12.0)]),
        ("arrow-non-ascii-2", [("Ω ", 12.0), (arrow_mid.as_str(), 14.0), (" π", 12.0)]),
    ];
    for (label, parts) in multi_cases {
        let exp_ref = shape_multi_item_with_features(&mut ds.reference, &parts, &inter, &[]);
        let exp_nr = shape_multi_item_with_features(&mut ds.no_reuse, &parts, &inter, &[]);
        let actual = shape_multi_item_with_features(&mut ds.warm, &parts, &inter, &[]);
        assert_shaped_bit_identical(&exp_ref, &actual, &format!("{label} vs full HarfRust"));
        assert_shaped_bit_identical(&exp_nr, &actual, &format!("{label} vs uncached segmented"));
    }

    // 1b. Active multi-run `!whole_text && !text_is_plain_ascii` segmented reuse on IBMPlexMono
    // with `frac=1` (zero `edge_context_unsafe_mask`, only `i`/`j` in `non_ascii_context_unsafe`),
    // asserting exact `ascii_segmented_harf_calls()` and `ascii_segmented_reused_spans()` so
    // silent full-run fallback cannot pass undetected.
    let mono = plex_mono_font();
    let frac_on = [parley::FontFeature::new(parley::setting::Tag::new(b"frac"), 1)];
    let mut mono_ds = DualShapers::fresh();
    for _ in 0..8 {
        let _ = shape_with_all_options(&mut mono_ds.warm, "warmup mono", &mono, 14.0, &frac_on, &[]);
        let _ = shape_with_all_options(
            &mut mono_ds.no_reuse,
            "warmup mono",
            &mono,
            14.0,
            &frac_on,
            &[],
        );
    }
    let frac_gap =
        "Amber lantern cool harbor, copper meadow warm breeze, pebble oak wood road along the beach ";
    let mut frac_mid = String::new();
    for _ in 0..12 {
        frac_mid.push_str("1/2 ");
        frac_mid.push_str(frac_gap);
    }
    let mut check_multi_mono = |parts: [(&str, f32); 3], label: &str| -> (usize, usize, usize) {
        let exp_ref =
            shape_multi_item_with_features(&mut mono_ds.reference, &parts, &mono, &frac_on);
        let exp_nr =
            shape_multi_item_with_features(&mut mono_ds.no_reuse, &parts, &mono, &frac_on);
        let hits_pre = mono_ds.warm.ascii_table_hits();
        let calls_pre = mono_ds.warm.ascii_segmented_harf_calls();
        let reused_pre = mono_ds.warm.ascii_segmented_reused_spans();
        let actual = shape_multi_item_with_features(&mut mono_ds.warm, &parts, &mono, &frac_on);
        assert_shaped_bit_identical(&exp_ref, &actual, &format!("{label} vs full HarfRust"));
        assert_shaped_bit_identical(&exp_nr, &actual, &format!("{label} vs uncached segmented"));
        (
            mono_ds.warm.ascii_table_hits() - hits_pre,
            mono_ds.warm.ascii_segmented_harf_calls() - calls_pre,
            mono_ds.warm.ascii_segmented_reused_spans() - reused_pre,
        )
    };
    assert_eq!(
        check_multi_mono([("é ", 12.0), (frac_mid.as_str(), 14.0), (" 世界", 12.0)], "mono multi prime"),
        (1, 12, 0)
    );
    // Changing non-ASCII Latin pre-context invalidates only span 0 (at d_start == 0) and reuses 11 spans.
    assert_eq!(
        check_multi_mono([("ü ", 12.0), (frac_mid.as_str(), 14.0), (" π", 12.0)], "mono multi pre-ctx change"),
        (1, 1, 11)
    );
    // Editing one middle fraction span inside the non-whole-text run reuses the other 11 spans.
    let mid_idx = frac_mid.match_indices("1/2 ").nth(6).expect("span 6 present").0;
    let mut frac_edited = frac_mid.clone();
    frac_edited.replace_range(mid_idx..mid_idx + 3, "3/4");
    assert_eq!(
        check_multi_mono([("ü ", 12.0), (frac_edited.as_str(), 14.0), (" π", 12.0)], "mono multi mid edit"),
        (1, 1, 11)
    );
    // Trailing fraction at d_end == run_len sees post-context from item 2; changing item 2
    // invalidates only that trailing span and reuses all 12 preceding spans.
    let mut frac_tail = frac_edited;
    frac_tail.push_str("1/2");
    assert_eq!(
        check_multi_mono([("ü ", 12.0), (frac_tail.as_str(), 14.0), (" π", 12.0)], "mono multi tail prime"),
        (1, 1, 12)
    );
    assert_eq!(
        check_multi_mono([("ü ", 12.0), (frac_tail.as_str(), 14.0), (" 日本", 12.0)], "mono multi post-ctx change"),
        (1, 1, 12)
    );
    assert!(mono_ds.warm.ascii_segmented_reused_spans() >= 46);
    assert!(
        mono_ds.warm.ascii_segmented_harf_calls() < mono_ds.no_reuse.ascii_segmented_harf_calls()
    );

    // 2. Sweep single-byte seam-kerning edits (`'V'`) across offsets 1..=30 after `[000005]` so
    // inside-pad bytes, the exact `right_seam_byte`, `post[0..5]` context, and far clean bytes
    // (> MAX_SEGMENT_PAD + 5) are all verified at 0-ULP with `suffix > 0`.
    let base = segmented_paragraph(16, CLEAN_SEGMENT_GAP);
    let _ = ds.check_inter(&base, &inter, "seam sweep base");
    let anchor = base.find("[000005]").expect("span 5 present") + "[000005]".len();
    for offset in 1_usize..=30 {
        let mut edited = base.clone();
        let pos = anchor + offset;
        edited.replace_range(pos..pos + 1, "V");
        let (hits, calls, reused) = ds.check_inter(&edited, &inter, &format!("seam sweep offset {offset}"));
        assert_eq!(hits, 1);
        if offset == 30 {
            let (_, c_far, r_far) = ds.check_inter(&base, &inter, "seam sweep restore from offset 30");
            assert_eq!((c_far, r_far), (0, 16));
        } else {
            assert!(calls <= 2 && reused >= 14, "offset {offset}: calls={calls} reused={reused}");
        }
    }
}

#[test]
fn interleaved_short_two_span_ui_status_bar_preserves_512_span_cache() {
    let inter = inter_font();
    let mono = plex_mono_font();
    let mut ds = DualShapers::warmed_inter(&inter);
    for _ in 0..8 {
        let _ = shape_with_options(&mut ds.warm, "warmup mono", &mono, 14.0, &[]);
    }

    let base = segmented_paragraph(520, CLEAN_SEGMENT_GAP);
    assert_eq!(ds.check_inter(&base, &inter, "hot 520-span cache prime"), (1, 512, 0));

    // Short 2-span UI status bar in same font/size, different size, and different font.
    let status_bar = format!("[009912] {CLEAN_SEGMENT_GAP}[009934] {CLEAN_SEGMENT_GAP}");
    assert_eq!(ds.check_inter(&status_bar, &inter, "same-font 2-span status bar"), (1, 2, 0));
    assert_eq!(
        ds.check(&status_bar, &inter, 11.0, &[], &[], "diff-size 2-span status bar"),
        (1, 2, 0)
    );
    let exp_mono = shape_with_options(&mut ds.reference, &status_bar, &mono, 14.0, &[]);
    let act_mono = shape_with_options(&mut ds.warm, &status_bar, &mono, 14.0, &[]);
    assert_shaped_bit_identical(&exp_mono, &act_mono, "interleaved mono status bar");

    // Short 2-span status bar sharing the exact last singleton span (`[000519]`) of the 520-span
    // paragraph must ALSO bypass via transient buffers rather than evicting the 512-span cache.
    let shared_tail_bar = format!("[009912] {CLEAN_SEGMENT_GAP}[000519] {CLEAN_SEGMENT_GAP}");
    assert_eq!(
        ds.check_inter(&shared_tail_bar, &inter, "shared-suffix 2-span status bar"),
        (1, 2, 0)
    );

    // Next edit on the 520-span paragraph must STILL reuse 511 of 512 spans.
    let edited = base.replacen("[000260]", "[000269]", 1);
    assert_eq!(
        ds.check_inter(&edited, &inter, "520-span edit after interleaved status bars"),
        (1, 1, 511),
        "interleaved short 2-span UI status bars must not evict the 512-span cache"
    );

    // Uncoalesced 16-span paragraph (> INLINE_DIRTY_SPANS): a short 2-span label sharing exact
    // span 0 (`[000000]`) must NOT evict the 16-span cache via prefix matching.
    let mut ds16 = DualShapers::warmed_inter(&inter);
    let para16 = segmented_paragraph(16, CLEAN_SEGMENT_GAP);
    assert_eq!(ds16.check_inter(&para16, &inter, "hot 16-span cache prime"), (1, 16, 0));
    let shared_head_bar = format!("[000000] {CLEAN_SEGMENT_GAP}[009934] {CLEAN_SEGMENT_GAP}");
    assert_eq!(
        ds16.check_inter(&shared_head_bar, &inter, "shared-span-0 2-span status bar"),
        (1, 2, 0)
    );
    let para16_edited = para16.replacen("[000008]", "[000089]", 1);
    assert_eq!(
        ds16.check_inter(&para16_edited, &inter, "16-span edit after shared-span-0 label"),
        (1, 1, 15),
        "short label sharing span 0 must not evict the hot 16-span cache"
    );
}

#[test]
fn guard_failure_during_incremental_reuse_rolls_back_and_recovers_cleanly() {
    let inter = inter_font();
    let mut ds = DualShapers::warmed_inter(&inter);

    // 1. Mid-paragraph guard failure with matching prefix AND suffix (`mid_new == 1, suffix > 0`).
    let base = segmented_paragraph(16, CLEAN_SEGMENT_GAP);
    assert_eq!(ds.check_inter(&base, &inter, "guard rollback base"), (1, 16, 0));

    let mut mid_fail = base.clone();
    let span8 = mid_fail.find("[000008]").expect("span 8 present");
    mid_fail.insert_str(span8, &"\n".repeat(24));
    let (hf, _, rf) = ds.check_inter(&mid_fail, &inter, "mid-paragraph guard failure");
    assert_eq!((hf, rf), (0, 0), "guard failure must roll back without crediting reuse");

    // Cache cleared on guard failure: rebuilds cleanly and next single-span edit reuses 15 spans.
    assert_eq!(ds.check_inter(&base, &inter, "recovery after mid guard failure"), (1, 16, 0));
    let edited = base.replacen("[000008]", "[000088]", 1);
    assert_eq!(ds.check_inter(&edited, &inter, "edit after guard recovery"), (1, 1, 15));

    // 1b. Suffix-free multi-span (`mid_new >= 2 && suffix == 0`) guard failure on the 2nd appended
    // span stages and verifies before mutating retained buffers, rolls back cleanly, and recovers.
    let mut tail_multi_fail = edited.clone();
    tail_multi_fail.push_str("[777777] ");
    tail_multi_fail.push_str(CLEAN_SEGMENT_GAP);
    tail_multi_fail.push_str(&"\n".repeat(24));
    tail_multi_fail.push_str("[888888] ");
    tail_multi_fail.push_str(CLEAN_SEGMENT_GAP);
    let (htf, _, rtf) = ds.check_inter(&tail_multi_fail, &inter, "suffix-free multi-span guard fail");
    assert_eq!((htf, rtf), (0, 0));
    assert_eq!(ds.check_inter(&base, &inter, "recovery after suffix-free multi-span fail"), (1, 16, 0));

    // 2. Late guard failure on 520-span coalesced paragraph clears retained state and recovers.
    let over_512 = segmented_paragraph(520, CLEAN_SEGMENT_GAP);
    assert_eq!(ds.check_inter(&over_512, &inter, "520-span before late guard failure"), (1, 512, 0));
    let mut coalesced_fail = over_512.clone();
    coalesced_fail.push_str(&"\n".repeat(24));
    coalesced_fail.push_str("[999999] ");
    coalesced_fail.push_str(CLEAN_SEGMENT_GAP);
    let (hcf, _, rcf) = ds.check_inter(&coalesced_fail, &inter, "520-span late guard failure");
    assert_eq!((hcf, rcf), (0, 0));

    assert_eq!(ds.check_inter(&over_512, &inter, "520-span rebuild after guard failure"), (1, 512, 0));
    let over_512_edited = over_512.replacen("[000260]", "[000269]", 1);
    assert_eq!(ds.check_inter(&over_512_edited, &inter, "520-span edit after recovery"), (1, 1, 511));
}

#[test]
fn font_size_feature_variation_and_toggle_invalidate_retained_cache() {
    let inter = inter_font();
    let inter_semi = FontInstance {
        font: FontData::new(Blob::new(Arc::new(DEFAULT_FONTS[2])), 0),
        synthesis: Synthesis::default(),
    };
    let kern_off = [parley::FontFeature::new(parley::setting::Tag::new(b"kern"), 0)];
    let wght_var = [parley::FontVariation::new(parley::setting::Tag::new(b"wght"), 600.0)];

    // 16 spans (~2.5 KiB >= ASCII_TABLE_WARMUP_BYTES) warms every new ShapePlan immediately.
    let sample = segmented_paragraph(16, CLEAN_SEGMENT_GAP);
    let mut ds = DualShapers::fresh();

    assert_eq!(ds.check(&sample, &inter, 14.0, &[], &[], "baseline"), (1, 16, 0));
    assert_eq!(ds.check(&sample, &inter, 14.0, &[], &[], "baseline repeat"), (1, 0, 16));

    // Size, font, feature, and variation changes must each invalidate the retained run.
    assert_eq!(ds.check(&sample, &inter, 18.0, &[], &[], "size 18.0"), (1, 16, 0));
    assert_eq!(ds.check(&sample, &inter, 18.0, &[], &[], "size 18.0 repeat"), (1, 0, 16));

    assert_eq!(ds.check(&sample, &inter_semi, 18.0, &[], &[], "Inter-SemiBold"), (1, 16, 0));
    assert_eq!(ds.check(&sample, &inter_semi, 18.0, &[], &[], "Inter-SemiBold repeat"), (1, 0, 16));

    assert_eq!(ds.check(&sample, &inter, 14.0, &kern_off, &[], "kern=0"), (1, 16, 0));
    assert_eq!(ds.check(&sample, &inter, 14.0, &kern_off, &[], "kern=0 repeat"), (1, 0, 16));

    assert_eq!(ds.check(&sample, &inter, 14.0, &[], &wght_var, "wght=600"), (1, 16, 0));
    assert_eq!(ds.check(&sample, &inter, 14.0, &[], &wght_var, "wght=600 repeat"), (1, 0, 16));

    // Disabling reuse clears retained state and keeps gauge accounting exact.
    ds.warm.set_ascii_segment_reuse_enabled(false);
    assert_eq!(ds.check(&sample, &inter, 14.0, &[], &wght_var, "reuse disabled"), (1, 16, 0));
    ds.warm.set_ascii_segment_reuse_enabled(true);
    assert_eq!(ds.check(&sample, &inter, 14.0, &[], &wght_var, "reuse re-enabled prime"), (1, 16, 0));
    assert_eq!(ds.check(&sample, &inter, 14.0, &[], &wght_var, "reuse re-enabled hit"), (1, 0, 16));
}

#[test]
fn quiet_shrink_text_system_lifecycle_secret_isolation_and_shaper_gauge() {
    let inter = inter_font();
    let mut warm = warm_inter_shaper(&inter);
    let mut reference = Shaper::default();
    reference.set_ascii_fast_path_enabled(false);

    // 1. 32 quiet runs shrink oversized scratch AND clear the retained 512-span cache.
    let over_512 = segmented_paragraph(520, CLEAN_SEGMENT_GAP);
    let _ = shape_with_options(&mut warm, &over_512, &inter, 14.0, &[]);
    let peak = warm.retained_bytes();
    for _ in 0..31 {
        let _ = shape_with_options(&mut warm, "quiet label", &inter, 14.0, &[]);
    }
    assert_eq!(warm.retained_bytes(), peak, "scratch must stay warm through 31 quiet runs");
    let _ = shape_with_options(&mut warm, "quiet label", &inter, 14.0, &[]);
    assert!(warm.retained_bytes() < peak, "32nd quiet run must shrink oversized scratch and cache");

    let calls_pre = warm.ascii_segmented_harf_calls();
    let reused_pre = warm.ascii_segmented_reused_spans();
    let shaped_after = shape_with_options(&mut warm, &over_512, &inter, 14.0, &[]);
    let expected = shape_with_options(&mut reference, &over_512, &inter, 14.0, &[]);
    assert_shaped_bit_identical(&expected, &shaped_after, "post-shrink rebuild");
    assert_eq!(warm.ascii_segmented_harf_calls() - calls_pre, 512);
    assert_eq!(warm.ascii_segmented_reused_spans() - reused_pre, 0);

    crate::layout::shaper_gauge::sync_shaper_gauge();
    drop(warm);
    crate::layout::shaper_gauge::sync_shaper_gauge();
    assert!(crate::layout::shaper_gauge::SHAPER_GAUGE.get() >= 0);

    // 2. End-to-end TextSystem: LayoutCxScratch reset, trim_unused(), rest(), Keep::Secret
    // isolation, and SHAPER_GAUGE non-underflow.
    let style = TextStyle::new(14.0, 400.0);
    let oversized = segmented_paragraph(120, CLEAN_SEGMENT_GAP);
    assert!(oversized.len() > crate::layout::cache::LAYOUT_CX_RESET_TEXT_BYTES);

    let mut ts = TextSystem::default();
    let mut fresh = TextSystem::default();
    let _ = ts.layout_rich(&oversized, &[], style, 1.0, Some(600.0));
    assert_ne!(ts.layout_cx_scratch, crate::layout::cache::LayoutCxScratch::Normal);
    ts.end_commit();
    for _ in 0..4 {
        let _ = ts.layout_rich("quiet frame", &[], style, 1.0, Some(400.0));
        ts.end_commit();
    }
    assert_eq!(ts.layout_cx_scratch, crate::layout::cache::LayoutCxScratch::Normal);

    let edited1 = oversized.replacen("[000060]", "[000069]", 1);
    assert_layout_metrics_bit_identical(
        &fresh.layout_rich(&edited1, &[], style, 1.0, Some(600.0)),
        &ts.layout_rich(&edited1, &[], style, 1.0, Some(600.0)),
        "post-LayoutCxScratch-reset edit",
    );

    ts.end_commit();
    ts.trim_unused();
    crate::layout::shaper_gauge::sync_shaper_gauge();
    assert!(crate::layout::shaper_gauge::SHAPER_GAUGE.get() >= 0);
    let edited2 = edited1.replacen("[000090]", "[000099]", 1);
    assert_layout_metrics_bit_identical(
        &fresh.layout_rich(&edited2, &[], style, 1.0, Some(600.0)),
        &ts.layout_rich(&edited2, &[], style, 1.0, Some(600.0)),
        "post-trim_unused edit",
    );

    let secret_para = segmented_paragraph(24, CLEAN_SEGMENT_GAP);
    let secret_input = crate::TextInput::plain(&secret_para, &[], style);
    let secret_got = ts.layout_input(
        &secret_input,
        1.0,
        Some(600.0),
        parley::Alignment::Start,
        crate::Keep::Secret,
    );
    assert_layout_metrics_bit_identical(
        &fresh.layout_rich(&secret_para, &[], style, 1.0, Some(600.0)),
        &secret_got,
        "Keep::Secret segmented layout",
    );
    crate::layout::shaper_gauge::sync_shaper_gauge();
    assert!(crate::layout::shaper_gauge::SHAPER_GAUGE.get() >= 0);

    let edited3 = edited2.replacen("[000010]", "[000019]", 1);
    assert_layout_metrics_bit_identical(
        &fresh.layout_rich(&edited3, &[], style, 1.0, Some(600.0)),
        &ts.layout_rich(&edited3, &[], style, 1.0, Some(600.0)),
        "post-Keep::Secret edit",
    );

    ts.rest();
    crate::layout::shaper_gauge::sync_shaper_gauge();
    assert!(crate::layout::shaper_gauge::SHAPER_GAUGE.get() >= 0);
    let edited4 = edited3.replacen("[000020]", "[000029]", 1);
    assert_layout_metrics_bit_identical(
        &fresh.layout_rich(&edited4, &[], style, 1.0, Some(600.0)),
        &ts.layout_rich(&edited4, &[], style, 1.0, Some(600.0)),
        "post-rest edit",
    );

    drop(ts);
    drop(fresh);
    crate::layout::shaper_gauge::sync_shaper_gauge();
    assert!(
        crate::layout::shaper_gauge::SHAPER_GAUGE.get() >= 0,
        "rune.text.shaper gauge must never underflow after dropping TextSystem"
    );
}