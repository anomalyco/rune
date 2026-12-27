//! Web (`wasm32`) window and event-loop configuration, canvas handle, and lifecycle hooks.

use std::any::Any;
use std::fmt;
use std::marker::PhantomData;
use std::rc::Rc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use crate::backend::PlatformSendSync;
use crate::event_loop::{ActiveEventLoop, ApplicationHandler, EventLoop, EventLoopBuilder, OsError};
use crate::window::{Window, WindowAttributes, WindowId};

/// Scheduling strategy used by the Web backend for `ControlFlow::Poll`.
#[derive(Debug, Default, Copy, Clone, PartialEq, Eq, Hash)]
pub enum PollStrategy {
    #[default]
    IdleCallback,
    Scheduler,
}

/// Scheduling strategy used by the Web backend for `ControlFlow::WaitUntil`.
#[derive(Debug, Default, Copy, Clone, PartialEq, Eq, Hash)]
pub enum WaitUntilStrategy {
    Worker,
    #[default]
    Scheduler,
}

/// Type-erased canvas handle carried by [`WebWindowAttributes`] and [`WindowExtWebSys::canvas`].
///
/// On `wasm32` (`M1-PR8`), wraps `web_sys::HtmlCanvasElement` directly without requiring `Send`
/// or `Sync`; on native targets remains `Send + Sync` so [`WindowAttributes`] stays thread-safe.
#[derive(Clone)]
pub struct WebCanvasHandle {
    inner: Arc<dyn PlatformCanvas>,
}

trait PlatformCanvas: PlatformSendSync + Any {
    fn as_any(&self) -> &dyn Any;
}

impl<T: PlatformSendSync + Any + 'static> PlatformCanvas for T {
    fn as_any(&self) -> &dyn Any {
        self
    }
}

impl WebCanvasHandle {
    /// Wraps a backend canvas handle (such as `web_sys::HtmlCanvasElement` on `wasm32`).
    #[inline]
    pub fn new<C: PlatformSendSync + Any + 'static>(canvas: C) -> Self {
        Self { inner: Arc::new(canvas) }
    }

    /// Downcasts the underlying canvas handle to its concrete type `C`.
    #[inline]
    pub fn downcast_ref<C: 'static>(&self) -> Option<&C> {
        (*self.inner).as_any().downcast_ref::<C>()
    }

    /// Borrows the underlying `web_sys::HtmlCanvasElement` on `wasm32`.
    #[cfg(all(target_arch = "wasm32", feature = "web"))]
    #[inline]
    pub fn as_html_canvas(&self) -> Option<&web_sys::HtmlCanvasElement> {
        self.downcast_ref::<web_sys::HtmlCanvasElement>()
    }

    /// Clones the underlying `web_sys::HtmlCanvasElement` on `wasm32`.
    #[cfg(all(target_arch = "wasm32", feature = "web"))]
    #[inline]
    pub fn to_html_canvas(&self) -> Option<web_sys::HtmlCanvasElement> {
        self.downcast_ref::<web_sys::HtmlCanvasElement>().cloned()
    }
}

#[cfg(all(target_arch = "wasm32", feature = "web"))]
impl From<web_sys::HtmlCanvasElement> for WebCanvasHandle {
    #[inline]
    fn from(canvas: web_sys::HtmlCanvasElement) -> Self {
        Self::new(canvas)
    }
}

impl fmt::Debug for WebCanvasHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WebCanvasHandle").finish_non_exhaustive()
    }
}

impl PartialEq for WebCanvasHandle {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
    }
}

impl Eq for WebCanvasHandle {}

/// Web-specific window creation options stored in [`WindowAttributes::web`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebWindowAttributes {
    /// Optional DOM canvas handle (e.g. `web_sys::HtmlCanvasElement` wrapped in [`WebCanvasHandle`]).
    pub canvas: Option<WebCanvasHandle>,
    /// Optional DOM element `id` of an existing `<canvas>` to look up if `canvas` is `None`.
    pub canvas_id: Option<String>,
    /// Whether default browser actions for keyboard/pointer events are prevented.
    pub prevent_default: bool,
    /// Whether the canvas receives `tabindex` so it can take keyboard focus.
    pub focusable: bool,
    /// Whether the backend appends a newly created canvas to `document.body`.
    pub append: bool,
}

