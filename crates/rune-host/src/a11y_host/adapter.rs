//! Desktop platform accessibility adapter wrapper (`windows`, `macos`, `linux`),
//! or an uninhabited zero-cost enum when OS desktop accessibility is compiled out.

#[cfg(all(feature = "accessibility", any(target_os = "windows", target_os = "macos", target_os = "linux")))]
use rune_runtime::runtime::semantic::{AccessibilityLink, Actions, Activation, env_a11y_disabled, throttle};
#[cfg(all(feature = "accessibility", target_os = "linux"))]
use crate::a11y::Deactivation;
#[cfg(all(feature = "accessibility", target_os = "linux"))]
use super::unix;
#[cfg(all(feature = "accessibility", target_os = "macos"))]
use super::macos;
#[cfg(all(feature = "accessibility", target_os = "windows"))]
use crate::a11y::tree;
#[cfg(all(feature = "accessibility", target_os = "windows"))]
use super::windows;

/// One surface's platform adapter.
#[cfg(all(feature = "accessibility", any(target_os = "windows", target_os = "macos", target_os = "linux")))]
#[doc(hidden)] pub struct Adapter {
    link: AccessibilityLink,
    throttle: throttle::State,
    last_sync_dur: std::time::Duration,
    #[cfg(target_os = "windows")]
    inner: windows::Adapter,
    #[cfg(target_os = "macos")]
    inner: macos::Adapter,
    #[cfg(target_os = "linux")]
    inner: unix::Adapter,
}

