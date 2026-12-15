//! Per-font-family default OpenType features, scoped strictly to runs resolved to that family.
//!
//! Registering default OpenType features for a font family (for example `"Inter"` -> `"'ss05' 1"`)
//! applies those features **only** to shaped runs that actually resolve to a face of that family.
//! Fallback fonts, emoji fonts, other scripts, inline monospace runs, and switched system fonts
//! never inherit another family's defaults. Explicit style (`TextStyle::features`), element
//! (`El::font_features`), and span (`SpanStyle::feature` / `SpanStyle::features_css`) features
//! layer on top and override matching 4-byte tags.

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::hash::{Hash, Hasher};
use std::ops::Range;
use std::rc::Rc;

use super::blob::BlobBytes;
use super::collection::FontCollection as Collection;
use parley::{FontFeature, FontFeatures, RangedBuilder, StyleProperty};
use rune_core::tok::Family;
use skrifa::string::StringId;
use skrifa::{FontRef, MetadataProvider};

use crate::fonts::aliases::{FamilyAliases, to_lowercase_owned};
use crate::layout::hash::KeyHasher;
use crate::layout::span::{LIGATURES_OFF, LIGATURES_ON, parse_css_features, push_feature};
use crate::layout::span_map::SpanMap;
use crate::{Ink, SpanStyle, TextSystem, measure};

/// Canonical per-font-family OpenType feature map: lowercase family name -> deduplicated
/// `(4-byte tag, value)` list.
#[doc(hidden)]
pub type FamilyFeatureMap = BTreeMap<String, Vec<([u8; 4], u16)>>;

/// Maximum cached `(blob_id, face_index)` -> family defaults entries per `TextSystem`.
const MAX_BLOB_CACHE: usize = 512;

/// Resolved per-range feature override emitted when a shaped run's resolved font family has
/// different default OpenType features from Pass 1's predicted defaults.
pub(crate) struct FamilyFeatureOverride {
    pub(crate) range: Range<usize>,
    pub(crate) features: Vec<FontFeature>,
    pub(crate) is_mono: bool,
}

/// Normalizes a font family name for per-family feature lookup: trims whitespace, strips matching
/// single or double CSS quotes, and folds to Unicode lowercase. Returns `None` for empty names.
#[doc(hidden)]
pub fn normalize_family_feature_key(family: &str) -> Option<String> {
    let mut s = family.trim();
    if s.len() >= 2
        && ((s.starts_with('"') && s.ends_with('"')) || (s.starts_with('\'') && s.ends_with('\'')))
    {
        s = s[1..s.len() - 1].trim();
    }
    if s.is_empty() {
        return None;
    }
    Some(to_lowercase_owned(s))
}

/// Deduplicates `(tag, value)` pairs with later values winning on identical 4-byte tags.
#[doc(hidden)]
pub fn normalize_feature_list(
    features: impl IntoIterator<Item = ([u8; 4], u16)>,
) -> Vec<([u8; 4], u16)> {
    let mut out = Vec::new();
    for (tag, value) in features {
        push_feature(&mut out, tag, value);
    }
    out
}

/// Builds a normalized [`FamilyFeatureMap`] from `(family, css_features)` pairs. Entries with an
/// empty family name or empty parsed CSS feature list remove any earlier entry for that family.
#[doc(hidden)]
pub fn build_family_feature_map<F, C>(entries: impl IntoIterator<Item = (F, C)>) -> FamilyFeatureMap
where
    F: AsRef<str>,
    C: AsRef<str>,
{
    let mut map = FamilyFeatureMap::new();
    for (family, css) in entries {
        let Some(key) = normalize_family_feature_key(family.as_ref()) else {
            continue;
        };
        let feats = parse_css_features(css.as_ref());
        if feats.is_empty() {
            map.remove(&key);
        } else {
            map.insert(key, feats);
        }
    }
    map
}

/// Deterministic 64-bit hash of `map`, returning `0` iff `map` is empty so empty maps keep
/// plain cache keys bit-identical with zero overhead.
pub(crate) fn family_features_map_hash(map: &FamilyFeatureMap) -> u64 {
    if map.is_empty() {
        return 0;
    }
    let mut h = KeyHasher::default();
    0x6661_6d66_6561_7401u64.hash(&mut h);
    for (family, feats) in map {
        family.hash(&mut h);
        feats.hash(&mut h);
    }
    let v = h.finish();
    if v == 0 { 1 } else { v }
}

