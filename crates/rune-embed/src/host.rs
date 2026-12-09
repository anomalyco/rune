//! Hosting entry points for desktop windows ([`build_app`]), raw native windows ([`embed_spec`]),
//! multi-canvas web islands ([`mount_canvas`]), and synchronous headless stepping
//! ([`HeadlessEmbed`]).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use rune::{App, AppHandle, AppSpec, TextEdit, Tx, WindowOptions};

use crate::events::EventQueue;
use crate::store::{TreeStore, TxCmd};
use crate::types::{EmbedEvent, HostCommand, Limits, NodeId, Patch, PatchError, TreeOp, TreeSpec};
use crate::view::{embed_view, flush_tx_cmds};

const DEFAULT_SIZE: (f32, f32) = (640.0, 480.0);

pub(crate) fn sanitize_size((w, h): (f32, f32)) -> (f32, f32) {
    let w = if w.is_finite() && w > 0.0 {
        w
    } else {
        DEFAULT_SIZE.0
    };
    let h = if h.is_finite() && h > 0.0 {
        h
    } else {
        DEFAULT_SIZE.1
    };
    (w, h)
}

/// Configuration for creating an embedded Rune host via [`build_app`], [`embed_spec`], or
/// [`mount_canvas`].
#[non_exhaustive]
#[derive(Clone, Debug)]
pub struct EmbedOptions {
    /// Window / document title (`&'static str`, matching [`AppSpec::title`]).
    pub title: &'static str,
    /// Initial logical viewport size `(width, height)` in points (fallback size on CSS-sized web
    /// canvases).
    pub size: (f32, f32),
    /// Composite transparently over the desktop / web page background.
    pub transparent: bool,
    /// On web, size the `<canvas>` height to its content height.
    pub fit_content_height: bool,
    /// Resource ceilings enforced on the retained tree and event queue.
    pub limits: Limits,
}

impl Default for EmbedOptions {
    fn default() -> Self {
        Self {
            title: "Rune",
            size: DEFAULT_SIZE,
            transparent: false,
            fit_content_height: false,
            limits: Limits::default(),
        }
    }
}

impl EmbedOptions {
    /// Creates default embedding options.
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the static window / document title.
    pub fn title(mut self, title: &'static str) -> Self {
        self.title = title;
        self
    }

    /// Sets the logical viewport size `(width, height)` in points.
    pub fn size(mut self, width: f32, height: f32) -> Self {
        self.size = (width, height);
        self
    }

    /// Enables or disables transparent background compositing.
    pub fn transparent(mut self, enabled: bool) -> Self {
        self.transparent = enabled;
        self
    }

    /// Sizes the web canvas height to its laid-out content.
    pub fn fit_content_height(mut self, enabled: bool) -> Self {
        self.fit_content_height = enabled;
        self
    }

    /// Sets resource limits for nodes, nesting depth, patch ops, strings, and queued events.
    pub fn limits(mut self, limits: Limits) -> Self {
        self.limits = limits;
        self
    }
}

/// Rune app state owning the retained [`TreeStore`], controlled text fields, and shared event
/// sink.
///
/// Can be hosted inside [`build_app`], [`mount_canvas`], [`HeadlessEmbed`], or directly inside
/// `rune::embed::LayerHost` via [`embed_spec`].
pub struct EmbedState {
    store: TreeStore,
    events: Arc<EventQueue>,
    mounted: Arc<AtomicBool>,
}

impl Default for EmbedState {
    fn default() -> Self {
        Self::new(Limits::default())
    }
}

impl EmbedState {
    /// Creates a fresh embedded state enforcing `limits`.
    pub fn new(limits: Limits) -> Self {
        Self {
            store: TreeStore::new(limits),
            events: Arc::new(EventQueue::new(limits.max_events_queued)),
            mounted: Arc::new(AtomicBool::new(true)),
        }
    }

    pub(crate) fn with_shared(
        limits: Limits,
        events: Arc<EventQueue>,
        mounted: Arc<AtomicBool>,
    ) -> Self {
        Self {
            store: TreeStore::new(limits),
            events,
            mounted,
        }
    }

    /// Borrows the underlying retained [`TreeStore`].
    #[inline]
    pub fn store(&self) -> &TreeStore {
        &self.store
    }

    /// Replaces the entire retained tree atomically, preserving live [`TextEdit`] state and `seq`
    /// counters for surviving [`crate::NodeKind::TextInput`] nodes.
    pub fn replace_tree(&mut self, tree: TreeSpec) -> Result<(), PatchError> {
        self.store.replace_tree(tree)
    }

