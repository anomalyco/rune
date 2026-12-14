//! Parity and invalidation tests for `NoHash64` `KeyMap`, 64-slot direct-mapped `L1Cache`,
//! packed `TextStyle` hashing, and the plain `layout_rich` fast path.

use std::rc::Rc;

use parley::Alignment;
use rune_core::tok::{Family, OpticalSize, TextStyle};

use super::KeyMap;
use crate::layout::hash;
use crate::{Span, TextInput, TextSystem};

#[test]
fn no_hash_map_matches_fx_hash_map_across_layout_keys() {
    let mut fast: KeyMap<usize> = KeyMap::default();
    let mut fx: rustc_hash::FxHashMap<u64, usize> = rustc_hash::FxHashMap::default();
    let styles = [
        TextStyle::new(13.0, 400.0),
        TextStyle::new(15.0, 600.0).italic(),
        TextStyle::new(14.0, 400.0).mono(),
        TextStyle::new(14.0, 400.0).features("'tnum' 1"),
        TextStyle::new(16.0, 500.0).optical_sizing(OpticalSize::Fixed(20.0)),
    ];
    let mut idx = 0usize;
    for s in 0..200 {
        let text = format!("line-{s} quick brown fox 0123456789");
        for &style in &styles {
            let sk = hash::shape_key(&text, &[], style, 2.0, false, &[]);
            for mw in [None, Some(120.0), Some(360.0)] {
                let k = hash::break_key(
                    sk,
                    mw,
                    Alignment::Start,
                    None,
                    0.0,
                    crate::HangingIndent::None,
                );
                assert_eq!(fast.insert(k, idx), fx.insert(k, idx));
                idx += 1;
            }
        }
    }
    assert_eq!(fast.len(), fx.len());
    for (&k, &v) in &fx {
        assert_eq!(fast.get(&k), Some(&v));
    }
}

#[test]
fn packed_text_hash_distinguishes_fields_and_shares_color_only_spans() {
    let base = TextStyle::new(14.0, 400.0);
    let h0 = hash::text_hash("hello", &[], base, 1.0, None);
    let color_only = [Span::new(0, 5).color(rune_core::Color::BLACK)];
    assert_eq!(
        hash::text_hash("hello", &color_only, base, 1.0, None),
        h0,
        "color-only spans must share cache key with plain text"
    );
    let variants = [
        hash::text_hash("hello", &[], TextStyle::new(15.0, 400.0), 1.0, None),
        hash::text_hash("hello", &[], TextStyle::new(14.0, 600.0), 1.0, None),
        hash::text_hash("hello", &[], base.mono(), 1.0, None),
        hash::text_hash("hello", &[], base.family(Family::SystemMono), 1.0, None),
        hash::text_hash("hello", &[], base.family(Family::Named("Inter")), 1.0, None),
        hash::text_hash("hello", &[], base.italic(), 1.0, None),
        hash::text_hash("hello", &[], base.lh(20.0), 1.0, None),
        hash::text_hash("hello", &[], base.tracking(0.5), 1.0, None),
        hash::text_hash("hello", &[], base.variations("'wght' 550"), 1.0, None),
        hash::text_hash("hello", &[], base.features("'ss01' 1"), 1.0, None),
        hash::text_hash("hello", &[], base.optical_sizing(OpticalSize::FontDefault), 1.0, None),
        hash::text_hash("hello", &[], base.optical_sizing(OpticalSize::Fixed(18.0)), 1.0, None),
        hash::text_hash("hello", &[], base, 2.0, None),
        hash::text_hash("hello", &[], base, 1.0, Some(200.0)),
    ];
    for (i, &v) in variants.iter().enumerate() {
        assert_ne!(v, h0, "variant {i} collided with base hash");
    }
}

