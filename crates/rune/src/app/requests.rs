use super::*;
use std::num::NonZeroU64;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// Compare a Tx call on the UI thread with a handle request published under the queue lock.
/// The counter carries no request data; only its modification order is shared.
pub(crate) fn window_request_order() -> NonZeroU64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NonZeroU64::new(NEXT.fetch_add(1, Ordering::Relaxed)).expect("window request order exhausted")
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum WindowRequest {
    /// Show and focus, with an activation token when one was forwarded.
    Open(Option<String>),
    Show,
    Hide,
    Close,
}

/// What `AppHandle` asked of the window's activation: bring it forward, or minimize it. The
/// later of the two wins. A show leaves it alone so a minimize can follow one; opening,
/// hiding, closing or focusing the window takes a minimize back out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Activation {
    /// Focus and activate an already-visible window, restoring it if minimized.
    Focus,
    /// Minimize the window, after a show in the same turn.
    Minimize,
}

/// The non-generic part of [`Requests<S>`], drained by the window host.
#[derive(Default)]
pub(crate) struct WindowRequests {
    last_cancel: Option<NonZeroU64>,
    pub window: Option<WindowRequest>,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub dock: Option<bool>,
    /// `AppHandle::set_color_scheme`: app-wide light/dark appearance override; last-wins.
    pub color_scheme: Option<crate::ColorScheme>,
    /// `AppHandle::focus` or `AppHandle::minimize`; last-wins (`cancel_minimize`).
    pub activation: Option<Activation>,
    pub position: Option<(i32, i32)>,
    pub logical_position: Option<(f64, f64)>,
    pub place: Option<crate::windows::PlaceRequest>,
    /// `AppHandle::quit` or `AppHandle::relaunch`, and what follows the exit.
    pub quit: Option<crate::quit::After>,
    /// `AppHandle::wake` asked for `poll`.
    pub woken: bool,
    /// `AppHandle::wake_urgent` asked for one-shot urgent frame admission on macOS.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub urgent: bool,
}

impl WindowRequests {
    /// Asks something of the window itself: show, hide or close it, focus or minimize it, or
    /// move it. A request added here reaches both `only_updates` and `Shared::window_pending`.
    fn asks_window(&self) -> bool {
        self.window.is_some()
            || self.activation.is_some()
            || self.position.is_some()
            || self.logical_position.is_some()
            || self.place.is_some()
    }

    /// A later open, hide, close or focus takes a minimize back out; a show leaves it, so a
    /// minimize can follow one.
    fn cancel_minimize(&mut self) {
        self.last_cancel = Some(window_request_order());
        if self.activation == Some(Activation::Minimize) { self.activation = None; }
    }

    /// Nothing but updates: no wake for `poll`, no window, focus or geometry request.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn only_updates(&self) -> bool {
        !self.woken && !self.urgent && !self.asks_window()
    }

    /// An inbox wake with no native window work that must run through an ordinary frame.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn poll_only(&self) -> bool {
        !self.urgent && !self.asks_window() && self.dock.is_none()
            && self.color_scheme.is_none() && self.quit.is_none()
    }
}

#[cfg(test)]
pub(crate) struct Requests<S> {
    pub(crate) window_requests: WindowRequests,
    pub updates: Vec<Update<S>>,
}

#[cfg(test)]
impl<S> Default for Requests<S> {
    fn default() -> Self {
        Requests {
            window_requests: WindowRequests::default(),
            updates: Vec::new(),
        }
    }
}

#[cfg(test)]
impl<S> std::ops::Deref for Requests<S> {
    type Target = WindowRequests;
    fn deref(&self) -> &WindowRequests { &self.window_requests }
}

/// Deferred overlay builders queued by `AppHandle::overlay`, closed once the owning host ends.
#[cfg(not(target_arch = "wasm32"))]
enum OverlayQueue {
    Open(Vec<crate::overlay::OverlayBuilder>),
    Closed,
}

#[cfg(not(target_arch = "wasm32"))]
impl Default for OverlayQueue {
    fn default() -> Self {
        Self::Open(Vec::new())
    }
}

