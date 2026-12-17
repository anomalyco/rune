#![forbid(unsafe_code)]

//! Mutating and deferred command handlers (`action`, `capture.save`, `snap`, `input`, `wait`,
//! `clock`, `window.appearance`) for [`MobileInspectBridge`].

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use rune_json::json;

use crate::frame::capture::{CaptureKind, CapturedData};
use crate::rewind::capture::{CaptureOptions, PrivacyPolicy, prepare_runecap_core};
use crate::runtime::RuntimeCore;
use crate::time::Instant;
use crate::tooling::{
    Ev, InspectWindowSet, Kind, SyntheticDragOut, dispatch_inspect_one_event,
    dispatch_inspect_window_batch,
};

use super::super::protocol::{
    ActionMethod, CaptureSaveMethod, ClockMethod, ClockMode, ERR_ACTION_REJECTED, ERR_CAPTURE,
    ERR_CLOCK, ERR_INPUT, ERR_INPUT_DENIED, ERR_OVERLOADED, ERR_SHUTDOWN, ERR_STALE_REVISION,
    ERR_TIMEOUT, ERR_WINDOW, InputMethod, SnapMethod, WaitCondition, WaitMethod,
    WindowAppearanceMethod,
};
use super::super::semantic::{ActionDispatchError, dispatch_semantic_action};
use super::super::transport::{
    CaptureWriteJob, ReplyHandle, SnapWriteJob, try_increment_bounded,
};
use super::super::{HostInspectState, MAX_PENDING_SNAPS};
use super::{MobileInspectBridge, MobileInspectHost, PendingKind};

