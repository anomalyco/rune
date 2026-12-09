//! One element as an AccessKit node: its role, name, value, states, actions and bounds, and
//! the fingerprint of everything those read, which tells an update whether to build it again.

use std::hash::{Hash, Hasher};

use accesskit::{Action as Ak, Affine, Live, Node as AkNode, Role, Toggled};

use super::key_index::Relations;
use super::roles::{self, RoleCtx};
use super::text;
use super::tree::{self, Walk, element_id, mix, rect};
use crate::el::Checked;
use crate::runtime::semantic::SemanticView;

/// Text named from an element's content stops here.
const NAME_MAX: usize = 400;

/// Which nodes stay visible in the accessibility tree and web mirror while an `El::modal` is
/// open. Active modal members and (for anchored popup modals such as `menu` or `listbox`)
/// their anchor trigger subtrees are in `included`; `outer_modal` marks enclosing outer modals
/// that contain a kept trigger; `ancestor` marks all strict ancestors of `included` nodes.
pub(crate) struct A11yModalMask {
    pub(crate) included: Vec<bool>,
    pub(crate) outer_modal: Vec<bool>,
    pub(crate) ancestor: Vec<bool>,
}

impl A11yModalMask {
    #[inline]
    pub(crate) fn visible(&self, i: usize) -> bool {
        self.included[i] || self.ancestor[i]
    }
}

/// Node `i`'s role in the tree, or `None` when it joins its parent.
pub(crate) fn role(view: SemanticView<'_>, i: usize) -> Option<Role> {
    let n = &view.nodes()[i];
    let handlers = n.handlers.get();
    let input = n.input.as_deref();
    let text_spec = n.text_spec().filter(|_| input.is_none());
    // A group that takes its own keys and no press (a game's surface: arrows, Space) is
    // no button even when it steers by drag: Return or Space doesn't press it. As the web
    // mirror has it, a labelled one stays a group.
    let owns_keys = n.role() == "group" && n.focus.key.is_some() && handlers.is_none_or(|h| h.on_press.is_none() && h.on_double_press.is_none());
    let cx = RoleCtx {
        pressable: handlers.is_some_and(|h| h.has_primary()) && !owns_keys,
        focusable: view.takes_focus(n),
        input: input.is_some(),
        multiline: input.is_some_and(|i| !i.single_line),
        secure: n.is_secure(),
        scrolls: n.scroll.is_some() && view.has_scroll(n.id),
        modal: handlers.is_some_and(|h| h.modal.is_some()),
        default_button: n.focus.default,
        labelled: n.label.as_deref().is_some_and(|l| !l.trim().is_empty()),
        keyed: n.key.is_some(),
        has_text: text_spec.is_some_and(|t| !text::spoken_text(t).trim().is_empty() || t.redacted),
        image: n.vis.pixels.is_some() || n.vis.surface.is_some(),
    };
    // A control the keyboard reaches, declares custom accessibility actions, is an explicit
    // `role("group")` with a role description, or clips/scrolls as an AccessKit proxy viewport
    // (`El::a11y_clip`, `El::a11y_scroll_y`) always enters the tree.
    let has_custom_actions = handlers.is_some_and(|h| h.custom_a11y_actions.as_deref().is_some_and(|a| !a.is_empty()));
    roles::map(n.role(), &cx).or_else(|| {
        let more = n.a11y.more.as_deref();
        let explicit_group_rd = n.role() == "group"
            && n.a11y.explicit_group
            && more.and_then(|m| m.role_description.as_deref()).is_some_and(|s| !s.trim().is_empty());
        let viewport = n.role() == "group" && more.is_some_and(|m| m.proxy.clip || m.proxy.scroll_y.is_some());
        (input.is_some() || view.can_focus(i) || explicit_group_rd || has_custom_actions || viewport || n.native_view.is_some()).then_some(Role::Group)
    })
}

/// Node `i`'s effective role description (`El::role_description` / `El::role_description_static`),
/// or `None` when unset, empty/whitespace-only, or the element has no valid accessible role
/// (WAI-ARIA 1.2 `aria-roledescription`).
pub(crate) fn role_description<'a>(view: SemanticView<'a>, i: usize) -> Option<&'a str> {
    let n = &view.nodes()[i];
    let desc = n.a11y.more.as_deref()?.role_description.as_deref()?;
    if desc.trim().is_empty() {
        return None;
    }
    let resolved = role(view, i)?;
    if matches!(resolved, Role::GenericContainer) {
        return None;
    }
    let has_role = if n.role() == "group" {
        n.a11y.explicit_group || !matches!(resolved, Role::Group | Role::ScrollView)
    } else {
        n.input.is_some() || roles::spec(n.role()).is_some()
    };
    has_role.then_some(desc)
}