/// Non-generic shared state backing [`AppHandle<S>`] and the window host.
#[derive(Default)]
pub(crate) struct SharedCore {
    requests: Mutex<WindowRequests>,
    pub(super) wake: Mutex<Option<crate::runtime::Waker>>,
    /// Published by the window host for `AppHandle::is_visible` / `window_error`.
    pub(crate) visible: AtomicBool,
    /// `AppHandle::quit` was called, or the web app is ending.
    pub(crate) quitting: AtomicBool,
    /// The owning host permanently finished or was rejected before starting; further work drops.
    closed: AtomicBool,
    pub(crate) window_error: Mutex<Option<String>>,
    /// Shared terminal GPU-loss latch synced from `App::gpu_loss_policy` so any `AppHandle`
    /// cloned before or after `.gpu_loss_policy(...)` sees the app's latch.
    #[cfg(not(target_arch = "wasm32"))]
    gpu_loss_latch: Mutex<Option<Arc<crate::render::loss_latch::GpuLossLatch>>>,
    #[cfg(not(target_arch = "wasm32"))]
    overlays: Mutex<OverlayQueue>,
    #[cfg(target_arch = "wasm32")]
    web_overlays: Mutex<Vec<crate::platform::web_math::in_canvas::WebOverlayBuilder>>,
    /// Secondary-instance launch payloads queued for `App::on_open_args`.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    open_args: Mutex<Vec<crate::LaunchArgs>>,
    /// CoreSpotlight item identifiers queued for `App::on_spotlight_open`.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    spotlight_opens: Mutex<Vec<String>>,
    /// macOS `NSServices` invocations queued for `App::on_service`.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    services: Mutex<Vec<super::service::ServiceRequest>>,
}

