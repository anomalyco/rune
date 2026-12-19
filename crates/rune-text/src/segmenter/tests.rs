//! Unit tests for platform segmenter helpers and Windows lazy-loader state machine
//! (cross-platform), Apple `CFStringTokenizer` / `libicucore` delegation (`#[cfg(target_vendor = "apple")]`), and Windows
//! `icu.dll` delegation (`#[cfg(target_os = "windows")]`).

use super::*;

fn slices<'a>(text: &'a str, ends: &[usize]) -> Vec<&'a str> {
    let mut prev = 0;
    ends.iter()
        .map(|&end| {
            assert!(end > prev, "boundaries must be strictly ascending: {ends:?} for {text:?}");
            assert!(end <= text.len(), "boundary {end} past len {} for {text:?}", text.len());
            assert!(text.is_char_boundary(end), "boundary {end} is not a UTF-8 char boundary in {text:?}");
            let s = &text[prev..end];
            prev = end;
            s
        })
        .collect()
}

#[test]
fn utf16_to_utf8_empty_and_ascii() {
    assert_eq!(utf16_to_utf8_offsets("", &[]), Vec::<usize>::new());
    assert_eq!(utf16_to_utf8_offsets("", &[0]), vec![0]);
    assert_eq!(utf16_to_utf8_offsets("hello world", &[5, 6, 11]), vec![5, 6, 11]);
}

#[test]
fn utf16_to_utf8_bmp_complex_scripts() {
    // Thai: each char is 3 UTF-8 bytes and 1 UTF-16 code unit.
    let thai = "ภาษาไทย"; // 7 chars = 21 bytes = 7 UTF-16 units
    assert_eq!(utf16_to_utf8_offsets(thai, &[4, 7]), vec![12, 21]);
    assert_eq!(slices(thai, &[12, 21]), vec!["ภาษา", "ไทย"]);

    // Japanese: each BMP kanji/kana is 3 UTF-8 bytes and 1 UTF-16 code unit.
    let jp = "日本語テスト"; // 6 chars = 18 bytes = 6 UTF-16 units
    assert_eq!(utf16_to_utf8_offsets(jp, &[3, 6]), vec![9, 18]);
    assert_eq!(slices(jp, &[9, 18]), vec!["日本語", "テスト"]);

    // Burmese, Khmer, Lao (3 UTF-8 bytes each, 1 UTF-16 unit each).
    let lao = "ພາສາລາວ";
    assert_eq!(utf16_to_utf8_offsets(lao, &[4, 7]), vec![12, 21]);
    let khmer = "ភាសាខ្មែរ";
    assert_eq!(utf16_to_utf8_offsets(khmer, &[4, 9]), vec![12, 27]);
    let myanmar = "မြန်မာ";
    assert_eq!(utf16_to_utf8_offsets(myanmar, &[4, 6]), vec![12, 18]);
}

#[test]
fn utf16_to_utf8_surrogate_pairs_and_invalid_offsets() {
    // 😀 (U+1F600): 4 UTF-8 bytes, 2 UTF-16 units (0..2)
    // 日 (U+65E5):  3 UTF-8 bytes, 1 UTF-16 unit  (2..3)
    // 𠮷 (U+20BB7): 4 UTF-8 bytes, 2 UTF-16 units (3..5)
    // a  (U+0061):  1 UTF-8 byte,  1 UTF-16 unit  (5..6)
    let text = "😀日𠮷a";
    assert_eq!(text.len(), 12);
    // Include mid-surrogate offsets (1, 4), duplicates (2, 2), and past-end offsets (7, 99).
    let offsets = utf16_to_utf8_offsets(text, &[0, 1, 2, 2, 3, 4, 5, 6, 7, 99]);
    assert_eq!(offsets, vec![0, 4, 7, 11, 12]);

    // Regional-indicator flag 🇯🇵 (two 4-byte code points = 8 bytes = 4 UTF-16 units)
    // and ZWJ family 👩‍👩‍👧‍👦 (25 UTF-8 bytes, 11 UTF-16 units).
    let emoji = "🇯🇵a👩‍👩‍👧‍👦b";
    let flag_units = "🇯🇵".encode_utf16().count();
    let fam_end_units = "🇯🇵a👩‍👩‍👧‍👦".encode_utf16().count();
    let total_units = emoji.encode_utf16().count();
    assert_eq!(
        utf16_to_utf8_offsets(emoji, &[flag_units, flag_units + 1, fam_end_units, total_units]),
        vec!["🇯🇵".len(), "🇯🇵a".len(), "🇯🇵a👩‍👩‍👧‍👦".len(), emoji.len()]
    );
}

#[test]
fn push_cf_token_boundaries_handles_contiguous_gaps_invalid_and_surrogates() {
    let collect = |ranges: &[(isize, isize)], max_unit: usize| -> Vec<usize> {
        let mut units = Vec::new();
        let mut last = 0usize;
        for &(loc, len) in ranges {
            push_cf_token_boundaries(loc, len, max_unit, &mut last, &mut units);
        }
        if last < max_unit {
            units.push(max_unit);
        }
        units
    };

    // Contiguous Thai tokens ("ภาษาไทย" = 7 UTF-16 units).
    assert_eq!(collect(&[(0, 4), (4, 3)], 7), vec![4, 7]);
    // Gap between tokens and trailing gap are both separated.
    assert_eq!(collect(&[(0, 2), (3, 2)], 6), vec![2, 3, 5, 6]);
    // Invalid (kCFNotFound = -1), empty, negative, overlapping, and overflowing ranges.
    assert_eq!(
        collect(&[(-1, 2), (0, 0), (1, -3), (0, 4), (2, 1), (2, 3), (isize::MAX, isize::MAX)], 6),
        vec![4, 5, 6]
    );
    // Surrogate pairs mapped through `utf16_to_utf8_offsets`: "😀日𠮷a" (6 UTF-16 units, 12 bytes).
    let text = "😀日𠮷a";
    let units = collect(&[(0, 2), (2, 1), (3, 2), (5, 1)], 6);
    assert_eq!(utf16_to_utf8_offsets(text, &units), vec![4, 7, 11, 12]);
    assert_eq!(slices(text, &[4, 7, 11, 12]), vec!["😀", "日", "𠮷", "a"]);
}

