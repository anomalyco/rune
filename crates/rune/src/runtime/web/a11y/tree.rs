//! Scene walk and semantic DOM item construction for the web accessibility mirror.
#![cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]

use super::text::{Inline, inset_rect, join_inline, merge_flow, positioned_runs, text_runs};
use super::{
    A11yFont, A11yItem, CheckedAttr, MirrorAria, align_name, anchor_id, checked_attr, checked_str,
    clean_slice, effective_live, family_name, finite_range, flow_name, patch, round1, takes_pointer,
    text_transform_name,
};
use crate::a11y::roles;
use crate::el::Align;
use crate::runtime::{RuntimeCore, text_height, text_y};

impl RuntimeCore {
    pub(crate) fn subtree_end(&self, root: usize) -> usize {
        let mut j = root + 1;
        while j < self.tree.nodes.len() {
            if std::iter::successors(self.tree.nodes[j].parent(), |&p| self.tree.nodes[p].parent()).any(|p| p == root) {
                j += 1;
            } else {
                break;
            }
        }
        j
    }

    /// Every live node's contiguous subtree end, in one pass. Exiting nodes sit after the live
    /// tree with `parent` pointing back into it, so they must not stretch a live ancestor's span
    /// past its later live siblings.
    fn subtree_ends(&self) -> Vec<usize> {
        let mut ends: Vec<usize> = (1..=self.tree.nodes.len()).collect();
        let mut open: Vec<usize> = Vec::new();
        for (i, n) in self.tree.nodes.iter().enumerate() {
            if self.is_exiting(n.id) || !self.scene.contains(n.id) {
                for done in open.drain(..) { ends[done] = i; }
                continue;
            }
            while open.last().is_some_and(|&a| Some(a) != n.parent()) {
                let done = open.pop().unwrap();
                ends[done] = i;
            }
            // A descendant of an exiting or unmounted node has no live parent on `open`; leave it
            // unopened so it cannot pull later nodes into a span.
            if n.parent().is_none() || open.last() == n.parent().as_ref() {
                open.push(i);
            }
        }
        for done in open { ends[done] = self.tree.nodes.len(); }
        ends
    }

    /// In a page, which nodes' text the browser selects without `El::selectable`, as a web page's
    /// text selects: all of it but text inside something that takes the pointer (mirrored text
    /// takes the pointer from the canvas, so it would swallow that control's press) or inside
    /// `El::unselectable` or an `El::selection_enabled(false)` subtree (where only
    /// `El::selectable` text a descendant's `true` reopens selects). Empty outside a page. A
    /// parent always comes before its children.
    pub(crate) fn page_text_selects(&self) -> Vec<bool> {
        if self.host.page.is_none() { return Vec::new(); }
        let mut out = vec![false; self.tree.nodes.len()];
        for (i, n) in self.tree.nodes.iter().enumerate() {
            let inherited = n.parent().is_none_or(|p| out[p]);
            out[i] = inherited && !n.a11y.unselectable && !n.selection_off && !takes_pointer(n);
        }
        out
    }

    pub(crate) fn descendant_label(&self, root: usize, end: usize) -> String {
        self.descendant_label_with_mask(root, end, None)
    }

    fn descendant_label_with_mask(&self, root: usize, end: usize, mask: Option<&crate::a11y::node::A11yModalMask>) -> String {
        let mut parts = Vec::new();
        let mut j = root;
        while j < end {
            let n = &self.tree.nodes[j];
            if n.is_secure() {
                j = self.subtree_end(j).min(end);
                continue;
            }
            let modal_ok = match mask {
                Some(m) => !n.inert && m.visible(j),
                None => self.allowed(j),
            };
            if !modal_ok || n.hidden || self.subtree_exiting(j) || n.vis.opacity <= 0.01
                || (j > root && (n.a11y.hidden || n.handlers.on_press.is_some() || n.role() == "button" || roles::web_control_role(n.role()).is_some()))
            {
                j = if j > root { self.subtree_end(j).min(end) } else { j + 1 };
                continue;
            }
            if let Some(lbl) = n.label.as_deref().filter(|s| !s.trim().is_empty()) {
                parts.push(lbl.trim().to_owned());
                j += 1;
                continue;
            }
            if let Some(spec) = n.text_spec().filter(|t| !t.redacted && n.input.is_none()) {
                let s = clean_slice(spec, 0, spec.content_str().len());
                if !s.trim().is_empty() { parts.push(s.trim().to_owned()); }
            }
            j += 1;
        }
        parts.join(" ")
    }

