use super::*;

const MICRO_PARAGRAPH: &str = "Amber lantern orchard quiet harbor, copper meadow signal drift under a \
    steady coastal breeze. Pebble willow ember tide along the breakwater while the text shaper \
    measures clusters, resolves font fallback, breaks wrapped lines, and computes glyph runs \
    deterministically across desktop platforms. Juniper kestrel lumen and nimbus opal prism keep \
    line metrics stable during interactive resizing and caret navigation.";

fn printable_ascii_mask() -> u128 {
    ((1_u128 << 95) - 1) << 0x20
}

fn warm_inter_shaper(font: &FontInstance) -> Shaper {
    let mut warm = Shaper::default();
    for _ in 0..8 {
        let _ = shape_with_options(&mut warm, "warmup prose", font, 14.0, &[]);
    }
    assert_eq!(
        warm.ascii_table_hits(),
        1,
        "8th run builds Inter AsciiShapeTable"
    );
    warm
}

fn assert_inter_ascii_parity(
    reference: &mut Shaper,
    warm: &mut Shaper,
    font: &FontInstance,
    sample: &str,
    expect_hit: bool,
) {
    let expected = shape_with_options(reference, sample, font, 14.0, &[]);
    let hits_pre = warm.ascii_table_hits();
    let actual = shape_with_options(warm, sample, font, 14.0, &[]);
    assert_shaped_bit_identical(&expected, &actual, sample);
    assert_eq!(
        warm.ascii_table_hits(),
        hits_pre + usize::from(expect_hit),
        "{sample:?}"
    );
}

#[test]
fn inter_prose_hits_ascii_table_and_falls_back_on_combining_and_case_context() {
    let prefixed = format!("[000000] {MICRO_PARAGRAPH}");
    let inter = inter_font();
    let mut warm = warm_inter_shaper(&inter);

    let mut reference = Shaper::default();
    reference.set_ascii_fast_path_enabled(false);

    // Pure-ASCII prose and the `[000000] <prose>` benchmark paragraph hit AsciiShapeTable (0-ULP).
    for s in [
        MICRO_PARAGRAPH,
        prefixed.as_str(),
        "Juniper kestrel jumps over quiet islands; [a] hello-world, a: b.",
        "fi fl ffi",
        "AVATAR Wait To Yo Va We Te Tr Ta Wo Ly Pa",
    ] {
        assert_inter_ascii_parity(&mut reference, &mut warm, &inter, s, true);
    }

    // Verify `[000000]` inside the segmented run retains Inter's `calt` case-shifted brackets.
    let unshifted = shape_with_options(&mut reference, "[a]", &inter, 14.0, &[]);
    let segmented = shape_with_options(&mut warm, prefixed.as_str(), &inter, 14.0, &[]);
    let unshifted_open = (
        unshifted.shaped_clusters()[0].has_inline_glyph(),
        unshifted.shaped_clusters()[0].glyph_offset,
    );
    let shifted_open = (
        segmented.shaped_clusters()[0].has_inline_glyph(),
        segmented.shaped_clusters()[0].glyph_offset,
    );
    assert_ne!(
        shifted_open, unshifted_open,
        "[000000] prefix must keep Inter calt bracket shift while prose uses AsciiShapeTable"
    );

    // Combining marks after 'i'/'j' (ccmp Format2) and short calt snippets fall back (0-ULP).
    for s in [
        "i\u{0301}",
        "j\u{0301}",
        "quiet i\u{0301} harbor",
        "[A]",
        ":-)",
        "a->b",
        "a->b c",
        "Hello (A) world",
        "Hello [A] world",
        "AVATAR [000000] Wait",
    ] {
        assert_inter_ascii_parity(&mut reference, &mut warm, &inter, s, false);
    }

    // Cross-run ASCII boundary "A" | "(b)" triggers calt pre_context shift and matches HarfRust.
    let opts = || ShapeOptions {
        font_size: 14.0,
        language: None,
        features: &[],
        variations: &[],
    };
    let (mut analyzer, mut analysis) = (Analyzer::new(), Analysis::new());
    analyzer.analyze("A(b)", &AnalysisOptions::default(), &mut analysis);
    let (mut exp_b, mut act_b) = (ShapedText::new(), ShapedText::new());
    let b_items = || {
        [
            Item {
                char_end: 1,
                options: opts(),
            },
            Item {
                char_end: 4,
                options: opts(),
            },
        ]
    };
    reference.shape_text(
        "A(b)",
        &analysis,
        &[0, 1, 1, 1],
        b_items(),
        SingleFont(inter.clone()),
        &mut exp_b,
    );
    let boundary_hits_pre = warm.ascii_table_hits();
    warm.shape_text(
        "A(b)",
        &analysis,
        &[0, 1, 1, 1],
        b_items(),
        SingleFont(inter.clone()),
        &mut act_b,
    );
    assert_shaped_bit_identical(&exp_b, &act_b, "cross-run A|(b)");
    assert_eq!(
        warm.ascii_table_hits(),
        boundary_hits_pre + 1,
        "run 0 'A' hits AsciiShapeTable while run 1 '(b)' falls back on edge context"
    );

    // Opt-in FontSelector::select_ascii_run skips per-grapheme callbacks with bit-exact output.
    struct AsciiRunSelector {
        font: FontInstance,
        run_calls: usize,
        char_calls: usize,
    }
    impl FontSelector for &mut AsciiRunSelector {
        fn select_font(
            &mut self,
            _: &Segment,
            _: &ShapeOptions<'_>,
            _: &mut CharCluster,
        ) -> Option<FontInstanceRef<'_>> {
            self.char_calls += 1;
            Some(self.font.as_ref())
        }
        fn select_ascii_run(
            &mut self,
            _: &Segment,
            _: &ShapeOptions<'_>,
            styles: &[u16],
            _: u128,
        ) -> Option<FontInstanceRef<'_>> {
            self.run_calls += 1;
            let first = *styles.first()?;
            styles
                .iter()
                .all(|&s| s == first)
                .then_some(self.font.as_ref())
        }
    }
    analyzer.analyze(MICRO_PARAGRAPH, &AnalysisOptions::default(), &mut analysis);
    let mut fast_sel = AsciiRunSelector {
        font: inter.clone(),
        run_calls: 0,
        char_calls: 0,
    };
    let mut fast_shaped = ShapedText::new();
    let hits_pre = warm.ascii_table_hits();
    warm.shape_text(
        MICRO_PARAGRAPH,
        &analysis,
        &vec![0_u16; MICRO_PARAGRAPH.len()],
        [Item {
            char_end: MICRO_PARAGRAPH.len() as u32,
            options: opts(),
        }],
        &mut fast_sel,
        &mut fast_shaped,
    );
    assert_shaped_bit_identical(
        &shape_with_options(&mut reference, MICRO_PARAGRAPH, &inter, 14.0, &[]),
        &fast_shaped,
        "select_ascii_run",
    );
    assert_eq!(
        (fast_sel.run_calls, fast_sel.char_calls),
        (1, 0),
        "single ascii run callback"
    );
    assert_eq!(
        warm.ascii_table_hits(),
        hits_pre + 1,
        "select_ascii_run hits AsciiShapeTable"
    );
}