/// A hash of everything [`build_node`] and its text's lines and links read of node
/// `i`, besides its children and the text inside it ([`content_prints`]).
pub(super) fn print(view: SemanticView<'_>, i: usize, resolved_role: Role, w: &Walk, rels: &Relations<'_>) -> u64 {
    let nodes = view.nodes();
    let n = &nodes[i];
    let mut h = rustc_hash::FxHasher::default();
    (resolved_role as u8).hash(&mut h);
    n.role().hash(&mut h);
    n.key.hash(&mut h);
    n.label.hash(&mut h);
    n.help.hash(&mut h);
    n.help_cut.hash(&mut h);
    view.node_help_text(i).hash(&mut h);
    n.a11y.level.hash(&mut h);
    n.a11y.expanded.hash(&mut h);
    n.a11y.checked.hash(&mut h);
    view.node_disabled(i).hash(&mut h);
    view.has_image_menu(i).hash(&mut h);
    n.a11y.live.hash(&mut h);
    n.a11y.explicit_group.hash(&mut h);
    if let Some(m) = n.a11y.more.as_deref() {
        (&m.description, &m.value, &m.set, &m.shortcut, m.invalid, m.read_only, m.sorted, m.busy,
            m.row_count, m.column_count, m.row_index, m.column_index).hash(&mut h);
        (m.row_span, m.column_span).hash(&mut h);
        (&m.role_description, m.multiselectable, m.required, m.has_popup, m.orientation, m.auto_complete, m.current, m.list_start).hash(&mut h);
        [m.labelled_by.as_deref(), m.described_by.as_deref()].map(|k| k.and_then(|k| rels.keyed(view, i, k)).map(|j| words(view, j))).hash(&mut h);
        (m.proxy.clip, m.proxy.scroll_y.map(|v| v.map(f64::to_bits)), m.proxy.selected,
            m.proxy.actions, m.proxy.omit_bounds, m.proxy.modal, m.proxy.actions.is_some() && w.delegated_a11y).hash(&mut h);
        if let Some(r) = m.range { [r.value, r.min, r.max, r.step.unwrap_or(f64::NAN)].map(f64::to_bits).hash(&mut h); }
        m.controls.as_deref().and_then(|k| rels.related_target(view, i, k)).map(|j| nodes[j].id.0).hash(&mut h);
        m.owns.as_deref().and_then(|k| rels.related_target(view, i, k)).map(|j| nodes[j].id.0).hash(&mut h);
    }
    if n.owns_portal() && !n.is_secure() {
        for j in rels.portal_owned(view, i) {
            nodes[j].id.0.hash(&mut h);
        }
    }
    rels.active_descendant(view, i).map(|j| nodes[j].id.0).hash(&mut h);
    n.text_cut(view.scale()).hash(&mut h);
    let secure = n.is_secure();
    let long_field = text::uses_long_field(view, i);
    (secure, long_field).hash(&mut h);
    let long_key = long_field.then(|| {
        n.text_spec().and_then(|t| t.shape().map(|(_, k)| k))
            .or_else(|| n.text_layout().and_then(crate::text::TextLayout::content_key))
    }).flatten();
    if let Some(t) = n.text_spec() {
        if !secure {
            if let Some(pt) = t.positioned() {
                (
                    pt.id(),
                    pt.view_box_size().map(|[w, h]| [w.to_bits(), h.to_bits()]),
                    n.inset.map(f32::to_bits),
                ).hash(&mut h);
            } else {
                match long_key {
                    Some(k) => (k, t.display_str(n.input.as_deref()).len()).hash(&mut h),
                    None => {
                        t.display_str(n.input.as_deref()).hash(&mut h);
                        if t.cold.source.is_some() { t.source_text_for(n.input.as_deref()).hash(&mut h); }
                    }
                }
            }
        }
        (
            t.redacted,
            t.selectable,
            t.flags.has(crate::el::TextFlags::NO_LINK_MENU),
            t.cold.on_link.is_some(),
            t.cold.on_link_secondary.is_some(),
            !t.cold.links.is_empty() && view.ancestor_has_secondary_press(i),
            t.cold.links.len(),
        ).hash(&mut h);
        for l in &t.cold.links { (l.start, l.end, &l.id, &l.href, l.role, &l.label).hash(&mut h); }
        for p in &t.cold.pills {
            if let Some(b) = p.bare.as_deref().filter(|b| b.label.is_some()) { (p.start, p.end, b.replace.is_some(), &b.label, &b.help).hash(&mut h); }
        }
        if !secure {
            t.cold.uncopied.hash(&mut h);
            t.cold.source_uncopied.hash(&mut h);
            (&t.cold.a11y_replacements, &t.cold.source_a11y_replacements).hash(&mut h);
            t.cold.blocks.hash(&mut h);
            t.cold.soft_breaks.hash(&mut h);
            crate::text::mix_line_layouts(0, &t.cold.line_layouts).hash(&mut h);
        }
    }
    // A text's lines come from its layout and where it scrolled; a long field's drawn lines
    // live under `lines_box_id`, whose own fingerprint tracks its layout and scroll band.
    if !long_field && !secure {
        n.text_layout().map(crate::text::TextLayout::address).hash(&mut h);
    }
    if !secure {
        n.elided.map(|e| (e.head, e.tail, e.ellipsis_len)).hash(&mut h);
    }
    if let Some(input) = n.input.as_deref() {
        let e = &input.edit;
        if !secure {
            if long_key.is_none() || e.preedit().is_some() {
                if long_field {
                    // During IME composition on a long field, `t.display_str` owns the spliced text and
                    // `long_key` already hashed it; only hash `e.text.len()` + preedit metadata.
                    e.text.len().hash(&mut h);
                } else {
                    e.text.hash(&mut h);
                }
            }
            (e.anchor, e.focus, e.preedit().map(|p| (p.0.len(), p.1))).hash(&mut h);
            if e.has_concealed() { e.concealed().hash(&mut h); }
            if e.has_replacements() { e.replacements().hash(&mut h); }
            if !long_field {
                view.input_scroll(&n.path).map(f32::to_bits).hash(&mut h);
            }
        }
        (e.focused, &input.placeholder, input.single_line, input.access.is_some(), view.is_node_read_only(i)).hash(&mut h);
    }
    let handlers = n.handlers.get();
    (handlers.is_some_and(|h| h.on_press.is_some()), handlers.is_some_and(|h| h.on_secondary_press.is_some()),
        handlers.is_some_and(|h| h.modal.is_some()), view.is_scoped_modal(i), handlers.is_some_and(|h| h.has_primary())).hash(&mut h);
    if let Some(actions) = handlers.and_then(|h| h.custom_a11y_actions.as_deref()) {
        actions.len().hash(&mut h);
        for action in actions {
            (&action.id, &action.label).hash(&mut h);
        }
    } else {
        0usize.hash(&mut h);
    }
    (n.focus.selected, n.focus.step.is_some(), n.focus.set_value.is_some(), n.focus.default, n.focus.caret_browsing, n.focus.caret_row_stops, n.focus.opt_out, view.focus_group(i).is_some()).hash(&mut h);
    // Selection scope and group host: `Node::selection_group` is private to `runtime`, so hash
    // the host flag it decides (`is_caret_browsing_node`, the one thing in this print the flag
    // changes) alongside the scope that turns it off.
    (n.selection_off, view.is_caret_browsing_node(n)).hash(&mut h);
    if n.input.is_none() && view.is_caret_browsing_node(n) {
        text::caret_selection(view, i)
            .map(|s| (s.anchor.node.0, s.anchor.character_index, s.focus.node.0, s.focus.character_index))
            .hash(&mut h);
    }
    (view.allowed(i), view.can_focus(i), n.inert, w.delegated_a11y && roles::composite_item(resolved_role)).hash(&mut h);
    if let Some(st) = view.scroll_state(n.id).filter(|_| n.scroll.is_some()) {
        [st.offset.to_bits(), st.max.to_bits(), st.x.offset.to_bits(), st.x.max.to_bits()].hash(&mut h);
        [f64::from(st.drawn_x), st.drawn.y()].map(f64::to_bits).hash(&mut h);
        if w.clip.is_some() {
            view.content_to_window_f64(i, [f64::from(st.drawn_x), st.drawn.y()]).map(f64::to_bits).hash(&mut h);
        }
    }
    // Its box in its viewport's content space, which scrolling leaves alone.
    let r = rect(view.drawn()[i], w.shift);
    [r.x0, r.y0, r.x1, r.y1].map(f64::to_bits).hash(&mut h);
    w.hash_clip(&mut h);
    w.scrolled.hash(&mut h);
    view.scale().to_bits().hash(&mut h);
    view.drawn_scale().get(i).map(|v| v.to_bits()).hash(&mut h);
    (n.vis.pixels.is_some(), n.vis.surface.is_some()).hash(&mut h);
    // A grid's rows, each kept while unchanged.
    if let Some(g) = n.vis.grid.as_deref() {
        g.rows.iter().for_each(|row| (std::rc::Rc::as_ptr(row) as usize).hash(&mut h));
        g.caret.hash(&mut h);
    }
    h.finish()
}

