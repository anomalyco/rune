//! Additive live inspector operations for native windows: `find`, `window.resize`,
//! `window.appearance`, `window.foreground`, bounded `record.start` / `record.stop`, guarded
//! `quit`, and paced real-time `input` batches.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde_json::json;
use winit::event_loop::ActiveEventLoop;

use crate::frame::capture::{CaptureKind, CapturedData};
use crate::time::Instant;
use crate::tooling::inspect_socket::MAX_PACED_BATCHES;
use crate::tooling::inspect_socket::protocol::{
    ERR_GUARD_REQUIRED, ERR_INPUT, ERR_INPUT_DENIED, ERR_OVERLOADED, ERR_RECORDING, ERR_SHUTDOWN,
    ERR_TIMEOUT, ERR_WINDOW, WaitCondition,
};
use crate::tooling::inspect_socket::query::{AppearancePatch, FindQuery, eval_find};
use crate::tooling::inspect_socket::recording::{
    LiveRecorder, MAX_ACTIVE_RECORDINGS, RecordConfig,
};
use crate::tooling::inspect_socket::transport::ReplyHandle;
use crate::tooling::{
    Ev, Kind, SyntheticDragOut, cancel_batch_app_drag, leave_window_on_inspect_switch,
};
use crate::window::AnyHost;
use crate::window::host::Host;

use super::offscreen::{OFFSCREEN_FALLBACK_DELAY, render_inspect_offscreen_frame};
use super::hosts::{
    available_host_keys, find_host_by_key_mut, find_host_index_by_key, host_mut_at, host_ref_at,
    request_inspect_redraws, resolve_host_mut, send_window_not_found,
};
use super::{InspectBridge, PendingKind};

pub(super) struct ActiveRecording {
    pub(super) recorder: LiveRecorder,
    pub(super) next_tick: Instant,
    pub(super) capture_in_flight: Arc<AtomicBool>,
}

pub(super) struct PacedBatch {
    events: Vec<Ev>,
    next_idx: usize,
    base_t: f64,
    started_at: Instant,
    deadline: Option<Instant>,
    timeout_secs: f64,
    cur_window: String,
    dispatched: usize,
    await_frame: bool,
    active_drag_out: Option<SyntheticDragOut>,
    prior_app_drag: Option<crate::app_drag::AppDragId>,
    reply: Option<ReplyHandle>,
}

