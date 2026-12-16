//! Safe inline-buffered vector for `Default + Copy` elements.

use alloc::vec::Vec;
use core::borrow::{Borrow, BorrowMut};
use core::cmp::Ordering;
use core::fmt;
use core::hash::{Hash, Hasher};
use core::ops::{Deref, DerefMut};

use crate::{TryReserveError, capacity_overflow};

mod iter;

pub use iter::SmallVecIntoIter;

#[derive(Clone)]
enum SmallVecRepr<T, const N: usize> {
    Inline { buf: [T; N], len: usize },
    Heap(Vec<T>),
}

/// Vector storing up to `N` `Default + Copy` elements inline before spilling to
/// a heap-allocated `Vec<T>`.
///
/// Because elements are stored in a plain `[T; N]` array, [`SmallVec`] exposes
/// contiguous `&[T]` and `&mut [T]` slices via [`Deref`], [`DerefMut`],
/// [`Self::as_slice`], and [`Self::as_mut_slice`] with zero `unsafe` code. For
/// non-`Copy` or non-`Default` elements, use [`crate::SmallBuf`].
#[derive(Clone)]
pub struct SmallVec<T, const N: usize>(SmallVecRepr<T, N>);

impl<T, const N: usize> SmallVec<T, N> {
    /// Returns the number of elements stored inline before spilling to the heap.
    #[inline]
    #[must_use]
    pub const fn inline_capacity() -> usize {
        N
    }

    /// Wraps an existing heap-allocated `Vec<T>` without copying.
    #[inline]
    #[must_use]
    pub const fn from_vec(vec: Vec<T>) -> Self {
        Self(SmallVecRepr::Heap(vec))
    }

    /// Returns the number of elements currently stored.
    #[inline]
    #[must_use]
    pub fn len(&self) -> usize {
        match &self.0 {
            SmallVecRepr::Inline { len, .. } => *len,
            SmallVecRepr::Heap(vec) => vec.len(),
        }
    }

    /// Returns `true` if no elements are stored.
    #[inline]
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Returns the total capacity without reallocating (`N` while inline).
    #[inline]
    #[must_use]
    pub fn capacity(&self) -> usize {
        match &self.0 {
            SmallVecRepr::Inline { .. } => N,
            SmallVecRepr::Heap(vec) => vec.capacity(),
        }
    }

    /// Returns `true` if storage has spilled onto the heap.
    #[inline]
    #[must_use]
    pub fn spilled(&self) -> bool {
        matches!(self.0, SmallVecRepr::Heap(_))
    }

    /// Extracts a slice containing all stored elements.
    #[inline]
    #[must_use]
    pub fn as_slice(&self) -> &[T] {
        match &self.0 {
            SmallVecRepr::Inline { buf, len } => &buf[..*len],
            SmallVecRepr::Heap(vec) => vec.as_slice(),
        }
    }

    /// Extracts a mutable slice containing all stored elements.
    #[inline]
    #[must_use]
    pub fn as_mut_slice(&mut self) -> &mut [T] {
        match &mut self.0 {
            SmallVecRepr::Inline { buf, len } => &mut buf[..*len],
            SmallVecRepr::Heap(vec) => vec.as_mut_slice(),
        }
    }

    /// Removes all elements while keeping current inline or heap capacity.
    #[inline]
    pub fn clear(&mut self) {
        match &mut self.0 {
            SmallVecRepr::Inline { len, .. } => *len = 0,
            SmallVecRepr::Heap(vec) => vec.clear(),
        }
    }

    /// Shortens the vector, keeping the first `new_len` elements.
    #[inline]
    pub fn truncate(&mut self, new_len: usize) {
        match &mut self.0 {
            SmallVecRepr::Inline { len, .. } => {
                if new_len < *len {
                    *len = new_len;
                }
            }
            SmallVecRepr::Heap(vec) => vec.truncate(new_len),
        }
    }
}

impl<T: Copy, const N: usize> SmallVec<T, N> {
    /// Wraps a full inline array without allocating.
    #[inline]
    #[must_use]
    pub const fn from_array(buf: [T; N]) -> Self {
        Self(SmallVecRepr::Inline { buf, len: N })
    }
}

