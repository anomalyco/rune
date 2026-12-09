//! Headless `--inspect-socket` input injection and staged `snap` readback enqueueing.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use serde_json::json;

use crate::frame::capture::{CaptureKind, CapturedData};
use crate::tooling::inspect_socket::protocol::{ERR_CAPTURE, ERR_WINDOW};
use crate::tooling::inspect_socket::transport::{ReplyHandle, SnapWriteJob, SnapWriter};
use crate::tooling::{Ev, Kind, LivePrefs, script_input, script_point, step_resize};

use super::super::windows::{HostedWindow, WindowPool, fire_in_pool};

/// Enqueues a staged sRGB8 frame capture on `win` whose PNG encoding and disk write run off the
/// UI thread on `writer`.
pub(super) fn enqueue_headless_snap(
    win: &mut HostedWindow,
    window: String,
    path: PathBuf,
    rect: Option<[f32; 4]>,
    writer: SnapWriter,
    reply: ReplyHandle,
) {
    let before_frame = win.inspect.presented_frame;
    if !win.visible() {
        reply.send_err(
            ERR_WINDOW,
            format!("window {window:?} is not currently shown"),
            Some(json!({ "window": window, "frame": before_frame })),
        );
        return;
    }
    let counter = Arc::clone(&win.inspect.presented_counter);
    win.app.rt_mut().host.frame_captures.enqueue_raw(
        rect,
        CaptureKind::Srgb8,
        Box::new(move |_states, result, _tx| {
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

/// Injects parsed script events into the targeted headless window (or across the pool for global
/// events such as `QuitRequest`, `Shortcut`, `Menu`, `Prefer`, and `TextScale`).
pub(super) fn dispatch_headless_input(
    pool: &mut WindowPool,
    target_idx: usize,
    key: &str,
    events: &[Ev],
    scale: f32,
    now_t: f64,
) -> Result<usize, String> {
    let mut dispatched = 0usize;
    for (idx, ev) in events.iter().enumerate() {
        match &ev.kind {
            Kind::Mark(_) | Kind::AwaitKey { .. } => continue,
            Kind::SelectWindow(target) => {
                if target != key {
                    return Err(format!(
                        "event {idx}: cross-window switch to {target:?} is not supported inside one input call; set params.window"
                    ));
                }
                continue;
            }
            Kind::Reopen => {
                if !pool.quitting() {
                    for w in &mut pool.windows {
                        if !w.finished() {
                            w.app.run_reopen();
                            w.inspect.redraw = true;
                        }
                    }
                }
            }
            Kind::Power(event) => {
                for w in &mut pool.windows {
                    if !w.finished() {
                        w.app.run_power(*event);
                        w.inspect.redraw = true;
                    }
                }
            }
            Kind::ClipboardChange => {
                for w in &mut pool.windows {
                    if !w.finished() {
                        w.app.run_clipboard_change();
                        w.inspect.redraw = true;
                    }
                }
            }
            Kind::CloseRequest => {
                if !pool.quitting() {
                    pool.windows[target_idx].close_requested();
                }
                dispatched += 1;
                if pool.windows[target_idx].finished() {
                    break;
                }
                continue;
            }
            Kind::QuitRequest(reason) => {
                pool.handle_quit_request(reason.unwrap_or(crate::QuitReason::User), now_t);
                dispatched += 1;
                if pool.exited() {
                    break;
                }
                continue;
            }
            Kind::OpenUrl(url) => pool.windows[target_idx].app.run_open_url(url),
            Kind::OpenFiles(paths) => pool.windows[target_idx].app.run_open_files(paths),
            Kind::Service { message, input } => {
                pool.windows[target_idx].app.run_service(message, input);
            }
            Kind::Prefer(p) => {
                pool.apply_prefs(LivePrefs::from_prefer(*p));
                for w in &mut pool.windows {
                    if !w.finished() {
                        w.inspect.redraw = true;
                    }
                }
            }
            Kind::TextScale(s) => {
                pool.apply_prefs(LivePrefs::from_text_scale(*s));
                for w in &mut pool.windows {
                    if !w.finished() {
                        w.inspect.redraw = true;
                    }
                }
            }
            Kind::Shortcut(shortcut) => {
                fire_in_pool(pool, |w| w.shortcuts_core.fire(shortcut))
                    .map_err(|e| format!("event {idx}: shortcut: {e}"))?;
            }
            Kind::Menu(item) => {
                fire_in_pool(pool, |w| w.menus.fire(item))
                    .map_err(|e| format!("event {idx}: menu: {e}"))?;
            }
            Kind::PopupMenu(picked) => {
                let i = pool
                    .probe_order()
                    .into_iter()
                    .find(|&i| pool.windows[i].app.rt().popup_menu().is_some())
                    .unwrap_or(target_idx);
                pool.windows[i]
                    .app
                    .resolve_popup(picked.as_deref())
                    .map_err(|e| format!("event {idx}: pop-up menu: {e}"))?;
            }
            Kind::FileDialog(path) => {
                let i = pool
                    .probe_order()
                    .into_iter()
                    .find(|&i| pool.windows[i].app.rt().file_dialog().is_some())
                    .unwrap_or(target_idx);
                pool.windows[i]
                    .app
                    .rt_mut()
                    .resolve_file_dialog(path.clone())
                    .map_err(|e| format!("event {idx}: file dialog: {e}"))?;
            }
            Kind::FileDialogFiles(paths) => {
                let i = pool
                    .probe_order()
                    .into_iter()
                    .find(|&i| pool.windows[i].app.rt().file_dialog().is_some())
                    .unwrap_or(target_idx);
                pool.windows[i]
                    .app
                    .rt_mut()
                    .resolve_file_dialog_files(Some(paths.clone()))
                    .map_err(|e| format!("event {idx}: file dialog: {e}"))?;
            }
            Kind::UserPresence(res) => {
                let i = pool
                    .probe_order()
                    .into_iter()
                    .find(|&i| pool.windows[i].app.rt().user_presence().is_some())
                    .unwrap_or(target_idx);
                pool.windows[i]
                    .app
                    .rt_mut()
                    .resolve_user_presence(res.clone())
                    .map_err(|e| format!("event {idx}: user presence: {e}"))?;
            }
            &Kind::Resize(dw, dh) => {
                let w = &mut pool.windows[target_idx];
                step_resize(w.app.rt_mut(), &mut w.resize_from, (dw, dh), scale);
                w.size = w.app.rt().window_viewport();
            }
            kind => {
                let win = &mut pool.windows[target_idx];
                if kind.is_down() {
                    win.inspect.host.drag_target = None;
                }
                let at = script_point(
                    win.app.rt(),
                    ev,
                    win.inspect.host.last_down,
                    &mut win.inspect.host.drag_target,
                )
                .map_err(|why| format!("event {idx}: {why}"))?;
                let mut handled = false;
                win.app.with_driver(&mut |rt, driver| {
                    handled = script_input(rt, driver, kind, at);
                });
                if !handled {
                    return Err(format!(
                        "event {idx}: live inspect socket does not support input event {kind:?}"
                    ));
                }
                if kind.is_down() {
                    win.inspect.host.last_down = at;
                }
                if kind.is_up() {
                    win.inspect.host.drag_target = None;
                }
            }
        }
        dispatched += 1;
    }
    Ok(dispatched)
}