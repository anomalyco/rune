use std::path::PathBuf;

use crate::fonts::blob::FontBlob as Blob;

use crate::fonts::system_fonts::script_fallbacks::fallback_retry_locales;
use crate::TextSystem;
use crate::fonts::fallback;
use crate::fonts_tests::system_fonts::tests::make_test_font;

#[test]
fn pa_arab_pk_retries_base_arabic_then_neutral_locale() {
    assert_eq!(fallback_retry_locales(&['گ', 'ں'], Some("pa-Arab-PK")), vec!["ar", ""]);
    assert_eq!(fallback_retry_locales(&['گ'], Some("ar")), vec![""]);
    assert_eq!(fallback_retry_locales(&['گ'], Some("")), vec!["ar"]);
    assert_eq!(fallback_retry_locales(&['ש'], Some("yi-Hebr")), vec!["he", ""]);
    assert_eq!(fallback_retry_locales(&['ཀ'], Some("dz")), vec![""]);
}

#[test]
fn tamil_script_fallback_is_registered_with_retry_locale_and_windows_defaults() {
    let taml = fallback::SCRIPT_FONTS
        .iter()
        .find(|sf| sf.script == b"Taml")
        .expect("Taml entry in SCRIPT_FONTS");
    assert!(taml.covers('\u{0B80}'));
    assert!(taml.covers('ச'));
    assert!(taml.covers('\u{0BC8}'));
    assert!(taml.covers('\u{0BFF}'));
    assert!(!taml.covers('a'));

    assert_eq!(fallback_retry_locales(&['ச', '\u{0BC6}'], Some("ta-SG")), vec!["ta", ""]);
    assert_eq!(fallback_retry_locales(&['ச'], Some("ta")), vec![""]);
    assert_eq!(fallback_retry_locales(&['ச'], Some("")), vec!["ta"]);

    #[cfg(windows)]
    {
        use crate::fonts::system_fonts::script_fallbacks::windows_script_default_families;
        assert_eq!(windows_script_default_families(b"Taml"), &["Nirmala UI", "Nirmala Text"]);
    }
}

#[test]
fn myanmar_script_fallback_is_registered_and_beats_symbol_tail() {
    use super::tests::{glyph_signature, register_test_font};
    use crate::{FontConfig, TextStyle};

    let mymr = fallback::SCRIPT_FONTS
        .iter()
        .find(|sf| sf.script == b"Mymr")
        .expect("Mymr entry in SCRIPT_FONTS");
    for ch in ['\u{1000}', 'တ', '\u{1031}', '\u{109F}', '\u{A9E0}', '\u{A9FF}', '\u{AA60}', '\u{AA7F}'] {
        assert!(mymr.covers(ch), "Mymr should cover U+{:04X}", ch as u32);
    }
    assert!(!mymr.covers('a'));

    assert_eq!(fallback_retry_locales(&['မ', '\u{103C}'], Some("my-MM")), vec!["my", ""]);
    assert_eq!(fallback_retry_locales(&['မ'], Some("my")), vec![""]);
    assert_eq!(fallback_retry_locales(&['မ'], Some("")), vec!["my"]);

    #[cfg(windows)]
    {
        use crate::fonts::system_fonts::script_fallbacks::windows_script_default_families;
        assert_eq!(windows_script_default_families(b"Mymr"), &["Myanmar Text"]);
    }

    // Even when a broad-coverage fallback font (such as GNU Unifont) is already in the symbol
    // tail, a registered `Mymr` script fallback wins for Myanmar clusters.
    const INTER: &[u8] = include_bytes!("../../../../rune/assets/Inter-Regular.ttf");
    let mut ts = TextSystem::with_config(
        FontConfig::new().fonts(&[INTER]).families("Inter", "Inter").system_fonts(false),
    );
    ts.font_state.symbol_families.clear();
    register_test_font(&mut ts, make_test_font("Mock Unifont", &['က', 'တ', '✦'], false));
    ts.font_state.push_symbol_family_for_test("Mock Unifont", false);
    let noto = register_test_font(&mut ts, make_test_font("Mock Noto Myanmar", &['က', 'တ'], false));
    ts.font_state.append_script_fallbacks(b"Mymr", &[noto]);
    let (glyphs, _, _) = glyph_signature(&mut ts, "ကတ", &[], TextStyle::new(14.0, 400.0));
    assert_eq!(
        glyphs,
        vec![("Mock Noto Myanmar".to_owned(), 1), ("Mock Noto Myanmar".to_owned(), 2)],
    );
}

