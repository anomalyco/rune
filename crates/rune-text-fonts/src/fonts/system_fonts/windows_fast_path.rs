//! Windows direct-path fast paths for Simplified Chinese CJK (`msyh.ttc`) and UI symbol
//! (`segoeui.ttf`) fallback before initializing DirectWrite's system font collection.
//!
//! Routine Windows UI text containing Simplified Chinese Han characters or common UI symbols
//! (not covered by the bundled font) is usually served by `%WINDIR%\Fonts\msyh.ttc` (face 0,
//! `Microsoft YaHei`) and `%WINDIR%\Fonts\segoeui.ttf` (`Segoe UI`). Loading only the needed
//! weight/style files directly by path avoids initializing `DirectWrite::GetSystemFontCollection`,
//! avoids mapping unused multi-weight CJK collections (`msyhbd.ttc`, `msyhl.ttc`) or the full
//! `WINDOWS_TEXT_SYMBOLS` set (~21 files), and avoids registering duplicate TTC faces
//! (`Microsoft YaHei UI`) into CJK fallback lists.
//!
//! Following Chromium's Windows UI stack (`system-ui, "Segoe UI", sans-serif`), `segoeui.ttf` is
//! tried ahead of DirectWrite's `MapCharacters` for missing non-emoji characters. Uncovered
//! characters (rare CJK ideographs, symbols absent from Segoe UI such as `☺` or `⌘`, or
//! non-Simplified-Chinese / unspecified locales such as `ja`, `ko`, `zh-TW`, `zh-HK`, `None`)
//! continue to resolve through DirectWrite without losing coverage or Chromium fallback order.

use std::path::{Path, PathBuf};
#[cfg(windows)]
use std::sync::OnceLock;

use crate::fonts::blob::FontBlob as Blob;
use crate::fonts::collection::{FamilyId, FontCollection as Collection};
use crate::fonts::locale::Attributes;

use crate::fonts::FontState;
use crate::fonts::aliases::FamilyAliases;
use crate::fonts::fallback;

use super::async_load::{CjkJob, FallbackJob, MissingCharsJob, PreloadedFont, WINDOWS_TEXT_SYMBOLS};
use super::blobs;
use super::coverage::FamilyCoverage;
use super::load_preloaded;

mod direct;
mod state;

pub use direct::{
    DirectFontSpec, primary_files_for_family, primary_files_for_locale, primary_spec_for_family,
    primary_spec_for_locale, primary_spec_for_script, try_load_primary_from_dir,
};
pub use state::{MsyhWeights, SegoeStyles};
pub use state::{
    MsyhEffect, MsyhEvent, SegoeEffect, SegoeEvent, SpanStyleLookup, WindowsFastPathState,
    step_msyh, step_segoe,
};
#[cfg(any(test, feature = "test-hooks"))]
pub use state::{MsyhState, SegoeState};

const MSYH_FILES: &[(u16, &[&str])] = &[
    (MsyhWeights::REGULAR.0 as u16, &["msyh.ttc", "msyh.ttf"]),
    (MsyhWeights::BOLD.0 as u16, &["msyhbd.ttc", "msyhbd.ttf"]),
    (MsyhWeights::LIGHT.0 as u16, &["msyhl.ttc", "msyhl.ttf"]),
];

const SEGOE_FILES: &[(u16, &[&str])] = &[
    (SegoeStyles::REGULAR.0, &["segoeui.ttf"]),
    (SegoeStyles::BOLD.0, &["segoeuib.ttf"]),
    (SegoeStyles::SEMIBOLD.0, &["seguisb.ttf"]),
    (SegoeStyles::LIGHT.0, &["segoeuil.ttf"]),
    (SegoeStyles::SEMILIGHT.0, &["segoeuisl.ttf"]),
    (SegoeStyles::ITALIC.0, &["segoeuii.ttf"]),
    (SegoeStyles::BOLD_ITALIC.0, &["segoeuiz.ttf"]),
    (SegoeStyles::SEMIBOLD_ITALIC.0, &["seguisbi.ttf"]),
    (SegoeStyles::LIGHT_ITALIC.0, &["seguili.ttf"]),
    (SegoeStyles::SEMILIGHT_ITALIC.0, &["seguisli.ttf"]),
];

