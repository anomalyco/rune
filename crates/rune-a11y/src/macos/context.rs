//! Shared per-window macOS accessibility context holding the live [`A11yTree`], cached
//! [`PlatformNode`] instances, and per-adapter AX query timestamp.

#![allow(unsafe_code)]

use std::cell::RefCell;
use std::fmt::Debug;
use std::rc::Rc;
use std::sync::{Arc, RwLockReadGuard, RwLockWriteGuard};
use std::sync::atomic::AtomicU64;

use rune_objc::app_kit::{
    NSAccessibilityPostNotification, NSAccessibilityUIElementDestroyedNotification, NSView,
};
use rune_objc::{Retained, Weak};
use rune_core::fx::FxHashMap;

use crate::{A11yTree, ActionHandler, ActionRequest, NodeId, SharedA11yTree};

use super::node::PlatformNode;

pub(crate) trait ActionHandlerNoMut {
    fn do_action(&self, request: ActionRequest);
}

pub(crate) struct ActionHandlerWrapper<H: ActionHandler>(RefCell<H>);

impl<H: 'static + ActionHandler> ActionHandlerWrapper<H> {
    pub(crate) fn new(inner: H) -> Self {
        Self(RefCell::new(inner))
    }
}

impl<H: ActionHandler> ActionHandlerNoMut for ActionHandlerWrapper<H> {
    fn do_action(&self, request: ActionRequest) {
        self.0.borrow_mut().do_action(request);
    }
}

pub(crate) struct Context {
    pub(crate) view: Weak<NSView>,
    pub(crate) tree: SharedA11yTree,
    pub(crate) action_handler: Rc<dyn ActionHandlerNoMut>,
    platform_nodes: RefCell<FxHashMap<NodeId, Retained<PlatformNode>>>,
    /// Per-adapter monotonic timestamp (milliseconds since `AX_QUERY_EPOCH`, biased by `+1` so
    /// `0` means unobserved) updated by external `NSView`, `PlatformNode`, and `CustomActionTarget`
    /// selectors.
    pub(crate) last_ax_query_ms: Arc<AtomicU64>,
}

impl Debug for Context {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Context")
            .field("view", &self.view)
            .field("tree", &self.tree)
            .field("action_handler", &"ActionHandler")
            .field("platform_nodes", &self.platform_nodes)
            .field("last_ax_query_ms", &self.last_ax_query_ms)
            .finish()
    }
}

impl Context {
    #[allow(dead_code)]
    pub(crate) fn new(
        view: Weak<NSView>,
        tree: A11yTree,
        action_handler: Rc<dyn ActionHandlerNoMut>,
    ) -> Rc<Self> {
        Self::with_ax_query_tracker(
            view,
            tree,
            action_handler,
            Arc::new(AtomicU64::new(0)),
        )
    }

    pub(crate) fn with_ax_query_tracker(
        view: Weak<NSView>,
        tree: A11yTree,
        action_handler: Rc<dyn ActionHandlerNoMut>,
        last_ax_query_ms: Arc<AtomicU64>,
    ) -> Rc<Self> {
        Self::with_shared_tree(
            view,
            SharedA11yTree::new(tree),
            action_handler,
            last_ax_query_ms,
        )
    }

    pub(crate) fn with_shared_tree(
        view: Weak<NSView>,
        tree: SharedA11yTree,
        action_handler: Rc<dyn ActionHandlerNoMut>,
        last_ax_query_ms: Arc<AtomicU64>,
    ) -> Rc<Self> {
        Rc::new(Self {
            view,
            tree,
            action_handler,
            platform_nodes: RefCell::new(FxHashMap::default()),
            last_ax_query_ms,
        })
    }

    #[inline]
    pub(crate) fn read_tree(&self) -> RwLockReadGuard<'_, A11yTree> {
        self.tree.read()
    }

    #[inline]
    pub(crate) fn write_tree(&self) -> RwLockWriteGuard<'_, A11yTree> {
        self.tree.write()
    }

    pub(crate) fn get_or_create_platform_node(self: &Rc<Self>, id: NodeId) -> Retained<PlatformNode> {
        let mut platform_nodes = self.platform_nodes.borrow_mut();
        if let Some(result) = platform_nodes.get(&id) {
            return result.clone();
        }
        let result = PlatformNode::new(Rc::downgrade(self), id);
        platform_nodes.insert(id, result.clone());
        result
    }

    pub(crate) fn remove_platform_node(&self, id: NodeId) -> Option<Retained<PlatformNode>> {
        const SHRINK_MIN_CAP: usize = 64;
        let mut platform_nodes = self.platform_nodes.borrow_mut();
        let removed = platform_nodes.remove(&id);
        if removed.is_some() {
            let target = platform_nodes.len().saturating_mul(2).max(SHRINK_MIN_CAP);
            if platform_nodes.capacity() > rune_core::hash_usable_cap(target) {
                platform_nodes.shrink_to(target);
            }
        }
        drop(platform_nodes);
        removed
    }

    pub(crate) fn do_action(&self, request: ActionRequest) {
        self.action_handler.do_action(request);
    }

    #[cfg(test)]
    pub(crate) fn platform_nodes_capacity(&self) -> usize {
        self.platform_nodes.borrow().capacity()
    }
}

#[cfg(test)]
thread_local! {
    static DESTROY_HOOK: RefCell<Option<Box<dyn FnMut()>>> = const { RefCell::new(None) };
}

#[cfg(test)]
pub(crate) fn with_destroy_hook<R>(hook: impl FnMut() + 'static, f: impl FnOnce() -> R) -> R {
    struct Reset(Option<Box<dyn FnMut()>>);
    impl Drop for Reset {
        fn drop(&mut self) {
            DESTROY_HOOK.with(|slot| *slot.borrow_mut() = self.0.take());
        }
    }
    let prev = DESTROY_HOOK.with(|slot| slot.borrow_mut().replace(Box::new(hook)));
    let _reset = Reset(prev);
    f()
}

#[cfg(test)]
fn invoke_destroy_hook() {
    let hook = DESTROY_HOOK.with(|slot| slot.borrow_mut().take());
    if let Some(mut hook) = hook {
        hook();
        DESTROY_HOOK.with(|slot| {
            let mut slot = slot.borrow_mut();
            if slot.is_none() {
                *slot = Some(hook);
            }
        });
    }
}

impl Drop for Context {
    fn drop(&mut self) {
        // Move cached nodes out (no active `RefCell` borrow) before posting notifications, which
        // may re-enter AppKit while sibling `Retained<PlatformNode>` handles remain alive.
        let platform_nodes = std::mem::take(self.platform_nodes.get_mut());
        for platform_node in platform_nodes.values() {
            // SAFETY: `Context` is main-thread-owned and `platform_node` is a live
            // `NSAccessibilityElement` subclass; the notification static is immutable.
            unsafe {
                NSAccessibilityPostNotification(
                    platform_node.as_objc_ptr(),
                    NSAccessibilityUIElementDestroyedNotification,
                );
            }
            #[cfg(test)]
            invoke_destroy_hook();
        }
    }
}