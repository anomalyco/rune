//! One element as an AccessKit node: its role, name, value, states, actions and bounds, and
//! the fingerprint of everything those read, which tells an update whether to build it again.

#![cfg_attr(not(feature = "text-edit"), allow(dead_code))]

use std::borrow::Cow;
use std::hash::{Hash, Hasher};

use rune_a11y::{
    Action as Ak, Affine, AriaCurrent as AkCurrent, AutoComplete as AkAuto, HasPopup as AkPopup,
    Live, Node as AkNode, Orientation as AkOrient, Role, Toggled,
};

use super::key_index::Relations;
use super::roles::{self, RoleCtx};
use super::text;
use super::tree::{self, Walk, WalkFlags, element_id, mix, rect};
use crate::el::Checked;
use crate::runtime::Node;
use crate::runtime::semantic::SemanticView;
use crate::{AutoComplete, Current, HasPopup, Orientation};

#[doc(hidden)] pub mod relations;

#[doc(hidden)] pub use relations::{
    A11yModalMask, active_descendant, help_description, help_name, keyed, modal_mask, portal_owned,
    related_target, words,
};
#[cfg(debug_assertions)]
#[doc(hidden)] pub use relations::warn_nameless;
#[doc(hidden)] pub use relations::in_tree_visible;
#[doc(hidden)] pub use relations::{content_name, in_tree};

/// Explicit author accessible name: `El::label`, else the words of `El::labelled_by`.
#[doc(hidden)] pub fn acc_author_name<'a>(n: &'a Node, lookup: impl FnOnce(&str) -> Option<String>) -> Option<Cow<'a, str>> {
    n.label.as_deref().filter(|l| !l.trim().is_empty()).map(Cow::Borrowed).or_else(|| {
        let key = n.a11y.more.as_deref()?.labelled_by.as_deref()?;
        lookup(key).filter(|w| !w.trim().is_empty()).map(Cow::Owned)
    })
}

/// WAI-ARIA AccName 1.2 accessible-name cascade shared by AccessKit and the web DOM mirror:
/// explicit `author`, else non-blank `content`, else non-truncation `El::help` tooltip.
#[doc(hidden)] pub fn resolve_acc_name<'a, 'b>(
    view: SemanticView<'a>, i: usize, author: Option<Cow<'b, str>>, content: Option<Cow<'b, str>>,
) -> (Option<Cow<'b, str>>, bool) where 'a: 'b {
    if let Some(name) = author.or_else(|| content.filter(|s| !s.trim().is_empty())) { return (Some(name), false); }
    match help_name(view, i) { Some(w_help) => (Some(w_help), true), None => (None, false) }
}

/// Computed accessible name for node `i`, matching what AccessKit exposes (`El::label`,
/// `El::labelled_by`, spoken text, descendant content for content-named roles, or
/// non-truncation `El::help` fallback). Returns `None` for secure nodes and their
/// descendants.
#[doc(hidden)] pub fn accessible_name(
    view: SemanticView<'_>,
    i: usize,
    rels: &Relations<'_>,
) -> Option<String> {
    if view.node_is_secure(i) {
        return None;
    }
    let n = view.get_node(i)?;
    let input = n.input.as_deref();
    let text_spec = n.text_spec().filter(|_| input.is_none());
    let resolved_role = role(view, i);
    let lookup_words = |k: &str| rels.keyed(view, i, k).map(|j| words(view, j));
    let author = acc_author_name(n, &lookup_words);
    let has_author = author.is_some();
    let spoken = text_spec.map(text::spoken_text);
    let spoken_non_blank = spoken.as_deref().filter(|s| !s.trim().is_empty());
    let named_from_children = resolved_role
        .is_some_and(|r| roles::named_from_content(r) || roles::named_by_bridge(r));
    let cname = (!has_author && text_spec.is_none() && named_from_children)
        .then(|| content_name(view, i))
        .filter(|s| !s.is_empty());
    let read_through =
        resolved_role == Some(Role::ListItem) && !view.can_focus(i) && !n.focus.selected;
    let (acc_name, help_as_name) = resolve_acc_name(
        view,
        i,
        author,
        spoken_non_blank.or(cname.as_deref()).map(Cow::Borrowed),
    );
    if read_through && !has_author && !help_as_name {
        return None;
    }
    acc_name.map(Cow::into_owned)
}

