//! Web accessibility focus proxy projection (focused control, active descendant, inline links,
//! and caret browsing selection).
#![cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]

use std::borrow::Cow;
use std::hash::{Hash, Hasher};

use rune_json::{Value, json};

use super::patch::{
    DEFAULT_PASSWORD_INPUT_LABEL, DEFAULT_TEXT_INPUT_LABEL, clean_zero, resolved_field_labels,
};
use super::text::{clean_slice_for, link_description};
use super::tree::IdKeyCounts;
use super::{A11yMirror, CheckedAttr, RuntimeCore, checked_attr, checked_str, clean_slice, finite_range, round1};
use crate::a11y::roles;
#[allow(unused_imports)]
use crate::runtime::web::ext::*;

#[derive(Clone, Copy)]
struct FocusContainer {
    node: usize,
    ak_role: crate::a11y::Role,
    aria_role: &'static str,
}

fn is_cell_focus_role(focus_role: &str) -> bool {
    matches!(focus_role, "gridcell" | "cell" | "columnheader" | "rowheader")
}

fn is_context_owned_focus_role(focus_role: &str) -> bool {
    matches!(
        focus_role,
        "listitem"
            | "option"
            | "treeitem"
            | "tab"
            | "menuitem"
            | "menuitemcheckbox"
            | "menuitemradio"
            | "radio"
            | "article"
            | "row"
            | "gridcell"
            | "cell"
            | "columnheader"
            | "rowheader"
    )
}

fn focus_container_role_for(
    focus_role: &str,
    ancestor_role: crate::a11y::Role,
) -> Option<&'static str> {
    use crate::a11y::Role;
    match (focus_role, ancestor_role) {
        ("listitem", Role::List) => Some("list"),
        ("option", Role::ListBox) => Some("listbox"),
        ("treeitem", Role::Tree) => Some("tree"),
        ("tab", Role::TabList) => Some("tablist"),
        ("menuitem" | "menuitemcheckbox" | "menuitemradio", Role::Menu) => Some("menu"),
        ("menuitem" | "menuitemcheckbox" | "menuitemradio", Role::MenuBar) => Some("menubar"),
        ("radio", Role::RadioGroup) => Some("radiogroup"),
        ("article", Role::Feed) => Some("feed"),
        ("row" | "gridcell" | "cell" | "columnheader" | "rowheader", Role::Grid) => Some("grid"),
        ("row" | "gridcell" | "cell" | "columnheader" | "rowheader", Role::Table) => Some("table"),
        ("row" | "gridcell" | "cell" | "columnheader" | "rowheader", Role::TreeGrid) => {
            Some("treegrid")
        }
        _ => None,
    }
}

fn is_focus_container_boundary(role: crate::a11y::Role) -> bool {
    use crate::a11y::Role;
    matches!(
        role,
        Role::Dialog | Role::AlertDialog | Role::Window | Role::Document
    )
}

fn is_nested_set_container(role: crate::a11y::Role) -> bool {
    use crate::a11y::Role;
    matches!(
        role,
        Role::List
            | Role::ListBox
            | Role::Tree
            | Role::TabList
            | Role::Menu
            | Role::MenuBar
            | Role::RadioGroup
            | Role::Feed
            | Role::Grid
            | Role::Table
            | Role::TreeGrid
            | Role::Dialog
            | Role::AlertDialog
            | Role::Window
            | Role::Document
    )
}

#[allow(dead_code)]
#[doc(hidden)]
pub trait WebA11yFocusCoreExt {
    fn web_a11y_focus<'a>(&self, mirror: &'a mut A11yMirror) -> Option<&'a str>;
}

