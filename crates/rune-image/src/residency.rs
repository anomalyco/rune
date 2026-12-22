//! Process-wide GPU image residency budget, global LRU eviction, purgeable (`volatile`) state
//! coordination, and residency telemetry (`GpuBudget`, `GpuStats`).
//!
//! All steady-state operations (`touch_or_promote_head`, `finish_atlas_frame`,
//! `pin_atlas_for_submit`, `unpin_atlas_after_submit`, `gpu_stats`, `on_source_dropped`) run in
//! O(visible + evicted + dropped) time rather than scanning the full tracked library.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use rune_core::FxHashMap;

use crate::pixels::FrameInner;

mod heap;
mod lifecycle;
mod types;

use heap::{HeadArena, IndexedMinHeap, LruKey, NO_HEAP};

pub use lifecycle::{
    demote_all_heads_for_atlas, demote_unshown_heads_for_atlas, evict_device,
    evict_device_tails, evict_heads_on_critical_pressure, finish_atlas_frame,
    pin_atlas_for_submit, register_device_tail_page, touch_or_promote_head,
    unpin_atlas_after_submit, unregister_device_tail_page,
};
pub(crate) use lifecycle::{
    can_retain_undrawn_head, current_event_seq, drain_events_since, merge_atlas_frame,
    migrate_scope, on_source_dropped, resident_bytes_for_atlas, sync_atlas_pages,
    touch_warm_source, unregister_atlas,
};
#[cfg(any(test, feature = "test-hooks"))]
pub use lifecycle::{
    head_state_for_test, purge_all_volatile_for_test, reset_residency_for_test,
    set_mock_purgeable_for_test,
};
pub use types::{
    BUDGET_HEAD_THRESHOLD, EndFrameBudgetPlan, GpuBudget, GpuHeadControl, GpuStats, HeadLookup,
    HeadRegistration, HeadState, atlas_scope, block_head_bytes, device_scope, first_tail_level,
    head_mip_count, is_budget_head_level, is_budget_tail_level, rgba_head_bytes,
};
pub(crate) use types::{ResidencyEvent, next_atlas_id, next_gpu_alloc_id};

/// Maximum residency events kept in the bounded ring before a long-sleeping atlas falls back to a
/// single resync pass.
const MAX_RESIDENCY_EVENTS: usize = 16_384;

static BUDGET_ACTIVE: AtomicBool = AtomicBool::new(false);

/// Fast lock-free check for whether a process-wide GPU residency budget is currently active.
#[doc(hidden)]
#[inline]
pub fn gpu_budget_active() -> bool {
    BUDGET_ACTIVE.load(Ordering::Acquire)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct HeadKey {
    scope: u64,
    source_id: u64,
}

#[inline]
fn lru_key(last_touch: u64, key: HeadKey) -> LruKey {
    (last_touch, key.source_id, key.scope)
}

#[derive(Clone, Default)]
enum SmallAtlasSet {
    #[default]
    Empty,
    One(u64),
    #[allow(
        clippy::box_collection,
        reason = "keeps SmallAtlasSet 16 B inline (vs 24 B Vec) so single-atlas heads avoid heap allocation"
    )]
    Many(Box<Vec<u64>>),
}

impl SmallAtlasSet {
    #[inline]
    fn is_empty(&self) -> bool {
        matches!(self, Self::Empty)
    }

    #[inline]
    fn as_slice(&self) -> &[u64] {
        match self {
            Self::Empty => &[],
            Self::One(id) => std::slice::from_ref(id),
            Self::Many(ids) => ids.as_slice(),
        }
    }

    #[inline]
    fn contains(&self, atlas_id: u64) -> bool {
        self.as_slice().contains(&atlas_id)
    }

    #[inline]
    fn insert(&mut self, atlas_id: u64) -> bool {
        match self {
            Self::Empty => {
                *self = Self::One(atlas_id);
                true
            }
            Self::One(existing) if *existing == atlas_id => false,
            Self::One(existing) => {
                let prev = *existing;
                *self = Self::Many(Box::new(vec![prev, atlas_id]));
                true
            }
            Self::Many(ids) if ids.contains(&atlas_id) => false,
            Self::Many(ids) => {
                ids.push(atlas_id);
                true
            }
        }
    }

