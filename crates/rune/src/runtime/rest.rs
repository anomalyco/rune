//! Rest-time memory release across the runtime's owning subsystems and companion thread-local caches.

use std::cell::RefCell;

use super::*;

type RestCallback = std::rc::Rc<dyn Fn(&dyn std::any::Any, u64)>;

struct CompanionSlot {
    value: std::rc::Rc<dyn std::any::Any>,
    rest: Option<RestCallback>,
}

#[derive(Default)]
struct CompanionInner {
    slots: std::collections::HashMap<std::any::TypeId, CompanionSlot>,
    commit_gen: std::cell::Cell<u64>,
}

#[derive(Default)]
struct ThreadRuntimes {
    /// Live runtime IDs on this thread that have committed since their last `rest()`.
    active: std::collections::HashSet<u64>,
    /// Most recent global `commit_generation()` recorded by each live committed runtime.
    last_commit: std::collections::HashMap<u64, u64>,
}

thread_local! {
    /// Thread-shared font-independent rest callbacks; fired only once every live runtime rests.
    static REST_HOOKS: RefCell<Vec<fn()>> = const { RefCell::new(Vec::new()) };
    /// Scoped handle to the currently building runtime's per-runtime companion store.
    static ACTIVE_COMPANION: RefCell<Option<std::rc::Rc<RefCell<CompanionInner>>>> = const { RefCell::new(None) };
    /// Detached fallback store for standalone helper/unit-test calls outside any `Runtime` build.
    static DETACHED_COMPANION: std::rc::Rc<RefCell<CompanionInner>> =
        std::rc::Rc::new(RefCell::new(CompanionInner::default()));
    /// Active/resting runtime membership and last commit stamps for thread-shared cache rest gating.
    static THREAD_RUNTIMES: RefCell<ThreadRuntimes> = RefCell::new(ThreadRuntimes::default());
}

/// Restores the outer `ACTIVE_COMPANION` scope when a view build finishes or unwinds.
#[must_use]
pub(in crate::runtime) struct CompanionScope(Option<std::rc::Rc<RefCell<CompanionInner>>>);

impl Drop for CompanionScope {
    fn drop(&mut self) {
        let prev = self.0.take();
        ACTIVE_COMPANION
            .try_with(|cell| {
                if let Ok(mut slot) = cell.try_borrow_mut() {
                    *slot = prev;
                }
            })
            .ok();
    }
}

/// Per-runtime type-indexed storage for companion crates (`rune-kit`, `rune-mermaid`).
///
/// Owned by `HostState` so normal field drop glue releases every slot when its `Runtime<S>`
/// drops without implementing `Drop` on `RuntimeCore`.
pub(in crate::runtime) struct CompanionStore {
    runtime_id: u64,
    inner: std::rc::Rc<RefCell<CompanionInner>>,
    gpu_residency: std::cell::Cell<Option<crate::render::WindowResidency>>,
    gpu_resources: std::cell::Cell<Option<crate::render::GpuResourceUsage>>,
    gpu_resources_hosted: std::cell::Cell<bool>,
    release_damage_copy: std::cell::Cell<bool>,
    gpu_resource_reads: RefCell<Vec<crate::el::GpuResourcesRead>>,
}

impl CompanionStore {
    pub(in crate::runtime) fn new(runtime_id: u64) -> Self {
        Self {
            runtime_id,
            inner: std::rc::Rc::new(RefCell::new(CompanionInner::default())),
            gpu_residency: std::cell::Cell::new(None),
            gpu_resources: std::cell::Cell::new(None),
            gpu_resources_hosted: std::cell::Cell::new(false),
            release_damage_copy: std::cell::Cell::new(false),
            gpu_resource_reads: RefCell::new(Vec::new()),
        }
    }

    #[inline]
    pub(in crate::runtime) fn runtime_id(&self) -> u64 {
        self.runtime_id
    }

