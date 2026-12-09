//! The runtime's elements as an AccessKit tree, built only while an assistive client listens
//! (`Runtime::a11y_activate`). A turn that changed nothing the tree reads costs one stamp
//! comparison. Otherwise one walk over the elements finds the tree's nodes and a fingerprint of
//! everything each node shows (its own state, its children, the text a reader names it by);
//! only the nodes whose fingerprint moved are built and sent.
//!
//! Bounds are the elements' drawn boxes in points under a root that scales them to physical
//! pixels. A scroll viewport carries its offset as its own transform, so scrolling changes one
//! node, not every row under it.

use accesskit::{Node as AkNode, NodeId as AkId, Rect as AkRect, Role, TreeId, TreeInfo, TreeUpdate};
use rune_motion::NodeId;

use crate::runtime::{HashMap, RuntimeCore};

mod cache;
#[cfg(test)]
mod cache_tests;
mod scroll;
mod walk;

pub(super) use walk::own_content_print;

/// The window or overlay itself.
pub(super) const ROOT: AkId = AkId(1);
/// The help tooltip Rune draws, when one shows.
const TOOLTIP: AkId = AkId(2);
/// `Tx::announce`'s live region.
pub(super) const ANNOUNCER: AkId = AkId(3);
/// Bits under an element's id for the nodes it owns: its text's lines, links and named inline
/// icons.
const SUB: u32 = 16;
pub(super) const LINK_BASE: u64 = 0x8000;
pub(super) const BLOCK_BASE: u64 = 0xD000;
pub(super) const ICON_BASE: u64 = 0xF000;
pub(super) const LINES_BOX_CLASS: &str = "\x1frune-lines";
pub(super) const LINE_CLASS: &str = "\x1frune-line";

pub(crate) fn element_id(id: NodeId) -> AkId { AkId(id.0 << SUB) }
pub(super) fn line_id(id: NodeId, line: usize) -> AkId { AkId((id.0 << SUB) | (1 + line as u64).min(LINK_BASE - 2)) }
pub(super) fn lines_box_id(id: NodeId) -> AkId { AkId((id.0 << SUB) | (LINK_BASE - 1)) }
pub(super) fn drawn_line_id(id: NodeId, line: usize) -> AkId { AkId((id.0 << SUB) | (1 + line as u64).min(LINK_BASE - 2)) }
pub(super) fn link_id(id: NodeId, k: usize) -> AkId { AkId((id.0 << SUB) | (LINK_BASE + k as u64).min(BLOCK_BASE - 1)) }
/// A rich-text block container (such as a `Block::Heading` wrapper around its `TextRun`s).
pub(super) fn block_id(id: NodeId, k: usize) -> AkId { AkId((id.0 << SUB) | (BLOCK_BASE + k as u64).min(ICON_BASE - 1)) }
/// A named inline icon (`InlineIcon::label`), by its pill's index.
pub(super) fn icon_id(id: NodeId, k: usize) -> AkId { AkId((id.0 << SUB) | (ICON_BASE + k as u64).min((1 << SUB) - 1)) }
/// The runtime node an AccessKit id names, and which of its own nodes: 0 the element, a line
/// `1..LINK_BASE`, a link `LINK_BASE..BLOCK_BASE`, a block `BLOCK_BASE..ICON_BASE`, a named inline icon from `ICON_BASE`.
pub(super) fn split_id(id: AkId) -> (NodeId, u64) { (NodeId(id.0 >> SUB), id.0 & ((1 << SUB) - 1)) }
pub(super) fn sub_link(sub: u64) -> Option<usize> { (LINK_BASE..BLOCK_BASE).contains(&sub).then(|| (sub - LINK_BASE) as usize) }

/// What a tree update read last time: when none of it moved, nothing it builds can have.
#[derive(Clone, PartialEq, Default)]
struct Stamp {
    commits: u64,
    live_texts: u64,
    scrolls: u64,
    clip_geometry: Option<u64>,
    text_fills: u64,
    text_settled: u64,
    focus: u64,
    caret_sel: u64,
    animating: bool,
    viewport: (u32, u32, u32),
    name: u64,
    tooltip: u64,
    announced: u32,
}

/// Identifies the node slice `A11yTree::stamp_nodes` was collected from.
#[derive(Clone, Copy, PartialEq, Eq)]
struct StampKey {
    commits: u64,
    live_texts: u64,
    len: usize,
    at: usize,
}