impl Default for WebWindowAttributes {
    fn default() -> Self {
        Self {
            canvas: None,
            canvas_id: None,
            prevent_default: true,
            focusable: true,
            append: false,
        }
    }
}

/// Web-specific event-loop configuration stored in [`EventLoopBuilder::web`].
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct WebEventLoopConfig {
    pub poll_strategy: PollStrategy,
    pub wait_until_strategy: WaitUntilStrategy,
}

/// Web-specific builders on [`WindowAttributes`].
pub trait WindowAttributesExtWebSys {
    fn with_canvas(self, canvas: Option<WebCanvasHandle>) -> Self;
    #[cfg(all(target_arch = "wasm32", feature = "web"))]
    fn with_html_canvas(self, canvas: Option<web_sys::HtmlCanvasElement>) -> Self;
    fn with_canvas_id(self, canvas_id: Option<String>) -> Self;
    fn with_prevent_default(self, prevent_default: bool) -> Self;
    fn with_focusable(self, focusable: bool) -> Self;
    fn with_append(self, append: bool) -> Self;
}

impl WindowAttributesExtWebSys for WindowAttributes {
    fn with_canvas(mut self, canvas: Option<WebCanvasHandle>) -> Self {
        self.web.canvas = canvas;
        self
    }
    #[cfg(all(target_arch = "wasm32", feature = "web"))]
    fn with_html_canvas(mut self, canvas: Option<web_sys::HtmlCanvasElement>) -> Self {
        self.web.canvas = canvas.map(WebCanvasHandle::new);
        self
    }
    fn with_canvas_id(mut self, canvas_id: Option<String>) -> Self {
        self.web.canvas_id = canvas_id;
        self
    }
    fn with_prevent_default(mut self, prevent_default: bool) -> Self {
        self.web.prevent_default = prevent_default;
        self
    }
    fn with_focusable(mut self, focusable: bool) -> Self {
        self.web.focusable = focusable;
        self
    }
    fn with_append(mut self, append: bool) -> Self {
        self.web.append = append;
        self
    }
}

/// Web-specific methods on [`Window`].
pub trait WindowExtWebSys {
    /// Returns the DOM canvas handle backing this window, if running on the Web backend.
    fn canvas(&self) -> Option<WebCanvasHandle>;
    /// Returns the backing `web_sys::HtmlCanvasElement` on `wasm32`.
    #[cfg(all(target_arch = "wasm32", feature = "web"))]
    fn html_canvas(&self) -> Option<web_sys::HtmlCanvasElement>;
    /// Returns the DOM `id` of the backing canvas, if assigned.
    fn canvas_id(&self) -> Option<String>;
    /// Returns whether default browser event handling is prevented on this canvas.
    fn prevent_default(&self) -> bool;
    /// Sets whether default browser event handling is prevented on this canvas.
    fn set_prevent_default(&self, prevent_default: bool);
    /// Clears cached canvas dimensions to `0x0` and re-arms `ResizeObserver` so returning from a
    /// transient `0x0` or hidden layout to the prior size still emits `WindowEvent::Resized`.
    #[doc(hidden)]
    fn reset_cached_size(&self) {}
    /// Registers a predicate identifying companion DOM elements (such as hidden text inputs,
    /// accessibility mirrors, or popup menus) that belong to this canvas window so moving DOM
    /// focus between the canvas and an owned companion element keeps focus and modifiers active.
    #[cfg(all(target_arch = "wasm32", feature = "web"))]
    #[doc(hidden)]
    fn set_owned_focus_target(&self, predicate: Option<Box<dyn Fn(&web_sys::EventTarget) -> bool>>) {
        let _ = predicate;
    }
}

macro_rules! on_web {
    ($then:expr, else $fallback:expr) => {{
        #[cfg(all(target_arch = "wasm32", feature = "web"))]
        { $then }
        #[cfg(not(all(target_arch = "wasm32", feature = "web")))]
        { $fallback }
    }};
}

