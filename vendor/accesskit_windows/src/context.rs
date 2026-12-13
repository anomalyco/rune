// Copyright 2023 The AccessKit Authors. All rights reserved.
// Licensed under the Apache License, Version 2.0 (found in
// the LICENSE-APACHE file) or the MIT license (found in
// the LICENSE-MIT file), at your option.

use accesskit::{ActionHandler, ActionRequest, NodeId, Point, TreeId};
use accesskit_consumer::{FullNodeId, Tree};
use hashbrown::HashMap;
use std::fmt::{Debug, Formatter};
use std::sync::{
    Arc, Mutex, RwLock, RwLockReadGuard, Weak,
    atomic::{AtomicBool, Ordering},
};
use windows::core::{ComObject, IUnknownImpl, Result};

use crate::{node::PlatformNode, util::*, window_handle::WindowHandle};

pub(crate) trait ActionHandlerNoMut {
    fn do_action(&self, request: ActionRequest);
}

pub(crate) struct ActionHandlerWrapper<H: ActionHandler + Send>(Mutex<H>);

impl<H: 'static + ActionHandler + Send> ActionHandlerWrapper<H> {
    pub(crate) fn new(inner: H) -> Self {
        Self(Mutex::new(inner))
    }
}

impl<H: ActionHandler + Send> ActionHandlerNoMut for ActionHandlerWrapper<H> {
    fn do_action(&self, request: ActionRequest) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).do_action(request)
    }
}

/// Rune (vendor/accesskit_windows.patch): per-axis scroll offset emitted by
/// `IScrollProvider::SetScrollPercent` when one axis carries `UIA_ScrollPatternNoScroll`
/// (`-1.0`), allowing the host runtime to leave the untouched axis at its live offset instead
/// of writing back a stale AccessKit snapshot coordinate.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PartialScrollOffset {
    pub target_tree: TreeId,
    pub target_node: NodeId,
    pub x: Option<f64>,
    pub y: Option<f64>,
}

#[derive(Clone)]
pub(crate) struct ScrollOffsetHandler(Arc<dyn Fn(PartialScrollOffset) + Send + Sync>);

impl Debug for ScrollOffsetHandler {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        f.write_str("ScrollOffsetHandler")
    }
}

impl ScrollOffsetHandler {
    pub(crate) fn new(handler: impl Fn(PartialScrollOffset) + Send + Sync + 'static) -> Self {
        Self(Arc::new(handler))
    }

    pub(crate) fn call(&self, offset: PartialScrollOffset) {
        (self.0)(offset);
    }
}

#[derive(Clone)]
pub(crate) struct ActionBatchHandler(Arc<dyn Fn(Vec<ActionRequest>) + Send + Sync>);

impl Debug for ActionBatchHandler {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        f.write_str("ActionBatchHandler")
    }
}

impl ActionBatchHandler {
    pub(crate) fn new(handler: impl Fn(Vec<ActionRequest>) + Send + Sync + 'static) -> Self {
        Self(Arc::new(handler))
    }

    pub(crate) fn call(&self, requests: Vec<ActionRequest>) {
        (self.0)(requests);
    }
}

pub(crate) struct Context {
    pub(crate) hwnd: WindowHandle,
    pub(crate) tree: RwLock<Tree>,
    pub(crate) action_handler: Arc<dyn ActionHandlerNoMut + Send + Sync>,
    pub(crate) scroll_offset_handler: Option<ScrollOffsetHandler>,
    pub(crate) action_batch_handler: Option<ActionBatchHandler>,
    pending_scroll_offsets: Mutex<HashMap<FullNodeId, (Option<f64>, Option<f64>)>>,
    pub(crate) is_placeholder: AtomicBool,
    disconnected: AtomicBool,
    tree_traversed: AtomicBool,
    platform_nodes: Mutex<HashMap<FullNodeId, ComObject<PlatformNode>>>,
    placeholder_root: Mutex<Option<ComObject<PlatformNode>>>,
}

impl Debug for Context {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Context")
            .field("hwnd", &self.hwnd)
            .field("tree", &self.tree)
            .field("action_handler", &"ActionHandler")
            .field("is_placeholder", &self.is_placeholder)
            .finish()
    }
}

