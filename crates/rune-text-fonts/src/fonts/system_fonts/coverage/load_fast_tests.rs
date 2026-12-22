use std::cell::Cell;

use rune_core::rest_hooks::{hash_usable_cap, run_thread_rest_hooks, run_thread_trim_hooks};
use rune_core::tok::TextStyle;
use rune_text_types::span::map::SpanMap;

use crate::fonts::FontState;
use crate::fonts::collection::FamilyId;
use crate::fonts::fallback;
use crate::fonts::locale::Attributes;

use super::super::FamilyCoverage;
use super::super::scratch::{
    ACTIVE_TRIM_CAP, LOAD_FALLBACKS_REST_EPOCH, LOAD_FALLBACKS_SCRATCH, LoadFallbacksScratch,
    MAX_RETAINED_CAP, drain_uncovered, park_scratch, push_unique_char, with_load_fallbacks_scratch,
};
use super::{BrowserFallbackNeeds, browser_fallback_needs};

#[derive(Debug, PartialEq, Eq)]
struct ScratchCaps {
    lens: [usize; 16],
    vec_caps: [usize; 9],
    hash_caps: [usize; 7],
}

fn assert_static<T: 'static>() {}

fn empty_cov() -> FamilyCoverage {
    FamilyCoverage::from_ids(Vec::<FamilyId>::new(), Attributes::default())
}

fn rest_epoch() -> u64 {
    LOAD_FALLBACKS_REST_EPOCH.try_with(Cell::get).unwrap_or(0)
}

fn scratch_snapshot() -> Option<ScratchCaps> {
    LOAD_FALLBACKS_SCRATCH
        .try_with(|cell| {
            let slot = cell.try_borrow().ok()?;
            let s = slot.as_ref()?;
            Some(ScratchCaps {
                lens: [
                    s.span_covs.len(), s.span_explicit_covs.len(), s.script_covs.len(),
                    s.scripts.len(), s.cjk.len(), s.cjk_more.len(), s.missing.len(),
                    s.emoji_chars.len(), s.math_chars.len(), s.symbol_math_chars.len(),
                    s.seen_missing.len(), s.seen_cjk.len(), s.seen_cjk_more.len(),
                    s.seen_emoji.len(), s.seen_math.len(), s.seen_symbol_math.len(),
                ],
                vec_caps: [
                    s.span_covs.capacity(), s.span_explicit_covs.capacity(), s.scripts.capacity(),
                    s.cjk.capacity(), s.cjk_more.capacity(), s.missing.capacity(),
                    s.emoji_chars.capacity(), s.math_chars.capacity(),
                    s.symbol_math_chars.capacity(),
                ],
                hash_caps: [
                    s.script_covs.capacity(), s.seen_missing.capacity(), s.seen_cjk.capacity(),
                    s.seen_cjk_more.capacity(), s.seen_emoji.capacity(), s.seen_math.capacity(),
                    s.seen_symbol_math.capacity(),
                ],
            })
        })
        .ok()
        .flatten()
}

fn assert_all_empty(s: &LoadFallbacksScratch) {
    let lens = [
        s.span_covs.len(), s.span_explicit_covs.len(), s.script_covs.len(), s.scripts.len(),
        s.cjk.len(), s.cjk_more.len(), s.missing.len(), s.emoji_chars.len(), s.math_chars.len(),
        s.symbol_math_chars.len(), s.seen_missing.len(), s.seen_cjk.len(), s.seen_cjk_more.len(),
        s.seen_emoji.len(), s.seen_math.len(), s.seen_symbol_math.len(),
    ];
    assert_eq!(lens, [0; 16]);
}

