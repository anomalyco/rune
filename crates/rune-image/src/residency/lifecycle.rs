//! Global GPU residency promotion, O(visible) frame-end enforcement, idle/unseen rest demotion, OS
//! memory-pressure eviction, device-shared tail accounting, scope migration, and test hooks for
//! [`super::BudgetCoordinator`].

use std::sync::Arc;

use super::{
    DeferredAction, EndFrameBudgetPlan, GpuHeadControl, HeadKey, HeadLookup, HeadState,
    ResidencyEvent, atlas_scope, coordinator, device_scope, gpu_budget_active, run_actions,
};

/// Touches `(scope, source_id, generation)` for `atlas_id`, promoting it from `Volatile` back to
/// `Resident` (`NonVolatile`) if needed. If the OS emptied a volatile Metal texture, releases it
/// and returns [`HeadLookup::Purged`].
#[doc(hidden)]
pub fn touch_or_promote_head(
    scope: u64,
    source_id: u64,
    generation: u64,
    atlas_id: u64,
) -> HeadLookup {
    if !gpu_budget_active() {
        return HeadLookup::Missing;
    }
    let key = HeadKey { scope, source_id };
    let promote_ctrl = {
        let mut c = coordinator().lock().unwrap_or_else(|e| e.into_inner());
        let Some(slot) = c.heads.slot_of(&key) else {
            return HeadLookup::Missing;
        };
        let (state, alloc_id) = {
            let r = c.heads.get_slot(slot);
            if r.generation != generation {
                return HeadLookup::Missing;
            }
            (r.state, r.alloc_id)
        };
        match state {
            HeadState::Resident => {
                c.touch_and_note_drawn_slot(slot, key, atlas_id);
                return HeadLookup::Resident(alloc_id);
            }
            HeadState::Volatile => {
                #[cfg(any(test, feature = "test-hooks"))]
                {
                    let r = c.heads.get_slot(slot);
                    if r.control.is_none() && r.mock_purged {
                        let _removed = c.remove_slot(slot, true);
                        return HeadLookup::Purged;
                    }
                }
                c.heads.get_slot(slot).control.clone()
            }
        }
    };

    // Invoke Metal `setPurgeableState(.nonVolatile)` strictly outside the global lock.
    let intact = promote_ctrl
        .as_ref()
        .is_none_or(|ctrl| ctrl.make_non_volatile());

    let mut actions = Vec::new();
    let result = {
        let mut c = coordinator().lock().unwrap_or_else(|e| e.into_inner());
        if intact {
            let matched = c.heads.slot_of(&key).and_then(|slot| {
                let r = c.heads.get_slot(slot);
                (r.generation == generation).then_some((slot, r.alloc_id))
            });
            if let Some((slot, alloc_id)) = matched {
                c.touch_and_note_drawn_slot(slot, key, atlas_id);
                let _excess = c.enforce_locked(Some(key), Some(atlas_id), &mut actions);
                HeadLookup::Resident(alloc_id)
            } else {
                HeadLookup::Missing
            }
        } else {
            if let Some(rec) = c.remove_head_rec(&key, true)
                && let Some(ctrl) = rec.control
            {
                actions.push(DeferredAction::Release(ctrl));
            } else if let Some(ctrl) = promote_ctrl {
                actions.push(DeferredAction::Release(ctrl));
            }
            HeadLookup::Purged
        }
    };
    run_actions(actions);
    result
}

