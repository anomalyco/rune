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
//!   `Cx::window_layout_with`, their subtree-scoped `*_in` forms, `Cx::anchor_placement`, `Cx::caret`, `Cx::selection_rects` and `Cx::field_selection_rects` called inside the closure are recorded with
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
pub(crate) mod deferred;
pub(crate) mod provided;
#[cfg(test)]
mod deferred_tests;
#[cfg(test)]
mod regression_tests;
#[cfg(test)]
mod derived_tests;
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

pub(crate) use built::{Built, RetainedSiblingPlan};
#[cfg(test)]
pub(crate) use built::Shared;
pub(crate) use built::el_flatten_reusable;
pub(crate) use built::el_has_pixels;
pub(crate) use built::has_focused_input;
pub(crate) use reads::Reads;
pub(crate) use reads::Replayed;
pub(crate) use reads::read_anchor_placement;
pub(crate) use reads::read_caret;
pub(crate) use reads::read_field_selection;
pub(crate) use reads::read_layout;
pub(crate) use reads::read_layout_with;
pub(crate) use reads::{read_edr_headroom, read_popup_open};

#[cfg(test)]
/// Whether the innermost active memo scope is running a debug stale-`region` verification pass.
pub(crate) fn is_verifying() -> bool {
    SCOPES.with_borrow(|scopes| scopes.last().is_some_and(|s| s.verifying))
}
pub(crate) use reads::read_selection;
pub(crate) use reads::read_keyboard_resizes_viewport;
pub(crate) use reads::read_unoccluded_viewport_size;
pub(crate) use reads::read_visible_viewport;
pub(crate) use reads::read_window_size;
pub(crate) use reads::recording;
pub(crate) use reads::recording_with;
use reads::{DepScratch, Read, Seen, dedup_deps, dedup_states, note_reads};

#[cfg(debug_assertions)]
pub(crate) use region::{Verification, print_el};

pub use reads::anchor_placement;
pub use reads::layout;
pub use reads::layout_in;
pub use reads::layout_in_with;
pub use reads::layout_size;
pub use reads::layout_size_in;
pub use reads::layout_with;
pub use reads::window_layout;
pub use reads::window_layout_in;
pub use reads::window_layout_in_with;
pub use reads::window_layout_with;
pub use region::region;
pub use region::region_warnings;
pub use region::region_with;
pub use retained::RegionSubscription;
pub use retained::RegionToken;
pub use retained::RetainedFallbackReason;
pub use retained::RetainedKey;
pub use retained::RetainedRegion;
pub use retained::RetainedStats;
pub use snapshot::snapshot;
pub use verify::MemoVerifyMode;
pub use verify::clear_stale_memo_reuses;
pub use verify::clear_verify_mode;
pub use verify::set_verify_mode;
pub use verify::stale_memo_reuses;
pub use verify::verify_mode;

struct Entry {
    id: Rc<str>,
    version: u64,
    /// Exact chain of active `Provided::id`s when built (no strong refs to values).
    provided: Option<Rc<provided::IdNode>>,
    built: Rc<Built>,
    key: Option<String>,
    /// The `Cx` and `Tracked` reads its build made, its nested memos' included.
    reads: Reads,
    /// Memos built inside this one's closure, kept while this one is reused.
    nested: Vec<Rc<str>>,
    /// The view build that last used it.
    pass: u64,
    /// `0` while live; otherwise the `keep_epoch` when this entry first went unmounted.
    cold_since: u64,
    /// `0` when built in `view`, else [`virtual_row_tag`] of the `virtual_rows` row that built it.
    virtual_row: u64,
    /// `0` outside a [`RetainedRegion`], else the owning region's monotonic id.
    retained_region: u64,
}

