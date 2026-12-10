//! Build-time generation of a [`crate::Catalog`] from JSON (feature `codegen`).
//!
//! The folder holds `locales.json` and one subfolder per layer:
//!
//! ```json
//! { "layers": ["upstream", "app"],
//!   "locales": [{ "id": "en", "tag": "en", "label": "English" },
//!               { "id": "ar", "tag": "ar", "label": "العربية", "rtl": true }] }
//! ```
//!
//! `<layer>/<id>.json` is a flat object of key to message; a later layer's message replaces an
//! earlier one's, and a missing file is a locale with no messages in that layer. The first locale
//! is the source: its keys are the catalog's keys. A base whose source has `base.one` and
//! `base.other` is a plural, and every locale's `base.<category>` messages join the catalog.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::Path;
use std::{fs, io};

use serde_json::Value;

use crate::PluralCategory;

/// Reads the catalogs in `dir` and writes `i18n.rs` to `out_dir`, with each locale's text blob
/// and span table beside it in `out_dir/i18n/`. Include the result with
/// `include!(concat!(env!("OUT_DIR"), "/i18n.rs"))`; it defines `KEYS`, `PLURALS` and `CATALOG`.
/// Prints `cargo:rerun-if-changed` for `dir`, so a new or edited catalog rebuilds.
///
/// A web build keeps the source locale's messages in its module and loads the one a page shows
/// at run time (`Catalog::load_json`), as [`generate_later`] does for any target.
pub fn generate(dir: &Path, out_dir: &Path) -> io::Result<()> {
    let arch = std::env::var_os("CARGO_CFG_TARGET_ARCH");
    let os = std::env::var_os("CARGO_CFG_TARGET_OS");
    write(dir, out_dir, is_browser_target(arch.as_deref(), os.as_deref()))
}

/// Returns `true` only for browser WebAssembly (`wasm32-unknown-unknown`), excluding WASI and
/// other non-browser `wasm32` targets.
fn is_browser_target(arch: Option<&std::ffi::OsStr>, os: Option<&std::ffi::OsStr>) -> bool {
    arch.is_some_and(|a| a == "wasm32") && os.is_some_and(|o| o == "unknown")
}

/// As [`generate`], with only the source locale's messages in the program: every other locale
/// comes at run time, from its blob in `out_dir/i18n/` (`<id>.txt` and `<id>.spans`, which the
/// app ships as files: `Catalog::load_blob`) or from JSON (`Catalog::load_json`). For an app
/// whose exe should not carry every language.
pub fn generate_later(dir: &Path, out_dir: &Path) -> io::Result<()> {
    write(dir, out_dir, true)
}

