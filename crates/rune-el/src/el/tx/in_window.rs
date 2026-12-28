//! Cross-window scoped transactions ([`Tx::in_window`]).

use std::cell::Cell;
use std::rc::Rc;

use crate::Tx;

/// Opaque single-take `Tx` callback queued by [`Tx::in_window`] for another window on the same UI
/// thread.
#[doc(hidden)]
#[derive(Clone)]
pub struct WindowTxRequest {
    key: Rc<str>,
    f: Rc<Cell<Option<Box<dyn FnOnce(&mut Tx)>>>>,
}

impl WindowTxRequest {
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)]
    pub fn new(key: impl Into<Rc<str>>, f: Box<dyn FnOnce(&mut Tx)>) -> Self {
        Self {
            key: key.into(),
            f: Rc::new(Cell::new(Some(f))),
        }
    }

    /// Target window key requested by [`Tx::in_window`].
    #[inline]
    #[doc(hidden)]
    pub fn key(&self) -> &str {
        &self.key
    }

    /// Takes the queued callback once, returning `None` if it has already been consumed.
    #[inline]
    #[doc(hidden)]
    pub fn take(&self) -> Option<Box<dyn FnOnce(&mut Tx)>> {
        self.f.take()
    }
}

impl std::fmt::Debug for WindowTxRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WindowTxRequest").field("key", &self.key).finish()
    }
}

impl Tx {
    /// Runs `f` with a [`Tx`] scoped to the live window keyed `key`.
    ///
    /// Focus, blur, scroll, live-region announcement, and motion requests made inside `f` apply to
    /// that window's own retained tree, focus state, and accessibility tree without disturbing the
    /// calling window. Matches the primary window key (for example `"main"`) and any live secondary
    /// window key (from `App::shared_window`, `Tx::open_shared_window`,
    /// `AppHandle::open_shared_window`, or `App::window`).
    ///
    /// When `key` matches this transaction's own [`Tx::window_key`], `f` runs immediately against
    /// `self`. Otherwise `f` is queued in call order and applied to the target window at the end
    /// of the current turn, after any windows opened in the same turn start and before
    /// [`Tx::focus_window`] activates a window. Empty, unknown, or already-closed keys drop `f` as
    /// a no-op. Does not mark shared state dirty in sibling windows; use
    /// `AppHandle::update_window` when you also need `&mut S` or cross-thread delivery.
    ///
    /// On single-canvas `wasm32` hosts, calls targeting another window key drop `f`.
    pub fn in_window(&mut self, key: impl Into<String>, f: impl FnOnce(&mut Tx) + 'static) {
        let key = key.into();
        if key.is_empty() {
            return;
        }
        if self.window_key() == Some(key.as_str()) {
            f(self);
            return;
        }
        self.in_window_cold(key, Box::new(f));
    }

    #[cold]
    #[inline(never)]
    fn in_window_cold(&mut self, key: String, f: Box<dyn FnOnce(&mut Tx)>) {
        #[cfg(not(target_arch = "wasm32"))]
        self.cold_mut().in_window.push(WindowTxRequest::new(key, f));
        #[cfg(target_arch = "wasm32")]
        let _ = (key, f);
    }
}
