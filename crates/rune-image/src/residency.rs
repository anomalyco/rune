//! Process-wide GPU image residency budget, global LRU eviction, purgeable (`volatile`) state
//! coordination, and residency telemetry (`GpuBudget`, `GpuStats`).
//!
//! `rune-image` stays completely free of `wgpu` and GPU backend crates. Renderers and upload
//! workers attach an opaque [`GpuHeadControl`] handle to each budgeted standalone head texture so
//! this coordinator can transition off-screen heads between `Resident`, `Volatile` (Metal
//! `MTLPurgeableState.volatile`), and `Evicted` in global least-recently-used order across every
//! [`crate::ImageCache`], window, and device in the process — without ever holding the global
//! mutex while invoking GPU or drop callbacks.
//!
//! All steady-state operations (`touch_or_promote_head`, `finish_atlas_frame`,
//! `pin_atlas_for_submit`, `unpin_atlas_after_submit`, `gpu_stats`, `on_source_dropped`) run in
//! O(visible + evicted + dropped) time rather than scanning the full tracked library.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use crate::pixels::FrameInner;

mod lifecycle;

pub use lifecycle::{
    demote_all_heads_for_atlas, demote_unshown_heads_for_atlas, evict_device,
    evict_device_tails, evict_heads_on_critical_pressure, finish_atlas_frame,
    pin_atlas_for_submit, register_device_tail_page, touch_or_promote_head,
    unpin_atlas_after_submit, unregister_device_tail_page,
};
pub(crate) use lifecycle::{
    can_retain_undrawn_head, current_event_seq, drain_events_since, migrate_scope,
    on_source_dropped, resident_bytes_for_atlas, sync_atlas_pages, touch_warm_source,
    unregister_atlas,
};
#[cfg(any(test, feature = "test-hooks"))]
pub use lifecycle::{
    head_state_for_test, purge_all_volatile_for_test, reset_residency_for_test,
    set_mock_purgeable_for_test,
};

/// Side-length ceiling (in pixels) for shared tail shelf pages when a GPU residency budget is
/// active. Levels with `max(width, height) > BUDGET_HEAD_THRESHOLD` live in standalone per-image
/// head textures; levels `<= BUDGET_HEAD_THRESHOLD` live on shared fixed-size tail pages.
pub const BUDGET_HEAD_THRESHOLD: u32 = 64;

/// Maximum residency events kept in the bounded ring before a long-sleeping atlas falls back to a
/// single resync pass.
const MAX_RESIDENCY_EVENTS: usize = 16_384;

/// Process-wide GPU texture residency budget for images loaded through [`crate::ImageCache`].
///
/// Configure via [`crate::ImageCache::set_gpu_budget`] (or `App::image_gpu_budget`). Passing
/// `None` restores Rune's default draw-only texture lifetime.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GpuBudget {
    /// Maximum bytes of non-volatile resident [`crate::ImageCache`] head textures kept across
    /// frames. Shared tail pages (`<= 64 px`) are accounted separately in [`GpuStats::tail_bytes`]
    /// and never crowd out heads.
    pub resident: u64,
    /// Maximum bytes of purgeable (`volatile`) [`crate::ImageCache`] head textures kept past
    /// `resident`. Backends without purgeable memory treat volatile textures as freed immediately.
    pub volatile: u64,
}

/// Process-wide GPU image texture residency snapshot returned by [`crate::ImageCache::gpu_stats`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GpuStats {
    /// Total logical GPU bytes of non-volatile resident [`crate::ImageCache`] head textures.
    pub resident_bytes: u64,
    /// Total logical GPU bytes of purgeable (`volatile`) [`crate::ImageCache`] head textures.
    pub volatile_bytes: u64,
    /// Total logical GPU bytes of shared fixed-size tail pages (`<= 64 px`) across live
    /// [`crate::ImageCache`] images, accounted outside `resident_bytes` and freed when their last
    /// image handle drops.
    pub tail_bytes: u64,
    /// Total number of live [`crate::ImageCache`] GPU textures (resident heads + volatile heads +
    /// active shared tail pages).
    pub textures: usize,
    /// Logical GPU bytes of unmanaged [`crate::Pixels`] and non-cache atlas pages outside the
    /// [`crate::ImageCache`] residency budget.
    pub unmanaged_bytes: u64,
}

