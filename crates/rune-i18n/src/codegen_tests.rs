use std::ffi::OsStr;
use std::fs;
use std::sync::atomic::{AtomicU64, Ordering};

use super::{generate, is_browser_target};
use crate::{Catalog, I18n, Key, LocaleInfo, Messages, PluralCategory, PluralKey};

#[test]
fn browser_target_matches_only_wasm32_unknown() {
    assert!(is_browser_target(Some(OsStr::new("wasm32")), Some(OsStr::new("unknown"))));
    assert!(!is_browser_target(Some(OsStr::new("wasm32")), Some(OsStr::new("wasi"))));
    assert!(!is_browser_target(Some(OsStr::new("wasm32")), Some(OsStr::new("emscripten"))));
    assert!(!is_browser_target(Some(OsStr::new("wasm32")), None));
    assert!(!is_browser_target(Some(OsStr::new("x86_64")), Some(OsStr::new("linux"))));
    assert!(!is_browser_target(Some(OsStr::new("aarch64")), Some(OsStr::new("macos"))));
    assert!(!is_browser_target(None, None));
}

#[test]
fn codegen_bcp47_parent_blobs_inherit_rtl_parents_and_isolate_ltr_fallbacks() {
    static NEXT_ID: AtomicU64 = AtomicU64::new(0);
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!("rune-i18n-codegen-bcp47-{}-{id}", std::process::id()));
    let src_dir = root.join("src");
    let layer_dir = src_dir.join("app");
    let out_dir = root.join("out");
    fs::create_dir_all(&layer_dir).expect("create layer dir");
    fs::create_dir_all(&out_dir).expect("create out dir");

    fs::write(
        src_dir.join("locales.json"),
        r#"{
            "layers": ["app"],
            "locales": [
                { "id": "en", "tag": "en", "label": "English" },
                { "id": "fr", "tag": "fr", "label": "Français" },
                { "id": "fr_ca", "tag": "fr-CA", "label": "Français (Canada)" },
                { "id": "zh", "tag": "zh", "label": "中文" },
                { "id": "zh_hant", "tag": "zh-Hant", "label": "繁體中文" },
                { "id": "zh_hant_hk", "tag": "zh-Hant-HK", "label": "繁體中文（香港）" },
                { "id": "ar", "tag": "ar", "label": "العربية", "rtl": true },
                { "id": "ar_eg", "tag": "ar-EG", "label": "العربية (مصر)", "rtl": true },
                { "id": "pa", "tag": "pa", "label": "ਪੰਜਾਬੀ" },
                { "id": "pa_arab", "tag": "pa-Arab", "label": "پنجابی", "rtl": true }
            ]
        }"#,
    )
    .expect("write locales.json");

    fs::write(
        layer_dir.join("en.json"),
        r#"{
            "greeting": "Hello",
            "farewell": "Goodbye",
            "script_only": "Script",
            "local": "Local",
            "files.one": "1 file",
            "files.other": "{{count}} files",
            "docs.one": "1 doc",
            "docs.other": "{{count}} docs",
            "notes.one": "1 note",
            "notes.other": "{{count}} notes"
        }"#,
    )
    .expect("write en.json");
    fs::write(
        layer_dir.join("fr.json"),
        r#"{ "greeting": "Bonjour", "files.one": "1 fichier", "files.other": "{{count}} fichiers" }"#,
    )
    .expect("write fr.json");
    fs::write(layer_dir.join("fr_ca.json"), r#"{ "local": "Local CA" }"#).expect("write fr_ca.json");
    fs::write(layer_dir.join("zh.json"), r#"{ "greeting": "你好" }"#).expect("write zh.json");
    fs::write(layer_dir.join("zh_hant.json"), r#"{ "script_only": "繁體" }"#).expect("write zh_hant.json");
    fs::write(layer_dir.join("zh_hant_hk.json"), r#"{ "local": "香港" }"#).expect("write zh_hant_hk.json");
    // ar defines greeting, files.other (omits files.one), docs.one (omits docs.other);
    // omits farewell and notes.* completely.
    fs::write(
        layer_dir.join("ar.json"),
        r#"{ "greeting": "مرحبا", "files.other": "ملفات", "docs.one": "مستند واحد" }"#,
    )
    .expect("write ar.json");
    // ar-EG overrides local only; inherits greeting/files/docs from ar and farewell/notes from en.
    fs::write(layer_dir.join("ar_eg.json"), r#"{ "local": "مصري" }"#).expect("write ar_eg.json");
    // pa (LTR) defines greeting and files.other; pa-Arab (RTL) overrides local only.
    fs::write(layer_dir.join("pa.json"), r#"{ "greeting": "pa-hi", "files.other": "pa-files" }"#)
        .expect("write pa.json");
    fs::write(layer_dir.join("pa_arab.json"), r#"{ "local": "pa-arab-local" }"#).expect("write pa_arab.json");

    generate(&src_dir, &out_dir).expect("codegen::generate");

    let blobs = out_dir.join("i18n");
    let ar_eg_txt = fs::read_to_string(blobs.join("ar_eg.txt")).expect("read ar_eg.txt");
    // ar-EG must NOT bake LRI/PDI English for keys covered by RTL parent ar.
    assert!(!ar_eg_txt.contains("\u{2066}Hello\u{2069}"), "ar_eg.txt should inherit greeting from ar: {ar_eg_txt:?}");
    assert!(!ar_eg_txt.contains("\u{2066}1 file\u{2069}"), "ar_eg.txt should inherit files from ar: {ar_eg_txt:?}");
    assert!(!ar_eg_txt.contains("\u{2066}{{count}} files\u{2069}"), "ar_eg.txt should inherit files.other from ar: {ar_eg_txt:?}");
    assert!(!ar_eg_txt.contains("\u{2066}{{count}} docs\u{2069}"), "ar_eg.txt must not bake docs.other and shadow ar docs.one: {ar_eg_txt:?}");
    // Keys missing from BOTH ar-EG and ar MUST isolate LTR English source.
    assert!(ar_eg_txt.contains("\u{2066}Goodbye\u{2069}"), "ar_eg.txt must isolate missing farewell: {ar_eg_txt:?}");
    assert!(ar_eg_txt.contains("\u{2066}1 note\u{2069}"), "ar_eg.txt must isolate missing notes.one: {ar_eg_txt:?}");
    assert!(ar_eg_txt.contains("\u{2066}{{count}} notes\u{2069}"), "ar_eg.txt must isolate missing notes.other: {ar_eg_txt:?}");

    // Verify runtime resolution by loading every generated blob into a Catalog + I18n.
    static KEYS: [&str; 10] = [
        "docs.one",
        "docs.other",
        "farewell",
        "files.one",
        "files.other",
        "greeting",
        "local",
        "notes.one",
        "notes.other",
        "script_only",
    ];
    static PLURALS: [&str; 3] = ["docs", "files", "notes"];
    static FORMS: [[u32; 6]; 3] = [
        [u32::MAX, 0, u32::MAX, u32::MAX, u32::MAX, 1],
        [u32::MAX, 3, u32::MAX, u32::MAX, u32::MAX, 4],
        [u32::MAX, 7, u32::MAX, u32::MAX, u32::MAX, 8],
    ];
    static LOCALES: [LocaleInfo; 10] = [
        LocaleInfo::new("en", "en", "English", false),
        LocaleInfo::new("fr", "fr", "Français", false),
        LocaleInfo::new("fr_ca", "fr-CA", "Français (Canada)", false),
        LocaleInfo::new("zh", "zh", "中文", false),
        LocaleInfo::new("zh_hant", "zh-Hant", "繁體中文", false),
        LocaleInfo::new("zh_hant_hk", "zh-Hant-HK", "繁體中文（香港）", false),
        LocaleInfo::new("ar", "ar", "العربية", true),
        LocaleInfo::new("ar_eg", "ar-EG", "العربية (مصر)", true),
        LocaleInfo::new("pa", "pa", "ਪੰਜਾਬੀ", false),
        LocaleInfo::new("pa_arab", "pa-Arab", "پنجابی", true),
    ];
    static MESSAGES: [Messages; 10] = [
        Messages::later(),
        Messages::later(),
        Messages::later(),
        Messages::later(),
        Messages::later(),
        Messages::later(),
        Messages::later(),
        Messages::later(),
        Messages::later(),
        Messages::later(),
    ];
    static CATALOG: Catalog = Catalog::new(&KEYS, &PLURALS, &FORMS, &LOCALES, &MESSAGES);

    for (idx, locale) in LOCALES.iter().enumerate() {
        let txt: &'static str = Box::leak(
            fs::read_to_string(blobs.join(format!("{}.txt", locale.id()))).expect("read txt").into_boxed_str(),
        );
        let spans: &'static [u8] = Box::leak(
            fs::read(blobs.join(format!("{}.spans", locale.id()))).expect("read spans").into_boxed_slice(),
        );
        CATALOG.load_blob(idx, txt, spans).expect("load generated blob");
    }

    let i18n = I18n::new(&CATALOG);
    let greeting = Key::named(&KEYS, "greeting");
    let farewell = Key::named(&KEYS, "farewell");
    let script_only = Key::named(&KEYS, "script_only");
    let local = Key::named(&KEYS, "local");
    let docs = PluralKey::named(&PLURALS, "docs");
    let files = PluralKey::named(&PLURALS, "files");
    let notes = PluralKey::named(&PLURALS, "notes");

    // fr-CA -> fr -> en
    assert!(i18n.set_locale(2));
    assert_eq!(i18n.text(local), "Local CA");
    assert_eq!(i18n.text(greeting), "Bonjour");
    assert_eq!(i18n.text(farewell), "Goodbye");
    assert_eq!(i18n.plural_form(files, PluralCategory::One), "1 fichier");
    assert_eq!(i18n.plural_form(files, PluralCategory::Other), "{{count}} fichiers");

    // zh-Hant-HK -> zh-Hant -> zh -> en
    assert!(i18n.set_locale(5));
    assert_eq!(i18n.text(local), "香港");
    assert_eq!(i18n.text(script_only), "繁體");
    assert_eq!(i18n.text(greeting), "你好");
    assert_eq!(i18n.text(farewell), "Goodbye");

    // ar-EG (RTL) -> ar (RTL) -> en (LTR)
    assert!(i18n.set_locale(7));
    assert_eq!(i18n.text(local), "مصري");
    assert_eq!(i18n.text(greeting), "مرحبا");
    assert_eq!(i18n.text(farewell), "\u{2066}Goodbye\u{2069}");
    assert_eq!(i18n.plural_form(files, PluralCategory::One), "ملفات");
    assert_eq!(i18n.plural_form(files, PluralCategory::Other), "ملفات");
    assert_eq!(i18n.plural_form(docs, PluralCategory::One), "مستند واحد");
    assert_eq!(i18n.plural_form(docs, PluralCategory::Other), "\u{2066}{{count}} docs\u{2069}");
    assert_eq!(i18n.plural_form(notes, PluralCategory::One), "\u{2066}1 note\u{2069}");
    assert_eq!(i18n.plural_form(notes, PluralCategory::Few), "\u{2066}{{count}} notes\u{2069}");
    assert_eq!(i18n.plural_form(notes, PluralCategory::Other), "\u{2066}{{count}} notes\u{2069}");

    // pa-Arab (RTL) -> pa (LTR) -> en (LTR)
    assert!(i18n.set_locale(9));
    assert_eq!(i18n.text(local), "pa-arab-local");
    assert_eq!(i18n.text(greeting), "\u{2066}pa-hi\u{2069}");
    assert_eq!(i18n.plural_form(files, PluralCategory::One), "\u{2066}pa-files\u{2069}");
    assert_eq!(i18n.text(farewell), "\u{2066}Goodbye\u{2069}");

    fs::remove_dir_all(&root).expect("cleanup temp dir");
}
