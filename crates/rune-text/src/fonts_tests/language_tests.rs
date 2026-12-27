use crate::fonts::language::*;
use crate::fonts::locale::Language;
use crate::TextSystem;

fn named(names: &[&str]) -> Vec<Option<String>> {
    names.iter().map(|name| Some((*name).to_owned())).collect()
}

/// Each language's fonts come first, in its order, and the rest keep theirs.
#[test]
fn fallback_order_follows_the_language() {
    let mac = named(&["PingFang SC", "PingFang TC", "PingFang HK", "Hiragino Sans GB", "Hiragino Sans", "Apple SD Gothic Neo"]);
    assert_eq!(order(&mac, &JAPANESE)[0], 4, "Hiragino Sans, not Hiragino Sans GB");
    assert_eq!(order(&mac, &KOREAN)[0], 5);
    assert_eq!(order(&mac, &SIMPLIFIED)[..2], [0, 3]);
    assert_eq!(order(&mac, &TRADITIONAL)[0], 1);
    assert_eq!(order(&mac, &HONG_KONG)[..2], [2, 1]);
    let windows = named(&["Microsoft YaHei", "Yu Gothic", "Meiryo", "Malgun Gothic", "Microsoft JhengHei"]);
    assert_eq!(order(&windows, &JAPANESE), [1, 2, 0, 3, 4]);
    assert_eq!(order(&windows, &KOREAN)[0], 3);
    assert_eq!(order(&windows, &TRADITIONAL)[0], 4);
    let linux = named(&["Noto Sans CJK SC", "Noto Sans CJK TC", "Noto Sans CJK HK", "Noto Sans CJK JP", "Noto Sans CJK KR"]);
    assert_eq!(order(&linux, &JAPANESE)[0], 3);
    assert_eq!(order(&linux, &KOREAN)[0], 4);
    assert_eq!(order(&linux, &SIMPLIFIED)[0], 0);
    assert_eq!(order(&linux, &TRADITIONAL)[0], 1);
    assert_eq!(order(&linux, &HONG_KONG)[0], 2);
    // A family with no name keeps its place among the rest.
    assert_eq!(order(&[None, Some("Yu Gothic".into())], &JAPANESE), [1, 0]);
}

/// macOS's Hiragino Sans GB (any casing or weight suffix) classifies as Simplified Chinese,
/// never as Japanese despite sharing the "Hiragino Sans" prefix.
#[test]
fn hiragino_sans_gb_classifies_as_simplified_chinese_not_japanese() {
    for name in ["Hiragino Sans GB", "Hiragino Sans GB W3", "hiragino sans gb"] {
        assert_eq!(draws(&JAPANESE, name), None, "{name} must not match JAPANESE");
        assert!(draws(&SIMPLIFIED, name).is_some(), "{name} must match SIMPLIFIED");
    }
    assert!(draws(&JAPANESE, "Hiragino Sans").is_some());
    assert!(draws(&JAPANESE, "hiragino sans").is_some());
    assert!(draws(&SIMPLIFIED, "Heiti SC").is_some());
    assert!(draws(&SIMPLIFIED, "STHeiti").is_some());
    assert_eq!(order(&named(&["Apple Symbols", "Heiti SC", "Hiragino Sans GB"]), &SIMPLIFIED), [2, 1, 0]);
}