    #[inline]
    fn remove(&mut self, atlas_id: u64) -> bool {
        match self {
            Self::Empty => false,
            Self::One(existing) if *existing == atlas_id => {
                *self = Self::Empty;
                true
            }
            Self::One(_) => false,
            Self::Many(ids) => {
                let Some(pos) = ids.iter().position(|&id| id == atlas_id) else {
                    return false;
                };
                ids.remove(pos);
                match ids.len() {
                    0 => *self = Self::Empty,
                    1 => {
                        let only = ids[0];
                        *self = Self::One(only);
                    }
                    _ => {}
                }
                true
            }
        }
    }
}

struct HeadRecord {
    generation: u64,
    /// Monotonic GPU texture allocation identity; bumped on every new or replacement head so
    /// cross-window atlases detect eviction + same-generation reload in O(1).
    alloc_id: u64,
    bytes: u64,
    last_touch: u64,
    /// Intrusive index into the active LRU heap (`resident_lru` or `volatile_lru`), or `NO_HEAP`.
    heap_pos: u32,
    state: HeadState,
    live: Weak<FrameInner>,
    drawn_this_frame: SmallAtlasSet,
    pinned_for_submit: SmallAtlasSet,
    shown_last_frame: SmallAtlasSet,
    control: Option<Arc<dyn GpuHeadControl>>,
    supports_purgeable: bool,
    /// Simulated OS purge flag used by CPU-only unit tests when `control` is `None`.
    #[cfg(any(test, feature = "test-hooks"))]
    mock_purged: bool,
}

impl HeadRecord {
    #[inline]
    fn is_dead(&self) -> bool {
        self.live.strong_count() == 0
    }

    #[inline]
    fn is_drawn_now(&self) -> bool {
        !self.drawn_this_frame.is_empty() || !self.pinned_for_submit.is_empty()
    }
}

enum DeferredAction {
    SetVolatile(HeadKey, u64, Arc<dyn GpuHeadControl>),
    Release(Arc<dyn GpuHeadControl>),
}

#[derive(Default)]
struct BudgetCoordinator {
    budget: Option<GpuBudget>,
    clock: u64,
    /// Dense slot arena of tracked heads with a `HeadKey -> slot` index.
    heads: HeadArena,
    /// Resident heads ordered by `(last_touch, source_id, scope)` for O(log N) LRU eviction.
    resident_lru: IndexedMinHeap,
    /// Volatile heads ordered by `(last_touch, source_id, scope)` for O(log N) LRU eviction.
    volatile_lru: IndexedMinHeap,
    /// Reusable buffer holding drawn/protected resident entries skipped during `enforce_locked`.
    skip_scratch: Vec<(LruKey, u32)>,
    /// O(1) index from `source_id` -> tracked scopes (typically 1 scope).
    scopes_by_source: FxHashMap<u64, SmallAtlasSet>,
    /// Running byte totals kept exact on every head mutation.
    resident_head_bytes: u64,
    volatile_head_bytes: u64,
    /// Running resident head bytes per scope for O(1) `resident_bytes_for_atlas`.
    resident_bytes_by_scope: FxHashMap<u64, u64>,
    /// Per-atlas active head lists so frame-end and submit pinning are strictly O(visible).
    atlas_drawn: FxHashMap<u64, Vec<HeadKey>>,
    atlas_shown: FxHashMap<u64, Vec<HeadKey>>,
    atlas_pinned: FxHashMap<u64, Vec<HeadKey>>,
    dirty_shown_atlases: SmallAtlasSet,
    dirty_pinned_atlases: SmallAtlasSet,
    /// Heads whose source handle dropped while still drawn/pinned; reaped in O(dead).
    dead_heads: Vec<HeadKey>,
    /// Bounded monotonic event log of head evictions and source drops so atlases stay O(changed).
    events: VecDeque<(u64, ResidencyEvent)>,
    next_event_seq: u64,
    /// Device-shared fixed-size tail pages keyed by `(device_key, tail_page_id)` -> logical bytes.
    device_tail_pages: FxHashMap<(u64, u64), u64>,
    device_tail_bytes: u64,
    /// Per-atlas fallback tail pages (CPU-only / `wasm32`) keyed by `(atlas_id, page_id)` -> bytes.
    atlas_tail_pages: FxHashMap<(u64, u64), u64>,
    atlas_tail_bytes: u64,
    /// Unmanaged `Pixels` / non-cache pages keyed by `(atlas_id, page_id)` -> logical GPU bytes.
    unmanaged_pages: FxHashMap<(u64, u64), u64>,
    unmanaged_bytes: u64,
    #[cfg(any(test, feature = "test-hooks"))]
    mock_purgeable: bool,
}

