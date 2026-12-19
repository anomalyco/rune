//! Accessibility tree walk, changed-node building, and virtual set/row numbering.

use rune_a11y::{Affine, Node as AkNode, NodeId as AkId, Rect as AkRect, Role};

use super::super::key_index::Relations;
use super::cache::SpokenCache;
use super::super::node::{self, A11yModalMask};
use super::super::{roles, text};
use super::{
    ANNOUNCER, Found, ROOT, Slot, TOOLTIP, Walk, WalkFlags, WalkView, element_id, hash_str, lines_box_id,
    link_id, live_muted, mix, rect, round, scroll, split_id,
};
use crate::runtime::Node;
use crate::a11y_ext::SemanticViewA11yExt;
use crate::runtime::semantic::SemanticView;

/// Own-node text/label hash folded bottom-up by `node::content_prints`.
#[inline]
#[doc(hidden)] pub fn own_content_print(n: &Node) -> u64 {
    if n.a11y.hidden
        || n.hidden()
        || n.role() == "list-marker"
        || n.vis.opacity <= 0.01
        || n.is_secure()
    {
        0
    } else if let Some(l) = n.label.as_deref() {
        hash_str(l)
    } else {
        n.text()
            .filter(|_| n.input.is_none())
            .map_or(0, |t| hash_str(&text::spoken_text(t)))
    }
}

/// Associative `size_of_set` merge for ordered-set containers: keeps the last item achieving the
/// minimum hierarchical `level` (`u32::MAX` when unset).
#[inline]
#[doc(hidden)] pub fn merge_set_size<T: Copy>(dst: &mut Option<(T, u32)>, incoming: (T, u32)) {
    if dst.is_none_or(|(_, cur)| incoming.1 <= cur) {
        *dst = Some(incoming);
    }
}

/// Immutable per-walk parameters shared across [`visit_node`] calls.
#[doc(hidden)] pub struct WalkCtx<'a> {
    #[doc(hidden)] pub modal_mask: Option<&'a A11yModalMask>,
    #[doc(hidden)] pub rels: &'a Relations<'a>,
    #[doc(hidden)] pub focused: Option<usize>,
    #[doc(hidden)] pub has_sticky: bool,
    #[doc(hidden)] pub has_exiting: bool,
}

/// One node built by [`build`] / [`build_with_reuse`] ready to commit into `A11yTree::sent`.
#[doc(hidden)] pub struct BuiltNode {
    #[doc(hidden)] pub id: AkId,
    #[doc(hidden)] pub element: Option<usize>,
    #[doc(hidden)] pub node: AkNode,
    #[doc(hidden)] pub print: u64,
    #[doc(hidden)] pub live_sig: Option<u64>,
    #[doc(hidden)] pub text_sub_print: u64,
    #[doc(hidden)] pub reused_subs: bool,
}

/// Mutable output buffers written by [`visit_node`].
#[doc(hidden)] pub struct WalkOut<'a> {
    #[doc(hidden)] pub slots: &'a mut Vec<Slot>,
    #[doc(hidden)] pub kids: &'a mut Vec<(usize, AkId)>,
    #[doc(hidden)] pub scrollers: &'a mut Vec<(usize, Walk)>,
    #[doc(hidden)] pub sticky_nodes: &'a mut Vec<(usize, [f64; 2])>,
    #[doc(hidden)] pub long_fields: &'a mut Vec<(usize, Walk, u64)>,
    #[doc(hidden)] pub modal_hidden_live: &'a mut Vec<(u64, u64)>,
    #[doc(hidden)] pub spoken: &'a mut SpokenCache,
    #[doc(hidden)] pub focus: &'a mut AkId,
    #[doc(hidden)] pub proxy_focus: &'a mut Option<AkId>,
}

/// Summary returned by [`visit_node`] for incremental cache recording.
#[doc(hidden)] pub struct VisitResult {
    #[doc(hidden)] pub emitted: bool,
    #[doc(hidden)] pub set_size_for_parent: Option<(usize, usize, u32)>,
    #[doc(hidden)] pub proxy_focus: Option<AkId>,
}

