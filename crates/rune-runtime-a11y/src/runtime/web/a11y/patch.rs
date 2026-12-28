//! Keyed incremental diffing for the web accessibility mirror.
//!
//! Caches previously sent items (in parent-relative coordinates, keyed by `"{tag}:{path}"`) and
//! per-parent child key orders in place so scroll settle and single-element edits are O(changed)
//! without double-cloning every `A11yItem` or rebuilding both `HashMap`s on every flush.
#![cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]

#[cfg(any(target_arch = "wasm32", any(test, feature = "test-helpers")))]
use std::borrow::Cow;
#[cfg(any(target_arch = "wasm32", any(test, feature = "test-helpers")))]
use std::rc::Rc;

#[cfg(any(test, feature = "test-helpers"))]
use rune_json::json;
use rune_json::{JsonError, JsonWriter, Value};

#[cfg(any(target_arch = "wasm32", any(test, feature = "test-helpers")))]
#[doc(hidden)] pub mod cached;
#[cfg(any(target_arch = "wasm32", any(test, feature = "test-helpers")))]
mod origins;
#[cfg(any(target_arch = "wasm32", any(test, feature = "test-helpers")))]
use self::origins::{ScrollOrigin, shift_scroll, shifted_coord};

use super::A11yItem;
#[cfg(any(target_arch = "wasm32", any(test, feature = "test-helpers")))]
use crate::runtime::HashMap;

#[cfg(any(target_arch = "wasm32", any(test, feature = "test-helpers")))]
#[doc(hidden)] pub const DEFAULT_TEXT_INPUT_LABEL: &str = "Text input";
#[cfg(any(target_arch = "wasm32", any(test, feature = "test-helpers")))]
#[doc(hidden)] pub const DEFAULT_PASSWORD_INPUT_LABEL: &str = "Password input";

/// Resolves the localized fallback labels for the web bridge's hidden text and password inputs,
/// borrowing static English defaults with zero allocations when unset or blank.
#[cfg(any(target_arch = "wasm32", any(test, feature = "test-helpers")))]
#[doc(hidden)] pub fn resolved_field_labels() -> (Cow<'static, str>, Cow<'static, str>) {
    let text = crate::labels::named(crate::Label::TextInput)
        .filter(|s| !s.trim().is_empty())
        .map(Cow::Owned)
        .unwrap_or(Cow::Borrowed(DEFAULT_TEXT_INPUT_LABEL));
    let password = crate::labels::named(crate::Label::PasswordInput)
        .filter(|s| !s.trim().is_empty())
        .map(Cow::Owned)
        .unwrap_or(Cow::Borrowed(DEFAULT_PASSWORD_INPUT_LABEL));
    (text, password)
}

#[inline]
#[doc(hidden)] pub fn clean_zero(v: f32) -> f32 {
    if v == 0.0 { 0.0 } else { v }
}

#[inline]
fn json_f32_1(v: f32) -> f64 {
    if !v.is_finite() { return 0.0; }
    let r = (f64::from(clean_zero(v)) * 10.0).round() / 10.0;
    if r == 0.0 { 0.0 } else { r }
}

/// Writes `v` matching `Value::Display` (non-finite floats serialize as `null`).
#[inline] fn write_f64(w: &mut JsonWriter<'_, String>, v: f64) -> Result<(), JsonError> {
    if v.is_finite() { w.f64(v) } else { w.null() }
}
#[inline] fn write_rect(w: &mut JsonWriter<'_, String>, key: &str, rect: [f32; 4]) -> Result<(), JsonError> {
    w.key(key)?; w.begin_array()?;
    for v in rect { w.f64(json_f32_1(v))?; }
    w.end_array()
}

