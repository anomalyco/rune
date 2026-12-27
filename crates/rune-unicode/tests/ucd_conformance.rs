use std::borrow::Cow;
use std::fs;
use std::path::Path;

use rune_unicode::{
    BidiClass, BidiMirroringGlyph, BidiPairedBracketType, CharProps, Decomposed, EastAsianWidth,
    GeneralCategory, GraphemeClusterBreak, IndicConjunctBreak, LineBreakClass, LineBreakOptions,
    LineBreakStrictness, LineBreakWordOption, Script, TABLES_RODATA_BYTES, WordBreak, bidi_class,
    bidi_brackets_match, bidi_mirroring_glyph, canonical_bracket_equivalent,
    canonical_combining_class, ceil_grapheme_boundary, compose_canonical, decompose_canonical_one,
    decompose_nfd, east_asian_width, floor_grapheme_boundary, general_category,
    grapheme_boundaries, grapheme_cluster_break, grapheme_indices, graphemes, has_script_extension,
    indic_conjunct_break, is_bidi_mirrored, is_emoji, is_emoji_modifier, is_emoji_modifier_base,
    is_emoji_presentation, is_extended_pictographic, is_id_continue, is_id_start,
    is_regional_indicator, is_variation_selector, is_xid_continue, is_xid_start,
    line_break_boundaries, line_break_class, lookup, next_grapheme_boundary, normalize_nfc,
    prev_grapheme_boundary, script, script_extensions, split_word_bound_indices, to_nfc, to_nfd,
    word_break, word_break_boundaries,
};

#[test]
fn rodata_budget_within_68_kib() {
    assert_eq!(core::mem::size_of::<CharProps>(), 8);
    assert_eq!(core::mem::align_of::<CharProps>(), 8);
    println!("TABLES_RODATA_BYTES = {TABLES_RODATA_BYTES} B ({:.2} KiB)", TABLES_RODATA_BYTES as f64 / 1024.0);
    assert!(
        TABLES_RODATA_BYTES <= 68 * 1024,
        "TABLES_RODATA_BYTES={TABLES_RODATA_BYTES} exceeded 68 KiB (69632 B)"
    );
}

#[test]
fn ascii_bmp_and_high_plane_constants() {
    assert_eq!(script('A'), Script::Latin);
    assert_eq!(general_category('A'), GeneralCategory::UppercaseLetter);
    assert_eq!(bidi_class('A'), BidiClass::LeftToRight);
    assert_eq!(east_asian_width('A'), EastAsianWidth::Narrow);
    assert_eq!(word_break('A'), WordBreak::ALetter);
    assert_eq!(line_break_class('A'), LineBreakClass::Alphabetic);
    assert_eq!(grapheme_cluster_break('\r'), GraphemeClusterBreak::CR);
    assert_eq!(grapheme_cluster_break('\n'), GraphemeClusterBreak::LF);
    assert_eq!(grapheme_cluster_break('\0'), GraphemeClusterBreak::Control);
    assert_eq!(lookup(' '), lookup(' '));

    // Planes 4..13 unassigned vs noncharacters
    assert_eq!(lookup('\u{40000}'), CharProps::UNASSIGNED);
    assert_eq!(lookup('\u{DFFFD}'), CharProps::UNASSIGNED);
    assert_eq!(lookup('\u{DFFFF}'), CharProps::NONCHARACTER);
    assert_eq!(lookup('\u{4FFFE}'), CharProps::NONCHARACTER);
    assert_eq!(lookup('\u{FFFFE}'), CharProps::NONCHARACTER);
    assert_eq!(lookup('\u{10FFFF}'), CharProps::NONCHARACTER);
    assert_eq!(bidi_class('\u{4FFFE}'), BidiClass::BoundaryNeutral);

    // Plane 14 tags, variation selectors supplement, and default-ignorable tail
    assert_eq!(general_category('\u{E0001}'), GeneralCategory::Format);
    assert!(is_variation_selector('\u{E0100}'));
    assert!(is_variation_selector('\u{E01EF}'));
    assert!(!is_variation_selector('\u{E01F0}'));
    assert_eq!(lookup('\u{E0200}'), CharProps::PLANE14_IGNORABLE);
    assert_eq!(lookup('\u{E0FFF}'), CharProps::PLANE14_IGNORABLE);
    assert_eq!(lookup('\u{E1000}'), CharProps::UNASSIGNED);

    // Planes 15..16 Supplementary PUA
    assert_eq!(lookup('\u{F0000}'), CharProps::PRIVATE_USE);
    assert_eq!(lookup('\u{FFFFD}'), CharProps::PRIVATE_USE);
    assert_eq!(lookup('\u{100000}'), CharProps::PRIVATE_USE);
    assert_eq!(lookup('\u{10FFFD}'), CharProps::PRIVATE_USE);
    assert_eq!(general_category('\u{F0000}'), GeneralCategory::PrivateUse);
    assert_eq!(east_asian_width('\u{F0000}'), EastAsianWidth::Ambiguous);
}

#[test]
fn scripts_iso15924_and_extensions() {
    let cases = [
        (Script::Common, *b"Zyyy"),
        (Script::Inherited, *b"Zinh"),
        (Script::Unknown, *b"Zzzz"),
        (Script::Latin, *b"Latn"),
        (Script::Arabic, *b"Arab"),
        (Script::Devanagari, *b"Deva"),
        (Script::Han, *b"Hani"),
        (Script::Hiragana, *b"Hira"),
        (Script::Katakana, *b"Kana"),
        (Script::Hangul, *b"Hang"),
        (Script::Thai, *b"Thai"),
        (Script::Garay, *b"Gara"),
        (Script::Sunuwar, *b"Sunu"),
        (Script::TuluTigalari, *b"Tutg"),
        (Script::BeriaErfe, *b"Berf"),
        (Script::Sidetic, *b"Sidt"),
        (Script::TaiYo, *b"Tayo"),
        (Script::TolongSiki, *b"Tols"),
        (Script::TraditionalHanWithLatin, *b"Hntl"),
        (Script::Jurchen, *b"Jurc"),
        (Script::ProtoCuneiform, *b"Pcun"),
        (Script::Seal, *b"Seal"),
    ];
    assert_eq!(Script::COUNT, 215);
    for (s, tag) in cases {
        assert_eq!(s.iso15924_tag(), tag, "{s:?}");
    }
    assert!(Script::Common.is_neutral());
    assert!(Script::Inherited.is_neutral());
    assert!(Script::Unknown.is_neutral());
    assert!(!Script::Latin.is_neutral());
    assert!(Script::Han.is_cjk());
    assert!(Script::Hangul.is_cjk());
    assert!(Script::Bopomofo.is_cjk());
    assert!(!Script::Thai.is_cjk());

    assert_eq!(script_extensions('A'), &[Script::Latin]);
    assert!(has_script_extension('A', Script::Latin));
    assert!(!has_script_extension('A', Script::Greek));
    // Arabic comma U+060C extends to Arabic, Syriac, Thaana, ... (not Common)
    assert_eq!(script('\u{060C}'), Script::Common);
    assert!(has_script_extension('\u{060C}', Script::Arabic));
    assert!(has_script_extension('\u{060C}', Script::Syriac));
    assert!(!has_script_extension('\u{060C}', Script::Common));
    assert!(script_extensions('\u{060C}').len() >= 3);
}