#[test]
fn segmented_ascii_fallback_matches_harfrust_across_multi_seam_and_adversarial_contexts() {
    let inter = inter_font();
    let inter_semi = FontInstance {
        font: FontData::new(Blob::new(Arc::new(DEFAULT_FONTS[2])), 0),
        synthesis: Synthesis::default(),
    };
    let mono = plex_mono_font();

    let prefixed = format!("[000000] {MICRO_PARAGRAPH}");
    let segmented_samples: [&str; 5] = [
        // Leading dirty span + long clean prose (right boundary guard + dirty->clean seam).
        prefixed.as_str(),
        // Clean prefix + dirty middle + clean suffix (both left/right guards + both seams).
        "AVATAR Wait To Yo Va We Te Tr Ta [000000] Amber lantern orchard quiet harbor,          copper meadow signal drift",
        // Two disjoint dirty spans separated by clean prose.
        "[000000] Amber lantern orchard quiet harbor, copper meadow [111111]          Pebble willow ember tide along the breakwater",
        // Arrow ligature span followed by long prose.
        "a->b Amber lantern orchard quiet harbor, copper meadow signal drift under a          steady coastal breeze",
        // Parenthesized uppercase followed by long prose.
        "Hello (A) world and Amber lantern orchard quiet harbor, copper meadow signal          drift under a steady coastal breeze",
    ];

    // Adversarial 6-glyph backtrack cascade (`[000] ]`) and multi-line segmented prose with
    // embedded LF/CRLF newlines must stay 0-ULP bit-identical across every font and size.
    let extra_exact_samples = [
        "[000] ] Amber lantern orchard quiet harbor, copper meadow signal drift          under a steady coastal breeze",
        "[000000] Amber lantern orchard quiet harbor\nPebble willow ember tide\r\n         along the breakwater while the text shaper measures clusters",
    ];

    for (font_name, font) in [
        ("Inter-Regular", &inter),
        ("Inter-SemiBold", &inter_semi),
        ("IBMPlexMono", &mono),
    ] {
        let mut warm = Shaper::default();
        for _ in 0..8 {
            let _ = shape_with_options(&mut warm, "warmup prose", font, 14.0, &[]);
        }
        assert_eq!(
            warm.ascii_table_hits(),
            1,
            "{font_name}: 8th run warms table"
        );

        let mut reference = Shaper::default();
        reference.set_ascii_fast_path_enabled(false);

        for size in [11.0_f32, 14.0, 24.5] {
            for sample in segmented_samples {
                let expected = shape_with_options(&mut reference, sample, font, size, &[]);
                let hits_pre = warm.ascii_table_hits();
                let actual = shape_with_options(&mut warm, sample, font, size, &[]);
                assert_shaped_bit_identical(
                    &expected,
                    &actual,
                    &format!("{font_name}@{size} {sample:?}"),
                );
                assert_eq!(
                    warm.ascii_table_hits(),
                    hits_pre + 1,
                    "{font_name}@{size}: segmented prose sample must hit AsciiShapeTable: {sample:?}"
                );
            }

            for sample in extra_exact_samples {
                let expected_extra = shape_with_options(&mut reference, sample, font, size, &[]);
                let actual_extra = shape_with_options(&mut warm, sample, font, size, &[]);
                assert_shaped_bit_identical(
                    &expected_extra,
                    &actual_extra,
                    &format!("{font_name}@{size} {sample:?}"),
                );
            }
        }
        assert_eq!(reference.ascii_table_hits(), 0);
    }
}