/// HTML tag `bridge.js` creates for `item`.
#[cfg(any(target_arch = "wasm32", any(test, feature = "test-helpers")))]
#[doc(hidden)] pub fn item_tag(item: &A11yItem) -> Cow<'static, str> {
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
#[cfg(any(target_arch = "wasm32", any(test, feature = "test-helpers")))]
#[doc(hidden)] pub fn push_item_key(out: &mut String, item: &A11yItem) -> (usize, usize) {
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
#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn item_key(item: &A11yItem) -> String {
    let mut out = String::new();
    let _ = push_item_key(&mut out, item);
    out
}

/// An [`A11yItem`] as it was last sent, in the coordinates a patch carries: `rect` and `scroll`
/// are parent-relative (and rounded to 0.1 px), and `parent` is cleared because a patch upserts
/// into a parent's child order instead of restating it.
#[cfg(any(target_arch = "wasm32", any(test, feature = "test-helpers")))]
#[derive(Clone, Debug, PartialEq)]
#[doc(hidden)] pub struct SentItem(A11yItem);

#[cfg(any(target_arch = "wasm32", any(test, feature = "test-helpers")))]
impl SentItem {
    #[inline]
    #[doc(hidden)] pub fn from_owned(
        mut item: A11yItem,
        parent_origin: [f32; 2],
        parent_base: [f64; 2],
        scroll_base: [f64; 2],
    ) -> Self {
        item.rect = [
            shifted_coord(item.rect[0], parent_origin[0], parent_base[0]),
            shifted_coord(item.rect[1], parent_origin[1], parent_base[1]),
            clean_zero(item.rect[2]),
            clean_zero(item.rect[3]),
        ];
        item.scroll = shift_scroll(item.scroll, scroll_base);
        item.parent = None;
        Self(item)
    }

    #[inline]
    pub(super) fn scroll(&self) -> Option<[f32; 2]> {
        self.0.scroll
    }

    #[inline]
    pub(super) fn rect_xy(&self) -> [f32; 2] {
        [self.0.rect[0], self.0.rect[1]]
    }

    #[inline]
    pub(super) fn path(&self) -> &str {
        &self.0.path
    }

    #[inline] pub(super) fn as_item(&self) -> &A11yItem { &self.0 }

    /// Zero-clone equality against an unnormalized `raw` item shifted by `parent_origin` and
    /// `scroll_base`.
    #[doc(hidden)] pub fn matches_ref(
        &self,
        raw: &A11yItem,
        parent_origin: [f32; 2],
        parent_base: [f64; 2],
        scroll_base: [f64; 2],
    ) -> bool {
        let expected_rect = [
            shifted_coord(raw.rect[0], parent_origin[0], parent_base[0]),
            shifted_coord(raw.rect[1], parent_origin[1], parent_base[1]),
            raw.rect[2],
            raw.rect[3],
        ];
        let expected_scroll = shift_scroll(raw.scroll, scroll_base);
        let A11yItem {
            kind, path, rect, font_size, level, expanded, text, runs, tag, role, parent: _,
            id, href, font, selectable, description, value, pressed, selected, checked, set,
            live, range, value_text, disabled, disabled_pressable, busy, scroll, aria, dir, lang,
            custom_action, test_id, secure, label_only, shaped_width, clip_box,
        } = &self.0;
        *kind == raw.kind
            && *path == raw.path
            && *rect == expected_rect
            && *font_size == raw.font_size
            && *level == raw.level
            && *expanded == raw.expanded
            && *text == raw.text
            && *runs == raw.runs
            && *tag == raw.tag
            && *role == raw.role
            && *id == raw.id
            && *href == raw.href
            && *font == raw.font
            && *selectable == raw.selectable
            && *description == raw.description
            && *value == raw.value
            && *pressed == raw.pressed
            && *selected == raw.selected
            && *checked == raw.checked
            && *set == raw.set
            && *live == raw.live
            && *range == raw.range
            && *value_text == raw.value_text
            && *disabled == raw.disabled
            && *disabled_pressable == raw.disabled_pressable
            && *busy == raw.busy
            && *scroll == expected_scroll
            && *aria == raw.aria
            && *dir == raw.dir
            && *lang == raw.lang
            && *custom_action == raw.custom_action
            && *test_id == raw.test_id
            && *secure == raw.secure
            && *label_only == raw.label_only && *shaped_width == raw.shaped_width && *clip_box == raw.clip_box
    }

    #[doc(hidden)] pub fn to_patch_json(&self) -> Value {
        Value::Object(item_json_fields(&self.0, None))
    }
}

