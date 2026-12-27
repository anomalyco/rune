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
#[doc(hidden)] pub type OnEdrHeadroom<S> = fn(&mut S, EdrHeadroom, &mut Tx) -> bool;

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

/// Explicit phase of [`EdrWatch`]; makes armed-but-clean states unrepresentable.
#[cfg(any(test, feature = "test-hooks", not(target_arch = "wasm32")))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum WatchPhase {
    /// Last committed headroom matches the latest observed display notification.
    #[default]
    Clean,
    /// Marked stale (for example after occlusion reset or while no live surface exists yet); the
    /// next drawn frame re-samples once.
    Stale,
    /// A headroom change armed one paced frame redraw; further notifications coalesce without
    /// querying the OS until the frame flushes.
    FrameArmed,
}

/// Outcome of querying a window's display EDR headroom.
#[cfg(any(test, feature = "test-hooks", not(target_arch = "wasm32")))]
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub enum EdrSample {
    /// No live surface exists yet; keep `last` untouched and keep [`EdrWatch`] in `Stale` so it
    /// re-samples once a surface attaches.
    NoSurface,
    /// A live surface was queried, and the backend reported no verified HDR metadata; resolves
    /// explicitly to [`EdrHeadroom::SDR`] so stale `> 1.0` headroom never lingers.
    Unverified,
    /// A live surface or screen reported an explicit headroom value (sanitized before commit).
    Reported(EdrHeadroom),
}

#[cfg(any(test, feature = "test-hooks", not(target_arch = "wasm32")))]
impl EdrSample {
    /// Classifies a raw OS query result based on whether a live surface is attached.
    #[inline]
    #[doc(hidden)] pub fn from_query(has_surface: bool, sample: Option<EdrHeadroom>) -> Self {
        match sample {
            Some(h) => Self::Reported(h),
            None if has_surface => Self::Unverified,
            None => Self::NoSurface,
        }
    }

    /// Resolves to the sanitized [`EdrHeadroom`], or `None` when no live surface exists yet.
    #[inline]
    fn resolve(self) -> Option<EdrHeadroom> {
        match self {
            Self::NoSurface => None,
            Self::Unverified => Some(EdrHeadroom::SDR),
            Self::Reported(h) => Some(h.sanitized()),
        }
    }
}

/// Pure, frame-paced coalescing state machine for per-window [`EdrHeadroom`] updates.
///
/// Cross-platform headroom contract:
/// - **macOS**: queried from the hosting `NSScreen` (with main-screen fallback on init).
/// - **iOS**: sampled per frame via `UIScreen` (`currentEDRHeadroom` / `potentialEDRHeadroom`,
///   iOS 16+) in `platform::ios::view::step`.
/// - **Windows**: derived from `wgpu::Surface::display_hdr_info` DXGI luminance while HDR output
///   is active, or [`EdrHeadroom::SDR`] when SDR output is active.
/// - **Wayland / X11 / Android**: queries `wgpu::Surface::display_hdr_info` and falls back
///   explicitly to [`EdrHeadroom::SDR`] whenever a live surface reports no verified HDR info;
///   never synthesizes `> 1.0` headroom when unverified.
/// - **Web (`wasm32`) / headless**: reports [`EdrHeadroom::SDR`] unless explicitly overridden via
///   [`Runtime::set_edr_headroom`](crate::Runtime::set_edr_headroom).
#[cfg(any(test, feature = "test-hooks", not(target_arch = "wasm32")))]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[doc(hidden)] pub struct EdrWatch {
    #[doc(hidden)] pub last: EdrHeadroom,
    #[doc(hidden)] pub phase: WatchPhase,
}

