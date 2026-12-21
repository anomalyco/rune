//! Keeping a virtual list's mounted rows with its memo across a commit: whether the rows still
//! match, and replaying what they read so the memo holds.
use crate::runtime::virtual_list::enclosing_growth as eg;

mod cold;

/// Whether a window picked now keeps the rows the last commit mounted: the memo holds, the
/// window is unchanged, and no focused or selected row is built off screen.
#[doc(hidden)] pub fn keeps_mounted(v: &crate::el::virtual_list::VirtualList, list_path: &str, held: bool, same: bool, focused: Option<&str>) -> bool {
    held && same
        && v.mounted == Some(crate::el::virtual_list::Mounted::of(v))
        && !has_offscreen_focus(v, list_path, focused)
        && !has_offscreen_pin(v)
}

/// Marks the kept rows as the memo's and replays what they read, returning which mount quietly.
#[doc(hidden)] pub fn replay_kept_rows(v: &mut crate::el::virtual_list::VirtualList, list_path: &str, commits: u64) -> Vec<bool> {
    let quiet: Vec<bool> = v.mounted_indices().map(|i| v.mounts_quietly(i, commits)).collect();
    v.row_reads.replay();
    crate::memo::keep_rows(v.mounted_indices().map(|i| crate::memo::virtual_row_tag(list_path, &v.keys[i])));
    quiet
}

fn has_offscreen_focus(v: &crate::el::virtual_list::VirtualList, list_path: &str, focused: Option<&str>) -> bool {
    let under = |f: &str| f.strip_prefix(list_path).is_some_and(|rest| rest.starts_with('/'));
    v.focused_row
        .as_deref()
        .filter(|_| focused.is_some_and(under))
        .and_then(|key| v.index_of(key))
        .is_some_and(|i| !v.is_mounted(i))
}

fn has_offscreen_pin(v: &crate::el::virtual_list::VirtualList) -> bool {
    !v.selection.pins.texts().is_empty()
        || v.selection.pins.rows().iter().filter_map(|key| v.index_of(key)).any(|i| !v.is_mounted(i))
}

#[inline]
#[doc(hidden)] pub fn park_env(m: &crate::runtime::commit::Measurement<'_>) -> crate::el::virtual_list::VirtualParkEnv {
    let icon_swap = crate::memo::hash_of(&crate::text::icon::swap_state());
    crate::el::virtual_list::VirtualParkEnv::new(
        m.env.scale,
        m.zoom,
        m.system_text_scale,
        m.languages_gen,
        icon_swap,
        m.text_epoch,
        m.viewport,
    )
}

/// Ensures `m.virtuals` has an entry at `path`, popping from `recent_virtuals` only on
/// committing passes (and tagging non-committing probes for rollback in `discard_measured`).
/// Returns `true` while the entry was restored during this commit and has not yet committed
/// via `commit_mounted()`, revalidating its env across multi-pass retries (`apply_zoom`, etc.).
#[doc(hidden)] pub fn ensure_virtual(
    m: &mut crate::runtime::commit::Measurement<'_>,
    path: &str,
    horizontal: bool,
    env: crate::el::virtual_list::VirtualParkEnv,
) -> bool {
    if let Some(v) = m.virtuals.get_mut(path) {
        if v.is_restored_pending() {
            v.revalidate_restored(horizontal, env);
            return true;
        }
        return false;
    }
    if m.committing {
        let parked = m.recent_virtuals.take(path, horizontal, env);
        let hit = parked.is_some();
        m.virtuals.insert(path.to_owned(), parked.unwrap_or_default());
        hit
    } else {
        m.virtuals.insert(path.to_owned(), Default::default());
        m.recent_virtuals.note_probe(path);
        false
    }
}

