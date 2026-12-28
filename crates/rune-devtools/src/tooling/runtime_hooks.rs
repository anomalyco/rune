//! Lazy hook registration bridging `crate::tooling` (plus `playground::is_stage` and
//! `hot::original_only` / `hot::originals_only`) into `crate::runtime::tooling_hooks` and
//! `crate::runtime::tooling_hooks::mobile_inspect`.

#![forbid(unsafe_code)]

use crate::runtime::tooling_hooks;

#[cfg(debug_assertions)]
impl tooling_hooks::IdleMeterBackend for super::perf_warn::IdleMeter {
    fn polled(&mut self, changed: bool) -> bool {
        super::perf_warn::IdleMeter::polled(self, changed)
    }

    fn begins(&mut self, quiet: bool, timer: bool, live: bool) {
        super::perf_warn::IdleMeter::begins(self, quiet, timer, live);
    }

    fn ends(
        &mut self,
        clock: f64,
        animating: bool,
        drawn: tooling_hooks::Drawn<'_>,
        name: &dyn Fn() -> Option<String>,
    ) {
        super::perf_warn::IdleMeter::ends(
            self,
            clock,
            animating,
            super::perf_warn::Drawn {
                instances: drawn.instances,
                key: drawn.key,
                opaque: drawn.opaque,
            },
            name,
        );
    }
}

#[cfg(debug_assertions)]
fn new_idle_meter() -> Box<dyn tooling_hooks::IdleMeterBackend> {
    Box::new(super::perf_warn::IdleMeter::default())
}

#[cfg(debug_assertions)]
impl tooling_hooks::CommitMeterBackend for super::perf_warn::CommitMeter {
    fn poll(&mut self) {
        super::perf_warn::CommitMeter::poll(self);
    }

    fn handler(
        &mut self,
        name: &'static str,
        path: Option<&str>,
        at: Option<&'static std::panic::Location<'static>>,
    ) {
        super::perf_warn::CommitMeter::handler(self, name, path, at);
    }

    fn read(&mut self, key: &str, at: Option<&'static std::panic::Location<'static>>) {
        super::perf_warn::CommitMeter::read(self, key, at);
    }

    fn wants_noop_check(&self) -> bool {
        super::perf_warn::CommitMeter::wants_noop_check(self)
    }

    fn rebuild_done(&mut self, unchanged: bool) {
        super::perf_warn::CommitMeter::rebuild_done(self, unchanged);
    }

    fn frame_ends(&mut self, scrolling: bool, committed: bool, instant: Option<&str>) {
        super::perf_warn::CommitMeter::frame_ends(self, scrolling, committed, instant);
    }
}

#[cfg(debug_assertions)]
fn new_commit_meter() -> Box<dyn tooling_hooks::CommitMeterBackend> {
    Box::new(super::perf_warn::CommitMeter::default())
}

#[cfg(any(feature = "tooling", feature = "hot", all(feature = "devtools", not(target_arch = "wasm32")), test, feature = "test-hooks"))]
fn finish_interaction(
    tracker: &mut super::interaction::Tracker,
    finished: super::interaction::Finished,
    nodes_len: usize,
    rebuilt: tooling_hooks::RebuiltSubtreesFn<'_>,
) {
    if finished.slow {
        let super::interaction::Tracker { reused, names, .. } = tracker;
        let mut label = |path: &str| names.control(path).text;
        let rebuilt_subtrees = rebuilt(reused, &mut label);
        let reused_count = reused.iter().map(|r| r.1).sum();
        let super::interaction::Finished {
            timed,
            built,
            phases,
            shaped,
            submitted,
            present,
            cause,
            cpu_ms,
            stacks,
            ..
        } = finished;
        super::interaction::send(super::interaction::Slow {
            route: timed.note.route.text,
            control: timed.note.control.text,
            action: timed.note.action,
            arrived: timed.arrived,
            frame_start: timed.frame_start,
            built,
            submitted,
            present,
            handler_ms: timed.handler_ms,
            phases,
            why: timed.why,
            commits: timed.commits,
            shaped,
            nodes: nodes_len,
            reused: reused_count,
            rebuilt: rebuilt_subtrees,
            cpu_ms,
            cause: cause.unwrap_or(super::interaction::Cause::Queued),
            stacks,
        });
    }
    tracker.reused.clear();
    tracker.roll(false);
}

