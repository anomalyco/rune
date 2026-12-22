//! Web accessibility mirror name/description cascade (delegating to [`crate::a11y::node`]),
//! ARIA state/relation resolution, and shared [`A11yItem`] metadata stamping.
#![cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]

use std::borrow::Cow;
use std::rc::Rc;

use rune_motion::NodeId;

use super::super::{A11yItem, MirrorAria, is_anchor_id};
use crate::a11y::{actions as a11y_actions, node as a11y_node, roles};
#[cfg(any(target_arch = "wasm32", any(test, feature = "test-helpers")))]
use crate::runtime::NodeKey;
#[cfg(any(target_arch = "wasm32", any(test, feature = "test-helpers")))]
use crate::runtime::memo_reuse::A11yReusedSpan;
#[allow(unused_imports)]
use crate::runtime::web::ext::*;
use crate::runtime::{HashMap, HashSet, Node, RuntimeCore};

enum KeySlot {
    One(NodeId),
    Many(HashSet<NodeId>),
}

impl KeySlot {
    #[inline]
    fn collides(&self) -> bool {
        matches!(self, Self::Many(_))
    }

    #[inline]
    fn push(&mut self, id: NodeId) {
        match self {
            Self::One(first) if *first == id => {}
            Self::One(first) => {
                let mut ids = HashSet::default();
                ids.reserve(2);
                ids.insert(*first);
                ids.insert(id);
                *self = Self::Many(ids);
            }
            Self::Many(ids) => { ids.insert(id); }
        }
    }

    #[cfg(any(target_arch = "wasm32", any(test, feature = "test-helpers")))]
    #[inline]
    fn remove(&mut self, id: NodeId) -> bool {
        match self {
            Self::One(only) => *only == id,
            Self::Many(ids) => {
                ids.remove(&id);
                let only = (ids.len() == 1).then(|| ids.iter().next().copied()).flatten();
                if let Some(only) = only {
                    *self = Self::One(only);
                    false
                } else {
                    ids.is_empty()
                }
            }
        }
    }

    #[cfg(any(target_arch = "wasm32", any(test, feature = "test-helpers")))]
    #[inline]
    fn for_each(&self, mut f: impl FnMut(NodeId)) {
        match self {
            Self::One(id) => f(*id),
            Self::Many(ids) => {
                for &id in ids {
                    f(id);
                }
            }
        }
    }
}

#[cfg(any(target_arch = "wasm32", any(test, feature = "test-helpers")))]
fn parse_disambiguated_key(ks: &str) -> Option<(&str, NodeId)> {
    let (base, rest) = ks.rsplit_once("--p")?;
    let id_str = match rest.split_once('-') {
        Some((a, b)) if b.bytes().all(|c| c.is_ascii_digit()) && b.parse::<usize>().is_ok_and(|n| n >= 2) => a,
        Some(_) => return None,
        None => rest,
    };
    if id_str.is_empty() || !id_str.bytes().all(|c| c.is_ascii_digit()) { return None; }
    id_str.parse::<u64>().ok().map(|id| (base, NodeId(id)))
}

#[cfg(any(target_arch = "wasm32", any(test, feature = "test-helpers")))]
#[inline]
fn push_node_dirty(core: &RuntimeCore, id: NodeId, n_nodes: usize, spatial_dirty: &mut Vec<usize>) {
    if let Some(idx) = core.tree.slot_of_id(id) && idx < n_nodes { spatial_dirty.push(idx); }
}

#[cfg(any(target_arch = "wasm32", any(test, feature = "test-helpers")))]
fn dirty_disambiguated_target(
    ks: &str, by_key: &HashMap<Rc<str>, KeySlot>, core: &RuntimeCore,
    n_nodes: usize, spatial_dirty: &mut Vec<usize>, suffix_dirty: &mut HashSet<usize>,
) {
    if let Some((base, id)) = parse_disambiguated_key(ks)
        && by_key.get(base).is_some_and(KeySlot::collides)
        && let Some(idx) = core.tree.slot_of_id(id) && idx < n_nodes
        && core.tree.node(idx).key.as_deref() == Some(base)
    {
        spatial_dirty.push(idx);
        suffix_dirty.insert(idx);
    }
}

#[inline]
fn insert_key_slot(by_key: &mut HashMap<Rc<str>, KeySlot>, ks: &str, id: NodeId) {
    if let Some(slot) = by_key.get_mut(ks) { slot.push(id); } else { by_key.insert(Rc::from(ks), KeySlot::One(id)); }
}

#[cfg(any(target_arch = "wasm32", any(test, feature = "test-helpers")))]
#[inline]
fn is_preorder_desc(mut k: usize, anc: usize, mut parent: impl FnMut(usize) -> Option<usize>) -> bool {
    while let Some(p) = parent(k) {
        if p == anc { return true; }
        if p < anc || p >= k { return false; }
        k = p;
    }
    false
}

