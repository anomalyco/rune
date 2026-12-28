//! Lifecycle, window, pointer, touch, IME, and raw device events.

use std::path::PathBuf;
use std::sync::{Mutex, Weak};
use std::time::Duration;

use rune_core::time::Instant;

use crate::dpi::{PhysicalPosition, PhysicalSize};
use crate::event_loop::ExternalError;
use crate::keyboard::PhysicalKey;
use crate::window::{ActivationToken, AsyncRequestSerial, Theme, WindowId};

pub use crate::keyboard::{KeyEvent, Modifiers};

/// Opaque identifier for an input device.
#[derive(Debug, Copy, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct DeviceId(pub u64);

impl DeviceId {
    /// Returns a dummy device identifier suitable for synthetic events and tests.
    #[inline]
    pub const fn dummy() -> Self {
        Self(0)
    }
}

/// Numeric identifier for an analog device axis.
pub type AxisId = u32;

/// Numeric identifier for a raw device button.
pub type ButtonId = u32;

/// Press or release state of a keyboard key or mouse button.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash)]
pub enum ElementState {
    Pressed,
    Released,
}

impl ElementState {
    /// Returns `true` if the element is pressed.
    #[inline]
    pub const fn is_pressed(self) -> bool {
        matches!(self, Self::Pressed)
    }
}

/// Mouse button identifier.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash)]
pub enum MouseButton {
    Left,
    Right,
    Middle,
    Back,
    Forward,
    Other(u16),
}

/// Amount scrolled by a mouse wheel or trackpad gesture.
#[derive(Debug, Copy, Clone, PartialEq)]
pub enum MouseScrollDelta {
    /// Discrete scroll lines or rows `(horizontal, vertical)`.
    LineDelta(f32, f32),
    /// Precise scroll distance in physical pixels.
    PixelDelta(PhysicalPosition<f64>),
}

/// Physical input-device kind behind a [`WindowEvent::MouseWheel`] delta, separate from its
/// units ([`MouseScrollDelta::LineDelta`] vs [`MouseScrollDelta::PixelDelta`]).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MouseScrollSource {
    /// Backend did not identify the device kind; host uses its unit/integrality fallback.
    #[default]
    Unknown,
    /// Physical mouse wheel (including high-resolution sub-detent wheels and wheel tilt).
    Wheel,
    /// Touchpad or continuous finger-surface scroll (always kept direct 1:1).
    Touchpad,
}

/// Phase of a touch or trackpad gesture.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash)]
pub enum TouchPhase {
    Started,
    Moved,
    Ended,
    Cancelled,
}

/// Pressure applied during a touch event.
#[derive(Debug, Copy, Clone, PartialEq)]
pub enum Force {
    /// Hardware-calibrated force measurement.
    Calibrated {
        force: f64,
        max_possible_force: f64,
        altitude_angle: Option<f64>,
    },
    /// Unitless pressure normalized to `[0.0, 1.0]`.
    Normalized(f64),
}

impl Force {
    /// Returns force normalized into `[0.0, 1.0]`.
    pub fn normalized(&self) -> f64 {
        match *self {
            Self::Calibrated { force, max_possible_force, altitude_angle } => {
                let ratio = if max_possible_force > 0.0 {
                    force / max_possible_force
                } else {
                    0.0
                };
                match altitude_angle {
                    Some(angle) => ratio / angle.sin().max(f64::EPSILON),
                    None => ratio,
                }
            }
            Self::Normalized(value) => value,
        }
    }
}

/// A single finger/stylus touch contact event.
#[derive(Debug, Copy, Clone, PartialEq)]
pub struct Touch {
    pub device_id: DeviceId,
    pub phase: TouchPhase,
    pub location: PhysicalPosition<f64>,
    pub force: Option<Force>,
    pub id: u64,
}

/// Input Method Editor (IME) composition lifecycle event.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Ime {
    /// IME composition session became active.
    Enabled,
    /// Pre-edit composition text and optional UTF-8 byte cursor/selection range.
    Preedit(String, Option<(usize, usize)>),
    /// Committed text inserted by the IME.
    Commit(String),
    /// IME composition session ended.
    Disabled,
}

/// Synchronous inner-size override handle supplied with [`WindowEvent::ScaleFactorChanged`].
#[derive(Debug, Clone)]
pub struct InnerSizeWriter {
    new_inner_size: Weak<Mutex<PhysicalSize<u32>>>,
}

