#![forbid(unsafe_code)]
#![cfg_attr(
    not(any(
        all(
            any(target_os = "android", target_os = "ios"),
            any(feature = "tooling", feature = "hot", debug_assertions)
        ),
        test, feature = "test-hooks"
    )),
    allow(dead_code)
)]

//! Shared UI-thread coordinator connecting `--inspect-socket` (`rune-inspect` v2 JSON-RPC) to
//! mobile hosts (Android `PageStack` and iOS `RuneView` / `LayerHost`) over strict loopback TCP
//! (`127.0.0.1:<port>` / `[::1]:<port>`) or Android abstract Unix sockets (`localabstract:<name>`).
//!
//! Reuses 100% of the desktop protocol parser (`protocol`), semantic tracker (`semantic`),
//! selector query (`query`), script/input dispatcher (`tooling::dispatch_inspect_window_batch`),
//! `.runecap` capture builder (`rewind::capture`), and off-UI-thread PNG/capture writer (`writer`).

#[doc(hidden)] pub mod dispatch;

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize};
use std::time::Duration;

use rune_json::{Value, json};

use crate::rewind::capture::PrivacyPolicy;
use crate::runtime::{AppDriver, RuntimeCore, Waker};
use crate::time::Instant;
use crate::tooling::tree_json_core;

use super::protocol::{
    A11yAuditMethod, ERR_GUARD_REQUIRED, ERR_OVERLOADED, ERR_RECORDING, ERR_SHUTDOWN, ERR_TIMEOUT,
    ERR_WINDOW, FindMethod, Method, TreeDiffMethod, WaitCondition, hello_result_for_transport,
};
use super::query::{AppearancePatch, eval_a11y_audit, eval_find};
use super::transport::loopback::LoopbackEndpoint;
use super::transport::{IncomingRequest, InspectServer, ReplyHandle};
use super::{HostInspectState, MAX_PENDING_WAITS};

/// Summary metadata for one live mobile window or page exposed over `--inspect-socket`.
#[doc(hidden)] pub struct MobileWindowSummary {
    #[doc(hidden)] pub key: String,
    #[doc(hidden)] pub shown: bool,
    #[doc(hidden)] pub presented_frame: u64,
    #[doc(hidden)] pub idle: bool,
    #[doc(hidden)] pub input_denied: bool,
}

/// Platform adapter implemented by Android's `PageStack` and iOS's `RuneView` (and unit test
/// harnesses) so one shared [`MobileInspectBridge`] serves the desktop `--inspect-socket` v2
/// vocabulary identically on every mobile platform.
#[doc(hidden)] pub trait MobileInspectHost {
    /// Lists live windows/pages in display order (first entry is the default window).
    fn windows(&self) -> Vec<MobileWindowSummary>;

    /// Invokes `f` with an immutable reference to the named window's [`RuntimeCore`].
    fn with_rt<R>(&self, key: &str, f: impl FnOnce(&RuntimeCore) -> R) -> Option<R>;

    /// Invokes `f` with mutable access to the named window's [`RuntimeCore`] and [`AppDriver`].
    fn with_rt_driver<R>(
        &mut self,
        key: &str,
        f: impl FnOnce(&mut RuntimeCore, &mut dyn AppDriver) -> R,
    ) -> Option<R>;

    /// Whether `key` is currently shown and able to present frames.
    fn is_shown(&self, key: &str) -> bool;

    /// Total frames presented by `key`.
    fn presented_frame(&self, key: &str) -> u64;

    /// Whether `key` has presented at least one frame and is currently resting.
    fn is_idle(&self, key: &str) -> bool;

    /// Whether `key` refuses synthetic inspector input/actions.
    fn input_denied(&self, _key: &str) -> bool {
        false
    }

    /// Applies a live appearance/accessibility patch (`window.appearance`) to `key`.
    fn apply_appearance(&mut self, key: &str, patch: AppearancePatch) -> bool;

    /// Requests a redraw on the mobile host (`Choreographer` on Android, `CADisplayLink` on iOS).
    fn request_redraw(&mut self);

    /// Cancels all pending GPU frame captures across live windows during shutdown.
    fn cancel_frame_captures(&mut self, error: crate::CaptureError);

    /// Shared atomic presented-frame counter for `key` (used by async `snap` callbacks).
    fn presented_counter(&self, key: &str) -> Option<Arc<AtomicU64>>;
}

