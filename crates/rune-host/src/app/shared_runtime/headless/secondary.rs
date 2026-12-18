//! Open, show, hide, and close secondary windows in a headless runtime.

use super::HeadlessSharedPriv;
use crate::app::WindowRequest;
use crate::el::Shell;
use crate::runtime::Runtime;
use crate::window::WakeEvent;
use crate::{CloseResponse, SharedWindowSpec};

/// Host-side secondary-window broadcasts, dispatched through `HeadlessSharedDriver<S>` from
/// `crate::runtime::api::host_ext`.
#[doc(hidden)] pub trait HeadlessSecondaryExt<S: 'static> {
    fn set_network_status_all(&mut self, status: crate::NetworkStatus) -> bool;
    fn notify_network_path_change_all(&mut self);
    fn notify_clock_change_all(&mut self, kind: crate::ClockChangeKind);
    fn set_wall_time_all(&mut self, at: crate::time::SystemTime);
    fn advance_wall_time_all(&mut self, by: std::time::Duration);
}

#[doc(hidden)] pub trait HeadlessSecondaryOps<S: 'static> {
    fn drain_pending_shared_opens(&mut self) -> bool;
    fn drain_secondary_handles(&mut self) -> bool;
    fn drain_secondary_shell_requests(&mut self) -> bool;
    fn show_secondary_by_index(&mut self, idx: usize) -> bool;
    fn hide_secondary_by_index(&mut self, idx: usize) -> bool;
    fn request_close_by_index(&mut self, idx: usize) -> bool;
    fn close_all_secondary_windows(&mut self);
    fn close_secondary_by_index(&mut self, idx: usize) -> (bool, bool);
}

impl<S: 'static> HeadlessSecondaryExt<S> for Runtime<S> {
    /// Broadcasts [`Runtime::set_network_status`] across the primary runtime and every attached
    /// headless secondary window, returning whether any window's stored status changed.
    fn set_network_status_all(&mut self, status: crate::NetworkStatus) -> bool {
        self.drain_headless_shared_windows();
        let mut changed = if self.window_closed() {
            self.core_mut().sync_network_status(status)
        } else {
            self.with_scoped_driver(|core, app| core.set_network_status(app, status))
        };
        let len = self.headless_host().map_or(0, |h| h.windows.len());
        for i in 0..len {
            if self.headless_host().is_none_or(|h| i >= h.windows.len()) {
                break;
            }
            changed |= self.with_secondary_index(i, true, |w| {
                w.with_scoped_driver(|core, app| core.set_network_status(app, status))
            });
        }
        self.drain_headless_shared_windows();
        changed
    }

    /// Broadcasts [`Runtime::notify_network_path_change`] across the primary runtime and every
    /// attached headless secondary window.
    fn notify_network_path_change_all(&mut self) {
        self.drain_headless_shared_windows();
        if !self.window_closed() {
            self.with_scoped_driver(|core, app| core.notify_network_path_change_with_driver(app));
        }
        let len = self.headless_host().map_or(0, |h| h.windows.len());
        for i in 0..len {
            if self.headless_host().is_none_or(|h| i >= h.windows.len()) {
                break;
            }
            self.with_secondary_index(i, true, |w| {
                w.with_scoped_driver(|core, app| core.notify_network_path_change_with_driver(app));
            });
        }
        self.drain_headless_shared_windows();
    }

    /// Broadcasts [`Runtime::notify_clock_change`] across the primary runtime and every attached
    /// headless secondary window.
    fn notify_clock_change_all(&mut self, kind: crate::ClockChangeKind) {
        self.drain_headless_shared_windows();
        if !self.window_closed() {
            self.with_scoped_driver(|core, app| core.notify_clock_change_with_driver(app, kind));
        }
        let len = self.headless_host().map_or(0, |h| h.windows.len());
        for i in 0..len {
            if self.headless_host().is_none_or(|h| i >= h.windows.len()) {
                break;
            }
            self.with_secondary_index(i, true, |w| {
                w.with_scoped_driver(|core, app| core.notify_clock_change_with_driver(app, kind));
            });
        }
        self.drain_headless_shared_windows();
    }

    /// Broadcasts [`Runtime::set_wall_time`] across the primary runtime and every attached
    /// headless secondary window.
    fn set_wall_time_all(&mut self, at: crate::time::SystemTime) {
        self.drain_headless_shared_windows();
        self.core_mut().set_wall_time_core(at);
        if let Some(host) = self.headless_host_mut() {
            for win in &mut host.windows {
                win.core.set_wall_time_core(at);
            }
        }
        self.drain_headless_shared_windows();
    }

    /// Broadcasts [`Runtime::advance_wall_time`] across the primary runtime and every attached
    /// headless secondary window.
    fn advance_wall_time_all(&mut self, by: std::time::Duration) {
        self.drain_headless_shared_windows();
        self.core_mut().advance_wall_time_core(by);
        if let Some(host) = self.headless_host_mut() {
            for win in &mut host.windows {
                win.core.advance_wall_time_core(by);
            }
        }
        self.drain_headless_shared_windows();
    }
}

