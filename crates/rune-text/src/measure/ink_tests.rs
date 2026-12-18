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
