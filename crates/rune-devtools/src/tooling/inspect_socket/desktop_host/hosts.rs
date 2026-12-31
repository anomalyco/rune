//! Host lookup, window summary, `HostWindowSet`, live input/resize injection, and staged `snap`
//! readback helpers for native `--inspect-socket` hosts.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use rune_json::{Value, json};

use crate::frame::capture::{CaptureKind, CapturedData};
use crate::tooling::inspect_socket::MAX_PENDING_SNAPS;
use crate::tooling::inspect_socket::protocol::{ERR_CAPTURE, ERR_OVERLOADED, ERR_WINDOW};
use crate::tooling::inspect_socket::query::MAX_RESIZE_DIMENSION;
use crate::tooling::inspect_socket::transport::{
    ReplyHandle, SnapWriteJob, SnapWriter, try_increment_bounded,
};
use crate::tooling::{
    Ev, InspectDismiss, InspectWindowSet, Kind, SyntheticDragOut, dispatch_inspect_one_event,
    tree_json_core,
};
use crate::window::AnyHost;
use crate::window::tooling_hooks::{InspectHost, OFFSCREEN_FALLBACK_DELAY, OffscreenFallbackCache};

#[doc(hidden)] pub fn check_batch_input_denied(
    hosts: &[Option<Box<dyn AnyHost>>],
    initial_idx: usize,
    events: &[Ev],
) -> Option<String> {
    let mut cur_idx = initial_idx;
    for ev in events {
        match &ev.kind {
            Kind::Mark(_) | Kind::AwaitKey { .. } => continue,
            Kind::SelectWindow(target) => {
                if let Some(next_idx) = find_host_index_by_key(hosts, target) {
                    cur_idx = next_idx;
                }
                continue;
            }
            _ => {
                let h = host_ref_at(hosts, cur_idx);
                if h.inspect_input_denied() {
                    return Some(h.inspect_key().to_owned());
                }
            }
        }
    }
    None
}

#[doc(hidden)] pub fn summarize_windows(
    hosts: &[Option<Box<dyn AnyHost>>],
    cli_default: Option<&str>,
    is_recording: impl Fn(&str) -> bool,
) -> (Option<String>, Vec<Value>, u64) {
    let mut out = Vec::with_capacity(hosts.len());
    let mut first_key: Option<(String, u64)> = None;
    let mut matched_default: Option<(String, u64)> = None;
    for host in hosts.iter().flatten() {
        let Some(h) = host.as_inspect_host_ref() else {
            if let Some(ov) = host.as_inspect_overlay_ref()
                && !ov.finished()
            {
                let key = ov.name();
                if cli_default == Some(key) {
                    matched_default = Some((key.to_owned(), ov.inspect_presented_frame()));
                }
                out.push(ov.inspect_summary());
            }
            continue;
        };
        if h.inspect_is_finished() {
            continue;
        }
        let key = h.inspect_key().to_owned();
        let frame = h.inspect_presented_frame();
        let idle = h.inspect_is_idle();
        let shown = h.inspect_is_shown();
        if first_key.is_none() {
            first_key = Some((key.clone(), frame));
        }
        if cli_default == Some(key.as_str()) {
            matched_default = Some((key.clone(), frame));
        }
        out.push(json!({
            "key": &key,
            "frame": frame,
            "revision": h.inspect_rt().commit_generation(),
            "idle": idle,
            "shown": shown,
            "foreground": h.inspect_is_foreground(),
            "occluded": h.inspect_is_occluded(),
            "inputDenied": h.inspect_input_denied(),
            "backgroundLocked": h.inspect_state().background_lock,
            "recording": is_recording(&key),
            "clockMode": h.inspect_state().virtual_clock.mode_str(),
        }));
    }
    let chosen = matched_default.or(first_key);
    let (default_key, frame) = match chosen {
        Some((k, f)) => (Some(k), f),
        None => (cli_default.map(str::to_owned), 0),
    };
    (default_key, out, frame)
}

