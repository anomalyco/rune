//! Unified logical focus, cross-surface `Tx::focus*` resolution, and key/IME forwarding for
//! shared-state [`PopupHost`] popups (#13824).

use rune_core::fx::FxHashMap;

use crate::runtime::api::shared_popup::{
    ForwardedParentKey, SharedPopupIme, SharedPopupInput, SharedPopupOp, SharedPopupOutcome,
    SharedPopupSyncReq, UnresolvedFocus, UnresolvedScroll, push_bounded_scroll,
};
use crate::runtime::shared_state::catch_unwind_erased;
use crate::time::Instant;
use crate::Tx;

use super::super::super::types::{PopupDismissReason, PopupId};
use super::super::content::PopupContent;
use super::super::PopupHost;
use super::dispatch::{finish_shared_input, mapped_surface_geom, prepare_and_present_shared};
use super::with_taken_content;

/// Which surface in a shared-popup group currently owns the single logical focus.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum SharedFocusOwner {
    /// No shared popup owns focus, and focus has not been explicitly moved back to the parent
    /// window while a grabbing popup is open (so a newly opened grabbing popup still receives its
    /// own OS-grabbed keys such as `Tab` and arrow keys).
    #[default]
    Unassigned,
    /// Focus was explicitly moved to an element in the parent window while a shared popup is open;
    /// keys arriving on a grabbing shared popup forward back to the parent window.
    Parent,
    /// An element inside this shared popup owns logical focus; keys, text, and IME arriving on the
    /// parent window forward to this popup even without an OS grab.
    Popup(PopupId),
}

/// Maximum chained focus reclaims when a popup's blur handler explicitly refocuses itself.
const MAX_FOCUS_RECLAIMS: usize = 4;

/// Per-host focus coordination state stored inside [`super::SharedHostState`].
#[derive(Default)]
pub(super) struct SharedFocusState {
    pub(super) owner: SharedFocusOwner,
    pub(super) blur_parent: bool,
    pub(super) parent_has_focus: bool,
    pub(super) parent_window_focused: bool,
    /// Unresolved `Tx::focus*` awaiting an unmapped popup (`None` = parent, `Some` = popup).
    pub(super) pending_focus: Option<(Option<PopupId>, UnresolvedFocus)>,
    pub(super) pending_to_parent: Option<UnresolvedFocus>,
    pub(super) pending_scrolls_from_parent: Vec<UnresolvedScroll>,
    pub(super) pending_scrolls_to_parent: Vec<UnresolvedScroll>,
    pub(super) keys_to_parent: Vec<ForwardedParentKey>,
    pub(super) seen_focus_gen: FxHashMap<PopupId, u64>,
    pub(super) resolved_parent_focus: bool,
    pub(super) grab_opened_since_sync: bool,
}

impl SharedFocusState {
    pub(super) fn on_popup_destroyed(&mut self, id: PopupId) {
        self.seen_focus_gen.remove(&id);
        if self.owner == SharedFocusOwner::Popup(id) {
            self.owner = SharedFocusOwner::Unassigned;
        }
    }

    pub(super) fn on_grabbing_popup_opened(&mut self) {
        self.grab_opened_since_sync = true;
        if self.owner == SharedFocusOwner::Parent {
            self.owner = SharedFocusOwner::Unassigned;
        }
    }
}

/// Returns whether shared popup `id` should report host keyboard focus to its accessibility
/// adapter, following unified logical focus while the parent window (or any popup in the group)
/// is active.
pub(super) fn shared_popup_a11y_focused(host: &PopupHost, id: PopupId, os_focused: bool) -> bool {
    let Some(shared) = host.shared.as_deref() else {
        return os_focused;
    };
    match shared.focus.owner {
        SharedFocusOwner::Popup(owner) if owner == id => {
            os_focused
                || shared.focus.parent_window_focused
                || host.entries.values().any(|e| e.state.holds_keyboard_focus())
        }
        SharedFocusOwner::Popup(_) | SharedFocusOwner::Parent => false,
        SharedFocusOwner::Unassigned => os_focused,
    }
}

