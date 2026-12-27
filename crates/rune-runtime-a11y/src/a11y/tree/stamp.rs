//! Cheap `O(1)` / watched-node stamp hashing used by `tree::update_core` and `tree::urgent` to
//! short-circuit unchanged accessibility turns with zero heap allocations.

#![cfg_attr(not(feature = "text-edit"), allow(dead_code))]

use std::ops::Range;

use super::super::text;
use super::{hash_str, mix, scroll};
use crate::runtime::Node;
use crate::runtime::motion::live_latch::range_value_tag;
use crate::a11y_ext::{SemanticHostA11yExt, SemanticViewA11yExt};
use crate::runtime::semantic::{SemanticHost, SemanticView};

#[inline]
fn resolve_urgent(base: u64, range: u64, base_delta: u64, cur_delta: u64) -> u64 {
    mix(base, range.wrapping_add(cur_delta.wrapping_sub(base_delta)))
}

/// What a tree update read last time: when none of it moved, nothing it builds can have.
#[derive(Clone, Debug, PartialEq, Default)]
#[doc(hidden)] pub struct Stamp {
    #[doc(hidden)] pub commits: u64,
    #[doc(hidden)] pub nodes_gen: u64,
    #[doc(hidden)] pub exiting_len: usize,
    #[doc(hidden)] pub presence_gen: u64,
    #[doc(hidden)] pub live_texts: u64,
    #[doc(hidden)] pub live_paint_texts: u64,
    #[doc(hidden)] pub live_layout: u64,
    #[doc(hidden)] pub scrolls: u64,
    #[doc(hidden)] pub clip_geometry: Option<u64>,
    #[doc(hidden)] pub text_fills: u64,
    #[doc(hidden)] pub text_settled: u64,
    #[doc(hidden)] pub focus: u64,
    #[doc(hidden)] pub modal: u64,
    #[doc(hidden)] pub caret_sel: u64,
    #[doc(hidden)] pub input_edit: u64,
    #[doc(hidden)] pub urgent_props: u64,
    #[doc(hidden)] pub semantic_content: u64,
    #[doc(hidden)] pub animating: bool,
    #[doc(hidden)] pub viewport: (u32, u32, u32),
    #[doc(hidden)] pub name: u64,
    #[doc(hidden)] pub tooltip: u64,
    #[doc(hidden)] pub announced: u32,
    #[doc(hidden)] pub spell_rev: u64,
    #[doc(hidden)] pub spell_pause: u64,
    #[doc(hidden)] pub expand_static_text_runs: bool,
}

impl Stamp {
    /// True when every accessibility-visible stamp field matches except `animating`.
    #[inline]
    #[doc(hidden)] pub fn matches_ignoring_animating(&self, other: &Self) -> bool {
        Self { animating: other.animating, ..self.clone() } == *other
    }
}

/// Reference full-tree signature of every node's drawn bounds, scale, zero-opacity visibility, and
/// exiting state (replaced in production by O(1) `PaintState::drawn_gen` + `Stamp::{nodes_gen, exiting_len}`).
#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn drawn_geometry_sig(view: SemanticView<'_>) -> u64 {
    let drawn_len = view.drawn().len();
    let drawn_scale = view.drawn_scale();
    let has_exiting = view.has_exiting();
    let mut h = mix(drawn_len as u64, u64::from(has_exiting));
    let mut seen = 0usize;
    crate::a11y::for_each_preorder_all(view, |i| {
        if seen >= drawn_len || i >= drawn_len { return; }
        seen += 1;
        let (n, d) = (view.node(i), view.drawn_at(i));
        let xy = u64::from(d[0].to_bits()) | (u64::from(d[1].to_bits()) << 32);
        let wh = u64::from(d[2].to_bits()) | (u64::from(d[3].to_bits()) << 32);
        let scale_bits = drawn_scale.get(i).copied().unwrap_or(1.0).to_bits();
        let flags = u64::from(n.vis.opacity <= 0.01) | (u64::from(has_exiting && view.is_exiting(n.id)) << 1);
        h = mix(mix(mix(h, xy), wh), u64::from(scale_bits) ^ (flags << 32));
    });
    h
}