/// Signature of a live region's spoken content and politeness (`Polite` or `Assertive`),
/// independent of layout geometry. `None` when the element is not an active live root.
pub(super) fn live_sig(view: SemanticView<'_>, i: usize, content_print: u64, rels: &Relations<'_>) -> Option<u64> {
    let n = &view.nodes()[i];
    let live = n.a11y.live.or_else(|| roles::default_live(n.role()))?;
    if live == crate::LiveRegion::Off { return None; }
    let mut h = rustc_hash::FxHasher::default();
    live.hash(&mut h);
    let secure = n.is_secure();
    secure.hash(&mut h);
    n.label.hash(&mut h);
    if let Some(m) = n.a11y.more.as_deref() {
        m.value.hash(&mut h);
        m.labelled_by.as_deref().and_then(|k| rels.keyed(view, i, k)).map(|j| words(view, j)).hash(&mut h);
        if let Some(r) = m.range { r.value.to_bits().hash(&mut h); }
    }
    if !secure {
        if let Some(input) = n.input.as_deref() {
            input.edit.text.hash(&mut h);
        } else if let Some(t) = n.text_spec() {
            text::spoken_text(t).hash(&mut h);
        }
    }
    content_print.hash(&mut h);
    Some(h.finish())
}

/// Per node, a hash of the text its name could be taken from ([`content_name`]): its
/// own text or label, and its descendants', folded bottom-up. Zero for nodes whose role
/// doesn't read it.
pub(super) fn content_prints(view: SemanticView<'_>) -> Vec<u64> {
    let nodes = view.nodes();
    let mut sub = vec![0u64; nodes.len()];
    for j in (0..nodes.len()).rev() {
        let n = &nodes[j];
        sub[j] = mix(sub[j], tree::own_content_print(n));
        if let Some(p) = n.parent() { sub[p] = mix(sub[p], sub[j]); }
    }
    sub
}