#[test]
fn bidi_mirroring_and_paired_brackets() {
    assert_eq!(
        bidi_mirroring_glyph('('),
        BidiMirroringGlyph {
            mirroring_glyph: Some(')'),
            mirrored: true,
            paired_bracket_type: BidiPairedBracketType::Open,
        }
    );
    assert_eq!(
        bidi_mirroring_glyph(')'),
        BidiMirroringGlyph {
            mirroring_glyph: Some('('),
            mirrored: true,
            paired_bracket_type: BidiPairedBracketType::Close,
        }
    );
    assert_eq!(bidi_mirroring_glyph('<').mirroring_glyph, Some('>'));
    assert_eq!(
        bidi_mirroring_glyph('<').paired_bracket_type,
        BidiPairedBracketType::None
    );
    assert_eq!(bidi_mirroring_glyph('\u{2329}').mirroring_glyph, Some('\u{232A}'));
    assert_eq!(bidi_mirroring_glyph('\u{3008}').mirroring_glyph, Some('\u{3009}'));
    assert_eq!(canonical_bracket_equivalent('\u{2329}'), '\u{3008}');
    assert_eq!(canonical_bracket_equivalent('\u{232A}'), '\u{3009}');
    assert!(bidi_brackets_match('\u{232A}', '\u{3009}'));
    assert!(bidi_brackets_match('\u{3009}', '\u{232A}'));
    assert!(!bidi_brackets_match(')', ']'));
    // Mirrored without a mirroring glyph (e.g. U+2140 DOUBLE-STRUCK N-ARY SUMMATION)
    assert!(is_bidi_mirrored('\u{2140}'));
    assert_eq!(
        bidi_mirroring_glyph('\u{2140}'),
        BidiMirroringGlyph {
            mirroring_glyph: None,
            mirrored: true,
            paired_bracket_type: BidiPairedBracketType::None,
        }
    );
    assert_eq!(bidi_mirroring_glyph('A'), BidiMirroringGlyph::default());
}

#[test]
fn emoji_and_identifier_flags() {
    assert!(is_emoji('😀'));
    assert!(is_emoji_presentation('😀'));
    assert!(is_extended_pictographic('😀'));
    assert!(is_emoji('#'));
    assert!(!is_emoji_presentation('#'));
    assert!(is_emoji_modifier('\u{1F3FB}'));
    assert!(is_emoji_modifier_base('\u{1F44B}'));
    assert!(is_variation_selector('\u{FE0F}'));
    assert!(is_regional_indicator('\u{1F1FA}'));
    assert_eq!(indic_conjunct_break('क'), IndicConjunctBreak::Consonant);
    assert_eq!(indic_conjunct_break('\u{094D}'), IndicConjunctBreak::Linker);
    assert_eq!(indic_conjunct_break('\u{200D}'), IndicConjunctBreak::Extend);

    // UAX #31: ID_Start / XID_Start difference (U+037A GREEK YPOGEGRAMMENI, U+309B)
    assert!(is_id_start('a') && is_xid_start('a'));
    assert!(is_id_continue('0') && is_xid_continue('0') && !is_id_start('0'));
    assert!(is_id_start('\u{037A}') && !is_xid_start('\u{037A}'));
    assert!(is_id_start('\u{309B}') && !is_xid_start('\u{309B}'));
    assert!(is_id_continue('\u{0300}') && is_xid_continue('\u{0300}'));
}

#[test]
fn normalization_nfd_and_nfc() {
    assert_eq!(canonical_combining_class('A'), 0);
    assert_eq!(canonical_combining_class('\u{0300}'), 230);
    assert_eq!(canonical_combining_class('\u{0323}'), 220);
    assert_eq!(canonical_combining_class('\u{031B}'), 216);

    assert_eq!(decompose_canonical_one('e'), Decomposed::Singleton('e'));
    assert_eq!(decompose_canonical_one('\u{212B}'), Decomposed::Singleton('Å'));
    assert_eq!(decompose_canonical_one('\u{2126}'), Decomposed::Singleton('Ω'));
    assert_eq!(decompose_canonical_one('\u{1F71}'), Decomposed::Singleton('ά'));
    assert_eq!(decompose_canonical_one('ệ'), Decomposed::Expansion('ẹ', '\u{0302}'));
    assert_eq!(decompose_canonical_one('가'), Decomposed::Expansion('ᄀ', 'ᅡ'));
    assert_eq!(decompose_canonical_one('각'), Decomposed::Expansion('가', 'ᆨ'));
    // CJK compatibility ideograph BMP -> Plane 2 and Plane 2 -> BMP/Plane 2
    assert_ne!(decompose_canonical_one('\u{FA6C}'), Decomposed::Singleton('\u{FA6C}'));
    assert_eq!(decompose_canonical_one('\u{2F800}'), Decomposed::Singleton('\u{4E3D}'));

    assert_eq!(compose_canonical('a', '\u{0308}'), Some('ä'));
    assert_eq!(compose_canonical('ẹ', '\u{0302}'), Some('ệ'));
    assert_eq!(compose_canonical('\u{09C7}', '\u{09BE}'), Some('\u{09CB}'));
    assert_eq!(compose_canonical('ᄀ', 'ᅡ'), Some('가'));
    assert_eq!(compose_canonical('가', 'ᆨ'), Some('각'));
    assert_eq!(compose_canonical('\u{1D157}', '\u{1D165}'), None); // Composition exclusion

    assert!(matches!(to_nfd("plain ascii"), Cow::Borrowed("plain ascii")));
    assert_eq!(to_nfd("café"), "cafe\u{0301}");
    assert_eq!(to_nfd("\u{1E0A}\u{0323}"), "D\u{0323}\u{0307}");
    assert_eq!(to_nfc("D\u{0307}\u{0323}").as_ref(), "\u{1E0C}\u{0307}");
    assert_eq!(to_nfc("각").as_ref(), "각");
    assert_eq!(to_nfd("각").as_ref(), "각");

    // Reuse scratch buffer: `decompose_nfd` and `normalize_nfc` clear `out` first.
    let mut buf = String::from("stale");
    decompose_nfd("ệ", &mut buf);
    assert_eq!(buf, "e\u{0323}\u{0302}");
    let mut out = String::from("dirty");
    normalize_nfc("e\u{0302}\u{0323}", &mut out);
    assert_eq!(out, "ệ");
}

