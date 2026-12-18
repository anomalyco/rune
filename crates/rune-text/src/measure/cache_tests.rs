use super::*;
use super::super::{
    advance, content_widths, content_widths_with, lend, measure, measure_with, rest,
    with_families, with_fonts,
};
use crate::{Direction, FontConfig, LineHeightMode};

const PLEX: &[u8] = include_bytes!("../../../rune/assets/IBMPlexMono-Regular.ttf");

struct PrettyWrapRestore(bool);
impl Drop for PrettyWrapRestore {
    fn drop(&mut self) {
        crate::set_pretty_wrap(self.0);
    }
}

#[test]
fn scalar_cache_matches_cold_measurements_bit_for_bit() {
    clear_cache();
    let style = TextStyle::new(14.0, 400.0);
    let mono = TextStyle::new(13.0, 500.0).mono();
    let shared = crate::system::shared_fonts::SharedDefaultFonts::new();
    let mut ts_a = TextSystem::new_with_shared_default(&shared, ("Inter", "ui-monospace"));
    let mut ts_b = TextSystem::new_with_shared_default(&shared, ("Inter", "ui-monospace"));

    // Warm lazy font registration (non-400 bundled Inter weights and `ui-monospace`) once so the
    // first measured case does not bump `shared.mutation_epoch()` mid-measure and discard insertion.
    let _ = lend(&mut ts_a, || measure("warmup", &[], style, None));
    let _ = lend(&mut ts_a, || measure("warmup", &[], mono, None));
    clear_cache();

    let opts_cases = [
        RichLayoutOptions::default(),
        RichLayoutOptions::new().wrap_anywhere(),
        RichLayoutOptions::new().align(crate::Alignment::Center),
        RichLayoutOptions::new().direction(Direction::Rtl),
        RichLayoutOptions::new().line_height_mode(LineHeightMode::FontMetrics),
    ];
    let texts = [
        "",
        "Layer 01",
        "Measured width across wrapped lines with long_unbreakable_token_1234567890",
        "col_a\tcol_b\tcol_c",
    ];

    for &t in &texts {
        for &st in &[style, mono] {
            for &max_w in &[None, Some(0.0), Some(110.0)] {
                for &opts in &opts_cases {
                    clear_cache();
                    let cold = lend(&mut ts_a, || measure_with(t, &[], st, max_w, opts));
                    let shaped_before = ts_b.shaped;
                    let warm = lend(&mut ts_b, || measure_with(t, &[], st, max_w, opts));
                    assert_eq!(ts_b.shaped, shaped_before, "shared sibling must hit MeasureCache");
                    assert_eq!(
                        (cold.0.to_bits(), cold.1.to_bits()),
                        (warm.0.to_bits(), warm.1.to_bits()),
                        "measure_with parity for {t:?} max_w={max_w:?} opts={opts:?}",
                    );
                }
            }

            clear_cache();
            let cold_adv = lend(&mut ts_a, || advance(t, st));
            let shaped_before = ts_b.shaped;
            let warm_adv = lend(&mut ts_b, || advance(t, st));
            assert_eq!(ts_b.shaped, shaped_before);
            assert_eq!(cold_adv.to_bits(), warm_adv.to_bits(), "advance parity for {t:?}");

            clear_cache();
            let cold_cw = lend(&mut ts_a, || content_widths(t, &[], st));
            let shaped_before = ts_b.shaped;
            let warm_cw = lend(&mut ts_b, || content_widths(t, &[], st));
            assert_eq!(ts_b.shaped, shaped_before);
            assert_eq!(
                (cold_cw.0.to_bits(), cold_cw.1.to_bits()),
                (warm_cw.0.to_bits(), warm_cw.1.to_bits()),
                "content_widths parity for {t:?}",
            );

            let wrap_opts = RichLayoutOptions::new().wrap_anywhere();
            clear_cache();
            let cold_cww = lend(&mut ts_a, || content_widths_with(t, &[], st, wrap_opts));
            let shaped_before = ts_b.shaped;
            let warm_cww = lend(&mut ts_b, || content_widths_with(t, &[], st, wrap_opts));
            assert_eq!(ts_b.shaped, shaped_before);
            assert_eq!(
                (cold_cww.0.to_bits(), cold_cww.1.to_bits()),
                (warm_cww.0.to_bits(), warm_cww.1.to_bits()),
                "content_widths_with parity for {t:?}",
            );
        }
    }

    // Default-options measure misses use `layout_rich` (`plain_layout_keys`), populating layouts cache.
    clear_cache();
    let mut plain_ts = TextSystem::new_with_shared_default(&shared, ("Inter", "ui-monospace"));
    let got = lend(&mut plain_ts, || measure("Plain key path", &[], style, Some(200.0)));
    assert!(got.0 > 0.0 && got.1 > 0.0);
    assert!(plain_ts.cached_layout_count() >= 1);
}