/// Node `i` as an AccessKit node of `resolved_role`, without its children.
pub(super) fn build_node(view: SemanticView<'_>, i: usize, resolved_role: Role, w: &Walk, rels: &Relations<'_>) -> AkNode {
    let nodes = view.nodes();
    let n = &nodes[i];
    let handlers = n.handlers.get();
    let input = n.input.as_deref();
    let secure = n.is_secure();
    let text_spec = n.text_spec().filter(|_| input.is_none());
    let scroll = view.scroll_state(n.id).filter(|_| n.scroll.is_some());
    let modal = handlers.is_some_and(|h| h.modal.is_some());
    let focusable = view.can_focus(i);
    let mut node = AkNode::new(resolved_role);
    // Disabled is what the app says (or an inert subtree); an element that only contains an
    // open modal isn't. Actions go only where input may.
    let enabled = !view.node_disabled(i) && !n.inert;
    let actionable = enabled && view.allowed(i);
    if let Some(key) = n.key.as_deref() { node.set_author_id(key); }
    let more = n.a11y.more.as_deref();
    // `El::labelled_by` and `El::described_by` read the words of the element they name, so
    // the relation holds wherever that element is, in or out of the tree sent.
    let related = |k: Option<&str>| k.and_then(|k| rels.keyed(view, i, k)).map(|j| words(view, j)).filter(|w| !w.is_empty());
    let labelled = related(more.and_then(|m| m.labelled_by.as_deref()));
    let label = n.label.as_deref().filter(|l| !l.trim().is_empty()).or(labelled.as_deref());
    if let Some(label) = label { node.set_label(label); }
    let spoken = text_spec.filter(|_| !secure).map(text::spoken_text);
    let spoken_non_blank = spoken.as_deref().filter(|s| !s.trim().is_empty());
    // A secret's text never reaches the tree; its label must describe it instead.
    match (spoken.as_deref(), resolved_role) {
        (Some(s), Role::Label) => node.set_value(s),
        (Some(s), _) if label.is_none() => node.set_label(s),
        _ => {}
    }
    let cname = (label.is_none()
        && text_spec.is_none()
        && (roles::named_from_content(resolved_role) || roles::named_by_accesskit(resolved_role)))
        .then(|| content_name(view, i))
        .filter(|s| !s.is_empty());
    // A list item nothing lands on (a document's list) is read through its children, as ARIA
    // names a listitem from its author alone: named from them too, a reader hears each item
    // twice. One that takes focus or is the selected one (a sidebar's row) is named.
    let read_through = resolved_role == Role::ListItem && !focusable && !n.focus.selected;
    if let Some(named) = cname.as_deref().filter(|_| roles::named_from_content(resolved_role) && !read_through) {
        node.set_label(named);
    }
    let name = label.or(spoken_non_blank).or(cname.as_deref());
    // Following HTML's `title` / AccName 1.2: an element with no accessible name yet takes
    // its non-blank tooltip (unless truncation-only) as its name instead of its description.
    let help_as_name = if name.is_none() {
        if let Some(w_help) = help_name(view, i) {
            node.set_label(w_help.as_ref());
            true
        } else {
            false
        }
    } else {
        false
    };
    let described = related(more.and_then(|m| m.described_by.as_deref()));
    // A tooltip describes the element unless it already supplied its name, only repeats its
    // name, or shows only while the text is cut short and it isn't.
    let help = (!help_as_name).then(|| help_description(view, i, name)).flatten();
    match more.and_then(|m| m.description.as_deref()).or(described.as_deref()).or(help.as_deref()) {
        Some(d) if !d.is_empty() => node.set_description(d),
        _ => {}
    }
    if let Some(rd) = role_description(view, i) { node.set_role_description(rd); }
    if let Some(m) = more {
        if m.invalid { node.set_invalid(accesskit::Invalid::True); }
        if m.read_only { node.set_read_only(); }
        match m.sorted {
            Some(true) => node.set_sort_direction(accesskit::SortDirection::Ascending),
            Some(false) => node.set_sort_direction(accesskit::SortDirection::Descending),
            None => {}
        }
        if m.busy { node.set_busy(); }
        if m.multiselectable { node.set_multiselectable(); }
        if m.required { node.set_required(); }
        if let Some(hp) = m.has_popup {
            node.set_has_popup(match hp {
                crate::HasPopup::Menu => accesskit::HasPopup::Menu,
                crate::HasPopup::Listbox => accesskit::HasPopup::Listbox,
                crate::HasPopup::Tree => accesskit::HasPopup::Tree,
                crate::HasPopup::Grid => accesskit::HasPopup::Grid,
                crate::HasPopup::Dialog => accesskit::HasPopup::Dialog,
            });
        }
        if let Some(o) = m.orientation {
            node.set_orientation(match o {
                crate::Orientation::Horizontal => accesskit::Orientation::Horizontal,
                crate::Orientation::Vertical => accesskit::Orientation::Vertical,
            });
        }
        if let Some(ac) = m.auto_complete {
            node.set_auto_complete(match ac {
                crate::AutoComplete::Inline => accesskit::AutoComplete::Inline,
                crate::AutoComplete::List => accesskit::AutoComplete::List,
                crate::AutoComplete::Both => accesskit::AutoComplete::Both,
            });
        }
        if let Some(cur) = m.current {
            node.set_aria_current(match cur {
                crate::Current::Page => accesskit::AriaCurrent::Page,
                crate::Current::Step => accesskit::AriaCurrent::Step,
                crate::Current::Location => accesskit::AriaCurrent::Location,
                crate::Current::Date => accesskit::AriaCurrent::Date,
                crate::Current::Time => accesskit::AriaCurrent::Time,
                crate::Current::True => accesskit::AriaCurrent::True,
            });
        }
        if let Some(j) = m.controls.as_deref().and_then(|k| rels.related_target(view, i, k)) {
            node.set_controls(vec![element_id(nodes[j].id)]);
        }
    }
    {
        let mut owns = Vec::new();
        if let Some(j) = more.and_then(|m| m.owns.as_deref()).and_then(|k| rels.related_target(view, i, k)) {
            owns.push(element_id(nodes[j].id));
        }
        if n.owns_portal() && !n.is_secure() {
            for j in rels.portal_owned(view, i) {
                let id = element_id(nodes[j].id);
                if !owns.contains(&id) { owns.push(id); }
            }
        }
        if !owns.is_empty() { node.set_owns(owns); }
    }
    if let Some(v) = more.and_then(|m| m.value.as_deref()) { node.set_value(v); }
    if let Some(r) = more.and_then(|m| m.range) {
        if r.value.is_finite() { node.set_numeric_value(r.value); }
        node.set_min_numeric_value(r.min);
        node.set_max_numeric_value(r.max);
        if let Some(step) = r.step { node.set_numeric_value_step(step); }
    }
    if let Some(keys) = more.and_then(|m| m.shortcut.as_deref()) { node.set_keyboard_shortcut(keys); }
    if let Some((pos, _)) = more.and_then(|m| m.set) { node.set_position_in_set(pos.saturating_sub(1)); }
    if let Some(m) = more {
        if let Some(rows) = m.row_count { node.set_row_count(rows); }
        if let Some(cols) = m.column_count { node.set_column_count(cols); }
        if let Some(r) = m.row_index { node.set_row_index(r.saturating_sub(1)); }
        if let Some(c) = m.column_index { node.set_column_index(c.saturating_sub(1)); }
        if let Some(r) = m.row_span { node.set_row_span(r); }
        if let Some(c) = m.column_span { node.set_column_span(c); }
    }
    if let Some(level) = n.a11y.level { node.set_level(level.saturating_sub(1) as usize); }
    if let Some(open) = n.a11y.expanded { node.set_expanded(open); }
    let checked = n.a11y.checked.or_else(|| (resolved_role == Role::RadioButton).then(|| if n.focus.selected { Checked::True } else { Checked::False }));
    // An item of a group reports whether it's the selected one; elsewhere only a selected
    // item says so (a tree whose container keeps focus). `El::a11y_selected` overrides both
    // without changing focus groups, and also reaches buttons.
    let selectable = roles::selectable_item(resolved_role);
    let mut selected = more.and_then(|m| m.proxy.selected)
        .filter(|_| selectable || matches!(resolved_role, Role::Button | Role::DefaultButton))
        .or_else(|| (selectable && (n.focus.selected || view.focus_group(i).is_some())).then_some(n.focus.selected));
    if let Some(c) = checked {
        if roles::checked_as_selected(resolved_role) {
            selected = Some(c == Checked::True);
        } else {
            node.set_toggled(match c { Checked::False => Toggled::False, Checked::True => Toggled::True, Checked::Mixed => Toggled::Mixed });
        }
    }
    if let Some(sel) = selected { node.set_selected(sel); }
    let live = n.a11y.live.or_else(|| roles::default_live(n.role()));
    match live {
        Some(crate::LiveRegion::Polite | crate::LiveRegion::Assertive)
            if tree::live_muted(view, element_id(n.id)) => node.set_live(Live::Off),
        Some(crate::LiveRegion::Polite) => node.set_live(Live::Polite),
        Some(crate::LiveRegion::Assertive) => node.set_live(Live::Assertive),
        Some(crate::LiveRegion::Off) => node.set_live(Live::Off),
        None => {}
    }
    // Per WAI-ARIA 1.2 and Chromium Blink (`AXObject::IsModal`), only `dialog` and
    // `alertdialog` carry the modal state; popup widgets (`menu`, `listbox`, `tree`,
    // `grid`, `treegrid`) do not. `El::a11y_modal` marks a caller-owned modal outright.
    if (modal && !view.is_scoped_modal(i) && matches!(resolved_role, Role::Dialog | Role::AlertDialog))
        || more.is_some_and(|m| m.proxy.modal)
    {
        node.set_modal();
    }
    if !enabled { node.set_disabled(); }
    // Bounds: a scroll viewport's own box sits in the space its offset moves.
    let mut shift = w.shift;
    if let Some(st) = scroll {
        let [x, y] = view.content_to_window_f64(i, [f64::from(st.drawn_x), st.drawn.y()]);
        shift = [shift[0] + x, shift[1] + y];
        node.set_transform(Affine::translate((-x, -y)));
        if st.x.max > 0.0 {
            node.set_scroll_x(st.x.offset);
            node.set_scroll_x_min(0.0);
            node.set_scroll_x_max(st.x.max);
        }
    }
    if scroll.is_some() || more.is_some_and(|m| m.proxy.clip) { node.set_clips_children(); }
    if let Some([offset, min, max]) = scroll.map(|st| [st.offset, 0.0, st.max.max(0.0)])
        .or_else(|| more.and_then(|m| m.proxy.scroll_y))
    {
        node.set_scroll_y(offset);
        node.set_scroll_y_min(min);
        node.set_scroll_y_max(max);
    }
    if !more.is_some_and(|m| m.proxy.omit_bounds)
        && let Some(bounds) = w.clip_bounds(rect(view.drawn()[i], shift), shift)
    {
        node.set_bounds(bounds);
    }
    if let Some(j) = rels.active_descendant(view, i) { node.set_active_descendant(element_id(nodes[j].id)); }
    if let Some(input) = input {
        text::input_props(view, i, input, &mut node);
    } else if view.is_caret_browsing_node(n) {
        node.set_read_only();
        if !secure && let Some(sel) = text::caret_selection(view, i) {
            node.set_text_selection(sel);
        }
    }
    // `El::a11y_actions` replaces every default action; `El::a11y_action` custom actions stay.
    if let Some(bits) = more.and_then(|m| m.proxy.actions) {
        if actionable {
            if w.delegated_a11y {
                for (action, on) in super::actions::EXPLICIT.into_iter().zip(bits) {
                    if on { node.add_action(action); }
                }
            }
            super::actions::push_custom_actions(handlers, &mut node);
        }
        return node;
    }
    // A disabled-but-focusable control (`El::aria_disabled`) can still take assistive focus
    // while activation actions stay gated behind `actionable`.
    if focusable && !n.inert && view.allowed(i) { node.add_action(Ak::Focus); }
    // What a pointer or keyboard user can do to it, routed to the same handlers.
    if actionable {
        if handlers.is_some_and(|h| h.on_press.is_some()) || input.is_some() || (w.delegated_a11y && roles::composite_item(resolved_role)) { node.add_action(Ak::Click); }
        if handlers.is_some_and(|h| h.on_secondary_press.is_some()) || view.has_image_menu(i) { node.add_action(Ak::ShowContextMenu); }
        super::actions::push_custom_actions(handlers, &mut node);
        if n.a11y.expanded.is_some() && handlers.is_some_and(|h| h.on_press.is_some()) {
            node.add_action(if n.a11y.expanded == Some(true) { Ak::Collapse } else { Ak::Expand });
        }
        if n.focus.step.is_some() {
            node.add_action(Ak::Increment);
            node.add_action(Ak::Decrement);
            if more.and_then(|m| m.range).is_some_and(|r| r.usable_step().is_some()) { node.add_action(Ak::SetValue); }
        }
        if n.focus.set_value.is_some() && more.and_then(|m| m.range).is_none_or(|r| r.usable_bounds().is_some()) {
            node.add_action(Ak::SetValue);
        }
        if input.is_some_and(|inp| inp.access.is_some()) {
            if !view.is_node_read_only(i) {
                node.add_action(Ak::SetValue);
                node.add_action(Ak::ReplaceSelectedText);
            }
            if !secure { node.add_action(Ak::SetTextSelection); }
        } else if view.is_caret_browsing_node(n) && !secure {
            node.add_action(Ak::SetTextSelection);
        }
        if scroll.is_some() {
            node.add_action(Ak::ScrollUp);
            node.add_action(Ak::ScrollDown);
            node.add_action(Ak::SetScrollOffset);
            if scroll.is_some_and(|st| st.x.max > 0.0) {
                node.add_action(Ak::ScrollLeft);
                node.add_action(Ak::ScrollRight);
            }
        }
    }
    if w.scrolled && view.allowed(i) { node.add_action(Ak::ScrollIntoView); }
    node
}

