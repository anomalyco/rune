//! Per-range font family, OpenType feature, baseline offset, and line-height mode overrides
//! ([`LineHeightMode`], [`SpanFamily`], [`SpanStyle`]).
//!
//! Kept separate from literal-constructible [`Span`](super::Span) so apps that construct
//! `Span { ... }` directly keep compiling unchanged.

use std::collections::VecDeque;
use std::fmt;
use std::ops::Range;

use rune_core::tok::Family;
use crate::engine::Feature;

/// Finite logical-point value stored as canonical IEEE-754 bits (`-0.0` normalized to `0.0`) so
/// [`SpanStyle`] remains `Eq + Hash` while formatting as a readable `f32`.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct FinitePt(u32);

impl FinitePt {
    pub(super) fn new(v: f32) -> Option<Self> {
        if !v.is_finite() {
            return None;
        }
        let canonical = if v == 0.0 { 0.0 } else { v };
        Some(Self(canonical.to_bits()))
    }

    pub(super) fn get(self) -> f32 {
        f32::from_bits(self.0)
    }
}

impl fmt::Debug for FinitePt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.get().fmt(f)
    }
}

/// How Parley resolves line height and vertical run alignment for a paragraph or [`SpanStyle`]
/// byte range.
///
/// Set per paragraph via `RichLayoutOptions::line_height_mode` or `El::line_height_mode`, and
/// optionally overridden per range via [`SpanStyle::line_height_mode`] or
/// `El::span_line_height_mode`. Defaults to [`Self::Relative`] so existing text layout stays
/// unchanged.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum LineHeightMode {
    /// Default: uses `LineHeight::Absolute(style.line_px())` on the paragraph, scales resized
    /// `Span` ranges with `LineHeight::FontSizeRelative(style.line_px() / style.size)`, and
    /// floors layout height at `style.line_px() * scale`.
    #[default]
    Relative,
    /// Keeps `LineHeight::Absolute(style.line_px())` on inline runs without applying
    /// `FontSizeRelative` scaling to resized spans, aligning runs on the shared baseline.
    Absolute,
    /// Uses `LineHeight::MetricsRelative(1.0)` (each run's own font metrics) on default and
    /// resized spans, skipping the `style.line_px()` minimum height floor on non-empty layouts.
    FontMetrics,
    /// Pairs `LineHeight::Absolute(style.line_px())` with `VerticalAlign::TOP` on runs so
    /// mixed-size inline run boxes align flush to the line box's top edge.
    TopAligned,
}

impl LineHeightMode {
    /// Whether a non-empty layout with this paragraph mode skips the `style.line_px()` height
    /// floor in `layout_height_with_mode` / `spec_height_with_mode`.
    #[inline]
    pub(crate) const fn skips_height_floor(self) -> bool {
        matches!(self, Self::FontMetrics)
    }
}

/// Font family override for a UTF-8 byte range of a text element (see [`SpanStyle`] and
/// `El::span_family`).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum SpanFamily {
    /// The app's sans slot ([`Family::Sans`]).
    Sans,
    /// The app's monospace slot ([`Family::Mono`]).
    Mono,
    /// The platform's system monospace font ([`Family::SystemMono`]).
    SystemMono,
    /// A font family name or comma-separated CSS family list ([`Family::Named`]).
    ///
    /// An installed system family not registered via `AppSpec::fonts` or `add_font` loads lazily
    /// on first use, just as [`Family::Named`] on a text element does.
    Named(String),
}

impl SpanFamily {
    /// A named font family or comma-separated CSS family list.
    pub fn named(family: impl Into<String>) -> Self {
        Self::Named(family.into())
    }

    /// Whether this family selects a monospace slot (`Mono` or `SystemMono`).
    pub(crate) fn is_mono(&self) -> bool {
        matches!(self, Self::Mono | Self::SystemMono)
    }
}

