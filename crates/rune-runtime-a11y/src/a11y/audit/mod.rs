//! Accessibility audit over a laid-out Rune frame (WCAG 2.2 AA structural and optional contrast
//! checks), sharing [`computed_name`] and [`visible_descendant_text`] with `a11y/dump.rs`.

use rune_a11y::{Action as Ak, Node as AkNode, NodeId as AkId, Role};

use crate::runtime::semantic::SemanticView;
use crate::runtime::{HashMap, HashSet};

use super::dump::{computed_name, visible_descendant_text};
use super::node::{in_tree_visible, role as node_role};
use super::roles;
use super::text;
use super::tree::{
    ANNOUNCER, LINE_CLASS, LINES_BOX_CLASS, ROOT, TOOLTIP, accessibility_tree, split_id, sub_link,
};

#[doc(hidden)] pub mod contrast;

pub use crate::runtime::semantic::hooks::{A11yAuditOptions, A11yAuditRule, A11yIssue, A11ySourceLocation};

/// Runs the accessibility audit over `view` with `options`.
#[doc(hidden)] pub fn audit(view: SemanticView<'_>, options: &A11yAuditOptions) -> Vec<A11yIssue> {
    audit_inner(view, options, false)
}

/// Runs the accessibility audit for `--inspect-socket`, optionally redacting `detail` on secure
/// nodes and their descendants under `PrivacyPolicy::Strict`.
#[cfg_attr(
    any(
        target_arch = "wasm32",
        not(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))
    ),
    allow(dead_code)
)]
#[doc(hidden)] pub fn audit_redacted(
    view: SemanticView<'_>,
    options: &A11yAuditOptions,
    redact_secure: bool,
) -> Vec<A11yIssue> {
    audit_inner(view, options, redact_secure)
}

struct AuditCx<'a> {
    #[doc(hidden)] pub view: SemanticView<'a>,
    options: &'a A11yAuditOptions,
    redact_secure: bool,
    secure_ids: Option<HashSet<u64>>,
    modal_active: bool,
    ak_map: HashMap<u64, &'a AkNode>,
    active_descendants: HashSet<u64>,
    controlled_composite: HashSet<u64>,
    checked_rt_targets: HashSet<usize>,
    relations: super::key_index::Relations<'a>,
    #[doc(hidden)] pub issues: Vec<A11yIssue>,
}

fn audit_inner(
    view: SemanticView<'_>,
    options: &A11yAuditOptions,
    redact_secure: bool,
) -> Vec<A11yIssue> {
    let update = accessibility_tree(view);
    let ak_map: HashMap<u64, &AkNode> = update.nodes.iter().map(|(id, n)| (id.0, n)).collect();
    let mut active_descendants = HashSet::default();
    let mut controlled_composite = HashSet::default();
    for (_, n) in &update.nodes {
        if let Some(ad) = n.active_descendant() {
            active_descendants.insert(ad.0);
        }
        if matches!(n.role(), Role::ComboBox | Role::EditableComboBox) {
            for &c in n.controls() {
                controlled_composite.insert(c.0);
            }
        }
    }
    let secure_ids = redact_secure.then(|| {
        let mut ids = HashSet::default();
        for &(id, _) in &update.nodes {
            if id == ROOT || id == TOOLTIP || id == ANNOUNCER {
                continue;
            }
            let (nid, _) = split_id(id);
            if view.index_of_id(nid).is_some_and(|i| view.node_is_secure(i)) {
                ids.insert(id.0);
            }
        }
        ids
    });
    let root = update.tree.as_ref().map_or(ROOT, |t| t.root);
    let mut cx = AuditCx {
        view,
        options,
        redact_secure,
        secure_ids,
        modal_active: view.active_modal().is_some(),
        ak_map,
        active_descendants,
        controlled_composite,
        checked_rt_targets: HashSet::default(),
        relations: super::key_index::Relations::lazy(),
        issues: Vec::new(),
    };
    cx.walk_ak(root, false, false);
    if options.is_enabled(A11yAuditRule::SmallTarget) {
        cx.audit_unkeyed_pressables();
    }
    if options.is_enabled(A11yAuditRule::LowTextContrast) {
        cx.audit_text_contrast();
    }
    cx.issues
}