#[allow(clippy::too_many_arguments)]
#[inline]
#[doc(hidden)] pub fn known_heights_key(
    env: crate::el::virtual_list::VirtualParkEnv,
    version: Option<u64>,
    whole_rows: bool,
    horizontal: bool,
    el_bound_w: f32,
    scroll_bound_w: f32,
    scroll_bound: f32,
    committed_cross: Option<f32>,
) -> crate::el::virtual_list::KnownHeightsKey {
    use crate::el::virtual_list::norm_f32_bits;
    let bound_bits = if horizontal {
        (norm_f32_bits(scroll_bound), env.viewport_bits.1, 0)
    } else {
        (norm_f32_bits(el_bound_w), norm_f32_bits(scroll_bound_w), env.viewport_bits.0)
    };
    crate::el::virtual_list::KnownHeightsKey {
        version,
        whole_rows,
        scale_bits: env.scale_bits,
        zoom_bits: env.zoom_bits,
        text_scale_bits: env.text_scale_bits,
        languages_gen: env.languages_gen,
        icon_swap: env.icon_swap,
        text_epoch: env.text_epoch,
        bound_bits,
        committed_cross_bits: committed_cross.filter(|&c| c > 0.0 && c.is_finite()).map(norm_f32_bits),
    }
}

/// Borrowed metadata for an outer `virtual_rows` list whose mounted rows may host nested
/// `virtual_rows` lists.
#[doc(hidden)] pub struct OuterKeepMeta<'a> {
    #[doc(hidden)] pub path: &'a str,
    #[doc(hidden)] pub scroll: super::AxisScrollCtx<'a>,
    #[doc(hidden)] pub group: Option<&'a str>,
}

/// Pre-check snapshot of a nested `VirtualList` window so a mismatch on any sibling nested list
/// leaves every `VirtualList` untouched before `window_tree` expands and re-windows it.
#[doc(hidden)] pub struct NestedSnapshot {
    path: String,
    indices: Option<(usize, usize)>,
    raw_offset: f64,
    held: bool,
    passed: bool,
    #[doc(hidden)] pub range: std::ops::Range<usize>,
    col_range: std::ops::Range<usize>,
    pad_left_grid: f32,
    pad_right_grid: f32,
    before: f32,
    after: f32,
    before_f64: f64,
    after_f64: f64,
    layout_origin: f64,
    tail_omitted: f64,
    pinned_headers: crate::el::virtual_list::PinnedHeaders,
    overscan_fill: crate::el::virtual_list::OverscanFill,
    anchor: Option<(crate::el::virtual_list::RowKey, f64)>,
    anchor_offset: Option<f64>,
}

impl NestedSnapshot {
    fn capture(
        path: String, indices: Option<(usize, usize)>, raw_offset: f64, held: bool,
        v: &crate::el::virtual_list::VirtualList,
        anchor: Option<(crate::el::virtual_list::RowKey, f64)>,
    ) -> Self {
        Self {
            path, indices, raw_offset, held,
            passed: v.passed(), range: v.range.clone(), col_range: v.col_range.clone(),
            pad_left_grid: v.pad_left_grid, pad_right_grid: v.pad_right_grid,
            before: v.before, after: v.after, before_f64: v.before_f64, after_f64: v.after_f64,
            layout_origin: v.layout_origin, tail_omitted: v.tail_omitted,
            pinned_headers: v.pinned_headers.clone(), overscan_fill: v.overscan_fill(),
            anchor, anchor_offset: v.anchor_offset,
        }
    }
}

use crate::runtime::memo_reuse::parked::check::is_descendant_path;

/// Partitions live `m.virtuals` under `memo_path` into the skeleton `lists` discovered by
/// `windowed_lists` and nested virtual lists strictly under one of those outer lists.
/// Returns `None` if any skeleton list is missing from `m.virtuals`, if an orphan/sibling virtual
/// list lies outside every skeleton list, if any `virtual_items` container lives under `memo_path`,
/// or if `relayout` is active while nested lists exist.
#[doc(hidden)] pub fn collect_nested_for_memo(
    m: &super::Measurement<'_>,
    memo_path: &str,
    lists: &[super::WindowedList<'_>],
    relayout: bool,
) -> Option<Vec<(String, usize)>> {
    if !m.virtual_items.is_empty()
        && m.virtual_items.keys().any(|k| k == memo_path || is_descendant_path(k, memo_path))
    {
        return None;
    }
    let mut matched_outer = 0usize;
    let mut nested = Vec::new();
    for k in m.virtuals.keys() {
        if k != memo_path && !is_descendant_path(k, memo_path) {
            continue;
        }
        if lists.iter().any(|(lp, ..)| lp == k) {
            matched_outer += 1;
            continue;
        }
        if relayout {
            return None;
        }
        let owner = lists
            .iter()
            .enumerate()
            .filter(|(_, (lp, ..))| is_descendant_path(k, lp))
            .max_by_key(|(_, (lp, ..))| lp.len())
            .map(|(i, _)| i)?;
        nested.push((k.clone(), owner));
    }
    if matched_outer != lists.len() {
        return None;
    }
    if nested.len() > 1 {
        rune_core::sort::small_sort_unstable_by(&mut nested, |a, b| a.0.len().cmp(&b.0.len()).then_with(|| a.0.cmp(&b.0)).is_lt());
    }
    Some(nested)
}