impl PacedBatch {
    pub(super) fn next_due(&self) -> Option<Instant> {
        let ev_due = self.events.get(self.next_idx).and_then(|ev| {
            let rel = (ev.t - self.base_t).max(0.0);
            Duration::try_from_secs_f64(rel)
                .ok()
                .and_then(|d| self.started_at.checked_add(d))
        });
        match (ev_due, self.deadline) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        }
    }

    pub(super) fn cancel_on_shutdown(mut self) {
        if let Some(drag) = self.active_drag_out.take() {
            drag.finish_without_drop(None, crate::DragOutcome::Cancelled);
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
}

impl InspectBridge {
    pub(super) fn is_recording_window(&self, key: &str) -> bool {
        self.recordings
            .iter()
            .any(|r| r.recorder.window == key && !r.recorder.is_stopped())
    }

    pub(super) fn dispatch_find(
        &mut self,
        hosts: &mut [Option<Box<dyn AnyHost>>],
        window: Option<String>,
        query: FindQuery,
        reply: ReplyHandle,
    ) {
        let Some((key, host)) =
            resolve_host_mut(hosts, window.as_deref(), self.default_window.as_deref())
        else {
            send_window_not_found(reply, hosts, window.as_deref().or(self.default_window.as_deref()));
            return;
        };
        let frame = host.presented_frame();
        let payload = eval_find(host.app.rt(), &query, &key, frame);
        reply.send_ok(payload);
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn dispatch_window_resize(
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
        let Some((key, host)) =
            resolve_host_mut(hosts, window.as_deref(), self.default_window.as_deref())
        else {
            send_window_not_found(reply, hosts, window.as_deref().or(self.default_window.as_deref()));
            return;
        };
        let before_frame = host.presented_frame();
        if let Some(w) = &host.win {
            let _ = crate::window::chrome::request_inner_size(&w.window, (width, height));
            let scale = host.app.rt().window_scale();
            host.app.rt_mut().set_viewport((width, height), scale);
            w.request_redraw();
        } else {
            let scale = host.app.rt().window_scale();
            host.app.rt_mut().set_viewport((width, height), scale);
        }
        if await_frame && (host.shown_win().is_some() || host.can_offscreen_render()) {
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
                PendingKind::WindowResize { width, height },
                reply,
            );
        } else {
            reply.send_ok(json!({
                "frame": before_frame,
                "window": key,
                "width": width,
                "height": height,
                "presented": false,
            }));
        }
    }

    pub(super) fn dispatch_window_appearance(
        &mut self,
        hosts: &mut [Option<Box<dyn AnyHost>>],
        window: Option<String>,
        patch: AppearancePatch,
        await_frame: bool,
        timeout: Duration,
        now: Instant,
        reply: ReplyHandle,
    ) {
        let Some((key, host)) =
            resolve_host_mut(hosts, window.as_deref(), self.default_window.as_deref())
        else {
            send_window_not_found(reply, hosts, window.as_deref().or(self.default_window.as_deref()));
            return;
        };
        let before_frame = host.presented_frame();
        if let Some(scheme) = patch.scheme {
            let cs = scheme.to_color_scheme();
            host.app.rt_mut().host.set_theme_override(match cs {
                crate::ColorScheme::System => None,
                other => Some(other),
            });
            host.set_color_scheme(cs);
            match cs {
                crate::ColorScheme::Dark => host.app.rt_mut().set_system_dark(true),
                crate::ColorScheme::Light => host.app.rt_mut().set_system_dark(false),
                crate::ColorScheme::System => {}
            }
        }
        patch.prefer.apply_to(host.app.rt_mut());
        if let Some(scale) = patch.text_scale {
            let _changed = host.app.rt_mut().set_system_text_scale(scale);
        }
        if let Some(w) = &host.win {
            w.request_redraw();
        }
        if await_frame && (host.shown_win().is_some() || host.can_offscreen_render()) {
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
                PendingKind::WindowAppearance,
                reply,
            );
        } else {
            reply.send_ok(json!({
                "frame": before_frame,
                "window": key,
                "dark": host.app.rt().env.system_dark,
                "presented": false,
            }));
        }
    }

    pub(super) fn dispatch_window_foreground(
        &mut self,
        hosts: &mut [Option<Box<dyn AnyHost>>],
        event_loop: &ActiveEventLoop,
        window: Option<String>,
        confirm: bool,
        reply: ReplyHandle,
    ) {
        let Some((key, host)) =
            resolve_host_mut(hosts, window.as_deref(), self.default_window.as_deref())
        else {
            send_window_not_found(reply, hosts, window.as_deref().or(self.default_window.as_deref()));
            return;
        };
        if (host.inspect.background_lock || self.background_locked) && !confirm {
            reply.send_err(
                ERR_GUARD_REQUIRED,
                "window.foreground requires {\"confirm\": true} to release background activation lock",
                Some(json!({ "window": key, "backgroundLocked": true })),
            );
            return;
        }
        #[cfg(target_os = "macos")]
        let released_background_lock = self.background_locked || host.inspect.background_lock;
        self.background_locked = false;
        host.inspect.background_lock = false;
        #[cfg(target_os = "macos")]
        if released_background_lock {
            crate::platform::macos::set_dock_icon(true);
        }
        if let Some(w) = &mut host.win {
            w.show(true);
        }
        host.focus(event_loop);
        reply.send_ok(json!({
            "window": key,
            "frame": host.presented_frame(),
            "foreground": true,
            "backgroundLocked": false,
        }));
    }

    pub(super) fn dispatch_record_start(
        &mut self,
        hosts: &mut [Option<Box<dyn AnyHost>>],
        window: Option<String>,
        config: RecordConfig,
        now: Instant,
        reply: ReplyHandle,
    ) {
        let Some((key, host)) =
            resolve_host_mut(hosts, window.as_deref(), self.default_window.as_deref())
        else {
            send_window_not_found(reply, hosts, window.as_deref().or(self.default_window.as_deref()));
            return;
        };
        self.recordings.retain(|r| !r.recorder.is_stopped());
        if self.recordings.iter().any(|r| r.recorder.window == key) {
            reply.send_err(
                ERR_RECORDING,
                format!("recording is already active for window {key:?}"),
                Some(json!({ "window": key })),
            );
            return;
        }
        if self.recordings.len() >= MAX_ACTIVE_RECORDINGS {
            reply.send_err(
                ERR_RECORDING,
                format!("maximum of {MAX_ACTIVE_RECORDINGS} concurrent recordings reached"),
                Some(json!({ "window": key })),
            );
            return;
        }
        let Some(size) = host.inspect_pixel_size() else {
            reply.send_err(
                ERR_WINDOW,
                format!("window {key:?} has no renderable pixel dimensions"),
                Some(json!({ "window": key })),
            );
            return;
        };
        if host.shown_win().is_none() && !host.can_offscreen_render() {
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

    pub(super) fn dispatch_record_stop(
        &mut self,
        hosts: &mut [Option<Box<dyn AnyHost>>],
        window: Option<String>,
        reply: ReplyHandle,
    ) {
        let target_key = match resolve_host_mut(hosts, window.as_deref(), self.default_window.as_deref()) {
            Some((key, _)) => key,
            None => match window.or_else(|| self.default_window.clone()) {
                Some(key) => key,
                None => {
                    reply.send_err(ERR_RECORDING, "no active recording found", None);
                    return;
                }
            },
        };
        let Some(pos) = self.recordings.iter().position(|r| r.recorder.window == target_key) else {
            reply.send_err(
                ERR_RECORDING,
                format!("no active recording for window {target_key:?}"),
                Some(json!({ "window": target_key })),
            );
            return;
        };
        let rec = self.recordings.remove(pos);
        rec.recorder.stop_async(reply);
    }

    pub(super) fn dispatch_quit(
        &mut self,
        hosts: &mut [Option<Box<dyn AnyHost>>],
        event_loop: &ActiveEventLoop,
        confirm: bool,
        reply: ReplyHandle,
    ) {
        if !confirm {
            reply.send_err(
                ERR_GUARD_REQUIRED,
                "quit requires {\"confirm\": true} to terminate the application",
                None,
            );
            return;
        }
        reply.send_ok(json!({ "quitting": true }));
        for slot in hosts.iter_mut().flatten() {
            if let Some(host) = slot.as_inspect_host()
                && !host.life.finished()
            {
                host.quit_from(event_loop, crate::quit::After::Exit);
                return;
            }
        }
        if crate::quit::request_programmatic_quit(crate::quit::After::Exit) {
            event_loop.exit();
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn start_paced_input(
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
        let batch = PacedBatch {
            events,
            next_idx: 0,
            base_t,
            started_at: now,
            deadline: now.checked_add(timeout),
            timeout_secs: timeout.as_secs_f64(),
            cur_window: initial_key,
            dispatched: 0,
            await_frame,
            active_drag_out: None,
            prior_app_drag: crate::app_drag::global_id(),
            reply: Some(reply),
        };
        self.paced_batches.push(batch);
        self.poll_paced_batches(hosts, now);
    }

    pub(super) fn poll_paced_batches(
        &mut self,
        hosts: &mut [Option<Box<dyn AnyHost>>],
        now: Instant,
    ) {
        if self.paced_batches.is_empty() {
            return;
        }
        let batches = std::mem::take(&mut self.paced_batches);
        for mut batch in batches {
            let elapsed = now.saturating_duration_since(batch.started_at).as_secs_f64();
            let mut touched: Vec<usize> = Vec::new();
            let mut failed: Option<(i64, String)> = None;

            while batch.next_idx < batch.events.len() {
                let rel = (batch.events[batch.next_idx].t - batch.base_t).max(0.0);
                if rel > elapsed {
                    break;
                }
                let idx = batch.next_idx;
                let ev = batch.events[idx].clone();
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
                            let dirty = leave_window_on_inspect_switch(
                                host_mut_at(hosts, cur_idx).app.rt_mut(),
                                &old_key,
                                &mut batch.active_drag_out,
                            );
                            if dirty && !touched.contains(&cur_idx) {
                                touched.push(cur_idx);
                            }
                        }
                        batch.cur_window = host_ref_at(hosts, next_idx).native_handle.key().to_owned();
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
                if host_ref_at(hosts, cur_idx).options.is_inspect_input_denied() {
                    failed = Some((
                        ERR_INPUT_DENIED,
                        format!("window {:?} denies synthetic inspector input", batch.cur_window),
                    ));
                    break;
                }
                if let Err(msg) = host_mut_at(hosts, cur_idx).dispatch_inspect_event(
                    idx,
                    &ev,
                    &mut batch.active_drag_out,
                ) {
                    if !touched.contains(&cur_idx) {
                        touched.push(cur_idx);
                    }
                    failed = Some((ERR_INPUT, msg));
                    break;
                }
                if !touched.contains(&cur_idx) {
                    touched.push(cur_idx);
                }
                batch.dispatched += 1;
            }

            if !touched.is_empty() {
                request_inspect_redraws(hosts, &touched, None, false);
            }

            if let Some((code, msg)) = failed {
                finish_paced_drag(hosts, &mut batch.active_drag_out);
                cancel_batch_app_drag(batch.prior_app_drag);
                if let Some(reply) = batch.reply.take() {
                    reply.send_err(code, msg, Some(json!({ "window": batch.cur_window })));
                }
                continue;
            }

            if batch.next_idx >= batch.events.len() {
                finish_paced_drag(hosts, &mut batch.active_drag_out);
                let Some(reply) = batch.reply.take() else { continue };
                let Some(final_idx) = find_host_index_by_key(hosts, &batch.cur_window) else {
                    reply.send_ok(json!({
                        "frame": 0,
                        "window": batch.cur_window,
                        "dispatched": batch.dispatched,
                        "paced": true,
                        "presented": false,
                    }));
                    continue;
                };
                request_inspect_redraws(hosts, &touched, Some(final_idx), false);
                let final_h = host_ref_at(hosts, final_idx);
                let final_frame = final_h.presented_frame();
                if batch.await_frame && (final_h.shown_win().is_some() || final_h.can_offscreen_render()) {
                    let remaining = batch
                        .deadline
                        .map(|d| d.saturating_duration_since(now))
                        .unwrap_or_else(|| Duration::from_secs_f64(batch.timeout_secs));
                    let fallback = self.fallback_instant_for(final_h, now);
                    self.push_wait_with_fallback(
                        batch.cur_window,
                        WaitCondition {
                            frame: Some(final_frame.saturating_add(1)),
                            ..Default::default()
                        },
                        now,
                        remaining,
                        fallback,
                        PendingKind::InputAck {
                            dispatched: batch.dispatched,
                        },
                        reply,
                    );
                } else {
                    reply.send_ok(json!({
                        "frame": final_frame,
                        "window": batch.cur_window,
                        "dispatched": batch.dispatched,
                        "paced": true,
                        "presented": false,
                    }));
                }
                continue;
            }

            if batch.deadline.is_some_and(|due| now >= due) {
                finish_paced_drag(hosts, &mut batch.active_drag_out);
                cancel_batch_app_drag(batch.prior_app_drag);
                if let Some(reply) = batch.reply.take() {
                    reply.send_err(
                        ERR_TIMEOUT,
                        format!(
                            "paced input timed out after {:.3}s on window {:?}",
                            batch.timeout_secs, batch.cur_window
                        ),
                        Some(json!({ "window": batch.cur_window, "dispatched": batch.dispatched })),
                    );
                }
                continue;
            }

            self.paced_batches.push(batch);
        }
    }

    pub(super) fn poll_recordings(
        &mut self,
        hosts: &mut [Option<Box<dyn AnyHost>>],
        now: Instant,
    ) {
        if self.recordings.is_empty() {
            return;
        }
        for rec in &mut self.recordings {
            if rec.recorder.is_stopped() || now < rec.next_tick {
                continue;
            }
            rec.next_tick = now
                .checked_add(rec.recorder.frame_interval)
                .unwrap_or(now);

            let Some(host) = find_host_by_key_mut(hosts, &rec.recorder.window) else {
                rec.recorder.stop_detached();
                continue;
            };
            if !host.can_offscreen_render() && host.win.is_none() {
                rec.capture_in_flight.store(false, Ordering::Release);
                rec.recorder.repeat_last_frame();
                continue;
            }
            if rec.capture_in_flight.swap(true, Ordering::AcqRel) {
                rec.recorder.repeat_last_frame();
                continue;
            }
            let Some(sink) = rec.recorder.frame_sender() else {
                rec.capture_in_flight.store(false, Ordering::Release);
                continue;
            };
            let in_flight = Arc::clone(&rec.capture_in_flight);
            host.app.rt_mut().host.frame_captures.enqueue_raw(
                None,
                CaptureKind::Srgb8,
                Box::new(move |_states, result, _tx| {
                    in_flight.store(false, Ordering::Release);
                    if let Ok(CapturedData::Srgb8(pixels)) = result {
                        sink.push(pixels);
                    }
                }),
            );
            if host.is_occluded_for_inspect() && host.can_offscreen_render() {
                if !render_inspect_offscreen_frame(host, &mut self.offscreen, now) {
                    rec.capture_in_flight.store(false, Ordering::Release);
                    rec.recorder.repeat_last_frame();
                }
            } else if let Some(w) = &host.win {
                w.request_redraw();
                arm_snap_fallback_in(&mut self.snap_fallbacks, &rec.recorder.window, now);
            } else {
                rec.capture_in_flight.store(false, Ordering::Release);
                rec.recorder.repeat_last_frame();
            }
        }
    }

    pub(super) fn poll_offscreen_fallbacks(
        &mut self,
        hosts: &mut [Option<Box<dyn AnyHost>>],
        now: Instant,
    ) {
        let live_keys = available_host_keys(hosts);
        self.offscreen.retain_keys(&live_keys);

        if self.snap_fallbacks.is_empty() {
            return;
        }
        let pending = std::mem::take(&mut self.snap_fallbacks);
        for (key, due) in pending {
            let Some(host) = find_host_by_key_mut(hosts, &key) else {
                continue;
            };
            if !host.app.rt().has_pending_frame_captures() {
                continue;
            }
            if now >= due && host.can_offscreen_render() {
                let _rendered = render_inspect_offscreen_frame(host, &mut self.offscreen, now);
            } else {
                self.snap_fallbacks.push((key, due));
            }
        }
    }

    pub(super) fn arm_snap_fallback(&mut self, key: &str, now: Instant) {
        arm_snap_fallback_in(&mut self.snap_fallbacks, key, now);
    }

    pub(super) fn fallback_instant_for(&self, host: &Host, now: Instant) -> Option<Instant> {
        if !host.can_offscreen_render() {
            return None;
        }
        if host.is_occluded_for_inspect() {
            Some(now)
        } else {
            now.checked_add(OFFSCREEN_FALLBACK_DELAY)
        }
    }
}

fn arm_snap_fallback_in(
    fallbacks: &mut Vec<(String, Instant)>,
    key: &str,
    now: Instant,
) {
    let due = now
        .checked_add(OFFSCREEN_FALLBACK_DELAY)
        .unwrap_or(now);
    if let Some((_, existing)) = fallbacks.iter_mut().find(|(k, _)| k == key) {
        if due < *existing {
            *existing = due;
        }
    } else {
        fallbacks.push((key.to_owned(), due));
    }
}

fn finish_paced_drag(
    hosts: &mut [Option<Box<dyn AnyHost>>],
    active: &mut Option<SyntheticDragOut>,
) {
    if let Some(drag) = active.take() {
        if let Some(h_idx) = drag
            .hovered_window()
            .and_then(|k| find_host_index_by_key(hosts, k))
        {
            drag.finish_without_drop(
                Some(host_mut_at(hosts, h_idx).app.rt_mut()),
                crate::DragOutcome::Cancelled,
            );
        } else {
            drag.finish_without_drop(None, crate::DragOutcome::Cancelled);
        }
    }
}