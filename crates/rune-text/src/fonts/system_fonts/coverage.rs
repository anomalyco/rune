//! Active font coverage checks and on-demand system fallback loading (`TextSystem::load_fallbacks`).

use parley::{FontContext, FontFamilyName};
use parley::fontique::{
    Attributes, Blob, CharmapIndex, Collection, FamilyId, QueryFamily, QueryStatus,
};

use crate::{TextSystem, family_list, fonts::fallback, named_list};

#[cfg(not(windows))]
use super::SYMBOL_FAMILIES;
#[cfg(any(windows, all(test, not(target_arch = "wasm32"))))]
use super::windows_fast_path::{MsyhWeights, SegoeStyles, SpanStyleLookup};
use super::{
    emoji_family_list, is_cjk, needs_no_font, reader_has_color_table,
};

/// Resolves `names` to deduplicated `FamilyId`s in `collection`, preserving order.
pub(super) fn push_family_ids<'a>(
    collection: &mut Collection,
    aliases: &crate::fonts::aliases::FamilyAliases,
    names: impl IntoIterator<Item = FontFamilyName<'a>>,
    out: &mut Vec<FamilyId>,
) {
    for family in names {
        match family {
            FontFamilyName::Named(name) => {
                if let Some(id) = aliases.resolve_id(collection, &name)
                    && !out.contains(&id)
                {
                    out.push(id);
                }
            }
            FontFamilyName::Generic(generic) => {
                for id in collection.generic_families(generic) {
                    if !out.contains(&id) {
                        out.push(id);
                    }
                }
            }
        }
    }
}

/// Resolves named family strings to deduplicated `FamilyId`s in `collection`, preserving order.
pub(super) fn push_named_ids<'a>(
    collection: &mut Collection,
    aliases: &crate::fonts::aliases::FamilyAliases,
    names: impl IntoIterator<Item = &'a str>,
    out: &mut Vec<FamilyId>,
) {
    for name in names {
        if let Some(id) = aliases.resolve_id(collection, name)
            && !out.contains(&id)
        {
            out.push(id);
        }
    }
}

/// Lazy per-family charmap cache for a stack of resolved `FamilyId`s.
///
/// Families are queried through `fontique::Query` one at a time, only when earlier families do
/// not map the requested character, matching Parley's own face selection and charmap rules.
pub(super) struct FamilyCoverage {
    ids: Vec<FamilyId>,
    resolved: usize,
    faces: Vec<(Blob<u8>, CharmapIndex)>,
    attributes: Attributes,
}

impl FamilyCoverage {
    pub(super) fn from_ids(ids: Vec<FamilyId>, attributes: Attributes) -> Self {
        Self { ids, resolved: 0, faces: Vec::new(), attributes }
    }

    pub(super) fn from_names<'a>(
        collection: &mut Collection,
        aliases: &crate::fonts::aliases::FamilyAliases,
        names: impl IntoIterator<Item = &'a str>,
        attributes: Attributes,
    ) -> Self {
        let mut ids = Vec::new();
        push_named_ids(collection, aliases, names, &mut ids);
        Self::from_ids(ids, attributes)
    }

    pub(super) fn covers(&mut self, font_cx: &mut FontContext, ch: char) -> bool {
        if faces_cover(&self.faces, ch) {
            return true;
        }
        while self.resolved < self.ids.len() {
            let id = self.ids[self.resolved];
            self.resolved += 1;
            let start = self.faces.len();
            let mut query = font_cx.collection.query(&mut font_cx.source_cache);
            query.set_families([QueryFamily::Id(id)]);
            query.set_attributes(self.attributes);
            query.matches_with(|font| {
                self.faces.push((font.blob.clone(), font.charmap_index));
                QueryStatus::Continue
            });
            if faces_cover(&self.faces[start..], ch) {
                return true;
            }
        }
        false
    }
}

fn faces_cover(faces: &[(Blob<u8>, CharmapIndex)], ch: char) -> bool {
    faces
        .iter()
        .any(|(blob, cmap)| cmap.charmap(blob.as_ref()).is_some_and(|map| map.map(ch).is_some_and(|gid| gid != 0)))
}