/// Lifecycle state of a budgeted standalone head texture.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HeadState {
    /// Pinned non-volatile in GPU memory and eligible for immediate sampling.
    Resident,
    /// Marked purgeable (`MTLPurgeableState.volatile` on Metal). Must be promoted via
    /// [`touch_or_promote_head`] before sampling.
    Volatile,
}

/// Outcome of probing or promoting a budgeted head texture during frame placement.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HeadLookup {
    /// Head is pinned non-volatile and marked used in this frame.
    Resident,
    /// Head was `Volatile` and the OS reclaimed its backing memory (`MTLPurgeableState.empty`);
    /// the stale texture has been released and the caller must draw its tail / reload.
    Purged,
    /// Head is not resident in this scope (evicted or never uploaded).
    Missing,
}

/// Type-erased GPU control handle for a budgeted head texture, implemented in `rune-render`.
///
/// Every method is invoked strictly outside the global residency coordinator mutex.
#[doc(hidden)]
pub trait GpuHeadControl: Send + Sync + 'static {
    /// Marks the underlying GPU texture purgeable (`MTLPurgeableState.volatile` on Metal).
    /// Returns `true` if the backend supports purgeable memory and kept the texture volatile,
    /// or `false` if the backend lacks purgeable memory (caller should drop/evict it instead).
    fn set_volatile(&self) -> bool;

    /// Promotes a `Volatile` GPU texture back to `NonVolatile`.
    /// Returns `true` if the backing pages are still intact and safe to sample, or `false` if the
    /// OS purged them (`MTLPurgeableState.empty`).
    fn make_non_volatile(&self) -> bool;

    /// Test hook: empties the underlying purgeable texture (`MTLPurgeableState.empty`) so tests
    /// can deterministically exercise OS reclamation.
    fn purge_empty_for_test(&self) -> bool {
        false
    }

    /// Immediately releases the underlying GPU texture and clears any `GpuResidentSlot` reference.
    fn release(&self);
}

/// Registration record passed when a new head texture is created or adopted.
#[doc(hidden)]
pub struct HeadRegistration {
    pub scope: u64,
    pub source_id: u64,
    pub generation: u64,
    pub bytes: u64,
    pub(crate) live: Weak<FrameInner>,
    pub atlas_id: Option<u64>,
    pub control: Option<Arc<dyn GpuHeadControl>>,
    pub supports_purgeable: bool,
}

/// Result returned to [`crate::pixels::ImageAtlas::end_frame`] after global budget enforcement.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EndFrameBudgetPlan {
    /// Kept for compatibility; tails live outside `budget.resident` and are freed only when their
    /// last image handle drops, so this is always `0`.
    pub excess_tail_bytes: u64,
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum ResidencyEvent {
    HeadEvicted { scope: u64, source_id: u64, generation: u64 },
    SourceDropped { source_id: u64 },
}

const DEVICE_SCOPE_BIT: u64 = 1u64 << 63;

/// Scope key for heads owned by a shared GPU device uploader (`device_key`).
#[doc(hidden)]
#[inline]
pub const fn device_scope(device_key: u64) -> u64 {
    DEVICE_SCOPE_BIT | device_key
}

/// Scope key for heads owned by a standalone CPU / headless `ImageAtlas` (`atlas_id`).
#[doc(hidden)]
#[inline]
pub const fn atlas_scope(atlas_id: u64) -> u64 {
    atlas_id & !DEVICE_SCOPE_BIT
}

/// Allocates a process-unique non-zero [`crate::pixels::ImageAtlas`] identity.
pub(crate) fn next_atlas_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    loop {
        let id = NEXT.fetch_add(1, Ordering::Relaxed) & !DEVICE_SCOPE_BIT;
        if id != 0 {
            return id;
        }
    }
}

/// Whether `w × h` belongs to a budgeted image's standalone head (`max(w, h) > 64`).
#[doc(hidden)]
#[inline]
pub const fn is_budget_head_level(w: u32, h: u32) -> bool {
    w > BUDGET_HEAD_THRESHOLD || h > BUDGET_HEAD_THRESHOLD
}

