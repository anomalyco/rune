//! Host-neutral pre-dispatch window event hook ([`App::on_window_event`](crate::App::on_window_event))
//! for custom-input [`Compositor`](crate::Compositor) hosts (terminals, 3D viewports, games,
//! remote desktops).
//!
//! Translates native window events into Rune-owned `#[non_exhaustive]` types so applications do
//! not depend on vendored `winit` internals. Consumable input events (keyboard, IME, pointer,
//! wheel, touch, gestures) skip Rune's widget routing when the hook returns `true`. Lifecycle,
//! focus, geometry, occlusion, and modifier events always continue to Rune even when the hook
//! returns `true`, keeping window, surface, and modifier invariants intact.

use rune_core::wipe::wipe;

use crate::{GesturePhase, Ime, Mods, PointerButton, TouchPhase, Tx, WheelDelta};

/// UI-thread hook signature for [`App::on_window_event`](crate::App::on_window_event).
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub type OnWindowEvent<S> = fn(&mut S, &WindowEvent, &mut Tx) -> bool;

/// Result of running [`App::on_window_event`](crate::App::on_window_event) for one event.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct WindowEventOutcome {
    /// Whether the hook ran and returned `true`.
    pub consumed: bool,
    /// Whether the window should redraw (view dirtied, `tx.live_only()` while consumed, or a `Tx`
    /// frame request was queued).
    pub redraw: bool,
    /// Whether the hook recorded any host/shell request on `Tx` (cursor, drag, pointer mode,
    /// close/quit, title, chrome, etc.) that should flush synchronously.
    pub sync_host: bool,
}

/// Platform-specific raw key identifier when a key has no standard [`PhysicalKeyCode`](crate::PhysicalKeyCode) or
/// [`LogicalKey`] mapping.
///
/// Gives unidentified keys a stable per-platform identity so press and release transitions can be
/// paired and hashed without exposing `winit` types.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum NativeKeyCode {
    /// No platform-specific identifier is available.
    Unidentified,
    /// Android scancode (physical) or keycode (logical).
    Android(u32),
    /// macOS hardware scancode.
    MacOS(u16),
    /// Windows scancode (physical) or virtual-key code (logical).
    Windows(u16),
    /// Linux/Unix XKB keycode (physical) or keysym (logical).
    Xkb(u32),
}

/// Physical location of a key on the keyboard hardware, independent of active layout.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PhysicalKey {
    /// A standard W3C UI Events physical key code.
    Code(rune_el::shortcuts::PhysicalKeyCode),
    /// A hardware key without a standard code, preserving its platform scancode when available.
    Unidentified(NativeKeyCode),
}

/// Which physical zone of the keyboard produced a key event (distinguishing left/right modifiers
/// and numpad keys from standard ones).
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum KeyLocation {
    /// Main typing block or unspecified location.
    #[default]
    Standard,
    /// Left-hand modifier or duplicate key (for example left Shift or left Control).
    Left,
    /// Right-hand modifier or duplicate key (for example right Alt or right Control).
    Right,
    /// Numeric keypad key.
    Numpad,
}

/// Layout-resolved logical meaning of a key press or release.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum LogicalKey {
    /// A non-character named key using canonical W3C UI Events `KeyboardEvent.key` names
    /// (`"Enter"`, `"ArrowLeft"`, `"Control"`, `"AltGraph"`, `"CapsLock"`, `"F1"`, etc., plus
    /// `"Super"` and `"Space"` to match platform key tables without ambiguity with `" "`).
    Named(String),
    /// A character string generated under the active layout and modifier state. Zeroized on drop.
    Character(String),
    /// A dead-key composition step and its optional combining/double-press character.
    Dead(Option<char>),
    /// A logical key without a standard name or character, identified by platform code.
    Unidentified(NativeKeyCode),
    /// A browser-specific unidentified `KeyboardEvent.key` value string.
    Web(String),
}

impl Drop for LogicalKey {
    fn drop(&mut self) {
        if let Self::Character(text) = self {
            wipe(text);
        }
    }
}