#[derive(Default)]
struct ChosenFamilyFeatures {
    epoch: u64,
    map: FamilyFeatureMap,
}

thread_local! {
    /// Per-thread per-family default OpenType features chosen via [`set_family_features`],
    /// `Tx::set_family_features`, or `Runtime::set_family_features`. Windows, overlays, and
    /// [`TextSystem`]s on this thread follow on their next layout while parallel test threads stay
    /// isolated.
    static CHOSEN_FAMILY_FEATURES: RefCell<ChosenFamilyFeatures> = const {
        RefCell::new(ChosenFamilyFeatures { epoch: 0, map: BTreeMap::new() })
    };
}

/// Sets (or clears when `css` parses to no features) the default OpenType features for `family`
/// across every non-isolated [`TextSystem`] on this thread, advancing [`crate::font_epoch`] and
/// updating [`crate::measure`].
///
/// Features apply **only** to runs shaped with a face of `family` and layer under explicit
/// `TextStyle::features`, `El::font_features`, and `SpanStyle` features. Fallback and system fonts
/// never inherit another family's defaults.
///
/// ```
/// rune_text::set_family_features("Inter", "'ss01' 1, 'zero' 1");
/// rune_text::clear_family_features();
/// ```
pub fn set_family_features(family: impl AsRef<str>, css: impl AsRef<str>) {
    choose_family_features(family.as_ref(), Some(css.as_ref()));
}

/// Replaces all per-family default OpenType features on this thread with `entries`.
pub fn set_all_family_features<F, C>(entries: impl IntoIterator<Item = (F, C)>)
where
    F: AsRef<str>,
    C: AsRef<str>,
{
    choose_all_family_features(build_family_feature_map(entries));
}

/// Clears all per-family default OpenType features previously set on this thread.
pub fn clear_family_features() {
    choose_all_family_features(FamilyFeatureMap::new());
}

/// Updates or clears a single family's default OpenType features (from CSS) in the thread-local
/// map.
#[doc(hidden)]
pub fn choose_family_features(family: &str, css: Option<&str>) {
    let feats = css.map(parse_css_features).unwrap_or_default();
    choose_family_feature_list(family, &feats);
}

/// Updates or clears a single family's default OpenType features (from `(tag, value)` pairs) in
/// the thread-local map.
#[doc(hidden)]
pub fn choose_family_feature_list(family: &str, features: &[([u8; 4], u16)]) {
    let Some(key) = normalize_family_feature_key(family) else {
        return;
    };
    let feats = normalize_feature_list(features.iter().copied());
    let updated = CHOSEN_FAMILY_FEATURES.with_borrow_mut(|chosen| {
        let changed = if feats.is_empty() {
            chosen.map.remove(&key).is_some()
        } else if chosen.map.get(&key).is_some_and(|cur| *cur == feats) {
            false
        } else {
            chosen.map.insert(key, feats);
            true
        };
        if changed {
            chosen.epoch += 1;
            super::families::bump_global_font_epoch();
            Some(chosen.map.clone())
        } else {
            None
        }
    });
    if let Some(map) = updated {
        measure::note_family_features(&map);
    }
}

/// Replaces the thread-local per-family default OpenType feature map when it differs from the
/// current map.
#[doc(hidden)]
pub fn choose_all_family_features(map: FamilyFeatureMap) {
    let updated = CHOSEN_FAMILY_FEATURES.with_borrow_mut(|chosen| {
        if chosen.map == map {
            return None;
        }
        chosen.epoch += 1;
        chosen.map = map;
        super::families::bump_global_font_epoch();
        Some(chosen.map.clone())
    });
    if let Some(map) = updated {
        measure::note_family_features(&map);
    }
}

pub(crate) fn chosen_snapshot() -> (u64, FamilyFeatureMap) {
    CHOSEN_FAMILY_FEATURES.with_borrow(|c| (c.epoch, c.map.clone()))
}

#[inline]
pub(crate) fn chosen_epoch() -> u64 {
    CHOSEN_FAMILY_FEATURES.with_borrow(|c| c.epoch)
}

