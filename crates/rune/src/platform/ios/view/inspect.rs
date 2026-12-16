//! Opt-in loopback TCP (`127.0.0.1:<port>` / `[::1]:<port>`) `--inspect-socket` controller for
//! iOS `RuneView` (supporting `iproxy` and iOS Simulator automation).
//!
//! Strictly gated on `dev_tooling_enabled()` (debug builds or `rune/tooling` / `rune/hot`) AND
//! explicit opt-in (`App::inspect_socket(...)` or `RUNE_INSPECT_SOCKET`). In release builds
//! without tooling, [`IosInspectController`] is a zero-sized no-op struct that never binds a
//! listener.

#![allow(unsafe_code)]

use std::collections::VecDeque;
use std::sync::Arc;

use crate::platform::ios::display_link::WakeSlot;
use crate::platform::ios::driver::IosApp;
use crate::platform::ios::machine::Event;
use crate::runtime::Waker;

use super::ViewInner;

#[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test))]
mod active {
    use std::collections::VecDeque;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Duration;

    use crate::platform::ios::display_link::WakeSlot;
    use crate::platform::ios::driver::IosApp;
    use crate::platform::ios::machine::Event;
    use crate::platform::main_queue;
    use crate::runtime::{AppDriver, RuntimeCore, Waker};
    use crate::tooling::inspect_socket::mobile::{
        MobileInspectBridge, MobileInspectHost, MobileWindowSummary,
    };
    use crate::tooling::inspect_socket::query::AppearancePatch;
    use crate::tooling::inspect_socket::transport::loopback::{
        LoopbackEndpoint, resolve_mobile_inspect_endpoint,
    };

    use super::super::ViewInner;
    use super::super::step::step_view_retained;

    pub(super) struct IosInspectController {
        endpoint: Option<LoopbackEndpoint>,
        window_key: String,
        bridge: Option<MobileInspectBridge>,
    }

    impl IosInspectController {
        pub(super) fn from_launch(app: &mut dyn IosApp, waker: &Waker) -> Self {
            let explicit = app.take_inspect_socket();
            let window_key = app.inspect_key().to_owned();
            let env_var = crate::env::var("RUNE_INSPECT_SOCKET");
            let resolved = resolve_mobile_inspect_endpoint(
                crate::tooling::dev_tooling_enabled(),
                explicit.as_deref(),
                None,
                env_var.as_deref(),
            );
            let mut ctrl = Self {
                endpoint: None,
                window_key,
                bridge: None,
            };
            match resolved {
                Ok(Some(endpoint)) => {
                    ctrl.endpoint = Some(endpoint);
                    ctrl.ensure_bound(waker);
                }
                Ok(None) => {}
                Err(err) => {
                    eprintln!("rune: iOS inspect socket refused: {err}");
                }
            }
            ctrl
        }

        pub(super) fn ensure_bound(&mut self, waker: &Waker) {
            if self.bridge.is_some() {
                return;
            }
            let Some(endpoint) = &self.endpoint else {
                return;
            };
            match MobileInspectBridge::bind(
                endpoint,
                crate::tooling::dev_tooling_enabled(),
                waker.clone(),
                Some(self.window_key.clone()),
            ) {
                Ok(bridge) => {
                    let label = bridge
                        .bound_tcp_addr()
                        .map_or_else(|| endpoint.display_label(), |a| format!("tcp://{a}"));
                    eprintln!("rune: iOS inspect socket listening on {label}");
                    self.bridge = Some(bridge);
                }
                Err(err) => {
                    eprintln!("rune: iOS inspect socket failed to bind: {err}");
                }
            }
        }

        pub(super) fn detach(&mut self, app: &mut dyn IosApp) {
            if let Some(mut bridge) = self.bridge.take() {
                let mut adapter = IosInspectAdapter {
                    app,
                    redraw_requested: false,
                };
                bridge.shutdown_with_host(&mut adapter);
            }
        }

        pub(super) fn shutdown(&mut self, app: &mut dyn IosApp) {
            self.endpoint = None;
            self.detach(app);
        }
    }