#[test]
fn invalidates_on_families_emoji_add_font_pretty_wrap_guards_and_isolation() {
    clear_cache();
    let shared = crate::system::shared_fonts::SharedDefaultFonts::new();
    let mut ts = TextSystem::new_with_shared_default(&shared, ("Inter", "ui-monospace"));
    let mono_style = TextStyle::new(14.0, 400.0).mono();
    let sans_style = TextStyle::new(14.0, 400.0);

    // Warm lazy `ui-monospace` loading once so the first probe below does not change
    // `collection_epoch` / `files_len` mid-measure and discard its cache insertion.
    let _ = lend(&mut ts, || measure("warmup", &[], mono_style, None));
    clear_cache();

    // 1. set_families invalidates immediately.
    let s0 = scope_of(&ts);
    let _ = lend(&mut ts, || measure("iiiiiiiiii", &[], mono_style, None));
    assert_eq!(scope_of(&ts), s0, "warmed mono measurement must keep shared scope stable");
    assert!(cache_len_for_test() > 0);
    assert!(ts.set_families("Inter", "Inter"));
    let s1 = scope_of(&ts);
    assert_ne!(s0, s1, "set_families must change shared scope");
    let shaped0 = ts.shaped;
    let _ = lend(&mut ts, || measure("iiiiiiiiii", &[], mono_style, None));
    assert!(ts.shaped > shaped0, "set_families must miss stale scalar cache");

    // 2. set_emoji_family invalidates immediately.
    assert!(ts.set_emoji_family(Some("Twemoji")));
    assert_ne!(scope_of(&ts), s1, "set_emoji_family must change shared scope");
    let shaped1 = ts.shaped;
    let _ = lend(&mut ts, || measure("iiiiiiiiii", &[], mono_style, None));
    assert!(ts.shaped > shaped1, "set_emoji_family must miss stale scalar cache");
    assert!(ts.set_emoji_family(None));

    // 3. Adding font bytes bumps shared mutation_epoch and invalidates sibling TextSystems.
    let mut sibling = TextSystem::new_with_shared_default(&shared, ("Inter", "Inter"));
    let _ = lend(&mut ts, || measure("Font add probe", &[], sans_style, None));
    let _ = lend(&mut sibling, || measure("Font add probe", &[], sans_style, None));
    assert_eq!(sibling.shaped, 0, "sibling must hit warm scalar cache before font addition");
    let before_add = scope_of(&sibling);
    let added = ts.add_static_font_bytes(PLEX);
    assert!(!added.is_empty());
    assert_ne!(scope_of(&sibling), before_add, "add_static_font_bytes must bump shared mutation_epoch");
    let _ = lend(&mut sibling, || measure("Font add probe", &[], sans_style, None));
    assert!(sibling.shaped > 0, "added font must invalidate sibling scalar cache");

    // 4. set_pretty_wrap invalidates immediately (restored via Drop guard).
    {
        let orig = crate::pretty_wrap();
        let _restore = PrettyWrapRestore(orig);
        let mut sib_pw = TextSystem::new_with_shared_default(&shared, ("Inter", "Inter"));
        let _ = lend(&mut ts, || measure("Pretty wrap probe", &[], sans_style, Some(120.0)));
        let _ = lend(&mut sib_pw, || measure("Pretty wrap probe", &[], sans_style, Some(120.0)));
        assert_eq!(sib_pw.shaped, 0, "sibling must hit warm scalar cache before set_pretty_wrap");
        let before_pw = scope_of(&sib_pw);
        crate::set_pretty_wrap(!orig);
        assert_ne!(scope_of(&sib_pw), before_pw, "set_pretty_wrap must change scope");
        let _ = lend(&mut sib_pw, || measure("Pretty wrap probe", &[], sans_style, Some(120.0)));
        assert!(sib_pw.shaped > 0, "set_pretty_wrap must miss stale scalar cache");
    }

    // 5. with_families and with_fonts guards do not mix stale widths.
    {
        let base = crate::fonts::default_fonts::DEFAULT_FONTS;
        let with_plex = [base[0], base[1], base[2], PLEX];
        let _g_fonts = with_fonts(&with_plex, ("Inter", "Inter"));
        let w_inter = measure("iiiiiiiiii", &[], mono_style, None).0;
        {
            let _g_fam = with_families("Inter", "IBM Plex Mono");
            let w_plex = measure("iiiiiiiiii", &[], mono_style, None).0;
            assert_ne!(w_inter.to_bits(), w_plex.to_bits(), "with_families must invalidate cache");
        }
        let w_restored = measure("iiiiiiiiii", &[], mono_style, None).0;
        assert_eq!(w_inter.to_bits(), w_restored.to_bits(), "dropping with_families restores width");
    }

    // 6. FontConfig isolated TextSystems never share scope with shared or other isolated systems.
    let mut iso_a = TextSystem::with_config(FontConfig::new().families("Inter", "Inter").system_fonts(false));
    let mut iso_b = TextSystem::with_config(FontConfig::new().families("Inter", "Inter").system_fonts(false));
    assert_ne!(scope_of(&iso_a), scope_of(&iso_b));
    let _ = lend(&mut iso_a, || measure("Isolated probe", &[], sans_style, None));
    let iso_b_shaped = iso_b.shaped;
    let _ = lend(&mut iso_b, || measure("Isolated probe", &[], sans_style, None));
    assert!(iso_b.shaped > iso_b_shaped, "isolated TextSystem must not read another system's cache");
}