#[test]
fn ascii_font_hint_skips_per_grapheme_select_font_and_respects_coverage_and_styles() {
    struct CountingSelector {
        primary: FontInstance,
        fallback: FontInstance,
        calls: usize,
    }
    impl FontSelector for &mut CountingSelector {
        fn select_font(
            &mut self,
            _: &Segment,
            _: &ShapeOptions<'_>,
            cluster: &mut CharCluster,
        ) -> Option<FontInstanceRef<'_>> {
            self.calls += 1;
            if cluster.chars()[0].ch == '!' || cluster.style_index() != 0 {
                Some(self.fallback.as_ref())
            } else {
                Some(self.primary.as_ref())
            }
        }
    }

    let inter = inter_font();
    let mono = plex_mono_font();
    let mut warm = warm_inter_shaper(&inter);
    let mut reference = Shaper::default();
    reference.set_ascii_fast_path_enabled(false);

    let prefixed = format!("[000000] {MICRO_PARAGRAPH}");
    let mut analyzer = Analyzer::new();
    let mut analysis = Analysis::new();
    analyzer.analyze(&prefixed, &AnalysisOptions::default(), &mut analysis);
    let styles = vec![0_u16; prefixed.len()];
    let opts = || ShapeOptions {
        font_size: 14.0,
        language: None,
        features: &[],
        variations: &[],
    };

    // 1. Uniform style + full ASCII coverage: hint resolves in 1 check with 0 select_font calls.
    let mut sel = CountingSelector {
        primary: inter.clone(),
        fallback: mono.clone(),
        calls: 0,
    };
    let mut actual = ShapedText::new();
    let hits_pre = warm.ascii_table_hits();
    Shaper::with_ascii_font_hint(&inter, printable_ascii_mask(), || {
        warm.shape_text(
            &prefixed,
            &analysis,
            &styles,
            [Item {
                char_end: prefixed.len() as u32,
                options: opts(),
            }],
            &mut sel,
            &mut actual,
        );
    });
    assert_eq!(
        sel.calls, 0,
        "verified hint must skip all 422 select_font calls"
    );
    assert_eq!(
        warm.ascii_table_hits(),
        hits_pre + 1,
        "hinted segmented paragraph must hit AsciiShapeTable"
    );
    let expected = shape_with_options(&mut reference, &prefixed, &inter, 14.0, &[]);
    assert_shaped_bit_identical(&expected, &actual, "with_ascii_font_hint prefixed");

    // 2. Missing coverage bit forces fallback to per-grapheme select_font.
    let fb_text = "!A";
    analyzer.analyze(fb_text, &AnalysisOptions::default(), &mut analysis);
    let mut sel_fb = CountingSelector {
        primary: inter.clone(),
        fallback: mono.clone(),
        calls: 0,
    };
    let mut shaped_fb = ShapedText::new();
    let mask_no_bang = printable_ascii_mask() & !(1_u128 << b'!');
    Shaper::with_ascii_font_hint(&inter, mask_no_bang, || {
        warm.shape_text(
            fb_text,
            &analysis,
            &[0, 0],
            [Item {
                char_end: 2,
                options: opts(),
            }],
            &mut sel_fb,
            &mut shaped_fb,
        );
    });
    assert_eq!(
        sel_fb.calls, 2,
        "uncovered ASCII byte must fall back to select_font"
    );
    assert_eq!(shaped_fb.runs().len(), 2);
    assert_eq!(shaped_fb.fonts()[shaped_fb.runs()[0].font_index], mono);
    assert_eq!(shaped_fb.fonts()[shaped_fb.runs()[1].font_index], inter);

    // 3. Non-uniform style_index mid-segment forces fallback to per-grapheme select_font.
    let mixed = "Hello world code";
    analyzer.analyze(mixed, &AnalysisOptions::default(), &mut analysis);
    let mut mixed_styles = vec![0_u16; mixed.len()];
    mixed_styles[12..].fill(1);
    let mut sel_style = CountingSelector {
        primary: inter.clone(),
        fallback: mono.clone(),
        calls: 0,
    };
    let mut shaped_style = ShapedText::new();
    Shaper::with_ascii_font_hint(&inter, printable_ascii_mask(), || {
        warm.shape_text(
            mixed,
            &analysis,
            &mixed_styles,
            [Item {
                char_end: mixed.len() as u32,
                options: opts(),
            }],
            &mut sel_style,
            &mut shaped_style,
        );
    });
    assert_eq!(sel_style.calls, mixed.len());
    assert_eq!(shaped_style.runs().len(), 2);
    assert_eq!(
        shaped_style.fonts()[shaped_style.runs()[0].font_index],
        inter
    );
    assert_eq!(
        shaped_style.fonts()[shaped_style.runs()[1].font_index],
        mono
    );

    // 4. End-to-end TextSystem cold plain-ASCII layout matches bit-for-bit before vs after
    // warming past 8 runs (Cold HarfRust vs warmed segmented AsciiShapeTable + ascii_font_hint).
    let style = TextStyle::new(14.0, 400.0);
    let mut ts_cold = TextSystem::default();
    let cold_layout = ts_cold.layout_rich(&prefixed, &[], style, 1.0, Some(360.0));
    let mut ts_warm = TextSystem::default();
    for i in 1..=10 {
        let sample = format!("[{i:06}] {MICRO_PARAGRAPH}");
        let _ = ts_warm.layout_rich(&sample, &[], style, 1.0, Some(360.0));
    }
    let warm_layout = ts_warm.layout_rich(&prefixed, &[], style, 1.0, Some(360.0));
    assert!(warm_layout.lines().count() >= 4);
    assert_eq!(warm_layout.lines().count(), cold_layout.lines().count());
    assert_eq!(warm_layout.width().to_bits(), cold_layout.width().to_bits());
    assert_eq!(
        warm_layout.height().to_bits(),
        cold_layout.height().to_bits()
    );
    assert!(!ts_warm.has_unresolved_fallback);
}