#[cfg(any(feature = "tooling", feature = "hot", all(feature = "devtools", not(target_arch = "wasm32")), test, feature = "test-hooks"))]
impl tooling_hooks::InteractionTrackerBackend for super::interaction::Tracker {
    fn note(
        &mut self,
        action: &'static str,
        rank: u8,
        path: Option<&str>,
        page: Option<&str>,
        modal: Option<&str>,
    ) -> tooling_hooks::InteractionNote {
        let control = match path {
            Some(path) => self.names.control(path),
            None => self.names.fixed("window"),
        };
        let route = self.names.route(page, modal);
        let note = super::interaction::Note {
            route,
            control,
            action,
            rank,
        };
        if super::interaction::Tracker::breached(self, &note) {
            super::interaction::hurry();
        }
        tooling_hooks::InteractionNote {
            route: tooling_hooks::InteractionName {
                hash: note.route.hash,
                text: note.route.text,
            },
            control: tooling_hooks::InteractionName {
                hash: note.control.hash,
                text: note.control.text,
            },
            action: note.action,
            rank: note.rank,
        }
    }

    fn frame_begins(
        &mut self,
        queued: bool,
        nodes_len: usize,
        rebuilt: tooling_hooks::RebuiltSubtreesFn<'_>,
    ) {
        if let Some(finished) = super::interaction::Tracker::frame_begins(self, queued) {
            finish_interaction(self, finished, nodes_len, rebuilt);
        }
    }

    fn ran(
        &mut self,
        note: tooling_hooks::InteractionNote,
        at: Option<crate::time::Instant>,
        started: crate::time::Instant,
        handler: std::time::Duration,
    ) {
        super::interaction::Tracker::noted(
            self,
            super::interaction::Note {
                route: super::interaction::Name {
                    hash: note.route.hash,
                    text: note.route.text,
                },
                control: super::interaction::Name {
                    hash: note.control.hash,
                    text: note.control.text,
                },
                action: note.action,
                rank: note.rank,
            },
            at,
            started,
            handler,
        );
    }

    fn set_reused(&mut self, spans: &mut dyn Iterator<Item = (usize, usize)>) {
        self.reused.clear();
        self.reused.extend(spans);
    }

    fn committed(&mut self, why: u16) {
        super::interaction::Tracker::committed(self, why);
    }

    fn built_and_send(&mut self, shaped: u32, nodes_len: usize) {
        if let Some(frame) = super::interaction::Tracker::built(self, shaped, nodes_len) {
            super::interaction::send_frame(frame);
        }
    }

    fn finish_and_send(
        &mut self,
        submitted: crate::time::Instant,
        presents_at: Option<crate::time::Instant>,
        nodes_len: usize,
        rebuilt: tooling_hooks::RebuiltSubtreesFn<'_>,
    ) {
        if let Some(finished) = super::interaction::Tracker::finish(self, submitted, presents_at) {
            finish_interaction(self, finished, nodes_len, rebuilt);
        }
    }

