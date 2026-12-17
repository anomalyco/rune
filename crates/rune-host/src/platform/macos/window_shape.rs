//! Rounded corners and shadow re-sampling for transparent macOS windows.
//!
//! A transparent, borderless window has no frame to round it, so
//! `MacWindowOptions::corner_radius` rounds the content view's layer. wgpu's CAMetalLayer and
//! the native material views are its sublayers, so `masksToBounds` clips them all.
//!
//! The window server draws a transparent window's shadow from the window's pixels. It samples
//! them when the window orders in or changes size, usually before Rune's frame for that state
//! has landed, and keeps the outline of an empty or older frame. `-[NSWindow invalidateShadow]`
//! asks it to sample again. [`Resample`] decides when: once, after the first frame presented
//! since a show, resize, scale change or launcher prewarm has reached the screen — either when
//! Metal's presented handler runs (`present_time::metal::Log::landed`, including frames whose
//! `presentedTime` is `0.0`), or at the start of the next run loop turn once a
//! `presentsWithTransaction` frame's Core Animation transaction has committed. Calling earlier
//! would sample the old pixels again; ordinary frames never call it.

use crate::frame::present_time::metal::{wake_main, Log};
use rune_objc::app_kit::NSWindow;
use rune_objc::quartz_core::{kCACornerCurveCircular, kCACornerCurveContinuous};
use rune_objc::{BOOL, Retained, from_objc_bool, msg_send};
use std::cell::Cell;
use std::sync::Arc;

/// Rounds the window's content layer when the options ask for it and the window is
/// transparent and borderless. Runs on each native creation, after wgpu adds its layer.
#[allow(unsafe_code)]
#[doc(hidden)] pub fn apply_corners(window: &winit::window::Window, options: &crate::MacWindowOptions, transparent: bool, borderless: bool) {
    let Some(radius) = options.corner_radius.filter(|_| transparent && borderless) else { return };
    let Some(view) = super::geometry::rune_content_view(window) else { return };
    let Some(layer) = view.layer() else { return };
    layer.set_corner_radius(f64::from(radius));
    // SAFETY: AppKit and Core Animation calls on the main thread; curve constants are immutable.
    unsafe {
        let curve = if options.corner_curve_circular { kCACornerCurveCircular } else { kCACornerCurveContinuous };
        layer.set_corner_curve(curve);
    }
    layer.set_masks_to_bounds(true);
}

/// When to re-sample a transparent window's shadow. Drawables are numbered by [`Log`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum Resample {
    #[default]
    Idle,
    /// Once the next frame presents.
    NextFrame,
    /// Once drawable `n` is on screen.
    OnScreen(u64),
}

impl Resample {
    /// Ordered in or revealed. The last presented drawable (0 for none) will do, since a
    /// reveal of cached pixels draws nothing new. A frame already awaited stays awaited.
    #[doc(hidden)] pub fn shown(&mut self, last: u64) {
        if *self == Resample::Idle { *self = if last > 0 { Resample::OnScreen(last) } else { Resample::NextFrame }; }
    }

    /// Resized, rescaled or prewarmed: only a frame drawn for the new state will do.
    #[doc(hidden)] pub fn redraw(&mut self) { *self = Resample::NextFrame; }

    /// Drawable `n` was presented.
    #[doc(hidden)] pub fn presented(&mut self, n: u64) {
        if *self == Resample::NextFrame { *self = Resample::OnScreen(n); }
    }

    #[doc(hidden)] pub fn hidden(&mut self) { *self = Resample::Idle; }

    /// A run loop turn, with the newest drawable on screen. True once: re-sample now.
    #[doc(hidden)] pub fn turn(&mut self, on_screen: u64) -> bool {
        let due = self.due(on_screen);
        if due { *self = Resample::Idle; }
        due
    }

    /// Whether the drawable it awaits is already on screen.
    fn due(self, on_screen: u64) -> bool { matches!(self, Resample::OnScreen(n) if on_screen >= n) }
}

/// Whether a window re-samples its shadow: transparent, with the system shadow on.
#[allow(unsafe_code)]
#[doc(hidden)] pub fn resamples(window: &winit::window::Window, transparent: bool) -> bool {
    transparent
        && super::geometry::rune_ns_window(window).is_some_and(|w| {
            // SAFETY: `w` is a live `NSWindow` on the main thread; `hasShadow` returns `BOOL`.
            let has: BOOL = unsafe { msg_send![&*w, hasShadow] };
            from_objc_bool(has)
        })
}

