//! Shared per-seat Wayland input serial tracker on winit's `wl_display` without patching winit.
//!
//! Captures pointer button press/release, touch-down, and keyboard key press/release serials
//! per `wl_seat` on a single separate non-watched Wayland `Connection` (so pointer motion never
//! wakes `set_wake_on_wayland_read`).
//!
//! - Drag-out (`drag_source`) queries press-only serials matched to the origin `wl_surface`
//!   via [`SerialState::latest_for_surface`] / [`wire::latest_press`].
//! - Selection protocols (e.g. `zwp_primary_selection_v1`) can query the latest pointer,
//!   keyboard, or touch serial via [`SerialState::latest_input`].
//! - Every reader enforces the single dispatch-timing invariant: call non-blocking
//!   `queue.dispatch_pending()` on the UI thread immediately before reading the serial so
//!   already-read events left in the private queue after winit's read are never missed.
//! - `Windows::about_to_wait` (via `window::wayland_wake::dispatch_pending_queues`) also drains
//!   all active serial queues with non-blocking `dispatch_pending()` at the end of every Wayland
//!   event-loop turn, so pointer motion and `wl_keyboard.keymap` fds never accumulate for
//!   layer-shell-only apps that rarely read a serial.

use rune_core::fx::FxHashMap;

use crate::platform::wayland::drop::machine::SurfaceId;

/// Input device kind that produced a Wayland serial.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum InputKind {
    Pointer,
    Touch,
    Keyboard,
}

/// Captured input serial with its owning `wl_seat` global name and device kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct CapturedSerial {
    pub seat: u32,
    pub serial: u32,
    pub kind: InputKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct PressEntry {
    #[doc(hidden)] pub surface: Option<SurfaceId>,
    #[doc(hidden)] pub serial: u32,
    order: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct InputEntry {
    #[doc(hidden)] pub surface: Option<SurfaceId>,
    #[doc(hidden)] pub serial: u32,
    #[doc(hidden)] pub kind: InputKind,
    order: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct SeatSerials {
    has_pointer: bool,
    has_touch: bool,
    has_keyboard: bool,
    pointer_focus: Option<SurfaceId>,
    keyboard_focus: Option<SurfaceId>,
    pointer_press: Option<PressEntry>,
    last_touch_press: Option<PressEntry>,
    keyboard_press: Option<PressEntry>,
    /// Latest press/down serial of any kind (pointer press, keyboard press, or touch down).
    last_press: Option<InputEntry>,
    /// Latest input serial of any kind (pointer press/release, keyboard press/release, touch down).
    last_input: Option<InputEntry>,
}

/// Pure per-display seat capability & serial state machine.
#[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct SerialState {
    #[doc(hidden)] pub seats: FxHashMap<u32, SeatSerials>,
    #[doc(hidden)] pub next_order: u64,
}

/// Inputs driving [`SerialState`].
#[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum SerialEvent {
    SeatAdded { seat: u32 },
    SeatRemoved { seat: u32 },
    Capabilities { seat: u32, pointer: bool, touch: bool, keyboard: bool },
    PointerEnter { seat: u32, surface: SurfaceId },
    PointerLeave { seat: u32, surface: SurfaceId },
    PointerButton { seat: u32, serial: u32, pressed: bool },
    TouchDown { seat: u32, surface: SurfaceId, id: i32, serial: u32 },
    TouchUp { seat: u32, id: i32 },
    TouchCancel { seat: u32 },
    KeyboardEnter { seat: u32, surface: SurfaceId },
    KeyboardLeave { seat: u32, surface: SurfaceId },
    KeyboardKey { seat: u32, serial: u32, pressed: bool },
    /// A registered window lost keyboard focus (reported by winit even if a compositor did not
    /// emit `wl_keyboard.enter` / `leave` on our secondary `wl_keyboard` proxy).
    WindowFocusLost { surface: SurfaceId },
    /// A registered `wl_surface` was destroyed; discard any focus or serial pointing at it.
    SurfaceDestroyed { surface: SurfaceId },
}

