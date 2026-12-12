//! Keyed incremental diffing for the web accessibility mirror.
//!
//! Caches previously sent items (in parent-relative coordinates, keyed by `"{tag}:{path}"`) and
//! per-parent child key orders in place so scroll settle and single-element edits are O(changed)
//! without double-cloning every `A11yItem` or rebuilding both `HashMap`s on every flush.
#![cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]

use std::borrow::Cow;

use serde_json::{Value, json};

use super::{A11yItem, round1};
use crate::runtime::HashMap;

#[inline]
pub(super) fn clean_zero(v: f32) -> f32 {
    if v == 0.0 { 0.0 } else { v }
}

/// HTML tag `bridge.js` creates for `item`.
pub(crate) fn item_tag(item: &A11yItem) -> Cow<'static, str> {
    match item.kind {
        "group" | "textbox" => Cow::Borrowed(item.tag.unwrap_or("div")),
        "heading" => match item.level.unwrap_or(2) {
            1 => Cow::Borrowed("h1"),
            2 => Cow::Borrowed("h2"),
            3 => Cow::Borrowed("h3"),
            4 => Cow::Borrowed("h4"),
            5 => Cow::Borrowed("h5"),
            6 => Cow::Borrowed("h6"),
            n => Cow::Owned(format!("h{n}")),
        },
        "button" => Cow::Borrowed("button"),
        "link" => Cow::Borrowed("a"),
        "image" | "progressbar" | "scroll_x" => Cow::Borrowed("div"),
        _ => Cow::Borrowed("p"),
    }
}

/// Appends the stable DOM-node map key matching `bridge.js` (`"${tag}:${item.p}"`, suffixed with
/// `\x1f${item.ca}` for custom accessibility action buttons) into `out` and returns its byte span.
fn push_item_key(out: &mut String, item: &A11yItem) -> (usize, usize) {
    let start = out.len();
    let tag = item_tag(item);
    out.push_str(&tag);
    out.push(':');
    out.push_str(&item.path);
    if let Some(ca) = item.custom_action.as_deref() {
        out.push('\x1f');
        out.push_str(ca);
    }
    (start, out.len())
}

/// Stable DOM-node map key matching `bridge.js` (`"${tag}:${item.p}"`, suffixed with
/// `\x1f${item.ca}` for custom accessibility action buttons).
#[cfg(test)]
pub(crate) fn item_key(item: &A11yItem) -> String {
    let mut out = String::new();
    let _ = push_item_key(&mut out, item);
    out
}

/// An [`A11yItem`] as it was last sent, in the coordinates a patch carries: `rect` and `scroll`
/// are parent-relative (and rounded to 0.1 px), and `parent` is cleared because a patch upserts
/// into a parent's child order instead of restating it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SentItem(A11yItem);

impl SentItem {
    #[inline]
    fn normalize_item(mut item: A11yItem, parent_origin: [f32; 2]) -> Self {
        item.rect = [
            clean_zero(round1(item.rect[0] - parent_origin[0])),
            clean_zero(round1(item.rect[1] - parent_origin[1])),
            clean_zero(item.rect[2]),
            clean_zero(item.rect[3]),
        ];
        item.scroll = item.scroll.map(|[x, y]| [clean_zero(x), clean_zero(y)]);
        item.parent = None;
        Self(item)
    }

    pub(crate) fn from_owned(item: A11yItem, parent_origin: [f32; 2]) -> Self {
        Self::normalize_item(item, parent_origin)
    }

    #[cfg(test)]
    pub(crate) fn from_item(item: &A11yItem, parent_origin: [f32; 2]) -> Self {
        Self::normalize_item(item.clone(), parent_origin)
    }

    /// Compares a cached normalized `SentItem` against a borrowed `A11yItem` without cloning it.
    #[cfg(test)]
    fn matches_borrowed(&self, item: &A11yItem, parent_origin: [f32; 2]) -> bool {
        let a = &self.0;
        let rect = [
            clean_zero(round1(item.rect[0] - parent_origin[0])),
            clean_zero(round1(item.rect[1] - parent_origin[1])),
            clean_zero(item.rect[2]),
            clean_zero(item.rect[3]),
        ];
        let scroll = item.scroll.map(|[x, y]| [clean_zero(x), clean_zero(y)]);
        a.kind == item.kind
            && a.rect == rect
            && a.scroll == scroll
            && a.font_size == item.font_size
            && a.level == item.level
            && a.expanded == item.expanded
            && a.tag == item.tag
            && a.role == item.role
            && a.selectable == item.selectable
            && a.pressed == item.pressed
            && a.selected == item.selected
            && a.checked == item.checked
            && a.set == item.set
            && a.live == item.live
            && a.range == item.range
            && a.disabled == item.disabled
            && a.busy == item.busy
            && a.dir == item.dir
            && a.secure == item.secure
            && a.path == item.path
            && a.text == item.text
            && a.description == item.description
            && a.value == item.value
            && a.value_text == item.value_text
            && a.id == item.id
            && a.href == item.href
            && a.custom_action == item.custom_action
            && a.test_id == item.test_id
            && a.font == item.font
            && a.aria == item.aria
            && a.runs == item.runs
    }

