use super::*;
use std::num::NonZeroU64;
use std::sync::{Mutex, Weak};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

#[doc(hidden)] pub mod shared;
#[doc(hidden)] pub use shared::Shared;

#[doc(hidden)] pub use rune_core::rest_hooks::window_request_order;

#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum WindowRequest {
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
#[doc(hidden)] pub enum Activation {
    /// Focus and activate an already-visible window, restoring it if minimized.
    Focus,
    /// Minimize the window, after a show in the same turn.
    Minimize,
}

/// One-shot callback wrapper for [`AppHandle::request_quit_then`] that reports `false` if dropped
/// unresolved (for example when a host closes or another request supersedes it). Always drop
/// outside any queue mutex.
#[doc(hidden)] pub struct QuitDecisionCallback(Option<Box<dyn FnOnce(bool) + Send>>);

impl QuitDecisionCallback {
    #[doc(hidden)] pub fn new(f: Box<dyn FnOnce(bool) + Send>) -> Self {
        Self(Some(f))
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn into_inner(mut self) -> Option<Box<dyn FnOnce(bool) + Send>> {
        self.0.take()
    }

    #[cfg_attr(not(any(target_arch = "wasm32", feature = "tooling", all(debug_assertions, feature = "devtools"), test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub fn resolve(mut self, allow: bool) {
        if let Some(f) = self.0.take() {
            f(allow);
        }
    }
}

impl Drop for QuitDecisionCallback {
    fn drop(&mut self) {
        if let Some(f) = self.0.take() {
            f(false);
        }
    }
}

/// Consent-gated quit, relaunch, update handoff, or cancellation queued through [`AppHandle`].
#[doc(hidden)] pub enum HandleQuitConsent {
    Request { after: crate::quit::After, reason: crate::QuitReason },
    Handoff { reason: crate::QuitReason, on_decision: QuitDecisionCallback },
    Cancel,
}

fn replace_handle_quit_consent(
    slot: &mut Option<HandleQuitConsent>,
    next: HandleQuitConsent,
) -> Option<HandleQuitConsent> {
    match (slot.as_mut(), next) {
        (
            Some(HandleQuitConsent::Request { after: a1, reason: r1 }),
            HandleQuitConsent::Request { after: a2, reason: r2 },
        ) => {
            *a1 = (*a1).max(a2);
            *r1 = r1.merge(r2);
            None
        }
        (
            Some(HandleQuitConsent::Handoff { reason: r1, .. }),
            HandleQuitConsent::Request { reason: r2, .. },
        ) => {
            *r1 = r1.merge(r2);
            None
        }
        (_, next) => slot.replace(next),
    }
}

/// The non-generic part of [`Requests<S>`], drained by the window host.
#[derive(Default)]
#[doc(hidden)] pub struct WindowRequests {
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
    /// Consent-gated quit, relaunch, update handoff, or cancel queued via `AppHandle`.
    pub quit_consent: Option<HandleQuitConsent>,
    /// `AppHandle::wake` asked for `poll`.
    pub woken: bool,
    /// `AppHandle::wake_urgent` asked for one-shot urgent frame admission on macOS.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub urgent: bool,
}

impl WindowRequests {
    /// Asks something of the window itself: show, hide or close it, focus or minimize it, or
    /// move it. A request added here reaches both `only_updates` and `Shared::window_pending`.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))] fn asks_window(&self) -> bool {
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
    #[doc(hidden)] pub fn only_updates(&self) -> bool {
        !self.woken && !self.urgent && !self.asks_window()
    }

    /// An inbox wake with no native window work that must run through an ordinary frame.
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub fn poll_only(&self) -> bool {
        !self.urgent && !self.asks_window() && self.dock.is_none()
            && self.color_scheme.is_none() && self.quit.is_none() && self.quit_consent.is_none()
    }
}

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub struct Requests<S> {
    #[doc(hidden)] pub window_requests: WindowRequests,
    pub updates: Vec<Update<S>>,
}

#[cfg(any(test, feature = "test-hooks"))]
impl<S> Default for Requests<S> {
    fn default() -> Self {
        Requests {
            window_requests: WindowRequests::default(),
            updates: Vec::new(),
        }
    }
}

