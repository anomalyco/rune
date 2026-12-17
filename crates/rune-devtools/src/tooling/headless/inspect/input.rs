//! Headless `--inspect-socket` input injection and staged `snap` readback enqueueing.

use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use rune_json::json;

use crate::frame::capture::{CaptureKind, CapturedData};
use crate::tooling::inspect_socket::MAX_PENDING_SNAPS;
use crate::tooling::inspect_socket::protocol::{ERR_CAPTURE, ERR_OVERLOADED, ERR_WINDOW};
use crate::tooling::inspect_socket::transport::{
    ReplyHandle, SnapWriteJob, SnapWriter, try_increment_bounded,
};
use crate::tooling::{
    Ev, Kind, LivePrefs, SyntheticDragOut, cancel_batch_app_drag, dispatch_inspect_runtime_event,
    inspect_event_err, leave_window_on_inspect_switch, step_resize,
};

use super::super::windows::{HostedWindow, WindowPool, fire_in_pool};
use super::dispatch::find_window_index;
use super::live::{check_headless_event_input_denied, resolve_probed_window_index};


#[doc(hidden)] pub struct OpenWindowKeys<'a>(#[doc(hidden)] pub &'a [HostedWindow]);

impl fmt::Display for OpenWindowKeys<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut any = false;
        for w in self.0.iter().filter(|w| !w.finished()) {
            if any {
                f.write_str(", ")?;
            }
            any = true;
            f.write_str(&w.key)?;
        }
        Ok(())
    }
}

/// Outcome of dispatching an `--inspect-socket` `input` batch against a headless [`WindowPool`].
#[doc(hidden)] pub struct HeadlessInputOutcome {
    #[doc(hidden)] pub dispatched: usize,
    #[doc(hidden)] pub final_idx: usize,
    #[doc(hidden)] pub final_key: String,
    #[doc(hidden)] pub touched_keys: Vec<String>,
}

/// Failure while dispatching an `--inspect-socket` `input` batch.
#[derive(Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum HeadlessInputError {
    Input(String),
    Denied(String),
}

impl From<String> for HeadlessInputError {
    fn from(msg: String) -> Self {
        Self::Input(msg)
    }
}