/// Whether node `i`, inside the control at `slot`, would only say again what that control
/// says: a text its name already holds, or a nameless part. Chromium makes a button's or a
/// link's content one leaf; a reader moving item by item would hear its words twice. What
/// adds words, or takes a press or focus, stays.
fn repeats_control(
    view: SemanticView<'_>,
    i: usize,
    slot: &Slot,
    spoken: &mut SpokenCache,
    rels: &Relations<'_>,
) -> bool {
    let Some(c) = slot.element.filter(|_| roles::leaf_control(slot.role)) else {
        return false;
    };
    let n = &view.nodes()[i];
    if n.is_secure()
        || n.input.is_some()
        || view.can_focus(i)
        || n.handlers.get().is_some_and(|h| h.has_primary())
        || n.a11y.more.as_deref().is_some_and(|m| {
            m.proxy.focused || m.proxy.actions.is_some_and(|bits| bits.contains(&true))
        })
    {
        return false;
    }
    let Some(name) = spoken.get_or_insert_with(c, || control_words(view, c, slot.role, rels))
    else {
        return false;
    };
    match n.text_spec() {
        Some(t) => {
            let spoken_txt = text::spoken_text(t);
            let words = spoken_txt.trim();
            let named_icon = t.cold.pills.iter().any(|p| {
                p.bare
                    .as_deref()
                    .is_some_and(|b| b.replace.is_none() && b.label.is_some())
            });
            !words.is_empty() && t.cold.links.is_empty() && !named_icon && name.contains(words)
        }
        None => {
            n.label
                .as_deref()
                .is_none_or(|l| l.trim().is_empty() || name.contains(l.trim()))
                && n.vis.grid.is_none()
        }
    }
}

/// What control `c` says as its name, when the tree doesn't need its content to say it
/// (AccessKit names an unlabelled button from the texts inside it, so those stay).
fn control_words(
    view: SemanticView<'_>,
    c: usize,
    role: Role,
    rels: &Relations<'_>,
) -> Option<String> {
    let n = &view.nodes()[c];
    if n.is_secure() {
        return None;
    }
    n.label
        .as_deref()
        .filter(|l| !l.trim().is_empty())
        .map(str::to_owned)
        .or_else(|| {
            n.a11y
                .more
                .as_deref()
                .and_then(|m| m.labelled_by.as_deref())
                .and_then(|k| rels.keyed(view, c, k))
                .map(|j| node::words(view, j))
        })
        .or_else(|| roles::named_from_content(role).then(|| node::words(view, c)))
        .filter(|w| !w.trim().is_empty())
        .or_else(|| {
            (n.text().is_none() && node::content_name(view, c).is_empty())
                .then(|| node::help_name(view, c).map(std::borrow::Cow::into_owned))
                .flatten()
        })
}