/// Computed accessible name for an inline text link (`El::link`), matching AccessKit
/// (`a11y/text.rs`): explicit `Link::label` as-is (including blank labels), else the spoken slice,
/// never falling back to `Link::help`. Returns `None` for redacted text.
#[doc(hidden)] pub fn inline_link_accessible_name(
    spec: &crate::el::TextSpec,
    input: Option<&crate::el::InputSpec>,
    link: &crate::text::Link,
) -> Option<String> {
    if spec.redacted {
        return None;
    }
    Some(match link.label.as_deref() {
        Some(label) => label.to_owned(),
        None => text::spoken_slice_with(spec, input, link.start, link.end).into_owned(),
    })
}

/// WAI-ARIA AccName 1.2 accessible-description cascade shared by AccessKit and the web DOM mirror:
/// `El::description`, else `El::described_by` target words, else `El::help` when `!help_as_name`.
#[doc(hidden)] pub fn resolve_acc_description<'a>(
    n: &'a Node, name: Option<&str>, help_as_name: bool,
    lookup: impl FnOnce(&str) -> Option<String>,
    help_desc: impl FnOnce(Option<&str>) -> Option<Cow<'a, str>>,
    trim_desc: bool,
) -> Option<Cow<'a, str>> {
    let more = n.a11y.more.as_deref();
    if let Some(desc) = more.and_then(|m| m.description.as_deref()) {
        let empty = if trim_desc { desc.trim().is_empty() } else { desc.is_empty() };
        return (!empty).then_some(Cow::Borrowed(desc));
    }
    if let Some(w) = more.and_then(|m| m.described_by.as_deref()).and_then(lookup).filter(|w| !w.trim().is_empty()) {
        return Some(Cow::Owned(w));
    }
    if help_as_name { return None; }
    help_desc(name).filter(|d| !d.is_empty())
}

/// Node `i`'s role in the tree, or `None` when it joins its parent.
#[doc(hidden)] pub fn role(view: SemanticView<'_>, i: usize) -> Option<Role> {
    let n = view.node(i);
    let text_spec = n.text_spec().filter(|_| n.input.is_none());
    let has_text = text_spec.is_some_and(|t| !text::spoken_text(t).trim().is_empty() || t.redacted);
    role_with_text(view, i, has_text, None)
}

/// `O(1)` role resolution without reading text content: agrees identically with [`role`] for
/// every non-text container and for every `roles::leaf_control` check.
#[cfg_attr(not(any(test, feature = "test-helpers")), allow(dead_code))]
#[inline]
#[doc(hidden)] pub fn role_without_text(view: SemanticView<'_>, i: usize) -> Option<Role> {
    role_with_text(view, i, false, None)
}

/// Like [`role_without_text`], using a caller-supplied `can_focus_here` precomputed top-down
/// during Step 1 to avoid walking ancestors via `view.can_focus(i)`.
#[inline]
#[doc(hidden)] pub fn role_without_text_s1(
    view: SemanticView<'_>,
    i: usize,
    can_focus_here: bool,
) -> Option<Role> {
    role_with_text(view, i, false, Some(can_focus_here))
}