impl AuditCx<'_> {
    fn rt_index(&self, id: AkId) -> Option<(usize, u64)> {
        if id == ROOT || id == TOOLTIP || id == ANNOUNCER {
            return None;
        }
        let (nid, sub) = split_id(id);
        self.view.index_of_id(nid).map(|i| (i, sub))
    }

    fn is_secure_node(&self, rt: Option<usize>, ancestor_secure: bool) -> bool {
        ancestor_secure || rt.is_some_and(|i| self.view.node_is_secure(i))
    }

    fn push_issue(
        &mut self,
        key: Option<String>,
        role: String,
        rule: A11yAuditRule,
        detail: String,
        in_secure: bool,
        rt: Option<usize>,
    ) {
        if self.options.allows_key(key.as_deref()) {
            return;
        }
        let detail = if self.redact_secure && in_secure {
            format!("{} (redacted)", rule.as_str())
        } else {
            detail
        };
        let location = rt.and_then(|i| self.view.node_key_source(i));
        self.issues.push(A11yIssue::from_parts(key, role, rule, detail, location));
    }

    fn composite_manages_items(&self, id: AkId, n: &AkNode) -> bool {
        if n.active_descendant().is_some() {
            return true;
        }
        if !is_composite_container(n.role()) {
            return false;
        }
        n.supports_action(Ak::Focus)
            || self.controlled_composite.contains(&id.0)
            || self.subtree_has_active_descendant(n)
    }

    fn subtree_has_active_descendant(&self, n: &AkNode) -> bool {
        let mut visited: HashSet<u64> = HashSet::default();
        let mut stack: Vec<&AkNode> = vec![n];
        while let Some(cur) = stack.pop() {
            for &cid in cur.children() {
                if self.active_descendants.contains(&cid.0) {
                    return true;
                }
                if let Some(&child) = self.ak_map.get(&cid.0)
                    && matches!(child.role(), Role::GenericContainer | Role::Group | Role::RowGroup)
                    && visited.insert(cid.0)
                {
                    stack.push(child);
                }
            }
        }
        false
    }

    fn walk_ak(&mut self, root: AkId, in_composite: bool, ancestor_secure: bool) {
        let mut visited: HashSet<u64> = HashSet::default();
        let mut stack = vec![(root, in_composite, ancestor_secure)];
        while let Some((id, in_composite, ancestor_secure)) = stack.pop() {
            if !visited.insert(id.0) { continue; }
            let Some(&n) = self.ak_map.get(&id.0) else { continue };
            if n.role() == Role::TextRun
                || matches!(n.class_name(), Some(LINES_BOX_CLASS | LINE_CLASS))
            {
                continue;
            }
            let rt_info = self.rt_index(id);
            let rt_own = rt_info.and_then(|(i, sub)| (sub == 0).then_some(i));
            let rt_host = rt_info.map(|(i, _)| i);
            let in_secure = self.is_secure_node(rt_host, ancestor_secure);
            let modal_inert = self.modal_active
                && rt_host.is_some_and(|i| !self.view.modal_member(i));
            let synthetic = id == ROOT || id == TOOLTIP || id == ANNOUNCER;
            let child_in_composite = in_composite || self.composite_manages_items(id, n);

            if !synthetic && !modal_inert && !n.is_hidden() {
                self.check_ak_node(id, n, rt_own, in_composite, in_secure);
                if self.options.is_enabled(A11yAuditRule::DuplicateSiblingName)
                    && is_sibling_dedup_container(n.role())
                {
                    self.check_duplicate_siblings(n, child_in_composite, in_secure);
                }
            }

            for &child in n.children().iter().rev() {
                stack.push((child, child_in_composite, in_secure));
            }
        }
    }

    fn check_ak_node(
        &mut self,
        id: AkId,
        n: &AkNode,
        rt_own: Option<usize>,
        in_composite: bool,
        in_secure: bool,
    ) {
        let role = n.role();
        let role_name = roles::name(role);
        let key = n.author_id().map(str::to_owned);
        let inline_link = sub_link(split_id(id).1).is_some();
        let is_caret_host = rt_own.is_some_and(|i| {
            let rn = self.view.node(i);
            self.view.is_caret_browsing_node(rn) || self.view.is_caret_row_stops_host(rn)
        });

        // 1. UnnamedControl
        if self.options.is_enabled(A11yAuditRule::UnnamedControl) && is_control_role(role) {
            let name = computed_name(&self.ak_map, n, None);
            if name.as_deref().is_none_or(|s| s.trim().is_empty()) {
                self.push_issue(
                    key.clone(),
                    role_name.clone(),
                    A11yAuditRule::UnnamedControl,
                    format!("{role_name} has no accessible name"),
                    in_secure,
                    rt_own,
                );
            }
        }

        // 2. FocusRoleMismatch
        if self.options.is_enabled(A11yAuditRule::FocusRoleMismatch) {
            let focusable = n.supports_action(Ak::Focus);
            if focusable && !is_allowed_focus_role(role) {
                let caret_or_link_host = is_caret_host
                    || rt_own.is_some_and(|i| {
                        role == Role::Label
                            && self.view.node(i)
                                .text_spec()
                                .is_some_and(|t| !t.cold.links.is_empty())
                    });
                if !caret_or_link_host {
                    self.push_issue(
                        key.clone(),
                        role_name.clone(),
                        A11yAuditRule::FocusRoleMismatch,
                        format!("focusable element has non-interactive role {role_name:?}"),
                        in_secure,
                        rt_own,
                    );
                }
            } else if !focusable && is_control_role(role) && !n.is_disabled() {
                let desktop_click_exempt = !self.view.web_focus()
                    && n.supports_action(Ak::Click)
                    && matches!(role, Role::Button | Role::DefaultButton | Role::Link);
                let active_desc_exempt = self.active_descendants.contains(&id.0)
                    || (in_composite && roles::composite_item(role));
                if !desktop_click_exempt && !active_desc_exempt {
                    self.push_issue(
                        key.clone(),
                        role_name.clone(),
                        A11yAuditRule::FocusRoleMismatch,
                        format!("interactive {role_name} is not focusable"),
                        in_secure,
                        rt_own,
                    );
                }
            }
        }

        // 3. SmallTarget (AccessKit interactive nodes)
        if self.options.is_enabled(A11yAuditRule::SmallTarget) {
            if let Some(i) = rt_own {
                self.checked_rt_targets.insert(i);
            }
            let interactive = n.supports_action(Ak::Focus) || n.supports_action(Ak::Click);
            let inline_link_host = role == Role::Label
                && !n.supports_action(Ak::Click)
                && rt_own.is_some_and(|i| {
                    self.view.node(i)
                        .text_spec()
                        .is_some_and(|t| !t.cold.links.is_empty())
                });
            if interactive
                && !n.is_disabled()
                && !inline_link
                && !inline_link_host
                && !is_caret_host
                && let Some(b) = n.bounds()
            {
                let w = b.width() as f32;
                let h = b.height() as f32;
                let min = self.options.min_target_size;
                if w > 0.0 && h > 0.0 && (w < min || h < min) {
                    let (w, h) = match rt_own {
                        Some(i) => expand_hit_target_size(self.view, i, w, h, self.modal_active),
                        None => (w, h),
                    };
                    if w < min || h < min {
                        self.push_issue(
                            key.clone(),
                            role_name.clone(),
                            A11yAuditRule::SmallTarget,
                            format!(
                                "hit target {w:.1}x{h:.1} pt is smaller than {min:.0}x{min:.0} pt"
                            ),
                            in_secure,
                            rt_own,
                        );
                    }
                }
            }
        }

        // 4. UnnamedImage
        if self.options.is_enabled(A11yAuditRule::UnnamedImage) && role == Role::Image {
            let name = computed_name(&self.ak_map, n, None);
            if name.as_deref().is_none_or(|s| s.trim().is_empty()) {
                self.push_issue(
                    key.clone(),
                    role_name.clone(),
                    A11yAuditRule::UnnamedImage,
                    "image has no accessible name".into(),
                    in_secure,
                    rt_own,
                );
            }
        }

        // 4b. DanglingControls (opt-in) — checks El::controls across disclosures, comboboxes, tabs, etc.
        if self.options.is_enabled(A11yAuditRule::DanglingControls)
            && !inline_link
            && let Some(i) = rt_own
            && let Some(target_key) = self.view.node(i)
                .a11y
                .more
                .as_deref()
                .and_then(|m| m.controls.as_deref())
                .filter(|s| !s.trim().is_empty())
            && self.relations.related_target(self.view, i, target_key).is_none()
        {
            let state = match n.is_expanded() {
                Some(false) => " (collapsed)",
                Some(true) => " (expanded)",
                None => "",
            };
            self.push_issue(
                key.clone(),
                role_name.clone(),
                A11yAuditRule::DanglingControls,
                format!("controls target {target_key:?} is not mounted{state}"),
                in_secure,
                rt_own,
            );
        }

        // 5. LabelInNameMismatch (WCAG 2.5.3) — interactive controls only, never containers.
        if self.options.is_enabled(A11yAuditRule::LabelInNameMismatch)
            && is_control_role(role)
            && !inline_link
            && let Some(i) = rt_own
            && let Some(explicit_label) = self.view.node(i)
                .label
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            let value_bearing = is_value_bearing_role(role);
            let visible = if value_bearing {
                self.labelled_by_visible_text(i)
            } else {
                visible_descendant_text(&self.ak_map, n, self.secure_ids.as_ref())
                    .or_else(|| visible_runtime_text(self.view, i))
            };
            if let Some(vis) = visible.as_deref().map(str::trim)
                && !vis.is_empty()
            {
                let mut needed = count_alnum_words(vis);
                if !value_bearing
                    && let Some(val) = n.value().map(str::trim).filter(|s| !s.is_empty())
                {
                    subtract_alnum_words(&mut needed, val);
                }
                if needed.values().any(|&c| c > 0) {
                    let avail = count_alnum_words(explicit_label);
                    if needed
                        .iter()
                        .any(|(w, &need)| avail.get(w).copied().unwrap_or(0) < need)
                    {
                        self.push_issue(
                            key,
                            role_name,
                            A11yAuditRule::LabelInNameMismatch,
                            format!(
                                "label {explicit_label:?} does not contain visible text {vis:?}"
                            ),
                            in_secure,
                            rt_own,
                        );
                    }
                }
            }
        }
    }

    fn labelled_by_visible_text(&self, i: usize) -> Option<String> {
        let raw = self.view.node(i)
            .a11y
            .more
            .as_deref()
            .and_then(|m| m.labelled_by.as_deref())?;
        if raw.trim().is_empty() {
            return None;
        }
        let j = self.relations.keyed(self.view, i, raw)?;
        if !in_tree_visible(self.view, j)
            || self.view.node_is_secure(j)
            || (self.modal_active && !self.view.modal_member(j))
        {
            return None;
        }
        visible_runtime_text(self.view, j)
    }

    fn check_duplicate_siblings(&mut self, container: &AkNode, in_composite: bool, ancestor_secure: bool) {
        let mut seen: HashSet<String> = HashSet::default();
        let is_toolbar = container.role() == Role::Toolbar;
        for &cid in container.children() {
            let Some(&child) = self.ak_map.get(&cid.0) else { continue };
            if child.is_hidden() || child.is_disabled() {
                continue;
            }
            let rt_host = self.rt_index(cid).map(|(i, _)| i);
            if self.modal_active && rt_host.is_some_and(|i| !self.view.modal_member(i)) {
                continue;
            }
            let eligible = child.supports_action(Ak::Focus)
                || (in_composite && roles::composite_item(child.role()))
                || (is_toolbar
                    && child.supports_action(Ak::Click)
                    && is_control_role(child.role()));
            if !eligible {
                continue;
            }
            let Some(raw_name) = computed_name(&self.ak_map, child, self.secure_ids.as_ref()) else { continue };
            let norm = normalize_words(&raw_name);
            if norm.is_empty() {
                continue;
            }
            if !seen.insert(norm) {
                let in_secure = self.is_secure_node(rt_host, ancestor_secure);
                self.push_issue(
                    child.author_id().map(str::to_owned),
                    roles::name(child.role()),
                    A11yAuditRule::DuplicateSiblingName,
                    format!(
                        "duplicate sibling name {:?} inside {}",
                        raw_name.trim(),
                        roles::name(container.role())
                    ),
                    in_secure,
                    rt_host,
                );
            }
        }
    }

    fn audit_unkeyed_pressables(&mut self) {
        let view = self.view;
        let min = self.options.min_target_size;
        crate::a11y::for_each_preorder_all(view, |i| {
            let n = view.node(i);
            if self.checked_rt_targets.contains(&i) {
                return;
            }
            if n.handlers.get().is_none_or(|h| h.on_press.is_none()) {
                return;
            }
            if n.inert()
                || view.node_disabled(i)
                || view.node_press_disabled(i)
                || !in_tree_visible(view, i)
                || (self.modal_active && !view.modal_member(i))
            {
                return;
            }
            let Some(r) = view.drawn_get(i) else { return };
            let (rw, rh) = (r[2], r[3]);
            let slop = n.handlers.get().and_then(|hs| hs.rare_get()).map_or([0.0; 4], |hr| hr.hit_slop);
            let (w, h) = (rw + slop[1] + slop[3], rh + slop[0] + slop[2]);
            if rw.is_finite() && rh.is_finite() && rw > 0.0 && rh > 0.0 && (w < min || h < min) {
                let role_name = node_role(view, i)
                    .map_or_else(|| n.role().to_owned(), roles::name);
                self.push_issue(
                    n.key.as_deref().map(str::to_owned),
                    role_name,
                    A11yAuditRule::SmallTarget,
                    format!("hit target {w:.1}x{h:.1} pt is smaller than {min:.0}x{min:.0} pt"),
                    view.node_is_secure(i),
                    Some(i),
                );
            }
        });
    }

}

