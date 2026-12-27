//! Per-range font family, OpenType feature, baseline offset, and line-height mode overrides
//! ([`LineHeightMode`], [`SpanFamily`], [`SpanStyle`]).
//!
//! Kept separate from literal-constructible [`Span`](super::Span) so apps that construct
//! `Span { ... }` directly keep compiling unchanged.

use std::fmt;
use std::ops::Range;

use rune_core::tok::Family;
use crate::engine_types::{Feature, Variation};
use crate::locale::FontWidth;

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

/// Deduplicated OpenType variation settings with canonical finite `f32` values (`-0.0` normalized
/// to `0.0`) so [`SpanStyle`] stays `Eq + Hash` while [`SpanStyle::span_variations`] borrows a
/// plain `&[([u8; 4], f32)]` slice.
#[derive(Clone, Debug, Default)]
struct VariationList(Vec<([u8; 4], f32)>);

impl PartialEq for VariationList {
    fn eq(&self, other: &Self) -> bool {
        self.0.len() == other.0.len()
            && self
                .0
                .iter()
                .zip(&other.0)
                .all(|(&(ta, va), &(tb, vb))| ta == tb && va.to_bits() == vb.to_bits())
    }
}

impl Eq for VariationList {}

impl std::hash::Hash for VariationList {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.0.len().hash(state);
        for &(tag, value) in &self.0 {
            (tag, value.to_bits()).hash(state);
        }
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

/// Word-breaking mode for wrapped text (`El::word_break`, `RichLayoutOptions::word_break`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum WordBreak {
    /// Default UAX #14 line breaking (allows breaks between Hangul syllables as well as CJK
    /// ideographs).
    #[default]
    Normal,
    /// Keeps Hangul words together (treating Hangul as alphabetic per the UAX #14 LB27 note and
    /// keeping particles attached after closing brackets, closing quotes, and Hanja) without
    /// changing Chinese or Japanese line breaks.
    KeepHangul,
}

/// Line-wrapping style for wrapped text (`El::text_wrap`), matching CSS `text-wrap-style`.
///
/// Inherited by descendant elements in the subtree. Elements that neither set nor inherit a
/// `TextWrap` fall back to the process-wide [`set_pretty_wrap`](crate::set_pretty_wrap) default
/// ([`Self::Pretty`] when enabled, [`Self::Greedy`] otherwise).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum TextWrap {
    /// Fill each line as far as it fits before breaking to the next (default when
    /// [`set_pretty_wrap`](crate::set_pretty_wrap) is off).
    #[default]
    Greedy,
    /// Avoid a lone short orphan word on the last line, matching Chromium's
    /// `text-wrap-style: pretty`.
    Pretty,
    /// Even out line lengths on short paragraphs (up to [`Self::BALANCE_MAX_LINES`] lines,
    /// matching Chromium's `text-wrap: balance`) by choosing the narrowest break width that
    /// preserves the greedy line count without introducing new emergency mid-word breaks. Longer
    /// paragraphs fall back to greedy wrapping.
    Balance,
}

impl TextWrap {
    /// Maximum greedy line count balanced by [`Self::Balance`] (matches Chromium's 6-line cap).
    pub const BALANCE_MAX_LINES: usize = 6;
}

/// Which block edges of a text element or text input to trim (`El::text_box_trim`), matching CSS
/// `text-box-trim`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum TextBoxTrim {
    /// Keep the full line boxes and half-leading (default).
    #[default]
    None,
    /// Trim the space above the first line to the configured [`TextBoxOver`] edge.
    Start,
    /// Trim the space below the last line to the configured [`TextBoxUnder`] edge.
    End,
    /// Trim both above the first line and below the last line.
    Both,
}

impl TextBoxTrim {
    /// Whether this mode trims the space above the first line.
    #[inline]
    pub const fn trims_start(self) -> bool {
        matches!(self, Self::Start | Self::Both)
    }

