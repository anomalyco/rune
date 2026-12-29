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
use super::window_parts::shared_window_parts;
use crate::runtime::driver::HeadlessSharedDriver;
use crate::runtime::{Env, Runtime, RuntimeCore, RuntimeHooks};
use crate::{CloseResponse, KeyEvent, SharedWindowSpec, Tx, WindowHandle};
use secondary::HeadlessSecondaryExt;
#[doc(hidden)] pub use secondary::HeadlessSecondaryOps;

/// Bound on chained open/close/handle drain passes within one turn.
#[doc(hidden)] pub const MAX_DRAIN_PASSES: usize = 8;

/// Cold attachment on [`RuntimeHooks<S>`] for headless shared secondary windows.
#[doc(hidden)] pub enum HeadlessSharedState<S: 'static> {
    /// Attached to the primary [`Runtime<S>`] built by [`App::headless_runtime`](crate::App::headless_runtime).
    Host(HeadlessSharedWindows<S>),
    /// Attached to a secondary shared window while lent into `&mut Runtime<S>` during
    /// [`Runtime::with_window`] or close/visibility hooks.
    Secondary { mutated: bool },
}

impl<S: 'static> HeadlessSharedState<S> {
    /// Builds the primary headless shared-window driver from an attached [`Runtime<S>`] and any
    /// startup [`SharedWindowSpec<S>`]s.
    #[doc(hidden)] pub fn new_host(
        rt: &Runtime<S>,
        shared: Arc<crate::app::Shared<S>>,
        woken: Arc<AtomicBool>,
        defaults: SharedWindowDefaults,
        env: Env,
        startup: Vec<(SharedWindowSpec<S>, WindowHandle)>,
    ) -> Self {
        let (primary_key, primary_open, initial_network, initial_virtual_wall) =
            primary_window_snapshot(rt.core(), rt.window_closed());
        let mut host = HeadlessSharedWindows::new(shared, woken, defaults, rt.hooks.turn_scope);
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
        Self::Host(host)
    }
}

