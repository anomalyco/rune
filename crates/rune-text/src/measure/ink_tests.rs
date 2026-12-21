use super::*;

#[test]
fn ink_sits_inside_the_box_and_spaces_have_none() {
    let style = TextStyle::new(12.0, 400.0).lh(16.0);
    let (w, h) = super::super::measure("H", &[], style, None);
    let h_ink = ink("H", style).expect("H draws");
    let [x, y, iw, ih] = h_ink.bounds;
    assert!(x >= 0.0 && y >= 0.0 && x + iw <= w && y + ih <= h, "{h_ink:?} in {w}×{h}");
    assert!(ih > 7.0 && ih < 10.0, "an H is about cap height: {ih}");
    let [cx, _] = h_ink.centre();
    assert!((h_ink.mass[0] - cx).abs() < 0.2, "H is symmetric: {h_ink:?}");
    assert_eq!(ink(" ", style), None);
}

#[test]
fn a_wider_word_has_wider_ink() {
    let style = TextStyle::new(12.0, 400.0);
    assert!(ink("HH", style).unwrap().bounds[2] > ink("H", style).unwrap().bounds[2] * 1.8);
}

#[test]
fn the_cache_stays_bounded_in_entries_and_bytes() {
    let style = StyleKey::from(TextStyle::new(12.0, 400.0));
    let mut cache = Cache::default();
    for i in 0..MAX_ENTRIES + 50 {
        let text = format!("t{i}");
        cache.insert(Cache::key(&text, style), &text, style, None);
    }
    assert_eq!(cache.entries.len(), MAX_ENTRIES);
    assert_eq!(cache.order.len(), MAX_ENTRIES);
    assert_eq!(cache.get(Cache::key("t0", style), "t0", style), None, "the oldest went");
    let last = format!("t{}", MAX_ENTRIES + 49);
    assert_eq!(cache.get(Cache::key(&last, style), &last, style), Some(None), "the newest stays");

    let long = "x".repeat(MAX_BYTES / 8);
    for i in 0..16 {
        let text = format!("{long}{i}");
        cache.insert(Cache::key(&text, style), &text, style, None);
    }
    assert!(cache.bytes <= MAX_BYTES, "{} bytes", cache.bytes);
    assert_eq!(cache.bytes, cache.entries.values().map(Entry::bytes).sum::<usize>());
    let huge = "x".repeat(MAX_BYTES);
    cache.insert(Cache::key(&huge, style), &huge, style, None);
    assert_eq!(cache.get(Cache::key(&huge, style), &huge, style), None, "one text over the budget isn't kept");
}

#[test]
fn a_hit_checks_the_text_and_style_not_only_the_hash() {
    let style = StyleKey::from(TextStyle::new(12.0, 400.0));
    let mut cache = Cache::default();
    let ink = Some(TextInk { bounds: [1.0, 2.0, 3.0, 4.0], mass: [2.0, 3.0] });
    cache.insert(7, "H", style, ink);
    assert_eq!(cache.get(7, "H", style), Some(ink));
    assert_eq!(cache.get(7, "I", style), None);
    assert_eq!(cache.get(7, "H", StyleKey::from(TextStyle::new(13.0, 400.0))), None);
    cache.insert(7, "I", style, None);
    assert_eq!(cache.get(7, "H", style), None, "colliding insert must replace prior L1 slot");
    assert_eq!((cache.get(7, "I", style), cache.entries.len(), cache.order.len()), (Some(None), 1, 1));
}