impl From<Family> for SpanFamily {
    fn from(family: Family) -> Self {
        match family {
            Family::Sans => Self::Sans,
            Family::Mono => Self::Mono,
            Family::SystemMono => Self::SystemMono,
            Family::Named(list) => Self::Named(list.to_owned()),
        }
    }
}

impl From<&str> for SpanFamily {
    fn from(family: &str) -> Self {
        Self::Named(family.to_owned())
    }
}

impl From<String> for SpanFamily {
    fn from(family: String) -> Self {
        Self::Named(family)
    }
}

impl From<&String> for SpanFamily {
    fn from(family: &String) -> Self {
        Self::Named(family.clone())
    }
}

/// Per-range font family, OpenType feature, and inline baseline offset overrides over UTF-8 byte
/// range `start..end`.
///
/// Features layer on top of the element's `TextStyle::features` (and `El::font_features`); later
/// settings for the same 4-byte OpenType tag win. Baseline offsets shift glyphs vertically within
/// the same shaped paragraph run (positive = raised superscript, negative = lowered subscript)
/// without inflating surrounding line spacing unless [`Self::expand_line_height`] is enabled. Kept
/// separate from literal-constructible [`Span`](super::Span) so existing `Span { ... }` literals
/// stay source-compatible.
///
/// ```
/// use rune_text::{SpanFamily, SpanStyle};
///
/// let style = SpanStyle::new(0, 8)
///     .family("IBM Plex Mono")
///     .feature(*b"tnum", 1)
///     .feature(*b"zero", 1)
///     .baseline_offset(4.0);
/// assert_eq!(style.span_family(), Some(&SpanFamily::Named("IBM Plex Mono".into())));
/// assert_eq!(style.span_features(), &[(*b"tnum", 1), (*b"zero", 1)]);
/// assert_eq!(style.span_baseline_offset(), Some(4.0));
/// ```
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct SpanStyle {
    start: u32,
    end: u32,
    family: Option<SpanFamily>,
    features: Vec<([u8; 4], u16)>,
    baseline_offset: Option<FinitePt>,
    expand_line_height: Option<bool>,
    line_height_mode: Option<LineHeightMode>,
    letter_spacing: Option<FinitePt>,
    lang: Option<crate::Language>,
}

impl SpanStyle {
    /// Creates an empty style override for UTF-8 byte range `start..end`.
    pub fn new(start: usize, end: usize) -> Self {
        Self {
            start: start.min(u32::MAX as usize) as u32,
            end: end.min(u32::MAX as usize) as u32,
            family: None,
            features: Vec::new(),
            baseline_offset: None,
            expand_line_height: None,
            line_height_mode: None,
            letter_spacing: None,
            lang: None,
        }
    }

    /// Sets the font family for this range (accepts [`Family`], [`SpanFamily`], `&str`, or
    /// `String`). Empty or whitespace-only named strings are ignored.
    pub fn family(mut self, family: impl Into<SpanFamily>) -> Self {
        let family = family.into();
        match family {
            SpanFamily::Named(ref s) if s.trim().is_empty() => {}
            other => self.family = Some(other),
        }
        self
    }

    /// Alias for [`Self::family`].
    pub fn font_family(self, family: impl Into<SpanFamily>) -> Self {
        self.family(family)
    }

    /// Adds or overrides one OpenType feature `(tag, value)` (for example `(*b"tnum", 1)` or
    /// `(*b"liga", 0)`) on top of the element's features.
    pub fn feature(mut self, tag: [u8; 4], value: u16) -> Self {
        push_feature(&mut self.features, tag, value);
        self
    }

    /// Adds or overrides multiple OpenType `(tag, value)` feature settings on top of the
    /// element's features.
    pub fn features(mut self, features: impl IntoIterator<Item = ([u8; 4], u16)>) -> Self {
        for (tag, value) in features {
            push_feature(&mut self.features, tag, value);
        }
        self
    }

    /// Alias for [`Self::features`].
    pub fn font_features(self, features: impl IntoIterator<Item = ([u8; 4], u16)>) -> Self {
        self.features(features)
    }