/// Enqueues a staged sRGB8 frame capture on `win` whose PNG encoding and disk write run off the
/// UI thread on `writer`.
#[doc(hidden)] pub fn enqueue_headless_snap(
    win: &mut HostedWindow,
    window: String,
    path: PathBuf,
    rect: Option<[f32; 4]>,
    writer: SnapWriter,
    pending_snaps: Arc<AtomicUsize>,
    reply: ReplyHandle,
) {
    struct PendingSnapGuard(Arc<AtomicUsize>);
    impl Drop for PendingSnapGuard {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::AcqRel);
        }
    }

    let before_frame = win.inspect.presented_frame;
    if !win.visible() {
        reply.send_err(
            ERR_WINDOW,
            format!("window {window:?} is not currently shown"),
            Some(json!({ "window": window, "frame": before_frame })),
        );
        return;
    }
    if !try_increment_bounded(&pending_snaps, MAX_PENDING_SNAPS) {
        reply.send_err(
            ERR_OVERLOADED,
            format!("too many pending snapshot captures (limit {MAX_PENDING_SNAPS})"),
            Some(json!({ "window": window, "frame": before_frame })),
        );
        return;
    }
    let snap_guard = PendingSnapGuard(pending_snaps);
    let counter = Arc::clone(&win.inspect.presented_counter);
    win.app.rt_mut().host.frame_captures.enqueue_raw(
        rect,
        CaptureKind::Srgb8,
        Box::new(move |_states, result, _tx| {
            let _snap_guard = snap_guard;
            let current = counter.load(Ordering::Acquire);
            let frame = current.min(before_frame.saturating_add(1));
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
    win.inspect.redraw = true;
}

/// Injects parsed script events into the headless window pool, supporting mid-gesture
/// `Kind::SelectWindow` switches (while preserving active cross-window `AppDrag` and synthetic
/// `drag_out` sessions) as well as pool-wide events (`QuitRequest`, `Shortcut`, `Menu`, `Prefer`,
/// and `TextScale`).
#[doc(hidden)] pub fn dispatch_headless_input(
    pool: &mut WindowPool,
    target_idx: usize,
    key: &str,
    events: &[Ev],
    scale: f32,
    now_t: f64,
) -> Result<HeadlessInputOutcome, HeadlessInputError> {
    let prior_app_drag = crate::app_drag::global_id();
    let mut active_drag_out: Option<SyntheticDragOut> = None;
    let mut res = dispatch_headless_input_inner(
        pool,
        target_idx,
        key,
        events,
        scale,
        now_t,
        &mut active_drag_out,
    );
    let mark_outcome = |res: &mut Result<HeadlessInputOutcome, HeadlessInputError>, win_key: &str| {
        if let Ok(out) = res.as_mut()
            && !out.touched_keys.iter().any(|k| k == win_key)
        {
            out.touched_keys.push(win_key.to_owned());
        }
    };
    if let Some(drag) = active_drag_out.take() {
        let hovered_idx = drag
            .hovered_window()
            .and_then(|k| pool.windows.iter().rposition(|w| !w.finished() && w.key == k));
        if let Some(i) = hovered_idx {
            drag.finish_without_drop(
                Some(pool.windows[i].app.rt_mut()),
                rune_transfer::drag_out::DragOutcome::Cancelled,
            );
            pool.windows[i].inspect.redraw = true;
            mark_outcome(&mut res, &pool.windows[i].key);
        } else {
            drag.finish_without_drop(None, rune_transfer::drag_out::DragOutcome::Cancelled);
        }
    }
    if res.is_err() {
        cancel_batch_app_drag(prior_app_drag);
    }
    for w in &mut pool.windows {
        if !w.finished() && (w.app.rt().drag_ends_pending() || w.app.rt().has_app_drag_pending()) {
            w.inspect.redraw = true;
            mark_outcome(&mut res, &w.key);
        }
    }
    if let Ok(out) = res.as_ref() {
        for key in &out.touched_keys {
            if let Some(idx) = find_window_index(pool, key)
                && !pool.windows[idx].visible()
            {
                pool.windows[idx].inspect.woken = true;
            }
        }
    }
    res
}

#[doc(hidden)] pub fn dispatch_headless_input_inner(
    pool: &mut WindowPool,
    target_idx: usize,
    key: &str,
    events: &[Ev],
    scale: f32,
    now_t: f64,
    active_drag_out: &mut Option<SyntheticDragOut>,
) -> Result<HeadlessInputOutcome, HeadlessInputError> {
    let mut cur_idx = target_idx;
    let mut cur_key = key.to_owned();
    let mut dispatched = 0usize;
    let mut touched_keys: Vec<String> = Vec::new();
    let mark_key = |keys: &mut Vec<String>, k: &str| {
        if !keys.iter().any(|existing| existing == k) {
            keys.push(k.to_owned());
        }
    };
    for (idx, ev) in events.iter().enumerate() {
        if let Some(denied_key) = check_headless_event_input_denied(pool, cur_idx, &ev.kind) {
            return Err(HeadlessInputError::Denied(denied_key));
        }
        match &ev.kind {
            Kind::Mark(_) | Kind::AwaitKey { .. } => continue,
            Kind::SelectWindow(target) => {
                let Some(next_idx) = find_window_index(pool, target) else {
                    return Err(HeadlessInputError::Input(format!(
                        "event {idx}: window {target:?} not found (open: {})",
                        OpenWindowKeys(&pool.windows)
                    )));
                };
                if next_idx != cur_idx {
                    if !pool.windows[cur_idx].finished()
                        && leave_window_on_inspect_switch(
                            pool.windows[cur_idx].app.rt_mut(),
                            &cur_key,
                            active_drag_out,
                        )
                    {
                        pool.windows[cur_idx].inspect.redraw = true;
                        mark_key(&mut touched_keys, &cur_key);
                    }
                    cur_idx = next_idx;
                    cur_key = pool.windows[cur_idx].key.clone();
                }
                continue;
            }
            Kind::Reopen => {
                if !pool.quitting() {
                    for w in &mut pool.windows {
                        if !w.finished() {
                            w.app.run_reopen();
                            w.inspect.redraw = true;
                            mark_key(&mut touched_keys, &w.key);
                        }
                    }
                }
            }
            Kind::Power(event) => {
                for w in &mut pool.windows {
                    if !w.finished() {
                        w.app.run_power(*event);
                        w.inspect.redraw = true;
                        mark_key(&mut touched_keys, &w.key);
                    }
                }
            }
            Kind::ClipboardChange => {
                for w in &mut pool.windows {
                    if !w.finished() {
                        w.app.run_clipboard_change();
                        w.inspect.redraw = true;
                        mark_key(&mut touched_keys, &w.key);
                    }
                }
            }
            Kind::Clipboard(content) => {
                crate::tooling::seed_script_clipboard(
                    pool.windows[cur_idx].app.rt_mut(),
                    Some(&pool.clipboard),
                    content,
                );
                pool.windows[cur_idx].inspect.redraw = true;
            }
            Kind::CloseRequest => {
                if !pool.quitting() {
                    pool.close_requested_at(cur_idx, now_t);
                }
                dispatched += 1;
                if pool.windows[cur_idx].finished() {
                    break;
                }
                continue;
            }
            Kind::QuitRequest(reason) => {
                let reason = reason.unwrap_or(crate::QuitReason::User);
                if pool.handle_quit_request(reason, now_t) && !pool.quitting() {
                    pool.begin_quit(reason, now_t);
                }
                dispatched += 1;
                if pool.exited() {
                    break;
                }
                continue;
            }
            Kind::OpenUrl(url) => {
                pool.windows[cur_idx].app.run_open_url(url);
                pool.windows[cur_idx].inspect.redraw = true;
            }
            Kind::OpenFiles(paths) => {
                pool.windows[cur_idx].app.run_open_files(paths);
                pool.windows[cur_idx].inspect.redraw = true;
            }
            Kind::Service { message, input } => {
                pool.windows[cur_idx].app.run_service(message, input);
                pool.windows[cur_idx].inspect.redraw = true;
            }
            Kind::Share(content) => {
                pool.windows[cur_idx].app.run_share(content);
                pool.windows[cur_idx].inspect.redraw = true;
            }
            Kind::Prefer(p) => {
                pool.apply_prefs(LivePrefs::from_prefer(*p));
                for w in &mut pool.windows {
                    if !w.finished() {
                        w.inspect.redraw = true;
                        mark_key(&mut touched_keys, &w.key);
                    }
                }
            }
            Kind::TextScale(s) => {
                pool.apply_prefs(LivePrefs::from_text_scale(*s));
                for w in &mut pool.windows {
                    if !w.finished() {
                        w.inspect.redraw = true;
                        mark_key(&mut touched_keys, &w.key);
                    }
                }
            }
            Kind::Shortcut(shortcut) => {
                fire_in_pool(pool, |w| w.shortcuts_core.fire(shortcut))
                    .map_err(|e| inspect_event_err(idx, "shortcut", &e))?;
                pool.windows[cur_idx].inspect.redraw = true;
            }
            Kind::Menu(item) => {
                fire_in_pool(pool, |w| w.menus.fire(item))
                    .map_err(|e| inspect_event_err(idx, "menu", &e))?;
                pool.windows[cur_idx].inspect.redraw = true;
            }
            Kind::PopupMenu(picked) => {
                let i = resolve_probed_window_index(pool, cur_idx, |rt| rt.popup_menu().is_some());
                pool.windows[i]
                    .app
                    .resolve_popup(picked.as_deref())
                    .map_err(|e| inspect_event_err(idx, "pop-up menu", &e))?;
                pool.windows[i].inspect.redraw = true;
                mark_key(&mut touched_keys, &pool.windows[i].key);
            }
            Kind::FileDialog(path) => {
                let i = resolve_probed_window_index(pool, cur_idx, |rt| rt.file_dialog().is_some());
                pool.windows[i]
                    .app
                    .rt_mut()
                    .resolve_file_dialog(path.clone())
                    .map_err(|e| inspect_event_err(idx, "file dialog", &e))?;
                pool.windows[i].inspect.redraw = true;
                mark_key(&mut touched_keys, &pool.windows[i].key);
            }
            Kind::FileDialogFiles(paths) => {
                let i = resolve_probed_window_index(pool, cur_idx, |rt| rt.file_dialog().is_some());
                pool.windows[i]
                    .app
                    .rt_mut()
                    .resolve_file_dialog_files(Some(paths.clone()))
                    .map_err(|e| inspect_event_err(idx, "file dialog", &e))?;
                pool.windows[i].inspect.redraw = true;
                mark_key(&mut touched_keys, &pool.windows[i].key);
            }
            Kind::FileDialogChoice(choice) => {
                let i = resolve_probed_window_index(pool, cur_idx, |rt| rt.file_dialog().is_some());
                pool.windows[i]
                    .app
                    .rt_mut()
                    .resolve_file_dialog_choice(Some(choice.clone()))
                    .map_err(|e| inspect_event_err(idx, "file dialog", &e))?;
                pool.windows[i].inspect.redraw = true;
                mark_key(&mut touched_keys, &pool.windows[i].key);
            }
            Kind::UserPresence(res) => {
                let i = resolve_probed_window_index(pool, cur_idx, |rt| rt.user_presence().is_some());
                pool.windows[i]
                    .app
                    .rt_mut()
                    .resolve_user_presence(res.clone())
                    .map_err(|e| inspect_event_err(idx, "user presence", &e))?;
                pool.windows[i].inspect.redraw = true;
                mark_key(&mut touched_keys, &pool.windows[i].key);
            }
            &Kind::Resize(dw, dh) => {
                let w = &mut pool.windows[cur_idx];
                step_resize(w.app.rt_mut(), &mut w.resize_from, (dw, dh), scale);
                w.size = w.app.rt().window_viewport();
                w.inspect.redraw = true;
            }
            _ => {
                let win = &mut pool.windows[cur_idx];
                let mut res = Ok(());
                win.app.with_driver(&mut |rt, driver| {
                    res = dispatch_inspect_runtime_event(
                        rt,
                        driver,
                        idx,
                        ev,
                        &cur_key,
                        &mut win.inspect.host.last_down,
                        &mut win.inspect.host.drag_target,
                        active_drag_out,
                    );
                });
                res?;
                win.inspect.redraw = true;
            }
        }
        mark_key(&mut touched_keys, &cur_key);
        dispatched += 1;
    }
    Ok(HeadlessInputOutcome {
        dispatched,
        final_idx: cur_idx,
        final_key: cur_key,
        touched_keys,
    })
}