#[doc(hidden)] pub enum PendingKind {
    Wait,
    InputAck { dispatched: usize, touched_keys: Vec<String> },
    ActionAck { action: &'static str, revision: u64 },
    ClockAdvance { advanced: f64 },
    WindowAppearance,
}

#[doc(hidden)] pub fn is_mobile_runtime_settled(rt: &RuntimeCore) -> bool {
    !rt.has_pending_clipboard() && !rt.has_pending_input() && !rt.stale()
}

impl PendingKind {
    #[doc(hidden)] pub fn is_settled(&self, rt: &RuntimeCore) -> bool {
        match self {
            Self::InputAck { .. } | Self::ActionAck { .. } => is_mobile_runtime_settled(rt),
            Self::Wait | Self::ClockAdvance { .. } | Self::WindowAppearance => true,
        }
    }
}

#[doc(hidden)] pub struct PendingWait {
    #[doc(hidden)] pub window: String,
    #[doc(hidden)] pub condition: WaitCondition,
    #[doc(hidden)] pub deadline: Option<Instant>,
    #[doc(hidden)] pub timeout_secs: f64,
    #[doc(hidden)] pub kind: PendingKind,
    #[doc(hidden)] pub reply: ReplyHandle,
}

/// UI-thread coordinator connecting a loopback [`InspectServer`] to a mobile [`MobileInspectHost`].
#[doc(hidden)] pub struct MobileInspectBridge {
    /// Declared before `server` so pending waits cancel before `server` shuts down on drop.
    #[doc(hidden)] pub waits: Vec<PendingWait>,
    #[doc(hidden)] pub per_window: Vec<(String, HostInspectState)>,
    #[doc(hidden)] pub pending_snaps: Arc<AtomicUsize>,
    #[doc(hidden)] pub server: InspectServer,
    #[doc(hidden)] pub default_window: Option<String>,
}

