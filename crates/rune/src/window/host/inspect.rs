//! UI-thread coordinator connecting `--inspect-socket` (`tooling::inspect_socket`) to live native
//! window [`Host`] instances.

use std::sync::Arc;
use std::sync::atomic::AtomicUsize;
use std::time::Duration;

use serde_json::json;
use winit::event_loop::ActiveEventLoop;

use crate::rewind::capture::{
    CaptureOptions, ObservedSurfaceCounts, PrivacyPolicy, prepare_runecap_core,
};
use crate::time::Instant;
use crate::tooling::inspect_socket::MAX_PENDING_WAITS;
use crate::tooling::inspect_socket::protocol::{
    ActionMethod, CaptureSaveMethod, ClockMethod, ClockMode, ERR_ACTION_REJECTED, ERR_CLOCK,
    ERR_INPUT, ERR_INPUT_DENIED, ERR_OVERLOADED, ERR_SHUTDOWN, ERR_STALE_REVISION, ERR_TIMEOUT,
    ERR_WINDOW, FindMethod, InputMethod, Method, RecordStartMethod, SnapMethod,
    WaitCondition, WaitMethod, WindowAppearanceMethod, WindowResizeMethod, hello_result_with_meta,
};
use crate::tooling::inspect_socket::semantic::{ActionDispatchError, dispatch_semantic_action};
use crate::tooling::inspect_socket::transport::{
    CaptureWriteJob, IncomingRequest, InspectServer, ReplyHandle,
};
use crate::tooling::{Kind, dispatch_inspect_window_batch, tree_json_core};
use crate::window::AnyHost;

mod hosts;
mod live;
mod offscreen;

use hosts::{
    HostWindowSet, attach_live_inspect_clipboard, check_batch_input_denied,
    dispatch_overlay_inspect_batch, find_host_by_key_mut, find_overlay_by_key_mut,
    find_overlay_by_key_ref, find_overlay_with_file_dialog_mut, host_ref_at,
    is_file_dialog_only_batch, next_offscreen_fallback_at, pending_item_settled,
    request_inspect_host_redraw, request_inspect_redraws, resolve_host_index, resolve_host_mut,
    run_inspect_offscreen_fallback, send_window_not_found, summarize_windows, touched_host_keys,
};

/// What payload a satisfied pending wait replies with once its frame/condition matches.
pub(super) enum PendingKind {
    Wait,
    InputAck { dispatched: usize, touched_keys: Vec<String> },
    ActionAck { action: &'static str, revision: u64 },
    ClockAdvance { advanced: f64 },
    WindowResize { width: f32, height: f32 },
    WindowAppearance,
}

struct PendingWait {
    window: String,
    condition: WaitCondition,
    deadline: Option<Instant>,
    fallback_at: Option<Instant>,
    timeout_secs: f64,
    kind: PendingKind,
    reply: ReplyHandle,
}

/// Event-loop-owned bridge for `--inspect-socket`, stored on [`crate::window::Windows`].
pub(in crate::window) struct InspectBridge {
    /// Declared before `server` so pending waits cancel before `server` shuts down even if a
    /// field drops directly without calling `shutdown()`.
    waits: Vec<PendingWait>,
    paced_batches: Vec<live::PacedBatch>,
    recordings: Vec<live::ActiveRecording>,
    snap_fallbacks: Vec<(String, Instant)>,
    pending_snaps: Arc<AtomicUsize>,
    offscreen: offscreen::OffscreenFallbackCache,
    inspect_clipboard: Option<crate::clipboard::MemoryClipboard>,
    server: InspectServer,
    default_window: Option<String>,
    background_locked: bool,
}

impl InspectBridge {
    /// Creates a new bridge wrapping a bound [`InspectServer`].
    #[cfg_attr(target_os = "android", allow(dead_code))]
    pub(in crate::window) fn new(
        server: InspectServer,
        default_window: Option<String>,
        background_locked: bool,
    ) -> Self {
        Self {
            server,
            default_window,
            background_locked,
            waits: Vec::new(),
            paced_batches: Vec::new(),
            recordings: Vec::new(),
            snap_fallbacks: Vec::new(),
            pending_snaps: Arc::new(AtomicUsize::new(0)),
            offscreen: offscreen::OffscreenFallbackCache::default(),
            inspect_clipboard: None,
        }
    }

