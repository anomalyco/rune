//! Trusted, internally-proven structural and layout-impact metadata for [`Span`] collections
//! ([`SpanProof`], [`CertifiedSpans`], and [`SpanProofStats`]).
//!
//! Proof bits are established only by inspecting every [`Span`] as it is pushed or verified, never
//! by an unchecked caller promise, and clear automatically whenever spans are mutated, merged,
//! tab-remapped, or range-edited.

use std::cell::Cell;
use std::ops::{Deref, Range};

use super::{ColorSpan, Span};

/// Per-thread counters separating highlight-to-span conversion, producer classification,
/// layout-span scanning, and layout-span cloning from glyph shaping.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SpanProofStats {
    /// Spans converted from syntax highlights at the producer.
    pub converted: u64,
    /// Spans inspected while establishing or updating a [`SpanProof`].
    pub classified: u64,
    /// Spans scanned during shape-key hashing or paragraph layout-span resolution.
    pub scanned: u64,
    /// Qualifying layout-affecting spans cloned into paragraph layout-span buffers.
    pub allocated: u64,
}

#[derive(Clone, Copy, Default)]
struct Counters {
    converted: u64,
    classified: u64,
    scanned: u64,
    allocated: u64,
}

rune_core::tls::thread_local! {
    static STATS: Cell<Counters> = const { Cell::new(Counters {
        converted: 0,
        classified: 0,
        scanned: 0,
        allocated: 0,
    }) };
}

/// Current per-thread [`SpanProofStats`] snapshot without resetting counters.
#[inline]
pub fn span_proof_stats() -> SpanProofStats {
    STATS.with(|cell| {
        let c = cell.get();
        SpanProofStats {
            converted: c.converted,
            classified: c.classified,
            scanned: c.scanned,
            allocated: c.allocated,
        }
    })
}

/// Resets per-thread [`SpanProofStats`] to zero, returning the snapshot prior to reset.
#[inline]
pub fn reset_span_proof_stats() -> SpanProofStats {
    STATS.with(|cell| {
        let c = cell.replace(Counters::default());
        SpanProofStats {
            converted: c.converted,
            classified: c.classified,
            scanned: c.scanned,
            allocated: c.allocated,
        }
    })
}

/// Records `count` highlight-to-span conversions at a syntax producer.
#[doc(hidden)]
#[inline]
pub fn record_spans_converted(count: usize) {
    if count == 0 {
        return;
    }
    STATS.with(|cell| {
        let mut c = cell.get();
        c.converted = c.converted.saturating_add(count as u64);
        cell.set(c);
    });
}

#[inline]
#[doc(hidden)]
pub fn record_spans_classified(count: usize) {
    if count == 0 {
        return;
    }
    STATS.with(|cell| {
        let mut c = cell.get();
        c.classified = c.classified.saturating_add(count as u64);
        cell.set(c);
    });
}

#[inline]
#[doc(hidden)]
pub fn record_spans_scanned(count: usize) {
    if count == 0 {
        return;
    }
    STATS.with(|cell| {
        let mut c = cell.get();
        c.scanned = c.scanned.saturating_add(count as u64);
        cell.set(c);
    });
}

#[inline]
#[doc(hidden)]
pub fn record_layout_spans_allocated(count: usize) {
    if count == 0 {
        return;
    }
    STATS.with(|cell| {
        let mut c = cell.get();
        c.allocated = c.allocated.saturating_add(count as u64);
        cell.set(c);
    });
}

/// Trusted, internally-proven metadata for a [`Span`] slice (`size_of::<SpanProof>() == 1`).
///
/// Bits can only be set by inspecting every [`Span`] during construction or verification, and
/// clear automatically on unverified mutation, merging, tab-stop remapping, or range edits.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct SpanProof(u8);

const _: () = assert!(std::mem::size_of::<SpanProof>() == 1);

impl SpanProof {
    const PAINT_ONLY: u8 = 1 << 0;
    const SORTED_DISJOINT: u8 = 1 << 1;

    /// No structural or layout-impact property is certified.
    pub const UNCERTIFIED: Self = Self(0);

    /// Proof for an empty `&[]` slice (vacuously paint-only and sorted/disjoint).
    pub const EMPTY: Self = Self(Self::PAINT_ONLY | Self::SORTED_DISJOINT);

    #[inline]
    #[doc(hidden)]
    pub const fn from_resolved(paint_only: bool, sorted_disjoint: bool) -> Self {
        let mut bits = 0u8;
        if paint_only {
            bits |= Self::PAINT_ONLY;
        }
        if sorted_disjoint {
            bits |= Self::SORTED_DISJOINT;
        }
        Self(bits)
    }

    /// Whether every span in the proven slice changes glyph ink only (`!Span::affects_layout`).
    #[inline]
    pub const fn is_paint_only(self) -> bool {
        self.0 & Self::PAINT_ONLY != 0
    }

