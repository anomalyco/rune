//! Cached pre-order node records (`CachedNode`), contiguous output range spans (`Span`), and
//! double-buffered walk output storage (`WalkBuf`) for [`super::WalkCache`].

use rune_a11y::{NodeId as AkId, Role};
use rune_motion::NodeId;

use super::super::super::key_index::NodeIx;
use super::super::{ROOT, Slot, Walk};
use super::NONE;
use super::hash::{trim_vec, vec_bytes};

#[derive(Clone, Copy, Default)]
#[doc(hidden)] pub struct Span(#[doc(hidden)] pub u32, #[doc(hidden)] pub u32);

impl Span {
    #[inline]
    #[doc(hidden)] pub fn start(len: usize) -> Self {
        let s = len as u32;
        Self(s, s)
    }

    #[inline]
    #[doc(hidden)] pub fn range(self) -> std::ops::Range<usize> {
        self.0 as usize..self.1 as usize
    }

    #[inline]
    #[doc(hidden)] pub fn rebase(self, old: u32, new: u32) -> Self {
        Self(new + (self.0 - old), new + (self.1 - old))
    }
}

#[derive(Clone, Copy)]
#[doc(hidden)] pub struct CachedNode {
    #[doc(hidden)] pub id: NodeId,
    #[doc(hidden)] pub epoch: u32,
    #[doc(hidden)] pub up: u32,
    #[doc(hidden)] pub end: u32,
    #[doc(hidden)] pub own_content: u64,
    #[doc(hidden)] pub sub_content: u64,
    #[doc(hidden)] pub geom_hash: u64,
    #[doc(hidden)] pub inh_hash: u64,
    #[doc(hidden)] pub flags: u16,
    #[doc(hidden)] pub child_s1: u8,
    #[doc(hidden)] pub slots: Span,
    #[doc(hidden)] pub kids: Span,
    #[doc(hidden)] pub scrollers: Span,
    #[doc(hidden)] pub sticky: Span,
    #[doc(hidden)] pub modal_live: Span,
    #[doc(hidden)] pub outer_slot: u32,
    #[doc(hidden)] pub top_set_size: Option<(NodeIx, u32)>,
    #[doc(hidden)] pub first_proxy_focus: Option<AkId>,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<CachedNode>() <= 128);

impl CachedNode {
    #[doc(hidden)] pub const EMPTY: Self = Self {
        id: NodeId(u64::MAX),
        epoch: 0,
        up: 0,
        end: 0,
        own_content: 0,
        sub_content: 0,
        geom_hash: 0,
        inh_hash: 0,
        flags: 0,
        child_s1: 0,
        slots: Span(0, 0),
        kids: Span(0, 0),
        scrollers: Span(0, 0),
        sticky: Span(0, 0),
        modal_live: Span(0, 0),
        outer_slot: NONE,
        top_set_size: None,
        first_proxy_focus: None,
    };
}

#[derive(Default)]
#[doc(hidden)] pub struct WalkBuf {
    #[doc(hidden)] pub nodes: Vec<CachedNode>,
    /// Entering `Walk::shift` recorded per node so clean subtrees copied under a translated
    /// transform-origin container can rebase `walk.shift` in place without re-visiting leaves.
    #[doc(hidden)] pub node_shift: Vec<[f64; 2]>,
    #[doc(hidden)] pub slots: Vec<Slot>,
    #[doc(hidden)] pub kids: Vec<(usize, AkId)>,
    #[doc(hidden)] pub scrollers: Vec<(usize, Walk)>,
    #[doc(hidden)] pub sticky: Vec<(usize, [f64; 2])>,
    #[doc(hidden)] pub modal_live: Vec<(u64, u64)>,
    #[doc(hidden)] pub expand_static_text_runs: bool,
}

