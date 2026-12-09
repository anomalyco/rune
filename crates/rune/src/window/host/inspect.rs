//! UI-thread coordinator connecting `--inspect-socket` (`tooling::inspect_socket`) to live native
//! window [`Host`] instances.

use std::path::PathBuf;
use std::time::Duration;

use serde_json::{Value, json};

use super::Host;
use crate::frame::capture::{CaptureKind, CapturedData};
use crate::time::Instant;
use crate::rewind::capture::{
    CaptureOptions, ObservedSurfaceCounts, PrivacyPolicy, prepare_runecap_core,
};
use crate::tooling::inspect_socket::protocol::{
    ClockMode, ERR_ACTION_REJECTED, ERR_CAPTURE, ERR_CLOCK, ERR_INPUT, ERR_SHUTDOWN,
    ERR_STALE_REVISION, ERR_TIMEOUT, ERR_WINDOW, Method, WaitCondition, hello_result,
};
use crate::tooling::inspect_socket::semantic::{ActionDispatchError, dispatch_semantic_action};
use crate::tooling::inspect_socket::transport::{
    CaptureWriteJob, IncomingRequest, InspectServer, ReplyHandle, SnapWriteJob,
};
use crate::tooling::{
    Ev, InspectDismiss, InspectWindowSet, Kind, SyntheticDragOut, dispatch_inspect_one_event,
    dispatch_inspect_window_batch, tree_json_core,
};
use crate::window::AnyHost;
use crate::window::surface::Win;

/// What payload a satisfied pending wait replies with once its frame/condition matches.
enum PendingKind {
    Wait,
    InputAck { dispatched: usize },
    ActionAck { action: &'static str, revision: u64 },
    ClockAdvance { advanced: f64 },
}

struct PendingWait {
    window: String,
    condition: WaitCondition,
    deadline: Option<Instant>,
    timeout_secs: f64,
    kind: PendingKind,
    reply: ReplyHandle,
}

/// Event-loop-owned bridge for `--inspect-socket`, stored on [`crate::window::Windows`].
pub(in crate::window) struct InspectBridge {
    /// Declared before `server` so pending waits cancel before `server` shuts down even if a
    /// field drops directly without calling `shutdown()`.
    waits: Vec<PendingWait>,
    server: InspectServer,
    default_window: Option<String>,
}

impl InspectBridge {
    /// Creates a new bridge wrapping a bound [`InspectServer`].
    #[cfg_attr(target_os = "android", allow(dead_code))]
    pub(in crate::window) fn new(server: InspectServer, default_window: Option<String>) -> Self {
        Self {
            server,
            default_window,
            waits: Vec::new(),
        }
    }

    /// Earliest timeout deadline among active pending waits so the loop sleeps via `WaitUntil`
    /// with zero polling.
    pub(in crate::window) fn next_deadline(&self) -> Option<Instant> {
        self.waits.iter().filter_map(|w| w.deadline).min()
    }

    /// Drains newly arrived socket requests and dispatches each on the UI thread.
    pub(in crate::window) fn drain_requests(
        &mut self,
        hosts: &mut [Option<Box<dyn AnyHost>>],
        now: Instant,
    ) {
        if self.server.take_idle_disconnect() {
            for slot in hosts.iter_mut().flatten() {
                if let Some(h) = slot.as_inspect_host() {
                    h.inspect.semantic.trim_idle();
                }
            }
        }
        while let Some(incoming) = self.server.try_recv() {
            self.dispatch_one(incoming, hosts, now);
        }
    }

