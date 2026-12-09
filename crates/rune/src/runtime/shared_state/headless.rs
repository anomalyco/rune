//! Headless multi-window shared state for [`App::headless_runtime`](crate::App::headless_runtime).
//!
//! Keeps [`App::headless_runtime`](crate::App::headless_runtime) returning a plain [`Runtime<S>`]
//! with zero cost on single-window tests: secondary shared windows live behind an optional cold
//! box on [`RuntimeHooks<S>`]. [`Runtime::with_window`] lends `self.state` into a secondary
//! window's [`Runtime<S>`] in place (swapping its [`RuntimeCore`], `poll`, `on_key`, and hooks
//! with an unwind-safe guard), syncs pending peer revisions before the closure, and bumps peer
//! revisions afterward only when a non-`local_only` mutation occurred.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use super::{SharedWindowDefaults, shared_window_parts};
use crate::app::WindowRequest;
use crate::el::Shell;
use crate::runtime::{Env, KeyEvent, Runtime, RuntimeCore, RuntimeHooks, Tx};
use crate::window::WakeEvent;
use crate::{CloseResponse, SharedWindowSpec, WindowHandle};

/// Bound on chained open/close/handle drain passes within one turn.
const MAX_DRAIN_PASSES: usize = 8;

/// Cold attachment on [`RuntimeHooks<S>`] for headless shared secondary windows.
pub(crate) enum HeadlessSharedState<S: 'static> {
    /// Attached to the primary [`Runtime<S>`] built by [`App::headless_runtime`](crate::App::headless_runtime).
    Host(HeadlessSharedWindows<S>),
    /// Attached to a secondary shared window while lent into `&mut Runtime<S>` during
    /// [`Runtime::with_window`] or close/visibility hooks.
    Secondary { mutated: bool },
}

impl<S: 'static> HeadlessSharedState<S> {
    #[inline]
    pub(crate) fn note_mutated(&mut self) {
        match self {
            Self::Host(host) => host.note_primary_mutated(),
            Self::Secondary { mutated } => *mutated = true,
        }
    }

    #[inline]
    pub(super) fn is_secondary(&self) -> bool {
        matches!(self, Self::Secondary { .. })
    }
}

/// Secondary shared windows and `AppHandle` queue owned by a headless primary [`Runtime<S>`].
pub(crate) struct HeadlessSharedWindows<S: 'static> {
    shared: Arc<crate::app::Shared<S>>,
    woken: Arc<AtomicBool>,
    defaults: SharedWindowDefaults,
    turn_scope: Option<crate::app::TurnScope<S>>,
    revision: u64,
    focused_window: Option<String>,
    windows: Vec<HeadlessSecondaryWindow<S>>,
}

impl<S: 'static> Drop for HeadlessSharedWindows<S> {
    fn drop(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        self.shared.close_shared_windows();
    }
}

impl<S: 'static> HeadlessSharedWindows<S> {
    fn new(
        shared: Arc<crate::app::Shared<S>>,
        woken: Arc<AtomicBool>,
        defaults: SharedWindowDefaults,
        turn_scope: Option<crate::app::TurnScope<S>>,
    ) -> Self {
        Self {
            shared,
            woken,
            defaults,
            turn_scope,
            revision: 0,
            focused_window: None,
            windows: Vec::new(),
        }
    }

    #[inline]
    fn note_primary_mutated(&mut self) {
        self.revision = self.revision.wrapping_add(1);
    }

    fn open_index(&self, key: &str) -> Option<usize> {
        self.windows.iter().position(|w| !w.hidden && w.key == key)
    }

    fn has_key(&self, key: &str) -> bool {
        self.windows.iter().any(|w| w.key == key)
    }

    fn push_spec(
        &mut self,
        primary_key: &str,
        env: Env,
        spec: SharedWindowSpec<S>,
        handle: WindowHandle,
    ) -> bool {
        if spec.key.is_empty() || spec.key == primary_key || self.has_key(&spec.key) {
            #[cfg(debug_assertions)]
            eprintln!("rune: skipping invalid or duplicate shared window key {:?}", spec.key);
            return false;
        }
        let win = HeadlessSecondaryWindow::from_spec(
            spec,
            handle,
            &self.defaults,
            self.turn_scope,
            env,
            self.revision,
        );
        self.windows.push(win);
        true
    }
}

