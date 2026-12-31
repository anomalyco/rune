//! [`Shared<S>`]: the typed update, shared-window and web-island queues behind
//! [`AppHandle<S>`], layered over the non-generic [`SharedCore`].

use super::*;

#[doc(hidden)] pub enum SharedWindowQueue<S: 'static> {
    Open(Vec<(crate::SharedWindowSpec<S>, crate::WindowHandle)>),
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    Closed,
}

impl<S: 'static> Default for SharedWindowQueue<S> {
    fn default() -> Self {
        Self::Open(Vec::new())
    }
}

#[doc(hidden)] pub struct Shared<S: 'static> {
    #[doc(hidden)] pub core: Arc<SharedCore>,
    #[doc(hidden)] pub menus: crate::app::shell_hooks::MenusHub<S>,
    #[doc(hidden)] pub shortcuts: crate::app::shell_hooks::ShortcutsHub<S>,
    updates: Mutex<Vec<QueuedUpdate<S>>>,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    shared_windows: Mutex<SharedWindowQueue<S>>,
    #[cfg_attr(not(any(target_arch = "wasm32", test, feature = "test-hooks")), allow(dead_code))]
    web_islands: Mutex<Vec<(WebIsland<S>, IslandHandle)>>,
    #[cfg(any(target_arch = "wasm32", test, feature = "test-hooks"))]
    island_updates: Mutex<std::collections::HashMap<u64, std::collections::VecDeque<Update<S>>>>,
    #[cfg(not(target_arch = "wasm32"))]
    pending_window_updates: Mutex<Vec<std::sync::Weak<crate::window::handle::NativeWindow>>>,
    /// Focused peer target and live peer wakers sharing this app's native menu hub.
    pub(super) menu_routing: Mutex<super::menu_target::MenuRouting<S>>,
}

impl<S: 'static> Default for Shared<S> {
    fn default() -> Self {
        Shared {
            core: Arc::default(),
            menus: crate::app::shell_hooks::MenusHub::default(),
            shortcuts: crate::app::shell_hooks::ShortcutsHub::default(),
            updates: Mutex::default(),
            shared_windows: Mutex::default(),
            web_islands: Mutex::default(),
            #[cfg(any(target_arch = "wasm32", test, feature = "test-hooks"))]
            island_updates: Mutex::default(),
            #[cfg(not(target_arch = "wasm32"))]
            pending_window_updates: Mutex::default(),
            menu_routing: Mutex::default(),
        }
    }
}

impl<S: 'static> std::ops::Deref for Shared<S> {
    type Target = SharedCore;
    fn deref(&self) -> &SharedCore { &self.core }
}

