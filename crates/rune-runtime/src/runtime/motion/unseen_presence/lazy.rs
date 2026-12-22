//! Per-node lazy evaluation and shared single-node clip evaluation for [`UnseenScratch`].
//!
//! When both trees are strict, portal-free, above-free DFS preorder with no exiting tail
//! (`old_all_present`), [`UnseenState::Lazy`] defers all work until an unskipped, non-resting
//! node queries its visibility (whether or not `skip` is empty). Memoized 6-state generation
//! stamps avoid per-commit clearing and repeated subtree walks, and querying more than
//! `nodes.len() / 4` nodes promotes seamlessly to [`RuntimeCore::unseen_before_and_after`].

use super::*;
use crate::el::Flow;

pub(super) type InnerClip = ([f32; 4], [f64; 2], [f64; 2]);

#[derive(Default)]
pub(super) struct EvalFlags {
    pub(super) has_retained: bool,
    pub(super) has_presented_offset: bool,
    pub(super) has_sticky: bool,
    pub(super) has_virtuals: bool,
    pub(super) has_non_preorder: bool,
}

/// Generation-stamp offsets inside `[base_gen, base_gen + ST_STRIDE)`.
///
/// Every non-`ST_SEEN_ONLY` state carries valid `alpha[k]` and `inner[k]`. `ST_GEOM` and
/// `ST_GEOM_SEEN` guarantee `self_after[k] == false` (otherwise `ST_GEOM_AFTER_TRUE`).
const ST_GEOM: u32 = 0;
const ST_SEEN_ONLY: u32 = 1;
const ST_GEOM_SEEN: u32 = 2;
const ST_GEOM_AFTER_TRUE: u32 = 3;
const ST_GEOM_AFTER_FALSE: u32 = 4;
const ST_GEOM_UNSEEN: u32 = 5;
const ST_STRIDE: u32 = 6;

#[inline(always)]
fn stamp_state(stamp: u32, base: u32) -> u32 {
    stamp.wrapping_sub(base)
}

#[inline(always)]
fn has_geom(stamp: u32, base: u32) -> bool {
    let d = stamp_state(stamp, base);
    d < ST_STRIDE && d != ST_SEEN_ONLY
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn find_old(
    old: &types::TreeState, skip: &[memo_reuse::CleanApplySpan], idx: usize, id: NodeId,
    hint: Option<usize>, last: &mut paint_tracks::Finder, restore_next: Option<usize>,
) -> Option<usize> {
    if let Some(h) = hint && old.get_node(h).is_some_and(|n| n.id == id) { return Some(h); }
    if old.get_node(idx).is_some_and(|n| n.id == id) { return Some(idx); }
    if !skip.is_empty() {
        let pos = skip.partition_point(|sp| sp.new_start <= idx);
        if pos > 0 {
            let sp = &skip[pos - 1];
            if idx < sp.new_start + sp.len {
                let o = sp.old_start + (idx - sp.new_start);
                if old.get_node(o).is_some_and(|n| n.id == id) { return Some(o); }
            }
        }
    }
    // Reuse `apply`'s partial `Finder::map` when `skip` is non-empty so skipped spans are never indexed.
    let found = if skip.is_empty() { last.find_in_tree(old, id) } else { last.find_skipping_in_tree(old, id, skip) };
    if let Some(next) = restore_next { last.advance(next); }
    found
}

#[inline]
fn skip_subtree(nodes: &[Node], j: usize) -> usize {
    let mut k = j + 1;
    let n_len = nodes.len();
    while k < n_len && nodes[k].parent() >= Some(j) {
        k += 1;
    }
    k
}

enum SubtreeCursor<'a> {
    Slice { nodes: &'a [Node], root: usize, next: usize, n_len: usize },
    TreeSynced(types::PreorderCursor<'a>),
    TreeUnsync { tree: &'a types::TreeState, root: usize, next: usize, cap: usize },
}

impl<'a> SubtreeCursor<'a> {
    #[inline] fn new(nodes: UnseenNodes<'a>, root: usize) -> Self {
        match nodes {
            UnseenNodes::Slice(n) => Self::Slice { nodes: n, root, next: root + 1, n_len: n.len() },
            UnseenNodes::Tree(t) if t.topo_is_synced() => {
                let mut c = t.walk_preorder_skip(root);
                c.next();
                Self::TreeSynced(c)
            }
            UnseenNodes::Tree(t) => Self::TreeUnsync { tree: t, root, next: root + 1, cap: t.slot_cap() },
        }
    }
    #[inline] fn next(&mut self) -> Option<usize> {
        match self {
            Self::Slice { nodes, root, next, n_len } => {
                let j = *next;
                if j < *n_len && nodes[j].parent() >= Some(*root) { *next = j + 1; Some(j) } else { None }
            }
            Self::TreeSynced(c) => c.next(),
            Self::TreeUnsync { tree, root, next, cap } => {
                while *next < *cap {
                    let j = *next;
                    *next = j + 1;
                    if !tree.is_alive(j) { continue; }
                    return tree.contains_descendant(*root, j).then_some(j);
                }
                None
            }
        }
    }
    #[inline] fn skip(&mut self, j: usize) {
        match self {
            Self::Slice { nodes, next, .. } => *next = skip_subtree(nodes, j),
            Self::TreeSynced(c) => c.skip_subtree(j),
            Self::TreeUnsync { tree, next, cap, .. } => {
                while *next < *cap {
                    if !tree.is_alive(*next) { *next += 1; continue; }
                    if tree.contains_descendant(j, *next) { *next += 1; } else { break; }
                }
            }
        }
    }
}