    #[inline]
    pub(in crate::runtime) fn gpu_residency(&self) -> Option<crate::render::WindowResidency> {
        self.gpu_residency.get()
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    pub(in crate::runtime) fn set_gpu_residency(&self, snapshot: Option<crate::render::WindowResidency>) {
        self.gpu_residency.set(snapshot);
    }

    #[inline]
    pub(in crate::runtime) fn gpu_resources(&self) -> Option<crate::render::GpuResourceUsage> {
        self.gpu_resources.get()
    }

    #[cfg(any(test, not(target_arch = "wasm32")))]
    #[inline]
    pub(in crate::runtime) fn set_gpu_resources(&self, usage: Option<crate::render::GpuResourceUsage>) {
        self.gpu_resources.set(usage);
    }

    #[inline]
    pub(in crate::runtime) fn gpu_resources_hosted(&self) -> bool {
        self.gpu_resources_hosted.get()
    }

    #[cfg(any(test, not(target_arch = "wasm32")))]
    #[inline]
    pub(in crate::runtime) fn set_gpu_resources_hosted(&self, hosted: bool) {
        self.gpu_resources_hosted.set(hosted);
    }

    #[inline]
    pub(in crate::runtime) fn request_release_damage_copy(&self) {
        self.release_damage_copy.set(true);
    }

    #[cfg(any(test, not(target_arch = "wasm32")))]
    #[inline]
    pub(in crate::runtime) fn take_release_damage_copy(&self) -> bool {
        self.release_damage_copy.replace(false)
    }

    pub(in crate::runtime) fn push_gpu_resource_reads(&self, reads: Vec<crate::el::GpuResourcesRead>) {
        self.gpu_resource_reads.borrow_mut().extend(reads);
    }

    #[cfg(any(test, not(target_arch = "wasm32")))]
    #[inline]
    pub(in crate::runtime) fn has_pending_gpu_resource_reads(&self) -> bool {
        !self.gpu_resource_reads.borrow().is_empty()
    }

    #[cfg(any(test, not(target_arch = "wasm32")))]
    pub(in crate::runtime) fn take_gpu_resource_reads(&self) -> Vec<crate::el::GpuResourcesRead> {
        std::mem::take(&mut *self.gpu_resource_reads.borrow_mut())
    }

    pub(in crate::runtime) fn note_commit(&self, global_commit: u64) {
        THREAD_RUNTIMES
            .try_with(|tr| {
                if let Ok(mut tr) = tr.try_borrow_mut() {
                    tr.active.insert(self.runtime_id);
                    tr.last_commit.insert(self.runtime_id, global_commit);
                }
            })
            .ok();
    }

    pub(in crate::runtime) fn scope(&self, runtime_commit_gen: u64) -> CompanionScope {
        self.inner.borrow().commit_gen.set(runtime_commit_gen);
        let prev = ACTIVE_COMPANION
            .try_with(|cell| cell.borrow_mut().replace(std::rc::Rc::clone(&self.inner)))
            .ok()
            .flatten();
        CompanionScope(prev)
    }

    pub(in crate::runtime) fn rest(&mut self, runtime_commit_gen: u64) {
        let callbacks: Vec<(std::rc::Rc<dyn std::any::Any>, RestCallback)> = {
            let inner = self.inner.borrow();
            inner.commit_gen.set(runtime_commit_gen);
            inner
                .slots
                .values()
                .filter_map(|s| {
                    s.rest
                        .as_ref()
                        .map(|cb| (std::rc::Rc::clone(&s.value), std::rc::Rc::clone(cb)))
                })
                .collect()
        };
        for (value, cb) in callbacks {
            cb(value.as_ref(), runtime_commit_gen);
        }
    }

    pub(in crate::runtime) fn mark_at_rest(&self) -> bool {
        THREAD_RUNTIMES
            .try_with(|tr| {
                if let Ok(mut tr) = tr.try_borrow_mut() {
                    tr.active.remove(&self.runtime_id);
                    tr.active.is_empty()
                } else {
                    false
                }
            })
            .unwrap_or(false)
    }
}

impl Drop for CompanionStore {
    fn drop(&mut self) {
        THREAD_RUNTIMES
            .try_with(|tr| {
                if let Ok(mut tr) = tr.try_borrow_mut() {
                    tr.active.remove(&self.runtime_id);
                    tr.last_commit.remove(&self.runtime_id);
                }
            })
            .ok();
        if let Ok(mut inner) = self.inner.try_borrow_mut() {
            inner.slots.clear();
        }
    }
}

fn current_companion() -> std::rc::Rc<RefCell<CompanionInner>> {
    ACTIVE_COMPANION
        .try_with(|cell| cell.borrow().clone())
        .ok()
        .flatten()
        .unwrap_or_else(|| DETACHED_COMPANION.with(std::rc::Rc::clone))
}

/// Returns the active runtime's per-runtime slot of type `T`, creating it with `init` on first
/// access and registering an optional per-runtime `rest(slot, runtime_commit_gen)` callback.
/// Outside a `Runtime` view build, uses a detached thread-local store so standalone builders and
/// unit tests never touch any live `Runtime`.
#[doc(hidden)]
pub fn runtime_slot<T: 'static>(
    init: impl FnOnce() -> T,
    rest: Option<fn(&mut T, u64)>,
) -> std::rc::Rc<RefCell<T>> {
    let store = current_companion();
    let tid = std::any::TypeId::of::<T>();
    if let Some(existing) = store.borrow().slots.get(&tid).map(|s| std::rc::Rc::clone(&s.value))
        && let Ok(typed) = existing.downcast::<RefCell<T>>()
    {
        return typed;
    }
    let created = std::rc::Rc::new(RefCell::new(init()));
    let rest_cb: Option<RestCallback> = rest.map(|f| {
        std::rc::Rc::new(move |any: &dyn std::any::Any, commit_gen: u64| {
            if let Some(cell) = any.downcast_ref::<RefCell<T>>()
                && let Ok(mut guard) = cell.try_borrow_mut()
            {
                f(&mut guard, commit_gen);
            }
        }) as RestCallback
    });
    let mut guard = store.borrow_mut();
    let entry = guard.slots.entry(tid).or_insert_with(|| CompanionSlot {
        value: std::rc::Rc::clone(&created) as std::rc::Rc<dyn std::any::Any>,
        rest: rest_cb,
    });
    std::rc::Rc::clone(&entry.value)
        .downcast::<RefCell<T>>()
        .unwrap_or(created)
}

