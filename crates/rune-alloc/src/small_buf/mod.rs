//! Safe inline-buffered vector for arbitrary (non-`Copy`, non-`Default`) types.

use alloc::vec::Vec;
use core::fmt;
use core::hash::{Hash, Hasher};
use core::ops::{Index, IndexMut};

use crate::{TryReserveError, capacity_overflow};

mod iter;

pub use iter::{SmallBufIntoIter, SmallBufIter, SmallBufIterMut};

enum SmallBufRepr<T, const N: usize> {
    /// Invariant: slots `0..len` are `Some(_)`. Slots `len..N` are `None`
    /// except potentially if a user callback panicked mid-`retain`, so all
    /// reads and spills restrict themselves to `&buf[..len]`.
    Inline { buf: [Option<T>; N], len: usize },
    Heap(Vec<T>),
}

/// Inline-buffered vector storing up to `N` arbitrary elements in
/// `[Option<T>; N]` before spilling to `Vec<T>`, requiring neither `Copy` nor
/// `Default` and zero `unsafe` code.
///
/// Because inline elements carry an `Option` discriminant, `SmallBuf` does not
/// implement `Deref<Target = [T]>`. Access elements via [`Self::get`],
/// [`Self::get_mut`], [`Index`], [`Self::iter`], [`Self::iter_mut`], or call
/// [`Self::make_slice`] / [`Self::make_mut_slice`] to spill once when a
/// contiguous slice is required.
pub struct SmallBuf<T, const N: usize>(SmallBufRepr<T, N>);

impl<T, const N: usize> SmallBuf<T, N> {
    /// Creates an empty [`SmallBuf`] in inline storage without allocating.
    #[inline]
    #[must_use]
    pub const fn new() -> Self {
        Self(SmallBufRepr::Inline {
            buf: [const { None }; N],
            len: 0,
        })
    }

    /// Returns the number of elements stored inline before spilling to the heap.
    #[inline]
    #[must_use]
    pub const fn inline_capacity() -> usize {
        N
    }

    /// Creates an empty [`SmallBuf`] able to hold at least `capacity` elements
    /// without reallocating, staying inline when `capacity <= N`.
    #[inline]
    #[must_use]
    pub fn with_capacity(capacity: usize) -> Self {
        if capacity <= N {
            Self::new()
        } else {
            Self(SmallBufRepr::Heap(Vec::with_capacity(capacity)))
        }
    }

    /// Wraps an existing heap-allocated `Vec<T>` without moving elements.
    #[inline]
    #[must_use]
    pub const fn from_vec(vec: Vec<T>) -> Self {
        Self(SmallBufRepr::Heap(vec))
    }

    /// Returns the number of elements currently stored.
    #[inline]
    #[must_use]
    pub fn len(&self) -> usize {
        match &self.0 {
            SmallBufRepr::Inline { len, .. } => *len,
            SmallBufRepr::Heap(vec) => vec.len(),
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
            SmallBufRepr::Inline { .. } => N,
            SmallBufRepr::Heap(vec) => vec.capacity(),
        }
    }

    /// Returns `true` if storage has spilled onto the heap.
    #[inline]
    #[must_use]
    pub fn spilled(&self) -> bool {
        matches!(self.0, SmallBufRepr::Heap(_))
    }

    /// Returns a shared reference to the element at `index`, if in bounds.
    #[inline]
    #[must_use]
    pub fn get(&self, index: usize) -> Option<&T> {
        match &self.0 {
            SmallBufRepr::Inline { buf, len } if index < *len => buf[index].as_ref(),
            SmallBufRepr::Inline { .. } => None,
            SmallBufRepr::Heap(vec) => vec.get(index),
        }
    }

    /// Returns a mutable reference to the element at `index`, if in bounds.
    #[inline]
    #[must_use]
    pub fn get_mut(&mut self, index: usize) -> Option<&mut T> {
        match &mut self.0 {
            SmallBufRepr::Inline { buf, len } if index < *len => buf[index].as_mut(),
            SmallBufRepr::Inline { .. } => None,
            SmallBufRepr::Heap(vec) => vec.get_mut(index),
        }
    }

    /// Returns a shared reference to the first element, if any.
    #[inline]
    #[must_use]
    pub fn first(&self) -> Option<&T> {
        self.get(0)
    }

    /// Returns a shared reference to the last element, if any.
    #[inline]
    #[must_use]
    pub fn last(&self) -> Option<&T> {
        let len = self.len();
        len.checked_sub(1).and_then(|idx| self.get(idx))
    }

