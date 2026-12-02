//! A Wayland layer-shell surface for overlays: `zwlr_layer_shell_v1` on winit's own display
//! connection, in a private event queue with its own seat. The surface reserves no space;
//! input regions and the rendered buffer share a commit. Global pointer observation and
//! capture exclusion are unavailable. wgpu draws through the raw `wl_surface`.

use std::os::fd::{OwnedFd, RawFd};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use winit::raw_window_handle::{RawDisplayHandle, RawWindowHandle, WaylandDisplayHandle, WaylandWindowHandle};
use wayland_client::protocol::wl_callback::{self, WlCallback};
use wayland_client::protocol::wl_region::WlRegion;
use wayland_client::protocol::wl_surface::{self, WlSurface};
use wayland_client::protocol::{wl_seat::{self, WlSeat}, wl_pointer::{self, WlPointer}, wl_keyboard::{self, WlKeyboard}, wl_touch::{self, WlTouch}};
use wayland_client::{Connection, Dispatch, DispatchError, EventQueue, Proxy, QueueHandle};
use wayland_protocols::wp::cursor_shape::v1::client::wp_cursor_shape_device_v1::{Shape, WpCursorShapeDeviceV1};
use wayland_protocols::wp::cursor_shape::v1::client::wp_cursor_shape_manager_v1::WpCursorShapeManagerV1;
use wayland_protocols::wp::fractional_scale::v1::client::wp_fractional_scale_v1::{self, WpFractionalScaleV1};
use wayland_protocols::wp::idle_inhibit::zv1::client::zwp_idle_inhibitor_v1::ZwpIdleInhibitorV1;
use wayland_protocols::wp::pointer_gestures::zv1::client::zwp_pointer_gesture_pinch_v1::{self, ZwpPointerGesturePinchV1};
use wayland_protocols::wp::pointer_gestures::zv1::client::zwp_pointer_gestures_v1::ZwpPointerGesturesV1;
use wayland_protocols::wp::text_input::zv3::client::zwp_text_input_v3::ZwpTextInputV3;
use wayland_protocols::wp::viewporter::client::wp_viewport::WpViewport;
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_shell_v1::Layer;
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::{self, Anchor, KeyboardInteractivity, ZwlrLayerSurfaceV1};

use super::layer_shell_machine::{activation as activation_machine, connection, frame_callback, idle_inhibit as idle_inhibit_machine, key_watchdog, keyboard, output as output_machine, outside as outside_machine, pinch, placement as placement_machine, pointer, readiness::{self, CloseKind}, repeat, scale as scale_machine, text_input as text_input_machine, touch};
use crate::overlay::Placement;
use crate::runtime::Waker;
use crate::{OverlayInput, OverlayOptions, OverlayPlacement};

mod activation;
mod compose;
mod dead;
mod devices;
mod dnd;
mod globals;
mod keymap;
mod outside;
mod role;
mod surface;
mod sync;
mod text_input;
pub(crate) use activation::PendingActivationToken;
pub(crate) use dead::classify_turn_error;
pub(crate) use dead::display_error;
pub(crate) use globals::{SharedGlobals, SharedGlobalsHandle};
pub(crate) use sync::{HideSync, SyncPoll};

pub(crate) enum Input {
    Move(f32, f32), Leave, Cancel, Button(bool), Secondary(bool), ExtraButton(crate::PointerButton, bool),
    Wheel(crate::input::host_events::WheelInput),
    Pinch { delta: f64, phase: crate::GesturePhase },
    Rotate { degrees: f32, phase: crate::GesturePhase },
    Focus(bool), Key(crate::KeyEvent), KeyRepeat(crate::KeyEvent), KeyUp(crate::KeyEvent),
    Physical(crate::PhysicalInput, Option<crate::KeyEvent>, Option<crate::Modifier>),
    KeyModifierState(crate::KeyModifierState),
    Ime(crate::Ime),
    OutsidePress(crate::PointerButton),
    FileDrop(crate::window::FileStep),
}

/// Which surface on this private seat the pointer currently occupies: the overlay's own
/// surface (with its enter serial and cursor), the outside-press catcher surface, or neither.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Over {
    #[default]
    Outside,
    Overlay { serial: u32, cursor: Option<crate::el::Cursor> },
    Catcher,
}

impl Over {
    fn inside_overlay(self) -> bool { matches!(self, Over::Overlay { .. }) }
    fn inside_catcher(self) -> bool { matches!(self, Over::Catcher) }
}

/// User data tag for the `wl_display.sync` callback sent after `zwlr_layer_surface_v1.closed`
/// to tell whether the surface's `wl_output` went away before the sync was answered.
struct CloseSync;

/// Wire lifecycle of the post-`closed` `wl_display.sync` callback within `State`.
#[derive(Default)]
enum CloseSyncState {
    #[default]
    Idle,
    /// Waiting for `wl_callback.done` on this proxy.
    Pending(WlCallback),
    /// `wl_callback.done` arrived in this turn's `dispatch_pending`; `turn` finalizes
    /// `CloseSyncDone` after reconciling any `wl_registry.global_remove` from the same read.
    Answered,
}

impl CloseSyncState {
    #[cfg(test)]
    fn as_ref(&self) -> Option<&WlCallback> {
        match self {
            Self::Pending(cb) => Some(cb),
            Self::Idle | Self::Answered => None,
        }
    }
}