const CLEAN_SEGMENT_GAP: &str = "Amber lantern orchard quiet harbor, copper meadow signal drift \
    under a steady coastal breeze. Pebble willow ember tide along the breakwater ";

fn segmented_paragraph(spans: usize, gap: &str) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(spans * (9 + gap.len()));
    for i in 0..spans {
        write!(&mut out, "[{i:06}] {gap}").expect("writing to String cannot fail");
    }
    out
}

#[test]
fn segmented_ascii_scales_past_eight_dirty_spans_with_zero_ulp_parity() {
    let inter = inter_font();
    let mut warm = warm_inter_shaper(&inter);
    let mut reference = Shaper::default();
    reference.set_ascii_fast_path_enabled(false);

    for spans in [9_usize, 32, 128, 420] {
        let sample = segmented_paragraph(spans, CLEAN_SEGMENT_GAP);
        assert_inter_ascii_parity(&mut reference, &mut warm, &inter, &sample, true);
    }

    // Multi-span paragraph with embedded LF/CRLF newlines inside clean intervals must preserve
    // exact `grapheme_start` and newline `glyph_offset` parity across interior seams.
    let newline_gap = "Amber lantern orchard quiet harbor\nPebble willow ember tide\r\n\
        copper meadow signal drift under a steady coastal breeze along the breakwater ";
    let multiline = segmented_paragraph(12, newline_gap);
    assert_inter_ascii_parity(&mut reference, &mut warm, &inter, &multiline, true);

    // Confirm overflow dirty span #9 (0-based index 8) retains Inter's `calt` bracket shift.
    let nine = segmented_paragraph(9, CLEAN_SEGMENT_GAP);
    let unshifted = shape_with_options(&mut reference, "[a]", &inter, 14.0, &[]);
    let shaped_nine = shape_with_options(&mut warm, &nine, &inter, 14.0, &[]);
    let ninth_bracket = nine.rfind('[').expect("9th bracket span present");
    assert_ne!(
        (
            shaped_nine.shaped_clusters()[ninth_bracket].has_inline_glyph(),
            shaped_nine.shaped_clusters()[ninth_bracket].glyph_offset,
        ),
        (
            unshifted.shaped_clusters()[0].has_inline_glyph(),
            unshifted.shaped_clusters()[0].glyph_offset,
        ),
        "9th contextual span must keep Inter calt bracket shift in overflow plan"
    );
}

