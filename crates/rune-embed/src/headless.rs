//! Synchronous, GPU-free headless driver ([`HeadlessEmbed`]) wrapping
//! [`rune::Runtime<EmbedState>`].

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use rune::{ClickError, Env, KeyEvent, Runtime};

use crate::events::EventQueue;
use crate::host::{EmbedState, sanitize_size};
use crate::store::TreeStore;
use crate::types::{EmbedEvent, HostCommand, Limits, NodeId, Patch, PatchError, TreeOp, TreeSpec};
use crate::view::embed_view;
/// Synchronous, GPU-free driver wrapping [`rune::Runtime<EmbedState>`].
///
/// Works identically on desktop and `wasm32` for deterministic unit tests, layout queries, or
/// external runtimes stepping Rune directly.
pub struct HeadlessEmbed {
    rt: Runtime<EmbedState>,
    events: Arc<EventQueue>,
}

impl HeadlessEmbed {
    /// Creates a headless embedded host with default [`Limits`].
    pub fn new(viewport: (f32, f32), env: Env) -> Self {
        Self::with_limits(viewport, env, Limits::default())
    }

    /// Creates a headless embedded host enforcing custom [`Limits`].
    pub fn with_limits(viewport: (f32, f32), env: Env, limits: Limits) -> Self {
        let events = Arc::new(EventQueue::new(limits.max_events_queued));
        let mounted = Arc::new(AtomicBool::new(true));
        let state = EmbedState::with_shared(limits, Arc::clone(&events), mounted);
        let rt = Runtime::new(state, embed_view, sanitize_size(viewport), env);
        Self { rt, events }
    }

    /// Replaces the entire retained tree atomically.
    pub fn replace_tree(&mut self, tree: TreeSpec) -> Result<(), PatchError> {
        let mut out = Ok(());
        let mut tree = Some(tree);
        self.rt.update_if(|state, _tx| {
            let Some(spec) = tree.take() else {
                return false;
            };
            match state.replace_tree(spec) {
                Ok(()) => true,
                Err(err) => {
                    out = Err(err);
                    false
                }
            }
        });
        out
    }

    /// Applies an incremental [`Patch`] and flushes any imperative `Tx` commands.
    pub fn apply_patch(&mut self, patch: &Patch) -> Result<bool, PatchError> {
        self.apply_ops(&patch.ops)
    }

    /// Applies a slice of incremental [`TreeOp`]s and flushes any imperative `Tx` commands.
    pub fn apply_ops(&mut self, ops: &[TreeOp]) -> Result<bool, PatchError> {
        let mut out = Ok(false);
        self.rt
            .update_if(|state, tx| match state.apply_ops(ops, tx) {
                Ok(changed) => {
                    out = Ok(changed);
                    changed
                }
                Err(err) => {
                    out = Err(err);
                    false
                }
            });
        out
    }

    /// Replaces the set of nodes watched for [`EmbedEvent::LayoutRect`] events.
    pub fn want_rects(
        &mut self,
        ids: impl IntoIterator<Item = NodeId>,
    ) -> Result<bool, PatchError> {
        let ids: Vec<NodeId> = ids.into_iter().collect();
        let mut out = Ok(false);
        self.rt.update_if(|state, _tx| match state.want_rects(ids) {
            Ok(changed) => {
                out = Ok(changed);
                changed
            }
            Err(err) => {
                out = Err(err);
                false
            }
        });
        out
    }

    /// Requests keyboard focus on node `id`.
    pub fn focus(&mut self, id: NodeId, ring: bool) -> Result<(), PatchError> {
        self.apply_ops(&[TreeOp::Focus { id, ring }]).map(|_| ())
    }

    /// Clears keyboard focus.
    pub fn blur(&mut self) {
        self.rt.update_if(|_state, tx| {
            tx.blur();
            false
        });
    }

    /// Scrolls container `id` to `(x, y)` in logical points.
    pub fn scroll_to(
        &mut self,
        id: NodeId,
        x: f32,
        y: f32,
        instant: bool,
    ) -> Result<(), PatchError> {
        self.apply_ops(&[TreeOp::ScrollTo { id, x, y, instant }])
            .map(|_| ())
    }

