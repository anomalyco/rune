//! Pure POD font-selection descriptors, script/feature map normalizers, and Unicode symbol predicates.

use std::collections::BTreeMap;
use std::hash::{Hash, Hasher};
use std::ops::RangeInclusive;

use crate::css::FontFamilyName;
use crate::hash::KeyHasher;
use crate::locale::Script;
use crate::span::{parse_css_features, push_feature};

/// Fallback policy for emoji characters whose default presentation is text (such as `♥`, `☺`,
/// `♠`, `✈`, `↔`, `‼`, `©`) when the active font family does not cover them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum TextEmojiFallback {
    /// Fall back to a text symbol font (the default, matching CSS and native platform text).
    #[default]
    Text,
    /// Try the preferred and system colour emoji fonts before the text symbol tail when the
    /// active family lacks the glyph, while keeping explicit `U+FE0E` sequences as text.
    Color,
    /// Like [`Self::Color`], and also route explicit `U+FE0E` sequences to the colour emoji
    /// fallback (matching Skia's `SkParagraph`).
    ColorIgnoreTextSelector,
}

/// Allocates the Unicode-lowercased form of `s`, taking the fast ASCII path when `s.is_ascii()`.
#[doc(hidden)]
pub fn to_lowercase_owned(s: &str) -> String {
    if s.is_ascii() { s.to_ascii_lowercase() } else { s.to_lowercase() }
}
/// Parses a CSS family list, falling back to one literal family name when CSS parsing yields
/// nothing (for hidden family names such as `.SF NS` that are not CSS identifiers).
#[doc(hidden)]
pub fn css_or_named(list: &str) -> Vec<FontFamilyName<'_>> {
    let parsed: Vec<FontFamilyName<'_>> = FontFamilyName::parse_css_list(list).flatten().collect();
    if parsed.is_empty() && !list.trim().is_empty() && !list.contains(',') {
        vec![FontFamilyName::named(list)]
    } else {
        parsed
    }
}

/// Parses an explicit emoji family setting: a CSS family list when it contains a comma or outer
/// quotes, or a single literal family name otherwise (so names with spaces, digits, or leading
/// dots such as `"Twemoji 17"` or `".Apple Color Emoji UI"` work without CSS quoting).
#[doc(hidden)]
pub fn emoji_family_list(list: &str) -> Vec<FontFamilyName<'_>> {
    let trimmed = list.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    if trimmed.contains(',')
        || (trimmed.len() >= 2
            && ((trimmed.starts_with('"') && trimmed.ends_with('"'))
                || (trimmed.starts_with('\'') && trimmed.ends_with('\''))))
    {
        css_or_named(trimmed)
            .into_iter()
            .filter(|f| matches!(f, FontFamilyName::Named(_)))
            .collect()
    } else {
        vec![FontFamilyName::named(trimmed)]
    }
}
/// Normalized ISO 15924 4-byte script tag (Title Case ASCII, such as `*b"Hebr"`, `*b"Arab"`,
/// `*b"Hani"`, `*b"Deva"`, `*b"Grek"`, `*b"Syrc"`, `*b"Ethi"`, or `*b"Zmth"`).
///
/// Accepts `[u8; 4]`, `&[u8; 4]`, or [`crate::Script`] via `From` / `Into`.
///
/// ```
/// use rune_text::ScriptTag;
///
/// assert_eq!(ScriptTag::from(*b"hebr").as_bytes(), *b"Hebr");
/// assert_eq!(ScriptTag::parse("ARAB"), Some(ScriptTag::new(*b"Arab")));
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ScriptTag([u8; 4]);

impl ScriptTag {
    /// Builds a normalized ISO 15924 tag from 4 ASCII bytes (first uppercase, rest lowercase).
    pub const fn new(bytes: [u8; 4]) -> Self {
        Self([
            bytes[0].to_ascii_uppercase(),
            bytes[1].to_ascii_lowercase(),
            bytes[2].to_ascii_lowercase(),
            bytes[3].to_ascii_lowercase(),
        ])
    }

    /// Parses a 4-letter ASCII ISO 15924 script tag (case-insensitive), returning `None` for
    /// any other length or non-ASCII-alphabetic bytes.
    pub fn parse(tag: &str) -> Option<Self> {
        let bytes: [u8; 4] = tag.as_bytes().try_into().ok()?;
        if !bytes.iter().all(u8::is_ascii_alphabetic) {
            return None;
        }
        Some(Self::new(bytes))
    }

    /// The canonical 4-byte ISO 15924 tag.
    pub const fn as_bytes(self) -> [u8; 4] {
        self.0
    }

    /// Converts to [`crate::Script`].
    pub fn to_script(self) -> Script {
        Script::from_bytes(self.0)
    }
}

impl From<[u8; 4]> for ScriptTag {
    fn from(bytes: [u8; 4]) -> Self {
        Self::new(bytes)
    }
}

