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

/// Advertises `source_id`'s MIME types on a newly created `zwp_primary_selection_source_v1`,
/// firing `on_lost` on any superseded multi-MIME offer.
pub(super) fn advertise_source_mimes(
    source: &super::ZwpPrimarySelectionSourceV1,
    source_offers: &rune_core::fx::FxHashMap<SourceId, rune_transfer::ClipboardOffer>,
    source_id: SourceId,
) {
    for (&sid, prev) in source_offers {
        if sid != source_id {
            prev.fire_lost();
        }
    }
    if let Some(offer) = source_offers.get(&source_id) {
        let mut has_plain = false;
        let mut has_utf8_string = false;
        for mime in offer.formats() {
            if rune_transfer::clipboard::is_plain_text_mime(mime) {
                has_plain = true;
            }
            if mime == "UTF8_STRING" {
                has_utf8_string = true;
            }
            source.offer(mime.to_owned());
        }
        if has_plain && !has_utf8_string {
            source.offer("UTF8_STRING".to_owned());
        }
    } else {
        for mime in super::OFFERED_MIMES {
            source.offer(mime.to_owned());
        }
    }
}

/// Serves one `zwp_primary_selection_source_v1.send` request from a multi-MIME `ClipboardOffer`.
pub(super) fn send_offer_mime(
    state: &mut super::QueueState,
    offer: &rune_transfer::ClipboardOffer,
    mime_type: &str,
    fd: std::os::fd::OwnedFd,
) {
    if state.machine.active_writers >= machine::MAX_CONCURRENT_WRITERS {
        return;
    }
    let Some(bytes) = offer.resolve(mime_type) else {
        return;
    };
    let done_tx = state.writer_done_tx.clone();
    if let Some(writer) = super::ActiveWriter::spawn(
        "rune-primary-write",
        fd,
        std::sync::Arc::from(bytes),
        rune_transfer::clipboard::MAX_FORMAT_BYTES,
        super::PIPE_WRITE_TIMEOUT,
        move || {
            done_tx.send(()).ok();
        },
    ) {
        state.machine.active_writers += 1;
        state.writers.push(writer);
    }
}

/// Publishes a multi-MIME [`ClipboardOffer`](rune_transfer::ClipboardOffer) as the Wayland primary
/// selection via `zwp_primary_selection_v1`. Returns `Err(offer)` when no
/// `zwp_primary_selection_v1` controller is available so the caller can fall back to the
/// `rune-primary` worker (data-control or X11).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
#[doc(hidden)] pub fn try_claim_offer(
    offer: rune_transfer::ClipboardOffer,
) -> Result<ClaimDispatch, rune_transfer::ClipboardOffer> {
    if !super::has_any_controller() { return Err(offer); }
    let mut slot_offer = Some(offer);
    let res = CONTROLLERS.try_with(|map| {
        let mut map = map.borrow_mut();
        let Some(DisplaySlot::Live(controller)) = map.values_mut().next() else {
            return None;
        };
        let Some(offer) = slot_offer.take() else {
            return Some(ClaimDispatch::Skipped);
        };
        controller.dispatch_pending();
        if controller.is_dead() || controller.state.machine.availability() == Availability::Dead {
            offer.fire_lost();
            return Some(ClaimDispatch::Skipped);
        }
        let serial = latest_selection(controller.display_ptr).map(|c| (c.seat, c.serial));
        let qh = controller.queue.handle();
        let effects = machine::step(&mut controller.state.machine, Event::RequestClaim { serial });
        let claimed = effects.iter().find_map(|e| match e {
            Effect::SetSelection { source_id, .. } => Some(*source_id),
            _ => None,
        });
        if let Some(source_id) = claimed {
            controller.state.source_offers.insert(source_id, offer);
        } else {
            offer.fire_lost();
        }
        controller.state.apply_effects(effects, &qh, None, None, true);
        let claimed = claimed.filter(|source_id| {
            if controller.state.sources.contains_key(source_id) {
                controller.state.selection_lost = false;
                true
            } else {
                if let Some(uncreated) = controller.state.source_offers.remove(source_id) {
                    uncreated.fire_lost();
                }
                false
            }
        });
        if controller.state.needs_flush {
            controller.state.needs_flush = false;
            controller.queue.flush().ok();
        }
        Some(claimed.map_or(ClaimDispatch::Skipped, ClaimDispatch::Claimed))
    }).ok().flatten();
    match (res, slot_offer) {
        (Some(dispatch), _) => Ok(dispatch),
        (None, Some(offer)) => Err(offer),
        (None, None) => Ok(ClaimDispatch::Skipped),
    }
}
