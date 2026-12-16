//! Per-runtime companion slot storage and thread-shared rest/soft-trim hooks.

use std::cell::RefCell;

use rune_core::fx::{FxHashMap, FxHashSet};

use super::super::commit_generation;

type SlotCallback = std::rc::Rc<dyn Fn(&dyn std::any::Any, u64)>;

struct CompanionSlot {
    value: std::rc::Rc<dyn std::any::Any>,
    rest: Option<SlotCallback>,
    trim: Option<SlotCallback>,
}

#[derive(Default)]
struct CompanionInner {
    slots: FxHashMap<std::any::TypeId, CompanionSlot>,
    commit_gen: std::cell::Cell<u64>,
}

#[derive(Default)]
struct ThreadRuntimes {
    /// Live runtime IDs on this thread that have committed since their last `rest()`.
    active: FxHashSet<u64>,
    /// Most recent global `commit_generation()` recorded by each live committed runtime.
    last_commit: FxHashMap<u64, u64>,
}

thread_local! {
    /// Thread-shared font-independent rest callbacks; fired only once every live runtime rests.
    static REST_HOOKS: RefCell<Vec<fn()>> = const { RefCell::new(Vec::new()) };
    /// Thread-shared font-independent soft-trim callbacks; fired on active `trim_unused` and
    /// when a resting runtime leaves another sibling runtime active on this thread.
    static TRIM_HOOKS: RefCell<Vec<fn()>> = const { RefCell::new(Vec::new()) };
    /// Re-entrancy guard preventing nested `run_thread_trim_hooks` calls from re-invoking
    /// earlier hooks from index 0.
    static IN_TRIM_HOOKS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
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
    cold_trim: std::cell::Cell<bool>,
    commits_at_last_trim: std::cell::Cell<u64>,
    gpu_resource_reads: RefCell<Vec<crate::el::GpuResourcesRead>>,
    prewarm_shaders: RefCell<Vec<crate::ShaderSpec>>,
    callback_scratch: RefCell<Vec<(std::rc::Rc<dyn std::any::Any>, SlotCallback)>>,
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
            cold_trim: std::cell::Cell::new(false),
            commits_at_last_trim: std::cell::Cell::new(0),
            gpu_resource_reads: RefCell::new(Vec::new()),
            prewarm_shaders: RefCell::new(Vec::new()),
            callback_scratch: RefCell::new(Vec::new()),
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

    #[inline]
    pub(in crate::runtime) fn set_gpu_residency(&self, snapshot: Option<crate::render::WindowResidency>) {
        self.gpu_residency.set(snapshot);
    }

    #[inline]
    pub(in crate::runtime) fn gpu_resources(&self) -> Option<crate::render::GpuResourceUsage> {
        self.gpu_resources.get()
    }

    #[inline]
    pub(in crate::runtime) fn set_gpu_resources(&self, usage: Option<crate::render::GpuResourceUsage>) {
        self.gpu_resources.set(usage);
    }

    #[inline]
    pub(in crate::runtime) fn gpu_resources_hosted(&self) -> bool {
        self.gpu_resources_hosted.get()
    }

    #[inline]
    pub(in crate::runtime) fn set_gpu_resources_hosted(&self, hosted: bool) {
        self.gpu_resources_hosted.set(hosted);
    }

    #[inline]
    pub(in crate::runtime) fn request_release_damage_copy(&self) {
        self.release_damage_copy.set(true);
    }

    #[inline]
    pub(in crate::runtime) fn take_release_damage_copy(&self) -> bool {
        self.release_damage_copy.replace(false)
    }

    #[inline]
    pub(in crate::runtime) fn request_cold_trim(&self) {
        self.cold_trim.set(true);
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    pub(in crate::runtime) fn take_cold_trim(&self) -> bool {
        self.cold_trim.replace(false)
    }

    pub(in crate::runtime) fn push_gpu_resource_reads(&self, reads: Vec<crate::el::GpuResourcesRead>) {
        self.gpu_resource_reads.borrow_mut().extend(reads);
    }

    #[inline]
    pub(in crate::runtime) fn has_pending_gpu_resource_reads(&self) -> bool {
        !self.gpu_resource_reads.borrow().is_empty()
    }

    #[inline]
    pub(in crate::runtime) fn take_gpu_resource_reads(&self) -> Vec<crate::el::GpuResourcesRead> {
        std::mem::take(&mut *self.gpu_resource_reads.borrow_mut())
    }

    pub(in crate::runtime) fn push_prewarm_shaders(&self, specs: Vec<crate::ShaderSpec>) {
        let mut dst = self.prewarm_shaders.borrow_mut();
        let _ = rune_render::element_shader::merge_prewarm_specs(&mut dst, specs);
    }

    #[inline]
    pub(in crate::runtime) fn take_prewarm_shaders(&self) -> Vec<crate::ShaderSpec> {
        std::mem::take(&mut *self.prewarm_shaders.borrow_mut())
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

    fn run_callbacks(
        &self,
        runtime_commit_gen: u64,
        pick: fn(&CompanionSlot) -> Option<&SlotCallback>,
    ) {
        let mut callbacks = std::mem::take(&mut *self.callback_scratch.borrow_mut());
        callbacks.clear();
        {
            let inner = self.inner.borrow();
            inner.commit_gen.set(runtime_commit_gen);
            for s in inner.slots.values() {
                if let Some(cb) = pick(s) {
                    callbacks.push((std::rc::Rc::clone(&s.value), std::rc::Rc::clone(cb)));
                }
            }
        }
        for (value, cb) in callbacks.drain(..) {
            cb(value.as_ref(), runtime_commit_gen);
        }
        let mut scratch = self.callback_scratch.borrow_mut();
        if callbacks.capacity() > scratch.capacity() {
            *scratch = callbacks;
        }
    }

    /// Records `commits` at a periodic `trim_unused()` pass and returns `true` when zero commits
    /// occurred since the previous trim/rest pass (allowing `TreeState::spare_nodes` to be freed
    /// during sustained animation/loop frames).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    pub(in crate::runtime) fn record_trim_commits(&self, commits: u64) -> bool {
        self.commits_at_last_trim.replace(commits) == commits
    }

    /// Syncs the last-trimmed commit watermark on full `rest()` / `release_hidden()`.
    #[inline]
    pub(in crate::runtime) fn note_rest_commits(&self, commits: u64) {
        self.commits_at_last_trim.set(commits);
    }

    pub(in crate::runtime) fn rest(&mut self, runtime_commit_gen: u64) {
        self.run_callbacks(runtime_commit_gen, |s| s.rest.as_ref());
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(in crate::runtime) fn trim_unused(&mut self, runtime_commit_gen: u64) {
        self.run_callbacks(runtime_commit_gen, |s| s.trim.as_ref());
    }

    /// Removes this runtime's ID from thread-shared active/commit tracking so a throwaway scratch
    /// runtime never keeps sibling live runtimes from observing `mark_at_rest() == true`.
    pub(in crate::runtime) fn detach_from_thread_runtimes(&self) {
        THREAD_RUNTIMES
            .try_with(|tr| {
                if let Ok(mut tr) = tr.try_borrow_mut() {
                    tr.active.remove(&self.runtime_id);
                    tr.last_commit.remove(&self.runtime_id);
                }
            })
            .ok();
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
        self.detach_from_thread_runtimes();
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

fn wrap_slot_callback<T: 'static>(cb: Option<fn(&mut T, u64)>) -> Option<SlotCallback> {
    cb.map(|f| {
        std::rc::Rc::new(move |any: &dyn std::any::Any, commit_gen: u64| {
            if let Some(cell) = any.downcast_ref::<RefCell<T>>()
                && let Ok(mut guard) = cell.try_borrow_mut()
            {
                f(&mut guard, commit_gen);
            }
        }) as SlotCallback
    })
}

/// Returns the active runtime's per-runtime slot of type `T`, creating it with `init` on first
/// access and registering an optional per-runtime `rest(slot, runtime_commit_gen)` callback.
///
/// Each live `Runtime` owns an isolated companion store keyed by [`std::any::TypeId`]. Dropping
/// the `Runtime` releases the runtime's own `Rc` handle to every slot; any caller retaining a
/// cloned `Rc` keeps that slot's value alive until all handles drop. Outside an active `Runtime`
/// view build, this falls back to a detached thread-local store so standalone builders and unit
/// tests never touch any live `Runtime`.
///
/// Equivalent to `runtime_slot_with_trim(init, rest, None)`. See [`runtime_slot_with_trim`] for
/// one-time callback binding and re-entrancy details.
pub fn runtime_slot<T: 'static>(
    init: impl FnOnce() -> T,
    rest: Option<fn(&mut T, u64)>,
) -> std::rc::Rc<RefCell<T>> {
    runtime_slot_with_trim(init, rest, None)
}

/// Returns the active runtime's per-runtime slot of type `T`, creating it with `init` on first
/// access and registering optional per-runtime `rest(slot, runtime_commit_gen)` and periodic
/// active `trim(slot, runtime_commit_gen)` callbacks.
///
/// # Per-runtime isolation and detached fallback
///
/// Each live `Runtime` owns its own isolated companion store keyed by [`std::any::TypeId`], so
/// sibling runtimes on the same thread never collide. Dropping a `Runtime` releases the runtime's
/// own `Rc` handle to each slot, whereas any caller retaining a cloned `Rc` keeps the slot value
/// alive until all handles drop. Outside an active `Runtime` view build, lookups fall back to a
/// detached thread-local store so standalone builders and unit tests never observe or mutate any
/// live `Runtime`'s slots (and live `Runtime` trim/rest passes never invoke detached slot
/// callbacks).
///
/// # One-time callback binding
///
/// The `rest` and `trim` callbacks are bound once per [`std::any::TypeId`] when the slot is first
/// created in a store; subsequent lookups return the existing slot without replacing its
/// callbacks. Access each slot type `T` through a single canonical helper so the same callbacks
/// are always bound.
///
/// # Re-entrancy
///
/// During `rest` and `trim` passes, the runtime acquires the slot via [`RefCell::try_borrow_mut`].
/// If the returned `RefCell<T>` is already borrowed, that callback invocation is skipped rather
/// than panicking. Callbacks should likewise guard any additional thread-local `RefCell` accesses
/// with `try_borrow_mut()` to avoid overlapping-borrow panics.
pub fn runtime_slot_with_trim<T: 'static>(
    init: impl FnOnce() -> T,
    rest: Option<fn(&mut T, u64)>,
    trim: Option<fn(&mut T, u64)>,
) -> std::rc::Rc<RefCell<T>> {
    let store = current_companion();
    let tid = std::any::TypeId::of::<T>();
    let existing = store.borrow().slots.get(&tid).map(|s| std::rc::Rc::clone(&s.value));
    if let Some(existing) = existing
        && let Ok(typed) = existing.downcast::<RefCell<T>>()
    {
        return typed;
    }
    let created = std::rc::Rc::new(RefCell::new(init()));
    let rest_cb = wrap_slot_callback(rest);
    let trim_cb = wrap_slot_callback(trim);
    let mut guard = store.borrow_mut();
    let entry = guard.slots.entry(tid).or_insert_with(|| CompanionSlot {
        value: std::rc::Rc::clone(&created) as std::rc::Rc<dyn std::any::Any>,
        rest: rest_cb,
        trim: trim_cb,
    });
    std::rc::Rc::clone(&entry.value)
        .downcast::<RefCell<T>>()
        .unwrap_or(created)
}

/// Returns the active building runtime's own 1-based commit generation, or
/// [`commit_generation`] when called outside an active `Runtime` view build.
///
/// Pair this with per-runtime slots from [`runtime_slot`] or [`runtime_slot_with_trim`] so each
/// runtime tracks cache recency independently of sibling runtimes on the same thread.
pub fn runtime_commit_generation() -> u64 {
    ACTIVE_COMPANION
        .try_with(|cell| cell.borrow().as_ref().map(|s| s.borrow().commit_gen.get()))
        .ok()
        .flatten()
        .unwrap_or_else(commit_generation)
}

/// Whether global `commit` matches the most recent commit of any live `Runtime` on this thread
/// (falling back to `commit == commit_generation()` when no committed runtime is live).
///
/// Always returns `false` for `commit == 0`—even when [`runtime_commit_generation`] (and
/// [`commit_generation`]) is `0`—so uncommitted sentinel stamps are never treated as live.
///
/// Thread-shared caches registered with [`register_thread_trim_hook`] can use this predicate to
/// retain entries still needed by active sibling runtimes while evicting stale entries.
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

/// Registers a thread-local cache rest callback for companion crates and applications.
///
/// Registrations are deduplicated by function pointer. Unlike per-runtime `rest` callbacks bound
/// via [`runtime_slot`] or [`runtime_slot_with_trim`], thread rest hooks only fire once every
/// live `Runtime` on this thread is at rest—so resting one window never evicts thread-shared
/// caches still serving an active sibling window.
///
/// # Re-entrancy
///
/// Hooks run on the UI thread alongside other companion rest callbacks. Guard any thread-local
/// `RefCell` accesses inside `hook` with [`RefCell::try_borrow_mut`] so overlapping or re-entrant
/// borrows skip cleanly instead of panicking.
pub fn register_thread_rest_hook(hook: fn()) {
    REST_HOOKS
        .try_with(|hooks| {
            if let Ok(mut list) = hooks.try_borrow_mut()
                && !list.iter().any(|&f| std::ptr::fn_addr_eq(f, hook))
            {
                list.push(hook);
            }
        })
        .ok();
}

pub(super) fn run_thread_rest_hooks() {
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

/// Registers a thread-local cache soft-trim callback for companion crates and applications.
///
/// Registrations are deduplicated by function pointer. Thread trim hooks run on periodic active
/// `trim_unused` passes and when a `Runtime` rests while a sibling `Runtime` on this thread
/// remains active (when every live runtime rests, [`register_thread_rest_hook`] callbacks run
/// instead).
///
/// # Sibling isolation and re-entrancy
///
/// Callbacks must preserve live entries belonging to active sibling runtimes (for example via
/// [`is_live_commit`]) rather than draining thread-shared caches wholesale. Guard any
/// thread-local `RefCell` accesses inside `hook` with [`RefCell::try_borrow_mut`] so overlapping
/// borrows never panic. Nested trim-hook passes on the same thread are guarded so each registered
/// hook runs at most once per pass.
pub fn register_thread_trim_hook(hook: fn()) {
    TRIM_HOOKS
        .try_with(|hooks| {
            if let Ok(mut list) = hooks.try_borrow_mut()
                && !list.iter().any(|&f| std::ptr::fn_addr_eq(f, hook))
            {
                list.push(hook);
            }
        })
        .ok();
}

pub(super) fn run_thread_trim_hooks() {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            IN_TRIM_HOOKS.try_with(|flag| flag.set(false)).ok();
        }
    }
    let entered = IN_TRIM_HOOKS
        .try_with(|flag| {
            if flag.get() {
                false
            } else {
                flag.set(true);
                true
            }
        })
        .unwrap_or(false);
    if !entered {
        return;
    }
    let _reset = Reset;
    let mut i = 0;
    loop {
        let hook = TRIM_HOOKS
            .try_with(|hooks| hooks.try_borrow().ok().and_then(|list| list.get(i).copied()))
            .ok()
            .flatten();
        let Some(f) = hook else { break };
        f();
        i += 1;
    }
}

#[cfg(test)]
#[path = "companion_tests.rs"]
mod tests;