#[test]
fn scratch_is_static_and_skips_parking_when_empty() {
    assert_static::<LoadFallbacksScratch>();
    run_thread_rest_hooks();
    assert!(scratch_snapshot().is_none());

    with_load_fallbacks_scratch(assert_all_empty);
    assert!(scratch_snapshot().is_none());

    let style = TextStyle::new(14.0, 400.0);
    let empty_mono = SpanMap::empty();
    let mut state = FontState::empty();
    state.system_fonts = Some(false);
    state.load_fallbacks(("Inter", "Inter"), "\u{2192}\u{1F600}\u{6F22}", style, &[], &empty_mono, &[], &[], None);
    state.load_cjk_overrides(("Inter", "Inter"), "\u{6F22}", style, &[(0.."\u{6F22}".len(), None)]);
    assert_eq!(state.active_ids.load_fallbacks_calls(), 1);
    assert!(scratch_snapshot().is_none());

    state.system_fonts = Some(true);
    state.load_fallbacks(("Inter", "Inter"), "plain ascii 123", style, &[], &empty_mono, &[], &[], None);
    assert_eq!(state.active_ids.load_fallbacks_calls(), 2);
    assert!(scratch_snapshot().is_none());
}

#[test]
fn dedup_order_parity_and_drain_uncovered() {
    let mut sample = Vec::new();
    for round in 0u32..4 {
        for offset in 0u32..80 {
            if let Some(ch) = char::from_u32(0x4E00 + ((offset * 17 + round * 3) % 80)) {
                sample.push(ch);
            }
        }
    }
    let (mut expected_cjk, mut expected_more) = (Vec::new(), Vec::new());
    for &ch in &sample {
        if !expected_cjk.contains(&ch) && expected_cjk.len() < 64 {
            expected_cjk.push(ch);
        } else if !expected_more.contains(&ch) {
            expected_more.push(ch);
        }
    }
    let mut scratch = LoadFallbacksScratch::default();
    for &ch in &sample {
        if scratch.cjk.len() < 64 && push_unique_char(&mut scratch.cjk, &mut scratch.seen_cjk, ch) {
            continue;
        }
        if !scratch.seen_cjk_more.contains(&ch) {
            push_unique_char(&mut scratch.cjk_more, &mut scratch.seen_cjk_more, ch);
        }
    }
    assert_eq!(scratch.cjk, expected_cjk);
    assert_eq!(scratch.cjk_more, expected_more);
    assert_eq!(scratch.cjk.len(), 64);

    let mixed = ['\u{26A1}', '\u{1F600}', '\u{26A1}', '\u{2705}', '\u{2190}', '\u{1F600}', '\u{03B1}', '\u{2192}', '\u{2192}'];
    let mut expected_mixed = Vec::new();
    for &ch in &mixed {
        if !expected_mixed.contains(&ch) { expected_mixed.push(ch); }
        push_unique_char(&mut scratch.emoji_chars, &mut scratch.seen_emoji, ch);
        push_unique_char(&mut scratch.math_chars, &mut scratch.seen_math, ch);
    }
    assert_eq!(scratch.emoji_chars, expected_mixed);
    assert_eq!(scratch.math_chars, expected_mixed);

    let mut state = FontState::empty();
    state.fallbacks.asked.insert('\u{2705}');
    push_unique_char(&mut scratch.missing, &mut scratch.seen_missing, '\u{2190}');
    let mut pending = mixed.to_vec();
    drain_uncovered(
        &state.fonts, &state.family_aliases, &state.fallbacks, true, &mut pending, &[],
        Attributes::default(), &mut scratch.missing, &mut scratch.seen_missing,
        Some((&mut scratch.symbol_math_chars, &mut scratch.seen_symbol_math)),
    );
    assert!(pending.is_empty() && pending.capacity() >= mixed.len());
    assert_eq!(scratch.missing, ['\u{2190}', '\u{26A1}', '\u{1F600}', '\u{03B1}', '\u{2192}']);
    #[cfg(not(windows))]
    assert_eq!(scratch.symbol_math_chars, ['\u{26A1}', '\u{2705}', '\u{2190}', '\u{2192}']);
    #[cfg(windows)]
    assert!(scratch.symbol_math_chars.is_empty());

    pending.extend(['\u{03B1}', '\u{03B2}', '\u{03B2}']);
    drain_uncovered(
        &state.fonts, &state.family_aliases, &state.fallbacks, false, &mut pending, &[],
        Attributes::default(), &mut scratch.missing, &mut scratch.seen_missing, None,
    );
    assert_eq!(scratch.missing, ['\u{2190}', '\u{26A1}', '\u{1F600}', '\u{03B1}', '\u{2192}', '\u{03B2}']);
}

