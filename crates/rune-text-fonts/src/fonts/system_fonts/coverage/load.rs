//! On-demand fallback loading for characters missing from the active fonts.

#[cfg(any(not(target_arch = "wasm32"), test))]
use crate::fonts::collection::{FamilyId, FontCollection};
use crate::fonts::locale::Attributes;
#[cfg(any(not(target_arch = "wasm32"), test))]
use crate::fonts::locale::{FontStyle, FontWeight, FontWidth};

use crate::fonts::{FontState, fallback};

#[cfg(all(not(windows), any(not(target_arch = "wasm32"), test)))]
use super::super::SYMBOL_FAMILIES;
#[cfg(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
use super::super::windows_fast_path::{self, MsyhWeights, SegoeStyles, SpanStyleLookup};
#[cfg(any(not(target_arch = "wasm32"), test))]
use super::super::{is_cjk, needs_no_font};
use super::FamilyCoverage;
#[cfg(all(not(windows), any(not(target_arch = "wasm32"), test)))]
use super::non_emoji;

/// Moves any characters in `pending` not covered by `families` into `missing` (and into
/// `symbol_math` when `symbol_math` is `Some` and `needs_symbols` holds off Windows).
///
/// Takes disjoint `TextSystem` fields so callers can borrow `self.math` / `self.emoji` directly
/// without cloning or temporarily moving them out of `self`.
#[cfg(any(not(target_arch = "wasm32"), test))]
#[allow(clippy::too_many_arguments)]
fn drain_uncovered(
    fonts: &FontCollection,
    family_aliases: &crate::fonts::aliases::FamilyAliases,
    fallbacks: &super::super::Fallbacks,
    math_unloaded: bool,
    pending: &mut Vec<char>,
    families: &[&str],
    attributes: Attributes,
    missing: &mut Vec<char>,
    mut symbol_math: Option<&mut Vec<char>>,
) {
    if pending.is_empty() {
        return;
    }
    let mut cov = if families.is_empty() {
        None
    } else {
        Some(FamilyCoverage::from_names(fonts, family_aliases, families.iter().copied(), attributes))
    };
    for ch in pending.drain(..) {
        if cov.as_mut().is_some_and(|c| c.covers(fonts, ch)) {
            continue;
        }
        if !fallbacks.asked.contains(&ch) && !missing.contains(&ch) {
            missing.push(ch);
        }
        if let Some(sm) = symbol_math.as_deref_mut()
            && !cfg!(windows)
            && math_unloaded
            && fallback::needs_symbols(ch)
            && !sm.contains(&ch)
        {
            sm.push(ch);
        }
    }
}

impl FontState {
    /// Monotonic count snapshot of registered fallback files and families used to detect whether
    /// a synchronous or asynchronous fallback step actually loaded new faces.
    #[inline]
    pub fn fallback_loaded_snapshot(&self) -> (usize, usize, usize, u32, usize, bool) {
        (
            self.font_files.registered_len(),
            self.fallbacks.system_cjk.len(),
            self.symbol_families.len(),
            self.scripts.count_ones(),
            self.math.as_ref().map_or(0, Vec::len),
            self.emoji.is_some(),
        )
    }

    pub fn script_fallback_covers(&self, index: usize, ch: char, attributes: Attributes) -> bool {
        let script = crate::fonts::locale::Script::from_bytes(*fallback::SCRIPT_FONTS[index].script);
        let ids = self.fonts.fallback_families(crate::fonts::locale::FallbackKey::new(script, None));
        !ids.is_empty() && FamilyCoverage::from_ids(ids, attributes).covers(&self.fonts, ch)
    }

    #[cfg(any(not(target_arch = "wasm32"), test))]
    fn finish_fallback_marks(
        &self,
        snap_before: (usize, usize, usize, u32, usize, bool),
        pending_before: usize,
    ) {
        let loaded = self.fallback_loaded_snapshot() != snap_before;
        let queued = self.fallbacks.async_load.pending_jobs() > pending_before;
        if self.fallbacks.async_load.has_unresolved_pending() {
            rune_core::marks::text_missed();
        }
        if loaded {
            rune_core::marks::mark("text.fallback.loaded");
        }
        if queued {
            rune_core::marks::mark("text.fallback.queued");
        }
    }