impl BudgetCoordinator {
    #[inline]
    fn next_clock(&mut self) -> u64 {
        self.clock = self.clock.saturating_add(1).max(1);
        self.clock
    }

    fn push_event(&mut self, event: ResidencyEvent) {
        self.next_event_seq = self.next_event_seq.saturating_add(1);
        let seq = self.next_event_seq;
        if self.events.len() >= MAX_RESIDENCY_EVENTS {
            self.events.pop_front();
        }
        self.events.push_back((seq, event));
    }

    fn add_scope_bytes(&mut self, scope: u64, bytes: u64) {
        if bytes == 0 {
            return;
        }
        let entry = self.resident_bytes_by_scope.entry(scope).or_insert(0);
        *entry = entry.saturating_add(bytes);
    }

    fn sub_scope_bytes(&mut self, scope: u64, bytes: u64) {
        if bytes == 0 {
            return;
        }
        if let Some(entry) = self.resident_bytes_by_scope.get_mut(&scope) {
            *entry = entry.saturating_sub(bytes);
            if *entry == 0 {
                self.resident_bytes_by_scope.remove(&scope);
            }
        }
    }

    #[inline]
    fn lru_heap_and_heads(&mut self, state: HeadState) -> (&mut IndexedMinHeap, &mut HeadArena) {
        match state {
            HeadState::Resident => (&mut self.resident_lru, &mut self.heads),
            HeadState::Volatile => (&mut self.volatile_lru, &mut self.heads),
        }
    }

    fn add_state_bytes(&mut self, state: HeadState, scope: u64, bytes: u64) {
        match state {
            HeadState::Resident => {
                self.resident_head_bytes = self.resident_head_bytes.saturating_add(bytes);
                self.add_scope_bytes(scope, bytes);
            }
            HeadState::Volatile => {
                self.volatile_head_bytes = self.volatile_head_bytes.saturating_add(bytes);
            }
        }
    }

    fn sub_state_bytes(&mut self, state: HeadState, scope: u64, bytes: u64) {
        match state {
            HeadState::Resident => {
                self.resident_head_bytes = self.resident_head_bytes.saturating_sub(bytes);
                self.sub_scope_bytes(scope, bytes);
            }
            HeadState::Volatile => {
                self.volatile_head_bytes = self.volatile_head_bytes.saturating_sub(bytes);
            }
        }
    }

    fn insert_head_rec(&mut self, key: HeadKey, mut rec: HeadRecord) {
        let lk = lru_key(rec.last_touch, key);
        let (state, bytes) = (rec.state, rec.bytes);
        rec.heap_pos = NO_HEAP;
        let slot = self.heads.insert(key, rec);
        let (heap, heads) = self.lru_heap_and_heads(state);
        heap.push(lk, slot, |s, p| heads.set_heap_pos(s, p));
        self.add_state_bytes(state, key.scope, bytes);
        self.scopes_by_source.entry(key.source_id).or_default().insert(key.scope);
    }