    /// Evaluates active condition waits against presented frames and expires timed-out waits.
    pub(in crate::window) fn poll_waits(
        &mut self,
        hosts: &mut [Option<Box<dyn AnyHost>>],
        now: Instant,
    ) {
        if self.waits.is_empty() {
            return;
        }
        let pending = std::mem::take(&mut self.waits);
        for item in pending {
            let Some(host) = find_host_by_key_mut(hosts, &item.window) else {
                item.reply.send_err(
                    ERR_WINDOW,
                    format!("window {:?} closed while waiting", item.window),
                    Some(json!({ "window": item.window, "frame": 0 })),
                );
                continue;
            };
            let frame = host.presented_frame();
            let idle = host.is_inspect_idle();
            if item.condition.matches(host.app.rt(), frame, idle) {
                match item.kind {
                    PendingKind::Wait => item.reply.send_ok(json!({
                        "frame": frame,
                        "window": item.window,
                        "idle": idle,
                        "matched": true,
                    })),
                    PendingKind::InputAck { dispatched } => item.reply.send_ok(json!({
                        "frame": frame,
                        "window": item.window,
                        "dispatched": dispatched,
                        "presented": true,
                    })),
                    PendingKind::ActionAck { action, revision } => item.reply.send_ok(json!({
                        "frame": frame,
                        "window": item.window,
                        "action": action,
                        "revision": revision,
                        "newRevision": host.app.rt().commit_generation(),
                        "dispatched": true,
                        "presented": true,
                    })),
                    PendingKind::ClockAdvance { advanced } => item.reply.send_ok(json!({
                        "frame": frame,
                        "window": item.window,
                        "mode": host.inspect.virtual_clock.mode_str(),
                        "t": host.app.rt().clock,
                        "anim_t": host.app.rt().t,
                        "advanced": advanced,
                        "presented": true,
                    })),
                }
                continue;
            }
            if item.deadline.is_some_and(|due| now >= due) {
                item.reply.send_err(
                    ERR_TIMEOUT,
                    format!("timed out after {:.3}s waiting on window {:?}", item.timeout_secs, item.window),
                    Some(json!({
                        "frame": frame,
                        "window": item.window,
                        "idle": idle,
                    })),
                );
                continue;
            }
            self.waits.push(item);
        }
    }

    /// Cancels all pending waits, closes the listener, unlinks the owned socket file, and drains
    /// the off-UI-thread snapshot writer.
    pub(in crate::window) fn shutdown(&mut self) {
        for item in self.waits.drain(..) {
            item.reply.send_err(
                ERR_SHUTDOWN,
                "application exited before inspector wait completed",
                Some(json!({ "window": item.window })),
            );
        }
        self.server.shutdown();
    }