#[cfg(any(test, feature = "test-hooks", not(target_arch = "wasm32")))]
impl EdrWatch {
    /// Records the initial headroom sampled at window creation without arming a redraw or
    /// firing a change callback. Returns whether `initial` differed from the previous sample.
    #[inline]
    #[doc(hidden)] pub fn seed(&mut self, initial: EdrHeadroom) -> bool {
        let clean = initial.sanitized();
        let changed = self.last != clean;
        self.last = clean;
        self.phase = WatchPhase::Clean;
        changed
    }

    /// The last headroom committed for this window.
    #[cfg(any(test, feature = "test-hooks"))]
    #[inline]
    #[doc(hidden)] pub const fn last(&self) -> EdrHeadroom {
        self.last
    }

    /// Whether the watch is waiting in `Stale` to re-sample on the next frame or notification.
    #[cfg(any(test, feature = "test-hooks"))]
    #[inline]
    #[doc(hidden)] pub const fn is_stale(&self) -> bool {
        matches!(self.phase, WatchPhase::Stale)
    }

    /// Handles an OS screen-parameter notification or display move.
    ///
    /// - In `FrameArmed`, coalesces without calling `peek` or requesting another redraw.
    /// - In `Clean` / `Stale`, calls `peek()`:
    ///   - [`EdrSample::NoSurface`] leaves `last` unchanged, marks the watch `Stale`, and returns
    ///     `EdrNotice::Unchanged` without scheduling a redraw before a surface exists.
    ///   - [`EdrSample::Unverified`] resolves to [`EdrHeadroom::SDR`] (resetting any stale `> 1.0`
    ///     value when a live surface no longer reports HDR metadata).
    ///   - [`EdrSample::Reported`] sanitizes the reading before comparison.
    /// - When the resolved headroom matches `last`, transitions to `Clean` with
    ///   `EdrNotice::Unchanged` so unrelated notifications cause zero redraws.
    /// - When headroom changed and `wants_redraw` is `true`, transitions to `FrameArmed` and
    ///   returns `EdrNotice::RequestRedraw` so [`Self::flush_for_frame`] delivers the freshest
    ///   sample once on the upcoming paced frame.
    /// - When headroom changed and `wants_redraw` is `false` (no compositor, no `on_edr_headroom`,
    ///   and the view never read `cx.edr_headroom()`), updates `last` silently and returns
    ///   `EdrNotice::SilentUpdate(sample)` with zero GPU redraw.
    #[doc(hidden)] pub fn on_notification(
        &mut self,
        wants_redraw: bool,
        peek: impl FnOnce() -> EdrSample,
    ) -> EdrNotice {
        if self.phase == WatchPhase::FrameArmed {
            return EdrNotice::Coalesced;
        }
        let Some(sample) = peek().resolve() else {
            self.phase = WatchPhase::Stale;
            return EdrNotice::Unchanged;
        };
        if sample == self.last {
            self.phase = WatchPhase::Clean;
            return EdrNotice::Unchanged;
        }
        if wants_redraw {
            self.phase = WatchPhase::FrameArmed;
            EdrNotice::RequestRedraw
        } else {
            self.last = sample;
            self.phase = WatchPhase::Clean;
            EdrNotice::SilentUpdate(sample)
        }
    }

    /// Called once per drawn frame right before `Runtime::frame` / `Compositor::render`.
    ///
    /// Does zero work when `Clean`. When `Stale` or `FrameArmed`, takes one fresh sample:
    /// - [`EdrSample::NoSurface`] stays `Stale` and returns `None` so sampling runs once a surface
    ///   is attached.
    /// - [`EdrSample::Unverified`] resolves to [`EdrHeadroom::SDR`] and transitions to `Clean`,
    ///   delivering `Some(EdrHeadroom::SDR)` if `last` previously held `> 1.0` headroom.
    /// - [`EdrSample::Reported`] sanitizes, transitions to `Clean`, and returns `Some(next)`
    ///   strictly when `next != self.last`.
    #[doc(hidden)] pub fn flush_for_frame(
        &mut self,
        sample: impl FnOnce() -> EdrSample,
    ) -> Option<EdrHeadroom> {
        if self.phase == WatchPhase::Clean {
            return None;
        }
        let Some(next) = sample().resolve() else {
            self.phase = WatchPhase::Stale;
            return None;
        };
        self.phase = WatchPhase::Clean;
        if next == self.last {
            return None;
        }
        self.last = next;
        Some(next)
    }

    /// Resets any armed redraw when the window becomes covered or occluded so uncovering or the
    /// next drawn frame re-samples cleanly.
    #[inline]
    #[doc(hidden)] pub fn reset_armed(&mut self) {
        self.phase = WatchPhase::Stale;
    }
}

/// Outcome of [`EdrWatch::on_notification`].
#[cfg(any(test, feature = "test-hooks", not(target_arch = "wasm32")))]
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub enum EdrNotice {
    /// A redraw is already armed for this frame; notification coalesced with zero OS query.
    Coalesced,
    /// No surface exists yet, or headroom was unchanged; no redraw needed.
    Unchanged,
    /// Headroom changed and a listener (compositor, `on_edr_headroom`, or `Cx::edr_headroom`)
    /// wants a paced frame.
    RequestRedraw,
    /// Headroom changed with no redraw listener; update runtime storage without scheduling paint.
    SilentUpdate(EdrHeadroom),
}

/// Reads verified per-window EDR headroom without inventing `> 1.0` values on platforms whose
/// backend has not reported HDR luminance or headroom metadata.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
fn query_window_edr(
    win: Option<&crate::window::surface::Win>,
    gpu: Option<&(std::sync::Arc<crate::render::Gpu>, crate::render::Renderer)>,
    allow_main_fallback: bool,
) -> EdrSample {
    let has_surface = win.and_then(|w| w.surface.as_ref()).is_some();
    #[cfg(target_os = "macos")]
    {
        let _ = gpu;
        let sample = win
            .and_then(|w| crate::platform::macos::edr::window_edr_headroom(&w.window))
            .or_else(|| {
                allow_main_fallback
                    .then(crate::platform::macos::edr::main_screen_edr_headroom)
                    .flatten()
            });
        EdrSample::from_query(has_surface, sample)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = allow_main_fallback;
        #[cfg(all(unix, not(any(target_os = "ios", target_os = "android"))))]
        let wayland_sample =
            win.and_then(|w| crate::window::surface::wayland_color::window_edr_headroom(&w.window));
        #[cfg(not(all(unix, not(any(target_os = "ios", target_os = "android")))))]
        let wayland_sample: Option<EdrHeadroom> = None;
        let sample = wayland_sample.or_else(|| {
            win.and_then(|w| w.surface.as_ref())
                .zip(gpu)
                .and_then(|(surface, (gpu, _))| {
                    from_display_hdr_info(&surface.display_hdr_info(&gpu.adapter))
                })
        });
        EdrSample::from_query(has_surface && gpu.is_some(), sample)
    }
}