/// Streams the JSON object `bridge.js` reads for one item without intermediate [`Value`] trees;
/// `parent` overrides the item's own `parent` for full-tree dumps (a patch upsert passes `None`,
/// since the item stands in its parent's child order).
pub(super) fn write_item_json(w: &mut JsonWriter<'_, String>, it: &A11yItem, parent: Option<usize>) -> Result<(), JsonError> {
    let aria = &it.aria;
    w.begin_object()?; w.field_str("k", it.kind)?; w.field_str("p", &it.path)?; write_rect(w, "r", it.rect)?;
    if it.font_size != 0.0 { w.field_f64("s", json_f32_1(it.font_size))?; }
    if let Some(l) = it.level { w.field_u64("l", u64::from(l))?; }
    if let Some(x) = it.expanded { w.field_bool("x", x)?; }
    if !it.text.is_empty() { w.field_str("t", &it.text)?; }
    if !it.description.is_empty() { w.field_str("d", &it.description)?; }
    if !it.value.is_empty() { w.field_str("v", &it.value)?; }
    if let Some(pr) = it.pressed { w.field_str("pr", pr)?; }
    if let Some(s) = it.selected { w.field_bool("se", s)?; }
    if let Some(c) = it.checked { w.field_str("c", c)?; }
    if let Some((pos, size)) = it.set {
        w.key("n")?; w.begin_array()?; w.u64(pos as u64)?;
        match size { Some(n) => w.u64(n as u64)?, None => w.i64(-1)? }
        w.end_array()?;
    }
    if let Some(lv) = it.live { w.field_str("lv", lv)?; }
    if let Some([min, max, val]) = it.range { w.key("rg")?; w.begin_array()?; write_f64(w, min)?; write_f64(w, max)?; write_f64(w, val)?; w.end_array()?; }
    if !it.value_text.is_empty() { w.field_str("vt", &it.value_text)?; }
    if it.disabled { w.field_bool("dis", true)?; }
    if it.disabled_pressable { w.field_bool("dp", true)?; }
    if it.busy { w.field_bool("b", true)?; }
    if let Some(g) = it.tag { w.field_str("g", g)?; }
    if let Some(o) = it.role { w.field_str("o", o)?; }
    if let Some(a) = parent { w.field_u64("a", a as u64)?; }
    if let Some(id) = it.id.as_deref() { w.field_str("i", id)?; }
    if let Some(h) = it.href.as_deref() { w.field_str("h", h)?; }
    if let Some(f) = it.font.as_ref() {
        w.key("f")?; w.begin_array()?; w.str(&f.family)?;
        write_f64(w, f64::from(f.weight))?; write_f64(w, f64::from(f.line_height))?; write_f64(w, f64::from(f.tracking))?;
        w.bool(f.italic)?; w.str(f.align)?;
        if let Some(tt) = f.text_transform { w.str(tt)?; }
        w.end_array()?;
    }
    if it.selectable { w.field_bool("e", true)?; }
    if let Some([sx, sy]) = it.scroll { w.key("sc")?; w.begin_array()?; w.f64(json_f32_1(sx))?; w.f64(json_f32_1(sy))?; w.end_array()?; }
    if aria.multiselectable() { w.field_bool("ms", true)?; }
    if aria.required() { w.field_bool("rq", true)?; }
    if aria.multiline() { w.field_bool("ml", true)?; }
    if aria.read_only() { w.field_bool("ro", true)?; }
    if aria.invalid() { w.field_bool("inv", true)?; }
    if aria.modal() { w.field_bool("mo", true)?; }
    if let Some(so) = aria.sorted_aria() { w.field_str("so", so)?; }
    if let Some(rd) = aria.role_description.as_deref() { w.field_str("rd", rd)?; }
    if let Some(ph) = aria.placeholder.as_deref() {
        w.field_str(if aria.placeholder_html_only() { "iph" } else { "ph" }, ph)?;
    }
    if let Some(ks) = aria.shortcut.as_deref() { w.field_str("ks", ks)?; }
    if let Some(hp) = aria.has_popup { w.field_str("hp", hp.as_aria())?; }
    if let Some(or) = aria.orientation { w.field_str("or", or.as_aria())?; }
    if let Some(ac) = aria.auto_complete { w.field_str("ac", ac.as_aria())?; }
    if let Some(cu) = aria.current { w.field_str("cu", cu.as_aria())?; }
    if let Some(ct) = aria.controls.as_deref() { w.field_str("ct", ct)?; }
    if let Some(ow) = aria.owns.as_deref() { w.field_str("ow", ow)?; }
    if let Some(rc) = aria.row_count { w.field_u64("rc", u64::from(rc))?; }
    if let Some(cc) = aria.column_count { w.field_u64("cc", u64::from(cc))?; }
    if let Some(ri) = aria.row_index { w.field_u64("ri", u64::from(ri))?; }
    if let Some(ci) = aria.column_index { w.field_u64("ci", u64::from(ci))?; }
    if let Some(rs) = aria.row_span { w.field_u64("rs", u64::from(rs.get()))?; }
    if let Some(cs) = aria.column_span { w.field_u64("cs", u64::from(cs.get()))?; }
    if let Some(st) = aria.list_start { w.field_u64("st", st)?; }
    if let Some(dir) = it.dir { w.field_str("dir", dir)?; }
    if let Some(lg) = it.lang { w.field_str("lg", lg.as_ref().map_or("", crate::text::Language::as_str))?; }
    if let Some(ca) = it.custom_action.as_deref() { w.field_str("ca", ca)?; }
    if let Some(ti) = it.test_id.as_deref() { w.field_str("ti", ti)?; }
    if it.secure { w.field_bool("sec", true)?; }
    if it.label_only { w.field_bool("lo", true)?; }
    if let Some(tw) = it.shaped_width { w.field_f64("tw", json_f32_1(tw))?; }
    if let Some(cb) = it.clip_box { write_rect(w, "cb", cb)?; }
    if !it.runs.is_empty() {
        w.key("u")?; w.begin_array()?;
        for r in &it.runs {
            w.begin_object()?;
            w.field_str("t", &r.text)?;
            if let Some(h) = r.href.as_deref() { w.field_str("h", h)?; }
            if let Some(p) = r.path.as_deref() { w.field_str("p", p)?; }
            if let Some(i) = r.link { w.field_u64("i", i as u64)?; }
            if let Some(d) = r.description.as_deref() { w.field_str("d", d)?; }
            if let Some(rect) = r.rect { write_rect(w, "r", rect)?; }
            if let Some(lg) = r.lang { w.field_str("lg", lg.as_str())?; }
            if r.mark { w.field_bool("mk", true)?; }
            if let Some(tw) = r.shaped_width { w.field_f64("tw", json_f32_1(tw))?; }
            if let Some(sw) = r.soft_wrap_slack { w.field_f64("sw", json_f32_1(sw))?; }
            if r.sep_before { w.field_u64("sb", 1)?; }
            w.end_object()?;
        }
        w.end_array()?;
    }
    w.end_object()
}