impl WindowExtWebSys for Window {
    fn canvas(&self) -> Option<WebCanvasHandle> { on_web!(self.inner.web_canvas(), else None) }
    #[cfg(all(target_arch = "wasm32", feature = "web"))]
    fn html_canvas(&self) -> Option<web_sys::HtmlCanvasElement> {
        self.inner.web_canvas().and_then(|handle| handle.to_html_canvas())
    }
    fn canvas_id(&self) -> Option<String> { on_web!(self.inner.web_canvas_id(), else None) }
    fn prevent_default(&self) -> bool { on_web!(self.inner.web_prevent_default(), else true) }
    fn set_prevent_default(&self, prevent_default: bool) {
        on_web!(self.inner.web_set_prevent_default(prevent_default), else { let _ = prevent_default; })
    }
    fn reset_cached_size(&self) {
        on_web!(self.inner.web_reset_cached_size(), else {})
    }
    #[cfg(all(target_arch = "wasm32", feature = "web"))]
    fn set_owned_focus_target(&self, predicate: Option<Box<dyn Fn(&web_sys::EventTarget) -> bool>>) {
        self.inner.web_set_owned_focus_target(predicate);
    }
}

/// Web-specific lifecycle and scheduling controls on [`EventLoop`].
pub trait EventLoopExtWebSys {
    type UserEvent: 'static;

    /// Spawns `app` asynchronously onto the browser event loop without throwing a JS exception.
    fn spawn_app<A: ApplicationHandler<Self::UserEvent> + 'static>(self, app: A);

    fn set_poll_strategy(&self, strategy: PollStrategy);
    fn poll_strategy(&self) -> PollStrategy;
    fn set_wait_until_strategy(&self, strategy: WaitUntilStrategy);
    fn wait_until_strategy(&self) -> WaitUntilStrategy;
}

impl<T: Send + 'static> EventLoopExtWebSys for EventLoop<T> {
    type UserEvent = T;

    fn spawn_app<A: ApplicationHandler<Self::UserEvent> + 'static>(self, app: A) {
        self.spawn_app_boxed(Box::new(app));
    }
    fn set_poll_strategy(&self, strategy: PollStrategy) {
        on_web!(self.inner.set_web_poll_strategy(strategy), else { let _ = strategy; })
    }
    fn poll_strategy(&self) -> PollStrategy {
        on_web!(self.inner.web_poll_strategy(), else PollStrategy::IdleCallback)
    }
    fn set_wait_until_strategy(&self, strategy: WaitUntilStrategy) {
        on_web!(self.inner.set_web_wait_until_strategy(strategy), else { let _ = strategy; })
    }
    fn wait_until_strategy(&self) -> WaitUntilStrategy {
        on_web!(self.inner.web_wait_until_strategy(), else WaitUntilStrategy::Scheduler)
    }
}

/// Web-specific scheduling controls on [`ActiveEventLoop`].
pub trait ActiveEventLoopExtWebSys {
    fn set_poll_strategy(&self, strategy: PollStrategy);
    fn poll_strategy(&self) -> PollStrategy;
    fn set_wait_until_strategy(&self, strategy: WaitUntilStrategy);
    fn wait_until_strategy(&self) -> WaitUntilStrategy;
}

impl ActiveEventLoopExtWebSys for ActiveEventLoop {
    fn set_poll_strategy(&self, strategy: PollStrategy) {
        on_web!(self.inner.set_web_poll_strategy(strategy), else { let _ = strategy; })
    }
    fn poll_strategy(&self) -> PollStrategy {
        on_web!(self.inner.web_poll_strategy(), else PollStrategy::IdleCallback)
    }
    fn set_wait_until_strategy(&self, strategy: WaitUntilStrategy) {
        on_web!(self.inner.set_web_wait_until_strategy(strategy), else { let _ = strategy; })
    }
    fn wait_until_strategy(&self) -> WaitUntilStrategy {
        on_web!(self.inner.web_wait_until_strategy(), else WaitUntilStrategy::Scheduler)
    }
}

/// Web-specific builders on [`EventLoopBuilder`].
pub trait EventLoopBuilderExtWebSys {
    fn with_poll_strategy(&mut self, strategy: PollStrategy) -> &mut Self;
    fn with_wait_until_strategy(&mut self, strategy: WaitUntilStrategy) -> &mut Self;
}

impl<T: Send + 'static> EventLoopBuilderExtWebSys for EventLoopBuilder<T> {
    fn with_poll_strategy(&mut self, strategy: PollStrategy) -> &mut Self {
        self.web.poll_strategy = strategy;
        self
    }
    fn with_wait_until_strategy(&mut self, strategy: WaitUntilStrategy) -> &mut Self {
        self.web.wait_until_strategy = strategy;
        self
    }
}

static NEXT_WEB_WINDOW_ID: AtomicU64 = AtomicU64::new(1);
static NEXT_WEB_RAW_HANDLE_ID: AtomicU32 = AtomicU32::new(1);