    /// Appends `value` to the back, spilling to the heap if inline storage is
    /// full.
    #[inline]
    pub fn push(&mut self, value: T) {
        match &mut self.0 {
            SmallBufRepr::Inline { buf, len } if *len < N => {
                buf[*len] = Some(value);
                *len += 1;
            }
            SmallBufRepr::Heap(vec) => vec.push(value),
            SmallBufRepr::Inline { .. } => self.grow_and_push(value),
        }
    }

    #[cold]
    #[inline(never)]
    fn grow_and_push(&mut self, value: T) {
        if let SmallBufRepr::Inline { buf, len } = &mut self.0 {
            let vec = spill_and_push_inline(buf, len, value);
            self.0 = SmallBufRepr::Heap(vec);
        }
    }

    /// Removes and returns the last element, or `None` if empty.
    #[inline]
    pub fn pop(&mut self) -> Option<T> {
        match &mut self.0 {
            SmallBufRepr::Inline { buf, len } => {
                if *len == 0 {
                    None
                } else {
                    *len -= 1;
                    buf[*len].take()
                }
            }
            SmallBufRepr::Heap(vec) => vec.pop(),
        }
    }

    /// Removes and returns the element at `index`, preserving order.
    #[inline]
    #[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
    pub fn remove(&mut self, index: usize) -> T {
        match &mut self.0 {
            SmallBufRepr::Inline { buf, len } => remove_inline(buf, len, index),
            SmallBufRepr::Heap(vec) => vec.remove(index),
        }
    }

    /// Removes and returns the element at `index`, swapping the last element
    /// into its slot in `O(1)` time.
    #[inline]
    #[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
    pub fn swap_remove(&mut self, index: usize) -> T {
        match &mut self.0 {
            SmallBufRepr::Inline { buf, len } => swap_remove_inline(buf, len, index),
            SmallBufRepr::Heap(vec) => vec.swap_remove(index),
        }
    }

    /// Drops all elements while keeping current inline or heap capacity.
    ///
    /// If an element's `Drop` implementation panics, an unwind guard drops all
    /// remaining trailing elements and leaves `len == 0` so no `Some` element
    /// is stranded outside `0..len`.
    #[inline]
    pub fn clear(&mut self) {
        self.truncate(0);
    }

    /// Shortens the buffer, keeping the first `new_len` elements and dropping
    /// the rest.
    ///
    /// If an element's `Drop` implementation panics, an unwind guard drops all
    /// remaining trailing elements in `new_len..old_len` and leaves
    /// `len == new_len` so no `Some` element is stranded outside `0..len`.
    #[inline]
    pub fn truncate(&mut self, new_len: usize) {
        match &mut self.0 {
            SmallBufRepr::Inline { buf, len } if new_len < *len => {
                truncate_inline(buf, len, new_len);
            }
            SmallBufRepr::Inline { .. } => {}
            SmallBufRepr::Heap(vec) => vec.truncate(new_len),
        }
    }

    /// Reserves capacity for at least `additional` more elements.
    #[inline]
    #[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
    pub fn reserve(&mut self, additional: usize) {
        if let Err(err) = self.try_reserve(additional) {
            alloc_failed(err);
        }
    }

    /// Fallibly reserves capacity for at least `additional` more elements.
    #[inline]
    pub fn try_reserve(&mut self, additional: usize) -> Result<(), TryReserveError> {
        match &mut self.0 {
            SmallBufRepr::Inline { len, .. } if additional <= N - *len => Ok(()),
            SmallBufRepr::Inline { buf, len } => {
                let vec = try_reserve_spill_inline(buf, len, additional)?;
                self.0 = SmallBufRepr::Heap(vec);
                Ok(())
            }
            SmallBufRepr::Heap(vec) => vec.try_reserve(additional),
        }
    }

    /// Retains only the elements specified by `f`.
    #[inline]
    pub fn retain<F: FnMut(&T) -> bool>(&mut self, mut f: F) {
        self.retain_mut(|item| f(item));
    }

    /// Retains only the elements specified by `f`, passing mutable references.
    ///
    /// If `f` or an element's `Drop` panics, an unwind guard compacts the
    /// remaining unvisited elements directly after the kept prefix and restores
    /// `len` so no `Some` element is stranded outside `0..len`.
    #[inline]
    pub fn retain_mut<F: FnMut(&mut T) -> bool>(&mut self, mut f: F) {
        match &mut self.0 {
            SmallBufRepr::Inline { buf, len } => retain_mut_inline(buf, len, &mut f),
            SmallBufRepr::Heap(vec) => retain_mut_heap(vec, &mut f),
        }
    }

