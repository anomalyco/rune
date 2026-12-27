//! Windows: whether other windows cover a window, found when it's about to draw
//! (`platform::win32::occlusion::look`) rather than heard from every app's window events. A
//! frame looks when the last look is older than `FRESH`, or the window's own move, size, show,
//! focus or input made it stale; the pointer reaching it counts as seen. Covered, it runs no motion
//! (`Cover::Windows`), and a frame asked for draws settled once the changes go quiet
//! (`CoveredDraw`), so what the window shows the moment it's uncovered is current. Only motion
//! falls behind, so only a covered window with a loop on screen looks again, after `AGAIN` and then
//! less often (`AGAIN_MAX`), until it's seen. Idle, covered or not, nothing wakes it.

use std::time::Duration;

use crate::time::Instant;
use crate::window::state::Life;

/// How long a look holds while the window draws.
#[doc(hidden)] pub const FRESH: Duration = Duration::from_millis(250);
/// How soon a covered window with motion on screen first looks again; each look that finds it
/// still covered doubles the wait, up to `AGAIN_MAX`. Windows says nothing when a window is
/// uncovered (no message, and on an Iris Xe DXGI's occlusion status stays clear for a windowed
/// flip-model swap chain, covered whole or minimised: a test present returns `S_OK`, the
/// occlusion-status event doesn't fire), so a spinner that
/// comes back into view resumes within that wait; what else it shows is current (`CoveredDraw`).
#[doc(hidden)] pub const AGAIN: Duration = Duration::from_millis(250);
#[doc(hidden)] pub const AGAIN_MAX: Duration = Duration::from_secs(1);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum Look {
    /// Nothing known since the window last moved, showed, took focus or heard input.
    #[default]
    Due,
    /// Seen at `at`.
    Seen { at: Instant },
    /// Covered. `again`: when to look again, and the wait it came after, while motion on screen
    /// would be out of date.
    Covered { again: Option<(Instant, Duration)> },
}

#[derive(Clone, Copy, Debug)]
#[doc(hidden)] pub enum LookEvent {
    /// A frame is about to draw, or a covered window's look again is due.
    Frame { now: Instant },
    /// A look found the window seen or not; `moving`: motion is on screen; `shell_hidden`:
    /// minimized, DWM shell/inherited cloaked, or in an inactive session (`0` polling needed).
    Found { seen: bool, moving: bool, shell_hidden: bool, now: Instant },
    /// The window's own event: the next frame looks.
    Stale,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum LookEffect {
    None,
    /// Look now (`occlusion::look`), then step `Found`.
    Look,
}

impl Look {
    #[doc(hidden)] pub fn step(self, event: LookEvent) -> (Look, LookEffect) {
        match (self, event) {
            (Look::Seen { at }, LookEvent::Frame { now }) if now < at + FRESH => (self, LookEffect::None),
            (_, LookEvent::Frame { .. }) => (self, LookEffect::Look),
            (_, LookEvent::Found { seen: true, now, .. }) => (Look::Seen { at: now }, LookEffect::None),
            (state, LookEvent::Found { seen: false, moving, shell_hidden, now }) => {
                let wait = match state { Look::Covered { again: Some((_, wait)) } => (wait * 2).min(AGAIN_MAX), _ => AGAIN };
                (Look::Covered { again: (moving && !shell_hidden).then(|| (now + wait, wait)) }, LookEffect::None)
            }
            (_, LookEvent::Stale) => (Look::Due, LookEffect::None),
        }
    }

    /// When a covered window looks again, or `None` unless `life` is still covered.
    /// `Host::wake_deadline` and `Host::new_events_in_turn` both read this so hiding or uncovering
    /// a covered window never leaves an expired `WaitUntil` armed that `new_events` won't run.
    #[doc(hidden)] pub fn deadline(self, life: Life) -> Option<Instant> {
        if !life.covered() { return None; }
        match self {
            Look::Covered { again } => again.map(|(at, _)| at),
            Look::Due | Look::Seen { .. } => None,
        }
    }

}

/// Advances `CoveredDraw` when a covered frame is requested, keeping repaint intent parked as
/// `Deferred` (`deadline() == None`) while `defer` holds (inactive desktop session or `Cover::System`
/// / OS-notified shell occlusion).
#[doc(hidden)] pub fn step_covered_draw_asked(
    current: super::covered_draw::CoveredDraw,
    defer: bool,
    now: Instant,
) -> super::covered_draw::CoveredDraw {
    let asked = current.step(super::covered_draw::CoveredDrawEvent::Asked(now));
    if defer { asked.step(super::covered_draw::CoveredDrawEvent::Defer) } else { asked }
}

/// Whether `CoveredDraw` should defer repainting instead of arming a wake timer (OS-notified
/// `Cover::System`, cached shell occlusion, or an inactive desktop session).
pub(crate) fn covered_draw_deferred(life: Life, w: &crate::window::surface::Win) -> bool {
    life.covered_by(crate::window::state::Cover::System)
        || crate::platform::win32::hwnd(&w.window)
            .is_some_and(crate::platform::win32::dpi_drag::cached_system_occluded)
        || crate::platform::win32::occlusion::is_session_inactive_for_desktop()
}