/// Whether `w × h` belongs to a budgeted image's shared tail (`max(w, h) <= 64`).
#[doc(hidden)]
#[inline]
pub const fn is_budget_tail_level(w: u32, h: u32) -> bool {
    !is_budget_head_level(w, h)
}

/// Counts leading mip levels of `base_size` (out of `mip_count`) whose long side exceeds
/// [`BUDGET_HEAD_THRESHOLD`]. Returns `0` for tail-only images (`<= 64 px`).
#[doc(hidden)]
pub fn head_mip_count(base_size: [u32; 2], mip_count: usize) -> usize {
    let mut count = 0usize;
    while count < mip_count {
        let (mw, mh) = crate::mips::mip_dimensions(base_size[0], base_size[1], count);
        if !is_budget_head_level(mw, mh) {
            break;
        }
        count += 1;
    }
    count
}

/// Returns the first tail mip level (`max(w, h) <= 64`) of `base_size` within `0..mip_count`, if
/// any exists.
#[doc(hidden)]
pub fn first_tail_level(base_size: [u32; 2], mip_count: usize) -> Option<(usize, u32, u32)> {
    let head = head_mip_count(base_size, mip_count);
    if head < mip_count {
        let (mw, mh) = crate::mips::mip_dimensions(base_size[0], base_size[1], head);
        if mw > 0 && mh > 0 {
            return Some((head, mw, mh));
        }
    }
    None
}

/// Exact RGBA8 byte sum of mip levels `0..head_mip_count(base_size, mip_count)`.
#[doc(hidden)]
pub fn rgba_head_bytes(base_size: [u32; 2], mip_count: usize) -> u64 {
    let head = head_mip_count(base_size, mip_count);
    let mut total = 0u64;
    for lv in 0..head {
        let (mw, mh) = crate::mips::mip_dimensions(base_size[0], base_size[1], lv);
        total = total.saturating_add(u64::from(mw).saturating_mul(u64::from(mh)).saturating_mul(4));
    }
    total
}

/// Exact block-compressed byte sum of mip levels `0..head_mip_count(base_size, mip_count)`.
#[doc(hidden)]
pub fn block_head_bytes(
    format: crate::BlockFormat,
    base_size: [u32; 2],
    mip_count: usize,
) -> u64 {
    let head = head_mip_count(base_size, mip_count);
    let mut total = 0u64;
    for lv in 0..head {
        let (mw, mh) = crate::mips::mip_dimensions(base_size[0], base_size[1], lv);
        if let Some(bytes) = format.level_byte_len(mw, mh) {
            total = total.saturating_add(bytes as u64);
        }
    }
    total
}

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
fn lru_key(last_touch: u64, key: HeadKey) -> (u64, u64, u64) {
    (last_touch, key.source_id, key.scope)
}

#[derive(Default)]
struct SmallAtlasSet(Vec<u64>);

impl SmallAtlasSet {
    #[inline]
    fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    #[inline]
    fn insert(&mut self, atlas_id: u64) -> bool {
        if !self.0.contains(&atlas_id) {
            self.0.push(atlas_id);
            true
        } else {
            false
        }
    }

    #[inline]
    fn remove(&mut self, atlas_id: u64) -> bool {
        if let Some(pos) = self.0.iter().position(|&id| id == atlas_id) {
            self.0.swap_remove(pos);
            true
        } else {
            false
        }
    }
}