/// An activated tree: what the platform adapter holds, to diff the next update against.
#[derive(Default)]
pub(crate) struct A11yTree {
    /// Each node as last sent: its fingerprint, the update that last saw it, and the node.
    sent: HashMap<u64, Sent>,
    /// Counts updates, to find nodes an update no longer has.
    pass: u32,
    /// The last walk's scroll viewports (node index and place), which a turn that only
    /// scrolled rebuilds alone.
    scrollers: Vec<(usize, Walk)>,
    /// Emitted non-scroller nodes inside a sticky element's subtree, paired with their last
    /// content-space origin `[drawn[0] + shift[0], drawn[1] + shift[1]]`. Updated directly on
    /// `scrolled_only` turns so sticky headers never force a full `a11y_walk`.
    sticky_nodes: Vec<(usize, [f64; 2])>,
    /// The last walk's long fields, whose `lines_box_id` containers rebuild on scroll or lazy fill
    /// without rebuilding the field node or copying its value.
    long_fields: Vec<usize>,
    /// Indices of non-secure nodes that `a11y_stamp` reads (text inputs, lazy `Paragraphs`
    /// layouts, and positioned text), reused across turns while `stamp_key` holds.
    stamp_nodes: Vec<usize>,
    stamp_key: Option<StampKey>,
    /// Cached across turns matching `stamp_key`: avoids scanning nodes when no `El::a11y_clip` exists.
    has_a11y_clip: bool,
    stamp: Option<Stamp>,
    proxy_focus: Option<AkId>,
    /// The next update must hold the whole tree (activation, or the adapter asked again).
    full: bool,
    /// First activation found the runtime out of date (or unbuilt), so one covered wake must
    /// build the view once to make the initial tree current.
    activation_build: bool,
    /// The last whole tree held back the announcer's words: an adapter raises no events for the
    /// tree it starts from, so words said as a reader attached (a request arriving as it starts)
    /// would never be spoken. The next update sends them as a change.
    held: bool,
    /// The root's name when the runtime has no window title (an overlay's name).
    pub(crate) name: String,
    /// What the last update changed, beyond what AccessKit announces itself.
    changes: Changes,
    /// Live roots hidden by an open modal or muted on return until their spoken content changes.
    live_modal: HashMap<u64, ModalLive>,
    /// Double-buffered incremental walk cache and scratch storage.
    cache: cache::WalkCache,
    /// Reusable per-update diff flags and sub-node pass-marking stacks.
    changed_scratch: Vec<bool>,
    kept_boxes_scratch: Vec<AkId>,
    sub_stack: Vec<u64>,
    gauge: cache::A11yGauge,
    #[cfg(test)]
    last_stats: cache::A11yWalkStats,
}

/// A live region temporarily suppressed across a modal open/close cycle so platform adapters do
/// not re-announce unchanged text when background nodes return to the tree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ModalLive {
    /// Currently pruned behind an open modal; holds the spoken-content signature last sent.
    Hidden(u64),
    /// Returned unchanged after the modal closed; sent with `Live::Off` until its signature moves.
    Muted(u64),
}

impl A11yTree {
    pub(crate) fn rest(&mut self) {
        let cap = (self.sent.len().saturating_mul(2)).max(64);
        if self.sent.capacity() > cap { self.sent.shrink_to(cap); }
        let sc = (self.scrollers.len().saturating_mul(2)).max(16);
        if self.scrollers.capacity() > sc { self.scrollers.shrink_to(sc); }
        let st = (self.sticky_nodes.len().saturating_mul(2)).max(16);
        if self.sticky_nodes.capacity() > st { self.sticky_nodes.shrink_to(st); }
        let lf = (self.long_fields.len().saturating_mul(2)).max(16);
        if self.long_fields.capacity() > lf { self.long_fields.shrink_to(lf); }
        let sn = (self.stamp_nodes.len().saturating_mul(2)).max(16);
        if self.stamp_nodes.capacity() > sn { self.stamp_nodes.shrink_to(sn); }
        let lm = (self.live_modal.len().saturating_mul(2)).max(16);
        if self.live_modal.capacity() > lm { self.live_modal.shrink_to(lm); }
        self.cache.rest();
        let ch = (self.sent.len().saturating_mul(2)).max(64);
        self.changed_scratch.clear(); if self.changed_scratch.capacity() > ch { self.changed_scratch.shrink_to(ch); }
        self.kept_boxes_scratch.clear(); if self.kept_boxes_scratch.capacity() > 16 { self.kept_boxes_scratch.shrink_to(16); }
        self.sub_stack.clear(); if self.sub_stack.capacity() > 32 { self.sub_stack.shrink_to(32); }
        self.sync_gauge();
    }

    #[cfg(test)]
    pub(crate) fn gauge_bytes(&self) -> usize { self.gauge.bytes() }

    pub(super) fn sync_gauge(&mut self) {
        if !procwatch::gauges_enabled() { return; }
        let sent_table = self.sent.capacity() * std::mem::size_of::<(u64, Sent)>();
        let sent_nodes: usize = self.sent.values().map(|s| cache::node_heap_bytes(&s.node)).sum();
        let own = self.scrollers.capacity() * std::mem::size_of::<(usize, Walk)>()
            + self.sticky_nodes.capacity() * std::mem::size_of::<(usize, [f64; 2])>()
            + self.long_fields.capacity() * std::mem::size_of::<usize>()
            + self.stamp_nodes.capacity() * std::mem::size_of::<usize>()
            + self.live_modal.capacity() * std::mem::size_of::<(u64, ModalLive)>()
            + self.changed_scratch.capacity()
            + self.kept_boxes_scratch.capacity() * std::mem::size_of::<AkId>()
            + self.sub_stack.capacity() * std::mem::size_of::<u64>()
            + self.name.capacity();
        self.gauge.set(sent_table + sent_nodes + own + self.cache.heap_bytes());
    }