/// `%WINDIR%\Fonts` (defaulting to `C:\Windows\Fonts`), resolved once per process.
#[cfg(windows)]
pub fn fonts_dir() -> &'static Path {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        std::env::var_os("WINDIR")
            .map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from)
            .join("Fonts")
    })
    .as_path()
}

/// Whether `locale` explicitly selects Simplified Chinese (`zh`, `zh-CN`, `zh-Hans`, `zh-SG`,
/// etc.) where Windows' `Microsoft YaHei` (`msyh.ttc`) is the direct fallback.
///
/// Returns `false` for `None` and non-Simplified-Chinese locales (`ja`, `ko`, `zh-TW`, `zh-HK`,
/// `zh-MO`, `zh-Hant`, `en-US`) so untagged CJK punctuation keeps DirectWrite's user-locale
/// fallback priority (`GetUserDefaultLocaleName`). Note that `language::of_text` already tags Han
/// text under an unspecified or non-CJK UI language as `Some("zh-CN")`.
pub fn is_simplified_chinese_locale(locale: Option<&str>) -> bool {
    let Some(tag) = locale else {
        return false;
    };
    let mut parts = tag.split(['-', '_']).filter(|part| !part.is_empty());
    let Some(lang) = parts.next() else {
        return false;
    };
    if !lang.eq_ignore_ascii_case("zh") {
        return false;
    }
    for sub in parts {
        if sub.eq_ignore_ascii_case("hant")
            || sub.eq_ignore_ascii_case("tw")
            || sub.eq_ignore_ascii_case("hk")
            || sub.eq_ignore_ascii_case("mo")
        {
            return false;
        }
    }
    true
}

/// Whether any character in `chars` needs Windows' text-symbol family stack
/// (`Segoe UI`, `Arial`, `Times New Roman`, `Segoe UI Symbol`) rather than colour emoji.
pub fn needs_windows_text_symbols(chars: &[char]) -> bool {
    chars
        .iter()
        .any(|&c| fallback::needs_symbols(c) && !fallback::is_emoji(c.encode_utf8(&mut [0; 4])))
}

/// Picks the first matching family in `preferred` from `added` (falling back to `added[0]`) so
/// duplicate TTC faces (such as `Microsoft YaHei UI` or `Yu Gothic UI`) are not added to fallback
/// lists.
pub fn select_preferred_family(
    collection: &Collection,
    aliases: &FamilyAliases,
    added: &[FamilyId],
    preferred: &[&str],
) -> Vec<FamilyId> {
    if added.is_empty() {
        return Vec::new();
    }
    for &wanted in preferred {
        if let Some(id) = aliases.resolve_id(collection, wanted)
            && added.contains(&id)
        {
            return vec![id];
        }
        if let Some(&id) = added.iter().find(|&&id| {
            collection
                .family_name(id)
                .is_some_and(|name| name.eq_ignore_ascii_case(wanted))
        }) {
            return vec![id];
        }
    }
    vec![added[0]]
}

/// Picks the canonical `Microsoft YaHei` family from `added` (the families registered from an
/// `msyh*.ttc` blob) so duplicate TTC faces (`Microsoft YaHei UI`) are not added to CJK fallback
/// lists.
pub fn select_msyh_cjk_family(
    collection: &Collection,
    aliases: &FamilyAliases,
    added: &[FamilyId],
) -> Vec<FamilyId> {
    select_preferred_family(collection, aliases, added, &["Microsoft YaHei"])
}