    /// Parses a CSS `font-feature-settings` string (for example `"'tnum' 1, 'smcp' 1, 'liga' 0"`)
    /// and layers its settings on top of this range's features.
    pub fn features_css(mut self, css: &str) -> Self {
        for (tag, value) in parse_css_features(css) {
            push_feature(&mut self.features, tag, value);
        }
        self
    }

    /// Shifts this range's baseline by `points` logical points relative to the paragraph baseline
    /// (positive raises glyphs for superscripts; negative lowers glyphs for subscripts).
    ///
    /// Non-finite values (`NaN`, `±inf`) are ignored, and `-0.0` is normalized to `0.0`. Passing
    /// `0.0` explicitly resets an earlier overlapping baseline offset back to the line baseline.
    ///
    /// By default a non-zero shift applies CSS `line-height: 0` (`LineHeight::Absolute(0.0)`) so
    /// typical superscripts and subscripts do not inflate surrounding paragraph line spacing. Call
    /// [`Self::expand_line_height`] with `true` to let the shifted span keep its own line height
    /// and expand the line box.
    pub fn baseline_offset(mut self, points: f32) -> Self {
        if let Some(pt) = FinitePt::new(points) {
            self.baseline_offset = Some(pt);
        }
        self
    }

    /// Controls whether a baseline-shifted range keeps its normal line height (potentially
    /// expanding the enclosing line box) instead of clamping its line-height contribution to `0`.
    /// Defaults to `false`.
    pub fn expand_line_height(mut self, expand: bool) -> Self {
        self.expand_line_height = Some(expand);
        self
    }

    /// Overrides the [`LineHeightMode`] for this range on top of the paragraph's mode.
    pub fn line_height_mode(mut self, mode: LineHeightMode) -> Self {
        self.line_height_mode = Some(mode);
        self
    }

    /// Overrides the element's tracking (`TextStyle::tracking`) with `points` logical points of
    /// letter spacing over this range (added on top of any font `trak` table spacing, and
    /// skipped on invisible zero-width formatting controls).
    ///
    /// Non-finite values (`NaN`, `±inf`) are ignored, and `-0.0` is normalized to `0.0`. Passing
    /// `0.0` explicitly resets an earlier overlapping letter-spacing override or paragraph
    /// tracking back to `0.0`.
    pub fn letter_spacing(mut self, points: f32) -> Self {
        if let Some(pt) = FinitePt::new(points) {
            self.letter_spacing = Some(pt);
        }
        self
    }

    /// Overrides the content language (BCP 47 tag, such as `"ja"`, `"zh-Hant"`, or `"fr"`) for
    /// this range. Empty or malformed tags are ignored.
    pub fn lang(mut self, tag: impl AsRef<str>) -> Self {
        let trimmed = tag.as_ref().trim();
        if !trimmed.is_empty()
            && let Ok(lang) = crate::Language::parse(trimmed)
        {
            self.lang = Some(lang);
        }
        self
    }

    /// Start UTF-8 byte offset of this range.
    pub const fn start(&self) -> u32 {
        self.start
    }

    /// End UTF-8 byte offset of this range.
    pub const fn end(&self) -> u32 {
        self.end
    }

    /// UTF-8 byte range `start..end`.
    pub const fn range(&self) -> Range<usize> {
        self.start as usize..self.end as usize
    }

    /// The font family override for this range, if any.
    pub fn span_family(&self) -> Option<&SpanFamily> {
        self.family.as_ref()
    }

    /// The OpenType `(tag, value)` feature overrides for this range, in application order.
    pub fn span_features(&self) -> &[([u8; 4], u16)] {
        &self.features
    }

    /// The inline baseline offset override in logical points (positive = raised, negative =
    /// lowered), if any.
    pub fn span_baseline_offset(&self) -> Option<f32> {
        self.baseline_offset.map(FinitePt::get)
    }

    /// Whether a baseline-shifted range keeps its normal line height to expand the line box.
    pub fn expands_line_height(&self) -> bool {
        self.expand_line_height.unwrap_or(false)
    }

