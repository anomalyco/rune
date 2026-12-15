//! [`memo`]: reuse a subtree whose inputs haven't changed instead of building it again.
//!
//! A view runs top to bottom every commit, so a transcript of 500 messages builds 500 messages
//! every frame its counter ticks. Wrapping each in `memo(id, version, || ...)` builds a message
//! once per version: later commits get the element the first build returned, without calling
//! the closure. Children reach the element tree only when the element mounts, so the rows a
//! `virtualize` list leaves offscreen cost a lookup each and nothing else.
//!
//! What a reused subtree keeps, and what invalidates it:
//!
//! - **Identity.** A reused subtree is the same elements under the same key paths, so node ids,
//!   hover and press, focus, scroll offsets and running springs carry on exactly as if it had
//!   been built again. The inspector, `--tree`, `Runtime::elements` and accessibility read the
//!   element tree after the subtree is in it, and see it like any other.
//! - **Handlers** in the subtree are the ones its build made. They see what they captured then,
//!   so anything a handler captures that can change must be part of `version`. Handlers that
//!   only send a message or an id never go stale. A row's position is one of those things: a
//!   handler in a list row should capture the row's id, never its index, which shifts when
//!   rows are inserted or removed above it while the memo keeps the old handler.
//! - **Live values and pixels** stay bound: a `Live`, `LiveText` or `Pixels` is a shared handle,
//!   so a reused subtree shows its newest value or image without a rebuild.
//! - **Environment.** The window's dark mode, scale, reduced-motion, reduced-transparency and
//!   increased-contrast preferences, system accent
//!   (`Cx::accent`, `Cx::focus_color`) and blend mode (`theme::blends_srgb`, which theme
//!   colours resolve by) are part of every version, so changing any of them builds
//!   again. So are active [`Provided`](crate::Provided) values (`Cx::provide`), including in
//!   deferred virtual list rows built under that scope. Other app state (a locale, a selection)
//!   must be part of `version`. For a text field that's the
//!   `TextEdit` itself, which hashes its text, selection, composition and focus.
//! - **`Cx` reads.** `Cx::window_size`, `Cx::layout`, `Cx::layout_with`, `Cx::layout_size`, `Cx::window_layout`,
//!   `Cx::window_layout_with`, their subtree-scoped `*_in` forms, `Cx::anchor_placement`, `Cx::caret`, `Cx::selection_rects`, `Cx::field_selection_rects` and `Cx::touch_selection_snapshot` called inside the closure are recorded with
//!   what they returned. A reuse counts them as read
//!   again, so the view still re-runs when they move, and builds again when one returns
//!   something else. They needn't be in `version`.
//! - **Hot reload** (`rune/hot`) drops every cached subtree, so new code always builds.
//! - **Virtual rows** that scroll out keep their cached subtree as long as the view still
//!   creates them (virtualized rows always are); scrolling back in mounts it again without a
//!   build. A memo the view stops creating is dropped once the commit that stopped creating it
//!   applies (a commit may build its view more than once). Rows `El::virtual_rows` builds count
//!   as part of the view build, so a memo in one is kept while its row stays in the mounted
//!   window and dropped once the row leaves it.
//!
//! The id names the subtree within the window, so it must be unique among the memos of one
//! view build (a message id, say). A memo inside another's closure is named within it, so
//! `memo("b0", ..)` inside each message's memo doesn't collide. A second memo with an id
//! already used in the same build just builds, uncached, and warns once per call site in debug
//! builds (`RUNE_PERF_WARN=0` silences it).
//!
//! Layout isn't stored: a reused subtree still lays out each commit it is mounted, but Taffy
//! keeps each unchanged node's measured size, so this is cheap while width and constraints hold.

use std::cell::RefCell;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use crate::El;
use crate::runtime::HashMap;
use crate::runtime::layout_read::LayoutRects;

mod built;
mod cached;
mod cold_age;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod cold_age_tests;
pub(crate) mod deferred;
pub(crate) mod provided;
#[cfg(test)]
mod deferred_tests;
#[cfg(test)]
mod regression_tests;
#[cfg(test)]
mod derived_tests;
mod key;
#[cfg(test)]
mod key_digest_tests;
mod reads;
mod region;
pub mod retained;
#[cfg(test)]
mod retained_regression_tests;
#[cfg(test)]
mod retained_tests;
mod retention;
#[cfg(test)]
mod retention_tests;
#[cfg(test)]
mod selector_fast_path_tests;
pub(crate) mod snapshot;
#[cfg(test)]
mod tests;
mod verify;
#[cfg(test)]
mod verify_tests;

