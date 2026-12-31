//! Per-popup asynchronous OS accessibility wiring for [`PopupHost`].
//!
//! Each mapped popup lazily attaches a [`crate::a11y_host::Adapter`] after its first committed
//! frame (AT-SPI2 on Linux, `NSAccessibility` on macOS, UI Automation on Windows). Tree commits
//! stay paced and non-blocking on the adapter's lazy `"rune-a11y"` worker thread, and every
//! adapter is detached strictly before its native popup surface is destroyed.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::Waker;
use crate::runtime::RuntimeCore;
use crate::time::Instant;

use super::super::types::PopupId;
use super::PopupHost;
#[cfg(any(target_os = "linux", test, feature = "test-hooks"))]
use super::expand_surface_rect;

/// Test-only stand-in for [`crate::a11y_host::Adapter`] so `PopupHost` accessibility lifecycle,
/// focus/bounds forwarding, action delivery, and teardown ordering can be tested deterministically
/// without a live OS assistive-technology bus.
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)]
pub trait MockPopupA11y {
    fn focus(&mut self, focused: bool);
    fn bounds(&mut self, outer: [f64; 4], inner: [f64; 4]);
    fn receive_core(&mut self, rt: &mut RuntimeCore, name: &str) -> bool;
    fn sync_core(&mut self, rt: &mut RuntimeCore);
    fn sync_deadline(&self) -> Option<Instant> {
        None
    }
}

#[cfg(any(test, feature = "test-hooks"))]
type MockPopupA11yFactory = Box<dyn FnMut(PopupId, Waker) -> Option<Box<dyn MockPopupA11y>>>;

/// Host-level accessibility configuration for unit tests.
#[cfg(any(test, feature = "test-hooks"))]
#[derive(Default)]
pub(super) struct HostA11y {
    factory: Option<MockPopupA11yFactory>,
}

enum PopupA11yBackend {
    Native(crate::a11y_host::Adapter),
    #[cfg(any(test, feature = "test-hooks"))]
    Mock(Box<dyn MockPopupA11y>),
}

#[allow(unreachable_code, unreachable_patterns)]
impl PopupA11yBackend {
    fn focus(&mut self, focused: bool, is_shared: bool) {
        #[cfg(not(target_os = "windows"))]
        let _ = is_shared;
        match self {
            Self::Native(adapter) => {
                adapter.focus(focused);
                #[cfg(target_os = "windows")]
                if is_shared {
                    adapter.set_focus_override(Some(focused));
                }
            }
            #[cfg(any(test, feature = "test-hooks"))]
            Self::Mock(mock) => mock.focus(focused),
        }
    }

    #[cfg(any(target_os = "linux", test, feature = "test-hooks"))]
    fn bounds(&mut self, outer: [f64; 4], inner: [f64; 4]) {
        match self {
            Self::Native(adapter) => adapter.bounds(outer, inner),
            #[cfg(any(test, feature = "test-hooks"))]
            Self::Mock(mock) => mock.bounds(outer, inner),
        }
    }

    fn receive_core(&mut self, rt: &mut RuntimeCore, name: &str) -> bool {
        match self {
            Self::Native(adapter) => adapter.receive_core(rt, name),
            #[cfg(any(test, feature = "test-hooks"))]
            Self::Mock(mock) => mock.receive_core(rt, name),
        }
    }

    fn sync_core(&mut self, rt: &mut RuntimeCore) {
        match self {
            Self::Native(adapter) => adapter.sync_core(rt),
            #[cfg(any(test, feature = "test-hooks"))]
            Self::Mock(mock) => mock.sync_core(rt),
        }
    }

    fn sync_deadline(&self) -> Option<Instant> {
        match self {
            Self::Native(adapter) => adapter.sync_deadline(),
            #[cfg(any(test, feature = "test-hooks"))]
            Self::Mock(mock) => mock.sync_deadline(),
        }
    }

    fn notify_structure(&self) {
        #[cfg(target_os = "windows")]
        if let Self::Native(adapter) = self {
            adapter.notify_structure();
        }
    }
}

/// Explicit per-popup accessibility attachment state.
#[derive(Default)]
pub(super) enum PopupA11y {
    /// Not yet attached; waits until the popup has committed its first mapped frame.
    #[default]
    Unattached,
    /// Backend or build does not expose an OS accessibility adapter for this popup.
    Unavailable,
    /// Live adapter attached to the popup's native surface (or test mock).
    Attached {
        backend: PopupA11yBackend,
        woken: Arc<AtomicBool>,
        last_focused: Option<bool>,
        #[cfg(any(target_os = "linux", test, feature = "test-hooks"))]
        last_bounds: Option<[f64; 4]>,
    },
}