impl<T: Default + Copy, const N: usize> SmallVec<T, N> {
    /// Creates an empty [`SmallVec`] using inline storage.
    #[inline]
    #[must_use]
    pub fn new() -> Self {
        Self(SmallVecRepr::Inline {
            buf: [T::default(); N],
            len: 0,
        })
    }

    /// Creates an empty [`SmallVec`] able to hold at least `capacity` elements
    /// without reallocating, staying inline when `capacity <= N`.
    #[inline]
    #[must_use]
    pub fn with_capacity(capacity: usize) -> Self {
        if capacity <= N {
            Self::new()
        } else {
            Self(SmallVecRepr::Heap(Vec::with_capacity(capacity)))
        }
    }

    /// Appends `value` to the back, spilling to the heap if inline storage is
    /// full.
    #[inline]
    pub fn push(&mut self, value: T) {
        match &mut self.0 {
            SmallVecRepr::Inline { buf, len } if *len < N => {
                buf[*len] = value;
                *len += 1;
            }
            SmallVecRepr::Heap(vec) => vec.push(value),
            SmallVecRepr::Inline { .. } => self.grow_and_push(value),
        }
    }

    #[cold]
    #[inline(never)]
    fn grow_and_push(&mut self, value: T) {
        let cap = N.saturating_mul(2).max(4);
        let mut vec = Vec::with_capacity(cap);
        vec.extend_from_slice(self.as_slice());
        vec.push(value);
        self.0 = SmallVecRepr::Heap(vec);
    }

    /// Removes and returns the last element, or `None` if empty.
    #[inline]
    pub fn pop(&mut self) -> Option<T> {
        match &mut self.0 {
            SmallVecRepr::Inline { buf, len } => {
                if *len == 0 {
                    None
                } else {
                    *len -= 1;
                    Some(buf[*len])
                }
            }
            SmallVecRepr::Heap(vec) => vec.pop(),
        }
    }

    /// Inserts `element` at `index`, shifting elements after it to the right.
    #[track_caller]
    pub fn insert(&mut self, index: usize, element: T) {
        match &mut self.0 {
            SmallVecRepr::Inline { buf, len } => {
                assert!(
                    index <= *len,
                    "insertion index (is {index}) should be <= len (is {})",
                    *len
                );
                if *len < N {
                    buf.copy_within(index..*len, index + 1);
                    buf[index] = element;
                    *len += 1;
                } else {
                    let cap = N.saturating_mul(2).max(4);
                    let mut vec = Vec::with_capacity(cap);
                    vec.extend_from_slice(&buf[..index]);
                    vec.push(element);
                    vec.extend_from_slice(&buf[index..*len]);
                    self.0 = SmallVecRepr::Heap(vec);
                }
            }
            SmallVecRepr::Heap(vec) => vec.insert(index, element),
        }
    }

    /// Removes and returns the element at `index`, preserving order.
    #[track_caller]
    pub fn remove(&mut self, index: usize) -> T {
        match &mut self.0 {
            SmallVecRepr::Inline { buf, len } => {
                assert!(
                    index < *len,
                    "removal index (is {index}) should be < len (is {})",
                    *len
                );
                let removed = buf[index];
                buf.copy_within(index + 1..*len, index);
                *len -= 1;
                removed
            }
            SmallVecRepr::Heap(vec) => vec.remove(index),
        }
    }

    /// Removes and returns the element at `index`, swapping the last element
    /// into its slot in `O(1)` time.
    #[track_caller]
    pub fn swap_remove(&mut self, index: usize) -> T {
        match &mut self.0 {
            SmallVecRepr::Inline { buf, len } => {
                assert!(
                    index < *len,
                    "swap_remove index (is {index}) should be < len (is {})",
                    *len
                );
                *len -= 1;
                let removed = buf[index];
                buf[index] = buf[*len];
                removed
            }
            SmallVecRepr::Heap(vec) => vec.swap_remove(index),
        }
    }