    fn remove_slot(&mut self, slot: u32, emit_evicted: bool) -> Option<HeadRecord> {
        let (state, heap_pos) = self.heads.get_slot_opt(slot).map(|r| (r.state, r.heap_pos))?;
        let (heap, heads) = self.lru_heap_and_heads(state);
        heap.remove(heap_pos, |s, p| heads.set_heap_pos(s, p));
        let (key, rec) = self.heads.remove_slot(slot)?;
        self.sub_state_bytes(state, key.scope, rec.bytes);
        if let Some(scopes) = self.scopes_by_source.get_mut(&key.source_id) {
            scopes.remove(key.scope);
            if scopes.is_empty() {
                self.scopes_by_source.remove(&key.source_id);
            }
        }
        for &aid in rec.shown_last_frame.as_slice() { self.dirty_shown_atlases.insert(aid); }
        for &aid in rec.pinned_for_submit.as_slice() { self.dirty_pinned_atlases.insert(aid); }
        if emit_evicted {
            self.push_event(ResidencyEvent::HeadEvicted {
                scope: key.scope,
                source_id: key.source_id,
                generation: rec.generation,
            });
        }
        Some(rec)
    }

    fn remove_head_rec(&mut self, key: &HeadKey, emit_evicted: bool) -> Option<HeadRecord> {
        let slot = self.heads.slot_of(key)?;
        self.remove_slot(slot, emit_evicted)
    }

    fn set_slot_state(&mut self, slot: u32, new_state: HeadState, new_touch: Option<u64>) {
        let (key, old_state, old_pos, bytes, target_touch) = {
            let (key, rec) = self.heads.slot_entry_mut(slot);
            let old_state = rec.state;
            let target_touch = new_touch.unwrap_or(rec.last_touch);
            if old_state == new_state && rec.last_touch == target_touch {
                return;
            }
            let (old_pos, bytes) = (rec.heap_pos, rec.bytes);
            rec.state = new_state;
            rec.last_touch = target_touch;
            (*key, old_state, old_pos, bytes, target_touch)
        };
        let new_lk = lru_key(target_touch, key);
        if old_state == new_state {
            let (heap, heads) = self.lru_heap_and_heads(old_state);
            heap.update_key(old_pos, new_lk, |s, p| heads.set_heap_pos(s, p));
            return;
        }
        let (old_heap, heads) = self.lru_heap_and_heads(old_state);
        old_heap.remove(old_pos, |s, p| heads.set_heap_pos(s, p));
        let (new_heap, heads) = self.lru_heap_and_heads(new_state);
        new_heap.push(new_lk, slot, |s, p| heads.set_heap_pos(s, p));
        self.sub_state_bytes(old_state, key.scope, bytes);
        self.add_state_bytes(new_state, key.scope, bytes);
    }

    fn update_slot_bytes(&mut self, slot: u32, key: HeadKey, new_bytes: u64) {
        let (old_bytes, state) = {
            let rec = self.heads.get_slot_mut(slot);
            if rec.bytes == new_bytes {
                return;
            }
            let old_bytes = rec.bytes;
            rec.bytes = new_bytes;
            (old_bytes, rec.state)
        };
        self.sub_state_bytes(state, key.scope, old_bytes);
        self.add_state_bytes(state, key.scope, new_bytes);
    }

    #[inline]
    fn note_drawn_slot(&mut self, slot: u32, key: HeadKey, atlas_id: u64) {
        if self.heads.get_slot_mut(slot).drawn_this_frame.insert(atlas_id) {
            self.atlas_drawn.entry(atlas_id).or_default().push(key);
        }
    }

    #[inline]
    fn touch_and_note_drawn_slot(&mut self, slot: u32, key: HeadKey, atlas_id: u64) {
        let touch = self.next_clock();
        self.set_slot_state(slot, HeadState::Resident, Some(touch));
        self.note_drawn_slot(slot, key, atlas_id);
    }