#[test]
fn reentrant_and_borrow_contention_use_fresh_scratch_and_clear_on_checkout() {
    run_thread_rest_hooks();

    let mut dirty = LoadFallbacksScratch::default();
    dirty.missing.push('a');
    dirty.seen_missing.insert('a');
    dirty.script_covs.insert(*b"Latn", empty_cov());
    park_scratch(dirty, rest_epoch());
    with_load_fallbacks_scratch(assert_all_empty);

    with_load_fallbacks_scratch(|outer| {
        assert!(scratch_snapshot().is_none());
        outer.missing.push('m');
        outer.seen_missing.insert('m');
        outer.cjk.push('\u{6F22}');
        outer.seen_cjk.insert('\u{6F22}');
        outer.span_covs.push((0, 0..1, empty_cov()));
        outer.span_explicit_covs.push((0, empty_cov()));
        outer.script_covs.insert(*b"Arab", empty_cov());

        with_load_fallbacks_scratch(|inner| {
            assert_all_empty(inner);
            inner.missing.push('z');
            inner.seen_missing.insert('z');
        });
        assert_eq!(outer.missing, ['m']);
        assert_eq!(outer.cjk, ['\u{6F22}']);
        assert_eq!((outer.span_covs.len(), outer.span_explicit_covs.len()), (1, 1));
        assert!(outer.script_covs.contains_key(b"Arab"));
        assert_eq!(scratch_snapshot().expect("inner parked cleared scratch").lens, [0; 16]);
    });
    assert_eq!(scratch_snapshot().expect("slot retains cleared scratch").lens, [0; 16]);

    LOAD_FALLBACKS_SCRATCH
        .try_with(|cell| {
            let _held = cell.borrow_mut();
            with_load_fallbacks_scratch(|busy| { assert_all_empty(busy); busy.missing.push('b'); });
        })
        .expect("TLS available");

    run_thread_rest_hooks();
}

#[cfg(panic = "unwind")]
#[test]
fn unwind_clears_and_parks_or_discards_stale_scratch() {
    use std::panic::{AssertUnwindSafe, catch_unwind};

    run_thread_rest_hooks();
    let panicked = catch_unwind(AssertUnwindSafe(|| {
        with_load_fallbacks_scratch(|s| {
            s.missing.push('x');
            s.seen_missing.insert('x');
            s.span_covs.push((0, 0..1, empty_cov()));
            panic!("load_fallbacks scratch unwind");
        });
    }))
    .is_err();
    assert!(panicked);
    assert_eq!(scratch_snapshot().expect("cleared scratch parked after unwind").lens, [0; 16]);

    let stale_panicked = catch_unwind(AssertUnwindSafe(|| {
        with_load_fallbacks_scratch(|s| {
            s.missing.push('y');
            run_thread_rest_hooks();
            panic!("load_fallbacks stale unwind");
        });
    }))
    .is_err();
    assert!(stale_panicked);
    assert!(scratch_snapshot().is_none());
    run_thread_rest_hooks();
}