impl<S: 'static> HeadlessSharedDriver<S> for HeadlessSharedState<S> {
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }

    #[inline]
    fn note_mutated(&mut self) {
        match self {
            Self::Host(host) => host.note_primary_mutated(),
            Self::Secondary { mutated } => *mutated = true,
        }
    }

    #[inline]
    fn is_secondary(&self) -> bool {
        matches!(self, Self::Secondary { .. })
    }

    fn drain_handle_updates(self: Box<Self>, rt: &mut Runtime<S>) {
        rt.hooks.shared_windows = Some(self);
        rt.drain_headless_handle_updates_cold();
    }

    fn handle_woken(&self) -> bool {
        match self {
            Self::Host(host) => host.woken.load(Ordering::Acquire),
            Self::Secondary { .. } => false,
        }
    }

    fn shared_window_keys(&self) -> Vec<&str> {
        match self {
            Self::Host(host) => {
                host.windows.iter().filter(|w| !w.hidden).map(|w| w.key.as_str()).collect()
            }
            Self::Secondary { .. } => Vec::new(),
        }
    }

    fn focused_window_key<'a>(&'a self, rt: &'a Runtime<S>) -> Option<&'a str> {
        HeadlessSharedExt::focused_window_key(rt)
    }

    fn with_window(
        self: Box<Self>,
        rt: &mut Runtime<S>,
        key: &str,
        f: &mut dyn FnMut(&mut Runtime<S>),
    ) {
        rt.hooks.shared_windows = Some(self);
        HeadlessSharedExt::with_window(rt, key, f);
    }

    fn request_close_window(self: Box<Self>, rt: &mut Runtime<S>, key: &str) -> bool {
        rt.hooks.shared_windows = Some(self);
        HeadlessSharedExt::request_close_window(rt, key)
    }

    fn sync_primary_focus(self: Box<Self>, rt: &mut Runtime<S>, focused: bool) {
        rt.hooks.shared_windows = Some(self);
        rt.sync_headless_focus(None, focused);
    }

    fn drain_shared_windows(self: Box<Self>, rt: &mut Runtime<S>) {
        let is_host = matches!(&*self, Self::Host(_));
        rt.hooks.shared_windows = Some(self);
        if is_host {
            rt.drain_headless_shared_windows_cold();
        }
    }

    fn set_network_status_all(
        self: Box<Self>,
        rt: &mut Runtime<S>,
        status: crate::NetworkStatus,
    ) -> bool {
        rt.hooks.shared_windows = Some(self);
        HeadlessSecondaryExt::set_network_status_all(rt, status)
    }

    fn set_input_source_all(
        self: Box<Self>,
        rt: &mut Runtime<S>,
        source: crate::InputSource,
    ) -> bool {
        rt.hooks.shared_windows = Some(self);
        HeadlessSecondaryExt::set_input_source_all(rt, source)
    }

    fn notify_network_path_change_all(self: Box<Self>, rt: &mut Runtime<S>) {
        rt.hooks.shared_windows = Some(self);
        HeadlessSecondaryExt::notify_network_path_change_all(rt);
    }

    fn notify_clock_change_all(
        self: Box<Self>,
        rt: &mut Runtime<S>,
        kind: crate::ClockChangeKind,
    ) {
        rt.hooks.shared_windows = Some(self);
        HeadlessSecondaryExt::notify_clock_change_all(rt, kind);
    }

    fn set_wall_time_all(self: Box<Self>, rt: &mut Runtime<S>, at: crate::time::SystemTime) {
        rt.hooks.shared_windows = Some(self);
        HeadlessSecondaryExt::set_wall_time_all(rt, at);
    }

    fn advance_wall_time_all(self: Box<Self>, rt: &mut Runtime<S>, by: std::time::Duration) {
        rt.hooks.shared_windows = Some(self);
        HeadlessSecondaryExt::advance_wall_time_all(rt, by);
    }
}

/// Secondary shared windows and `AppHandle` queue owned by a headless primary [`Runtime<S>`].
#[doc(hidden)] pub struct HeadlessSharedWindows<S: 'static> {
    #[doc(hidden)] pub shared: Arc<crate::app::Shared<S>>,
    woken: Arc<AtomicBool>,
    defaults: SharedWindowDefaults,
    turn_scope: Option<crate::app::TurnScope<S>>,
    #[doc(hidden)] pub revision: u64,
    focused_window: Option<String>,
    #[doc(hidden)] pub windows: Vec<HeadlessSecondaryWindow<S>>,
}

impl<S: 'static> Drop for HeadlessSharedWindows<S> {
    fn drop(&mut self) {
        for win in &self.windows { win.handle.mark_closed(None); win.shared.close_host(); }
        #[cfg(not(target_arch = "wasm32"))]
        self.shared.close_shared_windows();
    }
}

impl<S: 'static> HeadlessSharedWindows<S> {
    #[doc(hidden)] pub fn new(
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
        if spec.key.is_empty()
            || (primary_open && spec.key == primary_key)
            || self.has_key(&spec.key)
        {
            reject_secondary_spec(&handle, &spec.key);
            return false;
        }
        let win = HeadlessSecondaryWindow::from_spec(
            spec,
            handle,
            &self.defaults,
            &self.woken,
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

#[doc(hidden)] pub struct HeadlessSecondaryWindow<S: 'static> {
    #[doc(hidden)] pub key: String,
    #[doc(hidden)] pub core: RuntimeCore,
    #[doc(hidden)] pub poll: Option<fn(&mut S, f64, &mut Tx) -> bool>,
    on_key: Option<fn(&mut S, &KeyEvent, &mut Tx) -> bool>,
    #[doc(hidden)] pub hooks: RuntimeHooks<S>,
    #[doc(hidden)] pub on_close_request: Option<fn(&mut S, &mut Tx) -> CloseResponse>,
    #[doc(hidden)] pub on_close: Option<fn(&mut S, &mut Tx)>,
    #[doc(hidden)] pub keep_running: bool,
    #[doc(hidden)] pub keep_app_alive: bool,
    #[doc(hidden)] pub hidden: bool,
    seen_revision: u64,
    #[doc(hidden)] pub handle: WindowHandle,
    #[doc(hidden)] pub shared: Arc<crate::app::Shared<S>>,
}