#[test]
fn two_slot_last_ring_keeps_alternating_styles_hot_and_canonicalizes_floats() {
    let a = StyleKey::from(TextStyle::new(12.0, 400.0));
    let b = StyleKey::from(TextStyle::new(24.0, 400.0));
    let c = StyleKey::from(TextStyle::new(36.0, 400.0));
    let ka = Cache::key("H", a);
    let kb = Cache::key("H", b);
    let kc = Cache::key("H", c);
    let ia = Some(TextInk { bounds: [0.0, 0.0, 6.0, 8.0], mass: [3.0, 4.0] });
    let ib = Some(TextInk { bounds: [0.0, 0.0, 12.0, 16.0], mass: [6.0, 8.0] });
    let mut cache = Cache::default();
    cache.insert(ka, "H", a, ia);
    cache.insert(kb, "H", b, ib);
    // Clearing `entries` verifies alternating reads hit purely from the 2-slot L1 ring.
    cache.entries.clear();
    cache.bytes = 0;
    for _ in 0..4 {
        assert_eq!(cache.get(ka, "H", a), Some(ia));
        assert_eq!(cache.get(kb, "H", b), Some(ib));
    }
    // `b` was just hit, so `c` evicts the LRU slot (`a`) and keeps `b` warm.
    cache.insert(kc, "H", c, None);
    cache.entries.clear();
    cache.bytes = 0;
    assert_eq!(cache.get(kb, "H", b), Some(ib));
    assert_eq!(cache.get(kc, "H", c), Some(None));
    assert_eq!(cache.get(ka, "H", a), None);

    // -0.0/+0.0 and distinct NaN payloads match via `StyleKey`.
    let z_pos = StyleKey::from(TextStyle::new(0.0, -0.0));
    let z_neg = StyleKey::from(TextStyle::new(-0.0, 0.0));
    assert_eq!(z_pos, z_neg);
    assert_eq!(Cache::key("z", z_pos), Cache::key("z", z_neg));
    let n1 = StyleKey::from(TextStyle::new(f32::NAN, 400.0));
    let n2 = StyleKey::from(TextStyle::new(f32::from_bits(0x7fc0_0001), 400.0));
    assert_eq!(n1, n2);
    assert_eq!(Cache::key("n", n1), Cache::key("n", n2));
}

#[test]
fn ink_invalidates_when_lent_non_isolated_text_epoch_advances() {
    let style = TextStyle::new(14.0, 400.0);
    let mut ts = crate::TextSystem::new_local(&[], ("Inter", "IBM Plex Mono"));
    assert!(!ts.is_isolated(), "test targets live non-isolated window TextSystem");

    let (ep0, first) =
        super::super::lend(&mut ts, || (super::super::metrics_stamp(), ink("H", style)));
    assert!(ep0.is_some());
    assert!(first.is_some());
    let ep_same = super::super::lend(&mut ts, super::super::metrics_stamp);
    assert_eq!(ep0, ep_same);

    // Simulates async fallback arrival (`follow_async_fallbacks` calls `drop_shaped()`).
    ts.drop_shaped();
    let (ep1, after) =
        super::super::lend(&mut ts, || (super::super::metrics_stamp(), ink("H", style)));
    assert!(ep1.is_some());
    assert_ne!(ep0, ep1, "metrics_stamp must advance when lent non-isolated text_epoch bumps");
    assert_eq!(first, after);
}

#[test]
fn ink_shares_cache_across_siblings_skips_unresolved_and_clears_on_rest() {
    use super::super::{lend, metrics_stamp, rest};

    let style = TextStyle::new(14.0, 400.0);
    let shared = crate::system::shared_fonts::SharedDefaultFonts::new();
    let mut ts_a = crate::TextSystem::new_with_shared_default(&shared, ("Inter", "Inter"));
    let mut ts_b = crate::TextSystem::new_with_shared_default(&shared, ("Inter", "Inter"));
    let _ = lend(&mut ts_a, || ink("A", style));
    clear_cache();

    let (stamp_a, first) = lend(&mut ts_a, || (metrics_stamp(), ink("H", style)));
    let stamp_a = stamp_a.expect("resolved shared system must yield a stamp");
    let shaped_b = ts_b.shaped;
    let (stamp_b, second) = lend(&mut ts_b, || (metrics_stamp(), ink("H", style)));
    assert_eq!(stamp_b, Some(stamp_a), "siblings with identical shared scope must share a stamp");
    assert_eq!(ts_b.shaped, shaped_b, "sibling must hit warm ink cache without reshaping");
    assert_eq!(first, second);

    ts_b.apply_emoji_family(Some("Twemoji"));
    let stamp_b2 = lend(&mut ts_b, metrics_stamp).expect("stamp after config change");
    assert_ne!(stamp_b2, stamp_a, "per-instance shaping config change must update stamp");

    let mut iso = crate::TextSystem::with_config(
        crate::FontConfig::new().families("Inter", "Inter").system_fonts(false),
    );
    let iso_stamp = lend(&mut iso, metrics_stamp).expect("isolated system must yield a stamp");
    assert_ne!(iso_stamp, stamp_a, "isolated and shared stamps must never collide");
    iso.font_state.has_unresolved_fallback = true;
    assert_eq!(lend(&mut iso, metrics_stamp), None, "unresolved fallback must suppress stamp");
    let len_before = cache_len_for_test();
    assert!(lend(&mut iso, || ink("W", style)).is_some());
    assert_eq!(cache_len_for_test(), len_before, "unresolved fallback must skip ink cache insert");

    assert!(cache_len_for_test() > 0);
    rest();
    assert_eq!(cache_len_for_test(), 0, "measure::rest must clear ink cache");
}