/// Collects nested virtual lists strictly under `list_path` for `keeps_list_window`.
/// Returns `None` if a `virtual_items` container lives at/under `list_path` or if `relayout` is
/// active while nested lists exist.
#[doc(hidden)] pub fn collect_nested_for_list(
    m: &super::Measurement<'_>,
    list_path: &str,
    relayout: bool,
) -> Option<Vec<(String, usize)>> {
    if !m.virtual_items.is_empty()
        && m.virtual_items.keys().any(|k| k == list_path || is_descendant_path(k, list_path))
    {
        return None;
    }
    let mut nested = Vec::new();
    for k in m.virtuals.keys() {
        if !is_descendant_path(k, list_path) {
            continue;
        }
        if relayout {
            return None;
        }
        nested.push((k.clone(), 0));
    }
    if nested.len() > 1 {
        rune_core::sort::small_sort_unstable_by(&mut nested, |a, b| a.0.len().cmp(&b.0.len()).then_with(|| a.0.cmp(&b.0)).is_lt());
    }
    Some(nested)
}

/// Verifies every nested `virtual_rows` list in `candidates` keeps the exact window, keys,
/// reads, heights, focus/selection pins, and scroll viewport it had on the last commit.
/// Restores all checked lists' window fields if any single candidate cannot be proved unchanged.
#[doc(hidden)] pub fn verify_nested_lists(
    m: &mut super::Measurement<'_>,
    candidates: &[(String, usize)],
    outers: &[OuterKeepMeta<'_>],
    tx: &super::Tx,
    force_all: bool,
) -> Option<Vec<NestedSnapshot>> {
    if candidates.is_empty() {
        return Some(Vec::new());
    }
    cold::verify_nested_lists(m, candidates, outers, tx, force_all)
}

/// Finalizes all kept outer and nested lists for `keeps_windows`, batching `memo::keep_rows`
/// into a single `MemoCache::entries` scan whenever multiple lists are kept together.
#[doc(hidden)] pub fn commit_kept_memo(
    m: &mut super::Measurement<'_>,
    outer: Vec<String>,
    nested: Vec<NestedSnapshot>,
) {
    let commits = m.commits;
    if nested.is_empty() && outer.len() <= 1 {
        for list_path in outer {
            m.windowed.remove(&list_path);
            let v = m.virtuals.get_mut(&list_path).expect("windowed");
            let quiet = replay_kept_rows(v, &list_path, commits);
            m.kept_lists.push((list_path, quiet));
        }
        return;
    }
    let mut tags = Vec::new();
    for list_path in outer {
        m.windowed.remove(&list_path);
        let v = m.virtuals.get_mut(&list_path).expect("windowed");
        let quiet: Vec<bool> = v.mounted_indices().map(|i| v.mounts_quietly(i, commits)).collect();
        v.row_reads.replay();
        tags.extend(v.mounted_indices().map(|i| crate::memo::virtual_row_tag(&list_path, &v.keys[i])));
        m.kept_lists.push((list_path, quiet));
    }
    if !nested.is_empty() {
        cold::commit_nested_keeps(m, nested, commits, &mut tags);
    }
    crate::memo::keep_rows(tags.into_iter());
}

/// Finalizes a single kept outer list and its verified nested lists for `keeps_list_window`.
#[doc(hidden)] pub fn commit_kept_single(
    m: &mut super::Measurement<'_>,
    path: &str,
    nested: Vec<NestedSnapshot>,
) {
    let commits = m.commits;
    if nested.is_empty() {
        let v = m.virtuals.get_mut(path).expect("windowed");
        let quiet = replay_kept_rows(v, path, commits);
        m.kept_lists.push((path.to_owned(), quiet));
        return;
    }
    let mut tags = Vec::new();
    let v = m.virtuals.get_mut(path).expect("windowed");
    let quiet: Vec<bool> = v.mounted_indices().map(|i| v.mounts_quietly(i, commits)).collect();
    v.row_reads.replay();
    tags.extend(v.mounted_indices().map(|i| crate::memo::virtual_row_tag(path, &v.keys[i])));
    m.kept_lists.push((path.to_owned(), quiet));
    cold::commit_nested_keeps(m, nested, commits, &mut tags);
    crate::memo::keep_rows(tags.into_iter());
}