#[test]
fn myanmar_runs_preserve_shaped_mark_positions() {
    use crate::layout::symbol_spacing::{RunMarkY, run_mark_y_offsets};
    use crate::{FontConfig, PositionedItem, TextStyle};

    let mock = make_test_font("Mock Mymr", &['ည', '\u{1037}', '\u{103A}'], false);
    let mut ts = TextSystem::with_config(
        FontConfig::new().with_font(mock).families("Mock Mymr", "Mock Mymr").system_fonts(false),
    );
    let layout = ts.layout_rich("ည့်", &[], TextStyle::new(16.0, 400.0), 1.0, None);
    let mut saw_run = false;
    for line in layout.lines() {
        for item in line.items() {
            let PositionedItem::GlyphRun(gr) = item else { continue };
            saw_run = true;
            assert!(gr.run().raw().has_mark_pos(), "Myanmar run must set has_mark_pos");
            assert!(run_mark_y_offsets(&gr).is_none(), "Myanmar run must skip RunMarkY");
        }
    }
    assert!(saw_run);

    #[cfg(target_os = "macos")]
    let sys_fonts: &[(&str, &str)] = &[
        ("/System/Library/Fonts/NotoSansMyanmar.ttc", "Noto Sans Myanmar"),
        ("/System/Library/Fonts/Supplemental/Myanmar Sangam MN.ttc", "Myanmar Sangam MN"),
        ("/System/Library/Fonts/Supplemental/Myanmar MN.ttc", "Myanmar MN"),
    ];
    #[cfg(target_os = "windows")]
    let win_path = std::path::PathBuf::from(
        std::env::var_os("WINDIR").unwrap_or_else(|| "C:\\Windows".into()),
    )
    .join("Fonts")
    .join("mmrtext.ttf");
    #[cfg(target_os = "windows")]
    let win_str = win_path.to_string_lossy().into_owned();
    #[cfg(target_os = "windows")]
    let sys_fonts: &[(&str, &str)] = &[(win_str.as_str(), "Myanmar Text")];
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let sys_fonts: &[(&str, &str)] = &[];

    let words = [
        "မင်္ဂလာပါ",
        "မြန်မာ",
        "ကျေးဇူးတင်ပါတယ်",
        "နေကောင်းလား",
        "ကြည့်ရှု",
        "သိပ္ပံ",
        "သင်္ကြန်",
        "မန္တလေး",
        "သုံး",
    ];
    for &(path, family) in sys_fonts {
        let Ok(bytes) = std::fs::read(path) else { continue };
        let mut ts = TextSystem::with_config(
            FontConfig::new().with_font(bytes).families(family, family).system_fonts(false),
        );
        for word in words {
            let layout = ts.layout_rich(word, &[], TextStyle::new(16.0, 400.0), 1.0, None);
            for line in layout.lines() {
                for item in line.items() {
                    let PositionedItem::GlyphRun(gr) = item else { continue };
                    assert!(gr.run().raw().has_mark_pos(), "{family}: {word}");
                    assert!(run_mark_y_offsets(&gr).is_none(), "{family}: {word}");
                    let mut my = RunMarkY::new(&gr);
                    for g in gr.glyphs() {
                        assert_eq!(my.next_y(&gr, g).to_bits(), g.y.to_bits(), "{family}: {word}");
                    }
                }
            }
        }
    }
}

#[test]
fn empty_script_fallback_never_permanently_latches_script_bit() {
    let arab_idx = fallback::SCRIPT_FONTS
        .iter()
        .position(|f| f.script == b"Arab")
        .expect("Arab script entry");
    let mut ts = TextSystem::new_local(&[], ("Inter", "Inter"));
    assert_eq!(ts.font_state.scripts & (1u64 << arab_idx), 0);

    // Failed lookup (zero families returned) must NOT latch the script bit.
    assert!(!ts.register_script_entries(arab_idx, Vec::new()));
    assert_eq!(
        ts.font_state.scripts & (1u64 << arab_idx),
        0,
        "empty script load must not permanently latch self.scripts"
    );

    if !crate::system_fonts_enabled() {
        return;
    }
    // Subsequent retry returning a real Arabic font registers and latches the bit.
    let arabic_bytes = make_test_font("TestArabicFallback", &['گ', 'ھ', 'ر', 'ں'], false);
    let entry = (PathBuf::from("test-arabic-fallback.ttf"), Blob::from_vec(arabic_bytes));
    assert!(ts.register_script_entries(arab_idx, vec![entry]));
    assert_ne!(
        ts.font_state.scripts & (1u64 << arab_idx),
        0,
        "successful script load should latch self.scripts"
    );
}