#[cfg(test)]
pub(crate) use built::Shared;
pub(crate) use built::{Built, BuiltRc, RetainedSiblingPlan, el_flatten_reusable, el_has_pixels, has_focused_input};
pub(crate) use reads::{
    Reads, Replayed, RetainedRegionReads, in_retained_region_reads, read_anchor_placement, read_caret, read_clock_generation, read_edr_headroom,
    read_field_selection, read_keyboard_resizes_viewport, read_layout, read_layout_with,
    read_network_status, read_popup_open, read_selection, read_shader_status, read_shortcuts_inhibit_status, read_system_chrome,
    read_touch_selection, read_unoccluded_viewport_size, read_visible_viewport, read_wall_wake, read_window_focused, read_window_height,
    read_window_size, read_window_width,
    recording,
    recording_with,
};
use cached::{PrepStep, ScopeFrame, StepKey, finish_build, prepare_step};
use key::{DigestKey, EntryKey, MemoKeySlot};
use reads::Seen;
#[cfg(test)]
use reads::dedup_states;

pub(crate) use retention::note_dropped_virtual_row_active;

/// Shared `rune.runtime.memo.cold` gauge leased by cold memo entries and parked subtrees.
#[inline]
pub(crate) fn cold_gauge() -> &'static procwatch::Gauge {
    &retention::MEMO_COLD_GAUGE
}

#[cfg(test)]
/// Whether the innermost active memo scope is running a debug stale-`region` verification pass.
pub(crate) fn is_verifying() -> bool {
    SCOPES.with_borrow(|scopes| scopes.last().is_some_and(|s| s.verifying))
}

#[cfg(debug_assertions)]
pub(crate) use region::{Verification, print_el};

#[doc(hidden)]
pub use cached::{PairHasher, build_scope, build_scope_pass, cached, current_memo_site_id, digest};

/// Records a read of an external generation cell inside the active `memo` or `region` build so
/// advancing the cell invalidates cached subtrees that depended on it.
#[doc(hidden)]
#[inline]
pub fn track_generation(cell: &Rc<std::cell::Cell<u64>>) {
    reads::read_external_generation(cell, cell.get());
}
pub use key::IntoMemoKey;
pub use reads::{
    anchor_placement, layout, layout_in, layout_in_with, layout_size, layout_size_in, layout_with,
    window_height, window_layout, window_layout_in, window_layout_in_with, window_layout_with,
    window_size, window_width,
};
pub use region::{region, region_warnings, region_with};
pub use retained::{
    RegionSubscription, RegionToken, RetainedFallbackReason, RetainedKey, RetainedRegion,
    RetainedStats,
};
pub use snapshot::snapshot;
pub use verify::{
    MemoVerifyMode, clear_stale_memo_reuses, clear_verify_mode, set_verify_mode, stale_memo_reuses,
    verify_mode,
};

struct Entry {
    id: EntryKey,
    /// Nearest enclosing named memo/region full path for `EntryKey::Digest` entries (`None` for
    /// top-level `cached()` and for `EntryKey::Named`), so `evict_prefix` drops nested `cached()`
    /// entries without allocating any string.
    owner_path: Option<Rc<str>>,
    version: u64,
    /// Exact chain of active `Provided::id`s when built (no strong refs to values).
    provided: Option<Rc<provided::IdNode>>,
    built: BuiltRc,
    key: Option<Rc<str>>,
    /// The `Cx` and `Tracked` reads its build made, its nested memos' included.
    reads: Reads,
    /// Memos built inside this one's closure, kept while this one is reused.
    nested: Vec<EntryKey>,
    /// The view build that last used it.
    pass: u64,
    /// `0` while live; otherwise the `keep_epoch` when this entry first went unmounted.
    cold_since: u64,
    /// `NaN` while live; otherwise the clock seconds (`RuntimeCore::now_clock`) when this entry
    /// first went unmounted, for native age expiry on `TrimUnused` (see `cold_age`).
    cold_at_s: f64,
    /// `0` when built in `view`, else [`virtual_row_tag`] of the `virtual_rows` row that built it.
    virtual_row: u64,
    /// `0` outside a [`RetainedRegion`], else the owning region's monotonic id.
    retained_region: u64,
    /// Nesting depth when built, used to evict enclosing parents before nested children on ties.
    depth: u16,
    /// `true` once reused in a later commit or re-inserted from the recently-evicted ghost ring.
    promoted: bool,
    /// Low 32 bits of `keep_epoch` when built/promoted (ignores same-commit retry passes).
    commit: u32,
}