fn push_parley_feature(out: &mut Vec<FontFeature>, feat: FontFeature) {
    if let Some(existing) = out.iter_mut().find(|e| e.tag == feat.tag) {
        existing.value = feat.value;
    } else {
        out.push(feat);
    }
}

fn push_raw_feature(out: &mut Vec<FontFeature>, tag: [u8; 4], value: u16) {
    let ptag = parley::setting::Tag::new(&tag);
    if let Some(existing) = out.iter_mut().find(|e| e.tag == ptag) {
        existing.value = value;
    } else {
        out.push(FontFeature::new(ptag, value));
    }
}

/// Resolves whether AAT `trak` table tracking is enabled for a face, layering explicit
/// style/element `'trak'` settings on top of `family_defaults` (defaulting to `true`).
pub(crate) fn resolve_tracked(
    family_defaults: Option<&[([u8; 4], u16)]>,
    explicit_trak: Option<bool>,
) -> bool {
    if let Some(on) = explicit_trak {
        return on;
    }
    if let Some(defaults) = family_defaults
        && let Some(&(_, value)) = defaults.iter().rev().find(|&&(tag, _)| tag == *b"trak")
    {
        return value != 0;
    }
    true
}

pub(crate) fn merge_family_and_parley(
    family_defaults: &[([u8; 4], u16)],
    base: &[FontFeature],
    explicit_trak: Option<bool>,
    mono_off: Option<&[FontFeature]>,
    span_extra: &[([u8; 4], u16)],
) -> Vec<FontFeature> {
    let cap = family_defaults.len()
        + base.len()
        + mono_off.map_or(0, <[FontFeature]>::len)
        + span_extra.len();
    let mut out = Vec::with_capacity(cap);
    for &(tag, value) in family_defaults {
        push_raw_feature(&mut out, tag, value);
    }
    for &feat in base {
        push_parley_feature(&mut out, feat);
    }
    if let Some(on) = explicit_trak {
        let trak_tag = parley::setting::Tag::new(b"trak");
        if let Some(existing) = out.iter_mut().find(|e| e.tag == trak_tag) {
            existing.value = u16::from(on);
        }
    }
    if let Some(off) = mono_off {
        for &feat in off {
            push_parley_feature(&mut out, feat);
        }
    }
    for &(tag, value) in span_extra {
        push_raw_feature(&mut out, tag, value);
    }
    out
}

#[allow(dead_code)]
fn prepend_ligatures_on(feats: &[FontFeature]) -> Vec<FontFeature> {
    let mut out = Vec::with_capacity(feats.len() + LIGATURES_ON.len());
    for &lig in &LIGATURES_ON {
        if !feats.iter().any(|f| f.tag == lig.tag) {
            out.push(lig);
        }
    }
    out.extend_from_slice(feats);
    out
}

/// Pushes paragraph-default `StyleProperty::FontFeatures` onto Parley's `RangedBuilder`, layering
/// explicit style/element features on top of `predicted_family_defaults` when present.
#[allow(clippy::too_many_arguments)]
#[allow(dead_code)]
pub(crate) fn push_default_features(
    b: &mut RangedBuilder<'_, Ink>,
    mono_style: bool,
    reenable_ligatures: bool,
    has_explicit_or_stripped: bool,
    features: &[FontFeature],
    explicit_trak: Option<bool>,
    ligated_features: Option<&[FontFeature]>,
    unligated: &[FontFeature],
    predicted_family_defaults: Option<&[([u8; 4], u16)]>,
) {
    let Some(defaults) = predicted_family_defaults.filter(|d| !d.is_empty()) else {
        if mono_style {
            b.push_default(StyleProperty::FontFeatures(unligated.into()));
        } else if reenable_ligatures {
            let feats: Cow<'_, [FontFeature]> = match ligated_features {
                Some(slice) => Cow::Borrowed(slice),
                None => Cow::Owned(LIGATURES_ON.iter().chain(features.iter()).copied().collect()),
            };
            b.push_default(StyleProperty::FontFeatures(FontFeatures::List(feats)));
        } else if has_explicit_or_stripped {
            b.push_default(StyleProperty::FontFeatures(features.into()));
        }
        return;
    };
    let merged = if mono_style {
        merge_family_and_parley(defaults, features, explicit_trak, Some(&LIGATURES_OFF), &[])
    } else {
        merge_family_and_parley(defaults, features, explicit_trak, None, &[])
    };
    if !mono_style && reenable_ligatures {
        let with_lig = prepend_ligatures_on(&merged);
        b.push_default(StyleProperty::FontFeatures(FontFeatures::List(Cow::Owned(with_lig))));
    } else {
        b.push_default(StyleProperty::FontFeatures(FontFeatures::List(Cow::Owned(merged))));
    }
}