struct ParkedProbe {
    path: String,
    window: super::Window,
    snap: NestedSnapshot,
    meta_idx: usize,
    rows: std::rc::Rc<crate::el::virtual_rows::RowSource>,
    seed_scroll: Option<f64>,
    raw_offset: f64,
    held: bool,
    viewport: f32,
}

struct ParkedNestedProbe {
    lru_idx: usize,
    entry: crate::runtime::commit::parked_virtuals::ParkedVirtual,
    snap: NestedSnapshot,
    layout_gen: u64,
    meta_idx: usize,
    rows: std::rc::Rc<crate::el::virtual_rows::RowSource>,
    skip_eager_selection: bool,
}

fn rollback_parked_probes(m: &mut super::Measurement<'_>, probes: Vec<ParkedProbe>) {
    for probe in probes {
        if let Some(v) = m.virtuals.get_mut(&probe.path) { probe.snap.restore(v); }
        m.windowed.insert(probe.path, probe.window);
    }
}

/// Resolves matching instant anchored `scroll_offsets` requests (`Top` or `CenterSnapped`) against
/// a single direct row key of restored vertical list `v`, returning the clamped vertical offset.
fn anchored_parked_scroll(
    v: &crate::el::virtual_list::VirtualList,
    meta: &crate::runtime::memo_reuse::ParkedVirtualMeta,
    tx: &super::Tx, live_nodes: &[super::Node], scale: f32,
) -> Option<f64> {
    use crate::runtime::ScrollKeyAnchor;
    if v.horizontal || v.grid_cols != 0 || v.nested || tx.commit.pins_bottom()
        || !meta.top.is_finite() || v.has_stale_extents() || v.has_unhydrated_prefix()
        || !v.viewport.is_finite() || v.viewport <= 0.0
    {
        return None;
    }
    let snaps = tx.commit.snaps();
    let mut target: Option<(&str, usize, u64, ScrollKeyAnchor)> = None;
    for r in &tx.cold()?.scroll_offsets {
        if r.anchor == ScrollKeyAnchor::None { continue; }
        if !matches!(r.anchor, ScrollKeyAnchor::Top | ScrollKeyAnchor::CenterSnapped)
            || (r.glide.is_some() && !snaps) || r.relative || r.hand || r.x.is_some()
            || r.key.is_empty() || r.key.contains('/')
        {
            return None;
        }
        let at = r.y.filter(|y| y.is_finite())?;
        let idx = v.index_of(&r.key)?;
        let entry = (idx, at.to_bits(), r.anchor);
        if let Some((_, pi, pa, pm)) = target {
            if (pi, pa, pm) != entry { return None; }
        } else {
            target = Some((r.key.as_str(), idx, entry.1, r.anchor));
        }
    }
    let (key, idx, at_bits, anchor) = target?;
    if live_nodes.iter().any(|n| n.key.as_deref() == Some(key)) { return None; }
    let at = f64::from_bits(at_bits);
    let mid = if anchor == ScrollKeyAnchor::CenterSnapped { v.item_extent_f64(idx) * 0.5 } else { 0.0 };
    let raw = meta.top + v.pad_start_f64() + v.prefix(v.row_of_item(idx)) + mid - at;
    let raw_max = meta.top + v.extent() - f64::from(v.viewport);
    if !raw.is_finite() || !raw_max.is_finite() { return None; }
    let mut raw = raw.max(0.0);
    if anchor == ScrollKeyAnchor::CenterSnapped {
        let s = f64::from(scale);
        let s = if s.is_finite() { s.max(1.0) } else { 1.0 };
        raw = (raw * s).round() / s;
    }
    Some(raw.clamp(0.0, raw_max.max(0.0)))
}