/// Allocates a process-globally unique, non-zero [`WindowId`] for Web windows across loops.
#[cfg_attr(not(any(test, all(target_arch = "wasm32", feature = "web"))), allow(dead_code))]
pub(crate) fn next_web_window_id() -> WindowId {
    loop {
        let id = NEXT_WEB_WINDOW_ID.fetch_add(1, Ordering::Relaxed);
        if id != 0 {
            return WindowId(id);
        }
    }
}

/// Allocates a process-globally unique, non-zero `u32` handle ID for `WebWindowHandle`,
/// failing cleanly instead of overflowing or colliding on exhaustion.
#[cfg_attr(not(any(test, all(target_arch = "wasm32", feature = "web"))), allow(dead_code))]
pub(crate) fn next_web_raw_handle_id() -> Result<u32, OsError> {
    next_checked_u32_id(&NEXT_WEB_RAW_HANDLE_ID)
}

#[cfg_attr(not(any(test, all(target_arch = "wasm32", feature = "web"))), allow(dead_code))]
pub(crate) fn next_checked_u32_id(counter: &AtomicU32) -> Result<u32, OsError> {
    let mut cur = counter.load(Ordering::Relaxed);
    loop {
        if cur == 0 {
            return Err(OsError::new("exhausted WebWindowHandle u32 identifiers"));
        }
        let next = cur.checked_add(1).unwrap_or(0);
        match counter.compare_exchange_weak(cur, next, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => return Ok(cur),
            Err(observed) => cur = observed,
        }
    }
}

static WEB_LISTENER_DETACHER: Mutex<Option<fn()>> = Mutex::new(None);

/// Registers the Web backend's listener/observer/timer teardown callback invoked by
/// [`detach_all_web_listeners`].
pub fn register_web_listener_detacher(hook: fn()) {
    *WEB_LISTENER_DETACHER.lock().unwrap_or_else(|e| e.into_inner()) = Some(hook);
}

/// Idempotently detaches all Web DOM listeners, observers, timers, and `requestAnimationFrame`
/// callbacks registered by the Web windowing backend (no-op off Web).
pub fn detach_all_web_listeners() {
    #[cfg(all(target_arch = "wasm32", feature = "web"))]
    crate::web::detach_all_web_listeners();
    let hook = *WEB_LISTENER_DETACHER.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(f) = hook {
        f();
    }
}

/// Unwind-safe, `!Send` RAII guard marking an active external host/DOM callback turn (such as a
/// bridge input or history listener) so `rune-window`'s Web backend defers synchronous event-loop
/// wakes into a microtask after the outermost guard exits (no-op off Web).
///
/// Bind this guard **before** borrowing shared app state (`RefCell::try_borrow_mut`) so Rust's
/// reverse drop order always releases the borrow before deferred microtask wake hooks run.
#[derive(Debug)]
#[must_use = "keep WebExternalTurnGuard bound until the external callback finishes"]
pub struct WebExternalTurnGuard {
    #[cfg(all(target_arch = "wasm32", feature = "web"))]
    _inner: crate::web::turn_queue::ExternalTurnGuard,
    #[cfg(all(test, not(all(target_arch = "wasm32", feature = "web"))))]
    _inner: web_turn_queue::ExternalTurnGuard,
    _not_send: PhantomData<Rc<()>>,
}

/// Enters a Web external-turn scope, returning a [`WebExternalTurnGuard`] that defers
/// synchronous event-loop wakes until the outermost guard drops (no-op off Web).
#[inline]
pub fn enter_web_external_turn() -> WebExternalTurnGuard {
    WebExternalTurnGuard {
        #[cfg(all(target_arch = "wasm32", feature = "web"))]
        _inner: crate::web::turn_queue::enter_external_turn(),
        #[cfg(all(test, not(all(target_arch = "wasm32", feature = "web"))))]
        _inner: web_turn_queue::enter_external_turn(),
        _not_send: PhantomData,
    }
}

#[cfg(all(test, not(all(target_arch = "wasm32", feature = "web"))))]
#[path = "../web/turn_queue.rs"]
mod web_turn_queue;

#[cfg(all(test, not(all(target_arch = "wasm32", feature = "web"))))]
#[path = "../web/turn_queue_tests.rs"]
mod web_turn_queue_tests;