    fn dispatch_one(
        &mut self,
        incoming: IncomingRequest,
        hosts: &mut [Option<Box<dyn AnyHost>>],
        now: Instant,
    ) {
        let IncomingRequest { request, reply } = incoming;
        match request.method {
            Method::Hello => {
                let (default_key, summaries, frame) = summarize_windows(hosts, self.default_window.as_deref());
                reply.send_ok(hello_result(default_key.as_deref(), summaries, frame));
            }
            Method::Windows => {
                let (default_key, summaries, frame) = summarize_windows(hosts, self.default_window.as_deref());
                reply.send_ok(json!({ "windows": summaries, "defaultWindow": default_key, "frame": frame }));
            }
            Method::Tree { window } => {
                let Some((key, host)) = resolve_host_mut(hosts, window.as_deref(), self.default_window.as_deref()) else {
                    send_window_not_found(reply, hosts, window.as_deref().or(self.default_window.as_deref()));
                    return;
                };
                let frame = host.presented_frame();
                let idle = host.is_inspect_idle();
                let revision = host.app.rt().commit_generation();
                host.inspect.semantic.observe(host.app.rt(), &PrivacyPolicy::Strict);
                let tree = tree_json_core(host.app.rt(), host.app.rt().clock);
                reply.send_ok(json!({ "frame": frame, "revision": revision, "window": key, "idle": idle, "tree": tree }));
            }
            Method::TreeDiff { window, since_revision, allow_keys } => {
                let Some((key, host)) = resolve_host_mut(hosts, window.as_deref(), self.default_window.as_deref()) else {
                    send_window_not_found(reply, hosts, window.as_deref().or(self.default_window.as_deref()));
                    return;
                };
                let frame = host.presented_frame();
                let idle = host.is_inspect_idle();
                let policy = if allow_keys.is_empty() {
                    PrivacyPolicy::Strict
                } else {
                    PrivacyPolicy::Allowlist { keys: allow_keys }
                };
                let payload = host.inspect.semantic.diff_json(
                    host.app.rt(),
                    &key,
                    frame,
                    idle,
                    since_revision,
                    &policy,
                );
                reply.send_ok(payload);
            }
            Method::Action { window, revision, target, action, custom_id, await_frame, timeout } => {
                let Some((key, host)) = resolve_host_mut(hosts, window.as_deref(), self.default_window.as_deref()) else {
                    send_window_not_found(reply, hosts, window.as_deref().or(self.default_window.as_deref()));
                    return;
                };
                let before_frame = host.presented_frame();
                if await_frame && host.shown_win().is_none() {
                    reply.send_err(
                        ERR_WINDOW,
                        format!("window {key:?} is not currently shown"),
                        Some(json!({ "window": key, "frame": before_frame })),
                    );
                    return;
                }
                match dispatch_semantic_action(
                    host.app.rt_mut(),
                    &host.inspect.semantic,
                    revision,
                    &target,
                    action,
                    custom_id.as_deref(),
                ) {
                    Ok(()) => {
                        if let Some(w) = &host.win {
                            w.request_redraw();
                        }
                        if await_frame {
                            self.push_wait(
                                key,
                                WaitCondition {
                                    frame: Some(before_frame.saturating_add(1)),
                                    ..Default::default()
                                },
                                now,
                                timeout,
                                PendingKind::ActionAck {
                                    action: action.as_str(),
                                    revision,
                                },
                                reply,
                            );
                        } else {
                            reply.send_ok(json!({
                                "frame": before_frame,
                                "window": key,
                                "action": action.as_str(),
                                "revision": revision,
                                "dispatched": true,
                                "presented": false,
                            }));
                        }
                    }
                    Err(ActionDispatchError::StaleRevision { requested, current }) => {
                        reply.send_err(
                            ERR_STALE_REVISION,
                            format!(
                                "stale tree revision: action requested revision {requested}, current revision is {current}"
                            ),
                            Some(json!({
                                "window": key,
                                "frame": before_frame,
                                "expectedRevision": requested,
                                "currentRevision": current,
                            })),
                        );
                    }
                    Err(ActionDispatchError::StalePending { current }) => {
                        reply.send_err(
                            ERR_STALE_REVISION,
                            format!(
                                "stale tree revision: runtime has uncommitted mutations or queued actions at revision {current}; await next frame and re-query tree"
                            ),
                            Some(json!({
                                "window": key,
                                "frame": before_frame,
                                "expectedRevision": revision,
                                "currentRevision": current,
                                "pendingChanges": true,
                            })),
                        );
                    }
                    Err(ActionDispatchError::Rejected(reason)) => {
                        reply.send_err(
                            ERR_ACTION_REJECTED,
                            reason,
                            Some(json!({
                                "window": key,
                                "frame": before_frame,
                                "revision": revision,
                                "action": action.as_str(),
                            })),
                        );
                    }
                }
            }
            Method::CaptureSave { window, path, max_bytes, allow_keys, build_id } => {
                let Some((key, host)) = resolve_host_mut(hosts, window.as_deref(), self.default_window.as_deref()) else {
                    send_window_not_found(reply, hosts, window.as_deref().or(self.default_window.as_deref()));
                    return;
                };
                let Some(writer) = self.server.snap_writer() else {
                    reply.send_err(ERR_SHUTDOWN, "capture writer is not running", None);
                    return;
                };
                let frame = host.presented_frame();
                let revision = host.app.rt().commit_generation();
                let totals = host.meter.totals();
                let surface = ObservedSurfaceCounts {
                    redraws: totals.redraws,
                    unpaced: totals.unpaced,
                    presents: totals.presents,
                    skipped: totals.skipped,
                    occluded: totals.occluded,
                    timeouts: totals.timeouts,
                    outdated: totals.outdated,
                    configures: totals.configures,
                };
                let policy = if allow_keys.is_empty() {
                    PrivacyPolicy::Strict
                } else {
                    PrivacyPolicy::Allowlist { keys: allow_keys }
                };
                let window_label = (!policy.is_strict()).then(|| key.clone());
                let deltas = host.inspect.semantic.recent_deltas_for_policy(&policy);
                let opts = CaptureOptions {
                    max_bytes,
                    privacy: policy,
                    build_id,
                    window_label,
                    extra_unsupported: Vec::new(),
                };
                let clip = host.app.rt().rewind().map(crate::rewind::Rewind::snapshot_clip);
                // Prepare raw in-memory observations on the UI thread; JSON encoding, BLAKE3
                // hashing, byte-budget trimming, and disk I/O all run off the UI thread on `writer`.
                let capture = prepare_runecap_core(
                    host.app.rt(),
                    clip.as_ref(),
                    None,
                    Some(host.inspect.semantic.id_table()),
                    Some(&deltas),
                    Some(surface),
                    frame,
                    &opts,
                );
                writer.submit_capture(CaptureWriteJob {
                    window: key,
                    frame,
                    revision,
                    path,
                    max_bytes,
                    capture: Box::new(capture),
                    reply,
                });
            }
            Method::Snap { window, path, rect } => {
                let Some((key, host)) = resolve_host_mut(hosts, window.as_deref(), self.default_window.as_deref()) else {
                    send_window_not_found(reply, hosts, window.as_deref().or(self.default_window.as_deref()));
                    return;
                };
                let Some(writer) = self.server.snap_writer() else {
                    reply.send_err(ERR_SHUTDOWN, "snapshot writer is not running", None);
                    return;
                };
                host.enqueue_inspect_snap(key, path, rect, writer, reply);
            }
            Method::Input { window, events, await_frame, timeout } => {
                let Some(initial_idx) = resolve_host_index(hosts, window.as_deref(), self.default_window.as_deref()) else {
                    send_window_not_found(reply, hosts, window.as_deref().or(self.default_window.as_deref()));
                    return;
                };
                let (key, before_frame, initial_shown) = {
                    let h = host_ref_at(hosts, initial_idx);
                    (h.native_handle.key().to_owned(), h.presented_frame(), h.shown_win().is_some())
                };
                let has_switch = events.iter().any(|e| matches!(e.kind, Kind::SelectWindow(_)));
                if await_frame && !events.is_empty() && !has_switch && !initial_shown {
                    reply.send_err(
                        ERR_WINDOW,
                        format!("window {key:?} is not currently shown"),
                        Some(json!({ "window": key, "frame": before_frame })),
                    );
                    return;
                }
                match dispatch_inspect_window_batch(&mut HostWindowSet(hosts), initial_idx, &events) {
                    Ok(out) if out.dispatched == 0 => {
                        let final_frame = host_ref_at(hosts, out.final_idx).presented_frame();
                        reply.send_ok(json!({ "frame": final_frame, "window": out.final_key, "dispatched": 0, "presented": true }));
                    }
                    Ok(out) => {
                        request_inspect_redraws(hosts, &out.touched, Some(out.final_idx), false);
                        let final_h = host_ref_at(hosts, out.final_idx);
                        let final_frame = final_h.presented_frame();
                        if await_frame && final_h.shown_win().is_some() {
                            self.push_wait(
                                out.final_key,
                                WaitCondition { frame: Some(final_frame.saturating_add(1)), ..Default::default() },
                                now,
                                timeout,
                                PendingKind::InputAck { dispatched: out.dispatched },
                                reply,
                            );
                        } else {
                            reply.send_ok(json!({ "frame": final_frame, "window": out.final_key, "dispatched": out.dispatched, "presented": false }));
                        }
                    }
                    Err((msg, touched)) => {
                        request_inspect_redraws(hosts, &touched, None, true);
                        reply.send_err(ERR_INPUT, msg, Some(json!({ "window": key, "frame": before_frame })));
                    }
                }
            }
            Method::Wait { window, condition, timeout } => {
                let Some((key, host)) = resolve_host_mut(hosts, window.as_deref(), self.default_window.as_deref()) else {
                    send_window_not_found(reply, hosts, window.as_deref().or(self.default_window.as_deref()));
                    return;
                };
                let frame = host.presented_frame();
                let idle = host.is_inspect_idle();
                if condition.matches(host.app.rt(), frame, idle) {
                    reply.send_ok(json!({
                        "frame": frame,
                        "window": key,
                        "idle": idle,
                        "matched": true,
                    }));
                } else if timeout.is_zero() {
                    reply.send_err(
                        ERR_TIMEOUT,
                        format!("wait condition not satisfied on window {key:?}"),
                        Some(json!({ "frame": frame, "window": key, "idle": idle })),
                    );
                } else {
                    self.push_wait(key, condition, now, timeout, PendingKind::Wait, reply);
                }
            }
            Method::Clock { window, mode, advance, await_frame, timeout } => {
                let Some((key, host)) = resolve_host_mut(hosts, window.as_deref(), self.default_window.as_deref()) else {
                    send_window_not_found(reply, hosts, window.as_deref().or(self.default_window.as_deref()));
                    return;
                };
                let before_frame = host.presented_frame();
                if let Some(new_mode) = mode {
                    let virtual_on = new_mode == ClockMode::Virtual;
                    host.inspect.virtual_clock.set_enabled(virtual_on);
                    if !virtual_on
                        && host.app.rt().animating
                        && let Some(w) = host.shown_win()
                    {
                        w.request_redraw();
                    }
                }
                if let Some(dt) = advance {
                    if let Err(why) = host.inspect.virtual_clock.queue_advance(dt) {
                        reply.send_err(
                            ERR_CLOCK,
                            why,
                            Some(json!({ "window": key, "frame": before_frame })),
                        );
                        return;
                    }
                    if await_frame && host.shown_win().is_none() {
                        reply.send_err(
                            ERR_WINDOW,
                            format!("window {key:?} is not currently shown"),
                            Some(json!({ "window": key, "frame": before_frame })),
                        );
                        return;
                    }
                    if let Some(w) = &host.win {
                        w.request_redraw();
                    }
                    if await_frame {
                        self.push_wait(
                            key,
                            WaitCondition {
                                frame: Some(before_frame.saturating_add(1)),
                                ..Default::default()
                            },
                            now,
                            timeout,
                            PendingKind::ClockAdvance { advanced: dt },
                            reply,
                        );
                        return;
                    }
                    reply.send_ok(json!({
                        "frame": before_frame, "window": key, "mode": host.inspect.virtual_clock.mode_str(),
                        "t": host.app.rt().clock, "anim_t": host.app.rt().t, "advanced": dt, "presented": false,
                    }));
                    return;
                }
                reply.send_ok(json!({
                    "frame": before_frame, "window": key, "mode": host.inspect.virtual_clock.mode_str(),
                    "t": host.app.rt().clock, "anim_t": host.app.rt().t,
                }));
            }
        }
    }