impl MobileInspectBridge {
    #[doc(hidden)] pub fn dispatch_action<H: MobileInspectHost>(
        &mut self,
        m: ActionMethod,
        host: &mut H,
        now: Instant,
        reply: ReplyHandle,
    ) {
        let ActionMethod { window, revision, target, action, custom_id, await_frame, timeout } = m;
        let key = match self.resolve_window(host, window.as_deref()) {
            Ok(k) => k,
            Err(avail) => {
                Self::send_window_not_found(
                    reply, avail, window.as_deref().or(self.default_window.as_deref()),
                );
                return;
            }
        };
        let before_frame = host.presented_frame(&key);
        if host.input_denied(&key) {
            reply.send_err(
                ERR_INPUT_DENIED,
                format!("window {key:?} denies synthetic inspector actions"),
                Some(json!({ "window": key, "frame": before_frame })),
            );
            return;
        }
        if await_frame && !host.is_shown(&key) {
            reply.send_err(
                ERR_WINDOW,
                format!("window {key:?} is not currently shown"),
                Some(json!({ "window": key, "frame": before_frame })),
            );
            return;
        }
        let state = self.state_for_mut(&key);
        let outcome = host.with_rt_driver(&key, |rt, _driver| {
            dispatch_semantic_action(rt, &state.semantic, revision, &target, action, custom_id.as_deref())
        });
        let Some(outcome) = outcome else {
            reply.send_err(
                ERR_WINDOW,
                format!("window {key:?} runtime is not initialized yet"),
                Some(json!({ "window": key, "frame": before_frame })),
            );
            return;
        };
        match outcome {
            Ok(()) => {
                host.request_redraw();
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
            Err(ActionDispatchError::StaleRevision { requested, current }) => reply.send_err(
                ERR_STALE_REVISION,
                format!("stale tree revision: action requested revision {requested}, current revision is {current}"),
                Some(json!({
                    "window": key, "frame": before_frame,
                    "expectedRevision": requested, "currentRevision": current,
                })),
            ),
            Err(ActionDispatchError::StalePending { current }) => reply.send_err(
                ERR_STALE_REVISION,
                format!("stale tree revision: runtime has uncommitted mutations or queued actions at revision {current}; await next frame and re-query tree"),
                Some(json!({
                    "window": key, "frame": before_frame, "expectedRevision": revision,
                    "currentRevision": current, "pendingChanges": true,
                })),
            ),
            Err(ActionDispatchError::Rejected(reason)) => reply.send_err(
                ERR_ACTION_REJECTED,
                reason,
                Some(json!({
                    "window": key, "frame": before_frame, "revision": revision, "action": action.as_str(),
                })),
            ),
        }
    }

    #[doc(hidden)] pub fn dispatch_capture_save<H: MobileInspectHost>(
        &mut self,
        m: CaptureSaveMethod,
        host: &mut H,
        reply: ReplyHandle,
    ) {
        let CaptureSaveMethod { window, path, max_bytes, allow_keys, build_id } = m;
        let key = match self.resolve_window(host, window.as_deref()) {
            Ok(k) => k,
            Err(avail) => {
                Self::send_window_not_found(
                    reply, avail, window.as_deref().or(self.default_window.as_deref()),
                );
                return;
            }
        };
        let Some(writer) = self.server.snap_writer() else {
            reply.send_err(ERR_SHUTDOWN, "capture writer is not running", None);
            return;
        };
        let frame = host.presented_frame(&key);
        let policy = if allow_keys.is_empty() {
            PrivacyPolicy::Strict
        } else {
            PrivacyPolicy::Allowlist { keys: allow_keys }
        };
        let window_label = (!policy.is_strict()).then(|| key.clone());
        let state = self.state_for_mut(&key);
        let deltas = state.semantic.recent_deltas_for_policy(&policy);
        let opts = CaptureOptions {
            max_bytes,
            privacy: policy,
            build_id,
            window_label,
            extra_unsupported: Vec::new(),
        };
        let prepared = host.with_rt(&key, |rt| {
            let revision = rt.commit_generation();
            let clip = rt.rewind().map(crate::rewind::Rewind::snapshot_clip);
            let capture = prepare_runecap_core(
                rt, clip.as_ref(), None, Some(state.semantic.id_table()), Some(&deltas), None, frame, &opts,
            );
            (revision, capture)
        });
        let Some((revision, capture)) = prepared else {
            reply.send_err(
                ERR_WINDOW,
                format!("window {key:?} runtime is not initialized yet"),
                Some(json!({ "window": key, "frame": frame })),
            );
            return;
        };
        writer.submit_capture(CaptureWriteJob {
            window: key, frame, revision, path, max_bytes, capture: Box::new(capture), reply,
        });
    }

    #[doc(hidden)] pub fn dispatch_snap<H: MobileInspectHost>(
        &mut self,
        m: SnapMethod,
        host: &mut H,
        reply: ReplyHandle,
    ) {
        struct PendingSnapGuard(Arc<AtomicUsize>);
        impl Drop for PendingSnapGuard {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Ordering::AcqRel);
            }
        }

        let SnapMethod { window, path, rect } = m;
        let key = match self.resolve_window(host, window.as_deref()) {
            Ok(k) => k,
            Err(avail) => {
                Self::send_window_not_found(
                    reply, avail, window.as_deref().or(self.default_window.as_deref()),
                );
                return;
            }
        };
        let Some(writer) = self.server.snap_writer() else {
            reply.send_err(ERR_SHUTDOWN, "snapshot writer is not running", None);
            return;
        };
        let before_frame = host.presented_frame(&key);
        if !host.is_shown(&key) {
            reply.send_err(
                ERR_WINDOW,
                format!("window {key:?} is not currently shown"),
                Some(json!({ "window": key, "frame": before_frame })),
            );
            return;
        }
        if !try_increment_bounded(&self.pending_snaps, MAX_PENDING_SNAPS) {
            reply.send_err(
                ERR_OVERLOADED,
                format!("too many pending snapshot captures (limit {MAX_PENDING_SNAPS})"),
                Some(json!({ "window": key, "frame": before_frame })),
            );
            return;
        }
        let snap_guard = PendingSnapGuard(Arc::clone(&self.pending_snaps));
        let counter = host.presented_counter(&key);
        let window_key = key.clone();
        let queued = host.with_rt_driver(&key, |rt, _driver| {
            rt.host.frame_captures.enqueue_raw(
                rect,
                CaptureKind::Srgb8,
                Box::new(move |_states, result, _tx| {
                    let _snap_guard = snap_guard;
                    let frame = counter.as_ref().map_or_else(
                        || before_frame.saturating_add(1),
                        |c| c.load(Ordering::Acquire).min(before_frame.saturating_add(1)),
                    );
                    match result {
                        Ok(CapturedData::Srgb8(pixels)) => {
                            writer.submit(SnapWriteJob { window: window_key, frame, path, pixels, reply });
                        }
                        Ok(CapturedData::LinearF32(_)) => reply.send_err(
                            ERR_CAPTURE,
                            "unexpected linear capture format for sRGB snap",
                            Some(json!({ "frame": frame, "window": window_key })),
                        ),
                        Err(err) => reply.send_err(
                            ERR_CAPTURE,
                            err.to_string(),
                            Some(json!({ "frame": frame, "window": window_key })),
                        ),
                    }
                }),
            );
        });
        if queued.is_some() {
            host.request_redraw();
        }
    }

    #[doc(hidden)] pub fn dispatch_input<H: MobileInspectHost>(
        &mut self,
        m: InputMethod,
        host: &mut H,
        now: Instant,
        reply: ReplyHandle,
    ) {
        let InputMethod { window, events, await_frame, paced: _paced, timeout } = m;
        let initial_key = match self.resolve_window(host, window.as_deref()) {
            Ok(k) => k,
            Err(avail) => {
                Self::send_window_not_found(
                    reply, avail, window.as_deref().or(self.default_window.as_deref()),
                );
                return;
            }
        };
        let before_frame = host.presented_frame(&initial_key);
        let keys: Vec<String> = host.windows().into_iter().map(|w| w.key).collect();
        let Some(initial_idx) = keys.iter().position(|k| k == &initial_key) else {
            Self::send_window_not_found(reply, keys, Some(&initial_key));
            return;
        };
        if let Some(denied_key) = check_mobile_batch_input_denied(host, &keys, initial_idx, &events) {
            reply.send_err(
                ERR_INPUT_DENIED,
                format!("window {denied_key:?} denies synthetic inspector input"),
                Some(json!({ "window": denied_key, "frame": before_frame })),
            );
            return;
        }
        let has_switch = events.iter().any(|e| matches!(e.kind, Kind::SelectWindow(_)));
        if await_frame && !events.is_empty() && !has_switch && !host.is_shown(&initial_key) {
            reply.send_err(
                ERR_WINDOW,
                format!("window {initial_key:?} is not currently shown"),
                Some(json!({ "window": initial_key, "frame": before_frame })),
            );
            return;
        }
        for key in &keys {
            if !self.per_window.iter().any(|(k, _)| k == key) {
                self.per_window.push((key.clone(), HostInspectState::default()));
            }
        }
        let batch_result = {
            let mut set = MobileWindowSet { host, keys: &keys, states: &mut self.per_window };
            dispatch_inspect_window_batch(&mut set, initial_idx, &events)
        };
        match batch_result {
            Ok(out) if out.dispatched == 0 => {
                let final_frame = host.presented_frame(&out.final_key);
                reply.send_ok(json!({
                    "frame": final_frame, "window": out.final_key, "dispatched": 0, "presented": true,
                }));
            }
            Ok(out) => {
                host.request_redraw();
                let final_frame = host.presented_frame(&out.final_key);
                if await_frame && host.is_shown(&out.final_key) {
                    let touched_keys = out
                        .touched
                        .iter()
                        .filter_map(|&idx| keys.get(idx).cloned())
                        .collect();
                    self.push_wait(
                        out.final_key,
                        WaitCondition { frame: Some(final_frame.saturating_add(1)), ..Default::default() },
                        now,
                        timeout,
                        PendingKind::InputAck { dispatched: out.dispatched, touched_keys },
                        reply,
                    );
                } else {
                    reply.send_ok(json!({
                        "frame": final_frame, "window": out.final_key,
                        "dispatched": out.dispatched, "presented": false,
                    }));
                }
            }
            Err((msg, _touched)) => {
                host.request_redraw();
                reply.send_err(
                    ERR_INPUT, msg, Some(json!({ "window": initial_key, "frame": before_frame })),
                );
            }
        }
    }

    #[doc(hidden)] pub fn dispatch_wait<H: MobileInspectHost>(
        &mut self,
        m: WaitMethod,
        host: &mut H,
        now: Instant,
        reply: ReplyHandle,
    ) {
        let WaitMethod { window, condition, timeout } = m;
        if !reply.expects_reply() {
            return;
        }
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
        let Some(matched) = host.with_rt(&key, |rt| condition.matches(rt, frame, idle)) else {
            reply.send_err(
                ERR_WINDOW,
                format!("window {key:?} runtime is not initialized yet"),
                Some(json!({ "window": key, "frame": frame })),
            );
            return;
        };
        if matched {
            reply.send_ok(json!({ "frame": frame, "window": key, "idle": idle, "matched": true }));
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

    #[doc(hidden)] pub fn dispatch_clock<H: MobileInspectHost>(
        &mut self,
        m: ClockMethod,
        host: &mut H,
        now: Instant,
        reply: ReplyHandle,
    ) {
        let ClockMethod { window, mode, advance, await_frame, timeout } = m;
        let key = match self.resolve_window(host, window.as_deref()) {
            Ok(k) => k,
            Err(avail) => {
                Self::send_window_not_found(
                    reply, avail, window.as_deref().or(self.default_window.as_deref()),
                );
                return;
            }
        };
        let before_frame = host.presented_frame(&key);
        let state = self.state_for_mut(&key);
        if let Some(new_mode) = mode {
            state.virtual_clock.set_enabled(new_mode == ClockMode::Virtual);
        }
        let mode_str = state.virtual_clock.mode_str();
        if let Some(dt) = advance {
            if let Err(why) = state.virtual_clock.queue_advance(dt) {
                reply.send_err(ERR_CLOCK, why, Some(json!({ "window": key, "frame": before_frame })));
                return;
            }
            if await_frame && !host.is_shown(&key) {
                reply.send_err(
                    ERR_WINDOW,
                    format!("window {key:?} is not currently shown"),
                    Some(json!({ "window": key, "frame": before_frame })),
                );
                return;
            }
            let step_dt = state.virtual_clock.take_dt().unwrap_or(dt);
            let stepped = host.with_rt_driver(&key, |rt, driver| {
                rt.frame(driver, step_dt);
                (rt.clock, rt.t)
            });
            let Some((clock_t, anim_t)) = stepped else {
                reply.send_err(
                    ERR_WINDOW,
                    format!("window {key:?} runtime is not initialized yet"),
                    Some(json!({ "window": key, "frame": before_frame })),
                );
                return;
            };
            host.request_redraw();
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
                "frame": before_frame, "window": key, "mode": mode_str,
                "t": clock_t, "anim_t": anim_t, "advanced": dt, "presented": false,
            }));
            return;
        }
        let Some((clock_t, anim_t)) = host.with_rt(&key, |rt| (rt.clock, rt.t)) else {
            reply.send_err(
                ERR_WINDOW,
                format!("window {key:?} runtime is not initialized yet"),
                Some(json!({ "window": key, "frame": before_frame })),
            );
            return;
        };
        reply.send_ok(json!({
            "frame": before_frame, "window": key, "mode": mode_str, "t": clock_t, "anim_t": anim_t,
        }));
    }

    #[doc(hidden)] pub fn dispatch_appearance<H: MobileInspectHost>(
        &mut self,
        m: WindowAppearanceMethod,
        host: &mut H,
        now: Instant,
        reply: ReplyHandle,
    ) {
        let WindowAppearanceMethod { window, patch, await_frame, timeout } = m;
        let key = match self.resolve_window(host, window.as_deref()) {
            Ok(k) => k,
            Err(avail) => {
                Self::send_window_not_found(
                    reply, avail, window.as_deref().or(self.default_window.as_deref()),
                );
                return;
            }
        };
        let before_frame = host.presented_frame(&key);
        if !host.apply_appearance(&key, patch) {
            reply.send_err(
                ERR_WINDOW,
                format!("window {key:?} runtime is not initialized yet"),
                Some(json!({ "window": key, "frame": before_frame })),
            );
            return;
        }
        host.request_redraw();
        if await_frame && host.is_shown(&key) {
            self.push_wait(
                key,
                WaitCondition { frame: Some(before_frame.saturating_add(1)), ..Default::default() },
                now,
                timeout,
                PendingKind::WindowAppearance,
                reply,
            );
        } else {
            let dark = host.with_rt(&key, |rt| rt.env.system_dark).unwrap_or(false);
            reply.send_ok(json!({
                "frame": before_frame, "window": key, "dark": dark, "presented": false,
            }));
        }
    }
}

