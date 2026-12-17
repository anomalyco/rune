//! Additive live inspector operations for headless `--inspect-socket` hosts: `find`,
//! `window.resize`, `window.appearance`, `window.foreground`, `record.start` / `record.stop`,
//! `quit`, and `deny_input` enforcement.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use rune_json::json;

use crate::frame::capture::{CaptureKind, CapturedData};
use crate::runtime::RuntimeCore;
use crate::time::Instant;
use crate::tooling::inspect_socket::protocol::{
    ERR_GUARD_REQUIRED, ERR_RECORDING, ERR_WINDOW, WaitCondition,
};
use crate::tooling::inspect_socket::query::{AppearancePatch, FindQuery, eval_find};
use crate::tooling::inspect_socket::recording::{
    LiveRecorder, MAX_ACTIVE_RECORDINGS, RecordConfig,
};
use crate::tooling::inspect_socket::transport::ReplyHandle;
use crate::tooling::{Ev, Kind, PreferPrefsExt};

use super::super::windows::WindowPool;
use super::dispatch::{HeadlessInspectBridge, PendingKind, find_window_index, resolve_window};

impl WaitCondition {
    #[doc(hidden)] pub fn next_frame(before_frame: u64) -> Self {
        Self { frame: Some(before_frame.saturating_add(1)), ..Default::default() }
    }
}

impl AppearancePatch {
    /// Applies `scheme`, `prefer`, and `text_scale` onto a host or headless window runtime,
    /// running `set_scheme` between `set_theme_override` and explicit `Dark`/`Light`
    /// `set_system_dark` so native hosts sync OS dark state on `ColorScheme::System` first.
    #[doc(hidden)] pub fn apply_appearance_patch_to_runtime<H>(
        &self,
        target: &mut H,
        rt_mut: impl Fn(&mut H) -> &mut RuntimeCore,
        set_scheme: impl FnOnce(&mut H, crate::ColorScheme),
    ) {
        if let Some(scheme) = self.scheme {
            let cs = scheme.to_color_scheme();
            rt_mut(target).host.set_theme_override(match cs {
                crate::ColorScheme::System => None,
                other => Some(other),
            });
            set_scheme(target, cs);
            match cs {
                crate::ColorScheme::Dark => rt_mut(target).set_system_dark(true),
                crate::ColorScheme::Light => rt_mut(target).set_system_dark(false),
                crate::ColorScheme::System => {}
            }
        }
        self.prefer.apply_to(rt_mut(target));
        if let Some(ts) = self.text_scale {
            let _changed = rt_mut(target).set_system_text_scale(ts);
        }
    }
}

impl ReplyHandle {
    #[doc(hidden)] pub fn window_resize_immediate_json(
        frame: u64, window: &str, width: f32, height: f32,
    ) -> rune_json::Value {
        json!({ "frame": frame, "window": window, "width": width, "height": height, "presented": false })
    }

    #[doc(hidden)] pub fn send_window_resize_immediate(self, frame: u64, window: &str, width: f32, height: f32) {
        self.send_ok(Self::window_resize_immediate_json(frame, window, width, height));
    }

    #[doc(hidden)] pub fn send_window_appearance_immediate(self, frame: u64, window: &str, dark: bool) {
        self.send_ok(json!({ "frame": frame, "window": window, "dark": dark, "presented": false }));
    }

    #[doc(hidden)] pub fn confirm_quit(self, confirm: bool) -> bool {
        if !confirm {
            self.send_err(
                ERR_GUARD_REQUIRED,
                "quit requires {\"confirm\": true} to terminate the application",
                None,
            );
            return false;
        }
        self.send_ok(json!({ "quitting": true }));
        true
    }

    #[doc(hidden)] pub fn check_record_slot(self, already_active: bool, active_count: usize, key: &str) -> Option<Self> {
        if already_active {
            self.send_err(
                ERR_RECORDING,
                format!("recording is already active for window {key:?}"),
                Some(json!({ "window": key })),
            );
            return None;
        }
        if active_count >= MAX_ACTIVE_RECORDINGS {
            self.send_err(
                ERR_RECORDING,
                format!("maximum of {MAX_ACTIVE_RECORDINGS} concurrent recordings reached"),
                Some(json!({ "window": key })),
            );
            return None;
        }
        Some(self)
    }
}

