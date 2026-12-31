//! Additive live inspector operations for native windows: `find`, `window.resize`,
//! `window.appearance`, `window.foreground`, bounded `record.start` / `record.stop`, guarded
//! `quit`, and paced real-time `input` batches.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use rune_json::json;
use winit::event_loop::ActiveEventLoop;

use crate::rewind::capture::PrivacyPolicy;
use crate::time::Instant;
use crate::tooling::inspect_socket::MAX_PACED_BATCHES;
use crate::tooling::inspect_socket::protocol::{
    A11yAuditMethod, ERR_GUARD_REQUIRED, ERR_INPUT, ERR_INPUT_DENIED, ERR_OVERLOADED, ERR_SHUTDOWN,
    ERR_TIMEOUT, ERR_WINDOW, TreeDiffMethod, WaitCondition,
};
use crate::tooling::inspect_socket::query::{
    AppearancePatch, FindQuery, eval_a11y_audit, eval_find,
};
use crate::tooling::inspect_socket::recording::{LiveRecorder, RecordConfig};
use crate::tooling::inspect_socket::transport::ReplyHandle;
use crate::tooling::{
    Ev, Kind, SyntheticDragOut, cancel_batch_app_drag, leave_window_on_inspect_switch,
};
use crate::window::AnyHost;
use crate::window::tooling_hooks::{InspectHost, OFFSCREEN_FALLBACK_DELAY};

use super::hosts::{
    available_host_keys, dispatch_host_inspect_event, find_host_by_key_mut,
    find_host_index_by_key, host_mut_at, host_ref_at, request_inspect_host_redraw,
    request_inspect_redraws, request_live_inspect_resize, resolve_host_mut,
    seed_live_inspect_clipboard, send_window_not_found,
};
use super::{InspectBridge, PendingKind};

/// Builds the JSON-RPC `result` payload for `window.foreground` after releasing Rune's background
/// activation lock, reporting the observed OS `foreground` state separately from
/// `backgroundLocked`.
#[doc(hidden)] pub fn window_foreground_result(
    window: &str,
    frame: u64,
    foreground: bool,
) -> rune_json::Value {
    json!({
        "window": window,
        "frame": frame,
        "foreground": foreground,
        "backgroundLocked": false,
    })
}

#[doc(hidden)] pub struct ActiveRecording {
    #[doc(hidden)] pub recorder: LiveRecorder,
    #[doc(hidden)] pub next_tick: Instant,
    #[doc(hidden)] pub capture_in_flight: Arc<AtomicBool>,
}

#[doc(hidden)] pub struct PacedBatch {
    events: Vec<Ev>,
    next_idx: usize,
    base_t: f64,
    started_at: Instant,
    deadline: Option<Instant>,
    timeout_secs: f64,
    cur_window: String,
    touched_keys: Vec<String>,
    dispatched: usize,
    await_frame: bool,
    active_drag_out: Option<SyntheticDragOut>,
    prior_app_drag: Option<crate::app_drag::AppDragId>,
    reply: Option<ReplyHandle>,
}

impl PacedBatch {
    #[doc(hidden)] pub fn next_due(&self) -> Option<Instant> {
        let ev_due = self.events.get(self.next_idx).and_then(|ev| {
            let rel = (ev.t - self.base_t).max(0.0);
            Duration::try_from_secs_f64(rel).ok().and_then(|d| self.started_at.checked_add(d))
        });
        match (ev_due, self.deadline) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        }
    }

    #[doc(hidden)] pub fn cancel_on_shutdown(mut self) {
        if let Some(drag) = self.active_drag_out.take() {
            drag.finish_without_drop(None, rune_transfer::drag_out::DragOutcome::Cancelled);
        }
        cancel_batch_app_drag(self.prior_app_drag);
        if let Some(reply) = self.reply.take() {
            reply.send_err(
                ERR_SHUTDOWN,
                "application exited before paced input batch completed",
                Some(json!({ "window": self.cur_window })),
            );
        }
    }

    fn abort(
        &mut self,
        hosts: &mut [Option<Box<dyn AnyHost>>],
        code: i64,
        msg: String,
        extra: rune_json::Value,
    ) {
        finish_paced_drag(hosts, &mut self.active_drag_out);
        cancel_batch_app_drag(self.prior_app_drag);
        if let Some(reply) = self.reply.take() {
            reply.send_err(code, msg, Some(extra));
        }
    }

    fn send_immediate_ack(&self, reply: ReplyHandle, frame: u64) {
        reply.send_ok(json!({
            "frame": frame,
            "window": &self.cur_window,
            "dispatched": self.dispatched,
            "paced": true,
            "presented": false,
        }));
    }
}