/// The element node `i`'s `El::active_descendant` names, if it is in the tree.
pub(crate) fn active_descendant(view: SemanticView<'_>, i: usize) -> Option<usize> {
    let nodes = view.nodes();
    let Some(key) = nodes[i].a11y.more.as_deref().and_then(|m| m.active.as_deref()) else {
        return text::caret_active_descendant(view, i);
    };
    // Its own rows first: a row id may also key something elsewhere.
    let inside = |j: &usize| std::iter::successors(nodes[*j].parent(), |&p| nodes[p].parent()).any(|p| p == i);
    let own = (i + 1..nodes.len())
        .take_while(inside)
        .find(|&j| nodes[j].named(key) && !view.subtree_exiting(j));
    own.or_else(|| view.live_named(key))
}

/// The live, accessible element node `i`'s `El::controls` or `El::owns` names: nearest
/// scope first (own subtree, then enclosing ancestors), falling back to root-attached
/// overlays and keyed paths via `live_named`. Never resolves to `i` itself or to a node
/// omitted from the accessibility tree.
#[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
pub(crate) fn related_target(view: SemanticView<'_>, i: usize, key: &str) -> Option<usize> {
    if key.is_empty() { return None; }
    let nodes = view.nodes();
    let usable = |j: usize| j != i && !view.subtree_exiting(j) && in_tree(view, j);
    let mut scope = Some(i);
    while let Some(s) = scope {
        let inside = |j: &usize| std::iter::successors(nodes[*j].parent(), |&p| nodes[p].parent()).any(|p| p == s);
        if let Some(j) = (s + 1..nodes.len())
            .take_while(inside)
            .find(|&j| nodes[j].named(key) && usable(j))
        {
            return Some(j);
        }
        scope = nodes[s].parent();
    }
    view.live_named(key).filter(|&j| usable(j))
}