#[doc(hidden)] pub fn find_host_index_by_key(hosts: &[Option<Box<dyn AnyHost>>], key: &str) -> Option<usize> {
    hosts.iter().position(|slot| {
        slot.as_deref()
            .and_then(|h| h.as_inspect_host_ref())
            .is_some_and(|h| !h.inspect_is_finished() && h.inspect_key() == key)
    })
}

#[doc(hidden)] pub fn resolve_host_index(
    hosts: &[Option<Box<dyn AnyHost>>],
    requested: Option<&str>,
    cli_default: Option<&str>,
) -> Option<usize> {
    if let Some(target) = requested.or(cli_default) {
        return find_host_index_by_key(hosts, target);
    }
    hosts.iter().position(|slot| {
        slot.as_deref()
            .and_then(|h| h.as_inspect_host_ref())
            .is_some_and(|h| !h.inspect_is_finished())
    })
}

#[doc(hidden)] pub fn host_ref_at(hosts: &[Option<Box<dyn AnyHost>>], idx: usize) -> &InspectHost {
    hosts[idx]
        .as_deref()
        .and_then(|h| h.as_inspect_host_ref())
        .expect("resolved inspect host")
}

#[doc(hidden)] pub fn host_mut_at(hosts: &mut [Option<Box<dyn AnyHost>>], idx: usize) -> &mut InspectHost {
    hosts[idx]
        .as_deref_mut()
        .and_then(|h| h.as_inspect_host())
        .expect("resolved inspect host")
}

#[doc(hidden)] pub fn find_host_by_key_mut<'a>(
    hosts: &'a mut [Option<Box<dyn AnyHost>>],
    key: &str,
) -> Option<&'a mut InspectHost> {
    let idx = find_host_index_by_key(hosts, key)?;
    Some(host_mut_at(hosts, idx))
}

#[doc(hidden)] pub fn resolve_host_mut<'a>(
    hosts: &'a mut [Option<Box<dyn AnyHost>>],
    requested: Option<&str>,
    cli_default: Option<&str>,
) -> Option<(String, &'a mut InspectHost)> {
    let idx = resolve_host_index(hosts, requested, cli_default)?;
    let host = host_mut_at(hosts, idx);
    Some((host.inspect_key().to_owned(), host))
}

#[doc(hidden)] pub fn available_host_keys(hosts: &[Option<Box<dyn AnyHost>>]) -> Vec<String> {
    hosts
        .iter()
        .flatten()
        .filter_map(|h| {
            if let Some(win) = h.as_inspect_host_ref() {
                (!win.inspect_is_finished()).then(|| win.inspect_key().to_owned())
            } else if let Some(ov) = h.as_inspect_overlay_ref() {
                (!ov.finished()).then(|| ov.name().to_owned())
            } else {
                None
            }
        })
        .collect()
}

#[doc(hidden)] pub fn find_overlay_by_key_ref<'a>(
    hosts: &'a [Option<Box<dyn AnyHost>>],
    key: &str,
) -> Option<&'a crate::overlay::OverlayHost> {
    hosts.iter().flatten().find_map(|slot| {
        slot.as_inspect_overlay_ref()
            .filter(|ov| !ov.finished() && ov.name() == key)
    })
}

#[doc(hidden)] pub fn find_overlay_by_key_mut<'a>(
    hosts: &'a mut [Option<Box<dyn AnyHost>>],
    key: &str,
) -> Option<&'a mut crate::overlay::OverlayHost> {
    hosts.iter_mut().flatten().find_map(|slot| {
        slot.as_inspect_overlay()
            .filter(|ov| !ov.finished() && ov.name() == key)
    })
}

#[doc(hidden)] pub fn find_overlay_with_file_dialog_mut(
    hosts: &mut [Option<Box<dyn AnyHost>>],
) -> Option<&mut crate::overlay::OverlayHost> {
    hosts.iter_mut().flatten().find_map(|slot| {
        slot.as_inspect_overlay()
            .filter(|ov| !ov.finished() && ov.inspect_has_file_dialog())
    })
}

