//! Narrow, non-`dyn` runtime boundary (`SemanticView`, `SemanticHost`) exposed to `crate::a11y`.
//! Keeping this adapter and the thin `RuntimeCore` forwarders (`forward.rs`) inside `runtime`
//! eliminates external `impl RuntimeCore` blocks and direct private-field reads from `a11y/`.

use rune_motion::NodeId;

use crate::a11y::Announcement;
use crate::a11y::actions::A11yAct;
use crate::a11y::semantic::{QueuedActionFence, SemanticRevision};
use crate::a11y::tree::A11yTree;
use crate::edit::{EditOutcome, TextEdit};
use crate::el::virtual_list::VirtualList;
use crate::el::{PointerEvent, Tx};
use crate::runtime::types::ScrollState;
use crate::runtime::{AppDriver, HashMap, Node, RuntimeCore};

mod forward;

/// Order-sensitive non-zero hash over active modal `(node_id, optional_host_id)` pairs; returns
/// `0` only when no modal layer is active.
#[inline]
pub(crate) fn hash_modal_layers(layers: impl ExactSizeIterator<Item = (u64, Option<u64>)>) -> u64 {
    let len = layers.len();
    if len == 0 {
        return 0;
    }
    let mut h = 0xcbf2_9ce4_8422_2325u64 ^ (len as u64);
    for (id, host) in layers {
        h = (h.rotate_left(5) ^ id).wrapping_mul(0x517c_c1b7_2722_0a95);
        let (has_host, host_id) = match host {
            Some(hid) => (1u64, hid),
            None => (0u64, 0u64),
        };
        h = (h.rotate_left(5) ^ has_host).wrapping_mul(0x517c_c1b7_2722_0a95);
        h = (h.rotate_left(5) ^ host_id).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
    h.max(1)
}

/// Read-only, `Copy`, pointer-sized view over [`RuntimeCore`] for accessibility tree walks,
/// fingerprints, node building, text extraction, and relation queries.
#[derive(Clone, Copy)]
pub(crate) struct SemanticView<'a> {
    core: &'a RuntimeCore,
}