#[derive(Default)]
pub(in crate::platform) struct State {
    /// How far the compositor has got with the surface: its first configure is what makes it
    /// drawable, and closing it is final once confirmed by a sync or output removal.
    readiness: readiness::State,
    /// Post-`zwlr_layer_surface_v1.closed` `wl_display.sync` callback state.
    close_sync: CloseSyncState,
    /// Which `wl_output` global name this surface belongs to (pinned or following enter/leave).
    output: output_machine::SurfaceOutput,
    /// Bounded `(wl_output protocol_id, global_name)` fallback shared with `SharedGlobals` so
    /// `wl_surface.enter` / `leave` still resolves an output a peer surface just released.
    released_outputs: Option<Arc<globals::ReleasedOutputs>>,
    /// Tracks whether the compositor has answered the last presented frame's `wl_surface.frame`
    /// callback so the overlay never blocks in Mesa's FIFO wait when the surface isn't painted.
    frame: frame_callback::State,
    /// Pending `wl_surface.frame` callback proxy, kept so it can be destroyed on replacement,
    /// close, or drop instead of retaining a `QueueHandle` reference to the event queue.
    frame_callback: Option<(u64, WlCallback)>,
    input: Vec<Input>,
    surface: Option<WlSurface>,
    over: Over,
    keyboard_focus: keyboard::FocusState,
    want_overlay_pointer: bool,
    want_catcher_pointer: bool,
    want_keys: bool,
    capabilities: Option<wl_seat::Capability>,
    pointer: Option<WlPointer>,
    pointer_axis: pointer::State,
    /// A finger on the surface acts as the primary button, so a tap is a click.
    touch: Option<WlTouch>,
    finger: touch::State,
    /// `wp_cursor_shape_manager_v1` when the compositor has it, and its device for `pointer`.
    shapes: Option<WpCursorShapeManagerV1>,
    shape: Option<WpCursorShapeDeviceV1>,
    /// `zwp_pointer_gestures_v1` when the compositor has it, its pinch proxy, and pinch state.
    pointer_gestures: Option<ZwpPointerGesturesV1>,
    pinch_gesture: Option<ZwpPointerGesturePinchV1>,
    pinch: pinch::State,
    keyboard: Option<WlKeyboard>,
    xkb: Option<xkbcommon::xkb::State>,
    xkb_mod_masks: crate::input::xkb_mods::ResolvedModMasks,
    compose: compose::Slot,
    escape_cancel: crate::input::dead_key::State,
    mod_state: Option<keyboard::ModState>,
    repeat_seq: crate::machine::Seq,
    repeat: repeat::State,
    text_input: Option<ZwpTextInputV3>,
    text_input_state: text_input_machine::State,
    idle_inhibit: idle_inhibit_machine::State,
    idle_inhibitor: Option<ZwpIdleInhibitorV1>,
    scale: scale_machine::State,
    fractional_scale: Option<WpFractionalScaleV1>,
    viewport: Option<WpViewport>,
    catcher: outside::CatcherState,
    /// The serial of the user's last key, pointer button, touch press, or keyboard focus enter on
    /// the surface, which an activation token request presents as proof of interaction.
    input_serial: activation_machine::InputSerial,
    /// Per-surface `wl_data_device` / `wl_data_offer` / `wl_data_source` drag-and-drop state.
    dnd: dnd::DndState,
    /// Pointer-tracker display key (`wl_display` address) for recording last pointer positions.
    display_key: usize,
    /// Known top-left origin of this layer surface in output-local logical points.
    surface_origin: Option<(f32, f32)>,
    /// Last pointer/touch logical position while over the overlay surface, for `wl_surface.enter`.
    last_pointer_local: Option<(f32, f32)>,
    /// Last pointer/touch logical position while over the full-output outside catcher surface.
    last_catcher_local: Option<(f32, f32)>,
    /// Shared session-lock liveness flag for `ext_session_lock_surface_v1` surfaces.
    lock_alive: Option<Arc<AtomicBool>>,
    /// Shared session-lock coordinator for `ext_session_lock_surface_v1` surfaces.
    lock_shared: Option<Arc<crate::platform::session_lock::SharedSessionLock>>,
    /// Surface id inside `SharedSessionLock`, when this surface holds a session-lock role.
    lock_surface_id: Option<u64>,
    /// True once `ext_session_lock_surface_v1.configure` was received and acked.
    lock_configured: bool,
}

impl Dispatch<WlSeat, ()> for State {
    fn event(state: &mut Self, seat: &WlSeat, event: wl_seat::Event, _: &(), _: &Connection, qh: &QueueHandle<Self>) {
        if let wl_seat::Event::Capabilities { capabilities: wayland_client::WEnum::Value(caps) } = event {
            state.capabilities = Some(caps);
            state.update_seat(seat, qh);
        }
    }
}
impl State {
    fn step_readiness(&mut self, event: readiness::Event, conn: &Connection, qh: &QueueHandle<Self>) {
        for effect in readiness::step(&mut self.readiness, event) {
            let readiness::Effect::SendCloseSync = effect;
            if let CloseSyncState::Pending(prev) = std::mem::take(&mut self.close_sync) {
                conn.backend().destroy_object(&prev.id()).ok();
            }
            self.close_sync = CloseSyncState::Pending(conn.display().sync(qh, CloseSync));
        }
        if self.readiness.closing() || self.readiness.closed() {
            self.end_idle_inhibit();
            frame_callback::step(&mut self.frame, frame_callback::Event::Reset);
            if let Some((_, cb)) = self.frame_callback.take() {
                conn.backend().destroy_object(&cb.id()).ok();
            }
            self.step_repeat(repeat::Event::Stop);
            self.reset_compose();
        }
        if self.readiness.closed() {
            if let CloseSyncState::Pending(cb) = std::mem::take(&mut self.close_sync) {
                conn.backend().destroy_object(&cb.id()).ok();
            } else {
                self.close_sync = CloseSyncState::Idle;
            }
        }
    }

