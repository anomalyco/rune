use std::fmt;
use std::hash::{Hash, Hasher};
use std::ops::Deref;
use std::sync::Arc;

/// Immutable reference-counted slice with zero allocation and zero atomic ops when empty.
///
/// Invariant: `Some(arc)` is always non-empty.
pub(crate) struct SharedSlice<T>(Option<Arc<[T]>>);

impl<T> SharedSlice<T> {
    pub(crate) const EMPTY: Self = Self(None);

    pub(crate) fn from_vec(v: Vec<T>) -> Self {
        Self((!v.is_empty()).then(|| Arc::from(v)))
    }

    #[inline]
    pub(crate) fn as_slice(&self) -> &[T] {
        self.0.as_deref().unwrap_or(&[])
    }

    #[inline]
    pub(crate) fn get_mut(&mut self) -> Option<&mut [T]> {
        self.0.as_mut().and_then(Arc::get_mut)
    }

    #[inline]
    pub(crate) fn clear(&mut self) {
        self.0 = None;
    }

    #[inline]
    pub(crate) fn ptr_eq(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (None, None) => true,
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }

    #[inline]
    pub(crate) fn data_ptr(&self) -> Option<usize> {
        Some(Arc::as_ptr(self.0.as_ref()?).cast::<()>().addr())
    }

    #[inline]
    pub(crate) fn bytes(&self) -> usize {
        std::mem::size_of_val(self.as_slice())
    }

    pub(crate) fn replace_if_changed(&mut self, v: Vec<T>) -> bool
    where
        T: PartialEq,
    {
        if v.as_slice() == self.as_slice() {
            return false;
        }
        *self = Self::from_vec(v);
        true
    }

    pub(crate) fn to_vec_cloned(&self) -> Vec<T>
    where
        T: Clone,
    {
        self.as_slice().to_vec()
    }

    pub(crate) fn push(&mut self, value: T)
    where
        T: Clone,
    {
        self.extend_from_iter([value]);
    }

    pub(crate) fn extend_from_iter(&mut self, iter: impl IntoIterator<Item = T>)
    where
        T: Clone,
    {
        let mut iter = iter.into_iter().peekable();
        if iter.peek().is_none() {
            return;
        }
        let (lo, _) = iter.size_hint();
        let mut v = Vec::with_capacity(self.len() + lo);
        v.extend_from_slice(self.as_slice());
        v.extend(iter);
        self.0 = Some(Arc::from(v));
    }

    pub(crate) fn retain(&mut self, mut keep: impl FnMut(&T) -> bool)
    where
        T: Clone,
    {
        let s = self.as_slice();
        if s.iter().all(&mut keep) {
            return;
        }
        *self = Self::from_vec(s.iter().filter(|item| keep(item)).cloned().collect());
    }
}

impl<T> Default for SharedSlice<T> {
    #[inline]
    fn default() -> Self {
        Self::EMPTY
    }
}

impl<T> Clone for SharedSlice<T> {
    #[inline]
    fn clone(&self) -> Self {
        Self(self.0.as_ref().map(Arc::clone))
    }
}

impl<T: PartialEq> PartialEq for SharedSlice<T> {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        // `Some` is never empty, so a `None`/`Some` pair compares unequal.
        self.ptr_eq(other) || self.as_slice() == other.as_slice()
    }
}

impl<T: Eq> Eq for SharedSlice<T> {}

impl<T: Hash> Hash for SharedSlice<T> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.as_slice().hash(state);
    }
}

impl<T: fmt::Debug> fmt::Debug for SharedSlice<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.as_slice().fmt(f)
    }
}

impl<T> Deref for SharedSlice<T> {
    type Target = [T];

    #[inline]
    fn deref(&self) -> &[T] {
        self.as_slice()
    }
}

impl<'a, T> IntoIterator for &'a SharedSlice<T> {
    type Item = &'a T;
    type IntoIter = std::slice::Iter<'a, T>;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.as_slice().iter()
    }
}
