//! Subtree-scoped shared values: [`Provided`], [`Cx::provide`], [`Cx::provided`], and the free
//! [`provided`] reader for deferred virtual row builders.

use std::any::{Any, TypeId};
use std::cell::RefCell;
use std::fmt;
use std::ops::Deref;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

use super::Cx;
use crate::memo::provided::IdNode;

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// A shared value a view hands to [`Cx::provide`]: cheap to clone, and identified by a monotonic,
/// never-reused [`u64`] id assigned at construction so memos and virtual list rows built under it
/// rebuild whenever a different `Provided` replaces it — even an equal value allocated at the same
/// address (ABA-safe).
pub struct Provided<T: 'static>(Rc<Inner<T>>);

struct Inner<T> {
    id: u64,
    value: T,
}

impl<T: 'static> Provided<T> {
    /// Wraps `value` in a new shared handle with a fresh, never-reused [`Self::id`].
    pub fn new(value: T) -> Self {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        Self(Rc::new(Inner { id, value }))
    }

    /// Unique across all `Provided` values created in this process, and never reused after drop.
    #[inline]
    pub fn id(&self) -> u64 {
        self.0.id
    }

    /// Returns `true` if `self` and `other` point to the same underlying allocation (and [`Self::id`]).
    #[inline]
    pub fn ptr_eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

impl<T: 'static> Clone for Provided<T> {
    #[inline]
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<T: 'static> Deref for Provided<T> {
    type Target = T;

    #[inline]
    fn deref(&self) -> &T {
        &self.0.value
    }
}

impl<T: 'static> AsRef<T> for Provided<T> {
    #[inline]
    fn as_ref(&self) -> &T {
        &self.0.value
    }
}

impl<T: fmt::Debug + 'static> fmt::Debug for Provided<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Provided").field(&self.0.id).field(&self.0.value).finish()
    }
}

/// Persistent immutable frame representing one active [`Cx::provide`] scope on the UI thread.
pub(crate) struct ScopeNode {
    parent: Option<Rc<ScopeNode>>,
    type_id: TypeId,
    value: Rc<dyn Any>,
    /// Ordered, non-commutative hash of every `Provided::id` in this chain.
    hash: u64,
    /// Value-free id chain stored in memo cache entries so old values drop immediately.
    ids: Rc<IdNode>,
}

impl ScopeNode {
    fn push<T: 'static>(parent: Option<Rc<ScopeNode>>, value: &Provided<T>) -> Rc<Self> {
        let id = value.id();
        let (hash, parent_ids) = match &parent {
            Some(p) => (crate::memo::hash_of(&(p.hash, id)), Some(p.ids.clone())),
            None => (crate::memo::hash_of(&id), None),
        };
        Rc::new(Self {
            parent,
            type_id: TypeId::of::<T>(),
            value: value.0.clone(),
            hash,
            ids: IdNode::push(parent_ids, id),
        })
    }

    fn find<T: 'static>(mut cur: Option<&Rc<ScopeNode>>) -> Option<Provided<T>> {
        let target = TypeId::of::<T>();
        while let Some(node) = cur {
            if node.type_id == target {
                let inner = node.value.clone().downcast::<Inner<T>>().ok()?;
                return Some(Provided(inner));
            }
            cur = node.parent.as_ref();
        }
        None
    }
}

thread_local! {
    static ACTIVE_SCOPE: RefCell<Option<Rc<ScopeNode>>> = const { RefCell::new(None) };
}

#[must_use]
struct ActiveGuard {
    prev: Option<Rc<ScopeNode>>,
    _memo: crate::memo::provided::ScopeGuard,
}

impl Drop for ActiveGuard {
    fn drop(&mut self) {
        let prev = self.prev.take();
        ACTIVE_SCOPE.with_borrow_mut(|slot| {
            *slot = prev;
        });
    }
}

fn enter_scope(next: Rc<ScopeNode>) -> ActiveGuard {
    let memo_guard = crate::memo::provided::set_scope(Some((next.hash, next.ids.clone())));
    let prev = ACTIVE_SCOPE.with_borrow_mut(|slot| slot.replace(next));
    ActiveGuard { prev, _memo: memo_guard }
}

/// Captures the active [`Cx::provide`] scope chain for deferred row builders (`RowSource`).
///
/// Returns `None` with zero allocations when no scoped value is active.
#[inline]
pub(crate) fn capture_provided() -> Option<Rc<ScopeNode>> {
    ACTIVE_SCOPE.with_borrow(Clone::clone)
}

/// Runs `f` with a previously captured [`ScopeNode`] restored for both [`provided`] and
/// [`memo`](crate::memo). Zero-overhead when `scope` is `None`.
#[inline]
pub(crate) fn with_provided<R>(scope: Option<&Rc<ScopeNode>>, f: impl FnOnce() -> R) -> R {
    let Some(scope) = scope else { return f() };
    with_provided_slow(scope, f)
}

fn with_provided_slow<R>(scope: &Rc<ScopeNode>, f: impl FnOnce() -> R) -> R {
    let _guard = enter_scope(scope.clone());
    f()
}

/// Returns the innermost value of type `T` put in scope by an enclosing [`Cx::provide`], both
/// during `view` and inside deferred [`El::virtual_rows`](crate::El::virtual_rows),
/// [`El::virtual_cols`](crate::El::virtual_cols), [`El::virtual_grid`](crate::El::virtual_grid),
/// and their `*_erased` builders constructed under that scope.
///
/// Returns `None` outside any matching `Cx::provide` scope.
pub fn provided<T: 'static>() -> Option<Provided<T>> {
    ACTIVE_SCOPE.with_borrow(|slot| ScopeNode::find(slot.as_ref()))
}

impl<S> Cx<S> {
    /// Runs `build` with `value` in scope for everything constructed inside the closure.
    ///
    /// Inside `build`, [`Self::provided`] and [`crate::provided`] return `value` for `T`,
    /// shadowing any outer `Provided<T>`, and restore the previous binding on normal return or
    /// panic unwind. [`memo`](crate::memo) and [`memo::region`](crate::memo::region) subtrees
    /// built inside the closure — and inside [`El::virtual_rows`](crate::El::virtual_rows),
    /// [`El::virtual_cols`](crate::El::virtual_cols), [`El::virtual_grid`](crate::El::virtual_grid),
    /// and their `*_erased` builders created within the closure — rebuild automatically when a
    /// different `Provided` (by [`Provided::id`]) is in scope, including across `A -> B -> A`
    /// transitions and drop/reallocate pointer reuse.
    ///
    /// Replacing a `Provided<T>` drops the old value promptly: memo cache entries keep only
    /// monotonic ids, never strong references to `T`.
    pub fn provide<T: 'static, R>(&mut self, value: &Provided<T>, build: impl FnOnce(&mut Self) -> R) -> R {
        let prev_core = self.core.provided.take();
        let next = ScopeNode::push(prev_core.clone(), value);
        self.core.provided = Some(next.clone());
        let guard = enter_scope(next);
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| build(self)));
        self.core.provided = prev_core;
        drop(guard);
        match result {
            Ok(out) => out,
            Err(payload) => std::panic::resume_unwind(payload),
        }
    }

    /// Returns the innermost value of type `T` put in scope around this `Cx` by [`Self::provide`],
    /// or `None` if none is active. Preserved across [`Self::retype`].
    #[inline]
    pub fn provided<T: 'static>(&self) -> Option<Provided<T>> {
        ScopeNode::find(self.core.provided.as_ref())
    }
}

#[cfg(test)]
#[path = "provided_tests.rs"]
mod tests;