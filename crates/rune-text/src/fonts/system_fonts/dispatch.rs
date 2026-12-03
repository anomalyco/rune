//! Cached-hit and async-dispatch bridges for system fallback font loading.
//!
//! Each entry point first checks whether the needed platform resolution and memory-mapped blobs
//! are already cached in memory (e.g. warmed by `prewarm_system_fonts()`), registering them
//! synchronously with zero fontconfig/OS queries and zero file I/O. On a cache miss, live
//! windows with async fallbacks enabled dispatch a background job and return immediately;
//! headless runs, snapshots, and `measure` stay synchronous and deterministic.

use crate::TextSystem;
use crate::fonts::fallback;

use super::async_load::PreloadedFont;
#[cfg(not(target_arch = "wasm32"))]
use super::async_load::FallbackJob;
#[cfg(windows)]
use super::async_load::WINDOWS_TEXT_SYMBOLS;
use super::{
    load_preloaded, present_families, system_fonts_enabled,
};
use super::SYMBOL_FAMILIES;
#[cfg(not(target_arch = "wasm32"))]
use super::{SYSTEM_MONO_FAMILIES, blobs, platform};

#[cfg(not(target_arch = "wasm32"))]
fn try_cached_family_entries(names: &[&str]) -> Option<Vec<PreloadedFont>> {
    let paths = platform::try_cached_family_files(names)?;
    blobs::try_cached_paths(&paths)
}

#[cfg(target_arch = "wasm32")]
fn try_cached_family_entries(_: &[&str]) -> Option<Vec<PreloadedFont>> {
    Some(Vec::new())
}

#[cfg(not(target_arch = "wasm32"))]
fn try_cached_fallback_entries(chars: &[char], locale: Option<&str>, cap: usize) -> Option<Vec<PreloadedFont>> {
    let mut paths = platform::try_cached_fallback_family_files(chars, locale)?;
    if paths.len() > cap {
        paths.truncate(cap);
    }
    blobs::try_cached_paths(&paths)
}

#[cfg(target_arch = "wasm32")]
fn try_cached_fallback_entries(_: &[char], _: Option<&str>, _: usize) -> Option<Vec<PreloadedFont>> {
    Some(Vec::new())
}

#[cfg(all(unix, not(target_vendor = "apple"), not(target_os = "android")))]
fn try_cached_fallback_emoji() -> Option<Option<(String, Vec<PreloadedFont>)>> {
    match super::fontconfig::try_cached_emoji()? {
        None => Some(None),
        Some((family, files)) => Some(Some((family, blobs::try_cached_paths(&files)?))),
    }
}

#[cfg(target_os = "android")]
fn try_cached_fallback_emoji() -> Option<Option<(String, Vec<PreloadedFont>)>> {
    let files = super::android::try_cached_emoji_files()?;
    if files.is_empty() {
        return Some(None);
    }
    Some(Some((String::new(), blobs::try_cached_paths(&files)?)))
}

#[cfg(not(target_arch = "wasm32"))]
fn try_cached_system_mono() -> Option<(Option<String>, Vec<PreloadedFont>)> {
    #[cfg_attr(not(all(unix, not(target_vendor = "apple"), not(target_os = "android"))), allow(unused_mut))]
    let mut preferred_family = None;
    let mut paths = Vec::new();
    #[cfg(all(unix, not(target_vendor = "apple"), not(target_os = "android")))]
    if let Some((family, files)) = super::fontconfig::try_cached_monospace()? {
        preferred_family = Some(family);
        paths.extend(files);
    }
    #[cfg(target_os = "android")]
    for path in super::android::try_cached_monospace_files()? {
        if !paths.contains(&path) {
            paths.push(path);
        }
    }
    let fallback_paths = platform::try_cached_family_files(SYSTEM_MONO_FAMILIES)?;
    for path in fallback_paths.into_iter().take(12) {
        if !paths.contains(&path) {
            paths.push(path);
        }
    }
    let entries = blobs::try_cached_paths(&paths)?;
    Some((preferred_family, entries))
}

#[cfg(target_arch = "wasm32")]
fn try_cached_system_mono() -> Option<(Option<String>, Vec<PreloadedFont>)> {
    Some((None, Vec::new()))
}

impl TextSystem {
    pub(super) fn apply_cached_cjk_entries(&mut self, entries: Vec<PreloadedFont>) -> bool {
        let files_before = self.font_files.len();
        let changed = self.register_cjk_entries(entries) || self.font_files.len() > files_before;
        if changed {
            self.drop_shaped();
        }
        changed
    }