#[test]
fn segmented_ascii_coalesces_above_512_spans_with_zero_ulp_parity_across_fonts_and_features() {
    let inter = inter_font();
    let inter_semi = FontInstance {
        font: FontData::new(Blob::new(Arc::new(DEFAULT_FONTS[2])), 0),
        synthesis: Synthesis::default(),
    };
    let mono = plex_mono_font();

    let kern_off = [parley::FontFeature::new(
        parley::setting::Tag::new(b"kern"),
        0,
    )];
    let tnum_zero = [
        parley::FontFeature::new(parley::setting::Tag::new(b"tnum"), 1),
        parley::FontFeature::new(parley::setting::Tag::new(b"zero"), 1),
    ];
    let feature_sets: [(&str, &[parley::FontFeature]); 3] = [
        ("default", &[]),
        ("kern=0", &kern_off),
        ("tnum+zero", &tnum_zero),
    ];

    // 520 disjoint contextual spans across ~82 KiB of sparse prose exceed MAX_DIRTY_SPANS (512)
    // but stay within raw_max_spans and <= 50% dirty bytes after coalescing to <= 512 spans.
    let over_512 = segmented_paragraph(520, CLEAN_SEGMENT_GAP);

    for (font_name, font) in [
        ("Inter-Regular", &inter),
        ("Inter-SemiBold", &inter_semi),
        ("IBMPlexMono", &mono),
    ] {
        for (feat_name, feats) in feature_sets {
            let mut warm = Shaper::default();
            for _ in 0..8 {
                let _ = shape_with_options(&mut warm, "warmup prose", font, 14.0, feats);
            }
            assert_eq!(
                warm.ascii_table_hits(),
                1,
                "{font_name}/{feat_name}: 8th run warms AsciiShapeTable"
            );

            let mut reference = Shaper::default();
            reference.set_ascii_fast_path_enabled(false);

            let expected = shape_with_options(&mut reference, &over_512, font, 14.0, feats);
            let hits_pre = warm.ascii_table_hits();
            let actual = shape_with_options(&mut warm, &over_512, font, 14.0, feats);
            assert_shaped_bit_identical(
                &expected,
                &actual,
                &format!("{font_name}/{feat_name}: 520-span coalesced paragraph"),
            );
            assert_eq!(
                warm.ascii_table_hits(),
                hits_pre + 1,
                "{font_name}/{feat_name}: 520-span sparse prose must coalesce and hit AsciiShapeTable"
            );

            // Verify Inter's final 520th bracket span keeps its calt bracket shift after coalescing.
            if font_name == "Inter-Regular" && feat_name == "default" {
                let unshifted = shape_with_options(&mut reference, "[a]", font, 14.0, feats);
                let last_bracket = over_512.rfind('[').expect("520th bracket span present");
                assert_ne!(
                    (
                        actual.shaped_clusters()[last_bracket].has_inline_glyph(),
                        actual.shaped_clusters()[last_bracket].glyph_offset,
                    ),
                    (
                        unshifted.shaped_clusters()[0].has_inline_glyph(),
                        unshifted.shaped_clusters()[0].glyph_offset,
                    ),
                    "520th contextual span must keep Inter calt bracket shift after coalescing"
                );
            }
        }
    }
}