/// Identifies the node slice `A11yTree::stamp_nodes` and cached `El::a11y_clip` ranges were
/// collected from.
#[derive(Clone, Copy, PartialEq, Eq)]
struct StampKeyId {
    #[doc(hidden)] pub commits: u64,
    #[doc(hidden)] pub nodes_gen: u64,
    live_paint_texts: u64,
    live_layout: u64,
    #[doc(hidden)] pub len: usize,
    at: usize,
}

/// Commit/text/node-slice key for urgent/semantic hashing (decoupled from `live_layout` and `RangeValue`).
#[derive(Clone, Copy, PartialEq, Eq)]
#[doc(hidden)] pub struct UrgentPropsKey {
    #[doc(hidden)] pub commits: u64,
    #[doc(hidden)] pub nodes_gen: u64,
    live_paint_texts: u64,
    #[doc(hidden)] pub len: usize,
    at: usize,
}

/// Cached node-slice identity and top-level `El::a11y_clip` preorder subtree ranges for [`compute`].
#[doc(hidden)] pub struct StampKey {
    id: StampKeyId,
    /// Disjoint ascending preorder ranges `root..end` for top-level `El::a11y_clip` subtrees.
    #[doc(hidden)] pub clip_ranges: Vec<Range<usize>>,
    urgent_key: UrgentPropsKey,
    /// Cached base urgent-props hash (excluding `Range::value`, which folds via `urgent_range`).
    #[doc(hidden)] pub urgent_props: u64,
    urgent_range: u64,
    urgent_range_delta: u64,
    #[doc(hidden)] pub semantic_content: u64,
}

#[cfg(any(test, feature = "test-helpers"))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct StampStats {
    #[doc(hidden)] pub cache_hit: bool,
    #[doc(hidden)] pub stamp_scan_nodes: usize,
    #[doc(hidden)] pub clip_scan_nodes: usize,
    #[doc(hidden)] pub clip_ranges_count: usize,
    #[doc(hidden)] pub urgent_recomputed: bool,
}

#[cfg(any(test, feature = "test-helpers"))]
rune_core::tls::thread_local! {
    static LAST_STAMP_STATS: std::cell::Cell<StampStats> = const {
        std::cell::Cell::new(StampStats {
            cache_hit: false,
            stamp_scan_nodes: 0,
            clip_scan_nodes: 0,
            clip_ranges_count: 0,
            urgent_recomputed: false,
        })
    };
    static LAST_CLIP_SCAN_NODES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn last_stamp_stats() -> StampStats {
    LAST_STAMP_STATS.get()
}

/// Compact signature of node-authored urgent accessibility states (`El::a11y_focused`,
/// `El::a11y_modal`, active live regions from `El::live_region` or implicit live roles such as
/// `alert`/`status`/`log`, and interactive control state/value properties: `expanded`, `checked`,
/// `selected`/`a11y_selected`, `disabled`, `a11y_value`, slider/numeric `range`,
/// `active_descendant`, `aria-current`, `busy`, `invalid`, `required`, `multiselectable`) so
/// commits updating interactive controls or live regions flush immediately (0 ms) even during
/// active motion or background poll bursts.
#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn urgent_a11y_props_hash(view: SemanticView<'_>) -> u64 {
    let (mut h, mut range_h) = (0u64, 0u64);
    crate::a11y::for_each_preorder_all(view, |idx| {
        fold_urgent_a11y_prop(view, idx, view.node(idx), &mut h, &mut range_h, &mut |j| {
            super::own_content_print(view.node(j))
        });
    });
    mix(h, range_h)
}

/// Compact signature of node topology, roles, visibility, and accessible labels/text (deliberately
/// excluding layout bounds and non-zero visual styles) so discrete `CommitWhy::INPUT` semantic
/// changes flush at 0 ms while geometry-only drag/hover commits stay deferred during active motion.
#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn semantic_content_hash(view: SemanticView<'_>) -> u64 {
    let mut h = 0u64;
    crate::a11y::for_each_preorder_all(view, |idx| {
        let n = view.node(idx);
        fold_semantic_content(n, super::own_content_print(n), &mut h);
    });
    h
}