#[test]
fn rest_reclaims_cache_and_bounds_stay_enforced() {
    clear_cache();
    let style = TextStyle::new(14.0, 400.0);
    let mut cache = MeasureCache::default();
    let meta = MeasureKey {
        kind: MeasureKind::Measure,
        max_width_bits: None,
        options_bits: encode_options(RichLayoutOptions::default()),
        language: None,
        style: StyleKey::from(style),
    };
    for i in 0..MAX_ENTRIES + 64 {
        let s = format!("row-{i}");
        let h = MeasureCache::hash_key(&s, meta);
        cache.insert(h, &s, meta, (i as f32, 18.0));
    }
    assert!(cache.entries.len() > 0 && cache.entries.len() <= MAX_ENTRIES);
    assert!(cache.order.len() <= MAX_ENTRIES);
    assert!(cache.heap_bytes() <= MAX_BYTES, "heap_bytes {} exceeded MAX_BYTES", cache.heap_bytes());
    assert_eq!(cache.lease.bytes(), cache.heap_bytes(), "CACHES_GAUGE must match exact heap_bytes without double-counting");
    assert_eq!(cache.get(MeasureCache::hash_key("row-0", meta), "row-0", meta), None);
    let newest = format!("row-{}", MAX_ENTRIES + 63);
    assert_eq!(cache.get(MeasureCache::hash_key(&newest, meta), &newest, meta), Some(((MAX_ENTRIES + 63) as f32, 18.0)));

    let huge = "x".repeat(MAX_BYTES);
    let huge_h = MeasureCache::hash_key(&huge, meta);
    cache.insert(huge_h, &huge, meta, (999.0, 18.0));
    assert_eq!(cache.get(huge_h, &huge, meta), None);
    assert!(cache.heap_bytes() <= MAX_BYTES);

    // Scope change during a miss must discard the result instead of caching it.
    clear_cache();
    let shared = crate::system::shared_fonts::SharedDefaultFonts::new();
    let mut ts = TextSystem::new_with_shared_default(&shared, ("Inter", "ui-monospace"));
    let out = get_or_measure(&mut ts, MeasureKind::Measure, "mid-miss", style, None, RichLayoutOptions::default(), |t| {
        let _ = t.set_families("Inter", "Inter");
        (42.0, 18.0)
    });
    assert_eq!(out, (42.0, 18.0));
    assert_eq!(cache_len_for_test(), 0, "scope change during miss must discard insertion");

    let _guard = with_fonts(&[], ("Inter", "ui-monospace"));
    let _ = measure("Before rest", &[], style, None);
    assert!(cache_len_for_test() > 0);
    assert!(cache_gauge_bytes_for_test() > 0);
    rest();
    assert_eq!(cache_len_for_test(), 0, "measure::rest must drop cached entries");
    assert_eq!(cache_gauge_bytes_for_test(), 0, "measure::rest must release CACHES_GAUGE lease");
}