#[doc(hidden)] pub fn is_file_dialog_only_batch(events: &[Ev]) -> bool {
    !events.is_empty()
        && events
            .iter()
            .all(|ev| matches!(ev.kind, Kind::FileDialog(_) | Kind::FileDialogFiles(_) | Kind::FileDialogChoice(_)))
}

/// Dispatches an `--inspect-socket` input batch targeting a live overlay host.
#[doc(hidden)] pub fn dispatch_overlay_inspect_batch(
    ov: &mut crate::overlay::OverlayHost,
    events: &[Ev],
) -> Result<(String, u64, usize), String> {
    let mut last_down = (0.0f32, 0.0f32);
    let mut drag_target = None;
    let mut active_drag_out = None;
    let mut dispatched = 0usize;
    for (idx, ev) in events.iter().enumerate() {
        if matches!(ev.kind, Kind::Mark(_) | Kind::AwaitKey { .. }) {
            continue;
        }
        overlay_inspect_dispatch_event(ov, idx, ev, &mut last_down, &mut drag_target, &mut active_drag_out)?;
        dispatched += 1;
    }
    Ok((ov.name().to_owned(), ov.inspect_presented_frame(), dispatched))
}

/// Tree response payload exposed to `--inspect-socket` `tree` (including pending `fileDialog`).
#[doc(hidden)] pub fn overlay_inspect_tree_payload(ov: &crate::overlay::OverlayHost) -> Value {
    let rt = ov.inspect_rt();
    let tree = tree_json_core(rt, rt.clock);
    json!({
        "frame": ov.inspect_presented_frame(),
        "revision": rt.commit_generation(),
        "window": ov.name(),
        "idle": ov.inspect_is_idle(),
        "tree": tree,
    })
}

/// Dispatches one `--inspect-socket` script event (including `file-dialog` and
/// `file-dialog-cancel`) onto a live overlay host.
#[doc(hidden)] pub fn overlay_inspect_dispatch_event(
    ov: &mut crate::overlay::OverlayHost,
    idx: usize,
    ev: &Ev,
    last_down: &mut (f32, f32),
    drag_target: &mut Option<(f32, f32)>,
    active_drag_out: &mut Option<SyntheticDragOut>,
) -> Result<(), String> {
    let mut out = Ok(());
    ov.inspect_with_dispatch_parts(&mut |rt, driver, key, file_dialog, popup| {
        out = dispatch_inspect_one_event(
            rt,
            driver,
            idx,
            ev,
            key,
            last_down,
            drag_target,
            active_drag_out,
            |_| Err(rune_host::app::shell_hooks::MenuError::NotRunning),
            |dismiss| match dismiss {
                InspectDismiss::FileDialog => file_dialog.dismiss(),
                InspectDismiss::PopupMenu => popup.dismiss(),
            },
        );
    });
    if out.is_ok() {
        ov.inspect_mark_dirty_after_dispatch();
    }
    out
}

/// Computes the offscreen fallback instant for an inspector wait or frame ack given whether the
/// host can render offscreen and whether its window is currently occluded.
#[doc(hidden)] pub fn fallback_instant_for_state(
    can_offscreen: bool,
    occluded: bool,
    now: crate::time::Instant,
) -> Option<crate::time::Instant> {
    if !can_offscreen {
        return None;
    }
    if occluded {
        Some(now)
    } else {
        now.checked_add(OFFSCREEN_FALLBACK_DELAY)
    }
}

/// Computes the next offscreen fallback instant after a due fallback attempt so an unavailable or
/// failing offscreen render never leaves an expired `Instant` armed in a busy loop.
#[doc(hidden)] pub fn next_offscreen_fallback_at(
    can_offscreen: bool,
    now: crate::time::Instant,
) -> Option<crate::time::Instant> {
    if !can_offscreen {
        return None;
    }
    now.checked_add(OFFSCREEN_FALLBACK_DELAY)
}