/// The JSON fields `bridge.js` reads for one item, materialized as [`Value`] entries.
#[doc(hidden)] pub fn item_json_fields(it: &A11yItem, parent: Option<usize>) -> Vec<(String, Value)> {
    let mut buf = String::new();
    let mut w = JsonWriter::compact(&mut buf);
    write_item_json(&mut w, it, parent).expect("valid a11y item json");
    w.finish().expect("valid a11y item json");
    rune_json::parse_owned(&buf).expect("valid a11y item json").into_object().expect("a11y item object")
}

/// Deterministic diff counters for unit tests verifying tier selection and `O(changed)` work.
#[cfg(any(test, feature = "test-helpers"))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct PatchDiffStats {
    #[doc(hidden)] pub tier: u8,
    #[doc(hidden)] pub sent_compared: usize,
    #[doc(hidden)] pub orders_rebuilt: usize,
    #[doc(hidden)] pub origin_children_probed: usize,
}

#[cfg(any(target_arch = "wasm32", any(test, feature = "test-helpers")))]
struct SentEntry {
    #[doc(hidden)] pub item: SentItem,
    parent_key: Rc<str>,
    seen_epoch: u64,
    dirty_epoch: u64,
    drop_epoch: u64,
    masked: bool,
}

#[cfg(any(target_arch = "wasm32", any(test, feature = "test-helpers")))]
struct OrderEntry {
    #[doc(hidden)] pub children: Vec<String>,
    seen_epoch: u64,
}