impl WebA11yFocusCoreExt for RuntimeCore {
    fn web_a11y_focus<'a>(&self, mirror: &'a mut A11yMirror) -> Option<&'a str> {
        let link_focus = self.link_focus();
        // A field naming a highlighted row (`El::active_descendant`, the palette's): the row is
        // what a reader is told about, as the native trees hand it focus.
        let focused = self.focused_index().map(|i| {
            // Secure inputs stay on the password focus proxy and never announce suggestion rows.
            // Targets masked behind an active modal are also dropped so the focus proxy cannot
            // expose inert background nodes.
            let in_secure = std::iter::successors(Some(i), |&j| self.tree.node(j).parent())
                .any(|j| self.tree.node(j).is_secure());
            let active = (!in_secure)
                .then(|| self.a11y_active_descendant(i))
                .flatten()
                .filter(|&j| {
                    self.active_modal().is_none()
                        || self.modal_member(j)
                        || self
                            .a11y_modal_mask()
                            .is_some_and(|m| m.included.get(j).copied().unwrap_or(false))
                });
            let target = active.unwrap_or(i);
            let inline_link = (active.is_none() && !self.tree.node(target).is_secure())
                .then_some(link_focus)
                .flatten()
                .filter(|&k| {
                    self.tree.node(target)
                        .text_spec()
                        .filter(|t| !t.redacted)
                        .and_then(|spec| spec.cold.links.get(k))
                        .is_some()
                });
            let text_owner = !in_secure && self.web_has_editable_focus();
            (i, active, target, inline_link, text_owner)
        });
        let rect = focused.map_or([0.0; 4], |(_, _, target, inline_link, _)| {
            self.web_focus_rect(target, inline_link)
        });
        let nodes_gen = self.tree.nodes_gen();
        let text_fill_gen = self.tree.text_fill_gen;
        let labels_epoch = crate::labels::epoch();
        let focus_path = self.kbd.focus.path();
        let caret_digest = self.web_caret_selection_digest();
        let rect_bits = rect.map(f32::to_bits);
        if mirror.focus_at.0 == self.commit.commits
            && mirror.focus_at.1 == self.frame.live_text_gen
            && mirror.focus_at.2 == nodes_gen
            && mirror.focus_at.3 == text_fill_gen
            && mirror.focus_at.4 == labels_epoch
            && mirror.focus_at.5.as_deref() == focus_path
            && mirror.focus_at.6 == link_focus
            && mirror.focus_at.7 == caret_digest
            && mirror.focus_at.8 == rect_bits
        {
            return None;
        }
        mirror.focus_at.0 = self.commit.commits;
        mirror.focus_at.1 = self.frame.live_text_gen;
        mirror.focus_at.2 = nodes_gen;
        mirror.focus_at.3 = text_fill_gen;
        mirror.focus_at.4 = labels_epoch;
        match (focus_path, &mut mirror.focus_at.5) {
            (Some(path), Some(cached)) => path.clone_into(cached),
            (Some(path), slot @ None) => *slot = Some(path.to_owned()),
            (None, slot) => *slot = None,
        }
        mirror.focus_at.6 = link_focus;
        mirror.focus_at.7 = caret_digest;
        mirror.focus_at.8 = rect_bits;
        let patch_sent_fl = mirror.patch.has_sent_field_labels();
        let id_counts = mirror.tree_cache.fresh_id_counts(self.commit.commits, nodes_gen, self.frame.live_layout_gen);
        let mut emitted_fl: Option<(Cow<'static, str>, Cow<'static, str>)> = None;
        let next = focused.map(|(i, active, _, inline_link, text_owner)| match active {
            Some(row) => {
                let mut item = self.web_focus_item(row, None, rect, id_counts);
                if item.is_object() {
                    if text_owner {
                        item["te"] = json!(true);
                    }
                    item["f"] = json!(self.mirror_name_with_help(i, None).0.unwrap_or_default());
                    if let Some(ac) = self.mirror_aria_with(i, id_counts).auto_complete {
                        item["fac"] = json!(ac.as_aria());
                    }
                    let host = self.tree.node(i);
                    if host.input.is_some()
                        && host.role() != "combobox"
                        && let Some(ti) = host.a11y.more.as_deref().and_then(|m| m.test_id.as_deref()).filter(|s| !s.is_empty())
                    {
                        item["fti"] = json!(ti);
                    }
                    self.web_attach_caret_selection(i, &mut item);
                    if text_owner {
                        emitted_fl = Self::web_attach_field_labels(patch_sent_fl, &mut item);
                    }
                }
                item.to_string()
            }
            None => {
                let mut item = self.web_focus_item(i, inline_link, rect, id_counts);
                if item.is_object() {
                    let is_textbox = item.get("o").and_then(Value::as_str) == Some("textbox");
                    if text_owner && !is_textbox {
                        item["te"] = json!(true);
                    }
                    let is_secure = item.get("sec").and_then(Value::as_bool) == Some(true);
                    if is_textbox || is_secure || text_owner {
                        emitted_fl = Self::web_attach_field_labels(patch_sent_fl, &mut item);
                    }
                }
                item.to_string()
            }
        }).unwrap_or_default();
        let focus_owner = focused.map(|(i, _, _, _, text_owner)| {
            (self.tree.node(i).id.0, self.tree.node(i).path.as_str(), text_owner)
        });
        let same_owner = match (&mirror.focus_owner, focus_owner) {
            (Some((pid, ppath, pt)), Some((id, path, t))) => {
                *pid == id && ppath.as_str() == path && *pt == t
            }
            (None, None) => true,
            _ => false,
        };
        if mirror.focus_json == next && same_owner { return None; }
        if let Some((text, password)) = emitted_fl {
            mirror.patch.note_sent_field_labels(&text, &password);
        }
        mirror.focus_json = next;
        match (focus_owner, &mut mirror.focus_owner) {
            (Some((id, path, t)), Some((pid, ppath, pt))) => {
                *pid = id;
                path.clone_into(ppath);
                *pt = t;
            }
            (Some((id, path, t)), slot @ None) => *slot = Some((id, path.to_owned(), t)),
            (None, slot) => *slot = None,
        }
        Some(&mirror.focus_json)
    }
}