    struct IosInspectAdapter<'a> {
        app: &'a mut dyn IosApp,
        redraw_requested: bool,
    }

    impl IosInspectAdapter<'_> {
        fn is_idle_inner(&self) -> bool {
            let presented = self
                .app
                .inspect_presented_counter()
                .load(Ordering::Acquire);
            let Some(rt) = self.app.inspect_rt() else {
                return false;
            };
            presented > 0
                && !rt.animating
                && !rt.stale()
                && !rt.has_pending_input()
                && !rt.has_pending_clipboard()
                && !rt.has_pending_frame_captures()
                && !rt.has_pending_after_presented()
        }
    }

    impl MobileInspectHost for IosInspectAdapter<'_> {
        fn windows(&self) -> Vec<MobileWindowSummary> {
            vec![MobileWindowSummary {
                key: self.app.inspect_key().to_owned(),
                shown: self.app.inspect_has_surface(),
                presented_frame: self
                    .app
                    .inspect_presented_counter()
                    .load(Ordering::Acquire),
                idle: self.is_idle_inner(),
                input_denied: self.app.inspect_input_denied(),
            }]
        }

        fn with_rt<R>(&self, key: &str, f: impl FnOnce(&RuntimeCore) -> R) -> Option<R> {
            if key != self.app.inspect_key() {
                return None;
            }
            Some(f(self.app.inspect_rt()?))
        }

        fn with_rt_driver<R>(
            &mut self,
            key: &str,
            f: impl FnOnce(&mut RuntimeCore, &mut dyn AppDriver) -> R,
        ) -> Option<R> {
            if key != self.app.inspect_key() {
                return None;
            }
            let mut cb = Some(f);
            let mut result = None;
            self.app.inspect_with_driver(&mut |rt, driver| {
                if let Some(func) = cb.take() {
                    result = Some(func(rt, driver));
                }
            });
            result
        }

        fn is_shown(&self, key: &str) -> bool {
            key == self.app.inspect_key() && self.app.inspect_has_surface()
        }

        fn presented_frame(&self, key: &str) -> u64 {
            if key != self.app.inspect_key() {
                return 0;
            }
            self.app
                .inspect_presented_counter()
                .load(Ordering::Acquire)
        }

        fn is_idle(&self, key: &str) -> bool {
            key == self.app.inspect_key() && self.is_idle_inner()
        }

        fn input_denied(&self, key: &str) -> bool {
            key == self.app.inspect_key() && self.app.inspect_input_denied()
        }

        fn apply_appearance(&mut self, key: &str, patch: AppearancePatch) -> bool {
            if key != self.app.inspect_key() || self.app.inspect_rt().is_none() {
                return false;
            }
            if let Some(scheme) = patch.scheme {
                self.app.inspect_set_color_scheme(scheme.to_color_scheme());
            }
            if let Some(reduced) = patch.prefer.reduce_motion {
                self.app.set_reduced_motion(reduced);
            }
            if let Some(reduced) = patch.prefer.reduce_transparency {
                self.app.set_reduced_transparency(reduced);
            }
            if let Some(increased) = patch.prefer.increase_contrast {
                self.app.set_increased_contrast(increased);
            }
            if let Some(scale) = patch.text_scale {
                self.app.set_text_scale(scale);
            }
            true
        }

        fn request_redraw(&mut self) {
            self.redraw_requested = true;
        }

        fn cancel_frame_captures(&mut self, error: crate::CaptureError) {
            self.app.cancel_frame_captures(error);
        }

        fn presented_counter(&self, key: &str) -> Option<Arc<AtomicU64>> {
            (key == self.app.inspect_key()).then(|| self.app.inspect_presented_counter())
        }
    }

    pub(super) fn pump(
        inner: &mut ViewInner,
        slot: &Arc<WakeSlot>,
        queue: &mut VecDeque<Event>,
        push_wake_on_redraw: bool,
    ) {
        _ = inner.app.receive_frame_captures();
        let Some(mut bridge) = inner.inspect.inner.bridge.take() else {
            return;
        };
        let now = crate::time::now();
        let redraw = {
            let mut adapter = IosInspectAdapter {
                app: &mut *inner.app,
                redraw_requested: false,
            };
            _ = bridge.drain_requests(&mut adapter, now);
            bridge.poll_waits(&mut adapter, now);
            adapter.redraw_requested
        };
        let deadline = bridge.next_deadline();
        inner.inspect.inner.bridge = Some(bridge);
        if redraw && push_wake_on_redraw {
            queue.push_back(Event::Wake);
        }
        if let Some(due) = deadline
            && slot.is_alive()
        {
            let delay = due
                .saturating_duration_since(now)
                .clamp(Duration::from_millis(1), Duration::from_secs(3600));
            let wake_slot = Arc::clone(slot);
            main_queue::on_main_after(delay, move || {
                if let Some(view) = wake_slot.upgrade() {
                    // SAFETY: running on main queue with a strongly retained live `RuneView`.
                    unsafe { step_view_retained(&view, Event::Wake) };
                }
            });
        }
    }
}

pub(super) struct IosInspectController {
    #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test))]
    inner: active::IosInspectController,
}

impl IosInspectController {
    pub(super) fn from_launch(app: &mut dyn IosApp, waker: &Waker) -> Self {
        #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test))]
        {
            Self {
                inner: active::IosInspectController::from_launch(app, waker),
            }
        }
        #[cfg(not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test)))]
        {
            _ = (app.take_inspect_socket(), waker);
            Self {}
        }
    }

    pub(super) fn ensure_bound(&mut self, waker: &Waker) {
        #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test))]
        self.inner.ensure_bound(waker);
        #[cfg(not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test)))]
        {
            _ = waker;
        }
    }

    pub(super) fn detach(&mut self, app: &mut dyn IosApp) {
        #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test))]
        self.inner.detach(app);
        #[cfg(not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test)))]
        {
            _ = app;
        }
    }

    pub(super) fn shutdown(&mut self, app: &mut dyn IosApp) {
        #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test))]
        self.inner.shutdown(app);
        #[cfg(not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test)))]
        {
            _ = app;
        }
    }
}

pub(super) fn pump(
    inner: &mut ViewInner,
    slot: &Arc<WakeSlot>,
    queue: &mut VecDeque<Event>,
    push_wake_on_redraw: bool,
) {
    #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test))]
    active::pump(inner, slot, queue, push_wake_on_redraw);
    #[cfg(not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test)))]
    {
        _ = (slot, queue, push_wake_on_redraw);
        _ = inner.app.receive_frame_captures();
    }
}