//! Scroll-only and lazy-paragraph-fill incremental accessibility tree updates.
//! Extracts a self-contained `Send`able [`ScrollBatch`] for scroll viewports, sticky subtree nodes
//! (plus any owned text/link/icon sub-nodes), and affected long-field `lines_box_id` containers
//! without walking regular scrolling rows or locking [`rune_a11y::SharedA11yTree`].

use rune_a11y::{Affine, Node as AkNode, NodeId as AkId, Rect as AkRect, Role, UpdateKind};
use rune_core::fx::{FxHashMap, FxHashSet};
use rune_runtime::a11y::batch::{
    A11yCommitBatch, PreparedBatch, ScrollBatch, ScrollLongField, ScrollScroller, ScrollSticky,
};

use super::super::key_index::Relations;
use super::super::semantic::SemanticRevision;
use super::super::{node, text};
use super::{
    Stamp, Walk, WalkFlags, element_id, focus_now, is_owned_sub_id, lines_box_id,
    remove_sent_subtree, rect, split_id,
};
use crate::a11y_ext::SemanticHostA11yExt;
use crate::runtime::semantic::{SemanticHost, SemanticView};

fn replace_non_lbox_subs(
    sent_prints: &mut FxHashMap<AkId, u64>,
    sent_sub_children: &mut FxHashMap<u64, Vec<AkId>>,
    parent_id: AkId,
    lbox: AkId,
    built: &[(AkId, AkNode)],
    target_print: u64,
) {
    let mut new_direct: Vec<AkId> = built
        .first()
        .map(|(_, n)| {
            n.children()
                .iter()
                .copied()
                .filter(|&c| is_owned_sub_id(c))
                .collect()
        })
        .unwrap_or_default();
    if sent_sub_children
        .get(&parent_id.0)
        .is_some_and(|old| old.contains(&lbox))
        && !new_direct.contains(&lbox)
    {
        new_direct.push(lbox);
    }
    let mut written: FxHashSet<AkId> = FxHashSet::default();
    written.insert(lbox);
    let mut stack = Vec::new();
    for (sid, snode) in built.iter().skip(1) {
        written.insert(*sid);
        sent_prints.insert(*sid, target_print);
        let sub_kids: Vec<AkId> = snode
            .children()
            .iter()
            .copied()
            .filter(|&c| is_owned_sub_id(c))
            .collect();
        let prev = if sub_kids.is_empty() {
            sent_sub_children.remove(&sid.0)
        } else {
            sent_sub_children.insert(sid.0, sub_kids)
        };
        if let Some(prev) = prev {
            stack.extend(prev);
        }
    }
    let prev_direct = if new_direct.is_empty() {
        sent_sub_children.remove(&parent_id.0)
    } else {
        sent_sub_children.insert(parent_id.0, new_direct)
    };
    if let Some(prev_direct) = prev_direct {
        stack.extend(prev_direct);
    }
    while let Some(k) = stack.pop() {
        if written.contains(&k) {
            continue;
        }
        sent_prints.remove(&k);
        if let Some(kids) = sent_sub_children.remove(&k.0) {
            stack.extend(kids);
        }
    }
}

/// Threshold on `old_kids.len() * new_subs.len()` above which long-field sub-node pruning
/// indexes `built[1..]` into the pooled `FxHashSet<u64>` instead of scanning linearly.
pub(super) const LONG_FIELD_HASH_THRESHOLD: usize = 64;

pub(super) fn prune_stale_long_field_kids(
    sent_prints: &mut FxHashMap<AkId, u64>,
    sent_sub_children: &mut FxHashMap<u64, Vec<AkId>>,
    live_slots: &mut FxHashSet<u64>,
    remove_stack: &mut Vec<AkId>,
    old_kids: Vec<AkId>,
    built: &[(AkId, AkNode)],
) {
    let new_subs = built.get(1..).unwrap_or_default();
    if old_kids.len().saturating_mul(new_subs.len()) > LONG_FIELD_HASH_THRESHOLD {
        live_slots.clear();
        live_slots.reserve(new_subs.len());
        live_slots.extend(new_subs.iter().map(|(id, _)| id.0));
        for old_k in old_kids {
            if !live_slots.contains(&old_k.0) {
                remove_sent_subtree(sent_prints, sent_sub_children, remove_stack, old_k);
            }
        }
        live_slots.clear();
    } else {
        for old_k in old_kids {
            if !new_subs.iter().any(|(id, _)| *id == old_k) {
                remove_sent_subtree(sent_prints, sent_sub_children, remove_stack, old_k);
            }
        }
    }
}

