//! Zero-copy span-slice storage ([`SharedSpans`]) for `TextSpec::spans`.
//!
//! Matches `Vec<Span>`'s stack size (`24` bytes on 64-bit, `12` bytes on 32-bit/`wasm32`),
//! keeping `TextSpec` at its locked 112-byte size while:
//! - embedding a 1-byte [`SpanProof`] inside the enum's existing tag padding so certified
//!   streaming spans never drop their proof across view builds, and
//! - storing compact 24-byte paint-only [`ColorSpan`] slices (`-73.9%` vs 92-byte [`Span`])
//!   zero-copy without allocating `TextCold`.

use std::borrow::Cow;
use std::fmt;
use std::ops::{Deref, DerefMut};
use std::rc::Rc;

use crate::text::{CertifiedSpans, ColorSpan, Span, SpanProof};

/// Internally-sealed [`SpanProof`] wrapper preventing construction of forged certified
/// [`SharedSpans`] variants from arbitrary [`SpanProof`] values.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
// 2 bytes (SpanProof + no_transparent_underline) packed into SharedSpans' tag padding.
pub struct SealedSpanProof(SpanProof, bool);

/// Internally-sealed `Rc<Vec<ColorSpan>>` paired with [`SealedSpanProof`]; private fields
/// prevent downstream braced-pattern destructuring from mutating the `Vec`.
#[doc(hidden)]
#[derive(Clone, Debug)]
pub struct SealedColorSpans { spans: Rc<Vec<ColorSpan>>, proof: SealedSpanProof }

/// Compact span storage for `TextSpec::spans`.
pub enum SharedSpans {
    /// No styled spans (zero heap allocation).
    Empty,
    /// Shared, reference-counted span slice (O(1) clone).
    Shared(Rc<[Span]>),
    /// Exact-fit uniquely owned span slice.
    Owned(Box<[Span]>),
    /// Shared, reference-counted span slice carrying an internally-proven [`SpanProof`].
    #[doc(hidden)]
    #[non_exhaustive]
    SharedCertified(Rc<[Span]>, SealedSpanProof),
    /// Exact-fit uniquely owned span slice carrying an internally-proven [`SpanProof`].
    #[doc(hidden)]
    #[non_exhaustive]
    OwnedCertified(Box<[Span]>, SealedSpanProof),
    /// Shared, reference-counted 24-byte paint-only [`ColorSpan`] slice (`-73.9%` vs `Span`).
    #[doc(hidden)]
    #[non_exhaustive]
    ColorShared(Rc<[ColorSpan]>, SealedSpanProof),
    /// Shared, reference-counted 24-byte paint-only [`ColorSpan`] vector (`-73.9%` vs `Span`)
    /// supporting zero-clone in-place append and splice when uniquely owned.
    #[doc(hidden)]
    ColorSharedVec(SealedColorSpans),
    /// Shared, reference-counted [`CertifiedSpans`] supporting zero-clone in-place splicing when unique.
    #[doc(hidden)]
    #[non_exhaustive]
    SharedCertifiedVec(Rc<CertifiedSpans>, SealedSpanProof),
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<SharedSpans>() == 24);
#[cfg(target_pointer_width = "32")]
const _: () = assert!(std::mem::size_of::<SharedSpans>() == 12);

#[inline]
fn color_eq_spans(colors: &[ColorSpan], spans: &[Span]) -> bool {
    colors.len() == spans.len()
        && colors.iter().zip(spans).all(|(c, s)| *s == c.to_span())
}

impl SharedSpans {
    /// Empty zero-allocation span list.
    pub const EMPTY: Self = Self::Empty;

    /// Wraps a shared `Rc<[Span]>` zero-copy (`Empty` when empty).
    #[inline]
    pub fn from_shared(spans: Rc<[Span]>) -> Self {
        if spans.is_empty() { Self::Empty } else { Self::Shared(spans) }
    }

    /// Stores an owned `Vec<Span>` as an exact-fit boxed slice (`Empty` when empty).
    #[inline]
    pub fn from_vec(spans: Vec<Span>) -> Self {
        if spans.is_empty() { Self::Empty } else { Self::Owned(spans.into_boxed_slice()) }
    }

