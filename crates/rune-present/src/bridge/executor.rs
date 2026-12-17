//! Executor lifecycle for [`PresentBridge`]: building the inline or native threaded presenter,
//! switching or recovering between them, surface/device invalidation, and executor queries.

#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rune_core::time::Instant;
use rune_motion::Vec2;

#[cfg(not(target_arch = "wasm32"))]
use super::BridgeFrameHook;
use super::latch::used;
use super::{Executor, PresentBridge};
use crate::frame::PresenterConfig;
use crate::geom::PresentRect;
use crate::inline::InlinePresenter;
use crate::pose::PoseRejectReason;
#[cfg(not(target_arch = "wasm32"))]
use crate::threaded::{ThreadedPacing, ThreadedPresenter};

impl PresentBridge {
    pub(super) fn build_config(
        refresh_hz: f64,
        virtual_clock: bool,
        history_capacity: usize,
    ) -> PresenterConfig {
        let cfg = PresenterConfig::default()
            .with_refresh_hz(refresh_hz)
            .with_history_capacity(history_capacity);
        if virtual_clock {
            cfg.with_present_lead_s(0.0)
        } else {
            cfg
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn spawn_executor(
        cfg: PresenterConfig,
        viewport: PresentRect,
        dpi_scale: f32,
        prefer_threaded: bool,
        epoch: Instant,
        #[cfg(not(target_arch = "wasm32"))] host_waker: Arc<Mutex<Option<rune_core::Waker>>>,
        #[cfg(not(target_arch = "wasm32"))] frame_hook: Arc<Mutex<Option<BridgeFrameHook>>>,
        #[cfg(not(target_arch = "wasm32"))] wake_pending: Arc<AtomicBool>,
    ) -> Executor {
        #[cfg(not(target_arch = "wasm32"))]
        if prefer_threaded {
            let observer: crate::threaded::FrameObserver = Box::new(move |frame| {
                let hook = frame_hook.lock().unwrap_or_else(|e| e.into_inner()).clone();
                if let Some(hook) = hook
                    && hook(frame)
                {
                    return;
                }
                if wake_pending.load(Ordering::Acquire) {
                    return;
                }
                let cb = host_waker.lock().unwrap_or_else(|e| e.into_inner()).clone();
                if let Some(w) = cb
                    && !wake_pending.swap(true, Ordering::AcqRel)
                {
                    w();
                }
            });
            if let Ok(threaded) = ThreadedPresenter::spawn_with_latched(
                cfg,
                viewport,
                dpi_scale,
                ThreadedPacing::DisplayClock { epoch },
                Some(observer),
            ) {
                return Executor::Threaded(threaded);
            }
        }
        #[cfg(target_arch = "wasm32")]
        let _ = (prefer_threaded, epoch);
        Executor::Inline(Box::new(InlinePresenter::with_cpu_timing(
            cfg, viewport, dpi_scale,
        )))
    }

    /// Number of times a native `ThreadedPresenter` worker thread was spawned (tests only).
    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    pub fn threaded_spawn_count(&self) -> u64 {
        if !used() {
            return 0;
        }
        self.threaded_spawn_count
    }

    /// Forces the native worker channel closed to test dead-worker inline recovery (tests only).
    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    pub fn shutdown_worker_for_test(&mut self) {
        if !used() {
            return;
        }
        self.shutdown_worker_for_test_cold();
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[cold]
    #[inline(never)]
    fn shutdown_worker_for_test_cold(&mut self) {
        if let Executor::Threaded(t) = &mut self.executor {
            t.shutdown();
        }
    }

    /// Returns `true` when backed by the native dedicated-thread `ThreadedPresenter`.
    #[inline]
    pub fn is_threaded(&self) -> bool {
        if !used() {
            return false;
        }
        match &self.executor {
            Executor::Inline(_) => false,
            #[cfg(not(target_arch = "wasm32"))]
            Executor::Threaded(_) => true,
        }
    }

    /// Background presenter thread wakeup count (`0` for `InlinePresenter`).
    #[inline]
    pub fn worker_wakeups(&self) -> u64 {
        if !used() {
            return 0;
        }
        self.worker_wakeups_cold()
    }

    #[cold]
    #[inline(never)]
    fn worker_wakeups_cold(&self) -> u64 {
        match &self.executor {
            Executor::Inline(_) => 0,
            #[cfg(not(target_arch = "wasm32"))]
            Executor::Threaded(t) => t.worker_wakeups(),
        }
    }

    /// Number of currently pinned resource lifetime fences inside the executor.
    #[inline]
    pub(crate) fn active_fence_count(&self) -> usize {
        if !used() {
            return 0;
        }
        self.active_fence_count_cold()
    }

    #[cold]
    #[inline(never)]
    fn active_fence_count_cold(&self) -> usize {
        match &self.executor {
            Executor::Inline(p) => p.active_fence_count(),
            #[cfg(not(target_arch = "wasm32"))]
            Executor::Threaded(t) => t.active_fence_count(),
        }
    }

    /// Returns `true` when the presenter still has active spring motion or unclamped scroll momentum.
    #[inline]
    pub fn is_animating(&self) -> bool {
        used() && self.is_animating_cold()
    }

    #[cold]
    #[inline(never)]
    fn is_animating_cold(&self) -> bool {
        match &self.executor {
            Executor::Inline(p) => !p.is_idle(),
            #[cfg(not(target_arch = "wasm32"))]
            Executor::Threaded(t) => !t.is_idle() || self.has_uncomposited_frame(),
        }
    }

    /// Next required host wake deadline, or `None` when settled (zero idle wakeups).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    pub fn next_wake_deadline(&self) -> Option<Instant> {
        if !used() {
            return None;
        }
        self.next_wake_deadline_cold()
    }

    #[cold]
    #[inline(never)]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    fn next_wake_deadline_cold(&self) -> Option<Instant> {
        match &self.executor {
            Executor::Inline(p) => wake_deadline_from_epoch(self.epoch, p.next_wake_time()?),
            #[cfg(not(target_arch = "wasm32"))]
            Executor::Threaded(_) => None,
        }
    }

    /// Installs the native window host's waker in place inside the shared `Mutex` slot without
    /// destroying or respawning an already-running `ThreadedPresenter`.
    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    pub fn attach_host_waker(&mut self, waker: &rune_core::Waker) {
        if !used() {
            return;
        }
        self.attach_host_waker_cold(waker);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[cold]
    #[inline(never)]
    fn attach_host_waker_cold(&mut self, waker: &rune_core::Waker) {
        let mut slot = self.host_waker.lock().unwrap_or_else(|e| e.into_inner());
        if slot.is_none() {
            *slot = Some(Arc::clone(waker));
            self.wake_pending.store(false, Ordering::Release);
        }
    }

    /// Clears the coalesced worker-wake flag after the host drains pending lease reports without
    /// pulling a new frame through `sample_or_latest`.
    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    pub fn clear_wake_pending(&self) {
        if !used() {
            return;
        }
        self.wake_pending.store(false, Ordering::Release);
    }

    /// Installs or clears the native worker-thread per-frame observer hook without respawning
    /// `ThreadedPresenter`, dropping any previously installed hook strictly outside the lock.
    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    pub fn set_frame_hook(&mut self, hook: Option<BridgeFrameHook>) {
        if !used() {
            return;
        }
        self.set_frame_hook_cold(hook);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[cold]
    #[inline(never)]
    fn set_frame_hook_cold(&mut self, hook: Option<BridgeFrameHook>) {
        let prev = {
            let mut slot = self.frame_hook.lock().unwrap_or_else(|e| e.into_inner());
            core::mem::replace(&mut *slot, hook)
        };
        drop(prev);
    }

    /// Updates observed display refresh rate (`hz`) for future snapshots/rebuilds.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    pub fn set_refresh_hz(&mut self, hz: f64) {
        if !used() {
            return;
        }
        if hz.is_finite() && hz > 0.0 && (hz - self.refresh_hz).abs() > 0.5 {
            self.refresh_hz = hz.clamp(1.0, 1000.0);
        }
    }

    /// Checks whether the native swap-chain configure generation changed and invalidates the
    /// presenter surface generation when it did.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    pub fn sync_surface_swap_gen(&mut self, swap_gen: u64) {
        if !used() {
            return;
        }
        self.sync_surface_swap_gen_cold(swap_gen);
    }

    #[cold]
    #[inline(never)]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    fn sync_surface_swap_gen_cold(&mut self, swap_gen: u64) {
        if let Some(prev) = self.last_surface_swap_gen
            && prev != swap_gen
        {
            self.notify_surface_changed_cold();
        }
        self.last_surface_swap_gen = Some(swap_gen);
    }

