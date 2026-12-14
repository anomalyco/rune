//! Font family resolution, glyph coverage checks, and script cache keys.

mod load;

use std::rc::Rc;

use parley::fontique::{
    Attributes, Blob, CharmapIndex, Collection, FamilyId, QueryFamily, QueryStatus,
};
use parley::{FontContext, FontFamilyName};

use crate::{TextSystem, family_list, named_list};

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
pub(super) fn push_family_ids<'a>(
    collection: &mut Collection,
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
pub(super) fn push_named_ids<'a>(
    collection: &mut Collection,
    aliases: &crate::fonts::aliases::FamilyAliases,
    names: impl IntoIterator<Item = &'a str>,
    out: &mut Vec<FamilyId>,
) {
    let resolve = |name| aliases.resolve_id(collection, name);
    push_unique(out, names.into_iter().filter_map(resolve));
}

/// Lazy per-family charmap cache for a stack of resolved `FamilyId`s.
///
/// Families are queried through `fontique::Query` one at a time, only when earlier families do
/// not map the requested character, matching Parley's own face selection and charmap rules.
pub(super) struct FamilyCoverage {
    ids: Rc<[FamilyId]>,
    resolved: usize,
    faces: Vec<(Blob<u8>, CharmapIndex)>,
    attributes: Attributes,
}

impl FamilyCoverage {
    pub(super) fn from_ids(ids: impl Into<Rc<[FamilyId]>>, attributes: Attributes) -> Self {
        Self { ids: ids.into(), resolved: 0, faces: Vec::new(), attributes }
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

/// `list` without the loaded colour emoji family (`emoji`) or any other `Emoji` family.
fn non_emoji(list: &[&'static str], emoji: Option<&str>) -> impl Iterator<Item = &'static str> {
    let keep = move |f: &&'static str| emoji != Some(*f) && !f.contains("Emoji");
    list.iter().copied().filter(keep)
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
        use rune_core::tok::Family;
        let mut candidates = Vec::new();
        let system = self.system_mono.as_deref().unwrap_or_default();
        let collection = &mut self.font_cx.collection;
        let aliases = &self.family_aliases;
        let mut push_named_only = |list: Vec<FontFamilyName<'_>>| {
            let names = list.iter().filter_map(|entry| match entry {
                FontFamilyName::Named(name) => Some(&**name),
                FontFamilyName::Generic(_) => None,
            });
            push_named_ids(collection, aliases, names, &mut candidates);
        };
        let mono = mono_span || matches!(family, Family::Mono | Family::SystemMono);
        if !mono_span && let Family::Named(list) = family {
            push_named_only(named_list(list, system));
        }
        let primary = if mono { &self.mono } else { &self.sans };
        push_named_only(family_list(primary, system, &self.sans));
        candidates.retain(|&id| self.is_color_family(id));
        candidates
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
    /// `symbol_families`, and already-loaded `math`. Cached in `family_stacks` for O(1) hits.
    pub(crate) fn active_family_ids(&mut self, family: rune_core::tok::Family, mono_span: bool) -> Rc<[FamilyId]> {
        self.sync_family_stacks();
        if mono_span {
            if let Some(cached) = self.family_stacks.mono_ids() {
                return cached;
            }
            let ids: Rc<[FamilyId]> = Rc::from(self.active_family_ids_inner(family, true, true));
            self.family_stacks.set_mono_ids(Rc::clone(&ids));
            return ids;
        }
        match family {
            rune_core::tok::Family::Sans => {
                if let Some(cached) = self.family_stacks.sans_ids() {
                    return cached;
                }
                let ids: Rc<[FamilyId]> = Rc::from(self.active_family_ids_inner(family, false, true));
                self.family_stacks.set_sans_ids(Rc::clone(&ids));
                ids
            }
            rune_core::tok::Family::Mono => {
                if let Some(cached) = self.family_stacks.mono_ids() {
                    return cached;
                }
                let ids: Rc<[FamilyId]> = Rc::from(self.active_family_ids_inner(family, false, true));
                self.family_stacks.set_mono_ids(Rc::clone(&ids));
                ids
            }
            rune_core::tok::Family::SystemMono => {
                if let Some(cached) = self.family_stacks.system_mono_ids() {
                    return cached;
                }
                let ids: Rc<[FamilyId]> = Rc::from(self.active_family_ids_inner(family, false, true));
                self.family_stacks.set_system_mono_ids(Rc::clone(&ids));
                ids
            }
            rune_core::tok::Family::Named(list) => {
                if let Some(cached) = self.family_stacks.named_ids(list) {
                    return cached;
                }
                let ids: Rc<[FamilyId]> = Rc::from(self.active_family_ids_inner(family, false, true));
                self.family_stacks.set_named_ids(list, Rc::clone(&ids));
                ids
            }
        }
    }

    fn active_family_ids_inner(
        &mut self,
        family: rune_core::tok::Family,
        mono_span: bool,
        include_symbols: bool,
    ) -> Vec<FamilyId> {
        let mut ids = Vec::new();
        let lazy_pua = self.active_lazy_pua_families();
        let system = self.system_mono.as_deref().unwrap_or_default();
        let mono_scripts = self.mono_scripts.as_deref().unwrap_or(&[]);
        let collection = &mut self.font_cx.collection;
        let aliases = &self.family_aliases;
        let push_tail = |collection: &mut Collection, primary: &str, extra: &[&'static str], ids: &mut Vec<FamilyId>| {
            push_family_ids(collection, aliases, family_list(primary, system, self.sans.as_str()), ids);
            push_named_ids(collection, aliases, extra.iter().copied(), ids);
            push_named_ids(collection, aliases, lazy_pua.iter().map(String::as_str), ids);
            if include_symbols {
                let symbols = non_emoji(&self.symbol_families, self.emoji);
                push_named_ids(collection, aliases, symbols, ids);
            }
            if let Some(math) = self.math.as_deref() {
                push_named_ids(collection, aliases, math.iter().copied(), ids);
            }
        };
        match family {
            _ if mono_span => push_tail(collection, &self.mono, mono_scripts, &mut ids),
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

    /// Active non-emoji `FamilyId`s for an inline [`crate::SpanFamily`].
    pub(super) fn span_family_ids(&mut self, family: &crate::SpanFamily) -> Rc<[FamilyId]> {
        match family {
            crate::SpanFamily::Sans => self.active_family_ids(rune_core::tok::Family::Sans, false),
            crate::SpanFamily::Mono => self.active_family_ids(rune_core::tok::Family::Mono, false),
            crate::SpanFamily::SystemMono => self.active_family_ids(rune_core::tok::Family::SystemMono, false),
            crate::SpanFamily::Named(list) => {
                let sans_ids = self.active_family_ids(rune_core::tok::Family::Sans, false);
                let system = self.system_mono.as_deref().unwrap_or_default();
                let mut ids = Vec::new();
                push_family_ids(&mut self.font_cx.collection, &self.family_aliases, named_list(list, system), &mut ids);
                ids.extend_from_slice(&sans_ids);
                Rc::from(ids)
            }
        }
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
