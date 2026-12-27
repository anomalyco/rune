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

use super::key_index::{KeyIndexCache, Relations, ResolvedRels};
use super::node;
use super::semantic::SemanticRevision;
use super::text;
use crate::runtime::{AnimSource, CommitWhy, HashMap};
use crate::a11y_ext::{SemanticHostA11yExt, SemanticViewA11yExt};
use crate::runtime::semantic::{SemanticHost, SemanticView};

#[doc(hidden)] pub mod cache;
#[doc(hidden)] pub mod scratch;
#[doc(hidden)] pub mod scroll;
#[doc(hidden)] pub mod stamp;
#[doc(hidden)] pub mod update;
#[doc(hidden)] pub mod walk;

use stamp::{Stamp, StampKey};

#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub use cache::A11yWalkStats;
#[doc(hidden)] pub use cache::input_focus_hash_impl;
#[doc(hidden)] pub use stamp::focused_input_hash_impl;
#[doc(hidden)] pub use scroll::is_transform_container;
#[doc(hidden)]
pub use update::TreeCommitTarget;
#[doc(hidden)] pub use update::{BoundsMode, prepare_batch, prepare_batch_with_bufs, sync_in_place, update_with_revision};
#[doc(hidden)] pub use walk::virtual_set_pos;
#[doc(hidden)] pub use walk::own_content_print;

#[doc(hidden)] pub use crate::runtime::semantic::hooks::{
    ANNOUNCER, Changes, ROOT, TOOLTIP, element_id, link_id, split_id,
};
#[doc(hidden)] pub use rune_runtime::a11y::tree::{Walk, WalkFlags, rect, round};
/// Bits under an element's id for the nodes it owns: its text's lines, links and named inline
/// icons.
const SUB: u32 = 16;
#[doc(hidden)] pub const LINK_BASE: u64 = 0x8000;
#[doc(hidden)] pub const BLOCK_BASE: u64 = 0xD000;
#[doc(hidden)] pub const ICON_BASE: u64 = 0xF000;
#[doc(hidden)] pub const LINES_BOX_CLASS: &str = "\x1frune-lines";
#[doc(hidden)] pub const LINE_CLASS: &str = "\x1frune-line";

#[doc(hidden)] pub fn line_id(id: NodeId, line: usize) -> AkId { AkId((id.0 << SUB) | (1 + line as u64).min(LINK_BASE - 2)) }
#[doc(hidden)] pub fn lines_box_id(id: NodeId) -> AkId { AkId((id.0 << SUB) | (LINK_BASE - 1)) }
#[doc(hidden)] pub fn drawn_line_id(id: NodeId, line: usize) -> AkId { AkId((id.0 << SUB) | (1 + line as u64).min(LINK_BASE - 2)) }
/// A rich-text block container (such as a `Block::Heading` wrapper around its `TextRun`s).
#[doc(hidden)] pub fn block_id(id: NodeId, k: usize) -> AkId { AkId((id.0 << SUB) | (BLOCK_BASE + k as u64).min(ICON_BASE - 1)) }
/// A named inline icon (`InlineIcon::label`), by its pill's index.
#[doc(hidden)] pub fn icon_id(id: NodeId, k: usize) -> AkId { AkId((id.0 << SUB) | (ICON_BASE + k as u64).min((1 << SUB) - 1)) }
#[doc(hidden)] pub fn sub_link(sub: u64) -> Option<usize> { (LINK_BASE..BLOCK_BASE).contains(&sub).then(|| (sub - LINK_BASE) as usize) }

/// Whether `id` is a top-level sent node (an element slot, `ROOT`, `TOOLTIP`, or `ANNOUNCER`)
/// rather than an element-owned sub-node (line, `lines_box`, link, block, or inline icon).
#[inline]
#[doc(hidden)] pub const fn is_top_sent_id(id: u64) -> bool {
    (id & ((1 << SUB) - 1)) == 0 || id == ROOT.0 || id == TOOLTIP.0 || id == ANNOUNCER.0
}