/// Returns the active building runtime's own 1-based commit generation, or
/// [`commit_generation`] when called outside a `Runtime` view build.
#[doc(hidden)]
pub fn runtime_commit_generation() -> u64 {
    ACTIVE_COMPANION
        .try_with(|cell| cell.borrow().as_ref().map(|s| s.borrow().commit_gen.get()))
        .ok()
        .flatten()
        .unwrap_or_else(commit_generation)
}

/// Whether global `commit` matches the most recent commit of any live runtime on this thread
/// (falling back to `commit == commit_generation()` when no committed runtime is live).
#[doc(hidden)]
pub fn is_live_commit(commit: u64) -> bool {
    if commit == 0 {
        return false;
    }
    THREAD_RUNTIMES
        .try_with(|tr| {
            tr.try_borrow().ok().map(|tr| {
                if tr.last_commit.is_empty() {
                    commit == commit_generation()
                } else {
                    tr.last_commit.values().any(|&c| c == commit)
                }
            })
        })
        .ok()
        .flatten()
        .unwrap_or_else(|| commit == commit_generation())
}

/// Registers a thread-local cache rest callback (for companion crates such as `rune-kit`).
/// Deduplicated by function pointer; runs once per window rest on this thread.
#[doc(hidden)]
pub fn register_thread_rest_hook(hook: fn()) {
    REST_HOOKS.try_with(|hooks| {
        if let Ok(mut list) = hooks.try_borrow_mut()
            && !list.iter().any(|&f| std::ptr::fn_addr_eq(f, hook))
        {
            list.push(hook);
        }
    }).ok();
}