/// Full host-neutral keyboard event delivered in [`WindowEvent::Key`].
///
/// Carries both physical and logical keys, the unmodified base key for Kitty keyboard protocol /
/// CSI-u base-layout reporting, key location, repeat flag, generated text, and consumed modifiers.
/// Synthetic focus-replay key events are filtered out before delivery.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawKeyEvent {
    /// Hardware key position (including unidentified platform scancodes).
    pub physical_key: PhysicalKey,
    /// Layout-resolved logical key with active modifiers applied.
    pub logical_key: LogicalKey,
    /// Logical key the same physical key produces under the current layout with no modifiers held,
    /// when the host exposes it (macOS, Windows, and Linux). Useful for Kitty base-layout
    /// reporting and remapped layouts (such as CapsLock mapped to Control).
    pub key_without_modifiers: Option<LogicalKey>,
    /// Keyboard zone (`Standard`, `Left`, `Right`, or `Numpad`).
    pub location: KeyLocation,
    /// `true` for key press (or auto-repeat), `false` for key release.
    pub pressed: bool,
    /// `true` when this press is an OS auto-repeat of a held key.
    pub repeat: bool,
    /// Text emitted by the platform under the current layout and modifiers, if any. Zeroized on
    /// drop.
    pub text: Option<String>,
    /// Modifier keys held when this event arrived.
    pub mods: Mods,
    /// Modifiers the platform spent producing [`Self::text`]. Empty when none or unknown.
    pub consumed_mods: Mods,
}

impl RawKeyEvent {
    #[doc(hidden)]
    pub const fn from_parts(
        physical_key: PhysicalKey,
        logical_key: LogicalKey,
        key_without_modifiers: Option<LogicalKey>,
        location: KeyLocation,
        pressed: bool,
        repeat: bool,
        text: Option<String>,
        mods: Mods,
        consumed_mods: Mods,
    ) -> Self {
        Self { physical_key, logical_key, key_without_modifiers, location, pressed, repeat, text, mods, consumed_mods }
    }
}

impl Drop for RawKeyEvent {
    fn drop(&mut self) {
        if let Some(text) = &mut self.text {
            wipe(text);
        }
    }
}

/// A host-neutral native window event delivered to
/// [`App::on_window_event`](crate::App::on_window_event) before Rune's widget input pipeline.
///
/// Check [`WindowEvent::is_consumable`] to see whether returning `true` skips Rune's own routing.
/// Lifecycle, focus, geometry, occlusion, and modifier events always continue to Rune even when
/// the hook returns `true`.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq)]
pub enum WindowEvent {
    /// Non-synthetic keyboard press, repeat, or release (delivered regardless of element focus).
    Key(RawKeyEvent),
    /// Platform input method composition event (`Enabled`, `Preedit`, `Commit`, `Disabled`).
    Ime(Ime),
    /// Pointer moved inside the window in logical window points (`x`, `y`) and physical pixels.
    PointerMoved {
        x: f32,
        y: f32,
        physical_x: f64,
        physical_y: f64,
        mods: Mods,
    },
    /// Pointer entered the window's content area.
    PointerEntered { mods: Mods },
    /// Pointer left the window's content area. Any programmatic cursor override from
    /// [`Tx::set_cursor`](crate::Tx::set_cursor) is cleared automatically on leave.
    PointerLeft { mods: Mods },
    /// Every mouse button press or release transition (including primary, secondary, middle,
    /// back, forward, extra buttons, and simultaneous chorded presses/releases).
    PointerButton {
        button: PointerButton,
        pressed: bool,
        /// Last known pointer position in logical window points, if inside the window.
        position: Option<(f32, f32)>,
        mods: Mods,
    },
    /// Mouse wheel or trackpad scroll event preserving raw line-delta notches on both axes
    /// (`WheelDelta::Lines { dx, dy }`) or point-precise deltas (`WheelDelta::Points { dx, dy }`).
    Wheel {
        delta: WheelDelta,
        phase: GesturePhase,
        mods: Mods,
    },
    /// Direct touch or stylus contact update in logical window points and physical pixels.
    Touch {
        id: u64,
        phase: TouchPhase,
        x: f32,
        y: f32,
        physical_x: f64,
        physical_y: f64,
    },
    /// Trackpad magnification / pinch gesture delta.
    PinchGesture {
        delta: f64,
        phase: GesturePhase,
        mods: Mods,
    },
    /// Trackpad rotation gesture delta in degrees (counter-clockwise positive, as reported by the host).
    RotationGesture {
        delta: f32,
        phase: GesturePhase,
        mods: Mods,
    },
    /// Trackpad smart-magnify double-tap gesture.
    DoubleTapGesture { mods: Mods },
    /// Window gained (`true`) or lost (`false`) keyboard focus. Always forwarded to Rune.
    Focused(bool),
    /// Active modifier keys changed. Always forwarded to Rune.
    ModifiersChanged(Mods),
    /// Window content surface resized to `(width, height)` physical pixels. Always forwarded to Rune.
    Resized { width: u32, height: u32 },
    /// Window moved to `(x, y)` physical screen coordinates. Always forwarded to Rune.
    Moved { x: i32, y: i32 },
    /// Window backing scale factor changed. Always forwarded to Rune.
    ScaleFactorChanged { scale_factor: f64 },
    /// Window moved to a different display or its backing properties changed (including when
    /// `scale_factor` is unchanged). Always forwarded to Rune.
    ScreenChanged,
    /// Window became occluded (`true`) or visible (`false`). Always forwarded to Rune.
    Occluded(bool),
    /// The OS or user requested closing the window. Always forwarded to Rune.
    CloseRequested,
}