/// Proxy lifecycle actions emitted by [`step`].
#[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum SerialEffect {
    GetPointer { seat: u32 },
    ReleasePointer { seat: u32 },
    GetTouch { seat: u32 },
    ReleaseTouch { seat: u32 },
    GetKeyboard { seat: u32 },
    ReleaseKeyboard { seat: u32 },
}

#[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
impl SerialState {
    fn bump_order(&mut self) -> u64 {
        self.next_order = self.next_order.wrapping_add(1);
        self.next_order
    }

    /// Returns the most recent press/touch-down serial matching `surface` for
    /// `wl_data_device.start_drag` (never returning key or button-release serials).
    #[doc(hidden)] pub fn latest_for_surface(&self, surface: SurfaceId) -> Option<CapturedSerial> {
        let mut exact: Option<(u64, CapturedSerial)> = None;
        let mut fallback: Option<(u64, CapturedSerial)> = None;
        let consider = |slot: &mut Option<(u64, CapturedSerial)>, order: u64, cap: CapturedSerial| {
            if slot.is_none_or(|(best, _)| order > best) {
                *slot = Some((order, cap));
            }
        };
        for (&seat, info) in &self.seats {
            if let Some(p) = info.pointer_press {
                let cap = CapturedSerial { seat, serial: p.serial, kind: InputKind::Pointer };
                if p.surface == Some(surface) {
                    consider(&mut exact, p.order, cap);
                } else if p.surface.is_none() {
                    consider(&mut fallback, p.order, cap);
                }
            }
            if let Some(t) = info.last_touch_press {
                let cap = CapturedSerial { seat, serial: t.serial, kind: InputKind::Touch };
                if t.surface == Some(surface) {
                    consider(&mut exact, t.order, cap);
                }
            }
        }
        exact.or(fallback).map(|(_, cap)| cap)
    }

    /// Returns the most recent press/down serial (pointer button press, touch-down, or keyboard
    /// key press) strictly matching `surface`, for `xdg_popup.grab` (never button/key releases
    /// and never serials from another surface).
    #[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    #[doc(hidden)] pub fn latest_popup_grab_for_surface(&self, surface: SurfaceId) -> Option<CapturedSerial> {
        let mut best: Option<(u64, CapturedSerial)> = None;
        let consider = |slot: &mut Option<(u64, CapturedSerial)>, order: u64, cap: CapturedSerial| {
            if slot.is_none_or(|(b, _)| order > b) {
                *slot = Some((order, cap));
            }
        };
        for (&seat, info) in &self.seats {
            if let Some(p) = info.pointer_press
                && p.surface == Some(surface)
            {
                consider(&mut best, p.order, CapturedSerial { seat, serial: p.serial, kind: InputKind::Pointer });
            }
            if let Some(t) = info.last_touch_press
                && t.surface == Some(surface)
            {
                consider(&mut best, t.order, CapturedSerial { seat, serial: t.serial, kind: InputKind::Touch });
            }
            if let Some(k) = info.keyboard_press
                && k.surface == Some(surface)
            {
                consider(&mut best, k.order, CapturedSerial { seat, serial: k.serial, kind: InputKind::Keyboard });
            }
        }
        best.map(|(_, cap)| cap)
    }

    #[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    fn latest_entry(&self, pick: impl Fn(&SeatSerials) -> Option<InputEntry>) -> Option<CapturedSerial> {
        let mut best: Option<(u64, CapturedSerial)> = None;
        for (&seat, info) in &self.seats {
            if let Some(entry) = pick(info) {
                let cap = CapturedSerial { seat, serial: entry.serial, kind: entry.kind };
                if best.is_none_or(|(b, _)| entry.order > b) {
                    best = Some((entry.order, cap));
                }
            }
        }
        best.map(|(_, cap)| cap)
    }

    /// Returns the most recent press/down serial across all seats (falling back to
    /// [`Self::latest_input`] when no press is recorded), for selection requests such as `set_selection`.
    #[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    #[doc(hidden)] pub fn latest_selection(&self) -> Option<CapturedSerial> {
        self.latest_entry(|info| info.last_press).or_else(|| self.latest_input())
    }

    /// Returns the most recent input serial across all seats (pointer press/release, keyboard
    /// press/release, or touch down).
    #[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    #[doc(hidden)] pub fn latest_input(&self) -> Option<CapturedSerial> {
        self.latest_entry(|info| info.last_input)
    }

    /// Returns the most recent input serial across all seats together with the source `wl_surface`
    /// where the input occurred, for requesting an `xdg_activation_v1` token.
    #[doc(hidden)] pub fn latest_activation_input(&self) -> Option<crate::platform::wayland::activation::InputContext> {
        let mut best: Option<(u64, crate::platform::wayland::activation::InputContext)> = None;
        for (&seat, info) in &self.seats {
            if let Some(entry) = info.last_input {
                let ctx = crate::platform::wayland::activation::InputContext {
                    seat,
                    serial: entry.serial,
                    source_surface: entry.surface,
                };
                if best.is_none_or(|(b, _)| entry.order > b) {
                    best = Some((entry.order, ctx));
                }
            }
        }
        best.map(|(_, ctx)| ctx)
    }

    /// Drains already-read buffered events from `pending` into `self` without reading the socket
    /// or blocking, then returns the latest drag-start press serial for `surface`.
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn drain_pending_and_read(
        &mut self,
        surface: SurfaceId,
        pending: impl IntoIterator<Item = SerialEvent>,
    ) -> Option<CapturedSerial> {
        for ev in pending {
            let _ = step(self, ev);
        }
        self.latest_for_surface(surface)
    }
}