/// Geometry snapshot recorded on the prior paced turn or sync so trailing settle debounce only
/// extends when geometry actually changes since the previous turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ObservedGeom {
    pub(crate) drawn_gen: u64,
    pub(crate) live_layout: u64,
    pub(crate) exiting_len: usize,
    pub(crate) presence_gen: u64,
    pub(crate) viewport: (u32, u32, u32),
    pub(crate) live_geom_sig: u64,
}

impl ObservedGeom {
    #[inline]
    fn new(view: SemanticView<'_>, live_geom_sig: u64) -> Self {
        let vp = view.viewport();
        Self {
            drawn_gen: view.drawn_gen(),
            live_layout: view.live_layout_gen(),
            exiting_len: view.exiting_len(),
            presence_gen: view.presence_gen(),
            viewport: (vp.0.to_bits(), vp.1.to_bits(), view.scale().to_bits()),
            live_geom_sig,
        }
    }
}

#[inline]
pub(super) fn is_owned_sub_id(id: AkId) -> bool {
    split_id(id).1 != 0 && !is_top_sent_id(id.0)
}

pub(super) fn remove_sent_subtree(
    sent_prints: &mut rune_core::fx::FxHashMap<AkId, u64>,
    sent_sub_children: &mut rune_core::fx::FxHashMap<u64, Vec<AkId>>,
    stack: &mut Vec<AkId>,
    root: AkId,
) {
    stack.clear(); sent_prints.remove(&root);
    let Some(kids) = sent_sub_children.remove(&root.0) else { return };
    stack.extend(kids);
    while let Some(id) = stack.pop() {
        sent_prints.remove(&id);
        if let Some(kids) = sent_sub_children.remove(&id.0) { stack.extend(kids); }
    }
}

