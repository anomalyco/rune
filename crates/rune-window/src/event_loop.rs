//! Event-loop control flow, errors, application handler trait, proxy, and builder configuration.

use std::error::Error;
use std::fmt;
use std::marker::PhantomData;
use std::time::Duration;

use raw_window_handle::{DisplayHandle, HandleError, HasDisplayHandle};
use rune_core::time::Instant;

use crate::backend::{
    ActiveLoopBackend, ActiveLoopInner, DisplayBackend, DisplayHandleInner, EventLoopBackend,
    EventLoopInner, ProxyBackend, ProxyInner,
};
use crate::cursor::{CustomCursor, CustomCursorSource};
use crate::event::{DeviceEvent, DeviceId, StartCause, WindowEvent};
use crate::monitor::MonitorHandle;
use crate::platform::{
    MacOSEventLoopConfig, UnixEventLoopConfig, WebEventLoopConfig, WindowsEventLoopConfig,
};
use crate::window::{Theme, Window, WindowAttributes, WindowId};

pub use crate::event::DeviceEvents;
pub use crate::window::AsyncRequestSerial;

/// Desired wait/poll behavior after the event loop finishes draining pending OS events.
#[derive(Debug, Default, Copy, Clone, PartialEq, Eq)]
pub enum ControlFlow {
    /// Immediately run the next event-loop iteration without blocking.
    Poll,
    /// Block until new OS/user events arrive.
    #[default]
    Wait,
    /// Block until new events arrive or the monotonic deadline is reached.
    WaitUntil(Instant),
}

impl ControlFlow {
    /// Creates a [`ControlFlow`] that waits until `timeout` elapses, falling back to
    /// [`ControlFlow::Wait`] if adding `timeout` overflows [`Instant`].
    #[inline]
    pub fn wait_duration(timeout: Duration) -> Self {
        match rune_core::time::now().checked_add(timeout) {
            Some(instant) => Self::WaitUntil(instant),
            None => Self::Wait,
        }
    }
}

/// Error returned when an operation is unsupported by the active platform backend.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct NotSupportedError {
    reason: Option<&'static str>,
}

impl NotSupportedError {
    /// Creates a generic unsupported-operation error.
    #[inline]
    pub const fn new() -> Self {
        Self { reason: None }
    }

    /// Creates an unsupported-operation error with a static diagnostic reason.
    #[inline]
    pub const fn with_reason(reason: &'static str) -> Self {
        Self { reason: Some(reason) }
    }
}

impl fmt::Debug for NotSupportedError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NotSupportedError").field("reason", &self.reason).finish()
    }
}

impl fmt::Display for NotSupportedError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.reason {
            Some(reason) => write!(f, "operation is not supported: {reason}"),
            None => f.write_str("the requested operation is not supported on this platform"),
        }
    }
}

impl Error for NotSupportedError {}

/// Error reported when the underlying operating system rejects a windowing request.
#[derive(Debug, Clone)]
pub struct OsError {
    message: String,
}

impl OsError {
    /// Creates an [`OsError`] carrying a human-readable diagnostic message.
    #[inline]
    pub fn new(message: impl Into<String>) -> Self {
        Self { message: message.into() }
    }

    /// Returns the error message.
    #[inline]
    pub fn message(&self) -> &str {
        &self.message
    }
}

impl fmt::Display for OsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "OS windowing error: {}", self.message)
    }
}

impl Error for OsError {}

/// Error returned by fallible window state requests.
#[derive(Debug)]
pub enum ExternalError {
    /// The active platform backend does not support this operation.
    NotSupported(NotSupportedError),
    /// The request was ignored (for example, window is closed or detached).
    Ignored,
    /// The OS failed to execute the request.
    Os(OsError),
}

impl fmt::Display for ExternalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotSupported(err) => err.fmt(f),
            Self::Ignored => f.write_str("operation was ignored"),
            Self::Os(err) => err.fmt(f),
        }
    }
}

impl Error for ExternalError {}

impl From<NotSupportedError> for ExternalError {
    fn from(err: NotSupportedError) -> Self {
        Self::NotSupported(err)
    }
}

impl From<OsError> for ExternalError {
    fn from(err: OsError) -> Self {
        Self::Os(err)
    }
}

/// Error returned while creating or running a platform event loop.
#[derive(Debug)]
pub enum EventLoopError {
    /// Event loop creation or operation is unsupported on this backend.
    NotSupported(NotSupportedError),
    /// Underlying OS error.
    Os(OsError),
    /// Attempted to create a second event loop in the same process.
    RecreationAttempt,
    /// Application exited with a non-zero status code.
    ExitFailure(i32),
}