/// Both visible `PingFang *` and hidden `.PingFang UI *` families follow Apple's Chinese cascade
/// order (`HK -> MO -> TC -> SC`, `TC -> SC`, `SC`) without `.PingFang UI *` colliding with the
/// non-UI entries, and `register` applies those orders to canonical Han locale fallback keys.
#[test]
fn pingfang_and_pingfang_ui_follow_apple_cjk_cascade() {
    use crate::fonts::blob::FontBlob as Blob;
    use crate::fonts::collection::FontCollection;
    use crate::fonts::locale::{FallbackKey, Script};
    use crate::fonts_tests::system_fonts::tests::make_test_font;

    // `.PingFang UI *` matches its own slot ahead of `PingFang *` rather than the non-UI slot.
    assert_eq!(draws(&SIMPLIFIED, ".PingFang UI SC"), Some(0));
    assert_eq!(draws(&SIMPLIFIED, "PingFang SC"), Some(1));
    assert_eq!(draws(&SIMPLIFIED, ".PingFang UI TC"), None);
    assert_eq!(draws(&SIMPLIFIED, "PingFang HK"), None);
    assert_eq!(draws(&TRADITIONAL, ".PingFang UI TC"), Some(0));
    assert_eq!(draws(&TRADITIONAL, "PingFang TC"), Some(1));
    assert!(draws(&TRADITIONAL, ".PingFang UI SC") < draws(&TRADITIONAL, "PingFang SC"));
    assert!(draws(&TRADITIONAL, "PingFang TC") < draws(&TRADITIONAL, ".PingFang UI SC"));
    #[cfg(not(all(target_vendor = "apple", not(target_family = "wasm"))))]
    {
        assert!(draws(&TRADITIONAL, "Microsoft JhengHei") < draws(&TRADITIONAL, "PingFang SC"));
        assert!(draws(&TRADITIONAL, "Noto Sans TC") < draws(&TRADITIONAL, "PingFang SC"));
        assert!(draws(&HONG_KONG, "Noto Sans HK") < draws(&HONG_KONG, "PingFang TC"));
    }
    #[cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
    {
        assert_eq!(draws(&TRADITIONAL, ".PingFang UI SC"), Some(2));
        assert_eq!(draws(&TRADITIONAL, "PingFang SC"), Some(3));
    }
    assert_eq!(draws(&TRADITIONAL, "PingFang HK"), None);
    assert_eq!(draws(&TRADITIONAL, "PingFang MO"), None);
    assert_eq!(draws(&HONG_KONG, ".PingFang UI HK"), Some(0));
    assert_eq!(draws(&HONG_KONG, "PingFang HK"), Some(1));
    assert_eq!(draws(&HONG_KONG, ".PingFang UI MO"), None);
    assert_eq!(draws(&HONG_KONG, "PingFang MO"), None);
    assert_eq!(draws(&MACAU, ".PingFang UI MO"), Some(0));
    assert_eq!(draws(&MACAU, "PingFang MO"), Some(1));
    assert_eq!(draws(&MACAU, ".PingFang UI HK"), None);
    assert_eq!(draws(&MACAU, "PingFang HK"), None);

    let plain = named(&[
        "Hiragino Sans",
        "PingFang SC",
        "PingFang TC",
        "PingFang MO",
        "PingFang HK",
    ]);
    assert_eq!(order(&plain, &HONG_KONG)[..3], [4, 2, 1]);
    assert_eq!(order(&plain, &MACAU)[..3], [3, 2, 1]);
    assert_eq!(order(&plain, &TRADITIONAL)[..2], [2, 1]);
    assert_eq!(order(&plain, &SIMPLIFIED)[0], 1);

    let ui = named(&[
        "Hiragino Sans",
        ".PingFang UI SC",
        ".PingFang UI TC",
        ".PingFang UI MO",
        ".PingFang UI HK",
    ]);
    assert_eq!(order(&ui, &HONG_KONG)[..3], [4, 2, 1]);
    assert_eq!(order(&ui, &MACAU)[..3], [3, 2, 1]);
    assert_eq!(order(&ui, &TRADITIONAL)[..2], [2, 1]);
    assert_eq!(order(&ui, &SIMPLIFIED)[0], 1);

    // Traditional/Hong Kong/Macau also prefer `Heiti TC` before Simplified stand-ins when PingFang is absent.
    let heiti = named(&["Hiragino Sans", "Hiragino Sans GB", "Heiti SC", "Heiti TC"]);
    assert_eq!(order(&heiti, &TRADITIONAL), [3, 1, 2, 0]);
    assert_eq!(order(&heiti, &HONG_KONG), [3, 1, 2, 0]);
    assert_eq!(order(&heiti, &MACAU), [3, 1, 2, 0]);

    let mut collection = FontCollection::new();
    let mut aliases = crate::fonts::aliases::FamilyAliases::default();
    let mut ids = Vec::new();
    for family in [
        "Hiragino Sans",
        "PingFang SC",
        ".PingFang UI SC",
        "PingFang TC",
        ".PingFang UI TC",
        "PingFang MO",
        ".PingFang UI MO",
        "PingFang HK",
        ".PingFang UI HK",
    ] {
        let blob = Blob::from_vec(make_test_font(family, &['中', '直', '骨'], false));
        ids.extend(crate::fonts::system_fonts::register_blob(
            &mut collection,
            &mut aliases,
            blob,
        ));
    }
    register(&mut collection, &ids);

    let hani = Script::from_bytes(*b"Hani");
    let names_for = |tag: &str| -> Vec<String> {
        let lang = Language::parse(tag).unwrap();
        collection
            .fallback_families(FallbackKey::new(hani, Some(&lang)))
            .into_iter()
            .filter_map(|id| collection.family_name(id).map(|s| s.to_string()))
            .collect()
    };

    let hk_expected = [
        ".PingFang UI HK",
        "PingFang HK",
        ".PingFang UI TC",
        "PingFang TC",
        ".PingFang UI SC",
        "PingFang SC",
    ];
    for tag in ["zh-Hant-HK", "zh-HK"] {
        assert_eq!(names_for(tag)[..6], hk_expected, "{tag}");
    }
    let mo_expected = [
        ".PingFang UI MO",
        "PingFang MO",
        ".PingFang UI TC",
        "PingFang TC",
        ".PingFang UI SC",
        "PingFang SC",
    ];
    for tag in ["zh-Hant-MO", "zh-MO"] {
        assert_eq!(names_for(tag)[..6], mo_expected, "{tag}");
    }
    for tag in ["zh-Hant", "zh-Hant-TW", "zh-TW"] {
        assert_eq!(
            names_for(tag)[..4],
            [
                ".PingFang UI TC",
                "PingFang TC",
                ".PingFang UI SC",
                "PingFang SC",
            ],
            "{tag}"
        );
    }
    for tag in ["zh-Hans", "zh-Hans-CN", "zh-CN", "zh-SG"] {
        assert_eq!(
            names_for(tag)[..2],
            [".PingFang UI SC", "PingFang SC"],
            "{tag}"
        );
    }
}