    /// Returns an iterator over shared references to stored elements.
    #[inline]
    pub fn iter(&self) -> SmallBufIter<'_, T> {
        match &self.0 {
            SmallBufRepr::Inline { buf, len } => {
                SmallBufIter::inline(buf[..*len].iter())
            }
            SmallBufRepr::Heap(vec) => SmallBufIter::heap(vec.iter()),
        }
    }

    /// Returns an iterator over mutable references to stored elements.
    #[inline]
    pub fn iter_mut(&mut self) -> SmallBufIterMut<'_, T> {
        match &mut self.0 {
            SmallBufRepr::Inline { buf, len } => {
                SmallBufIterMut::inline(buf[..*len].iter_mut())
            }
            SmallBufRepr::Heap(vec) => SmallBufIterMut::heap(vec.iter_mut()),
        }
    }

    /// Returns a contiguous slice of all elements, spilling to the heap once if
    /// currently non-empty and inline. Returns `&[]` without allocating when
    /// empty.
    ///
    /// Prefer [`Self::with_slice`] when consuming the buffer to borrow up to 12
    /// inline elements on the stack without allocating.
    #[inline]
    pub fn make_slice(&mut self) -> &[T] {
        self.make_mut_slice()
    }

    /// Returns a contiguous mutable slice of all elements, spilling to the heap
    /// once if currently non-empty and inline. Returns `&mut []` without
    /// allocating when empty.
    pub fn make_mut_slice(&mut self) -> &mut [T] {
        if let SmallBufRepr::Inline { buf, len } = &mut self.0 {
            let count = *len;
            if count == 0 {
                return &mut [];
            }
            let vec = spill_inline_or_panic(buf, len, count);
            self.0 = SmallBufRepr::Heap(vec);
        }
        match &mut self.0 {
            SmallBufRepr::Heap(vec) => vec.as_mut_slice(),
            SmallBufRepr::Inline { .. } => unreachable!(),
        }
    }

    /// Consumes this buffer and passes a contiguous slice of its elements to
    /// `f`, avoiding heap allocation when inline with at most 12 elements.
    ///
    /// Larger inline buffers spill once via [`Self::into_vec`], and
    /// already-spilled buffers borrow their existing `Vec<T>` without copying.
    pub fn with_slice<R>(self, f: impl FnOnce(&[T]) -> R) -> R {
        macro_rules! dispatch {
            ($slice:expr, $f:ident, $([$($s:ident),+]),+ $(,)?) => {
                match $slice {
                    [] => return $f(&[]),
                    $([$($s),+] => match [$($s.take()),+] {
                        [$(Some($s)),+] => return $f(&[$($s),+]),
                        rest => {
                            let vec: Vec<T> = rest.into_iter().flatten().collect();
                            return $f(vec.as_slice());
                        }
                    },)+
                    _ => {}
                }
            };
        }
        match self.0 {
            SmallBufRepr::Heap(vec) => f(vec.as_slice()),
            SmallBufRepr::Inline { mut buf, len } => {
                dispatch!(
                    &mut buf[..len], f,
                    [a], [a, b], [a, b, c], [a, b, c, d],
                    [a, b, c, d, e], [a, b, c, d, e, g],
                    [a, b, c, d, e, g, h], [a, b, c, d, e, g, h, i],
                    [a, b, c, d, e, g, h, i, j], [a, b, c, d, e, g, h, i, j, k],
                    [a, b, c, d, e, g, h, i, j, k, l], [a, b, c, d, e, g, h, i, j, k, l, m],
                );
                let vec = Self(SmallBufRepr::Inline { buf, len }).into_vec();
                f(vec.as_slice())
            }
        }
    }

    /// Converts this buffer into a `Vec<T>`, reusing the allocation if already
    /// spilled.
    #[inline]
    #[must_use]
    pub fn into_vec(self) -> Vec<T> {
        match self.0 {
            SmallBufRepr::Inline { mut buf, len } => drain_into_vec(&mut buf[..len]),
            SmallBufRepr::Heap(vec) => vec,
        }
    }
}

impl<T: Clone, const N: usize> SmallBuf<T, N> {
    /// Clones and appends all elements from `other`, spilling at most once if
    /// needed.
    #[inline]
    pub fn extend_from_slice(&mut self, other: &[T]) {
        if let SmallBufRepr::Inline { buf, len } = &mut self.0 {
            let Some(vec) = extend_inline_or_spill(buf, len, other) else {
                return;
            };
            self.0 = SmallBufRepr::Heap(vec);
        }
        if let SmallBufRepr::Heap(vec) = &mut self.0 {
            vec.extend_from_slice(other);
        }
    }
}