/// An activated tree: what the platform adapter holds, to diff the next update against.
#[derive(Default)]
#[doc(hidden)] pub struct A11yTree {
    /// Single canonical `rune_a11y::A11yTree` shared directly with the active platform adapter.
    /// The UI thread never locks `shared` during extraction; only synchronous commit targets and
    /// test helpers inspect it.
    #[doc(hidden)] pub shared: rune_a11y::SharedA11yTree,
    /// UI-thread-owned mirror of `(AkId -> print)` for every node currently queued or committed.
    #[doc(hidden)] pub sent_prints: rune_core::fx::FxHashMap<AkId, u64>,
    /// UI-thread-owned set of top-level sent node ids (`is_top_sent_id`).
    #[doc(hidden)] pub sent_top_ids: rune_core::fx::FxHashSet<u64>,
    /// Direct owned sub-node children per parent id (`id.0`), populated only when non-empty.
    sent_sub_children: rune_core::fx::FxHashMap<u64, Vec<AkId>>,
    /// Last emitted slot metadata per top-level element id (`id.0`) for lock-free pre-build defer.
    pub(crate) sent_slot_meta: rune_core::fx::FxHashMap<u64, update::SentSlotMeta>,
    /// Last emitted drawn-text hash per selectable delegated `text_input` id (`id.0`), lock-free.
    sent_text_hashes: rune_core::fx::FxHashMap<u64, u64>,
    /// Last emitted `(bounds, transform)` per sticky element id (`id.0`) for lock-free scrolls.
    sticky_geom: rune_core::fx::FxHashMap<u64, (Option<AkRect>, Option<rune_a11y::Affine>)>,
    /// Latest canonical `CanonicalTree::heap_bytes()` published by the worker or sync commit.
    shared_heap_bytes: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    /// Async-worker return mailbox for `defer_if_bounds_only` nodes that were committed.
    #[doc(hidden)] pub deferred_reconcile: std::sync::Arc<rune_runtime::a11y::batch::DeferredReconcile>,
    /// Incrementally maintained count of top-level nodes (`is_top_sent_id`) currently in `shared`.
    top_count: usize,
    /// Spoken-content signatures for active live-region roots (`0` entries when no live regions exist).
    live_sigs: HashMap<u64, u64>,
    /// Last emitted `text_sub_print` per element id with non-`lines_box` sub-nodes, allowing
    /// `walk::build` to skip `text::text_nodes` when only non-text parent attributes changed.
    sub_prints: HashMap<u64, u64>,
    /// Bounded LRU cache of local shaped `Arc<[Line]>` slices for plain text nodes.
    #[doc(hidden)] pub line_cache: std::cell::RefCell<text::LineCache>,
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
    #[doc(hidden)] pub stamp_key: Option<StampKey>,
    /// Cached across turns matching `stamp_key`: avoids scanning nodes when no `El::a11y_clip` exists.
    has_a11y_clip: bool,
    #[doc(hidden)] pub stamp: Option<Stamp>,
    /// `PaintState::drawn_gen()` at the last emitted update, used to skip full walks in `O(1)`
    /// when `Stamp::animating` flips without any drawn geometry or scale change.
    #[doc(hidden)] pub drawn_gen: u64,
    /// Geometry snapshot observed on the previous paced turn or committed sync so unchanged host
    /// turns do not extend `State::Defer::settle_due`.
    pub(crate) last_observed_geom: std::cell::Cell<Option<ObservedGeom>>,
    /// Single-turn handoff from `paced_bounds_mode` to the immediately following `prepare_batch`
    /// so `live_geom_watch` is hashed once across pacing, classification, and recording.
    pub(crate) pending_paced_geom: std::cell::Cell<Option<(ObservedGeom, bool)>>,
    /// Single-turn cache shared between `dirty_state_for_turn` and `stamp::compute`.
    urgent_cache: std::cell::Cell<Option<(stamp::UrgentPropsKey, u64, u64, u64, u64)>>,
    proxy_focus: Option<AkId>,
    /// The next update must hold the whole tree (activation, or the adapter asked again).
    #[doc(hidden)] pub full: bool,
    /// First activation found the runtime out of date (or unbuilt), so one covered wake must
    /// build the view once to make the initial tree current.
    activation_build: bool,
    /// The last whole tree held back the announcer's words: an adapter raises no events for the
    /// tree it starts from, so words said as a reader attached (a request arriving as it starts)
    /// would never be spoken. The next update sends them as a change.
    held: bool,
    /// The root's name when the runtime has no window title (an overlay's name).
    #[doc(hidden)] pub name: String,
    /// What the last update changed, beyond what AccessKit announces itself.
    changes: Changes,
    /// Live roots hidden by an open modal or muted on return until their spoken content changes.
    live_modal: HashMap<u64, ModalLive>,
    /// Double-buffered incremental walk cache and persistent CSR relation key index.
    #[doc(hidden)] pub cache: cache::WalkCache,
    #[doc(hidden)] pub key_index: KeyIndexCache,
    /// Reusable per-update diff flags and sub-node pass-marking stacks.
    changed_scratch: Vec<bool>,
    kept_boxes_scratch: Vec<AkId>,
    sub_stack: Vec<u64>,
    #[doc(hidden)] pub build_scratch: scratch::BuildScratch,
    gauge: cache::A11yGauge,
    #[cfg(any(test, feature = "test-helpers"))]
    last_stats: cache::A11yWalkStats,
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub last_scroll_built_key_index: bool,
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
    #[inline] #[doc(hidden)] pub const fn revision(&self) -> SemanticRevision { self.revision }
    #[inline] #[doc(hidden)] pub const fn reset_revision(&self) -> SemanticRevision { self.reset_revision }
    #[inline] #[doc(hidden)] pub const fn is_full_pending(&self) -> bool { self.full }
    #[inline] #[doc(hidden)] pub fn contains_sent(&self, id: AkId) -> bool { self.sent_prints.contains_key(&id) }
    #[inline] pub(crate) fn sent_text_hash(&self, id: AkId) -> Option<u64> { self.sent_text_hashes.get(&id.0).copied() }
    #[cfg(any(test, feature = "test-helpers"))]
    #[inline] #[doc(hidden)] pub fn sticky_nodes_for_test(&self) -> &[(usize, [f64; 2])] { &self.sticky_nodes }
    #[cfg(any(test, feature = "test-helpers"))]
    #[inline] #[doc(hidden)] pub fn has_sticky_geom_for_test(&self, id: AkId) -> bool { self.sticky_geom.contains_key(&id.0) }

    #[inline]
    #[doc(hidden)] pub fn prev_walk_nodes_gen(&self) -> u64 {
        self.cache.prev_nodes_gen()
    }

    #[inline]
    pub(crate) fn observed_geom_with_clean(&self, view: SemanticView<'_>) -> (ObservedGeom, bool) {
        let (sig, clean) = self.cache.live_geom_state(view);
        (ObservedGeom::new(view, sig), clean)
    }

    #[inline]
    pub(crate) fn observed_geom_stored(&self, view: SemanticView<'_>) -> ObservedGeom {
        ObservedGeom::new(view, self.cache.stored_live_geom_sig())
    }

    fn shrink_buffers(&mut self, release_scratch: bool) {
        let spr = cache::target_cap(self.sent_prints.len(), 64);
        if self.sent_prints.capacity() > crate::runtime::hash_usable_cap(spr) { self.sent_prints.shrink_to(spr); }
        let stp = cache::target_cap(self.sent_top_ids.len(), 64);
        if self.sent_top_ids.capacity() > crate::runtime::hash_usable_cap(stp) { self.sent_top_ids.shrink_to(stp); }
        let ssc = cache::target_cap(self.sent_sub_children.len(), 16);
        if self.sent_sub_children.capacity() > crate::runtime::hash_usable_cap(ssc) { self.sent_sub_children.shrink_to(ssc); }
        let ssm = cache::target_cap(self.sent_slot_meta.len(), 64);
        if self.sent_slot_meta.capacity() > crate::runtime::hash_usable_cap(ssm) { self.sent_slot_meta.shrink_to(ssm); }
        let sth = cache::target_cap(self.sent_text_hashes.len(), 8);
        if self.sent_text_hashes.capacity() > crate::runtime::hash_usable_cap(sth) { self.sent_text_hashes.shrink_to(sth); }
        let sg = cache::target_cap(self.sticky_geom.len(), 8);
        if self.sticky_geom.capacity() > crate::runtime::hash_usable_cap(sg) { self.sticky_geom.shrink_to(sg); }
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
        if self.live_modal.capacity() > crate::runtime::hash_usable_cap(lm) { self.live_modal.shrink_to(lm); }
        let sr = cache::target_cap(self.scroll_rels.len(), 8);
        if self.scroll_rels.capacity() > crate::runtime::hash_usable_cap(sr) { self.scroll_rels.shrink_to(sr); }
        if release_scratch {
            self.cache.rest();
            self.key_index.rest();
            self.build_scratch.rest();
        } else {
            let (s_len, k_len) = { let v = self.cache.as_view(); (v.slots.len(), v.kids.len()) };
            self.cache.shrink_oversized();
            self.key_index.shrink_oversized(self.cache.prev_nodes_len(), self.cache.prev_nodes_gen());
            self.build_scratch.shrink_oversized(s_len, k_len, self.live_modal.len());
        }
        let cs = if release_scratch { 0 } else { spr };
        self.changed_scratch.clear(); if self.changed_scratch.capacity() > cs.max(64) { self.changed_scratch.shrink_to(cs); }
        self.kept_boxes_scratch.clear(); if self.kept_boxes_scratch.capacity() > 16 { self.kept_boxes_scratch.shrink_to(16); }
        self.sub_stack.clear(); if self.sub_stack.capacity() > 32 { self.sub_stack.shrink_to(32); }
    }

    #[doc(hidden)] pub fn is_oversized(&self) -> bool {
        let (n_len, n_gen) = (self.cache.prev_nodes_len(), self.cache.prev_nodes_gen());
        let (s_len, k_len) = { let v = self.cache.as_view(); (v.slots.len(), v.kids.len()) };
        cache::is_hash_oversized(self.sent_prints.capacity(), self.sent_prints.len(), 64)
            || cache::is_hash_oversized(self.sent_top_ids.capacity(), self.sent_top_ids.len(), 64)
            || cache::is_hash_oversized(self.sent_sub_children.capacity(), self.sent_sub_children.len(), 16)
            || cache::is_hash_oversized(self.sent_slot_meta.capacity(), self.sent_slot_meta.len(), 64)
            || cache::is_hash_oversized(self.sent_text_hashes.capacity(), self.sent_text_hashes.len(), 8)
            || self.cache.is_oversized()
            || self.key_index.is_oversized(n_len, n_gen)
            || self.build_scratch.is_oversized(s_len, k_len, self.live_modal.len())
    }

    /// Reclaims oversized canonical tree, `WalkCache`, and `KeyIndexCache` buffers with 2x
    /// capacity hysteresis (shrinking to ~1.25x live length above `max(len * 2, 512)`), and trims
    /// oversized transient scratch to `target_cap` when `idle` (zero-release runs only in `rest`).
    #[doc(hidden)] pub fn shrink_if_oversized(&mut self, idle: bool) {
        if self.is_oversized() { self.shrink_buffers(false); } else if idle { self.cache.release_oversized_scratch(); }
        self.build_scratch.trim_text_out();
    }

    #[doc(hidden)] pub fn rest(&mut self) { self.shrink_buffers(true); self.sync_gauge(); }
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn gauge_bytes(&self) -> usize { self.gauge.bytes() }
    #[doc(hidden)] pub fn sync_gauge(&mut self) { if procwatch::gauges_enabled() { self.gauge.set(self.heap_bytes()); } }

    #[doc(hidden)] pub fn heap_bytes(&self) -> usize {
        let shared_bytes = self.shared_heap_bytes.load(std::sync::atomic::Ordering::Relaxed);
        let own = self.sent_prints.capacity() * std::mem::size_of::<(AkId, u64)>()
            + self.sent_top_ids.capacity() * std::mem::size_of::<u64>()
            + self.sent_sub_children.capacity() * std::mem::size_of::<(u64, Vec<AkId>)>()
            + self.sent_slot_meta.capacity() * std::mem::size_of::<(u64, update::SentSlotMeta)>()
            + self.sent_text_hashes.capacity() * std::mem::size_of::<(u64, u64)>()
            + self.sticky_geom.capacity() * std::mem::size_of::<(u64, (Option<AkRect>, Option<rune_a11y::Affine>))>()
            + self.sub_prints.capacity() * std::mem::size_of::<(u64, u64)>()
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
        shared_bytes + own + self.cache.heap_bytes() + self.key_index.heap_bytes() + self.build_scratch.heap_bytes()
    }

    #[doc(hidden)] pub fn is_live_muted(&self, id: AkId) -> bool {
        matches!(self.live_modal.get(&id.0), Some(ModalLive::Muted(_)))
    }

    fn sync_modal_live(&mut self, found: WalkView<'_>, full: bool, keep: &mut rune_core::fx::FxHashSet<u64>) {
        keep.clear();
        if self.live_modal.is_empty() && found.modal_hidden_live.is_empty() { return; }
        if full {
            self.live_modal.clear();
            self.live_modal.extend(found.modal_hidden_live.iter().map(|&(id, sig)| (id, ModalLive::Hidden(sig))));
            return;
        }
        for &(id, _) in found.modal_hidden_live {
            match self.live_modal.get(&id).copied() {
                Some(ModalLive::Hidden(_)) => { keep.insert(id); }
                Some(ModalLive::Muted(sig)) => { self.live_modal.insert(id, ModalLive::Hidden(sig)); keep.insert(id); }
                None => if let Some(sig) = self.live_sigs.get(&id).copied() {
                    self.live_modal.insert(id, ModalLive::Hidden(sig)); keep.insert(id);
                },
            }
        }
        if self.live_modal.is_empty() { return; }
        for s in found.slots {
            let (id, Some(cur)) = (s.id.0, s.live_sig) else { continue };
            match self.live_modal.get(&id).copied() {
                Some(ModalLive::Hidden(p)) if cur == p && !self.sent_top_ids.contains(&id) => {
                    self.live_modal.insert(id, ModalLive::Muted(p)); keep.insert(id);
                }
                Some(ModalLive::Muted(p)) if cur == p => { keep.insert(id); }
                _ => {}
            }
        }
        self.live_modal.retain(|id, _| keep.contains(id)); keep.clear();
    }
}