#[test]
fn tombstone_churn_and_oversized_table_compact_without_draining_to_zero() {
    let style = TextStyle::new(14.0, 400.0);
    let mut cache = MeasureCache::default();
    let meta = MeasureKey {
        kind: MeasureKind::Measure,
        max_width_bits: None,
        options_bits: encode_options(RichLayoutOptions::default()),
        language: None,
        style: StyleKey::from(style),
    };
    let max_cap = max_map_cap();
    assert!(max_cap > 0);
    assert_eq!(cache.evict_oldest(0), None, "evict_oldest terminates cleanly on empty cache");

    // Repeated insert + eviction churn around `max_cap` builds tombstones; `entries` must compact
    // instead of growing past `MAX_MAP_BYTES` and draining every live entry to zero.
    for i in 0..max_cap.saturating_mul(2) {
        let s = format!("k-{i}");
        let h = MeasureCache::hash_key(&s, meta);
        cache.insert(h, &s, meta, (i as f32, 16.0));
        if i % 7 == 6 {
            assert!(cache.evict_oldest(h).is_some());
        }
        assert!(cache.entries.len() > 0, "cache drained to zero at step {i}");
        assert!(
            hashbrown_map_bytes(cache.entries.capacity(), SLOT_BYTES) <= MAX_MAP_BYTES,
            "map_bytes exceeded MAX_MAP_BYTES at step {i}",
        );
        assert!(cache.heap_bytes() <= MAX_BYTES, "heap_bytes exceeded MAX_BYTES at step {i}");
    }

    // Even if the backing table was already grown past `MAX_MAP_BYTES` while `len < max_cap`,
    // `enforce_budget` shrinks it back while keeping the newest entries live.
    if cache.entries.len() >= max_cap {
        assert!(cache.evict_oldest(0).is_some());
    }
    let sentinel = "sentinel-newest";
    let sentinel_h = MeasureCache::hash_key(sentinel, meta);
    cache.entries.reserve(max_cap.saturating_mul(2));
    cache.insert(sentinel_h, sentinel, meta, (7.0, 16.0));
    assert!(cache.entries.len() > 0);
    assert!(hashbrown_map_bytes(cache.entries.capacity(), SLOT_BYTES) <= MAX_MAP_BYTES);
    assert!(cache.heap_bytes() <= MAX_BYTES);
    assert_eq!(cache.get(sentinel_h, sentinel, meta), Some((7.0, 16.0)));

    // An oversized empty table drops its backing allocation cleanly.
    let mut empty = MeasureCache::default();
    empty.entries.reserve(max_cap.saturating_mul(2));
    empty.enforce_budget(0);
    assert_eq!(empty.entries.capacity(), 0);
    assert_eq!(empty.heap_bytes(), 0);
}