    pub(super) fn is_live_muted(&self, id: AkId) -> bool {
        matches!(self.live_modal.get(&id.0), Some(ModalLive::Muted(_)))
    }

    fn sync_modal_live(&mut self, found: WalkView<'_>, full: bool) {
        if full {
            self.live_modal.clear();
            for &(id, sig) in found.modal_hidden_live {
                self.live_modal.insert(id, ModalLive::Hidden(sig));
            }
            return;
        }
        let mut keep = rustc_hash::FxHashSet::default();
        for &(id, _) in found.modal_hidden_live {
            match self.live_modal.get(&id).copied() {
                Some(ModalLive::Hidden(_)) => { keep.insert(id); }
                Some(ModalLive::Muted(sig)) => {
                    self.live_modal.insert(id, ModalLive::Hidden(sig));
                    keep.insert(id);
                }
                None => {
                    if let Some(prev_sig) = self.sent.get(&id).and_then(|s| s.live_sig) {
                        self.live_modal.insert(id, ModalLive::Hidden(prev_sig));
                        keep.insert(id);
                    }
                }
            }
        }
        for s in found.slots {
            let id = s.id.0;
            let Some(entry) = self.live_modal.get(&id).copied() else { continue };
            let Some(cur_sig) = s.live_sig else { continue };
            match entry {
                ModalLive::Hidden(prev_sig) if cur_sig == prev_sig && !self.sent.contains_key(&id) => {
                    self.live_modal.insert(id, ModalLive::Muted(prev_sig));
                    keep.insert(id);
                }
                ModalLive::Muted(prev_sig) if cur_sig == prev_sig => {
                    keep.insert(id);
                }
                _ => {}
            }
        }
        self.live_modal.retain(|id, _| keep.contains(id));
    }
}

/// What an update changed that AccessKit's platform adapters don't announce: nodes added,
/// removed or reordered, and boxes that moved (a scroll). Windows hosts raise WinEvents for
/// them, so tools waiting on a reaction to their input see one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Changes {
    pub(crate) structure: bool,
    pub(crate) moved: bool,
}

struct Sent {
    print: u64,
    pass: u32,
    live_sig: Option<u64>,
    node: AkNode,
}

/// One element's place while a tree builds.
#[derive(Clone, Copy, Default)]
pub(super) struct Walk {
    /// Index into the walk's slots of the nearest ancestor in the tree (0: the root).
    slot: usize,
    /// Left out with everything inside it for a non-modal reason (hidden, exiting, secure, ...).
    gone: bool,
    /// Left out solely because an open modal sits above it.
    modal_gone: bool,
    /// How far the scroll viewports above carried it, x and y in points: added back so its
    /// bounds stay in its viewport's content space.
    pub(super) shift: [f64; 2],
    /// Inside a scroll viewport, so it can be scrolled into view.
    pub(super) scrolled: bool,
    /// This element or an ancestor is sticky (`sticky_top` / `sticky_bottom` / `sticky_left`,
    /// a `Tx::keep_on_screen` hold) or anchored (`El::anchored` / `El::above`), so its
    /// content-space box may move relative to enclosing scroll viewports on scroll.
    pub(super) in_sticky: bool,
    /// Vertical window-space clip band from clipping/scrolling ancestors, for a long field's
    /// drawn-line geometry.
    pub(super) clip_y: [f32; 2],
    /// Unrounded `El::a11y_clip` viewport intersection in window points (with `x0 > x1` or
    /// `y0 > y1` representing disjoint nested viewports).
    pub(super) clip: Option<AkRect>,
    /// Inside a secure ancestor: descendants are omitted so a secure container never leaks its
    /// children's text into the tree.
    secure: bool,
    /// Inside a live, enabled, allowed ancestor with `El::on_a11y_action`.
    pub(super) delegated_a11y: bool,
}

/// A node the walk found: the element it is (`None` for the root), where it is, and its
/// fingerprint.
#[derive(Clone, Copy)]
struct Slot {
    id: AkId,
    element: Option<usize>,
    walk: Walk,
    role: Role,
    print: u64,
    live_sig: Option<u64>,
    /// A set size an item's `El::position_in_set` gave this container, paired with the item's
    /// hierarchical level (`u32::MAX` when unset) so deeper items in a flat tree do not replace
    /// the top level's size.
    set_size: Option<(usize, u32)>,
}