/// Checks whether a virtual list parked with deferred overscan can warm-reuse its partial
/// `meta.deferred_row_range` at `(list_offset, list_pinned)` (after `SelectBudget::None` wrote
/// the full target row window into `v`), re-arming `OverscanFill::Deferred` so the remaining
/// overscan hydrates via `virtual_fill`. Fails closed when the returning commit forbids deferral,
/// the partial range extends past the target window, or the visible viewport is uncovered.
#[allow(clippy::too_many_arguments)]
fn try_match_deferred_parked(
    v: &mut crate::el::virtual_list::VirtualList,
    meta: &crate::runtime::memo_reuse::ParkedVirtualMeta,
    list_offset: f64,
    list_pinned: bool,
    held: bool,
    snap_range: &std::ops::Range<usize>,
    force_all: bool,
    has_seed_scroll: bool,
    tx: &super::Tx,
) -> bool {
    let Some(parked_rows) = &meta.deferred_row_range else { return false; };
    if force_all
        || v.fill_mode() == crate::el::VirtualFill::Eager
        || tx.cold.as_deref().is_some_and(|c| c.full_virtual_window)
        || v.has_unhydrated_prefix()
        || v.keeps_all_mounted()
        || (!list_pinned
            && (v.no_anchor || held)
            && tx.commit.lands()
            && v.fill_mode() != crate::el::VirtualFill::Lazy)
        || !v.viewport.is_finite()
        || v.viewport <= 0.0
    {
        return false;
    }
    let full_rows = v.mounted_row_range();
    let row_count = v.row_count();
    if parked_rows.start > parked_rows.end
        || parked_rows.end > row_count
        || parked_rows.start < full_rows.start
        || parked_rows.end > full_rows.end
        || (list_pinned && parked_rows.end != row_count)
    {
        return false;
    }
    v.place(parked_rows.clone());
    v.hold(list_offset, list_pinned);
    if held && !has_seed_scroll {
        v.anchor = None;
        v.anchor_offset = None;
    }
    let lazy_ok = v.fill_mode() != crate::el::VirtualFill::Lazy
        || (!has_seed_scroll && v.range == *snap_range);
    if !lazy_ok
        || v.viewport_uncovered(list_offset, list_pinned)
        || crate::el::virtual_list::Mounted::of(v) != meta.mounted
    {
        return false;
    }
    v.set_overscan_fill(crate::el::virtual_list::OverscanFill::Deferred {
        pinned: list_pinned,
    });
    true
}

