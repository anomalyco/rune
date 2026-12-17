use rune_unicode::{Script as UScript, script};

use super::{build_script_map, char_script_tag, script_iso_tag, script_runs};

#[test]
fn const_iso15924_table_maps_major_and_recent_scripts() {
    let cases = [
        (UScript::Common, *b"Zyyy"),
        (UScript::Inherited, *b"Zinh"),
        (UScript::Unknown, *b"Zzzz"),
        (UScript::Latin, *b"Latn"),
        (UScript::Arabic, *b"Arab"),
        (UScript::Devanagari, *b"Deva"),
        (UScript::Han, *b"Hani"),
        (UScript::Hiragana, *b"Hira"),
        (UScript::Katakana, *b"Kana"),
        (UScript::Hangul, *b"Hang"),
        (UScript::Thai, *b"Thai"),
        (UScript::Myanmar, *b"Mymr"),
        (UScript::Khmer, *b"Khmr"),
        (UScript::Lao, *b"Laoo"),
        (UScript::Cyrillic, *b"Cyrl"),
        (UScript::Greek, *b"Grek"),
        (UScript::Hebrew, *b"Hebr"),
        (UScript::Syriac, *b"Syrc"),
        (UScript::Ethiopic, *b"Ethi"),
        (UScript::Armenian, *b"Armn"),
        (UScript::Bengali, *b"Beng"),
        (UScript::Bopomofo, *b"Bopo"),
        (UScript::Cherokee, *b"Cher"),
        (UScript::Coptic, *b"Copt"),
        (UScript::Georgian, *b"Geor"),
        (UScript::Gujarati, *b"Gujr"),
        (UScript::Gurmukhi, *b"Guru"),
        (UScript::Kannada, *b"Knda"),
        (UScript::Malayalam, *b"Mlym"),
        (UScript::Mongolian, *b"Mong"),
        (UScript::Oriya, *b"Orya"),
        (UScript::Sinhala, *b"Sinh"),
        (UScript::Tamil, *b"Taml"),
        (UScript::Telugu, *b"Telu"),
        (UScript::Thaana, *b"Thaa"),
        (UScript::Tibetan, *b"Tibt"),
        (UScript::CanadianAboriginal, *b"Cans"),
        (UScript::Yi, *b"Yiii"),
        (UScript::Braille, *b"Brai"),
        (UScript::MathematicalNotation, *b"Zmth"),
        (UScript::Symbols, *b"Zsym"),
        (UScript::SymbolsEmoji, *b"Zsye"),
        (UScript::BlisSymbols, *b"Blis"),
        (UScript::Adlam, *b"Adlm"),
        (UScript::Garay, *b"Gara"),
        (UScript::Sunuwar, *b"Sunu"),
        (UScript::BeriaErfe, *b"Berf"),
        (UScript::Sidetic, *b"Sidt"),
        (UScript::TaiYo, *b"Tayo"),
        (UScript::TolongSiki, *b"Tols"),
        (UScript::TraditionalHanWithLatin, *b"Hntl"),
    ];

    for (script, expected) in cases {
        let got = script_iso_tag(script);
        assert_eq!(got, Some(expected), "ISO 15924 mismatch for {script:?}");
        assert!(expected[0].is_ascii_uppercase());
        assert!(expected[1..].iter().all(u8::is_ascii_lowercase));
    }
}

#[test]
fn unicode_codepoints_map_to_expected_iso15924_tags() {
    let samples = [
        ('A', *b"Latn"),
        ('ش', *b"Arab"),
        ('अ', *b"Deva"),
        ('漢', *b"Hani"),
        ('あ', *b"Hira"),
        ('ア', *b"Kana"),
        ('한', *b"Hang"),
        ('ก', *b"Thai"),
        ('က', *b"Mymr"),
        ('ក', *b"Khmr"),
        ('ກ', *b"Laoo"),
        ('Я', *b"Cyrl"),
        ('Ω', *b"Grek"),
        ('א', *b"Hebr"),
        ('ܐ', *b"Syrc"),
        ('ሀ', *b"Ethi"),
    ];
    for (ch, expected) in samples {
        let script = script(ch);
        assert_eq!(
            script_iso_tag(script),
            Some(expected),
            "codepoint {ch:?} ({script:?}) must map to {:?}",
            std::str::from_utf8(&expected),
        );
    }
}