    /// Explicit `expand_line_height` setting on this range, if set.
    #[doc(hidden)]
    pub const fn span_expand_line_height(&self) -> Option<bool> {
        self.expand_line_height
    }

    /// The [`LineHeightMode`] override for this range, if any.
    pub const fn span_line_height_mode(&self) -> Option<LineHeightMode> {
        self.line_height_mode
    }

    /// The per-range letter-spacing override in logical points, if any.
    pub fn span_letter_spacing(&self) -> Option<f32> {
        self.letter_spacing.map(FinitePt::get)
    }

    /// The canonical BCP 47 language override for this range, if any.
    pub const fn span_lang(&self) -> Option<crate::Language> {
        self.lang
    }

    /// Whether this range sets a font family, at least one OpenType feature, a baseline offset,
    /// a line-height mode override, or letter spacing.
    pub fn has_effect(&self) -> bool {
        self.start < self.end
            && (self.family.is_some()
                || !self.features.is_empty()
                || self.baseline_offset.is_some()
                || self.expand_line_height.is_some()
                || self.line_height_mode.is_some()
                || self.letter_spacing.is_some()
                || self.lang.is_some())
    }

    /// Returns a clone of this override with its byte range replaced by `start..end`.
    #[doc(hidden)]
    pub fn with_range(&self, start: u32, end: u32) -> Self {
        Self {
            start,
            end,
            family: self.family.clone(),
            features: self.features.clone(),
            baseline_offset: self.baseline_offset,
            expand_line_height: self.expand_line_height,
            line_height_mode: self.line_height_mode,
            letter_spacing: self.letter_spacing,
            lang: self.lang,
        }
    }

    /// Returns the subset of this override supported by editable `text_input` fields: preserves
    /// `start`, `end`, `family`, `features`, and `letter_spacing`, clears vertical line-box
    /// overrides (`baseline_offset`, `expand_line_height`, `line_height_mode`), and returns
    /// `Some(out)` only when `out.has_effect()`.
    #[doc(hidden)]
    pub fn for_text_input(&self) -> Option<Self> {
        let out = Self {
            start: self.start,
            end: self.end,
            family: self.family.clone(),
            features: self.features.clone(),
            baseline_offset: None,
            expand_line_height: None,
            line_height_mode: None,
            letter_spacing: self.letter_spacing,
            lang: self.lang,
        };
        out.has_effect().then_some(out)
    }

    /// Retained heap bytes owned by this override (named family buffer + OpenType features buffer).
    #[doc(hidden)]
    pub fn heap_bytes(&self) -> usize {
        let family_bytes = match &self.family {
            Some(SpanFamily::Named(s)) => s.capacity(),
            _ => 0,
        };
        family_bytes.saturating_add(
            self.features.capacity().saturating_mul(std::mem::size_of::<([u8; 4], u16)>()),
        )
    }
}

/// Inserts or updates `(tag, value)` in `list`, keeping the first position of a repeated tag so
/// feature lists stay deduplicated while later values win.
#[doc(hidden)]
pub fn push_feature(list: &mut Vec<([u8; 4], u16)>, tag: [u8; 4], value: u16) {
    if let Some(existing) = list.iter_mut().find(|(t, _)| *t == tag) {
        existing.1 = value;
    } else {
        list.push((tag, value));
    }
}

/// Parses a CSS `font-feature-settings` list into deduplicated `(tag, value)` pairs.
#[doc(hidden)]
pub fn parse_css_features(css: &str) -> Vec<([u8; 4], u16)> {
    let mut out = Vec::new();
    for feat in crate::fonts::css::parse_css_feature_list(css).flatten() {
        push_feature(&mut out, feat.tag, feat.value);
    }
    out
}