#[test]
fn ink_and_metrics_stamp_invalidate_on_shared_fallback_and_collection_mutations() {
    use super::super::{lend, metrics_stamp};

    const PLEX: &[u8] = include_bytes!("../../../rune/assets/IBMPlexMono-Regular.ttf");

    let style = TextStyle::new(14.0, 400.0);
    let shared = crate::system::shared_fonts::SharedDefaultFonts::new();
    let mut w1 = crate::TextSystem::new_with_shared_default(&shared, ("Inter", "Inter"));
    let mut w2 = crate::TextSystem::new_with_shared_default(&shared, ("Inter", "Inter"));
    let _ = lend(&mut w1, || ink("A", style));
    clear_cache();

    let (s0, _) = lend(&mut w1, || (metrics_stamp(), ink("H", style)));
    assert!(s0.is_some());
    let shaped_w2 = w2.shaped;
    assert_eq!(lend(&mut w2, metrics_stamp), s0);
    assert!(lend(&mut w2, || ink("H", style)).is_some());
    assert_eq!(w2.shaped, shaped_w2, "sibling must hit warm ink cache before fallback arrival");

    // 1. Async fallback arrival on `w1` invalidates `w2` even without calling `follow_async_fallbacks` on `w2`.
    let blob = crate::fonts::blob::FontBlob::from_static(PLEX);
    w1.push_installed_family_for_test(
        "AsyncInkProbe".to_owned(),
        vec![(std::path::PathBuf::from("async-ink-probe.ttf"), blob)],
    );
    assert!(w1.follow_async_fallbacks(), "w1 must apply async fallback");
    let shaped_w2 = w2.shaped;
    let (s1, _) = lend(&mut w2, || (metrics_stamp(), ink("H", style)));
    assert!(s1.is_some());
    assert_ne!(s1, s0, "async fallback arrival on shared sibling must advance metrics_stamp");
    assert!(w2.shaped > shaped_w2, "async fallback arrival on shared sibling must invalidate cached ink");

    // Direct shared mutations below bypass `w2`'s per-window `layouts` cache, so `ink` can miss
    // `CACHE` and still reuse the cached `"H"` layout without incrementing `w2.shaped`.
    // Overwrite the active `"H"` entry with a `None` sentinel before each mutation so a stale
    // `CACHE` hit is directly observable.
    let prime_stale_ink = |ts: &mut crate::TextSystem| {
        assert!(lend(ts, || ink("H", style)).is_some());
        let style_key = StyleKey::from(style);
        CACHE.with_borrow_mut(|c| {
            assert_eq!(c.scope, Some(scope_of(ts)));
            c.insert(Cache::key("H", style_key), "H", style_key, None);
        });
        assert!(lend(ts, || ink("H", style)).is_none());
    };

    // 2. Direct `FontCollection` fallback mutation invalidates even when `SharedCollectionState::mutation_epoch` stays flat.
    prime_stale_ink(&mut w2);
    let shared_ep_before = shared.state.mutation_epoch();
    let inter_id = w1.font_state.fonts.family_id("Inter").expect("Inter family present");
    let key = crate::fonts::locale::FallbackKey::new(
        crate::fonts::locale::Script::from_bytes(*b"Zyyy"),
        None,
    );
    let _ = w1.font_state.fonts.append_fallbacks(key, [inter_id]);
    assert_eq!(shared.state.mutation_epoch(), shared_ep_before);
    let (s2, ink2) = lend(&mut w2, || (metrics_stamp(), ink("H", style)));
    assert!(s2.is_some());
    assert_ne!(s2, s1, "FontCollection::mutation_epoch alone must advance metrics_stamp");
    assert!(ink2.is_some(), "FontCollection::mutation_epoch alone must invalidate cached ink");

    // 3. Shared `FamilyAliases` insertion alone invalidates both stamp and cached ink.
    prime_stale_ink(&mut w2);
    assert!(w1.font_state.family_aliases.record_requested(
        &w1.font_state.fonts,
        "RuneInkAliasProbe",
        &[inter_id],
    ));
    let (s3, ink3) = lend(&mut w2, || (metrics_stamp(), ink("H", style)));
    assert!(s3.is_some());
    assert_ne!(s3, s2, "shared FamilyAliases insertion must advance metrics_stamp");
    assert!(ink3.is_some(), "shared FamilyAliases insertion must invalidate cached ink");
}

