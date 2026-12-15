//! `SemanticHost` mutable accessibility lifecycle, queueing, and focus operations over `RuntimeCore`.

use super::{SemanticHost, SemanticView};
use crate::a11y::Announcement;
use crate::a11y::actions::A11yAct;
use crate::a11y::semantic::{QueuedActionFence, SemanticRevision};
use crate::a11y::tree::A11yTree;
use crate::edit::{EditOutcome, TextEdit};
use crate::el::{PointerEvent, Tx};
use crate::runtime::{AppDriver, Node};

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
    pub(crate) fn materialize_eager_scroll_culls(&mut self) {
        self.core.materialize_all_eager_scroll_culls();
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
        f: impl FnOnce(
            &[Node],
            &[[f32; 4]],
            &[f32],
            &[crate::runtime::memo_reuse::A11yReusedSpan],
            &mut A11yTree,
        ) -> R,
    ) -> Option<R> {
        let tree = self.core.host.a11y_mut()?;
        let reused = self
            .core
            .commit
            .a11y_reused
            .spans_for(tree.prev_walk_nodes_gen(), self.core.tree.nodes_gen());
        Some(f(
            &self.core.tree.nodes,
            &self.core.paint.drawn,
            &self.core.paint.drawn_scale,
            reused,
            tree,
        ))
    }

    #[inline(always)]
    pub(crate) fn note_a11y_walk_gen(&mut self, nodes_gen: u64) {
        self.core.commit.a11y_reused.note_walk_gen(nodes_gen);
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
        self.core
            .sync_os_hour_cycle(crate::platform::hour_cycle::current());
        self.core.set_bold_text(crate::platform::preferences::bold_text());
        self.core.set_button_shapes(crate::platform::preferences::button_shapes());
        self.core
            .set_differentiate_without_color(crate::platform::preferences::differentiate_without_color());
        self.core.set_invert_colors(crate::platform::preferences::invert_colors());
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
    pub(crate) fn set_focus_link(
        &mut self,
        app: &mut dyn AppDriver,
        path: String,
        link: usize,
    ) {
        self.core.set_focus_link(app, path, link);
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
        cause: crate::InputCause,
        f: impl FnOnce(&mut TextEdit) -> EditOutcome,
        tx: &mut Tx,
    ) -> bool {
        self.core.with_focused(app, cause, f, tx)
    }

    #[inline(always)]
    pub(crate) fn log_event(&mut self, build: impl FnOnce() -> String) {
        if self.core.frame.record_events() || self.core.frame.tracing_channels() {
            crate::runtime::event_log::push(&mut self.core.events, build());
        }
    }
}
