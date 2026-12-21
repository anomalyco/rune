//! Per-seat Wayland input serial tracking and live per-display state registry.
//!
//! Captures pointer, touch, and keyboard serials directly inside `WaylandState` on the primary
//! event queue — eliminating secondary foreign-display `wl_seat` bindings and manual queue drains.

#![forbid(unsafe_code)]

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use rune_core::FxHashMap;

use crate::platform::wayland::{
    WaylandCapturedSerial, WaylandOutputSnapshot, WaylandSerialEvent, WaylandSerialKind,
};

use super::super::output::OutputInfo;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PressEntry {
    surface: Option<u32>,
    serial: u32,
    order: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct InputEntry {
    surface: Option<u32>,
    serial: u32,
    kind: WaylandSerialKind,
    order: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct SeatSerials {
    pointer_focus: Option<u32>,
    keyboard_focus: Option<u32>,
    pointer_press: Option<PressEntry>,
    touch_press: Option<PressEntry>,
    keyboard_press: Option<PressEntry>,
    last_press: Option<InputEntry>,
    last_input: Option<InputEntry>,
}

/// Live per-display seat input serial tracker updated directly by `WaylandState` dispatch.
#[derive(Clone, Debug, Default)]
pub(crate) struct WaylandSerialTracker {
    seats: FxHashMap<u32, SeatSerials>,
    next_order: u64,
    pub(crate) primary_active: bool,
}

impl WaylandSerialTracker {
    fn bump_order(&mut self) -> u64 {
        self.next_order = self.next_order.wrapping_add(1);
        self.next_order
    }

    pub(crate) fn on_seat_added(&mut self, seat: u32) {
        self.seats.entry(seat).or_default();
    }

    pub(crate) fn on_seat_removed(&mut self, seat: u32) {
        self.seats.remove(&seat);
    }

    fn clear_entries(info: &mut SeatSerials, pred: impl Fn(InputEntry) -> bool) {
        if info.last_press.is_some_and(&pred) {
            info.last_press = None;
        }
        if info.last_input.is_some_and(pred) {
            info.last_input = None;
        }
    }

    pub(crate) fn on_pointer_removed(&mut self, seat: u32) {
        if let Some(info) = self.seats.get_mut(&seat) {
            info.pointer_focus = None;
            info.pointer_press = None;
            Self::clear_entries(info, |e| e.kind == WaylandSerialKind::Pointer);
        }
    }

    pub(crate) fn on_touch_removed(&mut self, seat: u32) {
        if let Some(info) = self.seats.get_mut(&seat) {
            info.touch_press = None;
            Self::clear_entries(info, |e| e.kind == WaylandSerialKind::Touch);
        }
    }

    pub(crate) fn on_keyboard_removed(&mut self, seat: u32) {
        if let Some(info) = self.seats.get_mut(&seat) {
            info.keyboard_focus = None;
            info.keyboard_press = None;
            Self::clear_entries(info, |e| e.kind == WaylandSerialKind::Keyboard);
        }
    }

    pub(crate) fn on_pointer_enter(&mut self, seat: u32, surface_id: u32) {
        let info = self.seats.entry(seat).or_default();
        Self::clear_entries(info, |e| {
            e.kind == WaylandSerialKind::Pointer && e.surface != Some(surface_id)
        });
        info.pointer_focus = Some(surface_id);
    }

    pub(crate) fn on_pointer_leave(&mut self, seat: u32, surface_id: u32) {
        if let Some(info) = self.seats.get_mut(&seat) {
            if info.pointer_focus == Some(surface_id) {
                info.pointer_focus = None;
            }
            Self::clear_entries(info, |e| {
                e.kind == WaylandSerialKind::Pointer
                    && (e.surface == Some(surface_id) || e.surface.is_none())
            });
        }
    }

    pub(crate) fn on_pointer_button(&mut self, seat: u32, serial: u32, pressed: bool) {
        let order = self.bump_order();
        let info = self.seats.entry(seat).or_default();
        let entry = InputEntry {
            surface: info.pointer_focus,
            serial,
            kind: WaylandSerialKind::Pointer,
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

    pub(crate) fn on_touch_down(&mut self, seat: u32, surface_id: u32, serial: u32) {
        let order = self.bump_order();
        let info = self.seats.entry(seat).or_default();
        let entry = InputEntry {
            surface: Some(surface_id),
            serial,
            kind: WaylandSerialKind::Touch,
            order,
        };
        info.touch_press = Some(PressEntry { surface: Some(surface_id), serial, order });
        info.last_press = Some(entry);
        info.last_input = Some(entry);
    }

    pub(crate) fn on_keyboard_enter(&mut self, seat: u32, surface_id: u32) {
        let info = self.seats.entry(seat).or_default();
        Self::clear_entries(info, |e| {
            e.kind == WaylandSerialKind::Keyboard && e.surface != Some(surface_id)
        });
        info.keyboard_focus = Some(surface_id);
    }

    pub(crate) fn on_keyboard_leave(&mut self, seat: u32, surface_id: u32) {
        if let Some(info) = self.seats.get_mut(&seat) {
            if info.keyboard_focus == Some(surface_id) {
                info.keyboard_focus = None;
            }
            if info
                .keyboard_press
                .is_some_and(|k| k.surface == Some(surface_id) || k.surface.is_none())
            {
                info.keyboard_press = None;
            }
            Self::clear_entries(info, |e| {
                e.kind == WaylandSerialKind::Keyboard
                    && (e.surface == Some(surface_id) || e.surface.is_none())
            });
        }
    }

    pub(crate) fn on_keyboard_key(&mut self, seat: u32, serial: u32, pressed: bool) {
        let order = self.bump_order();
        let info = self.seats.entry(seat).or_default();
        let entry = InputEntry {
            surface: info.keyboard_focus,
            serial,
            kind: WaylandSerialKind::Keyboard,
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

    pub(crate) fn on_surface_destroyed(&mut self, surface_id: u32) {
        for info in self.seats.values_mut() {
            if info.pointer_focus == Some(surface_id) {
                info.pointer_focus = None;
            }
            if info.keyboard_focus == Some(surface_id) {
                info.keyboard_focus = None;
            }
            if info.pointer_press.is_some_and(|p| p.surface == Some(surface_id)) {
                info.pointer_press = None;
            }
            if info.touch_press.is_some_and(|t| t.surface == Some(surface_id)) {
                info.touch_press = None;
            }
            if info.keyboard_press.is_some_and(|k| k.surface == Some(surface_id)) {
                info.keyboard_press = None;
            }
            Self::clear_entries(info, |e| e.surface == Some(surface_id));
        }
    }

    pub(crate) fn apply_event(&mut self, event: WaylandSerialEvent) {
        match event {
            WaylandSerialEvent::SeatAdded { seat } => self.on_seat_added(seat),
            WaylandSerialEvent::SeatRemoved { seat } => self.on_seat_removed(seat),
            WaylandSerialEvent::PointerRemoved { seat } => self.on_pointer_removed(seat),
            WaylandSerialEvent::TouchRemoved { seat } => self.on_touch_removed(seat),
            WaylandSerialEvent::KeyboardRemoved { seat } => self.on_keyboard_removed(seat),
            WaylandSerialEvent::PointerEnter { seat, surface } => {
                self.on_pointer_enter(seat, surface);
            }
            WaylandSerialEvent::PointerLeave { seat, surface } => {
                self.on_pointer_leave(seat, surface);
            }
            WaylandSerialEvent::PointerButton { seat, serial, pressed } => {
                self.on_pointer_button(seat, serial, pressed);
            }
            WaylandSerialEvent::TouchDown { seat, surface, serial } => {
                self.on_touch_down(seat, surface, serial);
            }
            WaylandSerialEvent::KeyboardEnter { seat, surface } => {
                self.on_keyboard_enter(seat, surface);
            }
            WaylandSerialEvent::KeyboardLeave { seat, surface } => {
                self.on_keyboard_leave(seat, surface);
            }
            WaylandSerialEvent::KeyboardKey { seat, serial, pressed } => {
                self.on_keyboard_key(seat, serial, pressed);
            }
            WaylandSerialEvent::SurfaceDestroyed { surface } => {
                self.on_surface_destroyed(surface);
            }
        }
    }

    /// Most recent pointer-button press or touch-down serial matching `surface_id`
    /// (falling back to a surface-less pointer press when no exact match exists).
    pub(crate) fn latest_press(&self, surface_id: u32) -> Option<WaylandCapturedSerial> {
        let mut exact: Option<(u64, WaylandCapturedSerial)> = None;
        let mut fallback: Option<(u64, WaylandCapturedSerial)> = None;
        let consider =
            |slot: &mut Option<(u64, WaylandCapturedSerial)>, order: u64, cap: WaylandCapturedSerial| {
                if slot.is_none_or(|(best, _)| order > best) {
                    *slot = Some((order, cap));
                }
            };
        for (&seat, info) in &self.seats {
            if let Some(p) = info.pointer_press {
                let cap = WaylandCapturedSerial {
                    seat,
                    serial: p.serial,
                    kind: WaylandSerialKind::Pointer,
                    source_surface: p.surface,
                };
                if p.surface == Some(surface_id) {
                    consider(&mut exact, p.order, cap);
                } else if p.surface.is_none() {
                    consider(&mut fallback, p.order, cap);
                }
            }
            if let Some(t) = info.touch_press
                && t.surface == Some(surface_id)
            {
                let cap = WaylandCapturedSerial {
                    seat,
                    serial: t.serial,
                    kind: WaylandSerialKind::Touch,
                    source_surface: t.surface,
                };
                consider(&mut exact, t.order, cap);
            }
        }
        exact.or(fallback).map(|(_, cap)| cap)
    }

    /// Most recent pointer press, touch down, or key press strictly matching `surface_id`.
    pub(crate) fn latest_popup_grab(&self, surface_id: u32) -> Option<WaylandCapturedSerial> {
        let mut best: Option<(u64, WaylandCapturedSerial)> = None;
        let consider =
            |slot: &mut Option<(u64, WaylandCapturedSerial)>, order: u64, cap: WaylandCapturedSerial| {
                if slot.is_none_or(|(b, _)| order > b) {
                    *slot = Some((order, cap));
                }
            };
        for (&seat, info) in &self.seats {
            if let Some(p) = info.pointer_press
                && p.surface == Some(surface_id)
            {
                consider(
                    &mut best,
                    p.order,
                    WaylandCapturedSerial {
                        seat,
                        serial: p.serial,
                        kind: WaylandSerialKind::Pointer,
                        source_surface: p.surface,
                    },
                );
            }
            if let Some(t) = info.touch_press
                && t.surface == Some(surface_id)
            {
                consider(
                    &mut best,
                    t.order,
                    WaylandCapturedSerial {
                        seat,
                        serial: t.serial,
                        kind: WaylandSerialKind::Touch,
                        source_surface: t.surface,
                    },
                );
            }
            if let Some(k) = info.keyboard_press
                && k.surface == Some(surface_id)
            {
                consider(
                    &mut best,
                    k.order,
                    WaylandCapturedSerial {
                        seat,
                        serial: k.serial,
                        kind: WaylandSerialKind::Keyboard,
                        source_surface: k.surface,
                    },
                );
            }
        }
        best.map(|(_, cap)| cap)
    }

    fn latest_entry(&self, pick: impl Fn(&SeatSerials) -> Option<InputEntry>) -> Option<WaylandCapturedSerial> {
        let mut best: Option<(u64, WaylandCapturedSerial)> = None;
        for (&seat, info) in &self.seats {
            if let Some(entry) = pick(info) {
                let cap = WaylandCapturedSerial {
                    seat,
                    serial: entry.serial,
                    kind: entry.kind,
                    source_surface: entry.surface,
                };
                if best.is_none_or(|(b, _)| entry.order > b) {
                    best = Some((entry.order, cap));
                }
            }
        }
        best.map(|(_, cap)| cap)
    }

    /// Most recent press/down serial of any kind across all seats, falling back to
    /// [`Self::latest_input`] when no press serial is recorded.
    pub(crate) fn latest_selection(&self) -> Option<WaylandCapturedSerial> {
        self.latest_entry(|info| info.last_press).or_else(|| self.latest_input())
    }

    /// Most recent input serial of any kind across all seats.
    pub(crate) fn latest_input(&self) -> Option<WaylandCapturedSerial> {
        self.latest_entry(|info| info.last_input)
    }
}

enum SerialTrackerRef {
    Live(Weak<Mutex<WaylandSerialTracker>>),
    Test(Arc<Mutex<WaylandSerialTracker>>),
}

impl SerialTrackerRef {
    fn upgrade(&self) -> Option<Arc<Mutex<WaylandSerialTracker>>> {
        match self {
            Self::Live(w) => w.upgrade(),
            Self::Test(a) => Some(Arc::clone(a)),
        }
    }
}

struct LiveDisplayEntry {
    serials: SerialTrackerRef,
    monitors: Weak<Mutex<Vec<OutputInfo>>>,
    outputs_generation: Weak<AtomicU64>,
}

static LIVE_DISPLAYS: OnceLock<Mutex<FxHashMap<usize, LiveDisplayEntry>>> = OnceLock::new();

fn registry() -> &'static Mutex<FxHashMap<usize, LiveDisplayEntry>> {
    LIVE_DISPLAYS.get_or_init(|| Mutex::new(FxHashMap::default()))
}

pub(crate) fn register_live_display(
    display_ptr: usize,
    serials: Weak<Mutex<WaylandSerialTracker>>,
    monitors: Weak<Mutex<Vec<OutputInfo>>>,
    outputs_generation: Weak<AtomicU64>,
) {
    if display_ptr == 0 {
        return;
    }
    let mut map = registry().lock().unwrap_or_else(|e| e.into_inner());
    map.insert(
        display_ptr,
        LiveDisplayEntry { serials: SerialTrackerRef::Live(serials), monitors, outputs_generation },
    );
}

pub(crate) fn unregister_live_display(display_ptr: usize) {
    if display_ptr == 0 {
        return;
    }
    let mut map = registry().lock().unwrap_or_else(|e| e.into_inner());
    map.remove(&display_ptr);
}

/// Records `event` directly into the primary [`WaylandSerialTracker`] for `display_ptr`
/// (creating a synthetic display entry if no live `WaylandEventLoop` owns `display_ptr`).
pub(crate) fn record_serial_event_for_test(display_ptr: usize, event: WaylandSerialEvent) {
    if display_ptr == 0 {
        return;
    }
    let arc = {
        let mut map = registry().lock().unwrap_or_else(|e| e.into_inner());
        let entry = map.entry(display_ptr).or_insert_with(|| LiveDisplayEntry {
            serials: SerialTrackerRef::Test(Arc::new(Mutex::new(WaylandSerialTracker::default()))),
            monitors: Weak::new(),
            outputs_generation: Weak::new(),
        });
        entry.serials.upgrade()
    };
    if let Some(arc) = arc {
        arc.lock().unwrap_or_else(|e| e.into_inner()).apply_event(event);
    }
}

/// Removes a synthetic test display entry (never touching a live `WaylandEventLoop` entry).
pub(crate) fn unregister_test_display(display_ptr: usize) {
    if display_ptr == 0 {
        return;
    }
    let mut map = registry().lock().unwrap_or_else(|e| e.into_inner());
    if matches!(map.get(&display_ptr), Some(LiveDisplayEntry { serials: SerialTrackerRef::Test(_), .. })) {
        map.remove(&display_ptr);
    }
}

fn with_serials<R>(
    display_ptr: usize,
    f: impl FnOnce(&mut WaylandSerialTracker) -> R,
) -> Option<R> {
    let arc = {
        let map = registry().lock().unwrap_or_else(|e| e.into_inner());
        map.get(&display_ptr).and_then(|e| e.serials.upgrade())
    }?;
    let mut guard = arc.lock().unwrap_or_else(|e| e.into_inner());
    Some(f(&mut guard))
}

pub(crate) fn latest_press_serial(
    display_ptr: usize,
    surface_protocol_id: u32,
) -> Option<WaylandCapturedSerial> {
    with_serials(display_ptr, |t| t.latest_press(surface_protocol_id)).flatten()
}

pub(crate) fn latest_popup_grab_serial(
    display_ptr: usize,
    surface_protocol_id: u32,
) -> Option<WaylandCapturedSerial> {
    with_serials(display_ptr, |t| t.latest_popup_grab(surface_protocol_id)).flatten()
}

pub(crate) fn latest_selection_serial(display_ptr: usize) -> Option<WaylandCapturedSerial> {
    with_serials(display_ptr, |t| t.latest_selection()).flatten()
}

pub(crate) fn latest_input_serial(display_ptr: usize) -> Option<WaylandCapturedSerial> {
    with_serials(display_ptr, |t| t.latest_input()).flatten()
}

pub(crate) fn record_live_serial_event(display_ptr: usize, event: WaylandSerialEvent) {
    if display_ptr == 0 {
        return;
    }
    let _ = with_serials(display_ptr, |t| {
        if !t.primary_active {
            t.apply_event(event);
        }
    });
}

pub(crate) fn note_surface_destroyed(display_ptr: usize, surface_protocol_id: u32) {
    let _ = with_serials(display_ptr, |t| t.on_surface_destroyed(surface_protocol_id));
}

pub(crate) fn query_outputs(display_ptr: usize) -> Option<Vec<WaylandOutputSnapshot>> {
    let weak = {
        let map = registry().lock().unwrap_or_else(|e| e.into_inner());
        map.get(&display_ptr).map(|e| Weak::clone(&e.monitors))
    }?;
    let arc = weak.upgrade()?;
    let guard = arc.lock().unwrap_or_else(|e| e.into_inner());
    Some(guard.iter().filter_map(OutputInfo::committed_snapshot).collect())
}

pub(crate) fn outputs_generation(display_ptr: usize) -> Option<u64> {
    let weak = {
        let map = registry().lock().unwrap_or_else(|e| e.into_inner());
        map.get(&display_ptr).map(|e| Weak::clone(&e.outputs_generation))
    }?;
    let arc = weak.upgrade()?;
    Some(arc.load(Ordering::Acquire))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serial_tracker_tracks_multiple_seats_and_removal_under_fxhash() {
        let mut tracker = WaylandSerialTracker::default();
        tracker.on_seat_added(1);
        tracker.on_seat_added(2);
        tracker.on_pointer_enter(1, 10);
        tracker.on_pointer_button(1, 100, true);
        tracker.on_touch_down(2, 10, 200);
        tracker.on_keyboard_enter(2, 20);
        tracker.on_keyboard_key(2, 300, true);

        // Seat 2 pressed surface 10 more recently than seat 1.
        assert_eq!(
            tracker.latest_press(10),
            Some(WaylandCapturedSerial {
                seat: 2,
                serial: 200,
                kind: WaylandSerialKind::Touch,
                source_surface: Some(10),
            }),
        );
        assert_eq!(
            tracker.latest_input(),
            Some(WaylandCapturedSerial {
                seat: 2,
                serial: 300,
                kind: WaylandSerialKind::Keyboard,
                source_surface: Some(20),
            }),
        );

        // Removing seat 2 falls back to seat 1's earlier press on surface 10 and clears surface 20.
        tracker.on_seat_removed(2);
        assert_eq!(
            tracker.latest_press(10),
            Some(WaylandCapturedSerial {
                seat: 1,
                serial: 100,
                kind: WaylandSerialKind::Pointer,
                source_surface: Some(10),
            }),
        );
        assert_eq!(tracker.latest_popup_grab(20), None);
        assert_eq!(tracker.latest_input().map(|s| s.seat), Some(1));
    }

    #[test]
    fn latest_selection_prefers_press_over_release_and_advances_on_new_press() {
        let mut tracker = WaylandSerialTracker::default();
        tracker.on_seat_added(1);
        tracker.on_pointer_enter(1, 10);

        // Release-only falls back to latest_input until a press arrives.
        tracker.on_pointer_button(1, 50, false);
        assert_eq!(tracker.latest_selection().map(|s| s.serial), Some(50));

        // Pointer press followed by release keeps the press serial for selection.
        tracker.on_pointer_button(1, 100, true);
        tracker.on_pointer_button(1, 101, false);
        assert_eq!(tracker.latest_selection().map(|s| (s.kind, s.serial)), Some((WaylandSerialKind::Pointer, 100)));
        assert_eq!(tracker.latest_input().map(|s| s.serial), Some(101));

        // Keyboard press followed by release keeps the key press serial.
        tracker.on_keyboard_enter(1, 10);
        tracker.on_keyboard_key(1, 200, true);
        tracker.on_keyboard_key(1, 201, false);
        assert_eq!(tracker.latest_selection().map(|s| (s.kind, s.serial)), Some((WaylandSerialKind::Keyboard, 200)));
        assert_eq!(tracker.latest_input().map(|s| s.serial), Some(201));

        // Touch down advances latest_selection; a subsequent pointer release does not overwrite it.
        tracker.on_touch_down(1, 10, 300);
        tracker.on_pointer_button(1, 301, false);
        assert_eq!(tracker.latest_selection().map(|s| (s.kind, s.serial)), Some((WaylandSerialKind::Touch, 300)));
        assert_eq!(tracker.latest_input().map(|s| s.serial), Some(301));

        // A newer press advances it again.
        tracker.on_pointer_button(1, 400, true);
        assert_eq!(tracker.latest_selection().map(|s| (s.kind, s.serial)), Some((WaylandSerialKind::Pointer, 400)));

        // Switching to a different surface without Leave clears stale press and input serials.
        tracker.on_pointer_enter(1, 20);
        assert_eq!(tracker.latest_selection(), None);
        assert_eq!(tracker.latest_input(), None);

        // Re-entering the same surface or entering keyboard on another surface keeps pointer press.
        tracker.on_pointer_button(1, 410, true);
        tracker.on_pointer_enter(1, 20);
        tracker.on_keyboard_enter(1, 30);
        assert_eq!(tracker.latest_selection().map(|s| s.serial), Some(410));

        // Switching keyboard to a different surface without Leave clears stale keyboard serial.
        tracker.on_keyboard_key(1, 420, true);
        tracker.on_keyboard_enter(1, 40);
        assert_eq!(tracker.latest_selection(), None);
    }
}