/// Shared per-node walk visitor used by both the reference full-tree [`walk`] and
/// the incremental cached walk in `cache.rs`.
#[doc(hidden)] pub fn visit_node(
    view: SemanticView<'_>,
    i: usize,
    w: &mut Walk,
    content_print: u64,
    ctx: &WalkCtx<'_>,
    out: &mut WalkOut<'_>,
) -> VisitResult {
    let nodes = view.nodes();
    let n = &nodes[i];
    if view.has_anchor(i) || (ctx.has_sticky && view.has_sticky_at(i)) {
        w.flags.set(WalkFlags::IN_STICKY);
    }
    if n.is_secure() {
        w.flags.set(WalkFlags::SECURE);
    }
    if !w.flags.has(WalkFlags::GONE)
        && (n.is_moved_stub()
            || n.a11y.hidden
            || n.hidden()
            || n.vis.opacity <= 0.01
            || (ctx.has_exiting && view.is_exiting(n.id))
            || !view.scene_contains(n.id)
            || crate::runtime::is_elided_inline_child(nodes, i))
    {
        w.flags.set(WalkFlags::GONE);
    }
    if !w.flags.has(WalkFlags::GONE)
        && !w.flags.has(WalkFlags::MODAL_GONE)
        && ctx.modal_mask.is_some_and(|m| !m.visible(i))
    {
        w.flags.set(WalkFlags::MODAL_GONE);
    }
    if w.flags.has(WalkFlags::MODAL_GONE)
        && !w.flags.has(WalkFlags::GONE)
        && let Some(sig) = node::live_sig(view, i, content_print, ctx.rels)
    {
        out.modal_hidden_live.push((element_id(n.id).0, sig));
    }
    let resolved_role = if w.flags.has(WalkFlags::GONE) || w.flags.has(WalkFlags::MODAL_GONE) {
        None
    } else {
        node::role(view, i)
    };
    let Some(resolved_role) = resolved_role
        .filter(|_| !repeats_control(view, i, &out.slots[w.slot], out.spoken, ctx.rels))
    else {
        return VisitResult {
            emitted: false,
            set_size_for_parent: None,
            proxy_focus: None,
        };
    };
    let id = element_id(n.id);
    let live_sig = node::live_sig(view, i, content_print, ctx.rels);
    let (node_print, text_sub_print) = node::print_with_sub(view, i, resolved_role, w, ctx.rels);
    let mut print = mix(node_print, content_print);
    if text_sub_print != 0 && text::line_cache::text_uses_local_origin(view, i, w, false) { print = mix(print, 0x9e37_79b9_7f4a_7c15); }
    let parent_slot_idx = w.slot;
    let parent_slot = &out.slots[parent_slot_idx];
    let parent_role = parent_slot.role;
    let parent_element = parent_slot.element;
    let is_set_item = roles::ordered_set_item_in(resolved_role, parent_role);
    if let Some(list) = view.virtual_list(&n.path) {
        if let Some(size) = virtual_container_set_size(list, resolved_role) {
            print = mix(print, size as u64 + 1);
        }
        if roles::table_container(resolved_role)
            && n.a11y.more.as_ref().and_then(|m| m.row_count).is_none()
        {
            print = mix(print, list.keys.len() as u64 + 1);
        }
    }
    let virtual_pos = is_set_item
        .then(|| virtual_set_pos(view, i, parent_role))
        .flatten();
    if let Some((pos, _, _)) = virtual_pos
        && n.a11y.more.as_ref().and_then(|m| m.set).is_none()
    {
        print = mix(print, pos.saturating_sub(1) as u64 + 1);
    }
    if resolved_role == Role::Row
        && roles::table_container(parent_role)
        && n.a11y.more.as_ref().and_then(|m| m.row_index).is_none()
        && let Some(index) = virtual_row_index(view, i)
    {
        print = mix(print, index as u64 + 1);
    }
    if let Some(size) = item_set_size(
        view,
        i,
        is_set_item,
        parent_role,
        parent_element,
        virtual_pos.map(|(_, len, cb)| (len, cb)),
    ) {
        print = mix(print, size as u64 + 1);
    }
    if n.scroll.is_some() && view.has_scroll(n.id) {
        out.scrollers.push((i, *w));
    } else if w.flags.has(WalkFlags::IN_STICKY) {
        let d = view.drawn()[i];
        out.sticky_nodes.push((
            i,
            [f64::from(d[0]) + w.shift[0], f64::from(d[1]) + w.shift[1]],
        ));
    }
    if text::uses_long_field(view, i) {
        out.long_fields
            .push((i, *w, text::lines_box_print(view, i, w)));
    }
    let explicit_size = n
        .a11y
        .more
        .as_ref()
        .and_then(|m| m.set)
        .map(|(_, size)| size);
    let callback_size = virtual_pos
        .filter(|&(_, _, from_cb)| from_cb && parent_element == n.parent())
        .and_then(|(_, size, _)| size);
    let mut set_size_for_parent = None;
    if let Some(size) = explicit_size.or(callback_size)
        && roles::ordered_set(parent_role)
    {
        let level = n.a11y.level.unwrap_or(u32::MAX);
        merge_set_size(&mut out.slots[parent_slot_idx].set_size, (size, level));
        set_size_for_parent = Some((parent_slot_idx, size, level));
    }
    out.kids.push((parent_slot_idx, id));
    let mut node_proxy_focus = None;
    if n.a11y.more.as_deref().is_some_and(|m| m.proxy.focused) && view.allowed(i) && !n.inert() {
        out.proxy_focus.get_or_insert(id);
        node_proxy_focus = Some(id);
    }
    if ctx.focused == Some(i) {
        *out.focus = view
            .link_focus()
            .filter(|&k| n.text().is_some_and(|t| k < t.cold.links.len()))
            .map_or(id, |k| link_id(n.id, k));
    }
    out.slots.push(Slot {
        id,
        element: Some(i),
        walk: *w,
        role: resolved_role,
        print,
        text_sub_print,
        live_sig,
        set_size: None,
    });
    w.slot = out.slots.len() - 1;
    if roles::leaf_control(resolved_role) {
        w.flags.set(WalkFlags::IN_LEAF_CONTROL);
    }
    VisitResult {
        emitted: true,
        set_size_for_parent,
        proxy_focus: node_proxy_focus,
    }
}