    /// Scrolls enclosing scroll viewports to reveal `id`.
    pub fn scroll_into_view(&mut self, id: NodeId) -> Result<(), PatchError> {
        self.apply_ops(&[TreeOp::ScrollIntoView { id }]).map(|_| ())
    }

    /// Dispatches one canonical [`HostCommand`]. Returns `Ok(false)` on [`HostCommand::Unmount`].
    pub fn dispatch(&mut self, cmd: HostCommand) -> Result<bool, PatchError> {
        match cmd {
            HostCommand::ReplaceTree { tree } => {
                self.replace_tree(tree)?;
                Ok(true)
            }
            HostCommand::Patch { ops } => {
                self.apply_ops(&ops)?;
                Ok(true)
            }
            HostCommand::WantRects { ids } => {
                self.want_rects(ids)?;
                Ok(true)
            }
            HostCommand::Focus { id, ring } => {
                self.focus(id, ring)?;
                Ok(true)
            }
            HostCommand::Blur => {
                self.blur();
                Ok(true)
            }
            HostCommand::ScrollTo { id, x, y, instant } => {
                self.scroll_to(id, x, y, instant)?;
                Ok(true)
            }
            HostCommand::ScrollIntoView { id } => {
                self.scroll_into_view(id)?;
                Ok(true)
            }
            HostCommand::Unmount => {
                self.rt.state.mark_unmounted();
                Ok(false)
            }
        }
    }

    /// Steps the runtime forward by `dt` seconds.
    pub fn frame(&mut self, dt: f64) -> bool {
        self.rt.frame(dt)
    }

    /// Attempts to click the visible centre of node `id`.
    pub fn try_click_node(&mut self, id: NodeId) -> Result<(), ClickError> {
        self.rt.try_click(&id.element_key())
    }

    /// Clicks the visible centre of node `id`, panicking if it is not live or clickable.
    #[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
    pub fn click_node(&mut self, id: NodeId) {
        self.rt.click(&id.element_key());
    }

    /// Sends a logical key event into the runtime.
    pub fn key(&mut self, ev: KeyEvent) {
        self.rt.key(ev);
    }

    /// Moves the pointer to `(x, y)` in logical points.
    pub fn pointer_move(&mut self, x: f32, y: f32) {
        self.rt.pointer_move(x, y);
    }

    /// Presses the primary pointer button at `(x, y)` in logical points.
    pub fn pointer_down(&mut self, x: f32, y: f32) {
        self.rt.pointer_down(x, y);
    }

    /// Releases the primary pointer button at `(x, y)` in logical points.
    pub fn pointer_up(&mut self, x: f32, y: f32) {
        self.rt.pointer_up(x, y);
    }

    /// Returns the last presented rectangle `[x, y, w, h]` for node `id`, if mounted.
    pub fn node_rect(&self, id: NodeId) -> Option<[f32; 4]> {
        self.rt.presented(&id.element_key()).map(|(rect, _)| rect)
    }

    /// Drains all buffered [`EmbedEvent`]s in FIFO order.
    pub fn drain_events(&self) -> Vec<EmbedEvent> {
        self.events.drain()
    }

    /// Number of dropped buffered events.
    pub fn dropped_events(&self) -> u64 {
        self.events.dropped()
    }

    /// Registers a `Send` callback invoked immediately on each emitted [`EmbedEvent`].
    pub fn set_on_event(&self, cb: impl FnMut(EmbedEvent) + Send + 'static) {
        self.events.set_callback(cb);
    }

    /// Clears any installed event callback.
    pub fn clear_on_event(&self) {
        self.events.clear_callback();
    }

    /// Borrows the retained [`TreeStore`].
    #[inline]
    pub fn store(&self) -> &TreeStore {
        self.rt.state.store()
    }

    /// Borrows the underlying [`rune::Runtime<EmbedState>`].
    #[inline]
    pub fn runtime(&self) -> &Runtime<EmbedState> {
        &self.rt
    }

    /// Mutably borrows the underlying [`rune::Runtime<EmbedState>`].
    #[inline]
    pub fn runtime_mut(&mut self) -> &mut Runtime<EmbedState> {
        &mut self.rt
    }
}
