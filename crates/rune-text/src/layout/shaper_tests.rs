//! First-party `FeatureCache`, `ShapeScratch`, plain-ASCII cold fast path, and oversized
//! `TrackedEngineScratch` lifecycle tests.

use crate::engine::{Feature, PositionedItem};
use crate::{TextStyle, TextSystem};

#[test]
fn feature_cache_reuses_parsed_css_and_clears_on_idle_rest() {
    let mut cache = super::span::FeatureCache::default();
    let empty = cache.resolve("", &[]);
    assert!(empty.features().is_empty());
    assert_eq!(empty.ligated(), Some(&super::span::LIGATURES_ON[..]));
    assert!(empty.tracked());
    assert!(!empty.stripped());
    assert_eq!(cache.len(), 0, "empty features must not populate cache");

    let tnum_a = cache.resolve("'tnum' 1", &[]);
    assert_eq!(cache.len(), 1);
    let tnum_b = cache.resolve("'tnum' 1", &[]);
    assert_eq!(cache.len(), 1, "repeat lookup must hit cache");
    assert_eq!(tnum_a.features(), tnum_b.features());
    assert_eq!(tnum_a.features().len(), 1);
    assert_eq!(tnum_a.features()[0], Feature::new(*b"tnum", 1));
    assert_eq!(tnum_a.ligated().expect("cached ligated").len(), 3);
    assert!(tnum_a.tracked());
    assert!(!tnum_a.stripped());

    let untrak = cache.resolve("'trak' 0, 'ss01' 1", &[]);
    assert!(!untrak.tracked());
    assert!(untrak.stripped());
    assert_eq!(untrak.features().len(), 1);
    assert_eq!(untrak.features()[0], Feature::new(*b"ss01", 1));

    let overridden = cache.resolve("'trak' 0, 'tnum' 0", &[(*b"trak", 1), (*b"tnum", 1)]);
    assert!(overridden.tracked());
    assert!(overridden.stripped());
    assert_eq!(overridden.features().len(), 1);
    assert_eq!(overridden.features()[0].value, 1);

    let mut text = TextSystem::default();
    let style = TextStyle { features: "'tnum' 1", ..TextStyle::new(14.0, 400.0) };
    let _ = text.layout_rich("0123456789", &[], style, 1.0, None);
    assert_eq!(text.feature_cache.len(), 1);
    text.trim_unused();
    assert_eq!(text.feature_cache.len(), 1, "soft trim keeps feature cache warm");
    text.rest();
    assert_eq!(text.feature_cache.len(), 0, "idle rest clears feature cache");
}

#[test]
fn feature_cache_stops_at_first_malformed_css_error_and_caps_oversized_entries() {
    let mut cache = super::span::FeatureCache::default();

    let err_first = cache.resolve("'liga' 65536, 'tnum' 1", &[]);
    assert!(err_first.features().is_empty(), "malformed first entry must stop before tnum");

    let err_mid = cache.resolve("'ss01' 1, 'liga' 65536, 'tnum' 1", &[]);
    assert_eq!(err_mid.features().len(), 1);
    assert_eq!(err_mid.features()[0].tag, *b"ss01");

    let len_before = cache.len();
    let bytes_before = cache.bytes();
    let huge = "'ss01' 1, 'ss02' 1, 'ss03' 1, 'ss04' 1, 'ss05' 1, 'ss06' 1, 'ss07' 1, 'ss08' 1, \
                'ss09' 1, 'ss10' 1, 'ss11' 1, 'ss12' 1, 'ss13' 1, 'ss14' 1, 'ss15' 1, 'ss16' 1, 'ss17' 1";
    let resolved = cache.resolve(huge, &[]);
    assert_eq!(resolved.features().len(), 17);
    assert_eq!(cache.len(), len_before, "oversized feature list must bypass cache");
    assert_eq!(cache.bytes(), bytes_before);

    cache.clear();
    assert_eq!((cache.len(), cache.bytes()), (0, 0));
}

