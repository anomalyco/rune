//! Unit tests for Linux system `libicuuc.so` delegation, manifest dictionary gating for Apple
//! (macOS/iOS) and Linux targets, and `LangLoadTable::new_open()` state transitions.

use super::{win32_state, words_with_complex_segmenter};

fn slices<'a>(text: &'a str, ends: &[usize]) -> Vec<&'a str> {
    let mut out = Vec::with_capacity(ends.len());
    let mut start = 0;
    for &end in ends {
        out.push(&text[start..end]);
        start = end;
    }
    out
}

#[test]
fn open_load_table_warms_on_first_encounter_without_gate() {
    use win32_state::{ComplexLang, LangLoadEffect, LangLoadEvent, LangLoadState, LangLoadTable};

    let table = LangLoadTable::new_open();
    assert_eq!(table.pending_mask(), 0);
    assert_eq!(table.state(ComplexLang::Ja), LangLoadState::Unloaded);

    assert_eq!(
        table.encounter(ComplexLang::Ja),
        LangLoadEffect::SpawnWarmAndFallback,
    );
    assert_eq!(table.state(ComplexLang::Ja), LangLoadState::Warming);
    assert_eq!(table.encounter(ComplexLang::Ja), LangLoadEffect::Fallback);

    assert_eq!(
        table.transition(ComplexLang::Ja, LangLoadEvent::WarmSucceeded),
        LangLoadEffect::UseIcu,
    );
    assert_eq!(table.encounter(ComplexLang::Ja), LangLoadEffect::UseIcu);

    assert_eq!(
        table.encounter(ComplexLang::Th),
        LangLoadEffect::SpawnWarmAndFallback,
    );
    assert_eq!(
        table.transition(ComplexLang::Th, LangLoadEvent::WarmFailed),
        LangLoadEffect::Fallback,
    );
    assert_eq!(table.state(ComplexLang::Th), LangLoadState::Unavailable);
    assert_eq!(table.encounter(ComplexLang::Th), LangLoadEffect::Fallback);
}

