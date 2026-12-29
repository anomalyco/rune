//! Synchronous single-file primary-face mapping from `%WINDIR%\Fonts` before the first frame
//! presents.
//!
//! When a live Windows window opens with CJK/non-Latin text or an explicit Windows UI/code family
//! (such as `Microsoft YaHei`), deferring the first primary upright file to the background
//! fallback worker causes Frame 1 to paint `.notdef` boxes before the worker completes. Before
//! `rune_core::marks::presented()` flips `marks::counting()` to `false`, these helpers map at most
//! the single primary upright file via [`blobs::load_blob`] without initializing DirectWrite's
//! system font collection, while leaving secondary weights/styles (such as `msyhbd.ttc`,
//! `msyhl.ttc`, `segoeuib.ttf`) and any uncovered characters on the async fallback worker.
//!
//! Missing files (for example on stripped Windows SKUs) are recorded once per [`DirectFontSpec`]
//! in `WindowsFastPathState::direct_attempted` (in addition to `blobs`'s process-wide negative
//! cache) so an absent file is never repeatedly probed.

use std::path::{Path, PathBuf};

use crate::fonts::FontState;
use crate::fonts::fallback;
use crate::fonts::locale::Attributes;

use super::super::async_load::{CjkJob, FallbackJob, MissingCharsJob, PreloadedFont};
use super::super::coverage::FamilyCoverage;
use super::super::{blobs, load_preloaded};
use super::{
    MsyhEvent, MsyhWeights, SegoeEvent, SegoeStyles, is_simplified_chinese_locale,
    load_msyh_entries_in, load_segoe_entries_in, needs_windows_text_symbols,
    select_preferred_family, step_msyh, step_segoe, try_cached_msyh_entries_in,
    try_cached_segoe_entries_in,
};

/// One standard Windows primary upright font file family and its `direct_attempted` bit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DirectFontSpec {
    pub bit: u16,
    pub files: &'static [&'static str],
    pub preferred: &'static [&'static str],
}

const MSYH: DirectFontSpec = DirectFontSpec {
    bit: 1 << 0,
    files: &["msyh.ttc", "msyh.ttf"],
    preferred: &["Microsoft YaHei"],
};
const MSJH: DirectFontSpec = DirectFontSpec {
    bit: 1 << 1,
    files: &["msjh.ttc", "msjh.ttf"],
    preferred: &["Microsoft JhengHei"],
};
const YUGOTH: DirectFontSpec = DirectFontSpec {
    bit: 1 << 2,
    files: &["YuGothR.ttc", "YuGothM.ttc", "meiryo.ttc"],
    preferred: &["Yu Gothic", "Meiryo"],
};
const MEIRYO: DirectFontSpec = DirectFontSpec {
    bit: 1 << 3,
    files: &["meiryo.ttc"],
    preferred: &["Meiryo"],
};
const MALGUN: DirectFontSpec = DirectFontSpec {
    bit: 1 << 4,
    files: &["malgun.ttf"],
    preferred: &["Malgun Gothic"],
};
const SEGOE: DirectFontSpec = DirectFontSpec {
    bit: 1 << 5,
    files: &["segoeui.ttf"],
    preferred: &["Segoe UI"],
};
const NIRMALA: DirectFontSpec = DirectFontSpec {
    bit: 1 << 6,
    files: &["Nirmala.ttf", "Nirmala.ttc"],
    preferred: &["Nirmala UI"],
};
const LEELAW: DirectFontSpec = DirectFontSpec {
    bit: 1 << 7,
    files: &["LeelawUI.ttf"],
    preferred: &["Leelawadee UI"],
};
const CONSOLAS: DirectFontSpec = DirectFontSpec {
    bit: 1 << 8,
    files: &["consola.ttf"],
    preferred: &["Consolas"],
};
const CASCADIA_MONO: DirectFontSpec = DirectFontSpec {
    bit: 1 << 9,
    files: &["CascadiaMono.ttf"],
    preferred: &["Cascadia Mono"],
};
const CASCADIA_CODE: DirectFontSpec = DirectFontSpec {
    bit: 1 << 10,
    files: &["CascadiaCode.ttf"],
    preferred: &["Cascadia Code"],
};
const MYANMAR_TEXT: DirectFontSpec = DirectFontSpec {
    bit: 1 << 11,
    files: &["mmrtext.ttf"],
    preferred: &["Myanmar Text"],
};

