//! Shared Windows UIA adapter context, COM provider cache, and MTA-safe refcount checks.

use std::cell::Cell;
use std::collections::VecDeque;
use std::fmt::{Debug, Formatter};
use std::sync::{
    Arc, Mutex, OnceLock, RwLockReadGuard, RwLockWriteGuard, Weak,
    atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering},
};
use std::time::Duration;

use rune_core::com::ComResult;
use rune_core::fx::FxHashMap;
use rune_core::time::{Instant, now};
use rune_win32::Win32::Foundation::HWND;

use crate::{A11yTree, ActionHandler, ActionRequest, NodeId, Point, Role, SharedA11yTree, TreeId};

use super::node::{PlatformNode, PlatformNodeHandle};
use super::table_scroll::WindowsTableCache;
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
        IN_UIA_RAISE.try_with(|depth| depth.set(depth.get().saturating_add(1))).ok();
        Self
    }
}

impl Drop for UiaRaiseGuard {
    #[inline]
    fn drop(&mut self) {
        IN_UIA_RAISE.try_with(|depth| depth.set(depth.get().saturating_sub(1))).ok();
    }
}

#[inline]
pub(crate) fn in_uia_raise() -> bool {
    IN_UIA_RAISE.try_with(|depth| depth.get() != 0).unwrap_or(false)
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

impl Debug for ScrollOffsetHandler { fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result { f.write_str("ScrollOffsetHandler") } }
impl ScrollOffsetHandler {
    pub(crate) fn new(handler: impl Fn(PartialScrollOffset) + Send + Sync + 'static) -> Self { Self(Arc::new(handler)) }
    pub(crate) fn call(&self, offset: PartialScrollOffset) { (self.0)(offset); }
}

#[derive(Clone)]
pub(crate) struct ActionBatchHandler(Arc<dyn Fn(Vec<ActionRequest>) + Send + Sync>);
impl Debug for ActionBatchHandler { fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result { f.write_str("ActionBatchHandler") } }
impl ActionBatchHandler {
    pub(crate) fn new(handler: impl Fn(Vec<ActionRequest>) + Send + Sync + 'static) -> Self { Self(Arc::new(handler)) }
    pub(crate) fn call(&self, requests: Vec<ActionRequest>) { (self.0)(requests); }
}

#[derive(Clone)]
pub(crate) struct ReactivateHandler(Arc<dyn Fn() + Send + Sync>);
impl Debug for ReactivateHandler { fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result { f.write_str("ReactivateHandler") } }
impl ReactivateHandler {
    pub(crate) fn new(handler: impl Fn() + Send + Sync + 'static) -> Self { Self(Arc::new(handler)) }
    pub(crate) fn call(&self) { (self.0)(); }
}

pub(crate) const MAX_PENDING_DORMANT_ACTIONS: usize = 64;

pub(crate) enum PendingAction {
    Single(ActionRequest),
    Batch(Vec<ActionRequest>),
    PartialScroll(PartialScrollOffset),
}

impl PendingAction {
    fn target(&self) -> Option<(TreeId, NodeId)> {
        match self {
            Self::Single(req) => Some((req.target_tree, req.target_node)),
            Self::Batch(reqs) => reqs.first().map(|req| (req.target_tree, req.target_node)),
            Self::PartialScroll(off) => Some((off.target_tree, off.target_node)),
        }
    }
}

struct PendingDormantAction {
    target_tree: TreeId,
    target_node: NodeId,
    expected_role: Role,
    action: PendingAction,
}

impl PendingDormantAction {
    fn matches_tree(&self, tree: &A11yTree) -> bool {
        tree.locate_node(self.target_node) == Some((self.target_node, self.target_tree))
            && tree.node_by_id(self.target_node).is_some_and(|n| n.role() == self.expected_role)
    }
}

#[derive(Default)]
struct DormantActions {
    awaiting_snapshot: bool,
    queue: VecDeque<PendingDormantAction>,
}

#[derive(Default)]
struct PlatformNodesCache {
    nodes: FxHashMap<NodeId, PlatformNodeHandle>,
    placeholder_root: Option<PlatformNodeHandle>,
    disconnected: bool,
}

const ACT_ACTIVE: u8 = 0;
const ACT_TEXT: u8 = 1;
const ACT_DORMANT: u8 = 2;

pub(crate) struct Context {
    pub(crate) hwnd: WindowHandle,
    pub(crate) tree: SharedA11yTree,
    pub(crate) action_handler: Arc<dyn ActionHandlerNoMut + Send + Sync>,
    pub(crate) scroll_offset_handler: Option<ScrollOffsetHandler>,
    pub(crate) action_batch_handler: Option<ActionBatchHandler>,
    reactivate_handler: Option<ReactivateHandler>,
    text_pattern_handler: Option<ReactivateHandler>,
    pending_scroll_offsets: Mutex<FxHashMap<NodeId, (Option<f64>, Option<f64>)>>,
    pub(crate) is_placeholder: AtomicBool,
    /// Atomic mirror of `tree.root_id()` so `WM_GETOBJECT` never locks `tree` on the UI thread.
    pub(crate) root_id: AtomicU64,
    disconnected: AtomicBool,
    tree_traversed: AtomicBool,
    last_uia_query_ms: AtomicU64,
    activity: AtomicU8,
    awaiting_snapshot: AtomicBool,
    tree_rev: AtomicU64,
    pub(crate) table_cache: Mutex<WindowsTableCache>,
    dormant_actions: Mutex<DormantActions>,
    platform_nodes: Mutex<PlatformNodesCache>,
}

impl Debug for Context {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Context")
            .field("hwnd", &self.hwnd)
            .field("tree", &self.tree)
            .field("action_handler", &"ActionHandler")
            .field("is_placeholder", &self.is_placeholder)
            .field("dormant", &self.is_dormant())
            .field("text_pattern_requested", &self.is_text_pattern_requested())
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
        Self::new_with_all_handlers(hwnd, tree, action_handler, None, None, None, None, is_placeholder)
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
            None,
            is_placeholder,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new_with_all_handlers(
        hwnd: WindowHandle,
        tree: A11yTree,
        action_handler: Arc<dyn ActionHandlerNoMut + Send + Sync>,
        scroll_offset_handler: Option<ScrollOffsetHandler>,
        action_batch_handler: Option<ActionBatchHandler>,
        reactivate_handler: Option<ReactivateHandler>,
        text_pattern_handler: Option<ReactivateHandler>,
        is_placeholder: bool,
    ) -> Arc<Self> {
        let root_id = tree.root_id().0;
        Arc::new(Self {
            hwnd,
            tree: SharedA11yTree::new(tree),
            action_handler,
            scroll_offset_handler,
            action_batch_handler,
            reactivate_handler,
            text_pattern_handler,
            pending_scroll_offsets: Mutex::new(FxHashMap::default()),
            is_placeholder: AtomicBool::new(is_placeholder),
            root_id: AtomicU64::new(root_id),
            disconnected: AtomicBool::new(false),
            tree_traversed: AtomicBool::new(false),
            last_uia_query_ms: AtomicU64::new(0),
            activity: AtomicU8::new(ACT_ACTIVE),
            awaiting_snapshot: AtomicBool::new(false),
            tree_rev: AtomicU64::new(1),
            table_cache: Mutex::new(WindowsTableCache::new()),
            dormant_actions: Mutex::new(DormantActions::default()),
            platform_nodes: Mutex::new(PlatformNodesCache::default()),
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
    pub(crate) fn root_id(&self) -> NodeId {
        NodeId(self.root_id.load(Ordering::Acquire))
    }

    #[inline]
    pub(crate) fn is_dormant(&self) -> bool { self.activity.load(Ordering::Acquire) == ACT_DORMANT }

    #[inline]
    pub(crate) fn is_text_pattern_requested(&self) -> bool { self.activity.load(Ordering::Acquire) == ACT_TEXT }

    #[inline]
    pub(crate) fn is_awaiting_snapshot(&self) -> bool { self.awaiting_snapshot.load(Ordering::Acquire) }

    #[inline]
    fn record_query_ms(&self) {
        let epoch = *UIA_QUERY_EPOCH.get_or_init(now);
        let ms = epoch.elapsed().as_millis().min(u128::from(u64::MAX - 1)) as u64;
        self.last_uia_query_ms.fetch_max(ms + 1, Ordering::SeqCst);
    }

    /// Stamps the monotonic external-query clock unless inside `IN_UIA_RAISE`, returning `true`
    /// when this call atomically flips `Dormant` back to active.
    #[inline]
    pub(crate) fn note_uia_query(&self) -> bool {
        if in_uia_raise() {
            return false;
        }
        self.record_query_ms();
        if self.activity.compare_exchange(ACT_DORMANT, ACT_ACTIVE, Ordering::SeqCst, Ordering::Relaxed).is_ok() {
            if let Some(handler) = &self.reactivate_handler {
                handler.call();
            }
            return true;
        }
        false
    }

    /// Lock-free latch invoked outside `tree` locks when an external `TextPattern` or
    /// `TextChildPattern` query requests static `Role::TextRun` expansion (reset on `Dormant`).
    pub(crate) fn note_text_pattern_requested(&self) -> bool {
        if in_uia_raise() || self.is_disconnected() { return false; }
        match self.activity.compare_exchange(ACT_ACTIVE, ACT_TEXT, Ordering::SeqCst, Ordering::Relaxed) {
            Ok(_) => {}
            Err(ACT_DORMANT) => {
                let _ = self.note_uia_query();
                if self.activity.compare_exchange(ACT_ACTIVE, ACT_TEXT, Ordering::SeqCst, Ordering::Relaxed).is_err() {
                    return false;
                }
            }
            Err(_) => return false,
        }
        if let Some(handler) = &self.text_pattern_handler { handler.call(); }
        true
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
        let mut pending = self.dormant_actions.lock().unwrap_or_else(|e| e.into_inner());
        if self.is_disconnected() || self.is_dormant() { return false; }
        let prev_awaiting = pending.awaiting_snapshot;
        pending.awaiting_snapshot = true;
        self.awaiting_snapshot.store(true, Ordering::SeqCst);
        let prev = self.activity.swap(ACT_DORMANT, Ordering::SeqCst);
        if self.last_uia_query_ms.load(Ordering::SeqCst) != observed_ms {
            let woke_by_other = self.activity.compare_exchange(ACT_DORMANT, prev, Ordering::SeqCst, Ordering::SeqCst).is_err();
            if woke_by_other && prev == ACT_TEXT {
                let _ = self.activity.compare_exchange(ACT_ACTIVE, ACT_TEXT, Ordering::SeqCst, Ordering::Relaxed);
            }
            if !woke_by_other && !prev_awaiting {
                pending.awaiting_snapshot = false;
                self.awaiting_snapshot.store(false, Ordering::SeqCst);
            }
            return false;
        }
        pending.queue.clear();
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
        if self.activity.compare_exchange(ACT_DORMANT, ACT_ACTIVE, Ordering::SeqCst, Ordering::Relaxed).is_err() {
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

    pub(crate) fn read_tree(&self) -> RwLockReadGuard<'_, A11yTree> { self.tree.read() }
    pub(crate) fn write_tree(&self) -> RwLockWriteGuard<'_, A11yTree> {
        let guard = self.tree.write();
        self.tree_rev.fetch_add(1, Ordering::AcqRel);
        guard
    }
    #[inline] pub(crate) fn tree_rev(&self) -> u64 { self.tree_rev.load(Ordering::Acquire) }

    pub(crate) fn client_top_left(&self) -> ComResult<Point> {
        client_top_left(self.hwnd)
    }

    fn do_action(&self, request: ActionRequest) {
        self.mark_tree_traversed();
        self.action_handler.do_action(request);
    }

    fn do_actions(&self, requests: Vec<ActionRequest>) {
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

    fn dispatch_action(&self, action: PendingAction) {
        match action {
            PendingAction::Single(request) => self.do_action(request),
            PendingAction::Batch(requests) => self.do_actions(requests),
            PendingAction::PartialScroll(offset) => {
                self.mark_tree_traversed();
                if let Some(handler) = &self.scroll_offset_handler {
                    handler.call(offset);
                }
            }
        }
    }

    fn clear_pending_dormant_actions(&self) {
        let mut pending = self.dormant_actions.lock().unwrap_or_else(|e| e.into_inner());
        pending.awaiting_snapshot = false;
        pending.queue.clear();
        self.awaiting_snapshot.store(false, Ordering::Release);
    }

    fn take_revalidated_dormant_actions(&self, tree: &A11yTree) -> Vec<PendingDormantAction> {
        if !self.awaiting_snapshot.load(Ordering::Acquire) {
            return Vec::new();
        }
        let drained = {
            let mut pending = self.dormant_actions.lock().unwrap_or_else(|e| e.into_inner());
            if self.is_disconnected() {
                pending.awaiting_snapshot = false;
                pending.queue.clear();
                self.awaiting_snapshot.store(false, Ordering::Release);
                return Vec::new();
            }
            if self.is_dormant() {
                return Vec::new();
            }
            pending.awaiting_snapshot = false;
            self.awaiting_snapshot.store(false, Ordering::Release);
            std::mem::take(&mut pending.queue)
        };
        drained.into_iter().filter(|a| a.matches_tree(tree)).collect()
    }

    /// Mutates `tree` under its write lock and, when `full` commits a post-wake snapshot, drains
    /// and dispatches buffered dormant actions whose target still exists with the same role.
    pub(crate) fn with_write_tree_full<R>(&self, full: bool, f: impl FnOnce(&mut A11yTree) -> R) -> R {
        self.with_write_tree_full_if(full, || true, f).expect("unconditional write must run")
    }

    /// Like [`Self::with_write_tree_full`], aborting before mutating if `allow()` returns `false`
    /// once the write lock is acquired.
    pub(crate) fn with_write_tree_full_if<R>(
        &self,
        full: bool,
        allow: impl FnOnce() -> bool,
        f: impl FnOnce(&mut A11yTree) -> R,
    ) -> Option<R> {
        let (result, ready) = {
            let mut tree = self.write_tree();
            if !allow() { return None; }
            let result = f(&mut tree);
            if full {
                self.root_id.store(tree.root_id().0, Ordering::Release);
            }
            let ready = if full { self.take_revalidated_dormant_actions(&tree) } else { Vec::new() };
            (result, ready)
        };
        if !self.is_disconnected() {
            for entry in ready {
                self.dispatch_action(entry.action);
            }
        }
        Some(result)
    }

    /// Submits `action` immediately, or buffers it (bounded, keyed by target node and role) while
    /// awaiting a fresh post-wake snapshot after dormancy. Always drops `tree` before invoking any
    /// external handler.
    pub(crate) fn submit_pending(&self, tree: RwLockReadGuard<'_, A11yTree>, action: PendingAction) {
        if !self.awaiting_snapshot.load(Ordering::Acquire) {
            drop(tree);
            self.dispatch_action(action);
            return;
        }
        let target = action.target();
        let expected_role = target.and_then(|(_, id)| tree.node_by_id(id)).map(|n| n.role());
        let (to_dispatch, queued) = match (target, expected_role) {
            (Some((target_tree, target_node)), Some(expected_role)) => {
                let mut pending = self.dormant_actions.lock().unwrap_or_else(|e| e.into_inner());
                if self.is_disconnected() {
                    (None, false)
                } else if pending.awaiting_snapshot {
                    self.mark_tree_traversed();
                    if pending.queue.len() >= MAX_PENDING_DORMANT_ACTIONS {
                        pending.queue.pop_front();
                    }
                    pending.queue.push_back(PendingDormantAction { target_tree, target_node, expected_role, action });
                    (None, true)
                } else {
                    (Some(action), false)
                }
            }
            _ => (None, false),
        };
        drop(tree);
        if let Some(action) = to_dispatch {
            self.dispatch_action(action);
        } else if queued && self.is_dormant() {
            self.note_uia_query();
        }
    }

    pub(crate) fn submit_action(&self, tree: RwLockReadGuard<'_, A11yTree>, request: ActionRequest) {
        self.submit_pending(tree, PendingAction::Single(request));
    }

    pub(crate) fn submit_actions(&self, tree: RwLockReadGuard<'_, A11yTree>, requests: Vec<ActionRequest>) {
        if !requests.is_empty() {
            self.submit_pending(tree, PendingAction::Batch(requests));
        }
    }

    pub(crate) fn submit_partial_scroll_offset(&self, tree: RwLockReadGuard<'_, A11yTree>, offset: PartialScrollOffset) {
        self.submit_pending(tree, PendingAction::PartialScroll(offset));
    }

    pub(crate) fn submit_action_for_test(self: &Arc<Self>, request: ActionRequest) -> bool {
        let weak = Arc::downgrade(self);
        let Ok(strong) = Self::upgrade(&weak) else { return false };
        let tree = strong.read_tree();
        if tree.node_by_id(request.target_node).is_none() {
            return false;
        }
        strong.submit_action(tree, request);
        true
    }

    pub(crate) fn query_pattern_for_test(self: &Arc<Self>, id: NodeId, pattern_id: i32) -> bool {
        PlatformNode { context: Arc::downgrade(self), node_id: Some(id) }.pattern_supported(pattern_id).unwrap_or(false)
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
        self.clear_pending_dormant_actions();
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
        drop(cache);
        self.clear_pending_dormant_actions();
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

    use crate::{Action, ActionData, Node, TreeInfo, TreeUpdate, UpdateKind};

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
            None,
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

    #[test]
    fn dormant_actions_buffer_is_bounded_and_revalidates_role_and_presence() {
        struct Record(Arc<Mutex<Vec<ActionRequest>>>);
        impl ActionHandlerNoMut for Record {
            fn do_action(&self, req: ActionRequest) { self.0.lock().unwrap().push(req); }
        }
        let make_tree = |r2: Option<Role>, r3: Option<Role>| {
            let mut root = Node::new(Role::Window);
            let mut kids = vec![NodeId(1)];
            let mut nodes = vec![(NodeId(1), Node::new(Role::Button))];
            if let Some(r) = r2 { kids.push(NodeId(2)); nodes.push((NodeId(2), Node::new(r))); }
            if let Some(r) = r3 { kids.push(NodeId(3)); nodes.push((NodeId(3), Node::new(r))); }
            root.set_children(kids);
            nodes.insert(0, (NodeId(0), root));
            A11yTree::new(TreeUpdate { nodes, tree: Some(TreeInfo::new(NodeId(0))), tree_id: TreeId::ROOT, focus: NodeId(0), kind: UpdateKind::Full }, true)
        };
        let wakes = Arc::new(AtomicUsize::new(0));
        let wakes_cb = Arc::clone(&wakes);
        let recorded = Arc::new(Mutex::new(Vec::new()));
        let ctx = Context::new_with_all_handlers(
            WindowHandle(ptr::null_mut()),
            make_tree(Some(Role::Button), Some(Role::Button)),
            Arc::new(Record(Arc::clone(&recorded))),
            None,
            None,
            Some(ReactivateHandler::new(move || { wakes_cb.fetch_add(1, Ordering::SeqCst); })),
            None,
            false,
        );
        let observed = ctx.last_uia_query_ms.load(Ordering::Acquire);
        assert!(ctx.try_enter_dormant(observed));
        let req = |id, action, data| ActionRequest { action, target_tree: TreeId::ROOT, target_node: NodeId(id), data };
        assert!(ctx.submit_action_for_test(req(1, Action::Click, None)));
        assert!(ctx.submit_action_for_test(req(2, Action::Click, None)));
        assert!(ctx.submit_action_for_test(req(3, Action::Click, None)));
        assert_eq!(wakes.load(Ordering::SeqCst), 1);
        assert!(recorded.lock().unwrap().is_empty());
        ctx.with_write_tree_full(false, |_| {});
        assert!(recorded.lock().unwrap().is_empty());
        ctx.with_write_tree_full(true, |t| *t = make_tree(Some(Role::Label), None));
        let got: Vec<_> = recorded.lock().unwrap().drain(..).map(|r| r.target_node).collect();
        assert_eq!(got, vec![NodeId(1)]);

        let observed = ctx.last_uia_query_ms.load(Ordering::Acquire);
        assert!(ctx.try_enter_dormant(observed));
        for i in 0..(MAX_PENDING_DORMANT_ACTIONS + 8) {
            assert!(ctx.submit_action_for_test(req(1, Action::CustomAction, Some(ActionData::CustomAction(i as i32)))));
        }
        ctx.with_write_tree_full(true, |t| *t = make_tree(Some(Role::Label), None));
        let ids: Vec<_> = recorded.lock().unwrap().drain(..).map(|r| match r.data { Some(ActionData::CustomAction(v)) => v, _ => -1 }).collect();
        assert_eq!(ids.len(), MAX_PENDING_DORMANT_ACTIONS);
        assert_eq!(ids.first().copied(), Some(8));
        assert_eq!(ids.last().copied(), Some((MAX_PENDING_DORMANT_ACTIONS + 7) as i32));
    }

    #[test]
    fn text_pattern_query_wakes_only_suppressed_static_nodes_and_resets_on_dormant() {
        use rune_win32::Win32::UI::Accessibility::{
            UIA_InvokePatternId, UIA_TextChildPatternId, UIA_TextPattern2Id, UIA_TextPatternId,
        };
        use super::super::com::test_client;

        let make_run = |s: &str| {
            let mut n = Node::new(Role::TextRun);
            n.set_value(s);
            n.set_character_lengths(s.chars().map(|c| c.len_utf8() as u8).collect::<Vec<_>>());
            n
        };
        let make_tree = |expanded: bool| {
            let mut root = Node::new(Role::Window);
            root.set_children(vec![
                NodeId(1), NodeId(2), NodeId(3), NodeId(4), NodeId(5), NodeId(6), NodeId(10),
                NodeId(17),
            ]);
            let btn = Node::new(Role::Button);
            let mut plain = Node::new(Role::Label);
            plain.set_value("Plain");
            let mut sel = Node::new(Role::Label);
            sel.set_value("Selectable");
            let empty_in = Node::new(Role::TextInput);
            let mut filled_in = Node::new(Role::TextInput);
            filled_in.set_value("Hi");
            filled_in.set_children(vec![NodeId(8)]);
            let mut doc_empty = Node::new(Role::Document);
            doc_empty.set_children(vec![NodeId(7)]);
            let mut doc_sup = Node::new(Role::Document);
            doc_sup.set_children(vec![NodeId(11), NodeId(12), NodeId(13), NodeId(14)]);
            let mut doc_sel = Node::new(Role::Label);
            doc_sel.set_value("DocSel");
            let mut doc_plain = Node::new(Role::Label);
            doc_plain.set_value("DocPlain");
            let mut doc_in = Node::new(Role::TextInput);
            doc_in.set_value("Edit");
            doc_in.set_children(vec![NodeId(16)]);
            let mut doc_outer = Node::new(Role::Document);
            doc_outer.set_children(vec![NodeId(18), NodeId(19)]);
            let mut outer_in = Node::new(Role::TextInput);
            outer_in.set_value("In");
            outer_in.set_children(vec![NodeId(20)]);
            let mut doc_inner = Node::new(Role::Document);
            doc_inner.set_children(vec![NodeId(21)]);
            let mut inner_sel = Node::new(Role::Label);
            inner_sel.set_value("Inner");
            let mut nodes = vec![
                (NodeId(1), btn),
                (NodeId(2), plain),
                (NodeId(4), empty_in),
                (NodeId(5), filled_in),
                (NodeId(8), make_run("Hi")),
                (NodeId(6), doc_empty),
                (NodeId(7), Node::new(Role::Button)),
                (NodeId(10), doc_sup),
                (NodeId(12), doc_plain),
                (NodeId(13), doc_in),
                (NodeId(14), Node::new(Role::Button)),
                (NodeId(16), make_run("Edit")),
                (NodeId(17), doc_outer),
                (NodeId(18), outer_in),
                (NodeId(19), doc_inner),
                (NodeId(20), make_run("In")),
            ];
            if expanded {
                sel.set_children(vec![NodeId(9)]);
                doc_sel.set_children(vec![NodeId(15)]);
                inner_sel.set_children(vec![NodeId(22)]);
                nodes.push((NodeId(9), make_run("Selectable")));
                nodes.push((NodeId(15), make_run("DocSel")));
                nodes.push((NodeId(22), make_run("Inner")));
            } else {
                sel.set_text_runs_suppressed();
                doc_sel.set_text_runs_suppressed();
                inner_sel.set_text_runs_suppressed();
            }
            nodes.push((NodeId(3), sel));
            nodes.push((NodeId(11), doc_sel));
            nodes.push((NodeId(21), inner_sel));
            nodes.insert(0, (NodeId(0), root));
            A11yTree::new(
                TreeUpdate {
                    nodes,
                    tree: Some(TreeInfo::new(NodeId(0))),
                    tree_id: TreeId::ROOT,
                    focus: NodeId(0),
                    kind: UpdateKind::Full,
                },
                true,
            )
        };

        let react_wakes = Arc::new(AtomicUsize::new(0));
        let text_wakes = Arc::new(AtomicUsize::new(0));
        let (rw, tw) = (Arc::clone(&react_wakes), Arc::clone(&text_wakes));
        let ctx = Context::new_with_all_handlers(
            WindowHandle(ptr::null_mut()),
            make_tree(false),
            Arc::new(NoopAction),
            None,
            None,
            Some(ReactivateHandler::new(move || { rw.fetch_add(1, Ordering::SeqCst); })),
            Some(ReactivateHandler::new(move || { tw.fetch_add(1, Ordering::SeqCst); })),
            false,
        );
        let get_pat = |id: u64, pat: i32| -> bool {
            let simple = PlatformNode::new(&ctx, NodeId(id)).to_simple();
            // SAFETY: `simple` is a live `IRawElementProviderSimple` backed by `PlatformNodeCom`.
            unsafe { test_client::get_pattern_provider(&simple, pat) }.unwrap().is_some()
        };

        assert!(!ctx.is_text_pattern_requested());
        // Root, buttons outside Document, non-selectable label, and editable inputs must not wake.
        assert!(!get_pat(0, UIA_TextPatternId));
        assert!(!get_pat(1, UIA_TextPatternId));
        assert!(!get_pat(1, UIA_TextChildPatternId));
        assert!(!get_pat(2, UIA_TextPatternId));
        assert!(!get_pat(4, UIA_TextPatternId));
        assert!(get_pat(5, UIA_TextPatternId));
        assert!(!get_pat(3, UIA_InvokePatternId));
        // Editable input and plain label inside a suppressed Document must not wake via TextChild.
        assert!(get_pat(13, UIA_TextChildPatternId));
        assert!(get_pat(12, UIA_TextChildPatternId));
        // Button-only Document and outer Document whose suppressed text lies past boundaries.
        assert!(get_pat(6, UIA_TextPatternId));
        assert!(get_pat(7, UIA_TextChildPatternId));
        assert!(get_pat(17, UIA_TextPatternId));
        assert!(!ctx.is_text_pattern_requested());
        assert_eq!((react_wakes.load(Ordering::SeqCst), text_wakes.load(Ordering::SeqCst)), (0, 0));

        // Re-entrant query inside IN_UIA_RAISE must stay suppressed.
        {
            let _guard = UiaRaiseGuard::enter();
            assert!(!get_pat(3, UIA_TextPatternId));
            assert!(!ctx.is_text_pattern_requested());
        }
        assert_eq!(text_wakes.load(Ordering::SeqCst), 0);

        // Suppressed static selectable label latches once and returns None until expanded.
        assert!(!get_pat(3, UIA_TextPatternId));
        assert!(ctx.is_text_pattern_requested());
        assert_eq!((react_wakes.load(Ordering::SeqCst), text_wakes.load(Ordering::SeqCst)), (0, 1));
        assert!(!get_pat(3, UIA_TextPatternId));
        assert_eq!(text_wakes.load(Ordering::SeqCst), 1);

        // Mismatched dormancy token keeps the latch; committing Dormant resets it.
        let observed = ctx.last_uia_query_ms.load(Ordering::Acquire);
        assert!(!ctx.try_enter_dormant(observed.wrapping_sub(1)));
        assert!(ctx.is_text_pattern_requested());
        assert!(ctx.try_enter_dormant(observed));
        assert!(ctx.is_dormant() && !ctx.is_text_pattern_requested());

        // Plain non-TextPattern wake leaves static text runs suppressed.
        assert!(ctx.note_uia_query());
        assert!(!ctx.is_dormant() && !ctx.is_text_pattern_requested());
        assert_eq!((react_wakes.load(Ordering::SeqCst), text_wakes.load(Ordering::SeqCst)), (1, 1));

        // While awaiting_snapshot, button-only Document, nested-only Document, and excluded
        // TextChild targets inside a suppressed Document still stay unlatched.
        assert!(ctx.is_awaiting_snapshot());
        assert!(get_pat(6, UIA_TextPatternId));
        assert!(get_pat(7, UIA_TextChildPatternId));
        assert!(get_pat(12, UIA_TextChildPatternId));
        assert!(get_pat(13, UIA_TextChildPatternId));
        assert!(get_pat(17, UIA_TextPatternId));
        assert!(!ctx.is_text_pattern_requested());
        assert_eq!(text_wakes.load(Ordering::SeqCst), 1);

        // Document containing a suppressed static label latches lazy expansion (non-awaiting).
        ctx.with_write_tree_full(true, |t| *t = make_tree(false));
        assert!(!ctx.is_awaiting_snapshot());
        assert!(ctx.read_tree().has_suppressed_text_runs());
        assert!(get_pat(10, UIA_TextPatternId));
        assert!(ctx.is_text_pattern_requested());
        assert_eq!(text_wakes.load(Ordering::SeqCst), 2);

        // TextChildPattern on a child inside a suppressed Document while Dormant latches both.
        let observed = ctx.last_uia_query_ms.load(Ordering::Acquire);
        assert!(ctx.try_enter_dormant(observed));
        assert!(get_pat(14, UIA_TextChildPatternId));
        assert!(!ctx.is_dormant() && ctx.is_text_pattern_requested());
        assert_eq!((react_wakes.load(Ordering::SeqCst), text_wakes.load(Ordering::SeqCst)), (2, 3));

        // TextChildPattern on a suppressed selectable label inside a Document latches expansion.
        let observed = ctx.last_uia_query_ms.load(Ordering::Acquire);
        assert!(ctx.try_enter_dormant(observed));
        assert!(ctx.wake_from_dormant());
        ctx.with_write_tree_full(true, |t| *t = make_tree(false));
        assert!(get_pat(11, UIA_TextChildPatternId));
        assert!(ctx.is_text_pattern_requested());
        assert_eq!((react_wakes.load(Ordering::SeqCst), text_wakes.load(Ordering::SeqCst)), (2, 4));

        // Stale pre-dormancy expanded label/Document latch before a fresh snapshot; empty and
        // nested-boundary-only Documents stay unlatched even while awaiting_snapshot.
        ctx.with_write_tree_full(true, |t| *t = make_tree(true));
        assert!(!ctx.is_awaiting_snapshot());
        assert!(!ctx.read_tree().has_suppressed_text_runs());
        let observed = ctx.last_uia_query_ms.load(Ordering::Acquire);
        assert!(ctx.try_enter_dormant(observed));
        assert!(get_pat(6, UIA_TextPatternId));
        assert!(get_pat(17, UIA_TextPatternId));
        assert!(!ctx.is_dormant() && !ctx.is_text_pattern_requested());
        assert_eq!((react_wakes.load(Ordering::SeqCst), text_wakes.load(Ordering::SeqCst)), (3, 4));
        assert!(get_pat(10, UIA_TextPatternId));
        assert!(ctx.is_text_pattern_requested());
        assert_eq!(text_wakes.load(Ordering::SeqCst), 5);
        let observed = ctx.last_uia_query_ms.load(Ordering::Acquire);
        assert!(ctx.try_enter_dormant(observed));
        assert!(get_pat(3, UIA_TextPattern2Id));
        assert!(ctx.is_text_pattern_requested());
        assert_eq!((react_wakes.load(Ordering::SeqCst), text_wakes.load(Ordering::SeqCst)), (4, 6));

        // Already-expanded label/Document after fresh snapshot do not re-latch once cleared.
        let observed = ctx.last_uia_query_ms.load(Ordering::Acquire);
        assert!(ctx.try_enter_dormant(observed));
        assert!(ctx.wake_from_dormant());
        ctx.with_write_tree_full(true, |t| *t = make_tree(true));
        assert!(get_pat(3, UIA_TextPatternId));
        assert!(get_pat(10, UIA_TextPatternId));
        assert!(get_pat(11, UIA_TextChildPatternId));
        assert!(!ctx.is_text_pattern_requested());
        assert_eq!(text_wakes.load(Ordering::SeqCst), 6);
        ctx.mark_disconnected();
        assert!(!ctx.note_text_pattern_requested());
    }
}