/// Extracts a `Send`able [`PreparedBatch`] for a turn that only scrolled or filled waiting
/// paragraphs, without walking regular scrolling rows or locking [`rune_a11y::SharedA11yTree`].
pub(super) fn prepare_scroll_batch(
    host: &mut SemanticHost<'_>,
    stamp: Stamp,
    on_revision: &mut dyn FnMut(SemanticRevision),
) -> Option<PreparedBatch> {
    let (
        scrollers,
        mut sticky_nodes,
        long_fields,
        scroll_rels,
        mut sent_prints,
        mut sent_sub_children,
        mut sticky_geom,
        mut sub_prints,
        mut live_slots,
        mut remove_stack,
        shared,
        tree_pass,
    ) = {
        let tree = host.a11y_mut()?;
        (
            std::mem::take(&mut tree.scrollers),
            std::mem::take(&mut tree.sticky_nodes),
            std::mem::take(&mut tree.long_fields),
            std::mem::take(&mut tree.scroll_rels),
            std::mem::take(&mut tree.sent_prints),
            std::mem::take(&mut tree.sent_sub_children),
            std::mem::take(&mut tree.sticky_geom),
            std::mem::take(&mut tree.sub_prints),
            std::mem::take(&mut tree.build_scratch.live_slots),
            std::mem::take(&mut tree.build_scratch.remove_stack),
            tree.shared.clone(),
            tree.pass,
        )
    };
    let prev_live_cap = live_slots.capacity();
    let prev_remove_cap = remove_stack.capacity();
    let rels = Relations::precomputed(&scroll_rels);
    let mut batch_scrollers = Vec::new();
    let mut batch_sticky = Vec::new();
    let mut batch_long_fields = Vec::new();
    {
        let view = host.view();
        for &(i, w) in &scrollers {
            if view.get_node(i).is_none() {
                continue;
            }
            let was_sticky = w.flags.has(WalkFlags::IN_STICKY);
            let is_own_sticky =
                view.has_anchor(i) || (view.has_sticky() && view.has_sticky_at(i));
            let w = if w.flags.has(WalkFlags::SCROLLED)
                || was_sticky
                || is_own_sticky
                || w.flags.has(WalkFlags::IN_TRANSFORM)
                || w.clip.is_some()
            {
                walk_at(view, i)
            } else {
                w
            };
            let Some(resolved_role) = node::role(view, i) else {
                continue;
            };
            let nid = view.node(i).id;
            let id = element_id(nid);
            let Some(&old_print) = sent_prints.get(&id) else {
                continue;
            };
            let lbox = lines_box_id(nid);
            let built = node::build_node(view, i, resolved_role, &w, &rels);
            let target_print = old_print.wrapping_add(1);
            sent_prints.insert(id, target_print);
            let has_text_kids = was_sticky
                && sent_sub_children
                    .get(&id.0)
                    .is_some_and(|cs| cs.iter().any(|&c| split_id(c).1 != 0 && c != lbox));
            let sticky_text = if has_text_kids {
                let mut text_built = vec![(id, AkNode::new(resolved_role))];
                text::text_nodes(view, i, &w, &mut text_built);
                replace_non_lbox_subs(
                    &mut sent_prints,
                    &mut sent_sub_children,
                    id,
                    lbox,
                    &text_built,
                    target_print,
                );
                sub_prints.remove(&id.0);
                Some(text_built)
            } else {
                None
            };
            batch_scrollers.push(ScrollScroller {
                id,
                node: built,
                lbox,
                sticky_text,
                target_print,
            });
        }
        for &mut (i, ref mut last_origin) in &mut sticky_nodes {
            if view.get_node(i).is_none() {
                continue;
            }
            let w = walk_at(view, i);
            let d = view.drawn_at(i);
            let origin = [f64::from(d[0]) + w.shift[0], f64::from(d[1]) + w.shift[1]];
            let omit = view.node(i)
                .a11y
                .more
                .as_deref()
                .is_some_and(|m| m.proxy.omit_bounds);
            let nid = view.node(i).id;
            let id = element_id(nid);
            let Some(&old_print) = sent_prints.get(&id) else {
                *last_origin = origin;
                continue;
            };
            let Some(resolved_role) = node::role(view, i) else {
                *last_origin = origin;
                continue;
            };
            let lbox = lines_box_id(nid);
            let is_tf = is_transform_container(view, i, resolved_role, &w);
            let bounds_shift = if is_tf {
                [-f64::from(d[0]), -f64::from(d[1])]
            } else {
                w.shift
            };
            let new_bounds = (!omit)
                .then(|| w.clip_bounds(rect(d, bounds_shift), bounds_shift))
                .flatten();
            let new_tf = (is_tf && (origin[0] != 0.0 || origin[1] != 0.0))
                .then(|| Affine::translate((origin[0], origin[1])));
            let has_text = sent_sub_children
                .get(&id.0)
                .is_some_and(|cs| cs.iter().any(|&c| split_id(c).1 != 0 && c != lbox));
            let origin_changed = origin[0].to_bits() != last_origin[0].to_bits()
                || origin[1].to_bits() != last_origin[1].to_bits();
            let bounds_known_same = sticky_geom
                .get(&id.0)
                .is_some_and(|(b, tf)| *b == new_bounds && *tf == new_tf);
            if !has_text {
                if !bounds_known_same {
                    let built = node::build_node(view, i, resolved_role, &w, &rels);
                    let target_print = old_print.wrapping_add(1);
                    sent_prints.insert(id, target_print);
                    sticky_geom.insert(id.0, (new_bounds, new_tf));
                    batch_sticky.push(ScrollSticky {
                        id,
                        node: built,
                        new_bounds,
                        new_tf,
                        lbox,
                        has_text: false,
                        origin_changed,
                        sticky_text: None,
                        target_print,
                        sync_print: true,
                    });
                }
            } else if !bounds_known_same || origin_changed {
                let built = node::build_node(view, i, resolved_role, &w, &rels);
                let mut text_built = vec![(id, AkNode::new(resolved_role))];
                text::text_nodes(view, i, &w, &mut text_built);
                let target_print = old_print.wrapping_add(1);
                sent_prints.insert(id, target_print);
                sticky_geom.insert(id.0, (new_bounds, new_tf));
                replace_non_lbox_subs(
                    &mut sent_prints,
                    &mut sent_sub_children,
                    id,
                    lbox,
                    &text_built,
                    target_print,
                );
                sub_prints.remove(&id.0);
                batch_sticky.push(ScrollSticky {
                    id,
                    node: built,
                    new_bounds,
                    new_tf,
                    lbox,
                    has_text: true,
                    origin_changed,
                    sticky_text: Some(text_built),
                    target_print,
                    sync_print: true,
                });
            }
            *last_origin = origin;
        }
        for &i in &long_fields {
            if view.get_node(i).is_none() || !text::uses_long_field(view, i) {
                continue;
            }
            let w = walk_at(view, i);
            let box_print = text::lines_box_print(view, i, &w);
            let box_id = lines_box_id(view.node(i).id);
            if sent_prints.get(&box_id).is_some_and(|&p| p == box_print) {
                continue;
            }
            let built = text::build_lines_box(view, i, &w);
            if let Some((bid, bnode)) = built.first() {
                let new_kids: Vec<AkId> = bnode
                    .children()
                    .iter()
                    .copied()
                    .filter(|&c| is_owned_sub_id(c))
                    .collect();
                let prev = if new_kids.is_empty() {
                    sent_sub_children.remove(&bid.0)
                } else {
                    sent_sub_children.insert(bid.0, new_kids)
                };
                if let Some(old_kids) = prev {
                    prune_stale_long_field_kids(
                        &mut sent_prints,
                        &mut sent_sub_children,
                        &mut live_slots,
                        &mut remove_stack,
                        old_kids,
                        &built,
                    );
                }
            }
            for (id, _) in &built {
                sent_prints.insert(*id, box_print);
            }
            batch_long_fields.push(ScrollLongField {
                box_id,
                box_print,
                nodes: built,
            });
        }
    }
    #[cfg(any(test, feature = "test-helpers"))]
    let built_key_index = rels.is_built();
    let revision = host.next_semantic_revision();

    {
        let tree = host.a11y_mut()?;
        tree.scrollers = scrollers;
        tree.sticky_nodes = sticky_nodes;
        tree.long_fields = long_fields;
        tree.scroll_rels = scroll_rels;
        tree.sent_prints = sent_prints;
        tree.sent_sub_children = sent_sub_children;
        tree.sticky_geom = sticky_geom;
        for sc in &batch_scrollers {
            tree.sent_slot_meta.remove(&sc.id.0);
        }
        for st in &batch_sticky {
            tree.sent_slot_meta.remove(&st.id.0);
        }
        tree.sub_prints = sub_prints;
        let scratch_grew = live_slots.capacity() > prev_live_cap
            || remove_stack.capacity() > prev_remove_cap;
        tree.build_scratch.live_slots = live_slots;
        tree.build_scratch.remove_stack = remove_stack;
        #[cfg(any(test, feature = "test-helpers"))]
        {
            tree.last_scroll_built_key_index = built_key_index;
        }
        tree.cache.note_scrolled();
        tree.stamp = Some(stamp);
        tree.revision = revision;
        if scratch_grew {
            tree.sync_gauge();
        }
    }
    let (focus, drawn_gen) = {
        let view = host.view();
        (focus_now(view), view.drawn_gen())
    };
    if let Some(tree) = host.a11y_mut() {
        tree.drawn_gen = drawn_gen;
    }
    on_revision(revision);

    Some(PreparedBatch {
        batch: A11yCommitBatch::ScrolledOnly(ScrollBatch {
            focus,
            pass: tree_pass,
            scrollers: batch_scrollers,
            sticky: batch_sticky,
            long_fields: batch_long_fields,
        }),
        revision,
        focus,
        full: false,
        kind: UpdateKind::ScrolledOnly,
        shared,
        drawn_gen,
        had_defer_candidates: false,
        suppressed_bounds: false,
        check_shrink: false,
    })
}
/// Container roles eligible to establish a local accessibility coordinate frame via
/// `Affine::translate((origin_x, origin_y))`.
#[inline]
#[doc(hidden)] pub const fn is_transform_container_role(role: Role) -> bool {
    matches!(
        role,
        Role::Group
            | Role::GenericContainer
            | Role::ScrollView
            | Role::Main
            | Role::Region
            | Role::Navigation
            | Role::Complementary
            | Role::Article
            | Role::Section
            | Role::Dialog
            | Role::AlertDialog
            | Role::List
            | Role::ListBox
            | Role::ListItem
            | Role::Tree
            | Role::TreeItem
            | Role::Row
            | Role::RowGroup
            | Role::Cell
            | Role::GridCell
            | Role::Blockquote
            | Role::Note
            | Role::Comment
            | Role::Details
            | Role::Figure
            | Role::Paragraph
            | Role::Header
            | Role::Footer
            | Role::SectionHeader
            | Role::SectionFooter
            | Role::TabList
            | Role::TabPanel
            | Role::Menu
            | Role::MenuBar
            | Role::RadioGroup
            | Role::Table
            | Role::Grid
            | Role::TreeGrid
            | Role::Log
            | Role::Feed
            | Role::Toolbar
            | Role::Form
            | Role::Search
            | Role::Banner
            | Role::ContentInfo
    )
}

