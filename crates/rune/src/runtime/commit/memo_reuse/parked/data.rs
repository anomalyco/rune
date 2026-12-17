//! Detached parked-subtree payload types and target budgets for [`super::ParkedSubtrees`].

#![forbid(unsafe_code)]

use super::*;

/// Maximum number of parked flattened subtrees retained across inactive tabs.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(in crate::runtime) const MAX_PARKED_SUBTREES: usize = 1_024;
#[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
pub(in crate::runtime) const MAX_PARKED_SUBTREES: usize = 16;

/// Upper bound on total nodes held across all parked flattened subtrees.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(in crate::runtime) const MAX_PARKED_NODES: usize = 65_536;
#[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
pub(in crate::runtime) const MAX_PARKED_NODES: usize = 16_384;

/// Upper bound on approximate Rust-heap backing bytes held across all parked flattened subtrees.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(in crate::runtime) const MAX_PARKED_BYTES: usize = 12 << 20;
#[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
pub(in crate::runtime) const MAX_PARKED_BYTES: usize = 2 << 20;

/// Minimum subtree node count worth parking (allows compact 4–9 node code/diff row memos to park).
pub(in crate::runtime) const MIN_PARK_LEN: usize = 4;

/// Sentinel Taffy slot written into parked nodes while detached from `CommitState::layout`.
pub(in crate::runtime) const PARKED_TAFFY_SENTINEL: SlotId = SlotId(u32::MAX);

/// Clock stamp of a parked flattened subtree for native `TrimUnused` age expiry.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum ParkedAt {
    Pending,
    At(f64),
    Unstamped,
}

impl ParkedAt {
    #[inline]
    pub(super) fn from_clock(now_s: f64) -> Self {
        if now_s.is_finite() { Self::At(now_s) } else { Self::Unstamped }
    }
}

/// Cache key identifying a parked memo subtree, virtual list, or retained-sibling range.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum ParkedKey {
    Memo(u64),
    List(u64),
    Sibling(SiblingSpanKey),
}

impl ParkedKey {
    #[inline]
    pub(crate) const fn built_id(self) -> Option<u64> {
        match self {
            Self::Memo(id) => Some(id),
            Self::List(_) => None,
            Self::Sibling(key) => Some(key.built_id),
        }
    }

    #[inline]
    pub(super) const fn flat_target(self) -> FlatTarget {
        match self {
            Self::Memo(id) => FlatTarget::Memo(id),
            Self::List(id) => FlatTarget::List(id),
            Self::Sibling(key) => FlatTarget::Sibling(key),
        }
    }

    #[inline]
    pub(super) const fn from_flat_target(target: FlatTarget) -> Self {
        match target {
            FlatTarget::Memo(id) => Self::Memo(id),
            FlatTarget::List(id) => Self::List(id),
            FlatTarget::Sibling(key) => Self::Sibling(key),
        }
    }
}

/// Nested memo, virtual list, or sibling span contained strictly inside a parked outer subtree.
#[derive(Clone, Copy)]
pub(super) struct NestedFlat {
    pub(super) target: FlatTarget,
    pub(super) offset: u32,
    pub(super) len: u32,
    pub(super) inherited: InheritedFlatten,
    pub(super) hover_within: Option<(Anim, Anim)>,
}

/// Snapshot of one `virtual_rows` list inside a parked subtree, validated fail-closed on warm
/// return (env, reads, scroll/selection state, mounted geometry, and exact mounted row keys).
pub(crate) struct ParkedVirtualMeta {
    pub(crate) path: Box<str>,
    pub(crate) mounted: crate::el::virtual_list::Mounted,
    pub(crate) mounted_keys: Box<[Box<str>]>,
    pub(crate) row_reads: crate::memo::Reads,
    pub(crate) group_path: Option<Box<str>>,
    pub(crate) scroll_path: Box<str>,
    pub(crate) horizontal: bool,
    pub(crate) grid_cols: usize,
    pub(crate) measured_env: crate::el::virtual_list::VirtualParkEnv,
    pub(crate) selection_scope: crate::runtime::selectable::virtual_selection::Scope,
}

impl ParkedVirtualMeta {
    #[inline]
    pub(super) fn estimated_bytes(&self) -> usize {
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
    }
}

/// Warm Taffy layout snapshot captured alongside a [`ParkedFlatCore`].
/// Holds zero `Rc<BrokenParagraph>` references and zero Taffy overflow slab handles so
/// `TextSystem::trim_unused` and `LayoutStore::finish_flatten` are never pinned.
pub(super) struct ParkedLayoutSnap {
    pub(super) slots: Box<[rune_layout::ParkedSlotLayout]>,
    pub(super) locals: Box<[MRect]>,
}

impl ParkedLayoutSnap {
    #[inline]
    pub(super) fn estimated_bytes(&self) -> usize {
        self.slots
            .len()
            .saturating_mul(size_of::<rune_layout::ParkedSlotLayout>())
            .saturating_add(self.locals.len().saturating_mul(size_of::<MRect>()))
    }
}

/// Immutable detached payload of a parked flattened subtree, shared via `Arc` across clean
/// mount/unmount cycles so repeat tab departures avoid re-cloning nodes and re-estimating bytes.
pub(crate) struct ParkedFlatCore {
    pub(super) key: ParkedKey,
    pub(in crate::runtime) root_id: NodeId,
    pub(super) inherited: InheritedFlatten,
    pub(super) hover_within: Option<(Anim, Anim)>,
    pub(super) text_epoch: u64,
    pub(super) scale_bits: u32,
    pub(super) has_pixel_aspect: bool,
    pub(super) has_pixels: bool,
    pub(super) nodes: Box<[Node]>,
    pub(super) styles: Box<[CompactStyle]>,
    pub(super) layout_snap: Option<ParkedLayoutSnap>,
    pub(super) measures: Box<[(u32, u64)]>,
    pub(super) child_ends: Box<[u32]>,
    pub(super) children: Box<[u32]>,
    pub(super) motions: Box<[(u32, Spring)]>,
    pub(super) hover_withins: Box<[(u32, (Anim, Anim))]>,
    pub(super) langs: Box<[(u32, crate::text::Language)]>,
    pub(super) nested_flats: Box<[NestedFlat]>,
    pub(super) virtuals: Arc<[ParkedVirtualMeta]>,
    pub(super) estimated_bytes: usize,
}

/// Cold parked entry in [`super::ParkedSubtrees`] (or staged in `MemoReuseCache::park_staging`),
/// sharing its immutable payload via [`Arc<ParkedFlatCore>`].
#[derive(Clone)]
pub(crate) struct ParkedFlatSubtree {
    pub(in crate::runtime) root_id: NodeId,
    pub(super) core: Arc<ParkedFlatCore>,
    pub(super) parked_at: ParkedAt,
    pub(super) path_ids_resident: bool,
}

impl ParkedFlatSubtree {
    #[inline]
    pub(super) fn new_pending(core: Arc<ParkedFlatCore>) -> Self {
        let root_id = core.root_id;
        Self { root_id, core, parked_at: ParkedAt::Pending, path_ids_resident: true }
    }

    #[inline]
    pub(crate) fn built_id(&self) -> Option<u64> {
        self.core.key.built_id()
    }
}