impl fmt::Display for EventLoopError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotSupported(err) => err.fmt(f),
            Self::Os(err) => err.fmt(f),
            Self::RecreationAttempt => f.write_str("event loop cannot be recreated"),
            Self::ExitFailure(code) => write!(f, "Exit Failure: {code}"),
        }
    }
}

impl Error for EventLoopError {}

impl From<OsError> for EventLoopError {
    fn from(err: OsError) -> Self {
        Self::Os(err)
    }
}

impl From<NotSupportedError> for EventLoopError {
    fn from(err: NotSupportedError) -> Self {
        Self::NotSupported(err)
    }
}

/// Error returned by [`EventLoopProxy::send_event`] once the event loop has exited.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct EventLoopClosed<T>(pub T);

impl<T> fmt::Display for EventLoopClosed<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("tried to send user event to a closed event loop")
    }
}

impl<T: fmt::Debug> Error for EventLoopClosed<T> {}

/// Reference-counted display handle that keeps the OS display connection alive.
#[derive(Clone)]
pub struct OwnedDisplayHandle {
    pub(crate) inner: DisplayHandleInner,
}

impl OwnedDisplayHandle {
    /// Wraps the concrete platform display handle.
    #[allow(dead_code)]
    #[inline]
    pub(crate) fn from_inner(inner: DisplayHandleInner) -> Self {
        Self { inner }
    }
}

impl fmt::Debug for OwnedDisplayHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OwnedDisplayHandle").finish_non_exhaustive()
    }
}

impl HasDisplayHandle for OwnedDisplayHandle {
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        DisplayBackend::display_handle(&self.inner)
    }
}

/// Thread-safe handle for waking the event loop with custom user events `T`.
pub struct EventLoopProxy<T: Send + 'static = ()> {
    pub(crate) inner: ProxyInner<T>,
}

impl<T: Send + 'static> EventLoopProxy<T> {
    /// Wraps the concrete platform wake proxy.
    #[allow(dead_code)]
    #[inline]
    pub(crate) fn from_inner(inner: ProxyInner<T>) -> Self {
        Self { inner }
    }

    /// Sends a custom user event to the running event loop, waking it if waiting.
    #[inline]
    pub fn send_event(&self, event: T) -> Result<(), EventLoopClosed<T>> {
        self.inner.send_event(event)
    }
}

impl<T: Send + 'static> Clone for EventLoopProxy<T> {
    fn clone(&self) -> Self {
        Self { inner: self.inner.clone() }
    }
}

impl<T: Send + 'static> fmt::Debug for EventLoopProxy<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EventLoopProxy").finish_non_exhaustive()
    }
}

/// Top-level OS event loop owning the display connection and driving an [`ApplicationHandler`].
pub struct EventLoop<T: Send + 'static = ()> {
    pub(crate) inner: EventLoopInner<T>,
}

impl EventLoop<()> {
    /// Creates an event loop with default configuration (`EventLoop::builder().build()`).
    #[inline]
    pub fn new() -> Result<EventLoop<()>, EventLoopError> {
        Self::builder().build()
    }

    /// Starts building an event loop with default `()` user events.
    #[inline]
    pub fn builder() -> EventLoopBuilder<()> {
        Self::with_user_event()
    }
}

impl<T: Send + 'static> EventLoop<T> {
    /// Starts building an event loop supporting custom user events `T`.
    #[inline]
    pub fn with_user_event() -> EventLoopBuilder<T> {
        EventLoopBuilder::new()
    }

    /// Wraps the concrete platform event loop.
    #[allow(dead_code)]
    #[inline]
    pub(crate) fn from_inner(inner: EventLoopInner<T>) -> Self {
        Self { inner }
    }

    /// Creates a thread-safe proxy for sending `T` events into this event loop.
    #[inline]
    pub fn create_proxy(&self) -> EventLoopProxy<T> {
        self.inner.create_proxy()
    }

    /// Returns a reference-counted display handle keeping the OS connection alive.
    #[inline]
    pub fn owned_display_handle(&self) -> OwnedDisplayHandle {
        self.inner.owned_display_handle()
    }

    /// Configures raw hardware device-event delivery.
    #[inline]
    pub fn listen_device_events(&self, allowed: DeviceEvents) {
        self.inner.listen_device_events(allowed);
    }

    /// Sets the initial wait/poll control flow.
    #[inline]
    pub fn set_control_flow(&self, control_flow: ControlFlow) {
        self.inner.set_control_flow(control_flow);
    }

    /// Returns the native I/O source registry for this event loop when supported by the backend.
    #[inline]
    pub fn io_source_registry(&self) -> Option<crate::io_source::IoSourceRegistry> {
        self.inner.io_source_registry()
    }

    /// Runs the event loop until exit, dispatching callbacks to `app`.
    #[inline]
    pub fn run_app<A: ApplicationHandler<T>>(self, app: &mut A) -> Result<(), EventLoopError> {
        self.inner.run_app(app)
    }

    /// Spawns a non-blocking browser event loop on `wasm32` (no-op warning on native).
    #[inline]
    pub(crate) fn spawn_app_boxed(self, app: Box<dyn ApplicationHandler<T>>) {
        #[cfg(all(target_arch = "wasm32", feature = "web"))]
        {
            self.inner.spawn_app(app);
        }
        #[cfg(not(all(target_arch = "wasm32", feature = "web")))]
        {
            let _ = app;
            crate::diag_log!(warn, "EventLoopExtWebSys::spawn_app is only supported on the Web backend");
        }
    }
}

