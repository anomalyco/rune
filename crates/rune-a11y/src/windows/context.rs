//! Shared Windows UIA adapter context, COM provider cache, and MTA-safe refcount checks.

use std::cell::Cell;
use std::fmt::{Debug, Formatter};
use std::sync::{
    Arc, Mutex, OnceLock, RwLockReadGuard, RwLockWriteGuard, Weak,
    atomic::{AtomicBool, AtomicU64, Ordering},
};
use std::time::Duration;

use rune_core::com::ComResult;
use rune_core::fx::FxHashMap;
use rune_core::time::{Instant, now};
use rune_win32::Win32::Foundation::HWND;

use crate::{A11yTree, ActionHandler, ActionRequest, NodeId, Point, SharedA11yTree, TreeId};

use super::node::{PlatformNode, PlatformNodeHandle};
use super::util::{client_top_left, element_not_available, upgrade};

static UIA_QUERY_EPOCH: OnceLock<Instant> = OnceLock::new();

thread_local! {
    static IN_UIA_RAISE: Cell<u32> = const { Cell::new(0) };
}

/// RAII guard suppressing [`Context::note_uia_query`] while Rune raises UIA/WinEvent
/// notifications or disconnects providers on this thread, so self-triggered re-entrant queries
/// never renew query recency or wake a dormant context.
pub(crate) struct UiaRaiseGuard;

impl UiaRaiseGuard {
    #[inline]
    pub(crate) fn enter() -> Self {
        IN_UIA_RAISE.with(|depth| depth.set(depth.get().saturating_add(1)));
        Self
    }
}

impl Drop for UiaRaiseGuard {
    #[inline]
    fn drop(&mut self) {
        IN_UIA_RAISE.with(|depth| depth.set(depth.get().saturating_sub(1)));
    }
}

#[inline]
pub(crate) fn in_uia_raise() -> bool {
    IN_UIA_RAISE.with(|depth| depth.get() != 0)
}

/// Send + Sync wrapper around a Win32 `HWND` owned by a host window.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct WindowHandle(pub(crate) HWND);

// SAFETY: Win32 `HWND` values are kernel handles safe to pass across threads when used with
// thread-safe Win32/UIA APIs (`ClientToScreen`, `DefWindowProcW`, `UiaReturnRawElementProvider`).
unsafe impl Send for WindowHandle {}
// SAFETY: `HWND` is a copyable handle with no unsynchronized interior mutability.
unsafe impl Sync for WindowHandle {}

const _: () = {
    const fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<WindowHandle>();
};

impl From<HWND> for WindowHandle {
    #[inline]
    fn from(value: HWND) -> Self {
        Self(value)
    }
}

impl From<WindowHandle> for HWND {
    #[inline]
    fn from(value: WindowHandle) -> Self {
        value.0
    }
}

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
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .do_action(request);
    }
}

/// Per-axis scroll offset emitted by `IScrollProvider::SetScrollPercent` when one axis carries
/// `UIA_ScrollPatternNoScroll` (`-1.0`), allowing the host runtime to leave the untouched axis at
/// its live offset instead of writing back a stale snapshot coordinate.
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

#[derive(Clone)]
pub(crate) struct ReactivateHandler(Arc<dyn Fn() + Send + Sync>);

impl Debug for ReactivateHandler {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        f.write_str("ReactivateHandler")
    }
}

impl ReactivateHandler {
    pub(crate) fn new(handler: impl Fn() + Send + Sync + 'static) -> Self {
        Self(Arc::new(handler))
    }

    pub(crate) fn call(&self) {
        (self.0)();
    }
}

struct PlatformNodesCache {
    nodes: FxHashMap<NodeId, PlatformNodeHandle>,
    placeholder_root: Option<PlatformNodeHandle>,
    disconnected: bool,
}

impl PlatformNodesCache {
    fn new() -> Self {
        Self {
            nodes: FxHashMap::default(),
            placeholder_root: None,
            disconnected: false,
        }
    }
}