#[test]
fn segmented_ascii_bails_out_above_raw_span_cap_or_post_merge_dirty_budget() {
    let inter = inter_font();
    let mut warm = warm_inter_shaper(&inter);
    let mut reference = Shaper::default();
    reference.set_ascii_fast_path_enabled(false);

    // 1. > raw_max_spans: 1,600 disjoint contextual spans in ~64 KiB exceed raw_max_spans (~1,025)
    // and bail out cleanly to full-run HarfRust (0-ULP).
    let raw_cap_unit = "-> amber lantern orchard quiet harbor ok ";
    assert_eq!(raw_cap_unit.len(), 41);
    let over_raw_cap = raw_cap_unit.repeat(1_600);
    assert!(over_raw_cap.len() >= 64 * 1024);
    assert_inter_ascii_parity(&mut reference, &mut warm, &inter, &over_raw_cap, false);

    // 2. > 50% post-merge dirty bailout: 1,100 disjoint spans in ~73 KiB stay under raw_max_spans
    // (1,168) and <= 50% raw dirty bytes, but coalescing down to 512 spans pushes merged_dirty > n / 2.
    let post_merge_unit = "-> amber lantern orchard quiet harbor copper meadow signal drift ok ";
    assert_eq!(post_merge_unit.len(), 68);
    let post_merge_dense = post_merge_unit.repeat(1_100);
    assert_inter_ascii_parity(&mut reference, &mut warm, &inter, &post_merge_dense, false);

    // 3. Above 8 spans, >50% raw dirty bytes (12 disjoint 60-byte trigger blocks separated by
    // 53-byte clean gaps > 2 * MAX_SEGMENT_PAD) bails out cleanly even though len <= raw_max_spans.
    let dense_block = "[0]".repeat(20);
    let dense_gap = " amber lantern orchard quiet harbor copper meadow ok ";
    let mut dense = String::with_capacity(12 * (dense_block.len() + dense_gap.len()));
    for _ in 0..12 {
        dense.push_str(&dense_block);
        dense.push_str(dense_gap);
    }
    assert_inter_ascii_parity(&mut reference, &mut warm, &inter, &dense, false);
}

#[test]
fn segmented_ascii_late_guard_failure_rolls_back_cleanly_without_partial_state() {
    let inter = inter_font();
    let mut warm = warm_inter_shaper(&inter);
    let mut reference = Shaper::default();
    reference.set_ascii_fast_path_enabled(false);

    // First 10 spans pass boundary guards and populate dirty scratch; span #11 is preceded by
    // 24 newlines so its left guard deterministically hits `b < 0x20` regardless of `segment_pad`.
    let mut late_fail = segmented_paragraph(10, CLEAN_SEGMENT_GAP);
    late_fail.push_str(&"\n".repeat(24));
    late_fail.push_str("[999999] ");
    late_fail.push_str(CLEAN_SEGMENT_GAP);
    assert_inter_ascii_parity(&mut reference, &mut warm, &inter, &late_fail, false);

    // Subsequent segmented run on the same shaper must clear stale scratch and hit cleanly.
    let recovery = segmented_paragraph(10, CLEAN_SEGMENT_GAP);
    assert_inter_ascii_parity(&mut reference, &mut warm, &inter, &recovery, true);

    // > 512-span coalesced run with a late guard failure on span #521 rolls back cleanly,
    // shrinks oversized segmented scratch before full-run shaping, and recovers cleanly.
    let mut coalesced_late_fail = segmented_paragraph(520, CLEAN_SEGMENT_GAP);
    coalesced_late_fail.push_str(&"\n".repeat(24));
    coalesced_late_fail.push_str("[999999] ");
    coalesced_late_fail.push_str(CLEAN_SEGMENT_GAP);
    assert_inter_ascii_parity(&mut reference, &mut warm, &inter, &coalesced_late_fail, false);

    let coalesced_recovery = segmented_paragraph(520, CLEAN_SEGMENT_GAP);
    assert_inter_ascii_parity(&mut reference, &mut warm, &inter, &coalesced_recovery, true);
}

