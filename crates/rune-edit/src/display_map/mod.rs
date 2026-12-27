//! Bidirectional byte-offset mapping between a [`TextEdit`] model string and its laid-out
//! display string, supporting concealed byte ranges (zero display width), arbitrary replacement
//! text spans, and IME preedits.

mod edit;
mod offsets;

pub(crate) use edit::{TransformShift, join_transform_shifts, normalize_transform_shifts, push_transform_shift};

use std::num::NonZeroUsize;
use std::ops::Range;

/// One model byte range whose drawn text differs from the underlying model bytes.
///
/// For concealed text, `display` is an empty range (`display.start == display.end`) while
/// `model.start < model.end`. For an IME preedit insertion, `model` may be empty while
/// `display` spans the composed bytes. For replacement text spans, both `model` and
/// `display` are non-empty.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DisplaySpan {
    /// Byte range in the model text (`start <= end`, on UTF-8 char boundaries).
    pub model: Range<usize>,
    /// Byte range in the display text (`start <= end`, empty when concealed).
    pub display: Range<usize>,
}

impl DisplaySpan {
    /// Whether this span hides model bytes with zero display width.
    pub const fn is_concealed(&self) -> bool {
        self.model.start < self.model.end && self.display.start == self.display.end
    }

    /// Whether this span draws non-empty replacement text for a non-empty model byte range.
    pub const fn is_replacement(&self) -> bool {
        self.model.start < self.model.end && self.display.start < self.display.end
    }
}

/// Bidirectional UTF-8 byte-offset map between a field's model text
/// ([`TextEdit::text`](crate::TextEdit::text)) and its laid-out display text
/// ([`TextEdit::display`](crate::TextEdit::display)).
///
/// When no concealed ranges, replacement spans, or IME preedit are active, the map is an
/// identity map with zero heap allocation.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DisplayMap {
    model_len: usize,
    display_len: usize,
    spans: Vec<DisplaySpan>,
    /// 1-based index of the active IME preedit span so `Option<NonZeroUsize>` packs into 8 B.
    preedit_span: Option<NonZeroUsize>,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<DisplayMap>() == 48);

/// A [`DisplayMap`] built on first use and dropped whenever the field's text transforms
/// change.
///
/// A frame asks for the map once per caret geometry, hit test and selection box, and building
/// one allocates its spans; the cache makes the first query after an edit pay for them and the
/// rest read. `OnceLock` keeps `TextEdit` `Sync` where a plain cell would not, and `PartialEq`
/// answers for the field's own state: two edits that draw the same are equal whatever either
/// cached.
///
/// The map sits behind an `Arc` so `TextEdit::clone` (which `text_input` does every frame)
/// bumps a refcount instead of copying the spans.
#[derive(Clone, Debug, Default)]
pub(crate) struct PlainMapCache(std::sync::OnceLock<std::sync::Arc<DisplayMap>>);

impl PlainMapCache {
    /// The cached map, if one was built since the last change.
    #[inline]
    pub(crate) fn get(&self) -> Option<&DisplayMap> {
        self.0.get().map(|map| &**map)
    }

    /// The cached map, building it with `build` when the last transform change dropped it.
    #[inline]
    pub(crate) fn get_or_build(&self, build: impl FnOnce() -> DisplayMap) -> &DisplayMap {
        self.0.get_or_init(|| std::sync::Arc::new(build()))
    }

    /// Drops the cached map. Every text change and every change to `concealed` or
    /// `replacements` calls this.
    #[inline]
    pub(crate) fn forget(&mut self) {
        self.0 = std::sync::OnceLock::new();
    }

    /// Drops the cached map when it describes a different text length than `model_len`, which
    /// happens when an app assigns `TextEdit::text` directly and leaves the transforms valid.
    #[inline]
    pub(crate) fn forget_if_stale(&mut self, model_len: usize) {
        if self.get().is_some_and(|map| map.model_len() != model_len) {
            self.forget();
        }
    }
}

