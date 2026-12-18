//! Proof-preserving forwarding, pointer identity, and unique-owner in-place mutation for [`SharedSpans`].

use std::rc::Rc;

use crate::text::{CertifiedSpans, ColorSpan, Span, SpanProof};

use super::{SealedSpanProof, SharedSpans, spans_already_flat};

impl SealedSpanProof {
    #[inline]
    #[doc(hidden)] pub const fn new(proof: SpanProof, no_transparent_underline: bool) -> Self {
        Self(proof, no_transparent_underline)
    }

    #[inline]
    #[doc(hidden)] pub fn for_spans(proof: SpanProof, spans: &[Span]) -> Self {
        let no_trans = proof.is_paint_only()
            || !spans.iter().any(|s| s.underline == Some(crate::Color::TRANSPARENT));
        Self(proof, no_trans)
    }

    #[inline]
    #[doc(hidden)] pub const fn is_direct_compatible(self) -> bool {
        self.0.is_sorted_disjoint() && self.1
    }
}

impl SharedSpans {
    #[inline]
    #[doc(hidden)] pub fn owned_certified(vec: Vec<Span>, proof: SpanProof) -> Self {
        let sealed = SealedSpanProof::for_spans(proof, &vec);
        Self::OwnedCertified(vec.into_boxed_slice(), sealed)
    }

    #[inline]
    #[doc(hidden)] pub fn shared_certified(rc: Rc<[Span]>, proof: SpanProof) -> Self {
        let sealed = SealedSpanProof::for_spans(proof, &rc);
        Self::SharedCertified(rc, sealed)
    }

    /// Wraps an `Rc<CertifiedSpans>` zero-copy while preserving its `SpanProof` (`Empty` when empty).
    #[doc(hidden)]
    #[inline]
    pub fn from_certified_rc(spans: Rc<CertifiedSpans>) -> Self {
        if spans.is_empty() {
            Self::Empty
        } else {
            let sealed = SealedSpanProof::for_spans(spans.proof(), spans.as_slice());
            Self::SharedCertifiedVec(spans, sealed)
        }
    }

    /// Returns the underlying `Rc<CertifiedSpans>` when backed by `SharedCertifiedVec`.
    #[doc(hidden)]
    #[inline]
    pub fn as_certified_rc(&self) -> Option<&Rc<CertifiedSpans>> {
        match self {
            Self::SharedCertifiedVec(rc, _) => Some(rc),
            _ => None,
        }
    }

    /// Whether `self` and `other` share the same reference-counted backing slice (or are both empty).
    #[inline]
    pub fn ptr_eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Empty, Self::Empty) => true,
            (Self::ColorShared(a, _), Self::ColorShared(b, _)) => Rc::ptr_eq(a, b),
            (Self::SharedCertifiedVec(a, _), Self::SharedCertifiedVec(b, _)) => Rc::ptr_eq(a, b),
            (
                Self::Shared(a) | Self::SharedCertified(a, _),
                Self::Shared(b) | Self::SharedCertified(b, _),
            ) => Rc::ptr_eq(a, b),
            _ => false,
        }
    }

    /// Mutates the backing `Rc<[ColorSpan]>` slice in place when uniquely owned (`Rc::strong_count == 1`),
    /// re-verifying its `SpanProof` on return. Returns `true` when mutated in place (zero allocation).
    ///
    /// Detaches `*self` to `Self::Empty` before invoking `f` so an unwind cannot leave partially
    /// mutated spans or a stale certified proof on `*self`.
    #[doc(hidden)]
    pub fn try_edit_color_in_place(&mut self, f: impl FnOnce(&mut [ColorSpan])) -> bool {
        let Self::ColorShared(rc, _) = self else { return false };
        if Rc::strong_count(rc) != 1 || Rc::weak_count(rc) != 0 {
            return false;
        }
        let Self::ColorShared(mut rc, _) = std::mem::replace(self, Self::Empty) else {
            unreachable!()
        };
        let slice = Rc::get_mut(&mut rc).expect("unique ColorShared Rc");
        f(slice);
        let p = SpanProof::verify_color_spans(slice);
        if p.is_sorted_disjoint() {
            *self = Self::ColorShared(rc, SealedSpanProof::new(p, true));
            return true;
        }
        let flat = crate::text::flatten_color_spans(slice);
        if !flat.is_empty() {
            *self = Self::ColorShared(flat.into(), SealedSpanProof::new(SpanProof::EMPTY, true));
        }
        true
    }

    /// Splices `range` with `replacement` directly inside the backing `Rc<CertifiedSpans>` when
    /// uniquely owned (`Rc::strong_count == 1`), shifting downstream spans by `delta` and updating
    /// `SpanProof` without cloning the collection or reallocating the `Rc`.
    #[doc(hidden)]
    pub fn try_splice_certified_in_place(
        &mut self,
        range: std::ops::Range<usize>,
        replacement: &mut Vec<Span>,
        delta: isize,
    ) -> bool {
        let Self::SharedCertifiedVec(rc, sealed) = self else { return false };
        let Some(cert) = Rc::get_mut(rc) else { return false };
        cert.splice_in_place(range, std::mem::take(replacement), delta);
        if cert.is_empty() {
            *self = Self::Empty;
        } else {
            *sealed = SealedSpanProof::for_spans(cert.proof(), cert.as_slice());
        }
        true
    }

    /// Attaches `self` to a `text`, `rich`, or `text_input` element zero-copy while preserving
    /// any already-established `SpanProof` (bypassing re-verification on cache hits).
    #[doc(hidden)]
    pub fn apply_to_el(self, mut el: crate::El) -> crate::El {
        if self.is_empty() {
            return el;
        }
        if let Some(inp) = el.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
            inp.decorations = self;
            el.sync_input_rich();
        } else if let Some(t) = &mut el.text {
            if t.cold.pills.is_empty() {
                t.spans = match self {
                    Self::Empty => Self::Empty,
                    Self::ColorShared(rc, p) => Self::ColorShared(rc, p),
                    Self::SharedCertified(rc, p) if p.0.is_sorted_disjoint() => Self::SharedCertified(rc, p),
                    Self::OwnedCertified(b, p) if p.0.is_sorted_disjoint() => Self::OwnedCertified(b, p),
                    Self::SharedCertifiedVec(rc, p) if p.0.is_sorted_disjoint() => Self::SharedCertifiedVec(rc, p),
                    Self::Shared(rc) if spans_already_flat(&rc) => Self::Shared(rc),
                    other => Self::from_vec(crate::text::flatten_spans(&other.to_spans_vec())),
                };
            } else {
                let full = self.to_spans_vec();
                t.spans = Self::from_vec(crate::el::pills::with_pill_colors(&full, &t.cold.pills));
            }
            t.clear_shape();
        }
        el
    }
}