impl crate::runtime::semantic::A11yTreeSlot for A11yTree {
    #[inline] fn rest(&mut self) { A11yTree::rest(self); }
    #[inline] fn as_any(&self) -> &dyn std::any::Any { self }
    #[inline] fn as_any_mut(&mut self) -> &mut dyn std::any::Any { self }
}

/// A node the walk found: the element it is (`None` for the root), where it is, and its
/// fingerprint.
#[derive(Clone, Copy)]
struct Slot {
    #[doc(hidden)] pub id: AkId,
    element: Option<usize>,
    walk: Walk,
    #[doc(hidden)] pub role: Role,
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
#[doc(hidden)] pub struct WalkView<'a> {
    slots: &'a [Slot],
    kids: &'a [(usize, AkId)],
    #[doc(hidden)] pub focus: AkId,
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
    #[doc(hidden)] pub focus: AkId,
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

#[cfg(any(test, feature = "test-helpers"))]
rune_core::tls::thread_local! {
    /// Every test update checks the sent tree against a whole build; the cost bench doesn't.
    #[doc(hidden)] pub static CHECK_SENT: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
}

#[doc(hidden)] pub fn hash_str(s: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = rune_core::fx::FxHasher::default();
    s.hash(&mut h);
    h.finish()
}

/// Folds `v` into `h`, order-sensitively.
#[doc(hidden)] pub fn mix(h: u64, v: u64) -> u64 { (h.rotate_left(5) ^ v).wrapping_mul(0x517c_c1b7_2722_0a95) }