#[test]
fn unavailable_icu_falls_back_cleanly_to_rule_based_boundaries() {
    let sample = "Hello ภาษาไทย 123 日本語 world";
    let ends = words_with_complex_segmenter(sample, |_, _, _| false);
    assert_eq!(
        slices(sample, &ends),
        vec!["Hello", " ", "ภาษาไทย", " ", "123", " ", "日本語", " ", "world"],
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn manifest_omits_ios_and_linux_baked_complex_scripts_by_default() {
    let manifest = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"))
        .expect("read crates/rune-text/Cargo.toml");
    assert!(
        manifest.contains(r#"not(target_vendor = "apple")"#),
        "default Apple (macOS + iOS) builds must delegate to libicucore.A.dylib instead of linking parley/complex-scripts",
    );
    assert!(
        manifest.contains(r#"not(target_os = "linux")"#),
        "default Linux builds must delegate to libicuuc.so instead of linking parley/complex-scripts",
    );
    assert!(
        manifest.contains(r#"segmenter-dictionaries = ["parley/complex-scripts"]"#),
        "segmenter-dictionaries opt-in feature must remain available for minimal/air-gapped containers",
    );
}

#[cfg(all(target_os = "linux", not(feature = "segmenter-dictionaries")))]
mod linux_live {
    use std::time::Duration;

    use super::super::{word_ends, words};
    use super::slices;
    use super::win32_state::{ComplexLang, LangLoadState};

    fn wait_settled(lang: ComplexLang) -> LangLoadState {
        let deadline = rune_core::time::now() + Duration::from_secs(5);
        loop {
            let state = super::super::unix::lang_state_for_test(lang);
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
            "{label}: expected multi-word dictionary split, got single segment {parts:?}",
        );
        assert!(
            parts.len() < text.chars().count(),
            "{label}: expected dictionary grouping (fewer than {} chars), got {parts:?}",
            text.chars().count(),
        );
    }

    #[test]
    fn missing_soname_returns_none_gracefully() {
        assert!(
            !super::super::unix::try_dlopen_for_test(
                c"libicuuc_nonexistent_rune_probe.so.999",
                Some(999),
            ),
            "probing a nonexistent libicuuc soname must return None without panicking",
        );
    }

    #[test]
    fn empty_and_ascii_fast_path() {
        assert!(words("").is_empty());
        assert!(word_ends("").is_empty());
        let text = "can't foo.bar 1.5 v1.2.3 snake_case_name()";
        assert_eq!(
            slices(text, &word_ends(text)),
            vec![
                "can't",
                " ",
                "foo",
                ".",
                "bar",
                " ",
                "1.5",
                " ",
                "v1.2.3",
                " ",
                "snake_case_name",
                "(",
                ")",
            ],
        );
    }

    #[test]
    fn install_is_lazy_and_idempotent() {
        super::super::install();
        super::super::install();
    }

    #[test]
    fn dictionary_words_filters_uax14_no_break_cases() {
        let mut out = Vec::new();
        super::super::unix::dictionary_words("ภาษาไทย", "th", &mut out);
        super::super::unix::dictionary_words("ភាសាខ្មែរ", "km", &mut out);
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
        super::super::unix::dictionary_words("\u{0E31}\u{0308}", "th", &mut out);
        assert!(out.is_empty(), "marks-only Thai run must not break: {out:?}");

        super::super::unix::dictionary_words("\u{17D6}\u{17D6}", "km", &mut out);
        assert!(out.is_empty(), "Khmer non-starter pair must not break: {out:?}");

        super::super::unix::dictionary_words("", "ja", &mut out);
        assert!(out.is_empty());
    }

    #[test]
    fn lazy_warm_and_dictionary_word_boundaries() {
        let ja_sample = "私は日本語を話します";
        let th_sample = "ภาษาไทยเป็นภาษาประจำชาติของประเทศไทย";
        let initial_ja = words(ja_sample);
        let initial_th = words(th_sample);
        assert_eq!(initial_ja.last(), Some(&ja_sample.len()));
        assert_eq!(initial_th.last(), Some(&th_sample.len()));

        let ja_state = wait_settled(ComplexLang::Ja);
        let th_state = wait_settled(ComplexLang::Th);
        assert!(
            matches!(ja_state, LangLoadState::Ready | LangLoadState::Unavailable),
            "expected Japanese slot to settle, got {ja_state:?}",
        );
        assert!(
            matches!(th_state, LangLoadState::Ready | LangLoadState::Unavailable),
            "expected Thai slot to settle, got {th_state:?}",
        );

        if ja_state == LangLoadState::Ready {
            let jp_single = "xx 日本語 yy";
            assert_eq!(slices(jp_single, &words(jp_single)), vec!["xx", " ", "日本語", " ", "yy"]);
            assert_dictionary_segments(ja_sample, "Japanese");

            let uncached = super::super::unix::word_bounds_uncached_for_test(
                ja_sample,
                ComplexLang::Ja,
            )
            .expect("uncached Japanese segmentation should succeed when libicuuc.so is ready");
            assert!(!uncached.is_empty());
        }

        if th_state == LangLoadState::Ready {
            assert_dictionary_segments(th_sample, "Thai");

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
            super::super::unix::dictionary_words(text, code, &mut dict_out);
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

            let uncached = super::super::unix::word_bounds_uncached_for_test(text, lang)
                .expect("uncached UBRK_WORD should succeed when libicuuc.so is ready");
            let expected_filtered: Vec<usize> = uncached
                .into_iter()
                .filter(|&b| super::super::is_valid_dictionary_boundary(text, b))
                .collect();
            assert_eq!(
                dict_out, expected_filtered,
                "{code}: cached dictionary_words must match filtered uncached UBRK_WORD",
            );

            // Burmese `၏` (U+104F) must remain distinct word boundaries in both `dictionary_words`
            // and Parley's `Analyzer` (`UBRK_LINE` omits them).
            if lang == ComplexLang::My {
                let genitive_start = text.find('၏').expect("Burmese sample contains U+104F");
                let genitive_end = genitive_start + '၏'.len_utf8();
                assert!(
                    dict_out.contains(&genitive_start) && dict_out.contains(&genitive_end),
                    "Burmese dictionary_words must preserve word boundaries around U+104F ({genitive_start}, {genitive_end}): {dict_out:?}",
                );
                let mut analyzer = parley_engine::Analyzer::new();
                let mut analysis = parley_engine::Analysis::new();
                analyzer.analyze(text, &parley_engine::AnalysisOptions::default(), &mut analysis);
                let parley_words: Vec<usize> = text
                    .char_indices()
                    .zip(analysis.char_info())
                    .filter_map(|((byte, _), info)| info.is_word_boundary().then_some(byte))
                    .collect();
                assert!(
                    parley_words.contains(&genitive_start) && parley_words.contains(&genitive_end),
                    "Parley word navigation must preserve Burmese boundaries around U+104F ({genitive_start}, {genitive_end}): {parley_words:?}",
                );
            }
        }
    }

    #[test]
    fn parley_wraps_spaceless_sea_paragraphs_at_narrow_width() {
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
                parley::Alignment::Start,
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
                    "{label}: expected Parley to wrap spaceless text at 60px via libicuuc.so, got {} line(s)",
                    layout.len(),
                );
            }
        }
    }
}