    fn resolve_output_name(&self, output: &wayland_client::protocol::wl_output::WlOutput) -> Option<u32> {
        if let Some(globals::OutputGlobal(name)) = output.data::<globals::OutputGlobal>() {
            return Some(*name);
        }
        if output.is_alive() {
            // Live foreign `WlOutput` (for example winit's own binding on the shared `wl_display`,
            // even after `wl_display.delete_id` reuses an earlier client protocol id).
            return None;
        }
        self.released_outputs.as_ref()?.lookup(output.id().protocol_id())
    }

    fn reconcile_output(&mut self, globals: &globals::SharedGlobals, qh: &QueueHandle<Self>) {
        if !self.readiness.closed()
            && self.output.reconcile_live_outputs(|id| globals.has_output(id))
        {
            self.step_readiness(readiness::Event::OutputRemoved, globals.conn(), qh);
        }
    }

    fn step_keyboard_focus(&mut self, event: keyboard::FocusEvent) {
        for effect in keyboard::step(&mut self.keyboard_focus, event) {
            let keyboard::FocusEffect::Focus(focused) = effect;
            self.input.push(Input::Focus(focused));
        }
    }

    fn step_repeat(&mut self, event: repeat::Event) {
        let _ = repeat::step(&mut self.repeat_seq, &mut self.repeat, event);
    }

    fn reset_compose(&mut self) {
        self.compose.reset();
        self.escape_cancel.reset();
    }

    fn step_scale_event(&mut self, event: scale_machine::Event, conn: &Connection, qh: &QueueHandle<Self>) {
        for effect in scale_machine::step(&mut self.scale, event) {
            if let scale_machine::Effect::ReportScale(scale) = effect {
                self.step_readiness(readiness::Event::Scale(scale), conn, qh);
            }
        }
    }

    fn end_idle_inhibit(&mut self) -> bool {
        let mut destroyed = false;
        for effect in idle_inhibit_machine::step(&mut self.idle_inhibit, idle_inhibit_machine::Event::End) {
            if effect == idle_inhibit_machine::Effect::Destroy
                && let Some(inhibitor) = self.idle_inhibitor.take()
            {
                inhibitor.destroy();
                destroyed = true;
            }
        }
        destroyed
    }

    fn step_pointer(&mut self, event: pointer::Event) {
        for effect in pointer::step(&mut self.pointer_axis, event) {
            let pointer::Effect::Wheel(wheel) = effect;
            self.input.push(Input::Wheel(wheel));
        }
    }

    fn step_pinch(&mut self, event: pinch::Event) {
        for effect in pinch::step(&mut self.pinch, event) {
            match effect {
                pinch::Effect::Pinch { delta, phase } => self.input.push(Input::Pinch { delta, phase }),
                pinch::Effect::Rotate { degrees, phase } => self.input.push(Input::Rotate { degrees, phase }),
            }
        }
    }

    fn record_overlay_pointer(&mut self, sx: f32, sy: f32) {
        self.last_pointer_local = Some((sx, sy));
        self.last_catcher_local = None;
        if let Some(output_id) = self.output.current() {
            let pos = self.surface_origin.map_or((sx, sy), |(ox, oy)| (ox + sx, oy + sy));
            crate::platform::wayland::pointer::record_pointer_motion(self.display_key, output_id, pos);
        }
    }

    fn record_catcher_pointer(&mut self, sx: f32, sy: f32) {
        self.last_catcher_local = Some((sx, sy));
        self.last_pointer_local = None;
        if let Some(output_id) = self.output.current() {
            crate::platform::wayland::pointer::record_pointer_motion(self.display_key, output_id, (sx, sy));
        }
    }

    fn flush_pointer_frame(&mut self, framed: bool) {
        let masks = self.xkb_mod_masks;
        let mods = self.xkb.as_ref().map_or_else(crate::Mods::default, |xkb| key_mods(xkb, masks));
        self.step_pointer(pointer::Event::Frame { mods, framed });
    }
    fn emit_key(&mut self, key: u32, pressed: bool, repeat: bool) {
        use winit::platform::scancode::PhysicalKeyExtScancode;
        // A wire key that overflows XKB's offset (`u32::MAX - 7..=u32::MAX`) is dropped here, so
        // nothing below can wrap onto keycode 7 or panic on the addition.
        let Some(keycode) = keyboard::xkb_keycode(key) else { return };
        let Some(xkb) = &self.xkb else { return };
        let masks = self.xkb_mod_masks;
        let physical = match crate::PhysicalKeyCode::from_scancode(key) {
            winit::keyboard::PhysicalKey::Code(code) => Some(code),
            _ => None,
        };
        let mods = key_mods(xkb, masks);
        let compose_action = keyboard::compose_action(pressed, repeat, mods);
        let (text, fallback, logical_modifier) = key_event(xkb, masks, self.compose.for_key(compose_action), &mut self.escape_cancel, keycode, physical, pressed, repeat);
        self.input.push(Input::KeyModifierState(key_modifier_state(xkb, masks)));
        if let Some(code) = physical {
            let consumed_mods = crate::window::consumed_from(false, mods, text.as_deref(), unmodified_text(xkb, keycode).as_deref());
            self.input.push(Input::Physical(
                crate::PhysicalInput::Key { key: code, mods, pressed, repeat, text, consumed_mods },
                fallback,
                logical_modifier,
            ));
        } else if let Some(key) = fallback {
            self.input.push(match (pressed, repeat) {
                (true, true) => Input::KeyRepeat(key),
                (true, false) => Input::Key(key),
                (false, _) => Input::KeyUp(key),
            });
        }
    }

