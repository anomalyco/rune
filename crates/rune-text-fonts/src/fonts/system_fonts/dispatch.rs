//! Cached-hit and async-dispatch bridges for system fallback font loading.
//!
//! Each entry point first checks whether the needed platform resolution and memory-mapped blobs
//! are already cached in memory (e.g. warmed by `prewarm_system_fonts()`), registering them
//! synchronously with zero fontconfig/OS queries and zero file I/O. On a cache miss, live
//! windows with async fallbacks enabled dispatch a background job and return immediately;
//! headless runs, snapshots, and `measure` stay synchronous and deterministic.

use std::path::PathBuf;

#[cfg(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
use crate::fonts::locale::Attributes;

use crate::fonts::FontState;
use crate::fonts::fallback;

#[cfg(not(target_arch = "wasm32"))]
use super::async_load::{CjkJob, CjkResult, FallbackJob, FallbackResult, MissingCharsJob, MissingCharsResult};
use super::async_load::{FallbackSlot, PendingJobKey, PreloadedFont};
#[cfg(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
use super::async_load::WINDOWS_TEXT_SYMBOLS;
#[cfg(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
use super::windows_fast_path::{
    self, MsyhEffect, MsyhEvent, MsyhWeights, SegoeEffect, SegoeEvent, SegoeStyles, step_msyh,
    step_segoe,
};
use super::{FontSource, SYMBOL_FAMILIES, SYSTEM_MONO_FAMILIES};
#[cfg(not(target_arch = "wasm32"))]
use super::{blobs, platform};

/// Builds an empty completion result for an aborted or panicked async fallback job so every
/// acknowledged request settles its pending slot/script/Windows fast-path state.
#[cfg(not(target_arch = "wasm32"))]
pub fn empty_fallback_result(job: &FallbackJob) -> FallbackResult {
    match job {
        #[cfg(not(windows))]
        FallbackJob::Symbols { .. } => FallbackResult::Symbols { entries: Vec::new() },
        FallbackJob::Emoji => FallbackResult::Emoji {
            entries: Vec::new(),
            #[cfg(all(unix, not(target_vendor = "apple")))]
            fallback: None,
        },
        FallbackJob::Math => FallbackResult::Math { entries: Vec::new() },
        FallbackJob::Script { index, also_mono_scripts, .. } => FallbackResult::Script {
            index: *index,
            entries: Vec::new(),
            mono_entries: also_mono_scripts.then(|| Vec::new().into_boxed_slice()),
        },
        FallbackJob::Cjk(job) => {
            let _ = job;
            FallbackResult::Cjk(Box::new(CjkResult {
                entries: Vec::new(),
                #[cfg(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
                msyh_entries: Vec::new(),
                #[cfg(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
                msyh_weights: job.msyh_weights,
            }))
        }
        FallbackJob::MissingChars(job) => {
            let _ = job;
            FallbackResult::MissingChars(Box::new(MissingCharsResult {
                entries: Vec::new(),
                #[cfg(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
                windows_text_entries: None,
                #[cfg(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
                windows_text_symbols_checked: job.windows_text_symbols,
                #[cfg(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
                windows_segoe_entries: Vec::new(),
                #[cfg(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
                windows_segoe_styles: job.windows_segoe_styles,
            }))
        }
        FallbackJob::SystemMono => FallbackResult::SystemMono { preferred_family: None, entries: Vec::new() },
        #[cfg(target_vendor = "apple")]
        FallbackJob::SlotFallback => FallbackResult::SlotFallback { entries: Vec::new() },
        FallbackJob::InstalledFamily { name } => FallbackResult::InstalledFamily { name: name.clone(), entries: Vec::new() },
    }
}

