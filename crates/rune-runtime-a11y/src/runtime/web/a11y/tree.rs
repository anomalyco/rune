//! Scene walk and semantic DOM item construction for the web accessibility mirror.
#![cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]

use super::text::{
    Inline, a11y_font_for, apply_shaped_text_metrics, inset_rect, join_inline, merge_flow,
    populate_control_text, populate_textbox_text, positioned_runs, text_runs,
};
use super::{
    A11yItem, CheckedAttr, checked_attr, checked_str, clean_slice, effective_live, finite_range,
    flow_name, patch, round1, text_transform_name,
};
use crate::a11y::roles;
use crate::el::{Align, Flow, ScrollAxes};
use crate::text::Language;
#[allow(unused_imports)]
use crate::runtime::web::ext::*;
use crate::runtime::{RuntimeCore, text_height, text_y};

#[cfg(any(target_arch = "wasm32", any(test, feature = "test-helpers")))]
#[doc(hidden)] pub mod cache;
#[doc(hidden)] pub mod mirror;
#[doc(hidden)] pub mod pose;
mod tablist;
use tablist::{dir_lang_for, lift_out_of_tablist, mark_lifted};

#[cfg(any(target_arch = "wasm32", any(test, feature = "test-helpers")))]
#[doc(hidden)] pub use cache::MirrorTreeCache;
#[doc(hidden)] pub use mirror::IdKeyCounts;

#[cfg(any(target_arch = "wasm32", any(test, feature = "test-helpers")))]
const OWN_NONE: u8 = 0;
const OWN_SCROLL_X: u8 = 1;
const OWN_CONTAINER: u8 = 2;
const OWN_APP_SCROLL: u8 = 3;
const OWN_PRES_TEST_ID: u8 = 4;

trait MirrorSink {
    fn len(&self) -> usize;
    fn flow_at(&self, idx: usize) -> Flow;
    fn last_flow(&self) -> Option<Flow>;
    fn lang_at(&self, idx: usize) -> Option<Language>;
    fn last_lang(&self) -> Option<Option<Language>>;
    fn role_at(&self, idx: usize) -> Option<&str>;
    fn parent_at(&self, idx: usize) -> Option<usize>;
    fn last_item(&self) -> Option<&A11yItem>;
    fn last_item_mut(&mut self) -> Option<&mut A11yItem>;
    fn push(&mut self, item: A11yItem, flow: Flow, lang: Option<Language>);
    fn emit(
        &mut self,
        mut item: A11yItem,
        parent: Option<usize>,
        dir: Option<&'static str>,
        flow: Flow,
        lang: Option<Option<Language>>,
        eff_lang: Option<Language>,
    ) {
        item.parent = parent;
        item.dir = dir;
        item.lang = lang;
        self.push(item, flow, eff_lang);
    }
    fn note_container(&mut self, _kind: u8) {}
    fn note_lifted(&mut self, _idx: usize) {}
    fn note_merged(&mut self) {}
    fn note_inline_candidate(&mut self) {}
    fn note_flow_write(&mut self) {}
    fn note_inline_write(&mut self) {}
}

struct VecSink {
    out: Vec<A11yItem>,
    flows: Vec<Flow>,
    langs: Vec<Option<Language>>,
}

impl MirrorSink for VecSink {
    #[inline]
    fn len(&self) -> usize { self.out.len() }
    #[inline]
    fn flow_at(&self, idx: usize) -> Flow { self.flows[idx] }
    #[inline]
    fn last_flow(&self) -> Option<Flow> { self.flows.last().copied() }
    #[inline]
    fn lang_at(&self, idx: usize) -> Option<Language> { self.langs[idx] }
    #[inline]
    fn last_lang(&self) -> Option<Option<Language>> { self.langs.last().copied() }
    #[inline]
    fn role_at(&self, idx: usize) -> Option<&str> { self.out.get(idx).and_then(|i| i.role) }
    #[inline]
    fn parent_at(&self, idx: usize) -> Option<usize> { self.out.get(idx).and_then(|i| i.parent) }
    #[inline]
    fn last_item(&self) -> Option<&A11yItem> { self.out.last() }
    #[inline]
    fn last_item_mut(&mut self) -> Option<&mut A11yItem> { self.out.last_mut() }
    #[inline]
    fn push(&mut self, item: A11yItem, flow: Flow, lang: Option<Language>) {
        self.out.push(item);
        self.flows.push(flow);
        self.langs.push(lang);
    }
}

struct WalkState<'a> {
    ends: &'a [usize],
    dfs: crate::dirty::DfsMap<'a>,
    selects: &'a [bool],
    modal_mask: Option<&'a crate::a11y::node::A11yModalMask>,
    id_counts: Option<&'a IdKeyCounts>,
    open: &'a mut Vec<(usize, usize)>,
    scrollers: &'a mut Vec<(usize, [f64; 2])>,
    control_end: usize,
    last_flow_parent: Option<usize>,
    inline: Option<Inline>,
    root_flow: Flow,
    root_lang: Option<Language>,
    #[doc(hidden)] pub zoom: f32,
}

#[inline]
fn app_scroll_value(shift: [f64; 2], zoom: f32) -> [f32; 2] {
    [
        patch::clean_zero(round1((shift[0] * f64::from(zoom)) as f32)),
        patch::clean_zero(round1((shift[1] * f64::from(zoom)) as f32)),
    ]
}