impl<T, const N: usize> Default for SmallBuf<T, N> {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl<T: Clone, const N: usize> Clone for SmallBuf<T, N> {
    fn clone(&self) -> Self {
        match &self.0 {
            SmallBufRepr::Inline { buf, len } => {
                let mut dst = [const { None }; N];
                let out_len = clone_inline(&buf[..*len], &mut dst);
                Self(SmallBufRepr::Inline {
                    buf: dst,
                    len: out_len,
                })
            }
            SmallBufRepr::Heap(vec) => Self(SmallBufRepr::Heap(vec.clone())),
        }
    }
}

impl<T, const N: usize> Index<usize> for SmallBuf<T, N> {
    type Output = T;

    #[inline]
    #[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
    fn index(&self, index: usize) -> &T {
        let Some(item) = self.get(index) else {
            index_bounds_panic();
        };
        item
    }
}

impl<T, const N: usize> IndexMut<usize> for SmallBuf<T, N> {
    #[inline]
    #[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
    fn index_mut(&mut self, index: usize) -> &mut T {
        let Some(item) = self.get_mut(index) else {
            index_bounds_panic();
        };
        item
    }
}

impl<T: fmt::Debug, const N: usize> fmt::Debug for SmallBuf<T, N> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.iter()).finish()
    }
}

impl<T: PartialEq, const N: usize> PartialEq for SmallBuf<T, N> {
    fn eq(&self, other: &Self) -> bool {
        self.len() == other.len() && self.iter().eq(other.iter())
    }
}

impl<T: Eq, const N: usize> Eq for SmallBuf<T, N> {}

impl<T: Hash, const N: usize> Hash for SmallBuf<T, N> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.len().hash(state);
        for item in self.iter() {
            item.hash(state);
        }
    }
}

impl<T, const N: usize> From<Vec<T>> for SmallBuf<T, N> {
    #[inline]
    fn from(vec: Vec<T>) -> Self {
        Self::from_vec(vec)
    }
}

impl<T, const N: usize> Extend<T> for SmallBuf<T, N> {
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

impl<T, const N: usize> FromIterator<T> for SmallBuf<T, N> {
    fn from_iter<I: IntoIterator<Item = T>>(iter: I) -> Self {
        let iter = iter.into_iter();
        let (lower, _) = iter.size_hint();
        let mut out = Self::with_capacity(lower);
        out.extend(iter);
        out
    }
}

#[cold]
#[inline(never)]
#[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
fn alloc_failed(err: TryReserveError) -> ! {
    panic!("SmallBuf allocation failed: {err}");
}

#[cold]
#[inline(never)]
#[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
fn capacity_overflow_panic() -> ! {
    panic!("SmallBuf capacity overflow");
}

#[cold]
#[inline(never)]
#[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
fn index_bounds_panic() -> ! {
    panic!("SmallBuf index out of bounds");
}

#[cold]
#[inline(never)]
#[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
fn index_out_of_bounds(kind: &str, index: usize, len: usize) -> ! {
    panic!("{kind} index (is {index}) should be < len (is {len})");
}

#[cold]
#[inline(never)]
#[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
fn empty_active_slot() -> ! {
    panic!("SmallBuf active slot must be occupied");
}

#[cold]
#[inline(never)]
fn try_spill_inline<T>(
    buf: &mut [Option<T>],
    len: &mut usize,
    capacity: usize,
) -> Result<Vec<T>, TryReserveError> {
    let count = *len;
    let mut vec = Vec::new();
    vec.try_reserve(capacity.max(count))?;
    *len = 0;
    for slot in &mut buf[..count] {
        if let Some(item) = slot.take() {
            vec.push(item);
        }
    }
    Ok(vec)
}

#[cold]
#[inline(never)]
#[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
fn spill_inline_or_panic<T>(buf: &mut [Option<T>], len: &mut usize, capacity: usize) -> Vec<T> {
    match try_spill_inline(buf, len, capacity) {
        Ok(vec) => vec,
        Err(err) => alloc_failed(err),
    }
}

#[cold]
#[inline(never)]
fn spill_and_push_inline<T>(buf: &mut [Option<T>], len: &mut usize, value: T) -> Vec<T> {
    let cap = buf.len().saturating_mul(2).max(4);
    let mut vec = spill_inline_or_panic(buf, len, cap);
    vec.push(value);
    vec
}

#[cold]
#[inline(never)]
fn try_reserve_spill_inline<T>(
    buf: &mut [Option<T>],
    len: &mut usize,
    additional: usize,
) -> Result<Vec<T>, TryReserveError> {
    let needed = len.checked_add(additional).ok_or_else(capacity_overflow)?;
    try_spill_inline(buf, len, needed)
}

#[inline(never)]
#[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
fn remove_inline<T>(buf: &mut [Option<T>], len: &mut usize, index: usize) -> T {
    let old_len = *len;
    if index >= old_len {
        index_out_of_bounds("removal", index, old_len);
    }
    let Some(removed) = buf[index].take() else {
        empty_active_slot();
    };
    buf[index..old_len].rotate_left(1);
    *len = old_len - 1;
    removed
}

#[inline(never)]
#[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
fn swap_remove_inline<T>(buf: &mut [Option<T>], len: &mut usize, index: usize) -> T {
    let old_len = *len;
    if index >= old_len {
        index_out_of_bounds("swap_remove", index, old_len);
    }
    let last_idx = old_len - 1;
    *len = last_idx;
    let last = buf[last_idx].take();
    let removed = if index == last_idx {
        last
    } else {
        core::mem::replace(&mut buf[index], last)
    };
    let Some(item) = removed else {
        empty_active_slot();
    };
    item
}

#[inline(never)]
fn truncate_inline<T>(buf: &mut [Option<T>], len: &mut usize, new_len: usize) {
    struct TruncateGuard<'a, T> {
        slots: &'a mut [Option<T>],
        next: usize,
    }
    impl<T> Drop for TruncateGuard<'_, T> {
        fn drop(&mut self) {
            while self.next < self.slots.len() {
                let idx = self.next;
                self.next += 1;
                drop(self.slots[idx].take());
            }
        }
    }
    if new_len < *len {
        let old_len = core::mem::replace(len, new_len);
        let mut guard = TruncateGuard {
            slots: &mut buf[new_len..old_len],
            next: 0,
        };
        while guard.next < guard.slots.len() {
            let idx = guard.next;
            guard.next += 1;
            drop(guard.slots[idx].take());
        }
    }
}

