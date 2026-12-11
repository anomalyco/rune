//! Keyed incremental diffing for the web accessibility mirror.
//!
//! Caches previously sent items (in parent-relative coordinates, keyed by `"{tag}:{path}"`) and
//! per-parent child key orders so scroll settle and single-element edits emit compact patches
//! (`{ "p": 1, "d": [...], "u": [...], "o": {...} }`) instead of rebuilding and re-serializing
//! the entire scene.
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

/// Stable DOM-node map key matching `bridge.js` (`"${tag}:${item.p}"`, suffixed with
/// `\x1f${item.ca}` for custom accessibility action buttons).
pub(crate) fn item_key(item: &A11yItem) -> String {
    let tag = item_tag(item);
    let extra = item.custom_action.as_ref().map_or(0, |ca| 1 + ca.len());
    let mut out = String::with_capacity(tag.len() + 1 + item.path.len() + extra);
    out.push_str(&tag);
    out.push(':');
    out.push_str(&item.path);
    if let Some(ca) = item.custom_action.as_deref() {
        out.push('\x1f');
        out.push_str(ca);
    }
    out
}

/// An [`A11yItem`] as it was last sent, in the coordinates a patch carries: `rect` and `scroll`
/// are parent-relative (and rounded to 0.1 px), and `parent` is cleared because a patch upserts
/// into a parent's child order instead of restating it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SentItem(A11yItem);

impl SentItem {
    pub(crate) fn from_item(item: &A11yItem, parent_origin: [f32; 2]) -> Self {
        let mut item = item.clone();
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

/// Previously sent web accessibility mirror state, used to emit compact incremental patches.
#[derive(Default)]
pub(crate) struct PatchState {
    sent: HashMap<String, SentItem>,
    /// Child key lists per parent key (`""` for the mirror root, `"{tag}:{path}"` for containers).
    orders: HashMap<String, Vec<String>>,
    root_dir: Option<&'static str>,
    root_lang: Option<String>,
}

impl PatchState {
    /// Diffs `items` against the previously sent state and updates the cache.
    /// Returns `None` when nothing changed, or a patch object `{ "p": 1, "d"?, "u"?, "o"? }`.
    #[cfg(test)]
    pub(crate) fn diff(&mut self, items: &[A11yItem]) -> Option<Value> {
        self.diff_inner(items, None, None)
    }

    /// Diffs `items` together with the mirror root's `dir` (`"ltr"` or `"rtl"`) and optional
    /// BCP 47 `lang` tag (`""` emitted when a previously set `lang` is cleared).
    pub(crate) fn diff_with_root(
        &mut self,
        items: &[A11yItem],
        root_dir: &'static str,
        root_lang: Option<&str>,
    ) -> Option<Value> {
        self.diff_inner(items, Some(root_dir), Some(root_lang))
    }

    fn diff_inner(
        &mut self,
        items: &[A11yItem],
        next_root_dir: Option<&'static str>,
        next_root_lang: Option<Option<&str>>,
    ) -> Option<Value> {
        let keys: Vec<String> = items.iter().map(item_key).collect();
        let mut new_sent: HashMap<String, SentItem> = HashMap::default();
        new_sent.reserve(items.len());
        let mut new_orders: HashMap<String, Vec<String>> = HashMap::default();
        // Borrowed from `keys`, which outlives both: no per-item key or parent copies.
        let mut key_parent: HashMap<&str, &str> = HashMap::default();
        let mut upsert_order: Vec<&str> = Vec::with_capacity(items.len());

        for (idx, item) in items.iter().enumerate() {
            let key = &keys[idx];
            let parent_key = item.parent.map_or("", |p| keys[p].as_str());
            let parent_origin = item.parent.map_or([0.0, 0.0], |p| [items[p].rect[0], items[p].rect[1]]);
            let sent_item = SentItem::from_item(item, parent_origin);
            if let Some(old_parent) = key_parent.insert(key.as_str(), parent_key) {
                if let Some(siblings) = new_orders.get_mut(old_parent) {
                    siblings.retain(|k| k != key);
                }
            } else {
                upsert_order.push(key.as_str());
            }
            new_sent.insert(key.clone(), sent_item);
            // Look the parent up by `&str`; only its first child copies the key into the map.
            if let Some(siblings) = new_orders.get_mut(parent_key) {
                siblings.push(key.clone());
            } else {
                new_orders.insert(parent_key.to_owned(), vec![key.clone()]);
            }
        }

        let mut removed: Vec<String> = self.sent.keys()
            .filter(|k| !new_sent.contains_key(*k))
            .cloned()
            .collect();
        removed.sort_unstable();

        let mut upserts: Vec<Value> = Vec::new();
        for &key in &upsert_order {
            let next = &new_sent[key];
            if self.sent.get(key) != Some(next) {
                upserts.push(next.to_patch_json());
            }
        }

        let mut changed_orders = serde_json::Map::new();
        for (parent_key, next_children) in &new_orders {
            if self.orders.get(parent_key) != Some(next_children) {
                changed_orders.insert(parent_key.clone(), json!(next_children));
            }
        }

        self.sent = new_sent;
        self.orders = new_orders;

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