impl<T: Send + 'static> HasDisplayHandle for EventLoop<T> {
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        self.inner.display_handle()
    }
}

impl<T: Send + 'static> fmt::Debug for EventLoop<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EventLoop").finish_non_exhaustive()
    }
}

/// Active event-loop context passed into [`ApplicationHandler`] callbacks.
pub struct ActiveEventLoop {
    pub(crate) inner: ActiveLoopInner,
}

impl ActiveEventLoop {
    /// Wraps the concrete platform active event loop.
    #[allow(dead_code)]
    #[inline]
    pub(crate) fn from_inner(inner: ActiveLoopInner) -> Self {
        Self { inner }
    }

    #[inline]
    pub fn create_window(&self, attrs: WindowAttributes) -> Result<Window, OsError> {
        self.inner.create_window(attrs).map(Window::from_inner)
    }

    #[inline]
    pub fn create_custom_cursor(&self, source: CustomCursorSource) -> CustomCursor {
        CustomCursor::from_source(source)
    }

    #[inline]
    pub fn available_monitors(&self) -> impl Iterator<Item = MonitorHandle> {
        self.inner.available_monitors().into_iter()
    }

    #[inline]
    pub fn primary_monitor(&self) -> Option<MonitorHandle> {
        self.inner.primary_monitor()
    }

    #[inline]
    pub fn listen_device_events(&self, allowed: DeviceEvents) {
        self.inner.listen_device_events(allowed);
    }

    #[inline]
    pub fn system_theme(&self) -> Option<Theme> {
        self.inner.system_theme()
    }

    #[inline]
    pub fn set_control_flow(&self, control_flow: ControlFlow) {
        self.inner.set_control_flow(control_flow);
    }

    #[inline]
    pub fn control_flow(&self) -> ControlFlow {
        self.inner.control_flow()
    }

    #[inline]
    pub fn exit(&self) {
        self.inner.exit();
    }

    #[inline]
    pub fn exiting(&self) -> bool {
        self.inner.exiting()
    }

    #[inline]
    pub fn owned_display_handle(&self) -> OwnedDisplayHandle {
        self.inner.owned_display_handle()
    }
}

impl HasDisplayHandle for ActiveEventLoop {
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        ActiveLoopBackend::display_handle(&self.inner)
    }
}

impl fmt::Debug for ActiveEventLoop {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ActiveEventLoop").finish_non_exhaustive()
    }
}

/// Application callback interface driven by an [`EventLoop<T>`].
pub trait ApplicationHandler<T: 'static = ()> {
    /// Emitted at the start of each event-loop turn before events are dispatched.
    fn new_events(&mut self, event_loop: &ActiveEventLoop, cause: StartCause) {
        let _ = (event_loop, cause);
    }

    /// Emitted when the application starts or returns from a suspended state.
    fn resumed(&mut self, event_loop: &ActiveEventLoop);

    /// Emitted when a user event arrives via [`EventLoopProxy::send_event`].
    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: T) {
        let _ = (event_loop, event);
    }

    /// Emitted when an OS event targets a specific window.
    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        window_id: WindowId,
        event: WindowEvent,
    );

    /// Emitted when a raw hardware device event arrives.
    fn device_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        device_id: DeviceId,
        event: DeviceEvent,
    ) {
        let _ = (event_loop, device_id, event);
    }

    /// Emitted just before the event loop sleeps or waits for the next turn.
    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        let _ = event_loop;
    }

    /// Emitted when the OS suspends the application (mobile/web lifecycles).
    fn suspended(&mut self, event_loop: &ActiveEventLoop) {
        let _ = event_loop;
    }

    /// Emitted once as the event loop shuts down.
    fn exiting(&mut self, event_loop: &ActiveEventLoop) {
        let _ = event_loop;
    }

    /// Emitted when the OS signals low-memory pressure.
    fn memory_warning(&mut self, event_loop: &ActiveEventLoop) {
        let _ = event_loop;
    }

    /// Emitted on the event-loop thread when a registered native I/O source becomes ready.
    fn io_source_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        event: crate::io_source::IoSourceEvent,
    ) {
        let _ = (event_loop, event);
    }

    /// Emitted synchronously on macOS when pre-menu Command-Q interception is armed, before
    /// AppKit's `NSMenu` handles the key equivalent. Return `true` to consume `Pressed`.
    fn macos_quit_key(
        &mut self,
        event_loop: &ActiveEventLoop,
        window_id: WindowId,
        phase: crate::platform::macos::QuitKeyPhase,
    ) -> bool {
        let _ = (event_loop, window_id, phase);
        false
    }
}