impl<S: 'static> HeadlessSecondaryWindow<S> {
    #[allow(clippy::too_many_arguments)]
    fn from_spec(
        spec: SharedWindowSpec<S>,
        handle: WindowHandle,
        defaults: &SharedWindowDefaults,
        woken: &Arc<AtomicBool>,
        turn_scope: Option<crate::app::TurnScope<S>>,
        env: Env,
        revision: u64,
        initial_network: crate::NetworkStatus,
        initial_virtual_wall: Option<crate::time::SystemTime>,
    ) -> Self {
        let size = resolve_secondary_size(spec.options.physical_size, spec.size, env.scale);
        let color_scheme = spec.color_scheme.unwrap_or(defaults.color_scheme);
        let (mut core, mut hooks) = shared_window_parts(
            &spec, defaults, turn_scope, size, env, Arc::new(|| {}), None, false,
        );
        let hidden = configure_secondary_core(&mut core, SecondaryCoreConfig {
            chrome: spec.chrome, titlebar: spec.titlebar, borderless: spec.options.borderless,
            transparent: spec.options.transparent, fit_content_height: spec.fit_content_height,
            color_scheme, resize_anchor: spec.resize_anchor,
            position: spec.options.position, visible: spec.options.visible,
            initial_network, initial_virtual_wall,
        });
        hooks.shared_windows = Some(Box::new(HeadlessSharedState::Secondary { mutated: false }));
        let shared: Arc<crate::app::Shared<S>> = Arc::default();
        let wake_flag = Arc::clone(woken);
        shared.core.connect(Arc::new(move || { wake_flag.store(true, Ordering::Release); }));
        #[cfg(not(target_arch = "wasm32"))] handle.bind_update_sink(defaults.owner_app_id, &shared);
        Self {
            key: spec.key,
            core,
            poll: spec.poll,
            on_key: spec.on_key,
            hooks,
            on_close_request: spec.on_close_request,
            on_close: spec.on_close,
            keep_running: spec.keep_running,
            keep_app_alive: spec.keep_app_alive,
            hidden,
            seen_revision: revision,
            handle,
            shared,
        }
    }

    fn secondary_mutated_mut(&mut self) -> Option<&mut bool> {
        match self.hooks.shared_windows.as_deref_mut().and_then(|d| d.as_any_mut().downcast_mut::<HeadlessSharedState<S>>()) {
            Some(HeadlessSharedState::Secondary { mutated }) => Some(mutated),
            _ => None,
        }
    }

    fn reset_mutated(&mut self) {
        if let Some(mutated) = self.secondary_mutated_mut() { *mutated = false; }
    }

    fn take_mutated(&mut self) -> bool {
        self.secondary_mutated_mut().is_some_and(|mutated| std::mem::replace(mutated, false))
    }
}

/// Unwind-safe guard lending `rt.state` into `host.windows[idx]` by swapping non-state parts in
/// place, syncing shared revisions on entry and exit.
struct WindowSwapGuard<'a, S: 'static> {
    #[doc(hidden)] pub rt: &'a mut Runtime<S>,
    host: Option<Box<dyn HeadlessSharedDriver<S>>>,
    idx: usize,
}