/// Collects unique live window keys touched by an `input` batch, always including `final_idx`.
#[doc(hidden)] pub fn touched_host_keys(
    hosts: &[Option<Box<dyn AnyHost>>],
    touched: &[usize],
    final_idx: usize,
) -> Vec<String> {
    let mut keys = Vec::with_capacity(touched.len().saturating_add(1));
    for &idx in touched.iter().chain(std::iter::once(&final_idx)) {
        if let Some(h) = hosts.get(idx).and_then(|s| s.as_deref()).and_then(|s| s.as_inspect_host_ref())
            && !h.inspect_is_finished()
        {
            let key = h.inspect_key();
            if !keys.iter().any(|existing| existing == key) {
                keys.push(key.to_owned());
            }
        }
    }
    keys
}

/// Wakes a live window host for a synthetic inspector mutation, clearing any frame hold and
/// marking its surface non-quiet and touched so the next draw cannot be skipped as a quiet no-op.
#[doc(hidden)] pub fn request_inspect_host_redraw(h: &mut InspectHost) {
    h.inspect_request_redraw();
}

#[doc(hidden)] pub fn request_inspect_redraws(
    hosts: &mut [Option<Box<dyn AnyHost>>],
    touched: &[usize],
    final_idx: Option<usize>,
    only_if_stale: bool,
) {
    for (idx, slot) in hosts.iter_mut().enumerate() {
        let Some(h) = slot.as_deref_mut().and_then(|s| s.as_inspect_host()) else { continue };
        if h.inspect_is_finished() {
            continue;
        }
        let was_touched = touched.contains(&idx) || final_idx == Some(idx);
        let needs = h.inspect_rt().drag_ends_pending()
            || h.inspect_rt().has_app_drag_pending()
            || h.inspect_rt().has_pending_clipboard()
            || (was_touched && (!only_if_stale || h.inspect_rt().stale()));
        if needs {
            request_inspect_host_redraw(h);
        }
    }
}

/// Attaches a lazily created inspector memory clipboard to every live window that does not
/// already have a memory clipboard installed.
#[doc(hidden)] pub fn attach_live_inspect_clipboard(
    hosts: &mut [Option<Box<dyn AnyHost>>],
    board: &rune_transfer::clipboard::MemoryClipboard,
) {
    for slot in hosts.iter_mut().flatten() {
        if let Some(h) = slot.as_inspect_host()
            && !h.inspect_is_finished()
            && !h.inspect_rt().has_memory_clipboard()
        {
            h.inspect_rt_mut().use_clipboard(board);
        }
    }
}

/// Lazily creates and attaches an isolated in-memory clipboard on explicit `Kind::Clipboard`
/// injection, leaving native OS clipboard reads untouched unless this path runs.
#[doc(hidden)] pub fn seed_live_inspect_clipboard(
    hosts: &mut [Option<Box<dyn AnyHost>>],
    target_idx: Option<usize>,
    slot: &mut Option<rune_transfer::clipboard::MemoryClipboard>,
    content: &rune_transfer::clipboard::ClipboardContent,
) {
    let board = slot.get_or_insert_with(rune_transfer::clipboard::memory);
    attach_live_inspect_clipboard(hosts, board);
    if let Some(idx) = target_idx {
        crate::tooling::seed_script_clipboard(
            host_mut_at(hosts, idx).inspect_rt_mut(),
            Some(board),
            content,
        );
    } else {
        rune_runtime::runtime::host_hooks::register_clipboard();
        board.set_offer(rune_transfer::clipboard::ClipboardOffer::from_content(&content.clone().untrusted()));
    }
}

#[doc(hidden)] pub fn is_runtime_settled(rt: &crate::runtime::RuntimeCore) -> bool {
    !rt.has_pending_clipboard() && !rt.has_pending_input() && !rt.stale()
}

impl super::PendingKind {
    #[doc(hidden)] pub fn is_settled(&self, rt: &crate::runtime::RuntimeCore) -> bool {
        match self {
            Self::InputAck { .. } | Self::ActionAck { .. } => is_runtime_settled(rt),
            Self::Wait
            | Self::ClockAdvance { .. }
            | Self::WindowResize { .. }
            | Self::WindowAppearance => true,
        }
    }
}