#[test]
fn shape_scratch_reuses_buffers_and_drops_to_zero_on_trim_and_rest() {
    let mut text = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0);

    assert!(!text.family_stacks.has_shape_scratch());
    assert_eq!(text.family_stacks.shape_scratch_total_capacity(), 0);

    let rich_a = "Streaming\u{200B} token\u{2019}s \u{1F525} with bold and mono";
    let spans_a = [
        crate::Span { start: 0, end: 9, weight: Some(700.0), ..Default::default() },
        crate::Span {
            start: rich_a.find("mono").unwrap() as u32,
            end: rich_a.len() as u32,
            mono: true,
            ..Default::default()
        },
    ];
    let input_a = crate::TextInput {
        no_wrap_ranges: &[(0, 9)],
        ..crate::TextInput::plain(rich_a, &spans_a, style)
    };
    let _ = text.layout_input(&input_a, 1.0, Some(240.0), crate::Alignment::Start, crate::Keep::Cached);
    assert!(text.family_stacks.has_shape_scratch());
    let ptr_first = text.family_stacks.shape_scratch_ptr().expect("scratch allocated");
    assert!(text.family_stacks.shape_scratch_total_capacity() > 0);

    let rich_b = "Next\u{200B} update \u{2014} 1\u{FE0F}\u{20E3} and more text";
    let spans_b = [crate::Span { start: 0, end: 4, italic: true, ..Default::default() }];
    let input_b = crate::TextInput {
        no_wrap_ranges: &[(0, 4)],
        ..crate::TextInput::plain(rich_b, &spans_b, style)
    };
    let _ = text.layout_input(&input_b, 1.0, Some(240.0), crate::Alignment::Start, crate::Keep::Cached);
    assert_eq!(text.family_stacks.shape_scratch_ptr(), Some(ptr_first));
    assert!(text.family_stacks.scratch_reuses >= 1);

    text.trim_unused();
    assert!(!text.family_stacks.has_shape_scratch());
    assert_eq!(text.family_stacks.shape_scratch_total_capacity(), 0);
}

#[test]
fn plain_ascii_cold_layout_and_oversized_scratch_lifecycle() {
    let mut ts = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0);

    for sample in ["Hello world", "AVATAR Ta To office waffle", "0123456789", "a\r\nb\nc"] {
        let l = ts.layout_rich(sample, &[], style, 1.0, Some(180.0));
        let glyph_count: usize = l
            .lines()
            .flat_map(|line| line.items())
            .filter_map(|it| match it { PositionedItem::GlyphRun(gr) => Some(gr.glyphs().count()), _ => None })
            .sum();
        assert!(glyph_count > 0, "expected shaped glyphs for {sample:?}");
    }

    let oversized = "word ".repeat(4000);
    assert!(oversized.len() > super::shaper_gauge::OVERSIZED_SCRATCH_TEXT_BYTES);
    let _ = super::cache::take_layout_cx_resets();
    let _ = ts.layout_rich(&oversized, &[], style, 1.0, Some(600.0));
    ts.end_commit();
    assert!(ts.engine_scratch.is_oversized());
    for _ in 0..4 {
        let _ = ts.layout_rich("small line", &[], style, 1.0, Some(200.0));
        ts.end_commit();
    }
    assert!(!ts.engine_scratch.is_oversized());
    assert_eq!(super::cache::take_layout_cx_resets(), 1);
}