impl LiveRecorder {
    #[doc(hidden)] pub fn enqueue_srgb_capture(
        &mut self,
        rt: &mut RuntimeCore,
        capture_in_flight: &Arc<AtomicBool>,
    ) -> bool {
        if capture_in_flight.swap(true, Ordering::AcqRel) {
            self.repeat_last_frame();
            return false;
        }
        let Some(sink) = self.frame_sender() else {
            capture_in_flight.store(false, Ordering::Release);
            return false;
        };
        let in_flight = Arc::clone(capture_in_flight);
        rt.host.frame_captures.enqueue_raw(
            None,
            CaptureKind::Srgb8,
            Box::new(move |_states, result, _tx| {
                in_flight.store(false, Ordering::Release);
                if let Ok(CapturedData::Srgb8(pixels)) = result {
                    sink.push(pixels);
                }
            }),
        );
        true
    }

    #[doc(hidden)] pub fn stop_by_key<T>(
        recordings: &mut Vec<T>,
        target_key: Option<String>,
        rec_of: impl Fn(&T) -> &Self,
        into_rec: impl FnOnce(T) -> Self,
        reply: ReplyHandle,
    ) {
        let Some(target_key) = target_key else {
            reply.send_err(ERR_RECORDING, "no active recording found", None);
            return;
        };
        let Some(pos) = recordings.iter().position(|r| rec_of(r).window == target_key) else {
            reply.send_err(
                ERR_RECORDING,
                format!("no active recording for window {target_key:?}"),
                Some(json!({ "window": target_key })),
            );
            return;
        };
        into_rec(recordings.remove(pos)).stop_async(reply);
    }
}

#[doc(hidden)] pub struct HeadlessRecording {
    #[doc(hidden)] pub recorder: LiveRecorder,
    #[doc(hidden)] pub next_tick: Instant,
    #[doc(hidden)] pub capture_in_flight: Arc<AtomicBool>,
}

/// Resolves the window index probed for pop-up menu, file dialog, or user-presence events,
/// matching `WindowPool::probe_order` and falling back to `cur_idx` when none is pending.
#[doc(hidden)] pub fn resolve_probed_window_index(
    pool: &WindowPool,
    cur_idx: usize,
    predicate: impl Fn(&RuntimeCore) -> bool,
) -> usize {
    pool.probe_order()
        .into_iter()
        .find(|&i| predicate(pool.windows[i].app.rt()))
        .unwrap_or(cur_idx)
}

/// Checks whether dispatching `kind` with current window `cur_idx` would target or probe a window
/// configured with `inspect_deny_input(true)`.
#[doc(hidden)] pub fn check_headless_event_input_denied(
    pool: &WindowPool,
    cur_idx: usize,
    kind: &Kind,
) -> Option<String> {
    let denied_at = |idx: usize| {
        let win = &pool.windows[idx];
        win.app_options.is_inspect_input_denied().then(|| win.key.clone())
    };
    match kind {
        Kind::Mark(_) | Kind::AwaitKey { .. } | Kind::SelectWindow(_) => None,
        Kind::PopupMenu(_) => {
            denied_at(resolve_probed_window_index(pool, cur_idx, |rt| rt.popup_menu().is_some()))
        }
        Kind::FileDialog(_) | Kind::FileDialogFiles(_) | Kind::FileDialogChoice(_) => {
            denied_at(resolve_probed_window_index(pool, cur_idx, |rt| rt.file_dialog().is_some()))
        }
        Kind::UserPresence(_) => {
            denied_at(resolve_probed_window_index(pool, cur_idx, |rt| rt.user_presence().is_some()))
        }
        Kind::Reopen
        | Kind::Power(_)
        | Kind::ClipboardChange
        | Kind::QuitRequest(_)
        | Kind::Prefer(_)
        | Kind::TextScale(_) => denied_at(cur_idx).or_else(|| {
            pool.windows
                .iter()
                .find(|w| !w.finished() && w.app_options.is_inspect_input_denied())
                .map(|w| w.key.clone())
        }),
        Kind::Shortcut(_) | Kind::Menu(_) => denied_at(cur_idx).or_else(|| {
            pool.probe_order()
                .into_iter()
                .map(|i| &pool.windows[i])
                .find(|w| !w.finished() && w.app_options.is_inspect_input_denied())
                .map(|w| w.key.clone())
        }),
        _ => denied_at(cur_idx),
    }
}

/// Computes physical recording dimensions matching `WindowSurface` (`clamped_dims_px`),
/// defaulting non-finite or non-positive scales to `1.0` without clamping fractional scales up.
#[doc(hidden)] pub fn record_dims_px(size: (f32, f32), scale: f32, max_dim: u32) -> (u32, u32) {
    let s = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    super::super::capture::clamped_dims_px(size, s, max_dim)
}

/// Checks whether any event in `events` targets a window with `inspect_deny_input(true)`.
#[doc(hidden)] pub fn check_headless_batch_input_denied(
    pool: &WindowPool,
    initial_idx: usize,
    events: &[Ev],
) -> Option<String> {
    let mut cur_idx = initial_idx;
    for ev in events {
        if let Kind::SelectWindow(target) = &ev.kind {
            if let Some(next_idx) = find_window_index(pool, target) {
                cur_idx = next_idx;
            }
            continue;
        }
        if let Some(denied) = check_headless_event_input_denied(pool, cur_idx, &ev.kind) {
            return Some(denied);
        }
    }
    None
}