struct HeadlessSecondaryWindow<S: 'static> {
    key: String,
    core: RuntimeCore,
    poll: Option<fn(&mut S, f64, &mut Tx) -> bool>,
    on_key: Option<fn(&mut S, &KeyEvent, &mut Tx) -> bool>,
    hooks: RuntimeHooks<S>,
    on_close_request: Option<fn(&mut S, &mut Tx) -> CloseResponse>,
    on_close: Option<fn(&mut S, &mut Tx)>,
    keep_running: bool,
    hidden: bool,
    seen_revision: u64,
    handle: WindowHandle,
}

impl<S: 'static> HeadlessSecondaryWindow<S> {
    fn from_spec(
        spec: SharedWindowSpec<S>,
        handle: WindowHandle,
        defaults: &SharedWindowDefaults,
        turn_scope: Option<crate::app::TurnScope<S>>,
        env: Env,
        revision: u64,
    ) -> Self {
        let size = spec
            .options
            .physical_size
            .map(|(w, h)| (w as f32 / env.scale, h as f32 / env.scale))
            .unwrap_or(spec.size);
        let (mut core, mut hooks) = shared_window_parts(
            &spec,
            defaults,
            turn_scope,
            size,
            env,
            Arc::new(|| {}),
            None,
            false,
        );
        core.headless_chrome(spec.chrome, spec.titlebar, spec.options.borderless);
        core.transparent = spec.options.transparent;
        core.host.set_fit_height(spec.fit_content_height);
        core.host.set_color_scheme(spec.color_scheme);
        core.host.set_resize_anchor(spec.resize_anchor);
        if let Some(pos) = spec.options.position {
            core.set_window_pixels(Some(pos));
        }
        let hidden = !spec.options.visible;
        if hidden {
            core.frame.live.set_visible(false);
        }
        hooks.shared_windows = Some(Box::new(HeadlessSharedState::Secondary { mutated: false }));
        Self {
            key: spec.key,
            core,
            poll: spec.poll,
            on_key: spec.on_key,
            hooks,
            on_close_request: spec.on_close_request,
            on_close: spec.on_close,
            keep_running: spec.keep_running,
            hidden,
            seen_revision: revision,
            handle,
        }
    }

    fn reset_mutated(&mut self) {
        if let Some(HeadlessSharedState::Secondary { mutated }) = self.hooks.shared_windows.as_deref_mut() {
            *mutated = false;
        }
    }

    fn take_mutated(&mut self) -> bool {
        if let Some(HeadlessSharedState::Secondary { mutated }) = self.hooks.shared_windows.as_deref_mut() {
            std::mem::replace(mutated, false)
        } else {
            false
        }
    }
}

/// Unwind-safe guard lending `rt.state` into `host.windows[idx]` by swapping non-state parts in
/// place, syncing shared revisions on entry and exit.
struct WindowSwapGuard<'a, S: 'static> {
    rt: &'a mut Runtime<S>,
    host: Option<Box<HeadlessSharedState<S>>>,
    idx: usize,
}

impl<'a, S: 'static> WindowSwapGuard<'a, S> {
    fn enter(rt: &'a mut Runtime<S>, idx: usize, sync_revision: bool) -> Self {
        let Some(mut boxed) = rt.hooks.shared_windows.take() else {
            unreachable!("headless shared window host missing");
        };
        if let HeadlessSharedState::Host(host) = &mut *boxed {
            let win = &mut host.windows[idx];
            if sync_revision && win.seen_revision != host.revision {
                win.seen_revision = host.revision;
                win.core.commit.dirty = true;
            }
            win.reset_mutated();
            rt.swap_parts(&mut win.core, &mut win.poll, &mut win.on_key, &mut win.hooks);
        } else {
            unreachable!("WindowSwapGuard::enter requires HeadlessSharedState::Host");
        }
        Self { rt, host: Some(boxed), idx }
    }
}

impl<S: 'static> Drop for WindowSwapGuard<'_, S> {
    fn drop(&mut self) {
        if let Some(mut boxed) = self.host.take() {
            if let HeadlessSharedState::Host(host) = &mut *boxed {
                let win = &mut host.windows[self.idx];
                self.rt.swap_parts(&mut win.core, &mut win.poll, &mut win.on_key, &mut win.hooks);
                if win.take_mutated() {
                    host.revision = host.revision.wrapping_add(1);
                    win.seen_revision = host.revision;
                    self.rt.core_mut().commit.dirty = true;
                }
            }
            self.rt.hooks.shared_windows = Some(boxed);
        }
    }
}