/// Checks whether `target_key` (and every still-open touched window for multi-window `InputAck`)
/// has settled pending clipboard, input, and commit work, requesting redraws on any window still
/// pending.
#[doc(hidden)] pub fn pending_item_settled(
    hosts: &mut [Option<Box<dyn AnyHost>>],
    target_key: &str,
    kind: &super::PendingKind,
) -> bool {
    let mut settled = match find_host_by_key_mut(hosts, target_key) {
        Some(h) => {
            let ok = kind.is_settled(h.inspect_rt());
            if !ok && (h.inspect_is_shown() || h.inspect_can_offscreen_render()) {
                request_inspect_host_redraw(h);
            }
            ok
        }
        None => false,
    };
    if let super::PendingKind::InputAck { touched_keys, .. } = kind {
        for key in touched_keys {
            if key == target_key {
                continue;
            }
            let Some(h) = find_host_by_key_mut(hosts, key) else { continue };
            if is_runtime_settled(h.inspect_rt()) {
                continue;
            }
            if h.inspect_is_shown() || h.inspect_can_offscreen_render() {
                request_inspect_host_redraw(h);
                settled = false;
            } else {
                h.inspect_with_driver(&mut |rt, app| {
                    if rt.has_pending_clipboard() || rt.stale() {
                        rt.hidden_timer_frame(app);
                        let wake_clock = rt.polled_at();
                        rt.drain_hidden_input(app, wake_clock);
                    } else {
                        rt.hidden_wake(app);
                    }
                    if rt.has_pending_input() {
                        rt.hidden_timer_frame(app);
                    }
                });
                h.inspect_flush_clipboard();
                if !is_runtime_settled(h.inspect_rt()) {
                    settled = false;
                }
            }
        }
    }
    settled
}

/// Attempts an offscreen fallback frame for `target_key` (when `!cond_matched` or unsettled) and
/// any other still-unsettled touched windows in an `InputAck` batch. Returns `(rendered_any,
/// can_offscreen_any)` so the caller advances `fallback_at` cleanly without busy-looping.
#[doc(hidden)] pub fn run_inspect_offscreen_fallback(
    hosts: &mut [Option<Box<dyn AnyHost>>],
    target_key: &str,
    cond_matched: bool,
    kind: &super::PendingKind,
    offscreen: &mut OffscreenFallbackCache,
    now: crate::time::Instant,
) -> (bool, bool) {
    let mut rendered_any = false;
    let mut can_offscreen_any = false;
    if let Some(h) = find_host_by_key_mut(hosts, target_key)
        && (!cond_matched || !kind.is_settled(h.inspect_rt()))
        && h.inspect_can_offscreen_render()
    {
        if h.inspect_render_offscreen(offscreen, now) {
            rendered_any = true;
        }
        can_offscreen_any = h.inspect_can_offscreen_render();
    }
    if let super::PendingKind::InputAck { touched_keys, .. } = kind {
        for key in touched_keys {
            if key == target_key {
                continue;
            }
            let Some(h) = find_host_by_key_mut(hosts, key) else { continue };
            if is_runtime_settled(h.inspect_rt()) {
                continue;
            }
            if h.inspect_can_offscreen_render() {
                if h.inspect_render_offscreen(offscreen, now) {
                    rendered_any = true;
                }
                can_offscreen_any |= h.inspect_can_offscreen_render();
            }
        }
    }
    (rendered_any, can_offscreen_any)
}

#[doc(hidden)] pub struct HostWindowSet<'a> {
    #[doc(hidden)] pub hosts: &'a mut [Option<Box<dyn AnyHost>>],
    #[doc(hidden)] pub inspect_clipboard: &'a mut Option<rune_transfer::clipboard::MemoryClipboard>,
}