fn write(dir: &Path, out_dir: &Path, later: bool) -> io::Result<()> {
    println!("cargo:rerun-if-changed={}", dir.display());
    let manifest = read_json(&dir.join("locales.json"))?;
    let layers: Vec<&str> = manifest["layers"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
    let locales = locales(&manifest)?;

    let messages: Vec<BTreeMap<String, String>> = locales
        .iter()
        .map(|locale| {
            let mut merged = BTreeMap::new();
            for layer in &layers {
                let path = dir.join(layer).join([locale.id.as_str(), ".json"].concat());
                let value = match read_json(&path) {
                    Ok(value) => value,
                    Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                    Err(e) => return Err(e),
                };
                let Value::Object(map) = value else {
                    return Err(invalid(format!("{} is not a JSON object", path.display())));
                };
                merged.extend(map.into_iter().filter_map(|(key, value)| match value {
                    Value::String(text) => Some((key, text)),
                    _ => None,
                }));
            }
            Ok(merged)
        })
        .collect::<io::Result<_>>()?;

    let source = &messages[0];
    let mut one_key = String::new();
    let mut plurals: Vec<&str> = source
        .keys()
        .filter_map(|key| key.strip_suffix(".other"))
        .filter(|base| {
            one_key.clear();
            one_key.push_str(*base);
            one_key.push_str(".one");
            source.contains_key(one_key.as_str())
        })
        .collect();
    plurals.sort_unstable();
    let mut keys: BTreeSet<&str> = source.keys().map(String::as_str).collect();
    for locale in &messages {
        keys.extend(locale.keys().map(String::as_str).filter(|key| {
            key.rsplit_once('.').is_some_and(|(base, category)| {
                plurals.binary_search(&base).is_ok() && PluralCategory::ALL.iter().any(|c| c.suffix() == category)
            })
        }));
    }
    let keys: Vec<&str> = keys.into_iter().collect();

    let parents = crate::catalog::fallback_parents(locales.iter().map(|locale| locale.tag.as_str()));
    let blobs = out_dir.join("i18n");
    fs::create_dir_all(&blobs)?;
    for (index, (locale, map)) in locales.iter().zip(&messages).enumerate() {
        // A right-to-left locale's missing message is isolated with LRI/PDI only when the
        // resolved ancestor in its BCP 47 parent chain is left-to-right, so an untranslated
        // English sentence keeps its words and full stop in order while RTL parents (e.g. `ar`
        // for `ar-EG`) inherit cleanly without wrapping.
        let own = |key: &str| map.get(key).map(String::as_str);
        let (text, spans) = crate::catalog::blob(&keys, own, |key| {
            if !locale.rtl {
                return None;
            }
            crate::catalog::resolve_rtl_fallback(
                key,
                &plurals,
                &own,
                crate::catalog::FallbackChain::new(&parents, index).skip(1),
                |anc| locales[anc].rtl,
                |anc, k| messages[anc].get(k).map(String::as_str),
            )
        });
        fs::write(blobs.join([locale.id.as_str(), ".txt"].concat()), text)?;
        fs::write(blobs.join([locale.id.as_str(), ".spans"].concat()), spans)?;
    }
    fs::write(out_dir.join("i18n.rs"), source_file(&keys, &plurals, &locales, later))
}

struct Locale {
    id: String,
    tag: String,
    label: String,
    rtl: bool,
}

fn locales(manifest: &Value) -> io::Result<Vec<Locale>> {
    let list = manifest["locales"].as_array().filter(|list| !list.is_empty());
    let list = list.ok_or_else(|| invalid("locales.json lists no locales".into()))?;
    list.iter()
        .map(|entry| {
            let field = |name: &str| entry[name].as_str().map(str::to_owned);
            let id = field("id").filter(|id| id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'));
            let id = id.ok_or_else(|| invalid(format!("locale entry {entry} needs an id of letters, digits, - or _")))?;
            Ok(Locale {
                tag: field("tag").unwrap_or_else(|| id.clone()),
                label: field("label").unwrap_or_else(|| id.clone()),
                rtl: entry["rtl"].as_bool().unwrap_or(false),
                id,
            })
        })
        .collect()
}

fn source_file(keys: &[&str], plurals: &[&str], locales: &[Locale], later: bool) -> String {
    let mut out = String::with_capacity(512 + keys.len() * 32 + plurals.len() * 64 + locales.len() * 192);
    out.push_str("// Generated by rune_i18n::codegen. Do not edit.\n\npub const KEYS: &[&str] = &[\n");
    for key in keys {
        writeln!(out, "    {key:?},").expect("writing to String is infallible");
    }
    out.push_str("];\n\npub const PLURALS: &[&str] = &[\n");
    for base in plurals {
        writeln!(out, "    {base:?},").expect("writing to String is infallible");
    }
    writeln!(out, "];\n\nstatic PLURAL_FORMS: [[u32; 6]; {}] = [", plurals.len())
        .expect("writing to String is infallible");
    let mut key_buf = String::new();
    for base in plurals {
        let forms = PluralCategory::ALL.map(|category| {
            key_buf.clear();
            key_buf.push_str(base);
            key_buf.push('.');
            key_buf.push_str(category.suffix());
            keys.binary_search(&key_buf.as_str()).map_or(u32::MAX, |index| index as u32)
        });
        writeln!(out, "    {forms:?},").expect("writing to String is infallible");
    }
    writeln!(out, "];\n\nstatic LOCALES: [::rune_i18n::LocaleInfo; {}] = [", locales.len())
        .expect("writing to String is infallible");
    for locale in locales {
        writeln!(
            out,
            "    ::rune_i18n::LocaleInfo::new({:?}, {:?}, {:?}, {}),",
            locale.id, locale.tag, locale.label, locale.rtl
        )
        .expect("writing to String is infallible");
    }
    writeln!(out, "];\n\nstatic MESSAGES: [::rune_i18n::Messages; {}] = [", locales.len())
        .expect("writing to String is infallible");
    for (i, locale) in locales.iter().enumerate() {
        if later && i > 0 {
            out.push_str("    ::rune_i18n::Messages::later(),\n");
            continue;
        }
        writeln!(
            out,
            "    ::rune_i18n::Messages::new(include_str!(concat!(env!(\"OUT_DIR\"), \"/i18n/{0}.txt\")), \
             include_bytes!(concat!(env!(\"OUT_DIR\"), \"/i18n/{0}.spans\"))),",
            locale.id
        )
        .expect("writing to String is infallible");
    }
    out.push_str(
        "];\n\npub static CATALOG: ::rune_i18n::Catalog = \
         ::rune_i18n::Catalog::new(KEYS, PLURALS, &PLURAL_FORMS, &LOCALES, &MESSAGES);\n",
    );
    out
}

fn read_json(path: &Path) -> io::Result<Value> {
    let text = fs::read_to_string(path).map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", path.display())))?;
    serde_json::from_str(&text).map_err(|e| invalid(format!("{}: {e}", path.display())))
}

#[cold]
#[inline(never)]
fn invalid(message: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

#[cfg(test)]
mod tests {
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
}