    /// Applies an incremental [`Patch`] and flushes any queued imperative commands onto `tx`.
    pub fn apply_patch(&mut self, patch: &Patch, tx: &mut Tx) -> Result<bool, PatchError> {
        self.apply_ops(&patch.ops, tx)
    }

    /// Applies incremental [`TreeOp`]s and flushes any queued imperative commands onto `tx`.
    pub fn apply_ops(&mut self, ops: &[TreeOp], tx: &mut Tx) -> Result<bool, PatchError> {
        let res = self.store.apply_ops(ops);
        let cmds = self.store.drain_tx_cmds();
        if !cmds.is_empty() {
            flush_tx_cmds(cmds, tx);
        }
        res
    }

    /// Replaces the set of nodes observed for [`EmbedEvent::LayoutRect`] events.
    pub fn want_rects(
        &mut self,
        ids: impl IntoIterator<Item = NodeId>,
    ) -> Result<bool, PatchError> {
        self.store.set_want_rects(ids)
    }

    /// Drains all buffered events in FIFO order.
    pub fn drain_events(&self) -> Vec<EmbedEvent> {
        self.events.drain()
    }

    /// Number of events dropped because the buffer reached [`Limits::max_events_queued`].
    pub fn dropped_events(&self) -> u64 {
        self.events.dropped()
    }

    /// Registers a callback invoked immediately whenever Rune emits an [`EmbedEvent`].
    ///
    /// While a callback is registered, new events are dispatched directly instead of accumulating
    /// in the internal FIFO buffer (except on same-thread re-entrant emits, which buffer cleanly
    /// instead of deadlocking).
    pub fn set_on_event(&self, cb: impl FnMut(EmbedEvent) + Send + 'static) {
        self.events.set_callback(cb);
    }

    /// Clears any installed event callback so subsequent events buffer for [`Self::drain_events`].
    pub fn clear_on_event(&self) {
        self.events.clear_callback();
    }

    /// Current monotonic `seq` counter for text input `id`.
    #[inline]
    pub fn input_seq(&self, id: NodeId) -> Option<u64> {
        self.store.input_seq(id)
    }

    /// Current live draft string for text input `id`.
    #[inline]
    pub fn input_value(&self, id: NodeId) -> Option<&str> {
        self.store.input_value(id)
    }

    #[inline]
    pub(crate) fn node_key_owned(&self, id: NodeId) -> Option<String> {
        self.store.node_key(id).map(str::to_owned)
    }

    #[inline]
    pub(crate) fn emit(&self, event: EmbedEvent) {
        self.events.push(event);
    }

    #[inline]
    pub(crate) fn input_edit_mut(&mut self, id: NodeId) -> Option<&mut TextEdit> {
        self.store.input_edit_mut(id)
    }

    pub(crate) fn on_runtime_input_change(&mut self, id: NodeId) {
        if let Some((key, value, seq, anchor, focus, emit)) = self.store.record_input_change(id)
            && emit
        {
            self.events.push(EmbedEvent::Input {
                id,
                key,
                value,
                seq,
                anchor,
                focus,
            });
        }
    }

    pub(crate) fn on_runtime_input_submit(&self, id: NodeId) {
        if let Some((key, value, seq)) = self.store.input_submit_snapshot(id) {
            self.events.push(EmbedEvent::Submit {
                id,
                key,
                value,
                seq,
            });
        }
    }

    pub(crate) fn mark_unmounted(&self) {
        if self.mounted.swap(false, Ordering::AcqRel) {
            self.events.push(EmbedEvent::Unmounted);
            self.events.clear_callback();
        }
    }
}

fn on_app_quit(state: &mut EmbedState, _tx: &mut Tx) {
    state.mark_unmounted();
}

/// Builds a [`rune::AppSpec<EmbedState>`] suitable for [`App::new`] or `rune::embed::LayerHost`.
pub fn embed_spec(options: &EmbedOptions) -> AppSpec<EmbedState> {
    AppSpec::new(
        options.title,
        sanitize_size(options.size),
        EmbedState::default,
        embed_view,
    )
}