#[test]
fn admissible_large_entry_after_short_churn_stays_cached() {
    let style = TextStyle::new(14.0, 400.0);
    let mut cache = MeasureCache::default();
    let meta = MeasureKey {
        kind: MeasureKind::Measure,
        max_width_bits: None,
        options_bits: encode_options(RichLayoutOptions::default()),
        language: None,
        style: StyleKey::from(style),
    };
    for i in 0..400 {
        let s = format!("s-{i}");
        let h = MeasureCache::hash_key(&s, meta);
        cache.insert(h, &s, meta, (i as f32, 16.0));
    }

    let big = "a".repeat(64_000);
    assert!(
        big.len() + SLOT_BYTES + size_of::<u64>() <= MAX_BYTES / 2,
        "64,000-byte entry must remain admissible",
    );
    let big_h = MeasureCache::hash_key(&big, meta);
    cache.insert(big_h, &big, meta, (640.0, 16.0));
    assert!(cache.entries.contains_key(&big_h), "admissible 64,000-byte entry must remain cached");
    assert!(cache.heap_bytes() <= MAX_BYTES, "heap_bytes {} exceeded MAX_BYTES", cache.heap_bytes());
    assert_eq!(cache.lease.bytes(), cache.heap_bytes());
    assert_eq!(cache.get(big_h, &big, meta), Some((640.0, 16.0)));
    assert!(cache.heap_bytes() <= MAX_BYTES);

    // Even a maximal admissible entry (and `last` growth overshoot) stays cached without
    // exceeding `MAX_BYTES`.
    let max_len = (MAX_BYTES / 2).saturating_sub(SLOT_BYTES).saturating_sub(size_of::<u64>());
    let max_text = "b".repeat(max_len);
    let max_h = MeasureCache::hash_key(&max_text, meta);
    cache.insert(max_h, &max_text, meta, (655.0, 16.0));
    assert!(cache.entries.contains_key(&max_h), "maximal admissible entry must remain cached");
    assert!(cache.heap_bytes() <= MAX_BYTES, "heap_bytes {} exceeded MAX_BYTES", cache.heap_bytes());
    assert_eq!(cache.get(max_h, &max_text, meta), Some((655.0, 16.0)));
    assert!(cache.entries.contains_key(&max_h));
    assert!(cache.heap_bytes() <= MAX_BYTES);
}