#[cfg(all(feature = "accessibility", any(target_os = "windows", target_os = "macos", target_os = "linux")))]
impl Adapter {
    /// An adapter for `window`, waking its host with `wake`.
    #[allow(unused_variables)]
    #[doc(hidden)] pub fn new(window: &winit::window::Window, wake: crate::Waker) -> Option<Self> {
        if env_a11y_disabled() { return None; }
        let link = AccessibilityLink::with_wake(wake);
        #[cfg(target_os = "windows")]
        return windows::Adapter::new(window, Activation(link.shared.clone()), Actions(link.shared.clone()))
            .map(|inner| Adapter { link, throttle: throttle::State::default(), last_sync_dur: std::time::Duration::ZERO, inner });
        #[cfg(target_os = "macos")]
        return macos::Adapter::new(window, Activation(link.shared.clone()), Actions(link.shared.clone()))
            .map(|inner| Adapter { link, throttle: throttle::State::default(), last_sync_dur: std::time::Duration::ZERO, inner });
        #[cfg(target_os = "linux")]
        return Self::surface(link);
    }

    /// An adapter for a surface with no winit window (a Linux layer surface), on platforms where
    /// the tree needs no window handle.
    #[allow(unused_variables, dead_code)]
    #[doc(hidden)] pub fn windowless(wake: crate::Waker) -> Option<Self> {
        Self::windowless_gated(wake, env_a11y_disabled())
    }

    #[allow(unused_variables, dead_code)]
    #[doc(hidden)] pub fn windowless_gated(wake: crate::Waker, env_disabled: bool) -> Option<Self> {
        if env_disabled { return None; }
        #[cfg(target_os = "linux")]
        return Self::surface(AccessibilityLink::with_wake(wake));
        #[cfg(not(target_os = "linux"))]
        None
    }

    #[cfg(target_os = "linux")]
    fn surface(link: AccessibilityLink) -> Option<Self> {
        let shared = &link.shared;
        let inner = unix::Adapter::new(Activation(shared.clone()), Actions(shared.clone()), Deactivation(shared.clone()));
        Some(Adapter { link, throttle: throttle::State::default(), last_sync_dur: std::time::Duration::ZERO, inner })
    }



    /// The window gained or lost key focus. Windows tracks it from the window's own messages.
    #[allow(unused_variables)]
    #[doc(hidden)] pub fn focus(&mut self, focused: bool) {
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        self.inner.focus(focused);
    }

    /// Where the surface is on screen, outer frame and content, in physical pixels: AT-SPI
    /// places the tree from it.
    #[allow(unused_variables)]
    #[doc(hidden)] pub fn bounds(&mut self, outer: [f64; 4], inner: [f64; 4]) {
        #[cfg(target_os = "linux")]
        self.inner.bounds(outer, inner);
    }

    /// Runs what the adapter heard on `rt`, then sends the tree's changes. Returns whether
    /// actions were queued, which need a frame. `name` names the root when the runtime has no
    /// window title.
    #[doc(hidden)] pub fn service_core(&mut self, rt: &mut crate::runtime::RuntimeCore, name: &str) -> bool {
        let queued = self.receive_core(rt, name);
        self.sync_immediate(rt);
        queued
    }

    /// Runs what the adapter heard on `rt`, then sends the tree's changes through the desktop
    /// motion-deferral and commit pacer (`receive_core` + `sync_core`). Callers must fold
    /// [`Self::sync_deadline`] into their host wake deadline so deferred updates flush on time.
    #[doc(hidden)] pub fn service_paced_core(&mut self, rt: &mut crate::runtime::RuntimeCore, name: &str) -> bool {
        let queued = self.receive_core(rt, name);
        self.sync_core(rt);
        queued
    }

    /// Runs what the adapter heard on `rt`: activation, deactivation and actions. True when
    /// an action was queued for the next frame.
    #[doc(hidden)] pub fn receive_core(&mut self, rt: &mut crate::runtime::RuntimeCore, name: &str) -> bool {
        let queued = self.link.receive(rt, name);
        if !rt.a11y_active() {
            self.throttle.reset();
            self.last_sync_dur = std::time::Duration::ZERO;
            #[cfg(target_os = "windows")]
            self.inner.clear_pending_events();
            #[cfg(target_os = "macos")]
            self.inner.deactivate();
        } else {
            #[cfg(target_os = "macos")]
            self.inner.ensure_active();
        }
        queued
    }

    /// Tells assistive clients the window's content changed, so one that looked before this
    /// adapter existed asks again.
    #[cfg(target_os = "windows")]
    #[doc(hidden)] pub fn notify_structure(&self) {
        self.inner.notify(tree::Changes { structure: true, moved: false }, false, crate::time::now());
    }

    /// Wake deadline for a deferred scroll/drag/poll tree update (or Windows/macOS idle
    /// deactivation lease / debounced root WinEvent), so `Host::wake_deadline` flushes even when
    /// redraws stop arriving.
    #[doc(hidden)] pub fn sync_deadline(&self) -> Option<crate::time::Instant> {
        let throttle = self.throttle.deadline();
        #[cfg(any(target_os = "windows", target_os = "macos"))]
        {
            let min_opt = |a: Option<crate::time::Instant>, b: Option<crate::time::Instant>| match (a, b) {
                (Some(x), Some(y)) => Some(x.min(y)),
                (x, y) => x.or(y),
            };
            let due = min_opt(throttle, self.inner.idle_deadline());
            #[cfg(target_os = "windows")]
            return min_opt(due, self.inner.pending_win_event_deadline());
            #[cfg(target_os = "macos")]
            return due;
        }
        #[cfg(not(any(target_os = "windows", target_os = "macos")))]
        throttle
    }

    /// True while geometry-only updates are deferred in [`throttle::State::Defer`] waiting for
    /// active motion to settle.
    #[doc(hidden)] pub fn is_deferred(&self) -> bool {
        self.throttle.is_deferred()
    }

    /// Sends the tree's changes since the last update, deferring geometry-only updates while
    /// non-streaming motion runs and pacing streaming / background poll commits adaptively.
    #[doc(hidden)] pub fn sync_core(&mut self, rt: &mut crate::runtime::RuntimeCore) {
        #[cfg(any(target_os = "windows", target_os = "macos"))]
        let now = crate::time::now();
        #[cfg(any(target_os = "windows", target_os = "macos"))]
        if self.inner.try_deactivate_idle(now) {
            #[cfg(target_os = "windows")]
            self.inner.clear_pending_events();
            self.throttle.reset();
            self.last_sync_dur = std::time::Duration::ZERO;
            return;
        }
        let synced = self.link.sync_paced_in_place(
            rt,
            &mut self.throttle,
            &mut self.last_sync_dur,
            crate::time::now,
            &mut self.inner,
            |_| {},
        );
        if synced {
            #[cfg(target_os = "windows")]
            self.inner.notify(rt.a11y_changes(), rt.a11y_motion_active(), crate::time::now());
        } else {
            #[cfg(target_os = "windows")]
            if rt.a11y_motion_active() {
                self.inner.defer_pending_events_for_motion();
            } else {
                self.inner.flush_pending_events(now);
            }
        }
    }

    fn sync_immediate(&mut self, rt: &mut crate::runtime::RuntimeCore) {
        #[cfg(any(target_os = "windows", target_os = "macos"))]
        let now = crate::time::now();
        #[cfg(any(target_os = "windows", target_os = "macos"))]
        if self.inner.try_deactivate_idle(now) {
            #[cfg(target_os = "windows")]
            self.inner.clear_pending_events();
            self.throttle.reset();
            self.last_sync_dur = std::time::Duration::ZERO;
            return;
        }
        self.throttle.reset();
        let sync_start = crate::time::now();
        if self.link.sync_in_place(rt, &mut self.inner) {
            #[cfg(target_os = "windows")]
            self.inner.notify(rt.a11y_changes(), rt.a11y_motion_active(), crate::time::now());
            self.last_sync_dur = crate::time::now().saturating_duration_since(sync_start);
        } else {
            #[cfg(target_os = "windows")]
            if rt.a11y_motion_active() {
                self.inner.defer_pending_events_for_motion();
            } else {
                self.inner.flush_pending_events(now);
            }
        }
    }
}