impl WindowEvent {
    /// Whether returning `true` from [`App::on_window_event`](crate::App::on_window_event)
    /// suppresses Rune's normal widget input routing for this event.
    ///
    /// Returns `true` for raw input events (`Key`, `Ime`, `PointerMoved`, `PointerEntered`,
    /// `PointerLeft`, `PointerButton`, `Wheel`, `Touch`, `PinchGesture`, `RotationGesture`,
    /// `DoubleTapGesture`) and `false` for lifecycle, focus, geometry, occlusion, and modifier
    /// events, which always continue to Rune to preserve window and input invariants.
    pub const fn is_consumable(&self) -> bool {
        matches!(
            self,
            Self::Key(_)
                | Self::Ime(_)
                | Self::PointerMoved { .. }
                | Self::PointerEntered { .. }
                | Self::PointerLeft { .. }
                | Self::PointerButton { .. }
                | Self::Wheel { .. }
                | Self::Touch { .. }
                | Self::PinchGesture { .. }
                | Self::RotationGesture { .. }
                | Self::DoubleTapGesture { .. }
        )
    }
}

/// Pure gate deciding whether Rune's default event handler is skipped after the hook returns.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[inline]
#[doc(hidden)] pub const fn should_suppress_default(event: &WindowEvent, consumed: bool) -> bool {
    consumed && event.is_consumable()
}

