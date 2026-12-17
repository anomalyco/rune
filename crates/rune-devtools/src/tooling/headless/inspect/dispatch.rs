//! JSON-RPC 2.0 request dispatcher connecting `--inspect-socket` (`tooling::inspect_socket`) to a
//! headless [`WindowPool`].

use std::sync::Arc;
use std::sync::atomic::AtomicUsize;
use std::time::Duration;

use rune_json::{Value, json};

use crate::frame::clock::FrameClock;
use crate::rewind::capture::{
    CaptureOptions, ObservedSurfaceCounts, PrivacyPolicy, prepare_runecap_core,
};
use crate::time::Instant;
use crate::tooling::inspect_socket::MAX_PENDING_WAITS;
use crate::tooling::inspect_socket::protocol::{
    A11yAuditMethod, ActionMethod, CaptureSaveMethod, ClockMethod, ClockMode, ERR_ACTION_REJECTED,
    ERR_CLOCK, ERR_INPUT, ERR_INPUT_DENIED, ERR_OVERLOADED, ERR_SHUTDOWN, ERR_STALE_REVISION,
    ERR_TIMEOUT, ERR_WINDOW, FindMethod, InputMethod, Method, RecordStartMethod, SnapMethod,
    TreeDiffMethod, WaitCondition, WaitMethod, WindowAppearanceMethod, WindowResizeMethod,
    hello_result_with_meta,
};
use crate::tooling::inspect_socket::query::eval_a11y_audit;
use crate::tooling::inspect_socket::semantic::{ActionDispatchError, dispatch_semantic_action};
use crate::tooling::inspect_socket::transport::{
    CaptureWriteJob, IncomingRequest, InspectServer, ReplyHandle, SnapWriter,
};
use crate::tooling::tree_json_core;

use super::super::windows::WindowPool;
use super::input::{HeadlessInputError, dispatch_headless_input, enqueue_headless_snap};
use super::live::{HeadlessRecording, check_headless_batch_input_denied};

/// What payload a satisfied pending wait replies with once its frame/condition matches.
#[doc(hidden)] pub enum PendingKind {
    Wait,
    InputAck { dispatched: usize, touched_keys: Vec<String> },
    ActionAck { action: &'static str, revision: u64 },
    ClockAdvance { advanced: f64 },
    WindowResize { width: f32, height: f32 },
    WindowAppearance,
}

fn is_runtime_settled(rt: &crate::runtime::RuntimeCore) -> bool {
    !rt.has_pending_clipboard() && !rt.has_pending_input() && !rt.stale()
}

impl PendingKind {
    fn is_settled(&self, pool: &mut WindowPool, idx: usize) -> bool {
        match self {
            Self::ActionAck { .. } => {
                let settled = is_runtime_settled(pool.windows[idx].app.rt());
                if !settled {
                    if pool.windows[idx].visible() {
                        pool.windows[idx].inspect.redraw = true;
                    } else {
                        pool.windows[idx].inspect.woken = true;
                    }
                }
                settled
            }
            Self::InputAck { touched_keys, .. } => {
                let mut settled = is_runtime_settled(pool.windows[idx].app.rt());
                if !settled {
                    if pool.windows[idx].visible() {
                        pool.windows[idx].inspect.redraw = true;
                    } else {
                        pool.windows[idx].inspect.woken = true;
                    }
                }
                for key in touched_keys {
                    let Some(t_idx) = find_window_index(pool, key) else { continue };
                    if t_idx == idx {
                        continue;
                    }
                    if !is_runtime_settled(pool.windows[t_idx].app.rt()) {
                        if pool.windows[t_idx].visible() {
                            pool.windows[t_idx].inspect.redraw = true;
                        } else {
                            pool.windows[t_idx].inspect.woken = true;
                        }
                        settled = false;
                    }
                }
                settled
            }
            Self::Wait
            | Self::ClockAdvance { .. }
            | Self::WindowResize { .. }
            | Self::WindowAppearance => true,
        }
    }
}