#[test]
fn char_script_tag_and_script_runs_preserve_marks_and_extensions() {
    let registered = build_script_map([
        (b"Hebr", "SBL Hebrew"),
        (b"Arab", "Scheherazade New"),
        (b"Deva", "Noto Sans Devanagari"),
        (b"Thai", "Noto Sans Thai"),
    ]);

    assert_eq!(char_script_tag('ש', &registered), Some(*b"Hebr"));
    assert_eq!(char_script_tag('ع', &registered), Some(*b"Arab"));
    assert_eq!(char_script_tag('क', &registered), Some(*b"Deva"));
    assert_eq!(char_script_tag('ก', &registered), Some(*b"Thai"));
    assert_eq!(char_script_tag('A', &registered), None);
    assert_eq!(char_script_tag(' ', &registered), None);

    // Hebrew with niqqud (Inherited) + Arabic with Arabic comma (Common with Script_Extensions).
    let sample = "hi שָׁלוֹם عربي، ภาษาไทย!";
    let runs = script_runs(sample, &registered);
    let slices: Vec<(&str, [u8; 4])> = runs.into_iter().map(|(r, t)| (&sample[r], t)).collect();
    assert_eq!(
        slices,
        vec![
            ("שָׁלוֹם", *b"Hebr"),
            ("عربي،", *b"Arab"),
            ("ภาษาไทย", *b"Thai"),
        ],
    );
}

#[test]
fn script_runs_include_cjk_common_punctuation_and_preserve_neighboring_cjk_script() {
    let hani_only = build_script_map([(b"Hani", "UserZH")]);
    fn slice_runs<'a>(s: &'a str, map: &super::ScriptFallbackMap) -> Vec<(&'a str, [u8; 4])> {
        script_runs(s, map).into_iter().map(|(r, t)| (&s[r], t)).collect()
    }
    assert_eq!(slice_runs("hi 测试？，。！：； end", &hani_only), vec![("测试？，。！：；", *b"Hani")]);
    assert_eq!(slice_runs("hello？world", &hani_only), vec![("？", *b"Hani")]);
    assert_eq!(slice_runs("？", &hani_only), vec![("？", *b"Hani")]);
    assert_eq!(char_script_tag('？', &hani_only), Some(*b"Hani"));
    assert_eq!(char_script_tag('?', &hani_only), None);

    // Adjacent/leading Hiragana, Katakana, and Hangul overrides keep their own script rather than
    // switching `？` / `、` / `。` / `（）` to `Hani`.
    let multi = build_script_map([
        (b"Hani", "UserZH"),
        (b"Hira", "UserHira"),
        (b"Kana", "UserKana"),
        (b"Hang", "UserHang"),
        (b"Hebr", "UserHebr"),
    ]);
    assert_eq!(slice_runs("あ？、。", &multi), vec![("あ？、。", *b"Hira")]);
    assert_eq!(slice_runs("（あ）", &multi), vec![("（あ）", *b"Hira")]);
    assert_eq!(slice_runs("テスト！", &multi), vec![("テスト！", *b"Kana")]);
    assert_eq!(slice_runs("안녕？", &multi), vec![("안녕？", *b"Hang")]);
    assert_eq!(slice_runs("שָׁלוֹם？", &multi), vec![("שָׁלוֹם", *b"Hebr"), ("？", *b"Hani")]);

    assert_eq!(slice_runs("（（（あ", &multi), vec![("（（（あ", *b"Hira")]);
    assert_eq!(slice_runs("（（A（（い）", &multi), vec![("（（", *b"Hani"), ("（（い）", *b"Hira")]);

    let many_q = "？".repeat(2_048);
    assert_eq!(script_runs(&many_q, &hani_only), vec![(0..many_q.len(), *b"Hani")]);
    let mut many_then_hira = many_q.clone();
    many_then_hira.push('あ');
    assert_eq!(script_runs(&many_then_hira, &multi), vec![(0..many_then_hira.len(), *b"Hira")]);

    // Without a `Hani` entry, standalone `？` stays unmapped while `あ？` still inherits `Hira`.
    let hira_only = build_script_map([(b"Hira", "UserHira")]);
    assert!(script_runs("？", &hira_only).is_empty());
    assert_eq!(slice_runs("あ？", &hira_only), vec![("あ？", *b"Hira")]);
}