pub(crate) struct Context {
    pub(crate) hwnd: WindowHandle,
    pub(crate) tree: SharedA11yTree,
    pub(crate) action_handler: Arc<dyn ActionHandlerNoMut + Send + Sync>,
    pub(crate) scroll_offset_handler: Option<ScrollOffsetHandler>,
    pub(crate) action_batch_handler: Option<ActionBatchHandler>,
    reactivate_handler: Option<ReactivateHandler>,
    pending_scroll_offsets: Mutex<FxHashMap<NodeId, (Option<f64>, Option<f64>)>>,
    pub(crate) is_placeholder: AtomicBool,
    disconnected: AtomicBool,
    tree_traversed: AtomicBool,
    last_uia_query_ms: AtomicU64,
    dormant: AtomicBool,
    platform_nodes: Mutex<PlatformNodesCache>,
}

impl Debug for Context {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Context")
            .field("hwnd", &self.hwnd)
            .field("tree", &self.tree)
            .field("action_handler", &"ActionHandler")
            .field("is_placeholder", &self.is_placeholder)
            .field("dormant", &self.dormant)
            .finish()
    }
}

impl Context {
    #[cfg(test)]
    pub(crate) fn new(
        hwnd: WindowHandle,
        tree: A11yTree,
        action_handler: Arc<dyn ActionHandlerNoMut + Send + Sync>,
        is_placeholder: bool,
    ) -> Arc<Self> {
        Self::new_with_all_handlers(hwnd, tree, action_handler, None, None, None, is_placeholder)
    }

    #[cfg(test)]
    pub(crate) fn new_with_handlers(
        hwnd: WindowHandle,
        tree: A11yTree,
        action_handler: Arc<dyn ActionHandlerNoMut + Send + Sync>,
        scroll_offset_handler: Option<ScrollOffsetHandler>,
        action_batch_handler: Option<ActionBatchHandler>,
        is_placeholder: bool,
    ) -> Arc<Self> {
        Self::new_with_all_handlers(
            hwnd,
            tree,
            action_handler,
            scroll_offset_handler,
            action_batch_handler,
            None,
            is_placeholder,
        )
    }