#[cfg(not(windows))]
pub fn symbol_query_names(skip_slot_prefix: bool) -> &'static [&'static str] {
    #[cfg(target_vendor = "apple")]
    if skip_slot_prefix { return &SYMBOL_FAMILIES[super::SLOT_FALLBACK_FAMILIES.len()..]; }
    #[cfg(not(target_vendor = "apple"))]
    let _ = skip_slot_prefix;
    SYMBOL_FAMILIES
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown", not(any(test, feature = "test-hooks")))))]
fn push_unique_paths(out: &mut Vec<PathBuf>, paths: impl IntoIterator<Item = PathBuf>) {
    for path in paths { if !out.contains(&path) { out.push(path); } }
}

/// Resolves fallback font files for `SCRIPT_FONTS[index]`, falling back to built-in Windows
/// families if DirectWrite yields no local file even after neutral-locale retries.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown", not(any(test, feature = "test-hooks")))))]
pub fn script_fallback_paths(#[cfg_attr(not(windows), allow(unused_variables))] index: usize, ch: char, locale: Option<&str>) -> Vec<PathBuf> {
    let files: Vec<_> = super::platform::fallback_family_files(&[ch], locale)
        .into_iter()
        .take(16)
        .collect();
    #[cfg(windows)]
    if files.is_empty() {
        let defaults = super::script_fallbacks::windows_script_default_families(
            fallback::SCRIPT_FONTS[index].script,
        );
        if !defaults.is_empty() {
            return super::platform::family_files(defaults).into_iter().take(16).collect();
        }
    }
    files
}

/// Resolves the platform's system monospace font files: optional preferred `(family, files)`
/// (Linux fontconfig `monospace`) plus deduplicated fallback paths.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown", not(any(test, feature = "test-hooks")))))]
pub fn collect_system_mono_paths() -> (Option<(String, Vec<PathBuf>)>, Vec<PathBuf>) {
    #[cfg(all(unix, not(target_vendor = "apple"), not(target_os = "android")))]
    let preferred = super::fontconfig::monospace();
    #[cfg(not(all(unix, not(target_vendor = "apple"), not(target_os = "android"))))]
    let preferred: Option<(String, Vec<PathBuf>)> = None;
    let mut paths = Vec::new();
    #[cfg(target_os = "android")]
    push_unique_paths(&mut paths, super::android::monospace_files());
    push_unique_paths(&mut paths, super::platform::family_files(SYSTEM_MONO_FAMILIES).into_iter().take(12));
    (preferred, paths)
}

#[cfg(not(target_arch = "wasm32"))]
pub fn try_cached_family_entries(names: &[&str]) -> Option<Vec<PreloadedFont>> {
    blobs::try_cached_paths(&platform::try_cached_family_files(names)?)
}
#[cfg(target_arch = "wasm32")]
pub fn try_cached_family_entries(_: &[&str]) -> Option<Vec<PreloadedFont>> { Some(Vec::new()) }

#[cfg(not(target_arch = "wasm32"))]
fn try_cached_fallback_entries(chars: &[char], locale: Option<&str>, cap: usize) -> Option<Vec<PreloadedFont>> {
    let mut paths = platform::try_cached_fallback_family_files(chars, locale)?;
    paths.truncate(cap);
    blobs::try_cached_paths(&paths)
}
#[cfg(target_arch = "wasm32")]
fn try_cached_fallback_entries(_: &[char], _: Option<&str>, _: usize) -> Option<Vec<PreloadedFont>> { Some(Vec::new()) }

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
    if files.is_empty() { return Some(None); }
    Some(Some((String::new(), blobs::try_cached_paths(&files)?)))
}
#[cfg(all(unix, not(target_vendor = "apple"), not(target_os = "android")))]
pub(super) fn fallback_emoji_paths() -> Option<(String, Vec<PathBuf>)> { super::fontconfig::emoji() }
#[cfg(target_os = "android")]
pub(super) fn fallback_emoji_paths() -> Option<(String, Vec<PathBuf>)> {
    let fs = super::android::emoji_files();
    (!fs.is_empty()).then(|| (String::new(), fs))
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
    push_unique_paths(&mut paths, super::android::try_cached_monospace_files()?);
    push_unique_paths(&mut paths, platform::try_cached_family_files(SYSTEM_MONO_FAMILIES)?.into_iter().take(12));
    Some((preferred_family, blobs::try_cached_paths(&paths)?))
}
#[cfg(target_arch = "wasm32")]
fn try_cached_system_mono() -> Option<(Option<String>, Vec<PreloadedFont>)> { Some((None, Vec::new())) }

