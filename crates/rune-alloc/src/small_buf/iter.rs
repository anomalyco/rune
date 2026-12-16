//! Iterators for [`super::SmallBuf`].

use alloc::vec;
use core::iter::FusedIterator;
use core::slice;

use super::{SmallBuf, SmallBufRepr};

enum SmallBufIterRepr<'a, T> {
    Inline(slice::Iter<'a, Option<T>>),
    Heap(slice::Iter<'a, T>),
}

/// Shared-reference iterator over a [`SmallBuf`].
pub struct SmallBufIter<'a, T>(SmallBufIterRepr<'a, T>);

impl<'a, T> SmallBufIter<'a, T> {
    #[inline]
    pub(super) fn inline(iter: slice::Iter<'a, Option<T>>) -> Self {
        Self(SmallBufIterRepr::Inline(iter))
    }

    #[inline]
    pub(super) fn heap(iter: slice::Iter<'a, T>) -> Self {
        Self(SmallBufIterRepr::Heap(iter))
    }
}

impl<T> Clone for SmallBufIter<'_, T> {
    #[inline]
    fn clone(&self) -> Self {
        match &self.0 {
            SmallBufIterRepr::Inline(iter) => Self(SmallBufIterRepr::Inline(iter.clone())),
            SmallBufIterRepr::Heap(iter) => Self(SmallBufIterRepr::Heap(iter.clone())),
        }
    }
}

impl<'a, T> Iterator for SmallBufIter<'a, T> {
    type Item = &'a T;

    #[inline]
    fn next(&mut self) -> Option<&'a T> {
        match &mut self.0 {
            SmallBufIterRepr::Inline(iter) => iter.next().and_then(Option::as_ref),
            SmallBufIterRepr::Heap(iter) => iter.next(),
        }
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        match &self.0 {
            SmallBufIterRepr::Inline(iter) => iter.size_hint(),
            SmallBufIterRepr::Heap(iter) => iter.size_hint(),
        }
    }
}

impl<'a, T> DoubleEndedIterator for SmallBufIter<'a, T> {
    #[inline]
    fn next_back(&mut self) -> Option<&'a T> {
        match &mut self.0 {
            SmallBufIterRepr::Inline(iter) => iter.next_back().and_then(Option::as_ref),
            SmallBufIterRepr::Heap(iter) => iter.next_back(),
        }
    }
}

impl<T> ExactSizeIterator for SmallBufIter<'_, T> {}
impl<T> FusedIterator for SmallBufIter<'_, T> {}

enum SmallBufIterMutRepr<'a, T> {
    Inline(slice::IterMut<'a, Option<T>>),
    Heap(slice::IterMut<'a, T>),
}

/// Mutable-reference iterator over a [`SmallBuf`].
pub struct SmallBufIterMut<'a, T>(SmallBufIterMutRepr<'a, T>);

impl<'a, T> SmallBufIterMut<'a, T> {
    #[inline]
    pub(super) fn inline(iter: slice::IterMut<'a, Option<T>>) -> Self {
        Self(SmallBufIterMutRepr::Inline(iter))
    }

    #[inline]
    pub(super) fn heap(iter: slice::IterMut<'a, T>) -> Self {
        Self(SmallBufIterMutRepr::Heap(iter))
    }
}

impl<'a, T> Iterator for SmallBufIterMut<'a, T> {
    type Item = &'a mut T;

    #[inline]
    fn next(&mut self) -> Option<&'a mut T> {
        match &mut self.0 {
            SmallBufIterMutRepr::Inline(iter) => iter.next().and_then(Option::as_mut),
            SmallBufIterMutRepr::Heap(iter) => iter.next(),
        }
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        match &self.0 {
            SmallBufIterMutRepr::Inline(iter) => iter.size_hint(),
            SmallBufIterMutRepr::Heap(iter) => iter.size_hint(),
        }
    }
}

impl<'a, T> DoubleEndedIterator for SmallBufIterMut<'a, T> {
    #[inline]
    fn next_back(&mut self) -> Option<&'a mut T> {
        match &mut self.0 {
            SmallBufIterMutRepr::Inline(iter) => iter.next_back().and_then(Option::as_mut),
            SmallBufIterMutRepr::Heap(iter) => iter.next_back(),
        }
    }
}

impl<T> ExactSizeIterator for SmallBufIterMut<'_, T> {}
impl<T> FusedIterator for SmallBufIterMut<'_, T> {}

enum SmallBufIntoIterRepr<T, const N: usize> {
    Inline {
        buf: [Option<T>; N],
        start: usize,
        end: usize,
    },
    Heap(vec::IntoIter<T>),
}

/// Owning iterator produced by [`SmallBuf::into_iter`].
pub struct SmallBufIntoIter<T, const N: usize>(SmallBufIntoIterRepr<T, N>);

impl<T, const N: usize> Iterator for SmallBufIntoIter<T, N> {
    type Item = T;

    #[inline]
    fn next(&mut self) -> Option<T> {
        match &mut self.0 {
            SmallBufIntoIterRepr::Inline { buf, start, end } => {
                if *start == *end {
                    None
                } else {
                    let item = buf[*start].take();
                    *start += 1;
                    item
                }
            }
            SmallBufIntoIterRepr::Heap(iter) => iter.next(),
        }
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        match &self.0 {
            SmallBufIntoIterRepr::Inline { start, end, .. } => {
                let rem = *end - *start;
                (rem, Some(rem))
            }
            SmallBufIntoIterRepr::Heap(iter) => iter.size_hint(),
        }
    }
}

impl<T, const N: usize> DoubleEndedIterator for SmallBufIntoIter<T, N> {
    #[inline]
    fn next_back(&mut self) -> Option<T> {
        match &mut self.0 {
            SmallBufIntoIterRepr::Inline { buf, start, end } => {
                if *start == *end {
                    None
                } else {
                    *end -= 1;
                    buf[*end].take()
                }
            }
            SmallBufIntoIterRepr::Heap(iter) => iter.next_back(),
        }
    }
}

impl<T, const N: usize> ExactSizeIterator for SmallBufIntoIter<T, N> {}
impl<T, const N: usize> FusedIterator for SmallBufIntoIter<T, N> {}

impl<T, const N: usize> IntoIterator for SmallBuf<T, N> {
    type Item = T;
    type IntoIter = SmallBufIntoIter<T, N>;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        match self.0 {
            SmallBufRepr::Inline { buf, len } => SmallBufIntoIter(SmallBufIntoIterRepr::Inline {
                buf,
                start: 0,
                end: len,
            }),
            SmallBufRepr::Heap(vec) => SmallBufIntoIter(SmallBufIntoIterRepr::Heap(vec.into_iter())),
        }
    }
}

impl<'a, T, const N: usize> IntoIterator for &'a SmallBuf<T, N> {
    type Item = &'a T;
    type IntoIter = SmallBufIter<'a, T>;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl<'a, T, const N: usize> IntoIterator for &'a mut SmallBuf<T, N> {
    type Item = &'a mut T;
    type IntoIter = SmallBufIterMut<'a, T>;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.iter_mut()
    }
}
