//! Parity and invalidation tests for `NoHash64` `KeyMap`, 64-slot direct-mapped `L1Cache`,
//! packed `TextStyle` hashing, and the plain `layout_rich` fast path.

use std::rc::Rc;

use crate::Alignment;
use rune_core::tok::{Family, OpticalSize, TextStyle};

use super::KeyMap;
use crate::layout::hash;
use crate::{Span, TextInput, TextSystem};

#[test]
fn no_hash_map_matches_fx_hash_map_across_layout_keys() {
    let mut fast: KeyMap<usize> = KeyMap::default();
    let mut fx: rune_core::fx::FxHashMap<u64, usize> = rune_core::fx::FxHashMap::default();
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
        hash::text_hash(
            "hello",
            &[],
            base.optical_sizing(OpticalSize::FontDefault),
            1.0,
            None,
        ),
        hash::text_hash(
            "hello",
            &[],
            base.optical_sizing(OpticalSize::Fixed(18.0)),
            1.0,
            None,
        ),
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
    let ja = crate::Language::parse("ja").ok();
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
    let mut seen = rune_core::fx::FxHashSet::default();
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
    let text =
        "Surviving layout after layout_live moves another cached width must repair ShapeIndex.";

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

#[test]
fn direct_superseded_eviction_matches_full_retain_evicting_and_preserves_live_entries() {
    let style = TextStyle::new(14.0, 400.0);
    let mut direct = TextSystem::default();
    let mut fallback = TextSystem::default();

    // Populate 600 single-width layouts in both systems (promoted across 2 commits so SLRU keeps
    // them warm). On `fallback`, add one extra multi-width layout so `shapes.len() != layouts.len()`,
    // forcing `fallback` onto the full `retain_evicting` sweep while `direct` runs O(|superseded|).
    let texts: Vec<String> = (0..600)
        .map(|i| format!("row item {i} steady text"))
        .collect();
    let mut shapes = Vec::with_capacity(texts.len());
    for s in &texts {
        drop(direct.layout_rich(s, &[], style, 1.0, Some(300.0)));
        drop(fallback.layout_rich(s, &[], style, 1.0, Some(300.0)));
        shapes.push(crate::shape_key(s, &[], style, 1.0, false, &[]));
    }
    let extra_text = "multi width sentinel layout that stays outside direct bijection";
    let extra_w1 = fallback.layout_rich(extra_text, &[], style, 1.0, Some(300.0));
    let extra_w2 = fallback.layout_rich(extra_text, &[], style, 1.0, Some(120.0));
    direct.end_commit();
    fallback.end_commit();

    // Promote all entries on commit 1.
    for s in &texts {
        drop(direct.layout_rich(s, &[], style, 1.0, Some(300.0)));
        drop(fallback.layout_rich(s, &[], style, 1.0, Some(300.0)));
    }
    direct.end_commit();
    fallback.end_commit();
    assert_eq!(direct.shape_index.len(), direct.layouts.len());
    assert!(fallback.shape_index.len() < fallback.layouts.len());

    // Commit 2: touch indices 0..10 (so they are `used == g` and MUST survive even when superseded),
    // leave 10..600 untouched (`used != g`), and supersede 0..100 + a non-existent shape key.
    for s in &texts[0..10] {
        drop(direct.layout_rich(s, &[], style, 1.0, Some(300.0)));
        drop(fallback.layout_rich(s, &[], style, 1.0, Some(300.0)));
    }
    for &sk in &shapes[0..100] {
        direct.supersede(sk);
        fallback.supersede(sk);
    }
    direct.supersede(0xDEAD_BEEF_CAFE_0001);
    fallback.supersede(0xDEAD_BEEF_CAFE_0001);
    direct.end_commit();
    fallback.end_commit();

    // Exactly 90 entries (indices 10..100) evicted; 0..10 (used this commit) and 100..600 survive.
    assert_eq!(direct.cached_layout_count(), 510);
    assert_eq!(fallback.cached_layout_count(), 512); // 510 + 2 extra_w1/extra_w2
    assert_eq!(direct.shape_index.len(), direct.layouts.len());
    for (i, &sk) in shapes.iter().enumerate() {
        let should_live = i < 10 || i >= 100;
        assert_eq!(
            direct.shape_index.contains_key(&sk),
            should_live,
            "direct shape presence mismatch at index {i}"
        );
        assert_eq!(
            fallback.shape_index.contains_key(&sk),
            should_live,
            "fallback shape presence mismatch at index {i}"
        );
    }
    assert_eq!(
        direct.cached_layout_bytes(),
        fallback.cached_layout_bytes() - {
            let mut extra_bytes = 0u64;
            for e in fallback.layouts.values() {
                if Rc::ptr_eq(&e.value, &extra_w1) || Rc::ptr_eq(&e.value, &extra_w2) {
                    extra_bytes += e.cost as u64;
                }
            }
            extra_bytes
        }
    );
    assert!(
        direct.layouts.recycled_count() > 0,
        "evicted direct entries must recycle into LayoutPool"
    );
    drop((extra_w1, extra_w2));
}

#[test]
fn rest_after_repeat_probe_repairs_shapes_even_when_counts_match() {
    let style = TextStyle::new(14.0, 400.0);
    let sample = "Repeat probe surviving rest() must repoint ShapeIndex even when shapes.len() == layouts.len().";
    let mut ts = TextSystem::default();
    let spec = TextInput::plain(sample, &[], style);
    let sk = crate::shape_key(sample, &[], style, 1.0, false, &[]);

    // Commit 0: definite width (`shapes[sk] = def_key`, `layouts.len() == 1`).
    drop(ts.layout_for_spec(&spec, 1.0, Some(240.0), Alignment::Start));
    ts.end_commit();
    // Commit 1: repeat probe (`shapes[sk]` still points to `def_key`, `layouts.len() == 2`).
    drop(ts.layout_for_spec(&spec, 1.0, None, Alignment::Start));
    ts.end_commit();
    // `rest()` drops `def_key` and keeps `probe_key`: both maps now have len 1, yet `shapes[sk]`
    // was dangling until `mark_untracked()` forces `retain_shapes` to repair it.
    ts.rest();
    assert_eq!((ts.cached_layout_count(), ts.shape_index.len()), (1, 1));
    assert!(ts.shape_index.values().all(|k| ts.layouts.contains_key(k)));
    assert!(ts.shape_index.contains_key(&sk));

    // A subsequent supersede + end_commit cleanly evicts the repaired probe entry.
    ts.supersede(sk);
    ts.end_commit();
    assert_eq!(ts.cached_layout_count(), 0);
    assert_eq!(ts.shape_index.len(), 0);
}
#[test]
fn touch_where_skips_entries_already_at_or_newer_than_target_gen() {
    use super::super::{Cache, Entry};

    let mut cache: Cache<u32> = Cache::default();
    cache.insert(1, Entry::new(10, 1, 16, 1));
    cache.insert(2, Entry::new(20, 5, 16, 2));
    cache.insert(3, Entry::new(30, 6, 16, 3));

    let mut inspected = Vec::new();
    cache.touch_where(5, |&v, _, _| {
        inspected.push(v);
        true
    });
    // Only key 1 (`used == 1 < 5`) should invoke `pred`; keys 2 (`used == 5`) and 3 (`used == 6`)
    // must be skipped without overwriting key 3's newer generation `6`.
    assert_eq!(inspected, vec![10]);
    assert_eq!(cache.get(&1).unwrap().used, 5);
    assert_eq!(cache.get(&2).unwrap().used, 5);
    assert_eq!(cache.get(&3).unwrap().used, 6);
    assert_eq!(cache.used_gen_bytes(6), cache.get(&3).unwrap().cost as u64);
}

#[test]
fn touch_kept_layouts_defers_in_steady_state_and_flushes_before_trim_and_eviction() {
    use super::super::maintenance::take_kept_touch_scans;

    let mut ts = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0);

    // Commit 0: insert 2 held layouts (probationary).
    let kept = ts.layout_rich("Held steady-state layout A", &[], style, 1.0, Some(240.0));
    let dropped_before_full =
        ts.layout_rich("Held steady-state layout B", &[], style, 1.0, Some(240.0));
    ts.end_commit();

    // Commit 1: entries are probationary, so `touch_kept_layouts` runs a full scan and promotes
    // both entries (`!has_probationary()`).
    take_kept_touch_scans();
    ts.touch_kept_layouts();
    assert_eq!(take_kept_touch_scans(), 1);
    assert!(!ts.layouts.has_probationary());
    ts.end_commit();

    // Commits 2..16 (15 commits, age 1..=15 < 16): steady-state `touch_kept_layouts` defers in O(1).
    for _ in 0..15 {
        ts.touch_kept_layouts();
        ts.end_commit();
    }
    assert_eq!(
        take_kept_touch_scans(),
        0,
        "steady-state commits within 16-commit window must defer touch_kept_layouts scans",
    );

    // Commit 17 (age 16): drop `dropped_before_full` before the full scan so only `kept` refreshes
    // to `last_gen = 17` while `dropped_before_full` remains stale at `used = 1`.
    drop(dropped_before_full);
    ts.touch_kept_layouts();
    assert_eq!(take_kept_touch_scans(), 1);
    ts.end_commit();

    // Commit 18: defer `touch_kept_layouts`, then call `rest()`: `trim_caches` flushes the
    // pending touch so `kept` survives and stale `dropped_before_full` is evicted.
    ts.touch_kept_layouts();
    assert_eq!(take_kept_touch_scans(), 0);
    ts.end_commit();
    ts.rest();
    assert_eq!(
        take_kept_touch_scans(),
        1,
        "rest() must flush deferred touch_kept_layouts"
    );
    assert_eq!(ts.cached_layout_count(), 1);
    assert!(ts.layouts.values().any(|e| Rc::ptr_eq(&e.value, &kept)));

    // Commit 19 (post-trim reset): full scan re-establishes `Fresh`, then commit 20 defers, then
    // commit 21 introduces a new probationary layout without calling `touch_kept_layouts`:
    // `end_commit` keeps deferral active via `ProbRing` without clobbering commit 21's newer
    // layout generation, and `rest()` flushes the still-deferred touch.
    ts.touch_kept_layouts();
    assert_eq!(take_kept_touch_scans(), 1);
    ts.end_commit();

    ts.touch_kept_layouts();
    assert_eq!(take_kept_touch_scans(), 0);
    ts.end_commit();

    let fresh = ts.layout_rich(
        "Fresh commit 21 probationary layout",
        &[],
        style,
        1.0,
        Some(240.0),
    );
    drop(fresh);
    ts.end_commit();
    assert_eq!(
        take_kept_touch_scans(),
        0,
        "end_commit() with active ProbRing keeps pending kept touch deferred",
    );
    // Calling `rest()` immediately after commit 21 flushes the deferred gen-20 touch and preserves
    // BOTH `kept` (held) and `fresh` (used in commit 21, proving flushing did not clobber gen 21).
    ts.rest();
    assert_eq!(
        take_kept_touch_scans(),
        1,
        "rest() must flush the still-deferred kept touch after ProbRing deferral",
    );
    assert_eq!(ts.cached_layout_count(), 2);
    assert!(ts.layouts.values().any(|e| Rc::ptr_eq(&e.value, &kept)));
    drop(kept);
}