    fn flush_and_send(&mut self, nodes_len: usize, rebuilt: tooling_hooks::RebuiltSubtreesFn<'_>) {
        if let Some(finished) = super::interaction::Tracker::frame_begins(self, false) {
            finish_interaction(self, finished, nodes_len, rebuilt);
        }
        super::interaction::Tracker::roll(self, true);
        super::interaction::flush();
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

#[cfg(any(feature = "tooling", feature = "hot", all(feature = "devtools", not(target_arch = "wasm32")), test, feature = "test-hooks"))]
fn new_interaction_tracker() -> Box<dyn tooling_hooks::InteractionTrackerBackend> {
    Box::new(super::interaction::Tracker::default())
}

#[cfg(not(any(feature = "tooling", feature = "hot", all(feature = "devtools", not(target_arch = "wasm32")), test, feature = "test-hooks")))]
#[doc(hidden)] pub struct NoopInteractionTracker;

#[cfg(not(any(feature = "tooling", feature = "hot", all(feature = "devtools", not(target_arch = "wasm32")), test, feature = "test-hooks")))]
impl tooling_hooks::InteractionTrackerBackend for NoopInteractionTracker {
    fn note(
        &mut self,
        action: &'static str,
        rank: u8,
        _path: Option<&str>,
        _page: Option<&str>,
        _modal: Option<&str>,
    ) -> tooling_hooks::InteractionNote {
        let empty = std::sync::Arc::<str>::from("");
        tooling_hooks::InteractionNote {
            route: tooling_hooks::InteractionName { hash: 0, text: std::sync::Arc::clone(&empty) },
            control: tooling_hooks::InteractionName { hash: 0, text: empty },
            action,
            rank,
        }
    }
    fn frame_begins(&mut self, _: bool, _: usize, _: tooling_hooks::RebuiltSubtreesFn<'_>) {}
    fn ran(&mut self, _: tooling_hooks::InteractionNote, _: Option<crate::time::Instant>, _: crate::time::Instant, _: std::time::Duration) {}
    fn set_reused(&mut self, _: &mut dyn Iterator<Item = (usize, usize)>) {}
    fn committed(&mut self, _: u16) {}
    fn built_and_send(&mut self, _: u32, _: usize) {}
    fn finish_and_send(&mut self, _: crate::time::Instant, _: Option<crate::time::Instant>, _: usize, _: tooling_hooks::RebuiltSubtreesFn<'_>) {}
    fn flush_and_send(&mut self, _: usize, _: tooling_hooks::RebuiltSubtreesFn<'_>) {}
    fn as_any_mut(&mut self) -> &mut dyn std::any::Any { self }
}

#[cfg(feature = "hot")]
fn hot_original_only(f: &mut dyn FnMut()) {
    crate::hot::original_only(f);
}

/// Lazily populates [`crate::runtime::tooling_hooks`] on first use by `crate::runtime`,
/// `crate::frame::profile`, or `crate::platform::ready_signal`.
#[doc(hidden)] pub fn ensure_runtime_hooks() {
    tooling_hooks::register(tooling_hooks::RuntimeToolingHooks {
        #[cfg(not(target_arch = "wasm32"))]
        budget_on: super::perf_warn::budget::on,
        #[cfg(not(target_arch = "wasm32"))]
        budget_add: super::perf_warn::budget::add,
        #[cfg(not(target_arch = "wasm32"))]
        budget_commit_start: super::perf_warn::budget::start_raw,
        #[cfg(not(target_arch = "wasm32"))]
        budget_commit_end: super::perf_warn::budget::end_raw,
        #[cfg(not(target_arch = "wasm32"))]
        process_age: super::perf_warn::launch::process_age,
        #[cfg(all(
            not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")),
            any(
                feature = "tooling",
                feature = "hot",
                all(debug_assertions, feature = "devtools"),
                test, feature = "test-hooks",
            ),
        ))]
        dev_tooling_enabled: super::dev_tooling_enabled,
        #[cfg(all(
            not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")),
            not(any(
                feature = "tooling",
                feature = "hot",
                all(debug_assertions, feature = "devtools"),
                test, feature = "test-hooks",
            )),
        ))]
        dev_tooling_enabled: || false,
        #[cfg(debug_assertions)]
        perf_warn_warm: super::perf_warn::warm,
        #[cfg(debug_assertions)]
        perf_warn_enabled: super::perf_warn::enabled,
        #[cfg(all(debug_assertions, not(target_arch = "wasm32")))]
        record_first_view: super::perf_warn::launch::record_first_view,
        #[cfg(debug_assertions)]
        live_text_ignored: super::perf_warn::live_text_ignored,
        #[cfg(debug_assertions)]
        overbuilt: super::perf_warn::overbuilt,
        #[cfg(debug_assertions)]
        virtual_remount_fallback: super::perf_warn::virtual_remount_fallback,
        #[cfg(debug_assertions)]
        scroll_spill: super::perf_warn::scroll_spill,
        #[cfg(debug_assertions)]
        virtual_list_feature_disabled: super::perf_warn::virtual_list_feature_disabled,
        #[cfg(debug_assertions)]
        retained_paint_caret_blink_fallback: super::perf_warn::retained_paint_caret_blink_fallback,
        #[cfg(debug_assertions)]
        poll_round_cap: super::perf_warn::poll_round_cap,
        #[cfg(debug_assertions)]
        handler_site: super::perf_warn::handler_site,
        #[cfg(debug_assertions)]
        stall_start: super::perf_warn::stall_start_raw,
        #[cfg(debug_assertions)]
        stall_end: super::perf_warn::stall_end_raw,
        #[cfg(debug_assertions)]
        stall_end_named: super::perf_warn::stall_end_named_raw,
        #[cfg(debug_assertions)]
        new_idle_meter,
        #[cfg(debug_assertions)]
        new_commit_meter,
        #[cfg(any(feature = "tooling", feature = "hot", all(feature = "devtools", not(target_arch = "wasm32")), test, feature = "test-hooks"))]
        interaction_on: super::interaction::on,
        #[cfg(not(any(feature = "tooling", feature = "hot", all(feature = "devtools", not(target_arch = "wasm32")), test, feature = "test-hooks")))]
        interaction_on: || false,
        #[cfg(any(feature = "tooling", feature = "hot", all(feature = "devtools", not(target_arch = "wasm32")), test, feature = "test-hooks"))]
        interaction_active: super::interaction::active,
        #[cfg(not(any(feature = "tooling", feature = "hot", all(feature = "devtools", not(target_arch = "wasm32")), test, feature = "test-hooks")))]
        interaction_active: || false,
        #[cfg(any(feature = "tooling", feature = "hot", all(feature = "devtools", not(target_arch = "wasm32")), test, feature = "test-hooks"))]
        interaction_add: super::interaction::add,
        #[cfg(not(any(feature = "tooling", feature = "hot", all(feature = "devtools", not(target_arch = "wasm32")), test, feature = "test-hooks")))]
        interaction_add: |_, _| {},
        #[cfg(any(feature = "tooling", feature = "hot", all(feature = "devtools", not(target_arch = "wasm32")), test, feature = "test-hooks"))]
        new_interaction_tracker,
        #[cfg(not(any(feature = "tooling", feature = "hot", all(feature = "devtools", not(target_arch = "wasm32")), test, feature = "test-hooks")))]
        new_interaction_tracker: || Box::new(NoopInteractionTracker),
        #[cfg(any(feature = "devtools", test, feature = "test-hooks"))]
        is_playground_stage: crate::playground::is_stage,
        #[cfg(not(any(feature = "devtools", test, feature = "test-hooks")))]
        is_playground_stage: |_| false,
        #[cfg(feature = "hot")]
        hot_original_only,
        #[cfg(all(feature = "hot", not(target_arch = "wasm32")))]
        hot_originals_only: crate::hot::originals_only,
    });
}