#[allow(unreachable_code, unreachable_patterns)]
impl PopupA11y {
    pub(super) fn detach(&mut self, rt: &mut RuntimeCore) {
        let prev = std::mem::replace(self, Self::Unattached);
        if matches!(prev, Self::Attached { .. }) {
            drop(prev);
            rt.a11y_deactivate();
        }
    }

    fn sync_deadline(&self) -> Option<Instant> {
        match self {
            Self::Attached { backend, .. } => backend.sync_deadline(),
            Self::Unattached | Self::Unavailable => None,
        }
    }
}

#[allow(unreachable_code, unreachable_patterns)]
impl PopupHost {
    fn create_popup_a11y(&mut self, id: PopupId, wake: Waker) -> Option<PopupA11yBackend> {
        #[cfg(any(test, feature = "test-hooks"))]
        if let Some(factory) = self.a11y.factory.as_mut() {
            return factory(id, wake).map(PopupA11yBackend::Mock);
        }
        self.backend
            .as_mut()
            .create_a11y_adapter(id, wake)
            .map(PopupA11yBackend::Native)
    }

    #[cfg(any(target_os = "linux", test, feature = "test-hooks"))]
    fn popup_a11y_bounds(&self, id: PopupId, scale: f32) -> Option<[f64; 4]> {
        let root_rect = self.root_relative_rect(id)?;
        let surface_rect = expand_surface_rect(root_rect, self.effective_shadow_insets(id));
        #[cfg(target_os = "linux")]
        let (ox, oy) = self
            .parent
            .as_ref()
            .and_then(crate::WindowHandle::native_window)
            .and_then(|w| w.inner_position().ok())
            .map_or((0.0, 0.0), |p| (f64::from(p.x), f64::from(p.y)));
        #[cfg(not(target_os = "linux"))]
        let (ox, oy) = (0.0, 0.0);
        let s = f64::from(scale);
        Some([
            ox + f64::from(surface_rect.x()) * s,
            oy + f64::from(surface_rect.y()) * s,
            f64::from(surface_rect.width()) * s,
            f64::from(surface_rect.height()) * s,
        ])
    }

    /// Drops `id`'s accessibility adapter and deactivates its runtime's accessibility state.
    /// Must run strictly before destroying `id`'s native surface.
    pub(super) fn detach_popup_a11y(&mut self, id: PopupId) {
        if let Some(content) = self
            .entries
            .get_mut(&id)
            .and_then(|e| e.content.as_deref_mut())
        {
            content.detach_a11y();
        }
    }

    /// Drains queued accessibility activations, deactivations, and actions for every live popup,
    /// stepping mapped popups that received work before `flush_dirty_popups`.
    pub(super) fn poll_a11y_receive(&mut self, now: Instant) {
        if crate::a11y::env_a11y_disabled() || self.order.is_empty() {
            return;
        }
        let mut ready = Vec::new();
        for &id in &self.order {
            let Some(entry) = self.entries.get_mut(&id) else {
                continue;
            };
            if !entry.state.is_mapped() {
                continue;
            }
            let Some(content) = entry.content.as_deref_mut() else {
                continue;
            };
            let (a11y, rt) = content.a11y_and_core_mut();
            let PopupA11y::Attached { backend, woken, .. } = a11y else {
                continue;
            };
            let sr_queued = crate::a11y_host::refresh_screen_reader_if_woken(woken, rt);
            let queued = backend.receive_core(rt, "") || sr_queued;
            if queued {
                ready.push(id);
            }
        }
        for id in ready {
            let is_shared = self
                .entries
                .get(&id)
                .and_then(|e| e.content.as_deref())
                .is_some_and(|c| c.is_shared());
            if !is_shared && let Some((rect, scale)) = self.mapped_geometry(id) {
                self.finish_content_input(id, rect, scale, now);
            } else if let Some(entry) = self.entries.get_mut(&id)
                && let Some(content) = entry.content.as_deref_mut()
            {
                content.mark_deferred_dirty();
                entry.frame_wait.on_new_work();
                self.reset_frame_retry();
            }
        }
    }