    /// Stores a [`CertifiedSpans`] collection while preserving its internally-proven [`SpanProof`]
    /// in O(1) with zero extra scans (`Empty` when empty).
    #[inline]
    pub fn from_certified(spans: CertifiedSpans) -> Self {
        let proof = spans.proof();
        let vec = spans.into_vec();
        if vec.is_empty() {
            Self::Empty
        } else if proof == SpanProof::UNCERTIFIED {
            Self::Owned(vec.into_boxed_slice())
        } else {
            Self::owned_certified(vec, proof)
        }
    }

    /// Stores a [`CertifiedSpans`] collection as a shared `Rc<[Span]>` while preserving its
    /// internally-proven [`SpanProof`] (`Empty` when empty).
    #[inline]
    pub fn from_certified_shared(spans: CertifiedSpans) -> Self {
        let proof = spans.proof();
        let vec = spans.into_vec();
        if vec.is_empty() {
            Self::Empty
        } else {
            let rc: Rc<[Span]> = vec.into();
            if proof == SpanProof::UNCERTIFIED {
                Self::Shared(rc)
            } else {
                Self::shared_certified(rc, proof)
            }
        }
    }

    /// Wraps a shared 24-byte paint-only `Rc<[ColorSpan]>` zero-copy when already non-empty,
    /// sorted, and disjoint (`Empty` when empty). Overlapping, unsorted, or empty entries are
    /// flattened once on construction (later span wins, matching [`crate::rich`]) so downstream
    /// lookups stay O(log N) and paint matches full [`Span`]s identically.
    #[inline]
    pub fn from_color_shared(spans: Rc<[ColorSpan]>) -> Self {
        if spans.is_empty() {
            return Self::Empty;
        }
        let proof = SpanProof::verify_color_spans(&spans);
        if proof.is_sorted_disjoint() {
            Self::ColorShared(spans, SealedSpanProof::new(proof, true))
        } else {
            let flat = crate::text::flatten_color_spans(&spans);
            if flat.is_empty() {
                Self::Empty
            } else {
                Self::ColorShared(flat.into(), SealedSpanProof::new(SpanProof::EMPTY, true))
            }
        }
    }

    /// Total number of spans stored (counts both full [`Span`]s and compact [`ColorSpan`]s).
    #[inline]
    pub fn len(&self) -> usize {
        match self {
            Self::Empty => 0,
            Self::Shared(rc) | Self::SharedCertified(rc, _) => rc.len(),
            Self::Owned(b) | Self::OwnedCertified(b, _) => b.len(),
            Self::ColorShared(rc, _) => rc.len(),
            Self::ColorSharedVec(s) => s.spans.len(),
            Self::SharedCertifiedVec(rc, _) => rc.len(),
        }
    }

    /// Whether zero spans of any kind (full [`Span`] or compact [`ColorSpan`]) are stored.
    #[inline]
    pub fn is_empty(&self) -> bool {
        matches!(self, Self::Empty)
    }

    /// Visits `(start, end, color)` for every stored span in order, covering both full [`Span`]s
    /// and compact [`ColorSpan`]s without allocating.
    #[inline]
    pub fn for_each_color_range(&self, mut f: impl FnMut(u32, u32, Option<crate::Color>)) {
        match self.as_color_spans() {
            Some(rc) => {
                for &s in rc {
                    f(s.start, s.end, Some(s.color));
                }
            }
            None => {
                for s in self.as_slice() {
                    f(s.start, s.end, s.color);
                }
            }
        }
    }

    /// Iterates over every stored span in order as [`Cow<'_, Span>`], borrowing full [`Span`]s
    /// directly and expanding compact [`ColorSpan`]s on the fly.
    #[inline]
    pub fn iter_spans(&self) -> impl Iterator<Item = Cow<'_, Span>> + '_ {
        let (full, colors) = match self.as_color_spans() {
            Some(rc) => (&[][..], rc),
            None => (self.as_slice(), &[][..]),
        };
        full.iter()
            .map(Cow::Borrowed)
            .chain(colors.iter().copied().map(|c| Cow::Owned(c.to_span())))
    }

