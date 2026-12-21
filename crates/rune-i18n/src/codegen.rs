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

#![forbid(unsafe_code)]

mod pseudo;
mod sha256;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::Path;
use std::{fs, io};

use rune_json::{JsonWriter, Value};

use crate::PluralCategory;
pub use pseudo::{Pseudo, PseudoMode};

/// Build-time options for [`generate_with`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Options {
    /// Keep only the source locale embedded while loading other locales at run time. `None`
    /// auto-detects browser `wasm32-unknown-unknown` (matching [`generate`]).
    pub later: Option<bool>,
    /// Validate every catalog message as ICU MessageFormat at build time.
    pub icu: bool,
    /// Derive pseudo-locales (`en-XA`, `ar-XB`) from the source locale at build time.
    pub pseudo: Option<Pseudo>,
}

impl Options {
    /// Default options matching [`generate`]: browser-only lazy loading, no ICU validation, and no
    /// derived pseudo-locales.
    pub const fn new() -> Self {
        Self {
            later: None,
            icu: false,
            pseudo: None,
        }
    }

    /// Explicitly overrides whether non-source locales are emitted as lazy runtime blobs.
    pub const fn with_later(mut self, later: bool) -> Self {
        self.later = Some(later);
        self
    }

    /// Enables or disables build-time ICU MessageFormat validation for all catalog messages.
    pub const fn with_icu(mut self, icu: bool) -> Self {
        self.icu = icu;
        self
    }

    /// Configures build-time derived pseudo-locales (`en-XA`, `ar-XB`).
    pub const fn with_pseudo(mut self, pseudo: Pseudo) -> Self {
        self.pseudo = Some(pseudo);
        self
    }
}

/// Reads the catalogs in `dir` and writes `i18n.rs` to `out_dir`, with each locale's text blob,
/// span table, and `manifest.json` beside it in `out_dir/i18n/`. Include the result with
/// `include!(concat!(env!("OUT_DIR"), "/i18n.rs"))`; it defines `KEYS`, `PLURALS` and `CATALOG`.
/// Prints `cargo:rerun-if-changed` for `dir`, `locales.json`, each existing layer directory, and
/// each existing locale file read, so a new or edited catalog rebuilds.
///
/// A web build keeps the source locale's messages in its module and loads the one a page shows
/// at run time (`Messages::later_web` / `LocaleLoader` / `Catalog::load_json`), as
/// [`generate_later`] does for any target.
pub fn generate(dir: &Path, out_dir: &Path) -> io::Result<()> {
    generate_with(dir, out_dir, Options::default())
}

/// Returns `true` only for browser WebAssembly (`wasm32-unknown-unknown`), excluding WASI and
/// other non-browser `wasm32` targets.
fn is_browser_target(arch: Option<&std::ffi::OsStr>, os: Option<&std::ffi::OsStr>) -> bool {
    arch.is_some_and(|a| a == "wasm32") && os.is_some_and(|o| o == "unknown")
}

/// As [`generate`], with only the source locale's messages in the program: every other locale
/// comes at run time, from its blob in `out_dir/i18n/` (`<id>.txt` and `<id>.spans`, or hashed
/// web assets listed in `out_dir/i18n/manifest.json`) or from JSON (`Catalog::load_json`). For an
/// app whose exe should not carry every language.
pub fn generate_later(dir: &Path, out_dir: &Path) -> io::Result<()> {
    generate_with(dir, out_dir, Options::new().with_later(true))
}

/// As [`generate`], configured by [`Options`] (lazy runtime blobs, build-time ICU MessageFormat
/// validation, and derived `en-XA` / `ar-XB` pseudo-locales).
pub fn generate_with(dir: &Path, out_dir: &Path, options: Options) -> io::Result<()> {
    let later = options.later.unwrap_or_else(|| {
        let arch = std::env::var_os("CARGO_CFG_TARGET_ARCH");
        let os = std::env::var_os("CARGO_CFG_TARGET_OS");
        is_browser_target(arch.as_deref(), os.as_deref())
    });
    write(dir, out_dir, later, options)
}