    pub(crate) fn new_with_all_handlers(
        hwnd: WindowHandle,
        tree: A11yTree,
        action_handler: Arc<dyn ActionHandlerNoMut + Send + Sync>,
        scroll_offset_handler: Option<ScrollOffsetHandler>,
        action_batch_handler: Option<ActionBatchHandler>,
        reactivate_handler: Option<ReactivateHandler>,
        is_placeholder: bool,
    ) -> Arc<Self> {
        Arc::new(Self {
            hwnd,
            tree: SharedA11yTree::new(tree),
            action_handler,
            scroll_offset_handler,
            action_batch_handler,
            reactivate_handler,
            pending_scroll_offsets: Mutex::new(FxHashMap::default()),
            is_placeholder: AtomicBool::new(is_placeholder),
            disconnected: AtomicBool::new(false),
            tree_traversed: AtomicBool::new(false),
            last_uia_query_ms: AtomicU64::new(0),
            dormant: AtomicBool::new(false),
            platform_nodes: Mutex::new(PlatformNodesCache::new()),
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
        id: NodeId,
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

    pub(crate) fn upgrade(weak: &Weak<Self>) -> ComResult<Arc<Self>> {
        let strong = upgrade(weak)?;
        if strong.disconnected.load(Ordering::Acquire) {
            return Err(element_not_available());
        }
        strong.note_uia_query();
        Ok(strong)
    }

    pub(crate) fn mark_disconnected(&self) {
        self.disconnected.store(true, Ordering::Release);
    }

    #[inline]
    pub(crate) fn is_disconnected(&self) -> bool {
        self.disconnected.load(Ordering::Acquire)
    }

    #[inline]
    pub(crate) fn is_dormant(&self) -> bool {
        self.dormant.load(Ordering::Acquire)
    }

    #[inline]
    fn record_query_ms(&self) {
        let epoch = *UIA_QUERY_EPOCH.get_or_init(now);
        let ms = epoch.elapsed().as_millis().min(u128::from(u64::MAX - 1)) as u64;
        self.last_uia_query_ms.fetch_max(ms + 1, Ordering::SeqCst);
    }

    /// Stamps the monotonic external-query clock unless inside `IN_UIA_RAISE`, returning `true`
    /// when this call atomically flips `dormant` from `true` to `false`.
    #[inline]
    pub(crate) fn note_uia_query(&self) -> bool {
        if in_uia_raise() {
            return false;
        }
        self.record_query_ms();
        if self.dormant.swap(false, Ordering::SeqCst) {
            if let Some(handler) = &self.reactivate_handler {
                handler.call();
            }
            return true;
        }
        false
    }

    #[inline]
    pub(crate) fn last_uia_query_elapsed_at(&self, at: Instant) -> Option<Duration> {
        let recorded = self.last_uia_query_ms.load(Ordering::Acquire);
        if recorded == 0 {
            return None;
        }
        let epoch = UIA_QUERY_EPOCH.get()?;
        let now_ms = at
            .saturating_duration_since(*epoch)
            .as_millis()
            .min(u128::from(u64::MAX - 1)) as u64;
        Some(Duration::from_millis(now_ms.saturating_sub(recorded - 1)))
    }

    #[inline]
    pub(crate) fn last_uia_query_elapsed(&self) -> Option<Duration> {
        self.last_uia_query_elapsed_at(now())
    }

    #[inline]
    pub(crate) fn query_silence_at(&self, at: Instant, fallback_since: Instant) -> (u64, Duration) {
        let recorded = self.last_uia_query_ms.load(Ordering::Acquire);
        let elapsed = if recorded == 0 {
            at.saturating_duration_since(fallback_since)
        } else if let Some(epoch) = UIA_QUERY_EPOCH.get() {
            let now_ms = at
                .saturating_duration_since(*epoch)
                .as_millis()
                .min(u128::from(u64::MAX - 1)) as u64;
            Duration::from_millis(now_ms.saturating_sub(recorded - 1))
        } else {
            at.saturating_duration_since(fallback_since)
        };
        (recorded, elapsed)
    }

    /// Transitions into `Dormant` iff `last_uia_query_ms` still equals `observed_ms`, preventing a
    /// concurrent MTA query from being lost between the silence check and storing `true`.
    pub(crate) fn try_enter_dormant(&self, observed_ms: u64) -> bool {
        if self.is_disconnected() || self.is_dormant() {
            return false;
        }
        self.dormant.store(true, Ordering::SeqCst);
        if self.last_uia_query_ms.load(Ordering::SeqCst) != observed_ms {
            self.dormant.store(false, Ordering::SeqCst);
            return false;
        }
        true
    }

    /// Checks silence eligibility at `at` and runs `commit` with a latch closure so the caller can
    /// hold its inbox lock while setting `dormant = true`.
    pub(crate) fn try_enter_dormant_at(
        &self,
        at: Instant,
        fallback_since: Instant,
        screen_reader_active: bool,
        min_silence: Duration,
        commit: impl FnOnce(&mut dyn FnMut() -> bool),
    ) -> Result<bool, Duration> {
        if screen_reader_active || !self.has_tree_traversed() || self.is_dormant() {
            return Ok(false);
        }
        let (observed_ms, elapsed) = self.query_silence_at(at, fallback_since);
        if elapsed < min_silence {
            return Err(min_silence.saturating_sub(elapsed));
        }
        let (mut invoked, mut entered) = (false, false);
        let mut latch = || {
            invoked = true;
            entered = self.try_enter_dormant(observed_ms);
            entered
        };
        commit(&mut latch);
        if !invoked || entered || self.is_dormant() || self.is_disconnected() {
            Ok(entered)
        } else {
            Err(min_silence)
        }
    }

    /// Wakes a dormant context without invoking `reactivate_handler` (used by host-thread paths
    /// such as `WM_SETTINGCHANGE` that enqueue `Inbox::activate` directly).
    #[inline]
    pub(crate) fn wake_from_dormant(&self) -> bool {
        if !self.dormant.swap(false, Ordering::SeqCst) {
            return false;
        }
        self.record_query_ms();
        true
    }

    /// Records that a UIA client navigated or interacted beyond bare root-only shell probes
    /// (`WM_GETOBJECT` + root `ProviderOptions` / `HostRawElementProvider` / root
    /// `GetPropertyValue` / `GetFocus`).
    #[inline]
    pub(crate) fn mark_tree_traversed(&self) {
        self.tree_traversed.store(true, Ordering::Release);
    }

    #[inline]
    pub(crate) fn has_tree_traversed(&self) -> bool {
        self.tree_traversed.load(Ordering::Acquire)
    }

    pub(crate) fn read_tree(&self) -> RwLockReadGuard<'_, A11yTree> {
        self.tree.read()
    }

    pub(crate) fn write_tree(&self) -> RwLockWriteGuard<'_, A11yTree> {
        self.tree.write()
    }

    pub(crate) fn client_top_left(&self) -> ComResult<Point> {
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
        id: NodeId,
    ) -> ComResult<PlatformNodeHandle> {
        let mut cache = self.platform_nodes.lock().unwrap_or_else(|e| e.into_inner());
        if cache.disconnected {
            return Err(element_not_available());
        }
        if let Some(result) = cache.nodes.get(&id) {
            return Ok(result.clone());
        }

        let result = PlatformNode::new(self, id);
        cache.nodes.insert(id, result.clone());
        Ok(result)
    }

    pub(crate) fn get_or_create_placeholder_root(
        self: &Arc<Self>,
    ) -> ComResult<PlatformNodeHandle> {
        let mut cache = self.platform_nodes.lock().unwrap_or_else(|e| e.into_inner());
        if cache.disconnected {
            return Err(element_not_available());
        }
        if let Some(result) = cache.placeholder_root.as_ref() {
            return Ok(result.clone());
        }

        let result = PlatformNode::unspecified_root(self);
        cache.placeholder_root = Some(result.clone());
        Ok(result)
    }

    pub(crate) fn remove_platform_node(&self, id: NodeId) {
        const SHRINK_MIN_CAP: usize = 64;
        {
            let mut cache = self.platform_nodes.lock().unwrap_or_else(|e| e.into_inner());
            if cache.nodes.remove(&id).is_some() {
                let cap = cache.nodes.capacity();
                let target = cache.nodes.len().saturating_mul(2).max(SHRINK_MIN_CAP);
                if cap > target {
                    cache.nodes.shrink_to(target);
                }
            }
        }
        self.pending_scroll_offsets
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&id);
    }

