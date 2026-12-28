use super::*;

fn mask_with_glyph_atlas() -> [bool; variant::PINNED_SLOTS] {
    let mut mask = [false; variant::PINNED_SLOTS];
    mask[variant::PINNED_SLOT_RECT] = true;
    mask[variant::PINNED_SLOT_SHADOW] = true;
    mask[variant::PINNED_SLOT_GLYPH] = true;
    mask[variant::PINNED_SLOT_IMAGE] = true;
    mask[variant::PINNED_SLOT_IMAGE_FAST] = true;
    mask[variant::PINNED_SLOT_GLYPH_ATLAS] = true;
    mask[variant::PINNED_SLOT_RECT_FAST] = true;
    mask[variant::PINNED_SLOT_RECT_OPAQUE] = true;
    mask
}

fn collect(
    kinds: &[RunKind],
    pinned: [bool; variant::PINNED_SLOTS],
    policy: SpanRunPolicy,
) -> (bool, Vec<(std::ops::Range<u32>, RunPipeline)>) {
    let span = 0..kinds.len() as u32;
    let mut out = Vec::new();
    let split = emit_span_draws(kinds, span.clone(), Some(pinned), false, false, policy, |r, p| {
        out.push((r, p));
    });
    assert_eq!(out.first().map(|(r, _)| r.start), Some(span.start));
    assert_eq!(out.last().map(|(r, _)| r.end), Some(span.end));
    for pair in out.windows(2) {
        assert_eq!(pair[0].0.end, pair[1].0.start);
        assert!(!pair[0].0.is_empty() && !pair[1].0.is_empty());
    }
    (split, out)
}

#[test]
fn span_run_policy_selects_vulkan_wide_only_for_vulkan() {
    assert_eq!(SpanRunPolicy::default(), SpanRunPolicy::Standard);
    assert_eq!(
        SpanRunPolicy::for_backend(rune_gpu::Backend::Vulkan),
        SpanRunPolicy::VulkanWide
    );
    for backend in [
        rune_gpu::Backend::Dx12,
        rune_gpu::Backend::Metal,
        rune_gpu::Backend::Gl,
        rune_gpu::Backend::BrowserWebGpu,
        rune_gpu::Backend::Noop,
    ] {
        assert_eq!(
            SpanRunPolicy::for_backend(backend),
            SpanRunPolicy::Standard,
            "backend {backend:?} must use SpanRunPolicy::Standard"
        );
    }
}