/// Derives [`EdrHeadroom`] from a [`rune_gpu::DisplayHdrInfo`] snapshot (Apple `headroom` when
/// populated, or Windows DXGI `max_nits / sdr_white_nits` when HDR output is active). Returns
/// `None` when the backend reported no usable HDR or SDR signal.
#[cfg(any(
    test, feature = "test-hooks",
    not(any(target_arch = "wasm32", target_os = "macos", target_os = "ios", target_os = "android"))
))]
#[doc(hidden)] pub fn from_display_hdr_info(info: &rune_gpu::DisplayHdrInfo) -> Option<EdrHeadroom> {
    if let Some(h) = info.headroom
        && (h.current.is_some() || h.potential.is_some() || h.reference.is_some())
    {
        let current = h.current.unwrap_or(1.0);
        let potential = h.potential.unwrap_or(current);
        return Some(EdrHeadroom::new(current, potential, h.reference));
    }
    let hdr_active = info.coarse.and_then(|c| c.high_dynamic_range);
    if let Some(lum) = info.luminance {
        if hdr_active == Some(false) {
            return Some(EdrHeadroom::SDR);
        }
        if let (Some(max_nits), Some(sdr_nits)) = (lum.max_nits, lum.sdr_white_nits)
            && max_nits.is_finite()
            && sdr_nits.is_finite()
            && max_nits > 0.0
            && sdr_nits > 0.0
        {
            let ratio = max_nits / sdr_nits;
            let potential = rune_el::runtime::cx::edr_headroom::sanitize_factor(ratio);
            let current = if hdr_active == Some(true) { potential } else { 1.0 };
            return Some(EdrHeadroom::new(current, potential, None));
        }
    }
    (hdr_active == Some(false)).then_some(EdrHeadroom::SDR)
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
impl crate::window::host::Host {
    #[inline]
    fn wants_edr_watch(&self) -> bool {
        self.wide_color || self.app.watches_edr() || self.app.rt().host.edr_headroom_read
    }

    #[inline]
    fn wants_edr_redraw(&self) -> bool {
        self.app.has_compositor() || self.app.watches_edr() || self.app.rt().host.edr_headroom_read
    }

    /// Samples initial [`EdrHeadroom`] when a native window is created and installs the platform
    /// change observer when the window uses `wide_color` or registered `on_edr_headroom`.
    /// Falls back explicitly to [`EdrHeadroom::SDR`] when the backend reports no verified HDR info.
    #[doc(hidden)] pub fn init_edr_headroom(&mut self) {
        match query_window_edr(self.win.as_ref(), self.gpu.as_ref(), true).resolve() {
            Some(initial) => {
                let _ = self.edr_watch.seed(initial);
                let _ = self.app.rt_mut().sync_edr_headroom(initial);
            }
            None => {
                let _ = self.edr_watch.seed(EdrHeadroom::SDR);
                self.edr_watch.reset_armed();
                let _ = self.app.rt_mut().sync_edr_headroom(EdrHeadroom::SDR);
            }
        }
        self.ensure_edr_observer();
    }

    /// Lazily installs the macOS `NSNotificationCenter` observer once a window opts into
    /// `wide_color`, sets `on_edr_headroom`, or commits a view that reads `Cx::edr_headroom`.
    #[doc(hidden)] pub fn ensure_edr_observer(&mut self) {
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
    #[doc(hidden)] pub fn handle_edr_changed_wake(&mut self) {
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
    #[doc(hidden)] pub fn note_edr_screen_change(&mut self) {
        if !self.wants_edr_watch() {
            return;
        }
        let wants_redraw = self.wants_edr_redraw();
        let notice = {
            let win = self.win.as_ref();
            let gpu = self.gpu.as_ref();
            self.edr_watch
                .on_notification(wants_redraw, || query_window_edr(win, gpu, false))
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
    #[doc(hidden)] pub fn flush_edr_for_frame(&mut self) -> bool {
        #[cfg(target_os = "macos")]
        if let Some(w) = &self.win
            && let Some(obs) = &w.native.edr_observer
        {
            obs.clear_queued();
        }
        let next = {
            let win = self.win.as_ref();
            let gpu = self.gpu.as_ref();
            self.edr_watch
                .flush_for_frame(|| query_window_edr(win, gpu, false))
        };
        let Some(next) = next else { return false };
        let _ = self.app.rt_mut().sync_edr_headroom(next);
        if self.app.watches_edr() {
            self.app.run_on_edr(next);
        }
        true
    }
}