#[test]
fn metrics_stamp_returns_none_when_called_reentrantly() {
    use super::super::{lend, metrics_stamp, stream_line_metrics_with};

    let style = TextStyle::new(14.0, 400.0);
    // Fallback `MEASURER` borrowed directly and via a streaming callback.
    with_text(|_| {
        assert_eq!(metrics_stamp(), None, "re-entrant metrics_stamp on MEASURER must return None");
    });
    let mut saw_line = false;
    stream_line_metrics_with(
        "hello",
        style,
        None,
        crate::RichLayoutOptions::default(),
        false,
        |_| {
            saw_line = true;
            assert_eq!(metrics_stamp(), None, "metrics_stamp inside stream callback must return None");
        },
    );
    assert!(saw_line);

    // Lent `TextSystem` borrowed.
    let mut ts = crate::TextSystem::with_config(
        crate::FontConfig::new().families("Inter", "Inter").system_fonts(false),
    );
    lend(&mut ts, || {
        assert!(metrics_stamp().is_some());
        with_text(|_| {
            assert_eq!(metrics_stamp(), None, "re-entrant metrics_stamp on LENT must return None");
        });
    });
}

#[test]
fn metrics_scope_stamp_tracks_sibling_shared_mutations_while_unresolved() {
    use super::super::{lend, metrics_invalidation_epoch, metrics_scope_stamp, metrics_stamp};

    if !crate::fonts::system_fonts::system_fonts_enabled() {
        return;
    }

    const PLEX: &[u8] = include_bytes!("../../../rune/assets/IBMPlexMono-Regular.ttf");

    let shared = crate::system::shared_fonts::SharedDefaultFonts::new();
    let mut w1 = crate::TextSystem::new_with_shared_default(&shared, ("Inter", "Inter"));
    let mut w2 = crate::TextSystem::new_with_shared_default(&shared, ("Inter", "Inter"));

    // 1. Purely additive bundled Inter inflation bumps `mutation_epoch` but not `metrics_invalidation_epoch`.
    #[cfg(not(target_arch = "wasm32"))]
    {
        use crate::fonts::default_fonts::BundledInterMask;
        let mut_before = shared.state.mutation_epoch();
        let inv_before = lend(&mut w2, metrics_invalidation_epoch).expect("invalidation epoch");
        assert!(
            shared.state.ensure_bundled_inter(&mut w1.font_state.fonts, BundledInterMask::MEDIUM_500),
            "first Medium500 inflation must register into shared collection",
        );
        assert!(shared.state.mutation_epoch() > mut_before);
        assert_eq!(
            lend(&mut w2, metrics_invalidation_epoch),
            Some(inv_before),
            "additive bundled Inter inflation must not advance metrics_invalidation_epoch",
        );
    }

    // 2. Unresolved `.notdef` on `w2` suppresses `metrics_stamp` while keeping a distinct, stable
    // `metrics_scope_stamp` that still advances on sibling shared mutations.
    let settled_w1 = lend(&mut w1, metrics_scope_stamp).expect("settled w1 scope stamp");
    w2.font_state.has_unresolved_fallback = true;
    assert_eq!(lend(&mut w2, metrics_stamp), None);
    let s0 = lend(&mut w2, metrics_scope_stamp).expect("unresolved w2 scope stamp");
    assert_ne!(s0, settled_w1);
    assert_eq!(lend(&mut w2, metrics_scope_stamp), Some(s0));
    let inv0 = lend(&mut w2, metrics_invalidation_epoch).expect("w2 invalidation epoch");

    w1.push_installed_family_for_test(
        "AsyncScopeProbeA".to_owned(),
        vec![(std::path::PathBuf::from("async-scope-probe-a.ttf"), crate::fonts::blob::FontBlob::from_static(PLEX))],
    );
    assert!(w1.follow_async_fallbacks(), "w1 must apply shared async fallback");
    assert_eq!(lend(&mut w2, metrics_stamp), None);
    let s1 = lend(&mut w2, metrics_scope_stamp).expect("updated w2 scope stamp");
    assert_ne!(s1, s0, "sibling async fallback arrival must advance unresolved metrics_scope_stamp");
    let inv1 = lend(&mut w2, metrics_invalidation_epoch).expect("updated w2 invalidation epoch");
    assert_ne!(inv1, inv0, "sibling async fallback arrival must advance metrics_invalidation_epoch");

    let shared_ep_before = shared.state.mutation_epoch();
    let inter_id = w1.font_state.fonts.family_id("Inter").expect("Inter family present");
    let key = crate::fonts::locale::FallbackKey::new(
        crate::fonts::locale::Script::from_bytes(*b"Zyyy"),
        None,
    );
    w1.font_state.fonts.append_fallbacks(key, [inter_id]);
    assert_eq!(shared.state.mutation_epoch(), shared_ep_before);
    let s2 = lend(&mut w2, metrics_scope_stamp).expect("collection-mutated w2 scope stamp");
    assert_ne!(s2, s1, "FontCollection::mutation_epoch alone must advance unresolved metrics_scope_stamp");

    assert!(w1.font_state.family_aliases.record_requested(
        &w1.font_state.fonts,
        "RuneScopeAliasProbe",
        &[inter_id],
    ));
    let s3 = lend(&mut w2, metrics_scope_stamp).expect("alias-mutated w2 scope stamp");
    assert_ne!(s3, s2, "shared FamilyAliases insertion must advance unresolved metrics_scope_stamp");

    // 3. Staggered `pending_installed` on `w2` also advances when `w1` installs another shared family.
    w2.font_state.has_unresolved_fallback = false;
    w2.font_state.pending_installed.insert("still-pending-scope".to_owned());
    assert_eq!(lend(&mut w2, metrics_stamp), None);
    let p0 = lend(&mut w2, metrics_scope_stamp).expect("pending w2 scope stamp");
    w1.push_installed_family_for_test(
        "AsyncScopeProbeB".to_owned(),
        vec![(std::path::PathBuf::from("async-scope-probe-b.ttf"), crate::fonts::blob::FontBlob::from_static(PLEX))],
    );
    assert!(w1.follow_async_fallbacks(), "w1 must apply second shared async fallback");
    let p1 = lend(&mut w2, metrics_scope_stamp).expect("updated pending w2 scope stamp");
    assert_ne!(p1, p0, "sibling fallback arrival must advance pending metrics_scope_stamp");

    // 4. Additive `invalidate_for_system_fallback` keeps `metrics_invalidation_epoch` flat on a
    // shared system (while full `drop_shaped` advances it), and re-entrancy returns `None`.
    w2.font_state.pending_installed.clear();
    let inv_before_fb = lend(&mut w2, metrics_invalidation_epoch).expect("pre-fallback epoch");
    w2.invalidate_for_system_fallback();
    assert_eq!(lend(&mut w2, metrics_invalidation_epoch), Some(inv_before_fb));
    w2.drop_shaped();
    assert_ne!(lend(&mut w2, metrics_invalidation_epoch), Some(inv_before_fb));
    lend(&mut w2, || {
        with_text(|_| {
            assert_eq!(metrics_scope_stamp(), None);
            assert_eq!(metrics_invalidation_epoch(), None);
        });
    });
}