fn run_thread_rest_hooks() {
    let mut i = 0;
    loop {
        let hook = REST_HOOKS
            .try_with(|hooks| hooks.try_borrow().ok().and_then(|list| list.get(i).copied()))
            .ok()
            .flatten();
        let Some(f) = hook else { break };
        f();
        i += 1;
    }
}

pub(in crate::runtime) fn shrink_vec<T>(v: &mut Vec<T>, floor: usize) {
    let cap = (v.len().saturating_mul(2)).max(floor);
    if v.capacity() > cap {
        v.shrink_to(cap);
    }
}

pub(in crate::runtime) fn shrink_clear<T>(v: &mut Vec<T>, floor: usize) {
    v.clear();
    if v.capacity() > floor {
        v.shrink_to(floor);
    }
}

pub(in crate::runtime) fn shrink_map<K: Eq + std::hash::Hash, V, S: std::hash::BuildHasher>(m: &mut std::collections::HashMap<K, V, S>, floor: usize) {
    let cap = (m.len().saturating_mul(2)).max(floor);
    if m.capacity() > cap {
        m.shrink_to(cap);
    }
}

pub(in crate::runtime) fn shrink_set<K: Eq + std::hash::Hash, S: std::hash::BuildHasher>(s: &mut std::collections::HashSet<K, S>, floor: usize) {
    let cap = (s.len().saturating_mul(2)).max(floor);
    if s.capacity() > cap {
        s.shrink_to(cap);
    }
}

impl paint_state::PaintState {
    /// Syncs `rune.runtime.paint` (`RuntimeCore.instances`/`marks` + `PaintKeep` + paint scratch).
    #[inline]
    pub(in crate::runtime) fn sync_paint_gauge(&mut self, inst_cap: usize, marks_cap: usize) {
        if procwatch::gauges_enabled() {
            let bytes = inst_cap * size_of::<Instance>()
                + marks_cap * size_of::<u32>()
                + self.keep.retained_bytes()
                + self.scratch_retained_bytes();
            self.paint_gauge.set(bytes);
        }
    }
}

impl types::TreeState {
    pub(super) fn rest(&mut self, idle_rest: bool, memo_active: bool) {
        let live = self.nodes.len();
        let input_fresh = self.fresh_input_indices().is_some();
        shrink_vec(&mut self.nodes, 64);
        // On periodic active trims keep spare_nodes large enough to ping-pong the current tree
        // without reallocating on the next commit; on true idle rest release it completely.
        if idle_rest {
            self.spare_nodes = Vec::new();
        } else {
            self.spare_nodes.clear();
            let spare_cap = live.max(64);
            if self.spare_nodes.capacity() > spare_cap.saturating_mul(2) {
                self.spare_nodes.shrink_to(spare_cap);
            }
        }
        self.node_index.rest(&self.nodes);
        shrink_vec(&mut self.built_ids, 64);
        shrink_map(&mut self.path_ids, 64);
        shrink_map(&mut self.exit_slots, 16);
        shrink_vec(&mut self.aspect_snap, 16);
        self.exit_mask.rest(live);
        shrink_vec(&mut self.versioned_shape_nodes, 16);
        self.input_indices.rest();
        if input_fresh {
            let nodes_gen = self.nodes_gen();
            self.input_indices.mark_fresh(nodes_gen, &self.nodes);
        }
        self.key_index.rest();
        self.lists.rest();
        self.report_gates.rest();
        self.sync_nodes_gauge(memo_active);
    }
}