#[test]
fn non_finite_styles_max_widths_and_scales_hit_cache_and_stay_finite() {
    clear_cache();
    let shared = crate::system::shared_fonts::SharedDefaultFonts::new();
    let mut ts = TextSystem::new_with_shared_default(&shared, ("Inter", "Inter"));
    let mut ts_b = TextSystem::new_with_shared_default(&shared, ("Inter", "Inter"));
    let base = TextStyle::new(14.0, 400.0);
    let _ = lend(&mut ts, || measure("warmup", &[], base, None));
    clear_cache();

    let nan_a = f32::NAN;
    let nan_b = f32::from_bits(0x7fc0_0001);
    let neg_nan = f32::from_bits(0xffc0_0042);

    // Distinct NaN payloads across style fields and max_width collapse to one canonical cache key.
    let style_nan_a = TextStyle::new(nan_a, nan_a).lh(nan_a).tracking(nan_a).optical_size(nan_a);
    let style_nan_b = TextStyle::new(nan_b, nan_b).lh(nan_b).tracking(nan_b).optical_size(nan_b);
    let style_nan_c = TextStyle::new(neg_nan, nan_a).lh(nan_b).tracking(neg_nan).optical_size(neg_nan);
    let opts = RichLayoutOptions::default();
    let mut calls = 0usize;
    let first = get_or_measure(&mut ts, MeasureKind::Measure, "nan-probe", style_nan_a, Some(nan_a), opts, |_| {
        calls += 1;
        (12.0, 18.0)
    });
    let second = get_or_measure(&mut ts, MeasureKind::Measure, "nan-probe", style_nan_b, Some(nan_b), opts, |_| {
        calls += 1;
        (99.0, 99.0)
    });
    let third = get_or_measure(&mut ts, MeasureKind::Measure, "nan-probe", style_nan_c, Some(neg_nan), opts, |_| {
        calls += 1;
        (88.0, 88.0)
    });
    assert_eq!((first, second, third), ((12.0, 18.0), (12.0, 18.0), (12.0, 18.0)));
    assert_eq!(calls, 1, "distinct NaN payloads must share one MeasureCache entry");

    // Displace `last` with another key and verify `entries` lookup still hits on NaN equality.
    let _ = get_or_measure(&mut ts, MeasureKind::Measure, "other", base, Some(f32::INFINITY), opts, |_| {
        calls += 1;
        (20.0, 16.0)
    });
    let from_map = get_or_measure(&mut ts, MeasureKind::Measure, "nan-probe", style_nan_b, Some(nan_a), opts, |_| {
        calls += 1;
        (77.0, 77.0)
    });
    assert_eq!(from_map, first);
    assert_eq!(calls, 2, "NaN key must hit MeasureCache::entries after last-slot eviction");

    // -0.0 and +0.0 across all float fields and max_width match and hash identically.
    let pos_zero = TextStyle::new(0.0, 0.0).lh(0.0).tracking(0.0).optical_size(0.0);
    let neg_zero = TextStyle::new(-0.0, -0.0).lh(-0.0).tracking(-0.0).optical_size(-0.0);
    assert_eq!(StyleKey::from(pos_zero), StyleKey::from(neg_zero));
    let k_pos = MeasureKey { kind: MeasureKind::Measure, max_width_bits: normalize_max_width(Some(0.0)), options_bits: 0, language: None, style: StyleKey::from(pos_zero) };
    let k_neg = MeasureKey { kind: MeasureKind::Measure, max_width_bits: normalize_max_width(Some(-0.0)), options_bits: 0, language: None, style: StyleKey::from(neg_zero) };
    assert_eq!(k_pos, k_neg);
    assert_eq!(MeasureCache::hash_key("z", k_pos), MeasureCache::hash_key("z", k_neg));
    assert_ne!(normalize_max_width(None), normalize_max_width(Some(nan_a)));
    assert_eq!(normalize_max_width(Some(nan_a)), normalize_max_width(Some(nan_b)));
    assert_ne!(normalize_max_width(Some(f32::INFINITY)), normalize_max_width(Some(f32::NEG_INFINITY)));

    let z_before = calls;
    let _ = get_or_measure(&mut ts, MeasureKind::Measure, "zero", pos_zero, Some(0.0), opts, |_| { calls += 1; (5.0, 5.0) });
    let _ = get_or_measure(&mut ts, MeasureKind::Measure, "zero", neg_zero, Some(-0.0), opts, |_| { calls += 1; (6.0, 6.0) });
    assert_eq!(calls, z_before + 1, "-0.0 and +0.0 must share one MeasureCache entry");

    // Non-float and optical-size fields remain distinct in StyleKey.
    assert_ne!(StyleKey::from(base.optical_sizing(OpticalSize::Auto)), StyleKey::from(base.optical_sizing(OpticalSize::FontDefault)));
    assert_ne!(StyleKey::from(base), StyleKey::from(base.italic()));
    assert_ne!(StyleKey::from(base), StyleKey::from(base.mono()));
    assert_ne!(StyleKey::from(base), StyleKey::from(base.variations("'wght' 500")));
    assert_ne!(StyleKey::from(base), StyleKey::from(base.features("'tnum' 1")));

    // End-to-end `measure` with Some(NaN) max_width stays finite and hits cache across NaN payloads.
    clear_cache();
    let m_nan = lend(&mut ts, || measure("Hello", &[], base, Some(nan_a)));
    assert!(m_nan.0.is_finite() && m_nan.1.is_finite());
    assert!(cache_len_for_test() > 0, "Some(NaN) max_width must populate MeasureCache");
    let shaped_before = ts_b.shaped;
    let m_nan2 = lend(&mut ts_b, || measure("Hello", &[], base, Some(nan_b)));
    assert_eq!(ts_b.shaped, shaped_before, "repeated NaN max_width must hit MeasureCache");
    assert_eq!((m_nan.0.to_bits(), m_nan.1.to_bits()), (m_nan2.0.to_bits(), m_nan2.1.to_bits()));

    // TextSystem::measure treats non-finite and non-positive scales as 1.0 and stays finite.
    let expected = ts.measure("Scale check", base, 1.0);
    assert!(expected.0.is_finite() && expected.1.is_finite());
    for bad_scale in [0.0, -0.0, -2.0, nan_a, nan_b, f32::INFINITY, f32::NEG_INFINITY] {
        let got = ts.measure("Scale check", base, bad_scale);
        assert!(got.0.is_finite() && got.1.is_finite(), "non-finite measure for scale={bad_scale:?}");
        assert_eq!((got.0.to_bits(), got.1.to_bits()), (expected.0.to_bits(), expected.1.to_bits()));
    }
}