    pub(super) fn load_script_fallback_maybe_async(&mut self, index: usize, ch: char, locale: Option<&str>) {
        let needs_mono = self.mono_scripts.is_none()
            && matches!(fallback::SCRIPT_FONTS[index].script, b"Arab" | b"Hebr");
        let cached_script = try_cached_fallback_entries(&[ch], locale, 16);
        let cached_mono = if needs_mono {
            try_cached_family_entries(fallback::MONO_SCRIPT_FAMILIES)
        } else {
            Some(Vec::new())
        };
        if let (Some(entries), Some(mono_entries)) = (cached_script, cached_mono) {
            let files_before = self.font_files.len();
            let mut changed = self.register_script_entries(index, entries);
            if needs_mono {
                load_preloaded(&mut self.font_cx.collection, &mut self.family_aliases, &mut self.font_files, mono_entries);
                let present = present_families(&mut self.font_cx.collection, &self.family_aliases, fallback::MONO_SCRIPT_FAMILIES);
                changed |= !present.is_empty();
                self.mono_scripts = Some(present);
                self.fallbacks.async_load.mark_mono_scripts_loaded();
            }
            if changed || self.font_files.len() > files_before {
                self.drop_shaped();
            }
            return;
        }
        #[cfg(not(target_arch = "wasm32"))]
        if self.fallbacks.async_load.is_enabled() {
            let also_mono_scripts = needs_mono && self.fallbacks.async_load.mark_mono_scripts_pending();
            self.fallbacks.async_load.enqueue(FallbackJob::Script {
                index,
                sample: ch,
                locale: locale.map(str::to_owned),
                also_mono_scripts,
            });
            return;
        }
        let files_before = self.font_files.len();
        let fonts = &fallback::SCRIPT_FONTS[index];
        // The whole family, so a medium label takes its Semibold and a heading its Bold.
        let files = super::platform::fallback_family_files(&[ch], locale);
        let added = super::load_files(
            &mut self.font_cx.collection,
            &mut self.family_aliases,
            &mut self.font_files,
            files.into_iter().take(16),
        );
        self.append_script_fallbacks(fonts.script, &added);
        let mut changed = !added.is_empty();
        if needs_mono {
            let present = super::load_families(
                &mut self.font_cx.collection,
                &mut self.family_aliases,
                &mut self.font_files,
                fallback::MONO_SCRIPT_FAMILIES,
            );
            changed |= !present.is_empty();
            self.mono_scripts = Some(present);
            self.fallbacks.async_load.mark_mono_scripts_loaded();
        }
        if changed || self.font_files.len() > files_before {
            self.drop_shaped();
        }
    }

    pub(super) fn load_cjk_fallback_maybe_async(&mut self, cjk: Vec<char>, locale: Option<&str>, cjk_done: bool) {
        self.fallbacks.asked.extend(cjk.iter().copied());
        if !cjk_done {
            self.fallbacks.cjk.push(locale.map(str::to_owned));
        }
        if let Some(entries) = try_cached_fallback_entries(&cjk, locale, 16) {
            self.apply_cached_cjk_entries(entries);
            return;
        }
        #[cfg(not(target_arch = "wasm32"))]
        if self.fallbacks.async_load.is_enabled() {
            self.fallbacks.async_load.enqueue(FallbackJob::Cjk {
                chars: cjk,
                locale: locale.map(str::to_owned),
            });
            return;
        }
        let files_before = self.font_files.len();
        let files = super::platform::fallback_family_files(&cjk, locale);
        let added = super::load_files(
            &mut self.font_cx.collection,
            &mut self.family_aliases,
            &mut self.font_files,
            files.into_iter().take(16),
        );
        if self.record_system_cjk_ids(added) || self.font_files.len() > files_before {
            self.drop_shaped();
        }
    }