impl TextSystem {
    /// Whether family `id`'s default (or first) face carries a colour glyph table (`COLR`, `CBDT`
    /// or `sbix`), cached per `FamilyId` and read through `source_cache`.
    pub(super) fn is_color_family(&mut self, id: FamilyId) -> bool {
        if let Some(&cached) = self.fallbacks.color_families.get(&id) {
            return cached;
        }
        let font = self
            .font_cx
            .collection
            .family(id)
            .and_then(|f| f.default_font().or_else(|| f.fonts().first()).cloned());
        let is_color = font.is_some_and(|font| {
            font.load(Some(&mut self.font_cx.source_cache)).is_some_and(|blob| {
                reader_has_color_table(&mut std::io::Cursor::new(blob.as_ref()), Some(font.index()))
            })
        });
        self.fallbacks.color_families.insert(id, is_color);
        is_color
    }

    /// `FamilyId`s of colour fonts explicitly selected by name in the active stack for `family`
    /// (or the mono-span stack when `mono_span` is true), in shaping order and excluding
    /// `symbol_families`, `math`, and `mono_scripts`.
    fn selected_color_family_ids(&mut self, family: rune_core::tok::Family, mono_span: bool) -> Vec<FamilyId> {
        let mut candidates = Vec::new();
        let system = self.system_mono.as_deref().unwrap_or_default();
        let collection = &mut self.font_cx.collection;
        let aliases = &self.family_aliases;
        let push_named_only = |collection: &mut Collection, list: Vec<FontFamilyName<'_>>, out: &mut Vec<FamilyId>| {
            for entry in list {
                if let FontFamilyName::Named(name) = entry
                    && let Some(id) = aliases.resolve_id(collection, &name)
                    && !out.contains(&id)
                {
                    out.push(id);
                }
            }
        };
        if mono_span {
            push_named_only(collection, family_list(&self.mono, system, self.sans.as_str()), &mut candidates);
        } else {
            match family {
                rune_core::tok::Family::Sans => {
                    push_named_only(collection, family_list(&self.sans, system, self.sans.as_str()), &mut candidates);
                }
                rune_core::tok::Family::Mono | rune_core::tok::Family::SystemMono => {
                    push_named_only(collection, family_list(&self.mono, system, self.sans.as_str()), &mut candidates);
                }
                rune_core::tok::Family::Named(list) => {
                    push_named_only(collection, named_list(list, system), &mut candidates);
                    push_named_only(collection, family_list(&self.sans, system, self.sans.as_str()), &mut candidates);
                }
            }
        }
        let mut color = Vec::new();
        for id in candidates {
            if self.is_color_family(id) {
                color.push(id);
            }
        }
        color
    }

    /// `FamilyId`s resolved from the app's opt-in `preferred_emoji` setting, lazily loading any
    /// installed system font it names on first emoji encounter. Empty when `preferred_emoji` is
    /// `None` or resolves to no registered family.
    fn preferred_emoji_family_ids(&mut self) -> Vec<FamilyId> {
        let Some(list) = self.preferred_emoji.clone() else {
            return Vec::new();
        };
        self.load_installed_emoji(&list);
        let mut ids = Vec::new();
        push_family_ids(&mut self.font_cx.collection, &self.family_aliases, emoji_family_list(&list), &mut ids);
        ids
    }

    /// Resolved family names for the app's opt-in `preferred_emoji` setting, in shaping order.
    pub(crate) fn preferred_emoji_family_names(&mut self) -> Vec<String> {
        let ids = self.preferred_emoji_family_ids();
        ids.into_iter()
            .filter_map(|id| self.font_cx.collection.family_name(id).map(str::to_owned))
            .collect()
    }

    /// Family names of colour fonts explicitly selected by name in the active stack for `family`
    /// (or the mono-span stack when `mono_span` is true), in shaping order.
    pub(crate) fn selected_color_family_names(&mut self, family: rune_core::tok::Family, mono_span: bool) -> Vec<String> {
        let ids = self.selected_color_family_ids(family, mono_span);
        ids.into_iter()
            .filter_map(|id| self.font_cx.collection.family_name(id).map(str::to_owned))
            .collect()
    }

    /// Active non-emoji `FamilyId`s in shaping order for `family` (or the mono-span stack when
    /// `mono_span` is true): primary families, optional `mono_scripts`, non-emoji
    /// `symbol_families`, and already-loaded `math`.
    pub(super) fn active_family_ids(&mut self, family: rune_core::tok::Family, mono_span: bool) -> Vec<FamilyId> {
        self.active_family_ids_inner(family, mono_span, true)
    }

    fn active_family_ids_inner(
        &mut self,
        family: rune_core::tok::Family,
        mono_span: bool,
        include_symbols: bool,
    ) -> Vec<FamilyId> {
        let mut ids = Vec::new();
        let system = self.system_mono.as_deref().unwrap_or_default();
        let mono_scripts = self.mono_scripts.as_deref().unwrap_or(&[]);
        let collection = &mut self.font_cx.collection;
        let aliases = &self.family_aliases;
        let push_tail = |collection: &mut Collection, primary: &str, extra: &[&'static str], ids: &mut Vec<FamilyId>| {
            push_family_ids(collection, aliases, family_list(primary, system, self.sans.as_str()), ids);
            push_named_ids(collection, aliases, extra.iter().copied(), ids);
            if include_symbols {
                push_named_ids(
                    collection,
                    aliases,
                    self.symbol_families.iter().copied().filter(|f| self.emoji != Some(*f) && !f.contains("Emoji")),
                    ids,
                );
            }
            if let Some(math) = self.math.as_deref() {
                push_named_ids(collection, aliases, math.iter().copied(), ids);
            }
        };
        if mono_span {
            push_tail(collection, &self.mono, mono_scripts, &mut ids);
            return ids;
        }
        match family {
            rune_core::tok::Family::Sans => push_tail(collection, &self.sans, &[], &mut ids),
            rune_core::tok::Family::Mono => push_tail(collection, &self.mono, mono_scripts, &mut ids),
            rune_core::tok::Family::Named(list) => {
                push_family_ids(collection, aliases, named_list(list, system), &mut ids);
                push_tail(collection, &self.sans, &[], &mut ids);
            }
            rune_core::tok::Family::SystemMono => {
                push_named_ids(collection, aliases, system.iter().map(String::as_str), &mut ids);
                push_tail(collection, &self.mono, mono_scripts, &mut ids);
            }
        }
        ids
    }

    /// Moves any characters in `pending` not covered by `families` into `missing` (and into
    /// `symbol_math` when `symbol_math` is `Some` and `needs_symbols` holds off Windows).
    fn drain_uncovered(
        &mut self,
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
            Some(FamilyCoverage::from_names(&mut self.font_cx.collection, &self.family_aliases, families.iter().copied(), attributes))
        };
        for ch in pending.drain(..) {
            if cov.as_mut().is_some_and(|c| c.covers(&mut self.font_cx, ch)) {
                continue;
            }
            if !self.fallbacks.asked.contains(&ch) && !missing.contains(&ch) {
                missing.push(ch);
            }
            if let Some(sm) = symbol_math.as_deref_mut()
                && !cfg!(windows)
                && self.math.is_none()
                && fallback::needs_symbols(ch)
                && !sm.contains(&ch)
            {
                sm.push(ch);
            }
        }
    }

    /// Loads the system fonts `text` needs and the active fonts lack, each the first time:
    /// a script's fallback (`fallback::SCRIPT_FONTS`), CJK fonts, math fonts, the colour emoji
    /// family, and (Windows) the font Windows falls back to for any other character; elsewhere
    /// the symbol families. Text the active resolved fonts already cover loads nothing.
    /// Active non-emoji `FamilyId`s for an inline [`crate::SpanFamily`].
    pub(super) fn span_family_ids(&mut self, family: &crate::SpanFamily) -> Vec<FamilyId> {
        match family {
            crate::SpanFamily::Sans => self.active_family_ids(rune_core::tok::Family::Sans, false),
            crate::SpanFamily::Mono => self.active_family_ids(rune_core::tok::Family::Mono, false),
            crate::SpanFamily::SystemMono => self.active_family_ids(rune_core::tok::Family::SystemMono, false),
            crate::SpanFamily::Named(list) => {
                let system = self.system_mono.as_deref().unwrap_or_default();
                let mut ids = Vec::new();
                push_family_ids(&mut self.font_cx.collection, &self.family_aliases, named_list(list, system), &mut ids);
                ids.extend(self.active_family_ids(rune_core::tok::Family::Sans, false));
                ids
            }
        }
    }

    /// Runs fallback discovery for `text` using `style`, span metadata, routed ranges, and `language`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn load_fallbacks(
        &mut self,
        text: &str,
        style: rune_core::tok::TextStyle,
        #[cfg_attr(not(any(windows, all(test, not(target_arch = "wasm32")))), allow(unused_variables))]
        spans: &[crate::Span],
        mono_spans: &crate::layout::span_map::SpanMap<()>,
        span_styles: &[crate::SpanStyle],
        routes: &[(std::ops::Range<usize>, fallback::Route)],
        language: Option<parley::fontique::Language>,
    ) {
        if text.is_ascii() || !self.allows_system_fonts() {
            return;
        }
        let locale = language.as_ref().map(|l| l.to_string());
        let font_style = if style.italic { parley::FontStyle::Italic } else { parley::FontStyle::Normal };
        let attributes = Attributes::new(
            parley::fontique::FontWidth::NORMAL,
            font_style,
            parley::FontWeight::new(style.weight),
        );
        let primary_ids = self.active_family_ids(style.family, false);
        let mut primary_cov = FamilyCoverage::from_ids(primary_ids, attributes);
        let mut mono_cov = (!mono_spans.is_empty() && style.family != rune_core::tok::Family::Mono)
            .then(|| FamilyCoverage::from_ids(self.active_family_ids(style.family, true), attributes));
        #[cfg(any(windows, all(test, not(target_arch = "wasm32"))))]
        let win_fast_enabled = self.windows_fast_path_dir().is_some();
        #[cfg(any(windows, all(test, not(target_arch = "wasm32"))))]
        let mut span_lookup = win_fast_enabled.then(|| SpanStyleLookup::new(style, spans));
        #[cfg(any(windows, all(test, not(target_arch = "wasm32"))))]
        let check_msyh_upgrade = span_lookup.as_ref().is_some_and(|l| {
            self.fallbacks.windows_fast.msyh.used()
                && !l.all_msyh.difference(self.fallbacks.windows_fast.msyh.known()).is_empty()
        });
        #[cfg(any(windows, all(test, not(target_arch = "wasm32"))))]
        let check_segoe_upgrade = span_lookup.as_ref().is_some_and(|l| {
            !self.fallbacks.text_symbols
                && self.fallbacks.windows_fast.segoe.has_loaded()
                && !l.all_segoe.difference(self.fallbacks.windows_fast.segoe.known()).is_empty()
        });
        #[cfg(any(windows, all(test, not(target_arch = "wasm32"))))]
        let (mut primary_no_sym_cov, mut mono_no_sym_cov): (Option<FamilyCoverage>, Option<FamilyCoverage>) =
            (None, None);
        let mut cjk_app_cov: Option<FamilyCoverage> = None;
        let mut cjk_loaded_cov: Option<FamilyCoverage> = None;
        let mut preferred_emoji_cov: Option<FamilyCoverage> = None;
        let mut selected_color_primary: Option<FamilyCoverage> = None;
        let mut selected_color_mono: Option<FamilyCoverage> = None;
        let mut keyboard_cov: Option<FamilyCoverage> = None;
        #[cfg(target_vendor = "apple")]
        let mut keyboard_apple_cov: Option<FamilyCoverage> = None;
        let mut span_covs: Vec<(std::ops::Range<usize>, FamilyCoverage)> = span_styles
            .iter()
            .filter_map(|s| {
                let fam = s.span_family()?;
                let ids = self.span_family_ids(fam);
                Some((s.range(), FamilyCoverage::from_ids(ids, attributes)))
            })
            .collect();
        let mut script_covs: rune_core::HashMap<[u8; 4], FamilyCoverage> = rune_core::HashMap::default();

        let (mut math, mut emoji, mut scripts) = (false, false, Vec::new());
        let (mut cjk, mut cjk_more, mut missing): (Vec<char>, Vec<char>, Vec<char>) = (Vec::new(), Vec::new(), Vec::new());
        let (mut emoji_chars, mut math_chars, mut symbol_math_chars): (Vec<char>, Vec<char>, Vec<char>) = (Vec::new(), Vec::new(), Vec::new());
        #[cfg(any(windows, all(test, not(target_arch = "wasm32"))))]
        let (mut cjk_weights, mut msyh_upgrade) = (MsyhWeights::NONE, MsyhWeights::NONE);
        #[cfg(any(windows, all(test, not(target_arch = "wasm32"))))]
        let (mut missing_segoe, mut segoe_upgrade) = (SegoeStyles::NONE, SegoeStyles::NONE);
        let cjk_done = self.fallbacks.cjk.contains(&locale);
        let mut route_cursor = 0usize;
        for (idx, ch) in text.char_indices() {
            if ch.is_ascii() {
                continue;
            }
            while route_cursor < routes.len() && routes[route_cursor].0.end <= idx {
                route_cursor += 1;
            }
            let route = routes.get(route_cursor).filter(|(r, _)| r.start <= idx).map(|(_, r)| *r);
            let mut has_span_family = false;
            if !matches!(route, Some(fallback::Route::Emoji | fallback::Route::Keyboard)) {
                if let Some((_, cov)) = span_covs.iter_mut().find(|(r, _)| r.start <= idx && idx < r.end) {
                    has_span_family = true;
                    if cov.covers(&mut self.font_cx, ch) {
                        continue;
                    }
                }
                if let Some(tag) = crate::fonts::script_fonts::char_script_tag(ch, &self.script_fallbacks) {
                    let cov = script_covs.entry(tag).or_insert_with(|| {
                        let names = self.script_fallbacks.get(&tag).map_or(&[][..], Vec::as_slice);
                        FamilyCoverage::from_names(
                            &mut self.font_cx.collection,
                            &self.family_aliases,
                            names.iter().map(String::as_str),
                            attributes,
                        )
                    });
                    if cov.covers(&mut self.font_cx, ch) {
                        continue;
                    }
                }
            }
            if let Some(i) = fallback::SCRIPT_FONTS.iter().position(|fonts| fonts.covers(ch)) {
                if self.scripts & (1 << i) == 0 {
                    self.scripts |= 1 << i;
                    scripts.push((i, ch));
                }
                continue;
            }
            if is_cjk(ch) {
                let run_covered = if has_span_family {
                    false
                } else {
                    let in_mono = !mono_spans.is_empty() && mono_spans.get(idx).is_some();
                    match (in_mono, mono_cov.as_mut()) {
                        (true, Some(cov)) => cov.covers(&mut self.font_cx, ch),
                        _ => primary_cov.covers(&mut self.font_cx, ch),
                    }
                };
                if run_covered {
                    continue;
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
                if app_cov.covers(&mut self.font_cx, ch) {
                    continue;
                }
                // The language's own CJK font, the first time a text in it has CJK.
                if !cjk_done && !cjk.contains(&ch) && cjk.len() < 64 {
                    cjk.push(ch);
                    #[cfg(any(windows, all(test, not(target_arch = "wasm32"))))]
                    if let Some(lookup) = span_lookup.as_mut() {
                        cjk_weights.insert(MsyhWeights::for_weight(lookup.weight_at(idx)));
                    }
                } else if !self.fallbacks.asked.contains(&ch) && !cjk_more.contains(&ch) {
                    // A character the CJK fonts loaded so far may lack (Simplified Chinese in a
                    // Japanese font): the platform names a font that has it, once per character.
                    // One they have is drawn in them, without asking: each lookup costs the UI
                    // thread a platform call, and a page of new kanji made dozens in one frame.
                    let loaded = cjk_loaded_cov.get_or_insert_with(|| FamilyCoverage::from_ids(self.fallbacks.system_cjk.clone(), attributes));
                    if !loaded.covers(&mut self.font_cx, ch) {
                        cjk_more.push(ch);
                        #[cfg(any(windows, all(test, not(target_arch = "wasm32"))))]
                        if let Some(lookup) = span_lookup.as_mut() {
                            cjk_weights.insert(MsyhWeights::for_weight(lookup.weight_at(idx)));
                        }
                    } else {
                        #[cfg(any(windows, all(test, not(target_arch = "wasm32"))))]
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
                    #[cfg(any(windows, all(test, not(target_arch = "wasm32"))))]
                    if cjk_done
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
                            if loaded.covers(&mut self.font_cx, ch) {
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
                        let ids = self.preferred_emoji_family_ids();
                        FamilyCoverage::from_ids(ids, attributes)
                    });
                    if pref_cov.covers(&mut self.font_cx, ch) {
                        continue;
                    }
                }
                let in_mono = !mono_spans.is_empty() && mono_spans.get(idx).is_some();
                let color_cov = if in_mono {
                    selected_color_mono.get_or_insert_with(|| {
                        let ids = self.selected_color_family_ids(style.family, true);
                        FamilyCoverage::from_ids(ids, attributes)
                    })
                } else {
                    selected_color_primary.get_or_insert_with(|| {
                        let ids = self.selected_color_family_ids(style.family, false);
                        FamilyCoverage::from_ids(ids, attributes)
                    })
                };
                if color_cov.covers(&mut self.font_cx, ch) {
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
                let cov = if !self.fallbacks.symbols && super::keyboard::prefers_apple_ui_symbol(ch) {
                    keyboard_apple_cov.get_or_insert_with(|| FamilyCoverage::from_ids(self.keyboard_coverage_ids(true), attributes))
                } else {
                    keyboard_cov.get_or_insert_with(|| FamilyCoverage::from_ids(self.keyboard_coverage_ids(false), attributes))
                };
                #[cfg(not(target_vendor = "apple"))]
                let cov = keyboard_cov.get_or_insert_with(|| FamilyCoverage::from_ids(self.keyboard_coverage_ids(false), attributes));
                cov.covers(&mut self.font_cx, ch)
            } else if has_span_family {
                false
            } else {
                let in_mono = !mono_spans.is_empty() && mono_spans.get(idx).is_some();
                match (in_mono, mono_cov.as_mut()) {
                    (true, Some(cov)) => cov.covers(&mut self.font_cx, ch),
                    _ => primary_cov.covers(&mut self.font_cx, ch),
                }
            };
            if covered {
                #[cfg(any(windows, all(test, not(target_arch = "wasm32"))))]
                if check_segoe_upgrade
                    && !has_span_family
                    && let Some(lookup) = span_lookup.as_mut()
                {
                    let (w, it) = lookup.style_at(idx);
                    let segoe = SegoeStyles::for_style(w, it);
                    if !self.fallbacks.windows_fast.segoe.known().contains(segoe)
                        && !segoe_upgrade.contains(segoe)
                    {
                        let in_mono = !mono_spans.is_empty() && mono_spans.get(idx).is_some();
                        let primary_only = if route == Some(fallback::Route::Keyboard) {
                            false
                        } else if in_mono && style.family != rune_core::tok::Family::Mono {
                            let cov = mono_no_sym_cov.get_or_insert_with(|| {
                                FamilyCoverage::from_ids(
                                    self.active_family_ids_inner(style.family, true, false),
                                    attributes,
                                )
                            });
                            cov.covers(&mut self.font_cx, ch)
                        } else {
                            let cov = primary_no_sym_cov.get_or_insert_with(|| {
                                FamilyCoverage::from_ids(
                                    self.active_family_ids_inner(style.family, false, false),
                                    attributes,
                                )
                            });
                            cov.covers(&mut self.font_cx, ch)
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
                #[cfg(any(windows, all(test, not(target_arch = "wasm32"))))]
                if let Some(lookup) = span_lookup.as_mut() {
                    let (w, it) = lookup.style_at(idx);
                    missing_segoe.insert(SegoeStyles::for_style(w, it));
                }
            }
            #[cfg(any(windows, all(test, not(target_arch = "wasm32"))))]
            let collect_non_win_symbol_math = !win_fast_enabled;
            #[cfg(not(any(windows, all(test, not(target_arch = "wasm32")))))]
            let collect_non_win_symbol_math = true;
            if collect_non_win_symbol_math
                && self.math.is_none()
                && fallback::needs_symbols(ch)
                && !symbol_math_chars.contains(&ch)
            {
                symbol_math_chars.push(ch);
            }
        }
        // Check already-loaded emoji/math fonts before deciding whether any fallback work is needed.
        if !emoji {
            let loaded_emoji = self.emoji;
            self.drain_uncovered(&mut emoji_chars, loaded_emoji.as_slice(), attributes, &mut missing, Some(&mut symbol_math_chars));
        }
        if !math {
            let loaded_math: Vec<&'static str> = self.math.as_deref().unwrap_or(&[]).to_vec();
            self.drain_uncovered(&mut math_chars, &loaded_math, attributes, &mut missing, None);
        }
        #[cfg(any(windows, all(test, not(target_arch = "wasm32"))))]
        let windows_upgrades_empty = msyh_upgrade.is_empty() && segoe_upgrade.is_empty();
        #[cfg(not(any(windows, all(test, not(target_arch = "wasm32")))))]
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
        // The first system font a launch loads, for its trace (`marks`).
        rune_core::marks::mark("text.fallback.begin");
        let _fallback = crate::profile::TextStageScope::enter(crate::profile::TextStage::SystemFallback);
        for (i, ch) in scripts {
            self.load_script_fallback_maybe_async(i, ch, locale.as_deref());
        }
        if !cjk.is_empty() || !cjk_more.is_empty() {
            cjk.extend(cjk_more);
            #[cfg(any(windows, all(test, not(target_arch = "wasm32"))))]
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
                #[cfg(any(windows, all(test, not(target_arch = "wasm32"))))]
                cjk_weights,
                #[cfg(any(windows, all(test, not(target_arch = "wasm32"))))]
                attributes,
            );
        } else {
            #[cfg(any(windows, all(test, not(target_arch = "wasm32"))))]
            if win_fast_enabled
                && !msyh_upgrade.is_empty()
                && super::windows_fast_path::is_simplified_chinese_locale(locale.as_deref())
            {
                self.load_msyh_weights_maybe_async(msyh_upgrade);
            }
        }
        if emoji && self.load_emoji_maybe_async() {
            let loaded_emoji = self.emoji;
            self.drain_uncovered(&mut emoji_chars, loaded_emoji.as_slice(), attributes, &mut missing, Some(&mut symbol_math_chars));
        }
        if math && self.load_math_maybe_async() {
            let loaded_math: Vec<&'static str> = self.math.as_deref().unwrap_or(&[]).to_vec();
            self.drain_uncovered(&mut math_chars, &loaded_math, attributes, &mut missing, None);
        }
        #[cfg(windows)]
        self.finish_windows_missing(missing, locale.as_deref(), missing_segoe, segoe_upgrade, style, attributes);
        #[cfg(not(windows))]
        {
            #[cfg(all(test, not(target_arch = "wasm32")))]
            if win_fast_enabled {
                self.finish_windows_missing(missing, locale.as_deref(), missing_segoe, segoe_upgrade, style, attributes);
                rune_core::marks::mark("text.fallback.loaded");
                return;
            }
            let mut symbols_ready = self.fallbacks.symbols;
            let mut kb_cov: Option<FamilyCoverage> = None;
            if !missing.is_empty() {
                if !symbols_ready {
                    symbols_ready = self.load_symbol_families_maybe_async(false);
                }
                if symbols_ready {
                    let non_emoji = SYMBOL_FAMILIES.iter().copied().filter(|f| self.emoji != Some(*f) && !f.contains("Emoji"));
                    let mut sym_cov = FamilyCoverage::from_names(&mut self.font_cx.collection, &self.family_aliases, non_emoji, attributes);
                    let kc = kb_cov.get_or_insert_with(|| FamilyCoverage::from_ids(self.keyboard_coverage_ids(false), attributes));
                    missing.retain(|&ch| {
                        let by_kb = fallback::is_keyboard_symbol(ch) && kc.covers(&mut self.font_cx, ch);
                        let by_sym = !by_kb && sym_cov.covers(&mut self.font_cx, ch);
                        if by_sym && fallback::is_keyboard_symbol(ch) {
                            self.fallbacks.asked.insert(ch);
                        }
                        !by_kb && !by_sym
                    });
                    if !missing.is_empty() {
                        self.load_missing_chars_maybe_async(
                            missing,
                            locale.as_deref(),
                            #[cfg(all(test, not(target_arch = "wasm32")))]
                            SegoeStyles::NONE,
                            #[cfg(all(test, not(target_arch = "wasm32")))]
                            attributes,
                        );
                    }
                }
            }
            if symbols_ready && self.math.is_none() && !symbol_math_chars.is_empty() {
                let non_emoji: Vec<&'static str> = self.symbol_families.iter().copied().filter(|f| self.emoji != Some(*f) && !f.contains("Emoji")).collect();
                let mut sym_cov = FamilyCoverage::from_names(&mut self.font_cx.collection, &self.family_aliases, non_emoji, attributes);
                let any_uncovered = symbol_math_chars.iter().any(|&ch| {
                    !sym_cov.covers(&mut self.font_cx, ch)
                        && !(fallback::is_keyboard_symbol(ch)
                            && kb_cov.get_or_insert_with(|| FamilyCoverage::from_ids(self.keyboard_coverage_ids(false), attributes)).covers(&mut self.font_cx, ch))
                });
                if any_uncovered {
                    let _ = self.load_math_maybe_async();
                }
            }
        }
        rune_core::marks::mark("text.fallback.loaded");
    }
}

/// Extracts the distinct non-Common/Inherited/Unknown ISO 15924 script tags of `chars`.
#[cfg(any(
    target_os = "android",
    all(unix, not(target_vendor = "apple"), not(target_os = "android")),
    all(test, not(target_arch = "wasm32")),
))]
pub(super) fn script_tags(chars: &[char]) -> Vec<[u8; 4]> {
    use icu_properties::{CodePointMapData, PropertyNamesShort, props::Script as UScript};
    let names = PropertyNamesShort::<UScript>::new();
    let mut scripts: Vec<[u8; 4]> = Vec::new();
    for &ch in chars {
        let script = CodePointMapData::<UScript>::new().get(ch);
        if matches!(script, UScript::Common | UScript::Inherited | UScript::Unknown) {
            continue;
        }
        let Some(tag) = names.get_locale_script(script) else {
            continue;
        };
        let Ok(bytes) = <[u8; 4]>::try_from(tag.as_str().as_bytes()) else {
            continue;
        };
        if !scripts.contains(&bytes) {
            scripts.push(bytes);
        }
    }
    scripts
}

/// Canonical `(script, locale)` cache key for fontconfig fallback queries, using fontique's own
/// [`parley::fontique::FallbackKey`] locale canonicalization so equivalent tags such as `"zh"`,
/// `"zh-CN"`, `"zh-Hans"`, and `"zh-Hans-CN"` share one entry without collapsing distinct CJK
/// locales (`"zh-TW"`/`"zh-Hant"`, `"zh-HK"`, `"zh-MO"`, `"zh-SG"`, `"ja"`, `"ko"`).
#[cfg(any(
    all(unix, not(target_vendor = "apple"), not(target_os = "android")),
    all(test, not(target_arch = "wasm32")),
))]
pub(super) fn canonical_script_cache_key(
    script: [u8; 4],
    locale: Option<&str>,
) -> ([u8; 4], Option<parley::fontique::Language>) {
    let language = locale.and_then(|tag| parley::fontique::Language::parse(tag).ok());
    let key = parley::fontique::FallbackKey::new(
        parley::fontique::Script::from_bytes(script),
        language.as_ref(),
    );
    (script, key.locale())
}
