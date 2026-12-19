//! Detached parked-subtree payload types and target budgets for [`super::ParkedSubtrees`].

#![forbid(unsafe_code)]

use super::*;

/// Maximum number of parked flattened subtrees retained across inactive tabs.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub const MAX_PARKED_SUBTREES: usize = 1_024;
#[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
#[doc(hidden)] pub const MAX_PARKED_SUBTREES: usize = 16;

/// Upper bound on total nodes held across all parked flattened subtrees.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub const MAX_PARKED_NODES: usize = 65_536;
#[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
#[doc(hidden)] pub const MAX_PARKED_NODES: usize = 16_384;

/// Upper bound on approximate Rust-heap backing bytes held across all parked flattened subtrees.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub const MAX_PARKED_BYTES: usize = 12 << 20;
#[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
#[doc(hidden)] pub const MAX_PARKED_BYTES: usize = 2 << 20;

/// Minimum subtree node count worth parking (allows compact 4–9 node code/diff row memos to park).
#[doc(hidden)] pub const MIN_PARK_LEN: usize = 4;

/// Sentinel Taffy slot written into parked nodes while detached from `CommitState::layout`.
#[doc(hidden)] pub const PARKED_TAFFY_SENTINEL: SlotId = SlotId(u32::MAX);

/// Clock stamp of a parked flattened subtree for native `TrimUnused` age expiry.
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub enum ParkedAt {
    Pending,
    At(f64),
    Unstamped,
}

impl ParkedAt {
    #[inline]
    #[doc(hidden)] pub fn from_clock(now_s: f64) -> Self {
        if now_s.is_finite() { Self::At(now_s) } else { Self::Unstamped }
    }
}

/// Cache key identifying a parked memo subtree, virtual list, or retained-sibling range.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[doc(hidden)] pub enum ParkedKey {
    Memo(u64),
    List(u64),
    Sibling(SiblingSpanKey),
}

impl ParkedKey {
    #[inline]
    #[doc(hidden)] pub const fn built_id(self) -> Option<u64> {
        match self {
            Self::Memo(id) => Some(id),
            Self::List(_) => None,
            Self::Sibling(key) => Some(key.built_id),
        }
    }

    #[inline]
    #[doc(hidden)] pub const fn flat_target(self) -> FlatTarget {
        match self {
            Self::Memo(id) => FlatTarget::Memo(id),
            Self::List(id) => FlatTarget::List(id),
            Self::Sibling(key) => FlatTarget::Sibling(key),
        }
    }

    #[inline]
    #[doc(hidden)] pub const fn from_flat_target(target: FlatTarget) -> Self {
        match target {
            FlatTarget::Memo(id) => Self::Memo(id),
            FlatTarget::List(id) => Self::List(id),
            FlatTarget::Sibling(key) => Self::Sibling(key),
        }
    }
}

/// Nested memo, virtual list, or sibling span contained strictly inside a parked outer subtree.
#[derive(Clone, Copy)]
#[doc(hidden)] pub struct NestedFlat {
    #[doc(hidden)] pub target: FlatTarget,
    #[doc(hidden)] pub offset: u32,
    #[doc(hidden)] pub len: u32,
    #[doc(hidden)] pub inherited: InheritedFlatten,
    #[doc(hidden)] pub hover_within: Option<(Anim, Anim)>,
}

/// Extra snapshot metadata for a nested `virtual_rows` list sharing an enclosing parked
/// scrollport, validated fail-closed on warm return without rebuilding the outer row's `El`.
#[doc(hidden)] pub struct ParkedNestedMeta {
    #[doc(hidden)] pub rows: std::rc::Rc<crate::el::virtual_rows::RowSource>,
    #[doc(hidden)] pub viewport_bits: u32,
    #[doc(hidden)] pub viewport_end_inset_bits: u32,
    #[doc(hidden)] pub tail: f64,
    #[doc(hidden)] pub passed: bool,
    #[doc(hidden)] pub committed_cross_bits: u32,
    #[doc(hidden)] pub visible_inset: (f32, f32),
    #[doc(hidden)] pub skip_eager_selection: bool,
    #[doc(hidden)] pub sole_scroll_child: bool,
    #[doc(hidden)] pub scroll_sticky: bool,
    #[doc(hidden)] pub scroll_axes: crate::el::ScrollAxes,
    #[doc(hidden)] pub scroll_no_anchor: bool,
    #[doc(hidden)] pub scroll_anchor_off_top: bool,
    #[doc(hidden)] pub scroll_resize_proportion: bool,
}

