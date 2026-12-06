//! Cached-hit and async-dispatch bridges for system fallback font loading.
//!
//! Each entry point first checks whether the needed platform resolution and memory-mapped blobs
//! are already cached in memory (e.g. warmed by `prewarm_system_fonts()`), registering them
//! synchronously with zero fontconfig/OS queries and zero file I/O. On a cache miss, live
//! windows with async fallbacks enabled dispatch a background job and return immediately;
//! headless runs, snapshots, and `measure` stay synchronous and deterministic.

#[cfg(any(windows, all(test, not(target_arch = "wasm32"))))]
use parley::fontique::Attributes;

use crate::TextSystem;
use crate::fonts::fallback;

use super::async_load::{FallbackSlot, PreloadedFont};
#[cfg(not(target_arch = "wasm32"))]
use super::async_load::FallbackJob;
#[cfg(any(windows, all(test, not(target_arch = "wasm32"))))]
use super::async_load::WINDOWS_TEXT_SYMBOLS;
#[cfg(any(windows, all(test, not(target_arch = "wasm32"))))]
use super::windows_fast_path::{
    self, MsyhEffect, MsyhEvent, MsyhWeights, SegoeEffect, SegoeEvent, SegoeStyles, step_msyh,
    step_segoe,
};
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
            self.drop_shaped_if_unresolved();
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
                self.fallbacks.async_load.mark_loaded(FallbackSlot::MonoScripts);
            }
            if changed || self.font_files.len() > files_before {
                self.drop_shaped_if_unresolved();
            }
            return;
        }
        #[cfg(not(target_arch = "wasm32"))]
        if self.fallbacks.async_load.is_enabled() {
            self.has_unresolved_fallback = true;
            let also_mono_scripts = needs_mono && self.fallbacks.async_load.mark_pending(FallbackSlot::MonoScripts);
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
            self.fallbacks.async_load.mark_loaded(FallbackSlot::MonoScripts);
        }
        if changed || self.font_files.len() > files_before {
            self.drop_shaped_if_unresolved();
        }
    }

    pub(super) fn load_cjk_fallback_maybe_async(
        &mut self,
        #[cfg_attr(not(any(windows, all(test, not(target_arch = "wasm32")))), allow(unused_mut))]
        mut cjk: Vec<char>,
        locale: Option<&str>,
        cjk_done: bool,
        #[cfg(any(windows, all(test, not(target_arch = "wasm32"))))] cjk_weights: MsyhWeights,
        #[cfg(any(windows, all(test, not(target_arch = "wasm32"))))] attributes: Attributes,
    ) {
        #[cfg(any(windows, all(test, not(target_arch = "wasm32"))))]
        let win_fast = self
            .windows_fast_path_dir()
            .filter(|_| windows_fast_path::is_simplified_chinese_locale(locale));
        #[cfg(any(windows, all(test, not(target_arch = "wasm32"))))]
        let msyh_effect = win_fast.as_ref().map(|_| {
            step_msyh(&mut self.fallbacks.windows_fast.msyh, MsyhEvent::Request(cjk_weights))
        });
        #[cfg(any(windows, all(test, not(target_arch = "wasm32"))))]
        if matches!(msyh_effect, Some(MsyhEffect::HoldBack)) {
            return;
        }
        self.fallbacks.asked.extend(cjk.iter().copied());
        if !cjk_done {
            self.fallbacks.cjk.push(locale.map(str::to_owned));
        }
        #[cfg(any(windows, all(test, not(target_arch = "wasm32"))))]
        if let Some(fonts_dir) = win_fast {
            match msyh_effect {
                Some(MsyhEffect::Load(needed_msyh)) => {
                    if let Some(entries) =
                        windows_fast_path::try_cached_msyh_entries_in(&fonts_dir, needed_msyh)
                    {
                        self.apply_msyh_entries_and_filter(
                            entries,
                            needed_msyh,
                            &mut cjk,
                            attributes,
                        );
                        if cjk.is_empty() {
                            return;
                        }
                    } else if self.fallbacks.async_load.is_enabled() {
                        step_msyh(
                            &mut self.fallbacks.windows_fast.msyh,
                            MsyhEvent::Enqueue(needed_msyh),
                        );
                        self.fallbacks.async_load.enqueue(FallbackJob::Cjk {
                            chars: cjk,
                            locale: locale.map(str::to_owned),
                            msyh_weights: needed_msyh,
                            windows_fonts_dir: Some(fonts_dir),
                        });
                        return;
                    } else {
                        let entries =
                            windows_fast_path::load_msyh_entries_in(&fonts_dir, needed_msyh);
                        self.apply_msyh_entries_and_filter(
                            entries,
                            needed_msyh,
                            &mut cjk,
                            attributes,
                        );
                        if cjk.is_empty() {
                            return;
                        }
                    }
                }
                Some(MsyhEffect::AlreadyLoaded) if self.fallbacks.windows_fast.msyh.used() => {
                    // Another Simplified Chinese locale key (e.g. `zh-SG` after `zh-CN`) can
                    // arrive while YaHei is already loaded: filter covered characters before
                    // falling through to DirectWrite.
                    self.filter_covered_system_cjk(&mut cjk, attributes);
                    if cjk.is_empty() {
                        return;
                    }
                }
                _ => {}
            }
        }
        if let Some(entries) = try_cached_fallback_entries(&cjk, locale, 16) {
            self.apply_cached_cjk_entries(entries);
            return;
        }
        #[cfg(not(target_arch = "wasm32"))]
        if self.fallbacks.async_load.is_enabled() {
            self.has_unresolved_fallback = true;
            self.fallbacks.async_load.enqueue(FallbackJob::Cjk {
                chars: cjk,
                locale: locale.map(str::to_owned),
                #[cfg(any(windows, all(test, not(target_arch = "wasm32"))))]
                msyh_weights: MsyhWeights::NONE,
                #[cfg(any(windows, all(test, not(target_arch = "wasm32"))))]
                windows_fonts_dir: None,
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
            self.drop_shaped_if_unresolved();
        }
    }

    #[cfg(not(windows))]
    pub(super) fn load_symbol_families_maybe_async(&mut self, emoji_wanted: bool) -> bool {
        if self.fallbacks.symbols {
            return true;
        }
        if self.fallbacks.async_load.is_pending(FallbackSlot::Symbols) {
            self.has_unresolved_fallback = true;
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
            self.fallbacks.async_load.mark_loaded(FallbackSlot::Symbols);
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
                self.drop_shaped_if_unresolved();
            }
            return true;
        }
        #[cfg(not(target_arch = "wasm32"))]
        if self.fallbacks.async_load.is_enabled() {
            self.has_unresolved_fallback = true;
            if emoji_wanted {
                self.fallbacks.async_load.emoji_wanted_with_symbols = true;
            }
            if self.fallbacks.async_load.mark_pending(FallbackSlot::Symbols) {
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
        self.fallbacks.async_load.mark_loaded(FallbackSlot::Symbols);
        if self.font_files.len() > files_before
            || self.symbol_families.len() > sym_before
            || self.emoji != emoji_before
        {
            self.drop_shaped_if_unresolved();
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
            if self.fallbacks.async_load.is_pending(FallbackSlot::Emoji) {
                self.has_unresolved_fallback = true;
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
                self.fallbacks.async_load.mark_loaded(FallbackSlot::Emoji);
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
                    self.drop_shaped_if_unresolved();
                }
                return true;
            }
            if self.fallbacks.async_load.is_enabled() {
                self.has_unresolved_fallback = true;
                if self.fallbacks.async_load.mark_pending(FallbackSlot::Emoji) {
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
            self.fallbacks.async_load.mark_loaded(FallbackSlot::Emoji);
            if self.font_files.len() > files_before
                || self.symbol_families.len() > sym_before
                || self.emoji != emoji_before
            {
                self.drop_shaped_if_unresolved();
            }
            true
        }
    }

    pub(super) fn load_math_maybe_async(&mut self) -> bool {
        if self.math.is_some() {
            return true;
        }
        if self.fallbacks.async_load.is_pending(FallbackSlot::Math) {
            self.has_unresolved_fallback = true;
            return false;
        }
        if let Some(entries) = try_cached_family_entries(fallback::MATH_FAMILIES) {
            let files_before = self.font_files.len();
            load_preloaded(&mut self.font_cx.collection, &mut self.family_aliases, &mut self.font_files, entries);
            let present = present_families(&mut self.font_cx.collection, &self.family_aliases, fallback::MATH_FAMILIES);
            let changed = !present.is_empty() || self.font_files.len() > files_before;
            self.math = Some(present);
            self.fallbacks.async_load.mark_loaded(FallbackSlot::Math);
            if changed {
                self.drop_shaped_if_unresolved();
            }
            return true;
        }
        #[cfg(not(target_arch = "wasm32"))]
        if self.fallbacks.async_load.is_enabled() {
            self.has_unresolved_fallback = true;
            if self.fallbacks.async_load.mark_pending(FallbackSlot::Math) {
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
        self.fallbacks.async_load.mark_loaded(FallbackSlot::Math);
        if changed {
            self.drop_shaped_if_unresolved();
        }
        true
    }

    pub(super) fn load_missing_chars_maybe_async(
        &mut self,
        #[cfg_attr(not(any(windows, all(test, not(target_arch = "wasm32")))), allow(unused_mut))]
        mut missing: Vec<char>,
        locale: Option<&str>,
        #[cfg(any(windows, all(test, not(target_arch = "wasm32"))))] segoe_styles: SegoeStyles,
        #[cfg(any(windows, all(test, not(target_arch = "wasm32"))))] attributes: Attributes,
    ) {
        #[cfg(any(windows, all(test, not(target_arch = "wasm32"))))]
        let win_fast_dir = self.windows_fast_path_dir();
        #[cfg(any(windows, all(test, not(target_arch = "wasm32"))))]
        let windows_text_symbols = if let Some(fonts_dir) = win_fast_dir.as_ref() {
            let needs_text_symbols = windows_fast_path::needs_windows_text_symbols(&missing);
            let effect = step_segoe(
                &mut self.fallbacks.windows_fast.segoe,
                SegoeEvent::Request {
                    styles: segoe_styles,
                    needs_text_symbols,
                    text_symbols_loaded: self.fallbacks.text_symbols,
                },
            );
            match effect {
                SegoeEffect::HoldBack => return,
                SegoeEffect::Load { styles: needed_segoe, allow_text_symbols } => {
                    if let Some(entries) =
                        windows_fast_path::try_cached_segoe_entries_in(fonts_dir, needed_segoe)
                    {
                        self.apply_segoe_entries_and_filter(
                            entries,
                            needed_segoe,
                            &mut missing,
                            attributes,
                        );
                        if missing.is_empty() {
                            return;
                        }
                    } else if self.fallbacks.async_load.is_enabled() {
                        self.fallbacks.asked.extend(missing.iter().copied());
                        step_segoe(
                            &mut self.fallbacks.windows_fast.segoe,
                            SegoeEvent::Enqueue {
                                styles: needed_segoe,
                                with_text_symbols: allow_text_symbols,
                            },
                        );
                        self.fallbacks.async_load.enqueue(FallbackJob::MissingChars {
                            chars: missing,
                            locale: locale.map(str::to_owned),
                            windows_text_symbols: allow_text_symbols,
                            windows_segoe_styles: needed_segoe,
                            windows_fonts_dir: Some(fonts_dir.clone()),
                        });
                        return;
                    } else {
                        let entries =
                            windows_fast_path::load_segoe_entries_in(fonts_dir, needed_segoe);
                        self.apply_segoe_entries_and_filter(
                            entries,
                            needed_segoe,
                            &mut missing,
                            attributes,
                        );
                        if missing.is_empty() {
                            return;
                        }
                    }
                }
                SegoeEffect::AlreadyLoaded | SegoeEffect::Settled { .. } => {}
            }
            let text_symbols = !self.fallbacks.text_symbols
                && !self.fallbacks.windows_fast.segoe.text_symbols_pending()
                && windows_fast_path::needs_windows_text_symbols(&missing);
            if text_symbols {
                self.fallbacks.text_symbols = true;
            }
            text_symbols
        } else {
            false
        };
        self.fallbacks.asked.extend(missing.iter().copied());
        let cached_chars = try_cached_fallback_entries(&missing, locale, usize::MAX);
        #[cfg(any(windows, all(test, not(target_arch = "wasm32"))))]
        let cached_text = if windows_text_symbols {
            try_cached_family_entries(&WINDOWS_TEXT_SYMBOLS)
        } else {
            Some(Vec::new())
        };
        #[cfg(any(windows, all(test, not(target_arch = "wasm32"))))]
        let ready = cached_chars.is_some() && cached_text.is_some();
        #[cfg(not(any(windows, all(test, not(target_arch = "wasm32")))))]
        let ready = cached_chars.is_some();
        if ready && let Some(entries) = cached_chars {
            let files_before = self.font_files.len();
            let sym_before = self.symbol_families.len();
            #[cfg(any(windows, all(test, not(target_arch = "wasm32"))))]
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
                self.drop_shaped_if_unresolved();
            }
            return;
        }
        #[cfg(not(target_arch = "wasm32"))]
        if self.fallbacks.async_load.is_enabled() {
            self.has_unresolved_fallback = true;
            self.fallbacks.async_load.enqueue(FallbackJob::MissingChars {
                chars: missing,
                locale: locale.map(str::to_owned),
                #[cfg(any(windows, all(test, not(target_arch = "wasm32"))))]
                windows_text_symbols,
                #[cfg(any(windows, all(test, not(target_arch = "wasm32"))))]
                windows_segoe_styles: SegoeStyles::NONE,
                #[cfg(any(windows, all(test, not(target_arch = "wasm32"))))]
                windows_fonts_dir: win_fast_dir,
            });
            return;
        }
        let files_before = self.font_files.len();
        let sym_before = self.symbol_families.len();
        #[cfg(any(windows, all(test, not(target_arch = "wasm32"))))]
        if windows_text_symbols {
            self.add_symbol_files(super::platform::family_files(&WINDOWS_TEXT_SYMBOLS));
            let (mut text, rest): (Vec<_>, Vec<_>) = self
                .symbol_families
                .drain(..)
                .partition(|f| WINDOWS_TEXT_SYMBOLS.contains(f));
            text.sort_by_key(|f| WINDOWS_TEXT_SYMBOLS.iter().position(|n| n == f));
            self.symbol_families = text.into_iter().chain(rest).collect();
        }
        self.add_symbol_files(super::platform::fallback_family_files(&missing, locale));
        if self.symbol_families.len() > sym_before || self.font_files.len() > files_before {
            self.drop_shaped_if_unresolved();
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
            self.fallbacks.async_load.mark_loaded(FallbackSlot::SystemMono);
            if changed {
                self.drop_shaped_if_unresolved();
            }
            return self.system_mono.as_deref().unwrap_or_default();
        }
        #[cfg(not(target_arch = "wasm32"))]
        if self.fallbacks.async_load.is_enabled() {
            self.has_unresolved_fallback = true;
            if self.fallbacks.async_load.mark_pending(FallbackSlot::SystemMono) {
                self.fallbacks.async_load.enqueue(FallbackJob::SystemMono);
            }
            return &[];
        }
        let _fallback = crate::profile::TextStageScope::enter(crate::profile::TextStage::SystemFallback);
        let files_before = self.font_files.len();
        let names = super::load_system_mono(&mut self.font_cx.collection, &mut self.family_aliases, &mut self.font_files);
        let changed = !names.is_empty() || self.font_files.len() > files_before;
        self.system_mono = Some(names);
        self.fallbacks.async_load.mark_loaded(FallbackSlot::SystemMono);
        if changed {
            self.drop_shaped_if_unresolved();
        }
        self.system_mono.as_deref().unwrap_or_default()
    }

    pub(crate) fn load_installed_maybe_async(&mut self, list: &str, emoji_mode: bool) {
        if !system_fonts_enabled() {
            return;
        }
        if !emoji_mode && self.installed_lists.contains(list) {
            return;
        }
        #[cfg(test)]
        if !emoji_mode {
            self.installed_list_parses = self.installed_list_parses.saturating_add(1);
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
                self.has_unresolved_fallback = true;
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
        if !emoji_mode && self.installed_lists.len() < 512 {
            self.installed_lists.insert(list.to_owned());
        }
        if changed {
            self.sync_cjk_fallbacks();
            self.drop_shaped_if_unresolved();
        }
    }
}