#[test]
fn deferred_touch_kept_layouts_preserves_entry_released_after_end_commit_before_rest() {
    use super::super::maintenance::take_kept_touch_scans;

    let style = TextStyle::new(14.0, 400.0);
    let kept_text = "Mounted paragraph released after end_commit before rest";
    let stale_text = "Stale promoted sibling that must still evict on rest";

    // Helper running identical commits up to a deferred commit `g`, dropping `kept` AFTER
    // `end_commit(g)` and BEFORE calling `trim_op`.
    let run_scenario = |trim_op: fn(&mut TextSystem)| -> (usize, usize, bool) {
        let mut ts = TextSystem::default();
        // Commit 0: insert `kept` and `stale` (both held so both promote on commit 1).
        let kept = ts.layout_rich(kept_text, &[], style, 1.0, Some(300.0));
        let kept_ptr = Rc::as_ptr(&kept);
        let stale = ts.layout_rich(stale_text, &[], style, 1.0, Some(300.0));
        ts.end_commit();

        // Commit 1: full scan promotes both (`!has_probationary()`).
        ts.touch_kept_layouts();
        ts.end_commit();

        // Drop `stale` and advance to commit 17 so the next full scan refreshes ONLY `kept`
        // (`last_gen = 17`), leaving `stale` at `used = 1`.
        drop(stale);
        for _ in 0..15 {
            ts.touch_kept_layouts();
            ts.end_commit();
        }
        take_kept_touch_scans();
        ts.touch_kept_layouts();
        assert_eq!(take_kept_touch_scans(), 1);
        ts.end_commit();

        // Commit 18: `kept` is STILL held during `touch_kept_layouts()` and `end_commit()`;
        // steady-state `touch_kept_layouts()` defers in O(1).
        ts.touch_kept_layouts();
        assert_eq!(take_kept_touch_scans(), 0, "commit 18 must defer in O(1)");
        ts.end_commit();

        // Release `kept` AFTER `end_commit(18)` and BEFORE trim/rest!
        drop(kept);
        trim_op(&mut ts);

        let count_after = ts.cached_layout_count();
        let shaped_before = ts.shaped;
        let resized = ts.layout_rich(kept_text, &[], style, 1.0, Some(120.0));
        let reused_in_place = ts.shaped == shaped_before && Rc::as_ptr(&resized) == kept_ptr;
        (count_after, resized.len(), reused_in_place)
    };

    // 1. `IdleRest` (`rest()`): keeps `kept` (last-commit protection) and evicts `stale`,
    // allowing post-rest resize to re-break in place with 0 reshapes.
    let (rest_count, rest_lines, rest_reused) = run_scenario(|ts| {
        ts.rest();
    });
    assert_eq!(
        rest_count, 1,
        "rest() must retain deferred last-commit layout and evict stale"
    );
    assert!(rest_lines > 1);
    assert!(
        rest_reused,
        "post-rest resize must re-break preserved layout in place"
    );

    // 2. `ColdTrim` (`trim_after_view_close()`): preserves `kept` with last-commit protection.
    let (_, cold_lines, cold_reused) = run_scenario(|ts| {
        ts.trim_after_view_close();
    });
    assert!(cold_lines > 1);
    assert!(
        cold_reused,
        "ColdTrim must retain deferred last-commit layout in place"
    );

    // 3. `ActiveSoft` (`trim_unused()`): preserves `kept` at `age == 0` with identical SLRU recency.
    let (_, soft_lines, soft_reused) = run_scenario(|ts| {
        ts.trim_unused();
    });
    assert!(soft_lines > 1);
    assert!(
        soft_reused,
        "ActiveSoft must retain deferred last-commit layout in place"
    );
}
