//! Frame, background-poll, memory-trim, remote-notification, and termination turns on [`BoxedApp`].

use crate::platform::embed::ErasedLayerHost;
use crate::platform::embed_frame::FrameSummary;
use crate::time::Instant;

use super::BoxedApp;

impl BoxedApp {
    pub(super) fn trim_memory_impl(&mut self, all: bool, memory_warning: bool) -> bool {
        let Some(host) = &mut self.host else {
            return false;
        };
        if self.state.core().is_none() {
            return false;
        }
        let trim = if memory_warning {
            crate::compose::CacheTrim::MemoryWarning { all }
        } else {
            crate::compose::CacheTrim::Rest { all }
        };
        let comp_dropped = self.state.trim_compositor_caches(trim);
        let Some(core) = self.state.core_mut() else {
            return false;
        };
        host.trim_memory(core, all, comp_dropped);
        self.state.run_on_rest();
        if memory_warning {
            self.state.run_on_memory_warning();
        }
        let stale = self.state.core().is_some_and(|core| core.stale());
        self.apply_tx_keep_awake();
        stale
    }

    pub(super) fn will_terminate_impl(&mut self) {
        if self.terminated {
            return;
        }
        self.terminated = true;
        self.idle_inhibit.release();
        if self.host.is_some() {
            self.state.run_on_close();
            self.state.run_on_quit();
        }
    }

    pub(super) fn frame_at_impl(&mut self, at: Instant) -> Option<FrameSummary> {
        self.drain_handle_events();
        let host = self.host.as_mut()?;
        if let Some(core) = self.state.core_mut() {
            let _ = host.receive_clipboard(core);
            let _ = host.receive_ios_sync_paste(core, &self.sync_paste.1);
        }
        let _ = self.state.remote_notifications_drain();
        if let Some(menus) = &mut self.menus {
            menus.drain();
        }
        self.state.shared_drain_window(&mut |_| {});
        if let Some(menus) = &mut self.menus {
            menus.drain();
            if let Some(core) = self.state.core_mut() {
                menus.sync_app_menu_title(core);
            }
        }
        let mut out = None;
        self.state.with_runtime_mut(&mut |rt| {
            out = Some(host.frame_summary_at(rt, at));
        });
        let out = out?;
        self.apply_tx_keep_awake();
        if out.drew {
            #[cfg(any(
                feature = "tooling",
                feature = "hot",
                all(debug_assertions, feature = "json"),
                test
            ))]
            self.presented_frames
                .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
            if !self.ready_notified {
                self.ready_notified = true;
                self.handle.set_ready(true);
                if let Some(on_ready) = self.on_ready.as_mut() {
                    on_ready(&self.handle);
                }
                self.drain_handle_events();
            }
        }
        Some(out)
    }

    /// Runs a non-drawing background turn (`AppSpec::poll`, shared updates, remote notifications,
    /// clipboard/menu drains) without touching Metal, `CAMetalLayer`, or layout.
    ///
    /// Returns `(dirty, wake_after_secs)` where `wake_after_secs` reflects only `poll_wake_deadline`
    /// (ignoring paused UI animations while the screen is locked or the app is backgrounded).
    pub(super) fn background_tick_impl(&mut self) -> (bool, Option<f64>) {
        self.drain_handle_events();
        let Some(host) = self.host.as_mut() else {
            return (false, None);
        };
        let mut dirty = false;
        if let Some(core) = self.state.core_mut() {
            dirty |= host.receive_clipboard(core);
            dirty |= host.receive_ios_sync_paste(core, &self.sync_paste.1);
        }
        dirty |= self.state.remote_notifications_drain();
        if let Some(menus) = &mut self.menus {
            menus.drain();
        }
        self.state.shared_drain_window(&mut |changed| {
            dirty |= changed;
        });
        if let Some(menus) = &mut self.menus {
            menus.drain();
            if let Some(core) = self.state.core_mut() {
                dirty |= menus.sync_app_menu_title(core);
            }
        }
        dirty |= self.state.poll_hidden();
        let wake_after_secs = if let Some(core) = self.state.core_mut() {
            host.flush_clipboard(core);
            core.next_wake_duration(core.poll_wake_deadline())
                .map(|d| d.as_secs_f64())
        } else {
            None
        };
        self.apply_tx_keep_awake();
        (dirty, wake_after_secs)
    }

    pub(super) fn drain_background_remote_notifications_impl(&mut self) {
        if !self.state.remote_notifications_has_pending() {
            return;
        }
        if self.host.is_some() {
            let _ = self.state.remote_notifications_drain();
        }
    }

    pub(super) fn set_keep_awake(&mut self, keep_awake: bool) {
        self.handle.set_keep_awake_state(keep_awake);
        if let Some(core) = self.state.core_mut() {
            let _changed = core.set_keep_awake(keep_awake);
        }
        self.idle_inhibit.set_requested(keep_awake);
    }

    pub(super) fn apply_tx_keep_awake(&mut self) {
        let next = self
            .state
            .core_mut()
            .and_then(|core| core.host.window_keep_awake.take());
        if let Some(keep_awake) = next {
            self.set_keep_awake(keep_awake);
        }
    }

    pub(super) fn sync_keep_awake_visible(&mut self, visible: bool) {
        let shown = visible
            && !self.terminated
            && self.host.as_ref().is_some_and(ErasedLayerHost::has_surface);
        if shown {
            self.drain_handle_events();
        }
        self.idle_inhibit.set_visible(shown);
    }

    pub(super) fn sync_keep_awake_lifecycle(
        &mut self,
        signal: crate::platform::idle_inhibit::ios::LifecycleSignal,
    ) {
        if self.terminated {
            self.idle_inhibit.release();
            return;
        }
        if signal.may_resume() {
            self.drain_handle_events();
        }
        self.idle_inhibit.apply_lifecycle(signal);
    }
}