/// Live, accessible node indices representing [`El::portal`](crate::El::portal) surfaces owned
/// by node `i` (used by the web accessibility mirror to emit `aria-owns`).
#[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
pub(crate) fn portal_owned(view: SemanticView<'_>, i: usize) -> Vec<usize> {
    Relations::lazy().portal_owned(view, i)
}

/// Whether modal node `i` is an anchored or portaled popup widget (`menu`, `listbox`, `tree`,
/// `grid`, or `treegrid`) that keeps its trigger readable in the accessibility tree.
fn is_anchored_popup_modal(view: SemanticView<'_>, i: usize) -> bool {
    (view.has_anchor(i) || view.enclosing_portal_owner_index(i).is_some())
        && role(view, i).is_some_and(roles::popup_modal)
}

/// Accessibility visibility mask while an `El::modal` is active, or `None` when no modal
/// is open. Modal dialogs keep only their members and ancestors; anchored popup modals
/// (`menu`, `listbox`, `tree`, `grid`, `treegrid`) also keep their anchor trigger subtree
/// and any enclosing outer modal readable (inert to actions).
pub(crate) fn modal_mask(view: SemanticView<'_>) -> Option<A11yModalMask> {
    let modals = view.active_modals();
    if modals.is_empty() { return None; }
    let nodes = view.nodes();
    let n_nodes = nodes.len();
    let mut included = (0..n_nodes).map(|i| view.modal_member(i)).collect::<Vec<_>>();
    let mut outer_modal = vec![false; n_nodes];
    let mut queue: Vec<usize> = modals.into_iter()
        .filter(|&i| is_anchored_popup_modal(view, i))
        .collect();
    if !queue.is_empty() {
        let mut followed = vec![false; n_nodes];
        let mut steps = 0usize;
        while let Some(overlay) = queue.pop() {
            if followed[overlay] || steps >= crate::runtime::anchor::MAX_ANCHOR_CHAIN {
                continue;
            }
            followed[overlay] = true;
            steps += 1;
            let Some(anchor) = view.anchor_of(overlay).or_else(|| view.enclosing_portal_owner_index(overlay)) else { continue };
            let end = view.subtree_end(anchor);
            for slot in &mut included[anchor..end] { *slot = true; }
            let mut p = nodes[anchor].parent();
            while let Some(a) = p {
                let an = &nodes[a];
                let is_modal = an.handlers.get().is_some_and(|h| h.modal.is_some());
                if is_modal && !view.modal_member(a) { outer_modal[a] = true; }
                if (view.has_anchor(a) || an.portal_meta().is_some())
                    && !followed[a]
                    && (!is_modal || is_anchored_popup_modal(view, a))
                {
                    queue.push(a);
                }
                p = an.parent();
            }
        }
    }
    let mut ancestor = vec![false; n_nodes];
    for (i, &inc) in included.iter().enumerate() {
        if !inc { continue; }
        let mut p = nodes[i].parent();
        while let Some(j) = p.filter(|&j| !ancestor[j]) {
            ancestor[j] = true;
            p = nodes[j].parent();
        }
    }
    Some(A11yModalMask { included, outer_modal, ancestor })
}

