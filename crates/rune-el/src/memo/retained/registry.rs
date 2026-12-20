//! Per-window mounted-region registry, environment stamp, and heap gauge accounting.

use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};

use rune_core::HashMap;

use crate::el::used::retained_region_used;
use crate::runtime::{ScopeNode, ViewportMetrics};

use super::hub::{IngressQueue, RegionHub};
use super::{RetainedBuilderFn, RetainedFallbackReason, RetainedStats};

static NEXT_WINDOW_ID: AtomicU64 = AtomicU64::new(1);

fn shrink_map<K: Eq + std::hash::Hash, V>(m: &mut HashMap<K, V>, floor: usize) {
    let cap = (m.len().saturating_mul(2)).max(floor);
    if m.capacity() > rune_core::hash_usable_cap(cap) {
        m.shrink_to(cap);
    }
}

#[inline]
fn eq_or_under(p: &str, anc: &str) -> bool {
    p == anc || p.strip_prefix(anc).is_some_and(|rest| rest.starts_with('/'))
}

/// Global tree-level flags cached by [`RetainedRegistry`] while any region is mounted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct RetainedNodeFlags {
    pub has_non_reusable_global: bool,
    #[doc(hidden)] pub has_redacted: bool,
}

/// Snapshot of window environment values that must hold across an isolated splice.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct EnvStamp {
    pub memo_env: u64,
    #[doc(hidden)] pub text_epoch: u64,
    pub viewport: [u32; 2],
    #[doc(hidden)] pub window_size: [u32; 2],
    pub visible_viewport: [u32; 4],
    #[doc(hidden)] pub unoccluded_viewport: [u32; 2],
    pub keyboard_resizes: bool,
}

impl EnvStamp {
    #[doc(hidden)] pub fn new(
        memo_env: u64,
        text_epoch: u64,
        viewport: (f32, f32),
        window_size: (f32, f32),
        metrics: ViewportMetrics,
    ) -> Self {
        Self {
            memo_env,
            text_epoch,
            viewport: [viewport.0.to_bits(), viewport.1.to_bits()],
            window_size: [window_size.0.to_bits(), window_size.1.to_bits()],
            visible_viewport: metrics.visible.map(f32::to_bits),
            unoccluded_viewport: [metrics.unoccluded.0.to_bits(), metrics.unoccluded.1.to_bits()],
            keyboard_resizes: metrics.keyboard_resizes,
        }
    }
}

#[doc(hidden)] pub struct StagedRegion {
    pub id: u64,
    #[doc(hidden)] pub path: String,
    pub hub: Weak<RegionHub>,
    #[doc(hidden)] pub provided: Option<Rc<ScopeNode>>,
    pub builder: RetainedBuilderFn,
    #[doc(hidden)] pub duplicate_in_pass: bool,
    pub had_static_children: bool,
    #[doc(hidden)] pub had_on_path: bool,
    pub region_reads: crate::memo::RetainedRegionReads,
    #[cfg(debug_assertions)]
    #[doc(hidden)] pub snapshot: Vec<String>,
}

#[doc(hidden)] pub struct MountedRegion {
    pub id: u64,
    #[doc(hidden)] pub path: String,
    pub generation: u64,
    #[doc(hidden)] pub hub: Weak<RegionHub>,
    pub provided: Option<Rc<ScopeNode>>,
    #[doc(hidden)] pub builder: RetainedBuilderFn,
    pub duplicate_in_pass: bool,
    #[doc(hidden)] pub had_static_children: bool,
    pub had_on_path: bool,
    #[doc(hidden)] pub region_reads: crate::memo::RetainedRegionReads,
    #[cfg(debug_assertions)]
    #[doc(hidden)] pub snapshot: Vec<String>,
}

static RETAINED_GAUGE: procwatch::Gauge = procwatch::Gauge::heap("rune.runtime.retained");