#[test]
fn standard_policy_enforces_max_runs_and_min_run_even_with_glyph_atlas_pinned() {
    let mask = mask_with_glyph_atlas();

    // 1. 30 floating chips ([Rect, AtlasGlyph*3] * 30 = 60 runs <= MAX_RUNS, 120 instances):
    //    average 2 instances/run satisfies VulkanWide (MIN_VULKAN_RUN = 2) but fails
    //    Standard (MIN_RUN = 8 -> 60 * 8 = 480 > 120), even with PINNED_SLOT_GLYPH_ATLAS ready.
    let mut chips = Vec::new();
    for _ in 0..30 {
        chips.push(RunKind::Rect);
        chips.extend(std::iter::repeat_n(RunKind::AtlasGlyph, 3));
    }
    let chips_span = 0..chips.len() as u32;
    assert!(!few_pipeline_runs(&chips, chips_span.clone(), mask, false, SpanRunPolicy::Standard));
    assert!(few_pipeline_runs(&chips, chips_span, mask, false, SpanRunPolicy::VulkanWide));
    let (std_chips_split, std_chips_draws) = collect(&chips, mask, SpanRunPolicy::Standard);
    assert!(!std_chips_split);
    assert_eq!(std_chips_draws, vec![(0..chips.len() as u32, RunPipeline::General)]);
    let (vk_chips_split, vk_chips_draws) = collect(&chips, mask, SpanRunPolicy::VulkanWide);
    assert!(vk_chips_split);
    assert_eq!(vk_chips_draws.len(), 60);

    // 2. HybridTier::Full with 32 short 3-glyph labels + large card + dense tiny tail:
    //    Standard enforces MIN_RUN (8) so 3-glyph runs are NOT promoted onto PinnedGlyphAtlas,
    //    whereas VulkanWide enforces MIN_VULKAN_RUN (2) and promotes all 32 3-glyph runs
    //    (1 + 31*2 + 1 + 1 = 65 draws > MAX_RUNS).
    let mut hybrid_short = vec![RunKind::RectLarge];
    for _ in 0..32 {
        hybrid_short.extend(std::iter::repeat_n(RunKind::AtlasGlyph, 3));
        hybrid_short.push(RunKind::Rect);
    }
    for _ in 0..200 {
        hybrid_short.push(RunKind::Rect);
        hybrid_short.push(RunKind::AtlasGlyph);
    }
    let (std_hs_split, std_hs_draws) = collect(&hybrid_short, mask, SpanRunPolicy::Standard);
    assert!(std_hs_split);
    assert!(std_hs_draws.len() <= MAX_RUNS);
    assert_eq!(
        std_hs_draws.iter().filter(|(_, p)| *p == RunPipeline::PinnedGlyphAtlas).count(),
        0,
        "Standard HybridTier::Full must require MIN_RUN (8), not MIN_VULKAN_RUN (2)"
    );
    assert_eq!(
        std_hs_draws,
        vec![
            (0..1, RunPipeline::PinnedRect),
            (1..hybrid_short.len() as u32, RunPipeline::General),
        ]
    );
    let (vk_hs_split, vk_hs_draws) = collect(&hybrid_short, mask, SpanRunPolicy::VulkanWide);
    assert!(vk_hs_split);
    assert_eq!(vk_hs_draws.len(), 65);
    assert!(vk_hs_draws.len() > MAX_RUNS && vk_hs_draws.len() <= MAX_IMAGE_SPAN_RUNS);
    assert_eq!(
        vk_hs_draws.iter().filter(|(_, p)| *p == RunPipeline::PinnedGlyphAtlas).count(),
        32
    );

    // 3. Code-diff workload: 1 large background + 50 alternating [Rect, AtlasGlyph*10] rows.
    //    The leading RectLarge and first Rect coalesce into (0..2, PinnedRect), leaving 100
    //    coalesced runs (> MAX_RUNS (64), <= MAX_IMAGE_SPAN_RUNS (256), each glyph run >= 8).
    //    Standard rejects both few_pipeline_runs and HybridTier::Full at MAX_RUNS (64) and
    //    falls back to FillHeavy (2 draws: 0..2 PinnedRect + 2..551 General); VulkanWide
    //    splits all 100 runs (<= 256).
    let mut diff_rows = vec![RunKind::RectLarge];
    for _ in 0..50 {
        diff_rows.push(RunKind::Rect);
        diff_rows.extend(std::iter::repeat_n(RunKind::AtlasGlyph, 10));
    }
    let diff_span = 0..diff_rows.len() as u32;
    assert!(!few_pipeline_runs(&diff_rows, diff_span.clone(), mask, false, SpanRunPolicy::Standard));
    assert!(few_pipeline_runs(&diff_rows, diff_span, mask, false, SpanRunPolicy::VulkanWide));
    let (std_diff_split, std_diff_draws) = collect(&diff_rows, mask, SpanRunPolicy::Standard);
    assert!(std_diff_split);
    assert!(std_diff_draws.len() <= MAX_RUNS);
    assert_eq!(
        std_diff_draws,
        vec![
            (0..2, RunPipeline::PinnedRect),
            (2..diff_rows.len() as u32, RunPipeline::General),
        ]
    );
    let (vk_diff_split, vk_diff_draws) = collect(&diff_rows, mask, SpanRunPolicy::VulkanWide);
    assert!(vk_diff_split);
    assert_eq!(vk_diff_draws.len(), 100);
    assert!(vk_diff_draws.len() <= MAX_IMAGE_SPAN_RUNS);
}