#[test]
fn cached_measure_config_hash_invalidates_and_get_tracks_last_capacity_changes() {
    let mut ts = TextSystem::with_config(FontConfig::new().families("Inter", "Inter").system_fonts(false));
    assert!(ts.measure_config.get().is_none());
    let h0 = ts.measure_config_hash();
    assert!(ts.measure_config.get().is_some());
    assert_eq!(ts.measure_config_hash(), h0);

    // `lazy_pua_reg_epoch` and `has_embedded_inter` can change without bumping `invalidation_epoch`;
    // both must still invalidate the cached fingerprint.
    let inv0 = ts.font_state.invalidation_epoch;
    ts.font_state.lazy_pua_reg_epoch = ts.font_state.lazy_pua_reg_epoch.wrapping_add(1);
    assert_eq!(ts.font_state.invalidation_epoch, inv0);
    let h1 = ts.measure_config_hash();
    assert_ne!(h1, h0, "lazy_pua_reg_epoch must invalidate cached measure_config_hash");

    ts.font_state.has_embedded_inter = !ts.font_state.has_embedded_inter;
    let h2 = ts.measure_config_hash();
    assert_ne!(h2, h1, "has_embedded_inter must invalidate cached measure_config_hash");

    ts.apply_emoji_family(Some("Twemoji"));
    let h3 = ts.measure_config_hash();
    assert_ne!(h3, h2, "invalidation_epoch bump must invalidate cached measure_config_hash");

    // `MeasureCache::get` keeps `lease` synced when `last.text` shrinks, stays flat, or grows.
    let mut cache = MeasureCache::default();
    let meta = MeasureKey {
        kind: MeasureKind::Measure,
        max_width_bits: None,
        options_bits: 0,
        language: None,
        style: StyleKey::from(TextStyle::new(14.0, 400.0)),
    };
    let short = "hi";
    let short_h = MeasureCache::hash_key(short, meta);
    let short2 = "ok";
    let short2_h = MeasureCache::hash_key(short2, meta);
    let long = "x".repeat(512);
    let long_h = MeasureCache::hash_key(&long, meta);
    cache.insert(short_h, short, meta, (10.0, 16.0));
    cache.insert(short2_h, short2, meta, (12.0, 16.0));
    cache.insert(long_h, &long, meta, (512.0, 16.0));
    assert_eq!(cache.lease.bytes(), cache.heap_bytes());

    assert_eq!(cache.get(short_h, short, meta), Some((10.0, 16.0)));
    assert_eq!(cache.lease.bytes(), cache.heap_bytes(), "shrink on hit must sync gauge");
    assert_eq!(cache.get(short2_h, short2, meta), Some((12.0, 16.0)));
    assert_eq!(cache.lease.bytes(), cache.heap_bytes(), "same-capacity hit keeps gauge exact");
    assert_eq!(cache.get(long_h, &long, meta), Some((512.0, 16.0)));
    assert_eq!(cache.lease.bytes(), cache.heap_bytes(), "grow on hit must sync gauge");
    assert!(cache.heap_bytes() <= MAX_BYTES);
}