    /// Clones into an owned `Vec<Span>`, expanding compact [`ColorSpan`]s when needed.
    #[inline]
    #[doc(hidden)] pub fn to_spans_vec(&self) -> Vec<Span> {
        match self.as_color_spans() {
            Some(rc) => rc.iter().copied().map(ColorSpan::to_span).collect(),
            None => self.as_slice().to_vec(),
        }
    }

    /// Clips all spans to UTF-8 byte range `a..b` and shifts offsets by `-a`, preserving compact
    /// [`ColorSpan`] storage and any certified sorted-disjoint [`SpanProof`].
    #[doc(hidden)] pub fn clip_range(&self, a: u32, b: u32) -> Self {
        if a >= b { return Self::Empty; }
        if let Some(rc) = self.as_color_spans() {
            if a == 0 && !rc.is_empty() && rc.iter().all(|s| s.start < s.end && s.end <= b) {
                return self.clone();
            }
            let first = rc.partition_point(|s| s.end <= a);
            let mut out: Vec<ColorSpan> = Vec::new();
            for &s in &rc[first..] {
                if s.start >= b { break; }
                let (start, end) = (s.start.max(a), s.end.min(b));
                if start < end { out.push(ColorSpan::new(start - a, end - a, s.color)); }
            }
            return Self::from_color_shared(out.into());
        }
        match self {
            Self::Empty => Self::Empty,
            _ if self.proof().is_sorted_disjoint() => {
                let spans = self.as_slice();
                if a == 0 && spans.last().is_some_and(|s| s.end <= b) { return self.clone(); }
                let first = spans.partition_point(|s| s.end <= a);
                let mut out = Vec::new();
                for s in &spans[first..] {
                    if s.start >= b { break; }
                    let (start, end) = (s.start.max(a), s.end.min(b));
                    if start < end { out.push(Span { start: start - a, end: end - a, ..s.clone() }); }
                }
                if out.is_empty() { Self::Empty } else { Self::owned_certified(out, self.proof()) }
            }
            _ => {
                let spans = self.as_slice();
                if a == 0 && !spans.is_empty() && spans.iter().all(|s| s.start < s.end && s.end <= b) {
                    return self.clone();
                }
                let out: Vec<Span> = spans.iter().filter_map(|s| {
                    let (start, end) = (s.start.max(a), s.end.min(b));
                    (start < end).then(|| Span { start: start - a, end: end - a, ..s.clone() })
                }).collect();
                Self::from_vec(out)
            }
        }
    }

    /// Heap bytes uniquely owned by this `SharedSpans` (`0` for `Empty` or shared `Rc` handles
    /// with `strong_count > 1`), counting 24 B per `ColorSpan` and 92 B per `Span`.
    #[inline]
    #[doc(hidden)] pub fn owned_heap_bytes(&self) -> usize {
        match self {
            Self::Empty => 0,
            Self::Owned(b) | Self::OwnedCertified(b, _) => {
                b.len().saturating_mul(std::mem::size_of::<Span>())
            }
            Self::Shared(rc) | Self::SharedCertified(rc, _) => {
                if Rc::strong_count(rc) == 1 {
                    rc.len().saturating_mul(std::mem::size_of::<Span>())
                } else {
                    0
                }
            }
            Self::ColorShared(rc, _) => {
                if Rc::strong_count(rc) == 1 {
                    rc.len().saturating_mul(std::mem::size_of::<ColorSpan>())
                } else {
                    0
                }
            }
            Self::ColorSharedVec(s) => {
                if Rc::strong_count(&s.spans) == 1 {
                    std::mem::size_of::<Vec<ColorSpan>>()
                        .saturating_add(s.spans.capacity().saturating_mul(std::mem::size_of::<ColorSpan>()))
                } else {
                    0
                }
            }
            Self::SharedCertifiedVec(rc, _) => {
                if Rc::strong_count(rc) == 1 {
                    std::mem::size_of::<CertifiedSpans>()
                        .saturating_add(rc.capacity().saturating_mul(std::mem::size_of::<Span>()))
                } else {
                    0
                }
            }
        }
    }

    /// Trusted [`SpanProof`] currently established for these spans.
    #[inline]
    pub const fn proof(&self) -> SpanProof {
        match self {
            Self::Empty => SpanProof::EMPTY,
            Self::Shared(_) | Self::Owned(_) => SpanProof::UNCERTIFIED,
            Self::SharedCertified(_, p)
            | Self::OwnedCertified(_, p)
            | Self::ColorShared(_, p)
            | Self::SharedCertifiedVec(_, p) => p.0,
            Self::ColorSharedVec(s) => s.proof.0,
        }
    }

    /// Borrows the compact [`ColorSpan`] slice when backed by [`Self::ColorShared`].
    #[inline]
    pub fn as_color_spans(&self) -> Option<&[ColorSpan]> {
        match self {
            Self::ColorShared(rc, _) => Some(rc),
            Self::ColorSharedVec(s) => Some(s.spans.as_slice()),
            _ => None,
        }
    }

    /// Returns the underlying `Rc<[ColorSpan]>` when backed by [`Self::ColorShared`].
    #[inline]
    pub fn as_color_shared(&self) -> Option<&Rc<[ColorSpan]>> {
        match self {
            Self::ColorShared(rc, _) => Some(rc),
            _ => None,
        }
    }

    /// Whether these spans are backed by a shared 24-byte `Rc<[ColorSpan]>`.
    #[inline]
    pub fn is_color_shared(&self) -> bool {
        matches!(self, Self::ColorShared(_, _) | Self::ColorSharedVec(_))
    }

    /// Borrows the spans as a contiguous [`Span`] slice (`&[]` for `Empty` or `ColorShared`).
    #[inline]
    pub fn as_slice(&self) -> &[Span] {
        match self {
            Self::Empty | Self::ColorShared(_, _) | Self::ColorSharedVec(_) => &[],
            Self::Shared(rc) | Self::SharedCertified(rc, _) => rc,
            Self::Owned(b) | Self::OwnedCertified(b, _) => b,
            Self::SharedCertifiedVec(rc, _) => rc.as_slice(),
        }
    }

    /// Mutably borrows the spans, detaching a shared `Rc<[Span]>` (or expanding `ColorShared`)
    /// into an owned slice and resetting any cached [`SpanProof`] to [`SpanProof::UNCERTIFIED`].
    pub fn as_mut_slice(&mut self) -> &mut [Span] {
        let next = match std::mem::replace(self, Self::Empty) {
            Self::Empty => Self::Empty,
            Self::Owned(b) | Self::OwnedCertified(b, _) => Self::Owned(b),
            Self::Shared(rc) | Self::SharedCertified(rc, _) => {
                if Rc::strong_count(&rc) == 1 && Rc::weak_count(&rc) == 0 {
                    Self::Shared(rc)
                } else {
                    Self::Owned(rc.to_vec().into_boxed_slice())
                }
            }
            Self::ColorShared(rc, _) => {
                let owned: Box<[Span]> = rc.iter().copied().map(ColorSpan::to_span).collect();
                Self::Owned(owned)
            }
            Self::ColorSharedVec(s) => Self::Owned(s.spans.iter().copied().map(ColorSpan::to_span).collect()),
            Self::SharedCertifiedVec(rc, _) => Self::from_vec(match Rc::try_unwrap(rc) {
                Ok(cert) => cert.into_vec(),
                Err(rc) => rc.as_slice().to_vec(),
            }),
        };
        *self = next;
        match self {
            Self::Empty => &mut [],
            Self::Owned(b) => b,
            Self::Shared(rc) => Rc::get_mut(rc).expect("unique SharedSpans Rc"),
            Self::SharedCertified(_, _)
            | Self::OwnedCertified(_, _)
            | Self::ColorShared(_, _)
            | Self::ColorSharedVec(_)
            | Self::SharedCertifiedVec(_, _) => unreachable!(),
        }
    }

    /// Remaps every span's `(start, end)` byte offsets in place, preserving compact `ColorSpan`
    /// storage and re-verifying its proof, or resetting regular span proofs to `UNCERTIFIED`.
    #[doc(hidden)] pub fn remap_byte_ranges(&mut self, mut map_range: impl FnMut(u32, u32) -> (u32, u32)) {
        if self.try_edit_color_in_place(|slice| {
            for sp in slice {
                (sp.start, sp.end) = map_range(sp.start, sp.end);
            }
        }) {
            return;
        }
        if let Some(rc) = self.as_color_spans() {
            let is_vec = self.as_color_shared_vec().is_some();
            let mut mapped: Vec<ColorSpan> = Vec::with_capacity(rc.len());
            for &sp in rc {
                let (start, end) = map_range(sp.start, sp.end);
                mapped.push(ColorSpan::new(start, end, sp.color));
            }
            *self = if is_vec { Self::from_color_vec(mapped) } else { Self::from_color_shared(mapped.into()) };
            return;
        }
        for span in self.as_mut_slice() {
            (span.start, span.end) = map_range(span.start, span.end);
        }
    }

    /// Drops all spans and resets to [`Self::Empty`].
    #[inline]
    pub fn clear(&mut self) { *self = Self::Empty; }

    /// Appends a single span, materializing an owned slice and clearing any prior [`SpanProof`].
    ///
    /// Note: each call converts to a `Vec<Span>` and re-boxes (`O(n)`). When building multiple
    /// spans, collect into a `Vec<Span>` and pass it to [`Self::from_vec`], or batch via
    /// [`Extend::extend`].
    pub fn push(&mut self, span: Span) {
        let mut vec = std::mem::take(self).into_vec();
        vec.push(span);
        *self = Self::from_vec(vec);
    }

    /// Converts into an owned `Vec<Span>`, reusing the heap buffer zero-copy when owned.
    #[inline]
    pub fn into_vec(self) -> Vec<Span> {
        match self {
            Self::Empty => Vec::new(),
            Self::Owned(b) | Self::OwnedCertified(b, _) => b.into_vec(),
            Self::Shared(rc) | Self::SharedCertified(rc, _) => rc.to_vec(),
            Self::ColorShared(rc, _) => rc.iter().copied().map(ColorSpan::to_span).collect(),
            Self::ColorSharedVec(s) => s.spans.iter().copied().map(ColorSpan::to_span).collect(),
            Self::SharedCertifiedVec(rc, _) => match Rc::try_unwrap(rc) {
                Ok(cert) => cert.into_vec(),
                Err(rc) => rc.as_slice().to_vec(),
            },
        }
    }

    /// Span capacity uniquely owned by this `SharedSpans` (`0` for `Empty`, `ColorShared`, or
    /// shared `Rc<[Span]>` with `strong_count > 1`).
    #[inline]
    pub fn capacity(&self) -> usize {
        match self {
            Self::Empty | Self::ColorShared(_, _) | Self::ColorSharedVec(_) => 0,
            Self::Owned(b) | Self::OwnedCertified(b, _) => b.len(),
            Self::Shared(rc) | Self::SharedCertified(rc, _) => {
                if Rc::strong_count(rc) == 1 { rc.len() } else { 0 }
            }
            Self::SharedCertifiedVec(rc, _) => {
                if Rc::strong_count(rc) == 1 { rc.capacity() } else { 0 }
            }
        }
    }

    /// No-op: every heap-backed [`SharedSpans`] variant is already exact-fit.
    #[inline]
    pub fn shrink_to_fit(&mut self) {}

    /// Estimated heap bytes attributable to this `SharedSpans`.
    #[inline]
    pub fn heap_bytes(&self) -> usize {
        match self {
            Self::Empty => 0,
            Self::Owned(b) | Self::OwnedCertified(b, _) => {
                b.len().saturating_mul(std::mem::size_of::<Span>())
            }
            Self::Shared(rc) | Self::SharedCertified(rc, _) => {
                rc.len().saturating_mul(std::mem::size_of::<Span>()) / Rc::strong_count(rc)
            }
            Self::ColorShared(rc, _) => {
                rc.len().saturating_mul(std::mem::size_of::<ColorSpan>()) / Rc::strong_count(rc)
            }
            Self::ColorSharedVec(s) => s.spans.capacity().saturating_mul(std::mem::size_of::<ColorSpan>()) / Rc::strong_count(&s.spans),
            Self::SharedCertifiedVec(rc, _) => {
                rc.capacity().saturating_mul(std::mem::size_of::<Span>()) / Rc::strong_count(rc)
            }
        }
    }

    /// Retained heap bytes deduplicating shared `Rc` allocations through `seen`.
    #[inline]
    #[doc(hidden)] pub fn retained_bytes(&self, seen: &mut rune_core::HashSet<usize>) -> usize {
        let rc_hdr = 2 * std::mem::size_of::<usize>();
        match self {
            Self::Empty => 0,
            Self::Owned(b) | Self::OwnedCertified(b, _) => {
                b.len().saturating_mul(std::mem::size_of::<Span>())
            }
            Self::Shared(rc) | Self::SharedCertified(rc, _) => {
                if Rc::strong_count(rc) == 1
                    || seen.insert((Rc::as_ptr(rc) as *const Span).addr())
                {
                    rc_hdr.saturating_add(rc.len().saturating_mul(std::mem::size_of::<Span>()))
                } else {
                    0
                }
            }
            Self::ColorShared(rc, _) => {
                if Rc::strong_count(rc) == 1
                    || seen.insert((Rc::as_ptr(rc) as *const ColorSpan).addr())
                {
                    rc_hdr.saturating_add(rc.len().saturating_mul(std::mem::size_of::<ColorSpan>()))
                } else {
                    0
                }
            }
            Self::ColorSharedVec(s) => {
                if Rc::strong_count(&s.spans) == 1 || seen.insert(Rc::as_ptr(&s.spans).addr()) {
                    rc_hdr
                        .saturating_add(std::mem::size_of::<Vec<ColorSpan>>())
                        .saturating_add(s.spans.capacity().saturating_mul(std::mem::size_of::<ColorSpan>()))
                } else {
                    0
                }
            }
            Self::SharedCertifiedVec(rc, _) => {
                if Rc::strong_count(rc) == 1 || seen.insert(Rc::as_ptr(rc).addr()) {
                    rc_hdr
                        .saturating_add(std::mem::size_of::<CertifiedSpans>())
                        .saturating_add(rc.capacity().saturating_mul(std::mem::size_of::<Span>()))
                } else {
                    0
                }
            }
        }
    }

    /// Whether these spans are backed by a shared `Rc<[Span]>`.
    #[inline]
    pub fn is_shared(&self) -> bool {
        matches!(self, Self::Shared(_) | Self::SharedCertified(_, _) | Self::SharedCertifiedVec(_, _))
    }

    /// Returns the underlying `Rc<[Span]>` when backed by a shared `Rc<[Span]>`.
    #[inline]
    pub fn as_shared(&self) -> Option<&Rc<[Span]>> {
        match self {
            Self::Shared(rc) | Self::SharedCertified(rc, _) => Some(rc),
            _ => None,
        }
    }
}

