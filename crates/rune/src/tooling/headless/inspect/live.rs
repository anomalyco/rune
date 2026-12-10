//! Additive live inspector operations for headless `--inspect-socket` hosts: `find`,
//! `window.resize`, `window.appearance`, `window.foreground`, `record.start` / `record.stop`,
//! `quit`, and `deny_input` enforcement.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde_json::json;

use crate::frame::capture::{CaptureKind, CapturedData};
use crate::time::Instant;
use crate::tooling::inspect_socket::protocol::{
    ERR_GUARD_REQUIRED, ERR_RECORDING, ERR_WINDOW, WaitCondition,
};
use crate::tooling::inspect_socket::query::{AppearancePatch, FindQuery, eval_find};
use crate::tooling::inspect_socket::recording::{
    LiveRecorder, MAX_ACTIVE_RECORDINGS, RecordConfig,
};
use crate::tooling::inspect_socket::transport::ReplyHandle;
use crate::tooling::{Ev, Kind};

use super::super::windows::WindowPool;
use super::dispatch::{HeadlessInspectBridge, PendingKind, find_window_index, resolve_window};

pub(super) struct HeadlessRecording {
    pub(super) recorder: LiveRecorder,
    pub(super) next_tick: Instant,
    pub(super) capture_in_flight: Arc<AtomicBool>,
}

/// Checks whether any event in `events` targets a window with `inspect_deny_input(true)`.
pub(super) fn check_headless_batch_input_denied(
    pool: &WindowPool,
    initial_idx: usize,
    events: &[Ev],
) -> Option<String> {
    let mut cur_idx = initial_idx;
    for ev in events {
        match &ev.kind {
            Kind::Mark(_) | Kind::AwaitKey { .. } => continue,
            Kind::SelectWindow(target) => {
                if let Some(next_idx) = find_window_index(pool, target) {
                    cur_idx = next_idx;
                }
                continue;
            }
            _ => {
                let win = &pool.windows[cur_idx];
                if win.app_options.is_inspect_input_denied() {
                    return Some(win.key.clone());
                }
            }
        }
    }
    None
}

impl HeadlessInspectBridge {
    pub(super) fn is_recording_window(&self, key: &str) -> bool {
        self.recordings
            .iter()
            .any(|r| r.recorder.window == key && !r.recorder.is_stopped())
    }