    fn fire_repeat(&mut self, attempt: crate::machine::Attempt, now: crate::time::Instant) {
        for effect in repeat::step(&mut self.repeat_seq, &mut self.repeat, repeat::Event::Due { attempt, now }) {
            match effect {
                repeat::Effect::Repeat { key } => {
                    if self.keyboard_focus.focused() {
                        self.emit_key(key, true, true);
                    }
                }
                repeat::Effect::WakeAt(_) => {}
            }
        }
    }

    fn need_pointer(&self) -> bool {
        self.want_overlay_pointer || self.want_catcher_pointer
    }

    fn update_seat(&mut self, seat: &WlSeat, qh: &QueueHandle<Self>) {
        let caps = self.capabilities.unwrap_or_else(wl_seat::Capability::empty);
        let need_pointer = self.need_pointer();
        let pointer = need_pointer && caps.contains(wl_seat::Capability::Pointer);
        let keyboard = self.want_keys && caps.contains(wl_seat::Capability::Keyboard);
        if pointer && self.pointer.is_none() {
            let p = seat.get_pointer(qh, ());
            if self.want_overlay_pointer {
                self.shape = self.shapes.as_ref().map(|shapes| shapes.get_pointer(&p, qh, ()));
                self.pinch_gesture = self.pointer_gestures.as_ref().map(|pg| pg.get_pinch_gesture(&p, qh, ()));
            }
            self.pointer = Some(p);
        } else if pointer && self.want_overlay_pointer && let Some(p) = &self.pointer {
            if self.shape.is_none() {
                self.shape = self.shapes.as_ref().map(|shapes| shapes.get_pointer(p, qh, ()));
            }
            if self.pinch_gesture.is_none() {
                self.pinch_gesture = self.pointer_gestures.as_ref().map(|pg| pg.get_pinch_gesture(p, qh, ()));
            }
        } else if !self.want_overlay_pointer {
            if let Some(shape) = self.shape.take() { shape.destroy(); }
            if let Some(pg) = self.pinch_gesture.take() {
                self.step_pinch(pinch::Event::Reset);
                pg.destroy();
            }
        }
        let touch = need_pointer && caps.contains(wl_seat::Capability::Touch);
        if touch && self.touch.is_none() { self.touch = Some(seat.get_touch(qh, ())); }
        if keyboard && self.keyboard.is_none() { self.keyboard = Some(seat.get_keyboard(qh, ())); }
        if !pointer && let Some(p) = self.pointer.take() {
            if let Some(pg) = self.pinch_gesture.take() { pg.destroy(); }
            if let Some(shape) = self.shape.take() { shape.destroy(); }
            if p.version() >= 3 { p.release(); } else { destroy_proxy(&p); }
            self.over = Over::Outside;
            self.step_pointer(pointer::Event::Reset);
            self.step_pinch(pinch::Event::Reset);
            self.step_catcher_gesture(outside_machine::GestureEvent::PointerLeave);
        }
        if !touch && let Some(t) = self.touch.take() {
            if t.version() >= 3 { t.release(); } else { destroy_proxy(&t); }
            touch::step(&mut self.finger, touch::Event::Gone);
            self.step_catcher_gesture(outside_machine::GestureEvent::TouchCancel);
        }
        if self.pointer.is_none() && self.touch.is_none() {
            self.dnd.reset_serial();
        }
        if !keyboard && let Some(k) = self.keyboard.take() {
            if k.version() >= 3 { k.release(); } else { destroy_proxy(&k); }
            self.xkb = None;
            self.compose.clear();
            self.escape_cancel.reset();
            self.mod_state = None;
            self.step_repeat(repeat::Event::KeyboardGone);
            self.step_keyboard_focus(keyboard::FocusEvent::KeyboardGone);
        }
    }
}

/// Reads a Wayland `wl_keyboard.keymap` fd from offset `0` without touching the open file
/// description's file offset. Compositors such as Hyprland and niri share one open file
/// description across clients and binds, so sequential `read()` advances the shared offset and
/// leaves later readers at EOF.
fn read_keymap_fd(fd: OwnedFd, size: u32) -> Option<String> {
    use std::os::unix::fs::FileExt;
    let file = std::fs::File::from(fd);
    keyboard::decode_keymap(size, |buf, offset| file.read_exact_at(buf, offset))
}

fn key_mods(state: &xkbcommon::xkb::State, masks: crate::input::xkb_mods::ResolvedModMasks) -> crate::Mods {
    use xkbcommon::xkb;
    let active = |name: &str| state.mod_name_is_active(name, xkb::STATE_MODS_EFFECTIVE);
    let eff = state.serialize_mods(xkb::STATE_MODS_EFFECTIVE);
    crate::input::key_table::mods_from_keys(
        active(xkb::MOD_NAME_SHIFT),
        active(xkb::MOD_NAME_CTRL),
        masks.alt_active(eff),
        masks.super_active(eff),
    )
}

fn key_modifier_state(state: &xkbcommon::xkb::State, masks: crate::input::xkb_mods::ResolvedModMasks) -> crate::KeyModifierState {
    use xkbcommon::xkb;
    let effective = xkb::STATE_MODS_EFFECTIVE;
    let eff = state.serialize_mods(effective);
    let caps_lock = state.mod_name_is_active(xkb::MOD_NAME_CAPS, effective);
    let num_lock = state.mod_name_is_active(xkb::MOD_NAME_NUM, effective);
    let scroll_lock = state.mod_name_is_active("ScrollLock", effective)
        || state.led_name_is_active(xkb::LED_NAME_SCROLL);
    let alt_graph = if state.get_keymap().mod_get_index("LevelThree") != xkb::MOD_INVALID {
        state.mod_name_is_active("LevelThree", effective)
    } else {
        state.mod_name_is_active(xkb::MOD_NAME_ISO_LEVEL3_SHIFT, effective)
    };
    crate::KeyModifierState::default()
        .with_caps_lock(caps_lock)
        .with_num_lock(num_lock)
        .with_scroll_lock(scroll_lock)
        .with_alt_graph(alt_graph)
        .with_hyper(masks.hyper_active(eff))
        .with_xkb_meta(masks.meta_active(eff))
}