    #[cfg(not(windows))]
    pub(super) fn load_symbol_families_maybe_async(&mut self, emoji_wanted: bool) -> bool {
        if self.fallbacks.symbols {
            return true;
        }
        if self.fallbacks.async_load.symbols_pending() {
            if emoji_wanted {
                self.fallbacks.async_load.emoji_wanted_with_symbols = true;
            }
            return false;
        }
        #[cfg(target_vendor = "apple")]
        let query_names = if self.fallbacks.slot_fallback {
            &SYMBOL_FAMILIES[super::SLOT_FALLBACK_FAMILIES.len()..]
        } else {
            SYMBOL_FAMILIES
        };
        #[cfg(not(target_vendor = "apple"))]
        let query_names = SYMBOL_FAMILIES;
        let cached_entries = try_cached_family_entries(query_names);
        #[cfg(all(unix, not(target_vendor = "apple")))]
        let cached_emoji = try_cached_fallback_emoji();
        #[cfg(all(unix, not(target_vendor = "apple")))]
        let ready = cached_entries.is_some() && cached_emoji.is_some();
        #[cfg(not(all(unix, not(target_vendor = "apple"))))]
        let ready = cached_entries.is_some();
        if ready && let Some(entries) = cached_entries {
            let files_before = self.font_files.len();
            let sym_before = self.symbol_families.len();
            let emoji_before = self.emoji;
            self.fallbacks.symbols = true;
            self.fallbacks.async_load.mark_symbols_loaded();
            load_preloaded(&mut self.font_cx.collection, &mut self.family_aliases, &mut self.font_files, entries);
            #[cfg(target_vendor = "apple")]
            for name in present_families(&mut self.font_cx.collection, &self.family_aliases, SYMBOL_FAMILIES) {
                self.push_symbol_family(name, false);
            }
            #[cfg(not(target_vendor = "apple"))]
            {
                self.symbol_families = present_families(&mut self.font_cx.collection, &self.family_aliases, SYMBOL_FAMILIES);
                self.emoji = self.symbol_families.iter().copied().find(|f| f.contains("Emoji"));
                #[cfg(all(unix, not(target_vendor = "apple")))]
                if self.emoji.is_none()
                    && let Some(Some((family, emoji_entries))) = cached_emoji
                {
                    self.add_fallback_emoji_preloaded(&family, emoji_entries);
                }
            }
            if self.font_files.len() > files_before
                || self.symbol_families.len() > sym_before
                || self.emoji != emoji_before
            {
                self.drop_shaped();
            }
            return true;
        }
        #[cfg(not(target_arch = "wasm32"))]
        if self.fallbacks.async_load.is_enabled() {
            if self.fallbacks.async_load.mark_symbols_pending(emoji_wanted) {
                self.fallbacks.async_load.enqueue(FallbackJob::Symbols {
                    #[cfg(target_vendor = "apple")]
                    skip_slot_prefix: self.fallbacks.slot_fallback,
                });
            }
            return false;
        }
        let files_before = self.font_files.len();
        let sym_before = self.symbol_families.len();
        let emoji_before = self.emoji;
        self.load_symbol_families();
        self.fallbacks.async_load.mark_symbols_loaded();
        if self.font_files.len() > files_before
            || self.symbol_families.len() > sym_before
            || self.emoji != emoji_before
        {
            self.drop_shaped();
        }
        true
    }

    pub(super) fn load_emoji_maybe_async(&mut self) -> bool {
        #[cfg(not(any(windows, target_vendor = "apple")))]
        {
            let loaded = self.load_symbol_families_maybe_async(true);
            if loaded {
                self.fallbacks.asked.insert('\u{FE0F}');
            }
            loaded
        }
        #[cfg(any(windows, target_vendor = "apple"))]
        {
            if self.fallbacks.async_load.emoji_pending() {
                return false;
            }
            #[cfg(target_vendor = "apple")]
            let names = super::EMOJI_FAMILIES;
            #[cfg(windows)]
            let names = SYMBOL_FAMILIES;
            if let Some(entries) = try_cached_family_entries(names) {
                let files_before = self.font_files.len();
                let sym_before = self.symbol_families.len();
                let emoji_before = self.emoji;
                self.fallbacks.asked.insert('\u{FE0F}');
                self.fallbacks.async_load.mark_emoji_loaded();
                #[cfg(target_vendor = "apple")]
                {
                    load_preloaded(&mut self.font_cx.collection, &mut self.family_aliases, &mut self.font_files, entries);
                    for name in present_families(&mut self.font_cx.collection, &self.family_aliases, super::EMOJI_FAMILIES) {
                        self.push_symbol_family(name, true);
                    }
                }
                #[cfg(windows)]
                self.add_symbol_entries(entries);
                if self.font_files.len() > files_before
                    || self.symbol_families.len() > sym_before
                    || self.emoji != emoji_before
                {
                    self.drop_shaped();
                }
                return true;
            }
            if self.fallbacks.async_load.is_enabled() {
                if self.fallbacks.async_load.mark_emoji_pending() {
                    self.fallbacks.async_load.enqueue(FallbackJob::Emoji);
                }
                return false;
            }
            let files_before = self.font_files.len();
            let sym_before = self.symbol_families.len();
            let emoji_before = self.emoji;
            self.fallbacks.asked.insert('\u{FE0F}');
            #[cfg(windows)]
            self.add_symbol_files(super::direct_write::family_files(SYMBOL_FAMILIES));
            #[cfg(target_vendor = "apple")]
            self.load_emoji_family();
            self.fallbacks.async_load.mark_emoji_loaded();
            if self.font_files.len() > files_before
                || self.symbol_families.len() > sym_before
                || self.emoji != emoji_before
            {
                self.drop_shaped();
            }
            true
        }
    }