impl Default for SharedSpans {
    #[inline]
    fn default() -> Self { Self::Empty }
}

impl Clone for SharedSpans {
    #[inline]
    fn clone(&self) -> Self {
        match self {
            Self::Empty => Self::Empty,
            Self::Shared(rc) => Self::Shared(Rc::clone(rc)),
            Self::Owned(b) => Self::Owned(b.clone()),
            Self::SharedCertified(rc, p) => Self::SharedCertified(Rc::clone(rc), *p),
            Self::OwnedCertified(b, p) => Self::OwnedCertified(b.clone(), *p),
            Self::ColorShared(rc, p) => Self::ColorShared(Rc::clone(rc), *p),
            Self::ColorSharedVec(s) => Self::ColorSharedVec(s.clone()),
            Self::SharedCertifiedVec(rc, p) => Self::SharedCertifiedVec(Rc::clone(rc), *p),
        }
    }
}

impl Deref for SharedSpans {
    type Target = [Span];
    #[inline(always)]
    fn deref(&self) -> &[Span] { self.as_slice() }
}

impl DerefMut for SharedSpans {
    #[inline]
    fn deref_mut(&mut self) -> &mut [Span] { self.as_mut_slice() }
}

impl AsRef<[Span]> for SharedSpans {
    #[inline(always)]
    fn as_ref(&self) -> &[Span] { self.as_slice() }
}