#[test]
fn few_pipeline_runs_handles_empty_and_inverted_spans_without_panicking() {
    let mask = mask_with_glyph_atlas();
    let kinds = [RunKind::RectLarge, RunKind::AtlasGlyph, RunKind::FastImageLarge, RunKind::LcdGlyph];
    #[allow(clippy::reversed_empty_ranges, reason = "intentionally tests inverted in-bounds span")]
    let inverted_in_bounds = 3..1;
    #[allow(clippy::reversed_empty_ranges, reason = "intentionally tests inverted out-of-bounds span")]
    let inverted_oob = 10..2;

    for policy in [SpanRunPolicy::Standard, SpanRunPolicy::VulkanWide] {
        for lcd_pass in [false, true] {
            for span in [0..0, 2..2, 4..4, 10..10, inverted_in_bounds.clone(), inverted_oob.clone()] {
                assert!(
                    few_pipeline_runs(&kinds, span.clone(), mask, lcd_pass, policy),
                    "empty/inverted span {span:?} must return true ({policy:?}, lcd={lcd_pass})"
                );
                let mut emitted = Vec::new();
                assert!(
                    !emit_span_draws(&kinds, span.clone(), Some(mask), lcd_pass, false, policy, |r, p| {
                        emitted.push((r, p));
                    }),
                    "empty/inverted span {span:?} must not split ({policy:?}, lcd={lcd_pass})"
                );
                assert!(emitted.is_empty(), "empty/inverted span {span:?} must emit nothing");
            }
            // Non-empty span past `kinds.len()` maps to one out-of-bounds fallback run.
            assert!(few_pipeline_runs(&kinds, 10..20, mask, lcd_pass, policy));
            assert!(few_pipeline_runs(&[], inverted_in_bounds.clone(), mask, lcd_pass, policy));
        }
    }
}

#[test]
fn lcd_pass_hybrid_downgrades_lcd_free_merged_subspans_to_single_source_general() {
    let mask = mask_with_glyph_atlas();
    let mut kinds = vec![RunKind::FastImageLarge];
    let lcd_free_start = kinds.len() as u32;
    for _ in 0..40 {
        kinds.push(RunKind::Rect);
        kinds.push(RunKind::AtlasGlyph);
    }
    let lcd_free_end = kinds.len() as u32;
    kinds.push(RunKind::FastImageLarge);
    kinds.push(RunKind::Rect);
    kinds.push(RunKind::FastImageLarge);
    kinds.push(RunKind::Rect);
    kinds.push(RunKind::LcdGlyph);
    kinds.push(RunKind::FastImageLarge);
    kinds.push(RunKind::Rect);
    kinds.push(RunKind::Unknown);
    kinds.push(RunKind::FastImageLarge);
    kinds.push(RunKind::Rect);
    kinds.push(RunKind::LcdOutlineGlyph);

    let len = kinds.len() as u32;
    assert!(!few_pipeline_runs(&kinds, 0..len, mask, true, SpanRunPolicy::Standard));
    let mut draws = Vec::new();
    let split = emit_span_draws(&kinds, 0..len, Some(mask), true, false, SpanRunPolicy::Standard, |r, p| {
        draws.push((r, p));
    });
    assert!(split);
    assert_eq!(
        draws,
        vec![
            (0..1, RunPipeline::PinnedImageFast),
            (lcd_free_start..lcd_free_end, RunPipeline::General),
            (81..82, RunPipeline::PinnedImageFast),
            (82..83, RunPipeline::PinnedRect),
            (83..84, RunPipeline::PinnedImageFast),
            (84..86, RunPipeline::Lcd),
            (86..87, RunPipeline::PinnedImageFast),
            (87..89, RunPipeline::Lcd),
            (89..90, RunPipeline::PinnedImageFast),
            (90..92, RunPipeline::Lcd),
        ]
    );
    assert_eq!(
        HoistKey::for_wide_run(RunPipeline::General, &kinds, lcd_free_start..lcd_free_end, true),
        Some(HoistKey::General)
    );
    assert_eq!(HoistKey::for_wide_run(RunPipeline::Lcd, &kinds, 84..86, true), None);

    // A merged sub-span extending past `kinds.len()` stays conservatively on `RunPipeline::Lcd`.
    let mut oob_draws = Vec::new();
    let oob_split = emit_span_draws(&kinds[..83], 0..85, Some(mask), true, false, SpanRunPolicy::Standard, |r, p| {
        oob_draws.push((r, p));
    });
    assert!(oob_split);
    assert_eq!(
        oob_draws,
        vec![
            (0..1, RunPipeline::PinnedImageFast),
            (lcd_free_start..lcd_free_end, RunPipeline::General),
            (81..82, RunPipeline::PinnedImageFast),
            (82..85, RunPipeline::Lcd),
        ]
    );
}