/// Primary upright CJK font specification for a BCP 47 `locale` tag, or `None` when absent or not
/// one of Windows' bundled CJK locales (`zh`, `ja`, `ko`).
pub fn primary_spec_for_locale(locale: Option<&str>) -> Option<DirectFontSpec> {
    if is_simplified_chinese_locale(locale) {
        return Some(MSYH);
    }
    let tag = locale?;
    let lang = tag.split(['-', '_']).find(|part| !part.is_empty())?;
    if lang.eq_ignore_ascii_case("zh") {
        // `is_simplified_chinese_locale` already matched every non-Traditional `zh*` tag.
        Some(MSJH)
    } else if lang.eq_ignore_ascii_case("ja") {
        Some(YUGOTH)
    } else if lang.eq_ignore_ascii_case("ko") {
        Some(MALGUN)
    } else {
        None
    }
}

/// Candidate primary upright filenames in `%WINDIR%\Fonts` for a BCP 47 `locale` tag.
pub fn primary_files_for_locale(locale: Option<&str>) -> Option<&'static [&'static str]> {
    primary_spec_for_locale(locale).map(|spec| spec.files)
}

/// Primary upright font specification for an ISO 15924 `SCRIPT_FONTS` script tag.
pub fn primary_spec_for_script(script: &[u8; 4]) -> Option<DirectFontSpec> {
    match script {
        b"Arab" | b"Hebr" => Some(SEGOE),
        b"Deva" | b"Beng" | b"Taml" => Some(NIRMALA),
        b"Thai" => Some(LEELAW),
        b"Mymr" => Some(MYANMAR_TEXT),
        _ => None,
    }
}

/// Primary upright font specification for an explicitly requested Windows UI or code family name.
pub fn primary_spec_for_family(name: &str) -> Option<DirectFontSpec> {
    let trimmed = name.trim();
    if trimmed.eq_ignore_ascii_case("Microsoft YaHei")
        || trimmed.eq_ignore_ascii_case("Microsoft YaHei UI")
        || trimmed == "微软雅黑"
    {
        Some(MSYH)
    } else if trimmed.eq_ignore_ascii_case("Microsoft JhengHei")
        || trimmed.eq_ignore_ascii_case("Microsoft JhengHei UI")
        || trimmed == "微軟正黑體"
    {
        Some(MSJH)
    } else if trimmed.eq_ignore_ascii_case("Yu Gothic")
        || trimmed.eq_ignore_ascii_case("Yu Gothic UI")
    {
        Some(YUGOTH)
    } else if trimmed.eq_ignore_ascii_case("Meiryo") || trimmed.eq_ignore_ascii_case("Meiryo UI")
    {
        Some(MEIRYO)
    } else if trimmed.eq_ignore_ascii_case("Malgun Gothic") {
        Some(MALGUN)
    } else if trimmed.eq_ignore_ascii_case("Segoe UI") {
        Some(SEGOE)
    } else if trimmed.eq_ignore_ascii_case("Nirmala UI") {
        Some(NIRMALA)
    } else if trimmed.eq_ignore_ascii_case("Leelawadee UI") {
        Some(LEELAW)
    } else if trimmed.eq_ignore_ascii_case("Consolas") {
        Some(CONSOLAS)
    } else if trimmed.eq_ignore_ascii_case("Cascadia Mono") {
        Some(CASCADIA_MONO)
    } else if trimmed.eq_ignore_ascii_case("Cascadia Code") {
        Some(CASCADIA_CODE)
    } else {
        None
    }
}