impl FontState {
    pub fn is_slot_pending(&mut self, slot: FallbackSlot) -> bool {
        let pending = self.fallbacks.async_load.is_pending(slot);
        if pending { self.mark_unresolved_fallback(); }
        pending
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn ensure_async_enabled(&mut self) -> bool {
        if !self.fallbacks.async_load.is_enabled() {
            let Some(waker) = crate::fonts::face_weights::boot_async_fallback_waker() else {
                return false;
            };
            self.set_async_fallback_waker(Some(waker));
        }
        true
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn begin_async(&mut self, slot: Option<FallbackSlot>) -> Option<bool> {
        if !self.ensure_async_enabled() {
            return None;
        }
        self.mark_unresolved_fallback();
        Some(slot.is_none_or(|s| self.fallbacks.async_load.mark_pending(s)))
    }

    /// Runs the shared 3-tier fallback pipeline: memory cache hit -> async worker enqueue ->
    /// synchronous platform load, invalidating unresolved shaped layouts on change.
    pub fn resolve_three_tier<A, T>(
        &mut self,
        slot: Option<FallbackSlot>,
        arg: A,
        cached: Option<T>,
        #[cfg(not(target_arch = "wasm32"))] make_job: impl FnOnce(&mut Self, A) -> FallbackJob,
        sync_load: impl FnOnce(A) -> T,
        apply: impl FnOnce(&mut Self, T) -> bool,
    ) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        { self.resolve_three_tier_with_unresolved(slot, arg, cached, true, make_job, sync_load, apply) }
        #[cfg(target_arch = "wasm32")]
        { self.resolve_three_tier_with_unresolved(slot, arg, cached, true, sync_load, apply) }
    }

    fn resolve_three_tier_with_unresolved<A, T>(
        &mut self,
        #[cfg_attr(all(target_arch = "wasm32", target_os = "unknown", not(any(test, feature = "test-hooks"))), allow(unused_variables))] slot: Option<FallbackSlot>,
        #[cfg_attr(all(target_arch = "wasm32", target_os = "unknown", not(any(test, feature = "test-hooks"))), allow(unused_variables))] arg: A,
        cached: Option<T>,
        #[cfg_attr(all(target_arch = "wasm32", target_os = "unknown", not(any(test, feature = "test-hooks"))), allow(unused_variables))] unresolved: bool,
        #[cfg(not(target_arch = "wasm32"))] make_job: impl FnOnce(&mut Self, A) -> FallbackJob,
        #[cfg_attr(all(target_arch = "wasm32", target_os = "unknown", not(any(test, feature = "test-hooks"))), allow(unused_variables))] sync_load: impl FnOnce(A) -> T,
        apply: impl FnOnce(&mut Self, T) -> bool,
    ) -> bool {
        if let Some(data) = cached {
            self.with_shape_invalidation(|ts| apply(ts, data));
            return true;
        }
        #[cfg(all(target_arch = "wasm32", target_os = "unknown", not(any(test, feature = "test-hooks"))))] { false }
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown", not(any(test, feature = "test-hooks")))))] {
            #[cfg(not(target_arch = "wasm32"))]
            if let Some(should_enqueue) = self.begin_async(slot) {
                if should_enqueue {
                    let job = make_job(self, arg);
                    let script_rollback = match &job {
                        FallbackJob::Script { index, also_mono_scripts, .. } => Some((*index, *also_mono_scripts)),
                        _ => None,
                    };
                    if !self.fallbacks.async_load.enqueue_with_unresolved(job, unresolved) {
                        if let Some(s) = slot { self.fallbacks.async_load.clear_pending(s); }
                        if let Some((index, also_mono)) = script_rollback {
                            self.fallbacks.async_load.clear_script_pending(index);
                            if also_mono { self.fallbacks.async_load.clear_pending(FallbackSlot::MonoScripts); }
                        }
                    }
                }
                return false;
            }
            #[cfg(target_arch = "wasm32")]
            let _ = (slot, unresolved);
            self.with_shape_invalidation(|ts| { let data = sync_load(arg); apply(ts, data) });
            true
        }
    }

    pub fn finish_script(&mut self, index: usize, source: FontSource, mono: Option<FontSource>) -> bool {
        self.fallbacks.async_load.clear_script_pending(index);
        let added = self.load_font_source(source);
        let mut changed = !added.is_empty();
        if changed {
            if index < 64 {
                self.scripts |= 1u64 << index;
            }
            self.append_script_fallbacks(fallback::SCRIPT_FONTS[index].script, &added);
        }
        if let Some(mono_src) = mono {
            self.load_font_source(mono_src);
            let present = self.present_font_families(fallback::MONO_SCRIPT_FAMILIES);
            changed |= !present.is_empty();
            self.mono_scripts = Some(present);
            self.fallbacks.async_load.mark_loaded(FallbackSlot::MonoScripts);
        }
        changed
    }

