//! Shared per-window macOS accessibility context holding the live [`A11yTree`], cached
//! [`PlatformNode`] instances, and per-adapter AX query timestamp.

#![allow(unsafe_code)]

use std::cell::RefCell;
use std::fmt::Debug;
use std::rc::Rc;
use std::sync::{Arc, RwLockReadGuard, RwLockWriteGuard};
use std::sync::atomic::AtomicU64;

use objc2::MainThreadMarker;
use objc2::rc::{Retained, Weak};
use objc2_app_kit::{
    NSAccessibilityPostNotification, NSAccessibilityUIElementDestroyedNotification, NSView,
};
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
    pub(crate) mtm: MainThreadMarker,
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
            .field("mtm", &self.mtm)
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
        mtm: MainThreadMarker,
    ) -> Rc<Self> {
        Self::with_ax_query_tracker(
            view,
            tree,
            action_handler,
            mtm,
            Arc::new(AtomicU64::new(0)),
        )
    }

    pub(crate) fn with_ax_query_tracker(
        view: Weak<NSView>,
        tree: A11yTree,
        action_handler: Rc<dyn ActionHandlerNoMut>,
        mtm: MainThreadMarker,
        last_ax_query_ms: Arc<AtomicU64>,
    ) -> Rc<Self> {
        Self::with_shared_tree(
            view,
            SharedA11yTree::new(tree),
            action_handler,
            mtm,
            last_ax_query_ms,
        )
    }

    pub(crate) fn with_shared_tree(
        view: Weak<NSView>,
        tree: SharedA11yTree,
        action_handler: Rc<dyn ActionHandlerNoMut>,
        mtm: MainThreadMarker,
        last_ax_query_ms: Arc<AtomicU64>,
    ) -> Rc<Self> {
        Rc::new(Self {
            view,
            tree,
            action_handler,
            platform_nodes: RefCell::new(FxHashMap::default()),
            mtm,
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
        self.platform_nodes.borrow_mut().remove(&id)
    }

    pub(crate) fn do_action(&self, request: ActionRequest) {
        self.action_handler.do_action(request);
    }
}

impl Drop for Context {
    fn drop(&mut self) {
        let platform_nodes = self.platform_nodes.borrow();
        for platform_node in platform_nodes.values() {
            // SAFETY: `Context` is main-thread-owned (`MainThreadMarker`) and `platform_node` is a
            // live `NSAccessibilityElement` subclass.
            unsafe {
                NSAccessibilityPostNotification(
                    platform_node,
                    NSAccessibilityUIElementDestroyedNotification,
                );
            }
        }
    }
}