    fn finish_frame_lists(&mut self, atlas_id: u64, defer_unpin_until_submit: bool, clear_shown: bool) {
        let Self { heads, atlas_drawn, atlas_shown, atlas_pinned, dirty_shown_atlases, dirty_pinned_atlases, .. } = self;
        if clear_shown {
            dirty_shown_atlases.remove(atlas_id);
            if let Some(old_shown) = atlas_shown.get_mut(&atlas_id) {
                for key in old_shown.drain(..) {
                    // Keep membership for heads redrawn this frame so a 2-window shared head does not
                    // demote `Many -> One` and immediately reallocate `Box<Vec<u64>>` below.
                    if let Some(rec) = heads.get_mut(&key) && !rec.drawn_this_frame.contains(atlas_id) {
                        rec.shown_last_frame.remove(atlas_id);
                    }
                }
            }
        } else if dirty_shown_atlases.remove(atlas_id) && let Some(old_shown) = atlas_shown.get_mut(&atlas_id) {
            old_shown.retain(|k| heads.get(k).is_some_and(|r| r.shown_last_frame.contains(atlas_id)));
        }
        let Some(drawn) = atlas_drawn.get_mut(&atlas_id) else {
            return;
        };
        if drawn.is_empty() {
            return;
        }
        let shown = atlas_shown.entry(atlas_id).or_default();
        shown.reserve(drawn.len());
        let mut pinned = defer_unpin_until_submit.then(|| {
            let list = atlas_pinned.entry(atlas_id).or_default();
            if dirty_pinned_atlases.remove(atlas_id) {
                list.retain(|k| heads.get(k).is_some_and(|r| r.pinned_for_submit.contains(atlas_id)));
            }
            list.reserve(drawn.len());
            list
        });
        for key in drawn.drain(..) {
            if let Some(rec) = heads.get_mut(&key) && rec.drawn_this_frame.remove(atlas_id) {
                if rec.shown_last_frame.insert(atlas_id) || clear_shown { shown.push(key); }
                if let Some(list) = pinned.as_mut() && (rec.pinned_for_submit.insert(atlas_id) || clear_shown) {
                    list.push(key);
                }
            }
        }
    }

    #[inline]
    fn totals(&self) -> (u64, u64, u64, usize, u64) {
        let tail_bytes = self.device_tail_bytes.saturating_add(self.atlas_tail_bytes);
        let textures = self
            .heads
            .len()
            .saturating_add(self.device_tail_pages.len())
            .saturating_add(self.atlas_tail_pages.len());
        (
            self.resident_head_bytes,
            self.volatile_head_bytes,
            tail_bytes,
            textures,
            self.unmanaged_bytes,
        )
    }

    fn reap_dead_heads(&mut self, actions: &mut Vec<DeferredAction>) {
        if self.dead_heads.is_empty() {
            return;
        }
        let mut keep = Vec::new();
        let pending = std::mem::take(&mut self.dead_heads);
        for key in pending {
            let Some(slot) = self.heads.slot_of(&key) else {
                continue;
            };
            let (is_dead, is_drawn) = {
                let rec = self.heads.get_slot(slot);
                (rec.is_dead(), rec.is_drawn_now())
            };
            if is_dead && !is_drawn {
                if let Some(rec) = self.remove_slot(slot, true)
                    && let Some(ctrl) = rec.control
                {
                    actions.push(DeferredAction::Release(ctrl));
                }
            } else if is_dead {
                keep.push(key);
            }
        }
        self.dead_heads = keep;
    }

    fn enforce_locked(
        &mut self,
        protect: Option<HeadKey>,
        protect_shown: Option<u64>,
        actions: &mut Vec<DeferredAction>,
    ) -> u64 {
        self.reap_dead_heads(actions);
        let Some(budget) = self.budget else {
            return 0;
        };

        if self.resident_head_bytes > budget.resident {
            let mut skipped = std::mem::take(&mut self.skip_scratch);
            skipped.clear();
            while self.resident_head_bytes > budget.resident {
                let (heap, heads) = self.lru_heap_and_heads(HeadState::Resident);
                let Some((lk, slot)) = heap.pop(|s, p| heads.set_heap_pos(s, p)) else {
                    break;
                };
                let (key, is_dead, can_volatile) = {
                    let (key, rec) = self.heads.slot_entry(slot);
                    if Some(*key) == protect || rec.is_drawn_now() || protect_shown.is_some_and(|aid| rec.shown_last_frame.contains(aid)) {
                        skipped.push((lk, slot));
                        continue;
                    }
                    (*key, rec.is_dead(), budget.volatile > 0 && rec.supports_purgeable)
                };
                if is_dead || !can_volatile {
                    if let Some(rec) = self.remove_slot(slot, true)
                        && let Some(ctrl) = rec.control
                    {
                        actions.push(DeferredAction::Release(ctrl));
                    }
                } else {
                    self.set_slot_state(slot, HeadState::Volatile, None);
                    let rec = self.heads.get_slot(slot);
                    if let Some(ctrl) = rec.control.clone() {
                        actions.push(DeferredAction::SetVolatile(key, rec.generation, ctrl));
                    }
                }
            }
            if !skipped.is_empty() {
                let (heap, heads) = self.lru_heap_and_heads(HeadState::Resident);
                for (lk, slot) in skipped.drain(..) {
                    heap.push(lk, slot, |s, p| heads.set_heap_pos(s, p));
                }
            }
            self.skip_scratch = skipped;
        }

        while self.volatile_head_bytes > budget.volatile {
            let Some(victim_slot) = self.volatile_lru.peek_slot() else {
                break;
            };
            if let Some(rec) = self.remove_slot(victim_slot, true)
                && let Some(ctrl) = rec.control
            {
                actions.push(DeferredAction::Release(ctrl));
            } else {
                break;
            }
        }

        0
    }
}

