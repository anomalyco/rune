//! `App::on_edr_headroom` and frame-paced coalesced EDR headroom watching across native windows.
//!
//! On macOS XDR displays, AppKit emits hundreds of
//! `NSApplicationDidChangeScreenParametersNotification` events during the ~2.25 s ramp after
//! wide-color HDR content appears (~100/s). [`EdrWatch`] coalesces those bursts so:
//! - unrelated notifications (where headroom is unchanged) request zero redraws;
//! - ramp bursts while a frame is already armed perform zero redundant samples and invoke
//!   [`App::on_edr_headroom`](crate::App::on_edr_headroom) **at most once per drawn frame**, right
//!   before `Runtime::frame` and [`Compositor::render`](crate::Compositor::render), using the
//!   freshest display sample.

use crate::EdrHeadroom;
use crate::el::Tx;

/// `App::on_edr_headroom`'s hook signature. Return `true` when state the view reads changed, or
/// `false` to skip rebuilding the UI element tree (for example when only a
/// [`Compositor`](crate::Compositor) re-tone-maps during an EDR ramp).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) type OnEdrHeadroom<S> = fn(&mut S, EdrHeadroom, &mut Tx) -> bool;

impl<S: 'static> crate::App<S> {
    /// Hear when the display hosting this window changes its Extended Dynamic Range (EDR)
    /// headroom (for example during a macOS XDR ramp, a brightness/ambient-light shift, or when
    /// the window moves between an SDR and an HDR display).
    ///
    /// Fires at most once per drawn frame while headroom ramps, right before the view commit and
    /// [`Compositor::render`](crate::Compositor::render), with the latest sanitized
    /// [`EdrHeadroom`]. Return `true` if state read by the view changed, or `false` to skip a UI
    /// view rebuild when only a compositor pass needs to re-tone-map (views that read
    /// [`Cx::edr_headroom`](crate::Cx::edr_headroom) still rebuild automatically).
    ///
    /// On headless runs and the web this hook is never called; inspect or override headroom with
    /// [`Runtime::edr_headroom`](crate::Runtime::edr_headroom) and
    /// [`Runtime::set_edr_headroom`](crate::Runtime::set_edr_headroom).
    ///
    /// ```no_run
    /// use rune::{App, AppSpec, EdrHeadroom, el};
    ///
    /// App::new(AppSpec::new("HDR", (640.0, 480.0), || EdrHeadroom::SDR, |_, _| el()))
    ///     .wide_color(true)
    ///     .on_edr_headroom(|headroom, next, _| {
    ///         *headroom = next;
    ///         false
    ///     })
    ///     .run();
    /// ```
    #[cfg_attr(target_arch = "wasm32", allow(unused_mut))]
    pub fn on_edr_headroom(mut self, f: fn(&mut S, EdrHeadroom, &mut Tx) -> bool) -> Self {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.on_edr_headroom = Some(f);
        }
        #[cfg(target_arch = "wasm32")]
        let _ = f;
        self
    }
}

/// Pure, frame-paced coalescing state machine for per-window [`EdrHeadroom`] updates.
///
/// Tracks the last committed [`EdrHeadroom`], whether an OS notification or window move marked it
/// stale (`dirty`), and whether a paced frame redraw has already been armed (`frame_armed`).
#[cfg(any(test, not(target_arch = "wasm32")))]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct EdrWatch {
    last: EdrHeadroom,
    dirty: bool,
    frame_armed: bool,
}

#[cfg(any(test, not(target_arch = "wasm32")))]
impl EdrWatch {
    /// Records the initial headroom sampled at window creation without arming a redraw or
    /// firing a change callback. Returns whether `initial` differed from the previous sample.
    #[inline]
    pub(crate) fn seed(&mut self, initial: EdrHeadroom) -> bool {
        let clean = initial.sanitized();
        let changed = self.last != clean;
        self.last = clean;
        self.dirty = false;
        self.frame_armed = false;
        changed
    }

    /// The last headroom committed for this window.
    #[cfg(test)]
    #[inline]
    pub(crate) const fn last(&self) -> EdrHeadroom {
        self.last
    }