struct HeadRecord {
    generation: u64,
    bytes: u64,
    last_touch: u64,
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
    heads: HashMap<HeadKey, HeadRecord>,
    /// Resident heads ordered by `(last_touch, source_id, scope)` for O(log N) LRU eviction.
    resident_lru: BTreeMap<(u64, u64, u64), HeadKey>,
    /// Volatile heads ordered by `(last_touch, source_id, scope)` for O(log N) LRU eviction.
    volatile_lru: BTreeMap<(u64, u64, u64), HeadKey>,
    /// O(1) index from `source_id` -> tracked scopes (typically 1 scope).
    scopes_by_source: HashMap<u64, Vec<u64>>,
    /// Running byte totals kept exact on every head mutation.
    resident_head_bytes: u64,
    volatile_head_bytes: u64,
    /// Running resident head bytes per scope for O(1) `resident_bytes_for_atlas`.
    resident_bytes_by_scope: HashMap<u64, u64>,
    /// Per-atlas active head lists so frame-end and submit pinning are strictly O(visible).
    atlas_drawn: HashMap<u64, Vec<HeadKey>>,
    atlas_shown: HashMap<u64, Vec<HeadKey>>,
    atlas_pinned: HashMap<u64, Vec<HeadKey>>,
    /// Heads whose source handle dropped while still drawn/pinned; reaped in O(dead).
    dead_heads: Vec<HeadKey>,
    /// Bounded monotonic event log of head evictions and source drops so atlases stay O(changed).
    events: VecDeque<(u64, ResidencyEvent)>,
    next_event_seq: u64,
    /// Device-shared fixed-size tail pages keyed by `(device_key, tail_page_id)` -> logical bytes.
    device_tail_pages: HashMap<(u64, u64), u64>,
    device_tail_bytes: u64,
    /// Per-atlas fallback tail pages (CPU-only / `wasm32`) keyed by `(atlas_id, page_id)` -> bytes.
    atlas_tail_pages: HashMap<(u64, u64), u64>,
    atlas_tail_bytes: u64,
    /// Unmanaged `Pixels` / non-cache pages keyed by `(atlas_id, page_id)` -> logical GPU bytes.
    unmanaged_pages: HashMap<(u64, u64), u64>,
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

    fn insert_head_rec(&mut self, key: HeadKey, rec: HeadRecord) {
        let lk = lru_key(rec.last_touch, key);
        match rec.state {
            HeadState::Resident => {
                self.resident_lru.insert(lk, key);
                self.resident_head_bytes = self.resident_head_bytes.saturating_add(rec.bytes);
                self.add_scope_bytes(key.scope, rec.bytes);
            }
            HeadState::Volatile => {
                self.volatile_lru.insert(lk, key);
                self.volatile_head_bytes = self.volatile_head_bytes.saturating_add(rec.bytes);
            }
        }
        let scopes = self.scopes_by_source.entry(key.source_id).or_default();
        if !scopes.contains(&key.scope) {
            scopes.push(key.scope);
        }
        self.heads.insert(key, rec);
    }

    fn remove_head_rec(&mut self, key: &HeadKey, emit_evicted: bool) -> Option<HeadRecord> {
        let rec = self.heads.remove(key)?;
        let lk = lru_key(rec.last_touch, *key);
        match rec.state {
            HeadState::Resident => {
                self.resident_lru.remove(&lk);
                self.resident_head_bytes = self.resident_head_bytes.saturating_sub(rec.bytes);
                self.sub_scope_bytes(key.scope, rec.bytes);
            }
            HeadState::Volatile => {
                self.volatile_lru.remove(&lk);
                self.volatile_head_bytes = self.volatile_head_bytes.saturating_sub(rec.bytes);
            }
        }
        if let Some(scopes) = self.scopes_by_source.get_mut(&key.source_id) {
            scopes.retain(|&s| s != key.scope);
            if scopes.is_empty() {
                self.scopes_by_source.remove(&key.source_id);
            }
        }
        if emit_evicted {
            self.push_event(ResidencyEvent::HeadEvicted {
                scope: key.scope,
                source_id: key.source_id,
                generation: rec.generation,
            });
        }
        Some(rec)
    }

    fn set_head_state(&mut self, key: HeadKey, new_state: HeadState, new_touch: Option<u64>) {
        let Some(rec) = self.heads.get_mut(&key) else {
            return;
        };
        let old_state = rec.state;
        let old_touch = rec.last_touch;
        let bytes = rec.bytes;
        let target_touch = new_touch.unwrap_or(old_touch);
        if old_state == new_state && old_touch == target_touch {
            return;
        }
        let old_lk = lru_key(old_touch, key);
        match old_state {
            HeadState::Resident => {
                self.resident_lru.remove(&old_lk);
            }
            HeadState::Volatile => {
                self.volatile_lru.remove(&old_lk);
            }
        }
        rec.state = new_state;
        rec.last_touch = target_touch;
        let new_lk = lru_key(target_touch, key);
        match new_state {
            HeadState::Resident => {
                self.resident_lru.insert(new_lk, key);
            }
            HeadState::Volatile => {
                self.volatile_lru.insert(new_lk, key);
            }
        }
        if old_state != new_state {
            match (old_state, new_state) {
                (HeadState::Resident, HeadState::Volatile) => {
                    self.resident_head_bytes = self.resident_head_bytes.saturating_sub(bytes);
                    self.sub_scope_bytes(key.scope, bytes);
                    self.volatile_head_bytes = self.volatile_head_bytes.saturating_add(bytes);
                }
                (HeadState::Volatile, HeadState::Resident) => {
                    self.volatile_head_bytes = self.volatile_head_bytes.saturating_sub(bytes);
                    self.resident_head_bytes = self.resident_head_bytes.saturating_add(bytes);
                    self.add_scope_bytes(key.scope, bytes);
                }
                _ => {}
            }
        }
    }