trait WebA11yFocusHelpers {
    fn web_caret_selection_digest(&self) -> u64;
    fn web_focus_rect(&self, i: usize, inline_link: Option<usize>) -> [f32; 4];
    fn web_attach_field_labels(
        patch_sent_fl: bool,
        o: &mut Value,
    ) -> Option<(Cow<'static, str>, Cow<'static, str>)>;
    fn web_focus_item(&self, i: usize, inline_link: Option<usize>, rect: [f32; 4], id_counts: Option<&IdKeyCounts>) -> Value;
    fn resolve_focus_container(
        &self,
        i: usize,
        focus_role: &str,
    ) -> (Option<FocusContainer>, Option<usize>);
    fn is_semantic_tree_group(&self, p: usize, p_role: Option<crate::a11y::Role>) -> bool;
    fn is_semantic_tree_branch(&self, p: usize) -> bool;
    fn focus_node_pruned(&self, j: usize) -> bool;
    fn non_virtual_set_pos(
        &self,
        i: usize,
        role: crate::a11y::Role,
        focus_role: &str,
        container: FocusContainer,
    ) -> Option<(usize, Option<usize>)>;
    fn web_attach_caret_selection(&self, host: usize, o: &mut Value);
}

impl WebA11yFocusHelpers for RuntimeCore {
    /// An app's focus, for the canvas's focus proxy (`focusA11y` in `bridge.js`): the page keeps
    /// the browser's focus on the canvas (keys go there) or its text field, so without this a
    /// reader heard nothing as Tab, arrows or a request moved Rune's focus. The focused
    /// element's ARIA role, name, description and states; empty when nothing has focus. `None`
    /// when unchanged since the last call.
    fn web_caret_selection_digest(&self) -> u64 {
        let Some((h, ai, a, fi, f)) = self.caret_browse_endpoints() else { return 0 };
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        (
            self.tree.node(h).id.0,
            self.a11y_caret_active_descendant(h).map(|r| self.tree.node(r).id.0),
            self.tree.node(ai).path.as_str(),
            a,
            self.tree.node(fi).path.as_str(),
            f,
        )
            .hash(&mut hasher);
        hasher.finish().max(1)
    }