/// Computes the Pass 1 feature slice for `Span::mono`: includes `predicted_family_defaults` only
/// when the whole element is already monospace (`mono_style`), keeping inline mono spans in prose
/// isolated from prose's primary family defaults.
pub(crate) fn mono_span_features<'a>(
    mono_style: bool,
    features: &[FontFeature],
    explicit_trak: Option<bool>,
    unligated: &'a [FontFeature],
    predicted_family_defaults: Option<&[([u8; 4], u16)]>,
) -> Cow<'a, [FontFeature]> {
    if mono_style
        && let Some(defaults) = predicted_family_defaults.filter(|d| !d.is_empty())
    {
        return Cow::Owned(merge_family_and_parley(defaults, features, explicit_trak, Some(&LIGATURES_OFF), &[]));
    }
    Cow::Borrowed(unligated)
}

/// Pushes resolved-run per-family feature overrides onto Parley's `RangedBuilder`.
#[allow(dead_code)]
pub(crate) fn push_family_overrides(
    b: &mut RangedBuilder<'_, Ink>,
    overrides: &[FamilyFeatureOverride],
    reenable_ligatures: bool,
) {
    for ov in overrides {
        if !ov.is_mono && reenable_ligatures {
            let with_lig = prepend_ligatures_on(&ov.features);
            b.push(
                StyleProperty::FontFeatures(FontFeatures::List(Cow::Owned(with_lig))),
                ov.range.clone(),
            );
        } else {
            b.push(StyleProperty::FontFeatures(ov.features.as_slice().into()), ov.range.clone());
        }
    }
}

fn resolve_face_family_features(
    map: &FamilyFeatureMap,
    aliases: &FamilyAliases,
    collection: &Collection,
    blob: &(impl BlobBytes + ?Sized),
    index: u32,
) -> Option<Rc<[([u8; 4], u16)]>> {
    if map.is_empty() {
        return None;
    }
    let face = FontRef::from_index(blob.blob_bytes(), index).ok()?;
    let ids = [StringId::TYPOGRAPHIC_FAMILY_NAME, StringId::WWS_FAMILY_NAME, StringId::FAMILY_NAME];
    for id in ids {
        if let Some(name) = face.localized_strings(id).english_or_first() {
            let s = name.to_string();
            let trimmed = s.trim();
            if !trimmed.is_empty()
                && let Some(feats) = map.get(&to_lowercase_owned(trimmed))
            {
                return Some(Rc::from(feats.as_slice()));
            }
        }
    }
    for id in ids {
        for name in face.localized_strings(id) {
            let s = name.to_string();
            let trimmed = s.trim();
            if !trimmed.is_empty()
                && let Some(feats) = map.get(&to_lowercase_owned(trimmed))
            {
                return Some(Rc::from(feats.as_slice()));
            }
        }
    }
    for (reg_key, feats) in map {
        let resolved = aliases.resolve_name(collection, reg_key);
        if resolved.as_ref() != reg_key.as_str() {
            let canon = to_lowercase_owned(resolved.as_ref().trim());
            for id in ids {
                if let Some(name) = face.localized_strings(id).english_or_first()
                    && to_lowercase_owned(name.to_string().trim()) == canon
                {
                    return Some(Rc::from(feats.as_slice()));
                }
            }
        }
    }
    None
}

fn flat_style_at(flat_styles: &[SpanStyle], at: usize) -> Option<&SpanStyle> {
    let idx = flat_styles.partition_point(|s| (s.end() as usize) <= at);
    flat_styles.get(idx).filter(|s| (s.start() as usize) <= at && at < (s.end() as usize))
}