/// Returns `true` when a key delivered to popup `id` (typically via an OS grab) should be
/// forwarded to the parent window because logical focus was moved back to the parent.
pub(super) fn should_forward_popup_key_to_parent(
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
pub(super) fn redirect_popup_key_target(host: &PopupHost, source_id: PopupId) -> PopupId {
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

fn shared_popup_ids_topmost_first(host: &PopupHost) -> Vec<PopupId> {
    host.order
        .iter()
        .copied()
        .rev()
        .filter(|id| {
            host.entries.get(id).is_some_and(|e| {
                e.state.is_open() && e.content.as_deref().is_some_and(PopupContent::is_shared)
            })
        })
        .collect()
}

fn has_unmapped_shared_popup(host: &PopupHost) -> bool {
    host.order.iter().any(|id| {
        host.entries.get(id).is_some_and(|e| {
            e.state.is_open()
                && !e.state.is_mapped()
                && e.content.as_deref().is_some_and(PopupContent::is_shared)
        })
    })
}

/// Keeps each open shared popup's `peer_focused` flag aligned with the group's single logical focus
/// owner, waking the topmost unfocused modal popup when the group becomes unfocused (#13899).
pub(super) fn sync_peer_focus_flags(host: &mut PopupHost) {
    let Some(shared) = host.shared.as_deref() else { return };
    let (owner, parent_has_focus) = (shared.focus.owner, shared.focus.parent_has_focus);
    let mut woke_modal = false;
    for &id in host.order.iter().rev() {
        let Some(entry) = host.entries.get_mut(&id) else { continue };
        if !entry.state.is_open() { continue; }
        let Some(content) = entry.content.as_deref_mut() else { continue };
        if !content.is_shared() { continue; }
        let held = match owner {
            SharedFocusOwner::Popup(owner_id) => owner_id != id,
            SharedFocusOwner::Parent => true,
            SharedFocusOwner::Unassigned => parent_has_focus,
        };
        let released = content.core_mut().set_shared_focus_held_by_peer(held);
        if released && !woke_modal && !content.core().has_focus() && content.core().has_window_modal() {
            content.mark_dirty();
            entry.frame_wait.on_new_work();
            woke_modal = true;
        }
    }
    if woke_modal {
        host.reset_frame_retry();
    }
}

fn mark_focus_gen_seen(host: &mut PopupHost, id: PopupId) {
    let fg = host.entries.get(&id).and_then(|e| e.content.as_deref()).map(|c| c.core().focus_gen());
    if let (Some(fg), Some(shared)) = (fg, host.shared.as_deref_mut()) {
        shared.focus.seen_focus_gen.insert(id, fg);
    }
}

/// Blurs shared popup `id` and returns `(mutated, reclaimed_focus)`.
fn blur_shared_popup<S: 'static>(
    state: &mut S,
    get_host: fn(&mut S) -> &mut PopupHost,
    id: PopupId,
    now: Instant,
) -> (bool, bool) {
    let (mapped, has_focus) = {
        let h = get_host(state);
        let hf = h.entries.get(&id).and_then(|e| e.content.as_deref())
            .is_some_and(|c| c.is_shared() && c.core().has_focus());
        (mapped_surface_geom(h, id), hf)
    };
    if !has_focus { return (false, false); }
    let Some((mutated, new_gen)) = with_taken_content(state, get_host, id, |s, content| {
        let _ = content.core_mut().set_shared_focus_held_by_peer(true);
        let m = content.blur_shared(s);
        (m, content.core().focus_gen())
    }) else {
        return (false, false);
    };
    if let Some(shared) = get_host(state).shared.as_deref_mut() {
        shared.focus.seen_focus_gen.insert(id, new_gen);
    }
    let Some((rect, scale)) = mapped else { return (mutated, false); };
    let (dark, srgb) = { let h = get_host(state); (h.system_dark, h.srgb_blend) };
    let flushed = with_taken_content(state, get_host, id, |s, content| {
        let m = content.flush_input_shared(s, rect, scale, dark, srgb, now);
        (m, content.core().focus_gen(), content.core().has_focus(), content.is_dirty())
    });
    let mut total_mut = mutated;
    let mut reclaimed = false;
    if let Some((fm, gen_after, has_focus_after, dirty)) = flushed {
        total_mut |= fm;
        reclaimed = has_focus_after;
        let h = get_host(state);
        // Only record the post-flush generation as seen when the popup stayed blurred, so an
        // explicit refocus (or newly opened modal) during blur is observed as a new claim.
        if !has_focus_after && let Some(shared) = h.shared.as_deref_mut() {
            shared.focus.seen_focus_gen.insert(id, gen_after);
        }
        if dirty {
            if let Some(entry) = h.entries.get_mut(&id) {
                entry.frame_wait.on_new_work();
            }
            h.reset_frame_retry();
        }
    }
    (total_mut, reclaimed)
}

fn blur_other_shared_popups<S: 'static>(
    state: &mut S,
    get_host: fn(&mut S) -> &mut PopupHost,
    keep: Option<PopupId>,
    now: Instant,
) -> (bool, Option<PopupId>) {
    sync_peer_focus_flags(get_host(state));
    let ids = shared_popup_ids_topmost_first(get_host(state));
    let mut mutated = false;
    let mut reclaimed = None;
    for id in ids {
        if Some(id) != keep {
            let (m, rec) = blur_shared_popup(state, get_host, id, now);
            mutated |= m;
            if rec && reclaimed.is_none() {
                reclaimed = Some(id);
            }
        }
    }
    (mutated, reclaimed)
}

