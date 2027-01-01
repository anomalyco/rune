//! Open, show, hide, and close secondary windows in a headless runtime.

use super::{HeadlessSharedExt, HeadlessSharedPriv};
use crate::app::WindowRequest;
use crate::el::Shell;
use crate::runtime::{AppDriver, Runtime, RuntimeCore};
use crate::window::WakeEvent;
use crate::{CloseResponse, SharedWindowSpec};

/// Host-side secondary-window broadcasts, dispatched through `HeadlessSharedDriver<S>` from
/// `crate::runtime::api::host_ext`.
#[doc(hidden)] pub trait HeadlessSecondaryExt<S: 'static> {
    fn set_network_status_all(&mut self, status: crate::NetworkStatus) -> bool;
    fn set_input_source_all(&mut self, source: crate::InputSource) -> bool;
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

#[derive(Clone, Copy)]
struct PushSpecCtx {
    env: crate::runtime::Env,
    initial_network: crate::NetworkStatus,
    initial_virtual_wall: Option<crate::time::SystemTime>,
}

trait PendingSharedOpensOps {
    fn has_handle_opens(&self) -> bool;
    fn take_tx_pending(&mut self) -> Vec<crate::el::SharedWindowRequest>;
    fn is_closed_or_quitted(&self) -> bool;
    fn reject_handle_opens(&mut self);
    fn primary_open_meta(&self) -> (String, PushSpecCtx);
    fn push_handle_opens(&mut self, primary_key: &str, ctx: PushSpecCtx) -> bool;
    fn push_tx_open(
        &mut self,
        primary_key: &str,
        ctx: PushSpecCtx,
        boxed: Box<dyn std::any::Any>,
        handle: crate::WindowHandle,
    ) -> Option<bool>;
}

const _: Option<&dyn PendingSharedOpensOps> = None;

struct PendingSharedOpens<'a, S: 'static> {
    rt: &'a mut Runtime<S>,
    from_handle: Vec<(SharedWindowSpec<S>, crate::WindowHandle)>,
}

impl<S: 'static> PendingSharedOpensOps for PendingSharedOpens<'_, S> {
    fn has_handle_opens(&self) -> bool { !self.from_handle.is_empty() }

    fn take_tx_pending(&mut self) -> Vec<crate::el::SharedWindowRequest> {
        let mut pending = std::mem::take(&mut self.rt.core_mut().host.pending_shared_windows);
        if let Some(host) = self.rt.headless_host_mut() {
            for win in &mut host.windows {
                extend_tx_pending(&mut pending, &mut win.core);
            }
        }
        pending
    }

    fn is_closed_or_quitted(&self) -> bool { self.rt.quitted() || (self.rt.window_closed() && !self.rt.has_live_peer_window()) }

    fn reject_handle_opens(&mut self) {
        for (_, handle) in self.from_handle.drain(..) {
            close_parent_closed(&handle);
        }
    }

    fn primary_open_meta(&self) -> (String, PushSpecCtx) {
        primary_open_meta_core(self.rt.core(), self.rt.network_status())
    }

    fn push_handle_opens(&mut self, primary_key: &str, ctx: PushSpecCtx) -> bool {
        let mut added = false;
        let primary_open = !self.rt.window_closed();
        for (spec, handle) in self.from_handle.drain(..) {
            let Some(host) = self.rt.headless_host_mut() else { break };
            added |= host.push_spec(
                primary_key,
                primary_open,
                ctx.env,
                ctx.initial_network,
                ctx.initial_virtual_wall,
                spec,
                handle,
            );
        }
        added
    }

    fn push_tx_open(
        &mut self,
        primary_key: &str,
        ctx: PushSpecCtx,
        boxed: Box<dyn std::any::Any>,
        handle: crate::WindowHandle,
    ) -> Option<bool> {
        let spec = match boxed.downcast::<SharedWindowSpec<S>>() {
            Ok(spec) => *spec,
            Err(_) => {
                close_shared_window_type_mismatch(&handle, std::any::type_name::<S>());
                return Some(false);
            }
        };
        let primary_open = !self.rt.window_closed();
        let host = self.rt.headless_host_mut()?;
        Some(host.push_spec(
            primary_key,
            primary_open,
            ctx.env,
            ctx.initial_network,
            ctx.initial_virtual_wall,
            spec,
            handle,
        ))
    }
}