/// Whether node `j` and its ancestors pass non-modal accessibility visibility checks.
pub(super) fn in_tree_visible(view: SemanticView<'_>, j: usize) -> bool {
    let nodes = view.nodes();
    let n = &nodes[j];
    if n.is_moved_stub() || n.a11y.hidden || n.hidden || n.vis.opacity <= 0.01 || view.is_exiting(n.id) || !view.scene_contains(n.id) {
        return false;
    }
    let mut p = n.parent();
    while let Some(a) = p {
        let an = &nodes[a];
        if an.is_moved_stub() || an.a11y.hidden || an.hidden || an.vis.opacity <= 0.01 || an.is_secure() || view.is_exiting(an.id) || !view.scene_contains(an.id) {
            return false;
        }
        p = an.parent();
    }
    true
}

/// Whether node `j` appears in the accessibility tree (not hidden, exiting, unmounted,
/// transparent, inside a secure ancestor, occluded by a modal, or role-omitted).
pub(super) fn in_tree(view: SemanticView<'_>, j: usize) -> bool {
    if !in_tree_visible(view, j) { return false; }
    if view.active_modal().is_some()
        && !view.modal_member(j)
        && !modal_mask(view).is_some_and(|m| m.visible(j))
    {
        return false;
    }
    role(view, j).is_some()
}