/// Computes `(urgent_props, semantic_content)` in one pass, reusing `A11yTree::urgent_cache`,
/// `A11yTree::stamp_key`, and cached `WalkCache::cached_own_content` across clean `A11yDeltaTracker` slots so
/// `dirty_state_for_turn` and `stamp::compute` never scan or hash the tree twice on the same turn.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub fn urgent_and_semantic_hashes(view: SemanticView<'_>) -> (u64, u64) {
    let range_delta = view.live_range_hash_delta();
    let key = UrgentPropsKey {
        commits: view.commits(),
        nodes_gen: view.nodes_gen(),
        live_paint_texts: view.live_paint_text_gen(),
        len: view.live_len(),
        at: view.storage_ptr(),
    };
    if let Some(tree) = view.a11y() {
        if let Some((cached_key, u, r, rd, s)) = tree.urgent_cache.get()
            && cached_key == key
        {
            return (resolve_urgent(u, r, rd, range_delta), s);
        }
        if let Some(sk) = tree.stamp_key.as_ref()
            && sk.urgent_key == key
        {
            tree.urgent_cache.set(Some((key, sk.urgent_props, sk.urgent_range, sk.urgent_range_delta, sk.semantic_content)));
            return (resolve_urgent(sk.urgent_props, sk.urgent_range, sk.urgent_range_delta, range_delta), sk.semantic_content);
        }
        let dirty_guard = tree.cache.prepare_stamp_dirty(view);
        let dirty = dirty_guard.as_deref();
        let (mut urgent_h, mut range_h, mut semantic_h) = (0u64, 0u64, 0u64);
        crate::a11y::for_each_preorder_all(view, |idx| {
            let n = view.node(idx);
            let own = dirty
                .and_then(|d| tree.cache.cached_own_content(idx, n, d))
                .unwrap_or_else(|| super::own_content_print(n));
            fold_urgent_a11y_prop(view, idx, n, &mut urgent_h, &mut range_h, &mut |j| {
                if j == idx { own } else {
                    let nj = view.node(j);
                    dirty
                        .and_then(|d| tree.cache.cached_own_content(j, nj, d))
                        .unwrap_or_else(|| super::own_content_print(nj))
                }
            });
            fold_semantic_content(n, own, &mut semantic_h);
        });
        tree.urgent_cache.set(Some((key, urgent_h, range_h, range_delta, semantic_h)));
        return (mix(urgent_h, range_h), semantic_h);
    }
    let (mut urgent_h, mut range_h, mut semantic_h) = (0u64, 0u64, 0u64);
    crate::a11y::for_each_preorder_all(view, |idx| {
        let n = view.node(idx);
        let own = super::own_content_print(n);
        fold_urgent_a11y_prop(view, idx, n, &mut urgent_h, &mut range_h, &mut |j| {
            if j == idx { own } else { super::own_content_print(view.node(j)) }
        });
        fold_semantic_content(n, own, &mut semantic_h);
    });
    (mix(urgent_h, range_h), semantic_h)
}