impl PartialEq for PlainMapCache {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

/// Cached preedit-adjusted [`DisplayMap`] for an active IME composition, keyed by the model
/// byte length and selection range `(sel_a, sel_b)` it was built for.
#[derive(Debug)]
pub(crate) struct CachedPreeditMap {
    pub(crate) model_len: usize,
    pub(crate) sel: (usize, usize),
    pub(crate) map: DisplayMap,
}

/// A preedit-adjusted [`DisplayMap`] built on first use during an active IME composition and
/// dropped whenever the composition updates or ends, the selection moves, or display transforms
/// change.
///
/// Sits inside the boxed `ComposingState` payload so idle fields pay zero bytes, uses
/// `OnceLock<Arc<_>>` so `TextEdit` stays `Sync` and per-frame `TextEdit::clone` shares the
/// warm map with a refcount bump, and is ignored by `PartialEq` and `Hash`.
#[derive(Clone, Debug, Default)]
pub(crate) struct PreeditMapCache(std::sync::OnceLock<std::sync::Arc<CachedPreeditMap>>);

impl PreeditMapCache {
    /// The cached preedit map entry, if one was built since the last invalidation.
    #[inline]
    pub(crate) fn get(&self) -> Option<&CachedPreeditMap> {
        self.0.get().map(|entry| &**entry)
    }

    /// The cached preedit map entry, building it with `build` on first use.
    #[inline]
    pub(crate) fn get_or_build(
        &self,
        model_len: usize,
        sel: (usize, usize),
        build: impl FnOnce() -> DisplayMap,
    ) -> &CachedPreeditMap {
        self.0.get_or_init(|| {
            std::sync::Arc::new(CachedPreeditMap { model_len, sel, map: build() })
        })
    }

    /// Drops the cached preedit map.
    #[inline]
    pub(crate) fn forget(&mut self) {
        self.0 = std::sync::OnceLock::new();
    }

    /// Drops the cached preedit map when it describes a different model length or selection
    /// range (for example after direct mutation of `TextEdit::text`, `anchor`, or `focus`).
    #[inline]
    pub(crate) fn forget_if_stale(&mut self, model_len: usize, sel: (usize, usize)) {
        if self.get().is_some_and(|entry| entry.model_len != model_len || entry.sel != sel) {
            self.forget();
        }
    }
}

impl PartialEq for PreeditMapCache {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl std::hash::Hash for PreeditMapCache {
    fn hash<H: std::hash::Hasher>(&self, _: &mut H) {}
}

impl DisplayMap {
    /// Zero-allocation identity map for text of length `len`.
    pub const fn identity(len: usize) -> Self {
        Self { model_len: len, display_len: len, spans: Vec::new(), preedit_span: None }
    }

    /// Build a map for `text` with `concealed` byte ranges hidden (zero display width).
    /// Ranges are clamped to UTF-8 char boundaries, sorted, and overlapping/touching ranges
    /// are merged.
    pub fn from_concealed(text: &str, concealed: &[Range<usize>]) -> Self {
        let canon = canonicalize_concealed(text, concealed.iter().cloned());
        if canon.is_empty() {
            return Self::identity(text.len());
        }
        let model_len = text.len();
        let mut spans = Vec::with_capacity(canon.len());
        let mut model_pos = 0usize;
        let mut disp_pos = 0usize;
        for r in canon {
            disp_pos += r.start - model_pos;
            spans.push(DisplaySpan { model: r.start..r.end, display: disp_pos..disp_pos });
            model_pos = r.end;
        }
        let display_len = disp_pos + (model_len - model_pos);
        Self { model_len, display_len, spans, preedit_span: None }
    }

    /// General constructor taking `(model_range, display_byte_len)` replacements.
    ///
    /// Expects non-overlapping ranges within `0..model_len`; sorts by `(start, end)` and
    /// merges adjacent zero-width (concealed) spans while keeping touching non-empty
    /// replacements distinct.
    pub fn from_replacements(model_len: usize, replacements: &[(Range<usize>, usize)]) -> Self {
        Self::build(model_len, replacements, None)
    }

    pub(crate) fn from_replacements_with_preedit(
        model_len: usize,
        replacements: &[(Range<usize>, usize)],
        preedit: Option<(Range<usize>, usize)>,
    ) -> Self {
        Self::build(model_len, replacements, preedit)
    }

