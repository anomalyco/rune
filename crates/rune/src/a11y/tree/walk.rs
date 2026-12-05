//! Accessibility tree walk, changed-node building, and virtual set/row numbering.

use accesskit::{Affine, Node as AkNode, NodeId as AkId, Rect as AkRect, Role};

use super::super::key_index::Relations;
use super::super::node::A11yModalMask;
use super::{ANNOUNCER, Found, ROOT, Slot, TOOLTIP, Walk, element_id, hash_str, link_id, mix, rect, round};
use crate::runtime::RuntimeCore;

impl RuntimeCore {
    /// Whether node `i`, inside the control at `slot`, would only say again what that control
    /// says: a text its name already holds, or a nameless part. Chromium makes a button's or a
    /// link's content one leaf; a reader moving item by item would hear its words twice. What
    /// adds words, or takes a press or focus, stays.
    fn a11y_repeats_control(
        &self,
        i: usize,
        slot: &Slot,
        spoken: &mut rustc_hash::FxHashMap<usize, Option<String>>,
        rels: &Relations<'_>,
    ) -> bool {
        let Some(c) = slot.element.filter(|_| crate::a11y::roles::leaf_control(slot.role)) else { return false };
        let n = &self.tree.nodes[i];
        if n.is_secure() || n.input.is_some() || self.can_focus(i) || n.handlers.get().is_some_and(|h| h.has_primary()) { return false; }
        let Some(name) = spoken.entry(c).or_insert_with(|| self.a11y_control_words(c, slot.role, rels)).as_deref() else { return false };
        match n.text.as_deref() {
            Some(t) => {
                let spoken = super::super::text::spoken_text(t);
                let words = spoken.trim();
                let named_icon = t.cold.pills.iter().any(|p| p.bare.as_deref().is_some_and(|b| b.replace.is_none() && b.label.is_some()));
                !words.is_empty() && t.cold.links.is_empty() && !named_icon && name.contains(words)
            }
            None => n.label.as_deref().is_none_or(|l| l.trim().is_empty() || name.contains(l.trim())) && n.vis.grid.is_none(),
        }
    }

    /// What control `c` says as its name, when the tree doesn't need its content to say it
    /// (AccessKit names an unlabelled button from the texts inside it, so those stay).
    fn a11y_control_words(&self, c: usize, role: Role, rels: &Relations<'_>) -> Option<String> {
        let n = &self.tree.nodes[c];
        if n.is_secure() { return None; }
        n.label.as_deref().filter(|l| !l.trim().is_empty()).map(str::to_owned)
            .or_else(|| n.a11y.more.as_deref().and_then(|m| m.labelled_by.as_deref()).and_then(|k| rels.keyed(self, c, k)).map(|j| self.a11y_words(j)))
            .or_else(|| crate::a11y::roles::named_from_content(role).then(|| self.a11y_words(c)))
            .filter(|w| !w.trim().is_empty())
            .or_else(|| {
                (n.text.is_none() && self.a11y_content_name(c).is_empty())
                    .then(|| self.a11y_help_name(c).map(std::borrow::Cow::into_owned))
                    .flatten()
            })
    }