/// The text `code` (an XKB keycode, wire key + 8) types in its current layout with no
/// modifiers (its first shift level).
fn unmodified_text(state: &xkbcommon::xkb::State, code: u32) -> Option<String> {
    use xkbcommon::xkb;
    let code = xkb::Keycode::new(code);
    let sym = *state.get_keymap().key_get_syms_by_level(code, state.key_get_layout(code), 0).first()?;
    Some(xkb::keysym_to_utf8(sym)).filter(|t| !t.is_empty() && !t.chars().any(char::is_control))
}

fn feed_compose(compose: &mut xkbcommon::xkb::compose::State, sym: xkbcommon::xkb::Keysym) -> keyboard::ComposeOutcome {
    use xkbcommon::xkb::compose::{FeedResult, Status};
    match compose.feed(sym) {
        FeedResult::Ignored => keyboard::ComposeOutcome::Nothing,
        FeedResult::Accepted => match compose.status() {
            Status::Nothing => keyboard::ComposeOutcome::Nothing,
            Status::Composing => keyboard::ComposeOutcome::Composing,
            Status::Composed => {
                let text = compose.utf8();
                compose.reset();
                keyboard::ComposeOutcome::Composed(text)
            }
            Status::Cancelled => {
                compose.reset();
                keyboard::ComposeOutcome::Cancelled
            }
        },
    }
}

#[allow(clippy::too_many_arguments)]
fn key_event(
    state: &xkbcommon::xkb::State,
    masks: crate::input::xkb_mods::ResolvedModMasks,
    compose: Option<&mut xkbcommon::xkb::compose::State>,
    escape_cancel: &mut crate::input::dead_key::State,
    code: u32,
    physical: Option<crate::PhysicalKeyCode>,
    pressed: bool,
    repeat: bool,
) -> (Option<String>, Option<crate::KeyEvent>, Option<crate::Modifier>) {
    use xkbcommon::xkb;
    let code = xkb::Keycode::new(code);
    let sym = state.key_get_one_sym(code);
    let base_sym = state.get_keymap().key_get_syms_by_level(code, state.key_get_layout(code), 0).first().map(|s| s.raw());
    let mods = key_mods(state, masks);
    let named = named_keysym(sym.raw());
    let logical_modifier = modifier_keysym(sym.raw(), base_sym);
    let is_escape = named == Some(crate::Key::Escape);
    let outcome = match (compose, keyboard::compose_action(pressed, repeat, mods)) {
        (Some(compose), keyboard::ComposeAction::Feed) => feed_compose(compose, sym),
        (Some(compose), keyboard::ComposeAction::ResetAndBypass) => {
            compose.reset();
            keyboard::ComposeOutcome::Nothing
        }
        (_, keyboard::ComposeAction::Bypass) | (None, _) => keyboard::ComposeOutcome::Nothing,
    };
    if matches!(outcome, keyboard::ComposeOutcome::Cancelled) && is_escape {
        escape_cancel.arm_swallow_escape();
        return (None, None, None);
    }
    if escape_cancel.step_escape_swallow(is_escape, pressed, repeat) {
        return (None, None, None);
    }
    let state_utf8 = state.key_get_utf8(code);
    let sym_utf8 = xkb::keysym_to_utf8(sym);
    let text = keyboard::physical_text(pressed, &outcome, &state_utf8, &sym_utf8);
    let logical = keyboard::key_event_with_compose(outcome, named, xkb::keysym_to_utf32(sym), state_utf8, mods, physical);
    (text, logical, logical_modifier)
}

/// Layout-level logical modifier override for an XKB keysym (`ISO_Level3_*` -> `AltGraph`,
/// `Hyper_L/R` -> `HyperLeft/Right`, `Meta_L/R` -> `MetaLeft/Right` unless level 0 is `Alt_L/R`).
fn modifier_keysym(symbol: u32, base_symbol: Option<u32>) -> Option<crate::Modifier> {
    match symbol {
        0xfe03..=0xfe05 => Some(crate::Modifier::AltGraph),
        0xffed => Some(crate::Modifier::HyperLeft),
        0xffee => Some(crate::Modifier::HyperRight),
        0xffe7 => (!matches!(base_symbol, Some(0xffe9 | 0xffea))).then_some(crate::Modifier::MetaLeft),
        0xffe8 => (!matches!(base_symbol, Some(0xffe9 | 0xffea))).then_some(crate::Modifier::MetaRight),
        _ => None,
    }
}