/// Returns characters from `chars` not mapped to a non-zero glyph ID by `face_index` of any blob
/// in `entries`. Used on the background worker to decide whether DirectWrite fallback is needed.
pub fn uncovered_chars_in_blobs(
    entries: &[PreloadedFont],
    face_index: u32,
    chars: &[char],
) -> Vec<char> {
    let cmaps: Vec<rune_font::Cmap<'_>> = entries
        .iter()
        .filter_map(|(_, blob)| {
            rune_font::FontRef::from_index(blob.as_ref(), face_index).ok()?.cmap().ok()
        })
        .collect();
    if cmaps.is_empty() {
        return chars.to_vec();
    }
    let mut uncovered = Vec::new();
    for &ch in chars {
        let covered = cmaps
            .iter()
            .any(|cmap| cmap.map(ch).is_some_and(|gid| gid != rune_font::GlyphId::NOTDEF));
        if !covered {
            uncovered.push(ch);
        }
    }
    uncovered
}

fn push_unique_entry(out: &mut Vec<PreloadedFont>, entry: PreloadedFont) {
    if !out.iter().any(|(path, _)| path == &entry.0) {
        out.push(entry);
    }
}

/// Resolves font file entries from `fonts_dir` for the bits set in `requested`.
fn resolve_entries_in<F>(
    fonts_dir: &Path,
    table: &[(u16, &[&str])],
    requested: u16,
    regular_bit: u16,
    mut probe: F,
) -> Option<Vec<PreloadedFont>>
where
    F: FnMut(&Path) -> Option<Option<Blob>>,
{
    if requested == 0 {
        return Some(Vec::new());
    }
    let mut out = Vec::new();
    let mut fallback_regular = false;
    for &(bit, candidates) in table {
        if (requested & bit) == 0 {
            continue;
        }
        let mut found = false;
        for &name in candidates {
            let path = fonts_dir.join(name);
            if let Some(blob) = probe(&path)? {
                push_unique_entry(&mut out, (path, blob));
                found = true;
                break;
            }
        }
        if !found && bit != regular_bit {
            fallback_regular = true;
        }
    }
    if fallback_regular
        && (requested & regular_bit) == 0
        && let Some(&(_, candidates)) = table.first()
    {
        for &name in candidates {
            let path = fonts_dir.join(name);
            if let Some(blob) = probe(&path)? {
                push_unique_entry(&mut out, (path, blob));
                break;
            }
        }
    }
    Some(out)
}

pub fn load_msyh_entries_in(fonts_dir: &Path, weights: MsyhWeights) -> Vec<PreloadedFont> {
    resolve_entries_in(
        fonts_dir,
        MSYH_FILES,
        u16::from(weights.0),
        u16::from(MsyhWeights::REGULAR.0),
        |path| Some(blobs::load_blob(path)),
    )
    .unwrap_or_default()
}

pub fn try_cached_msyh_entries_in(
    fonts_dir: &Path,
    weights: MsyhWeights,
) -> Option<Vec<PreloadedFont>> {
    resolve_entries_in(
        fonts_dir,
        MSYH_FILES,
        u16::from(weights.0),
        u16::from(MsyhWeights::REGULAR.0),
        blobs::try_cached_blob,
    )
}

pub fn load_segoe_entries_in(fonts_dir: &Path, styles: SegoeStyles) -> Vec<PreloadedFont> {
    resolve_entries_in(
        fonts_dir,
        SEGOE_FILES,
        styles.0,
        SegoeStyles::REGULAR.0,
        |path| Some(blobs::load_blob(path)),
    )
    .unwrap_or_default()
}

pub fn try_cached_segoe_entries_in(
    fonts_dir: &Path,
    styles: SegoeStyles,
) -> Option<Vec<PreloadedFont>> {
    resolve_entries_in(
        fonts_dir,
        SEGOE_FILES,
        styles.0,
        SegoeStyles::REGULAR.0,
        blobs::try_cached_blob,
    )
}