/// Setting the language it already shapes in changes nothing.
#[test]
fn a_text_system_changes_language_once() {
    let _lang = ThreadLanguageGuard::new();
    let mut ts = TextSystem::default();
    // Sync `ts.language_epoch` with the active `ThreadLanguageGuard` before setting `ja`.
    ts.follow_language();
    let ja = Language::parse("ja").ok();
    assert!(ts.set_language(ja));
    assert!(!ts.set_language(ja));
    assert_eq!(ts.language(), ja);
    assert_eq!(ts.current_language(), ja);
}

/// A kana or Hangul paragraph must not hijack Han locale detection for separate Chinese
/// paragraphs under `zh`, `zh-Hant`, or `en`.
#[test]
fn mixed_script_paragraphs_isolate_han_language() {
    let ja = Language::parse("ja").ok();
    let ko = Language::parse("ko").ok();
    let zh = Language::parse("zh").ok();
    let zht = Language::parse("zh-Hant").ok();
    let zh_cn = Language::parse("zh-CN").ok();
    let en = Language::parse("en").ok();

    let text = "日本語のテスト\n\n繁體中文：直骨角次令海\n\n한국어 漢字";
    let zh_start = text.find("繁體中文").unwrap();
    let ko_start = text.find("한국어").unwrap();

    let lang_at = |default: Option<Language>, overrides: &[(std::ops::Range<usize>, Option<Language>)], byte: usize| {
        overrides
            .iter()
            .find(|(r, _)| r.contains(&byte))
            .map_or(default, |(_, l)| *l)
    };

    // Under Traditional Chinese (`zh-Hant`), only the kana paragraph becomes `ja`; the Han
    // paragraph stays `zh-Hant` and the Hangul paragraph becomes `ko`.
    let (def, ovs) = paragraph_languages(text, zht);
    assert_eq!(lang_at(def, &ovs, 0), ja);
    assert_eq!(lang_at(def, &ovs, zh_start), zht);
    assert_eq!(lang_at(def, &ovs, ko_start), ko);

    // Under Simplified Chinese (`zh`), the Han paragraph stays `zh`.
    let (def, ovs) = paragraph_languages(text, zh);
    assert_eq!(lang_at(def, &ovs, 0), ja);
    assert_eq!(lang_at(def, &ovs, zh_start), zh);
    assert_eq!(lang_at(def, &ovs, ko_start), ko);

    // Under English (`en`), the Han-only paragraph falls back to `zh-CN`, not `ja`.
    let (def, ovs) = paragraph_languages(text, en);
    assert_eq!(lang_at(def, &ovs, 0), ja);
    assert_eq!(lang_at(def, &ovs, zh_start), zh_cn);
    assert_eq!(lang_at(def, &ovs, ko_start), ko);

    // Lone CR (`\r`) splits paragraphs just like `\n` so kana before `\r` never selects
    // Japanese forms for Han after `\r`.
    let cr_text = "日本語のテスト\r繁體中文：直骨角次令海\r한국어 漢字";
    let cr_zh = cr_text.find("繁體中文").unwrap();
    let cr_ko = cr_text.find("한국어").unwrap();
    let (def, ovs) = paragraph_languages(cr_text, zht);
    assert_eq!(lang_at(def, &ovs, 0), ja);
    assert_eq!(lang_at(def, &ovs, cr_zh), zht);
    assert_eq!(lang_at(def, &ovs, cr_ko), ko);
    let (def, ovs) = paragraph_languages(cr_text, en);
    assert_eq!(lang_at(def, &ovs, 0), ja);
    assert_eq!(lang_at(def, &ovs, cr_zh), zh_cn);
    assert_eq!(lang_at(def, &ovs, cr_ko), ko);

    // CRLF (`\r\n`) stays one atomic break with no spurious override on the `\n` byte.
    let (def, ovs) = paragraph_languages("日本語のテスト\r\n日本語のテスト", zht);
    assert_eq!(def, ja);
    assert!(ovs.is_empty());

    // Single-paragraph Japanese sentence stays unified with zero overrides.
    let (def, ovs) = paragraph_languages("設定を開く", zht);
    assert_eq!(def, ja);
    assert!(ovs.is_empty());
}