    fn update_head_bytes(&mut self, key: HeadKey, new_bytes: u64) {
        let Some(rec) = self.heads.get_mut(&key) else {
            return;
        };
        let old_bytes = rec.bytes;
        if old_bytes == new_bytes {
            return;
        }
        let state = rec.state;
        rec.bytes = new_bytes;
        match state {
            HeadState::Resident => {
                self.resident_head_bytes = self
                    .resident_head_bytes
                    .saturating_sub(old_bytes)
                    .saturating_add(new_bytes);
                self.sub_scope_bytes(key.scope, old_bytes);
                self.add_scope_bytes(key.scope, new_bytes);
            }
            HeadState::Volatile => {
                self.volatile_head_bytes = self
                    .volatile_head_bytes
                    .saturating_sub(old_bytes)
                    .saturating_add(new_bytes);
            }
        }
    }

    fn note_drawn(&mut self, key: HeadKey, atlas_id: u64) {
        if let Some(rec) = self.heads.get_mut(&key)
            && rec.drawn_this_frame.insert(atlas_id)
        {
            self.atlas_drawn.entry(atlas_id).or_default().push(key);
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
            let status = self.heads.get(&key).map(|r| (r.is_dead(), r.is_drawn_now()));
            match status {
                Some((true, false)) => {
                    if let Some(rec) = self.remove_head_rec(&key, true)
                        && let Some(ctrl) = rec.control
                    {
                        actions.push(DeferredAction::Release(ctrl));
                    }
                }
                Some((true, true)) => {
                    keep.push(key);
                }
                _ => {}
            }
        }
        self.dead_heads = keep;
    }