pub fn run_windows_cjk_job(
    fonts_dir: Option<&Path>,
    chars: Vec<char>,
    locale: Option<&str>,
    msyh_weights: MsyhWeights,
) -> (Vec<PreloadedFont>, Vec<PreloadedFont>, MsyhWeights) {
    let Some(fonts_dir) = fonts_dir else {
        let files = super::platform::fallback_family_files(&chars, locale)
            .into_iter()
            .take(16);
        return (blobs::preload_paths(files), Vec::new(), MsyhWeights::NONE);
    };
    let mut remaining = chars;
    let msyh_entries = if !msyh_weights.is_empty() {
        let entries = load_msyh_entries_in(fonts_dir, msyh_weights);
        if !remaining.is_empty() && !entries.is_empty() {
            remaining = uncovered_chars_in_blobs(&entries, 0, &remaining);
        }
        entries
    } else {
        Vec::new()
    };
    let entries = if remaining.is_empty() {
        Vec::new()
    } else {
        let files = super::platform::fallback_family_files(&remaining, locale)
            .into_iter()
            .take(16);
        blobs::preload_paths(files)
    };
    (entries, msyh_entries, msyh_weights)
}

pub fn run_windows_missing_chars_job(
    fonts_dir: Option<&Path>,
    chars: Vec<char>,
    locale: Option<&str>,
    windows_text_symbols: bool,
    windows_segoe_styles: SegoeStyles,
) -> (Vec<PreloadedFont>, Option<Vec<PreloadedFont>>, bool, Vec<PreloadedFont>, SegoeStyles) {
    let Some(fonts_dir) = fonts_dir else {
        let entries = blobs::preload_paths(super::platform::fallback_family_files(&chars, locale));
        return (entries, None, false, Vec::new(), SegoeStyles::NONE);
    };
    let mut remaining = chars;
    let segoe_entries = if !windows_segoe_styles.is_empty() {
        let entries = load_segoe_entries_in(fonts_dir, windows_segoe_styles);
        if !remaining.is_empty() && !entries.is_empty() {
            remaining = uncovered_chars_in_blobs(&entries, 0, &remaining);
        }
        entries
    } else {
        Vec::new()
    };
    let load_text_symbols = windows_text_symbols
        && !remaining.is_empty()
        && needs_windows_text_symbols(&remaining);
    let windows_text_entries = load_text_symbols
        .then(|| blobs::preload_paths(super::platform::family_files(&WINDOWS_TEXT_SYMBOLS)));
    let entries = if remaining.is_empty() {
        Vec::new()
    } else {
        blobs::preload_paths(super::platform::fallback_family_files(&remaining, locale))
    };
    (entries, windows_text_entries, windows_text_symbols, segoe_entries, windows_segoe_styles)
}

impl FontState {
    /// Active Windows fast-path fonts directory: `%WINDIR%\Fonts` on Windows (unless overridden by
    /// a test), or `Some(dir)` on non-Windows only when a unit test explicitly installs a
    /// synthetic directory.
    #[inline]
    pub fn windows_fast_path_dir(&self) -> Option<PathBuf> {
        #[cfg(any(test, feature = "test-hooks"))]
        if let Some(dir) = self.fallbacks.windows_fast.test_fonts_dir.as_ref() {
            return Some(dir.clone());
        }
        #[cfg(windows)]
        {
            Some(fonts_dir().to_path_buf())
        }
        #[cfg(not(windows))]
        {
            None
        }
    }

    pub fn register_msyh_entries(
        &mut self,
        entries: Vec<PreloadedFont>,
        weights: MsyhWeights,
    ) -> bool {
        let files_before = self.font_files.len();
        let mut registered_yahei = false;
        let mut cjk_changed = false;
        if !entries.is_empty() {
            let added = load_preloaded(
                &mut self.fonts,
                &mut self.family_aliases,
                &mut self.font_files,
                entries,
            );
            let selected =
                select_msyh_cjk_family(&self.fonts, &self.family_aliases, &added);
            if !selected.is_empty() {
                registered_yahei = true;
                cjk_changed |= self.record_system_cjk_ids(selected);
            }
        }
        let MsyhEffect::Settled { newly_loaded, relayout_held_back } = step_msyh(
            &mut self.fallbacks.windows_fast.msyh,
            MsyhEvent::Complete { weights, registered_yahei },
        ) else {
            return false;
        };
        if !registered_yahei {
            return relayout_held_back;
        }
        cjk_changed || relayout_held_back || self.font_files.len() > files_before || newly_loaded
    }