impl<'a, S: 'static> WindowSwapGuard<'a, S> {
    #[doc(hidden)] pub fn enter(rt: &'a mut Runtime<S>, idx: usize, sync_revision: bool) -> Self {
        let Some(mut boxed) = rt.hooks.shared_windows.take() else { missing_headless_host() };
        let Some(HeadlessSharedState::Host(host)) =
            boxed.as_any_mut().downcast_mut::<HeadlessSharedState<S>>()
        else {
            unexpected_headless_state();
        };
        let win = &mut host.windows[idx];
        sync_swap_enter_core(&mut win.core, &mut win.seen_revision, host.revision, sync_revision);
        win.reset_mutated();
        rt.swap_parts(&mut win.core, &mut win.poll, &mut win.on_key, &mut win.hooks);
        Self { rt, host: Some(boxed), idx }
    }
}

impl<S: 'static> Drop for WindowSwapGuard<'_, S> {
    fn drop(&mut self) {
        let Some(mut boxed) = self.host.take() else { return };
        if let Some(HeadlessSharedState::Host(host)) =
            boxed.as_any_mut().downcast_mut::<HeadlessSharedState<S>>()
        {
            let win = &mut host.windows[self.idx];
            self.rt.swap_parts(&mut win.core, &mut win.poll, &mut win.on_key, &mut win.hooks);
            if win.take_mutated() {
                sync_swap_drop_core(self.rt.core_mut(), &mut win.seen_revision, &mut host.revision);
            }
        }
        self.rt.hooks.shared_windows = Some(boxed);
    }
}

/// Host-side implementation of headless shared-window operations, dispatched through
/// [`HeadlessSharedDriver<S>`] from `crate::runtime::api::host_ext`.
#[doc(hidden)] pub trait HeadlessSharedExt<S: 'static> {
    fn focused_window_key(&self) -> Option<&str>;
    fn with_window(&mut self, key: &str, f: &mut dyn FnMut(&mut Runtime<S>));
    fn request_close_window(&mut self, key: &str) -> bool;
    fn close_headless_shared_window_queue(&self);
}

#[doc(hidden)] pub trait HeadlessSharedPriv<S: 'static> {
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
    fn drain_pending_app_hide(&mut self);
    fn drain_pending_focus_window(&mut self) -> bool;
    fn focus_headless_window(&mut self, key: &str) -> bool;
    fn has_live_peer_window(&self) -> bool;
}

#[inline(never)]
fn primary_window_snapshot(
    core: &RuntimeCore,
    window_closed: bool,
) -> (String, bool, crate::NetworkStatus, Option<crate::time::SystemTime>) {
    (core.window_key().unwrap_or("main").to_owned(), !window_closed, core.network_status(), core.virtual_wall_now())
}

#[cold]
#[inline(never)]
fn missing_headless_host() -> ! { unreachable!("headless shared window host missing") }

#[cold]
#[inline(never)]
fn unexpected_headless_state() -> ! { unreachable!("WindowSwapGuard::enter requires HeadlessSharedState::Host") }

#[inline(never)]
fn sync_swap_enter_core(core: &mut RuntimeCore, seen_revision: &mut u64, host_revision: u64, sync_revision: bool) {
    if sync_revision && *seen_revision != host_revision {
        *seen_revision = host_revision;
        core.commit.dirty = true;
        core.commit.note_state_mutated();
    }
}

#[inline(never)]
fn sync_swap_drop_core(core: &mut RuntimeCore, seen_revision: &mut u64, host_revision: &mut u64) {
    *host_revision = host_revision.wrapping_add(1);
    *seen_revision = *host_revision;
    core.commit.dirty = true;
    core.commit.note_state_mutated();
}

#[cold]
#[inline(never)]
fn reject_secondary_spec(handle: &WindowHandle, key: &str) {
    let reason = if key.is_empty() {
        "empty window key".to_owned()
    } else {
        format!("a window keyed {key:?} is already open")
    };
    #[cfg(debug_assertions)]
    eprintln!("rune: {reason}");
    handle.mark_closed(Some(reason));
}

#[inline(never)]
fn resolve_secondary_size(physical: Option<(u32, u32)>, logical: (f32, f32), scale: f32) -> (f32, f32) {
    physical.map_or(logical, |(w, h)| (w as f32 / scale, h as f32 / scale))
}