/// Reusable scratch buffers kept across flushes so steady diffs avoid per-item `String` and
/// per-flush `HashMap` allocations.
#[cfg(any(target_arch = "wasm32", any(test, feature = "test-helpers")))]
#[derive(Default)]
struct DiffScratch {
    #[cfg(any(test, feature = "test-helpers"))]
    key_arena: String,
    #[cfg(any(test, feature = "test-helpers"))]
    key_spans: Vec<(usize, usize)>,
    #[cfg(any(test, feature = "test-helpers"))]
    origins: Vec<[f32; 2]>,
    #[cfg(any(test, feature = "test-helpers"))]
    parent_spans: Vec<(usize, usize)>,
    /// True only for the final occurrence of each key in `items` (handles duplicate keys cleanly).
    is_final: Vec<bool>,
    /// Ordered list of distinct parent spans observed in this pass (`(start, len)` in `key_arena`).
    #[cfg(any(test, feature = "test-helpers"))]
    order_parents: Vec<(usize, usize)>,
    /// Ordered list of distinct parent keys observed in the cached diff path.
    order_parents_rc: Vec<Rc<str>>,
    /// Per-parent child item indices, reusing inner `Vec` capacities.
    order_lists: Vec<Vec<usize>>,
    /// First-seen item indices whose keys may need an upsert check.
    upsert_order: Vec<usize>,
    /// Slots into `order_parents_rc` whose child order changed in the cached diff path.
    changed_orders: Vec<usize>,
    /// Reusable parent-key to `order_lists` slot map (`usize::MAX` marks dirty-not-yet-slotted).
    parent_slot: HashMap<Rc<str>, usize>,
    /// Reusable key to `(last_item_idx, last_parent_slot)` map for deduplication and removal checks.
    key_seen: HashMap<Rc<str>, (usize, usize)>,
    /// Reused `(old_start, len)` spans sorted by `old_start` when scanning Tier 3 old gaps.
    old_spans: Vec<(usize, usize)>,
    /// Cached empty root parent key (`""`).
    empty_key: Option<Rc<str>>,
    /// Reusable compact JSON buffer for full-snapshot `web_a11y` change detection.
    json_scratch: String,
}

#[cfg(any(target_arch = "wasm32", any(test, feature = "test-helpers")))]
impl DiffScratch {
    #[inline]
    fn empty_key(&mut self) -> Rc<str> {
        Rc::clone(self.empty_key.get_or_insert_with(|| Rc::from("")))
    }

    #[inline]
    fn clear_rc_maps(&mut self) {
        self.parent_slot.clear();
        self.key_seen.clear();
        self.order_parents_rc.clear();
    }
}