    /// Whether every span in the proven slice has `start < end` and `prev.end <= next.start`.
    #[inline]
    pub const fn is_sorted_disjoint(self) -> bool {
        self.0 & Self::SORTED_DISJOINT != 0
    }

    /// Whether the slice is proven both paint-only and strictly sorted without overlap.
    #[inline]
    pub const fn is_paint_only_and_disjoint(self) -> bool {
        self.0 == (Self::PAINT_ONLY | Self::SORTED_DISJOINT)
    }

    /// Inspects every [`Span`] in `spans` in one linear pass and returns its proven [`SpanProof`].
    pub fn verify(spans: &[Span]) -> Self {
        verify_with_end(spans).0
    }

    /// Inspects [`ColorSpan`] ranges in one linear pass and returns their proven [`SpanProof`].
    ///
    /// Every [`ColorSpan`] is paint-only by construction, so `is_paint_only()` is always `true`;
    /// `is_sorted_disjoint()` holds iff every span has `start < end` and `prev.end <= next.start`.
    pub fn verify_color_spans(spans: &[ColorSpan]) -> Self {
        record_spans_classified(spans.len());
        let mut sorted_disjoint = true;
        let mut last_end = 0u32;
        for s in spans {
            if s.start >= s.end || s.start < last_end {
                sorted_disjoint = false;
                break;
            }
            last_end = s.end;
        }
        Self::from_resolved(true, sorted_disjoint)
    }

    #[inline]
    fn clear_paint_only(&mut self) {
        self.0 &= !Self::PAINT_ONLY;
    }

    #[inline]
    fn clear_sorted_disjoint(&mut self) {
        self.0 &= !Self::SORTED_DISJOINT;
    }
}

fn verify_with_end(spans: &[Span]) -> (SpanProof, u32) {
    record_spans_classified(spans.len());
    let mut paint_only = true;
    let mut sorted_disjoint = true;
    let mut last_end = 0u32;
    for s in spans {
        if s.affects_layout() {
            paint_only = false;
        }
        if s.start >= s.end || s.start < last_end {
            sorted_disjoint = false;
        }
        last_end = last_end.max(s.end);
    }
    (
        SpanProof::from_resolved(paint_only, sorted_disjoint),
        last_end,
    )
}

/// Checks in one pass whether `spans` is strictly non-empty, sorted, and non-overlapping.
#[doc(hidden)]
pub fn is_slice_sorted_disjoint(spans: &[Span]) -> bool {
    record_spans_scanned(spans.len());
    let mut last_end = 0u32;
    for s in spans {
        if s.start >= s.end || s.start < last_end {
            return false;
        }
        last_end = s.end;
    }
    true
}

/// Resolves `(layout_spans, layout_disjoint, disjoint_spans)` for `spans` given `proof`.
///
/// - When `proof.is_paint_only_and_disjoint()`, returns `(Vec::new(), true, true)` in `O(1)` with
///   zero scans and zero heap allocations.
/// - When `proof.is_paint_only()`, skips layout-span filtering/allocation and checks only
///   `disjoint_spans`.
/// - When `proof.is_sorted_disjoint()`, skips both disjointness re-scans and collects only
///   qualifying layout-affecting spans.
/// - When `proof` is uncertified, fuses layout-span extraction and both disjointness checks into a
///   single linear scan.
#[doc(hidden)]
pub fn resolve_layout_spans(spans: &[Span], proof: SpanProof) -> (Vec<Span>, bool, bool) {
    if spans.is_empty() || proof.is_paint_only_and_disjoint() {
        return (Vec::new(), true, true);
    }
    if proof.is_paint_only() {
        return (Vec::new(), true, is_slice_sorted_disjoint(spans));
    }
    if proof.is_sorted_disjoint() {
        record_spans_scanned(spans.len());
        let layout_spans: Vec<Span> = super::layout_spans(spans).cloned().collect();
        record_layout_spans_allocated(layout_spans.len());
        return (layout_spans, true, true);
    }
    record_spans_scanned(spans.len());
    let mut layout_spans = Vec::new();
    let mut disjoint_spans = true;
    let mut layout_disjoint = true;
    let mut last_end = 0u32;
    let mut last_layout_end = 0u32;
    for s in spans {
        if s.start >= s.end || s.start < last_end {
            disjoint_spans = false;
        }
        last_end = last_end.max(s.end);
        if s.start < s.end && s.affects_layout() {
            if s.start < last_layout_end {
                layout_disjoint = false;
            }
            last_layout_end = last_layout_end.max(s.end);
            layout_spans.push(s.clone());
        }
    }
    record_layout_spans_allocated(layout_spans.len());
    (layout_spans, layout_disjoint, disjoint_spans)
}