fn test_id_div(path: &str, rect: [f32; 4], busy: bool, test_id: String) -> A11yItem {
    let mut item = A11yItem::new("group", path, rect);
    item.tag = Some("div");
    item.busy = busy;
    item.test_id = Some(test_id);
    item
}

fn heading_tag(level: Option<u32>) -> &'static str {
    match level.unwrap_or(2).clamp(1, 6) {
        1 => "h1",
        2 => "h2",
        3 => "h3",
        4 => "h4",
        5 => "h5",
        _ => "h6",
    }
}

fn is_mergeable_text(it: &A11yItem) -> bool {
    it.kind == "text" && it.role.is_none() && it.live.is_none() && !it.busy && it.aria.current.is_none() && it.test_id.is_none()
}

#[allow(dead_code)]
#[doc(hidden)]
pub trait WebA11yTreeCoreExt {
    fn web_a11y_root_flow(&self) -> crate::el::Flow;
    fn web_a11y_root_dir(&self) -> &'static str;
    fn web_a11y_root_lang(&self) -> Option<crate::text::Language>;
    fn web_a11y_items(&self) -> Vec<A11yItem>;
}

impl WebA11yTreeCoreExt for RuntimeCore {
    /// Resolved flow of the scene root (`Flow::Ltr` when empty).
    fn web_a11y_root_flow(&self) -> crate::el::Flow {
        self.tree.root_slot().map_or(crate::el::Flow::Ltr, |r| self.tree.node(r).flow())
    }

    /// HTML `dir` attribute value for `[data-rune-a11y]` (`"ltr"` or `"rtl"`).
    fn web_a11y_root_dir(&self) -> &'static str {
        flow_name(self.web_a11y_root_flow())
    }

    /// Active BCP 47 language for `[data-rune-a11y]`'s `lang` attribute, when set.
    fn web_a11y_root_lang(&self) -> Option<crate::text::Language> {
        self.text.current_language()
    }

    fn web_a11y_items(&self) -> Vec<A11yItem> {
        let (mut dfs_to_slot, mut slot_to_dfs) = (Vec::new(), Vec::new());
        let mut b = crate::dirty::DfsMapBuilder::start(
            &mut dfs_to_slot, &mut slot_to_dfs, self.tree.slot_cap(), self.tree.live_len(),
        );
        super::helpers::core_for_each_preorder_all(self, |slot| b.push(slot));
        let identity = b.finish();
        let map = crate::dirty::DfsMap::new(&dfs_to_slot, &slot_to_dfs, identity);
        let mut ends = Vec::new();
        let mut open_tmp = Vec::new();
        self.fill_dfs_ends(&dfs_to_slot, &mut ends, &mut open_tmp);
        let selects = self.page_text_selects();
        let modal_mask = self.a11y_modal_mask();
        let id_counts = IdKeyCounts::from_core(self);
        let is_page = self.host.page.is_some();
        let root_pose = self.root_mirror_pose(is_page);
        let dfs_len = map.len();
        let mut poses = vec![root_pose; dfs_len];
        // Open containers: (exclusive DFS end of their subtree, their item index).
        let mut open: Vec<(usize, usize)> = Vec::new();
        // Open scrollers and their drawn scroll shift [sx, sy] in view points: kept for the
        // `mirror_rect_drawn` fallback on rotated, flying, anchored, and non-contiguous subtrees.
        let mut scrollers: Vec<(usize, [f64; 2])> = Vec::new();
        let mut sink = VecSink { out: Vec::new(), flows: Vec::new(), langs: Vec::new() };
        let mut state = WalkState {
            ends: &ends,
            dfs: map,
            selects: &selects,
            modal_mask: modal_mask.as_ref(),
            id_counts: Some(&id_counts),
            open: &mut open,
            scrollers: &mut scrollers,
            control_end: 0,
            last_flow_parent: None,
            inline: None,
            root_flow: self.web_a11y_root_flow(),
            root_lang: self.web_a11y_root_lang(),
            zoom: self.zoom(),
        };
        let mut d = 0;
        while d < dfs_len {
            while state.open.last().is_some_and(|&(end, _)| d >= end) { state.open.pop(); }
            while state.scrollers.last().is_some_and(|&(end, _)| d >= end) { state.scrollers.pop(); }
            let i = map.slot(d);
            let n = self.tree.node(i);
            let parent = n.parent();
            let parent_dfs = map.parent_dfs(parent).filter(|&p| p < d);
            let contiguous = parent.is_none_or(|_| parent_dfs.is_some_and(|p| d < ends[p]));
            let up = if contiguous { parent_dfs.map_or(root_pose, |p| poses[p]) } else { root_pose };
            let shift = state.scrollers.iter().fold([0.0f64; 2], |acc, &(_, off)| [acc[0] + off[0], acc[1] + off[1]]);
            let is_scroll_x = is_page && n.scroll_axes == ScrollAxes::X;
            let pushed = self.is_mirrored_scroller(i, is_page, d < state.control_end, state.modal_mask);
            let (rect, child_pose) = self.step_mirror_pose(i, up, contiguous, shift, pushed, state.zoom, is_scroll_x);
            poses[d] = child_pose;
            d = self.emit_web_a11y_node(i, d, rect, &mut state, &mut sink);
        }
        sink.out
    }
}

