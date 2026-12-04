//! Headless multi-window shared state for [`App::headless_runtime`](crate::App::headless_runtime).
//!
//! Keeps [`App::headless_runtime`](crate::App::headless_runtime) returning a plain [`Runtime<S>`]
//! with zero cost on single-window tests: secondary shared windows live behind an optional cold
//! box on [`RuntimeHooks<S>`]. [`Runtime::with_window`] lends `self.state` into a secondary
//! window's [`Runtime<S>`] in place (swapping its [`RuntimeCore`], `poll`, `on_key`, and hooks
//! with an unwind-safe guard), syncs pending peer revisions before the closure, and bumps peer
//! revisions afterward only when a non-`local_only` mutation occurred.

use std::sync::Arc;

use super::{SharedWindowDefaults, shared_window_parts};
use crate::app::WindowRequest;
use crate::el::Shell;
use crate::runtime::{Env, KeyEvent, Runtime, RuntimeCore, RuntimeHooks, Tx};
use crate::window::{Life, Sight, WakeEvent};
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
}

/// Secondary shared windows owned by a headless primary [`Runtime<S>`].
pub(crate) struct HeadlessSharedWindows<S: 'static> {
    defaults: SharedWindowDefaults,
    turn_scope: Option<crate::app::TurnScope<S>>,
    revision: u64,
    windows: Vec<HeadlessSecondaryWindow<S>>,
}