fn write(dir: &Path, out_dir: &Path, later: bool, options: Options) -> io::Result<()> {
    println!("cargo:rerun-if-changed={}", dir.display());
    let manifest_path = dir.join("locales.json");
    let manifest = read_json(&manifest_path)?;
    let layers: Vec<&str> = manifest
        .get("layers")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let mut locales = locales(&manifest)?;

    // Cargo checks directory mtimes non-recursively, so also watch `locales.json`, each existing
    // layer directory (to catch newly added locale files), and each existing `<id>.json` read.
    let mut watched = BTreeSet::from([manifest_path]);
    for layer in &layers {
        let layer_dir = dir.join(layer);
        if layer_dir != dir && layer_dir.is_dir() {
            watched.insert(layer_dir);
        }
    }

    let mut messages: Vec<BTreeMap<String, String>> = locales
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
                let Some(entries) = value.as_object() else {
                    return Err(invalid(format!("{} is not a JSON object", path.display())));
                };
                watched.insert(path);
                // Last duplicate key within a single file wins (including non-string overrides),
                // while non-string values in a later layer leave an earlier layer's message intact.
                let mut file_map: BTreeMap<&str, Option<&str>> = BTreeMap::new();
                for (key, value) in entries {
                    file_map.insert(key.as_str(), value.as_str());
                }
                merged.extend(
                    file_map
                        .into_iter()
                        .filter_map(|(k, v)| v.map(|t| (k.to_owned(), t.to_owned()))),
                );
            }
            Ok(merged)
        })
        .collect::<io::Result<_>>()?;

    for path in watched {
        println!("cargo:rerun-if-changed={}", path.display());
    }

    if options.icu {
        for (locale, map) in locales.iter().zip(&messages) {
            for (key, text) in map {
                if let Err(err) = crate::icu::validate_icu(text) {
                    return Err(invalid(format!("{}.{key}: {err}", locale.id)));
                }
            }
        }
    }

    let plural_owned: Vec<String> = {
        let source = &messages[0];
        let mut one_key = String::new();
        let mut bases: Vec<String> = source
            .keys()
            .filter_map(|key| key.strip_suffix(".other"))
            .filter(|base| {
                one_key.clear();
                one_key.push_str(*base);
                one_key.push_str(".one");
                source.contains_key(one_key.as_str())
            })
            .map(str::to_owned)
            .collect();
        bases.sort_unstable();
        bases
    };
    let plurals: Vec<&str> = plural_owned.iter().map(String::as_str).collect();

    if let Some(pseudo) = options.pseudo
        && pseudo.is_active()
    {
        if pseudo.en_xa
            && !locales
                .iter()
                .any(|l| l.id.eq_ignore_ascii_case("en-XA") || l.tag.eq_ignore_ascii_case("en-XA"))
        {
            let derived = pseudo::derive_en_xa(&messages[0]);
            locales.push(Locale {
                id: "en-XA".to_owned(),
                tag: "en-XA".to_owned(),
                label: "Pseudo (en-XA)".to_owned(),
                rtl: false,
            });
            messages.push(derived);
        }
        if pseudo.ar_xb
            && !locales
                .iter()
                .any(|l| l.id.eq_ignore_ascii_case("ar-XB") || l.tag.eq_ignore_ascii_case("ar-XB"))
        {
            let derived = pseudo::derive_ar_xb(&messages[0], &plurals);
            locales.push(Locale {
                id: "ar-XB".to_owned(),
                tag: "ar-XB".to_owned(),
                label: "Pseudo RTL (ar-XB)".to_owned(),
                rtl: true,
            });
            messages.push(derived);
        }
    }

    let mut keys: BTreeSet<&str> = messages[0].keys().map(String::as_str).collect();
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

    let mut all_text = String::new();
    let mut all_spans: Vec<u8> = Vec::new();
    let mut text_offs: Vec<u32> = Vec::new();
    let mut spans_offs: Vec<u32> = Vec::new();
    if !later {
        text_offs.reserve(locales.len() + 1);
        spans_offs.reserve(locales.len() + 1);
        text_offs.push(0);
        spans_offs.push(0);
    }

    let mut assets: Vec<LocaleAssets> = Vec::with_capacity(locales.len());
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
        let txt_file = [locale.id.as_str(), ".txt"].concat();
        let spans_file = [locale.id.as_str(), ".spans"].concat();
        let txt_hash = sha256::sha256_16(text.as_bytes());
        let spans_hash = sha256::sha256_16(&spans);
        write_if_changed(&blobs.join(&txt_file), text.as_bytes())?;
        write_if_changed(&blobs.join(&spans_file), &spans)?;
        if !later {
            all_text.push_str(&text);
            all_spans.extend_from_slice(&spans);
            text_offs.push(u32_len(all_text.len(), "embedded i18n text")?);
            spans_offs.push(u32_len(all_spans.len(), "embedded i18n spans")?);
        }
        assets.push(LocaleAssets {
            txt_asset: format!("i18n/{}.{txt_hash}.txt", locale.id),
            spans_asset: format!("i18n/{}.{spans_hash}.spans", locale.id),
            txt_file,
            spans_file,
            txt_hash,
            spans_hash,
        });
    }

    let embedded = if later {
        None
    } else {
        write_if_changed(&out_dir.join("i18n-all.txt"), all_text.as_bytes())?;
        write_if_changed(&out_dir.join("i18n-all.spans"), &all_spans)?;
        Some(EmbeddedOffsets {
            text: text_offs,
            spans: spans_offs,
        })
    };

    write_manifest(&blobs.join("manifest.json"), &locales, &assets, later)?;
    let generated = source_file(&keys, &plurals, &locales, &assets, embedded.as_ref())?;
    write_if_changed(&out_dir.join("i18n.rs"), generated.as_bytes())
}