#[test]
fn segmented_ascii_oversized_scratch_shrinks_after_32_quiet_runs_and_updates_gauge() {
    let inter = inter_font();
    let mut warm = warm_inter_shaper(&inter);
    let mut reference = Shaper::default();
    reference.set_ascii_fast_path_enabled(false);

    // A 520-span coalesced run grows seg_glyph_infos/seg_glyph_positions well past 4,096 entries.
    let retained_before = warm.retained_bytes();
    let over_512 = segmented_paragraph(520, CLEAN_SEGMENT_GAP);
    assert_inter_ascii_parity(&mut reference, &mut warm, &inter, &over_512, true);
    let retained_peak = warm.retained_bytes();
    assert!(
        retained_peak > retained_before,
        "520-span coalesced run must grow segmented scratch ({retained_peak} > {retained_before})"
    );

    // 16 quiet runs followed by another oversized coalesced run must reset the quiet counter.
    for _ in 0..16 {
        let _ = shape_with_options(&mut warm, "quiet prose run", &inter, 14.0, &[]);
    }
    assert_eq!(
        warm.retained_bytes(),
        retained_peak,
        "oversized segmented scratch must stay warm before 32 quiet runs"
    );
    assert_inter_ascii_parity(&mut reference, &mut warm, &inter, &over_512, true);

    // 31 short calls -> 1 clean >4,096-char ASCII call -> 1 short call must reset the quiet
    // counter on the large non-segmented call and NOT shrink until 32 truly consecutive short calls.
    for _ in 0..31 {
        let _ = shape_with_options(&mut warm, "quiet prose run", &inter, 14.0, &[]);
    }
    assert_eq!(
        warm.retained_bytes(),
        retained_peak,
        "oversized segmented scratch must stay warm through 31 quiet runs"
    );
    let large_clean = CLEAN_SEGMENT_GAP.repeat(36);
    assert!(large_clean.len() >= 5_000);
    assert_inter_ascii_parity(&mut reference, &mut warm, &inter, &large_clean, true);
    assert_eq!(
        warm.retained_bytes(),
        retained_peak,
        "5,000-char clean ASCII call must reset quiet streak without shrinking scratch"
    );
    let _ = shape_with_options(&mut warm, "quiet prose run", &inter, 14.0, &[]);
    assert_eq!(
        warm.retained_bytes(),
        retained_peak,
        "1 short call after a 5,000-char clean ASCII call must not shrink scratch"
    );

    // 30 more consecutive <= 4,096-char calls reach 31 total; the 32nd shrinks scratch back down.
    for _ in 0..30 {
        let _ = shape_with_options(&mut warm, "quiet prose run", &inter, 14.0, &[]);
    }
    assert_eq!(
        warm.retained_bytes(),
        retained_peak,
        "oversized segmented scratch must stay warm through 31 consecutive quiet runs"
    );

    let _ = shape_with_options(&mut warm, "quiet prose run", &inter, 14.0, &[]);
    let retained_after = warm.retained_bytes();
    assert!(
        retained_after < retained_peak,
        "32nd consecutive quiet run must shrink oversized segmented scratch ({retained_after} < {retained_peak})"
    );
    assert!(
        Shaper::total_retained_bytes() >= retained_after,
        "global shaper total must include updated retained_bytes after shrink"
    );

    // Verify SHAPER_GAUGE reflects the live shaper cleanly without underflow.
    crate::layout::shaper_gauge::sync_shaper_gauge();
    if procwatch::gauges_enabled() {
        assert!(
            crate::layout::shaper_gauge::SHAPER_GAUGE.get() > 0,
            "rune.text.shaper gauge must reflect live shaper bytes after shrink"
        );
    }
    drop(warm);
    crate::layout::shaper_gauge::sync_shaper_gauge();
    assert!(
        crate::layout::shaper_gauge::SHAPER_GAUGE.get() >= 0,
        "rune.text.shaper gauge must never underflow"
    );
}

#[test]
fn segmented_ascii_hundred_kib_run_keeps_scratch_under_64kib_and_updates_shaper_gauge() {
    let inter = inter_font();
    let mut warm = warm_inter_shaper(&inter);
    let mut reference = Shaper::default();
    reference.set_ascii_fast_path_enabled(false);

    // 12 disjoint contextual spans across >100 KiB of plain ASCII prose.
    let huge_gap = CLEAN_SEGMENT_GAP.repeat(61);
    let hundred_kib = segmented_paragraph(12, &huge_gap);
    assert!(
        hundred_kib.len() >= 100 * 1024,
        "test paragraph must be at least 100 KiB"
    );

    let retained_before = warm.retained_bytes();
    let hits_pre = warm.ascii_table_hits();
    let expected = shape_with_options(&mut reference, &hundred_kib, &inter, 14.0, &[]);
    let actual = shape_with_options(&mut warm, &hundred_kib, &inter, 14.0, &[]);
    assert_shaped_bit_identical(&expected, &actual, "100 KiB segmented paragraph");
    assert_eq!(
        warm.ascii_table_hits(),
        hits_pre + 1,
        "100 KiB 12-span paragraph must use segmented AsciiShapeTable"
    );

    let retained_after = warm.retained_bytes();
    let scratch_delta = retained_after.saturating_sub(retained_before);
    assert!(
        scratch_delta > 0,
        "dirty scratch allocations including seg_span_glyphs must be reflected in retained_bytes"
    );
    assert!(
        scratch_delta < 64 * 1024,
        "100 KiB segmented shaping scratch delta ({scratch_delta} B) must stay under 64 KiB"
    );
    assert!(
        Shaper::total_retained_bytes() >= retained_after,
        "global shaper total must include updated retained_bytes"
    );

    // Verify TextSystem updates SHAPER_GAUGE cleanly across shaping and rest().
    let mut ts = TextSystem::default();
    let _ = ts.layout_rich(&hundred_kib, &[], TextStyle::new(14.0, 400.0), 1.0, Some(640.0));
    crate::layout::shaper_gauge::sync_shaper_gauge();
    if procwatch::gauges_enabled() {
        assert!(
            crate::layout::shaper_gauge::SHAPER_GAUGE.get() > 0,
            "rune.text.shaper gauge must reflect live shaper memory"
        );
    }
    ts.rest();
    drop(ts);
    crate::layout::shaper_gauge::sync_shaper_gauge();
    assert!(
        crate::layout::shaper_gauge::SHAPER_GAUGE.get() >= 0,
        "rune.text.shaper gauge must never underflow"
    );
}