/// Layers `extra` OpenType features on top of `base`. Later tags override earlier tags of the
/// same 4-byte code; `trak` entries are excluded from the returned Parley feature list.
pub(crate) fn merge_features(
    base: &[Feature],
    extra: &[([u8; 4], u16)],
) -> Vec<Feature> {
    let mut out = Vec::with_capacity(base.len() + extra.len());
    for &f in base {
        if f.tag != *b"trak" {
            if let Some(existing) = out.iter_mut().find(|e: &&mut Feature| e.tag == f.tag) {
                existing.value = f.value;
            } else {
                out.push(f);
            }
        }
    }
    for &(tag, value) in extra {
        if tag == *b"trak" {
            continue;
        }
        if let Some(existing) = out.iter_mut().find(|e| e.tag == tag) {
            existing.value = value;
        } else {
            out.push(Feature::new(tag, value));
        }
    }
    out
}

impl SpanStyle {
    fn same_attrs(&self, other: &Self) -> bool {
        let Self {
            start: _,
            end: _,
            family,
            features,
            baseline_offset,
            expand_line_height,
            line_height_mode,
            letter_spacing,
            lang,
        } = other;
        self.family == *family
            && self.features == *features
            && self.baseline_offset == *baseline_offset
            && self.expand_line_height == *expand_line_height
            && self.line_height_mode == *line_height_mode
            && self.letter_spacing == *letter_spacing
            && self.lang == *lang
    }
}

/// Flattens overlapping [`SpanStyle`]s into sorted, non-overlapping elementary intervals so each
/// subrange receives the combined font family and layered OpenType features of every style
/// covering it (later styles winning on family or identical feature tags).
pub(crate) fn flatten_span_styles(styles: &[SpanStyle]) -> Vec<SpanStyle> {
    if styles.is_empty() {
        return Vec::new();
    }
    if styles.iter().all(SpanStyle::has_effect)
        && styles
            .windows(2)
            .all(|w| w[0].end < w[1].start || (w[0].end == w[1].start && !w[0].same_attrs(&w[1])))
    {
        return styles.to_vec();
    }
    let mut bounds = Vec::with_capacity(styles.len() * 2);
    let mut order: Vec<usize> = Vec::with_capacity(styles.len());
    for (i, s) in styles.iter().enumerate() {
        if s.has_effect() {
            bounds.push(s.start);
            bounds.push(s.end);
            order.push(i);
        }
    }
    if order.is_empty() {
        return Vec::new();
    }
    rune_core::sort::sort_u32(&mut bounds);
    bounds.dedup();
    // `order` holds unique indices, so `(start, i)` is the stable order with no merge scratch.
    rune_core::sort::small_sort_unstable_by(&mut order, |&a, &b| (styles[a].start, a) < (styles[b].start, b));
    let mut active: Vec<usize> = Vec::new();
    let mut next = 0usize;
    let mut out: Vec<SpanStyle> = Vec::with_capacity(bounds.len());
    for w in bounds.windows(2) {
        let (a, b) = (w[0], w[1]);
        active.retain(|&i| styles[i].end > a);
        while next < order.len() && styles[order[next]].start <= a {
            let i = order[next];
            let at = active.partition_point(|&j| j < i);
            active.insert(at, i);
            next += 1;
        }
        if active.is_empty() {
            continue;
        }
        let mut merged = SpanStyle::new(a as usize, b as usize);
        for &i in &active {
            let s = &styles[i];
            if s.family.is_some() {
                merged.family = s.family.clone();
            }
            for &(tag, value) in &s.features {
                push_feature(&mut merged.features, tag, value);
            }
            if s.baseline_offset.is_some() {
                merged.baseline_offset = s.baseline_offset;
            }
            if s.expand_line_height.is_some() {
                merged.expand_line_height = s.expand_line_height;
            }
            if s.line_height_mode.is_some() {
                merged.line_height_mode = s.line_height_mode;
            }
            if s.letter_spacing.is_some() {
                merged.letter_spacing = s.letter_spacing;
            }
            if s.lang.is_some() {
                merged.lang = s.lang;
            }
        }
        if let Some(last) = out.last_mut()
            && last.end == merged.start
            && last.same_attrs(&merged)
        {
            last.end = merged.end;
        } else {
            out.push(merged);
        }
    }
    out
}