impl InspectWindowSet for HostWindowSet<'_> {
    fn find_window(&self, key: &str) -> Option<usize> {
        find_host_index_by_key(self.hosts, key)
    }
    fn window_key(&self, idx: usize) -> &str {
        host_ref_at(self.hosts, idx).inspect_key()
    }
    fn available_keys(&self) -> Vec<String> {
        available_host_keys(self.hosts)
    }
    fn with_window_rt<R>(
        &mut self,
        idx: usize,
        f: impl FnOnce(&mut crate::runtime::RuntimeCore) -> R,
    ) -> R {
        f(host_mut_at(self.hosts, idx).inspect_rt_mut())
    }
    fn dispatch_one(
        &mut self,
        idx: usize,
        event_idx: usize,
        ev: &Ev,
        active_drag_out: &mut Option<SyntheticDragOut>,
    ) -> Result<(), String> {
        if let Kind::Clipboard(content) = &ev.kind {
            seed_live_inspect_clipboard(self.hosts, Some(idx), self.inspect_clipboard, content);
            return Ok(());
        }
        dispatch_host_inspect_event(host_mut_at(self.hosts, idx), event_idx, ev, active_drag_out)
    }
}

#[cold]
#[inline(never)]
#[doc(hidden)] pub fn send_window_not_found(
    reply: ReplyHandle,
    hosts: &[Option<Box<dyn AnyHost>>],
    requested: Option<&str>,
) {
    let available = available_host_keys(hosts);
    let msg = match requested {
        Some(key) => format!("window {key:?} not found (open: {})", available.join(", ")),
        None => "no open window available".to_owned(),
    };
    reply.send_err(ERR_WINDOW, msg, Some(json!({ "windows": available, "frame": 0 })));
}