    /// Whether this mode trims the space below the last line.
    #[inline]
    pub const fn trims_end(self) -> bool {
        matches!(self, Self::End | Self::Both)
    }
}

/// Metric used for the over (top) edge when [`TextBoxTrim`] trims the first line, matching CSS
/// `text-box-edge`'s over component.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum TextBoxOver {
    /// The primary font's ascent, removing half-leading above it (default).
    #[default]
    Text,
    /// The primary font's cap height (OS/2 `sCapHeight`, falling back to `0.7 * font_size`).
    Cap,
    /// The primary font's x-height (OS/2 `sxHeight`, falling back to `0.56 * ascent`).
    Ex,
}

/// Metric used for the under (bottom) edge when [`TextBoxTrim`] trims the last line, matching CSS
/// `text-box-edge`'s under component.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum TextBoxUnder {
    /// The primary font's descent, removing half-leading below it (default).
    #[default]
    Text,
    /// The alphabetic baseline, trimming descender space and half-leading below it.
    Alphabetic,
}

/// Over and under font-metric edges paired with [`TextBoxTrim`] (`El::text_box_edge`), matching
/// CSS `text-box-edge`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct TextBoxEdge {
    /// Edge above the first line's baseline.
    pub over: TextBoxOver,
    /// Edge below the last line's baseline.
    pub under: TextBoxUnder,
}

impl TextBoxEdge {
    /// Default `text text` edge pair (font ascent and descent, trimming only half-leading).
    pub const TEXT: Self = Self { over: TextBoxOver::Text, under: TextBoxUnder::Text };
    /// `cap alphabetic` edge pair (cap height to alphabetic baseline).
    pub const CAP_ALPHABETIC: Self = Self { over: TextBoxOver::Cap, under: TextBoxUnder::Alphabetic };
    /// `ex alphabetic` edge pair (x-height to alphabetic baseline).
    pub const EX_ALPHABETIC: Self = Self { over: TextBoxOver::Ex, under: TextBoxUnder::Alphabetic };

    /// Creates a `TextBoxEdge` from explicit `over` and `under` metrics.
    #[inline]
    pub const fn new(over: TextBoxOver, under: TextBoxUnder) -> Self {
        Self { over, under }
    }
}

