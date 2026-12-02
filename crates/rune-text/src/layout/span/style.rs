//! Per-range font family and OpenType feature overrides ([`SpanFamily`], [`SpanStyle`]).
//!
//! Kept separate from literal-constructible [`Span`](super::Span) so apps that construct
//! `Span { ... }` directly keep compiling unchanged.

use std::ops::Range;

use rune_core::tok::Family;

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

/// Per-range font family and OpenType feature overrides over UTF-8 byte range `start..end`.
///
/// Features layer on top of the element's `TextStyle::features` (and `El::font_features`); later
/// settings for the same 4-byte OpenType tag win. Kept separate from literal-constructible
/// [`Span`](super::Span) so existing `Span { ... }` literals stay source-compatible.
///
/// ```
/// use rune_text::{SpanFamily, SpanStyle};
///
/// let style = SpanStyle::new(0, 8)
///     .family("IBM Plex Mono")
///     .feature(*b"tnum", 1)
///     .feature(*b"zero", 1);
/// assert_eq!(style.span_family(), Some(&SpanFamily::Named("IBM Plex Mono".into())));
/// assert_eq!(style.span_features(), &[(*b"tnum", 1), (*b"zero", 1)]);
/// ```
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct SpanStyle {
    start: u32,
    end: u32,
    family: Option<SpanFamily>,
    features: Vec<([u8; 4], u16)>,
}

impl SpanStyle {
    /// Creates an empty style override for UTF-8 byte range `start..end`.
    pub fn new(start: usize, end: usize) -> Self {
        Self {
            start: start.min(u32::MAX as usize) as u32,
            end: end.min(u32::MAX as usize) as u32,
            family: None,
            features: Vec::new(),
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

    /// Whether this range sets either a font family or at least one OpenType feature.
    pub fn has_effect(&self) -> bool {
        self.start < self.end && (self.family.is_some() || !self.features.is_empty())
    }

    /// Returns a clone of this override with its byte range replaced by `start..end`.
    #[doc(hidden)]
    pub fn with_range(&self, start: u32, end: u32) -> Self {
        Self {
            start,
            end,
            family: self.family.clone(),
            features: self.features.clone(),
        }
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
    for feat in parley::FontFeature::parse_css_list(css).flatten() {
        push_feature(&mut out, feat.tag.to_bytes(), feat.value);
    }
    out
}

/// Layers `extra` OpenType features on top of `base`. Later tags override earlier tags of the
/// same 4-byte code; `trak` entries are excluded from the returned Parley feature list.
pub(crate) fn merge_parley_features(
    base: &[parley::FontFeature],
    extra: &[([u8; 4], u16)],
) -> Vec<parley::FontFeature> {
    let mut out = Vec::with_capacity(base.len() + extra.len());
    for &f in base {
        if f.tag.to_bytes() != *b"trak" {
            if let Some(existing) = out.iter_mut().find(|e: &&mut parley::FontFeature| e.tag == f.tag) {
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
        let ptag = parley::setting::Tag::new(&tag);
        if let Some(existing) = out.iter_mut().find(|e| e.tag == ptag) {
            existing.value = value;
        } else {
            out.push(parley::FontFeature::new(ptag, value));
        }
    }
    out
}

/// Flattens overlapping [`SpanStyle`]s into sorted, non-overlapping elementary intervals so each
/// subrange receives the combined font family and layered OpenType features of every style
/// covering it (later styles winning on family or identical feature tags).
pub(crate) fn flatten_span_styles(styles: &[SpanStyle]) -> Vec<SpanStyle> {
    if styles.is_empty() {
        return Vec::new();
    }
    if styles.iter().all(SpanStyle::has_effect)
        && styles.windows(2).all(|w| w[0].end <= w[1].start)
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
    bounds.sort_unstable();
    bounds.dedup();
    order.sort_by_key(|&i| styles[i].start);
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
        }
        if let Some(last) = out.last_mut()
            && last.end == merged.start
            && last.family == merged.family
            && last.features == merged.features
        {
            last.end = merged.end;
        } else {
            out.push(merged);
        }
    }
    out
}