fn check_mobile_batch_input_denied<H: MobileInspectHost>(
    host: &H,
    keys: &[String],
    initial_idx: usize,
    events: &[Ev],
) -> Option<String> {
    let mut cur_idx = initial_idx;
    for ev in events {
        match &ev.kind {
            Kind::Mark(_) | Kind::AwaitKey { .. } => continue,
            Kind::SelectWindow(target) => {
                if let Some(next_idx) = keys.iter().position(|k| k == target) {
                    cur_idx = next_idx;
                }
                continue;
            }
            _ => {
                let key = &keys[cur_idx];
                if host.input_denied(key) {
                    return Some(key.clone());
                }
            }
        }
    }
    None
}

#[doc(hidden)] pub struct MobileWindowSet<'a, H: MobileInspectHost> {
    host: &'a mut H,
    keys: &'a [String],
    states: &'a mut [(String, HostInspectState)],
}

impl<H: MobileInspectHost> InspectWindowSet for MobileWindowSet<'_, H> {
    fn find_window(&self, key: &str) -> Option<usize> {
        self.keys.iter().position(|k| k == key)
    }

    fn window_key(&self, idx: usize) -> &str {
        &self.keys[idx]
    }

    fn available_keys(&self) -> Vec<String> {
        self.keys.to_vec()
    }

    fn with_window_rt<R>(&mut self, idx: usize, f: impl FnOnce(&mut RuntimeCore) -> R) -> R {
        let key = &self.keys[idx];
        self.host
            .with_rt_driver(key, |rt, _driver| f(rt))
            .expect("resolved mobile inspect window runtime")
    }

    fn dispatch_one(
        &mut self,
        idx: usize,
        event_idx: usize,
        ev: &Ev,
        active_drag_out: &mut Option<SyntheticDragOut>,
    ) -> Result<(), String> {
        let key = self.keys[idx].as_str();
        if matches!(ev.kind, Kind::Resize(_, _)) {
            return Err(format!("event {event_idx}: resize is not supported on mobile hosts"));
        }
        if self.host.input_denied(key) {
            return Err(format!("event {event_idx}: window {key:?} denies synthetic inspector input"));
        }
        let state = self
            .states
            .iter_mut()
            .find(|(k, _)| k == key)
            .map(|(_, s)| s)
            .expect("mobile inspect window state initialized");
        let (last_down, drag_target) = (&mut state.last_down, &mut state.drag_target);
        let mut out = Err(format!("event {event_idx}: window {key:?} runtime is not initialized yet"));
        self.host.with_rt_driver(key, |rt, driver| {
            out = dispatch_inspect_one_event(
                rt,
                driver,
                event_idx,
                ev,
                key,
                last_down,
                drag_target,
                active_drag_out,
                |_selector| Err(rune_host::app::shell_hooks::MenuError::Unsupported),
                |_dismiss| {},
            );
        });
        out
    }
}