/// Whether emitted node `i` establishes a container-local coordinate origin via
/// `Affine::translate((origin_x, origin_y))`, keeping descendant `WalkCache` geometry hashes,
/// bounds, and `Role::TextRun` rects invariant across rigid translations. Anchored containers
/// and emitted containers inside `WalkFlags::IN_STICKY` are eligible whenever unclipped and
/// outside leaf controls; directly sticky-pinned nodes stay in parent space.
#[inline]
#[doc(hidden)] pub fn is_transform_container(
    view: SemanticView<'_>,
    i: usize,
    resolved_role: Role,
    w: &Walk,
) -> bool {
    if w.flags.has(WalkFlags::GONE)
        || w.flags.has(WalkFlags::MODAL_GONE)
        || w.flags.has(WalkFlags::IN_LEAF_CONTROL)
        || w.clip.is_some()
        || (view.has_sticky() && view.has_sticky_at(i))
    {
        return false;
    }
    if !is_transform_container_role(resolved_role) {
        return false;
    }
    let n = view.node(i);
    if n.is_secure()
        || n.text_spec().is_some()
        || n.input.is_some()
        || n.vis.grid.is_some()
        || n.a11y.more.as_deref().is_some_and(|m| {
            m.proxy.clip || m.proxy.scroll_y.is_some() || m.proxy.omit_bounds
        })
    {
        return false;
    }
    crate::a11y::has_present_child(view, i)
}