/// An assistive client asked for this surface's tree: the next update holds all of it.
/// On the first activation while the last frame is out of date or unbuilt, record that one
/// covered wake must build the view once so the initial tree is current.
#[doc(hidden)] pub fn activate(host: &mut SemanticHost<'_>, name: &str) {
    host.materialize_eager_scroll_culls();
    let view = host.view();
    let first = view.a11y().is_none();
    let stale = view.needs_commit() || view.commits() == 0;
    let tree = host.a11y_or_insert();
    tree.shared = rune_a11y::SharedA11yTree::empty();
    tree.sent_prints.clear();
    tree.sent_top_ids.clear();
    tree.sent_sub_children.clear();
    tree.sent_slot_meta.clear();
    tree.sent_text_hashes.clear();
    tree.sticky_geom.clear();
    tree.shared_heap_bytes = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    tree.deferred_reconcile = std::sync::Arc::new(rune_runtime::a11y::batch::DeferredReconcile::default());
    tree.top_count = 0;
    tree.live_sigs.clear();
    tree.sub_prints.clear();
    tree.full = true;
    tree.stamp = None;
    tree.stamp_key = None;
    tree.drawn_gen = 0;
    tree.last_observed_geom.set(None);
    tree.pending_paced_geom.set(None);
    tree.urgent_cache.set(None); tree.key_index.invalidate();
    if first && stale { tree.activation_build = true; }
    name.clone_into(&mut tree.name);
    host.clear_dirty_range_nodes();
    if view_changed(host.view()) { host.invalidate(); }
}

