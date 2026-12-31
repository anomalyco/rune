//! A Wayland layer-shell surface for overlays: `zwlr_layer_shell_v1` on winit's own display
//! connection, in a private event queue with its own seat. The surface reserves no space;
//! input regions and the rendered buffer share a commit. Global pointer observation and
//! capture exclusion are unavailable. wgpu draws through the raw `wl_surface`.

use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
#[cfg(any(test, feature = "test-hooks"))]
use std::time::Duration;

use winit::raw_window_handle::{RawDisplayHandle, RawWindowHandle, WaylandDisplayHandle, WaylandWindowHandle};
use rune_wayland::protocol::wl_callback::{self, WlCallback};
use rune_wayland::protocol::wl_region::WlRegion;
use rune_wayland::protocol::wl_surface::{self, WlSurface};
use rune_wayland::protocol::wl_seat::WlSeat;
use rune_wayland::{Connection, Dispatch, EventQueue, Proxy, QueueHandle};
use rune_wayland::wp::cursor_shape::v1::client::wp_cursor_shape_device_v1::Shape;
use rune_wayland::wp::fractional_scale::v1::client::wp_fractional_scale_v1::{self, WpFractionalScaleV1};
use rune_wayland::wp::idle_inhibit::zv1::client::zwp_idle_inhibitor_v1::ZwpIdleInhibitorV1;
use rune_wayland::wp::viewporter::client::wp_viewport::WpViewport;
use rune_wayland::wlr::layer_shell::v1::client::zwlr_layer_shell_v1::Layer;
use rune_wayland::wlr::layer_shell::v1::client::zwlr_layer_surface_v1::{self, Anchor, KeyboardInteractivity, ZwlrLayerSurfaceV1};

use super::layer_shell_machine::{activation as activation_machine, connection, frame_callback, idle_inhibit as idle_inhibit_machine, key_watchdog, keyboard, output as output_machine, outside as outside_machine, pinch, placement as placement_machine, pointer, readiness::{self, CloseKind}, repeat, scale as scale_machine, text_input as text_input_machine, touch};
use crate::overlay::Placement;
use crate::runtime::Waker;
use crate::{OverlayInput, OverlayOptions, OverlayPlacement};

#[doc(hidden)] pub mod activation;
#[doc(hidden)] pub mod compose;
#[doc(hidden)] pub mod dead;
#[doc(hidden)] pub mod devices;
#[doc(hidden)] pub mod dnd;
#[doc(hidden)] pub mod globals;
#[doc(hidden)] pub mod keymap;
#[doc(hidden)] pub mod outside;
#[doc(hidden)] pub mod placement;
#[doc(hidden)] pub mod role;
#[doc(hidden)] pub mod seat;
#[doc(hidden)] pub mod shortcuts_inhibit;
#[doc(hidden)] pub mod surface;
#[doc(hidden)] pub mod sync;
#[doc(hidden)] pub mod text_input;
#[doc(hidden)] pub mod watch;
#[doc(hidden)] pub use winit::unix::xkb;
#[doc(hidden)] pub use activation::PendingActivationToken;
#[doc(hidden)] pub use dead::classify_turn_error;
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub use crate::platform::wayland::teardown::display_error;
#[doc(hidden)] pub use globals::{SharedGlobals, SharedGlobalsHandle};
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub use surface::wayland_input_rect;
#[doc(hidden)] pub use sync::{HideSync, SyncPoll};
#[cfg_attr(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), not(feature = "x11")), allow(unused_imports))]
#[doc(hidden)] pub use watch::Watch;
use keymap::{key_event, key_modifier_state, key_mods, unmodified_text};
#[doc(hidden)] pub use keymap::{modifier_keysym, named_keysym};
#[cfg(any(test, feature = "test-hooks"))]
use keymap::feed_compose;