    /// Focused target's CSS-pixel border box `[x, y, w, h]` relative to the canvas viewport,
    /// scaled by UI zoom and quantized to 0.1 px (matching `mirror_rect`).
    fn web_focus_rect(&self, i: usize, inline_link: Option<usize>) -> [f32; 4] {
        let b = match inline_link {
            Some(k) => self
                .link_boxes_for(i, k, self.drawn_box(i))
                .into_iter()
                .map(|(_, r)| r)
                .reduce(|a, b| [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])])
                .unwrap_or_else(|| self.drawn_box(i)),
            None => self.drawn_box(i),
        };
        let z = f64::from(self.zoom());
        let (left, right) = (f64::from(b[0]) * z, f64::from(b[2]) * z);
        let (top, bottom) = (f64::from(b[1]) * z, f64::from(b[3]) * z);
        [
            clean_zero(round1(left as f32)),
            clean_zero(round1(top as f32)),
            clean_zero(round1((right - left).max(0.0) as f32)),
            clean_zero(round1((bottom - top).max(0.0) as f32)),
        ]
    }

    fn web_attach_field_labels(
        patch_sent_fl: bool,
        o: &mut Value,
    ) -> Option<(Cow<'static, str>, Cow<'static, str>)> {
        let (text, password) = resolved_field_labels();
        if text != DEFAULT_TEXT_INPUT_LABEL
            || password != DEFAULT_PASSWORD_INPUT_LABEL
            || patch_sent_fl
        {
            o["fl"] = json!([&*text, &*password]);
            Some((text, password))
        } else {
            None
        }
    }

    fn web_focus_item(&self, i: usize, inline_link: Option<usize>, rect: [f32; 4], id_counts: Option<&IdKeyCounts>) -> Value {
        let n = self.tree.node(i);
        if let Some(k) = inline_link
            && let Some(spec) = n.text_spec().filter(|t| !t.redacted)
            && let Some(link) = spec.cold.links.get(k)
        {
            let role = roles::map(link.role, &roles::RoleCtx {
                pressable: true, focusable: true, input: false, multiline: false, secure: false, scrolls: false, modal: false,
                default_button: false, labelled: true, keyed: true, has_text: true, image: false,
            }).map_or("link", roles::focus_role);
            let name = link.label.as_deref().filter(|s| !s.trim().is_empty()).map(str::to_owned)
                .unwrap_or_else(|| clean_slice_for(spec, n.input.as_deref(), link.start as usize, link.end as usize));
            let mut o = Value::Object(Vec::new());
            o["id"] = json!(format!("{}:{k}", n.id.0));
            o["o"] = json!(role);
            o["t"] = json!(&name);
            o["r"] = json!(rect);
            if let Some(d) = link_description(link.help.as_deref(), &name) {
                o["d"] = json!(d);
            }
            if self.node_disabled(i) || n.inert() { o["dis"] = json!(true); }
            return o;
        }
        let role = self.a11y_role(i);
        let base_focus_role = role.map_or("group", roles::focus_role);
        let (container, row_ancestor) = self.resolve_focus_container(i, base_focus_role);
        let focus_role = if role == Some(crate::a11y::Role::Cell)
            && container
                .is_some_and(|c| matches!(c.ak_role, crate::a11y::Role::Grid | crate::a11y::Role::TreeGrid))
        {
            "gridcell"
        } else {
            base_focus_role
        };
        let mut o = Value::Object(Vec::new());
        o["id"] = json!(n.id.0.to_string());
        o["o"] = json!(focus_role);
        o["r"] = json!(rect);
        let desc = self.descendant_label_subtree(i, None);
        let (named, help_as_name) = self.mirror_name_with_help(i, (!desc.is_empty()).then_some(desc));
        let name = named
            .or_else(|| n.input.as_deref().map(|inp| inp.placeholder.clone()).filter(|s| !s.is_empty()))
            .unwrap_or_default();
        o["t"] = json!(&name);
        let description = self.mirror_description(i, (!name.is_empty()).then_some(name.as_str()), help_as_name);
        if !description.is_empty() { o["d"] = json!(description); }
        let mut selected = role.is_some_and(roles::selectable_item).then_some(n.focus.selected);
        let checked = n.a11y.checked.or_else(|| (role == Some(crate::a11y::Role::RadioButton)).then_some(if n.focus.selected { crate::el::Checked::True } else { crate::el::Checked::False }));
        if let Some(c) = checked {
            match checked_attr(Some(focus_role)) {
                Some(CheckedAttr::Pressed) => { o["pr"] = json!(checked_str(c)); }
                Some(CheckedAttr::Checked) => { o["c"] = json!(checked_str(c)); }
                Some(CheckedAttr::Selected) => { selected = Some(c == crate::el::Checked::True); }
                None => {}
            }
        }
        let in_secure = std::iter::successors(Some(i), |&j| self.tree.node(j).parent())
            .any(|j| self.tree.node(j).is_secure());
        if !in_secure && !n.path.is_empty() { o["p"] = json!(n.path.as_str()); }
        if let Some(s) = selected { o["s"] = json!(s); }
        if !in_secure && let Some(open) = n.a11y.expanded { o["x"] = json!(open); }
        if let Some(c) = container {
            o["co"] = json!(c.aria_role);
            let c_secure = std::iter::successors(Some(c.node), |&j| self.tree.node(j).parent())
                .any(|j| self.tree.node(j).is_secure());
            if !c_secure {
                if let Some(label) = self
                    .mirror_name_with_help(c.node, None)
                    .0
                    .filter(|s| !s.is_empty())
                {
                    o["cl"] = json!(label);
                }
                let c_aria = self.mirror_aria_with(c.node, id_counts);
                if c_aria.multiselectable() { o["cms"] = json!(true); }
                if let Some(or) = c_aria.orientation { o["cor"] = json!(or.as_aria()); }
                if let Some(rc) = c_aria.row_count { o["crc"] = json!(rc); }
                if let Some(cc) = c_aria.column_count { o["ccc"] = json!(cc); }
            }
        }
        if let Some(r) = row_ancestor
            && let Some(ri) = self.tree.node(r).a11y.row_index()
        {
            o["rri"] = json!(ri);
        }
        let set_pos = self.mirror_set_pos(i).or_else(|| {
            let role = role?;
            let c = container?;
            self.non_virtual_set_pos(i, role, focus_role, c)
        });
        if let Some((pos, size)) = set_pos {
            o["n"] = match size {
                Some(n) => json!([pos, n]),
                None => json!([pos, -1]),
            };
        }
        if let Some(level) = n.a11y.level { o["l"] = json!(level); }
        if n.a11y.disabled || n.inert() { o["dis"] = json!(true); }
        if n.a11y.more.as_deref().is_some_and(|m| m.busy()) { o["b"] = json!(true); }
        if !in_secure && let Some(rg) = finite_range(n) { o["rg"] = json!(rg); }
        if let Some(value) = self.mirror_value(i) { o["v"] = json!(value); }
        let aria = self.mirror_aria_with(i, id_counts);
        if aria.multiselectable() { o["ms"] = json!(true); }
        if aria.required() { o["rq"] = json!(true); }
        if aria.multiline() { o["ml"] = json!(true); }
        if aria.read_only() { o["ro"] = json!(true); }
        if aria.invalid() { o["inv"] = json!(true); }
        if aria.modal() { o["mo"] = json!(true); }
        if let Some(so) = aria.sorted_aria() { o["so"] = json!(so); }
        if let Some(rd) = aria.role_description.as_deref() { o["rd"] = json!(rd); }
        if let Some(ph) = aria.placeholder.as_deref()
            && !aria.placeholder_html_only()
        {
            o["ph"] = json!(ph);
        }
        if let Some(ks) = aria.shortcut.as_deref() { o["ks"] = json!(ks); }
        if n.input.is_some() && in_secure { o["sec"] = json!(true); }
        if n.input.is_some() && n.role() != "combobox" && focus_role == "textbox"
            && let Some(ti) = n.a11y.more.as_deref().and_then(|m| m.test_id.as_deref()).filter(|s| !s.is_empty())
        {
            o["ti"] = json!(ti);
        }
        if let Some(hp) = aria.has_popup { o["hp"] = json!(hp.as_aria()); }
        if let Some(or) = aria.orientation { o["or"] = json!(or.as_aria()); }
        if let Some(ac) = aria.auto_complete { o["ac"] = json!(ac.as_aria()); }
        if let Some(cu) = aria.current { o["cu"] = json!(cu.as_aria()); }
        if let Some(ct) = aria.controls.as_deref() { o["ct"] = json!(ct); }
        if let Some(ow) = aria.owns.as_deref() { o["ow"] = json!(ow); }
        if let Some(rc) = aria.row_count { o["rc"] = json!(rc); }
        if let Some(cc) = aria.column_count { o["cc"] = json!(cc); }
        if let Some(ri) = aria.row_index { o["ri"] = json!(ri); }
        if let Some(ci) = aria.column_index { o["ci"] = json!(ci); }
        if let Some(rs) = aria.row_span { o["rs"] = json!(rs.get()); }
        if let Some(cs) = aria.column_span { o["cs"] = json!(cs.get()); }
        self.web_attach_caret_selection(i, &mut o);
        o
    }

    fn resolve_focus_container(
        &self,
        i: usize,
        focus_role: &str,
    ) -> (Option<FocusContainer>, Option<usize>) {
        if !is_context_owned_focus_role(focus_role) {
            return (None, None);
        }
        let is_cell = is_cell_focus_role(focus_role);
        let mut row_ancestor = None;
        for p in std::iter::successors(self.tree.node(i).parent(), |&p| self.tree.node(p).parent())
        {
            let Some(anc_role) = self.a11y_role(p) else { continue; };
            if is_cell && row_ancestor.is_none() && anc_role == crate::a11y::Role::Row {
                row_ancestor = Some(p);
                continue;
            }
            if let Some(aria_role) = focus_container_role_for(focus_role, anc_role) {
                return (
                    Some(FocusContainer {
                        node: p,
                        ak_role: anc_role,
                        aria_role,
                    }),
                    row_ancestor,
                );
            }
            if is_focus_container_boundary(anc_role) {
                break;
            }
        }
        (None, row_ancestor)
    }

    fn is_semantic_tree_group(&self, p: usize, p_role: Option<crate::a11y::Role>) -> bool {
        if !matches!(p_role, None | Some(crate::a11y::Role::Group)) {
            return false;
        }
        let n = self.tree.node(p);
        n.role() == "group"
            && (n.explicit_group()
                || n.a11y.expanded.is_some()
                || n.label.as_deref().is_some_and(|l| !l.trim().is_empty())
                || n.a11y
                    .more
                    .as_deref()
                    .and_then(|m| m.labelled_by.as_deref())
                    .is_some_and(|k| !k.trim().is_empty()))
    }

    fn is_semantic_tree_branch(&self, p: usize) -> bool {
        let p_role = self.a11y_role(p);
        p_role == Some(crate::a11y::Role::TreeItem) || self.is_semantic_tree_group(p, p_role)
    }

    fn focus_node_pruned(&self, j: usize) -> bool {
        let n = self.tree.node(j);
        n.inert()
            || n.hidden()
            || self.subtree_exiting(j)
            || n.vis.opacity <= 0.01
            || n.a11y.hidden
            || !self.scene_contains_at(j, n.id)
            || (n.is_secure() && n.input.is_none())
    }

    fn non_virtual_set_pos(
        &self,
        i: usize,
        role: crate::a11y::Role,
        focus_role: &str,
        container: FocusContainer,
    ) -> Option<(usize, Option<usize>)> {
        if !roles::ordered_set(container.ak_role)
            || !roles::ordered_set_item_in(role, container.ak_role)
        {
            return None;
        }
        // Virtual containers compute set position and total through `mirror_set_pos` (including
        // `virtual_row_set_pos` filtering and unknown total `-1`); never fall back to counting
        // only the mounted viewport slice.
        let mut cur = self.tree.node(i).parent();
        while let Some(p) = cur {
            if self.semantic_view().contains_virtual(&self.tree.node(p).path) {
                return None;
            }
            if p == container.node {
                break;
            }
            cur = self.tree.node(p).parent();
        }

        let target_level = self.tree.node(i).a11y.level;
        // For unlevelled nested `treeitem`s, scope peer counting to the nearest intentional
        // semantic branch (`El::role("group")`, labelled/expanded group, or enclosing `treeitem`),
        // ignoring ordinary keyed layout wrappers (`col().key(...)`).
        let scope_root = if target_level.is_none() && focus_role == "treeitem" {
            std::iter::successors(self.tree.node(i).parent(), |&p| {
                (p != container.node)
                    .then(|| self.tree.node(p).parent())
                    .flatten()
            })
            .find(|&p| p != container.node && self.is_semantic_tree_branch(p))
            .unwrap_or(container.node)
        } else {
            container.node
        };

        let (mut pos, mut count, mut found) = (0usize, 0usize, false);
        // Break(()) stops scanning; Continue(true) descends; Continue(false) skips subtree.
        let mut visit = |j: usize| -> std::ops::ControlFlow<(), bool> {
            use std::ops::ControlFlow::{Break, Continue};
            if self.focus_node_pruned(j) {
                return Continue(false);
            }
            let j_role = self.a11y_role(j);
            if target_level.is_none()
                && focus_role == "treeitem"
                && self.is_semantic_tree_group(j, j_role)
            {
                return Continue(false);
            }
            if let Some(j_role) = j_role {
                if is_nested_set_container(j_role) {
                    return Continue(false);
                }
                let j_focus_role = roles::focus_role(j_role);
                if roles::ordered_set_item_in(j_role, container.ak_role)
                    && focus_container_role_for(j_focus_role, container.ak_role).is_some()
                {
                    if let Some(lvl) = target_level {
                        let j_lvl = self.tree.node(j).a11y.level.unwrap_or(1);
                        if j_lvl < lvl {
                            if found {
                                return Break(());
                            }
                            count = 0;
                        } else if j_lvl == lvl {
                            count += 1;
                            if j == i {
                                found = true;
                                pos = count;
                            }
                        }
                        return Continue(focus_role == "treeitem");
                    }
                    count += 1;
                    if j == i {
                        found = true;
                        pos = count;
                    }
                    return Continue(false);
                }
            }
            Continue(true)
        };
        if self.tree.topo_is_synced() {
            let rp = self.tree.is_present(scope_root);
            let mut cur = self.tree.walk_preorder_skip(scope_root);
            cur.next();
            while let Some(j) = cur.next() {
                if rp && self.tree.is_exiting(j) { cur.skip_subtree(j); continue; }
                match visit(j) {
                    std::ops::ControlFlow::Continue(true) => {}
                    std::ops::ControlFlow::Continue(false) => cur.skip_subtree(j),
                    std::ops::ControlFlow::Break(()) => break,
                }
            }
        } else {
            let end = super::helpers::core_skip_subtree_unsynced(self, scope_root, self.tree.slot_cap());
            let mut j = scope_root + 1;
            while j < end {
                if !self.tree.is_alive(j) { j += 1; continue; }
                match visit(j) {
                    std::ops::ControlFlow::Continue(true) => j += 1,
                    std::ops::ControlFlow::Continue(false) => j = super::helpers::core_skip_subtree_unsynced(self, j, end),
                    std::ops::ControlFlow::Break(()) => break,
                }
            }
        }
        (found && count > 0).then_some((pos, Some(count)))
    }

    fn web_attach_caret_selection(&self, host: usize, o: &mut Value) {
        let n = self.tree.node(host);
        if n.input.is_none() && self.is_caret_browsing_node(n) {
            o["ro"] = json!(true);
            if let Some((h, ai, a_byte, fi, f_byte)) = self.caret_browse_endpoints()
                && h == host
                && let (Some(a_spec), Some(f_spec)) = (self.tree.node(ai).text_spec(), self.tree.node(fi).text_spec())
            {
                let a_u16 = clean_slice(a_spec, 0, a_byte).encode_utf16().count();
                let f_u16 = clean_slice(f_spec, 0, f_byte).encode_utf16().count();
                o["sel"] = json!({
                    "ap": self.tree.node(ai).path.as_str(),
                    "a": a_u16,
                    "fp": self.tree.node(fi).path.as_str(),
                    "f": f_u16,
                });
            }
        }
    }
}