/// Counts [`crate::Image::warm`] as a recency use for any resident/volatile head of `source_id`,
/// promoting a volatile head back to resident when possible, in O(scopes_for_source) time.
pub(crate) fn touch_warm_source(source_id: u64) {
    if !gpu_budget_active() {
        return;
    }
    let to_promote: Vec<(HeadKey, u64, Option<Arc<dyn GpuHeadControl>>)> = {
        let mut c = coordinator().lock().unwrap_or_else(|e| e.into_inner());
        let Some(scopes) = c.scopes_by_source.get(&source_id).cloned() else {
            return;
        };
        let touch = c.next_clock();
        let mut promote = Vec::new();
        for &scope in scopes.as_slice() {
            let key = HeadKey { scope, source_id };
            let Some(slot) = c.heads.slot_of(&key) else {
                continue;
            };
            let (state, generation, ctrl) = {
                let r = c.heads.get_slot(slot);
                (r.state, r.generation, r.control.clone())
            };
            c.set_slot_state(slot, state, Some(touch));
            if state == HeadState::Volatile {
                promote.push((key, generation, ctrl));
            }
        }
        promote
    };
    if to_promote.is_empty() {
        return;
    }
    let mut actions = Vec::new();
    for (key, generation, ctrl) in to_promote {
        let intact = ctrl.as_ref().is_none_or(|h| h.make_non_volatile());
        let mut c = coordinator().lock().unwrap_or_else(|e| e.into_inner());
        if intact {
            if let Some(slot) = c.heads.slot_of(&key)
                && c.heads.get_slot(slot).generation == generation
            {
                let touch = c.next_clock();
                c.set_slot_state(slot, HeadState::Resident, Some(touch));
                // Do not protect an undrawn head promoted by `warm()`: `last_touch` already gives
                // it newest-LRU priority when `budget.resident` can fit it, while `resident == 0`
                // stays strictly bounded.
                let _excess = c.enforce_locked(None, None, &mut actions);
            }
        } else if let Some(rec) = c.remove_head_rec(&key, true)
            && let Some(old_ctrl) = rec.control
        {
            actions.push(DeferredAction::Release(old_ctrl));
        }
    }
    run_actions(actions);
}

/// Immediately releases any undrawn head belonging to a dropped `FrameInner` (`source_id`), or
/// queues it for O(dead) end-of-frame reaping if currently drawn/pinned, and logs a `SourceDropped`
/// event for atlases in O(1).
pub(crate) fn on_source_dropped(source_id: u64) {
    if !gpu_budget_active() {
        return;
    }
    let mut actions = Vec::new();
    {
        let mut c = coordinator().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(scopes) = c.scopes_by_source.get(&source_id).cloned() {
            for &scope in scopes.as_slice() {
                let key = HeadKey { scope, source_id };
                if let Some(slot) = c.heads.slot_of(&key) {
                    if c.heads.get_slot(slot).is_drawn_now() {
                        c.dead_heads.push(key);
                    } else if let Some(removed) = c.remove_slot(slot, false)
                        && let Some(ctrl) = removed.control
                    {
                        actions.push(DeferredAction::Release(ctrl));
                    }
                }
            }
        }
        c.push_event(ResidencyEvent::SourceDropped { source_id });
    }
    run_actions(actions);
}

/// Returns whether the configured budget can retain an undrawn head of `head_bytes` (in either
/// `resident` or `volatile`), avoiding useless eager uploads when `budget == { 0, 0 }`.
pub(crate) fn can_retain_undrawn_head(head_bytes: u64) -> bool {
    if !gpu_budget_active() {
        return false;
    }
    let c = coordinator().lock().unwrap_or_else(|e| e.into_inner());
    let Some(budget) = c.budget else {
        return false;
    };
    budget.resident >= head_bytes || budget.volatile >= head_bytes
}

/// Returns the current monotonic residency event sequence number (used to initialize new atlases).
pub(crate) fn current_event_seq() -> u64 {
    if !gpu_budget_active() {
        return 0;
    }
    let c = coordinator().lock().unwrap_or_else(|e| e.into_inner());
    c.next_event_seq
}

