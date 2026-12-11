// Copyright 2023 The AccessKit Authors. All rights reserved.
// Licensed under the Apache License, Version 2.0 (found in
// the LICENSE-APACHE file) or the MIT license (found in
// the LICENSE-MIT file), at your option.

use accesskit::{ActionHandler, ActionRequest, Point};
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

pub(crate) struct Context {
    pub(crate) hwnd: WindowHandle,
    pub(crate) tree: RwLock<Tree>,
    pub(crate) action_handler: Arc<dyn ActionHandlerNoMut + Send + Sync>,
    pub(crate) is_placeholder: AtomicBool,
    disconnected: AtomicBool,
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
    pub(crate) fn new(
        hwnd: WindowHandle,
        tree: Tree,
        action_handler: Arc<dyn ActionHandlerNoMut + Send + Sync>,
        is_placeholder: bool,
    ) -> Arc<Self> {
        Arc::new(Self {
            hwnd,
            tree: RwLock::new(tree),
            action_handler,
            is_placeholder: AtomicBool::new(is_placeholder),
            disconnected: AtomicBool::new(false),
            platform_nodes: Mutex::new(HashMap::new()),
            placeholder_root: Mutex::new(None),
        })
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

    pub(crate) fn read_tree(&self) -> RwLockReadGuard<'_, Tree> {
        self.tree.read().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn client_top_left(&self) -> Point {
        client_top_left(self.hwnd)
    }

    pub(crate) fn do_action(&self, request: ActionRequest) {
        self.action_handler.do_action(request);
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
        let mut platform_nodes = self.platform_nodes.lock().unwrap_or_else(|e| e.into_inner());
        if platform_nodes.remove(&id).is_some() {
            let cap = platform_nodes.capacity();
            let target = platform_nodes.len().saturating_mul(2).max(SHRINK_MIN_CAP);
            if cap > target {
                platform_nodes.shrink_to(target);
            }
        }
    }

    pub(crate) fn take_placeholder_root(&self) -> Option<ComObject<PlatformNode>> {
        let mut placeholder_root = self
            .placeholder_root
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        placeholder_root.take()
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
