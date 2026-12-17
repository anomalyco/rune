//! Per-node callback reports a commit keeps between frames: what `El::on_layout`,
//! `El::on_screen_layout`, `El::on_drawn_layout`, `El::on_visible`, `El::on_mount`, and
//! `El::on_unmount` last saw.
use super::*;

type LayoutMap = HashMap<NodeId, ([f32; 4], u32)>;
type DrawnMap = HashMap<NodeId, ([f32; 4], [f32; 4], u32)>;
type VisibleMap = HashMap<NodeId, visible::VisibleState>;
type UnmountMap = HashMap<NodeId, ArmedUnmount>;

/// Armed `El::on_unmount` registration for a currently live (non-exiting, non-unmounted) node.
#[derive(Clone)]
#[doc(hidden)] pub struct ArmedUnmount {
    #[doc(hidden)] pub handler: crate::el::PressFn,
    #[doc(hidden)] pub local_only: bool,
    #[doc(hidden)] pub order: usize,
    #[doc(hidden)] pub key: types::NodeKey,
    #[doc(hidden)] pub path: types::NodePath,
}

/// One commit's per-node report: what the last frame sent, and the emptied map the next frame
/// fills. The pair swaps between frames, so a frame reuses the previous frame's allocations.
#[doc(hidden)] pub struct Fired<V> {
    last: HashMap<NodeId, V>,
    spare: HashMap<NodeId, V>,
}

impl<V> Default for Fired<V> {
    #[inline]
    fn default() -> Self {
        Self {
            last: HashMap::default(),
            spare: HashMap::default(),
        }
    }
}

impl<V> Fired<V> {
    #[inline]
    #[doc(hidden)] pub fn is_empty(&self) -> bool {
        self.last.is_empty()
    }

    #[inline]
    #[doc(hidden)] pub fn get(&self, id: &NodeId) -> Option<&V> {
        self.last.get(id)
    }

    #[inline]
    #[doc(hidden)] pub fn insert_in_place(&mut self, id: NodeId, value: V) {
        self.last.insert(id, value);
    }

    #[inline]
    #[doc(hidden)] pub fn remove_in_place(&mut self, id: &NodeId) {
        self.last.remove(id);
    }

    /// The map the last frame filled, and an empty map to fill now.
    #[inline]
    #[doc(hidden)] pub fn take(&mut self) -> (HashMap<NodeId, V>, HashMap<NodeId, V>) {
        let last = std::mem::take(&mut self.last);
        let mut next = std::mem::take(&mut self.spare);
        next.reserve(last.len());
        (last, next)
    }

    /// Keeps `fired` as what was sent, and `last`, emptied, for the next frame to fill.
    #[inline]
    #[doc(hidden)] pub fn set(
        &mut self,
        fired: HashMap<NodeId, V>,
        mut last: HashMap<NodeId, V>,
    ) {
        self.last = fired;
        last.clear();
        self.spare = last;
    }

    #[inline]
    #[doc(hidden)] pub fn rest(&mut self) {
        crate::runtime::rest::shrink_map(&mut self.last, 32);
        crate::runtime::rest::shrink_map(&mut self.spare, 32);
    }
}

