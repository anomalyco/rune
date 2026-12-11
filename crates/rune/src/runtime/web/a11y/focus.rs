//! Web accessibility focus proxy projection (focused control, active descendant, inline links,
//! and caret browsing selection).
#![cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]

use std::hash::{Hash, Hasher};

use serde_json::{Value, json};

use super::text::{clean_slice_for, link_description};
use super::{A11yMirror, CheckedAttr, RuntimeCore, checked_attr, checked_str, clean_slice, finite_range};
use crate::a11y::roles;

impl RuntimeCore {
    /// An app's focus, for the canvas's focus proxy (`focusA11y` in `bridge.js`): the page keeps
    /// the browser's focus on the canvas (keys go there) or its text field, so without this a
    /// reader heard nothing as Tab, arrows or a request moved Rune's focus. The focused
    /// element's ARIA role, name, description and states; empty when nothing has focus. `None`
    /// when unchanged since the last call.
    fn web_caret_selection_digest(&self) -> u64 {
        let Some((h, ai, a, fi, f)) = self.caret_browse_endpoints() else { return 0 };
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        (
            self.tree.nodes[h].id.0,
            self.a11y_caret_active_descendant(h).map(|r| self.tree.nodes[r].id.0),
            self.tree.nodes[ai].path.as_str(),
            a,
            self.tree.nodes[fi].path.as_str(),
            f,
        )
            .hash(&mut hasher);
        hasher.finish().max(1)
    }