    pub(crate) fn platform_node_count(&self) -> usize {
        self.platform_nodes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .nodes
            .len()
    }

    /// Atomically marks the provider cache disconnected under its lock and drains the cached
    /// placeholder root and all cached `PlatformNode`s so no concurrent MTA thread can insert a
    /// new provider after teardown begins.
    pub(crate) fn disconnect_and_take_all_providers(&self) -> Vec<PlatformNodeHandle> {
        self.mark_disconnected();
        let mut cache = self.platform_nodes.lock().unwrap_or_else(|e| e.into_inner());
        cache.disconnected = true;
        let mut out = Vec::with_capacity(
            cache.nodes.len() + usize::from(cache.placeholder_root.is_some()),
        );
        if let Some(root) = cache.placeholder_root.take() {
            out.push(root);
        }
        out.extend(cache.nodes.drain().map(|(_, node)| node));
        out
    }

    /// If no UIA client or COM caller holds any external reference to this context or its cached
    /// providers (no in-flight `Context::upgrade`, no external COM ref on `placeholder_root` or any
    /// cached `PlatformNode`, and no uncached `PlatformNode` / `PlatformRange` holding a
    /// `Weak<Context>`), marks the context disconnected and drains all cached providers so the
    /// caller can call `UiaDisconnectProvider` outside all locks.
    pub(crate) fn try_take_if_unreferenced(self: &Arc<Self>) -> Option<Vec<PlatformNodeHandle>> {
        self.try_take_if_unreferenced_when(true)
    }