trait SecondaryHostOps {
    fn drain_shared_windows(&mut self);
    fn is_window_closed(&self) -> bool;
    fn primary_core_mut(&mut self) -> &mut RuntimeCore;
    fn with_primary_driver(&mut self, f: &mut dyn FnMut(&mut RuntimeCore, &mut dyn AppDriver));
    fn secondary_len(&self) -> usize;
    fn secondary_hidden(&self, idx: usize) -> Option<bool>;
    fn secondary_core_mut(&mut self, idx: usize) -> Option<&mut RuntimeCore>;
    fn for_each_secondary_core_mut(&mut self, f: &mut dyn FnMut(&mut RuntimeCore));
    fn with_secondary_driver(
        &mut self,
        idx: usize,
        f: &mut dyn FnMut(&mut RuntimeCore, &mut dyn AppDriver),
    );
    fn drain_pending_opens(&mut self) -> bool;
    fn take_secondary_events(&self, idx: usize) -> Option<Vec<WakeEvent>>;
    fn secondary_visible_key(&self, idx: usize) -> Option<String>;
    fn focus_window(&mut self, key: &str) -> bool;
    fn show_secondary_live(&mut self, idx: usize);
    fn hide_secondary_live(&mut self, idx: usize);
    fn finish_hide_secondary(&mut self, idx: usize);
    fn call_secondary_on_close_request(&mut self, idx: usize) -> Option<CloseResponse>;
    fn call_secondary_on_close(&mut self, idx: usize);
    fn secondary_keep_running(&self, idx: usize) -> Option<bool>;
    fn remove_secondary(&mut self, idx: usize);
}

const _: Option<&dyn SecondaryHostOps> = None;

impl<S: 'static> SecondaryHostOps for Runtime<S> {
    fn drain_shared_windows(&mut self) { self.drain_headless_shared_windows(); }

    fn is_window_closed(&self) -> bool { self.window_closed() }

    fn primary_core_mut(&mut self) -> &mut RuntimeCore { self.core_mut() }

    fn with_primary_driver(&mut self, f: &mut dyn FnMut(&mut RuntimeCore, &mut dyn AppDriver)) {
        self.with_scoped_driver(|core, app| f(core, app));
    }

    fn secondary_len(&self) -> usize { self.headless_host().map_or(0, |h| h.windows.len()) }

    fn secondary_hidden(&self, idx: usize) -> Option<bool> {
        self.headless_host().and_then(|h| h.windows.get(idx)).map(|w| w.hidden)
    }

    fn secondary_core_mut(&mut self, idx: usize) -> Option<&mut RuntimeCore> {
        self.headless_host_mut().and_then(|h| h.windows.get_mut(idx)).map(|w| &mut w.core)
    }

    fn for_each_secondary_core_mut(&mut self, f: &mut dyn FnMut(&mut RuntimeCore)) {
        if let Some(host) = self.headless_host_mut() {
            for win in &mut host.windows {
                f(&mut win.core);
            }
        }
    }

    fn with_secondary_driver(
        &mut self,
        idx: usize,
        f: &mut dyn FnMut(&mut RuntimeCore, &mut dyn AppDriver),
    ) {
        self.with_secondary_index(idx, true, |w| {
            w.with_scoped_driver(|core, app| f(core, app));
        });
    }

    fn drain_pending_opens(&mut self) -> bool { self.drain_pending_shared_opens() }

    fn take_secondary_events(&self, idx: usize) -> Option<Vec<WakeEvent>> {
        self.headless_host()
            .and_then(|h| h.windows.get(idx))
            .map(|w| w.handle.take_headless())
    }

    fn secondary_visible_key(&self, idx: usize) -> Option<String> {
        self.headless_host()
            .and_then(|h| (!h.windows[idx].hidden).then(|| h.windows[idx].key.clone()))
    }

    fn focus_window(&mut self, key: &str) -> bool { self.focus_headless_window(key) }

    fn show_secondary_live(&mut self, idx: usize) {
        let Some(host) = self.headless_host_mut() else { return };
        host.windows[idx].hidden = false;
        host.windows[idx].core.settle_reveal();
        self.with_secondary_index(idx, true, |w| {
            w.set_live_visible(true);
        });
    }

    fn hide_secondary_live(&mut self, idx: usize) {
        self.with_secondary_index(idx, false, |w| {
            w.keys_lost();
            w.cancel_popups();
            w.cancel_file_dialogs();
            w.cancel_shares();
            w.cancel_auth_sessions();
            w.cancel_user_presence();
            w.cancel_payments();
            w.cancel_pointer();
            w.set_live_visible(false);
        });
    }

    fn finish_hide_secondary(&mut self, idx: usize) {
        if let Some(host) = self.headless_host_mut() {
            let win = &mut host.windows[idx];
            win.hidden = true;
            finish_hide_secondary_core(&mut win.core, &win.key, &mut host.focused_window);
            host.shared.clear_focused_menu_target_if(&win.shared);
        }
    }

    fn call_secondary_on_close_request(&mut self, idx: usize) -> Option<CloseResponse> {
        let f = self.headless_host().and_then(|h| h.windows[idx].on_close_request)?;
        let mut resp = CloseResponse::Close;
        self.with_secondary_index(idx, true, |w| {
            w.update(|s, tx| {
                resp = f(s, tx);
            });
        });
        Some(resp)
    }

    fn call_secondary_on_close(&mut self, idx: usize) {
        #[cfg(not(target_arch = "wasm32"))]
        if self.headless_host().is_some_and(|h| h.windows[idx].core.has_shared_popup_focus()) {
            self.with_secondary_index(idx, true, |w| {
                w.with_scoped_driver(|core, app| core.close_shared_popups(app));
            });
        }
        if let Some(f) = self.headless_host().and_then(|h| h.windows[idx].on_close) {
            self.with_secondary_index(idx, true, |w| {
                w.update(f);
            });
        }
    }

    fn secondary_keep_running(&self, idx: usize) -> Option<bool> {
        self.headless_host().and_then(|h| h.windows.get(idx)).map(|w| w.keep_running)
    }

    fn remove_secondary(&mut self, idx: usize) {
        if let Some(host) = self.headless_host_mut() {
            let win = host.windows.remove(idx);
            host.shared.clear_focused_menu_target_if(&win.shared);
            win.handle.mark_closed(None);
            win.shared.close_host();
        }
        if self.window_closed() && !self.has_live_peer_window() {
            self.close_headless_shared_window_queue();
        }
    }
}

