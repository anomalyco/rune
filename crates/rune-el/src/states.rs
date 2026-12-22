//! What an element's handler is handed. Handlers are stored type-erased and take the state of
//! the type they were built for: the app's, or, while the playground shows a stage, the stage's
//! (a fresh scene state or a page's own), beside the playground's own controls.

use std::any::Any;
use std::fmt;

/// The states one handler call can reach; [`States::cast`] picks the handler's own.
#[doc(hidden)] pub struct States<'a> {
    app: &'a mut dyn Any,
    extra: Option<&'a mut dyn Any>,
}

impl<'a> States<'a> {
    #[doc(hidden)] pub fn one(app: &'a mut dyn Any) -> Self {
        States { app, extra: None }
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn two(app: &'a mut dyn Any, extra: &'a mut dyn Any) -> Self {
        States { app, extra: Some(extra) }
    }

    /// None when neither is an `S`: a deferred callback whose stage the playground has dropped.
    #[inline]
    #[doc(hidden)] pub fn cast<S: 'static>(self) -> Option<&'a mut S> {
        self.app.downcast_mut().or_else(|| self.extra?.downcast_mut())
    }

    #[doc(hidden)] pub fn reborrow(&mut self) -> States<'_> {
        States { app: &mut *self.app, extra: self.extra.as_deref_mut() }
    }

    #[doc(hidden)] pub fn as_ref(&self) -> StatesRef<'_> {
        StatesRef { app: &*self.app, extra: self.extra.as_deref() }
    }
}

/// [`States`] for reads (index-built rows, drag-out items).
#[derive(Clone, Copy)]
#[doc(hidden)] pub struct StatesRef<'a> {
    app: &'a dyn Any,
    extra: Option<&'a dyn Any>,
}

impl<'a> StatesRef<'a> {
    #[doc(hidden)] pub fn one(app: &'a dyn Any) -> Self {
        StatesRef { app, extra: None }
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn two(app: &'a dyn Any, extra: &'a dyn Any) -> Self {
        StatesRef { app, extra: Some(extra) }
    }

    #[doc(hidden)] pub fn cast<S: 'static>(self) -> Option<&'a S> {
        self.app.downcast_ref().or_else(|| self.extra?.downcast_ref())
    }
}

/// Opaque mutable access to the active handler's type-erased state slots (the application's state
/// and, while a [`Playground`](crate::Playground) shows a stage, the stage's state alongside it).
///
/// Keeps the internal two-slot state layout encapsulated while allowing component libraries to
/// synthesize single-`Rc` handler handles via `from_erased` constructors and compose sub-handlers
/// without per-state monomorphization.
pub struct StateAccess<'a> {
    inner: States<'a>,
}

impl<'a> StateAccess<'a> {
    #[inline]
    #[doc(hidden)] pub fn new(inner: States<'a>) -> Self {
        Self { inner }
    }

    #[inline]
    #[doc(hidden)] pub fn into_inner(self) -> States<'a> {
        self.inner
    }

    /// Downcasts to `&'a mut S` when a reachable state slot holds an `S`, returning `None`
    /// otherwise (for example, when a deferred callback's playground stage has been dropped).
    ///
    /// Takes `self` by value so the returned borrow keeps the full `'a` lifetime (as required by
    /// [`EditLens::from_erased`](crate::EditLens::from_erased)). Call [`Self::reborrow`] first
    /// when accessing state more than once inside the same handler.
    #[inline]
    pub fn cast<S: 'static>(self) -> Option<&'a mut S> {
        self.inner.cast::<S>()
    }

    /// Downcasts to `&'a mut S`, panicking with the standard handler-state mismatch message if no
    /// reachable state slot holds an `S`.
    ///
    /// Takes `self` by value so the returned borrow keeps the full `'a` lifetime. Call
    /// [`Self::reborrow`] first when accessing state more than once inside the same handler.
    #[inline]
    #[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
    pub fn downcast<S: 'static>(self) -> &'a mut S {
        downcast::<S>(self.inner)
    }

    /// Reborrows the active state slots for a shorter lifetime so a handler can inspect state
    /// multiple times or invoke composed handles sequentially.
    #[inline]
    pub fn reborrow(&mut self) -> StateAccess<'_> {
        StateAccess { inner: self.inner.reborrow() }
    }

    /// Returns a read-only [`StateRef`] view of the active state slots for a shorter lifetime so
    /// mutable handlers can invoke read-only callbacks (such as row-ID resolvers) without
    /// duplicating them.
    #[inline]
    pub fn as_state_ref(&self) -> StateRef<'_> {
        StateRef { inner: self.inner.as_ref() }
    }
}

impl fmt::Debug for StateAccess<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StateAccess").finish_non_exhaustive()
    }
}

/// Opaque read-only access to the active window's type-erased state slots (the application's state
/// and, while a [`Playground`](crate::Playground) shows a stage, the stage's state alongside it).
///
/// Read-only counterpart to [`StateAccess`]. Keeps the internal two-slot state layout encapsulated
/// while allowing component libraries to build type-erased virtual lists, grids, row heights, and
/// read-only predicates without per-state monomorphization.
///
/// `StateRef<'a>` is [`Copy`], so a single callback can inspect multiple state slots without
/// reborrowing while keeping the full `'a` borrow lifetime (for example when returning borrowed
/// `Cow<'a, str>` row keys).
#[derive(Clone, Copy)]
pub struct StateRef<'a> {
    inner: StatesRef<'a>,
}

impl<'a> StateRef<'a> {
    #[inline]
    #[doc(hidden)] pub fn new(inner: StatesRef<'a>) -> Self {
        Self { inner }
    }

    #[inline]
    #[doc(hidden)] pub fn into_inner(self) -> StatesRef<'a> {
        self.inner
    }

    /// Downcasts to `&'a S` when a reachable state slot holds an `S`, returning `None` otherwise
    /// (for example, when a playground stage has been dropped).
    #[inline]
    pub fn cast<S: 'static>(self) -> Option<&'a S> {
        self.inner.cast::<S>()
    }

    /// Downcasts to `&'a S`, panicking with the standard handler-state mismatch message if no
    /// reachable state slot holds an `S`.
    #[inline]
    #[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
    pub fn downcast<S: 'static>(self) -> &'a S {
        downcast_ref::<S>(self.inner)
    }
}

impl fmt::Debug for StateRef<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StateRef").finish_non_exhaustive()
    }
}

const STATE_MISMATCH: &str = "handler registered for a different state type than the app's";

#[cold]
#[inline(never)]
#[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
fn state_mismatch() -> ! {
    panic!("{STATE_MISMATCH}")
}

#[inline(never)]
#[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
#[doc(hidden)] pub fn downcast<'a, S: 'static>(s: States<'a>) -> &'a mut S {
    let Some(state) = s.cast::<S>() else {
        state_mismatch();
    };
    state
}

#[inline(never)]
#[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
#[doc(hidden)] pub fn downcast_ref<'a, S: 'static>(s: StatesRef<'a>) -> &'a S {
    let Some(state) = s.cast::<S>() else {
        state_mismatch();
    };
    state
}

/// Pins an edit-access closure's signature, so Rust ties the returned borrow to the states.
#[doc(hidden)] pub fn edit_fn<F: for<'a> Fn(States<'a>) -> Option<&'a mut crate::edit::TextEdit>>(f: F) -> F {
    f
}