#[test]
fn normalization_long_combining_run_is_stable() {
    // 5,000 CCC=230 marks (cycling U+0300, U+0301, U+0302) followed by
    // 5,000 CCC=220 marks (cycling U+0316, U+0323) — 10,000 marks total.
    let above = ['\u{0300}', '\u{0301}', '\u{0302}'];
    let below = ['\u{0316}', '\u{0323}'];
    let mut input = String::from("A");
    for i in 0..5_000 {
        input.push(above[i % above.len()]);
    }
    for i in 0..5_000 {
        input.push(below[i % below.len()]);
    }
    let mut out = String::new();
    decompose_nfd(&input, &mut out);
    let mut expected = String::from("A");
    for i in 0..5_000 {
        expected.push(below[i % below.len()]);
    }
    for i in 0..5_000 {
        expected.push(above[i % above.len()]);
    }
    assert_eq!(out, expected);
}

#[test]
fn grapheme_clusters_and_random_access() {
    assert_eq!(grapheme_boundaries("").collect::<Vec<_>>(), vec![0]);
    assert!(graphemes("").next().is_none());
    assert_eq!(graphemes("a\r\nb").collect::<Vec<_>>(), vec!["a", "\r\n", "b"]);
    assert_eq!(
        grapheme_indices("e\u{0301}x").collect::<Vec<_>>(),
        vec![(0, "e\u{0301}"), (3, "x")]
    );
    // ZWJ family, skin tone, flags, Hangul Jamo, Indic GB9c conjunct
    let samples = [
        "👨‍👩‍👧‍👦!",
        "👋🏽ok",
        "🇺🇸🇯🇵🇺",
        "각a",
        "क\u{094D}ष!",
        "a\r\nb\nc",
        "aé",
    ];
    assert_eq!(prev_grapheme_boundary("aé", 2), 1);
    assert_eq!(floor_grapheme_boundary("aé", 2), 1);
    assert_eq!(prev_grapheme_boundary("aé", 1), 0);
    assert_eq!(prev_grapheme_boundary("aé", 3), 1);
    assert_eq!(prev_grapheme_boundary("aé", 99), 1);
    assert_eq!(graphemes("👨‍👩‍👧‍👦!").collect::<Vec<_>>(), vec!["👨‍👩‍👧‍👦", "!"]);
    assert_eq!(graphemes("🇺🇸🇯🇵🇺").collect::<Vec<_>>(), vec!["🇺🇸", "🇯🇵", "🇺"]);
    assert_eq!(graphemes("क\u{094D}ष!").collect::<Vec<_>>(), vec!["क\u{094D}ष", "!"]);

    for s in samples {
        let bounds: Vec<usize> = grapheme_boundaries(s).collect();
        for at in 0..=s.len() {
            let expected_floor = *bounds.iter().rev().find(|&&b| b <= at).unwrap();
            let expected_ceil = *bounds.iter().find(|&&b| b >= at).unwrap();
            let expected_prev = *bounds.iter().rev().find(|&&b| b < at).unwrap_or(&0);
            let expected_next = *bounds.iter().find(|&&b| b > at).unwrap_or(&s.len());
            assert_eq!(floor_grapheme_boundary(s, at), expected_floor, "floor({s:?}, {at})");
            assert_eq!(ceil_grapheme_boundary(s, at), expected_ceil, "ceil({s:?}, {at})");
            assert_eq!(prev_grapheme_boundary(s, at), expected_prev, "prev({s:?}, {at})");
            assert_eq!(next_grapheme_boundary(s, at), expected_next, "next({s:?}, {at})");
        }
    }
}

