//! Component history is read from the start of a commit, even when measurement retries.

use std::any::{Any, TypeId};
use std::cell::RefCell;
use std::rc::Rc;

use rune_core::fx::FxHashMap;

// `TypeId` and component-chosen history keys are trusted internal keys, so Fx skips SipHash.
type Snapshots = FxHashMap<TypeId, FxHashMap<Rc<str>, Rc<dyn Any>>>;

rune_core::tls::thread_local! {
    #[doc(hidden)] pub static SCOPES: RefCell<Vec<Snapshots>> = const { RefCell::new(Vec::new()) };
}

/// A component's history before this commit first built it.
///
/// A view may run several times in one commit while layout reads, focus, caret or virtual
/// rows settle. Components that remember previous content or a first-seen flag must compare
/// each build against this snapshot, then write their new history, rather than comparing
/// against a discarded measurement's writes. `key` names the history within its type; give
/// independent components different keys. Outside a runtime commit this just clones `value`.
///
/// The snapshot lives only until the commit ends. `Clone` must copy the history itself, not
/// share mutable cells with it. This is for component history, not application state or I/O.
pub fn snapshot<T: Clone + 'static>(key: &str, value: &T) -> Rc<T> {
    SCOPES.with_borrow_mut(|scopes| {
        let Some(scope) = scopes.last_mut() else {
            return Rc::new(value.clone());
        };
        let by_type = scope.entry(TypeId::of::<T>()).or_default();
        let any = match by_type.get(key) {
            Some(existing) => existing.clone(),
            None => {
                let fresh: Rc<dyn Any> = Rc::new(value.clone());
                by_type.insert(Rc::from(key), fresh.clone());
                fresh
            }
        };
        any.downcast::<T>().expect("snapshot type is part of its key")
    })
}

#[doc(hidden)] pub struct Guard;

/// One scope surrounds every measurement pass, not each invocation of the view.
#[doc(hidden)] pub fn enter() -> Guard {
    SCOPES.with_borrow_mut(|scopes| scopes.push(FxHashMap::default()));
    Guard
}

impl Drop for Guard {
    fn drop(&mut self) {
        SCOPES.with_borrow_mut(|scopes| { scopes.pop(); });
    }
}

#[cfg(test)]
mod tests;