    /// Node `i`'s drawn box in the mirror's coordinates (CSS pixels): the band's, plus where the
    /// band starts in the document, and `dx` points right for content inside a horizontal scroller
    /// the browser scrolls itself, scaled by UI zoom (`Cx::zoom`). Both are added and scaled in
    /// `f64` and rounded once, so a fractional device-pixel scroll offset can't round the same
    /// document position two ways between frames.
    fn mirror_rect(&self, i: usize, shift: [f64; 2]) -> [f32; 4] {
        let b = self.drawn_box(i);
        let z = f64::from(self.zoom());
        let (dx, dy) = (shift[0], shift[1] + f64::from(self.page_offset()));
        let (left, right) = ((f64::from(b[0]) + dx) * z, (f64::from(b[2]) + dx) * z);
        let (top, bottom) = ((f64::from(b[1]) + dy) * z, (f64::from(b[3]) + dy) * z);
        [round1(left as f32), round1(top as f32), round1((right - left).max(0.0) as f32), round1((bottom - top).max(0.0) as f32)]
    }

    /// Resolved flow of the scene root (`Flow::Ltr` when empty).
    pub(crate) fn web_a11y_root_flow(&self) -> crate::el::Flow {
        self.tree.nodes.first().map_or(crate::el::Flow::Ltr, |n| n.flow)
    }

