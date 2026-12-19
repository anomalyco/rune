//! Changed-node building, sub-node reuse flagging, deferred `Role::TextRun` extraction, and
//! virtual set/row numbering for [`super::walk`].

use rune_a11y::{Affine, Node as AkNode, NodeId as AkId, Rect as AkRect, Role};
use rune_runtime::a11y::batch::{DeferredTextPayload, NO_DEFERRED_TEXT};

use super::super::super::key_index::Relations;
use super::super::super::{node, roles, text};
use super::super::scratch::BuildScratch;
use super::super::{
    ANNOUNCER, ROOT, TOOLTIP, WalkView, live_muted, mix, rect, round,
};
use super::BuiltNode;
use crate::a11y_ext::SemanticViewA11yExt;
use crate::runtime::Node;
use crate::runtime::semantic::SemanticView;

/// The nodes of `found` whose `changed` flag is set, built, with their lines and links.
/// `hold_words`: the announcer goes without its words for now.
#[doc(hidden)]
pub fn build(
    view: SemanticView<'_>,
    found: WalkView<'_>,
    changed: &[bool],
    fallback_name: &str,
    hold_words: bool,
    rels: &Relations<'_>,
) -> Vec<BuiltNode> {
    build_with_deferred(view, found, changed, fallback_name, hold_words, rels, false, None)
}

/// Like [`build`], but when `reuse_sub_nodes` is true (`!full`), marks changed elements whose
/// `text_sub_print` still matches `A11yTree::sub_prints` with `reused_subs = true` so unchanged
/// non-`lines_box` sub-nodes and `text_selection` are spliced on commit without locking
/// [`rune_a11y::SharedA11yTree`] on the UI thread.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)]
pub fn build_with_reuse(
    view: SemanticView<'_>,
    found: WalkView<'_>,
    changed: &[bool],
    fallback_name: &str,
    hold_words: bool,
    rels: &Relations<'_>,
    reuse_sub_nodes: bool,
) -> Vec<BuiltNode> {
    build_with_deferred(
        view,
        found,
        changed,
        fallback_name,
        hold_words,
        rels,
        reuse_sub_nodes,
        None,
    )
}

#[inline]
fn may_have_text_sub_nodes(view: SemanticView<'_>, i: usize, n: &Node) -> bool {
    if n.is_secure() || n.role() == "list-marker" {
        return false;
    }
    if n.vis.grid.is_some() {
        return true;
    }
    let Some(spec) = n.text_spec() else {
        return false;
    };
    if n.input.is_some() || text::emits_text_runs(view, i) || text::uses_long_field(view, i) {
        return true;
    }
    !spec.redacted
        && (!spec.cold.links.is_empty()
            || spec.cold.pills.iter().any(|p| {
                p.bare
                    .as_deref()
                    .is_some_and(|b| b.replace.is_none() && b.label.is_some())
            }))
}

/// Like [`build_with_reuse`], additionally recording plain `Role::TextRun` batches into
/// `deferred_out` when `Some` so `AkNode` expansion runs on the `rune-a11y` worker thread.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)]
pub fn build_with_deferred(
    view: SemanticView<'_>,
    found: WalkView<'_>,
    changed: &[bool],
    fallback_name: &str,
    hold_words: bool,
    rels: &Relations<'_>,
    reuse_sub_nodes: bool,
    deferred_out: Option<&mut Vec<Option<DeferredTextPayload>>>,
) -> Vec<BuiltNode> {
    let mut scratch = BuildScratch::default();
    build_with_scratch(
        view,
        found,
        changed,
        fallback_name,
        hold_words,
        rels,
        reuse_sub_nodes,
        deferred_out,
        &mut scratch,
    )
}