#[test]
fn stray_kana_in_chinese_paragraph_keeps_chinese_han_language() {
    let ja = Language::parse("ja").ok();
    let zh = Language::parse("zh").ok();
    let zht = Language::parse("zh-Hant").ok();
    let zh_cn = Language::parse("zh-CN").ok();
    let en = Language::parse("en").ok();

    for sample in [
        "ア是一个日文片假名，这段话中的中文显示不正常",
        "是一个日文片假名，这段话中的中文显示不正常ア",
        "あ是一个日文片假名，这段话中的中文显示不正常",
        "ｱ是一个日文片假名，这段话中的中文显示不正常",
        "ア是一个日文片假名",
        "ア骨直角写",
        "在中文里写「テスト」这个词也不会影响整段中文",
    ] {
        assert_eq!(of_text(sample, en), zh_cn, "en locale: {sample}");
        assert_eq!(of_text(sample, None), zh_cn, "no locale: {sample}");
        assert_eq!(of_text(sample, zh), zh, "zh locale: {sample}");
        assert_eq!(of_text(sample, zht), zht, "zh-Hant locale: {sample}");
        assert_eq!(of_text(sample, ja), ja, "ja locale: {sample}");
    }

    // Pure kana and genuine Japanese phrases remain Japanese.
    for sample in ["ア", "あ", "ｱ", "設定を開く", "日本語のテスト", "日本語の", "日本語の中", "ファイル設定", "東京、大阪、京都は日本の都市です。"] {
        assert_eq!(of_text(sample, en), ja, "expected ja under en: {sample}");
        assert_eq!(of_text(sample, zht), ja, "expected ja under zh-Hant: {sample}");
    }
}
/// End-to-end shaping: a Japanese kana paragraph above a Traditional Chinese Han paragraph
/// must keep the Japanese paragraph on a Japanese CJK family while shaping the Chinese
/// paragraph with the Traditional Chinese family.
#[test]
fn multi_paragraph_shaping_isolates_japanese_and_traditional_chinese_han() {

    use crate::PositionedItem;
    use crate::fonts::blob::FontBlob as Blob;
    use rune_core::tok::TextStyle;
    use rune_font::name_id;

    let shared = ['日', '本', '語', 'の', '直', '骨', '角'];
    let jp_bytes = crate::fonts_tests::system_fonts::tests::make_test_font("Hiragino Sans", &shared, false);
    let tc_bytes = crate::fonts_tests::system_fonts::tests::make_test_font("PingFang TC", &shared, false);

    // Isolate from global language mutations and OS CJK discovery (e.g. macOS Hiragino Sans GB).
    let mut ts = TextSystem::with_config(
        crate::FontConfig::new()
            .families("Inter", "Inter")
            .system_fonts(false)
            .language("zh-Hant"),
    );
    let jp_blob = Blob::from_vec(jp_bytes);
    let tc_blob = Blob::from_vec(tc_bytes);
    let mut ids = crate::fonts::system_fonts::register_blob(&mut ts.font_state.fonts, &mut ts.font_state.family_aliases, jp_blob);
    ids.extend(crate::fonts::system_fonts::register_blob(&mut ts.font_state.fonts, &mut ts.font_state.family_aliases, tc_blob));
    register(&mut ts.font_state.fonts, &ids);

    let text = "日本語の\n直骨角";
    let layout = ts.layout_rich(text, &[], TextStyle::new(14.0, 400.0), 2.0, None);

    let mut para1_fam = None;
    let mut para2_fam = None;
    for line in layout.lines() {
        for item in line.items() {
            let PositionedItem::GlyphRun(gr) = item else { continue };
            let run = gr.run();
            let slice = &text[run.text_range()];
            let font = run.font();
            let fam = rune_font::FontRef::from_index(font.blob.as_ref(), font.index)
                .ok()
                .and_then(|f| f.name().ok())
                .and_then(|n| n.localized_strings(name_id::FAMILY).english_or_first())
                .map(|s| s.to_string())
                .unwrap_or_default();
            if slice.contains('日') {
                para1_fam = Some(fam);
            } else if slice.contains('直') {
                para2_fam = Some(fam);
            }
        }
    }
    let para1 = para1_fam.expect("Japanese paragraph run");
    let para2 = para2_fam.expect("Traditional Chinese paragraph run");
    assert!(draws(&JAPANESE, &para1).is_some(), "expected Japanese font for kana paragraph, got {para1:?}");
    assert!(
        draws(&TRADITIONAL, &para2).is_some() && draws(&JAPANESE, &para2).is_none(),
        "Chinese paragraph must not be hijacked to Japanese font, got {para2:?}"
    );
}