impl<A: ?Sized + ApplicationHandler<T>, T: 'static> ApplicationHandler<T> for &mut A {
    fn new_events(&mut self, event_loop: &ActiveEventLoop, cause: StartCause) {
        (**self).new_events(event_loop, cause);
    }
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        (**self).resumed(event_loop);
    }
    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: T) {
        (**self).user_event(event_loop, event);
    }
    fn window_event(&mut self, event_loop: &ActiveEventLoop, window_id: WindowId, event: WindowEvent) {
        (**self).window_event(event_loop, window_id, event);
    }
    fn device_event(&mut self, event_loop: &ActiveEventLoop, device_id: DeviceId, event: DeviceEvent) {
        (**self).device_event(event_loop, device_id, event);
    }
    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        (**self).about_to_wait(event_loop);
    }
    fn suspended(&mut self, event_loop: &ActiveEventLoop) {
        (**self).suspended(event_loop);
    }
    fn exiting(&mut self, event_loop: &ActiveEventLoop) {
        (**self).exiting(event_loop);
    }
    fn memory_warning(&mut self, event_loop: &ActiveEventLoop) {
        (**self).memory_warning(event_loop);
    }
    fn io_source_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        event: crate::io_source::IoSourceEvent,
    ) {
        (**self).io_source_event(event_loop, event);
    }
    fn macos_quit_key(
        &mut self,
        event_loop: &ActiveEventLoop,
        window_id: WindowId,
        phase: crate::platform::macos::QuitKeyPhase,
    ) -> bool {
        (**self).macos_quit_key(event_loop, window_id, phase)
    }
}

/// Pure-data configuration builder shared by all platform event-loop backends.
#[derive(Debug, Clone)]
pub struct EventLoopBuilder<T: Send + 'static = ()> {
    pub macos: MacOSEventLoopConfig,
    pub windows: WindowsEventLoopConfig,
    pub unix: UnixEventLoopConfig,
    pub web: WebEventLoopConfig,
    _marker: PhantomData<fn() -> T>,
}

impl<T: Send + 'static> Default for EventLoopBuilder<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T: Send + 'static> EventLoopBuilder<T> {
    /// Creates a new event-loop configuration builder with platform defaults.
    pub fn new() -> Self {
        Self {
            macos: MacOSEventLoopConfig::default(),
            windows: WindowsEventLoopConfig::default(),
            unix: UnixEventLoopConfig::default(),
            web: WebEventLoopConfig::default(),
            _marker: PhantomData,
        }
    }

    /// Creates a builder typed for a custom user event `T`.
    pub fn with_user_event() -> Self {
        Self::new()
    }

    /// Builds the platform [`EventLoop<T>`] for the compiled OS backend.
    ///
    /// Returns [`EventLoopError::NotSupported`] when built without a concrete OS backend module.
    pub fn build(&mut self) -> Result<EventLoop<T>, EventLoopError> {
        #[cfg(all(target_os = "macos", feature = "macos"))]
        {
            return crate::macos::build_event_loop(&self.macos);
        }
        #[cfg(all(target_os = "windows", feature = "windows"))]
        {
            return crate::win32::event_loop::build_event_loop(self);
        }
        #[cfg(all(target_arch = "wasm32", feature = "web"))]
        {
            return crate::web::WebEventLoop::new(self.web.clone()).map(EventLoop::from_inner);
        }
        #[cfg(all(
            unix,
            not(any(
                target_os = "macos",
                target_os = "ios",
                target_os = "android",
                target_os = "redox",
            )),
            any(feature = "wayland", feature = "wayland-core", feature = "x11"),
        ))]
        {
            return crate::unix::build_event_loop(&self.unix);
        }
        #[allow(unreachable_code)]
        Err(EventLoopError::NotSupported(NotSupportedError::with_reason(
            "no platform event-loop backend enabled",
        )))
    }
}