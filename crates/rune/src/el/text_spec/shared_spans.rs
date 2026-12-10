//! Zero-copy span-slice storage ([`SharedSpans`]) for `TextSpec::spans`.
//!
//! Matches `Vec<Span>`'s stack size (`24` bytes on 64-bit, `12` bytes on 32-bit/`wasm32`),
//! keeping `TextSpec` at its locked 112-byte size while allowing syntax-highlighted code and
//! markdown blocks to share `Rc<[Span]>` zero-copy across view rebuilds and element clones.

use std::borrow::Borrow;
use std::fmt;
use std::ops::{Deref, DerefMut};
use std::rc::Rc;

use crate::text::Span;

/// Compact span storage for `TextSpec::spans`.
pub enum SharedSpans {
    /// No styled spans (zero heap allocation).
    Empty,
    /// Shared, reference-counted span slice (O(1) clone).
    Shared(Rc<[Span]>),
    /// Exact-fit uniquely owned span slice.
    Owned(Box<[Span]>),
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<SharedSpans>() == 24);
#[cfg(target_pointer_width = "32")]
const _: () = assert!(std::mem::size_of::<SharedSpans>() == 12);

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

    /// Borrows the spans as a contiguous slice.
    #[inline]
    pub fn as_slice(&self) -> &[Span] {
        match self {
            Self::Empty => &[],
            Self::Shared(rc) => rc,
            Self::Owned(b) => b,
        }
    }

    /// Mutably borrows the spans, detaching a shared `Rc<[Span]>` into an owned slice first when
    /// another handle exists.
    pub fn as_mut_slice(&mut self) -> &mut [Span] {
        let needs_detach = matches!(
            self,
            Self::Shared(rc) if Rc::strong_count(rc) > 1 || Rc::weak_count(rc) > 0
        );
        if needs_detach {
            let owned = self.as_slice().to_vec().into_boxed_slice();
            *self = Self::Owned(owned);
        }
        match self {
            Self::Empty => &mut [],
            Self::Owned(b) => b,
            Self::Shared(rc) => Rc::get_mut(rc).expect("unique SharedSpans Rc"),
        }
    }

    /// Drops all spans and resets to [`Self::Empty`].
    #[inline]
    pub fn clear(&mut self) { *self = Self::Empty; }

    /// Appends a single span, materializing an owned slice.
    ///
    /// Note: each call converts to a `Vec<Span>` and re-boxes (`O(n)`). When building multiple
    /// spans, collect into a `Vec<Span>` and pass it to [`Self::from_vec`], or batch via
    /// [`Extend::extend`].
    pub fn push(&mut self, span: Span) {
        let mut vec = std::mem::take(self).into_vec();
        vec.push(span);
        *self = Self::from_vec(vec);
    }

    /// Converts into an owned `Vec<Span>`, reusing the heap buffer zero-copy when [`Self::Owned`].
    #[inline]
    pub fn into_vec(self) -> Vec<Span> {
        match self {
            Self::Empty => Vec::new(),
            Self::Owned(b) => b.into_vec(),
            Self::Shared(rc) => rc.to_vec(),
        }
    }

    /// Span capacity uniquely owned by this `SharedSpans` (`0` for `Empty` or shared `Rc<[Span]>`
    /// with `strong_count > 1`).
    #[inline]
    pub fn capacity(&self) -> usize {
        match self {
            Self::Empty => 0,
            Self::Owned(b) => b.len(),
            Self::Shared(rc) => if Rc::strong_count(rc) == 1 { rc.len() } else { 0 },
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
            Self::Owned(b) => b.len().saturating_mul(std::mem::size_of::<Span>()),
            Self::Shared(rc) => {
                rc.len().saturating_mul(std::mem::size_of::<Span>()) / Rc::strong_count(rc)
            }
        }
    }

    /// Retained heap bytes deduplicating shared `Rc<[Span]>` allocations through `seen`.
    #[inline]
    pub(crate) fn retained_bytes(&self, seen: &mut crate::runtime::HashSet<usize>) -> usize {
        match self {
            Self::Empty => 0,
            Self::Owned(b) => b.len().saturating_mul(std::mem::size_of::<Span>()),
            Self::Shared(rc) => {
                let rc_hdr = 2 * std::mem::size_of::<usize>();
                if Rc::strong_count(rc) == 1
                    || seen.insert((Rc::as_ptr(rc) as *const Span).addr())
                {
                    rc_hdr.saturating_add(rc.len().saturating_mul(std::mem::size_of::<Span>()))
                } else {
                    0
                }
            }
        }
    }

    /// Whether these spans are backed by a shared `Rc<[Span]>`.
    #[inline]
    pub fn is_shared(&self) -> bool { matches!(self, Self::Shared(_)) }

    /// Returns the underlying `Rc<[Span]>` when [`Self::Shared`].
    #[inline]
    pub fn as_shared(&self) -> Option<&Rc<[Span]>> {
        match self {
            Self::Shared(rc) => Some(rc),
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

impl Borrow<[Span]> for SharedSpans {
    #[inline(always)]
    fn borrow(&self) -> &[Span] { self.as_slice() }
}

impl PartialEq for SharedSpans {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        if let (Self::Shared(a), Self::Shared(b)) = (self, other)
            && Rc::ptr_eq(a, b)
        {
            return true;
        }
        self.as_slice() == other.as_slice()
    }
}

impl PartialEq<[Span]> for SharedSpans {
    #[inline]
    fn eq(&self, other: &[Span]) -> bool { self.as_slice() == other }
}
impl PartialEq<&[Span]> for SharedSpans {
    #[inline]
    fn eq(&self, other: &&[Span]) -> bool { self.as_slice() == *other }
}
impl PartialEq<Vec<Span>> for SharedSpans {
    #[inline]
    fn eq(&self, other: &Vec<Span>) -> bool { self.as_slice() == other.as_slice() }
}
impl PartialEq<SharedSpans> for [Span] {
    #[inline]
    fn eq(&self, other: &SharedSpans) -> bool { self == other.as_slice() }
}
impl PartialEq<SharedSpans> for &[Span] {
    #[inline]
    fn eq(&self, other: &SharedSpans) -> bool { *self == other.as_slice() }
}
impl PartialEq<SharedSpans> for Vec<Span> {
    #[inline]
    fn eq(&self, other: &SharedSpans) -> bool { self.as_slice() == other.as_slice() }
}

impl fmt::Debug for SharedSpans {
    #[inline]
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.as_slice(), f)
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

/// Whether every span in `spans` is non-empty (`start < end`) and pairwise sorted and disjoint.
#[inline]
pub(crate) fn spans_already_flat(spans: &[Span]) -> bool {
    spans.iter().all(|s| s.start < s.end)
        && spans.windows(2).all(|w| w[0].end <= w[1].start)
}