    fn push_wait(
        &mut self,
        window: String,
        condition: WaitCondition,
        now: Instant,
        timeout: Duration,
        kind: PendingKind,
        reply: ReplyHandle,
    ) {
        self.waits.push(PendingWait {
            window,
            condition,
            deadline: now.checked_add(timeout),
            timeout_secs: timeout.as_secs_f64(),
            kind,
            reply,
        });
    }
}

impl Drop for InspectBridge {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn summarize_windows(
    hosts: &[Option<Box<dyn AnyHost>>],
    cli_default: Option<&str>,
) -> (Option<String>, Vec<Value>, u64) {
    let mut out = Vec::new();
    let mut first_key: Option<(String, u64)> = None;
    let mut matched_default: Option<(String, u64)> = None;
    for host in hosts.iter().flatten() {
        let Some(h) = host.as_inspect_host_ref() else { continue };
        if h.life.finished() {
            continue;
        }
        let key = h.native_handle.key().to_owned();
        let frame = h.presented_frame();
        let idle = h.is_inspect_idle();
        let shown = h.shown_win().is_some();
        if first_key.is_none() {
            first_key = Some((key.clone(), frame));
        }
        if cli_default == Some(key.as_str()) {
            matched_default = Some((key.clone(), frame));
        }
        out.push(json!({
            "key": key,
            "frame": frame,
            "revision": h.app.rt().commit_generation(),
            "idle": idle,
            "shown": shown,
            "clockMode": h.inspect.virtual_clock.mode_str(),
        }));
    }
    let chosen = matched_default.or(first_key);
    let (default_key, frame) = match chosen {
        Some((k, f)) => (Some(k), f),
        None => (cli_default.map(str::to_owned), 0),
    };
    (default_key, out, frame)
}

fn find_host_index_by_key(hosts: &[Option<Box<dyn AnyHost>>], key: &str) -> Option<usize> {
    hosts.iter().position(|slot| {
        slot.as_deref()
            .and_then(|h| h.as_inspect_host_ref())
            .is_some_and(|h| !h.life.finished() && h.native_handle.key() == key)
    })
}

fn resolve_host_index(
    hosts: &[Option<Box<dyn AnyHost>>],
    requested: Option<&str>,
    cli_default: Option<&str>,
) -> Option<usize> {
    if let Some(target) = requested.or(cli_default) {
        return find_host_index_by_key(hosts, target);
    }
    hosts.iter().position(|slot| {
        slot.as_deref().and_then(|h| h.as_inspect_host_ref()).is_some_and(|h| !h.life.finished())
    })
}

fn host_ref_at(hosts: &[Option<Box<dyn AnyHost>>], idx: usize) -> &Host {
    hosts[idx].as_deref().and_then(|h| h.as_inspect_host_ref()).expect("resolved inspect host")
}

fn host_mut_at(hosts: &mut [Option<Box<dyn AnyHost>>], idx: usize) -> &mut Host {
    hosts[idx].as_deref_mut().and_then(|h| h.as_inspect_host()).expect("resolved inspect host")
}

fn find_host_by_key_mut<'a>(hosts: &'a mut [Option<Box<dyn AnyHost>>], key: &str) -> Option<&'a mut Host> {
    let idx = find_host_index_by_key(hosts, key)?;
    Some(host_mut_at(hosts, idx))
}