/// Previously sent web accessibility mirror state, used to emit compact incremental patches.
#[cfg(any(target_arch = "wasm32", any(test, feature = "test-helpers")))]
#[derive(Default)]
#[doc(hidden)] pub struct PatchState {
    epoch: u64,
    sent: HashMap<String, SentEntry>,
    /// Child key lists per parent key (`""` for the mirror root, `"{tag}:{path}"` for containers).
    #[doc(hidden)] pub orders: HashMap<String, OrderEntry>,
    /// Per-scroller rebased content origins (empty until an anchor shift occurs).
    scroll_origins: HashMap<String, ScrollOrigin>,
    root_dir: Option<&'static str>,
    root_lang: Option<String>,
    field_labels: Option<(String, String)>,
    /// [`super::tree::MirrorTreeCache`] build id matching the current `sent` and `orders` maps.
    synced_build_id: Option<u64>,
    /// Whether the snapshot currently stored in `sent` contained duplicate item keys.
    sent_has_dup_keys: bool,
    /// Sorted top-most DOM mirror keys currently masked (`inert` / `aria-hidden`) behind a modal.
    masked_roots: Vec<String>,
    scratch: DiffScratch,
    #[cfg(any(test, feature = "test-helpers"))]
    last_stats: PatchDiffStats,
}