/// Injects one parsed script event directly into Rune's own input dispatch without requiring
/// OS focus, delegating to [`dispatch_inspect_one_event`] and handling live `Kind::Resize`.
#[doc(hidden)] pub fn dispatch_host_inspect_event(
    host: &mut InspectHost,
    idx: usize,
    ev: &Ev,
    active_drag_out: &mut Option<SyntheticDragOut>,
) -> Result<(), String> {
    if let Kind::Resize(dw, dh) = ev.kind {
        let (scale, max_physical) = host.inspect_resize_limits();
        let viewport = host.inspect_rt().window_viewport();
        let target = plan_live_inspect_resize(
            viewport,
            &mut host.inspect_state_mut().resize_from,
            (dw, dh),
            scale,
            max_physical,
        );
        request_live_inspect_resize(host, target, true);
        return Ok(());
    }
    let mut out = Ok(());
    host.inspect_with_dispatch_parts(&mut |rt, driver, parts| {
        let (file_dialog, popup, menus) = (&mut *parts.file_dialog, &mut *parts.popup, parts.menus);
        out = dispatch_inspect_one_event(
            rt,
            driver,
            idx,
            ev,
            parts.key,
            parts.last_down,
            parts.drag_target,
            active_drag_out,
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
/// thread on `writer`. Returns `true` when queued.
#[doc(hidden)] pub fn enqueue_inspect_snap(
    host: &mut InspectHost,
    window: String,
    path: PathBuf,
    rect: Option<[f32; 4]>,
    writer: SnapWriter,
    pending_snaps: Arc<AtomicUsize>,
    reply: ReplyHandle,
) -> bool {
    struct PendingSnapGuard(Arc<AtomicUsize>);
    impl Drop for PendingSnapGuard {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::AcqRel);
        }
    }

    let before_frame = host.inspect_presented_frame();
    if !host.inspect_is_shown() && !host.inspect_can_offscreen_render() {
        reply.send_err(
            ERR_WINDOW,
            format!("window {window:?} is not currently shown"),
            Some(json!({ "window": window, "frame": before_frame })),
        );
        return false;
    }
    if !try_increment_bounded(&pending_snaps, MAX_PENDING_SNAPS) {
        reply.send_err(
            ERR_OVERLOADED,
            format!("too many pending snapshot captures (limit {MAX_PENDING_SNAPS})"),
            Some(json!({ "window": window, "frame": before_frame })),
        );
        return false;
    }
    let snap_guard = PendingSnapGuard(pending_snaps);
    let meter_shared = host.inspect_meter_shared();
    let offscreen_counter = host.inspect_state().offscreen_counter();
    host.inspect_rt_mut().host.frame_captures.enqueue_raw(
        rect,
        CaptureKind::Srgb8,
        Box::new(move |_states, result, _tx| {
            let _snap_guard = snap_guard;
            let current_presents = crate::sync::lock_unpoisoned(&meter_shared)
                .totals
                .presents
                .saturating_add(offscreen_counter.load(Ordering::Acquire));
            let frame = current_presents.min(before_frame.saturating_add(1));
            match result {
                Ok(CapturedData::Srgb8(pixels)) => {
                    writer.submit(SnapWriteJob { window, frame, path, pixels, reply });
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
    request_inspect_host_redraw(host);
    true
}

/// Requests a live inspector resize to `target` logical points, clamped so the resulting
/// physical extent stays within the active drawable limit before committing a viewport.
#[doc(hidden)] pub fn request_live_inspect_resize(
    host: &mut InspectHost,
    target: (f32, f32),
    redraw: bool,
) {
    let (window_scale, max_physical) = host.inspect_resize_limits();
    let max_dim = max_live_inspect_logical_dim(max_physical, window_scale);
    let target = (target.0.clamp(1.0, max_dim), target.1.clamp(1.0, max_dim));
    host.inspect_apply_resize(target, redraw);
}

/// Returns the largest logical extent that fits within both `MAX_RESIZE_DIMENSION` and
/// `floor(max_physical / scale)`, treating non-positive or non-finite `scale` as `1.0`.
#[doc(hidden)] pub fn max_live_inspect_logical_dim(max_physical: u32, scale: f64) -> f32 {
    let safe_scale = if scale > 0.0 && scale.is_finite() { scale } else { 1.0 };
    ((f64::from(max_physical.max(1)) / safe_scale).floor() as f32).clamp(1.0, MAX_RESIZE_DIMENSION)
}

/// Computes the clamped logical target size `[1.0, min(MAX_RESIZE_DIMENSION, floor(max_physical / scale))]`
/// for one scripted `Kind::Resize(dw, dh)` step.
///
/// `eased_input::resize` emits `(0, 0)` on the opening step followed by cumulative offsets from
/// that starting size. Captures `current_viewport` into `resize_from` on `(0, 0)` (or lazily when
/// a non-zero offset arrives without a preceding anchor).
#[doc(hidden)] pub fn plan_live_inspect_resize(
    current_viewport: (f32, f32),
    resize_from: &mut Option<(f32, f32)>,
    (dw, dh): (f32, f32),
    scale: f64,
    max_physical: u32,
) -> (f32, f32) {
    let from = if (dw, dh) == (0.0, 0.0) {
        *resize_from = Some(current_viewport);
        current_viewport
    } else {
        *resize_from.get_or_insert(current_viewport)
    };
    let max_dim = max_live_inspect_logical_dim(max_physical, scale);
    let clamp_axis = |base: f32, delta: f32| {
        let sum = if delta.is_nan() { base } else { base + delta };
        sum.clamp(1.0, max_dim)
    };
    (clamp_axis(from.0, dw), clamp_axis(from.1, dh))
}

/// Applies one scripted `Kind::Resize(dw, dh)` step onto a live inspect-socket window runtime when
/// the platform commits resizes asynchronously (no immediate physical size returned).
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn apply_live_inspect_resize(
    rt: &mut crate::runtime::RuntimeCore,
    resize_from: &mut Option<(f32, f32)>,
    delta: (f32, f32),
    request_size: impl FnOnce((f32, f32)),
) {
    let scale = rt.window_scale();
    let target = plan_live_inspect_resize(
        rt.window_viewport(),
        resize_from,
        delta,
        f64::from(scale),
        crate::window::tooling_hooks::CPU_MAX_SURFACE_DIM,
    );
    request_size(target);
    rt.set_viewport(target, scale);
}