fn resolve_host_mut<'a>(
    hosts: &'a mut [Option<Box<dyn AnyHost>>],
    requested: Option<&str>,
    cli_default: Option<&str>,
) -> Option<(String, &'a mut Host)> {
    let idx = resolve_host_index(hosts, requested, cli_default)?;
    let host = host_mut_at(hosts, idx);
    Some((host.native_handle.key().to_owned(), host))
}

fn available_host_keys(hosts: &[Option<Box<dyn AnyHost>>]) -> Vec<String> {
    hosts
        .iter()
        .flatten()
        .filter_map(|h| h.as_inspect_host_ref())
        .filter(|h| !h.life.finished())
        .map(|h| h.native_handle.key().to_owned())
        .collect()
}

fn request_inspect_redraws(
    hosts: &mut [Option<Box<dyn AnyHost>>],
    touched: &[usize],
    final_idx: Option<usize>,
    only_if_stale: bool,
) {
    for (idx, slot) in hosts.iter_mut().enumerate() {
        let Some(h) = slot.as_deref_mut().and_then(|s| s.as_inspect_host()) else { continue };
        if h.life.finished() { continue; }
        let was_touched = touched.contains(&idx) || final_idx == Some(idx);
        let needs = h.app.rt().drag_ends_pending()
            || h.app.rt().has_app_drag_pending()
            || (was_touched && (!only_if_stale || h.app.rt().stale()));
        if needs && let Some(w) = &h.win { w.request_redraw(); }
    }
}

