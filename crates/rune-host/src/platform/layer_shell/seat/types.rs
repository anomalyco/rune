//! Shared types, per-seat state, and per-surface inbox slots for the layer-shell seat router.

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use rune_core::fx::{FxHashMap, FxHashSet};
#[cfg(any(test, feature = "test-hooks"))]
use rune_wayland::Proxy;
use rune_wayland::protocol::wl_keyboard::WlKeyboard;
use rune_wayland::protocol::wl_pointer::WlPointer;
use rune_wayland::protocol::wl_seat::{Capability, WlSeat};
use rune_wayland::protocol::wl_surface::WlSurface;
use rune_wayland::protocol::wl_touch::WlTouch;
use rune_wayland::wp::cursor_shape::v1::client::wp_cursor_shape_device_v1::WpCursorShapeDeviceV1;
use rune_wayland::wp::cursor_shape::v1::client::wp_cursor_shape_manager_v1::WpCursorShapeManagerV1;
use rune_wayland::wp::pointer_gestures::zv1::client::zwp_pointer_gesture_pinch_v1::ZwpPointerGesturePinchV1;
use rune_wayland::wp::pointer_gestures::zv1::client::zwp_pointer_gestures_v1::ZwpPointerGesturesV1;
use rune_wayland::wp::tablet::zv2::client::zwp_tablet_manager_v2::ZwpTabletManagerV2;
use rune_wayland::wp::text_input::zv3::client::zwp_text_input_manager_v3::ZwpTextInputManagerV3;
use rune_wayland::wp::text_input::zv3::client::zwp_text_input_v3::ZwpTextInputV3;

use crate::platform::layer_shell_machine::{keyboard, pointer};

/// Opaque registration handle identifying one [`super::super::LayerSurface`] inside [`super::SeatRouter`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[doc(hidden)] pub struct SurfaceToken(pub(crate) u64);

/// User data tag storing the registry `global_name` of a shared `wl_seat` and its child devices.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[doc(hidden)] pub struct SeatGlobal(#[doc(hidden)] pub u32);

/// Seat-related `wl_registry` updates recorded by `GlobalsState` and applied in FIFO order to
/// [`super::SeatRouter`] without holding `seats` while locking `inner`.
#[derive(Debug)]
#[doc(hidden)] pub enum SeatRegistryEvent {
    Bound { name: u32, seat: WlSeat },
    Removed { name: u32 },
    ClearCursorShapes,
    ClearPointerGestures,
    ClearTabletManager,
    ClearTextInputManager,
}

/// Optional protocol managers fetched from `SharedGlobals` before locking `seats`.
#[derive(Default)]
#[doc(hidden)] pub struct SeatManagers {
    pub(crate) cursor_shapes: Option<WpCursorShapeManagerV1>,
    pub(crate) pointer_gestures: Option<ZwpPointerGesturesV1>,
    pub(crate) tablet_manager: Option<ZwpTabletManagerV2>,
    pub(crate) text_input: Option<ZwpTextInputManagerV3>,
}

/// `wl_keyboard.key` state forwarded across the thread-safe inbox.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum KeyPressState {
    Pressed,
    Released,
    Repeated,
}

/// Whether a routed pointer event targets the overlay surface or an outside-press catcher.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum PointerTarget {
    Overlay,
    Catcher(u32),
}

/// Thread-safe input event routed from a shared `wl_seat` to one registered `LayerSurface`.
#[derive(Clone, Debug)]
#[doc(hidden)] pub enum RoutedSeatEvent {
    PointerTelemetry(Option<crate::el::PointerTelemetry>),
    PointerEnterOverlay { seat: u32, serial: u32, x: f32, y: f32 },
    PointerEnterCatcher { seat: u32, output: u32, x: f32, y: f32 },
    PointerMotion { seat: u32, target: PointerTarget, x: f32, y: f32 },
    PointerLeaveOverlay { seat: u32 },
    PointerLeaveCatcher { seat: u32, output: u32 },
    PointerButton { seat: u32, target: PointerTarget, serial: u32, button: u32, pressed: bool },
    PointerAxis { seat: u32, axis: pointer::Axis, value: f64, framed: bool },
    PointerAxisSource { seat: u32, source: pointer::AxisSource },
    PointerAxisDiscrete { seat: u32, axis: pointer::Axis, discrete: i32 },
    PointerAxisValue120 { seat: u32, axis: pointer::Axis, value120: i32 },
    PointerAxisStop { seat: u32, axis: pointer::Axis },
    PointerFrame { seat: u32 },
    PointerGone { seat: u32, reset_dnd: bool },
    PinchBegin,
    PinchUpdate { scale: f64, rotation_cw_deg: f64 },
    PinchEnd { cancelled: bool },
    PinchReset,
    TouchDownOverlay { seat: u32, serial: u32, id: i32, x: f32, y: f32 },
    TouchDownCatcher { seat: u32, output: u32, id: i32, x: f32, y: f32 },
    TouchMotion { seat: u32, id: i32, x: f32, y: f32 },
    TouchUp { seat: u32, id: i32 },
    TouchCancel { seat: u32 },
    TouchGone { seat: u32, reset_dnd: bool },
    KeyboardKeymap { seat: u32, map: Arc<str> },
    KeyboardModifiers { seat: u32, mods: keyboard::ModState },
    KeyboardRepeatInfo { seat: u32, rate: i32, delay_ms: i32 },
    KeyboardEnter { seat: u32, serial: u32, ours: bool, keys: Vec<u32> },
    KeyboardLeave { seat: u32 },
    KeyboardKey { seat: u32, serial: u32, key: u32, state: KeyPressState },
    KeyboardGone { seat: u32, remaining_keyboard: bool },
    TextInputEnter { seat: u32 },
    TextInputLeave { seat: u32 },
    TextInputPreedit { text: Option<String>, cursor_begin: i32, cursor_end: i32 },
    TextInputCommit { text: Option<String> },
    TextInputDone,
    TextInputGone { seat: u32 },
}