/// A [`Span`] collection carrying a trusted, internally-proven [`SpanProof`].
///
/// Every span pushed or converted is inspected as it enters the collection. Read-only borrows
/// preserve the proof, while any mutable slice/element access, merge, tab-offset remapping, or
/// byte-range edit immediately invalidates the proof to [`SpanProof::UNCERTIFIED`].
#[derive(Clone, Debug)]
pub struct CertifiedSpans {
    spans: Vec<Span>,
    last_end: u32,
    proof: SpanProof,
}

impl Default for CertifiedSpans {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl PartialEq for CertifiedSpans {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.proof == other.proof && self.spans == other.spans
    }
}

impl CertifiedSpans {
    /// An empty collection proven `paint_only && sorted_disjoint`.
    #[inline]
    pub const fn new() -> Self {
        Self {
            spans: Vec::new(),
            last_end: 0,
            proof: SpanProof::EMPTY,
        }
    }

    /// An empty collection pre-allocated for `capacity` spans, proven `paint_only && sorted_disjoint`.
    #[inline]
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            spans: Vec::with_capacity(capacity),
            last_end: 0,
            proof: SpanProof::EMPTY,
        }
    }

    /// Wraps `spans`, inspecting every element once to establish its [`SpanProof`].
    pub fn from_spans(spans: Vec<Span>) -> Self {
        let (proof, last_end) = verify_with_end(&spans);
        Self {
            spans,
            last_end,
            proof,
        }
    }

    /// Trusted proof currently established for [`Self::as_slice`].
    #[inline]
    pub const fn proof(&self) -> SpanProof {
        self.proof
    }

    /// Whether [`Self::proof`] certifies that no span affects layout.
    #[inline]
    pub const fn is_paint_only(&self) -> bool {
        self.proof.is_paint_only()
    }

    /// Whether [`Self::proof`] certifies strictly non-empty, sorted, non-overlapping ranges.
    #[inline]
    pub const fn is_sorted_disjoint(&self) -> bool {
        self.proof.is_sorted_disjoint()
    }

    /// Whether [`Self::proof`] certifies both `paint_only` and `sorted_disjoint`.
    #[inline]
    pub const fn is_paint_only_and_disjoint(&self) -> bool {
        self.proof.is_paint_only_and_disjoint()
    }

    #[inline]
    pub fn as_slice(&self) -> &[Span] {
        &self.spans
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.spans.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.spans.is_empty()
    }

    #[inline]
    pub fn capacity(&self) -> usize {
        self.spans.capacity()
    }

    /// Appends `span`, inspecting its range and layout-affecting fields before updating proof bits.
    #[inline]
    pub fn push(&mut self, span: Span) {
        record_spans_classified(1);
        if span.affects_layout() {
            self.proof.clear_paint_only();
        }
        if span.start >= span.end || span.start < self.last_end {
            self.proof.clear_sorted_disjoint();
        }
        self.last_end = self.last_end.max(span.end);
        self.spans.push(span);
    }

    /// Splices `range` with `replacement` in place, shifts downstream spans by `delta`, and
    /// refreshes `self.proof` / `self.last_end` without reallocating when capacity suffices.
    #[doc(hidden)]
    pub fn splice_in_place(&mut self, range: std::ops::Range<usize>, replacement: Vec<Span>, delta: isize) {
        let tail_start = range.start + replacement.len();
        self.spans.splice(range, replacement);
        if delta != 0 {
            let mut write = tail_start;
            for read in tail_start..self.spans.len() {
                let st = self.spans[read].start as isize + delta;
                let en = self.spans[read].end as isize + delta;
                if let (Ok(s), Ok(e)) = (u32::try_from(st), u32::try_from(en))
                    && s < e
                {
                    if write != read {
                        self.spans[write] = self.spans[read].clone();
                    }
                    self.spans[write].start = s;
                    self.spans[write].end = e;
                    write += 1;
                }
            }
            self.spans.truncate(write);
        }
        let (proof, last_end) = verify_with_end(&self.spans);
        self.proof = proof;
        self.last_end = last_end;
    }

    /// Clears all spans and restores the empty `paint_only && sorted_disjoint` proof.
    #[inline]
    pub fn clear(&mut self) {
        self.spans.clear();
        self.last_end = 0;
        self.proof = SpanProof::EMPTY;
    }

    /// Truncates the collection to its first `len` spans, preserving valid prefix proof bits.
    pub fn truncate(&mut self, len: usize) {
        if len == 0 {
            self.clear();
            return;
        }
        if len < self.spans.len() {
            self.spans.truncate(len);
            if self.proof.is_sorted_disjoint() {
                self.last_end = self.spans.last().map_or(0, |s| s.end);
            }
        }
    }

    /// Shrinks excess backing capacity down to at least `min_capacity` without altering proof bits.
    #[inline]
    pub fn shrink_to(&mut self, min_capacity: usize) {
        self.spans.shrink_to(min_capacity);
    }

    /// Shrinks backing capacity to fit [`Self::len`] without altering proof bits.
    #[inline]
    pub fn shrink_to_fit(&mut self) {
        self.spans.shrink_to_fit();
    }

    /// Explicitly clears all certified proof bits to [`SpanProof::UNCERTIFIED`].
    #[inline]
    pub fn invalidate_proof(&mut self) {
        self.proof = SpanProof::UNCERTIFIED;
    }

    /// Re-verifies every span in place and returns the freshly proven [`SpanProof`].
    pub fn recertify(&mut self) -> SpanProof {
        let (proof, last_end) = verify_with_end(&self.spans);
        self.proof = proof;
        self.last_end = last_end;
        proof
    }

    /// Borrows the underlying slice mutably, immediately invalidating [`Self::proof`].
    #[inline]
    pub fn as_mut_slice(&mut self) -> &mut [Span] {
        self.proof = SpanProof::UNCERTIFIED;
        &mut self.spans
    }

    /// Borrows element `index` mutably, immediately invalidating [`Self::proof`].
    #[inline]
    pub fn get_mut(&mut self, index: usize) -> Option<&mut Span> {
        self.proof = SpanProof::UNCERTIFIED;
        self.spans.get_mut(index)
    }

    /// Borrows the underlying `Vec<Span>` mutably, immediately invalidating [`Self::proof`].
    #[inline]
    pub fn vec_mut(&mut self) -> &mut Vec<Span> {
        self.proof = SpanProof::UNCERTIFIED;
        &mut self.spans
    }

    /// Merges `extra` spans with later-wins overlap flattening, invalidating the prior proof.
    pub fn merge(&mut self, extra: impl IntoIterator<Item = Span>) {
        self.proof = SpanProof::UNCERTIFIED;
        self.spans.extend(extra);
        self.spans = super::flatten_spans(&self.spans);
    }

    /// Remaps every span's `(start, end)` byte offsets (for example across expanded tab stops),
    /// invalidating [`Self::proof`].
    pub fn remap_ranges(&mut self, mut map: impl FnMut(u32, u32) -> (u32, u32)) {
        self.proof = SpanProof::UNCERTIFIED;
        for sp in &mut self.spans {
            (sp.start, sp.end) = map(sp.start, sp.end);
        }
    }

    /// Rebases span byte offsets across a byte-range replacement of `old_range` with `new_len`
    /// replacement bytes, dropping collapsed spans and invalidating [`Self::proof`].
    pub fn replace_byte_range(&mut self, old_range: Range<u32>, new_len: u32) {
        self.proof = SpanProof::UNCERTIFIED;
        let old_start = old_range.start;
        let old_end = old_range.end.max(old_start);
        let new_end = old_start.saturating_add(new_len);
        self.spans.retain_mut(|sp| {
            if sp.start >= sp.end {
                return false;
            }
            if sp.end <= old_start {
                return true;
            }
            if sp.start >= old_end {
                sp.start = new_end.saturating_add(sp.start - old_end);
                sp.end = new_end.saturating_add(sp.end - old_end);
                return sp.start < sp.end;
            }
            if sp.start < old_start && sp.end > old_end {
                sp.end = new_end.saturating_add(sp.end - old_end);
                return sp.start < sp.end;
            }
            if sp.start < old_start {
                sp.end = old_start;
                return sp.start < sp.end;
            }
            if sp.end > old_end {
                sp.start = new_end;
                sp.end = new_end.saturating_add(sp.end - old_end);
                return sp.start < sp.end;
            }
            false
        });
    }

    /// Consumes the collection into an uncertified `Vec<Span>`.
    #[inline]
    pub fn into_vec(self) -> Vec<Span> {
        self.spans
    }
}

impl Deref for CertifiedSpans {
    type Target = [Span];

    #[inline]
    fn deref(&self) -> &[Span] {
        &self.spans
    }
}

impl From<Vec<Span>> for CertifiedSpans {
    #[inline]
    fn from(spans: Vec<Span>) -> Self {
        Self::from_spans(spans)
    }
}

impl From<CertifiedSpans> for Vec<Span> {
    #[inline]
    fn from(certified: CertifiedSpans) -> Self {
        certified.into_vec()
    }
}

impl Extend<Span> for CertifiedSpans {
    fn extend<T: IntoIterator<Item = Span>>(&mut self, iter: T) {
        for span in iter {
            self.push(span);
        }
    }
}

impl FromIterator<Span> for CertifiedSpans {
    fn from_iter<T: IntoIterator<Item = Span>>(iter: T) -> Self {
        let iter = iter.into_iter();
        let (lower, _) = iter.size_hint();
        let mut out = Self::with_capacity(lower);
        out.extend(iter);
        out
    }
}