fn claim_popup_focus<S: 'static>(
    state: &mut S,
    get_host: fn(&mut S) -> &mut PopupHost,
    mut id: PopupId,
    now: Instant,
) -> bool {
    let mut mutated = false;
    for depth in 0..=MAX_FOCUS_RECLAIMS {
        let need_window_focus = {
            let h = get_host(state);
            let Some(shared) = h.shared.as_deref_mut() else { return mutated };
            shared.focus.owner = SharedFocusOwner::Popup(id);
            shared.focus.blur_parent = true;
            shared.focus.parent_has_focus = false;
            shared.focus.pending_focus = None;
            shared.focus.parent_window_focused
                && h.entries.get(&id).is_some_and(|e| {
                    !e.state.holds_keyboard_focus()
                        && e.content.as_deref().is_some_and(|c| c.core().host.window_focused != Some(true))
                })
        };
        let (bm, reclaimed) = blur_other_shared_popups(state, get_host, Some(id), now);
        mutated |= bm;
        if let Some(reclaimer) = reclaimed && depth < MAX_FOCUS_RECLAIMS {
            mark_focus_gen_seen(get_host(state), reclaimer);
            id = reclaimer;
            continue;
        }
        if need_window_focus {
            mutated |= with_taken_content(state, get_host, id, |s, c| c.window_focus_shared(s, true))
                .unwrap_or(false);
        }
        break;
    }
    mutated
}

/// Tries to resolve and apply `req` in an open mapped shared popup (topmost first), skipping
/// `exclude`. Returns `(matched, mutated)`.
fn try_focus_in_popups<S: 'static>(
    state: &mut S,
    get_host: fn(&mut S) -> &mut PopupHost,
    req: &UnresolvedFocus,
    exclude: Option<PopupId>,
    now: Instant,
) -> (bool, bool) {
    let target = {
        let h = get_host(state);
        h.order.iter().copied().rev().find(|&id| {
            if Some(id) == exclude {
                return false;
            }
            h.entries.get(&id).is_some_and(|e| {
                e.state.is_mapped()
                    && e.content
                        .as_deref()
                        .is_some_and(|c| c.is_shared() && c.core().can_resolve_shared_focus(req))
            })
        })
    };
    let Some(id) = target else {
        return (false, false);
    };
    let Some((rect, scale)) = mapped_surface_geom(get_host(state), id) else {
        return (false, false);
    };
    let queued = with_taken_content(state, get_host, id, |_, content| {
        content.core_mut().queue_shared_focus_request(req.clone());
    })
    .is_some();
    if !queued {
        return (false, false);
    }
    let mut mutated = finish_shared_input(state, get_host, id, rect, scale, now, false);
    let focused = get_host(state)
        .entries
        .get(&id)
        .and_then(|e| e.content.as_deref())
        .is_some_and(|c| c.core().has_focus());
    if focused {
        mutated |= claim_popup_focus(state, get_host, id, now);
        return (true, mutated);
    }
    (false, mutated)
}

