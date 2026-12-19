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
            let mut tree = shared.write();
            if !allow() || (shared.ptr_eq(&self.context.tree) && !self.is_dormant()) {
                return (None, false);
            }
            apply_reset(&mut tree);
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
            if allow() {
                *shared = context.tree.clone();
            }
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
            if allow() && !context.tree.ptr_eq(shared) {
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
            let mut tree = shared.write();
            if !allow() || (shared.ptr_eq(&self.context.tree) && !self.is_dormant()) {
                return None;
            }
            apply(&mut tree, &mut NoopChangeHandler);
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
        if allow() && !self.context.tree.ptr_eq(shared) {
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

#[cfg(test)]
mod tests {
    use std::ptr;
    use std::sync::atomic::{AtomicBool, AtomicUsize};
    use std::sync::{Condvar, Mutex};

    use crate::{ActionRequest, Node, NodeId, Role, TreeId, TreeInfo, TreeUpdate, UpdateKind};

    use super::super::context::{ActionHandlerNoMut, WindowHandle};
    use super::*;

    struct NoopAction;

    impl ActionHandlerNoMut for NoopAction {
        fn do_action(&self, _: ActionRequest) {}
    }

    fn make_dormant_context() -> Arc<Context> {
        let update = TreeUpdate {
            nodes: vec![(NodeId(0), Node::new(Role::Window))],
            tree: Some(TreeInfo::new(NodeId(0))),
            tree_id: TreeId::ROOT,
            focus: NodeId(0),
            kind: UpdateKind::Full,
        };
        let ctx = Context::new(
            WindowHandle(ptr::null_mut()),
            A11yTree::new(update, false),
            Arc::new(NoopAction),
            false,
        );
        assert!(ctx.try_enter_dormant(0));
        assert!(ctx.is_dormant());
        ctx
    }

    fn run_contended_revoked(ctx: &Arc<Context>, full: bool) -> (bool, usize) {
        let guard = ctx.write_tree();
        let allowed = AtomicBool::new(true);
        let allow_calls = AtomicUsize::new(0);
        let mutated = AtomicBool::new(false);
        let entered = (Mutex::new(false), Condvar::new());
        let mut handle = CommitHandle::new(Arc::clone(ctx), false);
        let mut shared = ctx.tree.clone();
        assert!(shared.ptr_eq(&ctx.tree));
        let (events, promoted) = std::thread::scope(|s| {
            let worker = s.spawn(|| {
                let allow = || {
                    allow_calls.fetch_add(1, Ordering::AcqRel);
                    let mut flag = entered.0.lock().unwrap();
                    if !*flag {
                        *flag = true;
                        entered.1.notify_one();
                    }
                    drop(flag);
                    allowed.load(Ordering::Acquire)
                };
                if full {
                    handle.commit_shared_full_if(
                        &mut shared,
                        &mut |t| {
                            mutated.store(true, Ordering::Release);
                            t.set_host_focused(true);
                        },
                        &mut |_, _| {
                            mutated.store(true, Ordering::Release);
                        },
                        &allow,
                    )
                } else {
                    let ev = handle.commit_shared_delta_if(
                        &mut shared,
                        &mut |t, _| {
                            mutated.store(true, Ordering::Release);
                            t.set_host_focused(true);
                        },
                        &allow,
                    );
                    (ev, false)
                }
            });
            let mut flag = entered.0.lock().unwrap();
            while !*flag {
                flag = entered.1.wait(flag).unwrap();
            }
            drop(flag);
            // Revoke the session while holding `ctx.tree`'s write lock (aliased by `shared`).
            allowed.store(false, Ordering::Release);
            drop(guard);
            worker.join().unwrap()
        });
        assert!(events.is_none() && !promoted);
        (
            mutated.load(Ordering::Acquire),
            allow_calls.load(Ordering::Acquire),
        )
    }

    #[test]
    fn dormant_fallback_skips_mutation_when_allow_revoked_before_or_inside_write_lock() {
        let ctx = make_dormant_context();
        let mut handle = CommitHandle::new(Arc::clone(&ctx), false);
        let mut shared = ctx.tree.clone();
        let calls = AtomicUsize::new(0);

        // Pre-lock rejection returns immediately without mutating `shared`.
        let (events, promoted) = handle.commit_shared_full_if(
            &mut shared,
            &mut |t| {
                calls.fetch_add(1, Ordering::AcqRel);
                t.set_host_focused(true);
            },
            &mut |_, _| {
                calls.fetch_add(1, Ordering::AcqRel);
            },
            &|| false,
        );
        assert!(events.is_none() && !promoted && calls.load(Ordering::Acquire) == 0);
        assert!(!ctx.read_tree().is_host_focused());

        let events = handle.commit_shared_delta_if(
            &mut shared,
            &mut |t, _| {
                calls.fetch_add(1, Ordering::AcqRel);
                t.set_host_focused(true);
            },
            &|| false,
        );
        assert!(events.is_none() && calls.load(Ordering::Acquire) == 0);
        assert!(!ctx.read_tree().is_host_focused());

        // In-lock rejection on both dormant fallback paths when `shared` aliases `ctx.tree`.
        assert_eq!(run_contended_revoked(&ctx, true), (false, 2));
        assert!(!ctx.read_tree().is_host_focused());
        assert_eq!(run_contended_revoked(&ctx, false), (false, 2));
        assert!(!ctx.read_tree().is_host_focused());

        // Placeholder delta fallback also re-checks `allow` inside `shared.write()`.
        let placeholder_ctx = Context::new(
            WindowHandle(ptr::null_mut()),
            A11yTree::empty(),
            Arc::new(NoopAction),
            true,
        );
        let mut ph_handle = CommitHandle::new(placeholder_ctx, true);
        let mut ph_shared = SharedA11yTree::empty();
        let allow_n = AtomicUsize::new(0);
        let events = ph_handle.commit_shared_delta_if(
            &mut ph_shared,
            &mut |t, _| {
                calls.fetch_add(1, Ordering::AcqRel);
                t.set_host_focused(true);
            },
            &|| allow_n.fetch_add(1, Ordering::AcqRel) == 0,
        );
        assert!(
            events.is_none()
                && calls.load(Ordering::Acquire) == 0
                && allow_n.load(Ordering::Acquire) == 2
        );
        assert!(!ph_shared.read().is_host_focused());

        // Reactivating an aliased context before acquiring `shared.write()` skips dormant writes.
        for full in [true, false] {
            let wake_ctx = make_dormant_context();
            let mut wake_handle = CommitHandle::new(Arc::clone(&wake_ctx), false);
            let mut wake_shared = wake_ctx.tree.clone();
            let step = AtomicUsize::new(0);
            let allow = || {
                if step.fetch_add(1, Ordering::AcqRel) == 1 {
                    assert!(wake_ctx.wake_from_dormant());
                }
                true
            };
            if full {
                let (events, promoted) = wake_handle.commit_shared_full_if(
                    &mut wake_shared,
                    &mut |t| {
                        calls.fetch_add(1, Ordering::AcqRel);
                        t.set_host_focused(true);
                    },
                    &mut |_, _| {
                        calls.fetch_add(1, Ordering::AcqRel);
                    },
                    &allow,
                );
                assert!(events.is_none() && !promoted);
            } else {
                let events = wake_handle.commit_shared_delta_if(
                    &mut wake_shared,
                    &mut |t, _| {
                        calls.fetch_add(1, Ordering::AcqRel);
                        t.set_host_focused(true);
                    },
                    &allow,
                );
                assert!(events.is_none());
            }
            assert_eq!(step.load(Ordering::Acquire), 2);
            assert_eq!(calls.load(Ordering::Acquire), 0);
            assert!(!wake_ctx.read_tree().is_host_focused());
        }

        // When `allow` remains `true` while dormant, fallback writes still proceed.
        let (events, promoted) = handle.commit_shared_full_if(
            &mut shared,
            &mut |t| t.set_host_focused(true),
            &mut |_, _| {
                calls.fetch_add(1, Ordering::AcqRel);
            },
            &|| true,
        );
        assert!(events.is_none() && !promoted && calls.load(Ordering::Acquire) == 0);
        assert!(ctx.read_tree().is_host_focused());

        let events = handle.commit_shared_delta_if(
            &mut shared,
            &mut |t, _| t.set_host_focused(false),
            &|| true,
        );
        assert!(events.is_none());
        assert!(!ctx.read_tree().is_host_focused());
    }
}