    fn enforce_locked(
        &mut self,
        protect: Option<HeadKey>,
        actions: &mut Vec<DeferredAction>,
    ) -> u64 {
        self.reap_dead_heads(actions);
        let Some(budget) = self.budget else {
            return 0;
        };

        // Step 1: demote or release least-recently-used non-drawn Resident heads past `budget.resident`.
        while self.resident_head_bytes > budget.resident {
            let victim = self
                .resident_lru
                .values()
                .copied()
                .find(|&k| {
                    Some(k) != protect
                        && self.heads.get(&k).is_some_and(|r| !r.is_drawn_now())
                });
            let Some(victim_key) = victim else {
                break;
            };
            let (is_dead, can_volatile) = {
                let rec = &self.heads[&victim_key];
                (rec.is_dead(), budget.volatile > 0 && rec.supports_purgeable)
            };
            if is_dead || !can_volatile {
                if let Some(rec) = self.remove_head_rec(&victim_key, true)
                    && let Some(ctrl) = rec.control
                {
                    actions.push(DeferredAction::Release(ctrl));
                }
            } else {
                self.set_head_state(victim_key, HeadState::Volatile, None);
                if let Some(rec) = self.heads.get(&victim_key)
                    && let Some(ctrl) = rec.control.clone()
                {
                    actions.push(DeferredAction::SetVolatile(
                        victim_key,
                        rec.generation,
                        ctrl,
                    ));
                }
            }
        }

        // Step 2: free least-recently-used Volatile heads past `budget.volatile`.
        while self.volatile_head_bytes > budget.volatile {
            let Some((_, victim_key)) = self.volatile_lru.first_key_value().map(|(&lk, &k)| (lk, k)) else {
                break;
            };
            if let Some(rec) = self.remove_head_rec(&victim_key, true)
                && let Some(ctrl) = rec.control
            {
                actions.push(DeferredAction::Release(ctrl));
            } else {
                break;
            }
        }

        // Shared tail pages are accounted separately in `GpuStats::tail_bytes` and are never
        // evicted while their image handle lives.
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
                if c.heads
                    .get(&key)
                    .is_some_and(|r| r.generation == generation && r.state == HeadState::Volatile)
                {
                    let _removed = c.remove_head_rec(&key, true);
                    to_release.push(ctrl);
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
            let _excess = c.enforce_locked(None, &mut actions);
        } else {
            // Budget cleared: detach tracked heads without disturbing existing renderer textures
            // (legacy `end_frame` will reclaim them naturally).
            c.heads.clear();
            c.resident_lru.clear();
            c.volatile_lru.clear();
            c.scopes_by_source.clear();
            c.resident_head_bytes = 0;
            c.volatile_head_bytes = 0;
            c.resident_bytes_by_scope.clear();
            c.atlas_drawn.clear();
            c.atlas_shown.clear();
            c.atlas_pinned.clear();
            c.dead_heads.clear();
            c.atlas_tail_pages.clear();
            c.atlas_tail_bytes = 0;
        }
    }
    run_actions(actions);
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
#[doc(hidden)]
pub fn register_head(reg: HeadRegistration) {
    if !gpu_budget_active() {
        return;
    }
    let key = HeadKey { scope: reg.scope, source_id: reg.source_id };
    let mut actions = Vec::new();
    {
        let mut c = coordinator().lock().unwrap_or_else(|e| e.into_inner());
        if c.budget.is_none() {
            return;
        }
        #[cfg(any(test, feature = "test-hooks"))]
        let supports_purgeable = reg.supports_purgeable || (reg.control.is_none() && c.mock_purgeable);
        #[cfg(not(any(test, feature = "test-hooks")))]
        let supports_purgeable = reg.supports_purgeable;
        let touch = c.next_clock();
        if c.heads.contains_key(&key) {
            c.set_head_state(key, HeadState::Resident, Some(touch));
            c.update_head_bytes(key, reg.bytes);
            if let Some(existing) = c.heads.get_mut(&key) {
                if existing.generation != reg.generation
                    && let Some(old_ctrl) = existing.control.take()
                {
                    actions.push(DeferredAction::Release(old_ctrl));
                }
                existing.generation = reg.generation;
                existing.live = reg.live;
                if let Some(ctrl) = reg.control {
                    existing.control = Some(ctrl);
                    existing.supports_purgeable = supports_purgeable;
                }
                #[cfg(any(test, feature = "test-hooks"))]
                {
                    existing.mock_purged = false;
                }
            }
            if let Some(aid) = reg.atlas_id {
                c.note_drawn(key, aid);
            }
        } else {
            let mut drawn = SmallAtlasSet::default();
            if let Some(aid) = reg.atlas_id {
                drawn.insert(aid);
                c.atlas_drawn.entry(aid).or_default().push(key);
            }
            c.insert_head_rec(
                key,
                HeadRecord {
                    generation: reg.generation,
                    bytes: reg.bytes,
                    last_touch: touch,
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
        }
        // Protect `key` only when actively drawn on a live atlas frame; off-thread warmed
        // uploads (`atlas_id: None`) stay strictly bounded (including `budget = 0`).
        let protect = reg.atlas_id.map(|_| key);
        let _excess = c.enforce_locked(protect, &mut actions);
    }
    run_actions(actions);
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
        let matches = c.heads.get(&key).is_some_and(|r| r.generation == generation);
        if matches {
            c.update_head_bytes(key, bytes);
            if let Some(rec) = c.heads.get_mut(&key) {
                if let Some(old) = rec.control.replace(control) {
                    actions.push(DeferredAction::Release(old));
                }
                rec.supports_purgeable = supports_purgeable;
            }
        }
    }
    run_actions(actions);
}

/// Checks whether `(scope, source_id, generation)` is currently resident (non-volatile) without
/// mutating state (used by `ImageAtlas::can_hold`).
#[doc(hidden)]
pub fn is_head_resident(scope: u64, source_id: u64, generation: u64) -> bool {
    if !gpu_budget_active() {
        return false;
    }
    let c = coordinator().lock().unwrap_or_else(|e| e.into_inner());
    c.heads
        .get(&HeadKey { scope, source_id })
        .is_some_and(|r| r.generation == generation && r.state == HeadState::Resident)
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