/// Root slot's base fingerprint from viewport, scale, tooltip, window title, and announcer.
#[doc(hidden)] pub fn root_print(view: SemanticView<'_>) -> u64 {
    let tip = view.help_tooltip().map_or(0, |(t, r)| {
        mix(
            hash_str(t),
            r.iter().fold(0, |h, v| mix(h, v.to_bits() as u64)),
        )
    });
    let title = view.window_title().map_or(0, hash_str);
    let said = u64::from(view.announcement().said());
    let vp = view.viewport();
    [
        vp.0.to_bits() as u64,
        vp.1.to_bits() as u64,
        view.scale().to_bits() as u64,
        tip,
        title,
        said,
    ]
    .into_iter()
    .fold(0, mix)
}

/// One pass over the elements: which are nodes, where they sit, and their fingerprints.
#[doc(hidden)] pub fn walk(
    view: SemanticView<'_>,
    modal_mask: Option<&A11yModalMask>,
    rels: &Relations<'_>,
) -> Found {
    let nodes = view.nodes();
    let n_nodes = nodes.len();
    let mut slots = Vec::with_capacity(n_nodes / 2 + 2);
    let root_walk = Walk {
        clip_y: [0.0, view.viewport().1],
        ..Walk::default()
    };
    slots.push(Slot {
        id: ROOT,
        element: None,
        walk: root_walk,
        role: Role::Window,
        print: 0,
        text_sub_print: 0,
        live_sig: None,
        set_size: None,
    });
    let mut kids = Vec::with_capacity(n_nodes / 2 + 2);
    let mut walk_buf = vec![root_walk; n_nodes];
    let mut scrollers = Vec::new();
    let mut sticky_nodes = Vec::new();
    let mut long_fields = Vec::new();
    let mut modal_hidden_live = Vec::new();
    let mut focus = ROOT;
    let mut proxy_focus = None;
    let ctx = WalkCtx {
        modal_mask,
        rels,
        focused: view.focused_index(),
        has_sticky: view.has_sticky(),
        has_exiting: view.has_exiting(),
    };
    let content = node::content_prints(view);
    let mut spoken = SpokenCache::default();
    let mut out = WalkOut {
        slots: &mut slots,
        kids: &mut kids,
        scrollers: &mut scrollers,
        sticky_nodes: &mut sticky_nodes,
        long_fields: &mut long_fields,
        modal_hidden_live: &mut modal_hidden_live,
        spoken: &mut spoken,
        focus: &mut focus,
        proxy_focus: &mut proxy_focus,
    };
    // Behind an open modal the tree holds the modal, its ancestors, and (for an anchored
    // popup modal such as a menu or listbox) its anchor trigger and enclosing modal context.
    for i in 0..n_nodes {
        let n = &nodes[i];
        let up = n.parent().map_or(root_walk, |p| walk_buf[p]);
        let mut w = Walk {
            flags: up.flags.with(
                WalkFlags::GONE,
                up.flags.has(WalkFlags::GONE) || up.flags.has(WalkFlags::SECURE),
            ),
            ..up
        };
        if let Some(p) = n.parent() {
            let p_role = (out.slots[up.slot].element == Some(p)).then_some(out.slots[up.slot].role);
            scroll::enter(view, p, p_role, &mut w);
        }
        let content_print = content.get(i).copied().unwrap_or(0);
        visit_node(view, i, &mut w, content_print, &ctx, &mut out);
        walk_buf[i] = w;
    }
    slots[0].print = root_print(view);
    // Each node's children and set size are part of what it shows.
    let mut kid_prints = vec![0u64; slots.len()];
    for &(parent, id) in &kids {
        kid_prints[parent] = mix(kid_prints[parent], id.0);
    }
    for (k, s) in slots.iter_mut().enumerate() {
        s.print = mix(
            mix(s.print, kid_prints[k]),
            s.set_size.map_or(0, |(n, _)| n as u64 + 1),
        );
    }
    Found {
        slots,
        kids,
        focus: proxy_focus.unwrap_or(focus),
        proxy_focus,
        scrollers,
        sticky_nodes,
        long_fields,
        modal_hidden_live,
    }
}