fn role_with_text(
    view: SemanticView<'_>,
    i: usize,
    has_text: bool,
    can_focus_override: Option<bool>,
) -> Option<Role> {
    let n = view.node(i);
    let handlers = n.handlers.get();
    let input = n.input.as_deref();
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
        has_text,
        image: n.vis.pixels.is_some() || n.vis.has_surface(),
    };
    // A control the keyboard reaches, declares custom accessibility actions, is an explicit
    // `role("group")` with a role description, or clips/scrolls as an AccessKit proxy viewport
    // (`El::a11y_clip`, `El::a11y_scroll_y`) always enters the tree.
    let has_custom_actions = handlers.is_some_and(|h| h.custom_a11y_actions.as_deref().is_some_and(|a| !a.is_empty()));
    roles::map(n.role(), &cx).or_else(|| {
        let more = n.a11y.more.as_deref();
        let explicit_group_rd = n.role() == "group"
            && n.explicit_group()
            && more.and_then(|m| m.role_description.as_deref()).is_some_and(|s| !s.trim().is_empty());
        let viewport = n.role() == "group" && more.is_some_and(|m| m.proxy.clip || m.proxy.scroll_y.is_some());
        let can_focus = can_focus_override.unwrap_or_else(|| view.can_focus(i));
        (input.is_some() || can_focus || explicit_group_rd || has_custom_actions || viewport || n.native_view.is_some()).then_some(Role::Group)
    })
}

/// Node `i`'s effective role description (`El::role_description` / `El::role_description_static`),
/// or `None` when unset, empty/whitespace-only, or the element has no valid accessible role
/// (WAI-ARIA 1.2 `aria-roledescription`).
#[doc(hidden)] pub fn role_description<'a>(view: SemanticView<'a>, i: usize) -> Option<&'a str> {
    let n = view.node(i);
    let desc = n.a11y.more.as_deref()?.role_description.as_deref()?;
    if desc.trim().is_empty() {
        return None;
    }
    let resolved = role(view, i)?;
    if matches!(resolved, Role::GenericContainer) {
        return None;
    }
    let has_role = if n.role() == "group" {
        n.explicit_group() || !matches!(resolved, Role::Group | Role::ScrollView)
    } else {
        n.input.is_some() || roles::index(n.role()).is_some()
    };
    has_role.then_some(desc)
}

/// Hashes a terminal grid's row pointers and caret cell for accessibility node change tracking.
#[doc(hidden)] pub fn hash_grid_node(g: &crate::el::grid::Grid, h: &mut rune_core::fx::FxHasher) {
    g.rows.iter().for_each(|row| (std::rc::Rc::as_ptr(row) as usize).hash(h));
    g.caret.hash(h);
}

