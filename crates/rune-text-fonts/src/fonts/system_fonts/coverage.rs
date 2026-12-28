//! Font family resolution, glyph coverage checks, and script cache keys.

mod load;
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown", not(any(test, feature = "test-hooks")))))]
mod scratch;

use std::rc::Rc;

use crate::fonts::css::FontFamilyName;

use crate::fonts::collection::{FaceInfo, FamilyId, FontCollection as Collection};
use crate::fonts::active_ids::NnbspCovKey;
use crate::fonts::locale::{Attributes, FontStyle, FontWeight, FontWidth};
#[cfg(any(
    all(unix, not(target_vendor = "apple"), not(target_os = "android")),
    all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")),
))]
use crate::fonts::locale::{FallbackKey, Language, Script};

use crate::fonts::FontState;
use crate::fonts::state::ActiveFamilyIdCache;
use super::{family_list, named_list};

use super::{emoji_family_list, reader_has_color_table};

/// Appends each of `ids` not already in `out`, preserving order.
fn push_unique(out: &mut Vec<FamilyId>, ids: impl IntoIterator<Item = FamilyId>) {
    for id in ids {
        if !out.contains(&id) {
            out.push(id);
        }
    }
}

/// Resolves `names` to deduplicated `FamilyId`s in `collection`, preserving order.
pub fn push_family_ids<'a>(
    collection: &Collection,
    aliases: &crate::fonts::aliases::FamilyAliases,
    names: impl IntoIterator<Item = FontFamilyName<'a>>,
    out: &mut Vec<FamilyId>,
) {
    for family in names {
        match family {
            FontFamilyName::Named(name) => push_named_ids(collection, aliases, [&*name], out),
            FontFamilyName::Generic(g) => push_unique(out, collection.generic_families(g)),
        }
    }
}

/// Resolves named family strings to deduplicated `FamilyId`s in `collection`, preserving order.
pub fn push_named_ids<'a>(
    collection: &Collection,
    aliases: &crate::fonts::aliases::FamilyAliases,
    names: impl IntoIterator<Item = &'a str>,
    out: &mut Vec<FamilyId>,
) {
    let resolve = |name| aliases.resolve_id(collection, name);
    push_unique(out, names.into_iter().filter_map(resolve));
}

/// Lazy per-family charmap cache for a stack of resolved `FamilyId`s.
///
/// Families are queried through `FontCollection` one at a time, only when earlier families do
/// not map the requested character, matching Parley's own face selection and charmap rules.
pub struct FamilyCoverage {
    ids: Rc<[FamilyId]>,
    resolved: usize,
    faces: Vec<FaceInfo>,
    attributes: Attributes,
}

impl FamilyCoverage {
    pub fn from_ids(ids: impl Into<Rc<[FamilyId]>>, attributes: Attributes) -> Self {
        Self { ids: ids.into(), resolved: 0, faces: Vec::new(), attributes }
    }

    pub fn from_names<'a>(
        collection: &Collection,
        aliases: &crate::fonts::aliases::FamilyAliases,
        names: impl IntoIterator<Item = &'a str>,
        attributes: Attributes,
    ) -> Self {
        let mut ids = Vec::new();
        push_named_ids(collection, aliases, names, &mut ids);
        Self::from_ids(ids, attributes)
    }

    pub fn covers(&mut self, fonts: &Collection, ch: char) -> bool {
        if faces_cover(&self.faces, ch) {
            return true;
        }
        while self.resolved < self.ids.len() {
            let id = self.ids[self.resolved];
            self.resolved += 1;
            let start = self.faces.len();
            self.faces.extend(fonts.matching_faces(id, self.attributes));
            if faces_cover(&self.faces[start..], ch) {
                return true;
            }
        }
        false
    }
}