impl PartialEq for SharedSpans {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::ColorShared(a, _), Self::ColorShared(b, _)) => {
                Rc::ptr_eq(a, b) || a.as_ref() == b.as_ref()
            }
            (Self::ColorSharedVec(a), Self::ColorSharedVec(b)) => {
                Rc::ptr_eq(&a.spans, &b.spans) || a.spans.as_slice() == b.spans.as_slice()
            }
            (Self::SharedCertifiedVec(a, _), Self::SharedCertifiedVec(b, _)) => {
                Rc::ptr_eq(a, b) || a.as_slice() == b.as_slice()
            }
            _ if self.is_color_shared() || other.is_color_shared() => match (self.as_color_spans(), other.as_color_spans()) {
                (Some(a), Some(b)) => a == b,
                (Some(c), None) => color_eq_spans(c, other.as_slice()),
                (None, Some(c)) => color_eq_spans(c, self.as_slice()),
                (None, None) => unreachable!(),
            },
            _ => {
                if let (Some(a), Some(b)) = (self.as_shared(), other.as_shared())
                    && Rc::ptr_eq(a, b)
                {
                    return true;
                }
                self.as_slice() == other.as_slice()
            }
        }
    }
}

impl PartialEq<[Span]> for SharedSpans {
    #[inline]
    fn eq(&self, other: &[Span]) -> bool {
        match self.as_color_spans() {
            Some(c) => color_eq_spans(c, other),
            None => self.as_slice() == other,
        }
    }
}
impl PartialEq<&[Span]> for SharedSpans {
    #[inline]
    fn eq(&self, other: &&[Span]) -> bool { *self == **other }
}
impl PartialEq<Vec<Span>> for SharedSpans {
    #[inline]
    fn eq(&self, other: &Vec<Span>) -> bool { *self == *other.as_slice() }
}
impl PartialEq<SharedSpans> for [Span] {
    #[inline]
    fn eq(&self, other: &SharedSpans) -> bool { other == self }
}
impl PartialEq<SharedSpans> for &[Span] {
    #[inline]
    fn eq(&self, other: &SharedSpans) -> bool { other == *self }
}
impl PartialEq<SharedSpans> for Vec<Span> {
    #[inline]
    fn eq(&self, other: &SharedSpans) -> bool { other == self.as_slice() }
}