fn coordinator() -> &'static Mutex<BudgetCoordinator> {
    static COORD: OnceLock<Mutex<BudgetCoordinator>> = OnceLock::new();
    COORD.get_or_init(|| Mutex::new(BudgetCoordinator::default()))
}

fn run_actions(actions: Vec<DeferredAction>) {
    if actions.is_empty() {
        return;
    }
    let mut failed_volatile = Vec::new();
    for action in actions {
        match action {
            DeferredAction::SetVolatile(key, generation, ctrl) => {
                if !ctrl.set_volatile() {
                    failed_volatile.push((key, generation, ctrl));
                }
            }
            DeferredAction::Release(ctrl) => {
                ctrl.release();
            }
        }
    }
    if !failed_volatile.is_empty() {
        let mut to_release = Vec::new();
        {
            let mut c = coordinator().lock().unwrap_or_else(|e| e.into_inner());
            for (key, generation, ctrl) in failed_volatile {
                if let Some(slot) = c.heads.slot_of(&key) {
                    let r = c.heads.get_slot(slot);
                    if r.generation == generation && r.state == HeadState::Volatile {
                        let _removed = c.remove_slot(slot, true);
                        to_release.push(ctrl);
                    }
                }
            }
        }
        for ctrl in to_release {
            ctrl.release();
        }
    }
}

/// Sets or clears the process-wide GPU residency budget for [`crate::ImageCache`] images.
pub fn set_gpu_budget(budget: Option<GpuBudget>) {
    let mut actions = Vec::new();
    {
        let mut c = coordinator().lock().unwrap_or_else(|e| e.into_inner());
        c.budget = budget;
        BUDGET_ACTIVE.store(budget.is_some(), Ordering::Release);
        if budget.is_some() {
            let _excess = c.enforce_locked(None, None, &mut actions);
        } else {
            c.heads.clear();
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
            c.dirty_shown_atlases = SmallAtlasSet::Empty; c.dirty_pinned_atlases = SmallAtlasSet::Empty;
            c.dead_heads.clear();
            c.atlas_tail_pages.clear();
            c.atlas_tail_bytes = 0;
        }
    }
    run_actions(actions);
    if budget.is_none() {
        crate::gpu_upload::on_budget_cleared();
    }
}

/// Returns the currently configured process-wide GPU residency budget, if any.
pub fn gpu_budget() -> Option<GpuBudget> {
    if !gpu_budget_active() {
        return None;
    }
    let c = coordinator().lock().unwrap_or_else(|e| e.into_inner());
    c.budget
}

/// Returns a process-wide snapshot of GPU image texture residency across all caches and windows.
pub fn gpu_stats() -> GpuStats {
    let c = coordinator().lock().unwrap_or_else(|e| e.into_inner());
    let (resident_bytes, volatile_bytes, tail_bytes, textures, unmanaged_bytes) = c.totals();
    GpuStats {
        resident_bytes,
        volatile_bytes,
        tail_bytes,
        textures,
        unmanaged_bytes,
    }
}

