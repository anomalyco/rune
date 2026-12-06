//! Unit tests for platform segmenter helpers (cross-platform) and macOS `CFStringTokenizer`
//! delegation (`#[cfg(target_os = "macos")]`).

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

#[cfg(target_os = "macos")]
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
        // Matches `rune-edit`'s `TextEdit` expectation (`日本語` is a single word).
        let jp_single = "xx 日本語 yy";
        assert_eq!(slices(jp_single, &words(jp_single)), vec!["xx", " ", "日本語", " ", "yy"]);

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

    #[cfg(not(feature = "segmenter-dictionaries"))]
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
    fn parley_wraps_spaceless_sea_paragraphs_at_narrow_width() {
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
                parley::Alignment::Start,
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