impl fmt::Debug for SharedSpans {
    #[inline]
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.as_color_spans() {
            Some(rc) => fmt::Debug::fmt(rc, f),
            None => fmt::Debug::fmt(self.as_slice(), f),
        }
    }
}

impl From<Vec<Span>> for SharedSpans {
    #[inline]
    fn from(spans: Vec<Span>) -> Self { Self::from_vec(spans) }
}
impl From<Box<[Span]>> for SharedSpans {
    #[inline]
    fn from(spans: Box<[Span]>) -> Self {
        if spans.is_empty() { Self::Empty } else { Self::Owned(spans) }
    }
}
impl From<Rc<[Span]>> for SharedSpans {
    #[inline]
    fn from(spans: Rc<[Span]>) -> Self { Self::from_shared(spans) }
}
impl From<&Rc<[Span]>> for SharedSpans {
    #[inline]
    fn from(spans: &Rc<[Span]>) -> Self { Self::from_shared(Rc::clone(spans)) }
}
impl From<CertifiedSpans> for SharedSpans {
    #[inline]
    fn from(spans: CertifiedSpans) -> Self { Self::from_certified(spans) }
}
impl From<Rc<[ColorSpan]>> for SharedSpans {
    #[inline]
    fn from(spans: Rc<[ColorSpan]>) -> Self { Self::from_color_shared(spans) }
}
impl From<&Rc<[ColorSpan]>> for SharedSpans {
    #[inline]
    fn from(spans: &Rc<[ColorSpan]>) -> Self { Self::from_color_shared(Rc::clone(spans)) }
}