    /// Invalidates the current presentation surface and requests a fresh authoritative snapshot.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    pub fn notify_surface_changed(&mut self) {
        if !used() {
            return;
        }
        self.notify_surface_changed_cold();
    }

    #[cold]
    #[inline(never)]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    fn notify_surface_changed_cold(&mut self) {
        self.surface_gen = self.surface_gen.next();
        self.needs_snapshot = true;
        self.pending_present.clear();
        self.last_target_stamped_frame_id = None;
        self.has_confirmed_frame = false;
        if self.pose_state.armed_or_pending().is_some() {
            let _ = self.invalidate_pose(PoseRejectReason::SurfaceOrDeviceLost, None, Vec2::ZERO);
        }
        match &mut self.executor {
            Executor::Inline(p) => p.notify_surface_changed(self.surface_gen),
            #[cfg(not(target_arch = "wasm32"))]
            Executor::Threaded(t) => {
                t.notify_surface_changed(self.surface_gen).ok();
            }
        }
    }

    /// Invalidates the graphics device on GPU loss and requests a fresh authoritative snapshot.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    pub fn notify_device_lost(&mut self) {
        if !used() {
            return;
        }
        self.notify_device_lost_cold();
    }

    #[cold]
    #[inline(never)]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    fn notify_device_lost_cold(&mut self) {
        self.device_gen = self.device_gen.next();
        self.needs_snapshot = true;
        self.pending_present.clear();
        self.last_target_stamped_frame_id = None;
        self.has_confirmed_frame = false;
        if self.pose_state.armed_or_pending().is_some() {
            let _ = self.invalidate_pose(PoseRejectReason::SurfaceOrDeviceLost, None, Vec2::ZERO);
        }
        match &mut self.executor {
            Executor::Inline(p) => p.notify_device_lost(self.device_gen),
            #[cfg(not(target_arch = "wasm32"))]
            Executor::Threaded(t) => {
                t.notify_device_lost(self.device_gen).ok();
            }
        }
    }

    /// Updates the hit-test history ring capacity in place without respawning `ThreadedPresenter`.
    pub(crate) fn ensure_history_capacity(&mut self, capacity: usize) {
        let cap = capacity.clamp(1, crate::types::MAX_HISTORY_CAPACITY);
        if cap == self.history_capacity {
            return;
        }
        self.history_capacity = cap;
        match &mut self.executor {
            Executor::Inline(p) => p.set_history_capacity(cap),
            #[cfg(not(target_arch = "wasm32"))]
            Executor::Threaded(t) => {
                t.set_history_capacity(cap).ok();
            }
        }
    }

    /// Switches executor cleanly between `Inline` and native `Threaded` when `prefer_threaded`
    /// changes across committed layers, and updates the history capacity to `MAX_HISTORY_CAPACITY`
    /// while `independent_present` is active.
    pub(crate) fn ensure_executor_mode(&mut self, want_threaded: bool, want_independent: bool) {
        let want_cap = if want_independent {
            crate::types::MAX_HISTORY_CAPACITY
        } else {
            crate::types::DEFAULT_HISTORY_CAPACITY
        };
        #[cfg(not(target_arch = "wasm32"))]
        if want_threaded != self.is_threaded() {
            self.history_capacity = want_cap;
            self.rebuild_executor(want_threaded);
            return;
        }
        #[cfg(target_arch = "wasm32")]
        let _ = want_threaded;
        self.ensure_history_capacity(want_cap);
    }

    /// Degrades a dead/disconnected `ThreadedPresenter` worker back onto a fresh `InlinePresenter`
    /// so drained retained layer instances never render blank.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn fallback_to_inline_executor(&mut self) {
        self.rebuild_executor(false);
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn rebuild_executor(&mut self, prefer_threaded: bool) {
        self.set_frame_hook(None);
        self.shutdown_executor_only();
        let cfg = Self::build_config(self.refresh_hz, self.virtual_clock, self.history_capacity);
        self.executor = Self::spawn_executor(
            cfg,
            self.viewport,
            self.dpi_scale,
            prefer_threaded,
            self.epoch,
            Arc::clone(&self.host_waker),
            Arc::clone(&self.frame_hook),
            Arc::clone(&self.wake_pending),
        );
        if matches!(self.executor, Executor::Threaded(_)) {
            self.threaded_spawn_count = self.threaded_spawn_count.saturating_add(1);
        }
        self.needs_snapshot = true;
        self.last_composited_frame_id = None;
        self.last_target_stamped_frame_id = None;
        self.has_confirmed_frame = false;
        self.pending_present.clear();
    }
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
fn wake_deadline_from_epoch(epoch: Instant, due_s: f64) -> Option<Instant> {
    if !due_s.is_finite() || due_s < 0.0 {
        return Some(epoch);
    }
    Duration::try_from_secs_f64(due_s)
        .ok()
        .and_then(|d| epoch.checked_add(d))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wake_deadline_handles_out_of_range_and_non_finite_seconds() {
        let epoch = rune_core::time::now();
        assert_eq!(wake_deadline_from_epoch(epoch, 1e20), None);
        assert_eq!(wake_deadline_from_epoch(epoch, f64::MAX), None);
        assert_eq!(wake_deadline_from_epoch(epoch, -1.0), Some(epoch));
        assert_eq!(wake_deadline_from_epoch(epoch, f64::NAN), Some(epoch));
        assert_eq!(wake_deadline_from_epoch(epoch, f64::INFINITY), Some(epoch));
    }
}