    /// Loads the system fonts `text` needs and the active fonts lack, each the first time:
    /// a script's fallback (`fallback::SCRIPT_FONTS`), CJK fonts, math fonts, the colour emoji
    /// family, and (Windows) the font Windows falls back to for any other character; elsewhere
    /// the symbol families. Text the active resolved fonts already cover loads nothing.
    /// Runs fallback discovery for `text` using `style`, span metadata, routed ranges, and `language`.
    #[allow(clippy::too_many_arguments)]
    #[cfg_attr(all(target_arch = "wasm32", not(test)), allow(unused_variables))]
    pub fn load_fallbacks(
        &mut self,
        slot: (&str, &str),
        text: &str,
        style: rune_core::tok::TextStyle,
        #[cfg_attr(not(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))), allow(unused_variables))]
        spans: &[rune_text_types::Span],
        mono_spans: &rune_text_types::span::map::SpanMap<()>,
        span_styles: &[rune_text_types::SpanStyle],
        routes: &[(std::ops::Range<usize>, fallback::Route)],
        language: Option<crate::fonts::locale::Language>,
    ) {
        #[cfg(any(test, feature = "test-hooks"))]
        self.active_ids.record_load_fallbacks_call();
        #[cfg(any(not(target_arch = "wasm32"), test))]
        {
            if text.is_ascii() || !self.allows_system_fonts() {
                return;
            }
            let mut locale: Option<Option<String>> = None;
            let font_style = if style.italic { FontStyle::Italic } else { FontStyle::Normal };
            let attributes = Attributes::new(
                FontWidth::NORMAL,
                font_style,
                FontWeight::new(style.weight),
            );
            let has_mono_cov = !mono_spans.is_empty() && style.family != rune_core::tok::Family::Mono;
            let mut primary_cov: Option<FamilyCoverage> = None;
            let mut mono_cov: Option<FamilyCoverage> = None;
            #[cfg(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
            let win_fast_enabled = self.windows_fast_path_dir().is_some();
            #[cfg(not(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))))]
            let win_fast_enabled = false;
            #[cfg(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
            let mut span_lookup = win_fast_enabled.then(|| SpanStyleLookup::new(style, spans));
            #[cfg(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
            let check_msyh_upgrade = span_lookup.as_ref().is_some_and(|l| {
                self.fallbacks.windows_fast.msyh.used()
                    && !l.all_msyh.difference(self.fallbacks.windows_fast.msyh.known()).is_empty()
            });
            #[cfg(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
            let check_segoe_upgrade = span_lookup.as_ref().is_some_and(|l| {
                !self.fallbacks.text_symbols
                    && self.fallbacks.windows_fast.segoe.has_loaded()
                    && !l.all_segoe.difference(self.fallbacks.windows_fast.segoe.known()).is_empty()
            });
            #[cfg(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
            let mut no_sym_covs: [Option<FamilyCoverage>; 2] = [None, None]; // [primary, mono-span]
            let mut cjk_run_covs: [Option<FamilyCoverage>; 2] = [None, None]; // [primary, mono-span] without symbol/math tails
            let mut cjk_app_cov: Option<FamilyCoverage> = None;
            let mut cjk_loaded_cov: Option<FamilyCoverage> = None;
            let mut preferred_emoji_cov: Option<FamilyCoverage> = None;
            let mut color_covs: [Option<FamilyCoverage>; 2] = [None, None]; // [primary, mono-span]
            let mut keyboard_covs: [Option<FamilyCoverage>; 2] = [None, None]; // [default, Apple UI]
            let mut span_covs: Vec<(usize, std::ops::Range<usize>, FamilyCoverage)> = span_styles
                .iter()
                .enumerate()
                .filter_map(|(si, s)| {
                    let ids = self.span_family_ids(slot, s.span_family()?);
                    Some((si, s.range(), FamilyCoverage::from_ids(ids, attributes)))
                })
                .collect();
            let mut span_explicit_covs: Vec<(usize, FamilyCoverage)> = Vec::new();
            let mut script_covs: rune_core::HashMap<[u8; 4], FamilyCoverage> = rune_core::HashMap::default();

            let (mut math, mut emoji, mut scripts) = (false, false, Vec::new());
            let (mut cjk, mut cjk_more, mut missing): (Vec<char>, Vec<char>, Vec<char>) = (Vec::new(), Vec::new(), Vec::new());
            let (mut emoji_chars, mut math_chars, mut symbol_math_chars): (Vec<char>, Vec<char>, Vec<char>) = (Vec::new(), Vec::new(), Vec::new());
            #[cfg(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
            let (mut cjk_weights, mut msyh_upgrade) = (MsyhWeights::NONE, MsyhWeights::NONE);
            #[cfg(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
            let (mut missing_segoe, mut segoe_upgrade) = (SegoeStyles::NONE, SegoeStyles::NONE);
            let mut cjk_done: Option<bool> = None;
            let mut route_cursor = 0usize;
            for (idx, ch) in text.char_indices() {
                if ch.is_ascii() {
                    continue;
                }
                while route_cursor < routes.len() && routes[route_cursor].0.end <= idx {
                    route_cursor += 1;
                }
                let route = routes.get(route_cursor).filter(|(r, _)| r.start <= idx).map(|(_, r)| *r);
                if needs_no_font(ch)
                    && ch != '\u{FE0F}'
                    && route != Some(fallback::Route::Math)
                    && !matches!(ch as u32, 0xE0020..=0xE007F)
                {
                    continue;
                }
                let in_mono = !mono_spans.is_empty() && mono_spans.get(idx).is_some();
                let cjk_ch = is_cjk(ch);
                let script_idx = if cjk_ch {
                    None
                } else {
                    fallback::SCRIPT_FONTS
                        .iter()
                        .position(|fonts| fonts.covers(ch))
                };
                let mut has_span_family = false;
                if !matches!(route, Some(fallback::Route::Emoji | fallback::Route::Keyboard)) {
                    if let Some((si, _, cov)) = span_covs.iter_mut().find(|(_, r, _)| r.start <= idx && idx < r.end) {
                        has_span_family = true;
                        // Exclude symbol/math tails so e.g. `Apple Symbols` (CJK punctuation) or
                        // `DejaVu Sans` (Hebrew/Arabic) does not suppress loading a script fallback.
                        let covered = if cjk_ch || script_idx.is_some() {
                            let si = *si;
                            if let Some(pos) = span_explicit_covs.iter().position(|(k, _)| *k == si) {
                                span_explicit_covs[pos].1.covers(&self.fonts, ch)
                            } else if let Some(sf) = span_styles[si].span_family() {
                                let mut c = FamilyCoverage::from_ids(self.span_explicit_family_ids(slot, sf), attributes);
                                let hit = c.covers(&self.fonts, ch);
                                span_explicit_covs.push((si, c));
                                hit
                            } else {
                                false
                            }
                        } else {
                            cov.covers(&self.fonts, ch)
                        };
                        if covered {
                            continue;
                        }
                    }
                    if let Some(tag) = crate::fonts::script_fonts::char_script_tag(ch, &self.script_fallbacks) {
                        let cov = script_covs.entry(tag).or_insert_with(|| {
                            let names = self.script_fallbacks.get(&tag).map_or(&[][..], Vec::as_slice);
                            FamilyCoverage::from_names(
                                &self.fonts,
                                &self.family_aliases,
                                names.iter().map(String::as_str),
                                attributes,
                            )
                        });
                        if cov.covers(&self.fonts, ch) {
                            continue;
                        }
                    }
                }
                if let Some(i) = script_idx {
                    if self.scripts & (1 << i) == 0 {
                        if !self.fallbacks.async_load.is_script_pending(i) {
                            if !scripts.iter().any(|&(idx, _)| idx == i) { scripts.push((i, ch)); }
                        } else if i < 64 {
                            let key = super::super::async_load::PendingJobKey::Script(i as u8);
                            if self.fallbacks.async_load.has_unpromoted(key) && !self.script_fallback_covers(i, ch, attributes) {
                                self.fallbacks.async_load.promote_unresolved(key);
                                self.mark_unresolved_fallback();
                                rune_core::marks::text_missed();
                            }
                        }
                    }
                    continue;
                }
                if cjk_ch {
                    if !has_span_family {
                        let mono = in_mono && has_mono_cov;
                        // Exclude symbol/math tails so `Apple Symbols` covering fullwidth punctuation
                        // (`？，！：；`) does not suppress loading a real CJK fallback font.
                        let run_cov = cjk_run_covs[usize::from(mono)].get_or_insert_with(|| {
                            FamilyCoverage::from_ids(self.active_family_ids_inner(slot, style.family, mono, false), attributes)
                        });
                        if run_cov.covers(&self.fonts, ch) {
                            continue;
                        }
                    }
                    // Check non-system CJK fallbacks actually registered in `cjk_families` (bundled
                    // fallback families and CJK-capable sans families shared with mono).
                    let app_cov = cjk_app_cov.get_or_insert_with(|| {
                        let ids: Vec<FamilyId> = self
                            .fallbacks
                            .cjk_families
                            .iter()
                            .copied()
                            .filter(|id| !self.fallbacks.system_cjk.contains(id))
                            .collect();
                        FamilyCoverage::from_ids(ids, attributes)
                    });
                    if app_cov.covers(&self.fonts, ch) {
                        continue;
                    }
                    let is_cjk_done = *cjk_done.get_or_insert_with(|| {
                        let loc = locale.get_or_insert_with(|| language.as_ref().map(|l| l.to_string()));
                        self.fallbacks.cjk.contains(&*loc)
                    });
                    // The language's own CJK font, the first time a text in it has CJK.
                    if !is_cjk_done && !cjk.contains(&ch) && cjk.len() < 64 {
                        cjk.push(ch);
                        #[cfg(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
                        if let Some(lookup) = span_lookup.as_mut() {
                            cjk_weights.insert(MsyhWeights::for_weight(lookup.weight_at(idx)));
                        }
                    } else if !self.fallbacks.asked.contains(&ch) && !cjk_more.contains(&ch) {
                        // A character the CJK fonts loaded so far may lack (Simplified Chinese in a
                        // Japanese font): the platform names a font that has it, once per character.
                        // One they have is drawn in them, without asking: each lookup costs the UI
                        // thread a platform call, and a page of new kanji made dozens in one frame.
                        let loaded = cjk_loaded_cov.get_or_insert_with(|| FamilyCoverage::from_ids(self.fallbacks.system_cjk.clone(), attributes));
                        if !loaded.covers(&self.fonts, ch) {
                            cjk_more.push(ch);
                            #[cfg(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
                            if let Some(lookup) = span_lookup.as_mut() {
                                cjk_weights.insert(MsyhWeights::for_weight(lookup.weight_at(idx)));
                            }
                        } else {
                            #[cfg(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
                            if check_msyh_upgrade
                                && let Some(lookup) = span_lookup.as_mut()
                            {
                                let w = MsyhWeights::for_weight(lookup.weight_at(idx));
                                if !self.fallbacks.windows_fast.msyh.known().contains(w) {
                                    msyh_upgrade.insert(w);
                                }
                            }
                        }
                    } else {
                        #[cfg(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
                        if is_cjk_done
                            && check_msyh_upgrade
                            && let Some(lookup) = span_lookup.as_mut()
                        {
                            let w = MsyhWeights::for_weight(lookup.weight_at(idx));
                            if !self.fallbacks.windows_fast.msyh.known().contains(w)
                                && !msyh_upgrade.contains(w)
                            {
                                let loaded = cjk_loaded_cov.get_or_insert_with(|| {
                                    FamilyCoverage::from_ids(self.fallbacks.system_cjk.clone(), attributes)
                                });
                                if loaded.covers(&self.fonts, ch) {
                                    msyh_upgrade.insert(w);
                                }
                            }
                        }
                    }
                    continue;
                }
                if route == Some(fallback::Route::Emoji) {
                    if needs_no_font(ch) {
                        continue;
                    }
                    if self.preferred_emoji.is_some() {
                        let pref_cov = preferred_emoji_cov.get_or_insert_with(|| {
                            FamilyCoverage::from_ids(self.preferred_emoji_family_ids(slot), attributes)
                        });
                        if pref_cov.covers(&self.fonts, ch) {
                            continue;
                        }
                    }
                    let color_cov = color_covs[usize::from(in_mono)].get_or_insert_with(|| {
                        let ids = self.selected_color_family_ids(slot, style.family, in_mono);
                        FamilyCoverage::from_ids(ids, attributes)
                    });
                    if color_cov.covers(&self.fonts, ch) {
                        continue;
                    }
                    emoji |= self.emoji.is_none() && !self.fallbacks.asked.contains(&'\u{FE0F}');
                    if !self.fallbacks.asked.contains(&ch) && !emoji_chars.contains(&ch) {
                        emoji_chars.push(ch);
                    }
                    continue;
                }
                if route == Some(fallback::Route::Math) {
                    math |= self.math.is_none();
                    if !needs_no_font(ch) && !self.fallbacks.asked.contains(&ch) && !math_chars.contains(&ch) {
                        math_chars.push(ch);
                    }
                    continue;
                }
                // An emoji by default (✅ ⚡) wants the colour emoji family as `U+FE0F` does.
                emoji |= (ch == '\u{FE0F}' || fallback::is_emoji(ch.encode_utf8(&mut [0; 4]))) && self.emoji.is_none() && !self.fallbacks.asked.contains(&'\u{FE0F}');
                if needs_no_font(ch) {
                    continue;
                }
                let covered = if route == Some(fallback::Route::Keyboard) {
                    #[cfg(target_vendor = "apple")]
                    let apple_ui =
                        !self.fallbacks.symbols && super::super::keyboard::prefers_apple_ui_symbol(ch);
                    #[cfg(not(target_vendor = "apple"))]
                    let apple_ui = false;
                    let cov = keyboard_covs[usize::from(apple_ui)].get_or_insert_with(|| {
                        FamilyCoverage::from_ids(self.keyboard_coverage_ids(slot, apple_ui), attributes)
                    });
                    cov.covers(&self.fonts, ch)
                } else if !has_span_family {
                    let run_cov = if in_mono && has_mono_cov {
                        mono_cov.get_or_insert_with(|| {
                            FamilyCoverage::from_ids(self.active_family_ids(slot, style.family, true), attributes)
                        })
                    } else {
                        primary_cov.get_or_insert_with(|| {
                            FamilyCoverage::from_ids(self.active_family_ids(slot, style.family, false), attributes)
                        })
                    };
                    run_cov.covers(&self.fonts, ch)
                } else {
                    false
                };
                if covered {
                    #[cfg(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
                    if check_segoe_upgrade
                        && !has_span_family
                        && let Some(lookup) = span_lookup.as_mut()
                    {
                        let (w, it) = lookup.style_at(idx);
                        let segoe = SegoeStyles::for_style(w, it);
                        if !self.fallbacks.windows_fast.segoe.known().contains(segoe)
                            && !segoe_upgrade.contains(segoe)
                        {
                            let primary_only = if route == Some(fallback::Route::Keyboard) {
                                false
                            } else {
                                let mono = in_mono && style.family != rune_core::tok::Family::Mono;
                                let cov = no_sym_covs[usize::from(mono)].get_or_insert_with(|| {
                                    let ids = self.active_family_ids_inner(slot, style.family, mono, false);
                                    FamilyCoverage::from_ids(ids, attributes)
                                });
                                cov.covers(&self.fonts, ch)
                            };
                            if !primary_only {
                                segoe_upgrade.insert(segoe);
                            }
                        }
                    }
                    continue;
                }
                if !self.fallbacks.asked.contains(&ch) && !missing.contains(&ch) {
                    missing.push(ch);
                    #[cfg(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
                    if let Some(lookup) = span_lookup.as_mut() {
                        let (w, it) = lookup.style_at(idx);
                        missing_segoe.insert(SegoeStyles::for_style(w, it));
                    }
                }
                if !win_fast_enabled
                    && self.math.is_none()
                    && fallback::needs_symbols(ch)
                    && !symbol_math_chars.contains(&ch)
                {
                    symbol_math_chars.push(ch);
                }
            }
            // Check already-loaded emoji/math fonts before deciding whether any fallback work is needed.
            if !emoji && !emoji_chars.is_empty() {
                drain_uncovered(
                    &self.fonts,
                    &self.family_aliases,
                    &self.fallbacks,
                    self.math.is_none(),
                    &mut emoji_chars,
                    self.emoji.as_slice(),
                    attributes,
                    &mut missing,
                    Some(&mut symbol_math_chars),
                );
            }
            if !math && !math_chars.is_empty() {
                drain_uncovered(
                    &self.fonts,
                    &self.family_aliases,
                    &self.fallbacks,
                    false,
                    &mut math_chars,
                    self.math.as_deref().unwrap_or(&[]),
                    attributes,
                    &mut missing,
                    None,
                );
            }
            #[cfg(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
            let windows_upgrades_empty = msyh_upgrade.is_empty() && segoe_upgrade.is_empty();
            #[cfg(not(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))))]
            let windows_upgrades_empty = true;
            if scripts.is_empty()
                && !math
                && cjk.is_empty()
                && cjk_more.is_empty()
                && !emoji
                && missing.is_empty()
                && symbol_math_chars.is_empty()
                && windows_upgrades_empty
            {
                return;
            }
            let locale = locale.unwrap_or_else(|| language.as_ref().map(|l| l.to_string()));
            let cjk_done = cjk_done.unwrap_or_else(|| self.fallbacks.cjk.contains(&locale));
            let snap_before = self.fallback_loaded_snapshot();
            let pending_before = self.fallbacks.async_load.pending_jobs();
            // The first system font a launch loads, for its trace (`marks`).
            rune_core::marks::mark("text.fallback.begin");
            let _fallback = rune_text_types::profile::TextStageScope::enter(rune_text_types::profile::TextStage::SystemFallback);
            let mut unpromoted_scripts = 0u64;
            for (i, ch) in scripts {
                self.load_script_fallback_maybe_async(i, ch, locale.as_deref());
                if i < 64 && self.fallbacks.async_load.has_unpromoted(super::super::async_load::PendingJobKey::Script(i as u8)) {
                    unpromoted_scripts |= 1u64 << i;
                }
            }
            if unpromoted_scripts != 0 {
                for (i, sf) in fallback::SCRIPT_FONTS.iter().enumerate() {
                    if i >= 64 || (unpromoted_scripts & (1u64 << i)) == 0 { continue; }
                    let script = crate::fonts::locale::Script::from_bytes(*sf.script);
                    let ids = self.fonts.fallback_families(crate::fonts::locale::FallbackKey::new(script, None));
                    let mut cov = FamilyCoverage::from_ids(ids, attributes);
                    let uncovered = text.chars().any(|ch| {
                        sf.covers(ch)
                            && !script_covs.get_mut(sf.script).is_some_and(|sc| sc.covers(&self.fonts, ch))
                            && !cov.covers(&self.fonts, ch)
                    });
                    if uncovered {
                        self.fallbacks.async_load.promote_unresolved(super::super::async_load::PendingJobKey::Script(i as u8));
                        self.mark_unresolved_fallback();
                    }
                }
            }
            if !cjk.is_empty() || !cjk_more.is_empty() {
                cjk.extend(cjk_more);
                #[cfg(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
                {
                    cjk_weights.insert(msyh_upgrade);
                    if cjk_weights.is_empty() {
                        cjk_weights = MsyhWeights::for_weight(style.weight);
                    }
                }
                self.load_cjk_fallback_maybe_async(
                    cjk,
                    locale.as_deref(),
                    cjk_done,
                    #[cfg(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
                    cjk_weights,
                    #[cfg(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
                    attributes,
                );
            } else {
                #[cfg(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
                if win_fast_enabled
                    && !msyh_upgrade.is_empty()
                    && windows_fast_path::is_simplified_chinese_locale(locale.as_deref())
                {
                    self.load_msyh_weights_maybe_async(msyh_upgrade);
                }
            }
            if emoji && self.load_emoji_maybe_async() && !emoji_chars.is_empty() {
                drain_uncovered(
                    &self.fonts,
                    &self.family_aliases,
                    &self.fallbacks,
                    self.math.is_none(),
                    &mut emoji_chars,
                    self.emoji.as_slice(),
                    attributes,
                    &mut missing,
                    Some(&mut symbol_math_chars),
                );
            }
            if math && self.load_math_maybe_async() && !math_chars.is_empty() {
                drain_uncovered(
                    &self.fonts,
                    &self.family_aliases,
                    &self.fallbacks,
                    false,
                    &mut math_chars,
                    self.math.as_deref().unwrap_or(&[]),
                    attributes,
                    &mut missing,
                    None,
                );
            }
            #[cfg(windows)]
            self.finish_windows_missing(missing, locale.as_deref(), missing_segoe, segoe_upgrade, style, attributes);
            #[cfg(not(windows))]
            {
                #[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
                if win_fast_enabled {
                    self.finish_windows_missing(missing, locale.as_deref(), missing_segoe, segoe_upgrade, style, attributes);
                    self.finish_fallback_marks(snap_before, pending_before);
                    return;
                }
                let mut symbols_ready = self.fallbacks.symbols;
                let mut kb_cov: Option<FamilyCoverage> = None;
                if !missing.is_empty() {
                    if !symbols_ready {
                        symbols_ready = self.load_symbol_families_maybe_async(false);
                    }
                    if symbols_ready {
                        let non_emoji = non_emoji(SYMBOL_FAMILIES, self.emoji);
                        let mut sym_cov = FamilyCoverage::from_names(&self.fonts, &self.family_aliases, non_emoji, attributes);
                        let kc = kb_cov.get_or_insert_with(|| FamilyCoverage::from_ids(self.keyboard_coverage_ids(slot, false), attributes));
                        missing.retain(|&ch| {
                            let by_kb = fallback::is_keyboard_symbol(ch) && kc.covers(&self.fonts, ch);
                            let by_sym = !by_kb && sym_cov.covers(&self.fonts, ch);
                            if by_sym && fallback::is_keyboard_symbol(ch) {
                                self.fallbacks.asked.insert(ch);
                            }
                            !by_kb && !by_sym
                        });
                        if !missing.is_empty() {
                            self.load_missing_chars_maybe_async(
                                missing,
                                locale.as_deref(),
                                #[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
                                SegoeStyles::NONE,
                                #[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
                                attributes,
                            );
                        }
                    }
                }
                if symbols_ready && self.math.is_none() && !symbol_math_chars.is_empty() {
                    let non_emoji = non_emoji(&self.symbol_families, self.emoji);
                    let mut sym_cov = FamilyCoverage::from_names(&self.fonts, &self.family_aliases, non_emoji, attributes);
                    let any_uncovered = symbol_math_chars.iter().any(|&ch| {
                        !sym_cov.covers(&self.fonts, ch)
                            && !(fallback::is_keyboard_symbol(ch)
                                && kb_cov.get_or_insert_with(|| FamilyCoverage::from_ids(self.keyboard_coverage_ids(slot, false), attributes)).covers(&self.fonts, ch))
                    });
                    if any_uncovered {
                        let _ = self.load_math_maybe_async();
                    }
                }
            }
            self.finish_fallback_marks(snap_before, pending_before);
        }
    }

    /// Loads CJK fallbacks for any per-paragraph language override not yet queried in
    /// `self.fallbacks.cjk`, so mixed-script multi-paragraph text loads each region's Han font.
    #[cfg_attr(all(target_arch = "wasm32", not(test)), allow(unused_variables))]
    pub fn load_cjk_overrides(
        &mut self,
        slot: (&str, &str),
        text: &str,
        style: rune_core::tok::TextStyle,
        overrides: &[(std::ops::Range<usize>, Option<crate::fonts::locale::Language>)],
    ) {
        #[cfg(any(not(target_arch = "wasm32"), test))]
        {
            if overrides.is_empty() || !self.allows_system_fonts() {
                return;
            }
            let empty_mono = rune_text_types::span::map::SpanMap::empty();
            for (range, lang) in overrides {
                let Some(slice) = text.get(range.clone()) else { continue };
                if slice.is_ascii() || !slice.chars().any(is_cjk) {
                    continue;
                }
                let key = lang.as_ref().map(|l| l.to_string());
                if self.fallbacks.cjk.contains(&key) {
                    continue;
                }
                self.load_fallbacks(slot, slice, style, &[], &empty_mono, &[], &[], *lang);
            }
        }
    }
}
