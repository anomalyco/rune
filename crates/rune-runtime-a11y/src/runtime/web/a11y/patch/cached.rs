//! Span-aware 3-tier `O(changed)` incremental patch diffing over [`MirrorTreeCache`].
#![cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]

use std::rc::Rc;

use rune_json::{Value, json};

use super::super::tree::cache::{CachedBuf, CachedItem, MirrorTreeCache, ReusedItemSpan};
use super::origins::{
    ScrollOrigin, base_of, cached_gap_direct_children, coord_pair_in_range, effective_origin_f64,
    evaluate_scroller, prune_scroll_origins, validate_reused_span,
};
use super::{DiffScratch, OrderEntry, PatchState, SentEntry, SentItem, build_patch_value};
use crate::runtime::{HashMap, HashSet};

#[inline]
fn parent_key(items: &[CachedItem], idx: usize) -> &str {
    match items[idx].parent {
        Some(p) => &items[p].key,
        None => "",
    }
}

#[inline]
fn parent_rc<'a>(items: &'a [CachedItem], idx: usize, empty: &'a Rc<str>) -> &'a Rc<str> {
    opt_parent_rc(items, items[idx].parent, empty)
}

#[inline]
fn opt_parent_rc<'a>(items: &'a [CachedItem], parent: Option<usize>, empty: &'a Rc<str>) -> &'a Rc<str> {
    parent.map_or(empty, |p| &items[p].key)
}

#[inline]
fn parent_origin(items: &[CachedItem], idx: usize) -> [f32; 2] {
    match items[idx].parent {
        Some(p) => [items[p].item.rect[0], items[p].item.rect[1]],
        None => [0.0, 0.0],
    }
}

#[inline]
fn origins_match(
    cache: &MirrorTreeCache,
    next: &[CachedItem],
    op: Option<usize>,
    np: Option<usize>,
    scroll_origins: &HashMap<String, ScrollOrigin>,
) -> bool {
    let oa = match op {
        None => [0.0f64, 0.0],
        Some(p) => match cache.prev_item_meta(p) {
            Some((ok, origin)) => effective_origin_f64(scroll_origins, ok, origin),
            None => return false,
        },
    };
    let na = np.map_or([0.0f64, 0.0], |p| {
        effective_origin_f64(scroll_origins, &next[p].key, [next[p].item.rect[0], next[p].item.rect[1]])
    });
    oa[0].to_bits() == na[0].to_bits() && oa[1].to_bits() == na[1].to_bits()
}

#[inline]
fn for_each_new_gap(len: usize, spans: &[ReusedItemSpan], mut f: impl FnMut(usize) -> bool) -> bool {
    let mut cur = 0usize;
    for sp in spans {
        for idx in cur..sp.new_start {
            if !f(idx) { return false; }
        }
        cur = sp.new_start + sp.len;
    }
    for idx in cur..len {
        if !f(idx) { return false; }
    }
    true
}

#[inline]
fn for_each_old_gap(len: usize, spans: &[(usize, usize)], mut f: impl FnMut(usize) -> bool) -> bool {
    let mut cur = 0usize;
    for &(start, slen) in spans {
        for idx in cur..start {
            if !f(idx) { return false; }
        }
        cur = start + slen;
    }
    for idx in cur..len {
        if !f(idx) { return false; }
    }
    true
}