#[doc(hidden)] pub struct PendingWait {
    window: String,
    condition: WaitCondition,
    deadline: Option<Instant>,
    timeout_secs: f64,
    kind: PendingKind,
    reply: ReplyHandle,
}

/// Headless coordinator for `--inspect-socket`, mirroring `window::host::inspect::InspectBridge`.
#[doc(hidden)] pub struct HeadlessInspectBridge {
    /// Declared before `server` so pending waits cancel before `server` shuts down even if this
    /// struct drops directly without calling `shutdown()`.
    waits: Vec<PendingWait>,
    #[doc(hidden)] pub recordings: Vec<HeadlessRecording>,
    pending_snaps: Arc<AtomicUsize>,
    server: Option<InspectServer>,
    #[doc(hidden)] pub default_window: Option<String>,
    #[doc(hidden)] pub max_texture_dim: u32,
}

impl HeadlessInspectBridge {
    #[doc(hidden)] pub fn new(
        server: InspectServer,
        default_window: Option<String>,
        max_texture_dim: u32,
    ) -> Self {
        Self {
            waits: Vec::new(),
            recordings: Vec::new(),
            pending_snaps: Arc::new(AtomicUsize::new(0)),
            server: Some(server),
            default_window,
            max_texture_dim,
        }
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn for_test(default_window: Option<String>) -> Self {
        Self {
            waits: Vec::new(),
            recordings: Vec::new(),
            pending_snaps: Arc::new(AtomicUsize::new(0)),
            server: None,
            default_window,
            max_texture_dim: crate::window::max_surface_dim(None),
        }
    }

    /// Earliest timeout or recording tick deadline so the loop sleeps without polling.
    #[doc(hidden)] pub fn next_deadline(&self) -> Option<Instant> {
        self.waits
            .iter()
            .filter_map(|w| w.deadline)
            .chain(
                self.recordings
                    .iter()
                    .filter(|r| !r.recorder.is_stopped())
                    .map(|r| r.next_tick),
            )
            .min()
    }

    /// Drains newly arrived socket requests and dispatches each against `pool`.
    #[doc(hidden)] pub fn drain_requests(
        &mut self,
        pool: &mut WindowPool,
        scale: f32,
        now: Instant,
        now_t: f64,
        clocks: &mut [FrameClock],
    ) {
        let Some(server) = self.server.as_ref() else { return };
        if server.take_idle_disconnect() {
            for win in &mut pool.windows {
                if !win.finished() {
                    win.inspect.host.semantic.trim_idle();
                }
            }
        }
        let writer = server.snap_writer();
        let mut batch = Vec::new();
        while let Some(incoming) = server.try_recv() {
            batch.push(incoming);
        }
        for incoming in batch {
            self.dispatch_one(incoming, pool, scale, now, now_t, clocks, writer.clone());
            if pool.exited() {
                break;
            }
        }
    }

    /// Evaluates active recordings and condition waits against presented frames.
    #[doc(hidden)] pub fn poll_waits(&mut self, pool: &mut WindowPool, now: Instant) {
        self.poll_recordings(pool, now);
        if self.waits.is_empty() {
            return;
        }
        let pending = std::mem::take(&mut self.waits);
        for item in pending {
            let Some(idx) = find_window_index(pool, &item.window) else {
                item.reply.send_err(
                    ERR_WINDOW,
                    format!("window {:?} closed while waiting", item.window),
                    Some(json!({ "window": item.window, "frame": 0 })),
                );
                continue;
            };
            let (frame, idle, cond_matched) = {
                let win = &pool.windows[idx];
                let frame = win.inspect.presented_frame;
                let idle = win.is_inspect_idle();
                (frame, idle, item.condition.matches(win.app.rt(), frame, idle))
            };
            if cond_matched && item.kind.is_settled(pool, idx) {
                let win = &pool.windows[idx];
                match item.kind {
                    PendingKind::Wait => item.reply.send_ok(json!({
                        "frame": frame, "window": item.window, "idle": idle, "matched": true,
                    })),
                    PendingKind::InputAck { dispatched, .. } => item.reply.send_ok(json!({
                        "frame": frame, "window": item.window,
                        "dispatched": dispatched, "presented": true,
                    })),
                    PendingKind::ActionAck { action, revision } => item.reply.send_ok(json!({
                        "frame": frame, "window": item.window, "action": action,
                        "revision": revision, "newRevision": win.app.rt().commit_generation(),
                        "dispatched": true, "presented": true,
                    })),
                    PendingKind::ClockAdvance { advanced } => item.reply.send_ok(json!({
                        "frame": frame, "window": item.window,
                        "mode": win.inspect.host.virtual_clock.mode_str(),
                        "t": win.app.rt().clock, "anim_t": win.app.rt().t,
                        "advanced": advanced, "presented": true,
                    })),
                    PendingKind::WindowResize { width, height } => item.reply.send_ok(json!({
                        "frame": frame, "window": item.window,
                        "width": width, "height": height, "presented": true,
                    })),
                    PendingKind::WindowAppearance => item.reply.send_ok(json!({
                        "frame": frame, "window": item.window,
                        "dark": win.app.rt().env.system_dark, "presented": true,
                    })),
                }
                continue;
            }
            if item.deadline.is_some_and(|due| now >= due) {
                item.reply.send_err(
                    ERR_TIMEOUT,
                    format!("timed out after {:.3}s waiting on window {:?}", item.timeout_secs, item.window),
                    Some(json!({ "frame": frame, "window": item.window, "idle": idle })),
                );
                continue;
            }
            self.waits.push(item);
        }
    }

    /// Cancels pending frame captures across all headless windows before shutting down the
    /// inspector server so parked capture callbacks release their writer handles before teardown.
    #[doc(hidden)] pub fn shutdown_with_pool(&mut self, pool: &mut WindowPool) {
        for win in &mut pool.windows {
            win.app.cancel_frame_captures(crate::CaptureError::WindowClosed);
        }
        self.shutdown();
    }

    /// Cancels all pending waits, closes the listener, unlinks the owned socket file, and stops
    /// the off-UI-thread snapshot writer.
    #[doc(hidden)] pub fn shutdown(&mut self) {
        for item in self.waits.drain(..) {
            item.reply.send_err(
                ERR_SHUTDOWN,
                "application exited before inspector wait completed",
                Some(json!({ "window": item.window })),
            );
        }
        for mut rec in self.recordings.drain(..) {
            rec.recorder.shutdown();
        }
        if let Some(mut server) = self.server.take() {
            server.shutdown();
        }
    }

    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn dispatch_one(
        &mut self,
        incoming: IncomingRequest,
        pool: &mut WindowPool,
        scale: f32,
        now: Instant,
        now_t: f64,
        clocks: &mut [FrameClock],
        writer: Option<SnapWriter>,
    ) {
        let IncomingRequest { request, reply } = incoming;
        match request.method {
            Method::Hello => {
                let (default_key, summaries, frame) =
                    summarize_windows(pool, self.default_window.as_deref(), |k| self.is_recording_window(k));
                let is_stdin = self.server.as_ref().is_some_and(InspectServer::is_stdin);
                reply.send_ok(hello_result_with_meta(default_key.as_deref(), summaries, frame, is_stdin, false));
            }
            Method::Windows => {
                let (default_key, summaries, frame) =
                    summarize_windows(pool, self.default_window.as_deref(), |k| self.is_recording_window(k));
                reply.send_ok(json!({
                    "windows": summaries, "defaultWindow": default_key, "frame": frame,
                }));
            }
            Method::Tree { window } => {
                let Some((idx, key, reply)) = resolve_window(pool, window.as_deref(), self.default_window.as_deref(), reply) else { return };
                let win = &mut pool.windows[idx];
                let frame = win.inspect.presented_frame;
                let idle = win.is_inspect_idle();
                let revision = win.app.rt().commit_generation();
                win.inspect.host.semantic.observe(win.app.rt(), &PrivacyPolicy::Strict);
                let tree = tree_json_core(win.app.rt(), win.app.rt().clock);
                reply.send_ok(json!({
                    "frame": frame, "revision": revision, "window": key, "idle": idle, "tree": tree,
                }));
            }
            Method::TreeDiff(m) => {
                let TreeDiffMethod { window, since_revision, allow_keys } = *m;
                let Some((idx, key, reply)) = resolve_window(pool, window.as_deref(), self.default_window.as_deref(), reply) else { return };
                let win = &mut pool.windows[idx];
                let frame = win.inspect.presented_frame;
                let idle = win.is_inspect_idle();
                let policy = if allow_keys.is_empty() {
                    PrivacyPolicy::Strict
                } else {
                    PrivacyPolicy::Allowlist { keys: allow_keys }
                };
                let payload = win.inspect.host.semantic.diff_json(
                    win.app.rt(), &key, frame, idle, since_revision, &policy,
                );
                reply.send_ok(payload);
            }
            Method::A11yAudit(m) => {
                let A11yAuditMethod { window, options } = *m;
                let Some((idx, key, reply)) = resolve_window(pool, window.as_deref(), self.default_window.as_deref(), reply) else { return };
                let win = &pool.windows[idx];
                let frame = win.inspect.presented_frame;
                let idle = win.is_inspect_idle();
                reply.send_ok(eval_a11y_audit(win.app.rt(), &options, &key, frame, idle));
            }
            Method::Find(m) => {
                let FindMethod { window, query } = *m;
                self.dispatch_find(pool, window, query, reply);
            }
            Method::Action(m) => {
                let ActionMethod { window, revision, target, action, custom_id, await_frame, timeout } = *m;
                let Some((idx, key, reply)) = resolve_window(pool, window.as_deref(), self.default_window.as_deref(), reply) else { return };
                let win = &mut pool.windows[idx];
                let before_frame = win.inspect.presented_frame;
                if win.app_options.is_inspect_input_denied() {
                    reply.send_err(
                        ERR_INPUT_DENIED,
                        format!("window {key:?} denies synthetic inspector actions"),
                        Some(json!({ "window": key, "frame": before_frame })),
                    );
                    return;
                }
                if await_frame && !win.visible() {
                    reply.send_err(
                        ERR_WINDOW,
                        format!("window {key:?} is not currently shown"),
                        Some(json!({ "window": key, "frame": before_frame })),
                    );
                    return;
                }
                match dispatch_semantic_action(
                    win.app.rt_mut(),
                    &win.inspect.host.semantic,
                    revision,
                    &target,
                    action,
                    custom_id.as_deref(),
                ) {
                    Ok(()) => {
                        win.inspect.redraw = true;
                        if await_frame {
                            self.push_wait(
                                key,
                                WaitCondition { frame: Some(before_frame.saturating_add(1)), ..Default::default() },
                                now,
                                timeout,
                                PendingKind::ActionAck { action: action.as_str(), revision },
                                reply,
                            );
                        } else {
                            reply.send_ok(json!({
                                "frame": before_frame, "window": key, "action": action.as_str(),
                                "revision": revision, "dispatched": true, "presented": false,
                            }));
                        }
                    }
                    Err(ActionDispatchError::StaleRevision { requested, current }) => {
                        reply.send_err(
                            ERR_STALE_REVISION,
                            format!("stale tree revision: action requested revision {requested}, current revision is {current}"),
                            Some(json!({
                                "window": key, "frame": before_frame,
                                "expectedRevision": requested, "currentRevision": current,
                            })),
                        );
                    }
                    Err(ActionDispatchError::StalePending { current }) => {
                        reply.send_err(
                            ERR_STALE_REVISION,
                            format!("stale tree revision: runtime has uncommitted mutations or queued actions at revision {current}; await next frame and re-query tree"),
                            Some(json!({
                                "window": key, "frame": before_frame,
                                "expectedRevision": revision, "currentRevision": current,
                                "pendingChanges": true,
                            })),
                        );
                    }
                    Err(ActionDispatchError::Rejected(reason)) => {
                        reply.send_err(
                            ERR_ACTION_REJECTED,
                            reason,
                            Some(json!({
                                "window": key, "frame": before_frame,
                                "revision": revision, "action": action.as_str(),
                            })),
                        );
                    }
                }
            }
            Method::CaptureSave(m) => {
                let CaptureSaveMethod { window, path, max_bytes, allow_keys, build_id } = *m;
                let Some((idx, key, reply)) = resolve_window(pool, window.as_deref(), self.default_window.as_deref(), reply) else { return };
                let Some(writer) = writer else {
                    reply.send_err(ERR_SHUTDOWN, "capture writer is not running", None);
                    return;
                };
                let win = &mut pool.windows[idx];
                let frame = win.inspect.presented_frame;
                let revision = win.app.rt().commit_generation();
                let surface = ObservedSurfaceCounts {
                    redraws: frame, unpaced: 0, presents: frame, skipped: 0,
                    occluded: 0, timeouts: 0, outdated: 0, configures: 0,
                };
                let policy = if allow_keys.is_empty() {
                    PrivacyPolicy::Strict
                } else {
                    PrivacyPolicy::Allowlist { keys: allow_keys }
                };
                let window_label = (!policy.is_strict()).then(|| key.clone());
                let deltas = win.inspect.host.semantic.recent_deltas_for_policy(&policy);
                let opts = CaptureOptions {
                    max_bytes, privacy: policy, build_id, window_label, extra_unsupported: Vec::new(),
                };
                let clip = win.app.rt().rewind().map(crate::rewind::Rewind::snapshot_clip);
                let capture = prepare_runecap_core(
                    win.app.rt(), clip.as_ref(), None,
                    Some(win.inspect.host.semantic.id_table()),
                    Some(&deltas), Some(surface), frame, &opts,
                );
                writer.submit_capture(CaptureWriteJob {
                    window: key, frame, revision, path, max_bytes,
                    capture: Box::new(capture), reply,
                });
            }
            Method::Snap(m) => {
                let SnapMethod { window, path, rect } = *m;
                let Some((idx, key, reply)) = resolve_window(pool, window.as_deref(), self.default_window.as_deref(), reply) else { return };
                let Some(writer) = writer else {
                    reply.send_err(ERR_SHUTDOWN, "snapshot writer is not running", None);
                    return;
                };
                enqueue_headless_snap(&mut pool.windows[idx], key, path, rect, writer, Arc::clone(&self.pending_snaps), reply);
            }
            Method::Input(m) => {
                let InputMethod { window, events, await_frame, paced: _, timeout } = *m;
                let Some((idx, key, reply)) = resolve_window(pool, window.as_deref(), self.default_window.as_deref(), reply) else { return };
                let before_frame = pool.windows[idx].inspect.presented_frame;
                if let Some(denied_key) = check_headless_batch_input_denied(pool, idx, &events) {
                    reply.send_err(
                        ERR_INPUT_DENIED,
                        format!("window {denied_key:?} denies synthetic inspector input"),
                        Some(json!({ "window": denied_key, "frame": before_frame })),
                    );
                    return;
                }
                let has_switch = events.iter().any(|e| matches!(e.kind, crate::tooling::Kind::SelectWindow(_)));
                if await_frame && !events.is_empty() && !has_switch && !pool.windows[idx].visible() {
                    reply.send_err(
                        ERR_WINDOW,
                        format!("window {key:?} is not currently shown"),
                        Some(json!({ "window": key, "frame": before_frame })),
                    );
                    return;
                }
                match dispatch_headless_input(pool, idx, &key, &events, scale, now_t) {
                    Ok(out) if out.dispatched == 0 => {
                        let final_frame = pool.windows[out.final_idx].inspect.presented_frame;
                        reply.send_ok(json!({
                            "frame": final_frame, "window": out.final_key, "dispatched": 0, "presented": true,
                        }));
                    }
                    Ok(out) => {
                        let final_frame = pool.windows[out.final_idx].inspect.presented_frame;
                        if pool.exited()
                            || pool.quitting()
                            || pool.windows[out.final_idx].finished()
                            || !pool.windows[out.final_idx].visible()
                        {
                            reply.send_ok(json!({
                                "frame": final_frame, "window": out.final_key,
                                "dispatched": out.dispatched, "presented": false,
                            }));
                            return;
                        }
                        pool.windows[out.final_idx].inspect.redraw = true;
                        if await_frame {
                            self.push_wait(
                                out.final_key,
                                WaitCondition { frame: Some(final_frame.saturating_add(1)), ..Default::default() },
                                now,
                                timeout,
                                PendingKind::InputAck {
                                    dispatched: out.dispatched,
                                    touched_keys: out.touched_keys,
                                },
                                reply,
                            );
                        } else {
                            reply.send_ok(json!({
                                "frame": final_frame, "window": out.final_key,
                                "dispatched": out.dispatched, "presented": false,
                            }));
                        }
                    }
                    Err(HeadlessInputError::Denied(denied_key)) => reply.send_err(
                        ERR_INPUT_DENIED,
                        format!("window {denied_key:?} denies synthetic inspector input"),
                        Some(json!({ "window": denied_key, "frame": before_frame })),
                    ),
                    Err(HeadlessInputError::Input(msg)) => reply.send_err(
                        ERR_INPUT,
                        msg,
                        Some(json!({ "window": key, "frame": before_frame })),
                    ),
                }
            }
            Method::Wait(m) => {
                let WaitMethod { window, condition, timeout } = *m;
                if !reply.expects_reply() {
                    return;
                }
                let Some((idx, key, reply)) = resolve_window(pool, window.as_deref(), self.default_window.as_deref(), reply) else { return };
                let win = &pool.windows[idx];
                let frame = win.inspect.presented_frame;
                let idle = win.is_inspect_idle();
                if condition.matches(win.app.rt(), frame, idle) {
                    reply.send_ok(json!({
                        "frame": frame, "window": key, "idle": idle, "matched": true,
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
            Method::Clock(m) => {
                let ClockMethod { window, mode, advance, await_frame, timeout } = *m;
                let Some((idx, key, reply)) = resolve_window(pool, window.as_deref(), self.default_window.as_deref(), reply) else { return };
                let win = &mut pool.windows[idx];
                let before_frame = win.inspect.presented_frame;
                if let Some(new_mode) = mode {
                    let virtual_on = new_mode == ClockMode::Virtual;
                    win.inspect.host.virtual_clock.set_enabled(virtual_on);
                    if !virtual_on {
                        if let Some(clock) = clocks.get_mut(idx) {
                            clock.hold(now);
                        }
                        if (win.app.rt().animating
                            || win.app.compositor_animating()
                            || win.inspect.compositor_animating)
                            && win.visible()
                        {
                            win.inspect.redraw = true;
                        }
                    }
                }
                if let Some(dt) = advance {
                    if let Err(why) = win.inspect.host.virtual_clock.queue_advance(dt) {
                        reply.send_err(ERR_CLOCK, why, Some(json!({ "window": key, "frame": before_frame })));
                        return;
                    }
                    if await_frame && !win.visible() {
                        reply.send_err(
                            ERR_WINDOW,
                            format!("window {key:?} is not currently shown"),
                            Some(json!({ "window": key, "frame": before_frame })),
                        );
                        return;
                    }
                    win.inspect.redraw = true;
                    if await_frame {
                        self.push_wait(
                            key,
                            WaitCondition { frame: Some(before_frame.saturating_add(1)), ..Default::default() },
                            now,
                            timeout,
                            PendingKind::ClockAdvance { advanced: dt },
                            reply,
                        );
                        return;
                    }
                    reply.send_ok(json!({
                        "frame": before_frame, "window": key,
                        "mode": win.inspect.host.virtual_clock.mode_str(),
                        "t": win.app.rt().clock, "anim_t": win.app.rt().t,
                        "advanced": dt, "presented": false,
                    }));
                    return;
                }
                reply.send_ok(json!({
                    "frame": before_frame, "window": key,
                    "mode": win.inspect.host.virtual_clock.mode_str(),
                    "t": win.app.rt().clock, "anim_t": win.app.rt().t,
                }));
            }
            Method::WindowResize(m) => {
                let WindowResizeMethod { window, width, height, await_frame, timeout } = *m;
                self.dispatch_window_resize(pool, window, width, height, scale, await_frame, timeout, now, reply);
            }
            Method::WindowAppearance(m) => {
                let WindowAppearanceMethod { window, patch, await_frame, timeout } = *m;
                self.dispatch_window_appearance(pool, window, patch, await_frame, timeout, now, reply);
            }
            Method::WindowForeground { window, .. } => {
                self.dispatch_window_foreground(pool, window, reply);
            }
            Method::RecordStart(m) => {
                let RecordStartMethod { window, config } = *m;
                self.dispatch_record_start(pool, window, config, scale, now, reply);
            }
            Method::RecordStop { window } => {
                self.dispatch_record_stop(pool, window, reply);
            }
            Method::Quit { confirm } => {
                self.dispatch_quit(pool, confirm, now_t, reply);
            }
        }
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
}

impl Drop for HeadlessInspectBridge {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn summarize_windows(
    pool: &WindowPool,
    cli_default: Option<&str>,
    is_recording: impl Fn(&str) -> bool,
) -> (Option<String>, Vec<Value>, u64) {
    let mut out = Vec::new();
    let mut first_key: Option<(String, u64)> = None;
    let mut matched_default: Option<(String, u64)> = None;
    for win in &pool.windows {
        if win.finished() {
            continue;
        }
        let key = win.key.clone();
        let frame = win.inspect.presented_frame;
        let idle = win.is_inspect_idle();
        let shown = win.visible();
        if first_key.is_none() {
            first_key = Some((key.clone(), frame));
        }
        if cli_default == Some(key.as_str()) {
            matched_default = Some((key.clone(), frame));
        }
        out.push(json!({
            "key": &key,
            "frame": frame,
            "revision": win.app.rt().commit_generation(),
            "idle": idle,
            "shown": shown,
            "occluded": false,
            "inputDenied": win.app_options.is_inspect_input_denied(),
            "backgroundLocked": false,
            "recording": is_recording(&key),
            "clockMode": win.inspect.host.virtual_clock.mode_str(),
        }));
    }
    let chosen = matched_default.or(first_key);
    let (default_key, frame) = match chosen {
        Some((k, f)) => (Some(k), f),
        None => (cli_default.map(str::to_owned), 0),
    };
    (default_key, out, frame)
}

#[doc(hidden)] pub fn find_window_index(pool: &WindowPool, key: &str) -> Option<usize> {
    pool.windows.iter().rposition(|w| !w.finished() && w.key == key)
}

#[doc(hidden)] pub fn resolve_window(
    pool: &WindowPool,
    requested: Option<&str>,
    cli_default: Option<&str>,
    reply: ReplyHandle,
) -> Option<(usize, String, ReplyHandle)> {
    if let Some(target) = requested.or(cli_default) {
        if let Some(idx) = find_window_index(pool, target) {
            return Some((idx, pool.windows[idx].key.clone(), reply));
        }
    } else if let Some(idx) = pool.windows.iter().position(|w| !w.finished()) {
        return Some((idx, pool.windows[idx].key.clone(), reply));
    }
    send_window_not_found(reply, pool, requested.or(cli_default));
    None
}

fn send_window_not_found(reply: ReplyHandle, pool: &WindowPool, requested: Option<&str>) {
    let available: Vec<String> = pool
        .windows
        .iter()
        .filter(|w| !w.finished())
        .map(|w| w.key.clone())
        .collect();
    let msg = match requested {
        Some(key) => format!("window {key:?} not found (open: {})", available.join(", ")),
        None => "no open window available".to_owned(),
    };
    reply.send_err(
        ERR_WINDOW,
        msg,
        Some(json!({ "windows": available, "frame": 0 })),
    );
}