struct ColdEvictItem {
    cold_since: u64,
    pass: u64,
    depth: u16,
    sort_len: usize,
    id: EntryKey,
}

/// Runtime-owned record of the scrollport whose interior subtree passed
/// `validate_interior_subtree` on an accepted committing bounded remount.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CleanScrollport {
    pub(crate) scroll_id: rune_motion::NodeId,
    pub(crate) scroll_taffy: rune_taffy::prelude::SlotId,
    pub(crate) commit: u64,
    pub(crate) scroll_idx: usize,
    pub(crate) scroll_end: usize,
}

/// One window's cached subtrees.
#[derive(Default)]
pub(crate) struct MemoCache {
    entries: HashMap<Rc<str>, Entry>,
    digest_entries: HashMap<DigestKey, Entry>,
    pub(crate) flattened: crate::runtime::HashMap<u64, crate::runtime::memo_reuse::FlattenedMemo>,
    pub(crate) flattened_lists: crate::runtime::HashMap<u64, crate::runtime::memo_reuse::FlattenedMemo>,
    pub(crate) flattened_siblings: crate::runtime::HashMap<crate::runtime::memo_reuse::SiblingSpanKey, crate::runtime::memo_reuse::FlattenedMemo>,
    pub(crate) parked: crate::runtime::memo_reuse::ParkedSubtrees,
    pub(crate) park_staging: Vec<crate::runtime::memo_reuse::ParkedFlatSubtree>,
    pub(crate) park_staging_commit: Option<u64>,
    pub(crate) committed_text_epoch: u64,
    pub(crate) pending_scratch: Vec<crate::runtime::memo_reuse::PendingFlat>,
    pub(crate) reused_scratch: Vec<crate::runtime::memo_reuse::ReusedSpan>,
    pub(crate) skip_scratch: Vec<crate::runtime::memo_reuse::CleanApplySpan>,
    pub(crate) split_scratch: Vec<bool>,
    pub(crate) remount_spine: Vec<bool>,
    pub(crate) remount_old_to_new: Vec<u32>,
    pub(crate) remount_clean_scrollport: Option<CleanScrollport>,
    pub(crate) path_scratch: String,
    id_scratch: String,
    pure_counts: HashMap<(u64, u64, u64, u64), u32>,
    nested_scratch: Vec<(EntryKey, u64)>,
    live_ids_scratch: crate::runtime::HashSet<u64>,
    dropped_virtual_rows: crate::runtime::HashSet<u64>,
    cold_evict_scratch: Vec<ColdEvictItem>,
    ghost: retention::GhostRing,
    pub(crate) present_len: usize,
    pass: u64,
    last_since: u64,
    keep_epoch: u64,
    pub(crate) hits: u64,
    pub(crate) misses: u64,
    gauges: retention::MemoGauges,
    #[cfg(debug_assertions)]
    verify_mode: Option<verify::MemoVerifyMode>,
    #[cfg(debug_assertions)]
    verify_hits: u64,
    #[cfg(debug_assertions)]
    stale_reuses: Vec<String>,
    #[cfg(test)]
    pub(crate) builds: usize,
    #[cfg(test)]
    pub(crate) dep_pull_validations: usize,
    #[cfg(test)]
    pub(crate) last_reused_nodes: usize,
    #[cfg(test)]
    pub(crate) remount_last_interior_visited: usize,
}

impl MemoCache {
    pub(crate) fn clear(&mut self) {
        self.entries = HashMap::default();
        self.digest_entries = HashMap::default();
        self.flattened = crate::runtime::HashMap::default();
        self.flattened_lists = crate::runtime::HashMap::default();
        self.flattened_siblings = crate::runtime::HashMap::default();
        self.pure_counts = HashMap::default();
        self.parked.clear();
        self.park_staging = Vec::new();
        self.park_staging_commit = None;
        self.pending_scratch = Vec::new();
        self.reused_scratch = Vec::new();
        self.skip_scratch = Vec::new();
        self.split_scratch = Vec::new();
        self.remount_spine = Vec::new();
        self.remount_old_to_new = Vec::new();
        self.path_scratch = String::new();
        self.id_scratch = String::new();
        self.nested_scratch = Vec::new();
        self.live_ids_scratch = crate::runtime::HashSet::default();
        self.dropped_virtual_rows = crate::runtime::HashSet::default();
        self.cold_evict_scratch = Vec::new();
        self.ghost.clear();
        self.remount_clean_scrollport = None;
        self.present_len = 0;
        self.last_since = 0;
        self.gauges.clear();
        self.sync_tables_gauge();
    }

