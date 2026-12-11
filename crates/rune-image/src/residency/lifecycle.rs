//! Global GPU residency promotion, frame-end enforcement, idle/unseen rest demotion, OS memory
//! pressure eviction, scope migration, and test hooks for [`super::BudgetCoordinator`].

use std::sync::Arc;

use super::{
    DeferredAction, EndFrameBudgetPlan, GpuHeadControl, HeadKey, HeadLookup, HeadState,
    atlas_scope, coordinator, device_scope, gpu_budget_active, run_actions,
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
        let touch = c.next_clock();
        let Some(rec) = c.heads.get_mut(&key) else {
            return HeadLookup::Missing;
        };
        if rec.generation != generation {
            return HeadLookup::Missing;
        }
        match rec.state {
            HeadState::Resident => {
                rec.last_touch = touch;
                rec.drawn_this_frame.insert(atlas_id);
                return HeadLookup::Resident;
            }
            HeadState::Volatile => {
                #[cfg(any(test, feature = "test-hooks"))]
                if rec.control.is_none() && rec.mock_purged {
                    let _removed = c.heads.remove(&key);
                    return HeadLookup::Purged;
                }
                rec.control.clone()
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
            let touch = c.next_clock();
            if let Some(rec) = c.heads.get_mut(&key)
                && rec.generation == generation
            {
                rec.state = HeadState::Resident;
                rec.last_touch = touch;
                rec.drawn_this_frame.insert(atlas_id);
                let _excess = c.enforce_locked(Some(key), &mut actions);
                HeadLookup::Resident
            } else {
                HeadLookup::Missing
            }
        } else {
            if let Some(rec) = c.heads.remove(&key)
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
/// promoting a volatile head back to resident when possible.
pub(crate) fn touch_warm_source(source_id: u64) {
    if !gpu_budget_active() {
        return;
    }
    let to_promote: Vec<(HeadKey, u64, Option<Arc<dyn GpuHeadControl>>)> = {
        let mut c = coordinator().lock().unwrap_or_else(|e| e.into_inner());
        let touch = c.next_clock();
        let mut promote = Vec::new();
        for (&key, rec) in c.heads.iter_mut() {
            if key.source_id != source_id {
                continue;
            }
            rec.last_touch = touch;
            if rec.state == HeadState::Volatile {
                promote.push((key, rec.generation, rec.control.clone()));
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
            let touch = c.next_clock();
            if let Some(rec) = c.heads.get_mut(&key)
                && rec.generation == generation
            {
                rec.state = HeadState::Resident;
                rec.last_touch = touch;
                // Do not protect an undrawn head promoted by `warm()`: `last_touch` already gives
                // it newest-LRU priority when `budget.resident` can fit it, while `resident == 0`
                // stays strictly bounded.
                let _excess = c.enforce_locked(None, &mut actions);
            }
        } else if let Some(rec) = c.heads.remove(&key)
            && let Some(old_ctrl) = rec.control
        {
            actions.push(DeferredAction::Release(old_ctrl));
        }
    }
    run_actions(actions);
}

/// Completes a frame for `atlas_id`: reaps dead handles, enforces the global `resident` and
/// `volatile` caps (never evicting heads drawn in this frame), and shifts `drawn_this_frame` into
/// `shown_last_frame` (and `pinned_for_submit` when `defer_unpin_until_submit` is true so GPU
/// textures stay pinned until `queue.submit` finishes).
#[doc(hidden)]
pub fn finish_atlas_frame(atlas_id: u64, defer_unpin_until_submit: bool) -> EndFrameBudgetPlan {
    if !gpu_budget_active() {
        return EndFrameBudgetPlan::default();
    }
    let mut actions = Vec::new();
    let excess_tail_bytes = {
        let mut c = coordinator().lock().unwrap_or_else(|e| e.into_inner());
        for rec in c.heads.values_mut() {
            rec.pinned_for_submit.remove(atlas_id);
        }
        // Enforce BEFORE clearing `drawn_this_frame` so anything drawn in this frame is strictly
        // protected from eviction on this frame's `end_frame`.
        let excess = c.enforce_locked(None, &mut actions);
        for rec in c.heads.values_mut() {
            if rec.drawn_this_frame.remove(atlas_id) {
                rec.shown_last_frame.insert(atlas_id);
                if defer_unpin_until_submit {
                    rec.pinned_for_submit.insert(atlas_id);
                }
            } else {
                rec.shown_last_frame.remove(atlas_id);
            }
        }
        excess
    };
    run_actions(actions);
    EndFrameBudgetPlan { excess_tail_bytes }
}

/// Pins heads shown in `atlas_id`'s latest finished frame until GPU submission finishes so
/// concurrent background uploads cannot evict or volatilize textures referenced by the frame about
/// to submit.
#[doc(hidden)]
pub fn pin_atlas_for_submit(atlas_id: u64) {
    if !gpu_budget_active() {
        return;
    }
    let mut c = coordinator().lock().unwrap_or_else(|e| e.into_inner());
    for rec in c.heads.values_mut() {
        if rec.shown_last_frame.0.contains(&atlas_id) {
            rec.pinned_for_submit.insert(atlas_id);
        }
    }
}

/// Releases `atlas_id`'s GPU-submission draw pins once `queue.submit` completes (or on renderer drop).
#[doc(hidden)]
pub fn unpin_atlas_after_submit(atlas_id: u64) {
    if !gpu_budget_active() {
        return;
    }
    let mut c = coordinator().lock().unwrap_or_else(|e| e.into_inner());
    for rec in c.heads.values_mut() {
        rec.pinned_for_submit.remove(atlas_id);
    }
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
            for rec in c.heads.values_mut() {
                rec.shown_last_frame.remove(atlas_id);
                rec.drawn_this_frame.remove(atlas_id);
                rec.pinned_for_submit.remove(atlas_id);
            }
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
            let can_volatile = budget.volatile > 0 && c.heads[&key].supports_purgeable;
            if can_volatile {
                let rec = c.heads.get_mut(&key).unwrap();
                rec.state = HeadState::Volatile;
                if let Some(ctrl) = rec.control.clone() {
                    actions.push(DeferredAction::SetVolatile(key, rec.generation, ctrl));
                }
            } else if let Some(rec) = c.heads.remove(&key)
                && let Some(ctrl) = rec.control
            {
                actions.push(DeferredAction::Release(ctrl));
            }
        }
        let _excess = c.enforce_locked(None, &mut actions);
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
            for rec in c.heads.values_mut() {
                rec.shown_last_frame.remove(atlas_id);
                rec.drawn_this_frame.remove(atlas_id);
                rec.pinned_for_submit.remove(atlas_id);
            }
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
            if let Some(rec) = c.heads.remove(&key)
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
            .keys()
            .copied()
            .filter(|k| k.scope == scope)
            .collect();
        for key in keys {
            if let Some(rec) = c.heads.remove(&key)
                && let Some(ctrl) = rec.control
            {
                actions.push(DeferredAction::Release(ctrl));
            }
        }
    }
    run_actions(actions);
}

/// Migrates atlas-scoped head records to `new_scope` when an `ImageAtlas` binds to a live GPU
/// device key after frame 0 placement, avoiding duplicate or orphaned entries.
pub(crate) fn migrate_scope(old_scope: u64, new_scope: u64) {
    if old_scope == new_scope || !gpu_budget_active() {
        return;
    }
    let mut actions = Vec::new();
    {
        let mut c = coordinator().lock().unwrap_or_else(|e| e.into_inner());
        let old_keys: Vec<HeadKey> = c
            .heads
            .keys()
            .copied()
            .filter(|k| k.scope == old_scope)
            .collect();
        for old_key in old_keys {
            let Some(old_rec) = c.heads.remove(&old_key) else { continue };
            let new_key = HeadKey { scope: new_scope, source_id: old_key.source_id };
            if let Some(existing) = c.heads.get_mut(&new_key) {
                existing.last_touch = existing.last_touch.max(old_rec.last_touch);
                for aid in old_rec.drawn_this_frame.0 {
                    existing.drawn_this_frame.insert(aid);
                }
                for aid in old_rec.pinned_for_submit.0 {
                    existing.pinned_for_submit.insert(aid);
                }
                for aid in old_rec.shown_last_frame.0 {
                    existing.shown_last_frame.insert(aid);
                }
                if existing.control.is_none() && old_rec.control.is_some() {
                    existing.control = old_rec.control;
                    existing.supports_purgeable = old_rec.supports_purgeable;
                } else if let Some(ctrl) = old_rec.control {
                    actions.push(DeferredAction::Release(ctrl));
                }
            } else {
                c.heads.insert(new_key, old_rec);
            }
        }
        let _excess = c.enforce_locked(None, &mut actions);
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
        c.tail_pages.retain(|&(aid, _), _| aid != atlas_id);
        c.unmanaged_pages.retain(|&(aid, _), _| aid != atlas_id);
        let drop_keys: Vec<HeadKey> = c
            .heads
            .iter_mut()
            .filter_map(|(&k, r)| {
                r.drawn_this_frame.remove(atlas_id);
                r.pinned_for_submit.remove(atlas_id);
                r.shown_last_frame.remove(atlas_id);
                let drop_local = k.scope == local_scope;
                let drop_device_offscreen = evict_scope_offscreen
                    && k.scope == scope
                    && !r.is_drawn_now()
                    && r.shown_last_frame.is_empty();
                (drop_local || drop_device_offscreen).then_some(k)
            })
            .collect();
        for key in drop_keys {
            if let Some(rec) = c.heads.remove(&key)
                && let Some(ctrl) = rec.control
            {
                actions.push(DeferredAction::Release(ctrl));
            }
        }
    }
    run_actions(actions);
}

/// Synchronizes `atlas_id`'s active tail pages and unmanaged `Pixels` pages with the global stats.
pub(crate) fn sync_atlas_pages(
    atlas_id: u64,
    tail_pages: &[(u64, u64)],
    unmanaged_pages: &[(u64, u64)],
) {
    let mut c = coordinator().lock().unwrap_or_else(|e| e.into_inner());
    c.tail_pages.retain(|&(aid, _), _| aid != atlas_id);
    for &(page_id, bytes) in tail_pages {
        c.tail_pages.insert((atlas_id, page_id), bytes);
    }
    c.unmanaged_pages.retain(|&(aid, _), _| aid != atlas_id);
    for &(page_id, bytes) in unmanaged_pages {
        c.unmanaged_pages.insert((atlas_id, page_id), bytes);
    }
}

/// Returns total non-volatile resident bytes currently tracked for `scope` plus `atlas_id`'s tail
/// pages.
pub(crate) fn resident_bytes_for_atlas(atlas_id: u64, scope: u64) -> u64 {
    let c = coordinator().lock().unwrap_or_else(|e| e.into_inner());
    let mut total = 0u64;
    for (&(aid, _), &bytes) in &c.tail_pages {
        if aid == atlas_id {
            total = total.saturating_add(bytes);
        }
    }
    for (k, rec) in &c.heads {
        if k.scope == scope && rec.state == HeadState::Resident {
            total = total.saturating_add(rec.bytes);
        }
    }
    total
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
    c.heads
        .iter()
        .find(|(k, _)| k.source_id == source_id)
        .map(|(_, r)| r.state)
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
        c.tail_pages.clear();
        c.unmanaged_pages.clear();
        for (_, rec) in c.heads.drain() {
            if let Some(ctrl) = rec.control {
                actions.push(DeferredAction::Release(ctrl));
            }
        }
    }
    run_actions(actions);
}