//! Per-node lookups for `flatten_node`: path and id resolution against the previous commit,
//! the window foreground, and the inherited `hover_motion_within` pair.
use super::*;

#[inline]
#[doc(hidden)] pub fn resolve_path_and_id(
    path_buf: &str,
    memo_ctx: &mut memo_reuse::MemoFlattenCtx<'_>,
) -> (types::NodePath, NodeId, Option<usize>) {
    let old_limit = memo_ctx.old_present_len.min(memo_ctx.old_nodes.len());
    if memo_ctx.committing && memo_ctx.old_cursor < old_limit {
        let oi = memo_ctx.old_cursor;
        let old = &memo_ctx.old_nodes[oi];
        if !path_buf.is_empty() && !old.is_moved_stub() && old.path == path_buf {
            memo_ctx.old_cursor = oi + 1;
            return (old.path.clone(), old.id, Some(oi));
        }
    }
    resolve_path_and_id_miss_cold(path_buf, memo_ctx, old_limit)
}

#[cold]
#[inline(never)]
fn resolve_path_and_id_miss_cold(
    path_buf: &str,
    memo_ctx: &mut memo_reuse::MemoFlattenCtx<'_>,
    old_limit: usize,
) -> (types::NodePath, NodeId, Option<usize>) {
    if let Some((existing, &id)) = memo_ctx.path_ids.get_key_value(path_buf) {
        let mut old_idx = None;
        if memo_ctx.committing
            && let Some(&oi) = memo_ctx.old_node_index.get(&id)
            && oi < old_limit
            && memo_ctx.old_nodes[oi].id == id
        {
            memo_ctx.old_cursor = oi + 1;
            if !memo_ctx.old_nodes[oi].is_moved_stub() {
                old_idx = Some(oi);
            }
        }
        return (existing.clone(), id, old_idx);
    }
    let path = types::NodePath::from(path_buf);
    let id = NodeId(*memo_ctx.next_id);
    *memo_ctx.next_id += 1;
    memo_ctx.path_ids.insert(path.clone(), id);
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
    nodes: &[Node],
    tables: &mut types::NodeTables,
) -> (u8, Option<Box<(Anim, Anim)>>) {
    if vis.hover_within.is_none() && above.is_none() {
        let Some(p) = parent else {
            return (types::NodeTables::NO_HOVER_WITHIN, None);
        };
        let p_idx = nodes[p].hover_within_idx;
        if p_idx != types::NodeTables::OVERFLOW {
            return (p_idx, None);
        }
    }
    inherit_hover_within_slow(vis, above, parent, nodes, tables)
}

#[inline(never)]
fn inherit_hover_within_slow(
    vis: &Visual,
    above: Option<&crate::el::Anchor>,
    parent: Option<usize>,
    nodes: &[Node],
    tables: &mut types::NodeTables,
) -> (u8, Option<Box<(Anim, Anim)>>) {
    let pair = vis.hover_within.as_deref().copied().or_else(|| {
        above
            .and_then(|a| nodes.iter().position(|n| n.key.as_deref() == Some(a.key.as_str())))
            .and_then(|j| tables.node_hover_within(&nodes[j]))
            .or_else(|| parent.and_then(|p| tables.node_hover_within(&nodes[p])))
    });
    tables.intern_hover_within(pair)
}

/// The `El::lang` tag a node resolves to: its own (`Some(None)` clears, `Some(Some(lang))`
/// overrides), else its portal owner's when set, else its parent's, returned as
/// `(idx, overflow, resolved_lang)`.
#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
#[doc(hidden)] pub fn inherit_lang(
    el: &El,
    portal_meta: Option<&crate::el::PortalMeta>,
    parent: Option<usize>,
    nodes: &[Node],
    tables: &mut types::NodeTables,
) -> (u8, Option<crate::text::Language>, Option<crate::text::Language>) {
    let own = el.cold.rare_get().and_then(|r| r.lang);
    if own.is_none() && portal_meta.is_none_or(|m| !m.owner_lang_set()) {
        let Some(p) = parent else {
            return (types::NodeTables::NO_LANG, None, None);
        };
        let p_idx = nodes[p].lang_idx;
        if p_idx == types::NodeTables::NO_LANG {
            return (types::NodeTables::NO_LANG, None, None);
        }
        if p_idx != types::NodeTables::OVERFLOW {
            return (p_idx, None, tables.node_lang(&nodes[p]));
        }
    }
    inherit_lang_slow(own, portal_meta, parent, nodes, tables)
}

#[inline(never)]
fn inherit_lang_slow(
    own: Option<Option<crate::text::Language>>,
    portal_meta: Option<&crate::el::PortalMeta>,
    parent: Option<usize>,
    nodes: &[Node],
    tables: &mut types::NodeTables,
) -> (u8, Option<crate::text::Language>, Option<crate::text::Language>) {
    let lang = match own {
        Some(explicit) => explicit,
        None => match portal_meta {
            Some(m) if m.owner_lang_set() => m.owner_lang,
            _ => parent.and_then(|p| tables.node_lang(&nodes[p])),
        },
    };
    let (idx, overflow) = tables.intern_lang(lang);
    (idx, overflow, lang)
}
