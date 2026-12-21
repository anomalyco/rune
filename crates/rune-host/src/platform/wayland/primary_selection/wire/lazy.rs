//! Claiming the primary selection without its text, and handing the text over once a peer's
//! `send` (or a middle click of our own) asks for it, so a selection over unbuilt rows costs
//! nothing until pasted.

use super::machine::{self, Effect, Event, SourceId};
use super::{Availability, CONTROLLERS, DisplaySlot, latest_selection};

/// Result of claiming the primary selection without its text (`try_claim`).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum ClaimDispatch {
    /// Our source; its text is asked for (`take_wanted`) when a peer wants it.
    Claimed(SourceId),
    /// Handled without a source (no input serial yet, or the display is gone).
    Skipped,
    /// No `zwp_primary_selection_v1` here: the caller writes the text through its fallback.
    Fallback,
}

/// Takes the primary selection via `zwp_primary_selection_v1` without its text, which
/// `take_wanted` reports a peer asking for and `provide` hands over. `Fallback` off Wayland or
/// when the compositor lacks the protocol.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
#[doc(hidden)] pub fn try_claim() -> ClaimDispatch {
    if !super::has_any_controller() { return ClaimDispatch::Fallback; }
    CONTROLLERS.try_with(|map| {
        let mut map = map.borrow_mut();
        let Some(DisplaySlot::Live(controller)) = map.values_mut().next() else {
            return ClaimDispatch::Fallback;
        };
        controller.dispatch_pending();
        if controller.is_dead() || controller.state.machine.availability() == Availability::Dead {
            return ClaimDispatch::Skipped;
        }
        let serial = latest_selection(controller.display_ptr).map(|c| (c.seat, c.serial));
        let qh = controller.queue.handle();
        let effects = machine::step(&mut controller.state.machine, Event::RequestClaim { serial });
        let claimed = effects.iter().find_map(|e| match e {
            Effect::SetSelection { source_id, .. } => Some(*source_id),
            _ => None,
        });
        controller.state.apply_effects(effects, &qh, None, None, true);
        if claimed.is_some() { controller.state.selection_lost = false; }
        if controller.state.needs_flush {
            controller.state.needs_flush = false;
            controller.queue.flush().ok();
        }
        claimed.map_or(ClaimDispatch::Skipped, ClaimDispatch::Claimed)
    }).unwrap_or(ClaimDispatch::Fallback)
}

/// Hands the text `take_wanted` asked for to the peers (and our own paste) waiting on `source_id`.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
#[inline]
#[doc(hidden)] pub fn provide(source_id: SourceId, text: Option<String>) {
    if !super::has_any_controller() { return; }
    CONTROLLERS.try_with(|map| {
        for slot in map.borrow_mut().values_mut() {
            if let DisplaySlot::Live(controller) = slot && !controller.is_dead() {
                let qh = controller.queue.handle();
                let effects = machine::step(&mut controller.state.machine, Event::Provide { source_id, text: text.clone() });
                controller.state.apply_effects(effects, &qh, None, None, true);
                if controller.state.needs_flush {
                    controller.state.needs_flush = false;
                    controller.queue.flush().ok();
                }
            }
        }
    }).ok();
}

/// The lazy source whose text a peer asked for since the last call, if any.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
#[inline]
#[doc(hidden)] pub fn take_wanted() -> Option<SourceId> {
    if !super::has_any_controller() { return None; }
    CONTROLLERS.try_with(|map| {
        map.borrow_mut().values_mut().find_map(|slot| match slot {
            DisplaySlot::Live(controller) => controller.state.wanted.take(),
            DisplaySlot::Unavailable => None,
        })
    }).ok().flatten()
}
