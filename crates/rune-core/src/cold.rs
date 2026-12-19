//! A field most elements leave at its default, kept behind a reference-counted pointer so `El`
//! and `Node` stay small to move and free to clone across commits. Reads see the default without
//! allocating; the first write or a write to a shared value makes an owned copy.

use std::ops::{Deref, DerefMut};
use std::rc::Rc;

pub trait Empty: Clone + 'static {
    const EMPTY: &'static Self;

    /// Set to `true` by types that recycle uniquely-owned `Rc<Self>` allocations through a
    /// thread-local pool. When `false` (default), [`Cold`] adds zero drop or alloc overhead.
    const RECYCLES: bool = false;

    /// Allocates (or pops from a thread-local pool) an `Rc<Self>` initialized to `Self::EMPTY`.
    #[inline]
    fn alloc_cold_rc() -> Rc<Self> {
        Rc::new(Self::EMPTY.clone())
    }

    /// Recycles a uniquely-owned `Rc<Self>` (`strong_count == 1 && weak_count == 0`) dropped by
    /// [`Cold`]. Implementations must reset inner payloads strictly outside any TLS borrow before
    /// parking `rc`.
    #[inline]
    fn recycle_cold_rc(_rc: Rc<Self>) {}
}

#[derive(Clone)]
pub struct Cold<T: Empty>(Option<Rc<T>>);

impl<T: Empty> Drop for Cold<T> {
    #[inline]
    fn drop(&mut self) {
        if T::RECYCLES
            && let Some(rc) = self.0.take()
            && Rc::strong_count(&rc) == 1
            && Rc::weak_count(&rc) == 0
        {
            T::recycle_cold_rc(rc);
        }
    }
}

impl<T: Empty> Default for Cold<T> {
    fn default() -> Self {
        Cold(None)
    }
}

impl<T: Empty> Cold<T> {
    pub const NONE: Self = Cold(None);

    #[inline(always)]
    pub fn is_empty(&self) -> bool {
        self.0.is_none()
    }

    /// The value, moved out when this was its only owner.
    pub fn into_owned(mut self) -> T {
        self.0.take().map_or_else(|| T::EMPTY.clone(), Rc::unwrap_or_clone)
    }

    #[inline(always)]
    pub fn get(&self) -> Option<&T> {
        self.0.as_deref()
    }

    #[inline(always)]
    pub fn strong_count(&self) -> usize {
        self.0.as_ref().map_or(0, Rc::strong_count)
    }

    #[inline(always)]
    pub fn weak_count(&self) -> usize {
        self.0.as_ref().map_or(0, Rc::weak_count)
    }

    #[inline(always)]
    pub fn get_mut_if_some(&mut self) -> Option<&mut T> {
        self.0.as_mut().map(Rc::make_mut)
    }

    /// Returns a mutable reference to the inner value only when present and uniquely owned
    /// (`strong_count == 1 && weak_count == 0`), without cloning or touching any recycle pool.
    #[inline(always)]
    pub fn get_mut_unique(&mut self) -> Option<&mut T> {
        self.0.as_mut().and_then(Rc::get_mut)
    }

    /// Drops the inner `Rc<T>` directly without invoking [`Empty::recycle_cold_rc`].
    #[inline]
    pub fn discard(&mut self) {
        drop(self.0.take());
    }

    pub fn from_owned(value: T) -> Self {
        if T::RECYCLES {
            let mut rc = T::alloc_cold_rc();
            if let Some(slot) = Rc::get_mut(&mut rc) {
                *slot = value;
                return Cold(Some(rc));
            }
        }
        Cold(Some(Rc::new(value)))
    }

    pub fn ptr_eq(a: &Self, b: &Self) -> bool {
        match (&a.0, &b.0) {
            (None, None) => true,
            (Some(x), Some(y)) => Rc::ptr_eq(x, y),
            _ => false,
        }
    }
}

impl<T: Empty + std::fmt::Debug> std::fmt::Debug for Cold<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Debug::fmt(&**self, f)
    }
}

impl<T: Empty> Deref for Cold<T> {
    type Target = T;
    #[inline(always)]
    fn deref(&self) -> &T {
        self.0.as_deref().unwrap_or(T::EMPTY)
    }
}

impl<T: Empty> DerefMut for Cold<T> {
    fn deref_mut(&mut self) -> &mut T {
        Rc::make_mut(self.0.get_or_insert_with(T::alloc_cold_rc))
    }
}

/// A heap-allocated value shared across `MemoCache`, `El` and `Node`, copied only when mutated.
#[derive(Clone, Debug)]
pub struct SharedBox<T: Clone>(Rc<T>);

impl<T: Clone> SharedBox<T> {
    #[inline]
    pub fn new(value: T) -> Self {
        Self(Rc::new(value))
    }

    /// Wraps an already-allocated `Rc<T>` directly (for pooled constructors that populate a
    /// recycled slot in place without constructing a full `T` on the stack first).
    #[inline]
    pub fn from_rc(rc: Rc<T>) -> Self {
        Self(rc)
    }

    /// Unwraps the inner `Rc<T>` without cloning or altering reference counts.
    #[inline]
    pub fn into_rc(self) -> Rc<T> {
        self.0
    }

    /// The value, copied only when something else shares it.
    pub fn into_inner(self) -> T {
        Rc::unwrap_or_clone(self.0)
    }

    pub fn ptr_eq(a: &Self, b: &Self) -> bool {
        Rc::ptr_eq(&a.0, &b.0)
    }

    #[inline(always)]
    pub fn strong_count(&self) -> usize {
        Rc::strong_count(&self.0)
    }

    #[inline(always)]
    pub fn weak_count(&self) -> usize {
        Rc::weak_count(&self.0)
    }
}

impl<T: Clone> Deref for SharedBox<T> {
    type Target = T;
    #[inline(always)]
    fn deref(&self) -> &T {
        &self.0
    }
}

impl<T: Clone> DerefMut for SharedBox<T> {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut T {
        Rc::make_mut(&mut self.0)
    }
}