#[test]
fn explicit_hani_script_fallback_covers_hanzi_and_fullwidth_punctuation_over_symbol_family() {
    use super::tests::{glyph_signature, register_test_font};
    use crate::TextStyle;
    const INTER: &[u8] = include_bytes!("../../../../rune/assets/Inter-Regular.ttf");

    let mut ts = TextSystem::new_local(&[INTER], ("Inter", "ui-monospace"));
    ts.font_state.symbol_families.clear();
    register_test_font(&mut ts, make_test_font("Mock Apple Symbols", &['？', '，', '！', '：', '；', '✦'], false));
    ts.font_state.push_symbol_family_for_test("Mock Apple Symbols", false);
    let sys_cjk = register_test_font(&mut ts, make_test_font("Mock Sys CJK", &['测', '试', '文', '字', '？', '，', '。', '！', '：', '；'], false));
    ts.font_state.fallbacks.system_cjk.push(sys_cjk);
    ts.font_state.register_cjk_fallbacks(&[sys_cjk]);
    register_test_font(&mut ts, make_test_font("User Hani Override", &['测', '试', '文', '字', '？', '，', '。', '！', '：', '；'], false));
    assert!(ts.set_script_fallback(*b"Hani", "User Hani Override"));

    let sample = "测试文字？，。！：；✦";
    ts.font_state.fallbacks.cjk.extend([None, Some("zh-CN".to_owned())]);
    ts.font_state.fallbacks.asked.extend(sample.chars());

    let (glyphs, _, _) = glyph_signature(&mut ts, sample, &[], TextStyle::new(16.0, 400.0));
    assert_eq!(glyphs.len(), 11, "{glyphs:?}");
    for (i, (fam, gid)) in glyphs.iter().enumerate() {
        let want = if i == 10 { "Mock Apple Symbols" } else { "User Hani Override" };
        assert_eq!(fam, want, "glyph[{i}] got {fam} (gid={gid})");
        assert_ne!(*gid, 0);
    }
}

