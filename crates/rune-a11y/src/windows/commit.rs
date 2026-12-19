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
        self.commit_shared_full_if(shared, apply_reset, apply_diff, &|| true)
    }

    /// Like [`Self::commit_shared_full`], skipping all mutation if `allow()` returns `false`
    /// before or immediately after acquiring the tree write lock.
    pub fn commit_shared_full_if(
        &mut self,
        shared: &mut SharedA11yTree,
        apply_reset: &mut dyn FnMut(&mut A11yTree),
        apply_diff: &mut dyn FnMut(&mut A11yTree, &mut dyn BridgeChangeHandler),
        allow: &dyn Fn() -> bool,
    ) -> (Option<QueuedEvents>, bool) {
        if !allow() {
            return (None, false);
        }
        if self.is_dormant() {
            apply_reset(&mut shared.write());
            return (None, false);
        }
        let context = &self.context;
        if self.placeholder {
            let Some(()) = context.with_write_tree_full_if(
                true,
                || allow() && !context.is_dormant() && !context.is_disconnected(),
                |tree| {
                    let is_window_focused = tree.is_host_focused();
                    apply_reset(tree);
                    tree.set_host_focused(is_window_focused);
                    context.clear_pending_scroll_offsets();
                    // Publish `root_id` strictly before clearing `is_placeholder` so concurrent
                    // `WM_GETOBJECT` reads never observe `!is_placeholder` with the placeholder ID.
                    context.root_id.store(tree.root_id().0, Ordering::Release);
                    context.is_placeholder.store(false, Ordering::SeqCst);
                },
            ) else {
                return (None, false);
            };
            *shared = context.tree.clone();
            let result = allow()
                .then(|| {
                    context
                        .read_tree()
                        .focus()
                        .and_then(|node| focus_event(context, node.id()))
                        .map(|ev| QueuedEvents::from_queue(vec![ev]))
                })
                .flatten();
            self.placeholder = false;
            (result, true)
        } else {
            let mut handler = AdapterChangeHandler::new(context);
            let Some(()) = context.with_write_tree_full_if(
                true,
                || allow() && !context.is_dormant() && !context.is_disconnected(),
                |tree| {
                    apply_diff(tree, &mut handler);
                    context.clear_pending_scroll_offsets();
                    handler.finish(tree);
                },
            ) else {
                return (None, false);
            };
            if !context.tree.ptr_eq(shared) {
                *shared = context.tree.clone();
            }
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
        self.commit_shared_delta_if(shared, apply, &|| true)
    }

    /// Like [`Self::commit_shared_delta`], skipping all mutation if `allow()` returns `false`
    /// before or immediately after acquiring the tree write lock.
    pub fn commit_shared_delta_if(
        &mut self,
        shared: &mut SharedA11yTree,
        apply: &mut dyn FnMut(&mut A11yTree, &mut dyn BridgeChangeHandler),
        allow: &dyn Fn() -> bool,
    ) -> Option<QueuedEvents> {
        if !allow() {
            return None;
        }
        if self.placeholder || self.is_dormant() {
            apply(&mut shared.write(), &mut NoopChangeHandler);
            return None;
        }
        let mut handler = AdapterChangeHandler::new(&self.context);
        {
            let mut tree = self.context.write_tree();
            if !allow() || self.is_dormant() {
                return None;
            }
            apply(&mut tree, &mut handler);
            self.context.clear_pending_scroll_offsets();
            handler.finish(&tree);
        }
        if !self.context.tree.ptr_eq(shared) {
            *shared = self.context.tree.clone();
        }
        Some(QueuedEvents::from_queue(handler.queue))
    }

    /// Updates host keyboard-focus state on the underlying tree outside the host adapter mutex.
    pub fn update_window_focus_state(&self, is_focused: bool) -> Option<QueuedEvents> {
        self.update_window_focus_state_if(is_focused, &|| true)
    }

    /// Like [`Self::update_window_focus_state`], skipping mutation if `allow()` returns `false`
    /// before or immediately after acquiring the tree write lock.
    pub fn update_window_focus_state_if(
        &self,
        is_focused: bool,
        allow: &dyn Fn() -> bool,
    ) -> Option<QueuedEvents> {
        if !allow() || self.context.is_disconnected() {
            return None;
        }
        if self.placeholder || self.context.is_dormant() {
            let mut tree = self.context.write_tree();
            if allow() && !self.context.is_disconnected() {
                tree.set_host_focused(is_focused);
            }
            return None;
        }
        let mut handler = AdapterChangeHandler::new(&self.context);
        let mut tree = self.context.write_tree();
        if !allow() || self.context.is_disconnected() {
            return None;
        }
        tree.update_host_focus(is_focused, &mut handler);
        handler.finish(&tree);
        Some(QueuedEvents::from_queue(handler.queue))
    }
}