fn visible_runtime_text(view: SemanticView<'_>, i: usize) -> Option<String> {
    let n = view.node(i);
    if n.input.is_none()
        && let Some(spec) = n.text_spec()
        && !spec.redacted
    {
        let s = text::spoken_text(spec);
        let t = s.trim();
        if !t.is_empty() {
            return Some(t.to_owned());
        }
    }
    let mut out = String::new();
    let mut visit = |j: usize| -> bool {
        let child = view.node(j);
        if child.hidden()
            || child.a11y.hidden
            || child.role() == "list-marker"
            || child.vis.opacity <= 0.01
            || child.is_secure()
        {
            return false;
        }
        if child.input.is_none()
            && let Some(spec) = child.text_spec()
            && !spec.redacted
        {
            let s = text::spoken_text(spec);
            let t = s.trim();
            if !t.is_empty() {
                if !out.is_empty() {
                    out.push(' ');
                }
                out.push_str(t);
            }
        }
        true
    };
    if view.topo_is_synced() {
        let rp = view.is_present(i);
        let mut cur = view.walk_preorder_skip(i);
        cur.next();
        while let Some(j) = cur.next() {
            if (rp && view.is_slot_exiting(j)) || !visit(j) {
                cur.skip_subtree(j);
            }
        }
    } else {
        let slot_cap = view.slot_cap();
        let mut j = i + 1;
        let mut inside = vec![i];
        let mut skip: Option<usize> = None;
        while j < slot_cap {
            let Some(nj) = view.get_node(j) else { j += 1; continue; };
            let Some(p) = nj.parent() else { break };
            while inside.last().is_some_and(|&a| a != p) { inside.pop(); }
            if inside.is_empty() { break; }
            inside.push(j);
            if skip.is_some_and(|s| inside.contains(&s)) { j += 1; continue; }
            skip = if visit(j) { None } else { Some(j) };
            j += 1;
        }
    }
    (!out.is_empty()).then_some(out)
}