#[inline]
fn mark_after_true(stamp: &mut [u32], nodes: UnseenNodes<'_>, start: usize, stop_anc: usize, base: u32) {
    let mut cur = Some(start);
    for _ in 0..nodes.live_len() {
        let Some(k) = cur else { break };
        if k == start || has_geom(stamp[k], base) {
            stamp[k] = base + ST_GEOM_AFTER_TRUE;
        }
        if k == stop_anc {
            break;
        }
        cur = nodes.parent_of(k).filter(|&p| p != k);
    }
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn eval_at(
    core: &RuntimeCore, nodes: UnseenNodes<'_>, k: usize, old_k: Option<usize>,
    old_geom: types::NodeGeom<'_>, new_geom: types::NodeGeom<'_>,
    skip: &[memo_reuse::CleanApplySpan], flags: &EvalFlags, window: [f32; 4],
    scratch: &mut UnseenScratch,
) -> (bool, f32, InnerClip) {
    #[cfg(any(test, feature = "test-helpers"))]
    { scratch.visited_nodes += 1; scratch.olds[k] = old_k; }
    let (parent_alpha, parent_inner) = match nodes.parent_of(k) {
        Some(p) => (scratch.alpha[p], scratch.inner[p]),
        None => (1.0, (window, [0.0; 2], [0.0; 2])),
    };
    let skip_idx = if !skip.is_empty() && nodes.node(k).scroll.is_some() {
        skip.partition_point(|sp| sp.new_start + sp.len <= k + 1)
    } else {
        0
    };
    core.eval_unseen_node(
        nodes, k, old_k, parent_alpha, parent_inner, old_geom, new_geom, skip, skip_idx, flags,
        #[cfg(any(test, feature = "test-helpers"))] &mut scratch.visited_nodes,
    )
}

/// Deferred per-node unseen evaluator owning [`UnseenScratch`] for the duration of `apply`.
#[doc(hidden)]
pub struct LazyUnseen {
    pub(super) scratch: UnseenScratch,
    base_gen: u32,
    queries: usize,
    started: bool,
    flags: EvalFlags,
    window: [f32; 4],
}

impl LazyUnseen {
    #[inline]
    #[doc(hidden)]
    pub fn new(scratch: UnseenScratch) -> Self {
        Self {
            scratch,
            base_gen: 0,
            queries: 0,
            started: false,
            flags: EvalFlags::default(),
            window: [0.0; 4],
        }
    }
}

/// Result container for `RuntimeCore::apply`'s unseen-before-and-after query, owning
/// [`UnseenScratch`] so every buffer returns unconditionally at the end of `apply`.
#[doc(hidden)]
pub enum UnseenState {
    Empty(UnseenScratch),
    Eager(UnseenScratch),
    Lazy(LazyUnseen),
}

impl UnseenState {
    #[inline]
    #[doc(hidden)]
    pub fn is_lazy(&self) -> bool {
        matches!(self, Self::Lazy(_))
    }

    #[inline]
    #[doc(hidden)]
    pub fn into_scratch(self) -> UnseenScratch {
        match self {
            Self::Empty(scratch) | Self::Eager(scratch) => scratch,
            Self::Lazy(lazy) => lazy.scratch,
        }
    }

    #[allow(clippy::too_many_arguments)]
    #[inline]
    #[doc(hidden)]
    pub fn is_unseen(
        &mut self, core: &RuntimeCore, nodes: &[Node], old_geom: types::NodeGeom<'_>,
        new_geom: types::NodeGeom<'_>, skip: &[memo_reuse::CleanApplySpan],
        last: &mut paint_tracks::Finder, i: usize, old_i: Option<usize>,
    ) -> bool {
        self.is_unseen_with(core, UnseenNodes::Slice(nodes), old_geom, new_geom, skip, last, i, old_i)
    }

    #[allow(clippy::too_many_arguments)]
    #[inline]
    fn is_unseen_with(
        &mut self, core: &RuntimeCore, nodes: UnseenNodes<'_>, old_geom: types::NodeGeom<'_>,
        new_geom: types::NodeGeom<'_>, skip: &[memo_reuse::CleanApplySpan],
        last: &mut paint_tracks::Finder, i: usize, old_i: Option<usize>,
    ) -> bool {
        match self {
            Self::Empty(_) => false,
            Self::Eager(scratch) => scratch.unseen.get(i).copied().unwrap_or(false),
            Self::Lazy(_) => self.query_lazy(core, nodes, old_geom, new_geom, skip, last, i, old_i),
        }
    }

    #[allow(clippy::too_many_arguments)]
    #[inline(never)]
    fn promote_to_eager(
        &mut self, core: &RuntimeCore, nodes: UnseenNodes<'_>, old_geom: types::NodeGeom<'_>,
        new_geom: types::NodeGeom<'_>, skip: &[memo_reuse::CleanApplySpan],
        last: &mut paint_tracks::Finder, i: usize, old_i: Option<usize>,
    ) -> bool {
        let Self::Lazy(lazy) = std::mem::replace(self, Self::Empty(UnseenScratch::default())) else { return false };
        #[cfg(any(test, feature = "test-helpers"))]
        let was_started = lazy.started;
        let mut scratch = lazy.scratch;
        #[cfg(any(test, feature = "test-helpers"))]
        let sweeps_before = scratch.sweep_runs;
        let unseen_vec = core.unseen_before_and_after_with(
            nodes, old_geom, new_geom, skip, true, false, false, true, &mut scratch, last,
        );
        #[cfg(any(test, feature = "test-helpers"))]
        if was_started && scratch.sweep_runs > sweeps_before { scratch.sweep_runs = sweeps_before; }
        last.advance(old_i.map_or(i + 1, |o| o + 1));
        scratch.unseen = unseen_vec;
        let ans = scratch.unseen.get(i).copied().unwrap_or(false);
        *self = Self::Eager(scratch);
        ans
    }

    #[allow(clippy::too_many_arguments)]
    #[inline(never)]
    fn query_lazy(
        &mut self, core: &RuntimeCore, nodes: UnseenNodes<'_>, old_geom: types::NodeGeom<'_>,
        new_geom: types::NodeGeom<'_>, skip: &[memo_reuse::CleanApplySpan],
        last: &mut paint_tracks::Finder, i: usize, old_i: Option<usize>,
    ) -> bool {
        let n_len = nodes.slot_cap();
        let n_live = nodes.live_len();
        if !nodes.is_alive(i) {
            return false;
        }
        let promote = {
            let Self::Lazy(lazy) = self else {
                return false;
            };
            if lazy.started {
                let base = lazy.base_gen;
                match stamp_state(lazy.scratch.stamp[i], base) {
                    ST_SEEN_ONLY | ST_GEOM_SEEN | ST_GEOM_AFTER_TRUE => return false,
                    ST_GEOM_UNSEEN => return true,
                    ST_GEOM_AFTER_FALSE => {
                        let sb = old_i.is_some_and(|o| {
                            core.old_node_seen_before(
                                o,
                                #[cfg(any(test, feature = "test-helpers"))]
                                &mut lazy.scratch.visited_nodes,
                            )
                            .0
                        });
                        lazy.scratch.stamp[i] = base + if sb { ST_GEOM_SEEN } else { ST_GEOM_UNSEEN };
                        return !sb;
                    }
                    _ => {}
                }
            }
            lazy.queries += 1;
            lazy.queries > n_live / 4
        };
        if promote { return self.promote_to_eager(core, nodes, old_geom, new_geom, skip, last, i, old_i); }
        let Self::Lazy(lazy) = self else { return false };
        if !lazy.started {
            lazy.started = true;
            let scratch = &mut lazy.scratch;
            #[cfg(any(test, feature = "test-helpers"))]
            {
                scratch.sweep_runs += 1;
                if scratch.olds.len() < n_len { scratch.olds.resize(n_len, None); }
            }
            if scratch.generation > u32::MAX - ST_STRIDE { scratch.stamp.clear(); scratch.generation = 0; }
            lazy.base_gen = scratch.generation + 1;
            scratch.generation = lazy.base_gen + ST_STRIDE - 1;
            if scratch.stamp.len() < n_len { scratch.stamp.resize(n_len, 0); }
            if scratch.inner.len() < n_len { scratch.inner.resize(n_len, ([0.0; 4], [0.0; 2], [0.0; 2])); }
            if scratch.alpha.len() < n_len { scratch.alpha.resize(n_len, 1.0); }
            lazy.window = [0.0, 0.0, core.viewport.0, core.viewport.1];
            lazy.flags = EvalFlags {
                has_retained: false,
                has_presented_offset: core.paint.spatial.is_active(),
                has_sticky: core.tree.has_sticky,
                has_virtuals: !core.commit.virtuals.is_empty(),
                has_non_preorder: false,
            };
        }
        let base = lazy.base_gen;
        if let Some(o) = old_i
            && core
                .old_node_seen_before(
                    o,
                    #[cfg(any(test, feature = "test-helpers"))]
                    &mut lazy.scratch.visited_nodes,
                )
                .0
        {
            #[cfg(any(test, feature = "test-helpers"))]
            { lazy.scratch.olds[i] = Some(o); }
            lazy.scratch.stamp[i] =
                base + if lazy.scratch.stamp[i] == base + ST_GEOM { ST_GEOM_SEEN } else { ST_SEEN_ONLY };
            return false;
        }
        let restore_next = old_i.map(|o| o + 1);
        if lazy.scratch.stamp[i] != base + ST_GEOM {
            lazy.scratch.visited.clear();
            let mut cur = nodes.parent_of(i);
            for _ in 0..n_live {
                let Some(a) = cur else { break };
                if has_geom(lazy.scratch.stamp[a], base) {
                    break;
                }
                lazy.scratch.visited.push(a);
                cur = nodes.parent_of(a).filter(|&p| p != a);
            }
            while let Some(a) = lazy.scratch.visited.pop() {
                let old_a = find_old(&core.tree, skip, a, nodes.node(a).id, None, last, restore_next);
                let (sa, al, inn) = eval_at(
                    core, nodes, a, old_a, old_geom, new_geom, skip, &lazy.flags, lazy.window, &mut lazy.scratch,
                );
                lazy.scratch.alpha[a] = al;
                lazy.scratch.inner[a] = inn;
                let prev = lazy.scratch.stamp[a];
                lazy.scratch.stamp[a] = base + if sa {
                    ST_GEOM_AFTER_TRUE
                } else if prev == base + ST_SEEN_ONLY {
                    ST_GEOM_SEEN
                } else {
                    ST_GEOM
                };
            }
            let (sa, al, inn) = eval_at(
                core, nodes, i, old_i, old_geom, new_geom, skip, &lazy.flags, lazy.window, &mut lazy.scratch,
            );
            lazy.scratch.alpha[i] = al;
            lazy.scratch.inner[i] = inn;
            if sa {
                lazy.scratch.stamp[i] = base + ST_GEOM_AFTER_TRUE;
                return false;
            }
            lazy.scratch.stamp[i] = base + ST_GEOM;
        }
        let clip_i = lazy.scratch.inner[i].0;
        if lazy.scratch.alpha[i] < 1.0 / 512.0 || clip_i[2] <= clip_i[0] || clip_i[3] <= clip_i[1] {
            lazy.scratch.stamp[i] = base + ST_GEOM_UNSEEN;
            return true;
        }
        lazy.scratch.visited.clear();
        let mut cursor = SubtreeCursor::new(nodes, i);
        while let Some(j) = cursor.next() {
            let d = stamp_state(lazy.scratch.stamp[j], base);
            if d == ST_GEOM_AFTER_TRUE {
                mark_after_true(&mut lazy.scratch.stamp, nodes, j, i, base);
                return false;
            }
            if d == ST_GEOM_AFTER_FALSE || d == ST_GEOM_UNSEEN {
                cursor.skip(j);
                continue;
            }
            if d == ST_GEOM || d == ST_GEOM_SEEN {
                let cj = lazy.scratch.inner[j].0;
                if lazy.scratch.alpha[j] < 1.0 / 512.0 || cj[2] <= cj[0] || cj[3] <= cj[1] {
                    if d == ST_GEOM {
                        lazy.scratch.stamp[j] = base + ST_GEOM_AFTER_FALSE;
                    }
                    cursor.skip(j);
                } else if d == ST_GEOM {
                    lazy.scratch.visited.push(j);
                }
                continue;
            }
            let hint_j = old_i.and_then(|oi| j.checked_sub(i).and_then(|delta| oi.checked_add(delta)));
            let old_j = find_old(&core.tree, skip, j, nodes.node(j).id, hint_j, last, restore_next);
            let (sa, al, inn) = eval_at(
                core, nodes, j, old_j, old_geom, new_geom, skip, &lazy.flags, lazy.window, &mut lazy.scratch,
            );
            lazy.scratch.alpha[j] = al;
            lazy.scratch.inner[j] = inn;
            if sa {
                mark_after_true(&mut lazy.scratch.stamp, nodes, j, i, base);
                return false;
            }
            let hidden_or_empty = al < 1.0 / 512.0 || inn.0[2] <= inn.0[0] || inn.0[3] <= inn.0[1];
            if d == ST_SEEN_ONLY {
                lazy.scratch.stamp[j] = base + ST_GEOM_SEEN;
            } else if hidden_or_empty {
                lazy.scratch.stamp[j] = base + ST_GEOM_AFTER_FALSE;
            } else {
                lazy.scratch.stamp[j] = base + ST_GEOM;
                lazy.scratch.visited.push(j);
            }
            if hidden_or_empty {
                cursor.skip(j);
            }
        }
        for &k in &lazy.scratch.visited {
            if lazy.scratch.stamp[k] == base + ST_GEOM {
                lazy.scratch.stamp[k] = base + ST_GEOM_AFTER_FALSE;
            }
        }
        lazy.scratch.stamp[i] = base + ST_GEOM_UNSEEN;
        true
    }
}

impl RuntimeCore {
    /// Evaluates one node's own visibility (`self_after`), effective alpha, and child inner
    /// clip/scroll shift interval. Shared verbatim between the eager sweep and [`LazyUnseen`].
    #[allow(clippy::too_many_arguments)]
    #[inline]
    pub(super) fn eval_unseen_node(
        &self,
        nodes: UnseenNodes<'_>,
        i: usize,
        old_i: Option<usize>,
        parent_alpha: f32,
        parent_inner: InnerClip,
        old_geom: types::NodeGeom<'_>,
        new_geom: types::NodeGeom<'_>,
        skip: &[memo_reuse::CleanApplySpan],
        skip_idx: usize,
        flags: &EvalFlags,
        #[cfg(any(test, feature = "test-helpers"))] visited_nodes: &mut u64,
    ) -> (bool, f32, InnerClip) {
        let n = nodes.node(i);
        // A hover group's actions (`El::group_opacity`) show at their hovered level once the
        // pointer or focus arrives, which may happen while their layout is still moving:
        // landing them unseen would place them at their destination apart from a moving
        // parent. Hit testing counts that level too (`Inh::hit_opacity`).
        let own = if n.looping.is_some()
            || n.live.iter().any(|b| b.property == crate::live::Property::Opacity)
        {
            1.0
        } else {
            n.vis.opacity * n.vis.group_opacity.map_or(1.0, |g| g[0].max(g[1]).max(0.0))
        };
        let alpha_i = own * parent_alpha;
        let (clip, shift_min, shift_max) = parent_inner;
        // A stuck element draws where it's held, not where scrolling puts it: its shift last
        // frame brings it, and everything it holds, back into its viewport (a header's
        // ticking number mounts in sight there).
        let (shift_min, shift_max) = match old_i
            .filter(|_| flags.has_sticky)
            .and_then(|o| self.scroll.stuck.get(o).copied().filter(|&s| s != [0.0; 2]))
        {
            Some([sx, sy]) => (
                [shift_min[0] - f64::from(sx), shift_min[1] - f64::from(sy)],
                [shift_max[0] - f64::from(sx), shift_max[1] - f64::from(sy)],
            ),
            None => (shift_min, shift_max),
        };
        let (virtual_origin, virtual_extra) = if flags.has_virtuals && n.virtual_list() {
            self.commit
                .virtuals
                .get(n.path.as_str())
                .filter(|v| !v.horizontal)
                .map_or((0.0, 0.0), |v| (v.layout_origin, v.layout_extent_correction()))
        } else {
            (0.0, 0.0)
        };
        let t = nodes.target(new_geom, i);
        let r = [
            (f64::from(t[0]) - shift_max[0]) as f32,
            (f64::from(t[1]) - shift_max[1]) as f32,
            (f64::from(t[2]) - shift_min[0]) as f32,
            (f64::from(t[3]) + virtual_extra - shift_min[1]) as f32,
        ];
        let drew = old_i.filter(|&o| {
            let t = old_geom.target_of(self.tree.node(o), old_geom.origin(o));
            t[2] > t[0] || t[3] > t[1]
        });
        let swept = match drew.map(|o| {
            self.paint.drawn.get(o).map_or_else(
                || {
                    let t = old_geom.target_of(self.tree.node(o), old_geom.origin(o));
                    let dy = if self.host.page.is_some() {
                        self.root_y_offset()
                    } else {
                        self.tree.root_slot().map_or(0.0, |r| {
                            self.fit_anchor_offset_for(
                                old_geom.h(self.tree.node(r)),
                                self.host.resize_anchor,
                            )
                        })
                    };
                    let fb = [t[0], t[1] + dy, t[2], t[3] + dy];
                    if flags.has_retained { self.offset_rect_for_presented(o, fb) } else { fb }
                },
                |d| {
                    let b = [d[0], d[1], d[0] + d[2], d[1] + d[3]];
                    if flags.has_presented_offset { self.offset_rect_for_presented(o, b) } else { b }
                },
            )
        }) {
            Some(b) => [b[0].min(r[0]), b[1].min(r[1]), b[2].max(r[2]), b[3].max(r[3])],
            None => r,
        };
        // Under a clip with no area nothing draws, shadows included.
        // Room for its shadows, blur and a focus ring, which draw past its rect.
        let bleed = if !n.vis.shadows.is_empty() || !self.motion.retreating_shadows.is_empty() {
            self.shadow_bleed_px(n.id, &n.vis.shadows, 1.5, false, 1.0)
        } else {
            0.0
        };
        let margin = bleed + n.vis.blur * 3.0 + if n.focus.enabled { 4.0 } else { 0.0 };
        // A rect that only touches the clip's edge draws nothing inside it.
        let self_after = alpha_i >= 1.0 / 512.0
            && clip[2] > clip[0]
            && clip[3] > clip[1]
            && swept[2] > clip[0] - margin
            && swept[0] < clip[2] + margin
            && swept[3] > clip[1] - margin
            && swept[1] < clip[3] + margin;
        let clip = match n.clip_axes() {
            Some(axes) => axes.intersect(clip, swept),
            None => clip,
        };
        let (shift_min, shift_max) =
            if let Some(sp) = n.scroll && let Some(st) = self.scroll.scrolls.get(&n.id) {
                let ox0 = st.x.shift();
                let slack = f64::from(st.slack.height());
                let oy0 = (st.offset + slack).max(0.0);
                let pinned_bottom = st.pinned() && sp.stick_bottom;
                // Because `max_x >= 0.0` and `hi = (max_y + slack).max(0.0) >= 0.0`, clamping
                // `ox0` / `oy0` is independent of `max_x` / `max_y` when already at or before 0
                // (unless pinned to a `stick_bottom` viewport).
                let want_x = n.scroll_axes.x()
                    && match st.x.flow {
                        Flow::Ltr => ox0 > 0.0,
                        Flow::Rtl => ox0 < 0.0,
                    };
                let want_y = n.scroll_axes.y() && (oy0 != 0.0 || pinned_bottom);
                let (mut max_x, mut max_y) = (0.0_f64, 0.0_f64);
                if want_x || want_y {
                    let ins = new_geom.inset(n);
                    let any_corr = want_y && any_virtual_extent_correction(&self.commit.virtuals);
                    let end_x = f64::from(if st.x.flow == Flow::Ltr { ins[2] } else { ins[0] }.max(0.0));
                    let end_y = f64::from(ins[3].max(0.0));
                    let mut visit_child = |j: usize| {
                        if want_x {
                            let jt = nodes.target(new_geom, j);
                            let span_x = match st.x.flow {
                                Flow::Ltr => f64::from(jt[2] - t[2]) + end_x,
                                Flow::Rtl => f64::from(t[0] - jt[0]) + end_x,
                            };
                            max_x = max_x.max(span_x);
                        }
                        if want_y {
                            let extra = if any_corr {
                                nodes.virtual_omitted_under(&self.commit.virtuals, j, &n.path)
                            } else {
                                0.0
                            };
                            max_y = max_y.max(
                                f64::from(nodes.target(new_geom, j)[3] - t[3]) + extra + end_y,
                            );
                        }
                    };
                    match nodes {
                        UnseenNodes::Slice(ns) => {
                            let mut cur_child: Option<usize> = None;
                            let mut c_skip = skip_idx;
                            let mut j = i + 1;
                            while j < ns.len() && ns[j].parent() >= Some(i) {
                                if !flags.has_non_preorder && let Some(cc) = cur_child {
                                    while c_skip < skip.len()
                                        && skip[c_skip].new_start + skip[c_skip].len <= j
                                    {
                                        c_skip += 1;
                                    }
                                    if let Some(sp) = skip.get(c_skip)
                                        && sp.new_start == j
                                        && sp.len > 0
                                        && is_descendant_of(ns, sp.new_start + sp.len - 1, cc)
                                    {
                                        j = sp.new_start + sp.len;
                                        c_skip += 1;
                                        continue;
                                    }
                                }
                                #[cfg(any(test, feature = "test-helpers"))]
                                { *visited_nodes += 1; }
                                if ns[j].parent() == Some(i) {
                                    cur_child = Some(j);
                                    visit_child(j);
                                }
                                j += 1;
                            }
                        }
                        UnseenNodes::Tree(tr) if tr.topo_is_synced() => {
                            for j in tr.children(i) {
                                #[cfg(any(test, feature = "test-helpers"))]
                                { *visited_nodes += 1; }
                                visit_child(j);
                            }
                        }
                        UnseenNodes::Tree(tr) => {
                            for (j, cn) in tr.walk_nodes() {
                                if cn.parent() == Some(i) {
                                    #[cfg(any(test, feature = "test-helpers"))]
                                    { *visited_nodes += 1; }
                                    visit_child(j);
                                }
                            }
                        }
                    }
                }
                let ox1 = match st.x.flow {
                    Flow::Ltr => ox0.clamp(0.0, max_x),
                    Flow::Rtl => ox0.clamp(-max_x, 0.0),
                };
                let hi = (max_y + slack).max(0.0);
                let oy1 = if pinned_bottom { hi } else { oy0.clamp(0.0, hi) };
                (
                    [shift_min[0] + ox0.min(ox1), shift_min[1] + oy0.min(oy1)],
                    [shift_max[0] + ox0.max(ox1), shift_max[1] + oy0.max(oy1)],
                )
            } else {
                (shift_min, shift_max)
            };
        let (shift_min, shift_max) = if virtual_origin != 0.0 {
            (
                [shift_min[0], shift_min[1] - virtual_origin],
                [shift_max[0], shift_max[1] - virtual_origin],
            )
        } else {
            (shift_min, shift_max)
        };
        (self_after, alpha_i, (clip, shift_min, shift_max))
    }

    /// Constructs the commit's [`UnseenState`], deferring into [`UnseenState::Lazy`] whenever
    /// both trees are portal-free, above-free, strict DFS preorder with no exiting tail (and
    /// `nodes.len() > old_len || !any_gone` to match the eager `!mounts` gate). `skip` may be
    /// non-empty because `apply` never queries nodes inside `skip`, and `find_old` /
    /// `promote_to_eager` forward `skip` to reuse the shared partial `Finder::map`.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn unseen_state(
        &self, nodes: &[Node], old_geom: types::NodeGeom<'_>, new_geom: types::NodeGeom<'_>,
        skip: &[memo_reuse::CleanApplySpan], needed: bool, has_non_preorder: bool, has_above: bool,
        old_preorder: bool, new_has_portal: bool, old_all_present: bool, any_gone: bool,
        scratch: UnseenScratch, last: &mut paint_tracks::Finder,
    ) -> UnseenState {
        self.unseen_state_with(
            UnseenNodes::Slice(nodes), old_geom, new_geom, skip, needed, has_non_preorder,
            has_above, old_preorder, new_has_portal, old_all_present, any_gone, scratch, last,
        )
    }

    /// `TreeState` counterpart of [`Self::unseen_state`].
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn unseen_state_tree(
        &self, tree: &types::TreeState, old_geom: types::NodeGeom<'_>, new_geom: types::NodeGeom<'_>,
        skip: &[memo_reuse::CleanApplySpan], needed: bool, has_non_preorder: bool, has_above: bool,
        old_preorder: bool, new_has_portal: bool, old_all_present: bool, any_gone: bool,
        scratch: UnseenScratch, last: &mut paint_tracks::Finder,
    ) -> UnseenState {
        self.unseen_state_with(
            UnseenNodes::Tree(tree), old_geom, new_geom, skip, needed, has_non_preorder,
            has_above, old_preorder, new_has_portal, old_all_present, any_gone, scratch, last,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn unseen_state_with(
        &self, nodes: UnseenNodes<'_>, old_geom: types::NodeGeom<'_>, new_geom: types::NodeGeom<'_>,
        skip: &[memo_reuse::CleanApplySpan], needed: bool, has_non_preorder: bool, has_above: bool,
        old_preorder: bool, new_has_portal: bool, old_all_present: bool, any_gone: bool,
        mut scratch: UnseenScratch, last: &mut paint_tracks::Finder,
    ) -> UnseenState {
        let old_len = self.tree.live_len();
        let old_cap = self.tree.slot_cap();
        let n_live = nodes.live_len();
        if !needed || nodes.is_empty() || !self.tree.built || old_len == 0
            || self.paint.seen().len() != old_cap || self.paint.inh_scratch.len() != old_cap
            || (skip.len() == 1 && skip[0].new_start == 0 && skip[0].len == n_live)
        {
            return UnseenState::Empty(scratch);
        }
        if !has_non_preorder && !has_above && !self.tree.has_portal && !new_has_portal
            && old_preorder && old_all_present && (n_live > old_len || !any_gone)
        {
            return UnseenState::Lazy(LazyUnseen::new(scratch));
        }
        scratch.unseen = self.unseen_before_and_after_with(
            nodes, old_geom, new_geom, skip, needed, has_non_preorder, has_above, old_preorder,
            &mut scratch, last,
        );
        UnseenState::Eager(scratch)
    }

    #[allow(clippy::too_many_arguments)]
    #[inline]
    #[doc(hidden)]
    pub fn is_unseen_at(
        &self, unseen: &mut UnseenState, nodes: &[Node], old_geom: types::NodeGeom<'_>,
        new_geom: types::NodeGeom<'_>, skip: &[memo_reuse::CleanApplySpan],
        last: &mut paint_tracks::Finder, i: usize, old_i: Option<usize>,
    ) -> bool {
        unseen.is_unseen_with(self, UnseenNodes::Slice(nodes), old_geom, new_geom, skip, last, i, old_i)
    }

    /// `TreeState` counterpart of [`Self::is_unseen_at`].
    #[allow(clippy::too_many_arguments)]
    #[inline]
    #[doc(hidden)]
    pub fn is_unseen_at_tree(
        &self, unseen: &mut UnseenState, tree: &types::TreeState, old_geom: types::NodeGeom<'_>,
        new_geom: types::NodeGeom<'_>, skip: &[memo_reuse::CleanApplySpan],
        last: &mut paint_tracks::Finder, i: usize, old_i: Option<usize>,
    ) -> bool {
        unseen.is_unseen_with(self, UnseenNodes::Tree(tree), old_geom, new_geom, skip, last, i, old_i)
    }

    /// Whether an unmatched node is out of sight before and after via [`UnseenState`].
    #[allow(clippy::too_many_arguments)]
    #[inline]
    #[doc(hidden)]
    pub fn enters_unseen_at(
        &self, unseen: &mut UnseenState, nodes: &[Node], old_geom: types::NodeGeom<'_>,
        new_geom: types::NodeGeom<'_>, skip: &[memo_reuse::CleanApplySpan],
        last: &mut paint_tracks::Finder, i: usize, old_i: Option<usize>,
    ) -> bool {
        nodes[i].matched.is_none() && unseen.is_unseen(self, nodes, old_geom, new_geom, skip, last, i, old_i)
    }

    /// Whether an unmatched node mounts out of sight via [`UnseenState`], avoiding lazy queries when `matched` or
    /// already hidden at rest under `El::group_opacity`.
    #[allow(clippy::too_many_arguments)]
    #[inline]
    #[doc(hidden)]
    pub fn mounts_unseen_at(
        &self, unseen: &mut UnseenState, nodes: &[Node], old_geom: types::NodeGeom<'_>,
        new_geom: types::NodeGeom<'_>, skip: &[memo_reuse::CleanApplySpan],
        last: &mut paint_tracks::Finder, i: usize, old_i: Option<usize>,
    ) -> bool {
        if nodes[i].matched.is_some() { return false; }
        if unseen.is_lazy() {
            rest_group_hidden(nodes, i) || unseen.is_unseen(self, nodes, old_geom, new_geom, skip, last, i, old_i)
        } else {
            unseen.is_unseen(self, nodes, old_geom, new_geom, skip, last, i, old_i) || rest_group_hidden(nodes, i)
        }
    }
}