#[test]
fn layout_cut_probe_rich_reuses_warm_shaper_skips_caches_and_isolates_redacted() {
    let mut ts = TextSystem::default();
    let sans = TextStyle::new(14.0, 400.0);
    let mono = TextStyle { family: crate::Family::Mono, ..sans };

    let warm_sans = format!("Probe warmup 000 {}…", "alpha bravo charlie delta ".repeat(14));
    assert!(warm_sans.len() >= 300);
    let sans_spec = crate::TextInput::plain(&warm_sans, &[], sans);
    let _ = crate::engine::shaper::take_plan_compiles();
    let first = ts.layout_cut_probe_rich(
        &sans_spec, &warm_sans, &[], &[], &[], &[], &[], &[], 1.0, None, crate::Alignment::Start,
    );
    let sans_warmup = crate::engine::shaper::take_plan_compiles();
    assert!(sans_warmup >= 1, "cold warmup should compile at least one ShapePlan");
    assert_eq!(
        sans_warmup,
        ts.engine_scratch.shaper.plan_cache_len(),
        "cold warmup should compile at most one ShapePlan per cached plan entry",
    );
    assert!(ts.layout_id(&first).is_none(), "probe output starts unstamped");
    ts.ensure_layout_id(&first);
    let stamped = ts.layout_id(&first).expect("ensure_layout_id stamps unstamped probe");
    ts.ensure_layout_id(&first);
    assert_eq!(ts.layout_id(&first), Some(stamped), "ensure_layout_id must be idempotent");

    let sans_plans = ts.engine_scratch.shaper.plan_cache_len();
    for i in 1..=12 {
        let cand = format!("Candidate {i:02}\t{}…", "signal packet window orbit ".repeat(13));
        assert!(cand.len() >= 300);
        let l = ts.layout_cut_probe_rich(
            &sans_spec, &cand, &[], &[], &[], &[], &[], &[], 1.0, None, crate::Alignment::Start,
        );
        assert!(ts.layout_id(&l).is_none(), "probe candidate {i} must remain unstamped");
        assert!(!l.redacted.get());
    }
    assert_eq!(crate::engine::shaper::take_plan_compiles(), 0, "warm sans probes must compile 0 plans");
    assert_eq!(ts.engine_scratch.shaper.plan_cache_len(), sans_plans);

    // Monospace tab probes reuse the warm shaper instead of isolating every space probe.
    let warm_mono = format!("col0\tcol1\t{}…", "0123456789abcdef\t".repeat(20));
    let mono_spec = crate::TextInput::plain(&warm_mono, &[], mono);
    let _ = ts.layout_cut_probe_rich(
        &mono_spec, &warm_mono, &[], &[], &[], &[], &[], &[], 1.0, None, crate::Alignment::Start,
    );
    let mono_plans = ts.engine_scratch.shaper.plan_cache_len();
    let _ = crate::engine::shaper::take_plan_compiles();
    for i in 1..=12 {
        let cand = format!("row{i:02}\tval\t{}…", "fedcba9876543210\t".repeat(20));
        let l = ts.layout_cut_probe_rich(
            &mono_spec, &cand, &[], &[], &[], &[], &[], &[], 1.0, None, crate::Alignment::Start,
        );
        assert!(ts.layout_id(&l).is_none());
    }
    assert_eq!(crate::engine::shaper::take_plan_compiles(), 0, "warm mono tab probes must compile 0 plans");
    assert_eq!(ts.engine_scratch.shaper.plan_cache_len(), mono_plans);
    assert_eq!(ts.cached_layout_count(), 0, "probes must not insert into shared layout cache");
    assert_eq!(ts.incremental_edit.slot_count(), 0, "probes must not allocate incremental-edit slots");
    assert_eq!(ts.incremental_edit.gauge_bytes(), 0, "probes must retain 0 B in incremental-edit cache");

    // Existing 2-slot editor incremental-edit entries must survive long probe cuts.
    let edit_a = "editor alpha line content ".repeat(14);
    let edit_b = "editor bravo line content ".repeat(18);
    let _ = ts.layout_live_spec(&crate::TextInput::plain(&edit_a, &[], sans), 1.0, Some(320.0), crate::Alignment::Start);
    let _ = ts.layout_live_spec(&crate::TextInput::plain(&edit_b, &[], sans), 1.0, Some(320.0), crate::Alignment::Start);
    let slots_before = ts.incremental_edit.slot_count();
    let bytes_before = ts.incremental_edit.gauge_bytes();
    assert_eq!(slots_before, 2);
    assert!(bytes_before > 0);
    for i in 0..6 {
        let long_probe = format!("probe {i} {}…", "discarded candidate ".repeat(40));
        let _ = ts.layout_cut_probe_rich(
            &sans_spec, &long_probe, &[], &[], &[], &[], &[], &[], 1.0, Some(320.0), crate::Alignment::Start,
        );
    }
    assert_eq!(ts.incremental_edit.slot_count(), slots_before);
    assert_eq!(ts.incremental_edit.gauge_bytes(), bytes_before);

    // Redacted specs stay isolated on Keep::Secret across probe and live entry points.
    let mut sec_ts = TextSystem::default();
    let secret = format!("top\tsecret\t{}…", "sensitive token payload ".repeat(16));
    let mut sec_spec = crate::TextInput::plain(&secret, &[], mono);
    sec_spec.redacted = true;
    let l_probe = sec_ts.layout_cut_probe_rich(
        &sec_spec, &secret, &[], &[], &[], &[], &[], &[], 1.0, None, crate::Alignment::Start,
    );
    let l_live_rich = sec_ts.layout_cut_live_rich(
        &sec_spec, &secret, &[], &[], &[], &[], &[], &[], 1.0, None, crate::Alignment::Start,
    );
    let l_live_inline = sec_ts.layout_cut_live_inline(
        &sec_spec, &secret, &[], &[], 1.0, None, crate::Alignment::Start,
    );
    let l_live_spec = sec_ts.layout_live_spec(&sec_spec, 1.0, None, crate::Alignment::Start);
    for (name, layout) in [
        ("layout_cut_probe_rich", &l_probe),
        ("layout_cut_live_rich", &l_live_rich),
        ("layout_cut_live_inline", &l_live_inline),
        ("layout_live_spec", &l_live_spec),
    ] {
        assert!(layout.redacted.get(), "{name} must mark redacted layout");
    }
    assert!(sec_ts.layout_id(&l_probe).is_none());
    assert_eq!(sec_ts.cached_layout_count(), 0);
    assert_eq!(sec_ts.incremental_edit.slot_count(), 0);
    assert_eq!(sec_ts.incremental_edit.gauge_bytes(), 0);
    assert_eq!(
        sec_ts.engine_scratch.shaper.plan_cache_len(),
        0,
        "redacted layouts must not populate shared shaper plan cache",
    );
}