/// Debug builds: warns once per site about a control a screen reader would say only by its
/// role ("button", "edit"): focusable, shown, and named by nothing (no `El::label`, no
/// `El::labelled_by` that finds words, no text of its own or, for a role named from its
/// content, inside it; a text field's placeholder isn't a name). Runs after a commit, every
/// sixteenth, so it costs a debug build little and a release build nothing.
/// `RUNE_A11Y_WARN=0` silences it.
#[cfg(debug_assertions)]
pub(crate) fn warn_nameless(view: SemanticView<'_>) {
    use std::{collections::HashSet, sync::{Mutex, OnceLock}};
    static ON: OnceLock<bool> = OnceLock::new();
    static WARNED: Mutex<Option<HashSet<String>>> = Mutex::new(None);
    if !*ON.get_or_init(|| std::env::var_os("RUNE_A11Y_WARN").is_none_or(|v| v != "0")) { return; }
    let rels = Relations::lazy();
    let nodes = view.nodes();
    for (i, n) in nodes.iter().enumerate() {
        let field = n.input.is_some();
        if n.path.is_empty() || n.a11y.hidden || n.hidden || n.inert || !(field || roles::warn_nameless(n.role())) || !view.can_focus(i) { continue; }
        if n.label.as_deref().is_some_and(|l| !l.trim().is_empty()) { continue; }
        let more = n.a11y.more.as_deref();
        if more.and_then(|m| m.labelled_by.as_deref()).and_then(|k| rels.keyed(view, i, k)).is_some_and(|j| !words(view, j).is_empty()) { continue; }
        if !field && (n.text_spec().is_some_and(|t| !text::spoken_text(t).trim().is_empty()) || !content_name(view, i).is_empty()) { continue; }
        if help_name(view, i).is_some() { continue; }
        let site: String = n.path.chars().map(|c| if c.is_ascii_digit() { '#' } else { c }).collect();
        if !WARNED.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_default().insert(site) { continue; }
        let what = if field { "text field" } else { n.role() };
        eprintln!("rune: a focusable {what} has no name a screen reader can say (give it El::label or El::labelled_by): {} (debug builds only; RUNE_A11Y_WARN=0 silences)", n.path);
    }
}

/// The element keyed `key` nearest node `i`, which isn't leaving: the first inside its
/// parent, else inside its grandparent, and so on out, as a component's own `"title"` is
/// the one a control inside it means. What `El::labelled_by` and `El::described_by` name.
#[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
pub(crate) fn keyed(view: SemanticView<'_>, i: usize, key: &str) -> Option<usize> {
    let nodes = view.nodes();
    let mut scope = nodes[i].parent();
    while let Some(s) = scope {
        let inside = |j: &usize| std::iter::successors(nodes[*j].parent(), |&p| nodes[p].parent()).any(|p| p == s);
        if let Some(j) = (s + 1..nodes.len())
            .take_while(inside)
            .find(|&j| j != i && nodes[j].named(key) && !nodes[j].hidden && !view.subtree_exiting(j))
        {
            return Some(j);
        }
        scope = nodes[s].parent();
    }
    None
}

/// Node `j`'s words as a name: its label, else its text, else the text inside it.
pub(crate) fn words(view: SemanticView<'_>, j: usize) -> String {
    let n = &view.nodes()[j];
    if n.is_secure() { return String::new(); }
    n.label.as_deref().filter(|l| !l.trim().is_empty()).map(str::to_owned)
        .or_else(|| n.text_spec().filter(|_| n.input.is_none()).map(|t| text::spoken_text(t).trim().to_owned()))
        .unwrap_or_else(|| content_name(view, j))
}

/// Tooltip words that can serve as node `i`'s fallback accessible name (HTML `title` /
/// AccName 1.2): non-blank `help_words(help)` when `help_cut` is not set.
pub(crate) fn help_name<'a>(view: SemanticView<'a>, i: usize) -> Option<std::borrow::Cow<'a, str>> {
    let n = &view.nodes()[i];
    if n.help_cut { return None; }
    let w_help = crate::el::help_words(n.help.as_deref()?);
    (!w_help.trim().is_empty()).then_some(w_help)
}

/// Tooltip words that describe node `i`, omitted when blank, truncation-only while not
/// cut, or starting with the element's accessible `name`.
pub(crate) fn help_description<'a>(view: SemanticView<'a>, i: usize, name: Option<&str>) -> Option<std::borrow::Cow<'a, str>> {
    let w_help = crate::el::help_words(view.node_help_text(i)?);
    let trimmed = w_help.trim();
    if trimmed.is_empty() || name.is_some_and(|name| trimmed.starts_with(name.trim())) {
        return None;
    }
    Some(w_help)
}

/// The text inside node `i`, labels first, for a role a reader names from its content.
pub(super) fn content_name(view: SemanticView<'_>, i: usize) -> String {
    let nodes = view.nodes();
    let mut out = String::new();
    let mut j = i + 1;
    let mut skip: Option<usize> = None;
    // Its subtree is contiguous: a node after it is inside it while its parent is.
    let mut inside = vec![i];
    while j < nodes.len() {
        let Some(p) = nodes[j].parent() else { break };
        while inside.last().is_some_and(|&a| a != p) { inside.pop(); }
        if inside.is_empty() { break; }
        inside.push(j);
        let n = &nodes[j];
        if skip.is_some_and(|s| inside.contains(&s)) { j += 1; continue; }
        skip = None;
        if n.a11y.hidden || n.role() == "list-marker" || n.vis.opacity <= 0.01 || n.is_secure() {
            skip = Some(j);
        } else if let Some(l) = n.label.as_deref().filter(|l| !l.trim().is_empty()) {
            push_words(&mut out, l);
            skip = Some(j);
        } else if let Some(t) = n.text_spec().filter(|_| n.input.is_none()) {
            push_words(&mut out, &text::spoken_text(t));
        }
        if out.len() >= NAME_MAX { break; }
        j += 1;
    }
    out
}

fn push_words(out: &mut String, text: &str) {
    let text = text.trim();
    if text.is_empty() { return; }
    if !out.is_empty() { out.push(' '); }
    let room = NAME_MAX.saturating_sub(out.len());
    let mut end = text.len().min(room);
    while !text.is_char_boundary(end) { end -= 1; }
    out.push_str(&text[..end]);
}