    /// One pass over the elements: which are nodes, where they sit, and their fingerprints.
    pub(super) fn a11y_walk(&self, modal_mask: Option<&A11yModalMask>, rels: &Relations<'_>) -> Found {
        let n_nodes = self.tree.nodes.len();
        let mut slots = Vec::with_capacity(n_nodes / 2 + 2);
        let root_walk = Walk { clip_y: [0.0, self.viewport.1], ..Walk::default() };
        slots.push(Slot { id: ROOT, element: None, walk: root_walk, role: Role::Window, print: 0, live_sig: None, set_size: None });
        let mut kids = Vec::with_capacity(n_nodes / 2 + 2);
        let mut walk = vec![root_walk; n_nodes];
        let mut scrollers = Vec::new();
        let mut sticky_nodes = Vec::new();
        let mut long_fields = Vec::new();
        let mut modal_hidden_live = Vec::new();
        let mut focus = ROOT;
        let focused = self.focused_index();
        let has_sticky = self.tree.has_sticky();
        let content = self.a11y_content_prints();
        let mut spoken = rustc_hash::FxHashMap::default();
        // Behind an open modal the tree holds the modal, its ancestors, and (for an anchored
        // popup modal such as a menu or listbox) its anchor trigger and enclosing modal context.
        for i in 0..n_nodes {
            let n = &self.tree.nodes[i];
            let up = n.parent.map_or(root_walk, |p| walk[p]);
            let mut w = Walk {
                slot: up.slot,
                gone: up.gone || up.secure,
                modal_gone: up.modal_gone,
                shift: up.shift,
                scrolled: up.scrolled,
                in_sticky: up.in_sticky || (has_sticky && (self.sticky_of(i).is_some() || self.has_anchor(i))),
                clip_y: up.clip_y,
                secure: up.secure || n.is_secure(),
                delegated_a11y: up.delegated_a11y,
            };
            if let Some(p) = n.parent {
                let pn = &self.tree.nodes[p];
                if !self.allowed(p) || self.subtree_exiting(p) {
                    w.delegated_a11y = false;
                } else if !pn.a11y.disabled && pn.handlers.get().is_some_and(|h| h.on_a11y_action.is_some()) {
                    w.delegated_a11y = true;
                }
                if pn.vis.clip.is_some() || pn.scroll.is_some() {
                    let pr = self.paint.drawn[p];
                    w.clip_y = [w.clip_y[0].max(pr[1]), w.clip_y[1].min(pr[1] + pr[3].max(0.0))];
                }
                if let Some(st) = self.scroll.scrolls.get(&pn.id) {
                    let [x, y] = self.content_to_window(p, [st.drawn_x, st.drawn.y()]);
                    w.shift = [w.shift[0] + x, w.shift[1] + y];
                    w.scrolled = true;
                }
            }
            if !w.gone {
                w.gone = n.is_moved_stub() || n.a11y.hidden || n.vis.opacity <= 0.01 || self.is_exiting(n.id)
                    || !self.scene.contains(n.id)
                    || crate::runtime::is_elided_inline_child(&self.tree.nodes, i);
            }
            if !w.gone && !w.modal_gone {
                w.modal_gone = modal_mask.is_some_and(|m| !m.visible(i));
            }
            let content_print = content.get(i).copied().unwrap_or(0);
            if w.modal_gone && !w.gone && let Some(sig) = self.a11y_live_sig(i, content_print, rels) {
                modal_hidden_live.push((element_id(n.id).0, sig));
            }
            let role = if w.gone || w.modal_gone { None } else { self.a11y_role(i) };
            if let Some(role) = role.filter(|_| !self.a11y_repeats_control(i, &slots[w.slot], &mut spoken, rels)) {
                let id = element_id(n.id);
                let live_sig = self.a11y_live_sig(i, content_print, rels);
                let mut print = mix(self.a11y_print(i, role, &w, rels), content_print);
                let parent_slot = &slots[w.slot];
                let parent_role = parent_slot.role;
                let parent_element = parent_slot.element;
                let is_set_item = crate::a11y::roles::ordered_set_item_in(role, parent_role);
                if let Some(list) = self.commit.virtuals.get(&n.path) {
                    if let Some(size) = Self::a11y_virtual_container_set_size(list, role) {
                        print = mix(print, size as u64 + 1);
                    }
                    if crate::a11y::roles::table_container(role)
                        && n.a11y.more.as_ref().and_then(|m| m.row_count).is_none()
                    {
                        print = mix(print, list.keys.len() as u64 + 1);
                    }
                }
                let virtual_pos = is_set_item.then(|| self.a11y_virtual_set_pos(i, parent_role)).flatten();
                if let Some((pos, _, _)) = virtual_pos
                    && n.a11y.more.as_ref().and_then(|m| m.set).is_none()
                {
                    print = mix(print, pos.saturating_sub(1) as u64 + 1);
                }
                if role == Role::Row
                    && crate::a11y::roles::table_container(parent_role)
                    && n.a11y.more.as_ref().and_then(|m| m.row_index).is_none()
                    && let Some(index) = self.a11y_virtual_row_index(i)
                {
                    print = mix(print, index as u64 + 1);
                }
                if let Some(size) = self.a11y_item_set_size(
                    i,
                    is_set_item,
                    parent_role,
                    parent_element,
                    virtual_pos.map(|(_, len, cb)| (len, cb)),
                ) {
                    print = mix(print, size as u64 + 1);
                }
                if n.scroll.is_some() && self.scroll.scrolls.contains_key(&n.id) {
                    scrollers.push((i, w));
                } else if w.in_sticky {
                    let d = self.paint.drawn[i];
                    sticky_nodes.push((i, [d[0] + w.shift[0], d[1] + w.shift[1]]));
                }
                if self.a11y_uses_long_field(i) { long_fields.push((i, w, self.a11y_lines_box_print(i, &w))); }
                let explicit_size = n.a11y.more.as_ref().and_then(|m| m.set).map(|(_, size)| size);
                let callback_size = virtual_pos
                    .filter(|&(_, _, from_cb)| from_cb && parent_element == n.parent)
                    .and_then(|(_, size, _)| size);
                if let Some(size) = explicit_size.or(callback_size)
                    && crate::a11y::roles::ordered_set(parent_role)
                {
                    let level = n.a11y.level.unwrap_or(u32::MAX);
                    if slots[w.slot].set_size.is_none_or(|(_, cur)| level <= cur) {
                        slots[w.slot].set_size = Some((size, level));
                    }
                }
                kids.push((w.slot, id));
                if focused == Some(i) {
                    focus = self.link_focus().filter(|&k| n.text.as_ref().is_some_and(|t| k < t.cold.links.len()))
                        .map_or(id, |k| link_id(n.id, k));
                }
                slots.push(Slot { id, element: Some(i), walk: w, role, print, live_sig, set_size: None });
                w.slot = slots.len() - 1;
            }
            walk[i] = w;
        }
        // The root: its title, size, scale and the tooltip showing.
        let tip = self.help_tooltip().map_or(0, |(t, r)| mix(hash_str(t), r.iter().fold(0, |h, v| mix(h, v.to_bits() as u64))));
        let title = self.host.window_title.current().map_or(0, hash_str);
        let said = u64::from(self.host.announcement.said());
        slots[0].print = [self.viewport.0.to_bits() as u64, self.viewport.1.to_bits() as u64, self.env.scale.to_bits() as u64, tip, title, said]
            .into_iter().fold(0, mix);
        // Each node's children and set size are part of what it shows.
        let mut kid_prints = vec![0u64; slots.len()];
        for &(parent, id) in &kids { kid_prints[parent] = mix(kid_prints[parent], id.0); }
        for (k, s) in slots.iter_mut().enumerate() {
            s.print = mix(mix(s.print, kid_prints[k]), s.set_size.map_or(0, |(n, _)| n as u64 + 1));
        }
        Found { slots, kids, focus, scrollers, sticky_nodes, long_fields, modal_hidden_live }
    }