struct SecondaryCoreConfig {
    chrome: crate::app::Chrome, titlebar: Option<crate::Titlebar>, borderless: bool,
    transparent: bool, fit_content_height: bool, color_scheme: crate::ColorScheme,
    resize_anchor: crate::ResizeAnchor, position: Option<(i32, i32)>, visible: bool,
    initial_network: crate::NetworkStatus, initial_virtual_wall: Option<crate::time::SystemTime>,
}

#[inline(never)]
fn configure_secondary_core(core: &mut RuntimeCore, cfg: SecondaryCoreConfig) -> bool {
    core.headless_chrome(cfg.chrome, cfg.titlebar, cfg.borderless);
    core.transparent = cfg.transparent;
    core.host.set_fit_height(cfg.fit_content_height);
    core.host.set_color_scheme(cfg.color_scheme);
    core.host.set_resize_anchor(cfg.resize_anchor);
    if let Some(pos) = cfg.position { core.set_window_pixels(Some(pos)); }
    let _ = core.sync_network_status(cfg.initial_network);
    if let Some(at) = cfg.initial_virtual_wall { core.set_wall_time_core(at); }
    let hidden = !cfg.visible;
    if hidden { core.set_live_lane_visible(false); }
    hidden
}

#[inline(never)]
fn finish_headless_handle_updates(core: &mut RuntimeCore, shared_core: &crate::app::SharedCore) {
    let requests = shared_core.take_window();
    if let Some((order, req)) = requests.app_hide { core.host.latch_app_hide(order, req); }
    if requests.woken { core.cancel_timer_frame(); }
}

trait HeadlessHostOps {
    fn drain_shared_windows(&mut self);
    fn has_host(&self) -> bool;
    fn focused_window(&self) -> Option<&str>;
    fn open_index(&self, key: &str) -> Option<usize>;
    fn primary_core(&self) -> &RuntimeCore;
    fn primary_core_mut(&mut self) -> &mut RuntimeCore;
    fn is_window_closed(&self) -> bool;
    fn is_quitted(&self) -> bool;
    fn is_primary_focused(&self) -> bool;
    fn secondary_len(&self) -> usize;
    fn secondary_key(&self, idx: usize) -> Option<String>;
    fn secondary_focused(&self, idx: usize) -> Option<bool>;
    fn secondary_open_focused(&self, idx: usize) -> Option<bool>;
    fn set_primary_focus(&mut self, focused: bool) -> bool;
    fn set_secondary_focus(&mut self, idx: usize, focused: bool) -> bool;
    fn set_focused_window(&mut self, key: String);
    fn clear_focused_window_if(&mut self, key: &str);
    fn for_each_secondary_core_mut(&mut self, f: &mut dyn FnMut(&mut RuntimeCore));
    fn drain_pending_opens_step(&mut self) -> bool;
    fn drain_secondary_handles_step(&mut self) -> bool;
    fn drain_secondary_updates_step(&mut self) -> bool;
    fn drain_pending_window_txs_step(&mut self) -> bool;
    fn drain_secondary_shell_step(&mut self) -> bool;
    fn request_close_by_index_step(&mut self, idx: usize) -> bool;
}

const _: Option<&dyn HeadlessHostOps> = None;

