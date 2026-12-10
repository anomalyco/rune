//! The runtime's elements as an accessibility tree, built only while an assistive client listens
//! (`tree::activate`). A turn that changed nothing the tree reads costs one stamp comparison with
//! zero heap allocations. Otherwise one walk over the elements finds the tree's nodes and a
//! fingerprint of everything each node shows (its own state, its children, the text a reader names
//! it by); only the nodes whose fingerprint moved are built and sent, under a monotonic
//! [`SemanticRevision`].
//!
//! Bounds are the elements' drawn boxes in points under a root that scales them to physical
//! pixels. A scroll viewport carries its offset as its own transform, so scrolling changes one
//! node, not every row under it.

use accesskit::{Node as AkNode, NodeId as AkId, Rect as AkRect, Role, TreeId, TreeInfo, TreeUpdate};
use rune_motion::NodeId;

use super::key_index::{Relations, ResolvedRels};
use super::node;
use super::semantic::SemanticRevision;
use super::text;
use crate::runtime::{AnimSource, CommitWhy, HashMap};
use crate::runtime::semantic::{SemanticHost, SemanticView};

mod cache;
#[cfg(test)]
mod cache_tests;
mod scroll;
mod sent;
mod stamp;
mod walk;

use sent::Sent;
use stamp::{Stamp, StampKey};

#[cfg(test)]
pub(crate) use cache::A11yWalkStats;
pub(crate) use walk::virtual_set_pos;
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

/// An activated tree: what the platform adapter holds, to diff the next update against.
#[derive(Default)]
pub(crate) struct A11yTree {
    /// Compact metadata per sent node: its fingerprint, pass, children, bounds, rare scroll/live
    /// fields, and 128-bit content hash (without retaining cloned `accesskit::Node` payloads).
    sent: HashMap<u64, Sent>,
    /// Counts updates, to find nodes an update no longer has.
    pass: u32,
    /// Latest [`SemanticRevision`] emitted by this active tree (`NONE` until first update).
    revision: SemanticRevision,
    /// [`SemanticRevision`] of the most recent `Full` / `Reset` emission on this tree.
    reset_revision: SemanticRevision,
    /// The last walk's scroll viewports (node index and place), which a turn that only
    /// scrolled rebuilds alone.
    scrollers: Vec<(usize, Walk)>,
    /// Emitted non-scroller nodes inside a sticky element's subtree, paired with their last
    /// content-space origin `[drawn[0] + shift[0], drawn[1] + shift[1]]`. Updated directly on
    /// `scrolled_only` turns so sticky headers never force a full walk.
    sticky_nodes: Vec<(usize, [f64; 2])>,
    /// The last walk's long fields, whose `lines_box_id` containers rebuild on scroll or lazy fill
    /// without rebuilding the field node or copying its value.
    long_fields: Vec<usize>,
    /// Pre-resolved keyed/portal relation targets for scrollers and sticky nodes so `scrolled_only`
    /// rebuilds stay O(1) without constructing a `KeyIndex`.
    scroll_rels: HashMap<usize, ResolvedRels>,
    /// Indices of non-secure nodes that [`stamp::compute`] reads (text inputs, lazy `Paragraphs`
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
    #[cfg(test)]
    last_scroll_built_key_index: bool,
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
    #[inline]
    pub(super) const fn revision(&self) -> SemanticRevision {
        self.revision
    }

    #[inline]
    pub(super) const fn reset_revision(&self) -> SemanticRevision {
        self.reset_revision
    }

    #[inline]
    pub(super) const fn is_full_pending(&self) -> bool {
        self.full
    }