impl LineHeightMode {
    /// Whether a non-empty layout with this paragraph mode skips the `style.line_px()` height
    /// floor in `layout_height_with_mode` / `spec_height_with_mode`.
    #[inline]
    #[doc(hidden)]
    pub const fn skips_height_floor(self) -> bool {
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
    #[doc(hidden)]
    pub fn is_mono(&self) -> bool {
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
    variations: VariationList,
    baseline_offset: Option<FinitePt>,
    expand_line_height: Option<bool>,
    line_height_mode: Option<LineHeightMode>,
    letter_spacing: Option<FinitePt>,
    word_spacing: Option<FinitePt>,
    font_width: Option<FinitePt>,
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
            variations: VariationList::default(),
            baseline_offset: None,
            expand_line_height: None,
            line_height_mode: None,
            letter_spacing: None,
            word_spacing: None,
            font_width: None,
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

    /// Adds or overrides one OpenType variation axis `(tag, value)` (for example `(*b"GRAD", 50.0)`
    /// or `(*b"slnt", -10.0)`) on top of the element's `TextStyle::variations`. Later tags win.
    /// Non-finite values (`NaN`, `±inf`) are ignored, and `-0.0` is normalized to `0.0`.
    pub fn variation(mut self, tag: [u8; 4], value: f32) -> Self {
        push_variation(&mut self.variations.0, tag, value);
        self
    }

    /// Adds or overrides multiple OpenType `(tag, value)` variation axis settings on top of the
    /// element's `TextStyle::variations`. Later tags win; non-finite values are ignored.
    pub fn variations(mut self, variations: impl IntoIterator<Item = ([u8; 4], f32)>) -> Self {
        for (tag, value) in variations {
            push_variation(&mut self.variations.0, tag, value);
        }
        self
    }

    /// Parses a CSS `font-variation-settings` string (for example `"'GRAD' 50, 'slnt' -10"`) and
    /// layers its settings on top of this range's variations (and the element's
    /// `TextStyle::variations`), with later tags winning.
    pub fn variations_css(mut self, css: &str) -> Self {
        for var in crate::css::parse_css_variation_list(css).flatten() {
            push_variation(&mut self.variations.0, var.tag, var.value);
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

    /// Overrides the element's word spacing (`El::word_spacing`) with `points` logical points
    /// added to each word separator over this range, matching CSS `word-spacing`.
    ///
    /// Non-finite values (`NaN`, `±inf`) are ignored, and `-0.0` is normalized to `0.0`. Passing
    /// `0.0` explicitly resets an earlier overlapping override or element word spacing back to
    /// `0.0`.
    pub fn word_spacing(mut self, points: f32) -> Self {
        if let Some(pt) = FinitePt::new(points) {
            self.word_spacing = Some(pt);
        }
        self
    }

    /// Overrides the element's font width (`El::font_width`) for face matching and the variable
    /// `wdth` axis over this range, matching CSS `font-stretch` / `font-width`.
    ///
    /// Non-finite or non-positive widths are ignored; valid ratios are clamped to `0.01..=100.0`.
    pub fn font_width(mut self, width: FontWidth) -> Self {
        let ratio = width.ratio();
        if ratio.is_finite() && ratio > 0.0 {
            self.font_width = FinitePt::new(ratio.clamp(0.01, 100.0));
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

    /// The OpenType `(tag, value)` variation axis overrides for this range, in application order.
    pub fn span_variations(&self) -> &[([u8; 4], f32)] {
        &self.variations.0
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

    /// The per-range word-spacing override in logical points, if any.
    pub fn span_word_spacing(&self) -> Option<f32> {
        self.word_spacing.map(FinitePt::get)
    }

    /// The per-range [`FontWidth`] override, if any.
    pub fn span_font_width(&self) -> Option<FontWidth> {
        self.font_width.map(|pt| FontWidth::from_ratio(pt.get()))
    }

    /// The canonical BCP 47 language override for this range, if any.
    pub const fn span_lang(&self) -> Option<crate::Language> {
        self.lang
    }

    /// Whether this range sets any style override on a non-empty byte range.
    pub fn has_effect(&self) -> bool {
        self.start < self.end
            && (self.family.is_some()
                || !self.features.is_empty()
                || !self.variations.0.is_empty()
                || self.baseline_offset.is_some()
                || self.expand_line_height.is_some()
                || self.line_height_mode.is_some()
                || self.letter_spacing.is_some()
                || self.word_spacing.is_some()
                || self.font_width.is_some()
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
            variations: self.variations.clone(),
            baseline_offset: self.baseline_offset,
            expand_line_height: self.expand_line_height,
            line_height_mode: self.line_height_mode,
            letter_spacing: self.letter_spacing,
            word_spacing: self.word_spacing,
            font_width: self.font_width,
            lang: self.lang,
        }
    }

    /// Returns the subset of this override supported by editable `text_input` fields: preserves
    /// `start`, `end`, `family`, `features`, `variations`, `letter_spacing`, `word_spacing`,
    /// `font_width`, and `lang`, clears vertical line-box overrides (`baseline_offset`,
    /// `expand_line_height`, `line_height_mode`), and returns `Some(out)` only when
    /// `out.has_effect()`.
    #[doc(hidden)]
    pub fn for_text_input(&self) -> Option<Self> {
        let out = Self {
            start: self.start,
            end: self.end,
            family: self.family.clone(),
            features: self.features.clone(),
            variations: self.variations.clone(),
            baseline_offset: None,
            expand_line_height: None,
            line_height_mode: None,
            letter_spacing: self.letter_spacing,
            word_spacing: self.word_spacing,
            font_width: self.font_width,
            lang: self.lang,
        };
        out.has_effect().then_some(out)
    }

    /// Retained heap bytes owned by this override (named family, features, and variations buffers).
    #[doc(hidden)]
    pub fn heap_bytes(&self) -> usize {
        let family_bytes = match &self.family {
            Some(SpanFamily::Named(s)) => s.capacity(),
            _ => 0,
        };
        family_bytes
            .saturating_add(
                self.features.capacity().saturating_mul(std::mem::size_of::<([u8; 4], u16)>()),
            )
            .saturating_add(
                self.variations.0.capacity().saturating_mul(std::mem::size_of::<([u8; 4], f32)>()),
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
    for feat in crate::css::parse_css_feature_list(css).flatten() {
        push_feature(&mut out, feat.tag, feat.value);
    }
    out
}

/// Layers `extra` OpenType features on top of `base`. Later tags override earlier tags of the
/// same 4-byte code; `trak` entries are excluded from the returned Parley feature list.
#[doc(hidden)]
pub fn merge_features(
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

/// Inserts or updates a finite `(tag, value)` variation axis in `list`, normalizing `-0.0` to
/// `0.0` and letting later values win while keeping the first position of a repeated tag.
#[doc(hidden)]
pub fn push_variation(list: &mut Vec<([u8; 4], f32)>, tag: [u8; 4], value: f32) {
    if !value.is_finite() {
        return;
    }
    let canonical = if value == 0.0 { 0.0 } else { value };
    if let Some(existing) = list.iter_mut().find(|(t, _)| *t == tag) {
        existing.1 = canonical;
    } else {
        list.push((tag, canonical));
    }
}

/// Layers `extra` OpenType variation axes on top of `base`. Later tags override earlier tags of
/// the same 4-byte code.
#[doc(hidden)]
pub fn merge_variations(base: &[Variation], extra: &[([u8; 4], f32)]) -> Vec<Variation> {
    let mut out = Vec::with_capacity(base.len() + extra.len());
    for &v in base {
        if let Some(existing) = out.iter_mut().find(|e: &&mut Variation| e.tag == v.tag) {
            existing.value = v.value;
        } else {
            out.push(v);
        }
    }
    for &(tag, value) in extra {
        if !value.is_finite() {
            continue;
        }
        let canonical = if value == 0.0 { 0.0 } else { value };
        if let Some(existing) = out.iter_mut().find(|e| e.tag == tag) {
            existing.value = canonical;
        } else {
            out.push(Variation::new(tag, canonical));
        }
    }
    out
}

impl SpanStyle {
    /// Whether `self` and `other` carry identical style attributes (ignoring `start..end`).
    #[doc(hidden)]
    pub fn same_attrs(&self, other: &Self) -> bool {
        let Self {
            start: _,
            end: _,
            family,
            features,
            variations,
            baseline_offset,
            expand_line_height,
            line_height_mode,
            letter_spacing,
            word_spacing,
            font_width,
            lang,
        } = other;
        self.family == *family
            && self.features == *features
            && self.variations == *variations
            && self.baseline_offset == *baseline_offset
            && self.expand_line_height == *expand_line_height
            && self.line_height_mode == *line_height_mode
            && self.letter_spacing == *letter_spacing
            && self.word_spacing == *word_spacing
            && self.font_width == *font_width
            && self.lang == *lang
    }
}

/// Flattens overlapping [`SpanStyle`]s into sorted, non-overlapping elementary intervals so each
/// subrange receives the combined font family and layered OpenType features of every style
/// covering it (later styles winning on family or identical feature tags).
#[doc(hidden)]
pub fn flatten_span_styles(styles: &[SpanStyle]) -> Vec<SpanStyle> {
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
            for &(tag, value) in &s.variations.0 {
                push_variation(&mut merged.variations.0, tag, value);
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
            if s.word_spacing.is_some() {
                merged.word_spacing = s.word_spacing;
            }
            if s.font_width.is_some() {
                merged.font_width = s.font_width;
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