#[allow(clippy::too_many_arguments)]
fn upsert_one(
    sent: &mut HashMap<String, SentEntry>,
    scroll_origins: &HashMap<String, ScrollOrigin>,
    items: &[CachedItem],
    idx: usize,
    pk_rc: &Rc<str>,
    upserts: &mut Vec<Value>,
    #[cfg(any(test, feature = "test-helpers"))] sent_compared: &mut usize,
) {
    let ci = &items[idx];
    let origin = parent_origin(items, idx);
    let parent_base = base_of(scroll_origins, pk_rc);
    let key: &str = &ci.key;
    let scroll_base = base_of(scroll_origins, key);
    #[cfg(any(test, feature = "test-helpers"))] { *sent_compared += 1; }
    if let Some(entry) = sent.get_mut(key) {
        if entry.parent_key != *pk_rc {
            entry.parent_key = Rc::clone(pk_rc);
        }
        if !entry.item.matches_ref(&ci.item, origin, parent_base, scroll_base) {
            entry.item = SentItem::from_owned((*ci.item).clone(), origin, parent_base, scroll_base);
            upserts.push(entry.item.to_patch_json());
        }
    } else {
        let normalized = SentItem::from_owned((*ci.item).clone(), origin, parent_base, scroll_base);
        upserts.push(normalized.to_patch_json());
        sent.insert(key.to_owned(), SentEntry { item: normalized, parent_key: Rc::clone(pk_rc), seen_epoch: 0, dirty_epoch: 0, drop_epoch: 0, masked: false });
    }
}

fn sync_order_entry(
    orders: &mut HashMap<String, OrderEntry>,
    parent_key: &str,
    next_indices: &[usize],
    items: &[CachedItem],
    epoch: u64,
    changed_orders: &mut Vec<(String, Value)>,
) {
    let same = orders.get_mut(parent_key).is_some_and(|existing| {
        existing.seen_epoch = epoch;
        existing.children.len() == next_indices.len()
            && existing.children.iter().zip(next_indices.iter()).all(|(old_k, &ci)| {
                let ck: &str = &items[ci].key;
                old_k.as_str() == ck
            })
    });
    if !same {
        let entry = if let Some(existing) = orders.get_mut(parent_key) {
            existing.children.clear();
            existing.seen_epoch = epoch;
            existing
        } else {
            orders.entry(parent_key.to_owned()).or_insert_with(|| OrderEntry {
                children: Vec::with_capacity(next_indices.len()),
                seen_epoch: epoch,
            })
        };
        entry.children.reserve(next_indices.len());
        for &ci in next_indices {
            let ck: &str = &items[ci].key;
            entry.children.push(ck.to_owned());
        }
        changed_orders.push((parent_key.to_owned(), json!(&entry.children)));
    }
}