#[cfg(any(test, feature = "test-hooks"))]
impl<S> std::ops::Deref for Requests<S> {
    type Target = WindowRequests;
    fn deref(&self) -> &WindowRequests { &self.window_requests }
}

/// Deferred overlay builders queued by `AppHandle::overlay`, closed once the owning host ends.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub enum OverlayQueue {
    Open(Vec<crate::overlay::OverlayBuilder>),
    Closed,
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
impl Default for OverlayQueue {
    fn default() -> Self {
        Self::Open(Vec::new())
    }
}

#[doc(hidden)] pub struct SharedCoreId(u64);

impl Default for SharedCoreId {
    fn default() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self(NEXT.fetch_add(1, Ordering::Relaxed))
    }
}

#[cfg(target_arch = "wasm32")]
impl Drop for SharedCoreId {
    fn drop(&mut self) {
        crate::app::web_island::release_direct_canvases_for_owner(self.0);
    }
}

/// Non-generic shared state backing [`AppHandle<S>`] and the window host.
#[derive(Default)]
#[doc(hidden)] pub struct SharedCore {
    id: SharedCoreId,
    #[doc(hidden)] pub requests: Mutex<WindowRequests>,
    #[doc(hidden)] pub wake: Mutex<Option<crate::runtime::Waker>>,
    /// Published by the window host for `AppHandle::is_visible` / `window_error`.
    #[doc(hidden)] pub visible: AtomicBool,
    /// Weak link to the hosted native window state for `AppHandle::is_minimized`.
    native_window: Mutex<Option<Weak<crate::window::handle::NativeWindow>>>,
    /// `AppHandle::quit` was called, or the web app is ending.
    #[doc(hidden)] pub quitting: AtomicBool,
    /// The owning host permanently finished or was rejected before starting; further work drops.
    closed: AtomicBool,
    /// `AppHandle::release_surface_buffers` asked the web host to reclaim idle WebGPU swap buffers
    /// without setting `WindowRequests::woken` (so `AppSpec::poll` is never falsely woken).
    #[cfg_attr(not(any(target_arch = "wasm32", test, feature = "test-hooks")), allow(dead_code))]
    release_surface_buffers: AtomicBool,
    #[doc(hidden)] pub window_error: Mutex<Option<String>>,
    gpu_adapter_info: Mutex<Option<Arc<rune_gpu::AdapterInfo>>>,
    /// Shared terminal GPU-loss latch synced from `App::gpu_loss_policy` so any `AppHandle`
    /// cloned before or after `.gpu_loss_policy(...)` sees the app's latch.
    #[cfg(not(target_arch = "wasm32"))]
    gpu_loss_latch: Mutex<Option<Arc<crate::render::loss_latch::GpuLossLatch>>>,
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    overlays: Mutex<OverlayQueue>,
    #[cfg(target_arch = "wasm32")]
    web_overlays: Mutex<Vec<crate::platform::target_hooks::WebOverlayBuilder>>,
    /// Secondary-instance launch payloads queued for `App::on_open_args`.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    open_args: Mutex<Vec<super::shell_hooks::LaunchArgs>>,
    /// CoreSpotlight item identifiers queued for `App::on_spotlight_open`.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    spotlight_opens: Mutex<Vec<String>>,
    /// macOS `NSServices` invocations queued for `App::on_service`.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    services: Mutex<Vec<super::service::ServiceRequest>>,
    /// Incoming shared content queued for `App::on_share`.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    shares: Mutex<Vec<super::shell_hooks::SharedContent>>,
    /// Type-erased purge callback installed by `Shared<S>` so `SharedCore::close_host()`
    /// immediately drops queued per-island updates even on web hosts holding only `Arc<SharedCore>`.
    #[cfg(any(target_arch = "wasm32", test, feature = "test-hooks"))]
    on_close_island_updates: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl SharedCore {
    #[cfg_attr(not(any(target_arch = "wasm32", test, feature = "test-hooks")), allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn id(&self) -> u64 {
        self.id.0
    }

    #[inline]
    #[doc(hidden)] pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    /// Whether this app is currently connected to a live host and has not closed.
    #[inline]
    #[doc(hidden)] pub fn is_running(&self) -> bool {
        !self.is_closed() && crate::sync::lock_unpoisoned(&self.wake).is_some()
    }

    #[cfg(any(target_arch = "wasm32", test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn set_island_updates_purge(&self, purge: Box<dyn FnOnce() + Send>) {
        if self.is_closed() {
            purge();
            return;
        }
        let mut slot = crate::sync::lock_unpoisoned(&self.on_close_island_updates);
        if self.is_closed() {
            drop(slot);
            purge();
            return;
        }
        if slot.is_none() {
            *slot = Some(purge);
        }
    }

    /// Closes this core's queues and waker once its host finishes, dropping pending and later
    /// requests without clearing `window_error`.
    #[doc(hidden)] pub fn close_host(&self) {
        self.closed.store(true, Ordering::Release);
        self.visible.store(false, Ordering::Release);
        self.release_surface_buffers.store(false, Ordering::Release);
        let dropped_native = crate::sync::lock_unpoisoned(&self.native_window).take();
        let dropped_adapter = crate::sync::lock_unpoisoned(&self.gpu_adapter_info).take();
        let dropped_wake = crate::sync::lock_unpoisoned(&self.wake).take();
        let dropped_requests = std::mem::take(&mut *crate::sync::lock_unpoisoned(&self.requests));
        let dropped_args = std::mem::take(&mut *crate::sync::lock_unpoisoned(&self.open_args));
        let dropped_spotlight = std::mem::take(&mut *crate::sync::lock_unpoisoned(&self.spotlight_opens));
        let dropped_services = std::mem::take(&mut *crate::sync::lock_unpoisoned(&self.services));
        let dropped_shares = std::mem::take(&mut *crate::sync::lock_unpoisoned(&self.shares));
        #[cfg(any(target_arch = "wasm32", test, feature = "test-hooks"))]
        let purge_island_updates =
            crate::sync::lock_unpoisoned(&self.on_close_island_updates).take();
        #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
        self.close_overlays();
        #[cfg(target_arch = "wasm32")]
        drop(std::mem::take(&mut *crate::sync::lock_unpoisoned(&self.web_overlays)));
        drop((dropped_native, dropped_adapter, dropped_wake, dropped_requests, dropped_args, dropped_spotlight, dropped_services, dropped_shares));
        #[cfg(any(target_arch = "wasm32", test, feature = "test-hooks"))]
        if let Some(purge) = purge_island_updates {
            purge();
        }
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

    #[doc(hidden)] pub fn wake_app(&self) {
        self.request(|q| q.woken = true);
    }

    #[doc(hidden)] pub fn wake_urgent(&self) {
        self.request(|q| { q.woken = true; q.urgent = true; });
    }

    #[cfg_attr(not(any(target_arch = "wasm32", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub fn request_release_surface_buffers(&self) {
        if self.is_closed() { return; }
        self.release_surface_buffers.store(true, Ordering::Release);
        if self.is_closed() {
            self.release_surface_buffers.store(false, Ordering::Release);
            return;
        }
        self.wake();
    }

    #[cfg_attr(not(any(target_arch = "wasm32", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub fn take_release_surface_buffers(&self) -> bool {
        self.release_surface_buffers.swap(false, Ordering::AcqRel)
    }

    #[doc(hidden)] pub fn open(&self) {
        self.request(|q| { q.window = Some(WindowRequest::Open(None)); q.cancel_minimize(); });
    }

    #[doc(hidden)] pub fn show(&self) {
        self.request(|q| q.window = Some(WindowRequest::Show));
    }

    #[doc(hidden)] pub fn hide(&self) {
        self.request(|q| { q.window = Some(WindowRequest::Hide); q.cancel_minimize(); });
    }

    #[doc(hidden)] pub fn focus(&self) {
        self.request(|q| { q.cancel_minimize(); q.activation = Some(Activation::Focus); });
    }

    #[doc(hidden)] pub fn set_position(&self, position: (i32, i32)) {
        self.request(|q| { q.position = Some(position); q.logical_position = None; q.place = None; });
    }

    #[doc(hidden)] pub fn set_logical_position(&self, position: (f64, f64)) {
        self.request(|q| { q.logical_position = Some(position); q.position = None; q.place = None; });
    }

    #[doc(hidden)] pub fn place(&self, display: crate::DisplayTarget, placement: crate::OverlayPlacement) {
        let place = crate::windows::PlaceRequest::new(display, placement);
        self.request(|q| { q.place = Some(place); q.position = None; q.logical_position = None; });
    }

    #[doc(hidden)] pub fn activate(&self, token: String) {
        self.request(|q| { q.window = Some(WindowRequest::Open(Some(token).filter(|t| !t.is_empty()))); q.cancel_minimize(); });
    }

    #[doc(hidden)] pub fn close(&self) {
        self.request(|q| { q.window = Some(WindowRequest::Close); q.cancel_minimize(); });
    }

    #[doc(hidden)] pub fn minimize(&self) {
        self.request(|q| { q.activation = Some(Activation::Minimize); });
    }

    #[doc(hidden)] pub fn quit(&self) {
        if self.is_closed() { return; }
        self.quitting.store(true, Ordering::Release);
        self.request(|q| q.quit = q.quit.max(Some(crate::quit::After::Exit)));
    }

    #[doc(hidden)] pub fn relaunch(&self) {
        if self.is_closed() { return; }
        self.quitting.store(true, Ordering::Release);
        self.request(|q| q.quit = Some(crate::quit::After::Relaunch));
    }

    fn push_quit_consent(&self, next: HandleQuitConsent) {
        if self.is_closed() {
            drop(next);
            return;
        }
        let superseded = {
            let mut q = self.requests.lock().unwrap();
            if self.is_closed() {
                Some(next)
            } else {
                replace_handle_quit_consent(&mut q.quit_consent, next)
            }
        };
        drop(superseded);
        if !self.is_closed() {
            self.wake();
        }
    }

    #[doc(hidden)] pub fn request_quit(&self) {
        self.push_quit_consent(HandleQuitConsent::Request {
            after: crate::quit::After::Exit,
            reason: crate::QuitReason::User,
        });
    }

    #[doc(hidden)] pub fn request_relaunch(&self) {
        self.push_quit_consent(HandleQuitConsent::Request {
            after: crate::quit::After::Relaunch,
            reason: crate::QuitReason::User,
        });
    }

    #[doc(hidden)] pub fn request_quit_then(
        &self,
        reason: crate::QuitReason,
        on_decision: Box<dyn FnOnce(bool) + Send>,
    ) {
        self.push_quit_consent(HandleQuitConsent::Handoff {
            reason,
            on_decision: QuitDecisionCallback::new(on_decision),
        });
    }

    #[doc(hidden)] pub fn cancel_quit(&self) {
        self.push_quit_consent(HandleQuitConsent::Cancel);
    }

    #[doc(hidden)] pub fn set_dock_icon(&self, visible: bool) {
        self.request(|q| q.dock = Some(visible));
    }

    #[doc(hidden)] pub fn set_color_scheme(&self, scheme: crate::ColorScheme) {
        self.request(|q| q.color_scheme = Some(scheme));
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn take_color_scheme(&self) -> Option<crate::ColorScheme> {
        self.requests.lock().unwrap().color_scheme.take()
    }

    /// Consumes a pre-queued `WindowRequest::Open(Some(token))` from `AppHandle::activate` so
    /// `Host::resume` can pass it into initial `create_window` (`with_activation_token`) without
    /// running a redundant post-map `Host::open` in `drain()`. Leaves `Open(None)`, `Show`,
    /// `Hide`, `Close`, and all other queued requests untouched.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn take_activation_token(&self) -> Option<String> {
        let mut requests = self.requests.lock().unwrap();
        if matches!(requests.window, Some(WindowRequest::Open(Some(_))))
            && let Some(WindowRequest::Open(Some(token))) = requests.window.take()
        {
            return Some(token);
        }
        None
    }

    #[doc(hidden)] pub fn is_visible(&self) -> bool {
        self.visible.load(Ordering::Acquire)
    }

    #[doc(hidden)] pub fn set_visible(&self, visible: bool) {
        self.visible.store(visible, Ordering::Release);
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn set_native_window(&self, native: Option<Weak<crate::window::handle::NativeWindow>>) {
        *crate::sync::lock_unpoisoned(&self.native_window) = native;
    }

    #[doc(hidden)] pub fn is_minimized(&self) -> Option<bool> {
        if self.is_closed() {
            return None;
        }
        let native = crate::sync::lock_unpoisoned(&self.native_window)
            .as_ref()
            .and_then(Weak::upgrade)?;
        native.query_minimized()
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn native_window_mutex(
        &self,
    ) -> &Mutex<Option<Weak<crate::window::handle::NativeWindow>>> {
        &self.native_window
    }

    #[doc(hidden)] pub fn window_error(&self) -> Option<String> {
        self.window_error.lock().unwrap().clone()
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub fn set_gpu_loss_latch(
        &self,
        latch: Option<Arc<crate::render::loss_latch::GpuLossLatch>>,
    ) {
        *self.gpu_loss_latch.lock().unwrap_or_else(|e| e.into_inner()) = latch;
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[allow(dead_code, reason = "read back by the desktop warm path and the GPU-loss tests, neither on every platform")]
    #[doc(hidden)] pub fn gpu_loss_latch(&self) -> Option<Arc<crate::render::loss_latch::GpuLossLatch>> {
        self.gpu_loss_latch.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    #[doc(hidden)] pub fn set_window_error(&self, error: Option<String>) {
        *self.window_error.lock().unwrap() = error;
    }

    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    #[doc(hidden)] pub fn try_set_window_error(&self, error: Option<String>) {
        if let Ok(mut slot) = self.window_error.try_lock() {
            *slot = error;
        }
    }

    #[doc(hidden)] pub fn take_window(&self) -> WindowRequests {
        std::mem::take(&mut self.requests.lock().unwrap())
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub fn finish_drain_window(&self, rt: &mut crate::runtime::RuntimeCore, minimize: Option<NonZeroU64>) -> WindowRequests {
        let batch = self.take_window();
        if minimize > batch.last_cancel {
            rt.minimize_step(crate::window::MinimizeEvent::Asked);
        }
        batch
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))] #[doc(hidden)] pub fn asks_window(&self) -> bool {
        self.requests.lock().unwrap().asks_window()
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn has_quit_or_consent(&self) -> bool {
        let q = self.requests.lock().unwrap();
        q.quit.is_some() || q.quit_consent.is_some()
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))] #[doc(hidden)] pub fn take_place(&self) -> Option<crate::windows::PlaceRequest> {
        self.requests.lock().unwrap().place.take()
    }

    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[inline(never)]
    #[doc(hidden)] pub fn push_overlay(&self, builder: crate::overlay::OverlayBuilder) -> bool {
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

    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[doc(hidden)] pub fn has_overlays(&self) -> bool {
        let overlays = crate::sync::lock_unpoisoned(&self.overlays);
        match &*overlays {
            OverlayQueue::Open(pending) => !pending.is_empty(),
            OverlayQueue::Closed => false,
        }
    }

    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[doc(hidden)] pub fn take_overlays(&self) -> Vec<crate::overlay::OverlayBuilder> {
        let mut overlays = crate::sync::lock_unpoisoned(&self.overlays);
        match &mut *overlays {
            OverlayQueue::Open(pending) => std::mem::take(pending),
            OverlayQueue::Closed => Vec::new(),
        }
    }

    #[cfg(target_arch = "wasm32")]
    #[inline(never)]
    #[doc(hidden)] pub fn push_web_overlay(&self, builder: crate::platform::target_hooks::WebOverlayBuilder) {
        crate::sync::lock_unpoisoned(&self.web_overlays).push(builder);
        self.wake();
    }
    #[cfg(target_arch = "wasm32")]
    #[doc(hidden)] pub fn take_web_overlays(&self) -> Vec<crate::platform::target_hooks::WebOverlayBuilder> { std::mem::take(&mut *crate::sync::lock_unpoisoned(&self.web_overlays)) }
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[doc(hidden)] pub fn close_overlays(&self) {
        let dropped = std::mem::replace(
            &mut *crate::sync::lock_unpoisoned(&self.overlays),
            OverlayQueue::Closed,
        );
        drop(dropped);
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn push_open_args(&self, launch: super::shell_hooks::LaunchArgs) {
        if self.is_closed() { return; }
        {
            let mut queue = crate::sync::lock_unpoisoned(&self.open_args);
            if self.is_closed() { return; }
            queue.push(launch);
        }
        self.wake();
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn take_open_args(&self) -> Vec<super::shell_hooks::LaunchArgs> {
        std::mem::take(&mut *self.open_args.lock().unwrap_or_else(std::sync::PoisonError::into_inner))
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn has_open_args(&self) -> bool {
        !self.open_args.lock().unwrap_or_else(std::sync::PoisonError::into_inner).is_empty()
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn push_spotlight_open(&self, id: String) {
        if self.is_closed() { return; }
        {
            let mut queue = crate::sync::lock_unpoisoned(&self.spotlight_opens);
            if self.is_closed() { return; }
            queue.push(id);
        }
        self.wake();
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn take_spotlight_opens(&self) -> Vec<String> {
        std::mem::take(&mut *self.spotlight_opens.lock().unwrap_or_else(std::sync::PoisonError::into_inner))
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn has_spotlight_opens(&self) -> bool {
        !self.spotlight_opens.lock().unwrap_or_else(std::sync::PoisonError::into_inner).is_empty()
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn push_service(&self, req: super::service::ServiceRequest) {
        if self.is_closed() { return; }
        {
            let mut queue = crate::sync::lock_unpoisoned(&self.services);
            if self.is_closed() { return; }
            queue.push(req);
        }
        self.wake();
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn take_services(&self) -> Vec<super::service::ServiceRequest> {
        std::mem::take(&mut *crate::sync::lock_unpoisoned(&self.services))
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn has_services(&self) -> bool {
        !crate::sync::lock_unpoisoned(&self.services).is_empty()
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn push_share(&self, content: super::shell_hooks::SharedContent) {
        if self.is_closed() { return; }
        {
            let mut queue = crate::sync::lock_unpoisoned(&self.shares);
            if self.is_closed() { return; }
            queue.push(content);
        }
        self.wake();
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn take_shares(&self) -> Vec<super::shell_hooks::SharedContent> {
        std::mem::take(&mut *crate::sync::lock_unpoisoned(&self.shares))
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn has_shares(&self) -> bool {
        !crate::sync::lock_unpoisoned(&self.shares).is_empty()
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
    #[inline]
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
    #[inline]
    pub fn overlay<T: 'static>(
        &self,
        build: impl FnOnce() -> (crate::OverlaySpec<T>, T) + Send + 'static,
    ) -> crate::overlay::OverlayHandle<T> {
        #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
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
            let (builder, handle) = crate::platform::target_hooks::make_pending_web_overlay(build);
            self.shared.core.push_web_overlay(builder);
            handle
        }
        #[cfg(any(target_os = "ios", target_os = "android"))]
        {
            let _ = build;
            crate::overlay::OverlayHandle::disconnected()
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub trait DrainRuntime<S: 'static> {
    fn update_if_ordered_drain(&mut self, f: impl FnOnce(&mut S, &mut Tx) -> bool) -> (bool, Option<NonZeroU64>);
    fn core_mut_drain(&mut self) -> &mut crate::runtime::RuntimeCore;
}

#[cfg(not(target_arch = "wasm32"))]
impl<S: 'static> DrainRuntime<S> for crate::runtime::Runtime<S> {
    #[inline]
    fn update_if_ordered_drain(&mut self, f: impl FnOnce(&mut S, &mut Tx) -> bool) -> (bool, Option<NonZeroU64>) {
        self.update_if_ordered(f)
    }
    #[inline]
    fn core_mut_drain(&mut self) -> &mut crate::runtime::RuntimeCore {
        self.core_mut()
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl<S: 'static> DrainRuntime<S> for crate::app::shared_runtime::HostRuntime<S> {
    #[inline]
    fn update_if_ordered_drain(&mut self, f: impl FnOnce(&mut S, &mut Tx) -> bool) -> (bool, Option<NonZeroU64>) {
        self.update_if_ordered(f)
    }
    #[inline]
    fn core_mut_drain(&mut self) -> &mut crate::runtime::RuntimeCore {
        self.core_mut()
    }
}