/// Drains head-eviction (for `scope`) and source-drop events since `*cursor`, advancing `*cursor`.
/// Returns `Err(())` only if `*cursor` fell behind the bounded event ring, signalling the caller
/// to perform a one-shot resync scan.
pub(crate) fn drain_events_since(cursor: &mut u64, scope: u64) -> Result<Vec<ResidencyEvent>, ()> {
    if !gpu_budget_active() {
        return Ok(Vec::new());
    }
    let c = coordinator().lock().unwrap_or_else(|e| e.into_inner());
    if *cursor >= c.next_event_seq {
        return Ok(Vec::new());
    }
    let oldest = c.events.front().map_or(c.next_event_seq, |&(seq, _)| seq);
    if *cursor + 1 < oldest {
        *cursor = c.next_event_seq;
        return Err(());
    }
    let mut out = Vec::new();
    for &(seq, ev) in &c.events {
        if seq <= *cursor {
            continue;
        }
        match ev {
            ResidencyEvent::HeadEvicted { scope: ev_scope, .. } if ev_scope == scope => {
                out.push(ev);
            }
            ResidencyEvent::SourceDropped { .. } => {
                out.push(ev);
            }
            ResidencyEvent::HeadEvicted { .. } => {}
        }
    }
    *cursor = c.next_event_seq;
    Ok(out)
}

impl super::BudgetCoordinator {
    fn clear_pinned_for_atlas(&mut self, atlas_id: u64, keep_drawn: bool) {
        let Self { heads, atlas_pinned, dirty_pinned_atlases, .. } = self;
        dirty_pinned_atlases.remove(atlas_id);
        if let Some(pinned) = atlas_pinned.get_mut(&atlas_id) {
            for key in pinned.drain(..) {
                if let Some(rec) = heads.get_mut(&key)
                    && !(keep_drawn && rec.drawn_this_frame.contains(atlas_id))
                {
                    rec.pinned_for_submit.remove(atlas_id);
                }
            }
        }
    }

    fn pin_shown_for_submit(&mut self, atlas_id: u64) {
        let Self { heads, atlas_shown, atlas_pinned, dirty_shown_atlases, dirty_pinned_atlases, .. } = self;
        let Some(shown) = atlas_shown.get_mut(&atlas_id) else { return; };
        if dirty_shown_atlases.remove(atlas_id) {
            shown.retain(|k| heads.get(k).is_some_and(|r| r.shown_last_frame.contains(atlas_id)));
        }
        if shown.is_empty() { return; }
        let pinned = atlas_pinned.entry(atlas_id).or_default();
        if dirty_pinned_atlases.remove(atlas_id) {
            pinned.retain(|k| heads.get(k).is_some_and(|r| r.pinned_for_submit.contains(atlas_id)));
        }
        for &key in shown.iter() {
            if let Some(rec) = heads.get_mut(&key)
                && rec.pinned_for_submit.insert(atlas_id)
            {
                pinned.push(key);
            }
        }
        if pinned.is_empty() && pinned.capacity() == 0 {
            atlas_pinned.remove(&atlas_id);
        }
    }
}

/// Completes a frame for `atlas_id` in O(visible + evicted + dead) time: reaps dead handles,
/// enforces the global `resident` and `volatile` caps (never evicting heads drawn in this frame),
/// and shifts `drawn_this_frame` into `shown_last_frame` (and `pinned_for_submit` when
/// `defer_unpin_until_submit` is true so GPU textures stay pinned until `queue.submit` finishes).
#[doc(hidden)]
pub fn finish_atlas_frame(atlas_id: u64, defer_unpin_until_submit: bool) -> EndFrameBudgetPlan {
    if !gpu_budget_active() {
        return EndFrameBudgetPlan::default();
    }
    let mut actions = Vec::new();
    let excess_tail_bytes = {
        let mut c = coordinator().lock().unwrap_or_else(|e| e.into_inner());
        c.clear_pinned_for_atlas(atlas_id, defer_unpin_until_submit);
        // Enforce BEFORE clearing `drawn_this_frame` so anything drawn in this frame is strictly
        // protected from eviction on this frame's `end_frame`.
        let excess = c.enforce_locked(None, None, &mut actions);
        c.finish_frame_lists(atlas_id, defer_unpin_until_submit, true);
        excess
    };
    run_actions(actions);
    EndFrameBudgetPlan { excess_tail_bytes }
}

/// Merges `atlas_id`'s `drawn_this_frame` heads into `shown_last_frame` (and `pinned_for_submit`
/// when `defer_unpin_until_submit` is true) without clearing previously shown heads or running
/// budget enforcement.
pub(crate) fn merge_atlas_frame(atlas_id: u64, defer_unpin_until_submit: bool) {
    if !gpu_budget_active() {
        return;
    }
    let mut c = coordinator().lock().unwrap_or_else(|e| e.into_inner());
    c.finish_frame_lists(atlas_id, defer_unpin_until_submit, false);
}

