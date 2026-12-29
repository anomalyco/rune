//! Per-node lookups for `flatten_node`: path and id resolution against the previous commit,
//! the window foreground, and the inherited `hover_motion_within` pair.
use super::*;

#[inline(always)]
pub(super) fn in_commit_scope(
    tree: &types::TreeState,
    scope_parent: Option<types::NodeSlot>,
    slot: types::NodeSlot,
) -> bool {
    scope_parent.is_none_or(|sp| slot != sp && tree.contains_descendant(sp, slot))
}

#[inline(always)]
pub(super) fn mint_transient_id(tree: &mut types::TreeState) -> NodeId {
    let id = NodeId(tree.next_id);
    tree.next_id += 1;
    id
}

#[inline]
pub(super) fn next_present_sibling(
    tree: &types::TreeState,
    mut slot: types::NodeSlot,
) -> Option<types::NodeSlot> {
    while let Some(next) = tree.next_sibling(slot) {
        if tree.is_present(next) {
            return Some(next);
        }
        slot = next;
    }
    None
}

#[inline]
#[doc(hidden)] pub fn resolve_path_and_id(
    path_buf: &str,
    tree: &mut types::TreeState,
    taffy: &LayoutEngine,
    committing: bool,
    scope_parent: Option<types::NodeSlot>,
) -> (types::NodePath, NodeId, Option<types::NodeSlot>) {
    resolve_path_and_id_hinted(path_buf, None, tree, taffy, committing, scope_parent)
}

#[inline]
pub(super) fn resolve_path_and_id_hinted(
    path_buf: &str,
    hint_slot: Option<types::NodeSlot>,
    tree: &mut types::TreeState,
    taffy: &LayoutEngine,
    committing: bool,
    scope_parent: Option<types::NodeSlot>,
) -> (types::NodePath, NodeId, Option<types::NodeSlot>) {
    if committing
        && !path_buf.is_empty()
        && let Some(slot) = hint_slot
        && tree.is_present(slot)
    {
        let old = tree.node(slot);
        if old.id != NodeId(0)
            && old.path == path_buf
            && !taffy.is_used_this_commit(old.id.0)
            && in_commit_scope(tree, scope_parent, slot)
        {
            return (old.path.clone(), old.id, Some(slot));
        }
    }
    resolve_path_and_id_miss_cold(path_buf, tree, taffy, committing, scope_parent)
}

#[cold]
#[inline(never)]
fn resolve_path_and_id_miss_cold(
    path_buf: &str,
    tree: &mut types::TreeState,
    taffy: &LayoutEngine,
    committing: bool,
    scope_parent: Option<types::NodeSlot>,
) -> (types::NodePath, NodeId, Option<types::NodeSlot>) {
    if let Some((existing, &id)) = tree.path_ids.get_key_value(path_buf) {
        let path = existing.clone();
        let live_slot = tree
            .node_index
            .get(&id)
            .filter(|&s| tree.is_alive(s) && tree.node(s).id == id);
        if taffy.is_used_this_commit(id.0)
            || live_slot.is_some_and(|s| !in_commit_scope(tree, scope_parent, s))
        {
            return (path, mint_transient_id(tree), None);
        }
        let old_slot = committing
            .then(|| live_slot.filter(|&s| tree.is_present(s)))
            .flatten();
        return (path, id, old_slot);
    }
    let path = types::NodePath::from(path_buf);
    let id = mint_transient_id(tree);
    tree.path_ids.insert(path.clone(), id);
    (path, id, None)
}

/// Text, an icon, and a text field's placeholder, caret and selection that weren't given a
/// colour take the window's foreground ([`Cx::foreground`]), as CSS text takes `color`.
/// A text field with its own [`El::color`] already derives its uninked defaults from that colour.
#[doc(hidden)] pub fn take_foreground(
    text: &mut Option<crate::cold::SharedBox<TextSpec>>,
    input: Option<&mut InputSpec>,
    vis: &mut Visual,
    foreground: Option<Color>,
) {
    let Some(fg) = foreground else { return };
    let text_inked = text.as_ref().is_some_and(|t| t.inked());
    if let Some(t) = text && !t.inked() && t.color != fg {
        t.color = fg;
    }
    if let Some(i) = input && !text_inked {
        if !i.placeholder_inked {
            i.placeholder_color = fg.alpha(0.4);
        }
        if !i.caret_inked {
            i.caret = fg;
        }
        if !i.selection_inked {
            i.selection = fg.alpha(0.2);
        }
    }
    if !vis.icon_inked && vis.icon.as_ref().is_some_and(|(_, c)| *c != fg) && let Some((_, c)) = &mut vis.cold_mut().icon {
        *c = fg;
    }
}

