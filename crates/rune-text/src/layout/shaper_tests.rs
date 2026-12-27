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
fn mono_ligature_defaults_yield_to_explicit_features_and_last_duplicate_wins() {
    let mut cache = super::span::FeatureCache::default();
    let dup = cache.resolve("'liga' 0, 'liga' 1", &[(*b"liga", 0)]);
    assert_eq!(dup.features().last().copied(), Some(Feature::new(*b"liga", 0)));

    let explicit = [Feature::new(*b"liga", 1), Feature::new(*b"calt", 1)];
    let with_off = super::span::with_ligatures_off(&explicit);
    assert_eq!(
        with_off,
        vec![
            Feature::new(*b"liga", 1),
            Feature::new(*b"calt", 1),
            Feature::new(*b"clig", 0),
            Feature::new(*b"dlig", 0),
        ],
    );

    let merged = crate::fonts::family_features::merge_family_features(
        &[(*b"liga", 1), (*b"clig", 1), (*b"ss01", 1)],
        &[Feature::new(*b"liga", 1)],
        None,
        Some(&super::span::LIGATURES_OFF),
        &[],
    );
    assert_eq!(merged.iter().find(|f| f.tag == *b"liga").map(|f| f.value), Some(1));
    assert_eq!(merged.iter().find(|f| f.tag == *b"clig").map(|f| f.value), Some(0));
    assert_eq!(merged.iter().find(|f| f.tag == *b"calt").map(|f| f.value), Some(0));
    assert_eq!(merged.iter().find(|f| f.tag == *b"dlig").map(|f| f.value), Some(0));
    assert_eq!(merged.iter().find(|f| f.tag == *b"ss01").map(|f| f.value), Some(1));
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

/// Builds a clean-room synthetic TrueType SFNT reusing `Inter-Regular.ttf`'s metric/outline
/// tables with custom `cmap` (format 12) and `name`, plus an optional `arab`-only `GSUB` `rlig`
/// (`Lookup 0` `SingleSubst` `50..=52 -> 122..=124`; `Lookup 1` `LigatureSubst` format 1 with
/// `flag = 9`, coverage `[247]`, ligatures `247+123+122+122 -> 636`, `247+123+122 -> 635`,
/// `247+123 -> 623`, `247+124 -> 624`) and `GDEF` format-2 base class `1`.
fn build_synth_arab_rlig_sfnt(family: &str, cmap_groups: &[(u32, u32, u32)], with_ot: bool) -> Vec<u8> {
    const BASE: &[u8] = include_bytes!("../../../rune-text-fonts/assets/Inter-Regular.ttf");
    let b16 = |v: &mut Vec<u8>, s: &[u16]| for &x in s { v.extend_from_slice(&x.to_be_bytes()); };
    let b32 = |v: &mut Vec<u8>, s: &[u32]| for &x in s { v.extend_from_slice(&x.to_be_bytes()); };
    let num = u16::from_be_bytes([BASE[4], BASE[5]]) as usize;
    let mut tables: Vec<([u8; 4], Vec<u8>)> = BASE[12..12 + num * 16]
        .as_chunks::<16>()
        .0
        .iter()
        .filter_map(|rec| {
            let tag: [u8; 4] = rec[0..4].try_into().unwrap();
            if matches!(&tag, b"DSIG" | b"GDEF" | b"GPOS" | b"GSUB" | b"cmap" | b"meta" | b"name") {
                return None;
            }
            let off = u32::from_be_bytes(rec[8..12].try_into().unwrap()) as usize;
            let len = u32::from_be_bytes(rec[12..16].try_into().unwrap()) as usize;
            Some((tag, BASE[off..off + len].to_vec()))
        })
        .collect();
    let mut cmap = Vec::new();
    b16(&mut cmap, &[0, 1, 3, 10]);
    b32(&mut cmap, &[12]);
    b16(&mut cmap, &[12, 0]);
    b32(&mut cmap, &[16 + 12 * cmap_groups.len() as u32, 0, cmap_groups.len() as u32]);
    for &(s, e, g) in cmap_groups { b32(&mut cmap, &[s, e, g]); }
    let (mut name, mut strs) = (Vec::new(), Vec::new());
    let recs = [(1u16, family), (2, "Regular"), (4, family), (6, family)];
    b16(&mut name, &[0, recs.len() as u16, 6 + 12 * recs.len() as u16]);
    for (id, s) in recs {
        let at = strs.len() as u16;
        for u in s.encode_utf16() { b16(&mut strs, &[u]); }
        b16(&mut name, &[3, 1, 0x0409, id, strs.len() as u16 - at, at]);
    }
    name.extend_from_slice(&strs);
    tables.extend([(*b"cmap", cmap), (*b"name", name)]);
    if with_ot {
        let mut gdef = Vec::new();
        b16(&mut gdef, &[1, 0, 12, 0, 0, 0, 2, 1, 1, 700, 1]);
        let mut gsub = Vec::new();
        // Header (10 B) + ScriptList (20 B, `arab` only) + FeatureList (16 B, `rlig` -> [0, 1])
        b16(&mut gsub, &[1, 0, 10, 30, 46, 1]);
        gsub.extend_from_slice(b"arab");
        b16(&mut gsub, &[8, 4, 0, 0, 0xFFFF, 1, 0, 1]);
        gsub.extend_from_slice(b"rlig");
        b16(&mut gsub, &[
            8, 0, 2, 0, 1,
            // LookupList: 2 lookups at offsets 6 (len 24) and 30 (len 62)
            2, 6, 30,
            // Lookup 0: SingleSubst format 1 (delta +72), Coverage format 2 (50..=52)
            1, 0, 1, 8, 1, 6, 72, 2, 1, 50, 52, 0,
            // Lookup 1: LigatureSubst format 1, flag 9 (RTL | IgnoreMarks), Coverage [247]
            4, 9, 1, 8, 1, 8, 1, 14, 1, 1, 247,
            4, 10, 20, 28, 34,
            636, 4, 123, 122, 122,
            635, 3, 123, 122,
            623, 2, 123,
            624, 2, 124,
        ]);
        tables.extend([(*b"GDEF", gdef), (*b"GSUB", gsub)]);
    }
    tables.sort_by_key(|(tag, _)| *tag);
    let count = tables.len() as u16;
    let mut es = 0u16;
    while (1u16 << (es + 1)) <= count { es += 1; }
    let sr = (1u16 << es) * 16;
    let (mut out, mut off) = (vec![0u8, 1, 0, 0], 12 + tables.len() * 16);
    b16(&mut out, &[count, sr, es, count * 16 - sr]);
    for (tag, data) in &tables {
        out.extend_from_slice(tag);
        b32(&mut out, &[0, off as u32, data.len() as u32]);
        off += (data.len() + 3) & !3;
    }
    for (_, data) in tables {
        out.extend_from_slice(&data);
        out.resize((out.len() + 3) & !3, 0);
    }
    out
}

#[test]
fn arabic_end_of_ayah_two_glyph_rlig_ligatures_and_prepend_fallback() {
    use crate::{Direction, FontConfig, RichLayoutOptions};

    let arab_font = build_synth_arab_rlig_sfnt(
        "SynthArabRlig",
        &[
            (0x0020, 0x0020, 3),
            (0x0031, 0x0031, 20),
            (0x0061, 0x0061, 65),
            (0x0628, 0x0628, 40),
            (0x0660, 0x0662, 50),
            (0x06DD, 0x06DD, 247),
        ],
        true,
    );
    let latin_font = build_synth_arab_rlig_sfnt(
        "SynthLatinOnly",
        &[(0x0020, 0x0020, 3), (0x0031, 0x0031, 20), (0x0061, 0x0061, 65)],
        false,
    );

    let mut ts = TextSystem::with_config(
        FontConfig::new()
            .with_font(arab_font.clone())
            .bundled_fonts(false)
            .families("SynthArabRlig", "SynthArabRlig")
            .system_fonts(false),
    );
    let style = TextStyle::new(20.0, 400.0);
    let glyph_ids = |ts: &mut TextSystem, s: &str, dir: Direction| -> Vec<u32> {
        let layout = ts.layout_rich_with(s, &[], style, 1.0, None, RichLayoutOptions::new().direction(dir));
        layout
            .lines()
            .flat_map(|line| line.items())
            .filter_map(|it| match it { PositionedItem::GlyphRun(gr) => Some(gr), _ => None })
            .flat_map(|gr| gr.glyphs().map(|g| g.id))
            .collect()
    };

    for dir in [Direction::Rtl, Direction::Ltr] {
        assert_eq!(glyph_ids(&mut ts, "\u{06DD}\u{0661}", dir), [623], "{dir:?}");
        assert_eq!(glyph_ids(&mut ts, "\u{06DD}\u{0662}", dir), [624], "{dir:?}");
        assert_eq!(glyph_ids(&mut ts, "\u{06DD}\u{0661}\u{0660}", dir), [635], "{dir:?}");
        assert_eq!(glyph_ids(&mut ts, "\u{06DD}\u{0661}\u{0660}\u{0660}", dir), [636], "{dir:?}");
        assert_eq!(glyph_ids(&mut ts, "\u{0628} \u{06DD}\u{0661} \u{0628}", dir), [40, 3, 623, 3, 40], "{dir:?}");
        assert_eq!(glyph_ids(&mut ts, "a\u{06DD}\u{0661}", dir), [65, 623], "{dir:?}");
        assert_eq!(glyph_ids(&mut ts, "a\u{06DD}\u{0661}\u{0660}", dir), [65, 635], "{dir:?}");
    }

    // `U+06DD` (`Cf`, `Common`, `Prepend`) votes in cluster `cmap` coverage so font fallback skips
    // a Latin-only primary face for both `"\u{06DD}"` and `"\u{06DD}1"`.
    let mut fb = TextSystem::with_config(
        FontConfig::new()
            .with_font(latin_font)
            .with_font(arab_font)
            .bundled_fonts(false)
            .families("SynthLatinOnly, SynthArabRlig", "SynthLatinOnly, SynthArabRlig")
            .system_fonts(false),
    );
    let latin_id = fb.font_state.fonts.family_id("SynthLatinOnly").expect("latin registered");
    let arab_id = fb.font_state.fonts.family_id("SynthArabRlig").expect("arab registered");
    let families_of = |ts: &mut TextSystem, s: &str, dir: Direction| -> Vec<Option<crate::fonts::collection::FamilyId>> {
        let layout = ts.layout_rich_with(s, &[], style, 1.0, None, RichLayoutOptions::new().direction(dir));
        layout
            .lines()
            .flat_map(|line| line.items())
            .filter_map(|it| match it { PositionedItem::GlyphRun(gr) => Some(gr.font().family), _ => None })
            .collect()
    };
    for dir in [Direction::Rtl, Direction::Ltr] {
        assert_eq!(families_of(&mut fb, "1", dir), [Some(latin_id)], "{dir:?}");
        assert_eq!(families_of(&mut fb, "\u{06DD}", dir), [Some(arab_id)], "{dir:?}");
        assert_eq!(glyph_ids(&mut fb, "\u{06DD}", dir), [247], "{dir:?}");
        // In LTR, UAX #9 W7 promotes `'1'` from `EN` to `L` (`[2, 0]`), splitting it onto `latin_id`.
        let exp_06dd_1: &[_] = if dir == Direction::Ltr { &[Some(arab_id), Some(latin_id)] } else { &[Some(arab_id)] };
        assert_eq!(families_of(&mut fb, "\u{06DD}1", dir), exp_06dd_1, "{dir:?}");
        assert_eq!(glyph_ids(&mut fb, "\u{06DD}1", dir), [247, 20], "{dir:?}");
        assert_eq!(glyph_ids(&mut fb, "\u{06DD}\u{0661}", dir), [623], "{dir:?}");
    }
}