/// `list` without the loaded colour emoji family (`emoji`) or any other `Emoji` family.
fn non_emoji(list: &[&'static str], emoji: Option<&str>) -> impl Iterator<Item = &'static str> {
    let keep = move |f: &&'static str| emoji != Some(*f) && !f.contains("Emoji");
    list.iter().copied().filter(keep)
}

fn faces_cover(faces: &[FaceInfo], ch: char) -> bool {
    faces.iter().any(|face| {
        face.allows_char(ch)
            && face
                .charmap_index()
                .charmap(face.blob().as_ref())
                .is_some_and(|map| map.map(ch).is_some_and(|gid| gid != 0))
    })
}

fn get_active_family_ids(
    cache: &ActiveFamilyIdCache,
    family: rune_core::tok::Family,
    mono_span: bool,
) -> Option<Rc<[FamilyId]>> {
    if mono_span {
        return cache.mono_ids();
    }
    match family {
        rune_core::tok::Family::Sans => cache.sans_ids(),
        rune_core::tok::Family::Mono => cache.mono_ids(),
        rune_core::tok::Family::SystemMono => cache.system_mono_ids(),
        rune_core::tok::Family::Named(list) => cache.named_ids(list),
    }
}

fn set_active_family_ids(
    cache: &mut ActiveFamilyIdCache,
    family: rune_core::tok::Family,
    mono_span: bool,
    ids: Rc<[FamilyId]>,
) {
    if mono_span {
        cache.set_mono_ids(ids);
        return;
    }
    match family {
        rune_core::tok::Family::Sans => cache.set_sans_ids(ids),
        rune_core::tok::Family::Mono => cache.set_mono_ids(ids),
        rune_core::tok::Family::SystemMono => cache.set_system_mono_ids(ids),
        rune_core::tok::Family::Named(list) => cache.set_named_ids(list, ids),
    }
}

impl FontState {
    /// Whether family `id`'s default (or first) face carries a colour glyph table (`COLR`, `CBDT`
    /// or `sbix`), cached per `FamilyId` and read through `source_cache`.
    pub fn is_color_family(&mut self, id: FamilyId) -> bool {
        if let Some(&cached) = self.fallbacks.color_families.get(&id) {
            return cached;
        }
        let is_color = self
            .fonts
            .family(id)
            .and_then(|f| f.default_font().or_else(|| f.fonts().first()).cloned())
            .is_some_and(|font| {
                font.is_color()
                    || reader_has_color_table(
                        &mut std::io::Cursor::new(font.blob().as_ref()),
                        Some(font.index()),
                    )
            });
        self.fallbacks.color_families.insert(id, is_color);
        is_color
    }

    /// `FamilyId`s of colour fonts explicitly selected by name in the active stack for `family`
    /// (or the mono-span stack when `mono_span` is true) plus loaded on-demand fallback colour
    /// fonts, in shaping order and excluding `symbol_families`, `math`, and `mono_scripts`.
    fn selected_color_family_ids_inner(&mut self, slot: (&str, &str), named: Option<&str>, mono: bool) -> Vec<FamilyId> {
        let mut candidates = Vec::new();
        let system = self.system_mono.as_deref().unwrap_or_default();
        let on_demand = self.on_demand_fallback_families();
        let collection = &self.fonts;
        let aliases = &self.family_aliases;
        let mut push_named_only = |list: Vec<FontFamilyName<'_>>| {
            let names = list.iter().filter_map(|entry| match entry {
                FontFamilyName::Named(name) => Some(&**name),
                FontFamilyName::Generic(_) => None,
            });
            push_named_ids(collection, aliases, names, &mut candidates);
        };
        if let Some(list) = named {
            push_named_only(named_list(list, system));
        }
        let primary = if mono { slot.1 } else { slot.0 };
        push_named_only(family_list(primary, system, slot.0));
        push_named_ids(collection, aliases, on_demand.iter().map(String::as_str), &mut candidates);
        candidates.retain(|&id| self.is_color_family(id));
        candidates
    }

    fn selected_color_family_ids(&mut self, slot: (&str, &str), family: rune_core::tok::Family, mono_span: bool) -> Vec<FamilyId> {
        use rune_core::tok::Family;
        let mono = mono_span || matches!(family, Family::Mono | Family::SystemMono);
        let named = match family {
            Family::Named(list) if !mono_span => Some(list),
            _ => None,
        };
        self.selected_color_family_ids_inner(slot, named, mono)
    }

    /// Family names of colour fonts explicitly selected by an inline [`rune_text_types::SpanFamily`]
    /// (plus its slot fallback and loaded on-demand fallback colour fonts), in shaping order.
    pub fn selected_color_family_names_for_span(
        &mut self,
        slot: (&str, &str),
        family: &rune_text_types::SpanFamily,
    ) -> Vec<String> {
        let (named, mono) = match family {
            rune_text_types::SpanFamily::Sans => (None, false),
            rune_text_types::SpanFamily::Mono | rune_text_types::SpanFamily::SystemMono => (None, true),
            rune_text_types::SpanFamily::Named(list) => (Some(list.as_str()), false),
        };
        self.selected_color_family_ids_inner(slot, named, mono)
            .into_iter()
            .filter_map(|id| self.fonts.family_name(id).map(|s| s.to_string()))
            .collect()
    }

    /// Target-independent resolver for [`Self::fallback_emoji_families`].
    ///
    /// Returns `self.emoji` when loaded, else `&["Rune Platform"]` when `use_platform_face` is
    /// `true`, system fonts are allowed, and the synthetic platform face is registered. Leaves
    /// `self.emoji` and `emoji_family()` untouched.
    pub fn fallback_emoji_families_with(&self, use_platform_face: bool) -> &[&'static str] {
        if self.emoji.is_some() {
            return self.emoji.as_slice();
        }
        if use_platform_face
            && self.allows_system_fonts()
            && self.fonts.family_id(crate::fonts::web_fallback::PLATFORM_FAMILY_NAME).is_some()
        {
            const PLATFORM: &[&str] = &[crate::fonts::web_fallback::PLATFORM_FAMILY_NAME];
            return PLATFORM;
        }
        &[]
    }

    /// Fallback emoji families tried by `Route::Emoji` after explicit `preferred_emoji` and
    /// selected colour fonts.
    ///
    /// On browser `wasm32` (`web-browser`), falls back to `"Rune Platform"` while system fonts are
    /// allowed and the platform face is registered so emoji with monochrome base glyphs in text
    /// fonts still reach the browser's colour emoji stack.
    pub fn fallback_emoji_families(&self) -> &[&'static str] {
        #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser"))]
        let use_platform_face = true;
        #[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser")), any(test, feature = "test-hooks")))]
        let use_platform_face = self.fallbacks.platform_emoji_fallback;
        #[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser")), not(any(test, feature = "test-hooks"))))]
        let use_platform_face = false;
        self.fallback_emoji_families_with(use_platform_face)
    }

    /// `FamilyId`s resolved from the app's opt-in `preferred_emoji` setting, lazily loading any
    /// installed system font it names on first emoji encounter. Empty when `preferred_emoji` is
    /// `None` or resolves to no registered family.
    fn preferred_emoji_family_ids(&mut self, slot: (&str, &str)) -> Vec<FamilyId> {
        let Some(list) = self.preferred_emoji.clone() else {
            return Vec::new();
        };
        self.load_installed_emoji(slot, &list);
        let mut ids = Vec::new();
        push_family_ids(&self.fonts, &self.family_aliases, emoji_family_list(&list), &mut ids);
        ids
    }

    /// Resolved family names for the app's opt-in `preferred_emoji` setting, in shaping order.
    pub fn preferred_emoji_family_names(&mut self, slot: (&str, &str)) -> Vec<String> {
        let ids = self.preferred_emoji_family_ids(slot);
        ids.into_iter()
            .filter_map(|id| self.fonts.family_name(id).map(|s| s.to_string()))
            .collect()
    }

    /// Family names of colour fonts explicitly selected by name in the active stack for `family`
    /// (or the mono-span stack when `mono_span` is true), in shaping order.
    pub fn selected_color_family_names(&mut self, slot: (&str, &str), family: rune_core::tok::Family, mono_span: bool) -> Vec<String> {
        let ids = self.selected_color_family_ids(slot, family, mono_span);
        ids.into_iter()
            .filter_map(|id| self.fonts.family_name(id).map(|s| s.to_string()))
            .collect()
    }

    /// Whether the active non-emoji stack for `family` (or the mono-span stack when `mono_span`
    /// is true) covers `U+202F` (NNBSP) for `(weight, italic)`.
    ///
    /// Returns `false` for `Family::Named` so callers fall through to full `load_fallbacks`.
    /// Cached inline in [`ActiveFamilyIdCache`] and invalidated on slot, alias, epoch, and
    /// `FontCollection::cache_identity` changes.
    pub fn active_covers_nnbsp_cached(
        &mut self,
        slot: (&str, &str),
        family: rune_core::tok::Family,
        weight: f32,
        italic: bool,
        mono_span: bool,
    ) -> bool {
        let stack_kind = if mono_span {
            1
        } else {
            match family {
                rune_core::tok::Family::Sans => 0,
                rune_core::tok::Family::Mono => 1,
                rune_core::tok::Family::SystemMono => 2,
                rune_core::tok::Family::Named(_) => return false,
            }
        };
        let key = NnbspCovKey {
            stack_kind,
            weight_bits: if weight == 0.0 { 0.0_f32.to_bits() } else { weight.to_bits() },
            italic,
        };
        self.sync_active_ids(slot);
        let identity = self.fonts.cache_identity();
        if let Some(covered) = self.active_ids.nnbsp_covered(identity, key) {
            return covered;
        }
        let ids = self.active_family_ids(slot, family, mono_span);
        let font_style = if italic { FontStyle::Italic } else { FontStyle::Normal };
        let attrs = Attributes::new(FontWidth::NORMAL, font_style, FontWeight::new(weight));
        let covered = FamilyCoverage::from_ids(ids, attrs).covers(&self.fonts, '\u{202F}');
        if self.fonts.cache_identity() == identity {
            self.active_ids.set_nnbsp_covered(identity, key, covered);
        }
        covered
    }

    /// Whether Windows' `Segoe UI` direct fast-path style-upgrade check must run in
    /// `load_fallbacks` (always `false` off Windows without `test-hooks` and on `wasm32`).
    #[inline]
    pub fn needs_segoe_upgrade_check(&self) -> bool {
        #[cfg(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
        {
            !self.fallbacks.text_symbols && self.fallbacks.windows_fast.segoe.has_loaded()
        }
        #[cfg(not(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))))]
        {
            false
        }
    }

    /// Active non-emoji `FamilyId`s in shaping order for `family` (or the mono-span stack when
    /// `mono_span` is true): primary families, optional `mono_scripts`, non-emoji
    /// `symbol_families`, and already-loaded `math`. Cached in [`ActiveFamilyIdCache`] for O(1)
    /// hits.
    pub fn active_family_ids(&mut self, slot: (&str, &str), family: rune_core::tok::Family, mono_span: bool) -> Rc<[FamilyId]> {
        self.sync_active_ids(slot);
        if let Some(cached) = get_active_family_ids(&self.active_ids, family, mono_span) {
            return cached;
        }
        let ids: Rc<[FamilyId]> = Rc::from(self.active_family_ids_inner(slot, family, mono_span, true));
        set_active_family_ids(&mut self.active_ids, family, mono_span, Rc::clone(&ids));
        ids
    }

    fn active_family_ids_inner(
        &mut self,
        slot: (&str, &str),
        family: rune_core::tok::Family,
        mono_span: bool,
        include_symbols: bool,
    ) -> Vec<FamilyId> {
        let mut ids = Vec::new();
        let lazy_pua = self.active_lazy_pua_families();
        let system = self.system_mono.as_deref().unwrap_or_default();
        let mono_scripts = self.mono_scripts.as_deref().unwrap_or(&[]);
        let collection = &self.fonts;
        let aliases = &self.family_aliases;
        let push_tail = |collection: &Collection, primary: &str, extra: &[&'static str], ids: &mut Vec<FamilyId>| {
            push_family_ids(collection, aliases, family_list(primary, system, slot.0), ids);
            push_named_ids(collection, aliases, extra.iter().copied(), ids);
            push_named_ids(collection, aliases, lazy_pua.iter().map(String::as_str), ids);
            if include_symbols {
                let symbols = non_emoji(&self.symbol_families, self.emoji);
                push_named_ids(collection, aliases, symbols, ids);
                if let Some(math) = self.math.as_deref() {
                    push_named_ids(collection, aliases, math.iter().copied(), ids);
                }
            }
        };
        match family {
            _ if mono_span => push_tail(collection, slot.1, mono_scripts, &mut ids),
            rune_core::tok::Family::Sans => push_tail(collection, slot.0, &[], &mut ids),
            rune_core::tok::Family::Mono => push_tail(collection, slot.1, mono_scripts, &mut ids),
            rune_core::tok::Family::Named(list) => {
                push_family_ids(collection, aliases, named_list(list, system), &mut ids);
                push_tail(collection, slot.0, &[], &mut ids);
            }
            rune_core::tok::Family::SystemMono => {
                push_named_ids(collection, aliases, system.iter().map(String::as_str), &mut ids);
                push_tail(collection, slot.1, mono_scripts, &mut ids);
            }
        }
        ids
    }

    /// Active non-emoji `FamilyId`s for an inline [`rune_text_types::SpanFamily`].
    pub fn span_family_ids(&mut self, slot: (&str, &str), family: &rune_text_types::SpanFamily) -> Rc<[FamilyId]> {
        match family {
            rune_text_types::SpanFamily::Sans => self.active_family_ids(slot, rune_core::tok::Family::Sans, false),
            rune_text_types::SpanFamily::Mono => self.active_family_ids(slot, rune_core::tok::Family::Mono, false),
            rune_text_types::SpanFamily::SystemMono => self.active_family_ids(slot, rune_core::tok::Family::SystemMono, false),
            rune_text_types::SpanFamily::Named(list) => {
                let sans_ids = self.active_family_ids(slot, rune_core::tok::Family::Sans, false);
                let system = self.system_mono.as_deref().unwrap_or_default();
                let mut ids = Vec::new();
                push_family_ids(&self.fonts, &self.family_aliases, named_list(list, system), &mut ids);
                ids.extend_from_slice(&sans_ids);
                Rc::from(ids)
            }
        }
    }

    /// Explicit (symbol- and math-tail-free) `FamilyId`s for an inline [`rune_text_types::SpanFamily`].
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown", not(any(test, feature = "test-hooks")))))]
    pub(super) fn span_explicit_family_ids(&mut self, slot: (&str, &str), family: &rune_text_types::SpanFamily) -> Vec<FamilyId> {
        match family {
            rune_text_types::SpanFamily::Sans => self.active_family_ids_inner(slot, rune_core::tok::Family::Sans, false, false),
            rune_text_types::SpanFamily::Mono => self.active_family_ids_inner(slot, rune_core::tok::Family::Mono, false, false),
            rune_text_types::SpanFamily::SystemMono => self.active_family_ids_inner(slot, rune_core::tok::Family::SystemMono, false, false),
            rune_text_types::SpanFamily::Named(list) => {
                let mut ids = Vec::new();
                let system = self.system_mono.as_deref().unwrap_or_default();
                push_family_ids(&self.fonts, &self.family_aliases, named_list(list, system), &mut ids);
                ids.extend(self.active_family_ids_inner(slot, rune_core::tok::Family::Sans, false, false));
                ids
            }
        }
    }
}

/// Extracts the distinct non-Common/Inherited/Unknown ISO 15924 script tags of `chars`,
/// appending `Hani` when `chars` contains `Common`-script CJK punctuation, symbols, or
/// fullwidth forms without any explicit CJK script letter.
#[cfg(any(
    target_os = "android",
    all(unix, not(target_vendor = "apple"), not(target_os = "android")),
    all(test, not(target_arch = "wasm32")),
))]
pub fn script_tags(chars: &[char]) -> Vec<[u8; 4]> {
    let mut scripts: Vec<[u8; 4]> = Vec::new();
    let mut has_cjk_script = false;
    let mut has_cjk_common = false;
    for &ch in chars {
        let script = rune_unicode::script(ch);
        if script.is_neutral() {
            has_cjk_common |= crate::fonts::script_fonts::is_cjk_common_char(ch, script);
            continue;
        }
        has_cjk_script |= script.is_cjk();
        let Some(bytes) = crate::fonts::script_fonts::script_iso_tag(script) else {
            continue;
        };
        if !scripts.contains(&bytes) {
            scripts.push(bytes);
        }
    }
    if has_cjk_common && !has_cjk_script {
        scripts.push(*b"Hani");
    }
    scripts
}

/// Canonical `(script, locale)` cache key for fontconfig fallback queries, using Rune's
/// [`FallbackKey`] locale canonicalization so equivalent tags such as `"zh"`,
/// `"zh-CN"`, `"zh-Hans"`, and `"zh-Hans-CN"` share one entry without collapsing distinct CJK
/// locales (`"zh-TW"`/`"zh-Hant"`, `"zh-HK"`, `"zh-MO"`, `"zh-SG"`, `"ja"`, `"ko"`).
#[cfg(any(
    all(unix, not(target_vendor = "apple"), not(target_os = "android")),
    all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")),
))]
pub fn canonical_script_cache_key(
    script: [u8; 4],
    locale: Option<&str>,
) -> ([u8; 4], Option<Language>) {
    let language = locale.and_then(|tag| Language::parse(tag).ok());
    let key = FallbackKey::new(Script::from_bytes(script), language.as_ref());
    (script, key.locale())
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "coverage_tests.rs"]
mod tests;