/// Borrowed slice view over either a fresh [`Found`] or a cached walk buffer in `cache.rs`.
#[derive(Clone, Copy)]
pub(super) struct WalkView<'a> {
    slots: &'a [Slot],
    kids: &'a [(usize, AkId)],
    focus: AkId,
    proxy_focus: Option<AkId>,
    scrollers: &'a [(usize, Walk)],
    sticky_nodes: &'a [(usize, [f64; 2])],
    long_fields: &'a [(usize, Walk, u64)],
    modal_hidden_live: &'a [(u64, u64)],
}

/// What a walk found: every node, each node's element children in order, and the focus.
struct Found {
    slots: Vec<Slot>,
    /// (parent slot, child id) in tree order.
    kids: Vec<(usize, AkId)>,
    focus: AkId,
    proxy_focus: Option<AkId>,
    scrollers: Vec<(usize, Walk)>,
    sticky_nodes: Vec<(usize, [f64; 2])>,
    long_fields: Vec<(usize, Walk, u64)>,
    /// Live roots omitted solely because an open modal hides them: `(ak_id, live_sig)`.
    modal_hidden_live: Vec<(u64, u64)>,
}

impl Found {
    fn as_view(&self) -> WalkView<'_> {
        WalkView {
            slots: &self.slots,
            kids: &self.kids,
            focus: self.focus,
            proxy_focus: self.proxy_focus,
            scrollers: &self.scrollers,
            sticky_nodes: &self.sticky_nodes,
            long_fields: &self.long_fields,
            modal_hidden_live: &self.modal_hidden_live,
        }
    }
}

#[cfg(test)]
thread_local! {
    /// Every test update checks the sent tree against a whole build; the cost bench doesn't.
    pub(super) static CHECK_SENT: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
}

pub(super) fn hash_str(s: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = rustc_hash::FxHasher::default();
    s.hash(&mut h);
    h.finish()
}

/// Folds `v` into `h`, order-sensitively.
pub(super) fn mix(h: u64, v: u64) -> u64 { (h.rotate_left(5) ^ v).wrapping_mul(0x517c_c1b7_2722_0a95) }

pub(super) fn round(v: f64) -> f64 { (v * 32.0).round() / 32.0 }

pub(super) fn rect(r: [f32; 4], shift: [f64; 2]) -> AkRect {
    let (x, y) = (round(f64::from(r[0]) + shift[0]), round(f64::from(r[1]) + shift[1]));
    AkRect { x0: x, y0: y, x1: x + round(f64::from(r[2].max(0.0))), y1: y + round(f64::from(r[3].max(0.0))) }
}

impl RuntimeCore {
    /// An assistive client asked for this surface's tree: the next update holds all of it.
    /// On the first activation while the last frame is out of date or unbuilt, record that one
    /// covered wake must build the view once so the initial tree is current.
    pub(crate) fn a11y_activate(&mut self, name: &str) {
        let first = self.host.a11y().is_none();
        let stale = self.needs_commit() || self.commit.commits == 0;
        let tree = self.host.a11y_or_insert();
        tree.full = true;
        tree.stamp = None;
        tree.stamp_key = None;
        if first && stale { tree.activation_build = true; }
        name.clone_into(&mut tree.name);
        if self.a11y_view_changed() { self.invalidate(); }
    }

    /// Whether first activation still owes one view build while covered.
    pub(crate) fn a11y_activation_build_pending(&self) -> bool {
        self.host.a11y().is_some_and(|t| t.activation_build)
    }

    /// Clears the first-activation covered-build debt once a frame has committed.
    pub(crate) fn clear_a11y_activation_build(&mut self) {
        if let Some(tree) = self.host.a11y_mut() {
            tree.activation_build = false;
        }
    }

    /// Nobody listens any more: drop the tree and stop building it.
    pub(crate) fn a11y_deactivate(&mut self) {
        if self.host.a11y().is_none() { return; }
        self.host.a11y_deactivate();
        self.clear_a11y_proxy_actions();
        if self.a11y_view_changed() { self.invalidate(); }
    }

    /// Whether a view that called `Cx::a11y_active` last saw a different active state.
    pub(crate) fn a11y_view_changed(&self) -> bool {
        self.commit.a11y_view().is_some_and(|seen| seen != self.host.a11y().is_some())
    }

    /// Whether an assistive client has activated this runtime's accessibility tree.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    pub(crate) fn a11y_active(&self) -> bool { self.host.a11y().is_some() }