#[inline(never)]
fn retain_mut_inline<T>(
    buf: &mut [Option<T>],
    len: &mut usize,
    f: &mut dyn FnMut(&mut T) -> bool,
) {
    struct RetainGuard<'a, T> {
        buf: &'a mut [Option<T>],
        len: &'a mut usize,
        read: usize,
        write: usize,
        orig_len: usize,
    }
    impl<T> Drop for RetainGuard<'_, T> {
        fn drop(&mut self) {
            while self.read < self.orig_len {
                if self.buf[self.read].is_some() {
                    if self.write != self.read {
                        self.buf.swap(self.write, self.read);
                    }
                    self.write += 1;
                }
                self.read += 1;
            }
            *self.len = self.write;
        }
    }
    let orig_len = core::mem::replace(len, 0);
    let mut guard = RetainGuard {
        buf,
        len,
        read: 0,
        write: 0,
        orig_len,
    };
    while guard.read < guard.orig_len {
        let keep = guard.buf[guard.read].as_mut().is_some_and(&mut *f);
        let idx = guard.read;
        guard.read += 1;
        if keep {
            if guard.write != idx {
                guard.buf.swap(guard.write, idx);
            }
            guard.write += 1;
        } else {
            let dropped = guard.buf[idx].take();
            drop(dropped);
        }
    }
}

#[inline(never)]
fn retain_mut_heap<T>(vec: &mut Vec<T>, f: &mut dyn FnMut(&mut T) -> bool) {
    vec.retain_mut(f);
}

#[inline(never)]
fn drain_into_vec<T>(slots: &mut [Option<T>]) -> Vec<T> {
    let mut vec = Vec::with_capacity(slots.len());
    for slot in slots {
        if let Some(item) = slot.take() {
            vec.push(item);
        }
    }
    vec
}

#[inline(never)]
fn extend_inline_or_spill<T: Clone>(
    buf: &mut [Option<T>],
    len: &mut usize,
    other: &[T],
) -> Option<Vec<T>> {
    if other.is_empty() {
        return None;
    }
    let Some(needed) = len.checked_add(other.len()) else {
        capacity_overflow_panic();
    };
    if needed <= buf.len() {
        for item in other {
            buf[*len] = Some(item.clone());
            *len += 1;
        }
        return None;
    }
    let spill_cap = needed.max(buf.len().saturating_mul(2)).max(4);
    Some(spill_inline_or_panic(buf, len, spill_cap))
}

#[inline(never)]
fn clone_inline<T: Clone>(src: &[Option<T>], dst: &mut [Option<T>]) -> usize {
    let mut len = 0;
    for slot in src {
        if let Some(item) = slot {
            dst[len] = Some(item.clone());
            len += 1;
        }
    }
    len
}

#[cfg(test)]
mod tests;