#[allow(clippy::too_many_arguments)]
fn walk_unpruned(
    core: &RuntimeCore, from: usize, to: usize, is_preorder: bool, check_anc: bool,
    mut on_pruned: impl FnMut(NodeId), mut on_live: impl FnMut(usize, &Node, &str),
    inline_flag: Option<&mut bool>,
) {
    let (slot_cap, mut need_iw, mut found_iw) = (core.tree.slot_cap(), inline_flag.as_deref() == Some(&false), false);
    let mut visit = |k: usize, anc_checked: bool| -> bool {
        let n = core.tree.node(k);
        if core.node_prunes_a11y_subtree(k, n) {
            if !anc_checked || !core.has_pruned_a11y_ancestor(n) { on_pruned(n.id); }
            return false;
        }
        let ks = core.node_mirror_id_key_unpruned(n);
        let iw = need_iw && n.text().is_some_and(|t| !t.cold.inline_boxes.is_empty() || !t.cold.line_widgets.is_empty());
        if (ks.is_some() || iw) && (!anc_checked || !core.has_pruned_a11y_ancestor(n)) {
            if iw { (need_iw, found_iw) = (false, true); }
            if let Some(ks) = ks { on_live(k, n, ks); }
        }
        true
    };
    if from == 0 && to == slot_cap && core.tree.topo_is_synced() {
        super::super::helpers::core_walk_forest_skip(core, |k| visit(k, false));
    } else {
        let mut k = from;
        while k < to {
            k = if !core.tree.is_alive(k) || visit(k, check_anc) || !is_preorder { k + 1 } else { super::super::helpers::core_preorder_skip_next(core, k, to) };
        }
    }
    if found_iw && let Some(flag) = inline_flag { *flag = true; }
}

/// Counts of live mirrorable anchor keys (`is_anchor_id`) so colliding keys emit unique
/// `"{key}--p{node_id}"` (stepping `-{n}` past matching literals) DOM ids in `O(1)` expected
/// time per lookup and `O(dirty)` per incremental sync.
#[derive(Default)]
#[doc(hidden)] pub struct IdKeyCounts {
    by_key: HashMap<Rc<str>, KeySlot>,
    #[cfg(any(target_arch = "wasm32", any(test, feature = "test-helpers")))] by_node: HashMap<NodeId, NodeKey>,
    #[cfg(any(target_arch = "wasm32", any(test, feature = "test-helpers")))] pruned: HashSet<NodeId>,
    #[cfg(any(target_arch = "wasm32", any(test, feature = "test-helpers")))] touched: HashMap<NodeKey, u8>,
    #[cfg(any(target_arch = "wasm32", any(test, feature = "test-helpers")))] old_spans: Vec<(usize, usize)>,
    #[cfg(any(target_arch = "wasm32", any(test, feature = "test-helpers")))] suffix_dirty: HashSet<usize>,
    #[cfg(any(target_arch = "wasm32", any(test, feature = "test-helpers")))] stamp: Option<(u64, u64, u64, bool)>,
    #[cfg(any(target_arch = "wasm32", any(test, feature = "test-helpers")))] layout_gen: u64,
    #[cfg(any(target_arch = "wasm32", any(test, feature = "test-helpers")))] has_inline_widgets: bool,
}