/// Registers or updates a budgeted standalone head texture and enforces the global budget.
/// Returns the head's monotonic GPU allocation identity (`0` when no budget is active).
#[doc(hidden)]
pub fn register_head(reg: HeadRegistration) -> u64 {
    if !gpu_budget_active() {
        return 0;
    }
    let key = HeadKey { scope: reg.scope, source_id: reg.source_id };
    let mut actions = Vec::new();
    let alloc_id = {
        let mut c = coordinator().lock().unwrap_or_else(|e| e.into_inner());
        if c.budget.is_none() {
            return 0;
        }
        #[cfg(any(test, feature = "test-hooks"))]
        let supports_purgeable = reg.supports_purgeable || (reg.control.is_none() && c.mock_purgeable);
        #[cfg(not(any(test, feature = "test-hooks")))]
        let supports_purgeable = reg.supports_purgeable;
        let touch = c.next_clock();
        let alloc_id = if let Some(slot) = c.heads.slot_of(&key) {
            c.set_slot_state(slot, HeadState::Resident, Some(touch));
            c.update_slot_bytes(slot, key, reg.bytes);
            let existing = c.heads.get_slot_mut(slot);
            let replaced = existing.generation != reg.generation || reg.control.is_some();
            if existing.generation != reg.generation
                && let Some(old_ctrl) = existing.control.take()
            {
                actions.push(DeferredAction::Release(old_ctrl));
            }
            existing.generation = reg.generation;
            existing.live = reg.live;
            if let Some(ctrl) = reg.control {
                if let Some(old_ctrl) = existing.control.replace(ctrl) {
                    actions.push(DeferredAction::Release(old_ctrl));
                }
                existing.supports_purgeable = supports_purgeable;
            }
            if replaced {
                existing.alloc_id = next_gpu_alloc_id();
            }
            let id = existing.alloc_id;
            #[cfg(any(test, feature = "test-hooks"))]
            {
                existing.mock_purged = false;
            }
            if let Some(aid) = reg.atlas_id {
                c.note_drawn_slot(slot, key, aid);
            }
            id
        } else {
            let new_alloc_id = next_gpu_alloc_id();
            let mut drawn = SmallAtlasSet::default();
            if let Some(aid) = reg.atlas_id {
                drawn.insert(aid);
                c.atlas_drawn.entry(aid).or_default().push(key);
            }
            c.insert_head_rec(
                key,
                HeadRecord {
                    generation: reg.generation,
                    alloc_id: new_alloc_id,
                    bytes: reg.bytes,
                    last_touch: touch,
                    heap_pos: NO_HEAP,
                    state: HeadState::Resident,
                    live: reg.live,
                    drawn_this_frame: drawn,
                    pinned_for_submit: SmallAtlasSet::default(),
                    shown_last_frame: SmallAtlasSet::default(),
                    control: reg.control,
                    supports_purgeable,
                    #[cfg(any(test, feature = "test-hooks"))]
                    mock_purged: false,
                },
            );
            new_alloc_id
        };
        let protect = reg.atlas_id.map(|_| key);
        let _excess = c.enforce_locked(protect, reg.atlas_id, &mut actions);
        alloc_id
    };
    run_actions(actions);
    alloc_id
}

/// Attaches a concrete GPU control handle and exact GPU logical byte count to an already-registered
/// head texture (used when `Renderer` uploads a head synchronously).
#[doc(hidden)]
pub fn attach_head_control(
    scope: u64,
    source_id: u64,
    generation: u64,
    bytes: u64,
    control: Arc<dyn GpuHeadControl>,
    supports_purgeable: bool,
) {
    if !gpu_budget_active() {
        return;
    }
    let key = HeadKey { scope, source_id };
    let mut actions = Vec::new();
    {
        let mut c = coordinator().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(slot) = c.heads.slot_of(&key)
            && c.heads.get_slot(slot).generation == generation
        {
            c.update_slot_bytes(slot, key, bytes);
            let rec = c.heads.get_slot_mut(slot);
            if let Some(old) = rec.control.replace(control) {
                actions.push(DeferredAction::Release(old));
            }
            rec.supports_purgeable = supports_purgeable;
        }
    }
    run_actions(actions);
}