#[test]
fn word_and_line_break_css_vectors() {
    assert_eq!(word_break_boundaries("").collect::<Vec<_>>(), vec![0]);
    let words: Vec<&str> = split_word_bound_indices("don't stop 1,234.56! 日本")
        .map(|(_, s)| s)
        .collect();
    assert_eq!(words, vec!["don't", " ", "stop", " ", "1,234.56", "!", " ", "日", "本"]);
    // WB3d: WSegSpace without intervening Extend joins; with Extend splits
    let ws: Vec<&str> = split_word_bound_indices("a  b \u{0300} c").map(|(_, s)| s).collect();
    assert_eq!(ws, vec!["a", "  ", "b", " \u{0300}", " ", "c"]);
    // WB6 + WB3c rewind for non-ALetter ExtPict, and preserve ALetter state for ExtPict∩ALetter
    let wb3c: Vec<&str> = split_word_bound_indices("a:\u{200D}😀").map(|(_, s)| s).collect();
    assert_eq!(wb3c, vec!["a", ":\u{200D}😀"]);
    let wb3c_al: Vec<&str> = split_word_bound_indices("\u{200D}\u{24C2}\u{24C2}").map(|(_, s)| s).collect();
    assert_eq!(wb3c_al, vec!["\u{200D}\u{24C2}\u{24C2}"]);
    assert_eq!(line_break_class('\u{1F8FF}'), LineBreakClass::Unknown);
    assert_eq!(line_break_boundaries("\u{2014}\u{2014}", LineBreakOptions::default()).collect::<Vec<_>>(), vec![0, 6]);
    // LB10 + LB19a: orphan EastAsian CM after LF resolves to plain AL (not $EastAsian)
    assert_eq!(line_break_boundaries("\n\u{302B}\u{00AB}\u{3096}", LineBreakOptions::default()).collect::<Vec<_>>(), vec![0, 1, 9]);

    assert_eq!(line_break_boundaries("", LineBreakOptions::default()).collect::<Vec<_>>(), vec![0]);
    fn seg(s: &str, strictness: LineBreakStrictness, word_option: LineBreakWordOption, ja_zh: bool) -> Vec<&str> {
        let bs: Vec<usize> = line_break_boundaries(s, LineBreakOptions { strictness, word_option, ja_zh }).collect();
        bs.windows(2).map(|w| &s[w[0]..w[1]]).collect()
    }
    assert_eq!(seg("サぁサ", LineBreakStrictness::Strict, LineBreakWordOption::Normal, false), vec!["サぁ", "サ"]);
    assert_eq!(seg("サぁサ", LineBreakStrictness::Normal, LineBreakWordOption::Normal, false), vec!["サ", "ぁ", "サ"]);
    assert_eq!(seg("サ〜サ", LineBreakStrictness::Normal, LineBreakWordOption::Normal, true), vec!["サ", "〜", "サ"]);
    // Non-tailorable LB11 (WJ) beats CSS Normal/Loose tailoring (but not Anywhere).
    for mode in [LineBreakStrictness::Strict, LineBreakStrictness::Normal, LineBreakStrictness::Loose] {
        assert_eq!(seg("\u{2060}〜", mode, LineBreakWordOption::Normal, true), vec!["\u{2060}〜"], "{mode:?}");
        assert_eq!(seg("サ\u{2060}〜サ", mode, LineBreakWordOption::Normal, true), vec!["サ\u{2060}〜", "サ"], "{mode:?}");
        assert_eq!(seg("文\u{2060}‐文", mode, LineBreakWordOption::Normal, true), vec!["文\u{2060}‐", "文"], "{mode:?}");
    }
    assert_eq!(seg("サ々サ", LineBreakStrictness::Loose, LineBreakWordOption::Normal, true), vec!["サ", "々", "サ"]);
    assert_eq!(seg("‥‥サ", LineBreakStrictness::Loose, LineBreakWordOption::Normal, true), vec!["‥", "‥", "サ"]);
    assert_eq!(seg("文€文", LineBreakStrictness::Loose, LineBreakWordOption::Normal, true), vec!["文", "€", "文"]);
    assert_eq!(seg("文€文", LineBreakStrictness::Loose, LineBreakWordOption::Normal, false), vec!["文", "€文"]);
    assert_eq!(seg("文‐文", LineBreakStrictness::Loose, LineBreakWordOption::Normal, true), vec!["文", "‐", "文"]);
    assert_eq!(seg("aa‐", LineBreakStrictness::Loose, LineBreakWordOption::Normal, false), vec!["aa‐"]);
    assert_eq!(seg("latin", LineBreakStrictness::Strict, LineBreakWordOption::BreakAll, false), vec!["l", "a", "t", "i", "n"]);
    assert_eq!(seg("日本語", LineBreakStrictness::Strict, LineBreakWordOption::KeepAll, false), vec!["日本語"]);
    assert_eq!(seg("しょう。", LineBreakStrictness::Strict, LineBreakWordOption::KeepAll, false), vec!["しょう。"]);
    assert_eq!(
        seg("한글 단어 日本語 中文", LineBreakStrictness::Strict, LineBreakWordOption::KeepHangul, false),
        vec!["한글 ", "단어 ", "日", "本", "語 ", "中", "文"],
    );
    assert_eq!(seg("100%가", LineBreakStrictness::Strict, LineBreakWordOption::KeepHangul, false), vec!["100%가"]);
    assert_eq!(seg("『한글』은", LineBreakStrictness::Strict, LineBreakWordOption::KeepHangul, false), vec!["『한글』은"]);
    assert_eq!(seg("‘한글’은", LineBreakStrictness::Strict, LineBreakWordOption::KeepHangul, false), vec!["‘한글’은"]);
    assert_eq!(seg("『한글』 은", LineBreakStrictness::Strict, LineBreakWordOption::KeepHangul, false), vec!["『한글』 ", "은"]);
    assert_eq!(seg("韓國은", LineBreakStrictness::Strict, LineBreakWordOption::KeepHangul, false), vec!["韓", "國은"]);
    assert_eq!(seg("韓國은", LineBreakStrictness::Strict, LineBreakWordOption::Normal, false), vec!["韓", "國", "은"]);
    assert_eq!(seg("韓國 은", LineBreakStrictness::Strict, LineBreakWordOption::KeepHangul, false), vec!["韓", "國 ", "은"]);
    assert_eq!(seg("韓國\u{200b}은", LineBreakStrictness::Strict, LineBreakWordOption::KeepHangul, false), vec!["韓", "國\u{200b}", "은"]);
    assert_eq!(seg("한글韓國", LineBreakStrictness::Strict, LineBreakWordOption::KeepHangul, false), vec!["한글", "韓", "國"]);
    assert_eq!(seg("韓。한글", LineBreakStrictness::Strict, LineBreakWordOption::KeepHangul, false), vec!["韓。", "한글"]);
    assert_eq!(
        seg("이 문서에서 \u{202f}\u{202f}\u{2066}file.rs\u{2069}\u{202f}\u{202f}는", LineBreakStrictness::Strict, LineBreakWordOption::KeepHangul, false),
        vec!["이 ", "문서에서 ", "\u{202f}\u{202f}\u{2066}file.rs\u{2069}\u{202f}\u{202f}는"],
    );
    assert_eq!(
        seg("이 문서에서 \u{202f}\u{202f}\u{2066}file.rs\u{2069}\u{202f}\u{202f}\u{200b}는", LineBreakStrictness::Strict, LineBreakWordOption::KeepHangul, false),
        vec!["이 ", "문서에서 ", "\u{202f}\u{202f}\u{2066}file.rs\u{2069}\u{202f}\u{202f}\u{200b}", "는"],
    );
    assert_eq!(seg("가나-다라", LineBreakStrictness::Strict, LineBreakWordOption::KeepHangul, false), vec!["가나-", "다라"]);
    assert_eq!(seg("가나/다라", LineBreakStrictness::Strict, LineBreakWordOption::KeepHangul, false), vec!["가나/", "다라"]);
    assert_eq!(seg("XX\u{2060}XX", LineBreakStrictness::Anywhere, LineBreakWordOption::Normal, false), vec!["X", "X", "\u{2060}", "X", "X"]);
}

fn parse_break_file(path: &Path) -> Vec<(String, Vec<usize>, String)> {
    let text = fs::read_to_string(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    let mut out = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let body = trimmed.split('#').next().unwrap();
        let mut s = String::new();
        let mut breaks = Vec::new();
        for (i, tok) in body.split_ascii_whitespace().enumerate() {
            if i % 2 == 0 {
                if tok == "\u{00F7}" {
                    breaks.push(s.len());
                } else {
                    assert_eq!(tok, "\u{00D7}", "unexpected token in {trimmed}");
                }
            } else {
                let cp = u32::from_str_radix(tok, 16).unwrap();
                s.push(char::from_u32(cp).unwrap());
            }
        }
        out.push((s, breaks, trimmed.to_owned()));
    }
    out
}

// `rune-unicode` is a zero-dependency leaf crate below `rune-core`.
#[allow(clippy::disallowed_methods)]
fn ucd_dir() -> Option<std::path::PathBuf> {
    std::env::var_os("RUNE_UCD_DIR").map(std::path::PathBuf::from)
}

