//! Desktop platform accessibility adapter wrapper (`windows`, `macos`, `linux`),
//! or an uninhabited zero-cost enum when OS desktop accessibility is compiled out.

#[cfg(all(feature = "accessibility", any(target_os = "windows", target_os = "macos", target_os = "linux")))]
use rune_runtime::a11y::batch::PreparedBatch;
#[cfg(all(feature = "accessibility", any(target_os = "windows", target_os = "macos", target_os = "linux")))]
use rune_runtime::runtime::semantic::link::ReceiveOutcome;
#[cfg(all(feature = "accessibility", any(target_os = "windows", target_os = "macos", target_os = "linux")))]
use rune_runtime::runtime::semantic::{AccessibilityLink, Actions, Activation, env_a11y_disabled, throttle};
#[cfg(all(feature = "accessibility", any(target_os = "windows", target_os = "macos", target_os = "linux")))]
use super::worker::{A11yWorkerHandle, QueuedBatch, UrgentA11yOp};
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
    /// Declared first (and shut down explicitly in `Drop`) so the lazy `"rune-a11y"` worker
    /// thread is joined strictly before `inner` drops.
    worker: A11yWorkerHandle,
    link: AccessibilityLink,
    throttle: throttle::State,
    last_sync_dur: std::time::Duration,
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    os_focused: bool,
    focus_suppressed: bool,
    #[cfg(target_os = "windows")]
    inner: windows::Adapter,
    #[cfg(target_os = "macos")]
    inner: macos::Adapter,
    #[cfg(target_os = "linux")]
    inner: unix::Adapter,
}