/// Whether first activation still owes one view build while covered.
#[doc(hidden)] pub fn activation_build_pending(view: SemanticView<'_>) -> bool {
    view.a11y().is_some_and(|t| t.activation_build)
}

/// Clears the first-activation covered-build debt once a frame has committed.
#[doc(hidden)] pub fn clear_activation_build(host: &mut SemanticHost<'_>) {
    if let Some(tree) = host.a11y_mut() {
        tree.activation_build = false;
    }
}

/// Nobody listens any more: drop the tree, expire pending proxy/revisioned actions, and stop
/// building updates. The runtime's monotonic revision counter is retained so a later activation
/// starts at a strictly higher [`SemanticRevision`].
#[doc(hidden)] pub fn deactivate(host: &mut SemanticHost<'_>) {
    if host.a11y().is_none() { return; }
    host.deactivate_a11y();
    host.clear_dirty_range_nodes();
    host.clear_a11y_proxy_actions();
    host.clear_revisioned_a11y_actions();
    if view_changed(host.view()) { host.invalidate(); }
}

/// Whether a view that called `Cx::a11y_active` last saw a different active state.
#[doc(hidden)] pub fn view_changed(view: SemanticView<'_>) -> bool {
    view.a11y_view_seen().is_some_and(|seen| seen != (view.a11y().is_some() || cfg!(target_arch = "wasm32")))
}