#[allow(clippy::too_many_arguments)]
fn probe_parked_list(
    m: &mut super::Measurement<'_>, list_el: &super::El, list_path: &str, estimate: f32,
    scroll: super::AxisScrollCtx<'_>, el_bound_w: f32, list_group: Option<&str>,
    tx: &super::Tx, force_all: bool, flow: crate::el::Flow,
    meta: &crate::runtime::memo_reuse::ParkedVirtualMeta, meta_idx: usize,
) -> Result<ParkedProbe, Option<super::Window>> {
    let has_anchored = tx.cold().is_some_and(|c| {
        c.scroll_offsets.iter().any(|r| r.anchor != crate::runtime::ScrollKeyAnchor::None)
    });
    if m.virtuals.contains_key(list_path)
        || m.windowed.contains_key(list_path)
        || list_el.cold.focus.reveal_selected
        || m.scroll_requests.owns(&meta.scroll_path)
        || m.scroll_requests.owns_anchor(&meta.scroll_path)
        || tx.cold().is_some_and(|c| {
            c.scroll_affects_path_ignoring_anchored(&meta.scroll_path)
                || (meta.scroll_path.as_ref() != list_path
                    && c.scroll_affects_path_ignoring_anchored(list_path))
        })
        || (has_anchored
            && (m.parked_scroll_seed.is_some()
                || scroll.y.is_none()
                || meta.horizontal
                || meta.grid_cols != 0
                || tx.commit.pins_bottom()))
        || meta.group_path.as_deref() != list_group
        || !meta.row_reads.hold()
    {
        return Err(None);
    }
    let Some(rows) = list_el.cold.virtual_rows.clone() else { return Err(None); };
    if meta.deps_gen != rows.deps.as_ref().map(crate::memo::deferred::Deferred::generation) {
        return Err(None);
    }
    let w = m.window(list_el, list_path, estimate, scroll, el_bound_w, tx, force_all, flow);
    if !w.same { return Err(Some(w)); }
    let prev_scroll = m.committed_node(meta.scroll_path.as_ref());
    let Some(v) = m.virtuals.get_mut(list_path) else { return Err(Some(w)); };
    if !v.is_restored_pending() || v.scroll_path.as_str() != meta.scroll_path.as_ref() || v.horizontal != meta.horizontal
        || v.grid_cols != meta.grid_cols || v.reveal_selected.is_some()
    {
        return Err(Some(w));
    }
    let old_scroll = m.path_ids.get(v.scroll_path.as_str()).and_then(|id| m.scrolls.get(id));
    let kept = m.scroll_requests.keeps().any(|k| k.viewport == v.scroll_path);
    let pinned = !v.horizontal && scroll.y.is_some_and(|s| s.sticky)
        && (tx.commit.pins_bottom() || (!kept && old_scroll.is_none_or(|s| s.pinned())));
    let raw_offset = if v.horizontal { old_scroll.map_or(0.0, |s| s.x.offset) } else { old_scroll.map_or(0.0, |s| s.offset) };
    if !raw_offset.is_finite() { return Err(Some(w)); }
    let enclosing = scroll.y.map_or(eg::EnclosingGrowth::Empty, |s| s.enclosing_growth);
    let seed_scroll = if has_anchored {
        if old_scroll.is_some() || prev_scroll.is_some() || !enclosing.is_empty() { return Err(Some(w)); }
        let live_nodes = &m.nodes[..m.memo.present_len.min(m.nodes.len())];
        let Some(seeded) = anchored_parked_scroll(v, meta, tx, live_nodes, m.env.scale) else {
            return Err(Some(w));
        };
        Some(seeded)
    } else {
        None
    };
    let anchor = v.anchor.clone();
    let snap = NestedSnapshot::capture(list_path.to_owned(), None, raw_offset, pinned, v, anchor);
    let (list_offset, list_pinned) = if let Some(raw_to) = seed_scroll {
        ((raw_to - meta.top).max(0.0), false)
    } else {
        let prior_list_extent = v.extent();
        eg::locate_prelayout(
            enclosing, list_path, None, prev_scroll, prior_list_extent, m.pass.trusts_estimates(),
            m.nodes, crate::runtime::types::NodeGeom::prev(m.layout, m.prev_overrides, m.exiting_boxes, m.hidden_boxes, m.prev_origins), m.path_ids, m.node_index, m.motion, m.virtuals, raw_offset, pinned,
            tx, m.commits == 0, m.reduced_motion, m.viewport,
        )
    };
    let v = m.virtuals.get_mut(list_path).expect("probed parked list");
    v.select_with(list_offset, list_pinned, crate::el::virtual_list::SelectBudget::None, m.committing);
    let clear_anchor = pinned && seed_scroll.is_none();
    if clear_anchor { v.anchor = None; v.anchor_offset = None; }
    let exact_match = crate::el::virtual_list::Mounted::of(v) == meta.mounted
        && !v.has_deferred_overscan_fill();
    let deferred_match = !exact_match
        && try_match_deferred_parked(
            v, meta, list_offset, list_pinned, pinned, &snap.range, force_all,
            seed_scroll.is_some(), tx,
        );
    let ok = (exact_match || deferred_match)
        && v.mounted_indices()
            .map(|i| v.keys[i].as_str())
            .eq(meta.mounted_keys.iter().map(AsRef::as_ref))
        && !has_offscreen_focus(v, list_path, m.focused)
        && !has_offscreen_pin(v);
    if !ok {
        snap.restore(v);
        return Err(Some(w));
    }
    let viewport = v.viewport;
    Ok(ParkedProbe { path: list_path.to_owned(), window: w, snap, meta_idx, rows, seed_scroll, raw_offset, held: pinned, viewport })
}