/// Pins heads shown in `atlas_id`'s latest finished frame until GPU submission finishes so
/// concurrent background uploads cannot evict or volatilize textures referenced by the frame about
/// to submit. Strictly O(visible).
#[doc(hidden)]
pub fn pin_atlas_for_submit(atlas_id: u64) {
    if !gpu_budget_active() {
        return;
    }
    let mut c = coordinator().lock().unwrap_or_else(|e| e.into_inner());
    c.pin_shown_for_submit(atlas_id);
}

/// Releases `atlas_id`'s GPU-submission draw pins once `queue.submit` completes (or on renderer
/// drop). Strictly O(visible).
#[doc(hidden)]
pub fn unpin_atlas_after_submit(atlas_id: u64) {
    if !gpu_budget_active() {
        return;
    }
    let mut c = coordinator().lock().unwrap_or_else(|e| e.into_inner());
    c.clear_pinned_for_atlas(atlas_id, false);
}

/// Idle rest (`GiveBackUnused`) under a budget: keeps heads drawn in `atlas_id`'s last frame
/// resident, and demotes all other heads belonging to `scope` (not drawn/shown by any other
/// window) to `Volatile` (or frees them on non-purgeable backends / when `budget.volatile == 0`).
#[doc(hidden)]
pub fn demote_unshown_heads_for_atlas(atlas_id: u64, scope: u64) {
    demote_heads_for_atlas_inner(atlas_id, scope, false);
}

/// Unseen rest (`GiveBackAll` / hidden / minimized / covered) under a budget: marks ALL heads
/// belonging to `scope` (that are not currently drawn/shown by another visible window) `Volatile`
/// (or frees them on non-purgeable backends / when `budget.volatile == 0`).
#[doc(hidden)]
pub fn demote_all_heads_for_atlas(atlas_id: u64, scope: u64) {
    demote_heads_for_atlas_inner(atlas_id, scope, true);
}

fn clear_atlas_refs_locked(c: &mut super::BudgetCoordinator, atlas_id: u64) {
    let shown = c.atlas_shown.remove(&atlas_id);
    let drawn = c.atlas_drawn.remove(&atlas_id);
    let pinned = c.atlas_pinned.remove(&atlas_id);
    c.dirty_shown_atlases.remove(atlas_id); c.dirty_pinned_atlases.remove(atlas_id);
    for key in shown
        .into_iter()
        .flatten()
        .chain(drawn.into_iter().flatten())
        .chain(pinned.into_iter().flatten())
    {
        if let Some(rec) = c.heads.get_mut(&key) {
            rec.shown_last_frame.remove(atlas_id);
            rec.drawn_this_frame.remove(atlas_id);
            rec.pinned_for_submit.remove(atlas_id);
        }
    }
}

fn demote_heads_for_atlas_inner(atlas_id: u64, scope: u64, include_shown: bool) {
    if !gpu_budget_active() {
        return;
    }
    let mut actions = Vec::new();
    {
        let mut c = coordinator().lock().unwrap_or_else(|e| e.into_inner());
        let Some(budget) = c.budget else { return };
        c.reap_dead_heads(&mut actions);
        if include_shown {
            clear_atlas_refs_locked(&mut c, atlas_id);
        }
        let targets: Vec<HeadKey> = c
            .heads
            .iter()
            .filter(|(k, r)| {
                k.scope == scope
                    && r.state == HeadState::Resident
                    && !r.is_drawn_now()
                    && r.shown_last_frame.is_empty()
            })
            .map(|(&k, _)| k)
            .collect();
        for key in targets {
            let Some(slot) = c.heads.slot_of(&key) else {
                continue;
            };
            let can_volatile = budget.volatile > 0 && c.heads.get_slot(slot).supports_purgeable;
            if can_volatile {
                c.set_slot_state(slot, HeadState::Volatile, None);
                let rec = c.heads.get_slot(slot);
                if let Some(ctrl) = rec.control.clone() {
                    actions.push(DeferredAction::SetVolatile(key, rec.generation, ctrl));
                }
            } else if let Some(rec) = c.remove_slot(slot, true)
                && let Some(ctrl) = rec.control
            {
                actions.push(DeferredAction::Release(ctrl));
            }
        }
        let _excess = c.enforce_locked(None, (!include_shown).then_some(atlas_id), &mut actions);
    }
    run_actions(actions);
}