/// The named key an XKB keysym is, or None for one that types (or nothing Rune names).
fn named_keysym(symbol: u32) -> Option<crate::Key> {
    Some(match symbol {
        0xff1b => crate::Key::Escape, 0xff0d | 0xff8d => crate::Key::Enter, 0xff08 => crate::Key::Backspace,
        0xffff | 0xff9f => crate::Key::Delete, 0xff09 | 0xfe20 | 0xff89 => crate::Key::Tab,
        0xff50 | 0xff95 => crate::Key::Home, 0xff57 | 0xff9c => crate::Key::End,
        0xff55 | 0xff9a => crate::Key::PageUp, 0xff56 | 0xff9b => crate::Key::PageDown,
        0xff51 | 0xff96 => crate::Key::Left, 0xff52 | 0xff97 => crate::Key::Up,
        0xff53 | 0xff98 => crate::Key::Right, 0xff54 | 0xff99 => crate::Key::Down,
        0xffbe..=0xffd5 => crate::Key::Function((symbol - 0xffbe + 1) as u8),
        0xff91..=0xff94 => crate::Key::Function((symbol - 0xff91 + 1) as u8),
        0xff67 => crate::Key::ContextMenu,
        0xff63 | 0xff9e => crate::Key::Insert, 0xff61 | 0xff15 => crate::Key::PrintScreen,
        0xffe5 => crate::Key::CapsLock, 0xff7f => crate::Key::NumLock,
        0xff14 => crate::Key::ScrollLock, 0xff7e => crate::Key::ModeChange,
        0xfe08 => crate::Key::GroupNext, 0xff13 | 0xff6b => crate::Key::Pause,
        0x1008_ff14 => crate::Key::Media(crate::MediaKey::Play),
        0x1008_ff31 => crate::Key::Media(crate::MediaKey::Pause),
        0x1008_ff17 => crate::Key::Media(crate::MediaKey::Next),
        0x1008_ff16 => crate::Key::Media(crate::MediaKey::Previous),
        0x1008_ff15 => crate::Key::Media(crate::MediaKey::Stop),
        0x1008_ff97 => crate::Key::Media(crate::MediaKey::FastForward),
        0x1008_ff3e => crate::Key::Media(crate::MediaKey::Rewind),
        0x1008_ff26 => crate::Key::BrowserBack,
        0x1008_ff27 => crate::Key::BrowserForward,
        _ => return None,
    })
}