impl hit::HitState {
    pub(super) fn rest(&mut self, live_nodes: usize) {
        let nf = (live_nodes.saturating_mul(2)).max(64);
        shrink_vec(&mut self.hits, nf);
        shrink_vec(&mut self.wheel_hits, nf);
        shrink_vec(&mut self.overlay_hits, 32);
        shrink_vec(&mut self.help_hits, 32);
        shrink_vec(&mut self.drop_hits, 32);
        self.clear_disabled_cursor_cache();
        self.clear_grids();
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(super) fn release_hidden(&mut self) {
        self.hits = Vec::new();
        self.wheel_hits = Vec::new();
        self.overlay_hits = Vec::new();
        self.help_hits = Vec::new();
        self.help_held = None;
        self.drop_hits = Vec::new();
        self.clear_disabled_cursor_cache();
        self.clear_grids();
    }
}

impl requests::ScrollTables {
    pub(super) fn rest(&mut self) {
        shrink_vec(&mut self.stuck, 32);
        shrink_vec(&mut self.sticky_frame, 32);
        shrink_vec(&mut self.sticky_bands, 32);
        shrink_map(&mut self.fold_sections, 16);
        shrink_map(&mut self.scrolls, 16);
        self.requests.rest();
    }
}

fn node_has_pixels(n: &Node) -> bool {
    n.vis.cold.get().is_some_and(|v| v.pixels.is_some() || v.image_menu.is_some())
        || n.text().is_some_and(|t| t.cold.pills.iter().any(crate::text::PillChip::has_image))
        || n.input.as_ref().is_some_and(|i| i.has_pixel_closures())
}

impl RuntimeCore {
    /// Drops uploaded image atlas pages and every `Pixels` / `Image` reference kept in the last
    /// committed tree, spare node buffer, memo cache and virtual list tables, marking the view
    /// dirty so the next visible frame rebuilds and re-uploads any image the view still shows.
    ///
    /// Called when a window or overlay hides, goes unseen/rested, or changes state while hidden,
    /// so `Pixels` handles the app drops while hidden are freed immediately without showing the
    /// window. Does nothing (and leaves memos and `dirty` untouched) when the runtime holds no
    /// image pages or `Pixels` references.
    pub(crate) fn drop_images(&mut self) {
        let mut dropped = self.images.clear();
        if !self.tree.spare_nodes.is_empty() {
            let had_spare = self.tree.spare_nodes.iter().any(node_has_pixels);
            self.tree.spare_nodes.clear();
            dropped |= had_spare;
        }
        let has_tree_pixels = self.tree.nodes.iter().any(node_has_pixels);
        let has_memo_pixels = self.commit.memo_has_pixels();
        let has_virtual_pixels = self.commit.virtual_inputs.values().any(|i| i.has_pixel_closures())
            || self.commit.virtuals.values().any(|v| {
                v.selection.stored.values().any(crate::memo::el_has_pixels)
                    || v.selection.pins.has_pill_images()
            });
        if dropped || has_tree_pixels || has_memo_pixels || has_virtual_pixels {
            // Clear memos first so `Cold` / `SharedBox` refcounts drop to 1 before mutating in place.
            self.commit.clear_memo();
        }
        if has_tree_pixels {
            for node in &mut self.tree.nodes {
                if node.vis.cold.get().is_some_and(|v| v.pixels.is_some() || v.image_menu.is_some())
                    && let Some(vis) = node.vis.cold.get_mut_if_some()
                {
                    vis.pixels = None;
                    vis.image_menu = None;
                }
                if node.text().is_some_and(|t| t.cold.pills.iter().any(crate::text::PillChip::has_image))
                    && let Some(text) = node.text_mut()
                    && let Some(cold) = text.cold.get_mut_if_some()
                {
                    for pill in &mut cold.pills {
                        pill.image = None;
                        if let Some(bare) = pill.bare.as_mut() {
                            bare.image = None;
                        }
                    }
                }
                if let Some(input) = node.input_mut() {
                    input.clear_pixel_closures();
                }
            }
            dropped = true;
        }
        if has_virtual_pixels {
            for input in self.commit.virtual_inputs.values_mut() {
                input.clear_pixel_closures();
            }
            for v in self.commit.virtuals.values_mut() {
                if v.selection.stored.values().any(crate::memo::el_has_pixels) {
                    v.selection.stored.clear();
                }
                v.selection.pins.clear_pill_images();
            }
            dropped = true;
        }
        if dropped || has_memo_pixels {
            self.paint.fast.invalidate_idle();
            self.commit.dirty = true;
        }
    }