impl HeadlessInspectBridge {
    #[doc(hidden)] pub fn is_recording_window(&self, key: &str) -> bool {
        self.recordings.iter().any(|r| r.recorder.window == key && !r.recorder.is_stopped())
    }

    #[doc(hidden)] pub fn dispatch_find(
        &mut self, pool: &WindowPool, window: Option<String>, query: FindQuery, reply: ReplyHandle,
    ) {
        let Some((idx, key, reply)) =
            resolve_window(pool, window.as_deref(), self.default_window.as_deref(), reply)
        else {
            return;
        };
        let win = &pool.windows[idx];
        reply.send_ok(eval_find(win.app.rt(), &query, &key, win.inspect.presented_frame));
    }

    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn dispatch_window_resize(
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
        win.resize_from = (width, height);
        win.app.rt_mut().set_viewport((width, height), scale);
        win.inspect.redraw = true;
        if await_frame && win.visible() {
            self.push_wait(
                key,
                WaitCondition::next_frame(before_frame),
                now,
                timeout,
                PendingKind::WindowResize { width, height },
                reply,
            );
        } else {
            reply.send_window_resize_immediate(before_frame, &key, width, height);
        }
    }

    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn dispatch_window_appearance(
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
        patch.apply_appearance_patch_to_runtime(
            win,
            |w| w.app.rt_mut(),
            |w, cs| {
                let _dirty = w.app.rt_mut().set_color_scheme(cs);
            },
        );
        win.inspect.redraw = true;
        if await_frame && win.visible() {
            self.push_wait(
                key,
                WaitCondition::next_frame(before_frame),
                now,
                timeout,
                PendingKind::WindowAppearance,
                reply,
            );
        } else {
            reply.send_window_appearance_immediate(before_frame, &key, win.app.rt().env.system_dark);
        }
    }

    #[doc(hidden)] pub fn dispatch_window_foreground(
        &self, pool: &WindowPool, window: Option<String>, reply: ReplyHandle,
    ) {
        let Some((idx, key, reply)) =
            resolve_window(pool, window.as_deref(), self.default_window.as_deref(), reply)
        else {
            return;
        };
        reply.send_ok(json!({
            "window": key,
            "frame": pool.windows[idx].inspect.presented_frame,
            "foreground": false,
            "headless": true,
        }));
    }

    #[doc(hidden)] pub fn dispatch_record_start(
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
        let already = self.recordings.iter().any(|r| r.recorder.window == key);
        let Some(reply) = reply.check_record_slot(already, self.recordings.len(), &key) else { return };
        let win = &pool.windows[idx];
        if !win.visible() {
            reply.send_err(
                ERR_WINDOW,
                format!("window {key:?} is not currently shown"),
                Some(json!({ "window": key, "frame": win.inspect.presented_frame })),
            );
            return;
        }
        let dims = record_dims_px(win.size, scale, self.max_texture_dim);
        if let Some(recorder) = LiveRecorder::start(key, dims, config, reply) {
            self.recordings.push(HeadlessRecording {
                recorder,
                next_tick: now,
                capture_in_flight: Arc::new(AtomicBool::new(false)),
            });
        }
    }

    #[doc(hidden)] pub fn dispatch_record_stop(
        &mut self, pool: &WindowPool, window: Option<String>, reply: ReplyHandle,
    ) {
        let target_key = window
            .or_else(|| self.default_window.clone())
            .or_else(|| pool.windows.iter().find(|w| !w.finished()).map(|w| w.key.clone()));
        LiveRecorder::stop_by_key(&mut self.recordings, target_key, |r| &r.recorder, |r| r.recorder, reply);
    }

    #[doc(hidden)] pub fn dispatch_quit(
        &mut self, pool: &mut WindowPool, confirm: bool, now_t: f64, reply: ReplyHandle,
    ) {
        if reply.confirm_quit(confirm)
            && pool.handle_quit_request(crate::QuitReason::User, now_t)
            && !pool.quitting()
        {
            pool.begin_quit(crate::QuitReason::User, now_t);
        }
    }

    #[doc(hidden)] pub fn poll_recordings(&mut self, pool: &mut WindowPool, now: Instant) {
        for rec in &mut self.recordings {
            if rec.recorder.is_stopped() || now < rec.next_tick {
                continue;
            }
            rec.next_tick = now.checked_add(rec.recorder.frame_interval).unwrap_or(now);
            let Some(idx) = find_window_index(pool, &rec.recorder.window) else {
                rec.recorder.stop_detached();
                continue;
            };
            if !pool.windows[idx].visible() {
                rec.recorder.repeat_last_frame();
                continue;
            }
            if rec.recorder.enqueue_srgb_capture(pool.windows[idx].app.rt_mut(), &rec.capture_in_flight) {
                pool.windows[idx].inspect.redraw = true;
            }
        }
    }
}