impl<S: 'static> HeadlessSecondaryOps<S> for Runtime<S> {
    fn drain_pending_shared_opens(&mut self) -> bool {
        let from_handle = self
            .headless_host()
            .map(|host| host.shared.take_shared_windows())
            .unwrap_or_default();
        let mut pending = std::mem::take(&mut self.core_mut().host.pending_shared_windows);
        if let Some(host) = self.headless_host_mut() {
            for win in &mut host.windows {
                if !win.core.host.pending_shared_windows.is_empty() {
                    pending.extend(std::mem::take(&mut win.core.host.pending_shared_windows));
                }
            }
        }
        if from_handle.is_empty() && pending.is_empty() {
            return false;
        }
        if self.quitted() || self.window_closed() {
            for (_, handle) in from_handle {
                handle.mark_closed(Some("parent window is closed".to_owned()));
            }
            for req in pending {
                let Some((_, handle)) = crate::window::spec::take_shared_window_request(&req) else { continue };
                handle.mark_closed(Some("parent window is closed".to_owned()));
            }
            return false;
        }
        let primary_key = self.core().window_key().unwrap_or("main").to_owned();
        let env = self.core().env;
        let initial_network = self.network_status();
        let initial_virtual_wall = self.core().virtual_wall_now();
        let mut added = false;
        for (spec, handle) in from_handle {
            let Some(host) = self.headless_host_mut() else { break };
            added |= host.push_spec(
                &primary_key,
                true,
                env,
                initial_network,
                initial_virtual_wall,
                spec,
                handle,
            );
        }
        for req in pending {
            let Some((boxed, handle)) = crate::window::spec::take_shared_window_request(&req) else { continue };
            let spec = match boxed.downcast::<SharedWindowSpec<S>>() {
                Ok(spec) => *spec,
                Err(_) => {
                    let reason = format!(
                        "Tx::open_shared_window state type mismatch (expected {})",
                        std::any::type_name::<S>()
                    );
                    #[cfg(debug_assertions)]
                    eprintln!("rune: {reason}");
                    handle.mark_closed(Some(reason));
                    continue;
                }
            };
            let Some(host) = self.headless_host_mut() else { break };
            added |= host.push_spec(
                &primary_key,
                true,
                env,
                initial_network,
                initial_virtual_wall,
                spec,
                handle,
            );
        }
        added
    }

    fn drain_secondary_handles(&mut self) -> bool {
        let mut changed = false;
        let mut i = 0;
        loop {
            let events = {
                let Some(host) = self.headless_host() else { break };
                if i >= host.windows.len() {
                    break;
                }
                host.windows[i].handle.take_headless()
            };
            let mut removed = false;
            for event in events {
                match event {
                    WakeEvent::Window(_, WindowRequest::Open(_) | WindowRequest::Show) => {
                        changed |= self.show_secondary_by_index(i);
                    }
                    WakeEvent::Window(_, WindowRequest::Hide) => {
                        changed |= self.hide_secondary_by_index(i);
                    }
                    WakeEvent::Window(_, WindowRequest::Close) => {
                        let (did_close, did_remove) = self.close_secondary_by_index(i);
                        changed |= did_close;
                        if did_remove {
                            removed = true;
                            break;
                        }
                    }
                    WakeEvent::Position(_, pos) => {
                        if let Some(host) = self.headless_host_mut() {
                            host.windows[i].core.set_window_pixels(Some(pos));
                        }
                    }
                    WakeEvent::LogicalPosition(_, (x, y)) => {
                        if let Some(host) = self.headless_host_mut() {
                            host.windows[i].core.set_window_origin((x as f32, y as f32));
                        }
                    }
                    WakeEvent::OuterFrame(_, (x, y), size) => {
                        if let Some(host) = self.headless_host_mut() {
                            let scale = host.windows[i].core.window_scale();
                            host.windows[i].core.set_window_origin((x as f32, y as f32));
                            host.windows[i].core.set_viewport(size, scale);
                        }
                    }
                    WakeEvent::Focus(_) => {
                        if let Some(key) = self.headless_host().and_then(|h| (!h.windows[i].hidden).then(|| h.windows[i].key.clone())) {
                            changed |= self.focus_headless_window(&key);
                        }
                    }
                    WakeEvent::Zoom(_) => {}
                    WakeEvent::Frame(_, req) if req.has_frame_change() => {
                        if let Some(host) = self.headless_host_mut() {
                            let core = &mut host.windows[i].core;
                            let scale = core.window_scale();
                            if let Some((x, y)) = req.origin.filter(|_| !req.center) { core.set_window_origin((x, y)); }
                            if let Some(size) = req.size { core.set_viewport(size, scale); }
                            if req.notifies() {
                                let ((ox, oy), (vw, vh)) = (core.host.window_origin(), core.window_viewport());
                                core.push_frame_landed(crate::FrameLanded { frame: [ox, oy, vw, vh], superseded: false });
                            }
                            changed = true;
                        }
                    }
                    _ => {}
                }
            }
            if !removed {
                i += 1;
            }
        }
        changed
    }

    fn drain_secondary_shell_requests(&mut self) -> bool {
        let mut changed = false;
        let mut i = 0;
        loop {
            let (hidden, shell, user_close) = {
                let Some(host) = self.headless_host_mut() else { break };
                if i >= host.windows.len() {
                    break;
                }
                let win = &mut host.windows[i];
                if win.hidden {
                    (true, None, false)
                } else {
                    (false, win.core.shell_request.take(), win.core.take_user_close_request())
                }
            };
            if hidden {
                i += 1;
                continue;
            }
            let mut removed = false;
            match shell {
                Some(Shell::Close) => {
                    let (did_close, did_remove) = self.close_secondary_by_index(i);
                    changed |= did_close;
                    removed = did_remove;
                }
                Some(other @ (Shell::Quit | Shell::Relaunch)) => {
                    self.shell_request = self.shell_request.max(Some(other));
                    changed = true;
                }
                None if user_close => {
                    let len_before = self.headless_host().map_or(0, |h| h.windows.len());
                    changed |= self.request_close_by_index(i);
                    let len_after = self.headless_host().map_or(0, |h| h.windows.len());
                    removed = len_after < len_before;
                }
                None => {}
            }
            if !removed {
                i += 1;
            }
        }
        changed
    }

    fn show_secondary_by_index(&mut self, idx: usize) -> bool {
        let Some(host) = self.headless_host_mut() else { return false };
        if !host.windows[idx].hidden {
            return false;
        }
        host.windows[idx].hidden = false;
        host.windows[idx].core.settle_reveal();
        self.with_secondary_index(idx, true, |w| {
            w.set_live_visible(true);
        });
        true
    }

    fn hide_secondary_by_index(&mut self, idx: usize) -> bool {
        let Some(host) = self.headless_host() else { return false };
        if host.windows[idx].hidden {
            return false;
        }
        self.with_secondary_index(idx, false, |w| {
            w.keys_lost();
            w.cancel_popups();
            w.cancel_file_dialogs();
            w.cancel_shares();
            w.cancel_user_presence();
            w.cancel_pointer();
            w.set_live_visible(false);
        });
        if let Some(host) = self.headless_host_mut() {
            let win = &mut host.windows[idx];
            win.hidden = true;
            win.core.clear_window_focus_if_focused();
            if host.focused_window.as_deref() == Some(win.key.as_str()) {
                host.focused_window = None;
            }
        }
        true
    }

    fn request_close_by_index(&mut self, idx: usize) -> bool {
        let on_close_request = {
            let Some(host) = self.headless_host() else { return false };
            if host.windows[idx].hidden {
                return false;
            }
            host.windows[idx].on_close_request
        };
        if let Some(f) = on_close_request {
            let mut resp = CloseResponse::Close;
            self.with_secondary_index(idx, true, |w| {
                w.update(|s, tx| {
                    resp = f(s, tx);
                });
            });
            if resp == CloseResponse::Defer {
                let asked_close = self
                    .headless_host_mut()
                    .is_some_and(|h| h.windows[idx].core.shell_request == Some(Shell::Close));
                if asked_close {
                    if let Some(host) = self.headless_host_mut() {
                        host.windows[idx].core.shell_request = None;
                    }
                    let (closed, _) = self.close_secondary_by_index(idx);
                    return closed;
                }
                return false;
            }
        }
        let (closed, _) = self.close_secondary_by_index(idx);
        closed
    }

    /// Closes every currently open secondary shared window (bypassing their `on_close_request`
    /// hooks and running each open window's `on_close`), as during an accepted application quit.
    fn close_all_secondary_windows(&mut self) {
        let mut i = 0;
        loop {
            let hidden = self.headless_host().and_then(|h| h.windows.get(i).map(|w| w.hidden));
            let Some(hidden) = hidden else { break };
            if hidden {
                i += 1;
                continue;
            }
            let (_, removed) = self.close_secondary_by_index(i);
            if !removed {
                i += 1;
            }
        }
        let _ = self.drain_pending_shared_opens();
    }

    /// Closes an open secondary window: runs `on_close`, hides it, rescues any queued opens or
    /// quit requests, and drops it unless `keep_running` is set. Returns `(closed, removed)`.
    fn close_secondary_by_index(&mut self, idx: usize) -> (bool, bool) {
        let on_close = {
            let Some(host) = self.headless_host() else { return (false, false) };
            if host.windows[idx].hidden {
                return (false, false);
            }
            host.windows[idx].on_close
        };
        if let Some(f) = on_close {
            self.with_secondary_index(idx, true, |w| {
                w.update(f);
            });
        }
        self.hide_secondary_by_index(idx);
        let (pending_opens, pending_focus, pending_app_hide, quit_req, keep_running) = {
            let Some(host) = self.headless_host_mut() else { return (true, false) };
            let win = &mut host.windows[idx];
            let pending = std::mem::take(&mut win.core.host.pending_shared_windows);
            let focus = win.core.host.pending_focus_window.take();
            let app_hide = win.core.host.take_app_hide_ordered();
            let quit = match win.core.shell_request.take() {
                Some(q @ (Shell::Quit | Shell::Relaunch)) => Some(q),
                _ => None,
            };
            let _ = win.core.take_user_close_request();
            (pending, focus, app_hide, quit, win.keep_running)
        };
        if !pending_opens.is_empty() {
            self.core_mut().host.pending_shared_windows.extend(pending_opens);
        }
        if let Some((order, key)) = pending_focus {
            self.core_mut().host.queue_focus_window(order, key);
        }
        if let Some((order, req)) = pending_app_hide {
            self.core_mut().host.latch_app_hide(order, req);
        }
        if let Some(q) = quit_req {
            self.shell_request = self.shell_request.max(Some(q));
        }
        if !keep_running {
            if let Some(host) = self.headless_host_mut() { host.windows.remove(idx); }
            (true, true)
        } else {
            (true, false)
        }
    }
}