/// Observes focus changes and unresolved `Tx::focus*` requests on shared popup `id` after its
/// `RuntimeCore` finishes a frame or input step.
pub(super) fn observe_popup_focus<S: 'static>(
    state: &mut S,
    get_host: fn(&mut S) -> &mut PopupHost,
    id: PopupId,
    now: Instant,
) -> bool {
    let (claimed, lost, unresolved, unresolved_scrolls) = {
        let h = get_host(state);
        let Some(content) = h.entries.get_mut(&id).and_then(|e| e.content.as_deref_mut()) else {
            return false;
        };
        if !content.is_shared() {
            return false;
        }
        let focus_gen = content.core().focus_gen();
        let has_focus = content.core().has_focus();
        let unresolved = content.core_mut().take_unresolved_shared_focus();
        let unresolved_scrolls = content.core_mut().take_unresolved_shared_scrolls();
        let Some(shared) = h.shared.as_deref_mut() else {
            return false;
        };
        let prev_gen = shared.focus.seen_focus_gen.insert(id, focus_gen);
        let gen_changed = prev_gen != Some(focus_gen);
        let claimed = gen_changed && has_focus;
        let lost = !has_focus && shared.focus.owner == SharedFocusOwner::Popup(id);
        if lost {
            shared.focus.owner = SharedFocusOwner::Unassigned;
        }
        (claimed, lost, unresolved, unresolved_scrolls)
    };
    if lost {
        sync_peer_focus_flags(get_host(state));
    }
    let mut mutated = false;
    if claimed {
        mutated |= claim_popup_focus(state, get_host, id, now);
    }
    if let Some(req) = unresolved {
        let (matched, m) = try_focus_in_popups(state, get_host, &req, Some(id), now);
        mutated |= m;
        if !matched {
            let h = get_host(state);
            let wait = has_unmapped_shared_popup(h);
            if let Some(shared) = h.shared.as_deref_mut() {
                if wait {
                    (shared.focus.pending_focus, shared.focus.pending_to_parent) = (Some((Some(id), req)), None);
                } else {
                    (shared.focus.pending_focus, shared.focus.pending_to_parent) = (None, Some(req));
                }
            }
        }
    }
    if !unresolved_scrolls.is_empty() {
        let (unmatched, m) =
            super::scroll::route_scrolls_to_popups(state, get_host, unresolved_scrolls, Some(id), now);
        mutated |= m;
        if !unmatched.is_empty()
            && let Some(shared) = get_host(state).shared.as_deref_mut()
        {
            for req in unmatched {
                push_bounded_scroll(&mut shared.focus.pending_scrolls_to_parent, req);
            }
        }
    }
    mutated
}

fn present_dirty_shared_popups<S: 'static>(
    state: &mut S,
    get_host: fn(&mut S) -> &mut PopupHost,
    now: Instant,
) -> bool {
    let work: Vec<(PopupId, super::super::super::types::PopupAnchorRect, f32)> = {
        let h = get_host(state);
        h.order
            .iter()
            .copied()
            .filter_map(|id| {
                let entry = h.entries.get(&id)?;
                if !entry.state.is_mapped() {
                    return None;
                }
                let content = entry.content.as_deref()?;
                if !content.is_shared() || (!content.is_dirty() && !content.has_pending_input()) {
                    return None;
                }
                Some((id, entry.state.rect()?, entry.effective_scale(h.scale_factor)))
            })
            .collect()
    };
    let mut mutated = false;
    for (id, rect, scale) in work {
        let (m, _) = prepare_and_present_shared(state, get_host, id, None, rect, scale, now);
        mutated |= m;
    }
    mutated
}

fn sync_owner_window_focus<S: 'static>(
    state: &mut S,
    get_host: fn(&mut S) -> &mut PopupHost,
    parent_window_focused: bool,
    now: Instant,
) -> bool {
    let target = {
        let h = get_host(state);
        let Some(shared) = h.shared.as_deref_mut() else {
            return false;
        };
        shared.focus.parent_window_focused = parent_window_focused;
        let SharedFocusOwner::Popup(id) = shared.focus.owner else {
            return false;
        };
        let Some(entry) = h.entries.get(&id) else {
            return false;
        };
        if entry.state.holds_keyboard_focus() {
            return false;
        }
        let Some(content) = entry.content.as_deref() else {
            return false;
        };
        let want = Some(parent_window_focused);
        if content.core().host.window_focused == want {
            return false;
        }
        Some((id, mapped_surface_geom(h, id)))
    };
    let Some((id, mapped)) = target else {
        return false;
    };
    let m = with_taken_content(state, get_host, id, |s, content| {
        content.window_focus_shared(s, parent_window_focused)
    })
    .unwrap_or(false);
    if let Some((rect, scale)) = mapped {
        finish_shared_input(state, get_host, id, rect, scale, now, m)
    } else {
        m
    }
}