impl From<&[u8; 4]> for ScriptTag {
    fn from(bytes: &[u8; 4]) -> Self {
        Self::new(*bytes)
    }
}

impl From<Script> for ScriptTag {
    fn from(script: Script) -> Self {
        Self::new(script.to_bytes())
    }
}


/// Canonical per-script fallback map: ISO 15924 4-byte tag -> ordered, deduplicated family names.
#[doc(hidden)]
pub type ScriptFallbackMap = BTreeMap<[u8; 4], Vec<String>>;

/// Parses a single family name or comma-separated CSS family list into deduplicated non-empty
/// family names (supporting spaces, digits, or leading dots without requiring CSS quotes).
#[doc(hidden)]
pub fn parse_script_families(list: &str) -> Vec<String> {
    let mut out = Vec::new();
    for entry in emoji_family_list(list) {
        if let FontFamilyName::Named(name) = entry {
            let trimmed = name.trim();
            if !trimmed.is_empty() && !out.iter().any(|s: &String| s == trimmed) {
                out.push(trimmed.to_owned());
            }
        }
    }
    out
}

/// Builds a normalized [`ScriptFallbackMap`] from `(script, family_or_css_list)` pairs.
/// Duplicate script entries append their families in order (deduplicated); empty family strings
/// are ignored.
#[doc(hidden)]
pub fn build_script_map<S, F>(entries: impl IntoIterator<Item = (S, F)>) -> ScriptFallbackMap
where
    S: Into<ScriptTag>,
    F: AsRef<str>,
{
    let mut map = ScriptFallbackMap::new();
    for (script, family) in entries {
        let names = parse_script_families(family.as_ref());
        if names.is_empty() {
            continue;
        }
        let slot = map.entry(script.into().as_bytes()).or_default();
        for name in names {
            if !slot.contains(&name) {
                slot.push(name);
            }
        }
    }
    map
}
/// Canonical per-font-family OpenType feature map: lowercase family name -> deduplicated
/// `(4-byte tag, value)` list.
#[doc(hidden)]
pub type FamilyFeatureMap = BTreeMap<String, Vec<([u8; 4], u16)>>;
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
#[doc(hidden)]
pub fn family_features_map_hash(map: &FamilyFeatureMap) -> u64 {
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
/// Per-font-family size adjustment factors (CSS `@font-face { size-adjust }`), keyed by
/// normalized lowercase family name.
#[doc(hidden)]
pub type FamilySizeAdjustMap = BTreeMap<String, f32>;

/// Minimum and maximum allowed per-family `size-adjust` multipliers.
const MIN_FAMILY_SIZE_ADJUST: f32 = 0.1;
const MAX_FAMILY_SIZE_ADJUST: f32 = 10.0;

/// Normalizes a per-family `size-adjust` factor, returning `None` for unity (`~1.0`),
/// non-finite, or non-positive values (which clear any adjustment).
#[doc(hidden)]
pub fn normalize_family_size_adjust(factor: f32) -> Option<f32> {
    if factor.is_finite() && factor > 0.0 && (factor - 1.0).abs() > 1e-4 {
        Some(factor.clamp(MIN_FAMILY_SIZE_ADJUST, MAX_FAMILY_SIZE_ADJUST))
    } else {
        None
    }
}

/// Deterministic 64-bit hash of `map`, returning `0` iff `map` is empty.
#[doc(hidden)]
pub fn family_size_adjust_map_hash(map: &FamilySizeAdjustMap) -> u64 {
    if map.is_empty() {
        return 0;
    }
    let mut h = KeyHasher::default();
    0x6661_6d73_697a_6501u64.hash(&mut h);
    for (family, factor) in map {
        family.hash(&mut h);
        factor.to_bits().hash(&mut h);
    }
    let v = h.finish();
    if v == 0 { 1 } else { v }
}

/// Combined deterministic 64-bit hash of per-family OpenType features and size adjustments.
/// Bit-identical to [`family_features_map_hash`] whenever `size_adjust` is empty.
#[doc(hidden)]
pub fn combine_family_settings_hash(
    features: &FamilyFeatureMap,
    size_adjust: &FamilySizeAdjustMap,
) -> u64 {
    let fh = family_features_map_hash(features);
    let sh = family_size_adjust_map_hash(size_adjust);
    if sh == 0 {
        return fh;
    }
    if fh == 0 {
        return sh;
    }
    let mut h = KeyHasher::default();
    fh.hash(&mut h);
    sh.hash(&mut h);
    let v = h.finish();
    if v == 0 { 1 } else { v }
}

/// Normalizes inclusive Unicode code-point ranges: clamps ends to `U+10FFFF`, drops inverted
/// ranges, sorts, and merges overlapping or adjacent intervals.
#[doc(hidden)]
pub fn normalize_unicode_ranges(
    ranges: impl IntoIterator<Item = RangeInclusive<u32>>,
) -> Vec<RangeInclusive<u32>> {
    let mut out: Vec<RangeInclusive<u32>> = Vec::new();
    for r in ranges {
        let start = *r.start();
        let end = (*r.end()).min(0x10_FFFF);
        if start <= end {
            out.push(start..=end);
        }
    }
    if out.len() <= 1 {
        return out;
    }
    out.sort_unstable_by_key(|r| (*r.start(), *r.end()));
    let mut merged: Vec<RangeInclusive<u32>> = Vec::with_capacity(out.len());
    for r in out {
        if let Some(last) = merged.last_mut()
            && *r.start() <= last.end().saturating_add(1)
        {
            if *r.end() > *last.end() {
                *last = *last.start()..=*r.end();
            }
        } else {
            merged.push(r);
        }
    }
    merged
}

/// Returns whether `cp` lies inside sorted, non-overlapping `ranges` (always `true` when empty).
#[doc(hidden)]
#[inline]
pub fn unicode_ranges_contain(ranges: &[RangeInclusive<u32>], cp: u32) -> bool {
    if ranges.is_empty() {
        return true;
    }
    if ranges.len() <= 8 {
        return ranges.iter().any(|r| *r.start() <= cp && cp <= *r.end());
    }
    let idx = ranges.partition_point(|r| *r.end() < cp);
    ranges.get(idx).is_some_and(|r| *r.start() <= cp)
}

/// Registration descriptor for a font face (matching CSS `@font-face` descriptors).
///
/// Pass to `Tx::add_font_with`, `App::add_font_with`, or `rune::text::add_font_with` to restrict
/// which Unicode code points a registered face may serve. Faces registered with non-empty
/// `unicode_ranges` are added alongside existing faces of the same family, width, style, and
/// weight so multiple builds or subsets of one family split code points by range regardless of
/// registration order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct FontFace {
    unicode_ranges: Vec<RangeInclusive<u32>>,
}