impl InnerSizeWriter {
    /// Creates an [`InnerSizeWriter`] backed by a shared physical-size cell.
    #[inline]
    pub fn new(new_inner_size: Weak<Mutex<PhysicalSize<u32>>>) -> Self {
        Self { new_inner_size }
    }

    /// Requests a synchronous physical inner size during a scale-factor change.
    pub fn request_inner_size(
        &mut self,
        new_inner_size: PhysicalSize<u32>,
    ) -> Result<(), ExternalError> {
        if let Some(cell) = self.new_inner_size.upgrade() {
            let mut guard = cell.lock().unwrap_or_else(|err| err.into_inner());
            *guard = new_inner_size;
            Ok(())
        } else {
            Err(ExternalError::Ignored)
        }
    }
}

impl PartialEq for InnerSizeWriter {
    fn eq(&self, other: &Self) -> bool {
        Weak::ptr_eq(&self.new_inner_size, &other.new_inner_size)
    }
}

/// Raw physical key transition delivered as a [`DeviceEvent::Key`].
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash)]
pub struct RawKeyEvent {
    pub physical_key: PhysicalKey,
    pub state: ElementState,
}

/// Reason a new event-loop iteration started.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum StartCause {
    /// A [`ControlFlow::WaitUntil`](crate::event_loop::ControlFlow::WaitUntil) deadline elapsed.
    ResumeTimeReached { start: Instant, requested_resume: Instant },
    /// An OS or user event woke the loop before its wait completed.
    WaitCancelled { start: Instant, requested_resume: Option<Instant> },
    /// The loop is polling continuously ([`ControlFlow::Poll`](crate::event_loop::ControlFlow::Poll)).
    Poll,
    /// First iteration immediately after the event loop started.
    Init,
}

/// Controls whether raw [`DeviceEvent`]s are delivered to the application.
#[derive(Debug, Default, Copy, Clone, PartialEq, Eq, Hash)]
pub enum DeviceEvents {
    /// Never emit raw device events.
    Never,
    /// Emit raw device events only while an application window has focus.
    #[default]
    WhenFocused,
    /// Always emit raw device events when supported by the OS.
    Always,
}