    pub(crate) fn to_patch_json(&self) -> Value {
        Value::Object(item_json_fields(&self.0, None))
    }
}

/// The JSON fields `bridge.js` reads for one item; `parent` overrides the item's own `parent` for
/// the full-tree dump (a patch upsert clears it, since it stands in its parent's child order).
pub(super) fn item_json_fields(it: &A11yItem, parent: Option<usize>) -> serde_json::Map<String, Value> {
    let mut obj = serde_json::Map::new();
    let aria = &it.aria;
    obj.insert("k".into(), json!(it.kind));
    obj.insert("p".into(), json!(it.path));
    obj.insert("r".into(), json!(it.rect));
    if it.font_size != 0.0 { obj.insert("s".into(), json!(it.font_size)); }
    if let Some(l) = it.level { obj.insert("l".into(), json!(l)); }
    if let Some(x) = it.expanded { obj.insert("x".into(), json!(x)); }
    if !it.text.is_empty() { obj.insert("t".into(), json!(it.text)); }
    if !it.description.is_empty() { obj.insert("d".into(), json!(it.description)); }
    if !it.value.is_empty() { obj.insert("v".into(), json!(it.value)); }
    if let Some(pr) = it.pressed { obj.insert("pr".into(), json!(pr)); }
    if let Some(s) = it.selected { obj.insert("se".into(), json!(s)); }
    if let Some(c) = it.checked { obj.insert("c".into(), json!(c)); }
    if let Some((pos, size)) = it.set {
        obj.insert("n".into(), match size {
            Some(n) => json!([pos, n]),
            None => json!([pos, -1]),
        });
    }
    if let Some(lv) = it.live { obj.insert("lv".into(), json!(lv)); }
    if let Some([min, max, val]) = it.range { obj.insert("rg".into(), json!([min, max, val])); }
    if !it.value_text.is_empty() { obj.insert("vt".into(), json!(it.value_text)); }
    if it.disabled { obj.insert("dis".into(), json!(true)); }
    if it.busy { obj.insert("b".into(), json!(true)); }
    if let Some(g) = it.tag { obj.insert("g".into(), json!(g)); }
    if let Some(o) = it.role { obj.insert("o".into(), json!(o)); }
    if let Some(a) = parent { obj.insert("a".into(), json!(a)); }
    if let Some(id) = it.id.as_deref() { obj.insert("i".into(), json!(id)); }
    if let Some(h) = it.href.as_deref() { obj.insert("h".into(), json!(h)); }
    if let Some(f) = it.font.as_ref() {
        let arr = match f.text_transform {
            Some(tt) => json!([f.family, f.weight, f.line_height, f.tracking, f.italic, f.align, tt]),
            None => json!([f.family, f.weight, f.line_height, f.tracking, f.italic, f.align]),
        };
        obj.insert("f".into(), arr);
    }
    if it.selectable { obj.insert("e".into(), json!(true)); }
    if let Some([sx, sy]) = it.scroll {
        obj.insert("sc".into(), json!([clean_zero(sx), clean_zero(sy)]));
    }
    if aria.multiselectable() { obj.insert("ms".into(), json!(true)); }
    if aria.required() { obj.insert("rq".into(), json!(true)); }
    if aria.multiline() { obj.insert("ml".into(), json!(true)); }
    if aria.read_only() { obj.insert("ro".into(), json!(true)); }
    if aria.invalid() { obj.insert("inv".into(), json!(true)); }
    if let Some(so) = aria.sorted_aria() { obj.insert("so".into(), json!(so)); }
    if let Some(rd) = aria.role_description.as_deref() { obj.insert("rd".into(), json!(rd)); }
    if let Some(ph) = aria.placeholder.as_deref() { obj.insert("ph".into(), json!(ph)); }
    if let Some(ks) = aria.shortcut.as_deref() { obj.insert("ks".into(), json!(ks)); }
    if let Some(hp) = aria.has_popup { obj.insert("hp".into(), json!(hp.as_aria())); }
    if let Some(or) = aria.orientation { obj.insert("or".into(), json!(or.as_aria())); }
    if let Some(ac) = aria.auto_complete { obj.insert("ac".into(), json!(ac.as_aria())); }
    if let Some(cu) = aria.current { obj.insert("cu".into(), json!(cu.as_aria())); }
    if let Some(ct) = aria.controls.as_deref() { obj.insert("ct".into(), json!(ct)); }
    if let Some(ow) = aria.owns.as_deref() { obj.insert("ow".into(), json!(ow)); }
    if let Some(rc) = aria.row_count { obj.insert("rc".into(), json!(rc)); }
    if let Some(cc) = aria.column_count { obj.insert("cc".into(), json!(cc)); }
    if let Some(ri) = aria.row_index { obj.insert("ri".into(), json!(ri)); }
    if let Some(ci) = aria.column_index { obj.insert("ci".into(), json!(ci)); }
    if let Some(rs) = aria.row_span { obj.insert("rs".into(), json!(rs.get())); }
    if let Some(cs) = aria.column_span { obj.insert("cs".into(), json!(cs.get())); }
    if let Some(st) = aria.list_start { obj.insert("st".into(), json!(st)); }
    if let Some(dir) = it.dir {
        obj.insert("dir".into(), json!(dir));
    }
    if let Some(ca) = it.custom_action.as_deref() {
        obj.insert("ca".into(), json!(ca));
    }
    if let Some(ti) = it.test_id.as_deref() {
        obj.insert("ti".into(), json!(ti));
    }
    if it.secure {
        obj.insert("sec".into(), json!(true));
    }
    if !it.runs.is_empty() {
        let out: Vec<Value> = it.runs.iter().map(|r| {
            let mut ro = serde_json::Map::new();
            ro.insert("t".into(), json!(r.text));
            if let Some(h) = &r.href { ro.insert("h".into(), json!(h)); }
            if let Some(p) = &r.path { ro.insert("p".into(), json!(p)); }
            if let Some(i) = r.link { ro.insert("i".into(), json!(i)); }
            if let Some(d) = &r.description { ro.insert("d".into(), json!(d)); }
            if let Some(rect) = r.rect { ro.insert("r".into(), json!(rect)); }
            Value::Object(ro)
        }).collect();
        obj.insert("u".into(), Value::Array(out));
    }
    obj
}