    /// Whether continuous scroll or drag motion is active (used to pace desktop AccessKit turns).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    pub(crate) fn a11y_motion_active(&self) -> bool {
        self.a11y_scroll_active()
            || self.pointer_captured()
            || self.is_app_dragging()
            || self.has_active_drag_out()
    }

    /// `O(1)` check for changes that must flush immediately to desktop AccessKit even while
    /// scroll or drag motion is active: activation, held announcement, commit, live-text change,
    /// focus or link-focus move, caret-browse selection change, or `Tx::announce`.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn a11y_urgent(&self) -> bool {
        let Some(tree) = self.host.a11y() else { return false };
        if self.paint.drawn.len() != self.tree.nodes.len() || self.tree.nodes.is_empty() {
            return false;
        }
        if tree.full || tree.held {
            return true;
        }
        let Some(last) = tree.stamp.as_ref() else {
            return true;
        };
        last.commits != self.commit.commits
            || last.live_texts != self.frame.live_text_gen
            || last.announced != self.host.announcement.said()
            || self.host.announcement.has_queued()
            || last.focus != self.a11y_focus_hash()
            || last.caret_sel != self.a11y_caret_sel_hash()
    }

    /// Whether live region `id` is temporarily muted after returning unchanged from behind a modal.
    pub(super) fn a11y_live_muted(&self, id: AkId) -> bool {
        self.host.a11y().is_some_and(|t| t.is_live_muted(id))
    }

    /// What the last update changed that AccessKit doesn't announce.
    #[cfg_attr(not(all(feature = "accessibility", target_os = "windows")), allow(dead_code))]
    pub(crate) fn a11y_changes(&self) -> Changes { self.host.a11y().map_or_else(Changes::default, |t| t.changes) }

    /// The update to send the adapter, when the tree is active and something it shows changed
    /// since the last one. `None` before the first frame has laid anything out.
    pub(crate) fn a11y_update(&mut self) -> Option<TreeUpdate> {
        if self.host.a11y().is_none() || self.a11y_view_changed() || self.paint.drawn.len() != self.tree.nodes.len() || self.tree.nodes.is_empty() { return None; }
        if !self.host.a11y().is_some_and(|t| t.held) {
            self.host.announcement.advance_if_delivered();
        }
        let stamp = self.a11y_stamp();
        let tree = self.host.a11y()?;
        if !tree.full && !tree.held && tree.stamp.as_ref() == Some(&stamp) { return None; }
        // Only scrolled or lazily shaped waiting paragraphs: regular rows keep their bounds in
        // their viewport's content space, so only scroll viewports, sticky subtrees, and long
        // fields' drawn-line containers update, with zero work proportional to tree size.
        let scrolled_only = !tree.full && !tree.held
            && tree.stamp.as_ref().is_some_and(|s| Stamp { scrolls: stamp.scrolls, text_fills: stamp.text_fills, ..s.clone() } == stamp);
        // Pure focus move without inputs, descendant-targeted truncation tooltips, live geometry
        // bindings, or queued announcements: return the new focus id and skip the full walk.
        let focus_only = !scrolled_only
            && !tree.full
            && !tree.held
            && !stamp.animating
            && tree.cache.allows_focus_only()
            && tree.cache.matches_nodes_gen(self.tree.nodes_gen())
            && !self.host.announcement.has_queued()
            && tree.stamp.as_ref().is_some_and(|s| !s.animating && Stamp { focus: stamp.focus, ..s.clone() } == stamp)
            && self.link_focus().is_none_or(|k| {
                self.focused_index().is_some_and(|i| tree.sent.contains_key(&link_id(self.tree.nodes[i].id, k).0))
            });
        let update = if scrolled_only {
            #[cfg(test)]
            if let Some(tree) = self.host.a11y_mut() { tree.last_stats = cache::A11yWalkStats::default(); }
            self.a11y_scrolled(stamp)?
        } else if focus_only {
            let tree = self.host.a11y_mut()?;
            tree.stamp = Some(stamp);
            tree.changes = Changes::default();
            #[cfg(test)]
            { tree.last_stats = cache::A11yWalkStats { focus_only: true, ..Default::default() }; }
            TreeUpdate { nodes: Vec::new(), tree: None, tree_id: TreeId::ROOT, focus: self.a11y_focus_now() }
        } else {
            let modal_mask = self.a11y_modal_mask();
            let rels = super::key_index::Relations::with_modal_mask(modal_mask.as_ref());
            let (full, held, mut cache, mut changed, mut kept_boxes, mut sub_stack) = {
                let tree = self.host.a11y_mut()?;
                (
                    tree.full,
                    // Held words go out with the root, whose node carries the announcer.
                    tree.held,
                    std::mem::take(&mut tree.cache),
                    std::mem::take(&mut tree.changed_scratch),
                    std::mem::take(&mut tree.kept_boxes_scratch),
                    std::mem::take(&mut tree.sub_stack),
                )
            };
            #[cfg_attr(not(test), allow(unused_variables))]
            let outcome = self.a11y_walk_cached(modal_mask.as_ref(), &rels, &mut cache, full, stamp.caret_sel);
            let found = cache.as_view();
            let hold = full && self.host.announcement.recent();
            self.host.a11y_mut()?.sync_modal_live(found, full);
            let tree = self.host.a11y()?;
            changed.clear();
            changed.reserve(found.slots.len());
            for (k, s) in found.slots.iter().enumerate() {
                let print = if tree.is_live_muted(s.id) { mix(s.print, 1) } else { s.print };
                changed.push(full || (held && k == 0) || tree.sent.get(&s.id.0).is_none_or(|old| old.print != print));
            }
            let mut nodes = self.a11y_build(found, &changed, &tree.name, hold, &rels);
            kept_boxes.clear();
            for &(i, w, box_print) in found.long_fields {
                let box_id = lines_box_id(self.tree.nodes[i].id);
                if full || tree.sent.get(&box_id.0).is_none_or(|old| old.print != box_print) {
                    for (id, node) in self.a11y_build_lines_box(i, &w) {
                        nodes.push((id, node, box_print));
                    }
                } else {
                    kept_boxes.push(box_id);
                }
            }
            if hold {
                self.commit.dirty = true;
            } else {
                self.host.announcement.mark_delivered();
                if self.host.announcement.has_queued() {
                    self.schedule_wakes([std::time::Duration::ZERO]);
                }
            }
            let focus = found.focus;
            let tree = self.host.a11y_mut()?;
            tree.stamp = Some(stamp);
            tree.full = false;
            tree.held = hold;
            tree.pass = tree.pass.wrapping_add(1);
            let pass = tree.pass;
            for s in found.slots {
                if let Some(old) = tree.sent.get_mut(&s.id.0) { old.pass = pass; }
            }
            let mut out = Vec::with_capacity(nodes.len());
            let (mut structure, mut moved) = (false, false);
            for (id, node, print) in nodes {
                // A text's lines and links come and go with it, and carry its fingerprint.
                match tree.sent.get_mut(&id.0) {
                    Some(old) => {
                        structure |= old.node.children() != node.children();
                        moved |= old.node.bounds() != node.bounds() || old.node.transform() != node.transform();
                        old.pass = pass;
                        old.print = print;
                        old.node = node.clone();
                    }
                    None => {
                        structure = true;
                        tree.sent.insert(id.0, Sent { print, pass, live_sig: None, node: node.clone() });
                    }
                }
                out.push((id, node));
            }
            for s in found.slots {
                if let Some(old) = tree.sent.get_mut(&s.id.0) { old.live_sig = s.live_sig; }
            }
            // Lines, block wrappers and links of unchanged texts stay: mark them seen.
            sub_stack.clear();
            for (s, &is_changed) in found.slots.iter().zip(changed.iter()) {
                if is_changed { continue; }
                if let Some(o) = tree.sent.get(&s.id.0) {
                    sub_stack.extend(o.node.children().iter().map(|c| c.0).filter(|&k| split_id(AkId(k)).1 != 0));
                }
                while let Some(k) = sub_stack.pop() {
                    if let Some(old) = tree.sent.get_mut(&k) {
                        old.pass = pass;
                        sub_stack.extend(old.node.children().iter().map(|c| c.0).filter(|&c| split_id(AkId(c)).1 != 0));
                    }
                }
            }
            for &box_id in &kept_boxes {
                sub_stack.clear();
                if let Some(o) = tree.sent.get_mut(&box_id.0) {
                    o.pass = pass;
                    sub_stack.extend(o.node.children().iter().map(|c| c.0));
                }
                for &k in &sub_stack {
                    if let Some(old) = tree.sent.get_mut(&k) { old.pass = pass; }
                }
            }
            let before = tree.sent.len();
            tree.sent.retain(|_, s| s.pass == pass);
            structure |= tree.sent.len() != before;
            tree.changes = Changes { structure, moved };
            tree.scrollers.clear();
            tree.scrollers.extend_from_slice(found.scrollers);
            tree.sticky_nodes.clear();
            tree.sticky_nodes.extend_from_slice(found.sticky_nodes);
            tree.proxy_focus = found.proxy_focus;
            tree.long_fields.clear();
            tree.long_fields.extend(found.long_fields.iter().map(|&(i, _, _)| i));
            #[cfg(test)]
            { tree.last_stats = outcome.stats; }
            tree.cache = cache;
            tree.changed_scratch = changed;
            tree.kept_boxes_scratch = kept_boxes;
            tree.sub_stack = sub_stack;
            TreeUpdate { nodes: out, tree: full.then(|| self.a11y_info()), tree_id: TreeId::ROOT, focus }
        };
        if !focus_only && !scrolled_only && let Some(tree) = self.host.a11y_mut() { tree.sync_gauge(); }
        #[cfg(test)]
        self.a11y_check_sent();
        Some(update)
    }

    /// Tests: what was sent is what a whole build gives now.
    #[cfg(test)]
    fn a11y_check_sent(&self) {
        if !CHECK_SENT.get() { return; }
        let Some(tree) = self.host.a11y() else { return };
        let whole = self.accessibility_tree();
        assert_eq!(whole.nodes.len(), tree.sent.len(), "the sent tree has the whole tree's nodes");
        for (id, node) in &whole.nodes {
            let sent = tree.sent.get(&id.0).map(|s| &s.node);
            assert_eq!(sent, Some(node), "node {id:?} changed without its fingerprint");
        }
    }

    /// The accessibility focus in the sent tree.
    fn a11y_focus_now(&self) -> AkId {
        if let Some(id) = self.host.a11y().and_then(|t| t.proxy_focus) { return id; }
        let Some(i) = self.focused_index() else { return ROOT };
        let n = &self.tree.nodes[i];
        let id = self.link_focus().filter(|&k| n.text.as_ref().is_some_and(|t| k < t.cold.links.len()))
            .map_or(element_id(n.id), |k| link_id(n.id, k));
        let sent = self.host.a11y().is_some_and(|t| t.sent.contains_key(&id.0));
        if sent { id } else { ROOT }
    }

    /// The whole tree now, whether or not a client listens: `--tree` and tests read it.
    pub fn accessibility_tree(&self) -> TreeUpdate {
        let modal_mask = self.a11y_modal_mask();
        let rels = super::key_index::Relations::with_modal_mask(modal_mask.as_ref());
        let found = self.a11y_walk(modal_mask.as_ref(), &rels);
        let name = self.host.a11y().map_or("", |t| t.name.as_str());
        let mut nodes: Vec<(AkId, AkNode)> = self.a11y_build(found.as_view(), &vec![true; found.slots.len()], name, false, &rels).into_iter().map(|(id, n, _)| (id, n)).collect();
        for &(i, w, _) in &found.long_fields {
            nodes.extend(self.a11y_build_lines_box(i, &w));
        }
        TreeUpdate { nodes, tree: Some(self.a11y_info()), tree_id: TreeId::ROOT, focus: found.focus }
    }

    /// [`Runtime::accessibility_tree`] as nested JSON, as `--tree` writes it under
    /// `"accessibility"`: each node's role, key, name, value, states, actions and bounds in
    /// window points. Tests assert on it.
    pub fn accessibility_json(&self) -> serde_json::Value {
        crate::a11y::dump::json(&self.accessibility_tree(), false)
    }

    fn a11y_info(&self) -> TreeInfo {
        TreeInfo { root: ROOT, toolkit_name: Some("Rune".into()), toolkit_version: Some(env!("CARGO_PKG_VERSION").into()) }
    }

    #[inline]
    fn a11y_focus_hash(&self) -> u64 {
        self.kbd.focus.path().map_or(0, hash_str) ^ self.link_focus().map_or(0, |k| k as u64 + 1) << 48
    }

    #[inline]
    fn a11y_caret_sel_hash(&self) -> u64 {
        self.caret_browse_endpoints().map_or(0, |(h, ai, a, fi, f)| {
            let row = self.a11y_caret_active_descendant(h).map_or(0, |r| self.tree.nodes[r].id.0);
            mix(mix(mix(mix(mix(self.tree.nodes[h].id.0, self.tree.nodes[ai].id.0), a as u64), self.tree.nodes[fi].id.0), f as u64), row)
        })
    }

    /// Drawn boxes and ancestor scroll shifts inside `El::a11y_clip` viewports, so paint-only
    /// movement (e.g. `Live<[f32; 2]>`) refreshes clipped bounds. `None` without a viewport.
    fn a11y_clip_geometry(&self) -> Option<u64> {
        let mut clip_root = None;
        let mut clip_geometry = None;
        for (i, n) in self.tree.nodes.iter().enumerate() {
            // In preorder, the first parent before the viewport ends its subtree.
            if clip_root.is_some_and(|root| n.parent.is_none_or(|p| p < root)) { clip_root = None; }
            if clip_root.is_none() && n.a11y.more.as_deref().is_some_and(|m| m.proxy.clip) { clip_root = Some(i); }
            if let Some(root) = clip_root {
                let h = clip_geometry.get_or_insert(0);
                for v in self.paint.drawn[i].into_iter().chain(self.paint.drawn_scale.get(i).copied()) {
                    *h = mix(*h, u64::from(v.to_bits()));
                }
                // Outside the viewport, only its ancestors' scroll transforms affect its clip.
                let ancestors = std::iter::successors(Some(i), |&p| {
                    if i == root { self.tree.nodes[p].parent } else { None }
                });
                for v in ancestors.filter_map(|p| self.a11y_scroll_shift(p)).flatten() {
                    *h = mix(*h, u64::from(v.to_bits()));
                }
            }
        }
        clip_geometry
    }

    fn a11y_stamp(&mut self) -> Stamp {
        let mut scrolls = 0u64;
        for (id, s) in &self.scroll.scrolls {
            scrolls = scrolls.wrapping_add(id.0.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ (s.drawn_x.to_bits() as u64).rotate_left(32) ^ s.drawn.y().to_bits());
        }
        let key = StampKey {
            commits: self.commit.commits,
            live_texts: self.frame.live_text_gen,
            len: self.tree.nodes.len(),
            at: self.tree.nodes.as_ptr() as usize,
        };
        let (mut text_fills, mut text_settled, mut has_clip) = (0u64, 0u64, false);
        let nodes = &self.tree.nodes;
        let drawn = &self.paint.drawn;
        let drawn_scale = &self.paint.drawn_scale;
        if let Some(tree) = self.host.a11y_mut() {
            if tree.stamp_key == Some(key) {
                has_clip = tree.has_a11y_clip;
                for &idx in &tree.stamp_nodes {
                    fold_stamp_node(nodes, drawn, drawn_scale, idx, &mut text_fills, &mut text_settled);
                }
            } else {
                tree.stamp_nodes.clear();
                tree.has_a11y_clip = false;
                for (idx, n) in nodes.iter().enumerate() {
                    if n.a11y.more.as_deref().is_some_and(|m| m.proxy.clip) {
                        tree.has_a11y_clip = true;
                    }
                    if is_stamp_watched(n) {
                        tree.stamp_nodes.push(idx);
                        fold_stamp_node(nodes, drawn, drawn_scale, idx, &mut text_fills, &mut text_settled);
                    }
                }
                has_clip = tree.has_a11y_clip;
                tree.stamp_key = Some(key);
            }
        }
        #[cfg(test)]
        if CHECK_SENT.get() {
            let (mut ref_fills, mut ref_settled) = (0u64, 0u64);
            for idx in 0..self.tree.nodes.len() {
                fold_stamp_node(&self.tree.nodes, &self.paint.drawn, &self.paint.drawn_scale, idx, &mut ref_fills, &mut ref_settled);
            }
            assert_eq!((text_fills, text_settled), (ref_fills, ref_settled), "cached stamp_nodes diverged from full node scan");
        }
        let focus = self.a11y_focus_hash();
        let caret_sel = self.a11y_caret_sel_hash();
        let clip_geometry = has_clip.then(|| self.a11y_clip_geometry()).flatten();
        Stamp {
            commits: self.commit.commits,
            live_texts: self.frame.live_text_gen,
            scrolls,
            clip_geometry,
            text_fills,
            text_settled,
            focus,
            caret_sel,
            animating: self.animating,
            viewport: (self.viewport.0.to_bits(), self.viewport.1.to_bits(), self.env.scale.to_bits()),
            name: self.host.window_title.current().map_or(0, hash_str),
            tooltip: self.help_tooltip().map_or(0, |(t, r)| mix(hash_str(t), r[0].to_bits() as u64 ^ (r[1].to_bits() as u64) << 32)),
            announced: self.host.announcement.said(),
        }
    }

    #[cfg(test)]
    pub(super) fn a11y_stamp_nodes_len(&self) -> usize {
        self.host.a11y().map_or(0, |t| t.stamp_nodes.len())
    }

    #[cfg(test)]
    pub(super) fn a11y_walk_builds_key_index(&self) -> bool {
        let modal_mask = self.a11y_modal_mask();
        let rels = super::key_index::Relations::with_modal_mask(modal_mask.as_ref());
        let found = self.a11y_walk(modal_mask.as_ref(), &rels);
        let _built = self.a11y_build(found.as_view(), &vec![true; found.slots.len()], "NoRel", false, &rels);
        rels.is_built()
    }

    #[cfg(test)]
    pub(super) fn a11y_last_walk_stats(&self) -> cache::A11yWalkStats {
        self.host.a11y().map_or_else(Default::default, |t| t.last_stats)
    }
}