impl CommitState {
    #[inline]
    #[doc(hidden)] pub fn layout_fired_empty(&self, screen: bool) -> bool {
        if screen {
            self.screen_fired.is_empty()
        } else {
            self.layout_fired.is_empty()
        }
    }

    /// What `on_layout` (or `on_screen_layout`) was last sent, and an empty map to fill with
    /// what it's sent now.
    #[inline]
    #[doc(hidden)] pub fn take_layout_fired(&mut self, screen: bool) -> (LayoutMap, LayoutMap) {
        if screen {
            self.screen_fired.take()
        } else {
            self.layout_fired.take()
        }
    }

    /// Keeps `fired` as what was sent, and `last`, emptied, for the next frame to fill.
    #[inline]
    #[doc(hidden)] pub fn set_layout_fired(
        &mut self,
        screen: bool,
        fired: LayoutMap,
        last: LayoutMap,
    ) {
        if screen {
            self.screen_fired.set(fired, last)
        } else {
            self.layout_fired.set(fired, last)
        }
    }

    #[inline]
    #[doc(hidden)] pub fn layout_fired_get(
        &self,
        screen: bool,
        id: NodeId,
    ) -> Option<([f32; 4], u32)> {
        if screen {
            self.screen_fired.get(&id).copied()
        } else {
            self.layout_fired.get(&id).copied()
        }
    }

    #[inline]
    #[doc(hidden)] pub fn layout_fired_insert(
        &mut self,
        screen: bool,
        id: NodeId,
        value: ([f32; 4], u32),
    ) {
        if screen {
            self.screen_fired.insert_in_place(id, value);
        } else {
            self.layout_fired.insert_in_place(id, value);
        }
    }

    #[inline]
    #[doc(hidden)] pub fn layout_fired_remove(&mut self, screen: bool, id: NodeId) {
        if screen {
            self.screen_fired.remove_in_place(&id);
        } else {
            self.layout_fired.remove_in_place(&id);
        }
    }

    #[inline]
    #[doc(hidden)] pub fn drawn_fired_empty(&self) -> bool {
        self.drawn_fired.is_empty()
    }

    /// What `on_drawn_layout` was last sent, and an empty map to fill with what it's sent now.
    #[inline]
    #[doc(hidden)] pub fn take_drawn_fired(&mut self) -> (DrawnMap, DrawnMap) {
        self.drawn_fired.take()
    }

    /// Keeps `fired` as what was sent, and `last`, emptied, for the next frame to fill.
    #[inline]
    #[doc(hidden)] pub fn set_drawn_fired(&mut self, fired: DrawnMap, last: DrawnMap) {
        self.drawn_fired.set(fired, last)
    }

    #[inline]
    #[doc(hidden)] pub fn drawn_fired_get(&self, id: NodeId) -> Option<([f32; 4], [f32; 4], u32)> {
        self.drawn_fired.get(&id).copied()
    }

    #[inline]
    #[doc(hidden)] pub fn drawn_fired_insert(
        &mut self,
        id: NodeId,
        value: ([f32; 4], [f32; 4], u32),
    ) {
        self.drawn_fired.insert_in_place(id, value);
    }

    #[inline]
    #[doc(hidden)] pub fn drawn_fired_remove(&mut self, id: NodeId) {
        self.drawn_fired.remove_in_place(&id);
    }

    #[inline]
    #[doc(hidden)] pub fn visible_fired_empty(&self) -> bool {
        self.visible_fired.is_empty()
    }

    /// Whether each `on_visible` element was last on screen, and an empty map to fill now.
    #[inline]
    #[doc(hidden)] pub fn take_visible_fired(&mut self) -> (VisibleMap, VisibleMap) {
        self.visible_fired.take()
    }

    /// Keeps `seen` as what was last on screen, and `last`, emptied, for the next frame to fill.
    #[inline]
    #[doc(hidden)] pub fn set_visible_fired(&mut self, seen: VisibleMap, last: VisibleMap) {
        self.visible_fired.set(seen, last)
    }

    #[inline]
    #[doc(hidden)] pub fn visible_fired_get(&self, id: NodeId) -> Option<visible::VisibleState> {
        self.visible_fired.get(&id).copied()
    }

    #[inline]
    #[doc(hidden)] pub fn visible_fired_insert(
        &mut self,
        id: NodeId,
        value: visible::VisibleState,
    ) {
        self.visible_fired.insert_in_place(id, value);
    }

    #[inline]
    #[doc(hidden)] pub fn visible_fired_remove(&mut self, id: NodeId) {
        self.visible_fired.remove_in_place(&id);
    }

    #[inline]
    #[doc(hidden)] pub fn mounted_seen_empty(&self) -> bool {
        self.mounted_seen.is_empty()
    }

    #[inline]
    #[doc(hidden)] pub fn is_mount_seen(&self, id: NodeId) -> bool {
        self.mounted_seen.contains(&id)
    }

    #[inline]
    #[doc(hidden)] pub fn take_mounted_seen(&mut self) -> (HashSet<NodeId>, HashSet<NodeId>) {
        let prev = std::mem::take(&mut self.mounted_seen);
        let mut next = std::mem::take(&mut self.mounted_seen_spare);
        next.clear();
        next.reserve(prev.len());
        (prev, next)
    }

    #[inline]
    #[doc(hidden)] pub fn set_mounted_seen(
        &mut self,
        seen: HashSet<NodeId>,
        mut prev: HashSet<NodeId>,
    ) {
        self.mounted_seen = seen;
        prev.clear();
        self.mounted_seen_spare = prev;
    }

    #[inline]
    #[doc(hidden)] pub fn unmount_armed_empty(&self) -> bool {
        self.unmount_armed.is_empty()
    }

    #[inline]
    #[doc(hidden)] pub fn take_unmount_armed(&mut self) -> (UnmountMap, UnmountMap) {
        self.unmount_armed.take()
    }

    #[inline]
    #[doc(hidden)] pub fn set_unmount_armed(&mut self, armed: UnmountMap, prev: UnmountMap) {
        self.unmount_armed.set(armed, prev)
    }

    #[inline]
    #[doc(hidden)] pub fn insert_unmount_armed(&mut self, id: NodeId, armed: ArmedUnmount) {
        self.unmount_armed.insert_in_place(id, armed)
    }

    #[inline]
    #[doc(hidden)] pub fn has_pending_unmounts(&self) -> bool {
        !self.pending_unmounts.is_empty()
    }

    #[inline]
    #[doc(hidden)] pub fn extend_pending_unmounts(
        &mut self,
        batch: impl IntoIterator<Item = ArmedUnmount>,
    ) {
        self.pending_unmounts.extend(batch);
    }

    #[inline]
    #[doc(hidden)] pub fn take_pending_unmounts(&mut self) -> Vec<ArmedUnmount> {
        std::mem::take(&mut self.pending_unmounts)
    }

    #[inline]
    #[doc(hidden)] pub fn clear_pending_unmounts(&mut self) {
        self.pending_unmounts.clear();
    }

    #[inline]
    #[doc(hidden)] pub fn mounted_gen(&self) -> u64 {
        self.mounted_gen
    }

    #[inline]
    #[doc(hidden)] pub fn set_mounted_gen(&mut self, generation: u64) {
        self.mounted_gen = generation;
    }
}