    fn build(
        model_len: usize,
        replacements: &[(Range<usize>, usize)],
        preedit: Option<(Range<usize>, usize)>,
    ) -> Self {
        if replacements.is_empty() && preedit.is_none() {
            return Self::identity(model_len);
        }
        let mut sorted: Vec<(Range<usize>, usize, bool)> =
            Vec::with_capacity(replacements.len() + usize::from(preedit.is_some()));
        for (r, dlen) in replacements {
            let s = r.start.min(model_len);
            let e = r.end.min(model_len);
            if s > e || (s == e && *dlen == 0) {
                continue;
            }
            sorted.push((s..e, *dlen, false));
        }
        fn sort_key((r, d, p): &(Range<usize>, usize, bool)) -> (usize, usize, bool, bool) {
            (r.start, r.end, *p, *d > 0)
        }
        if !sorted.is_sorted_by_key(sort_key) {
            rune_core::sort::small_sort_unstable_by(&mut sorted, |a, b| sort_key(a) < sort_key(b));
        }
        if let Some((r, dlen)) = preedit {
            let s = r.start.min(model_len);
            let e = r.end.min(model_len);
            if s < e || dlen > 0 {
                let entry = (s..e, dlen, true);
                let entry_key = sort_key(&entry);
                let pos = sorted.partition_point(|item| sort_key(item) < entry_key);
                sorted.insert(pos, entry);
            }
        }
        if sorted.is_empty() {
            return Self::identity(model_len);
        }
        let mut spans: Vec<DisplaySpan> = Vec::with_capacity(sorted.len());
        let mut preedit_span = None;
        let mut model_pos = 0usize;
        let mut disp_pos = 0usize;
        for (r, dlen, is_pre) in sorted {
            let prev_is_pre =
                spans.len().checked_sub(1).is_some_and(|i| preedit_span == NonZeroUsize::new(i + 1));
            if !is_pre
                && dlen == 0
                && !prev_is_pre
                && let Some(prev) = spans.last_mut()
                && prev.is_concealed()
                && r.start <= prev.model.end
            {
                if r.end > prev.model.end {
                    prev.model.end = r.end;
                    model_pos = prev.model.end;
                }
                continue;
            }
            if r.start < model_pos {
                if r.end <= model_pos && dlen == 0 {
                    continue;
                }
                let trimmed_start = model_pos;
                let trimmed_end = r.end.max(trimmed_start);
                if trimmed_start == trimmed_end && dlen == 0 {
                    continue;
                }
                let d_start = disp_pos;
                let d_end = d_start + dlen;
                if is_pre {
                    preedit_span = NonZeroUsize::new(spans.len() + 1);
                }
                spans.push(DisplaySpan { model: trimmed_start..trimmed_end, display: d_start..d_end });
                model_pos = trimmed_end;
                disp_pos = d_end;
                continue;
            }
            disp_pos += r.start - model_pos;
            let d_start = disp_pos;
            let d_end = d_start + dlen;
            if is_pre {
                preedit_span = NonZeroUsize::new(spans.len() + 1);
            }
            spans.push(DisplaySpan { model: r.start..r.end, display: d_start..d_end });
            model_pos = r.end;
            disp_pos = d_end;
        }
        let display_len = disp_pos + (model_len - model_pos);
        Self { model_len, display_len, spans, preedit_span }
    }

    /// True when display offsets match model offsets 1-to-1.
    pub fn is_identity(&self) -> bool {
        self.spans.is_empty()
    }

    /// Total UTF-8 byte length of the model string.
    pub const fn model_len(&self) -> usize {
        self.model_len
    }

    /// Total UTF-8 byte length of the display string.
    pub const fn display_len(&self) -> usize {
        self.display_len
    }

