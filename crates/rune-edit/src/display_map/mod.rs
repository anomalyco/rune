//! Bidirectional byte-offset mapping between a [`TextEdit`] model string and its laid-out
//! display string, supporting concealed byte ranges (zero display width), arbitrary replacement
//! text spans, and IME preedits.

mod edit;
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
        if let Some((r, dlen)) = preedit {
            let s = r.start.min(model_len);
            let e = r.end.min(model_len);
            if s < e || dlen > 0 {
                sorted.push((s..e, dlen, true));
            }
        }
        if sorted.is_empty() {
            return Self::identity(model_len);
        }
        sorted.sort_unstable_by_key(|(r, dlen, is_pre)| (r.start, r.end, *is_pre, *dlen > 0));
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

    /// Map a model byte offset to its display byte offset.
    ///
    /// Bytes inside a concealed or replacement span map to its leading display edge. At a
    /// zero-width insertion (such as an IME preedit), returns the offset before the inserted
    /// bytes.
    pub fn model_to_display(&self, model_byte: usize) -> usize {
        self.model_to_display_inner(model_byte, false)
    }

    /// Map a model byte offset to its display byte offset, biasing past any zero-width model
    /// insertion (or to the end of a non-empty replacement span when strictly inside it).
    pub fn model_to_display_end(&self, model_byte: usize) -> usize {
        self.model_to_display_inner(model_byte, true)
    }

    fn model_to_display_inner(&self, model_byte: usize, end: bool) -> usize {
        let m = model_byte.min(self.model_len);
        if self.spans.is_empty() {
            return m;
        }
        let idx = if end {
            self.spans.partition_point(|s| s.model.end <= m)
        } else {
            self.spans.partition_point(|s| s.model.end < m || (s.model.end == m && s.model.start < m))
        };
        if let Some(span) = self.spans.get(idx) {
            if m > span.model.start && m < span.model.end {
                return if end { span.display.end } else { span.display.start };
            }
            if m == span.model.start && span.model.start == span.model.end {
                return if end { span.display.end } else { span.display.start };
            }
        }
        match idx.checked_sub(1).map(|k| &self.spans[k]) {
            Some(prev) => prev.display.end + (m - prev.model.end),
            None => m,
        }
    }

    /// Map a display byte offset to its canonical outer-trailing model byte offset.
    ///
    /// At a collapsed concealed boundary, this lands on the trailing outer edge (after the
    /// hidden bytes). Inside a non-empty replacement span, lands on `span.model.end`.
    pub fn display_to_model(&self, display_byte: usize) -> usize {
        self.display_to_model_inner(display_byte, false)
    }

    /// Map a display byte offset to its outer-leading model byte offset (before any zero-width
    /// concealed span at `display_byte`, or `span.model.start` inside a replacement span).
    pub fn display_to_model_start(&self, display_byte: usize) -> usize {
        self.display_to_model_inner(display_byte, true)
    }

    /// Map a display byte offset to the nearer model edge when strictly inside a non-empty
    /// replacement span, and to [`display_to_model`](Self::display_to_model) otherwise.
    pub fn display_to_model_nearest(&self, display_byte: usize) -> usize {
        let d = display_byte.min(self.display_len);
        if self.spans.is_empty() {
            return d;
        }
        let idx = self.spans.partition_point(|s| s.display.end <= d);
        if let Some(span) = self.spans.get(idx)
            && d > span.display.start
            && d < span.display.end
        {
            return if d - span.display.start < span.display.end - d {
                span.model.start
            } else {
                span.model.end
            };
        }
        self.display_to_model_inner(d, false)
    }

    /// Map a display byte offset while stepping `forward` (true) or backward (false): when
    /// strictly inside a non-empty replacement span, snaps to `model.end` when stepping forward
    /// and `model.start` when stepping backward so caret stepping crosses replacements
    /// atomically without getting stuck.
    pub(crate) fn display_to_model_stepping(&self, display_byte: usize, forward: bool) -> usize {
        let d = display_byte.min(self.display_len);
        if self.spans.is_empty() {
            return d;
        }
        let idx = self.spans.partition_point(|s| s.display.end <= d);
        if let Some(span) = self.spans.get(idx)
            && d > span.display.start
            && d < span.display.end
        {
            return if forward { span.model.end } else { span.model.start };
        }
        self.display_to_model_inner(d, false)
    }

    /// Model byte range of the non-empty replacement span whose display bytes contain
    /// `display_byte` (`display.start <= d < display.end`), excluding any active IME preedit.
    pub fn replacement_at_display(&self, display_byte: usize) -> Option<Range<usize>> {
        if self.spans.is_empty() || display_byte >= self.display_len {
            return None;
        }
        let idx = self.spans.partition_point(|s| s.display.end <= display_byte);
        let span = self.spans.get(idx)?;
        if self.preedit_span != NonZeroUsize::new(idx + 1)
            && span.is_replacement()
            && span.display.start <= display_byte
            && display_byte < span.display.end
        {
            Some(span.model.clone())
        } else {
            None
        }
    }

    fn display_to_model_inner(&self, display_byte: usize, start: bool) -> usize {
        let d = display_byte.min(self.display_len);
        if self.spans.is_empty() {
            return d;
        }
        let idx = if start {
            self.spans.partition_point(|s| s.display.end < d || (s.display.end == d && s.display.start < d))
        } else {
            self.spans.partition_point(|s| s.display.end <= d)
        };
        if let Some(span) = self.spans.get(idx) {
            if d > span.display.start && d < span.display.end {
                return if start { span.model.start } else { span.model.end };
            }
            if d == span.display.start && span.display.start == span.display.end {
                return if start { span.model.start } else { span.model.end };
            }
        }
        match idx.checked_sub(1).map(|k| &self.spans[k]) {
            Some(prev) => prev.model.end + (d - prev.display.end),
            None => d,
        }
    }

    /// Map a model byte range `start..end` onto visible display byte ranges, including any
    /// overlapped replacement span's display bytes, excluding concealed and preedit-replaced
    /// bytes, and merging contiguous display segments.
    pub fn map_range(&self, start: usize, end: usize) -> Vec<(u32, u32)> {
        let mut out = Vec::new();
        self.for_each_mapped_range(start, end, |ds, de| out.push((ds, de)));
        out
    }

    /// Like [`map_range`](Self::map_range), emitting each merged `(display_start, display_end)`
    /// segment to `emit` without allocating a temporary `Vec`.
    pub(crate) fn for_each_mapped_range(
        &self,
        start: usize,
        end: usize,
        mut emit: impl FnMut(u32, u32),
    ) {
        let s = start.min(self.model_len);
        let e = end.min(self.model_len);
        if s >= e {
            return;
        }
        if self.spans.is_empty() {
            emit(s as u32, e as u32);
            return;
        }
        let mut pending: Option<(u32, u32)> = None;
        let mut cur = s;
        let first = self.spans.partition_point(|sp| {
            sp.model.end <= s && !(sp.model.start == sp.model.end && sp.model.start == s)
        });
        for (offset, sp) in self.spans[first..].iter().enumerate() {
            let idx = first + offset;
            if sp.model.start >= e {
                break;
            }
            if sp.model.start > cur {
                let seg_end = sp.model.start.min(e);
                let ds = self.model_to_display_end(cur) as u32;
                let de = ds + (seg_end - cur) as u32;
                push_segment(&mut pending, ds, de, &mut emit);
            }
            if sp.is_replacement()
                && self.preedit_span != NonZeroUsize::new(idx + 1)
                && sp.model.start < e
                && sp.model.end > s
            {
                push_segment(
                    &mut pending,
                    sp.display.start as u32,
                    sp.display.end as u32,
                    &mut emit,
                );
            }
            if sp.model.end > cur {
                cur = sp.model.end.min(e);
            }
            if cur >= e {
                break;
            }
        }
        if cur < e {
            let ds = self.model_to_display_end(cur) as u32;
            let de = ds + (e - cur) as u32;
            push_segment(&mut pending, ds, de, &mut emit);
        }
        if let Some((ps, pe)) = pending {
            emit(ps, pe);
        }
    }
}

fn push_segment(
    pending: &mut Option<(u32, u32)>,
    ds: u32,
    de: u32,
    emit: &mut impl FnMut(u32, u32),
) {
    if ds >= de {
        return;
    }
    match *pending {
        Some((ps, pe)) if pe == ds => *pending = Some((ps, de)),
        Some((ps, pe)) => {
            emit(ps, pe);
            *pending = Some((ds, de));
        }
        None => *pending = Some((ds, de)),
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
    if out.len() <= 1 {
        return out;
    }
    out.sort_unstable_by_key(|r| (r.start, r.end));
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

/// Sorts non-empty replacement ranges stably by `(start, end)` and drops, in place, each entry
/// overlapping the last kept one, keeping touching non-overlapping entries distinct.
fn sort_drop_overlaps(mut out: Vec<(Range<usize>, String)>) -> Vec<(Range<usize>, String)> {
    if out.len() <= 1 {
        return out;
    }
    out.sort_by_key(|(r, _)| (r.start, r.end));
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