    /// Handles an OS screen-parameter notification or display move.
    ///
    /// - When a frame is already armed (`frame_armed == true`), coalesces without calling `peek`
    ///   or requesting another redraw.
    /// - When idle, calls `peek()`. If headroom is unchanged (or unavailable), clears `dirty` and
    ///   returns `EdrNotice::Unchanged` so unrelated display notifications cause zero redraws.
    /// - When headroom changed and `wants_redraw` is `true`, marks `frame_armed = true` and
    ///   returns `EdrNotice::RequestRedraw` so [`Self::flush_for_frame`] delivers the freshest
    ///   sample once on the upcoming paced frame.
    /// - When headroom changed and `wants_redraw` is `false` (no compositor, no `on_edr_headroom`,
    ///   and the view never read `cx.edr_headroom()`), updates `last` silently and returns
    ///   `EdrNotice::SilentUpdate(sample)` with zero GPU redraw.
    pub(crate) fn on_notification(
        &mut self,
        wants_redraw: bool,
        peek: impl FnOnce() -> Option<EdrHeadroom>,
    ) -> EdrNotice {
        self.dirty = true;
        if self.frame_armed {
            return EdrNotice::Coalesced;
        }
        let Some(sample) = peek().map(EdrHeadroom::sanitized) else {
            self.dirty = false;
            return EdrNotice::Unchanged;
        };
        if sample == self.last {
            self.dirty = false;
            return EdrNotice::Unchanged;
        }
        if wants_redraw {
            self.frame_armed = true;
            EdrNotice::RequestRedraw
        } else {
            self.last = sample;
            self.dirty = false;
            EdrNotice::SilentUpdate(sample)
        }
    }

    /// Called once per drawn frame right before `Runtime::frame` / `Compositor::render`.
    ///
    /// Does zero work when neither `dirty` nor `frame_armed` is set. Otherwise clears both flags,
    /// takes one fresh sample, and returns `Some(next)` strictly when `next != self.last`.
    pub(crate) fn flush_for_frame(
        &mut self,
        sample: impl FnOnce() -> Option<EdrHeadroom>,
    ) -> Option<EdrHeadroom> {
        if !self.dirty && !self.frame_armed {
            return None;
        }
        self.dirty = false;
        self.frame_armed = false;
        let next = sample()?.sanitized();
        if next == self.last {
            return None;
        }
        self.last = next;
        Some(next)
    }

    /// Resets any armed redraw when the window becomes covered or occluded so uncovering
    /// re-samples cleanly.
    #[inline]
    pub(crate) fn reset_armed(&mut self) {
        self.frame_armed = false;
        self.dirty = true;
    }
}

/// Outcome of [`EdrWatch::on_notification`].
#[cfg(any(test, not(target_arch = "wasm32")))]
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum EdrNotice {
    /// A redraw is already armed for this frame; notification coalesced with zero OS query.
    Coalesced,
    /// Headroom was unavailable or unchanged; no redraw needed.
    Unchanged,
    /// Headroom changed and a listener (compositor, `on_edr_headroom`, or `Cx::edr_headroom`)
    /// wants a paced frame.
    RequestRedraw,
    /// Headroom changed with no redraw listener; update runtime storage without scheduling paint.
    SilentUpdate(EdrHeadroom),
}

#[cfg(not(target_arch = "wasm32"))]
impl crate::window::host::Host {
    #[inline]
    fn wants_edr_watch(&self) -> bool {
        self.wide_color || self.app.watches_edr() || self.app.rt().host.edr_headroom_read
    }

    #[inline]
    fn wants_edr_redraw(&self) -> bool {
        self.app.has_compositor()
            || self.app.watches_edr()
            || self.app.rt().host.edr_headroom_read
    }

    fn sample_edr_headroom(&self, allow_main_fallback: bool) -> Option<EdrHeadroom> {
        #[cfg(target_os = "macos")]
        {
            self.win
                .as_ref()
                .and_then(|w| crate::platform::macos::edr::window_edr_headroom(&w.window))
                .or_else(|| {
                    allow_main_fallback
                        .then(crate::platform::macos::edr::main_screen_edr_headroom)
                        .flatten()
                })
        }
        #[cfg(target_os = "windows")]
        {
            let _ = allow_main_fallback;
            let surface = self.win.as_ref().and_then(|w| w.surface.as_ref())?;
            let (gpu, _) = self.gpu.as_ref()?;
            EdrHeadroom::from_display_hdr_info(&surface.display_hdr_info(&gpu.adapter))
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            let _ = allow_main_fallback;
            Some(EdrHeadroom::SDR)
        }
    }

    /// Samples initial [`EdrHeadroom`] when a native window is created and installs the platform
    /// change observer when the window uses `wide_color` or registered `on_edr_headroom`.
    pub(in crate::window) fn init_edr_headroom(&mut self) {
        let initial = self.sample_edr_headroom(true).unwrap_or(EdrHeadroom::SDR);
        let _ = self.edr_watch.seed(initial);
        let _ = self.app.rt_mut().sync_edr_headroom(initial);
        self.ensure_edr_observer();
    }