#[test]
fn cjk_fallback_reorder_advances_invalidation_epoch_while_tail_append_does_not() {
    use std::path::PathBuf;

    if !crate::fonts::system_fonts::system_fonts_enabled() {
        return;
    }

    use super::super::{lend, metrics_invalidation_epoch};
    use crate::fonts::blob::FontBlob;
    use crate::fonts_tests::system_fonts::tests::make_test_font;

    let yahei = || FontBlob::from_vec(make_test_font("Microsoft YaHei Mock", &['中', '文'], false));
    let tail = || FontBlob::from_vec(make_test_font("Generic Tail CJK Mock", &['字', '体'], false));
    let jp = || FontBlob::from_vec(make_test_font("Noto Sans JP Mock", &['あ', 'い'], false));

    // 1. Shared non-isolated windows: first-time registration and pure tail append keep
    // `metrics_invalidation_epoch` flat; prepending a higher-priority Japanese font advances both.
    let shared = crate::system::shared_fonts::SharedDefaultFonts::new();
    let mut w1 = crate::TextSystem::new_with_shared_default(&shared, ("Inter", "ui-monospace"));
    let mut w2 = crate::TextSystem::new_with_shared_default(&shared, ("Inter", "ui-monospace"));
    let e0_w1 = lend(&mut w1, metrics_invalidation_epoch).expect("w1 epoch");
    let e0_w2 = lend(&mut w2, metrics_invalidation_epoch).expect("w2 epoch");

    assert!(w1.register_cjk_entries(vec![(PathBuf::from("cjk-inv-yahei.ttf"), yahei())]));
    assert_eq!(lend(&mut w1, metrics_invalidation_epoch), Some(e0_w1));
    assert_eq!(lend(&mut w2, metrics_invalidation_epoch), Some(e0_w2));

    assert!(w1.register_cjk_entries(vec![(PathBuf::from("cjk-inv-tail.ttf"), tail())]));
    assert_eq!(lend(&mut w1, metrics_invalidation_epoch), Some(e0_w1));
    assert_eq!(lend(&mut w2, metrics_invalidation_epoch), Some(e0_w2));

    assert!(w1.register_cjk_entries(vec![(PathBuf::from("cjk-inv-jp.ttf"), jp())]));
    assert_ne!(
        lend(&mut w1, metrics_invalidation_epoch),
        Some(e0_w1),
        "reordering an existing CJK fallback list must advance metrics_invalidation_epoch on w1",
    );
    assert_ne!(
        lend(&mut w2, metrics_invalidation_epoch),
        Some(e0_w2),
        "reordering an existing CJK fallback list must advance metrics_invalidation_epoch on sibling w2",
    );

    // 2. Isolated TextSystem: same prefix-preservation rule via local `invalidation_epoch`.
    let mut iso = crate::TextSystem::with_config(
        crate::FontConfig::new().families("Inter", "Inter").system_fonts(false),
    );
    let e0_iso = lend(&mut iso, metrics_invalidation_epoch).expect("iso epoch");
    assert!(iso.register_cjk_entries(vec![(PathBuf::from("cjk-inv-iso-yahei.ttf"), yahei())]));
    assert_eq!(lend(&mut iso, metrics_invalidation_epoch), Some(e0_iso));
    assert!(iso.register_cjk_entries(vec![(PathBuf::from("cjk-inv-iso-tail.ttf"), tail())]));
    assert_eq!(lend(&mut iso, metrics_invalidation_epoch), Some(e0_iso));
    assert!(iso.register_cjk_entries(vec![(PathBuf::from("cjk-inv-iso-jp.ttf"), jp())]));
    assert_ne!(
        lend(&mut iso, metrics_invalidation_epoch),
        Some(e0_iso),
        "reordering an existing CJK fallback list must advance isolated metrics_invalidation_epoch",
    );
}