#[test]
fn large_ascii_run_warms_immediately_on_first_edit_and_survives_layout_cx_reset() {
    let inter = inter_font();
    let mut reference = Shaper::default();
    reference.set_ascii_fast_path_enabled(false);

    // 1. Short (< 2 KiB) UI labels keep 8-run warmup without building AsciiShapeTable early.
    let mut short_shaper = Shaper::default();
    for _ in 0..7 {
        let _ = shape_with_options(&mut short_shaper, "Short UI label", &inter, 14.0, &[]);
    }
    assert_eq!(
        short_shaper.ascii_table_hits(),
        0,
        "short runs under 2 KiB must remain Cold before the 8th run"
    );

    // 2. First >= 2 KiB segmented paragraph warms immediately and hits on run #1 (0-ULP).
    let two_kib_segmented = segmented_paragraph(16, CLEAN_SEGMENT_GAP);
    assert!(two_kib_segmented.len() >= 2_048);
    let mut first_edit = Shaper::default();
    assert_inter_ascii_parity(
        &mut reference,
        &mut first_edit,
        &inter,
        &two_kib_segmented,
        true,
    );
    assert_eq!(
        first_edit.ascii_table_hits(),
        1,
        "first >= 2 KiB run must warm and hit AsciiShapeTable immediately"
    );

    // 3. A Cold(2) plan also warms immediately once a >= 2 KiB plain-ASCII run arrives.
    let two_kib_clean = CLEAN_SEGMENT_GAP.repeat(16);
    assert!(two_kib_clean.len() >= 2_048);
    let mut cold_then_large = Shaper::default();
    for _ in 0..2 {
        let _ = shape_with_options(&mut cold_then_large, "cold label", &inter, 14.0, &[]);
    }
    assert_eq!(cold_then_large.ascii_table_hits(), 0);
    assert_inter_ascii_parity(
        &mut reference,
        &mut cold_then_large,
        &inter,
        &two_kib_clean,
        true,
    );

    // 4. Post-ResetLayoutCx resilience: after >16 KiB oversized reset, the very next edit
    // re-warms immediately on the fresh LayoutContext with bit-identical layout metrics.
    let style = TextStyle::new(14.0, 400.0);
    let oversized = segmented_paragraph(120, CLEAN_SEGMENT_GAP);
    assert!(oversized.len() > crate::layout::cache::LAYOUT_CX_RESET_TEXT_BYTES);

    let _ = crate::layout::cache::take_layout_cx_resets();
    let mut ts = TextSystem::default();
    let _ = ts.layout_rich(&oversized, &[], style, 1.0, Some(600.0));
    ts.end_commit();
    for _ in 0..4 {
        let _ = ts.layout_rich("quiet frame", &[], style, 1.0, Some(400.0));
        ts.end_commit();
    }
    assert_eq!(
        crate::layout::cache::take_layout_cx_resets(),
        1,
        "4 quiet commits after >16 KiB shape must trigger ResetLayoutCx"
    );

    let edited = format!("{oversized}!");
    let post_reset = ts.layout_rich(&edited, &[], style, 1.0, Some(600.0));
    let mut fresh_ref = TextSystem::default();
    let expected_layout = fresh_ref.layout_rich(&edited, &[], style, 1.0, Some(600.0));
    assert_eq!(post_reset.lines().count(), expected_layout.lines().count());
    assert_eq!(
        post_reset.width().to_bits(),
        expected_layout.width().to_bits()
    );
    assert_eq!(
        post_reset.height().to_bits(),
        expected_layout.height().to_bits()
    );
    assert!(!ts.has_unresolved_fallback);
}

#[path = "shaper_ascii_reuse_tests.rs"]
mod reuse;