fn first_diff_context(s: &str, got: &[usize], exp: &[usize]) -> String {
    let mut g = 0usize;
    let mut e = 0usize;
    let pos = loop {
        match (got.get(g), exp.get(e)) {
            (Some(a), Some(b)) if a == b => { g += 1; e += 1; }
            (Some(a), Some(b)) => break *a.min(b),
            (Some(a), None) => break *a,
            (None, Some(b)) => break *b,
            (None, None) => return String::new(),
        }
    };
    let cps: Vec<String> = s.char_indices()
        .filter(|&(i, _)| i + 12 >= pos && i <= pos + 12)
        .map(|(i, c)| format!("U+{:04X}@{i}", c as u32))
        .collect();
    let g_has = got.binary_search(&pos).is_ok();
    let e_has = exp.binary_search(&pos).is_ok();
    format!("first diff @{pos} got={} exp={} [{}]", if g_has { "÷" } else { "×" }, if e_has { "÷" } else { "×" }, cps.join(" "))
}

fn resolve_ucd_path(root: &Path, candidates: &[&str]) -> Option<std::path::PathBuf> {
    candidates.iter().map(|rel| root.join(rel)).find(|p| p.exists())
}

fn require_ucd_path(root: &Path, candidates: &[&str]) -> std::path::PathBuf {
    resolve_ucd_path(root, candidates).unwrap_or_else(|| {
        panic!(
            "RUNE_UCD_DIR is set to {}, but required UCD file is missing (tried: {})",
            root.display(),
            candidates.join(", ")
        )
    })
}

fn run_break_suite(
    required: &str,
    optional: &[&str],
    insert_zero: bool,
    mut segment: impl FnMut(&str) -> Vec<usize>,
) {
    let Some(dir) = ucd_dir() else {
        return;
    };
    let mut paths: Vec<(&str, std::path::PathBuf)> = Vec::new();
    let req_aux = format!("auxiliary/{required}");
    paths.push((required, require_ucd_path(&dir, &[req_aux.as_str(), required])));
    for &file in optional {
        let opt_aux = format!("auxiliary/{file}");
        if let Some(p) = resolve_ucd_path(&dir, &[opt_aux.as_str(), file]) {
            paths.push((file, p));
        }
    }
    for (file, p) in paths {
        let cases = parse_break_file(&p);
        let total = cases.len();
        let mut fails = 0usize;
        let mut errs = Vec::new();
        for (idx, (s, mut exp, raw)) in cases.into_iter().enumerate() {
            if insert_zero && exp.first() != Some(&0) {
                exp.insert(0, 0);
            }
            let got = segment(&s);
            if got != exp {
                fails += 1;
                if errs.len() < 15 {
                    let snippet = if raw.len() > 160 { first_diff_context(&s, &got, &exp) } else { raw };
                    errs.push(format!("{file} #{idx}: {}", snippet));
                }
            }
        }
        println!("UCD {file}: {}/{} passed", total - fails, total);
        assert_eq!(fails, 0, "{file}: {fails}/{total} failures:\n{}", errs.join("\n"));
    }
}

#[test]
fn unicode_18_grapheme_properties_normalization_and_linebreak() {
    // UAX #29 18.0.0: newly assigned combining marks and revised GB9c
    // (`\p{InCB=Linker} \p{InCB=Extend}* × \p{InCB=Consonant}`).
    assert_eq!(grapheme_boundaries("\u{05D0}\u{05C8}").collect::<Vec<_>>(), vec![0, 4]);
    assert_eq!(grapheme_boundaries("\u{094D}\u{0915}").collect::<Vec<_>>(), vec![0, 6]);
    assert_eq!(grapheme_boundaries("\u{1CF5}\u{0915}").collect::<Vec<_>>(), vec![0, 6]);
    assert_eq!(grapheme_boundaries("\u{1CF5}\u{0308}\u{0915}").collect::<Vec<_>>(), vec![0, 8]);
    assert_eq!(grapheme_boundaries("\u{1CF6}\u{09AA}").collect::<Vec<_>>(), vec![0, 6]);
    assert_eq!(grapheme_boundaries("\u{11A3A}\u{11A0B}").collect::<Vec<_>>(), vec![0, 8]);

    let samples = [
        "\u{05D0}\u{05C8}",
        "a\u{05D0}\u{05C8}b",
        "\u{094D}\u{0915}",
        "a\u{094D}\u{0915}b",
        "\u{1CF5}\u{0915}",
        "a\u{1CF5}\u{0915}b",
        "\u{1CF5}\u{0308}\u{0915}",
        "a\u{1CF5}\u{0308}\u{0915}b",
        "\u{1CF6}\u{09AA}",
        "\u{11A3A}\u{11A0B}",
        "क\u{094D}ष!",
        "👨‍👩‍👧‍👦!",
        "🇺🇸🇯🇵🇺",
        "a\r\nb\nc",
    ];
    for s in samples {
        let bounds: Vec<usize> = grapheme_boundaries(s).collect();
        for at in 0..=s.len() {
            let expected_floor = *bounds.iter().rev().find(|&&b| b <= at).unwrap();
            let expected_ceil = *bounds.iter().find(|&&b| b >= at).unwrap();
            let expected_prev = *bounds.iter().rev().find(|&&b| b < at).unwrap_or(&0);
            let expected_next = *bounds.iter().find(|&&b| b > at).unwrap_or(&s.len());
            assert_eq!(floor_grapheme_boundary(s, at), expected_floor, "floor({s:?}, {at})");
            assert_eq!(ceil_grapheme_boundary(s, at), expected_ceil, "ceil({s:?}, {at})");
            assert_eq!(prev_grapheme_boundary(s, at), expected_prev, "prev({s:?}, {at})");
            assert_eq!(next_grapheme_boundary(s, at), expected_next, "next({s:?}, {at})");
        }
    }

    // Unicode 18.0.0 character properties & scripts.
    assert_eq!(general_category('\u{0558}'), GeneralCategory::ModifierLetter);
    assert_eq!(script('\u{0558}'), Script::Armenian);
    assert_eq!(general_category('\u{05C8}'), GeneralCategory::NonspacingMark);
    assert_eq!(script('\u{05C8}'), Script::Hebrew);
    assert_eq!(grapheme_cluster_break('\u{05C8}'), GraphemeClusterBreak::Extend);
    assert_eq!(canonical_combining_class('\u{05C8}'), 10);
    assert_eq!(general_category('\u{3D000}'), GeneralCategory::OtherLetter);
    assert_eq!(script('\u{3D000}'), Script::Seal);
    assert_eq!(general_category('\u{125A8}'), GeneralCategory::LetterNumber);
    assert_eq!(script('\u{125A8}'), Script::ProtoCuneiform);
    assert_eq!(general_category('\u{18E00}'), GeneralCategory::OtherLetter);
    assert_eq!(script('\u{18E00}'), Script::Jurchen);

    // Canonical ordering for U+05C8 (CCC=10) in both NFD and NFC.
    assert_eq!(to_nfd("\u{0315}\u{05C8}\u{0327}\u{0061}").as_ref(), "\u{05C8}\u{0327}\u{0315}\u{0061}");
    assert_eq!(to_nfc("\u{0315}\u{05C8}\u{0327}\u{0061}").as_ref(), "\u{05C8}\u{0327}\u{0315}\u{0061}");
    assert_eq!(to_nfd("a\u{05B1}\u{05B0}\u{094D}\u{05C8}b").as_ref(), "a\u{094D}\u{05B0}\u{05C8}\u{05B1}b");
    assert_eq!(to_nfc("a\u{05B1}\u{05B0}\u{094D}\u{05C8}b").as_ref(), "a\u{094D}\u{05B0}\u{05C8}\u{05B1}b");

    // UAX #14 18.0.0: U+00AD -> HH, U+2012/U+2013 -> BA, LB12a (`[^SP HY HH] × GL`),
    // while CSS Text 3 Loose still breaks before U+2013 after ID without violating LB12a.
    assert_eq!(line_break_class('\u{00AD}'), LineBreakClass::UnambiguousHyphen);
    assert_eq!(line_break_class('\u{2012}'), LineBreakClass::BreakAfter);
    assert_eq!(line_break_class('\u{2013}'), LineBreakClass::BreakAfter);
    assert_eq!(
        line_break_boundaries("\u{2013}\u{00A0}", LineBreakOptions::default()).collect::<Vec<_>>(),
        vec![0, 5]
    );
    assert_eq!(
        line_break_boundaries("\u{3000}\u{00A0}", LineBreakOptions::default()).collect::<Vec<_>>(),
        vec![0, 5]
    );
    fn seg_loose(s: &str) -> Vec<&str> {
        let loose_ja = LineBreakOptions {
            strictness: LineBreakStrictness::Loose,
            word_option: LineBreakWordOption::Normal,
            ja_zh: true,
        };
        let bs: Vec<usize> = line_break_boundaries(s, loose_ja).collect();
        bs.windows(2).map(|w| &s[w[0]..w[1]]).collect()
    }
    assert_eq!(seg_loose("文\u{2013}文"), vec!["文", "\u{2013}", "文"]);
    assert_eq!(seg_loose("€\u{2013}"), vec!["€\u{2013}"]);
    assert_eq!(seg_loose("文\u{2013}\u{00A0}文"), vec!["文", "\u{2013}\u{00A0}文"]);
}