#[test]
fn valid_dictionary_boundary_enforces_uax14_no_break_rules() {
    // Bounds at 0, text.len(), or mid-codepoint are rejected.
    let thai = "ภาษาไทย";
    assert!(!is_valid_dictionary_boundary(thai, 0));
    assert!(!is_valid_dictionary_boundary(thai, 1));
    assert!(!is_valid_dictionary_boundary(thai, thai.len()));
    assert!(is_valid_dictionary_boundary(thai, 12));

    // Standalone marks with no base letter (LineBreakTest 17.0.0 case 14571).
    let marks = "\u{0E31}\u{0308}";
    assert!(!is_valid_dictionary_boundary(marks, "\u{0E31}".len()));

    // Non-starter before/at boundary (LB21: Khmer U+17D6 U+17D6; 16.0.0 cases 16121 & 16123).
    let khmer_ns = "\u{17D6}\u{17D6}";
    assert!(!is_valid_dictionary_boundary(khmer_ns, "\u{17D6}".len()));

    // Combining mark and ZWJ after a base letter (LB9).
    let with_mark = "ก\u{0301}";
    assert!(!is_valid_dictionary_boundary(with_mark, "ก".len()));
    let with_zwj = "ก\u{200D}ข";
    assert!(!is_valid_dictionary_boundary(with_zwj, "ก".len()));
}

#[test]
fn complex_script_runs_groups_scripts_and_skips_single_chars() {
    assert!(complex_script_runs("").is_empty());
    assert!(complex_script_runs("plain ascii 123").is_empty());
    assert!(complex_script_runs("café 😀 שלום привет 한국어").is_empty());
    // Single complex-script characters are still tracked as runs (so the rule segmenter skips
    // them), while `words_with_complex_segmenter` skips invoking the dictionary callback on them.
    let single = "a日bกc";
    let single_runs: Vec<(&str, &str)> = complex_script_runs(single)
        .into_iter()
        .map(|(s, e, lang)| (&single[s..e], lang))
        .collect();
    assert_eq!(single_runs, vec![("日", "ja"), ("ก", "th")]);

    let mixed = "😀ภาษาไทย𠮷日本語 ພາສາ ភាសា မြန်မာ コーヒー";
    let runs: Vec<(&str, &str)> = complex_script_runs(mixed)
        .into_iter()
        .map(|(s, e, lang)| (&mixed[s..e], lang))
        .collect();
    assert_eq!(
        runs,
        vec![
            ("ภาษาไทย", "th"),
            ("𠮷日本語", "ja"),
            ("ພາສາ", "lo"),
            ("ភាសា", "km"),
            ("မြန်မာ", "my"),
            ("コーヒー", "ja"),
        ]
    );
}

#[test]
fn words_with_complex_segmenter_fast_paths_and_splicing() {
    let mut calls = 0usize;
    let empty = words_with_complex_segmenter("", |_, _, _| {
        calls += 1;
        true
    });
    assert!(empty.is_empty());
    assert_eq!(calls, 0);

    // ASCII fast path never calls the complex segmenter.
    let ascii = "hello, world! v1.2.3 can't";
    let ascii_ends = words_with_complex_segmenter(ascii, |_, _, _| {
        calls += 1;
        true
    });
    assert_eq!(calls, 0);
    assert_eq!(ascii_ends.last(), Some(&ascii.len()));

    // Non-complex Unicode and emoji surrogate pairs never call the complex segmenter.
    let non_complex = "café 😀😀 🇯🇵";
    let nc_ends = words_with_complex_segmenter(non_complex, |_, _, _| {
        calls += 1;
        true
    });
    assert_eq!(calls, 0);
    assert_eq!(nc_ends.last(), Some(&non_complex.len()));

    // Successful segmentation with empty interior breaks keeps `日本語` as one word.
    let jp_sentence = "xx 日本語 yy";
    let jp_ends = words_with_complex_segmenter(jp_sentence, |run, lang, _| {
        assert_eq!((run, lang), ("日本語", "ja"));
        true
    });
    assert_eq!(slices(jp_sentence, &jp_ends), vec!["xx", " ", "日本語", " ", "yy"]);

    // Single-scalar complex runs never invoke the dictionary callback.
    let single = "a日bกc";
    let single_ends = words_with_complex_segmenter(single, |_, _, _| {
        calls += 1;
        true
    });
    assert_eq!(calls, 0);
    assert_eq!(slices(single, &single_ends), vec!["a", "日", "b", "ก", "c"]);

    // Returning `false` keeps the run intact as a fallback (matching `new_for_non_complex_scripts`).
    let fallback_ends = words_with_complex_segmenter(jp_sentence, |_, _, _| false);
    assert_eq!(slices(jp_sentence, &fallback_ends), vec!["xx", " ", "日本語", " ", "yy"]);

    // Adjacent distinct complex scripts split cleanly between runs.
    let adjacent = "日本語ภาษาไทย";
    let adj_ends = words_with_complex_segmenter(adjacent, |run, lang, out| {
        if lang == "th" {
            assert_eq!(run, "ภาษาไทย");
            out.push(12);
        }
        true
    });
    assert_eq!(slices(adjacent, &adj_ends), vec!["日本語", "ภาษา", "ไทย"]);

    // UAX #29 WB13a/WB13b: Katakana joins with adjacent ExtendNumLet (`_`).
    let kata_id = "foo_カタカナ_bar";
    let kata_ends = words_with_complex_segmenter(kata_id, |_, _, _| true);
    assert_eq!(slices(kata_id, &kata_ends), vec!["foo_カタカナ_bar"]);

    // Splicing filters out invalid, duplicate, out-of-order, and non-char-boundary offsets.
    let thai = "a ภาษาไทย b";
    let thai_ends = words_with_complex_segmenter(thai, |run, lang, out| {
        assert_eq!((run, lang), ("ภาษาไทย", "th"));
        out.extend([0, 1, 12, 12, 6, 21, 99]);
        true
    });
    assert_eq!(slices(thai, &thai_ends), vec!["a", " ", "ภาษา", "ไทย", " ", "b"]);
}