#[test]
fn sync_cached_cjk_fallback_resolving_earlier_notdef_advances_invalidation_epoch() {
    use std::path::PathBuf;

    use super::super::{lend, metrics_invalidation_epoch};
    use crate::fonts::blob::FontBlob;
    use crate::fonts_tests::system_fonts::tests::make_test_font;

    if !crate::fonts::system_fonts::system_fonts_enabled() {
        return;
    }
    let shared = crate::system::shared_fonts::SharedDefaultFonts::new();
    let mut w = crate::TextSystem::new_with_shared_default(&shared, ("Inter", "ui-monospace"));
    let style = TextStyle::new(14.0, 400.0);

    // Pre-seed early `.notdef` state without relying on host CJK fonts (matching async_load_tests).
    w.font_state.fallbacks.cjk.push(Some("zh-CN".to_owned()));
    w.font_state.fallbacks.cjk.push(None);
    w.font_state.fallbacks.asked.extend("字体修复".chars());
    let inv0 = lend(&mut w, metrics_invalidation_epoch).expect("inv0");
    let early = w.layout_rich("字体修复issue", &[], style, 1.0, None);
    assert!(early.shaped.has_notdef);
    assert!(w.font_state.has_unresolved_fallback);

    // Loading an unrelated fallback covering no tracked `.notdef` glyph leaves the epoch flat
    // (preserving 1x cold scans on mixed CJK-notdef + emoji documents).
    let unrelated = FontBlob::from_vec(make_test_font("Mock Unrelated Symbol", &['✦'], false));
    assert!(w.font_state.with_shape_invalidation(|fs| {
        !fs.load_preloaded_fonts(vec![(PathBuf::from("mock-unrelated-symbol.ttf"), unrelated)]).is_empty()
    }));
    w.flush_font_effects();
    assert_eq!(lend(&mut w, metrics_invalidation_epoch), Some(inv0));

    // A later synchronous cached CJK hit covering the earlier `.notdef` glyphs must advance
    // `metrics_invalidation_epoch` so `wrap_rows` re-measures instead of caching stale `.notdef` metrics.
    let cjk = FontBlob::from_vec(make_test_font("Sync Mock CJK Resolve", &['字', '体', '修', '复', '中', '文'], false));
    assert!(w.font_state.apply_cached_cjk_entries(vec![(PathBuf::from("sync-mock-cjk-resolve.ttf"), cjk)]));
    w.flush_font_effects();
    assert_ne!(lend(&mut w, metrics_invalidation_epoch), Some(inv0));
    let reshaped = w.layout_rich("字体修复issue", &[], style, 1.0, None);
    assert!(!reshaped.shaped.has_notdef);

    // Batching two CJK loads via `with_deferred_cjk_register` (as in `load_cold_fallbacks`)
    // commits the ordered per-locale lists once without bumping the epoch on first registration.
    let shared_b = crate::system::shared_fonts::SharedDefaultFonts::new();
    let mut wb = crate::TextSystem::new_with_shared_default(&shared_b, ("Inter", "ui-monospace"));
    let inv_b0 = lend(&mut wb, metrics_invalidation_epoch).expect("inv_b0");
    let yu = FontBlob::from_vec(make_test_font("Yu Gothic Mock", &['中'], false));
    let yahei = FontBlob::from_vec(make_test_font("Microsoft YaHei Mock", &['文'], false));
    wb.with_deferred_cjk_register(|ts| {
        assert!(ts.font_state.fallbacks.cjk_register_deferred);
        assert!(ts.register_cjk_entries(vec![(PathBuf::from("batch-yu.ttf"), yu)]));
        assert!(ts.register_cjk_entries(vec![(PathBuf::from("batch-yahei.ttf"), yahei)]));
    });
    assert!(!wb.font_state.fallbacks.cjk_register_deferred);
    assert_eq!(lend(&mut wb, metrics_invalidation_epoch), Some(inv_b0));
    let yu_id = wb.font_state.fonts.family_id("Yu Gothic Mock").expect("Yu Gothic Mock");
    let yahei_id = wb.font_state.fonts.family_id("Microsoft YaHei Mock").expect("Microsoft YaHei Mock");
    let hani = crate::fonts::locale::Script::from_bytes(*b"Hani");
    let ja = crate::fonts::locale::Language::parse("ja").ok();
    assert_eq!(wb.font_state.fonts.fallback_families(crate::fonts::locale::FallbackKey::new(hani, None)), vec![yahei_id, yu_id]);
    assert_eq!(wb.font_state.fonts.fallback_families(crate::fonts::locale::FallbackKey::new(hani, ja.as_ref())), vec![yu_id, yahei_id]);

    // Unwinding inside `with_deferred_cjk_register` restores the flag without leaving it stuck.
    let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        wb.with_deferred_cjk_register(|ts| {
            ts.font_state.fallbacks.cjk_register_dirty = true;
            panic!("simulated panic during deferred CJK batch");
        });
    }));
    assert!(unwound.is_err());
    assert!(!wb.font_state.fallbacks.cjk_register_deferred);
    assert!(!wb.font_state.fallbacks.cjk_register_dirty);
}