    /// The nodes of `found` whose `changed` flag is set, built, with their lines and links:
    /// (id, node, fingerprint). `hold_words`: the announcer goes without its words for now.
    pub(super) fn a11y_build(
        &self,
        found: &Found,
        changed: &[bool],
        fallback_name: &str,
        hold_words: bool,
        rels: &Relations<'_>,
    ) -> Vec<(AkId, AkNode, u64)> {
        let mut children: Vec<Vec<AkId>> = vec![Vec::new(); found.slots.len()];
        for &(parent, id) in &found.kids {
            if changed[parent] { children[parent].push(id); }
        }
        let mut out = Vec::with_capacity(changed.iter().filter(|c| **c).count());
        for (k, s) in found.slots.iter().enumerate().filter(|(k, _)| changed[*k]) {
            let Some(i) = s.element else {
                let mut root = AkNode::new(Role::Window);
                root.set_transform(Affine::scale(f64::from(self.env.scale)));
                root.set_bounds(AkRect { x0: 0.0, y0: 0.0, x1: round(self.viewport.0), y1: round(self.viewport.1) });
                let title = self.host.window_title.current().unwrap_or(fallback_name);
                if !title.is_empty() { root.set_label(title); }
                let mut kids = std::mem::take(&mut children[k]);
                // Rune draws `El::help` tooltips itself off macOS: the one showing is the root's child.
                if let Some((tip, r)) = self.help_tooltip() {
                    let mut node = AkNode::new(Role::Tooltip);
                    node.set_label(tip);
                    node.set_bounds(rect(r, [0.0; 2]));
                    kids.push(TOOLTIP);
                    out.push((TOOLTIP, node, s.print));
                }
                // Always there, so its first words are a change a reader announces, not a node
                // that appeared.
                let mut node = AkNode::new(Role::Status);
                let (words, how) = self.host.announcement.words().unwrap_or_default();
                if !words.is_empty() && !hold_words { node.set_label(words); }
                node.set_live(if how == crate::LiveRegion::Assertive { accesskit::Live::Assertive } else { accesskit::Live::Polite });
                node.set_bounds(AkRect { x0: 0.0, y0: 0.0, x1: 1.0, y1: 1.0 });
                kids.push(ANNOUNCER);
                out.push((ANNOUNCER, node, s.print));
                if let Some((size, _)) = s.set_size { root.set_size_of_set(size); }
                root.set_children(kids);
                out.push((ROOT, root, s.print));
                continue;
            };
            let mut node = self.a11y_node(i, s.role, &s.walk, rels);
            let n = &self.tree.nodes[i];
            let parent_slot = &found.slots[s.walk.slot];
            let parent_role = parent_slot.role;
            let is_set_item = crate::a11y::roles::ordered_set_item_in(s.role, parent_role);
            if s.role == Role::ListItem
                && parent_role == Role::List
                && parent_slot.element.is_some_and(|p| {
                    self.tree.nodes[p].a11y.more.as_deref().is_some_and(|m| m.list_start.is_some())
                })
            {
                node.set_list_style(accesskit::ListStyle::Numeric);
            }
            if let Some(list) = self.commit.virtuals.get(&n.path) {
                if let Some(size) = Self::a11y_virtual_container_set_size(list, s.role) {
                    node.set_size_of_set(size);
                }
                if crate::a11y::roles::table_container(s.role) && node.row_count().is_none() {
                    node.set_row_count(list.keys.len());
                }
            }
            // An app's own place in the set or table wins over the virtual list's index.
            let virtual_pos = is_set_item.then(|| self.a11y_virtual_set_pos(i, parent_role)).flatten();
            if let Some((pos, _, _)) = virtual_pos && node.position_in_set().is_none() {
                node.set_position_in_set(pos.saturating_sub(1));
            }
            if s.role == Role::Row
                && node.row_index().is_none()
                && crate::a11y::roles::table_container(parent_role)
                && let Some(index) = self.a11y_virtual_row_index(i)
            {
                node.set_row_index(index);
            }
            // Set items carry their own size_of_set when levelled (flat trees/treegrids) or when
            // their container is not an ordered set (e.g. articles in a virtual log or region).
            if let Some(size) = self.a11y_item_set_size(
                i,
                is_set_item,
                parent_role,
                parent_slot.element,
                virtual_pos.map(|(_, len, cb)| (len, cb)),
            ) {
                node.set_size_of_set(size);
            }
            if let Some((size, _)) = s.set_size { node.set_size_of_set(size); }
            // Its text's lines and links come first, then its element children.
            let mut text = vec![(s.id, node)];
            self.a11y_text_nodes(i, &s.walk, &mut text);
            let mut text = text.into_iter();
            let (id, mut node) = text.next().unwrap_or((s.id, AkNode::new(s.role)));
            let mut kids = node.children().to_vec();
            kids.append(&mut children[k]);
            node.set_children(kids);
            out.push((id, node, s.print));
            out.extend(text.map(|(id, n)| (id, n, s.print)));
        }
        out
    }