#[doc(hidden)] pub enum Input {
    PointerTelemetry(Option<crate::el::PointerTelemetry>),
    Move(f32, f32), Leave, Cancel, Button(bool), Secondary(bool), ExtraButton(crate::PointerButton, bool),
    Wheel(crate::input::host_events::WheelInput),
    Pinch { delta: f64, phase: crate::GesturePhase, cancelled: bool },
    Rotate { degrees: f32, phase: crate::GesturePhase, cancelled: bool },
    Focus(bool), Key(crate::KeyEvent), KeyRepeat(crate::KeyEvent), KeyUp(crate::KeyEvent),
    EnteredKeys(Vec<(rune_el::shortcuts::PhysicalKeyCode, Option<crate::Modifier>)>),
    ClearEnteredKeys(Vec<(rune_el::shortcuts::PhysicalKeyCode, Option<crate::Modifier>)>),
    Physical(crate::PhysicalInput, Option<crate::KeyEvent>, Option<crate::Modifier>),
    KeyModifierState(crate::KeyModifierState),
    Ime(crate::Ime),
    OutsidePress(crate::OutsidePress),
    FileDrop(crate::window::FileStep),
}

/// Which surface on this private seat the pointer currently occupies: the overlay's own
/// surface (with its enter serial, cursor, and last pointer-local position), the outside-press
/// catcher surface, or neither.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[doc(hidden)] pub enum Over {
    #[default]
    Outside,
    Overlay { serial: u32, cursor: Option<crate::el::Cursor>, pos: (f32, f32) },
    Catcher(u32),
}

impl Over {
    fn inside_overlay(self) -> bool { matches!(self, Over::Overlay { .. }) }
    fn catcher_output(self) -> Option<u32> {
        match self {
            Over::Catcher(output) => Some(output),
            _ => None,
        }
    }
}

/// User data tag for the `wl_display.sync` callback sent after `zwlr_layer_surface_v1.closed`
/// to tell whether the surface's `wl_output` went away before the sync was answered.
#[doc(hidden)] pub struct CloseSync;

/// Wire lifecycle of the post-`closed` `wl_display.sync` callback within `State`.
#[derive(Default)]
#[doc(hidden)] pub enum CloseSyncState {
    #[default]
    Idle,
    /// Waiting for `wl_callback.done` on this proxy.
    Pending(WlCallback),
    /// `wl_callback.done` arrived in this turn's `dispatch_pending`; `turn` finalizes
    /// `CloseSyncDone` after reconciling any `wl_registry.global_remove` from the same read.
    Answered,
}

impl CloseSyncState {
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn as_ref(&self) -> Option<&WlCallback> {
        match self {
            Self::Pending(cb) => Some(cb),
            Self::Idle | Self::Answered => None,
        }
    }
}

/// Per-seat UI-thread keyboard state kept strictly on the owning `LayerSurface`'s thread.
#[derive(Default)]
#[doc(hidden)] pub struct SeatKeyboardState {
    #[doc(hidden)] pub xkb: Option<xkb::State>,
    #[doc(hidden)] pub xkb_mod_masks: crate::input::xkb_mods::ResolvedModMasks,
    #[doc(hidden)] pub mod_state: Option<keyboard::ModState>,
    #[doc(hidden)] pub repeat: repeat::State,
    /// Evdev scancodes from `wl_keyboard.enter` awaiting this seat's first compiled keymap.
    #[doc(hidden)] pub pending_entered_keys: Vec<u32>,
    /// Modifier keys from `wl_keyboard.enter` already emitted via [`Input::EnteredKeys`] for
    /// this seat, kept until a live key event on this seat or focus loss clears them.
    #[doc(hidden)] pub seeded_entered: Vec<(u32, rune_el::shortcuts::PhysicalKeyCode, Option<crate::Modifier>)>,
    /// Modifier keys physically pressed on this seat while focused, kept until released or focus
    /// loss so sibling seats do not clear or drop live modifier holds.
    #[doc(hidden)] pub pressed_modifiers: Vec<(u32, rune_el::shortcuts::PhysicalKeyCode, Option<crate::Modifier>)>,
}

pub(super) type SeededKey = (u32, rune_el::shortcuts::PhysicalKeyCode, Option<crate::Modifier>);