/// One window's cached subtrees.
#[derive(Default)]
pub(crate) struct MemoCache {
    entries: HashMap<Rc<str>, Entry>,
    pub(crate) flattened: crate::runtime::HashMap<u64, crate::runtime::memo_reuse::FlattenedMemo>,
    pub(crate) flattened_lists: crate::runtime::HashMap<u64, crate::runtime::memo_reuse::FlattenedMemo>,
    pub(crate) flattened_siblings: crate::runtime::HashMap<crate::runtime::memo_reuse::SiblingSpanKey, crate::runtime::memo_reuse::FlattenedMemo>,
    pub(crate) pending_scratch: Vec<crate::runtime::memo_reuse::PendingFlat>,
    pub(crate) reused_scratch: Vec<crate::runtime::memo_reuse::ReusedSpan>,
    pub(crate) skip_scratch: Vec<crate::runtime::memo_reuse::CleanApplySpan>,
    pub(crate) split_scratch: Vec<bool>,
    pub(crate) remount_spine: Vec<bool>,
    pub(crate) remount_old_to_new: Vec<u32>,
    pub(crate) path_scratch: String,
    id_scratch: String,
    pure_counts: HashMap<(u64, u64, u64), u32>,
    nested_scratch: Vec<(Rc<str>, u64)>,
    live_ids_scratch: crate::runtime::HashSet<u64>,
    cold_evict_scratch: Vec<(u64, u64, Rc<str>)>,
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
}

impl MemoCache {
    pub(crate) fn clear(&mut self) {
        self.entries.clear();
        self.flattened.clear();
        self.flattened_lists.clear();
        self.flattened_siblings.clear();
        self.present_len = 0;
        self.last_since = 0;
        self.gauges.clear();
    }

    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub(crate) fn has_pixels(&self) -> bool {
        self.entries.values().any(|e| e.built.has_pixels)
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
        self.entries.len()
    }

    /// The pass the next view build will be.
    pub(crate) fn next_pass(&self) -> u64 {
        self.pass + 1
    }