fn finalize_parked_probes(
    m: &mut super::Measurement<'_>,
    probes: Vec<ParkedProbe>,
    nested: Vec<ParkedNestedProbe>,
    metas: &[crate::runtime::memo_reuse::ParkedVirtualMeta],
    env: crate::el::virtual_list::VirtualParkEnv,
) {
    let commits = m.commits;
    let mut tags = Vec::new();
    for probe in probes {
        let meta = &metas[probe.meta_idx];
        let v = m.virtuals.get_mut(&probe.path).expect("probed parked list");
        v.mounted = Some(meta.mounted.clone());
        v.row_reads = meta.row_reads.clone();
        v.selection.scope = meta.selection_scope.clone();
        v.selection.pins.set_source(crate::runtime::selectable::virtual_selection::Source::Rebuild(probe.rows));
        let quiet: Vec<bool> = v.mounted_indices().map(|i| v.mounts_quietly(i, commits)).collect();
        v.row_reads.replay();
        tags.extend(v.mounted_indices().map(|i| crate::memo::virtual_row_tag(&probe.path, &v.keys[i])));
        m.kept_lists.push((probe.path, quiet));
        if let Some(raw_to) = probe.seed_scroll {
            m.parked_scroll_seed = Some(Box::new(super::ParkedScrollSeed {
                scroll_path: meta.scroll_path.clone(),
                list_path: meta.path.clone(),
                raw_to,
                top: meta.top,
            }));
        }
    }
    if !nested.is_empty() {
        cold::finalize_parked_nested(m, nested, metas, env, &mut tags);
    }
    crate::memo::keep_rows(tags.into_iter());
}

fn parked_keep_eligible(m: &super::Measurement<'_>, path: &str, tx: &super::Tx, in_secure: bool) -> bool {
    m.committing && !tx.relayout && !in_secure
        && (m.virtual_items.is_empty()
            || !m.virtual_items.keys().any(|k| k == path || is_descendant_path(k, path)))
}

/// Fail-closed warm verification for a parked `HAS_VIRTUAL` `region` memo.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn keeps_parked_windows(
    m: &mut super::Measurement<'_>, el: &super::El, built: &crate::memo::Built, path: &str,
    scroll: super::AxisScrollCtx<'_>, tx: &super::Tx, force_all: bool,
    bounds_xy: (f32, f32), group: Option<&str>, parent_flow: crate::el::Flow, in_secure: bool,
) -> bool {
    if !parked_keep_eligible(m, path, tx, in_secure) { return false; }
    if crate::memo::is_dead_built_id(built.id) { return false; }
    let Some(metas) = m.memo_reuse.parked.virtuals_for(crate::runtime::memo_reuse::ParkedKey::Memo(built.id)) else { return false; };
    let env = park_env(m);
    if metas.iter().any(|meta| meta.measured_env != env) { return false; }
    let mut lists = Vec::new();
    if !super::windowed_lists(el, path, scroll, bounds_xy, group, parent_flow, &mut lists)
        || metas.len() < lists.len()
        || lists.iter().any(|(p, ..)| m.windowed.contains_key(p))
    {
        return false;
    }
    let mut nested_indices = Vec::new();
    if metas.len() > lists.len() {
        for (mi, meta) in metas.iter().enumerate() {
            if lists.iter().any(|(lp, ..)| lp == meta.path.as_ref()) {
                continue;
            }
            let Some(owner) = lists
                .iter()
                .enumerate()
                .filter(|(_, (lp, ..))| is_descendant_path(meta.path.as_ref(), lp))
                .max_by_key(|(_, (lp, ..))| lp.len())
                .map(|(i, _)| i)
            else {
                return false;
            };
            nested_indices.push((mi, owner));
        }
        if nested_indices.len() + lists.len() != metas.len() {
            return false;
        }
        if nested_indices.len() > 1 {
            rune_core::sort::small_sort_unstable_by(&mut nested_indices, |a, b| {
                let (pa, pb) = (metas[a.0].path.as_ref(), metas[b.0].path.as_ref());
                pa.len().cmp(&pb.len()).then_with(|| pa.cmp(pb)).is_lt()
            });
        }
    }
    let has_nested = !nested_indices.is_empty();
    let mut probes = Vec::with_capacity(lists.len());
    let mut outer_ctx = Vec::with_capacity(if has_nested { lists.len() } else { 0 });
    for (list_path, list_el, list_scroll, list_bound_w, list_group, list_flow) in lists {
        let Some(estimate) = list_el.cold.virtual_estimate else {
            rollback_parked_probes(m, probes);
            return false;
        };
        let Some(meta_idx) = metas.iter().position(|meta| meta.path.as_ref() == list_path) else {
            rollback_parked_probes(m, probes);
            return false;
        };
        match probe_parked_list(m, list_el, &list_path, estimate, list_scroll.as_ref(), list_bound_w, list_group.as_deref(), tx, force_all, list_flow, &metas[meta_idx], meta_idx) {
            Ok(probe) => {
                probes.push(probe);
                if has_nested { outer_ctx.push((list_scroll, list_group)); }
            }
            Err(maybe_w) => {
                if let Some(w) = maybe_w { m.windowed.insert(list_path, w); }
                rollback_parked_probes(m, probes);
                return false;
            }
        }
    }
    if (probes.len() > 1 || has_nested) && probes.iter().any(|p| p.seed_scroll.is_some()) {
        rollback_parked_probes(m, probes);
        return false;
    }
    let mut nested_probes = Vec::with_capacity(nested_indices.len());
    for (mi, owner) in nested_indices {
        let (ref osc, ref og) = outer_ctx[owner];
        let input = cold::ParkedNestedInput {
            meta: &metas[mi], meta_idx: mi, outer: &probes[owner],
            outer_meta: &metas[probes[owner].meta_idx], outer_scroll: osc.as_ref(), outer_group: og.as_deref(),
        };
        let Some(np) = cold::probe_parked_nested(m, input, env, tx, force_all) else {
            cold::rollback_parked_nested(m, nested_probes);
            rollback_parked_probes(m, probes);
            return false;
        };
        nested_probes.push(np);
    }
    finalize_parked_probes(m, probes, nested_probes, &metas, env);
    true
}