impl<S: 'static> Runtime<S> {
    /// Attaches headless `AppHandle` delivery and shared-window hosting to a primary runtime built
    /// by [`App::headless_runtime`](crate::App::headless_runtime) and materializes any startup
    /// [`App::shared_window`](crate::App::shared_window) or
    /// [`AppHandle::open_shared_window`](crate::AppHandle::open_shared_window) specs.
    pub(crate) fn attach_headless_shared_windows(
        &mut self,
        shared: Arc<crate::app::Shared<S>>,
        woken: Arc<AtomicBool>,
        defaults: SharedWindowDefaults,
        env: Env,
        startup: Vec<(SharedWindowSpec<S>, WindowHandle)>,
    ) {
        let primary_key = self.core().window_key().unwrap_or("main").to_owned();
        let mut host = HeadlessSharedWindows::new(shared, woken, defaults, self.hooks.turn_scope);
        for (spec, handle) in startup {
            host.push_spec(&primary_key, env, spec, handle);
        }
        self.hooks.shared_windows = Some(Box::new(HeadlessSharedState::Host(host)));
        self.drain_headless_shared_windows();
    }

    /// Fast inline guard draining queued `AppHandle` updates and wake requests on a headless
    /// primary runtime before a frame runs. Zero-cost when no headless host is attached.
    #[inline(always)]
    pub(crate) fn drain_headless_handle_updates(&mut self) {
        if self.hooks.shared_windows.is_some() {
            self.drain_headless_handle_updates_cold();
        }
    }

    #[cfg(test)]
    pub(crate) fn headless_handle_woken(&self) -> bool {
        self.headless_host()
            .is_some_and(|host| host.woken.load(Ordering::Acquire))
    }

    /// Keys of currently open secondary shared windows attached to this headless runtime (from
    /// [`App::shared_window`](crate::App::shared_window),
    /// [`Tx::open_shared_window`](crate::Tx::open_shared_window), or
    /// [`AppHandle::open_shared_window`](crate::AppHandle::open_shared_window)), in open order.
    ///
    /// Closed or hidden secondary windows are excluded. Always empty for a standalone
    /// [`Runtime::new`] without shared windows.
    pub fn shared_window_keys(&self) -> Vec<&str> {
        match self.hooks.shared_windows.as_deref() {
            Some(HeadlessSharedState::Host(host)) => host
                .windows
                .iter()
                .filter(|w| !w.hidden)
                .map(|w| w.key.as_str())
                .collect(),
            _ => Vec::new(),
        }
    }

    /// Key of the currently focused open window across the primary window and attached secondary
    /// shared windows, or `None` when no open window holds focus.
    ///
    /// Updated by [`Runtime::window_focus`], [`Tx::focus_window`], and [`WindowHandle::focus`] on
    /// runtimes built by [`App::headless_runtime`](crate::App::headless_runtime). For a standalone
    /// [`Runtime::new`] without shared windows, returns [`Self::window_key`] while
    /// [`Self::window_focused`] is `true`.
    pub fn focused_window_key(&self) -> Option<&str> {
        let Some(host) = self.headless_host() else { return self.window_focused().then(|| self.window_key()).flatten() };
        let primary_key = self.core().window_key().unwrap_or("main");
        let primary_ok = !self.window_closed() && !self.quitted() && self.core().live_visible() && self.window_focused();
        if let Some(key) = host.focused_window.as_deref() {
            if key == primary_key && primary_ok { return Some(primary_key); }
            if let Some(w) = host.windows.iter().find(|w| !w.hidden && w.key == key && w.core.host.window_focused == Some(true)) { return Some(w.key.as_str()); }
        }
        host.windows.iter().find(|w| !w.hidden && w.core.host.window_focused == Some(true)).map(|w| w.key.as_str()).or_else(|| primary_ok.then_some(primary_key))
    }

    /// Drives the open secondary shared window keyed `key` as a plain `&mut Runtime<S>` borrowing
    /// `self.state`.
    ///
    /// Before calling `f`, pending shared-state revisions from other windows mark `key`'s view
    /// dirty. After `f` returns, peers (including the primary window) are marked dirty only when
    /// a non-`local_only` mutation occurred during `f` (honoring [`Tx::local_only`],
    /// [`El::local_only`](crate::El::local_only), [`Tx::live_only`], and pure-local focus/hover
    /// interactions), and any [`Tx::open_shared_window`], [`Tx::focus_window`], or
    /// [`Tx::close_window`] requests queued during `f` are drained immediately.
    ///
    /// Returns `None` when no open secondary shared window with `key` exists.
    pub fn with_window<R>(&mut self, key: &str, f: impl FnOnce(&mut Runtime<S>) -> R) -> Option<R> {
        self.drain_headless_shared_windows();
        let idx = self.headless_host()?.open_index(key)?;
        let was_focused = self.headless_host()?.windows[idx].core.host.window_focused == Some(true);
        let out = self.with_secondary_index(idx, true, f);
        let now_focused = self.headless_host().and_then(|h| h.windows.get(idx)).is_some_and(|w| w.core.host.window_focused == Some(true));
        if was_focused != now_focused { self.sync_headless_focus(Some(idx), now_focused); }
        self.drain_headless_shared_windows();
        Some(out)
    }

    /// Requests closing the open secondary shared window keyed `key` as if the user clicked its
    /// close button.
    ///
    /// Runs [`SharedWindowSpec::on_close_request`](crate::SharedWindowSpec::on_close_request) in
    /// that window's context (so [`Tx::window_key`] reports `Some(key)`). When allowed (or when no
    /// close-request hook is set), runs
    /// [`SharedWindowSpec::on_close`](crate::SharedWindowSpec::on_close), closes or hides the
    /// window according to [`SharedWindowSpec::keep_running`](crate::SharedWindowSpec::keep_running),
    /// and returns `true`. Returns `false` when vetoed with [`CloseResponse::Defer`] (unless the
    /// hook itself called [`Tx::close_window`]) or when no open secondary window has `key`.
    pub fn request_close_window(&mut self, key: &str) -> bool {
        self.drain_headless_shared_windows();
        let Some(idx) = self.headless_host().and_then(|h| h.open_index(key)) else {
            return false;
        };
        let closed = self.request_close_by_index(idx);
        self.drain_headless_shared_windows();
        closed
    }

    /// Fast inline guard keeping headless multi-window focus mutually exclusive when the primary
    /// window's focus changes. Zero-cost when no headless shared-window host is attached.
    #[inline(always)]
    pub(crate) fn sync_headless_primary_focus(&mut self, focused: bool) {
        if self.hooks.shared_windows.is_some() { self.sync_headless_focus(None, focused); }
    }

    /// Fast inline guard draining headless shared-window opens, closes, focus, and handle requests.
    /// Zero-cost when `self` has no headless shared-window host attached.
    #[inline(always)]
    pub(crate) fn drain_headless_shared_windows(&mut self) {
        if self.hooks.shared_windows.is_some() {
            self.drain_headless_shared_windows_cold();
        }
    }

    fn headless_host(&self) -> Option<&HeadlessSharedWindows<S>> {
        match self.hooks.shared_windows.as_deref() {
            Some(HeadlessSharedState::Host(host)) => Some(host),
            _ => None,
        }
    }

    fn headless_host_mut(&mut self) -> Option<&mut HeadlessSharedWindows<S>> {
        match self.hooks.shared_windows.as_deref_mut() {
            Some(HeadlessSharedState::Host(host)) => Some(host),
            _ => None,
        }
    }

    fn with_secondary_index<R>(&mut self, idx: usize, sync_revision: bool, f: impl FnOnce(&mut Runtime<S>) -> R) -> R {
        let guard = WindowSwapGuard::enter(self, idx, sync_revision);
        f(guard.rt)
    }

    fn drain_headless_handle_updates_cold(&mut self) {
        let Some(shared) = self.headless_host().and_then(|host| {
            host.woken
                .swap(false, Ordering::AcqRel)
                .then(|| Arc::clone(&host.shared))
        }) else {
            return;
        };
        for f in shared.take_updates() {
            self.update_if(f);
        }
        if shared.core.take_window().woken {
            self.core_mut().cancel_timer_frame();
        }
    }

    fn drain_headless_shared_windows_cold(&mut self) {
        if !matches!(self.hooks.shared_windows.as_deref(), Some(HeadlessSharedState::Host(_))) {
            return;
        }
        for _ in 0..MAX_DRAIN_PASSES {
            let mut changed = false;
            changed |= self.drain_pending_shared_opens();
            changed |= self.drain_secondary_handles();
            changed |= self.drain_secondary_shell_requests();
            changed |= self.drain_pending_focus_window();
            if !changed {
                break;
            }
        }
    }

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
        let primary_key = self.core().window_key().unwrap_or("main").to_owned();
        let env = self.core().env;
        let mut added = false;
        for (spec, handle) in from_handle {
            let Some(host) = self.headless_host_mut() else { break };
            added |= host.push_spec(&primary_key, env, spec, handle);
        }
        for req in pending {
            let Some(boxed) = req.take() else { continue };
            let (spec, handle) = match boxed.downcast::<(SharedWindowSpec<S>, WindowHandle)>() {
                Ok(pair) => *pair,
                Err(_) => {
                    #[cfg(debug_assertions)]
                    eprintln!(
                        "rune: Tx::open_shared_window state type mismatch (expected {})",
                        std::any::type_name::<S>()
                    );
                    continue;
                }
            };
            let Some(host) = self.headless_host_mut() else { break };
            added |= host.push_spec(&primary_key, env, spec, handle);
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
            if win.core.host.window_focused == Some(true) {
                win.core.host.window_focused = Some(false);
            }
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
    pub(super) fn close_all_secondary_windows(&mut self) {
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
        let (pending_opens, pending_focus, quit_req, keep_running) = {
            let Some(host) = self.headless_host_mut() else { return (true, false) };
            let win = &mut host.windows[idx];
            let pending = std::mem::take(&mut win.core.host.pending_shared_windows);
            let focus = win.core.host.pending_focus_window.take();
            let quit = match win.core.shell_request.take() {
                Some(q @ (Shell::Quit | Shell::Relaunch)) => Some(q),
                _ => None,
            };
            let _ = win.core.take_user_close_request();
            (pending, focus, quit, win.keep_running)
        };
        if !pending_opens.is_empty() {
            self.core_mut().host.pending_shared_windows.extend(pending_opens);
        }
        if let Some((order, key)) = pending_focus {
            self.core_mut().host.queue_focus_window(order, key);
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

    fn sync_headless_focus(&mut self, secondary: Option<usize>, focused: bool) {
        let key = match secondary {
            None if self.headless_host().is_some() => self.core().window_key().unwrap_or("main").to_owned(),
            Some(idx) => match self.headless_host().and_then(|h| h.windows.get(idx)) {
                Some(w) => w.key.clone(),
                None => return,
            },
            None => return,
        };
        if focused {
            self.blur_other_headless_windows(secondary);
            if let Some(host) = self.headless_host_mut() { host.focused_window = Some(key); }
        } else if let Some(host) = self.headless_host_mut() && host.focused_window.as_deref() == Some(key.as_str()) {
            host.focused_window = None;
        }
    }

    fn blur_other_headless_windows(&mut self, keep_secondary: Option<usize>) -> bool {
        let mut changed = false;
        if keep_secondary.is_some() && !self.window_closed() && !self.quitted() && self.window_focused() {
            changed |= self.with_scoped_driver(|core, app| core.window_focus(app, false));
        }
        let len = self.headless_host().map_or(0, |h| h.windows.len());
        for i in 0..len {
            if keep_secondary == Some(i) { continue; }
            if self.headless_host().and_then(|h| h.windows.get(i)).is_some_and(|w| !w.hidden && w.core.host.window_focused == Some(true)) {
                changed |= self.with_secondary_index(i, true, |w| w.with_scoped_driver(|core, app| core.window_focus(app, false)));
            }
        }
        changed
    }

    fn drain_pending_focus_window(&mut self) -> bool {
        let mut latest = self.core_mut().host.pending_focus_window.take();
        if let Some(host) = self.headless_host_mut() {
            for win in &mut host.windows {
                if let Some((order, key)) = win.core.host.pending_focus_window.take()
                    && latest.as_ref().is_none_or(|(prev, _)| order >= *prev)
                {
                    latest = Some((order, key));
                }
            }
        }
        latest.is_some_and(|(_, key)| self.focus_headless_window(&key))
    }

    fn focus_headless_window(&mut self, key: &str) -> bool {
        if key.is_empty() { return false; }
        let target = if key == self.core().window_key().unwrap_or("main") {
            if self.window_closed() || self.quitted() || !self.core().live_visible() { return false; }
            None
        } else {
            Some(match self.headless_host().and_then(|h| h.open_index(key)) {
                Some(idx) => idx,
                None => return false,
            })
        };
        let mut changed = self.blur_other_headless_windows(target);
        match target {
            None if !self.window_focused() => changed |= self.with_scoped_driver(|core, app| core.window_focus(app, true)),
            Some(idx) if self.headless_host().and_then(|h| h.windows.get(idx)).is_some_and(|w| !w.hidden && w.core.host.window_focused != Some(true)) => {
                changed |= self.with_secondary_index(idx, true, |w| w.with_scoped_driver(|core, app| core.window_focus(app, true)));
            }
            _ => {}
        }
        if let Some(host) = self.headless_host_mut() { host.focused_window = Some(key.to_owned()); }
        changed
    }
}

#[cfg(test)]
#[path = "headless_focus_tests.rs"]
mod focus_tests;
#[cfg(test)]
#[path = "headless_handle_tests.rs"]
mod handle_tests;
#[cfg(test)]
#[path = "headless_tests.rs"]
mod tests;