impl Context {
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn new(
        hwnd: WindowHandle,
        tree: Tree,
        action_handler: Arc<dyn ActionHandlerNoMut + Send + Sync>,
        is_placeholder: bool,
    ) -> Arc<Self> {
        Self::new_with_handlers(hwnd, tree, action_handler, None, None, is_placeholder)
    }

    pub(crate) fn new_with_handlers(
        hwnd: WindowHandle,
        tree: Tree,
        action_handler: Arc<dyn ActionHandlerNoMut + Send + Sync>,
        scroll_offset_handler: Option<ScrollOffsetHandler>,
        action_batch_handler: Option<ActionBatchHandler>,
        is_placeholder: bool,
    ) -> Arc<Self> {
        Arc::new(Self {
            hwnd,
            tree: RwLock::new(tree),
            action_handler,
            scroll_offset_handler,
            action_batch_handler,
            pending_scroll_offsets: Mutex::new(HashMap::new()),
            is_placeholder: AtomicBool::new(is_placeholder),
            disconnected: AtomicBool::new(false),
            tree_traversed: AtomicBool::new(false),
            platform_nodes: Mutex::new(HashMap::new()),
            placeholder_root: Mutex::new(None),
        })
    }

    pub(crate) fn clear_pending_scroll_offsets(&self) {
        self.pending_scroll_offsets
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }

    pub(crate) fn resolve_pending_scroll_offset(
        &self,
        id: FullNodeId,
        x: Option<f64>,
        y: Option<f64>,
        snapshot_x: f64,
        snapshot_y: f64,
    ) -> Point {
        let mut pending = self
            .pending_scroll_offsets
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let entry = pending.entry(id).or_insert((None, None));
        if let Some(x) = x {
            entry.0 = Some(x);
        }
        if let Some(y) = y {
            entry.1 = Some(y);
        }
        Point::new(entry.0.unwrap_or(snapshot_x), entry.1.unwrap_or(snapshot_y))
    }

    pub(crate) fn upgrade(weak: &Weak<Self>) -> Result<Arc<Self>> {
        let strong = upgrade(weak)?;
        if strong.disconnected.load(Ordering::Acquire) {
            return Err(element_not_available());
        }
        Ok(strong)
    }

    pub(crate) fn mark_disconnected(&self) {
        self.disconnected.store(true, Ordering::Release);
    }

    /// Rune (vendor/accesskit_windows.patch): records that a UIA client navigated or interacted
    /// beyond bare root-only shell probes (`WM_GETOBJECT` + root `ProviderOptions` /
    /// `HostRawElementProvider` / root `GetPropertyValue` / `GetFocus`).
    #[inline]
    pub(crate) fn mark_tree_traversed(&self) {
        self.tree_traversed.store(true, Ordering::Release);
    }

    #[inline]
    pub(crate) fn has_tree_traversed(&self) -> bool {
        self.tree_traversed.load(Ordering::Acquire)
    }

    pub(crate) fn read_tree(&self) -> RwLockReadGuard<'_, Tree> {
        self.tree.read().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn client_top_left(&self) -> Point {
        client_top_left(self.hwnd)
    }

    pub(crate) fn do_action(&self, request: ActionRequest) {
        self.mark_tree_traversed();
        self.action_handler.do_action(request);
    }

    pub(crate) fn do_actions(&self, requests: Vec<ActionRequest>) {
        if !requests.is_empty() {
            self.mark_tree_traversed();
        }
        match (&self.action_batch_handler, requests.len()) {
            (_, 0) => {}
            (Some(handler), 2..) => handler.call(requests),
            _ => {
                for request in requests {
                    self.do_action(request);
                }
            }
        }
    }

    pub(crate) fn get_or_create_platform_node(
        self: &Arc<Self>,
        id: FullNodeId,
    ) -> ComObject<PlatformNode> {
        let mut platform_nodes = self.platform_nodes.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(result) = platform_nodes.get(&id) {
            return result.clone();
        }

        let result = PlatformNode::new(self, id);
        platform_nodes.insert(id, result.clone());
        result
    }

    pub(crate) fn get_or_create_placeholder_root(self: &Arc<Self>) -> ComObject<PlatformNode> {
        let mut placeholder_root = self
            .placeholder_root
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(result) = placeholder_root.as_ref() {
            return result.clone();
        }

        let result = PlatformNode::unspecified_root(self);
        *placeholder_root = Some(result.clone());
        result
    }