/// Builds a configured [`rune::App<EmbedState>`] paired with a thread-safe [`EmbedHandle`].
///
/// On desktop, pass the handle to the external runtime thread (or stdio loop) and call
/// `app.run()` / `app.try_run()` on the main thread. On web, prefer [`mount_canvas`] to mount an
/// independent multi-canvas island sharing the page's event loop and WebGPU device.
pub fn build_app(options: EmbedOptions) -> (App<EmbedState>, EmbedHandle) {
    let spec = embed_spec(&options);
    let events = Arc::new(EventQueue::new(options.limits.max_events_queued));
    let mounted = Arc::new(AtomicBool::new(true));
    let limits = options.limits;
    let init_events = Arc::clone(&events);
    let init_mounted = Arc::clone(&mounted);

    let win_opts = WindowOptions::default().transparent(options.transparent);
    let mut app = App::new(spec)
        .init(move || EmbedState::with_shared(limits, init_events, init_mounted))
        .window_options(win_opts)
        .on_quit(on_app_quit);
    if options.fit_content_height {
        app = app.fit_content_height();
    }
    let app_handle = app.handle();
    let handle = EmbedHandle {
        app: app_handle,
        events,
        mounted,
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        island: None,
    };
    (app, handle)
}

/// Mounts an independent embedded Rune tree into `<canvas id="canvas_id">` on the current web
/// page via `rune::web::mount_island`.
///
/// Multiple canvases on the same page share one event loop and WebGPU device. Calling
/// [`EmbedHandle::unmount`] tears down only this canvas without disturbing sibling islands.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub fn mount_canvas(
    canvas_id: impl Into<String>,
    options: EmbedOptions,
) -> Result<EmbedHandle, String> {
    let (app, mut handle) = build_app(options);
    let (_app_handle, island) = rune::web::mount_island(canvas_id, app)?;
    handle.island = Some(island);
    Ok(handle)
}

/// Cloneable, thread-safe handle for driving a mounted Rune app or web canvas island from outside.
#[derive(Clone)]
pub struct EmbedHandle {
    app: AppHandle<EmbedState>,
    events: Arc<EventQueue>,
    mounted: Arc<AtomicBool>,
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    island: Option<rune::IslandHandle>,
}

impl std::fmt::Debug for EmbedHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EmbedHandle")
            .field("mounted", &self.is_mounted())
            .finish_non_exhaustive()
    }
}

impl EmbedHandle {
    /// Returns `true` until [`Self::unmount`] is called or the host window quits.
    #[inline]
    pub fn is_mounted(&self) -> bool {
        self.mounted.load(Ordering::Acquire)
    }

    /// Replaces the entire retained tree on the UI thread.
    ///
    /// Validation errors are reported asynchronously as [`EmbedEvent::Error`], leaving the
    /// previous valid tree intact.
    pub fn replace_tree(&self, tree: TreeSpec) {
        if !self.is_mounted() {
            return;
        }
        self.app
            .update_if(move |state, _tx| match state.replace_tree(tree) {
                Ok(()) => true,
                Err(err) => {
                    state.emit(EmbedEvent::Error {
                        message: err.to_string(),
                    });
                    false
                }
            });
    }

    /// Applies an incremental [`Patch`] on the UI thread.
    ///
    /// No-op patches (including stale `SetValue` echoes where `ack_seq < seq`) skip view rebuilds.
    /// Validation errors are emitted as [`EmbedEvent::Error`].
    pub fn apply_patch(&self, patch: Patch) {
        if !self.is_mounted() {
            return;
        }
        self.app
            .update_if(move |state, tx| match state.apply_patch(&patch, tx) {
                Ok(changed) => changed,
                Err(err) => {
                    state.emit(EmbedEvent::Error {
                        message: err.to_string(),
                    });
                    false
                }
            });
    }

    /// Replaces the set of nodes watched for [`EmbedEvent::LayoutRect`] events.
    pub fn want_rects(&self, ids: impl IntoIterator<Item = NodeId>) {
        if !self.is_mounted() {
            return;
        }
        let ids: Vec<NodeId> = ids.into_iter().collect();
        self.app
            .update_if(move |state, _tx| match state.want_rects(ids) {
                Ok(changed) => changed,
                Err(err) => {
                    state.emit(EmbedEvent::Error {
                        message: err.to_string(),
                    });
                    false
                }
            });
    }

    /// Requests keyboard focus on node `id`.
    pub fn focus(&self, id: NodeId, ring: bool) {
        if !self.is_mounted() {
            return;
        }
        self.app.update_if(move |state, tx| {
            if state.store.contains(id) {
                flush_tx_cmds(vec![TxCmd::Focus { id, ring }], tx);
            } else {
                state.emit(EmbedEvent::Error {
                    message: PatchError::UnknownNode(id).to_string(),
                });
            }
            false
        });
    }