impl IdKeyCounts {
    #[doc(hidden)] pub fn from_core(core: &RuntimeCore) -> Self {
        let mut out = Self::default();
        let (n, slot_cap) = (core.tree.live_len(), core.tree.slot_cap());
        let pre = core.tree.present_count() == n && core.scene.exiting().is_empty();
        walk_unpruned(core, 0, slot_cap, pre, !pre, |_| {}, |_, node, ks| insert_key_slot(&mut out.by_key, ks, node.id), None);
        out
    }

    #[inline] #[doc(hidden)] pub fn collides(&self, key: &str) -> bool { self.by_key.get(key).is_some_and(KeySlot::collides) }
    #[inline] #[doc(hidden)] pub fn contains(&self, key: &str) -> bool { self.by_key.contains_key(key) }
    #[cfg(any(target_arch = "wasm32", any(test, feature = "test-helpers")))]
    #[inline] #[doc(hidden)] pub fn is_suffix_dirty(&self, idx: usize) -> bool {
        !self.suffix_dirty.is_empty() && self.suffix_dirty.contains(&idx)
    }

    #[cfg(any(target_arch = "wasm32", any(test, feature = "test-helpers")))]
    #[inline] #[doc(hidden)] pub fn matches_stamp(&self, commits: u64, nodes_gen: u64, live_layout_gen: u64) -> bool {
        matches!(self.stamp, Some((c, g, _, true)) if c == commits && g == nodes_gen)
            && (!self.has_inline_widgets || self.layout_gen == live_layout_gen)
    }

    #[cfg(any(target_arch = "wasm32", any(test, feature = "test-helpers")))]
    #[doc(hidden)] pub fn trim(&mut self, n_cap: usize) {
        let keep = |len: usize| len.saturating_add(len / 4).max(64);
        if self.by_key.capacity() > n_cap { self.by_key.shrink_to(keep(self.by_key.len())); }
        if self.by_node.capacity() > n_cap { self.by_node.shrink_to(keep(self.by_node.len())); }
        if self.pruned.capacity() > n_cap { self.pruned.shrink_to(keep(self.pruned.len())); }
        self.touched.clear();
        if self.touched.capacity() > n_cap { self.touched.shrink_to(0); }
        self.old_spans.clear();
        if self.old_spans.capacity() > n_cap { self.old_spans.shrink_to(0); }
        self.suffix_dirty.clear();
        if self.suffix_dirty.capacity() > n_cap { self.suffix_dirty.shrink_to(0); }
    }

    #[cfg(any(target_arch = "wasm32", any(test, feature = "test-helpers")))]
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn sync_for_cache(
        &mut self, core: &RuntimeCore, commits: u64, nodes_gen: u64, live_layout_gen: u64,
        can_use_prev: bool, tree_changed: bool, prev_commits: u64, prev_nodes_gen: u64,
        strict_preorder: bool, has_spans: bool, prev_len: usize,
        prev_node: impl Fn(usize) -> (NodeId, Option<usize>),
        node_spans: &[A11yReusedSpan], spatial_dirty: &mut Vec<usize>,
    ) {
        self.suffix_dirty.clear();
        let all_live = core.scene.exiting().is_empty() && core.scene.len() == core.tree.live_len();
        let new_stamp = (commits, nodes_gen, core.scene.mutation_gen(), all_live);
        let layout_ok = !self.has_inline_widgets || self.layout_gen == live_layout_gen;
        if self.stamp == Some(new_stamp) && layout_ok && (!can_use_prev || !tree_changed) { return; }
        let prev_exact = can_use_prev
            && matches!(self.stamp, Some((c, g, _, _)) if c == prev_commits && g == prev_nodes_gen);
        let prev_all_live = matches!(self.stamp, Some((_, _, _, true)));
        if prev_exact && tree_changed && has_spans && strict_preorder && all_live && prev_all_live
            && layout_ok && self.try_apply_gaps(core, prev_len, prev_node, node_spans, spatial_dirty)
        {
            self.stamp = Some(new_stamp);
            self.layout_gen = live_layout_gen;
            return;
        }
        self.rebuild_full(core, new_stamp, can_use_prev, prev_exact, spatial_dirty);
        self.layout_gen = live_layout_gen;
    }

    #[cfg(any(target_arch = "wasm32", any(test, feature = "test-helpers")))]
    fn rebuild_full(
        &mut self, core: &RuntimeCore, stamp: (u64, u64, u64, bool),
        can_use_prev: bool, prev_exact: bool, spatial_dirty: &mut Vec<usize>,
    ) {
        let old_by_key = if can_use_prev && prev_exact {
            std::mem::take(&mut self.by_key)
        } else {
            self.by_key.clear();
            HashMap::default()
        };
        self.by_node.clear(); self.pruned.clear(); self.touched.clear(); self.has_inline_widgets = false;
        let (n_nodes, slot_cap) = (core.tree.live_len(), core.tree.slot_cap());
        let pre = core.tree.present_count() == n_nodes && core.scene.exiting().is_empty();
        let (by_key, by_node, pruned, suffix_dirty, has_iw) =
            (&mut self.by_key, &mut self.by_node, &mut self.pruned, &mut self.suffix_dirty, &mut self.has_inline_widgets);
        walk_unpruned(
            core, 0, slot_cap, pre, !pre,
            |id| { pruned.insert(id); },
            |k, n, ks| {
                insert_key_slot(by_key, ks, n.id);
                by_node.insert(n.id, n.key.clone());
                if can_use_prev && !prev_exact { spatial_dirty.push(k); suffix_dirty.insert(k); }
            },
            Some(has_iw),
        );
        if can_use_prev && prev_exact {
            for (rc_key, slot) in &self.by_key {
                let ks: &str = rc_key;
                let was = old_by_key.get(ks).is_some_and(KeySlot::collides);
                if slot.collides() != was {
                    slot.for_each(|id| push_node_dirty(core, id, slot_cap, spatial_dirty));
                }
                if !old_by_key.contains_key(ks) {
                    dirty_disambiguated_target(ks, &self.by_key, core, slot_cap, spatial_dirty, &mut self.suffix_dirty);
                }
            }
            for rc_key in old_by_key.keys() {
                let ks: &str = rc_key;
                if !self.by_key.contains_key(ks) {
                    dirty_disambiguated_target(ks, &self.by_key, core, slot_cap, spatial_dirty, &mut self.suffix_dirty);
                }
            }
        }
        self.stamp = Some(stamp);
    }

    #[cfg(any(target_arch = "wasm32", any(test, feature = "test-helpers")))]
    fn try_apply_gaps(
        &mut self,
        core: &RuntimeCore,
        prev_len: usize,
        prev_node: impl Fn(usize) -> (NodeId, Option<usize>),
        node_spans: &[A11yReusedSpan],
        spatial_dirty: &mut Vec<usize>,
    ) -> bool {
        let slot_cap = core.tree.slot_cap();
        self.old_spans.clear();
        let (mut new_cursor, mut kept) = (0usize, 0usize);
        for sp in node_spans {
            if !sp.box_clean || sp.len == 0 { continue; }
            let (ns, os, len) = (sp.new_start as usize, sp.old_start as usize, sp.len as usize);
            let Some(ne) = ns.checked_add(len) else { return false; };
            let Some(oe) = os.checked_add(len) else { return false; };
            if ns < new_cursor || ne > slot_cap || oe > prev_len { return false; }
            new_cursor = ne;
            kept += len;
            self.old_spans.push((os, oe));
        }
        if kept == 0 { return false; }
        if self.old_spans.len() > 1 {
            rune_core::sort::small_sort_unstable_by(&mut self.old_spans, |a, b| a.0 < b.0);
            if !self.old_spans.windows(2).all(|w| w[0].1 <= w[1].0) { return false; }
        }
        // Bail out before mutating `by_key` if a pruned (or previously pruned) gap node overlaps a
        // `box_clean` span so `rebuild_full` retains the exact prior map and updates descendants.
        if !self.pruned.is_empty() {
            let mut old_cursor = 0usize;
            for &(os, oe) in &self.old_spans {
                for oi in old_cursor..os {
                    if self.pruned.contains(&prev_node(oi).0) && is_preorder_desc(os, oi, |k| prev_node(k).1) {
                        return false;
                    }
                }
                old_cursor = oe;
            }
        }
        let mut cur = 0usize;
        for sp in node_spans {
            if !sp.box_clean || sp.len == 0 { continue; }
            let (ns, len) = (sp.new_start as usize, sp.len as usize);
            let mut ni = cur;
            while ni < ns {
                if core.tree.get_node(ni).is_some_and(|n| core.node_prunes_a11y_subtree(ni, n)) {
                    if core.tree.contains_descendant(ni, ns) { return false; }
                    ni = super::super::helpers::core_preorder_skip_next(core, ni, ns);
                } else { ni += 1; }
            }
            cur = ns + len;
        }
        self.touched.clear();
        let mut old_cursor = 0usize;
        for s in 0..self.old_spans.len() {
            let (os, oe) = self.old_spans[s];
            for oi in old_cursor..os { self.remove_old_gap_node(prev_node(oi).0); }
            old_cursor = oe;
        }
        for oi in old_cursor..prev_len { self.remove_old_gap_node(prev_node(oi).0); }
        let mut cur = 0usize;
        for sp in node_spans {
            if !sp.box_clean || sp.len == 0 { continue; }
            let (ns, len) = (sp.new_start as usize, sp.len as usize);
            self.insert_new_gap_range(core, cur, ns);
            cur = ns + len;
        }
        self.insert_new_gap_range(core, cur, slot_cap);
        for (key, prev) in self.touched.drain() {
            let Some(ks) = key.as_deref() else { continue; };
            let was_present = (prev & 1) != 0;
            let was_colliding = (prev & 2) != 0;
            let slot = self.by_key.get(ks);
            let now_present = slot.is_some();
            if let Some(slot) = slot && slot.collides() != was_colliding {
                slot.for_each(|id| push_node_dirty(core, id, slot_cap, spatial_dirty));
            }
            if now_present != was_present {
                dirty_disambiguated_target(ks, &self.by_key, core, slot_cap, spatial_dirty, &mut self.suffix_dirty);
            }
        }
        true
    }

    #[cfg(any(target_arch = "wasm32", any(test, feature = "test-helpers")))]
    fn remove_old_gap_node(&mut self, id: NodeId) {
        self.pruned.remove(&id);
        let Some(old_key) = self.by_node.remove(&id) else { return; };
        let Some(ks) = old_key.as_deref() else { return; };
        let (was, empty) = match self.by_key.get_mut(ks) {
            Some(slot) => (slot.collides(), slot.remove(id)),
            None => return,
        };
        if empty { self.by_key.remove(ks); }
        self.touched.entry(old_key).or_insert(1 | (u8::from(was) << 1));
    }

    #[cfg(any(target_arch = "wasm32", any(test, feature = "test-helpers")))]
    fn insert_new_gap_range(&mut self, core: &RuntimeCore, from: usize, to: usize) {
        let check_anc = !self.pruned.is_empty();
        let (by_key, by_node, pruned, touched, has_iw) =
            (&mut self.by_key, &mut self.by_node, &mut self.pruned, &mut self.touched, &mut self.has_inline_widgets);
        walk_unpruned(
            core, from, to, true, check_anc,
            |id| { pruned.insert(id); },
            |_, n, ks| {
                if let Some(slot) = by_key.get_mut(ks) {
                    let was = slot.collides();
                    slot.push(n.id);
                    touched.entry(n.key.clone()).or_insert(1 | (u8::from(was) << 1));
                } else {
                    by_key.insert(Rc::from(ks), KeySlot::One(n.id));
                    if ks.contains("--p") { touched.entry(n.key.clone()).or_insert(0); }
                }
                by_node.insert(n.id, n.key.clone());
            },
            Some(has_iw),
        );
    }
}

