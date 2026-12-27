//! Proof-preserving forwarding, pointer identity, and unique-owner in-place mutation for [`SharedSpans`].

use std::rc::Rc;

use crate::text::{CertifiedSpans, ColorSpan, Span, SpanProof};

use super::{SealedColorSpans, SealedSpanProof, SharedSpans, spans_already_flat};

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

    /// Returns the glyph [`Color`](crate::Color) covering UTF-8 `byte`, if any, for both full
    /// [`Span`]s and compact [`ColorSpan`]s.
    #[inline]
    pub fn color_at(&self, byte: usize) -> Option<crate::Color> {
        let byte = u32::try_from(byte).ok()?;
        if let Some(rc) = self.as_color_spans() {
            let i = rc.partition_point(|s| s.end <= byte);
            return rc.get(i).filter(|s| s.start <= byte).map(|s| s.color);
        }
        self.as_slice()
            .iter()
            .rev()
            .find(|s| s.start <= byte && byte < s.end)
            .and_then(|s| s.color)
    }

    /// Returns the glyph [`Color`](crate::Color) covering the full UTF-8 byte range `start..end`,
    /// if any, for both full [`Span`]s and compact [`ColorSpan`]s.
    #[inline] #[cfg_attr(not(any(feature = "static-html-snapshot", test)), allow(dead_code))]
    #[doc(hidden)] pub fn color_in_range(&self, start: usize, end: usize) -> Option<crate::Color> {
        let a = u32::try_from(start).ok()?;
        let b = u32::try_from(end).ok()?;
        if let Some(rc) = self.as_color_spans() {
            let i = rc.partition_point(|s| s.end <= a);
            return rc.get(i).filter(|s| s.start <= a && b <= s.end).map(|s| s.color);
        }
        self.as_slice()
            .iter()
            .rev()
            .find(|s| s.start <= a && b <= s.end)
            .and_then(|s| s.color)
    }

    /// Wraps a `Vec<ColorSpan>` into a certified `ColorSharedVec` (`Empty` when empty), flattening
    /// unsorted, overlapping, or empty entries once on construction.
    #[doc(hidden)]
    #[inline]
    pub fn from_color_vec(spans: Vec<ColorSpan>) -> Self {
        if spans.is_empty() {
            return Self::Empty;
        }
        let vec = if SpanProof::verify_color_spans(&spans).is_sorted_disjoint() {
            spans
        } else {
            let flat = crate::text::flatten_color_spans(&spans);
            if flat.is_empty() {
                return Self::Empty;
            }
            flat
        };
        Self::ColorSharedVec(SealedColorSpans { spans: Rc::new(vec), proof: SealedSpanProof::new(SpanProof::EMPTY, true) })
    }

    /// Returns the underlying `Rc<Vec<ColorSpan>>` when backed by `ColorSharedVec`.
    #[doc(hidden)]
    #[inline]
    pub fn as_color_shared_vec(&self) -> Option<&Rc<Vec<ColorSpan>>> {
        match self {
            Self::ColorSharedVec(s) => Some(&s.spans),
            _ => None,
        }
    }

    /// Whether `self` and `other` share the same reference-counted backing slice (or are both empty).
    #[inline]
    pub fn ptr_eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Empty, Self::Empty) => true,
            (Self::ColorShared(a, _), Self::ColorShared(b, _)) => Rc::ptr_eq(a, b),
            (Self::ColorSharedVec(a), Self::ColorSharedVec(b)) => Rc::ptr_eq(&a.spans, &b.spans),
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
        match self {
            Self::ColorShared(rc, _) if Rc::strong_count(rc) == 1 && Rc::weak_count(rc) == 0 => {
                let Self::ColorShared(mut rc, _) = std::mem::replace(self, Self::Empty) else { unreachable!() };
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
            Self::ColorSharedVec(s) if Rc::strong_count(&s.spans) == 1 && Rc::weak_count(&s.spans) == 0 => {
                let Self::ColorSharedVec(mut s) = std::mem::replace(self, Self::Empty) else { unreachable!() };
                let vec = Rc::get_mut(&mut s.spans).expect("unique ColorSharedVec Rc");
                f(vec);
                let p = SpanProof::verify_color_spans(vec);
                if p.is_sorted_disjoint() {
                    s.proof = SealedSpanProof::new(p, true);
                    *self = Self::ColorSharedVec(s);
                    return true;
                }
                let flat = crate::text::flatten_color_spans(vec);
                if !flat.is_empty() {
                    *vec = flat;
                    s.proof = SealedSpanProof::new(SpanProof::EMPTY, true);
                    *self = Self::ColorSharedVec(s);
                }
                true
            }
            _ => false,
        }
    }

    /// Appends `delta` onto `Empty`, `ColorShared`, or `ColorSharedVec`, mutating in place when
    /// uniquely owned and CoW-cloning when shared. Verifies `delta` and its boundary against the
    /// prior span in `O(|delta|)`; returns `false` without mutating `self` if any span is empty,
    /// unsorted, overlapping, or `self` is not color-backed.
    #[doc(hidden)]
    pub fn append_color_slice(&mut self, delta: &[ColorSpan]) -> bool {
        if delta.is_empty() {
            return true;
        }
        match self {
            Self::Empty => {
                if !SpanProof::verify_color_spans(delta).is_sorted_disjoint() {
                    return false;
                }
                *self = Self::ColorSharedVec(SealedColorSpans { spans: Rc::new(delta.to_vec()), proof: SealedSpanProof::new(SpanProof::EMPTY, true) });
                true
            }
            Self::ColorSharedVec(s) => {
                let rc = &mut s.spans;
                if rc.last().is_some_and(|sp| delta[0].start < sp.end)
                    || !SpanProof::verify_color_spans(delta).is_sorted_disjoint()
                {
                    return false;
                }
                if let Some(vec) = Rc::get_mut(rc) {
                    vec.extend_from_slice(delta);
                } else {
                    let mut next = Vec::with_capacity(rc.len() + delta.len());
                    next.extend_from_slice(rc.as_slice());
                    next.extend_from_slice(delta);
                    *rc = Rc::new(next);
                }
                true
            }
            Self::ColorShared(rc, _) => {
                if rc.last().is_some_and(|s| delta[0].start < s.end)
                    || !SpanProof::verify_color_spans(rc.as_ref()).is_sorted_disjoint()
                    || !SpanProof::verify_color_spans(delta).is_sorted_disjoint()
                {
                    return false;
                }
                let mut next = Vec::with_capacity(rc.len() + delta.len());
                next.extend_from_slice(rc.as_ref());
                next.extend_from_slice(delta);
                *self = Self::ColorSharedVec(SealedColorSpans { spans: Rc::new(next), proof: SealedSpanProof::new(SpanProof::EMPTY, true) });
                true
            }
            _ => false,
        }
    }

    /// Truncates a color-backed `SharedSpans` to `len` entries in place when uniquely owned
    /// (CoW-cloning when shared, or resetting to `Empty` when `len == 0`). Returns `true` iff truncated.
    #[doc(hidden)]
    pub fn truncate_color(&mut self, len: usize) -> bool {
        match self {
            Self::ColorSharedVec(s) if len < s.spans.len() => {
                if len == 0 {
                    *self = Self::Empty;
                } else if let Some(vec) = Rc::get_mut(&mut s.spans) {
                    vec.truncate(len);
                } else {
                    s.spans = Rc::new(s.spans[..len].to_vec());
                }
                true
            }
            Self::ColorShared(rc, _) if len < rc.len() => {
                if len == 0 {
                    *self = Self::Empty;
                    return true;
                }
                if !SpanProof::verify_color_spans(&rc[..len]).is_sorted_disjoint() {
                    return false;
                }
                *self = Self::ColorSharedVec(SealedColorSpans { spans: Rc::new(rc[..len].to_vec()), proof: SealedSpanProof::new(SpanProof::EMPTY, true) });
                true
            }
            _ => false,
        }
    }

    /// Shrinks excess capacity on a uniquely owned `ColorSharedVec` down to `min_cap`.
    #[doc(hidden)]
    pub fn shrink_color_vec(&mut self, min_cap: usize) {
        if let Self::ColorSharedVec(s) = self
            && let Some(vec) = Rc::get_mut(&mut s.spans)
            && vec.capacity() > min_cap
        {
            vec.shrink_to(min_cap);
        }
    }

    /// Replaces `range` in a uniquely owned `ColorSharedVec` with `replacement` in place and shifts
    /// downstream spans (`range.end..`) by `delta`, preserving its certified proof in
    /// `O(|replacement|)`. Returns `Ok(true)` when mutated in place, `Ok(false)` when not a uniquely
    /// owned `ColorSharedVec`, or `Err(())` without mutating `self` on out-of-bounds ranges,
    /// empty/unsorted/overlapping spans, shifted suffix overflow/underflow, or neighbor overlap.
    #[doc(hidden)]
    #[allow(clippy::result_unit_err)]
    pub fn try_splice_color_in_place(
        &mut self,
        range: std::ops::Range<usize>,
        replacement: &[ColorSpan],
        delta: isize,
    ) -> Result<bool, ()> {
        let Self::ColorSharedVec(s) = self else { return Ok(false) };
        let Some(vec) = Rc::get_mut(&mut s.spans) else { return Ok(false) };
        if range.start > range.end || range.end > vec.len() {
            return Err(());
        }
        if !replacement.is_empty() && !SpanProof::verify_color_spans(replacement).is_sorted_disjoint() {
            return Err(());
        }
        let d = delta as i64;
        let next_start = match vec.get(range.end) {
            Some(first) => {
                let s = i64::from(first.start).checked_add(d).and_then(|v| u32::try_from(v).ok()).ok_or(())?;
                let last = vec.last().expect("non-empty suffix");
                let _ = i64::from(last.end).checked_add(d).and_then(|v| u32::try_from(v).ok()).ok_or(())?;
                Some(s)
            }
            None => None,
        };
        let prev_end = range.start.checked_sub(1).map(|i| vec[i].end);
        if let (Some(first), Some(last)) = (replacement.first(), replacement.last()) {
            if prev_end.is_some_and(|pe| pe > first.start) || next_start.is_some_and(|ns| last.end > ns) {
                return Err(());
            }
        } else if prev_end.is_some_and(|pe| next_start.is_some_and(|ns| pe > ns)) {
            return Err(());
        }
        let tail_start = range.start + replacement.len();
        if replacement.len() == range.end - range.start {
            vec[range].copy_from_slice(replacement);
        } else {
            vec.splice(range, replacement.iter().copied());
        }
        if delta != 0 {
            for sp in &mut vec[tail_start..] {
                sp.start = (i64::from(sp.start) + d) as u32;
                sp.end = (i64::from(sp.end) + d) as u32;
            }
        }
        if vec.is_empty() {
            *self = Self::Empty;
        }
        Ok(true)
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

    /// Appends spans pushed by `emit` onto `self` as `SharedCertifiedVec`, mutating in place when
    /// uniquely owned (CoW-cloning when shared) and updating `SealedSpanProof` in `O(|delta|)`.
    /// When `emit` returns `true` (e.g. `u32` byte-offset overflow), invalidates `SpanProof`.
    #[doc(hidden)]
    pub fn extend_certified_with(&mut self, additional: usize, emit: impl FnOnce(&mut dyn FnMut(Span)) -> bool) {
        let (mut rc, mut no_trans) = match std::mem::replace(self, Self::Empty) {
            Self::SharedCertifiedVec(rc, sealed) => (rc, sealed.1),
            Self::Empty => (Rc::new(CertifiedSpans::with_capacity(additional)), true),
            other => {
                let cert = CertifiedSpans::from_spans(other.to_spans_vec());
                let no_trans = SealedSpanProof::for_spans(cert.proof(), cert.as_slice()).1;
                (Rc::new(cert), no_trans)
            }
        };
        let cert = Rc::make_mut(&mut rc);
        let mut push = |sp: Span| {
            if sp.underline == Some(crate::Color::TRANSPARENT) {
                no_trans = false;
            }
            cert.push(sp);
        };
        if emit(&mut push) {
            cert.invalidate_proof();
        }
        if !cert.is_empty() {
            let proof = cert.proof();
            *self = Self::SharedCertifiedVec(rc, SealedSpanProof::new(proof, no_trans));
        }
    }

    /// Truncates a `SharedCertifiedVec` to `len` entries in place when uniquely owned (CoW-cloning
    /// when shared), recertifying if a weighted tail was removed. Returns `true` iff truncated.
    #[doc(hidden)]
    pub fn truncate_certified(&mut self, len: usize) -> bool {
        let Self::SharedCertifiedVec(rc, sealed) = self else { return false };
        if len >= rc.len() {
            return false;
        }
        if len == 0 {
            *self = Self::Empty;
            return true;
        }
        let cert = Rc::make_mut(rc);
        let tail = &cert.as_slice()[len..];
        let tail_weighted = !cert.is_paint_only() && tail.iter().any(|sp| sp.weight.is_some());
        let tail_trans = !sealed.1 && tail.iter().any(|sp| sp.underline == Some(crate::Color::TRANSPARENT));
        cert.truncate(len);
        if tail_weighted {
            cert.recertify();
        }
        *sealed = if tail_trans {
            SealedSpanProof::for_spans(cert.proof(), cert.as_slice())
        } else {
            SealedSpanProof::new(cert.proof(), sealed.1 || cert.proof().is_paint_only())
        };
        true
    }

    /// Re-verifies a `SharedCertifiedVec` (CoW-cloning when shared) and refreshes its
    /// `SealedSpanProof`, e.g. after truncating away a `u32`-overflowed tail.
    #[doc(hidden)]
    pub fn recertify_certified(&mut self) {
        if let Self::SharedCertifiedVec(rc, sealed) = self {
            let cert = Rc::make_mut(rc);
            let proof = cert.recertify();
            *sealed = SealedSpanProof::for_spans(proof, cert.as_slice());
        }
    }

    /// Shrinks excess capacity on a uniquely owned `SharedCertifiedVec` down to `min_cap`.
    #[doc(hidden)]
    pub fn shrink_certified_vec(&mut self, min_cap: usize) {
        if let Self::SharedCertifiedVec(rc, _) = self
            && let Some(cert) = Rc::get_mut(rc)
            && cert.capacity() > min_cap
        {
            cert.shrink_to(min_cap);
        }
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
            inp.decorations_with_preedit = false;
            el.sync_input_rich();
        } else if let Some(t) = &mut el.text {
            if t.cold.pills.is_empty() {
                t.spans = match self {
                    Self::Empty => Self::Empty,
                    Self::ColorShared(rc, p) => Self::ColorShared(rc, p),
                    Self::ColorSharedVec(s) => Self::ColorSharedVec(s),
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