fn range_list_covers(ranges: &[(Range<usize>, Vec<FontFeature>)], at: usize) -> bool {
    ranges.iter().any(|(r, _)| r.start <= at && at < r.end)
}

fn push_override(
    out: &mut Vec<FamilyFeatureOverride>,
    range: Range<usize>,
    features: Vec<FontFeature>,
    is_mono: bool,
) {
    match out.last_mut() {
        Some(last)
            if last.range.end == range.start
                && last.is_mono == is_mono
                && last.features == features =>
        {
            last.range.end = range.end;
        }
        _ => out.push(FamilyFeatureOverride { range, features, is_mono }),
    }
}

impl TextSystem {
    /// Sets (or clears when `css` parses to no features) the default OpenType features for
    /// `family` on this text system.
    ///
    /// Features apply **only** to runs shaped with a face of `family` and layer under explicit
    /// `TextStyle::features`, `El::font_features`, and `SpanStyle` features. Fallback, emoji, and
    /// system fonts never inherit another family's defaults. Returns `true` iff the registered
    /// defaults changed (dropping shaped caches and updating [`crate::measure`] /
    /// [`crate::font_epoch`] when non-isolated).
    #[inline]
    pub fn set_family_features(&mut self, family: impl AsRef<str>, css: impl AsRef<str>) -> bool {
        let feats = parse_css_features(css.as_ref());
        self.set_family_feature_list_inner(family.as_ref(), feats)
    }

    /// Sets (or clears when `features` is empty) the default OpenType `(tag, value)` features for
    /// `family` on this text system. Returns `true` iff the registered defaults changed.
    #[inline]
    pub fn set_family_feature_list(
        &mut self,
        family: impl AsRef<str>,
        features: impl IntoIterator<Item = ([u8; 4], u16)>,
    ) -> bool {
        self.set_family_feature_list_inner(family.as_ref(), normalize_feature_list(features))
    }

    fn set_family_feature_list_inner(&mut self, family: &str, feats: Vec<([u8; 4], u16)>) -> bool {
        let Some(key) = normalize_family_feature_key(family) else {
            return false;
        };
        let changed = if feats.is_empty() {
            self.family_features.remove(&key).is_some()
        } else if self.family_features.get(&key).is_some_and(|cur| *cur == feats) {
            false
        } else {
            self.family_features.insert(key, feats);
            true
        };
        if !changed {
            return false;
        }
        self.family_features_hash = family_features_map_hash(&self.family_features);
        if !self.isolated {
            measure::note_family_features(&self.family_features);
        }
        self.drop_shaped();
        true
    }

    /// Removes any registered default OpenType features for `family` on this text system.
    /// Returns `true` iff an entry was removed.
    #[inline]
    pub fn clear_family_features(&mut self, family: impl AsRef<str>) -> bool {
        self.set_family_feature_list_inner(family.as_ref(), Vec::new())
    }

    /// Clears all per-family default OpenType features on this text system. Returns `true` iff
    /// the map was previously non-empty.
    pub fn clear_all_family_features(&mut self) -> bool {
        if self.family_features.is_empty() {
            return false;
        }
        self.family_features.clear();
        self.family_features_hash = 0;
        if !self.isolated {
            measure::note_family_features(&self.family_features);
        }
        self.drop_shaped();
        true
    }

    /// Replaces this text system's entire per-family default OpenType feature map with `entries`.
    /// Returns `true` iff the map changed.
    pub fn set_all_family_features<F, C>(&mut self, entries: impl IntoIterator<Item = (F, C)>) -> bool
    where
        F: AsRef<str>,
        C: AsRef<str>,
    {
        let next = build_family_feature_map(entries);
        if self.family_features == next {
            return false;
        }
        self.family_features = next;
        self.family_features_hash = family_features_map_hash(&self.family_features);
        if !self.isolated {
            measure::note_family_features(&self.family_features);
        }
        self.drop_shaped();
        true
    }

    /// Registered default OpenType `(tag, value)` features for `family` on this text system
    /// (empty slice when none).
    pub fn family_features(&self, family: impl AsRef<str>) -> &[([u8; 4], u16)] {
        let Some(key) = normalize_family_feature_key(family.as_ref()) else {
            return &[];
        };
        self.family_features.get(&key).map_or(&[], Vec::as_slice)
    }