#[cfg(any(target_arch = "wasm32", any(test, feature = "test-helpers")))]
impl PatchState {
    #[doc(hidden)] pub fn has_sent_field_labels(&self) -> bool {
        self.field_labels.is_some()
    }

    #[inline]
    #[doc(hidden)] pub fn has_sent(&self) -> bool {
        !self.sent.is_empty()
    }

    /// Records fallback field labels already delivered to the bridge by `web_a11y_focus` so a
    /// subsequent deferred `web_a11y_patch` diffs against what the bridge actually holds.
    #[doc(hidden)] pub fn note_sent_field_labels(&mut self, text: &str, password: &str) {
        match &mut self.field_labels {
            Some((cur_text, cur_password)) => {
                if cur_text != text {
                    text.clone_into(cur_text);
                }
                if cur_password != password {
                    password.clone_into(cur_password);
                }
            }
            None => {
                self.field_labels = Some((text.to_owned(), password.to_owned()));
            }
        }
    }

    /// Diffs `items` against the previously sent state through the exact production `diff_owned`
    /// path and updates the cache. Returns `None` when nothing changed.
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn diff(&mut self, items: &[A11yItem]) -> Option<Value> {
        self.diff_owned(items.to_vec(), None, None, None)
    }

    #[inline]
    #[doc(hidden)] pub fn synced_build_id(&self) -> Option<u64> {
        self.synced_build_id
    }

    #[inline] pub(super) fn json_scratch_mut(&mut self) -> &mut String { &mut self.scratch.json_scratch }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn last_stats(&self) -> PatchDiffStats {
        self.last_stats
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn scroll_origin(&self, key: &str) -> Option<[f64; 2]> {
        self.scroll_origins.get(key).map(|o| o.base)
    }

    fn bump_epoch(&mut self) -> u64 {
        self.epoch = self.epoch.wrapping_add(1);
        if self.epoch == 0 {
            self.epoch = 1;
            for entry in self.sent.values_mut() {
                entry.seen_epoch = 0;
                entry.dirty_epoch = 0;
                entry.drop_epoch = 0;
            }
            for entry in self.orders.values_mut() {
                entry.seen_epoch = 0;
            }
        }
        self.epoch
    }

    fn update_root_meta(
        &mut self,
        next_root_dir: Option<&'static str>,
        next_root_lang: Option<Option<&str>>,
        next_field_labels: Option<(&str, &str)>,
    ) -> (bool, bool, bool) {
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
        let cur_fl = match self.field_labels.as_ref() {
            Some((text, password)) => (text.as_str(), password.as_str()),
            None => (DEFAULT_TEXT_INPUT_LABEL, DEFAULT_PASSWORD_INPUT_LABEL),
        };
        let fl_changed = next_field_labels.is_some_and(|next| next != cur_fl);
        if fl_changed && let Some((text, password)) = next_field_labels {
            self.field_labels = Some((text.to_owned(), password.to_owned()));
        }
        (dir_changed, lang_changed, fl_changed)
    }

    #[cfg(any(test, feature = "test-helpers"))]
    fn prepare_scratch(&mut self, items: &[A11yItem]) -> u64 {
        let epoch = self.bump_epoch();
        let s = &mut self.scratch;
        s.key_arena.clear();
        s.key_spans.clear();
        s.origins.clear();
        s.parent_spans.clear();
        s.is_final.clear();
        s.order_parents.clear();
        s.upsert_order.clear();
        s.key_spans.reserve(items.len());
        s.origins.reserve(items.len());
        s.parent_spans.reserve(items.len());
        s.is_final.resize(items.len(), true);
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
        epoch
    }

    #[cfg(any(test, feature = "test-helpers"))]
    fn diff_owned(
        &mut self,
        items: Vec<A11yItem>,
        next_root_dir: Option<&'static str>,
        next_root_lang: Option<Option<&str>>,
        next_field_labels: Option<(&str, &str)>,
    ) -> Option<Value> {
        self.synced_build_id = None;
        let item_count = items.len();
        let epoch = self.prepare_scratch(&items);
        let empty = self.scratch.empty_key();
        self.last_stats.origin_children_probed = 0;
        let has_dup = {
            let DiffScratch {
                key_arena, key_spans, origins: raw_origins, parent_spans, is_final,
                order_parents, order_lists, upsert_order, ..
            } = &mut self.scratch;
            let key_arena: &str = key_arena.as_str();
            let mut parent_slot: HashMap<&str, usize> = HashMap::default();
            // Maps each seen key to `(last_item_idx, last_parent_slot)` so repeated keys are
            // deduplicated once before comparing against `self.sent`.
            let mut key_seen: HashMap<&str, (usize, usize)> = HashMap::default();

            for idx in 0..item_count {
                let (ks, ke) = key_spans[idx];
                let key = &key_arena[ks..ke];
                let (ps, pe) = parent_spans[idx];
                let parent_key = &key_arena[ps..pe];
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
                if let Some((prev_idx, old_slot)) = key_seen.insert(key, (idx, slot)) {
                    is_final[prev_idx] = false;
                    order_lists[old_slot].retain(|&other| {
                        let (os, oe) = key_spans[other];
                        &key_arena[os..oe] != key
                    });
                } else {
                    upsert_order.push(idx);
                }
                order_lists[slot].push(idx);
            }

            let has_dup = key_seen.len() < item_count;
            if !self.sent.is_empty() {
                for idx in 0..item_count {
                    if !is_final[idx] {
                        continue;
                    }
                    let (ks, ke) = key_spans[idx];
                    let key = &key_arena[ks..ke];
                    if items[idx].scroll.is_none()
                        && (self.scroll_origins.is_empty() || !self.scroll_origins.contains_key(key))
                    {
                        continue;
                    }
                    let children = parent_slot
                        .get(key)
                        .map_or(&[][..], |&sl| order_lists[sl].as_slice());
                    origins::evaluate_scroller(
                        key,
                        [items[idx].rect[0], items[idx].rect[1]],
                        items[idx].scroll,
                        &self.sent,
                        &mut self.scroll_origins,
                        children.iter().map(|&c| {
                            let (cs, ce) = key_spans[c];
                            (&key_arena[cs..ce], items[c].rect)
                        }),
                        || 0,
                        &mut self.last_stats.origin_children_probed,
                    );
                }
            }
            for (idx, item) in items.into_iter().enumerate() {
                if !is_final[idx] {
                    continue;
                }
                let (ks, ke) = key_spans[idx];
                let key = &key_arena[ks..ke];
                let (ps, pe) = parent_spans[idx];
                let parent_key = &key_arena[ps..pe];
                let parent_base = origins::base_of(&self.scroll_origins, parent_key);
                let scroll_base = origins::base_of(&self.scroll_origins, key);
                let normalized = SentItem::from_owned(item, raw_origins[idx], parent_base, scroll_base);
                if let Some(entry) = self.sent.get_mut(key) {
                    entry.seen_epoch = epoch;
                    entry.masked = false;
                    if entry.parent_key.as_ref() != parent_key {
                        entry.parent_key = if parent_key.is_empty() { Rc::clone(&empty) } else { Rc::from(parent_key) };
                    }
                    if entry.item != normalized {
                        entry.item = normalized;
                        entry.dirty_epoch = epoch;
                    }
                } else {
                    let pk = if parent_key.is_empty() { Rc::clone(&empty) } else { Rc::from(parent_key) };
                    self.sent.insert(
                        key.to_owned(),
                        SentEntry { item: normalized, parent_key: pk, seen_epoch: epoch, dirty_epoch: epoch, drop_epoch: 0, masked: false },
                    );
                }
            }
            has_dup
        };
        self.sent_has_dup_keys = has_dup;

        self.finish_diff(epoch, next_root_dir, next_root_lang, next_field_labels)
    }

    #[cfg(any(test, feature = "test-helpers"))]
    fn finish_diff(
        &mut self,
        epoch: u64,
        next_root_dir: Option<&'static str>,
        next_root_lang: Option<Option<&str>>,
        next_field_labels: Option<(&str, &str)>,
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
        origins::prune_scroll_origins(&mut self.scroll_origins, &self.sent);
        rune_core::sort::small_sort_unstable_by(&mut removed, |a, b| a < b);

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

        let mut changed_orders = Vec::new();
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
                changed_orders.push((parent_key.to_owned(), json!(&entry.children)));
            }
        }
        self.orders.retain(|_, entry| entry.seen_epoch == epoch);

        let meta = self.update_root_meta(next_root_dir, next_root_lang, next_field_labels);
        let masked_changed = !self.masked_roots.is_empty();
        if masked_changed {
            self.masked_roots.clear();
        }
        let masked_out = masked_changed.then_some(self.masked_roots.as_slice());
        build_patch_value(removed, upserts, changed_orders, next_root_dir, next_root_lang, next_field_labels, meta, masked_out)
    }
}