    /// Lazily installs the macOS `NSNotificationCenter` observer once a window opts into
    /// `wide_color`, sets `on_edr_headroom`, or commits a view that reads `Cx::edr_headroom`.
    pub(in crate::window) fn ensure_edr_observer(&mut self) {
        #[cfg(target_os = "macos")]
        {
            if !self.wants_edr_watch() {
                return;
            }
            let Some(w) = self.win.as_mut() else { return };
            if w.native.edr_observer.is_some() {
                return;
            }
            let handle = self.native_handle.clone();
            let wake = std::sync::Arc::new(move || {
                handle.send(crate::window::WakeEvent::EdrChanged);
            });
            w.native.edr_observer = crate::platform::macos::edr::EdrObserver::new(&w.window, wake);
        }
    }

    /// Handles `WakeEvent::EdrChanged` emitted by the coalesced macOS `EdrObserver`.
    #[cfg(target_os = "macos")]
    pub(in crate::window) fn handle_edr_changed_wake(&mut self) {
        if let Some(w) = &self.win
            && let Some(obs) = &w.native.edr_observer
        {
            // Clear *before* peeking so any notification arriving mid-query queues a follow-up.
            obs.clear_queued();
        }
        self.note_edr_screen_change();
    }

    /// Checks whether EDR headroom shifted after a screen notification, window move, or uncover,
    /// requesting at most one paced redraw per frame when a listener cares.
    pub(in crate::window) fn note_edr_screen_change(&mut self) {
        if !self.wants_edr_watch() {
            return;
        }
        let wants_redraw = self.wants_edr_redraw();
        let notice = {
            let win = self.win.as_ref();
            #[cfg(target_os = "windows")]
            let gpu = self.gpu.as_ref();
            self.edr_watch.on_notification(wants_redraw, || {
                #[cfg(target_os = "macos")]
                {
                    win.and_then(|w| crate::platform::macos::edr::window_edr_headroom(&w.window))
                }
                #[cfg(target_os = "windows")]
                {
                    let surface = win.and_then(|w| w.surface.as_ref())?;
                    let (gpu, _) = gpu?;
                    EdrHeadroom::from_display_hdr_info(&surface.display_hdr_info(&gpu.adapter))
                }
                #[cfg(not(any(target_os = "macos", target_os = "windows")))]
                {
                    let _ = win;
                    None
                }
            })
        };
        match notice {
            EdrNotice::Coalesced | EdrNotice::Unchanged => {}
            EdrNotice::SilentUpdate(sample) => {
                let _ = self.app.rt_mut().sync_edr_headroom(sample);
            }
            EdrNotice::RequestRedraw => {
                if let Some(w) = &self.win {
                    w.request_redraw();
                }
            }
        }
    }

    /// Samples the latest [`EdrHeadroom`] once at the start of a drawn frame when a notification
    /// or move is pending, updating runtime storage and running `App::on_edr_headroom` at most
    /// once per frame. Returns `true` when headroom changed (so loop-only stepping is disabled).
    pub(in crate::window) fn flush_edr_for_frame(&mut self) -> bool {
        #[cfg(target_os = "macos")]
        if let Some(w) = &self.win
            && let Some(obs) = &w.native.edr_observer
        {
            obs.clear_queued();
        }
        let next = {
            let win = self.win.as_ref();
            #[cfg(target_os = "windows")]
            let gpu = self.gpu.as_ref();
            self.edr_watch.flush_for_frame(|| {
                #[cfg(target_os = "macos")]
                {
                    win.and_then(|w| crate::platform::macos::edr::window_edr_headroom(&w.window))
                }
                #[cfg(target_os = "windows")]
                {
                    let surface = win.and_then(|w| w.surface.as_ref())?;
                    let (gpu, _) = gpu?;
                    EdrHeadroom::from_display_hdr_info(&surface.display_hdr_info(&gpu.adapter))
                }
                #[cfg(not(any(target_os = "macos", target_os = "windows")))]
                {
                    let _ = win;
                    None
                }
            })
        };
        let Some(next) = next else { return false };
        let _ = self.app.rt_mut().sync_edr_headroom(next);
        if self.app.watches_edr() {
            self.app.run_on_edr(next);
        }
        true
    }
}

#[cfg(test)]
#[path = "edr_tests.rs"]
mod tests;