    pub fn filter_covered_system_cjk(&mut self, chars: &mut Vec<char>, attributes: Attributes) {
        if !chars.is_empty() && !self.fallbacks.system_cjk.is_empty() {
            let mut cov = FamilyCoverage::from_ids(self.fallbacks.system_cjk.clone(), attributes);
            chars.retain(|&ch| !cov.covers(&self.fonts, ch));
        }
    }

    pub fn apply_msyh_entries_and_filter(
        &mut self,
        entries: Vec<PreloadedFont>,
        weights: MsyhWeights,
        chars: &mut Vec<char>,
        attributes: Attributes,
    ) {
        if self.register_msyh_entries(entries, weights) {
            self.invalidate_for_system_fallback();
        }
        self.filter_covered_system_cjk(chars, attributes);
    }

    pub fn register_segoe_entries(
        &mut self,
        entries: Vec<PreloadedFont>,
        styles: SegoeStyles,
        checked_text_symbols: bool,
    ) -> (bool, Vec<FamilyId>) {
        let files_before = self.font_files.len();
        let sym_before = self.symbol_families.len();
        let added = if entries.is_empty() {
            Vec::new()
        } else {
            let ids = load_preloaded(
                &mut self.fonts,
                &mut self.family_aliases,
                &mut self.font_files,
                entries,
            );
            self.register_symbol_family_ids(ids.clone());
            ids
        };
        let SegoeEffect::Settled { newly_loaded, relayout_held_back } = step_segoe(
            &mut self.fallbacks.windows_fast.segoe,
            SegoeEvent::Complete { styles, checked_text_symbols },
        ) else {
            return (false, added);
        };
        if added.is_empty() {
            return (relayout_held_back, added);
        }
        let changed = relayout_held_back
            || self.symbol_families.len() > sym_before
            || self.font_files.len() > files_before
            || newly_loaded;
        (changed, added)
    }

    pub fn apply_segoe_entries_and_filter(
        &mut self,
        entries: Vec<PreloadedFont>,
        styles: SegoeStyles,
        missing: &mut Vec<char>,
        attributes: Attributes,
    ) {
        let (changed, added) = self.register_segoe_entries(entries, styles, false);
        if changed {
            self.invalidate_for_system_fallback();
        }
        if !missing.is_empty() && !added.is_empty() {
            let mut cov = FamilyCoverage::from_ids(added, attributes);
            missing.retain(|&ch| !cov.covers(&self.fonts, ch));
        }
    }

    pub fn apply_windows_missing_result(
        &mut self,
        entries: Vec<PreloadedFont>,
        windows_text_entries: Option<Vec<PreloadedFont>>,
        windows_text_symbols_checked: bool,
        windows_segoe_entries: Vec<PreloadedFont>,
        windows_segoe_styles: SegoeStyles,
        files_before: usize,
    ) -> bool {
        let sym_before = self.symbol_families.len();
        let segoe_changed = if !windows_segoe_styles.is_empty() {
            self.register_segoe_entries(
                windows_segoe_entries,
                windows_segoe_styles,
                windows_text_symbols_checked,
            )
            .0
        } else {
            false
        };
        if let Some(text_entries) = windows_text_entries {
            self.fallbacks.text_symbols = true;
            self.add_symbol_entries(text_entries);
            let (mut text, rest): (Vec<_>, Vec<_>) = self
                .symbol_families
                .drain(..)
                .partition(|f| WINDOWS_TEXT_SYMBOLS.contains(f));
            // Stable and keyed once per family, not once per comparison.
            rune_core::sort::sort_by_u64_key_stable(&mut text, |f| WINDOWS_TEXT_SYMBOLS.iter().position(|n| n == f).map_or(0, |i| i as u64 + 1));
            self.symbol_families = text.into_iter().chain(rest).collect();
        }
        if !entries.is_empty() {
            self.add_symbol_entries(entries);
        }
        segoe_changed || self.symbol_families.len() > sym_before || self.font_files.len() > files_before
    }