/// Per-window registry of mounted [`RetainedRegion`]s, owned inside `CommitState`.
#[doc(hidden)] pub struct RetainedRegistry {
    window_id: u64,
    ingress: Option<Arc<IngressQueue>>,
    pending_batch: Vec<u64>,
    #[doc(hidden)] pub mounted: HashMap<u64, MountedRegion>,
    pub path_to_id: HashMap<String, u64>,
    staged: Vec<StagedRegion>,
    staged_path_to_id: HashMap<String, u64>,
    staging_pass: bool,
    env_stamp: Option<EnvStamp>,
    /// True when the committed tree contains any `aspect_fit` or `anchored_fit` node.
    #[doc(hidden)] pub has_non_reusable_global: bool,
    pub has_redacted: bool,
    region_reads: crate::memo::RetainedRegionReads,
    unmounted_region_reads: crate::memo::RetainedRegionReads,
    #[doc(hidden)] pub stats: RetainedStats,
    gauge: procwatch::Lease,
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub last_splice_order: Vec<u64>,
}

impl Default for RetainedRegistry {
    fn default() -> Self {
        Self {
            window_id: NEXT_WINDOW_ID.fetch_add(1, Ordering::Relaxed),
            ingress: None,
            pending_batch: Vec::new(),
            mounted: HashMap::default(),
            path_to_id: HashMap::default(),
            staged: Vec::new(),
            staged_path_to_id: HashMap::default(),
            staging_pass: false,
            env_stamp: None,
            has_non_reusable_global: false,
            has_redacted: false,
            region_reads: crate::memo::RetainedRegionReads::NONE,
            unmounted_region_reads: crate::memo::RetainedRegionReads::NONE,
            stats: RetainedStats::default(),
            gauge: procwatch::Lease::empty(&RETAINED_GAUGE),
            #[cfg(any(test, feature = "test-helpers"))]
            last_splice_order: Vec::new(),
        }
    }
}

impl Drop for RetainedRegistry {
    #[inline]
    fn drop(&mut self) {
        if !retained_region_used()
            && self.ingress.is_none()
            && self.pending_batch.capacity() == 0
            && self.mounted.capacity() == 0
            && self.path_to_id.capacity() == 0
            && self.staged.capacity() == 0
            && self.staged_path_to_id.capacity() == 0
        {
            std::mem::forget(self.ingress.take());
            std::mem::forget(std::mem::take(&mut self.pending_batch));
            std::mem::forget(std::mem::take(&mut self.mounted));
            std::mem::forget(std::mem::take(&mut self.path_to_id));
            std::mem::forget(std::mem::take(&mut self.staged));
            std::mem::forget(std::mem::take(&mut self.staged_path_to_id));
            return;
        }
        self.drop_cold();
    }
}

impl RetainedRegistry {
    #[cold] #[inline(never)]
    fn drop_cold(&mut self) {
        let hubs: Vec<Arc<RegionHub>> = self
            .mounted
            .drain()
            .filter_map(|(_, entry)| entry.hub.upgrade())
            .collect();
        self.path_to_id.clear();
        self.staged.clear();
        self.staged_path_to_id.clear();
        self.staging_pass = false;
        self.pending_batch.clear();
        if let Some(ingress) = self.ingress.as_ref() {
            ingress.clear();
        }
        self.gauge.set(0);
        for hub in hubs {
            hub.disconnect(Some(self.window_id));
        }
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn has_ingress_for_test(&self) -> bool {
        self.ingress.is_some()
    }

    #[inline]
    #[doc(hidden)] pub fn is_active(&self) -> bool {
        retained_region_used()
            && (!self.mounted.is_empty()
                || !self.staged.is_empty()
                || !self.region_reads.is_empty())
    }