/// Hashes everything [`build_node`] and its text/grid sub-nodes read of node `i` (besides its
/// children and [`content_prints`]), paired with a narrower `text_sub_print` covering only the
/// inputs read by [`text::text_nodes`] (`0` when `i` has no reusable non-`lines_box` sub-nodes).
#[doc(hidden)] pub fn print_with_sub(view: SemanticView<'_>, i: usize, resolved_role: Role, w: &Walk, rels: &Relations<'_>) -> (u64, u64) {
    let n = view.node(i);
    let mut h = rune_core::fx::FxHasher::default();
    (resolved_role as u8, n.role(), &n.key, &n.label, &n.help, n.help_cut, view.node_help_text(i)).hash(&mut h);
    (n.a11y.level, n.a11y.expanded, n.a11y.checked, view.node_disabled(i), view.node_press_disabled(i),
        view.has_image_menu(i), n.a11y.live, n.explicit_group()).hash(&mut h);
    if let Some(idx) = n.a11y.more.as_ref().and_then(crate::el::A11yMoreBox::index) {
        idx.hash(&mut h);
    }
    if let Some(m) = n.a11y.more.as_ref().and_then(crate::el::A11yMoreBox::full)
        && !m.is_non_index_empty()
    {
        (&m.description, &m.value, &m.shortcut, m.flags, m.sorted).hash(&mut h);
        (&m.role_description, m.has_popup, m.orientation, m.auto_complete, m.current, m.list_start).hash(&mut h);
        [m.labelled_by.as_deref(), m.described_by.as_deref()].map(|k| k.and_then(|k| rels.keyed(view, i, k)).map(|j| words(view, j))).hash(&mut h);
        (m.proxy.clip, m.proxy.scroll_y.map(|v| v.map(f64::to_bits)), m.proxy.selected,
            m.proxy.actions, m.proxy.text_actions, m.proxy.omit_bounds, m.proxy.modal, m.proxy.actions.is_some() && w.flags.has(WalkFlags::DELEGATED_A11Y)).hash(&mut h);
        if let Some(r) = m.range { [r.value, r.min, r.max, r.step.unwrap_or(f64::NAN)].map(f64::to_bits).hash(&mut h); }
        [m.controls.as_deref(), m.owns.as_deref()].map(|k| k.and_then(|k| rels.related_target(view, i, k)).map(|j| view.node(j).id.0)).hash(&mut h);
        m.labelled_by
            .as_deref()
            .and_then(|k| rels.keyed(view, i, k))
            .filter(|&j| in_tree(view, j) && !view.node_is_secure(j))
            .map(|j| view.node(j).id.0)
            .hash(&mut h);
    }
    if n.owns_portal() && !n.is_secure() {
        for j in rels.portal_owned(view, i) {
            view.node(j).id.0.hash(&mut h);
        }
    }
    rels.active_descendant(view, i).map(|j| view.node(j).id.0).hash(&mut h);
    n.text_cut(view.geom(), view.scale()).hash(&mut h);
    let secure = n.is_secure();
    let node_secure = secure || view.node_is_secure(i);
    let long_field = text::uses_long_field(view, i);
    let lang = (!node_secure).then(|| view.node_lang(n)).flatten();
    let reset_lang = lang.is_none() && w.flags.has(WalkFlags::IN_LANG);
    (secure, node_secure, long_field, lang, reset_lang).hash(&mut h);
    let long_key = long_field.then(|| {
        n.text_spec().and_then(|t| t.shape().map(|(_, k)| k))
            .or_else(|| n.text_layout().and_then(crate::text::TextLayout::content_key))
    }).flatten();
    let mut text_content_hash = 0u64;
    if let Some(t) = n.text_spec() {
        if !secure {
            if let Some(pt) = t.positioned() {
                (
                    pt.id(),
                    pt.view_box_size().map(|[w, h]| [w.to_bits(), h.to_bits()]),
                    view.node_inset(n).map(f32::to_bits),
                ).hash(&mut h);
            } else {
                match long_key {
                    Some(k) => (k, t.display_str(n.input.as_deref()).len()).hash(&mut h),
                    None => {
                        let mut ch = rune_core::fx::FxHasher::default();
                        t.display_str(n.input.as_deref()).hash(&mut ch);
                        if t.cold.source.is_some() { t.source_text_for(n.input.as_deref()).hash(&mut ch); }
                        text_content_hash = ch.finish();
                        text_content_hash.hash(&mut h);
                    }
                }
            }
        }
        (
            t.redacted,
            t.selectable,
            text::emits_text_runs(view, i),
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
            for s in &t.cold.span_styles {
                if let Some(lang) = s.span_lang() { (s.start(), s.end(), lang).hash(&mut h); }
            }
            if !t.redacted { for hl in &t.cold.highlights { if hl.mark && hl.start < hl.end { (hl.start, hl.end).hash(&mut h); } } }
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
        crate::runtime::hooks::a11y_hash_input_node_print(
            view,
            i,
            input,
            secure,
            long_field,
            long_key.is_some(),
            &mut h,
            &mut text_content_hash,
        );
    }
    let handlers = n.handlers.get();
    (handlers.is_some_and(|h| h.on_press.is_some()), handlers.is_some_and(|h| h.on_secondary_press.is_some()),
        handlers.is_some_and(|h| h.modal.is_some()), view.is_scoped_modal(i), handlers.is_some_and(|h| h.has_primary()), handlers.and_then(|h| h.rare_get()).is_some_and(|r| r.on_a11y_text_action.is_some())).hash(&mut h);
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
    (n.selection_off(), n.selection_group(), view.is_caret_browsing_node(n)).hash(&mut h);
    if n.input.is_none() && view.is_caret_browsing_node(n) {
        text::caret_selection(view, i)
            .map(|s| (s.anchor.node.0, s.anchor.character_index, s.focus.node.0, s.focus.character_index))
            .hash(&mut h);
    } else if n.input.is_none() && n.selection_group() {
        text::group_selection(view, i)
            .map(|s| (s.anchor.node.0, s.anchor.character_index, s.focus.node.0, s.focus.character_index))
            .hash(&mut h);
    }
    (view.allowed(i), view.can_focus(i), n.inert(), w.flags.has(WalkFlags::DELEGATED_A11Y) && roles::composite_item(resolved_role)).hash(&mut h);
    if let Some(st) = view.scroll_state(n.id).filter(|_| n.scroll.is_some()) {
        [st.offset.to_bits(), st.max.to_bits(), st.x.offset.to_bits(), st.x.max.to_bits()].hash(&mut h);
        [f64::from(st.drawn_x), st.drawn.y()].map(f64::to_bits).hash(&mut h);
        if w.clip.is_some() {
            view.content_to_window_f64(i, [f64::from(st.drawn_x), st.drawn.y()]).map(f64::to_bits).hash(&mut h);
        }
    }
    // Its box in its container/viewport's local space, which scrolling and ancestor container
    // translations leave alone. Transform containers also hash their exact parent-space origin.
    let d = view.drawn_at(i);
    let r = rect(d, w.shift);
    [r.x0, r.y0, r.x1, r.y1].map(f64::to_bits).hash(&mut h);
    let is_tf = tree::is_transform_container(view, i, resolved_role, w);
    is_tf.hash(&mut h);
    if is_tf {
        [f64::from(d[0]) + w.shift[0], f64::from(d[1]) + w.shift[1]]
            .map(f64::to_bits)
            .hash(&mut h);
    }
    w.hash_clip(&mut h);
    w.flags.has(WalkFlags::SCROLLED).hash(&mut h);
    view.scale().to_bits().hash(&mut h);
    view.drawn_scale().get(i).copied().unwrap_or(1.0).to_bits().hash(&mut h);
    (n.vis.pixels.is_some(), n.vis.has_surface()).hash(&mut h);
    // A grid's rows, each kept while unchanged.
    if let Some(g) = n.vis.grid.as_deref() {
        crate::runtime::hooks::a11y_hash_grid_node(g, &mut h);
    }
    let sub_print = text::text_sub_print(view, i, w, long_field, text_content_hash);
    (h.finish(), sub_print)
}