#[allow(dead_code)]
#[doc(hidden)]
pub trait WebA11yTreeMirrorCoreExt {
    fn mirror_name(&self, i: usize) -> Option<String>;
    fn mirror_name_with_help(
        &self, i: usize, content_name: Option<String>,
    ) -> (Option<String>, bool);
    fn mirror_description(
        &self, i: usize, name: Option<&str>, help_as_name: bool,
    ) -> String;
    fn stamp_mirror_item(
        &self,
        item: &mut A11yItem,
        i: usize,
        label: String,
        help_as_name: bool,
        disabled: bool,
        busy: bool,
        test_id: Option<String>,
        aria: Option<MirrorAria>,
        id_counts: Option<&IdKeyCounts>,
    );
    fn mirror_value(&self, i: usize) -> Option<&str>;
    fn node_prunes_a11y_subtree(&self, k: usize, n: &Node) -> bool;
    fn node_mirror_id_key<'a>(&self, k: usize, n: &'a Node) -> Option<&'a str>;
    fn mirror_node_id_with(&self, j: usize, id_counts: Option<&IdKeyCounts>) -> Option<String>;
    fn mirror_set_pos(&self, i: usize) -> Option<(usize, Option<usize>)>;
    fn mirror_aria(&self, i: usize) -> MirrorAria;
    fn mirror_aria_with(&self, i: usize, id_counts: Option<&IdKeyCounts>) -> MirrorAria;
}

impl WebA11yTreeMirrorCoreExt for RuntimeCore {
    /// Node `i`'s name in the mirror, as the native tree names it: its label, else the words of
    /// the element `El::labelled_by` names.
    fn mirror_name(&self, i: usize) -> Option<String> {
        a11y_node::acc_author_name(self.tree.node(i), |k| {
            self.a11y_keyed(i, k).map(|j| self.a11y_words(j))
        })
        .map(Cow::into_owned)
    }

    /// Node `i`'s name in the mirror (explicit `mirror_name`, else `content_name`, else
    /// non-blank non-truncation tooltip `El::help`), paired with whether `El::help` supplied it.
    fn mirror_name_with_help(
        &self, i: usize, content_name: Option<String>,
    ) -> (Option<String>, bool) {
        let (name, help_as_name) = a11y_node::resolve_acc_name(
            self.semantic_view(), i, self.mirror_name(i).map(Cow::Owned), content_name.map(Cow::Owned),
        );
        (name.map(Cow::into_owned), help_as_name)
    }