/// Uninhabited desktop accessibility adapter when OS accessibility is compiled out
/// (`accessibility` feature disabled, or targets without a desktop AccessKit adapter).
///
/// Lets LLVM prove `Option<Adapter>` is always `None` so host accessibility dispatch and
/// `a11y::tree` fold away completely from lean builds while [`Runtime::accessibility_tree`]
/// stays available when called directly.
#[cfg(not(all(feature = "accessibility", any(target_os = "windows", target_os = "macos", target_os = "linux"))))]
#[allow(dead_code)]
#[doc(hidden)] pub enum Adapter {}

#[cfg(not(all(feature = "accessibility", any(target_os = "windows", target_os = "macos", target_os = "linux"))))]
#[allow(dead_code)]
impl Adapter {
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    #[inline(always)] #[doc(hidden)] pub fn new(_window: &winit::window::Window, _wake: crate::Waker) -> Option<Self> { None }
    #[inline(always)] #[doc(hidden)] pub fn windowless(_wake: crate::Waker) -> Option<Self> { None }
    #[inline(always)] #[doc(hidden)] pub fn windowless_gated(_wake: crate::Waker, _env_disabled: bool) -> Option<Self> { None }
    #[inline(always)] #[doc(hidden)] pub fn focus(&mut self, _focused: bool) { match *self {} }
    #[inline(always)] #[doc(hidden)] pub fn bounds(&mut self, _outer: [f64; 4], _inner: [f64; 4]) { match *self {} }
    #[inline(always)] #[doc(hidden)] pub fn service_core(&mut self, _rt: &mut crate::runtime::RuntimeCore, _name: &str) -> bool { match *self {} }
    #[inline(always)] #[doc(hidden)] pub fn service_paced_core(&mut self, _rt: &mut crate::runtime::RuntimeCore, _name: &str) -> bool { match *self {} }
    #[inline(always)] #[doc(hidden)] pub fn receive_core(&mut self, _rt: &mut crate::runtime::RuntimeCore, _name: &str) -> bool { match *self {} }
    #[cfg(target_os = "windows")]
    #[inline(always)] #[doc(hidden)] pub fn notify_structure(&self) { match *self {} }
    #[inline(always)] #[doc(hidden)] pub fn sync_deadline(&self) -> Option<crate::time::Instant> { match *self {} }
    #[inline(always)] #[doc(hidden)] pub fn is_deferred(&self) -> bool { match *self {} }
    #[inline(always)] #[doc(hidden)] pub fn sync_core(&mut self, _rt: &mut crate::runtime::RuntimeCore) { match *self {} }
}