#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn hash_input_node_print_impl(
    view: SemanticView<'_>,
    i: usize,
    input: &crate::el::InputSpec,
    secure: bool,
    long_field: bool,
    has_long_key: bool,
    h: &mut rune_core::fx::FxHasher,
    text_content_hash: &mut u64,
) {
    let n = view.node(i);
    let e = &input.edit;
    if !secure {
        if !has_long_key || e.preedit().is_some() {
            if long_field {
                // During IME composition on a long field, `t.display_str` owns the spliced text and
                // `long_key` already hashed it; only hash `e.text.len()` + preedit metadata.
                e.text.len().hash(h);
            } else {
                let mut eh = rune_core::fx::FxHasher::default();
                e.text.hash(&mut eh);
                let e_hash = eh.finish();
                e_hash.hash(h);
                *text_content_hash = mix(*text_content_hash, e_hash);
            }
        }
        (e.anchor, e.focus, e.preedit().map(|p| (p.0.len(), p.1))).hash(h);
        if e.has_concealed() { e.concealed().hash(h); }
        if e.has_replacements() { e.replacements().hash(h); }
        if !long_field {
            view.input_scroll(&n.path).map(f32::to_bits).hash(h);
        }
        input.spellcheck.hash(h);
        if input.spellcheck && !long_field {
            input.spellcheck_skip.hash(h);
            crate::runtime::hooks::spell_revision().hash(h);
            if e.focused {
                view.spell_pause_caret(&n.path, e.range()).hash(h);
            }
            if !e.is_plain() {
                for (r, _) in e.pills() {
                    (r.start, r.end).hash(h);
                }
            }
        }
    }
    (e.focused, &input.placeholder, input.single_line, input.access.is_some(), view.is_node_read_only(i)).hash(h);
}

#[doc(hidden)] pub fn hash_input_text_impl(input: &crate::el::InputSpec, h: &mut rune_core::fx::FxHasher) {
    input.edit.text.hash(h);
}