#[test]
fn official_grapheme_break_conformance() {
    run_break_suite(
        "GraphemeBreakTest.txt",
        &["GraphemeBreakExtraTest.txt", "GraphemeBreakRandomTest.txt"],
        false,
        |s| {
            let bounds: Vec<usize> = grapheme_boundaries(s).collect();
            for at in 0..=s.len() {
                let expected_floor = *bounds.iter().rev().find(|&&b| b <= at).unwrap();
                let expected_ceil = *bounds.iter().find(|&&b| b >= at).unwrap();
                let expected_prev = *bounds.iter().rev().find(|&&b| b < at).unwrap_or(&0);
                let expected_next = *bounds.iter().find(|&&b| b > at).unwrap_or(&s.len());
                assert_eq!(floor_grapheme_boundary(s, at), expected_floor, "floor({s:?}, {at})");
                assert_eq!(ceil_grapheme_boundary(s, at), expected_ceil, "ceil({s:?}, {at})");
                assert_eq!(prev_grapheme_boundary(s, at), expected_prev, "prev({s:?}, {at})");
                assert_eq!(next_grapheme_boundary(s, at), expected_next, "next({s:?}, {at})");
            }
            bounds
        },
    );
}

#[test]
fn official_word_break_conformance() {
    run_break_suite(
        "WordBreakTest.txt",
        &["WordBreakExtraTest.txt", "WordBreakRandomTest.txt"],
        false,
        |s| word_break_boundaries(s).collect(),
    );
}

#[test]
fn official_line_break_conformance() {
    let opts = LineBreakOptions::default();
    run_break_suite(
        "LineBreakTest.txt",
        &["LineBreakExtraTest.txt", "LineBreakRandomTest.txt"],
        true,
        |s| line_break_boundaries(s, opts).collect(),
    );
}

#[test]
fn official_normalization_conformance() {
    let Some(dir) = ucd_dir() else {
        return;
    };
    let norm_path = require_ucd_path(&dir, &["NormalizationTest.txt"]);
    let text = fs::read_to_string(&norm_path).unwrap();
    let mut nfd_buf = String::new();
    let mut nfc_buf = String::new();
    let mut in_part1 = false;
    let mut part1_seen = vec![false; 0x110000];
    let mut lines_checked = 0usize;
    for line in text.lines() {
        if line.starts_with("@Part1") {
            in_part1 = true;
            continue;
        }
        if line.starts_with('@') {
            in_part1 = false;
            continue;
        }
        let body = line.split('#').next().unwrap().trim();
        if body.is_empty() {
            continue;
        }
        let cols: Vec<String> = body
            .split(';')
            .take(5)
            .map(|c| {
                c.split_ascii_whitespace()
                    .map(|h| char::from_u32(u32::from_str_radix(h, 16).unwrap()).unwrap())
                    .collect()
            })
            .collect();
        let [c1, c2, c3, c4, c5] = cols.as_slice() else {
            panic!("bad norm line: {line}");
        };
        if in_part1 {
            part1_seen[c1.chars().next().unwrap() as usize] = true;
        }
        for src in [c1, c2, c3] {
            decompose_nfd(src, &mut nfd_buf);
            assert_eq!(&nfd_buf, c3, "NFD({src:?}) on {line}");
            normalize_nfc(src, &mut nfc_buf);
            assert_eq!(&nfc_buf, c2, "NFC({src:?}) on {line}");
        }
        for src in [c4, c5] {
            decompose_nfd(src, &mut nfd_buf);
            assert_eq!(&nfd_buf, c5, "NFD({src:?}) on {line}");
            normalize_nfc(src, &mut nfc_buf);
            assert_eq!(&nfc_buf, c4, "NFC({src:?}) on {line}");
        }
        lines_checked += 1;
    }
    let mut part2_checked = 0usize;
    let mut s = String::with_capacity(4);
    for cp in 0u32..=0x10FFFF {
        if part1_seen[cp as usize] {
            continue;
        }
        let Some(ch) = char::from_u32(cp) else {
            continue;
        };
        s.clear();
        s.push(ch);
        assert_eq!(to_nfd(&s), s.as_str(), "Part2 NFD U+{cp:04X}");
        assert_eq!(to_nfc(&s), s.as_str(), "Part2 NFC U+{cp:04X}");
        part2_checked += 1;
    }
    println!(
        "UCD NormalizationTest.txt: {lines_checked} lines + {part2_checked} Part2 scalars passed (NFD & NFC)"
    );
}

