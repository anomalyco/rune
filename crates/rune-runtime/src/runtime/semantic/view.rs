//! `SemanticView` read accessors over `RuntimeCore`.

use rune_motion::NodeId;

use super::{SemanticView, hash_modal_layers};
use crate::a11y::Announcement;
use crate::el::PointerEvent;
use crate::el::virtual_list::VirtualList;
use crate::runtime::types::ScrollState;
use crate::runtime::{HashMap, Node};

impl<'a> SemanticView<'a> {
    #[inline(always)]
    #[track_caller]
    #[doc(hidden)] pub fn node(self, i: usize) -> &'a Node {
        self.core.tree.node(i)
    }

    #[inline(always)]
    #[doc(hidden)] pub fn get_node(self, i: usize) -> Option<&'a Node> {
        self.core.tree.get_node(i)
    }

    #[inline(always)]
    #[doc(hidden)] pub fn tree(self) -> &'a crate::runtime::types::TreeState {
        &self.core.tree
    }

    #[inline(always)]
    #[doc(hidden)] pub fn live_len(self) -> usize {
        self.core.tree.live_len()
    }

    #[inline(always)]
    #[doc(hidden)] pub fn is_empty(self) -> bool {
        self.core.tree.is_empty()
    }

    #[inline(always)]
    #[doc(hidden)] pub fn slot_cap(self) -> usize {
        self.core.tree.slot_cap()
    }

    #[inline(always)]
    #[doc(hidden)] pub fn present_count(self) -> usize {
        self.core.tree.present_count()
    }

    #[inline(always)]
    #[doc(hidden)] pub fn exiting_count(self) -> usize {
        self.core.tree.exiting_count()
    }

    #[inline(always)]
    #[doc(hidden)] pub fn is_alive(self, i: usize) -> bool {
        self.core.tree.is_alive(i)
    }

    #[inline(always)]
    #[doc(hidden)] pub fn storage_ptr(self) -> usize {
        self.core.tree.storage_ptr()
    }

    #[inline(always)]
    #[doc(hidden)] pub fn root_slot(self) -> Option<usize> {
        self.core.tree.root_slot()
    }

    #[inline(always)]
    #[doc(hidden)] pub fn is_present(self, i: usize) -> bool {
        self.core.tree.is_present(i)
    }

    #[inline(always)]
    #[doc(hidden)] pub fn is_slot_exiting(self, i: usize) -> bool {
        self.core.tree.is_exiting(i)
    }

    #[inline(always)]
    #[doc(hidden)] pub fn exiting_slots(self) -> crate::runtime::types::ExitingSlots<'a> {
        self.core.tree.exiting_slots()
    }

    #[inline(always)]
    #[doc(hidden)] pub fn contains_descendant(self, ancestor: usize, candidate: usize) -> bool {
        self.core.tree.contains_descendant(ancestor, candidate)
    }

    #[inline(always)]
    #[doc(hidden)] pub fn next_sibling(self, i: usize) -> Option<usize> {
        self.core.tree.next_sibling(i)
    }

    #[inline(always)]
    #[doc(hidden)] pub fn prev_sibling(self, i: usize) -> Option<usize> {
        self.core.tree.prev_sibling(i)
    }

    #[inline(always)]
    #[doc(hidden)] pub fn children(self, parent: usize) -> crate::runtime::types::ChildrenIter<'a> {
        self.core.tree.children(parent)
    }

    #[inline(always)]
    #[doc(hidden)] pub fn children_rev(
        self,
        parent: usize,
    ) -> crate::runtime::types::ChildrenRevIter<'a> {
        self.core.tree.children_rev(parent)
    }

    #[inline(always)]
    #[doc(hidden)] pub fn walk_present(self) -> crate::runtime::types::PreorderIter<'a> {
        self.core.tree.walk_present()
    }

    #[inline(always)]
    #[doc(hidden)] pub fn walk_preorder(
        self,
        root: usize,
    ) -> crate::runtime::types::PreorderIter<'a> {
        self.core.tree.walk_preorder(root)
    }

    #[inline(always)]
    #[doc(hidden)] pub fn walk_preorder_skip(
        self,
        root: usize,
    ) -> crate::runtime::types::PreorderCursor<'a> {
        self.core.tree.walk_preorder_skip(root)
    }

    #[inline(always)]
    #[doc(hidden)] pub fn first_child(self, i: usize) -> Option<usize> {
        self.core.tree.first_child(i)
    }

    #[inline(always)]
    #[doc(hidden)] pub fn last_child(self, i: usize) -> Option<usize> {
        self.core.tree.last_child(i)
    }

    #[inline(always)]
    #[doc(hidden)] pub fn parent_of(self, i: usize) -> Option<usize> {
        self.core.tree.parent_of(i)
    }

    #[inline(always)]
    #[doc(hidden)] pub fn subtree_skip_next(self, root: usize) -> Option<usize> {
        self.core.tree.subtree_skip_next(root)
    }

    #[inline(always)]
    #[doc(hidden)] pub fn topo(self) -> &'a [crate::runtime::types::SlotTopo] {
        self.core.tree.topo()
    }

    #[inline(always)]
    #[doc(hidden)] pub fn walk_nodes(self) -> impl Iterator<Item = (usize, &'a Node)> + 'a {
        self.core.tree.walk_nodes()
    }

    #[inline(always)]
    #[doc(hidden)] pub fn walk_nodes_rev(self) -> impl Iterator<Item = (usize, &'a Node)> + 'a {
        self.core.tree.walk_nodes_rev()
    }

    #[inline(always)]
    #[doc(hidden)] pub fn iter_slot_nodes(self) -> crate::runtime::types::SlotNodesIter<'a> {
        self.core.tree.iter_slot_nodes()
    }

    #[inline(always)]
    #[doc(hidden)] pub fn topo_is_synced(self) -> bool {
        self.core.tree.topo_is_synced()
    }

    #[inline(always)]
    #[doc(hidden)] pub fn node_tables(self) -> &'a crate::runtime::types::NodeTables {
        &self.core.tree.tables
    }

    #[inline(always)]
    #[doc(hidden)] pub fn node_inset(self, n: &Node) -> [f32; 4] {
        self.core.node_inset(n)
    }

    #[inline(always)]
    #[doc(hidden)] pub fn node_size(self, n: &Node) -> (f32, f32) {
        self.core.node_size(n)
    }

    #[inline(always)]
    #[doc(hidden)] pub fn geom(self) -> crate::runtime::types::NodeGeom<'a> {
        self.core.geom()
    }

    #[inline(always)]
    #[doc(hidden)] pub fn node_lang(self, n: &Node) -> Option<crate::text::Language> {
        self.core.tree.tables.node_lang(n)
    }

    #[inline(always)]
    #[doc(hidden)] pub fn drawn(self) -> &'a [[f32; 4]] {
        &self.core.paint.drawn
    }

    #[inline(always)]
    #[doc(hidden)] pub fn drawn_at(self, i: usize) -> [f32; 4] {
        self.core.spatial_offset_xywh(i, self.core.paint.drawn[i])
    }

    #[inline(always)]
    #[doc(hidden)] pub fn drawn_get(self, i: usize) -> Option<[f32; 4]> {
        self.core.paint.drawn.get(i).copied().map(|d| self.core.spatial_offset_xywh(i, d))
    }

    #[inline(always)]
    #[doc(hidden)] pub fn has_spatial_nodes(self) -> bool {
        self.core.paint.spatial.is_active()
    }

    #[inline(always)]
    #[doc(hidden)] pub fn drawn_scale(self) -> &'a [f32] {
        &self.core.paint.drawn_scale
    }

    #[inline(always)]
    #[doc(hidden)] pub fn drawn_gen(self) -> u64 {
        self.core.paint.drawn_gen()
    }

    #[inline(always)]
    #[doc(hidden)] pub fn scrolls(self) -> &'a HashMap<NodeId, ScrollState> {
        &self.core.scroll.scrolls
    }

    #[inline(always)]
    #[doc(hidden)] pub fn scroll_state(self, id: NodeId) -> Option<&'a ScrollState> {
        self.core.scroll.scrolls.get(&id)
    }

    #[inline(always)]
    #[doc(hidden)] pub fn has_scroll(self, id: NodeId) -> bool {
        self.core.scroll.scrolls.contains_key(&id)
    }

    #[inline(always)]
    #[doc(hidden)] pub fn content_to_window_f64(self, i: usize, v: [f64; 2]) -> [f64; 2] {
        self.core.content_to_window_f64(i, v)
    }

    #[inline(always)]
    #[doc(hidden)] pub fn input_scroll(self, path: &str) -> Option<f32> {
        self.core.edit.input_scroll.get(path).copied()
    }

    #[inline(always)]
    #[doc(hidden)] pub fn virtual_list(self, path: &str) -> Option<&'a VirtualList> {
        self.core.commit.virtuals.get(path)
    }

    #[inline(always)]
    #[doc(hidden)] pub fn has_virtuals(self) -> bool {
        !self.core.commit.virtuals.is_empty()
    }

    #[inline(always)]
    #[doc(hidden)] pub fn contains_virtual(self, path: &str) -> bool {
        self.core.commit.virtuals.contains_key(path)
    }

    #[inline(always)]
    #[doc(hidden)] pub fn commits(self) -> u64 {
        self.core.commit.commits
    }

    #[inline(always)]
    #[doc(hidden)] pub fn needs_commit(self) -> bool {
        self.core.needs_commit()
    }

    #[inline(always)]
    #[doc(hidden)] pub fn web_focus(self) -> bool {
        self.core.commit.defaults.web_focus
    }
    #[inline(always)]
    #[doc(hidden)] pub fn labelled_buttons_keep_text(self) -> bool { self.core.commit.defaults.labelled_buttons_keep_text }

    #[inline(always)]
    #[doc(hidden)] pub fn a11y_view_seen(self) -> Option<bool> {
        self.core.commit.a11y_view()
    }

    #[inline(always)]
    #[doc(hidden)] pub fn live_text_gen(self) -> u64 {
        self.core.frame.live_text_gen
    }

    #[inline(always)]
    #[doc(hidden)] pub fn live_paint_text_gen(self) -> u64 {
        self.core.frame.live_paint_text_gen
    }

    #[inline(always)]
    #[doc(hidden)] pub fn live_range_hash_delta(self) -> u64 {
        self.core.frame.live.range_hash_delta()
    }

    #[inline(always)]
    #[doc(hidden)] pub fn dirty_range_nodes(self) -> &'a [NodeId] {
        self.core.frame.live.dirty_ranges()
    }

    #[inline(always)]
    #[doc(hidden)] pub fn has_dirty_range_overflow(self) -> bool {
        self.core.frame.live.dirty_range_overflow()
    }

    #[inline(always)]
    #[doc(hidden)] pub fn live_layout_gen(self) -> u64 {
        self.core.frame.live_layout_gen
    }

    #[inline(always)]
    #[doc(hidden)] pub fn nodes_gen(self) -> u64 {
        self.core.tree.nodes_gen()
    }

    #[inline(always)]
    #[doc(hidden)] pub fn text_fill_gen(self) -> u64 {
        self.core.tree.text_fill_gen
    }

    #[inline(always)]
    #[doc(hidden)] pub fn a11y_deltas(self) -> &'a crate::runtime::memo_reuse::A11yDeltaTracker {
        &self.core.commit.a11y_reused
    }

    #[inline(always)]
    #[doc(hidden)] pub fn has_sticky(self) -> bool {
        self.core.tree.has_sticky()
    }

    #[inline(always)]
    #[doc(hidden)] pub fn index_of_id(self, id: NodeId) -> Option<usize> {
        self.core.tree.index_of_id(id)
    }

    #[inline(always)]
    #[doc(hidden)] pub fn node_index(self, path: &str) -> Option<usize> {
        self.core.node_index(path)
    }

    #[inline(always)]
    #[doc(hidden)] pub fn portal_roots(self) -> Option<&'a [usize]> {
        self.core.tree.portal_roots()
    }

    #[inline(always)]
    #[doc(hidden)] pub fn is_descendant(self, i: usize, ancestor: usize) -> bool {
        self.core.tree.is_descendant(i, ancestor)
    }

    #[inline(always)]
    #[doc(hidden)] pub fn scene_contains(self, id: NodeId) -> bool {
        self.core.scene_contains(id)
    }

    #[inline(always)]
    #[doc(hidden)] pub fn presence_gen(self) -> u64 {
        self.core.scene.presence_gen()
    }

    #[inline(always)]
    #[doc(hidden)] pub fn has_exiting(self) -> bool {
        !self.core.scene.exiting().is_empty()
    }

    #[inline(always)]
    #[doc(hidden)] pub fn exiting_len(self) -> usize {
        self.core.scene.exiting().len()
    }

    #[inline(always)]
    #[doc(hidden)] pub fn exiting_ids(self) -> &'a [NodeId] {
        self.core.scene.exiting()
    }

    #[inline(always)]
    #[doc(hidden)] pub fn is_exiting(self, id: NodeId) -> bool {
        self.core.is_exiting(id)
    }

    #[inline(always)]
    #[doc(hidden)] pub fn subtree_exiting(self, i: usize) -> bool {
        self.core.subtree_exiting(i)
    }

    #[inline(always)]
    #[doc(hidden)] pub fn animating(self) -> bool {
        self.core.animating
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline(always)]
    #[doc(hidden)] pub fn anim_sources(self) -> u16 {
        self.core.motion.anim_sources()
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline(always)]
    #[doc(hidden)] pub fn a11y_commit_why(self) -> u16 {
        self.core.commit.a11y_commit_why()
    }

    #[inline(always)]
    #[doc(hidden)] pub fn modal_signature(self) -> u64 {
        let Some(scope) = self.core.kbd.modal_scope.as_ref() else {
            return 0;
        };
        let tree = &self.core.tree;
        let mut sig = hash_modal_layers(scope.layers.iter().map(|layer| {
            let id = tree.get_node(layer.index).map_or(0, |n| n.id.0);
            let host = layer.host.and_then(|hi| tree.get_node(hi)).map(|n| n.id.0);
            (id, host)
        }));
        if let Some(exempt) = scope.exempt.as_deref() {
            let mut count = 0u64;
            for (i, &ex) in exempt.iter().enumerate() {
                if ex {
                    let id = tree.get_node(i).map_or(0, |n| n.id.0);
                    sig = (sig.rotate_left(5) ^ id).wrapping_mul(0x517c_c1b7_2722_0a95);
                    count += 1;
                }
            }
            if count > 0 {
                sig = (sig.rotate_left(5) ^ count).wrapping_mul(0x517c_c1b7_2722_0a95).max(1);
            }
        }
        sig
    }

    #[inline(always)]
    #[doc(hidden)] pub fn viewport(self) -> (f32, f32) {
        self.core.viewport
    }

    #[inline(always)]
    #[doc(hidden)] pub fn scale(self) -> f32 {
        self.core.env.scale
    }

    #[inline(always)]
    #[doc(hidden)] pub fn window_title(self) -> Option<&'a str> {
        self.core.host.window_title.current()
    }

    #[inline(always)]
    #[doc(hidden)] pub fn help_tooltip(self) -> Option<(&'a str, [f32; 4])> {
        self.core.help_tooltip()
    }

    #[inline(always)]
    #[doc(hidden)] pub fn node_help_text(self, i: usize) -> Option<&'a str> {
        self.core.node_help_text(i)
    }

    #[inline(always)]
    #[doc(hidden)] pub fn announcement(self) -> &'a Announcement {
        &self.core.host.announcement
    }

    #[inline(always)]
    #[doc(hidden)] pub fn a11y_slot(self) -> Option<&'a dyn super::A11yTreeSlot> {
        self.core.host.a11y_slot()
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline(always)]
    #[doc(hidden)] pub fn last_semantic_revision(self) -> super::SemanticRevision {
        self.core.host.a11y_revision()
    }

    #[inline(always)]
    #[doc(hidden)] pub fn allowed(self, i: usize) -> bool {
        self.core.allowed(i)
    }

    #[inline(always)]
    #[doc(hidden)] pub fn can_focus(self, i: usize) -> bool {
        self.core.can_focus(i)
    }

    #[inline(always)]
    #[doc(hidden)] pub fn textbox_input(self, i: usize) -> Option<usize> {
        self.core.textbox_input(i)
    }

    #[inline(always)]
    #[doc(hidden)] pub fn takes_focus(self, n: &Node) -> bool {
        self.core.takes_focus(n)
    }

    #[inline(always)]
    #[doc(hidden)] pub fn locally_focusable(self, n: &Node) -> bool {
        self.core.locally_focusable(n)
    }

    #[inline(always)]
    #[doc(hidden)] pub fn focused_index(self) -> Option<usize> {
        self.core.focused_index()
    }

    #[inline(always)]
    #[doc(hidden)] pub fn focus_path(self) -> Option<&'a str> {
        self.core.kbd.focus.path()
    }

    #[inline(always)]
    #[doc(hidden)] pub fn link_focus(self) -> Option<usize> {
        self.core.link_focus()
    }

    #[inline(always)]
    #[doc(hidden)] pub fn focus_group(self, i: usize) -> Option<usize> {
        self.core.focus_group(i)
    }

    #[inline(always)]
    #[doc(hidden)] pub fn node_disabled(self, i: usize) -> bool {
        self.core.node_disabled(i)
    }

    #[inline(always)]
    #[doc(hidden)] pub fn node_press_disabled(self, i: usize) -> bool {
        self.core.node_press_disabled(i)
    }

    #[inline(always)]
    #[doc(hidden)] pub fn node_is_secure(self, i: usize) -> bool {
        self.core.tree.node_is_secure(i)
    }

    #[inline]
    #[doc(hidden)] pub fn node_key_source(self, i: usize) -> Option<rune_core::A11ySourceLocation> {
        let loc = self.core.tree.key_index.source_of(self.core.tree.node(i).id.0)?;
        Some(rune_core::A11ySourceLocation::from_panic_location(loc))
    }

    #[inline(always)]
    #[doc(hidden)] pub fn is_node_read_only(self, i: usize) -> bool {
        self.core.is_node_read_only(i)
    }

    #[inline(always)]
    #[doc(hidden)] pub fn has_image_menu(self, i: usize) -> bool {
        self.core.has_image_menu(i)
    }

    #[inline(always)]
    #[doc(hidden)] pub fn ancestor_has_secondary_press(self, i: usize) -> bool {
        self.core.ancestor_has_secondary_press(i)
    }

    #[inline(always)]
    #[doc(hidden)] pub fn has_anchor(self, i: usize) -> bool {
        self.core.has_anchor(i)
    }

    #[inline(always)]
    #[doc(hidden)] pub fn anchor_of(self, overlay: usize) -> Option<usize> {
        self.core.anchor_of(overlay)
    }

    #[inline(always)]
    #[doc(hidden)] pub fn has_sticky_at(self, i: usize) -> bool {
        self.core.sticky_of(i).is_some()
    }

    #[inline(always)]
    #[doc(hidden)] pub fn is_scoped_modal(self, i: usize) -> bool {
        self.core.is_scoped_modal(i)
    }

    #[inline(always)]
    #[doc(hidden)] pub fn active_modal(self) -> Option<usize> {
        self.core.active_modal()
    }

    #[inline(always)]
    #[doc(hidden)] pub fn active_modals(self) -> Vec<usize> {
        self.core.active_modals()
    }

    #[inline(always)]
    #[doc(hidden)] pub fn modal_member(self, i: usize) -> bool {
        self.core.modal_member(i)
    }

    #[inline(always)]
    #[doc(hidden)] pub fn enclosing_portal_owner_index(self, i: usize) -> Option<usize> {
        self.core.enclosing_portal_owner_index(i)
    }

    #[inline(always)]
    #[doc(hidden)] pub fn is_caret_browsing_node(self, n: &Node) -> bool {
        self.core.is_caret_browsing_node(n)
    }

    #[inline(always)]
    #[doc(hidden)] pub fn is_caret_row_stops_host(self, n: &Node) -> bool {
        self.core.is_caret_row_stops_host(n)
    }

    #[inline(always)]
    #[doc(hidden)] pub fn caret_browse_endpoints(self) -> Option<(usize, usize, usize, usize, usize)> {
        self.core.caret_browse_endpoints()
    }

    #[inline(always)]
    #[doc(hidden)] pub fn selection_group_endpoints(self) -> Option<(usize, usize, usize, usize, usize)> {
        self.core.selection_group_endpoints()
    }

    #[inline(always)]
    #[doc(hidden)] pub fn caret_row_owner(self, host: usize, node: usize) -> Option<usize> {
        self.core.caret_row_owner(host, node)
    }

    #[inline(always)]
    #[doc(hidden)] pub fn caret_browsing_contains(self, host: usize, text_node: usize) -> bool {
        self.core.caret_browsing_contains(host, text_node)
    }

    #[inline(always)]
    #[doc(hidden)] pub fn drawn_box(self, i: usize) -> [f32; 4] {
        self.core.drawn_box(i)
    }

    #[inline(always)]
    #[doc(hidden)] pub fn link_boxes(self, i: usize, rect: [f32; 4]) -> Vec<(usize, [f32; 4])> {
        self.core.link_boxes(i, rect)
    }

    #[inline(always)]
    #[doc(hidden)] pub fn link_boxes_for(
        self,
        i: usize,
        k: usize,
        rect: [f32; 4],
    ) -> Vec<(usize, [f32; 4])> {
        self.core.link_boxes_for(i, k, rect)
    }

    #[inline(always)]
    #[doc(hidden)] pub fn inline_icon_boxes(self, i: usize, rect: [f32; 4]) -> Vec<(usize, [f32; 4])> {
        self.core.inline_icon_boxes(i, rect)
    }

    #[inline(always)]
    #[doc(hidden)] pub fn live_named(self, key: &str) -> Option<usize> {
        self.core.live_named(None, key)
    }

    #[inline(always)]
    #[doc(hidden)] pub fn pointer_event(self, i: usize, x: f32, y: f32) -> PointerEvent {
        self.core.pointer_event(i, x, y)
    }

    #[inline(always)]
    #[doc(hidden)] pub fn live_waker(self) -> &'a std::sync::Arc<crate::live::Wake> {
        self.core.live_wake()
    }

    #[inline(always)]
    #[doc(hidden)] pub fn spell_pause_caret(self, path: &str, range: (usize, usize)) -> Option<usize> {
        crate::runtime::hooks::spell_pause_waiting_for(self.core.edit.spell_watch.as_ref(), path, range)
    }

    #[inline(always)]
    #[doc(hidden)] pub fn spell_pause_sig(self) -> u64 {
        crate::runtime::hooks::spell_pause_state_sig(self.core.edit.spell_watch.as_ref())
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline(always)]
    #[doc(hidden)] pub fn motion_active(self) -> bool {
        self.core.a11y_scroll_active()
            || self.core.pointer_captured()
            || self.core.is_app_dragging()
            || self.core.has_active_drag_out()
            || self.core.animating
            || self.core.frame.live_size_springs
            || self.core.host.window_motion_moving()
    }

    /// Whether non-streaming motion is active (scroll, pointer/app drag, layout springs,
    /// window move, or any animation source other than pure `GROWTH | REVEAL` streaming).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline(always)]
    #[doc(hidden)] pub fn non_streaming_motion_active(self) -> bool {
        const STREAMING: u16 =
            crate::runtime::AnimSource::GROWTH | crate::runtime::AnimSource::REVEAL;
        self.core.a11y_scroll_active()
            || self.core.pointer_captured()
            || self.core.is_app_dragging()
            || self.core.has_active_drag_out()
            || self.core.frame.live_size_springs
            || self.core.host.window_motion_moving()
            || (self.core.animating
                && (self.core.motion.anim_sources() == 0
                    || (self.core.motion.anim_sources() & !STREAMING) != 0))
    }

    /// Whether non-streaming spatial motion is active (scroll, drag, `live_size_springs`,
    /// window move, or animation sources outside pure `GROWTH | REVEAL` streaming and non-spatial
    /// ambient/visual sources `CARET_PULSE | ICON_ANIM | LOOP | TEXT_FILL | VIDEO | SHADER_CLOCK`).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline(always)]
    #[doc(hidden)]
    pub fn spatial_non_streaming_motion_active(self) -> bool {
        self.spatial_motion_ignoring(0)
    }

    /// Whether non-streaming spatial motion should defer concurrent `GROWTH | REVEAL` streaming.
    ///
    /// Matches [`Self::spatial_non_streaming_motion_active`] except when `AnimSource::TRACKS` is
    /// active alongside `GROWTH | REVEAL`: scans active scene tracks and exempts only non-spatial
    /// tracks and the purely vertical `prop::FRAME` height resize of an actively moving `.growth()`
    /// stack or fading `.reveal()` node. Concurrent `prop::OFFSET` slides, horizontal frame
    /// springs, scales, scrolls, drags, `live_size_springs`, window moves, and other spatial
    /// sources (`LIVE`, `SCALE_SETTLE`, `TEXT_FLIGHT`, `VIRTUAL_FILL`) still keep streaming
    /// deferred.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    #[doc(hidden)]
    pub fn spatial_motion_blocking_streaming(self) -> bool {
        use crate::runtime::AnimSource;
        self.spatial_motion_ignoring(AnimSource::TRACKS)
            || (self.core.animating
                && (self.core.motion.anim_sources() & AnimSource::TRACKS) != 0
                && self.has_non_streaming_spatial_track())
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    fn has_non_streaming_spatial_track(self) -> bool {
        use crate::runtime::motion::props::is_spatial_prop;
        use rune_motion::prop;
        let store = self.core.scene.store();
        store.active().any(|(id, prop_id)| {
            if !is_spatial_prop(prop_id) {
                return false;
            }
            if prop_id != prop::FRAME.id {
                return true;
            }
            if !store.is_moving(id, prop::FRAME) {
                return false;
            }
            if store.is_lane_animating(id, prop::FRAME, 0)
                || store.is_lane_animating(id, prop::FRAME, 2)
            {
                return true;
            }
            !self.core.motion.stacks.get(&id).is_some_and(|s| s.moving)
                && !self.core.motion.reveal_fading(id)
        })
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline(always)]
    fn spatial_motion_ignoring(self, extra_ignored: u16) -> bool {
        use crate::runtime::AnimSource;
        const STREAMING: u16 = AnimSource::GROWTH | AnimSource::REVEAL;
        const NON_SPATIAL: u16 = AnimSource::CARET_PULSE
            | AnimSource::ICON_ANIM
            | AnimSource::LOOP
            | AnimSource::TEXT_FILL
            | AnimSource::VIDEO
            | AnimSource::SHADER_CLOCK;
        self.core.a11y_scroll_active()
            || self.core.pointer_captured()
            || self.core.is_app_dragging()
            || self.core.has_active_drag_out()
            || self.core.frame.live_size_springs
            || self.core.host.window_motion_moving()
            || (self.core.animating && {
                let sources = self.core.motion.anim_sources();
                sources == 0 || (sources & !(STREAMING | NON_SPATIAL | extra_ignored)) != 0
            })
    }
}