fn assert_trim_rest_and_stale_epoch_lifecycle() {
    run_thread_rest_hooks();
    assert!(scratch_snapshot().is_none());
    let max_hash = hash_usable_cap(MAX_RETAINED_CAP);
    let trim_hash = hash_usable_cap(ACTIVE_TRIM_CAP);
    with_load_fallbacks_scratch(|s| {
        s.span_covs.reserve(MAX_RETAINED_CAP + 64);
        s.span_explicit_covs.reserve(MAX_RETAINED_CAP + 64);
        s.scripts.reserve(MAX_RETAINED_CAP + 64);
        s.cjk.reserve(MAX_RETAINED_CAP + 64);
        s.cjk_more.reserve(MAX_RETAINED_CAP + 64);
        s.missing.reserve(MAX_RETAINED_CAP + 64);
        s.emoji_chars.reserve(MAX_RETAINED_CAP + 64);
        s.math_chars.reserve(MAX_RETAINED_CAP + 64);
        s.symbol_math_chars.reserve(MAX_RETAINED_CAP + 64);
        s.script_covs.reserve(max_hash + 32);
        s.seen_missing.reserve(max_hash + 32);
        s.seen_cjk.reserve(max_hash + 32);
        s.seen_cjk_more.reserve(max_hash + 32);
        s.seen_emoji.reserve(max_hash + 32);
        s.seen_math.reserve(max_hash + 32);
        s.seen_symbol_math.reserve(max_hash + 32);
        s.span_covs.push((0, 0..1, empty_cov()));
        s.script_covs.insert(*b"Latn", empty_cov());
        s.missing.push('k');
        s.seen_missing.insert('k');
    });
    let warm = scratch_snapshot().expect("warm scratch parked");
    assert_eq!(warm.lens, [0; 16]);
    assert!(warm.vec_caps.iter().all(|&c| c > ACTIVE_TRIM_CAP && c <= MAX_RETAINED_CAP));
    assert!(warm.hash_caps.iter().all(|&c| c >= MAX_RETAINED_CAP && c <= max_hash));

    let epoch = rest_epoch();
    run_thread_trim_hooks();
    assert_eq!(rest_epoch(), epoch.wrapping_add(1));
    let trimmed = scratch_snapshot().expect("trimmed scratch stays parked");
    assert_eq!(trimmed.lens, [0; 16]);
    assert!(trimmed.vec_caps.iter().all(|&c| c <= ACTIVE_TRIM_CAP));
    assert!(trimmed.hash_caps.iter().all(|&c| c > 0 && c <= trim_hash));
    run_thread_trim_hooks();
    assert_eq!(scratch_snapshot(), Some(trimmed));

    let before_rest = rest_epoch();
    run_thread_rest_hooks();
    assert_eq!(rest_epoch(), before_rest.wrapping_add(1));
    assert!(scratch_snapshot().is_none());

    for hook in [run_thread_trim_hooks as fn(), run_thread_rest_hooks as fn()] {
        with_load_fallbacks_scratch(|s| { s.missing.reserve(16); s.seen_missing.reserve(16); hook(); });
        assert!(scratch_snapshot().is_none());
    }
    let mut stale = LoadFallbacksScratch::default();
    stale.missing.reserve(8);
    stale.seen_missing.reserve(8);
    park_scratch(stale, rest_epoch().wrapping_sub(1));
    assert!(scratch_snapshot().is_none());
    run_thread_rest_hooks();
}

#[test]
fn trim_rest_hooks_and_stale_epoch_rejection() {
    #[cfg(not(target_arch = "wasm32"))]
    std::thread::spawn(assert_trim_rest_and_stale_epoch_lifecycle).join().expect("fresh thread completed");
    #[cfg(target_arch = "wasm32")]
    assert_trim_rest_and_stale_epoch_lifecycle();
}