    pub(super) fn load_math_maybe_async(&mut self) -> bool {
        if self.math.is_some() {
            return true;
        }
        if self.fallbacks.async_load.math_pending() {
            return false;
        }
        if let Some(entries) = try_cached_family_entries(fallback::MATH_FAMILIES) {
            let files_before = self.font_files.len();
            load_preloaded(&mut self.font_cx.collection, &mut self.family_aliases, &mut self.font_files, entries);
            let present = present_families(&mut self.font_cx.collection, &self.family_aliases, fallback::MATH_FAMILIES);
            let changed = !present.is_empty() || self.font_files.len() > files_before;
            self.math = Some(present);
            self.fallbacks.async_load.mark_math_loaded();
            if changed {
                self.drop_shaped();
            }
            return true;
        }
        #[cfg(not(target_arch = "wasm32"))]
        if self.fallbacks.async_load.is_enabled() {
            if self.fallbacks.async_load.mark_math_pending() {
                self.fallbacks.async_load.enqueue(FallbackJob::Math);
            }
            return false;
        }
        let files_before = self.font_files.len();
        let present = super::load_families(
            &mut self.font_cx.collection,
            &mut self.family_aliases,
            &mut self.font_files,
            fallback::MATH_FAMILIES,
        );
        let changed = !present.is_empty() || self.font_files.len() > files_before;
        self.math = Some(present);
        self.fallbacks.async_load.mark_math_loaded();
        if changed {
            self.drop_shaped();
        }
        true
    }

    pub(super) fn load_missing_chars_maybe_async(
        &mut self,
        missing: Vec<char>,
        locale: Option<&str>,
        #[cfg(windows)] windows_text_symbols: bool,
    ) {
        #[cfg(windows)]
        if windows_text_symbols {
            self.fallbacks.text_symbols = true;
        }
        self.fallbacks.asked.extend(missing.iter().copied());
        let cached_chars = try_cached_fallback_entries(&missing, locale, usize::MAX);
        #[cfg(windows)]
        let cached_text = if windows_text_symbols {
            try_cached_family_entries(&WINDOWS_TEXT_SYMBOLS)
        } else {
            Some(Vec::new())
        };
        #[cfg(windows)]
        let ready = cached_chars.is_some() && cached_text.is_some();
        #[cfg(not(windows))]
        let ready = cached_chars.is_some();
        if ready && let Some(entries) = cached_chars {
            let files_before = self.font_files.len();
            let sym_before = self.symbol_families.len();
            #[cfg(windows)]
            if windows_text_symbols && let Some(text_entries) = cached_text {
                self.add_symbol_entries(text_entries);
                let (mut text, rest): (Vec<_>, Vec<_>) = self
                    .symbol_families
                    .drain(..)
                    .partition(|f| WINDOWS_TEXT_SYMBOLS.contains(f));
                text.sort_by_key(|f| WINDOWS_TEXT_SYMBOLS.iter().position(|n| n == f));
                self.symbol_families = text.into_iter().chain(rest).collect();
            }
            self.add_symbol_entries(entries);
            if self.symbol_families.len() > sym_before || self.font_files.len() > files_before {
                self.drop_shaped();
            }
            return;
        }
        #[cfg(not(target_arch = "wasm32"))]
        if self.fallbacks.async_load.is_enabled() {
            self.fallbacks.async_load.enqueue(FallbackJob::MissingChars {
                chars: missing,
                locale: locale.map(str::to_owned),
                #[cfg(windows)]
                windows_text_symbols,
            });
            return;
        }
        let files_before = self.font_files.len();
        let sym_before = self.symbol_families.len();
        #[cfg(windows)]
        if windows_text_symbols {
            self.add_symbol_files(super::direct_write::family_files(&WINDOWS_TEXT_SYMBOLS));
            let (mut text, rest): (Vec<_>, Vec<_>) = self
                .symbol_families
                .drain(..)
                .partition(|f| WINDOWS_TEXT_SYMBOLS.contains(f));
            text.sort_by_key(|f| WINDOWS_TEXT_SYMBOLS.iter().position(|n| n == f));
            self.symbol_families = text.into_iter().chain(rest).collect();
        }
        self.add_symbol_files(super::platform::fallback_family_files(&missing, locale));
        if self.symbol_families.len() > sym_before || self.font_files.len() > files_before {
            self.drop_shaped();
        }
    }