    /// Node `i`'s description in the mirror: `El::description`, else the words of the element
    /// `El::described_by` names, else its tooltip (`El::help`) unless it already supplied the
    /// name, repeats that name, or is truncation-only while not cut.
    fn mirror_description(
        &self, i: usize, name: Option<&str>, help_as_name: bool,
    ) -> String {
        a11y_node::resolve_acc_description(
            self.tree.node(i),
            name,
            help_as_name,
            |k| self.a11y_keyed(i, k).map(|j| self.a11y_words(j)),
            |n| self.a11y_help_description(i, n),
            true,
        )
        .map(Cow::into_owned)
        .unwrap_or_default()
    }

    /// Stamps common accessible metadata (`description`, `text`, `disabled`, `busy`, `aria`,
    /// `test_id`) onto `item`. Pass `Some(aria)` when already computed to avoid recomputing.
    #[allow(clippy::too_many_arguments)]
    fn stamp_mirror_item(
        &self,
        item: &mut A11yItem,
        i: usize,
        label: String,
        help_as_name: bool,
        disabled: bool,
        busy: bool,
        test_id: Option<String>,
        aria: Option<MirrorAria>,
        id_counts: Option<&IdKeyCounts>,
    ) {
        item.description = self.mirror_description(i, (!label.is_empty()).then_some(label.as_str()), help_as_name);
        item.text = label;
        item.disabled = disabled;
        item.busy = busy;
        item.aria = aria.unwrap_or_else(|| self.mirror_aria_with(i, id_counts));
        item.test_id = test_id;
    }

    /// Node `i`'s explicit value (`El::a11y_value`) for the web mirror and focus proxy, omitted
    /// for secure nodes (or descendants of secure containers) and empty values.
    fn mirror_value(&self, i: usize) -> Option<&str> {
        if self.mirror_in_secure_subtree(i) { return None; }
        self.tree.node(i).a11y.more.as_ref().and_then(|m| m.value.as_deref()).filter(|s| !s.is_empty())
    }

    /// Whether `emit_web_a11y_node` prunes node `k` and its entire subtree from the web mirror.
    /// Non-input secure text and containers are pruned; secure inputs stay as password fields.
    #[inline]
    fn node_prunes_a11y_subtree(&self, k: usize, n: &Node) -> bool {
        self.node_prunes_a11y_own(k, n) || self.subtree_exiting(k)
    }

    #[inline]
    fn node_mirror_id_key<'a>(&self, k: usize, n: &'a Node) -> Option<&'a str> {
        let key = self.node_mirror_id_key_unpruned(n)?;
        (!self.node_prunes_a11y_subtree(k, n) && !self.has_pruned_a11y_ancestor(n)).then_some(key)
    }

    fn mirror_node_id_with(&self, j: usize, id_counts: Option<&IdKeyCounts>) -> Option<String> {
        let n = self.tree.get_node(j)?;
        let key = n.key.as_deref()?;
        if !is_anchor_id(key) { return None; }
        let collides = self.node_mirror_id_key(j, n).is_some()
            && id_counts.map_or_else(|| self.mirror_key_scan(Some(j), key), |c| c.collides(key));
        if !collides { return Some(key.to_owned()); }
        let mut cand = format!("{key}--p{}", n.id.0);
        let mut n_try = 2usize;
        while id_counts.map_or_else(|| self.mirror_key_scan(None, &cand), |c| c.contains(&cand)) {
            cand = format!("{key}--p{}-{n_try}", n.id.0);
            n_try += 1;
        }
        Some(cand)
    }

    /// 1-based `(position, optional_size)` for a mirrored ordered-set item or focus proxy:
    /// explicit `El::position_in_set` wins over the enclosing virtual list's position.
    /// `None` size maps to `aria-setsize="-1"` in `bridge.js`.
    fn mirror_set_pos(&self, i: usize) -> Option<(usize, Option<usize>)> {
        let n = self.tree.node(i);
        let role = self.a11y_role(i)?;
        let parent_role = std::iter::successors(n.parent(), |&p| self.tree.node(p).parent())
            .find_map(|p| self.a11y_role(p))
            .unwrap_or(crate::a11y::Role::Window);
        if !roles::ordered_set_item_in(role, parent_role) { return None; }
        n.a11y.set()
            .map(|(pos, size)| (pos, Some(size)))
            .or_else(|| {
                let (pos, size, _) = self.a11y_virtual_set_pos(i, parent_role)?;
                Some((pos, size))
            })
    }

    #[allow(dead_code)]
    fn mirror_aria(&self, i: usize) -> MirrorAria {
        self.mirror_aria_with(i, None)
    }

    fn mirror_aria_with(&self, i: usize, id_counts: Option<&IdKeyCounts>) -> MirrorAria {
        let n = self.tree.node(i);
        let secure = self.mirror_in_secure_subtree(i);
        let mut aria = MirrorAria::default();
        // Match `a11y/node.rs`: only unscoped modal `dialog` / `alertdialog` containers (or an
        // explicit `El::a11y_modal`) emit `aria-modal="true"`; popup widgets (`menu`, `listbox`, ...) do not.
        let has_modal = n.handlers.get().is_some_and(|h| h.modal.is_some());
        let proxy_modal = n.a11y.more.as_deref().is_some_and(|m| m.proxy.modal);
        if proxy_modal
            || (has_modal
                && !self.is_scoped_modal(i)
                && matches!(self.a11y_role(i), Some(crate::a11y::Role::Dialog | crate::a11y::Role::AlertDialog)))
        {
            aria.set_modal(true);
        }
        if let Some(m) = n.a11y.more.as_deref() {
            aria.set_multiselectable(m.multiselectable());
            aria.set_required(m.required());
            aria.set_read_only(m.read_only());
            aria.set_invalid(m.invalid());
            aria.sorted = m.sorted;
            aria.role_description = self.a11y_role_description(i).map(str::to_owned);
            aria.shortcut = m.shortcut.as_deref().and_then(normalize_aria_keyshortcuts);
            aria.current = m.current;
            // Password inputs are exposed strictly as secure textboxes, never as comboboxes with
            // popup/autocomplete/controls relations (matching HTML <input type="password">).
            if !secure {
                aria.has_popup = m.has_popup;
                aria.orientation = m.orientation;
                aria.auto_complete = m.auto_complete;
                aria.controls = self.mirror_related_id(i, m.controls.as_deref(), id_counts);
                aria.owns = self.mirror_related_id(i, m.owns.as_deref(), id_counts);
            }
            aria.row_count = n.a11y.row_count();
            aria.column_count = n.a11y.column_count();
            aria.row_index = n.a11y.row_index();
            aria.column_index = n.a11y.column_index();
            aria.row_span = n.a11y.row_span().filter(|r| r.get() > 1);
            aria.column_span = n.a11y.column_span().filter(|c| c.get() > 1);
            if n.role() == "list" { aria.list_start = m.list_start.filter(|&s| s != 1); }
        }
        // Use non-reparenting `aria-controls` (space-separated unique IDs) in the HTML mirror so
        // browsers do not reparent mirrored DOM nodes or collide duplicate portal keys.
        if !secure && n.owns_portal() {
            let mut tokens: Vec<String> = aria.controls.take()
                .map(|s| s.split_whitespace().map(str::to_owned).collect())
                .unwrap_or_default();
            for j in self.a11y_portal_owned(i) {
                if let Some(id) = self.mirror_node_id_with(j, id_counts) && !tokens.iter().any(|t| t == &id) {
                    tokens.push(id);
                }
            }
            if !tokens.is_empty() { aria.controls = Some(tokens.join(" ")); }
        }
        if let Some(inp) = n.input.as_deref() {
            aria.set_multiline(!inp.single_line && !secure);
            if (inp.access.is_none() && !a11y_actions::delegates_text_edit(self.semantic_view(), i)) || self.is_node_read_only(i) {
                aria.set_read_only(true);
            }
            if !inp.placeholder.is_empty() { aria.placeholder = Some(inp.placeholder.clone()); }
        }
        aria
    }
}