    /// Lazily attaches accessibility adapters to mapped popups and pushes focus, bounds, and
    /// paced non-blocking tree updates after `flush_dirty_popups`.
    pub(super) fn sync_a11y(&mut self) {
        if crate::a11y::env_a11y_disabled() || self.order.is_empty() {
            return;
        }
        let ids = self.order.clone();
        let mut reset_retry = false;
        for id in ids {
            let Some((focused, is_shared, scale, needs_attach)) =
                self.entries.get(&id).and_then(|e| {
                    if !e.state.is_mapped() {
                        return None;
                    }
                    let content = e.content.as_deref()?;
                    let is_shared = content.is_shared();
                    let os_focused = e.state.holds_keyboard_focus();
                    let focused = if is_shared {
                        self.shared_popup_a11y_focused(id, os_focused)
                    } else {
                        os_focused
                    };
                    Some((
                        focused,
                        is_shared,
                        e.effective_scale(self.scale_factor),
                        matches!(content.a11y, PopupA11y::Unattached),
                    ))
                })
            else {
                continue;
            };

            let mut just_attached = false;
            if needs_attach {
                let base_wake = self.clipboard.waker().unwrap_or_else(|| Arc::new(|| {}));
                let woken = Arc::new(AtomicBool::new(true));
                let woken_cb = Arc::clone(&woken);
                let wake: Waker = Arc::new(move || {
                    woken_cb.store(true, Ordering::Release);
                    base_wake();
                });
                let created = self.create_popup_a11y(id, wake);
                if let Some(content) = self
                    .entries
                    .get_mut(&id)
                    .and_then(|e| e.content.as_deref_mut())
                {
                    content.a11y = match created {
                        Some(backend) => {
                            just_attached = true;
                            PopupA11y::Attached {
                                backend,
                                woken,
                                last_focused: None,
                                #[cfg(any(target_os = "linux", test, feature = "test-hooks"))]
                                last_bounds: None,
                            }
                        }
                        None => PopupA11y::Unavailable,
                    };
                }
            }

            #[cfg(any(target_os = "linux", test, feature = "test-hooks"))]
            let bounds = self.popup_a11y_bounds(id, scale);
            #[cfg(not(any(target_os = "linux", test, feature = "test-hooks")))]
            let _ = scale;

            let Some(entry) = self.entries.get_mut(&id) else {
                continue;
            };
            let Some(content) = entry.content.as_deref_mut() else {
                continue;
            };
            let (a11y, rt) = content.a11y_and_core_mut();
            let PopupA11y::Attached {
                backend,
                woken,
                last_focused,
                #[cfg(any(target_os = "linux", test, feature = "test-hooks"))]
                last_bounds,
            } = a11y
            else {
                continue;
            };

            let mut needs_redraw = false;
            if just_attached {
                backend.notify_structure();
                let sr_queued = crate::a11y_host::refresh_screen_reader_if_woken(woken, rt);
                needs_redraw = backend.receive_core(rt, "") || sr_queued;
            }
            let focus_changed = *last_focused != Some(focused);
            if focus_changed && !focused {
                backend.focus(false, is_shared);
                *last_focused = Some(false);
            }
            #[cfg(any(target_os = "linux", test, feature = "test-hooks"))]
            if let Some(bounds) = bounds
                && *last_bounds != Some(bounds)
            {
                backend.bounds(bounds, bounds);
                *last_bounds = Some(bounds);
            }
            backend.sync_core(rt);
            if focus_changed && focused {
                backend.focus(true, is_shared);
                *last_focused = Some(true);
            }
            if needs_redraw {
                content.mark_deferred_dirty();
                entry.frame_wait.on_new_work();
                reset_retry = true;
            }
        }
        if reset_retry {
            self.reset_frame_retry();
        }
    }

    /// Delay in seconds until the earliest mapped popup's deferred accessibility sync deadline.
    pub(super) fn next_a11y_delay(&self) -> Option<f64> {
        if self.order.is_empty() {
            return None;
        }
        let now = self.clock.now();
        let mut earliest: Option<f64> = None;
        for &id in &self.order {
            let Some(due) = self
                .entries
                .get(&id)
                .filter(|e| e.state.is_mapped())
                .and_then(|e| e.content.as_deref())
                .and_then(|c| c.a11y.sync_deadline())
            else {
                continue;
            };
            let delay = due.saturating_duration_since(now).as_secs_f64();
            earliest = Some(earliest.map_or(delay, |cur| cur.min(delay)));
        }
        earliest
    }

    /// Installs a mock accessibility adapter factory for unit tests.
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)]
    pub fn set_a11y_factory_for_test(
        &mut self,
        factory: impl FnMut(PopupId, Waker) -> Option<Box<dyn MockPopupA11y>> + 'static,
    ) {
        self.a11y.factory = Some(Box::new(factory));
    }
}