    pub(crate) fn web_a11y_focus<'a>(&self, mirror: &'a mut A11yMirror) -> Option<&'a str> {
        let at = (
            self.commit.commits,
            self.frame.live_text_gen,
            self.kbd.focus.path().unwrap_or_default().to_owned(),
            self.link_focus(),
            self.web_caret_selection_digest(),
        );
        if mirror.focus_at == at { return None; }
        mirror.focus_at = at;
        // A field naming a highlighted row (`El::active_descendant`, the palette's): the row is
        // what a reader is told about, as the native trees hand it focus.
        let next = self.focused_index().map(|i| {
            // Secure inputs stay on the password focus proxy and never announce suggestion rows.
            let in_secure = std::iter::successors(Some(i), |&j| self.tree.nodes[j].parent())
                .any(|j| self.tree.nodes[j].is_secure());
            let active = (!in_secure).then(|| self.a11y_active_descendant(i)).flatten();
            match active {
                Some(row) => {
                    let mut item = self.web_focus_item(row);
                    if let Some(o) = item.as_object_mut() {
                        o.insert("f".into(), json!(self.mirror_name_with_help(i, None).0.unwrap_or_default()));
                        if let Some(ac) = self.mirror_aria(i).auto_complete {
                            o.insert("fac".into(), json!(ac.as_aria()));
                        }
                        let host = &self.tree.nodes[i];
                        if host.input.is_some()
                            && host.role() != "combobox"
                            && let Some(ti) = host.a11y.more.as_deref().and_then(|m| m.test_id.as_deref()).filter(|s| !s.is_empty())
                        {
                            o.insert("fti".into(), json!(ti));
                        }
                        self.web_attach_caret_selection(i, o);
                    }
                    item.to_string()
                }
                None => self.web_focus_item(i).to_string(),
            }
        }).unwrap_or_default();
        if mirror.focus_json == next { return None; }
        mirror.focus_json = next;
        Some(&mirror.focus_json)
    }

    fn web_focus_item(&self, i: usize) -> Value {
        let n = &self.tree.nodes[i];
        if self.focused_index() == Some(i) && !n.is_secure()
            && let Some(k) = self.link_focus()
            && let Some(spec) = n.text_spec().filter(|t| !t.redacted)
            && let Some(link) = spec.cold.links.get(k)
        {
            let role = roles::map(link.role, &roles::RoleCtx {
                pressable: true, focusable: true, input: false, multiline: false, secure: false, scrolls: false, modal: false,
                default_button: false, labelled: true, keyed: true, has_text: true, image: false,
            }).map_or("link", roles::focus_role);
            let name = link.label.as_deref().filter(|s| !s.trim().is_empty()).map(str::to_owned)
                .unwrap_or_else(|| clean_slice_for(spec, n.input.as_deref(), link.start as usize, link.end as usize));
            let mut o = serde_json::Map::new();
            o.insert("o".into(), json!(role));
            o.insert("t".into(), json!(name));
            if let Some(d) = link_description(link.help.as_deref(), &name) {
                o.insert("d".into(), json!(d));
            }
            if self.node_disabled(i) || n.inert() { o.insert("dis".into(), json!(true)); }
            return Value::Object(o);
        }
        let role = self.a11y_role(i);
        let focus_role = role.map_or("group", roles::focus_role);
        let mut o = serde_json::Map::new();
        o.insert("o".into(), json!(focus_role));
        let desc = self.descendant_label(i, self.subtree_end(i));
        let (named, help_as_name) = self.mirror_name_with_help(i, (!desc.is_empty()).then_some(desc));
        let name = named
            .or_else(|| n.input.as_deref().map(|inp| inp.placeholder.clone()).filter(|s| !s.is_empty()))
            .unwrap_or_default();
        o.insert("t".into(), json!(name));
        let description = self.mirror_description(i, (!name.is_empty()).then_some(name.as_str()), help_as_name);
        if !description.is_empty() { o.insert("d".into(), json!(description)); }
        let mut selected = role.is_some_and(roles::selectable_item).then_some(n.focus.selected);
        let checked = n.a11y.checked.or_else(|| (role == Some(accesskit::Role::RadioButton)).then_some(if n.focus.selected { crate::el::Checked::True } else { crate::el::Checked::False }));
        if let Some(c) = checked {
            match checked_attr(Some(focus_role)) {
                Some(CheckedAttr::Pressed) => { o.insert("pr".into(), json!(checked_str(c))); }
                Some(CheckedAttr::Checked) => { o.insert("c".into(), json!(checked_str(c))); }
                Some(CheckedAttr::Selected) => { selected = Some(c == crate::el::Checked::True); }
                None => {}
            }
        }
        let in_secure = std::iter::successors(Some(i), |&j| self.tree.nodes[j].parent())
            .any(|j| self.tree.nodes[j].is_secure());
        if let Some(s) = selected { o.insert("s".into(), json!(s)); }
        if !in_secure && let Some(open) = n.a11y.expanded { o.insert("x".into(), json!(open)); }
        if let Some((pos, size)) = self.mirror_set_pos(i) {
            o.insert("n".into(), match size {
                Some(n) => json!([pos, n]),
                None => json!([pos, -1]),
            });
        }
        if let Some(level) = n.a11y.level { o.insert("l".into(), json!(level)); }
        if n.a11y.disabled || n.inert() { o.insert("dis".into(), json!(true)); }
        if n.a11y.more.as_deref().is_some_and(|m| m.busy) { o.insert("b".into(), json!(true)); }
        if !in_secure && let Some(rg) = finite_range(n) { o.insert("rg".into(), json!(rg)); }
        if let Some(value) = self.mirror_value(i) { o.insert("v".into(), json!(value)); }
        let aria = self.mirror_aria(i);
        if aria.multiselectable() { o.insert("ms".into(), json!(true)); }
        if aria.required() { o.insert("rq".into(), json!(true)); }
        if aria.multiline() { o.insert("ml".into(), json!(true)); }
        if aria.read_only() { o.insert("ro".into(), json!(true)); }
        if aria.invalid() { o.insert("inv".into(), json!(true)); }
        if let Some(so) = aria.sorted_aria() { o.insert("so".into(), json!(so)); }
        if let Some(rd) = aria.role_description.as_deref() { o.insert("rd".into(), json!(rd)); }
        if let Some(ph) = aria.placeholder.as_deref() { o.insert("ph".into(), json!(ph)); }
        if let Some(ks) = aria.shortcut.as_deref() { o.insert("ks".into(), json!(ks)); }
        if n.input.is_some() && in_secure { o.insert("sec".into(), json!(true)); }
        if n.input.is_some() && n.role() != "combobox" && focus_role == "textbox"
            && let Some(ti) = n.a11y.more.as_deref().and_then(|m| m.test_id.as_deref()).filter(|s| !s.is_empty())
        {
            o.insert("ti".into(), json!(ti));
        }
        if let Some(hp) = aria.has_popup { o.insert("hp".into(), json!(hp.as_aria())); }
        if let Some(or) = aria.orientation { o.insert("or".into(), json!(or.as_aria())); }
        if let Some(ac) = aria.auto_complete { o.insert("ac".into(), json!(ac.as_aria())); }
        if let Some(cu) = aria.current { o.insert("cu".into(), json!(cu.as_aria())); }
        if let Some(ct) = aria.controls.as_deref() { o.insert("ct".into(), json!(ct)); }
        if let Some(ow) = aria.owns.as_deref() { o.insert("ow".into(), json!(ow)); }
        if let Some(rc) = aria.row_count { o.insert("rc".into(), json!(rc)); }
        if let Some(cc) = aria.column_count { o.insert("cc".into(), json!(cc)); }
        if let Some(ri) = aria.row_index { o.insert("ri".into(), json!(ri)); }
        if let Some(ci) = aria.column_index { o.insert("ci".into(), json!(ci)); }
        if let Some(rs) = aria.row_span { o.insert("rs".into(), json!(rs.get())); }
        if let Some(cs) = aria.column_span { o.insert("cs".into(), json!(cs.get())); }
        self.web_attach_caret_selection(i, &mut o);
        Value::Object(o)
    }

    fn web_attach_caret_selection(&self, host: usize, o: &mut serde_json::Map<String, Value>) {
        let n = &self.tree.nodes[host];
        if n.input.is_none() && self.is_caret_browsing_node(n) {
            o.insert("ro".into(), json!(true));
            if let Some((h, ai, a_byte, fi, f_byte)) = self.caret_browse_endpoints()
                && h == host
                && let (Some(a_spec), Some(f_spec)) = (self.tree.nodes[ai].text_spec(), self.tree.nodes[fi].text_spec())
            {
                let a_u16 = clean_slice(a_spec, 0, a_byte).encode_utf16().count();
                let f_u16 = clean_slice(f_spec, 0, f_byte).encode_utf16().count();
                o.insert("sel".into(), json!({
                    "ap": self.tree.nodes[ai].path.as_str(),
                    "a": a_u16,
                    "fp": self.tree.nodes[fi].path.as_str(),
                    "f": f_u16,
                }));
            }
        }
    }
}