trait WebA11yTreeMirrorHelpers {
    fn mirror_in_secure_subtree(&self, i: usize) -> bool;
    fn node_prunes_a11y_own(&self, k: usize, n: &Node) -> bool;
    fn has_pruned_a11y_ancestor(&self, n: &Node) -> bool;
    fn node_mirror_id_key_unpruned<'a>(&self, n: &'a Node) -> Option<&'a str>;
    fn mirror_key_scan(&self, skip: Option<usize>, key: &str) -> bool;
    fn mirror_related_id(&self, i: usize, key: Option<&str>, id_counts: Option<&IdKeyCounts>) -> Option<String>;
}

impl WebA11yTreeMirrorHelpers for RuntimeCore {
    fn mirror_in_secure_subtree(&self, i: usize) -> bool {
        std::iter::successors(Some(i), |&j| self.tree.node(j).parent())
            .any(|j| self.tree.node(j).is_secure())
    }

    #[inline]
    fn node_prunes_a11y_own(&self, k: usize, n: &Node) -> bool {
        n.inert() || n.hidden() || n.vis.opacity <= 0.01 || n.a11y.hidden || n.role() == "list-marker"
            || (n.is_secure() && n.input.is_none())
            || super::super::helpers::core_is_elided_inline_child(self, k)
    }

    #[inline]
    fn has_pruned_a11y_ancestor(&self, n: &Node) -> bool {
        let (limit, mut cur, mut steps) = (self.tree.live_len(), n.parent(), 0usize);
        while let Some(p) = cur && steps < limit {
            steps += 1;
            let Some(pn) = self.tree.get_node(p) else { return false; };
            if self.node_prunes_a11y_own(p, pn) || self.is_exiting(pn.id) { return true; }
            cur = pn.parent();
        }
        false
    }

    #[inline]
    fn node_mirror_id_key_unpruned<'a>(&self, n: &'a Node) -> Option<&'a str> {
        let key = n.key.as_deref()?;
        (!n.is_moved_stub() && is_anchor_id(key) && self.scene.contains(n.id)).then_some(key)
    }

    fn mirror_key_scan(&self, skip: Option<usize>, key: &str) -> bool {
        let hit = |k: usize| skip != Some(k) && self.node_mirror_id_key(k, self.tree.node(k)) == Some(key);
        if let Some(ix) = self.key_index() {
            ix.keyed_tree(&self.tree, key).any(hit)
        } else if self.tree.topo_is_synced() {
            self.tree.walk_present().chain(self.tree.exiting_slots()).any(hit)
        } else {
            self.tree.walk_nodes().any(|(k, _)| hit(k))
        }
    }

    fn mirror_related_id(&self, i: usize, key: Option<&str>, id_counts: Option<&IdKeyCounts>) -> Option<String> {
        self.mirror_node_id_with(self.a11y_related_target(i, key?)?, id_counts)
    }
}