impl MobileInspectBridge {
    /// Binds a strict loopback or Android abstract Unix inspect server and wraps it in a bridge.
    #[doc(hidden)] pub fn bind(
        endpoint: &LoopbackEndpoint,
        dev_tooling: bool,
        wake: Waker,
        default_window: Option<String>,
    ) -> Result<Self, String> {
        let server = InspectServer::bind_loopback(endpoint, dev_tooling, wake)?;
        Ok(Self {
            waits: Vec::new(),
            per_window: Vec::new(),
            pending_snaps: Arc::new(AtomicUsize::new(0)),
            server,
            default_window,
        })
    }

    /// Bound loopback TCP address when listening on `LoopbackEndpoint::Tcp`.
    #[inline]
    #[doc(hidden)] pub fn bound_tcp_addr(&self) -> Option<SocketAddr> {
        self.server.bound_tcp_addr()
    }

    /// Earliest pending wait deadline so the mobile host can schedule a timer wake without polling.
    #[doc(hidden)] pub fn next_deadline(&self) -> Option<Instant> {
        self.waits.iter().filter_map(|w| w.deadline).min()
    }

    /// Drains queued JSON-RPC requests and dispatches each against `host` on the UI thread.
    /// Returns `true` when at least one request was processed.
    #[doc(hidden)] pub fn drain_requests<H: MobileInspectHost>(
        &mut self,
        host: &mut H,
        now: Instant,
    ) -> bool {
        if self.server.take_idle_disconnect() {
            for (_, state) in &mut self.per_window {
                state.semantic.trim_idle();
            }
        }
        let mut handled = false;
        while let Some(incoming) = self.server.try_recv() {
            handled = true;
            self.dispatch_one(incoming, host, now);
        }
        handled
    }

    /// Evaluates parked condition waits against `host`'s latest presented frames.
    #[doc(hidden)] pub fn poll_waits<H: MobileInspectHost>(&mut self, host: &mut H, now: Instant) {
        if self.waits.is_empty() {
            return;
        }
        let pending = std::mem::take(&mut self.waits);
        for item in pending {
            let frame = host.presented_frame(&item.window);
            let idle = host.is_idle(&item.window);
            let matched = host.with_rt(&item.window, |rt| {
                (
                    item.condition.matches(rt, frame, idle) && item.kind.is_settled(rt),
                    rt.commit_generation(),
                    rt.clock,
                    rt.t,
                    rt.env.system_dark,
                )
            });
            let Some((is_match, commit_gen, clock_t, anim_t, dark)) = matched else {
                item.reply.send_err(
                    ERR_WINDOW,
                    format!("window {:?} closed while waiting", item.window),
                    Some(json!({ "window": item.window, "frame": 0 })),
                );
                continue;
            };
            let all_touched_settled = if is_match
                && let PendingKind::InputAck { touched_keys, .. } = &item.kind
            {
                let mut ok = true;
                let mut need_redraw = false;
                for key in touched_keys {
                    if key == &item.window {
                        continue;
                    }
                    if host.with_rt(key, is_mobile_runtime_settled) == Some(false) {
                        if host.is_shown(key) {
                            need_redraw = true;
                            ok = false;
                        } else {
                            let settled_after = host.with_rt_driver(key, |rt, app| {
                                if rt.has_pending_clipboard() || rt.stale() {
                                    rt.hidden_timer_frame(app);
                                    let wake_clock = rt.polled_at();
                                    rt.drain_hidden_input(app, wake_clock);
                                } else {
                                    rt.hidden_wake(app);
                                }
                                if rt.has_pending_input() {
                                    rt.hidden_timer_frame(app);
                                }
                                is_mobile_runtime_settled(rt)
                            });
                            if settled_after == Some(false) {
                                need_redraw = true;
                                ok = false;
                            }
                        }
                    }
                }
                if need_redraw {
                    host.request_redraw();
                }
                ok
            } else {
                true
            };
            if is_match && all_touched_settled {
                match item.kind {
                    PendingKind::Wait => item.reply.send_ok(json!({
                        "frame": frame, "window": item.window, "idle": idle,
                        "matched": true, "offscreen": false,
                    })),
                    PendingKind::InputAck { dispatched, .. } => item.reply.send_ok(json!({
                        "frame": frame, "window": item.window, "dispatched": dispatched,
                        "presented": true, "offscreen": false,
                    })),
                    PendingKind::ActionAck { action, revision } => item.reply.send_ok(json!({
                        "frame": frame, "window": item.window, "action": action,
                        "revision": revision, "newRevision": commit_gen,
                        "dispatched": true, "presented": true, "offscreen": false,
                    })),
                    PendingKind::ClockAdvance { advanced } => {
                        let mode = self
                            .state_for_ref(&item.window)
                            .map_or("wall", |s| s.virtual_clock.mode_str());
                        item.reply.send_ok(json!({
                            "frame": frame, "window": item.window, "mode": mode,
                            "t": clock_t, "anim_t": anim_t, "advanced": advanced,
                            "presented": true, "offscreen": false,
                        }));
                    }
                    PendingKind::WindowAppearance => item.reply.send_ok(json!({
                        "frame": frame, "window": item.window, "dark": dark,
                        "presented": true, "offscreen": false,
                    })),
                }
                continue;
            }
            if item.deadline.is_some_and(|due| now >= due) {
                item.reply.send_err(
                    ERR_TIMEOUT,
                    format!(
                        "timed out after {:.3}s waiting on window {:?}",
                        item.timeout_secs, item.window
                    ),
                    Some(json!({ "frame": frame, "window": item.window, "idle": idle })),
                );
                continue;
            }
            self.waits.push(item);
        }
    }

    /// Cancels pending GPU captures on `host`, fails all pending waits, and shuts down the
    /// listener thread and snapshot writer deterministically.
    #[doc(hidden)] pub fn shutdown_with_host<H: MobileInspectHost>(&mut self, host: &mut H) {
        host.cancel_frame_captures(crate::CaptureError::WindowClosed);
        self.shutdown();
    }

    /// Cancels all pending waits and shuts down the listener thread and snapshot writer.
    #[doc(hidden)] pub fn shutdown(&mut self) {
        for item in self.waits.drain(..) {
            item.reply.send_err(
                ERR_SHUTDOWN,
                "application detached or exited before inspector wait completed",
                Some(json!({ "window": item.window })),
            );
        }
        self.per_window.clear();
        self.server.shutdown();
    }

    #[doc(hidden)] pub fn state_for_ref(&self, key: &str) -> Option<&HostInspectState> {
        self.per_window.iter().find(|(k, _)| k == key).map(|(_, s)| s)
    }

    #[doc(hidden)] pub fn state_for_mut(&mut self, key: &str) -> &mut HostInspectState {
        if let Some(pos) = self.per_window.iter().position(|(k, _)| k == key) {
            return &mut self.per_window[pos].1;
        }
        self.per_window.push((key.to_owned(), HostInspectState::default()));
        &mut self.per_window.last_mut().expect("pushed state").1
    }

    #[doc(hidden)] pub fn summarize_windows<H: MobileInspectHost>(&self, host: &H) -> (Option<String>, Vec<Value>, u64) {
        let windows = host.windows();
        let mut out = Vec::with_capacity(windows.len());
        let mut first_key: Option<(String, u64)> = None;
        let mut matched_default: Option<(String, u64)> = None;
        for win in windows {
            let revision = host.with_rt(&win.key, RuntimeCore::commit_generation).unwrap_or(0);
            let clock_mode = self
                .state_for_ref(&win.key)
                .map_or("wall", |s| s.virtual_clock.mode_str());
            if first_key.is_none() {
                first_key = Some((win.key.clone(), win.presented_frame));
            }
            if self.default_window.as_deref() == Some(win.key.as_str()) {
                matched_default = Some((win.key.clone(), win.presented_frame));
            }
            out.push(json!({
                "key": win.key,
                "frame": win.presented_frame,
                "revision": revision,
                "idle": win.idle,
                "shown": win.shown,
                "occluded": false,
                "inputDenied": win.input_denied,
                "backgroundLocked": false,
                "recording": false,
                "clockMode": clock_mode,
            }));
        }
        let chosen = matched_default.or(first_key);
        let (default_key, frame) = match chosen {
            Some((k, f)) => (Some(k), f),
            None => (self.default_window.clone(), 0),
        };
        (default_key, out, frame)
    }

    #[doc(hidden)] pub fn resolve_window<H: MobileInspectHost>(
        &self,
        host: &H,
        requested: Option<&str>,
    ) -> Result<String, Vec<String>> {
        let windows = host.windows();
        let available: Vec<String> = windows.iter().map(|w| w.key.clone()).collect();
        if let Some(target) = requested.or(self.default_window.as_deref()) {
            if available.iter().any(|k| k == target) {
                return Ok(target.to_owned());
            }
            return Err(available);
        }
        available.into_iter().next().ok_or_else(Default::default)
    }

    #[doc(hidden)] pub fn send_window_not_found(
        reply: ReplyHandle,
        available: Vec<String>,
        requested: Option<&str>,
    ) {
        let msg = match requested {
            Some(key) => format!("window {key:?} not found (open: {})", available.join(", ")),
            None => "no open window available".to_owned(),
        };
        reply.send_err(ERR_WINDOW, msg, Some(json!({ "windows": available, "frame": 0 })));
    }

    #[doc(hidden)] pub fn push_wait(
        &mut self,
        window: String,
        condition: WaitCondition,
        now: Instant,
        timeout: Duration,
        kind: PendingKind,
        reply: ReplyHandle,
    ) {
        if self.waits.len() >= MAX_PENDING_WAITS {
            reply.send_err(
                ERR_OVERLOADED,
                format!("too many pending inspector waits (limit {MAX_PENDING_WAITS})"),
                Some(json!({ "window": window })),
            );
            return;
        }
        self.waits.push(PendingWait {
            window,
            condition,
            deadline: now.checked_add(timeout),
            timeout_secs: timeout.as_secs_f64(),
            kind,
            reply,
        });
    }

    #[doc(hidden)] pub fn dispatch_one<H: MobileInspectHost>(
        &mut self,
        incoming: IncomingRequest,
        host: &mut H,
        now: Instant,
    ) {
        let IncomingRequest { request, reply } = incoming;
        match request.method {
            Method::Hello => {
                let (default_key, summaries, frame) = self.summarize_windows(host);
                reply.send_ok(hello_result_for_transport(
                    default_key.as_deref(),
                    summaries,
                    frame,
                    self.server.transport_label(),
                    false,
                ));
            }
            Method::Windows => {
                let (default_key, summaries, frame) = self.summarize_windows(host);
                reply.send_ok(json!({
                    "windows": summaries, "defaultWindow": default_key, "frame": frame,
                }));
            }
            Method::Tree { window } => {
                let key = match self.resolve_window(host, window.as_deref()) {
                    Ok(k) => k,
                    Err(avail) => {
                        Self::send_window_not_found(
                            reply, avail, window.as_deref().or(self.default_window.as_deref()),
                        );
                        return;
                    }
                };
                let frame = host.presented_frame(&key);
                let idle = host.is_idle(&key);
                let state = self.state_for_mut(&key);
                let result = host.with_rt(&key, |rt| {
                    let revision = rt.commit_generation();
                    state.semantic.observe(rt, &PrivacyPolicy::Strict);
                    let tree = tree_json_core(rt, rt.clock);
                    json!({
                        "frame": frame, "revision": revision, "window": &key, "idle": idle, "tree": tree,
                    })
                });
                match result {
                    Some(payload) => reply.send_ok(payload),
                    None => reply.send_err(
                        ERR_WINDOW,
                        format!("window {key:?} runtime is not initialized yet"),
                        Some(json!({ "window": key, "frame": frame })),
                    ),
                }
            }
            Method::TreeDiff(m) => {
                let TreeDiffMethod { window, since_revision, allow_keys } = *m;
                let key = match self.resolve_window(host, window.as_deref()) {
                    Ok(k) => k,
                    Err(avail) => {
                        Self::send_window_not_found(
                            reply, avail, window.as_deref().or(self.default_window.as_deref()),
                        );
                        return;
                    }
                };
                let frame = host.presented_frame(&key);
                let idle = host.is_idle(&key);
                let policy = if allow_keys.is_empty() {
                    PrivacyPolicy::Strict
                } else {
                    PrivacyPolicy::Allowlist { keys: allow_keys }
                };
                let state = self.state_for_mut(&key);
                let result = host.with_rt(&key, |rt| {
                    state.semantic.diff_json(rt, &key, frame, idle, since_revision, &policy)
                });
                match result {
                    Some(payload) => reply.send_ok(payload),
                    None => reply.send_err(
                        ERR_WINDOW,
                        format!("window {key:?} runtime is not initialized yet"),
                        Some(json!({ "window": key, "frame": frame })),
                    ),
                }
            }
            Method::A11yAudit(m) => {
                let A11yAuditMethod { window, options } = *m;
                let key = match self.resolve_window(host, window.as_deref()) {
                    Ok(k) => k,
                    Err(avail) => {
                        Self::send_window_not_found(
                            reply, avail, window.as_deref().or(self.default_window.as_deref()),
                        );
                        return;
                    }
                };
                let frame = host.presented_frame(&key);
                let idle = host.is_idle(&key);
                let result = host.with_rt(&key, |rt| eval_a11y_audit(rt, &options, &key, frame, idle));
                match result {
                    Some(payload) => reply.send_ok(payload),
                    None => reply.send_err(
                        ERR_WINDOW,
                        format!("window {key:?} runtime is not initialized yet"),
                        Some(json!({ "window": key, "frame": frame })),
                    ),
                }
            }
            Method::Find(m) => {
                let FindMethod { window, query } = *m;
                let key = match self.resolve_window(host, window.as_deref()) {
                    Ok(k) => k,
                    Err(avail) => {
                        Self::send_window_not_found(
                            reply, avail, window.as_deref().or(self.default_window.as_deref()),
                        );
                        return;
                    }
                };
                let frame = host.presented_frame(&key);
                match host.with_rt(&key, |rt| eval_find(rt, &query, &key, frame)) {
                    Some(payload) => reply.send_ok(payload),
                    None => reply.send_err(
                        ERR_WINDOW,
                        format!("window {key:?} runtime is not initialized yet"),
                        Some(json!({ "window": key, "frame": frame })),
                    ),
                }
            }
            Method::Action(m) => self.dispatch_action(*m, host, now, reply),
            Method::CaptureSave(m) => self.dispatch_capture_save(*m, host, reply),
            Method::Snap(m) => self.dispatch_snap(*m, host, reply),
            Method::Input(m) => self.dispatch_input(*m, host, now, reply),
            Method::Wait(m) => self.dispatch_wait(*m, host, now, reply),
            Method::Clock(m) => self.dispatch_clock(*m, host, now, reply),
            Method::WindowAppearance(m) => self.dispatch_appearance(*m, host, now, reply),
            Method::WindowResize(_) => reply.send_err(
                ERR_WINDOW, "window.resize is not supported on mobile hosts", None,
            ),
            Method::WindowForeground { .. } => reply.send_err(
                ERR_WINDOW, "window.foreground is not supported on mobile hosts", None,
            ),
            Method::RecordStart(_) | Method::RecordStop { .. } => reply.send_err(
                ERR_RECORDING,
                "live video recording is not supported on mobile hosts; use snap or capture.save",
                None,
            ),
            Method::Quit { confirm } => {
                if !confirm {
                    reply.send_err(ERR_GUARD_REQUIRED, "quit requires {\"confirm\": true}", None);
                } else {
                    reply.send_err(ERR_WINDOW, "quit is managed by the mobile OS lifecycle", None);
                }
            }
        }
    }
}

impl Drop for MobileInspectBridge {
    fn drop(&mut self) {
        self.shutdown();
    }
}