#[inline]
fn is_stamp_watched(n: &crate::runtime::Node) -> bool {
    !n.is_secure()
        && (n.input.is_some()
            || matches!(n.text_layout, Some(crate::text::TextLayout::Paragraphs(_)))
            || n.text.as_deref().is_some_and(|t| t.positioned().is_some()))
}

#[inline]
fn fold_stamp_node(
    nodes: &[crate::runtime::Node],
    drawn: &[[f32; 4]],
    drawn_scale: &[f32],
    idx: usize,
    text_fills: &mut u64,
    text_settled: &mut u64,
) {
    let n = &nodes[idx];
    if n.is_secure() { return; }
    if let Some(tl) = &n.text_layout {
        if n.input.is_some() {
            *text_fills = mix(*text_fills, tl.address() as u64);
        }
        if let crate::text::TextLayout::Paragraphs(p) = tl {
            *text_settled = mix(mix(*text_settled, n.id.0), u64::from(p.waiting()));
        }
    } else if n.text.as_deref().is_some_and(|t| t.positioned().is_some()) {
        let d = drawn[idx];
        let z = drawn_scale.get(idx).copied().unwrap_or(1.0);
        *text_settled = mix(
            mix(*text_settled, n.id.0),
            mix(u64::from(z.to_bits()), u64::from(d[2].to_bits()) ^ (u64::from(d[3].to_bits()) << 32)),
        );
    }
}