    pub(crate) fn remove_platform_node(&self, id: FullNodeId) {
        const SHRINK_MIN_CAP: usize = 64;
        {
            let mut platform_nodes = self.platform_nodes.lock().unwrap_or_else(|e| e.into_inner());
            if platform_nodes.remove(&id).is_some() {
                let cap = platform_nodes.capacity();
                let target = platform_nodes.len().saturating_mul(2).max(SHRINK_MIN_CAP);
                if cap > target {
                    platform_nodes.shrink_to(target);
                }
            }
        }
        self.pending_scroll_offsets
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&id);
    }

    pub(crate) fn take_placeholder_root(&self) -> Option<ComObject<PlatformNode>> {
        let mut placeholder_root = self
            .placeholder_root
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        placeholder_root.take()
    }

    pub(crate) fn platform_node_count(&self) -> usize {
        self.platform_nodes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .len()
    }

    pub(crate) fn take_platform_nodes(&self) -> Vec<ComObject<PlatformNode>> {
        let mut platform_nodes = self.platform_nodes.lock().unwrap_or_else(|e| e.into_inner());
        if platform_nodes.is_empty() {
            return Vec::new();
        }
        platform_nodes.drain().map(|(_, node)| node).collect()
    }

    /// If no UIA client or COM caller holds any external reference to this context or its cached
    /// providers (no in-flight `Context::upgrade`, no external COM ref on `placeholder_root` or any
    /// cached `PlatformNode`, and no uncached `PlatformNode` / `PlatformTextRange` holding a
    /// `Weak<Context>`), marks the context disconnected and drains all cached providers so the
    /// caller can call `UiaDisconnectProvider` outside all locks.
    pub(crate) fn try_take_if_unreferenced(
        self: &Arc<Self>,
    ) -> Option<Vec<ComObject<PlatformNode>>> {
        self.try_take_if_unreferenced_when(true)
    }

    /// Variant of [`Self::try_take_if_unreferenced`] that also aborts (without disconnecting or
    /// draining any provider) when `!allow_traversed && self.has_tree_traversed()` after proving
    /// zero external strong/COM/weak references remain, closing the MTA race where a real AT
    /// client traverses the tree right before probe-grace disconnect commits.
    pub(crate) fn try_take_if_unreferenced_when(
        self: &Arc<Self>,
        allow_traversed: bool,
    ) -> Option<Vec<ComObject<PlatformNode>>> {
        let mut placeholder_root = self
            .placeholder_root
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut platform_nodes = self.platform_nodes.lock().unwrap_or_else(|e| e.into_inner());
        if Arc::strong_count(self) != 1 {
            return None;
        }
        if placeholder_root
            .as_ref()
            .is_some_and(|root| !root.is_reference_count_one())
        {
            return None;
        }
        if !platform_nodes
            .values()
            .all(|node| node.is_reference_count_one())
        {
            return None;
        }
        let cached_weak = platform_nodes.len() + usize::from(placeholder_root.is_some());
        if Arc::weak_count(self) != cached_weak {
            return None;
        }
        // Re-check strong_count AFTER proving zero external COM refs and zero external
        // Weak<Context> handles exist, closing the MTA TOCTOU window where another thread
        // upgraded Weak<Context> and then dropped its PlatformNode/PlatformTextRange before
        // our weak_count check ran.
        if Arc::strong_count(self) != 1 {
            return None;
        }
        // Now no concurrent thread can hold a reference or call `mark_tree_traversed()`: re-check
        // before committing `mark_disconnected()` so probe-grace disconnect can never race with
        // an AT traversal that just completed.
        if !allow_traversed && self.has_tree_traversed() {
            return None;
        }
        self.mark_disconnected();
        let mut nodes = Vec::with_capacity(cached_weak);
        if let Some(root) = placeholder_root.take() {
            nodes.push(root);
        }
        nodes.extend(platform_nodes.drain().map(|(_, node)| node));
        Some(nodes)
    }

    #[cfg(test)]
    pub(crate) fn platform_nodes_capacity(&self) -> usize {
        self.platform_nodes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .capacity()
    }
}