impl SharedCore {
    #[inline]
    pub(crate) fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    /// Closes this core's queues and waker once its host finishes, dropping pending and later
    /// requests without clearing `window_error`.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn close_host(&self) {
        self.closed.store(true, Ordering::Release);
        self.visible.store(false, Ordering::Release);
        let dropped_wake = crate::sync::lock_unpoisoned(&self.wake).take();
        let dropped_requests = std::mem::take(&mut *crate::sync::lock_unpoisoned(&self.requests));
        let dropped_args = std::mem::take(&mut *crate::sync::lock_unpoisoned(&self.open_args));
        let dropped_spotlight = std::mem::take(&mut *crate::sync::lock_unpoisoned(&self.spotlight_opens));
        let dropped_services = std::mem::take(&mut *crate::sync::lock_unpoisoned(&self.services));
        #[cfg(not(target_arch = "wasm32"))]
        self.close_overlays();
        #[cfg(target_arch = "wasm32")]
        drop(std::mem::take(&mut *crate::sync::lock_unpoisoned(&self.web_overlays)));
        drop((dropped_wake, dropped_requests, dropped_args, dropped_spotlight, dropped_services));
    }

    /// Installs the event loop's wake-up and wakes it once for requests made before it existed.
    pub fn connect(&self, wake: crate::runtime::Waker) {
        if self.is_closed() {
            return;
        }
        {
            let mut slot = crate::sync::lock_unpoisoned(&self.wake);
            if self.is_closed() {
                return;
            }
            *slot = Some(wake);
        }
        self.wake();
    }

    pub fn wake(&self) {
        if self.is_closed() {
            return;
        }
        let wake = crate::sync::lock_unpoisoned(&self.wake).clone();
        if let Some(wake) = wake {
            wake();
        }
    }

    fn request(&self, f: impl FnOnce(&mut WindowRequests)) {
        if self.is_closed() {
            return;
        }
        {
            let mut q = crate::sync::lock_unpoisoned(&self.requests);
            if self.is_closed() {
                return;
            }
            f(&mut q);
        }
        self.wake();
    }

    pub(crate) fn wake_app(&self) {
        self.request(|q| q.woken = true);
    }

    pub(crate) fn wake_urgent(&self) {
        self.request(|q| { q.woken = true; q.urgent = true; });
    }

    pub(crate) fn open(&self) {
        self.request(|q| { q.window = Some(WindowRequest::Open(None)); q.cancel_minimize(); });
    }

    pub(crate) fn show(&self) {
        self.request(|q| q.window = Some(WindowRequest::Show));
    }

    pub(crate) fn hide(&self) {
        self.request(|q| { q.window = Some(WindowRequest::Hide); q.cancel_minimize(); });
    }

    pub(crate) fn focus(&self) {
        self.request(|q| { q.cancel_minimize(); q.activation = Some(Activation::Focus); });
    }

    pub(crate) fn set_position(&self, position: (i32, i32)) {
        self.request(|q| { q.position = Some(position); q.logical_position = None; q.place = None; });
    }

    pub(crate) fn set_logical_position(&self, position: (f64, f64)) {
        self.request(|q| { q.logical_position = Some(position); q.position = None; q.place = None; });
    }

    pub(crate) fn place(&self, display: crate::DisplayTarget, placement: crate::OverlayPlacement) {
        let place = crate::windows::PlaceRequest::new(display, placement);
        self.request(|q| { q.place = Some(place); q.position = None; q.logical_position = None; });
    }

    pub(crate) fn activate(&self, token: String) {
        self.request(|q| { q.window = Some(WindowRequest::Open(Some(token).filter(|t| !t.is_empty()))); q.cancel_minimize(); });
    }

    pub(crate) fn close(&self) {
        self.request(|q| { q.window = Some(WindowRequest::Close); q.cancel_minimize(); });
    }

    pub(crate) fn minimize(&self) {
        self.request(|q| { q.activation = Some(Activation::Minimize); });
    }

    pub(crate) fn quit(&self) {
        if self.is_closed() { return; }
        self.quitting.store(true, Ordering::Release);
        self.request(|q| q.quit = q.quit.max(Some(crate::quit::After::Exit)));
    }

    pub(crate) fn relaunch(&self) {
        if self.is_closed() { return; }
        self.quitting.store(true, Ordering::Release);
        self.request(|q| q.quit = Some(crate::quit::After::Relaunch));
    }

    pub(crate) fn set_dock_icon(&self, visible: bool) {
        self.request(|q| q.dock = Some(visible));
    }

    pub(crate) fn set_color_scheme(&self, scheme: crate::ColorScheme) {
        self.request(|q| q.color_scheme = Some(scheme));
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn take_color_scheme(&self) -> Option<crate::ColorScheme> {
        self.requests.lock().unwrap().color_scheme.take()
    }

    /// Consumes a pre-queued `WindowRequest::Open(Some(token))` from `AppHandle::activate` so
    /// `Host::resume` can pass it into initial `create_window` (`with_activation_token`) without
    /// running a redundant post-map `Host::open` in `drain()`. Leaves `Open(None)`, `Show`,
    /// `Hide`, `Close`, and all other queued requests untouched.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn take_activation_token(&self) -> Option<String> {
        let mut requests = self.requests.lock().unwrap();
        if matches!(requests.window, Some(WindowRequest::Open(Some(_))))
            && let Some(WindowRequest::Open(Some(token))) = requests.window.take()
        {
            return Some(token);
        }
        None
    }

    pub(crate) fn is_visible(&self) -> bool {
        self.visible.load(Ordering::Acquire)
    }

    pub(crate) fn set_visible(&self, visible: bool) {
        self.visible.store(visible, Ordering::Release);
    }

    pub(crate) fn window_error(&self) -> Option<String> {
        self.window_error.lock().unwrap().clone()
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn set_gpu_loss_latch(
        &self,
        latch: Option<Arc<crate::render::loss_latch::GpuLossLatch>>,
    ) {
        *self.gpu_loss_latch.lock().unwrap_or_else(|e| e.into_inner()) = latch;
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[allow(dead_code, reason = "read back by the desktop warm path and the GPU-loss tests, neither on every platform")]
    pub(crate) fn gpu_loss_latch(&self) -> Option<Arc<crate::render::loss_latch::GpuLossLatch>> {
        self.gpu_loss_latch.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub(crate) fn set_window_error(&self, error: Option<String>) {
        *self.window_error.lock().unwrap() = error;
    }

    pub(crate) fn take_window(&self) -> WindowRequests {
        std::mem::take(&mut self.requests.lock().unwrap())
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn finish_drain_window(&self, rt: &mut crate::runtime::RuntimeCore, minimize: Option<NonZeroU64>) -> WindowRequests {
        let batch = self.take_window();
        if minimize > batch.last_cancel {
            rt.minimize_step(crate::window::MinimizeEvent::Asked);
        }
        batch
    }

    pub(crate) fn asks_window(&self) -> bool {
        self.requests.lock().unwrap().asks_window()
    }

    pub(crate) fn take_place(&self) -> Option<crate::windows::PlaceRequest> {
        self.requests.lock().unwrap().place.take()
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn push_overlay(&self, builder: crate::overlay::OverlayBuilder) -> bool {
        let rejected = {
            let mut overlays = crate::sync::lock_unpoisoned(&self.overlays);
            match &mut *overlays {
                OverlayQueue::Open(pending) => {
                    pending.push(builder);
                    None
                }
                OverlayQueue::Closed => Some(builder),
            }
        };
        if let Some(builder) = rejected {
            drop(builder);
            false
        } else {
            self.wake();
            true
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn has_overlays(&self) -> bool {
        let overlays = crate::sync::lock_unpoisoned(&self.overlays);
        match &*overlays {
            OverlayQueue::Open(pending) => !pending.is_empty(),
            OverlayQueue::Closed => false,
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn take_overlays(&self) -> Vec<crate::overlay::OverlayBuilder> {
        let mut overlays = crate::sync::lock_unpoisoned(&self.overlays);
        match &mut *overlays {
            OverlayQueue::Open(pending) => std::mem::take(pending),
            OverlayQueue::Closed => Vec::new(),
        }
    }

    #[cfg(target_arch = "wasm32")]
    pub(crate) fn take_web_overlays(&self) -> Vec<crate::platform::web_math::in_canvas::WebOverlayBuilder> { std::mem::take(&mut *crate::sync::lock_unpoisoned(&self.web_overlays)) }
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn close_overlays(&self) {
        let dropped = std::mem::replace(
            &mut *crate::sync::lock_unpoisoned(&self.overlays),
            OverlayQueue::Closed,
        );
        drop(dropped);
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn push_open_args(&self, launch: crate::LaunchArgs) {
        if self.is_closed() { return; }
        {
            let mut queue = crate::sync::lock_unpoisoned(&self.open_args);
            if self.is_closed() { return; }
            queue.push(launch);
        }
        self.wake();
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn take_open_args(&self) -> Vec<crate::LaunchArgs> {
        std::mem::take(&mut *self.open_args.lock().unwrap_or_else(std::sync::PoisonError::into_inner))
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn has_open_args(&self) -> bool {
        !self.open_args.lock().unwrap_or_else(std::sync::PoisonError::into_inner).is_empty()
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn push_spotlight_open(&self, id: String) {
        if self.is_closed() { return; }
        {
            let mut queue = crate::sync::lock_unpoisoned(&self.spotlight_opens);
            if self.is_closed() { return; }
            queue.push(id);
        }
        self.wake();
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn take_spotlight_opens(&self) -> Vec<String> {
        std::mem::take(&mut *self.spotlight_opens.lock().unwrap_or_else(std::sync::PoisonError::into_inner))
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn has_spotlight_opens(&self) -> bool {
        !self.spotlight_opens.lock().unwrap_or_else(std::sync::PoisonError::into_inner).is_empty()
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn push_service(&self, req: super::service::ServiceRequest) {
        if self.is_closed() { return; }
        {
            let mut queue = crate::sync::lock_unpoisoned(&self.services);
            if self.is_closed() { return; }
            queue.push(req);
        }
        self.wake();
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn take_services(&self) -> Vec<super::service::ServiceRequest> {
        std::mem::take(&mut *crate::sync::lock_unpoisoned(&self.services))
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn has_services(&self) -> bool {
        !crate::sync::lock_unpoisoned(&self.services).is_empty()
    }
}

enum SharedWindowQueue<S: 'static> {
    Open(Vec<(crate::SharedWindowSpec<S>, crate::WindowHandle)>),
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    Closed,
}

impl<S: 'static> Default for SharedWindowQueue<S> {
    fn default() -> Self {
        Self::Open(Vec::new())
    }
}

pub(crate) struct Shared<S: 'static> {
    pub(crate) core: Arc<SharedCore>,
    pub(crate) menus: crate::native_menu::Hub<S>,
    pub(crate) shortcuts: crate::shortcuts::Hub<S>,
    updates: Mutex<Vec<Update<S>>>,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    shared_windows: Mutex<SharedWindowQueue<S>>,
    #[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
    web_islands: Mutex<Vec<(WebIsland<S>, IslandHandle)>>,
}

impl<S: 'static> Default for Shared<S> {
    fn default() -> Self {
        Shared {
            core: Arc::default(),
            menus: crate::native_menu::Hub::default(),
            shortcuts: crate::shortcuts::Hub::default(),
            updates: Mutex::default(),
            shared_windows: Mutex::default(),
            web_islands: Mutex::default(),
        }
    }
}

impl<S: 'static> std::ops::Deref for Shared<S> {
    type Target = SharedCore;
    fn deref(&self) -> &SharedCore { &self.core }
}

impl<S: 'static> Shared<S> {
    #[cfg(test)]
    pub fn take(&self) -> Requests<S> {
        let updates = self.take_updates();
        let window_requests = self.core.take_window();
        Requests { window_requests, updates }
    }

    /// The queued updates alone; the other requests stay.
    pub(crate) fn take_updates(&self) -> Vec<Update<S>> {
        std::mem::take(&mut self.updates.lock().unwrap())
    }

    /// Runs the queued updates with `run`, then takes the other requests, so a window an update
    /// opens (or shows, focuses, places, quits) applies in this turn. Updates the updates queue
    /// wait for the next turn, which their wake brings.
    pub(crate) fn drain(&self, mut run: impl FnMut(Update<S>)) -> WindowRequests {
        for f in self.take_updates() { run(f); }
        self.core.take_window()
    }

    /// Drain a native window's updates and any queued `App::on_open_args` or
    /// `App::on_spotlight_open` payloads, running `after` (menu callbacks) after each update.
    #[cfg(not(target_arch = "wasm32"))]
    #[cfg_attr(not(any(test, target_os = "android", target_os = "ios")), allow(dead_code))]
    pub(crate) fn drain_window_with_args(
        &self,
        rt: &mut impl DrainRuntime<S>,
        on_open_args: Option<&crate::open_url::incoming::OnOpenArgs<S>>,
        on_spotlight_open: Option<&crate::spotlight::OnSpotlightOpen<S>>,
        after: impl FnMut(bool),
    ) -> WindowRequests
    where S: 'static {
        self.drain_window_with_services(rt, on_open_args, on_spotlight_open, None, after)
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn drain_window_with_services(
        &self,
        rt: &mut impl DrainRuntime<S>,
        on_open_args: Option<&crate::open_url::incoming::OnOpenArgs<S>>,
        on_spotlight_open: Option<&crate::spotlight::OnSpotlightOpen<S>>,
        on_services: Option<&mut super::service::ServiceHandlers<S>>,
        mut after: impl FnMut(bool),
    ) -> WindowRequests
    where S: 'static {
        // Only these updates’ minimizes, and only those that survive their pick callbacks, are
        // ordered here; a minimize a handler or nested callback latched is already in the machine.
        let mut minimize = None;
        for f in self.take_updates() {
            let (changed, ordered) = rt.update_if_ordered_drain(f);
            minimize = minimize.max(ordered);
            after(changed);
        }
        if let Some(hook) = on_open_args {
            for launch in self.core.take_open_args() {
                let (changed, ordered) = rt.update_if_ordered_drain(move |s, tx| { hook(s, launch, tx); true });
                minimize = minimize.max(ordered);
                after(changed);
            }
        }
        if let Some(hook) = on_spotlight_open {
            for id in self.core.take_spotlight_opens() {
                let (changed, ordered) = rt.update_if_ordered_drain(move |s, tx| { hook(s, id, tx); true });
                minimize = minimize.max(ordered);
                after(changed);
            }
        }
        if let Some(handlers) = on_services && !handlers.is_empty() {
            for req in self.core.take_services() {
                if handlers.has(&req.message) {
                    let (changed, ordered) = rt.update_if_ordered_drain(|s, tx| { handlers.dispatch(&req.message, s, &req.input, tx); true });
                    minimize = minimize.max(ordered);
                    after(changed);
                }
            }
        }
        self.core.finish_drain_window(rt.core_mut_drain(), minimize)
    }

    /// Drain a native window's updates, running `after` (menu callbacks) after each update.
    #[cfg(not(target_arch = "wasm32"))]
    #[cfg_attr(not(any(test, target_os = "android")), allow(dead_code))]
    pub(crate) fn drain_window(&self, rt: &mut impl DrainRuntime<S>, after: impl FnMut(bool)) -> WindowRequests
    where S: 'static {
        self.drain_window_with_args(rt, None, None, after)
    }

    /// Permanently closes this app's queues and waker once its host finishes or is rejected,
    /// dropping any queued or later updates, window requests, overlays, and shared-window opens.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn close_host(&self) {
        self.core.close_host();
        let dropped_updates = std::mem::take(&mut *crate::sync::lock_unpoisoned(&self.updates));
        let dropped_islands = std::mem::take(&mut *crate::sync::lock_unpoisoned(&self.web_islands));
        #[cfg(not(target_arch = "wasm32"))]
        self.close_shared_windows();
        drop((dropped_updates, dropped_islands));
    }

    /// Queues `f` for the next `take`, as `AppHandle::update_if` does, without waking the loop.
    pub(crate) fn queue_update(&self, f: Update<S>) {
        if self.core.is_closed() { return; }
        let mut updates = crate::sync::lock_unpoisoned(&self.updates);
        if self.core.is_closed() {
            drop(updates);
            drop(f);
            return;
        }
        updates.push(f);
    }

    /// Queues `f` and wakes the event loop.
    pub(crate) fn push_update(&self, f: Update<S>) {
        self.queue_update(f);
        self.core.wake();
    }

    /// Queues a dynamically mounted shared-state web island and wakes the event loop.
    pub(crate) fn push_web_island(&self, island: WebIsland<S>, handle: IslandHandle) {
        if self.core.is_closed() { return; }
        {
            let mut islands = crate::sync::lock_unpoisoned(&self.web_islands);
            if self.core.is_closed() {
                drop(islands);
                drop((island, handle));
                return;
            }
            islands.push((island, handle));
        }
        self.core.wake();
    }

    /// Drains queued shared-state web islands requested through `AppHandle::mount_web_island`.
    #[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
    pub(crate) fn take_web_islands(&self) -> Vec<(WebIsland<S>, IslandHandle)> {
        std::mem::take(
            &mut *self
                .web_islands
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
    }

    /// Whether any typed updates, `App::on_open_args`, or `App::on_spotlight_open` payloads wait
    /// to be drained.
    pub(crate) fn has_updates(&self) -> bool {
        !self.updates.lock().unwrap().is_empty()
            || self.core.has_open_args()
            || self.core.has_spotlight_opens()
            || self.core.has_services()
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn push_shared_window(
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
    pub(crate) fn has_shared_windows(&self) -> bool {
        let shared_windows = crate::sync::lock_unpoisoned(&self.shared_windows);
        match &*shared_windows {
            SharedWindowQueue::Open(pending) => !pending.is_empty(),
            SharedWindowQueue::Closed => false,
        }
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn take_shared_windows(&self) -> Vec<(crate::SharedWindowSpec<S>, crate::WindowHandle)> {
        let mut shared_windows = crate::sync::lock_unpoisoned(&self.shared_windows);
        match &mut *shared_windows {
            SharedWindowQueue::Open(pending) => std::mem::take(pending),
            SharedWindowQueue::Closed => Vec::new(),
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn close_shared_windows(&self) {
        let dropped = std::mem::replace(
            &mut *crate::sync::lock_unpoisoned(&self.shared_windows),
            SharedWindowQueue::Closed,
        );
        if let SharedWindowQueue::Open(pending) = dropped {
            for (spec, handle) in pending {
                handle.mark_closed(Some("parent window is closed".into()));
                drop(spec);
            }
        }
    }
}

impl<S: 'static> AppHandle<S> {
    /// Wake the event loop so `AppSpec::poll` runs, also while the window is hidden, and arm
    /// one-shot urgent frame admission on macOS so the next drawn frame may bypass display-link
    /// `Wait` once by advancing its target to now.
    ///
    /// Duplicate urgent wakes before that frame claims pacing coalesce into one admission. Normal
    /// display-link pacing resumes immediately after (even if drawable acquisition or presentation
    /// fails), leaving drawable backpressure and recovery behavior unchanged. On platforms without
    /// a display link this behaves like [`wake`](Self::wake).
    #[inline]
    pub fn wake_urgent(&self) { self.shared.core.wake_urgent(); }

    /// Like [`update`](Self::update), and arms one-shot urgent frame admission on macOS for the
    /// resulting frame (see [`wake_urgent`](Self::wake_urgent)).
    ///
    /// For conditional updates that may leave state unchanged, call
    /// [`Tx::request_urgent_frame`](crate::Tx::request_urgent_frame) inside
    /// [`update_if`](Self::update_if) when returning `true`.
    pub fn update_urgent(&self, f: impl FnOnce(&mut S, &mut Tx) + Send + 'static) {
        self.update_if(move |s, tx| {
            f(s, tx);
            tx.request_urgent_frame();
            true
        });
    }

    /// Adds a transparent overlay to the running app from any thread and returns its
    /// [`OverlayHandle`](crate::OverlayHandle) immediately.
    ///
    /// `build` runs on the UI thread in the next event-loop turn (or at startup if called before
    /// [`App::run`]) and returns the overlay's configuration and initial state. Requests queued on
    /// the returned handle before `build` runs (such as `show`, `update`, or `close`) apply as
    /// soon as the overlay connects. Inherits this app's fonts, font families, font smoothing
    /// (unless overridden on [`OverlaySpec`](crate::OverlaySpec)), emoji family,
    /// prewarmed effects, and GPU-loss policy. Headless runs host queued overlays on the next
    /// frame turn; web (`wasm32`) returns a disconnected handle.
    pub fn overlay<T: 'static>(
        &self,
        build: impl FnOnce() -> (crate::OverlaySpec<T>, T) + Send + 'static,
    ) -> crate::overlay::OverlayHandle<T> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let (builder, handle) = crate::overlay::make_pending_overlay(build);
            if self.shared.core.push_overlay(builder) {
                handle
            } else {
                crate::overlay::OverlayHandle::disconnected()
            }
        }
        #[cfg(target_arch = "wasm32")]
        {
            if self.shared.core.is_closed() { return crate::overlay::OverlayHandle::disconnected(); }
            let (builder, handle) = crate::platform::web_math::in_canvas::overlay::make_pending_web_overlay(build);
            crate::sync::lock_unpoisoned(&self.shared.core.web_overlays).push(builder);
            self.shared.core.wake();
            handle
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) trait DrainRuntime<S: 'static> {
    fn update_if_ordered_drain(&mut self, f: impl FnOnce(&mut S, &mut Tx) -> bool) -> (bool, Option<NonZeroU64>);
    fn core_mut_drain(&mut self) -> &mut crate::runtime::RuntimeCore;
}

#[cfg(not(target_arch = "wasm32"))]
impl<S: 'static> DrainRuntime<S> for crate::runtime::Runtime<S> {
    fn update_if_ordered_drain(&mut self, f: impl FnOnce(&mut S, &mut Tx) -> bool) -> (bool, Option<NonZeroU64>) {
        self.update_if_ordered(f)
    }
    fn core_mut_drain(&mut self) -> &mut crate::runtime::RuntimeCore {
        self.core_mut()
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl<S: 'static> DrainRuntime<S> for crate::runtime::HostRuntime<S> {
    fn update_if_ordered_drain(&mut self, f: impl FnOnce(&mut S, &mut Tx) -> bool) -> (bool, Option<NonZeroU64>) {
        self.update_if_ordered(f)
    }
    fn core_mut_drain(&mut self) -> &mut crate::runtime::RuntimeCore {
        self.core_mut()
    }
}

#[cfg(test)]
#[path = "drain_tests.rs"]
mod drain_tests;