    /// Ordered, disjoint transformed spans.
    pub fn spans(&self) -> &[DisplaySpan] {
        &self.spans
    }
}

/// Whether `ranges` already satisfies [`canonicalize_concealed`]'s postconditions for `text`:
/// non-empty, in bounds on UTF-8 char boundaries, strictly sorted, and separated (`prev.end < cur.start`).
pub(crate) fn is_canonical_concealed(text: &str, ranges: &[Range<usize>]) -> bool {
    let len = text.len();
    let mut prev_end = 0usize;
    for (i, r) in ranges.iter().enumerate() {
        if r.start >= r.end
            || r.end > len
            || !text.is_char_boundary(r.start)
            || !text.is_char_boundary(r.end)
            || (i > 0 && r.start <= prev_end)
        {
            return false;
        }
        prev_end = r.end;
    }
    true
}

/// Clamp `ranges` to UTF-8 char boundaries of `text`, drop empty/inverted ranges, sort, and
/// merge overlapping or touching ranges so no adjacent invisible gaps remain.
pub(crate) fn canonicalize_concealed(
    text: &str,
    ranges: impl IntoIterator<Item = Range<usize>>,
) -> Vec<Range<usize>> {
    let mut out: Vec<Range<usize>> = ranges
        .into_iter()
        .filter_map(|r| {
            let s = text.floor_char_boundary(r.start.min(text.len()));
            let e = text.floor_char_boundary(r.end.min(text.len()));
            (s < e).then_some(s..e)
        })
        .collect();
    if out.len() <= 1 || out.windows(2).all(|w| w[0].end < w[1].start) {
        return out;
    }
    if !out.is_sorted_by_key(|r| (r.start, r.end)) {
        rune_core::sort::small_sort_unstable_by(&mut out, |a, b| (a.start, a.end) < (b.start, b.end));
    }
    let mut merged: Vec<Range<usize>> = Vec::with_capacity(out.len());
    for r in out {
        if let Some(last) = merged.last_mut()
            && r.start <= last.end
        {
            last.end = last.end.max(r.end);
        } else {
            merged.push(r);
        }
    }
    merged
}

/// Whether `replacements` already satisfies [`canonicalize_replacements`]'s postconditions for `text`:
/// non-empty, in bounds on UTF-8 char boundaries, sorted, and non-overlapping (`prev.end <= cur.start`).
pub(crate) fn is_canonical_replacements(
    text: &str,
    replacements: &[(Range<usize>, String)],
) -> bool {
    let len = text.len();
    let mut prev_end = 0usize;
    for (i, (r, _)) in replacements.iter().enumerate() {
        if r.start >= r.end
            || r.end > len
            || !text.is_char_boundary(r.start)
            || !text.is_char_boundary(r.end)
            || (i > 0 && r.start < prev_end)
        {
            return false;
        }
        prev_end = r.end;
    }
    true
}

/// Clamp replacement `ranges` to UTF-8 char boundaries of `text`, drop empty/inverted ranges,
/// sort stably by `(start, end)`, and drop overlapping later entries while keeping touching
/// non-overlapping entries distinct.
pub(crate) fn canonicalize_replacements<S: Into<String>>(
    text: &str,
    replacements: impl IntoIterator<Item = (Range<usize>, S)>,
) -> Vec<(Range<usize>, String)> {
    let out: Vec<(Range<usize>, String)> = replacements
        .into_iter()
        .filter_map(|(r, rep)| {
            let s = text.floor_char_boundary(r.start.min(text.len()));
            let e = text.floor_char_boundary(r.end.min(text.len()));
            (s < e).then(|| (s..e, rep.into()))
        })
        .collect();
    sort_drop_overlaps(out)
}

/// Sorts non-empty replacement ranges stably by `(start, end)` and drops each entry overlapping the
/// last kept one, keeping touching non-overlapping entries distinct.
pub(super) fn sort_drop_overlaps<T>(mut out: Vec<(Range<usize>, T)>) -> Vec<(Range<usize>, T)> {
    if out.len() <= 1 {
        return out;
    }
    if !out.is_sorted_by_key(|(r, _)| (r.start, r.end)) {
        // Pair with original index so `(start, end)` stays stable on 64-bit offsets without
        // pulling in `driftsort`.
        let mut keyed: Vec<(usize, Range<usize>, T)> = out
            .into_iter()
            .enumerate()
            .map(|(i, (r, v))| (i, r, v))
            .collect();
        rune_core::sort::small_sort_unstable_by(&mut keyed, |a, b| {
            (a.1.start, a.1.end, a.0) < (b.1.start, b.1.end, b.0)
        });
        let mut kept_end = 0;
        let mut kept = Vec::with_capacity(keyed.len());
        for (_, r, v) in keyed {
            if r.start >= kept_end {
                kept_end = r.end;
                kept.push((r, v));
            }
        }
        return kept;
    }
    let mut kept_end = 0;
    out.retain(|(r, _)| {
        let keep = r.start >= kept_end;
        if keep {
            kept_end = r.end;
        }
        keep
    });
    out
}

#[cfg(test)]
mod preedit_cache_tests;
#[cfg(test)]
mod tests;