/// Whether a shown, covered Windows window still draws settled updates via `CoveredDraw`
/// (covered only by other windows, not minimized, not OS-notified shell-hidden, and not in an
/// inactive desktop session).
#[doc(hidden)] pub fn draws_while_covered(life: Life, minimized: bool, defer: bool) -> bool {
    use crate::window::state::Cover;
    life.shown()
        && life.covered_by(Cover::Windows)
        && !life.covered_by(Cover::System)
        && !life.covered_by(Cover::Surface)
        && !minimized
        && !defer
}

/// Evaluates [`draws_while_covered`] for a live Windows [`Win`](crate::window::surface::Win).
pub(crate) fn win_draws_while_covered(
    life: Life,
    w: &crate::window::surface::Win,
    minimized: bool,
) -> bool {
    draws_while_covered(life, minimized, false) && !covered_draw_deferred(life, w)
}

impl crate::window::host::Host {
    /// Syncs whether the runtime keeps committed image handles across state changes while
    /// `!live_visible()` because `CoveredDraw` will redraw the settled view.
    #[doc(hidden)] pub fn sync_draws_while_covered(&mut self) {
        let draws = self
            .win
            .as_ref()
            .is_some_and(|w| win_draws_while_covered(self.life, w, w.minimized()));
        self.app.rt_mut().set_draws_while_covered(draws);
    }

    /// Before a frame draws: looks whether other windows cover the window when the last look is
    /// stale, and covers or uncovers it (`Cover::Windows`).
    #[doc(hidden)] pub fn look(&mut self) {
        if !self.life.shown() { return; }
        let Some(w) = self.win.as_mut() else { return };
        if w.minimized() { return; }
        let now = crate::time::now();
        let sys_covered = self.life.covered_by(crate::window::state::Cover::System);
        let hwnd = crate::platform::win32::hwnd(&w.window);
        if crate::platform::win32::occlusion::is_session_inactive_for_desktop() {
            w.covered_draw = w.covered_draw.step(super::covered_draw::CoveredDrawEvent::Defer);
            if let Some(hwnd) = hwnd {
                let _ = crate::platform::win32::dpi_drag::refresh_system_occluded(hwnd, sys_covered);
            }
            self.look_found(false, false, true, now);
            return;
        }
        let (look, effect) = w.native.look.step(LookEvent::Frame { now });
        w.native.look = look;
        if effect == LookEffect::None { return; }
        let (seen, shell_hidden) = match crate::platform::win32::occlusion::look(&w.window) {
            crate::platform::win32::occlusion::Found::Seen => (true, false),
            crate::platform::win32::occlusion::Found::Covered => (false, false),
            crate::platform::win32::occlusion::Found::ShellHidden => (false, true),
        };
        if shell_hidden {
            w.covered_draw = w.covered_draw.step(super::covered_draw::CoveredDrawEvent::Defer);
            if let Some(hwnd) = hwnd {
                let _ = crate::platform::win32::dpi_drag::refresh_system_occluded(hwnd, sys_covered);
            }
        }
        let moving = !shell_hidden && self.app.rt().loops_shown();
        self.look_found(seen, moving, shell_hidden, now);
        if !shell_hidden
            && let Some(hwnd) = hwnd
            && (self.life.covered_by(crate::window::state::Cover::System)
                || crate::platform::win32::dpi_drag::cached_system_occluded(hwnd))
            && !crate::platform::win32::dpi_drag::sync_system_occluded_now(hwnd)
            && self.life.covered_by(crate::window::state::Cover::System)
        {
            if self.dispatch_win32_occluded_hook(false) { return; }
            self.placement_watch.mark_dirty();
            crate::marks::mark("window.uncovered");
            let was_covered = self.life.covered();
            self.set_cover(crate::window::state::Cover::System, false);
            if was_covered && !self.life.covered() {
                if let Some(w) = self.win.as_mut() { w.damage.reset(); }
                if self.release_gpu_minimized.is_some() && !self.is_minimized_now() {
                    self.note_window_restored();
                }
            } else if !seen && self.life.covered() && let Some(w) = self.win.as_mut() && !w.minimized() {
                w.covered_draw = w.covered_draw.step(super::covered_draw::CoveredDrawEvent::Resume(now));
            }
        }
        self.sync_draws_while_covered();
    }

    /// The window's own event: its next frame looks.
    #[doc(hidden)] pub fn look_stale(&mut self) {
        if let Some(w) = self.win.as_mut() { w.native.look = w.native.look.step(LookEvent::Stale).0; }
    }

    /// The pointer reached the window, so some of it shows: no look needed.
    #[doc(hidden)] pub fn sighted(&mut self) {
        if self.win.is_none() { return; }
        self.look_found(true, false, false, crate::time::now());
    }

    fn look_found(&mut self, seen: bool, moving: bool, shell_hidden: bool, now: Instant) {
        let Some(w) = self.win.as_mut() else { return };
        w.native.look = w.native.look.step(LookEvent::Found { seen, moving, shell_hidden, now }).0;
        if seen && !self.life.covered() {
            w.covered_draw = w.covered_draw.step(super::covered_draw::CoveredDrawEvent::Drawn);
        } else if !seen && !shell_hidden && self.life.covered() && !w.minimized() {
            w.covered_draw = w.covered_draw.step(super::covered_draw::CoveredDrawEvent::Resume(now));
        }
        if self.life.covered_by(crate::window::state::Cover::Windows) != seen {
            self.sync_draws_while_covered();
            return;
        }
        // Covered mid-move: land, so the window comes back at its new place.
        if !seen { self.land_frame(); self.land_opacity_if_occluded(); }
        self.set_cover(crate::window::state::Cover::Windows, !seen);
    }
}