impl<S: 'static> HeadlessHostOps for Runtime<S> {
    fn drain_shared_windows(&mut self) { self.drain_headless_shared_windows(); }
    fn has_host(&self) -> bool { self.headless_host().is_some() }
    fn focused_window(&self) -> Option<&str> { self.headless_host().and_then(|h| h.focused_window.as_deref()) }
    fn open_index(&self, key: &str) -> Option<usize> { self.headless_host().and_then(|h| h.open_index(key)) }
    fn primary_core(&self) -> &RuntimeCore { self.core() }
    fn primary_core_mut(&mut self) -> &mut RuntimeCore { self.core_mut() }
    fn is_window_closed(&self) -> bool { self.window_closed() }
    fn is_quitted(&self) -> bool { self.quitted() }
    fn is_primary_focused(&self) -> bool { self.window_focused() }
    fn secondary_len(&self) -> usize { self.headless_host().map_or(0, |h| h.windows.len()) }
    fn secondary_key(&self, idx: usize) -> Option<String> { self.headless_host().and_then(|h| h.windows.get(idx)).map(|w| w.key.clone()) }
    fn secondary_focused(&self, idx: usize) -> Option<bool> { self.headless_host().and_then(|h| h.windows.get(idx)).map(|w| w.core.is_window_focused()) }
    fn secondary_open_focused(&self, idx: usize) -> Option<bool> { self.headless_host().and_then(|h| h.windows.get(idx)).filter(|w| !w.hidden).map(|w| w.core.is_window_focused()) }
    fn set_primary_focus(&mut self, focused: bool) -> bool { self.with_scoped_driver(|core, app| core.window_focus(app, focused)) }
    fn set_secondary_focus(&mut self, idx: usize, focused: bool) -> bool { self.with_secondary_index(idx, true, |w| w.with_scoped_driver(|core, app| core.window_focus(app, focused))) }
    fn set_focused_window(&mut self, key: String) { peer::set_focused_window(self, key); }
    fn clear_focused_window_if(&mut self, key: &str) { peer::clear_focused_window_if(self, key); }
    fn for_each_secondary_core_mut(&mut self, f: &mut dyn FnMut(&mut RuntimeCore)) { if let Some(host) = self.headless_host_mut() { for win in &mut host.windows { f(&mut win.core); } } }
    fn drain_pending_opens_step(&mut self) -> bool { self.drain_pending_shared_opens() }
    fn drain_secondary_handles_step(&mut self) -> bool { self.drain_secondary_handles() }
    fn drain_secondary_updates_step(&mut self) -> bool { targeted::drain_secondary_updates(self) }
    fn drain_pending_window_txs_step(&mut self) -> bool { targeted::drain_pending_window_txs(self) }
    fn drain_secondary_shell_step(&mut self) -> bool { self.drain_secondary_shell_requests() }
    fn request_close_by_index_step(&mut self, idx: usize) -> bool { self.request_close_by_index(idx) }
}

enum FocusedWindow { None, Standalone, Primary, Secondary(usize) }

#[inline(never)]
fn focused_window_target_dyn(ops: &dyn HeadlessHostOps) -> FocusedWindow {
    if !ops.has_host() {
        return if ops.is_primary_focused() { FocusedWindow::Standalone } else { FocusedWindow::None };
    }
    let primary_key = ops.primary_core().window_key().unwrap_or("main");
    let primary_ok = !ops.is_window_closed() && !ops.is_quitted() && ops.primary_core().live_visible() && ops.is_primary_focused();
    if let Some(key) = ops.focused_window() {
        if key == primary_key && primary_ok { return FocusedWindow::Primary; }
        if let Some(idx) = ops.open_index(key) && ops.secondary_open_focused(idx) == Some(true) {
            return FocusedWindow::Secondary(idx);
        }
    }
    for i in 0..ops.secondary_len() {
        if ops.secondary_open_focused(i) == Some(true) { return FocusedWindow::Secondary(i); }
    }
    if primary_ok { FocusedWindow::Primary } else { FocusedWindow::None }
}

#[inline(never)]
fn begin_with_window_dyn(ops: &mut dyn HeadlessHostOps, key: &str) -> Option<(usize, bool)> {
    ops.drain_shared_windows();
    let idx = ops.open_index(key)?;
    Some((idx, ops.secondary_focused(idx)?))
}

#[inline(never)]
fn end_with_window_dyn(ops: &mut dyn HeadlessHostOps, idx: usize, was_focused: bool) {
    let now_focused = ops.secondary_focused(idx).unwrap_or(false);
    if was_focused != now_focused { sync_headless_focus_dyn(ops, Some(idx), now_focused); }
    ops.drain_shared_windows();
}