impl<S: 'static> Shared<S> {
    #[cfg(not(feature = "desktop-shell"))]
    #[doc(hidden)] pub fn with_menus(menus: crate::app::shell_hooks::MenusHub<S>) -> Self {
        Self { menus, ..Self::default() }
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn take(&self) -> Requests<S> {
        let updates = self.take_updates();
        let window_requests = self.core.take_window();
        Requests { window_requests, updates }
    }

    /// All queued updates and `AppHandle::inspect` closures in FIFO call order.
    #[doc(hidden)] pub fn take_queued(&self) -> Vec<QueuedUpdate<S>> {
        std::mem::take(&mut *crate::sync::lock_unpoisoned(&self.updates))
    }

    /// The queued updates alone; the other requests stay. Any queued `AppHandle::inspect`
    /// closures are dropped without running for hosts that cannot lend a `Runtime`.
    #[doc(hidden)] pub fn take_updates(&self) -> Vec<Update<S>> {
        self.take_queued()
            .into_iter()
            .filter_map(|item| match item {
                QueuedUpdate::Update(f) => Some(f),
                QueuedUpdate::Inspect(_) => None,
            })
            .collect()
    }

    /// Drains queued updates and `AppHandle::inspect` closures in call order against `rt`.
    /// Returns whether any entry changed the runtime.
    #[doc(hidden)] pub fn drain_runtime(&self, rt: &mut crate::runtime::Runtime<S>) -> bool {
        let mut changed = false;
        for item in self.take_queued() {
            match item {
                QueuedUpdate::Update(f) => changed |= rt.update_if(f),
                QueuedUpdate::Inspect(f) => {
                    changed |= rt.in_turn_scope(|rt| run_inspect(rt, f));
                }
            }
        }
        changed
    }

    /// Drains pre-launch updates and `AppHandle::inspect` closures in call order on a native host.
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub fn drain_startup_queued(
        &self,
        rt: &mut crate::app::shared_runtime::HostRuntime<S>,
        mut after: impl FnMut(),
    ) {
        for item in self.take_queued() {
            match item {
                QueuedUpdate::Update(f) => { let _ = rt.update_if(f); }
                QueuedUpdate::Inspect(f) => { let _ = rt.inspect_runtime(f); }
            }
            after();
        }
    }

    /// Runs the queued updates with `run`, then takes the other requests, so a window an update
    /// opens (or shows, focuses, places, quits) applies in this turn. Updates the updates queue
    /// wait for the next turn, which their wake brings.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn drain(&self, mut run: impl FnMut(Update<S>)) -> WindowRequests {
        for f in self.take_updates() { run(f); }
        self.core.take_window()
    }

    /// Drain a native window's updates and any queued `App::on_open_args` or
    /// `App::on_spotlight_open` payloads, running `after` (menu callbacks) after each update.
    #[cfg(not(target_arch = "wasm32"))]
    #[cfg_attr(not(any(test, feature = "test-hooks", target_os = "ios")), allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn drain_window_with_args(
        &self,
        rt: &mut impl DrainRuntime<S>,
        on_open_args: Option<&crate::app::shell_hooks::OnOpenArgs<S>>,
        on_spotlight_open: Option<&crate::app::OnSpotlightOpen<S>>,
        mut after: impl FnMut(bool),
    ) -> WindowRequests
    where S: 'static {
        self.drain_window_dyn(rt, on_open_args, on_spotlight_open, None, None, &mut after)
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn drain_window_with_services(
        &self,
        rt: &mut impl DrainRuntime<S>,
        on_open_args: Option<&crate::app::shell_hooks::OnOpenArgs<S>>,
        on_spotlight_open: Option<&crate::app::OnSpotlightOpen<S>>,
        on_services: Option<&mut super::super::service::ServiceHandlers<S>>,
        mut after: impl FnMut(bool),
    ) -> WindowRequests
    where S: 'static {
        self.drain_window_dyn(rt, on_open_args, on_spotlight_open, on_services, None, &mut after)
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    #[doc(hidden)] pub fn drain_window_all(
        &self,
        rt: &mut impl DrainRuntime<S>,
        on_open_args: Option<&crate::app::shell_hooks::OnOpenArgs<S>>,
        on_spotlight_open: Option<&crate::app::OnSpotlightOpen<S>>,
        on_services: Option<&mut super::super::service::ServiceHandlers<S>>,
        on_share: Option<&crate::app::shell_hooks::OnShare<S>>,
        mut after: impl FnMut(bool),
    ) -> WindowRequests
    where S: 'static {
        self.drain_window_dyn(rt, on_open_args, on_spotlight_open, on_services, on_share, &mut after)
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[inline(never)]
    fn drain_window_dyn(
        &self,
        rt: &mut dyn DynDrainRuntime<S>,
        on_open_args: Option<&crate::app::shell_hooks::OnOpenArgs<S>>,
        on_spotlight_open: Option<&crate::app::OnSpotlightOpen<S>>,
        on_services: Option<&mut super::super::service::ServiceHandlers<S>>,
        on_share: Option<&crate::app::shell_hooks::OnShare<S>>,
        after: &mut dyn FnMut(bool),
    ) -> WindowRequests {
        // Only these updates’ minimizes, and only those that survive their pick callbacks, are
        // ordered here; a minimize a handler or nested callback latched is already in the machine.
        let mut minimize = None;
        for item in self.take_queued() {
            match item {
                QueuedUpdate::Update(f) => {
                    let (changed, ordered) = rt.update_if_ordered_dyn(OrderedDrainOp::Update(f));
                    drain_window_step(&mut minimize, after, changed, ordered);
                }
                QueuedUpdate::Inspect(f) => {
                    let changed = rt.inspect_dyn(f);
                    drain_window_step(&mut minimize, after, changed, None);
                }
            }
        }
        if let Some(hook) = on_open_args {
            for launch in self.core.take_open_args() {
                let (changed, ordered) =
                    rt.update_if_ordered_dyn(OrderedDrainOp::OpenArgs { hook, launch });
                drain_window_step(&mut minimize, after, changed, ordered);
            }
        }
        if let Some(hook) = on_spotlight_open {
            for id in self.core.take_spotlight_opens() {
                let (changed, ordered) =
                    rt.update_if_ordered_dyn(OrderedDrainOp::SpotlightOpen { hook, id });
                drain_window_step(&mut minimize, after, changed, ordered);
            }
        }
        if let Some(handlers) = on_services && !handlers.is_empty() {
            for req in self.core.take_services() {
                if handlers.has(&req.message) {
                    let (changed, ordered) =
                        rt.update_if_ordered_dyn(OrderedDrainOp::Service { handlers, req: &req });
                    drain_window_step(&mut minimize, after, changed, ordered);
                }
            }
        }
        if let Some(hook) = on_share {
            for content in self.core.take_shares() {
                let (changed, ordered) =
                    rt.update_if_ordered_dyn(OrderedDrainOp::Share { hook, content });
                drain_window_step(&mut minimize, after, changed, ordered);
            }
        }
        self.core.finish_drain_window(rt.core_mut_dyn(), minimize)
    }

    /// Drain a native window's updates and any queued `App::on_share` payloads.
    #[cfg(not(target_arch = "wasm32"))]
    #[cfg_attr(not(any(test, feature = "test-hooks", target_os = "android")), allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn drain_window_with_share(
        &self,
        rt: &mut impl DrainRuntime<S>,
        on_share: Option<&crate::app::shell_hooks::OnShare<S>>,
        mut after: impl FnMut(bool),
    ) -> WindowRequests
    where S: 'static {
        self.drain_window_dyn(rt, None, None, None, on_share, &mut after)
    }

    /// Drain a native window's updates, running `after` (menu callbacks) after each update.
    #[cfg(not(target_arch = "wasm32"))]
    #[cfg_attr(not(any(test, feature = "test-hooks", target_os = "ios")), allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn drain_window(&self, rt: &mut impl DrainRuntime<S>, mut after: impl FnMut(bool)) -> WindowRequests
    where S: 'static {
        self.drain_window_dyn(rt, None, None, None, None, &mut after)
    }

    /// Permanently closes this app's queues and waker once its host finishes or is rejected,
    /// dropping any queued or later updates, window requests, overlays, and shared-window opens.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline(never)]
    #[doc(hidden)] pub fn close_host(&self) {
        self.core.close_host();
        crate::app::io_source::remove_for_owner(self.core.id());
        let dropped_updates = std::mem::take(&mut *crate::sync::lock_unpoisoned(&self.updates));
        let dropped_islands = std::mem::take(&mut *crate::sync::lock_unpoisoned(&self.web_islands));
        #[cfg(any(target_arch = "wasm32", test, feature = "test-hooks"))]
        self.purge_all_island_updates();
        self.close_shared_windows();
        #[cfg(not(target_arch = "wasm32"))]
        self.purge_pending_window_updates();
        self.clear_menu_routing();
        drop((dropped_updates, dropped_islands));
    }

    #[inline(never)]
    fn queue_item(&self, item: QueuedUpdate<S>) {
        if self.core.is_closed() { return; }
        let mut updates = crate::sync::lock_unpoisoned(&self.updates);
        if self.core.is_closed() {
            drop(updates);
            drop(item);
            return;
        }
        updates.push(item);
    }

    /// Queues `f` for the next `take`, as `AppHandle::update_if` does, without waking the loop.
    #[inline(never)]
    #[doc(hidden)] pub fn queue_update(&self, f: Update<S>) {
        self.queue_item(QueuedUpdate::Update(f));
    }

    /// Queues `f` and wakes the event loop.
    #[doc(hidden)] pub fn push_update(&self, f: Update<S>) {
        self.queue_update(f);
        self.core.wake();
    }

    /// Queues an [`AppHandle::inspect`](crate::AppHandle::inspect) closure and wakes the event loop.
    #[doc(hidden)] pub fn push_inspect(&self, f: Inspect<S>) {
        self.queue_item(QueuedUpdate::Inspect(f));
        self.core.wake();
    }

    /// Creates an [`IslandHandle`] for `canvas_id` bound to this owning app.
    #[doc(hidden)] pub fn new_web_island_handle(self: &Arc<Self>, canvas_id: &str) -> IslandHandle {
        let handle = IslandHandle::new(canvas_id);
        self.bind_web_island(&handle);
        handle
    }

    /// Binds `handle` to this owning app so targeted [`AppHandle::update_island`] calls validate
    /// ownership and purge queued updates immediately on unmount, mount failure, or teardown.
    #[cfg_attr(any(target_arch = "wasm32", test, feature = "test-hooks"), inline(never))]
    #[doc(hidden)] pub fn bind_web_island(self: &Arc<Self>, handle: &IslandHandle) {
        #[cfg(any(target_arch = "wasm32", test, feature = "test-hooks"))]
        {
            let island_id = handle.inner.id();
            handle.inner.bind_owner_app(self.core.id());
            let weak_host = Arc::downgrade(self);
            self.core.set_island_updates_purge(Box::new(move || {
                if let Some(shared) = weak_host.upgrade() {
                    shared.purge_all_island_updates();
                }
            }));
            let weak = Arc::downgrade(self);
            handle.inner.set_purge(Box::new(move || {
                if let Some(shared) = weak.upgrade() {
                    shared.purge_island_updates(island_id);
                }
            }));
        }
        #[cfg(not(any(target_arch = "wasm32", test, feature = "test-hooks")))]
        {
            let _ = handle;
        }
    }

    /// Queues a dynamically mounted shared-state web island and wakes the event loop.
    #[doc(hidden)] pub fn push_web_island(self: &Arc<Self>, island: WebIsland<S>, handle: IslandHandle) {
        if self.core.is_closed() {
            #[cfg(target_arch = "wasm32")]
            super::super::web_island::release_direct_canvas(&island.canvas_id);
            return;
        }
        self.bind_web_island(&handle);
        {
            let mut islands = crate::sync::lock_unpoisoned(&self.web_islands);
            if self.core.is_closed() {
                drop(islands);
                #[cfg(target_arch = "wasm32")]
                super::super::web_island::release_direct_canvas(&island.canvas_id);
                drop((island, handle));
                return;
            }
            islands.push((island, handle));
        }
        self.core.wake();
    }

    /// Queues a targeted update for `island` in FIFO order and wakes only that island.
    /// Drops `f` immediately when the app is closed, `island` belongs to another app, or `island`
    /// has already unmounted, failed to mount, or closed.
    #[cfg(any(target_arch = "wasm32", test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn push_island_update(&self, island: &IslandHandle, f: Update<S>) {
        if self.core.is_closed()
            || island.inner.owner_app_id() != self.core.id()
            || island.inner.is_closed()
        {
            drop(f);
            return;
        }
        let island_id = island.inner.id();
        let rejected = {
            let mut queues = crate::sync::lock_unpoisoned(&self.island_updates);
            if self.core.is_closed() || island.inner.is_closed() {
                Some(f)
            } else {
                queues.entry(island_id).or_default().push_back(f);
                None
            }
        };
        if let Some(f) = rejected {
            drop(f);
            return;
        }
        island.inner.notify();
    }

    /// Number of targeted updates currently queued for `island_id`.
    #[cfg(any(target_arch = "wasm32", test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn island_update_len(&self, island_id: u64) -> usize {
        crate::sync::lock_unpoisoned(&self.island_updates)
            .get(&island_id)
            .map_or(0, std::collections::VecDeque::len)
    }

    /// Pops the next queued FIFO targeted update for `island_id`, removing the map entry once
    /// empty so a reentrant `IslandHandle::unmount()` cancels and drops remaining callbacks.
    #[cfg(any(target_arch = "wasm32", test, feature = "test-hooks"))]
    #[inline(never)]
    #[doc(hidden)] pub fn pop_island_update(&self, island_id: u64) -> Option<Update<S>> {
        let mut queues = crate::sync::lock_unpoisoned(&self.island_updates);
        let next = queues
            .get_mut(&island_id)
            .and_then(std::collections::VecDeque::pop_front);
        if queues
            .get(&island_id)
            .is_some_and(std::collections::VecDeque::is_empty)
        {
            queues.remove(&island_id);
        }
        next
    }

    /// Purges and drops all queued targeted updates for `island_id` outside the queue mutex.
    #[cfg(any(target_arch = "wasm32", test, feature = "test-hooks"))]
    #[inline(never)]
    #[doc(hidden)] pub fn purge_island_updates(&self, island_id: u64) {
        let dropped = crate::sync::lock_unpoisoned(&self.island_updates).remove(&island_id);
        drop(dropped);
    }

    /// Purges and drops all queued targeted updates across all islands outside the queue mutex.
    #[cfg(any(target_arch = "wasm32", test, feature = "test-hooks"))]
    #[inline(never)]
    #[doc(hidden)] pub fn purge_all_island_updates(&self) {
        let dropped = std::mem::take(&mut *crate::sync::lock_unpoisoned(&self.island_updates));
        drop(dropped);
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn island_update_count(&self, island_id: u64) -> usize {
        self.island_update_len(island_id)
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn total_island_update_queues(&self) -> usize {
        crate::sync::lock_unpoisoned(&self.island_updates).len()
    }

    /// Whether any dynamically mounted shared-state web islands wait to be drained.
    #[cfg_attr(not(any(target_arch = "wasm32", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub fn has_web_islands(&self) -> bool {
        !crate::sync::lock_unpoisoned(&self.web_islands).is_empty()
    }

    /// Clones raw canvas targets for queued shared-state web islands without draining them.
    #[cfg(target_arch = "wasm32")]
    #[doc(hidden)] pub fn web_island_canvas_ids(&self) -> Vec<String> {
        crate::sync::lock_unpoisoned(&self.web_islands)
            .iter()
            .map(|(island, _)| island.canvas_id.clone())
            .collect()
    }

    /// Drains queued shared-state web islands requested through `AppHandle::mount_web_island`.
    #[cfg_attr(not(any(target_arch = "wasm32", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub fn take_web_islands(&self) -> Vec<(WebIsland<S>, IslandHandle)> {
        std::mem::take(&mut *crate::sync::lock_unpoisoned(&self.web_islands))
    }

    /// Whether any typed updates, `App::on_open_args`, or `App::on_spotlight_open` payloads wait
    /// to be drained.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn has_updates(&self) -> bool {
        !self.updates.lock().unwrap().is_empty() || core_has_pending_payloads(&self.core)
    }

    #[doc(hidden)] pub fn push_shared_window(
        &self,
        spec: crate::SharedWindowSpec<S>,
        handle: crate::WindowHandle,
    ) -> bool {
        let accepted = {
            let mut shared_windows = crate::sync::lock_unpoisoned(&self.shared_windows);
            match &mut *shared_windows {
                SharedWindowQueue::Open(pending) => {
                    pending.push((spec, handle));
                    true
                }
                SharedWindowQueue::Closed => false,
            }
        };
        if accepted {
            self.core.wake();
        }
        accepted
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn has_shared_windows(&self) -> bool {
        let shared_windows = crate::sync::lock_unpoisoned(&self.shared_windows);
        match &*shared_windows {
            SharedWindowQueue::Open(pending) => !pending.is_empty(),
            SharedWindowQueue::Closed => false,
        }
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn take_shared_windows(&self) -> Vec<(crate::SharedWindowSpec<S>, crate::WindowHandle)> {
        let mut shared_windows = crate::sync::lock_unpoisoned(&self.shared_windows);
        match &mut *shared_windows {
            SharedWindowQueue::Open(pending) => std::mem::take(pending),
            SharedWindowQueue::Closed => Vec::new(),
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[inline(never)]
    pub(crate) fn track_pending_window_update(&self, native: &Arc<crate::window::handle::NativeWindow>) {
        if self.core.is_closed() {
            crate::window::handle::updates::purge_pending_for(native, self.core.id());
            return;
        }
        let mut tracked = crate::sync::lock_unpoisoned(&self.pending_window_updates);
        if self.core.is_closed() {
            drop(tracked);
            crate::window::handle::updates::purge_pending_for(native, self.core.id());
            return;
        }
        tracked.retain(|w| w.strong_count() > 0);
        tracked.push(Arc::downgrade(native));
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[inline(never)]
    fn purge_pending_window_updates(&self) {
        let tracked = std::mem::take(&mut *crate::sync::lock_unpoisoned(&self.pending_window_updates));
        let caller_id = self.core.id();
        for weak in tracked {
            if let Some(native) = weak.upgrade() {
                crate::window::handle::updates::purge_pending_for(&native, caller_id);
            }
        }
    }

    #[inline(never)]
    #[doc(hidden)] pub fn close_shared_windows(&self) {
        let dropped = std::mem::replace(
            &mut *crate::sync::lock_unpoisoned(&self.shared_windows),
            SharedWindowQueue::Closed,
        );
        if let SharedWindowQueue::Open(pending) = dropped {
            for (spec, handle) in pending {
                mark_shared_window_parent_closed(&handle);
                drop(spec);
            }
        }
    }
}

/// By-value ordered drain operation passed across [`DynDrainRuntime`] so uninvoked payloads drop
/// inside [`DrainRuntime::update_if_ordered_drain`] before any enclosing turn-scope `leave` runs.
#[cfg(not(target_arch = "wasm32"))]
enum OrderedDrainOp<'a, S: 'static> {
    Update(Update<S>),
    OpenArgs {
        hook: &'a crate::app::shell_hooks::OnOpenArgs<S>,
        launch: crate::app::shell_hooks::LaunchArgs,
    },
    SpotlightOpen {
        hook: &'a crate::app::OnSpotlightOpen<S>,
        id: String,
    },
    Service {
        handlers: &'a mut super::super::service::ServiceHandlers<S>,
        req: &'a super::super::service::ServiceRequest,
    },
    Share {
        hook: &'a crate::app::shell_hooks::OnShare<S>,
        content: crate::app::shell_hooks::SharedContent,
    },
}

#[cfg(not(target_arch = "wasm32"))]
#[inline(never)]
fn run_drain_op<S: 'static>(op: OrderedDrainOp<'_, S>, s: &mut S, tx: &mut crate::el::Tx) -> bool {
    match op {
        OrderedDrainOp::Update(f) => f(s, tx),
        OrderedDrainOp::OpenArgs { hook, launch } => {
            hook(s, launch, tx);
            true
        }
        OrderedDrainOp::SpotlightOpen { hook, id } => {
            hook(s, id, tx);
            true
        }
        OrderedDrainOp::Service { handlers, req } => {
            handlers.dispatch(&req.message, s, &req.input, tx);
            true
        }
        OrderedDrainOp::Share { hook, content } => {
            hook(s, content, tx);
            true
        }
    }
}

/// Dyn-compatible adapter over [`DrainRuntime<S>`] (whose `update_if_ordered_drain` takes a
/// generic `impl FnOnce` and cannot be used directly as a trait object).
#[cfg(not(target_arch = "wasm32"))]
trait DynDrainRuntime<S: 'static> {
    fn update_if_ordered_dyn(
        &mut self,
        op: OrderedDrainOp<'_, S>,
    ) -> (bool, Option<std::num::NonZeroU64>);
    fn inspect_dyn(&mut self, f: Inspect<S>) -> bool;
    fn core_mut_dyn(&mut self) -> &mut crate::runtime::RuntimeCore;
}

#[cfg(not(target_arch = "wasm32"))]
const _: Option<&dyn DynDrainRuntime<()>> = None;

#[cfg(not(target_arch = "wasm32"))]
impl<S: 'static, R: DrainRuntime<S>> DynDrainRuntime<S> for R {
    #[inline(never)]
    fn update_if_ordered_dyn(
        &mut self,
        op: OrderedDrainOp<'_, S>,
    ) -> (bool, Option<std::num::NonZeroU64>) {
        self.update_if_ordered_drain(move |s, tx| run_drain_op(op, s, tx))
    }

    #[inline(never)]
    fn inspect_dyn(&mut self, f: Inspect<S>) -> bool {
        self.inspect_drain(f)
    }

    #[inline]
    fn core_mut_dyn(&mut self) -> &mut crate::runtime::RuntimeCore {
        self.core_mut_drain()
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[inline(never)]
fn drain_window_step(
    minimize: &mut Option<std::num::NonZeroU64>,
    after: &mut dyn FnMut(bool),
    changed: bool,
    ordered: Option<std::num::NonZeroU64>,
) {
    *minimize = (*minimize).max(ordered);
    after(changed);
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[inline(never)]
fn core_has_pending_payloads(core: &SharedCore) -> bool {
    core.has_open_args()
        || core.has_spotlight_opens()
        || core.has_services()
        || core.has_shares()
}

#[cold]
#[inline(never)]
fn mark_shared_window_parent_closed(handle: &crate::WindowHandle) {
    handle.mark_closed(Some("parent window is closed".into()));
}

impl WindowRequests {
    /// Asks something of the window itself: show, hide or close it, focus or minimize it, or
    /// move it. A request added here reaches both `only_updates` and `Shared::window_pending`.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(super) fn asks_window(&self) -> bool {
        self.window.is_some()
            || self.activation.is_some()
            || self.position.is_some()
            || self.logical_position.is_some()
            || self.place.is_some()
            || self.app_hide.is_some()
            || self.release_first_present
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    pub(super) fn latch_app_hide(&self, rt: &mut crate::runtime::RuntimeCore) {
        if let Some((order, req)) = self.app_hide {
            rt.host.latch_app_hide(order, req);
        }
    }
}

impl SharedCore {
    #[doc(hidden)] pub fn set_app_hide(&self, req: crate::AppHideRequest) {
        self.request(|q| q.app_hide = Some((window_request_order(), req)));
    }

    #[doc(hidden)] pub fn release_first_present(&self) {
        self.request(|q| q.release_first_present = true);
    }
}

impl SharedCore {
    #[doc(hidden)] pub fn gpu_adapter_info(&self) -> Option<rune_gpu::AdapterInfo> {
        if self.is_closed() {
            return None;
        }
        if let Some(info) = crate::sync::lock_unpoisoned(&self.gpu_adapter_info).as_deref() {
            return Some(info.clone());
        }
        crate::sync::lock_unpoisoned(&self.native_window)
            .as_ref()
            .and_then(std::sync::Weak::upgrade)?
            .gpu_adapter_info()
    }

    #[doc(hidden)] pub fn set_gpu_adapter_info(&self, info: Option<std::sync::Arc<rune_gpu::AdapterInfo>>) {
        *crate::sync::lock_unpoisoned(&self.gpu_adapter_info) = info;
    }
}