/// The `El::hover_motion_within` pair a node goes by: its own, else its anchor's, else its
/// parent's, returned as a per-tree table index plus overflow payload.
#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
#[doc(hidden)] pub fn inherit_hover_within(
    vis: &Visual,
    above: Option<&crate::el::Anchor>,
    parent: Option<usize>,
    tree: &mut types::TreeState,
) -> (u8, Option<Box<(Anim, Anim)>>) {
    if vis.hover_within.is_none() && above.is_none() {
        let Some(p) = parent else {
            return (types::NodeTables::NO_HOVER_WITHIN, None);
        };
        let p_idx = tree.node(p).hover_within_idx;
        if p_idx != types::NodeTables::OVERFLOW {
            return (p_idx, None);
        }
    }
    inherit_hover_within_slow(vis, above, parent, tree)
}

#[inline(never)]
fn inherit_hover_within_slow(
    vis: &Visual,
    above: Option<&crate::el::Anchor>,
    parent: Option<usize>,
    tree: &mut types::TreeState,
) -> (u8, Option<Box<(Anim, Anim)>>) {
    let pair = vis.hover_within.as_deref().copied().or_else(|| {
        above
            // During flatten, `root_slot` is not linked yet even when `topo_is_synced()` is true,
            // so scan live present slots directly instead of walking from `root_slot`.
            .and_then(|a| {
                tree.iter_present_slot_nodes()
                    .find_map(|(s, n)| (n.key.as_deref() == Some(a.key.as_str())).then_some(s))
            })
            .and_then(|j| tree.tables.node_hover_within(tree.node(j)))
            .or_else(|| parent.and_then(|p| tree.tables.node_hover_within(tree.node(p))))
    });
    tree.tables.intern_hover_within(pair)
}

/// The `El::lang` tag a node resolves to: its own (`Some(None)` clears, `Some(Some(lang))`
/// overrides), else its portal owner's when set, else its parent's, returned as
/// `(idx, overflow, resolved_lang)`.
#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
#[doc(hidden)] pub fn inherit_lang(
    el: &El,
    portal_meta: Option<&crate::el::PortalMeta>,
    parent: Option<usize>,
    tree: &mut types::TreeState,
) -> (u8, Option<crate::text::Language>, Option<crate::text::Language>) {
    let own = el.cold.rare_get().and_then(|r| r.lang);
    if own.is_none() && portal_meta.is_none_or(|m| !m.owner_lang_set()) {
        let Some(p) = parent else {
            return (types::NodeTables::NO_LANG, None, None);
        };
        let p_node = tree.node(p);
        let p_idx = p_node.lang_idx;
        if p_idx == types::NodeTables::NO_LANG {
            return (types::NodeTables::NO_LANG, None, None);
        }
        if p_idx != types::NodeTables::OVERFLOW {
            return (p_idx, None, tree.tables.node_lang(p_node));
        }
    }
    inherit_lang_slow(own, portal_meta, parent, tree)
}

#[inline(never)]
fn inherit_lang_slow(
    own: Option<Option<crate::text::Language>>,
    portal_meta: Option<&crate::el::PortalMeta>,
    parent: Option<usize>,
    tree: &mut types::TreeState,
) -> (u8, Option<crate::text::Language>, Option<crate::text::Language>) {
    let lang = match own {
        Some(explicit) => explicit,
        None => match portal_meta {
            Some(m) if m.owner_lang_set() => m.owner_lang,
            _ => parent.and_then(|p| tree.tables.node_lang(tree.node(p))),
        },
    };
    let (idx, overflow) = tree.tables.intern_lang(lang);
    (idx, overflow, lang)
}