/// Whether an assistive client has activated this runtime's accessibility tree.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[inline]
#[doc(hidden)] pub fn active(view: SemanticView<'_>) -> bool { view.a11y().is_some() }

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
#[doc(hidden)] pub fn streaming_active(view: SemanticView<'_>) -> bool {
    view.anim_sources() & STREAMING_ANIM_SOURCES != 0
}

/// Whether a runtime view commit arrived since the last published accessibility stamp (or no
/// baseline stamp has been published yet).
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[inline]
#[doc(hidden)] pub fn has_pending_commit(view: SemanticView<'_>) -> bool {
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
#[doc(hidden)] pub fn is_background_poll_commit(view: SemanticView<'_>) -> bool {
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
#[doc(hidden)] pub struct DirtyState {
    /// Activation, held announcement, discrete semantic user input commit (`CommitWhy::INPUT`
    /// outside active pointer/app drag when node topology, roles, visibility, or labels/text
    /// changed), focus/proxy-focus move, modal/menu toggle, focused input value/selection edit,
    /// caret-browse selection edit, live-text edit, live-region update, or `Tx::announce` —
    /// flushes immediately (0 ms) even during active motion.
    #[doc(hidden)] pub urgent_semantic_dirty: bool,
    /// Layout, motion, scroll, or bounds change — held in `throttle::State::Defer` during
    /// active motion until motion settles (bounded by `throttle::MOTION_MAX_DEFER`).
    #[doc(hidden)] pub geometry_dirty: bool,
}

/// Dirty classification separating urgent semantic mutations from geometry/motion updates.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub fn dirty_state(view: SemanticView<'_>) -> DirtyState {
    dirty_state_for_turn(view, false)
}

/// Dirty classification for a paced desktop turn, where `dragging` indicates active pointer
/// capture or app/external drag so geometry-only drag frames (such as pane-resize drags carrying
/// `CommitWhy::INPUT`) stay deferred in `throttle::State::Defer` unless an urgent AT state
/// changed.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub fn dirty_state_for_turn(view: SemanticView<'_>, dragging: bool) -> DirtyState {
    let Some(tree) = view.a11y() else { return DirtyState::default() };
    if view.drawn().len() != view.slot_cap() || view.is_empty() {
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
        || !tree.deferred_reconcile.is_empty()
        || tree.drawn_gen == 0
        || last.commits != view.commits()
        || last.nodes_gen != view.nodes_gen()
        || last.exiting_len != view.exiting_len()
        || last.presence_gen != view.presence_gen()
        || last.live_layout != view.live_layout_gen()
        || last.animating != view.animating()
        || last.viewport != vp_bits;
    DirtyState { urgent_semantic_dirty: false, geometry_dirty }
}

/// `O(1)` urgency check reusing an already-computed [`DirtyState`] so paced desktop syncs avoid
/// scanning dirty state twice.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub fn urgent_from_dirty(view: SemanticView<'_>, dirty: DirtyState) -> bool {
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
#[doc(hidden)] pub fn urgent(view: SemanticView<'_>) -> bool {
    urgent_from_dirty(view, dirty_state(view))
}