fn normalize_words(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for word in s.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        for c in word.chars() {
            for lc in c.to_lowercase() {
                out.push(lc);
            }
        }
    }
    out
}

fn count_alnum_words(s: &str) -> HashMap<String, usize> {
    let mut counts = HashMap::default();
    for word in s.split(|c: char| !c.is_alphanumeric()) {
        if !word.is_empty() {
            let lower: String = word.chars().flat_map(char::to_lowercase).collect();
            *counts.entry(lower).or_insert(0) += 1;
        }
    }
    counts
}

fn subtract_alnum_words(counts: &mut HashMap<String, usize>, s: &str) {
    for word in s.split(|c: char| !c.is_alphanumeric()) {
        if !word.is_empty() {
            let lower: String = word.chars().flat_map(char::to_lowercase).collect();
            if let Some(c) = counts.get_mut(&lower) {
                *c = c.saturating_sub(1);
            }
        }
    }
}

fn expand_hit_target_size(
    view: SemanticView<'_>,
    i: usize,
    w: f32,
    h: f32,
    modal_active: bool,
) -> (f32, f32) {
    let rn = view.node(i);
    let visible_anc = |anc: usize| {
        in_tree_visible(view, anc) && (!modal_active || view.modal_member(anc))
    };
    let own_slop = rn.handlers.get().and_then(|hs| hs.rare_get()).map_or([0.0; 4], |hr| hr.hit_slop);
    let (mut best_w, mut best_h) = (w + own_slop[1] + own_slop[3], h + own_slop[0] + own_slop[2]);
    let mut consider = |r: [f32; 4]| {
        let (aw, ah) = (r[2], r[3]);
        if !aw.is_finite() || !ah.is_finite() || aw <= 0.0 || ah <= 0.0 {
            return;
        }
        let best_min = best_w.min(best_h);
        let cand_min = aw.min(ah);
        if cand_min > best_min || (cand_min == best_min && aw * ah > best_w * best_h) {
            best_w = aw;
            best_h = ah;
        }
    };
    // Both `AkNode::bounds()` and `SemanticView::drawn_get` (`[x, y, w, h]`) are in logical points.
    if rn.input.is_some() {
        let mut p = rn.parent();
        while let Some(anc) = p {
            if visible_anc(anc)
                && view.textbox_input(anc) == Some(i)
                && let Some(r) = view.drawn_get(anc)
            {
                consider(r);
            }
            p = view.node(anc).parent();
        }
    }
    let has_own_press = rn.handlers.get().is_some_and(|handlers| handlers.on_press.is_some());
    if !has_own_press {
        let mut p = rn.parent();
        while let Some(anc) = p {
            if view.node(anc).a11y.is_hit_box() && visible_anc(anc) {
                if let Some(r) = view.drawn_get(anc) {
                    consider(r);
                }
                break;
            }
            p = view.node(anc).parent();
        }
    }
    (best_w, best_h)
}