#[test]
fn l1_warm_cache_preserves_strong_count_and_invalidates_on_evict_font_and_language() {
    let mut ts = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0);
    let text = "Warm L1 layout hit test paragraph with ASCII words.";

    // First cold shape populates Cache + L1; dropping caller handle leaves strong_count == 1.
    let first = ts.layout_rich(text, &[], style, 1.0, Some(220.0));
    let ptr_first = Rc::as_ptr(&first);
    assert_eq!(ts.shaped, 1);
    drop(first);

    // Same-commit repeat hits L1 and returns the exact same Rc allocation without reshaping.
    let second = ts.layout_rich(text, &[], style, 1.0, Some(220.0));
    assert_eq!(Rc::as_ptr(&second), ptr_first);
    assert_eq!(ts.shaped, 1);
    // Cache holds 1 strong ref + `second` holds 1 strong ref => strong_count == 2 (L1 uses Weak!).
    assert_eq!(Rc::strong_count(&second), 2);
    drop(second);

    // Eviction via `end_commit` + `rest` drops the unheld layout and invalidates L1 cleanly.
    ts.end_commit();
    ts.end_commit();
    ts.rest();
    assert_eq!(ts.cached_layout_count(), 0);
    let after_rest = ts.layout_rich(text, &[], style, 1.0, Some(220.0));
    assert_eq!(ts.shaped, 2);
    drop(after_rest);

    // Font family change invalidates L1 and reshapes.
    let (old_sans, old_mono) = ts.families();
    let new_sans = format!("{old_sans}, sans-serif");
    let old_mono = old_mono.to_owned();
    assert!(ts.set_families(&new_sans, &old_mono));
    let after_font = ts.layout_rich(text, &[], style, 1.0, Some(220.0));
    assert_eq!(ts.shaped, 3);
    drop(after_font);

    // Language change invalidates L1 and reshapes.
    let ja = parley::fontique::Language::parse("ja").ok();
    assert!(ts.set_language(ja));
    let after_lang = ts.layout_rich(text, &[], style, 1.0, Some(220.0));
    assert_eq!(ts.shaped, 4);
    drop(after_lang);

    // Plain `layout_rich` fast path matches `layout_input` key and result bit-for-bit.
    let via_rich = ts.layout_rich(text, &[], style, 1.0, Some(220.0));
    let via_input = ts.layout_input(
        &TextInput::plain(text, &[], style),
        1.0,
        Some(220.0),
        Alignment::Start,
        crate::Keep::Cached,
    );
    assert_eq!(Rc::as_ptr(&via_rich), Rc::as_ptr(&via_input));
    assert_eq!(ts.shaped, 4);
}
#[test]
fn packed_style_hash_avoids_algebraic_float_lane_collisions() {
    let a = TextStyle::new(10.0, 400.0).lh(20.0);
    let b = TextStyle::new(22.5, 211.0).lh(20.0);
    assert_ne!(
        hash::text_hash("sample", &[], a, 1.0, None),
        hash::text_hash("sample", &[], b, 1.0, None),
        "distinct (size, weight) pairs must not collide"
    );
    // Sweep across combinations of (size, weight, lh, tracking) ensuring zero collisions.
    let mut seen = rustc_hash::FxHashSet::default();
    for size_i in 0..16 {
        let size = 10.0 + (size_i as f32) * 1.25;
        for weight_i in 0..8 {
            let weight = 200.0 + (weight_i as f32) * 100.0;
            for lh_i in 0..4 {
                let lh = 16.0 + (lh_i as f32) * 4.0;
                let style = TextStyle::new(size, weight).lh(lh);
                let h = hash::text_hash("collision sweep", &[], style, 1.0, None);
                assert!(
                    seen.insert(h),
                    "unexpected 64-bit hash collision for size={size} weight={weight} lh={lh}"
                );
            }
        }
    }
}

#[test]
fn layout_live_removal_keeps_shape_index_repair_intact_on_warm_hit() {
    let mut ts = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0);
    let text = "Surviving layout after layout_live moves another cached width must repair ShapeIndex.";

    // Cache two definite widths: hold `wide` so `narrow` is the unheld entry `shapes` points to.
    let wide = ts.layout_rich(text, &[], style, 1.0, Some(320.0));
    let narrow = ts.layout_rich(text, &[], style, 1.0, Some(160.0));
    drop(narrow);
    ts.end_commit();

    // `layout_live` moves `narrow` in place and removes the temporary unconstrained entry from
    // `layouts` and `shapes`, incrementing `evict_debt` so `wide` repairs `shapes` on warm hit.
    let _live = ts.layout_live(text, style, 1.0);
    let shaped_before = ts.shaped;

    // Warm hit on `wide` repairs `shapes[shape_key] = wide_key`.
    let hit = ts.layout_rich(text, &[], style, 1.0, Some(320.0));
    assert_eq!(Rc::as_ptr(&hit), Rc::as_ptr(&wide));
    assert_eq!(ts.shaped, shaped_before);

    // Next width change re-breaks from the repaired `shapes` entry with zero fresh shaping.
    let _mid = ts.layout_rich(text, &[], style, 1.0, Some(220.0));
    assert_eq!(ts.shaped, shaped_before);
}