struct SentEntry {
    item: SentItem,
    seen_epoch: u64,
    dirty_epoch: u64,
}

struct OrderEntry {
    children: Vec<String>,
    seen_epoch: u64,
}

/// Reusable scratch buffers kept across flushes so steady diffs avoid per-item `String` and
/// per-flush `HashMap` allocations.
#[derive(Default)]
struct DiffScratch {
    key_arena: String,
    key_spans: Vec<(usize, usize)>,
    origins: Vec<[f32; 2]>,
    parent_spans: Vec<(usize, usize)>,
    /// Ordered list of distinct parent spans observed in this pass (`(start, len)` in `key_arena`).
    order_parents: Vec<(usize, usize)>,
    /// Per-parent child item indices (`key_spans` indices), reusing inner `Vec` capacities.
    order_lists: Vec<Vec<usize>>,
    /// First-seen item indices whose keys may need an upsert check.
    upsert_order: Vec<usize>,
}

/// Previously sent web accessibility mirror state, used to emit compact incremental patches.
#[derive(Default)]
pub(crate) struct PatchState {
    epoch: u64,
    sent: HashMap<String, SentEntry>,
    /// Child key lists per parent key (`""` for the mirror root, `"{tag}:{path}"` for containers).
    orders: HashMap<String, OrderEntry>,
    root_dir: Option<&'static str>,
    root_lang: Option<String>,
    scratch: DiffScratch,
}

impl PatchState {
    /// Diffs `items` against the previously sent state and updates the cache.
    /// Returns `None` when nothing changed, or a patch object `{ "p": 1, "d"?, "u"?, "o"? }`.
    #[cfg(test)]
    pub(crate) fn diff(&mut self, items: &[A11yItem]) -> Option<Value> {
        self.diff_borrowed(items, None, None)
    }

    /// Diffs owned `items` together with the mirror root's `dir` and optional BCP 47 `lang`,
    /// moving changed items directly into the cache without cloning unchanged or changed entries.
    pub(crate) fn diff_owned_with_root(
        &mut self,
        items: Vec<A11yItem>,
        root_dir: &'static str,
        root_lang: Option<&str>,
    ) -> Option<Value> {
        self.diff_owned(items, Some(root_dir), Some(root_lang))
    }