/// Static OpenType ligature-enable slice used when `trak` tracking correction requires re-enabling
/// standard/contextual ligatures without allocating a `Vec<FontFeature>`.
pub(crate) const LIGATURES_ON: [Feature; 2] = [
    Feature::new(*b"liga", 1),
    Feature::new(*b"clig", 1),
];

/// Static OpenType ligature-disable slice for monospace code spans and styles.
pub(crate) const LIGATURES_OFF: [Feature; 4] = [
    Feature::new(*b"liga", 0),
    Feature::new(*b"clig", 0),
    Feature::new(*b"calt", 0),
    Feature::new(*b"dlig", 0),
];

const TRAK_TAG: [u8; 4] = *b"trak";
const FEATURE_CACHE_MAX_ENTRIES: usize = 32;
const FEATURE_CACHE_MAX_FEATURES: usize = 16;
const FEATURE_CACHE_MAX_BYTES: usize = 4096;

/// Parsed CSS `TextStyle::features` entry with `trak` stripped and optional pre-prefixed
/// `LIGATURES_ON` slice for zero-alloc shaping under `trak` tracking correction.
#[derive(Clone)]
pub(crate) struct ParsedStyleFeatures {
    features: std::rc::Rc<[Feature]>,
    ligated: Option<std::rc::Rc<[Feature]>>,
    explicit_trak: Option<bool>,
}

