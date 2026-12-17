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

#![cfg_attr(not(feature = "text-edit"), allow(dead_code, unused_imports))]

use rune_a11y::{Node as AkNode, NodeId as AkId, Rect as AkRect, Role, TreeId, TreeInfo, TreeUpdate, UpdateKind};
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
#[cfg(test)]
mod shared_tests;
mod stamp;
mod update;
mod walk;

use stamp::{Stamp, StampKey};

#[cfg(test)]
pub(crate) use cache::A11yWalkStats;
pub(crate) use cache::input_focus_hash_impl;
pub(crate) use stamp::focused_input_hash_impl;
pub(super) use scroll::is_transform_container;
#[doc(hidden)]
pub use update::TreeCommitTarget;
pub(super) use update::{BoundsMode, sync_in_place, update_with_revision};
pub(crate) use walk::virtual_set_pos;
pub(super) use walk::own_content_print;

/// The window or overlay itself.
pub(crate) const ROOT: AkId = AkId(1);
/// The help tooltip Rune draws, when one shows.
pub(crate) const TOOLTIP: AkId = AkId(2);
/// `Tx::announce`'s live region.
pub(crate) const ANNOUNCER: AkId = AkId(3);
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
pub(crate) fn link_id(id: NodeId, k: usize) -> AkId { AkId((id.0 << SUB) | (LINK_BASE + k as u64).min(BLOCK_BASE - 1)) }
/// A rich-text block container (such as a `Block::Heading` wrapper around its `TextRun`s).
pub(super) fn block_id(id: NodeId, k: usize) -> AkId { AkId((id.0 << SUB) | (BLOCK_BASE + k as u64).min(ICON_BASE - 1)) }
/// A named inline icon (`InlineIcon::label`), by its pill's index.
pub(super) fn icon_id(id: NodeId, k: usize) -> AkId { AkId((id.0 << SUB) | (ICON_BASE + k as u64).min((1 << SUB) - 1)) }
/// The runtime node an AccessKit id names, and which of its own nodes: 0 the element, a line
/// `1..LINK_BASE`, a link `LINK_BASE..BLOCK_BASE`, a block `BLOCK_BASE..ICON_BASE`, a named inline icon from `ICON_BASE`.
pub(crate) fn split_id(id: AkId) -> (NodeId, u64) { (NodeId(id.0 >> SUB), id.0 & ((1 << SUB) - 1)) }
pub(super) fn sub_link(sub: u64) -> Option<usize> { (LINK_BASE..BLOCK_BASE).contains(&sub).then(|| (sub - LINK_BASE) as usize) }

/// Whether `id` is a top-level sent node (an element slot, `ROOT`, `TOOLTIP`, or `ANNOUNCER`)
/// rather than an element-owned sub-node (line, `lines_box`, link, block, or inline icon).
#[inline]
pub(super) const fn is_top_sent_id(id: u64) -> bool {
    (id & ((1 << SUB) - 1)) == 0 || id == ROOT.0 || id == TOOLTIP.0 || id == ANNOUNCER.0
}