fn extend_tx_pending(out: &mut Vec<crate::el::SharedWindowRequest>, core: &mut RuntimeCore) {
    if !core.host.pending_shared_windows.is_empty() {
        out.extend(std::mem::take(&mut core.host.pending_shared_windows));
    }
}

#[inline(never)]
fn primary_open_meta_core(
    core: &RuntimeCore,
    initial_network: crate::NetworkStatus,
) -> (String, PushSpecCtx) {
    (
        core.window_key().unwrap_or("main").to_owned(),
        PushSpecCtx {
            env: core.env,
            initial_network,
            initial_virtual_wall: core.virtual_wall_now(),
        },
    )
}

#[cold]
#[inline(never)]
fn close_parent_closed(handle: &crate::WindowHandle) {
    handle.mark_closed(Some("parent window is closed".to_owned()));
}

#[cold]
#[inline(never)]
fn close_shared_window_type_mismatch(handle: &crate::WindowHandle, expected: &'static str) {
    let reason = format!("Tx::open_shared_window state type mismatch (expected {expected})");
    #[cfg(debug_assertions)]
    eprintln!("rune: {reason}");
    handle.mark_closed(Some(reason));
}

fn finish_hide_secondary_core(
    core: &mut RuntimeCore,
    key: &str,
    focused_window: &mut Option<String>,
) {
    core.clear_window_focus_if_focused();
    if focused_window.as_deref() == Some(key) {
        *focused_window = None;
    }
}

#[inline(never)]
fn for_each_secondary_with_driver(
    ops: &mut dyn SecondaryHostOps,
    f: &mut dyn FnMut(&mut RuntimeCore, &mut dyn AppDriver),
) {
    let len = ops.secondary_len();
    for i in 0..len {
        if i >= ops.secondary_len() {
            break;
        }
        ops.with_secondary_driver(i, f);
    }
}

#[inline(never)]
fn set_network_status_all_dyn(
    ops: &mut dyn SecondaryHostOps,
    status: crate::NetworkStatus,
) -> bool {
    ops.drain_shared_windows();
    let mut changed = false;
    if ops.is_window_closed() {
        changed = ops.primary_core_mut().sync_network_status(status);
    } else {
        ops.with_primary_driver(&mut |core, app| {
            changed = core.set_network_status(app, status);
        });
    }
    for_each_secondary_with_driver(ops, &mut |core, app| {
        changed |= core.set_network_status(app, status);
    });
    ops.drain_shared_windows();
    changed
}