    /// Appends all elements from `other`, spilling at most once if needed.
    #[inline]
    pub fn extend_from_slice(&mut self, other: &[T]) {
        if other.is_empty() {
            return;
        }
        match &mut self.0 {
            SmallVecRepr::Inline { buf, len } => {
                let needed = len
                    .checked_add(other.len())
                    .expect("SmallVec capacity overflow");
                if needed <= N {
                    buf[*len..needed].copy_from_slice(other);
                    *len = needed;
                } else {
                    let cap = needed.max(N.saturating_mul(2)).max(4);
                    let mut vec = Vec::with_capacity(cap);
                    vec.extend_from_slice(&buf[..*len]);
                    vec.extend_from_slice(other);
                    self.0 = SmallVecRepr::Heap(vec);
                }
            }
            SmallVecRepr::Heap(vec) => vec.extend_from_slice(other),
        }
    }

    /// Reserves capacity for at least `additional` more elements.
    #[track_caller]
    pub fn reserve(&mut self, additional: usize) {
        if let Err(err) = self.try_reserve(additional) {
            panic!("SmallVec allocation failed: {err}");
        }
    }

    /// Fallibly reserves capacity for at least `additional` more elements.
    pub fn try_reserve(&mut self, additional: usize) -> Result<(), TryReserveError> {
        match &mut self.0 {
            SmallVecRepr::Inline { buf, len } => {
                let needed = len.checked_add(additional).ok_or_else(capacity_overflow)?;
                if needed <= N {
                    return Ok(());
                }
                let mut vec = Vec::new();
                vec.try_reserve(needed)?;
                vec.extend_from_slice(&buf[..*len]);
                self.0 = SmallVecRepr::Heap(vec);
                Ok(())
            }
            SmallVecRepr::Heap(vec) => vec.try_reserve(additional),
        }
    }

    /// Retains only the elements specified by `f`.
    pub fn retain<F: FnMut(&T) -> bool>(&mut self, mut f: F) {
        self.retain_mut(|item| f(item));
    }

    /// Retains only the elements specified by `f`, passing mutable references.
    ///
    /// If `f` panics, an unwind guard shifts the unvisited suffix back beside
    /// the compacted kept prefix and updates `len` so no element is duplicated.
    pub fn retain_mut<F: FnMut(&mut T) -> bool>(&mut self, mut f: F) {
        struct RetainGuard<'a, T: Copy> {
            buf: &'a mut [T],
            len: &'a mut usize,
            read: usize,
            write: usize,
            orig_len: usize,
        }
        impl<T: Copy> Drop for RetainGuard<'_, T> {
            fn drop(&mut self) {
                if self.write != self.read && self.read < self.orig_len {
                    self.buf.copy_within(self.read..self.orig_len, self.write);
                }
                *self.len = self.write + (self.orig_len - self.read);
            }
        }
        match &mut self.0 {
            SmallVecRepr::Inline { buf, len } => {
                let orig_len = core::mem::replace(len, 0);
                let mut guard = RetainGuard {
                    buf,
                    len,
                    read: 0,
                    write: 0,
                    orig_len,
                };
                while guard.read < guard.orig_len {
                    let keep = f(&mut guard.buf[guard.read]);
                    let idx = guard.read;
                    guard.read += 1;
                    if keep {
                        if guard.write != idx {
                            guard.buf[guard.write] = guard.buf[idx];
                        }
                        guard.write += 1;
                    }
                }
            }
            SmallVecRepr::Heap(vec) => vec.retain_mut(f),
        }
    }

    /// Converts this vector into a `Vec<T>`, reusing the allocation if already
    /// spilled.
    #[inline]
    #[must_use]
    pub fn into_vec(self) -> Vec<T> {
        match self.0 {
            SmallVecRepr::Inline { buf, len } => buf[..len].to_vec(),
            SmallVecRepr::Heap(vec) => vec,
        }
    }
}

impl<T: Default + Copy, const N: usize> Default for SmallVec<T, N> {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl<T, const N: usize> Deref for SmallVec<T, N> {
    type Target = [T];