#[inline]
fn fold_semantic_content(n: &Node, own: u64, h: &mut u64) {
    let vis_flags = u64::from(n.hidden())
        | (u64::from(n.a11y.hidden) << 1)
        | (u64::from(n.vis.opacity <= 0.01) << 2)
        | (u64::from(n.inert()) << 3);
    let role_h = hash_str(n.role());
    *h = mix(mix(mix(*h, n.id.0), role_h ^ (vis_flags << 60)), own);
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn fold_urgent_a11y_prop(
    view: SemanticView<'_>,
    idx: usize,
    n: &Node,
    h: &mut u64,
    range_h: &mut u64,
    own_at: &mut dyn FnMut(usize) -> u64,
) {
        let more = n.a11y.more.as_deref();
        let (
            proxy_focused,
            proxy_modal,
            proxy_selected,
            has_value,
            has_range,
            has_active,
            has_current,
            busy,
            invalid,
            required,
            multiselectable,
            disabled_pressable,
        ) = more.map_or(
            (false, false, None, false, false, false, false, false, false, false, false, false),
            |m| {
                (
                    m.proxy.focused,
                    m.proxy.modal,
                    m.proxy.selected,
                    m.value.is_some(),
                    m.range.is_some(),
                    m.active.is_some(),
                    m.current.is_some(),
                    m.busy(),
                    m.invalid(),
                    m.required(),
                    m.multiselectable(),
                    m.disabled_pressable(),
                )
            },
        );
        let live = n
            .a11y
            .live
            .or_else(|| super::super::roles::default_live(n.role()))
            .filter(|&l| l != crate::LiveRegion::Off);
        let has_interactive_state = n.a11y.expanded.is_some()
            || n.a11y.checked.is_some()
            || n.focus.selected
            || n.a11y.disabled
            || proxy_selected.is_some()
            || has_value
            || has_range
            || has_active
            || has_current
            || busy
            || invalid
            || required
            || multiselectable
            || disabled_pressable;
        if !proxy_focused && !proxy_modal && live.is_none() && !has_interactive_state {
            return;
        }
        let live_bits = match live {
            None | Some(crate::LiveRegion::Off) => 0u64,
            Some(crate::LiveRegion::Polite) => 1 << 2,
            Some(crate::LiveRegion::Assertive) => 2 << 2,
        };
        let exp_bits = match n.a11y.expanded {
            None => 0u64,
            Some(false) => 1 << 4,
            Some(true) => 2 << 4,
        };
        let chk_bits = match n.a11y.checked {
            None => 0u64,
            Some(crate::el::Checked::False) => 1 << 6,
            Some(crate::el::Checked::True) => 2 << 6,
            Some(crate::el::Checked::Mixed) => 3 << 6,
        };
        let psel_bits = match proxy_selected {
            None => 0u64,
            Some(false) => 1 << 8,
            Some(true) => 2 << 8,
        };
        let flags = u64::from(proxy_focused)
            | (u64::from(proxy_modal) << 1)
            | live_bits
            | exp_bits
            | chk_bits
            | psel_bits
            | (u64::from(n.focus.selected) << 10)
            | (u64::from(n.a11y.disabled) << 11)
            | (u64::from(busy) << 12)
            | (u64::from(invalid) << 13)
            | (u64::from(required) << 14)
            | (u64::from(multiselectable) << 15)
            | (u64::from(disabled_pressable) << 16);
        *h = mix(mix(*h, n.id.0), flags);
        if let Some(m) = more {
            if let Some(v) = m.value.as_deref() {
                *h = mix(*h, hash_str(v));
            }
            if let Some(r) = m.range {
                *h = mix(mix(*h, r.min.to_bits()), r.max.to_bits());
                *range_h = range_h.wrapping_add(range_value_tag(n.id.0, r.value));
            }
            if let Some(a) = m.active.as_deref() {
                *h = mix(*h, hash_str(a));
            }
            if let Some(c) = m.current {
                let c_tag = match c {
                    crate::Current::Page => 1u64,
                    crate::Current::Step => 2,
                    crate::Current::Location => 3,
                    crate::Current::Date => 4,
                    crate::Current::Time => 5,
                    crate::Current::True => 6,
                };
                *h = mix(*h, c_tag);
            }
        }
        if live.is_some() {
            if view.topo_is_synced() {
                let rp = view.is_present(idx);
                let mut cur = view.walk_preorder_skip(idx);
                while let Some(j) = cur.next() {
                    if rp && view.is_slot_exiting(j) { cur.skip_subtree(j); continue; }
                    let own = own_at(j);
                    if own != 0 { *h = mix(*h, own); }
                }
            } else {
                let (slot_cap, rp) = (view.slot_cap(), view.is_present(idx));
                let mut j = idx;
                while j < slot_cap {
                    if !view.is_alive(j) { j += 1; continue; }
                    if j > idx && ((rp && !view.is_present(j)) || !view.contains_descendant(idx, j)) {
                        break;
                    }
                    let own = own_at(j);
                    if own != 0 { *h = mix(*h, own); }
                    j += 1;
                }
            }
        }
}

#[inline]
#[doc(hidden)] pub fn focus_hash(view: SemanticView<'_>) -> u64 {
    view.focus_path().map_or(0, hash_str) ^ view.link_focus().map_or(0, |k| k as u64 + 1) << 48
}

/// Compact O(1) hash of the focused editable input's text, caret, selection, affinity, and
/// IME preedit so typing or moving the caret/selection inside a `TextInput` / `TextArea`
/// flushes immediately (0 ms) even while layout or spring animations run.
#[inline]
#[doc(hidden)] pub fn focused_input_hash(view: SemanticView<'_>) -> u64 {
    crate::runtime::hooks::a11y_focused_input_hash(view)
}