fn is_value_bearing_role(role: Role) -> bool {
    matches!(
        role,
        Role::ComboBox
            | Role::EditableComboBox
            | Role::TextInput
            | Role::MultilineTextInput
            | Role::SearchInput
            | Role::PasswordInput
            | Role::SpinButton
            | Role::Slider
    )
}

fn is_control_role(role: Role) -> bool {
    matches!(
        role,
        Role::Button
            | Role::DefaultButton
            | Role::Link
            | Role::CheckBox
            | Role::Switch
            | Role::RadioButton
            | Role::TextInput
            | Role::MultilineTextInput
            | Role::SearchInput
            | Role::PasswordInput
            | Role::Tab
            | Role::MenuItem
            | Role::MenuItemCheckBox
            | Role::MenuItemRadio
            | Role::ListBoxOption
            | Role::MenuListOption
            | Role::TreeItem
            | Role::Slider
            | Role::SpinButton
            | Role::ComboBox
            | Role::EditableComboBox
    )
}

fn is_composite_container(role: Role) -> bool {
    matches!(
        role,
        Role::ListBox
            | Role::Menu
            | Role::MenuBar
            | Role::TabList
            | Role::Tree
            | Role::TreeGrid
            | Role::Grid
            | Role::RadioGroup
            | Role::ComboBox
            | Role::EditableComboBox
    )
}

fn is_allowed_focus_role(role: Role) -> bool {
    is_control_role(role)
        || is_composite_container(role)
        || matches!(
            role,
            Role::Window
                | Role::Application
                | Role::Document
                | Role::RootWebArea
                | Role::ScrollView
                | Role::Dialog
                | Role::AlertDialog
                | Role::Toolbar
                | Role::Splitter
                | Role::ScrollBar
                | Role::Terminal
                | Role::Table
                | Role::Row
                | Role::Cell
                | Role::GridCell
                | Role::ColumnHeader
                | Role::RowHeader
                | Role::ListItem
        )
}

fn is_sibling_dedup_container(role: Role) -> bool {
    matches!(
        role,
        Role::List
            | Role::ListBox
            | Role::Menu
            | Role::MenuBar
            | Role::TabList
            | Role::Toolbar
            | Role::Tree
            | Role::RadioGroup
    )
}