/// Candidate primary upright filenames in `%WINDIR%\Fonts` for an installed family name.
pub fn primary_files_for_family(name: &str) -> Option<&'static [&'static str]> {
    primary_spec_for_family(name).map(|spec| spec.files)
}

/// Maps at most the first existing candidate file in `spec` from `fonts_dir`, marking `spec.bit`
/// in `attempted` so a missing spec is never probed twice.
pub fn try_load_primary_from_dir(
    fonts_dir: &Path,
    spec: DirectFontSpec,
    attempted: &mut u16,
) -> Option<PreloadedFont> {
    if (*attempted & spec.bit) != 0 {
        return None;
    }
    *attempted |= spec.bit;
    for &file in spec.files {
        let path = fonts_dir.join(file);
        if let Some(blob) = blobs::load_blob(&path) {
            return Some((path, blob));
        }
    }
    None
}

impl FontState {
    #[inline]
    pub fn should_sync_windows_primary(&self) -> bool {
        self.fallbacks.async_load.is_enabled() && rune_core::marks::counting()
    }

    /// Resolves a pending `MsyhEffect::Load` request. Before the first frame presents, maps only
    /// `MsyhWeights::REGULAR` (`msyh.ttc`) synchronously on a cold miss and keeps secondary
    /// weights (`msyhbd.ttc`, `msyhl.ttc`) and uncovered characters on the async worker.
    ///
    /// Returns `true` when the caller should return immediately (either every character is covered
    /// or the remaining work was dispatched asynchronously).
    pub fn resolve_msyh_load(
        &mut self,
        fonts_dir: PathBuf,
        needed: MsyhWeights,
        cjk: &mut Vec<char>,
        locale: Option<&str>,
        attributes: Attributes,
    ) -> bool {
        let entries = if let Some(cached) = try_cached_msyh_entries_in(&fonts_dir, needed) {
            cached
        } else if self.fallbacks.async_load.is_enabled() {
            let mut remaining = needed;
            if self.should_sync_windows_primary()
                && !self.fallbacks.windows_fast.msyh.known().contains(MsyhWeights::REGULAR)
            {
                let primary = if (self.fallbacks.windows_fast.direct_attempted & MSYH.bit) != 0 {
                    try_cached_msyh_entries_in(&fonts_dir, MsyhWeights::REGULAR).unwrap_or_default()
                } else {
                    self.fallbacks.windows_fast.direct_attempted |= MSYH.bit;
                    load_msyh_entries_in(&fonts_dir, MsyhWeights::REGULAR)
                };
                self.apply_msyh_entries_and_filter(primary, MsyhWeights::REGULAR, cjk, attributes);
                remaining = needed.difference(MsyhWeights::REGULAR);
                if remaining.is_empty() {
                    return cjk.is_empty();
                }
            }
            let unresolved = !cjk.is_empty();
            step_msyh(&mut self.fallbacks.windows_fast.msyh, MsyhEvent::Enqueue(remaining));
            let queued = self.fallbacks.async_load.enqueue_with_unresolved(
                FallbackJob::Cjk(Box::new(CjkJob {
                    chars: std::mem::take(cjk),
                    locale: locale.map(str::to_owned),
                    msyh_weights: remaining,
                    windows_fonts_dir: Some(fonts_dir),
                })),
                unresolved,
            );
            if queued {
                if unresolved {
                    self.mark_unresolved_fallback();
                }
            } else {
                self.fallbacks.windows_fast.msyh.clear_pending(remaining);
            }
            return true;
        } else {
            load_msyh_entries_in(&fonts_dir, needed)
        };
        self.apply_msyh_entries_and_filter(entries, needed, cjk, attributes);
        cjk.is_empty()
    }