impl<'a> SemanticView<'a> {
    #[inline(always)]
    pub(crate) fn nodes(self) -> &'a [Node] {
        &self.core.tree.nodes
    }

    #[inline(always)]
    pub(crate) fn node_tables(self) -> &'a crate::runtime::types::NodeTables {
        &self.core.tree.tables
    }

    #[inline(always)]
    pub(crate) fn node_inset(self, n: &Node) -> [f32; 4] {
        self.core.tree.tables.node_inset(n)
    }

    #[inline(always)]
    pub(crate) fn drawn(self) -> &'a [[f32; 4]] {
        &self.core.paint.drawn
    }

    #[inline(always)]
    pub(crate) fn drawn_scale(self) -> &'a [f32] {
        &self.core.paint.drawn_scale
    }

    #[inline(always)]
    pub(crate) fn scrolls(self) -> &'a HashMap<NodeId, ScrollState> {
        &self.core.scroll.scrolls
    }

    #[inline(always)]
    pub(crate) fn scroll_state(self, id: NodeId) -> Option<&'a ScrollState> {
        self.core.scroll.scrolls.get(&id)
    }

    #[inline(always)]
    pub(crate) fn has_scroll(self, id: NodeId) -> bool {
        self.core.scroll.scrolls.contains_key(&id)
    }

    #[inline(always)]
    pub(crate) fn content_to_window_f64(self, i: usize, v: [f64; 2]) -> [f64; 2] {
        self.core.content_to_window_f64(i, v)
    }

    #[inline(always)]
    pub(crate) fn input_scroll(self, path: &str) -> Option<f32> {
        self.core.edit.input_scroll.get(path).copied()
    }

    #[inline(always)]
    pub(crate) fn virtual_list(self, path: &str) -> Option<&'a VirtualList> {
        self.core.commit.virtuals.get(path)
    }

    #[inline(always)]
    pub(crate) fn has_virtuals(self) -> bool {
        !self.core.commit.virtuals.is_empty()
    }

    #[inline(always)]
    pub(crate) fn contains_virtual(self, path: &str) -> bool {
        self.core.commit.virtuals.contains_key(path)
    }

    #[inline(always)]
    pub(crate) fn commits(self) -> u64 {
        self.core.commit.commits
    }

    #[inline(always)]
    pub(crate) fn needs_commit(self) -> bool {
        self.core.needs_commit()
    }

    #[inline(always)]
    pub(crate) fn web_focus(self) -> bool {
        self.core.commit.defaults.web_focus
    }

    #[inline(always)]
    pub(crate) fn a11y_view_seen(self) -> Option<bool> {
        self.core.commit.a11y_view()
    }

    #[inline(always)]
    pub(crate) fn live_text_gen(self) -> u64 {
        self.core.frame.live_text_gen
    }

    #[inline(always)]
    pub(crate) fn nodes_gen(self) -> u64 {
        self.core.tree.nodes_gen()
    }

    #[inline(always)]
    pub(crate) fn has_sticky(self) -> bool {
        self.core.tree.has_sticky()
    }

    #[inline(always)]
    pub(crate) fn index_of_id(self, id: NodeId) -> Option<usize> {
        self.core.tree.index_of_id(id)
    }

    #[inline(always)]
    pub(crate) fn node_index(self, path: &str) -> Option<usize> {
        self.core.node_index(path)
    }

    #[inline(always)]
    pub(crate) fn portal_roots(self) -> Option<&'a [usize]> {
        self.core.tree.portal_roots()
    }

    #[inline(always)]
    pub(crate) fn is_descendant(self, i: usize, ancestor: usize) -> bool {
        self.core.tree.is_descendant(i, ancestor)
    }

    #[inline(always)]
    pub(crate) fn tree_subtree_end(self, root: usize) -> usize {
        self.core.tree.subtree_end(root)
    }

    #[inline(always)]
    pub(crate) fn subtree_end(self, root: usize) -> usize {
        self.core.subtree_end(root)
    }

    #[inline(always)]
    pub(crate) fn scene_contains(self, id: NodeId) -> bool {
        self.core.scene.contains(id)
    }

    #[inline(always)]
    pub(crate) fn has_exiting(self) -> bool {
        !self.core.scene.exiting().is_empty()
    }

    #[inline(always)]
    pub(crate) fn is_exiting(self, id: NodeId) -> bool {
        self.core.is_exiting(id)
    }

    #[inline(always)]
    pub(crate) fn subtree_exiting(self, i: usize) -> bool {
        self.core.subtree_exiting(i)
    }

    #[inline(always)]
    pub(crate) fn animating(self) -> bool {
        self.core.animating
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline(always)]
    pub(crate) fn anim_sources(self) -> u16 {
        self.core.motion.anim_sources()
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline(always)]
    pub(crate) fn a11y_commit_why(self) -> u16 {
        self.core.commit.a11y_commit_why()
    }

    #[inline(always)]
    pub(crate) fn modal_signature(self) -> u64 {
        let Some(scope) = self.core.kbd.modal_scope.as_ref() else {
            return 0;
        };
        let nodes = &self.core.tree.nodes;
        hash_modal_layers(scope.layers.iter().map(|layer| {
            let id = nodes.get(layer.index).map_or(0, |n| n.id.0);
            let host = layer.host.and_then(|hi| nodes.get(hi)).map(|n| n.id.0);
            (id, host)
        }))
    }

    #[inline(always)]
    pub(crate) fn viewport(self) -> (f32, f32) {
        self.core.viewport
    }

    #[inline(always)]
    pub(crate) fn scale(self) -> f32 {
        self.core.env.scale
    }

    #[inline(always)]
    pub(crate) fn window_title(self) -> Option<&'a str> {
        self.core.host.window_title.current()
    }

    #[inline(always)]
    pub(crate) fn help_tooltip(self) -> Option<(&'a str, [f32; 4])> {
        self.core.help_tooltip()
    }

    #[inline(always)]
    pub(crate) fn node_help_text(self, i: usize) -> Option<&'a str> {
        self.core.node_help_text(i)
    }

    #[inline(always)]
    pub(crate) fn announcement(self) -> &'a Announcement {
        &self.core.host.announcement
    }

    #[inline(always)]
    pub(crate) fn a11y(self) -> Option<&'a A11yTree> {
        self.core.host.a11y()
    }

    #[cfg(test)]
    #[inline(always)]
    pub(crate) fn last_semantic_revision(self) -> SemanticRevision {
        self.core.host.a11y_revision()
    }

    #[inline(always)]
    pub(crate) fn allowed(self, i: usize) -> bool {
        self.core.allowed(i)
    }

    #[inline(always)]
    pub(crate) fn can_focus(self, i: usize) -> bool {
        self.core.can_focus(i)
    }

    #[inline(always)]
    pub(crate) fn takes_focus(self, n: &Node) -> bool {
        self.core.takes_focus(n)
    }

    #[inline(always)]
    pub(crate) fn focused_index(self) -> Option<usize> {
        self.core.focused_index()
    }

    #[inline(always)]
    pub(crate) fn focus_path(self) -> Option<&'a str> {
        self.core.kbd.focus.path()
    }

    #[inline(always)]
    pub(crate) fn link_focus(self) -> Option<usize> {
        self.core.link_focus()
    }

    #[inline(always)]
    pub(crate) fn focus_group(self, i: usize) -> Option<usize> {
        self.core.focus_group(i)
    }

    #[inline(always)]
    pub(crate) fn node_disabled(self, i: usize) -> bool {
        self.core.node_disabled(i)
    }

    #[inline(always)]
    pub(crate) fn node_is_secure(self, i: usize) -> bool {
        self.core.tree.node_is_secure(i)
    }

    #[inline(always)]
    pub(crate) fn is_node_read_only(self, i: usize) -> bool {
        self.core.is_node_read_only(i)
    }

    #[inline(always)]
    pub(crate) fn has_image_menu(self, i: usize) -> bool {
        self.core.has_image_menu(i)
    }

    #[inline(always)]
    pub(crate) fn ancestor_has_secondary_press(self, i: usize) -> bool {
        self.core.ancestor_has_secondary_press(i)
    }

    #[inline(always)]
    pub(crate) fn has_anchor(self, i: usize) -> bool {
        self.core.has_anchor(i)
    }

    #[inline(always)]
    pub(crate) fn anchor_of(self, overlay: usize) -> Option<usize> {
        self.core.anchor_of(overlay)
    }

    #[inline(always)]
    pub(crate) fn has_sticky_at(self, i: usize) -> bool {
        self.core.sticky_of(i).is_some()
    }

    #[inline(always)]
    pub(crate) fn is_scoped_modal(self, i: usize) -> bool {
        self.core.is_scoped_modal(i)
    }

    #[inline(always)]
    pub(crate) fn active_modal(self) -> Option<usize> {
        self.core.active_modal()
    }

    #[inline(always)]
    pub(crate) fn active_modals(self) -> Vec<usize> {
        self.core.active_modals()
    }

    #[inline(always)]
    pub(crate) fn modal_member(self, i: usize) -> bool {
        self.core.modal_member(i)
    }

    #[inline(always)]
    pub(crate) fn enclosing_portal_owner_index(self, i: usize) -> Option<usize> {
        self.core.enclosing_portal_owner_index(i)
    }

    #[inline(always)]
    pub(crate) fn is_caret_browsing_node(self, n: &Node) -> bool {
        self.core.is_caret_browsing_node(n)
    }

    #[inline(always)]
    pub(crate) fn is_caret_row_stops_host(self, n: &Node) -> bool {
        self.core.is_caret_row_stops_host(n)
    }

    #[inline(always)]
    pub(crate) fn caret_browse_endpoints(self) -> Option<(usize, usize, usize, usize, usize)> {
        self.core.caret_browse_endpoints()
    }

    #[inline(always)]
    pub(crate) fn caret_row_owner(self, host: usize, node: usize) -> Option<usize> {
        self.core.caret_row_owner(host, node)
    }

    #[inline(always)]
    pub(crate) fn caret_browsing_contains(self, host: usize, text_node: usize) -> bool {
        self.core.caret_browsing_contains(host, text_node)
    }

    #[inline(always)]
    pub(crate) fn drawn_box(self, i: usize) -> [f32; 4] {
        self.core.drawn_box(i)
    }

    #[inline(always)]
    pub(crate) fn link_boxes(self, i: usize, rect: [f32; 4]) -> Vec<(usize, [f32; 4])> {
        self.core.link_boxes(i, rect)
    }

    #[inline(always)]
    pub(crate) fn link_boxes_for(
        self,
        i: usize,
        k: usize,
        rect: [f32; 4],
    ) -> Vec<(usize, [f32; 4])> {
        self.core.link_boxes_for(i, k, rect)
    }

    #[inline(always)]
    pub(crate) fn inline_icon_boxes(self, i: usize, rect: [f32; 4]) -> Vec<(usize, [f32; 4])> {
        self.core.inline_icon_boxes(i, rect)
    }

    #[inline(always)]
    pub(crate) fn live_named(self, key: &str) -> Option<usize> {
        self.core.live_named(None, key)
    }

    #[inline(always)]
    pub(crate) fn pointer_event(self, i: usize, x: f32, y: f32) -> PointerEvent {
        self.core.pointer_event(i, x, y)
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline(always)]
    pub(crate) fn motion_active(self) -> bool {
        self.core.a11y_scroll_active()
            || self.core.pointer_captured()
            || self.core.is_app_dragging()
            || self.core.has_active_drag_out()
    }
}