struct Locale {
    id: String,
    tag: String,
    label: String,
    rtl: bool,
}

struct LocaleAssets {
    txt_file: String,
    txt_asset: String,
    txt_hash: String,
    spans_file: String,
    spans_asset: String,
    spans_hash: String,
}

struct EmbeddedOffsets {
    text: Vec<u32>,
    spans: Vec<u32>,
}

fn u32_len(len: usize, label: &str) -> io::Result<u32> {
    u32::try_from(len).map_err(|_| invalid(format!("{label} exceeds u32::MAX bytes")))
}

fn write_asset_entry(
    writer: &mut JsonWriter<'_, String>,
    key: &str,
    asset: &str,
    file: &str,
    sha256_16: &str,
) -> Result<(), rune_json::JsonError> {
    writer.key(key)?;
    writer.begin_object()?;
    writer.field_str("asset", asset)?;
    writer.field_str("file", file)?;
    writer.field_str("sha256_16", sha256_16)?;
    writer.end_object()
}

fn write_manifest(
    path: &Path,
    locales: &[Locale],
    assets: &[LocaleAssets],
    later: bool,
) -> io::Result<()> {
    let mut rendered = String::new();
    let write_res = (|| -> Result<(), rune_json::JsonError> {
        let mut writer = JsonWriter::pretty(&mut rendered);
        writer.begin_object()?;
        writer.field_bool("later", later)?;
        writer.key("locales")?;
        writer.begin_array()?;
        for (i, (locale, asset)) in locales.iter().zip(assets).enumerate() {
            writer.begin_object()?;
            writer.field_bool("embedded", !(later && i > 0))?;
            writer.field_str("id", &locale.id)?;
            write_asset_entry(
                &mut writer,
                "spans",
                &asset.spans_asset,
                &asset.spans_file,
                &asset.spans_hash,
            )?;
            writer.field_str("tag", &locale.tag)?;
            write_asset_entry(
                &mut writer,
                "txt",
                &asset.txt_asset,
                &asset.txt_file,
                &asset.txt_hash,
            )?;
            writer.end_object()?;
        }
        writer.end_array()?;
        writer.field_i64("version", 1)?;
        writer.end_object()?;
        writer.finish()
    })();
    write_res.map_err(|e| invalid(e.to_string()))?;
    rendered.push('\n');
    write_if_changed(path, rendered.as_bytes())
}

