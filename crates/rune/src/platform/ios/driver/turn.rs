//! Frame, background-poll, memory-trim, remote-notification, and termination turns on [`BoxedApp`].

use crate::platform::embed_frame::FrameSummary;
use crate::time::Instant;

use super::BoxedApp;

impl<S: 'static> BoxedApp<S> {
    pub(super) fn trim_memory_impl(&mut self, all: bool, memory_warning: bool) -> bool {
        let Some(host) = &mut self.host else {
            return false;
        };
        host.trim_memory(all);
        if let Some(on_rest) = self.on_rest {
            let _ = host.runtime_mut().update_if(|s, tx| on_rest(s, tx));
        }
        if memory_warning
            && let Some(on_memory_warning) = self.on_memory_warning
        {
            let _ = host.runtime_mut().update_if(|s, tx| on_memory_warning(s, tx));
        }
        host.runtime().stale()
    }

    pub(super) fn will_terminate_impl(&mut self) {
        if self.terminated {
            return;
        }
        self.terminated = true;
        if let Some(host) = &mut self.host {
            if let Some(on_close) = self.on_close {
                host.runtime_mut().update(|s, tx| on_close(s, tx));
            }
            if let Some(on_quit) = self.on_quit {
                host.runtime_mut().update(|s, tx| on_quit(s, tx));
            }
        }
    }

    pub(super) fn frame_at_impl(&mut self, at: Instant) -> Option<FrameSummary> {
        self.drain_handle_events();
        let host = self.host.as_mut()?;
        let _ = host.receive_clipboard();
        let _ = host.receive_ios_sync_paste(&self.sync_paste.1);
        let _ = self.remote_notifications.drain(host.runtime_mut());
        if let Some(menus) = &mut self.menus {
            menus.drain();
        }
        let _ = self.shared.drain_window(host.runtime_mut(), |_| {});
        if let Some(menus) = &mut self.menus {
            menus.drain();
            menus.sync_app_menu_title(host.runtime_mut().core_mut());
        }
        let out = host.frame_summary_at(at);
        if out.drew {
            #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test))]
            self.presented_frames.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
            if !self.ready_notified {
                self.ready_notified = true;
                self.handle.set_ready(true);
                if let Some(on_ready) = self.on_ready.as_mut() {
                    on_ready(&self.handle);
                }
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
        let mut dirty = host.receive_clipboard();
        dirty |= host.receive_ios_sync_paste(&self.sync_paste.1);
        dirty |= self.remote_notifications.drain(host.runtime_mut());
        if let Some(menus) = &mut self.menus {
            menus.drain();
        }
        let _ = self.shared.drain_window(host.runtime_mut(), |changed| {
            dirty |= changed;
        });
        if let Some(menus) = &mut self.menus {
            menus.drain();
            dirty |= menus.sync_app_menu_title(host.runtime_mut().core_mut());
        }
        dirty |= host.runtime_mut().poll_hidden();
        host.flush_clipboard();
        let core = host.runtime().core();
        let wake_after_secs = core
            .next_wake_duration(core.poll_wake_deadline())
            .map(|d| d.as_secs_f64());
        (dirty, wake_after_secs)
    }

    pub(super) fn drain_background_remote_notifications_impl(&mut self) {
        if !self.remote_notifications.has_pending() {
            return;
        }
        if let Some(host) = self.host.as_mut() {
            let _ = self.remote_notifications.drain(host.runtime_mut());
        }
    }
}