#[derive(Default)]
#[doc(hidden)] pub struct State {
    /// How far the compositor has got with the surface: its first configure is what makes it
    /// drawable, and closing it is final once confirmed by a sync or output removal.
    #[doc(hidden)] pub readiness: readiness::State,
    /// Post-`zwlr_layer_surface_v1.closed` `wl_display.sync` callback state.
    #[doc(hidden)] pub close_sync: CloseSyncState,
    /// Which `wl_output` global name this surface belongs to (pinned or following enter/leave).
    #[doc(hidden)] pub output: output_machine::SurfaceOutput,
    /// Bounded `(wl_output protocol_id, global_name)` fallback shared with `SharedGlobals` so
    /// `wl_surface.enter` / `leave` still resolves an output a peer surface just released.
    #[doc(hidden)] pub released_outputs: Option<Arc<globals::ReleasedOutputs>>,
    /// Tracks whether the compositor has answered the last presented frame's `wl_surface.frame`
    /// callback so the overlay never blocks in Mesa's FIFO wait when the surface isn't painted.
    #[doc(hidden)] pub frame: frame_callback::State,
    /// Pending `wl_surface.frame` callback proxy, kept so it can be destroyed on replacement,
    /// close, or drop instead of retaining a `QueueHandle` reference to the event queue.
    #[doc(hidden)] pub frame_callback: Option<(u64, WlCallback)>,
    /// Frame callback IDs answered by `wl_callback.done` since the last `dispatch()`.
    #[doc(hidden)] pub frame_done: Vec<u64>,
    #[doc(hidden)] pub input: Vec<Input>,
    #[doc(hidden)] pub surface: Option<WlSurface>,
    /// Derived surface-wide hover summary (prefers an entered overlay seat over a catcher).
    #[doc(hidden)] pub over: Over,
    /// Per-seat pointer location (`Overlay` with its own enter serial/cursor/pos, or `Catcher`).
    #[doc(hidden)] pub pointer_over: rune_core::fx::FxHashMap<u32, Over>,
    #[doc(hidden)] pub keyboard_focus: keyboard::FocusState,
    /// Shared `wl_seat` global names whose keyboard is currently entered on this surface.
    #[doc(hidden)] pub focused_seats: rune_core::fx::FxHashSet<u32>,
    #[doc(hidden)] pub want_overlay_pointer: bool,
    #[doc(hidden)] pub want_catcher_pointer: bool,
    #[doc(hidden)] pub want_keys: bool,
    /// Registry global name of the shared `wl_seat` represented by `over`.
    #[doc(hidden)] pub pointer_seat: Option<u32>,
    /// Most recently entered focused `wl_seat` global name (for modifier snapshots).
    #[doc(hidden)] pub keyboard_seat: Option<u32>,
    /// Registry global name of the shared `wl_seat` whose `zwp_text_input_v3` entered this surface.
    #[doc(hidden)] pub text_input_seat: Option<u32>,
    /// Registry global name of the shared `wl_seat` that produced `input_serial`.
    #[doc(hidden)] pub input_serial_seat: Option<u32>,
    /// Latest `(seat, serial, kind_tag)` press (`0` pointer, `1` touch, `2` keyboard) for popup grabs.
    #[doc(hidden)] pub last_press: Option<(u32, u32, u8)>,
    /// Per-seat pending pointer axis/scroll accumulator (flushed on that seat's `wl_pointer.frame`).
    #[doc(hidden)] pub pointer_axes: rune_core::fx::FxHashMap<u32, pointer::State>,
    /// Per-seat Linux button codes currently held down on the overlay surface.
    #[doc(hidden)] pub pointer_buttons: rune_core::fx::FxHashMap<u32, Vec<u32>>,
    /// Per-seat active finger state; one finger per seat acts as the primary button.
    #[doc(hidden)] pub fingers: rune_core::fx::FxHashMap<u32, touch::State>,
    #[doc(hidden)] pub pinch: pinch::State,
    /// Per-seat UI-thread XKB, modifier, and repeat state (`!Send` via libxkbcommon).
    #[doc(hidden)] pub keyboards: rune_core::fx::FxHashMap<u32, SeatKeyboardState>,
    #[doc(hidden)] pub compose: compose::Slot,
    #[doc(hidden)] pub escape_cancel: crate::input::dead_key::State,
    #[doc(hidden)] pub repeat_seq: crate::machine::Seq,
    #[doc(hidden)] pub text_input_state: text_input_machine::State,
    #[doc(hidden)] pub idle_inhibit: idle_inhibit_machine::State,
    #[doc(hidden)] pub idle_inhibitor: Option<ZwpIdleInhibitorV1>,
    #[doc(hidden)] pub shortcuts_inhibit: Arc<std::sync::Mutex<shortcuts_inhibit::ShortcutsInhibitorSlot>>,
    #[doc(hidden)] pub scale: scale_machine::State,
    #[doc(hidden)] pub fractional_scale: Option<WpFractionalScaleV1>,
    #[doc(hidden)] pub viewport: Option<WpViewport>,
    #[doc(hidden)] pub catcher: outside::CatcherState,
    /// The serial of the user's last key, pointer button, touch press, or keyboard focus enter on
    /// the surface, which an activation token request presents as proof of interaction.
    #[doc(hidden)] pub input_serial: activation_machine::InputSerial,
    /// Per-surface `wl_data_device` / `wl_data_offer` / `wl_data_source` drag-and-drop state.
    #[doc(hidden)] pub dnd: dnd::DndState,
    /// Pointer-tracker display key (`wl_display` address) for recording last pointer positions.
    #[doc(hidden)] pub display_key: usize,
    /// Known top-left origin of this layer surface in output-local logical points.
    #[doc(hidden)] pub surface_origin: Option<(f32, f32)>,
    /// Last pointer/touch logical position while over the overlay surface, for `wl_surface.enter`.
    #[doc(hidden)] pub last_pointer_local: Option<(f32, f32)>,
    /// Shared session-lock liveness flag for `ext_session_lock_surface_v1` surfaces.
    #[doc(hidden)] pub lock_alive: Option<Arc<AtomicBool>>,
    /// Shared session-lock coordinator for `ext_session_lock_surface_v1` surfaces.
    #[doc(hidden)] pub lock_shared: Option<Arc<crate::platform::session_lock::SharedSessionLock>>,
    /// Surface id inside `SharedSessionLock`, when this surface holds a session-lock role.
    #[doc(hidden)] pub lock_surface_id: Option<u64>,
    /// True once `ext_session_lock_surface_v1.configure` was received and acked.
    #[doc(hidden)] pub lock_configured: bool,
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
            self.end_shortcuts_inhibit();
            frame_callback::step(&mut self.frame, frame_callback::Event::Reset);
            if let Some((_, cb)) = self.frame_callback.take() {
                conn.backend().destroy_object(&cb.id()).ok();
            }
            self.frame_done.clear();
            self.stop_surface_repeats();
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

    fn resolve_output_name(&self, output: &rune_wayland::protocol::wl_output::WlOutput) -> Option<u32> {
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

    /// Stops held-key repeat and drops pending and seeded `wl_keyboard.enter` snapshots across
    /// every seat when the surface itself releases keys, hides, or ends.
    pub(super) fn stop_surface_repeats(&mut self) {
        for kb in self.keyboards.values_mut() {
            repeat::step(&mut self.repeat_seq, &mut kb.repeat, repeat::Event::Stop);
            kb.pending_entered_keys.clear();
            kb.seeded_entered.clear();
            kb.pressed_modifiers.clear();
        }
    }

    pub(super) fn stop_repeat_for(&mut self, seat: u32) {
        if let Some(kb) = self.keyboards.get_mut(&seat) {
            repeat::step(&mut self.repeat_seq, &mut kb.repeat, repeat::Event::Stop);
            kb.pending_entered_keys.clear();
            kb.seeded_entered.clear();
            kb.pressed_modifiers.clear();
        }
    }

    pub(super) fn next_repeat_deadline(&self) -> Option<crate::time::Instant> {
        self.keyboards.values().filter_map(|kb| kb.repeat.deadline()).min()
    }

    pub(super) fn armed_repeats(&self) -> Vec<(u32, crate::machine::Attempt)> {
        let mut out: Vec<(u32, crate::machine::Attempt)> = self
            .keyboards
            .iter()
            .filter_map(|(&seat, kb)| kb.repeat.attempt().map(|a| (seat, a)))
            .collect();
        out.sort_unstable_by_key(|&(seat, _)| seat);
        out
    }

    pub(super) fn is_seat_focused(&self, seat: u32) -> bool {
        self.keyboard_focus.focused() && self.focused_seats.contains(&seat)
    }

    pub(super) fn sync_over_summary(&mut self) {
        if let Some(seat) = self.pointer_seat
            && let Some(&over) = self.pointer_over.get(&seat)
        {
            self.over = over;
            return;
        }
        if let Some((&seat, &over)) = self
            .pointer_over
            .iter()
            .filter(|(_, o)| o.inside_overlay())
            .min_by_key(|&(&s, _)| s)
            .or_else(|| self.pointer_over.iter().min_by_key(|&(&s, _)| s))
        {
            self.pointer_seat = Some(seat);
            self.over = over;
        } else {
            self.pointer_seat = None;
            self.over = Over::Outside;
        }
    }

    pub(super) fn seat_xkb_mods(&self, seat: Option<u32>) -> Option<(crate::Mods, crate::KeyModifierState)> {
        let kb = seat
            .or(self.keyboard_seat)
            .and_then(|s| self.keyboards.get(&s))
            .or_else(|| (self.keyboards.len() == 1).then(|| self.keyboards.values().next()).flatten())?;
        let xkb = kb.xkb.as_ref()?;
        Some((key_mods(xkb, kb.xkb_mod_masks), key_modifier_state(xkb, kb.xkb_mod_masks)))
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

    pub(super) fn step_pointer_for(&mut self, seat: u32, event: pointer::Event) {
        let effects = match event {
            pointer::Event::Reset => {
                let Some(mut axis) = self.pointer_axes.remove(&seat) else { return };
                pointer::step(&mut axis, pointer::Event::Reset)
            }
            pointer::Event::Frame { .. } => {
                let Some(axis) = self.pointer_axes.get_mut(&seat) else { return };
                let effects = pointer::step(axis, event);
                if matches!(*axis, pointer::State::Idle { pending: None }) {
                    self.pointer_axes.remove(&seat);
                }
                effects
            }
            _ => pointer::step(self.pointer_axes.entry(seat).or_default(), event),
        };
        for effect in effects {
            let pointer::Effect::Wheel(wheel) = effect;
            self.input.push(Input::Wheel(wheel));
        }
    }

    fn step_pinch(&mut self, event: pinch::Event) {
        for effect in pinch::step(&mut self.pinch, event) {
            match effect {
                pinch::Effect::Pinch { delta, phase, cancelled } => self.input.push(Input::Pinch { delta, phase, cancelled }),
                pinch::Effect::Rotate { degrees, phase, cancelled } => self.input.push(Input::Rotate { degrees, phase, cancelled }),
            }
        }
    }

    fn record_overlay_pointer(&mut self, sx: f32, sy: f32) {
        self.last_pointer_local = Some((sx, sy));
        if let Some(output_id) = self.output.current() {
            let pos = self.surface_origin.map_or((sx, sy), |(ox, oy)| (ox + sx, oy + sy));
            crate::platform::wayland::pointer::record_pointer_motion(self.display_key, output_id, pos);
        }
    }

    fn record_catcher_pointer(&mut self, output_id: u32, sx: f32, sy: f32) {
        self.last_pointer_local = None;
        crate::platform::wayland::pointer::record_pointer_motion(self.display_key, output_id, (sx, sy));
    }

    fn flush_pointer_frame(&mut self, seat: u32, framed: bool) {
        let mods = self.seat_xkb_mods(Some(seat)).map_or_else(crate::Mods::default, |(m, _)| m);
        self.step_pointer_for(seat, pointer::Event::Frame { mods, framed });
    }
    pub(super) fn take_seat_modifiers(&mut self, seat: u32) -> (Vec<SeededKey>, Vec<SeededKey>) {
        self.keyboards.get_mut(&seat).map_or_else(
            || (Vec::new(), Vec::new()),
            |kb| (std::mem::take(&mut kb.seeded_entered), std::mem::take(&mut kb.pressed_modifiers)),
        )
    }

    /// Emits `Input::ClearEnteredKeys` (deduplicated by canonical `Modifier`) for modifiers drained
    /// from a leaving/re-entered seat that no remaining focused seat still holds (seeded or
    /// live-pressed). Returns `true` if emitted.
    pub(super) fn emit_clear_entered(&mut self, drained: Vec<SeededKey>) -> bool {
        if drained.is_empty() || !self.keyboard_focus.focused() || self.focused_seats.is_empty() {
            return false;
        }
        use rune_runtime::runtime::input::modifier_keys::modifier;
        let mut seen = Vec::with_capacity(drained.len());
        let mut to_clear = Vec::new();
        for (_, code, logical) in drained {
            let Some(target) = modifier(code, logical) else { continue };
            if seen.contains(&target) || self.focused_modifier_holder(None, target).is_some() {
                continue;
            }
            seen.push(target);
            to_clear.push((code, logical));
        }
        if to_clear.is_empty() {
            return false;
        }
        self.input.push(Input::ClearEnteredKeys(to_clear));
        true
    }

    pub(super) fn translate_entered_keys(
        xkb: &xkb::State,
        keys: &[u32],
    ) -> (
        Vec<(rune_el::shortcuts::PhysicalKeyCode, Option<crate::Modifier>)>,
        Vec<(u32, rune_el::shortcuts::PhysicalKeyCode, Option<crate::Modifier>)>,
    ) {
        use rune_runtime::runtime::input::modifier_keys::modifier;
        use winit::platform::scancode::PhysicalKeyExtScancode;
        let mut entered = Vec::new();
        let mut seeded = Vec::new();
        for &key in keys {
            let Some(keycode) = keyboard::xkb_keycode(key) else { continue };
            let winit::keyboard::PhysicalKey::Code(code) =
                rune_el::shortcuts::PhysicalKeyCode::from_scancode(key)
            else {
                continue;
            };
            let logical = keymap::logical_modifier_for_code(xkb, keycode);
            entered.push((code, logical));
            if modifier(code, logical).is_some() {
                seeded.push((key, code, logical));
            }
        }
        (entered, seeded)
    }

    fn emit_key(
        &mut self,
        seat: u32,
        key: u32,
        pressed: bool,
        repeat: bool,
    ) -> Option<(rune_el::shortcuts::PhysicalKeyCode, Option<crate::Modifier>)> {
        use winit::platform::scancode::PhysicalKeyExtScancode;
        // A wire key that overflows XKB's offset (`u32::MAX - 7..=u32::MAX`) is dropped here, so
        // nothing below can wrap onto keycode 7 or panic on the addition.
        let keycode = keyboard::xkb_keycode(key)?;
        let kb = self.keyboards.get(&seat)?;
        let xkb = kb.xkb.as_ref()?;
        let masks = kb.xkb_mod_masks;
        let physical = match rune_el::shortcuts::PhysicalKeyCode::from_scancode(key) {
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
            Some((code, logical_modifier))
        } else {
            if let Some(key) = fallback {
                self.input.push(match (pressed, repeat) {
                    (true, true) => Input::KeyRepeat(key),
                    (true, false) => Input::Key(key),
                    (false, _) => Input::KeyUp(key),
                });
            }
            None
        }
    }

    fn fire_repeat(&mut self, seat: u32, attempt: crate::machine::Attempt, now: crate::time::Instant) {
        if !self.is_seat_focused(seat) {
            self.stop_repeat_for(seat);
            return;
        }
        let effects = {
            let Some(kb) = self.keyboards.get_mut(&seat) else { return };
            repeat::step(&mut self.repeat_seq, &mut kb.repeat, repeat::Event::Due { attempt, now })
        };
        for effect in effects {
            if let repeat::Effect::Repeat { key } = effect {
                self.emit_key(seat, key, true, true);
            }
        }
    }

}

impl Dispatch<WlRegion, ()> for State {
    fn event(_: &mut Self, _: &WlRegion, _: <WlRegion as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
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
#[doc(hidden)] pub fn shape(c: crate::el::Cursor) -> Shape {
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
        _ => Shape::Default,
    }
}
impl Dispatch<WlCallback, u64> for State {
    fn event(state: &mut Self, _: &WlCallback, event: wl_callback::Event, id: &u64, _: &Connection, _: &QueueHandle<Self>) {
        if matches!(event, wl_callback::Event::Done { .. }) {
            if state.frame_callback.as_ref().is_some_and(|(pending, _)| pending == id) {
                state.frame_callback = None;
            }
            let was_pending = !state.frame.ready();
            frame_callback::step(&mut state.frame, frame_callback::Event::Done(*id));
            if was_pending && state.frame.ready() {
                state.frame_done.push(*id);
            }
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
                state.catcher.overlay_layout.record_configure(width, height);
                state.step_readiness(readiness::Event::Configure { width, height }, conn, qh);
            }
            zwlr_layer_surface_v1::Event::Closed => {
                state.step_readiness(readiness::Event::Closed, conn, qh);
            }
            _ => {}
        }
    }
}