    /// Drops the memos whose own id starts with `prefix`, wherever they nest, and those built
    /// inside them (live and cold entries alike).
    pub(crate) fn evict_prefix(&mut self, prefix: &str) {
        let before = self.entries.len();
        self.entries.retain(|id, _| !(id.starts_with(prefix) || id.match_indices('/').any(|(i, _)| id[i + 1..].starts_with(prefix))));
        if self.entries.len() < before {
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
    virtual_row: u64,
    retained_region: u64,
    /// The ids of the memos whose closures are running, innermost last.
    path: Vec<Rc<str>>,
    /// The memos each running closure has created so far.
    nested: Vec<Vec<Rc<str>>>,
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
    viewport_metrics: crate::runtime::ViewportMetrics,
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
    let scope = Scope {
        verifying: false,
        cache,
        base_env: env,
        env,
        provided: None,
        scale,
        virtual_row: 0,
        retained_region: 0,
        path: Vec::new(),
        nested: Vec::new(),
        reads: Vec::new(),
        seen: Seen { caret, layout, window_size, viewport_metrics },
        replayed: Replayed::default(),
    };
    SCOPES.with_borrow_mut(|s| s.push(scope));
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

#[inline]
pub(crate) fn take_retained_seen() -> bool {
    SCOPES.with_borrow_mut(|scopes| {
        scopes
            .last_mut()
            .is_some_and(|s| std::mem::take(&mut s.replayed.retained_seen))
    })
}

struct RetainedRegionGuard(Option<u64>);

impl Drop for RetainedRegionGuard {
    fn drop(&mut self) {
        if let Some(prev) = self.0 {
            SCOPES.with_borrow_mut(|scopes| {
                if let Some(s) = scopes.last_mut() {
                    s.retained_region = prev;
                }
            });
        }
    }
}

#[inline]
pub(crate) fn in_retained_region<R>(region_id: u64, f: impl FnOnce() -> R) -> R {
    let prev = SCOPES.with_borrow_mut(|scopes| {
        scopes
            .last_mut()
            .map(|s| std::mem::replace(&mut s.retained_region, region_id))
    });
    let _reset = RetainedRegionGuard(prev);
    f()
}

pub(crate) fn virtual_row_tag(list_path: &str, row_key: &str) -> u64 {
    hash_of(&(list_path, row_key)).max(1)
}

struct VirtualRowGuard(Option<u64>);

impl Drop for VirtualRowGuard {
    fn drop(&mut self) {
        if let Some(prev) = self.0 {
            SCOPES.with_borrow_mut(|scopes| {
                if let Some(s) = scopes.last_mut() {
                    s.virtual_row = prev;
                }
            });
        }
    }
}

fn enter_virtual_row(tag: u64) -> VirtualRowGuard {
    VirtualRowGuard(SCOPES.with_borrow_mut(|scopes| {
        scopes.last_mut().map(|s| std::mem::replace(&mut s.virtual_row, tag))
    }))
}

#[inline]
pub(crate) fn in_virtual_row<R>(tag: u64, f: impl FnOnce() -> R) -> R {
    let _reset = enter_virtual_row(tag);
    f()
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
    viewport_metrics: crate::runtime::ViewportMetrics,
    caret: Option<(String, [f32; 4])>,
    layout: LayoutRects,
) -> Guard {
    let next = cache.pass + 1;
    let mut nested = std::mem::take(&mut cache.nested_scratch);
    nested.clear();
    let live_since = cache.last_since;
    for e in cache.entries.values_mut() {
        if e.pass >= live_since && (e.virtual_row == 0 || kept_rows.contains(&e.virtual_row)) {
            e.pass = next;
            retention::revive_entry(&mut cache.gauges, e);
            nested.extend(e.nested.iter().map(|id| (id.clone(), e.virtual_row)));
        }
    }
    if !nested.is_empty() {
        keep_nested_rows(&mut cache, &mut nested, next);
    }
    cache.nested_scratch = nested;
    enter(cache, env, accent, reduced_motion, reduced_transparency, increased_contrast, languages_gen, srgb_blend, chrome, window_size, viewport_metrics, caret, layout)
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
    viewport_metrics: crate::runtime::ViewportMetrics,
    caret: Option<(String, [f32; 4])>,
    layout: LayoutRects,
) -> Guard {
    let next = cache.pass + 1;
    let mut nested = std::mem::take(&mut cache.nested_scratch);
    nested.clear();
    let live_since = cache.last_since;
    for e in cache.entries.values_mut() {
        if e.pass >= live_since
            && (e.retained_region == 0 || !dirty_regions.contains(&e.retained_region))
        {
            e.pass = next;
            retention::revive_entry(&mut cache.gauges, e);
            nested.extend(e.nested.iter().map(|id| (id.clone(), e.virtual_row)));
        }
    }
    if !nested.is_empty() {
        keep_nested_rows(&mut cache, &mut nested, next);
    }
    cache.nested_scratch = nested;
    enter(cache, env, accent, reduced_motion, reduced_transparency, increased_contrast, languages_gen, srgb_blend, chrome, window_size, viewport_metrics, caret, layout)
}

/// Ends the view build [`enter`] began; dropped without [`Guard::finish`] (a panicking view),
/// it discards the cache.
pub(crate) struct Guard(bool);

impl Guard {
    /// The cache back, and the `Cx` reads of the memos this build reused. Unused memos stay
    /// until [`MemoCache::keep_since`], since a commit may build its view more than once.
    pub(crate) fn finish(mut self) -> (MemoCache, Replayed) {
        self.0 = false;
        let Scope { cache, replayed, .. } = SCOPES.with_borrow_mut(|s| s.pop()).expect("memo scope");
        (cache, replayed)
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        if self.0 {
            SCOPES.with_borrow_mut(|s| s.pop());
        }
    }
}

/// Strips internal `\0`-prefixed `cached()` path segments so `ElementInfo::memo` only shows public `memo` / `region` paths.
fn public_memo_id(id: &Rc<str>) -> Rc<str> {
    if !id.contains('\0') {
        return id.clone();
    }
    let clean: Vec<&str> = id.split('/').filter(|seg| !seg.starts_with('\0')).collect();
    clean.join("/").into()
}

pub(crate) fn hash_of(v: &impl Hash) -> u64 {
    let mut h = rustc_hash::FxHasher::default();
    v.hash(&mut h);
    h.finish()
}

/// `el` keyed `key`; debug builds warn once per call site when it already had another key.
#[cfg_attr(debug_assertions, track_caller)]
fn keyed(el: El, key: String) -> El {
    #[cfg(debug_assertions)]
    if let Some(existing) = el.key.as_deref() {
        crate::tooling::perf_warn::memo_key_replaced(&key, existing, std::panic::Location::caller());
    }
    el.key(key)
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
pub fn memo(id: impl Into<String>, version: impl Hash, build: impl FnOnce() -> El) -> El {
    memo_with_hash(id, hash_of(&version), build)
}

/// [`memo`] with a version already hashed to a `u64`, for a caller that keeps its own
/// hashes (a plugin across a C ABI, where `impl Hash` can't cross). The window's environment
/// still joins it, as it does `memo`'s.
#[inline]
#[cfg_attr(debug_assertions, track_caller)]
pub fn memo_with_hash(id: impl Into<String>, version: u64, build: impl FnOnce() -> El) -> El {
    let mut build = Some(build);
    memo_inner(id.into(), version, false, &mut || build.take().expect("memo builds once")())
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn record_hit_on_entry(
    e: &mut Entry,
    gauges: &mut retention::MemoGauges,
    replayed: &mut Replayed,
    reads: &mut [Reads],
    nested_stack: &mut [Vec<Rc<str>>],
    nested_scratch: &mut Vec<(Rc<str>, u64)>,
    pass: u64,
    virtual_row: u64,
    retained_region: u64,
) -> (Rc<Built>, Option<String>) {
    e.pass = pass;
    retention::revive_entry(gauges, e);
    e.virtual_row = virtual_row;
    e.retained_region = retained_region;
    e.reads.replay_cx(replayed);
    if e.built.has_retained {
        replayed.retained_seen = true;
    }
    note_reads(reads, &e.reads.cx, &e.reads.states, &e.reads.deps, &e.reads.deferred);
    if let Some(parent) = nested_stack.last_mut() {
        parent.push(e.id.clone());
    }
    if !e.nested.is_empty() {
        nested_scratch.extend(e.nested.iter().map(|id| (id.clone(), virtual_row)));
    }
    (e.built.clone(), e.key.clone())
}

fn finish_hit(cache: &mut MemoCache, pass: u64) {
    cache.hits = cache.hits.wrapping_add(1);
    if !cache.nested_scratch.is_empty() {
        let mut scratch = std::mem::take(&mut cache.nested_scratch);
        keep_nested_rows(cache, &mut scratch, pass);
        cache.nested_scratch = scratch;
    }
}

fn finish_entry_reuse(
    s: &mut Scope,
    name: &str,
    built_id: u64,
    version: u64,
    pass: u64,
) -> Option<(Rc<Built>, Option<String>)> {
    let e = s.cache.entries.get_mut(name)?;
    if e.pass == pass
        || e.built.id != built_id
        || e.version != version
        || !provided::ids_eq(&e.provided, &s.provided)
        || !e.reads.holds_sync(Some(&s.seen))
    {
        return None;
    }
    let out = record_hit_on_entry(
        e,
        &mut s.cache.gauges,
        &mut s.replayed,
        &mut s.reads,
        &mut s.nested,
        &mut s.cache.nested_scratch,
        pass,
        s.virtual_row,
        s.retained_region,
    );
    finish_hit(&mut s.cache, pass);
    Some(out)
}

enum MemoStep {
    Reuse(Rc<Built>),
    Build { id: Rc<str>, version: u64, store: bool },
    Plain,
}

#[inline(never)]
fn prepare_memo_step(key: &str, raw_version: u64) -> MemoStep {
    enum RawStep {
        Reuse(Rc<Built>),
        ValidateDeps { id: Rc<str>, built_id: u64 },
        Build { id: Rc<str>, version: u64, store: bool },
        Plain,
    }
    let mut deps = DepScratch::Empty;
    let raw = SCOPES.with_borrow_mut(|scopes| {
        let Some(s) = scopes.last_mut().filter(|s| !s.verifying) else { return RawStep::Plain };
        let version = hash_of(&(raw_version, s.env));
        let name: &str = if let Some(p) = s.path.last() {
            s.cache.id_scratch.clear();
            s.cache.id_scratch.reserve(p.len() + 1 + key.len());
            s.cache.id_scratch.push_str(p);
            s.cache.id_scratch.push('/');
            s.cache.id_scratch.push_str(key);
            &s.cache.id_scratch
        } else if s.retained_region != 0 {
            // Isolate top-level memo ids inside each `RetainedRegion`; `public_memo_id` strips
            // the leading `\0r<id>` segment so inspector paths stay clean.
            use std::fmt::Write;
            s.cache.id_scratch.clear();
            write!(s.cache.id_scratch, "\0r{}/{key}", s.retained_region).ok();
            &s.cache.id_scratch
        } else {
            key
        };
        let pass = s.cache.pass;
        let mut store = true;
        let mut validate: Option<(Rc<str>, u64)> = None;
        let mut reused: Option<Rc<Built>> = None;
        if let Some(e) = s.cache.entries.get_mut(name) {
            if e.pass == pass {
                store = false;
            } else {
                let same_provided = provided::ids_eq(&e.provided, &s.provided);
                report_miss(key, e.version == version, same_provided, &e.reads, &s.seen);
                if e.version == version && same_provided && e.reads.holds_sync(Some(&s.seen)) {
                    match e.reads.check_deps_inline() {
                        crate::tracked::DepsCheck::Hold => {
                            // Single-lookup, zero-allocation fast path (also handles clean `Selector<T>` deps).
                            let (built, _) = record_hit_on_entry(
                                e,
                                &mut s.cache.gauges,
                                &mut s.replayed,
                                &mut s.reads,
                                &mut s.nested,
                                &mut s.cache.nested_scratch,
                                pass,
                                s.virtual_row,
                                s.retained_region,
                            );
                            reused = Some(built);
                        }
                        crate::tracked::DepsCheck::Missed(dep_id, rev) => {
                            report_miss_selector(key, dep_id, rev);
                        }
                        crate::tracked::DepsCheck::NeedsPull => {
                            e.reads.collect_deps(&mut deps);
                            validate = Some((e.id.clone(), e.built.id));
                        }
                    }
                }
            }
        }
        if let Some(built) = reused {
            finish_hit(&mut s.cache, pass);
            return RawStep::Reuse(built);
        }
        if let Some((id, built_id)) = validate {
            #[cfg(test)]
            {
                s.cache.dep_pull_validations += 1;
            }
            return RawStep::ValidateDeps { id, built_id };
        }
        let id: Rc<str> = name.into();
        if let Some(parent) = s.nested.last_mut() {
            parent.push(id.clone());
        }
        s.path.push(id.clone());
        s.nested.push(Vec::new());
        s.reads.push(Reads::default());
        RawStep::Build { id, version, store }
    });
    match raw {
        RawStep::Reuse(built) => MemoStep::Reuse(built),
        RawStep::Build { id, version, store } => MemoStep::Build { id, version, store },
        RawStep::Plain => MemoStep::Plain,
        RawStep::ValidateDeps { id, built_id } => {
            // Pull-validate `Selector` dependencies outside the `SCOPES` borrow so selector
            // computations can never collide with TLS memo state.
            let missed_dep = deps.find_missed();
            drop(deps);
            if let Some((dep_id, rev)) = missed_dep {
                report_miss_selector(key, dep_id, rev);
            }
            SCOPES.with_borrow_mut(|scopes| {
                let Some(s) = scopes.last_mut().filter(|s| !s.verifying) else { return MemoStep::Plain };
                let version = hash_of(&(raw_version, s.env));
                let pass = s.cache.pass;
                if missed_dep.is_none()
                    && let Some((built, _)) = finish_entry_reuse(s, &id, built_id, version, pass)
                {
                    return MemoStep::Reuse(built);
                }
                let store = s.cache.entries.get(&id).is_none_or(|e| e.pass != pass);
                if let Some(parent) = s.nested.last_mut() {
                    parent.push(id.clone());
                }
                s.path.push(id.clone());
                s.nested.push(Vec::new());
                s.reads.push(Reads::default());
                MemoStep::Build { id, version, store }
            })
        }
    }
}

/// A memo, or with `region` a [`region`]: a region's reads of [`Tracked`](crate::Tracked)
/// values join its reads. A memo's don't: its version says when it builds again, as it always
/// has, so a cell that moves every frame (a clock) it reads doesn't rebuild it.
#[cfg_attr(debug_assertions, track_caller)]
fn memo_inner(key: String, raw_version: u64, region: bool, build: &mut dyn FnMut() -> El) -> El {
    let (id, version, store) = match prepare_memo_step(&key, raw_version) {
        MemoStep::Reuse(built) => {
            #[cfg(debug_assertions)]
            if !region && let Some(strict) = verify::should_verify_hit() {
                let check_key = key.clone();
                let el = built.placeholder(Some(key));
                verify::verify_memo_hit(&el, &built, check_key, strict, build);
                return el;
            }
            return built.placeholder(Some(key));
        }
        MemoStep::Plain => return keyed(build(), key),
        MemoStep::Build { id, version, store } => (id, version, store),
    };
    #[cfg(debug_assertions)]
    if !store {
        crate::tooling::perf_warn::memo_id_reused(&id, std::panic::Location::caller());
    }
    // A region's `Tracked` and `Selector` reads join its reads; a memo's closure records none of
    // its own (a region inside it still does, and they reach it as any nested read does).
    let (el, states, deps) = if region {
        let scope = crate::tracked::ReadScope::new();
        let el = keyed(build(), key);
        let (states, deps) = scope.finish_generational_with_deps();
        (el, states, deps)
    } else {
        let _paused = crate::tracked::Paused::new();
        let el = keyed(build(), key);
        (el, Vec::new(), Vec::new())
    };
    SCOPES.with_borrow_mut(|scopes| {
        let Some(s) = scopes.last_mut() else { return el };
        s.path.pop();
        let nested = s.nested.pop().unwrap_or_default();
        let mut reads = s.reads.pop().unwrap_or_default();
        reads.states.extend(states);
        dedup_states(&mut reads.states);
        reads.deps.extend(deps);
        dedup_deps(&mut reads.deps);
        note_reads(&mut s.reads, &reads.cx, &reads.states, &reads.deps, &reads.deferred);
        s.cache.misses = s.cache.misses.wrapping_add(1);
        #[cfg(test)]
        {
            s.cache.builds += 1;
        }
        if !store {
            return el;
        }
        let (built, key) = Built::new(el, s.scale, region, Some((public_memo_id(&id), version)));
        if built.has_retained {
            s.replayed.retained_seen = true;
        }
        let el = built.placeholder(key.clone());
        let pass = s.cache.pass;
        let virtual_row = s.virtual_row;
        let retained_region = s.retained_region;
        let entry_id = id.clone();
        let provided = s.provided.clone();
        s.cache.insert_entry(id, Entry { id: entry_id, version, provided, built, key, reads, nested, pass, cold_since: 0, virtual_row, retained_region });
        el
    })
}

fn report_miss_selector(key: &str, selector_id: u64, rev: u64) {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *ON.get_or_init(|| crate::env::var_os("RUNE_REGION_MISS").is_some()) {
        eprintln!("rune-miss {key} selector {selector_id} r{rev}");
    }
}

/// With `RUNE_REGION_MISS` set, prints what made a memo or region build again: the first read
/// that no longer holds (`state <slot> v<version>` for a [`Tracked`](crate::Tracked) value,
/// `layout <key>`, `caret <key>`, `selection`), or `version` when its version changed. For
/// finding what keeps a region rebuilding.
fn report_miss(key: &str, same_version: bool, same_provided: bool, reads: &Reads, seen: &Seen) {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !*ON.get_or_init(|| std::env::var_os("RUNE_REGION_MISS").is_some()) { return; }
    if !same_provided { return eprintln!("rune-miss {key} provided"); }
    if !same_version { return eprintln!("rune-miss {key} version"); }
    if let Some(r) = reads.cx.iter().find(|r| !seen.holds(r)) {
        let why = match r {
            Read::Layout(k, _) | Read::LayoutWith(k, _, _) => format!("layout {k}"),
            Read::Caret(k, _) => format!("caret {k}"),
            Read::AnchorPlacement(k, _) => format!("anchor_placement {k}"),
            Read::Selection(_) => "selection".into(),
            Read::FieldSelection(k, _) => format!("field_selection {k}"),
            Read::WindowSize(_) => "window_size".into(),
            Read::VisibleViewport(_) => "visible_viewport".into(),
            Read::UnoccludedViewportSize(_) => "unoccluded_viewport_size".into(),
            Read::KeyboardResizesViewport(_) => "keyboard_resizes_viewport".into(),
            Read::PopupOpen(..) => "popup_menu_fallback_open".into(),
            Read::EdrHeadroom(..) => "edr_headroom".into(),
        };
        return eprintln!("rune-miss {key} {why}");
    }
    if let Some(&(state_key, v)) = reads.states.iter().find(|&&(k, v)| !crate::tracked::key_holds(k, v)) {
        eprintln!("rune-miss {key} state {} v{}", crate::tracked::key_slot(state_key), crate::tracked::key_version(v));
    }
}

static DIGEST_SEEDS: std::sync::LazyLock<(
    std::collections::hash_map::RandomState,
    std::collections::hash_map::RandomState,
)> = std::sync::LazyLock::new(|| {
    (std::collections::hash_map::RandomState::new(), std::collections::hash_map::RandomState::new())
});

/// Two independent 128-bit-keyed SipHash-1-3 lanes fed in a single traversal of the input.
///
/// Shared with `rune-kit`'s Markdown memoising so a subtree digest hashes each input once in
/// both crates.
#[doc(hidden)]
pub struct PairHasher {
    a: std::collections::hash_map::DefaultHasher,
    b: std::collections::hash_map::DefaultHasher,
}

impl PairHasher {
    #[inline]
    pub fn new() -> Self {
        use std::hash::BuildHasher;
        let (sa, sb) = &*DIGEST_SEEDS;
        Self { a: sa.build_hasher(), b: sb.build_hasher() }
    }
    #[inline] pub fn finish128(&self) -> (u64, u64) { (self.a.finish(), self.b.finish()) }
}

impl Default for PairHasher { #[inline] fn default() -> Self { Self::new() } }

impl Hasher for PairHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.a.finish()
    }
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        self.a.write(bytes);
        self.b.write(bytes);
    }
}

#[doc(hidden)]
pub fn digest(input: &(impl Hash + ?Sized)) -> (u64, u64) {
    let mut h = PairHasher::new();
    input.hash(&mut h);
    h.finish128()
}

/// Caches a pure-data subtree by a 128-bit [`digest`] and its occurrence ordinal in the
/// current view pass (or `virtual_rows` row), preserving `el.key` (`None` when unkeyed).
#[inline]
#[doc(hidden)]
pub fn cached(digest: (u64, u64), build: impl FnOnce() -> El) -> El {
    let mut build = Some(build);
    cached_inner(digest, &mut || build.take().expect("cached builds once")())
}

enum CachedStep {
    Reuse(Rc<Built>, Option<String>),
    Build { id: Rc<str>, version: u64 },
    Plain,
}

#[inline(never)]
fn prepare_cached_step(h1: u64, h2: u64) -> CachedStep {
    enum RawStep {
        Reuse(Rc<Built>, Option<String>),
        ValidateDeps { id: Rc<str>, built_id: u64 },
        Build { id: Rc<str>, version: u64 },
        Plain,
    }
    let mut deps = DepScratch::Empty;
    let raw = SCOPES.with_borrow_mut(|scopes| {
        let Some(s) = scopes.last_mut().filter(|s| !s.verifying) else { return RawStep::Plain };
        let occ = *s
            .cache
            .pure_counts
            .entry((s.virtual_row, h1, h2))
            .and_modify(|c| *c += 1)
            .or_insert(0);
        let version = hash_of(&(h1, h2, s.env));
        {
            use std::fmt::Write;
            s.cache.id_scratch.clear();
            if let Some(p) = s.path.last() {
                s.cache.id_scratch.push_str(p);
                s.cache.id_scratch.push('/');
            } else if s.retained_region != 0 {
                write!(s.cache.id_scratch, "\0r{}/", s.retained_region).ok();
            }
            write!(s.cache.id_scratch, "\0{}:{h1:016x}:{h2:016x}:{occ}", s.virtual_row).ok();
        }
        let pass = s.cache.pass;
        let mut validate: Option<(Rc<str>, u64)> = None;
        let mut reused: Option<(Rc<Built>, Option<String>)> = None;
        if let Some(e) = s.cache.entries.get_mut(s.cache.id_scratch.as_str())
            && e.pass != pass
            && e.version == version
            && provided::ids_eq(&e.provided, &s.provided)
            && e.reads.holds_sync(Some(&s.seen))
        {
            match e.reads.check_deps_inline() {
                crate::tracked::DepsCheck::Hold => {
                    reused = Some(record_hit_on_entry(
                        e,
                        &mut s.cache.gauges,
                        &mut s.replayed,
                        &mut s.reads,
                        &mut s.nested,
                        &mut s.cache.nested_scratch,
                        pass,
                        s.virtual_row,
                        s.retained_region,
                    ));
                }
                crate::tracked::DepsCheck::Missed(..) => {}
                crate::tracked::DepsCheck::NeedsPull => {
                    e.reads.collect_deps(&mut deps);
                    validate = Some((e.id.clone(), e.built.id));
                }
            }
        }
        if let Some((built, key)) = reused {
            finish_hit(&mut s.cache, pass);
            return RawStep::Reuse(built, key);
        }
        if let Some((id, built_id)) = validate {
            #[cfg(test)]
            {
                s.cache.dep_pull_validations += 1;
            }
            return RawStep::ValidateDeps { id, built_id };
        }
        let id: Rc<str> = s.cache.id_scratch.as_str().into();
        if let Some(parent) = s.nested.last_mut() {
            parent.push(id.clone());
        }
        s.path.push(id.clone());
        s.nested.push(Vec::new());
        s.reads.push(Reads::default());
        RawStep::Build { id, version }
    });
    match raw {
        RawStep::Reuse(built, key) => CachedStep::Reuse(built, key),
        RawStep::Build { id, version } => CachedStep::Build { id, version },
        RawStep::Plain => CachedStep::Plain,
        RawStep::ValidateDeps { id, built_id } => {
            let deps_ok = deps.find_missed().is_none();
            drop(deps);
            SCOPES.with_borrow_mut(|scopes| {
                let Some(s) = scopes.last_mut().filter(|s| !s.verifying) else { return CachedStep::Plain };
                let version = hash_of(&(h1, h2, s.env));
                let pass = s.cache.pass;
                if deps_ok && let Some((built, key)) = finish_entry_reuse(s, &id, built_id, version, pass) {
                    return CachedStep::Reuse(built, key);
                }
                if let Some(parent) = s.nested.last_mut() {
                    parent.push(id.clone());
                }
                s.path.push(id.clone());
                s.nested.push(Vec::new());
                s.reads.push(Reads::default());
                CachedStep::Build { id, version }
            })
        }
    }
}

fn cached_inner((h1, h2): (u64, u64), build: &mut dyn FnMut() -> El) -> El {
    let (id, version) = match prepare_cached_step(h1, h2) {
        CachedStep::Reuse(built, key) => return built.placeholder(key),
        CachedStep::Plain => return build(),
        CachedStep::Build { id, version } => (id, version),
    };
    let el = { let _paused = crate::tracked::Paused::new(); build() };
    SCOPES.with_borrow_mut(|scopes| {
        let Some(s) = scopes.last_mut() else { return el };
        s.path.pop();
        let nested = s.nested.pop().unwrap_or_default();
        let mut reads = s.reads.pop().unwrap_or_default();
        dedup_states(&mut reads.states);
        dedup_deps(&mut reads.deps);
        note_reads(&mut s.reads, &reads.cx, &reads.states, &reads.deps, &reads.deferred);
        s.cache.misses = s.cache.misses.wrapping_add(1);
        #[cfg(test)]
        {
            s.cache.builds += 1;
        }
        let (built, key) = Built::new(el, s.scale, false, None);
        if built.has_retained {
            s.replayed.retained_seen = true;
        }
        let el = built.placeholder(key.clone());
        let pass = s.cache.pass;
        let virtual_row = s.virtual_row;
        let retained_region = s.retained_region;
        let entry_id = id.clone();
        let provided = s.provided.clone();
        s.cache.insert_entry(id, Entry { id: entry_id, version, provided, built, key, reads, nested, pass, cold_since: 0, virtual_row, retained_region });
        el
    })
}

/// Marks the memos built inside a reused one as used, so they survive to its next build.
fn keep_nested_rows(cache: &mut MemoCache, ids: &mut Vec<(Rc<str>, u64)>, pass: u64) {
    while let Some((id, virtual_row)) = ids.pop() {
        if let Some(e) = cache.entries.get_mut(&id)
            && e.pass != pass
        {
            e.pass = pass;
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

/// Marks the memos `virtual_rows` rows tagged `tags` built as used this pass, with the memos
/// built inside them: a list kept whole builds none of its rows, and they stay for when it does.
pub(crate) fn keep_rows(tags: impl Iterator<Item = u64>) {
    SCOPES.with_borrow_mut(|scopes| {
        let Some(s) = scopes.last_mut() else { return };
        let tags: crate::runtime::HashSet<u64> = tags.collect();
        let pass = s.cache.pass;
        let mut nested = std::mem::take(&mut s.cache.nested_scratch);
        nested.clear();
        let live_since = s.cache.last_since;
        for e in s.cache.entries.values_mut().filter(|e| e.pass >= live_since && tags.contains(&e.virtual_row)) {
            e.pass = pass;
            retention::revive_entry(&mut s.cache.gauges, e);
            nested.extend(e.nested.iter().map(|id| (id.clone(), e.virtual_row)));
        }
        keep_nested_rows(&mut s.cache, &mut nested, pass);
        s.cache.nested_scratch = nested;
    });
}