    fn queue_direct_family_upgrade(&mut self, spec: DirectFontSpec, family_name: Option<String>) {
        if (self.fallbacks.windows_fast.direct_upgraded & spec.bit) != 0 {
            return;
        }
        let Some(name) = family_name else {
            return;
        };
        let lower = crate::fonts::aliases::to_lowercase_owned(&name);
        if self.installed.contains(&lower) {
            self.fallbacks.windows_fast.direct_upgraded |= spec.bit;
            return;
        }
        if self.fallbacks.async_load.enqueue(FallbackJob::InstalledFamily { name }) {
            self.installed.insert(lower.clone());
            self.pending_installed.insert(lower);
            self.fallbacks.windows_fast.direct_upgraded |= spec.bit;
        }
    }

    /// Before the first frame presents, synchronously maps the single primary upright CJK font
    /// for Traditional Chinese (`zh-TW`/`zh-HK`/`zh-MO`/`zh-Hant`), Japanese (`ja`), or Korean
    /// (`ko`) from `fonts_dir`. Always queues the full-family `InstalledFamily` upgrade once on
    /// the async worker (with `unresolved = false`) because `coverage/load.rs` tracks on-demand
    /// per-weight/style upgrades only for YaHei and Segoe UI.
    pub fn try_sync_windows_cjk_primary(
        &mut self,
        fonts_dir: &Path,
        cjk: &mut Vec<char>,
        locale: Option<&str>,
        attributes: Attributes,
    ) -> bool {
        if !self.ensure_async_enabled() || !rune_core::marks::counting() {
            return false;
        }
        let Some(spec) = primary_spec_for_locale(locale) else {
            return false;
        };
        let Some(entry) = try_load_primary_from_dir(
            fonts_dir,
            spec,
            &mut self.fallbacks.windows_fast.direct_attempted,
        ) else {
            return false;
        };
        let added =
            load_preloaded(&mut self.fonts, &mut self.family_aliases, &mut self.font_files, [entry]);
        let selected =
            select_preferred_family(&self.fonts, &self.family_aliases, &added, spec.preferred);
        let upgrade_name =
            selected.first().and_then(|&id| self.fonts.family_name(id)).map(|n| n.to_string());
        if !selected.is_empty() && self.record_system_cjk_ids(selected) {
            self.invalidate_for_system_fallback();
        }
        self.queue_direct_family_upgrade(spec, upgrade_name);
        self.filter_covered_system_cjk(cjk, attributes);
        cjk.is_empty()
    }

    /// Resolves a pending `SegoeEffect::Load` request. Before the first frame presents, maps only
    /// `SegoeStyles::REGULAR` (`segoeui.ttf`) synchronously on a cold miss and keeps other styles,
    /// `WINDOWS_TEXT_SYMBOLS`, and uncovered characters on the async worker.
    ///
    /// Returns `true` when the caller should return immediately.
    pub fn resolve_segoe_load(
        &mut self,
        fonts_dir: &Path,
        needed: SegoeStyles,
        allow_text_symbols: bool,
        missing: &mut Vec<char>,
        locale: Option<&str>,
        attributes: Attributes,
    ) -> bool {
        let entries = if let Some(cached) = try_cached_segoe_entries_in(fonts_dir, needed) {
            cached
        } else if self.fallbacks.async_load.is_enabled() {
            let mut remaining = needed;
            let mut with_text_symbols = allow_text_symbols;
            if self.should_sync_windows_primary()
                && !self.fallbacks.windows_fast.segoe.known().contains(SegoeStyles::REGULAR)
            {
                let primary = if (self.fallbacks.windows_fast.direct_attempted & SEGOE.bit) != 0 {
                    try_cached_segoe_entries_in(fonts_dir, SegoeStyles::REGULAR).unwrap_or_default()
                } else {
                    self.fallbacks.windows_fast.direct_attempted |= SEGOE.bit;
                    load_segoe_entries_in(fonts_dir, SegoeStyles::REGULAR)
                };
                self.apply_segoe_entries_and_filter(primary, SegoeStyles::REGULAR, missing, attributes);
                remaining = needed.difference(SegoeStyles::REGULAR);
                with_text_symbols = allow_text_symbols
                    && !missing.is_empty()
                    && needs_windows_text_symbols(missing);
                if remaining.is_empty() {
                    return missing.is_empty();
                }
            }
            self.fallbacks.asked.extend(missing.iter().copied());
            let unresolved = !missing.is_empty();
            step_segoe(
                &mut self.fallbacks.windows_fast.segoe,
                SegoeEvent::Enqueue { styles: remaining, with_text_symbols },
            );
            let queued = self.fallbacks.async_load.enqueue_with_unresolved(
                FallbackJob::MissingChars(Box::new(MissingCharsJob {
                    chars: std::mem::take(missing),
                    locale: locale.map(str::to_owned),
                    windows_text_symbols: with_text_symbols,
                    windows_segoe_styles: remaining,
                    windows_fonts_dir: Some(fonts_dir.to_path_buf()),
                })),
                unresolved,
            );
            if queued {
                if unresolved {
                    self.mark_unresolved_fallback();
                }
            } else {
                self.fallbacks
                    .windows_fast
                    .segoe
                    .clear_pending(remaining, with_text_symbols);
            }
            return true;
        } else {
            load_segoe_entries_in(fonts_dir, needed)
        };
        self.apply_segoe_entries_and_filter(entries, needed, missing, attributes);
        missing.is_empty()
    }

