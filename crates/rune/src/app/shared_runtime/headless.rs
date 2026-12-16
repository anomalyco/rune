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

use super::SharedWindowDefaults;
use crate::runtime::shared_state::shared_window_parts;
use crate::runtime::{Env, Runtime, RuntimeCore, RuntimeHooks};
use crate::{CloseResponse, KeyEvent, SharedWindowSpec, Tx, WindowHandle};
pub(crate) use secondary::HeadlessSecondaryExt;
pub(super) use secondary::HeadlessSecondaryOps;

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

    #[allow(clippy::too_many_arguments)]
    fn push_spec(
        &mut self,
        primary_key: &str,
        primary_open: bool,
        env: Env,
        initial_network: crate::NetworkStatus,
        initial_virtual_wall: Option<crate::time::SystemTime>,
        spec: SharedWindowSpec<S>,
        handle: WindowHandle,
    ) -> bool {
        if spec.key.is_empty() {
            let reason = "empty window key".to_owned();
            #[cfg(debug_assertions)]
            eprintln!("rune: {reason}");
            handle.mark_closed(Some(reason));
            return false;
        }
        if (primary_open && spec.key == primary_key) || self.has_key(&spec.key) {
            let reason = format!("a window keyed {:?} is already open", spec.key);
            #[cfg(debug_assertions)]
            eprintln!("rune: {reason}");
            handle.mark_closed(Some(reason));
            return false;
        }
        let win = HeadlessSecondaryWindow::from_spec(
            spec,
            handle,
            &self.defaults,
            self.turn_scope,
            env,
            self.revision,
            initial_network,
            initial_virtual_wall,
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
    #[allow(clippy::too_many_arguments)]
    fn from_spec(
        spec: SharedWindowSpec<S>,
        handle: WindowHandle,
        defaults: &SharedWindowDefaults,
        turn_scope: Option<crate::app::TurnScope<S>>,
        env: Env,
        revision: u64,
        initial_network: crate::NetworkStatus,
        initial_virtual_wall: Option<crate::time::SystemTime>,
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
        let _ = core.sync_network_status(initial_network);
        if let Some(at) = initial_virtual_wall {
            core.set_wall_time_core(at);
        }
        let hidden = !spec.options.visible;
        if hidden {
            core.set_live_lane_visible(false);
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

/// Host-side implementation of headless shared-window operations, forwarded from inherent
/// `Runtime<S>` methods in `crate::runtime::api::host_ext`.
pub(crate) trait HeadlessSharedExt<S: 'static> {
    fn attach_headless_shared_windows(
        &mut self,
        shared: Arc<crate::app::Shared<S>>,
        woken: Arc<AtomicBool>,
        defaults: SharedWindowDefaults,
        env: Env,
        startup: Vec<(SharedWindowSpec<S>, WindowHandle)>,
    );
    fn drain_headless_handle_updates(&mut self);
    #[cfg(test)]
    fn headless_handle_woken(&self) -> bool;
    fn shared_window_keys(&self) -> Vec<&str>;
    fn focused_window_key(&self) -> Option<&str>;
    fn with_window<R>(&mut self, key: &str, f: impl FnOnce(&mut Runtime<S>) -> R) -> Option<R>;
    fn request_close_window(&mut self, key: &str) -> bool;
    fn sync_headless_primary_focus(&mut self, focused: bool);
    fn close_headless_shared_window_queue(&self);
    fn drain_headless_shared_windows(&mut self);
}

pub(super) trait HeadlessSharedPriv<S: 'static> {
    fn headless_host(&self) -> Option<&HeadlessSharedWindows<S>>;
    fn headless_host_mut(&mut self) -> Option<&mut HeadlessSharedWindows<S>>;
    fn with_secondary_index<R>(
        &mut self,
        idx: usize,
        sync_revision: bool,
        f: impl FnOnce(&mut Runtime<S>) -> R,
    ) -> R;
    fn drain_headless_handle_updates_cold(&mut self);
    fn drain_headless_shared_windows_cold(&mut self);
    fn sync_headless_focus(&mut self, secondary: Option<usize>, focused: bool);
    fn blur_other_headless_windows(&mut self, keep_secondary: Option<usize>) -> bool;
    fn drain_pending_focus_window(&mut self) -> bool;
    fn focus_headless_window(&mut self, key: &str) -> bool;
}

impl<S: 'static> HeadlessSharedExt<S> for Runtime<S> {
    /// Attaches headless `AppHandle` delivery and shared-window hosting to a primary runtime built
    /// by [`App::headless_runtime`](crate::App::headless_runtime) and materializes any startup
    /// [`App::shared_window`](crate::App::shared_window) or
    /// [`AppHandle::open_shared_window`](crate::AppHandle::open_shared_window) specs.
    fn attach_headless_shared_windows(
        &mut self,
        shared: Arc<crate::app::Shared<S>>,
        woken: Arc<AtomicBool>,
        defaults: SharedWindowDefaults,
        env: Env,
        startup: Vec<(SharedWindowSpec<S>, WindowHandle)>,
    ) {
        let primary_key = self.core().window_key().unwrap_or("main").to_owned();
        let primary_open = !self.window_closed();
        let initial_network = self.network_status();
        let initial_virtual_wall = self.core().virtual_wall_now();
        let mut host = HeadlessSharedWindows::new(shared, woken, defaults, self.hooks.turn_scope);
        for (spec, handle) in startup {
            host.push_spec(
                &primary_key,
                primary_open,
                env,
                initial_network,
                initial_virtual_wall,
                spec,
                handle,
            );
        }
        self.hooks.shared_windows = Some(Box::new(HeadlessSharedState::Host(host)));
        self.drain_headless_shared_windows();
    }

    /// Fast inline guard draining queued `AppHandle` updates and wake requests on a headless
    /// primary runtime before a frame runs. Zero-cost when no headless host is attached.
    #[inline(always)]
    fn drain_headless_handle_updates(&mut self) {
        if self.hooks.shared_windows.is_some() {
            self.drain_headless_handle_updates_cold();
        }
    }

    #[cfg(test)]
    fn headless_handle_woken(&self) -> bool {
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
    fn shared_window_keys(&self) -> Vec<&str> {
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
    fn focused_window_key(&self) -> Option<&str> {
        let Some(host) = self.headless_host() else { return self.window_focused().then(|| self.window_key()).flatten() };
        let primary_key = self.core().window_key().unwrap_or("main");
        let primary_ok = !self.window_closed() && !self.quitted() && self.core().live_visible() && self.window_focused();
        if let Some(key) = host.focused_window.as_deref() {
            if key == primary_key && primary_ok { return Some(primary_key); }
            if let Some(w) = host.windows.iter().find(|w| !w.hidden && w.key == key && w.core.is_window_focused()) { return Some(w.key.as_str()); }
        }
        host.windows.iter().find(|w| !w.hidden && w.core.is_window_focused()).map(|w| w.key.as_str()).or_else(|| primary_ok.then_some(primary_key))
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
    fn with_window<R>(&mut self, key: &str, f: impl FnOnce(&mut Runtime<S>) -> R) -> Option<R> {
        self.drain_headless_shared_windows();
        let idx = self.headless_host()?.open_index(key)?;
        let was_focused = self.headless_host()?.windows[idx].core.is_window_focused();
        let out = self.with_secondary_index(idx, true, f);
        let now_focused = self.headless_host().and_then(|h| h.windows.get(idx)).is_some_and(|w| w.core.is_window_focused());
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
    fn request_close_window(&mut self, key: &str) -> bool {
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
    fn sync_headless_primary_focus(&mut self, focused: bool) {
        if self.hooks.shared_windows.is_some() { self.sync_headless_focus(None, focused); }
    }

    /// Closes the headless `AppHandle` shared-window open queue so any queued or subsequent
    /// [`AppHandle::open_shared_window`](crate::AppHandle::open_shared_window) calls fail
    /// immediately with `"parent window is closed"`.
    fn close_headless_shared_window_queue(&self) {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(host) = self.headless_host() {
            host.shared.close_shared_windows();
        }
    }

    /// Fast inline guard draining headless shared-window opens, closes, focus, and handle requests.
    /// Zero-cost when `self` has no headless shared-window host attached.
    #[inline(always)]
    fn drain_headless_shared_windows(&mut self) {
        if self.hooks.shared_windows.is_some() {
            self.drain_headless_shared_windows_cold();
        }
    }
}

impl<S: 'static> HeadlessSharedPriv<S> for Runtime<S> {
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
        shared.menus.sync_app_menu_title(self.core_mut());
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
            if self.headless_host().and_then(|h| h.windows.get(i)).is_some_and(|w| !w.hidden && w.core.is_window_focused()) {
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
            Some(idx) if self.headless_host().and_then(|h| h.windows.get(idx)).is_some_and(|w| !w.hidden && !w.core.is_window_focused()) => {
                changed |= self.with_secondary_index(idx, true, |w| w.with_scoped_driver(|core, app| core.window_focus(app, true)));
            }
            _ => {}
        }
        if let Some(host) = self.headless_host_mut() { host.focused_window = Some(key.to_owned()); }
        changed
    }
}

mod secondary;

#[cfg(test)]
#[path = "headless_focus_tests.rs"]
mod focus_tests;
#[cfg(test)]
#[path = "headless_handle_tests.rs"]
mod handle_tests;
#[cfg(test)]
#[path = "headless_tests.rs"]
mod tests;