impl FromIterator<Span> for SharedSpans {
    #[inline]
    fn from_iter<T: IntoIterator<Item = Span>>(iter: T) -> Self {
        Self::from_vec(iter.into_iter().collect())
    }
}

impl Extend<Span> for SharedSpans {
    fn extend<T: IntoIterator<Item = Span>>(&mut self, iter: T) {
        let mut iter = iter.into_iter();
        let Some(first) = iter.next() else {
            return;
        };
        let mut vec = std::mem::take(self).into_vec();
        vec.reserve(1 + iter.size_hint().0);
        vec.push(first);
        vec.extend(iter);
        *self = Self::from_vec(vec);
    }
}

impl<'a> IntoIterator for &'a SharedSpans {
    type Item = &'a Span;
    type IntoIter = std::slice::Iter<'a, Span>;
    #[inline]
    fn into_iter(self) -> Self::IntoIter { self.as_slice().iter() }
}

impl<'a> IntoIterator for &'a mut SharedSpans {
    type Item = &'a mut Span;
    type IntoIter = std::slice::IterMut<'a, Span>;
    #[inline]
    fn into_iter(self) -> Self::IntoIter { self.as_mut_slice().iter_mut() }
}

impl crate::El {
    /// Text with [`CertifiedSpans`], preserving its internally-proven [`SpanProof`] in O(1) when
    /// already sorted and disjoint; wraps at its width.
    #[inline]
    pub fn rich_certified(content: impl crate::el::IntoTextStr, spans: CertifiedSpans) -> Self {
        Self::rich_certified_inner(content.into_text_str(), spans)
    }