/// Like [`build_with_deferred`], reusing [`BuildScratch`] flat child-CSR and text-staging buffers
/// owned by `A11yTree`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_with_scratch(
    view: SemanticView<'_>,
    found: WalkView<'_>,
    changed: &[bool],
    fallback_name: &str,
    hold_words: bool,
    rels: &Relations<'_>,
    reuse_sub_nodes: bool,
    mut deferred_out: Option<&mut Vec<Option<DeferredTextPayload>>>,
    scratch: &mut BuildScratch,
) -> Vec<BuiltNode> {
    if !changed.iter().any(|&c| c) {
        return Vec::new();
    }
    let nodes = view.nodes();
    let vp = view.viewport();
    scratch.slot_bucket.clear();
    scratch.slot_bucket.resize(found.slots.len(), u32::MAX);
    let mut changed_count = 0usize;
    for (k, &is_changed) in changed.iter().enumerate() {
        if is_changed {
            scratch.slot_bucket[k] = changed_count as u32;
            changed_count += 1;
        }
    }
    scratch.child_offsets.clear();
    scratch.child_offsets.resize(changed_count + 1, 0);
    for &(parent, _) in found.kids {
        let b = scratch.slot_bucket[parent];
        if b != u32::MAX {
            scratch.child_offsets[b as usize + 1] += 1;
        }
    }
    for b in 0..changed_count {
        scratch.child_offsets[b + 1] += scratch.child_offsets[b];
    }
    let total_kids = scratch.child_offsets[changed_count] as usize;
    scratch.child_ids.clear();
    if total_kids > 0 {
        scratch.child_ids.resize(total_kids, AkId(0));
        scratch.child_cursor.clear();
        scratch
            .child_cursor
            .extend_from_slice(&scratch.child_offsets[..changed_count]);
        for &(parent, id) in found.kids {
            let b = scratch.slot_bucket[parent];
            if b != u32::MAX {
                let pos = scratch.child_cursor[b as usize] as usize;
                scratch.child_ids[pos] = id;
                scratch.child_cursor[b as usize] = (pos + 1) as u32;
            }
        }
    }
    let mut out = Vec::with_capacity(changed_count);
    for (k, s) in found.slots.iter().enumerate().filter(|(k, _)| changed[*k]) {
        let bucket = scratch.slot_bucket[k] as usize;
        let kid_start = scratch.child_offsets[bucket] as usize;
        let kid_end = scratch.child_offsets[bucket + 1] as usize;
        let bucket_kids = &scratch.child_ids[kid_start..kid_end];
        let slot_print = if live_muted(view, s.id) {
            mix(s.print, 1)
        } else {
            s.print
        };
        let Some(i) = s.element else {
            let mut root = AkNode::new(Role::Window);
            root.set_transform(Affine::scale(f64::from(view.scale())));
            root.set_bounds(AkRect {
                x0: 0.0,
                y0: 0.0,
                x1: round(f64::from(vp.0)),
                y1: round(f64::from(vp.1)),
            });
            let title = view.window_title().unwrap_or(fallback_name);
            if !title.is_empty() {
                root.set_label(title);
            }
            let tip = view.help_tooltip();
            let mut kids = Vec::with_capacity(bucket_kids.len() + 1 + usize::from(tip.is_some()));
            kids.extend_from_slice(bucket_kids);
            // Rune draws `El::help` tooltips itself off macOS: the one showing is the root's child.
            if let Some((tip, r)) = tip {
                let mut tip_node = AkNode::new(Role::Tooltip);
                tip_node.set_label(tip);
                tip_node.set_bounds(rect(r, [0.0; 2]));
                kids.push(TOOLTIP);
                out.push(BuiltNode::plain(TOOLTIP, tip_node, s.print));
            }
            // Always there, so its first words are a change a reader announces, not a node
            // that appeared.
            kids.push(ANNOUNCER);
            out.push(BuiltNode::plain(ANNOUNCER, build_announcer_node(view, hold_words), s.print));
            if let Some((size, _)) = s.set_size {
                root.set_size_of_set(size);
            }
            root.set_children(kids);
            out.push(BuiltNode::plain(ROOT, root, s.print));
            continue;
        };
        let mut built = node::build_node(view, i, s.role, &s.walk, rels);
        let n = &nodes[i];
        let parent_slot = &found.slots[s.walk.slot];
        let parent_role = parent_slot.role;
        let is_set_item = roles::ordered_set_item_in(s.role, parent_role);
        if s.role == Role::ListItem
            && parent_role == Role::List
            && parent_slot.element.is_some_and(|p| {
                nodes[p]
                    .a11y
                    .more
                    .as_deref()
                    .is_some_and(|m| m.list_start.is_some())
            })
        {
            built.set_list_style(rune_a11y::ListStyle::Numeric);
        }
        if let Some(list) = view.virtual_list(&n.path) {
            if let Some(size) = virtual_container_set_size(list, s.role) {
                built.set_size_of_set(size);
            }
            if roles::table_container(s.role) && built.row_count().is_none() {
                built.set_row_count(list.logical_item_count());
            }
        }
        // An app's own place in the set or table wins over the virtual list's index.
        let virtual_pos = is_set_item
            .then(|| virtual_set_pos(view, i, parent_role))
            .flatten();
        if let Some((pos, _, _)) = virtual_pos
            && built.position_in_set().is_none()
        {
            built.set_position_in_set(pos.saturating_sub(1));
        }
        if s.role == Role::Row
            && built.row_index().is_none()
            && roles::table_container(parent_role)
            && let Some(index) = virtual_row_index(view, i)
        {
            built.set_row_index(index);
        }
        // Set items carry their own size_of_set when levelled (flat trees/treegrids) or when
        // their container is not an ordered set (e.g. articles in a virtual log or region).
        if let Some(size) = item_set_size(
            view,
            i,
            is_set_item,
            parent_role,
            parent_slot.element,
            virtual_pos.map(|(_, len, cb)| (len, cb)),
        ) {
            built.set_size_of_set(size);
        }
        if let Some((size, _)) = s.set_size {
            built.set_size_of_set(size);
        }
        let can_reuse_subs = reuse_sub_nodes
            && s.text_sub_print != 0
            && view
                .a11y()
                .is_some_and(|tree| tree.sub_prints.get(&s.id.0) == Some(&s.text_sub_print));
        let text_walk = text::line_cache::localize_text_node(
            view,
            i,
            &s.walk,
            s.text_sub_print != 0,
            &mut built,
        );
        if can_reuse_subs || !may_have_text_sub_nodes(view, i, n) {
            if !bucket_kids.is_empty() {
                built.set_children(bucket_kids.to_vec());
            }
            out.push(BuiltNode {
                id: s.id,
                element: Some(i),
                node: built,
                print: slot_print,
                live_sig: s.live_sig,
                text_sub_print: s.text_sub_print,
                reused_subs: can_reuse_subs,
                inherit_text_selection: can_reuse_subs && (n.input.is_some() || n.vis.grid.is_some()),
                deferred_idx: NO_DEFERRED_TEXT,
                deferred_run_count: 0,
            });
        } else {
            // Its text's lines and links come first, then its element children.
            scratch.text_out.clear();
            scratch.text_out.push((s.id, built));
            let (deferred_idx, deferred_run_count) = text::text_nodes_with_deferred(
                view,
                i,
                &text_walk,
                &mut scratch.text_out,
                deferred_out.as_deref_mut(),
                slot_print,
            );
            let mut text_iter = scratch.text_out.drain(..);
            let (id, mut built) = text_iter.next().unwrap_or((s.id, AkNode::new(s.role)));
            if built.children().is_empty() {
                if !bucket_kids.is_empty() {
                    built.set_children(bucket_kids.to_vec());
                }
            } else if !bucket_kids.is_empty() {
                let existing = built.children();
                let mut kids = Vec::with_capacity(existing.len() + bucket_kids.len());
                kids.extend_from_slice(existing);
                kids.extend_from_slice(bucket_kids);
                built.set_children(kids);
            }
            out.push(BuiltNode {
                id,
                element: Some(i),
                node: built,
                print: slot_print,
                live_sig: s.live_sig,
                text_sub_print: s.text_sub_print,
                reused_subs: false,
                inherit_text_selection: false,
                deferred_idx,
                deferred_run_count,
            });
            out.extend(text_iter.map(|(id, n)| BuiltNode::plain(id, n, slot_print)));
        }
    }
    scratch.clear_build();
    out
}