    /// Clears keyboard focus.
    pub fn blur(&self) {
        if !self.is_mounted() {
            return;
        }
        self.app.update_if(move |_state, tx| {
            tx.blur();
            false
        });
    }

    /// Scrolls container `id` to `(x, y)` in logical points.
    pub fn scroll_to(&self, id: NodeId, x: f32, y: f32, instant: bool) {
        if !self.is_mounted() {
            return;
        }
        let x = if x.is_finite() { x } else { 0.0 };
        let y = if y.is_finite() { y } else { 0.0 };
        self.app.update_if(move |state, tx| {
            if state.store.contains(id) {
                flush_tx_cmds(vec![TxCmd::ScrollTo { id, x, y, instant }], tx);
            } else {
                state.emit(EmbedEvent::Error {
                    message: PatchError::UnknownNode(id).to_string(),
                });
            }
            false
        });
    }

    /// Scrolls enclosing scroll viewports to reveal `id`.
    pub fn scroll_into_view(&self, id: NodeId) {
        if !self.is_mounted() {
            return;
        }
        self.app.update_if(move |state, tx| {
            if state.store.contains(id) {
                flush_tx_cmds(vec![TxCmd::ScrollIntoView { id }], tx);
            } else {
                state.emit(EmbedEvent::Error {
                    message: PatchError::UnknownNode(id).to_string(),
                });
            }
            false
        });
    }

    /// Dispatches one canonical [`HostCommand`]. Returns `false` when the command was
    /// [`HostCommand::Unmount`].
    pub fn dispatch(&self, cmd: HostCommand) -> bool {
        match cmd {
            HostCommand::ReplaceTree { tree } => {
                self.replace_tree(tree);
                true
            }
            HostCommand::Patch { ops } => {
                self.apply_patch(Patch { ops });
                true
            }
            HostCommand::WantRects { ids } => {
                self.want_rects(ids);
                true
            }
            HostCommand::Focus { id, ring } => {
                self.focus(id, ring);
                true
            }
            HostCommand::Blur => {
                self.blur();
                true
            }
            HostCommand::ScrollTo { id, x, y, instant } => {
                self.scroll_to(id, x, y, instant);
                true
            }
            HostCommand::ScrollIntoView { id } => {
                self.scroll_into_view(id);
                true
            }
            HostCommand::Unmount => {
                self.unmount();
                false
            }
        }
    }

    /// Drains all buffered [`EmbedEvent`]s in FIFO order.
    pub fn drain_events(&self) -> Vec<EmbedEvent> {
        self.events.drain()
    }

    /// Count of events dropped because the internal queue reached [`Limits::max_events_queued`].
    pub fn dropped_events(&self) -> u64 {
        self.events.dropped()
    }

    /// Registers a `Send` callback invoked synchronously for each emitted [`EmbedEvent`].
    pub fn set_on_event(&self, cb: impl FnMut(EmbedEvent) + Send + 'static) {
        self.events.set_callback(cb);
    }

    /// Removes any installed callback so subsequent events buffer for [`Self::drain_events`].
    pub fn clear_on_event(&self) {
        self.events.clear_callback();
    }

    #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "wasm"))]
    pub(crate) fn set_local_on_event(&self, cb: impl FnMut(EmbedEvent) + 'static) {
        self.events.set_local_callback(cb);
    }

    /// Tears down this host handle.
    ///
    /// On a web multi-canvas island ([`mount_canvas`]), unmounts only this canvas while keeping
    /// sibling islands alive. On desktop (or a primary app), quits the underlying `App`. Emits
    /// [`EmbedEvent::Unmounted`] once and is safe to call repeatedly.
    pub fn unmount(&self) {
        if self.mounted.swap(false, Ordering::AcqRel) {
            self.events.push(EmbedEvent::Unmounted);
            self.events.clear_callback();
            #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
            if let Some(island) = &self.island {
                island.unmount();
                return;
            }
            self.app.quit();
        }
    }

    /// Borrows the underlying [`rune::AppHandle<EmbedState>`] for window lifecycle or theme calls.
    #[inline]
    pub fn app_handle(&self) -> &AppHandle<EmbedState> {
        &self.app
    }

    /// On `wasm32`, returns the underlying [`rune::IslandHandle`] when mounted via
    /// [`mount_canvas`].
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    #[inline]
    pub fn island_handle(&self) -> Option<&rune::IslandHandle> {
        self.island.as_ref()
    }
}