/// Why `LayerSurface::new` or `LayerSurface::new_session_lock` did not produce a surface.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum NewError {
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
#[doc(hidden)] pub struct Changes {
    pub size: Option<(u32, u32)>,
    pub input: Vec<Input>,
    pub scale: Option<scale_machine::SurfaceScale>,
    pub closed: Option<CloseKind>,
    pub frame_done: Vec<u64>,
}

#[doc(hidden)] pub struct LayerSurface {
    #[doc(hidden)] pub namespace: String,
    #[doc(hidden)] pub regions: std::cell::RefCell<Option<Vec<[i32; 4]>>>,
    /// Registration token inside `SharedGlobals::seats`.
    #[doc(hidden)] pub seat_token: seat::SurfaceToken,
    /// Lock-free flag set whenever `SharedGlobals::seats` enqueues an event for `seat_token`.
    #[doc(hidden)] pub seat_pending: Arc<AtomicBool>,
    #[doc(hidden)] pub options: OverlayOptions,
    #[doc(hidden)] pub pointer_edge: crate::PointerEdgePolicy,
    #[doc(hidden)] pub layer_config: crate::overlay::wayland_layer::WaylandLayerConfig,
    #[doc(hidden)] pub output_area: Option<(f32, f32)>,
    #[doc(hidden)] pub pointer_anchor: Option<(f32, f32)>,
    #[doc(hidden)] pub queue: EventQueue<State>,
    #[doc(hidden)] pub state: State,
    #[doc(hidden)] pub role: role::SurfaceRole,
    #[doc(hidden)] pub surface: WlSurface,
    #[doc(hidden)] pub current_scale: scale_machine::SurfaceScale,
    /// Staged layer, placement, and scale/viewport updates held until commit or buffer present.
    #[doc(hidden)] pub staged: placement::StagedSurfaceState,
    #[doc(hidden)] pub display: NonNull<std::ffi::c_void>,
    #[doc(hidden)] pub seen_drain_gen: u64,
    /// Why the surface closed when a fatal display error ended it; `None` for compositor `closed`.
    #[doc(hidden)] pub close_reason: Option<String>,
    /// Wakes the overlay event loop for the exclusive-keyboard stall watchdog.
    #[doc(hidden)] pub wake: Option<Waker>,
    /// Whether keyboard focus in the overlay is currently inside a secure (password) field.
    #[doc(hidden)] pub secure_focus: bool,
    /// Shared overlay slot receiving live [`role::LayerPopupParent`] snapshots, if attached.
    #[doc(hidden)] pub popup_parent: Option<(role::LayerPopupSlot, (i32, i32))>,
    /// Monitors event-loop liveness while holding `KeyboardInteractivity::Exclusive`, spawned
    /// lazily on the first exclusive hold. Declared before `globals` (and cleared first in
    /// `Drop`) so the watchdog thread stops before any Wayland proxy or connection is destroyed.
    #[doc(hidden)] pub key_watchdog: Option<key_watchdog::KeyWatchdog>,
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub key_watchdog_stall: Duration,
    /// Shared per-display registry and singleton globals; declared last so per-surface fields drop
    /// before releasing our reference to the shared connection.
    #[doc(hidden)] pub globals: Arc<globals::SharedGlobals>,
}


fn wayland_interactivity(mode: keyboard::Interactivity) -> KeyboardInteractivity {
    match mode {
        keyboard::Interactivity::None => KeyboardInteractivity::None,
        keyboard::Interactivity::Exclusive => KeyboardInteractivity::Exclusive,
        keyboard::Interactivity::OnDemand => KeyboardInteractivity::OnDemand,
    }
}

#[doc(hidden)] pub fn wayland_layer(layer: crate::WaylandLayer) -> Layer {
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