    #[inline]
    pub(super) fn contains_sent(&self, id: AkId) -> bool {
        self.sent.contains_key(&id.0)
    }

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
        let sr = (self.scroll_rels.len().saturating_mul(2)).max(8);
        if self.scroll_rels.capacity() > sr { self.scroll_rels.shrink_to(sr); }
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
        let sent_nodes: usize = self.sent.values().map(Sent::heap_bytes).sum();
        let own = self.scrollers.capacity() * std::mem::size_of::<(usize, Walk)>()
            + self.sticky_nodes.capacity() * std::mem::size_of::<(usize, [f64; 2])>()
            + self.long_fields.capacity() * std::mem::size_of::<usize>()
            + self.stamp_nodes.capacity() * std::mem::size_of::<usize>()
            + self.live_modal.capacity() * std::mem::size_of::<(u64, ModalLive)>()
            + self.scroll_rels.capacity() * std::mem::size_of::<(usize, ResolvedRels)>()
            + self.scroll_rels.values().map(ResolvedRels::heap_bytes).sum::<usize>()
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
                    if let Some(prev_sig) = self.sent.get(&id).and_then(Sent::live_sig) {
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

/// One element's place while a tree builds.
#[derive(Clone, Copy, Default)]
pub(crate) struct Walk {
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

/// An assistive client asked for this surface's tree: the next update holds all of it.
/// On the first activation while the last frame is out of date or unbuilt, record that one
/// covered wake must build the view once so the initial tree is current.
pub(crate) fn activate(host: &mut SemanticHost<'_>, name: &str) {
    let view = host.view();
    let first = view.a11y().is_none();
    let stale = view.needs_commit() || view.commits() == 0;
    let tree = host.a11y_or_insert();
    tree.full = true;
    tree.stamp = None;
    tree.stamp_key = None;
    if first && stale { tree.activation_build = true; }
    name.clone_into(&mut tree.name);
    if view_changed(host.view()) { host.invalidate(); }
}

/// Whether first activation still owes one view build while covered.
pub(crate) fn activation_build_pending(view: SemanticView<'_>) -> bool {
    view.a11y().is_some_and(|t| t.activation_build)
}

/// Clears the first-activation covered-build debt once a frame has committed.
pub(crate) fn clear_activation_build(host: &mut SemanticHost<'_>) {
    if let Some(tree) = host.a11y_mut() {
        tree.activation_build = false;
    }
}

/// Nobody listens any more: drop the tree, expire pending proxy/revisioned actions, and stop
/// building updates. The runtime's monotonic revision counter is retained so a later activation
/// starts at a strictly higher [`SemanticRevision`].
pub(crate) fn deactivate(host: &mut SemanticHost<'_>) {
    if host.a11y().is_none() { return; }
    host.deactivate_a11y();
    host.clear_a11y_proxy_actions();
    host.clear_revisioned_a11y_actions();
    if view_changed(host.view()) { host.invalidate(); }
}

/// Whether a view that called `Cx::a11y_active` last saw a different active state.
pub(crate) fn view_changed(view: SemanticView<'_>) -> bool {
    view.a11y_view_seen().is_some_and(|seen| seen != view.a11y().is_some())
}

/// Whether an assistive client has activated this runtime's accessibility tree.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[inline]
pub(crate) fn active(view: SemanticView<'_>) -> bool { view.a11y().is_some() }

/// Commit causes eligible for streaming accessibility pacing when no input or layout reset ran.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
const STREAMING_COMMIT_WHY: u16 =
    CommitWhy::POLL | CommitWhy::RETAINED | CommitWhy::VIRTUAL | CommitWhy::DIRTY;

/// Animation sources identifying active streaming text growth or word reveal.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
const STREAMING_ANIM_SOURCES: u16 = AnimSource::GROWTH | AnimSource::REVEAL;

/// Whether streaming text growth or reveal animation is currently active.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[inline]
pub(crate) fn streaming_active(view: SemanticView<'_>) -> bool {
    view.anim_sources() & STREAMING_ANIM_SOURCES != 0
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[inline]
fn is_streaming_commit(view: SemanticView<'_>) -> bool {
    let why = view.a11y_commit_why();
    streaming_active(view)
        && why != 0
        && (why & CommitWhy::INPUT) == 0
        && (why & !STREAMING_COMMIT_WHY) == 0
}

/// `O(1)` check for changes that must flush immediately to desktop AccessKit even while
/// scroll, drag, or streaming text-growth motion is active: activation, held announcement,
/// non-streaming commit (or any input commit), live-text change, focus or link-focus move,
/// modal toggle, caret-browse selection change, or `Tx::announce`.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn urgent(view: SemanticView<'_>) -> bool {
    let Some(tree) = view.a11y() else { return false };
    let nodes = view.nodes();
    if view.drawn().len() != nodes.len() || nodes.is_empty() {
        return false;
    }
    if tree.full || tree.held {
        return true;
    }
    let Some(last) = tree.stamp.as_ref() else {
        return true;
    };
    let ann = view.announcement();
    if last.live_texts != view.live_text_gen()
        || last.announced != ann.said()
        || ann.has_queued()
        || last.focus != stamp::focus_hash(view)
        || last.modal != view.modal_signature()
        || last.caret_sel != stamp::caret_sel_hash(view)
    {
        return true;
    }
    last.commits != view.commits() && !is_streaming_commit(view)
}

/// Whether live region `id` is temporarily muted after returning unchanged from behind a modal.
pub(super) fn live_muted(view: SemanticView<'_>, id: AkId) -> bool {
    view.a11y().is_some_and(|t| t.is_live_muted(id))
}

/// What the last update changed that AccessKit doesn't announce.
#[cfg_attr(not(all(feature = "accessibility", target_os = "windows")), allow(dead_code))]
pub(crate) fn changes(view: SemanticView<'_>) -> Changes {
    view.a11y().map_or_else(Changes::default, |t| t.changes)
}

/// Latest published [`SemanticRevision`] on this runtime (`SemanticRevision::NONE` before first
/// update; stays strictly monotonic across deactivation and between `activate()` and its first
/// `update()`).
#[cfg(test)]
#[inline]
pub(crate) fn current_revision(view: SemanticView<'_>) -> SemanticRevision {
    view.last_semantic_revision()
}

/// The AccessKit [`TreeUpdate`] to send the adapter, when active and something it shows changed.
#[cfg(test)]
pub(crate) fn update(host: &mut SemanticHost<'_>) -> Option<TreeUpdate> {
    update_with_revision(host).map(|(upd, _)| upd)
}

/// Builds the incremental or full AccessKit [`TreeUpdate`] and returns it paired with the
/// monotonic [`SemanticRevision`] assigned to this emission, or `None` on an unchanged turn
/// (zero heap allocations).
pub(super) fn update_with_revision(
    host: &mut SemanticHost<'_>,
) -> Option<(TreeUpdate, SemanticRevision)> {
    {
        let view = host.view();
        let nodes = view.nodes();
        if view.a11y().is_none() || view_changed(view) || view.drawn().len() != nodes.len() || nodes.is_empty() {
            return None;
        }
    }
    if !host.a11y().is_some_and(|t| t.held) {
        host.announcement_mut().advance_if_delivered();
    }
    let stamp = stamp::compute(host);
    let (scrolled_only, focus_only) = {
        let view = host.view();
        let tree = view.a11y()?;
        if !tree.full && !tree.held && tree.stamp.as_ref() == Some(&stamp) {
            return None;
        }
        // Only scrolled or lazily shaped waiting paragraphs: regular rows keep their bounds in
        // their viewport's content space, so only scroll viewports, sticky subtrees, and long
        // fields' drawn-line containers update, with zero work proportional to tree size.
        let scrolled_only = !tree.full && !tree.held
            && tree.stamp.as_ref().is_some_and(|s| Stamp { scrolls: stamp.scrolls, text_fills: stamp.text_fills, ..s.clone() } == stamp);
        // Pure focus move when no watched input, descendant-targeted truncation tooltip, live
        // geometry binding, or queued announcement changed: return the new focus id and skip
        // the full walk.
        let focus_only = !scrolled_only
            && !tree.full
            && !tree.held
            && !stamp.animating
            && tree.cache.matches_nodes_gen(view.nodes_gen())
            && !view.announcement().has_queued()
            && tree.stamp.as_ref().is_some_and(|s| !s.animating && Stamp { focus: stamp.focus, ..s.clone() } == stamp)
            && view.link_focus().is_none_or(|k| {
                view.focused_index().is_some_and(|i| tree.sent.contains_key(&link_id(view.nodes()[i].id, k).0))
            })
            && tree.cache.allows_focus_only(view);
        (scrolled_only, focus_only)
    };
    let result = if scrolled_only {
        #[cfg(test)]
        if let Some(tree) = host.a11y_mut() { tree.last_stats = cache::A11yWalkStats::default(); }
        scroll::scrolled(host, stamp)?
    } else if focus_only {
        let (focus, focused_idx) = {
            let view = host.view();
            (focus_now(view), view.focused_index())
        };
        let revision = host.next_semantic_revision();
        let tree = host.a11y_mut()?;
        tree.cache.note_focus_only(focused_idx);
        tree.stamp = Some(stamp);
        tree.changes = Changes::default();
        tree.revision = revision;
        #[cfg(test)]
        { tree.last_stats = cache::A11yWalkStats { focus_only: true, ..Default::default() }; }
        (
            TreeUpdate {
                nodes: Vec::new(),
                tree: None,
                tree_id: TreeId::ROOT,
                focus,
            },
            revision,
        )
    } else {
        let modal_mask = node::modal_mask(host.view());
        let rels = Relations::with_modal_mask(modal_mask.as_ref());
        let (full, held, mut cache, mut changed, mut kept_boxes, mut sub_stack, mut scroll_rels) = {
            let tree = host.a11y_mut()?;
            (
                tree.full,
                // Held words go out with the root, whose node carries the announcer.
                tree.held,
                std::mem::take(&mut tree.cache),
                std::mem::take(&mut tree.changed_scratch),
                std::mem::take(&mut tree.kept_boxes_scratch),
                std::mem::take(&mut tree.sub_stack),
                std::mem::take(&mut tree.scroll_rels),
            )
        };
        let outcome = cache::walk_cached(host.view(), modal_mask.as_ref(), &rels, &mut cache, full, stamp.caret_sel);
        let found = cache.as_view();
        let hold = full && host.view().announcement().recent();
        host.a11y_mut()?.sync_modal_live(found, full);
        let nodes = {
            let view = host.view();
            let tree = view.a11y()?;
            changed.clear();
            changed.reserve(found.slots.len());
            for (k, s) in found.slots.iter().enumerate() {
                let print = if tree.is_live_muted(s.id) { mix(s.print, 1) } else { s.print };
                changed.push(full || (held && k == 0) || tree.sent.get(&s.id.0).is_none_or(|old| old.print != print));
            }
            let mut built = walk::build(view, found, &changed, &tree.name, hold, &rels);
            kept_boxes.clear();
            let rt_nodes = view.nodes();
            for &(i, w, box_print) in found.long_fields {
                let box_id = lines_box_id(rt_nodes[i].id);
                if full || tree.sent.get(&box_id.0).is_none_or(|old| old.print != box_print) {
                    for (id, bnode) in text::build_lines_box(view, i, &w) {
                        built.push((id, bnode, box_print));
                    }
                } else {
                    kept_boxes.push(box_id);
                }
            }
            if outcome.relations_dirty {
                scroll_rels.clear();
            }
            for &i in found.scrollers.iter().map(|(i, _)| i).chain(found.sticky_nodes.iter().map(|(i, _)| i)) {
                if outcome.relations_dirty || !scroll_rels.contains_key(&i) {
                    if let Some(resolved) = Relations::resolve_node(view, i, &rels) {
                        scroll_rels.insert(i, resolved);
                    }
                }
            }
            if !outcome.relations_dirty && !scroll_rels.is_empty() {
                scroll_rels.retain(|&i, _| {
                    found.scrollers.iter().any(|&(s, _)| s == i)
                        || found.sticky_nodes.iter().any(|&(s, _)| s == i)
                });
            }
            built
        };
        if hold {
            host.mark_dirty();
        } else {
            host.announcement_mut().mark_delivered();
            if host.view().announcement().has_queued() {
                host.schedule_immediate_wake();
            }
        }
        let focus = found.focus;
        let revision = host.next_semantic_revision();
        let tree = host.a11y_mut()?;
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
        for (id, built_node, print) in nodes {
            // A text's lines and links come and go with it, and carry its fingerprint.
            match tree.sent.get_mut(&id.0) {
                Some(old) => {
                    structure |= old.children() != built_node.children();
                    moved |= old.bounds() != built_node.bounds()
                        || old.transform() != built_node.transform();
                    old.update_from_node(print, pass, &built_node);
                }
                None => {
                    structure = true;
                    tree.sent.insert(id.0, Sent::from_node(print, pass, None, &built_node));
                }
            }
            out.push((id, built_node));
        }
        for s in found.slots {
            if let Some(old) = tree.sent.get_mut(&s.id.0) { old.set_live_sig(s.live_sig); }
        }
        // Lines, block wrappers and links of unchanged texts stay: mark them seen.
        sub_stack.clear();
        for (s, &is_changed) in found.slots.iter().zip(changed.iter()) {
            if is_changed { continue; }
            if let Some(o) = tree.sent.get(&s.id.0) {
                sub_stack.extend(o.children().iter().map(|c| c.0).filter(|&k| split_id(AkId(k)).1 != 0));
            }
            while let Some(k) = sub_stack.pop() {
                if let Some(old) = tree.sent.get_mut(&k) {
                    old.pass = pass;
                    sub_stack.extend(old.children().iter().map(|c| c.0).filter(|&c| split_id(AkId(c)).1 != 0));
                }
            }
        }
        for &box_id in &kept_boxes {
            sub_stack.clear();
            if let Some(o) = tree.sent.get_mut(&box_id.0) {
                o.pass = pass;
                sub_stack.extend(o.children().iter().map(|c| c.0));
            }
            for &k in &sub_stack {
                if let Some(old) = tree.sent.get_mut(&k) { old.pass = pass; }
            }
        }
        let before = tree.sent.len();
        tree.sent.retain(|_, s| s.pass == pass);
        structure |= tree.sent.len() != before;
        tree.changes = Changes { structure, moved };
        tree.revision = revision;
        if full { tree.reset_revision = revision; }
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
        tree.scroll_rels = scroll_rels;
        tree.changed_scratch = changed;
        tree.kept_boxes_scratch = kept_boxes;
        tree.sub_stack = sub_stack;
        (TreeUpdate { nodes: out, tree: full.then(tree_info), tree_id: TreeId::ROOT, focus }, revision)
    };
    host.clear_a11y_commit_why();
    if !focus_only && !scrolled_only && let Some(tree) = host.a11y_mut() { tree.sync_gauge(); }
    #[cfg(test)]
    check_sent(host.view());
    Some(result)
}

/// Tests: what was sent is what a whole build gives now.
#[cfg(test)]
fn check_sent(view: SemanticView<'_>) {
    if !CHECK_SENT.get() { return; }
    let Some(tree) = view.a11y() else { return };
    let whole = accessibility_tree(view);
    assert_eq!(whole.nodes.len(), tree.sent.len(), "the sent tree has the whole tree's nodes");
    for (id, node) in &whole.nodes {
        let sent = tree.sent.get(&id.0);
        assert!(
            sent.is_some_and(|s| s.matches_node(node)),
            "node {id:?} changed without its fingerprint"
        );
    }
}

/// The accessibility focus in the sent tree.
pub(super) fn focus_now(view: SemanticView<'_>) -> AkId {
    if let Some(id) = view.a11y().and_then(|t| t.proxy_focus) { return id; }
    let Some(i) = view.focused_index() else { return ROOT };
    let n = &view.nodes()[i];
    let id = view.link_focus().filter(|&k| n.text().is_some_and(|t| k < t.cold.links.len()))
        .map_or(element_id(n.id), |k| link_id(n.id, k));
    let sent = view.a11y().is_some_and(|t| t.sent.contains_key(&id.0));
    if sent { id } else { ROOT }
}

/// The whole tree now, whether or not a client listens: `--tree` and tests read it.
pub(crate) fn accessibility_tree(view: SemanticView<'_>) -> TreeUpdate {
    let modal_mask = node::modal_mask(view);
    let rels = Relations::with_modal_mask(modal_mask.as_ref());
    let found = walk::walk(view, modal_mask.as_ref(), &rels);
    let name = view.a11y().map_or("", |t| t.name.as_str());
    let mut nodes: Vec<(AkId, AkNode)> = walk::build(view, found.as_view(), &vec![true; found.slots.len()], name, false, &rels)
        .into_iter()
        .map(|(id, n, _)| (id, n))
        .collect();
    for &(i, w, _) in &found.long_fields {
        nodes.extend(text::build_lines_box(view, i, &w));
    }
    TreeUpdate { nodes, tree: Some(tree_info()), tree_id: TreeId::ROOT, focus: found.focus }
}

/// [`accessibility_tree`] as nested JSON, as `--tree` writes it under `"accessibility"`.
pub(crate) fn accessibility_json(view: SemanticView<'_>) -> serde_json::Value {
    super::dump::json(&accessibility_tree(view), false)
}

fn tree_info() -> TreeInfo {
    TreeInfo { root: ROOT, toolkit_name: Some("Rune".into()), toolkit_version: Some(env!("CARGO_PKG_VERSION").into()) }
}

#[cfg(test)]
pub(crate) fn stamp_nodes_len(view: SemanticView<'_>) -> usize {
    view.a11y().map_or(0, |t| t.stamp_nodes.len())
}

#[cfg(test)]
pub(crate) fn walk_builds_key_index(view: SemanticView<'_>) -> bool {
    let modal_mask = node::modal_mask(view);
    let rels = Relations::with_modal_mask(modal_mask.as_ref());
    let found = walk::walk(view, modal_mask.as_ref(), &rels);
    let _built = walk::build(view, found.as_view(), &vec![true; found.slots.len()], "NoRel", false, &rels);
    rels.is_built()
}

#[cfg(test)]
pub(crate) fn last_walk_stats(view: SemanticView<'_>) -> cache::A11yWalkStats {
    view.a11y().map_or_else(Default::default, |t| t.last_stats)
}

#[cfg(test)]
pub(super) fn last_scroll_built_key_index(view: SemanticView<'_>) -> bool {
    view.a11y().is_some_and(|t| t.last_scroll_built_key_index)
}