impl ParsedStyleFeatures {
    fn heap_bytes(&self) -> usize {
        let rc_hdr = 2 * std::mem::size_of::<usize>();
        let slices = self
            .features
            .len()
            .saturating_add(self.ligated.as_ref().map_or(0, |l| l.len()))
            .saturating_mul(std::mem::size_of::<Feature>());
        let rc_headers = rc_hdr.saturating_mul(1 + usize::from(self.ligated.is_some()));
        slices
            .saturating_add(rc_headers)
            .saturating_add(std::mem::size_of::<(&'static str, Self)>())
    }
}

/// Resolved OpenType features for a single `TextSystem::layout_input_mode` shaping call.
pub(crate) enum ResolvedFeatures {
    Empty,
    Cached(ParsedStyleFeatures),
    Owned {
        features: Vec<Feature>,
        explicit_trak: Option<bool>,
    },
}

impl ResolvedFeatures {
    #[inline]
    pub(crate) fn features(&self) -> &[Feature] {
        match self {
            Self::Empty => &[],
            Self::Cached(p) => &p.features,
            Self::Owned { features, .. } => features,
        }
    }

    #[inline]
    pub(crate) fn ligated(&self) -> Option<&[Feature]> {
        match self {
            Self::Empty => Some(&LIGATURES_ON),
            Self::Cached(p) => Some(p.ligated.as_deref().unwrap_or(&LIGATURES_ON)),
            Self::Owned { features, .. } => features.is_empty().then_some(&LIGATURES_ON[..]),
        }
    }

    #[cfg_attr(not(test), allow(dead_code))]
    #[inline]
    pub(crate) fn tracked(&self) -> bool {
        self.explicit_trak().unwrap_or(true)
    }

    #[inline]
    pub(crate) fn explicit_trak(&self) -> Option<bool> {
        match self {
            Self::Empty => None,
            Self::Cached(p) => p.explicit_trak,
            Self::Owned { explicit_trak, .. } => *explicit_trak,
        }
    }

    #[inline]
    pub(crate) fn stripped(&self) -> bool {
        match self {
            Self::Empty => false,
            Self::Cached(p) => p.explicit_trak.is_some(),
            Self::Owned { .. } => true,
        }
    }
}

/// Small bounded cache of parsed `&'static str` CSS `TextStyle::features` lists (cleared on
/// `idle_rest`) so repeated and streaming shapes allocate zero `Vec<FontFeature>`s.
#[derive(Default)]
pub(crate) struct FeatureCache {
    /// FIFO in insertion order: evicting the oldest is an O(1) `pop_front`.
    entries: VecDeque<(&'static str, ParsedStyleFeatures)>,
    bytes: usize,
    lease: crate::layout::cache::CacheLease,
}

impl FeatureCache {
    pub(crate) fn heap_bytes(&self) -> usize {
        let slack = self
            .entries
            .capacity()
            .saturating_sub(self.entries.len())
            .saturating_mul(std::mem::size_of::<(&'static str, ParsedStyleFeatures)>());
        self.bytes.saturating_add(slack)
    }

    #[inline]
    fn sync_gauge(&mut self) {
        self.lease.set(self.heap_bytes());
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn gauge_bytes(&self) -> usize {
        self.lease.bytes()
    }

    pub(crate) fn clear(&mut self) {
        self.entries.clear();
        self.entries.shrink_to(0);
        self.bytes = 0;
        self.sync_gauge();
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    pub(crate) fn bytes(&self) -> usize {
        self.bytes
    }

    fn get_or_parse(&mut self, css: &'static str) -> ParsedStyleFeatures {
        if let Some((_, parsed)) = self.entries.iter().find(|&&(k, _)| {
            k.len() == css.len() && (std::ptr::eq(k.as_ptr(), css.as_ptr()) || k == css)
        }) {
            return parsed.clone();
        }
        // Match Parley's `FontFeatures::Source` stop-at-first-error boundary on malformed CSS.
        let mut features: Vec<Feature> =
            crate::fonts::css::parse_css_feature_list(css).map_while(Result::ok).collect();
        let explicit_trak = features.iter().rev().find(|f| f.tag == TRAK_TAG).map(|f| f.value != 0);
        if explicit_trak.is_some() {
            features.retain(|f| f.tag != TRAK_TAG);
        }
        let feature_count = features.len();
        let ligated = (!features.is_empty()).then(|| {
            let mut v = Vec::with_capacity(LIGATURES_ON.len() + features.len());
            v.extend_from_slice(&LIGATURES_ON);
            v.extend_from_slice(&features);
            std::rc::Rc::from(v)
        });
        let parsed = ParsedStyleFeatures {
            features: std::rc::Rc::from(features),
            ligated,
            explicit_trak,
        };
        let cost = parsed.heap_bytes();
        if feature_count <= FEATURE_CACHE_MAX_FEATURES && cost <= FEATURE_CACHE_MAX_BYTES {
            while self.entries.len() >= FEATURE_CACHE_MAX_ENTRIES
                || self.bytes.saturating_add(cost) > FEATURE_CACHE_MAX_BYTES
            {
                let Some(evicted) = self.entries.pop_front() else {
                    break;
                };
                self.bytes = self.bytes.saturating_sub(evicted.1.heap_bytes());
            }
            self.bytes = self.bytes.saturating_add(cost);
            self.entries.push_back((css, parsed.clone()));
            self.sync_gauge();
        }
        parsed
    }

    pub(crate) fn resolve(
        &mut self,
        style_features: &'static str,
        element_features: &[([u8; 4], u16)],
    ) -> ResolvedFeatures {
        if element_features.is_empty() {
            if style_features.is_empty() {
                return ResolvedFeatures::Empty;
            }
            return ResolvedFeatures::Cached(self.get_or_parse(style_features));
        }
        let (mut features, mut explicit_trak) = if style_features.is_empty() {
            (Vec::with_capacity(element_features.len()), None)
        } else {
            let parsed = self.get_or_parse(style_features);
            let mut v = Vec::with_capacity(parsed.features.len() + element_features.len());
            v.extend_from_slice(&parsed.features);
            (v, parsed.explicit_trak)
        };
        for &(tag, value) in element_features {
            if tag == TRAK_TAG {
                explicit_trak = Some(value != 0);
            } else if let Some(existing) = features.iter_mut().find(|f| f.tag == tag) {
                existing.value = value;
            } else {
                features.push(Feature::new(tag, value));
            }
        }
        ResolvedFeatures::Owned { features, explicit_trak }
    }
}