    fn rich_certified_inner(content: crate::el::TextStr, spans: CertifiedSpans) -> Self {
        let mut e = crate::el::text(content);
        if let Some(t) = &mut e.text {
            t.spans = if spans.is_empty() {
                SharedSpans::EMPTY
            } else if spans.is_sorted_disjoint() || spans_already_flat(&spans) {
                SharedSpans::from_certified(spans)
            } else {
                SharedSpans::from_vec(crate::text::flatten_spans(&spans))
            };
            t.wrap = true;
        }
        e
    }

    /// Like [`El::spans`](crate::El::spans), preserving a [`CertifiedSpans`] collection's
    /// [`SpanProof`] on static text elements with no inline pills.
    pub fn spans_certified(mut self, spans: CertifiedSpans) -> Self {
        if let Some(inp) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
            inp.decorations = SharedSpans::from_certified(spans);
            inp.decorations_with_preedit = false;
            self.sync_input_rich();
        } else if let Some(t) = &mut self.text {
            super::TextSpec::ensure_unsealed_isolates(t);
            if t.cold.pills.is_empty() && (spans.is_sorted_disjoint() || spans_already_flat(&spans))
            {
                t.spans = SharedSpans::from_certified(spans);
            } else {
                t.spans =
                    SharedSpans::from_vec(crate::el::pills::with_pill_colors(&spans, &t.cold.pills));
            }
            t.clear_shape();
        }
        self
    }

    /// Attaches compact 24-byte paint-only [`ColorSpan`]s zero-copy (`-73.9%` heap vs [`Span`])
    /// on static text elements with no inline pills, bypassing layout/shaping span scans by
    /// construction.
    pub fn color_spans_shared(mut self, spans: Rc<[ColorSpan]>) -> Self {
        if let Some(inp) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
            inp.decorations = SharedSpans::from_color_shared(spans);
            inp.decorations_with_preedit = false;
            self.sync_input_rich();
        } else if let Some(t) = &mut self.text {
            super::TextSpec::ensure_unsealed_isolates(t);
            if t.cold.pills.is_empty() {
                t.spans = SharedSpans::from_color_shared(spans);
            } else {
                let full: Vec<Span> = spans.iter().copied().map(ColorSpan::to_span).collect();
                t.spans =
                    SharedSpans::from_vec(crate::el::pills::with_pill_colors(&full, &t.cold.pills));
            }
            t.clear_shape();
        }
        self
    }
}

/// Whether every span in `spans` is non-empty (`start < end`) and pairwise sorted and disjoint.
#[inline]
#[doc(hidden)] pub fn spans_already_flat(spans: &[Span]) -> bool {
    spans.iter().all(|s| s.start < s.end)
        && spans.windows(2).all(|w| w[0].end <= w[1].start)
}

mod in_place;