    pub(super) fn dispatch_find(
        &mut self,
        pool: &WindowPool,
        window: Option<String>,
        query: FindQuery,
        reply: ReplyHandle,
    ) {
        let Some((idx, key, reply)) =
            resolve_window(pool, window.as_deref(), self.default_window.as_deref(), reply)
        else {
            return;
        };
        let win = &pool.windows[idx];
        let payload = eval_find(win.app.rt(), &query, &key, win.inspect.presented_frame);
        reply.send_ok(payload);
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn dispatch_window_resize(
        &mut self,
        pool: &mut WindowPool,
        window: Option<String>,
        width: f32,
        height: f32,
        scale: f32,
        await_frame: bool,
        timeout: Duration,
        now: Instant,
        reply: ReplyHandle,
    ) {
        let Some((idx, key, reply)) =
            resolve_window(pool, window.as_deref(), self.default_window.as_deref(), reply)
        else {
            return;
        };
        let win = &mut pool.windows[idx];
        let before_frame = win.inspect.presented_frame;
        win.size = (width, height);
        win.app.rt_mut().set_viewport((width, height), scale);
        win.inspect.redraw = true;
        if await_frame && win.visible() {
            self.push_wait(
                key,
                WaitCondition {
                    frame: Some(before_frame.saturating_add(1)),
                    ..Default::default()
                },
                now,
                timeout,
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

    #[allow(clippy::too_many_arguments)]
    pub(super) fn dispatch_window_appearance(
        &mut self,
        pool: &mut WindowPool,
        window: Option<String>,
        patch: AppearancePatch,
        await_frame: bool,
        timeout: Duration,
        now: Instant,
        reply: ReplyHandle,
    ) {
        let Some((idx, key, reply)) =
            resolve_window(pool, window.as_deref(), self.default_window.as_deref(), reply)
        else {
            return;
        };
        let win = &mut pool.windows[idx];
        let before_frame = win.inspect.presented_frame;
        if let Some(scheme) = patch.scheme {
            let cs = scheme.to_color_scheme();
            win.app.rt_mut().host.set_theme_override(match cs {
                crate::ColorScheme::System => None,
                other => Some(other),
            });
            let _dirty = win.app.rt_mut().set_color_scheme(cs);
            match cs {
                crate::ColorScheme::Dark => win.app.rt_mut().set_system_dark(true),
                crate::ColorScheme::Light => win.app.rt_mut().set_system_dark(false),
                crate::ColorScheme::System => {}
            }
        }
        patch.prefer.apply_to(win.app.rt_mut());
        if let Some(ts) = patch.text_scale {
            let _changed = win.app.rt_mut().set_system_text_scale(ts);
        }
        win.inspect.redraw = true;
        if await_frame && win.visible() {
            self.push_wait(
                key,
                WaitCondition {
                    frame: Some(before_frame.saturating_add(1)),
                    ..Default::default()
                },
                now,
                timeout,
                PendingKind::WindowAppearance,
                reply,
            );
        } else {
            reply.send_ok(json!({
                "frame": before_frame,
                "window": key,
                "dark": win.app.rt().env.system_dark,
                "presented": false,
            }));
        }
    }

    pub(super) fn dispatch_window_foreground(
        &self,
        pool: &WindowPool,
        window: Option<String>,
        reply: ReplyHandle,
    ) {
        let Some((idx, key, reply)) =
            resolve_window(pool, window.as_deref(), self.default_window.as_deref(), reply)
        else {
            return;
        };
        let frame = pool.windows[idx].inspect.presented_frame;
        reply.send_ok(json!({
            "window": key,
            "frame": frame,
            "foreground": false,
            "headless": true,
        }));
    }

    pub(super) fn dispatch_record_start(
        &mut self,
        pool: &WindowPool,
        window: Option<String>,
        config: RecordConfig,
        scale: f32,
        now: Instant,
        reply: ReplyHandle,
    ) {
        let Some((idx, key, reply)) =
            resolve_window(pool, window.as_deref(), self.default_window.as_deref(), reply)
        else {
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
        let win = &pool.windows[idx];
        if !win.visible() {
            reply.send_err(
                ERR_WINDOW,
                format!("window {key:?} is not currently shown"),
                Some(json!({ "window": key, "frame": win.inspect.presented_frame })),
            );
            return;
        }
        let w = (win.size.0 * scale.max(1.0)).round().max(1.0) as u32;
        let h = (win.size.1 * scale.max(1.0)).round().max(1.0) as u32;
        if let Some(recorder) = LiveRecorder::start(key, (w, h), config, reply) {
            self.recordings.push(HeadlessRecording {
                recorder,
                next_tick: now,
                capture_in_flight: Arc::new(AtomicBool::new(false)),
            });
        }
    }

    pub(super) fn dispatch_record_stop(
        &mut self,
        pool: &WindowPool,
        window: Option<String>,
        reply: ReplyHandle,
    ) {
        let target_key = window
            .or_else(|| self.default_window.clone())
            .or_else(|| pool.windows.iter().find(|w| !w.finished()).map(|w| w.key.clone()));
        let Some(target_key) = target_key else {
            reply.send_err(ERR_RECORDING, "no active recording found", None);
            return;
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
        pool: &mut WindowPool,
        confirm: bool,
        now_t: f64,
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
        if pool.handle_quit_request(crate::QuitReason::User, now_t) && !pool.quitting() {
            pool.begin_quit(crate::QuitReason::User, now_t);
        }
    }

    pub(super) fn poll_recordings(&mut self, pool: &mut WindowPool, now: Instant) {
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
            let Some(idx) = find_window_index(pool, &rec.recorder.window) else {
                rec.recorder.stop_detached();
                continue;
            };
            if !pool.windows[idx].visible() {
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
            pool.windows[idx].app.rt_mut().host.frame_captures.enqueue_raw(
                None,
                CaptureKind::Srgb8,
                Box::new(move |_states, result, _tx| {
                    in_flight.store(false, Ordering::Release);
                    if let Ok(CapturedData::Srgb8(pixels)) = result {
                        sink.push(pixels);
                    }
                }),
            );
            pool.windows[idx].inspect.redraw = true;
        }
    }
}