/// Critical OS memory pressure: frees all `Volatile` heads and all offscreen heads of `scope`
/// immediately (and all heads of `atlas_id` when `unseen` is true).
#[doc(hidden)]
pub fn evict_heads_on_critical_pressure(atlas_id: u64, scope: u64, unseen: bool) {
    if !gpu_budget_active() {
        return;
    }
    let mut actions = Vec::new();
    {
        let mut c = coordinator().lock().unwrap_or_else(|e| e.into_inner());
        if unseen {
            clear_atlas_refs_locked(&mut c, atlas_id);
        }
        let targets: Vec<HeadKey> = c
            .heads
            .iter()
            .filter(|(k, r)| {
                r.state == HeadState::Volatile
                    || (k.scope == scope && !r.is_drawn_now() && r.shown_last_frame.is_empty())
            })
            .map(|(&k, _)| k)
            .collect();
        for key in targets {
            if let Some(rec) = c.remove_head_rec(&key, true)
                && let Some(ctrl) = rec.control
            {
                actions.push(DeferredAction::Release(ctrl));
            }
        }
    }
    run_actions(actions);
}

/// Evicts every head belonging to GPU `device_key` (called on device loss or shutdown).
#[doc(hidden)]
pub fn evict_device(device_key: u64) {
    let scope = device_scope(device_key);
    let mut actions = Vec::new();
    {
        let mut c = coordinator().lock().unwrap_or_else(|e| e.into_inner());
        let keys: Vec<HeadKey> = c
            .heads
            .iter()
            .filter_map(|(&k, _)| (k.scope == scope).then_some(k))
            .collect();
        for key in keys {
            if let Some(rec) = c.remove_head_rec(&key, true)
                && let Some(ctrl) = rec.control
            {
                actions.push(DeferredAction::Release(ctrl));
            }
        }
    }
    run_actions(actions);
    evict_device_tails(device_key);
}

/// Registers a device-shared fixed-size tail page in [`crate::GpuStats::tail_bytes`].
#[doc(hidden)]
pub fn register_device_tail_page(device_key: u64, page_id: u64, bytes: u64) {
    let mut c = coordinator().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(prev) = c.device_tail_pages.insert((device_key, page_id), bytes) {
        c.device_tail_bytes = c.device_tail_bytes.saturating_sub(prev);
    }
    c.device_tail_bytes = c.device_tail_bytes.saturating_add(bytes);
}

/// Unregisters a freed device-shared tail page from [`crate::GpuStats::tail_bytes`].
#[doc(hidden)]
pub fn unregister_device_tail_page(device_key: u64, page_id: u64) {
    let mut c = coordinator().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(prev) = c.device_tail_pages.remove(&(device_key, page_id)) {
        c.device_tail_bytes = c.device_tail_bytes.saturating_sub(prev);
    }
}

/// Clears all device-shared tail pages belonging to `device_key` (on device loss or shutdown).
#[doc(hidden)]
pub fn evict_device_tails(device_key: u64) {
    let mut c = coordinator().lock().unwrap_or_else(|e| e.into_inner());
    let mut removed = 0u64;
    c.device_tail_pages.retain(|&(dk, _), &mut bytes| {
        if dk == device_key {
            removed = removed.saturating_add(bytes);
            false
        } else {
            true
        }
    });
    c.device_tail_bytes = c.device_tail_bytes.saturating_sub(removed);
}