    pub(crate) fn load_system_mono_maybe_async(&mut self) -> &[String] {
        if self.system_mono.is_some() {
            return self.system_mono.as_deref().unwrap_or_default();
        }
        if !system_fonts_enabled() {
            self.system_mono = Some(Vec::new());
            return self.system_mono.as_deref().unwrap_or_default();
        }
        if let Some((preferred_family, entries)) = try_cached_system_mono() {
            let files_before = self.font_files.len();
            let added = load_preloaded(&mut self.font_cx.collection, &mut self.family_aliases, &mut self.font_files, entries);
            let mut names = Vec::new();
            if let Some(family) = preferred_family {
                self.family_aliases.record_requested(&mut self.font_cx.collection, &family, &added);
                names.push(family);
            }
            #[cfg(target_os = "android")]
            for id in added {
                if let Some(name) = self.font_cx.collection.family_name(id)
                    && !names.iter().any(|n| n == name)
                {
                    names.push(name.to_owned());
                }
            }
            #[cfg(not(target_os = "android"))]
            let _ = added;
            for name in super::SYSTEM_MONO_FAMILIES {
                if !names.iter().any(|n| n == name) {
                    names.push((*name).to_owned());
                }
            }
            names.retain(|name| self.family_aliases.resolve_id(&mut self.font_cx.collection, name).is_some());
            let changed = !names.is_empty() || self.font_files.len() > files_before;
            self.system_mono = Some(names);
            self.fallbacks.async_load.mark_system_mono_loaded();
            if changed {
                self.drop_shaped();
            }
            return self.system_mono.as_deref().unwrap_or_default();
        }
        #[cfg(not(target_arch = "wasm32"))]
        if self.fallbacks.async_load.is_enabled() {
            if self.fallbacks.async_load.mark_system_mono_pending() {
                self.fallbacks.async_load.enqueue(FallbackJob::SystemMono);
            }
            return &[];
        }
        let _fallback = crate::profile::TextStageScope::enter(crate::profile::TextStage::SystemFallback);
        let files_before = self.font_files.len();
        let names = super::load_system_mono(&mut self.font_cx.collection, &mut self.family_aliases, &mut self.font_files);
        let changed = !names.is_empty() || self.font_files.len() > files_before;
        self.system_mono = Some(names);
        self.fallbacks.async_load.mark_system_mono_loaded();
        if changed {
            self.drop_shaped();
        }
        self.system_mono.as_deref().unwrap_or_default()
    }

    pub(crate) fn load_installed_maybe_async(&mut self, list: &str, emoji_mode: bool) {
        if !system_fonts_enabled() {
            return;
        }
        let parsed = if emoji_mode {
            super::emoji_family_list(list)
        } else {
            super::css_or_named(list)
        };
        let names: Vec<String> = parsed
            .into_iter()
            .filter_map(|f| match f {
                parley::FontFamilyName::Named(name) => Some(name.into_owned()),
                parley::FontFamilyName::Generic(_) => None,
            })
            .collect();
        let mut changed = false;
        for name in names {
            if self.family_aliases.resolve_id(&mut self.font_cx.collection, &name).is_some()
                || !self.installed.insert(name.to_lowercase())
            {
                continue;
            }
            if let Some(entries) = try_cached_family_entries(&[name.as_str()]) {
                let files_before = self.font_files.len();
                let added = load_preloaded(
                    &mut self.font_cx.collection,
                    &mut self.family_aliases,
                    &mut self.font_files,
                    entries,
                );
                let aliased = self.family_aliases.record_requested(&mut self.font_cx.collection, &name, &added);
                changed |= !added.is_empty() || aliased || self.font_files.len() > files_before;
                continue;
            }
            #[cfg(not(target_arch = "wasm32"))]
            if self.fallbacks.async_load.is_enabled() {
                self.fallbacks.async_load.enqueue(FallbackJob::InstalledFamily { name });
                continue;
            }
            let files_before = self.font_files.len();
            let added = super::load_files(
                &mut self.font_cx.collection,
                &mut self.family_aliases,
                &mut self.font_files,
                super::installed_family_files(&name),
            );
            let aliased = self.family_aliases.record_requested(&mut self.font_cx.collection, &name, &added);
            changed |= !added.is_empty() || aliased || self.font_files.len() > files_before;
        }
        if changed {
            self.sync_cjk_fallbacks();
            self.drop_shaped();
        }
    }
}