/// Fail-closed warm verification for a single parked `virtual_rows` list (`FlatTarget::List`).
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn keeps_parked_list_window(
    m: &mut super::Measurement<'_>, el: &mut super::El, rows_id: std::num::NonZeroU64,
    path: &str, estimate: f32, scroll: super::AxisScrollCtx<'_>, el_bound_w: f32,
    tx: &super::Tx, force_all: bool, group: Option<&str>, flow: crate::el::Flow, in_secure: bool,
) -> bool {
    if !parked_keep_eligible(m, path, tx, in_secure) { return false; }
    let Some(metas) = m.memo_reuse.parked.virtuals_for(crate::runtime::memo_reuse::ParkedKey::List(rows_id.get())) else { return false; };
    let env = park_env(m);
    if metas.iter().any(|meta| meta.measured_env != env) { return false; }
    let Some(outer_mi) = metas.iter().position(|meta| meta.path.as_ref() == path) else { return false; };
    let mut nested_indices = Vec::new();
    if metas.len() > 1 {
        for (mi, meta) in metas.iter().enumerate() {
            if mi == outer_mi { continue; }
            if !is_descendant_path(meta.path.as_ref(), path) { return false; }
            nested_indices.push(mi);
        }
        if nested_indices.len() > 1 {
            rune_core::sort::small_sort_unstable_by(&mut nested_indices, |&a, &b| {
                let (pa, pb) = (metas[a].path.as_ref(), metas[b].path.as_ref());
                pa.len().cmp(&pb.len()).then_with(|| pa.cmp(pb)).is_lt()
            });
        }
    }
    let list_group = if el.flags.has(crate::el::ElFlags::SELECTION_GROUP) { Some(path) } else { group };
    match probe_parked_list(m, el, path, estimate, scroll, el_bound_w, list_group, tx, force_all, flow, &metas[outer_mi], outer_mi) {
        Ok(probe) => {
            let mut nested_probes = Vec::with_capacity(nested_indices.len());
            for mi in nested_indices {
                let input = cold::ParkedNestedInput {
                    meta: &metas[mi], meta_idx: mi, outer: &probe,
                    outer_meta: &metas[outer_mi], outer_scroll: scroll, outer_group: list_group,
                };
                let Some(np) = cold::probe_parked_nested(m, input, env, tx, force_all) else {
                    cold::rollback_parked_nested(m, nested_probes);
                    rollback_parked_probes(m, vec![probe]);
                    return false;
                };
                nested_probes.push(np);
            }
            finalize_parked_probes(m, vec![probe], nested_probes, &metas, env);
            el.cold_mut().virtual_flat = crate::el::VirtualFlat::Reuse(rows_id);
            true
        }
        Err(maybe_w) => {
            if let Some(w) = maybe_w { m.windowed.insert(path.to_owned(), w); }
            false
        }
    }
}