/// The nodes of `found` whose `changed` flag is set, built, with their lines and links.
/// `hold_words`: the announcer goes without its words for now.
#[doc(hidden)] pub fn build(
    view: SemanticView<'_>,
    found: WalkView<'_>,
    changed: &[bool],
    fallback_name: &str,
    hold_words: bool,
    rels: &Relations<'_>,
) -> Vec<BuiltNode> {
    build_with_reuse(view, found, changed, fallback_name, hold_words, rels, None)
}

/// Like [`build`], but when `reuse_sub_nodes` is true (`!full`), reuses previously sent
/// non-`lines_box` sub-node children and `text_selection` for any changed element whose
/// `text_sub_print` still matches `A11yTree::sub_prints`, skipping `text::text_nodes`.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn build_with_reuse(
    view: SemanticView<'_>,
    found: WalkView<'_>,
    changed: &[bool],
    fallback_name: &str,
    hold_words: bool,
    rels: &Relations<'_>,
    prev_tree: Option<&rune_a11y::A11yTree>,
) -> Vec<BuiltNode> {
    let nodes = view.nodes();
    let vp = view.viewport();
    let mut slot_bucket = vec![u32::MAX; found.slots.len()];
    let mut changed_count = 0usize;
    for (k, &is_changed) in changed.iter().enumerate() {
        if is_changed {
            slot_bucket[k] = changed_count as u32;
            changed_count += 1;
        }
    }
    let mut children: Vec<Vec<AkId>> = vec![Vec::new(); changed_count];
    if changed_count > 0 {
        for &(parent, id) in found.kids {
            let b = slot_bucket[parent];
            if b != u32::MAX {
                children[b as usize].push(id);
            }
        }
    }
    let mut out = Vec::with_capacity(changed_count);
    for (k, s) in found.slots.iter().enumerate().filter(|(k, _)| changed[*k]) {
        let bucket = slot_bucket[k] as usize;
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
            let mut kids = std::mem::take(&mut children[bucket]);
            // Rune draws `El::help` tooltips itself off macOS: the one showing is the root's child.
            if let Some((tip, r)) = view.help_tooltip() {
                let mut tip_node = AkNode::new(Role::Tooltip);
                tip_node.set_label(tip);
                tip_node.set_bounds(rect(r, [0.0; 2]));
                kids.push(TOOLTIP);
                out.push(BuiltNode {
                    id: TOOLTIP,
                    element: None,
                    node: tip_node,
                    print: s.print,
                    live_sig: None,
                    text_sub_print: 0,
                    reused_subs: false,
                });
            }
            // Always there, so its first words are a change a reader announces, not a node
            // that appeared.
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
            kids.push(ANNOUNCER);
            out.push(BuiltNode {
                id: ANNOUNCER,
                element: None,
                node: ann_node,
                print: s.print,
                live_sig: None,
                text_sub_print: 0,
                reused_subs: false,
            });
            if let Some((size, _)) = s.set_size {
                root.set_size_of_set(size);
            }
            root.set_children(kids);
            out.push(BuiltNode {
                id: ROOT,
                element: None,
                node: root,
                print: s.print,
                live_sig: None,
                text_sub_print: 0,
                reused_subs: false,
            });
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
        let lbox = lines_box_id(n.id);
        let reused_old = if let Some(prev) = prev_tree
            && s.text_sub_print != 0
            && view
                .a11y()
                .is_some_and(|tree| tree.sub_prints.get(&s.id.0) == Some(&s.text_sub_print))
        {
            prev.entry(s.id)
        } else {
            None
        };
        let text_walk = text::line_cache::localize_text_node(view, i, &s.walk, s.text_sub_print != 0, &mut built);
        if let Some(old_entry) = reused_old {
            // `text::text_nodes` only populates `text_selection` for editable inputs and terminal
            // grids; caret-browsing selection belongs exclusively to `node::build_node`, so a
            // blurred caret-browsing node must never inherit its previous `old_entry` selection.
            if (n.input.is_some() || n.vis.grid.is_some())
                && built.text_selection().is_none()
                && let Some(&sel) = old_entry.node.text_selection()
            {
                built.set_text_selection(sel);
            }
            let mut kids: Vec<AkId> = old_entry
                .node
                .children()
                .iter()
                .copied()
                .filter(|&c| split_id(c).1 != 0 && c != lbox)
                .collect();
            kids.append(&mut children[bucket]);
            built.set_children(kids);
            out.push(BuiltNode {
                id: s.id,
                element: Some(i),
                node: built,
                print: slot_print,
                live_sig: s.live_sig,
                text_sub_print: s.text_sub_print,
                reused_subs: true,
            });
        } else {
            // Its text's lines and links come first, then its element children.
            let mut text_out = vec![(s.id, built)];
            text::text_nodes(view, i, &text_walk, &mut text_out);
            let mut text_iter = text_out.into_iter();
            let (id, mut built) = text_iter.next().unwrap_or((s.id, AkNode::new(s.role)));
            let mut kids = built.children().to_vec();
            kids.append(&mut children[bucket]);
            built.set_children(kids);
            out.push(BuiltNode {
                id,
                element: Some(i),
                node: built,
                print: slot_print,
                live_sig: s.live_sig,
                text_sub_print: s.text_sub_print,
                reused_subs: false,
            });
            out.extend(text_iter.map(|(id, n)| BuiltNode {
                id,
                element: None,
                node: n,
                print: slot_print,
                live_sig: None,
                text_sub_print: 0,
                reused_subs: false,
            }));
        }
    }
    out
}

/// Row `i`'s 0-based index in the virtual list it is a direct row of (for table `row_index`).
fn virtual_row_index(view: SemanticView<'_>, i: usize) -> Option<usize> {
    let nodes = view.nodes();
    let n = &nodes[i];
    let list = view.virtual_list(&nodes[n.parent()?].path)?;
    list.index_of(n.key.as_deref()?)
}

/// Container-level fallback `size_of_set` for a virtual list: suppressed when
/// `El::virtual_row_set_pos` is set so unknown totals do not leak the loaded row count.
fn virtual_container_set_size(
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
#[doc(hidden)] pub fn virtual_set_pos(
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
fn item_set_size(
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