    pub fn load_msyh_weights_maybe_async(&mut self, weights: MsyhWeights) {
        let Some(fonts_dir) = self.windows_fast_path_dir() else {
            return;
        };
        let MsyhEffect::Load(needed) =
            step_msyh(&mut self.fallbacks.windows_fast.msyh, MsyhEvent::Request(weights))
        else {
            return;
        };
        if let Some(entries) = try_cached_msyh_entries_in(&fonts_dir, needed) {
            if self.register_msyh_entries(entries, needed) {
                self.invalidate_for_system_fallback();
            }
            return;
        }
        if self.fallbacks.async_load.is_enabled() {
            step_msyh(&mut self.fallbacks.windows_fast.msyh, MsyhEvent::Enqueue(needed));
            self.fallbacks.async_load.enqueue(FallbackJob::Cjk(Box::new(CjkJob {
                chars: Vec::new(),
                locale: None,
                msyh_weights: needed,
                windows_fonts_dir: Some(fonts_dir),
            })));
            return;
        }
        let entries = load_msyh_entries_in(&fonts_dir, needed);
        if self.register_msyh_entries(entries, needed) {
            self.invalidate_for_system_fallback();
        }
    }

    pub fn load_segoe_styles_maybe_async(&mut self, styles: SegoeStyles) {
        if self.fallbacks.text_symbols {
            return;
        }
        let Some(fonts_dir) = self.windows_fast_path_dir() else {
            return;
        };
        let SegoeEffect::Load { styles: needed, .. } = step_segoe(
            &mut self.fallbacks.windows_fast.segoe,
            SegoeEvent::Request {
                styles,
                needs_text_symbols: false,
                text_symbols_loaded: self.fallbacks.text_symbols,
            },
        ) else {
            return;
        };
        if let Some(entries) = try_cached_segoe_entries_in(&fonts_dir, needed) {
            if self.register_segoe_entries(entries, needed, false).0 {
                self.invalidate_for_system_fallback();
            }
            return;
        }
        if self.fallbacks.async_load.is_enabled() {
            step_segoe(
                &mut self.fallbacks.windows_fast.segoe,
                SegoeEvent::Enqueue { styles: needed, with_text_symbols: false },
            );
            self.fallbacks.async_load.enqueue(FallbackJob::MissingChars(Box::new(MissingCharsJob {
                chars: Vec::new(),
                locale: None,
                windows_text_symbols: false,
                windows_segoe_styles: needed,
                windows_fonts_dir: Some(fonts_dir),
            })));
            return;
        }
        let entries = load_segoe_entries_in(&fonts_dir, needed);
        if self.register_segoe_entries(entries, needed, false).0 {
            self.invalidate_for_system_fallback();
        }
    }

    pub fn finish_windows_missing(
        &mut self,
        missing: Vec<char>,
        locale: Option<&str>,
        mut missing_segoe: SegoeStyles,
        segoe_upgrade: SegoeStyles,
        style: rune_core::tok::TextStyle,
        attributes: Attributes,
    ) {
        if !missing.is_empty() {
            // Following Chromium's Windows UI stack (`system-ui, "Segoe UI", sans-serif`),
            // try `segoeui.ttf` first before DirectWrite `MapCharacters` or loading
            // `WINDOWS_TEXT_SYMBOLS` (`Segoe UI`, `Arial`, `Times New Roman`,
            // `Segoe UI Symbol`). Uncovered text symbols like `☺` still load `Arial` ahead of
            // `Segoe UI Emoji` (CDP `getPlatformFontsForNode`).
            missing_segoe.insert(segoe_upgrade);
            if missing_segoe.is_empty() {
                missing_segoe = SegoeStyles::for_style(style.weight, style.italic);
            }
            self.load_missing_chars_maybe_async(missing, locale, missing_segoe, attributes);
        } else if !segoe_upgrade.is_empty() {
            self.load_segoe_styles_maybe_async(segoe_upgrade);
        }
    }
}