fn walk_at(view: SemanticView<'_>, i: usize) -> Walk {
    let mut ancs = Vec::new();
    let mut cur = view.node(i).parent();
    while let Some(p) = cur {
        ancs.push(p);
        cur = view.node(p).parent();
    }
    let has_sticky = view.has_sticky();
    let mut w = Walk {
        clip_y: [0.0, view.viewport().1],
        ..Walk::default()
    };
    for p in ancs.into_iter().rev() {
        if view.has_anchor(p) || (has_sticky && view.has_sticky_at(p)) {
            w.flags.set(WalkFlags::IN_STICKY);
        }
        let p_role = (!w.flags.has(WalkFlags::IN_LEAF_CONTROL))
            .then(|| node::role(view, p))
            .flatten();
        enter(view, p, p_role, &mut w);
        if p_role.is_some_and(super::super::roles::leaf_control) {
            w.flags.set(WalkFlags::IN_LEAF_CONTROL);
        }
    }
    if view.has_anchor(i) || (has_sticky && view.has_sticky_at(i)) {
        w.flags.set(WalkFlags::IN_STICKY);
    }
    w
}

#[doc(hidden)] pub fn scroll_shift(view: SemanticView<'_>, i: usize) -> Option<[f64; 2]> {
    let n = view.node(i);
    n.scroll.as_ref()?;
    let st = view.scroll_state(n.id)?;
    Some(view.content_to_window_f64(i, [f64::from(st.drawn_x), st.drawn.y()]))
}