/// Builds the persistent `ANNOUNCER` live-region `Role::Status` node for `view`.
pub(crate) fn build_announcer_node(view: SemanticView<'_>, hold_words: bool) -> AkNode {
    let mut ann_node = AkNode::new(Role::Status);
    let (words, how) = view.announcement().words().unwrap_or_default();
    if !words.is_empty() && !hold_words {
        ann_node.set_label(words);
    }
    ann_node.set_live(if how == crate::LiveRegion::Assertive {
        rune_a11y::Live::Assertive
    } else {
        rune_a11y::Live::Polite
    });
    ann_node.set_bounds(AkRect {
        x0: 0.0,
        y0: 0.0,
        x1: 1.0,
        y1: 1.0,
    });
    ann_node
}

/// Row `i`'s 0-based index in the virtual list it is a direct row of (for table `row_index`).
pub(super) fn virtual_row_index(view: SemanticView<'_>, i: usize) -> Option<usize> {
    let nodes = view.nodes();
    let n = &nodes[i];
    let list = view.virtual_list(&nodes[n.parent()?].path)?;
    list.index_of(n.key.as_deref()?)
}

/// Container-level fallback `size_of_set` for a virtual list: suppressed when
/// `El::virtual_row_set_pos` is set so unknown totals do not leak the loaded row count.
pub(super) fn virtual_container_set_size(
    list: &crate::el::virtual_list::VirtualList,
    role: Role,
) -> Option<usize> {
    if !roles::ordered_set(role) || list.set_pos.is_some() {
        return None;
    }
    Some(
        list.eager_set_items
            .as_ref()
            .map_or(list.logical_item_count(), |e| e.total(true)),
    )
}