/// An event targeting a specific window.
#[derive(Debug, Clone, PartialEq)]
pub enum WindowEvent {
    /// Asynchronous startup-notification activation token resolved.
    ActivationTokenDone { serial: AsyncRequestSerial, token: ActivationToken },
    /// Inner drawable size changed (physical pixels).
    Resized(PhysicalSize<u32>),
    /// Outer window position changed (physical pixels).
    Moved(PhysicalPosition<i32>),
    /// User or OS requested that the window close.
    CloseRequested,
    /// Window has been destroyed.
    Destroyed,
    /// A file was dropped onto the window.
    DroppedFile(PathBuf),
    /// A dragged file entered or hovered over the window.
    HoveredFile(PathBuf),
    /// A hovered file drag left the window or was cancelled.
    HoveredFileCancelled,
    /// Window gained (`true`) or lost (`false`) keyboard focus.
    Focused(bool),
    /// Keyboard key pressed or released.
    KeyboardInput {
        device_id: DeviceId,
        event: KeyEvent,
        is_synthetic: bool,
        /// Timestamp from the platform's event clock (macOS seconds since boot, 32-bit wrapping
        /// milliseconds on Wayland/X11/Windows, `DOMHighResTimeStamp` since time origin on web),
        /// or `None` for client-generated repeats and synthetic events without a system timestamp.
        time: Option<Duration>,
    },
    /// Active keyboard modifiers changed.
    ModifiersChanged(Modifiers),
    /// IME composition state or committed text changed.
    Ime(Ime),
    /// Pointer moved inside the window (physical pixels).
    CursorMoved {
        device_id: DeviceId,
        position: PhysicalPosition<f64>,
        /// Timestamp from the platform's event clock (macOS seconds since boot, 32-bit wrapping
        /// milliseconds on Wayland/X11/Windows, `DOMHighResTimeStamp` since time origin on web),
        /// or `None` for synthetic events without a system timestamp.
        time: Option<Duration>,
    },
    /// Pointer entered the window.
    CursorEntered { device_id: DeviceId },
    /// Pointer left the window.
    CursorLeft { device_id: DeviceId },
    /// Window lost OS pointer capture (or observed a missed button-up while uncaptured) while one
    /// or more mouse buttons were tracked as held; cancels active pointer interactions instead of
    /// synthesizing a button release.
    CaptureLost,
    /// Mouse wheel or trackpad scroll delta.
    MouseWheel {
        device_id: DeviceId,
        delta: MouseScrollDelta,
        phase: TouchPhase,
        source: MouseScrollSource,
        /// Whether the OS inverted this event's scroll direction from the device's movement
        /// (natural scrolling), or `None` when the platform does not report it.
        inverted: Option<bool>,
        /// Whether this event is post-lift OS inertial momentum (for example AppKit's
        /// `NSEvent.momentumPhase`), or `None` when the platform does not report it.
        momentum: Option<bool>,
        /// Whether fingers are resting on the trackpad before scrolling has begun (for example
        /// AppKit's `NSEventPhaseMayBegin`, which still reports `phase: TouchPhase::Started` so
        /// existing momentum-catch callers keep working), or `None` when the platform does not
        /// report it.
        may_begin: Option<bool>,
        /// When direct finger contact ends (`phase == TouchPhase::Ended` with
        /// `momentum != Some(true)`), whether post-lift OS inertial momentum is already queued to
        /// follow, or `None` for other phases or when the platform does not report it.
        momentum_follows: Option<bool>,
        /// Timestamp from the platform's event clock (macOS seconds since boot, 32-bit wrapping
        /// milliseconds on Wayland/X11/Windows, `DOMHighResTimeStamp` since time origin on web),
        /// or `None` when the platform did not supply one.
        time: Option<Duration>,
    },
    /// Mouse button pressed or released.
    MouseInput {
        device_id: DeviceId,
        state: ElementState,
        button: MouseButton,
        /// Timestamp from the platform's event clock (macOS seconds since boot, 32-bit wrapping
        /// milliseconds on Wayland/X11/Windows, `DOMHighResTimeStamp` since time origin on web),
        /// or `None` for synthetic events without a system timestamp.
        time: Option<Duration>,
    },
    /// Two-finger pinch-to-zoom gesture.
    PinchGesture { device_id: DeviceId, delta: f64, phase: TouchPhase },
    /// Two-finger pan gesture.
    PanGesture { device_id: DeviceId, delta: PhysicalPosition<f32>, phase: TouchPhase },
    /// Smart-zoom double-tap gesture.
    DoubleTapGesture { device_id: DeviceId },
    /// Two-finger rotation gesture (degrees).
    RotationGesture { device_id: DeviceId, delta: f32, phase: TouchPhase },
    /// Force Touch / trackpad pressure stage update.
    TouchpadPressure { device_id: DeviceId, pressure: f32, stage: i64 },
    /// Analog axis motion targeting the window.
    AxisMotion { device_id: DeviceId, axis: AxisId, value: f64 },
    /// Touch contact event.
    Touch(Touch),
    /// Display scale factor changed; caller may synchronously adjust the inner size.
    ScaleFactorChanged { scale_factor: f64, inner_size_writer: InnerSizeWriter },
    /// Window moved to a different display or its backing properties changed.
    ScreenChanged,
    /// System light/dark theme changed for this window.
    ThemeChanged(Theme),
    /// Window became completely occluded (`true`) or visible again (`false`).
    Occluded(bool),
    /// Window contents should be redrawn.
    RedrawRequested,
}

/// Raw hardware device event not bound to a specific window.
#[derive(Debug, Clone, PartialEq)]
pub enum DeviceEvent {
    Added,
    Removed,
    MouseMotion { delta: (f64, f64) },
    MouseWheel { delta: MouseScrollDelta },
    Motion { axis: AxisId, value: f64 },
    Button { button: ButtonId, state: ElementState },
    Key(RawKeyEvent),
}

/// Top-level event-loop notification.
#[derive(Debug, Clone, PartialEq)]
pub enum Event<T: 'static = ()> {
    NewEvents(StartCause),
    WindowEvent { window_id: WindowId, event: WindowEvent },
    DeviceEvent { device_id: DeviceId, event: DeviceEvent },
    UserEvent(T),
    Suspended,
    Resumed,
    AboutToWait,
    LoopExiting,
    MemoryWarning,
}