impl FontFace {
    /// Creates an unrestricted face descriptor (the face serves every code point in its `cmap`).
    #[inline]
    pub fn new() -> Self {
        Self::default()
    }

    /// Restricts this face to the inclusive Unicode code-point `ranges` (`0..=0x10FFFF`),
    /// matching CSS `@font-face { unicode-range }`. Inverted ranges are ignored and overlapping
    /// or adjacent ranges are merged. An empty list leaves the face unrestricted.
    pub fn unicode_ranges(
        mut self,
        ranges: impl IntoIterator<Item = RangeInclusive<u32>>,
    ) -> Self {
        self.unicode_ranges = normalize_unicode_ranges(ranges);
        self
    }

    /// Normalized inclusive Unicode code-point ranges (empty when unrestricted).
    #[inline]
    pub fn ranges(&self) -> &[RangeInclusive<u32>] {
        &self.unicode_ranges
    }

    /// Whether this descriptor imposes no Unicode-range restriction.
    #[inline]
    pub fn is_unrestricted(&self) -> bool {
        self.unicode_ranges.is_empty()
    }

    /// Whether `ch` is permitted by this descriptor's Unicode ranges (always `true` when empty).
    #[inline]
    pub fn matches_char(&self, ch: char) -> bool {
        unicode_ranges_contain(&self.unicode_ranges, ch as u32)
    }
}
/// Normalizes an optional emoji family name: trims surrounding whitespace and turns empty strings
/// into `None`.
#[doc(hidden)]
pub fn normalize_emoji_family(family: Option<&str>) -> Option<String> {
    family.map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned)
}
/// Descriptor for an on-demand font fetched only when a shaped run matches it.
///
/// Either `family` or `unicode_ranges` (or both) must be specified:
/// - `family: Some(name)` with empty `unicode_ranges`: fetches when any shaped run references
///   `name` (ASCII case-insensitively) with matching optional `weight` and `italic`.
/// - `family: Some(name)` with non-empty `unicode_ranges`: fetches when a shaped run references
///   `name`, matches optional `weight` and `italic`, and contains a code point in `unicode_ranges`
///   not covered by any already-loaded face of `name`. Registered additively so multiple subsets
///   of one family coexist without replacing earlier subsets.
/// - `family: None` with non-empty `unicode_ranges`: acts as a fallback face (as CSS
///   `unicode-range` does), fetching when a shaped run contains an uncovered code point in
///   `unicode_ranges` with matching optional `weight` and `italic`. Once loaded, its registered
///   family is appended to fallback stacks ahead of the browser platform face.
#[derive(Clone, Debug, PartialEq)]
pub struct LazyFont {
    /// Optional target family name (matched ASCII case-insensitively against requested stacks).
    pub family: Option<String>,
    /// URL (or native local path / `file:` URL) of the TrueType, OpenType, or WOFF2 font file.
    pub url: String,
    /// Optional inclusive CSS font weight range (`1.0..=1000.0`). `None` matches any weight.
    pub weight: Option<RangeInclusive<f32>>,
    /// Optional italic predicate (`Some(true)` = italic only, `Some(false)` = upright only,
    /// `None` = either).
    pub italic: Option<bool>,
    /// Optional inclusive Unicode scalar value ranges (`0..=0x10FFFF`). Acts as both the fetch
    /// trigger on web and the face's post-load `unicode-range` restriction (on web and native).
    pub unicode_ranges: Vec<RangeInclusive<u32>>,
}