/// Whether live region `id` is temporarily muted after returning unchanged from behind a modal.
#[doc(hidden)] pub fn live_muted(view: SemanticView<'_>, id: AkId) -> bool {
    view.a11y().is_some_and(|t| t.is_live_muted(id))
}

/// What the last update changed that AccessKit doesn't announce.
#[cfg_attr(not(all(feature = "accessibility", target_os = "windows")), allow(dead_code))]
#[doc(hidden)] pub fn changes(view: SemanticView<'_>) -> Changes {
    view.a11y().map_or_else(Changes::default, |t| t.changes)
}

/// Latest published [`SemanticRevision`] on this runtime (`SemanticRevision::NONE` before first
/// update; stays strictly monotonic across deactivation and between `activate()` and its first
/// `update()`).
#[cfg(any(test, feature = "test-helpers"))]
#[inline]
#[doc(hidden)] pub fn current_revision(view: SemanticView<'_>) -> SemanticRevision {
    view.last_semantic_revision()
}

/// The AccessKit [`TreeUpdate`] to send the adapter, when active and something it shows changed.
#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn update(host: &mut SemanticHost<'_>) -> Option<TreeUpdate> {
    update_with_revision(host, BoundsMode::Emit).map(|(upd, _)| upd)
}

/// The accessibility focus in the sent tree.
#[doc(hidden)] pub fn focus_now(view: SemanticView<'_>) -> AkId {
    if let Some(id) = view.a11y().and_then(|t| t.proxy_focus) { return id; }
    let Some(i) = view.focused_index() else { return ROOT };
    let n = view.node(i);
    let id = view.link_focus().filter(|&k| n.text().is_some_and(|t| k < t.cold.links.len()))
        .map_or(element_id(n.id), |k| link_id(n.id, k));
    let sent = view.a11y().is_some_and(|t| t.contains_sent(id));
    if sent { id } else { ROOT }
}

/// The whole tree now, whether or not a client listens: `--tree` and tests read it.
#[doc(hidden)] pub fn accessibility_tree(view: SemanticView<'_>) -> TreeUpdate {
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
#[cfg(any(feature = "json", target_arch = "wasm32", any(test, feature = "test-helpers")))]
#[doc(hidden)] pub fn accessibility_json(view: SemanticView<'_>) -> rune_json::Value {
    super::dump::json(&accessibility_tree(view), false)
}

fn tree_info() -> TreeInfo {
    TreeInfo { root: ROOT, toolkit_name: Some("Rune"), toolkit_version: Some(env!("CARGO_PKG_VERSION")) }
}

#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn stamp_nodes_len(view: SemanticView<'_>) -> usize {
    view.a11y().map_or(0, |t| t.stamp_nodes.len())
}

#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn walk_builds_key_index(view: SemanticView<'_>) -> bool {
    let modal_mask = node::modal_mask(view);
    let rels = Relations::with_modal_mask(modal_mask.as_ref());
    let found = walk::walk(view, modal_mask.as_ref(), &rels);
    let _built = walk::build(view, found.as_view(), &vec![true; found.slots.len()], "NoRel", false, &rels);
    rels.is_built()
}

#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn last_walk_stats(view: SemanticView<'_>) -> cache::A11yWalkStats {
    view.a11y().map_or_else(Default::default, |t| t.last_stats)
}

#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn sent_and_cache_capacity(view: SemanticView<'_>) -> (usize, usize) {
    view.a11y()
        .map_or((0, 0), |t| (t.shared.read().nodes_capacity(), t.cache.nodes_capacity()))
}

#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn last_scroll_built_key_index(view: SemanticView<'_>) -> bool {
    view.a11y().is_some_and(|t| t.last_scroll_built_key_index)
}

#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn cache_by_id_capacity(view: SemanticView<'_>) -> usize {
    view.a11y().map_or(0, |t| t.cache.by_id_capacity())
}
