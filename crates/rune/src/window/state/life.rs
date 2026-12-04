//! Where a window is in its life: not shown yet, on screen, hidden, or closed for good. The
//! native host and a `--desktop` run's headless window share it, so a close or a show means the
//! same in both. The native host's `Win` holds the window's resources while it has them: a
//! hidden window may have let them go (`App::release_gpu_when_hidden`, Wayland's unmapping).

#[cfg(not(target_arch = "wasm32"))]
use super::sight::Cover;
use super::sight::Sight;

/// A window's life.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Life {
    /// Not shown yet: created hidden, not created, or its creation failed.
    #[default]
    Unopened,
    /// On screen, possibly minimised, and whether anything says none of it shows (`Sight`).
    Shown { sight: Sight },
    /// Hidden after it showed, `at` in `reopen::stamp` order.
    Hidden { at: u64 },
    /// Closed without `keep_running`, or its `--frames` trace ended: it never shows again.
    Finished,
}

impl Life {
    pub(crate) fn shown(self) -> bool { matches!(self, Life::Shown { .. }) }

    /// Shown, and on screen as far as anything says.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn uncovered(self) -> bool { self == Life::Shown { sight: Sight::Seen } }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn covered(self) -> bool { matches!(self, Life::Shown { sight: Sight::Covered(_) }) }

    /// Shown, and `cover` says none of it shows.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn covered_by(self, cover: Cover) -> bool { matches!(self, Life::Shown { sight } if sight.has(cover)) }

    pub(crate) fn finished(self) -> bool { self == Life::Finished }

    /// Whether a window has ever been created: it is on screen or was hidden after showing. A
    /// failed creation (`fail_create` finishes it), a deferred one and a windowless run stay
    /// [`Life::Unopened`].
    #[cfg(any(not(target_arch = "wasm32"), test))]
    pub(crate) fn has_created(self) -> bool { matches!(self, Life::Shown { .. } | Life::Hidden { .. }) }

    /// When it last hid, for reopening.
    pub(crate) fn hidden_at(self) -> Option<u64> {
        match self {
            Life::Hidden { at } => Some(at),
            _ => None,
        }
    }

    /// Comes on screen, uncovered. False for a window closed for good, which stays closed.
    pub(crate) fn show(&mut self) -> bool {
        if self.finished() { return false; }
        *self = Life::Shown { sight: Sight::Seen };
        true
    }

    /// Leaves the screen; a window that wasn't shown keeps its state and stamp.
    pub(crate) fn hide(&mut self, stamp: impl FnOnce() -> u64) {
        if self.shown() { *self = Life::Hidden { at: stamp() }; }
    }

    /// `cover` starts or stops saying a shown window can't be seen. Returns whether it was
    /// covered. A window off screen has nothing to cover: showing uncovers it.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn cover(&mut self, cover: Cover, on: bool) -> bool {
        let Life::Shown { sight } = self else { return false };
        let was = sight.covered();
        *sight = sight.step(cover, on);
        was
    }

    pub(crate) fn finish(&mut self) { *self = Life::Finished; }

    /// What a failed window creation does to a host's life: an app that didn't ask to stay alive
    /// without a window (`!keep_running`) and has never created one (`!shown`) finishes so the
    /// run ends with the error; `keep_running` (including `windowless`) and windows that already
    /// showed stay alive so a later open can retry.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn fail_create(&mut self, keep_running: bool, shown: bool) -> bool {
        if !keep_running && !shown {
            self.finish();
            true
        } else {
            false
        }
    }

    /// Whether a close runs `App::on_close`: the window is shown, or it isn't and
    /// `keep_running` doesn't keep it. A window hidden without its native window closes as
    /// one that kept it does; one never created (`exists`) has nothing to close.
    pub(crate) fn closes(self, keep_running: bool, exists: bool) -> bool {
        match self {
            Life::Shown { .. } => true,
            Life::Hidden { .. } => !keep_running,
            Life::Unopened => exists && !keep_running,
            Life::Finished => false,
        }
    }
}

#[cfg(test)]
mod has_created_tests {
    use super::*;

    #[test]
    fn only_a_window_that_ever_showed_has_been_created() {
        assert!(!Life::Unopened.has_created());
        assert!(!Life::default().has_created());
        assert!(Life::Shown { sight: Sight::Seen }.has_created());
        assert!(Life::Hidden { at: 3 }.has_created());
        // A creation that failed finishes the window: it never showed.
        assert!(!Life::Finished.has_created());
        let mut life = Life::default();
        life.show();
        assert!(life.has_created());
        life.hide(|| 7);
        assert!(life.has_created());
    }
}

#[cfg(test)]
#[path = "life_tests.rs"]
mod tests;