    /// Before the first frame presents, synchronously maps (or reuses if already loaded) the
    /// single primary upright font for `SCRIPT_FONTS[index]` and appends it as a script fallback.
    /// Returns `true` when that primary face covers `ch`; the caller still enqueues the full
    /// `FallbackJob::Script` off-thread for secondary weights and `mono_scripts`.
    pub fn try_sync_windows_script_primary(&mut self, index: usize, ch: char) -> bool {
        if !self.should_sync_windows_primary() {
            return false;
        }
        let Some(fonts_dir) = self.windows_fast_path_dir() else {
            return false;
        };
        let script = fallback::SCRIPT_FONTS[index].script;
        let Some(spec) = primary_spec_for_script(script) else {
            return false;
        };
        let added = if let Some(entry) = try_load_primary_from_dir(
            &fonts_dir,
            spec,
            &mut self.fallbacks.windows_fast.direct_attempted,
        ) {
            load_preloaded(&mut self.fonts, &mut self.family_aliases, &mut self.font_files, [entry])
        } else {
            spec.preferred
                .iter()
                .find_map(|name| self.family_aliases.resolve_id(&self.fonts, name))
                .into_iter()
                .collect()
        };
        if added.is_empty() {
            return false;
        }
        self.append_script_fallbacks(script, &added);
        self.invalidate_for_system_fallback();
        FamilyCoverage::from_ids(added, Attributes::default()).covers(&self.fonts, ch)
    }

    /// Before the first frame presents, synchronously maps the single primary upright file for a
    /// known Windows UI or code family requested by name (for example `Microsoft YaHei` or
    /// `微软雅黑`). The caller still enqueues `FallbackJob::InstalledFamily` for remaining weights.
    pub fn try_sync_windows_installed_primary(&mut self, name: &str) -> bool {
        if !self.should_sync_windows_primary() {
            return false;
        }
        let Some(fonts_dir) = self.windows_fast_path_dir() else {
            return false;
        };
        let Some(spec) = primary_spec_for_family(name) else {
            return false;
        };
        let Some(entry) = try_load_primary_from_dir(
            &fonts_dir,
            spec,
            &mut self.fallbacks.windows_fast.direct_attempted,
        ) else {
            return false;
        };
        let files_before = self.font_files.registered_len();
        let added =
            load_preloaded(&mut self.fonts, &mut self.family_aliases, &mut self.font_files, [entry]);
        let mut aliased = self.family_aliases.record_requested(&self.fonts, name, &added);
        if !aliased && !name.is_ascii() && self.family_aliases.resolve_id(&self.fonts, name).is_none() {
            let selected =
                select_preferred_family(&self.fonts, &self.family_aliases, &added, spec.preferred);
            aliased = self.family_aliases.record_requested(&self.fonts, name, &selected);
        }
        !added.is_empty() || aliased || self.font_files.registered_len() > files_before
    }
}