/// An activated tree: what the platform adapter holds, to diff the next update against.
#[derive(Default)]
pub(crate) struct A11yTree {
    /// Single canonical `rune_a11y::A11yTree` shared directly with the active platform adapter.
    pub(crate) shared: rune_a11y::SharedA11yTree,
    /// Incrementally maintained count of top-level nodes (`is_top_sent_id`) currently in `shared`.
    top_count: usize,
    /// Spoken-content signatures for active live-region roots (`0` entries when no live regions exist).
    live_sigs: HashMap<u64, u64>,
    /// Last emitted `text_sub_print` per element id with non-`lines_box` sub-nodes, allowing
    /// `walk::build` to skip `text::text_nodes` when only non-text parent attributes changed.
    sub_prints: HashMap<u64, u64>,
    /// Bounded LRU cache of local shaped `Arc<[Line]>` slices for plain text nodes.
    pub(super) line_cache: std::cell::RefCell<text::LineCache>,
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
    /// Incrementally maintained sum of `ResolvedRels::heap_bytes()` across `scroll_rels`.
    scroll_rels_heap_bytes: usize,
    /// Indices of non-secure nodes that [`stamp::compute`] reads (text inputs, lazy `Paragraphs`
    /// layouts, and positioned text), reused across turns while `stamp_key` holds.
    stamp_nodes: Vec<usize>,
    stamp_key: Option<StampKey>,
    /// Cached across turns matching `stamp_key`: avoids scanning nodes when no `El::a11y_clip` exists.
    has_a11y_clip: bool,
    stamp: Option<Stamp>,
    /// `PaintState::drawn_gen()` at the last emitted update, used to skip full walks in `O(1)`
    /// when `Stamp::animating` flips without any drawn geometry or scale change.
    drawn_gen: u64,
    /// Single-turn cache shared between `dirty_state_for_turn` and `stamp::compute`.
    urgent_cache: std::cell::Cell<Option<(stamp::UrgentPropsKey, u64, u64)>>,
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
        self.shared.read().contains_node(id)
    }

    #[inline]
    pub(crate) fn prev_walk_nodes_gen(&self) -> u64 {
        self.cache.prev_nodes_gen()
    }

    fn shrink_buffers(&mut self) {
        {
            let mut s = self.shared.write();
            let cap = cache::target_cap(s.node_count(), 64);
            if s.nodes_capacity() > crate::runtime::hash_usable_cap(cap) {
                s.shrink_nodes_to(cap);
            }
            s.shrink_scratch_if_oversized();
        }
        let sp = cache::target_cap(self.sub_prints.len(), 16);
        if self.sub_prints.capacity() > crate::runtime::hash_usable_cap(sp) { self.sub_prints.shrink_to(sp); }
        let ls = cache::target_cap(self.live_sigs.len(), 8);
        if self.live_sigs.capacity() > crate::runtime::hash_usable_cap(ls) { self.live_sigs.shrink_to(ls); }
        self.line_cache.borrow_mut().clear_and_shrink();
        let sc = cache::target_cap(self.scrollers.len(), 16);
        if self.scrollers.capacity() > sc { self.scrollers.shrink_to(sc); }
        let st = cache::target_cap(self.sticky_nodes.len(), 16);
        if self.sticky_nodes.capacity() > st { self.sticky_nodes.shrink_to(st); }
        let lf = cache::target_cap(self.long_fields.len(), 16);
        if self.long_fields.capacity() > lf { self.long_fields.shrink_to(lf); }
        let sn = cache::target_cap(self.stamp_nodes.len(), 16);
        if self.stamp_nodes.capacity() > sn { self.stamp_nodes.shrink_to(sn); }
        let lm = cache::target_cap(self.live_modal.len(), 16);
        if self.live_modal.capacity() > lm { self.live_modal.shrink_to(lm); }
        let sr = cache::target_cap(self.scroll_rels.len(), 8);
        if self.scroll_rels.capacity() > crate::runtime::hash_usable_cap(sr) { self.scroll_rels.shrink_to(sr); }
        self.cache.rest();
        self.changed_scratch.clear(); if self.changed_scratch.capacity() > 64 { self.changed_scratch.shrink_to(0); }
        self.kept_boxes_scratch.clear(); if self.kept_boxes_scratch.capacity() > 16 { self.kept_boxes_scratch.shrink_to(16); }
        self.sub_stack.clear(); if self.sub_stack.capacity() > 32 { self.sub_stack.shrink_to(32); }
    }

    /// Reclaims oversized canonical tree and `WalkCache` buffers with 2x capacity hysteresis
    /// (shrinking down to ~1.25x live length whenever capacity exceeds `max(len * 2, 512)`), and
    /// releases oversized transient per-walk scratch buffers when `idle` (avoiding reallocation
    /// churn during active animation walks).
    pub(super) fn shrink_if_oversized(&mut self, idle: bool) {
        let shared_oversized = {
            let s = self.shared.read();
            s.nodes_capacity() > s.node_count().saturating_mul(2).max(512)
        };
        if shared_oversized || self.cache.is_oversized() {
            self.shrink_buffers();
        } else if idle {
            self.cache.release_oversized_scratch();
        }
    }

    pub(crate) fn rest(&mut self) {
        self.shrink_buffers();
        self.sync_gauge();
    }

    #[cfg(test)]
    pub(crate) fn gauge_bytes(&self) -> usize { self.gauge.bytes() }

    pub(super) fn sync_gauge(&mut self) {
        if !procwatch::gauges_enabled() { return; }
        let shared_bytes = self.shared.read().heap_bytes();
        let own = self.sub_prints.capacity() * std::mem::size_of::<(u64, u64)>()
            + self.live_sigs.capacity() * std::mem::size_of::<(u64, u64)>()
            + self.line_cache.borrow().heap_bytes()
            + self.scrollers.capacity() * std::mem::size_of::<(usize, Walk)>()
            + self.sticky_nodes.capacity() * std::mem::size_of::<(usize, [f64; 2])>()
            + self.long_fields.capacity() * std::mem::size_of::<usize>()
            + self.stamp_nodes.capacity() * std::mem::size_of::<usize>()
            + self.live_modal.capacity() * std::mem::size_of::<(u64, ModalLive)>()
            + self.scroll_rels.capacity() * std::mem::size_of::<(usize, ResolvedRels)>()
            + self.scroll_rels_heap_bytes
            + self.changed_scratch.capacity()
            + self.kept_boxes_scratch.capacity() * std::mem::size_of::<AkId>()
            + self.sub_stack.capacity() * std::mem::size_of::<u64>()
            + self.name.capacity();
        self.gauge.set(shared_bytes + own + self.cache.heap_bytes());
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
        let shared = self.shared.read();
        let mut keep = rune_core::fx::FxHashSet::default();
        for &(id, _) in found.modal_hidden_live {
            match self.live_modal.get(&id).copied() {
                Some(ModalLive::Hidden(_)) => { keep.insert(id); }
                Some(ModalLive::Muted(sig)) => {
                    self.live_modal.insert(id, ModalLive::Hidden(sig));
                    keep.insert(id);
                }
                None => {
                    if let Some(prev_sig) = self.live_sigs.get(&id).copied() {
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
                ModalLive::Hidden(prev_sig) if cur_sig == prev_sig && !shared.contains_node(AkId(id)) => {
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
#[doc(hidden)]
pub struct Changes {
    pub structure: bool,
    pub moved: bool,
}

/// Bit-packed inherited flags carried by [`Walk`] so [`Walk`] stays `<= 80 B` (keeping
/// `cache::hash::InhState <= 96 B`).
#[derive(Clone, Copy, Default, PartialEq, Eq)]
#[repr(transparent)]
pub(super) struct WalkFlags(pub(super) u16);

impl WalkFlags {
    /// Left out with everything inside it for a non-modal reason (hidden, exiting, secure, ...).
    pub(super) const GONE: u16 = 1 << 0;
    /// Left out solely because an open modal sits above it.
    pub(super) const MODAL_GONE: u16 = 1 << 1;
    /// Inside a scroll viewport, so it can be scrolled into view.
    pub(super) const SCROLLED: u16 = 1 << 2;
    /// This element or an ancestor is sticky (`sticky_top` / `sticky_bottom` / `sticky_left`,
    /// a `Tx::keep_on_screen` hold) or anchored (`El::anchored` / `El::above`), so its
    /// content-space box may move relative to enclosing scroll viewports on scroll.
    pub(super) const IN_STICKY: u16 = 1 << 3;
    /// Inside a secure ancestor: descendants are omitted so a secure container never leaks its
    /// children's text into the tree.
    pub(super) const SECURE: u16 = 1 << 4;
    /// Inside a live, enabled, allowed ancestor with `El::on_a11y_action`.
    pub(super) const DELEGATED_A11Y: u16 = 1 << 5;
    /// Inside an emitted transform-origin container whose `Affine::translate` places its
    /// subtree in container-local coordinates.
    pub(super) const IN_TRANSFORM: u16 = 1 << 6;
    /// Inside a leaf control (`roles::leaf_control`), where `repeats_control` may elide children.
    pub(super) const IN_LEAF_CONTROL: u16 = 1 << 7;
    /// Nearest emitted accessibility ancestor carries a non-empty `language` tag, so a cleared
    /// (`.lang("")`) or `.secure()` descendant must emit `""` to stop native inheritance.
    pub(super) const IN_LANG: u16 = 1 << 8;

    #[inline]
    pub(super) const fn has(self, bit: u16) -> bool {
        (self.0 & bit) != 0
    }

    #[inline]
    pub(super) fn set(&mut self, bit: u16) {
        self.0 |= bit;
    }

    #[inline]
    pub(super) fn set_to(&mut self, bit: u16, on: bool) {
        if on {
            self.0 |= bit;
        } else {
            self.0 &= !bit;
        }
    }

    #[inline]
    pub(super) const fn with(self, bit: u16, on: bool) -> Self {
        Self(if on { self.0 | bit } else { self.0 & !bit })
    }
}

/// One element's place while a tree builds.
#[derive(Clone, Copy, Default)]
pub(crate) struct Walk {
    /// Index into the walk's slots of the nearest ancestor in the tree (0: the root).
    slot: usize,
    /// How far the scroll viewports above carried it, x and y in points: added back so its
    /// bounds stay in its viewport's content space.
    pub(super) shift: [f64; 2],
    /// Vertical window-space clip band from clipping/scrolling ancestors, for a long field's
    /// drawn-line geometry.
    pub(super) clip_y: [f32; 2],
    /// Unrounded `El::a11y_clip` viewport intersection in window points (with `x0 > x1` or
    /// `y0 > y1` representing disjoint nested viewports).
    pub(super) clip: Option<AkRect>,
    /// Inherited walk state flags.
    pub(super) flags: WalkFlags,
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
    text_sub_print: u64,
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
    let mut h = rune_core::fx::FxHasher::default();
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
    host.materialize_eager_scroll_culls();
    let view = host.view();
    let first = view.a11y().is_none();
    let stale = view.needs_commit() || view.commits() == 0;
    let tree = host.a11y_or_insert();
    tree.shared = rune_a11y::SharedA11yTree::empty();
    tree.top_count = 0;
    tree.live_sigs.clear();
    tree.sub_prints.clear();
    tree.full = true;
    tree.stamp = None;
    tree.stamp_key = None;
    tree.drawn_gen = 0;
    tree.urgent_cache.set(None);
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

/// Commit causes eligible for streaming or background poll accessibility pacing when no input
/// or layout reset ran.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
const PACED_COMMIT_WHY: u16 =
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

/// Whether a runtime view commit arrived since the last published accessibility stamp (or no
/// baseline stamp has been published yet).
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[inline]
pub(super) fn has_pending_commit(view: SemanticView<'_>) -> bool {
    view.a11y()
        .and_then(|t| t.stamp.as_ref())
        .is_none_or(|last| last.commits != view.commits())
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[inline]
fn is_streaming_commit(view: SemanticView<'_>) -> bool {
    let why = view.a11y_commit_why();
    streaming_active(view)
        && why != 0
        && (why & CommitWhy::INPUT) == 0
        && (why & !PACED_COMMIT_WHY) == 0
}

/// Whether the accumulated commit causes since the last accessibility sync came from an
/// unprompted `poll()` or `RetainedRegion` update with no user input or layout reset.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[inline]
pub(super) fn is_background_poll_commit(view: SemanticView<'_>) -> bool {
    let why = view.a11y_commit_why();
    let background_trigger = CommitWhy::POLL | CommitWhy::RETAINED;
    (why & background_trigger) != 0
        && (why & CommitWhy::INPUT) == 0
        && (why & !PACED_COMMIT_WHY) == 0
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
fn urgent_non_commit(view: SemanticView<'_>, last: &Stamp) -> bool {
    let ann = view.announcement();
    last.live_texts != view.live_text_gen()
        || last.announced != ann.said()
        || ann.has_queued()
        || last.focus != stamp::focus_hash(view)
        || last.modal != view.modal_signature()
        || last.caret_sel != stamp::caret_sel_hash(view)
        || last.input_edit != stamp::focused_input_hash(view)
}

/// Classification of pending accessibility dirtiness for desktop sync pacing.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct DirtyState {
    /// Activation, held announcement, discrete semantic user input commit (`CommitWhy::INPUT`
    /// outside active pointer/app drag when node topology, roles, visibility, or labels/text
    /// changed), focus/proxy-focus move, modal/menu toggle, focused input value/selection edit,
    /// caret-browse selection edit, live-text edit, live-region update, or `Tx::announce` —
    /// flushes immediately (0 ms) even during active motion.
    pub(crate) urgent_semantic_dirty: bool,
    /// Layout, motion, scroll, or bounds change — held in `throttle::State::Defer` during
    /// active motion until motion settles (bounded by `throttle::MOTION_MAX_DEFER`).
    pub(crate) geometry_dirty: bool,
}

/// Dirty classification separating urgent semantic mutations from geometry/motion updates.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn dirty_state(view: SemanticView<'_>) -> DirtyState {
    dirty_state_for_turn(view, false)
}

/// Dirty classification for a paced desktop turn, where `dragging` indicates active pointer
/// capture or app/external drag so geometry-only drag frames (such as pane-resize drags carrying
/// `CommitWhy::INPUT`) stay deferred in `throttle::State::Defer` unless an urgent AT state
/// changed.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(super) fn dirty_state_for_turn(view: SemanticView<'_>, dragging: bool) -> DirtyState {
    let Some(tree) = view.a11y() else { return DirtyState::default() };
    let nodes = view.nodes();
    if view.drawn().len() != nodes.len() || nodes.is_empty() {
        return DirtyState::default();
    }
    if tree.full || tree.held {
        return DirtyState { urgent_semantic_dirty: true, geometry_dirty: false };
    }
    let Some(last) = tree.stamp.as_ref() else {
        return DirtyState { urgent_semantic_dirty: true, geometry_dirty: false };
    };
    if urgent_non_commit(view, last) {
        return DirtyState { urgent_semantic_dirty: true, geometry_dirty: false };
    }
    if last.commits != view.commits() {
        let (urgent_props, semantic_content) = stamp::urgent_and_semantic_hashes(view);
        let discrete_input_semantic = !dragging
            && (view.a11y_commit_why() & CommitWhy::INPUT) != 0
            && last.semantic_content != semantic_content;
        if last.urgent_props != urgent_props || discrete_input_semantic {
            return DirtyState { urgent_semantic_dirty: true, geometry_dirty: false };
        }
    }
    let vp = view.viewport();
    let vp_bits = (vp.0.to_bits(), vp.1.to_bits(), view.scale().to_bits());
    let geometry_dirty = view.motion_active()
        || tree.drawn_gen == 0
        || last.commits != view.commits()
        || last.nodes_gen != view.nodes_gen()
        || last.exiting_len != view.exiting_len()
        || last.live_layout != view.live_layout_gen()
        || last.animating != view.animating()
        || last.viewport != vp_bits;
    DirtyState { urgent_semantic_dirty: false, geometry_dirty }
}

/// `O(1)` urgency check reusing an already-computed [`DirtyState`] so paced desktop syncs avoid
/// scanning dirty state twice.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(super) fn urgent_from_dirty(view: SemanticView<'_>, dirty: DirtyState) -> bool {
    if dirty.urgent_semantic_dirty {
        return true;
    }
    if view.non_streaming_motion_active() {
        return false;
    }
    let Some(last) = view.a11y().and_then(|t| t.stamp.as_ref()) else {
        return false;
    };
    last.commits != view.commits() && !is_streaming_commit(view)
}

/// `O(1)` check for changes that must flush immediately to desktop AccessKit even while
/// scroll, drag, or streaming text-growth motion is active: activation, held announcement,
/// non-streaming commit (or any input commit), live-text change, focus or link-focus move,
/// modal toggle, caret-browse selection change, `Tx::announce`, or `El::a11y_focused` /
/// `El::a11y_modal` / live-region change.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn urgent(view: SemanticView<'_>) -> bool {
    urgent_from_dirty(view, dirty_state(view))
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
    update_with_revision(host, BoundsMode::Emit).map(|(upd, _)| upd)
}

/// The accessibility focus in the sent tree.
pub(super) fn focus_now(view: SemanticView<'_>) -> AkId {
    if let Some(id) = view.a11y().and_then(|t| t.proxy_focus) { return id; }
    let Some(i) = view.focused_index() else { return ROOT };
    let n = &view.nodes()[i];
    let id = view.link_focus().filter(|&k| n.text().is_some_and(|t| k < t.cold.links.len()))
        .map_or(element_id(n.id), |k| link_id(n.id, k));
    let sent = view.a11y().is_some_and(|t| t.contains_sent(id));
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
        .map(|b| (b.id, b.node))
        .collect();
    for &(i, w, _) in &found.long_fields {
        nodes.extend(text::build_lines_box(view, i, &w));
    }
    TreeUpdate { nodes, tree: Some(tree_info()), tree_id: TreeId::ROOT, focus: found.focus, kind: UpdateKind::Full }
}

/// [`accessibility_tree`] as nested JSON, as `--tree` writes it under `"accessibility"`.
#[cfg(any(feature = "json", target_arch = "wasm32", test))]
pub(crate) fn accessibility_json(view: SemanticView<'_>) -> serde_json::Value {
    super::dump::json(&accessibility_tree(view), false)
}

fn tree_info() -> TreeInfo {
    TreeInfo { root: ROOT, toolkit_name: Some("Rune"), toolkit_version: Some(env!("CARGO_PKG_VERSION")) }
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
pub(crate) fn sent_and_cache_capacity(view: SemanticView<'_>) -> (usize, usize) {
    view.a11y()
        .map_or((0, 0), |t| (t.shared.read().nodes_capacity(), t.cache.nodes_capacity()))
}

#[cfg(test)]
pub(super) fn last_scroll_built_key_index(view: SemanticView<'_>) -> bool {
    view.a11y().is_some_and(|t| t.last_scroll_built_key_index)
}

#[cfg(test)]
pub(super) fn cache_by_id_capacity(view: SemanticView<'_>) -> usize {
    view.a11y().map_or(0, |t| t.cache.by_id_capacity())
}