impl ParkedNestedMeta {
    #[inline]
    pub(super) fn matches(&self, other: &Self) -> bool {
        std::rc::Rc::ptr_eq(&self.rows, &other.rows)
            && self.viewport_bits == other.viewport_bits
            && self.viewport_end_inset_bits == other.viewport_end_inset_bits
            && self.tail.to_bits() == other.tail.to_bits()
            && self.passed == other.passed
            && self.committed_cross_bits == other.committed_cross_bits
            && self.visible_inset.0.to_bits() == other.visible_inset.0.to_bits()
            && self.visible_inset.1.to_bits() == other.visible_inset.1.to_bits()
            && self.skip_eager_selection == other.skip_eager_selection
            && self.sole_scroll_child == other.sole_scroll_child
            && self.scroll_sticky == other.scroll_sticky
            && self.scroll_axes == other.scroll_axes
            && self.scroll_no_anchor == other.scroll_no_anchor
            && self.scroll_anchor_off_top == other.scroll_anchor_off_top
            && self.scroll_resize_proportion == other.scroll_resize_proportion
    }
}

/// Snapshot of one `virtual_rows` list inside a parked subtree, validated fail-closed on warm
/// return (env, reads, scroll/selection state, mounted geometry, and exact mounted row keys).
#[doc(hidden)] pub struct ParkedVirtualMeta {
    #[doc(hidden)] pub path: Box<str>,
    #[doc(hidden)] pub mounted: crate::el::virtual_list::Mounted,
    /// Row range captured when parked while `has_deferred_overscan_fill()` was `true`, so warm
    /// unpark can reuse a viewport-covering partial overscan window and re-arm
    /// `OverscanFill::Deferred`; `None` when settled at park time.
    #[doc(hidden)] pub deferred_row_range: Option<std::ops::Range<usize>>,
    #[doc(hidden)] pub mounted_keys: Box<[Box<str>]>,
    #[doc(hidden)] pub row_reads: crate::memo::Reads,
    /// `Deferred::generation()` of the list's `RowSource::deps` at park time (`None` when unowned).
    /// Catches discarded non-committing probes (e.g. `content_height()`) that overwrite the shared
    /// `Deferred` row map with a different window while this subtree stays parked.
    #[doc(hidden)] pub deps_gen: Option<u64>,
    #[doc(hidden)] pub group_path: Option<Box<str>>,
    #[doc(hidden)] pub scroll_path: Box<str>,
    #[doc(hidden)] pub top: f64,
    #[doc(hidden)] pub horizontal: bool,
    #[doc(hidden)] pub grid_cols: usize,
    #[doc(hidden)] pub measured_env: crate::el::virtual_list::VirtualParkEnv,
    #[doc(hidden)] pub selection_scope: crate::runtime::selectable::virtual_selection::Scope,
    #[doc(hidden)] pub nested: Option<Box<ParkedNestedMeta>>,
}

impl ParkedVirtualMeta {
    #[inline]
    #[doc(hidden)] pub fn estimated_bytes(&self) -> usize {
        let keys_bytes: usize = self
            .mounted_keys
            .len()
            .saturating_mul(size_of::<Box<str>>())
            .saturating_add(self.mounted_keys.iter().map(|k| k.len()).sum::<usize>());
        size_of::<Self>()
            .saturating_add(self.path.len())
            .saturating_add(self.scroll_path.len())
            .saturating_add(self.group_path.as_ref().map_or(0, |g| g.len()))
            .saturating_add(
                self.selection_scope
                    .group_path
                    .as_ref()
                    .map_or(0, String::capacity),
            )
            .saturating_add(keys_bytes)
            .saturating_add(crate::memo::reads_heap_bytes(&self.row_reads))
            // Approximate: counts the boxed metadata, `Rc` header, and `RowSource` struct, but
            // excludes erased `ErasedRowSource` closure allocations and their captured `Rc`
            // snapshots (typically co-owned by the enclosing memo entry; for `ParkedKey::List`,
            // retained until the entry is evicted, age-trimmed, or cleared via `clear_memo`).
            .saturating_add(self.nested.as_ref().map_or(0, |_| {
                size_of::<ParkedNestedMeta>()
                    .saturating_add(2 * size_of::<usize>())
                    .saturating_add(size_of::<crate::el::virtual_rows::RowSource>())
            }))
    }
}