    /// Row `i`'s 0-based index in the virtual list it is a direct row of (for table `row_index`).
    fn a11y_virtual_row_index(&self, i: usize) -> Option<usize> {
        let n = &self.tree.nodes[i];
        let list = self.commit.virtuals.get(&self.tree.nodes[n.parent?].path)?;
        list.index_of(n.key.as_deref()?)
    }

    /// Container-level fallback `size_of_set` for a virtual list: suppressed when
    /// `El::virtual_row_set_pos` is set so unknown totals do not leak the loaded row count.
    fn a11y_virtual_container_set_size(
        list: &crate::el::virtual_list::VirtualList,
        role: Role,
    ) -> Option<usize> {
        if !crate::a11y::roles::ordered_set(role) || list.set_pos.is_some() {
            return None;
        }
        Some(list.eager_set_items.as_ref().map_or(list.keys.len(), |e| e.total(true)))
    }

    /// Resolved 1-based `(position, optional_size, from_callback)` for direct virtual row `i`,
    /// or `None` when not in a virtual list or marked non-item by `El::virtual_row_set_pos` /
    /// eager `El::virtualize` role filtering.
    pub(crate) fn a11y_virtual_set_pos(
        &self,
        i: usize,
        parent_role: Role,
    ) -> Option<(usize, Option<usize>, bool)> {
        let n = &self.tree.nodes[i];
        let list = self.commit.virtuals.get(&self.tree.nodes[n.parent?].path)?;
        let index = list.index_of(n.key.as_deref()?)?;
        if let Some(f) = &list.set_pos {
            let (pos, size) = f.get(index)?;
            return Some((pos, size, true));
        }
        if let Some(eager) = &list.eager_set_items {
            let (ord, total) = eager.pos_of(index, crate::a11y::roles::ordered_set(parent_role))?;
            return Some((ord + 1, Some(total), false));
        }
        Some((index + 1, Some(list.keys.len()), false))
    }

    /// Per-item `size_of_set` for an ordered-set item: levelled items carry their level's explicit
    /// or callback-supplied size, and items whose container does not own the set size (such as
    /// `article` rows in a `log`, `region`, or omitted virtual wrapper) carry their explicit or
    /// virtual list count.
    fn a11y_item_set_size(
        &self,
        i: usize,
        is_set_item: bool,
        parent_role: Role,
        parent_element: Option<usize>,
        virtual_size: Option<(Option<usize>, bool)>,
    ) -> Option<usize> {
        if !is_set_item {
            return None;
        }
        let n = &self.tree.nodes[i];
        let explicit = n.a11y.more.as_ref().and_then(|m| m.set).map(|(_, size)| size);
        let (virtual_len, from_callback) = virtual_size.unwrap_or((None, false));
        if n.a11y.level.is_some() {
            return explicit.or_else(|| from_callback.then_some(virtual_len).flatten());
        }
        if crate::a11y::roles::ordered_set(parent_role) {
            return if explicit.is_some() || parent_element == n.parent { None } else { virtual_len };
        }
        explicit.or(virtual_len)
    }
}
