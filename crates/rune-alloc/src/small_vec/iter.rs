//! Iterators for [`super::SmallVec`].

use alloc::vec;
use core::iter::FusedIterator;
use core::slice;

use super::{SmallVec, SmallVecRepr};

enum SmallVecIntoIterRepr<T, const N: usize> {
    Inline {
        buf: [T; N],
        start: usize,
        end: usize,
    },
    Heap(vec::IntoIter<T>),
}

/// Owning iterator produced by [`SmallVec::into_iter`].
pub struct SmallVecIntoIter<T, const N: usize>(SmallVecIntoIterRepr<T, N>);

impl<T: Copy, const N: usize> Iterator for SmallVecIntoIter<T, N> {
    type Item = T;

    #[inline]
    fn next(&mut self) -> Option<T> {
        match &mut self.0 {
            SmallVecIntoIterRepr::Inline { buf, start, end } => {
                if *start == *end {
                    None
                } else {
                    let item = buf[*start];
                    *start += 1;
                    Some(item)
                }
            }
            SmallVecIntoIterRepr::Heap(iter) => iter.next(),
        }
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        match &self.0 {
            SmallVecIntoIterRepr::Inline { start, end, .. } => {
                let rem = *end - *start;
                (rem, Some(rem))
            }
            SmallVecIntoIterRepr::Heap(iter) => iter.size_hint(),
        }
    }
}

impl<T: Copy, const N: usize> DoubleEndedIterator for SmallVecIntoIter<T, N> {
    #[inline]
    fn next_back(&mut self) -> Option<T> {
        match &mut self.0 {
            SmallVecIntoIterRepr::Inline { buf, start, end } => {
                if *start == *end {
                    None
                } else {
                    *end -= 1;
                    Some(buf[*end])
                }
            }
            SmallVecIntoIterRepr::Heap(iter) => iter.next_back(),
        }
    }
}

impl<T: Copy, const N: usize> ExactSizeIterator for SmallVecIntoIter<T, N> {}
impl<T: Copy, const N: usize> FusedIterator for SmallVecIntoIter<T, N> {}

impl<T: Copy, const N: usize> IntoIterator for SmallVec<T, N> {
    type Item = T;
    type IntoIter = SmallVecIntoIter<T, N>;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        match self.0 {
            SmallVecRepr::Inline { buf, len } => SmallVecIntoIter(SmallVecIntoIterRepr::Inline {
                buf,
                start: 0,
                end: len,
            }),
            SmallVecRepr::Heap(vec) => SmallVecIntoIter(SmallVecIntoIterRepr::Heap(vec.into_iter())),
        }
    }
}

impl<'a, T, const N: usize> IntoIterator for &'a SmallVec<T, N> {
    type Item = &'a T;
    type IntoIter = slice::Iter<'a, T>;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.as_slice().iter()
    }
}

impl<'a, T, const N: usize> IntoIterator for &'a mut SmallVec<T, N> {
    type Item = &'a mut T;
    type IntoIter = slice::IterMut<'a, T>;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.as_mut_slice().iter_mut()
    }
}