#[inline(never)]
fn set_input_source_all_dyn(
    ops: &mut dyn SecondaryHostOps,
    source: crate::InputSource,
) -> bool {
    ops.drain_shared_windows();
    let mut changed = false;
    if ops.is_window_closed() {
        changed = ops.primary_core_mut().sync_input_source(source.clone());
    } else {
        let primary = source.clone();
        ops.with_primary_driver(&mut |core, app| {
            changed = core.set_input_source(app, primary.clone());
        });
    }
    for_each_secondary_with_driver(ops, &mut |core, app| {
        changed |= core.set_input_source(app, source.clone());
    });
    ops.drain_shared_windows();
    changed
}

#[inline(never)]
fn notify_network_path_change_all_dyn(ops: &mut dyn SecondaryHostOps) {
    ops.drain_shared_windows();
    if !ops.is_window_closed() {
        ops.with_primary_driver(&mut |core, app| core.notify_network_path_change_with_driver(app));
    }
    for_each_secondary_with_driver(ops, &mut |core, app| {
        core.notify_network_path_change_with_driver(app);
    });
    ops.drain_shared_windows();
}

#[inline(never)]
fn notify_clock_change_all_dyn(ops: &mut dyn SecondaryHostOps, kind: crate::ClockChangeKind) {
    ops.drain_shared_windows();
    if !ops.is_window_closed() {
        ops.with_primary_driver(&mut |core, app| core.notify_clock_change_with_driver(app, kind));
    }
    for_each_secondary_with_driver(ops, &mut |core, app| {
        core.notify_clock_change_with_driver(app, kind);
    });
    ops.drain_shared_windows();
}

#[inline(never)]
fn set_wall_time_all_dyn(ops: &mut dyn SecondaryHostOps, at: crate::time::SystemTime) {
    ops.drain_shared_windows();
    ops.primary_core_mut().set_wall_time_core(at);
    ops.for_each_secondary_core_mut(&mut |core| core.set_wall_time_core(at));
    ops.drain_shared_windows();
}

#[inline(never)]
fn advance_wall_time_all_dyn(ops: &mut dyn SecondaryHostOps, by: std::time::Duration) {
    ops.drain_shared_windows();
    ops.primary_core_mut().advance_wall_time_core(by);
    ops.for_each_secondary_core_mut(&mut |core| core.advance_wall_time_core(by));
    ops.drain_shared_windows();
}

#[inline(never)]
fn drain_pending_shared_opens_dyn(opens: &mut dyn PendingSharedOpensOps) -> bool {
    let pending = opens.take_tx_pending();
    if !opens.has_handle_opens() && pending.is_empty() {
        return false;
    }
    if opens.is_closed_or_quitted() {
        opens.reject_handle_opens();
        for req in pending {
            let Some((_, handle)) = crate::window::spec::take_shared_window_request(&req) else {
                continue;
            };
            close_parent_closed(&handle);
        }
        return false;
    }
    let (primary_key, ctx) = opens.primary_open_meta();
    let mut added = opens.push_handle_opens(&primary_key, ctx);
    for req in pending {
        let Some((boxed, handle)) = crate::window::spec::take_shared_window_request(&req) else {
            continue;
        };
        let Some(pushed) = opens.push_tx_open(&primary_key, ctx, boxed, handle) else {
            break;
        };
        added |= pushed;
    }
    added
}

