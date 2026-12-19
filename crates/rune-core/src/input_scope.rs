//! Thread-local input dispatch scopes shared between host event loops and runtime crates.
//!
//! Holds the arrival timestamp (`time`) and platform window-activation verdict
//! (`press_activation`) of the input event currently being dispatched on the calling thread,
//! with zero windowing, rendering, or element-tree dependencies.

#![forbid(unsafe_code)]

/// Thread-local input arrival timestamp scopes (`Tx::input_time` and `last_input`).
pub mod time {
    use std::cell::Cell;

    use crate::time::{Instant, turn_now};

    crate::tls::thread_local! {
        static CURRENT: Cell<Option<Instant>> = const { Cell::new(None) };
        static LAST: Cell<Option<Instant>> = const { Cell::new(None) };
    }

    /// When this thread's windows last took an input event (a key, the pointer, a wheel, a touch,
    /// a file drag/drop or a gesture) from the platform: the moment it was dispatched, not its
    /// `Tx::input_time`, so input dispatched after a frame is always later than that frame. `None`
    /// before any.
    #[inline]
    pub fn last_input() -> Option<Instant> {
        LAST.with(Cell::get)
    }

    /// Records `at` as the latest live input dispatch time for [`last_input`].
    #[inline]
    pub fn record_last(at: Instant) {
        LAST.with(|c| c.set(Some(at)));
    }

    /// A scope for live host input delivered outside a platform `WindowEvent`
    /// (native file drag-and-drop steps, Wayland layer-shell input, browser DOM input), stamped
    /// now and recorded for [`last_input`].
    #[inline]
    pub fn arrived_now() -> Scope {
        let now = turn_now();
        record_last(now);
        scope(Some(now))
    }

    /// The arrival time of the input being dispatched on this thread, if any.
    #[inline]
    pub fn current() -> Option<Instant> {
        CURRENT.with(Cell::get)
    }

    /// Holds an arrival time until dropped, then restores the one before it.
    #[must_use]
    pub struct Scope(Option<Instant>);

    /// Dispatch with `at` as the input's arrival time (`None` for work no input caused).
    #[inline]
    pub fn scope(at: Option<Instant>) -> Scope {
        Scope(CURRENT.with(|c| c.replace(at)))
    }

    impl Drop for Scope {
        fn drop(&mut self) {
            CURRENT.with(|c| c.set(self.0));
        }
    }
}

/// Thread-local platform window-activation verdict scopes for mouse presses
/// (`Tx::press_activation`).
pub mod press_activation {
    use std::cell::Cell;

    /// What the host platform knows about whether the mouse-down currently being dispatched
    /// brought its window to the front.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub enum PlatformActivation {
        /// The platform cannot tell whether a press immediately after focus caused that focus
        /// (X11, Wayland, web, headless).
        #[default]
        Unknown,
        /// The platform explicitly reports this press did not activate the window (Windows without
        /// `WM_MOUSEACTIVATE`, macOS without `acceptsFirstMouse:`).
        Ordinary,
        /// The platform explicitly reports this press activated the window (Windows
        /// `WM_MOUSEACTIVATE`, macOS `acceptsFirstMouse:`).
        Activating,
    }

    crate::tls::thread_local! {
        static CURRENT: Cell<PlatformActivation> = const { Cell::new(PlatformActivation::Unknown) };
    }

    /// The platform's activation verdict for the mouse-down currently being dispatched on this
    /// thread.
    #[inline]
    pub fn current() -> PlatformActivation {
        CURRENT.with(Cell::get)
    }

    /// Holds a [`PlatformActivation`] verdict until dropped, then restores the previous one.
    #[must_use]
    pub struct Scope(PlatformActivation);

    /// Dispatches with `activation` as the platform's verdict for mouse presses on this thread.
    #[inline]
    pub fn scope(activation: PlatformActivation) -> Scope {
        Scope(CURRENT.with(|c| c.replace(activation)))
    }

    impl Drop for Scope {
        fn drop(&mut self) {
            CURRENT.with(|c| c.set(self.0));
        }
    }
}