    /// Flushes all parked flattened subtrees and staged snapshots (called on rest/hide).
    #[inline]
    pub(crate) fn clear_parked(&mut self) {
        self.parked.clear();
        self.park_staging = Vec::new();
        self.park_staging_commit = None;
    }

    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.entries.is_empty() && self.digest_entries.is_empty()
    }

    pub(crate) fn has_pixels(&self) -> bool {
        self.entries.values().any(|e| e.built.has_pixels)
            || self.digest_entries.values().any(|e| e.built.has_pixels)
            || self.parked.has_pixels()
    }

    /// No memos, counting passes on from this cache's, for a build that must start from scratch.
    pub(crate) fn emptied(&self) -> MemoCache {
        MemoCache {
            pass: self.pass,
            keep_epoch: self.keep_epoch,
            hits: self.hits,
            misses: self.misses,
            #[cfg(debug_assertions)]
            verify_mode: self.verify_mode,
            #[cfg(debug_assertions)]
            verify_hits: self.verify_hits,
            ..MemoCache::default()
        }
    }

    #[inline]
    pub(crate) fn set_verify_mode(&mut self, mode: verify::MemoVerifyMode) {
        #[cfg(debug_assertions)]
        {
            self.verify_mode = Some(mode);
        }
        #[cfg(not(debug_assertions))]
        let _ = mode;
    }

    #[inline]
    pub(crate) fn stale_reuses(&self) -> &[String] {
        #[cfg(debug_assertions)]
        {
            &self.stale_reuses
        }
        #[cfg(not(debug_assertions))]
        {
            &[]
        }
    }

    #[inline]
    pub(crate) fn clear_stale_reuses(&mut self) {
        #[cfg(debug_assertions)]
        self.stale_reuses.clear();
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.entries.len() + self.digest_entries.len()
    }

    /// The pass the next view build will be.
    pub(crate) fn next_pass(&self) -> u64 {
        self.pass + 1
    }

    /// Drops the memos whose own id starts with `prefix`, wherever they nest, and those built
    /// inside them (live and cold entries alike).
    pub(crate) fn evict_prefix(&mut self, prefix: &str) {
        #[inline]
        fn id_matches_prefix(id: &str, prefix: &str) -> bool {
            id.starts_with(prefix)
                || id.match_indices('/').any(|(i, _)| id[i + 1..].starts_with(prefix))
        }
        #[inline]
        fn owner_matches_prefix(owner: &str, prefix: &str) -> bool {
            let prefix_dir = prefix.strip_suffix('/');
            let matches_tail = |tail: &str| {
                tail.starts_with(prefix) || prefix_dir.is_some_and(|dir| tail == dir)
            };
            matches_tail(owner)
                || owner.match_indices('/').any(|(i, _)| matches_tail(&owner[i + 1..]))
        }
        let before = self.entries.len() + self.digest_entries.len();
        self.entries.retain(|id, _| !id_matches_prefix(id, prefix));
        if !self.digest_entries.is_empty() {
            if prefix.is_empty() {
                self.digest_entries.clear();
            } else {
                self.digest_entries.retain(|_, e| {
                    !e.owner_path.as_deref().is_some_and(|id| owner_matches_prefix(id, prefix))
                });
            }
        }
        if self.entries.len() + self.digest_entries.len() < before {
            self.prune_flattened();
            self.flattened_lists.clear();
            self.sync_gauges();
        }
    }
}


struct Scope {
    /// Debug comparison can query the environment but never changes cache or dependency state.
    verifying: bool,
    cache: MemoCache,
    base_env: u64,
    env: u64,
    provided: Option<Rc<provided::IdNode>>,
    scale: f32,
    prev_virtual_row: cached::VirtualRowScope,
    retained_region: u64,
    /// The frames of the memos whose closures are running, innermost last.
    path: Vec<ScopeFrame>,
    /// The memos each running closure has created so far.
    nested: Vec<Vec<EntryKey>>,
    /// The `Cx` and `Tracked` reads each running closure has made so far.
    reads: Vec<Reads>,
    seen: Seen,
    replayed: Replayed,
}

