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

#[test]
fn sha256_matches_fips_180_4_vectors() {
    assert_eq!(super::sha256::sha256_16(b""), "e3b0c44298fc1c14");
    assert_eq!(super::sha256::sha256_16(b"abc"), "ba7816bf8f01cfea");
    let msg56 = b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq";
    assert_eq!(super::sha256::sha256_16(msg56), "248d6a61d20638b8");
}

#[test]
fn generate_later_emits_manifest_and_hashed_later_web_paths() {
    static NEXT_ID: AtomicU64 = AtomicU64::new(0);
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!("rune-i18n-codegen-manifest-{}-{id}", std::process::id()));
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
                { "id": "fr", "tag": "fr", "label": "Français" }
            ]
        }"#,
    )
    .expect("write locales.json");
    fs::write(layer_dir.join("en.json"), r#"{ "hello": "Hello" }"#).expect("write en.json");
    fs::write(layer_dir.join("fr.json"), r#"{ "hello": "Bonjour" }"#).expect("write fr.json");

    super::generate_later(&src_dir, &out_dir).expect("generate_later");

    let manifest_raw = fs::read_to_string(out_dir.join("i18n/manifest.json")).expect("read manifest.json");
    let manifest = rune_json::parse_owned(&manifest_raw).expect("parse manifest.json");
    assert_eq!(manifest.get("version").and_then(rune_json::Value::as_i64), Some(1));
    assert_eq!(manifest.get("later").and_then(rune_json::Value::as_bool), Some(true));
    let locales = manifest
        .get("locales")
        .and_then(rune_json::Value::as_array)
        .expect("locales array");
    assert_eq!(locales.len(), 2);
    assert_eq!(locales[0].get("embedded").and_then(rune_json::Value::as_bool), Some(true));
    assert_eq!(locales[1].get("embedded").and_then(rune_json::Value::as_bool), Some(false));

    let fr_txt_asset = locales[1]
        .get("txt")
        .and_then(|v| v.get("asset"))
        .and_then(rune_json::Value::as_str)
        .expect("fr txt asset");
    let fr_spans_asset = locales[1]
        .get("spans")
        .and_then(|v| v.get("asset"))
        .and_then(rune_json::Value::as_str)
        .expect("fr spans asset");
    let fr_txt_bytes = fs::read(out_dir.join("i18n/fr.txt")).expect("read fr.txt");
    let fr_spans_bytes = fs::read(out_dir.join("i18n/fr.spans")).expect("read fr.spans");
    let expected_txt_hash = super::sha256::sha256_16(&fr_txt_bytes);
    let expected_spans_hash = super::sha256::sha256_16(&fr_spans_bytes);
    assert_eq!(fr_txt_asset, format!("i18n/fr.{expected_txt_hash}.txt"));
    assert_eq!(fr_spans_asset, format!("i18n/fr.{expected_spans_hash}.spans"));

    let generated_rs = fs::read_to_string(out_dir.join("i18n.rs")).expect("read i18n.rs");
    let expected_pool = format!("const WEB_ASSET_POOL: &str = concat!(\n    {fr_txt_asset:?},\n    {fr_spans_asset:?},\n);");
    let expected_offs = format!("0, {}, {},", fr_txt_asset.len(), fr_txt_asset.len() + fr_spans_asset.len());
    assert!(generated_rs.contains(&expected_pool), "missing WEB_ASSET_POOL in i18n.rs:\n{generated_rs}");
    assert!(generated_rs.contains(&expected_offs), "missing WEB_ASSET_OFFS in i18n.rs:\n{generated_rs}");
    assert!(generated_rs.contains("static LATER_MESSAGES: [::rune_i18n::Messages; 1] = [const { ::rune_i18n::Messages::later() }; 1];"));
    assert!(generated_rs.contains(".with_split_messages(&SOURCE_MESSAGES, &LATER_MESSAGES, WEB_ASSET_POOL, &WEB_ASSET_OFFS);"));

    fs::remove_dir_all(&root).expect("cleanup");
}

#[test]
fn generate_with_icu_validation_accepts_valid_and_rejects_missing_other() {
    static NEXT_ID: AtomicU64 = AtomicU64::new(0);
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!("rune-i18n-codegen-icu-{}-{id}", std::process::id()));
    let src_dir = root.join("src");
    let layer_dir = src_dir.join("app");
    let out_dir = root.join("out");
    fs::create_dir_all(&layer_dir).expect("create layer dir");
    fs::create_dir_all(&out_dir).expect("create out dir");

    fs::write(
        src_dir.join("locales.json"),
        r#"{ "layers": ["app"], "locales": [{ "id": "en", "tag": "en", "label": "English" }] }"#,
    )
    .expect("write locales.json");
    fs::write(
        layer_dir.join("en.json"),
        r#"{
            "files": "{files, plural, one {# file} other {# files}} in {folders, plural, one {# folder} other {# folders}}",
            "profile": "{name} updated {gender, select, female {her} male {his} other {their}} profile",
            "rank": "{n, selectordinal, one {#st} two {#nd} few {#rd} other {#th}}"
        }"#,
    )
    .expect("write valid en.json");

    let opts = super::Options::new().with_icu(true);
    super::generate_with(&src_dir, &out_dir, opts).expect("valid ICU catalog succeeds");

    fs::write(
        layer_dir.join("en.json"),
        r#"{ "broken": "{n, plural, one {# item}}" }"#,
    )
    .expect("write invalid en.json");
    let err = super::generate_with(&src_dir, &out_dir, opts).expect_err("missing other must fail");
    assert!(err.to_string().contains("other"), "unexpected error: {err}");

    fs::remove_dir_all(&root).expect("cleanup");
}