#[cfg(all(
    any(target_os = "android", target_os = "ios"),
    any(
        feature = "tooling",
        feature = "hot",
        all(debug_assertions, feature = "json"),
        test, feature = "test-hooks",
    ),
))]
#[doc(hidden)] pub mod mobile {
    use std::net::SocketAddr;
    use std::sync::Arc;
    use std::sync::atomic::AtomicU64;

    use crate::runtime::tooling_hooks::mobile_inspect::{
        self, MobileAppearancePatch, MobileInspectBridgeHandle, MobileInspectHooks,
        MobileInspectTarget,
    };
    use crate::runtime::{AppDriver, RuntimeCore, Waker};
    use crate::time::Instant;
    use crate::tooling::dev_tooling_enabled;
    use crate::tooling::inspect_socket::mobile::{
        MobileInspectBridge, MobileInspectHost, MobileWindowSummary,
    };
    use crate::tooling::inspect_socket::query::{AppearancePatch, WindowAppearanceScheme};
    use crate::tooling::inspect_socket::transport::loopback::{
        parse_loopback_endpoint, resolve_mobile_inspect_endpoint,
    };

    #[doc(hidden)] pub struct MobileTargetAdapter<'a, 't>(&'a mut (dyn MobileInspectTarget + 't));

    impl MobileInspectHost for MobileTargetAdapter<'_, '_> {
        fn windows(&self) -> Vec<MobileWindowSummary> {
            self.0
                .windows()
                .into_iter()
                .map(|w| MobileWindowSummary {
                    key: w.key,
                    shown: w.shown,
                    presented_frame: w.presented_frame,
                    idle: w.idle,
                    input_denied: w.input_denied,
                })
                .collect()
        }

        fn with_rt<R>(&self, key: &str, f: impl FnOnce(&RuntimeCore) -> R) -> Option<R> {
            let mut f = Some(f);
            let mut out = None;
            self.0.with_rt_dyn(key, &mut |rt| {
                if let Some(func) = f.take() {
                    out = Some(func(rt));
                }
            });
            out
        }

        fn with_rt_driver<R>(
            &mut self,
            key: &str,
            f: impl FnOnce(&mut RuntimeCore, &mut dyn AppDriver) -> R,
        ) -> Option<R> {
            let mut f = Some(f);
            let mut out = None;
            self.0.with_rt_driver_dyn(key, &mut |rt, driver| {
                if let Some(func) = f.take() {
                    out = Some(func(rt, driver));
                }
            });
            out
        }

        fn is_shown(&self, key: &str) -> bool {
            self.0.is_shown(key)
        }

        fn presented_frame(&self, key: &str) -> u64 {
            self.0.presented_frame(key)
        }

        fn is_idle(&self, key: &str) -> bool {
            self.0.is_idle(key)
        }

        fn input_denied(&self, key: &str) -> bool {
            self.0.input_denied(key)
        }

        fn apply_appearance(&mut self, key: &str, patch: AppearancePatch) -> bool {
            self.0.apply_appearance(
                key,
                MobileAppearancePatch {
                    scheme: patch.scheme.map(WindowAppearanceScheme::to_color_scheme),
                    prefer: patch.prefer,
                    text_scale: patch.text_scale,
                },
            )
        }

        fn request_redraw(&mut self) {
            self.0.request_redraw();
        }

        fn cancel_frame_captures(&mut self, error: crate::CaptureError) {
            self.0.cancel_frame_captures(error);
        }

        fn presented_counter(&self, key: &str) -> Option<Arc<AtomicU64>> {
            self.0.presented_counter(key)
        }
    }

    impl mobile_inspect::MobileInspectBridge for MobileInspectBridge {
        fn bound_tcp_addr(&self) -> Option<SocketAddr> {
            MobileInspectBridge::bound_tcp_addr(self)
        }

        fn next_deadline(&self) -> Option<Instant> {
            MobileInspectBridge::next_deadline(self)
        }

        fn drain_requests(&mut self, host: &mut dyn MobileInspectTarget, now: Instant) -> bool {
            let mut adapter = MobileTargetAdapter(host);
            MobileInspectBridge::drain_requests(self, &mut adapter, now)
        }

        fn poll_waits(&mut self, host: &mut dyn MobileInspectTarget, now: Instant) {
            let mut adapter = MobileTargetAdapter(host);
            MobileInspectBridge::poll_waits(self, &mut adapter, now);
        }

        fn shutdown_with_host(&mut self, host: &mut dyn MobileInspectTarget) {
            let mut adapter = MobileTargetAdapter(host);
            MobileInspectBridge::shutdown_with_host(self, &mut adapter);
        }
    }

    fn resolve_endpoint(
        explicit: Option<&str>,
        intent_extra: Option<&str>,
        env_var: Option<&str>,
    ) -> Result<Option<String>, String> {
        resolve_mobile_inspect_endpoint(dev_tooling_enabled(), explicit, intent_extra, env_var)
            .map(|opt| opt.map(|endpoint| endpoint.display_label()))
    }

    fn bind(
        endpoint: &str,
        wake: Waker,
        default_window: Option<String>,
    ) -> Result<MobileInspectBridgeHandle, String> {
        let parsed = parse_loopback_endpoint(endpoint)?;
        let bridge =
            MobileInspectBridge::bind(&parsed, dev_tooling_enabled(), wake, default_window)?;
        Ok(Box::new(bridge))
    }

    #[doc(hidden)] pub fn ensure_mobile_inspect_hooks() {
        mobile_inspect::register(MobileInspectHooks {
            resolve_endpoint,
            bind,
        });
    }
}

#[cfg(all(
    any(target_os = "android", target_os = "ios"),
    any(
        feature = "tooling",
        feature = "hot",
        all(debug_assertions, feature = "json"),
        test, feature = "test-hooks",
    ),
))]
#[doc(hidden)] pub use mobile::ensure_mobile_inspect_hooks;