#[inline(never)]
fn request_close_window_dyn(ops: &mut dyn HeadlessHostOps, key: &str) -> bool {
    ops.drain_shared_windows();
    let Some(idx) = ops.open_index(key) else { return false };
    let closed = ops.request_close_by_index_step(idx);
    ops.drain_shared_windows();
    closed
}

#[inline(never)]
fn drain_headless_shared_windows_cold_dyn(ops: &mut dyn HeadlessHostOps) {
    if !ops.has_host() { return; }
    for _ in 0..MAX_DRAIN_PASSES {
        let mut changed = false;
        changed |= ops.drain_pending_opens_step();
        changed |= ops.drain_secondary_handles_step();
        changed |= ops.drain_secondary_updates_step();
        changed |= ops.drain_pending_window_txs_step();
        changed |= ops.drain_secondary_shell_step();
        drain_pending_app_hide_dyn(ops);
        changed |= drain_pending_focus_window_dyn(ops);
        if !changed { break; }
    }
}

#[inline(never)]
fn sync_headless_focus_dyn(ops: &mut dyn HeadlessHostOps, secondary: Option<usize>, focused: bool) {
    let key = match secondary {
        None if ops.has_host() => ops.primary_core().window_key().unwrap_or("main").to_owned(),
        Some(idx) => { let Some(k) = ops.secondary_key(idx) else { return }; k }
        None => return,
    };
    if focused {
        blur_other_headless_windows_dyn(ops, secondary);
        ops.set_focused_window(key);
    } else {
        ops.clear_focused_window_if(&key);
    }
}

#[inline(never)]
fn blur_other_headless_windows_dyn(ops: &mut dyn HeadlessHostOps, keep_secondary: Option<usize>) -> bool {
    let mut changed = false;
    if keep_secondary.is_some() && !ops.is_window_closed() && !ops.is_quitted() && ops.is_primary_focused() {
        changed |= ops.set_primary_focus(false);
    }
    let len = ops.secondary_len();
    for i in 0..len {
        if keep_secondary != Some(i) && ops.secondary_open_focused(i) == Some(true) {
            changed |= ops.set_secondary_focus(i, false);
        }
    }
    changed
}

#[inline(never)]
fn drain_pending_app_hide_dyn(ops: &mut dyn HeadlessHostOps) {
    let mut latest: Option<(std::num::NonZeroU64, crate::AppHideRequest)> = None;
    ops.for_each_secondary_core_mut(&mut |core| {
        if let Some((order, req)) = core.host.take_app_hide_ordered()
            && latest.is_none_or(|(prev, _)| order > prev)
        { latest = Some((order, req)); }
    });
    if let Some((order, req)) = latest { ops.primary_core_mut().host.latch_app_hide(order, req); }
}

#[inline(never)]
fn drain_pending_focus_window_dyn(ops: &mut dyn HeadlessHostOps) -> bool {
    let mut latest = ops.primary_core_mut().host.pending_focus_window.take();
    ops.for_each_secondary_core_mut(&mut |core| {
        if let Some((order, key)) = core.host.pending_focus_window.take()
            && latest.as_ref().is_none_or(|(prev, _)| order >= *prev)
        { latest = Some((order, key)); }
    });
    latest.is_some_and(|(_, key)| focus_headless_window_dyn(ops, &key))
}

#[inline(never)]
fn focus_headless_window_dyn(ops: &mut dyn HeadlessHostOps, key: &str) -> bool {
    if key.is_empty() { return false; }
    let target = if key == ops.primary_core().window_key().unwrap_or("main") && !ops.is_window_closed() {
        if ops.is_window_closed() || ops.is_quitted() || !ops.primary_core().live_visible() { return false; }
        None
    } else {
        let Some(idx) = ops.open_index(key) else { return false };
        Some(idx)
    };
    let mut changed = blur_other_headless_windows_dyn(ops, target);
    match target {
        None if !ops.is_primary_focused() => changed |= ops.set_primary_focus(true),
        Some(idx) if ops.secondary_open_focused(idx) == Some(false) => changed |= ops.set_secondary_focus(idx, true),
        _ => {}
    }
    ops.set_focused_window(key.to_owned());
    changed
}