    fn prepare_scratch(&mut self, items: &[A11yItem]) -> u64 {
        self.epoch = self.epoch.wrapping_add(1);
        if self.epoch == 0 {
            self.epoch = 1;
            for entry in self.sent.values_mut() {
                entry.seen_epoch = 0;
                entry.dirty_epoch = 0;
            }
            for entry in self.orders.values_mut() {
                entry.seen_epoch = 0;
            }
        }
        let s = &mut self.scratch;
        s.key_arena.clear();
        s.key_spans.clear();
        s.origins.clear();
        s.parent_spans.clear();
        s.order_parents.clear();
        s.upsert_order.clear();
        s.key_spans.reserve(items.len());
        s.origins.reserve(items.len());
        s.parent_spans.reserve(items.len());
        for item in items {
            let span = push_item_key(&mut s.key_arena, item);
            s.key_spans.push(span);
        }
        for item in items {
            let (origin, pspan) = match item.parent {
                Some(p) => ([items[p].rect[0], items[p].rect[1]], s.key_spans[p]),
                None => ([0.0, 0.0], (0, 0)),
            };
            s.origins.push(origin);
            s.parent_spans.push(pspan);
        }
        self.epoch
    }

    fn diff_owned(
        &mut self,
        items: Vec<A11yItem>,
        next_root_dir: Option<&'static str>,
        next_root_lang: Option<Option<&str>>,
    ) -> Option<Value> {
        let epoch = self.prepare_scratch(&items);
        {
            let DiffScratch {
                key_arena,
                key_spans,
                origins,
                parent_spans,
                order_parents,
                order_lists,
                upsert_order,
            } = &mut self.scratch;
            let key_arena: &str = key_arena.as_str();
            let mut parent_slot: HashMap<&str, usize> = HashMap::default();
            let mut key_parent_slot: HashMap<&str, usize> = HashMap::default();

            for (idx, item) in items.into_iter().enumerate() {
                let (ks, ke) = key_spans[idx];
                let key = &key_arena[ks..ke];
                let (ps, pe) = parent_spans[idx];
                let parent_key = &key_arena[ps..pe];
                let origin = origins[idx];
                let slot = match parent_slot.get(parent_key).copied() {
                    Some(slot) => slot,
                    None => {
                        let slot = order_parents.len();
                        order_parents.push((ps, pe));
                        if slot == order_lists.len() {
                            order_lists.push(Vec::new());
                        } else {
                            order_lists[slot].clear();
                        }
                        parent_slot.insert(parent_key, slot);
                        slot
                    }
                };
                let is_dup = if let Some(old_slot) = key_parent_slot.insert(key, slot) {
                    order_lists[old_slot].retain(|&other| {
                        let (os, oe) = key_spans[other];
                        &key_arena[os..oe] != key
                    });
                    true
                } else {
                    upsert_order.push(idx);
                    false
                };
                order_lists[slot].push(idx);

                let normalized = SentItem::from_owned(item, origin);
                if let Some(entry) = self.sent.get_mut(key) {
                    entry.seen_epoch = epoch;
                    if is_dup || entry.item != normalized {
                        entry.item = normalized;
                        entry.dirty_epoch = epoch;
                    }
                } else {
                    self.sent.insert(
                        key.to_owned(),
                        SentEntry { item: normalized, seen_epoch: epoch, dirty_epoch: epoch },
                    );
                }
            }
        }

        self.finish_diff(epoch, next_root_dir, next_root_lang)
    }

    #[cfg(test)]
    fn diff_borrowed(
        &mut self,
        items: &[A11yItem],
        next_root_dir: Option<&'static str>,
        next_root_lang: Option<Option<&str>>,
    ) -> Option<Value> {
        let epoch = self.prepare_scratch(items);
        {
            let DiffScratch {
                key_arena,
                key_spans,
                origins,
                parent_spans,
                order_parents,
                order_lists,
                upsert_order,
            } = &mut self.scratch;
            let key_arena: &str = key_arena.as_str();
            let mut parent_slot: HashMap<&str, usize> = HashMap::default();
            let mut key_parent_slot: HashMap<&str, usize> = HashMap::default();

            for (idx, item) in items.iter().enumerate() {
                let (ks, ke) = key_spans[idx];
                let key = &key_arena[ks..ke];
                let (ps, pe) = parent_spans[idx];
                let parent_key = &key_arena[ps..pe];
                let origin = origins[idx];
                let slot = match parent_slot.get(parent_key).copied() {
                    Some(slot) => slot,
                    None => {
                        let slot = order_parents.len();
                        order_parents.push((ps, pe));
                        if slot == order_lists.len() {
                            order_lists.push(Vec::new());
                        } else {
                            order_lists[slot].clear();
                        }
                        parent_slot.insert(parent_key, slot);
                        slot
                    }
                };
                let is_dup = if let Some(old_slot) = key_parent_slot.insert(key, slot) {
                    order_lists[old_slot].retain(|&other| {
                        let (os, oe) = key_spans[other];
                        &key_arena[os..oe] != key
                    });
                    true
                } else {
                    upsert_order.push(idx);
                    false
                };
                order_lists[slot].push(idx);

                if let Some(entry) = self.sent.get_mut(key) {
                    entry.seen_epoch = epoch;
                    if is_dup || !entry.item.matches_borrowed(item, origin) {
                        entry.item = SentItem::from_item(item, origin);
                        entry.dirty_epoch = epoch;
                    }
                } else {
                    self.sent.insert(
                        key.to_owned(),
                        SentEntry {
                            item: SentItem::from_item(item, origin),
                            seen_epoch: epoch,
                            dirty_epoch: epoch,
                        },
                    );
                }
            }
        }

        self.finish_diff(epoch, next_root_dir, next_root_lang)
    }