fn mac_modifier_glyph(c: char) -> Option<&'static str> {
    match c {
        '⌘' => Some("Meta"),
        '⌥' => Some("Alt"),
        '⇧' => Some("Shift"),
        '⌃' => Some("Control"),
        _ => None,
    }
}

fn normalize_key_token(tok: &str) -> &str {
    match tok {
        "⎋" => return "Escape",
        "⏎" | "↩" | "↵" | "⌤" => return "Enter",
        "⌫" => return "Backspace",
        "⌦" => return "Delete",
        "⇥" => return "Tab",
        "␣" => return "Space",
        "↑" => return "ArrowUp",
        "↓" => return "ArrowDown",
        "←" => return "ArrowLeft",
        "→" => return "ArrowRight",
        "⇞" => return "PageUp",
        "⇟" => return "PageDown",
        "↖" => return "Home",
        "↘" => return "End",
        _ => {}
    }
    if tok.len() <= 10 && tok.is_ascii() {
        let mut buf = [0u8; 10];
        for (dst, &b) in buf.iter_mut().zip(tok.as_bytes()) {
            *dst = b.to_ascii_lowercase();
        }
        if let Ok(lower) = std::str::from_utf8(&buf[..tok.len()]) {
            return match lower {
                "ctrl" | "control" => "Control",
                "cmd" | "command" | "meta" | "super" => "Meta",
                "alt" | "opt" | "option" => "Alt",
                "shift" => "Shift",
                "esc" | "escape" => "Escape",
                "return" | "enter" => "Enter",
                "backspace" => "Backspace",
                "del" | "delete" => "Delete",
                "tab" => "Tab",
                "space" | "spacebar" => "Space",
                "ins" | "insert" => "Insert",
                "home" => "Home",
                "end" => "End",
                "pgup" | "pageup" => "PageUp",
                "pgdn" | "pagedown" => "PageDown",
                "up" | "arrowup" => "ArrowUp",
                "down" | "arrowdown" => "ArrowDown",
                "left" | "arrowleft" => "ArrowLeft",
                "right" | "arrowright" => "ArrowRight",
                _ => tok,
            };
        }
    }
    tok
}