fn locales(manifest: &Value) -> io::Result<Vec<Locale>> {
    let list = manifest
        .get("locales")
        .and_then(Value::as_array)
        .filter(|list| !list.is_empty());
    let list = list.ok_or_else(|| invalid("locales.json lists no locales".into()))?;
    list.iter()
        .map(|entry| {
            let field = |name: &str| entry.get(name).and_then(Value::as_str).map(str::to_owned);
            let id = field("id").filter(|id| {
                id.chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
            });
            let id = id.ok_or_else(|| {
                let shown = rune_json::to_string(entry).unwrap_or_else(|_| format!("{entry:?}"));
                invalid(format!(
                    "locale entry {shown} needs an id of letters, digits, - or _"
                ))
            })?;
            Ok(Locale {
                tag: field("tag").unwrap_or_else(|| id.clone()),
                label: field("label").unwrap_or_else(|| id.clone()),
                rtl: entry.get("rtl").and_then(Value::as_bool).unwrap_or(false),
                id,
            })
        })
        .collect()
}

/// Writes to a `String` can't fail, so each `write!` ends in `.ok()` instead of an `expect` that
/// would keep a panic path for an error that never comes.
fn source_file(
    keys: &[&str],
    plurals: &[&str],
    locales: &[Locale],
    assets: &[LocaleAssets],
    embedded: Option<&EmbeddedOffsets>,
) -> io::Result<String> {
    let key_count = u32::try_from(keys.len())
        .map_err(|_| invalid("catalog contains more than u32::MAX keys".into()))?;
    let (checkpoints, packed_data) = crate::packed_keys::encode(keys)
        .ok_or_else(|| invalid("packed i18n keys exceed u32::MAX bytes".into()))?;
    let mut out = String::with_capacity(
        512 + keys.len() * 32
            + checkpoints.len() * 8
            + packed_data.len() * 2
            + plurals.len() * 96
            + locales.len() * 224,
    );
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
    out.push_str("];\n\n");
    write_str_pool(
        &mut out,
        "PLURAL_POOL",
        "PLURAL_OFFS",
        plurals.iter().copied(),
        "packed i18n plurals",
    )?;
    writeln!(
        out,
        "\nstatic PLURAL_FORMS: [[u32; 6]; {}] = [",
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
        let id_len = u32_len(locale.id.len(), "locale id")?;
        let tag_len = u32_len(locale.tag.len(), "locale tag")?;
        writeln!(
            out,
            "    ::rune_i18n::LocaleInfo::from_packed(concat!({:?}, {:?}, {:?}), {}, {}, {}),",
            locale.id, locale.tag, locale.label, id_len, tag_len, locale.rtl
        )
        .ok();
    }
    out.push_str("];\n\n");
    if let Some(offsets) = embedded {
        writeln!(
            out,
            "static MESSAGES: [::rune_i18n::Messages; {}] = [const {{ ::rune_i18n::Messages::later() }}; {}];\n",
            locales.len(),
            locales.len()
        )
        .ok();
        write_static_u32_array(&mut out, "MESSAGE_TEXT_OFFS", &offsets.text);
        out.push('\n');
        write_static_u32_array(&mut out, "MESSAGE_SPANS_OFFS", &offsets.spans);
    } else {
        writeln!(
            out,
            "static SOURCE_MESSAGES: ::rune_i18n::Messages = ::rune_i18n::Messages::new(\
             include_str!(concat!(env!(\"OUT_DIR\"), \"/i18n/{0}.txt\")), \
             include_bytes!(concat!(env!(\"OUT_DIR\"), \"/i18n/{0}.spans\")));\n",
            locales[0].id
        )
        .ok();
        let rest_len = locales.len() - 1;
        writeln!(
            out,
            "static LATER_MESSAGES: [::rune_i18n::Messages; {rest_len}] = [const {{ ::rune_i18n::Messages::later() }}; {rest_len}];\n"
        )
        .ok();
        let web_items = assets
            .iter()
            .skip(1)
            .flat_map(|asset| [asset.txt_asset.as_str(), asset.spans_asset.as_str()]);
        write_str_pool(
            &mut out,
            "WEB_ASSET_POOL",
            "WEB_ASSET_OFFS",
            web_items,
            "packed i18n web assets",
        )?;
    }
    out.push_str(
        "\nstatic PACKED_KEYS: ::rune_i18n::PackedKeys = ::rune_i18n::PackedKeys::new(\n    ",
    );
    write_u32_slice(&mut out, &checkpoints);
    out.push_str(",\n    b\"");
    write_escaped_bytes(&mut out, &packed_data);
    writeln!(out, "\",\n    {key_count},\n);").ok();
    if embedded.is_some() {
        out.push_str(
            "\npub static CATALOG: ::rune_i18n::Catalog = \
             ::rune_i18n::Catalog::new_packed(PACKED_KEYS, &[], &PLURAL_FORMS, &LOCALES, &[])\
             .with_packed_plurals(PLURAL_POOL, &PLURAL_OFFS)\
             .with_embedded_messages(\
             include_str!(concat!(env!(\"OUT_DIR\"), \"/i18n-all.txt\")), \
             &MESSAGE_TEXT_OFFS, \
             include_bytes!(concat!(env!(\"OUT_DIR\"), \"/i18n-all.spans\")), \
             &MESSAGE_SPANS_OFFS, \
             &MESSAGES);\n",
        );
    } else {
        out.push_str(
            "\npub static CATALOG: ::rune_i18n::Catalog = \
             ::rune_i18n::Catalog::new_packed(PACKED_KEYS, &[], &PLURAL_FORMS, &LOCALES, &[])\
             .with_packed_plurals(PLURAL_POOL, &PLURAL_OFFS)\
             .with_split_messages(&SOURCE_MESSAGES, &LATER_MESSAGES, WEB_ASSET_POOL, &WEB_ASSET_OFFS);\n",
        );
    }
    Ok(out)
}