/// Immutable detached payload of a parked flattened subtree, shared via `Arc` across clean
/// mount/unmount cycles so repeat tab departures avoid re-cloning nodes and re-estimating bytes.
///
/// Layout styles, caches, resolved boxes, and child slices stay resident in `LayoutStore` as
/// detached `PARKED` slots referenced by [`ParkedFlatSubtree::slots`] (never inside this shared
/// core, so `live_cores` never alias or pin parked `LayoutStore` slots).
#[doc(hidden)] pub struct ParkedFlatCore {
    #[doc(hidden)] pub key: ParkedKey,
    #[doc(hidden)] pub root_id: NodeId,
    #[doc(hidden)] pub inherited: InheritedFlatten,
    #[doc(hidden)] pub hover_within: Option<(Anim, Anim)>,
    #[doc(hidden)] pub text_epoch: u64,
    #[doc(hidden)] pub scale_bits: u32,
    #[doc(hidden)] pub has_pixel_aspect: bool,
    #[doc(hidden)] pub has_pixels: bool,
    #[doc(hidden)] pub nodes: Box<[Node]>,
    #[doc(hidden)] pub motions: Box<[(u32, Spring)]>,
    #[doc(hidden)] pub hover_withins: Box<[(u32, (Anim, Anim))]>,
    #[doc(hidden)] pub langs: Box<[(u32, crate::text::Language)]>,
    #[doc(hidden)] pub nested_flats: Box<[NestedFlat]>,
    #[doc(hidden)] pub virtuals: Arc<[ParkedVirtualMeta]>,
    #[doc(hidden)] pub estimated_bytes: usize,
}

/// Cold parked entry in [`super::ParkedSubtrees`] (or staged in `MemoReuseCache::park_staging`),
/// sharing its immutable `Node` payload via [`Arc<ParkedFlatCore>`] while uniquely owning the
/// resident `PARKED` / `PARKED_STAGED` `LayoutStore` [`SlotId`]s in `slots`.
#[doc(hidden)] pub struct ParkedFlatSubtree {
    #[doc(hidden)] pub root_id: NodeId,
    #[doc(hidden)] pub core: Arc<ParkedFlatCore>,
    #[doc(hidden)] pub slots: Box<[SlotId]>,
    #[doc(hidden)] pub parked_at: ParkedAt,
    #[doc(hidden)] pub path_ids_resident: bool,
}

impl ParkedFlatSubtree {
    #[inline]
    #[doc(hidden)] pub fn new_pending(core: Arc<ParkedFlatCore>, slots: Box<[SlotId]>) -> Self {
        debug_assert_eq!(core.nodes.len(), slots.len());
        let root_id = core.root_id;
        Self { root_id, core, slots, parked_at: ParkedAt::Pending, path_ids_resident: true }
    }

    #[inline]
    #[doc(hidden)] pub fn built_id(&self) -> Option<u64> {
        self.core.key.built_id()
    }

    #[inline]
    #[doc(hidden)] pub fn id_slot_pairs(&self) -> impl Iterator<Item = (u64, SlotId)> + '_ {
        self.core
            .nodes
            .iter()
            .zip(self.slots.iter().copied())
            .map(|(n, slot)| (n.id.0, slot))
    }

    #[inline]
    #[doc(hidden)] pub fn all_slots_parked_in(&self, taffy: &LayoutEngine) -> bool {
        self.core.nodes.len() == self.slots.len()
            && self.id_slot_pairs().all(|(id, slot)| taffy.is_slot_parked(id, slot))
    }

    #[inline]
    #[doc(hidden)] pub fn all_slots_staged_in(&self, taffy: &LayoutEngine) -> bool {
        self.core.nodes.len() == self.slots.len()
            && self.id_slot_pairs().all(|(id, slot)| taffy.is_slot_staged_parked(id, slot))
    }

    #[inline]
    #[doc(hidden)] pub fn remap_slots(&mut self, remap_table: &[u32]) {
        for slot in self.slots.iter_mut() {
            if let Some(&new_s) = remap_table.get(slot.0 as usize)
                && new_s != u32::MAX
            {
                *slot = SlotId(new_s);
            }
        }
    }
}