    /// Variant of [`Self::try_take_if_unreferenced`] that also aborts (without disconnecting or
    /// draining any provider) when `!allow_traversed && self.has_tree_traversed()` after proving
    /// zero external strong/COM/weak references remain, closing the MTA race where a real AT
    /// client traverses the tree right before probe-grace disconnect commits.
    pub(crate) fn try_take_if_unreferenced_when(
        self: &Arc<Self>,
        allow_traversed: bool,
    ) -> Option<Vec<PlatformNodeHandle>> {
        let mut cache = self.platform_nodes.lock().unwrap_or_else(|e| e.into_inner());
        if cache.disconnected || Arc::strong_count(self) != 1 {
            return None;
        }
        if cache
            .placeholder_root
            .as_ref()
            .is_some_and(|root| !root.is_reference_count_one())
        {
            return None;
        }
        if !cache.nodes.values().all(|node| node.is_reference_count_one()) {
            return None;
        }
        let cached_weak = cache.nodes.len() + usize::from(cache.placeholder_root.is_some());
        if Arc::weak_count(self) != cached_weak {
            return None;
        }
        // Re-check strong_count AFTER proving zero external COM refs and zero external
        // Weak<Context> handles exist, closing the MTA TOCTOU window where another thread
        // upgraded Weak<Context> and then dropped its PlatformNode/PlatformRange before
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
        cache.disconnected = true;
        self.mark_disconnected();
        let mut nodes = Vec::with_capacity(cached_weak);
        if let Some(root) = cache.placeholder_root.take() {
            nodes.push(root);
        }
        nodes.extend(cache.nodes.drain().map(|(_, node)| node));
        Some(nodes)
    }

    #[cfg(test)]
    pub(crate) fn platform_nodes_capacity(&self) -> usize {
        self.platform_nodes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .nodes
            .capacity()
    }
}

#[cfg(test)]
mod tests {
    use std::ptr;
    use std::sync::atomic::AtomicUsize;

    use crate::{Node, Role, TreeInfo, TreeUpdate, UpdateKind};

    use super::*;

    struct NoopAction;
    impl ActionHandlerNoMut for NoopAction {
        fn do_action(&self, _: ActionRequest) {}
    }

    fn sample_context(wakes: &Arc<AtomicUsize>) -> Arc<Context> {
        let update = TreeUpdate {
            nodes: vec![(NodeId(0), Node::new(Role::Window))],
            tree: Some(TreeInfo::new(NodeId(0))),
            tree_id: TreeId::ROOT,
            focus: NodeId(0),
            kind: UpdateKind::Full,
        };
        let wakes = Arc::clone(wakes);
        Context::new_with_all_handlers(
            WindowHandle(ptr::null_mut()),
            A11yTree::new(update, true),
            Arc::new(NoopAction),
            None,
            None,
            Some(ReactivateHandler::new(move || {
                wakes.fetch_add(1, Ordering::SeqCst);
            })),
            false,
        )
    }

    #[test]
    fn uia_raise_guard_nests_and_suppresses_query_stamp_and_dormant_wake() {
        let wakes = Arc::new(AtomicUsize::new(0));
        let ctx = sample_context(&wakes);
        assert!(!in_uia_raise());
        assert_eq!(ctx.last_uia_query_elapsed(), None);
        {
            let _outer = UiaRaiseGuard::enter();
            assert!(in_uia_raise());
            {
                let _inner = UiaRaiseGuard::enter();
                assert!(!ctx.note_uia_query());
                assert_eq!(ctx.last_uia_query_ms.load(Ordering::Acquire), 0);
            }
            assert!(in_uia_raise());
            assert!(!ctx.note_uia_query());
        }
        assert!(!in_uia_raise());

        let weak = Arc::downgrade(&ctx);
        assert!(Context::upgrade(&weak).is_ok());
        assert!(ctx.last_uia_query_elapsed().is_some());
        let observed = ctx.last_uia_query_ms.load(Ordering::Acquire);
        assert!(!ctx.try_enter_dormant(observed.wrapping_sub(1)));
        assert!(ctx.try_enter_dormant(observed));
        assert!(ctx.is_dormant());

        // Re-entrant upgrade inside IN_UIA_RAISE stays dormant and does not wake.
        {
            let _guard = UiaRaiseGuard::enter();
            assert!(Context::upgrade(&weak).is_ok());
            assert!(ctx.is_dormant());
            assert_eq!(wakes.load(Ordering::SeqCst), 0);
        }

        // External upgrade wakes atomically once and fires reactivate_handler.
        assert!(Context::upgrade(&weak).is_ok());
        assert!(!ctx.is_dormant());
        assert_eq!(wakes.load(Ordering::SeqCst), 1);
        assert!(Context::upgrade(&weak).is_ok());
        assert_eq!(wakes.load(Ordering::SeqCst), 1);
    }
}