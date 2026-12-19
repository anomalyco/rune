//! Detached lock-free-handoff handle ([`CommitHandle`]) for committing Windows UI Automation
//! tree updates and host-focus changes onto a shared [`Context`] outside the host adapter mutex.
//!
//! Cloned for the duration of a single worker operation (so idle `Arc::strong_count` stays `1`
//! for `try_take_if_unreferenced`), allowing `WM_GETOBJECT` on the UI thread to read the root
//! provider without blocking on an in-flight worker tree transaction.

#![forbid(unsafe_code)]

use std::sync::Arc;
use std::sync::atomic::Ordering;

use crate::{A11yTree, BridgeChangeHandler, NoopChangeHandler, SharedA11yTree};

use super::adapter::QueuedEvents;
use super::changes::{AdapterChangeHandler, focus_event};
use super::context::Context;

/// Short-lived handle to an active or placeholder Windows UIA [`Context`].
pub struct CommitHandle {
    context: Arc<Context>,
    placeholder: bool,
}

const _: () = {
    const fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<CommitHandle>();
};

impl CommitHandle {
    #[inline]
    pub(super) fn new(context: Arc<Context>, placeholder: bool) -> Self {
        Self {
            context,
            placeholder,
        }
    }

    #[inline]
    pub(super) fn context(&self) -> &Arc<Context> {
        &self.context
    }

    /// Returns `true` when the underlying context is dormant or already disconnected.
    #[inline]
    pub fn is_dormant(&self) -> bool {
        self.context.is_dormant() || self.context.is_disconnected()
    }

    /// Commits a full tree build onto the context's [`SharedA11yTree`], returning any queued UIA
    /// events and whether this commit promoted a `Placeholder` context to `Active`.
    pub fn commit_shared_full(
        &mut self,
        shared: &mut SharedA11yTree,
        apply_reset: &mut dyn FnMut(&mut A11yTree),
        apply_diff: &mut dyn FnMut(&mut A11yTree, &mut dyn BridgeChangeHandler),
    ) -> (Option<QueuedEvents>, bool) {
        if self.is_dormant() {
            apply_reset(&mut shared.write());
            return (None, false);
        }
        if self.placeholder {
            *shared = self.context.tree.clone();
            self.context.with_write_tree_full(true, |tree| {
                let is_window_focused = tree.is_host_focused();
                apply_reset(tree);
                tree.set_host_focused(is_window_focused);
                self.context.clear_pending_scroll_offsets();
                // Publish `root_id` strictly before clearing `is_placeholder` so concurrent
                // `WM_GETOBJECT` reads never observe `!is_placeholder` with the placeholder ID.
                self.context.root_id.store(tree.root_id().0, Ordering::Release);
                self.context.is_placeholder.store(false, Ordering::SeqCst);
            });
            let result = self
                .context
                .read_tree()
                .focus()
                .and_then(|node| focus_event(&self.context, node.id()))
                .map(|ev| QueuedEvents::from_queue(vec![ev]));
            self.placeholder = false;
            (result, true)
        } else {
            if !self.context.tree.ptr_eq(shared) {
                *shared = self.context.tree.clone();
            }
            let mut handler = AdapterChangeHandler::new(&self.context);
            self.context.with_write_tree_full(true, |tree| {
                apply_diff(tree, &mut handler);
                self.context.clear_pending_scroll_offsets();
                handler.finish(tree);
            });
            (Some(QueuedEvents::from_queue(handler.queue)), false)
        }
    }

    /// Commits an incremental, scroll-only, focus-only, or announce-only transaction directly onto
    /// `shared`. Refuses to feed an incremental delta into a `Placeholder` COM context.
    pub fn commit_shared_delta(
        &mut self,
        shared: &mut SharedA11yTree,
        apply: &mut dyn FnMut(&mut A11yTree, &mut dyn BridgeChangeHandler),
    ) -> Option<QueuedEvents> {
        if self.placeholder || self.is_dormant() {
            apply(&mut shared.write(), &mut NoopChangeHandler);
            return None;
        }
        if !self.context.tree.ptr_eq(shared) {
            *shared = self.context.tree.clone();
        }
        let mut handler = AdapterChangeHandler::new(&self.context);
        {
            let mut tree = self.context.write_tree();
            apply(&mut tree, &mut handler);
            self.context.clear_pending_scroll_offsets();
            handler.finish(&tree);
        }
        Some(QueuedEvents::from_queue(handler.queue))
    }

    /// Updates host keyboard-focus state on the underlying tree outside the host adapter mutex.
    pub fn update_window_focus_state(&self, is_focused: bool) -> Option<QueuedEvents> {
        if self.context.is_disconnected() {
            return None;
        }
        if self.placeholder || self.context.is_dormant() {
            self.context.write_tree().set_host_focused(is_focused);
            return None;
        }
        let mut handler = AdapterChangeHandler::new(&self.context);
        let mut tree = self.context.write_tree();
        tree.update_host_focus(is_focused, &mut handler);
        handler.finish(&tree);
        Some(QueuedEvents::from_queue(handler.queue))
    }
}