    fn finish_diff(
        &mut self,
        epoch: u64,
        next_root_dir: Option<&'static str>,
        next_root_lang: Option<Option<&str>>,
    ) -> Option<Value> {
        let mut removed: Vec<String> = Vec::new();
        self.sent.retain(|k, entry| {
            if entry.seen_epoch == epoch {
                true
            } else {
                removed.push(k.clone());
                false
            }
        });
        removed.sort_unstable();

        let s = &self.scratch;
        let mut upserts: Vec<Value> = Vec::new();
        for &idx in &s.upsert_order {
            let (ks, ke) = s.key_spans[idx];
            let key = &s.key_arena[ks..ke];
            if let Some(entry) = self.sent.get(key)
                && entry.dirty_epoch == epoch
            {
                upserts.push(entry.item.to_patch_json());
            }
        }

        let mut changed_orders = serde_json::Map::new();
        for (slot, &(ps, pe)) in s.order_parents.iter().enumerate() {
            let parent_key = &s.key_arena[ps..pe];
            let next_indices = &s.order_lists[slot];
            let same = self.orders.get_mut(parent_key).is_some_and(|existing| {
                existing.seen_epoch = epoch;
                existing.children.len() == next_indices.len()
                    && existing.children.iter().zip(next_indices.iter()).all(|(old_k, &ci)| {
                        let (cs, ce) = s.key_spans[ci];
                        old_k.as_str() == &s.key_arena[cs..ce]
                    })
            });
            if !same {
                let entry = if let Some(existing) = self.orders.get_mut(parent_key) {
                    existing.children.clear();
                    existing.seen_epoch = epoch;
                    existing
                } else {
                    self.orders.entry(parent_key.to_owned()).or_insert_with(|| OrderEntry {
                        children: Vec::with_capacity(next_indices.len()),
                        seen_epoch: epoch,
                    })
                };
                entry.children.reserve(next_indices.len());
                for &ci in next_indices {
                    let (cs, ce) = s.key_spans[ci];
                    entry.children.push(s.key_arena[cs..ce].to_owned());
                }
                changed_orders.insert(parent_key.to_owned(), json!(entry.children));
            }
        }
        self.orders.retain(|_, entry| entry.seen_epoch == epoch);

        let dir_changed = next_root_dir.is_some_and(|dir| self.root_dir != Some(dir));
        if let Some(dir) = next_root_dir {
            self.root_dir = Some(dir);
        }
        let lang_changed = next_root_lang.is_some_and(|lang| self.root_lang.as_deref() != lang);
        if let Some(lang) = next_root_lang
            && self.root_lang.as_deref() != lang
        {
            self.root_lang = lang.map(str::to_owned);
        }

        if removed.is_empty() && upserts.is_empty() && changed_orders.is_empty() && !dir_changed && !lang_changed {
            return None;
        }
        let mut patch = serde_json::Map::new();
        patch.insert("p".into(), json!(1));
        if dir_changed && let Some(dir) = next_root_dir {
            patch.insert("dir".into(), json!(dir));
        }
        if lang_changed && let Some(lang) = next_root_lang {
            patch.insert("lang".into(), json!(lang.unwrap_or("")));
        }
        if !removed.is_empty() {
            patch.insert("d".into(), json!(removed));
        }
        if !upserts.is_empty() {
            patch.insert("u".into(), Value::Array(upserts));
        }
        if !changed_orders.is_empty() {
            patch.insert("o".into(), Value::Object(changed_orders));
        }
        Some(Value::Object(patch))
    }
}

#[cfg(test)]
#[path = "patch_tests.rs"]
mod tests;