    /// All registered per-family default OpenType feature mappings on this text system.
    #[doc(hidden)]
    pub fn family_features_map(&self) -> &FamilyFeatureMap {
        &self.family_features
    }

    /// Updates this text system's per-family feature map without touching measurement state, for
    /// [`measure::with_text`]'s thread-local measurer.
    pub(crate) fn apply_family_features(&mut self, map: &FamilyFeatureMap) {
        if self.family_features == *map {
            return;
        }
        self.family_features = map.clone();
        self.family_features_hash = family_features_map_hash(&self.family_features);
        self.drop_shaped();
    }

    /// Whether the thread-local per-family feature map changed since this text system last
    /// followed it.
    pub(crate) fn family_features_behind(&self) -> bool {
        !self.isolated && chosen_epoch() != self.family_features_epoch
    }

    /// Follows any change made via [`set_family_features`] / [`choose_family_features`] since this
    /// text system last checked; returns `true` when its map changed.
    pub(crate) fn follow_family_features(&mut self) -> bool {
        if self.isolated {
            return false;
        }
        let epoch = chosen_epoch();
        if epoch == self.family_features_epoch {
            return false;
        }
        let (epoch, map) = chosen_snapshot();
        self.family_features_epoch = epoch;
        if self.family_features == map {
            return false;
        }
        self.family_features = map;
        self.family_features_hash = family_features_map_hash(&self.family_features);
        self.drop_shaped();
        true
    }

    /// Returns the registered default OpenType features for the concrete font face `(blob, index)`,
    /// cached by `(blob.id(), index)`. Returns `None` immediately when no per-family defaults are
    /// registered.
    pub(crate) fn face_family_features(
        &mut self,
        blob: &(impl BlobBytes + ?Sized),
        index: u32,
    ) -> Option<Rc<[([u8; 4], u16)]>> {
        if self.family_features.is_empty() {
            return None;
        }
        let cache_key = (blob.blob_id(), index);
        if let Some(cached) = self.family_feature_blobs.get(&cache_key) {
            return cached.clone();
        }
        let resolved = resolve_face_family_features(
            &self.family_features,
            &self.family_aliases,
            &self.fonts,
            blob,
            index,
        );
        let at_cap = self.family_feature_blobs.len() >= MAX_BLOB_CACHE;
        match self.family_feature_blobs.entry(cache_key) {
            std::collections::hash_map::Entry::Occupied(occ) => {
                *occ.into_mut() = resolved.clone();
            }
            std::collections::hash_map::Entry::Vacant(vac) => {
                if !at_cap {
                    vac.insert(resolved.clone());
                } else {
                    self.family_feature_blobs.clear();
                    self.family_feature_blobs.insert(cache_key, resolved.clone());
                }
            }
        }
        resolved
    }

    /// Returns the registered default OpenType features of the predicted primary font for
    /// `(family, weight, italic)`. Returns `None` immediately when no per-family defaults are
    /// registered.
    pub(crate) fn primary_family_features(
        &mut self,
        family: Family,
        weight: f32,
        italic: bool,
    ) -> Option<Rc<[([u8; 4], u16)]>> {
        if self.family_features.is_empty() {
            return None;
        }
        let key = (family, weight.to_bits(), italic);
        if let Some(cached) = self.primary_family_features.get(&key) {
            return cached.clone();
        }
        let font = self.primary_font(family, weight, italic);
        let feats = font.and_then(|f| self.face_family_features(f.face.blob(), f.face.index()));
        let at_cap = self.primary_family_features.len() >= 256;
        match self.primary_family_features.entry(key) {
            std::collections::hash_map::Entry::Occupied(occ) => {
                *occ.into_mut() = feats.clone();
            }
            std::collections::hash_map::Entry::Vacant(vac) => {
                if !at_cap {
                    vac.insert(feats.clone());
                } else {
                    self.primary_family_features.clear();
                    self.primary_family_features.insert(key, feats.clone());
                }
            }
        }
        feats
    }