    /// Earliest timeout, fallback, paced-input, or recording tick deadline so the event loop
    /// sleeps via `WaitUntil` with zero polling.
    pub(in crate::window) fn next_deadline(&self) -> Option<Instant> {
        self.waits
            .iter()
            .flat_map(|w| [w.deadline, w.fallback_at])
            .flatten()
            .chain(self.snap_fallbacks.iter().map(|(_, due)| *due))
            .chain(self.paced_batches.iter().filter_map(live::PacedBatch::next_due))
            .chain(
                self.recordings
                    .iter()
                    .filter(|r| !r.recorder.is_stopped())
                    .map(|r| r.next_tick),
            )
            .min()
    }

    /// Drains newly arrived socket requests and dispatches each on the UI thread.
    pub(in crate::window) fn drain_requests(
        &mut self,
        hosts: &mut [Option<Box<dyn AnyHost>>],
        event_loop: &ActiveEventLoop,
        now: Instant,
    ) {
        if let Some(board) = &self.inspect_clipboard {
            attach_live_inspect_clipboard(hosts, board);
        }
        if self.server.take_idle_disconnect() {
            for slot in hosts.iter_mut().flatten() {
                if let Some(h) = slot.as_inspect_host() {
                    h.inspect.semantic.trim_idle();
                }
            }
        }
        while let Some(incoming) = self.server.try_recv() {
            self.dispatch_one(incoming, hosts, event_loop, now);
            if event_loop.exiting() {
                break;
            }
        }
    }