    /// Drops in-flight text flights, cached glyph and icon masks, outline records, cached glyph
    /// runs and cached text quads when a hidden non-prewarmed overlay gives its GPU surface back.
    /// The next visible frame places what it draws again.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn drop_hidden_masks(&mut self) {
        self.paint.fast.invalidate_idle();
        self.motion.clear_flights();
        self.text.release_masks();
        self.paint.text_quads.clear();
        self.paint.gradient_glyphs.clear();
    }

    /// Releases CPU glyph/icon/image atlas backing stores and rest-retained text, layout, paint,
    /// and hit-test caches when a closed/hidden window drops its GPU (`Host::release`,
    /// `release_gpu_when_closed`). Preserves node identities, focus, scroll offsets, editing
    /// state, scene tracks, and background timers/wakes, and marks the view dirty so the next
    /// `build_for_show()` or visible frame rebuilds and re-uploads cleanly on reopen.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn release_hidden(&mut self) {
        self.drop_images();
        for node in &mut self.tree.nodes {
            if node.has_text() {
                node.set_text_layout(None);
                node.set_text_epoch(0);
            }
        }
        self.tree.spare_nodes = Vec::new();
        self.tree.built_ids = Vec::new();
        self.tree.built = false;
        self.instances = Vec::new();
        self.marks = Vec::new();
        self.surfaces = Vec::new();
        self.motion.clear_flights();
        self.text.release_hidden();
        self.paint.release_hidden();
        self.hit.release_hidden();
        self.commit.clear_memo();
        self.commit.layout = LayoutEngine::with_capacity(0);
        self.commit.rest();
        self.commit.dirty = true;
        self.commit.relayout = true;
        self.tree.sync_nodes_gauge(false);
        self.commit.sync_scene_gauge(&self.scene);
        self.sync_interaction_gauge();
    }

    fn shrink_frame_tables(&mut self, idle_rest: bool) {
        let live_nodes = self.tree.nodes.len();
        let live_inst = self.instances.len();
        shrink_vec(&mut self.instances, live_inst.max(128));
        shrink_vec(&mut self.marks, live_inst.max(128));
        shrink_vec(&mut self.surfaces, 16);
        self.hit.rest(live_nodes);
        if let Some(scope) = self.kbd.modal_scope.as_mut() {
            scope.rest();
        }
        self.scroll.rest();
        self.paint.rest(live_nodes, live_inst, idle_rest, &self.tree);
        self.paint.sync_paint_gauge(self.instances.capacity(), self.marks.capacity());
        self.pointer.rest();
        self.edit.rest();
        self.frame.rest();
        shrink_vec(&mut self.events, 32);
        self.scene.shrink_to_live();
        self.commit.sync_scene_gauge(&self.scene);
        self.sync_interaction_gauge();
        if let Some(a11y) = self.host.a11y_mut() {
            a11y.rest();
        }
    }

    /// Periodic soft trim during sustained continuous drawing (`RestEffect::TrimUnused`): releases
    /// stale text layouts (keeping the last commit and every layout or elision still held by a
    /// live node), unshown image atlas slots and empty pages (preserving `shown` slots, deferred
    /// rects, and shared animated decoders, while shrinking 4x oversized shelf pages and flagging
    /// movable sparse high-`y` slots for downward relocation), orphaned path IDs, oversized
    /// node/commit/paint/motion/a11y scratch capacity (with 2x live headroom), and dormant scene
    /// slots (when no spring, exit, or travel is running). Keeps in-grace cold memos and parked
    /// virtual lists warm, skips companion thread-local rest hooks (which clear caches globally
    /// across windows/overlays), rewind-tape compaction, and `App::on_rest`, never disturbs
    /// active loops or springs, and never marks the view dirty.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn trim_unused(&mut self) {
        // Release `spare_nodes` before trimming text/images so stale `Rc<Layout>` references from
        // prior commits drop their strong counts on this pass.
        self.prune_path_ids();
        self.tree.rest(false, !self.commit.memo.is_empty());
        self.commit.trim_unused();
        self.text.trim_unused();
        self.images.trim_unused();
        self.motion.rest(&self.tree.node_index);
        self.shrink_frame_tables(false);
    }

    /// Releases cached layouts, dormant scene slots, spare node/paint/memo capacity and companion
    /// thread-local caches not needed to redraw the current view. Called once when a window or
    /// overlay rests (`window::rest`). Callers resting an unseen/hidden surface call
    /// [`Self::drop_images`] first so retained `Pixels` references and CPU image atlas pages go too.
    pub(crate) fn rest(&mut self) {
        self.prune_path_ids();
        self.tree.rest(true, !self.commit.memo.is_empty());
        self.commit.rest();
        if !self.text.glyph_cache.is_empty() {
            let seen = self.paint.seen();
            self.text.touch_glyph_cache_layouts(
                self.tree
                    .nodes
                    .iter()
                    .enumerate()
                    .filter(|&(i, _)| seen.get(i).copied().unwrap_or(false))
                    .filter_map(|(_, n)| n.text_layout()),
            );
        }
        self.text.rest();
        self.images.rest();
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(rewind) = self.motion.rewind() {
            rewind.rest();
        }
        self.motion.rest(&self.tree.node_index);
        self.shrink_frame_tables(true);
        self.host.companion.rest(self.commit.commits);
        if self.host.companion.mark_at_rest() {
            run_thread_rest_hooks();
        }
    }

    /// Stable per-runtime window identifier used to key [`crate::render::WindowResidency`].
    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    pub(crate) fn residency_window_id(&self) -> u64 {
        self.host.companion.runtime_id()
    }

    /// Stores the latest GPU residency snapshot published by this window's renderer (or `None`
    /// after GPU teardown/loss).
    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    pub(crate) fn set_gpu_residency(&self, snapshot: Option<crate::render::WindowResidency>) {
        self.host.companion.set_gpu_residency(snapshot);
    }

    /// Zero-allocation CPU/GPU residency snapshot combining the latest published GPU residency
    /// (if a GPU renderer is attached) with fresh CPU glyph-atlas and outline counters.
    pub(crate) fn residency_snapshot(&self) -> crate::render::WindowResidency {
        let mut snap = crate::render::residency::runtime_cpu_residency(
            &self.text.atlas,
            self.host.companion.gpu_residency(),
        );
        if snap.window_id == 0 {
            snap.window_id = self.host.companion.runtime_id();
        }
        snap
    }

    /// Latest per-kind GPU texture and buffer byte breakdown published by this window's renderer,
    /// or `None` when no GPU renderer snapshot has been published yet.
    #[inline]
    pub(crate) fn gpu_resource_usage(&self) -> Option<crate::render::GpuResourceUsage> {
        self.host.companion.gpu_resources()
    }

    /// Stores the latest per-kind GPU resource snapshot published by this window's renderer (or
    /// `None` after GPU teardown/loss).
    #[cfg(any(test, not(target_arch = "wasm32")))]
    #[inline]
    pub(crate) fn set_gpu_resource_usage(&self, usage: Option<crate::render::GpuResourceUsage>) {
        self.host.companion.set_gpu_resources(usage);
    }

    /// Marks whether a live window host fulfills queued [`Tx::read_gpu_resources`] requests directly
    /// against its GPU renderer.
    #[cfg(any(test, not(target_arch = "wasm32")))]
    #[inline]
    pub(crate) fn set_gpu_resources_hosted(&self, hosted: bool) {
        self.host.companion.set_gpu_resources_hosted(hosted);
    }

    /// Returns `true` and clears the flag when a handler requested [`Tx::release_damage_copy`].
    #[cfg(any(test, not(target_arch = "wasm32")))]
    #[inline]
    pub(crate) fn take_release_damage_copy(&self) -> bool {
        self.host.companion.take_release_damage_copy()
    }

    /// Whether any [`Tx::read_gpu_resources`] callback is queued for host fulfillment.
    #[cfg(any(test, not(target_arch = "wasm32")))]
    #[inline]
    pub(crate) fn has_pending_gpu_resource_reads(&self) -> bool {
        self.host.companion.has_pending_gpu_resource_reads()
    }

    /// On headless/non-hosted runtimes, fulfills queued [`Tx::read_gpu_resources`] callbacks in
    /// the current dispatch turn with the runtime's cached snapshot (or `None`).
    pub(in crate::runtime) fn run_headless_gpu_resource_reads(
        &mut self,
        app: &mut dyn AppDriver,
        tx: &mut Tx,
        ran_shared: &mut bool,
    ) {
        if self.host.companion.gpu_resources_hosted() {
            return;
        }
        let reads = tx.take_cold(|cold| &mut cold.gpu_resource_reads);
        if reads.is_empty() {
            return;
        }
        let usage = self.gpu_resource_usage();
        for read in reads {
            let outer_live = std::mem::replace(&mut tx.live_only, false);
            let outer_local = std::mem::replace(&mut tx.local_only, false);
            let ok = self.run_guarded_handler(app, tx, |this, app, out| {
                if let Some(f) = read.take() {
                    f(app.states(), usage, out);
                    this.commit.dirty = true;
                }
            });
            let stayed_local = tx.stays_local();
            tx.live_only = outer_live;
            tx.local_only = outer_local;
            if !ok {
                *ran_shared = true;
                break;
            }
            if !stayed_local {
                *ran_shared = true;
            }
        }
        let again = tx.take_cold(|cold| &mut cold.gpu_resource_reads);
        if !again.is_empty() {
            self.frame.pending.cold_mut().gpu_resource_reads.extend(again);
        }
    }

    /// Delivers queued [`Tx::read_gpu_resources`] callbacks on a live host with a freshly sampled
    /// `usage` snapshot. Returns `true` when at least one callback ran.
    #[cfg(any(test, not(target_arch = "wasm32")))]
    pub(crate) fn deliver_gpu_resource_reads(
        &mut self,
        app: &mut dyn AppDriver,
        usage: Option<crate::render::GpuResourceUsage>,
    ) -> bool {
        let reads = self.host.companion.take_gpu_resource_reads();
        if reads.is_empty() {
            return false;
        }
        let mut any = false;
        for read in reads {
            let Some(f) = read.take() else { continue };
            let (mut one, stall) = self.begin_update(app);
            if self.panic_recovery_enabled() {
                match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    f(app.states(), usage, &mut one);
                })) {
                    Ok(()) => {
                        self.finish_update(app, stall, one, true, false);
                    }
                    Err(payload) => {
                        drop(one);
                        stall.end_named("a `read_gpu_resources` callback");
                        self.handle_caught_panic(app, crate::PanicPhase::Update, payload);
                    }
                }
            } else {
                f(app.states(), usage, &mut one);
                self.finish_update(app, stall, one, true, false);
            }
            any = true;
        }
        any
    }
}

#[cfg(test)]
#[path = "rest_tests.rs"]
mod tests;