#[test]
fn try_collect_hybrid_runs_enforces_exact_cap_and_stops_when_unpromoted() {
    let mask = mask_with_glyph_atlas();
    let mut buf: [(std::ops::Range<u32>, RunPipeline); MAX_IMAGE_SPAN_RUNS] =
        std::array::from_fn(|_| (0..0, RunPipeline::General));

    let kinds = [RunKind::FastImageLarge, RunKind::Rect, RunKind::AtlasGlyph, RunKind::FastImageLarge];
    assert_eq!(
        try_collect_hybrid_runs(
            &kinds,
            0..4,
            mask,
            false,
            SpanRunPolicy::Standard,
            RunPipeline::General,
            HybridTier::Full,
            3,
            &mut buf,
        ),
        Ok(3)
    );
    assert_eq!(
        &buf[..3],
        [
            (0..1, RunPipeline::PinnedImageFast),
            (1..3, RunPipeline::General),
            (3..4, RunPipeline::PinnedImageFast),
        ]
        .as_slice()
    );
    assert_eq!(
        try_collect_hybrid_runs(
            &kinds,
            0..4,
            mask,
            false,
            SpanRunPolicy::Standard,
            RunPipeline::General,
            HybridTier::Full,
            2,
            &mut buf,
        ),
        Err(true)
    );

    // A tier that fills `max_draws` and still has an open trailing merged run aborts with `Err(true)`.
    let mut long_tail = kinds.to_vec();
    for _ in 0..20 {
        long_tail.push(RunKind::Rect);
        long_tail.push(RunKind::AtlasGlyph);
    }
    let tail_len = long_tail.len() as u32;
    assert_eq!(
        try_collect_hybrid_runs(
            &long_tail,
            0..tail_len,
            mask,
            false,
            SpanRunPolicy::Standard,
            RunPipeline::General,
            HybridTier::Full,
            3,
            &mut buf,
        ),
        Err(true)
    );
    assert_eq!(
        try_collect_hybrid_runs(
            &long_tail,
            0..tail_len,
            mask,
            false,
            SpanRunPolicy::Standard,
            RunPipeline::General,
            HybridTier::Full,
            4,
            &mut buf,
        ),
        Ok(4)
    );

    // Zero promoted runs collapse to the fallback pipeline -> `Err(false)` stops further tiers.
    let unpromoted = [RunKind::Rect, RunKind::AtlasGlyph, RunKind::Rect, RunKind::LcdGlyph];
    assert_eq!(
        try_collect_hybrid_runs(
            &unpromoted,
            0..4,
            mask,
            true,
            SpanRunPolicy::Standard,
            RunPipeline::Lcd,
            HybridTier::Full,
            4,
            &mut buf,
        ),
        Err(false)
    );
}