thread_local! {
    static SCOPES: RefCell<Vec<Scope>> = const { RefCell::new(Vec::new()) };
}

/// Makes `cache` the one [`memo`] uses until [`Guard::finish`], for one view build.
/// `caret` and `layout` are what the view's `Cx` returns.
#[allow(clippy::too_many_arguments)]
pub(crate) fn enter(
    mut cache: MemoCache,
    env: crate::Env,
    accent: crate::SystemAccent,
    reduced_motion: bool,
    reduced_transparency: bool,
    increased_contrast: bool,
    languages_gen: u64,
    srgb_blend: bool,
    chrome: [u32; 6],
    window_size: (f32, f32),
    viewport_metrics: crate::runtime::ViewportMetrics, window_focused: bool,
    caret: Option<(String, [f32; 4])>,
    layout: LayoutRects,
) -> Guard {
    cache.pass += 1;
    cache.pure_counts.clear();
    let scale = env.scale;
    let env = env_hash(
        env,
        accent,
        reduced_motion,
        reduced_transparency,
        increased_contrast,
        languages_gen,
        srgb_blend,
        chrome,
        crate::platform::scroll_bars::scoped(),
    );
    let mut vrow_reset = cached::VirtualRowResetGuard::enter();
    let scope = Scope {
        verifying: false,
        cache,
        base_env: env,
        env,
        provided: None,
        scale,
        prev_virtual_row: vrow_reset.prev(),
        retained_region: 0,
        path: Vec::new(),
        nested: Vec::new(),
        reads: Vec::new(),
        seen: Seen { caret, layout, window_size, viewport_metrics, window_focused },
        replayed: Replayed::default(),
    };
    SCOPES.with_borrow_mut(|s| s.push(scope));
    vrow_reset.disarm();
    Guard(true)
}

/// Computes the exact environment hash mixed into every memo and checked before isolated
/// [`RetainedRegion`] splices.
#[allow(clippy::too_many_arguments)]
pub(crate) fn env_hash(
    env: crate::Env,
    accent: crate::SystemAccent,
    reduced_motion: bool,
    reduced_transparency: bool,
    increased_contrast: bool,
    languages_gen: u64,
    srgb_blend: bool,
    chrome: [u32; 6],
    scroll_bars: Option<crate::platform::scroll_bars::SystemScrollBars>,
) -> u64 {
    let accent = [
        accent.accent(env.system_dark),
        accent.focus(env.system_dark),
        accent.selection(env.system_dark),
    ]
    .map(|c| [c.r, c.g, c.b, c.a].map(f32::to_bits));
    // Theme colours resolve per blend mode (`theme::blends_srgb`), so a switch rebuilds memos.
    // So does a change to what the window's controls take (`Cx::chrome_insets`), to the icon
    // swap (`text::set_icon_swap_size`), and to overridden languages (`Runtime::set_languages`).
    let icons = crate::text::icon::swap_state();
    hash_of(&(
        env.system_dark,
        env.scale.to_bits(),
        reduced_motion,
        reduced_transparency,
        increased_contrast,
        languages_gen,
        accent,
        scroll_bars,
        srgb_blend,
        chrome,
        icons,
    ))
}

#[inline]
pub(crate) fn note_retained_seen() {
    SCOPES.with_borrow_mut(|scopes| {
        if let Some(s) = scopes.last_mut().filter(|s| !s.verifying) {
            s.replayed.retained_seen = true;
        }
    });
}

struct ScopeFieldGuard {
    prev: Option<u64>,
    slot: fn(&mut Scope) -> &mut u64,
}

impl Drop for ScopeFieldGuard {
    fn drop(&mut self) {
        if let Some(prev) = self.prev {
            SCOPES.with_borrow_mut(|scopes| {
                if let Some(s) = scopes.last_mut() {
                    *(self.slot)(s) = prev;
                }
            });
        }
    }
}

#[inline]
fn with_scope_field<R>(value: u64, slot: fn(&mut Scope) -> &mut u64, f: impl FnOnce() -> R) -> R {
    let prev = SCOPES.with_borrow_mut(|scopes| {
        scopes.last_mut().map(|s| std::mem::replace(slot(s), value))
    });
    let _reset = ScopeFieldGuard { prev, slot };
    f()
}

#[inline]
pub(crate) fn in_retained_region<R>(region_id: u64, f: impl FnOnce() -> R) -> R { with_scope_field(region_id, |s| &mut s.retained_region, f) }