#[test]
fn generate_with_pseudo_locales_en_xa_and_ar_xb() {
    static NEXT_ID: AtomicU64 = AtomicU64::new(0);
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!("rune-i18n-codegen-pseudo-{}-{id}", std::process::id()));
    let src_dir = root.join("src");
    let layer_dir = src_dir.join("app");
    let out_dir = root.join("out");
    fs::create_dir_all(&layer_dir).expect("create layer dir");
    fs::create_dir_all(&out_dir).expect("create out dir");

    fs::write(
        src_dir.join("locales.json"),
        r#"{ "layers": ["app"], "locales": [{ "id": "en", "tag": "en", "label": "English" }] }"#,
    )
    .expect("write locales.json");
    fs::write(
        layer_dir.join("en.json"),
        r#"{
            "greet": "Hello {{name}}",
            "icu": "{n, plural, one {# file} other {# files}}",
            "files.one": "1 file",
            "files.other": "{{count}} files"
        }"#,
    )
    .expect("write en.json");

    // Default `PseudoMode::DebugOnly` omits pseudo-locales outside debug profiles.
    if !super::Pseudo::new().is_active() {
        super::generate_with(&src_dir, &out_dir, super::Options::new().with_pseudo(super::Pseudo::new()))
            .expect("debug-only generate");
        let rs = fs::read_to_string(out_dir.join("i18n.rs")).expect("read i18n.rs");
        assert!(!rs.contains("\"en-XA\""));
        assert!(!rs.contains("\"ar-XB\""));
    }

    super::generate_with(
        &src_dir,
        &out_dir,
        super::Options::new()
            .with_icu(true)
            .with_pseudo(super::Pseudo::new().always()),
    )
    .expect("always pseudo generate");

    let rs = fs::read_to_string(out_dir.join("i18n.rs")).expect("read i18n.rs");
    assert!(rs.contains(r#"LocaleInfo::from_packed(concat!("en-XA", "en-XA", "Pseudo (en-XA)"), 5, 5, false)"#));
    assert!(rs.contains(r#"LocaleInfo::from_packed(concat!("ar-XB", "ar-XB", "Pseudo RTL (ar-XB)"), 5, 5, true)"#));

    let sample_xa = super::pseudo::transform_en_xa("Hello {{name}}");
    assert!(sample_xa.starts_with('[') && sample_xa.ends_with(']'));
    assert!(sample_xa.contains("{{name}}"));
    assert!(sample_xa.chars().count() > "Hello {{name}}".chars().count());

    let en_xa_txt = fs::read_to_string(out_dir.join("i18n/en-XA.txt")).expect("read en-XA.txt");
    assert!(en_xa_txt.contains("{{name}}"), "en-XA must preserve {{{{name}}}}: {en_xa_txt}");
    assert!(en_xa_txt.contains('[') && en_xa_txt.contains(']'), "en-XA must be bracketed: {en_xa_txt}");
    assert!(
        en_xa_txt.chars().count() > "Hello {{name}}".chars().count() * 2,
        "en-XA must expand text: {en_xa_txt}"
    );
    assert!(en_xa_txt.contains("{n, plural, one {# "), "en-XA must preserve ICU plural: {en_xa_txt}");

    let ar_xb_txt = fs::read_to_string(out_dir.join("i18n/ar-XB.txt")).expect("read ar-XB.txt");
    assert!(
        ar_xb_txt.contains("\u{202E}Hello \u{202C}{{name}}"),
        "ar-XB must keep {{{{name}}}} outside RLO/PDF: {ar_xb_txt:?}"
    );
    assert!(
        ar_xb_txt.contains("{n, plural, one {#\u{202E} file\u{202C}} other {#\u{202E} files\u{202C}}}"),
        "ar-XB must keep ICU syntax and `#` outside RLO/PDF: {ar_xb_txt:?}"
    );
    // `files.other` is populated in `ar-XB` so Arabic plural categories resolve to RLO/PDF text.
    assert!(
        ar_xb_txt.contains("{{count}}\u{202E} files\u{202C}"),
        "ar-XB must populate files.other: {ar_xb_txt:?}"
    );

    fs::remove_dir_all(&root).expect("cleanup");
}

#[test]
fn pseudo_debug_only_profile_gating() {
    assert!(super::pseudo::is_debug_build(Some("debug"), false));
    assert!(super::pseudo::is_debug_build(Some("debug"), true));
    assert!(!super::pseudo::is_debug_build(Some("release"), false));
    assert!(super::pseudo::is_debug_build(Some("release"), true));
    assert!(!super::pseudo::is_debug_build(None, false));
    assert!(super::pseudo::is_debug_build(None, true));
}

#[test]
fn codegen_icu_and_pseudo_preserve_quoted_plural_hash_and_u64_selectors() {
    static NEXT_ID: AtomicU64 = AtomicU64::new(0);
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!("rune-i18n-codegen-icu-q-{}-{id}", std::process::id()));
    let src_dir = root.join("src");
    let layer_dir = src_dir.join("app");
    let out_dir = root.join("out");
    fs::create_dir_all(&layer_dir).expect("create layer dir");
    fs::create_dir_all(&out_dir).expect("create out dir");

    fs::write(
        src_dir.join("locales.json"),
        r#"{ "layers": ["app"], "locales": [{ "id": "en", "tag": "en", "label": "English" }] }"#,
    )
    .expect("write locales.json");
    fs::write(
        layer_dir.join("en.json"),
        r#"{
            "nested": "{g, select, a {{n, plural, one {'#}'} other {#}} '#} other {hi}}",
            "ord": "{g, select, other {{n, selectordinal, one {'#}' ok} other {#th}}}}",
            "exact": "{n, plural, =-9223372036854775808 {min} =18446744073709551615 {max} other {#}}"
        }"#,
    )
    .expect("write valid en.json");

    let opts = super::Options::new().with_icu(true).with_pseudo(super::Pseudo::new().always());
    super::generate_with(&src_dir, &out_dir, opts).expect("valid ICU catalog succeeds");

    let top = "{n, plural, one {'#}' ok} other {#}}";
    assert_eq!(
        super::pseudo::transform_ar_xb(top),
        "{n, plural, one {'#}'\u{202E} ok\u{202C}} other {#}}"
    );
    let nested = "{g, select, a {{n, plural, one {'#}'} other {#}} '#} other {hi}}";
    assert_eq!(
        super::pseudo::transform_ar_xb(nested),
        "{g, select, a {{n, plural, one {'#}'} other {#}}\u{202E} '#\u{202C}} other {\u{202E}hi\u{202C}}}"
    );
    let xa = super::pseudo::transform_en_xa(nested);
    assert!(xa.contains("'#}'"), "en-XA must keep quoted '#}}': {xa}");
    assert!(crate::validate_icu(&xa).is_ok(), "en-XA output must remain valid ICU: {xa}");

    let fake_plural = "{g, select, other {n, plural, '#}}";
    assert_eq!(
        super::pseudo::transform_ar_xb(fake_plural),
        "{g, select, other {\u{202E}n, plural, '#\u{202C}}}"
    );
    assert!(crate::validate_icu(&super::pseudo::transform_en_xa(fake_plural)).is_ok());
    let fake_plural_braces = "{g, select, other {n, plural, '{}}'}}";
    assert_eq!(
        super::pseudo::transform_ar_xb(fake_plural_braces),
        "{g, select, other {\u{202E}n, plural, \u{202C}'{}}'}}"
    );
    let fake_select = "{n, plural, other {x, select, a {'#}}}";
    assert_eq!(
        super::pseudo::transform_ar_xb(fake_select),
        "{n, plural, other {\u{202E}x, select, a \u{202C}{'#}}}"
    );
    assert!(crate::validate_icu(&super::pseudo::transform_en_xa(fake_select)).is_ok());

    for invalid in [
        r#"{ "overflow": "{n, plural, =18446744073709551616 {x} other {#}}" }"#,
        r#"{ "unclosed": "{g, select, other {{n, plural, one {'#}}}}" }"#,
    ] {
        fs::write(layer_dir.join("en.json"), invalid).expect("write invalid en.json");
        assert!(super::generate_with(&src_dir, &out_dir, opts).is_err(), "expected error: {invalid}");
    }

    fs::remove_dir_all(&root).expect("cleanup");
}

#[test]
fn pseudo_caps_icu_nesting_at_max_depth_and_handles_deep_messages() {
    let max_depth = crate::icu::MAX_DEPTH;

    // Nesting at exactly MAX_DEPTH remains valid ICU and still transforms its innermost branch.
    let at_cap = format!(
        "{}ok{}",
        "{a, select, other {".repeat(max_depth),
        "}}".repeat(max_depth)
    );
    assert!(crate::validate_icu(&at_cap).is_ok());
    let at_cap_xa = super::pseudo::transform_en_xa(&at_cap);
    assert!(crate::validate_icu(&at_cap_xa).is_ok());
    assert!(at_cap_xa.contains("öķ"), "depth == MAX_DEPTH must still accent: {at_cap_xa}");
    let at_cap_xb = super::pseudo::transform_ar_xb(&at_cap);
    assert!(
        at_cap_xb.contains("\u{202E}ok\u{202C}"),
        "depth == MAX_DEPTH must still RLO/PDF wrap: {at_cap_xb:?}"
    );

    // One level past MAX_DEPTH falls back to verbatim copy for the deeper branch body.
    let over_cap = format!(
        "{}ok{}",
        "{a, select, other {".repeat(max_depth + 1),
        "}}".repeat(max_depth + 1)
    );
    assert!(crate::validate_icu(&over_cap).is_err());
    let over_cap_xa = super::pseudo::transform_en_xa(&over_cap);
    assert!(
        over_cap_xa.contains("{ok}"),
        "depth > MAX_DEPTH must copy verbatim in en-XA: {over_cap_xa}"
    );
    assert!(
        !over_cap_xa.contains("öķ"),
        "depth > MAX_DEPTH must not accent deeper branch: {over_cap_xa}"
    );
    assert_eq!(
        super::pseudo::transform_ar_xb(&over_cap),
        over_cap,
        "depth > MAX_DEPTH must copy verbatim in ar-XB"
    );

    // Deeply nested select/plural/selectordinal messages must not overflow the stack,
    // including via `generate_with` when `options.icu` is left at its default (`false`).
    let deep_select = format!(
        "{}x{}",
        "{a,select,other{".repeat(50_000),
        "}}".repeat(50_000)
    );
    let deep_plural = format!(
        "{}#x{}",
        "{n,plural,other{".repeat(5_000),
        "}}".repeat(5_000)
    );
    let deep_ordinal = format!(
        "{}#x{}",
        "{r,selectordinal,other{".repeat(5_000),
        "}}".repeat(5_000)
    );

    let plural_xa = super::pseudo::transform_en_xa(&deep_plural);
    assert!(plural_xa.starts_with('[') && plural_xa.ends_with(']'));
    assert!(plural_xa.contains("{#x}"));
    assert_eq!(super::pseudo::transform_ar_xb(&deep_plural), deep_plural);

    let ordinal_xa = super::pseudo::transform_en_xa(&deep_ordinal);
    assert!(ordinal_xa.starts_with('[') && ordinal_xa.ends_with(']'));
    assert!(ordinal_xa.contains("{#x}"));
    assert_eq!(super::pseudo::transform_ar_xb(&deep_ordinal), deep_ordinal);

    static NEXT_ID: AtomicU64 = AtomicU64::new(0);
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!(
        "rune-i18n-codegen-pseudo-depth-{}-{id}",
        std::process::id()
    ));
    let src_dir = root.join("src");
    let layer_dir = src_dir.join("base");
    let out_dir = root.join("out");
    fs::create_dir_all(&layer_dir).expect("create layer dir");
    fs::create_dir_all(&out_dir).expect("create out dir");

    fs::write(
        src_dir.join("locales.json"),
        r#"{"layers":["base"],"locales":[{"id":"en","tag":"en","label":"English"}]}"#,
    )
    .expect("write locales.json");
    fs::write(
        layer_dir.join("en.json"),
        format!(r#"{{"k":"{deep_select}"}}"#),
    )
    .expect("write en.json");

    super::generate_with(
        &src_dir,
        &out_dir,
        super::Options::new().with_pseudo(super::Pseudo::new().always()),
    )
    .expect("deep pseudo codegen must not overflow stack");

    let en_xa_txt = fs::read_to_string(out_dir.join("i18n/en-XA.txt")).expect("read en-XA.txt");
    assert!(en_xa_txt.starts_with('[') && en_xa_txt.ends_with(']'));
    assert!(en_xa_txt.contains("{x}"));
    let ar_xb_txt = fs::read_to_string(out_dir.join("i18n/ar-XB.txt")).expect("read ar-XB.txt");
    assert_eq!(ar_xb_txt, deep_select);

    fs::remove_dir_all(&root).expect("cleanup");
}