#[cfg(all(feature = "accessibility", any(target_os = "windows", target_os = "macos", target_os = "linux")))]
impl Drop for Adapter {
    fn drop(&mut self) {
        let joined = self.shutdown_worker();
        #[cfg(target_os = "windows")]
        if !joined {
            self.inner.mark_disconnected_for_shutdown();
        }
        #[cfg(not(target_os = "windows"))]
        let _ = joined;
    }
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
            .map(|inner| Adapter {
                worker: A11yWorkerHandle::new(),
                link,
                throttle: throttle::State::default(),
                last_sync_dur: std::time::Duration::ZERO,
                focus_suppressed: false,
                inner,
            });
        #[cfg(target_os = "macos")]
        return macos::Adapter::new(window, Activation(link.shared.clone()), Actions(link.shared.clone()))
            .map(|inner| Adapter {
                worker: A11yWorkerHandle::new(),
                link,
                throttle: throttle::State::default(),
                last_sync_dur: std::time::Duration::ZERO,
                os_focused: window.has_focus(),
                focus_suppressed: false,
                inner,
            });
        #[cfg(target_os = "linux")]
        return Self::surface(link).map(|mut adapter| {
            adapter.os_focused = window.has_focus();
            adapter
        });
    }

    /// An adapter for a caller-owned macOS `NSView` (such as a native popup `NSPanel` content
    /// view). `install` attaches the view's `NSAccessibility` handler and returns a detach
    /// callback invoked on drop. Callers must drop the adapter strictly before the view.
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub fn for_macos_view(
        view: &rune_objc::Retained<rune_objc::app_kit::NSView>,
        wake: crate::Waker,
        install: impl FnOnce(
            std::rc::Rc<dyn winit::platform::macos::MacosA11yViewHandler>,
        ) -> Option<Box<dyn FnOnce()>>,
    ) -> Option<Self> {
        if env_a11y_disabled() { return None; }
        let link = AccessibilityLink::with_wake(wake);
        macos::Adapter::for_view(
            view,
            Activation(link.shared.clone()),
            Actions(link.shared.clone()),
            install,
        )
        .map(|inner| Adapter {
            worker: A11yWorkerHandle::new(),
            link,
            throttle: throttle::State::default(),
            last_sync_dur: std::time::Duration::ZERO,
            os_focused: false,
            focus_suppressed: false,
            inner,
        })
    }

    /// An adapter for a caller-owned Win32 `HWND` (such as a native popup window). `install`
    /// attaches the `Win32A11yHook` to the window's `WndProc` and returns a detach callback
    /// invoked on drop unless `WM_NCDESTROY` already ran. Callers must drop the adapter strictly
    /// before destroying the `HWND`.
    #[cfg(target_os = "windows")]
    #[doc(hidden)] pub fn for_win32_hwnd(
        hwnd: isize,
        wake: crate::Waker,
        install: impl FnOnce(
            std::rc::Rc<dyn winit::platform::windows::Win32A11yHook>,
        ) -> Option<Box<dyn FnOnce()>>,
    ) -> Option<Self> {
        if env_a11y_disabled() { return None; }
        let link = AccessibilityLink::with_wake(wake);
        windows::Adapter::for_hwnd(
            hwnd,
            Activation(link.shared.clone()),
            Actions(link.shared.clone()),
            install,
        )
        .map(|inner| Adapter {
            worker: A11yWorkerHandle::new(),
            link,
            throttle: throttle::State::default(),
            last_sync_dur: std::time::Duration::ZERO,
            focus_suppressed: false,
            inner,
        })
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
        Some(Adapter {
            worker: A11yWorkerHandle::new(),
            link,
            throttle: throttle::State::default(),
            last_sync_dur: std::time::Duration::ZERO,
            os_focused: false,
            focus_suppressed: false,
            inner,
        })
    }

    fn shutdown_worker(&mut self) -> bool {
        #[cfg(target_os = "windows")]
        self.inner.detach_worker_mailbox();
        self.worker.shutdown()
    }

    #[allow(unused_variables)]
    fn ensure_worker(&mut self, initial_shared: &rune_a11y::SharedA11yTree) -> bool {
        if self.worker.is_running() {
            return true;
        }
        let wake = std::sync::Arc::clone(&self.link.shared.wake);
        #[cfg(target_os = "windows")]
        {
            let inner = &self.inner;
            let worker_wake = std::sync::Arc::clone(&wake);
            let Some(mailbox) = self.worker.ensure_spawned(|| inner.make_worker_target(worker_wake), wake) else {
                return false;
            };
            self.inner.attach_worker_mailbox(mailbox);
            true
        }
        #[cfg(target_os = "macos")]
        {
            self.inner.ensure_active();
            let inner = &self.inner;
            let worker_wake = std::sync::Arc::clone(&wake);
            self.worker
                .ensure_spawned(|| inner.make_worker_target(initial_shared.clone(), worker_wake), wake)
                .is_some()
        }
        #[cfg(target_os = "linux")]
        {
            let inner = &self.inner;
            let worker_wake = std::sync::Arc::clone(&wake);
            self.worker.ensure_spawned(|| inner.make_worker_target(worker_wake), wake).is_some()
        }
    }

    #[allow(unused_variables)]
    fn dispatch_prepared(&mut self, mut prepared: PreparedBatch, rt: &crate::runtime::RuntimeCore) {
        if !self.ensure_worker(&prepared.shared) {
            let outcome = prepared.batch.commit_to_target(&mut prepared.shared, &mut self.inner, None);
            #[cfg(target_os = "windows")]
            self.inner.notify(outcome.changes, rt.a11y_motion_active(), crate::time::now());
            if !outcome.committed_deferred_ids.is_empty() {
                (self.link.shared.wake)();
            }
            return;
        }
        // Emit Windows host-focus changes separately via the sequenced urgent op so unchanged
        // standalone `FocusOnly` / `AnnounceOnly` batches keep `host_focus: None` and enter the
        // bounded urgent queue directly.
        #[cfg(target_os = "windows")]
        let motion = {
            self.inner.sync_changed_focus_to_worker();
            rt.a11y_motion_active()
        };
        #[cfg(not(target_os = "windows"))]
        let motion = false;
        let _ = self.worker.submit_batch(QueuedBatch {
            batch: prepared.batch,
            host_focus: None,
            motion,
        });
    }

    #[cfg(target_os = "windows")]
    #[inline]
    #[doc(hidden)] pub fn is_text_pattern_requested(&self) -> bool {
        self.inner.is_text_pattern_requested()
    }

    #[cfg(target_os = "windows")]
    #[inline]
    fn sync_static_text_runs(&self, rt: &mut crate::runtime::RuntimeCore) {
        rt.set_a11y_expand_static_text_runs(
            rt.host.system_screen_reader || self.inner.is_text_pattern_requested(),
        );
    }

    #[cfg(target_os = "windows")]
    fn flush_win_events(&self, now: crate::time::Instant) {
        if !self.inner.has_pending_win_events() {
            return;
        }
        if !self.worker.submit_urgent(UrgentA11yOp::FlushWinEvents { now }) {
            self.inner.flush_pending_events(now);
        }
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn send_effective_focus(&mut self, focused: bool) {
        #[cfg(target_os = "macos")]
        {
            self.inner.set_view_focused(focused);
            if !self.worker.submit_host_focus(focused) {
                self.inner.focus(focused);
            }
        }
        #[cfg(target_os = "linux")]
        if !self.worker.submit_host_focus(focused) {
            self.inner.focus(focused);
        }
    }

    /// The window gained or lost key focus. Windows tracks it from the window's own messages
    /// (subject to [`Self::set_focus_suppressed`] and [`Self::set_focus_override`]).
    #[allow(unused_variables)]
    #[doc(hidden)] pub fn focus(&mut self, focused: bool) {
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        {
            self.os_focused = focused;
            self.send_effective_focus(focused && !self.focus_suppressed);
        }
    }

    /// Suppresses or restores this window's reported accessibility host focus while a child
    /// shared-state popup owns logical focus without taking OS keyboard focus.
    #[doc(hidden)] pub fn set_focus_suppressed(&mut self, suppressed: bool) {
        if self.focus_suppressed == suppressed {
            return;
        }
        self.focus_suppressed = suppressed;
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        self.send_effective_focus(self.os_focused && !suppressed);
        #[cfg(target_os = "windows")]
        self.inner.set_focus_override(suppressed.then_some(false));
    }

    /// Overrides the Win32 `GetForegroundWindow`/`GetFocus` reading for a surface whose logical
    /// focus is coordinated across a shared-popup group (for example a `WS_EX_NOACTIVATE` popup).
    #[cfg(target_os = "windows")]
    #[doc(hidden)] pub fn set_focus_override(&mut self, override_focus: Option<bool>) {
        self.inner.set_focus_override(override_focus);
    }

    /// Where the surface is on screen, outer frame and content, in physical pixels: AT-SPI
    /// places the tree from it.
    #[allow(unused_variables)]
    #[doc(hidden)] pub fn bounds(&mut self, outer: [f64; 4], inner: [f64; 4]) {
        #[cfg(target_os = "linux")]
        if !self.worker.submit_urgent(UrgentA11yOp::Bounds { outer, inner }) {
            self.inner.bounds(outer, inner);
        }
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

    /// Runs what the adapter heard on `rt`: activation, deactivation, actions, and (on macOS)
    /// main-thread draining of `NSAccessibility` notifications queued by the `"rune-a11y"` worker.
    #[doc(hidden)] pub fn receive_core(&mut self, rt: &mut crate::runtime::RuntimeCore, name: &str) -> bool {
        self.receive_outcome_core(rt, name).needs_redraw
    }

    /// Like [`Self::receive_core`], distinguishing accepted accessibility actions from
    /// redraw-only stale-activation or preference-change notifications.
    #[doc(hidden)] pub fn receive_outcome_core(
        &mut self,
        rt: &mut crate::runtime::RuntimeCore,
        name: &str,
    ) -> ReceiveOutcome {
        #[cfg(target_os = "macos")]
        self.inner.drain_pending_events();
        let outcome = self.link.receive_detail(rt, name);
        #[cfg(target_os = "windows")]
        self.sync_static_text_runs(rt);
        if !rt.a11y_active() {
            self.shutdown_worker();
            self.throttle.reset();
            self.last_sync_dur = std::time::Duration::ZERO;
            #[cfg(target_os = "windows")]
            self.inner.clear_pending_events();
            #[cfg(target_os = "macos")]
            {
                self.inner.clear_pending_events();
                self.inner.deactivate();
            }
        } else {
            #[cfg(target_os = "macos")]
            self.inner.ensure_active();
        }
        outcome
    }

    /// Tells assistive clients the window's content changed, so one that looked before this
    /// adapter existed asks again.
    #[cfg(target_os = "windows")]
    #[doc(hidden)] pub fn notify_structure(&self) {
        let now = crate::time::now();
        if !self.worker.submit_urgent(UrgentA11yOp::NotifyStructure { now }) {
            self.inner.notify(tree::Changes { structure: true, moved: false }, false, now);
        }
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

    /// Sends the tree's changes since the last update to the lazy `"rune-a11y"` worker, skipping
    /// non-urgent snapshot extraction while the worker is busy (without advancing
    /// `A11yTree::stamp`) so the UI thread never blocks on `SharedA11yTree` or OS FFI.
    #[doc(hidden)] pub fn sync_core(&mut self, rt: &mut crate::runtime::RuntimeCore) {
        #[cfg(any(target_os = "windows", target_os = "macos"))]
        let now = crate::time::now();
        #[cfg(any(target_os = "windows", target_os = "macos"))]
        if self.inner.try_deactivate_idle(now) {
            self.shutdown_worker();
            #[cfg(target_os = "windows")]
            {
                self.inner.clear_pending_events();
                self.sync_static_text_runs(rt);
            }
            #[cfg(target_os = "macos")]
            self.inner.clear_pending_events();
            self.throttle.reset();
            self.last_sync_dur = std::time::Duration::ZERO;
            return;
        }
        if !rt.a11y_active() {
            #[cfg(target_os = "windows")]
            self.flush_win_events(now);
            return;
        }
        #[cfg(target_os = "windows")]
        self.sync_static_text_runs(rt);
        if !self.worker.try_begin(rt.a11y_urgent()) {
            return;
        }
        let mut recycled = self.worker.take_recycled();
        let prepared = self.link.prepare_batch_paced(
            rt,
            &mut self.throttle,
            &mut self.last_sync_dur,
            crate::time::now,
            &mut recycled,
        );
        if !recycled.is_empty() {
            self.worker.return_recycled(recycled);
        }
        if let Some(prepared) = prepared {
            self.dispatch_prepared(prepared, rt);
        } else {
            #[cfg(target_os = "windows")]
            if rt.a11y_motion_active() {
                self.inner.defer_pending_events_for_motion();
            } else {
                self.flush_win_events(now);
            }
        }
    }

    fn sync_immediate(&mut self, rt: &mut crate::runtime::RuntimeCore) {
        #[cfg(any(target_os = "windows", target_os = "macos"))]
        let now = crate::time::now();
        #[cfg(any(target_os = "windows", target_os = "macos"))]
        if self.inner.try_deactivate_idle(now) {
            self.shutdown_worker();
            #[cfg(target_os = "windows")]
            {
                self.inner.clear_pending_events();
                self.sync_static_text_runs(rt);
            }
            #[cfg(target_os = "macos")]
            self.inner.clear_pending_events();
            self.throttle.reset();
            self.last_sync_dur = std::time::Duration::ZERO;
            return;
        }
        if !rt.a11y_active() {
            #[cfg(target_os = "windows")]
            self.flush_win_events(now);
            return;
        }
        #[cfg(target_os = "windows")]
        self.sync_static_text_runs(rt);
        if !self.worker.try_begin(rt.a11y_urgent()) {
            return;
        }
        self.throttle.reset();
        let sync_start = crate::time::now();
        let mut recycled = self.worker.take_recycled();
        let prepared = self.link.prepare_batch_with_bufs(rt, &mut recycled);
        if !recycled.is_empty() {
            self.worker.return_recycled(recycled);
        }
        if let Some(prepared) = prepared {
            self.dispatch_prepared(prepared, rt);
            self.last_sync_dur = crate::time::now().saturating_duration_since(sync_start);
        } else {
            #[cfg(target_os = "windows")]
            if rt.a11y_motion_active() {
                self.inner.defer_pending_events_for_motion();
            } else {
                self.flush_win_events(now);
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
    #[cfg(target_os = "macos")]
    #[inline(always)]
    #[doc(hidden)] pub fn for_macos_view(
        _view: &rune_objc::Retained<rune_objc::app_kit::NSView>,
        _wake: crate::Waker,
        _install: impl FnOnce(
            std::rc::Rc<dyn winit::platform::macos::MacosA11yViewHandler>,
        ) -> Option<Box<dyn FnOnce()>>,
    ) -> Option<Self> { None }
    #[cfg(target_os = "windows")]
    #[inline(always)]
    #[doc(hidden)] pub fn for_win32_hwnd(
        _hwnd: isize,
        _wake: crate::Waker,
        _install: impl FnOnce(
            std::rc::Rc<dyn winit::platform::windows::Win32A11yHook>,
        ) -> Option<Box<dyn FnOnce()>>,
    ) -> Option<Self> { None }
    #[inline(always)] #[doc(hidden)] pub fn windowless(_wake: crate::Waker) -> Option<Self> { None }
    #[inline(always)] #[doc(hidden)] pub fn windowless_gated(_wake: crate::Waker, _env_disabled: bool) -> Option<Self> { None }
    #[inline(always)] #[doc(hidden)] pub fn focus(&mut self, _focused: bool) { match *self {} }
    #[inline(always)] #[doc(hidden)] pub fn set_focus_suppressed(&mut self, _suppressed: bool) { match *self {} }
    #[cfg(target_os = "windows")]
    #[inline(always)] #[doc(hidden)] pub fn set_focus_override(&mut self, _override_focus: Option<bool>) { match *self {} }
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