pub(crate) fn virtual_row_tag(list_path: &str, row_key: &str) -> u64 { hash_of(&(list_path, row_key)).max(1) }

pub(crate) use cached::{in_virtual_row_lazy, virtual_list_seed};

#[inline]
pub(crate) fn in_virtual_row<R>(tag: u64, f: impl FnOnce() -> R) -> R { cached::in_virtual_row_eager(tag, f) }

fn revive_matching(cache: &mut MemoCache, pass: u64, keep: impl Fn(&Entry) -> bool) {
    let mut nested = std::mem::take(&mut cache.nested_scratch);
    nested.clear();
    let live_since = cache.last_since;
    for e in cache.entries.values_mut().chain(cache.digest_entries.values_mut()) {
        if e.pass >= live_since && keep(e) {
            e.pass = pass;
            retention::revive_entry(&mut cache.gauges, e);
            nested.extend(e.nested.iter().map(|id| (id.clone(), e.virtual_row)));
        }
    }
    if !nested.is_empty() {
        keep_nested_rows(cache, &mut nested, pass, cache.keep_epoch as u32, false);
    }
    cache.nested_scratch = nested;
}

/// [`enter`] for a commit that skips running `view` and builds only newly entering virtual rows,
/// keeping memos built in `view` (`virtual_row == 0`) or in rows `kept_rows` stays mounted on.
#[allow(clippy::too_many_arguments)]
pub(crate) fn enter_partial(
    mut cache: MemoCache,
    kept_rows: &crate::runtime::HashSet<u64>,
    env: crate::Env,
    accent: crate::SystemAccent,
    reduced_motion: bool,
    reduced_transparency: bool,
    increased_contrast: bool,
    languages_gen: u64,
    srgb_blend: bool,
    chrome: [u32; 6],
    window_size: (f32, f32),
    viewport_metrics: crate::runtime::ViewportMetrics, window_focused: bool,
    caret: Option<(String, [f32; 4])>,
    layout: LayoutRects,
) -> Guard {
    let next = cache.pass + 1;
    revive_matching(&mut cache, next, |e| e.virtual_row == 0 || kept_rows.contains(&e.virtual_row));
    enter(cache, env, accent, reduced_motion, reduced_transparency, increased_contrast, languages_gen, srgb_blend, chrome, window_size, viewport_metrics, window_focused, caret, layout)
}

/// [`enter`] for an isolated [`RetainedRegion`] splice that skips running root `view()` and
/// rebuilds only regions in `dirty_regions`, preserving every live memo outside those regions
/// (including live `virtual_rows` memos).
#[allow(clippy::too_many_arguments)]
pub(crate) fn enter_retained(
    mut cache: MemoCache,
    dirty_regions: &crate::runtime::HashSet<u64>,
    env: crate::Env,
    accent: crate::SystemAccent,
    reduced_motion: bool,
    reduced_transparency: bool,
    increased_contrast: bool,
    languages_gen: u64,
    srgb_blend: bool,
    chrome: [u32; 6],
    window_size: (f32, f32),
    viewport_metrics: crate::runtime::ViewportMetrics, window_focused: bool,
    caret: Option<(String, [f32; 4])>,
    layout: LayoutRects,
) -> Guard {
    let next = cache.pass + 1;
    revive_matching(&mut cache, next, |e| {
        e.retained_region == 0 || !dirty_regions.contains(&e.retained_region)
    });
    enter(cache, env, accent, reduced_motion, reduced_transparency, increased_contrast, languages_gen, srgb_blend, chrome, window_size, viewport_metrics, window_focused, caret, layout)
}

/// Ends the view build [`enter`] began; dropped without [`Guard::finish`] (a panicking view),
/// it discards the cache.
pub(crate) struct Guard(bool);

impl Guard {
    /// The cache back, and the `Cx` reads of the memos this build reused. Unused memos stay
    /// until [`MemoCache::keep_since`], since a commit may build its view more than once.
    #[track_caller]
    pub(crate) fn finish(mut self) -> (MemoCache, Replayed) {
        self.0 = false;
        let Scope { cache, replayed, prev_virtual_row, .. } = SCOPES.with_borrow_mut(|s| s.pop()).expect("memo scope");
        cached::restore_active_virtual_row(prev_virtual_row);
        (cache, replayed)
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        if self.0 && let Some(scope) = SCOPES.with_borrow_mut(|s| s.pop()) {
            cached::restore_active_virtual_row(scope.prev_virtual_row);
        }
    }
}