struct HostWindowSet<'a>(&'a mut [Option<Box<dyn AnyHost>>]);

impl InspectWindowSet for HostWindowSet<'_> {
    fn find_window(&self, key: &str) -> Option<usize> { find_host_index_by_key(self.0, key) }
    fn window_key(&self, idx: usize) -> &str { host_ref_at(self.0, idx).native_handle.key() }
    fn available_keys(&self) -> Vec<String> { available_host_keys(self.0) }
    fn with_window_rt<R>(&mut self, idx: usize, f: impl FnOnce(&mut crate::runtime::RuntimeCore) -> R) -> R {
        f(host_mut_at(self.0, idx).app.rt_mut())
    }
    fn dispatch_one(
        &mut self,
        idx: usize,
        event_idx: usize,
        ev: &Ev,
        active_drag_out: &mut Option<SyntheticDragOut>,
    ) -> Result<(), String> {
        host_mut_at(self.0, idx).dispatch_inspect_event(event_idx, ev, active_drag_out)
    }
}

fn send_window_not_found(reply: ReplyHandle, hosts: &[Option<Box<dyn AnyHost>>], requested: Option<&str>) {
    let available = available_host_keys(hosts);
    let msg = match requested {
        Some(key) => format!("window {key:?} not found (open: {})", available.join(", ")),
        None => "no open window available".to_owned(),
    };
    reply.send_err(ERR_WINDOW, msg, Some(json!({ "windows": available, "frame": 0 })));
}