#[test]
fn script_fallbacks_beat_symbol_tail_regardless_of_load_order() {
    use std::rc::Rc;

    use super::tests::{glyph_signature, register_test_font};
    use crate::{
        Alignment, BrokenParagraph, Flow, FontConfig, PositionedItem, TextDir, TextInput,
        TextLayout, TextStyle,
    };

    const INTER: &[u8] = include_bytes!("../../../../rune/assets/Inter-Regular.ttf");
    const PLEX: &[u8] = include_bytes!("../../../../rune/assets/IBMPlexMono-Regular.ttf");
    let style = TextStyle::new(14.0, 400.0);

    let new_ts = || {
        let mut ts = TextSystem::with_config(
            FontConfig::new()
                .fonts(&[INTER, PLEX])
                .families("Inter", "IBM Plex Mono")
                .system_fonts(false),
        );
        ts.font_state.symbol_families.clear();
        ts
    };
    let register_script = |ts: &mut TextSystem, tag: &[u8; 4], name: &str, cps: &[char]| {
        let id = register_test_font(ts, make_test_font(name, cps, false));
        ts.font_state.append_script_fallbacks(tag, &[id]);
    };
    let load_symbols = |ts: &mut TextSystem| {
        register_test_font(
            ts,
            make_test_font(
                "Mock Symbol Sans",
                &['A', 'א', 'ב', 'ش', 'क', 'ক', 'ச', 'ก', '✦'],
                false,
            ),
        );
        ts.font_state
            .push_symbol_family_for_test("Mock Symbol Sans", false);
        register_test_font(ts, make_test_font("Mock Emoji", &['😀'], true));
        ts.font_state
            .push_symbol_family_for_test("Mock Emoji", true);
    };
    let layout_glyphs = |layout: &BrokenParagraph| -> Vec<(String, u32)> {
        let mut out = Vec::new();
        for line in layout.lines() {
            for item in line.items() {
                let PositionedItem::GlyphRun(run) = item else {
                    continue;
                };
                let font = run.run().font();
                let family = rune_font::FontRef::from_index(font.blob.as_ref(), font.index)
                    .ok()
                    .and_then(|f| f.name().ok())
                    .and_then(|n| {
                        n.localized_strings(rune_font::name_id::FAMILY)
                            .english_or_first()
                            .map(|s| s.to_string())
                    })
                    .unwrap_or_default();
                out.extend(run.glyphs().map(|g| (family.clone(), g.id)));
            }
        }
        out
    };
    let lay_editor = |ts: &mut TextSystem, content: &str, prev: Option<TextLayout>| {
        let input = TextInput {
            by_paragraph: true,
            dir: TextDir::Plaintext(Some(Flow::Ltr)),
            ..TextInput::plain(content, &[], style)
        };
        let TextLayout::Paragraphs(pl) =
            ts.layout_text_owned(&input, true, 1.0, Some(500.0), Alignment::Start, prev)
        else {
            panic!("expected ParagraphLayout");
        };
        ts.end_commit();
        pl
    };

    // Hebrew loaded before symbol+emoji tail: retained and newly shaped identical lines agree
    // without invalidating the retained paragraph layout.
    let mut hebr_first = new_ts();
    register_script(&mut hebr_first, b"Hebr", "Mock Hebr", &['א', 'ב', '✦']);
    let old = lay_editor(&mut hebr_first, "left\nא\nrow\nX\ntail", None);
    let old_hebr = Rc::clone(&old.paragraphs[1].layout);
    let epoch_before = hebr_first.text_epoch();
    load_symbols(&mut hebr_first);
    lay_editor(&mut hebr_first, "v\n😀\nr", None);
    let now = lay_editor(
        &mut hebr_first,
        "left\nא\nrow\nא\ntail",
        Some(TextLayout::Paragraphs(old)),
    );
    assert_eq!(hebr_first.text_epoch(), epoch_before);
    assert!(Rc::ptr_eq(&now.paragraphs[1].layout, &old_hebr));
    let first_glyphs = layout_glyphs(&now.paragraphs[1].layout);
    let second_glyphs = layout_glyphs(&now.paragraphs[3].layout);
    assert_eq!(first_glyphs, second_glyphs);
    assert_eq!(first_glyphs, vec![("Mock Hebr".to_owned(), 1)]);
    assert_eq!(
        now.paragraphs[1].layout.full_width().to_bits(),
        now.paragraphs[3].layout.full_width().to_bits(),
    );

    // Reverse order: symbol+emoji tail loaded before Hebrew resolves the same face and glyph.
    let mut sym_first = new_ts();
    load_symbols(&mut sym_first);
    register_script(&mut sym_first, b"Hebr", "Mock Hebr", &['א', 'ב', '✦']);
    let (rev_glyphs, _, _) = glyph_signature(&mut sym_first, "א", &[], style);
    assert_eq!(rev_glyphs, first_glyphs);

    // Neutral symbols stay on the symbol tail inside both Hebrew and Latin runs even though
    // `Mock Hebr` covers `✦` and `append_script_fallbacks` also registers it on `Latn`.
    let (mut mixed, _, _) = glyph_signature(&mut sym_first, "א✦ב", &[], style);
    mixed.sort();
    assert_eq!(
        mixed,
        vec![
            ("Mock Hebr".to_owned(), 1),
            ("Mock Hebr".to_owned(), 2),
            ("Mock Symbol Sans".to_owned(), 9),
        ],
    );
    let (latn_sym, _, _) = glyph_signature(&mut sym_first, "✦", &[], style);
    assert_eq!(latn_sym, vec![("Mock Symbol Sans".to_owned(), 9)]);

    // All other `SCRIPT_FONTS` scripts also prefer their registered fallback over the symbol tail.
    for (tag, name, ch) in [
        (b"Arab", "Mock Arab", 'ش'),
        (b"Deva", "Mock Deva", 'क'),
        (b"Beng", "Mock Beng", 'ক'),
        (b"Taml", "Mock Taml", 'ச'),
        (b"Thai", "Mock Thai", 'ก'),
    ] {
        register_script(&mut sym_first, tag, name, &[ch]);
        let text = ch.to_string();
        let (glyphs, _, _) = glyph_signature(&mut sym_first, &text, &[], style);
        assert_eq!(glyphs, vec![(name.to_owned(), 1)], "script {tag:?}");
    }

    // Monospace `mono_scripts` stay ahead of `Mock Hebr` and the symbol tail.
    register_test_font(
        &mut sym_first,
        make_test_font("Mock Mono Hebr", &['א'], false),
    );
    sym_first.font_state.mono_scripts = Some(vec!["Mock Mono Hebr"]);
    let (mono_glyphs, _, _) = glyph_signature(&mut sym_first, "א", &[], style.mono());
    assert_eq!(mono_glyphs, vec![("Mock Mono Hebr".to_owned(), 1)]);

    // Explicit user-listed symbol font keeps priority over the registered script fallback.
    sym_first.apply_families("Inter, \"Mock Symbol Sans\"", "IBM Plex Mono");
    let (explicit_glyphs, _, _) = glyph_signature(&mut sym_first, "א", &[], style);
    assert_eq!(explicit_glyphs, vec![("Mock Symbol Sans".to_owned(), 2)]);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn span_family_symbol_tail_does_not_suppress_script_fallback_lookup() {
    use std::sync::Arc;

    use super::tests::register_test_font;
    use crate::layout::span_map::SpanMap;
    use crate::{FontConfig, SpanFamily, SpanStyle, TextStyle};

    if !crate::system_fonts_enabled() {
        return;
    }
    const INTER: &[u8] = include_bytes!("../../../../rune/assets/Inter-Regular.ttf");
    let hebr_idx = fallback::SCRIPT_FONTS
        .iter()
        .position(|sf| sf.script == b"Hebr")
        .expect("Hebr script entry");
    let style = TextStyle::new(14.0, 400.0);
    let text = "א";
    let spans = [SpanStyle::new(0, text.len()).family(SpanFamily::Sans)];

    let mut ts = TextSystem::with_config(
        FontConfig::new()
            .fonts(&[INTER])
            .families("Inter", "Inter")
            .system_fonts(true),
    );
    ts.font_state.symbol_families.clear();
    register_test_font(
        &mut ts,
        make_test_font("Mock Symbol Sans", &['A', 'א'], false),
    );
    ts.font_state
        .push_symbol_family_for_test("Mock Symbol Sans", false);
    ts.set_async_fallback_waker(Some(Arc::new(|| {})));
    ts.font_state.fallbacks.async_load.fail_enqueue = true;
    ts.font_state.has_unresolved_fallback = false;
    ts.font_state.mono_scripts = None;

    ts.load_fallbacks(text, style, &[], &SpanMap::empty(), &spans, &[], None);
    assert!(
        ts.font_state.has_unresolved_fallback
            || ts.font_state.mono_scripts.is_some()
            || (ts.font_state.scripts & (1u64 << hebr_idx)) != 0,
        "symbol tail covering Hebrew inside a SpanFamily span must not suppress script fallback lookup",
    );

    // An explicit span family covering Hebrew still suppresses unnecessary system lookup.
    let mut explicit_ts = TextSystem::with_config(
        FontConfig::new()
            .fonts(&[INTER])
            .families("Inter", "Inter")
            .system_fonts(true),
    );
    explicit_ts.font_state.symbol_families.clear();
    register_test_font(
        &mut explicit_ts,
        make_test_font("Mock Explicit Hebr", &['א'], false),
    );
    explicit_ts.set_async_fallback_waker(Some(Arc::new(|| {})));
    explicit_ts.font_state.fallbacks.async_load.fail_enqueue = true;
    explicit_ts.font_state.has_unresolved_fallback = false;
    explicit_ts.font_state.mono_scripts = None;
    let explicit_spans = [SpanStyle::new(0, text.len()).family("Mock Explicit Hebr")];

    explicit_ts.load_fallbacks(
        text,
        style,
        &[],
        &SpanMap::empty(),
        &explicit_spans,
        &[],
        None,
    );
    assert!(!explicit_ts.font_state.has_unresolved_fallback);
    assert!(explicit_ts.font_state.mono_scripts.is_none());
    assert_eq!(explicit_ts.font_state.scripts & (1u64 << hebr_idx), 0);
}