/// Snapshot of bound child device protocol IDs on one shared `wl_seat` (tests only).
#[cfg(any(test, feature = "test-hooks"))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct SeatDeviceIds {
    #[doc(hidden)] pub seat: u32,
    #[doc(hidden)] pub pointer: Option<u32>,
    #[doc(hidden)] pub keyboard: Option<u32>,
    #[doc(hidden)] pub touch: Option<u32>,
    #[doc(hidden)] pub pinch_gesture: Option<u32>,
    #[doc(hidden)] pub tablet_seat: Option<u32>,
    #[doc(hidden)] pub text_input: Option<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SurfaceTargetKind {
    Overlay,
    Catcher(u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct SurfaceTarget {
    pub(super) token: SurfaceToken,
    pub(super) kind: SurfaceTargetKind,
}

pub(super) struct SurfaceOwner {
    pub(super) surface: WlSurface,
    pub(super) target: SurfaceTarget,
}

pub(super) struct SurfaceSlot {
    pub(super) main_surface: WlSurface,
    pub(super) main_id: u32,
    pub(super) catchers: Vec<(u32, WlSurface, u32)>,
    pub(super) want_overlay_pointer: bool,
    pub(super) want_catcher_pointer: bool,
    pub(super) want_keys: bool,
    pub(super) pending: Arc<AtomicBool>,
    pub(super) inbox: VecDeque<RoutedSeatEvent>,
}

impl SurfaceSlot {
    pub(super) fn push(&mut self, event: RoutedSeatEvent) {
        self.inbox.push_back(event);
        self.pending.store(true, Ordering::Release);
    }

    pub(super) fn need_pointer(&self) -> bool {
        self.want_overlay_pointer || self.want_catcher_pointer
    }
}

#[derive(Clone, Copy)]
pub(super) struct SeatDemand {
    pub(super) pointer: bool,
    pub(super) overlay_pointer: bool,
    pub(super) keys: bool,
}

pub(super) struct SeatSlot {
    pub(super) seat: WlSeat,
    pub(super) capabilities: Option<Capability>,
    pub(super) pointer: Option<WlPointer>,
    pub(super) shape: Option<WpCursorShapeDeviceV1>,
    pub(super) pinch_gesture: Option<ZwpPointerGesturePinchV1>,
    pub(super) touch: Option<WlTouch>,
    pub(super) tablet_seat: Option<super::tablet::TabletSeatSlot>,
    pub(super) keyboard: Option<WlKeyboard>,
    pub(super) text_input: Option<ZwpTextInputV3>,
    pub(super) pointer_focus: Option<(SurfaceTarget, u32)>,
    pub(super) pinch_focus: Option<SurfaceToken>,
    pub(super) touch_owners: FxHashMap<i32, SurfaceTarget>,
    pub(super) keyboard_focus: Option<SurfaceToken>,
    pub(super) keyboard_notified: FxHashSet<SurfaceToken>,
    pub(super) keymap_src: Option<Arc<str>>,
    pub(super) mod_state: Option<keyboard::ModState>,
    pub(super) repeat_info: Option<(i32, i32)>,
    pub(super) text_input_surface: Option<SurfaceToken>,
    pub(super) text_input_enabled: bool,
}

impl SeatSlot {
    pub(super) fn new(seat: WlSeat) -> Self {
        Self {
            seat,
            capabilities: None,
            pointer: None,
            shape: None,
            pinch_gesture: None,
            touch: None,
            tablet_seat: None,
            keyboard: None,
            text_input: None,
            pointer_focus: None,
            pinch_focus: None,
            touch_owners: FxHashMap::default(),
            keyboard_focus: None,
            keyboard_notified: FxHashSet::default(),
            keymap_src: None,
            mod_state: None,
            repeat_info: None,
            text_input_surface: None,
            text_input_enabled: false,
        }
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub(super) fn device_ids(&self) -> SeatDeviceIds {
        SeatDeviceIds {
            seat: self.seat.id().protocol_id(),
            pointer: self.pointer.as_ref().map(|p| p.id().protocol_id()),
            keyboard: self.keyboard.as_ref().map(|k| k.id().protocol_id()),
            touch: self.touch.as_ref().map(|t| t.id().protocol_id()),
            pinch_gesture: self.pinch_gesture.as_ref().map(|p| p.id().protocol_id()),
            tablet_seat: self.tablet_seat.as_ref().map(super::tablet::TabletSeatSlot::protocol_id),
            text_input: self.text_input.as_ref().map(|t| t.id().protocol_id()),
        }
    }
}