/// Signature of a live region's spoken content and politeness (`Polite` or `Assertive`),
/// independent of layout geometry. `None` when the element is not an active live root.
#[doc(hidden)] pub fn live_sig(view: SemanticView<'_>, i: usize, content_print: u64, rels: &Relations<'_>) -> Option<u64> {
    let n = view.node(i);
    let live = n.a11y.live.or_else(|| roles::default_live(n.role()))?;
    if live == crate::LiveRegion::Off { return None; }
    let mut h = rune_core::fx::FxHasher::default();
    live.hash(&mut h);
    let secure = n.is_secure();
    secure.hash(&mut h);
    n.label.hash(&mut h);
    let more = n.a11y.more.as_deref();
    more.and_then(|m| m.value.as_deref()).hash(&mut h);
    more.and_then(|m| m.labelled_by.as_deref())
        .and_then(|k| rels.keyed(view, i, k))
        .map(|j| words(view, j))
        .hash(&mut h);
    more.and_then(|m| m.range)
        .map(|r| r.value.to_bits())
        .hash(&mut h);
    if !secure {
        if let Some(input) = n.input.as_deref() {
            crate::runtime::hooks::a11y_hash_input_text(input, &mut h);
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
#[doc(hidden)] pub fn content_prints(view: SemanticView<'_>) -> Vec<u64> {
    let mut sub = vec![0u64; view.slot_cap()];
    super::for_each_rev_preorder_all(view, |j| {
        let n = view.node(j);
        sub[j] = mix(sub[j], tree::own_content_print(n));
        if let Some(p) = n.parent() { sub[p] = mix(sub[p], sub[j]); }
    });
    sub
}

/// Node `i` as an AccessKit node of `resolved_role`, without its children.
#[doc(hidden)] pub fn build_node(view: SemanticView<'_>, i: usize, resolved_role: Role, w: &Walk, rels: &Relations<'_>) -> AkNode {
    let n = view.node(i);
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
    let enabled = !view.node_disabled(i) && !n.inert();
    let actionable = enabled && view.allowed(i);
    if let Some(key) = n.key.as_deref() { node.set_author_id(key); }
    let more = n.a11y.more.as_deref();
    macro_rules! set_ak_enum {
        ($node:expr, $opt:expr, $set:ident, $src:ident => $dst:ident { $($v:ident),+ }) => {
            if let Some(x) = $opt { $node.$set(match x { $($src::$v => $dst::$v,)+ }); }
        };
    }
    // `El::labelled_by` and `El::described_by` read the words of the element they name, so
    // the relation holds wherever that element is, in or out of the tree sent.
    let lookup_words = |k: &str| rels.keyed(view, i, k).map(|j| words(view, j));
    let author = acc_author_name(n, &lookup_words);
    if let Some(label) = author.as_deref() { node.set_label(label); }
    let spoken = text_spec.filter(|_| !secure).map(text::spoken_text);
    let spoken_non_blank = spoken.as_deref().filter(|s| !s.trim().is_empty());
    // A secret's text never reaches the tree; its label must describe it instead.
    match (spoken.as_deref(), resolved_role) {
        (Some(s), Role::Label) => node.set_value(s),
        (None, Role::Label) => {
            if let Some(label) = author.as_deref() { node.set_value(label); }
        }
        (Some(s), _) if author.is_none() => node.set_label(s),
        _ => {}
    }
    let cname = (author.is_none()
        && text_spec.is_none()
        && (roles::named_from_content(resolved_role) || roles::named_by_bridge(resolved_role)))
        .then(|| content_name(view, i))
        .filter(|s| !s.is_empty());
    // A list item nothing lands on (a document's list) is read through its children, as ARIA
    // names a listitem from its author alone: named from them too, a reader hears each item
    // twice. One that takes focus or is the selected one (a sidebar's row) is named.
    let read_through = resolved_role == Role::ListItem && !focusable && !n.focus.selected;
    if let Some(named) = cname.as_deref().filter(|_| roles::named_from_content(resolved_role) && !read_through) {
        node.set_label(named);
    }
    // Following HTML's `title` / AccName 1.2: an element with no accessible name yet takes
    // its non-blank tooltip (unless truncation-only) as its name instead of its description.
    let (acc_name, help_as_name) = resolve_acc_name(view, i, author, spoken_non_blank.or(cname.as_deref()).map(Cow::Borrowed));
    if help_as_name && let Some(w_help) = acc_name.as_deref() { node.set_label(w_help); }
    if let Some(d) = resolve_acc_description(n, acc_name.as_deref(), help_as_name, &lookup_words, |name| help_description(view, i, name), false) {
        node.set_description(d.as_ref());
    }
    if let Some(rd) = role_description(view, i) { node.set_role_description(rd); }
    if !secure && !view.node_is_secure(i) && let Some(lang) = view.node_lang(n) {
        node.set_language(lang.as_str());
    } else if w.flags.has(WalkFlags::IN_LANG) {
        // Explicit empty tag stops `NodeRef::language()` from inheriting an emitted ancestor's tag.
        node.set_language("");
    }
    if let Some(m) = more {
        if m.invalid() { node.set_invalid(rune_a11y::Invalid::True); }
        if m.read_only() { node.set_read_only(); }
        if let Some(asc) = m.sorted {
            node.set_sort_direction(if asc { rune_a11y::SortDirection::Ascending } else { rune_a11y::SortDirection::Descending });
        }
        if m.busy() { node.set_busy(); }
        if m.multiselectable() { node.set_multiselectable(); }
        if m.required() { node.set_required(); }
        set_ak_enum!(node, m.has_popup, set_has_popup, HasPopup => AkPopup { Menu, Listbox, Tree, Grid, Dialog });
        set_ak_enum!(node, m.orientation, set_orientation, Orientation => AkOrient { Horizontal, Vertical });
        set_ak_enum!(node, m.auto_complete, set_auto_complete, AutoComplete => AkAuto { Inline, List, Both });
        set_ak_enum!(node, m.current, set_aria_current, Current => AkCurrent { Page, Step, Location, Date, Time, True });
        if let Some(j) = m
            .labelled_by
            .as_deref()
            .and_then(|k| rels.keyed(view, i, k))
            .filter(|&j| in_tree(view, j) && !view.node_is_secure(j))
        {
            node.set_labelled_by(vec![element_id(view.node(j).id)]);
        }
        if let Some(j) = m.controls.as_deref().and_then(|k| rels.related_target(view, i, k)) {
            node.set_controls(vec![element_id(view.node(j).id)]);
        }
        if let Some(v) = m.value.as_deref() { node.set_value(v); }
        if let Some(r) = m.range {
            if r.value.is_finite() { node.set_numeric_value(r.value); }
            node.set_min_numeric_value(r.min);
            node.set_max_numeric_value(r.max);
            if let Some(step) = r.step { node.set_numeric_value_step(step); }
        }
        if let Some(keys) = m.shortcut.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            node.set_keyboard_shortcut(keys);
        }
        if let Some((pos, _)) = n.a11y.set() { node.set_position_in_set(pos.saturating_sub(1)); }
        if let Some(rows) = n.a11y.row_count() { node.set_row_count(rows as usize); }
        if let Some(cols) = n.a11y.column_count() { node.set_column_count(cols as usize); }
        if let Some(r) = n.a11y.row_index() { node.set_row_index((r as usize).saturating_sub(1)); }
        if let Some(c) = n.a11y.column_index() { node.set_column_index((c as usize).saturating_sub(1)); }
        if let Some(r) = n.a11y.row_span() { node.set_row_span(r.get() as usize); }
        if let Some(c) = n.a11y.column_span() { node.set_column_span(c.get() as usize); }
    }
    let mut owns = Vec::new();
    if let Some(j) = more.and_then(|m| m.owns.as_deref()).and_then(|k| rels.related_target(view, i, k)) {
        owns.push(element_id(view.node(j).id));
    }
    if n.owns_portal() && !secure {
        for j in rels.portal_owned(view, i) {
            let id = element_id(view.node(j).id);
            if !owns.contains(&id) { owns.push(id); }
        }
    }
    if !owns.is_empty() { node.set_owns(owns); }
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
    // Bounds: a transform-origin container emits `Affine::translate((origin_x, origin_y))`
    // (combined with `(-scroll_x, -scroll_y)` on scroll viewports) so rigid pane slides update
    // only the container node without invalidating descendant bounds or `Role::TextRun` leaves.
    let mut shift = w.shift;
    let origin = if tree::is_transform_container(view, i, resolved_role, w) {
        let d = view.drawn_at(i);
        let ox = f64::from(d[0]) + shift[0];
        let oy = f64::from(d[1]) + shift[1];
        shift = [-f64::from(d[0]), -f64::from(d[1])];
        Some([ox, oy])
    } else {
        None
    };
    if let Some(st) = scroll {
        let [x, y] = view.content_to_window_f64(i, [f64::from(st.drawn_x), st.drawn.y()]);
        shift = [shift[0] + x, shift[1] + y];
        let [ox, oy] = origin.unwrap_or([0.0, 0.0]);
        node.set_transform(Affine::translate((ox - x, oy - y)));
        if st.x.max > 0.0 {
            node.set_scroll_x(st.x.offset);
            node.set_scroll_x_min(0.0);
            node.set_scroll_x_max(st.x.max);
        }
    } else if let Some([ox, oy]) = origin
        && (ox != 0.0 || oy != 0.0)
    {
        node.set_transform(Affine::translate((ox, oy)));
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
        && let Some(bounds) = w.clip_bounds(rect(view.drawn_at(i), shift), shift)
    {
        node.set_bounds(bounds);
    }
    if let Some(j) = rels.active_descendant(view, i) { node.set_active_descendant(element_id(view.node(j).id)); }
    if let Some(input) = input {
        if !input.single_line && !secure { node.set_multiline(); }
        text::input_props(view, i, input, &mut node);
    } else if view.is_caret_browsing_node(n) {
        node.set_read_only();
        if !secure && let Some(sel) = text::caret_selection(view, i) {
            node.set_text_selection(sel);
        }
    } else if !secure && n.selection_group() && let Some(sel) = text::group_selection(view, i) {
        node.set_read_only();
        node.set_text_selection(sel);
    }
    if !secure
        && n.role() != "list-marker"
        && !view.a11y_expand_static_text_runs()
        && text_spec.is_some_and(|t| t.selectable || (!t.redacted && crate::el::has_marked_highlight(&t.cold.highlights)))
    {
        node.set_text_runs_suppressed();
    }
    // `El::a11y_actions` replaces every default action; `El::a11y_action` custom actions stay.
    if let Some(bits) = more.and_then(|m| m.proxy.actions) {
        if actionable {
            if w.flags.has(WalkFlags::DELEGATED_A11Y) {
                for (action, on) in super::actions::EXPLICIT.into_iter().zip(bits) {
                    if on { node.add_action(action); }
                }
            }
            super::actions::push_custom_actions(handlers, &mut node);
            super::actions::push_text_actions(view, i, &mut node);
        }
        return node;
    }
    // A disabled-but-focusable control (`El::aria_disabled`) can still take assistive focus
    // while activation actions stay gated behind `actionable`.
    if focusable && !n.inert() && view.allowed(i) { node.add_action(Ak::Focus); }
    // What a pointer or keyboard user can do to it, routed to the same handlers.
    if actionable {
        if handlers.is_some_and(|h| h.on_press.is_some()) || (input.is_some() && !n.is_delegated_text_provider()) || (w.flags.has(WalkFlags::DELEGATED_A11Y) && roles::composite_item(resolved_role)) { node.add_action(Ak::Click); }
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
        } else if input.is_some() {
            super::actions::push_text_actions(view, i, &mut node);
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
    } else if !n.inert()
        && view.allowed(i)
        && !view.node_press_disabled(i)
        && handlers.is_some_and(|h| h.on_press.is_some())
    {
        node.add_action(Ak::Click);
    }
    if w.flags.has(WalkFlags::SCROLLED) && view.allowed(i) { node.add_action(Ak::ScrollIntoView); }
    node
}