#[test]
fn browser_fallback_needs_triggers_only_unset_symbol_emoji_math() {
    let none = BrowserFallbackNeeds::default();
    assert_eq!(browser_fallback_needs("", &[], true, true, true), none);
    assert_eq!(browser_fallback_needs("hello", &[], true, true, true), none);
    assert_eq!(browser_fallback_needs("\u{2192}\u{1F600}", &[], false, false, false), none);
    assert_eq!(browser_fallback_needs("\u{200B}\u{2066}\u{FE0E}\u{E000}\u{FEFF}", &[], true, true, true), none);
    assert_eq!(browser_fallback_needs("\u{6F22}\u{304B}\u{D55C}\u{FF1F}\u{05E9}\u{0645}\u{0928}\u{0E44}\u{09AC}\u{0BA4}", &[], true, true, true), none);

    let only_emoji = BrowserFallbackNeeds { symbols: false, emoji: true, math: false };
    assert_eq!(browser_fallback_needs("\u{FE0F}", &[], true, true, true), only_emoji);
    assert_eq!(browser_fallback_needs("\u{E0067}", &[], true, true, true), only_emoji);
    assert_eq!(browser_fallback_needs("\u{FE0F}", &[], true, false, true), none);
    assert_eq!(browser_fallback_needs("\u{FE0F}", &[], false, true, false), only_emoji);

    let zwsp = "\u{200B}";
    let zwsp_math = [(0..zwsp.len(), fallback::Route::Math)];
    assert_eq!(browser_fallback_needs(zwsp, &zwsp_math, true, true, true), BrowserFallbackNeeds { symbols: false, emoji: false, math: true });
    assert_eq!(browser_fallback_needs(zwsp, &zwsp_math, true, true, false), none);

    let x_math = "\u{1D465}";
    let x_route = [(0..x_math.len(), fallback::Route::Math)];
    assert_eq!(browser_fallback_needs(x_math, &x_route, true, true, true), BrowserFallbackNeeds { symbols: true, emoji: false, math: true });
    assert_eq!(browser_fallback_needs(x_math, &x_route, false, true, true), BrowserFallbackNeeds { symbols: false, emoji: false, math: true });
    assert_eq!(browser_fallback_needs(x_math, &x_route, true, true, false), BrowserFallbackNeeds { symbols: true, emoji: false, math: false });

    assert_eq!(browser_fallback_needs("\u{FE0F}", &[(0.."\u{FE0F}".len(), fallback::Route::Emoji)], true, true, true), none);
    assert_eq!(browser_fallback_needs("\u{1F600}", &[(0.."\u{1F600}".len(), fallback::Route::Emoji)], true, true, true), BrowserFallbackNeeds { symbols: true, emoji: true, math: false });
    assert_eq!(browser_fallback_needs("\u{26A1}", &[(0.."\u{26A1}".len(), fallback::Route::Emoji)], true, true, true), BrowserFallbackNeeds { symbols: true, emoji: true, math: true });

    assert_eq!(browser_fallback_needs("\u{2705}", &[], true, true, true), BrowserFallbackNeeds { symbols: true, emoji: true, math: true });
    assert_eq!(browser_fallback_needs("\u{2192}", &[], true, true, true), BrowserFallbackNeeds { symbols: true, emoji: false, math: true });
    assert_eq!(browser_fallback_needs("\u{00E9}\u{2014}", &[], true, true, true), BrowserFallbackNeeds { symbols: true, emoji: false, math: false });
    assert_eq!(browser_fallback_needs("\u{2318}", &[(0.."\u{2318}".len(), fallback::Route::Keyboard)], true, true, true), BrowserFallbackNeeds { symbols: true, emoji: false, math: true });

    let mixed = "a \u{1D465} b \u{1F600} c";
    let m_pos = mixed.find('\u{1D465}').expect("math char");
    let e_pos = mixed.find('\u{1F600}').expect("emoji char");
    let routes = [
        (m_pos..m_pos + '\u{1D465}'.len_utf8(), fallback::Route::Math),
        (e_pos..e_pos + '\u{1F600}'.len_utf8(), fallback::Route::Emoji),
    ];
    assert_eq!(browser_fallback_needs(mixed, &routes, true, true, true), BrowserFallbackNeeds { symbols: true, emoji: true, math: true });
}