impl PatchState {
    /// Diffs the latest cached mirror snapshot against the previously sent state using:
    /// - Tier 1: `O(1)` zero-item-change root-metadata-only check (when keys are unique).
    /// - Tier 2: `O(K)` same-order-topology probe of only the `K` non-reused items.
    /// - Tier 3: span-skipping general diff when keys are unique and `prev` matches `sent`.
    /// - Full fallback when `!can_delta` or duplicate keys exist.
    #[doc(hidden)] pub fn diff_cached(
        &mut self,
        cache: &MirrorTreeCache,
        root_dir: &'static str,
        root_lang: Option<&str>,
        field_labels: (&str, &str),
    ) -> Option<Value> {
        self.diff_cached_with_mask(cache, root_dir, root_lang, field_labels, None)
    }

    /// Like [`Self::diff_cached`], retaining live entries whose path is in `masked_paths` and
    /// emitting sorted top-most masked root keys under `m` when they change.
    #[doc(hidden)] pub fn diff_cached_with_mask(
        &mut self,
        cache: &MirrorTreeCache,
        root_dir: &'static str,
        root_lang: Option<&str>,
        field_labels: (&str, &str),
        masked_paths: Option<&HashSet<&str>>,
    ) -> Option<Value> {
        let next_id = cache.cur_buf().build_id;
        #[cfg(any(test, feature = "test-helpers"))] { self.last_stats = super::PatchDiffStats::default(); }
        let out = self.diff_cached_inner(cache, root_dir, root_lang, field_labels, masked_paths);
        // Always advance `synced_build_id` before returning, including on `None` returns.
        self.synced_build_id = Some(next_id);
        out
    }

    fn diff_cached_inner(
        &mut self,
        cache: &MirrorTreeCache,
        root_dir: &'static str,
        root_lang: Option<&str>,
        field_labels: (&str, &str),
        masked_paths: Option<&HashSet<&str>>,
    ) -> Option<Value> {
        let (prev, next, spans) = (cache.prev_meta(), cache.cur_buf(), cache.reused_spans());
        let can_delta = self.synced_build_id == Some(prev.build_id) && prev.build_id != 0;
        if !can_delta
            || self.sent_has_dup_keys
            || prev.has_dup_keys
            || next.has_dup_keys
            || next.modal_active
            || masked_paths.is_some()
            || !self.masked_roots.is_empty()
        {
            return self.diff_cached_full(next, root_dir, root_lang, field_labels, true, masked_paths);
        }
        if cache.last_sync_unchanged() {
            #[cfg(any(test, feature = "test-helpers"))] { self.last_stats.tier = 1; }
            let meta = self.update_root_meta(Some(root_dir), Some(root_lang), Some(field_labels));
            return build_patch_value(Vec::new(), Vec::new(), Vec::new(), Some(root_dir), Some(root_lang), Some(field_labels), meta, None);
        }
        let prev_gaps = cache.prev_gaps();
        if !self.sent.is_empty() {
            let mut origins_changed = false;
            let items = &next.items;
            for_each_new_gap(items.len(), spans, |idx| {
                let ci = &items[idx];
                let key: &str = &ci.key;
                if ci.item.scroll.is_some()
                    || (!self.scroll_origins.is_empty() && self.scroll_origins.contains_key(key))
                {
                    let orders = &self.orders;
                    let prect = [ci.item.rect[0], ci.item.rect[1]];
                    let rect_moved = self.scroll_origins.get(key).is_some_and(|o| o.raw_rect != prect);
                    let base_changed = evaluate_scroller(
                        key,
                        prect,
                        ci.item.scroll,
                        &self.sent,
                        &mut self.scroll_origins,
                        cached_gap_direct_children(items, spans, idx),
                        || {
                            let prev_len = orders.get(key).map_or(0, |o| o.children.len());
                            let prev_gap_direct = prev_gaps.iter().filter(|g| g.parent_key.as_ref() == key).count();
                            prev_len.saturating_sub(prev_gap_direct)
                        },
                        #[cfg(any(test, feature = "test-helpers"))]
                        &mut self.last_stats.origin_children_probed,
                    );
                    origins_changed |= base_changed;
                    if (rect_moved || base_changed) && self.scroll_origins.contains_key(key) {
                        for sp in spans {
                            if sp.new_outer_parent == Some(idx)
                                && validate_reused_span(items, sp, idx, &mut self.scroll_origins)
                            {
                                origins_changed = true;
                                break;
                            }
                        }
                    }
                }
                if !self.scroll_origins.is_empty() && let Some(p_idx) = ci.parent {
                    let pk: &str = &items[p_idx].key;
                    if let Some(o) = self.scroll_origins.get(pk)
                        && o.base != [0.0, 0.0]
                        && !coord_pair_in_range(
                            ci.item.rect,
                            [items[p_idx].item.rect[0], items[p_idx].item.rect[1]],
                            o.base,
                        )
                    {
                        self.scroll_origins.remove(pk);
                        origins_changed = true;
                    }
                }
                true
            });
            if !self.scroll_origins.is_empty() {
                for sp in spans {
                    if !sp.parent_same && let Some(p_idx) = sp.new_outer_parent {
                        origins_changed |= validate_reused_span(items, sp, p_idx, &mut self.scroll_origins);
                    }
                }
            }
            if origins_changed {
                return self.diff_cached_full(next, root_dir, root_lang, field_labels, false, None);
            }
        }
        // Tier 2: same length, identical span offsets and parents, and matching `(key, parent_key)`
        // at every non-reused index -> zero order scans and zero `sent.retain` scans.
        if prev.items_len == next.items.len()
            && spans.iter().all(|sp| sp.old_start == sp.new_start && sp.parent_same)
            && {
                let mut gc = 0usize;
                for_each_new_gap(next.items.len(), spans, |idx| {
                    let Some(g) = prev_gaps.get(gc) else { return false; };
                    if g.old_idx != idx { return false; }
                    gc += 1;
                    let (ok, nk): (&str, &str) = (&g.key, &next.items[idx].key);
                    let opk: &str = &g.parent_key;
                    ok == nk && opk == parent_key(&next.items, idx)
                }) && gc == prev_gaps.len()
            }
        {
            let empty = self.scratch.empty_key();
            let mut upserts = Vec::new();
            #[cfg(any(test, feature = "test-helpers"))] let mut sent_compared = 0usize;
            for_each_new_gap(next.items.len(), spans, |idx| {
                let pk = parent_rc(&next.items, idx, &empty);
                upsert_one(&mut self.sent, &self.scroll_origins, &next.items, idx, pk, &mut upserts, #[cfg(any(test, feature = "test-helpers"))] &mut sent_compared);
                true
            });
            #[cfg(any(test, feature = "test-helpers"))] { self.last_stats = super::PatchDiffStats { tier: 2, sent_compared, orders_rebuilt: 0, origin_children_probed: self.last_stats.origin_children_probed }; }
            let meta = self.update_root_meta(Some(root_dir), Some(root_lang), Some(field_labels));
            return build_patch_value(Vec::new(), upserts, Vec::new(), Some(root_dir), Some(root_lang), Some(field_labels), meta, None);
        }
        self.diff_cached_tier3(cache, root_dir, root_lang, field_labels)
    }

    fn diff_cached_tier3(
        &mut self,
        cache: &MirrorTreeCache,
        root_dir: &'static str,
        root_lang: Option<&str>,
        field_labels: (&str, &str),
    ) -> Option<Value> {
        let (prev, next, spans, prev_gaps) = (cache.prev_meta(), cache.cur_buf(), cache.reused_spans(), cache.prev_gaps());
        let drop_epoch = self.bump_epoch();
        self.scratch.old_spans.clear();
        self.scratch.old_spans.reserve(spans.len());
        let (mut sorted, mut prev_os) = (true, 0usize);
        for sp in spans {
            if sp.old_start < prev_os { sorted = false; }
            prev_os = sp.old_start;
            self.scratch.old_spans.push((sp.old_start, sp.len));
        }
        if !sorted {
            rune_core::sort::small_sort_unstable_by(&mut self.scratch.old_spans, |a, b| a.0 < b.0);
        }
        let mut check_end = 0usize;
        for &(s, l) in &self.scratch.old_spans {
            if s < check_end || s + l > prev.items_len {
                return self.diff_cached_full(next, root_dir, root_lang, field_labels, false, None);
            }
            check_end = s + l;
        }
        // Mark the `K_old` non-reused previous keys so we can detect duplicate keys against the
        // retained reused set in `O(K_old + K_new)` before mutating any item or order entry.
        let mut gc = 0usize;
        let gaps_ok = for_each_old_gap(prev.items_len, &self.scratch.old_spans, |oi| {
            let Some(g) = prev_gaps.get(gc) else { return false; };
            if g.old_idx != oi { return false; }
            gc += 1;
            let ks: &str = &g.key;
            if let Some(e) = self.sent.get_mut(ks) { e.drop_epoch = drop_epoch; }
            true
        }) && gc == prev_gaps.len();
        if !gaps_ok {
            return self.diff_cached_full(next, root_dir, root_lang, field_labels, false, None);
        }
        if !spans.iter().all(|sp| sp.old_outer_parent.is_none_or(|p| cache.prev_item_meta(p).is_some())) {
            return self.diff_cached_full(next, root_dir, root_lang, field_labels, false, None);
        }
        self.scratch.key_seen.clear();
        let unique = for_each_new_gap(next.items.len(), spans, |ni| {
            let k = &next.items[ni].key;
            let ks: &str = k;
            if self.scratch.key_seen.insert(Rc::clone(k), (ni, 0)).is_some()
                || self.sent.get(ks).is_some_and(|e| e.drop_epoch != drop_epoch)
            {
                return false;
            }
            true
        });
        if !unique {
            self.scratch.key_seen.clear();
            return self.diff_cached_full(next, root_dir, root_lang, field_labels, false, None);
        }

        let empty = self.scratch.empty_key();
        let mut upserts = Vec::new();
        #[cfg(any(test, feature = "test-helpers"))] let mut sent_compared = 0usize;
        let mut cur = 0usize;
        for sp in spans {
            for ni in cur..sp.new_start {
                let pk = parent_rc(&next.items, ni, &empty);
                upsert_one(&mut self.sent, &self.scroll_origins, &next.items, ni, pk, &mut upserts, #[cfg(any(test, feature = "test-helpers"))] &mut sent_compared);
            }
            if !sp.parent_same {
                let new_pk = opt_parent_rc(&next.items, sp.new_outer_parent, &empty);
                let need_upsert = !origins_match(cache, &next.items, sp.old_outer_parent, sp.new_outer_parent, &self.scroll_origins);
                for ni in sp.new_start..sp.new_start + sp.len {
                    if next.items[ni].parent == sp.new_outer_parent {
                        if need_upsert {
                            upsert_one(&mut self.sent, &self.scroll_origins, &next.items, ni, new_pk, &mut upserts, #[cfg(any(test, feature = "test-helpers"))] &mut sent_compared);
                        } else if let Some(entry) = self.sent.get_mut(&*next.items[ni].key)
                            && entry.parent_key != *new_pk
                        {
                            entry.parent_key = Rc::clone(new_pk);
                        }
                    }
                }
            }
            cur = sp.new_start + sp.len;
        }
        for ni in cur..next.items.len() {
            let pk = parent_rc(&next.items, ni, &empty);
            upsert_one(&mut self.sent, &self.scroll_origins, &next.items, ni, pk, &mut upserts, #[cfg(any(test, feature = "test-helpers"))] &mut sent_compared);
        }
        let DiffScratch { key_seen, parent_slot, order_parents_rc, order_lists, .. } = &mut self.scratch;
        parent_slot.clear();
        order_parents_rc.clear();
        let mark = |parent_slot: &mut HashMap<Rc<str>, usize>, pk: &Rc<str>| {
            let ps: &str = pk;
            if !parent_slot.contains_key(ps) { parent_slot.insert(Rc::clone(pk), usize::MAX); }
        };
        let mut removed = Vec::new();
        for g in prev_gaps {
            let ok = &g.key;
            let oks: &str = ok;
            mark(parent_slot, &g.parent_key);
            if self.orders.contains_key(oks) { mark(parent_slot, ok); }
            if !key_seen.contains_key(oks) {
                self.sent.remove(oks);
                self.scroll_origins.remove(oks);
                removed.push(oks.to_owned());
            }
        }
        rune_core::sort::small_sort_unstable_by(&mut removed, |a, b| a < b);
        for_each_new_gap(next.items.len(), spans, |ni| {
            mark(parent_slot, parent_rc(&next.items, ni, &empty));
            true
        });
        let (mut prev_oe, mut prev_ne) = (0usize, 0usize);
        for sp in spans {
            let opk = sp.old_outer_parent.and_then(|p| cache.prev_item_meta(p).map(|(k, _)| k)).unwrap_or(&empty);
            let npk = opt_parent_rc(&next.items, sp.new_outer_parent, &empty);
            let (os, ns): (&str, &str) = (opk, npk);
            if os != ns || sp.old_start != sp.new_start || sp.old_start != prev_oe || sp.new_start != prev_ne {
                mark(parent_slot, opk);
                mark(parent_slot, npk);
            }
            prev_oe = sp.old_start + sp.len;
            prev_ne = sp.new_start + sp.len;
        }

        let mut changed_orders = Vec::new();
        if !parent_slot.is_empty() {
            let (mut k, mut s_idx) = (0usize, 0usize);
            while k < next.items.len() {
                while s_idx < spans.len() && spans[s_idx].new_start + spans[s_idx].len <= k { s_idx += 1; }
                let in_span = spans.get(s_idx).filter(|sp| k >= sp.new_start);
                if let Some(sp) = in_span && k == sp.new_start {
                    let sp_end = sp.new_start + sp.len;
                    let ok: &str = sp.new_outer_parent.map_or("", |p| &next.items[p].key);
                    let first_skip = next.items[k].skip_len.max(1) as usize;
                    let first_k: &str = &next.items[k].key;
                    let closed_clean = first_skip == 1 || (k + first_skip <= sp_end && !parent_slot.contains_key(first_k));
                    if !parent_slot.contains_key(ok) && closed_clean {
                        k = sp_end;
                        continue;
                    }
                }
                let pk = parent_key(&next.items, k);
                if let Some(slot_ref) = parent_slot.get_mut(pk) {
                    if *slot_ref == usize::MAX {
                        let slot = order_parents_rc.len();
                        *slot_ref = slot;
                        order_parents_rc.push(Rc::clone(parent_rc(&next.items, k, &empty)));
                        if slot == order_lists.len() { order_lists.push(Vec::new()); } else { order_lists[slot].clear(); }
                    }
                    order_lists[*slot_ref].push(k);
                }
                if let Some(sp) = in_span {
                    let skip = next.items[k].skip_len.max(1) as usize;
                    let ks: &str = &next.items[k].key;
                    if skip > 1 && k + skip <= sp.new_start + sp.len && !parent_slot.contains_key(ks) {
                        k += skip;
                        continue;
                    }
                }
                k += 1;
            }
            for (slot, pk_rc) in order_parents_rc.iter().enumerate() {
                sync_order_entry(&mut self.orders, pk_rc, &order_lists[slot], &next.items, 0, &mut changed_orders);
            }
            for (pk_rc, &slot) in parent_slot.iter() {
                if slot == usize::MAX {
                    let ps: &str = pk_rc;
                    self.orders.remove(ps);
                }
            }
        }
        #[cfg(any(test, feature = "test-helpers"))] { self.last_stats = super::PatchDiffStats { tier: 3, sent_compared, orders_rebuilt: order_parents_rc.len(), origin_children_probed: self.last_stats.origin_children_probed }; }
        self.scratch.clear_rc_maps();
        self.sent_has_dup_keys = false;
        let meta = self.update_root_meta(Some(root_dir), Some(root_lang), Some(field_labels));
        build_patch_value(removed, upserts, changed_orders, Some(root_dir), Some(root_lang), Some(field_labels), meta, None)
    }

    fn diff_cached_full(
        &mut self,
        next: &CachedBuf,
        root_dir: &'static str,
        root_lang: Option<&str>,
        field_labels: (&str, &str),
        update_origins: bool,
        masked_paths: Option<&HashSet<&str>>,
    ) -> Option<Value> {
        let items = &next.items;
        let epoch = self.bump_epoch();
        let empty = self.scratch.empty_key();
        let DiffScratch { is_final, order_parents_rc, order_lists, upsert_order, parent_slot, key_seen, .. } = &mut self.scratch;
        is_final.clear(); is_final.resize(items.len(), true);
        order_parents_rc.clear();
        upsert_order.clear();
        parent_slot.clear();
        key_seen.clear();
        for idx in 0..items.len() {
            let key = &items[idx].key;
            let pkey = parent_rc(items, idx, &empty);
            let pks: &str = pkey;
            let slot = match parent_slot.get(pks).copied() {
                Some(slot) => slot,
                None => {
                    let slot = order_parents_rc.len();
                    order_parents_rc.push(Rc::clone(pkey));
                    if slot == order_lists.len() { order_lists.push(Vec::new()); } else { order_lists[slot].clear(); }
                    parent_slot.insert(Rc::clone(pkey), slot);
                    slot
                }
            };
            if let Some((prev_idx, old_slot)) = key_seen.insert(Rc::clone(key), (idx, slot)) {
                is_final[prev_idx] = false;
                let ks: &str = key;
                order_lists[old_slot].retain(|&other| {
                    let os: &str = &items[other].key;
                    os != ks
                });
            } else {
                upsert_order.push(idx);
            }
            order_lists[slot].push(idx);
        }
        let has_dup = key_seen.len() < items.len();
        if update_origins && !self.sent.is_empty() {
            for (idx, ci) in items.iter().enumerate() {
                if !is_final[idx] { continue; }
                let ks: &str = &ci.key;
                if ci.item.scroll.is_none()
                    && (self.scroll_origins.is_empty() || !self.scroll_origins.contains_key(ks))
                {
                    continue;
                }
                let children = parent_slot
                    .get(ks)
                    .map_or(&[][..], |&slot| order_lists[slot].as_slice());
                evaluate_scroller(
                    ks,
                    [ci.item.rect[0], ci.item.rect[1]],
                    ci.item.scroll,
                    &self.sent,
                    &mut self.scroll_origins,
                    children.iter().map(|&c| (&*items[c].key, items[c].item.rect)),
                    || 0,
                    #[cfg(any(test, feature = "test-helpers"))]
                    &mut self.last_stats.origin_children_probed,
                );
            }
        }
        #[cfg(any(test, feature = "test-helpers"))] let mut sent_compared = 0usize;
        for (idx, ci) in items.iter().enumerate() {
            if !is_final[idx] { continue; }
            let pk_rc = parent_rc(items, idx, &empty);
            let origin = parent_origin(items, idx);
            let parent_base = base_of(&self.scroll_origins, pk_rc);
            let ks: &str = &ci.key;
            let scroll_base = base_of(&self.scroll_origins, ks);
            #[cfg(any(test, feature = "test-helpers"))] { sent_compared += 1; }
            if let Some(entry) = self.sent.get_mut(ks) {
                entry.seen_epoch = epoch;
                entry.masked = false;
                if entry.parent_key != *pk_rc {
                    entry.parent_key = Rc::clone(pk_rc);
                }
                if !entry.item.matches_ref(&ci.item, origin, parent_base, scroll_base) {
                    entry.item = SentItem::from_owned((*ci.item).clone(), origin, parent_base, scroll_base);
                    entry.dirty_epoch = epoch;
                }
            } else {
                self.sent.insert(
                    ks.to_owned(),
                    SentEntry { item: SentItem::from_owned((*ci.item).clone(), origin, parent_base, scroll_base), parent_key: Rc::clone(pk_rc), seen_epoch: epoch, dirty_epoch: epoch, drop_epoch: 0, masked: false },
                );
            }
        }
        let mut removed = Vec::new();
        let mut has_masked = false;
        self.sent.retain(|k, entry| {
            if entry.seen_epoch == epoch {
                true
            } else if masked_paths.is_some_and(|set| set.contains(entry.item.path())) {
                entry.masked = true;
                has_masked = true;
                true
            } else {
                removed.push(k.clone());
                false
            }
        });
        if has_masked {
            let mut orphans = Vec::new();
            loop {
                orphans.clear();
                for (k, entry) in &self.sent {
                    if entry.masked
                        && !entry.parent_key.is_empty()
                        && !self.sent.contains_key(entry.parent_key.as_ref())
                    {
                        orphans.push(k.clone());
                    }
                }
                if orphans.is_empty() {
                    break;
                }
                for k in orphans.drain(..) {
                    self.sent.remove(&k);
                    removed.push(k);
                }
            }
            has_masked = self.sent.values().any(|entry| entry.masked);
        }
        prune_scroll_origins(&mut self.scroll_origins, &self.sent);
        rune_core::sort::small_sort_unstable_by(&mut removed, |a, b| a < b);
        let mut upserts = Vec::new();
        for &idx in upsert_order.iter() {
            let ks: &str = &items[idx].key;
            if let Some(entry) = self.sent.get(ks) && entry.dirty_epoch == epoch {
                upserts.push(entry.item.to_patch_json());
            }
        }
        let mut changed_orders = Vec::new();
        if !has_masked {
            for (slot, pk_rc) in order_parents_rc.iter().enumerate() {
                sync_order_entry(&mut self.orders, pk_rc, &order_lists[slot], items, epoch, &mut changed_orders);
            }
        } else {
            for (slot, pk_rc) in order_parents_rc.iter().enumerate() {
                let pks: &str = pk_rc;
                let mut desired: Vec<String> = self
                    .orders
                    .get(pks)
                    .map(|existing| {
                        existing
                            .children
                            .iter()
                            .filter(|c| self.sent.get(c.as_str()).is_some_and(|e| e.masked && e.parent_key.as_ref() == pks))
                            .cloned()
                            .collect()
                    })
                    .unwrap_or_default();
                if desired.is_empty() {
                    sync_order_entry(&mut self.orders, pks, &order_lists[slot], items, epoch, &mut changed_orders);
                    continue;
                }
                let next_indices = &order_lists[slot];
                desired.reserve(next_indices.len());
                for &ci in next_indices {
                    desired.push(items[ci].key.to_string());
                }
                if let Some(entry) = self.orders.get_mut(pks) {
                    entry.seen_epoch = epoch;
                    if entry.children != desired {
                        entry.children = desired;
                        changed_orders.push((pks.to_owned(), json!(&entry.children)));
                    }
                }
            }
            let sent = &self.sent;
            for (pk, entry) in &mut self.orders {
                if entry.seen_epoch == epoch {
                    continue;
                }
                let pk_str = pk.as_str();
                if !pk_str.is_empty() && !sent.contains_key(pk_str) {
                    continue;
                }
                entry.children.retain(|c| sent.get(c.as_str()).is_some_and(|e| e.masked && e.parent_key.as_ref() == pk_str));
                if !entry.children.is_empty() {
                    entry.seen_epoch = epoch;
                }
            }
        }
        self.orders.retain(|_, entry| entry.seen_epoch == epoch);
        #[cfg(any(test, feature = "test-helpers"))] { self.last_stats = super::PatchDiffStats { tier: 0, sent_compared, orders_rebuilt: order_parents_rc.len(), origin_children_probed: self.last_stats.origin_children_probed }; }
        self.scratch.clear_rc_maps();
        self.sent_has_dup_keys = has_dup;
        let meta = self.update_root_meta(Some(root_dir), Some(root_lang), Some(field_labels));
        let masked_out = if has_masked {
            let mut next_masked = Vec::new();
            for (k, entry) in &self.sent {
                if entry.masked
                    && (entry.parent_key.is_empty()
                        || !self.sent.get(entry.parent_key.as_ref()).is_some_and(|p| p.masked))
                {
                    next_masked.push(k.clone());
                }
            }
            rune_core::sort::small_sort_unstable_by(&mut next_masked, |a, b| a < b);
            if next_masked != self.masked_roots {
                self.masked_roots = next_masked;
                Some(self.masked_roots.as_slice())
            } else {
                None
            }
        } else if !self.masked_roots.is_empty() {
            self.masked_roots.clear();
            Some(self.masked_roots.as_slice())
        } else {
            None
        };
        build_patch_value(removed, upserts, changed_orders, Some(root_dir), Some(root_lang), Some(field_labels), meta, masked_out)
    }
}