fn write_str_pool<'a>(
    out: &mut String,
    pool_name: &str,
    offs_name: &str,
    items: impl IntoIterator<Item = &'a str>,
    label: &str,
) -> io::Result<()> {
    let mut offs: Vec<u32> = vec![0];
    let mut cursor = 0usize;
    let mut empty = true;
    for item in items {
        if empty {
            writeln!(out, "const {pool_name}: &str = concat!(").ok();
            empty = false;
        }
        writeln!(out, "    {item:?},").ok();
        cursor = cursor
            .checked_add(item.len())
            .ok_or_else(|| invalid(format!("{label} exceeds u32::MAX bytes")))?;
        offs.push(u32_len(cursor, label)?);
    }
    if empty {
        writeln!(out, "const {pool_name}: &str = \"\";").ok();
    } else {
        out.push_str(");\n");
    }
    out.push('\n');
    write_static_u32_array(out, offs_name, &offs);
    Ok(())
}

fn write_static_u32_array(out: &mut String, name: &str, values: &[u32]) {
    write!(out, "static {name}: [u32; {}] = ", values.len()).ok();
    write_u32_array(out, values);
    out.push_str(";\n");
}

fn write_u32_slice(out: &mut String, values: &[u32]) {
    out.push('&');
    write_u32_array(out, values);
}

fn write_u32_array(out: &mut String, values: &[u32]) {
    if values.is_empty() {
        out.push_str("[]");
        return;
    }
    out.push_str("[\n");
    for chunk in values.chunks(16) {
        out.push_str("        ");
        for (idx, value) in chunk.iter().enumerate() {
            if idx > 0 {
                out.push(' ');
            }
            write!(out, "{value},").ok();
        }
        out.push('\n');
    }
    out.push_str("    ]");
}

fn write_escaped_bytes(out: &mut String, bytes: &[u8]) {
    let mut col = 0usize;
    for &byte in bytes {
        if col >= 96 {
            out.push_str("\\\n        ");
            col = 0;
        }
        match byte {
            b'\\' => {
                out.push_str("\\\\");
                col += 2;
            }
            b'"' => {
                out.push_str("\\\"");
                col += 2;
            }
            b if b.is_ascii_graphic() => {
                out.push(b as char);
                col += 1;
            }
            _ => {
                write!(out, "\\x{byte:02x}").ok();
                col += 4;
            }
        }
    }
}

fn read_json(path: &Path) -> io::Result<Value> {
    let text = fs::read_to_string(path)
        .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", path.display())))?;
    rune_json::parse_owned(&text).map_err(|e| invalid(format!("{}: {e}", path.display())))
}

fn write_if_changed(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if fs::read(path).ok().as_deref() != Some(bytes) {
        fs::write(path, bytes)?;
    }
    Ok(())
}

#[cold]
#[inline(never)]
fn invalid(message: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

#[cfg(all(test, feature = "runtime"))]
#[path = "codegen_tests.rs"]
mod tests;