#[cfg(test)]
#[cfg(not(target_arch = "wasm32"))]
mod tests {
    use std::num::NonZeroU64;
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::sync::{Arc, Mutex};

    use super::Shared;
    use super::super::DrainRuntime;
    use crate::el::Tx;
    use crate::runtime::{Env, RuntimeCore};
    use crate::text::TextSystem;

    struct DropLog {
        events: Arc<Mutex<Vec<&'static str>>>,
        label: &'static str,
    }

    impl Drop for DropLog {
        fn drop(&mut self) {
            crate::sync::lock_unpoisoned(&self.events).push(self.label);
        }
    }

    struct RecordingDrainRuntime {
        events: Arc<Mutex<Vec<&'static str>>>,
        unwind_before_invoke: bool,
        core: Box<RuntimeCore>,
    }

    impl DrainRuntime<()> for RecordingDrainRuntime {
        fn update_if_ordered_drain(
            &mut self,
            f: impl FnOnce(&mut (), &mut Tx) -> bool,
        ) -> (bool, Option<NonZeroU64>) {
            let _leave = DropLog { events: Arc::clone(&self.events), label: "leave" };
            let callback = f;
            if self.unwind_before_invoke {
                panic!("pre-invocation unwind");
            }
            drop(callback);
            (false, None)
        }

        fn core_mut_drain(&mut self) -> &mut RuntimeCore {
            &mut self.core
        }
    }

    #[test]
    fn drain_window_drops_uninvoked_payload_before_leave() {
        for unwind_before_invoke in [true, false] {
            let events = Arc::new(Mutex::new(Vec::new()));
            let payload = DropLog { events: Arc::clone(&events), label: "payload_dropped" };
            let shared = Shared::<()>::default();
            shared.queue_update(Box::new(move |_, _| {
                drop(payload);
                true
            }));
            let mut rt = RecordingDrainRuntime {
                events: Arc::clone(&events),
                unwind_before_invoke,
                core: Box::new(RuntimeCore::new((64.0, 48.0), Env::default(), TextSystem::default())),
            };
            let result = catch_unwind(AssertUnwindSafe(|| {
                drop(shared.drain_window(&mut rt, |_| {}));
            }));
            assert_eq!(result.is_err(), unwind_before_invoke);
            assert_eq!(*crate::sync::lock_unpoisoned(&events), ["payload_dropped", "leave"]);
        }
    }
}