impl LazyFont {
    /// Registers a font at `url` to fetch on demand when a shaped run references `family`.
    pub fn for_family(family: impl Into<String>, url: impl Into<String>) -> Self {
        Self {
            family: Some(family.into()),
            url: url.into(),
            weight: None,
            italic: None,
            unicode_ranges: Vec::new(),
        }
    }

    /// Registers a fallback font at `url` to fetch on demand when a shaped run contains an
    /// uncovered code point in `ranges` (matching CSS `unicode-range`).
    pub fn for_ranges(
        url: impl Into<String>,
        ranges: impl IntoIterator<Item = RangeInclusive<u32>>,
    ) -> Self {
        Self {
            family: None,
            url: url.into(),
            weight: None,
            italic: None,
            unicode_ranges: ranges.into_iter().collect(),
        }
    }

    /// Restricts this descriptor to runs referencing `family` (ASCII case-insensitively).
    pub fn with_family(mut self, family: impl Into<String>) -> Self {
        self.family = Some(family.into());
        self
    }

    /// Restricts this descriptor to runs with exact CSS font `weight` (e.g. `700.0`).
    pub fn with_weight(mut self, weight: f32) -> Self {
        self.weight = Some(weight..=weight);
        self
    }

    /// Restricts this descriptor to runs whose CSS weight falls inside `range` (inclusive).
    pub fn with_weight_range(mut self, range: RangeInclusive<f32>) -> Self {
        self.weight = Some(range);
        self
    }

    /// Restricts this descriptor to italic (`true`) or upright (`false`) runs.
    pub fn with_italic(mut self, italic: bool) -> Self {
        self.italic = Some(italic);
        self
    }

    /// Restricts this descriptor to runs containing at least one code point in `ranges`.
    pub fn with_unicode_ranges(
        mut self,
        ranges: impl IntoIterator<Item = RangeInclusive<u32>>,
    ) -> Self {
        self.unicode_ranges = ranges.into_iter().collect();
        self
    }

    /// Whether `weight` satisfies this descriptor's optional weight range.
    pub fn matches_weight(&self, weight: f32) -> bool {
        match &self.weight {
            None => true,
            Some(range) => {
                weight.is_finite() && *range.start() <= weight && weight <= *range.end()
            }
        }
    }

    /// Whether `italic` satisfies this descriptor's optional italic predicate.
    pub fn matches_italic(&self, italic: bool) -> bool {
        self.italic.is_none_or(|want| want == italic)
    }

    /// Whether `ch` satisfies this descriptor's `unicode_ranges` (always `true` when empty).
    pub fn matches_char(&self, ch: char) -> bool {
        if self.unicode_ranges.is_empty() {
            return true;
        }
        let cp = ch as u32;
        self.unicode_ranges
            .iter()
            .any(|range| *range.start() <= cp && cp <= *range.end())
    }
}
/// Dedicated keyboard modifier and key-symbol glyphs
/// (`⌘ ⇧ ⌥ ⌃ ⏎ ↩ ↵ ⌫ ⌦ ⎋ ⇥ ⇤ ⇪ ⇞ ⇟ ⌤ ⌧ ⏏`).
///
/// Plain directional arrows (`← → ↑ ↓ ↖ ↘`) are excluded so prose (`"A → B"`) stays in the
/// primary sans face, directional arrows stay consistent with `↗ ↙ ↔ ↕ ↪`, and plain arrows
/// never trigger eager system symbol fallback loading.
#[doc(hidden)]
pub fn is_keyboard_symbol(ch: char) -> bool {
    matches!(
        ch,
        '⌘' | '⇧' | '⌥' | '⌃'
            | '⏎' | '↩' | '↵'
            | '⌫' | '⌦' | '⎋'
            | '⇥' | '⇤' | '⇪'
            | '⇞' | '⇟' | '⌤' | '⌧' | '⏏'
    )
}

/// Whether `ch` is an emoji or other pictograph (`Extended_Pictographic`), as ZWJ sequences
/// join.
#[doc(hidden)]
pub fn is_pictographic(ch: char) -> bool {
    rune_unicode::is_extended_pictographic(ch)
}