pub(crate) fn hash_of(v: &impl Hash) -> u64 {
    let mut h = rune_core::fx::FxHasher::default();
    v.hash(&mut h);
    h.finish()
}

/// `el` keyed `key`; debug builds warn once per call site when it already had another key.
#[cfg_attr(debug_assertions, track_caller)]
fn keyed(mut el: El, key: Rc<str>) -> El {
    #[cfg(debug_assertions)]
    if let Some(existing) = el.key.as_deref() {
        crate::tooling::perf_warn::memo_key_replaced(&key, existing, std::panic::Location::caller());
    }
    el.key.set_rc(key);
    el
}

fn bump_pass() {
    SCOPES.with_borrow_mut(|s| {
        if let Some(s) = s.last_mut().filter(|s| !s.verifying) {
            s.cache.pass += 1;
        }
    });
}

/// Runs `f` inside the view build in progress as if it were the next build, and the rest of the
/// build carries on as that one: memos used so far may be used once more, as the following frame
/// would use them. For tooling that measures what a rebuild costs a frame: a surface rebuilt
/// many times in one build to time it, its unchanged inner memos reused each time. Outside a
/// view build it just runs `f`.
#[inline]
pub fn as_next_build<R>(f: impl FnOnce() -> R) -> R {
    bump_pass();
    f()
}

/// The subtree `build` returns, keyed `id`, built again only when `version` (or the window's
/// environment) differs from the last build's. Otherwise `build` isn't called and the
/// previous subtree is reused, with the same node ids and state.
///
/// ```no_run
/// # use rune::{El, GrowthSpec, ScrollSpec, col, memo, text};
/// # struct Message { id: String, revision: u64, body: String }
/// # struct App { messages: Vec<Message>, theme: u64 }
/// # fn message_view(m: &Message) -> El { text(&m.body) }
/// # fn view(s: &App) -> El {
/// col().scroll(ScrollSpec { stick_bottom: true }).grow(1.0).child(
///     col().key("rows").growth(GrowthSpec::default()).virtual_rows(
///         s.messages.len(),
///         72.0,
///         |s: &App, i| s.messages[i].id.as_str().into(),
///         |s: &App, i| {
///             let m = &s.messages[i];
///             memo(format!("msg-{}", m.id), (m.revision, s.theme), || message_view(m))
///         },
///     ),
/// )
/// # }
/// ```
///
/// Anything the closure reads that can change belongs in `version`, apart from `Cx::window_size`,
/// `Cx::layout`, `Cx::layout_with`, `Cx::layout_size` and `Cx::caret`, which are tracked; see the
/// [module docs](mod@crate::memo) for handlers, live values and what else invalidates. Outside a view (a test calling a view function directly)
/// it just builds.
#[inline]
#[cfg_attr(debug_assertions, track_caller)]
pub fn memo(id: impl IntoMemoKey, version: impl Hash, build: impl FnOnce() -> El) -> El {
    memo_with_hash(id, hash_of(&version), build)
}

/// [`memo`] with a version already hashed to a `u64`, for a caller that keeps its own
/// hashes (a plugin across a C ABI, where `impl Hash` can't cross). The window's environment
/// still joins it, as it does `memo`'s.
#[inline]
#[cfg_attr(debug_assertions, track_caller)]
pub fn memo_with_hash(id: impl IntoMemoKey, version: u64, build: impl FnOnce() -> El) -> El {
    let mut key = Some(id);
    let mut build = Some(build);
    memo_inner(&mut key, version, false, &mut || build.take().expect("memo builds once")())
}

