//! Android: system font files found through `/system/etc/font_fallback.xml` (Android 15+) and
//! `/system/etc/fonts.xml` (Android 5+), parsed once lazily with a pure-`std` XML reader so no
//! font folder is walked and no extra XML dependency is required. Respects
//! `RUNE_SYSTEM_FONTS=off` / `set_system_fonts(false)`.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use crate::fonts::aliases::{to_lowercase_owned, with_lowercase};

mod select;
mod xml;

use xml::parse_familyset;

use super::installed::{RawFamily, push_weight_range, reader_sfnt_meta};

const SYSTEM_CONFIG_PATHS: [&str; 2] = ["/system/etc/font_fallback.xml", "/system/etc/fonts.xml"];
const SYSTEM_FONT_DIRS: [&str; 3] = ["/system/fonts", "/product/fonts", "/system_ext/fonts"];
const MAX_XML_BYTES: u64 = 4 * 1024 * 1024;

static CONFIG: OnceLock<FontConfig> = OnceLock::new();

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum FamilyVariant {
    #[default]
    Default = 0,
    Compact = 1,
    Elegant = 2,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct XmlFont {
    pub(super) path: PathBuf,
    pub(super) file_name: Box<str>,
    pub(super) base_stem: Box<str>,
    pub(super) weight: u16,
    pub(super) italic: bool,
    pub(super) index: u32,
    pub(super) fallback_for: Option<Box<str>>,
    pub(super) wght_axis_values: Box<[u16]>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct XmlFamily {
    pub(super) name: Option<Box<str>>,
    pub(super) langs: Box<[LangTag]>,
    pub(super) variant: FamilyVariant,
    pub(super) fonts: Box<[XmlFont]>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct XmlAlias {
    pub(super) name: Box<str>,
    pub(super) to: Box<str>,
    pub(super) weight: Option<u16>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct LangTag {
    pub(super) lang: Box<str>,
    pub(super) script: Option<Box<str>>,
    pub(super) region: Option<Box<str>>,
}

impl LangTag {
    pub(super) fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        let mut parts = trimmed.split(['-', '_']).filter(|p| !p.is_empty());
        let lang = parts.next()?.to_ascii_lowercase().into_boxed_str();
        let mut script = None;
        let mut region = None;
        for part in parts {
            if script.is_none() && part.len() == 4 && part.bytes().all(|b| b.is_ascii_alphabetic()) {
                script = Some(part.to_ascii_lowercase().into_boxed_str());
            } else if region.is_none()
                && ((part.len() == 2 && part.bytes().all(|b| b.is_ascii_alphabetic()))
                    || (part.len() == 3 && part.bytes().all(|b| b.is_ascii_digit())))
            {
                region = Some(part.to_ascii_lowercase().into_boxed_str());
            }
        }
        Some(Self { lang, script, region })
    }
}

/// Parsed representation of Android's `font_fallback.xml` / `fonts.xml`.
#[derive(Debug, Default)]
pub(super) struct FontConfig {
    pub(super) families: Vec<XmlFamily>,
    pub(super) aliases: Vec<XmlAlias>,
    /// Named family lookup table: lowercase XML `name` -> indices into `families`.
    named_index: HashMap<String, Vec<usize>>,
    /// Alias lookup table: lowercase alias `name` -> index into `aliases`.
    alias_index: HashMap<String, usize>,
    /// Lazily populated SFNT family name -> paths map filled by `installed_families()`.
    sfnt_index: OnceLock<HashMap<String, Vec<PathBuf>>>,
}

impl FontConfig {
    /// Loads the first readable, non-empty config from `config_paths`, resolving relative font
    /// filenames against `font_dirs`.
    pub(super) fn load_from_paths(config_paths: &[&Path], font_dirs: &[&Path]) -> Self {
        for config_path in config_paths {
            let Ok(meta) = std::fs::metadata(config_path) else {
                continue;
            };
            if !meta.is_file() || meta.len() > MAX_XML_BYTES {
                continue;
            }
            let Ok(xml) = std::fs::read_to_string(config_path) else {
                continue;
            };
            let parsed = Self::parse(&xml, |file| resolve_font_in_dirs(file, font_dirs));
            if !parsed.families.is_empty() {
                return parsed;
            }
        }
        Self::default()
    }

    /// Parses `xml` as an Android `<familyset>` document, resolving each `<font>` filename via
    /// `resolve_file` and skipping entries whose file does not resolve.
    pub(super) fn parse(xml: &str, resolve_file: impl FnMut(&str) -> Option<PathBuf>) -> Self {
        let parsed = parse_familyset(xml, resolve_file);
        let mut named_index: HashMap<String, Vec<usize>> = HashMap::new();
        for (i, fam) in parsed.families.iter().enumerate() {
            if let Some(name) = fam.name.as_deref()
                && !with_lowercase(name, |k| {
                    if let Some(list) = named_index.get_mut(k) {
                        list.push(i);
                        true
                    } else {
                        false
                    }
                })
            {
                named_index.insert(to_lowercase_owned(name), vec![i]);
            }
        }
        let mut alias_index: HashMap<String, usize> = HashMap::new();
        for (i, alias) in parsed.aliases.iter().enumerate() {
            if !with_lowercase(&alias.name, |k| alias_index.contains_key(k)) {
                alias_index.insert(to_lowercase_owned(&alias.name), i);
            }
        }
        Self {
            families: parsed.families,
            aliases: parsed.aliases,
            named_index,
            alias_index,
            sfnt_index: OnceLock::new(),
        }
    }

    /// Resolves an alias chain `name -> ... -> target`, returning the final target lowercase name
    /// and the first weight filter along the chain (with a cycle guard).
    fn resolve_alias(&self, lower_name: &str) -> Option<(String, Option<u16>)> {
        let &first_idx = self.alias_index.get(lower_name)?;
        let first = &self.aliases[first_idx];
        let mut weight = first.weight;
        let mut cur = to_lowercase_owned(&first.to);
        let mut seen = [0usize; 16];
        seen[0] = first_idx;
        let mut seen_len = 1usize;
        for _ in 1..16 {
            let Some(&idx) = self.alias_index.get(&cur) else {
                break;
            };
            if seen[..seen_len].contains(&idx) {
                return None;
            }
            seen[seen_len] = idx;
            seen_len += 1;
            let alias = &self.aliases[idx];
            if weight.is_none() {
                weight = alias.weight;
            }
            cur = to_lowercase_owned(&alias.to);
        }
        Some((cur, weight))
    }

    fn push_named_family(&self, lower_name: &str, weight_filter: Option<u16>, out: &mut Vec<PathBuf>) -> bool {
        let Some(indices) = self.named_index.get(lower_name) else {
            return false;
        };
        let mut added = false;
        for &idx in indices {
            let fam = &self.families[idx];
            if let Some(target_w) = weight_filter {
                let mut matched_weight = false;
                for font in &*fam.fonts {
                    if font.weight == target_w || font.wght_axis_values.contains(&target_w) {
                        push_unique(out, &font.path);
                        matched_weight = true;
                        added = true;
                    }
                }
                if matched_weight {
                    continue;
                }
            }
            for font in &*fam.fonts {
                push_unique(out, &font.path);
                added = true;
            }
        }
        added
    }

    /// Files for the requested family names (matching XML `<family name>`, `<alias>`, exact
    /// filename, normalized font base stem, or cached SFNT family names).
    pub(super) fn family_files(&self, names: &[&str]) -> Vec<PathBuf> {
        let mut out = Vec::new();
        for raw_name in names {
            let name = raw_name.trim();
            if name.is_empty() {
                continue;
            }
            with_lowercase(name, |lower| {
                // 1. Direct `<family name="...">` match.
                if self.push_named_family(lower, None, &mut out) {
                    return;
                }

                // 2. `<alias name="..." to="..." weight="...">` match.
                if let Some((target, weight)) = self.resolve_alias(lower)
                    && self.push_named_family(&target, weight, &mut out)
                {
                    return;
                }

                // 3. Exact file name (e.g. `Roboto-Regular.ttf`) or normalized base stem (e.g.
                //    `Noto Color Emoji` -> `notocoloremoji`, `Droid Sans Mono` -> `droidsansmono`).
                let has_norm = name.bytes().any(|b| b.is_ascii_alphanumeric());
                let mut matched = false;
                for fam in &self.families {
                    for font in &*fam.fonts {
                        if font.file_name.eq_ignore_ascii_case(name)
                            || (has_norm && eq_normalized_query(&font.base_stem, name))
                        {
                            push_unique(&mut out, &font.path);
                            matched = true;
                        }
                    }
                }
                if matched {
                    return;
                }

                // 4. Cached SFNT family name map (populated when `installed_families()` runs).
                if let Some(sfnt) = self.sfnt_index.get()
                    && let Some(paths) = sfnt.get(lower)
                {
                    for path in paths {
                        push_unique(&mut out, path);
                    }
                }
            });
        }
        out
    }

    /// Files for Android's configured `monospace` family.
    pub(super) fn monospace_files(&self) -> Vec<PathBuf> {
        self.family_files(&["monospace"])
    }

    /// Files for Android's colour emoji fallback (`lang="und-Zsye"` or emoji-named fallback fonts).
    pub(super) fn emoji_files(&self) -> Vec<PathBuf> {
        let mut out = Vec::new();
        for fam in &self.families {
            let is_zsye = fam
                .langs
                .iter()
                .any(|t| t.script.as_deref() == Some("zsye"));
            if is_zsye {
                push_sans_fallback_fonts(fam, &mut out);
            }
        }
        if out.is_empty() {
            for fam in &self.families {
                for font in &*fam.fonts {
                    if font.base_stem.contains("emoji") {
                        push_unique(&mut out, &font.path);
                    }
                }
            }
        }
        out
    }

    /// Reads lightweight SFNT headers for every named family's font files so every returned
    /// `InstalledFamily::name()` matches the SFNT family name that `TextSystem::set_families`
    /// resolves, and populates `sfnt_index` so every returned name round-trips through
    /// `family_files()`.
    pub(super) fn installed_families(&self) -> Vec<RawFamily> {
        let mut raw = Vec::new();
        let mut sfnt_map: HashMap<String, Vec<PathBuf>> = HashMap::new();
        let mut seen_faces: HashSet<(PathBuf, u32)> = HashSet::new();

        for fam in &self.families {
            let Some(xml_name) = fam.name.as_deref() else {
                continue;
            };
            let xml_mono = xml_name.eq_ignore_ascii_case("monospace")
                || xml_name.eq_ignore_ascii_case("serif-monospace");
            for font in &*fam.fonts {
                if !seen_faces.insert((font.path.clone(), font.index)) {
                    continue;
                }
                let Ok(mut file) = std::fs::File::open(&font.path) else {
                    continue;
                };
                let Some(meta) = reader_sfnt_meta(&mut file, font.index) else {
                    continue;
                };
                let mut weights = vec![font.weight];
                weights.extend_from_slice(&font.wght_axis_values);
                if let Some(w) = meta.weight_class {
                    weights.push(w);
                }
                if let Some((min, max)) = meta.wght_axis {
                    push_weight_range(&mut weights, min, max);
                }
                if !with_lowercase(&meta.family, |k| {
                    if let Some(entry) = sfnt_map.get_mut(k) {
                        push_unique(entry, &font.path);
                        true
                    } else {
                        false
                    }
                }) {
                    sfnt_map.insert(to_lowercase_owned(&meta.family), vec![font.path.clone()]);
                }
                raw.push(RawFamily {
                    name: meta.family,
                    monospace: meta.monospace || xml_mono,
                    weights,
                });
            }
        }

        drop(self.sfnt_index.set(sfnt_map));
        raw
    }
}

fn is_sans_fallback(font: &XmlFont) -> bool {
    font.fallback_for
        .as_deref()
        .is_none_or(|t| t.eq_ignore_ascii_case("sans-serif"))
}

fn sans_fallback_fonts(fam: &XmlFamily) -> impl Iterator<Item = &XmlFont> {
    let has_default = fam.fonts.iter().any(is_sans_fallback);
    fam.fonts.iter().filter(move |f| !has_default || is_sans_fallback(f))
}

fn push_sans_fallback_fonts(fam: &XmlFamily, out: &mut Vec<PathBuf>) {
    for font in sans_fallback_fonts(fam) {
        push_unique(out, &font.path);
    }
}

fn push_unique(out: &mut Vec<PathBuf>, path: &Path) {
    if !out.iter().any(|p| p.as_path() == path) {
        out.push(path.to_path_buf());
    }
}

fn resolve_font_in_dirs(file: &str, font_dirs: &[&Path]) -> Option<PathBuf> {
    let candidate = Path::new(file);
    if candidate.is_absolute() {
        return candidate.is_file().then(|| candidate.to_path_buf());
    }
    if candidate.components().any(|c| matches!(c, std::path::Component::ParentDir)) {
        return None;
    }
    for dir in font_dirs {
        let path = dir.join(file);
        if path.is_file() {
            return Some(path);
        }
    }
    None
}

fn eq_normalized_query(stem: &str, name: &str) -> bool {
    stem.bytes().eq(name
        .bytes()
        .filter(u8::is_ascii_alphanumeric)
        .map(|b| b.to_ascii_lowercase()))
}

fn normalize_query(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for b in name.bytes() {
        if b.is_ascii_alphanumeric() {
            out.push(b.to_ascii_lowercase() as char);
        }
    }
    out
}

fn normalize_base_stem(file_name: &str) -> Box<str> {
    let stem = file_name
        .rsplit_once('.')
        .map_or(file_name, |(base, _)| base);
    let base = stem
        .split(['-', '['])
        .next()
        .unwrap_or(stem);
    normalize_query(base).into_boxed_str()
}

fn parse_weight(raw: &str) -> Option<u16> {
    let w = raw.trim().parse::<u16>().ok()?;
    (1..=1000).contains(&w).then(|| w.clamp(100, 900))
}

fn system_config() -> &'static FontConfig {
    CONFIG.get_or_init(|| {
        let configs = SYSTEM_CONFIG_PATHS.map(Path::new);
        let dirs = SYSTEM_FONT_DIRS.map(Path::new);
        FontConfig::load_from_paths(&configs, &dirs)
    })
}

/// Android's XML config is small and parsed lazily on first lookup.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(super) fn prewarm() {}

/// Non-blocking cache-only lookup for `family_files(names)`.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(super) fn try_cached_family_files(names: &[&str]) -> Option<Vec<PathBuf>> {
    if !super::system_fonts_enabled() || names.is_empty() {
        return Some(Vec::new());
    }
    CONFIG.get().map(|cfg| cfg.family_files(names))
}

/// Non-blocking cache-only lookup for `fallback_family_files(chars, locale)`.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(super) fn try_cached_fallback_family_files(chars: &[char], locale: Option<&str>) -> Option<Vec<PathBuf>> {
    if !super::system_fonts_enabled() || chars.is_empty() {
        return Some(Vec::new());
    }
    CONFIG.get().map(|cfg| cfg.fallback_family_files(chars, locale))
}