#[test]
fn official_property_parity_all_scalars() {
    let Some(dir) = ucd_dir() else {
        return;
    };
    let ud = fs::read_to_string(require_ucd_path(&dir, &["UnicodeData.txt"])).unwrap();
    let mut expected_ccc = vec![0u8; 0x110000];
    let mut expected_mir = vec![false; 0x110000];
    let mut expected_gc_assigned = vec![false; 0x110000];
    let mut range_start: Option<(usize, u8, bool)> = None;
    for line in ud.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let cols: Vec<&str> = line.split(';').collect();
        let cp = usize::from_str_radix(cols[0], 16).unwrap();
        let name = cols[1];
        if name.ends_with(", First>") {
            range_start = Some((cp, cols[3].parse::<u8>().unwrap(), cols[9] == "Y"));
            continue;
        }
        if name.ends_with(", Last>")
            && let Some((lo, ccc, mir)) = range_start.take()
        {
            for k in lo..=cp {
                expected_gc_assigned[k] = true;
                expected_ccc[k] = ccc;
                expected_mir[k] = mir;
            }
            continue;
        }
        expected_gc_assigned[cp] = true;
        expected_ccc[cp] = cols[3].parse::<u8>().unwrap();
        expected_mir[cp] = cols[9] == "Y";
    }
    let bm = fs::read_to_string(require_ucd_path(&dir, &["BidiMirroring.txt"])).unwrap();
    let mut expected_bmg = vec![0u32; 0x110000];
    for line in bm.lines() {
        let body = line.split('#').next().unwrap().trim();
        if body.is_empty() { continue; }
        let mut it = body.split(';').map(str::trim);
        let cp = usize::from_str_radix(it.next().unwrap(), 16).unwrap();
        let tgt = u32::from_str_radix(it.next().unwrap(), 16).unwrap();
        expected_bmg[cp] = tgt;
    }
    let bb = fs::read_to_string(require_ucd_path(&dir, &["BidiBrackets.txt"])).unwrap();
    let mut expected_pbt = vec![BidiPairedBracketType::None; 0x110000];
    for line in bb.lines() {
        let body = line.split('#').next().unwrap().trim();
        if body.is_empty() { continue; }
        let cols: Vec<&str> = body.split(';').map(str::trim).collect();
        let cp = usize::from_str_radix(cols[0], 16).unwrap();
        expected_pbt[cp] = match cols[2] {
            "o" => BidiPairedBracketType::Open,
            "c" => BidiPairedBracketType::Close,
            _ => BidiPairedBracketType::None,
        };
    }
    let mut expected_gc = vec![GeneralCategory::Unassigned; 0x110000];
    if let Some(dgc_path) = resolve_ucd_path(&dir, &["extracted/DerivedGeneralCategory.txt", "DerivedGeneralCategory.txt"]) {
        let dgc = fs::read_to_string(dgc_path).unwrap();
        for line in dgc.lines() {
            let body = line.split('#').next().unwrap().trim();
            if body.is_empty() {
                continue;
            }
            let mut it = body.split(';').map(str::trim);
            let cp_spec = it.next().unwrap();
            let (lo, hi) = if let Some((a, b)) = cp_spec.split_once("..") {
                (usize::from_str_radix(a, 16).unwrap(), usize::from_str_radix(b, 16).unwrap())
            } else {
                let v = usize::from_str_radix(cp_spec, 16).unwrap();
                (v, v)
            };
            let gc = match it.next().unwrap() {
                "Cn" => GeneralCategory::Unassigned,
                "Lu" => GeneralCategory::UppercaseLetter,
                "Ll" => GeneralCategory::LowercaseLetter,
                "Lt" => GeneralCategory::TitlecaseLetter,
                "Lm" => GeneralCategory::ModifierLetter,
                "Lo" => GeneralCategory::OtherLetter,
                "Mn" => GeneralCategory::NonspacingMark,
                "Me" => GeneralCategory::EnclosingMark,
                "Mc" => GeneralCategory::SpacingMark,
                "Nd" => GeneralCategory::DecimalNumber,
                "Nl" => GeneralCategory::LetterNumber,
                "No" => GeneralCategory::OtherNumber,
                "Zs" => GeneralCategory::SpaceSeparator,
                "Zl" => GeneralCategory::LineSeparator,
                "Zp" => GeneralCategory::ParagraphSeparator,
                "Cc" => GeneralCategory::Control,
                "Cf" => GeneralCategory::Format,
                "Co" => GeneralCategory::PrivateUse,
                "Cs" => GeneralCategory::Surrogate,
                "Pd" => GeneralCategory::DashPunctuation,
                "Ps" => GeneralCategory::OpenPunctuation,
                "Pe" => GeneralCategory::ClosePunctuation,
                "Pc" => GeneralCategory::ConnectorPunctuation,
                "Po" => GeneralCategory::OtherPunctuation,
                "Sm" => GeneralCategory::MathSymbol,
                "Sc" => GeneralCategory::CurrencySymbol,
                "Sk" => GeneralCategory::ModifierSymbol,
                "So" => GeneralCategory::OtherSymbol,
                "Pi" => GeneralCategory::InitialPunctuation,
                "Pf" => GeneralCategory::FinalPunctuation,
                other => panic!("unknown General_Category {other}"),
            };
            expected_gc[lo..=hi].fill(gc);
        }
    }
    let has_dgc = resolve_ucd_path(&dir, &["extracted/DerivedGeneralCategory.txt", "DerivedGeneralCategory.txt"]).is_some();
    let mut checked = 0usize;
    for cp in 0u32..=0x10FFFF {
        let Some(ch) = char::from_u32(cp) else { continue; };
        let i = cp as usize;
        assert_eq!(canonical_combining_class(ch), expected_ccc[i], "CCC U+{cp:04X}");
        assert_eq!(is_bidi_mirrored(ch), expected_mir[i], "Bidi_Mirrored U+{cp:04X}");
        assert_eq!(
            general_category(ch) != GeneralCategory::Unassigned,
            expected_gc_assigned[i],
            "GC assigned U+{cp:04X}"
        );
        if has_dgc {
            assert_eq!(general_category(ch), expected_gc[i], "DerivedGeneralCategory U+{cp:04X}");
        }
        let g = bidi_mirroring_glyph(ch);
        assert_eq!(g.mirrored, expected_mir[i], "BMG mirrored U+{cp:04X}");
        assert_eq!(g.mirroring_glyph.map_or(0, |c| c as u32), expected_bmg[i], "BMG glyph U+{cp:04X}");
        assert_eq!(g.paired_bracket_type, expected_pbt[i], "BMG pbt U+{cp:04X}");
        assert!(!script_extensions(ch).is_empty(), "scx empty U+{cp:04X}");
        checked += 1;
    }
    let scx_txt = fs::read_to_string(require_ucd_path(&dir, &["ScriptExtensions.txt"])).unwrap();
    let mut scx_count = 0usize;
    for line in scx_txt.lines() {
        let body = line.split('#').next().unwrap().trim();
        if body.is_empty() { continue; }
        let mut it = body.split(';').map(str::trim);
        let cp_spec = it.next().unwrap();
        let (lo, hi) = if let Some((a, b)) = cp_spec.split_once("..") {
            (u32::from_str_radix(a, 16).unwrap(), u32::from_str_radix(b, 16).unwrap())
        } else {
            let v = u32::from_str_radix(cp_spec, 16).unwrap();
            (v, v)
        };
        let mut exp_tags: Vec<&str> = it.next().unwrap().split_ascii_whitespace().collect();
        exp_tags.sort_unstable();
        for cp in lo..=hi {
            let Some(ch) = char::from_u32(cp) else { continue; };
            let got = script_extensions(ch);
            let mut got_tags: Vec<[u8; 4]> = got.iter().map(|s| s.iso15924_tag()).collect();
            got_tags.sort_unstable();
            let got_strs: Vec<&str> = got_tags.iter().map(|t| core::str::from_utf8(t).unwrap()).collect();
            assert_eq!(got_strs, exp_tags, "SCX U+{cp:04X}");
            for &s in got {
                assert!(has_script_extension(ch, s));
            }
            scx_count += 1;
        }
    }
    println!("UCD property parity: {checked} scalars + {scx_count} ScriptExtensions passed");
}