#[doc(hidden)] pub fn focused_input_hash_impl(view: SemanticView<'_>) -> u64 {
    let Some(i) = view.focused_index() else {
        return 0;
    };
    let n = view.node(i);
    let Some(input) = n.input.as_deref() else {
        return 0;
    };
    let e = &input.edit;
    let mut h = mix(mix(n.id.0, n.text_epoch()), e.anchor as u64);
    h = mix(h, e.focus as u64);
    h = mix(h, u64::from(e.affinity == rune_core::Affinity::Upstream));
    h = mix(h, e.text.len() as u64);
    if !e.is_secure() && e.text.len() <= 4096 {
        h = mix(h, hash_str(&e.text));
    }
    if let Some((pre, cursor)) = e.preedit() {
        h = mix(h, hash_str(pre));
        if let Some((a, b)) = cursor {
            h = mix(mix(h, a as u64), b as u64);
        }
    }
    if let Some(tl) = n.text_layout() {
        h = mix(h, tl.address() as u64);
    }
    h
}

#[inline]
#[doc(hidden)] pub fn caret_sel_hash(view: SemanticView<'_>) -> u64 {
    let sel = view
        .caret_browse_endpoints()
        .or_else(|| view.selection_group_endpoints())
        .map_or(0, |(h, ai, a, fi, f)| {
        let row = text::caret_active_descendant(view, h).map_or(0, |r| view.node(r).id.0);
        mix(mix(mix(mix(mix(view.node(h).id.0, view.node(ai).id.0), a as u64), view.node(fi).id.0), f as u64), row)
    });
    // Fold static-run expansion mode so `tree::urgent_non_commit` flushes toggles immediately.
    if view.a11y_expand_static_text_runs() { sel } else { sel ^ 0x9E37_79B9_7F4A_7C15 }
}

/// Drawn boxes and ancestor scroll shifts inside cached top-level `El::a11y_clip` subtree ranges,
/// so paint-only movement (e.g. `Live<[f32; 2]>`) refreshes clipped bounds without scanning
/// unrelated nodes. `None` without a viewport.
#[inline]
fn fold_clip_node(view: SemanticView<'_>, drawn_scale: &[f32], root: usize, i: usize, geom: &mut Option<u64>) {
    let h = geom.get_or_insert(0);
    for v in view.drawn_at(i).into_iter().chain(std::iter::once(drawn_scale.get(i).copied().unwrap_or(1.0))) {
        *h = mix(*h, u64::from(v.to_bits()));
    }
    // Outside the viewport, only its ancestors' scroll transforms affect its clip.
    let ancestors = std::iter::successors(Some(i), |&p| if i == root { view.node(p).parent() } else { None });
    for v in ancestors.filter_map(|p| scroll::scroll_shift(view, p)).flatten() {
        *h = mix(*h, v.to_bits());
    }
}

#[doc(hidden)] pub fn clip_geometry_ranges(view: SemanticView<'_>, ranges: &[Range<usize>]) -> Option<u64> {
    #[cfg(any(test, feature = "test-helpers"))]
    let mut scanned = 0usize;
    if ranges.is_empty() {
        #[cfg(any(test, feature = "test-helpers"))]
        LAST_CLIP_SCAN_NODES.set(0);
        return None;
    }
    let (drawn_scale, synced, mut geom) = (view.drawn_scale(), view.topo_is_synced(), None);
    for range in ranges {
        if range.is_empty() { continue; }
        let root = range.start;
        if synced {
            let rp = view.is_present(root);
            let mut cur = view.walk_preorder_skip(root);
            while let Some(i) = cur.next() {
                if rp && view.is_slot_exiting(i) { cur.skip_subtree(i); continue; }
                #[cfg(any(test, feature = "test-helpers"))] { scanned += 1; }
                fold_clip_node(view, drawn_scale, root, i, &mut geom);
            }
        } else {
            for i in root..range.end {
                if !view.is_alive(i) { continue; }
                #[cfg(any(test, feature = "test-helpers"))] { scanned += 1; }
                fold_clip_node(view, drawn_scale, root, i, &mut geom);
            }
        }
    }
    #[cfg(any(test, feature = "test-helpers"))]
    LAST_CLIP_SCAN_NODES.set(scanned);
    geom
}