    /// Evaluates active paced batches, live recordings, offscreen fallbacks, and condition waits.
    pub(in crate::window) fn poll_waits(
        &mut self,
        hosts: &mut [Option<Box<dyn AnyHost>>],
        now: Instant,
    ) {
        self.poll_paced_batches(hosts, now);
        self.poll_recordings(hosts, now);
        self.poll_offscreen_fallbacks(hosts, now);

        if self.waits.is_empty() {
            return;
        }
        let pending = std::mem::take(&mut self.waits);
        for mut item in pending {
            let Some((mut frame, mut idle, mut cond_matched)) =
                find_host_by_key_mut(hosts, &item.window).map(|host| {
                    let frame = host.presented_frame();
                    let idle = host.is_inspect_idle();
                    (frame, idle, item.condition.matches(host.app.rt(), frame, idle))
                })
            else {
                item.reply.send_err(
                    ERR_WINDOW,
                    format!("window {:?} closed while waiting", item.window),
                    Some(json!({ "window": item.window, "frame": 0 })),
                );
                continue;
            };
            let mut used_offscreen = false;
            let mut ready = cond_matched && pending_item_settled(hosts, &item.window, &item.kind);
            if !ready && item.fallback_at.is_some_and(|fb| now >= fb) {
                let (rendered, can_offscreen) = run_inspect_offscreen_fallback(
                    hosts,
                    &item.window,
                    cond_matched,
                    &item.kind,
                    &mut self.offscreen,
                    now,
                );
                used_offscreen = rendered;
                item.fallback_at = next_offscreen_fallback_at(can_offscreen, now);
                if let Some(host) = find_host_by_key_mut(hosts, &item.window) {
                    frame = host.presented_frame();
                    idle = host.is_inspect_idle();
                    cond_matched = item.condition.matches(host.app.rt(), frame, idle);
                }
                ready = cond_matched && pending_item_settled(hosts, &item.window, &item.kind);
            }
            if ready && let Some(host) = find_host_by_key_mut(hosts, &item.window) {
                match item.kind {
                    PendingKind::Wait => item.reply.send_ok(json!({
                        "frame": frame,
                        "window": item.window,
                        "idle": idle,
                        "matched": true,
                        "offscreen": used_offscreen,
                    })),
                    PendingKind::InputAck { dispatched, .. } => item.reply.send_ok(json!({
                        "frame": frame,
                        "window": item.window,
                        "dispatched": dispatched,
                        "presented": true,
                        "offscreen": used_offscreen,
                    })),
                    PendingKind::ActionAck { action, revision } => item.reply.send_ok(json!({
                        "frame": frame,
                        "window": item.window,
                        "action": action,
                        "revision": revision,
                        "newRevision": host.app.rt().commit_generation(),
                        "dispatched": true,
                        "presented": true,
                        "offscreen": used_offscreen,
                    })),
                    PendingKind::ClockAdvance { advanced } => item.reply.send_ok(json!({
                        "frame": frame,
                        "window": item.window,
                        "mode": host.inspect.virtual_clock.mode_str(),
                        "t": host.app.rt().clock,
                        "anim_t": host.app.rt().t,
                        "advanced": advanced,
                        "presented": true,
                        "offscreen": used_offscreen,
                    })),
                    PendingKind::WindowResize { width, height } => item.reply.send_ok(json!({
                        "frame": frame,
                        "window": item.window,
                        "width": width,
                        "height": height,
                        "presented": true,
                        "offscreen": used_offscreen,
                    })),
                    PendingKind::WindowAppearance => item.reply.send_ok(json!({
                        "frame": frame,
                        "window": item.window,
                        "dark": host.app.rt().env.system_dark,
                        "presented": true,
                        "offscreen": used_offscreen,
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

    /// Cancels pending frame captures across all live hosts before shutting down the inspector
    /// server so parked capture callbacks release their writer handles before teardown.
    pub(in crate::window) fn shutdown_with_hosts(&mut self, hosts: &mut [Option<Box<dyn AnyHost>>]) {
        for slot in hosts.iter_mut().flatten() {
            if let Some(host) = slot.as_inspect_host() {
                host.app.frame_capture_cancel(crate::CaptureError::WindowClosed);
            }
        }
        self.shutdown();
    }

    /// Cancels pending waits/batches, stops active recordings, closes the listener, unlinks the
    /// owned socket file, and stops the off-UI-thread snapshot writer.
    pub(in crate::window) fn shutdown(&mut self) {
        for item in self.waits.drain(..) {
            item.reply.send_err(
                ERR_SHUTDOWN,
                "application exited before inspector wait completed",
                Some(json!({ "window": item.window })),
            );
        }
        for batch in self.paced_batches.drain(..) {
            batch.cancel_on_shutdown();
        }
        for mut rec in self.recordings.drain(..) {
            rec.recorder.shutdown();
        }
        self.snap_fallbacks.clear();
        self.offscreen.clear();
        self.server.shutdown();
    }

    fn dispatch_one(
        &mut self,
        incoming: IncomingRequest,
        hosts: &mut [Option<Box<dyn AnyHost>>],
        event_loop: &ActiveEventLoop,
        now: Instant,
    ) {
        let IncomingRequest { request, reply } = incoming;
        match request.method {
            Method::Hello => {
                let (default_key, summaries, frame) =
                    summarize_windows(hosts, self.default_window.as_deref(), |k| self.is_recording_window(k));
                reply.send_ok(hello_result_with_meta(
                    default_key.as_deref(),
                    summaries,
                    frame,
                    self.server.is_stdin(),
                    self.background_locked,
                ));
            }
            Method::Windows => {
                let (default_key, summaries, frame) =
                    summarize_windows(hosts, self.default_window.as_deref(), |k| self.is_recording_window(k));
                reply.send_ok(json!({ "windows": summaries, "defaultWindow": default_key, "frame": frame }));
            }
            Method::Tree { window } => {
                let requested = window.as_deref().or(self.default_window.as_deref());
                let Some((key, host)) = resolve_host_mut(hosts, window.as_deref(), self.default_window.as_deref()) else {
                    if let Some(target) = requested
                        && let Some(ov) = find_overlay_by_key_ref(hosts, target)
                    {
                        reply.send_ok(ov.inspect_tree_payload());
                        return;
                    }
                    send_window_not_found(reply, hosts, requested);
                    return;
                };
                let frame = host.presented_frame();
                let idle = host.is_inspect_idle();
                let revision = host.app.rt().commit_generation();
                host.inspect.semantic.observe(host.app.rt(), &PrivacyPolicy::Strict);
                let tree = tree_json_core(host.app.rt(), host.app.rt().clock);
                reply.send_ok(json!({ "frame": frame, "revision": revision, "window": key, "idle": idle, "tree": tree }));
            }
            Method::TreeDiff(m) => self.dispatch_tree_diff(hosts, *m, reply),
            Method::A11yAudit(m) => self.dispatch_a11y_audit(hosts, *m, reply),
            Method::Find(m) => {
                let FindMethod { window, query } = *m;
                self.dispatch_find(hosts, window, query, reply);
            }
            Method::Action(m) => {
                let ActionMethod { window, revision, target, action, custom_id, await_frame, timeout } = *m;
                let Some((key, host)) = resolve_host_mut(hosts, window.as_deref(), self.default_window.as_deref()) else {
                    send_window_not_found(reply, hosts, window.as_deref().or(self.default_window.as_deref()));
                    return;
                };
                let before_frame = host.presented_frame();
                if host.options.is_inspect_input_denied() {
                    reply.send_err(
                        ERR_INPUT_DENIED,
                        format!("window {key:?} denies synthetic inspector actions"),
                        Some(json!({ "window": key, "frame": before_frame })),
                    );
                    return;
                }
                if await_frame && host.shown_win().is_none() && !host.can_offscreen_render() {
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
                        request_inspect_host_redraw(host);
                        if await_frame {
                            let fallback = self.fallback_instant_for(host, now);
                            self.push_wait_with_fallback(
                                key,
                                WaitCondition {
                                    frame: Some(before_frame.saturating_add(1)),
                                    ..Default::default()
                                },
                                now,
                                timeout,
                                fallback,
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
            Method::CaptureSave(m) => {
                let CaptureSaveMethod { window, path, max_bytes, allow_keys, build_id } = *m;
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
            Method::Snap(m) => {
                let SnapMethod { window, path, rect } = *m;
                let Some((key, host)) = resolve_host_mut(hosts, window.as_deref(), self.default_window.as_deref()) else {
                    send_window_not_found(reply, hosts, window.as_deref().or(self.default_window.as_deref()));
                    return;
                };
                let Some(writer) = self.server.snap_writer() else {
                    reply.send_err(ERR_SHUTDOWN, "snapshot writer is not running", None);
                    return;
                };
                let occluded = host.is_occluded_for_inspect();
                let can_offscreen = host.can_offscreen_render();
                if host.enqueue_inspect_snap(key.clone(), path, rect, writer, Arc::clone(&self.pending_snaps), reply) {
                    if occluded && can_offscreen {
                        let _rendered = offscreen::render_inspect_offscreen_frame(host, &mut self.offscreen, now);
                    } else if can_offscreen {
                        self.arm_snap_fallback(&key, now);
                    }
                }
            }
            Method::Input(m) => {
                let InputMethod { window, events, await_frame, paced, timeout } = *m;
                let requested = window.as_deref().or(self.default_window.as_deref());
                let Some(initial_idx) = resolve_host_index(hosts, window.as_deref(), self.default_window.as_deref()) else {
                    if let Some(target) = requested
                        && let Some(ov) = find_overlay_by_key_mut(hosts, target)
                    {
                        match dispatch_overlay_inspect_batch(ov, &events) {
                            Ok((key, frame, dispatched)) => reply.send_ok(json!({
                                "frame": frame,
                                "window": key,
                                "dispatched": dispatched,
                                "presented": false,
                            })),
                            Err(msg) => reply.send_err(ERR_INPUT, msg, Some(json!({ "window": target, "frame": 0 }))),
                        }
                        return;
                    }
                    send_window_not_found(reply, hosts, requested);
                    return;
                };
                // Default-window file-dialog resolution falls back to a live overlay holding a
                // pending file dialog when the target window itself has none open (matching
                // headless `--desktop` and `run_pool`).
                if window.is_none()
                    && is_file_dialog_only_batch(&events)
                    && host_ref_at(hosts, initial_idx).app.rt().file_dialog().is_none()
                    && let Some(ov) = find_overlay_with_file_dialog_mut(hosts)
                {
                    match dispatch_overlay_inspect_batch(ov, &events) {
                        Ok((key, frame, dispatched)) => reply.send_ok(json!({
                            "frame": frame,
                            "window": key,
                            "dispatched": dispatched,
                            "presented": false,
                        })),
                        Err(msg) => reply.send_err(ERR_INPUT, msg, Some(json!({ "window": ov.name(), "frame": 0 }))),
                    }
                    return;
                }
                let (key, before_frame, initial_shown, initial_can_offscreen) = {
                    let h = host_ref_at(hosts, initial_idx);
                    (
                        h.native_handle.key().to_owned(),
                        h.presented_frame(),
                        h.shown_win().is_some(),
                        h.can_offscreen_render(),
                    )
                };
                if let Some(denied_key) = check_batch_input_denied(hosts, initial_idx, &events) {
                    reply.send_err(
                        ERR_INPUT_DENIED,
                        format!("window {denied_key:?} denies synthetic inspector input"),
                        Some(json!({ "window": denied_key, "frame": before_frame })),
                    );
                    return;
                }
                let has_switch = events.iter().any(|e| matches!(e.kind, Kind::SelectWindow(_)));
                if await_frame && !events.is_empty() && !has_switch && !initial_shown && !initial_can_offscreen {
                    reply.send_err(
                        ERR_WINDOW,
                        format!("window {key:?} is not currently shown"),
                        Some(json!({ "window": key, "frame": before_frame })),
                    );
                    return;
                }
                if paced && !events.is_empty() {
                    self.start_paced_input(hosts, key, events, await_frame, timeout, now, reply);
                    return;
                }
                match dispatch_inspect_window_batch(
                    &mut HostWindowSet { hosts, inspect_clipboard: &mut self.inspect_clipboard },
                    initial_idx,
                    &events,
                ) {
                    Ok(out) if out.dispatched == 0 => {
                        let final_frame = host_ref_at(hosts, out.final_idx).presented_frame();
                        reply.send_ok(json!({ "frame": final_frame, "window": out.final_key, "dispatched": 0, "presented": true }));
                    }
                    Ok(out) => {
                        request_inspect_redraws(hosts, &out.touched, Some(out.final_idx), false);
                        let touched_keys = touched_host_keys(hosts, &out.touched, out.final_idx);
                        let final_h = host_ref_at(hosts, out.final_idx);
                        let final_frame = final_h.presented_frame();
                        if await_frame && (final_h.shown_win().is_some() || final_h.can_offscreen_render()) {
                            let fallback = self.fallback_instant_for(final_h, now);
                            self.push_wait_with_fallback(
                                out.final_key,
                                WaitCondition { frame: Some(final_frame.saturating_add(1)), ..Default::default() },
                                now,
                                timeout,
                                fallback,
                                PendingKind::InputAck { dispatched: out.dispatched, touched_keys },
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
            Method::Wait(m) => {
                let WaitMethod { window, condition, timeout } = *m;
                if !reply.expects_reply() {
                    return;
                }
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
                    let fallback = self.fallback_instant_for(host, now);
                    self.push_wait_with_fallback(key, condition, now, timeout, fallback, PendingKind::Wait, reply);
                }
            }
            Method::Clock(m) => {
                let ClockMethod { window, mode, advance, await_frame, timeout } = *m;
                let Some((key, host)) = resolve_host_mut(hosts, window.as_deref(), self.default_window.as_deref()) else {
                    send_window_not_found(reply, hosts, window.as_deref().or(self.default_window.as_deref()));
                    return;
                };
                let before_frame = host.presented_frame();
                if let Some(new_mode) = mode {
                    let virtual_on = new_mode == ClockMode::Virtual;
                    host.inspect.virtual_clock.set_enabled(virtual_on);
                    if !virtual_on && host.app.rt().animating && host.shown_win().is_some() {
                        request_inspect_host_redraw(host);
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
                    if await_frame && host.shown_win().is_none() && !host.can_offscreen_render() {
                        reply.send_err(
                            ERR_WINDOW,
                            format!("window {key:?} is not currently shown"),
                            Some(json!({ "window": key, "frame": before_frame })),
                        );
                        return;
                    }
                    request_inspect_host_redraw(host);
                    if await_frame {
                        let fallback = self.fallback_instant_for(host, now);
                        self.push_wait_with_fallback(
                            key,
                            WaitCondition {
                                frame: Some(before_frame.saturating_add(1)),
                                ..Default::default()
                            },
                            now,
                            timeout,
                            fallback,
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
            Method::WindowResize(m) => {
                let WindowResizeMethod { window, width, height, await_frame, timeout } = *m;
                self.dispatch_window_resize(hosts, window, width, height, await_frame, timeout, now, reply);
            }
            Method::WindowAppearance(m) => {
                let WindowAppearanceMethod { window, patch, await_frame, timeout } = *m;
                self.dispatch_window_appearance(hosts, window, patch, await_frame, timeout, now, reply);
            }
            Method::WindowForeground { window, confirm } => {
                self.dispatch_window_foreground(hosts, event_loop, window, confirm, reply);
            }
            Method::RecordStart(m) => {
                let RecordStartMethod { window, config } = *m;
                self.dispatch_record_start(hosts, window, config, now, reply);
            }
            Method::RecordStop { window } => {
                self.dispatch_record_stop(hosts, window, reply);
            }
            Method::Quit { confirm } => {
                self.dispatch_quit(hosts, event_loop, confirm, reply);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn push_wait_with_fallback(
        &mut self,
        window: String,
        condition: WaitCondition,
        now: Instant,
        timeout: Duration,
        fallback_at: Option<Instant>,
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
        let deadline = now.checked_add(timeout);
        let fallback_at = match (fallback_at, deadline) {
            (Some(fb), Some(dl)) => Some(fb.min(dl)),
            (fb, _) => fb,
        };
        self.waits.push(PendingWait {
            window,
            condition,
            deadline,
            fallback_at,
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