impl Dispatch<WlRegion, ()> for State {
    fn event(_: &mut Self, _: &WlRegion, _: <WlRegion as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}
impl Dispatch<WpCursorShapeDeviceV1, ()> for State {
    fn event(_: &mut Self, _: &WpCursorShapeDeviceV1, _: <WpCursorShapeDeviceV1 as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}
impl Dispatch<ZwpIdleInhibitorV1, ()> for State {
    fn event(_: &mut Self, _: &ZwpIdleInhibitorV1, _: <ZwpIdleInhibitorV1 as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}
impl Dispatch<WpFractionalScaleV1, ()> for State {
    fn event(state: &mut Self, _: &WpFractionalScaleV1, event: wp_fractional_scale_v1::Event, _: &(), conn: &Connection, qh: &QueueHandle<Self>) {
        if let wp_fractional_scale_v1::Event::PreferredScale { scale } = event {
            state.step_scale_event(scale_machine::Event::PreferredFractional(scale), conn, qh);
        }
    }
}
impl Dispatch<WpViewport, ()> for State {
    fn event(_: &mut Self, _: &WpViewport, _: <WpViewport as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

/// The cursor-shape-v1 shape for `c`, as `os_cursor` maps winit's. An image is the arrow.
fn shape(c: crate::el::Cursor) -> Shape {
    use crate::el::Cursor;
    match c {
        Cursor::Default | Cursor::Hidden | Cursor::Image(_) => Shape::Default,
        Cursor::Pointer => Shape::Pointer,
        Cursor::Text => Shape::Text,
        Cursor::Grab => Shape::Grab,
        Cursor::Grabbing => Shape::Grabbing,
        Cursor::NotAllowed => Shape::NotAllowed,
        Cursor::Move => Shape::Move,
        Cursor::AllScroll => Shape::AllScroll,
        Cursor::ResizeColumn => Shape::ColResize,
        Cursor::ResizeRow => Shape::RowResize,
        Cursor::ResizeEw => Shape::EwResize,
        Cursor::ResizeNs => Shape::NsResize,
        Cursor::ResizeNwse => Shape::NwseResize,
        Cursor::ResizeNesw => Shape::NeswResize,
        Cursor::ResizeN => Shape::NResize,
        Cursor::ResizeE => Shape::EResize,
        Cursor::ResizeS => Shape::SResize,
        Cursor::ResizeW => Shape::WResize,
        Cursor::Alias => Shape::Alias,
        Cursor::Copy => Shape::Copy,
        Cursor::Crosshair => Shape::Crosshair,
        Cursor::Cell => Shape::Cell,
        Cursor::ZoomIn => Shape::ZoomIn,
        Cursor::ZoomOut => Shape::ZoomOut,
        Cursor::Help => Shape::Help,
        Cursor::Progress => Shape::Progress,
        Cursor::Wait => Shape::Wait,
    }
}
impl Dispatch<WlCallback, u64> for State {
    fn event(state: &mut Self, _: &WlCallback, event: wl_callback::Event, id: &u64, _: &Connection, _: &QueueHandle<Self>) {
        if matches!(event, wl_callback::Event::Done { .. }) {
            if state.frame_callback.as_ref().is_some_and(|(pending, _)| pending == id) {
                state.frame_callback = None;
            }
            frame_callback::step(&mut state.frame, frame_callback::Event::Done(*id));
        }
    }
}
impl Dispatch<WlCallback, CloseSync> for State {
    fn event(state: &mut Self, cb: &WlCallback, event: wl_callback::Event, _: &CloseSync, _: &Connection, _: &QueueHandle<Self>) {
        if matches!(event, wl_callback::Event::Done { .. })
            && matches!(&state.close_sync, CloseSyncState::Pending(pending) if pending == cb)
        {
            // `wl_callback.done` is a destructor event; libwayland already destroyed the proxy.
            // Defer `CloseSyncDone` until `turn` reconciles `wl_registry.global_remove` events
            // from this read so an output unplug wins over the sync answer.
            state.close_sync = CloseSyncState::Answered;
        }
    }
}
impl Dispatch<WlSurface, ()> for State {
    fn event(state: &mut Self, _: &WlSurface, event: wl_surface::Event, _: &(), conn: &Connection, qh: &QueueHandle<Self>) {
        match event {
            wl_surface::Event::PreferredBufferScale { factor } => {
                state.step_scale_event(scale_machine::Event::PreferredInteger(factor), conn, qh);
            }
            wl_surface::Event::Enter { output } => {
                if let Some(name) = state.resolve_output_name(&output) {
                    state.output.enter(name);
                    if let Some((sx, sy)) = state.last_pointer_local {
                        let pos = state.surface_origin.map_or((sx, sy), |(ox, oy)| (ox + sx, oy + sy));
                        crate::platform::wayland::pointer::record_pointer_motion(state.display_key, name, pos);
                    } else if let Some((sx, sy)) = state.last_catcher_local {
                        crate::platform::wayland::pointer::record_pointer_motion(state.display_key, name, (sx, sy));
                    }
                }
            }
            wl_surface::Event::Leave { output } => {
                if let Some(name) = state.resolve_output_name(&output) {
                    state.output.leave(name);
                }
            }
            _ => {}
        }
    }
}
impl Dispatch<ZwlrLayerSurfaceV1, ()> for State {
    fn event(state: &mut Self, layer: &ZwlrLayerSurfaceV1, event: zwlr_layer_surface_v1::Event, _: &(), conn: &Connection, qh: &QueueHandle<Self>) {
        match event {
            zwlr_layer_surface_v1::Event::Configure { serial, width, height } => {
                layer.ack_configure(serial);
                state.step_readiness(readiness::Event::Configure { width, height }, conn, qh);
            }
            zwlr_layer_surface_v1::Event::Closed => {
                state.step_readiness(readiness::Event::Closed, conn, qh);
            }
            _ => {}
        }
    }
}

/// Wakes the event loop when an XWayland overlay's own X connection becomes readable.
/// Wayland layer surfaces wake through winit's `set_wake_on_wayland_read` instead of a
/// background reader thread.
#[cfg_attr(wayland_only, allow(dead_code))]
pub(crate) struct Watch {
    stop: Arc<AtomicBool>,
    /// Wakes `poll(2)` immediately on drop so teardown joins without waiting out a poll timeout.
    stop_signal: Option<Arc<crate::platform::wayland::pipe::unix::StopSignal>>,
    /// How many times the overlay has dispatched, so the watcher waits for the loop to read
    /// what woke it instead of spinning on a socket that stays readable until then.
    turns: Arc<(Mutex<u64>, Condvar)>,
    thread: Option<std::thread::JoinHandle<()>>,
}

#[cfg_attr(wayland_only, allow(dead_code))]
impl Watch {
    #[allow(unsafe_code)]
    pub(crate) fn spawn(fd: RawFd, wake: Waker) -> Watch {
        let stop = Arc::new(AtomicBool::new(false));
        let stop_signal = crate::platform::wayland::pipe::unix::StopSignal::new().map(Arc::new);
        let turns = Arc::new((Mutex::new(0u64), Condvar::new()));
        let (stopped, stop_fd, seen) = (stop.clone(), stop_signal.clone(), turns.clone());
        let thread = std::thread::Builder::new().name("rune-layer-watch".into()).spawn(move || {
            while !stopped.load(Ordering::Acquire) {
                let mut pfds = [
                    libc::pollfd { fd, events: libc::POLLIN, revents: 0 },
                    libc::pollfd {
                        fd: stop_fd.as_ref().map_or(-1, |signal| signal.poll_fd()),
                        events: libc::POLLIN,
                        revents: 0,
                    },
                ];
                let (nfds, timeout): (libc::nfds_t, libc::c_int) = if stop_fd.is_some() { (2, -1) } else { (1, 250) };
                // SAFETY: `fd` belongs to the display connection and stays open until `Watch::drop`
                // joins this thread; when `nfds == 2`, `stop_fd` stays owned by `Arc<StopSignal>`
                // for the thread's lifetime.
                let ret = unsafe { libc::poll(pfds.as_mut_ptr(), nfds, timeout) };
                if stopped.load(Ordering::Acquire) || (nfds == 2 && pfds[1].revents != 0) {
                    break;
                }
                let result = if ret < 0 {
                    if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                        connection::WatchPoll::Interrupted
                    } else {
                        connection::WatchPoll::Error
                    }
                } else if ret == 0 {
                    connection::WatchPoll::TimedOut
                } else {
                    connection::WatchPoll::Ready {
                        readable: pfds[0].revents & libc::POLLIN != 0,
                        hangup_or_error: pfds[0].revents & (libc::POLLHUP | libc::POLLERR) != 0,
                        invalid: pfds[0].revents & libc::POLLNVAL != 0,
                    }
                };
                match connection::watch_action(result) {
                    connection::WatchAction::Continue => {}
                    connection::WatchAction::Stop => break,
                    connection::WatchAction::WakeAndStop => {
                        if !stopped.load(Ordering::Acquire) { wake(); }
                        break;
                    }
                    connection::WatchAction::Wake => {
                        let (count, turned) = &*seen;
                        let before = *count.lock().unwrap_or_else(|e| e.into_inner());
                        if stopped.load(Ordering::Acquire) { break; }
                        wake();
                        turned.wait_timeout_while(
                            count.lock().unwrap_or_else(|e| e.into_inner()),
                            Duration::from_millis(100),
                            |n| *n == before && !stopped.load(Ordering::Acquire),
                        ).ok();
                    }
                }
            }
        }).ok();
        Watch { stop, stop_signal, turns, thread }
    }

    #[cfg(test)]
    pub(crate) fn join(mut self) {
        if let Some(handle) = self.thread.take()
            && handle.thread().id() != std::thread::current().id()
        {
            handle.join().ok();
        }
    }

    pub(crate) fn turned(&self) {
        let (count, turned) = &*self.turns;
        let mut count = count.lock().unwrap_or_else(|e| e.into_inner());
        *count = count.wrapping_add(1);
        turned.notify_all();
    }
}

impl Drop for Watch {
    /// Signals the watch thread out of `poll(2)` or its turn wait and joins it so the watched
    /// descriptor cannot be closed or reused while the thread still polls it.
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(signal) = &self.stop_signal {
            signal.signal();
        }
        {
            let (count, turned) = &*self.turns;
            let _guard = count.lock().unwrap_or_else(|e| e.into_inner());
            turned.notify_all();
        }
        if let Some(handle) = self.thread.take()
            && handle.thread().id() != std::thread::current().id()
        {
            handle.join().ok();
        }
    }
}

/// Why `LayerSurface::new` or `LayerSurface::new_session_lock` did not produce a surface.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NewError {
    /// The targeted `wl_output` global is already gone from the registry: make no fallback
    /// surface on another output and report no failure.
    OutputGone,
    /// Another session-lock surface is already attached to this `wl_output`.
    DuplicateOutput,
    /// No active `ext_session_lock_v1` lock exists on this display.
    NoActiveLock,
    /// The display isn't Wayland, the compositor lacks layer-shell, or the display connection
    /// failed.
    Unavailable,
}

/// What the overlay needs to know after the compositor talked to the surface.
pub(crate) struct Changes {
    pub size: Option<(u32, u32)>,
    pub input: Vec<Input>,
    pub scale: Option<scale_machine::SurfaceScale>,
    pub closed: Option<CloseKind>,
}

pub(crate) struct LayerSurface {
    namespace: String,
    regions: std::cell::RefCell<Option<Vec<[i32; 4]>>>,
    seat: Option<WlSeat>,
    options: OverlayOptions,
    layer_config: crate::overlay::wayland_layer::WaylandLayerConfig,
    output_area: Option<(f32, f32)>,
    pointer_anchor: Option<(f32, f32)>,
    queue: EventQueue<State>,
    state: State,
    role: role::SurfaceRole,
    surface: WlSurface,
    current_scale: scale_machine::SurfaceScale,
    display: NonNull<std::ffi::c_void>,
    seen_drain_gen: u64,
    /// Why the surface closed when a fatal display error ended it; `None` for compositor `closed`.
    close_reason: Option<String>,
    /// Wakes the overlay event loop for the exclusive-keyboard stall watchdog.
    wake: Option<Waker>,
    /// Monitors event-loop liveness while holding `KeyboardInteractivity::Exclusive`, spawned
    /// lazily on the first exclusive hold. Declared before `globals` (and cleared first in
    /// `Drop`) so the watchdog thread stops before any Wayland proxy or connection is destroyed.
    key_watchdog: Option<key_watchdog::KeyWatchdog>,
    #[cfg(test)]
    key_watchdog_stall: Duration,
    /// Shared per-display registry and singleton globals; declared last so per-surface fields drop
    /// before releasing our reference to the shared connection.
    globals: Arc<globals::SharedGlobals>,
}

fn destroy_proxy<P: Proxy>(proxy: &P) {
    if let Some(backend) = proxy.backend().upgrade() {
        backend.destroy_object(&proxy.id()).ok();
    }
}

fn drain_event_queue(queue: &mut EventQueue<State>, state: &mut State) {
    let _ = crate::platform::wayland::drain_queue(queue, state);
}

fn wayland_interactivity(mode: keyboard::Interactivity) -> KeyboardInteractivity {
    match mode {
        keyboard::Interactivity::None => KeyboardInteractivity::None,
        keyboard::Interactivity::Exclusive => KeyboardInteractivity::Exclusive,
        keyboard::Interactivity::OnDemand => KeyboardInteractivity::OnDemand,
    }
}

fn wayland_layer(layer: crate::WaylandLayer) -> Layer {
    match layer {
        crate::WaylandLayer::Background => Layer::Background,
        crate::WaylandLayer::Bottom => Layer::Bottom,
        crate::WaylandLayer::Top => Layer::Top,
        crate::WaylandLayer::Overlay => Layer::Overlay,
    }
}

fn wayland_anchor(anchor: placement_machine::LayerAnchor) -> Anchor {
    let mut bits = Anchor::empty();
    if anchor.top { bits |= Anchor::Top; }
    if anchor.bottom { bits |= Anchor::Bottom; }
    if anchor.left { bits |= Anchor::Left; }
    if anchor.right { bits |= Anchor::Right; }
    bits
}


#[cfg(test)]
#[path = "layer_shell/bar_dock_tests.rs"]
mod bar_dock_tests;

#[cfg(test)]
#[path = "layer_shell/configure_tests.rs"]
mod configure_tests;

#[cfg(test)]
#[path = "layer_shell/dnd_tests.rs"]
mod dnd_tests;

#[cfg(test)]
#[path = "layer_shell_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "layer_shell/idle_inhibit_tests.rs"]
mod idle_inhibit_tests;

#[cfg(test)]
#[path = "layer_shell/keys_tests.rs"]
mod keys_tests;

#[cfg(test)]
#[path = "layer_shell/output_tests.rs"]
mod output_tests;

#[cfg(test)]
#[path = "layer_shell/outside_tests.rs"]
mod outside_tests;

#[cfg(test)]
#[path = "layer_shell/scale_tests.rs"]
mod scale_tests;

#[cfg(test)]
#[path = "layer_shell/pinch_tests.rs"]
mod pinch_tests;

#[cfg(test)]
#[path = "layer_shell/touch_tests.rs"]
mod touch_tests;

#[cfg(test)]
#[path = "layer_shell/watch_tests.rs"]
mod watch_tests;