    #[inline]
    fn deref(&self) -> &[T] {
        self.as_slice()
    }
}

impl<T, const N: usize> DerefMut for SmallVec<T, N> {
    #[inline]
    fn deref_mut(&mut self) -> &mut [T] {
        self.as_mut_slice()
    }
}

impl<T, const N: usize> AsRef<[T]> for SmallVec<T, N> {
    #[inline]
    fn as_ref(&self) -> &[T] {
        self.as_slice()
    }
}

impl<T, const N: usize> AsMut<[T]> for SmallVec<T, N> {
    #[inline]
    fn as_mut(&mut self) -> &mut [T] {
        self.as_mut_slice()
    }
}

impl<T, const N: usize> Borrow<[T]> for SmallVec<T, N> {
    #[inline]
    fn borrow(&self) -> &[T] {
        self.as_slice()
    }
}

impl<T, const N: usize> BorrowMut<[T]> for SmallVec<T, N> {
    #[inline]
    fn borrow_mut(&mut self) -> &mut [T] {
        self.as_mut_slice()
    }
}

impl<T: fmt::Debug, const N: usize> fmt::Debug for SmallVec<T, N> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.as_slice(), f)
    }
}

impl<T: PartialEq, const N: usize> PartialEq for SmallVec<T, N> {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl<T: Eq, const N: usize> Eq for SmallVec<T, N> {}

impl<T: PartialEq, const N: usize> PartialEq<[T]> for SmallVec<T, N> {
    #[inline]
    fn eq(&self, other: &[T]) -> bool {
        self.as_slice() == other
    }
}

impl<T: PartialEq, const N: usize> PartialEq<&[T]> for SmallVec<T, N> {
    #[inline]
    fn eq(&self, other: &&[T]) -> bool {
        self.as_slice() == *other
    }
}

impl<T: PartialEq, const N: usize, const M: usize> PartialEq<[T; M]> for SmallVec<T, N> {
    #[inline]
    fn eq(&self, other: &[T; M]) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl<T: PartialEq, const N: usize> PartialEq<Vec<T>> for SmallVec<T, N> {
    #[inline]
    fn eq(&self, other: &Vec<T>) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl<T: PartialOrd, const N: usize> PartialOrd for SmallVec<T, N> {
    #[inline]
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        self.as_slice().partial_cmp(other.as_slice())
    }
}

impl<T: Ord, const N: usize> Ord for SmallVec<T, N> {
    #[inline]
    fn cmp(&self, other: &Self) -> Ordering {
        self.as_slice().cmp(other.as_slice())
    }
}

impl<T: Hash, const N: usize> Hash for SmallVec<T, N> {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.as_slice().hash(state);
    }
}

impl<T, const N: usize> From<Vec<T>> for SmallVec<T, N> {
    #[inline]
    fn from(vec: Vec<T>) -> Self {
        Self::from_vec(vec)
    }
}

impl<T: Copy, const N: usize> From<[T; N]> for SmallVec<T, N> {
    #[inline]
    fn from(buf: [T; N]) -> Self {
        Self::from_array(buf)
    }
}

impl<T: Default + Copy, const N: usize> From<&[T]> for SmallVec<T, N> {
    #[inline]
    fn from(slice: &[T]) -> Self {
        let mut out = Self::with_capacity(slice.len());
        out.extend_from_slice(slice);
        out
    }
}

impl<T: Default + Copy, const N: usize> Extend<T> for SmallVec<T, N> {
    fn extend<I: IntoIterator<Item = T>>(&mut self, iter: I) {
        let iter = iter.into_iter();
        let (lower, _) = iter.size_hint();
        if lower > 0 {
            self.reserve(lower);
        }
        for item in iter {
            self.push(item);
        }
    }
}

impl<T: Default + Copy, const N: usize> FromIterator<T> for SmallVec<T, N> {
    fn from_iter<I: IntoIterator<Item = T>>(iter: I) -> Self {
        let iter = iter.into_iter();
        let (lower, _) = iter.size_hint();
        let mut out = Self::with_capacity(lower);
        out.extend(iter);
        out
    }
}