#[inline(never)]
fn drain_secondary_handles_dyn(ops: &mut dyn SecondaryHostOps) -> bool {
    let mut changed = false;
    let mut i = 0;
    loop {
        let Some(events) = ops.take_secondary_events(i) else { break };
        let mut removed = false;
        for event in events {
            match event {
                WakeEvent::Window(_, WindowRequest::Open(_) | WindowRequest::Show) => {
                    changed |= show_secondary_by_index_dyn(ops, i);
                }
                WakeEvent::Window(_, WindowRequest::Hide) => {
                    changed |= hide_secondary_by_index_dyn(ops, i);
                }
                WakeEvent::Window(_, WindowRequest::Close) => {
                    let (did_close, did_remove) = close_secondary_by_index_dyn(ops, i);
                    changed |= did_close;
                    if did_remove {
                        removed = true;
                        break;
                    }
                }
                WakeEvent::Position(_, pos) => {
                    if let Some(core) = ops.secondary_core_mut(i) {
                        core.set_window_pixels(Some(pos));
                    }
                }
                WakeEvent::LogicalPosition(_, (x, y)) => {
                    if let Some(core) = ops.secondary_core_mut(i) {
                        core.set_window_origin((x as f32, y as f32));
                    }
                }
                WakeEvent::OuterFrame(_, (x, y), size) => {
                    if let Some(core) = ops.secondary_core_mut(i) {
                        let scale = core.window_scale();
                        core.set_window_origin((x as f32, y as f32));
                        core.set_viewport(size, scale);
                    }
                }
                WakeEvent::Focus(_) => {
                    if let Some(key) = ops.secondary_visible_key(i) {
                        changed |= ops.focus_window(&key);
                    }
                }
                WakeEvent::Zoom(_) => {}
                WakeEvent::Frame(_, req) if req.has_frame_change() => {
                    if let Some(core) = ops.secondary_core_mut(i) {
                        let scale = core.window_scale();
                        if let Some((x, y)) = req.origin.filter(|_| !req.center) {
                            core.set_window_origin((x, y));
                        }
                        if let Some(size) = req.size {
                            core.set_viewport(size, scale);
                        }
                        if req.notifies() {
                            let ((ox, oy), (vw, vh)) =
                                (core.host.window_origin(), core.window_viewport());
                            core.push_frame_landed(crate::FrameLanded {
                                frame: [ox, oy, vw, vh],
                                superseded: false,
                            });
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

#[inline(never)]
fn drain_secondary_shell_requests_dyn(ops: &mut dyn SecondaryHostOps) -> bool {
    let mut changed = false;
    let mut i = 0;
    loop {
        let Some(hidden) = ops.secondary_hidden(i) else { break };
        if hidden {
            i += 1;
            continue;
        }
        let Some(core) = ops.secondary_core_mut(i) else { break };
        let shell = core.shell_request.take();
        let user_close = core.take_user_close_request();
        let mut removed = false;
        match shell {
            Some(Shell::Close) => {
                let (did_close, did_remove) = close_secondary_by_index_dyn(ops, i);
                changed |= did_close;
                removed = did_remove;
            }
            Some(other @ (Shell::Quit | Shell::Relaunch)) => {
                let primary = ops.primary_core_mut();
                primary.shell_request = primary.shell_request.max(Some(other));
                changed = true;
            }
            None if user_close => {
                let len_before = ops.secondary_len();
                changed |= request_close_by_index_dyn(ops, i);
                removed = ops.secondary_len() < len_before;
            }
            None => {}
        }
        if !removed {
            i += 1;
        }
    }
    changed
}

#[inline(never)]
fn show_secondary_by_index_dyn(ops: &mut dyn SecondaryHostOps, idx: usize) -> bool {
    if ops.secondary_hidden(idx) != Some(true) {
        return false;
    }
    ops.show_secondary_live(idx);
    true
}

#[inline(never)]
fn hide_secondary_by_index_dyn(ops: &mut dyn SecondaryHostOps, idx: usize) -> bool {
    if ops.secondary_hidden(idx) != Some(false) {
        return false;
    }
    ops.hide_secondary_live(idx);
    ops.finish_hide_secondary(idx);
    true
}

#[inline(never)]
fn request_close_by_index_dyn(ops: &mut dyn SecondaryHostOps, idx: usize) -> bool {
    if ops.secondary_hidden(idx) != Some(false) {
        return false;
    }
    if ops.call_secondary_on_close_request(idx) == Some(CloseResponse::Defer) {
        let asked_close = ops
            .secondary_core_mut(idx)
            .is_some_and(|core| core.shell_request == Some(Shell::Close));
        if asked_close {
            if let Some(core) = ops.secondary_core_mut(idx) {
                core.shell_request = None;
            }
            return close_secondary_by_index_dyn(ops, idx).0;
        }
        return false;
    }
    close_secondary_by_index_dyn(ops, idx).0
}

#[inline(never)]
fn close_all_secondary_windows_dyn(ops: &mut dyn SecondaryHostOps) {
    let mut i = 0;
    loop {
        let Some(hidden) = ops.secondary_hidden(i) else { break };
        if hidden {
            i += 1;
            continue;
        }
        let (_, removed) = close_secondary_by_index_dyn(ops, i);
        if !removed {
            i += 1;
        }
    }
    let _ = ops.drain_pending_opens();
}

#[inline(never)]
fn close_secondary_by_index_dyn(ops: &mut dyn SecondaryHostOps, idx: usize) -> (bool, bool) {
    if ops.secondary_hidden(idx) != Some(false) {
        return (false, false);
    }
    ops.call_secondary_on_close(idx);
    hide_secondary_by_index_dyn(ops, idx);
    let Some(keep_running) = ops.secondary_keep_running(idx) else {
        return (true, false);
    };
    let Some(core) = ops.secondary_core_mut(idx) else {
        return (true, false);
    };
    let pending_opens = std::mem::take(&mut core.host.pending_shared_windows);
    let pending_txs = std::mem::take(&mut core.host.pending_window_txs);
    let pending_focus = core.host.pending_focus_window.take();
    let pending_app_hide = core.host.take_app_hide_ordered();
    let quit_req = match core.shell_request.take() {
        Some(q @ (Shell::Quit | Shell::Relaunch)) => Some(q),
        _ => None,
    };
    let _ = core.take_user_close_request();
    let primary = ops.primary_core_mut();
    if !pending_opens.is_empty() {
        primary.host.pending_shared_windows.extend(pending_opens);
    }
    if !pending_txs.is_empty() {
        primary.host.pending_window_txs.extend(pending_txs);
    }
    if let Some((order, key)) = pending_focus {
        primary.host.queue_focus_window(order, key);
    }
    if let Some((order, req)) = pending_app_hide {
        primary.host.latch_app_hide(order, req);
    }
    if let Some(q) = quit_req {
        primary.shell_request = primary.shell_request.max(Some(q));
    }
    if !keep_running {
        ops.remove_secondary(idx);
        (true, true)
    } else {
        (true, false)
    }
}

impl<S: 'static> HeadlessSecondaryExt<S> for Runtime<S> {
    /// Broadcasts [`Runtime::set_network_status`] across the primary runtime and every attached
    /// headless secondary window, returning whether any window's stored status changed.
    fn set_network_status_all(&mut self, status: crate::NetworkStatus) -> bool {
        set_network_status_all_dyn(self, status)
    }

    fn set_input_source_all(&mut self, source: crate::InputSource) -> bool {
        set_input_source_all_dyn(self, source)
    }

    /// Broadcasts [`Runtime::notify_network_path_change`] across the primary runtime and every
    /// attached headless secondary window.
    fn notify_network_path_change_all(&mut self) {
        notify_network_path_change_all_dyn(self);
    }

    /// Broadcasts [`Runtime::notify_clock_change`] across the primary runtime and every attached
    /// headless secondary window.
    fn notify_clock_change_all(&mut self, kind: crate::ClockChangeKind) {
        notify_clock_change_all_dyn(self, kind);
    }

    /// Broadcasts [`Runtime::set_wall_time`] across the primary runtime and every attached
    /// headless secondary window.
    fn set_wall_time_all(&mut self, at: crate::time::SystemTime) {
        set_wall_time_all_dyn(self, at);
    }

    /// Broadcasts [`Runtime::advance_wall_time`] across the primary runtime and every attached
    /// headless secondary window.
    fn advance_wall_time_all(&mut self, by: std::time::Duration) {
        advance_wall_time_all_dyn(self, by);
    }
}

impl<S: 'static> HeadlessSecondaryOps<S> for Runtime<S> {
    fn drain_pending_shared_opens(&mut self) -> bool {
        let from_handle = self
            .headless_host()
            .map(|host| host.shared.take_shared_windows())
            .unwrap_or_default();
        let mut opens = PendingSharedOpens { rt: self, from_handle };
        drain_pending_shared_opens_dyn(&mut opens)
    }

    fn drain_secondary_handles(&mut self) -> bool {
        drain_secondary_handles_dyn(self)
    }

    fn drain_secondary_shell_requests(&mut self) -> bool {
        drain_secondary_shell_requests_dyn(self)
    }

    fn show_secondary_by_index(&mut self, idx: usize) -> bool {
        show_secondary_by_index_dyn(self, idx)
    }

    fn hide_secondary_by_index(&mut self, idx: usize) -> bool {
        hide_secondary_by_index_dyn(self, idx)
    }

    fn request_close_by_index(&mut self, idx: usize) -> bool {
        request_close_by_index_dyn(self, idx)
    }

    /// Closes every currently open secondary shared window (bypassing their `on_close_request`
    /// hooks and running each open window's `on_close`), as during an accepted application quit.
    fn close_all_secondary_windows(&mut self) {
        close_all_secondary_windows_dyn(self);
    }

    /// Closes an open secondary window: runs `on_close`, hides it, rescues any queued opens or
    /// quit requests, and drops it unless `keep_running` is set. Returns `(closed, removed)`.
    fn close_secondary_by_index(&mut self, idx: usize) -> (bool, bool) {
        close_secondary_by_index_dyn(self, idx)
    }
}
