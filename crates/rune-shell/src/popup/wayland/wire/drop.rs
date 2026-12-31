//! Bridges mapped, non-passive Wayland `xdg_popup` surfaces onto the display's shared
//! `wl_data_device` controller (`platform::wayland::drop::wire::overlay`).
//!
//! Sharing the display's single `wl_data_device` per `wl_seat` avoids competing with regular
//! windows and layer-shell overlays on compositors that deliver drag-and-drop events only to the
//! first `wl_data_device` bound by a client.

use rune_transfer::drag_out::DragOperation;

use crate::el::DropFeedback;
use crate::platform::wayland::drop::types::DropInterest;
use crate::platform::wayland::drop::wire::overlay as overlay_drop;
use crate::popup::host::backend::PopupDropInterest;
use crate::runtime::Waker;
use crate::window::FileStep;

use super::controller::DisplayPopups;
use super::try_with_live_controller;
use super::types::{WirePopupEvent, WirePopupKey};

fn to_wayland_interest(interest: PopupDropInterest) -> DropInterest {
    DropInterest {
        files: interest.files,
        text: interest.text,
        mimes: false,
    }
}

/// Registers, updates, or unregisters `key`'s `wl_surface` on `display_ptr`'s shared
/// `wl_data_device` controller.
#[doc(hidden)] pub fn set_drop_interest(
    display_ptr: usize,
    key: WirePopupKey,
    interest: PopupDropInterest,
    wake: Option<Waker>,
) {
    if interest.is_empty() {
        let removed = try_with_live_controller(display_ptr, |c| {
            let dead = c.is_dead();
            c.drop_regs.remove(&key).map(|reg| (reg, dead))
        })
        .flatten();
        if let Some((reg, dead)) = removed {
            overlay_drop::unregister(reg, !dead);
        }
        return;
    }

    let wl_interest = to_wayland_interest(interest);
    let wake_for_update = wake.clone();
    let need_surface = try_with_live_controller(display_ptr, |c| {
        if c.is_dead() {
            return None;
        }
        if let Some(reg) = c.drop_regs.get(&key) {
            overlay_drop::set_interest(reg, wl_interest);
            if let Some(w) = wake_for_update {
                overlay_drop::set_wake(reg, w);
            }
            return None;
        }
        c.popups.get(&key).map(|p| p.surface_protocol_id)
    })
    .flatten();

    let Some(surface_id) = need_surface else {
        return;
    };
    // Register outside `popup::wayland::wire::CONTROLLERS` in case creating the shared drop
    // controller performs a Wayland registry roundtrip.
    let Some(reg) = overlay_drop::register(display_ptr, surface_id, wake, false, wl_interest)
    else {
        return;
    };
    let mut leftover = Some(reg);
    let mut live = true;
    try_with_live_controller(display_ptr, |c| {
        live = !c.is_dead();
        if live
            && c.popups
                .get(&key)
                .is_some_and(|p| p.surface_protocol_id == surface_id)
            && let Some(reg) = leftover.take()
            && let Some(prev) = c.drop_regs.insert(key, reg)
        {
            leftover = Some(prev);
        }
    });
    if let Some(reg) = leftover {
        overlay_drop::unregister(reg, live);
    }
}

/// Syncs `key`'s hovered [`DropFeedback`] to `wl_data_offer.accept` / `set_actions`.
#[doc(hidden)] pub fn set_drop_feedback(
    display_ptr: usize,
    key: WirePopupKey,
    feedback: Option<&DropFeedback>,
) {
    try_with_live_controller(display_ptr, |c| {
        if let Some(reg) = c.drop_regs.get(&key) {
            overlay_drop::set_feedback(reg, feedback, c.dead);
        }
    });
}

/// Resolves or cancels a pending Wayland v3 `Ask` drop on `key`.
#[doc(hidden)] pub fn finish_drop(
    display_ptr: usize,
    key: WirePopupKey,
    action: Option<DragOperation>,
) {
    try_with_live_controller(display_ptr, |c| {
        if let Some(reg) = c.drop_regs.get(&key) {
            overlay_drop::finish_drop(reg, action, c.dead);
        }
    });
}

impl DisplayPopups {
    pub(super) fn pump_drop_regs(&mut self) {
        if self.drop_regs.is_empty() {
            return;
        }
        let mut ready: Vec<(WirePopupKey, Vec<FileStep>)> = Vec::new();
        let mut lost = false;
        for (&key, reg) in &self.drop_regs {
            let (steps, reg_lost) = overlay_drop::pump(reg, true, self.dead);
            if reg_lost {
                lost = true;
            }
            if !steps.is_empty() {
                ready.push((key, steps));
            }
        }
        for (key, steps) in ready {
            for step in steps {
                self.state.push_event(
                    key.host_id,
                    WirePopupEvent::FileDrop {
                        id: key.popup_id,
                        step: Box::new(step),
                    },
                );
            }
        }
        if lost {
            self.dead = true;
            self.notify_display_lost_once();
        }
    }

    pub(super) fn unregister_drop_reg(&mut self, key: WirePopupKey, dead: bool) {
        if let Some(reg) = self.drop_regs.remove(&key) {
            overlay_drop::unregister(reg, !dead);
        }
    }

    pub(super) fn unregister_all_drop_regs(&mut self, dead: bool) {
        for (_, reg) in self.drop_regs.drain() {
            overlay_drop::unregister(reg, !dead);
        }
    }
}