trait WebA11yTreeHelpers {
    fn fill_dfs_ends(&self, dfs_to_slot: &[u32], ends: &mut Vec<usize>, open: &mut Vec<usize>);
    fn has_descendant_control(&self, i: usize, dfs: usize, end: usize, map: crate::dirty::DfsMap<'_>, include_links_and_inputs: bool) -> bool;
    fn stamp_mirror_state(&self, i: usize, item: &mut A11yItem, default_pressed: bool);
    fn emit_web_a11y_node(&self, i: usize, dfs: usize, rect: [f32; 4], state: &mut WalkState<'_>, sink: &mut dyn MirrorSink) -> usize;
}

impl WebA11yTreeHelpers for RuntimeCore {
    fn has_descendant_control(
        &self,
        i: usize,
        dfs: usize,
        end: usize,
        map: crate::dirty::DfsMap<'_>,
        include_links_and_inputs: bool,
    ) -> bool {
        if end <= dfs.saturating_add(1) {
            return false;
        }
        let is_hidden = |nj: &crate::runtime::Node| {
            nj.inert() || nj.hidden() || nj.a11y.hidden || nj.vis.opacity <= 0.01
        };
        let is_ctrl = |j: usize| {
            let nj = self.tree.node(j);
            !matches!(nj.role(), "none" | "presentation")
                && !(include_links_and_inputs && is_hidden(nj))
                && (nj.handlers.on_press.is_some()
                    || nj.role() == "button"
                    || roles::web_control_role(nj.role()).is_some()
                    || (include_links_and_inputs
                        && (nj.input.is_some()
                            || nj.a11y.more.as_ref().is_some_and(|m| m.href.is_some()))))
        };
        if self.tree.topo_is_synced() {
            let rp = self.tree.is_present(i);
            let mut cur = self.tree.walk_preorder_skip(i);
            cur.next();
            while let Some(j) = cur.next() {
                if rp && self.tree.is_exiting(j) { cur.skip_subtree(j); continue; }
                if map.dfs_of(j).is_none_or(|jd| jd >= end) { break; }
                let nj = self.tree.node(j);
                if self.is_exiting(nj.id) || !self.scene_contains_at(j, nj.id) {
                    cur.skip_subtree(j);
                    continue;
                }
                if include_links_and_inputs && is_hidden(nj) {
                    cur.skip_subtree(j);
                    continue;
                }
                if is_ctrl(j) { return true; }
            }
            false
        } else {
            (dfs + 1..end).any(|jd| is_ctrl(map.slot(jd)))
        }
    }

    /// Every live node's contiguous exclusive DFS end, in one pass over `dfs_to_slot`. Exiting
    /// nodes sit after the present tree with `parent` pointing back into it, so they must not
    /// stretch a live ancestor's span past its later live siblings.
    fn fill_dfs_ends(&self, dfs_to_slot: &[u32], ends: &mut Vec<usize>, open: &mut Vec<usize>) {
        let dfs_len = dfs_to_slot.len();
        ends.clear();
        ends.extend(1..=dfs_len);
        open.clear();
        for (d, &slot_u32) in dfs_to_slot.iter().enumerate() {
            let i = slot_u32 as usize;
            let n = self.tree.node(i);
            if self.is_exiting(n.id) || !self.scene_contains_at(i, n.id) {
                for done in open.drain(..) { ends[done] = d; }
                continue;
            }
            let parent = n.parent();
            while open.last().is_some_and(|&ad| Some(dfs_to_slot[ad] as usize) != parent) {
                let done = open.pop().unwrap();
                ends[done] = d;
            }
            // A descendant of an exiting or unmounted node has no live parent on `open`; leave it
            // unopened so it cannot pull later nodes into a span.
            if parent.is_none() || open.last().is_some_and(|&ad| Some(dfs_to_slot[ad] as usize) == parent) {
                open.push(d);
            }
        }
        for done in open.drain(..) { ends[done] = dfs_len; }
    }

    /// Maps `focus.selected` and `a11y.checked` onto role-permitted `selected`/`checked`/`pressed`
    /// fields. `default_pressed` is `true` only for native `<button>` controls (where `item.role`
    /// is `None` for plain buttons), so unroled containers/text (such as `<li>` or `<div>`) never
    /// emit `aria-pressed` or disallowed `aria-selected`.
    fn stamp_mirror_state(&self, i: usize, item: &mut A11yItem, default_pressed: bool) {
        let n = self.tree.node(i);
        if item.role.is_some() && self.a11y_role(i).is_some_and(roles::selectable_item) {
            item.selected = Some(n.focus.selected);
        }
        let checked = n.a11y.checked.or_else(|| {
            (default_pressed && n.role() == "radio").then_some(if n.focus.selected {
                crate::el::Checked::True
            } else {
                crate::el::Checked::False
            })
        });
        if let Some(c) = checked
            && (item.role.is_some() || default_pressed)
        {
            match checked_attr(item.role) {
                Some(CheckedAttr::Pressed) => item.pressed = Some(checked_str(c)),
                Some(CheckedAttr::Checked) => item.checked = Some(checked_str(c)),
                Some(CheckedAttr::Selected) => item.selected = Some(c == crate::el::Checked::True),
                None => {}
            }
        }
    }

    /// Emits mirror item(s) for node `i` into `sink` and returns the next node index to visit.
    /// Callers must pop closed scopes from `state.open` and `state.scrollers` before calling.
    #[inline(never)]
    fn emit_web_a11y_node(&self, i: usize, dfs: usize, rect: [f32; 4], state: &mut WalkState<'_>, sink: &mut dyn MirrorSink) -> usize {
        let zoom = state.zoom;
        let n = self.tree.node(i);
        let raw_parent = state.open.last().map(|&(_, item)| item);
        // A tablist owns only tabs: keep tabs (and role-less pass-through wrapper divs below)
        // inside it, and lift any other child out as a sibling of the tablist.
        let parent = if n.role() == "tab" { raw_parent } else { lift_out_of_tablist(sink, raw_parent) };
        let end = state.ends[dfs];
        if let Some(mask) = state.modal_mask
            && !mask.included[i]
            && !mask.outer_modal[i]
        {
            // Non-modal ancestors holding an open modal or kept popup trigger are entered
            // silently; everything else outside the modal is omitted.
            state.last_flow_parent = None;
            sink.note_flow_write();
            return if !n.inert() && !n.hidden() && !self.subtree_exiting(i) && n.vis.opacity > 0.01 && !n.a11y.hidden && mask.ancestor[i] {
                dfs + 1
            } else {
                end
            };
        }
        if self.node_prunes_a11y_subtree(i, n) {
            state.last_flow_parent = None;
            sink.note_flow_write();
            return end;
        }
        let busy = n.a11y.more.as_deref().is_some_and(|m| m.busy());
        let test_id = n.a11y.more.as_deref().and_then(|m| m.test_id.as_deref()).filter(|s| !s.is_empty()).map(str::to_owned);
        // A page hands every horizontal viewport to the DOM: iOS scrolls it natively, at the
        // compositor's rate, with axis locking, momentum and text selection.
        let parent_flow = parent.map_or(state.root_flow, |p| sink.flow_at(p));
        let node_flow = n.flow();
        let item_dir = (node_flow != parent_flow).then(|| flow_name(node_flow));
        let last_item_flow = sink.last_flow();
        let node_secure = n.is_secure() || n.in_secure();
        let parent_lang = parent.map_or(state.root_lang, |p| sink.lang_at(p));
        let node_lang = (!node_secure).then(|| self.tree.tables.node_lang(n)).flatten();
        let eff_lang = node_lang.or(state.root_lang);
        let item_lang = (eff_lang != parent_lang).then_some(eff_lang);
        let last_item_lang = sink.last_lang();
        if self.host.page.is_some() && n.scroll_axes == ScrollAxes::X {
            let shift = self.node_scroll_shift(i, true);
            let mut item = A11yItem::new("scroll_x", &n.path, rect);
            item.tag = Some("div");
            item.busy = busy;
            item.test_id = test_id;
            let (wd, wl) = dir_lang_for(sink, state, raw_parent, node_flow, eff_lang);
            sink.emit(item, raw_parent, wd, node_flow, wl, eff_lang);
            sink.note_container(OWN_SCROLL_X);
            state.open.push((end, sink.len() - 1));
            state.scrollers.push((end, shift));
            state.last_flow_parent = None;
            sink.note_flow_write();
            return dfs + 1;
        }
        let in_control = dfs < state.control_end;
        if let Some(inp) = n.input.as_deref() {
            let secure = n.is_secure();
            let automation = self.host.web_automation;
            // Editable comboboxes mirror both closed and open; other text/password fields omit
            // while focused in default mode (so the bridge's active field is sole textbox) and
            // stay mounted in automation mode. Secure inputs never place their value in DOM.
            let is_combo = !secure && n.role() == "combobox";
            if !in_control && rect[2] > 0.0 && rect[3] > 0.0 && (is_combo || automation || self.focused_index() != Some(i)) {
                let (named, help_as_name) = self.mirror_name_with_help(i, None);
                let label = named.unwrap_or_else(|| inp.placeholder.clone());
                let value = if secure {
                    String::new()
                } else {
                    self.mirror_value(i).map(str::to_owned).unwrap_or_else(|| inp.edit.display_plain())
                };
                if !is_combo || automation || !label.is_empty() || !value.is_empty() || test_id.is_some() {
                    let aria = self.mirror_aria_with(i, state.id_counts);
                    let mut item = A11yItem::new(if is_combo && !automation { "button" } else { "textbox" }, &n.path, rect);
                    if automation {
                        item.tag = Some(if !is_combo && aria.multiline() { "textarea" } else { "input" });
                        if !is_combo { item.secure = secure; }
                    }
                    item.role = Some(if is_combo { "combobox" } else if !secure && n.role() == "searchbox" { "searchbox" } else { "textbox" });
                    if is_combo {
                        item.level = n.a11y.level;
                        item.expanded = n.a11y.expanded;
                    }
                    item.value = value;
                    if !secure && !automation && self.focused_index() != Some(i) {
                        populate_textbox_text(self, i, inp, &mut item, self.mirror_value(i).is_none(), zoom);
                    }
                    self.stamp_mirror_item(&mut item, i, label, help_as_name, self.node_disabled(i), busy, test_id, Some(aria), state.id_counts);
                    if parent != raw_parent { mark_lifted(sink, raw_parent, parent); }
                    sink.emit(item, parent, item_dir, node_flow, item_lang, eff_lang);
                }
            }
            state.last_flow_parent = None;
            sink.note_flow_write();
            return if n.text_spec().is_some_and(|t| !t.cold.line_widgets.is_empty()) { dfs + 1 } else { end };
        }
        let presentational = matches!(n.role(), "none" | "presentation");
        let live = effective_live(n);
        let live_role = roles::default_live(n.role()).and_then(|_| roles::container_aria(n.role()));
        let text_aria = (n.text().is_some()
            && (end <= dfs.saturating_add(1)
                || (self.tree.topo_is_synced() && {
                    let rp = self.tree.is_present(i);
                    !self.tree.children(i).any(|c| {
                        !(rp && self.tree.is_exiting(c)) && state.dfs.dfs_of(c).is_some_and(|cd| cd < end) && {
                            let cid = self.tree.node(c).id;
                            !self.is_exiting(cid) && self.scene_contains_at(c, cid)
                        }
                    })
                })))
            .then(|| {
                roles::container_aria(n.role())
                    .or_else(|| (n.role() == "blockquote").then_some("blockquote"))
            })
            .flatten();
        let raw_href = n.a11y.more.as_ref().and_then(|m| m.href.as_deref());
        // A labelled `group` (a game's surface naming its keys, a set of controls), an
        // explicit `role("group")` with a role description, or a group carrying custom actions
        // is a div with `role="group"`.
        let explicit_group_rd = n.role() == "group" && n.explicit_group() && self.a11y_role_description(i).is_some();
        let has_custom = n.handlers.get().is_some_and(|h| h.custom_a11y_actions.as_deref().is_some_and(|a| !a.is_empty()));
        // WAI-ARIA `role("none")` / `role("presentation")` suppresses only this element's own
        // role/wrapper while still walking its accessible descendants (matching native
        // `a11y/tree.rs`). Focusable elements, custom actions, and active live regions override
        // the presentational role and keep a wrapper (or live text node) for themselves.
        let keep_focusable = presentational && self.can_focus(i);
        let keep_live = presentational
            && matches!(n.a11y.live, Some(crate::LiveRegion::Polite | crate::LiveRegion::Assertive));
        let keep_pres_group = presentational && (keep_focusable || has_custom);
        let keep_pres_live_box = keep_live && n.text().is_none();
        let keep_pres_live_text = keep_live && !keep_pres_group && n.text().is_some();
        if presentational
            && (in_control || (!keep_pres_group && !keep_pres_live_box && !keep_pres_live_text))
        {
            if !in_control && let Some(ti) = test_id {
                let (wd, wl) = dir_lang_for(sink, state, raw_parent, node_flow, eff_lang);
                sink.emit(test_id_div(&n.path, rect, busy, ti), raw_parent, wd, node_flow, wl, eff_lang);
                sink.note_container(OWN_PRES_TEST_ID);
                state.open.push((end, sink.len() - 1));
                state.inline = None;
                sink.note_inline_write();
            }
            state.last_flow_parent = None;
            sink.note_flow_write();
            return dfs + 1;
        }
        let labelled_group = (n.role() == "group" && (self.mirror_name(i).is_some() || explicit_group_rd || has_custom))
            || keep_pres_group;
        let live_group = (n.role() == "group" && n.text().is_none() && n.handlers.on_press.is_none()
            && raw_href.is_none() && live.is_some())
            || keep_pres_live_box;
        let ordered_list = n.role() == "list" && n.a11y.more.as_deref().is_some_and(|m| m.list_start.is_some());
        let heading_container = !in_control
            && n.role() == "heading"
            && n.text_spec().is_none()
            && raw_href.is_none()
            && n.handlers.on_press.is_none()
            && self.has_descendant_control(i, dfs, end, state.dfs, true);
        let container_tag = (n.text().is_none() || (live_role.is_none() && text_aria.is_none()))
            .then(|| if ordered_list { Some("ol") } else { roles::container_tag(n.role()) })
            .flatten()
            .or_else(|| heading_container.then(|| heading_tag(n.a11y.level)))
            .or((labelled_group || live_group).then_some("div"));
        let app_scroll = self.is_mirrored_scroller(i, self.host.page.is_some(), in_control, state.modal_mask);
        if !in_control && (container_tag.is_some() || app_scroll) {
            let mut item = A11yItem::new("group", &n.path, rect);
            item.tag = Some(container_tag.unwrap_or("div"));
            item.role = roles::container_aria(n.role()).or(labelled_group.then_some("group"));
            item.live = live;
            item.level = if heading_container { None } else { n.a11y.level };
            item.expanded = n.a11y.expanded;
            item.id = self.mirror_node_id_with(i, state.id_counts);
            item.set = self.mirror_set_pos(i);
            self.stamp_mirror_state(i, &mut item, false);
            let pres_text = keep_pres_group
                .then(|| n.text_spec().filter(|t| !t.redacted).map(|t| clean_slice(t, 0, t.content_str().len())))
                .flatten();
            let (named, help_as_name) = self.mirror_name_with_help(i, pres_text);
            let disabled = if presentational { self.node_disabled(i) } else { n.a11y.disabled };
            self.stamp_mirror_item(&mut item, i, named.unwrap_or_default(), help_as_name, disabled, busy, test_id, None, state.id_counts);
            if app_scroll {
                let s_shift = self.node_scroll_shift(i, false);
                item.scroll = Some(app_scroll_value(s_shift, zoom));
                state.scrollers.push((end, s_shift));
            }
            let transparent = item.role.is_none() && item.tag == Some("div") && item.live.is_none();
            let (cp, cd, cl) = if transparent && raw_parent != parent {
                let (wd, wl) = dir_lang_for(sink, state, raw_parent, node_flow, eff_lang);
                (raw_parent, wd, wl)
            } else {
                if parent != raw_parent { mark_lifted(sink, raw_parent, parent); }
                (parent, item_dir, item_lang)
            };
            sink.emit(item, cp, cd, node_flow, cl, eff_lang);
            sink.note_container(if app_scroll { OWN_APP_SCROLL } else { OWN_CONTAINER });
            let host = sink.len() - 1;
            state.open.push((end, host));
            let act_parent = lift_out_of_tablist(sink, Some(host));
            let (act_dir, act_lang) = if act_parent == Some(host) { (None, None) } else { dir_lang_for(sink, state, act_parent, node_flow, eff_lang) };
            self.push_web_custom_actions(i, rect, act_parent, act_dir, act_lang, |act| {
                if act_parent != Some(host) { mark_lifted(sink, Some(host), act_parent); }
                sink.push(act, node_flow, eff_lang);
            });
            state.last_flow_parent = None;
            sink.note_flow_write();
            return dfs + 1;
        }
        if !presentational && let Some(href) = raw_href.and_then(|u| crate::open_url::check_href(u).ok()) {
            let desc = super::helpers::descendant_label_dfs(self, i, end, state.dfs, state.modal_mask);
            let (named, help_as_name) = self.mirror_name_with_help(i, (!desc.is_empty()).then_some(desc));
            if (named.is_some() || test_id.is_some()) && rect[2] > 0.0 && rect[3] > 0.0 {
                let mut item = A11yItem::new("link", &n.path, rect);
                item.href = Some(href);
                item.id = self.mirror_node_id_with(i, state.id_counts);
                self.stamp_mirror_item(&mut item, i, named.unwrap_or_default(), help_as_name, n.a11y.disabled, busy, test_id, None, state.id_counts);
                populate_control_text(self, i, dfs, end, state.dfs, state.modal_mask, false, &mut item, zoom);
                if parent != raw_parent { mark_lifted(sink, raw_parent, parent); }
                sink.emit(item, parent, item_dir, node_flow, item_lang, eff_lang);
            }
            state.last_flow_parent = None;
            sink.note_flow_write();
            return end;
        }
        if !in_control && matches!(n.role(), "image" | "img") && let (Some(label), help_as_name) = self.mirror_name_with_help(i, None) {
            let mut item = A11yItem::new("image", &n.path, rect);
            self.stamp_mirror_item(&mut item, i, label, help_as_name, false, busy, test_id, None, state.id_counts);
            if parent != raw_parent { mark_lifted(sink, raw_parent, parent); }
            sink.emit(item, parent, item_dir, node_flow, item_lang, eff_lang);
            state.last_flow_parent = None;
            sink.note_flow_write();
            return end;
        }
        if !in_control && n.role() == "progressbar" {
            let (named, help_as_name) = self.mirror_name_with_help(i, None);
            if named.is_some() || test_id.is_some() {
                let mut item = A11yItem::new("progressbar", &n.path, rect);
                item.role = Some("progressbar");
                item.live = live;
                item.range = finite_range(n);
                item.value_text = self.mirror_value(i).unwrap_or_default().to_owned();
                self.stamp_mirror_item(&mut item, i, named.unwrap_or_default(), help_as_name, n.a11y.disabled, busy, test_id, None, state.id_counts);
                if parent != raw_parent { mark_lifted(sink, raw_parent, parent); }
                sink.emit(item, parent, item_dir, node_flow, item_lang, eff_lang);
                state.last_flow_parent = None;
                sink.note_flow_write();
                return end;
            }
        }
        let control_role = roles::web_control_role(n.role());
        let proxy_actions = n.a11y.more.as_deref().and_then(|m| m.proxy.actions);
        let delegated_control = control_role.is_some()
            && !n.a11y.disabled
            && proxy_actions.map_or_else(|| self.a11y_role(i).is_some_and(roles::composite_item), |b| b[0])
            && self.a11y_action_ancestor(i).is_some();
        let range_or_combo = matches!(control_role, Some("combobox" | "slider" | "spinbutton" | "scrollbar"));
        let stateful_control = control_role.is_some()
            && (n.a11y.disabled || self.takes_focus(n) || n.a11y.checked.is_some() || n.focus.selected || n.a11y.expanded.is_some());
        let button_like = raw_href.is_none()
            && n.handlers.on_a11y_action.is_none()
            && (matches!(n.role(), "button" | "link") || range_or_combo || stateful_control || n.handlers.on_press.is_some() || delegated_control)
            && !n.window_drag().is_drag() && !matches!(n.window_drag(), crate::el::WindowDrag::Resize(_));
        // Only collapse a pressable container into one button when it doesn't wrap an entire
        // multi-block section with independent buttons inside, unless it has an explicit
        // control role (such as a closable tab or treeitem with row actions, whose child
        // controls mirror as siblings).
        let nested_press = !presentational
            && button_like
            && self.has_descendant_control(i, dfs, end, state.dfs, false);
        if !presentational && button_like && (!nested_press || control_role.is_some()) && rect[2] > 0.0 && rect[3] > 0.0 {
            let desc = super::helpers::descendant_label_dfs(self, i, end, state.dfs, state.modal_mask);
            let (named, help_as_name) = self.mirror_name_with_help(i, (!desc.is_empty()).then_some(desc));
            let label = named.unwrap_or_default();
            let value = self.mirror_value(i).unwrap_or_default().to_owned();
            let is_range = matches!(control_role, Some("slider" | "spinbutton" | "scrollbar"));
            let range = is_range.then(|| finite_range(n)).flatten();
            if !label.is_empty() || !value.is_empty() || (control_role == Some("scrollbar") && range.is_some()) || test_id.is_some() {
                let mut item = A11yItem::new("button", &n.path, rect);
                item.level = n.a11y.level;
                item.expanded = n.a11y.expanded;
                if is_range { item.range = range; item.value_text = value; } else { item.value = value; }
                self.stamp_mirror_item(&mut item, i, label, help_as_name, n.a11y.disabled, busy, test_id, None, state.id_counts);
                item.disabled_pressable = item.disabled && proxy_actions.is_none() && !self.node_press_disabled(i) && n.handlers.on_press.is_some();
                if let Some(role) = control_role {
                    item.role = Some(role);
                    item.set = self.mirror_set_pos(i);
                }
                if !is_range { populate_control_text(self, i, dfs, end, state.dfs, state.modal_mask, control_role == Some("combobox"), &mut item, zoom); }
                self.stamp_mirror_state(i, &mut item, true);
                if parent != raw_parent { mark_lifted(sink, raw_parent, parent); }
                sink.emit(item, parent, item_dir, node_flow, item_lang, eff_lang);
                let act_parent = lift_out_of_tablist(sink, parent);
                let (act_dir, act_lang) = if act_parent == parent { (item_dir, item_lang) } else { dir_lang_for(sink, state, act_parent, node_flow, eff_lang) };
                self.push_web_custom_actions(i, rect, act_parent, act_dir, act_lang, |act| {
                    if act_parent != parent { mark_lifted(sink, parent, act_parent); }
                    sink.push(act, node_flow, eff_lang);
                });
                state.last_flow_parent = None;
                sink.note_flow_write();
                return if nested_press { state.control_end = state.control_end.max(end); dfs + 1 } else { end };
            }
        }
        let is_live_text = live_role.is_some() || live.is_some();
        if !in_control && let Some(spec) = n.text_spec().filter(|t| !t.redacted && (is_live_text || (rect[2] > 0.0 && rect[3] > 0.0))) {
            let positioned = spec.positioned();
            let nins = self.node_inset(n);
            let (mut text_rect, mut runs) = if let Some(pt) = positioned {
                let z = self.paint.drawn_scale.get(i).copied().unwrap_or(1.0).max(1e-4);
                let tr = inset_rect(rect, nins.map(|v| v * z * zoom));
                let scale = match pt.view_box_size() {
                    Some(_) => pt.scale_for(tr[2], tr[3]),
                    None => [z * zoom, z * zoom],
                };
                (tr, positioned_runs(&n.path, spec, pt, scale, eff_lang))
            } else {
                (inset_rect(rect, nins.map(|v| v * zoom)), text_runs(&n.path, spec, eff_lang))
            };
            let selectable = spec.selectable || state.selects.get(i).copied().unwrap_or(false);
            if !runs.is_empty() || is_live_text || test_id.is_some() {
                let is_heading = n.role() == "heading";
                let text_disabled = self.node_disabled(i);
                let item_aria = self.mirror_aria_with(i, state.id_counts);
                let plain_text = positioned.is_none() && !is_heading && !is_live_text && text_aria.is_none() && !busy && !text_disabled && item_aria.role_description.is_none() && item_aria.current.is_none() && test_id.is_none();
                let caret_browsable = self.caret_browsing_host_of(i).is_some();
                // Flowed word-by-word paragraphs (`pr_chips::flow`) put sibling words (or 1-word
                // wrapper rows) inside one flex-wrap line row: merge consecutive inline text runs
                // sharing that flow container so screen readers and Find-in-page see whole sentences.
                let flow_group = (!caret_browsable && n.key.as_deref().is_some_and(|k| k.starts_with("flow-")))
                    .then(|| n.parent().map(|p| {
                        if self.tree.node(p).key.is_none() { self.tree.node(p).parent().unwrap_or(p) } else { p }
                    }))
                    .flatten();
                let text_transform = text_transform_name(spec.case());
                if plain_text && flow_group.is_some() && flow_group == state.last_flow_parent
                    && last_item_flow == Some(node_flow)
                    && last_item_lang == Some(eff_lang)
                    && sink.last_item().is_some_and(|it| {
                        is_mergeable_text(it) && it.font.as_ref().and_then(|f| f.text_transform) == text_transform
                    })
                {
                    if let Some(prev) = sink.last_item_mut() {
                        merge_flow(prev, rect, runs);
                    }
                    sink.note_merged();
                    return dfs + 1;
                }
                if positioned.is_none() && spec.cold.align_y != Align::Start && let Some(laid) = n.text_layout() {
                    let th = text_height(spec, laid.view(), self.env.scale) * zoom / self.env.scale;
                    let ty = text_y(spec, text_rect[1], text_rect[1] + text_rect[3], th);
                    text_rect[1] = round1(ty);
                    text_rect[3] = round1(th.min(text_rect[3]).max(0.0));
                }
                let inline_candidate = plain_text && !caret_browsable && flow_group.is_none();
                if inline_candidate
                    && let Some(prev) = state.inline.filter(|l| l.item + 1 == sink.len() && l.parent == n.parent())
                    && let Some(gap) = prev.gap(self.node_target(i), spec.style, spec.case(), selectable, node_flow, eff_lang)
                    && sink.last_item().is_some_and(is_mergeable_text)
                {
                    if let Some(item) = sink.last_item_mut() {
                        join_inline(item, text_rect, runs, gap > spec.style.size * 0.15);
                    }
                    state.inline = Some(Inline { right: self.node_target(i)[2], ..prev });
                    sink.note_inline_write();
                    sink.note_merged();
                    return dfs + 1;
                }
                let shaped_width = positioned.is_none()
                    .then(|| apply_shaped_text_metrics(self, i, spec, &mut text_rect, &mut runs, node_flow, flow_group.is_some(), zoom))
                    .flatten();
                let (plain, rich_runs) = if runs.is_empty() {
                    (String::new(), Vec::new())
                } else if runs.len() == 1 && runs[0].is_plain() && flow_group.is_none() {
                    (runs.into_iter().next().unwrap().text, Vec::new())
                } else {
                    (String::new(), runs)
                };
                let inline_candidate = inline_candidate && rich_runs.iter().all(|r| r.shaped_width.is_none());
                let mut item = A11yItem::new(if is_heading { "heading" } else { "text" }, &n.path, text_rect);
                item.shaped_width = shaped_width;
                item.font_size = round1(spec.style.size * zoom);
                item.level = is_heading.then(|| n.a11y.level.unwrap_or(2).clamp(1, 6));
                item.role = if is_heading { None } else { live_role.or(text_aria) };
                item.live = live;
                item.disabled = text_disabled;
                item.busy = busy;
                item.aria = item_aria;
                item.test_id = test_id;
                item.text = plain;
                item.runs = rich_runs;
                if item.role.is_some() { self.stamp_mirror_state(i, &mut item, false); }
                item.id = if is_heading || item.role.is_some() { self.mirror_node_id_with(i, state.id_counts) } else { None };
                // Laid out in the drawn text's font, so the browser's Find highlight (and, in a
                // page, its selection) lands on the glyphs.
                item.font = Some(a11y_font_for(self, spec, zoom));
                if self.host.page.is_some() { item.selectable = selectable; }
                if parent != raw_parent { mark_lifted(sink, raw_parent, parent); }
                sink.emit(item, parent, item_dir, node_flow, item_lang, eff_lang);
                state.last_flow_parent = if plain_text { flow_group } else { None };
                sink.note_flow_write();
                state.inline = inline_candidate.then(|| {
                    let nt = self.node_target(i);
                    Inline {
                    parent: n.parent(), item: sink.len() - 1, right: nt[2],
                    top: nt[1], bottom: nt[3], style: spec.style,
                    case: spec.case(), selectable, flow: node_flow, lang: eff_lang,
                }});
                sink.note_inline_write();
                if inline_candidate { sink.note_inline_candidate(); }
                return dfs + 1;
            }
        } else if !in_control
            && (n.role() == "heading" || (n.role() == "paragraph" && n.text_spec().is_none() && (is_live_text || (rect[2] > 0.0 && rect[3] > 0.0))))
            && let (Some(lbl), help_as_name) = self.mirror_name_with_help(i, None)
        {
            let is_heading = n.role() == "heading";
            let mut item = A11yItem::new(if is_heading { "heading" } else { "text" }, &n.path, rect);
            item.font_size = round1(if is_heading { 16.0 } else { 14.0 } * zoom);
            item.level = is_heading.then(|| n.a11y.level.unwrap_or(2).clamp(1, 6));
            item.live = live;
            self.stamp_mirror_item(&mut item, i, lbl, help_as_name, !is_heading && self.node_disabled(i), busy, test_id, None, state.id_counts);
            item.id = self.mirror_node_id_with(i, state.id_counts);
            if parent != raw_parent { mark_lifted(sink, raw_parent, parent); }
            sink.emit(item, parent, item_dir, node_flow, item_lang, eff_lang);
            state.last_flow_parent = None;
            sink.note_flow_write();
            state.inline = None;
            sink.note_inline_write();
            return dfs + 1;
        }
        // Plain unmirrored container (or zero-size leaf) carrying `El::test_id`: emit a
        // role-less `<div>` holding its mirrored children so `getByTestId` resolves it
        // without altering the accessibility tree.
        if !in_control && let Some(ti) = test_id {
            let (wd, wl) = dir_lang_for(sink, state, raw_parent, node_flow, eff_lang);
            sink.emit(test_id_div(&n.path, rect, busy, ti), raw_parent, wd, node_flow, wl, eff_lang);
            sink.note_container(OWN_PRES_TEST_ID);
            state.open.push((end, sink.len() - 1));
            state.last_flow_parent = None;
            sink.note_flow_write();
            state.inline = None;
            sink.note_inline_write();
        }
        dfs + 1
    }
}