/// Migrates atlas-scoped head records to `new_scope` when an `ImageAtlas` binds to a live GPU
/// device key after frame 0 placement, avoiding duplicate or orphaned entries.
pub(crate) fn migrate_scope(old_scope: u64, new_scope: u64) {
    if old_scope == new_scope || !gpu_budget_active() {
        return;
    }
    let mut actions = Vec::new();
    let mut to_promote = Vec::new();
    {
        let mut c = coordinator().lock().unwrap_or_else(|e| e.into_inner());
        let old_keys: Vec<HeadKey> = c
            .heads
            .iter()
            .filter_map(|(&k, _)| (k.scope == old_scope).then_some(k))
            .collect();
        for old_key in old_keys {
            let Some(old_rec) = c.remove_head_rec(&old_key, false) else { continue };
            let new_key = HeadKey { scope: new_scope, source_id: old_key.source_id };
            if let Some(new_slot) = c.heads.slot_of(&new_key) {
                let old_active = old_rec.state == HeadState::Resident
                    || !old_rec.drawn_this_frame.is_empty()
                    || !old_rec.shown_last_frame.is_empty();
                let protect_shown = !old_rec.shown_last_frame.is_empty();
                let (merged_touch, cur_state) = {
                    let existing = c.heads.get_slot(new_slot);
                    (existing.last_touch.max(old_rec.last_touch), existing.state)
                };
                c.set_slot_state(new_slot, cur_state, Some(merged_touch));
                for &aid in old_rec.drawn_this_frame.as_slice() {
                    c.note_drawn_slot(new_slot, new_key, aid);
                }
                for &aid in old_rec.pinned_for_submit.as_slice() {
                    if c.heads.get_slot_mut(new_slot).pinned_for_submit.insert(aid) {
                        c.atlas_pinned.entry(aid).or_default().push(new_key);
                    }
                }
                for &aid in old_rec.shown_last_frame.as_slice() {
                    if c.heads.get_slot_mut(new_slot).shown_last_frame.insert(aid) {
                        c.atlas_shown.entry(aid).or_default().push(new_key);
                    }
                }
                let ex = c.heads.get_slot_mut(new_slot);
                if ex.control.is_none() && old_rec.control.is_some() {
                    ex.control = old_rec.control;
                    ex.supports_purgeable = old_rec.supports_purgeable;
                } else if let Some(ctrl) = old_rec.control {
                    actions.push(DeferredAction::Release(ctrl));
                }
                if cur_state == HeadState::Volatile && old_active {
                    to_promote.push((new_key, ex.generation, ex.alloc_id, ex.control.clone(), protect_shown));
                }
            } else {
                for &aid in old_rec.drawn_this_frame.as_slice() { c.atlas_drawn.entry(aid).or_default().push(new_key); }
                for &aid in old_rec.pinned_for_submit.as_slice() { c.atlas_pinned.entry(aid).or_default().push(new_key); }
                for &aid in old_rec.shown_last_frame.as_slice() { c.atlas_shown.entry(aid).or_default().push(new_key); }
                c.insert_head_rec(new_key, old_rec);
            }
        }
        if to_promote.is_empty() {
            let _excess = c.enforce_locked(None, None, &mut actions);
        }
    }
    if !to_promote.is_empty() {
        let checked: Vec<_> = to_promote
            .into_iter()
            .map(|(k, g, a, ctrl, prot)| (k, g, a, ctrl.as_ref().is_none_or(|h| h.make_non_volatile()), ctrl, prot))
            .collect();
        let mut c = coordinator().lock().unwrap_or_else(|e| e.into_inner());
        let mut protected = Vec::new();
        for (key, generation, alloc_id, intact, ctrl, protect_shown) in checked {
            let Some(slot) = c.heads.slot_of(&key) else { continue };
            let (matches, is_volatile) = {
                let r = c.heads.get_slot(slot);
                let matches = r.generation == generation
                    && r.alloc_id == alloc_id
                    && match (&r.control, &ctrl) {
                        (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                        (None, None) => true,
                        _ => false,
                    };
                (matches, r.state == HeadState::Volatile)
            };
            if !matches { continue; }
            if intact {
                if is_volatile {
                    let touch = c.next_clock();
                    c.set_slot_state(slot, HeadState::Resident, Some(touch));
                    if protect_shown { protected.push(key); }
                }
            } else if let Some(rec) = c.remove_slot(slot, true)
                && let Some(old_ctrl) = rec.control.or(ctrl)
            {
                actions.push(DeferredAction::Release(old_ctrl));
            }
        }
        for &k in &protected { if let Some(r) = c.heads.get_mut(&k) { r.drawn_this_frame.insert(u64::MAX); } }
        let _excess = c.enforce_locked(None, None, &mut actions);
        for &k in &protected { if let Some(r) = c.heads.get_mut(&k) { r.drawn_this_frame.remove(u64::MAX); } }
    }
    run_actions(actions);
}

/// Removes an `ImageAtlas`'s page accounting and atlas-scoped heads when cleared or dropped, and
/// also evicts offscreen device-scoped heads in `scope` when `evict_scope_offscreen` is true.
pub(crate) fn unregister_atlas(atlas_id: u64, scope: u64, evict_scope_offscreen: bool) {
    let local_scope = atlas_scope(atlas_id);
    let mut actions = Vec::new();
    {
        let mut c = coordinator().lock().unwrap_or_else(|e| e.into_inner());
        let mut removed_tails = 0u64;
        c.atlas_tail_pages.retain(|&(aid, _), &mut bytes| {
            if aid == atlas_id {
                removed_tails = removed_tails.saturating_add(bytes);
                false
            } else {
                true
            }
        });
        c.atlas_tail_bytes = c.atlas_tail_bytes.saturating_sub(removed_tails);

        let mut removed_unmanaged = 0u64;
        c.unmanaged_pages.retain(|&(aid, _), &mut bytes| {
            if aid == atlas_id {
                removed_unmanaged = removed_unmanaged.saturating_add(bytes);
                false
            } else {
                true
            }
        });
        c.unmanaged_bytes = c.unmanaged_bytes.saturating_sub(removed_unmanaged);

        clear_atlas_refs_locked(&mut c, atlas_id);

        let drop_keys: Vec<HeadKey> = c
            .heads
            .iter()
            .filter_map(|(&k, r)| {
                let drop_local = k.scope == local_scope;
                let drop_device_offscreen = evict_scope_offscreen
                    && k.scope == scope
                    && !r.is_drawn_now()
                    && r.shown_last_frame.is_empty();
                (drop_local || drop_device_offscreen).then_some(k)
            })
            .collect();
        for key in drop_keys {
            if let Some(rec) = c.remove_head_rec(&key, true)
                && let Some(ctrl) = rec.control
            {
                actions.push(DeferredAction::Release(ctrl));
            }
        }
    }
    run_actions(actions);
}

/// Synchronizes `atlas_id`'s fallback per-atlas tail pages and unmanaged `Pixels` pages with the
/// global stats. Device-shared tail pages are accounted via [`register_device_tail_page`].
pub(crate) fn sync_atlas_pages(
    atlas_id: u64,
    tail_pages: &[(u64, u64)],
    unmanaged_pages: &[(u64, u64)],
) {
    let mut c = coordinator().lock().unwrap_or_else(|e| e.into_inner());
    let mut removed_tails = 0u64;
    c.atlas_tail_pages.retain(|&(aid, _), &mut bytes| {
        if aid == atlas_id {
            removed_tails = removed_tails.saturating_add(bytes);
            false
        } else {
            true
        }
    });
    c.atlas_tail_bytes = c.atlas_tail_bytes.saturating_sub(removed_tails);
    for &(page_id, bytes) in tail_pages {
        if let Some(prev) = c.atlas_tail_pages.insert((atlas_id, page_id), bytes) {
            c.atlas_tail_bytes = c.atlas_tail_bytes.saturating_sub(prev);
        }
        c.atlas_tail_bytes = c.atlas_tail_bytes.saturating_add(bytes);
    }

    let mut removed_unmanaged = 0u64;
    c.unmanaged_pages.retain(|&(aid, _), &mut bytes| {
        if aid == atlas_id {
            removed_unmanaged = removed_unmanaged.saturating_add(bytes);
            false
        } else {
            true
        }
    });
    c.unmanaged_bytes = c.unmanaged_bytes.saturating_sub(removed_unmanaged);
    for &(page_id, bytes) in unmanaged_pages {
        if let Some(prev) = c.unmanaged_pages.insert((atlas_id, page_id), bytes) {
            c.unmanaged_bytes = c.unmanaged_bytes.saturating_sub(prev);
        }
        c.unmanaged_bytes = c.unmanaged_bytes.saturating_add(bytes);
    }
}

/// Returns total non-volatile resident head bytes currently tracked for `scope` in O(1).
pub(crate) fn resident_bytes_for_atlas(_atlas_id: u64, scope: u64) -> u64 {
    let c = coordinator().lock().unwrap_or_else(|e| e.into_inner());
    c.resident_bytes_by_scope.get(&scope).copied().unwrap_or(0)
}

/// Test hook: asks Metal (`setPurgeableState(.empty)`) or the CPU mock to empty every currently
/// `Volatile` head texture, returning how many volatile heads were emptied.
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)]
pub fn purge_all_volatile_for_test() -> usize {
    let targets: Vec<Option<Arc<dyn GpuHeadControl>>> = {
        let mut c = coordinator().lock().unwrap_or_else(|e| e.into_inner());
        let mut out = Vec::new();
        for rec in c.heads.values_mut() {
            if rec.state == HeadState::Volatile {
                if rec.control.is_none() {
                    rec.mock_purged = true;
                }
                out.push(rec.control.clone());
            }
        }
        out
    };
    let mut count = 0usize;
    for ctrl in targets {
        if let Some(ctrl) = ctrl {
            if ctrl.purge_empty_for_test() {
                count += 1;
            }
        } else {
            count += 1;
        }
    }
    count
}