#[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
fn clear_entries(info: &mut SeatSerials, pred: impl Fn(InputEntry) -> bool) {
    if info.last_press.is_some_and(&pred) {
        info.last_press = None;
    }
    if info.last_input.is_some_and(pred) {
        info.last_input = None;
    }
}

/// Advances `state` by `event` and returns proxy creation/release effects.
#[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn step(state: &mut SerialState, event: SerialEvent) -> Vec<SerialEffect> {
    let mut effects = Vec::new();
    match event {
        SerialEvent::SeatAdded { seat } => {
            state.seats.entry(seat).or_default();
        }
        SerialEvent::SeatRemoved { seat } => {
            if let Some(info) = state.seats.remove(&seat) {
                if info.has_pointer {
                    effects.push(SerialEffect::ReleasePointer { seat });
                }
                if info.has_touch {
                    effects.push(SerialEffect::ReleaseTouch { seat });
                }
                if info.has_keyboard {
                    effects.push(SerialEffect::ReleaseKeyboard { seat });
                }
            }
        }
        SerialEvent::Capabilities { seat, pointer, touch, keyboard } => {
            let info = state.seats.entry(seat).or_default();
            if pointer && !info.has_pointer {
                info.has_pointer = true;
                effects.push(SerialEffect::GetPointer { seat });
            } else if !pointer && info.has_pointer {
                info.has_pointer = false;
                info.pointer_focus = None;
                info.pointer_press = None;
                clear_entries(info, |e| e.kind == InputKind::Pointer);
                effects.push(SerialEffect::ReleasePointer { seat });
            }
            if touch && !info.has_touch {
                info.has_touch = true;
                effects.push(SerialEffect::GetTouch { seat });
            } else if !touch && info.has_touch {
                info.has_touch = false;
                info.last_touch_press = None;
                clear_entries(info, |e| e.kind == InputKind::Touch);
                effects.push(SerialEffect::ReleaseTouch { seat });
            }
            if keyboard && !info.has_keyboard {
                info.has_keyboard = true;
                effects.push(SerialEffect::GetKeyboard { seat });
            } else if !keyboard && info.has_keyboard {
                info.has_keyboard = false;
                info.keyboard_focus = None;
                info.keyboard_press = None;
                clear_entries(info, |e| e.kind == InputKind::Keyboard);
                effects.push(SerialEffect::ReleaseKeyboard { seat });
            }
        }
        SerialEvent::PointerEnter { seat, surface } => {
            let info = state.seats.entry(seat).or_default();
            clear_entries(info, |e| e.kind == InputKind::Pointer && e.surface != Some(surface));
            info.pointer_focus = Some(surface);
        }
        SerialEvent::PointerLeave { seat, surface } => {
            if let Some(info) = state.seats.get_mut(&seat) {
                if info.pointer_focus == Some(surface) {
                    info.pointer_focus = None;
                }
                clear_entries(info, |e| {
                    e.kind == InputKind::Pointer && (e.surface == Some(surface) || e.surface.is_none())
                });
            }
        }
        SerialEvent::PointerButton { seat, serial, pressed } => {
            let order = state.bump_order();
            let info = state.seats.entry(seat).or_default();
            let entry = InputEntry {
                surface: info.pointer_focus,
                serial,
                kind: InputKind::Pointer,
                order,
            };
            info.last_input = Some(entry);
            if pressed {
                info.last_press = Some(entry);
                info.pointer_press = Some(PressEntry {
                    surface: info.pointer_focus,
                    serial,
                    order,
                });
            }
        }
        SerialEvent::TouchDown { seat, surface, id: _, serial } => {
            let order = state.bump_order();
            let info = state.seats.entry(seat).or_default();
            let entry = InputEntry {
                surface: Some(surface),
                serial,
                kind: InputKind::Touch,
                order,
            };
            info.last_touch_press = Some(PressEntry { surface: Some(surface), serial, order });
            info.last_press = Some(entry);
            info.last_input = Some(entry);
        }
        // Only the latest touch-down serial is kept (for `wl_data_device.start_drag`), so a
        // lifted or cancelled finger has nothing to clear: tracking every live touch `id` would
        // let a peer that never lifts grow an unbounded map.
        SerialEvent::TouchUp { .. } | SerialEvent::TouchCancel { .. } => {}
        SerialEvent::KeyboardEnter { seat, surface } => {
            let info = state.seats.entry(seat).or_default();
            clear_entries(info, |e| e.kind == InputKind::Keyboard && e.surface != Some(surface));
            info.keyboard_focus = Some(surface);
        }
        SerialEvent::KeyboardLeave { seat, surface } => {
            if let Some(info) = state.seats.get_mut(&seat) {
                if info.keyboard_focus == Some(surface) {
                    info.keyboard_focus = None;
                }
                if info.keyboard_press.is_some_and(|k| k.surface == Some(surface) || k.surface.is_none()) {
                    info.keyboard_press = None;
                }
                clear_entries(info, |e| {
                    e.kind == InputKind::Keyboard && (e.surface == Some(surface) || e.surface.is_none())
                });
            }
        }
        SerialEvent::KeyboardKey { seat, serial, pressed } => {
            let order = state.bump_order();
            let info = state.seats.entry(seat).or_default();
            let entry = InputEntry {
                surface: info.keyboard_focus,
                serial,
                kind: InputKind::Keyboard,
                order,
            };
            info.last_input = Some(entry);
            if pressed {
                info.last_press = Some(entry);
                info.keyboard_press = Some(PressEntry {
                    surface: info.keyboard_focus,
                    serial,
                    order,
                });
            }
        }
        SerialEvent::WindowFocusLost { surface } => {
            for info in state.seats.values_mut() {
                if info.keyboard_focus == Some(surface) {
                    info.keyboard_focus = None;
                }
                if info.keyboard_press.is_some_and(|k| k.surface == Some(surface) || k.surface.is_none()) {
                    info.keyboard_press = None;
                }
                clear_entries(info, |e| {
                    e.kind == InputKind::Keyboard && (e.surface == Some(surface) || e.surface.is_none())
                });
            }
        }
        SerialEvent::SurfaceDestroyed { surface } => {
            for info in state.seats.values_mut() {
                if info.pointer_focus == Some(surface) {
                    info.pointer_focus = None;
                }
                if info.keyboard_focus == Some(surface) {
                    info.keyboard_focus = None;
                }
                if info.pointer_press.is_some_and(|p| p.surface == Some(surface)) {
                    info.pointer_press = None;
                }
                if info.last_touch_press.is_some_and(|t| t.surface == Some(surface)) {
                    info.last_touch_press = None;
                }
                if info.keyboard_press.is_some_and(|k| k.surface == Some(surface)) {
                    info.keyboard_press = None;
                }
                clear_entries(info, |e| e.surface == Some(surface));
            }
        }
    }
    effects
}

#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[doc(hidden)] pub mod wire;