/// Narrow mutable boundary over [`RuntimeCore`] for accessibility lifecycle, tree-cache updates,
/// announcement delivery, system-preference refreshes, and action queueing/execution.
pub(crate) struct SemanticHost<'a> {
    core: &'a mut RuntimeCore,
}

impl<'a> SemanticHost<'a> {
    #[inline(always)]
    pub(crate) fn view(&self) -> SemanticView<'_> {
        SemanticView { core: self.core }
    }

    #[inline(always)]
    pub(crate) fn a11y(&self) -> Option<&A11yTree> {
        self.core.host.a11y()
    }

    #[inline(always)]
    pub(crate) fn a11y_mut(&mut self) -> Option<&mut A11yTree> {
        self.core.host.a11y_mut()
    }

    #[inline(always)]
    pub(crate) fn a11y_or_insert(&mut self) -> &mut A11yTree {
        self.core.host.a11y_or_insert()
    }

    #[inline(always)]
    pub(crate) fn deactivate_a11y(&mut self) {
        self.core.host.a11y_deactivate();
    }

    #[inline(always)]
    pub(crate) fn next_semantic_revision(&mut self) -> SemanticRevision {
        self.core.host.next_a11y_revision()
    }

    /// Split-borrows immutable node/paint slices alongside `&mut A11yTree` for stamp computation
    /// without `mem::take` or allocation.
    #[inline(always)]
    pub(crate) fn with_stamp_slices<R>(
        &mut self,
        f: impl FnOnce(&[Node], &[[f32; 4]], &[f32], &mut A11yTree) -> R,
    ) -> Option<R> {
        let tree = self.core.host.a11y_mut()?;
        Some(f(
            &self.core.tree.nodes,
            &self.core.paint.drawn,
            &self.core.paint.drawn_scale,
            tree,
        ))
    }

    #[inline(always)]
    pub(crate) fn announcement_mut(&mut self) -> &mut Announcement {
        &mut self.core.host.announcement
    }

    #[inline(always)]
    pub(crate) fn invalidate(&mut self) {
        self.core.invalidate();
    }

    #[inline(always)]
    pub(crate) fn mark_dirty(&mut self) {
        self.core.commit.dirty = true;
    }

    #[inline(always)]
    pub(crate) fn clear_a11y_commit_why(&mut self) {
        self.core.commit.clear_a11y_commit_why();
    }

    #[inline(always)]
    pub(crate) fn schedule_immediate_wake(&mut self) {
        self.core.schedule_wakes([std::time::Duration::ZERO]);
    }

    /// Re-samples OS accessibility preferences into runtime state. Returns `true` when this call
    /// transitioned `commit.dirty` from `false` to `true`.
    pub(crate) fn refresh_system_preferences(&mut self) -> bool {
        let was_dirty = self.core.commit.dirty;
        self.core
            .set_system_reduced_motion(crate::platform::preferences::reduced_motion());
        self.core
            .set_system_caret_blink(crate::platform::caret_blink::current());
        let contrast = crate::platform::preferences::contrast();
        self.core.set_system_contrast(contrast);
        self.core.set_system_increased_contrast(
            crate::platform::preferences::increased_contrast_with(contrast.is_some()),
        );
        self.core
            .set_system_text_scale(crate::platform::text_scale::current());
        self.core
            .set_system_reduced_transparency(crate::platform::preferences::reduced_transparency());
        !was_dirty && self.core.commit.dirty
    }

    #[inline(always)]
    pub(crate) fn queue_a11y(&mut self, path: String, act: A11yAct, fence: QueuedActionFence) {
        self.core.queue_a11y_fenced(path, act, fence);
    }

    #[inline(always)]
    pub(crate) fn queue_a11y_press(&mut self, path: String, fence: QueuedActionFence) {
        self.core.queue_a11y_press_fenced(path, fence);
    }

    #[inline(always)]
    pub(crate) fn queue_a11y_secondary_press(
        &mut self,
        path: String,
        ev: PointerEvent,
        fence: QueuedActionFence,
    ) {
        self.core.queue_a11y_secondary_press_fenced(path, ev, fence);
    }

    #[inline(always)]
    pub(crate) fn queue_a11y_link(&mut self, path: String, link: usize, fence: QueuedActionFence) {
        self.core.queue_a11y_link_fenced(path, link, fence);
    }

    #[inline(always)]
    pub(crate) fn queue_a11y_link_secondary(
        &mut self,
        path: String,
        link: usize,
        ev: PointerEvent,
        fence: QueuedActionFence,
    ) {
        self.core
            .queue_a11y_link_secondary_fenced(path, link, ev, fence);
    }

    #[inline(always)]
    pub(crate) fn clear_a11y_proxy_actions(&mut self) {
        self.core.clear_a11y_proxy_actions();
    }

    #[inline(always)]
    pub(crate) fn clear_revisioned_a11y_actions(&mut self) {
        self.core.clear_revisioned_a11y_actions();
    }

    #[inline(always)]
    pub(crate) fn clear_a11y_steps(&mut self, path: &str) -> bool {
        self.core.clear_a11y_steps(path)
    }

    #[inline(always)]
    pub(crate) fn set_focus(
        &mut self,
        app: &mut dyn AppDriver,
        path: Option<String>,
        keyboard: bool,
    ) {
        self.core.set_focus(app, path, keyboard);
    }

    #[inline(always)]
    pub(crate) fn set_link_focus(&mut self, link: usize) {
        self.core.set_link_focus(link);
    }

    #[inline(always)]
    pub(crate) fn set_caret_browse_selection(
        &mut self,
        app: &mut dyn AppDriver,
        host_path: &str,
        anchor_path: String,
        anchor: usize,
        focus_path: String,
        focus: usize,
    ) -> bool {
        self.core
            .set_caret_browse_selection(app, host_path, anchor_path, anchor, focus_path, focus)
    }

    #[inline(always)]
    pub(crate) fn with_focused(
        &mut self,
        app: &mut dyn AppDriver,
        f: impl FnOnce(&mut TextEdit) -> EditOutcome,
        tx: &mut Tx,
    ) -> bool {
        self.core.with_focused(app, f, tx)
    }

    #[inline(always)]
    pub(crate) fn log_event(&mut self, build: impl FnOnce() -> String) {
        if self.core.frame.record_events() || self.core.frame.tracing_channels() {
            crate::runtime::event_log::push(&mut self.core.events, build());
        }
    }
}