    #[cfg(not(windows))]
    pub fn finish_symbol_families(&mut self, entries: FontSource) -> bool {
        let was_pending = self.fallbacks.async_load.mark_loaded(FallbackSlot::Symbols);
        self.fallbacks.symbols = true;
        self.load_font_source(entries);
        #[cfg(not(target_arch = "wasm32"))]
        for name in self.present_font_families(SYMBOL_FAMILIES) { self.push_symbol_family(name, false); }
        #[cfg(target_arch = "wasm32")]
        {
            self.symbol_families = self.present_font_families(SYMBOL_FAMILIES);
            self.emoji = self.symbol_families.iter().copied().find(|f| f.contains("Emoji"));
        }
        was_pending
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn finish_emoji_families(
        &mut self,
        source: FontSource,
        #[cfg(all(unix, not(target_vendor = "apple")))]
        fallback_emoji: Option<Option<(String, FontSource)>>,
    ) -> bool {
        let was_pending = self.fallbacks.async_load.mark_loaded(FallbackSlot::Emoji);
        self.fallbacks.asked.insert('\u{FE0F}');
        #[cfg(not(windows))]
        {
            self.load_font_source(source);
            for name in self.present_font_families(super::EMOJI_FAMILIES) { self.push_symbol_family(name, true); }
            #[cfg(all(unix, not(target_vendor = "apple")))]
            if self.emoji.is_none() {
                let emoji = fallback_emoji.unwrap_or_else(|| {
                    fallback_emoji_paths().map(|(f, fs)| (f, FontSource::Paths(fs)))
                });
                if let Some((family, emoji_src)) = emoji { self.add_fallback_emoji_source(&family, emoji_src); }
            }
        }
        #[cfg(windows)]
        {
            let added = self.load_font_source(source);
            self.register_symbol_family_ids(added);
        }
        was_pending
    }

    pub fn finish_math_families(&mut self, source: FontSource) -> bool {
        self.load_font_source(source);
        let present = self.present_font_families(fallback::MATH_FAMILIES);
        let changed = !present.is_empty();
        self.math = Some(present);
        self.fallbacks.async_load.mark_loaded(FallbackSlot::Math);
        changed
    }

    fn finalize_system_mono(&mut self, mut names: Vec<String>) -> bool {
        for name in SYSTEM_MONO_FAMILIES {
            if !names.iter().any(|n| n == name) { names.push((*name).to_owned()); }
        }
        names.retain(|name| self.family_aliases.resolve_id(&self.fonts, name).is_some());
        let changed = !names.is_empty();
        self.system_mono = Some(names);
        self.system_mono_epoch = self.system_mono_epoch.wrapping_add(1);
        self.fallbacks.async_load.mark_loaded(FallbackSlot::SystemMono);
        changed
    }

    pub fn finish_system_mono_preloaded(&mut self, preferred: Option<String>, entries: Vec<PreloadedFont>) -> bool {
        let added = self.load_preloaded_fonts(entries);
        let mut names = Vec::new();
        if let Some(family) = preferred {
            self.family_aliases.record_requested(&self.fonts, &family, &added);
            names.push(family);
        }
        #[cfg(target_os = "android")]
        for id in added {
            if let Some(name) = self.fonts.family_name(id) && !names.iter().any(|n| n == name.as_ref()) {
                names.push(name.to_string());
            }
        }
        #[cfg(not(target_os = "android"))]
        let _ = added;
        self.finalize_system_mono(names)
    }

    pub fn finish_installed_family(&mut self, name: &str, source: FontSource) -> (bool, bool) {
        let files_before = self.font_files.len();
        let added = self.load_font_source(source);
        let aliased = self.family_aliases.record_requested(&self.fonts, name, &added);
        let registered = !added.is_empty() || aliased;
        (registered, registered || self.font_files.len() > files_before)
    }

    #[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
    pub fn apply_cached_cjk_entries(&mut self, entries: Vec<PreloadedFont>) -> bool {
        self.with_shape_invalidation(|ts| ts.register_cjk_entries(entries))
    }

    pub fn load_script_fallback_maybe_async(&mut self, index: usize, ch: char, locale: Option<&str>) {
        if self.fallbacks.async_load.is_script_pending(index) {
            self.mark_unresolved_fallback();
            if index < 64 && !self.script_fallback_covers(index, ch, crate::fonts::locale::Attributes::default()) {
                self.fallbacks.async_load.promote_unresolved(PendingJobKey::Script(index as u8));
            }
            return;
        }
        let needs_mono = self.mono_scripts.is_none() && matches!(fallback::SCRIPT_FONTS[index].script, b"Arab" | b"Hebr");
        let cached = try_cached_fallback_entries(&[ch], locale, 16).and_then(|entries| {
            let mono = if needs_mono { Some(FontSource::Preloaded(try_cached_family_entries(fallback::MONO_SCRIPT_FAMILIES)?)) } else { None };
            Some((FontSource::Preloaded(entries), mono))
        });
        #[cfg(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
        let primary_covered = cached.is_none() && self.ensure_async_enabled() && self.try_sync_windows_script_primary(index, ch);
        #[cfg(not(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))))]
        let primary_covered = false;
        self.resolve_three_tier_with_unresolved(
            None,
            (),
            cached,
            !primary_covered,
            #[cfg(not(target_arch = "wasm32"))]
            |ts, ()| {
                ts.fallbacks.async_load.mark_script_pending(index);
                FallbackJob::Script {
                    index,
                    sample: ch,
                    locale: locale.map(str::to_owned),
                    also_mono_scripts: needs_mono && ts.fallbacks.async_load.mark_pending(FallbackSlot::MonoScripts),
                }
            },
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown", not(any(test, feature = "test-hooks")))))]
            |()| {
                // The whole family, so a medium label takes its Semibold and a heading its Bold.
                let files = script_fallback_paths(index, ch, locale);
                (FontSource::Paths(files), needs_mono.then(|| FontSource::Paths(super::platform::family_files(fallback::MONO_SCRIPT_FAMILIES))))
            },
            #[cfg(all(target_arch = "wasm32", target_os = "unknown", not(any(test, feature = "test-hooks"))))] |()| (FontSource::Preloaded(Vec::new()), None),
            |ts, (src, mono)| ts.finish_script(index, src, mono),
        );
    }

    pub fn load_cjk_fallback_maybe_async(
        &mut self,
        #[cfg_attr(not(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))), allow(unused_mut))]
        mut cjk: Vec<char>,
        locale: Option<&str>,
        cjk_done: bool,
        #[cfg(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))] cjk_weights: MsyhWeights,
        #[cfg(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))] attributes: Attributes,
    ) {
        #[cfg(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
        let win_fast_dir = self.windows_fast_path_dir();
        #[cfg(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
        let msyh_effect = win_fast_dir.as_ref().filter(|_| windows_fast_path::is_simplified_chinese_locale(locale))
            .map(|_| step_msyh(&mut self.fallbacks.windows_fast.msyh, MsyhEvent::Request(cjk_weights)));
        #[cfg(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
        if matches!(msyh_effect, Some(MsyhEffect::HoldBack)) {
            self.filter_covered_system_cjk(&mut cjk, attributes);
            if !cjk.is_empty() {
                self.mark_unresolved_fallback();
                self.fallbacks.async_load.promote_unresolved(PendingJobKey::Msyh);
            }
            return;
        }
        self.fallbacks.asked.extend(cjk.iter().copied());
        if !cjk_done { self.fallbacks.cjk.push(locale.map(str::to_owned)); }
        #[cfg(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
        if let Some(fonts_dir) = win_fast_dir {
            match msyh_effect {
                Some(MsyhEffect::Load(needed)) => {
                    if self.resolve_msyh_load(fonts_dir, needed, &mut cjk, locale, attributes) { return; }
                }
                Some(MsyhEffect::AlreadyLoaded) if self.fallbacks.windows_fast.msyh.used() => {
                    self.filter_covered_system_cjk(&mut cjk, attributes);
                    if cjk.is_empty() { return; }
                }
                None => {
                    if self.try_sync_windows_cjk_primary(&fonts_dir, &mut cjk, locale, attributes) { return; }
                }
                _ => {}
            }
        }
        let cached = try_cached_fallback_entries(&cjk, locale, 16).map(FontSource::Preloaded);
        self.resolve_three_tier(
            None,
            cjk,
            cached,
            #[cfg(not(target_arch = "wasm32"))]
            |_, chars| FallbackJob::Cjk(Box::new(CjkJob {
                chars,
                locale: locale.map(str::to_owned),
                #[cfg(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
                msyh_weights: MsyhWeights::NONE,
                #[cfg(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
                windows_fonts_dir: None,
            })),
            |chars| FontSource::Paths(super::platform::fallback_family_files(&chars, locale).into_iter().take(16).collect()),
            |ts, src| { let added = ts.load_font_source(src); ts.record_system_cjk_ids(added) },
        );
    }

    #[cfg(not(windows))]
    pub fn load_symbol_families_maybe_async(&mut self, #[cfg_attr(all(target_arch = "wasm32", target_os = "unknown", not(any(test, feature = "test-hooks"))), allow(unused_variables))] emoji_wanted: bool) -> bool {
        if self.fallbacks.symbols { return true; }
        if self.is_slot_pending(FallbackSlot::Symbols) {
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown", not(any(test, feature = "test-hooks")))))] if emoji_wanted { self.fallbacks.async_load.emoji_wanted_with_symbols = true; }
            return false;
        }
        let query_names = symbol_query_names(self.fallbacks.slot_fallback);
        self.resolve_three_tier(
            Some(FallbackSlot::Symbols),
            (),
            try_cached_family_entries(query_names).map(FontSource::Preloaded),
            #[cfg(not(target_arch = "wasm32"))]
            |ts, ()| {
                if emoji_wanted { ts.fallbacks.async_load.emoji_wanted_with_symbols = true; }
                FallbackJob::Symbols { #[cfg(target_vendor = "apple")] skip_slot_prefix: ts.fallbacks.slot_fallback }
            },
            |()| FontSource::Paths(super::platform::family_files(query_names)),
            |ts, src| { ts.finish_symbol_families(src); false },
        )
    }

    pub fn load_emoji_maybe_async(&mut self) -> bool {
        #[cfg(target_arch = "wasm32")]
        {
            let loaded = self.load_symbol_families_maybe_async(true);
            if loaded { self.fallbacks.asked.insert('\u{FE0F}'); }
            loaded
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            if self.is_slot_pending(FallbackSlot::Emoji) { return false; }
            #[cfg(not(windows))]
            let names = super::EMOJI_FAMILIES;
            #[cfg(windows)]
            let names = SYMBOL_FAMILIES;
            #[cfg(all(unix, not(target_vendor = "apple")))]
            let cached = try_cached_family_entries(names).and_then(|e| {
                let em = if e.is_empty() { try_cached_fallback_emoji()?.map(|(f, fs)| (f, FontSource::Preloaded(fs))) } else { None };
                Some((FontSource::Preloaded(e), Some(em)))
            });
            #[cfg(not(all(unix, not(target_vendor = "apple"))))]
            let cached = try_cached_family_entries(names).map(FontSource::Preloaded);
            self.resolve_three_tier(
                Some(FallbackSlot::Emoji),
                (),
                cached,
                |_, ()| FallbackJob::Emoji,
                |()| {
                    let entries = FontSource::Paths(super::platform::family_files(names));
                    #[cfg(all(unix, not(target_vendor = "apple")))]
                    { (entries, None) }
                    #[cfg(not(all(unix, not(target_vendor = "apple"))))]
                    entries
                },
                |ts, data| {
                    #[cfg(all(unix, not(target_vendor = "apple")))]
                    ts.finish_emoji_families(data.0, data.1);
                    #[cfg(not(all(unix, not(target_vendor = "apple"))))]
                    ts.finish_emoji_families(data);
                    false
                },
            )
        }
    }

    pub fn load_math_maybe_async(&mut self) -> bool {
        if self.math.is_some() { return true; }
        if self.is_slot_pending(FallbackSlot::Math) { return false; }
        self.resolve_three_tier(
            Some(FallbackSlot::Math),
            (),
            try_cached_family_entries(fallback::MATH_FAMILIES).map(FontSource::Preloaded),
            #[cfg(not(target_arch = "wasm32"))]
            |_, ()| FallbackJob::Math,
            |()| FontSource::Paths(super::platform::family_files(fallback::MATH_FAMILIES)),
            Self::finish_math_families,
        )
    }

    pub fn load_missing_chars_maybe_async(
        &mut self,
        #[cfg_attr(not(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))), allow(unused_mut))]
        mut missing: Vec<char>,
        locale: Option<&str>,
        #[cfg(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))] segoe_styles: SegoeStyles,
        #[cfg(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))] attributes: Attributes,
    ) {
        #[cfg(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
        let win_fast_dir = self.windows_fast_path_dir();
        #[cfg(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
        let windows_text_symbols = if let Some(fonts_dir) = win_fast_dir.as_ref() {
            let needs_text_symbols = windows_fast_path::needs_windows_text_symbols(&missing);
            match step_segoe(
                &mut self.fallbacks.windows_fast.segoe,
                SegoeEvent::Request { styles: segoe_styles, needs_text_symbols, text_symbols_loaded: self.fallbacks.text_symbols },
            ) {
                SegoeEffect::HoldBack => {
                    if !missing.is_empty() {
                        self.mark_unresolved_fallback();
                        self.fallbacks.async_load.promote_unresolved(PendingJobKey::Segoe);
                    }
                    return;
                }
                SegoeEffect::Load { styles: needed, allow_text_symbols } => {
                    if self.resolve_segoe_load(fonts_dir, needed, allow_text_symbols, &mut missing, locale, attributes) {
                        return;
                    }
                }
                SegoeEffect::AlreadyLoaded | SegoeEffect::Settled { .. } => {}
            }
            let text_symbols = !self.fallbacks.text_symbols
                && !self.fallbacks.windows_fast.segoe.text_symbols_pending()
                && windows_fast_path::needs_windows_text_symbols(&missing);
            if text_symbols { self.fallbacks.text_symbols = true; }
            text_symbols
        } else { false };
        self.fallbacks.asked.extend(missing.iter().copied());
        #[cfg(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
        let cached = super::try_cached_missing_char_entries(&missing, locale).and_then(|e| {
            let text = if windows_text_symbols { Some(FontSource::Preloaded(try_cached_family_entries(&WINDOWS_TEXT_SYMBOLS)?)) } else { None };
            Some((text, FontSource::Preloaded(e)))
        });
        #[cfg(not(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))))]
        let (cached, win_fast_dir) = (super::try_cached_missing_char_entries(&missing, locale).map(|e| (Option::<FontSource>::None, FontSource::Preloaded(e))), Option::<PathBuf>::None);
        self.resolve_three_tier(
            None,
            (missing, win_fast_dir),
            cached,
            #[cfg(not(target_arch = "wasm32"))]
            |_, (chars, win_dir)| {
                #[cfg(not(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))))]
                let _ = win_dir;
                FallbackJob::MissingChars(Box::new(MissingCharsJob {
                    chars,
                    locale: locale.map(str::to_owned),
                    #[cfg(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
                    windows_text_symbols,
                    #[cfg(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
                    windows_segoe_styles: SegoeStyles::NONE,
                    #[cfg(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
                    windows_fonts_dir: win_dir,
                }))
            },
            |(chars, _)| {
                #[cfg(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
                let text = windows_text_symbols.then(|| FontSource::Paths(super::platform::family_files(&WINDOWS_TEXT_SYMBOLS)));
                #[cfg(not(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))))]
                let text: Option<FontSource> = None;
                (text, FontSource::Paths(super::missing_char_family_files(&chars, locale)))
            },
            |ts, (text, chars)| {
                #[cfg(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
                if let Some(src) = text {
                    let added = ts.load_font_source(src);
                    ts.register_symbol_family_ids(added);
                    let (mut win_text, rest): (Vec<_>, Vec<_>) = ts.symbol_families.drain(..).partition(|f| WINDOWS_TEXT_SYMBOLS.contains(f));
                    // Stable and keyed once per family, not once per comparison.
                    rune_core::sort::sort_by_u64_key_stable(&mut win_text, |f| WINDOWS_TEXT_SYMBOLS.iter().position(|n| n == f).map_or(0, |i| i as u64 + 1));
                    ts.symbol_families = win_text.into_iter().chain(rest).collect();
                }
                #[cfg(not(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))))]
                let _ = text;
                let added = ts.load_font_source(chars);
                ts.register_symbol_family_ids(added);
                false
            },
        );
    }

    pub fn load_system_mono_maybe_async(&mut self) -> &[String] {
        if self.system_mono.is_some() { return self.system_mono.as_deref().unwrap_or_default(); }
        if !self.allows_system_fonts() {
            self.system_mono = Some(Vec::new());
            self.system_mono_epoch = self.system_mono_epoch.wrapping_add(1);
            return self.system_mono.as_deref().unwrap_or_default();
        }
        if !self.resolve_three_tier_with_unresolved(
            Some(FallbackSlot::SystemMono),
            (),
            try_cached_system_mono().map(Ok),
            false,
            #[cfg(not(target_arch = "wasm32"))]
            |_, ()| FallbackJob::SystemMono,
            |()| Err(()),
            |ts, plan| match plan {
                Ok((preferred, entries)) => ts.finish_system_mono_preloaded(preferred, entries),
                #[cfg(not(all(target_arch = "wasm32", target_os = "unknown", not(any(test, feature = "test-hooks")))))] Err(()) => {
                    let _fallback = rune_text_types::profile::TextStageScope::enter(rune_text_types::profile::TextStage::SystemFallback);
                    let (preferred, fallback_paths) = collect_system_mono_paths();
                    let mut names = Vec::new();
                    if let Some((family, files)) = preferred {
                        let added = ts.load_font_files(files);
                        ts.family_aliases.record_requested(&ts.fonts, &family, &added);
                        names.push(family);
                    }
                    #[cfg(target_os = "android")]
                    for id in ts.load_font_files(fallback_paths) {
                        if let Some(name) = ts.fonts.family_name(id) && !names.iter().any(|n| n == name.as_ref()) {
                            names.push(name.to_string());
                        }
                    }
                    #[cfg(not(target_os = "android"))]
                    ts.load_font_files(fallback_paths);
                    ts.finalize_system_mono(names)
                }
                #[cfg(all(target_arch = "wasm32", target_os = "unknown", not(any(test, feature = "test-hooks"))))] Err(()) => false,
            },
        ) {
            // While `FallbackJob::SystemMono` loads bold/italic/fallback monospace faces off-thread,
            // map only the 1 primary upright face on Apple/Windows so Frame 1 renders real monospace
            // immediately; `finish_system_mono_preloaded` merges the full stack once it arrives.
            #[cfg(any(target_vendor = "apple", windows))]
            if let Some(primary) = super::platform::primary_mono_file(SYSTEM_MONO_FAMILIES) {
                let _fb = rune_text_types::profile::TextStageScope::enter(rune_text_types::profile::TextStage::SystemFallback);
                let added = self.load_font_files(vec![primary]);
                let mut names: Vec<String> = SYSTEM_MONO_FAMILIES
                    .iter()
                    .filter(|n| self.family_aliases.resolve_id(&self.fonts, n).is_some())
                    .map(|n| (*n).to_owned())
                    .collect();
                if names.is_empty() {
                    names.extend(added.into_iter().filter_map(|id| self.fonts.family_name(id).map(|s| s.to_string())));
                }
                if !names.is_empty() {
                    self.system_mono = Some(names);
                    self.system_mono_epoch = self.system_mono_epoch.wrapping_add(1);
                    return self.system_mono.as_deref().unwrap_or_default();
                }
            }
            return &[];
        }
        self.system_mono.as_deref().unwrap_or_default()
    }

    pub fn load_installed_maybe_async(&mut self, slot: (&str, &str), list: &str, emoji_mode: bool) {
        if !self.allows_system_fonts() || (!emoji_mode && self.installed_lists.contains(list)) { return; }
        #[cfg(any(test, feature = "test-hooks"))]
        if !emoji_mode { self.installed_list_parses = self.installed_list_parses.saturating_add(1); }
        let parsed = if emoji_mode { super::emoji_family_list(list) } else { super::css_or_named(list) };
        let names: Vec<String> = parsed.into_iter().filter_map(|f| match f {
            crate::fonts::css::FontFamilyName::Named(name) => Some(name.into_owned()),
            crate::fonts::css::FontFamilyName::Generic(_) => None,
        }).collect();
        let mut changed = false;
        let mut skipped_deferred = false;
        let mut any_pending = false;
        for name in names {
            if self.family_aliases.resolve_id(&self.fonts, &name).is_some()
                || crate::fonts::aliases::with_lowercase(&name, |lower| {
                    if self.installed.contains(lower) {
                        if self.pending_installed.contains(lower) {
                            any_pending = true;
                        }
                        true
                    } else if self.matches_deferred_lazy_pua_family(lower) {
                        skipped_deferred = true;
                        true
                    } else {
                        false
                    }
                })
            {
                continue;
            }
            self.installed.insert(crate::fonts::aliases::to_lowercase_owned(&name));
            #[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
            let skip_cache = self.fallbacks.async_load.defer_jobs_for_test;
            #[cfg(not(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
            let skip_cache = false;
            if !skip_cache && let Some(entries) = try_cached_family_entries(&[name.as_str()]) {
                changed |= self.finish_installed_family(&name, FontSource::Preloaded(entries)).1;
                continue;
            }
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown", not(any(test, feature = "test-hooks")))))] {
                #[cfg(not(target_arch = "wasm32"))]
                if self.ensure_async_enabled() {
                    #[cfg(any(windows, test, feature = "test-hooks"))]
                    if !skip_cache && !emoji_mode { changed |= self.try_sync_windows_installed_primary(&name); }
                    let lower = crate::fonts::aliases::to_lowercase_owned(&name);
                    if self.fallbacks.async_load.enqueue(FallbackJob::InstalledFamily { name }) {
                        self.pending_installed.insert(lower);
                        any_pending = true;
                    }
                    continue;
                }
                let files = super::installed_family_files(&name);
                changed |= self.finish_installed_family(&name, FontSource::Paths(files)).1;
            }
        }
        if !emoji_mode && !skipped_deferred && !any_pending && self.installed_lists.len() < 512 {
            self.installed_lists.insert(list.to_owned());
        }
        if changed {
            self.sync_cjk_fallbacks(slot);
            self.drop_shaped_if_unresolved();
        }
    }
}

#[cfg(test)]
#[path = "dispatch_fast_tests.rs"]
mod dispatch_fast_tests;