#[test]
fn word_ends_cross_platform_tailoring() {
    let text = "can't foo.bar 1.5 1,000.50 a:b";
    assert_eq!(
        slices(text, &word_ends(text)),
        vec!["can't", " ", "foo", ".", "bar", " ", "1.5", " ", "1,000.50", " ", "a", ":", "b"]
    );
    let emoji = "😀😀 hi";
    assert_eq!(slices(emoji, &word_ends(emoji)), vec!["😀", "😀", " ", "hi"]);
}

#[test]
fn word_ends_public_reexport_matches_module_path() {
    let text = "can't foo.bar 1.5 1,000.50 a:b";
    let via_root = crate::word_ends(text);
    let via_mod = crate::segmenter::word_ends(text);
    assert_eq!(via_root, via_mod);
    assert_eq!(
        slices(text, &via_root),
        vec!["can't", " ", "foo", ".", "bar", " ", "1.5", " ", "1,000.50", " ", "a", ":", "b"]
    );
    assert!(crate::word_ends("").is_empty());
    assert!(crate::segmenter::word_ends("").is_empty());
    assert_eq!(
        slices("hello world", &crate::segmenter::words("hello world")),
        vec!["hello", " ", "world"]
    );
}

#[test]
fn mixed_script_digits_preserve_wb8_boundaries() {
    let mut calls = 0usize;
    for sample in ["1๑2", "1๑๒2", "a1๑2b", "1.๑", "a\u{0E31}b", "1\u{0E31}2"] {
        assert!(
            complex_script_runs(sample).is_empty(),
            "non-dictionary digits/marks must not start a complex run in {sample:?}",
        );
        let ends = words_with_complex_segmenter(sample, |_, _, _| {
            calls += 1;
            true
        });
        assert_eq!(slices(sample, &ends), vec![sample]);
    }
    assert_eq!(calls, 0);

    // Surrounding whitespace still splits cleanly while WB4 keeps the SA Extend mark attached.
    let spaced = "a\u{0E31} b";
    let spaced_ends = words_with_complex_segmenter(spaced, |_, _, _| true);
    assert_eq!(slices(spaced, &spaced_ends), vec!["a\u{0E31}", " ", "b"]);

    // Thai letters flanking Thai digits keep the digits as one Numeric word between dictionary runs.
    let mixed = "ภาษา๑๒๓ไทย";
    let runs: Vec<(&str, &str)> = complex_script_runs(mixed)
        .into_iter()
        .map(|(s, e, lang)| (&mixed[s..e], lang))
        .collect();
    assert_eq!(runs, vec![("ภาษา", "th"), ("ไทย", "th")]);
    let ends = words_with_complex_segmenter(mixed, |_, _, _| true);
    assert_eq!(slices(mixed, &ends), vec!["ภาษา", "๑๒๓", "ไทย"]);
}

#[test]
fn win32_complex_lang_mapping_and_metadata() {
    use win32_state::ComplexLang;

    let all = [
        ("th", ComplexLang::Th),
        ("lo", ComplexLang::Lo),
        ("km", ComplexLang::Km),
        ("my", ComplexLang::My),
        ("ja", ComplexLang::Ja),
    ];
    assert_eq!(all.len(), ComplexLang::COUNT);
    for (idx, (code, expected)) in all.into_iter().enumerate() {
        assert_eq!(ComplexLang::from_language(code), Some(expected));
        assert_eq!(expected as usize, idx);
        assert_eq!(expected.locale().to_str().unwrap(), code);
        assert!(!expected.sample().is_empty());
        assert!(expected.task_name().starts_with("icu-warm-"));
    }
    for unknown in ["", "en", "fr", "zh", "ko", "TH"] {
        assert_eq!(ComplexLang::from_language(unknown), None);
    }
}