impl<S: 'static> HeadlessSharedExt<S> for Runtime<S> {
    /// Key of the currently focused open window across the primary window and attached secondary
    /// shared windows, or `None` when no open window holds focus.
    ///
    /// Updated by [`Runtime::window_focus`], [`Tx::focus_window`], and [`WindowHandle::focus`] on
    /// runtimes built by [`App::headless_runtime`](crate::App::headless_runtime). For a standalone
    /// [`Runtime::new`] without shared windows, returns [`Self::window_key`] while
    /// [`Self::window_focused`] is `true`.
    fn focused_window_key(&self) -> Option<&str> {
        match focused_window_target_dyn(self) {
            FocusedWindow::None => None,
            FocusedWindow::Standalone => self.window_key(),
            FocusedWindow::Primary => Some(self.core().window_key().unwrap_or("main")),
            FocusedWindow::Secondary(idx) => self.headless_host().and_then(|h| h.windows.get(idx)).map(|w| w.key.as_str()),
        }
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
    /// Does nothing when no open secondary shared window with `key` exists.
    fn with_window(&mut self, key: &str, f: &mut dyn FnMut(&mut Runtime<S>)) {
        let Some((idx, was_focused)) = begin_with_window_dyn(self, key) else { return };
        self.with_secondary_index(idx, true, f);
        end_with_window_dyn(self, idx, was_focused);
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
    fn request_close_window(&mut self, key: &str) -> bool { request_close_window_dyn(self, key) }

    /// Closes the headless `AppHandle` shared-window open queue so any queued or subsequent
    /// [`AppHandle::open_shared_window`](crate::AppHandle::open_shared_window) calls fail
    /// immediately with `"parent window is closed"`.
    fn close_headless_shared_window_queue(&self) {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(host) = self.headless_host() {
            host.shared.close_shared_windows();
        }
    }
}

impl<S: 'static> HeadlessSharedPriv<S> for Runtime<S> {
    fn headless_host(&self) -> Option<&HeadlessSharedWindows<S>> {
        match self
            .hooks
            .shared_windows
            .as_deref()
            .and_then(|d| d.as_any().downcast_ref::<HeadlessSharedState<S>>())
        {
            Some(HeadlessSharedState::Host(host)) => Some(host),
            _ => None,
        }
    }

    fn headless_host_mut(&mut self) -> Option<&mut HeadlessSharedWindows<S>> {
        match self
            .hooks
            .shared_windows
            .as_deref_mut()
            .and_then(|d| d.as_any_mut().downcast_mut::<HeadlessSharedState<S>>())
        {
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
        let _ = shared.drain_runtime(self);
        shared.menus.sync_app_menu_title(self.core_mut());
        finish_headless_handle_updates(self.core_mut(), &shared.core);
    }

    fn drain_headless_shared_windows_cold(&mut self) { drain_headless_shared_windows_cold_dyn(self); }
    fn sync_headless_focus(&mut self, secondary: Option<usize>, focused: bool) { sync_headless_focus_dyn(self, secondary, focused); }
    fn blur_other_headless_windows(&mut self, keep_secondary: Option<usize>) -> bool { blur_other_headless_windows_dyn(self, keep_secondary) }
    fn drain_pending_app_hide(&mut self) { drain_pending_app_hide_dyn(self); }
    fn drain_pending_focus_window(&mut self) -> bool { drain_pending_focus_window_dyn(self) }
    fn focus_headless_window(&mut self, key: &str) -> bool { focus_headless_window_dyn(self, key) }
    fn has_live_peer_window(&self) -> bool { self.headless_host().is_some_and(|h| h.has_live_peer_window()) }
}

#[doc(hidden)] pub mod secondary;
mod peer;
mod targeted;