#[test]
fn text_scan_flags_cjk_lang_has_zero_false_negatives() {
    let en = Language::parse("en").ok();
    let mut buf = [0u8; 4];
    for cp in 0u32..=0x10_FFFF {
        let Some(ch) = char::from_u32(cp) else { continue };
        let s = ch.encode_utf8(&mut buf);
        if of_text(s, en) != en {
            assert!(
                crate::layout::shape::prepare::TextScanFlags::scan(s).may_have_cjk_lang,
                "TextScanFlags::may_have_cjk_lang missed CJK scalar U+{cp:04X}"
            );
        }
    }
    for ch in ['é', 'ü', '“', '—', '→', '≥', '⌘', '✓', '😀', '🚀'] {
        let s = ch.encode_utf8(&mut buf);
        assert!(
            !crate::layout::shape::prepare::TextScanFlags::scan(s).may_have_cjk_lang,
            "unexpected CJK language flag for U+{:04X}",
            ch as u32
        );
    }
    let ps = crate::layout::shape::prepare::TextScanFlags::scan("日本語\u{2029}中文");
    assert!(ps.has_para_break);
    assert!(!ps.has_newline);
    assert!(ps.may_have_cjk_lang);
}

#[test]
fn paragraph_languages_into_reuses_scratch_and_matches_owned() {
    let zht = Language::parse("zh-Hant").ok();
    let en = Language::parse("en").ok();
    let mut scratch = vec![(0..1, en)];
    for (text, chosen) in [
        ("plain ascii\nsecond line", en),
        ("設定を開く", zht),
        ("日本語のテスト\n\n繁體中文：直骨角次令海\n\n한국어 漢字", zht),
        ("日本語のテスト\u{2029}繁體中文：直骨角次令海", en),
    ] {
        let expected = paragraph_languages(text, chosen);
        let default = paragraph_languages_into(text, chosen, &mut scratch);
        assert_eq!((default, scratch.clone()), expected, "mismatch on {text:?}");
    }
}
#[test]
fn language_size_mix_and_span_style_lang() {
    assert_eq!(std::mem::size_of::<Language>(), 12);
    let ja = Language::parse("ja").expect("ja");
    let zht = Language::parse("zh_hant").expect("zh-Hant");
    assert_eq!(zht.as_str(), "zh-Hant");
    assert!(Language::parse("not_a_tag!!!").is_err());

    let base = 0x1234_5678_9abc_def0u64;
    assert_eq!(crate::mix_language(base, None), base);
    let k_ja = crate::mix_language(base, Some(ja));
    let k_zht = crate::mix_language(base, Some(zht));
    assert_ne!(k_ja, base);
    assert_ne!(k_ja, k_zht);

    let empty = crate::SpanStyle::new(0, 4).lang("   ").lang("bad!!!");
    assert!(!empty.has_effect());
    assert_eq!(empty.span_lang(), None);
    assert_eq!(crate::mix_span_styles(base, &[empty.clone()]), base);

    let s = crate::SpanStyle::new(0, 6).lang("zh_hant");
    assert!(s.has_effect());
    assert_eq!(s.span_lang(), Some(zht));
    assert_eq!(s.with_range(1, 3).span_lang(), Some(zht));
    assert_eq!(s.for_text_input().unwrap().span_lang(), Some(zht));
    assert_ne!(crate::mix_span_styles(base, &[s.clone()]), base);

    let flat = crate::layout::span::flatten_span_styles(&[
        crate::SpanStyle::new(0, 6).lang("ja"),
        crate::SpanStyle::new(2, 4).lang("fr"),
    ]);
    assert_eq!(flat.len(), 3);
    assert_eq!(flat[0].span_lang().map(|l| l.as_str().to_owned()), Some("ja".into()));
    assert_eq!(flat[1].span_lang().map(|l| l.as_str().to_owned()), Some("fr".into()));
    assert_eq!(flat[2].span_lang().map(|l| l.as_str().to_owned()), Some("ja".into()));

    let opts = crate::RichLayoutOptions::new().language("ja").language("bad!!!");
    assert_eq!(opts.language_value(), Some(ja));
    assert_eq!(opts.language("").language_value(), None);
}