#[test]
fn win32_lang_state_machine_transitions() {
    use win32_state::{LangLoadEffect, LangLoadEvent, LangLoadState, step_lang_load};

    // Unloaded -> Warming on first encounter, claiming exactly one background warm.
    let mut s = LangLoadState::Unloaded;
    assert_eq!(
        step_lang_load(&mut s, LangLoadEvent::Encountered),
        LangLoadEffect::SpawnWarmAndFallback,
    );
    assert_eq!(s, LangLoadState::Warming);

    // Subsequent encounters while Warming stay Warming and fall back without spawning again.
    assert_eq!(
        step_lang_load(&mut s, LangLoadEvent::Encountered),
        LangLoadEffect::Fallback,
    );
    assert_eq!(s, LangLoadState::Warming);

    // Spawn failure rolls Warming back to Unloaded so a later encounter can retry.
    assert_eq!(
        step_lang_load(&mut s, LangLoadEvent::SpawnFailed),
        LangLoadEffect::Fallback,
    );
    assert_eq!(s, LangLoadState::Unloaded);

    // Retry claim -> WarmSucceeded -> Ready -> steady-state UseIcu.
    assert_eq!(
        step_lang_load(&mut s, LangLoadEvent::Encountered),
        LangLoadEffect::SpawnWarmAndFallback,
    );
    assert_eq!(
        step_lang_load(&mut s, LangLoadEvent::WarmSucceeded),
        LangLoadEffect::UseIcu,
    );
    assert_eq!(s, LangLoadState::Ready);
    assert_eq!(
        step_lang_load(&mut s, LangLoadEvent::Encountered),
        LangLoadEffect::UseIcu,
    );
    assert_eq!(s, LangLoadState::Ready);

    // Unexpected events in Ready leave Ready intact.
    assert_eq!(
        step_lang_load(&mut s, LangLoadEvent::SpawnFailed),
        LangLoadEffect::UseIcu,
    );
    assert_eq!(s, LangLoadState::Ready);
    assert_eq!(
        step_lang_load(&mut s, LangLoadEvent::WarmFailed),
        LangLoadEffect::UseIcu,
    );
    assert_eq!(s, LangLoadState::Ready);

    // Warming -> WarmFailed -> Unavailable (terminal fallback).
    let mut u = LangLoadState::Unloaded;
    assert_eq!(
        step_lang_load(&mut u, LangLoadEvent::Encountered),
        LangLoadEffect::SpawnWarmAndFallback,
    );
    assert_eq!(
        step_lang_load(&mut u, LangLoadEvent::WarmFailed),
        LangLoadEffect::Fallback,
    );
    assert_eq!(u, LangLoadState::Unavailable);
    assert_eq!(
        step_lang_load(&mut u, LangLoadEvent::Encountered),
        LangLoadEffect::Fallback,
    );
    assert_eq!(u, LangLoadState::Unavailable);
    assert_eq!(
        step_lang_load(&mut u, LangLoadEvent::WarmSucceeded),
        LangLoadEffect::Fallback,
    );
    assert_eq!(u, LangLoadState::Unavailable);

    // Stale events in Unloaded stay Unloaded.
    let mut idle = LangLoadState::Unloaded;
    for ev in [
        LangLoadEvent::SpawnFailed,
        LangLoadEvent::WarmSucceeded,
        LangLoadEvent::WarmFailed,
    ] {
        assert_eq!(step_lang_load(&mut idle, ev), LangLoadEffect::Fallback);
        assert_eq!(idle, LangLoadState::Unloaded);
    }
}