impl<S: 'static> crate::App<S> {
    /// Intercepts native window events before Rune's widget input pipeline using host-neutral
    /// [`WindowEvent`] values (with no `winit` types exposed).
    ///
    /// Intended for custom-input [`Compositor`](crate::Compositor) hosts such as terminal
    /// emulators, 3D viewports, and games that need raw keyboard metadata (including physical
    /// scancodes, logical keys, unmodified base keys, and locations), chorded mouse-button
    /// transitions, synchronous [`Tx::drag_window`](crate::Tx::drag_window), or dynamic
    /// [`Tx::set_cursor`](crate::Tx::set_cursor) overrides decided from compositor hit-testing.
    ///
    /// - Returning `true` on a consumable input event ([`WindowEvent::is_consumable`]) skips
    ///   Rune's widget input routing and marks state dirty unless the callback calls
    ///   [`Tx::live_only`](crate::Tx::live_only) (which requests a redraw without rebuilding the
    ///   view tree).
    /// - Returning `false` lets Rune route the event normally (for example while a Rune modal or
    ///   dialog is open).
    /// - Lifecycle, focus, geometry, occlusion, and modifier events always continue to Rune even
    ///   when the hook returns `true`, so window, surface, and modifier invariants cannot break.
    /// - Leaving this unset (`None`, the default) incurs zero translation or allocation overhead.
    ///   Native windows only; headless tooling and `wasm32` hosts ignore it.
    ///
    /// ```no_run
    /// use rune::{App, AppSpec, Cursor, PointerButton, WindowEvent, el};
    ///
    /// let spec = AppSpec::new("Canvas", (800.0, 600.0), || (), |_, _| el());
    /// App::new(spec)
    ///     .on_window_event(|_state, event, tx| match event {
    ///         WindowEvent::PointerMoved { y, .. } if *y < 32.0 => {
    ///             tx.set_cursor(Some(Cursor::Grab));
    ///             tx.live_only();
    ///             true
    ///         }
    ///         WindowEvent::PointerButton { button: PointerButton::Primary, pressed: true, position: Some((_, y)), .. }
    ///             if *y < 32.0 =>
    ///         {
    ///             tx.drag_window();
    ///             tx.live_only();
    ///             true
    ///         }
    ///         _ => false,
    ///     })
    ///     .run();
    /// ```
    #[cfg_attr(target_arch = "wasm32", allow(unused_mut))]
    pub fn on_window_event(mut self, f: fn(&mut S, &WindowEvent, &mut Tx) -> bool) -> Self {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.on_window_event = Some(f);
        }
        #[cfg(target_arch = "wasm32")]
        let _ = f;
        self
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[inline]
#[doc(hidden)] pub fn sanitize_scale(scale: f64) -> f64 {
    if scale.is_finite() && scale > 0.0 { scale } else { 1.0 }
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
fn map_native_key_code(code: winit::keyboard::NativeKeyCode) -> NativeKeyCode {
    match code {
        winit::keyboard::NativeKeyCode::Unidentified => NativeKeyCode::Unidentified,
        winit::keyboard::NativeKeyCode::Android(n) => NativeKeyCode::Android(n),
        winit::keyboard::NativeKeyCode::MacOS(n) => NativeKeyCode::MacOS(n),
        winit::keyboard::NativeKeyCode::Windows(n) => NativeKeyCode::Windows(n),
        winit::keyboard::NativeKeyCode::Xkb(n) => NativeKeyCode::Xkb(n),
    }
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub fn map_physical_key(key: winit::keyboard::PhysicalKey) -> PhysicalKey {
    match key {
        winit::keyboard::PhysicalKey::Code(code) => PhysicalKey::Code(code),
        winit::keyboard::PhysicalKey::Unidentified(native) => {
            PhysicalKey::Unidentified(map_native_key_code(native))
        }
    }
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub fn map_logical_key(key: &winit::keyboard::Key) -> LogicalKey {
    match key {
        winit::keyboard::Key::Named(named) => LogicalKey::Named(named.name().to_owned()),
        winit::keyboard::Key::Character(s) => LogicalKey::Character(s.to_string()),
        winit::keyboard::Key::Dead(ch) => LogicalKey::Dead(*ch),
        winit::keyboard::Key::Unidentified(native) => match native {
            winit::keyboard::NativeKey::Unidentified => {
                LogicalKey::Unidentified(NativeKeyCode::Unidentified)
            }
            winit::keyboard::NativeKey::Android(n) => {
                LogicalKey::Unidentified(NativeKeyCode::Android(*n))
            }
            winit::keyboard::NativeKey::MacOS(n) => {
                LogicalKey::Unidentified(NativeKeyCode::MacOS(*n))
            }
            winit::keyboard::NativeKey::Windows(n) => {
                LogicalKey::Unidentified(NativeKeyCode::Windows(*n))
            }
            winit::keyboard::NativeKey::Xkb(n) => LogicalKey::Unidentified(NativeKeyCode::Xkb(*n)),
            winit::keyboard::NativeKey::Web(s) => LogicalKey::Web(s.to_string()),
        },
    }
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub fn map_key_location(location: winit::keyboard::KeyLocation) -> KeyLocation {
    match location {
        winit::keyboard::KeyLocation::Standard => KeyLocation::Standard,
        winit::keyboard::KeyLocation::Left => KeyLocation::Left,
        winit::keyboard::KeyLocation::Right => KeyLocation::Right,
        winit::keyboard::KeyLocation::Numpad => KeyLocation::Numpad,
    }
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
fn map_touch_phase(phase: winit::event::TouchPhase) -> TouchPhase {
    match phase {
        winit::event::TouchPhase::Started => TouchPhase::Started,
        winit::event::TouchPhase::Moved => TouchPhase::Moved,
        winit::event::TouchPhase::Ended => TouchPhase::Ended,
        winit::event::TouchPhase::Cancelled => TouchPhase::Cancelled,
    }
}

/// Converts a borrowed native `winit::event::WindowEvent` into a host-neutral [`WindowEvent`],
/// returning `None` for events not exposed to [`App::on_window_event`] (such as `RedrawRequested`,
/// synthetic focus-replay keys, file drops, and `Destroyed`).
///
/// Never consumes platform side-channel IME clauses so returning `false` from the hook leaves
/// Rune's default IME handler intact.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub fn from_winit(
    event: &winit::event::WindowEvent,
    mods: winit::keyboard::ModifiersState,
    scale: f64,
    pointer_pos: Option<(f32, f32)>,
) -> Option<WindowEvent> {
    use winit::event::{ElementState, Ime as WIme, MouseScrollDelta, WindowEvent as W};
    let s = sanitize_scale(scale);
    let mapped_mods = crate::window::map_mods(mods);
    match event {
        W::KeyboardInput { event, is_synthetic: false, .. } => {
            let unmod_ref = crate::window::key_without_modifiers_ref(event);
            let key_without_modifiers = unmod_ref.map(map_logical_key);
            let text = crate::window::platform_text(event);
            let consumed_mods =
                crate::window::consumed_mods_for_key(mapped_mods, text.as_deref(), unmod_ref);
            Some(WindowEvent::Key(RawKeyEvent {
                physical_key: map_physical_key(event.physical_key),
                logical_key: map_logical_key(&event.logical_key),
                key_without_modifiers,
                location: map_key_location(event.location),
                pressed: event.state == ElementState::Pressed,
                repeat: event.repeat,
                text,
                mods: mapped_mods,
                consumed_mods,
            }))
        }
        W::Ime(ime) => Some(WindowEvent::Ime(match ime {
            WIme::Enabled => Ime::Enabled,
            WIme::Preedit(text, cursor) => Ime::Preedit(text.clone(), *cursor, Vec::new()),
            WIme::Commit(text) => Ime::Commit(text.clone()),
            WIme::Disabled => Ime::Disabled,
        })),
        W::CursorMoved { position, .. } => Some(WindowEvent::PointerMoved {
            x: (position.x / s) as f32,
            y: (position.y / s) as f32,
            physical_x: position.x,
            physical_y: position.y,
            mods: mapped_mods,
        }),
        W::CursorEntered { .. } => Some(WindowEvent::PointerEntered { mods: mapped_mods }),
        W::CursorLeft { .. } => Some(WindowEvent::PointerLeft { mods: mapped_mods }),
        W::MouseInput { state, button, .. } => Some(WindowEvent::PointerButton {
            button: crate::window::pointer_button(*button),
            pressed: *state == ElementState::Pressed,
            position: pointer_pos,
            mods: mapped_mods,
        }),
        W::MouseWheel { delta, phase, .. } => {
            let delta = match *delta {
                MouseScrollDelta::LineDelta(dx, dy) => WheelDelta::Lines { dx, dy },
                MouseScrollDelta::PixelDelta(pos) => WheelDelta::Points {
                    dx: (pos.x / s) as f32,
                    dy: (pos.y / s) as f32,
                },
            };
            Some(WindowEvent::Wheel {
                delta,
                phase: crate::input::host_events::gesture_phase(*phase),
                mods: mapped_mods,
            })
        }
        W::Touch(touch) => Some(WindowEvent::Touch {
            id: touch.id,
            phase: map_touch_phase(touch.phase),
            x: (touch.location.x / s) as f32,
            y: (touch.location.y / s) as f32,
            physical_x: touch.location.x,
            physical_y: touch.location.y,
        }),
        W::PinchGesture { delta, phase, .. } => Some(WindowEvent::PinchGesture {
            delta: *delta,
            phase: crate::input::host_events::gesture_phase(*phase),
            mods: mapped_mods,
        }),
        W::RotationGesture { delta, phase, .. } => Some(WindowEvent::RotationGesture {
            delta: *delta,
            phase: crate::input::host_events::gesture_phase(*phase),
            mods: mapped_mods,
        }),
        W::DoubleTapGesture { .. } => Some(WindowEvent::DoubleTapGesture { mods: mapped_mods }),
        W::Focused(focused) => Some(WindowEvent::Focused(*focused)),
        W::ModifiersChanged(m) => {
            Some(WindowEvent::ModifiersChanged(crate::window::map_mods(m.state())))
        }
        W::Resized(size) => Some(WindowEvent::Resized { width: size.width, height: size.height }),
        W::Moved(pos) => Some(WindowEvent::Moved { x: pos.x, y: pos.y }),
        W::ScaleFactorChanged { scale_factor, .. } => {
            Some(WindowEvent::ScaleFactorChanged { scale_factor: *scale_factor })
        }
        W::ScreenChanged => Some(WindowEvent::ScreenChanged),
        W::Occluded(occluded) => Some(WindowEvent::Occluded(*occluded)),
        W::CloseRequested => Some(WindowEvent::CloseRequested),
        _ => None,
    }
}
