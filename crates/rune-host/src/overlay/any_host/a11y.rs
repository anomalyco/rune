//! Overlay accessibility adapter servicing and keyboard-focus forwarding.

use super::*;

/// Recorded accessibility adapter operations for headless overlay unit tests.
#[cfg(any(test, feature = "test-hooks"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum OverlayA11yEvent {
    Focus(bool),
    Sync,
}

/// Runs one accessibility turn against `target`, forwarding focus loss before the tree sync and
/// focus gain after it so assistive clients never see a stale focus target on activation or a
/// lingering focused node after blur.
#[inline]
fn service_with_focus<T>(
    target: &mut T,
    last_focused: &mut Option<bool>,
    focused: bool,
    mut set_focus: impl FnMut(&mut T, bool),
    service: impl FnOnce(&mut T) -> bool,
) -> bool {
    let focus_changed = *last_focused != Some(focused);
    if focus_changed && !focused {
        set_focus(target, false);
        *last_focused = Some(false);
    }
    let queued = service(target);
    if focus_changed && focused {
        set_focus(target, true);
        *last_focused = Some(true);
    }
    queued
}

impl OverlayCore {
    /// Clears the tracked accessibility focus state when attaching or releasing a surface adapter
    /// so the next turn seeds the adapter from the runtime's current focus state.
    #[inline]
    #[doc(hidden)]
    pub fn reset_a11y_focus(&mut self) {
        self.a11y_focused = None;
    }

    /// Immediately notifies the live accessibility adapter that this overlay lost keyboard focus,
    /// before any subsequent tree sync or surface teardown (such as hiding a Wayland layer
    /// surface, which drops the adapter before the next `a11y_turn`).
    #[doc(hidden)]
    pub fn clear_a11y_focus(&mut self) {
        if crate::a11y::env_a11y_disabled() {
            self.a11y_focused = None;
            return;
        }
        if self.a11y_focused == Some(false) {
            return;
        }
        #[cfg(target_os = "windows")]
        let adapter = self
            .surface
            .live_mut()
            .and_then(|l| l.a11y.as_mut())
            .or_else(|| self.cpu.as_mut().and_then(|c| c.a11y.as_mut()));
        #[cfg(not(target_os = "windows"))]
        let adapter = self.surface.live_mut().and_then(|l| l.a11y.as_mut());
        if let Some(adapter) = adapter {
            adapter.focus(false);
            self.a11y_focused = Some(false);
            return;
        }
        #[cfg(any(test, feature = "test-hooks"))]
        if let Some(log) = &self.a11y_test_log {
            log.borrow_mut().push(OverlayA11yEvent::Focus(false));
            self.a11y_focused = Some(false);
            return;
        }
        self.a11y_focused = None;
    }

    /// Answers what assistive clients asked of the overlay, sends its tree's changes, and keeps
    /// the adapter's host keyboard-focus state in sync (loss before sync, gain after sync). An
    /// action draws the frame that runs it.
    #[doc(hidden)]
    pub fn a11y_turn(&mut self, rt: &mut RuntimeCore) -> bool {
        if crate::a11y::env_a11y_disabled() {
            self.a11y_focused = None;
            return false;
        }
        let shown = self.presence.shown();
        let focused = shown && rt.window_has_focus();
        let name = self.name;
        let woken = self.a11y_woken.as_deref();
        let last_focused = &mut self.a11y_focused;
        #[cfg(target_os = "windows")]
        let adapter = self
            .surface
            .live_mut()
            .and_then(|l| l.a11y.as_mut())
            .or_else(|| self.cpu.as_mut().and_then(|c| c.a11y.as_mut()));
        #[cfg(not(target_os = "windows"))]
        let adapter = self.surface.live_mut().and_then(|l| l.a11y.as_mut());
        let queued = if let Some(adapter) = adapter {
            let sr_queued = Self::refresh_screen_reader_if_woken(
                shown,
                woken,
                rt,
                crate::a11y_host::system_screen_reader_active,
            );
            let serviced = service_with_focus(
                adapter,
                last_focused,
                focused,
                |a, f| a.focus(f),
                |a| a.service_paced_core(rt, name),
            );
            serviced || sr_queued
        } else {
            #[cfg(any(test, feature = "test-hooks"))]
            if let Some(log) = &self.a11y_test_log {
                let mut entries = log.borrow_mut();
                service_with_focus(
                    &mut *entries,
                    last_focused,
                    focused,
                    |out, f| out.push(OverlayA11yEvent::Focus(f)),
                    |out| {
                        out.push(OverlayA11yEvent::Sync);
                        false
                    },
                )
            } else {
                *last_focused = None;
                return false;
            }
            #[cfg(not(any(test, feature = "test-hooks")))]
            {
                *last_focused = None;
                return false;
            }
        };
        if queued {
            self.dirty = true;
            self.idle = false;
            self.release_frame_hold();
        }
        queued
    }

    pub(super) fn a11y_deadline(&self) -> Option<Instant> {
        let a = self.surface.live().and_then(|l| l.a11y.as_ref());
        #[cfg(target_os = "windows")]
        let a = a.or_else(|| self.cpu.as_ref().and_then(|c| c.a11y.as_ref()));
        a.and_then(crate::a11y_host::Adapter::sync_deadline)
    }
}