impl WalkBuf {
    #[inline]
    #[doc(hidden)] pub fn close_node(&mut self, r: usize) {
        let rec = &mut self.nodes[r];
        rec.slots.1 = self.slots.len() as u32;
        rec.kids.1 = self.kids.len() as u32;
        rec.scrollers.1 = self.scrollers.len() as u32;
        rec.sticky.1 = self.sticky.len() as u32;
        rec.modal_live.1 = self.modal_live.len() as u32;
    }

    #[doc(hidden)] pub fn clear_for_walk(
        &mut self,
        n_nodes: usize,
        root_walk: Walk,
        slot_cap: usize,
        kid_cap: usize,
    ) {
        self.nodes.clear();
        self.nodes.resize(n_nodes, CachedNode::EMPTY);
        self.node_shift.clear();
        self.node_shift.resize(n_nodes, [0.0, 0.0]);
        self.slots.clear();
        self.slots.reserve(slot_cap.max(1));
        self.slots.push(Slot {
            id: ROOT,
            element: None,
            walk: root_walk,
            role: Role::Window,
            print: 0,
            text_sub_print: 0,
            live_sig: None,
            set_size: None,
        });
        self.kids.clear();
        self.kids.reserve(kid_cap);
        self.scrollers.clear();
        self.sticky.clear();
        self.modal_live.clear();
    }

    #[doc(hidden)] pub fn heap_bytes(&self) -> usize {
        vec_bytes(&self.nodes)
            + vec_bytes(&self.node_shift)
            + vec_bytes(&self.slots)
            + vec_bytes(&self.kids)
            + vec_bytes(&self.scrollers)
            + vec_bytes(&self.sticky)
            + vec_bytes(&self.modal_live)
    }

    #[doc(hidden)] pub fn shrink(&mut self, clear: bool, n_cap: usize, s_cap: usize, k_cap: usize) {
        trim_vec(&mut self.nodes, clear, n_cap, 64);
        trim_vec(&mut self.node_shift, clear, n_cap, 64);
        trim_vec(&mut self.slots, clear, s_cap, 64);
        trim_vec(&mut self.kids, clear, k_cap, 64);
        let aux_cap = if clear { n_cap.min(16) } else { super::hash::target_cap(self.scrollers.len(), 16) };
        trim_vec(&mut self.scrollers, clear, aux_cap, 16);
        let sticky_cap = if clear { n_cap.min(16) } else { super::hash::target_cap(self.sticky.len(), 16) };
        trim_vec(&mut self.sticky, clear, sticky_cap, 16);
        let modal_cap = if clear { n_cap.min(16) } else { super::hash::target_cap(self.modal_live.len(), 16) };
        trim_vec(&mut self.modal_live, clear, modal_cap, 16);
    }
}

#[inline]
#[doc(hidden)] pub fn remap_slot(
    ps: usize,
    outer: usize,
    old_ss: usize,
    new_ss: usize,
    cur_slot: usize,
) -> usize {
    if ps == outer {
        cur_slot
    } else {
        debug_assert!(ps >= old_ss);
        new_ss + (ps - old_ss)
    }
}

#[doc(hidden)] pub fn propagate_set_size(
    open: &[usize],
    nodes: &mut [CachedNode],
    target: usize,
    incoming: (usize, u32),
) {
    let Some(sz) = NodeIx::from_usize(incoming.0) else {
        return;
    };
    let incoming = (sz, incoming.1);
    for &r in open.iter().rev() {
        let rec = &mut nodes[r];
        if (rec.slots.0 as usize) <= target {
            break;
        }
        super::super::walk::merge_set_size(&mut rec.top_set_size, incoming);
    }
}

#[doc(hidden)] pub fn propagate_proxy_focus(open: &[usize], nodes: &mut [CachedNode], pf: AkId) {
    for &r in open.iter().rev() {
        let slot = &mut nodes[r].first_proxy_focus;
        if slot.is_some() {
            break;
        }
        *slot = Some(pf);
    }
}

/// Per-walk cache of control accessible names (`repeats_control`) with incremental heap
/// accounting so `A11yTree::sync_gauge` stays strictly O(1).
#[derive(Default)]
#[doc(hidden)] pub struct SpokenCache {
    map: rune_core::fx::FxHashMap<usize, Option<String>>,
    string_bytes: usize,
}

impl SpokenCache {
    #[inline]
    #[doc(hidden)] pub fn get_or_insert_with(
        &mut self,
        key: usize,
        f: impl FnOnce() -> Option<String>,
    ) -> Option<&str> {
        match self.map.entry(key) {
            std::collections::hash_map::Entry::Occupied(e) => e.into_mut().as_deref(),
            std::collections::hash_map::Entry::Vacant(e) => {
                let val = f();
                if let Some(s) = val.as_ref() {
                    self.string_bytes += s.capacity();
                }
                e.insert(val).as_deref()
            }
        }
    }

    #[inline]
    #[doc(hidden)] pub fn clear(&mut self) {
        self.map.clear();
        self.string_bytes = 0;
    }

    #[inline]
    #[doc(hidden)] pub fn clear_and_cap(&mut self, max_cap: usize) {
        self.map.clear();
        self.string_bytes = 0;
        if self.map.capacity() > crate::runtime::hash_usable_cap(max_cap) {
            self.map.shrink_to(max_cap);
        }
    }

    #[inline]
    #[doc(hidden)] pub fn heap_bytes(&self) -> usize {
        self.map
            .capacity()
            .saturating_mul(std::mem::size_of::<(usize, Option<String>)>())
            .saturating_add(self.string_bytes)
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn has_exact_bytes(&self) -> bool {
        let exact: usize = self.map.values().flatten().map(String::capacity).sum();
        self.string_bytes == exact
    }
}