/// Checks whether `(scope, source_id, generation, alloc_id)` is currently resident (non-volatile)
/// without mutating state (used by `ImageAtlas::can_hold`).
#[doc(hidden)]
pub fn is_head_resident(scope: u64, source_id: u64, generation: u64, alloc_id: u64) -> bool {
    if !gpu_budget_active() {
        return false;
    }
    let c = coordinator().lock().unwrap_or_else(|e| e.into_inner());
    c.heads.get(&HeadKey { scope, source_id }).is_some_and(|r| {
        r.generation == generation
            && r.state == HeadState::Resident
            && (alloc_id == 0 || r.alloc_id == alloc_id)
    })
}

/// Checks whether `(scope, source_id, generation)` is still tracked (either `Resident` or
/// `Volatile`) — `false` once evicted or purged.
#[doc(hidden)]
pub fn is_head_tracked(scope: u64, source_id: u64, generation: u64) -> bool {
    if !gpu_budget_active() {
        return false;
    }
    let c = coordinator().lock().unwrap_or_else(|e| e.into_inner());
    c.heads
        .get(&HeadKey { scope, source_id })
        .is_some_and(|r| r.generation == generation)
}

#[cfg(test)]
#[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "png"))]
pub(crate) fn atlas_shown_len_for_test(atlas_id: u64) -> usize {
    let c = coordinator().lock().unwrap_or_else(|e| e.into_inner());
    c.atlas_shown.get(&atlas_id).map_or(0, Vec::len)
}

#[cfg(test)]
#[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "png"))]
pub(crate) fn atlas_list_caps_for_test(atlas_id: u64) -> Option<(usize, usize, usize)> {
    let c = coordinator().lock().unwrap_or_else(|e| e.into_inner());
    let (d, s, p) = (
        c.atlas_drawn.get(&atlas_id).map(Vec::capacity),
        c.atlas_shown.get(&atlas_id).map(Vec::capacity),
        c.atlas_pinned.get(&atlas_id).map(Vec::capacity),
    );
    (d.is_some() || s.is_some() || p.is_some()).then_some((d.unwrap_or(0), s.unwrap_or(0), p.unwrap_or(0)))
}

#[cfg(test)]
#[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "png"))]
pub(crate) fn shown_and_pinned_sets_for_test(
    scope: u64,
    source_id: u64,
) -> Option<((*const u64, usize), (*const u64, usize))> {
    let c = coordinator().lock().unwrap_or_else(|e| e.into_inner());
    let rec = c.heads.get(&HeadKey { scope, source_id })?;
    let shown = rec.shown_last_frame.as_slice();
    let pinned = rec.pinned_for_submit.as_slice();
    Some(((shown.as_ptr(), shown.len()), (pinned.as_ptr(), pinned.len())))
}

#[cfg(test)]
mod small_atlas_set_tests {
    use super::SmallAtlasSet;

    #[test]
    fn inline_set_size_dedup_order_and_demotion() {
        #[cfg(target_pointer_width = "64")]
        assert_eq!(std::mem::size_of::<SmallAtlasSet>(), 16);

        let mut set = SmallAtlasSet::default();
        assert!(set.is_empty());
        assert!(set.as_slice().is_empty());
        assert!(!set.remove(1));

        assert!(set.insert(10));
        assert!(!set.insert(10));
        assert!(matches!(set, SmallAtlasSet::One(10)));
        assert_eq!(set.as_slice(), &[10]);

        assert!(set.insert(20));
        assert!(!set.insert(20));
        assert!(set.insert(30));
        assert!(matches!(set, SmallAtlasSet::Many(_)));
        assert!(set.contains(20) && !set.contains(99));
        assert_eq!(set.clone().as_slice(), &[10, 20, 30]);

        assert!(!set.remove(99));
        assert!(set.remove(20));
        assert_eq!(set.as_slice(), &[10, 30]);
        assert!(set.remove(10));
        assert!(matches!(set, SmallAtlasSet::One(30)));
        assert!(set.remove(30));
        assert!(matches!(set, SmallAtlasSet::Empty));
        assert!(set.is_empty());
    }
}

#[cfg(test)]
mod heap_tests;