impl Host {
    /// Total frames presented by this native window host (`0` before the first presented frame).
    pub(in crate::window) fn presented_frame(&self) -> u64 {
        self.meter.totals().presents
    }

    /// Whether this window has presented at least one frame and is currently resting with no
    /// pending animation, dirty commit, input, readback, or virtual clock step.
    pub(in crate::window) fn is_inspect_idle(&self) -> bool {
        let rt = self.app.rt();
        self.presented_frame() > 0
            && self.idle
            && !self.app.compositor_animating()
            && !rt.animating
            && !rt.stale()
            && !rt.has_pending_input()
            && !rt.has_pending_frame_captures()
            && !rt.has_pending_after_presented()
            && !self.inspect.has_pending_virtual_dt()
            && self.win.as_ref().is_some_and(Win::rests)
    }

    /// Injects one parsed script event directly into Rune's own input dispatch without requiring
    /// OS focus, delegating to [`dispatch_inspect_one_event`] and dismissing any native file
    /// dialog or pop-up menu presenter resolved synthetically.
    fn dispatch_inspect_event(
        &mut self,
        idx: usize,
        ev: &Ev,
        active_drag_out: &mut Option<SyntheticDragOut>,
    ) -> Result<(), String> {
        let key = self.native_handle.key();
        let (file_dialog, popup, menus) = (&mut self.file_dialog, &mut self.popup, &self.menus);
        let (last_down, drag_target) = (&mut self.inspect.last_down, &mut self.inspect.drag_target);
        let mut out = Ok(());
        self.app.with_driver(&mut |rt, driver| {
            out = dispatch_inspect_one_event(
                rt, driver, idx, ev, key, last_down, drag_target, active_drag_out,
                |selector| menus.fire(selector),
                |dismiss| match dismiss {
                    InspectDismiss::FileDialog => file_dialog.dismiss(),
                    InspectDismiss::PopupMenu => popup.dismiss(),
                },
            );
        });
        out
    }

    /// Enqueues a staged sRGB8 frame readback whose PNG encoding and disk write run off the UI
    /// thread on `writer`.
    fn enqueue_inspect_snap(
        &mut self,
        window: String,
        path: PathBuf,
        rect: Option<[f32; 4]>,
        writer: crate::tooling::inspect_socket::transport::SnapWriter,
        reply: ReplyHandle,
    ) {
        let before_frame = self.presented_frame();
        if self.shown_win().is_none() {
            reply.send_err(
                ERR_WINDOW,
                format!("window {window:?} is not currently shown"),
                Some(json!({ "window": window, "frame": before_frame })),
            );
            return;
        }
        let meter_shared = self.meter.shared();
        self.app.rt_mut().host.frame_captures.enqueue_raw(
            rect,
            CaptureKind::Srgb8,
            Box::new(move |_states, result, _tx| {
                let current_presents = crate::sync::lock_unpoisoned(&meter_shared).totals.presents;
                let frame = current_presents.min(before_frame.saturating_add(1));
                match result {
                    Ok(CapturedData::Srgb8(pixels)) => {
                        writer.submit(SnapWriteJob {
                            window,
                            frame,
                            path,
                            pixels,
                            reply,
                        });
                    }
                    Ok(CapturedData::LinearF32(_)) => {
                        reply.send_err(
                            ERR_CAPTURE,
                            "unexpected linear capture format for sRGB snap",
                            Some(json!({ "frame": frame, "window": window })),
                        );
                    }
                    Err(err) => {
                        reply.send_err(
                            ERR_CAPTURE,
                            err.to_string(),
                            Some(json!({ "frame": frame, "window": window })),
                        );
                    }
                }
            }),
        );
        if let Some(w) = &self.win {
            w.request_redraw();
        }
    }
}