//! Wayland `zwp_keyboard_shortcuts_inhibit_manager_v1` per-surface lifecycle and watchdog hook.

use rune_wayland::wp::keyboard_shortcuts_inhibit::zv1::client::zwp_keyboard_shortcuts_inhibit_manager_v1::ZwpKeyboardShortcutsInhibitManagerV1;
use rune_wayland::wp::keyboard_shortcuts_inhibit::zv1::client::zwp_keyboard_shortcuts_inhibitor_v1::ZwpKeyboardShortcutsInhibitorV1;

use super::super::layer_shell_machine::shortcuts_inhibit as shortcuts_inhibit_machine;
use super::*;

/// Per-surface `zwp_keyboard_shortcuts_inhibitor_v1` slot shared between [`State`] on the event
/// loop thread and the exclusive-keyboard stall watchdog thread so a stall release can destroy
/// the live inhibitor under the watchdog mutex without ever double-destroying or creating two
/// inhibitors for one surface.
///
/// Lock order: this is always a leaf lock — never lock `SharedGlobals` or `KeyWatchdog` while
/// holding it.
#[derive(Default)]
#[doc(hidden)] pub struct ShortcutsInhibitorSlot {
    #[doc(hidden)] pub state: shortcuts_inhibit_machine::State,
    #[doc(hidden)] pub inhibitor: Option<ZwpKeyboardShortcutsInhibitorV1>,
}

impl ShortcutsInhibitorSlot {
    #[doc(hidden)] pub fn create_if_requested(
        &mut self,
        manager: &ZwpKeyboardShortcutsInhibitManagerV1,
        surface: &WlSurface,
        seat: &WlSeat,
        qh: &QueueHandle<State>,
    ) -> bool {
        let mut sent = false;
        for effect in shortcuts_inhibit_machine::step(
            &mut self.state,
            shortcuts_inhibit_machine::Event::Set { inhibit: true, manager_available: true },
        ) {
            if effect == shortcuts_inhibit_machine::Effect::Create {
                self.inhibitor = Some(manager.inhibit_shortcuts(surface, seat, qh, ()));
                sent = true;
            }
        }
        sent
    }

    #[doc(hidden)] pub fn apply_set(
        &mut self,
        inhibit: bool,
        manager: Option<&ZwpKeyboardShortcutsInhibitManagerV1>,
        surface: &WlSurface,
        seat: Option<&WlSeat>,
        qh: &QueueHandle<State>,
    ) -> bool {
        let can_create = manager.is_some() && seat.is_some();
        let mut sent = false;
        for effect in shortcuts_inhibit_machine::step(
            &mut self.state,
            shortcuts_inhibit_machine::Event::Set { inhibit, manager_available: can_create },
        ) {
            match effect {
                shortcuts_inhibit_machine::Effect::Create => {
                    if let (Some(mgr), Some(seat)) = (manager, seat) {
                        self.inhibitor = Some(mgr.inhibit_shortcuts(surface, seat, qh, ()));
                        sent = true;
                    }
                }
                shortcuts_inhibit_machine::Effect::Destroy => {
                    if let Some(inhibitor) = self.inhibitor.take() {
                        inhibitor.destroy();
                        sent = true;
                    }
                }
            }
        }
        sent
    }

    #[doc(hidden)] pub fn watchdog_release(&mut self) -> bool {
        let mut destroyed = false;
        for effect in shortcuts_inhibit_machine::step(
            &mut self.state,
            shortcuts_inhibit_machine::Event::WatchdogRelease,
        ) {
            if effect == shortcuts_inhibit_machine::Effect::Destroy
                && let Some(inhibitor) = self.inhibitor.take()
            {
                inhibitor.destroy();
                destroyed = true;
            }
        }
        destroyed
    }

    #[doc(hidden)] pub fn end(&mut self) -> bool {
        let mut destroyed = false;
        for effect in shortcuts_inhibit_machine::step(
            &mut self.state,
            shortcuts_inhibit_machine::Event::End,
        ) {
            if effect == shortcuts_inhibit_machine::Effect::Destroy
                && let Some(inhibitor) = self.inhibitor.take()
            {
                inhibitor.destroy();
                destroyed = true;
            }
        }
        destroyed
    }
}