fn collect_outcome(host: &mut PopupHost, mutated: bool, handled: bool) -> SharedPopupOutcome {
    let (
        owner,
        blur_parent,
        resolved_parent_focus,
        focus_to_parent,
        scrolls_to_parent,
        keys_to_parent,
    ) = match host.shared.as_deref_mut() {
        Some(shared) => (
            shared.focus.owner,
            std::mem::take(&mut shared.focus.blur_parent),
            std::mem::take(&mut shared.focus.resolved_parent_focus),
            shared.focus.pending_to_parent.take(),
            std::mem::take(&mut shared.focus.pending_scrolls_to_parent),
            std::mem::take(&mut shared.focus.keys_to_parent),
        ),
        None => return SharedPopupOutcome { mutated, handled, ..Default::default() },
    };

    let mut popup_focused = false;
    let mut ime: Option<SharedPopupIme> = None;
    if let SharedFocusOwner::Popup(id) = owner {
        let root_rect = host.root_relative_rect(id);
        let bleed = host.effective_shadow_insets(id);
        if let Some(entry) = host.entries.get_mut(&id)
            && entry.state.is_open()
            && let Some(content) = entry.content.as_deref_mut()
            && content.is_shared()
            && content.core().has_focus()
        {
            popup_focused = true;
            let origin = root_rect.map(|r| (r.x() - bleed, r.y() - bleed));
            ime = Some(content.snapshot_ime_shared(origin));
        } else if let Some(shared) = host.shared.as_deref_mut() {
            shared.focus.owner = SharedFocusOwner::Unassigned;
            sync_peer_focus_flags(host);
        }
    }

    SharedPopupOutcome {
        mutated,
        handled,
        popup_focused,
        blur_parent: blur_parent && popup_focused,
        resolved_parent_focus,
        focus_to_parent,
        scrolls_to_parent,
        keys_to_parent,
        ime,
    }
}

fn run_guarded<S: 'static, R: Default>(
    state: &mut S,
    get_host: fn(&mut S) -> &mut PopupHost,
    f: impl FnOnce(&mut S) -> R,
) -> Option<R> {
    {
        let shared = get_host(state).shared.as_deref_mut()?;
        if shared.syncing {
            return None;
        }
        shared.syncing = true;
    }
    let mut f = Some(f);
    let mut out = R::default();
    let panic = catch_unwind_erased(&mut || {
        if let Some(run) = f.take() {
            out = run(state);
        }
    });
    if let Some(shared) = get_host(state).shared.as_deref_mut() {
        shared.syncing = false;
    }
    if let Some(payload) = panic {
        std::panic::resume_unwind(payload);
    }
    Some(out)
}