#[test]
fn css_normal_and_loose_respect_uax14_non_tailorable_rules_and_non_cjk_fallthrough() {
    fn seg(s: &str, strictness: LineBreakStrictness, ja_zh: bool) -> Vec<&str> {
        let bs: Vec<usize> = line_break_boundaries(
            s,
            LineBreakOptions {
                strictness,
                word_option: LineBreakWordOption::Normal,
                ja_zh,
            },
        )
        .collect();
        bs.windows(2).map(|w| &s[w[0]..w[1]]).collect()
    }

    // Wave dash (U+301C) tailored in Normal and Loose when ja_zh must still obey LB14 and LB12.
    for mode in [LineBreakStrictness::Normal, LineBreakStrictness::Loose] {
        assert_eq!(seg("「〜」", mode, true), vec!["「〜」"], "{mode:?}");
        assert_eq!(seg("( 〜)", mode, true), vec!["( 〜)"], "{mode:?}");
        assert_eq!(seg("\u{00A0}〜", mode, true), vec!["\u{00A0}〜"], "{mode:?}");
    }

    // Iteration mark (U+3005) tailored unconditionally in Loose must still obey LB14, LB12, LB15a.
    for ja_zh in [false, true] {
        assert_eq!(seg("「々」", LineBreakStrictness::Loose, ja_zh), vec!["「々」"], "ja_zh={ja_zh}");
        assert_eq!(seg("( 々)", LineBreakStrictness::Loose, ja_zh), vec!["( 々)"], "ja_zh={ja_zh}");
        assert_eq!(
            seg("\u{00A0}々", LineBreakStrictness::Loose, ja_zh),
            vec!["\u{00A0}々"],
            "ja_zh={ja_zh}"
        );
        assert_eq!(
            seg("\u{201C} 々\u{201D}", LineBreakStrictness::Loose, ja_zh),
            vec!["\u{201C} 々\u{201D}"],
            "ja_zh={ja_zh}"
        );
    }

    // Tailored EX (U+FF01) and PO (U+2103) in Loose still obey LB14 (OP ×).
    assert_eq!(seg("「！」", LineBreakStrictness::Loose, true), vec!["「！」"]);
    assert_eq!(seg("「℃」", LineBreakStrictness::Loose, true), vec!["「℃」"]);
    // Tailored EX/PO still relax where no higher-precedence non-relaxed rule forbids breaking.
    assert_eq!(seg("a ！", LineBreakStrictness::Loose, true), vec!["a ", "！"]);
    assert_eq!(seg("100℃", LineBreakStrictness::Loose, true), vec!["100", "℃"]);
    assert_eq!(seg("100℃", LineBreakStrictness::Loose, false), vec!["100℃"]);

    // Tailored PR in Loose still obeys LB12a, LB13, LB15b, LB15d, LB19/LB19a, LB21, and LB22.
    assert_eq!(seg("€)", LineBreakStrictness::Loose, true), vec!["€)"]);
    assert_eq!(seg("￥」", LineBreakStrictness::Loose, true), vec!["￥」"]);
    assert_eq!(seg("€,", LineBreakStrictness::Loose, true), vec!["€,"]);
    assert_eq!(seg("€\u{00A0}", LineBreakStrictness::Loose, true), vec!["€\u{00A0}"]);
    assert_eq!(seg("€\u{201D}", LineBreakStrictness::Loose, true), vec!["€\u{201D}"]);
    assert_eq!(seg("€\u{201C}文", LineBreakStrictness::Loose, true), vec!["€\u{201C}文"]);
    assert_eq!(seg("￥\u{201D}文", LineBreakStrictness::Loose, true), vec!["￥\u{201D}", "文"]);
    assert_eq!(seg("€-", LineBreakStrictness::Loose, true), vec!["€-"]);
    assert_eq!(seg("￥…", LineBreakStrictness::Loose, true), vec!["￥…"]);
    // Tailored NS/PR/PO also obey LB21a (HL (HY|HH) × [^HL]) and LB19a (QU × [^EA]).
    assert_eq!(seg("\u{05D0}-々", LineBreakStrictness::Loose, false), vec!["\u{05D0}-々"]);
    assert_eq!(seg("文\u{201D}℃", LineBreakStrictness::Loose, true), vec!["文\u{201D}℃"]);

    // Non-CJK (ja_zh == false) falls through to base UAX #14 instead of suppressing LB18/LB31.
    assert_eq!(seg("a 〜", LineBreakStrictness::Normal, false), vec!["a ", "〜"]);
    assert_eq!(seg("a 〜", LineBreakStrictness::Loose, false), vec!["a ", "〜"]);
    assert_eq!(seg("100 ℃", LineBreakStrictness::Loose, false), vec!["100 ", "℃"]);
    assert_eq!(seg("€—", LineBreakStrictness::Loose, false), vec!["€", "—"]);
    assert_eq!(seg("€€", LineBreakStrictness::Loose, false), vec!["€", "€"]);
}