/// Non-blocking cache-only lookup for `monospace_files()`.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(super) fn try_cached_monospace_files() -> Option<Vec<PathBuf>> {
    if !super::system_fonts_enabled() {
        return Some(Vec::new());
    }
    CONFIG.get().map(FontConfig::monospace_files)
}

/// Non-blocking cache-only lookup for `emoji_files()`.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(super) fn try_cached_emoji_files() -> Option<Vec<PathBuf>> {
    if !super::system_fonts_enabled() {
        return Some(Vec::new());
    }
    CONFIG.get().map(FontConfig::emoji_files)
}

/// The files of the installed families `names`, in order, each file once.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(super) fn family_files(names: &[&str]) -> Vec<PathBuf> {
    if !super::system_fonts_enabled() || names.is_empty() {
        return Vec::new();
    }
    system_config().family_files(names)
}

/// The fallback font files for `chars` in `locale`.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(super) fn fallback_family_files(chars: &[char], locale: Option<&str>) -> Vec<PathBuf> {
    if !super::system_fonts_enabled() || chars.is_empty() {
        return Vec::new();
    }
    system_config().fallback_family_files(chars, locale)
}

/// The font files backing Android's `monospace` family.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(super) fn monospace_files() -> Vec<PathBuf> {
    if !super::system_fonts_enabled() {
        return Vec::new();
    }
    system_config().monospace_files()
}

/// The font files backing Android's colour emoji fallback (`und-Zsye`).
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(super) fn emoji_files() -> Vec<PathBuf> {
    if !super::system_fonts_enabled() {
        return Vec::new();
    }
    system_config().emoji_files()
}

/// Every public named font family referenced by Android's `font_fallback.xml` / `fonts.xml`,
/// using the SFNT family name from each font's header so returned names round-trip through
/// `TextSystem::set_families`.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(super) fn installed_families() -> Vec<RawFamily> {
    if !super::system_fonts_enabled() {
        return Vec::new();
    }
    system_config().installed_families()
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests;
