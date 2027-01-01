//! Key-routing queries and parent-to-popup input forwarding for shared-state [`PopupHost`] popups.

use crate::Tx;
use crate::runtime::api::shared_popup::{SharedPopupInput, SharedPopupOutcome};

use super::super::super::super::types::{PopupDismissReason, PopupId};
use super::super::super::PopupHost;
use super::super::super::content::PopupContent;
use super::super::dispatch::{finish_shared_input, mapped_surface_geom};
use super::super::with_taken_content;
use super::{SharedFocusOwner, collect_outcome, present_dirty_shared_popups, run_guarded};

/// Returns `true` when a key delivered to popup `id` (typically via an OS grab) should be
/// forwarded to the parent window because logical focus was moved back to the parent.
pub(in super::super) fn should_forward_popup_key_to_parent(
    host: &PopupHost,
    id: PopupId,
    is_dismiss_escape: bool,
) -> bool {
    if is_dismiss_escape {
        return false;
    }
    let Some(shared) = host.shared.as_deref() else {
        return false;
    };
    if shared.focus.owner != SharedFocusOwner::Parent {
        return false;
    }
    !host
        .entries
        .get(&id)
        .and_then(|e| e.content.as_deref())
        .is_some_and(|c| c.core().has_focus())
}

/// Returns the shared popup that should receive a key arriving on `source_id` when another open
/// mapped shared popup owns logical focus.
pub(in super::super) fn redirect_popup_key_target(host: &PopupHost, source_id: PopupId) -> PopupId {
    let Some(shared) = host.shared.as_deref() else {
        return source_id;
    };
    if let SharedFocusOwner::Popup(owner) = shared.focus.owner
        && owner != source_id
        && host.entries.get(&owner).is_some_and(|e| {
            e.state.is_mapped() && e.content.as_deref().is_some_and(PopupContent::is_shared)
        })
    {
        return owner;
    }
    source_id
}

pub(super) fn handle_forward_input<S: 'static>(
    state: &mut S,
    get_host: &dyn Fn(&mut S) -> &mut PopupHost,
    input: SharedPopupInput,
    tx: &mut Tx,
) -> SharedPopupOutcome {
    let res = run_guarded(state, get_host, |s| {
        let (id, rect, scale, dismiss_on_escape, dark, srgb, now) = {
            let h = get_host(s);
            let Some(shared) = h.shared.as_deref() else {
                return (false, false);
            };
            let SharedFocusOwner::Popup(id) = shared.focus.owner else {
                return (false, false);
            };
            let Some(entry) = h.entries.get(&id) else {
                return (false, false);
            };
            if !entry.state.is_open()
                || !entry.content.as_deref().is_some_and(|c| c.is_shared() && c.core().has_focus())
            {
                return (false, false);
            }
            let Some((rect, scale)) = mapped_surface_geom(h, id) else {
                return (false, false);
            };
            (id, rect, scale, entry.dismiss_on_escape, h.system_dark, h.srgb_blend, h.clock.now())
        };

        let is_plain_escape = match &input {
            SharedPopupInput::Key { ev, repeat: false, .. } => {
                ev.key == crate::Key::Escape && ev.mods == crate::Mods::default()
            }
            SharedPopupInput::Physical {
                event: crate::PhysicalInput::Key { pressed: true, repeat: false, .. },
                key: Some(ev),
                ..
            } => ev.key == crate::Key::Escape && ev.mods == crate::Mods::default(),
            _ => false,
        };

        let delivered = with_taken_content(s, get_host, id, |st, content| {
            let m1 = content.ensure_laid_out_shared(st, rect, scale, dark, srgb, now);
            let (queued, m2) = content.forward_input_shared(st, input, dismiss_on_escape);
            (queued, m1 || m2)
        });
        let mut mutated = match delivered {
            Some((true, m)) => finish_shared_input(s, get_host, id, rect, scale, now, m),
            Some((false, m)) => {
                if is_plain_escape && dismiss_on_escape {
                    get_host(s).dismiss(id, PopupDismissReason::Escape);
                }
                m
            }
            None => return (false, false),
        };
        mutated |= present_dirty_shared_popups(s, get_host, now);
        get_host(s).sync_a11y();
        (true, mutated)
    });

    let (handled, mutated) = res.unwrap_or((false, false));
    let h = get_host(state);
    let _ = h.schedule_retry_wake(tx);
    collect_outcome(h, mutated, handled)
}