/// Test hook: enables or disables simulated purgeable (`volatile`) support for CPU-only `ImageAtlas`
/// tests without a Metal GPU.
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)]
pub fn set_mock_purgeable_for_test(enabled: bool) {
    let mut c = coordinator().lock().unwrap_or_else(|e| e.into_inner());
    c.mock_purgeable = enabled;
}

/// Test hook: inspects the current [`HeadState`] of `source_id` across the process, if tracked.
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)]
pub fn head_state_for_test(source_id: u64) -> Option<HeadState> {
    let c = coordinator().lock().unwrap_or_else(|e| e.into_inner());
    let scope = c.scopes_by_source.get(&source_id)?.as_slice().first().copied()?;
    c.heads.get(&HeadKey { scope, source_id }).map(|r| r.state)
}

/// Test hook: clears the process-wide budget and all tracked residency entries between tests.
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)]
pub fn reset_residency_for_test() {
    let mut actions = Vec::new();
    {
        let mut c = coordinator().lock().unwrap_or_else(|e| e.into_inner());
        c.budget = None;
        super::BUDGET_ACTIVE.store(false, std::sync::atomic::Ordering::Release);
        c.clock = 0;
        c.mock_purgeable = false;
        c.resident_lru.clear();
        c.volatile_lru.clear();
        c.skip_scratch.clear();
        c.scopes_by_source.clear();
        c.resident_head_bytes = 0;
        c.volatile_head_bytes = 0;
        c.resident_bytes_by_scope.clear();
        c.atlas_drawn.clear();
        c.atlas_shown.clear();
        c.atlas_pinned.clear();
        c.dirty_shown_atlases = Default::default(); c.dirty_pinned_atlases = Default::default();
        c.dead_heads.clear();
        c.events.clear();
        c.next_event_seq = 0;
        c.device_tail_pages.clear();
        c.device_tail_bytes = 0;
        c.atlas_tail_pages.clear();
        c.atlas_tail_bytes = 0;
        c.unmanaged_pages.clear();
        c.unmanaged_bytes = 0;
        for rec in c.heads.drain_records() {
            if let Some(ctrl) = rec.control {
                actions.push(DeferredAction::Release(ctrl));
            }
        }
    }
    run_actions(actions);
    crate::gpu_upload::set_allowed_gpu_uploaders_for_test(None);
    crate::gpu_upload::on_budget_cleared();
}