/// Pure state machine for [`Shadow`], combining Metal's presented-handler watermark
/// ([`Log::landed`], which includes `presentedTime == 0.0`) with drawables presented inside a
/// Core Animation transaction (`presentsWithTransaction = YES`), for which Metal may never
/// invoke a presented handler.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct ShadowState {
    #[doc(hidden)] pub resample: Resample,
    /// The drawable the last frame presented.
    #[doc(hidden)] pub last: u64,
    /// Newest drawable presented in a Core Animation transaction during the current run loop turn.
    #[doc(hidden)] pub tx_pending: u64,
    /// Newest transactional drawable whose run loop turn has ended and committed.
    #[doc(hidden)] pub tx_committed: u64,
}

impl ShadowState {
    #[doc(hidden)] pub fn shown(&mut self) { self.resample.shown(self.last); }
    #[doc(hidden)] pub fn redraw(&mut self) { self.resample.redraw(); }
    #[doc(hidden)] pub fn hidden(&mut self) { self.resample.hidden(); }

    /// Drawable `n` was presented (`transactional`: acquired with `presentsWithTransaction = YES`).
    #[doc(hidden)] pub fn presented(&mut self, n: u64, transactional: bool) {
        self.last = n;
        if transactional { self.tx_pending = self.tx_pending.max(n); }
        self.resample.presented(n);
    }

    /// Start of a run loop turn (after the previous turn's Core Animation transaction committed).
    /// Returns `true` once when `invalidateShadow` should run now.
    #[doc(hidden)] pub fn turn(&mut self, landed: u64) -> bool {
        self.tx_committed = self.tx_committed.max(self.tx_pending);
        self.resample.turn(landed.max(self.tx_committed))
    }

    /// Whether a drawable is still awaited and `Log::watch` should stay armed.
    #[doc(hidden)] pub fn watching(self) -> bool { self.resample != Resample::Idle }

    /// Whether the awaited drawable already landed or will commit at the end of this run loop
    /// turn, so no presented handler will wake the next turn.
    #[doc(hidden)] pub fn needs_wake(self, landed: u64) -> bool {
        self.resample.due(landed.max(self.tx_committed).max(self.tx_pending))
    }

    /// Whether nothing is awaited and no transactional present is waiting to be promoted on turn.
    fn is_idle(self) -> bool { !self.watching() && self.tx_pending <= self.tx_committed }
}

/// One window's shadow re-sampling, fed by its hooked layer's [`Log`].
#[doc(hidden)] pub struct Shadow {
    #[doc(hidden)] pub window: Retained<NSWindow>,
    #[doc(hidden)] pub log: Arc<Log>,
    #[doc(hidden)] pub state: Cell<ShadowState>,
}

impl Shadow {
    /// `first`: the window is on screen (or prewarming) and its first frame is coming.
    #[doc(hidden)] pub fn new(window: &winit::window::Window, log: Arc<Log>, first: bool) -> Option<Self> {
        let shadow = Shadow { window: super::geometry::rune_ns_window(window)?, log, state: Cell::default() };
        if first { shadow.update(ShadowState::redraw); }
        Some(shadow)
    }

    #[doc(hidden)] pub fn shown(&self) { self.update(ShadowState::shown); }
    #[doc(hidden)] pub fn redraw(&self) { self.update(ShadowState::redraw); }
    #[doc(hidden)] pub fn hidden(&self) { self.update(ShadowState::hidden); }

    /// Records a presented frame (`transactional`: acquired with `presentsWithTransaction = YES`).
    #[doc(hidden)] pub fn presented(&self, transactional: bool) {
        let n = self.log.last_acquired();
        self.update(|s| s.presented(n, transactional));
    }

    /// At the start of each run loop turn.
    #[doc(hidden)] pub fn turn(&self) {
        let mut state = self.state.get();
        if state.is_idle() { return; }
        let invalidate = state.turn(self.log.landed());
        self.state.set(state);
        if invalidate {
            self.window.invalidate_shadow();
        }
        self.log.watch(state.watching());
    }

    fn update(&self, f: impl FnOnce(&mut ShadowState)) {
        let mut state = self.state.get();
        f(&mut state);
        self.state.set(state);
        self.log.watch(state.watching());
        // Its drawable already landed (or will commit with this turn's transaction), so no
        // presented handler will wake the next turn.
        if state.needs_wake(self.log.landed()) { wake_main(); }
    }
}