/// A memo, or with `region` a [`region`]: a region's reads of [`Tracked`](crate::Tracked)
/// values join its reads. A memo's don't: its version says when it builds again, as it always
/// has, so a cell that moves every frame (a clock) it reads doesn't rebuild it.
#[cfg_attr(debug_assertions, track_caller)]
fn memo_inner(key: &mut dyn MemoKeySlot, raw_version: u64, region: bool, build: &mut dyn FnMut() -> El) -> El {
    let (id, root_key, version, store) = match prepare_step(StepKey::Named { key, raw_version }) {
        PrepStep::Reuse(built, cached_key) => {
            #[cfg(debug_assertions)]
            if !region && let Some(strict) = verify::should_verify_hit() {
                let el = built.placeholder(cached_key);
                verify::verify_memo_hit(&el, &built, key.as_str(), strict, build);
                return el;
            }
            return built.placeholder(cached_key);
        }
        PrepStep::Plain => return keyed(build(), key.take_rc()),
        PrepStep::Build { id, root_key, version, store } => (id, root_key, version, store),
    };
    #[cfg(debug_assertions)]
    if !store && let EntryKey::Named(ref name) = id {
        crate::tooling::perf_warn::memo_id_reused(name, std::panic::Location::caller());
    }
    let key_rc = root_key.unwrap_or_else(|| key.take_rc());
    // A region's `Tracked` and `Selector` reads join its reads; a memo's closure records none of
    // its own (a region inside it still does, and they reach it as any nested read does).
    let (el, states, deps) = if region {
        let scope = crate::tracked::ReadScope::new();
        let el = keyed(build(), key_rc);
        let (states, deps) = scope.finish_generational_with_deps();
        (el, states, deps)
    } else {
        let _paused = crate::tracked::Paused::new();
        let el = keyed(build(), key_rc);
        (el, Vec::new(), Vec::new())
    };
    finish_build(el, id, version, store, region, true, states, deps)
}

/// Marks the memos built inside a reused one as used, so they survive to its next build.
fn keep_nested_rows(cache: &mut MemoCache, ids: &mut Vec<(EntryKey, u64)>, pass: u64, keep_epoch: u32, promote: bool) {
    while let Some((id, virtual_row)) = ids.pop() {
        let entry = match &id {
            EntryKey::Named(name) => cache.entries.get_mut(name),
            EntryKey::Digest(dk) => cache.digest_entries.get_mut(dk),
        };
        if let Some(e) = entry
            && e.pass != pass
        {
            e.pass = pass;
            if promote && e.commit != keep_epoch {
                e.promoted = true;
                e.commit = keep_epoch;
            }
            retention::revive_entry(&mut cache.gauges, e);
            e.virtual_row = virtual_row;
            ids.extend(e.nested.iter().map(|nested| (nested.clone(), virtual_row)));
        }
    }
}

/// Whether the memo built as `id` is in the last commit's nodes, so its subtree can be reused.
pub(crate) fn flattened(id: u64) -> bool {
    SCOPES.with_borrow(|scopes| scopes.last().is_some_and(|s| s.cache.flattened.contains_key(&id)))
}

pub(crate) fn flattened_list(id: u64) -> bool {
    SCOPES.with_borrow(|scopes| scopes.last().is_some_and(|s| s.cache.flattened_lists.contains_key(&id)))
}

pub(crate) fn parked_virtuals(key: crate::runtime::memo_reuse::ParkedKey) -> Option<std::sync::Arc<[crate::runtime::memo_reuse::ParkedVirtualMeta]>> {
    SCOPES.with_borrow(|scopes| scopes.last().and_then(|s| s.cache.parked.virtuals_for(key)))
}

pub(crate) fn reads_heap_bytes(r: &Reads) -> usize {
    use reads::Read;
    let mut b = r.cx.capacity().saturating_mul(std::mem::size_of::<Read>())
        .saturating_add(r.states.capacity().saturating_mul(std::mem::size_of::<(u64, u64)>()))
        .saturating_add(r.deps.capacity().saturating_mul(std::mem::size_of::<crate::tracked::RecordedDep>()))
        .saturating_add(r.deferred.capacity().saturating_mul(std::mem::size_of::<deferred::Deferred>()));
    for read in &r.cx {
        b = b.saturating_add(match read {
            Read::Caret(k, _) | Read::Layout(k, _) | Read::LayoutWith(k, _, _) | Read::AnchorPlacement(k, _) => k.capacity(),
            Read::FieldSelection(k, s) => k.capacity().saturating_add(s.len().saturating_mul(std::mem::size_of::<[f32; 4]>())),
            Read::Selection(s) => s.len().saturating_mul(std::mem::size_of::<[f32; 4]>()),
            _ => 0,
        });
    }
    b
}

/// Marks the memos `virtual_rows` rows tagged `tags` built as used this pass, with the memos
/// built inside them: a list kept whole builds none of its rows, and they stay for when it does.
pub(crate) fn keep_rows(tags: impl Iterator<Item = u64>) {
    SCOPES.with_borrow_mut(|scopes| {
        let Some(s) = scopes.last_mut() else { return };
        let tags: crate::runtime::HashSet<u64> = tags.collect();
        let pass = s.cache.pass;
        revive_matching(&mut s.cache, pass, |e| tags.contains(&e.virtual_row));
    });
}
