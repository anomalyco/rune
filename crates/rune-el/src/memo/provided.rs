//! Active [`Provided`](crate::Provided) scope salting and exact identity chains for [`memo`].
//!
//! Each cached [`Entry`](super::Entry) keeps only an [`IdNode`] chain of monotonic `u64` ids —
//! never a strong reference to the provided value itself — so replacing a `Provided<T>` (or a
//! `rune-kit` `KitTheme`) frees the old value immediately while still checking exact scope
//! equality with zero hash-collision or ABA risk.

use std::rc::Rc;

use super::{SCOPES, hash_of};

/// Immutable singly-linked chain of monotonic [`Provided::id`](crate::Provided::id) values from
/// innermost to outermost active [`Cx::provide`](crate::Cx::provide) frame.
#[derive(Debug)]
#[doc(hidden)] pub struct IdNode {
    pub id: u64,
    #[doc(hidden)] pub parent: Option<Rc<IdNode>>,
}

impl IdNode {
    #[inline]
    #[doc(hidden)] pub fn push(parent: Option<Rc<IdNode>>, id: u64) -> Rc<Self> {
        Rc::new(Self { id, parent })
    }
}

/// Exact structural equality over two optional [`IdNode`] chains.
///
/// Fast paths `(None, None)` (no scoped value active) and `Rc::ptr_eq` avoid any node traversal.
#[inline]
#[doc(hidden)] pub fn ids_eq(a: &Option<Rc<IdNode>>, b: &Option<Rc<IdNode>>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => Rc::ptr_eq(a, b) || ids_eq_slow(a, b),
        _ => false,
    }
}

fn ids_eq_slow(mut a: &Rc<IdNode>, mut b: &Rc<IdNode>) -> bool {
    loop {
        if a.id != b.id {
            return false;
        }
        match (&a.parent, &b.parent) {
            (None, None) => return true,
            (Some(pa), Some(pb)) => {
                if Rc::ptr_eq(pa, pb) {
                    return true;
                }
                a = pa;
                b = pb;
            }
            _ => return false,
        }
    }
}

/// Restores the enclosing [`memo`](crate::memo) scope's salted `env` and active [`IdNode`] chain
/// on drop (both normal return and panic unwind).
#[must_use]
#[doc(hidden)] pub struct ScopeGuard {
    prev: Option<(u64, Option<Rc<IdNode>>)>,
}

impl Drop for ScopeGuard {
    fn drop(&mut self) {
        if let Some((env, provided)) = self.prev.take() {
            SCOPES.with_borrow_mut(|scopes| {
                if let Some(s) = scopes.last_mut() {
                    s.env = env;
                    s.provided = provided;
                }
            });
        }
    }
}

/// Replaces the active memo scope's provided salt and exact id chain with `next`, computing `env`
/// from the unsalted `base_env` so both nested `Cx::provide` calls and deferred virtual row builds
/// produce identical keys.
#[doc(hidden)] pub fn set_scope(next: Option<(u64, Rc<IdNode>)>) -> ScopeGuard {
    let prev = SCOPES.with_borrow_mut(|scopes| {
        scopes.last_mut().map(|s| {
            let (new_env, new_ids) = match next {
                Some((scope_hash, ids)) => (hash_of(&(s.base_env, scope_hash)), Some(ids)),
                None => (s.base_env, None),
            };
            let prev_env = std::mem::replace(&mut s.env, new_env);
            let prev_ids = std::mem::replace(&mut s.provided, new_ids);
            (prev_env, prev_ids)
        })
    });
    ScopeGuard { prev }
}