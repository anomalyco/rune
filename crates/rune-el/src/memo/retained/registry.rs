//! Per-window mounted-region registry, environment stamp, and heap gauge accounting.

use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};

use rune_core::HashMap;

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
    ingress: Arc<IngressQueue>,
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
            ingress: Arc::new(IngressQueue::default()),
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
    fn drop(&mut self) {
        let hubs: Vec<Arc<RegionHub>> = self
            .mounted
            .drain()
            .filter_map(|(_, entry)| entry.hub.upgrade())
            .collect();
        self.path_to_id.clear();
        self.staged.clear();
        self.staged_path_to_id.clear();
        self.staging_pass = false;
        self.ingress.clear();
        self.gauge.set(0);
        for hub in hubs {
            hub.disconnect(Some(self.window_id));
        }
    }
}

impl RetainedRegistry {
    #[inline]
    #[doc(hidden)] pub fn is_active(&self) -> bool {
        !self.mounted.is_empty()
            || !self.staged.is_empty()
            || !self.region_reads.is_empty()
    }

    #[inline]
    #[doc(hidden)] pub fn window_size_read(&self) -> crate::runtime::WindowSizeRead {
        self.region_reads.window_size
    }

    #[inline]
    #[doc(hidden)] pub fn window_focused_read(&self) -> bool {
        self.region_reads.window_focused
    }

    #[inline]
    #[doc(hidden)] pub fn clock_generation_read(&self) -> bool {
        self.region_reads.clock_generation
    }

    #[inline]
    #[doc(hidden)] pub fn wall_wake(&self) -> Option<i128> {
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
        self.staging_pass = true;
    }

    #[inline]
    #[doc(hidden)] pub fn clear_staged(&mut self) {
        self.staged.clear();
        self.staged_path_to_id.clear();
        self.staging_pass = false;
    }

    #[doc(hidden)] pub fn stage(&mut self, staged: StagedRegion) {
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
        self.staged.iter().any(|s| s.id == id && s.duplicate_in_pass)
    }

    /// Whether `id` is staged at `path` in the current pass without duplication and was already
    /// mounted at that exact `path` in the previous commit.
    #[inline]
    #[doc(hidden)] pub fn is_staged_same_path(&self, id: u64, path: &str) -> bool {
        let Some(staged) = self.staged.iter().find(|s| s.id == id) else {
            return false;
        };
        !staged.duplicate_in_pass
            && staged.path == path
            && self.mounted.get(&id).is_some_and(|m| m.path == path)
    }

    /// Whether `id` is staged at `path` in the current pass without duplication (regardless of
    /// whether it was mounted in the immediately previous commit), for parked sibling remounts.
    #[inline]
    #[doc(hidden)] pub fn is_staged_at_path(&self, id: u64, path: &str) -> bool {
        self.staged
            .iter()
            .find(|s| s.id == id)
            .is_some_and(|staged| !staged.duplicate_in_pass && staged.path == path)
    }

    /// Whether any region staged during the current rebuild pass sits strictly beneath `prefix`.
    #[inline]
    #[doc(hidden)] pub fn has_staged_under(&self, prefix: &str) -> bool {
        self.staged.iter().any(|s| {
            s.path
                .strip_prefix(prefix)
                .is_some_and(|rest| rest.starts_with('/'))
        })
    }

    #[inline]
    fn is_entry_live(&self, id: u64, generation: u64) -> bool {
        let Some(entry) = self.mounted.get(&id) else {
            return false;
        };
        if entry.generation != generation {
            return false;
        }
        entry
            .hub
            .upgrade()
            .is_some_and(|hub| hub.current_generation() == generation)
    }

    /// Whether `token` targets a live mount currently owned by this window.
    #[inline]
    #[doc(hidden)] pub fn owns_token(&self, token: &super::RegionToken) -> bool {
        let Some(key) = token.key() else {
            return false;
        };
        self.is_entry_live(key.id(), key.generation())
    }

    /// Non-mutating check for whether any queued invalidation targets a currently live mount.
    #[inline]
    #[doc(hidden)] pub fn has_pending_live(&self) -> bool {
        if self.mounted.is_empty() {
            return false;
        }
        self.ingress.has_live(|id, gen_id| self.is_entry_live(id, gen_id))
    }

    /// Whether `path` lies at or under any queued live dirty region.
    #[doc(hidden)] pub fn path_under_pending_live(&self, path: &str) -> bool {
        if self.mounted.is_empty() {
            return false;
        }
        self.ingress.has_live(|id, gen_id| {
            self.is_entry_live(id, gen_id)
                && self.mounted.get(&id).is_some_and(|e| {
                    path == e.path
                        || path
                            .strip_prefix(e.path.as_str())
                            .is_some_and(|rest| rest.starts_with('/'))
                })
        })
    }

    /// Drops stale/unmounted entries from the ingress queue (updating `stale_dropped`) and returns
    /// whether at least one live mount still awaits splicing.
    #[doc(hidden)] pub fn prune_and_has_live(&mut self) -> bool {
        let (has_live, dropped) = {
            let mounted = &self.mounted;
            self.ingress.prune_and_has_live(|id, gen_id| {
                mounted.get(&id).is_some_and(|entry| {
                    entry.generation == gen_id
                        && entry
                            .hub
                            .upgrade()
                            .is_some_and(|hub| hub.current_generation() == gen_id)
                })
            })
        };
        if dropped > 0 {
            self.stats.stale_dropped = self.stats.stale_dropped.saturating_add(dropped);
        }
        has_live
    }

    /// Drains queued invalidations in deterministic first-seen ingress order, discarding stale
    /// generations and counting them in `stale_dropped`.
    #[doc(hidden)] pub fn drain_live_order(&mut self) -> Vec<u64> {
        let raw = self.ingress.drain_ordered();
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

    #[doc(hidden)] pub fn clear_pending(&mut self) {
        self.ingress.clear();
    }

    #[inline]
    #[doc(hidden)] pub fn env_matches(&self, stamp: EnvStamp) -> bool {
        self.env_stamp == Some(stamp)
    }

    #[doc(hidden)] pub fn update_env_stamp(&mut self, stamp: EnvStamp) {
        self.env_stamp = Some(stamp);
    }

    #[inline]
    #[doc(hidden)] pub fn note_fallback(&mut self, reason: RetainedFallbackReason) {
        self.stats.fallbacks = self.stats.fallbacks.saturating_add(1);
        self.stats.last_fallback = Some(reason);
    }

    #[doc(hidden)] pub fn refresh_waker(&self, wake: &Arc<crate::live::Wake>) {
        for entry in self.mounted.values() {
            if let Some(hub) = entry.hub.upgrade() {
                hub.refresh_waker(self.window_id, wake);
            }
        }
    }

    /// Whether a currently mounted region sits directly on `path`.
    #[inline]
    #[doc(hidden)] pub fn has_at(&self, path: &str) -> bool {
        self.path_to_id.contains_key(path)
    }

    /// Returns the innermost staged or mounted [`RetainedRegion`](super::RetainedRegion) ID at or
    /// enclosing `path`, walking path prefixes from longest to shortest in `O(depth)`.
    #[doc(hidden)] pub fn enclosing_id(&self, path: &str) -> Option<u64> {
        let map = if self.staging_pass || !self.staged_path_to_id.is_empty() {
            &self.staged_path_to_id
        } else {
            &self.path_to_id
        };
        if map.is_empty() {
            return None;
        }
        let mut cur = path;
        loop {
            if let Some(&id) = map.get(cur) {
                return Some(id);
            }
            let (parent, _) = cur.rsplit_once('/')?;
            cur = parent;
        }
    }

    /// Whether any currently mounted region sits at or under `prefix` (`O(1)` when empty).
    #[inline]
    #[doc(hidden)] pub fn has_under(&self, prefix: &str) -> bool {
        if self.path_to_id.is_empty() {
            return false;
        }
        self.paths_under(prefix).next().is_some()
    }

    /// Iterates the paths of all currently mounted regions sitting at or under `prefix`.
    #[inline]
    #[doc(hidden)] pub fn paths_under<'a>(&'a self, prefix: &'a str) -> impl Iterator<Item = &'a str> + 'a {
        self.path_to_id.keys().map(String::as_str).filter(move |&p| {
            p == prefix
                || p.strip_prefix(prefix)
                    .is_some_and(|rest| rest.starts_with('/'))
        })
    }

    /// Refreshes cached global node flags after a `CommitKind::Remount` that adds or removes
    /// virtual rows while keeping mounted retained regions intact.
    #[inline]
    #[doc(hidden)] pub fn refresh_global_node_flags(
        &mut self,
        node_flags: impl FnOnce() -> RetainedNodeFlags,
    ) {
        self.cache_global_node_flags(node_flags);
    }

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
    #[doc(hidden)] pub fn commit_staged(
        &mut self,
        node_flags: impl FnOnce() -> RetainedNodeFlags,
        wake: &Arc<crate::live::Wake>,
        env_stamp: EnvStamp,
    ) {
        let staged = std::mem::take(&mut self.staged);
        self.staged_path_to_id.clear();
        self.staging_pass = false;
        let mut prev = std::mem::take(&mut self.mounted);
        self.path_to_id.clear();

        if !staged.is_empty() {
            self.mounted.reserve(staged.len());
            self.path_to_id.reserve(staged.len());
        }
        self.unmounted_region_reads = crate::memo::RetainedRegionReads::NONE;

        for item in staged {
            let Some(hub) = item.hub.upgrade() else {
                self.unmounted_region_reads =
                    self.unmounted_region_reads.merge(item.region_reads);
                continue;
            };
            let prev_entry = prev.remove(&item.id);
            let same_path = prev_entry
                .as_ref()
                .is_some_and(|old| old.path == item.path);
            let Some(generation) = hub.mount(self.window_id, same_path, &self.ingress, wake) else {
                // Already mounted in another live window: keep first window's mount intact.
                self.unmounted_region_reads =
                    self.unmounted_region_reads.merge(item.region_reads);
                continue;
            };
            self.path_to_id.insert(item.path.clone(), item.id);
            self.mounted.insert(
                item.id,
                MountedRegion {
                    id: item.id,
                    path: item.path,
                    generation,
                    hub: item.hub,
                    provided: item.provided,
                    builder: item.builder,
                    duplicate_in_pass: item.duplicate_in_pass,
                    had_static_children: item.had_static_children,
                    had_on_path: item.had_on_path,
                    region_reads: item.region_reads,
                    #[cfg(debug_assertions)]
                    snapshot: item.snapshot,
                },
            );
        }

        // Disconnect every region that left the live tree immediately on logical unmount.
        for (_, gone) in prev.drain() {
            self.ingress.purge(gone.id);
            if let Some(hub) = gone.hub.upgrade() {
                hub.disconnect(Some(self.window_id));
            }
        }

        self.recompute_region_reads();
        self.env_stamp = Some(env_stamp);
        self.cache_global_node_flags(node_flags);
        self.sync_gauge();
    }

    /// Updates snapshots and global flags after an isolated `CommitKind::Retained` splice without
    /// altering any mounted region's generation or subscriptions.
    #[doc(hidden)] pub fn commit_splice(
        &mut self,
        node_flags: impl FnOnce() -> RetainedNodeFlags,
        env_stamp: EnvStamp,
        updated_region_reads: Vec<(u64, crate::memo::RetainedRegionReads)>,
        #[cfg(debug_assertions)] updated_snapshots: Vec<(u64, Vec<String>)>,
    ) {
        for (id, reads) in updated_region_reads {
            if let Some(entry) = self.mounted.get_mut(&id) {
                entry.region_reads = reads;
            }
        }
        #[cfg(debug_assertions)]
        for (id, snap) in updated_snapshots {
            if let Some(entry) = self.mounted.get_mut(&id) {
                entry.snapshot = snap;
            }
        }
        self.recompute_region_reads();
        self.env_stamp = Some(env_stamp);
        self.cache_global_node_flags(node_flags);
        self.sync_gauge();
    }

    /// Snapshot of per-window retained-region statistics including live mount/subscription counts.
    #[doc(hidden)] pub fn snapshot_stats(&self) -> RetainedStats {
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
        RetainedStats {
            mounted,
            live_subscriptions,
            ..self.stats
        }
    }

    #[doc(hidden)] pub fn trim_unused(&mut self) {
        let _ = self.prune_and_has_live();
        self.mounted.retain(|_, entry| {
            entry
                .hub
                .upgrade()
                .is_some_and(|hub| hub.current_generation() == entry.generation)
        });
        self.path_to_id.retain(|_, id| self.mounted.contains_key(id));
        self.recompute_region_reads();
        self.sync_gauge();
    }

    #[doc(hidden)] pub fn rest(&mut self) {
        self.trim_unused();
        self.ingress.rest();
        shrink_map(&mut self.mounted, 16);
        shrink_map(&mut self.path_to_id, 16);
        shrink_map(&mut self.staged_path_to_id, 8);
        let staged_cap = (self.staged.len().saturating_mul(2)).max(8);
        if self.staged.capacity() > staged_cap {
            self.staged.shrink_to(staged_cap);
        }
        self.sync_gauge();
    }

    fn sync_gauge(&mut self) {
        if !procwatch::gauges_enabled() {
            return;
        }
        let mut bytes = self.ingress.approx_bytes();
        bytes = bytes
            .saturating_add(
                self.mounted
                    .capacity()
                    .saturating_mul(std::mem::size_of::<(u64, MountedRegion)>()),
            )
            .saturating_add(
                self.path_to_id
                    .capacity()
                    .saturating_mul(std::mem::size_of::<(String, u64)>()),
            )
            .saturating_add(
                self.staged
                    .capacity()
                    .saturating_mul(std::mem::size_of::<StagedRegion>()),
            )
            .saturating_add(
                self.staged_path_to_id
                    .capacity()
                    .saturating_mul(std::mem::size_of::<(String, u64)>()),
            );
        for path_key in self.staged_path_to_id.keys() {
            bytes = bytes.saturating_add(path_key.capacity());
        }
        for path_key in self.path_to_id.keys() {
            bytes = bytes.saturating_add(path_key.capacity());
        }
        for entry in self.mounted.values() {
            bytes = bytes.saturating_add(entry.path.capacity());
            if let Some(hub) = entry.hub.upgrade() {
                bytes = bytes.saturating_add(hub.approx_bytes());
            }
            #[cfg(debug_assertions)]
            {
                bytes = bytes.saturating_add(
                    entry
                        .snapshot
                        .capacity()
                        .saturating_mul(std::mem::size_of::<String>()),
                );
                for line in &entry.snapshot {
                    bytes = bytes.saturating_add(line.capacity());
                }
            }
        }
        self.gauge.set(bytes);
    }
}