impl<S: 'static> HeadlessSharedWindows<S> {
    fn new(defaults: SharedWindowDefaults, turn_scope: Option<crate::app::TurnScope<S>>) -> Self {
        Self {
            defaults,
            turn_scope,
            revision: 0,
            windows: Vec::new(),
        }
    }

    #[inline]
    fn note_primary_mutated(&mut self) {
        self.revision = self.revision.wrapping_add(1);
    }

    fn open_index(&self, key: &str) -> Option<usize> {
        self.windows.iter().position(|w| w.life.shown() && w.key == key)
    }

    fn has_key(&self, key: &str) -> bool {
        self.windows.iter().any(|w| w.key == key)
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
    life: Life,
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
        let life = if spec.options.visible {
            Life::Shown { sight: Sight::Seen }
        } else {
            core.frame.live.set_visible(false);
            Life::Unopened
        };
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
            life,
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
    /// Attaches headless shared-window hosting to a primary runtime built by
    /// [`App::headless_runtime`](crate::App::headless_runtime) and materializes any startup
    /// [`App::shared_window`](crate::App::shared_window) specs.
    pub(crate) fn attach_headless_shared_windows(
        &mut self,
        defaults: SharedWindowDefaults,
        env: Env,
        startup: Vec<(SharedWindowSpec<S>, WindowHandle)>,
    ) {
        let primary_key = self.core().window_key().unwrap_or("main").to_owned();
        let mut host = HeadlessSharedWindows::new(defaults, self.hooks.turn_scope);
        for (spec, handle) in startup {
            if spec.key.is_empty() || spec.key == primary_key || host.has_key(&spec.key) {
                #[cfg(debug_assertions)]
                eprintln!("rune: skipping invalid or duplicate shared window key {:?}", spec.key);
                continue;
            }
            let win = HeadlessSecondaryWindow::from_spec(spec, handle, &host.defaults, host.turn_scope, env, host.revision);
            host.windows.push(win);
        }
        self.hooks.shared_windows = Some(Box::new(HeadlessSharedState::Host(host)));
        self.drain_headless_shared_windows();
    }

    /// Keys of currently open secondary shared windows attached to this headless runtime (from
    /// [`App::shared_window`](crate::App::shared_window) or
    /// [`Tx::open_shared_window`](crate::Tx::open_shared_window)), in open order.
    ///
    /// Closed or hidden secondary windows are excluded. Always empty for a standalone
    /// [`Runtime::new`] without shared windows.
    pub fn shared_window_keys(&self) -> Vec<&str> {
        match self.hooks.shared_windows.as_deref() {
            Some(HeadlessSharedState::Host(host)) => host
                .windows
                .iter()
                .filter(|w| w.life.shown())
                .map(|w| w.key.as_str())
                .collect(),
            _ => Vec::new(),
        }
    }

    /// Drives the open secondary shared window keyed `key` as a plain `&mut Runtime<S>` borrowing
    /// `self.state`.
    ///
    /// Before calling `f`, pending shared-state revisions from other windows mark `key`'s view
    /// dirty. After `f` returns, peers (including the primary window) are marked dirty only when
    /// a non-`local_only` mutation occurred during `f` (honoring [`Tx::local_only`],
    /// [`El::local_only`](crate::El::local_only), [`Tx::live_only`], and pure-local focus/hover
    /// interactions), and any [`Tx::open_shared_window`] or [`Tx::close_window`] requests queued
    /// during `f` are drained immediately.
    ///
    /// Returns `None` when no open secondary shared window with `key` exists.
    pub fn with_window<R>(&mut self, key: &str, f: impl FnOnce(&mut Runtime<S>) -> R) -> Option<R> {
        self.drain_headless_shared_windows();
        let idx = self.headless_host()?.open_index(key)?;
        let out = self.with_secondary_index(idx, true, f);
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

    /// Fast inline guard draining headless shared-window opens, closes, and handle requests.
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

    fn drain_headless_shared_windows_cold(&mut self) {
        if !matches!(self.hooks.shared_windows.as_deref(), Some(HeadlessSharedState::Host(_))) {
            return;
        }
        for _ in 0..MAX_DRAIN_PASSES {
            let mut changed = false;
            changed |= self.drain_pending_shared_opens();
            changed |= self.drain_secondary_handles();
            changed |= self.drain_secondary_shell_requests();
            if !changed {
                break;
            }
        }
    }

    fn drain_pending_shared_opens(&mut self) -> bool {
        let mut pending = std::mem::take(&mut self.core_mut().host.pending_shared_windows);
        if let Some(host) = self.headless_host_mut() {
            for win in &mut host.windows {
                if !win.core.host.pending_shared_windows.is_empty() {
                    pending.extend(std::mem::take(&mut win.core.host.pending_shared_windows));
                }
            }
        }
        if pending.is_empty() {
            return false;
        }
        let primary_key = self.core().window_key().unwrap_or("main").to_owned();
        let env = self.core().env;
        let mut added = false;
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
            if spec.key.is_empty() || spec.key == primary_key || host.has_key(&spec.key) {
                #[cfg(debug_assertions)]
                eprintln!("rune: skipping invalid or duplicate shared window key {:?}", spec.key);
                continue;
            }
            let win = HeadlessSecondaryWindow::from_spec(spec, handle, &host.defaults, host.turn_scope, env, host.revision);
            host.windows.push(win);
            added = true;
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
                    WakeEvent::Frame(_, req) => {
                        if let Some(size) = req.size
                            && let Some(host) = self.headless_host_mut()
                        {
                            let scale = host.windows[i].core.window_scale();
                            host.windows[i].core.set_viewport(size, scale);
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
            let (shown, shell, user_close) = {
                let Some(host) = self.headless_host_mut() else { break };
                if i >= host.windows.len() {
                    break;
                }
                let win = &mut host.windows[i];
                if win.life.shown() {
                    (true, win.core.shell_request.take(), win.core.take_user_close_request())
                } else {
                    (false, None, false)
                }
            };
            if !shown {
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
        {
            let Some(host) = self.headless_host_mut() else { return false };
            let win = &mut host.windows[idx];
            if win.life.shown() || !win.life.show() {
                return false;
            }
            win.core.settle_reveal();
        }
        self.with_secondary_index(idx, true, |w| {
            w.set_live_visible(true);
        });
        true
    }

    fn hide_secondary_by_index(&mut self, idx: usize) -> bool {
        {
            let Some(host) = self.headless_host() else { return false };
            if !host.windows[idx].life.shown() {
                return false;
            }
        }
        self.with_secondary_index(idx, false, |w| {
            w.keys_lost();
            w.cancel_popups();
            w.cancel_file_dialogs();
            w.cancel_pointer();
            w.set_live_visible(false);
        });
        if let Some(host) = self.headless_host_mut() {
            host.windows[idx].life.hide(crate::platform::reopen::stamp);
        }
        true
    }

    fn request_close_by_index(&mut self, idx: usize) -> bool {
        let on_close_request = {
            let Some(host) = self.headless_host() else { return false };
            if !host.windows[idx].life.shown() {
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

    /// Closes a secondary window: runs `on_close`, hides it, rescues any queued opens or quit
    /// requests, and drops it unless `keep_running` is set. Returns `(closed, removed)`.
    fn close_secondary_by_index(&mut self, idx: usize) -> (bool, bool) {
        let (on_close, shown, keep_running) = {
            let Some(host) = self.headless_host() else { return (false, false) };
            let win = &host.windows[idx];
            if !win.life.closes(win.keep_running, true) {
                return (false, false);
            }
            (win.on_close, win.life.shown(), win.keep_running)
        };
        if let Some(f) = on_close {
            self.with_secondary_index(idx, true, |w| {
                w.update(f);
            });
        }
        if shown {
            self.hide_secondary_by_index(idx);
        } else if !keep_running {
            // A hidden or never-shown window has no frame to hide, but closing it still answers
            // any pop-up or file dialog it left open.
            self.with_secondary_index(idx, false, |w| {
                w.cancel_popups();
                w.cancel_file_dialogs();
            });
        }
        if !keep_running {
            if let Some(host) = self.headless_host_mut() {
                host.windows[idx].life.finish();
            }
        }
        let (pending_opens, quit_req) = {
            let Some(host) = self.headless_host_mut() else { return (true, false) };
            let win = &mut host.windows[idx];
            let pending = std::mem::take(&mut win.core.host.pending_shared_windows);
            let quit = match win.core.shell_request.take() {
                Some(q @ (Shell::Quit | Shell::Relaunch)) => Some(q),
                _ => None,
            };
            let _ = win.core.take_user_close_request();
            (pending, quit)
        };
        if !pending_opens.is_empty() {
            self.core_mut().host.pending_shared_windows.extend(pending_opens);
        }
        if let Some(q) = quit_req {
            self.shell_request = self.shell_request.max(Some(q));
        }
        if !keep_running {
            if let Some(host) = self.headless_host_mut() {
                host.windows.remove(idx);
            }
            (true, true)
        } else {
            (true, false)
        }
    }
}

#[cfg(test)]
mod life_tests {
    use crate::{App, AppSpec, Cx, El, Env, SharedWindowSpec, Tx, WindowOptions, el};

    fn view(_: &(), _: &mut Cx<()>) -> El { el() }

    fn app() -> App<()> {
        App::new(AppSpec::new("Main", (100.0, 100.0), || (), |_: &(), _: &mut Cx<()>| el()))
    }

    #[test]
    fn hidden_secondary_window_is_unopened_until_its_handle_shows_it() {
        let mut app = app();
        let handle = app.shared_window(
            SharedWindowSpec::new("panel", "Panel", (80.0, 60.0), view)
                .options(WindowOptions { visible: false, ..Default::default() }),
        );
        let mut rt = app.headless_runtime((100.0, 100.0), Env::new(true, 1.0));

        {
            let host = rt.headless_host().expect("headless host");
            assert_eq!(host.windows[0].life, crate::window::Life::Unopened);
        }
        assert!(rt.shared_window_keys().is_empty());
        assert!(!rt.request_close_window("panel"), "a window that never opened has nothing to close");

        handle.open();
        rt.frame(0.0);
        assert_eq!(rt.shared_window_keys(), ["panel"]);
        let host = rt.headless_host().unwrap();
        assert_eq!(
            host.windows[0].life,
            crate::window::Life::Shown { sight: crate::window::Sight::Seen },
        );
    }

    #[test]
    fn keep_running_close_hides_its_life_instead_of_finishing() {
        let mut app = app();
        let handle = app.shared_window(
            SharedWindowSpec::new("palette", "Palette", (80.0, 60.0), view).keep_running(),
        );
        let mut rt = app.headless_runtime((100.0, 100.0), Env::new(true, 1.0));
        assert_eq!(rt.shared_window_keys(), ["palette"]);

        assert!(rt.request_close_window("palette"));
        assert!(rt.shared_window_keys().is_empty());
        {
            let host = rt.headless_host().unwrap();
            assert!(matches!(host.windows[0].life, crate::window::Life::Hidden { .. }));
        }
        assert!(!rt.request_close_window("palette"), "hidden keep_running window does not close twice");

        handle.open();
        rt.frame(0.0);
        assert_eq!(rt.shared_window_keys(), ["palette"]);
        let host = rt.headless_host().unwrap();
        assert!(host.windows[0].life.shown());
    }

    #[test]
    fn hidden_non_keep_running_window_still_closes_and_runs_on_close() {
        #[derive(Default)]
        struct State { closes: u32 }
        fn on_close(s: &mut State, _: &mut Tx) { s.closes += 1; }
        let mut app = App::new(AppSpec::new("Main", (100.0, 100.0), || State::default(), |_: &State, _: &mut Cx<State>| el()));
        let handle = app.shared_window(
            SharedWindowSpec::new("doc", "Doc", (80.0, 60.0), |_: &State, _: &mut Cx<State>| el())
                .on_close(on_close),
        );
        let mut rt = app.headless_runtime((100.0, 100.0), Env::new(true, 1.0));
        assert_eq!(rt.shared_window_keys(), ["doc"]);

        handle.hide();
        rt.frame(0.0);
        assert!(rt.shared_window_keys().is_empty());
        assert_eq!(rt.state.closes, 0);

        handle.close();
        rt.frame(0.0);
        rt.frame(0.0);
        assert_eq!(rt.state.closes, 1, "a hidden non-keep_running window still runs on_close");
        assert!(rt.shared_window_keys().is_empty());
        assert!(rt.with_window("doc", |_| ()).is_none());
    }
}

#[cfg(test)]
#[path = "headless_tests.rs"]
mod tests;