/// Normalizes platform shortcut hints (`"Ctrl+S"`, `"⌘S"`, `"⇧⌘K"`, `"Opt+Return"`) into
/// WAI-ARIA `aria-keyshortcuts` tokens (`"Control+S"`, `"Meta+S"`, `"Shift+Meta+K"`,
/// `"Alt+Enter"`). Returns `None` for blank input.
#[doc(hidden)] pub fn normalize_aria_keyshortcuts(raw: &str) -> Option<String> {
    let mut words = raw.split_whitespace();
    let mut pending = Some(words.next()?);
    let mut out = String::with_capacity(raw.len());
    let push_tok = |out: &mut String, has_tok: &mut bool, tok: &str| {
        if *has_tok {
            out.push('+');
        } else if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(tok);
        *has_tok = true;
    };
    while let Some(mut seg) = pending.take() {
        let (mut has_tok, mut pluses) = (false, 0usize);
        loop {
            let mut rest = seg;
            while !rest.is_empty() {
                let run = rest.bytes().take_while(|&b| b == b'+').count();
                if run > 0 {
                    pluses += run;
                    rest = &rest[run..];
                    continue;
                }
                if pluses > 0 {
                    let count = if has_tok { pluses / 2 } else { pluses.div_ceil(2) };
                    for _ in 0..count { push_tok(&mut out, &mut has_tok, "+"); }
                    pluses = 0;
                }
                let end = rest.find('+').unwrap_or(rest.len());
                let (mut rem, tail) = rest.split_at(end);
                while let Some(c) = rem.chars().next() {
                    let Some(mod_name) = mac_modifier_glyph(c) else { break; };
                    push_tok(&mut out, &mut has_tok, mod_name);
                    rem = &rem[c.len_utf8()..];
                }
                if !rem.is_empty() { push_tok(&mut out, &mut has_tok, normalize_key_token(rem)); }
                rest = tail;
            }
            match words.next() {
                Some("+") => match words.next() {
                    Some(next) => { pluses += 1; seg = next; }
                    None => { pending = Some("+"); break; }
                },
                other => { pending = other; break; }
            }
        }
        if pluses > 0 {
            let count = if has_tok { (pluses / 2).max(1) } else { pluses.div_ceil(2) };
            for _ in 0..count { push_tok(&mut out, &mut has_tok, "+"); }
        }
    }
    (!out.is_empty()).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::normalize_aria_keyshortcuts;

    #[test]
    fn normalizes_modifiers_named_keys_and_compact_mac_glyphs() {
        assert_eq!(normalize_aria_keyshortcuts(""), None);
        assert_eq!(normalize_aria_keyshortcuts("   \t\n "), None);

        // Modifier spellings (case-insensitive)
        assert_eq!(normalize_aria_keyshortcuts("Ctrl+S").as_deref(), Some("Control+S"));
        assert_eq!(normalize_aria_keyshortcuts("ctrl+shift+p").as_deref(), Some("Control+Shift+p"));
        assert_eq!(normalize_aria_keyshortcuts("Cmd+S").as_deref(), Some("Meta+S"));
        assert_eq!(normalize_aria_keyshortcuts("Command+S").as_deref(), Some("Meta+S"));
        assert_eq!(normalize_aria_keyshortcuts("Meta+S").as_deref(), Some("Meta+S"));
        assert_eq!(normalize_aria_keyshortcuts("Super+S").as_deref(), Some("Meta+S"));
        assert_eq!(normalize_aria_keyshortcuts("Opt+A").as_deref(), Some("Alt+A"));
        assert_eq!(normalize_aria_keyshortcuts("Option+A").as_deref(), Some("Alt+A"));
        assert_eq!(normalize_aria_keyshortcuts("⌥+A").as_deref(), Some("Alt+A"));
        assert_eq!(normalize_aria_keyshortcuts("⇧+Tab").as_deref(), Some("Shift+Tab"));

        // Named keys and glyphs
        assert_eq!(normalize_aria_keyshortcuts("Esc").as_deref(), Some("Escape"));
        assert_eq!(normalize_aria_keyshortcuts("⎋").as_deref(), Some("Escape"));
        assert_eq!(normalize_aria_keyshortcuts("⏎").as_deref(), Some("Enter"));
        assert_eq!(normalize_aria_keyshortcuts("↩").as_deref(), Some("Enter"));
        assert_eq!(normalize_aria_keyshortcuts("Return").as_deref(), Some("Enter"));
        assert_eq!(normalize_aria_keyshortcuts("⌫").as_deref(), Some("Backspace"));
        assert_eq!(normalize_aria_keyshortcuts("Ctrl+Del").as_deref(), Some("Control+Delete"));
        assert_eq!(normalize_aria_keyshortcuts("Opt+Space").as_deref(), Some("Alt+Space"));

        // Compact Mac glyph chords
        assert_eq!(normalize_aria_keyshortcuts("⌘S").as_deref(), Some("Meta+S"));
        assert_eq!(normalize_aria_keyshortcuts("⇧⌘K").as_deref(), Some("Shift+Meta+K"));
        assert_eq!(normalize_aria_keyshortcuts("⌃⌥⇧⌘P").as_deref(), Some("Control+Alt+Shift+Meta+P"));
        assert_eq!(normalize_aria_keyshortcuts("⇧⌘⏎").as_deref(), Some("Shift+Meta+Enter"));
        assert_eq!(normalize_aria_keyshortcuts("⌘⌫").as_deref(), Some("Meta+Backspace"));
        assert_eq!(normalize_aria_keyshortcuts("⌥⎋").as_deref(), Some("Alt+Escape"));
        assert_eq!(normalize_aria_keyshortcuts("⌘F12").as_deref(), Some("Meta+F12"));

        // Spaced separators, multi-shortcut lists, and literal '+' key
        assert_eq!(normalize_aria_keyshortcuts("Ctrl + Shift + K").as_deref(), Some("Control+Shift+K"));
        assert_eq!(normalize_aria_keyshortcuts("⌘ + S").as_deref(), Some("Meta+S"));
        assert_eq!(normalize_aria_keyshortcuts("Ctrl+S Meta+S").as_deref(), Some("Control+S Meta+S"));
        assert_eq!(normalize_aria_keyshortcuts("⌘K ⌘S").as_deref(), Some("Meta+K Meta+S"));
        assert_eq!(normalize_aria_keyshortcuts("Ctrl++").as_deref(), Some("Control++"));
        assert_eq!(normalize_aria_keyshortcuts("⌘+").as_deref(), Some("Meta++"));
        assert_eq!(normalize_aria_keyshortcuts("Ctrl + +").as_deref(), Some("Control++"));
        assert_eq!(normalize_aria_keyshortcuts("+").as_deref(), Some("+"));

        // Leading, trailing, and consecutive '+' runs across spaced chord joins
        assert_eq!(normalize_aria_keyshortcuts("Ctrl+ + S").as_deref(), Some("Control+++S"));
        assert_eq!(normalize_aria_keyshortcuts("A+ +").as_deref(), Some("A++ +"));
        assert_eq!(normalize_aria_keyshortcuts("A +").as_deref(), Some("A +"));
        assert_eq!(normalize_aria_keyshortcuts("A + + +").as_deref(), Some("A++ +"));
        assert_eq!(normalize_aria_keyshortcuts("+ + S").as_deref(), Some("++S"));
        assert_eq!(normalize_aria_keyshortcuts("+++").as_deref(), Some("+++"));
        assert_eq!(normalize_aria_keyshortcuts("++A").as_deref(), Some("++A"));
        assert_eq!(normalize_aria_keyshortcuts("+++A").as_deref(), Some("++++A"));
        assert_eq!(normalize_aria_keyshortcuts("A+").as_deref(), Some("A++"));
        assert_eq!(normalize_aria_keyshortcuts("Ctrl+++").as_deref(), Some("Control++"));
        assert_eq!(normalize_aria_keyshortcuts("Ctrl++++").as_deref(), Some("Control++++"));
        assert_eq!(normalize_aria_keyshortcuts("A++B").as_deref(), Some("A+++B"));
        assert_eq!(normalize_aria_keyshortcuts("A+++B").as_deref(), Some("A+++B"));
        assert_eq!(normalize_aria_keyshortcuts("A++++B").as_deref(), Some("A+++++B"));
        assert_eq!(normalize_aria_keyshortcuts("A+ B").as_deref(), Some("A++ B"));
        assert_eq!(normalize_aria_keyshortcuts("⌘ + +").as_deref(), Some("Meta++"));
        assert_eq!(normalize_aria_keyshortcuts("⌘+S ⇧+⌥+F1").as_deref(), Some("Meta+S Shift+Alt+F1"));

        // Already-canonical WAI-ARIA tokens are preserved unchanged
        assert_eq!(
            normalize_aria_keyshortcuts("Control+Alt+Meta+Shift+S").as_deref(),
            Some("Control+Alt+Meta+Shift+S"),
        );
    }
}