#[test]
fn force_split_lcd_pass_isolates_lcd_glyphs_without_pinned_and_from_outline_or_unknown() {
    let collect = |kinds: &[RunKind], span: std::ops::Range<u32>, pinned, lcd_pass, force_split| {
        let mut out = Vec::new();
        let split = emit_span_draws(
            kinds,
            span,
            pinned,
            lcd_pass,
            force_split,
            SpanRunPolicy::Standard,
            |r, s| out.push((r, s)),
        );
        (split, out)
    };

    let kinds = [
        RunKind::RectOpaqueFlat,
        RunKind::LcdGlyph,
        RunKind::LcdGlyph,
        RunKind::LcdOutlineGlyph,
        RunKind::LcdGlyph,
        RunKind::Unknown,
        RunKind::RectOpaqueFlat,
    ];
    let len = kinds.len() as u32;

    let mut layer_only = [false; variant::PINNED_SLOTS];
    layer_only[variant::PINNED_SLOT_LAYER] = true;
    layer_only[variant::PINNED_SLOT_LAYER_OPAQUE] = true;

    for pinned in [None, Some([false; variant::PINNED_SLOTS]), Some(layer_only)] {
        assert_eq!(
            collect(&kinds, 0..len, pinned, true, true),
            (
                true,
                vec![
                    (0..1, RunPipeline::General),
                    (1..3, RunPipeline::Lcd),
                    (3..4, RunPipeline::Lcd),
                    (4..5, RunPipeline::Lcd),
                    (5..6, RunPipeline::Lcd),
                    (6..7, RunPipeline::General),
                ],
            ),
        );
        assert_eq!(
            collect(&kinds, 0..len, pinned, true, false),
            (false, vec![(0..len, RunPipeline::Lcd)]),
        );
        assert_eq!(
            collect(&kinds, 0..len, pinned, false, true),
            (false, vec![(0..len, RunPipeline::General)]),
        );
    }

    let mut with_rect = [false; variant::PINNED_SLOTS];
    with_rect[variant::PINNED_SLOT_RECT_OPAQUE] = true;
    assert_eq!(
        collect(&kinds, 0..len, Some(with_rect), true, true),
        (
            true,
            vec![
                (0..1, RunPipeline::PinnedRectOpaque),
                (1..3, RunPipeline::Lcd),
                (3..4, RunPipeline::Lcd),
                (4..5, RunPipeline::Lcd),
                (5..6, RunPipeline::Lcd),
                (6..7, RunPipeline::PinnedRectOpaque),
            ],
        ),
    );

    let oob_kinds = [RunKind::LcdGlyph, RunKind::LcdGlyph];
    assert_eq!(
        collect(&oob_kinds, 0..4, None, true, true),
        (true, vec![(0..2, RunPipeline::Lcd), (2..4, RunPipeline::Lcd)]),
    );

    // Adjacent LcdOutlineGlyph and Unknown/OOB stay separated so LcdOutlineGlyph keeps PINNED_SLOT_GLYPH.
    let adj = [
        RunKind::LcdOutlineGlyph,
        RunKind::LcdOutlineGlyph,
        RunKind::Unknown,
        RunKind::LcdOutlineGlyph,
        RunKind::LcdGlyph,
    ];
    assert_eq!(
        collect(&adj, 0..5, None, true, true),
        (
            true,
            vec![
                (0..2, RunPipeline::Lcd),
                (2..3, RunPipeline::Lcd),
                (3..4, RunPipeline::Lcd),
                (4..5, RunPipeline::Lcd),
            ],
        ),
    );
    assert_eq!(
        collect(&[RunKind::LcdOutlineGlyph], 0..2, None, true, true),
        (true, vec![(0..1, RunPipeline::Lcd), (1..2, RunPipeline::Lcd)]),
    );
}