    /// HTML `dir` attribute value for `[data-rune-a11y]` (`"ltr"` or `"rtl"`).
    pub(crate) fn web_a11y_root_dir(&self) -> &'static str {
        flow_name(self.web_a11y_root_flow())
    }

    /// Active BCP 47 language for `[data-rune-a11y]`'s `lang` attribute, when set.
    pub(crate) fn web_a11y_root_lang(&self) -> Option<parley::fontique::Language> {
        self.text.current_language()
    }

    pub(crate) fn web_a11y_items(&self) -> Vec<A11yItem> {
        let zoom = self.zoom();
        let root_flow = self.web_a11y_root_flow();
        let mut out: Vec<A11yItem> = Vec::new();
        let mut item_flows: Vec<crate::el::Flow> = Vec::new();
        let mut last_flow_parent: Option<usize> = None;
        let mut inline: Option<Inline> = None;
        let ends = self.subtree_ends();
        let selects = self.page_text_selects();
        let modal_mask = self.a11y_modal_mask();
        // Open containers: (end of their node subtree, their item index).
        let mut open: Vec<(usize, usize)> = Vec::new();
        // Open scrollers and their drawn scroll shift [sx, sy] in view points: added back so
        // content mirrors in scroll-content coordinates while the container carries the offset.
        let mut scrollers: Vec<(usize, [f64; 2])> = Vec::new();
        // End of an emitted control whose subtree is walked for nested interactive descendants, so
        // its own non-interactive content isn't duplicated beside the control.
        let mut control_end: usize = 0;
        let mut i = 0;
        while i < self.tree.nodes.len() {
            while open.last().is_some_and(|&(end, _)| i >= end) { open.pop(); }
            while scrollers.last().is_some_and(|&(end, _)| i >= end) { scrollers.pop(); }
            let parent = open.last().map(|&(_, item)| item);
            let n = &self.tree.nodes[i];
            let end = ends[i];
            if let Some(mask) = &modal_mask
                && !mask.included[i]
                && !mask.outer_modal[i]
            {
                // Non-modal ancestors holding an open modal or kept popup trigger are entered
                // silently; everything else outside the modal is omitted.
                if !n.inert && !n.hidden && !self.subtree_exiting(i) && n.vis.opacity > 0.01 && !n.a11y.hidden && mask.ancestor[i] {
                    i += 1;
                } else {
                    i = end;
                }
                last_flow_parent = None;
                continue;
            }
            if n.inert || n.hidden || self.subtree_exiting(i) || n.vis.opacity <= 0.01 || n.a11y.hidden
                || n.role() == "list-marker"
                || crate::runtime::commit::inline::is_elided_inline_child(&self.tree.nodes, i)
            {
                i = end;
                last_flow_parent = None;
                continue;
            }
            // Non-input secure text and secure containers stay completely out of the DOM mirror.
            // Secure inputs (password fields) are handled below with an always-empty value.
            if n.is_secure() && n.input.is_none() {
                i = end;
                last_flow_parent = None;
                continue;
            }
            let busy = n.a11y.more.as_deref().is_some_and(|m| m.busy);
            let test_id = n.a11y.more.as_deref().and_then(|m| m.test_id.as_deref()).filter(|s| !s.is_empty()).map(str::to_owned);
            // A page hands every horizontal viewport to the DOM: iOS scrolls it natively, at the
            // compositor's rate, with axis locking, momentum and text selection.
            let parent_flow = parent.map_or(root_flow, |p| item_flows[p]);
            let node_flow = n.flow;
            let item_dir = (node_flow != parent_flow).then(|| flow_name(node_flow));
            if self.host.page.is_some() && n.scroll_axes == crate::el::ScrollAxes::X {
                let rect = self.mirror_rect(i, [0.0, 0.0]);
                let shift = self.scroll.scrolls.get(&n.id).map_or(0.0, |st| st.x.shift());
                let mut item = A11yItem::new("scroll_x", &n.path, rect);
                item.tag = Some("div");
                item.busy = busy;
                item.test_id = test_id;
                item.parent = parent;
                item.dir = item_dir;
                out.push(item);
                item_flows.push(node_flow);
                open.push((end, out.len() - 1));
                scrollers.push((end, [shift, 0.0]));
                last_flow_parent = None;
                i += 1;
                continue;
            }
            let shift = scrollers.iter().fold([0.0f64; 2], |acc, &(_, off)| [acc[0] + off[0], acc[1] + off[1]]);
            let rect = self.mirror_rect(i, shift);
            let last_item_flow = item_flows.last().copied();
            let mut push = |out: &mut Vec<A11yItem>, mut item: A11yItem| {
                item.parent = parent;
                item.dir = item_dir;
                out.push(item);
                item_flows.push(node_flow);
            };


            let in_control = i < control_end;
            if let Some(inp) = n.input.as_deref() {
                let secure = n.is_secure();
                let automation = self.host.web_automation;
                // Mirror editable comboboxes (`text_input(...).role("combobox")`) alongside
                // non-editable comboboxes so `aria-autocomplete`, `aria-expanded`, `aria-haspopup`,
                // and `aria-controls` stay readable both closed and while a popup is open.
                if !in_control && !secure && n.role() == "combobox" && rect[2] > 0.0 && rect[3] > 0.0 {
                    let (named, help_as_name) = self.mirror_name_with_help(i, None);
                    let label = named.unwrap_or_else(|| inp.placeholder.clone());
                    let value = self.mirror_value(i).map(str::to_owned).unwrap_or_else(|| inp.edit.display_plain());
                    if automation || !label.is_empty() || !value.is_empty() || test_id.is_some() {
                        let mut item = A11yItem::new(if automation { "textbox" } else { "button" }, &n.path, rect);
                        if automation { item.tag = Some("input"); }
                        item.role = Some("combobox");
                        item.level = n.a11y.level;
                        item.expanded = n.a11y.expanded;
                        item.description = self.mirror_description(i, (!label.is_empty()).then_some(label.as_str()), help_as_name);
                        item.text = label;
                        item.disabled = self.node_disabled(i);
                        item.busy = busy;
                        item.value = value;
                        item.aria = self.mirror_aria(i);
                        item.test_id = test_id;
                        push(&mut out, item);
                    }
                } else if !in_control && (automation || self.focused_index() != Some(i)) && rect[2] > 0.0 && rect[3] > 0.0 {
                    // Mirror unfocused text_input, text_area, and password fields so touch
                    // exploration, screen-reader form navigation, and getByRole('textbox') find
                    // them before focus. In default mode omit while focused so the bridge's
                    // active <textarea> or <input type="password"> is the sole textbox in the
                    // tree; in opt-in automation mode keep the mirror <input>/<textarea> mounted
                    // while focused so fill()/inputValue()/toHaveValue() stay stable. Secure
                    // fields never place their value into the DOM mirror.
                    let (named, help_as_name) = self.mirror_name_with_help(i, None);
                    let label = named.unwrap_or_else(|| inp.placeholder.clone());
                    let value = if secure {
                        String::new()
                    } else {
                        self.mirror_value(i).map(str::to_owned).unwrap_or_else(|| inp.edit.display_plain())
                    };
                    let aria = self.mirror_aria(i);
                    let mut item = A11yItem::new("textbox", &n.path, rect);
                    if automation {
                        item.tag = Some(if aria.multiline { "textarea" } else { "input" });
                        item.secure = secure;
                    }
                    item.role = Some(if !secure && n.role() == "searchbox" { "searchbox" } else { "textbox" });
                    item.description = self.mirror_description(i, (!label.is_empty()).then_some(label.as_str()), help_as_name);
                    item.text = label;
                    item.disabled = self.node_disabled(i);
                    item.busy = busy;
                    item.value = value;
                    item.aria = aria;
                    item.test_id = test_id;
                    push(&mut out, item);
                }
                if n.text_spec().is_some_and(|t| !t.cold.line_widgets.is_empty()) {
                    i += 1;
                } else {
                    i = end;
                }
                last_flow_parent = None;
                continue;
            }
            let presentational = matches!(n.role(), "none" | "presentation");
            let live = effective_live(n);
            let live_role = roles::default_live(n.role()).and_then(|_| roles::container_aria(n.role()));
            let text_aria = (n.text().is_some() && end == i + 1).then(|| roles::container_aria(n.role())).flatten();
            let raw_href = n.a11y.more.as_ref().and_then(|m| m.href.as_deref());
            // A labelled `group` (a game's surface naming its keys, a set of controls), an
            // explicit `role("group")` with a role description, or a group carrying custom actions
            // is a div with `role="group"`.
            let explicit_group_rd = n.role() == "group" && n.a11y.explicit_group && self.a11y_role_description(i).is_some();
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
                    let mut item = A11yItem::new("group", &n.path, rect);
                    item.tag = Some("div");
                    item.busy = busy;
                    item.test_id = Some(ti);
                    push(&mut out, item);
                    open.push((end, out.len() - 1));
                    inline = None;
                }
                last_flow_parent = None;
                i += 1;
                continue;
            }
            let labelled_group = (n.role() == "group" && (self.mirror_name(i).is_some() || explicit_group_rd || has_custom))
                || keep_pres_group;
            let live_group = (n.role() == "group" && n.text().is_none() && n.handlers.on_press.is_none()
                && raw_href.is_none() && live.is_some())
                || keep_pres_live_box;
            let ordered_list = n.role() == "list" && n.a11y.more.as_deref().is_some_and(|m| m.list_start.is_some());
            let container_tag = (n.text().is_none() || (live_role.is_none() && text_aria.is_none()))
                .then(|| if ordered_list { Some("ol") } else { roles::container_tag(n.role()) })
                .flatten()
                .or((labelled_group || live_group).then_some("div"));
            let app_scroll = (!presentational || keep_pres_group || keep_pres_live_box)
                && self.host.page.is_none()
                && n.scroll.is_some();
            if !in_control && (container_tag.is_some() || app_scroll) {
                let mut item = A11yItem::new("group", &n.path, rect);
                item.tag = Some(container_tag.unwrap_or("div"));
                item.role = roles::container_aria(n.role()).or(labelled_group.then_some("group"));
                item.live = live;
                item.level = n.a11y.level;
                item.expanded = n.a11y.expanded;
                item.disabled = if presentational { self.node_disabled(i) } else { n.a11y.disabled };
                item.busy = busy;
                item.id = self.mirror_node_id(i);
                let pres_text = keep_pres_group
                    .then(|| n.text_spec().filter(|t| !t.redacted).map(|t| clean_slice(t, 0, t.content_str().len())))
                    .flatten();
                let (named, help_as_name) = self.mirror_name_with_help(i, pres_text);
                item.text = named.unwrap_or_default();
                item.description = self.mirror_description(i, (!item.text.is_empty()).then_some(item.text.as_str()), help_as_name);
                item.set = self.mirror_set_pos(i);
                item.aria = self.mirror_aria(i);
                item.test_id = test_id;
                if app_scroll {
                    let [sx, sy] = self.scroll.scrolls.get(&n.id).map_or([0.0, 0.0], |st| {
                        self.content_to_window_f64(i, [f64::from(st.drawn_x), st.drawn.y()])
                    });
                    item.scroll = Some([
                        patch::clean_zero(round1((sx * f64::from(zoom)) as f32)),
                        patch::clean_zero(round1((sy * f64::from(zoom)) as f32)),
                    ]);
                    scrollers.push((end, [sx, sy]));
                }
                push(&mut out, item);
                let host = out.len() - 1;
                open.push((end, host));
                self.push_web_custom_actions(i, rect, Some(host), node_flow, None, &mut out, &mut item_flows);
                last_flow_parent = None;
                i += 1;
                continue;
            }
            if !presentational && let Some(href) = raw_href.and_then(|u| crate::open_url::check_href(u).ok()) {
                let desc = self.descendant_label_with_mask(i, end, modal_mask.as_ref());
                let (named, help_as_name) = self.mirror_name_with_help(i, (!desc.is_empty()).then_some(desc));
                if (named.is_some() || test_id.is_some()) && rect[2] > 0.0 && rect[3] > 0.0 {
                    let label = named.unwrap_or_default();
                    let mut item = A11yItem::new("link", &n.path, rect);
                    item.description = self.mirror_description(i, (!label.is_empty()).then_some(label.as_str()), help_as_name);
                    item.text = label;
                    item.href = Some(href);
                    item.id = self.mirror_node_id(i);
                    item.disabled = n.a11y.disabled;
                    item.busy = busy;
                    item.aria = self.mirror_aria(i);
                    item.test_id = test_id;
                    push(&mut out, item);
                }
                i = end;
                last_flow_parent = None;
                continue;
            }
            if !in_control && matches!(n.role(), "image" | "img") && let (Some(label), help_as_name) = self.mirror_name_with_help(i, None) {
                let mut item = A11yItem::new("image", &n.path, rect);
                item.description = self.mirror_description(i, Some(&label), help_as_name);
                item.text = label;
                item.busy = busy;
                item.aria = self.mirror_aria(i);
                item.test_id = test_id;
                push(&mut out, item);
                i = end;
                last_flow_parent = None;
                continue;
            }
            if !in_control && n.role() == "progressbar" {
                let (named, help_as_name) = self.mirror_name_with_help(i, None);
                if named.is_some() || test_id.is_some() {
                    let label = named.unwrap_or_default();
                    let mut item = A11yItem::new("progressbar", &n.path, rect);
                    item.role = Some("progressbar");
                    item.live = live;
                    item.description = self.mirror_description(i, (!label.is_empty()).then_some(label.as_str()), help_as_name);
                    item.text = label;
                    item.range = finite_range(n);
                    item.value_text = self.mirror_value(i).unwrap_or_default().to_owned();
                    item.disabled = n.a11y.disabled;
                    item.busy = busy;
                    item.aria = self.mirror_aria(i);
                    item.test_id = test_id;
                    push(&mut out, item);
                    i = end;
                    last_flow_parent = None;
                    continue;
                }
            }
            let control_role = roles::web_control_role(n.role());
            let delegated_control = control_role.is_some()
                && !n.a11y.disabled
                && self.a11y_role(i).is_some_and(roles::composite_item)
                && self.a11y_action_ancestor(i).is_some();
            let range_or_combo = matches!(control_role, Some("combobox" | "slider" | "spinbutton" | "scrollbar"));
            let stateful_control = control_role.is_some()
                && (n.a11y.disabled
                    || self.takes_focus(n)
                    || n.a11y.checked.is_some()
                    || n.focus.selected
                    || n.a11y.expanded.is_some());
            let button_like = raw_href.is_none()
                && n.handlers.on_a11y_action.is_none()
                && (n.role() == "button" || range_or_combo || stateful_control || n.handlers.on_press.is_some() || delegated_control)
                && !matches!(n.window_drag(), crate::el::WindowDrag::Drag | crate::el::WindowDrag::Resize(_));
            // Only collapse a pressable container into one button when it doesn't wrap an entire
            // multi-block section with independent buttons inside, unless it has an explicit
            // control role (such as a closable tab or treeitem with row actions, whose child
            // controls mirror as siblings).
            let nested_press = (i + 1..end).any(|j| {
                let nj = &self.tree.nodes[j];
                !matches!(nj.role(), "none" | "presentation")
                    && (nj.handlers.on_press.is_some()
                        || nj.role() == "button"
                        || roles::web_control_role(nj.role()).is_some())
            });
            if !presentational && button_like && (!nested_press || control_role.is_some()) && rect[2] > 0.0 && rect[3] > 0.0 {
                let desc = self.descendant_label_with_mask(i, end, modal_mask.as_ref());
                let (named, help_as_name) = self.mirror_name_with_help(i, (!desc.is_empty()).then_some(desc));
                let label = named.unwrap_or_default();
                let value = self.mirror_value(i).unwrap_or_default().to_owned();
                let is_range = matches!(control_role, Some("slider" | "spinbutton" | "scrollbar"));
                let range = is_range.then(|| finite_range(n)).flatten();
                if !label.is_empty() || !value.is_empty() || (control_role == Some("scrollbar") && range.is_some()) || test_id.is_some() {
                    let mut item = A11yItem::new("button", &n.path, rect);
                    item.level = n.a11y.level;
                    item.expanded = n.a11y.expanded;
                    item.description = self.mirror_description(i, (!label.is_empty()).then_some(label.as_str()), help_as_name);
                    item.text = label;
                    item.disabled = n.a11y.disabled;
                    item.busy = busy;
                    if is_range {
                        item.range = range;
                        item.value_text = value;
                    } else {
                        item.value = value;
                    }
                    item.aria = self.mirror_aria(i);
                    item.test_id = test_id;
                    if let Some(role) = control_role {
                        item.role = Some(role);
                        if self.a11y_role(i).is_some_and(roles::selectable_item) { item.selected = Some(n.focus.selected); }
                        item.set = self.mirror_set_pos(i);
                    }
                    let checked = n.a11y.checked
                        .or_else(|| (n.role() == "radio").then_some(if n.focus.selected { crate::el::Checked::True } else { crate::el::Checked::False }));
                    if let Some(c) = checked {
                        match checked_attr(item.role) {
                            Some(CheckedAttr::Pressed) => item.pressed = Some(checked_str(c)),
                            Some(CheckedAttr::Checked) => item.checked = Some(checked_str(c)),
                            Some(CheckedAttr::Selected) => item.selected = Some(c == crate::el::Checked::True),
                            None => {}
                        }
                    }
                    push(&mut out, item);
                    self.push_web_custom_actions(i, rect, parent, node_flow, item_dir, &mut out, &mut item_flows);
                    if nested_press {
                        control_end = control_end.max(end);
                        i += 1;
                    } else {
                        i = end;
                    }
                    last_flow_parent = None;
                    continue;
                }
            }
            let is_live_text = live_role.is_some() || live.is_some();
            if !in_control && let Some(spec) = n.text_spec().filter(|t| !t.redacted && (is_live_text || (rect[2] > 0.0 && rect[3] > 0.0))) {
                let positioned = spec.positioned();
                let (mut text_rect, runs) = if let Some(pt) = positioned {
                    let z = self.paint.drawn_scale.get(i).copied().unwrap_or(1.0).max(1e-4);
                    let tr = inset_rect(rect, n.inset.map(|v| v * z * zoom));
                    let scale = match pt.view_box_size() {
                        Some(_) => pt.scale_for(tr[2], tr[3]),
                        None => [z * zoom, z * zoom],
                    };
                    (tr, positioned_runs(&n.path, spec, pt, scale))
                } else {
                    (inset_rect(rect, n.inset.map(|v| v * zoom)), text_runs(&n.path, spec))
                };
                let selectable = spec.selectable || selects.get(i).copied().unwrap_or(false);
                if !runs.is_empty() || is_live_text || test_id.is_some() {
                    let is_heading = n.role() == "heading";
                    let text_disabled = self.node_disabled(i);
                    let item_aria = self.mirror_aria(i);
                    let plain_text = positioned.is_none() && !is_heading && !is_live_text && text_aria.is_none() && !busy && !text_disabled && item_aria.role_description.is_none() && item_aria.current.is_none() && test_id.is_none();
                    // Flowed word-by-word paragraphs (`pr_chips::flow`) put sibling words (or 1-word
                    // wrapper rows) inside one flex-wrap line row: merge consecutive inline text runs
                    // sharing that flow container so screen readers and Find-in-page see whole sentences.
                    let flow_group = n.parent().and_then(|p| {
                        if self.tree.nodes[p].key.as_deref().is_none() && self.tree.nodes[p].parent().is_some()
                            && self.tree.nodes[i].key.as_deref().is_some_and(|k| k.starts_with("flow-"))
                        {
                            self.tree.nodes[p].parent()
                        } else if self.tree.nodes[i].key.as_deref().is_some_and(|k| k.starts_with("flow-")) {
                            Some(p)
                        } else {
                            None
                        }
                    });
                    let text_transform = text_transform_name(spec.case());
                    if plain_text && flow_group.is_some() && flow_group == last_flow_parent
                        && last_item_flow == Some(node_flow)
                        && let Some(prev) = out.last_mut().filter(|it| {
                            it.kind == "text"
                                && it.role.is_none()
                                && it.live.is_none()
                                && !it.busy
                                && it.aria.current.is_none()
                                && it.test_id.is_none()
                                && it.font.as_ref().and_then(|f| f.text_transform) == text_transform
                        })
                    {
                        merge_flow(prev, rect, runs);
                        i += 1;
                        continue;
                    }
                    if positioned.is_none() && spec.cold.align_y != Align::Start && let Some(laid) = n.text_layout() {
                        let th = text_height(spec, laid.view(), self.env.scale) * zoom / self.env.scale;
                        let ty = text_y(spec, text_rect[1], text_rect[1] + text_rect[3], th);
                        text_rect[1] = round1(ty);
                        text_rect[3] = round1(th.min(text_rect[3]).max(0.0));
                    }
                    let caret_browsable = self.caret_browsing_host_of(i).is_some();
                    if plain_text && !caret_browsable && flow_group.is_none()
                        && let Some(prev) = inline.filter(|l| l.item + 1 == out.len() && l.parent == n.parent())
                        && let Some(gap) = prev.gap(n.target, spec.style, spec.case(), selectable, node_flow)
                        && let Some(item) = out.last_mut().filter(|it| it.kind == "text" && it.role.is_none() && it.live.is_none() && !it.busy && it.aria.current.is_none() && it.test_id.is_none())
                    {
                        join_inline(item, text_rect, runs, gap > spec.style.size * 0.15);
                        inline = Some(Inline { right: n.target[2], ..prev });
                        i += 1;
                        continue;
                    }
                    let (plain, rich_runs) = if runs.is_empty() {
                        (String::new(), Vec::new())
                    } else if runs.len() == 1 && runs[0].is_plain() && flow_group.is_none() {
                        (runs.into_iter().next().unwrap().text, Vec::new())
                    } else {
                        (String::new(), runs)
                    };
                    let mut item = A11yItem::new(if is_heading { "heading" } else { "text" }, &n.path, rect);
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
                    item.id = if is_heading { self.mirror_node_id(i) } else { None };
                    // Laid out in the drawn text's font, so the browser's Find highlight (and, in a
                    // page, its selection) lands on the glyphs.
                    item.rect = text_rect;
                    let style = spec.style;
                    item.font = Some(A11yFont {
                        family: family_name(style.family),
                        weight: style.weight,
                        line_height: round1((if style.line_height > 0.0 { style.line_height } else { style.size * 1.25 }) * zoom),
                        tracking: style.tracking * zoom,
                        italic: style.italic,
                        align: align_name(spec.align),
                        text_transform,
                    });
                    if self.host.page.is_some() {
                        item.selectable = selectable;
                    }
                    push(&mut out, item);
                    last_flow_parent = if plain_text { flow_group } else { None };
                    inline = (plain_text && !caret_browsable && flow_group.is_none()).then(|| Inline {
                        parent: n.parent(),
                        item: out.len() - 1,
                        right: n.target[2],
                        top: n.target[1],
                        bottom: n.target[3],
                        style: spec.style,
                        case: spec.case(),
                        selectable,
                        flow: node_flow,
                    });
                    i += 1;
                    continue;
                }
            } else if !in_control && n.role() == "heading" && let (Some(lbl), _) = self.mirror_name_with_help(i, None) {
                let mut item = A11yItem::new("heading", &n.path, rect);
                item.font_size = round1(16.0 * zoom);
                item.level = Some(n.a11y.level.unwrap_or(2).clamp(1, 6));
                item.live = live;
                item.busy = busy;
                item.aria = self.mirror_aria(i);
                item.test_id = test_id;
                item.text = lbl;
                item.id = self.mirror_node_id(i);
                push(&mut out, item);
                last_flow_parent = None;
                inline = None;
                i += 1;
                continue;
            }
            // Plain unmirrored container (or zero-size leaf) carrying `El::test_id`: emit a
            // role-less `<div>` holding its mirrored children so `getByTestId` resolves it
            // without altering the accessibility tree.
            if !in_control && let Some(ti) = test_id {
                let mut item = A11yItem::new("group", &n.path, rect);
                item.tag = Some("div");
                item.busy = busy;
                item.test_id = Some(ti);
                push(&mut out, item);
                open.push((end, out.len() - 1));
                last_flow_parent = None;
                inline = None;
            }
            i += 1;
        }
        out
    }

    /// Node `i`'s name in the mirror, as the native tree names it: its label, else the words of
    /// the element `El::labelled_by` names.
    pub(super) fn mirror_name(&self, i: usize) -> Option<String> {
        let n = &self.tree.nodes[i];
        n.label.as_deref().filter(|s| !s.trim().is_empty()).map(str::to_owned).or_else(|| {
            let key = n.a11y.more.as_deref()?.labelled_by.as_deref()?;
            Some(self.a11y_words(self.a11y_keyed(i, key)?)).filter(|w| !w.trim().is_empty())
        })
    }

    /// Node `i`'s name in the mirror (explicit `mirror_name`, else `content_name`, else
    /// non-blank non-truncation tooltip `El::help`), paired with whether `El::help` supplied it.
    pub(super) fn mirror_name_with_help(&self, i: usize, content_name: Option<String>) -> (Option<String>, bool) {
        if let Some(name) = self.mirror_name(i).or_else(|| content_name.filter(|s| !s.trim().is_empty())) {
            return (Some(name), false);
        }
        match self.a11y_help_name(i) {
            Some(words) => (Some(words.into_owned()), true),
            None => (None, false),
        }
    }

    /// Node `i`'s description in the mirror: `El::description`, else the words of the element
    /// `El::described_by` names, else its tooltip (`El::help`) unless it already supplied the
    /// name, repeats that name, or is truncation-only while not cut.
    pub(super) fn mirror_description(&self, i: usize, name: Option<&str>, help_as_name: bool) -> String {
        let more = self.tree.nodes[i].a11y.more.as_deref();
        if let Some(desc) = more.and_then(|m| m.description.as_deref()) {
            return if desc.trim().is_empty() { String::new() } else { desc.to_owned() };
        }
        if let Some(words) = more
            .and_then(|m| m.described_by.as_deref())
            .and_then(|k| self.a11y_keyed(i, k))
            .map(|j| self.a11y_words(j))
            .filter(|w| !w.trim().is_empty())
        {
            return words;
        }
        if help_as_name {
            return String::new();
        }
        self.a11y_help_description(i, name)
            .map(std::borrow::Cow::into_owned)
            .unwrap_or_default()
    }

    /// Node `i`'s explicit value (`El::a11y_value`) for the web mirror and focus proxy, omitted
    /// for secure nodes (or descendants of secure containers) and empty values.
    pub(super) fn mirror_value(&self, i: usize) -> Option<&str> {
        if std::iter::successors(Some(i), |&j| self.tree.nodes[j].parent()).any(|j| self.tree.nodes[j].is_secure()) {
            return None;
        }
        self.tree.nodes[i].a11y.more.as_ref().and_then(|m| m.value.as_deref()).filter(|s| !s.is_empty())
    }

    fn mirror_node_id(&self, j: usize) -> Option<String> {
        let n = self.tree.nodes.get(j)?;
        let key = n.key.as_deref()?;
        let base = anchor_id(Some(key))?;
        if !self.tree.has_portal || self.enclosing_portal_owner_index(j).is_none() {
            return Some(base);
        }
        let collides = self.tree.nodes.iter().enumerate().any(|(k, other)| {
            k != j && !self.subtree_exiting(k) && !other.is_moved_stub() && other.key.as_deref() == Some(key)
        });
        Some(if collides { format!("{base}--p{}", n.id.0) } else { base })
    }

    fn mirror_related_id(&self, i: usize, key: Option<&str>) -> Option<String> {
        let j = self.a11y_related_target(i, key?)?;
        self.mirror_node_id(j)
    }

    /// 1-based `(position, optional_size)` for a mirrored ordered-set item or focus proxy:
    /// explicit `El::position_in_set` wins over the enclosing virtual list's position.
    /// `None` size maps to `aria-setsize="-1"` in `bridge.js`.
    pub(super) fn mirror_set_pos(&self, i: usize) -> Option<(usize, Option<usize>)> {
        let n = &self.tree.nodes[i];
        let role = self.a11y_role(i)?;
        let parent_role = std::iter::successors(n.parent(), |&p| self.tree.nodes[p].parent())
            .find_map(|p| self.a11y_role(p))
            .unwrap_or(accesskit::Role::Window);
        if !roles::ordered_set_item_in(role, parent_role) {
            return None;
        }
        n.a11y.more.as_ref().and_then(|m| m.set)
            .map(|(pos, size)| (pos, Some(size)))
            .or_else(|| {
                let (pos, size, _) = self.a11y_virtual_set_pos(i, parent_role)?;
                Some((pos, size))
            })
    }

    pub(super) fn mirror_aria(&self, i: usize) -> MirrorAria {
        let n = &self.tree.nodes[i];
        let secure = std::iter::successors(Some(i), |&j| self.tree.nodes[j].parent())
            .any(|j| self.tree.nodes[j].is_secure());
        let mut aria = MirrorAria::default();
        if let Some(m) = n.a11y.more.as_deref() {
            aria.multiselectable = m.multiselectable;
            aria.required = m.required;
            aria.read_only = m.read_only;
            aria.invalid = m.invalid;
            aria.role_description = self.a11y_role_description(i).map(str::to_owned);
            aria.current = m.current.map(crate::Current::as_aria);
            // Password inputs are exposed strictly as secure textboxes, never as comboboxes with
            // popup/autocomplete/controls relations (matching HTML <input type="password">).
            if !secure {
                aria.has_popup = m.has_popup.map(crate::HasPopup::as_aria);
                aria.orientation = m.orientation.map(crate::Orientation::as_aria);
                aria.auto_complete = m.auto_complete.map(crate::AutoComplete::as_aria);
                aria.controls = self.mirror_related_id(i, m.controls.as_deref());
                aria.owns = self.mirror_related_id(i, m.owns.as_deref());
            }
            aria.row_count = m.row_count;
            aria.column_count = m.column_count;
            aria.row_index = m.row_index;
            aria.column_index = m.column_index;
            if n.role() == "list" {
                aria.list_start = m.list_start.filter(|&s| s != 1);
            }
        }
        // Use non-reparenting `aria-controls` (space-separated unique IDs) in the HTML mirror so
        // browsers do not reparent mirrored DOM nodes or collide duplicate portal keys.
        if !secure && n.owns_portal() {
            let mut tokens: Vec<String> = aria.controls.take()
                .map(|s| s.split_whitespace().map(str::to_owned).collect())
                .unwrap_or_default();
            for j in self.a11y_portal_owned(i) {
                if let Some(id) = self.mirror_node_id(j) && !tokens.iter().any(|t| t == &id) {
                    tokens.push(id);
                }
            }
            if !tokens.is_empty() {
                aria.controls = Some(tokens.join(" "));
            }
        }
        if let Some(inp) = n.input.as_deref() {
            aria.multiline = !inp.single_line && !secure;
            aria.read_only |= inp.access.is_none() || self.is_node_read_only(i);
            if !inp.placeholder.is_empty() {
                aria.placeholder = Some(inp.placeholder.clone());
            }
        }
        aria
    }
}