    /// Inspects every shaped run in `layout` and emits per-range [`FamilyFeatureOverride`]s
    /// strictly for subranges whose resolved font family's defaults differ from Pass 1's predicted
    /// defaults. Returns an empty `Vec` immediately when no per-family defaults are registered or
    /// when every run matches Pass 1's prediction.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn family_feature_overrides(
        &mut self,
        layout: &crate::BrokenParagraph,
        text: &str,
        mono_style: bool,
        mono_spans: &SpanMap<()>,
        flat_styles: &[SpanStyle],
        base_features: &[FontFeature],
        explicit_trak: Option<bool>,
        resolved_features: &[(Range<usize>, Vec<FontFeature>)],
        predicted_default: Option<&[([u8; 4], u16)]>,
    ) -> Vec<FamilyFeatureOverride> {
        if self.family_features.is_empty() {
            return Vec::new();
        }
        let pred: &[([u8; 4], u16)] = predicted_default.unwrap_or(&[]);
        let len = text.len();
        let simple = flat_styles.is_empty() && mono_spans.is_empty() && resolved_features.is_empty();
        let mut out: Vec<FamilyFeatureOverride> = Vec::new();
        let mut cuts: Vec<usize> = Vec::new();
        for line in layout.lines() {
            for run in line.runs() {
                let range = run.text_range();
                if range.is_empty() || crate::is_hidden_size(run.font_size()) {
                    continue;
                }
                let font = run.font();
                let actual_rc = self.face_family_features(&font.blob, font.index);
                let actual: &[([u8; 4], u16)] = actual_rc.as_deref().unwrap_or(&[]);
                if simple {
                    if actual == pred {
                        continue;
                    }
                    let merged = if mono_style {
                        merge_family_and_parley(actual, base_features, explicit_trak, Some(&LIGATURES_OFF), &[])
                    } else {
                        merge_family_and_parley(actual, base_features, explicit_trak, None, &[])
                    };
                    push_override(&mut out, range, merged, mono_style);
                    continue;
                }
                cuts.clear();
                cuts.push(range.start);
                for s in flat_styles {
                    let start = (s.start() as usize).min(len);
                    let end = (s.end() as usize).min(len);
                    if start >= end || !text.is_char_boundary(start) || !text.is_char_boundary(end) {
                        continue;
                    }
                    if start > range.start && start < range.end {
                        cuts.push(start);
                    }
                    if end > range.start && end < range.end {
                        cuts.push(end);
                    }
                }
                if !mono_spans.is_empty() {
                    mono_spans.for_each_in(range.clone(), |sub, _| {
                        if sub.start > range.start && text.is_char_boundary(sub.start) {
                            cuts.push(sub.start);
                        }
                        if sub.end < range.end && text.is_char_boundary(sub.end) {
                            cuts.push(sub.end);
                        }
                    });
                }
                cuts.push(range.end);
                if cuts.len() > 2 {
                    cuts.sort_unstable();
                    cuts.dedup();
                }
                for w in cuts.windows(2) {
                    let sub = w[0]..w[1];
                    let at = sub.start;
                    let in_resolved = range_list_covers(resolved_features, at);
                    let in_mono_span = mono_spans.get(at).is_some();
                    let pass1_defaults: &[([u8; 4], u16)] =
                        if in_resolved || (!mono_style && in_mono_span) { &[] } else { pred };
                    if actual == pass1_defaults {
                        continue;
                    }
                    let span_style = flat_style_at(flat_styles, at);
                    let is_mono = match span_style.and_then(SpanStyle::span_family) {
                        Some(fam) => fam.is_mono(),
                        None => mono_style || in_mono_span,
                    };
                    let span_feats = span_style.map_or(&[][..], SpanStyle::span_features);
                    let merged = if is_mono {
                        let (elem_base, elem_trak) = if mono_style {
                            (base_features, explicit_trak)
                        } else {
                            (&[][..], None)
                        };
                        merge_family_and_parley(actual, elem_base, elem_trak, Some(&LIGATURES_OFF), span_feats)
                    } else {
                        merge_family_and_parley(actual, base_features, explicit_trak, None, span_feats)
                    };
                    push_override(&mut out, sub, merged, is_mono);
                }
            }
        }
        out
    }
}

#[cfg(test)]
#[path = "family_features_tests.rs"]
mod tests;