    #[inline]
    #[doc(hidden)] pub fn window_size_read(&self) -> crate::runtime::WindowSizeRead {
        if !retained_region_used() { return crate::runtime::WindowSizeRead::NONE; }
        self.region_reads.window_size
    }

    #[inline]
    #[doc(hidden)] pub fn window_focused_read(&self) -> bool {
        retained_region_used() && self.region_reads.window_focused
    }

    #[inline]
    #[doc(hidden)] pub fn system_screen_reader_read(&self) -> bool {
        retained_region_used() && self.region_reads.system_screen_reader
    }

    #[inline]
    #[doc(hidden)] pub fn clock_generation_read(&self) -> bool {
        retained_region_used() && self.region_reads.clock_generation
    }

    #[inline]
    #[doc(hidden)] pub fn keyboard_inset_read(&self) -> bool {
        retained_region_used() && self.region_reads.keyboard_inset
    }

    #[inline]
    #[doc(hidden)] pub fn blur_allowed_read(&self) -> bool {
        retained_region_used() && self.region_reads.blur_allowed
    }

    #[inline]
    #[doc(hidden)] pub fn wall_wake(&self) -> Option<i128> {
        if !retained_region_used() { return None; }
        self.region_reads.wall_wake
    }

    fn recompute_region_reads(&mut self) {
        let mut reads = self.unmounted_region_reads;
        for entry in self.mounted.values() {
            reads = reads.merge(entry.region_reads);
        }
        self.region_reads = reads;
    }

    #[inline]
    #[doc(hidden)] pub fn begin_staging(&mut self) {
        if !retained_region_used() { return; }
        self.staging_pass = true;
    }

    #[inline]
    #[doc(hidden)] pub fn clear_staged(&mut self) {
        if !retained_region_used() { return; }
        self.clear_staged_cold();
    }

    #[cold] #[inline(never)]
    fn clear_staged_cold(&mut self) {
        self.staged.clear();
        self.staged_path_to_id.clear();
        self.staging_pass = false;
    }

    #[inline]
    #[doc(hidden)] pub fn stage(&mut self, staged: StagedRegion) {
        if !retained_region_used() { return; }
        self.stage_cold(staged);
    }

    #[cold] #[inline(never)]
    fn stage_cold(&mut self, staged: StagedRegion) {
        self.staging_pass = true;
        if let Some(existing) = self.staged.iter_mut().find(|s| s.id == staged.id) {
            existing.duplicate_in_pass = true;
            existing.region_reads = existing.region_reads.merge(staged.region_reads);
            return;
        }
        self.staged_path_to_id.insert(staged.path.clone(), staged.id);
        self.staged.push(staged);
    }

    /// Whether `id` was staged more than once during the current rebuild pass.
    #[inline]
    #[doc(hidden)] pub fn is_staged_duplicate(&self, id: u64) -> bool {
        if !retained_region_used() { return false; }
        self.is_staged_duplicate_cold(id)
    }

    #[cold] #[inline(never)]
    fn is_staged_duplicate_cold(&self, id: u64) -> bool {
        self.staged.iter().any(|s| s.id == id && s.duplicate_in_pass)
    }

    /// Whether `id` is staged at `path` in the current pass without duplication and was already
    /// mounted at that exact `path` in the previous commit.
    #[inline]
    #[doc(hidden)] pub fn is_staged_same_path(&self, id: u64, path: &str) -> bool {
        if !retained_region_used() { return false; }
        self.is_staged_same_path_cold(id, path)
    }

    #[cold] #[inline(never)]
    fn is_staged_same_path_cold(&self, id: u64, path: &str) -> bool {
        let Some(staged) = self.staged.iter().find(|s| s.id == id) else { return false; };
        !staged.duplicate_in_pass
            && staged.path == path
            && self.mounted.get(&id).is_some_and(|m| m.path == path)
    }

    /// Whether `id` is staged at `path` in the current pass without duplication (regardless of
    /// whether it was mounted in the immediately previous commit), for parked sibling remounts.
    #[inline]
    #[doc(hidden)] pub fn is_staged_at_path(&self, id: u64, path: &str) -> bool {
        if !retained_region_used() { return false; }
        self.is_staged_at_path_cold(id, path)
    }

    #[cold] #[inline(never)]
    fn is_staged_at_path_cold(&self, id: u64, path: &str) -> bool {
        self.staged
            .iter()
            .find(|s| s.id == id)
            .is_some_and(|staged| !staged.duplicate_in_pass && staged.path == path)
    }

    /// Whether any region staged during the current rebuild pass sits strictly beneath `prefix`.
    #[inline]
    #[doc(hidden)] pub fn has_staged_under(&self, prefix: &str) -> bool {
        if !retained_region_used() { return false; }
        self.has_staged_under_cold(prefix)
    }

    #[cold] #[inline(never)]
    fn has_staged_under_cold(&self, prefix: &str) -> bool {
        self.staged.iter().any(|s| {
            s.path.strip_prefix(prefix).is_some_and(|rest| rest.starts_with('/'))
        })
    }

    #[inline]
    fn is_entry_live(&self, id: u64, generation: u64) -> bool {
        let Some(entry) = self.mounted.get(&id) else { return false; };
        if entry.generation != generation { return false; }
        entry.hub.upgrade().is_some_and(|hub| hub.current_generation() == generation)
    }

    fn take_live_batch(&mut self) -> Vec<u64> {
        let mut batch = std::mem::take(&mut self.pending_batch);
        let before = batch.len();
        batch.retain(|&id| self.mounted.get(&id).is_some_and(|e| self.is_entry_live(id, e.generation)));
        self.stats.stale_dropped = self.stats.stale_dropped.saturating_add((before - batch.len()) as u64);
        batch
    }

    /// Whether `token` targets a live mount currently owned by this window.
    #[inline]
    #[doc(hidden)] pub fn owns_token(&self, token: &super::RegionToken) -> bool {
        if !retained_region_used() { return false; }
        self.owns_token_cold(token)
    }

    #[cold] #[inline(never)]
    fn owns_token_cold(&self, token: &super::RegionToken) -> bool {
        let Some(key) = token.key() else { return false; };
        self.is_entry_live(key.id(), key.generation())
    }

    /// Non-mutating check for whether a snapshotted or queued invalidation targets a live mount.
    #[inline] #[doc(hidden)] pub fn has_pending_live(&self) -> bool {
        retained_region_used() && (!self.pending_batch.is_empty() || self.has_pending_live_cold())
    }

    #[cold] #[inline(never)]
    fn has_pending_live_cold(&self) -> bool {
        if self.mounted.is_empty() { return false; }
        self.ingress
            .as_ref()
            .is_some_and(|ingress| ingress.has_live(|id, gen_id| self.is_entry_live(id, gen_id)))
    }

    /// Whether `path` lies at or under any snapshotted (or queued) live dirty region.
    #[inline]
    #[doc(hidden)] pub fn path_under_pending_live(&self, path: &str) -> bool {
        if !retained_region_used() { return false; }
        self.path_under_pending_live_cold(path)
    }

    #[cold] #[inline(never)]
    fn path_under_pending_live_cold(&self, path: &str) -> bool {
        if self.mounted.is_empty() { return false; }
        if !self.pending_batch.is_empty() {
            return self.pending_batch.iter().any(|id| self.mounted.get(id).is_some_and(|e| eq_or_under(path, e.path.as_str())));
        }
        self.ingress.as_ref().is_some_and(|ingress| {
            ingress.has_live(|id, gen_id| self.is_entry_live(id, gen_id) && self.mounted.get(&id).is_some_and(|e| eq_or_under(path, e.path.as_str())))
        })
    }

    /// Drains queued live invalidations once into a per-commit snapshot (reusing any unconsumed
    /// snapshot) so scoped anchor capture and `drain_live_order` consume the exact same batch;
    /// later invalidations stay queued in `ingress` for the next frame.
    #[inline] #[doc(hidden)] pub fn snapshot_live_order(&mut self) -> bool {
        retained_region_used() && self.snapshot_live_order_cold()
    }
    #[cold] #[inline(never)]
    fn snapshot_live_order_cold(&mut self) -> bool {
        if self.pending_batch.is_empty() { self.pending_batch = self.drain_live_order_cold(); }
        !self.pending_batch.is_empty()
    }

    /// Whether `path` encloses, equals, or descends from any region in the active snapshot.
    #[inline] #[doc(hidden)] pub fn path_overlaps_pending_batch(&self, path: &str) -> bool {
        retained_region_used() && self.path_overlaps_pending_batch_cold(path)
    }
    #[cold] #[inline(never)]
    fn path_overlaps_pending_batch_cold(&self, path: &str) -> bool {
        self.pending_batch.iter().any(|id| {
            self.mounted.get(id).is_none_or(|e| {
                path.is_empty() || e.path.is_empty() || eq_or_under(path, e.path.as_str()) || eq_or_under(e.path.as_str(), path)
            })
        })
    }

    /// Drops stale/unmounted entries from the active snapshot or ingress queue (updating
    /// `stale_dropped`) and returns whether at least one live mount still awaits splicing.
    #[inline]
    #[doc(hidden)] pub fn prune_and_has_live(&mut self) -> bool {
        if !retained_region_used() { return false; }
        self.prune_and_has_live_cold()
    }

    #[cold] #[inline(never)]
    fn prune_and_has_live_cold(&mut self) -> bool {
        if !self.pending_batch.is_empty() {
            self.pending_batch = self.take_live_batch();
            if !self.pending_batch.is_empty() { return true; }
        }
        let Some(ingress) = self.ingress.as_ref() else { return false; };
        let (has_live, dropped) = {
            let mounted = &self.mounted;
            ingress.prune_and_has_live(|id, gen_id| {
                mounted.get(&id).is_some_and(|entry| {
                    entry.generation == gen_id
                        && entry.hub.upgrade().is_some_and(|hub| hub.current_generation() == gen_id)
                })
            })
        };
        if dropped > 0 {
            self.stats.stale_dropped = self.stats.stale_dropped.saturating_add(dropped);
        }
        has_live
    }

    /// Drains the active snapshot (if captured) or queued invalidations in deterministic
    /// first-seen ingress order, discarding stale generations and counting them in `stale_dropped`.
    #[inline]
    #[doc(hidden)] pub fn drain_live_order(&mut self) -> Vec<u64> {
        if !retained_region_used() { return Vec::new(); }
        self.drain_live_order_cold()
    }

    #[cold] #[inline(never)]
    fn drain_live_order_cold(&mut self) -> Vec<u64> {
        if !self.pending_batch.is_empty() { return self.take_live_batch(); }
        let Some(raw) = self.ingress.as_ref().map(|q| q.drain_ordered()) else { return Vec::new(); };
        let mut out = Vec::with_capacity(raw.len());
        for entry in raw {
            if self.is_entry_live(entry.id, entry.generation) {
                out.push(entry.id);
            } else {
                self.stats.stale_dropped = self.stats.stale_dropped.saturating_add(1);
            }
        }
        out
    }

    #[inline]
    #[doc(hidden)] pub fn clear_pending(&mut self) {
        if !retained_region_used() { return; }
        self.clear_pending_cold();
    }

    #[cold] #[inline(never)]
    fn clear_pending_cold(&mut self) {
        self.pending_batch.clear();
        if let Some(ingress) = self.ingress.as_ref() { ingress.clear(); }
    }

    #[inline]
    #[doc(hidden)] pub fn env_matches(&self, stamp: EnvStamp) -> bool {
        retained_region_used() && self.env_stamp == Some(stamp)
    }

    #[inline]
    #[doc(hidden)] pub fn update_env_stamp(&mut self, stamp: EnvStamp) {
        if !retained_region_used() { return; }
        self.env_stamp = Some(stamp);
    }

    #[inline]
    #[doc(hidden)] pub fn note_fallback(&mut self, reason: RetainedFallbackReason) {
        if !retained_region_used() { return; }
        self.note_fallback_cold(reason);
    }

    #[cold] #[inline(never)]
    fn note_fallback_cold(&mut self, reason: RetainedFallbackReason) {
        self.stats.fallbacks = self.stats.fallbacks.saturating_add(1);
        self.stats.last_fallback = Some(reason);
    }

    #[inline]
    #[doc(hidden)] pub fn refresh_waker(&self, wake: &Arc<crate::live::Wake>) {
        if !retained_region_used() { return; }
        self.refresh_waker_cold(wake);
    }

    #[cold] #[inline(never)]
    fn refresh_waker_cold(&self, wake: &Arc<crate::live::Wake>) {
        for entry in self.mounted.values() {
            if let Some(hub) = entry.hub.upgrade() {
                hub.refresh_waker(self.window_id, wake);
            }
        }
    }

    /// Whether a currently mounted region sits directly on `path`.
    #[inline]
    #[doc(hidden)] pub fn has_at(&self, path: &str) -> bool {
        if !retained_region_used() { return false; }
        self.has_at_cold(path)
    }

    #[cold] #[inline(never)]
    fn has_at_cold(&self, path: &str) -> bool {
        self.path_to_id.contains_key(path)
    }

    /// Returns the innermost staged or mounted [`RetainedRegion`](super::RetainedRegion) ID at or
    /// enclosing `path`, walking path prefixes from longest to shortest in `O(depth)`.
    #[inline]
    #[doc(hidden)] pub fn enclosing_id(&self, path: &str) -> Option<u64> {
        if !retained_region_used() { return None; }
        self.enclosing_id_cold(path)
    }

    #[cold] #[inline(never)]
    fn enclosing_id_cold(&self, path: &str) -> Option<u64> {
        let map = if self.staging_pass || !self.staged_path_to_id.is_empty() {
            &self.staged_path_to_id
        } else {
            &self.path_to_id
        };
        if map.is_empty() { return None; }
        let mut cur = path;
        loop {
            if let Some(&id) = map.get(cur) { return Some(id); }
            let (parent, _) = cur.rsplit_once('/')?;
            cur = parent;
        }
    }

    /// Whether any currently mounted region sits at or under `prefix` (`O(1)` when empty).
    #[inline]
    #[doc(hidden)] pub fn has_under(&self, prefix: &str) -> bool {
        if !retained_region_used() { return false; }
        self.has_under_cold(prefix)
    }

    #[cold] #[inline(never)]
    fn has_under_cold(&self, prefix: &str) -> bool {
        !self.path_to_id.is_empty() && self.paths_under(prefix).next().is_some()
    }

    /// Iterates the paths of all currently mounted regions sitting at or under `prefix`.
    #[inline]
    #[doc(hidden)] pub fn paths_under<'a>(&'a self, prefix: &'a str) -> impl Iterator<Item = &'a str> + 'a {
        retained_region_used()
            .then(|| self.path_to_id.keys())
            .into_iter()
            .flatten()
            .map(String::as_str)
            .filter(move |&p| {
                p == prefix || p.strip_prefix(prefix).is_some_and(|rest| rest.starts_with('/'))
            })
    }

    /// Refreshes cached global node flags after a `CommitKind::Remount` that adds or removes
    /// virtual rows while keeping mounted retained regions intact.
    #[inline]
    #[doc(hidden)] pub fn refresh_global_node_flags(
        &mut self,
        node_flags: impl FnOnce() -> RetainedNodeFlags,
    ) {
        if !retained_region_used() { return; }
        self.cache_global_node_flags(node_flags);
    }

    #[cold] #[inline(never)]
    fn cache_global_node_flags(&mut self, node_flags: impl FnOnce() -> RetainedNodeFlags) {
        if self.mounted.is_empty() {
            self.has_non_reusable_global = false;
            self.has_redacted = false;
            return;
        }
        let flags = node_flags();
        self.has_non_reusable_global = flags.has_non_reusable_global;
        self.has_redacted = flags.has_redacted;
    }

    /// Commits regions staged during a full `Rebuild`, immediately disconnecting any logically
    /// unmounted regions while leaving their visual exit nodes in `Scene`.
    ///
    /// Does **not** clear `self.ingress`: pending entries were drained before `view()` ran, so
    /// concurrent worker invalidations that arrived mid-build remain queued for the next frame.
    #[inline]
    #[doc(hidden)] pub fn commit_staged(
        &mut self,
        node_flags: impl FnOnce() -> RetainedNodeFlags,
        wake: &Arc<crate::live::Wake>,
        env_stamp: EnvStamp,
    ) {
        if !retained_region_used() { return; }
        let mut node_flags = Some(node_flags);
        self.commit_staged_cold(
            &mut || if let Some(func) = node_flags.take() { func() } else { RetainedNodeFlags::default() },
            wake,
            env_stamp,
        );
    }

    #[cold] #[inline(never)]
    fn commit_staged_cold(
        &mut self,
        node_flags: &mut dyn FnMut() -> RetainedNodeFlags,
        wake: &Arc<crate::live::Wake>,
        env_stamp: EnvStamp,
    ) {
        let staged = std::mem::take(&mut self.staged);
        self.staged_path_to_id.clear();
        self.staging_pass = false;
        let mut prev = std::mem::take(&mut self.mounted);
        self.path_to_id.clear();
        self.unmounted_region_reads = crate::memo::RetainedRegionReads::NONE;

        if !staged.is_empty() {
            self.mounted.reserve(staged.len());
            self.path_to_id.reserve(staged.len());
            let ingress = self.ingress.get_or_insert_with(|| Arc::new(IngressQueue::default()));
            for item in staged {
                let Some(hub) = item.hub.upgrade() else {
                    self.unmounted_region_reads = self.unmounted_region_reads.merge(item.region_reads);
                    continue;
                };
                let prev_entry = prev.remove(&item.id);
                let same_path = prev_entry.as_ref().is_some_and(|old| old.path == item.path);
                let Some(generation) = hub.mount(self.window_id, same_path, ingress, wake) else {
                    // Already mounted in another live window: keep first window's mount intact.
                    self.unmounted_region_reads = self.unmounted_region_reads.merge(item.region_reads);
                    continue;
                };
                self.path_to_id.insert(item.path.clone(), item.id);
                self.mounted.insert(
                    item.id,
                    MountedRegion {
                        id: item.id, path: item.path, generation, hub: item.hub,
                        provided: item.provided, builder: item.builder,
                        duplicate_in_pass: item.duplicate_in_pass,
                        had_static_children: item.had_static_children,
                        had_on_path: item.had_on_path, region_reads: item.region_reads,
                        #[cfg(debug_assertions)] snapshot: item.snapshot,
                    },
                );
            }
        }

        // Disconnect every region that left the live tree immediately on logical unmount.
        for (_, gone) in prev.drain() {
            if let Some(ingress) = self.ingress.as_ref() { ingress.purge(gone.id); }
            if let Some(hub) = gone.hub.upgrade() { hub.disconnect(Some(self.window_id)); }
        }

        self.recompute_region_reads();
        self.env_stamp = Some(env_stamp);
        self.cache_global_node_flags(node_flags);
        self.sync_gauge();
    }

    /// Updates snapshots and global flags after an isolated `CommitKind::Retained` splice without
    /// altering any mounted region's generation or subscriptions.
    #[inline]
    #[doc(hidden)] pub fn commit_splice(
        &mut self,
        node_flags: impl FnOnce() -> RetainedNodeFlags,
        env_stamp: EnvStamp,
        updated_region_reads: Vec<(u64, crate::memo::RetainedRegionReads)>,
        #[cfg(debug_assertions)] updated_snapshots: Vec<(u64, Vec<String>)>,
    ) {
        if !retained_region_used() { return; }
        let mut node_flags = Some(node_flags);
        self.commit_splice_cold(
            &mut || if let Some(func) = node_flags.take() { func() } else { RetainedNodeFlags::default() },
            env_stamp,
            updated_region_reads,
            #[cfg(debug_assertions)]
            updated_snapshots,
        );
    }

    #[cold] #[inline(never)]
    fn commit_splice_cold(
        &mut self,
        node_flags: &mut dyn FnMut() -> RetainedNodeFlags,
        env_stamp: EnvStamp,
        updated_region_reads: Vec<(u64, crate::memo::RetainedRegionReads)>,
        #[cfg(debug_assertions)] updated_snapshots: Vec<(u64, Vec<String>)>,
    ) {
        for (id, reads) in updated_region_reads {
            if let Some(entry) = self.mounted.get_mut(&id) { entry.region_reads = reads; }
        }
        #[cfg(debug_assertions)]
        for (id, snap) in updated_snapshots {
            if let Some(entry) = self.mounted.get_mut(&id) { entry.snapshot = snap; }
        }
        self.recompute_region_reads();
        self.env_stamp = Some(env_stamp);
        self.cache_global_node_flags(node_flags);
        self.sync_gauge();
    }

    /// Snapshot of per-window retained-region statistics including live mount/subscription counts.
    #[inline]
    #[doc(hidden)] pub fn snapshot_stats(&self) -> RetainedStats {
        if !retained_region_used() { return RetainedStats::default(); }
        self.snapshot_stats_cold()
    }

    #[cold] #[inline(never)]
    fn snapshot_stats_cold(&self) -> RetainedStats {
        let mut mounted = 0usize;
        let mut live_subscriptions = 0usize;
        for entry in self.mounted.values() {
            if let Some(hub) = entry.hub.upgrade()
                && hub.current_generation() == entry.generation
            {
                mounted += 1;
                live_subscriptions = live_subscriptions.saturating_add(hub.live_subscriptions());
            }
        }
        RetainedStats { mounted, live_subscriptions, ..self.stats }
    }

    #[inline]
    #[doc(hidden)] pub fn trim_unused(&mut self) {
        if !retained_region_used() { return; }
        self.trim_unused_cold();
    }

    #[cold] #[inline(never)]
    fn trim_unused_cold(&mut self) {
        let _ = self.prune_and_has_live_cold();
        self.mounted.retain(|_, entry| {
            entry.hub.upgrade().is_some_and(|hub| hub.current_generation() == entry.generation)
        });
        self.path_to_id.retain(|_, id| self.mounted.contains_key(id));
        self.recompute_region_reads();
        self.sync_gauge();
    }

    #[inline]
    #[doc(hidden)] pub fn rest(&mut self) {
        if !retained_region_used() { return; }
        self.rest_cold();
    }

    #[cold] #[inline(never)]
    fn rest_cold(&mut self) {
        self.trim_unused_cold();
        if let Some(ingress) = self.ingress.as_ref() { ingress.rest(); }
        shrink_map(&mut self.mounted, 16);
        shrink_map(&mut self.path_to_id, 16);
        shrink_map(&mut self.staged_path_to_id, 8);
        let staged_cap = (self.staged.len().saturating_mul(2)).max(8);
        if self.staged.capacity() > staged_cap {
            self.staged.shrink_to(staged_cap);
        }
        if self.pending_batch.capacity() > 8 { self.pending_batch.shrink_to(8); }
        self.sync_gauge();
    }

    fn sync_gauge(&mut self) {
        if !procwatch::gauges_enabled() { return; }
        use std::mem::size_of;
        let mut bytes = self.ingress.as_ref().map_or(0, |q| q.approx_bytes())
            .saturating_add(self.pending_batch.capacity().saturating_mul(size_of::<u64>()))
            .saturating_add(self.mounted.capacity().saturating_mul(size_of::<(u64, MountedRegion)>()))
            .saturating_add(self.path_to_id.capacity().saturating_mul(size_of::<(String, u64)>()))
            .saturating_add(self.staged.capacity().saturating_mul(size_of::<StagedRegion>()))
            .saturating_add(self.staged_path_to_id.capacity().saturating_mul(size_of::<(String, u64)>()));
        for path_key in self.staged_path_to_id.keys().chain(self.path_to_id.keys()) {
            bytes = bytes.saturating_add(path_key.capacity());
        }
        for entry in self.mounted.values() {
            bytes = bytes.saturating_add(entry.path.capacity());
            if let Some(hub) = entry.hub.upgrade() { bytes = bytes.saturating_add(hub.approx_bytes()); }
            #[cfg(debug_assertions)]
            {
                bytes = bytes.saturating_add(entry.snapshot.capacity().saturating_mul(size_of::<String>()));
                for line in &entry.snapshot { bytes = bytes.saturating_add(line.capacity()); }
            }
        }
        self.gauge.set(bytes);
    }
}