#[cfg(any(test, feature = "test-helpers"))]
#[allow(clippy::too_many_arguments)]
fn build_patch_value(
    removed: Vec<String>,
    upserts: Vec<Value>,
    changed_orders: Vec<(String, Value)>,
    next_root_dir: Option<&'static str>,
    next_root_lang: Option<Option<&str>>,
    next_field_labels: Option<(&str, &str)>,
    (dir_changed, lang_changed, fl_changed): (bool, bool, bool),
    masked_roots: Option<&[String]>,
) -> Option<Value> {
    if removed.is_empty()
        && upserts.is_empty()
        && changed_orders.is_empty()
        && !dir_changed
        && !lang_changed
        && !fl_changed
        && masked_roots.is_none()
    {
        return None;
    }
    let mut patch = Vec::new();
    patch.push(("p".into(), json!(1)));
    if dir_changed && let Some(dir) = next_root_dir {
        patch.push(("dir".into(), json!(dir)));
    }
    if lang_changed && let Some(lang) = next_root_lang {
        patch.push(("lang".into(), json!(lang.unwrap_or(""))));
    }
    if fl_changed && let Some((text, password)) = next_field_labels {
        patch.push(("fl".into(), json!([text, password])));
    }
    if !removed.is_empty() {
        patch.push(("d".into(), json!(removed)));
    }
    if !upserts.is_empty() {
        patch.push(("u".into(), Value::Array(upserts)));
    }
    if !changed_orders.is_empty() {
        patch.push(("o".into(), Value::Object(changed_orders)));
    }
    if let Some(masked) = masked_roots {
        patch.push(("m".into(), Value::Array(masked.iter().map(|k| json!(k.as_str())).collect())));
    }
    Some(Value::Object(patch))
}
