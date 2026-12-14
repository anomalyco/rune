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
    write(
        dir,
        out_dir,
        is_browser_target(arch.as_deref(), os.as_deref()),
    )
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
    let layers: Vec<&str> = manifest["layers"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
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
                plurals.binary_search(&base).is_ok()
                    && PluralCategory::ALL.iter().any(|c| c.suffix() == category)
            })
        }));
    }
    let keys: Vec<&str> = keys.into_iter().collect();

    let parents =
        crate::catalog::fallback_parents(locales.iter().map(|locale| locale.tag.as_str()));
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
    fs::write(
        out_dir.join("i18n.rs"),
        source_file(&keys, &plurals, &locales, later),
    )
}

struct Locale {
    id: String,
    tag: String,
    label: String,
    rtl: bool,
}

fn locales(manifest: &Value) -> io::Result<Vec<Locale>> {
    let list = manifest["locales"]
        .as_array()
        .filter(|list| !list.is_empty());
    let list = list.ok_or_else(|| invalid("locales.json lists no locales".into()))?;
    list.iter()
        .map(|entry| {
            let field = |name: &str| entry[name].as_str().map(str::to_owned);
            let id = field("id").filter(|id| {
                id.chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
            });
            let id = id.ok_or_else(|| {
                invalid(format!(
                    "locale entry {entry} needs an id of letters, digits, - or _"
                ))
            })?;
            Ok(Locale {
                tag: field("tag").unwrap_or_else(|| id.clone()),
                label: field("label").unwrap_or_else(|| id.clone()),
                rtl: entry["rtl"].as_bool().unwrap_or(false),
                id,
            })
        })
        .collect()
}

/// Writes to a `String` can't fail, so each `write!` ends in `.ok()` instead of an `expect` that
/// would keep a panic path for an error that never comes.
fn source_file(keys: &[&str], plurals: &[&str], locales: &[Locale], later: bool) -> String {
    let mut out =
        String::with_capacity(512 + keys.len() * 32 + plurals.len() * 64 + locales.len() * 192);
    out.push_str(
        "// Generated by rune_i18n::codegen. Do not edit.\n\npub const KEYS: &[&str] = &[\n",
    );
    for key in keys {
        writeln!(out, "    {key:?},").ok();
    }
    out.push_str("];\n\npub const PLURALS: &[&str] = &[\n");
    for base in plurals {
        writeln!(out, "    {base:?},").ok();
    }
    writeln!(
        out,
        "];\n\nstatic PLURAL_FORMS: [[u32; 6]; {}] = [",
        plurals.len()
    )
    .ok();
    let mut key_buf = String::new();
    for base in plurals {
        let forms = PluralCategory::ALL.map(|category| {
            key_buf.clear();
            key_buf.push_str(base);
            key_buf.push('.');
            key_buf.push_str(category.suffix());
            keys.binary_search(&key_buf.as_str())
                .map_or(u32::MAX, |index| index as u32)
        });
        writeln!(out, "    {forms:?},").ok();
    }
    writeln!(
        out,
        "];\n\nstatic LOCALES: [::rune_i18n::LocaleInfo; {}] = [",
        locales.len()
    )
    .ok();
    for locale in locales {
        writeln!(
            out,
            "    ::rune_i18n::LocaleInfo::new({:?}, {:?}, {:?}, {}),",
            locale.id, locale.tag, locale.label, locale.rtl
        )
        .ok();
    }
    writeln!(
        out,
        "];\n\nstatic MESSAGES: [::rune_i18n::Messages; {}] = [",
        locales.len()
    )
    .ok();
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
        .ok();
    }
    out.push_str(
        "];\n\npub static CATALOG: ::rune_i18n::Catalog = \
         ::rune_i18n::Catalog::new(KEYS, PLURALS, &PLURAL_FORMS, &LOCALES, &MESSAGES);\n",
    );
    out
}

fn read_json(path: &Path) -> io::Result<Value> {
    let text = fs::read_to_string(path)
        .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", path.display())))?;
    serde_json::from_str(&text).map_err(|e| invalid(format!("{}: {e}", path.display())))
}

#[cold]
#[inline(never)]
fn invalid(message: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

#[cfg(all(test, feature = "runtime"))]
#[path = "codegen_tests.rs"]
mod tests;