/// Reference full-tree `clip_geometry` scan used in tests to verify bit-exact parity of the
/// cached `El::a11y_clip` range scan.
#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn clip_geometry_full(view: SemanticView<'_>) -> Option<u64> {
    let (drawn_scale, mut clip_root, mut geom) = (view.drawn_scale(), None, None);
    crate::a11y::for_each_preorder_all(view, |i| {
        let n = view.node(i);
        if clip_root.is_some_and(|root| {
            (view.is_present(root) && view.is_slot_exiting(i)) || !view.contains_descendant(root, i)
        }) {
            clip_root = None;
        }
        if clip_root.is_none() && n.a11y.more.as_deref().is_some_and(|m| m.proxy.clip) {
            clip_root = Some(i);
        }
        if let Some(root) = clip_root {
            fold_clip_node(view, drawn_scale, root, i, &mut geom);
        }
    });
    geom
}

/// Computes the current frame's accessibility stamp while reusing `A11yTree::stamp_nodes` and
/// cached top-level `El::a11y_clip` subtree ranges across steady-state turns (zero heap
/// allocations when `stamp_key` holds).
#[doc(hidden)] pub fn compute(host: &mut SemanticHost<'_>) -> Stamp {
    let (scrolls, key_id, range_delta) = {
        let view = host.view();
        let mut scrolls = 0u64;
        for (id, s) in view.scrolls() {
            scrolls = scrolls.wrapping_add(
                id.0.wrapping_mul(0x9E37_79B9_7F4A_7C15)
                    ^ (s.drawn_x.to_bits() as u64).rotate_left(32)
                    ^ s.drawn.y().to_bits(),
            );
        }
        let key_id = StampKeyId {
            commits: view.commits(),
            nodes_gen: view.nodes_gen(),
            live_paint_texts: view.live_paint_text_gen(),
            live_layout: view.live_layout_gen(),
            len: view.live_len(),
            at: view.storage_ptr(),
        };
        (scrolls, key_id, view.live_range_hash_delta())
    };
    #[cfg(any(test, feature = "test-helpers"))]
    let mut stats = StampStats::default();
    let hit = {
        let view = host.view();
        view.a11y().and_then(|tree| {
            let k = tree.stamp_key.as_ref().filter(|k| k.id == key_id)?;
            let (drawn, drawn_scale, mut fills, mut settled) = (view.drawn(), view.drawn_scale(), 0u64, 0u64);
            #[cfg(any(test, feature = "test-helpers"))]
            { stats.cache_hit = true; stats.stamp_scan_nodes = tree.stamp_nodes.len(); }
            for &idx in &tree.stamp_nodes {
                fold_stamp_node(view.node(idx), drawn, drawn_scale, idx, &mut fills, &mut settled);
            }
            Some((fills, settled, tree.has_a11y_clip, resolve_urgent(k.urgent_props, k.urgent_range, k.urgent_range_delta, range_delta), k.semantic_content))
        })
    };
    let (text_fills, text_settled, has_clip, urgent_props, semantic_content) = match hit {
        Some(res) => res,
        None => match host.a11y_mut().map(|t| (std::mem::take(&mut t.stamp_nodes), t.stamp_key.take())) {
            Some((mut stamp_nodes, prev_key)) => {
                let (res, cached) = {
                    let view = host.view();
                    let tree = view.a11y().expect("A11yTree slot just borrowed");
                    let (drawn, drawn_scale) = (view.drawn(), view.drawn_scale());
                    #[cfg(any(test, feature = "test-helpers"))]
                    { stats.stamp_scan_nodes = key_id.len; }
                    stamp_nodes.clear();
                    let urgent_key = UrgentPropsKey {
                        commits: key_id.commits, nodes_gen: key_id.nodes_gen,
                        live_paint_texts: key_id.live_paint_texts, len: key_id.len, at: key_id.at,
                    };
                    let (mut cached, recompute_urgent) = match prev_key {
                        Some(c) => { let recompute = c.urgent_key != urgent_key; (c, recompute) }
                        None => (StampKey { id: key_id, clip_ranges: Vec::new(), urgent_key, urgent_props: 0, urgent_range: 0, urgent_range_delta: 0, semantic_content: 0 }, true),
                    };
                    cached.id = key_id;
                    cached.clip_ranges.clear();
                    let cached_turn = recompute_urgent
                        .then(|| tree.urgent_cache.get().filter(|&(k, ..)| k == urgent_key))
                        .flatten();
                    let fold_urgent = recompute_urgent && cached_turn.is_none();
                    let dirty_guard = fold_urgent.then(|| tree.cache.prepare_stamp_dirty(view)).flatten();
                    let dirty = dirty_guard.as_deref();
                    let mut clip_root: Option<(usize, usize)> = None;
                    let topo_synced = view.topo_is_synced();
                    let (mut fills, mut settled) = (0u64, 0u64);
                    let (mut urgent_h, mut range_h, mut semantic_h) = (0u64, 0u64, 0u64);
                    crate::a11y::for_each_preorder_all(view, |idx| {
                        let n = view.node(idx);
                        if let Some((root, count)) = clip_root {
                            let crossed = view.is_present(root) && view.is_slot_exiting(idx);
                            if crossed || !view.contains_descendant(root, idx) {
                                let end = if topo_synced { root + count } else { idx.max(root + 1) };
                                cached.clip_ranges.push(root..end);
                                clip_root = None;
                            } else {
                                clip_root = Some((root, count + 1));
                            }
                        }
                        if clip_root.is_none() && n.a11y.more.as_deref().is_some_and(|m| m.proxy.clip) {
                            clip_root = Some((idx, 1));
                        }
                        if is_stamp_watched(n) {
                            stamp_nodes.push(idx);
                            fold_stamp_node(n, drawn, drawn_scale, idx, &mut fills, &mut settled);
                        }
                        if fold_urgent {
                            let own = dirty
                                .and_then(|d| tree.cache.cached_own_content(idx, n, d))
                                .unwrap_or_else(|| super::own_content_print(n));
                            fold_urgent_a11y_prop(view, idx, n, &mut urgent_h, &mut range_h, &mut |j| {
                                if j == idx { own } else {
                                    let nj = view.node(j);
                                    dirty
                                        .and_then(|d| tree.cache.cached_own_content(j, nj, d))
                                        .unwrap_or_else(|| super::own_content_print(nj))
                                }
                            });
                            fold_semantic_content(n, own, &mut semantic_h);
                        }
                    });
                    if let Some((root, count)) = clip_root {
                        let end = if topo_synced { root + count } else { view.slot_cap().max(root + 1) };
                        cached.clip_ranges.push(root..end);
                    }
                    let cap = (cached.clip_ranges.len().saturating_mul(2)).max(16);
                    if cached.clip_ranges.capacity() > cap { cached.clip_ranges.shrink_to(cap); }
                    let (urgent_props, semantic_content) = if let Some((_, u, r, rd, s)) = cached_turn {
                        (cached.urgent_key, cached.urgent_props, cached.urgent_range, cached.urgent_range_delta, cached.semantic_content) = (urgent_key, u, r, rd, s);
                        (resolve_urgent(u, r, rd, range_delta), s)
                    } else if recompute_urgent {
                        #[cfg(any(test, feature = "test-helpers"))]
                        { stats.urgent_recomputed = true; }
                        (cached.urgent_key, cached.urgent_props, cached.urgent_range, cached.urgent_range_delta, cached.semantic_content) = (urgent_key, urgent_h, range_h, range_delta, semantic_h);
                        tree.urgent_cache.set(Some((urgent_key, urgent_h, range_h, range_delta, semantic_h)));
                        (mix(urgent_h, range_h), semantic_h)
                    } else {
                        (resolve_urgent(cached.urgent_props, cached.urgent_range, cached.urgent_range_delta, range_delta), cached.semantic_content)
                    };
                    ((fills, settled, !cached.clip_ranges.is_empty(), urgent_props, semantic_content), cached)
                };
                if let Some(tree) = host.a11y_mut() {
                    (tree.stamp_nodes, tree.has_a11y_clip, tree.stamp_key) = (stamp_nodes, res.2, Some(cached));
                }
                res
            }
            None => (0, 0, false, 0, 0),
        },
    };
    let view = host.view();
    let focus = focus_hash(view);
    let caret_sel = caret_sel_hash(view);
    let input_edit = focused_input_hash(view);
    let clip_geom = if has_clip {
        let ranges = view
            .a11y()
            .and_then(|t| t.stamp_key.as_ref())
            .map_or(&[][..], |k| k.clip_ranges.as_slice());
        #[cfg(any(test, feature = "test-helpers"))]
        {
            stats.clip_ranges_count = ranges.len();
        }
        clip_geometry_ranges(view, ranges)
    } else {
        #[cfg(any(test, feature = "test-helpers"))]
        LAST_CLIP_SCAN_NODES.set(0);
        None
    };
    #[cfg(any(test, feature = "test-helpers"))]
    {
        stats.clip_scan_nodes = LAST_CLIP_SCAN_NODES.get();
        LAST_STAMP_STATS.set(stats);
    }
    #[cfg(any(test, feature = "test-helpers"))]
    if super::CHECK_SENT.get() && view.a11y().is_some() {
        let (mut ref_fills, mut ref_settled) = (0u64, 0u64);
        let (drawn, drawn_scale) = (view.drawn(), view.drawn_scale());
        crate::a11y::for_each_preorder_all(view, |idx| {
            fold_stamp_node(view.node(idx), drawn, drawn_scale, idx, &mut ref_fills, &mut ref_settled);
        });
        assert_eq!(
            (text_fills, text_settled),
            (ref_fills, ref_settled),
            "cached stamp_nodes diverged from full node scan",
        );
        assert_eq!(
            clip_geom,
            clip_geometry_full(view),
            "cached a11y_clip ranges diverged from full clip_geometry scan",
        );
        assert_eq!(
            urgent_props,
            urgent_a11y_props_hash(view),
            "cached urgent_props diverged from full urgent_a11y_props_hash scan",
        );
        assert_eq!(
            semantic_content,
            semantic_content_hash(view),
            "cached semantic_content diverged from full semantic_content_hash scan",
        );
    }
    let vp = view.viewport();
    Stamp {
        commits: view.commits(),
        nodes_gen: view.nodes_gen(),
        exiting_len: view.exiting_len(),
        presence_gen: view.presence_gen(),
        live_texts: view.live_text_gen(),
        live_paint_texts: view.live_paint_text_gen(),
        live_layout: view.live_layout_gen(),
        scrolls,
        clip_geometry: clip_geom,
        text_fills,
        text_settled,
        focus,
        modal: view.modal_signature(),
        caret_sel,
        input_edit,
        urgent_props,
        semantic_content,
        animating: view.animating(),
        viewport: (vp.0.to_bits(), vp.1.to_bits(), view.scale().to_bits()),
        name: view.window_title().map_or(0, hash_str),
        tooltip: view.help_tooltip().map_or(0, |(t, r)| {
            mix(
                hash_str(t),
                r[0].to_bits() as u64 ^ (r[1].to_bits() as u64) << 32,
            )
        }),
        announced: view.announcement().said(),
        spell_rev: crate::runtime::hooks::spell_revision(),
        spell_pause: view.spell_pause_sig(),
        expand_static_text_runs: view.a11y_expand_static_text_runs(),
    }
}