/// Resolved 1-based `(position, optional_size, from_callback)` for direct virtual row `i`,
/// or `None` when not in a virtual list or marked non-item by `El::virtual_row_set_pos` /
/// eager `El::virtualize` role filtering.
#[doc(hidden)]
pub fn virtual_set_pos(
    view: SemanticView<'_>,
    i: usize,
    parent_role: Role,
) -> Option<(usize, Option<usize>, bool)> {
    let nodes = view.nodes();
    let n = &nodes[i];
    let list = view.virtual_list(&nodes[n.parent()?].path)?;
    let index = list.index_of(n.key.as_deref()?)?;
    if let Some(f) = &list.set_pos {
        let (pos, size) = f.get(index)?;
        return Some((pos, size, true));
    }
    if let Some(eager) = &list.eager_set_items {
        let (ord, total) = eager.pos_of(index, roles::ordered_set(parent_role))?;
        return Some((ord + 1, Some(total), false));
    }
    Some((index + 1, Some(list.logical_item_count()), false))
}

/// Per-item `size_of_set` for an ordered-set item: levelled items carry their level's explicit
/// or callback-supplied size, and items whose container does not own the set size (such as
/// `article` rows in a `log`, `region`, or omitted virtual wrapper) carry their explicit or
/// virtual list count.
pub(super) fn item_set_size(
    view: SemanticView<'_>,
    i: usize,
    is_set_item: bool,
    parent_role: Role,
    parent_element: Option<usize>,
    virtual_size: Option<(Option<usize>, bool)>,
) -> Option<usize> {
    if !is_set_item {
        return None;
    }
    let n = &view.nodes()[i];
    let explicit = n
        .a11y
        .more
        .as_ref()
        .and_then(|m| m.set)
        .map(|(_, size)| size);
    let (virtual_len, from_callback) = virtual_size.unwrap_or((None, false));
    if n.a11y.level.is_some() {
        return explicit.or_else(|| from_callback.then_some(virtual_len).flatten());
    }
    if roles::ordered_set(parent_role) {
        return if explicit.is_some() || parent_element == n.parent() {
            None
        } else {
            virtual_len
        };
    }
    explicit.or(virtual_len)
}