impl InspectBridge {
    #[doc(hidden)] pub fn is_recording_window(&self, key: &str) -> bool {
        self.recordings.iter().any(|r| r.recorder.window == key && !r.recorder.is_stopped())
    }

    #[doc(hidden)] pub fn dispatch_tree_diff(
        &mut self,
        hosts: &mut [Option<Box<dyn AnyHost>>],
        m: TreeDiffMethod,
        reply: ReplyHandle,
    ) {
        let TreeDiffMethod { window, since_revision, allow_keys } = m;
        let Some((key, host)) = resolve_host_mut(hosts, window.as_deref(), self.default_window.as_deref()) else {
            send_window_not_found(reply, hosts, window.as_deref().or(self.default_window.as_deref()));
            return;
        };
        let frame = host.inspect_presented_frame();
        let idle = host.inspect_is_idle();
        let policy = if allow_keys.is_empty() {
            PrivacyPolicy::Strict
        } else {
            PrivacyPolicy::Allowlist { keys: allow_keys }
        };
        let (rt, inspect) = host.inspect_rt_and_state_mut();
        let payload = inspect.semantic_or_init::<super::SemanticTracker>().diff_json(
            rt,
            &key,
            frame,
            idle,
            since_revision,
            &policy,
        );
        reply.send_ok(payload);
    }

    #[doc(hidden)] pub fn dispatch_a11y_audit(
        &mut self,
        hosts: &mut [Option<Box<dyn AnyHost>>],
        m: A11yAuditMethod,
        reply: ReplyHandle,
    ) {
        let A11yAuditMethod { window, options } = m;
        let Some((key, host)) = resolve_host_mut(hosts, window.as_deref(), self.default_window.as_deref()) else {
            send_window_not_found(reply, hosts, window.as_deref().or(self.default_window.as_deref()));
            return;
        };
        let frame = host.inspect_presented_frame();
        let idle = host.inspect_is_idle();
        reply.send_ok(eval_a11y_audit(host.inspect_rt(), &options, &key, frame, idle));
    }

    #[doc(hidden)] pub fn dispatch_find(
        &mut self,
        hosts: &mut [Option<Box<dyn AnyHost>>],
        window: Option<String>,
        query: FindQuery,
        reply: ReplyHandle,
    ) {
        let Some((key, host)) = resolve_host_mut(hosts, window.as_deref(), self.default_window.as_deref()) else {
            send_window_not_found(reply, hosts, window.as_deref().or(self.default_window.as_deref()));
            return;
        };
        reply.send_ok(eval_find(host.inspect_rt(), &query, &key, host.inspect_presented_frame()));
    }

    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn dispatch_window_resize(
        &mut self,
        hosts: &mut [Option<Box<dyn AnyHost>>],
        window: Option<String>,
        width: f32,
        height: f32,
        await_frame: bool,
        timeout: Duration,
        now: Instant,
        reply: ReplyHandle,
    ) {
        let Some((key, host)) = resolve_host_mut(hosts, window.as_deref(), self.default_window.as_deref()) else {
            send_window_not_found(reply, hosts, window.as_deref().or(self.default_window.as_deref()));
            return;
        };
        let before_frame = host.inspect_presented_frame();
        host.inspect_state_mut().resize_from = None;
        request_live_inspect_resize(host, (width, height), false);
        let (width, height) = host.inspect_rt().window_viewport();
        request_inspect_host_redraw(host);
        if await_frame && (host.inspect_is_shown() || host.inspect_can_offscreen_render()) {
            let fallback = self.fallback_instant_for(host, now);
            self.push_wait_with_fallback(
                key,
                WaitCondition::next_frame(before_frame),
                now,
                timeout,
                fallback,
                PendingKind::WindowResize { width, height },
                reply,
            );
        } else {
            reply.send_window_resize_immediate(before_frame, &key, width, height);
        }
    }

    #[doc(hidden)] pub fn dispatch_window_appearance(
        &mut self,
        hosts: &mut [Option<Box<dyn AnyHost>>],
        window: Option<String>,
        patch: AppearancePatch,
        await_frame: bool,
        timeout: Duration,
        now: Instant,
        reply: ReplyHandle,
    ) {
        let Some((key, host)) = resolve_host_mut(hosts, window.as_deref(), self.default_window.as_deref()) else {
            send_window_not_found(reply, hosts, window.as_deref().or(self.default_window.as_deref()));
            return;
        };
        let before_frame = host.inspect_presented_frame();
        patch.apply_appearance_patch_to_runtime(host, |h| h.inspect_rt_mut(), InspectHost::inspect_set_color_scheme);
        request_inspect_host_redraw(host);
        if await_frame && (host.inspect_is_shown() || host.inspect_can_offscreen_render()) {
            let fallback = self.fallback_instant_for(host, now);
            self.push_wait_with_fallback(
                key,
                WaitCondition::next_frame(before_frame),
                now,
                timeout,
                fallback,
                PendingKind::WindowAppearance,
                reply,
            );
        } else {
            reply.send_window_appearance_immediate(before_frame, &key, host.inspect_rt().env.system_dark);
        }
    }

    #[doc(hidden)] pub fn dispatch_window_foreground(
        &mut self,
        hosts: &mut [Option<Box<dyn AnyHost>>],
        event_loop: &ActiveEventLoop,
        window: Option<String>,
        confirm: bool,
        reply: ReplyHandle,
    ) {
        let Some((key, host)) = resolve_host_mut(hosts, window.as_deref(), self.default_window.as_deref()) else {
            send_window_not_found(reply, hosts, window.as_deref().or(self.default_window.as_deref()));
            return;
        };
        if (host.inspect_state().background_lock || self.background_locked) && !confirm {
            reply.send_err(
                ERR_GUARD_REQUIRED,
                "window.foreground requires {\"confirm\": true} to release background activation lock",
                Some(json!({ "window": key, "backgroundLocked": true })),
            );
            return;
        }
        #[cfg(target_os = "macos")]
        let released_background_lock = self.background_locked || host.inspect_state().background_lock;
        self.background_locked = false;
        host.inspect_state_mut().background_lock = false;
        #[cfg(target_os = "macos")]
        if released_background_lock {
            rune_host::app::shell_hooks::menu_register();
            crate::platform::macos::set_dock_icon(true);
        }
        let foreground = host.inspect_show_and_focus(event_loop);
        reply.send_ok(window_foreground_result(&key, host.inspect_presented_frame(), foreground));
    }

    #[doc(hidden)] pub fn dispatch_record_start(
        &mut self,
        hosts: &mut [Option<Box<dyn AnyHost>>],
        window: Option<String>,
        config: RecordConfig,
        now: Instant,
        reply: ReplyHandle,
    ) {
        let Some((key, host)) = resolve_host_mut(hosts, window.as_deref(), self.default_window.as_deref()) else {
            send_window_not_found(reply, hosts, window.as_deref().or(self.default_window.as_deref()));
            return;
        };
        self.recordings.retain(|r| !r.recorder.is_stopped());
        let already = self.recordings.iter().any(|r| r.recorder.window == key);
        let Some(reply) = reply.check_record_slot(already, self.recordings.len(), &key) else { return };
        let Some(size) = host.inspect_pixel_size() else {
            reply.send_err(
                ERR_WINDOW,
                format!("window {key:?} has no renderable pixel dimensions"),
                Some(json!({ "window": key })),
            );
            return;
        };
        if !host.inspect_is_shown() && !host.inspect_can_offscreen_render() {
            reply.send_err(
                ERR_WINDOW,
                format!("window {key:?} is not currently shown"),
                Some(json!({ "window": key })),
            );
            return;
        }
        if let Some(recorder) = LiveRecorder::start(key, size, config, reply) {
            self.recordings.push(ActiveRecording {
                recorder,
                next_tick: now,
                capture_in_flight: Arc::new(AtomicBool::new(false)),
            });
        }
    }

    #[doc(hidden)] pub fn dispatch_record_stop(
        &mut self,
        hosts: &mut [Option<Box<dyn AnyHost>>],
        window: Option<String>,
        reply: ReplyHandle,
    ) {
        let target_key = resolve_host_mut(hosts, window.as_deref(), self.default_window.as_deref())
            .map(|(key, _)| key)
            .or_else(|| window.or_else(|| self.default_window.clone()));
        LiveRecorder::stop_by_key(&mut self.recordings, target_key, |r| &r.recorder, |r| r.recorder, reply);
    }

    #[doc(hidden)] pub fn dispatch_quit(
        &mut self,
        hosts: &mut [Option<Box<dyn AnyHost>>],
        event_loop: &ActiveEventLoop,
        confirm: bool,
        reply: ReplyHandle,
    ) {
        if !reply.confirm_quit(confirm) {
            return;
        }
        for slot in hosts.iter_mut().flatten() {
            if let Some(host) = slot.as_inspect_host() && !host.inspect_is_finished() {
                host.inspect_quit_exit(event_loop);
                return;
            }
        }
        if crate::quit::request_programmatic_quit(crate::quit::After::Exit) {
            event_loop.exit();
        }
    }

    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn start_paced_input(
        &mut self,
        hosts: &mut [Option<Box<dyn AnyHost>>],
        initial_key: String,
        events: Vec<Ev>,
        await_frame: bool,
        timeout: Duration,
        now: Instant,
        reply: ReplyHandle,
    ) {
        if self.paced_batches.len() >= MAX_PACED_BATCHES {
            reply.send_err(
                ERR_OVERLOADED,
                format!("too many active paced input batches (limit {MAX_PACED_BATCHES})"),
                Some(json!({ "window": initial_key })),
            );
            return;
        }
        let base_t = events.first().map_or(0.0, |e| e.t);
        self.paced_batches.push(PacedBatch {
            events,
            next_idx: 0,
            base_t,
            started_at: now,
            deadline: now.checked_add(timeout),
            timeout_secs: timeout.as_secs_f64(),
            cur_window: initial_key,
            touched_keys: Vec::new(),
            dispatched: 0,
            await_frame,
            active_drag_out: None,
            prior_app_drag: crate::app_drag::global_id(),
            reply: Some(reply),
        });
        self.poll_paced_batches(hosts, now);
    }

    #[doc(hidden)] pub fn poll_paced_batches(&mut self, hosts: &mut [Option<Box<dyn AnyHost>>], now: Instant) {
        if self.paced_batches.is_empty() {
            return;
        }
        let mark_touched = |touched: &mut Vec<usize>, idx: usize| {
            if !touched.contains(&idx) {
                touched.push(idx);
            }
        };
        for mut batch in std::mem::take(&mut self.paced_batches) {
            let elapsed = now.saturating_duration_since(batch.started_at).as_secs_f64();
            let mut touched: Vec<usize> = Vec::new();
            let mut failed: Option<(i64, String)> = None;

            while batch.next_idx < batch.events.len() {
                let rel = (batch.events[batch.next_idx].t - batch.base_t).max(0.0);
                if rel > elapsed {
                    break;
                }
                let idx = batch.next_idx;
                // Borrowed, not cloned: the loop only touches `batch`'s other fields.
                let ev = &batch.events[idx];
                batch.next_idx += 1;

                match &ev.kind {
                    Kind::Mark(_) | Kind::AwaitKey { .. } => continue,
                    Kind::SelectWindow(target) => {
                        let Some(next_idx) = find_host_index_by_key(hosts, target) else {
                            let avail = available_host_keys(hosts).join(", ");
                            failed = Some((
                                ERR_INPUT,
                                format!("event {idx}: window {target:?} not found (open: {avail})"),
                            ));
                            break;
                        };
                        if let Some(cur_idx) = find_host_index_by_key(hosts, &batch.cur_window)
                            && cur_idx != next_idx
                        {
                            let old_key = batch.cur_window.clone();
                            if leave_window_on_inspect_switch(
                                host_mut_at(hosts, cur_idx).inspect_rt_mut(),
                                &old_key,
                                &mut batch.active_drag_out,
                            ) {
                                mark_touched(&mut touched, cur_idx);
                            }
                        }
                        batch.cur_window = host_ref_at(hosts, next_idx).inspect_key().to_owned();
                        continue;
                    }
                    _ => {}
                }

                let Some(cur_idx) = find_host_index_by_key(hosts, &batch.cur_window) else {
                    failed = Some((
                        ERR_WINDOW,
                        format!("window {:?} closed during paced input", batch.cur_window),
                    ));
                    break;
                };
                if host_ref_at(hosts, cur_idx).inspect_input_denied() {
                    failed = Some((
                        ERR_INPUT_DENIED,
                        format!("window {:?} denies synthetic inspector input", batch.cur_window),
                    ));
                    break;
                }
                if let Kind::Clipboard(content) = &ev.kind {
                    seed_live_inspect_clipboard(hosts, Some(cur_idx), &mut self.inspect_clipboard, content);
                    mark_touched(&mut touched, cur_idx);
                    batch.dispatched += 1;
                    continue;
                }
                if let Err(msg) = dispatch_host_inspect_event(host_mut_at(hosts, cur_idx),
                    idx,
                    ev,
                    &mut batch.active_drag_out,
                ) {
                    mark_touched(&mut touched, cur_idx);
                    failed = Some((ERR_INPUT, msg));
                    break;
                }
                mark_touched(&mut touched, cur_idx);
                batch.dispatched += 1;
            }

            for &idx in &touched {
                let key = host_ref_at(hosts, idx).inspect_key();
                if !batch.touched_keys.iter().any(|k| k == key) {
                    batch.touched_keys.push(key.to_owned());
                }
            }
            if !touched.is_empty() {
                request_inspect_redraws(hosts, &touched, None, false);
            }

            if let Some((code, msg)) = failed {
                let extra = json!({ "window": &batch.cur_window });
                batch.abort(hosts, code, msg, extra);
                continue;
            }

            if batch.next_idx >= batch.events.len() {
                finish_paced_drag(hosts, &mut batch.active_drag_out);
                let Some(reply) = batch.reply.take() else { continue };
                let Some(final_idx) = find_host_index_by_key(hosts, &batch.cur_window) else {
                    batch.send_immediate_ack(reply, 0);
                    continue;
                };
                request_inspect_redraws(hosts, &touched, Some(final_idx), false);
                let final_h = host_ref_at(hosts, final_idx);
                let final_frame = final_h.inspect_presented_frame();
                if batch.await_frame && (final_h.inspect_is_shown() || final_h.inspect_can_offscreen_render()) {
                    let remaining = batch
                        .deadline
                        .map(|d| d.saturating_duration_since(now))
                        .unwrap_or_else(|| Duration::from_secs_f64(batch.timeout_secs));
                    let fallback = self.fallback_instant_for(final_h, now);
                    self.push_wait_with_fallback(
                        batch.cur_window,
                        WaitCondition::next_frame(final_frame),
                        now,
                        remaining,
                        fallback,
                        PendingKind::InputAck {
                            dispatched: batch.dispatched,
                            touched_keys: batch.touched_keys,
                        },
                        reply,
                    );
                } else {
                    batch.send_immediate_ack(reply, final_frame);
                }
                continue;
            }

            if batch.deadline.is_some_and(|due| now >= due) {
                let msg = format!(
                    "paced input timed out after {:.3}s on window {:?}",
                    batch.timeout_secs, batch.cur_window
                );
                let extra = json!({ "window": &batch.cur_window, "dispatched": batch.dispatched });
                batch.abort(hosts, ERR_TIMEOUT, msg, extra);
                continue;
            }

            self.paced_batches.push(batch);
        }
    }

    #[doc(hidden)] pub fn poll_recordings(&mut self, hosts: &mut [Option<Box<dyn AnyHost>>], now: Instant) {
        for rec in &mut self.recordings {
            if rec.recorder.is_stopped() || now < rec.next_tick {
                continue;
            }
            rec.next_tick = now.checked_add(rec.recorder.frame_interval).unwrap_or(now);

            let Some(host) = find_host_by_key_mut(hosts, &rec.recorder.window) else {
                rec.recorder.stop_detached();
                continue;
            };
            if !host.inspect_can_offscreen_render() && !host.inspect_has_win() {
                rec.capture_in_flight.store(false, Ordering::Release);
                rec.recorder.repeat_last_frame();
                continue;
            }
            if !rec.recorder.enqueue_srgb_capture(host.inspect_rt_mut(), &rec.capture_in_flight) {
                continue;
            }
            if host.inspect_is_occluded() && host.inspect_can_offscreen_render() {
                if !host.inspect_render_offscreen(&mut self.offscreen, now) {
                    rec.capture_in_flight.store(false, Ordering::Release);
                    rec.recorder.repeat_last_frame();
                }
            } else if host.inspect_has_win() {
                request_inspect_host_redraw(host);
                arm_snap_fallback_in(&mut self.snap_fallbacks, &rec.recorder.window, now);
            } else {
                rec.capture_in_flight.store(false, Ordering::Release);
                rec.recorder.repeat_last_frame();
            }
        }
    }

    #[doc(hidden)] pub fn poll_offscreen_fallbacks(
        &mut self,
        hosts: &mut [Option<Box<dyn AnyHost>>],
        now: Instant,
    ) {
        self.offscreen.retain_keys(&available_host_keys(hosts));
        for (key, due) in std::mem::take(&mut self.snap_fallbacks) {
            let Some(host) = find_host_by_key_mut(hosts, &key) else { continue };
            if !host.inspect_rt().has_pending_frame_captures() {
                continue;
            }
            if now >= due && host.inspect_can_offscreen_render() {
                let _rendered = host.inspect_render_offscreen(&mut self.offscreen, now);
            } else {
                self.snap_fallbacks.push((key, due));
            }
        }
    }

    #[doc(hidden)] pub fn arm_snap_fallback(&mut self, key: &str, now: Instant) {
        arm_snap_fallback_in(&mut self.snap_fallbacks, key, now);
    }

    #[doc(hidden)] pub fn fallback_instant_for(&self, host: &InspectHost, now: Instant) -> Option<Instant> {
        super::hosts::fallback_instant_for_state(
            host.inspect_can_offscreen_render(),
            host.inspect_is_occluded(),
            now,
        )
    }
}

fn arm_snap_fallback_in(fallbacks: &mut Vec<(String, Instant)>, key: &str, now: Instant) {
    let due = now.checked_add(OFFSCREEN_FALLBACK_DELAY).unwrap_or(now);
    if let Some((_, existing)) = fallbacks.iter_mut().find(|(k, _)| k == key) {
        *existing = (*existing).min(due);
    } else {
        fallbacks.push((key.to_owned(), due));
    }
}

fn finish_paced_drag(
    hosts: &mut [Option<Box<dyn AnyHost>>],
    active: &mut Option<SyntheticDragOut>,
) {
    if let Some(drag) = active.take() {
        let rt_host = drag.hovered_window().and_then(|k| find_host_index_by_key(hosts, k));
        match rt_host {
            Some(h_idx) => drag.finish_without_drop(
                Some(host_mut_at(hosts, h_idx).inspect_rt_mut()),
                rune_transfer::drag_out::DragOutcome::Cancelled,
            ),
            None => drag.finish_without_drop(None, rune_transfer::drag_out::DragOutcome::Cancelled),
        }
    }
}