#[test]
fn win32_lang_load_table_is_per_language_and_claims_once() {
    use win32_state::{ComplexLang, LangLoadEffect, LangLoadEvent, LangLoadState, LangLoadTable};

    let table = LangLoadTable::new();
    let all = [
        ComplexLang::Th,
        ComplexLang::Lo,
        ComplexLang::Km,
        ComplexLang::My,
        ComplexLang::Ja,
    ];
    for lang in all {
        assert_eq!(table.state(lang), LangLoadState::Unloaded);
    }

    // Encountering Japanese only warms `Ja`; the other 4 languages stay Unloaded.
    assert_eq!(
        table.transition(ComplexLang::Ja, LangLoadEvent::Encountered),
        LangLoadEffect::SpawnWarmAndFallback,
    );
    assert_eq!(table.state(ComplexLang::Ja), LangLoadState::Warming);
    for other in [ComplexLang::Th, ComplexLang::Lo, ComplexLang::Km, ComplexLang::My] {
        assert_eq!(table.state(other), LangLoadState::Unloaded);
    }

    // Second encounter while Warming falls back without re-claiming.
    assert_eq!(
        table.transition(ComplexLang::Ja, LangLoadEvent::Encountered),
        LangLoadEffect::Fallback,
    );

    // Completing `Ja` switches only `Ja` to Ready.
    assert_eq!(
        table.transition(ComplexLang::Ja, LangLoadEvent::WarmSucceeded),
        LangLoadEffect::UseIcu,
    );
    assert_eq!(table.state(ComplexLang::Ja), LangLoadState::Ready);
    assert_eq!(
        table.transition(ComplexLang::Ja, LangLoadEvent::Encountered),
        LangLoadEffect::UseIcu,
    );
    for other in [ComplexLang::Th, ComplexLang::Lo, ComplexLang::Km, ComplexLang::My] {
        assert_eq!(table.state(other), LangLoadState::Unloaded);
    }

    // Spawn failure on Thai rolls back to Unloaded, retry claims again, then WarmFailed marks
    // Unavailable without disturbing `Ja` or untouched languages.
    assert_eq!(
        table.transition(ComplexLang::Th, LangLoadEvent::Encountered),
        LangLoadEffect::SpawnWarmAndFallback,
    );
    assert_eq!(
        table.transition(ComplexLang::Th, LangLoadEvent::SpawnFailed),
        LangLoadEffect::Fallback,
    );
    assert_eq!(table.state(ComplexLang::Th), LangLoadState::Unloaded);
    assert_eq!(
        table.transition(ComplexLang::Th, LangLoadEvent::Encountered),
        LangLoadEffect::SpawnWarmAndFallback,
    );
    assert_eq!(
        table.transition(ComplexLang::Th, LangLoadEvent::WarmFailed),
        LangLoadEffect::Fallback,
    );
    assert_eq!(table.state(ComplexLang::Th), LangLoadState::Unavailable);
    assert_eq!(table.state(ComplexLang::Ja), LangLoadState::Ready);
    for other in [ComplexLang::Lo, ComplexLang::Km, ComplexLang::My] {
        assert_eq!(table.state(other), LangLoadState::Unloaded);
    }
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[test]
fn win32_lang_load_table_concurrent_encounter_claims_single_warm() {
    use std::sync::{Arc, Barrier};
    use win32_state::{ComplexLang, LangLoadEffect, LangLoadEvent, LangLoadState, LangLoadTable};

    let table = Arc::new(LangLoadTable::new());
    let threads = 8usize;
    let barrier = Arc::new(Barrier::new(threads));
    let mut handles = Vec::with_capacity(threads);
    for _ in 0..threads {
        let t = Arc::clone(&table);
        let b = Arc::clone(&barrier);
        handles.push(std::thread::spawn(move || {
            b.wait();
            t.transition(ComplexLang::Km, LangLoadEvent::Encountered)
        }));
    }
    let mut claimed = 0usize;
    let mut fallbacks = 0usize;
    for h in handles {
        match h.join().unwrap() {
            LangLoadEffect::SpawnWarmAndFallback => claimed += 1,
            LangLoadEffect::Fallback => fallbacks += 1,
            LangLoadEffect::UseIcu => panic!("unwarmed slot cannot transition to UseIcu"),
        }
    }
    assert_eq!(claimed, 1, "exactly one caller must win the Unloaded -> Warming claim");
    assert_eq!(fallbacks, threads - 1);
    assert_eq!(table.state(ComplexLang::Km), LangLoadState::Warming);
}

#[test]
fn win32_lang_load_table_defers_warm_until_first_frame_presented() {
    use win32_state::{ComplexLang, LangLoadEffect, LangLoadEvent, LangLoadState, LangLoadTable};

    // Pure ASCII/Latin launch: first_frame_presented() drains an empty bitmask (0 warms).
    let ascii_only = LangLoadTable::new();
    assert_eq!(ascii_only.pending_mask(), 0);
    assert_eq!(ascii_only.mark_first_frame_presented(), 0);
    assert_eq!(ascii_only.mark_first_frame_presented(), 0);

    // Complex-script encounters before presentation record pending bits while leaving every slot
    // Unloaded so cold launch never touches the Windows DLL loader lock.
    let table = LangLoadTable::new();
    assert_eq!(table.encounter(ComplexLang::Ja), LangLoadEffect::Fallback);
    assert_eq!(table.encounter(ComplexLang::Ja), LangLoadEffect::Fallback);
    assert_eq!(table.encounter(ComplexLang::Th), LangLoadEffect::Fallback);
    assert_eq!(table.state(ComplexLang::Ja), LangLoadState::Unloaded);
    assert_eq!(table.state(ComplexLang::Th), LangLoadState::Unloaded);
    assert_eq!(
        table.pending_mask(),
        ComplexLang::Ja.bit() | ComplexLang::Th.bit(),
    );

    // Presentation opens the gate and drains only the languages seen during frame 1.
    let pending = table.mark_first_frame_presented();
    assert_eq!(pending, ComplexLang::Ja.bit() | ComplexLang::Th.bit());
    assert_eq!(table.pending_mask(), 0);
    assert_eq!(table.mark_first_frame_presented(), 0);

    // Post-presentation encounters now claim Warming on demand per language.
    assert_eq!(
        table.encounter(ComplexLang::Ja),
        LangLoadEffect::SpawnWarmAndFallback,
    );
    assert_eq!(table.state(ComplexLang::Ja), LangLoadState::Warming);
    assert_eq!(table.state(ComplexLang::Lo), LangLoadState::Unloaded);

    assert_eq!(
        table.transition(ComplexLang::Ja, LangLoadEvent::WarmSucceeded),
        LangLoadEffect::UseIcu,
    );
    assert_eq!(table.encounter(ComplexLang::Ja), LangLoadEffect::UseIcu);
}

#[cfg(target_os = "windows")]
mod win32_live {
    use super::*;
    use std::time::Duration;
    use win32_state::{ComplexLang, LangLoadState};

    fn wait_settled(lang: ComplexLang) -> LangLoadState {
        let deadline = rune_core::time::now() + Duration::from_secs(5);
        loop {
            let state = super::super::win32::lang_state_for_test(lang);
            if state != LangLoadState::Warming || rune_core::time::now() >= deadline {
                return state;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn assert_dictionary_segments(text: &str, label: &str) {
        let ends = words(text);
        let parts = slices(text, &ends);
        assert_eq!(ends.last(), Some(&text.len()), "{label}: must end at text.len()");
        assert!(
            parts.len() > 1,
            "{label}: expected multi-word dictionary split, got single segment {parts:?}"
        );
        assert!(
            parts.len() < text.chars().count(),
            "{label}: expected dictionary grouping (fewer than {} chars), got {parts:?}",
            text.chars().count()
        );
    }

    #[test]
    fn empty_and_ascii_fast_path() {
        assert!(words("").is_empty());
        assert!(word_ends("").is_empty());
        let text = "can't foo.bar 1.5 v1.2.3 snake_case_name()";
        assert_eq!(
            slices(text, &word_ends(text)),
            vec!["can't", " ", "foo", ".", "bar", " ", "1.5", " ", "v1.2.3", " ", "snake_case_name", "(", ")"]
        );
    }

    #[test]
    fn install_is_lazy_and_idempotent() {
        super::super::install();
        super::super::install();
        super::super::first_frame_presented();
    }

    #[test]
    fn dictionary_words_filters_uax14_no_break_cases() {
        // Open the cold-launch gate, trigger warming for Thai and Khmer, and wait for both slots
        // to settle so UAX #14 filtering is exercised against live icu.dll boundaries when Ready.
        super::super::first_frame_presented();
        let mut out = Vec::new();
        super::super::win32::dictionary_words("ภาษาไทย", "th", &mut out);
        super::super::win32::dictionary_words("ភាសាខ្មែរ", "km", &mut out);
        let th_state = wait_settled(ComplexLang::Th);
        let km_state = wait_settled(ComplexLang::Km);
        assert!(
            matches!(th_state, LangLoadState::Ready | LangLoadState::Unavailable),
            "expected Thai slot to settle, got {th_state:?}",
        );
        assert!(
            matches!(km_state, LangLoadState::Ready | LangLoadState::Unavailable),
            "expected Khmer slot to settle, got {km_state:?}",
        );

        out.clear();
        super::super::win32::dictionary_words("\u{0E31}\u{0308}", "th", &mut out);
        assert!(out.is_empty(), "marks-only Thai run must not break: {out:?}");

        super::super::win32::dictionary_words("\u{17D6}\u{17D6}", "km", &mut out);
        assert!(out.is_empty(), "Khmer non-starter pair must not break: {out:?}");

        super::super::win32::dictionary_words("", "ja", &mut out);
        assert!(out.is_empty());
    }

    #[test]
    fn lazy_warm_and_dictionary_word_boundaries() {
        // Trigger lazy background warm for Japanese and Thai without stalling the caller, then
        // open the cold-launch gate (flushing any pre-presentation pending bits if not yet open).
        let ja_sample = "私は日本語を話します";
        let th_sample = "ภาษาไทยเป็นภาษาประจำชาติของประเทศไทย";
        let initial_ja = words(ja_sample);
        let initial_th = words(th_sample);
        assert_eq!(initial_ja.last(), Some(&ja_sample.len()));
        assert_eq!(initial_th.last(), Some(&th_sample.len()));
        super::super::first_frame_presented();

        let ja_state = wait_settled(ComplexLang::Ja);
        let th_state = wait_settled(ComplexLang::Th);
        assert!(
            matches!(ja_state, LangLoadState::Ready | LangLoadState::Unavailable),
            "expected Japanese slot to settle, got {ja_state:?}"
        );
        assert!(
            matches!(th_state, LangLoadState::Ready | LangLoadState::Unavailable),
            "expected Thai slot to settle, got {th_state:?}"
        );

        if ja_state == LangLoadState::Ready {
            let jp_single = "xx 日本語 yy";
            assert_eq!(slices(jp_single, &words(jp_single)), vec!["xx", " ", "日本語", " ", "yy"]);
            assert_dictionary_segments(ja_sample, "Japanese");

            // Exercise the uncached ubrk_open/ubrk_close fallback path directly.
            let uncached = super::super::win32::word_bounds_uncached_for_test(
                ja_sample,
                ComplexLang::Ja,
            )
            .expect("uncached Japanese segmentation should succeed when icu.dll is ready");
            assert!(!uncached.is_empty());
        }

        if th_state == LangLoadState::Ready {
            assert_dictionary_segments(th_sample, "Thai");

            // Exercise thread-local iterator reuse across varying lengths and surrogate pairs.
            let long = th_sample.repeat(8);
            let long_ends = words(&long);
            assert_eq!(long_ends.last(), Some(&long.len()));
            assert_eq!(slices(&long, &long_ends).concat(), long);

            let short = "ภาษาไทย";
            let short_ends = words(short);
            assert_eq!(slices(short, &short_ends).concat(), short);

            let mixed = "😀日本語𠮷ภาษาไทย🇯🇵";
            let mixed_ends = words(mixed);
            let mixed_parts = slices(mixed, &mixed_ends);
            assert_eq!(mixed_parts.first(), Some(&"😀"));
            assert_eq!(mixed_parts.concat(), mixed);
        }
    }

    #[test]
    fn southeast_asian_dictionary_bounds_preserve_burmese_word_navigation() {
        super::super::install();
        let samples = [
            (ComplexLang::Th, "th", "ภาษาไทยเป็นภาษาประจำชาติของประเทศไทย"),
            (ComplexLang::Lo, "lo", "ພາສາລາວເປັນພາສາທາງການຂອງປະເທດລາວ"),
            (ComplexLang::Km, "km", "ភាសាខ្មែរជាភាសាផ្លូវការរបស់ប្រទេសកម្ពុជា"),
            (ComplexLang::My, "my", "မြန်မာဘာသာစကားသည်မြန်မာနိုင်ငံ၏ရုံးသုံးဘာသာစကားဖြစ်သည်"),
        ];

        for (lang, code, text) in samples {
            let mut dict_out = Vec::new();
            super::super::win32::dictionary_words(text, code, &mut dict_out);
            let state = wait_settled(lang);
            assert!(
                matches!(state, LangLoadState::Ready | LangLoadState::Unavailable),
                "{code}: expected slot to settle, got {state:?}",
            );
            if state != LangLoadState::Ready {
                continue;
            }
            assert!(
                !dict_out.is_empty(),
                "{code}: expected interior UBRK_WORD dictionary breaks in {text:?}",
            );
            for &b in &dict_out {
                assert!(b > 0 && b < text.len() && text.is_char_boundary(b));
            }

            let uncached = super::super::win32::word_bounds_uncached_for_test(text, lang)
                .expect("uncached UBRK_WORD should succeed when icu.dll is ready");
            let expected_filtered: Vec<usize> = uncached
                .into_iter()
                .filter(|&b| super::super::is_valid_dictionary_boundary(text, b))
                .collect();
            assert_eq!(
                dict_out, expected_filtered,
                "{code}: cached dictionary_words must match filtered uncached UBRK_WORD",
            );

            // Burmese `၏` (UTF-16 offsets 30 and 31, bytes 90 and 93) must remain distinct word
            // boundaries in both `dictionary_words` and Parley's `Analyzer` (UBRK_LINE omits them).
            if lang == ComplexLang::My {
                let genitive_start = text.find('၏').expect("Burmese sample contains U+104F");
                let genitive_end = genitive_start + '၏'.len_utf8();
                assert!(
                    dict_out.contains(&genitive_start) && dict_out.contains(&genitive_end),
                    "Burmese dictionary_words must preserve word boundaries around U+104F ({genitive_start}, {genitive_end}): {dict_out:?}",
                );
                let mut analyzer = crate::engine::Analyzer::default();
                let mut analysis = crate::engine::Analysis::default();
                analyzer.analyze(
                    text,
                    crate::engine::BaseDirection::Auto,
                    crate::engine::AnalysisMode::default(),
                    crate::engine::LineBreakConfig::default(),
                    &[],
                    &mut analysis,
                );
                let engine_words: Vec<usize> = text
                    .char_indices()
                    .zip(analysis.info.iter())
                    .filter_map(|((byte, _), info)| info.is_word_boundary().then_some(byte))
                    .collect();
                assert!(
                    engine_words.contains(&genitive_start) && engine_words.contains(&genitive_end),
                    "Engine word navigation must preserve Burmese boundaries around U+104F ({genitive_start}, {genitive_end}): {engine_words:?}",
                );
            }
        }
    }

    #[test]
    fn engine_wraps_spaceless_sea_paragraphs_at_narrow_width() {
        let mut ts = crate::TextSystem::default();
        let style = rune_core::tok::TextStyle::new(15.0, 400.0).lh(22.0);
        for (lang, label, text) in [
            (ComplexLang::Th, "Thai", "ภาษาไทยเป็นภาษาประจำชาติของประเทศไทย"),
            (ComplexLang::Lo, "Lao", "ພາສາລາວເປັນພາສາທາງການຂອງປະເທດລາວ"),
            (ComplexLang::Km, "Khmer", "ភាសាខ្មែរជាភាសាផ្លូវការរបស់ប្រទេសកម្ពុជា"),
            (
                ComplexLang::My,
                "Burmese",
                "မြန်မာဘာသာစကားသည်မြန်မာနိုင်ငံ၏ရုံးသုံးဘာသာစကားဖြစ်သည်",
            ),
        ] {
            let layout = ts.layout_blocks_inner(
                text,
                &[],
                &[],
                &[],
                style,
                1.0,
                Some(60.0),
                crate::Alignment::Start,
                false,
                true,
            );
            let state = wait_settled(lang);
            assert!(
                matches!(state, LangLoadState::Ready | LangLoadState::Unavailable),
                "{label}: expected slot to settle, got {state:?}",
            );
            if state == LangLoadState::Ready {
                assert!(
                    layout.len() >= 2,
                    "{label}: expected Parley to wrap spaceless text at 60px via icu.dll, got {} line(s)",
                    layout.len(),
                );
            }
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn manifest_omits_windows_baked_line_dictionaries_by_default() {
    let manifest = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"))
        .expect("read crates/rune-text/Cargo.toml");
    assert!(
        manifest.contains("segmenter-dictionaries = []"),
        "segmenter-dictionaries must remain opt-in without parley"
    );
    assert!(!manifest.contains("parley"), "rune-text manifest must not depend on parley");
    let win_section = manifest
        .split(r#"[target.'cfg(target_os = "windows")'.dependencies]"#)
        .nth(1)
        .and_then(|s| s.split("\n[").next())
        .expect("windows target dependency table");
    assert!(
        !win_section.contains("line-dictionaries"),
        "default Windows build must delegate SEA line breaks to icu.dll instead of linking baked line dictionaries"
    );
}

#[cfg(target_vendor = "apple")]
mod macos_live {
    use super::*;

    fn assert_dictionary_segments(text: &str, label: &str) {
        let ends = words(text);
        let parts = slices(text, &ends);
        assert_eq!(ends.last(), Some(&text.len()), "{label}: must end at text.len()");
        assert!(
            parts.len() > 1,
            "{label}: expected multi-word dictionary split, got single segment {parts:?}"
        );
        assert!(
            parts.len() < text.chars().count(),
            "{label}: expected dictionary grouping (fewer than {} chars), got {parts:?}",
            text.chars().count()
        );
    }

    #[test]
    fn empty_and_ascii_fast_path() {
        assert!(words("").is_empty());
        assert!(word_ends("").is_empty());
        let text = "can't foo.bar 1.5 v1.2.3 snake_case_name()";
        assert_eq!(
            slices(text, &word_ends(text)),
            vec!["can't", " ", "foo", ".", "bar", " ", "1.5", " ", "v1.2.3", " ", "snake_case_name", "(", ")"]
        );
    }

    #[test]
    fn japanese_and_chinese_word_boundaries() {
        let jp_single = "xx 日本語 yy";
        #[cfg(feature = "apple-private-apis")]
        assert_eq!(slices(jp_single, &words(jp_single)), vec!["xx", " ", "日本語", " ", "yy"]);
        #[cfg(not(feature = "apple-private-apis"))]
        {
            // `CFStringTokenizer` uses Apple's MeCab splitter for Japanese, which splits
            // compounds such as `日本語` into `["日本", "語"]`.
            let parts = slices(jp_single, &words(jp_single));
            assert!(
                parts == ["xx", " ", "日本語", " ", "yy"]
                    || parts == ["xx", " ", "日本", "語", " ", "yy"],
                "unexpected Japanese word split for {jp_single:?}: {parts:?}"
            );
        }

        assert_dictionary_segments("私は日本語を話します", "Japanese");
        assert_dictionary_segments("東京大阪名古屋の天気予報", "Japanese CJK+kana");
        assert_dictionary_segments("中文文本测试", "Simplified Chinese");
        assert_dictionary_segments("今天天气真好我们去公园散步", "Simplified Chinese sentence");
        assert_dictionary_segments("繁體中文斷詞測試", "Traditional Chinese");
    }

    #[test]
    fn southeast_asian_word_boundaries() {
        assert_dictionary_segments("ภาษาไทยเป็นภาษาประจำชาติของประเทศไทย", "Thai");
        assert_dictionary_segments("ພາສາລາວເປັນພາສາທາງການຂອງປະເທດລາວ", "Lao");
        assert_dictionary_segments("ភាសាខ្មែរជាភាសាផ្លូវការរបស់ប្រទេសកម្ពុជា", "Khmer");
        assert_dictionary_segments("မြန်မာဘာသာစကားသည်မြန်မာနိုင်ငံ၏ရုံးသုံးဘာသာစကားဖြစ်သည်", "Burmese");
    }

    #[test]
    fn surrogate_pairs_interleaved_with_complex_scripts() {
        let text = "😀日本語𠮷ภาษาไทย🇯🇵";
        let ends = words(text);
        let parts = slices(text, &ends);
        assert_eq!(ends.last(), Some(&text.len()));
        assert_eq!(parts.first(), Some(&"😀"));
        assert_eq!(parts.concat(), text);
    }

    #[test]
    fn thread_local_tokenizer_reuse_resets_across_lengths_and_scripts() {
        let long = "ภาษาไทยเป็นภาษาประจำชาติของประเทศไทย".repeat(8);
        let short = "ภาษาไทย";
        let long_ends = words(&long);
        assert_eq!(long_ends.last(), Some(&long.len()));
        let short_ends = words(short);
        assert_eq!(slices(short, &short_ends).concat(), short);
        assert_eq!(short_ends.last(), Some(&short.len()));
        // Alternate rapidly across scripts.
        for sample in ["日本語", "ພາສາລາວ", "ភាសាខ្មែរ", "မြန်မာဘာသာ", "中文测试", "ภาษาไทย"] {
            let ends = words(sample);
            assert_eq!(slices(sample, &ends).concat(), sample);
            assert_eq!(ends.last(), Some(&sample.len()));
        }
    }

    #[test]
    fn dictionary_words_filters_uax14_no_break_cases() {
        let mut out = Vec::new();
        super::super::macos::dictionary_words("\u{0E31}\u{0308}", "th", &mut out);
        assert!(out.is_empty(), "marks-only Thai run must not break: {out:?}");

        super::super::macos::dictionary_words("\u{17D6}\u{17D6}", "km", &mut out);
        assert!(out.is_empty(), "Khmer non-starter pair must not break: {out:?}");

        super::super::macos::dictionary_words("", "ja", &mut out);
        assert!(out.is_empty());

        for (sample, lang) in [
            ("ภาษาไทยเป็นภาษาประจำชาติ", "th"),
            ("ພາສາລາວເປັນພາສາທາງການ", "lo"),
            ("ភាសាខ្មែរជាភាសាផ្លូវការ", "km"),
            ("မြန်မာဘာသာစကားသည်", "my"),
            ("私は日本語を話します", "ja"),
        ] {
            out.clear();
            super::super::macos::dictionary_words(sample, lang, &mut out);
            assert!(!out.is_empty(), "{lang}: expected interior dictionary breaks in {sample:?}");
            for &b in &out {
                assert!(b > 0 && b < sample.len() && sample.is_char_boundary(b));
            }
        }
    }

    #[test]
    fn engine_wraps_spaceless_sea_paragraphs_at_narrow_width() {
        let mut ts = crate::TextSystem::default();
        let style = rune_core::tok::TextStyle::new(15.0, 400.0).lh(22.0);
        for (label, text) in [
            ("Thai", "ภาษาไทยเป็นภาษาประจำชาติของประเทศไทย"),
            ("Lao", "ພາສາລາວເປັນພາສາທາງການຂອງປະເທດລາວ"),
            ("Khmer", "ភាសាខ្មែរជាភាសាផ្លូវការរបស់ប្រទេសកម្ពុជា"),
            ("Burmese", "မြန်မာဘာသာစကားသည်မြန်မာနိုင်ငံ၏ရုံးသုံးဘာသာစကားဖြစ်သည်"),
        ] {
            let layout = ts.layout_blocks_inner(
                text,
                &[],
                &[],
                &[],
                style,
                1.0,
                Some(60.0),
                crate::Alignment::Start,
                false,
                true,
            );
            assert!(
                layout.len() >= 2,
                "{label}: expected Parley to wrap spaceless text at 60px, got {} line(s)",
                layout.len()
            );
        }
    }
}