/// Steps a walk from parent `p` into one of its children: delegated actions, the vertical
/// clip, an `El::a11y_clip` viewport, a transform-origin container's local frame, and a
/// scroller's shift.
#[doc(hidden)] pub fn enter(view: SemanticView<'_>, p: usize, p_role: Option<Role>, w: &mut Walk) {
    let p_subtree_exiting = view.has_exiting() && view.subtree_exiting(p);
    enter_with_exiting(view, p, p_role, p_subtree_exiting, w);
}

#[doc(hidden)] pub fn enter_with_exiting(
    view: SemanticView<'_>,
    p: usize,
    p_role: Option<Role>,
    p_subtree_exiting: bool,
    w: &mut Walk,
) {
    let pn = view.node(p);
    let is_tf = p_role.is_some_and(|r| is_transform_container(view, p, r, w));
    if p_role.is_some() {
        w.flags.set_to(
            WalkFlags::IN_LANG,
            !pn.is_secure() && !view.node_is_secure(p) && view.node_lang(pn).is_some(),
        );
    }
    if !view.allowed(p) || p_subtree_exiting {
        w.flags.set_to(WalkFlags::DELEGATED_A11Y, false);
    } else if !pn.a11y.disabled && pn.handlers.get().is_some_and(|h| h.on_a11y_action.is_some()) {
        w.flags.set(WalkFlags::DELEGATED_A11Y);
    }
    let pr = view.drawn_at(p);
    if pn.clips_y() {
        w.clip_y = [w.clip_y[0].max(pr[1]), w.clip_y[1].min(pr[1] + pr[3].max(0.0))];
    }
    if pn.a11y.more.as_deref().is_some_and(|m| m.proxy.clip) {
        let [x, y, width, height] = pr.map(f64::from);
        let vp = AkRect::from_origin_size((x, y), (width.max(0.0), height.max(0.0)));
        w.clip = Some(w.clip.map_or(vp, |r| AkRect {
            x0: r.x0.max(vp.x0),
            y0: r.y0.max(vp.y0),
            x1: r.x1.min(vp.x1),
            y1: r.y1.min(vp.y1),
        }));
    }
    if is_tf {
        w.shift = [-f64::from(pr[0]), -f64::from(pr[1])];
        w.flags.set(WalkFlags::IN_TRANSFORM);
    }
    if let Some([x, y]) = scroll_shift(view, p) {
        w.shift = [w.shift[0] + x, w.shift[1] + y];
        w.flags.set(WalkFlags::SCROLLED);
    }
}