#[inline]
fn is_stamp_watched(n: &Node) -> bool {
    !n.is_secure()
        && (n.input.is_some()
            || matches!(n.text_layout(), Some(crate::text::TextLayout::Paragraphs(_)))
            || n.text_spec().is_some_and(|t| t.positioned().is_some()))
}

#[inline]
fn fold_stamp_node(
    n: &Node,
    drawn: &[[f32; 4]],
    drawn_scale: &[f32],
    idx: usize,
    text_fills: &mut u64,
    text_settled: &mut u64,
) {
    if n.is_secure() {
        return;
    }
    if let Some(tl) = &n.text_layout() {
        if n.input.is_some() {
            *text_fills = mix(*text_fills, tl.address() as u64);
        }
        if let crate::text::TextLayout::Paragraphs(p) = tl {
            *text_settled = mix(mix(*text_settled, n.id.0), u64::from(p.waiting()));
        }
    } else if n.text_spec().is_some_and(|t| t.positioned().is_some()) {
        let d = drawn[idx];
        let z = drawn_scale.get(idx).copied().unwrap_or(1.0);
        *text_settled = mix(
            mix(*text_settled, n.id.0),
            mix(
                u64::from(z.to_bits()),
                u64::from(d[2].to_bits()) ^ (u64::from(d[3].to_bits()) << 32),
            ),
        );
    }
}