fn handle_sync<S: 'static>(
    state: &mut S,
    get_host: fn(&mut S) -> &mut PopupHost,
    req: SharedPopupSyncReq,
    tx: &mut Tx,
) -> SharedPopupOutcome {
    get_host(state).sync_parent_headless_env(
        req.parent_clock,
        req.parent_memory_clipboard.as_ref(),
    );
    if get_host(state).shared.is_none() {
        let _ = get_host(state).schedule_retry_wake(tx);
        return SharedPopupOutcome::default();
    }

    let mut mutated = false;
    let now = get_host(state).clock.now();

    // 1. Apply parent-side focus claim before dispatching new popup events or resolving a
    //    same-handler `tx.focus(popup_key)`.
    let grab_just_opened = get_host(state).shared.as_deref_mut().is_some_and(|sh| {
        sh.focus.parent_has_focus = req.parent_has_focus;
        sh.focus.parent_window_focused = req.parent_window_focused;
        std::mem::take(&mut sh.focus.grab_opened_since_sync)
    });
    if req.parent_claimed_focus && !grab_just_opened {
        let m = run_guarded(state, get_host, |s| {
            if let Some(shared) = get_host(s).shared.as_deref_mut() {
                shared.focus.pending_focus = None;
                if matches!(shared.focus.owner, SharedFocusOwner::Popup(_)) {
                    shared.focus.owner = SharedFocusOwner::Parent;
                }
                shared.focus.blur_parent = false;
            }
            let (mut bm, reclaimed) = blur_other_shared_popups(s, get_host, None, now);
            if let Some(reclaimer) = reclaimed {
                mark_focus_gen_seen(get_host(s), reclaimer);
                bm |= claim_popup_focus(s, get_host, reclaimer, now);
            }
            bm
        })
        .unwrap_or(false);
        mutated |= m;
    }

    if let Some(shared) = get_host(state).shared.as_deref_mut() {
        if let Some(unresolved) = req.parent_unresolved_focus {
            shared.focus.pending_focus = Some((None, unresolved));
        }
        for scroll in req.parent_unresolved_scrolls {
            push_bounded_scroll(&mut shared.focus.pending_scrolls_from_parent, scroll);
        }
    }

    // 2. Drain backend events, run shared popup views/handlers, and present dirty popups.
    mutated |= PopupHost::sync_shared_inner(state, get_host, Some(req.parent_commit_gen));

    // 3. Resolve any pending `tx.focus` from the parent window (including into a popup just opened
    //    and mapped in step 2) and keep the focused ungrabbed popup's `window_focused` in sync.
    let post_mut = run_guarded(state, get_host, |s| {
        let now = get_host(s).clock.now();
        let mut m = false;
        let pending = get_host(s)
            .shared
            .as_deref_mut()
            .and_then(|sh| sh.focus.pending_focus.take());
        if let Some((source, focus_req)) = pending {
            let (matched, fm) = try_focus_in_popups(s, get_host, &focus_req, source, now);
            m |= fm;
            let h = get_host(s);
            let wait = !matched && has_unmapped_shared_popup(h);
            if let Some(sh) = h.shared.as_deref_mut() {
                if matched {
                    sh.focus.resolved_parent_focus |= source.is_none();
                } else if wait {
                    sh.focus.pending_focus = Some((source, focus_req));
                } else if source.is_some() {
                    sh.focus.pending_to_parent = Some(focus_req);
                }
            }
        }
        let pending_scrolls = get_host(s)
            .shared
            .as_deref_mut()
            .map(|sh| std::mem::take(&mut sh.focus.pending_scrolls_from_parent))
            .unwrap_or_default();
        if !pending_scrolls.is_empty() {
            let (unmatched, sm) =
                super::scroll::route_scrolls_to_popups(s, get_host, pending_scrolls, None, now);
            m |= sm;
            let h = get_host(s);
            if !unmatched.is_empty()
                && has_unmapped_shared_popup(h)
                && let Some(sh) = h.shared.as_deref_mut()
            {
                for scroll in unmatched {
                    push_bounded_scroll(&mut sh.focus.pending_scrolls_from_parent, scroll);
                }
            }
        }
        m |= sync_owner_window_focus(s, get_host, req.parent_window_focused, now);
        m |= present_dirty_shared_popups(s, get_host, now);
        get_host(s).sync_a11y();
        m
    })
    .unwrap_or(false);
    mutated |= post_mut;

    let h = get_host(state);
    let _ = h.schedule_retry_wake(tx);
    collect_outcome(h, mutated, false)
}

fn handle_forward_input<S: 'static>(
    state: &mut S,
    get_host: fn(&mut S) -> &mut PopupHost,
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

fn handle_blur_all<S: 'static>(
    state: &mut S,
    get_host: fn(&mut S) -> &mut PopupHost,
    tx: &mut Tx,
) -> SharedPopupOutcome {
    let mutated = run_guarded(state, get_host, |s| {
        let now = get_host(s).clock.now();
        if let Some(shared) = get_host(s).shared.as_deref_mut() {
            shared.focus.owner = SharedFocusOwner::Parent;
            shared.focus.parent_has_focus = true;
            shared.focus.blur_parent = false;
            shared.focus.pending_focus = None;
        }
        let (mut m, reclaimed) = blur_other_shared_popups(s, get_host, None, now);
        if let Some(reclaimer) = reclaimed {
            mark_focus_gen_seen(get_host(s), reclaimer);
            m |= claim_popup_focus(s, get_host, reclaimer, now);
        }
        m |= present_dirty_shared_popups(s, get_host, now);
        get_host(s).sync_a11y();
        m
    })
    .unwrap_or(false);
    let h = get_host(state);
    let _ = h.schedule_retry_wake(tx);
    collect_outcome(h, mutated, true)
}

pub(super) fn run_shared_popup_op<S: 'static>(
    state: &mut S,
    get_host: fn(&mut S) -> &mut PopupHost,
    op: SharedPopupOp,
    tx: &mut Tx,
) -> SharedPopupOutcome {
    match op {
        SharedPopupOp::Sync(req) => handle_sync(state, get_host, req, tx),
        SharedPopupOp::ForwardInput(input) => handle_forward_input(state, get_host, input, tx),
        SharedPopupOp::BlurAll => handle_blur_all(state, get_host, tx),
    }
}