impl Dispatch<ZwpKeyboardShortcutsInhibitorV1, ()> for State {
    fn event(
        _: &mut Self,
        _: &ZwpKeyboardShortcutsInhibitorV1,
        _: <ZwpKeyboardShortcutsInhibitorV1 as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl State {
    #[doc(hidden)] pub fn end_shortcuts_inhibit(&self) -> bool {
        crate::sync::lock_unpoisoned(&self.shortcuts_inhibit).end()
    }
}

impl LayerSurface {
    /// True when this is a layer-shell surface that can take keyboard focus and holds its own
    /// bound `wl_seat`.
    fn can_inhibit_shortcuts(&self) -> bool {
        matches!(self.role, role::SurfaceRole::Layer(_)) && self.supports_keys()
    }

    /// Whether this surface can inhibit compositor keyboard shortcuts via
    /// `zwp_keyboard_shortcuts_inhibit_manager_v1`. Reads the shared registry without binding the
    /// manager.
    pub fn supports_shortcuts_inhibit(&self) -> bool {
        self.can_inhibit_shortcuts() && self.globals.has_shortcuts_inhibit_manager()
    }

    /// Applies `inhibit` to this surface immediately without committing or waiting for a frame,
    /// and returns whether shortcut inhibition is currently supported for this surface.
    pub fn set_inhibit_shortcuts(&mut self, inhibit: bool) -> bool {
        self.options.inhibit_shortcuts = inhibit;
        if !self.can_inhibit_shortcuts() {
            return false;
        }
        if self.state.readiness.closed() || self.state.readiness.closing() {
            if self.state.end_shortcuts_inhibit() {
                self.flush_checked();
            }
            return self.globals.has_shortcuts_inhibit_manager();
        }
        let need_create = inhibit
            && crate::sync::lock_unpoisoned(&self.state.shortcuts_inhibit).state
                == shortcuts_inhibit_machine::State::Idle;
        let manager = if need_create { self.globals.shortcuts_inhibit_manager() } else { None };
        let manager_available = if need_create {
            manager.is_some()
        } else {
            self.globals.has_shortcuts_inhibit_manager()
        };
        let seat = if need_create { self.globals.primary_seat() } else { None };
        let qh = self.queue.handle();
        let sent = crate::sync::lock_unpoisoned(&self.state.shortcuts_inhibit).apply_set(
            inhibit,
            manager.as_ref(),
            &self.surface,
            seat.as_ref(),
            &qh,
        );
        if sent {
            self.flush_checked();
        }
        manager_available
    }

    /// Restores the shortcut inhibitor on `request_keys` when `options.inhibit_shortcuts` is true
    /// and an earlier stall-watchdog release destroyed the previous inhibitor. Caller flushes the
    /// queue immediately afterward.
    #[doc(hidden)] pub fn restore_shortcuts_inhibit_on_key_request(&mut self) {
        if !self.options.inhibit_shortcuts
            || self.state.readiness.closed()
            || self.state.readiness.closing()
            || !self.can_inhibit_shortcuts()
        {
            return;
        }
        let is_idle = crate::sync::lock_unpoisoned(&self.state.shortcuts_inhibit).state
            == shortcuts_inhibit_machine::State::Idle;
        if !is_idle {
            return;
        }
        let Some(seat) = self.globals.primary_seat() else { return };
        let Some(manager) = self.globals.shortcuts_inhibit_manager() else { return };
        let qh = self.queue.handle();
        let _ = crate::sync::lock_unpoisoned(&self.state.shortcuts_inhibit)
            .create_if_requested(&manager, &self.surface, &seat, &qh);
    }
}
